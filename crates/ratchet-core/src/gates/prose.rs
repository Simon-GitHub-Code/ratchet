use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read as _;
use std::path::Path;

use super::common::{
    BINDING_PATH, GateOutcome, base_commit, changed_paths, extract_backticks, git_raw, git_show,
    glob_match, markdown_bullets, markdown_section, markdown_tables, matches_any, read_text_file,
    split_nul, tracked_paths,
};
use super::markers::DiffGateOptions;
use super::pins::is_pinned_workflow_uses_line;
use crate::owed;

pub const GLOSSARY_FILE: &str = "GLOSSARY.md";
const ALLOW_MARKER: &str = "glossary: allow";
const DOC_EXTENSIONS: [&str; 4] = [".md", ".txt", ".rst", ".adoc"];
const COMMENT_SKIP_EXTENSIONS: [&str; 5] = [".md", ".markdown", ".txt", ".rst", ".adoc"];
const COMMENT_SKIP_GLOBS: [&str; 6] = [
    "docs/features/**/verdict.json",
    "quality/snapshots/**",
    "Cargo.lock",
    "uv.lock",
    "package-lock.json",
    "yarn.lock",
];

const HASH_DIRECTIVES: [&str; 13] = [
    "noqa",
    "pragma",
    "type:",
    "glossary: allow",
    "ratchet:waive",
    "pyright:",
    "mypy:",
    "pylint:",
    "ruff:",
    "fmt:",
    "isort:",
    "nosec",
    "coverage:",
];

const SLASH_DIRECTIVES: [&str; 10] = [
    "eslint-disable",
    "@ts-expect-error",
    "@ts-ignore",
    "@ts-nocheck",
    "biome-ignore",
    "nolint",
    "go:",
    "glossary: allow",
    "ratchet:waive",
    "rustfmt::",
];

fn is_document(path: &str) -> bool {
    let base = path.rsplit('/').next().unwrap_or(path);
    !base.starts_with("GLOSSARY") && DOC_EXTENSIONS.iter().any(|ext| path.ends_with(ext))
}

fn is_scanned_for_prose(path: &str) -> bool {
    let base = path.rsplit('/').next().unwrap_or(path);
    !base.starts_with("GLOSSARY")
}

fn strip_inline_code(line: &str) -> String {
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let start = i;
            while i < bytes.len() && bytes[i] == b'`' {
                i += 1;
            }
            let tick_len = i - start;
            let mut j = i;
            let mut closed = None;
            while j < bytes.len() {
                if bytes[j] == b'`' {
                    let close_start = j;
                    while j < bytes.len() && bytes[j] == b'`' {
                        j += 1;
                    }
                    if j - close_start == tick_len {
                        closed = Some(j);
                        break;
                    }
                } else {
                    j += 1;
                }
            }
            if let Some(end) = closed {
                out.push(' ');
                i = end;
            } else {
                out.push_str(&line[start..i]);
            }
        } else {
            let ch = line[i..].chars().next().unwrap_or('\0');
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn parse_fence(line: &str) -> Option<(char, usize, &str)> {
    let trimmed = line.trim_start_matches([' ', '\t']);
    let first = trimmed.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&c| c == first).count();
    if count < 3 {
        return None;
    }
    Some((first, count, &trimmed[count..]))
}

fn extract_prose_comment(line: &str) -> Option<&str> {
    let markers = ["<!--", "//", "/*", "--", "#", "*"];
    let bytes = line.as_bytes();
    let mut best: Option<(usize, usize)> = None;
    for marker in markers {
        let mut offset = 0;
        while let Some(rel) = line[offset..].find(marker) {
            let idx = offset + rel;
            let boundary_ok = idx == 0 || bytes[idx - 1].is_ascii_whitespace();
            if boundary_ok {
                let candidate = (idx, idx + marker.len());
                if best.is_none_or(|(b_idx, _)| candidate.0 < b_idx) {
                    best = Some(candidate);
                }
                break;
            }
            offset = idx + 1;
        }
    }
    best.map(|(_, after)| line[after..].trim_start())
}

