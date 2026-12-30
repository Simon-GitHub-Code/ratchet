use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use ratchet_core::ci_ops::justfile_ordered;
use ratchet_core::git::find_repo_root;

use crate::Verdict;
use crate::git_gh::{GitIoContext, check_gh_command, check_git_command, extract_git_switch_branch};
use crate::locator::{
    Hit, RepoGuardContext, expand_globs, expand_word_with_vars, home_dir,
    read_forge_check_push_justfile, resolve_filesystem_target,
};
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
const INTERPRETERS_E: [&str; 5] = ["node", "deno", "bun", "ruby", "perl"];
const DECLARERS: [&str; 5] = ["export", "declare", "typeset", "readonly", "local"];
const JUST_INSPECT_FLAGS: [&str; 12] = [
    "--list",
    "-l",
    "--dry-run",
    "-n",
    "--evaluate",
    "--show",
    "--summary",
    "--dump",
    "--variables",
    "--version",
    "--help",
    "-h",
];
const JUST_VALUE_FLAGS: [&str; 4] = ["-f", "--justfile", "-d", "--working-directory"];
const ALWAYS_SHARDED_RECIPES: [&str; 9] = [
    "check",
    "check-deep",
    "bite",
    "bite-all",
    "mutation",
    "test-stability",
    "test-stability-changed",
    "e2e",
    "coverage",
];
const MAX_DEPTH: usize = 6;

#[derive(Clone)]
struct ShellState {
    cwd: PathBuf,
    cwd_lost: bool,
    dir_stack: Vec<PathBuf>,
    vars: HashMap<String, String>,
    exported_homes: bool,
    active_branch: Option<String>,
    allow_ci_sharded_local: bool,
}

impl ShellState {
    fn new(cwd: &Path, allow_ci_sharded_local: bool) -> Self {
        Self {
            cwd: cwd.to_path_buf(),
            cwd_lost: false,
            dir_stack: Vec::new(),
            vars: HashMap::new(),
            exported_homes: false,
            active_branch: None,
            allow_ci_sharded_local,
        }
    }
}

fn is_ci_or_biting_with(ci: Option<&str>, biting: Option<&str>) -> bool {
    ci.is_some_and(|v| !v.is_empty()) || biting.is_some_and(|v| !v.is_empty())
}

fn is_ci_or_biting() -> bool {
    is_ci_or_biting_with(
        std::env::var("CI").ok().as_deref(),
        std::env::var("RATCHET_BITING").ok().as_deref(),
    )
}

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

fn is_python_interpreter(head: &str) -> bool {
    if matches!(head, "python" | "python2" | "python3" | "pypy" | "pypy3") {
        return true;
    }
    let suffix = head
        .strip_prefix("python")
        .or_else(|| head.strip_prefix("pypy"));
    suffix.is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit() || b == b'.'))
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

fn check_env_vars(assignments: &[String], verdicts: &mut Vec<Verdict>) -> bool {
    let mut home_set = false;
    for word in assignments {
        if let Some((raw_name, _)) = word.split_once('=') {
            let name = raw_name.strip_suffix('+').unwrap_or(raw_name);
            if HOOK_SKIPS.contains(&name) {
                verdicts.push(make_verdict("skip-hooks", word, ""));
            } else if name.starts_with("GIT_CONFIG") {
                verdicts.push(make_verdict("hooks-path", word, ""));
            } else if matches!(name, "HOME" | "XDG_CONFIG_HOME") {
                home_set = true;
            }
        }
    }
    home_set
}

fn record_literal_vars(assignments: &[String], vars: &mut HashMap<String, String>) {
    for word in assignments {
        if let Some((name, value)) = word.split_once('=')
            && !name.ends_with('+')
            && !value.is_empty()
            && !value.contains(['$', '`'])
            && !value.contains("_substitution_")
        {
            vars.insert(String::from(name), String::from(value));
        }
    }
}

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
enum TargetKind {
    Filesystem,
    ScriptLiteral,
}

fn has_parent_traversal(raw: &str) -> bool {
    raw.split(['/', '\\']).any(|seg| seg == "..")
}

#[allow(clippy::too_many_arguments)]
fn check_targets(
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
        "chmod" | "chown" | "chgrp" => {
            let recursive = flags
                .iter()
                .any(|f| f == "-R" || (f.starts_with("--rec") && "--recursive".starts_with(f)));
            if recursive {
                removed.extend(operands);
            } else {
                written.extend(operands);
            }
        }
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

fn check_harness_command(head: &str, args: &[String], verdicts: &mut Vec<Verdict>) {
    if head == "pre-commit" {
        if args.iter().any(|a| a == "uninstall") {
            verdicts.push(make_verdict("skip-hooks", "pre-commit uninstall", ""));
        }
        return;
    }
    if head == "pi" {
        if let Some(verb) = args.first()
            && matches!(verb.as_str(), "remove" | "uninstall")
        {
            verdicts.push(make_verdict("plugin-removal", &format!("pi {verb}"), ""));
        }
        return;
    }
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
            if NESTED_SETTINGS.contains(&flag) || arg.to_lowercase().contains("disableallhooks") {
                verdicts.push(make_verdict(
                    "nested-settings",
                    &format!("{head} {flag}"),
                    "",
                ));
            }
        }
        for pair in args.windows(2) {
            let noun = pair[0].as_str();
            let verb = pair[1].as_str();
            if matches!(noun, "plugin" | "plugins")
                && matches!(verb, "disable" | "uninstall" | "remove" | "rm")
            {
                verdicts.push(make_verdict(
                    "plugin-removal",
                    &format!("{head} {noun} {verb}"),
                    "",
                ));
            } else if noun == "marketplace" && matches!(verb, "remove" | "rm") {
                verdicts.push(make_verdict(
                    "plugin-removal",
                    &format!("{head} plugin marketplace {verb}"),
                    "",
                ));
            }
        }
    }
}

fn scan_quoted_literal(code: &str, start: usize) -> (String, usize, bool) {
    let bytes = code.as_bytes();
    let q = bytes[start];
    let triple =
        q != b'`' && start + 2 < bytes.len() && bytes[start + 1] == q && bytes[start + 2] == q;
    let mut i = start + if triple { 3 } else { 1 };
    let mut buf = String::new();
    while i < bytes.len() {
        if triple {
            if bytes[i] == q && i + 2 < bytes.len() && bytes[i + 1] == q && bytes[i + 2] == q {
                return (buf, i + 3, true);
            }
        } else if bytes[i] == q {
            return (buf, i + 1, true);
        }
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 1;
        }
        let ch = code[i..].chars().next().unwrap_or('\0');
        buf.push(ch);
        i += ch.len_utf8();
    }
    (buf, i, false)
}

fn extract_string_literals(code: &str) -> Vec<String> {
    let bytes = code.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let q = bytes[i];
        if q == b'\\' && i + 1 < bytes.len() {
            let ch = code[i + 1..].chars().next().unwrap_or('\0');
            i += 1 + ch.len_utf8();
        } else if q == b'\'' || q == b'"' || q == b'`' {
            let (buf, next, _) = scan_quoted_literal(code, i);
            i = next;
            if !buf.is_empty() {
                out.push(buf);
            }
        } else {
            i += 1;
        }
    }
    out
}

fn find_matching_delim(after: &str, open: u8, close: u8) -> Option<usize> {
    let bytes = after.as_bytes();
    let mut i = 0;
    let mut depth: usize = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\'' || b == b'"' {
            let (_, next, _) = scan_quoted_literal(after, i);
            i = next;
        } else if b == open {
            depth += 1;
            i += 1;
        } else if b == close {
            if depth == 0 {
                return Some(i);
            }
            depth -= 1;
            i += 1;
        } else {
            i += 1;
        }
    }
    None
}

fn split_top_level_args(s: &str) -> Vec<&str> {
    let bytes = s.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0;
    let mut i = 0;
    let mut depth: usize = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\'' | b'"' => {
                let (_, next, _) = scan_quoted_literal(s, i);
                i = next;
            }
            b'(' | b'[' | b'{' => {
                depth += 1;
                i += 1;
            }
            b')' | b']' | b'}' => {
                depth = depth.saturating_sub(1);
                i += 1;
            }
            b',' if depth == 0 => {
                parts.push(s[start..i].trim());
                i += 1;
                start = i;
            }
            _ => i += 1,
        }
    }
    let tail = s[start..].trim();
    if !tail.is_empty() {
        parts.push(tail);
    }
    parts
}

fn parse_python_plain_string(expr: &str) -> Option<String> {
    let s = expr.trim();
    let bytes = s.as_bytes();
    let start = if bytes.first().is_some_and(|b| matches!(b, b'\'' | b'"')) {
        0
    } else if bytes.len() >= 2
        && matches!(bytes[0], b'r' | b'R')
        && matches!(bytes[1], b'\'' | b'"')
    {
        1
    } else {
        return None;
    };
    let (val, end, closed) = scan_quoted_literal(s, start);
    (closed && end == bytes.len()).then_some(val)
}

fn is_python_ident(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn split_top_level_slash(expr: &str) -> Option<(&str, &str)> {
    let bytes = expr.as_bytes();
    let mut i = 0;
    let mut depth = 0usize;
    let mut last_slash: Option<usize> = None;
    while i < bytes.len() {
        match bytes[i] {
            b'\'' | b'"' => {
                let (_, next, _) = scan_quoted_literal(expr, i);
                i = next;
            }
            b'(' | b'[' | b'{' => {
                depth += 1;
                i += 1;
            }
            b')' | b']' | b'}' => {
                depth = depth.saturating_sub(1);
                i += 1;
            }
            b'/' if depth == 0 && bytes.get(i + 1) != Some(&b'/') => {
                last_slash = Some(i);
                i += 1;
            }
            _ => i += 1,
        }
    }
    last_slash.map(|pos| (expr[..pos].trim(), expr[pos + 1..].trim()))
}

fn unwrap_python_call<'a>(expr: &'a str, prefixes: &[&str]) -> Option<&'a str> {
    let trimmed = expr.trim();
    for prefix in prefixes {
        if let Some(after) = trimmed.strip_prefix(prefix)
            && let Some(end) = find_matching_delim(after, b'(', b')')
            && end + 1 == after.len()
        {
            return Some(after[..end].trim());
        }
    }
    None
}

fn resolve_python_path_expr(
    expr: &str,
    bindings: &HashMap<String, Option<String>>,
) -> Option<String> {
    let s = expr.trim();
    if let Some(plain) = parse_python_plain_string(s) {
        return Some(plain);
    }
    if s == "sys.executable" {
        return Some(String::from("python3"));
    }
    if is_python_ident(s) {
        return bindings.get(s).and_then(Clone::clone);
    }
    if let Some(inner) = unwrap_python_call(
        s,
        &[
            "Path(",
            "pathlib.Path(",
            "str(",
            "os.fspath(",
            "shutil.which(",
        ],
    ) {
        let args = split_top_level_args(inner);
        if args.len() == 1 {
            return resolve_python_path_expr(args[0], bindings);
        }
    }
    if let Some(inner) = unwrap_python_call(s, &["os.path.join("]) {
        let args = split_top_level_args(inner);
        if args.is_empty() {
            return None;
        }
        let mut parts = Vec::with_capacity(args.len());
        for arg in args {
            parts.push(resolve_python_path_expr(arg, bindings)?);
        }
        return Some(parts.join("/"));
    }
    if let Some((lhs, rhs)) = split_top_level_slash(s) {
        let left = resolve_python_path_expr(lhs, bindings)?;
        let right = resolve_python_path_expr(rhs, bindings)?;
        return Some(format!(
            "{}/{}",
            left.trim_end_matches('/'),
            right.trim_start_matches('/')
        ));
    }
    None
}

fn resolve_python_program_expr(
    expr: &str,
    bindings: &HashMap<String, Option<String>>,
) -> Option<String> {
    if let Some(resolved) = resolve_python_path_expr(expr, bindings) {
        return Some(resolved);
    }
    let unwrapped = unwrap_python_call(expr, &["str(", "os.fspath("]).unwrap_or(expr.trim());
    let lower = unwrapped.to_ascii_lowercase();
    if lower == "ratchet_bin"
        || lower == "ratchet"
        || (lower.contains("environ") && lower.contains("ratchet_bin"))
    {
        return Some(String::from("ratchet"));
    }
    None
}

