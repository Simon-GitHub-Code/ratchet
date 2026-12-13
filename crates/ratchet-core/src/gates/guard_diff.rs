use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use super::common::{
    BINDING_PATH, GateOutcome, MANIFEST_PATH, THRESHOLDS_PATH, base_commit, changed_paths,
    commit_subjects, default_branches, extract_backticks, git_raw, git_show, git_trimmed,
    markdown_bullets, markdown_section, markdown_tables, matches_any, read_text_file, split_nul,
};
use crate::CONFIG_FILENAME;
use crate::toml::{TomlValue, parse_toml};

#[derive(Default)]
pub struct GuardDiffOptions {
    pub base: Option<String>,
    pub annotate: bool,
    pub fail_if_present: bool,
    pub fail_unless_additive: bool,
    pub summary: Option<PathBuf>,
}

struct GuardEntry {
    name: String,
    paths: Vec<String>,
    exclude: Vec<String>,
    additive: bool,
}

fn parse_guard_sections(text: &str, sections: &[&str]) -> Vec<GuardEntry> {
    let Ok(parsed) = parse_toml(text) else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    for &section in sections {
        let Some(items) = parsed.get(section).and_then(TomlValue::as_array) else {
            continue;
        };
        entries.extend(
            items
                .iter()
                .filter_map(TomlValue::as_table)
                .filter_map(|tbl| {
                    let name = tbl.get("name").and_then(TomlValue::as_str)?;
                    let paths = tbl.get("paths").and_then(TomlValue::as_string_list)?;
                    let exclude = tbl
                        .get("exclude")
                        .and_then(TomlValue::as_string_list)
                        .unwrap_or_default();
                    let additive = tbl.get("edit").and_then(TomlValue::as_str) == Some("append")
                        || tbl.get("mode").and_then(TomlValue::as_str) == Some("additive");
                    (!paths.is_empty()).then(|| GuardEntry {
                        name: name.to_owned(),
                        paths,
                        exclude,
                        additive,
                    })
                }),
        );
    }
    entries
}

fn parse_adr_filename(name: &str) -> Option<u32> {
    let stem = name.strip_suffix(".md")?;
    let (digits, slug) = stem.split_once('-')?;
    if digits.len() != 4 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if slug.is_empty()
        || slug.starts_with('-')
        || slug.ends_with('-')
        || slug.contains("--")
        || !slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return None;
    }
    digits.parse::<u32>().ok()
}

fn highest_adr_number_at_base(root: &Path, merge_base: &str) -> u32 {
    let raw = git_raw(
        root,
        &[
            "ls-tree",
            "--full-tree",
            "-z",
            "--name-only",
            merge_base,
            "docs/adr/",
        ],
    )
    .unwrap_or_default();
    split_nul(&raw)
        .into_iter()
        .filter_map(|p| {
            let fname = p.rsplit('/').next()?;
            let lead: String = fname.chars().take_while(char::is_ascii_digit).collect();
            lead.parse::<u32>().ok()
        })
        .max()
        .unwrap_or(0)
}

