use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::common::{
    BINDING_PATH, GateOutcome, SimpleDate, base_commit, extract_backticks, git_raw, git_show,
    markdown_bullets, markdown_section, markdown_tables, matches_any, read_text_file,
    rust_char_literal_end, split_nul, tracked_paths,
};
use super::ops::{
    FileLineage, MultisetDebtItem, MultisetDebtKey, detect_file_lineage,
    evaluate_multiset_ratchet_diff,
};

pub const MARKERS: [&str; 4] = ["TODO", "FIXME", "HACK", "XXX"];
const MARKER_PATTERN: &str = "TODO|FIXME|HACK|XXX";
const SUPPRESSIONS_SECTION: &str = "## Suppressions";
const CHUNK_SIZE: usize = 200;
const MAX_EXPIRES_DAYS: i64 = 30;
const FILE_SCOPE_SYMBOL: &str = "<file-scope>";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiffGateOptions {
    pub base: Option<String>,
    pub staged: bool,
    pub today: Option<SimpleDate>,
}

const fn is_ascii_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn line_has_marker_word(line: &str, marker: &str) -> bool {
    let bytes = line.as_bytes();
    let needle = marker.as_bytes();
    if bytes.len() < needle.len() {
        return false;
    }
    let mut start = 0;
    while let Some(rel) = line[start..].find(marker) {
        let idx = start + rel;
        let before_ok = idx == 0 || !is_ascii_word_byte(bytes[idx - 1]);
        let after_idx = idx + needle.len();
        let after_ok = after_idx == bytes.len() || !is_ascii_word_byte(bytes[after_idx]);
        if before_ok && after_ok {
            return true;
        }
        start = idx + 1;
    }
    false
}

fn tally_marker_lines(output: &str) -> BTreeMap<&'static str, usize> {
    let mut counts: BTreeMap<&'static str, usize> = MARKERS.iter().map(|&m| (m, 0)).collect();
    for line in output.lines() {
        for &marker in &MARKERS {
            if line_has_marker_word(line, marker)
                && let Some(entry) = counts.get_mut(marker)
            {
                *entry += 1;
            }
        }
    }
    counts
}

fn diff_paths_staged(
    root: &Path,
    base: &str,
    in_index: bool,
    outside: Option<&str>,
) -> Vec<String> {
    let filter_flag = if in_index {
        "--diff-filter=d"
    } else {
        "--diff-filter=a"
    };
    let raw = git_raw(
        root,
        &[
            "diff",
            "--cached",
            "--name-only",
            "--no-renames",
            filter_flag,
            "-z",
            base,
        ],
    )
    .unwrap_or_default();
    split_nul(&raw)
        .into_iter()
        .filter(|p| outside != Some(p.as_str()))
        .collect()
}

fn diff_paths_worktree(
    root: &Path,
    base: &str,
    in_tree: bool,
    outside: Option<&str>,
) -> Vec<String> {
    let filter_flag = if in_tree {
        "--diff-filter=d"
    } else {
        "--diff-filter=a"
    };
    let raw = git_raw(
        root,
        &[
            "diff",
            "--name-only",
            "--no-renames",
            filter_flag,
            "-z",
            base,
        ],
    )
    .unwrap_or_default();
    let mut set: BTreeSet<String> = split_nul(&raw)
        .into_iter()
        .filter(|p| outside != Some(p.as_str()))
        .collect();
    if in_tree {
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
        for p in split_nul(&untracked) {
            if outside != Some(p.as_str()) {
                set.insert(p);
            }
        }
    }
    set.into_iter().collect()
}

fn staged_all_paths(root: &Path, outside: Option<&str>) -> Vec<String> {
    let raw = git_raw(root, &["ls-files", "--cached", "-z"]).unwrap_or_default();
    split_nul(&raw)
        .into_iter()
        .filter(|p| outside != Some(p.as_str()))
        .collect()
}