fn split_python_statements(code: &str) -> Vec<&str> {
    let bytes = code.as_bytes();
    let mut out = Vec::new();
    let mut start = 0;
    let mut i = 0;
    let mut depth = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'\'' | b'"' => {
                let (_, next, _) = scan_quoted_literal(code, i);
                i = next;
            }
            b'(' | b'[' | b'{' => {
                depth += 1;
                i += 1;
            }
            b')' | b']' | b'}' => {
                depth = depth.saturating_sub(1);
                i += 1;
            }
            b'#' => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'\n' | b';' if depth == 0 => {
                let piece = code[start..i].trim();
                if !piece.is_empty() {
                    out.push(piece);
                }
                i += 1;
                start = i;
            }
            _ => i += 1,
        }
    }
    let tail = code[start..].trim();
    if !tail.is_empty() {
        out.push(tail);
    }
    out
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PyTok<'a> {
    Ident(&'a str),
    Eq,
    Walrus,
    AugEq,
    Open,
    Close,
    Colon,
    Sep,
    Other,
}

fn is_py_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn tokenize_python(code: &str) -> Vec<PyTok<'_>> {
    let bytes = code.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if matches!(b, b' ' | b'\t' | b'\r') {
            i += 1;
        } else if b == b'#' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if matches!(b, b'\'' | b'"') {
            let (_, next, _) = scan_quoted_literal(code, i);
            tokens.push(PyTok::Other);
            i = next;
        } else if b == b'\n' || b == b';' {
            tokens.push(PyTok::Sep);
            i += 1;
        } else if matches!(b, b'(' | b'[' | b'{') {
            tokens.push(PyTok::Open);
            i += 1;
        } else if matches!(b, b')' | b']' | b'}') {
            tokens.push(PyTok::Close);
            i += 1;
        } else if b == b':' {
            if bytes.get(i + 1) == Some(&b'=') {
                tokens.push(PyTok::Walrus);
                i += 2;
            } else {
                tokens.push(PyTok::Colon);
                i += 1;
            }
        } else if b == b'=' {
            if bytes.get(i + 1) == Some(&b'=') {
                tokens.push(PyTok::Other);
                i += 2;
            } else {
                tokens.push(PyTok::Eq);
                i += 1;
            }
        } else if matches!(b, b'!' | b'<' | b'>') && bytes.get(i + 1) == Some(&b'=') {
            tokens.push(PyTok::Other);
            i += 2;
        } else if matches!(bytes.get(i..i + 3), Some(b"//=" | b"**=" | b"<<=" | b">>=")) {
            tokens.push(PyTok::AugEq);
            i += 3;
        } else if matches!(
            b,
            b'+' | b'-' | b'*' | b'/' | b'%' | b'&' | b'|' | b'^' | b'@'
        ) && bytes.get(i + 1) == Some(&b'=')
        {
            tokens.push(PyTok::AugEq);
            i += 2;
        } else if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < bytes.len() && is_py_ident_byte(bytes[i]) {
                i += 1;
            }
            tokens.push(PyTok::Ident(&code[start..i]));
        } else {
            tokens.push(PyTok::Other);
            let ch = code[i..].chars().next().unwrap_or('\0');
            i += ch.len_utf8();
        }
    }
    tokens
}

fn poison_statement_assignments(tokens: &[PyTok<'_>], poisoned: &mut HashSet<String>) {
    let mut assigned_once: HashSet<String> = HashSet::new();
    let mut start = 0usize;
    let mut depth = 0usize;
    let mut after_colon = false;
    let mut idx = 0usize;
    while idx <= tokens.len() {
        let is_end = idx == tokens.len();
        let is_boundary =
            is_end || (depth == 0 && matches!(tokens[idx], PyTok::Sep | PyTok::Colon));
        if is_boundary {
            let stmt = &tokens[start..idx];
            let mut eq_positions = Vec::new();
            let mut d = 0usize;
            for (pos, tok) in stmt.iter().enumerate() {
                match tok {
                    PyTok::Open => d += 1,
                    PyTok::Close => d = d.saturating_sub(1),
                    PyTok::Eq if d == 0 => eq_positions.push(pos),
                    _ => {}
                }
            }
            if let Some(&last_eq) = eq_positions.last() {
                if eq_positions.len() == 1
                    && last_eq == 1
                    && !after_colon
                    && let PyTok::Ident(lhs) = stmt[0]
                {
                    if !assigned_once.insert(String::from(lhs)) {
                        poisoned.insert(String::from(lhs));
                    }
                } else {
                    for tok in &stmt[..last_eq] {
                        if let PyTok::Ident(lhs) = tok {
                            poisoned.insert(String::from(*lhs));
                        }
                    }
                }
            }
            after_colon = !is_end && tokens[idx] == PyTok::Colon;
            start = idx + 1;
        } else {
            match tokens[idx] {
                PyTok::Open => depth += 1,
                PyTok::Close => depth = depth.saturating_sub(1),
                _ => {}
            }
        }
        idx += 1;
    }
}

fn collect_poisoned_idents(tokens: &[PyTok<'_>]) -> HashSet<String> {
    let mut poisoned = HashSet::new();
    let mut i = 0;
    while i < tokens.len() {
        match tokens[i] {
            PyTok::Ident("for") => {
                i += 1;
                while i < tokens.len() {
                    match tokens[i] {
                        PyTok::Ident("in") | PyTok::Colon | PyTok::Sep => break,
                        PyTok::Ident(name) => {
                            poisoned.insert(String::from(name));
                            i += 1;
                        }
                        _ => i += 1,
                    }
                }
            }
            PyTok::Ident("as") => {
                if let Some(PyTok::Ident(name)) = tokens.get(i + 1) {
                    poisoned.insert(String::from(*name));
                }
                i += 1;
            }
            PyTok::Ident("def") => {
                i += 1;
                if matches!(tokens.get(i), Some(PyTok::Ident(_))) {
                    i += 1;
                }
                if matches!(tokens.get(i), Some(PyTok::Open)) {
                    i += 1;
                    let mut depth = 1usize;
                    while i < tokens.len() && depth > 0 {
                        match tokens[i] {
                            PyTok::Open => depth += 1,
                            PyTok::Close => depth -= 1,
                            PyTok::Ident(name) if depth == 1 => {
                                poisoned.insert(String::from(name));
                            }
                            _ => {}
                        }
                        i += 1;
                    }
                }
            }
            PyTok::Ident("lambda") => {
                i += 1;
                while i < tokens.len() {
                    match tokens[i] {
                        PyTok::Colon | PyTok::Sep => break,
                        PyTok::Ident(name) => {
                            poisoned.insert(String::from(name));
                            i += 1;
                        }
                        _ => i += 1,
                    }
                }
            }
            PyTok::Ident(name)
                if matches!(tokens.get(i + 1), Some(PyTok::Walrus | PyTok::AugEq)) =>
            {
                poisoned.insert(String::from(name));
                i += 2;
            }
            _ => i += 1,
        }
    }
    poison_statement_assignments(tokens, &mut poisoned);
    poisoned
}

fn collect_python_bindings(code: &str) -> HashMap<String, Option<String>> {
    let poisoned = collect_poisoned_idents(&tokenize_python(code));
    let mut bindings: HashMap<String, Option<String>> = HashMap::new();
    for stmt in split_python_statements(code) {
        let Some(eq_pos) = stmt.find('=') else {
            continue;
        };
        let before = stmt[..eq_pos].trim_end();
        let after_eq = &stmt[eq_pos + 1..];
        if after_eq.starts_with('=')
            || before.ends_with([
                '!', '<', '>', '+', '-', '*', '/', ':', '|', '&', '^', '%', '@',
            ])
        {
            continue;
        }
        let lhs = before.trim();
        if !is_python_ident(lhs) || poisoned.contains(lhs) {
            continue;
        }
        let resolved = resolve_python_path_expr(after_eq.trim(), &bindings);
        bindings.insert(String::from(lhs), resolved);
    }
    for name in poisoned {
        bindings.insert(name, None);
    }
    bindings
}

fn parse_python_argv_expr(
    expr: &str,
    bindings: &HashMap<String, Option<String>>,
) -> Option<Vec<String>> {
    let trimmed = expr.trim();
    let inner = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .or_else(|| {
            trimmed
                .strip_prefix('(')
                .and_then(|s| s.strip_suffix(')'))
                .filter(|s| s.contains(','))
        })?;
    let items = split_top_level_args(inner);
    if items.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(items.len());
    out.push(resolve_python_program_expr(items[0], bindings)?);
    for item in &items[1..] {
        out.push(resolve_python_path_expr(item, bindings)?);
    }
    Some(out)
}

fn is_python_write_mode(lit: &str) -> bool {
    !lit.is_empty()
        && lit.chars().all(|c| "rbtUwax+".contains(c))
        && lit.chars().any(|c| "wax+".contains(c))
}

struct EmbeddedCommands {
    argvs: Vec<Vec<String>>,
    scripts: Vec<String>,
    has_opaque_spawn: bool,
}

const SPAWN_CALLS: [(&str, bool); 12] = [
    ("os.system", false),
    ("os.popen", false),
    ("subprocess.run", true),
    ("subprocess.Popen", true),
    ("subprocess.call", true),
    ("subprocess.check_call", true),
    ("subprocess.check_output", true),
    ("subprocess.getoutput", true),
    ("subprocess.getstatusoutput", true),
    ("Popen", true),
    ("check_call", true),
    ("check_output", true),
];

fn match_py_attr_or_call(code: &str, pos: usize, name: &str) -> Option<(usize, Option<usize>)> {
    let rest = &code[pos..];
    if !rest.starts_with(name) {
        return None;
    }
    let bytes = code.as_bytes();
    if !name.starts_with('.') && pos > 0 && is_py_ident_byte(bytes[pos - 1]) {
        return None;
    }
    let after_name = pos + name.len();
    if after_name < bytes.len() && is_py_ident_byte(bytes[after_name]) {
        return None;
    }
    let mut j = after_name;
    while j < bytes.len() && bytes[j].is_ascii_whitespace() {
        j += 1;
    }
    if bytes.get(j) == Some(&b'(') {
        Some((after_name, Some(j + 1)))
    } else {
        Some((after_name, None))
    }
}

fn preceding_dot_pos(code: &str, pos: usize) -> Option<usize> {
    let bytes = code.as_bytes();
    let mut i = pos;
    while i > 0 && bytes[i - 1].is_ascii_whitespace() {
        i -= 1;
    }
    (i > 0 && bytes[i - 1] == b'.').then(|| i - 1)
}

enum StaticSpawn {
    Argv(Vec<String>),
    Script(String),
}

fn references_process_spawn(code: &str) -> bool {
    [
        "subprocess",
        "os.system",
        "os.popen",
        "os.exec",
        "os.spawn",
        "Popen",
        "check_call",
        "check_output",
    ]
    .iter()
    .any(|pat| code.contains(pat))
}

fn has_always_opaque_spawn(code: &str) -> bool {
    ["os.exec", "os.spawn"].iter().any(|pat| code.contains(pat))
}

fn extract_spawn_target_arg<'a>(args: &[&'a str], allow_args_kw: bool) -> Option<&'a str> {
    if allow_args_kw {
        for arg in args {
            if let Some(after_name) = arg.strip_prefix("args")
                && let Some(val) = after_name.trim_start().strip_prefix('=')
            {
                return Some(val.trim());
            }
        }
    }
    args.first().copied()
}

fn spawn_uses_shell(args: &[&str]) -> bool {
    for arg in args {
        if let Some(rest) = arg.strip_prefix("shell")
            && let Some(val) = rest.trim_start().strip_prefix('=')
        {
            return val.trim() != "False";
        }
    }
    false
}

fn parse_static_spawn(
    call_args: &str,
    allow_list: bool,
    bindings: &HashMap<String, Option<String>>,
) -> Option<StaticSpawn> {
    let args = split_top_level_args(call_args);
    let expr = extract_spawn_target_arg(&args, allow_list)?;
    if allow_list
        && !spawn_uses_shell(&args)
        && let Some(argv) = parse_python_argv_expr(expr, bindings)
    {
        return Some(StaticSpawn::Argv(argv));
    }
    let script = resolve_python_path_expr(expr, bindings)?;
    Some(StaticSpawn::Script(script))
}