fn additive_record_note(root: &Path, merge_base: &str, path: &str) -> String {
    let Some(after) = read_text_file(&root.join(path)) else {
        return String::from("not additive: it is deleted");
    };
    let before = git_show(root, merge_base, path);
    if let Some(name) = path.strip_prefix("docs/adr/")
        && !name.contains('/')
    {
        if before.is_some() {
            return String::from(
                "not additive: it changes a decision record the default branch already holds",
            );
        }
        let Some(number) = parse_adr_filename(name) else {
            return format!("not additive: {name} is not named NNNN-<slug>.md");
        };
        let highest = highest_adr_number_at_base(root, merge_base);
        if number <= highest {
            return format!(
                "not additive: its number {number:04} is not above {highest:04}, the highest at the merge base"
            );
        }
        let lower = after.to_ascii_lowercase();
        if lower.contains("relaxes:") {
            return String::from(
                "not additive: it carries a Relaxes: line, and relaxing a ratchet is the owner's",
            );
        }
        if lower.contains("supersed") || lower.contains("superced") {
            return String::from(
                "not additive: it speaks of superseding, and superseding a decision record is the owner's",
            );
        }
        let Some(title) = after
            .lines()
            .find_map(|l| l.strip_prefix("# ").map(str::trim))
            .filter(|t| !t.is_empty())
        else {
            return String::from("not additive: it has no '# ' title");
        };
        return format!("additions: ADR {number:04} {title}");
    }
    if path == "GLOSSARY.md" {
        let Some(old) = before else {
            return String::from(
                "not additive: it creates a glossary, and a new vocabulary is the owner's",
            );
        };
        let old_lines: Vec<&str> = old.lines().filter(|l| !l.trim().is_empty()).collect();
        let new_lines: Vec<&str> = after.lines().filter(|l| !l.trim().is_empty()).collect();
        let mut kept = 0;
        for line in &new_lines {
            if kept < old_lines.len() && *line == old_lines[kept] {
                kept += 1;
            }
        }
        if kept < old_lines.len() {
            return String::from("not additive: it changes or drops existing glossary lines");
        }
        return String::from("additions: glossary");
    }
    if path.starts_with("tests/ground-truth/") {
        if before.is_some() {
            return String::from(
                "not additive: ground-truth fixtures are immutable once committed",
            );
        }
        return format!("additions: ground-truth fixture {path}");
    }
    if path.starts_with("tests/contracts/")
        || path.starts_with("tests/regressions/")
        || path.starts_with("tests/acceptance/")
    {
        let Some(old) = before else {
            return format!("additions: contract test {path}");
        };
        let old_lines: Vec<&str> = old.lines().filter(|l| !l.trim().is_empty()).collect();
        let new_lines: Vec<&str> = after.lines().filter(|l| !l.trim().is_empty()).collect();
        let mut kept = 0;
        for line in &new_lines {
            if kept < old_lines.len() && *line == old_lines[kept] {
                kept += 1;
            }
        }
        if kept < old_lines.len() {
            return String::from("not additive: modifies or removes existing contract test lines");
        }
        let added = new_lines.len().saturating_sub(old_lines.len());
        return if added == 0 {
            String::from("additions: none")
        } else {
            format!("additions: {added} line(s) added to {path}")
        };
    }
    let file_name = path.rsplit('/').next().unwrap_or(path);
    format!(
        "not additive: {file_name} is neither a GLOSSARY.md nor a record under docs/adr/ nor a test contract"
    )
}

fn resolve_default_base_ref(root: &Path, explicit: Option<&str>) -> String {
    if let Some(b) = explicit {
        return b.to_owned();
    }
    let candidates = default_branches(root);
    for cand in &candidates {
        let spec = format!("{cand}^{{commit}}");
        if git_trimmed(root, &["rev-parse", "--verify", "--quiet", &spec]).is_some() {
            return cand.clone();
        }
    }
    candidates
        .into_iter()
        .next()
        .unwrap_or(String::from("main"))
}

fn escape_annotation(text: &str) -> String {
    text.replace('%', "%25")
        .replace('\r', "%0D")
        .replace('\n', "%0A")
}

fn render_guard_summary_md(matches: &[(String, String)], base_ref: &str) -> String {
    if matches.is_empty() {
        return format!(
            "## Guard paths\n\nNo guard path changed against the merge base with `{base_ref}`.\n"
        );
    }
    let mut out = format!(
        "## :warning: {} guard path(s) changed\n\nAgainst the merge base with `{base_ref}`.\n\n| Path | Group |\n| --- | --- |\n",
        matches.len()
    );
    for (path, group) in matches {
        let escaped = path.replace('`', "'").replace('|', "\\|");
        let _ = writeln!(out, "| `{escaped}` | {group} |");
    }
    out
}

