use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::common::{
    BINDING_PATH, GateOutcome, base_commit, extract_backticks, git_raw, git_show, markdown_bullets,
    markdown_section, markdown_tables, matches_any, read_text_file, split_nul,
};

pub const MARKERS: [&str; 4] = ["TODO", "FIXME", "HACK", "XXX"];
const MARKER_PATTERN: &str = "TODO|FIXME|HACK|XXX";
const SUPPRESSIONS_SECTION: &str = "## Suppressions";
const CHUNK_SIZE: usize = 200;

#[derive(Default)]
pub struct DiffGateOptions {
    pub base: Option<String>,
    pub staged: bool,
}

fn is_ascii_word_byte(b: u8) -> bool {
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

#[must_use]
pub fn run_markers(root: &Path, options: &DiffGateOptions) -> GateOutcome {
    let base = base_commit(root, options.base.as_deref());
    let Some(base_rev) = base else {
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

fn sum_grep_counts(out: &str) -> usize {
    out.lines()
        .filter_map(|line| {
            line.rsplit_once(':')
                .and_then(|(_, n)| n.parse::<usize>().ok())
        })
        .sum()
}

fn grep_count_for_paths(
    root: &Path,
    pattern: &str,
    paths: &[String],
    rev: Option<&str>,
    staged: bool,
) -> usize {
    if paths.is_empty() {
        return 0;
    }
    let mut total = 0;
    for chunk in paths.chunks(CHUNK_SIZE) {
        let mut args: Vec<&str> = vec!["--literal-pathspecs", "grep"];
        if rev.is_none() {
            args.push(if staged { "--cached" } else { "--untracked" });
        }
        args.extend(["-I", "-c", "-E", "-e", pattern]);
        if let Some(r) = rev {
            args.push(r);
        }
        args.push("--");
        for path in chunk {
            args.push(path.as_str());
        }
        if let Some(out) = git_raw(root, &args) {
            total += sum_grep_counts(&out);
        }
    }
    total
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

#[must_use]
#[allow(clippy::too_many_lines)]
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
            super::common::tracked_paths(root)
                .into_iter()
                .filter(|p| p != BINDING_PATH)
                .collect(),
            &excludes,
        );
        check_never_kinds(root, &never_kinds, &all_paths, false)
    };

    if let (Some(rev), Some(then_s)) = (&base, &then_spec) {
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
        for kind in then_s
            .kinds
            .iter()
            .filter(|k| k.rule == SuppressionRule::Rises)
        {
            let after_count =
                grep_count_for_paths(root, &kind.pattern, &after_paths, None, options.staged);
            if after_count == 0 {
                continue;
            }
            let before_count =
                grep_count_for_paths(root, &kind.pattern, &base_paths, Some(rev), false);
            if after_count > before_count {
                problems.push(format!(
                    "{}: rose from {before_count} to {after_count}",
                    kind.name
                ));
            }
        }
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
