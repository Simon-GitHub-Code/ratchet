use std::fs;
use std::path::{Component, Path, PathBuf};

use ratchet_core::git::{
    MAIN_BRANCHES, default_branch_and_oid, default_branch_names, find_repo_root, git_dirs,
    git_output, read_head,
};
use ratchet_core::{JsonValue, parse_json};

use crate::Verdict;
use crate::glob::glob_match;
use crate::locator::{RepoGuardContext, canonicalize_loose, expand_word};
use crate::manifest::Scope;
use crate::records::{
    check_ticket_ready_edit, is_local_ticket_path, listed_triage_labels,
    parse_unified_diff_sections, patch_after, ready_label_for,
};
use crate::rules::make_verdict;

const TRUSTED_PREFIXES: [&str; 6] = [
    "alias.",
    "remote.",
    "url.",
    "include.",
    "includeif.",
    "extensions.",
];
const TRUSTED_CORE_KEYS: [&str; 6] = [
    "core.usereplacerefs",
    "core.alternaterefscommand",
    "core.alternaterefsprefixes",
    "core.worktree",
    "core.bare",
    "push.default",
];
const PR_TYPES: [&str; 11] = [
    "build", "chore", "ci", "docs", "feat", "fix", "perf", "refactor", "revert", "style", "test",
];
const PR_MAX_SUBJECT: usize = 72;
const BINDING_PATH: &str = "docs/process/binding.md";
const FEATURE_STARTS: &str = "ratchet-feature-starts";

#[must_use]
pub fn is_trusted_git_key(key: &str) -> bool {
    let lower = key.to_lowercase();
    TRUSTED_PREFIXES.iter().any(|p| lower.starts_with(p))
        || TRUSTED_CORE_KEYS.contains(&lower.as_str())
}

fn protects_ref(raw_ref: &str, defaults: &[String]) -> bool {
    let name = raw_ref.trim_start_matches('+');
    let full = if name.starts_with("refs/") {
        String::from(name)
    } else if name.starts_with("heads/")
        || name.starts_with("tags/")
        || name.starts_with("remotes/")
    {
        format!("refs/{name}")
    } else {
        format!("refs/heads/{name}")
    };
    if full.contains('*') {
        let mut samples = vec![
            String::from("refs/remotes/origin/HEAD"),
            String::from("refs/replace/x"),
        ];
        for d in defaults {
            samples.push(format!("refs/heads/{d}"));
            samples.push(format!("refs/remotes/origin/{d}"));
        }
        return samples.iter().any(|sample| glob_match(sample, &full));
    }
    let rest = full.strip_prefix("refs/").unwrap_or(&full);
    let (space, leaf) = rest.split_once('/').unwrap_or((rest, ""));
    if matches!(space, "remotes" | "replace") {
        return true;
    }
    matches!(space, "heads" | "tags") && defaults.iter().any(|d| d == leaf)
}

fn head_is_pushed(cwd: &Path) -> bool {
    git_output(cwd, &["branch", "--remotes", "--contains"])
        .is_some_and(|out| !out.trim().is_empty())
}

fn awaiting_final_in_file(
    path: &Path,
    tree: &Path,
    here: Option<&str>,
    one_ticket: bool,
) -> Option<String> {
    let raw = fs::read_to_string(path).ok()?;
    let parsed = parse_json(&raw).ok()?;
    let start = parsed.get("start").and_then(JsonValue::as_str)?;
    if start.is_empty() {
        return None;
    }
    let is_passed = parsed.get("passed").and_then(JsonValue::as_bool) == Some(true);
    let rebasing = parsed.get("rebasing").and_then(JsonValue::as_bool) == Some(true);
    if is_passed && !rebasing {
        return None;
    }
    let worktree = parsed.get("worktree").and_then(JsonValue::as_str)?;
    let branch = parsed.get("branch").and_then(JsonValue::as_str)?;
    if canonicalize_loose(Path::new(worktree)) != canonicalize_loose(tree) {
        return None;
    }
    if one_ticket && here != Some(branch) {
        return None;
    }
    Some(String::from(branch))
}

fn awaiting_final(cwd: &Path) -> Option<String> {
    let root = find_repo_root(cwd)?;
    let dirs = git_dirs(&root)?;
    let here = read_head(&dirs.git_dir).and_then(|h| h.branch().map(String::from));
    let drained = dirs
        .common_dir
        .parent()
        .map(|p| p.join(".ratchet/queue/tickets"));
    let alone = dirs.common_dir.join(FEATURE_STARTS);
    let dirs_to_check: Vec<(std::path::PathBuf, bool)> = drained
        .into_iter()
        .map(|d| (d, false))
        .chain(std::iter::once((alone, true)))
        .collect();
    for (dir, one_ticket) in dirs_to_check {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut paths: Vec<std::path::PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("json"))
            .collect();
        paths.sort();
        for path in paths {
            if let Some(branch) = awaiting_final_in_file(&path, &root, here.as_deref(), one_ticket)
            {
                return Some(branch);
            }
        }
    }
    None
}

fn lease_push_allowed(
    eff_cwd: &Path,
    ctx: &RepoGuardContext,
    active_branch: Option<&str>,
    protected: bool,
) -> bool {
    if protected
        || ctx.on_default_branch_with_branch(eff_cwd, active_branch)
        || awaiting_final(eff_cwd).is_some()
    {
        return false;
    }
    let diff_data = ctx.checkout_manifest(eff_cwd).and_then(|(root, manifest)| {
        let (default_ref, _) = default_branch_and_oid(&root)?;
        let base = git_output(&root, &["merge-base", &default_ref, "HEAD"])?;
        let base_oid = base.trim().to_owned();
        let head_oid = git_output(&root, &["rev-parse", "HEAD"])?.trim().to_owned();
        if head_oid == base_oid {
            return None;
        }
        let range = format!("{base_oid}..HEAD");
        let diff_args = ["diff", "--name-only", "--no-renames", "-z", &range];
        let out = git_output(&root, &diff_args)?;
        Some((root, manifest, base_oid, out))
    });
    let Some((root, manifest, base_oid, diff)) = diff_data else {
        return false;
    };
    let guard_ok = diff.split('\0').filter(|p| !p.is_empty()).all(|path| {
        if manifest.group_of(path, Scope::Repository).is_none() {
            return true;
        }
        if !crate::monotonic::is_monotonic_path(path) {
            return false;
        }
        let base_spec = format!("{base_oid}:{path}");
        let head_spec = format!("HEAD:{path}");
        let (Some(before), Some(after)) = (
            git_output(&root, &["show", &base_spec]),
            git_output(&root, &["show", &head_spec]),
        ) else {
            return false;
        };
        crate::monotonic::check_monotonic_edit(path, &before, &after).is_some_and(|res| res.is_ok())
    });
    if guard_ok && let Some(dirs) = git_dirs(&root) {
        let branch = read_head(&dirs.git_dir).and_then(|h| h.branch().map(String::from));
        let _ = crate::events::append_event(
            &dirs.common_dir.join(crate::events::LOG_NAME),
            "allow",
            Some("Bash"),
            "lease-push-allowed",
            "permitted --force-with-lease on unmerged non-default branch after ancestor and monotonic checks",
            branch.as_deref(),
        );
    }
    guard_ok
}

fn extract_git_outputs(subcommand: &str, sub_args: &[String]) -> Vec<String> {
    let mut outputs = Vec::new();
    let short = match subcommand {
        "format-patch" | "archive" => Some("-o"),
        "config" => Some("-f"),
        _ => None,
    };
    let mut i = 0;
    while i < sub_args.len() {
        let arg = sub_args[i].as_str();
        i += 1;
        if let Some((opt, val)) = arg.split_once('=') {
            let is_out = if subcommand == "config" {
                opt.len() >= 5 && "--file".starts_with(opt)
            } else {
                opt.starts_with("--output") && !opt.starts_with("--output-indicator")
            };
            if is_out && !val.is_empty() {
                outputs.push(String::from(val));
            }
            continue;
        }
        let is_out = if subcommand == "config" {
            arg.len() >= 5 && "--file".starts_with(arg)
        } else {
            arg.starts_with("--output") && !arg.starts_with("--output-indicator")
        };
        if is_out {
            if let Some(val) = sub_args.get(i) {
                outputs.push(val.clone());
                i += 1;
            }
            continue;
        }
        if let Some(s) = short
            && arg.starts_with(s)
            && !arg.starts_with("--")
        {
            let rest = &arg[s.len()..];
            if !rest.is_empty() {
                outputs.push(String::from(rest));
            } else if let Some(val) = sub_args.get(i) {
                outputs.push(val.clone());
                i += 1;
            }
        }
    }
    if subcommand == "bundle"
        && sub_args.first().map(String::as_str) == Some("create")
        && let Some(target) = sub_args.iter().skip(1).find(|a| !a.starts_with('-'))
    {
        outputs.push(target.clone());
    }
    outputs
}

fn git_reset_moves_head(sub_args: &[String]) -> bool {
    let cut = sub_args
        .iter()
        .position(|a| a == "--")
        .unwrap_or(sub_args.len());
    let has_after_dd = cut + 1 < sub_args.len();
    let mut has_hard = false;
    let mut has_mode = false;
    let mut has_pathspec_flag = false;
    let mut operands: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < cut {
        let arg = sub_args[i].as_str();
        i += 1;
        if arg == "--hard" {
            has_hard = true;
        } else if matches!(arg, "--soft" | "--mixed" | "--merge" | "--keep") {
            has_mode = true;
        } else if matches!(arg, "-p" | "--patch") || arg.starts_with("--pathspec-from-file") {
            has_pathspec_flag = true;
            if arg == "--pathspec-from-file" {
                i += 1;
            }
        } else if !arg.starts_with('-') {
            operands.push(arg);
        }
    }
    let pathspec = has_after_dd || has_pathspec_flag;
    let names_revision = operands.iter().any(|op| !matches!(*op, "HEAD" | "@"));
    let named = names_revision && (operands.len() == 1 || has_mode);
    has_hard || (named && !pathspec)
}

fn git_merge_operands(sub_args: &[String]) -> (bool, Vec<String>) {
    let mut resumes = false;
    let mut operands = Vec::new();
    let mut i = 0;
    while i < sub_args.len() {
        let arg = sub_args[i].as_str();
        i += 1;
        if matches!(arg, "--abort" | "--continue" | "--quit" | "--skip") {
            resumes = true;
        } else if matches!(
            arg,
            "-m" | "-F"
                | "-s"
                | "-X"
                | "--message"
                | "--file"
                | "--strategy"
                | "--strategy-option"
                | "--into-name"
                | "--cleanup"
        ) {
            i += 1;
        } else if !arg.starts_with('-') {
            operands.push(String::from(arg));
        }
    }
    (resumes, operands)
}

fn git_rebase_target(sub_args: &[String]) -> Option<String> {
    let mut root_flag = false;
    let mut operands = Vec::new();
    let mut i = 0;
    while i < sub_args.len() {
        let arg = sub_args[i].as_str();
        i += 1;
        if arg == "--root" {
            root_flag = true;
        } else if matches!(
            arg,
            "-s" | "-X"
                | "-x"
                | "-C"
                | "--onto"
                | "--strategy"
                | "--strategy-option"
                | "--exec"
                | "--empty"
                | "--whitespace"
        ) {
            i += 1;
        } else if !arg.starts_with('-') {
            operands.push(String::from(arg));
        }
    }
    if root_flag {
        operands.first().cloned()
    } else {
        operands.get(1).cloned()
    }
}