fn marker_counts_for_paths(
    root: &Path,
    paths: &[String],
    rev: Option<&str>,
    staged: bool,
) -> BTreeMap<&'static str, usize> {
    let mut total: BTreeMap<&'static str, usize> = MARKERS.iter().map(|&m| (m, 0)).collect();
    if paths.is_empty() {
        return total;
    }
    for chunk in paths.chunks(CHUNK_SIZE) {
        let mut args: Vec<&str> = vec!["--literal-pathspecs", "grep"];
        if rev.is_none() {
            args.push(if staged { "--cached" } else { "--untracked" });
        }
        args.extend(["-I", "-h", "-E", "-w", "-e", MARKER_PATTERN]);
        if let Some(r) = rev {
            args.push(r);
        }
        args.push("--");
        for path in chunk {
            args.push(path.as_str());
        }
        if let Some(out) = git_raw(root, &args) {
            for (marker, count) in tally_marker_lines(&out) {
                *total.entry(marker).or_insert(0) += count;
            }
        }
    }
    total
}

fn marker_counts_repo(root: &Path) -> BTreeMap<&'static str, usize> {
    let args = [
        "grep",
        "-I",
        "-h",
        "-E",
        "-w",
        "--untracked",
        MARKER_PATTERN,
        "--",
        ".",
    ];
    let out = git_raw(root, &args).unwrap_or_default();
    tally_marker_lines(&out)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CommentSyntax {
    Slash { rust: bool },
    Hash,
}

fn comment_syntax_for_path(path: &str) -> Option<CommentSyntax> {
    let p = Path::new(path);
    if matches!(
        p.file_name().and_then(|n| n.to_str()),
        Some("justfile" | "Makefile" | "Dockerfile" | "Containerfile")
    ) {
        return Some(CommentSyntax::Hash);
    }
    let ext = p.extension().and_then(|e| e.to_str())?.to_ascii_lowercase();
    match ext.as_str() {
        "rs" => Some(CommentSyntax::Slash { rust: true }),
        "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "go" | "c" | "cc" | "cpp" | "h" | "hpp"
        | "java" | "kt" | "swift" | "cs" | "css" | "scss" => {
            Some(CommentSyntax::Slash { rust: false })
        }
        "py" | "sh" | "bash" | "zsh" | "toml" | "yml" | "yaml" | "rb" | "r" => {
            Some(CommentSyntax::Hash)
        }
        _ => None,
    }
}

fn expires_syntax_for_path(path: &str) -> Option<CommentSyntax> {
    if path.starts_with("quality/snapshots/") || path.starts_with(".ratchet/") {
        return None;
    }
    comment_syntax_for_path(path)
}

fn skip_rust_raw_string(bytes: &[u8], r_idx: usize) -> Option<usize> {
    let mut j = r_idx + 1;
    while j < bytes.len() && bytes[j] == b'#' {
        j += 1;
    }
    if bytes.get(j) != Some(&b'"') {
        return None;
    }
    let hashes = j - (r_idx + 1);
    j += 1;
    while j < bytes.len() {
        if bytes[j] == b'"'
            && j + 1 + hashes <= bytes.len()
            && bytes[j + 1..j + 1 + hashes].iter().all(|&c| c == b'#')
        {
            return Some(j + 1 + hashes);
        }
        j += 1;
    }
    Some(bytes.len())
}