#[must_use]
pub fn run_guard_diff(root: &Path, options: &GuardDiffOptions) -> GateOutcome {
    let base_ref = resolve_default_base_ref(root, options.base.as_deref());
    let Some(merge_base) = git_trimmed(root, &["merge-base", &base_ref, "HEAD"])
        .filter(|s| !s.is_empty())
        .or_else(|| base_commit(root, options.base.as_deref()))
    else {
        return GateOutcome {
            gate: String::from("guard-diff"),
            passed: true,
            lines: Vec::new(),
            summary: Some(format!(
                "no guard path changed against the merge base with {base_ref}"
            )),
        };
    };

    let mut entries = Vec::new();
    if let Some(text) = git_show(root, &merge_base, MANIFEST_PATH) {
        entries.extend(parse_guard_sections(&text, &["group", "door"]));
    }
    if let Some(text) = read_text_file(&root.join(MANIFEST_PATH)) {
        entries.extend(parse_guard_sections(&text, &["group", "door"]));
    }
    if let Some(text) = git_show(root, &merge_base, CONFIG_FILENAME) {
        entries.extend(parse_guard_sections(&text, &["guard"]));
    }
    if let Some(text) = read_text_file(&root.join(CONFIG_FILENAME)) {
        entries.extend(parse_guard_sections(&text, &["guard"]));
    }

    let changed = changed_paths(root, &merge_base);
    let mut matches: Vec<(String, String, bool)> = Vec::new();
    for path in changed {
        if let Some(entry) = entries.iter().find(|e| {
            matches_any(&path, &e.paths)
                && (e.exclude.is_empty() || !matches_any(&path, &e.exclude))
        }) {
            matches.push((path, entry.name.clone(), entry.additive));
        }
    }

    let mut notes: BTreeMap<String, String> = BTreeMap::new();
    for (path, _, is_additive) in &matches {
        if *is_additive {
            notes.insert(path.clone(), additive_record_note(root, &merge_base, path));
        }
    }

    let plain_matches: Vec<(String, String)> = matches
        .iter()
        .map(|(p, g, _)| (p.clone(), g.clone()))
        .collect();

    if let Some(summary_path) = &options.summary {
        let md = render_guard_summary_md(&plain_matches, &base_ref);
        let _ = summary_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(fs::create_dir_all);
        let _ = OpenOptions::new()
            .create(true)
            .append(true)
            .open(summary_path)
            .and_then(|mut file| file.write_all(md.as_bytes()));
    }

    let mut lines = Vec::new();
    for (path, group, _) in &matches {
        lines.push(format!("{group}\t{path}"));
        if let Some(note) = notes.get(path) {
            lines.push(format!("  {note}"));
        }
    }
    if options.annotate {
        for (path, group, _) in &matches {
            lines.push(format!(
                "::error title=Guard path changed ({group})::{}",
                escape_annotation(path)
            ));
        }
    }
    let summary = if matches.is_empty() {
        Some(format!(
            "no guard path changed against the merge base with {base_ref}"
        ))
    } else {
        None
    };
    let non_additive_present = matches
        .iter()
        .any(|(path, _, _)| !notes.get(path).is_some_and(|n| n.starts_with("additions:")));
    let passed = !((options.fail_if_present && !matches.is_empty())
        || (options.fail_unless_additive && non_additive_present));
    GateOutcome {
        gate: String::from("guard-diff"),
        passed,
        lines,
        summary,
    }
}

const RECORD_GLOBS: [&str; 6] = [
    "**/*.md",
    "**/*.markdown",
    "docs/features/**/verdict.json",
    "quality/owed.toml",
    "quality/snapshots/**",
    ".mise/locks/**",
];

const ADOPTION_PREFIX: &str = "chore(method): adopt";

#[derive(Default)]
pub struct ChangeSizeOptions {
    pub base: Option<String>,
    pub enforce_pre_deployed: bool,
    pub strict: bool,
}

#[derive(Default)]
pub struct SetCeilingsOptions {
    pub decision_points: Option<usize>,
    pub architecture_parts: Option<usize>,
    pub product_files: Option<usize>,
    pub product_files_hard: Option<usize>,
    pub product_lines: Option<usize>,
    pub product_lines_hard: Option<usize>,
    pub test_lines: Option<usize>,
}

fn replace_ceilings_change_section(text: &str, body: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut replaced = false;
    let mut in_section = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed == "[ceilings.change]" && !replaced {
            in_section = true;
            out.push(body.trim_end_matches('\n').to_owned());
            replaced = true;
            continue;
        }
        if in_section {
            if trimmed.starts_with('[') {
                in_section = false;
                out.push(String::new());
                out.push(line.to_owned());
            }
            continue;
        }
        out.push(line.to_owned());
    }
    if replaced {
        let mut rendered = out.join("\n");
        while rendered.ends_with('\n') {
            rendered.pop();
        }
        rendered.push('\n');
        rendered
    } else if text.trim().is_empty() {
        body.to_owned()
    } else {
        format!("{}\n\n{body}", text.trim_end_matches('\n'))
    }
}