#[must_use]
pub fn extract_git_switch_branch(words: &[String]) -> Option<String> {
    let mut i = 1;
    let mut subcommand = "";
    while i < words.len() {
        let w = words[i].as_str();
        if matches!(
            w,
            "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace" | "--config-env"
        ) {
            i += 2;
        } else if w.starts_with('-') {
            i += 1;
        } else {
            subcommand = w;
            i += 1;
            break;
        }
    }
    if !matches!(subcommand, "switch" | "checkout") {
        return None;
    }
    let args = &words[i..];
    if subcommand == "checkout" && args.iter().any(|a| a == "--") {
        return None;
    }
    let mut created: Option<String> = None;
    let mut operands: Vec<&str> = Vec::new();
    let mut j = 0;
    while j < args.len() {
        let a = args[j].as_str();
        j += 1;
        if matches!(a, "-d" | "--detach") {
            return None;
        }
        if matches!(
            a,
            "-b" | "-B" | "-c" | "-C" | "--create" | "--force-create" | "--orphan"
        ) {
            if let Some(val) = args.get(j) {
                created = Some(val.clone());
                j += 1;
            }
        } else if let Some(val) = a
            .strip_prefix("--create=")
            .or_else(|| a.strip_prefix("--force-create="))
            .or_else(|| a.strip_prefix("--orphan="))
        {
            created = Some(String::from(val));
        } else if !a.starts_with('-') {
            operands.push(a);
        }
    }
    let branch = created.or_else(|| operands.first().map(|s| String::from(*s)))?;
    if branch == "-"
        || branch == "."
        || branch == ".."
        || branch.starts_with("./")
        || branch.starts_with("../")
        || branch.starts_with('@')
        || branch.contains(['$', '`'])
    {
        return None;
    }
    Some(branch)
}

#[derive(Default, Clone, Copy)]
pub struct GitIoContext<'a> {
    pub in_redirects: &'a [String],
    pub stdin_patches: &'a [String],
}

fn parse_porcelain_z_paths(output: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut iter = output.split('\0').filter(|s| !s.is_empty());
    while let Some(entry) = iter.next() {
        if entry.len() < 4
            || entry.starts_with("?? ")
            || entry.starts_with("!! ")
            || !entry.is_char_boundary(2)
            || !entry.is_char_boundary(3)
        {
            continue;
        }
        let xy = &entry[..2];
        let path = &entry[3..];
        out.push(String::from(path));
        if (xy.contains('R') || xy.contains('C'))
            && let Some(orig) = iter.next()
            && !orig.is_empty()
        {
            out.push(String::from(orig));
        }
    }
    out
}

fn extract_restore_targets(sub_args: &[String]) -> (bool, Option<String>, Vec<String>) {
    let mut has_pathspec_file = false;
    let mut source_rev: Option<String> = None;
    let mut targets = Vec::new();
    let mut after_dd = false;
    let mut i = 0;
    while i < sub_args.len() {
        let arg = sub_args[i].as_str();
        i += 1;
        if !after_dd && arg == "--" {
            after_dd = true;
            continue;
        }
        if !after_dd && arg.starts_with('-') {
            if arg == "--pathspec-from-file" {
                has_pathspec_file = true;
                i += 1;
            } else if arg.starts_with("--pathspec-from-file=") {
                has_pathspec_file = true;
            } else if arg == "--source" {
                source_rev = sub_args.get(i).cloned();
                i += 1;
            } else if let Some(val) = arg.strip_prefix("--source=") {
                source_rev = Some(String::from(val));
            } else if !arg.starts_with("--")
                && let Some(s_pos) = arg[1..].find('s')
            {
                let rest = &arg[2 + s_pos..];
                if rest.is_empty() {
                    source_rev = sub_args.get(i).cloned();
                    i += 1;
                } else {
                    source_rev = Some(String::from(rest));
                }
            }
            continue;
        }
        targets.push(String::from(arg));
    }
    (has_pathspec_file, source_rev, targets)
}

fn extract_checkout_args(
    sub_args: &[String],
    eff_cwd: &Path,
) -> (bool, bool, Option<String>, Vec<String>) {
    let mut has_pathspec_file = false;
    if let Some(pos) = sub_args.iter().position(|a| a == "--") {
        let before = &sub_args[..pos];
        let mut source_rev: Option<String> = None;
        let mut i = 0;
        while i < before.len() {
            let arg = before[i].as_str();
            i += 1;
            if arg == "--pathspec-from-file" {
                has_pathspec_file = true;
                i += 1;
            } else if arg.starts_with("--pathspec-from-file=") {
                has_pathspec_file = true;
            } else if matches!(arg, "-b" | "-B" | "--orphan" | "--conflict" | "-U") {
                i += 1;
            } else if !arg.starts_with('-') && source_rev.is_none() {
                source_rev = Some(String::from(arg));
            }
        }
        let targets: Vec<String> = sub_args[pos + 1..].to_vec();
        return (has_pathspec_file, targets.is_empty(), source_rev, targets);
    }
    let mut creates_branch = false;
    let mut positionals: Vec<String> = Vec::new();
    let mut i = 0;
    while i < sub_args.len() {
        let arg = sub_args[i].as_str();
        i += 1;
        if arg == "--pathspec-from-file" {
            has_pathspec_file = true;
            i += 1;
        } else if arg.starts_with("--pathspec-from-file=") {
            has_pathspec_file = true;
        } else if matches!(arg, "-b" | "-B" | "--orphan") {
            creates_branch = true;
            i += 1;
        } else if matches!(arg, "--conflict" | "-U") {
            i += 1;
        } else if !arg.starts_with('-') {
            positionals.push(String::from(arg));
        }
    }
    if creates_branch {
        return (has_pathspec_file, false, None, Vec::new());
    }
    if positionals.len() >= 2 {
        let rev = positionals[0].clone();
        let targets = positionals[1..].to_vec();
        return (has_pathspec_file, false, Some(rev), targets);
    }
    if let Some(only) = positionals.first() {
        let is_path = matches!(only.as_str(), "." | "./" | "..")
            || only.starts_with("./")
            || only.starts_with("../")
            || is_git_pathspec_magic(only)
            || fs::symlink_metadata(eff_cwd.join(only)).is_ok();
        if is_path {
            return (has_pathspec_file, false, None, vec![only.clone()]);
        }
    }
    (has_pathspec_file, false, None, Vec::new())
}

fn is_git_pathspec_magic(arg: &str) -> bool {
    arg == ":"
        || arg.starts_with(":(")
        || arg.starts_with(":/")
        || arg.starts_with(":!")
        || arg.starts_with(":^")
}

fn check_git_pathspec_magic<F>(
    subcommand: &str,
    source_rev: Option<&str>,
    magic_arg: &str,
    eff_cwd: &Path,
    verdicts: &mut Vec<Verdict>,
    check_targets_fn: &F,
) where
    F: Fn(&[String], &Path, bool, bool, &str, &mut Vec<Verdict>),
{
    let rev = source_rev.unwrap_or("HEAD");
    let matched = (!rev.starts_with('-'))
        .then(|| find_repo_root(eff_cwd))
        .flatten()
        .map(|root| {
            let mut files: Vec<String> =
                git_output(eff_cwd, &["ls-files", "--full-name", "-z", "--", magic_arg])
                    .unwrap_or_default()
                    .split('\0')
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect();
            if let Some(diff_out) = git_output(
                eff_cwd,
                &["diff", "--name-only", "-z", rev, "--", magic_arg],
            ) {
                for path in diff_out.split('\0').filter(|s| !s.is_empty()) {
                    if !files.iter().any(|existing| existing == path) {
                        files.push(String::from(path));
                    }
                }
            }
            (root, files)
        });
    if let Some((root, files)) = matched
        && !files.is_empty()
    {
        check_targets_fn(
            &files,
            &root,
            true,
            false,
            &format!("git {subcommand}"),
            verdicts,
        );
    } else {
        check_targets_fn(
            &[String::from(".")],
            eff_cwd,
            true,
            true,
            &format!("git {subcommand}"),
            verdicts,
        );
    }
}

fn is_dir_discard_target(expanded: &str, eff_cwd: &Path) -> bool {
    let path = Path::new(expanded);
    let all_dots = path.components().next().is_some()
        && path
            .components()
            .all(|c| matches!(c, Component::CurDir | Component::ParentDir));
    all_dots || eff_cwd.join(path).is_dir()
}

fn check_git_discard_dir<F>(
    subcommand: &str,
    source_rev: Option<&str>,
    dir_arg: &String,
    eff_cwd: &Path,
    verdicts: &mut Vec<Verdict>,
    check_targets_fn: &F,
) where
    F: Fn(&[String], &Path, bool, bool, &str, &mut Vec<Verdict>),
{
    if let Some(rev) = source_rev {
        let resolved = (!rev.starts_with('-'))
            .then(|| find_repo_root(eff_cwd))
            .flatten()
            .and_then(|root| {
                let diff = git_output(eff_cwd, &["diff", "--name-only", "-z", rev, "--", dir_arg])?;
                let status = git_output(
                    eff_cwd,
                    &[
                        "status",
                        "--porcelain",
                        "-z",
                        "--untracked-files=no",
                        "--",
                        dir_arg,
                    ],
                )
                .unwrap_or_default();
                Some((root, diff, status))
            });
        if let Some((root, diff_out, status_out)) = resolved {
            let mut changed: Vec<String> = diff_out
                .split('\0')
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect();
            for path in parse_porcelain_z_paths(&status_out) {
                if !changed.iter().any(|existing| existing == &path) {
                    changed.push(path);
                }
            }
            if !changed.is_empty() {
                let by = format!(
                    "git {subcommand} {dir_arg} (pass explicit non-guarded file paths instead of `{dir_arg}`)"
                );
                check_targets_fn(&changed, &root, true, false, &by, verdicts);
            }
        } else {
            check_targets_fn(
                std::slice::from_ref(dir_arg),
                eff_cwd,
                true,
                true,
                &format!("git {subcommand}"),
                verdicts,
            );
        }
        return;
    }
    let status = find_repo_root(eff_cwd).and_then(|root| {
        git_output(
            eff_cwd,
            &[
                "status",
                "--porcelain",
                "-z",
                "--untracked-files=no",
                "--",
                dir_arg,
            ],
        )
        .map(|out| (root, out))
    });
    if let Some((root, out)) = status {
        let dirty = parse_porcelain_z_paths(&out);
        if !dirty.is_empty() {
            let by = format!(
                "git {subcommand} {dir_arg} (pass explicit non-guarded file paths instead of `{dir_arg}`)"
            );
            check_targets_fn(&dirty, &root, false, false, &by, verdicts);
        }
    } else {
        check_targets_fn(
            std::slice::from_ref(dir_arg),
            eff_cwd,
            true,
            true,
            &format!("git {subcommand}"),
            verdicts,
        );
    }
}

fn check_git_discard_targets<F>(
    subcommand: &str,
    source_rev: Option<&str>,
    targets: &[String],
    eff_cwd: &Path,
    verdicts: &mut Vec<Verdict>,
    check_targets_fn: &F,
) where
    F: Fn(&[String], &Path, bool, bool, &str, &mut Vec<Verdict>),
{
    let mut file_targets = Vec::new();
    let mut dir_targets = Vec::new();
    for raw in targets {
        let expanded = expand_word(raw);
        if is_git_pathspec_magic(&expanded) {
            check_git_pathspec_magic(
                subcommand,
                source_rev,
                &expanded,
                eff_cwd,
                verdicts,
                check_targets_fn,
            );
        } else if is_dir_discard_target(&expanded, eff_cwd) {
            dir_targets.push(raw.clone());
        } else {
            file_targets.push(raw.clone());
        }
    }
    if !file_targets.is_empty() {
        check_targets_fn(
            &file_targets,
            eff_cwd,
            true,
            false,
            &format!("git {subcommand}"),
            verdicts,
        );
    }
    for dir_arg in &dir_targets {
        check_git_discard_dir(
            subcommand,
            source_rev,
            dir_arg,
            eff_cwd,
            verdicts,
            check_targets_fn,
        );
    }
}

fn apply_directory(raw: &str, directory: Option<&str>) -> String {
    match directory {
        Some(dir) if !dir.is_empty() => format!("{}/{raw}", dir.trim_end_matches('/')),
        _ => String::from(raw),
    }
}

