use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use crate::json::JsonValue;
use crate::toml::{TomlValue, parse_toml};

pub const DEFAULT_STPA_REL: &str = "docs/safety/stpa.md";
pub const DEFAULT_MIN_EXPECT_LEN: usize = 6;

const ALLOWED_KINDS: [&str; 5] = [
    "test",
    "safety-monitor",
    "type-constraint",
    "formal-proof",
    "gate",
];
const UNLINKED_TOKENS: [&str; 6] = ["", "-", "none", "tbd", "todo", "n/a"];
const GENERIC_EXPECTS: [&str; 3] = ["fail", "error", "failed"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HazardFinding {
    pub file: String,
    pub line: u32,
    pub uca_id: String,
    pub message: String,
}

#[derive(Debug, Clone)]
pub struct HazardsOptions {
    pub stpa_file: PathBuf,
    pub min_expect_len: usize,
}

impl Default for HazardsOptions {
    fn default() -> Self {
        Self {
            stpa_file: PathBuf::from(DEFAULT_STPA_REL),
            min_expect_len: DEFAULT_MIN_EXPECT_LEN,
        }
    }
}

#[derive(Debug, Clone)]
pub struct HazardsReport {
    pub ok: bool,
    pub stpa_file: String,
    pub hazards_count: usize,
    pub uca_count: usize,
    pub findings: Vec<HazardFinding>,
}

impl HazardsReport {
    #[must_use]
    pub fn format_text(&self) -> String {
        if self.ok {
            return format!(
                "hazards: green ({} UCA hazard(s), {} system hazard(s) verified in {})\n",
                self.uca_count, self.hazards_count, self.stpa_file
            );
        }
        let mut out = String::new();
        for f in &self.findings {
            let _ = writeln!(
                out,
                "hazards: red: {}:{}: {}: {}",
                f.file, f.line, f.uca_id, f.message
            );
        }
        out
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        let findings: Vec<JsonValue> = self
            .findings
            .iter()
            .map(|f| {
                JsonValue::Object(vec![
                    (String::from("file"), JsonValue::Str(f.file.clone())),
                    (String::from("line"), JsonValue::U64(u64::from(f.line))),
                    (String::from("uca_id"), JsonValue::Str(f.uca_id.clone())),
                    (String::from("message"), JsonValue::Str(f.message.clone())),
                ])
            })
            .collect();
        JsonValue::Object(vec![
            (String::from("ok"), JsonValue::Bool(self.ok)),
            (
                String::from("stpa_file"),
                JsonValue::Str(self.stpa_file.clone()),
            ),
            (
                String::from("hazards_count"),
                JsonValue::U64(self.hazards_count as u64),
            ),
            (
                String::from("uca_count"),
                JsonValue::U64(self.uca_count as u64),
            ),
            (String::from("findings"), JsonValue::Array(findings)),
        ])
        .to_json()
    }
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn contains_word(haystack: &str, needle: &str) -> bool {
    let bytes = haystack.as_bytes();
    let nlen = needle.len();
    let mut start = 0;
    while let Some(pos) = haystack[start..].find(needle) {
        let abs = start + pos;
        let left_ok = abs == 0 || !is_ident_byte(bytes[abs - 1]);
        let right_idx = abs + nlen;
        let right_ok = right_idx >= bytes.len() || !is_ident_byte(bytes[right_idx]);
        if left_ok && right_ok {
            return true;
        }
        start = abs + needle.chars().next().map_or(1, char::len_utf8);
    }
    false
}

fn matches_keyword_decl(line: &str, keywords: &[&str], symbol: &str) -> bool {
    let bytes = line.as_bytes();
    let nlen = symbol.len();
    let mut search_from = 0;
    while let Some(rel) = line[search_from..].find(symbol) {
        let pos = search_from + rel;
        let after = pos + nlen;
        let left_ok = pos == 0 || !is_ident_byte(bytes[pos - 1]);
        let right_ok = after >= bytes.len() || !is_ident_byte(bytes[after]);
        if left_ok && right_ok {
            let before = line[..pos].trim_end();
            for kw in keywords {
                if let Some(prefix) = before.strip_suffix(kw)
                    && (prefix.is_empty() || !is_ident_byte(prefix.as_bytes()[prefix.len() - 1]))
                {
                    return true;
                }
            }
        }
        search_from = pos + 1;
        while search_from < bytes.len() && !line.is_char_boundary(search_from) {
            search_from += 1;
        }
    }
    false
}

fn strip_line_comment<'a>(line: &'a str, marker: &str) -> &'a str {
    line.find(marker).map_or(line, |idx| &line[..idx])
}