fn parse_avoided_words(glossary: &str) -> BTreeMap<String, String> {
    let mut words = BTreeMap::new();
    let mut term = String::from("?");
    for raw_line in glossary.lines() {
        let line = raw_line.trim();
        if let Some(inner) = line.strip_prefix("**").and_then(|s| s.strip_suffix("**:")) {
            inner.clone_into(&mut term);
        } else if let Some(rest) = line.strip_prefix("_Avoid_:") {
            for word in rest.split(',') {
                let cleaned = word
                    .trim()
                    .trim_matches(|c| matches!(c, '`' | '*' | '_'))
                    .to_ascii_lowercase();
                if !cleaned.is_empty() && !cleaned.starts_with('<') {
                    words.entry(cleaned).or_insert_with(|| term.clone());
                }
            }
        }
    }
    words
}

fn is_word_or_hyphen(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_' || ch == '-'
}

struct ProseHit {
    path: String,
    line: usize,
    word: String,
    term: String,
}

fn scan_prose_file(
    path: &str,
    text: &str,
    words: &BTreeMap<String, String>,
    sorted_keys: &[String],
) -> Vec<ProseHit> {
    let doc = is_document(path);
    let mut fence: Option<(char, usize)> = None;
    let mut hits = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let line_no = idx + 1;
        if doc {
            if let Some((ch, len, rest)) = parse_fence(line) {
                match fence {
                    None => {
                        if ch == '~' || !rest.contains('`') {
                            fence = Some((ch, len));
                            continue;
                        }
                    }
                    Some((f_ch, f_len)) if ch == f_ch && len >= f_len && rest.trim().is_empty() => {
                        fence = None;
                        continue;
                    }
                    Some(_) => {}
                }
            }
            if fence.is_some() {
                continue;
            }
        }
        if line.contains(ALLOW_MARKER) {
            continue;
        }
        let raw = if doc {
            line
        } else {
            extract_prose_comment(line).unwrap_or("")
        };
        if raw.is_empty() {
            continue;
        }
        let subject = strip_inline_code(raw);
        let lower = subject.to_ascii_lowercase();
        let mut cursor = 0;
        while cursor < lower.len() {
            let mut matched: Option<(usize, &str)> = None;
            for key in sorted_keys {
                if let Some(rel) = lower[cursor..].find(key.as_str()) {
                    let pos = cursor + rel;
                    let end = pos + key.len();
                    let before_ok = lower[..pos]
                        .chars()
                        .next_back()
                        .is_none_or(|c| !is_word_or_hyphen(c));
                    let after_ok = lower[end..]
                        .chars()
                        .next()
                        .is_none_or(|c| !is_word_or_hyphen(c));
                    if before_ok
                        && after_ok
                        && matched.is_none_or(|(m_pos, m_key)| {
                            pos < m_pos || (pos == m_pos && key.len() > m_key.len())
                        })
                    {
                        matched = Some((pos, key.as_str()));
                    }
                }
            }
            let Some((pos, key)) = matched else {
                break;
            };
            let end = pos + key.len();
            let orig_word = subject.get(pos..end).unwrap_or(key).to_owned();
            let term = words.get(key).map_or("?", String::as_str).to_owned();
            hits.push(ProseHit {
                path: path.to_owned(),
                line: line_no,
                word: orig_word,
                term,
            });
            cursor = end;
        }
    }
    hits
}

fn renamed_files(root: &Path, base: &str) -> BTreeMap<String, String> {
    let raw = git_raw(root, &["diff", "-M", "--name-status", "-z", base]).unwrap_or_default();
    let fields: Vec<&str> = raw.split('\0').collect();
    let mut moved = BTreeMap::new();
    let mut i = 0;
    while i < fields.len() && !fields[i].is_empty() {
        let status = fields[i];
        if status.starts_with('R') && i + 2 < fields.len() {
            moved.insert(fields[i + 2].to_owned(), fields[i + 1].to_owned());
            i += 3;
        } else {
            i += 2;
        }
    }
    moved
}