fn scan_block_comment_close(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = start;
    while i + 1 < bytes.len() {
        if bytes[i] == b'*' && bytes[i + 1] == b'/' {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn extract_comment_slices<'a>(
    line: &'a str,
    syntax: CommentSyntax,
    in_block_comment: &mut bool,
) -> Vec<&'a str> {
    let bytes = line.as_bytes();
    let mut slices = Vec::new();
    let mut i = 0;
    let is_slash = matches!(syntax, CommentSyntax::Slash { .. });
    let is_rust = matches!(syntax, CommentSyntax::Slash { rust: true });
    let is_hash = syntax == CommentSyntax::Hash;

    if *in_block_comment {
        if let Some(close) = scan_block_comment_close(bytes, 0) {
            slices.push(&line[..close]);
            i = close + 2;
            *in_block_comment = false;
        } else {
            slices.push(line);
            return slices;
        }
    }

    while i < bytes.len() {
        let b = bytes[i];
        if is_rust
            && b == b'r'
            && let Some(end) = skip_rust_raw_string(bytes, i)
        {
            i = end;
        } else if is_rust && b == b'\'' {
            i = rust_char_literal_end(line, i).unwrap_or(i + 1);
        } else if b == b'"'
            || (!is_hash && b == b'`')
            || (!is_rust
                && b == b'\''
                && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric())
                && bytes[i + 1..].contains(&b'\''))
        {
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
        } else if is_slash && b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            slices.push(&line[i + 2..]);
            break;
        } else if is_slash && b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let start = i + 2;
            if let Some(close) = scan_block_comment_close(bytes, start) {
                slices.push(&line[start..close]);
                i = close + 2;
            } else {
                slices.push(&line[start..]);
                *in_block_comment = true;
                break;
            }
        } else if is_hash && b == b'#' {
            slices.push(&line[i + 1..]);
            break;
        } else {
            let ch = line[i..].chars().next().unwrap_or(' ');
            i += ch.len_utf8();
        }
    }
    slices
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum ParsedExpires {
    Valid { date: SimpleDate, issue: String },
    MissingIssue { date: SimpleDate },
    MalformedDate,
}

fn parse_expires_in_slice(slice: &str) -> Vec<ParsedExpires> {
    let lower = slice.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let needle = b"expires:";
    let mut out = Vec::new();
    let mut pos = 0;
    while let Some(rel) = lower[pos..].find("expires:") {
        let idx = pos + rel;
        pos = idx + needle.len();
        if idx > 0 && is_ascii_word_byte(bytes[idx - 1]) {
            continue;
        }
        let rest = slice[pos..].trim_start();
        let date_end = rest
            .find(|c: char| c.is_whitespace() || matches!(c, ')' | ',' | ';' | '"' | '\''))
            .unwrap_or(rest.len());
        let date_tok = &rest[..date_end];
        let Some(date) = SimpleDate::parse_iso(date_tok) else {
            out.push(ParsedExpires::MalformedDate);
            continue;
        };
        let after_date = rest[date_end..].trim_start();
        if let Some(after_hash) = after_date.strip_prefix("(#") {
            let digits: String = after_hash
                .chars()
                .take_while(char::is_ascii_digit)
                .collect();
            let valid_issue = !digits.is_empty()
                && digits.bytes().any(|d| d != b'0')
                && after_hash[digits.len()..].starts_with(')');
            if valid_issue {
                out.push(ParsedExpires::Valid {
                    date,
                    issue: digits,
                });
            } else {
                out.push(ParsedExpires::MissingIssue { date });
            }
        } else {
            out.push(ParsedExpires::MissingIssue { date });
        }
    }
    out
}

fn parse_expires_in_text(syntax: CommentSyntax, text: &str) -> Vec<(usize, ParsedExpires)> {
    let mut in_block_comment = false;
    let mut out = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let slices = extract_comment_slices(line, syntax, &mut in_block_comment);
        if line.to_ascii_lowercase().contains("expires:") {
            for slice in slices {
                for parsed in parse_expires_in_slice(slice) {
                    out.push((idx + 1, parsed));
                }
            }
        }
    }
    out
}