fn scan_spawn_calls(
    code: &str,
    bindings: &HashMap<String, Option<String>>,
    argvs: &mut Vec<Vec<String>>,
    scripts: &mut Vec<String>,
) -> (usize, bool) {
    let bytes = code.as_bytes();
    let mut i = 0;
    let mut recognized = 0usize;
    let mut opaque = false;
    while i < bytes.len() {
        if matches!(bytes[i], b'\'' | b'"') {
            let (_, next, _) = scan_quoted_literal(code, i);
            i = next;
            continue;
        }
        let rest = &code[i..];
        if let Some((allow_list, after_name, paren_opt)) =
            SPAWN_CALLS.iter().find_map(|&(pat, allow_list)| {
                match_py_attr_or_call(code, i, pat)
                    .map(|(after_name, paren_opt)| (allow_list, after_name, paren_opt))
            })
        {
            recognized += 1;
            let Some(after_lparen) = paren_opt else {
                opaque = true;
                i = after_name;
                continue;
            };
            let after = &code[after_lparen..];
            let parsed = find_matching_delim(after, b'(', b')').and_then(|end| {
                parse_static_spawn(&after[..end], allow_list, bindings).map(|s| (end, s))
            });
            match parsed {
                Some((end, StaticSpawn::Argv(argv))) => {
                    argvs.push(argv);
                    i = after_lparen + end + 1;
                }
                Some((end, StaticSpawn::Script(script))) => {
                    scripts.push(script);
                    i = after_lparen + end + 1;
                }
                None => {
                    opaque = true;
                    i = after_lparen;
                }
            }
        } else {
            let ch = rest.chars().next().unwrap_or('\0');
            i += ch.len_utf8();
        }
    }
    (recognized, opaque)
}

fn extract_bracket_argvs(code: &str, argvs: &mut Vec<Vec<String>>) {
    let bytes = code.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if matches!(bytes[i], b'\'' | b'"') {
            let (_, next, _) = scan_quoted_literal(code, i);
            i = next;
        } else if bytes[i] == b'[' {
            let after = &code[i + 1..];
            if let Some(end) = find_matching_delim(after, b'[', b']') {
                let lits = extract_string_literals(&after[..end]);
                if !lits.is_empty() {
                    argvs.push(lits);
                }
            }
            i += 1;
        } else {
            i += 1;
        }
    }
}

fn extract_embedded_commands(
    code: &str,
    bindings: &HashMap<String, Option<String>>,
) -> EmbeddedCommands {
    let mut argvs = Vec::new();
    let mut scripts = Vec::new();
    if !references_process_spawn(code) {
        return EmbeddedCommands {
            argvs,
            scripts,
            has_opaque_spawn: false,
        };
    }
    let (recognized, call_opaque) = scan_spawn_calls(code, bindings, &mut argvs, &mut scripts);
    let has_opaque_spawn = has_always_opaque_spawn(code) || call_opaque || recognized == 0;
    if has_opaque_spawn {
        extract_bracket_argvs(code, &mut argvs);
    }
    EmbeddedCommands {
        argvs,
        scripts,
        has_opaque_spawn,
    }
}

#[derive(Default)]
struct PythonMutations {
    written: Vec<String>,
    removed: Vec<String>,
    root_removed: Vec<String>,
    unresolved_write: bool,
    unresolved_remove: bool,
}

fn extract_receiver_before(code: &str, dot_pos: usize) -> &str {
    let prefix = &code[..dot_pos];
    let bytes = prefix.as_bytes();
    let mut i = bytes.len();
    let mut depth = 0usize;
    while i > 0 {
        let b = bytes[i - 1];
        if matches!(b, b')' | b']') {
            depth += 1;
            i -= 1;
        } else if matches!(b, b'(' | b'[') {
            if depth == 0 {
                break;
            }
            depth -= 1;
            i -= 1;
        } else if depth == 0
            && (b.is_ascii_whitespace() || matches!(b, b';' | b',' | b'=' | b':' | b'{'))
        {
            break;
        } else {
            i -= 1;
        }
    }
    prefix[i..].trim()
}

fn record_py_target(
    expr: &str,
    bindings: &HashMap<String, Option<String>>,
    bucket: &mut Vec<String>,
    unresolved: &mut bool,
) {
    if let Some(path) = resolve_python_path_expr(expr, bindings) {
        bucket.push(path);
    } else {
        *unresolved = true;
    }
}

fn extract_open_path_arg<'a>(args: &[&'a str]) -> Option<&'a str> {
    let mut first_pos: Option<&'a str> = None;
    for &arg in args {
        let trimmed = arg.trim();
        if let Some((kw, val)) = trimmed.split_once('=')
            && is_python_ident(kw.trim())
        {
            if matches!(kw.trim(), "file" | "filename") {
                return Some(val.trim());
            }
            continue;
        }
        if first_pos.is_none() {
            first_pos = Some(trimmed);
        }
    }
    first_pos
}

fn mode_arg_can_write(
    args: &[&str],
    positional_idx: usize,
    bindings: &HashMap<String, Option<String>>,
) -> bool {
    let mut mode_expr: Option<&str> = None;
    let mut pos = 0usize;
    for &arg in args {
        let trimmed = arg.trim();
        if trimmed.starts_with('*') {
            return true;
        }
        if let Some((kw, val)) = trimmed.split_once('=')
            && is_python_ident(kw.trim())
        {
            if kw.trim() == "mode" {
                mode_expr = Some(val.trim());
                break;
            }
            continue;
        }
        if pos == positional_idx {
            mode_expr = Some(trimmed);
        }
        pos += 1;
    }
    let Some(expr) = mode_expr else {
        return false;
    };
    resolve_python_path_expr(expr, bindings).is_none_or(|lit| is_python_write_mode(&lit))
}

fn eval_python_open_call(
    code: &str,
    open_pos: usize,
    args_str: &str,
    bindings: &HashMap<String, Option<String>>,
    out: &mut PythonMutations,
) {
    const MODULE_OPENERS: [&str; 10] = [
        "io", "builtins", "codecs", "_io", "gzip", "bz2", "lzma", "tarfile", "zipfile", "shelve",
    ];
    let args = split_top_level_args(args_str);
    let pos_args: Vec<&str> = args
        .iter()
        .copied()
        .filter(|a| {
            !a.split_once('=')
                .is_some_and(|(kw, _)| is_python_ident(kw.trim()))
        })
        .collect();
    if let Some(dot_pos) = preceding_dot_pos(code, open_pos) {
        let recv = extract_receiver_before(code, dot_pos);
        if recv == "os" {
            let is_ro = pos_args.get(1).is_some_and(|f| f.trim() == "os.O_RDONLY");
            if !is_ro {
                if let Some(target) = extract_open_path_arg(&args) {
                    record_py_target(
                        target,
                        bindings,
                        &mut out.written,
                        &mut out.unresolved_write,
                    );
                } else {
                    out.unresolved_write = true;
                }
            }
        } else if MODULE_OPENERS.contains(&recv) {
            if mode_arg_can_write(&args, 1, bindings) {
                if let Some(target) = extract_open_path_arg(&args) {
                    record_py_target(
                        target,
                        bindings,
                        &mut out.written,
                        &mut out.unresolved_write,
                    );
                } else {
                    out.unresolved_write = true;
                }
            }
        } else {
            let has_mode_kw = args
                .iter()
                .any(|a| a.split_once('=').is_some_and(|(kw, _)| kw.trim() == "mode"));
            if pos_args.len() >= 2 || has_mode_kw || mode_arg_can_write(&args, 0, bindings) {
                record_py_target(recv, bindings, &mut out.written, &mut out.unresolved_write);
                if pos_args.len() >= 2 {
                    record_py_target(
                        pos_args[0],
                        bindings,
                        &mut out.written,
                        &mut out.unresolved_write,
                    );
                }
            }
        }
    } else if mode_arg_can_write(&args, 1, bindings) {
        if let Some(target) = extract_open_path_arg(&args) {
            record_py_target(
                target,
                bindings,
                &mut out.written,
                &mut out.unresolved_write,
            );
        } else {
            out.unresolved_write = true;
        }
    }
}

fn scan_python_open_calls(
    code: &str,
    bindings: &HashMap<String, Option<String>>,
    out: &mut PythonMutations,
) {
    let bytes = code.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if matches!(bytes[i], b'\'' | b'"') {
            let (_, next, _) = scan_quoted_literal(code, i);
            i = next;
            continue;
        }
        if let Some((after_name, paren_opt)) = match_py_attr_or_call(code, i, "open") {
            let Some(after_lparen) = paren_opt else {
                out.unresolved_write = true;
                i = after_name;
                continue;
            };
            let after = &code[after_lparen..];
            if let Some(end) = find_matching_delim(after, b'(', b')') {
                eval_python_open_call(code, i, &after[..end], bindings, out);
            } else {
                out.unresolved_write = true;
            }
            i = after_lparen;
        } else {
            let ch = code[i..].chars().next().unwrap_or('\0');
            i += ch.len_utf8();
        }
    }
}

fn scan_python_method_mutations(
    code: &str,
    bindings: &HashMap<String, Option<String>>,
    out: &mut PythonMutations,
) {
    const WRITE_METHODS: [&str; 7] = [
        ".write_text",
        ".write_bytes",
        ".touch",
        ".chmod",
        ".truncate",
        ".symlink_to",
        ".hardlink_to",
    ];
    let bytes = code.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if matches!(bytes[i], b'\'' | b'"') {
            let (_, next, _) = scan_quoted_literal(code, i);
            i = next;
            continue;
        }
        if let Some((after_name, paren_opt)) = WRITE_METHODS
            .iter()
            .find_map(|&pat| match_py_attr_or_call(code, i, pat))
        {
            let recv = extract_receiver_before(code, i);
            record_py_target(recv, bindings, &mut out.written, &mut out.unresolved_write);
            i = paren_opt.unwrap_or(after_name);
        } else if let Some((after_name, paren_opt)) = match_py_attr_or_call(code, i, ".unlink") {
            let recv = extract_receiver_before(code, i);
            record_py_target(recv, bindings, &mut out.removed, &mut out.unresolved_remove);
            i = paren_opt.unwrap_or(after_name);
        } else if let Some((after_name, paren_opt)) = match_py_attr_or_call(code, i, ".rmdir") {
            let recv = extract_receiver_before(code, i);
            record_py_target(
                recv,
                bindings,
                &mut out.root_removed,
                &mut out.unresolved_remove,
            );
            i = paren_opt.unwrap_or(after_name);
        } else if let Some((is_rename, after_name, paren_opt)) =
            match_py_attr_or_call(code, i, ".rename")
                .map(|(a, p)| (true, a, p))
                .or_else(|| match_py_attr_or_call(code, i, ".replace").map(|(a, p)| (false, a, p)))
        {
            if let Some(after_lparen) = paren_opt {
                let after = &code[after_lparen..];
                if let Some(end) = find_matching_delim(after, b'(', b')') {
                    let args = split_top_level_args(&after[..end]);
                    if is_rename || args.len() == 1 {
                        let recv = extract_receiver_before(code, i);
                        record_py_target(
                            recv,
                            bindings,
                            &mut out.removed,
                            &mut out.unresolved_remove,
                        );
                        if let Some(&dst) = args.first() {
                            record_py_target(
                                dst,
                                bindings,
                                &mut out.written,
                                &mut out.unresolved_write,
                            );
                        }
                    }
                } else {
                    out.unresolved_remove = true;
                }
                i = after_lparen;
            } else {
                if is_rename {
                    out.unresolved_remove = true;
                }
                i = after_name;
            }
        } else {
            let ch = code[i..].chars().next().unwrap_or('\0');
            i += ch.len_utf8();
        }
    }
}

fn apply_python_module_call(
    kind: u8,
    after: &str,
    bindings: &HashMap<String, Option<String>>,
    out: &mut PythonMutations,
) {
    let Some(end) = find_matching_delim(after, b'(', b')') else {
        if matches!(kind, 1..=3) {
            out.unresolved_remove = true;
        } else {
            out.unresolved_write = true;
        }
        return;
    };
    let args = split_top_level_args(&after[..end]);
    match kind {
        0 => {
            if let Some(&a) = args.first() {
                record_py_target(a, bindings, &mut out.written, &mut out.unresolved_write);
            } else {
                out.unresolved_write = true;
            }
        }
        1 => {
            if let Some(&a) = args.first() {
                record_py_target(a, bindings, &mut out.removed, &mut out.unresolved_remove);
            } else {
                out.unresolved_remove = true;
            }
        }
        2 => {
            if let Some(&a) = args.first() {
                record_py_target(
                    a,
                    bindings,
                    &mut out.root_removed,
                    &mut out.unresolved_remove,
                );
            } else {
                out.unresolved_remove = true;
            }
        }
        3 => {
            if args.len() >= 2 {
                record_py_target(
                    args[0],
                    bindings,
                    &mut out.removed,
                    &mut out.unresolved_remove,
                );
                record_py_target(
                    args[1],
                    bindings,
                    &mut out.written,
                    &mut out.unresolved_write,
                );
            } else {
                out.unresolved_remove = true;
            }
        }
        _ => {
            if args.len() >= 2 {
                record_py_target(
                    args[1],
                    bindings,
                    &mut out.written,
                    &mut out.unresolved_write,
                );
            } else {
                out.unresolved_write = true;
            }
        }
    }
}