#[must_use]
pub fn run_prose(root: &Path, explicit_base: Option<&str>) -> GateOutcome {
    let Some(glossary) = read_text_file(&root.join(GLOSSARY_FILE)) else {
        return GateOutcome::report("prose", vec![format!("{GLOSSARY_FILE}: missing")], None);
    };
    let words = parse_avoided_words(&glossary);
    if words.is_empty() {
        return GateOutcome::report("prose", Vec::new(), None);
    }
    let mut sorted_keys: Vec<String> = words.keys().cloned().collect();
    sorted_keys.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));

    let base = base_commit(root, explicit_base);
    let paths = base
        .as_deref()
        .map_or_else(|| tracked_paths(root), |rev| changed_paths(root, rev));
    let moved = base
        .as_deref()
        .map_or_else(BTreeMap::new, |rev| renamed_files(root, rev));

    let mut problems = Vec::new();
    for path in paths {
        if !is_scanned_for_prose(&path) {
            continue;
        }
        let Some(text) = read_text_file(&root.join(&path)) else {
            continue;
        };
        let now_hits = scan_prose_file(&path, &text, &words, &sorted_keys);
        if now_hits.is_empty() {
            continue;
        }
        let old_path = moved.get(&path).map_or(path.as_str(), String::as_str);
        let earlier_text = base
            .as_deref()
            .and_then(|rev| git_show(root, rev, old_path))
            .unwrap_or_default();
        let earlier_hits = scan_prose_file(old_path, &earlier_text, &words, &sorted_keys);
        let mut earlier_counts: BTreeMap<String, usize> = BTreeMap::new();
        for hit in earlier_hits {
            *earlier_counts
                .entry(hit.word.to_ascii_lowercase())
                .or_insert(0) += 1;
        }
        let mut current_counts: BTreeMap<String, usize> = BTreeMap::new();
        for hit in &now_hits {
            *current_counts
                .entry(hit.word.to_ascii_lowercase())
                .or_insert(0) += 1;
        }
        for hit in now_hits {
            let key = hit.word.to_ascii_lowercase();
            let now_n = current_counts.get(&key).copied().unwrap_or(0);
            let old_n = earlier_counts.get(&key).copied().unwrap_or(0);
            if now_n > old_n {
                problems.push(format!(
                    "{}:{}: '{}' is on the Avoid list of '{}'",
                    hit.path, hit.line, hit.word, hit.term
                ));
            }
        }
    }
    GateOutcome::report("prose", problems, None)
}

#[derive(Clone, Copy)]
enum CommentStyle {
    Hash,
    Slash,
    Both,
}

fn comment_style_for_path(path: &str) -> CommentStyle {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    let name = Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::to_ascii_lowercase);
    if matches!(
        ext.as_deref(),
        Some("py" | "sh" | "bash" | "zsh" | "toml" | "yml" | "yaml" | "rb")
    ) || matches!(name.as_deref(), Some("justfile" | "dockerfile"))
    {
        CommentStyle::Hash
    } else if matches!(
        ext.as_deref(),
        Some(
            "rs" | "js"
                | "mjs"
                | "cjs"
                | "ts"
                | "tsx"
                | "jsx"
                | "go"
                | "c"
                | "h"
                | "cpp"
                | "java"
                | "zig"
        )
    ) {
        CommentStyle::Slash
    } else {
        CommentStyle::Both
    }
}

fn skip_comment_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    COMMENT_SKIP_EXTENSIONS
        .iter()
        .any(|ext| lower.ends_with(ext))
        || COMMENT_SKIP_GLOBS.iter().any(|g| glob_match(path, g))
}

fn find_line_comment(line: &str, style: CommentStyle) -> Option<(&str, bool)> {
    let bytes = line.as_bytes();
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if b == b'\\' && q != b'\'' {
                escaped = true;
            } else if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if matches!(b, b'"' | b'\'' | b'`') {
            quote = Some(b);
            i += 1;
            continue;
        }
        if matches!(style, CommentStyle::Hash | CommentStyle::Both) && b == b'#' {
            return Some((&line[i..], true));
        }
        if matches!(style, CommentStyle::Slash | CommentStyle::Both)
            && b == b'/'
            && bytes.get(i + 1) == Some(&b'/')
        {
            let is_url = i > 0 && bytes[i - 1] == b':';
            if !is_url {
                return Some((&line[i..], false));
            }
        }
        i += 1;
    }
    None
}