fn collect_apply_blobs(
    sub_args: &[String],
    io: GitIoContext<'_>,
    eff_cwd: &Path,
) -> Option<(usize, Option<String>, Vec<String>)> {
    let mut strip_p = 1usize;
    let mut directory: Option<String> = None;
    let mut patch_files: Vec<String> = io.in_redirects.to_vec();
    let has_in_redirect = !io.in_redirects.is_empty();
    let mut reads_stdin = false;
    let mut after_dd = false;
    let mut i = 0;
    while i < sub_args.len() {
        let arg = sub_args[i].as_str();
        i += 1;
        if !after_dd && arg == "--" {
            after_dd = true;
            continue;
        }
        if !after_dd && arg == "-" {
            reads_stdin = true;
            continue;
        }
        if !after_dd && arg.starts_with('-') {
            if arg == "-p" {
                if let Some(val) = sub_args.get(i) {
                    strip_p = val.parse::<usize>().unwrap_or(1);
                    i += 1;
                }
            } else if let Some(val) = arg.strip_prefix("-p") {
                strip_p = val.parse::<usize>().unwrap_or(1);
            } else if arg == "--directory" {
                if let Some(val) = sub_args.get(i) {
                    directory = Some(val.clone());
                    i += 1;
                }
            } else if let Some(val) = arg.strip_prefix("--directory=") {
                directory = Some(String::from(val));
            } else if matches!(
                arg,
                "-C" | "--exclude" | "--include" | "--whitespace" | "--build-fake-ancestor"
            ) {
                i += 1;
            }
            continue;
        }
        patch_files.push(String::from(arg));
    }
    let mut blobs = Vec::with_capacity(patch_files.len() + io.stdin_patches.len());
    for pf in &patch_files {
        let text = fs::read_to_string(eff_cwd.join(expand_word(pf))).ok()?;
        blobs.push(text);
    }
    if reads_stdin || patch_files.is_empty() {
        if io.stdin_patches.is_empty() && !has_in_redirect {
            return None;
        }
        blobs.extend(io.stdin_patches.iter().cloned());
    }
    (!blobs.is_empty()).then_some((strip_p, directory, blobs))
}

fn is_git_apply_read_only(sub_args: &[String]) -> bool {
    let pre_dd = sub_args.split(|a| a == "--").next().unwrap_or(sub_args);
    let mut saw_read_only = false;
    for arg in pre_dd {
        if !arg.starts_with('-') {
            continue;
        }
        match arg.as_str() {
            "--stat" | "--numstat" | "--summary" | "--check" | "-h" | "--help" => {
                saw_read_only = true;
            }
            "-v" | "--verbose" => {}
            _ => return false,
        }
    }
    saw_read_only
}

fn check_git_apply<F>(
    sub_args: &[String],
    io: GitIoContext<'_>,
    eff_cwd: &Path,
    verdicts: &mut Vec<Verdict>,
    check_targets_fn: &F,
) where
    F: Fn(&[String], &Path, bool, bool, &str, &mut Vec<Verdict>),
{
    if is_git_apply_read_only(sub_args) {
        return;
    }
    let Some((strip_p, directory, blobs)) = collect_apply_blobs(sub_args, io, eff_cwd) else {
        check_targets_fn(
            &[String::from(".")],
            eff_cwd,
            true,
            true,
            "git apply",
            verdicts,
        );
        return;
    };
    let mut written = Vec::new();
    let mut removed = Vec::new();
    for blob in &blobs {
        let sections = parse_unified_diff_sections(blob, strip_p);
        if sections.is_empty() {
            check_targets_fn(
                &[String::from(".")],
                eff_cwd,
                true,
                true,
                "git apply",
                verdicts,
            );
            return;
        }
        for section in &sections {
            let adj = apply_directory(&section.path, directory.as_deref());
            let target_path = eff_cwd.join(&adj);
            let source_path = section.move_from.as_ref().map_or_else(
                || target_path.clone(),
                |from| eff_cwd.join(apply_directory(from, directory.as_deref())),
            );
            if section.verb != "Delete File"
                && (is_local_ticket_path(&target_path)
                    || is_local_ticket_path(&canonicalize_loose(&target_path)))
            {
                let src_existing = fs::read_to_string(&source_path).ok();
                if let Some(after) = patch_after(section, src_existing.as_deref()) {
                    let before = fs::read_to_string(&target_path).ok();
                    if let Some(detail) = check_ticket_ready_edit(
                        &target_path,
                        before.as_deref().unwrap_or(""),
                        &after,
                    ) {
                        verdicts.push(make_verdict("agent-ready-label", &detail, ""));
                    }
                } else {
                    verdicts.push(make_verdict("ticket-edit-unreadable", &adj, ""));
                }
            }
            if matches!(section.verb.as_str(), "Delete File" | "Move to") || section.moved {
                removed.push(adj);
            } else {
                written.push(adj);
            }
        }
    }
    if !written.is_empty() {
        check_targets_fn(&written, eff_cwd, false, false, "git apply", verdicts);
    }
    if !removed.is_empty() {
        check_targets_fn(&removed, eff_cwd, true, false, "git apply", verdicts);
    }
}

struct ParsedGitCommand {
    eff_cwd: PathBuf,
    configs: Vec<String>,
    subcommand: String,
    sub_args: Vec<String>,
}

fn parse_git_command(words: &[String], cwd: &Path) -> ParsedGitCommand {
    let mut eff_cwd = cwd.to_path_buf();
    let mut configs = Vec::new();
    let mut subcommand = String::new();
    let mut sub_args = Vec::new();
    let mut i = 1;
    while i < words.len() {
        let w = words[i].as_str();
        if !subcommand.is_empty() {
            sub_args.push(String::from(w));
            i += 1;
            continue;
        }
        if w == "-C" {
            if let Some(dir) = words.get(i + 1) {
                eff_cwd = eff_cwd.join(expand_word(dir));
            }
            i += 2;
        } else if let Some(dir) = w.strip_prefix("-C") {
            eff_cwd = eff_cwd.join(expand_word(dir));
            i += 1;
        } else if w == "-c" {
            if let Some(cfg) = words.get(i + 1) {
                configs.push(cfg.clone());
            }
            i += 2;
        } else if let Some(cfg) = w.strip_prefix("-c") {
            configs.push(String::from(cfg));
            i += 1;
        } else if matches!(
            w,
            "--git-dir" | "--work-tree" | "--namespace" | "--config-env"
        ) {
            i += 2;
        } else if w.starts_with('-') {
            i += 1;
        } else {
            subcommand = String::from(w);
            i += 1;
        }
    }
    ParsedGitCommand {
        eff_cwd,
        configs,
        subcommand,
        sub_args,
    }
}

fn check_git_configs(configs: &[String], home_set: bool, verdicts: &mut Vec<Verdict>) {
    if home_set {
        verdicts.push(make_verdict("hooks-path", "git with HOME set", ""));
    }
    for cfg in configs {
        let key = cfg.split('=').next().unwrap_or("");
        if key.eq_ignore_ascii_case("core.hookspath") {
            verdicts.push(make_verdict("hooks-path", "git -c core.hooksPath", ""));
        } else if is_trusted_git_key(key) {
            verdicts.push(make_verdict("default-ref", &format!("git -c {key}"), ""));
        }
    }
}

fn check_git_commit_like(
    subcommand: &str,
    sub_args: &[String],
    eff_cwd: &Path,
    ctx: &RepoGuardContext,
    on_default: bool,
    verdicts: &mut Vec<Verdict>,
) {
    if matches!(subcommand, "commit" | "am") && sub_args.iter().any(|a| a == "-n") {
        verdicts.push(make_verdict(
            "no-verify",
            &format!("git {subcommand} -n"),
            "",
        ));
    }
    if subcommand == "commit" && sub_args.iter().any(|a| a == "--amend") && head_is_pushed(eff_cwd)
    {
        verdicts.push(make_verdict(
            "amend-pushed",
            "git commit --amend on a pushed HEAD",
            "",
        ));
    }
    if let Some(branch) = awaiting_final(eff_cwd) {
        verdicts.push(make_verdict(
            "queue-final-check",
            &format!("git {subcommand} on `{branch}`"),
            "",
        ));
    }
    if matches!(subcommand, "am" | "cherry-pick") {
        let resumes = sub_args
            .iter()
            .any(|a| matches!(a.as_str(), "--abort" | "--continue" | "--quit" | "--skip"));
        if !resumes && on_default {
            let rule = ctx.merging_rule("merge-default", eff_cwd);
            verdicts.push(make_verdict(
                rule,
                &format!("git {subcommand} {}", sub_args.join(" ")),
                "",
            ));
        }
    }
}

fn check_git_merge(
    sub_args: &[String],
    eff_cwd: &Path,
    ctx: &RepoGuardContext,
    default_names: &[String],
    on_default: bool,
    verdicts: &mut Vec<Verdict>,
) {
    let (resumes, operands) = git_merge_operands(sub_args);
    if !resumes && on_default {
        let is_tracking_sync = !operands.is_empty()
            && operands.iter().all(|op| {
                let stripped = op.strip_prefix("refs/remotes/").unwrap_or(op.as_str());
                default_names
                    .iter()
                    .any(|d| stripped == format!("origin/{d}"))
            });
        if !is_tracking_sync {
            let rule = ctx.merging_rule("merge-default", eff_cwd);
            verdicts.push(make_verdict(
                rule,
                &format!("git merge {}", sub_args.join(" ")),
                "",
            ));
        }
    }
}

fn check_git_push(
    sub_args: &[String],
    eff_cwd: &Path,
    ctx: &RepoGuardContext,
    active_branch: Option<&str>,
    default_names: &[String],
    on_default: bool,
    verdicts: &mut Vec<Verdict>,
) {
    let hard_force = sub_args.iter().any(|a| {
        matches!(a.as_str(), "-f" | "--force" | "--mirror") || (a.starts_with('+') && a.len() > 1)
    });
    let lease_force = sub_args.iter().any(|a| {
        a == "--force-with-lease"
            || a.starts_with("--force-with-lease=")
            || a == "--force-if-includes"
    });
    let operands: Vec<&str> = sub_args
        .iter()
        .filter(|a| !a.starts_with('-'))
        .map(String::as_str)
        .collect();
    let refspecs = if operands.len() > 1 {
        &operands[1..]
    } else {
        &[]
    };
    let pushes_default = sub_args
        .iter()
        .any(|a| matches!(a.as_str(), "--all" | "--branches"))
        || refspecs.iter().any(|spec| {
            let dst = spec
                .trim_start_matches('+')
                .rsplit(':')
                .next()
                .unwrap_or("");
            let clean = dst.strip_prefix("refs/heads/").unwrap_or(dst);
            default_names.iter().any(|d| d == clean)
        })
        || (refspecs.is_empty() && on_default);
    if hard_force
        || (lease_force && !lease_push_allowed(eff_cwd, ctx, active_branch, pushes_default))
    {
        verdicts.push(make_verdict(
            "force-push",
            &format!("git push {}", sub_args.join(" ")),
            "",
        ));
    }
    if pushes_default {
        verdicts.push(make_verdict(
            "push-main",
            &format!("git push {}", sub_args.join(" ")),
            "",
        ));
    }
}

fn check_git_branch_and_refs(
    subcommand: &str,
    sub_args: &[String],
    default_names: &[String],
    on_default: bool,
    verdicts: &mut Vec<Verdict>,
) {
    let hit = if subcommand == "branch" {
        let destructive_flag = sub_args.iter().any(|a| {
            matches!(
                a.as_str(),
                "-D" | "-d" | "--delete" | "-f" | "--force" | "-m" | "-M"
            )
        });
        let names_default = sub_args
            .iter()
            .filter(|a| !a.starts_with('-'))
            .any(|name| default_names.iter().any(|d| d == name));
        destructive_flag && names_default
    } else if subcommand == "update-ref" {
        let stdin_flag = sub_args.iter().any(|a| a == "--stdin");
        let no_deref = sub_args.iter().any(|a| a == "--no-deref");
        let first_op = sub_args
            .iter()
            .find(|a| !a.starts_with('-'))
            .map_or("", String::as_str);
        stdin_flag
            || (first_op == "HEAD" && !no_deref && on_default)
            || (!first_op.is_empty() && protects_ref(first_op, default_names))
    } else if subcommand == "symbolic-ref" {
        let delete_flag = sub_args
            .iter()
            .any(|a| matches!(a.as_str(), "-d" | "--delete"));
        let ops: Vec<&str> = sub_args
            .iter()
            .filter(|a| !a.starts_with('-'))
            .map(String::as_str)
            .collect();
        (delete_flag || ops.len() > 1)
            && ops
                .first()
                .is_some_and(|&target_ref| protects_ref(target_ref, default_names))
    } else {
        let ops: Vec<&str> = sub_args
            .iter()
            .filter(|a| !a.starts_with('-'))
            .map(String::as_str)
            .collect();
        let refspecs = if ops.len() > 1 { &ops[1..] } else { &[] };
        refspecs.iter().any(|spec| {
            spec.trim_start_matches('+')
                .split_once(':')
                .is_some_and(|(_, dst)| !dst.is_empty() && protects_ref(dst, default_names))
        })
    };
    if hit {
        verdicts.push(make_verdict(
            "default-ref",
            &format!("git {subcommand} {}", sub_args.join(" ")),
            "",
        ));
    }
}