fn is_tla_decl(line: &str, symbol: &str) -> bool {
    let trimmed = line.trim_start();
    let Some(rest) = trimmed.strip_prefix(symbol) else {
        return false;
    };
    if rest.as_bytes().first().is_some_and(|b| is_ident_byte(*b)) {
        return false;
    }
    let after_params = rest.trim_start();
    let after_sig = if let Some(inner) = after_params.strip_prefix('(') {
        inner
            .find(')')
            .map_or("", |close| inner[close + 1..].trim_start())
    } else {
        after_params
    };
    after_sig.starts_with("==")
}

fn is_lean_decl(line: &str, symbol: &str) -> bool {
    let clean = strip_line_comment(line, "--");
    let tokens: Vec<&str> = clean.split_whitespace().collect();
    for pair in tokens.windows(2) {
        if matches!(
            pair[0],
            "theorem" | "lemma" | "def" | "structure" | "inductive"
        ) {
            let ident = pair[1]
                .trim_end_matches([':', '(', '{', '['])
                .rsplit('.')
                .next()
                .unwrap_or("");
            if ident == symbol {
                return true;
            }
        }
    }
    false
}

fn is_ts_decl(line: &str, symbol: &str) -> bool {
    let clean = strip_line_comment(line, "//");
    if matches_keyword_decl(
        clean,
        &[
            "function",
            "const",
            "let",
            "var",
            "class",
            "interface",
            "type",
        ],
        symbol,
    ) {
        return true;
    }
    let quoted_double = format!("\"{symbol}\"");
    let quoted_single = format!("'{symbol}'");
    ["it(", "test(", "it (", "test ("].iter().any(|call| {
        clean.find(call).is_some_and(|idx| {
            let after = clean[idx + call.len()..].trim_start();
            after.starts_with(&quoted_double) || after.starts_with(&quoted_single)
        })
    })
}

fn is_go_decl(line: &str, symbol: &str) -> bool {
    let clean = strip_line_comment(line, "//").trim_start();
    if matches_keyword_decl(clean, &["func", "type"], symbol) {
        return true;
    }
    clean
        .strip_prefix("func")
        .and_then(|s| s.trim_start().strip_prefix('('))
        .and_then(|s| s.split_once(')'))
        .and_then(|(_, rest)| rest.trim_start().strip_prefix(symbol))
        .is_some_and(|tail| tail.as_bytes().first().is_none_or(|b| !is_ident_byte(*b)))
}

#[must_use]
pub fn symbol_declared_in_file(rel_path: &str, symbol: &str, content: &str) -> bool {
    if symbol.is_empty() {
        return false;
    }
    let ext = Path::new(rel_path)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("rs") => content.lines().any(|line| {
            let clean = strip_line_comment(line, "//");
            matches_keyword_decl(
                clean,
                &[
                    "struct", "enum", "trait", "type", "const", "static", "mod", "fn",
                ],
                symbol,
            )
        }),
        Some("py") => content.lines().any(|line| {
            let clean = strip_line_comment(line, "#");
            matches_keyword_decl(clean, &["def", "class"], symbol)
        }),
        Some("lean") => content.lines().any(|line| is_lean_decl(line, symbol)),
        Some("tla") => content.lines().any(|line| is_tla_decl(line, symbol)),
        Some("ts" | "tsx" | "js" | "jsx" | "mts" | "mjs") => {
            content.lines().any(|line| is_ts_decl(line, symbol))
        }
        Some("go") => content.lines().any(|line| is_go_decl(line, symbol)),
        _ => contains_word(content, symbol),
    }
}

#[must_use]
pub fn is_boundary_test_path(file_part: &str) -> bool {
    let norm = file_part.replace('\\', "/");
    if norm.starts_with('/') || norm.split('/').any(|seg| seg == "..") {
        return false;
    }
    norm.starts_with("tests/") || norm.starts_with("e2e/") || norm.contains("/tests/")
}