fn base_valid_expires_for_file(
    root: &Path,
    base_rev: &str,
    base_path: &str,
    cache: &mut BTreeMap<String, BTreeSet<(SimpleDate, String)>>,
) -> BTreeSet<(SimpleDate, String)> {
    if let Some(found) = cache.get(base_path) {
        return found.clone();
    }
    let mut set = BTreeSet::new();
    if let Some(syntax) = expires_syntax_for_path(base_path)
        && let Some(text) = git_show(root, base_rev, base_path)
    {
        for (_, item) in parse_expires_in_text(syntax, &text) {
            if let ParsedExpires::Valid { date, issue } = item {
                set.insert((date, issue));
            }
        }
    }
    cache.insert(base_path.to_owned(), set.clone());
    set
}

fn earliest_intro_commit_date(
    root: &Path,
    base_rev: &str,
    path: &str,
    date_str: &str,
) -> Option<SimpleDate> {
    let range = format!("{base_rev}..HEAD");
    let needle = format!("expires: {date_str}");
    let out = git_raw(
        root,
        &[
            "log",
            "--reverse",
            "--format=%cs",
            "-S",
            &needle,
            &range,
            "--",
            path,
        ],
    )
    .unwrap_or_default();
    out.lines().next().and_then(SimpleDate::parse_iso)
}

fn collect_current_expires_hits(root: &Path, staged: bool) -> Vec<(String, usize, ParsedExpires)> {
    let mut hits = Vec::new();
    if staged {
        for path in staged_all_paths(root, None) {
            let Some(syntax) = expires_syntax_for_path(&path) else {
                continue;
            };
            let text = git_show(root, "", &path).unwrap_or_default();
            if text.to_ascii_lowercase().contains("expires:") {
                for (lineno, parsed) in parse_expires_in_text(syntax, &text) {
                    hits.push((path.clone(), lineno, parsed));
                }
            }
        }
        return hits;
    }
    if root.join(".git").exists()
        && git_raw(root, &["rev-parse", "--verify", "--quiet", "HEAD"]).is_some()
    {
        let out = git_raw(
            root,
            &[
                "grep",
                "-I",
                "-l",
                "-z",
                "-i",
                "--untracked",
                "-e",
                "expires:",
                "--",
                ".",
            ],
        )
        .unwrap_or_default();
        for path in split_nul(&out) {
            let Some(syntax) = expires_syntax_for_path(&path) else {
                continue;
            };
            let text = read_text_file(&root.join(&path)).unwrap_or_default();
            for (lineno, parsed) in parse_expires_in_text(syntax, &text) {
                hits.push((path.clone(), lineno, parsed));
            }
        }
        return hits;
    }
    let paths = if root.join(".git").exists() {
        tracked_paths(root)
    } else {
        crate::triggers::list_tracked_files(root)
    };
    for path in &paths {
        let Some(syntax) = expires_syntax_for_path(path) else {
            continue;
        };
        let text = read_text_file(&root.join(path)).unwrap_or_default();
        if text.to_ascii_lowercase().contains("expires:") {
            for (lineno, parsed) in parse_expires_in_text(syntax, &text) {
                hits.push((path.clone(), lineno, parsed));
            }
        }
    }
    hits
}