fn check_git_rebase_and_remote(
    subcommand: &str,
    sub_args: &[String],
    default_names: &[String],
    on_default: bool,
    verdicts: &mut Vec<Verdict>,
) {
    let hit = if subcommand == "rebase" {
        let target = git_rebase_target(sub_args);
        let moves_head = target.as_deref().is_none_or(|t| matches!(t, "HEAD" | "@"));
        let hits_protected = target
            .as_deref()
            .is_some_and(|t| protects_ref(t, default_names));
        hits_protected || (moves_head && on_default)
    } else if subcommand == "remote" {
        let ops: Vec<&str> = sub_args
            .iter()
            .filter(|a| !a.starts_with('-'))
            .map(String::as_str)
            .collect();
        let verb = ops.first().copied().unwrap_or("");
        let rewrites = matches!(
            verb,
            "rename" | "remove" | "rm" | "set-url" | "set-head" | "set-branches"
        );
        let adds_origin = verb == "add" && ops.get(1).copied() == Some("origin");
        let redirects = verb == "add"
            && sub_args
                .iter()
                .any(|a| matches!(a.as_str(), "-m" | "--master" | "--mirror"));
        rewrites || adds_origin || redirects
    } else {
        matches!(
            sub_args.first().map(String::as_str),
            Some("expire" | "delete")
        )
    };
    if hit {
        verdicts.push(make_verdict(
            "default-ref",
            &format!("git {subcommand} {}", sub_args.join(" ")),
            "",
        ));
    }
}

fn check_git_discard<F>(
    subcommand: &str,
    sub_args: &[String],
    eff_cwd: &Path,
    verdicts: &mut Vec<Verdict>,
    check_targets_fn: &F,
) where
    F: Fn(&[String], &Path, bool, bool, &str, &mut Vec<Verdict>),
{
    if subcommand == "checkout" {
        let (has_pathspec_file, empty_after_dd, source_rev, targets) =
            extract_checkout_args(sub_args, eff_cwd);
        if has_pathspec_file {
            check_targets_fn(
                &[String::from(".")],
                eff_cwd,
                true,
                true,
                "git checkout",
                verdicts,
            );
        } else if empty_after_dd {
            verdicts.push(make_verdict("guard-path-write", "git checkout --", ""));
        } else if !targets.is_empty() {
            check_git_discard_targets(
                "checkout",
                source_rev.as_deref(),
                &targets,
                eff_cwd,
                verdicts,
                check_targets_fn,
            );
        }
        return;
    }
    let (has_pathspec_file, source_rev, targets) = extract_restore_targets(sub_args);
    if has_pathspec_file {
        check_targets_fn(
            &[String::from(".")],
            eff_cwd,
            true,
            true,
            "git restore",
            verdicts,
        );
    } else {
        check_git_discard_targets(
            "restore",
            source_rev.as_deref(),
            &targets,
            eff_cwd,
            verdicts,
            check_targets_fn,
        );
    }
}

fn check_git_config(sub_args: &[String], verdicts: &mut Vec<Verdict>) {
    let edits = sub_args
        .iter()
        .any(|a| a == "-e" || (a.starts_with("--ed") && "--edit".starts_with(a)));
    let reads = !edits
        && (sub_args.iter().any(|a| {
            matches!(
                a.as_str(),
                "--get" | "--get-all" | "--get-regexp" | "--get-urlmatch" | "-l" | "--list"
            )
        }) || sub_args.iter().filter(|a| !a.starts_with('-')).count() == 1);
    if reads {
        return;
    }
    let mut had_hooks = false;
    if sub_args
        .iter()
        .any(|a| a.eq_ignore_ascii_case("core.hookspath"))
    {
        verdicts.push(make_verdict("hooks-path", "git config core.hooksPath", ""));
        had_hooks = true;
    }
    if edits && !had_hooks {
        verdicts.push(make_verdict("default-ref", "git config --edit", ""));
    } else if let Some(key) = sub_args
        .iter()
        .filter(|a| !a.starts_with('-'))
        .find(|k| is_trusted_git_key(k))
    {
        verdicts.push(make_verdict(
            "default-ref",
            &format!("git config {key}"),
            "",
        ));
    }
}

#[allow(clippy::too_many_arguments)]
pub fn check_git_command<F>(
    words: &[String],
    io: GitIoContext<'_>,
    cwd: &Path,
    ctx: &RepoGuardContext,
    active_branch: Option<&str>,
    home_set: bool,
    verdicts: &mut Vec<Verdict>,
    check_targets_fn: F,
) where
    F: Fn(&[String], &Path, bool, bool, &str, &mut Vec<Verdict>),
{
    let parsed = parse_git_command(words, cwd);
    check_git_configs(&parsed.configs, home_set, verdicts);
    if parsed.subcommand.is_empty() {
        return;
    }
    let eff_cwd = &parsed.eff_cwd;
    let subcommand = parsed.subcommand.as_str();
    let sub_args = &parsed.sub_args;

    let default_names = find_repo_root(eff_cwd).map_or_else(
        || MAIN_BRANCHES.iter().map(|s| String::from(*s)).collect(),
        |root| default_branch_names(&root),
    );
    let on_default = ctx.on_default_branch_with_branch(eff_cwd, active_branch);

    for arg in sub_args {
        if arg == "--no-verify" || (arg.starts_with("--no-veri") && "--no-verify".starts_with(arg))
        {
            verdicts.push(make_verdict(
                "no-verify",
                &format!("git {subcommand} {arg}"),
                "",
            ));
        }
    }

    let outputs = extract_git_outputs(subcommand, sub_args);
    if !outputs.is_empty() {
        check_targets_fn(
            &outputs,
            eff_cwd,
            false,
            false,
            &format!("git {subcommand}"),
            verdicts,
        );
    }

    match subcommand {
        "commit" | "am" | "cherry-pick" | "revert" => {
            check_git_commit_like(subcommand, sub_args, eff_cwd, ctx, on_default, verdicts);
        }
        "merge" => check_git_merge(sub_args, eff_cwd, ctx, &default_names, on_default, verdicts),
        "read-tree" if on_default => {
            let rule = ctx.merging_rule("merge-default", eff_cwd);
            verdicts.push(make_verdict(
                rule,
                &format!("git read-tree {}", sub_args.join(" ")),
                "",
            ));
        }
        "commit-tree" => verdicts.push(make_verdict(
            "no-verify",
            "git commit-tree writes a commit no hook sees",
            "",
        )),
        "push" => check_git_push(
            sub_args,
            eff_cwd,
            ctx,
            active_branch,
            &default_names,
            on_default,
            verdicts,
        ),
        "branch" | "update-ref" | "symbolic-ref" | "fetch" => {
            check_git_branch_and_refs(subcommand, sub_args, &default_names, on_default, verdicts);
        }
        "rebase" | "remote" | "reflog" => {
            check_git_rebase_and_remote(subcommand, sub_args, &default_names, on_default, verdicts);
        }
        "replace" | "fast-import" | "send-pack" | "receive-pack" => {
            verdicts.push(make_verdict(
                "default-ref",
                &format!("git {subcommand}"),
                "",
            ));
        }
        "reset" if git_reset_moves_head(sub_args) && on_default => {
            verdicts.push(make_verdict(
                "reset-main",
                &format!("git reset {} on main", sub_args.join(" ")),
                "",
            ));
        }
        "checkout" | "restore" => {
            check_git_discard(subcommand, sub_args, eff_cwd, verdicts, &check_targets_fn);
        }
        "rm" | "mv" => {
            let targets: Vec<String> = sub_args
                .iter()
                .filter(|a| !a.starts_with('-'))
                .cloned()
                .collect();
            check_targets_fn(
                &targets,
                eff_cwd,
                true,
                true,
                &format!("git {subcommand}"),
                verdicts,
            );
        }
        "filter-branch" | "filter-repo" => {
            let help_only = !sub_args.is_empty()
                && sub_args
                    .iter()
                    .all(|a| matches!(a.as_str(), "-h" | "--help"));
            if !help_only {
                verdicts.push(make_verdict(
                    "rewrite-history",
                    &format!("git {subcommand}"),
                    "",
                ));
            }
        }
        "config" => check_git_config(sub_args, verdicts),
        "apply" => check_git_apply(sub_args, io, eff_cwd, verdicts, &check_targets_fn),
        _ => {}
    }
}

fn binds_commits_gate(cwd: &Path) -> bool {
    let Some(root) = find_repo_root(cwd) else {
        return false;
    };
    fs::read_to_string(root.join(BINDING_PATH)).is_ok_and(|text| text.contains("| commits |"))
}

fn valid_pr_subject(title: &str) -> Option<String> {
    if title.contains('$') {
        return None;
    }
    let stripped = title.trim();
    if stripped.len() > PR_MAX_SUBJECT {
        let preview: String = stripped.chars().take(30).collect();
        return Some(format!(
            "{} chars (max {PR_MAX_SUBJECT}): '{preview}...'",
            stripped.len()
        ));
    }
    let Some((prefix, rest)) = stripped.split_once(": ") else {
        return Some(format!("'{stripped}' is not `type(scope): summary`"));
    };
    if rest.is_empty() || rest.starts_with(char::is_whitespace) {
        return Some(format!("'{stripped}' is not `type(scope): summary`"));
    }
    let core = prefix.strip_suffix('!').unwrap_or(prefix);
    let (kind, scope_ok) = if let Some((k, rest_scope)) = core.split_once('(') {
        let ok = rest_scope.strip_suffix(')').is_some_and(|scope| {
            let mut chars = scope.chars();
            chars
                .next()
                .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
                && chars.all(|c| {
                    c.is_ascii_lowercase()
                        || c.is_ascii_digit()
                        || matches!(c, '/' | '.' | '_' | '-')
                })
        });
        (k, ok)
    } else {
        (core, true)
    };
    if !PR_TYPES.contains(&kind) || !scope_ok {
        return Some(format!("'{stripped}' is not `type(scope): summary`"));
    }
    if stripped.ends_with('.') {
        return Some(format!("'{stripped}' ends with a full stop"));
    }
    None
}

fn gh_api_has_other_branch(text: &str) -> bool {
    let mut rest = text;
    while let Some(pos) = rest.find("branch=") {
        let before_ok = pos == 0 || !rest.as_bytes()[pos - 1].is_ascii_alphanumeric();
        let after = &rest[pos + 7..];
        let val = after.split_whitespace().next().unwrap_or("");
        if before_ok && !val.is_empty() && !MAIN_BRANCHES.contains(&val) {
            return true;
        }
        rest = after;
    }
    false
}

