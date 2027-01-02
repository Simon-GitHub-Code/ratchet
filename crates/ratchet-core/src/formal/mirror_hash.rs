use std::fs;
use std::path::Path;

use crate::crypto::sha256_hex;

use super::audit::{AuditFinding, normalize_rel, parse_backticked_items};
use super::verdict::UnknownReason;

#[must_use]
pub fn normalize_mirror_tokens(source: &str) -> Vec<String> {
    let bytes = source.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;
    let mut block_depth = 0_usize;
    while i < bytes.len() {
        let ch = bytes[i];
        let nxt = bytes.get(i + 1).copied();
        if block_depth > 0 {
            if ch == b'/' && nxt == Some(b'*') {
                block_depth += 1;
                i += 2;
            } else if ch == b'*' && nxt == Some(b'/') {
                block_depth -= 1;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if ch.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if ch == b'/' && nxt == Some(b'/') {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if ch == b'/' && nxt == Some(b'*') {
            block_depth = 1;
            i += 2;
            continue;
        }
        if ch == b'"' {
            let start = i;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i = (i + 2).min(bytes.len());
                } else if bytes[i] == b'"' {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            tokens.push(source[start..i].to_owned());
            continue;
        }
        if ch.is_ascii_alphanumeric() || ch == b'_' {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            tokens.push(source[start..i].to_owned());
            continue;
        }
        let c = source[i..].chars().next().unwrap_or('\0');
        tokens.push(c.to_string());
        i += c.len_utf8();
    }
    tokens
}

fn slice_symbol_tokens<'a>(tokens: &'a [String], sym: &str) -> Option<&'a [String]> {
    const DECL_KWS: &[&str] = &["fn", "struct", "enum", "trait", "type", "def", "function"];
    let mut start = None;
    for idx in 0..tokens.len() {
        let kw = tokens[idx].as_str();
        if DECL_KWS.contains(&kw) && tokens.get(idx + 1).is_some_and(|t| t == sym) {
            start = Some(idx);
            break;
        }
    }
    let s = start?;
    let mut i = s;
    let mut brace_depth = 0_usize;
    let mut saw_brace = false;
    while i < tokens.len() {
        match tokens[i].as_str() {
            "{" => {
                saw_brace = true;
                brace_depth += 1;
            }
            "}" if saw_brace => {
                brace_depth = brace_depth.saturating_sub(1);
                if brace_depth == 0 {
                    return Some(&tokens[s..=i]);
                }
            }
            ";" if !saw_brace => {
                return Some(&tokens[s..=i]);
            }
            _ => {}
        }
        i += 1;
    }
    Some(&tokens[s..])
}

#[must_use]
pub fn compute_mirror_ast_hash(source: &str, symbol: Option<&str>) -> String {
    let tokens = normalize_mirror_tokens(source);
    let canonical = if let Some(sym) = symbol {
        slice_symbol_tokens(&tokens, sym)
            .map_or_else(|| format!("missing:{sym}"), |sl| sl.join(" "))
    } else {
        tokens.join(" ")
    };
    sha256_hex(canonical.as_bytes())
}

#[must_use]
pub fn parse_binding_mirror_hashes(binding_text: &str) -> Vec<(String, Option<String>, String)> {
    let mut in_section = false;
    let mut out = Vec::new();
    for line in binding_text.lines() {
        let trimmed = line.trim();
        if let Some(h2) = trimmed.strip_prefix("## ") {
            in_section = h2.trim().eq_ignore_ascii_case("Formal verification");
            continue;
        }
        if trimmed.starts_with("# ") {
            in_section = false;
            continue;
        }
        if !in_section {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("- Mirror-Hashes:") {
            out.extend(parse_backticked_items(rest).into_iter().filter_map(|item| {
                let (spec, hash) = item.split_once('=')?;
                let h = hash.trim().to_ascii_lowercase();
                let (file_raw, sym) = spec.split_once("::").map_or_else(
                    || (spec.trim(), None),
                    |(f, s)| {
                        (
                            f.trim(),
                            (!s.trim().is_empty()).then(|| s.trim().to_owned()),
                        )
                    },
                );
                (!file_raw.is_empty() && !h.is_empty()).then(|| (normalize_rel(file_raw), sym, h))
            }));
        }
    }
    out
}

pub fn audit_mirror_ast_hashes(
    root: &Path,
    specs: &[(String, Option<String>, String)],
    findings: &mut Vec<AuditFinding>,
) {
    for (rel_path, sym, expected) in specs {
        let target = root.join(rel_path);
        let Ok(src) = fs::read_to_string(&target) else {
            findings.push(AuditFinding {
                check: String::from("mirror-ast-hash"),
                reason: UnknownReason::DriftedMirrors,
                message: format!("mirrored file missing on disk: '{rel_path}'"),
            });
            continue;
        };
        let actual = compute_mirror_ast_hash(&src, sym.as_deref());
        let valid_hex = expected.len() == 64 && expected.bytes().all(|b| b.is_ascii_hexdigit());
        if !valid_hex || actual != *expected {
            let label = sym
                .as_deref()
                .map_or_else(|| rel_path.clone(), |s| format!("{rel_path}::{s}"));
            findings.push(AuditFinding {
                check: String::from("mirror-ast-hash"),
                reason: UnknownReason::DriftedMirrors,
                message: format!(
                    "mirror AST hash drifted for '{label}' (expected {expected}, got {actual})"
                ),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static MH_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let seq = MH_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("ratchet-mh-{tag}-{}-{seq}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn mirror_ast_hash_ignores_comments_and_whitespace_but_catches_logic_and_strings() {
        let v1 = "/* outer /* nested */ comment */\n// line\npub fn add(a: i64, b: i64) -> i64 {\n  let q = \"SELECT 1;\";\n  a + b\n}\n";
        let v2 =
            "pub fn add(  a:i64,b:i64 ) -> i64 { let q = \"SELECT 1;\";\n // trailing\n a + b }\n";
        let v3_body = "pub fn add(a: i64, b: i64) -> i64 { let q = \"SELECT 1;\"; a - b }\n";
        let v4_sig = "pub fn add(a: i32, b: i64) -> i64 { let q = \"SELECT 1;\"; a + b }\n";
        let v5_str = "pub fn add(a: i64, b: i64) -> i64 { let q = \"SELECT 2;\"; a + b }\n";
        assert_eq!(
            compute_mirror_ast_hash(v1, Some("add")),
            compute_mirror_ast_hash(v2, Some("add"))
        );
        assert_eq!(
            compute_mirror_ast_hash(v1, None),
            compute_mirror_ast_hash(v2, None)
        );
        assert_ne!(
            compute_mirror_ast_hash(v1, Some("add")),
            compute_mirror_ast_hash(v3_body, Some("add"))
        );
        assert_ne!(
            compute_mirror_ast_hash(v1, Some("add")),
            compute_mirror_ast_hash(v4_sig, Some("add"))
        );
        assert_ne!(
            compute_mirror_ast_hash(v1, Some("add")),
            compute_mirror_ast_hash(v5_str, Some("add"))
        );
        assert_ne!(
            compute_mirror_ast_hash(v1, Some("missing_fn")),
            compute_mirror_ast_hash(v1, Some("add"))
        );
        assert_eq!(
            compute_mirror_ast_hash("fn f() { let s = \"a\\\"b\";", Some("f")),
            compute_mirror_ast_hash("fn f() { let s = \"a\\\"b\";", Some("f"))
        );
        assert_eq!(
            compute_mirror_ast_hash("type Alias = i32;", Some("Alias")),
            compute_mirror_ast_hash("type Alias = i32;\n", Some("Alias"))
        );
        assert_eq!(
            compute_mirror_ast_hash("fn nested() { { let x = 1; } }", Some("nested")),
            compute_mirror_ast_hash("fn nested() { { let x = 1; } }\n", Some("nested"))
        );
        let h_file = compute_mirror_ast_hash(v1, None);
        let h_sym = compute_mirror_ast_hash(v1, Some("add"));
        let binding = format!(
            "# Title\n## Other\n- Mirror-Hashes: `skip.rs={h_file}`\n## Formal verification\n- Mirror-Hashes: `a.rs::add={h_sym}`, `b.rs={h_file}`\n"
        );
        let parsed = parse_binding_mirror_hashes(&binding);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].1.as_deref(), Some("add"));
        assert_eq!(parsed[1].1, None);

        let root = temp_dir("audit");
        let _ = fs::write(root.join("a.rs"), v2);
        let _ = fs::write(root.join("b.rs"), v2);
        let mut ok_findings = Vec::new();
        audit_mirror_ast_hashes(&root, &parsed, &mut ok_findings);
        assert_eq!(ok_findings.len(), 0);

        let _ = fs::write(root.join("a.rs"), v3_body);
        let _ = fs::remove_file(root.join("b.rs"));
        let mut bad_findings = Vec::new();
        audit_mirror_ast_hashes(&root, &parsed, &mut bad_findings);
        assert_eq!(bad_findings.len(), 2);
        assert_eq!(bad_findings[0].reason, UnknownReason::DriftedMirrors);
        let mut bad_hex = Vec::new();
        audit_mirror_ast_hashes(
            &root,
            &[(String::from("a.rs"), None, String::from("not-hex"))],
            &mut bad_hex,
        );
        assert_eq!(bad_hex.len(), 1);
        let _ = fs::remove_dir_all(&root);
    }
}