pub(crate) fn check_expires_markers(
    root: &Path,
    base: Option<&str>,
    staged: bool,
    today_opt: Option<SimpleDate>,
) -> Vec<String> {
    let hits = collect_current_expires_hits(root, staged);
    if hits.is_empty() {
        return Vec::new();
    }
    let today = today_opt.unwrap_or_else(SimpleDate::today_utc);
    let lineage = base
        .map(|b| detect_file_lineage(root, b, staged))
        .unwrap_or_default();
    let mut base_cache: BTreeMap<String, BTreeSet<(SimpleDate, String)>> = BTreeMap::new();
    let mut problems = Vec::new();
    for (path, lineno, parsed) in hits {
        match parsed {
            ParsedExpires::MalformedDate => {
                problems.push(format!(
                    "{path}:{lineno}: invalid `expires:` date (expected `expires: YYYY-MM-DD (#<issue>)`)"
                ));
            }
            ParsedExpires::MissingIssue { date } => {
                problems.push(format!(
                    "{path}:{lineno}: `expires: {date}` lacks required `(#<issue>)` reference"
                ));
            }
            ParsedExpires::Valid { date, issue } => {
                if date < today {
                    problems.push(format!(
                        "{path}:{lineno}: `expires: {date} (#{issue})` expired before {today}"
                    ));
                    continue;
                }
                if let Some(base_rev) = base {
                    let base_path = lineage.canonicalize(&path);
                    let existed =
                        base_valid_expires_for_file(root, base_rev, base_path, &mut base_cache)
                            .contains(&(date, issue.clone()));
                    if !existed {
                        let date_s = date.to_string();
                        let intro = today_opt
                            .or_else(|| earliest_intro_commit_date(root, base_rev, &path, &date_s))
                            .unwrap_or(today);
                        if date.to_epoch_days() - intro.to_epoch_days() > MAX_EXPIRES_DAYS {
                            problems.push(format!(
                                "{path}:{lineno}: `expires: {date} (#{issue})` exceeds {MAX_EXPIRES_DAYS}-day limit from {intro}"
                            ));
                        }
                    }
                }
            }
        }
    }
    problems
}

#[must_use]
pub fn run_markers(root: &Path, options: &DiffGateOptions) -> GateOutcome {
    let base = base_commit(root, options.base.as_deref());
    let mut expires_problems =
        check_expires_markers(root, base.as_deref(), options.staged, options.today);
    expires_problems.extend(super::waivers::check_waivers(
        root,
        options.staged,
        options.today,
    ));
    let Some(base_rev) = base else {
        if !expires_problems.is_empty() {
            return GateOutcome::report("markers", expires_problems, None);
        }
        let now = if options.staged {
            marker_counts_for_paths(root, &staged_all_paths(root, None), None, true)
        } else {
            marker_counts_repo(root)
        };
        let total: usize = now.values().sum();
        return GateOutcome {
            gate: String::from("markers"),
            passed: true,
            lines: Vec::new(),
            summary: Some(format!(
                "markers: no base commit yet; {total} marker(s) accepted as is"
            )),
        };
    };
    let (before_paths, after_paths) = if options.staged {
        (
            diff_paths_staged(root, &base_rev, false, None),
            diff_paths_staged(root, &base_rev, true, None),
        )
    } else {
        (
            diff_paths_worktree(root, &base_rev, false, None),
            diff_paths_worktree(root, &base_rev, true, None),
        )
    };
    let before = marker_counts_for_paths(root, &before_paths, Some(&base_rev), false);
    let after = marker_counts_for_paths(root, &after_paths, None, options.staged);
    let mut problems = Vec::new();
    for &marker in &MARKERS {
        let old = before.get(marker).copied().unwrap_or(0);
        let new = after.get(marker).copied().unwrap_or(0);
        if new > old {
            problems.push(format!("{marker}: rose from {old} to {new}"));
        }
    }
    problems.extend(expires_problems);
    GateOutcome::report("markers", problems, Some(&base_rev))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SuppressionRule {
    Rises,
    Never,
    Kept,
}

#[derive(Clone)]
struct SuppressionKind {
    name: String,
    pattern: String,
    rule: SuppressionRule,
}

struct SuppressionSpec {
    kinds: Vec<SuppressionKind>,
    excludes: Vec<String>,
}

fn parse_suppression_spec(binding: &str) -> Option<SuppressionSpec> {
    let section = markdown_section(binding, SUPPRESSIONS_SECTION)?;
    let kind_table = markdown_tables(&section).into_iter().find(|t| {
        t.header.len() == 3
            && t.header[0] == "Kind"
            && t.header[1] == "Pattern"
            && t.header[2] == "Rule"
    })?;
    let mut kinds = Vec::new();
    for row in kind_table.rows {
        let name = row[0].trim_matches(|c| c == '`' || c == ' ');
        if name.starts_with('<') || row[1].starts_with('<') {
            continue;
        }
        let ticked = extract_backticks(&row[1]);
        if ticked.len() != 1 {
            continue;
        }
        let pattern = ticked[0].replace("\\|", "|");
        let rule_str = row[2].trim_matches(|c| c == '`' || c == ' ');
        let rule = match rule_str {
            "rises" => SuppressionRule::Rises,
            "never" => SuppressionRule::Never,
            "kept" => SuppressionRule::Kept,
            _ => continue,
        };
        if !kinds.iter().any(|k: &SuppressionKind| k.name == name) {
            kinds.push(SuppressionKind {
                name: name.to_owned(),
                pattern,
                rule,
            });
        }
    }
    let bullets = markdown_bullets(&section);
    let excludes = bullets
        .get("Exclude")
        .filter(|raw| {
            let plain = raw.trim_matches(|c| c == '`' || c == ' ');
            !raw.starts_with('<') && !plain.to_ascii_lowercase().starts_with("none:")
        })
        .map(|raw| extract_backticks(raw))
        .unwrap_or_default();
    Some(SuppressionSpec { kinds, excludes })
}

fn extract_decl_symbol(line: &str) -> Option<String> {
    let mut trimmed = line.trim();
    for prefix in [
        "pub(crate) ",
        "pub(super) ",
        "pub ",
        "export default ",
        "export ",
        "async ",
        "const ",
        "unsafe ",
    ] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            trimmed = rest.trim_start();
        }
    }
    if let Some(after_impl) = trimmed.strip_prefix("impl")
        && (after_impl.starts_with('<') || after_impl.starts_with(' '))
    {
        let rest = match after_impl.strip_prefix('<') {
            Some(generics) => generics.split_once('>').map_or(generics, |(_, tail)| tail),
            None => after_impl,
        }
        .trim_start();
        let ident: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        return (!ident.is_empty()).then_some(ident);
    }
    for kw in [
        "fn ",
        "struct ",
        "enum ",
        "trait ",
        "type ",
        "mod ",
        "static ",
        "def ",
        "class ",
        "function ",
        "interface ",
        "func ",
    ] {
        if let Some(rest) = trimmed.strip_prefix(kw) {
            let ident: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            return (!ident.is_empty()).then_some(ident);
        }
    }
    None
}