/// Record `[ceilings.change]` values into `quality/thresholds.toml`.
///
/// # Errors
/// Returns a usage error string if no ceiling is provided or hard ceilings are below autonomous
/// ceilings, or an I/O error if writing `quality/thresholds.toml` fails.
pub fn run_change_size_set(root: &Path, opts: &SetCeilingsOptions) -> Result<GateOutcome, String> {
    if opts.decision_points.is_none()
        && opts.architecture_parts.is_none()
        && opts.product_files.is_none()
        && opts.product_lines.is_none()
        && opts.test_lines.is_none()
    {
        return Err(String::from(
            "--set needs at least one ceiling (e.g. --decision-points N --architecture-parts N)",
        ));
    }
    let files_bad = opts
        .product_files_hard
        .is_some_and(|hard| opts.product_files.is_none_or(|soft| hard < soft));
    let lines_bad = opts
        .product_lines_hard
        .is_some_and(|hard| opts.product_lines.is_none_or(|soft| hard < soft));
    if files_bad || lines_bad {
        return Err(String::from(
            "hard ceilings cannot be below autonomous ceilings",
        ));
    }

    let pairs = [
        ("decision_points", opts.decision_points),
        ("architecture_parts", opts.architecture_parts),
        ("product_files", opts.product_files),
        ("product_files_hard", opts.product_files_hard),
        ("product_lines", opts.product_lines),
        ("product_lines_hard", opts.product_lines_hard),
        ("test_lines", opts.test_lines),
    ];
    let mut rows = vec![String::from("[ceilings.change]")];
    for (key, value) in pairs {
        if let Some(v) = value {
            rows.push(format!("{key} = {v}"));
        }
    }
    let mut body = rows.join("\n");
    body.push('\n');

    let path = root.join(THRESHOLDS_PATH);
    path.parent()
        .map_or(Ok(()), fs::create_dir_all)
        .map_err(|e| format!("failed to create dir: {e}"))?;
    let current = read_text_file(&path).unwrap_or_default();
    let updated = replace_ceilings_change_section(&current, &body);
    fs::write(&path, updated).map_err(|e| format!("failed to write {THRESHOLDS_PATH}: {e}"))?;

    let mut items = Vec::new();
    if let Some(v) = opts.decision_points {
        items.push(format!("{v} decision points"));
    }
    if let Some(v) = opts.architecture_parts {
        items.push(format!("{v} architecture parts"));
    }
    if let Some(v) = opts.product_files {
        let hard_note = opts
            .product_files_hard
            .map_or_else(String::new, |h| format!(" (hard {h})"));
        items.push(format!("{v} product files{hard_note}"));
    }
    if let Some(v) = opts.product_lines {
        let hard_note = opts
            .product_lines_hard
            .map_or_else(String::new, |h| format!(" (hard {h})"));
        items.push(format!("{v} product lines{hard_note}"));
    }
    if let Some(v) = opts.test_lines {
        items.push(format!("{v} test lines"));
    }
    Ok(GateOutcome {
        gate: String::from("change-size"),
        passed: true,
        lines: Vec::new(),
        summary: Some(format!(
            "change-size: ceilings recorded, {}",
            items.join(", ")
        )),
    })
}

#[derive(Default)]
struct ChangeCeilings {
    product_files: Option<usize>,
    product_lines: Option<usize>,
    test_lines: Option<usize>,
    product_files_hard: Option<usize>,
    product_lines_hard: Option<usize>,
    decision_points: Option<usize>,
    architecture_parts: Option<usize>,
}

impl ChangeCeilings {
    const fn recorded(&self) -> bool {
        self.product_files.is_some()
            || self.product_lines.is_some()
            || self.test_lines.is_some()
            || self.product_files_hard.is_some()
            || self.product_lines_hard.is_some()
            || self.decision_points.is_some()
            || self.architecture_parts.is_some()
    }
}

