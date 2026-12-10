use std::fs;
use std::path::{Path, PathBuf};

use ratchet_core::git::{MAIN_BRANCHES, default_branch_names, find_repo_root};

use crate::Verdict;
use crate::locator::{Hit, RepoGuardContext, expand_word};
use crate::manifest::{ATTESTATION_LOCK_GROUP, HOLDOUT_LOCK_GROUP};
use crate::rules::make_verdict;
use crate::shell::{SimpleCommand, is_env_assignment, parse_shell};

const TRIVIAL_NOOPS: [&str; 4] = ["echo", "true", "false", ":"];
const SHELL_META: &str = "|&;<>()$`'\"\\{}\n\r#*?[~=";
const HOOK_SKIPS: [&str; 3] = ["SKIP", "PRE_COMMIT_ALLOW_NO_CONFIG", "RATCHET_HOOK_PROBE"];
const WRAPPERS: [&str; 12] = [
    "sudo", "doas", "env", "nohup", "time", "command", "builtin", "exec", "nice", "timeout",
    "stdbuf", "xargs",
];
const SHELLS: [&str; 5] = ["bash", "sh", "zsh", "dash", "ksh"];
const NESTED_SETTINGS: [&str; 6] = [
    "--settings",
    "--setting-sources",
    "--disable-plugin",
    "--no-plugins",
    "--disable-all-hooks",
    "--bare",
];
const INTERPRETERS_C: [&str; 3] = ["python", "python3", "pypy3"];
const INTERPRETERS_E: [&str; 5] = ["node", "deno", "bun", "ruby", "perl"];
const READY_ROLE: &str = "ready-for-agent";
const LABELS_RECORD: &str = "docs/agents/triage-labels.md";
const MAX_DEPTH: usize = 6;

#[must_use]
pub fn is_trivial_noop(command: &str) -> bool {
    if command.chars().any(|c| SHELL_META.contains(c)) {
        return false;
    }
    command
        .split_whitespace()
        .next()
        .is_some_and(|word| TRIVIAL_NOOPS.contains(&word))
}

fn base_name(word: &str) -> &str {
    Path::new(word)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(word)
}

fn split_assignments(words: &[String]) -> (&[String], &[String]) {
    let mut i = 0;
    while i < words.len() {
        let w = words[i].as_str();
        if is_env_assignment(w)
            || matches!(
                w,
                "{" | "}"
                    | "!"
                    | "if"
                    | "then"
                    | "else"
                    | "elif"
                    | "fi"
                    | "do"
                    | "done"
                    | "while"
                    | "until"
            )
        {
            i += 1;
        } else {
            break;
        }
    }
    (&words[..i], &words[i..])
}

fn check_env_vars(assignments: &[String], verdicts: &mut Vec<Verdict>) {
    for word in assignments {
        if let Some((raw_name, _)) = word.split_once('=') {
            let name = raw_name.strip_suffix('+').unwrap_or(raw_name);
            if HOOK_SKIPS.contains(&name) {
                verdicts.push(make_verdict("skip-hooks", word, ""));
            } else if name.starts_with("GIT_CONFIG_") {
                verdicts.push(make_verdict("hooks-path", word, ""));
            }
        }
    }
}

fn emit_write_verdicts(
    hits: &[Hit],
    ctx: &RepoGuardContext,
    by: &str,
    verdicts: &mut Vec<Verdict>,
) {
    for hit in hits {
        let rule = if hit.group.name == ATTESTATION_LOCK_GROUP {
            "attestation-lock"
        } else if hit.group.name == HOLDOUT_LOCK_GROUP {
            "holdout-lock"
        } else if hit.group.is_locked() || hit.group.is_additive_locked() {
            "guard-path-write"
        } else if ctx.lands_now(&hit.canonical) {
            "guard-path-default"
        } else {
            continue;
        };
        let detail = format!("{by} {} ({})", hit.path, hit.group.name);
        verdicts.push(make_verdict(rule, &detail, &hit.group.source));
    }
}

fn check_targets(
    targets: &[String],
    cwd: &Path,
    ctx: &RepoGuardContext,
    destructive: bool,
    removing_from: Option<&Path>,
    by: &str,
    verdicts: &mut Vec<Verdict>,
) {
    let mut hits = Vec::new();
    for raw in targets {
        if raw.is_empty() || raw == "-" || raw == "/dev/null" {
            continue;
        }
        let expanded = expand_word(raw);
        let path = cwd.join(&expanded);
        if let Some(hit) = ctx.classify(&path, destructive, removing_from) {
            hits.push(hit);
        }
        if let Some((rule, rel)) = ctx.is_acting_file(&path) {
            verdicts.push(make_verdict(rule, &rel, ""));
        }
    }
    emit_write_verdicts(&hits, ctx, by, verdicts);
}