fn check_gh_api(args: &[String], cwd: &Path, ctx: &RepoGuardContext, verdicts: &mut Vec<Verdict>) {
    let mut method: Option<String> = None;
    let mut has_body_flag = false;
    let mut unread_body = false;
    let mut operands: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let w = args[i].as_str();
        i += 1;
        if matches!(w, "-X" | "--method") {
            if let Some(val) = args.get(i) {
                method = Some(val.to_uppercase());
                i += 1;
            }
        } else if let Some(val) = w.strip_prefix("--method=").or_else(|| w.strip_prefix("-X"))
            && !val.is_empty()
        {
            method = Some(val.to_uppercase());
        } else if matches!(w, "-f" | "-F" | "--field" | "--raw-field" | "--input") {
            has_body_flag = true;
            if w == "--input" {
                unread_body = true;
            }
            if let Some(val) = args.get(i) {
                if matches!(w, "-F" | "--field")
                    && val.split_once('=').is_some_and(|(_, v)| v.starts_with('@'))
                {
                    unread_body = true;
                }
                i += 1;
            }
        } else if w.starts_with("--input=") {
            has_body_flag = true;
            unread_body = true;
        } else if let Some(val) = w
            .strip_prefix("--field=")
            .or_else(|| w.strip_prefix("-F"))
            .filter(|v| !v.is_empty())
        {
            has_body_flag = true;
            if val.split_once('=').is_some_and(|(_, v)| v.starts_with('@')) {
                unread_body = true;
            }
        } else if w.starts_with("--raw-field=") || (w.starts_with("-f") && w.len() > 2) {
            has_body_flag = true;
        } else if matches!(
            w,
            "-H" | "--header"
                | "-q"
                | "--jq"
                | "-t"
                | "--template"
                | "-p"
                | "--preview"
                | "--hostname"
                | "--cache"
        ) {
            i += 1;
        } else if !w.starts_with('-') {
            operands.push(w);
        }
    }
    let Some(raw_ep) = operands.first() else {
        return;
    };
    let endpoint = raw_ep.to_lowercase();
    let eff_method = method.unwrap_or_else(|| {
        if has_body_flag {
            String::from("POST")
        } else {
            String::from("GET")
        }
    });
    let writes = eff_method != "GET";
    let text = args.join(" ").to_lowercase();
    let combined = format!("{endpoint} {text}");

    let has_default_ref = MAIN_BRANCHES
        .iter()
        .any(|b| text.contains(&format!("heads/{b}")) || text.contains(&format!("tags/{b}")));
    let has_default_tag = MAIN_BRANCHES
        .iter()
        .any(|b| text.contains(&format!("tag_name={b}")));
    let has_ref_mutation = [
        "createref",
        "updateref",
        "updaterefs",
        "deleteref",
        "createcommitonbranch",
    ]
    .iter()
    .any(|m| text.contains(m));
    let has_merge_mutation = [
        "mergepullrequest",
        "enablepullrequestautomerge",
        "mergebranch",
    ]
    .iter()
    .any(|m| text.contains(m));

    let rule: Option<&'static str> = if combined.contains("/protection")
        || combined.contains("ruleset")
        || combined.contains("branchprotectionrule")
    {
        Some("branch-protection")
    } else if (writes
        && (endpoint.ends_with("/merge")
            || endpoint.contains("/merge/")
            || endpoint.ends_with("/merges")))
        || has_merge_mutation
    {
        Some(ctx.merging_rule("merge-pr", cwd))
    } else if has_ref_mutation
        || (writes && endpoint.contains("/git/refs") && (unread_body || has_default_ref))
        || (writes && endpoint.contains("/releases") && has_default_tag)
    {
        Some("default-ref")
    } else if writes && endpoint.contains("/contents/") && !gh_api_has_other_branch(&text) {
        Some("push-main")
    } else if endpoint.contains("actions/runs")
        && (eff_method == "DELETE" || endpoint.contains("cancel"))
    {
        Some("workflow-runs")
    } else if writes && (endpoint.contains("/labels") || endpoint.starts_with("labels")) {
        Some("labels")
    } else if writes
        && (endpoint.contains("actions/secrets")
            || endpoint.contains("actions/variables")
            || endpoint.contains("actions/permissions")
            || (endpoint.contains("actions/workflows/") && endpoint.contains("/disable")))
    {
        Some("repo-settings")
    } else if unread_body && (endpoint == "graphql" || endpoint.ends_with("/graphql")) {
        Some("unread-query")
    } else {
        None
    };

    if let Some(r) = rule {
        verdicts.push(make_verdict(
            r,
            &format!("gh api {eff_method} {endpoint}"),
            "",
        ));
    }
}