fn symbol_for_suppression_line(lines: &[&str], zero_based_line: usize) -> String {
    let cur = lines.get(zero_based_line).copied().unwrap_or("").trim();
    if let Some(sym) = extract_decl_symbol(cur) {
        return sym;
    }
    let is_leading_attr = cur.starts_with("#[")
        || cur.starts_with("//")
        || cur.starts_with("/*")
        || cur.starts_with('@');
    if is_leading_attr {
        for next_line in lines.iter().skip(zero_based_line + 1).take(8) {
            let t = next_line.trim();
            if t.is_empty() || t.starts_with("#[") || t.starts_with("//") || t.starts_with('@') {
                continue;
            }
            if let Some(sym) = extract_decl_symbol(t) {
                return sym;
            }
            break;
        }
    }
    for prev_idx in (0..zero_based_line).rev() {
        let prev = lines[prev_idx];
        if let Some(sym) = extract_decl_symbol(prev) {
            return sym;
        }
    }
    String::from(FILE_SCOPE_SYMBOL)
}

fn load_file_text(root: &Path, path: &str, rev: Option<&str>, staged: bool) -> Option<String> {
    if let Some(r) = rev {
        git_show(root, r, path)
    } else if staged {
        git_show(root, "", path)
    } else {
        read_text_file(&root.join(path))
    }
}