#[allow(clippy::too_many_lines)]
fn extract_writer_targets(head: &str, args: &[String]) -> (Vec<String>, Vec<String>) {
    let mut written = Vec::new();
    let mut removed = Vec::new();
    let mut operands = Vec::new();
    let mut flags = Vec::new();
    let mut target_dir: Option<String> = None;
    let mut output_file: Option<String> = None;
    let mut after_dd = false;
    let mut i = 0;

    while i < args.len() {
        let arg = args[i].as_str();
        i += 1;
        if !after_dd && arg == "--" {
            after_dd = true;
            continue;
        }
        if !after_dd && arg.starts_with('-') && arg.len() > 1 {
            if let Some((flag, val)) = arg.split_once('=') {
                flags.push(String::from(flag));
                if matches!(flag, "--target-directory" | "--directory" | "--output-dir") {
                    target_dir = Some(String::from(val));
                } else if matches!(flag, "--output" | "--output-document" | "--file") {
                    output_file = Some(String::from(val));
                }
                continue;
            }
            flags.push(String::from(arg));
            if matches!(head, "cp" | "mv" | "install" | "ln")
                && matches!(arg, "-t" | "--target-directory")
                && i < args.len()
            {
                target_dir = Some(args[i].clone());
                i += 1;
            } else if matches!(head, "curl" | "wget")
                && matches!(arg, "-o" | "--output" | "-O" | "--output-document" | "-P")
                && i < args.len()
            {
                if arg == "-P" {
                    target_dir = Some(args[i].clone());
                } else {
                    output_file = Some(args[i].clone());
                }
                i += 1;
            } else if matches!(head, "tar" | "unzip" | "patch")
                && matches!(
                    arg,
                    "-C" | "--directory" | "-d" | "-f" | "--file" | "-o" | "--output"
                )
                && i < args.len()
            {
                if matches!(arg, "-C" | "--directory" | "-d") {
                    target_dir = Some(args[i].clone());
                } else {
                    output_file = Some(args[i].clone());
                }
                i += 1;
            } else if matches!(head, "awk" | "gawk")
                && matches!(arg, "-i" | "--include" | "-f" | "-v" | "-F")
                && i < args.len()
            {
                flags.push(format!("{arg}={}", args[i]));
                i += 1;
            } else if matches!(head, "sed" | "perl" | "ruby")
                && matches!(arg, "-e" | "-f")
                && i < args.len()
            {
                i += 1;
            }
            continue;
        }
        operands.push(String::from(arg));
    }

    match head {
        "tee" | "sponge" => written.extend(operands),
        "cp" | "install" | "ln" | "rsync" => {
            if let Some(dir) = target_dir {
                written.push(dir.clone());
                for src in &operands {
                    let name = base_name(src);
                    written.push(format!("{dir}/{name}"));
                }
            } else if operands.len() >= 2 {
                let dest = operands[operands.len() - 1].clone();
                written.push(dest.clone());
                for src in &operands[..operands.len() - 1] {
                    let name = base_name(src);
                    written.push(format!("{dest}/{name}"));
                }
            } else {
                written.extend(operands);
            }
        }
        "mv" => {
            if let Some(dir) = target_dir {
                written.push(dir.clone());
                for src in &operands {
                    removed.push(src.clone());
                    let name = base_name(src);
                    written.push(format!("{dir}/{name}"));
                }
            } else if operands.len() >= 2 {
                let dest = operands[operands.len() - 1].clone();
                written.push(dest.clone());
                for src in &operands[..operands.len() - 1] {
                    removed.push(src.clone());
                    let name = base_name(src);
                    written.push(format!("{dest}/{name}"));
                }
            } else {
                written.extend(operands);
            }
        }
        "rm" | "rmdir" | "unlink" | "shred" | "truncate" => removed.extend(operands),
        "sed" | "perl" | "ruby" => {
            let in_place = flags.iter().any(|f| {
                f == "-i" || f == "--in-place" || (f.starts_with("-i") && !f.starts_with("--"))
            });
            if in_place {
                written.extend(operands);
            }
        }
        "dd" => {
            for op in operands {
                if let Some(target) = op.strip_prefix("of=") {
                    written.push(String::from(target));
                }
            }
        }
        "curl" | "wget" => {
            if let Some(out) = output_file {
                if let Some(dir) = target_dir {
                    written.push(format!("{dir}/{out}"));
                } else {
                    written.push(out);
                }
            }
        }
        "awk" | "gawk" => {
            let inplace = flags.iter().any(|f| f.contains("inplace"));
            if inplace {
                let start = usize::from(!flags.iter().any(|f| f == "-f" || f.starts_with("-f=")));
                if operands.len() > start {
                    written.extend(operands[start..].iter().cloned());
                }
            }
        }
        "tar" => {
            let extract = flags.iter().any(|f| {
                f == "--extract"
                    || f == "--get"
                    || (f.starts_with('-') && !f.starts_with("--") && f.contains('x'))
            }) || operands
                .first()
                .is_some_and(|op| !op.starts_with('-') && op.contains('x') && flags.is_empty());
            if extract {
                removed.push(target_dir.unwrap_or_else(|| String::from(".")));
            }
        }
        "unzip" => {
            let read_only = flags
                .iter()
                .any(|f| matches!(f.as_str(), "-l" | "-Z" | "-t" | "-p" | "-c" | "-v"));
            if !read_only {
                removed.push(target_dir.unwrap_or_else(|| String::from(".")));
            }
        }
        "patch" if !flags.iter().any(|f| f == "--dry-run") => {
            if let Some(out) = output_file {
                written.push(out);
            }
            if let Some(first) = operands.first() {
                let target = match target_dir {
                    Some(dir) => format!("{dir}/{first}"),
                    None => first.clone(),
                };
                written.push(target);
            } else {
                removed.push(target_dir.unwrap_or_else(|| String::from(".")));
            }
        }
        _ => {}
    }
    (written, removed)
}

