use std::collections::HashMap;
use std::path::Path;

use ratchet_core::ci_ops::justfile_ordered;
use ratchet_core::git::find_repo_root;

use crate::Verdict;
use crate::git_gh::{GitIoContext, check_gh_command, check_git_command, extract_git_switch_branch};
use crate::locator::{
    RepoGuardContext, expand_word_with_vars, home_dir, read_forge_check_push_justfile,
};
use crate::rules::make_verdict;
use crate::shell::{SimpleCommand, is_env_assignment, parse_shell};

use super::writers::{TargetKind, check_targets, extract_writer_targets};
use super::{
    MAX_DEPTH, ShellState, base_name, check_interpreter_program, is_ci_or_biting,
    is_python_interpreter, is_trivial_noop,
};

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

fn unwrap_command_prefix<'a>(
    mut rest: &'a [String],
    mut home_set: bool,
    verdicts: &mut Vec<Verdict>,
) -> (&'a [String], bool) {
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
    (rest, home_set)
}

fn handle_declarer_or_dir(
    head: &str,
    args: &[String],
    state: &mut ShellState,
    verdicts: &mut Vec<Verdict>,
) -> bool {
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
        return true;
    }
    match head {
        "cd" => apply_cd(args, state),
        "pushd" => {
            state.dir_stack.push(state.cwd.clone());
            if args.iter().any(|a| !a.starts_with('-')) {
                apply_cd(args, state);
            } else {
                state.cwd_lost = true;
            }
        }
        "popd" => {
            if let Some(prev) = state.dir_stack.pop() {
                state.cwd = prev;
            } else {
                state.cwd_lost = true;
            }
        }
        _ => return false,
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn handle_nested_exec(
    head: &str,
    args: &[String],
    pipeline: &[&SimpleCommand],
    heredocs: &[String],
    state: &mut ShellState,
    ctx: &RepoGuardContext,
    depth: usize,
    verdicts: &mut Vec<Verdict>,
) -> bool {
    if depth >= MAX_DEPTH {
        return false;
    }
    if head == "eval" {
        let joined = args.join(" ");
        check_script_with_state(&joined, state, ctx, depth + 1, verdicts);
        return true;
    }
    if head == "find" {
        for sub_words in extract_find_exec_commands(args) {
            check_words(&sub_words, &[], &[], state, ctx, depth + 1, verdicts);
        }
        return true;
    }
    if SHELLS.contains(&head) {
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
        return true;
    }
    false
}

fn check_git_invocation(
    rest: &[String],
    pipeline: &[&SimpleCommand],
    heredocs: &[String],
    state: &mut ShellState,
    ctx: &RepoGuardContext,
    home_set: bool,
    verdicts: &mut Vec<Verdict>,
) {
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
}

#[allow(clippy::too_many_arguments)]
fn check_interpreter_invocations(
    head: &str,
    args: &[String],
    pipeline: &[&SimpleCommand],
    heredocs: &[String],
    state: &ShellState,
    ctx: &RepoGuardContext,
    depth: usize,
    verdicts: &mut Vec<Verdict>,
) {
    let interp_flag = if is_python_interpreter(head) {
        Some("-c")
    } else if INTERPRETERS_E.contains(&head) {
        Some("-e")
    } else {
        None
    };
    let Some(flag) = interp_flag else {
        return;
    };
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

pub(super) fn check_words(
    words: &[String],
    pipeline: &[&SimpleCommand],
    heredocs: &[String],
    state: &mut ShellState,
    ctx: &RepoGuardContext,
    depth: usize,
    verdicts: &mut Vec<Verdict>,
) {
    let (assignments, raw_rest) = split_assignments(words);
    let home_set = check_env_vars(assignments, verdicts) || state.exported_homes;
    if raw_rest.is_empty() {
        record_literal_vars(assignments, &mut state.vars);
        if home_set {
            state.exported_homes = true;
        }
        return;
    }
    let (rest, home_set) = unwrap_command_prefix(raw_rest, home_set, verdicts);
    let Some(first) = rest.first() else {
        return;
    };
    let head = base_name(first);
    let args = &rest[1..];

    if handle_declarer_or_dir(head, args, state, verdicts)
        || handle_nested_exec(head, args, pipeline, heredocs, state, ctx, depth, verdicts)
    {
        return;
    }
    if head == "git" {
        check_git_invocation(rest, pipeline, heredocs, state, ctx, home_set, verdicts);
        return;
    }
    if head == "gh" {
        check_gh_command(rest, &state.cwd, ctx, verdicts);
        return;
    }
    check_harness_command(head, args, verdicts);
    check_ci_sharded_local(head, args, state, verdicts);
    check_interpreter_invocations(head, args, pipeline, heredocs, state, ctx, depth, verdicts);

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

pub(super) fn check_script_with_state(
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
            let allowed = recipe_args.iter().any(|a| {
                matches!(
                    a.as_str(),
                    "--list" | "--check-plantable" | "--gate" | "--only"
                ) || a.starts_with("--gate=")
                    || a.starts_with("--only=")
            });
            return (!allowed).then(|| String::from("just bite"));
        }
        if matches!(recipe, "mutation" | "mutation-changed") {
            let has_single_file = has_single_mutation_target(recipe_args);
            return (!has_single_file).then(|| format!("just {recipe}"));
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

fn has_single_mutation_target(args: &[String]) -> bool {
    let mut file_filters = 0usize;
    let mut positional = 0usize;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if matches!(a, "-f" | "--file" | "--in-file") {
            file_filters += 1;
            i += 2;
        } else if a.starts_with("--file=")
            || a.starts_with("--in-file=")
            || (a.starts_with("-f") && a.len() > 2 && !a.starts_with("--"))
        {
            file_filters += 1;
            i += 1;
        } else if a.starts_with('-') {
            i += 1;
        } else {
            positional += 1;
            i += 1;
        }
    }
    file_filters == 1 || (file_filters == 0 && positional == 1)
}

fn check_ratchet_bite_ci_sharded(args: &[String]) -> Option<String> {
    if args.first().map(String::as_str) != Some("bite") {
        return None;
    }
    let allowed = args[1..].iter().any(|a| {
        matches!(
            a.as_str(),
            "--list" | "--check-plantable" | "--self" | "--gate" | "--only"
        ) || a.starts_with("--gate=")
            || a.starts_with("--only=")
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
        if matches!(a, "-f" | "--file" | "--in-file") {
            file_filters += 1;
            i += 2;
        } else if a.starts_with("--file=")
            || a.starts_with("--in-file=")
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

pub(super) fn check_bash_with_bypass(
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