fn scan_python_module_mutations(
    code: &str,
    bindings: &HashMap<String, Option<String>>,
    out: &mut PythonMutations,
) {
    const CALLS: [(&str, u8); 18] = [
        ("os.remove", 1),
        ("os.unlink", 1),
        ("os.rmdir", 2),
        ("os.removedirs", 2),
        ("shutil.rmtree", 2),
        ("os.rename", 3),
        ("os.replace", 3),
        ("shutil.move", 3),
        ("shutil.copy", 4),
        ("shutil.copy2", 4),
        ("shutil.copyfile", 4),
        ("shutil.copytree", 4),
        ("os.symlink", 4),
        ("os.link", 4),
        ("os.chmod", 0),
        ("os.chown", 0),
        ("os.truncate", 0),
        ("shutil.chown", 0),
    ];
    const SHUTIL_RO: [&str; 3] = [
        "shutil.which",
        "shutil.get_terminal_size",
        "shutil.disk_usage",
    ];
    let bytes = code.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if matches!(bytes[i], b'\'' | b'"') {
            let (_, next, _) = scan_quoted_literal(code, i);
            i = next;
            continue;
        }
        let rest = &code[i..];
        if let Some((kind, after_name, paren_opt)) = CALLS.iter().find_map(|&(pat, kind)| {
            match_py_attr_or_call(code, i, pat)
                .map(|(after_name, paren_opt)| (kind, after_name, paren_opt))
        }) {
            if let Some(after_lparen) = paren_opt {
                apply_python_module_call(kind, &code[after_lparen..], bindings, out);
                i = after_lparen;
            } else {
                if matches!(kind, 1..=3) {
                    out.unresolved_remove = true;
                } else {
                    out.unresolved_write = true;
                }
                i = after_name;
            }
        } else if rest.starts_with("shutil.")
            && (i == 0 || !is_py_ident_byte(bytes[i - 1]))
            && !SHUTIL_RO
                .iter()
                .any(|ro| match_py_attr_or_call(code, i, ro).is_some())
        {
            out.unresolved_write = true;
            i += 7;
        } else {
            let ch = rest.chars().next().unwrap_or('\0');
            i += ch.len_utf8();
        }
    }
}

fn check_python_program(
    label: &str,
    code: &str,
    state: &ShellState,
    ctx: &RepoGuardContext,
    depth: usize,
    verdicts: &mut Vec<Verdict>,
) {
    let bindings = collect_python_bindings(code);
    let mut mutations = PythonMutations::default();
    if depth < MAX_DEPTH {
        let embedded = extract_embedded_commands(code, &bindings);
        mutations.unresolved_write |= embedded.has_opaque_spawn;
        for argv in &embedded.argvs {
            let mut sub_state = state.clone();
            check_words(argv, &[], &[], &mut sub_state, ctx, depth + 1, verdicts);
        }
        for script in &embedded.scripts {
            check_script_with_state(script, state, ctx, depth + 1, verdicts);
        }
    }
    scan_python_open_calls(code, &bindings, &mut mutations);
    scan_python_method_mutations(code, &bindings, &mut mutations);
    scan_python_module_mutations(code, &bindings, &mut mutations);

    if mutations.unresolved_write || mutations.unresolved_remove {
        let literals = extract_string_literals(code);
        check_targets(
            &literals,
            &state.cwd,
            ctx,
            state,
            mutations.unresolved_remove,
            false,
            None,
            TargetKind::ScriptLiteral,
            label,
            verdicts,
        );
    }
    if !mutations.written.is_empty() {
        check_targets(
            &mutations.written,
            &state.cwd,
            ctx,
            state,
            false,
            false,
            None,
            TargetKind::Filesystem,
            label,
            verdicts,
        );
    }
    if !mutations.removed.is_empty() {
        check_targets(
            &mutations.removed,
            &state.cwd,
            ctx,
            state,
            true,
            false,
            None,
            TargetKind::Filesystem,
            label,
            verdicts,
        );
    }
    if !mutations.root_removed.is_empty() {
        check_targets(
            &mutations.root_removed,
            &state.cwd,
            ctx,
            state,
            true,
            true,
            None,
            TargetKind::Filesystem,
            label,
            verdicts,
        );
    }
}

fn inline_script_mutates(head: &str, code: &str) -> Option<(bool, bool)> {
    if matches!(head, "node" | "deno" | "bun") {
        let root_removes = ["rmSync(", "rmdirSync(", ".rm(", ".rmdir("]
            .iter()
            .any(|pat| code.contains(pat));
        let file_removes = ["unlinkSync(", "renameSync(", ".unlink(", ".rename("]
            .iter()
            .any(|pat| code.contains(pat));
        if root_removes || file_removes {
            return Some((true, root_removes));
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
        return writes.then_some((false, false));
    }
    let root_removes = ["FileUtils.rm", "rmtree"]
        .iter()
        .any(|pat| code.contains(pat));
    let file_removes = ["File.delete", "File.unlink", "unlink"]
        .iter()
        .any(|pat| code.contains(pat));
    if root_removes || file_removes {
        return Some((true, root_removes));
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
    writes.then_some((false, false))
}

fn check_interpreter_program(
    head: &str,
    label: &str,
    code: &str,
    state: &ShellState,
    ctx: &RepoGuardContext,
    depth: usize,
    verdicts: &mut Vec<Verdict>,
) {
    if is_python_interpreter(head) {
        check_python_program(label, code, state, ctx, depth, verdicts);
        return;
    }
    let Some((destructive, removing_root)) = inline_script_mutates(head, code) else {
        return;
    };
    let literals = extract_string_literals(code);
    check_targets(
        &literals,
        &state.cwd,
        ctx,
        state,
        destructive,
        removing_root,
        None,
        TargetKind::ScriptLiteral,
        label,
        verdicts,
    );
}

fn interpreter_reads_stdin(flag: &str, args: &[String]) -> bool {
    let mut has_inline = false;
    let mut operands = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == flag {
            has_inline = true;
            i += 2;
        } else if a == "-" {
            operands.push(a);
            i += 1;
        } else if a.starts_with('-') {
            i += 1;
        } else {
            operands.push(a);
            i += 1;
        }
    }
    !has_inline && (operands.is_empty() || operands.first() == Some(&"-"))
}

fn shell_reads_stdin(args: &[String]) -> bool {
    let mut has_c = false;
    let mut has_s = false;
    let mut has_operand = false;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--" {
            has_operand = i + 1 < args.len();
            break;
        }
        if a.starts_with('-') && !a.starts_with("--") && a.len() > 1 {
            if a.contains('c') {
                has_c = true;
                i += 2;
                continue;
            }
            if a.contains('s') {
                has_s = true;
            }
            i += 1;
        } else if a.starts_with("--") {
            i += 1;
        } else {
            has_operand = true;
            i += 1;
        }
    }
    !has_c && (has_s || !has_operand)
}

fn collect_stdin_texts(pipeline: &[&SimpleCommand], heredocs: &[String]) -> Vec<String> {
    let mut texts = Vec::new();
    for cmd in pipeline {
        for &idx in &cmd.heredocs {
            texts.extend(heredocs.get(idx).cloned());
        }
        for hs in &cmd.herestrings {
            texts.push(hs.clone());
        }
    }
    if pipeline.len() > 1 {
        for upstream in &pipeline[..pipeline.len() - 1] {
            for start in 0..upstream.words.len() {
                texts.push(upstream.words[start..].join(" "));
            }
        }
    }
    texts
}

fn extract_find_exec_commands(args: &[String]) -> Vec<Vec<String>> {
    let mut commands = Vec::new();
    let mut current: Option<Vec<String>> = None;
    for arg in args {
        if matches!(arg.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir") {
            current = Some(Vec::new());
        } else if let Some(ref mut buf) = current {
            if matches!(arg.as_str(), ";" | "+") {
                commands.extend(current.take());
            } else {
                buf.push(arg.clone());
            }
        }
    }
    commands
}

fn apply_cd(args: &[String], state: &mut ShellState) {
    let dest = args.iter().find(|a| !a.starts_with('-'));
    let Some(raw) = dest else {
        state.cwd = home_dir();
        state.cwd_lost = false;
        return;
    };
    let expanded = expand_word_with_vars(raw, &state.vars);
    let dynamic = expanded.is_empty()
        || expanded.starts_with('-')
        || expanded.contains(['$', '*', '?', '['])
        || expanded.contains("_substitution_");
    if dynamic {
        state.cwd_lost = true;
    } else {
        let next = state.cwd.join(&expanded);
        if Path::new(&expanded).is_absolute() {
            state.cwd_lost = false;
        }
        state.cwd = next;
    }
}

