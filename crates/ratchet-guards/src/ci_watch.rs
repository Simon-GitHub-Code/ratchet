use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use ratchet_core::git::{
    MAIN_BRANCHES, atomic_write, find_repo_root, git_dirs, git_output, read_head,
};
use ratchet_core::{JsonValue, parse_json};

use crate::shell::{is_env_assignment, parse_shell};

const STATE_NAME: &str = "ratchet-ci-watch.json";
const IGNORE_FILE: &str = ".ratchet-ignore";
const TTL_SECONDS: f64 = 7200.0;
const REGISTER_GRACE_SECONDS: f64 = 30.0;
const MAX_IN_PROGRESS_PROMPTS: u64 = 3;
const RUN_FIELDS: &str = "databaseId,workflowName,status,conclusion";
const SHELL_TOOLS: [&str; 6] = [
    "Bash",
    "bash",
    "run_command",
    "run_terminal_command",
    "Shell",
    "shell",
];
const WRAPPERS: [&str; 7] = [
    "command", "env", "nohup", "nice", "time", "timeout", "stdbuf",
];
const PASSING: [&str; 3] = ["success", "skipped", "neutral"];

#[derive(Debug, Clone, PartialEq, Eq)]
struct WatchEntry {
    branch: String,
    sha: String,
    repo: String,
    root: String,
    created_at_secs: u64,
    in_progress_prompts: u64,
    failed_prompted_sha: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CiRun {
    run_id: u64,
    workflow: String,
    status: String,
    conclusion: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PostAction {
    Push {
        target: PathBuf,
        branch: String,
        source_ref: String,
    },
    PrCreate {
        target: PathBuf,
        repo: String,
        branch: String,
    },
    PrReady {
        target: PathBuf,
        repo: String,
        branch: String,
        pr_ref: String,
    },
    ClearWatch {
        target: PathBuf,
    },
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

type CmdRunner = dyn Fn(&str, &[&str], &Path) -> Option<String>;

fn run_cmd(program: &str, args: &[&str], cwd: &Path) -> Option<String> {
    let output = Command::new(program)
        .args(args)
        .current_dir(cwd)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

fn base_name(word: &str) -> &str {
    Path::new(word)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(word)
}

fn strip_prefixes(words: &[String]) -> &[String] {
    let mut i = 0;
    while i < words.len() {
        let word = &words[i];
        if is_env_assignment(word) {
            i += 1;
            continue;
        }
        let name = base_name(word);
        if WRAPPERS.contains(&name) {
            i += 1;
            while i < words.len() && (words[i].starts_with('-') || is_env_assignment(&words[i])) {
                let flag = words[i].as_str();
                i += 1;
                if flag == "--" {
                    break;
                }
                if matches!(
                    flag,
                    "-u" | "-C" | "--chdir" | "-n" | "-k" | "-s" | "-i" | "-o" | "-e"
                ) && i < words.len()
                {
                    i += 1;
                }
            }
            if name == "timeout" && i < words.len() {
                i += 1;
            }
            continue;
        }
        break;
    }
    &words[i..]
}

fn parse_push_refspec(spec: &str) -> Option<(String, String)> {
    let cleaned = spec.trim_start_matches('+');
    if cleaned.is_empty() || cleaned.starts_with(':') || cleaned.starts_with("refs/tags/") {
        return None;
    }
    if let Some((src, dst)) = cleaned.split_once(':') {
        if dst.is_empty() || src.starts_with("refs/tags/") || dst.starts_with("refs/tags/") {
            return None;
        }
        let branch = dst.strip_prefix("refs/heads/").unwrap_or(dst);
        return Some((String::from(branch), String::from(src)));
    }
    if cleaned == "HEAD" {
        return Some((String::new(), String::from("HEAD")));
    }
    let branch = cleaned.strip_prefix("refs/heads/").unwrap_or(cleaned);
    Some((String::from(branch), String::from(cleaned)))
}

fn detect_git_push(words: &[String], current: &Path) -> Option<PostAction> {
    let mut target = current.to_path_buf();
    let mut i = 1;
    while i < words.len() {
        let w = words[i].as_str();
        i += 1;
        if matches!(
            w,
            "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace" | "--config-env"
        ) {
            let val = words.get(i).map_or("", String::as_str);
            i += 1;
            if w == "-C" && !val.is_empty() && !val.contains('$') {
                let candidate = current.join(val);
                if candidate.is_dir() {
                    target = candidate;
                }
            }
            continue;
        }
        if w.starts_with('-') {
            continue;
        }
        if w != "push" {
            return None;
        }
        let mut positionals: Vec<&str> = Vec::new();
        let mut has_tags = false;
        let mut after_dd = false;
        while i < words.len() {
            let arg = words[i].as_str();
            i += 1;
            if !after_dd && arg == "--" {
                after_dd = true;
                continue;
            }
            if !after_dd && arg.starts_with('-') {
                if matches!(arg, "--delete" | "-d" | "--dry-run" | "-n") {
                    return None;
                }
                if arg == "--tags" {
                    has_tags = true;
                } else if matches!(
                    arg,
                    "-o" | "--push-option" | "--repo" | "--receive-pack" | "--exec"
                ) {
                    i += 1;
                }
                continue;
            }
            positionals.push(arg);
        }
        let refspecs = if positionals.len() > 1 {
            &positionals[1..]
        } else {
            &[]
        };
        if refspecs.is_empty() {
            return (!has_tags).then_some(PostAction::Push {
                target,
                branch: String::new(),
                source_ref: String::new(),
            });
        }
        let last = refspecs
            .iter()
            .filter_map(|spec| parse_push_refspec(spec))
            .next_back()?;
        return Some(PostAction::Push {
            target,
            branch: last.0,
            source_ref: last.1,
        });
    }
    None
}

fn detect_gh_action(words: &[String], current: &Path) -> Option<PostAction> {
    let mut operands: Vec<&str> = Vec::new();
    let mut draft = false;
    let mut undo = false;
    let mut repo = String::new();
    let mut branch = String::new();
    let mut i = 1;
    while i < words.len() {
        let w = words[i].as_str();
        i += 1;
        if matches!(
            w,
            "-R" | "--repo"
                | "-t"
                | "--title"
                | "-b"
                | "--body"
                | "-F"
                | "--body-file"
                | "-B"
                | "--base"
                | "-H"
                | "--head"
                | "-a"
                | "--assignee"
                | "-l"
                | "--label"
        ) {
            let val = words.get(i).map_or("", String::as_str);
            i += 1;
            if matches!(w, "-R" | "--repo") {
                repo = String::from(val);
            } else if matches!(w, "-H" | "--head") {
                branch = String::from(val);
            }
            continue;
        }
        if let Some(val) = w.strip_prefix("--repo=") {
            repo = String::from(val);
        } else if let Some(val) = w.strip_prefix("--head=") {
            branch = String::from(val);
        } else if matches!(w, "--draft" | "-d") {
            draft = true;
        } else if w == "--undo" {
            undo = true;
        } else if !w.starts_with('-') {
            operands.push(w);
        }
    }
    match operands.as_slice() {
        ["pr", "create", ..] if !draft => Some(PostAction::PrCreate {
            target: current.to_path_buf(),
            repo,
            branch,
        }),
        ["pr", "ready", rest @ ..] if !undo => {
            if let Some(&selector) = rest.first() {
                let digits = selector.strip_prefix('#').unwrap_or(selector);
                let is_pr_ref = (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
                    || selector.contains("://");
                if is_pr_ref {
                    return Some(PostAction::PrReady {
                        target: current.to_path_buf(),
                        repo,
                        branch: String::new(),
                        pr_ref: String::from(selector),
                    });
                }
                return Some(PostAction::PrReady {
                    target: current.to_path_buf(),
                    repo,
                    branch: String::from(selector),
                    pr_ref: String::new(),
                });
            }
            Some(PostAction::PrReady {
                target: current.to_path_buf(),
                repo,
                branch,
                pr_ref: String::new(),
            })
        }
        ["run", "watch", ..] => Some(PostAction::ClearWatch {
            target: current.to_path_buf(),
        }),
        _ => None,
    }
}

fn detect_action(command: &str, cwd: &Path) -> Option<PostAction> {
    if !command.contains("push") && !command.contains("pr") && !command.contains("watch") {
        return None;
    }
    let parsed = parse_shell(command);
    let mut current = cwd.to_path_buf();
    let mut found: Option<PostAction> = None;
    for cmd in &parsed.commands {
        let words = strip_prefixes(&cmd.words);
        let Some(first) = words.first() else {
            continue;
        };
        let name = base_name(first);
        if name == "cd" {
            if let Some(dest) = words.iter().skip(1).find(|w| !w.starts_with('-')) {
                let candidate = current.join(dest);
                if candidate.is_dir() {
                    current = candidate;
                }
            }
        } else if name == "git" {
            if let Some(action) = detect_git_push(words, &current) {
                found = Some(action);
            }
        } else if name == "gh" {
            if let Some(action) = detect_gh_action(words, &current) {
                found = Some(action);
            }
        } else if name == "ratchet" && words.iter().skip(1).any(|w| w == "watch-ci") {
            found = Some(PostAction::ClearWatch {
                target: current.clone(),
            });
        }
    }
    found
}

fn load_watches(path: &Path, now: u64) -> Vec<(String, WatchEntry)> {
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(parsed) = parse_json(&raw) else {
        return Vec::new();
    };
    let Some(table) = parsed.get("watches").and_then(JsonValue::as_object) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (key, item) in table {
        let (Some(branch), Some(sha), Some(created)) = (
            item.get("branch").and_then(JsonValue::as_str),
            item.get("sha").and_then(JsonValue::as_str),
            item.get("created_at").and_then(JsonValue::as_f64),
        ) else {
            continue;
        };
        if branch.is_empty() || sha.is_empty() {
            continue;
        }
        #[allow(clippy::cast_precision_loss)]
        if (now as f64) - created > TTL_SECONDS {
            continue;
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let created_at_secs = if created < 0.0 { 0 } else { created as u64 };
        out.push((
            key.clone(),
            WatchEntry {
                branch: String::from(branch),
                sha: String::from(sha),
                repo: String::from(item.get("repo").and_then(JsonValue::as_str).unwrap_or("")),
                root: String::from(item.get("root").and_then(JsonValue::as_str).unwrap_or("")),
                created_at_secs,
                in_progress_prompts: item
                    .get("in_progress_prompts")
                    .and_then(JsonValue::as_u64)
                    .unwrap_or(0),
                failed_prompted_sha: String::from(
                    item.get("failed_prompted_sha")
                        .and_then(JsonValue::as_str)
                        .unwrap_or(""),
                ),
            },
        ));
    }
    out
}

fn save_watches(path: &Path, watches: &[(String, WatchEntry)]) {
    let entries: Vec<(String, JsonValue)> = watches
        .iter()
        .map(|(key, entry)| {
            (
                key.clone(),
                JsonValue::Object(vec![
                    (String::from("branch"), JsonValue::Str(entry.branch.clone())),
                    (
                        String::from("created_at"),
                        JsonValue::U64(entry.created_at_secs),
                    ),
                    (
                        String::from("failed_prompted_sha"),
                        JsonValue::Str(entry.failed_prompted_sha.clone()),
                    ),
                    (
                        String::from("in_progress_prompts"),
                        JsonValue::U64(entry.in_progress_prompts),
                    ),
                    (String::from("repo"), JsonValue::Str(entry.repo.clone())),
                    (String::from("root"), JsonValue::Str(entry.root.clone())),
                    (String::from("sha"), JsonValue::Str(entry.sha.clone())),
                ]),
            )
        })
        .collect();
    let payload = JsonValue::Object(vec![(String::from("watches"), JsonValue::Object(entries))]);
    let mut rendered = payload.to_json();
    rendered.push('\n');
    let _ = atomic_write(path, &rendered);
}

fn session_id(payload: &JsonValue) -> String {
    payload
        .get("session_id")
        .or_else(|| payload.get("conversationId"))
        .and_then(JsonValue::as_str)
        .map_or_else(String::new, String::from)
}

fn get_str_either<'a>(obj: &'a JsonValue, first: &str, second: &str) -> Option<&'a str> {
    if let Some(val) = obj.get(first).and_then(JsonValue::as_str) {
        return Some(val);
    }
    obj.get(second).and_then(JsonValue::as_str)
}

fn is_send_input_action(args: &JsonValue) -> bool {
    get_str_either(args, "Action", "action")
        .is_some_and(|raw| raw.trim().to_ascii_lowercase().replace('-', "_") == "send_input")
}

fn extract_post_command(payload: &JsonValue, cwd: &Path) -> Option<(String, PathBuf)> {
    if let Some(call) = payload.get("toolCall") {
        if payload
            .get("error")
            .is_some_and(|v| !matches!(v, JsonValue::Null | JsonValue::Bool(false)))
        {
            return None;
        }
        let name = call.get("name").and_then(JsonValue::as_str)?;
        let args = call.get("args")?;
        let cmd = if SHELL_TOOLS.contains(&name) {
            get_str_either(args, "CommandLine", "command")?
        } else if name.eq_ignore_ascii_case("manage_task") && is_send_input_action(args) {
            get_str_either(args, "Input", "input")?
        } else {
            return None;
        };
        let eff_cwd = args
            .get("Cwd")
            .and_then(JsonValue::as_str)
            .map(|c| cwd.join(c))
            .filter(|p| p.is_dir())
            .unwrap_or_else(|| cwd.to_path_buf());
        return (!cmd.is_empty()).then(|| (String::from(cmd), eff_cwd));
    }
    let tool = payload.get("tool_name").and_then(JsonValue::as_str)?;
    let is_shell = SHELL_TOOLS.contains(&tool);
    let is_manage = tool.eq_ignore_ascii_case("manage_task");
    if !is_shell && !is_manage {
        return None;
    }
    if let Some(resp) = payload.get("tool_response") {
        if resp.get("is_error").and_then(JsonValue::as_bool) == Some(true)
            || resp.get("interrupted").and_then(JsonValue::as_bool) == Some(true)
        {
            return None;
        }
        if resp
            .get("exitCode")
            .and_then(JsonValue::as_i64)
            .is_some_and(|code| code != 0)
        {
            return None;
        }
    }
    let input = payload.get("tool_input")?;
    let cmd = if is_shell {
        input.get("command").and_then(JsonValue::as_str)?
    } else if is_send_input_action(input) {
        get_str_either(input, "input", "Input")?
    } else {
        return None;
    };
    (!cmd.is_empty()).then(|| (String::from(cmd), cwd.to_path_buf()))
}

fn has_open_non_draft_pr(root: &Path, branch: &str, repo: &str, runner: &CmdRunner) -> bool {
    let mut args = vec!["pr", "list"];
    if !repo.is_empty() {
        args.push("-R");
        args.push(repo);
    }
    args.extend([
        "--head",
        branch,
        "--state",
        "open",
        "--json",
        "number,isDraft",
    ]);
    let Some(out) = runner("gh", &args, root) else {
        return false;
    };
    let Ok(parsed) = parse_json(&out) else {
        return false;
    };
    parsed.as_array().is_some_and(|items| {
        items
            .iter()
            .any(|item| item.get("isDraft").and_then(JsonValue::as_bool) != Some(true))
    })
}

fn list_runs(entry: &WatchEntry, fallback_cwd: &Path, runner: &CmdRunner) -> Option<Vec<CiRun>> {
    let target = if !entry.root.is_empty() && Path::new(&entry.root).is_dir() {
        Path::new(&entry.root)
    } else {
        fallback_cwd
    };
    let mut args = vec!["run", "list"];
    if !entry.repo.is_empty() {
        args.push("-R");
        args.push(&entry.repo);
    }
    args.extend([
        "--branch",
        &entry.branch,
        "--commit",
        &entry.sha,
        "--json",
        RUN_FIELDS,
    ]);
    let out = runner("gh", &args, target)?;
    let parsed = parse_json(&out).ok()?;
    let items = parsed.as_array()?;
    let mut runs = Vec::new();
    for item in items {
        let Some(run_id) = item.get("databaseId").and_then(JsonValue::as_u64) else {
            continue;
        };
        let workflow = item
            .get("workflowName")
            .and_then(JsonValue::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("workflow");
        let status = item.get("status").and_then(JsonValue::as_str).unwrap_or("");
        let conclusion = item
            .get("conclusion")
            .and_then(JsonValue::as_str)
            .unwrap_or("");
        runs.push(CiRun {
            run_id,
            workflow: String::from(workflow),
            status: String::from(status),
            conclusion: String::from(conclusion),
        });
    }
    Some(runs)
}

fn resolve_branch_and_sha(
    root: &Path,
    explicit_branch: &str,
    source_ref: &str,
) -> (String, String) {
    let dirs = git_dirs(root);
    let branch = if explicit_branch.is_empty() {
        dirs.as_ref()
            .and_then(|d| read_head(&d.git_dir))
            .and_then(|head| head.branch().map(String::from))
            .unwrap_or_default()
    } else {
        String::from(explicit_branch)
    };
    let sha_ref = if !source_ref.is_empty() {
        source_ref
    } else if !explicit_branch.is_empty() {
        explicit_branch
    } else {
        "HEAD"
    };
    let sha = git_output(root, &["rev-parse", "--verify", sha_ref])
        .or_else(|| git_output(root, &["rev-parse", "HEAD"]))
        .map_or_else(String::new, |s| String::from(s.trim()));
    (branch, sha)
}

pub fn handle_post_tool(payload: &JsonValue, cwd: &Path) {
    handle_post_tool_with(payload, cwd, now_secs(), &run_cmd);
}

fn extract_edited_path(payload: &JsonValue, cwd: &Path) -> Option<String> {
    let tool_name = payload
        .get("tool_name")
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    if !matches!(tool_name, "Edit" | "Write" | "MultiEdit" | "edit" | "write") {
        return None;
    }
    let input = payload.get("tool_input")?;
    let raw = input
        .get("file_path")
        .or_else(|| input.get("path"))
        .or_else(|| input.get("target_file"))
        .and_then(JsonValue::as_str)?;
    let path = Path::new(raw);
    let rel = path
        .strip_prefix(cwd)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/");
    let norm = rel.trim_start_matches("./").to_owned();
    (!norm.is_empty() && !norm.starts_with('/')).then_some(norm)
}

fn is_readonly_post_command(command: &str) -> bool {
    const READONLY_HEADS: [&str; 11] = [
        "ls", "rg", "grep", "cat", "head", "tail", "wc", "pwd", "echo", "true", "false",
    ];
    const READONLY_GIT: [&str; 6] = ["status", "diff", "log", "show", "branch", "rev-parse"];
    if command.contains(['|', '&', ';', '>', '<', '$', '`', '\n']) {
        return false;
    }
    let mut parts = command.split_whitespace();
    let Some(first) = parts.next() else {
        return true;
    };
    let head = base_name(first);
    if READONLY_HEADS.contains(&head) {
        return true;
    }
    if head == "git" {
        while let Some(tok) = parts.next() {
            if matches!(tok, "-C" | "-c" | "--git-dir" | "--work-tree") {
                let _ = parts.next();
                continue;
            }
            if !tok.starts_with('-') {
                return READONLY_GIT.contains(&tok);
            }
        }
        return false;
    }
    false
}

fn handle_post_tool_with(payload: &JsonValue, cwd: &Path, now: u64, runner: &CmdRunner) {
    if let Some(edited) = extract_edited_path(payload, cwd) {
        let _ = ratchet_core::daemon::send_edit_notify(cwd, &[edited]);
        return;
    }
    let Some((command, cmd_cwd)) = extract_post_command(payload, cwd) else {
        return;
    };
    if is_readonly_post_command(&command) {
        return;
    }
    let Some(action) = detect_action(&command, &cmd_cwd) else {
        return;
    };
    match action {
        PostAction::ClearWatch { target } => {
            let Some(dirs) = find_repo_root(&target)
                .or_else(|| find_repo_root(cwd))
                .and_then(|root| git_dirs(&root))
            else {
                return;
            };
            let state_path = dirs.common_dir.join(STATE_NAME);
            let _guard = crate::events::FileLock::acquire(&state_path);
            let mut watches = load_watches(&state_path, now);
            let sid = session_id(payload);
            let branch_key =
                read_head(&dirs.git_dir).and_then(|h| h.branch().map(|b| format!("branch:{b}")));
            let before_len = watches.len();
            watches.retain(|(k, _)| {
                if sid.is_empty() {
                    branch_key.as_ref().is_none_or(|bk| k != bk)
                } else {
                    k != &sid
                }
            });
            if watches.len() != before_len {
                save_watches(&state_path, &watches);
            }
        }
        PostAction::Push {
            target,
            branch: explicit_branch,
            source_ref,
        } => {
            record_watch(
                payload,
                cwd,
                &target,
                &explicit_branch,
                &source_ref,
                "",
                "",
                true,
                now,
                runner,
            );
        }
        PostAction::PrCreate {
            target,
            repo,
            branch: explicit_branch,
        } => {
            record_watch(
                payload,
                cwd,
                &target,
                &explicit_branch,
                "",
                &repo,
                "",
                false,
                now,
                runner,
            );
        }
        PostAction::PrReady {
            target,
            repo,
            branch: explicit_branch,
            pr_ref,
        } => {
            record_watch(
                payload,
                cwd,
                &target,
                &explicit_branch,
                "",
                &repo,
                &pr_ref,
                false,
                now,
                runner,
            );
        }
    }
}

fn resolve_pr_view(root: &Path, pr_ref: &str, repo: &str, runner: &CmdRunner) -> (String, String) {
    let mut args = vec!["pr", "view", pr_ref];
    if !repo.is_empty() {
        args.push("-R");
        args.push(repo);
    }
    args.extend(["--json", "headRefName,headRefOid"]);
    let Some(out) = runner("gh", &args, root) else {
        return (String::new(), String::new());
    };
    let Ok(parsed) = parse_json(&out) else {
        return (String::new(), String::new());
    };
    let branch = parsed
        .get("headRefName")
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    let sha = parsed
        .get("headRefOid")
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    (String::from(branch), String::from(sha))
}

#[allow(clippy::too_many_arguments)]
fn record_watch(
    payload: &JsonValue,
    cwd: &Path,
    target: &Path,
    explicit_branch: &str,
    source_ref: &str,
    repo: &str,
    pr_ref: &str,
    require_pr: bool,
    now: u64,
    runner: &CmdRunner,
) {
    let Some(target_root) = find_repo_root(target) else {
        return;
    };
    if target_root.join(IGNORE_FILE).is_file() {
        return;
    }
    let Some(target_dirs) = git_dirs(&target_root) else {
        return;
    };
    let (pr_branch, pr_sha) = if pr_ref.is_empty() {
        (String::new(), String::new())
    } else {
        resolve_pr_view(&target_root, pr_ref, repo, runner)
    };
    let eff_branch = if pr_branch.is_empty() {
        explicit_branch
    } else {
        &pr_branch
    };
    let (branch, resolved_sha) = resolve_branch_and_sha(&target_root, eff_branch, source_ref);
    let sha = if pr_sha.is_empty() {
        resolved_sha
    } else {
        pr_sha
    };
    if branch.is_empty() || MAIN_BRANCHES.contains(&branch.as_str()) || sha.is_empty() {
        return;
    }
    let common_dir = find_repo_root(cwd)
        .and_then(|r| git_dirs(&r))
        .map_or(target_dirs.common_dir, |d| d.common_dir);
    let state_path = common_dir.join(STATE_NAME);
    let sid = session_id(payload);
    let key = if sid.is_empty() {
        format!("branch:{branch}")
    } else {
        sid
    };
    let had_same_outside = load_watches(&state_path, now)
        .iter()
        .any(|(k, e)| k == &key && e.branch == branch);
    if require_pr
        && !had_same_outside
        && !has_open_non_draft_pr(&target_root, &branch, repo, runner)
    {
        return;
    }
    let _guard = crate::events::FileLock::acquire(&state_path);
    let mut watches = load_watches(&state_path, now);
    let existing_same = watches
        .iter()
        .find(|(k, _)| k == &key)
        .filter(|(_, e)| e.branch == branch);
    let effective_repo = if repo.is_empty() {
        existing_same.map_or_else(String::new, |(_, e)| e.repo.clone())
    } else {
        String::from(repo)
    };
    watches.retain(|(k, _)| k != &key);
    watches.push((
        key,
        WatchEntry {
            branch,
            sha,
            repo: effective_repo,
            root: target_root.to_string_lossy().into_owned(),
            created_at_secs: now,
            in_progress_prompts: 0,
            failed_prompted_sha: String::new(),
        },
    ));
    save_watches(&state_path, &watches);
}

#[must_use]
pub fn handle_stop(payload: &JsonValue, cwd: &Path) -> Option<String> {
    handle_stop_with(payload, cwd, now_secs(), &run_cmd)
}

fn handle_stop_with(
    payload: &JsonValue,
    cwd: &Path,
    now: u64,
    runner: &CmdRunner,
) -> Option<String> {
    if payload.get("fullyIdle").and_then(JsonValue::as_bool) == Some(false) {
        return None;
    }
    if let Some(term) = payload.get("terminationReason").and_then(JsonValue::as_str)
        && !term.is_empty()
        && term != "NO_TOOL_CALL"
    {
        return None;
    }
    let root = find_repo_root(cwd)?;
    let dirs = git_dirs(&root)?;
    let state_path = dirs.common_dir.join(STATE_NAME);
    let sid = session_id(payload);
    let key = if sid.is_empty() {
        let branch = read_head(&dirs.git_dir)
            .and_then(|h| h.branch().map(String::from))
            .unwrap_or_default();
        if branch.is_empty() {
            return None;
        }
        format!("branch:{branch}")
    } else {
        sid
    };
    let initial = load_watches(&state_path, now);
    let initial_idx = initial.iter().position(|(k, _)| k == &key)?;
    let runs = list_runs(&initial[initial_idx].1, &root, runner)?;
    let _guard = crate::events::FileLock::acquire(&state_path);
    let mut watches = load_watches(&state_path, now);
    let index = watches.iter().position(|(k, _)| k == &key)?;
    let entry = watches[index].1.clone();
    let short_sha = &entry.sha[..entry.sha.len().min(8)];
    let pending: Vec<&CiRun> = runs.iter().filter(|r| r.status != "completed").collect();
    let failed: Vec<&CiRun> = runs
        .iter()
        .filter(|r| r.status == "completed" && !PASSING.contains(&r.conclusion.as_str()))
        .collect();

    if runs.is_empty() {
        #[allow(clippy::cast_precision_loss)]
        let age = now.saturating_sub(entry.created_at_secs) as f64;
        if age <= REGISTER_GRACE_SECONDS && entry.in_progress_prompts < MAX_IN_PROGRESS_PROMPTS {
            watches[index].1.in_progress_prompts += 1;
            save_watches(&state_path, &watches);
            return Some(format!(
                "[ratchet:ci-watch] Ratchet CI watch: PR on {}@{short_sha} was just pushed and CI runs are still registering. Watch CI to completion before stopping (`gh run watch`).",
                entry.branch
            ));
        }
        watches.remove(index);
        save_watches(&state_path, &watches);
        return None;
    }
    if !pending.is_empty() {
        if entry.in_progress_prompts < MAX_IN_PROGRESS_PROMPTS {
            watches[index].1.in_progress_prompts += 1;
            save_watches(&state_path, &watches);
            let summary = pending
                .iter()
                .map(|r| format!("#{} ({}: {})", r.run_id, r.workflow, r.status))
                .collect::<Vec<_>>()
                .join(", ");
            return Some(format!(
                "[ratchet:ci-watch] Ratchet CI watch: CI for {}@{short_sha} is still running ({summary}). Watch it to completion before stopping (`gh run watch`).",
                entry.branch
            ));
        }
        watches.remove(index);
        save_watches(&state_path, &watches);
        return None;
    }
    if !failed.is_empty() && entry.failed_prompted_sha != entry.sha {
        watches[index].1.failed_prompted_sha.clone_from(&entry.sha);
        save_watches(&state_path, &watches);
        let first_id = failed[0].run_id;
        return Some(format!(
            "[ratchet:ci-watch] Ratchet CI watch: CI failed for {}@{short_sha}. Inspect `gh run view {first_id} --log-failed` before stopping.",
            entry.branch
        ));
    }
    watches.remove(index);
    save_watches(&state_path, &watches);
    None
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    use ratchet_core::JsonValue;

    use super::{
        PostAction, WatchEntry, detect_action, handle_post_tool, handle_post_tool_with,
        handle_stop, handle_stop_with, has_open_non_draft_pr, list_runs, load_watches, now_secs,
        parse_push_refspec, run_cmd, save_watches,
    };

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "ratchet-guards-ciwatch-{label}-{}-{id}",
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
    fn detects_push_pr_create_pr_ready_and_clear_triggers() {
        let cwd = Path::new("/tmp");
        assert_eq!(detect_action("echo hi", cwd), None);
        assert_eq!(detect_action("git status", cwd), None);
        assert_eq!(
            detect_action("git --work-tree /tmp -p status push", cwd),
            None
        );
        assert_eq!(detect_action("git -p; echo push", cwd), None);
        assert_eq!(detect_action("git push --dry-run", cwd), None);
        assert_eq!(detect_action("git push --tags", cwd), None);
        assert_eq!(detect_action("gh pr create --draft", cwd), None);
        assert_eq!(detect_action("gh pr ready --undo", cwd), None);
        assert_eq!(
            detect_action(
                "FOO=1; cd -L && cd /no-such-dir-xyz && git push --dry-run",
                cwd
            ),
            None
        );

        assert_eq!(
            detect_action(
                "FOO=1 timeout -k 5 30 git -C /tmp push -o x -- origin +HEAD:refs/heads/feat/a",
                cwd
            ),
            Some(PostAction::Push {
                target: PathBuf::from("/tmp"),
                branch: String::from("feat/a"),
                source_ref: String::from("HEAD"),
            })
        );
        assert_eq!(
            detect_action(
                "env -u X -C /tmp --chdir /tmp -n 1 -s 1 -i 1 -o 1 -e 1 -- git -C /no-such-dir-xyz push --verbose --push-option x --repo r --receive-pack p --exec e",
                cwd
            ),
            Some(PostAction::Push {
                target: PathBuf::from("/tmp"),
                branch: String::new(),
                source_ref: String::new(),
            })
        );
        assert_eq!(detect_action("echo push; env -k", cwd), None);
        assert_eq!(detect_action("git push origin :deleted", cwd), None);
        assert_eq!(
            detect_action(
                "cd /tmp && gh pr create --web --repo=org/r --head=feat/b -t x",
                cwd
            ),
            Some(PostAction::PrCreate {
                target: PathBuf::from("/tmp"),
                repo: String::from("org/r"),
                branch: String::from("feat/b"),
            })
        );
        assert_eq!(
            detect_action("gh pr ready -R org/r -H feat/c", cwd),
            Some(PostAction::PrReady {
                target: PathBuf::from("/tmp"),
                repo: String::from("org/r"),
                branch: String::from("feat/c"),
                pr_ref: String::new(),
            })
        );
        assert_eq!(
            detect_action("gh pr ready 42", cwd),
            Some(PostAction::PrReady {
                target: PathBuf::from("/tmp"),
                repo: String::new(),
                branch: String::new(),
                pr_ref: String::from("42"),
            })
        );
        assert_eq!(
            detect_action("gh pr ready feat/d", cwd),
            Some(PostAction::PrReady {
                target: PathBuf::from("/tmp"),
                repo: String::new(),
                branch: String::from("feat/d"),
                pr_ref: String::new(),
            })
        );
        assert_eq!(
            detect_action("gh run watch 123", cwd),
            Some(PostAction::ClearWatch {
                target: PathBuf::from("/tmp"),
            })
        );
        assert_eq!(
            detect_action("ratchet watch-ci --branch x", cwd),
            Some(PostAction::ClearWatch {
                target: PathBuf::from("/tmp"),
            })
        );
        assert_eq!(
            detect_action("python3 scripts/watch_ci.py --branch x", cwd),
            None
        );

        assert_eq!(parse_push_refspec(":gone"), None);
        assert_eq!(parse_push_refspec("refs/tags/v1"), None);
        assert_eq!(parse_push_refspec("a:refs/tags/v1"), None);
        assert_eq!(
            parse_push_refspec("HEAD"),
            Some((String::new(), String::from("HEAD")))
        );
        assert_eq!(
            parse_push_refspec("feat/z"),
            Some((String::from("feat/z"), String::from("feat/z")))
        );
    }

    #[test]
    fn watches_load_save_clear_and_stop_filtering() {
        let base = temp_dir("state");
        let repo = base.join("repo");
        let _ = fs::create_dir_all(&repo);
        run_git(&repo, &["init", "-q", "-b", "feat/x"]);
        let _ = fs::write(repo.join("a.txt"), "hi\n");
        run_git(&repo, &["add", "a.txt"]);
        run_git(&repo, &["commit", "-q", "-m", "init"]);

        let pr_payload = JsonValue::Object(vec![
            (
                String::from("tool_name"),
                JsonValue::Str(String::from("Bash")),
            ),
            (
                String::from("tool_input"),
                JsonValue::Object(vec![(
                    String::from("command"),
                    JsonValue::Str(String::from("gh pr create -t test")),
                )]),
            ),
            (
                String::from("session_id"),
                JsonValue::Str(String::from("sess-1")),
            ),
        ]);
        handle_post_tool(&pr_payload, &repo);
        let state_path = repo.join(".git/ratchet-ci-watch.json");
        assert_eq!(load_watches(&state_path, now_secs()).len(), 1);

        let clear_payload = JsonValue::Object(vec![
            (
                String::from("tool_name"),
                JsonValue::Str(String::from("Bash")),
            ),
            (
                String::from("tool_input"),
                JsonValue::Object(vec![(
                    String::from("command"),
                    JsonValue::Str(String::from("gh run watch 42")),
                )]),
            ),
            (
                String::from("session_id"),
                JsonValue::Str(String::from("sess-1")),
            ),
        ]);
        handle_post_tool(&clear_payload, &repo);
        assert_eq!(load_watches(&state_path, now_secs()).len(), 0);

        let agy_payload = JsonValue::Object(vec![(
            String::from("toolCall"),
            JsonValue::Object(vec![
                (
                    String::from("name"),
                    JsonValue::Str(String::from("run_command")),
                ),
                (
                    String::from("args"),
                    JsonValue::Object(vec![(
                        String::from("CommandLine"),
                        JsonValue::Str(String::from("gh pr ready")),
                    )]),
                ),
            ]),
        )]);
        handle_post_tool(&agy_payload, &repo);
        assert_eq!(load_watches(&state_path, now_secs()).len(), 1);

        let idle_stop =
            JsonValue::Object(vec![(String::from("fullyIdle"), JsonValue::Bool(false))]);
        assert_eq!(handle_stop(&idle_stop, &repo), None);
        let err_stop = JsonValue::Object(vec![(
            String::from("terminationReason"),
            JsonValue::Str(String::from("CANCELLED")),
        )]);
        assert_eq!(handle_stop(&err_stop, &repo), None);

        let expired = vec![(
            String::from("old"),
            WatchEntry {
                branch: String::from("feat/x"),
                sha: String::from("12345678"),
                repo: String::new(),
                root: repo.to_string_lossy().into_owned(),
                created_at_secs: 1,
                in_progress_prompts: 0,
                failed_prompted_sha: String::new(),
            },
        )];
        save_watches(&state_path, &expired);
        assert_eq!(load_watches(&state_path, now_secs()).len(), 0);

        let errored = JsonValue::Object(vec![
            (
                String::from("tool_name"),
                JsonValue::Str(String::from("Bash")),
            ),
            (
                String::from("tool_response"),
                JsonValue::Object(vec![(String::from("exitCode"), JsonValue::I64(1))]),
            ),
        ]);
        handle_post_tool(&errored, &repo);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn post_tool_and_stop_cover_push_pr_list_and_run_states() {
        assert!(run_cmd("true", &[], Path::new("/tmp")).is_some());
        assert_eq!(run_cmd("false", &[], Path::new("/tmp")), None);
        assert_eq!(
            run_cmd("ratchet-nonexistent-bin-xyz", &[], Path::new("/tmp")),
            None
        );

        let base = temp_dir("stop-flow");
        let repo = base.join("repo");
        let _ = fs::create_dir_all(&repo);
        run_git(&repo, &["init", "-q", "-b", "feat/flow"]);
        let _ = fs::write(repo.join("a.txt"), "hi\n");
        run_git(&repo, &["add", "a.txt"]);
        run_git(&repo, &["commit", "-q", "-m", "init"]);

        let pr_open = |_p: &str, _args: &[&str], _cwd: &Path| -> Option<String> {
            Some(String::from("[{\"number\":1,\"isDraft\":false}]"))
        };
        let pr_bad = |_p: &str, _args: &[&str], _cwd: &Path| -> Option<String> {
            Some(String::from("not-json"))
        };
        let pr_none = |_p: &str, _args: &[&str], _cwd: &Path| -> Option<String> { None };
        assert!(has_open_non_draft_pr(&repo, "feat/flow", "org/r", &pr_open));
        assert!(!has_open_non_draft_pr(&repo, "feat/flow", "", &pr_bad));
        assert!(!has_open_non_draft_pr(&repo, "feat/flow", "", &pr_none));

        let push_payload = JsonValue::Object(vec![
            (
                String::from("tool_name"),
                JsonValue::Str(String::from("Bash")),
            ),
            (
                String::from("tool_input"),
                JsonValue::Object(vec![(
                    String::from("command"),
                    JsonValue::Str(String::from("git push origin feat/flow")),
                )]),
            ),
            (
                String::from("session_id"),
                JsonValue::Str(String::from("s1")),
            ),
        ]);
        handle_post_tool_with(&push_payload, &repo, 1000, &pr_none);
        let state_path = repo.join(".git/ratchet-ci-watch.json");
        assert_eq!(load_watches(&state_path, 1000).len(), 0);
        handle_post_tool_with(&push_payload, &repo, 1000, &pr_open);
        assert_eq!(load_watches(&state_path, 1000).len(), 1);

        let stop_s1 = JsonValue::Object(vec![(
            String::from("session_id"),
            JsonValue::Str(String::from("s1")),
        )]);
        let empty_runs = |_p: &str, _a: &[&str], _c: &Path| Some(String::from("[]"));
        assert!(handle_stop_with(&stop_s1, &repo, 1005, &empty_runs).is_some());
        assert_eq!(handle_stop_with(&stop_s1, &repo, 1200, &empty_runs), None);

        handle_post_tool_with(&push_payload, &repo, 2000, &pr_open);
        let pending_runs = |_p: &str, _a: &[&str], _c: &Path| {
            Some(String::from(
                "[{\"bad\":1},{\"databaseId\":7,\"workflowName\":\"ci\",\"status\":\"in_progress\",\"conclusion\":\"\"}]",
            ))
        };
        assert!(handle_stop_with(&stop_s1, &repo, 2005, &pending_runs).is_some());
        assert!(handle_stop_with(&stop_s1, &repo, 2006, &pending_runs).is_some());
        assert!(handle_stop_with(&stop_s1, &repo, 2007, &pending_runs).is_some());
        assert_eq!(handle_stop_with(&stop_s1, &repo, 2008, &pending_runs), None);

        let pr_with_repo = JsonValue::Object(vec![
            (
                String::from("tool_name"),
                JsonValue::Str(String::from("Bash")),
            ),
            (
                String::from("tool_input"),
                JsonValue::Object(vec![(
                    String::from("command"),
                    JsonValue::Str(String::from("gh pr create -R org/r -H feat/flow")),
                )]),
            ),
        ]);
        handle_post_tool_with(&pr_with_repo, &repo, 3000, &pr_open);
        let failed_runs = |_p: &str, _a: &[&str], _c: &Path| {
            Some(String::from(
                "[{\"databaseId\":9,\"workflowName\":\"\",\"status\":\"completed\",\"conclusion\":\"failure\"}]",
            ))
        };
        let stop_branch = JsonValue::Object(vec![]);
        assert!(handle_stop_with(&stop_branch, &repo, 3005, &failed_runs).is_some());
        assert_eq!(
            handle_stop_with(&stop_branch, &repo, 3006, &failed_runs),
            None
        );

        let fallback_entry = WatchEntry {
            branch: String::from("feat/flow"),
            sha: String::from("abcdef12"),
            repo: String::from("org/r"),
            root: String::new(),
            created_at_secs: 100,
            in_progress_prompts: 0,
            failed_prompted_sha: String::new(),
        };
        assert!(list_runs(&fallback_entry, &repo, &failed_runs).is_some());
        assert_eq!(list_runs(&fallback_entry, &repo, &pr_none), None);
        assert_eq!(list_runs(&fallback_entry, &repo, &pr_bad), None);
        let obj_json = |_p: &str, _a: &[&str], _c: &Path| Some(String::from("{}"));
        assert_eq!(list_runs(&fallback_entry, &repo, &obj_json), None);

        handle_post_tool_with(&pr_with_repo, &repo, 4000, &pr_open);
        assert_eq!(handle_stop_with(&stop_branch, &repo, 4001, &pr_none), None);
        assert_eq!(
            handle_stop_with(&stop_branch, Path::new("/"), 4001, &failed_runs),
            None
        );
        let clear_branch = JsonValue::Object(vec![
            (
                String::from("tool_name"),
                JsonValue::Str(String::from("Bash")),
            ),
            (
                String::from("tool_input"),
                JsonValue::Object(vec![(
                    String::from("command"),
                    JsonValue::Str(String::from("gh run watch 9")),
                )]),
            ),
        ]);
        handle_post_tool_with(&clear_branch, &repo, 4001, &pr_open);
        assert_eq!(load_watches(&state_path, 4001).len(), 0);
        handle_post_tool_with(&clear_branch, &repo, 4001, &pr_open);
        handle_post_tool_with(&clear_branch, Path::new("/"), 4001, &pr_open);

        let _ = fs::write(&state_path, "bad-json");
        assert_eq!(load_watches(&state_path, 4001).len(), 0);
        let _ = fs::write(&state_path, "{\"other\":1}");
        assert_eq!(load_watches(&state_path, 4001).len(), 0);
        let _ = fs::write(
            &state_path,
            "{\"watches\":{\"k\":{\"branch\":\"\",\"sha\":\"\",\"created_at\":4000}}}",
        );
        assert_eq!(load_watches(&state_path, 4001).len(), 0);
        let _ = fs::write(
            &state_path,
            "{\"watches\":{\"k\":{\"branch\":\"x\",\"sha\":\"y\",\"created_at\":-5.0}}}",
        );
        assert_eq!(load_watches(&state_path, 10).len(), 1);
        let _ = fs::write(&state_path, "{\"watches\":{\"k\":{}}}");
        assert_eq!(load_watches(&state_path, 10).len(), 0);

        let agy_cwd = JsonValue::Object(vec![(
            String::from("toolCall"),
            JsonValue::Object(vec![
                (
                    String::from("name"),
                    JsonValue::Str(String::from("run_command")),
                ),
                (
                    String::from("args"),
                    JsonValue::Object(vec![
                        (
                            String::from("CommandLine"),
                            JsonValue::Str(String::from("echo hi")),
                        ),
                        (
                            String::from("Cwd"),
                            JsonValue::Str(String::from("/no-such-dir-xyz")),
                        ),
                    ]),
                ),
            ]),
        )]);
        handle_post_tool_with(&agy_cwd, &repo, 4001, &pr_open);
        let agy_cwd_ok = JsonValue::Object(vec![(
            String::from("toolCall"),
            JsonValue::Object(vec![
                (
                    String::from("name"),
                    JsonValue::Str(String::from("run_command")),
                ),
                (
                    String::from("args"),
                    JsonValue::Object(vec![
                        (
                            String::from("command"),
                            JsonValue::Str(String::from("echo hi")),
                        ),
                        (String::from("Cwd"), JsonValue::Str(String::from("."))),
                    ]),
                ),
            ]),
        )]);
        handle_post_tool_with(&agy_cwd_ok, &repo, 4001, &pr_open);
        let claude_ok = JsonValue::Object(vec![
            (
                String::from("tool_name"),
                JsonValue::Str(String::from("Bash")),
            ),
            (
                String::from("tool_input"),
                JsonValue::Object(vec![(
                    String::from("command"),
                    JsonValue::Str(String::from("echo hi")),
                )]),
            ),
            (
                String::from("tool_response"),
                JsonValue::Object(vec![(String::from("exitCode"), JsonValue::I64(0))]),
            ),
        ]);
        handle_post_tool_with(&claude_ok, &repo, 4001, &pr_open);
        let cd_pr = JsonValue::Object(vec![
            (
                String::from("tool_name"),
                JsonValue::Str(String::from("Bash")),
            ),
            (
                String::from("tool_input"),
                JsonValue::Object(vec![(
                    String::from("command"),
                    JsonValue::Str(format!("cd {} && gh pr create", repo.display())),
                )]),
            ),
            (
                String::from("session_id"),
                JsonValue::Str(String::from("s2")),
            ),
        ]);
        handle_post_tool_with(&cd_pr, Path::new("/"), 4001, &pr_open);
        let push_s2 = JsonValue::Object(vec![
            (
                String::from("tool_name"),
                JsonValue::Str(String::from("Bash")),
            ),
            (
                String::from("tool_input"),
                JsonValue::Object(vec![(
                    String::from("command"),
                    JsonValue::Str(String::from("git push origin feat/flow")),
                )]),
            ),
            (
                String::from("session_id"),
                JsonValue::Str(String::from("s2")),
            ),
        ]);
        handle_post_tool_with(&push_s2, &repo, 4002, &pr_none);
        let main_pr = JsonValue::Object(vec![
            (
                String::from("tool_name"),
                JsonValue::Str(String::from("Bash")),
            ),
            (
                String::from("tool_input"),
                JsonValue::Object(vec![(
                    String::from("command"),
                    JsonValue::Str(String::from("gh pr create -H main")),
                )]),
            ),
        ]);
        handle_post_tool_with(&main_pr, &repo, 4001, &pr_open);
        let broken_repo = base.join("broken");
        let _ = fs::create_dir_all(&broken_repo);
        let _ = fs::write(broken_repo.join(".git"), "invalid\n");
        handle_post_tool_with(&pr_with_repo, &broken_repo, 4001, &pr_open);
        assert_eq!(
            handle_stop_with(&stop_branch, &broken_repo, 4001, &failed_runs),
            None
        );

        let agy_no_name =
            JsonValue::Object(vec![(String::from("toolCall"), JsonValue::Object(vec![]))]);
        handle_post_tool_with(&agy_no_name, &repo, 4001, &pr_open);
        let agy_no_args = JsonValue::Object(vec![(
            String::from("toolCall"),
            JsonValue::Object(vec![(
                String::from("name"),
                JsonValue::Str(String::from("run_command")),
            )]),
        )]);
        handle_post_tool_with(&agy_no_args, &repo, 4001, &pr_open);
        let agy_no_cmd = JsonValue::Object(vec![(
            String::from("toolCall"),
            JsonValue::Object(vec![
                (
                    String::from("name"),
                    JsonValue::Str(String::from("run_command")),
                ),
                (String::from("args"), JsonValue::Object(vec![])),
            ]),
        )]);
        handle_post_tool_with(&agy_no_cmd, &repo, 4001, &pr_open);
        handle_post_tool_with(&JsonValue::Object(vec![]), &repo, 4001, &pr_open);
        let bash_no_cmd = JsonValue::Object(vec![
            (
                String::from("tool_name"),
                JsonValue::Str(String::from("Bash")),
            ),
            (String::from("tool_input"), JsonValue::Object(vec![])),
        ]);
        handle_post_tool_with(&bash_no_cmd, &repo, 4001, &pr_open);

        let agy_err = JsonValue::Object(vec![
            (String::from("error"), JsonValue::Str(String::from("boom"))),
            (
                String::from("toolCall"),
                JsonValue::Object(vec![(
                    String::from("name"),
                    JsonValue::Str(String::from("run_command")),
                )]),
            ),
        ]);
        handle_post_tool_with(&agy_err, &repo, 4001, &pr_open);
        let agy_other = JsonValue::Object(vec![(
            String::from("toolCall"),
            JsonValue::Object(vec![(
                String::from("name"),
                JsonValue::Str(String::from("edit_file")),
            )]),
        )]);
        handle_post_tool_with(&agy_other, &repo, 4001, &pr_open);
        let claude_other = JsonValue::Object(vec![(
            String::from("tool_name"),
            JsonValue::Str(String::from("Edit")),
        )]);
        handle_post_tool_with(&claude_other, &repo, 4001, &pr_open);
        let claude_err = JsonValue::Object(vec![
            (
                String::from("tool_name"),
                JsonValue::Str(String::from("Bash")),
            ),
            (
                String::from("tool_response"),
                JsonValue::Object(vec![(String::from("is_error"), JsonValue::Bool(true))]),
            ),
        ]);
        handle_post_tool_with(&claude_err, &repo, 4001, &pr_open);

        let pr_ready_42 = JsonValue::Object(vec![
            (
                String::from("tool_name"),
                JsonValue::Str(String::from("Bash")),
            ),
            (
                String::from("tool_input"),
                JsonValue::Object(vec![(
                    String::from("command"),
                    JsonValue::Str(String::from("gh pr ready 42 -R org/r")),
                )]),
            ),
            (
                String::from("session_id"),
                JsonValue::Str(String::from("s-pr42")),
            ),
        ]);
        let pr_view_ok = |_prog: &str, _args: &[&str], _cwd: &Path| {
            Some(String::from(
                "{\"headRefName\":\"feat/pr42\",\"headRefOid\":\"1111222233334444\"}",
            ))
        };
        let pr_view_bad = |_prog: &str, _args: &[&str], _cwd: &Path| Some(String::from("{bad"));
        let pr_view_none = |_prog: &str, _args: &[&str], _cwd: &Path| None;
        let pr_ready_42_no_repo = JsonValue::Object(vec![
            (
                String::from("tool_name"),
                JsonValue::Str(String::from("Bash")),
            ),
            (
                String::from("tool_input"),
                JsonValue::Object(vec![(
                    String::from("command"),
                    JsonValue::Str(String::from("gh pr ready 42")),
                )]),
            ),
            (
                String::from("session_id"),
                JsonValue::Str(String::from("s-pr42-local")),
            ),
        ]);
        handle_post_tool_with(&pr_ready_42, &repo, 4001, &pr_view_ok);
        handle_post_tool_with(&pr_ready_42_no_repo, &repo, 4001, &pr_view_ok);
        handle_post_tool_with(&pr_ready_42, &repo, 4002, &pr_view_bad);
        handle_post_tool_with(&pr_ready_42, &repo, 4003, &pr_view_none);

        let _ = fs::write(repo.join(".ratchet-ignore"), "");
        handle_post_tool_with(&pr_with_repo, &repo, 4001, &pr_open);
        let _ = fs::remove_file(repo.join(".ratchet-ignore"));
        handle_post_tool_with(&pr_with_repo, Path::new("/"), 4001, &pr_open);

        let agy_manage_send = JsonValue::Object(vec![(
            String::from("toolCall"),
            JsonValue::Object(vec![
                (
                    String::from("name"),
                    JsonValue::Str(String::from("manage_task")),
                ),
                (
                    String::from("args"),
                    JsonValue::Object(vec![
                        (
                            String::from("Action"),
                            JsonValue::Str(String::from("send_input")),
                        ),
                        (
                            String::from("Input"),
                            JsonValue::Str(String::from("gh pr create -t x")),
                        ),
                    ]),
                ),
            ]),
        )]);
        handle_post_tool_with(&agy_manage_send, &repo, 4005, &pr_open);
        let agy_manage_status = JsonValue::Object(vec![(
            String::from("toolCall"),
            JsonValue::Object(vec![
                (
                    String::from("name"),
                    JsonValue::Str(String::from("manage_task")),
                ),
                (
                    String::from("args"),
                    JsonValue::Object(vec![(
                        String::from("Action"),
                        JsonValue::Str(String::from("status")),
                    )]),
                ),
            ]),
        )]);
        handle_post_tool_with(&agy_manage_status, &repo, 4005, &pr_open);
        let flat_manage_send = JsonValue::Object(vec![
            (
                String::from("tool_name"),
                JsonValue::Str(String::from("manage_task")),
            ),
            (
                String::from("tool_input"),
                JsonValue::Object(vec![
                    (
                        String::from("action"),
                        JsonValue::Str(String::from("send-input")),
                    ),
                    (
                        String::from("input"),
                        JsonValue::Str(String::from("gh run watch 99")),
                    ),
                ]),
            ),
        ]);
        handle_post_tool_with(&flat_manage_send, &repo, 4006, &pr_open);
        let flat_manage_list = JsonValue::Object(vec![
            (
                String::from("tool_name"),
                JsonValue::Str(String::from("manage_task")),
            ),
            (
                String::from("tool_input"),
                JsonValue::Object(vec![(
                    String::from("action"),
                    JsonValue::Str(String::from("list")),
                )]),
            ),
        ]);
        handle_post_tool_with(&flat_manage_list, &repo, 4006, &pr_open);
        let lower_shell = JsonValue::Object(vec![
            (
                String::from("tool_name"),
                JsonValue::Str(String::from("shell")),
            ),
            (
                String::from("tool_input"),
                JsonValue::Object(vec![(
                    String::from("command"),
                    JsonValue::Str(String::from("gh run watch 99")),
                )]),
            ),
        ]);
        handle_post_tool_with(&lower_shell, &repo, 4006, &pr_open);

        run_git(&repo, &["checkout", "-q", "--detach", "HEAD"]);
        handle_post_tool_with(&push_payload, &repo, 4001, &pr_open);
        assert_eq!(
            handle_stop_with(&stop_branch, &repo, 4001, &failed_runs),
            None
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn post_tool_edit_notifies_daemon_and_noops_without_socket() {
        let base = temp_dir("post-edit-notify");
        let repo = base.join("repo");
        let _ = fs::create_dir_all(&repo);
        let edit_payload = JsonValue::Object(vec![
            (
                String::from("tool_name"),
                JsonValue::Str(String::from("Edit")),
            ),
            (
                String::from("tool_input"),
                JsonValue::Object(vec![(
                    String::from("file_path"),
                    JsonValue::Str(repo.join("src/lib.rs").to_string_lossy().into_owned()),
                )]),
            ),
        ]);
        assert_eq!(
            super::extract_edited_path(&edit_payload, &repo),
            Some(String::from("src/lib.rs"))
        );
        let alt_path = JsonValue::Object(vec![
            (
                String::from("tool_name"),
                JsonValue::Str(String::from("Write")),
            ),
            (
                String::from("tool_input"),
                JsonValue::Object(vec![(
                    String::from("path"),
                    JsonValue::Str(String::from("src/b.rs")),
                )]),
            ),
        ]);
        assert_eq!(
            super::extract_edited_path(&alt_path, &repo),
            Some(String::from("src/b.rs"))
        );
        let target_file = JsonValue::Object(vec![
            (
                String::from("tool_name"),
                JsonValue::Str(String::from("MultiEdit")),
            ),
            (
                String::from("tool_input"),
                JsonValue::Object(vec![(
                    String::from("target_file"),
                    JsonValue::Str(String::from("src/c.rs")),
                )]),
            ),
        ]);
        assert_eq!(
            super::extract_edited_path(&target_file, &repo),
            Some(String::from("src/c.rs"))
        );
        handle_post_tool_with(&edit_payload, &repo, 1, &|_, _, _| None);

        let sock = repo.join(".ratchet/ratchetd.sock");
        let handle =
            ratchet_core::daemon::start_daemon_background(ratchet_core::daemon::DaemonConfig {
                repo_root: repo.clone(),
                socket_path: sock,
                poll_ms: 0,
                debounce_ms: 500,
                watch: false,
            });
        assert!(handle.is_ok());
        handle_post_tool_with(&edit_payload, &repo, 1, &|_, _, _| None);
        let _ = handle.map(ratchet_core::daemon::DaemonHandle::stop);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn readonly_post_command_filter_skips_safe_commands_only() {
        assert!(super::is_readonly_post_command(""));
        assert!(super::is_readonly_post_command("ls -la"));
        assert!(super::is_readonly_post_command("rg pattern crates/"));
        assert!(super::is_readonly_post_command("cat README.md"));
        assert!(super::is_readonly_post_command("git status"));
        assert!(super::is_readonly_post_command("git -C repo diff --stat"));
        assert!(super::is_readonly_post_command("git --no-pager status"));
        assert!(!super::is_readonly_post_command("git push origin feat"));
        assert!(!super::is_readonly_post_command("git -C repo"));
        assert!(!super::is_readonly_post_command("ls | git push"));
        assert!(!super::is_readonly_post_command("gh pr create --title x"));
        let ls_payload = JsonValue::Object(vec![
            (
                String::from("tool_name"),
                JsonValue::Str(String::from("Bash")),
            ),
            (
                String::from("tool_input"),
                JsonValue::Object(vec![(
                    String::from("command"),
                    JsonValue::Str(String::from("ls -la")),
                )]),
            ),
        ]);
        handle_post_tool_with(&ls_payload, Path::new("."), 1, &|_, _, _| None);
        let build_payload = JsonValue::Object(vec![
            (
                String::from("tool_name"),
                JsonValue::Str(String::from("Bash")),
            ),
            (
                String::from("tool_input"),
                JsonValue::Object(vec![(
                    String::from("command"),
                    JsonValue::Str(String::from("cargo build")),
                )]),
            ),
        ]);
        handle_post_tool_with(&build_payload, Path::new("."), 1, &|_, _, _| None);
    }
}