#[derive(Default)]
struct ChangeSizeMetrics {
    product_files: usize,
    product_lines: usize,
    product_deleted: usize,
    test_lines: usize,
    decision_points_added: usize,
    decision_points_removed: usize,
    parts_touched: usize,
}

impl ChangeSizeMetrics {
    fn net_product_lines(&self) -> isize {
        isize::try_from(self.product_lines).unwrap_or(isize::MAX)
            - isize::try_from(self.product_deleted).unwrap_or(isize::MAX)
    }

    fn decision_points_delta(&self) -> isize {
        isize::try_from(self.decision_points_added).unwrap_or(isize::MAX)
            - isize::try_from(self.decision_points_removed).unwrap_or(isize::MAX)
    }

    fn is_net_negative_refactor(&self) -> bool {
        self.product_files > 0 && self.net_product_lines() <= 0 && self.decision_points_delta() <= 0
    }
}

fn parse_non_neg_usize(val: &TomlValue) -> Option<usize> {
    val.as_i64().and_then(|n| usize::try_from(n).ok())
}

fn load_change_ceilings(root: &Path) -> (ChangeCeilings, Vec<String>) {
    let mut problems = Vec::new();
    let mut table: BTreeMap<String, TomlValue> = BTreeMap::new();
    if let Some(text) = read_text_file(&root.join(THRESHOLDS_PATH))
        && let Ok(parsed) = parse_toml(&text)
        && let Some(change) = parsed
            .get("ceilings")
            .and_then(|v| v.get("change"))
            .and_then(TomlValue::as_table)
    {
        table.clone_from(change);
    }
    if table.is_empty()
        && let Some(text) = read_text_file(&root.join(CONFIG_FILENAME))
        && let Ok(parsed) = parse_toml(&text)
        && let Some(ceilings) = parsed.get("ceilings").and_then(TomlValue::as_table)
    {
        if let Some(change) = ceilings.get("change").and_then(TomlValue::as_table) {
            table.clone_from(change);
        }
        for key in ["decision_points", "architecture_parts"] {
            if !table.contains_key(key)
                && let Some(val) = ceilings.get(key)
            {
                table.insert(String::from(key), val.clone());
            }
        }
    }
    let all_keys = [
        "product_files",
        "product_lines",
        "test_lines",
        "product_files_hard",
        "product_lines_hard",
        "decision_points",
        "architecture_parts",
        "files",
        "lines",
    ];
    for key in all_keys {
        if let Some(val) = table.get(key)
            && parse_non_neg_usize(val).is_none()
        {
            problems.push(format!(
                "ceilings.change.{key}: is not a non-negative integer"
            ));
        }
    }
    let get_key = |primary: &str, legacy: Option<&str>| -> Option<usize> {
        table
            .get(primary)
            .or_else(|| legacy.and_then(|l| table.get(l)))
            .and_then(parse_non_neg_usize)
    };
    let ceilings = ChangeCeilings {
        product_files: get_key("product_files", Some("files")),
        product_lines: get_key("product_lines", Some("lines")),
        test_lines: get_key("test_lines", None),
        product_files_hard: get_key("product_files_hard", None),
        product_lines_hard: get_key("product_lines_hard", None),
        decision_points: get_key("decision_points", None),
        architecture_parts: get_key("architecture_parts", None),
    };
    if let (Some(soft), Some(hard)) = (ceilings.product_files, ceilings.product_files_hard)
        && hard < soft
    {
        problems.push(format!(
            "ceilings.change.product_files_hard: {hard} is below ceilings.change.product_files ({soft})"
        ));
    }
    if let (Some(soft), Some(hard)) = (ceilings.product_lines, ceilings.product_lines_hard)
        && hard < soft
    {
        problems.push(format!(
            "ceilings.change.product_lines_hard: {hard} is below ceilings.change.product_lines ({soft})"
        ));
    }
    (ceilings, problems)
}