pub(super) fn parse_grep_hit_line<'a>(
    raw_line: &'a str,
    rev: Option<&str>,
) -> Option<(&'a str, usize)> {
    let trimmed = match rev {
        Some(r) => raw_line
            .strip_prefix(r)
            .and_then(|s| s.strip_prefix(':'))
            .unwrap_or(raw_line),
        None => raw_line,
    };
    let (file_path, rest) = trimmed.split_once(':')?;
    let (num_s, _) = rest.split_once(':')?;
    let lineno = num_s.parse::<usize>().ok()?;
    Some((file_path, lineno))
}

fn grep_suppression_items_for_paths(
    root: &Path,
    rule_name: &str,
    pattern: &str,
    paths: &[String],
    rev: Option<&str>,
    staged: bool,
) -> Vec<MultisetDebtItem> {
    if paths.is_empty() {
        return Vec::new();
    }
    let mut hits_by_file: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for chunk in paths.chunks(CHUNK_SIZE) {
        let mut args: Vec<&str> = vec!["--literal-pathspecs", "grep"];
        if rev.is_none() {
            args.push(if staged { "--cached" } else { "--untracked" });
        }
        args.extend(["-I", "-n", "-E", "-e", pattern]);
        if let Some(r) = rev {
            args.push(r);
        }
        args.push("--");
        for path in chunk {
            args.push(path.as_str());
        }
        let Some(out) = git_raw(root, &args) else {
            continue;
        };
        for (file_path, lineno) in out
            .lines()
            .filter_map(|raw_line| parse_grep_hit_line(raw_line, rev))
        {
            hits_by_file
                .entry(file_path.to_owned())
                .or_default()
                .push(lineno);
        }
    }
    let mut items = Vec::new();
    for (file_path, line_numbers) in hits_by_file {
        let content = load_file_text(root, &file_path, rev, staged).unwrap_or_default();
        let lines: Vec<&str> = content.lines().collect();
        for lineno in line_numbers {
            let sym = symbol_for_suppression_line(&lines, lineno.saturating_sub(1));
            items.push(MultisetDebtItem {
                key: MultisetDebtKey {
                    rule: String::from(rule_name),
                    canonical_file: file_path.clone(),
                    symbol_or_def: sym,
                },
                magnitude: 1.0,
            });
        }
    }
    items
}

fn filter_excluded(paths: Vec<String>, excludes: &[String]) -> Vec<String> {
    if excludes.is_empty() {
        return paths;
    }
    paths
        .into_iter()
        .filter(|p| !matches_any(p, excludes))
        .collect()
}

fn check_never_kinds(
    root: &Path,
    kinds: &[SuppressionKind],
    paths: &[String],
    staged: bool,
) -> Vec<String> {
    let never: Vec<&SuppressionKind> = kinds
        .iter()
        .filter(|k| k.rule == SuppressionRule::Never)
        .collect();
    if never.is_empty() || paths.is_empty() {
        return Vec::new();
    }
    let mode = if staged { "--cached" } else { "--untracked" };
    let mut problems = Vec::new();
    for kind in never {
        for chunk in paths.chunks(CHUNK_SIZE) {
            let mut args: Vec<&str> = vec![
                "--literal-pathspecs",
                "grep",
                mode,
                "-I",
                "-n",
                "-E",
                "-e",
                kind.pattern.as_str(),
                "--",
            ];
            for path in chunk {
                args.push(path.as_str());
            }
            for line in git_raw(root, &args).unwrap_or_default().lines() {
                problems.push(format!("{} at {line}", kind.name));
            }
        }
    }
    problems
}