fn is_allowed_comment(
    path: &str,
    line_no: usize,
    full_line: &str,
    comment: &str,
    is_hash: bool,
) -> bool {
    if is_hash {
        if line_no == 1 && comment.starts_with("#!") {
            return true;
        }
        if is_pinned_workflow_uses_line(path, full_line) {
            return true;
        }
        let body = comment.trim_start_matches('#').trim_start();
        let lower = body.to_ascii_lowercase();
        if HASH_DIRECTIVES.iter().any(|d| lower.starts_with(d)) {
            return true;
        }
        let after_hash = comment.strip_prefix('#').unwrap_or("");
        after_hash.starts_with('[') || after_hash.starts_with("![")
    } else {
        let body = comment.trim_start_matches('/').trim_start();
        let lower = body.to_ascii_lowercase();
        SLASH_DIRECTIVES.iter().any(|d| lower.starts_with(d))
    }
}

fn parse_hunk_new_start(header: &str) -> Option<usize> {
    let plus_pos = header.find('+')?;
    let after = &header[plus_pos + 1..];
    let num_str: String = after.chars().take_while(char::is_ascii_digit).collect();
    num_str.parse::<usize>().ok()
}

fn scan_added_comments_in_diff(diff: &str) -> Vec<String> {
    let mut problems = Vec::new();
    let mut current_path: Option<String> = None;
    let mut current_line: usize = 0;
    for raw_line in diff.lines() {
        if raw_line.starts_with("diff --git ") {
            current_path = None;
        } else if let Some(rest) = raw_line.strip_prefix("+++ b/") {
            current_path = Some(rest.to_owned());
        } else if raw_line.starts_with("+++ /dev/null") {
            current_path = None;
        } else if raw_line.starts_with("@@ ") {
            current_line = parse_hunk_new_start(raw_line).unwrap_or(1);
        } else if let Some(added) = raw_line.strip_prefix('+')
            && let Some(ref path) = current_path
        {
            if !skip_comment_path(path) {
                let style = comment_style_for_path(path);
                if let Some((comment, is_hash)) = find_line_comment(added, style)
                    && !is_allowed_comment(path, current_line, added, comment, is_hash)
                {
                    problems.push(format!(
                        "{path}:{current_line}: a comment no tool reads: '{}'",
                        comment.trim()
                    ));
                }
            }
            current_line += 1;
        }
    }
    problems
}

fn scan_file_comments(path: &str, text: &str) -> Vec<String> {
    if skip_comment_path(path) {
        return Vec::new();
    }
    let style = comment_style_for_path(path);
    let mut problems = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let line_no = idx + 1;
        if let Some((comment, is_hash)) = find_line_comment(line, style)
            && !is_allowed_comment(path, line_no, line, comment, is_hash)
        {
            problems.push(format!(
                "{path}:{line_no}: a comment no tool reads: '{}'",
                comment.trim()
            ));
        }
    }
    problems
}

#[must_use]
pub fn run_comments(root: &Path, options: &DiffGateOptions) -> GateOutcome {
    let base = base_commit(root, options.base.as_deref());
    let mut problems = Vec::new();
    if let Some(ref rev) = base {
        let mut args = vec![
            "-c",
            "core.quotepath=false",
            "diff",
            "-U0",
            "--no-color",
            "--src-prefix=a/",
            "--dst-prefix=b/",
        ];
        if options.staged {
            args.push("--cached");
        }
        args.push(rev);
        let diff = git_raw(root, &args).unwrap_or_default();
        problems.extend(scan_added_comments_in_diff(&diff));
        if !options.staged {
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
                if let Some(text) = read_text_file(&root.join(&path)) {
                    problems.extend(scan_file_comments(&path, &text));
                }
            }
        }
    } else if options.staged {
        let staged = git_raw(root, &["ls-files", "--cached", "-z"]).unwrap_or_default();
        for path in split_nul(&staged) {
            let text = git_show(root, "", &path).unwrap_or_default();
            problems.extend(scan_file_comments(&path, &text));
        }
    } else {
        for path in tracked_paths(root) {
            if let Some(text) = read_text_file(&root.join(&path)) {
                problems.extend(scan_file_comments(&path, &text));
            }
        }
    }
    GateOutcome::report("comments", problems, base.as_deref())
}

const COMMENTS_SECTION: &str = "## Comments";
const ARCHITECTURE_SECTION: &str = "## Architecture";
const GATES_SECTION: &str = "## Gates";
const SUPPRESSIONS_SECTION: &str = "## Suppressions";
const COMMENTS_SNIFF_BYTES: usize = 8000;

