use std::path::Path;

use crate::Verdict;
use crate::locator::{
    Hit, RepoGuardContext, expand_globs, expand_word_with_vars, resolve_filesystem_target,
};
use crate::manifest::{ATTESTATION_LOCK_GROUP, HOLDOUT_LOCK_GROUP};
use crate::rules::make_verdict;

use super::{ShellState, base_name};

fn emit_write_verdicts(
    hits: &[Hit],
    ctx: &RepoGuardContext,
    state: &ShellState,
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
        } else if ctx.lands_now_with_branch(
            &hit.canonical,
            state.active_branch.as_deref(),
            Some(&state.cwd),
        ) {
            "guard-path-default"
        } else {
            continue;
        };
        let display_path = if hit.path.is_empty() {
            "."
        } else {
            hit.path.as_str()
        };
        let detail = format!("{by} {display_path} ({})", hit.group.name);
        verdicts.push(make_verdict(rule, &detail, &hit.group.source));
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum TargetKind {
    Filesystem,
    ScriptLiteral,
}

fn has_parent_traversal(raw: &str) -> bool {
    raw.split(['/', '\\']).any(|seg| seg == "..")
}

#[allow(clippy::too_many_arguments)]
pub(super) fn check_targets(
    targets: &[String],
    cwd: &Path,
    ctx: &RepoGuardContext,
    state: &ShellState,
    destructive: bool,
    removing_root: bool,
    removing_from: Option<&Path>,
    kind: TargetKind,
    by: &str,
    verdicts: &mut Vec<Verdict>,
) {
    let mut hits = Vec::new();
    for raw in targets {
        if raw.is_empty() || raw == "-" || raw == "/dev/null" {
            continue;
        }
        let expanded = expand_word_with_vars(raw, &state.vars);
        let mut candidates: Vec<String> = Vec::new();
        if kind == TargetKind::ScriptLiteral && !has_parent_traversal(&expanded) {
            if let Some(fs_target) = resolve_filesystem_target(&expanded)
                && fs_target != "/dev/null"
            {
                candidates.push(fs_target);
            }
        } else {
            if expanded != "/dev/null" {
                candidates.push(expanded.clone());
            }
            if let Some(uri_target) = resolve_filesystem_target(&expanded)
                && uri_target != expanded
                && uri_target != "/dev/null"
            {
                candidates.push(uri_target);
            }
        }
        for fs_target in &candidates {
            let joined = cwd.join(fs_target);
            let resolved_paths = expand_globs(&joined);
            let mut matched_any = false;
            for path in &resolved_paths {
                if let Some(hit) = ctx.classify_with_root(
                    path,
                    destructive,
                    removing_from,
                    removing_root || removing_from.is_some(),
                ) {
                    hits.push(hit);
                    matched_any = true;
                }
                if let Some((rule, rel)) = ctx.is_acting_file(path) {
                    verdicts.push(make_verdict(rule, &rel, ""));
                }
            }
            if !matched_any && state.cwd_lost && ctx.could_hit(fs_target, destructive) {
                let verb = if destructive { "removed" } else { "changed" };
                verdicts.push(make_verdict(
                    "unresolved-directory",
                    &format!("{raw}, {verb} by {by}"),
                    "",
                ));
            }
        }
    }
    emit_write_verdicts(&hits, ctx, state, by, verdicts);
}

struct ParsedWriterArgs {
    operands: Vec<String>,
    flags: Vec<String>,
    target_dir: Option<String>,
    output_file: Option<String>,
}

fn consume_writer_flag_value(
    head: &str,
    arg: &str,
    val: &str,
    parsed: &mut ParsedWriterArgs,
) -> bool {
    if matches!(head, "cp" | "mv" | "install" | "ln") && matches!(arg, "-t" | "--target-directory")
    {
        parsed.target_dir = Some(String::from(val));
        return true;
    }
    if matches!(head, "curl" | "wget")
        && matches!(arg, "-o" | "--output" | "-O" | "--output-document" | "-P")
    {
        if arg == "-P" {
            parsed.target_dir = Some(String::from(val));
        } else {
            parsed.output_file = Some(String::from(val));
        }
        return true;
    }
    if matches!(head, "tar" | "unzip" | "patch")
        && matches!(
            arg,
            "-C" | "--directory" | "-d" | "-f" | "--file" | "-o" | "--output"
        )
    {
        if matches!(arg, "-C" | "--directory" | "-d") {
            parsed.target_dir = Some(String::from(val));
        } else {
            parsed.output_file = Some(String::from(val));
        }
        return true;
    }
    if matches!(head, "awk" | "gawk") && matches!(arg, "-i" | "--include" | "-f" | "-v" | "-F") {
        parsed.flags.push(format!("{arg}={val}"));
        return true;
    }
    matches!(head, "sed" | "perl" | "ruby")
        && matches!(arg, "-e" | "-f" | "--expression" | "--file")
}

fn parse_writer_args(head: &str, args: &[String]) -> ParsedWriterArgs {
    let mut parsed = ParsedWriterArgs {
        operands: Vec::new(),
        flags: Vec::new(),
        target_dir: None,
        output_file: None,
    };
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
                parsed.flags.push(String::from(flag));
                if matches!(flag, "--target-directory" | "--directory" | "--output-dir") {
                    parsed.target_dir = Some(String::from(val));
                } else if matches!(flag, "--output" | "--output-document" | "--file") {
                    parsed.output_file = Some(String::from(val));
                }
                continue;
            }
            parsed.flags.push(String::from(arg));
            if let Some(next_val) = args.get(i)
                && consume_writer_flag_value(head, arg, next_val, &mut parsed)
            {
                i += 1;
            }
            continue;
        }
        parsed.operands.push(String::from(arg));
    }
    parsed
}