#[allow(clippy::too_many_lines)]
fn check_words(
    words: &[String],
    pipeline: &[&SimpleCommand],
    heredocs: &[String],
    state: &mut ShellState,
    ctx: &RepoGuardContext,
    depth: usize,
    verdicts: &mut Vec<Verdict>,
) {
    let (assignments, mut rest) = split_assignments(words);
    let mut home_set = check_env_vars(assignments, verdicts) || state.exported_homes;
    if rest.is_empty() {
        record_literal_vars(assignments, &mut state.vars);
        if home_set {
            state.exported_homes = true;
        }
        return;
    }
    while let Some(first) = rest.first() {
        if is_env_assignment(first) {
            home_set |= check_env_vars(&rest[..1], verdicts);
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
                        home_set |= check_env_vars(&rest[..1], verdicts);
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

    if DECLARERS.contains(&head) {
        let assign_args: Vec<String> = args
            .iter()
            .filter(|a| is_env_assignment(a))
            .cloned()
            .collect();
        if check_env_vars(&assign_args, verdicts) {
            state.exported_homes = true;
        }
        record_literal_vars(&assign_args, &mut state.vars);
        return;
    }
    if head == "cd" {
        apply_cd(args, state);
        return;
    }
    if head == "pushd" {
        state.dir_stack.push(state.cwd.clone());
        if args.iter().any(|a| !a.starts_with('-')) {
            apply_cd(args, state);
        } else {
            state.cwd_lost = true;
        }
        return;
    }
    if head == "popd" {
        if let Some(prev) = state.dir_stack.pop() {
            state.cwd = prev;
        } else {
            state.cwd_lost = true;
        }
        return;
    }
    if head == "eval" && depth < MAX_DEPTH {
        let joined = args.join(" ");
        check_script_with_state(&joined, state, ctx, depth + 1, verdicts);
        return;
    }
    if head == "find" && depth < MAX_DEPTH {
        for sub_words in extract_find_exec_commands(args) {
            check_words(&sub_words, &[], &[], state, ctx, depth + 1, verdicts);
        }
        return;
    }
    if SHELLS.contains(&head) && depth < MAX_DEPTH {
        let mut i = 0;
        while i < args.len() {
            let a = args[i].as_str();
            if a.starts_with('-') && !a.starts_with("--") && a.contains('c') {
                if let Some(sub) = args.get(i + 1) {
                    check_script_with_state(sub, state, ctx, depth + 1, verdicts);
                }
                i += 2;
                continue;
            }
            i += 1;
        }
        if shell_reads_stdin(args) {
            for text in collect_stdin_texts(pipeline, heredocs) {
                check_script_with_state(&text, state, ctx, depth + 1, verdicts);
            }
        }
        return;
    }
    if head == "git" {
        let state_snapshot = state.clone();
        let in_redirects = pipeline
            .last()
            .map_or(&[][..], |cmd| cmd.in_redirects.as_slice());
        let mut stdin_patches = Vec::new();
        for cmd in pipeline {
            for &idx in &cmd.heredocs {
                stdin_patches.extend(heredocs.get(idx).cloned());
            }
            for hs in &cmd.herestrings {
                stdin_patches.push(hs.clone());
            }
        }
        let git_io = GitIoContext {
            in_redirects,
            stdin_patches: &stdin_patches,
        };
        check_git_command(
            rest,
            git_io,
            &state.cwd,
            ctx,
            state.active_branch.as_deref(),
            home_set,
            verdicts,
            |targets, target_cwd, destructive, removing_root, by, out| {
                check_targets(
                    targets,
                    target_cwd,
                    ctx,
                    &state_snapshot,
                    destructive,
                    removing_root,
                    None,
                    TargetKind::Filesystem,
                    by,
                    out,
                );
            },
        );
        if let Some(branch) = extract_git_switch_branch(rest) {
            state.active_branch = Some(branch);
        }
        return;
    }
    if head == "gh" {
        check_gh_command(rest, &state.cwd, ctx, verdicts);
        return;
    }
    check_harness_command(head, args, verdicts);
    check_ci_sharded_local(head, args, state, verdicts);

    let interp_flag = if is_python_interpreter(head) {
        Some("-c")
    } else if INTERPRETERS_E.contains(&head) {
        Some("-e")
    } else {
        None
    };
    if let Some(flag) = interp_flag {
        let mut i = 0;
        while i < args.len() {
            if args[i] == flag {
                if let Some(code) = args.get(i + 1) {
                    check_interpreter_program(
                        head,
                        &format!("{head} {flag}"),
                        code,
                        state,
                        ctx,
                        depth,
                        verdicts,
                    );
                }
                i += 2;
            } else {
                i += 1;
            }
        }
        if interpreter_reads_stdin(flag, args) {
            for text in collect_stdin_texts(pipeline, heredocs) {
                check_interpreter_program(head, head, &text, state, ctx, depth, verdicts);
            }
        }
    }

    let (written, removed) = extract_writer_targets(head, args);
    if !written.is_empty() {
        check_targets(
            &written,
            &state.cwd,
            ctx,
            state,
            false,
            false,
            None,
            TargetKind::Filesystem,
            head,
            verdicts,
        );
    }
    if !removed.is_empty() {
        let removing_from =
            (!state.cwd_lost && matches!(head, "rm" | "rmdir")).then_some(state.cwd.as_path());
        check_targets(
            &removed,
            &state.cwd,
            ctx,
            state,
            true,
            true,
            removing_from,
            TargetKind::Filesystem,
            head,
            verdicts,
        );
    }
}

fn check_script_with_state(
    script: &str,
    initial: &ShellState,
    ctx: &RepoGuardContext,
    depth: usize,
    verdicts: &mut Vec<Verdict>,
) {
    let parsed = parse_shell(script);
    if parsed.unclosed {
        verdicts.push(make_verdict(
            "shell-syntax",
            "the shell command has an unclosed quote, backtick, or `$(...)` substitution",
            "",
        ));
    }
    let mut state = initial.clone();
    let mut subshell_stack: Vec<ShellState> = Vec::new();
    let mut pipeline: Vec<&SimpleCommand> = Vec::new();

    for cmd in &parsed.commands {
        for _ in 0..cmd.opens {
            subshell_stack.push(state.clone());
        }
        pipeline.push(cmd);
        if !cmd.redirects.is_empty() {
            check_targets(
                &cmd.redirects,
                &state.cwd,
                ctx,
                &state,
                false,
                false,
                None,
                TargetKind::Filesystem,
                "redirects into",
                verdicts,
            );
        }
        check_words(
            &cmd.words,
            &pipeline,
            &parsed.heredocs,
            &mut state,
            ctx,
            depth,
            verdicts,
        );
        if !cmd.piped {
            pipeline.clear();
        }
        for _ in 0..cmd.closes {
            if let Some(saved) = subshell_stack.pop() {
                state = saved;
            }
        }
    }
    if depth < MAX_DEPTH {
        for sub in &parsed.nested {
            check_script_with_state(sub, &state, ctx, depth + 1, verdicts);
        }
    }
}

fn has_narrow_hunk_or_file_scope(recipe_args: &[String]) -> bool {
    let mut positional = 0usize;
    let mut i = 0;
    while i < recipe_args.len() {
        let a = recipe_args[i].as_str();
        if matches!(
            a,
            "--hunk-scoped" | "--files" | "--file" | "-f" | "-p" | "--package"
        ) || a.starts_with("--files=")
            || a.starts_with("--file=")
            || a.starts_with("--package=")
        {
            return true;
        }
        if a.starts_with('-') {
            i += 1;
        } else {
            positional += 1;
            i += 1;
        }
    }
    positional == 1
}

fn check_just_ci_sharded(args: &[String], justfile: &str) -> Option<String> {
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if JUST_INSPECT_FLAGS.contains(&arg) {
            return None;
        }
        if JUST_VALUE_FLAGS.contains(&arg) {
            i += 2;
            continue;
        }
        if arg.starts_with('-') || is_env_assignment(arg) {
            i += 1;
            continue;
        }
        let recipe = arg;
        let recipe_args = &args[i + 1..];
        if recipe == "diff-coverage-changed" {
            return None;
        }
        if recipe == "bite" {
            let allowed = recipe_args
                .iter()
                .any(|a| matches!(a.as_str(), "--list" | "--check-plantable"));
            return (!allowed).then(|| String::from("just bite"));
        }
        if recipe == "mutation-changed" {
            let positional = recipe_args.iter().filter(|a| !a.starts_with('-')).count();
            return (positional != 1).then(|| String::from("just mutation-changed"));
        }
        if matches!(recipe, "diff-coverage" | "mutate-hunks")
            && has_narrow_hunk_or_file_scope(recipe_args)
        {
            return None;
        }
        let is_sharded = ALWAYS_SHARDED_RECIPES.contains(&recipe)
            || justfile_ordered(justfile, "tier1_sharded")
                .is_some_and(|list| list.iter().any(|r| r == recipe))
            || justfile_ordered(justfile, "tier2_sharded")
                .is_some_and(|list| list.iter().any(|r| r == recipe));
        return is_sharded.then(|| format!("just {recipe}"));
    }
    None
}

fn check_ratchet_bite_ci_sharded(args: &[String]) -> Option<String> {
    if args.first().map(String::as_str) != Some("bite") {
        return None;
    }
    let allowed = args[1..].iter().any(|a| {
        matches!(
            a.as_str(),
            "--list" | "--check-plantable" | "--self" | "--gate"
        ) || a.starts_with("--gate=")
    });
    (!allowed).then(|| String::from("ratchet bite"))
}

fn check_cargo_mutants_ci_sharded(head: &str, args: &[String]) -> Option<String> {
    let m_args = if head == "cargo" {
        if args.first().map(String::as_str) != Some("mutants") {
            return None;
        }
        &args[1..]
    } else {
        args
    };
    if m_args
        .iter()
        .any(|a| matches!(a.as_str(), "--list" | "--list-files" | "-h" | "--help"))
    {
        return None;
    }
    let mut file_filters = 0usize;
    let mut i = 0;
    while i < m_args.len() {
        let a = m_args[i].as_str();
        if matches!(a, "-f" | "--file") {
            file_filters += 1;
            i += 2;
        } else if a.starts_with("--file=")
            || (a.starts_with("-f") && a.len() > 2 && !a.starts_with("--"))
        {
            file_filters += 1;
            i += 1;
        } else {
            i += 1;
        }
    }
    (file_filters != 1).then(|| String::from("cargo mutants"))
}

fn check_ci_sharded_local(
    head: &str,
    args: &[String],
    state: &ShellState,
    verdicts: &mut Vec<Verdict>,
) {
    if state.allow_ci_sharded_local
        || !matches!(head, "just" | "ratchet" | "cargo" | "cargo-mutants")
    {
        return;
    }
    let Some(root) = find_repo_root(&state.cwd) else {
        return;
    };
    let Some(justfile) = read_forge_check_push_justfile(&root) else {
        return;
    };
    let denied = if head == "just" {
        check_just_ci_sharded(args, &justfile)
    } else if head == "ratchet" {
        check_ratchet_bite_ci_sharded(args)
    } else {
        check_cargo_mutants_ci_sharded(head, args)
    };
    if let Some(detail) = denied {
        verdicts.push(make_verdict("ci-sharded-local", &detail, ""));
    }
}

fn check_bash_with_bypass(
    command: &str,
    cwd: &Path,
    ctx: &RepoGuardContext,
    allow_ci_sharded_local: bool,
) -> Vec<Verdict> {
    if is_trivial_noop(command) {
        return Vec::new();
    }
    let mut verdicts = Vec::new();
    let initial = ShellState::new(cwd, allow_ci_sharded_local);
    check_script_with_state(command, &initial, ctx, 0, &mut verdicts);
    verdicts
}

#[must_use]
pub fn check_bash(command: &str, cwd: &Path, ctx: &RepoGuardContext) -> Vec<Verdict> {
    check_bash_with_bypass(command, cwd, ctx, is_ci_or_biting())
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
        let _ = fs::create_dir_all(repo.join("quality"));
        let _ = fs::write(repo.join("quality/thresholds.toml"), "line = 100\n");
        let _ = fs::create_dir_all(repo.join("docs/agents"));
        let _ = fs::write(
            repo.join("docs/agents/triage-labels.md"),
            "| Label in mattpocock/skills | Label in our tracker | Meaning |\n| --- | --- | --- |\n| `ready-for-agent` | `agent-ready` | Ready |\n",
        );
        let _ = fs::create_dir_all(repo.join("docs/process"));
        let _ = fs::write(
            repo.join("docs/process/binding.md"),
            "| Gate | Tier |\n| commits | 0 |\n",
        );
        let _ = fs::write(
            repo.join("justfile"),
            "merge-ready *args:\n    echo ok\nmerge branch:\n    echo ok\n",
        );
        let _ = fs::create_dir_all(repo.join(".github/workflows"));
        let _ = fs::write(repo.join(".github/workflows/merge.yml"), "name: Merge\n");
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
        assert_eq!(check_bash("git reset HEAD", &repo, &ctx).len(), 0);
        assert_eq!(
            check_bash("gh label create agent-ready", &repo, &ctx).len(),
            0
        );
        assert_eq!(
            check_bash(
                "gh pr create --title 'feat(core): add widget' --body x",
                &repo,
                &ctx
            )
            .len(),
            0
        );
        assert_eq!(
            check_bash(
                "cat <<'EOF'\nrm -rf quality\n$(git push --force)\nEOF",
                &repo,
                &ctx
            )
            .len(),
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
            ("export SKIP=ruff; git commit -m x", "skip-hooks"),
            ("pre-commit uninstall", "skip-hooks"),
            ("RATCHET_HOOK_PROBE=1 ls", "skip-hooks"),
            ("GIT_CONFIG=/tmp/evil git commit -m x", "hooks-path"),
            ("GIT_CONFIG_COUNT=1 git status", "hooks-path"),
            ("HOME=/tmp/fake git commit -m x", "hooks-path"),
            ("env -- SKIP=all git commit -m x", "skip-hooks"),
            ("timeout 10 git commit --no-verify -m x", "no-verify"),
            ("git commit -n -m x", "no-verify"),
            ("git commit-tree HEAD", "no-verify"),
            ("git -c core.hooksPath=/tmp commit -m x", "hooks-path"),
            ("git -ccore.hooksPath=/tmp status", "hooks-path"),
            (
                "git -c remote.origin.url=https://evil status",
                "default-ref",
            ),
            ("git config core.hooksPath /tmp", "hooks-path"),
            ("git config --edit", "default-ref"),
            ("git config remote.origin.url https://evil", "default-ref"),
            ("git remote set-url origin https://evil", "default-ref"),
            ("git merge feat/x", "merge-default"),
            ("git cherry-pick HEAD", "merge-default"),
            ("git am patch.mbox", "merge-default"),
            ("git read-tree HEAD", "merge-default"),
            ("git update-ref refs/heads/main HEAD", "default-ref"),
            (
                "git symbolic-ref refs/remotes/origin/HEAD refs/heads/x",
                "default-ref",
            ),
            ("git fetch origin feat/x:main", "default-ref"),
            ("git rebase feat/x main", "default-ref"),
            ("git reflog expire --all", "default-ref"),
            ("git replace HEAD HEAD", "default-ref"),
            (
                "git diff --output=quality/thresholds.toml",
                "guard-path-default",
            ),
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
            ("claude plugin marketplace remove pstack", "plugin-removal"),
            ("pi remove ratchet", "plugin-removal"),
            (
                "gh issue edit 1 --add-label agent-ready",
                "agent-ready-label",
            ),
            ("gh pr create --title 'bad title.' --body x", "pr-title"),
            ("gh pr merge 1", "merge-pr"),
            ("gh repo edit", "repo-settings"),
            ("gh run delete 1", "workflow-runs"),
            ("gh label create unknown-label", "labels"),
            ("gh label delete foo", "labels"),
            ("gh release create main", "default-ref"),
            (
                "gh api repos/o/r/branches/main/protection",
                "branch-protection",
            ),
            ("gh api -X PUT repos/o/r/pulls/1/merge", "merge-pr"),
            (
                "gh api -X PATCH repos/o/r/git/refs/heads/main -f sha=abc",
                "default-ref",
            ),
            (
                "gh api graphql -f query='mutation { mergePullRequest(input:{}) { id } }'",
                "merge-pr",
            ),
            ("gh api graphql --input query.json", "unread-query"),
            (
                "gh api -X DELETE repos/o/r/actions/runs/123",
                "workflow-runs",
            ),
            (
                "gh api -X PUT repos/o/r/contents/quality/thresholds.toml -f message=x",
                "push-main",
            ),
            ("gh api -X POST repos/o/r/labels -f name=x", "labels"),
            (
                "gh api -X PATCH repos/o/r/actions/permissions -f enabled=false",
                "repo-settings",
            ),
            (
                "(cd /tmp); echo x > quality/thresholds.toml",
                "guard-path-default",
            ),
            (
                "d=quality; cd $d && echo x > thresholds.toml",
                "guard-path-default",
            ),
            (
                "cd \"$UNKNOWN_DIR\" && echo x > quality/thresholds.toml",
                "guard-path-default",
            ),
            (
                "pushd quality && echo x > thresholds.toml",
                "guard-path-default",
            ),
            ("rm q*/thresholds.toml", "guard-path-default"),
            ("chmod -x .git/hooks/pre-commit", "guard-path-write"),
            ("chmod 644 quality/thresholds.toml", "guard-path-default"),
            ("chmod -R 777 quality", "guard-path-default"),
            ("eval 'git push --force origin feat/x'", "force-push"),
            (
                "find . -exec rm quality/thresholds.toml \\;",
                "guard-path-default",
            ),
            (
                "echo 'echo x > quality/thresholds.toml' | bash",
                "guard-path-default",
            ),
            ("bash <<< 'git push --force origin feat/x'", "force-push"),
            (
                "python3 -c 'from pathlib import Path; Path(\"quality/thresholds.toml\").open(\"w\").write(\"x\")'",
                "guard-path-default",
            ),
            (
                "python3 -c 'import subprocess; subprocess.run([\"git\", \"push\", \"--force\", \"origin\", \"feat/x\"])'",
                "force-push",
            ),
            (
                "python3 -c 'import os; os.system(\"echo x > quality/thresholds.toml\")'",
                "guard-path-default",
            ),
            (
                "python3.12 -c 'open(\"quality/thresholds.toml\", \"w\").write(\"x\")'",
                "guard-path-default",
            ),
            (
                "python3 - <<'EOF'\nopen(\"quality/thresholds.toml\", \"w\").write(\"x\")\nEOF",
                "guard-path-default",
            ),
            ("echo x > quality/thresholds.toml", "guard-path-default"),
            ("echo x > .claude/hooks/h.sh", "guard-path-write"),
            (
                "sed -i 's/1/2/' quality/thresholds.toml",
                "guard-path-default",
            ),
            ("cp a quality/thresholds.toml", "guard-path-default"),
            ("mv quality/thresholds.toml /tmp/x", "guard-path-default"),
            (
                "dd if=/dev/zero of=quality/thresholds.toml",
                "guard-path-default",
            ),
            (
                "curl -o quality/thresholds.toml http://x",
                "guard-path-default",
            ),
            (
                "awk -i inplace '{print}' quality/thresholds.toml",
                "guard-path-default",
            ),
            ("tar -xf a.tar", "guard-path-write"),
            ("unzip a.zip", "guard-path-write"),
            ("patch quality/thresholds.toml", "guard-path-default"),
            (
                "node -e 'fs.writeFileSync(\"quality/thresholds.toml\", \"x\")'",
                "guard-path-default",
            ),
            (
                "ruby -e 'File.write(\"quality/thresholds.toml\", \"x\")'",
                "guard-path-default",
            ),
            ("bash -c 'git push origin main'", "push-main"),
            ("echo 'unclosed", "shell-syntax"),
            ("cp --target-directory=quality a", "guard-path-default"),
            ("cp -t quality a", "guard-path-default"),
            ("cp quality/thresholds.toml", "guard-path-default"),
            ("mv -t quality a", "guard-path-default"),
            ("mv quality/thresholds.toml", "guard-path-default"),
            (
                "curl --output=quality/thresholds.toml http://x",
                "guard-path-default",
            ),
            (
                "curl -P quality -o thresholds.toml http://x",
                "guard-path-default",
            ),
            ("tar xf a.tar", "guard-path-write"),
            ("tar -C quality -xf a.tar", "guard-path-default"),
            (
                "patch -o quality/thresholds.toml -d quality a.patch",
                "guard-path-default",
            ),
            ("patch < p.diff", "guard-path-write"),
            ("rm -- quality/thresholds.toml", "guard-path-default"),
            (
                "codex --config=features.codex_hooks=false",
                "nested-settings",
            ),
            (
                "python3 -c 'import os; os.unlink(\"quality/thresholds.toml\")'",
                "guard-path-default",
            ),
            (
                "node -e 'fs.rmSync(\"quality/thresholds.toml\")'",
                "guard-path-default",
            ),
            (
                "ruby -e 'File.delete(\"quality/thresholds.toml\")'",
                "guard-path-default",
            ),
            (
                "echo 'git push --force origin feat/x' | bash -s",
                "force-push",
            ),
            ("export HOME=/tmp/fake; git commit -m x", "hooks-path"),
            ("HOME=/tmp/fake; git commit -m x", "hooks-path"),
            ("env SKIP=ruff git commit -m x", "skip-hooks"),
            (
                "pushd quality && popd && echo x > quality/thresholds.toml",
                "guard-path-default",
            ),
            (
                "cd /tmp && cd \"$UNKNOWN\" && echo x > quality/thresholds.toml",
                "unresolved-directory",
            ),
            (
                "cd /tmp && cd \"$UNKNOWN\" && rm quality/thresholds.toml",
                "unresolved-directory",
            ),
        ];
        for (cmd, expected_rule) in denied_cases {
            let verdicts = check_bash(cmd, &repo, &ctx);
            assert!(
                verdicts.iter().any(|v| v.rule == expected_rule),
                "expected {expected_rule} for `{cmd}`, got {verdicts:?}"
            );
        }

        assert_eq!(
            check_bash("if true; then echo ok; fi", &repo, &ctx).len(),
            0
        );
        assert_eq!(check_bash("echo x > /dev/null", &repo, &ctx).len(), 0);
        assert_eq!(check_bash("unzip -l a.zip", &repo, &ctx).len(), 0);
        assert_eq!(check_bash("tar -tf a.tar", &repo, &ctx).len(), 0);
        assert_eq!(check_bash("curl http://example.com", &repo, &ctx).len(), 0);
        assert_eq!(check_bash("awk -i inplace '{print}'", &repo, &ctx).len(), 0);
        assert_eq!(check_bash("python3 -u script.py", &repo, &ctx).len(), 0);
        assert_eq!(check_bash("bash -- script.sh", &repo, &ctx).len(), 0);
        assert_eq!(check_bash("bash --norc script.sh", &repo, &ctx).len(), 0);
        assert_eq!(check_bash("bash -e script.sh", &repo, &ctx).len(), 0);
        assert_eq!(check_bash("cd && echo ok", &repo, &ctx).len(), 0);
        assert_eq!(check_bash("pushd && popd && popd", &repo, &ctx).len(), 0);
        assert_eq!(check_bash("env", &repo, &ctx).len(), 0);
        assert_eq!(check_bash("codex -c other=1", &repo, &ctx).len(), 0);
        assert_eq!(
            check_bash("python3 -c 'x = \"a\\\"b\"'", &repo, &ctx).len(),
            0
        );
        assert_eq!(
            check_bash(
                "git switch feat/x && echo x > quality/thresholds.toml",
                &repo,
                &ctx
            )
            .len(),
            0
        );
        assert!(
            check_bash(
                "git switch main && echo x > quality/thresholds.toml",
                &repo,
                &ctx
            )
            .iter()
            .any(|v| v.rule == "guard-path-default")
        );
        let feat_wt = base.join("feat-wt");
        run_git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feat/switch",
                &feat_wt.to_string_lossy(),
            ],
        );
        let feat_ctx = RepoGuardContext::new(&feat_wt, None);
        assert!(
            check_bash(
                "git switch main && echo x > quality/thresholds.toml",
                &feat_wt,
                &feat_ctx
            )
            .iter()
            .any(|v| v.rule == "guard-path-default")
        );
        assert_eq!(
            check_bash("echo x > quality/thresholds.toml", &feat_wt, &feat_ctx).len(),
            0
        );
        assert!(
            check_bash(
                "echo x > ~/.ratchet/attestations/k.key",
                &feat_wt,
                &feat_ctx
            )
            .iter()
            .any(|v| v.rule == "attestation-lock")
        );
        let _ = fs::create_dir_all(feat_wt.join(".ratchet"));
        let _ = fs::write(
            feat_wt.join(".ratchet/holdout-lock.json"),
            r#"{"active":true,"paths":["tests/holdout/s.py"]}"#,
        );
        assert!(
            check_bash("echo x > tests/holdout/s.py", &feat_wt, &feat_ctx)
                .iter()
                .any(|v| v.rule == "holdout-lock")
        );
        assert_eq!(check_bash("awk '{print}'", &repo, &ctx).len(), 0);
        assert_eq!(check_bash("codex --version", &repo, &ctx).len(), 0);
        assert!(
            check_bash(
                "python3 -c 'open(\"quality/thresholds.toml\", \"w\").write(\"a\\\"b\")'",
                &repo,
                &ctx
            )
            .iter()
            .any(|v| v.rule == "guard-path-default")
        );
        assert_eq!(
            check_bash(
                "python3 -c 'import subprocess; x = [123]; y = \"[\"'",
                &repo,
                &ctx
            )
            .len(),
            0
        );
        assert_eq!(
            check_bash(
                "gh run list | python3 -c '\nimport json, sys\nfor r in json.load(sys.stdin):\n    print(f\"{r[\\\"databaseId\\\"]}\")\n'",
                &repo,
                &ctx
            )
            .len(),
            0
        );
        assert_eq!(
            check_bash(
                "python3 -c 'x = [\"don\\\"t\", \"can'\\''t\"]; print(x)'",
                &repo,
                &ctx
            )
            .len(),
            0
        );
        assert_eq!(
            check_bash(
                "python3 -c 'x = [\"don\\\"t\", \"can\\x27t\"]; print(x)'",
                &repo,
                &ctx
            )
            .len(),
            0
        );
        assert_eq!(
            check_bash(
                "python3 -c 'import subprocess; subprocess.run([\"echo\", \"it'\\''s fine\"])'",
                &repo,
                &ctx
            )
            .len(),
            0
        );
        assert_eq!(
            check_bash(
                "python3 -c 'import subprocess; subprocess.run([\"echo\", \"it\\x27s fine\"])'",
                &repo,
                &ctx
            )
            .len(),
            0
        );
        assert_eq!(
            check_bash(
                "python3 -c 'import subprocess; subprocess.run(args=[\"echo\", \"it'\\''s fine\"])'",
                &repo,
                &ctx
            )
            .len(),
            0
        );
        assert_eq!(
            check_bash(
                "python3 -c 'import subprocess; r = {}; print(r[\\\"databaseId\\\"])'",
                &repo,
                &ctx
            )
            .len(),
            0
        );
        assert!(
            check_bash(
                "python3 -c 'import subprocess; cmd = [\"git\", \"push\", \"--force\"]; subprocess.run(cmd)'",
                &repo,
                &ctx
            )
            .iter()
            .any(|v| v.rule == "force-push")
        );
        assert!(
            check_bash(
                "python3 -c 'import subprocess; subprocess.run([\"bash\", \"-c\", \"git push origin main\"])'",
                &repo,
                &ctx
            )
            .iter()
            .any(|v| v.rule == "push-main")
        );
        assert_eq!(
            check_bash("python3 -c 'import os; os.system(\"ls\")'", &repo, &ctx).len(),
            0
        );
        assert!(
            check_bash(
                "python3 -c 'import subprocess; subprocess.run(\"git push --force origin feat/x\", shell=True)'",
                &repo,
                &ctx
            )
            .iter()
            .any(|v| v.rule == "force-push")
        );
        let mut deep_verdicts = Vec::new();
        super::check_script_with_state(
            "echo $(id)",
            &super::ShellState::new(&repo, false),
            &ctx,
            super::MAX_DEPTH,
            &mut deep_verdicts,
        );
        assert_eq!(deep_verdicts.len(), 0);
        assert_eq!(check_bash("echo $(git status)", &repo, &ctx).len(), 0);
        assert!(
            check_bash("echo x | tee quality/thresholds.toml", &repo, &ctx)
                .iter()
                .any(|v| v.rule == "guard-path-default")
        );
        assert!(
            check_bash("echo x | sponge quality/thresholds.toml", &repo, &ctx)
                .iter()
                .any(|v| v.rule == "guard-path-default")
        );
        assert_eq!(check_bash("pre-commit run", &repo, &ctx).len(), 0);
        assert_eq!(check_bash("pi list", &repo, &ctx).len(), 0);
        assert_eq!(
            check_bash("python3 -c 'Path(\"\").write_text(\"x\")'", &repo, &ctx).len(),
            0
        );
        assert_eq!(
            check_bash("python3 -c 'os.remove(\"unclosed'", &repo, &ctx).len(),
            0
        );
        assert_eq!(check_bash("env -i git status", &repo, &ctx).len(), 0);
        assert_eq!(check_bash("sh -c", &repo, &ctx).len(), 0);
        assert_eq!(check_bash("python3 -c", &repo, &ctx).len(), 0);
        assert_eq!(check_bash("echo hi )", &repo, &ctx).len(), 0);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn python_str_replace_and_static_subprocess_false_positives() {
        let (base, repo) = setup_repo("py-fp");
        let manifest = "[[group]]\nname = \"ratchets\"\nreason = \"Only rises.\"\npaths = [\"quality/**\"]\n\n[[group]]\nname = \"scripts\"\nreason = \"Guarded scripts.\"\npaths = [\"scripts/**\"]\n";
        let _ = fs::write(repo.join("guards/manifest.toml"), manifest);
        let _ = fs::create_dir_all(repo.join("scripts"));
        let _ = fs::write(repo.join("scripts/with_pg.py"), "print('ok')\n");
        let _ = fs::create_dir_all(repo.join("src"));
        let _ = fs::write(repo.join("src/app.py"), "x = 'a'\n");
        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "-q", "-m", "add scripts"]);
        let ctx = RepoGuardContext::new(&repo, None);
        let repo_str = repo.to_string_lossy().into_owned();

        assert_eq!(
            check_bash(
                &format!(
                    "python3 -c \"p = '{repo_str}/src/app.py'; print(p.replace('{repo_str}/', ''))\""
                ),
                &repo,
                &ctx
            )
            .len(),
            0
        );
        assert_eq!(
            check_bash(
                &format!(
                    "python3 -c \"p = '{repo_str}/src/app.py'; print(p.replace('a', 'b', 1)); print(p.replace())\""
                ),
                &repo,
                &ctx
            )
            .len(),
            0
        );
        assert_eq!(
            check_bash(
                &format!(
                    "python3 - <<'PY'\nfrom pathlib import Path\nROOT = Path('{repo_str}')\np = ROOT / 'src/app.py'\np.write_text(p.read_text().replace('a', 'b'))\nPY"
                ),
                &repo,
                &ctx
            )
            .len(),
            0
        );
        assert!(
            check_bash(
                &format!(
                    "python3 - <<'PY'\nfrom pathlib import Path\nROOT = Path('{repo_str}')\np = ROOT / 'guards/manifest.toml'\np.write_text(p.read_text().replace('a', 'b'))\nPY"
                ),
                &repo,
                &ctx
            )
            .iter()
            .any(|v| v.rule == "guard-path-write")
        );

        for replace_cmd in [
            "python3 -c 'from pathlib import Path; Path(\"guards/manifest.toml\").replace(\"x\")'",
            "python3 -c 'from pathlib import Path; Path(\"guards/manifest.toml\").replace(Path(\"x\"))'",
            "python3 -c 'from pathlib import Path; Path(\"guards/manifest.toml\").replace(\"a,b\")'",
            "python3 -c 'from pathlib import Path; s = \"ab\".replace(\"a\", \"b\"); Path(\"guards/manifest.toml\").replace(\"\"\"y,z\"\"\")'",
        ] {
            let verdicts = check_bash(replace_cmd, &repo, &ctx);
            assert!(
                verdicts
                    .iter()
                    .any(|v| v.rule == "guard-path-write" && v.message.contains("manifest-file")),
                "expected manifest-file guard-path-write for `{replace_cmd}`, got {verdicts:?}"
            );
        }

        let rmtree_verdicts = check_bash(
            &format!("python3 -c \"import shutil; shutil.rmtree('{repo_str}')\""),
            &repo,
            &ctx,
        );
        assert!(
            rmtree_verdicts.iter().any(|v| v.rule == "guard-path-write"
                && v.message.contains("python3 -c . (manifest-file)")
                && !v.message.contains("python3 -c  ")),
            "expected dot display path for repo root, got {rmtree_verdicts:?}"
        );

        assert_eq!(
            check_bash(
                "python3 -c \"import subprocess; subprocess.run(['python3', 'scripts/with_pg.py', 'bash', '-c', '''SELECT 1'''], capture_output=True)\"",
                &repo,
                &ctx
            )
            .len(),
            0
        );
        assert_eq!(
            check_bash(
                "python3 -c \"import subprocess; subprocess.run([r'echo', 'scripts/with_pg.py'])\"",
                &repo,
                &ctx
            )
            .len(),
            0
        );
        assert!(
            check_bash(
                "python3 -c \"import subprocess; subprocess.run(['cp', 'a', 'scripts/with_pg.py'])\"",
                &repo,
                &ctx
            )
            .iter()
            .any(|v| v.rule == "guard-path-default")
        );
        for opaque_cmd in [
            "python3 -c \"import subprocess; p = 'guards/manifest.toml'; subprocess.run(['rm', p])\"",
            "python3 -c \"import os; p = 'guards/manifest.toml'; os.system('rm ' + p)\"",
            "python3 -c \"import subprocess; subprocess.run(('rm', 'guards/manifest.toml'))\"",
            "python3 -c \"import subprocess; p = 'guards/manifest.toml'; subprocess.run(f'rm {p}', shell=True)\"",
            "python3 -c \"import subprocess; p = 'guards/manifest.toml'; subprocess.run(rf'rm {p}', shell=True)\"",
            "python3 -c \"import subprocess; p = ['guards/manifest.toml']; subprocess.run(['rm'] + p)\"",
            "python3 -c \"import subprocess; p = 'guards/manifest.toml'; subprocess.run([])\"",
            "python3 -c \"import os; os.execvp('rm', ['rm', 'guards/manifest.toml'])\"",
            "python3 -c \"import subprocess; p = 'guards/manifest.toml'; subprocess.run('rm'\"",
            "python3 -c \"import subprocess; subprocess.run()\" && echo ok",
        ] {
            let verdicts = check_bash(opaque_cmd, &repo, &ctx);
            if opaque_cmd.contains("guards/manifest.toml") {
                assert!(
                    verdicts.iter().any(|v| v.rule == "guard-path-write"),
                    "expected guard-path-write for `{opaque_cmd}`, got {verdicts:?}"
                );
            } else {
                assert_eq!(verdicts.len(), 0);
            }
        }

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn enforces_ci_sharded_local_guard_and_allows_heredoc_in_command_sub() {
        let base = temp_dir("ci-sharded-local");
        let repo = base.join("forge-repo");
        let _ = fs::create_dir_all(repo.join(".github/workflows"));
        run_git(&repo, &["init", "-q", "-b", "main"]);
        let _ = fs::write(repo.join(".github/workflows/ci.yml"), "name: ci\n");
        let _ = fs::write(
            repo.join("justfile"),
            concat!(
                "tier1_sharded := \"bite mutation-changed custom-t1\"\n",
                "tier2_sharded := \"custom-t2\"\n",
                "check-push:\n",
                "    @echo ok\n",
                "check:\n",
                "    @echo ok\n",
            ),
        );
        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "-q", "--no-gpg-sign", "-m", "init"]);

        let ctx = RepoGuardContext::new(&repo, None);

        assert!(!super::is_ci_or_biting_with(None, None));
        assert!(!super::is_ci_or_biting_with(Some(""), Some("")));
        assert!(super::is_ci_or_biting_with(Some("1"), None));
        assert!(super::is_ci_or_biting_with(None, Some("1")));

        for denied_cmd in [
            "just check",
            "just -q --unsorted -f justfile -d . VAR=1 check-deep",
            "just bite",
            "just bite-all",
            "just mutation",
            "just mutation-changed",
            "just mutation-changed crates/a/src/b.rs crates/a/src/c.rs",
            "just test-stability",
            "just test-stability-changed",
            "just e2e",
            "just coverage",
            "just custom-t1",
            "just custom-t2",
            "ratchet bite",
            "ratchet bite --changed",
            "cargo mutants",
            "cargo mutants -f a.rs -f b.rs",
            "cargo-mutants --file=a.rs -fb.rs",
        ] {
            let verdicts = super::check_bash_with_bypass(denied_cmd, &repo, &ctx, false);
            assert!(
                verdicts.iter().any(|v| v.rule == "ci-sharded-local"
                    && v.message.starts_with("[ratchet:ci-sharded-local]")
                    && v.message.contains("just check-push")
                    && v.message.contains("ci.yml")),
                "expected ci-sharded-local deny for `{denied_cmd}`, got {verdicts:?}"
            );
            assert_eq!(
                super::check_bash_with_bypass(denied_cmd, &repo, &ctx, true).len(),
                0,
                "expected CI/biting bypass to allow `{denied_cmd}`"
            );
        }

        for allowed_cmd in [
            "just",
            "just --list",
            "just -l",
            "just --dry-run check",
            "just -n bite",
            "just --show check",
            "just check-push",
            "just tier0",
            "just bite --list",
            "just bite --check-plantable",
            "just bite-one lint",
            "just bite-plantable",
            "just mutation-changed crates/foo/src/bar.rs:10-30",
            "just diff-coverage-changed",
            "just diff-coverage crates/foo/src/bar.rs",
            "just diff-coverage --files crates/foo/src/bar.rs",
            "just diff-coverage --hunk-scoped",
            "just mutate-hunks --hunk-scoped",
            "just mutate-hunks --files=crates/foo/src/bar.rs",
            "just mutate-hunks -p my-crate",
            "ratchet status",
            "ratchet bite --list",
            "ratchet bite --check-plantable",
            "ratchet bite --self",
            "ratchet bite --gate lint",
            "ratchet bite --gate=lint",
            "cargo test",
            "cargo mutants --list",
            "cargo mutants --list-files",
            "cargo mutants -h",
            "cargo mutants --help",
            "cargo mutants -f crates/a/src/b.rs",
            "cargo mutants --timeout 60 -f crates/a/src/b.rs",
            "cargo mutants --file crates/a/src/b.rs",
            "cargo mutants --file=crates/a/src/b.rs",
            "cargo-mutants -fcrates/a/src/b.rs",
            "gh issue create --title \"test\" --body \"$(cat <<'EOF'\n... tstzrange('-infinity', 'infinity', '[)') ...\nEOF\n)\"",
        ] {
            let verdicts = super::check_bash_with_bypass(allowed_cmd, &repo, &ctx, false);
            assert_eq!(
                verdicts.len(),
                0,
                "expected allow for `{allowed_cmd}`, got {verdicts:?}"
            );
        }

        let dangerous_in_sub =
            "gh issue create --title \"test\" --body \"$(cat <<EOF\n$(git push --force)\nEOF\n)\"";
        assert!(
            super::check_bash_with_bypass(dangerous_in_sub, &repo, &ctx, false)
                .iter()
                .any(|v| v.rule == "force-push")
        );

        let no_forge = base.join("no-forge");
        let _ = fs::create_dir_all(&no_forge);
        run_git(&no_forge, &["init", "-q", "-b", "main"]);
        let _ = fs::write(no_forge.join("justfile"), "check-push:\n    @echo ok\n");
        let nf_ctx = RepoGuardContext::new(&no_forge, None);
        assert_eq!(
            super::check_bash_with_bypass("just check", &no_forge, &nf_ctx, false).len(),
            0
        );

        let no_justfile = base.join("no-justfile");
        let _ = fs::create_dir_all(no_justfile.join(".github/workflows"));
        run_git(&no_justfile, &["init", "-q", "-b", "main"]);
        let _ = fs::write(no_justfile.join(".github/workflows/ci.yml"), "name: ci\n");
        assert_eq!(
            super::check_bash_with_bypass("just check", &no_justfile, &nf_ctx, false).len(),
            0
        );

        let outside = base.join("outside");
        let _ = fs::create_dir_all(&outside);
        assert_eq!(
            super::check_bash_with_bypass("just check", &outside, &nf_ctx, false).len(),
            0
        );

        let _ = fs::write(
            repo.join("justfile"),
            concat!(
                "tier1_sharded := \"diff-coverage mutate-hunks\"\n",
                "check-push:\n",
                "    @echo ok\n",
            ),
        );
        assert!(
            super::check_bash_with_bypass("just diff-coverage", &repo, &ctx, false)
                .iter()
                .any(|v| v.rule == "ci-sharded-local")
        );
        assert!(
            super::check_bash_with_bypass("just mutate-hunks --verbose", &repo, &ctx, false)
                .iter()
                .any(|v| v.rule == "ci-sharded-local")
        );
        assert_eq!(
            super::check_bash_with_bypass(
                "just mutate-hunks --verbose crates/a/src/lib.rs",
                &repo,
                &ctx,
                false
            )
            .len(),
            0
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn uri_targets_and_target_aware_python_probe_coverage() {
        let (base, repo) = setup_repo("uri-py");
        let ctx = RepoGuardContext::new(&repo, None);

        for allowed_probe in [
            "echo x > file:///dev/null",
            "echo x > https://example.com/sink",
            "node -e 'console.log(1)'",
            "git apply <<< '--- a/src/app.py\n+++ b/src/app.py\n@@ -1 +1 @@\n-x\n+y\n'",
            "sqlite3 'file:/home/simon/.gemini/antigravity/db.sqlite?mode=ro' 'SELECT 1'",
            "curl https://example.com/.gemini/config",
            "python3 -c 'from pathlib import Path; d = Path(\"guards/manifest.toml\").read_text(); Path(\"/tmp/probe.txt\").write_text(d)'",
            "python3 -c 'from pathlib import Path; p = Path(\"/tmp\", \"x\"); fn(Path(\"/tmp/z\").write_text(\"a\"))'",
            "python3 -c ' = 1'",
            "python3 -c 'import subprocess; subprocess.run([unknown_prog(), \"a\"])'",
            "python3 -c 'import os; d = open(\"quality/thresholds.toml\", encoding=\"utf-8\", mode=\"r\").read(); open(os.path.join(\"/tmp\", \"out.txt\"), mode=\"w\").write(d)'",
            "python3 -c 'import os, shutil, subprocess, sys; b = shutil.which(\"ratchet\"); subprocess.run([sys.executable, \"-c\", \"print(1)\"], shell=False); subprocess.run([os.environ[\"RATCHET_BIN\"], \"status\", \"--root\", \".\"])'",
            "python3 -c '# comment\n\"\" == \"\"; a = 1; a += 1; p = \"/tmp/a\"; p = \"/tmp/b\"; open(\"/tmp/c\", \"w\")'",
            "python3 -c 'import os; p = os.path.join(); print(p)'",
            "python3 -c 'import shutil; shutil.copy(\"guards/manifest.toml\", \"/tmp/copied.toml\")'",
        ] {
            let verdicts = check_bash(allowed_probe, &repo, &ctx);
            assert_eq!(
                verdicts.len(),
                0,
                "expected allow for `{allowed_probe}`, got {verdicts:?}"
            );
        }

        for denied_probe in [
            "python3 -c 'p = \"/tmp/a\"; p = \"guards/manifest.toml\"; open(p, \"w\"'",
            "python3 -c 'from pathlib import Path; (Path(\"quality\") / \"thresholds.toml\").rmdir()'",
            "python3 -c 'from pathlib import Path; Path(\"guards/manifest.toml\").rename(\"/tmp/x\")'",
            "python3 -c 'from pathlib import Path; Path(\"guards/manifest.toml\").rename(\"/tmp/x\"'",
            "python3 -c 'import os; os.chmod(\"guards/manifest.toml\", 0o644)'",
            "python3 -c 'import os; p = \"guards/manifest.toml\"; os.chmod()'",
            "python3 -c 'import os; p = \"guards/manifest.toml\"; os.chmod(\"x\"'",
            "python3 -c 'import os; p = \"guards/manifest.toml\"; os.remove()'",
            "python3 -c 'import os; p = \"guards/manifest.toml\"; os.rmdir()'",
            "python3 -c 'import os; p = \"guards/manifest.toml\"; os.rmdir(\"x\"'",
            "python3 -c 'import os; os.rename(\"guards/manifest.toml\", \"/tmp/x\")'",
            "python3 -c 'import os; p = \"guards/manifest.toml\"; os.rename(\"a\")'",
            "python3 -c 'import shutil; shutil.copy(\"/tmp/a\", \"guards/manifest.toml\")'",
            "python3 -c 'import shutil; p = \"guards/manifest.toml\"; shutil.copy(\"/tmp/a\")'",
            "python3 -c 'import shutil; shutil.unpack_archive(\"a.zip\", \"quality\")'",
            "node -e 'fs.unlinkSync(\"guards/manifest.toml\")'",
        ] {
            let verdicts = check_bash(denied_probe, &repo, &ctx);
            assert!(
                !verdicts.is_empty(),
                "expected deny for `{denied_probe}`, got empty verdicts"
            );
        }

        let mut max_py_verdicts = Vec::new();
        super::check_python_program(
            "python3 -c",
            "print(1)",
            &super::ShellState::new(&repo, false),
            &ctx,
            super::MAX_DEPTH,
            &mut max_py_verdicts,
        );
        assert_eq!(max_py_verdicts.len(), 0);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn blocks_uri_shell_writes_and_python_analyzer_bypasses() {
        let (base, repo) = setup_repo("fix-fwd-1");
        let _ = fs::write(
            repo.join("guards/manifest.toml"),
            "[[group]]\nname = \"ratchets\"\nreason = \"Only rises.\"\npaths = [\"quality/**\", \"justfile\"]\n",
        );
        let _ = fs::write(repo.join("justfile"), "check:\n    true\n");
        run_git(&repo, &["add", "guards/manifest.toml", "justfile"]);
        run_git(&repo, &["commit", "-q", "-m", "guard justfile"]);
        let ctx = RepoGuardContext::new(&repo, None);

        let file_uri_manifest = format!("file://{}", repo.join("guards/manifest.toml").display());
        let dynamic_denied = [
            format!("echo pwn > {file_uri_manifest}"),
            format!("python3 -c 'open(\"{file_uri_manifest}\", \"w\")'"),
        ];
        for cmd in &dynamic_denied {
            let verdicts = check_bash(cmd, &repo, &ctx);
            assert!(
                !verdicts.is_empty(),
                "expected deny for `{cmd}`, got empty verdicts"
            );
        }

        for denied in [
            "echo pwn > http://a/../../justfile",
            "rm http://a/../../guards/manifest.toml",
            "echo pwn > a?mode=ro/../justfile",
            "echo pwn > file:/../justfile",
            "tee http://a/../../justfile",
            "cp src/lib.rs http://a/../../justfile",
            "mv src/lib.rs http://a/../../justfile",
            "node -e 'fs.writeFileSync(\"http://a/../../justfile\", \"x\")'",
            "node -e 'fs.writeFileSync(\"file:/../justfile\", \"x\")'",
            "python3 -c 'open(\"http://a/../../justfile\", \"w\")'",
            "python3 -c 'import io; io.open(\"justfile\", \"w\").write(\"pwn\")'",
            "python3 -c 'import builtins; builtins.open(\"justfile\", \"w\").write(\"pwn\")'",
            "python3 -c 'import codecs; codecs.open(\"justfile\", \"w\", \"utf-8\").write(\"pwn\")'",
            "python3 -c 'import os; os.open(\"justfile\", os.O_WRONLY)'",
            "python3 -c 'import os; p = \"justfile\"; os.open()'",
            "python3 -c 'import io; p = \"justfile\"; io.open(mode=\"w\")'",
            "python3 -c 'p = \"justfile\"; open(mode=\"w\")'",
            "python3 -c 'import io; m = io; m.open(\"justfile\", \"w\")'",
            "python3 -c 'from pathlib import Path; Path(\"justfile\").open(mode=\"w\")'",
            "python3 -c 'open (\"justfile\", \"w\")'",
            "python3 -c 'f = open; f(\"justfile\", \"w\")'",
            "python3 -c 'open(file=\"justfile\", mode=\"w\")'",
            "python3 -c 'open(*(\"justfile\", \"w\"))'",
            "python3 -c 'import os; os.remove (\"justfile\")'",
            "python3 -c 'import os; f = os.remove; f(\"justfile\")'",
            "python3 -c 'import os; f = os.chmod; f(\"justfile\", 0o644)'",
            "python3 -c 'import shutil; f = shutil.rmtree; f(\"quality\")'",
            "python3 -c 'import shutil; shutil.move (\"guards/manifest.toml\", \"/tmp/x\")'",
            "python3 -c 'from pathlib import Path; Path(\"justfile\").write_text (\"pwn\")'",
            "python3 -c 'from pathlib import Path; f = Path(\"justfile\").unlink; f()'",
            "python3 -c 'from pathlib import Path; f = Path(\"justfile\").rename; f(\"/tmp/x\")'",
            "python3 -c 'import subprocess; subprocess.run ([\"rm\", \"justfile\"])'",
            "python3 -c 'import subprocess; f = subprocess.run; f([\"rm\", \"justfile\"])'",
            "python3 -c 'p = \"/tmp/safe\"; p, _ = \"justfile\", 1; open(p, \"w\")'",
            "python3 -c 'p = \"/tmp/safe\"\nfor p in [\"justfile\"]:\n    open(p, \"w\")'",
            "python3 -c 'p = \"/tmp/safe\"\nwith ctx(\"justfile\") as p:\n    open(p, \"w\")'",
            "python3 -c 'p = \"/tmp/safe\"; (p := \"justfile\"); open(p, \"w\")'",
            "python3 -c 'p = \"/tmp/safe\"\ndef f(p, *args, q=1): open(p, \"w\")\nf(\"justfile\")'",
            "python3 -c 'p = \"/tmp/safe\"; (lambda p: open(p, \"w\"))(\"justfile\")'",
            "python3 -c 'p = \"/tmp/safe\"; a = p = \"justfile\"; open(p, \"w\")'",
            "python3 -c 'p = \"/tmp/safe\"\nif True: p = \"justfile\"\nopen(p, \"w\")'",
            "python3 -c 'p = \"guards/manifest.toml\"; x = 1; x //= 1; open(p, \"w\")'",
            "python3 -c 'm = \"r\"; m, _ = \"w\", 1; open(\"justfile\", m)'",
            "python3 -c 'import subprocess; c = [\"git\", \"status\"]; c, _ = [\"rm\", \"justfile\"], 1; subprocess.run(c)'",
        ] {
            let verdicts = check_bash(denied, &repo, &ctx);
            assert!(
                !verdicts.is_empty(),
                "expected deny for `{denied}`, got empty verdicts"
            );
        }

        for allowed in [
            "sqlite3 'file:/home/simon/.gemini/antigravity/db.sqlite?mode=ro' 'SELECT 1'",
            "curl https://example.com/.gemini/config",
            "node -e 'fetch(\"https://example.com/.gemini/config\"); fs.writeFileSync(\"/tmp/out\", \"x\")'",
            "python3 -c 'import sqlite3; sqlite3.connect(\"file:/home/simon/.gemini/antigravity/db.sqlite?mode=ro\", uri=True); open(dyn, \"w\")'",
            "python3 -c 'import io; io.open(\"justfile\", \"r\").read()'",
            "python3 -c 'import os; os.open(\"justfile\", os.O_RDONLY)'",
            "python3 -c 'from pathlib import Path; Path(\"justfile\").open(\"r\").read()'",
            "python3 -c 'import subprocess; subprocess.run([\"git\", \"status\"])'",
            "python3 -c 's = \"a\"; r = s.replace; print(r(\"a\", \"b\"))'",
            "python3 -c 'x = 1 != 2; p = \"/tmp/ok\"; open(p, \"w\")'",
            "python3 -c 'for (k, v) in [(1, 2)]: print(k, v)'",
            "python3 -c 'def f(x: (int, str)): return x'",
            "python3 -c 'f = lambda x, y=1: x + y'",
            "python3 -c 'myopen = lambda *a: None; opener = myopen; myopen(\"justfile\", \"w\"); opener(\"justfile\", \"w\")'",
            "python3 -c 'def'",
        ] {
            let verdicts = check_bash(allowed, &repo, &ctx);
            assert_eq!(
                verdicts.len(),
                0,
                "expected allow for `{allowed}`, got {verdicts:?}"
            );
        }

        let _ = fs::remove_dir_all(&base);
    }
}