fn is_judgeable_comment_file(root: &Path, path: &str) -> bool {
    if Path::new(path)
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("markdown"))
        || glob_match(path, "docs/features/**/verdict.json")
    {
        return false;
    }
    fs::File::open(root.join(path))
        .and_then(|mut file| {
            let mut buf = [0_u8; COMMENTS_SNIFF_BYTES];
            file.read(&mut buf).map(|n| !buf[..n].contains(&0))
        })
        .unwrap_or(false)
}

fn parse_comments_table(binding: &str) -> Vec<(Vec<String>, bool)> {
    let Some(section) = markdown_section(binding, COMMENTS_SECTION) else {
        return Vec::new();
    };
    let mut rows = Vec::new();
    if let Some(table) = markdown_tables(&section).into_iter().find(|t| {
        t.header.len() >= 2
            && t.header[0].trim().eq_ignore_ascii_case("files")
            && t.header[1].trim().eq_ignore_ascii_case("comments")
    }) {
        for row in table.rows {
            let globs = extract_backticks(&row[0]);
            if globs.is_empty() {
                continue;
            }
            let is_listed = row[1].trim().trim_matches('`').trim() == "listed";
            rows.push((globs, is_listed));
        }
    }
    rows
}

#[must_use]
pub fn comments_listed_files(root: &Path) -> Vec<String> {
    let candidates: Vec<String> = git_raw(
        root,
        &[
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "--full-name",
            "-z",
            ":/",
        ],
    )
    .map_or_else(
        || crate::triggers::list_tracked_files(root),
        |raw| {
            let set: BTreeSet<String> = split_nul(&raw).into_iter().collect();
            set.into_iter().collect()
        },
    );

    let binding = read_text_file(&root.join(BINDING_PATH)).unwrap_or_default();
    let table_rows = parse_comments_table(&binding);
    let mut out = Vec::new();
    for path in candidates {
        if !is_judgeable_comment_file(root, &path) {
            continue;
        }
        if table_rows.is_empty() {
            out.push(path);
            continue;
        }
        if let Some((_, is_listed)) = table_rows
            .iter()
            .find(|(globs, _)| matches_any(&path, globs))
            && *is_listed
        {
            out.push(path);
        }
    }
    out
}

#[must_use]
pub fn run_comments_files(
    root: &Path,
    paths: &[String],
    explicit_base: Option<&str>,
) -> GateOutcome {
    let base = base_commit(root, explicit_base);
    let mut problems = Vec::new();
    for path in paths {
        if let Some(text) = read_text_file(&root.join(path)) {
            problems.extend(scan_file_comments(path, &text));
        }
    }
    GateOutcome::report("comments", problems, base.as_deref())
}

#[derive(Debug, Clone, Default)]
pub struct CommentsRecordsOptions {
    pub base: Option<String>,
    pub changed: bool,
    pub record: bool,
    pub paths: Vec<String>,
}

fn binding_plugin_version(binding: &str) -> Option<String> {
    for line in binding.lines() {
        if let Some(rest) = line.trim().strip_prefix("- Ratchet plugin:") {
            let token = rest.split_whitespace().next()?.trim_matches('`');
            if !token.is_empty() && !token.starts_with('<') {
                return Some(token.to_owned());
            }
        }
    }
    None
}

fn comments_bound_in(binding: Option<&str>) -> bool {
    binding.is_some_and(|b| !parse_comments_table(b).is_empty())
}

fn published_interface_globs(binding: &str) -> Vec<String> {
    let gates_bullets = markdown_section(binding, GATES_SECTION)
        .map(|s| markdown_bullets(&s))
        .unwrap_or_default();
    let is_library = gates_bullets
        .get("Application types")
        .is_some_and(|v| extract_backticks(v).iter().any(|t| t == "library"));
    if !is_library {
        return Vec::new();
    }
    let arch_bullets = markdown_section(binding, ARCHITECTURE_SECTION)
        .map(|s| markdown_bullets(&s))
        .unwrap_or_default();
    let Some(val) = arch_bullets.get("Published interface") else {
        return Vec::new();
    };
    if val.trim().trim_matches('`').trim() == "none: not a library" {
        return Vec::new();
    }
    extract_backticks(val)
}