#[allow(clippy::missing_errors_doc)]
pub fn check_symbol_anchor(
    root: &Path,
    anchor: &str,
    require_boundary_test: bool,
) -> Result<(), String> {
    let cleaned = anchor.trim().trim_matches('`').trim();
    let Some((file_part, symbol_part)) = cleaned.split_once("::") else {
        return Err(format!("anchor '{cleaned}' must specify 'path::symbol'"));
    };
    let file_part = file_part.trim();
    let symbol_part = symbol_part.trim();
    if file_part.is_empty() || symbol_part.is_empty() {
        return Err(format!(
            "anchor '{cleaned}' missing file path or symbol name"
        ));
    }
    if require_boundary_test && !is_boundary_test_path(file_part) {
        return Err(format!(
            "boundary test '{file_part}' must point to an integration test under crates/*/tests/, tests/, or e2e/"
        ));
    }
    let target = root.join(file_part);
    if !target.is_file() {
        return Err(format!("references missing file '{file_part}'"));
    }
    let content =
        fs::read_to_string(&target).map_err(|_| format!("cannot read file '{file_part}'"))?;
    if !symbol_declared_in_file(file_part, symbol_part, &content) {
        return Err(format!(
            "symbol declaration '{symbol_part}' not found in '{file_part}'"
        ));
    }
    Ok(())
}

fn load_bites_from_file(path: &Path, out: &mut BTreeMap<String, String>) {
    let Some(entries) = fs::read_to_string(path)
        .ok()
        .and_then(|text| parse_toml(&text).ok())
        .and_then(|parsed| {
            parsed
                .get("bite")
                .and_then(TomlValue::as_array)
                .map(<[TomlValue]>::to_vec)
        })
    else {
        return;
    };
    for entry in &entries {
        if let Some(tbl) = entry.as_table()
            && let Some(name) = tbl.get("name").and_then(TomlValue::as_str)
        {
            let expect = tbl
                .get("expect")
                .and_then(TomlValue::as_str)
                .unwrap_or("")
                .to_owned();
            out.insert(name.to_owned(), expect);
        }
    }
}

#[must_use]
pub fn load_all_bites_expect(root: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let single = root.join("quality/bites.toml");
    if single.is_file() {
        load_bites_from_file(&single, &mut out);
    }
    let dir = root.join("quality/bites.d");
    if let Ok(entries) = fs::read_dir(&dir) {
        let mut files: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file() && p.extension().and_then(|e| e.to_str()) == Some("toml"))
            .collect();
        files.sort();
        for f in files {
            load_bites_from_file(&f, &mut out);
        }
    }
    out
}

fn parse_markdown_row(line: &str) -> Option<Vec<&str>> {
    let trimmed = line.trim();
    if !trimmed.starts_with('|') || !trimmed.ends_with('|') || trimmed.len() < 2 {
        return None;
    }
    let inner = &trimmed[1..trimmed.len() - 1];
    Some(inner.split('|').map(str::trim).collect())
}

fn is_prefixed_digits(token: &str, prefix: &str) -> bool {
    token
        .strip_prefix(prefix)
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
}

fn is_planned_status(status: &str) -> bool {
    status
        .strip_prefix("PLANNED(#")
        .and_then(|s| s.strip_suffix(')'))
        .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
}

fn is_unlinked(token: &str) -> bool {
    UNLINKED_TOKENS.contains(&token.to_ascii_lowercase().as_str())
}

fn is_generic_expect(expect: &str, min_len: usize) -> bool {
    let trimmed = expect.trim();
    trimmed.len() < min_len || GENERIC_EXPECTS.contains(&trimmed.to_ascii_lowercase().as_str())
}