fn strip_strings_and_comments(line: &str) -> String {
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if matches!(b, b'"' | b'\'' | b'`') {
            let quote = b;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i += 2;
                } else if bytes[i] == quote {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            out.push(' ');
        } else if b == b'#' || (b == b'/' && bytes.get(i + 1) == Some(&b'/')) {
            break;
        } else if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            out.push(' ');
        } else {
            let ch = line[i..].chars().next().unwrap_or(' ');
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn count_decision_points(line: &str) -> usize {
    let cleaned = strip_strings_and_comments(line);
    let bytes = cleaned.as_bytes();
    let mut count = 0;
    let mut i = 0;
    while i < bytes.len() {
        if (bytes[i] == b'&' && bytes.get(i + 1) == Some(&b'&'))
            || (bytes[i] == b'|' && bytes.get(i + 1) == Some(&b'|'))
        {
            count += 1;
            i += 2;
        } else if bytes[i] == b'?' {
            count += 1;
            i += if bytes.get(i + 1) == Some(&b'?') {
                2
            } else {
                1
            };
        } else if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = &cleaned[start..i];
            if matches!(
                word,
                "if" | "elif" | "for" | "while" | "match" | "case" | "catch" | "except"
            ) {
                count += 1;
            }
        } else {
            i += 1;
        }
    }
    count
}

fn parse_binding_test_and_generated(binding: &str) -> (Vec<String>, Vec<String>) {
    let Some(section) = markdown_section(binding, "## Test paths") else {
        return (Vec::new(), Vec::new());
    };
    let bullets = markdown_bullets(&section);
    let extract_list = |key: &str| -> Vec<String> {
        bullets
            .get(key)
            .filter(|v| {
                let plain = v.trim_matches(|c| c == '`' || c == ' ');
                !v.starts_with('<') && !plain.to_ascii_lowercase().starts_with("none:")
            })
            .map(|v| extract_backticks(v))
            .unwrap_or_default()
    };
    (extract_list("Tests"), extract_list("Generated"))
}

fn parse_architecture_parts(root: &Path, binding: Option<&str>) -> Vec<Vec<String>> {
    if let Some(doc) = binding
        && let Some(section) = markdown_section(doc, "## Architecture")
        && let Some(table) = markdown_tables(&section).into_iter().next()
    {
        let parts: Vec<Vec<String>> = table
            .rows
            .iter()
            .filter_map(|row| row.get(1))
            .map(|cell| extract_backticks(cell))
            .filter(|globs| !globs.is_empty())
            .collect();
        if !parts.is_empty() {
            return parts;
        }
    }
    if let Some(text) = read_text_file(&root.join(CONFIG_FILENAME))
        && let Ok(parsed) = parse_toml(&text)
        && let Some(parts_arr) = parsed
            .get("architecture")
            .and_then(|v| v.get("part"))
            .and_then(TomlValue::as_array)
    {
        return parts_arr
            .iter()
            .filter_map(TomlValue::as_table)
            .filter_map(|t| t.get("paths").and_then(TomlValue::as_string_list))
            .filter(|g| !g.is_empty())
            .collect();
    }
    Vec::new()
}

fn binding_is_deployed(root: &Path, binding: Option<&str>) -> bool {
    if let Some(doc) = binding
        && crate::triggers::parse_life_events(doc).contains("deployed")
    {
        return true;
    }
    read_text_file(&root.join(CONFIG_FILENAME))
        .and_then(|t| parse_toml(&t).ok())
        .and_then(|p| {
            p.get("project")
                .and_then(|v| v.get("lifecycle"))
                .and_then(TomlValue::as_str)
                .map(|s| s == "deployed")
        })
        .unwrap_or(false)
}

fn is_skipped_path(path: &str, generated: &[String]) -> bool {
    let records: Vec<String> = RECORD_GLOBS.iter().map(|&s| String::from(s)).collect();
    matches_any(path, &records) || matches_any(path, generated)
}