fn binding_suppression_patterns(binding: &str) -> Vec<String> {
    let Some(section) = markdown_section(binding, SUPPRESSIONS_SECTION) else {
        return Vec::new();
    };
    let mut patterns = Vec::new();
    if let Some(table) = markdown_tables(&section).into_iter().find(|t| {
        t.header.len() >= 2
            && t.header[0].trim().eq_ignore_ascii_case("kind")
            && t.header[1].trim().eq_ignore_ascii_case("pattern")
    }) {
        for row in table.rows {
            for pat in extract_backticks(&row[1]) {
                patterns.push(pat);
            }
        }
    }
    patterns
}

pub(super) fn parse_grep_matched_lines(out: &str) -> BTreeSet<(String, usize)> {
    let mut matched = BTreeSet::new();
    for line in out.lines() {
        let mut parts = line.splitn(3, '\0');
        if let (Some(p), Some(num)) = (parts.next(), parts.next())
            && let Ok(n) = num.parse::<usize>()
        {
            matched.insert((p.to_owned(), n));
        }
    }
    matched
}

fn suppression_matched_lines(
    root: &Path,
    paths: &[String],
    patterns: &[String],
) -> BTreeSet<(String, usize)> {
    if paths.is_empty() || patterns.is_empty() {
        return BTreeSet::new();
    }
    let mut args: Vec<String> = vec![
        String::from("grep"),
        String::from("--no-index"),
        String::from("-I"),
        String::from("-n"),
        String::from("-z"),
        String::from("-E"),
    ];
    for pat in patterns {
        args.push(String::from("-e"));
        args.push(pat.clone());
    }
    args.push(String::from("--"));
    args.extend(paths.iter().cloned());
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    git_raw(root, &arg_refs).map_or_else(BTreeSet::new, |out| parse_grep_matched_lines(&out))
}