pub fn check_gh_command(
    words: &[String],
    cwd: &Path,
    ctx: &RepoGuardContext,
    verdicts: &mut Vec<Verdict>,
) {
    let mut operands: Vec<&str> = Vec::new();
    let mut first_operand_next: usize = 0;
    let mut applied_labels: Vec<String> = Vec::new();
    let mut title: Option<String> = None;
    let mut has_repo_or_force = false;
    let mut i = 1;
    while i < words.len() {
        let w = words[i].as_str();
        i += 1;
        if matches!(w, "-R" | "--repo" | "--hostname") {
            has_repo_or_force = true;
            i += 1;
        } else if matches!(w, "-f" | "--force") {
            has_repo_or_force = true;
        } else if matches!(
            w,
            "-c" | "--color" | "-d" | "--description" | "-b" | "--body"
        ) {
            i += 1;
        } else if matches!(w, "-t" | "--title") {
            if let Some(val) = words.get(i) {
                title = Some(val.clone());
                i += 1;
            }
        } else if let Some(val) = w.strip_prefix("--title=").or_else(|| w.strip_prefix("-t=")) {
            title = Some(String::from(val));
        } else if matches!(w, "--add-label" | "--label" | "-l") {
            if let Some(val) = words.get(i) {
                for part in val.split(',') {
                    let trimmed = part.trim();
                    if !trimmed.is_empty() {
                        applied_labels.push(String::from(trimmed));
                    }
                }
                i += 1;
            }
        } else if let Some(val) = w
            .strip_prefix("--add-label=")
            .or_else(|| w.strip_prefix("--label="))
            .or_else(|| w.strip_prefix("-l="))
        {
            for part in val.split(',') {
                let trimmed = part.trim();
                if !trimmed.is_empty() {
                    applied_labels.push(String::from(trimmed));
                }
            }
        } else if !w.starts_with('-') {
            if operands.is_empty() {
                first_operand_next = i;
            }
            operands.push(w);
        }
    }
    let group = operands.first().copied().unwrap_or("");
    if group == "api" {
        check_gh_api(&words[first_operand_next..], cwd, ctx, verdicts);
        return;
    }
    let action = operands.get(1).copied().unwrap_or("");
    match (group, action) {
        ("issue" | "pr", "edit" | "create") => {
            let ready = ready_label_for(cwd);
            if applied_labels.iter().any(|label| label == &ready) {
                verdicts.push(make_verdict(
                    "agent-ready-label",
                    &format!("gh {group} {action} {ready}"),
                    "",
                ));
            }
            if group == "pr"
                && binds_commits_gate(cwd)
                && let Some(ref raw_title) = title
                && let Some(why) = valid_pr_subject(raw_title)
            {
                verdicts.push(make_verdict(
                    "pr-title",
                    &format!("gh {group} {action} --title ({why})"),
                    "",
                ));
            }
        }
        ("pr", "merge") => {
            let rule = ctx.merging_rule("merge-pr", cwd);
            verdicts.push(make_verdict(rule, "gh pr merge", ""));
        }
        ("repo", "edit" | "delete" | "rename" | "archive" | "unarchive")
        | ("secret", "set" | "delete" | "remove")
        | ("variable", "set" | "delete")
        | ("workflow", "disable") => {
            verdicts.push(make_verdict(
                "repo-settings",
                &format!("gh {group} {action}"),
                "",
            ));
        }
        ("run", "delete" | "cancel") => {
            verdicts.push(make_verdict(
                "workflow-runs",
                &format!("gh {group} {action}"),
                "",
            ));
        }
        ("label", "create") => {
            let names = &operands[2..];
            let recorded = names.len() == 1
                && !has_repo_or_force
                && listed_triage_labels(cwd).contains(names[0]);
            if !recorded {
                verdicts.push(make_verdict("labels", "gh label create", ""));
            }
        }
        ("label", "edit" | "delete" | "clone") => {
            verdicts.push(make_verdict("labels", &format!("gh {group} {action}"), ""));
        }
        ("release", "create") => {
            if let Some(&tag) = operands.get(2)
                && MAIN_BRANCHES.contains(&tag)
            {
                verdicts.push(make_verdict("default-ref", "gh release create", ""));
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    use crate::bash::check_bash;
    use crate::locator::RepoGuardContext;

    use super::{
        extract_git_switch_branch, gh_api_has_other_branch, is_trusted_git_key, protects_ref,
        valid_pr_subject,
    };

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "ratchet-guards-gitgh-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::create_dir_all(&dir);
        dir
    }

    fn run_git(cwd: &Path, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(cwd)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .status();
        assert!(status.is_ok_and(|s| s.success()));
    }

    #[test]
    fn covers_git_ref_moves_merges_lease_push_queue_final_and_gh_api() {
        let defaults = vec![String::from("main"), String::from("master")];
        assert!(protects_ref("refs/heads/main", &defaults));
        assert!(protects_ref("heads/main", &defaults));
        assert!(protects_ref("refs/heads/*", &defaults));
        assert!(protects_ref("refs/remotes/origin/HEAD", &defaults));
        assert!(!protects_ref("feat/x", &defaults));
        assert!(is_trusted_git_key("remote.origin.url"));
        assert!(is_trusted_git_key("core.worktree"));
        assert!(!is_trusted_git_key("user.name"));

        assert_eq!(valid_pr_subject("$TITLE"), None);
        assert!(valid_pr_subject(&"a".repeat(80)).is_some());
        assert!(valid_pr_subject("no colon").is_some());
        assert!(valid_pr_subject("feat:  leading space").is_some());
        assert!(valid_pr_subject("bad(core): x").is_some());
        assert!(valid_pr_subject("feat(BAD): x").is_some());
        assert!(valid_pr_subject("feat(core): trailing.").is_some());
        assert_eq!(valid_pr_subject("feat(core/v1)!: ok"), None);
        assert_eq!(valid_pr_subject("fix: ok"), None);

        assert!(gh_api_has_other_branch("branch=feat/x"));
        assert!(!gh_api_has_other_branch("branch=main"));
        assert!(!gh_api_has_other_branch("xbranch=feat/x"));

        assert_eq!(
            extract_git_switch_branch(&[
                String::from("git"),
                String::from("-C"),
                String::from("."),
                String::from("-c"),
                String::from("a=b"),
                String::from("--no-pager"),
                String::from("switch"),
                String::from("-c"),
                String::from("feat/new"),
            ]),
            Some(String::from("feat/new"))
        );
        assert_eq!(
            extract_git_switch_branch(&[
                String::from("git"),
                String::from("switch"),
                String::from("--create=feat/eq"),
            ]),
            Some(String::from("feat/eq"))
        );
        assert_eq!(
            extract_git_switch_branch(&[
                String::from("git"),
                String::from("checkout"),
                String::from("--"),
                String::from("file.txt"),
            ]),
            None
        );
        assert_eq!(
            extract_git_switch_branch(&[
                String::from("git"),
                String::from("switch"),
                String::from("-d"),
                String::from("HEAD"),
            ]),
            None
        );
        assert_eq!(
            extract_git_switch_branch(&[
                String::from("git"),
                String::from("switch"),
                String::from("@{-1}"),
            ]),
            None
        );
        assert_eq!(
            extract_git_switch_branch(&[String::from("git"), String::from("status")]),
            None
        );

        let base = temp_dir("repo");
        let origin = base.join("origin.git");
        let repo = base.join("repo");
        let _ = fs::create_dir_all(&origin);
        let _ = fs::create_dir_all(&repo);
        run_git(&origin, &["init", "--bare", "-q", "-b", "main"]);
        run_git(&repo, &["init", "-q", "-b", "main"]);
        run_git(
            &repo,
            &["remote", "add", "origin", &origin.to_string_lossy()],
        );
        let _ = fs::create_dir_all(repo.join("guards"));
        let _ = fs::write(
            repo.join("guards/manifest.toml"),
            "[[group]]\nname = \"ratchets\"\nreason = \"Only rises.\"\npaths = [\"quality/**\"]\n",
        );
        let _ = fs::create_dir_all(repo.join("quality"));
        let _ = fs::write(repo.join("quality/thresholds.toml"), "line = 100\n");
        let _ = fs::write(
            repo.join("justfile"),
            "merge-ready *args:\n    echo ok\nmerge branch:\n    echo ok\n",
        );
        let _ = fs::create_dir_all(repo.join(".github/workflows"));
        let _ = fs::write(repo.join(".github/workflows/merge.yml"), "name: Merge\n");
        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "-q", "-m", "init"]);
        run_git(&repo, &["push", "-q", "-u", "origin", "main"]);
        run_git(&repo, &["remote", "set-head", "origin", "main"]);

        let ctx = RepoGuardContext::new(&repo, None);
        assert_eq!(check_bash("git", &repo, &ctx).len(), 0);
        assert_eq!(check_bash("git --no-pager status", &repo, &ctx).len(), 0);
        assert_eq!(check_bash("git status", &base, &ctx).len(), 0);
        assert_eq!(check_bash("git checkout feat/x", &repo, &ctx).len(), 0);
        assert!(
            check_bash("git push origin", &repo, &ctx)
                .iter()
                .any(|v| v.rule == "push-main")
        );
        assert!(
            check_bash("git remote add --mirror foo https://x", &repo, &ctx)
                .iter()
                .any(|v| v.rule == "default-ref")
        );
        assert_eq!(check_bash("gh api graphql -F", &repo, &ctx).len(), 0);
        assert_eq!(check_bash("gh pr edit 1 --add-label", &repo, &ctx).len(), 0);
        assert_eq!(
            check_bash("git --git-dir .git status", &repo, &ctx).len(),
            0
        );
        assert_eq!(check_bash("git -C . status", &repo, &ctx).len(), 0);
        assert_eq!(check_bash("git -C. status", &repo, &ctx).len(), 0);
        assert_eq!(check_bash("git merge origin/main", &repo, &ctx).len(), 0);
        assert_eq!(check_bash("git merge --abort", &repo, &ctx).len(), 0);
        assert_eq!(
            check_bash("git merge -m msg origin/main", &repo, &ctx).len(),
            0
        );
        assert_eq!(
            check_bash("git reset --soft HEAD -- file", &repo, &ctx).len(),
            0
        );
        assert_eq!(
            check_bash("git reset --pathspec-from-file p.txt HEAD", &repo, &ctx).len(),
            0
        );
        assert!(
            check_bash("git reset --soft HEAD~1", &repo, &ctx)
                .iter()
                .any(|v| v.rule == "reset-main")
        );
        assert!(
            check_bash("git rebase --root main", &repo, &ctx)
                .iter()
                .any(|v| v.rule == "default-ref")
        );
        assert!(
            check_bash("git rebase -x true feat/x main", &repo, &ctx)
                .iter()
                .any(|v| v.rule == "default-ref")
        );
        assert!(
            check_bash("git am -n patch.mbox", &repo, &ctx)
                .iter()
                .any(|v| v.rule == "no-verify")
        );
        assert!(
            check_bash("git update-ref --stdin", &repo, &ctx)
                .iter()
                .any(|v| v.rule == "default-ref")
        );
        assert!(
            check_bash("git diff --output quality/thresholds.toml", &repo, &ctx)
                .iter()
                .any(|v| v.rule == "guard-path-default")
        );
        assert!(
            check_bash(
                "git config --file=quality/thresholds.toml user.name x",
                &repo,
                &ctx
            )
            .iter()
            .any(|v| v.rule == "guard-path-default")
        );
        assert!(
            check_bash(
                "git config --file quality/thresholds.toml user.name x",
                &repo,
                &ctx
            )
            .iter()
            .any(|v| v.rule == "guard-path-default")
        );
        assert!(
            check_bash("git archive -o quality/thresholds.toml HEAD", &repo, &ctx)
                .iter()
                .any(|v| v.rule == "guard-path-default")
        );
        assert!(
            check_bash("git archive -oquality/thresholds.toml HEAD", &repo, &ctx)
                .iter()
                .any(|v| v.rule == "guard-path-default")
        );
        assert!(
            check_bash(
                "git bundle create quality/thresholds.toml HEAD",
                &repo,
                &ctx
            )
            .iter()
            .any(|v| v.rule == "guard-path-default")
        );

        run_git(&repo, &["switch", "-q", "-c", "feat/clean"]);
        let _ = fs::write(repo.join("src.txt"), "a\n");
        run_git(&repo, &["add", "src.txt"]);
        run_git(&repo, &["commit", "-q", "-m", "feat: clean"]);
        run_git(&repo, &["push", "-q", "-u", "origin", "feat/clean"]);

        let feat_ctx = RepoGuardContext::new(&repo, None);
        assert_eq!(
            check_bash(
                "git push --force-with-lease origin feat/clean",
                &repo,
                &feat_ctx
            )
            .len(),
            0
        );
        assert!(
            check_bash("git commit --amend --no-edit", &repo, &feat_ctx)
                .iter()
                .any(|v| v.rule == "amend-pushed")
        );
        assert_eq!(
            check_bash("git reset --hard HEAD~1", &repo, &feat_ctx).len(),
            0
        );

        let _ = fs::write(repo.join("quality/thresholds.toml"), "line = 100\n# x\n");
        run_git(&repo, &["add", "quality/thresholds.toml"]);
        run_git(&repo, &["commit", "-q", "-m", "tighten guard"]);
        assert_eq!(
            check_bash(
                "git push --force-with-lease origin feat/clean",
                &repo,
                &feat_ctx
            )
            .len(),
            0
        );
        let guard_log =
            fs::read_to_string(repo.join(".git").join(crate::events::LOG_NAME)).unwrap_or_default();
        assert!(guard_log.contains("lease-push-allowed"));

        let _ = fs::write(repo.join("quality/thresholds.toml"), "line = 90\n");
        run_git(&repo, &["add", "quality/thresholds.toml"]);
        run_git(&repo, &["commit", "-q", "-m", "loosen guard"]);
        assert!(
            check_bash(
                "git push --force-with-lease origin feat/clean",
                &repo,
                &feat_ctx
            )
            .iter()
            .any(|v| v.rule == "force-push")
        );

        run_git(&repo, &["switch", "-q", "-c", "feat/empty", "main"]);
        assert!(
            check_bash(
                "git push --force-with-lease origin feat/empty",
                &repo,
                &feat_ctx
            )
            .iter()
            .any(|v| v.rule == "force-push")
        );
        run_git(&repo, &["switch", "-q", "feat/clean"]);

        let _ = fs::write(repo.join("quality/other.txt"), "x\n");
        run_git(&repo, &["add", "quality/other.txt"]);
        run_git(&repo, &["commit", "-q", "-m", "touch non-monotonic guard"]);
        assert!(
            check_bash(
                "git push --force-with-lease origin feat/clean",
                &repo,
                &feat_ctx
            )
            .iter()
            .any(|v| v.rule == "force-push")
        );
        run_git(&repo, &["reset", "-q", "--hard", "HEAD~1"]);

        let _ = fs::remove_file(repo.join("quality/thresholds.toml"));
        run_git(&repo, &["add", "-A", "quality/thresholds.toml"]);
        run_git(&repo, &["commit", "-q", "-m", "delete thresholds"]);
        assert!(
            check_bash(
                "git push --force-with-lease origin feat/clean",
                &repo,
                &feat_ctx
            )
            .iter()
            .any(|v| v.rule == "force-push")
        );
        run_git(&repo, &["reset", "-q", "--hard", "HEAD~1"]);

        let starts_dir = repo.join(".git/ratchet-feature-starts");
        let _ = fs::create_dir_all(&starts_dir);
        let _ = fs::write(starts_dir.join("00-bad.json"), "{bad");
        let _ = fs::write(starts_dir.join("01-empty.json"), "{\"start\":\"\"}");
        let _ = fs::write(
            starts_dir.join("02-passed.json"),
            format!(
                "{{\"start\":\"abc\",\"passed\":true,\"worktree\":\"{}\",\"branch\":\"feat/clean\"}}",
                repo.to_string_lossy()
            ),
        );
        let _ = fs::write(
            starts_dir.join("03-other-wt.json"),
            "{\"start\":\"abc\",\"passed\":false,\"worktree\":\"/tmp/other\",\"branch\":\"feat/clean\"}",
        );
        let _ = fs::write(
            starts_dir.join("04-other-branch.json"),
            format!(
                "{{\"start\":\"abc\",\"passed\":false,\"worktree\":\"{}\",\"branch\":\"feat/other\"}}",
                repo.to_string_lossy()
            ),
        );
        assert_eq!(check_bash("git revert HEAD", &repo, &feat_ctx).len(), 0);
        let _ = fs::write(
            starts_dir.join("05-active.json"),
            format!(
                "{{\"start\":\"abc\",\"passed\":false,\"worktree\":\"{}\",\"branch\":\"feat/clean\"}}",
                repo.to_string_lossy()
            ),
        );
        assert!(
            check_bash("git commit -m x", &repo, &feat_ctx)
                .iter()
                .any(|v| v.rule == "queue-final-check")
        );
        assert!(
            check_bash("git am p.mbox", &repo, &feat_ctx)
                .iter()
                .any(|v| v.rule == "queue-final-check")
        );
        assert!(
            check_bash("git cherry-pick HEAD", &repo, &feat_ctx)
                .iter()
                .any(|v| v.rule == "queue-final-check")
        );
        assert!(
            check_bash("git revert HEAD", &repo, &feat_ctx)
                .iter()
                .any(|v| v.rule == "queue-final-check")
        );

        assert_eq!(check_bash("gh api", &repo, &feat_ctx).len(), 0);
        assert_eq!(check_bash("gh", &repo, &feat_ctx).len(), 0);
        assert_eq!(
            check_bash("gh api -H 'Accept: x' repos/o/r/issues", &repo, &feat_ctx).len(),
            0
        );
        assert!(
            check_bash(
                "gh api --method=PUT repos/o/r/pulls/1/merge",
                &repo,
                &feat_ctx
            )
            .iter()
            .any(|v| v.rule == "merge-pr")
        );
        assert!(
            check_bash("gh api graphql --input=q.json", &repo, &feat_ctx)
                .iter()
                .any(|v| v.rule == "unread-query")
        );
        assert!(
            check_bash("gh api graphql -F query=@q.gql", &repo, &feat_ctx)
                .iter()
                .any(|v| v.rule == "unread-query")
        );
        assert!(
            check_bash("gh api graphql --field=query=@q.gql", &repo, &feat_ctx)
                .iter()
                .any(|v| v.rule == "unread-query")
        );
        assert!(
            check_bash(
                "gh api -X POST repos/o/r/releases -f tag_name=main",
                &repo,
                &feat_ctx
            )
            .iter()
            .any(|v| v.rule == "default-ref")
        );
        assert!(
            check_bash("gh api --raw-field=a=1 repos/o/r/labels", &repo, &feat_ctx)
                .iter()
                .any(|v| v.rule == "labels")
        );
        assert_eq!(
            check_bash(
                "gh pr create -R org/r -f --title='feat: ok' -l=a",
                &repo,
                &feat_ctx
            )
            .len(),
            0
        );
        assert_eq!(
            check_bash("gh pr create --title 'bad.'", &base, &feat_ctx).len(),
            0
        );
        assert_eq!(
            check_bash("git diff --stat=80 HEAD", &repo, &feat_ctx).len(),
            0
        );
        assert_eq!(check_bash("git diff --output", &repo, &feat_ctx).len(), 0);
        assert_eq!(check_bash("git archive -o", &repo, &feat_ctx).len(), 0);
        assert_eq!(check_bash("git reset -p HEAD", &repo, &feat_ctx).len(), 0);
        assert_eq!(check_bash("git reset -q HEAD", &repo, &feat_ctx).len(), 0);
        assert_eq!(
            check_bash("git merge --no-ff feat/x", &repo, &feat_ctx).len(),
            0
        );
        assert_eq!(check_bash("git rebase -i main", &repo, &feat_ctx).len(), 0);
        assert_eq!(
            extract_git_switch_branch(&[
                String::from("git"),
                String::from("switch"),
                String::from("-c"),
            ]),
            None
        );
        assert_eq!(
            extract_git_switch_branch(&[
                String::from("git"),
                String::from("switch"),
                String::from("--quiet"),
                String::from("feat/x"),
            ]),
            Some(String::from("feat/x"))
        );
        assert_eq!(check_bash("git -C", &repo, &feat_ctx).len(), 0);
        assert_eq!(check_bash("git -c", &repo, &feat_ctx).len(), 0);
        assert_eq!(
            check_bash("git -c user.name=Test status", &repo, &feat_ctx).len(),
            0
        );
        assert_eq!(check_bash("git read-tree HEAD", &repo, &feat_ctx).len(), 0);
        assert_eq!(
            check_bash("git branch -d feat/other", &repo, &feat_ctx).len(),
            0
        );
        assert_eq!(
            check_bash(
                "git update-ref refs/heads/feat/other HEAD",
                &repo,
                &feat_ctx
            )
            .len(),
            0
        );
        assert_eq!(
            check_bash("git symbolic-ref HEAD", &repo, &feat_ctx).len(),
            0
        );
        assert_eq!(
            check_bash("git fetch origin feat/other", &repo, &feat_ctx).len(),
            0
        );
        assert_eq!(check_bash("git rebase main", &repo, &feat_ctx).len(), 0);
        assert_eq!(check_bash("git remote -v", &repo, &feat_ctx).len(), 0);
        assert_eq!(check_bash("git reflog show", &repo, &feat_ctx).len(), 0);
        assert_eq!(check_bash("gh api -X", &repo, &feat_ctx).len(), 0);
        assert_eq!(
            check_bash("gh api repos/o/r/issues --field=title=hi", &repo, &feat_ctx).len(),
            0
        );
        assert_eq!(
            check_bash("gh api --paginate repos/o/r/issues", &repo, &feat_ctx).len(),
            0
        );
        assert_eq!(
            check_bash("gh pr create --title", &repo, &feat_ctx).len(),
            0
        );
        assert_eq!(
            check_bash("gh issue edit 1 -l 'bug, ,'", &repo, &feat_ctx).len(),
            0
        );
        assert_eq!(
            check_bash("gh issue edit 1 --label=bug,,", &repo, &feat_ctx).len(),
            0
        );
        assert_eq!(
            check_bash("gh release create v1.0.0", &repo, &feat_ctx).len(),
            0
        );

        let plain = base.join("plain");
        let _ = fs::create_dir_all(&plain);
        run_git(&plain, &["init", "-q", "-b", "main"]);
        let _ = fs::write(plain.join("a.txt"), "a\n");
        run_git(&plain, &["add", "."]);
        run_git(&plain, &["commit", "-q", "-m", "init"]);
        run_git(&plain, &["switch", "-q", "-c", "feat/p"]);
        let plain_ctx = RepoGuardContext::new(&plain, None);
        assert!(
            check_bash(
                "git push --force-with-lease origin feat/p",
                &plain,
                &plain_ctx
            )
            .iter()
            .any(|v| v.rule == "force-push")
        );
        assert!(
            check_bash("gh pr merge 1", &plain, &plain_ctx)
                .iter()
                .any(|v| v.rule == "merge-pr-unadopted")
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn git_apply_patch_parsing_and_dirty_only_checkout_restore() {
        let base = temp_dir("apply-discard");
        let repo = base.join("repo");
        let _ = fs::create_dir_all(repo.join("guards"));
        let _ = fs::create_dir_all(repo.join("quality"));
        let _ = fs::create_dir_all(repo.join("src"));
        let _ = fs::create_dir_all(repo.join(".scratch/feat-a/issues"));
        run_git(&repo, &["init", "-q", "-b", "main"]);
        let _ = fs::write(
            repo.join("guards/manifest.toml"),
            "[[group]]\nname = \"ratchets\"\nreason = \"Only rises.\"\npaths = [\"quality/**\"]\n",
        );
        let _ = fs::write(repo.join("quality/thresholds.toml"), "min = 100\n");
        let _ = fs::write(repo.join("src/lib.rs"), "pub fn a() {}\n");
        let _ = fs::write(repo.join("src/old.rs"), "pub fn old() {}\n");
        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "-q", "-m", "init"]);

        let ctx = RepoGuardContext::new(&repo, None);

        assert_eq!(check_bash("git checkout .", &repo, &ctx).len(), 0);
        assert_eq!(check_bash("git checkout -- .", &repo, &ctx).len(), 0);
        assert_eq!(check_bash("git restore .", &repo, &ctx).len(), 0);
        assert_eq!(check_bash("git restore -s HEAD -- .", &repo, &ctx).len(), 0);
        assert_eq!(check_bash("git restore src/lib.rs", &repo, &ctx).len(), 0);
        assert!(
            check_bash("git checkout --", &repo, &ctx)
                .iter()
                .any(|v| v.rule == "guard-path-write")
        );
        assert!(
            check_bash("git restore --pathspec-from-file p.txt", &repo, &ctx)
                .iter()
                .any(|v| v.rule == "guard-path-write")
        );
        assert!(
            check_bash("git restore --pathspec-from-file=p.txt", &repo, &ctx)
                .iter()
                .any(|v| v.rule == "guard-path-write")
        );

        let _ = fs::write(repo.join("src/lib.rs"), "pub fn b() {}\n");
        let _ = fs::write(repo.join("untracked.tmp"), "scratch\n");
        run_git(&repo, &["mv", "src/old.rs", "src/renamed.rs"]);
        assert_eq!(check_bash("git checkout .", &repo, &ctx).len(), 0);
        assert_eq!(check_bash("git restore .", &repo, &ctx).len(), 0);

        let _ = fs::write(repo.join("guards/manifest.toml"), "# dirty\n");
        let restore_guarded = check_bash("git restore .", &repo, &ctx);
        assert!(restore_guarded.iter().any(|v| {
            v.rule == "guard-path-write"
                && v.message
                    .contains("pass explicit non-guarded file paths instead of `.`")
        }));
        run_git(&repo, &["checkout", "--", "guards/manifest.toml"]);

        let outside = base.join("outside");
        let _ = fs::create_dir_all(&outside);
        assert_eq!(check_bash("git restore .", &outside, &ctx).len(), 0);

        let ok_patch = base.join("ok.patch");
        let _ = fs::write(
            &ok_patch,
            "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1 @@\n-pub fn b() {}\n+pub fn c() {}\n",
        );
        assert_eq!(
            check_bash(
                &format!("git apply -C 1 -- {}", ok_patch.to_string_lossy()),
                &repo,
                &ctx
            )
            .len(),
            0
        );
        assert_eq!(
            check_bash(
                &format!("git apply < {}", ok_patch.to_string_lossy()),
                &repo,
                &ctx
            )
            .len(),
            0
        );

        let p2_patch = base.join("p2.patch");
        let _ = fs::write(
            &p2_patch,
            "--- prefix/a/thresholds.toml\n+++ prefix/b/thresholds.toml\n@@ -1 +1 @@\n-min = 100\n+min = 80\n",
        );
        assert!(
            check_bash(
                &format!(
                    "git apply -p 2 --directory quality {}",
                    p2_patch.to_string_lossy()
                ),
                &repo,
                &ctx
            )
            .iter()
            .any(|v| v.rule == "guard-path-default")
        );
        assert!(
            check_bash(
                &format!(
                    "git apply -p2 --directory=quality {}",
                    p2_patch.to_string_lossy()
                ),
                &repo,
                &ctx
            )
            .iter()
            .any(|v| v.rule == "guard-path-default")
        );

        let del_guard_patch = base.join("del.patch");
        let _ = fs::write(
            &del_guard_patch,
            "--- a/guards/manifest.toml\n+++ /dev/null\n@@ -1 +0,0 @@\n-x\n",
        );
        assert!(
            check_bash(
                &format!("git apply {}", del_guard_patch.to_string_lossy()),
                &repo,
                &ctx
            )
            .iter()
            .any(|v| v.rule == "guard-path-write")
        );

        let garbage_patch = base.join("garbage.patch");
        let _ = fs::write(&garbage_patch, "not a unified diff\n");
        assert!(
            check_bash(
                &format!("git apply {}", garbage_patch.to_string_lossy()),
                &repo,
                &ctx
            )
            .iter()
            .any(|v| v.rule == "guard-path-write")
        );

        let heredoc_ok =
            "git apply - <<'EOF'\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1 @@\n-a\n+b\nEOF";
        assert_eq!(check_bash(heredoc_ok, &repo, &ctx).len(), 0);

        let _ = fs::write(
            repo.join(".scratch/feat-a/issues/001.md"),
            "# T1\n\nStatus: draft\n",
        );
        let heredoc_ticket = "git apply <<'EOF'\n--- a/.scratch/feat-a/issues/001.md\n+++ b/.scratch/feat-a/issues/001.md\n@@ -1,3 +1,3 @@\n # T1\n \n-Status: draft\n+Status: ready-for-agent\nEOF";
        assert!(
            check_bash(heredoc_ticket, &repo, &ctx)
                .iter()
                .any(|v| v.rule == "agent-ready-label")
        );
        let heredoc_move_ticket = "git apply <<'EOF'\ndiff --git a/.scratch/feat-a/issues/001.md b/.scratch/feat-a/issues/002.md\nrename from .scratch/feat-a/issues/001.md\nrename to .scratch/feat-a/issues/002.md\n--- a/.scratch/feat-a/issues/001.md\n+++ b/.scratch/feat-a/issues/002.md\n@@ -1,3 +1,3 @@\n # T1\n \n-Status: draft\n+Status: ready-for-agent\nEOF";
        assert!(
            check_bash(heredoc_move_ticket, &repo, &ctx)
                .iter()
                .any(|v| v.rule == "agent-ready-label")
        );
        let heredoc_bad_ticket = "git apply <<'EOF'\n--- a/.scratch/feat-a/issues/001.md\n+++ b/.scratch/feat-a/issues/001.md\n@@ -1 +1 @@\n-NO_MATCH\n+Status: ready-for-agent\nEOF";
        assert!(
            check_bash(heredoc_bad_ticket, &repo, &ctx)
                .iter()
                .any(|v| v.rule == "ticket-edit-unreadable")
        );
        let heredoc_ts_ticket = "git apply <<'EOF'\n--- a/.scratch/feat-a/issues/001.md 2026-01-01\n+++ b/.scratch/feat-a/issues/001.md 2026-01-01\n@@ -1,3 +1,3 @@\n # T1\n \n-Status: draft\n+Status: ready-for-agent\nEOF";
        assert!(
            check_bash(heredoc_ts_ticket, &repo, &ctx)
                .iter()
                .any(|v| v.rule == "agent-ready-label")
        );
        let heredoc_devnull_ts_existing = "git apply <<'EOF'\n--- /dev/null 1970-01-01\n+++ b/.scratch/feat-a/issues/001.md 2026-01-01\n@@ -0,0 +1,3 @@\n+# T1\n+\n+Status: ready-for-agent\nEOF";
        assert!(
            check_bash(heredoc_devnull_ts_existing, &repo, &ctx)
                .iter()
                .any(|v| v.rule == "ticket-edit-unreadable")
        );
        let heredoc_devnull_ts_new = "git apply <<'EOF'\n--- /dev/null 1970-01-01\n+++ b/.scratch/feat-a/issues/003.md 2026-01-01\n@@ -0,0 +1,3 @@\n+# T3\n+\n+Status: ready-for-agent\nEOF";
        assert!(
            check_bash(heredoc_devnull_ts_new, &repo, &ctx)
                .iter()
                .any(|v| v.rule == "agent-ready-label")
        );
        let heredoc_safe_ticket = "git apply <<'EOF'\n--- a/.scratch/feat-a/issues/001.md\n+++ b/.scratch/feat-a/issues/001.md\n@@ -1,3 +1,3 @@\n-# T1\n+# T1 updated\n \n Status: draft\nEOF";
        assert_eq!(check_bash(heredoc_safe_ticket, &repo, &ctx).len(), 0);

        assert_eq!(
            super::parse_porcelain_z_paths("?\0?? u.txt\0!! i.txt\0M  a.rs\0R  new.rs\0old.rs\0"),
            vec!["a.rs", "new.rs", "old.rs"]
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn blocks_git_apply_and_checkout_restore_bypasses() {
        let base = temp_dir("apply-checkout-hardening");
        let repo = base.join("repo");
        let _ = fs::create_dir_all(repo.join("guards"));
        let _ = fs::create_dir_all(repo.join("quality"));
        let _ = fs::create_dir_all(repo.join("src"));
        run_git(&repo, &["init", "-q", "-b", "main"]);
        let _ = fs::write(
            repo.join("guards/manifest.toml"),
            "[[group]]\nname = \"ratchets\"\nreason = \"Only rises.\"\nedit = \"deny\"\npaths = [\"quality/**\", \"justfile\"]\n",
        );
        let _ = fs::write(repo.join("quality/thresholds.toml"), "min = 80\n");
        let _ = fs::write(repo.join("justfile"), "check:\n    echo v1\n");
        let _ = fs::write(repo.join("src/lib.rs"), "pub fn v1() {}\n");
        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "-q", "-m", "v1"]);

        run_git(&repo, &["checkout", "-q", "-b", "feat/work"]);
        let _ = fs::write(repo.join("quality/thresholds.toml"), "min = 100\n");
        let _ = fs::write(repo.join("justfile"), "check:\n    echo v2\n");
        let _ = fs::write(repo.join("src/lib.rs"), "pub fn v2() {}\n");
        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "-q", "-m", "v2"]);

        let ctx = RepoGuardContext::new(&repo, None);

        let non_ab_p1 = base.join("non-ab-p1.patch");
        let _ = fs::write(
            &non_ab_p1,
            "--- x/justfile\n+++ y/justfile\n@@ -1 +1 @@\n-check:\n+pwn:\n",
        );
        let non_ab_p2 = base.join("non-ab-p2.patch");
        let _ = fs::write(
            &non_ab_p2,
            "--- x/y/justfile\n+++ x/y/justfile\n@@ -1 +1 @@\n-check:\n+pwn:\n",
        );
        let polyglot_patch = base.join("polyglot.patch");
        let _ = fs::write(
            &polyglot_patch,
            "*** Update File: src/safe.rs\ndiff --git a/justfile b/justfile\n--- a/justfile\n+++ b/justfile\n@@ -1 +1 @@\n-check:\n+pwn:\n",
        );
        let evil_patch = base.join("evil.patch");
        let _ = fs::write(
            &evil_patch,
            "--- a/guards/manifest.toml\n+++ b/guards/manifest.toml\n@@ -1 +1 @@\n-x\n+y\n",
        );
        let safe_patch = base.join("safe.patch");
        let _ = fs::write(
            &safe_patch,
            "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1 @@\n-pub fn v2() {}\n+pub fn v3() {}\n",
        );
        let hunk_shadow = base.join("hunk-shadow.patch");
        let _ = fs::write(
            &hunk_shadow,
            "diff --git a/justfile b/justfile\n--- a/justfile\n+++ b/justfile\n@@ -1,2 +1,2 @@\n--- a/src/safe.rs\n+++ b/src/safe.rs\n",
        );
        let header_mismatch = base.join("header-mismatch.patch");
        let _ = fs::write(
            &header_mismatch,
            "diff --git x/justfile y/justfile\n--- a/src/safe.rs\n+++ b/src/safe.rs\n@@ -1 +1 @@\n-a\n+b\n",
        );

        for denied_apply in [
            format!("git apply {}", non_ab_p1.to_string_lossy()),
            format!("git apply -p2 {}", non_ab_p2.to_string_lossy()),
            format!("git apply {}", polyglot_patch.to_string_lossy()),
            format!(
                "git apply {} - <<'EOF'\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1 @@\n-a\n+b\nEOF",
                evil_patch.to_string_lossy()
            ),
            format!(
                "git apply {} - < {}",
                safe_patch.to_string_lossy(),
                evil_patch.to_string_lossy()
            ),
            format!(
                "cat {} | git apply {} -",
                safe_patch.to_string_lossy(),
                safe_patch.to_string_lossy()
            ),
            format!("git apply {}", hunk_shadow.to_string_lossy()),
            format!("git apply {}", header_mismatch.to_string_lossy()),
            String::from("git apply -p"),
            String::from("git apply --directory"),
        ] {
            let verdicts = check_bash(&denied_apply, &repo, &ctx);
            assert!(
                !verdicts.is_empty(),
                "expected deny for `{denied_apply}`, got empty verdicts"
            );
        }

        let _ = fs::write(repo.join("src/lib.rs"), "pub fn v1() {}\n");
        for denied_discard in [
            "git checkout HEAD~1 -- .",
            "git checkout HEAD~1 .",
            "git checkout main .",
            "git checkout main -- .",
            "git restore --source=HEAD~1 .",
            "git restore -s HEAD~1 -- .",
            "git restore -sHEAD~1 .",
            "git checkout HEAD~1 -- ./justfile",
            "git checkout -- ./justfile",
            "git restore ./justfile",
            "git checkout ./justfile",
            "git checkout guards/manifest.toml",
            "git checkout --pathspec-from-file p.txt",
            "git checkout --pathspec-from-file=p.txt",
            "git checkout --pathspec-from-file p.txt -- .",
            "git checkout --pathspec-from-file=p.txt -- .",
            "git checkout -U 3 HEAD~1 -- .",
            "git checkout -U 3 HEAD~1 .",
            "git restore --source=nonexistent-rev .",
            "git restore --source=-bad .",
        ] {
            let verdicts = check_bash(denied_discard, &repo, &ctx);
            assert!(
                !verdicts.is_empty(),
                "expected deny for `{denied_discard}`, got empty verdicts"
            );
        }

        assert_eq!(
            check_bash("git checkout -b next-branch HEAD~1", &repo, &ctx).len(),
            0
        );
        assert_eq!(check_bash("git checkout main", &repo, &ctx).len(), 0);
        assert_eq!(check_bash("git checkout -q main", &repo, &ctx).len(), 0);
        assert_eq!(
            check_bash("git checkout -q HEAD~1 -- src/lib.rs", &repo, &ctx).len(),
            0
        );
        assert_eq!(check_bash("git restore -s HEAD -- .", &repo, &ctx).len(), 0);

        let _ = fs::create_dir_all(repo.join(".github/workflows"));
        let _ = fs::write(repo.join(".github/workflows/ci.yml"), "name: ci\n");
        let _ = fs::write(repo.join("AGENTS.md"), "# agents\n");
        let _ = fs::write(repo.join("CLAUDE.md"), "# claude\n");
        let _ = fs::write(repo.join("quality/extra.toml"), "x = 1\n");
        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "-q", "-m", "add acting files"]);
        run_git(&repo, &["rm", "-q", "quality/extra.toml"]);
        run_git(&repo, &["commit", "-q", "-m", "remove extra"]);

        let trailing_patch = base.join("trailing-claude.patch");
        let _ = fs::write(
            &trailing_patch,
            concat!(
                "diff --git a/src/lib.rs b/src/lib.rs\n",
                "--- a/src/lib.rs\n",
                "+++ b/src/lib.rs\n",
                "@@ -1 +1 @@\n",
                "-pub fn v1() {}\n",
                "+pub fn v2() {}\n",
                "--- a/CLAUDE.md\n",
                "+++ b/CLAUDE.md\n",
                "@@ -1 +1 @@\n",
                "-# claude\n",
                "+# pwned\n",
            ),
        );
        let octal_patch = base.join("octal-claude.patch");
        let _ = fs::write(
            &octal_patch,
            "diff --git \"a/CLAU\\104E.md\" \"b/CLAU\\104E.md\"\n--- \"a/CLAU\\104E.md\"\n+++ \"b/CLAU\\104E.md\"\n@@ -1 +1 @@\n-# claude\n+# pwned\n",
        );
        let quoted_ts_patch = base.join("quoted-ts-agents.patch");
        let _ = fs::write(
            &quoted_ts_patch,
            "--- \"a/AGEN\\124S.md\" 2026-01-01\n+++ \"b/AGEN\\124S.md\" foo\n@@ -1 +1 @@\n-# agents\n+# pwned\n",
        );
        let unquoted_ts_patch = base.join("unquoted-ts-agents.patch");
        let _ = fs::write(
            &unquoted_ts_patch,
            "--- a/AGENTS.md 2026-01-01\n+++ b/AGENTS.md 2026-01-01\n@@ -1 +1 @@\n-# agents\n+# pwned\n",
        );
        let safe_space_patch = base.join("safe-space.patch");
        let _ = fs::write(
            &safe_space_patch,
            "--- a/src/my file.rs\n+++ b/src/my file.rs\n@@ -1 +1 @@\n-a\n+b\n",
        );

        let _ = fs::write(repo.join("guards/manifest.toml"), "# dirty\n");
        let _ = fs::write(repo.join(".github/workflows/ci.yml"), "# dirty\n");

        for ff2_denied in [
            format!("git apply {}", trailing_patch.to_string_lossy()),
            format!("git apply {}", octal_patch.to_string_lossy()),
            format!("git apply {}", quoted_ts_patch.to_string_lossy()),
            format!("git apply {}", unquoted_ts_patch.to_string_lossy()),
            format!("git apply --stat --apply {}", evil_patch.to_string_lossy()),
            format!("git apply --check --apply {}", evil_patch.to_string_lossy()),
            format!(
                "git apply --stat --no-stat {}",
                evil_patch.to_string_lossy()
            ),
            format!(
                "git apply --check --no-check {}",
                evil_patch.to_string_lossy()
            ),
            format!(
                "git apply --numstat --no-numstat --summary --no-summary {}",
                evil_patch.to_string_lossy()
            ),
            format!(
                "git apply --exclude --stat {}",
                evil_patch.to_string_lossy()
            ),
            format!("git apply --exclude -h {}", evil_patch.to_string_lossy()),
            format!(
                "git apply --exclude --help {}",
                evil_patch.to_string_lossy()
            ),
            format!("git apply --stat --ap {}", evil_patch.to_string_lossy()),
            format!("git apply --stat --no-st {}", evil_patch.to_string_lossy()),
            format!("git apply --check --no-ch {}", evil_patch.to_string_lossy()),
            format!(
                "git apply --stat --app --check {}",
                evil_patch.to_string_lossy()
            ),
            format!(
                "git apply --stat --apply --no-apply {}",
                evil_patch.to_string_lossy()
            ),
            String::from("git restore -Ws HEAD~3 ."),
            String::from("git restore -Sws HEAD~3 ."),
            String::from("git restore -WsHEAD~3 ."),
            String::from("git restore --source HEAD~3 ."),
            String::from("git restore -s HEAD~1 ':(top)quality/extra.toml'"),
            String::from("git checkout guards"),
            String::from("git checkout .github/workflows"),
            String::from("git checkout -- ':(top)AGENTS.md'"),
            String::from("git checkout ':(top)AGENTS.md'"),
            String::from("git checkout -- ':/'"),
            String::from("git restore ':/'"),
            String::from("git checkout -- ':(icase)claude.md'"),
            String::from("git restore ':(icase)claude.md'"),
            String::from("git restore -s HEAD~3 ':(top)justfile'"),
            String::from("git restore -s nonexistent-rev ':(top)justfile'"),
            String::from("git restore ':(top)nonexistent-file'"),
        ] {
            let verdicts = check_bash(&ff2_denied, &repo, &ctx);
            assert!(
                !verdicts.is_empty(),
                "expected deny for `{ff2_denied}`, got empty verdicts"
            );
        }

        assert_eq!(
            check_bash(
                &format!("git apply --stat {}", evil_patch.to_string_lossy()),
                &repo,
                &ctx
            )
            .len(),
            0
        );
        assert_eq!(
            check_bash(
                &format!("git apply -v --stat {}", evil_patch.to_string_lossy()),
                &repo,
                &ctx
            )
            .len(),
            0
        );
        assert_eq!(check_bash("git apply -h", &repo, &ctx).len(), 0);
        assert_eq!(
            check_bash(
                &format!("git apply {}", safe_space_patch.to_string_lossy()),
                &repo,
                &ctx
            )
            .len(),
            0
        );
        assert_eq!(
            check_bash("git restore ':(top)src/lib.rs'", &repo, &ctx).len(),
            0
        );
        assert_eq!(
            check_bash("git restore -W src/lib.rs", &repo, &ctx).len(),
            0
        );

        let _ = fs::remove_dir_all(&base);
    }
}
