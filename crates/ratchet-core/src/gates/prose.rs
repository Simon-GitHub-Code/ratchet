use std::collections::BTreeMap;
use std::path::Path;

use super::common::{
    GateOutcome, base_commit, changed_paths, git_raw, git_show, glob_match, read_text_file,
    split_nul, tracked_paths,
};
use super::markers::DiffGateOptions;
use super::pins::is_pinned_workflow_uses_line;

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

const HASH_DIRECTIVES: [&str; 12] = [
    "noqa",
    "pragma",
    "type:",
    "glossary: allow",
    "pyright:",
    "mypy:",
    "pylint:",
    "ruff:",
    "fmt:",
    "isort:",
    "nosec",
    "coverage:",
];

const SLASH_DIRECTIVES: [&str; 9] = [
    "eslint-disable",
    "@ts-expect-error",
    "@ts-ignore",
    "@ts-nocheck",
    "biome-ignore",
    "nolint",
    "go:",
    "glossary: allow",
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
        if after_hash.starts_with('[') || after_hash.starts_with("![") {
            return true;
        }
        false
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
        if let Some(diff) = git_raw(root, &args) {
            problems.extend(scan_added_comments_in_diff(&diff));
        }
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
            if let Some(text) = git_show(root, "", &path) {
                problems.extend(scan_file_comments(&path, &text));
            }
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