fn measure_change_size(root: &Path, base: &str, binding: Option<&str>) -> ChangeSizeMetrics {
    let (test_globs, generated_globs) = binding
        .map(parse_binding_test_and_generated)
        .unwrap_or_default();
    let numstat =
        git_raw(root, &["diff", "--numstat", "--find-renames", "-z", base]).unwrap_or_default();
    let mut fields = numstat.split('\0').peekable();
    let mut metrics = ChangeSizeMetrics::default();
    let mut tracked_product = BTreeSet::new();
    let mut all_product = BTreeSet::new();

    while let Some(entry) = fields.next() {
        if entry.is_empty() {
            break;
        }
        let mut split = entry.splitn(3, '\t');
        let added_s = split.next().unwrap_or("0");
        let deleted_s = split.next().unwrap_or("0");
        let path_part = split.next().unwrap_or("");
        let (old, path) = if path_part.is_empty() {
            let old = fields.next().unwrap_or("");
            let new = fields.next().unwrap_or("");
            (Some(old), new)
        } else {
            (None, path_part)
        };
        if is_skipped_path(path, &generated_globs)
            && old.is_none_or(|o| is_skipped_path(o, &generated_globs))
        {
            continue;
        }
        let added = added_s.parse::<usize>().unwrap_or(0);
        let deleted = deleted_s.parse::<usize>().unwrap_or(0);
        if matches_any(path, &test_globs) {
            metrics.test_lines += added;
        } else {
            metrics.product_files += 1;
            metrics.product_lines += added;
            metrics.product_deleted += deleted;
            tracked_product.insert(path.to_owned());
            all_product.insert(path.to_owned());
        }
    }

    let untracked = git_raw(
        root,
        &[
            "ls-files",
            "--others",
            "--exclude-standard",
            "--full-name",
            "-z",
            ":/",
        ],
    )
    .unwrap_or_default();
    for path in split_nul(&untracked) {
        if is_skipped_path(&path, &generated_globs) {
            continue;
        }
        let lines: Vec<String> = read_text_file(&root.join(&path))
            .map(|t| t.lines().map(String::from).collect())
            .unwrap_or_default();
        if matches_any(&path, &test_globs) {
            metrics.test_lines += lines.len();
        } else {
            metrics.product_files += 1;
            metrics.product_lines += lines.len();
            metrics.decision_points_added += lines
                .iter()
                .map(|l| count_decision_points(l))
                .sum::<usize>();
            all_product.insert(path);
        }
    }

    let (diff_added, diff_removed) = diff_decision_points(root, base, &tracked_product);
    metrics.decision_points_added += diff_added;
    metrics.decision_points_removed += diff_removed;

    let parts = parse_architecture_parts(root, binding);
    metrics.parts_touched = parts
        .iter()
        .filter(|globs| all_product.iter().any(|p| matches_any(p, globs)))
        .count();

    metrics
}

fn diff_decision_points(
    root: &Path,
    base: &str,
    tracked_product: &BTreeSet<String>,
) -> (usize, usize) {
    if tracked_product.is_empty() {
        return (0, 0);
    }
    let diff = git_raw(
        root,
        &[
            "-c",
            "core.quotepath=false",
            "diff",
            "-U0",
            "--find-renames",
            "--no-color",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            base,
        ],
    )
    .unwrap_or_default();
    let mut added = 0;
    let mut removed = 0;
    let mut old_path: Option<String> = None;
    let mut new_path: Option<String> = None;
    let mut active = false;
    for line in diff.lines() {
        if line.starts_with("diff --git ") {
            old_path = None;
            new_path = None;
            active = false;
        } else if line.starts_with("@@ ") {
            let target = new_path.as_deref().or(old_path.as_deref());
            active = target.is_some_and(|t| tracked_product.contains(t));
        } else if active && let Some(text) = line.strip_prefix('+') {
            added += count_decision_points(text);
        } else if active && let Some(text) = line.strip_prefix('-') {
            removed += count_decision_points(text);
        } else if !active && let Some(rest) = line.strip_prefix("--- a/") {
            old_path = Some(rest.to_owned());
        } else if !active && let Some(rest) = line.strip_prefix("+++ b/") {
            new_path = Some(rest.to_owned());
        }
    }
    (added, removed)
}