fn extract_cp_mv_targets(
    operands: Vec<String>,
    target_dir: Option<String>,
    remove_sources: bool,
) -> (Vec<String>, Vec<String>) {
    let mut written = Vec::new();
    let mut removed = Vec::new();
    if let Some(dir) = target_dir {
        written.push(dir.clone());
        for src in &operands {
            if remove_sources {
                removed.push(src.clone());
            }
            written.push(format!("{dir}/{}", base_name(src)));
        }
    } else if operands.len() >= 2 {
        let dest = operands[operands.len() - 1].clone();
        written.push(dest.clone());
        for src in &operands[..operands.len() - 1] {
            if remove_sources {
                removed.push(src.clone());
            }
            written.push(format!("{dest}/{}", base_name(src)));
        }
    } else {
        written.extend(operands);
    }
    (written, removed)
}

fn extract_archive_targets(head: &str, parsed: ParsedWriterArgs) -> (Vec<String>, Vec<String>) {
    let mut written = Vec::new();
    let mut removed = Vec::new();
    if head == "tar" {
        let extract = parsed.flags.iter().any(|f| {
            f == "--extract"
                || f == "--get"
                || (f.starts_with('-') && !f.starts_with("--") && f.contains('x'))
        }) || parsed
            .operands
            .first()
            .is_some_and(|op| !op.starts_with('-') && op.contains('x') && parsed.flags.is_empty());
        if extract {
            removed.push(parsed.target_dir.unwrap_or_else(|| String::from(".")));
        }
    } else if head == "unzip" {
        let read_only = parsed
            .flags
            .iter()
            .any(|f| matches!(f.as_str(), "-l" | "-Z" | "-t" | "-p" | "-c" | "-v"));
        if !read_only {
            removed.push(parsed.target_dir.unwrap_or_else(|| String::from(".")));
        }
    } else if !parsed.flags.iter().any(|f| f == "--dry-run") {
        if let Some(out) = parsed.output_file {
            written.push(out);
        }
        if let Some(first) = parsed.operands.first() {
            let target = match parsed.target_dir {
                Some(dir) => format!("{dir}/{first}"),
                None => first.clone(),
            };
            written.push(target);
        } else {
            removed.push(parsed.target_dir.unwrap_or_else(|| String::from(".")));
        }
    }
    (written, removed)
}

pub(super) fn extract_writer_targets(head: &str, args: &[String]) -> (Vec<String>, Vec<String>) {
    let parsed = parse_writer_args(head, args);
    match head {
        "tee" | "sponge" => (parsed.operands, Vec::new()),
        "chmod" | "chown" | "chgrp" => {
            let has_ref = parsed
                .flags
                .iter()
                .any(|f| f == "--reference" || f.starts_with("--reference="));
            let skip = usize::from(!has_ref && parsed.operands.len() > 1);
            let targets = parsed.operands[skip..].to_vec();
            let recursive = parsed
                .flags
                .iter()
                .any(|f| f == "-R" || (f.starts_with("--rec") && "--recursive".starts_with(f)));
            if recursive {
                (Vec::new(), targets)
            } else {
                (targets, Vec::new())
            }
        }
        "cp" | "install" | "ln" | "rsync" => {
            extract_cp_mv_targets(parsed.operands, parsed.target_dir, false)
        }
        "mv" => extract_cp_mv_targets(parsed.operands, parsed.target_dir, true),
        "rm" | "rmdir" | "unlink" | "shred" | "truncate" => (Vec::new(), parsed.operands),
        "sed" | "perl" | "ruby" => {
            let in_place = parsed.flags.iter().any(|f| {
                f == "-i" || f == "--in-place" || (f.starts_with("-i") && !f.starts_with("--"))
            });
            if in_place {
                let has_script_flag = parsed.flags.iter().any(|f| {
                    matches!(f.as_str(), "-e" | "-f" | "--expression" | "--file")
                        || f.starts_with("-e")
                        || f.starts_with("-f")
                });
                let skip = usize::from(!has_script_flag && parsed.operands.len() > 1);
                (parsed.operands[skip..].to_vec(), Vec::new())
            } else {
                (Vec::new(), Vec::new())
            }
        }
        "dd" => {
            let written = parsed
                .operands
                .into_iter()
                .filter_map(|op| op.strip_prefix("of=").map(String::from))
                .collect();
            (written, Vec::new())
        }
        "curl" | "wget" => {
            let written = parsed
                .output_file
                .map(|out| match parsed.target_dir {
                    Some(dir) => format!("{dir}/{out}"),
                    None => out,
                })
                .into_iter()
                .collect();
            (written, Vec::new())
        }
        "awk" | "gawk" => {
            let inplace = parsed.flags.iter().any(|f| f.contains("inplace"));
            if !inplace {
                return (Vec::new(), Vec::new());
            }
            let start = usize::from(
                !parsed
                    .flags
                    .iter()
                    .any(|f| f == "-f" || f.starts_with("-f=")),
            );
            let written = if parsed.operands.len() > start {
                parsed.operands[start..].to_vec()
            } else {
                Vec::new()
            };
            (written, Vec::new())
        }
        "tar" | "unzip" | "patch" => extract_archive_targets(head, parsed),
        _ => (Vec::new(), Vec::new()),
    }
}