#[must_use]
pub fn run_comments_records(
    root: &Path,
    lister_output: &str,
    options: &CommentsRecordsOptions,
) -> GateOutcome {
    let base = base_commit(root, options.base.as_deref());
    let binding_now = read_text_file(&root.join(BINDING_PATH));
    let binding_then = base
        .as_deref()
        .and_then(|rev| git_show(root, rev, BINDING_PATH));
    let whole_scope = options.changed
        && comments_bound_in(binding_now.as_deref())
        && (base.is_none() || !comments_bound_in(binding_then.as_deref()));
    if options.record && !whole_scope {
        return GateOutcome::report(
            "comments",
            vec![String::from(
                "comments: refused: only the adoption and the change that first fills the lister record what the gate finds; a later comment is red until it is gone",
            )],
            base.as_deref(),
        );
    }
    let explicit_set: BTreeSet<&str> = options.paths.iter().map(String::as_str).collect();
    let changed_set: Option<BTreeSet<String>> = if options.changed && !whole_scope {
        base.as_deref().map(|rev| {
            let mut set: BTreeSet<String> = changed_paths(root, rev).into_iter().collect();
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
            set.extend(split_nul(&untracked));
            set
        })
    } else {
        None
    };

    let mut records: Vec<(String, usize, String, String)> = Vec::new();
    for raw_line in lister_output.lines() {
        if raw_line.trim().is_empty() {
            continue;
        }
        let fields: Vec<&str> = raw_line.splitn(4, '\t').collect();
        if fields.len() != 4
            || !matches!(fields[2], "comment" | "doc")
            || fields[1].parse::<usize>().is_err_and(|_| true)
        {
            return GateOutcome::report(
                "comments",
                vec![format!(
                    "comments: refused: the lister prints a line that is not a record of path, line, kind and text: '{}'",
                    raw_line.chars().take(80).collect::<String>()
                )],
                base.as_deref(),
            );
        }
        let line_no = fields[1].parse::<usize>().unwrap_or(0);
        if line_no == 0 {
            return GateOutcome::report(
                "comments",
                vec![format!(
                    "comments: refused: the lister reports line 0 of {}",
                    fields[0]
                )],
                base.as_deref(),
            );
        }
        let path = fields[0];
        if !explicit_set.is_empty() && !explicit_set.contains(path) {
            return GateOutcome::report(
                "comments",
                vec![format!(
                    "comments: refused: the lister reports {path}, a file it was not given"
                )],
                base.as_deref(),
            );
        }
        if let Some(ref cset) = changed_set
            && !cset.contains(path)
        {
            continue;
        }
        records.push((
            path.to_owned(),
            line_no,
            fields[2].to_owned(),
            fields[3].to_owned(),
        ));
    }

    let binding = read_text_file(&root.join(BINDING_PATH)).unwrap_or_default();
    let published_globs = published_interface_globs(&binding);
    let supp_patterns = binding_suppression_patterns(&binding);
    let unique_paths: Vec<String> = records
        .iter()
        .map(|(p, _, _, _)| p.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let supp_lines = suppression_matched_lines(root, &unique_paths, &supp_patterns);
    let mut file_lines: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut candidates: Vec<(owed::OwedKey, String)> = Vec::new();

    for (path, line_no, kind, text) in records {
        let trimmed = text.trim();
        if kind == "doc" {
            if matches_any(&path, &published_globs) {
                continue;
            }
            let msg = format!(
                "{path}:{line_no}: a doc comment outside the published interface of a library: '{trimmed}'"
            );
            candidates.push((
                (String::from(owed::COMMENTS_RULE), path, trimmed.to_owned()),
                msg,
            ));
            continue;
        }
        if supp_lines.contains(&(path.clone(), line_no)) {
            continue;
        }
        let lines = file_lines.entry(path.clone()).or_insert_with(|| {
            read_text_file(&root.join(&path))
                .map(|s| s.lines().map(str::to_owned).collect())
                .unwrap_or_default()
        });
        let full_line = lines.get(line_no - 1).map_or("", String::as_str);
        if (line_no == 1 && (trimmed.starts_with("#!") || full_line.starts_with("#!")))
            || is_pinned_workflow_uses_line(&path, full_line)
        {
            continue;
        }
        let body = trimmed.trim_start_matches(['#', '/']).trim_start();
        let lower = body.to_ascii_lowercase();
        if HASH_DIRECTIVES.iter().any(|d| lower.starts_with(d))
            || SLASH_DIRECTIVES.iter().any(|d| lower.starts_with(d))
        {
            continue;
        }
        let msg = format!("{path}:{line_no}: a comment no tool reads: '{trimmed}'");
        candidates.push((
            (String::from(owed::COMMENTS_RULE), path, trimmed.to_owned()),
            msg,
        ));
    }

    let ledger = owed::read_ledger(root);
    let comment_entries: Vec<_> = ledger
        .entries
        .iter()
        .filter(|e| e.rule == owed::COMMENTS_RULE)
        .cloned()
        .collect();
    let keys: Vec<owed::OwedKey> = candidates.iter().map(|(k, _)| k.clone()).collect();
    let (hits, _) = owed::excuse_keys(&keys, &comment_entries);
    if options.record {
        let Some(version) = binding_now.as_deref().and_then(binding_plugin_version) else {
            return GateOutcome::report(
                "comments",
                vec![String::from(
                    "comments: refused: the binding pins no plugin version for an entry to be owed since",
                )],
                base.as_deref(),
            );
        };
        let mut new_entries = ledger.entries;
        let mut added = 0_usize;
        for (((_, path, text), _), excused) in candidates.into_iter().zip(hits) {
            if !excused && !text.is_empty() {
                new_entries.push(owed::OwedEntry::new(
                    owed::COMMENTS_RULE,
                    path,
                    text,
                    version.clone(),
                ));
                added += 1;
            }
        }
        if added > 0
            && let Err(err) = owed::write_ledger(root, &new_entries)
        {
            return GateOutcome::report("comments", vec![err], base.as_deref());
        }
        let mut outcome = GateOutcome::report("comments", Vec::new(), base.as_deref());
        outcome.lines.push(format!(
            "comments: recorded {added} owed since {version} in quality/owed.toml"
        ));
        return outcome;
    }
    let problems: Vec<String> = candidates
        .into_iter()
        .zip(hits)
        .filter_map(|((_, msg), excused)| (!excused).then_some(msg))
        .collect();
    GateOutcome::report("comments", problems, base.as_deref())
}