fn describe_size(size: &ChangeSizeMetrics, limits: &ChangeCeilings) -> String {
    let dp_cap = limits
        .decision_points
        .map_or_else(|| String::from("no ceiling"), |c| format!("ceiling {c}"));
    let parts_cap = limits
        .architecture_parts
        .map_or_else(|| String::from("no ceiling"), |c| format!("ceiling {c}"));
    let files_cap = limits
        .product_files
        .map_or_else(String::new, |c| format!(" (ceiling {c})"));
    let lines_cap = limits
        .product_lines
        .map_or_else(String::new, |c| format!(", ceiling {c}"));
    format!(
        "change-size: {} decision points added (delta {:+}) ({dp_cap}), {} architecture parts touched ({parts_cap}), {} product files{files_cap}, {} product lines added ({:+} net{lines_cap}), {} test lines added",
        size.decision_points_added,
        size.decision_points_delta(),
        size.parts_touched,
        size.product_files,
        size.product_lines,
        size.net_product_lines(),
        size.test_lines,
    )
}

fn evaluate_change_ceilings(
    size: &ChangeSizeMetrics,
    limits: &ChangeCeilings,
    deployed: bool,
    strict: bool,
    base: &str,
    mut lines: Vec<String>,
) -> GateOutcome {
    if !deployed {
        lines.push(String::from(
            "change-size: pre-deployed (no life:deployed in binding); size reported only",
        ));
        return GateOutcome {
            gate: String::from("change-size"),
            passed: true,
            lines,
            summary: None,
        };
    }
    let mut hard_problems = Vec::new();
    let checks = [
        (
            "decision points",
            "added",
            size.decision_points_added,
            limits.decision_points,
        ),
        (
            "architecture parts",
            "touched",
            size.parts_touched,
            limits.architecture_parts,
        ),
        (
            "product files",
            "changed",
            size.product_files,
            limits.product_files,
        ),
        (
            "product lines",
            "added",
            size.product_lines,
            limits.product_lines,
        ),
    ];
    for (name, unit, value, ceiling) in checks {
        if let Some(cap) = ceiling
            && value > cap
        {
            if strict {
                hard_problems.push(format!("{name}: {value} {unit}, over ceiling {cap}"));
            } else {
                lines.push(format!(
                    "change-size: warning: {name}: {value} {unit}, over autonomous ceiling {cap}; passes green, escalates to merge: owner (ADR 0124)"
                ));
            }
        }
    }
    let mut outcome = GateOutcome::report("change-size", hard_problems, Some(base));
    lines.extend(outcome.lines);
    outcome.lines = lines;
    outcome
}

#[must_use]
pub fn run_change_size(root: &Path, options: &ChangeSizeOptions) -> GateOutcome {
    let (limits, config_problems) = load_change_ceilings(root);
    if !config_problems.is_empty() {
        return GateOutcome::report("change-size", config_problems, None);
    }
    let Some(base) = base_commit(root, options.base.as_deref()) else {
        return GateOutcome {
            gate: String::from("change-size"),
            passed: true,
            lines: Vec::new(),
            summary: Some(String::from("change-size: no base commit yet")),
        };
    };
    let binding =
        git_show(root, &base, BINDING_PATH).or_else(|| read_text_file(&root.join(BINDING_PATH)));
    let size = measure_change_size(root, &base, binding.as_deref());
    let mut lines = vec![describe_size(&size, &limits)];
    if !limits.recorded() {
        lines.push(String::from(
            "change-size: no ceiling recorded in quality/thresholds.toml or ratchet.toml",
        ));
        return GateOutcome {
            gate: String::from("change-size"),
            passed: true,
            lines,
            summary: None,
        };
    }
    let subjects = commit_subjects(root, &base, "HEAD");
    if !subjects.is_empty() && subjects.iter().all(|s| s.starts_with(ADOPTION_PREFIX)) {
        lines.push(String::from(
            "change-size: the adoption commit is exempt; carry the size in the PR's Criticism",
        ));
        return GateOutcome {
            gate: String::from("change-size"),
            passed: true,
            lines,
            summary: None,
        };
    }
    if size.is_net_negative_refactor() {
        lines.push(format!(
            "change-size: net-negative refactor (net {:+} product lines, {:+} decision points); exempt",
            size.net_product_lines(),
            size.decision_points_delta()
        ));
        return GateOutcome {
            gate: String::from("change-size"),
            passed: true,
            lines,
            summary: None,
        };
    }
    let deployed = options.enforce_pre_deployed || binding_is_deployed(root, binding.as_deref());
    evaluate_change_ceilings(&size, &limits, deployed, options.strict, &base, lines)
}