#[must_use]
pub fn evaluate_hazards(root: &Path, opts: &HazardsOptions) -> HazardsReport {
    let abs_path = if opts.stpa_file.is_absolute() {
        opts.stpa_file.clone()
    } else {
        root.join(&opts.stpa_file)
    };
    let display_file = opts.stpa_file.to_string_lossy().replace('\\', "/");
    let Ok(raw) = fs::read_to_string(&abs_path) else {
        return HazardsReport {
            ok: false,
            stpa_file: display_file.clone(),
            hazards_count: 0,
            uca_count: 0,
            findings: vec![HazardFinding {
                file: display_file,
                line: 1,
                uca_id: String::from("STPA"),
                message: String::from("missing STPA hazard matrix"),
            }],
        };
    };

    let lines: Vec<&str> = raw.lines().collect();
    let mut hazards: BTreeSet<String> = BTreeSet::new();
    for line in &lines {
        if let Some(cols) = parse_markdown_row(line)
            && cols.len() == 3
            && is_prefixed_digits(cols[0], "H-")
        {
            hazards.insert(cols[0].to_owned());
        }
    }
    if hazards.is_empty() {
        return HazardsReport {
            ok: false,
            stpa_file: display_file.clone(),
            hazards_count: 0,
            uca_count: 0,
            findings: vec![HazardFinding {
                file: display_file,
                line: 1,
                uca_id: String::from("STPA"),
                message: String::from("no System Hazards (H-*) declared"),
            }],
        };
    }

    let bites = load_all_bites_expect(root);
    let mut findings = Vec::new();
    let mut seen_ucas = BTreeSet::new();
    let mut uca_count = 0usize;

    for (idx, line) in lines.iter().enumerate() {
        let line_no = u32::try_from(idx + 1).unwrap_or(u32::MAX);
        let Some(cols) = parse_markdown_row(line) else {
            continue;
        };
        if !is_prefixed_digits(cols[0], "UCA-") {
            continue;
        }
        let uca_id = cols[0].to_owned();
        if cols.len() == 7 {
            findings.push(HazardFinding {
                file: display_file.clone(),
                line: line_no,
                uca_id,
                message: String::from(
                    "UCA row missing required Boundary Test and Glue Bite columns",
                ),
            });
            continue;
        }
        if cols.len() != 9 {
            findings.push(HazardFinding {
                file: display_file.clone(),
                line: line_no,
                uca_id,
                message: format!(
                    "UCA row has {} columns (expected 9 with Boundary Test and Glue Bite)",
                    cols.len()
                ),
            });
            continue;
        }
        uca_count += 1;
        let hazard_cell = cols[3];
        let status = cols[4];
        let kind = cols[5];
        let anchor_clean = cols[6].trim_matches('`').trim();
        let boundary_clean = cols[7].trim_matches('`').trim();
        let bite_clean = cols[8].trim_matches('`').trim();

        if !seen_ucas.insert(uca_id.clone()) {
            findings.push(HazardFinding {
                file: display_file.clone(),
                line: line_no,
                uca_id: uca_id.clone(),
                message: String::from("duplicate UCA identifier"),
            });
        }

        let linked_hazards: Vec<&str> = hazard_cell
            .split(',')
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .collect();
        if linked_hazards.is_empty() {
            findings.push(HazardFinding {
                file: display_file.clone(),
                line: line_no,
                uca_id: uca_id.clone(),
                message: String::from("missing hazard link"),
            });
        }
        for h in linked_hazards {
            if !hazards.contains(h) {
                findings.push(HazardFinding {
                    file: display_file.clone(),
                    line: line_no,
                    uca_id: uca_id.clone(),
                    message: format!("references unknown hazard '{h}'"),
                });
            }
        }

        if !ALLOWED_KINDS.contains(&kind) {
            findings.push(HazardFinding {
                file: display_file.clone(),
                line: line_no,
                uca_id: uca_id.clone(),
                message: format!("invalid mitigation kind '{kind}'"),
            });
        }

        if is_unlinked(anchor_clean) {
            findings.push(HazardFinding {
                file: display_file.clone(),
                line: line_no,
                uca_id,
                message: format!("unlinked mitigation anchor '{}'", cols[6]),
            });
            continue;
        }

        if status == "LIVE" {
            if let Err(err) = check_symbol_anchor(root, anchor_clean, false) {
                findings.push(HazardFinding {
                    file: display_file.clone(),
                    line: line_no,
                    uca_id: uca_id.clone(),
                    message: format!("LIVE mitigation {err}"),
                });
            }
            if is_unlinked(boundary_clean) {
                findings.push(HazardFinding {
                    file: display_file.clone(),
                    line: line_no,
                    uca_id: uca_id.clone(),
                    message: String::from("LIVE row missing Boundary Test"),
                });
            } else if let Err(err) = check_symbol_anchor(root, boundary_clean, true) {
                findings.push(HazardFinding {
                    file: display_file.clone(),
                    line: line_no,
                    uca_id: uca_id.clone(),
                    message: format!("LIVE Boundary Test {err}"),
                });
            }
            if is_unlinked(bite_clean) {
                findings.push(HazardFinding {
                    file: display_file.clone(),
                    line: line_no,
                    uca_id: uca_id.clone(),
                    message: String::from("LIVE row missing Glue Bite"),
                });
            } else if let Some(expect) = bites.get(bite_clean) {
                if is_generic_expect(expect, opts.min_expect_len) {
                    findings.push(HazardFinding {
                        file: display_file.clone(),
                        line: line_no,
                        uca_id: uca_id.clone(),
                        message: format!(
                            "Glue Bite '{bite_clean}' expect '{}' is generic or shorter than min_expect_len {}",
                            expect.trim(),
                            opts.min_expect_len
                        ),
                    });
                }
            } else {
                findings.push(HazardFinding {
                    file: display_file.clone(),
                    line: line_no,
                    uca_id: uca_id.clone(),
                    message: format!("Glue Bite '{bite_clean}' not found in quality/bites*.toml"),
                });
            }
        } else if is_planned_status(status) {
            if !anchor_clean.contains('/') {
                findings.push(HazardFinding {
                    file: display_file.clone(),
                    line: line_no,
                    uca_id,
                    message: format!(
                        "PLANNED mitigation anchor '{anchor_clean}' must name a concrete target path"
                    ),
                });
            }
        } else {
            findings.push(HazardFinding {
                file: display_file.clone(),
                line: line_no,
                uca_id,
                message: format!("status '{status}' must be 'LIVE' or 'PLANNED(#<issue>)'"),
            });
        }
    }

    if uca_count == 0 && findings.is_empty() {
        findings.push(HazardFinding {
            file: display_file.clone(),
            line: 1,
            uca_id: String::from("STPA"),
            message: String::from("no Unsafe Control Actions (UCA-*) declared"),
        });
    }

    HazardsReport {
        ok: findings.is_empty(),
        stpa_file: display_file,
        hazards_count: hazards.len(),
        uca_count,
        findings,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::{HazardsOptions, check_symbol_anchor, evaluate_hazards, symbol_declared_in_file};

    static SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "rq-hazards-{tag}-{}-{stamp}-{id}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    fn write_rel(root: &Path, rel: &str, content: &str) {
        let p = root.join(rel);
        let _ = p.parent().map(fs::create_dir_all);
        let _ = fs::write(p, content);
    }

    #[test]
    fn symbol_declared_covers_all_supported_languages() {
        assert!(!symbol_declared_in_file("a.rs", "", "fn x() {}"));
        assert!(symbol_declared_in_file(
            "crates/a/src/lib.rs",
            "guard_tx",
            "// fn fake()\npub fn guard_tx() {}\n"
        ));
        assert!(!symbol_declared_in_file(
            "crates/a/src/lib.rs",
            "guard_tx",
            "fn guard_tx_extra() {}\n// fn guard_tx()\n"
        ));
        assert!(symbol_declared_in_file(
            "oracle.py",
            "check_nav",
            "# def check_nav():\ndef check_nav(x):\n    pass\n"
        ));
        assert!(symbol_declared_in_file(
            "spec.lean",
            "conserves",
            "-- theorem conserves\ntheorem Spec.conserves : True := by trivial\n"
        ));
        assert!(!symbol_declared_in_file(
            "spec.lean",
            "missing",
            "theorem other : True := by trivial\n"
        ));
        assert!(symbol_declared_in_file(
            "spec.tla",
            "TypeOK",
            "Other == TRUE\nTypeOK == TRUE\n"
        ));
        assert!(symbol_declared_in_file(
            "spec.tla",
            "TypeOK",
            "TypeOK(x) == x > 0\n"
        ));
        assert!(!symbol_declared_in_file(
            "spec.tla",
            "TypeOK",
            "Other == TRUE\nTypeOK2 == TRUE\nTypeOK(x\n"
        ));
        assert!(symbol_declared_in_file(
            "web/app.ts",
            "renders order",
            "it('renders order', () => {});\n"
        ));
        assert!(symbol_declared_in_file(
            "web/app.tsx",
            "OrderView",
            "export function OrderView() {}\n"
        ));
        assert!(!symbol_declared_in_file(
            "web/app.ts",
            "missing",
            "const other = 1;\n"
        ));
        assert!(symbol_declared_in_file(
            "pkg/srv.go",
            "Serve",
            "func (s *Server) Serve() {}\n"
        ));
        assert!(symbol_declared_in_file(
            "pkg/srv.go",
            "Config",
            "type Config struct{}\n"
        ));
        assert!(!symbol_declared_in_file(
            "pkg/srv.go",
            "Nope",
            "func Other() {}\n"
        ));
        assert!(symbol_declared_in_file(
            "docs/spec.txt",
            "INV_1",
            "INV_1_extra\nINV_1\n"
        ));
        assert!(!symbol_declared_in_file(
            "docs/spec.txt",
            "INV_1",
            "INV_1_extra\n"
        ));
        assert!(symbol_declared_in_file("notes.txt", "α", "β α γ"));
        assert!(symbol_declared_in_file(
            "crates/a/src/lib.rs",
            "α_fn",
            "fn α_fn() {}\n"
        ));
        assert!(!symbol_declared_in_file(
            "crates/a/src/lib.rs",
            "α_fn",
            "let x = α_fn_2;\n"
        ));
    }

    #[test]
    fn check_symbol_anchor_validates_syntax_files_and_boundary_paths() {
        let dir = temp_dir("anchor");
        write_rel(&dir, "src/lib.rs", "pub fn live_fn() {}\n");
        write_rel(&dir, "tests/boundary.rs", "fn boundary_test() {}\n");
        let _ = fs::create_dir_all(dir.join("src/dir_not_file.rs"));
        let _ = fs::write(dir.join("src/bad_utf8.rs"), [0xff_u8, 0xfe]);

        assert!(check_symbol_anchor(&dir, "src/lib.rs::live_fn", false).is_ok());
        assert!(check_symbol_anchor(&dir, "tests/boundary.rs::boundary_test", true).is_ok());
        assert!(check_symbol_anchor(&dir, "no_colons", false).is_err());
        assert!(check_symbol_anchor(&dir, "src/lib.rs::", false).is_err());
        assert!(check_symbol_anchor(&dir, "src/lib.rs::live_fn", true).is_err());
        assert!(check_symbol_anchor(&dir, "src/missing.rs::live_fn", false).is_err());
        assert!(check_symbol_anchor(&dir, "src/dir_not_file.rs::x", false).is_err());
        assert!(check_symbol_anchor(&dir, "src/bad_utf8.rs::x", false).is_err());
        assert!(check_symbol_anchor(&dir, "src/lib.rs::missing_fn", false).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn evaluate_hazards_passes_green_and_catches_all_fault_classes() {
        let dir = temp_dir("full");
        let missing = evaluate_hazards(&dir, &HazardsOptions::default());
        assert!(!missing.ok);
        assert!(missing.format_text().contains("missing STPA hazard matrix"));
        assert!(missing.to_json().contains("\"ok\":false"));

        write_rel(&dir, "docs/safety/stpa.md", "# Empty\n| A | B |\n");
        let no_haz = evaluate_hazards(&dir, &HazardsOptions::default());
        assert!(!no_haz.ok);
        assert!(no_haz.format_text().contains("no System Hazards"));

        write_rel(
            &dir,
            "docs/safety/stpa.md",
            "| H-1 | Loss of funds | Severity 1 |\n",
        );
        let no_uca = evaluate_hazards(&dir, &HazardsOptions::default());
        assert!(!no_uca.ok);
        assert!(no_uca.format_text().contains("no Unsafe Control Actions"));

        write_rel(
            &dir,
            "crates/core/src/lib.rs",
            "pub fn enforce_limit() {}\n",
        );
        write_rel(
            &dir,
            "crates/core/tests/limit_boundary.rs",
            "fn rejects_over_limit() {}\n",
        );
        write_rel(
            &dir,
            "quality/bites.toml",
            "[[bite]]\nname = \"limit-bite\"\nexpect = \"limit_exceeded_err\"\n",
        );
        write_rel(
            &dir,
            "quality/bites.d/extra.toml",
            "[[bite]]\nname = \"short-bite\"\nexpect = \"FAIL\"\n[[bite]]\nexpect = \"unnamed\"\n",
        );
        write_rel(&dir, "quality/bites.d/bad.toml", "not valid toml = [");
        write_rel(
            &dir,
            "docs/safety/stpa.md",
            "# STPA\n| H-1 | Loss of funds | High |\n\
| UCA-1 | Transfer | Overdraw | H-1 | LIVE | type-constraint | `crates/core/src/lib.rs::enforce_limit` | `crates/core/tests/limit_boundary.rs::rejects_over_limit` | `limit-bite` |\n\
| UCA-2 | Audit | Skip | H-1 | PLANNED(#42) | gate | `crates/core/src/audit.rs` | `-` | `-` |\n",
        );
        let green = evaluate_hazards(&dir, &HazardsOptions::default());
        assert!(green.ok);
        assert_eq!(green.hazards_count, 1);
        assert_eq!(green.uca_count, 2);
        assert!(green.format_text().contains("hazards: green"));
        assert!(green.to_json().contains("\"ok\":true"));

        let abs_opts = HazardsOptions {
            stpa_file: dir.join("docs/safety/stpa.md"),
            min_expect_len: 6,
        };
        assert!(evaluate_hazards(&dir, &abs_opts).ok);

        write_rel(
            &dir,
            "docs/safety/stpa.md",
            "| H-1 | Loss | High |\n\
| UCA-1 | A | B | H-1 | LIVE | gate | a | \n\
| UCA-2 | A | B | H-1 | LIVE | gate | a | b | c | d |\n\
| UCA-3 | A | B |  | LIVE | bogus | - | - | - |\n\
| UCA-3 | A | B | H-99 | LIVE | gate | `crates/core/src/lib.rs::nope` | `-` | `-` |\n\
| UCA-4 | A | B | H-1 | LIVE | gate | `crates/core/src/lib.rs::enforce_limit` | `crates/core/src/lib.rs::enforce_limit` | `short-bite` |\n\
| UCA-5 | A | B | H-1 | LIVE | gate | `crates/core/src/lib.rs::enforce_limit` | `crates/core/tests/limit_boundary.rs::rejects_over_limit` | `missing-bite` |\n\
| UCA-6 | A | B | H-1 | PLANNED(#7) | gate | `no_slash` | `-` | `-` |\n\
| UCA-7 | A | B | H-1 | BROKEN | gate | `crates/core/src/lib.rs::enforce_limit` | `-` | `-` |\n",
        );
        let bad = evaluate_hazards(&dir, &HazardsOptions::default());
        assert!(!bad.ok);
        let txt = bad.format_text();
        assert!(txt.contains("missing required Boundary Test"));
        assert!(txt.contains("has 10 columns"));
        assert!(txt.contains("duplicate UCA identifier"));
        assert!(txt.contains("missing hazard link"));
        assert!(txt.contains("unknown hazard 'H-99'"));
        assert!(txt.contains("invalid mitigation kind 'bogus'"));
        assert!(txt.contains("unlinked mitigation anchor"));
        assert!(txt.contains("LIVE row missing Boundary Test"));
        assert!(txt.contains("LIVE row missing Glue Bite"));
        assert!(txt.contains("must point to an integration test"));
        assert!(txt.contains("generic or shorter than min_expect_len"));
        assert!(txt.contains("not found in quality/bites*.toml"));
        assert!(txt.contains("concrete target path"));
        assert!(txt.contains("must be 'LIVE' or 'PLANNED"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn regression_boundary_path_traversal_and_case_insensitive_generic_expect() {
        assert!(!super::is_boundary_test_path("tests/../src/lib.rs"));
        assert!(!super::is_boundary_test_path(
            "crates/a/tests/../../src/lib.rs"
        ));
        assert!(!super::is_boundary_test_path("/tests/abs.rs"));
        assert!(super::is_boundary_test_path("e2e/smoke.ts"));
        assert!(super::is_generic_expect("failed", 4));
        assert!(super::is_generic_expect("FAILED", 4));
        assert!(super::is_generic_expect("Error", 4));
        assert!(!super::is_generic_expect("limit_exceeded_err", 6));
    }
}