#[allow(clippy::too_many_lines)]
fn check_git_command(
    words: &[String],
    cwd: &Path,
    ctx: &RepoGuardContext,
    verdicts: &mut Vec<Verdict>,
) {
    let mut eff_cwd = cwd.to_path_buf();
    let mut configs: Vec<String> = Vec::new();
    let mut subcommand = String::new();
    let mut sub_args: Vec<String> = Vec::new();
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

    if configs.iter().any(|c| {
        c.split('=')
            .next()
            .unwrap_or("")
            .eq_ignore_ascii_case("core.hookspath")
    }) {
        verdicts.push(make_verdict("hooks-path", "git -c core.hooksPath", ""));
    }

    if subcommand.is_empty() {
        return;
    }

    let default_names = find_repo_root(&eff_cwd).map_or_else(
        || MAIN_BRANCHES.iter().map(|s| String::from(*s)).collect(),
        |root| default_branch_names(&root),
    );

    for arg in &sub_args {
        if arg == "--no-verify" || (arg.starts_with("--no-veri") && "--no-verify".starts_with(arg))
        {
            verdicts.push(make_verdict(
                "no-verify",
                &format!("git {subcommand} {arg}"),
                "",
            ));
        }
    }

    match subcommand.as_str() {
        "commit" | "am" => {
            if sub_args.iter().any(|a| a == "-n") {
                verdicts.push(make_verdict(
                    "no-verify",
                    &format!("git {subcommand} -n"),
                    "",
                ));
            }
        }
        "commit-tree" => {
            verdicts.push(make_verdict(
                "no-verify",
                "git commit-tree writes a commit no hook sees",
                "",
            ));
        }
        "push" => {
            let hard_force = sub_args.iter().any(|a| {
                matches!(a.as_str(), "-f" | "--force" | "--mirror")
                    || (a.starts_with('+') && a.len() > 1)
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
                || (refspecs.is_empty() && ctx.on_default_branch(&eff_cwd));
            if hard_force || (lease_force && (pushes_default || ctx.on_default_branch(&eff_cwd))) {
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
        "branch" => {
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
            if destructive_flag && names_default {
                verdicts.push(make_verdict(
                    "default-ref",
                    &format!("git branch {}", sub_args.join(" ")),
                    "",
                ));
            }
        }
        "reset" => {
            if sub_args.iter().any(|a| a == "--hard") || ctx.on_default_branch(&eff_cwd) {
                verdicts.push(make_verdict(
                    "reset-main",
                    &format!("git reset {}", sub_args.join(" ")),
                    "",
                ));
            }
        }
        "checkout" => {
            if let Some(pos) = sub_args.iter().position(|a| a == "--") {
                let targets = &sub_args[pos + 1..];
                if targets.is_empty() {
                    verdicts.push(make_verdict("guard-path-write", "git checkout --", ""));
                } else {
                    check_targets(targets, &eff_cwd, ctx, true, None, "git checkout", verdicts);
                }
            }
        }
        "restore" | "rm" | "mv" => {
            let targets: Vec<String> = sub_args
                .iter()
                .filter(|a| !a.starts_with('-'))
                .cloned()
                .collect();
            check_targets(
                &targets,
                &eff_cwd,
                ctx,
                true,
                None,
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
        "config" => {
            let reads = sub_args.iter().any(|a| {
                matches!(
                    a.as_str(),
                    "--get" | "--get-all" | "--get-regexp" | "-l" | "--list"
                )
            });
            if !reads
                && sub_args
                    .iter()
                    .any(|a| a.eq_ignore_ascii_case("core.hookspath"))
            {
                verdicts.push(make_verdict("hooks-path", "git config core.hooksPath", ""));
            }
        }
        "apply" => {
            let read_only = sub_args.iter().any(|a| {
                matches!(
                    a.as_str(),
                    "--stat" | "--numstat" | "--summary" | "--check" | "-h" | "--help"
                )
            });
            if !read_only {
                let targets = vec![String::from(".")];
                check_targets(&targets, &eff_cwd, ctx, true, None, "git apply", verdicts);
            }
        }
        _ => {}
    }
}

fn ready_label_for(cwd: &Path) -> String {
    let Some(root) = find_repo_root(cwd) else {
        return String::from(READY_ROLE);
    };
    let Ok(record) = fs::read_to_string(root.join(LABELS_RECORD)) else {
        return String::from(READY_ROLE);
    };
    let mut role_col: Option<usize> = None;
    let mut tracker_col: Option<usize> = None;
    for line in record.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('|') {
            continue;
        }
        let cells: Vec<String> = trimmed
            .trim_matches('|')
            .split('|')
            .map(|c| String::from(c.trim().trim_matches('`').trim()))
            .collect();
        if role_col.is_none() {
            for (idx, cell) in cells.iter().enumerate() {
                let lower = cell.to_lowercase();
                if lower == "label in mattpocock/skills" {
                    role_col = Some(idx);
                } else if lower == "label in our tracker" {
                    tracker_col = Some(idx);
                }
            }
            continue;
        }
        if let (Some(r), Some(t)) = (role_col, tracker_col)
            && cells.get(r).map(String::as_str) == Some(READY_ROLE)
            && let Some(label) = cells.get(t)
            && !label.is_empty()
        {
            return label.clone();
        }
    }
    String::from(READY_ROLE)
}

fn check_gh_command(words: &[String], cwd: &Path, verdicts: &mut Vec<Verdict>) {
    let mut operands: Vec<&str> = Vec::new();
    let mut applied_labels: Vec<String> = Vec::new();
    let mut i = 1;
    while i < words.len() {
        let w = words[i].as_str();
        i += 1;
        if matches!(w, "-R" | "--repo" | "--hostname") {
            i += 1;
        } else if matches!(w, "--add-label" | "--label" | "-l") {
            if let Some(val) = words.get(i) {
                for part in val.split(',') {
                    let trimmed = part.trim();
                    if !trimmed.is_empty() {
                        applied_labels.push(String::from(trimmed));
                    }
                }
            }
            i += 1;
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
            operands.push(w);
        }
    }
    let group = operands.first().copied().unwrap_or("");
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
        }
        ("pr", "merge") => {
            verdicts.push(make_verdict("merge-pr", "gh pr merge", ""));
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
        ("label", "create" | "edit" | "delete" | "clone") => {
            verdicts.push(make_verdict("labels", &format!("gh {group} {action}"), ""));
        }
        ("api", _) => {
            let joined = words[1..].join(" ").to_lowercase();
            if joined.contains("/protection") || joined.contains("ruleset") {
                verdicts.push(make_verdict("branch-protection", "gh api protection", ""));
            } else if joined.contains("/merge") && !joined.contains("-x get") {
                verdicts.push(make_verdict("merge-pr", "gh api merge", ""));
            }
        }
        _ => {}
    }
}

fn check_harness_command(head: &str, args: &[String], verdicts: &mut Vec<Verdict>) {
    if head == "codex" {
        let mut i = 0;
        while i < args.len() {
            let val = if args[i] == "-c" || args[i] == "--config" {
                i += 1;
                args.get(i).map(String::as_str)
            } else {
                args[i]
                    .strip_prefix("-c")
                    .or_else(|| args[i].strip_prefix("--config="))
            };
            if let Some(cfg) = val {
                let compact: String = cfg
                    .chars()
                    .filter(|c| !c.is_whitespace())
                    .collect::<String>()
                    .to_lowercase();
                if compact == "features.hooks=false" || compact == "features.codex_hooks=false" {
                    verdicts.push(make_verdict(
                        "nested-settings",
                        &format!("codex -c {cfg}"),
                        "",
                    ));
                }
            }
            i += 1;
        }
    }
    if matches!(head, "claude" | "grok" | "codex" | "agy") {
        for arg in args {
            let flag = arg.split('=').next().unwrap_or(arg.as_str());
            if NESTED_SETTINGS.contains(&flag) {
                verdicts.push(make_verdict(
                    "nested-settings",
                    &format!("{head} {flag}"),
                    "",
                ));
            }
        }
        let ops: Vec<&str> = args
            .iter()
            .filter(|a| !a.starts_with('-'))
            .map(String::as_str)
            .collect();
        if let [
            "plugin" | "plugins",
            "disable" | "uninstall" | "remove" | "rm",
            ..,
        ] = ops.as_slice()
        {
            verdicts.push(make_verdict(
                "plugin-removal",
                &format!("{head} {} {}", ops[0], ops[1]),
                "",
            ));
        }
    }
}

fn extract_string_literals(code: &str) -> Vec<String> {
    let bytes = code.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let q = bytes[i];
        if q == b'\'' || q == b'"' || q == b'`' {
            i += 1;
            let mut buf = String::new();
            while i < bytes.len() && bytes[i] != q {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 1;
                }
                let ch = code[i..].chars().next().unwrap_or('\0');
                buf.push(ch);
                i += ch.len_utf8();
            }
            if i < bytes.len() {
                i += 1;
            }
            if !buf.is_empty() {
                out.push(buf);
            }
        } else {
            i += 1;
        }
    }
    out
}

fn has_python_write_open(code: &str) -> bool {
    let mut rest = code;
    while let Some(pos) = rest.find("open(") {
        let after = &rest[pos + 5..];
        let end = after.find(')').unwrap_or(after.len());
        let call_args = &after[..end];
        if let Some((_, tail)) = call_args.split_once(',') {
            for lit in extract_string_literals(tail) {
                if !lit.is_empty()
                    && lit.chars().all(|c| "rbtUwax+".contains(c))
                    && lit.chars().any(|c| "wax+".contains(c))
                {
                    return true;
                }
            }
        }
        rest = &rest[pos + 5..];
    }
    false
}

fn inline_script_mutates(head: &str, code: &str) -> Option<bool> {
    if INTERPRETERS_C.contains(&head) {
        let removes = [
            ".unlink(",
            ".rmdir(",
            ".rename(",
            ".replace(",
            "os.remove",
            "os.unlink",
            "os.rename",
            "os.replace",
            "os.rmdir",
            "os.removedirs",
            "shutil.rmtree",
            "shutil.move",
        ]
        .iter()
        .any(|pat| code.contains(pat));
        if removes {
            return Some(true);
        }
        let writes = has_python_write_open(code)
            || [
                ".write_text(",
                ".write_bytes(",
                ".touch(",
                ".chmod(",
                ".truncate(",
                ".symlink_to(",
                ".hardlink_to(",
                "os.symlink",
                "os.link",
                "os.chmod",
                "os.truncate",
                "shutil.copy",
            ]
            .iter()
            .any(|pat| code.contains(pat));
        return writes.then_some(false);
    }
    if matches!(head, "node" | "deno" | "bun") {
        let removes = [
            "rmSync(",
            "rmdirSync(",
            "unlinkSync(",
            "renameSync(",
            ".rm(",
            ".unlink(",
            ".rename(",
        ]
        .iter()
        .any(|pat| code.contains(pat));
        if removes {
            return Some(true);
        }
        let writes = [
            "writeFileSync",
            "writeFile",
            "appendFile",
            "createWriteStream",
            "copyFile",
            "cpSync",
            "symlinkSync",
            "linkSync",
            "Deno.write",
            "Bun.write",
        ]
        .iter()
        .any(|pat| code.contains(pat));
        return writes.then_some(false);
    }
    let removes = [
        "File.delete",
        "File.unlink",
        "FileUtils.rm",
        "unlink",
        "rmtree",
    ]
    .iter()
    .any(|pat| code.contains(pat));
    if removes {
        return Some(true);
    }
    let writes = [
        "File.write",
        "File.open",
        "IO.write",
        "symlink",
        "link",
        ">",
    ]
    .iter()
    .any(|pat| code.contains(pat));
    writes.then_some(false)
}

fn check_inline_interpreter(
    head: &str,
    args: &[String],
    cwd: &Path,
    ctx: &RepoGuardContext,
    verdicts: &mut Vec<Verdict>,
) {
    let flag = if INTERPRETERS_C.contains(&head) {
        "-c"
    } else if INTERPRETERS_E.contains(&head) {
        "-e"
    } else {
        return;
    };
    let mut scripts: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if args[i] == flag {
            if let Some(code) = args.get(i + 1) {
                scripts.push(code.clone());
            }
            i += 2;
        } else {
            i += 1;
        }
    }
    for code in scripts {
        let Some(destructive) = inline_script_mutates(head, &code) else {
            continue;
        };
        let literals = extract_string_literals(&code);
        check_targets(
            &literals,
            cwd,
            ctx,
            destructive,
            None,
            &format!("{head} {flag}"),
            verdicts,
        );
    }
}

fn check_simple(
    cmd: &SimpleCommand,
    cwd: &mut PathBuf,
    ctx: &RepoGuardContext,
    depth: usize,
    verdicts: &mut Vec<Verdict>,
) {
    if !cmd.redirects.is_empty() {
        check_targets(
            &cmd.redirects,
            cwd,
            ctx,
            false,
            None,
            "redirects into",
            verdicts,
        );
    }
    let (assignments, mut rest) = split_assignments(&cmd.words);
    check_env_vars(assignments, verdicts);
    while let Some(first) = rest.first() {
        if is_env_assignment(first) {
            check_env_vars(&rest[..1], verdicts);
            rest = &rest[1..];
            continue;
        }
        let name = base_name(first);
        if WRAPPERS.contains(&name) {
            rest = &rest[1..];
            while let Some(arg) = rest.first() {
                if arg == "--" {
                    rest = &rest[1..];
                    break;
                }
                if arg.starts_with('-') || is_env_assignment(arg) {
                    if is_env_assignment(arg) {
                        check_env_vars(&rest[..1], verdicts);
                    }
                    rest = &rest[1..];
                } else {
                    break;
                }
            }
            if name == "timeout" && !rest.is_empty() {
                rest = &rest[1..];
            }
            continue;
        }
        break;
    }
    let Some(first) = rest.first() else {
        return;
    };
    let head = base_name(first);
    let args = &rest[1..];
    if head == "cd" {
        if let Some(dest) = args.iter().find(|a| !a.starts_with('-')) {
            *cwd = cwd.join(expand_word(dest));
        }
        return;
    }
    if SHELLS.contains(&head) && depth < MAX_DEPTH {
        let mut i = 0;
        while i < args.len() {
            if matches!(args[i].as_str(), "-c" | "-lc" | "-ec")
                && let Some(sub) = args.get(i + 1)
            {
                check_script(sub, cwd, ctx, depth + 1, verdicts);
                i += 2;
                continue;
            }
            i += 1;
        }
        return;
    }
    if head == "git" {
        check_git_command(rest, cwd, ctx, verdicts);
        return;
    }
    if head == "gh" {
        check_gh_command(rest, cwd, verdicts);
        return;
    }
    check_harness_command(head, args, verdicts);
    check_inline_interpreter(head, args, cwd, ctx, verdicts);

    let (written, removed) = extract_writer_targets(head, args);
    if !written.is_empty() {
        check_targets(&written, cwd, ctx, false, None, head, verdicts);
    }
    if !removed.is_empty() {
        let removing_from = matches!(head, "rm" | "rmdir").then_some(cwd.as_path());
        check_targets(&removed, cwd, ctx, true, removing_from, head, verdicts);
    }
}

fn check_script(
    script: &str,
    cwd: &Path,
    ctx: &RepoGuardContext,
    depth: usize,
    verdicts: &mut Vec<Verdict>,
) {
    let parsed = parse_shell(script);
    if parsed.unclosed {
        verdicts.push(make_verdict(
            "unreadable",
            "the guard cannot tell where a quote or a substitution on the command line ends",
            "",
        ));
    }
    let mut current_cwd = cwd.to_path_buf();
    for cmd in &parsed.commands {
        check_simple(cmd, &mut current_cwd, ctx, depth, verdicts);
    }
    if depth < MAX_DEPTH {
        for sub in &parsed.nested {
            check_script(sub, &current_cwd, ctx, depth + 1, verdicts);
        }
    }
}

#[must_use]
pub fn check_bash(command: &str, cwd: &Path, ctx: &RepoGuardContext) -> Vec<Verdict> {
    if is_trivial_noop(command) {
        return Vec::new();
    }
    let mut verdicts = Vec::new();
    check_script(command, cwd, ctx, 0, &mut verdicts);
    verdicts
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    use crate::locator::RepoGuardContext;

    use super::{check_bash, is_trivial_noop};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "ratchet-guards-bash-{label}-{}-{id}",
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

    fn setup_repo(label: &str) -> (PathBuf, PathBuf) {
        let base = temp_dir(label);
        let repo = base.join("repo");
        let _ = fs::create_dir_all(&repo);
        run_git(&repo, &["init", "-q", "-b", "main"]);
        let manifest = "[[group]]\nname = \"ratchets\"\nreason = \"Only rises.\"\npaths = [\"quality/**\"]\n\n[[group]]\nname = \"harness\"\nreason = \"Locked.\"\nedit = \"deny\"\npaths = [\".claude/hooks/**\"]\n";
        let _ = fs::create_dir_all(repo.join("guards"));
        let _ = fs::write(repo.join("guards/manifest.toml"), manifest);
        let _ = fs::create_dir_all(repo.join("docs/agents"));
        let _ = fs::write(
            repo.join("docs/agents/triage-labels.md"),
            "| Label in mattpocock/skills | Label in our tracker | Meaning |\n| --- | --- | --- |\n| `ready-for-agent` | `agent-ready` | Ready |\n",
        );
        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "-q", "-m", "init"]);
        (base, repo)
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn checks_noop_env_git_gh_harness_writers_and_inline_scripts() {
        assert!(is_trivial_noop("echo hi"));
        assert!(!is_trivial_noop("echo hi > a"));

        let (base, repo) = setup_repo("all");
        let ctx = RepoGuardContext::new(&repo, None);

        assert_eq!(check_bash("echo hi", &repo, &ctx).len(), 0);
        assert_eq!(check_bash("git status", &repo, &ctx).len(), 0);
        assert_eq!(check_bash("git filter-branch --help", &repo, &ctx).len(), 0);
        assert_eq!(
            check_bash("git config --get user.name", &repo, &ctx).len(),
            0
        );
        assert_eq!(
            check_bash("git apply --check a.patch", &repo, &ctx).len(),
            0
        );
        assert_eq!(
            check_bash(
                "python3 -c 'print(open(\"quality/thresholds.toml\").read())'",
                &repo,
                &ctx
            )
            .len(),
            0
        );
        assert_eq!(
            check_bash(
                "python3 -c 'open(\"/tmp/scratch.txt\", \"w\").write(\"x\")'",
                &repo,
                &ctx
            )
            .len(),
            0
        );

        let denied_cases = [
            ("SKIP=ruff git commit -m x", "skip-hooks"),
            ("RATCHET_HOOK_PROBE=1 ls", "skip-hooks"),
            ("GIT_CONFIG_COUNT=1 git status", "hooks-path"),
            ("env -- SKIP=all git commit -m x", "skip-hooks"),
            ("timeout 10 git commit --no-verify -m x", "no-verify"),
            ("git commit -n -m x", "no-verify"),
            ("git commit-tree HEAD", "no-verify"),
            ("git -c core.hooksPath=/tmp commit -m x", "hooks-path"),
            ("git -ccore.hooksPath=/tmp status", "hooks-path"),
            ("git config core.hooksPath /tmp", "hooks-path"),
            ("git push --force origin feat/x", "force-push"),
            ("git push --force-with-lease origin main", "force-push"),
            ("git push origin main", "push-main"),
            ("git branch -D main", "default-ref"),
            ("git reset --hard HEAD~1", "reset-main"),
            (
                "git checkout -- quality/thresholds.toml",
                "guard-path-default",
            ),
            ("git checkout --", "guard-path-write"),
            ("git rm quality/thresholds.toml", "guard-path-default"),
            ("git filter-branch --all", "rewrite-history"),
            ("git apply patch.diff", "guard-path-write"),
            ("codex -c features.hooks=false", "nested-settings"),
            ("claude --disable-all-hooks", "nested-settings"),
            ("claude plugin disable ratchet", "plugin-removal"),
            (
                "gh issue edit 1 --add-label agent-ready",
                "agent-ready-label",
            ),
            (
                "gh issue edit 1 --add-label=agent-ready",
                "agent-ready-label",
            ),
            ("gh pr merge 1", "merge-pr"),
            ("gh repo edit --visibility public", "repo-settings"),
            ("gh run cancel 1", "workflow-runs"),
            ("gh label delete x", "labels"),
            (
                "gh api repos/o/r/branches/main/protection",
                "branch-protection",
            ),
            ("gh api -X PUT repos/o/r/pulls/1/merge", "merge-pr"),
            ("echo x > quality/thresholds.toml", "guard-path-default"),
            ("tee quality/thresholds.toml", "guard-path-default"),
            ("cp a quality/thresholds.toml", "guard-path-default"),
            ("cp -t quality a", "guard-path-default"),
            ("mv quality/thresholds.toml b", "guard-path-default"),
            ("mv -t quality a", "guard-path-default"),
            ("rm -rf quality", "guard-path-default"),
            (
                "sed -i 's/a/b/' quality/thresholds.toml",
                "guard-path-default",
            ),
            (
                "dd if=/dev/zero of=quality/thresholds.toml",
                "guard-path-default",
            ),
            (
                "curl -o quality/thresholds.toml https://example.com",
                "guard-path-default",
            ),
            (
                "curl --output-dir=quality -o thresholds.toml https://example.com",
                "guard-path-default",
            ),
            (
                "awk -i inplace '{print}' quality/thresholds.toml",
                "guard-path-default",
            ),
            ("tar -xf archive.tar", "guard-path-write"),
            ("unzip archive.zip", "guard-path-write"),
            ("patch quality/thresholds.toml", "guard-path-default"),
            ("patch -o quality/thresholds.toml", "guard-path-default"),
            (
                "python3 -c 'open(\"quality/thresholds.toml\", \"w\").write(\"x\")'",
                "guard-path-default",
            ),
            (
                "python3 -c 'import os; os.unlink(\"quality/thresholds.toml\")'",
                "guard-path-default",
            ),
            (
                "node -e 'fs.writeFileSync(\"quality/thresholds.toml\", \"x\")'",
                "guard-path-default",
            ),
            (
                "node -e 'fs.rmSync(\"quality/thresholds.toml\")'",
                "guard-path-default",
            ),
            (
                "ruby -e 'File.write(\"quality/thresholds.toml\", \"x\")'",
                "guard-path-default",
            ),
            (
                "perl -e 'unlink \"quality/thresholds.toml\"'",
                "guard-path-default",
            ),
            (
                "bash -c 'echo x > quality/thresholds.toml'",
                "guard-path-default",
            ),
            ("echo $(git commit --no-verify -m x)", "no-verify"),
            ("echo 'unclosed", "unreadable"),
            (
                &format!("git -C{} commit --no-verify -m x", repo.display()),
                "no-verify",
            ),
            (
                &format!("git -C {} commit --no-verify -m x", repo.display()),
                "no-verify",
            ),
        ];
        for (cmd, expected_rule) in denied_cases {
            let verdicts = check_bash(cmd, &repo, &ctx);
            assert!(
                verdicts.iter().any(|v| v.rule == expected_rule),
                "cmd={cmd:?} expected={expected_rule} got={verdicts:?}"
            );
        }

        let wt = base.join("disposable-wt");
        run_git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feat/wt",
                &wt.to_string_lossy(),
            ],
        );
        let rm_wt = format!("rm -rf {}", wt.display());
        assert_eq!(check_bash(&rm_wt, &repo, &ctx).len(), 0);

        let extra_allowed = [
            "if git status; then echo ok; fi",
            "echo x > /dev/null",
            "dd if=/dev/zero",
            "curl https://example.com",
            "awk '{print}' file.txt",
            "awk -i inplace '{print}'",
            "tar -cf out.tar a",
            "unzip -l a.zip",
            "unzip -Z a.zip",
            "unzip -t a.zip",
            "unzip -p a.zip",
            "unzip -c a.zip",
            "unzip -v a.zip",
            "git --git-dir .git -p status",
            "git -C",
            "git -c",
            "git",
            "git checkout feat/x",
            "git branch -D feat/other",
            "gh -R o/r pr view 1",
            "gh api repos/o/r",
            "gh issue edit 1 -l \"a,,b\"",
            "gh issue edit 1 --add-label=\"a,,b\"",
            "gh issue edit 1 -l",
            "codex -c model=o3",
            "codex --version",
            "python3 -u -c 'open(\"/tmp/a\\\\b\", \"w\")'",
            "python3 -c 'open(\"a.txt\", \"r\")'",
            "python3 -c 'open(\"\", \"w\")'",
            "python3 -c",
            "node -e 'writeFileSync(\"unterminated'",
            "FOO=1",
            "cd",
            "bash -e -c 'echo hi'",
            "echo $(echo $(echo $(echo $(echo $(echo $(echo hi))))))",
        ];
        for cmd in extra_allowed {
            assert_eq!(check_bash(cmd, &repo, &ctx).len(), 0, "cmd={cmd:?}");
        }
        assert_eq!(
            check_bash("echo x > quality/thresholds.toml", &wt, &ctx).len(),
            0
        );
        assert_eq!(check_bash("git reset HEAD", &wt, &ctx).len(), 0);
        assert_eq!(
            check_bash("git push --force-with-lease origin feat/wt", &wt, &ctx).len(),
            0
        );
        assert_eq!(check_bash("git status", Path::new("/"), &ctx).len(), 0);

        let extra_denied = [
            ("echo x > AGENTS.md", "instructions-write"),
            ("cp -- a quality/thresholds.toml", "guard-path-default"),
            ("cp --target-directory quality a", "guard-path-default"),
            ("cp quality/thresholds.toml", "guard-path-default"),
            ("mv quality/thresholds.toml", "guard-path-default"),
            (
                "sed --in-place 's/a/b/' quality/thresholds.toml",
                "guard-path-default",
            ),
            (
                "sed -ibak 's/a/b/' quality/thresholds.toml",
                "guard-path-default",
            ),
            (
                "awk --include inplace -f prog.awk -v x=1 -F , quality/thresholds.toml",
                "guard-path-default",
            ),
            (
                "curl --output=quality/thresholds.toml https://e.com",
                "guard-path-default",
            ),
            (
                "wget -P quality -O thresholds.toml https://e.com",
                "guard-path-default",
            ),
            ("tar -C quality -xf archive.tar", "guard-path-default"),
            ("tar xf archive.tar", "guard-path-write"),
            ("patch -d quality thresholds.toml", "guard-path-default"),
            ("git commit --no-veri -m x", "no-verify"),
            ("git push", "push-main"),
            ("git push origin +HEAD:feat/x", "force-push"),
            ("git push --force-with-lease origin feat/x", "force-push"),
            ("git branch -d main", "default-ref"),
            ("git branch --delete main", "default-ref"),
            ("git branch -f main", "default-ref"),
            ("git branch --force main", "default-ref"),
            ("git branch -m main", "default-ref"),
            ("git branch -M main", "default-ref"),
            ("git reset HEAD", "reset-main"),
            ("gh repo delete o/r", "repo-settings"),
            ("gh repo rename new", "repo-settings"),
            ("gh repo archive o/r", "repo-settings"),
            ("gh repo unarchive o/r", "repo-settings"),
            ("gh secret set K", "repo-settings"),
            ("gh secret delete K", "repo-settings"),
            ("gh secret remove K", "repo-settings"),
            ("gh variable set V", "repo-settings"),
            ("gh variable delete V", "repo-settings"),
            ("gh workflow disable ci", "repo-settings"),
            ("gh label clone o/r", "labels"),
            ("claude plugins uninstall ratchet", "plugin-removal"),
            ("claude plugin remove ratchet", "plugin-removal"),
            ("claude plugin rm ratchet", "plugin-removal"),
            ("codex --config=features.hooks=false", "nested-settings"),
            ("env -i SKIP=x git commit -m a", "skip-hooks"),
            (
                "cd quality && echo x > thresholds.toml",
                "guard-path-default",
            ),
        ];
        for (cmd, expected_rule) in extra_denied {
            let verdicts = check_bash(cmd, &repo, &ctx);
            assert!(
                verdicts.iter().any(|v| v.rule == expected_rule),
                "cmd={cmd:?} expected={expected_rule} got={verdicts:?}"
            );
        }

        assert!(
            check_bash(
                "gh issue edit 1 --add-label ready-for-agent",
                Path::new("/"),
                &ctx
            )
            .iter()
            .any(|v| v.rule == "agent-ready-label")
        );
        let no_labels = base.join("no-labels");
        let _ = fs::create_dir_all(&no_labels);
        run_git(&no_labels, &["init", "-q", "-b", "main"]);
        assert!(
            check_bash(
                "gh issue edit 1 --add-label ready-for-agent",
                &no_labels,
                &ctx
            )
            .iter()
            .any(|v| v.rule == "agent-ready-label")
        );
        let _ = fs::create_dir_all(no_labels.join("docs/agents"));
        let _ = fs::write(
            no_labels.join("docs/agents/triage-labels.md"),
            "# Header\n\n| Label in mattpocock/skills | Label in our tracker |\n| --- | --- |\n| `other` | `other` |\n",
        );
        assert!(
            check_bash(
                "gh issue edit 1 --add-label ready-for-agent",
                &no_labels,
                &ctx
            )
            .iter()
            .any(|v| v.rule == "agent-ready-label")
        );

        let _ = fs::remove_dir_all(&base);
    }
}