fn evaluate_rises_suppressions(
    root: &Path,
    rev: &str,
    kinds: &[SuppressionKind],
    base_paths: &[String],
    after_paths: &[String],
    staged: bool,
    lineage: &FileLineage,
) -> Vec<String> {
    let mut problems = Vec::new();
    for kind in kinds.iter().filter(|k| k.rule == SuppressionRule::Rises) {
        let after_items = grep_suppression_items_for_paths(
            root,
            &kind.name,
            &kind.pattern,
            after_paths,
            None,
            staged,
        );
        if after_items.is_empty() {
            continue;
        }
        let before_items = grep_suppression_items_for_paths(
            root,
            &kind.name,
            &kind.pattern,
            base_paths,
            Some(rev),
            false,
        );
        for v in evaluate_multiset_ratchet_diff(&before_items, &after_items, lineage) {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let before_count = v.before.round() as usize;
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let after_count = v.after.round() as usize;
            problems.push(format!(
                "{}: rose from {before_count} to {after_count} in {} ({})",
                v.key.rule, v.display_file, v.key.symbol_or_def
            ));
        }
    }
    problems
}

#[must_use]
pub fn run_suppressions(root: &Path, options: &DiffGateOptions) -> GateOutcome {
    let base = base_commit(root, options.base.as_deref());
    let now_binding = if options.staged {
        git_show(root, "", BINDING_PATH)
    } else {
        read_text_file(&root.join(BINDING_PATH))
    };
    let then_binding = base
        .as_deref()
        .and_then(|rev| git_show(root, rev, BINDING_PATH));
    let now_spec = now_binding.as_deref().and_then(parse_suppression_spec);
    let then_spec = then_binding.as_deref().and_then(parse_suppression_spec);

    let excludes = then_spec.as_ref().map_or_else(
        || {
            if base.is_none() {
                now_spec
                    .as_ref()
                    .map_or_else(Vec::new, |s| s.excludes.clone())
            } else {
                Vec::new()
            }
        },
        |s| s.excludes.clone(),
    );

    let mut never_map: BTreeMap<String, SuppressionKind> = BTreeMap::new();
    for spec in [&then_spec, &now_spec].into_iter().flatten() {
        for kind in &spec.kinds {
            if kind.rule == SuppressionRule::Never {
                never_map.insert(kind.name.clone(), kind.clone());
            }
        }
    }
    let never_kinds: Vec<SuppressionKind> = never_map.into_values().collect();

    let staged_index_paths = if options.staged {
        let raw = base.as_deref().map_or_else(
            || staged_all_paths(root, Some(BINDING_PATH)),
            |rev| diff_paths_staged(root, rev, true, Some(BINDING_PATH)),
        );
        filter_excluded(raw, &excludes)
    } else {
        Vec::new()
    };

    let mut problems = if options.staged {
        check_never_kinds(root, &never_kinds, &staged_index_paths, true)
    } else {
        let all_paths = filter_excluded(
            tracked_paths(root)
                .into_iter()
                .filter(|p| p != BINDING_PATH)
                .collect(),
            &excludes,
        );
        check_never_kinds(root, &never_kinds, &all_paths, false)
    };

    if let (Some(rev), Some(then_s)) = (&base, &then_spec) {
        let lineage = detect_file_lineage(root, rev, options.staged);
        let (base_paths, after_paths) = if options.staged {
            (
                filter_excluded(
                    diff_paths_staged(root, rev, false, Some(BINDING_PATH)),
                    &excludes,
                ),
                staged_index_paths,
            )
        } else {
            (
                filter_excluded(
                    diff_paths_worktree(root, rev, false, Some(BINDING_PATH)),
                    &excludes,
                ),
                filter_excluded(
                    diff_paths_worktree(root, rev, true, Some(BINDING_PATH)),
                    &excludes,
                ),
            )
        };
        problems.extend(evaluate_rises_suppressions(
            root,
            rev,
            &then_s.kinds,
            &base_paths,
            &after_paths,
            options.staged,
            &lineage,
        ));
    }

    let mut outcome = GateOutcome::report("suppressions", problems, base.as_deref());
    if base.is_some() && then_spec.is_none() {
        outcome.lines.insert(
            0,
            String::from(
                "suppressions: the merge base's binding has no Suppressions section: none counted",
            ),
        );
    }
    outcome
}
