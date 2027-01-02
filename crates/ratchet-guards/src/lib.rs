pub mod bash;
pub mod ci_watch;
pub mod events;
pub mod git_gh;
pub mod glob;
pub mod locator;
pub mod manifest;
pub mod monotonic;
pub mod records;
pub mod rules;
pub mod session;
pub mod shell;

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use ratchet_core::git::{find_repo_root, git_dirs, merge_base_file, read_head};
use ratchet_core::{JsonValue, parse_json};

use crate::bash::{check_bash, is_trivial_noop};
use crate::ci_watch::{handle_post_tool, handle_stop};
use crate::events::{LOG_NAME, append_event};
use crate::locator::{Hit, RepoGuardContext, canonicalize_loose, resolve_filesystem_target};
use crate::manifest::{ATTESTATION_LOCK_GROUP, HOLDOUT_LOCK_GROUP, MANIFEST_GROUP, manifest_grown};
use crate::records::{
    check_additions, check_ticket_ready_edit, is_local_ticket_path, parse_patch_sections,
    patch_after, written_from_tool,
};
use crate::rules::{make_verdict, strictest};
use crate::session::session_message_for;

pub const PROTOCOL_VERSION: u32 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookEvent {
    PreToolUse,
    PostToolUse,
    SessionStart,
    SubagentStart,
    Stop,
}

impl HookEvent {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PreToolUse => "PreToolUse",
            Self::PostToolUse => "PostToolUse",
            Self::SessionStart => "SessionStart",
            Self::SubagentStart => "SubagentStart",
            Self::Stop => "Stop",
        }
    }

    #[must_use]
    pub fn from_cli_arg(arg: &str) -> Option<Self> {
        match arg {
            "pre-tool" | "PreToolUse" => Some(Self::PreToolUse),
            "post-tool" | "PostToolUse" => Some(Self::PostToolUse),
            "session-start" | "SessionStart" => Some(Self::SessionStart),
            "subagent-start" | "SubagentStart" => Some(Self::SubagentStart),
            "stop" | "Stop" => Some(Self::Stop),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeFormat {
    Auto,
    Claude,
    Antigravity,
    Codex,
    Grok,
    Pi,
    OpenCode,
    V2,
}

impl RuntimeFormat {
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "auto" => Some(Self::Auto),
            "claude" => Some(Self::Claude),
            "antigravity" => Some(Self::Antigravity),
            "codex" => Some(Self::Codex),
            "grok" => Some(Self::Grok),
            "pi" => Some(Self::Pi),
            "opencode" => Some(Self::OpenCode),
            "v2" => Some(Self::V2),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Ask,
    Deny,
}

impl Decision {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Ask => "ask",
            Self::Deny => "deny",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    pub decision: Decision,
    pub rule: String,
    pub message: String,
    pub next_step: Option<String>,
}

impl Verdict {
    #[must_use]
    pub fn new(
        decision: Decision,
        rule: impl Into<String>,
        message: impl Into<String>,
        next_step: Option<String>,
    ) -> Self {
        Self {
            decision,
            rule: rule.into(),
            message: message.into(),
            next_step,
        }
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        let next_step = match &self.next_step {
            Some(step) => JsonValue::Str(step.clone()),
            None => JsonValue::Null,
        };
        JsonValue::Object(vec![
            (
                String::from("protocol"),
                JsonValue::U64(u64::from(PROTOCOL_VERSION)),
            ),
            (
                String::from("decision"),
                JsonValue::Str(String::from(self.decision.as_str())),
            ),
            (String::from("rule"), JsonValue::Str(self.rule.clone())),
            (
                String::from("message"),
                JsonValue::Str(self.message.clone()),
            ),
            (String::from("next_step"), next_step),
        ])
        .to_json()
    }
}

#[must_use]
pub fn self_check() -> bool {
    let sample = Verdict::new(
        Decision::Deny,
        "self-check",
        "protocol v2 ready",
        Some(String::from("proceed")),
    );
    let rendered = sample.to_json();
    PROTOCOL_VERSION == 2
        && rendered.contains("\"protocol\":2")
        && rendered.contains("\"decision\":\"deny\"")
        && HookEvent::PreToolUse.as_str() == "PreToolUse"
}

fn is_antigravity_payload(payload: &JsonValue) -> bool {
    payload.get("toolCall").is_some() || payload.get("hookEventName").is_some()
}

fn resolve_format(requested: RuntimeFormat, payload: &JsonValue) -> RuntimeFormat {
    match requested {
        RuntimeFormat::Auto => {
            if is_antigravity_payload(payload) {
                RuntimeFormat::Antigravity
            } else {
                RuntimeFormat::Claude
            }
        }
        other => other,
    }
}

fn rename_arg_key(key: &str) -> &str {
    match key {
        "CommandLine" => "command",
        "TargetFile" | "Path" | "filePath" | "path" => "file_path",
        "TargetNotebook" | "NotebookPath" | "notebookPath" | "target_notebook" => "notebook_path",
        "CodeContent" | "Content" => "content",
        "TargetContent" | "Target" | "oldString" | "oldText" => "old_string",
        "ReplacementContent" | "Replacement" | "newString" | "newText" => "new_string",
        "AllowMultiple" | "replaceAll" => "replace_all",
        "Append" => "append",
        "Action" => "action",
        "Input" => "input",
        other => other,
    }
}

fn normalize_args(args: &JsonValue, tool_name: &str) -> JsonValue {
    let Some(entries) = args.as_object() else {
        return args.clone();
    };
    let mut mapped: Vec<(String, JsonValue)> = Vec::new();
    let mut has_replace_all = false;
    for (k, v) in entries {
        let renamed = rename_arg_key(k);
        if renamed == "replace_all" {
            has_replace_all = true;
        }
        if matches!(k.as_str(), "ReplacementChunks" | "Edits" | "edits")
            && let Some(items) = v.as_array()
        {
            let chunks: Vec<JsonValue> = items
                .iter()
                .filter(|item| item.as_object().is_some())
                .map(|item| normalize_args(item, tool_name))
                .collect();
            mapped.push((String::from("edits"), JsonValue::Array(chunks)));
        } else {
            mapped.push((String::from(renamed), v.clone()));
        }
    }
    if tool_name == "edit_file" && !has_replace_all {
        mapped.push((String::from("replace_all"), JsonValue::Bool(true)));
    }
    JsonValue::Object(mapped)
}

fn map_tool_name(raw: &str, tool_input: &JsonValue) -> &'static str {
    if raw.eq_ignore_ascii_case("manage_task") {
        return "manage_task";
    }
    if raw.eq_ignore_ascii_case("hashline_edit") {
        return "hashline_edit";
    }
    if matches!(
        raw,
        "Edit"
            | "edit"
            | "edit_file"
            | "StrReplace"
            | "str_replace"
            | "search_replace"
            | "replace_file_content"
    ) && tool_input.get("edits").is_some()
    {
        return "MultiEdit";
    }
    match raw {
        "Bash" | "run_terminal_command" | "Shell" | "run_command" | "bash" | "shell" => "Bash",
        "Edit"
        | "search_replace"
        | "StrReplace"
        | "str_replace"
        | "replace_file_content"
        | "edit_file"
        | "edit" => "Edit",
        "Write" | "write" | "write_to_file" | "write_file" => "Write",
        "MultiEdit" | "multiedit" | "multi_edit" | "multi_replace_file_content" => "MultiEdit",
        "NotebookEdit" | "EditNotebook" | "notebook_edit" | "edit_notebook" => "NotebookEdit",
        "apply_patch" | "patch" => "apply_patch",
        _ => "",
    }
}

fn extract_root_with(
    payload: &JsonValue,
    fallback_cwd: &Path,
    project_dir: Option<&str>,
) -> PathBuf {
    if let Some(call) = payload.get("toolCall")
        && let Some(own) = call
            .get("args")
            .and_then(|a| a.get("Cwd"))
            .and_then(JsonValue::as_str)
        && !own.is_empty()
    {
        return PathBuf::from(own);
    }
    if let Some(cwd) = payload.get("cwd").and_then(JsonValue::as_str)
        && !cwd.is_empty()
    {
        return PathBuf::from(cwd);
    }
    if let Some(project) = project_dir.filter(|s| !s.is_empty()) {
        return PathBuf::from(project);
    }
    fallback_cwd.to_path_buf()
}

fn extract_root(payload: &JsonValue, fallback_cwd: &Path) -> PathBuf {
    extract_root_with(
        payload,
        fallback_cwd,
        env::var("CLAUDE_PROJECT_DIR").ok().as_deref(),
    )
}

fn plugin_root_from_opt(raw: Option<String>) -> Option<PathBuf> {
    raw.filter(|v| !v.is_empty()).map(PathBuf::from)
}

fn plugin_root_from_env() -> Option<PathBuf> {
    plugin_root_from_opt(env::var("RATCHET_PLUGIN_ROOT").ok())
        .or_else(|| plugin_root_from_opt(env::var("CLAUDE_PLUGIN_ROOT").ok()))
}

fn hit_verdict(hit: &Hit, extra: &str, override_rule: Option<&str>) -> Verdict {
    let detail = format!(
        "{} is in guard group '{}'. {}{extra}",
        hit.path, hit.group.name, hit.group.reason
    );
    let rule = override_rule.unwrap_or(if hit.group.name == ATTESTATION_LOCK_GROUP {
        "attestation-lock"
    } else if hit.group.name == HOLDOUT_LOCK_GROUP {
        "holdout-lock"
    } else if hit.group.is_locked() || hit.group.is_additive_locked() {
        "guard-path-locked"
    } else {
        "guard-path-default"
    });
    make_verdict(rule, &detail, &hit.group.source)
}

fn try_monotonic_verdict(
    reported: &str,
    after: Option<String>,
    hit: &Hit,
    ctx: &RepoGuardContext,
) -> Option<Verdict> {
    if matches!(
        hit.group.name.as_str(),
        ATTESTATION_LOCK_GROUP | HOLDOUT_LOCK_GROUP
    ) || ctx.lands_now(&hit.canonical)
    {
        return None;
    }
    let root = find_repo_root(&hit.canonical)?;
    let canon_root = crate::locator::canonicalize_loose(&root);
    let rel = hit
        .canonical
        .strip_prefix(&canon_root)
        .unwrap_or(&hit.canonical)
        .to_string_lossy()
        .into_owned();
    let kind = crate::monotonic::classify_monotonic_path(&rel)?;
    let Some(after_text) = after else {
        return Some(hit_verdict(
            hit,
            &format!(" Semantic check cannot read what this {reported} call would write."),
            None,
        ));
    };
    let Some(before) = merge_base_file(&root, &rel).and_then(|m| m.text) else {
        return Some(hit_verdict(
            hit,
            " Semantic check found no merge base with the default branch to compare against.",
            None,
        ));
    };
    Some(
        match crate::monotonic::check_monotonic_with_kind(kind, &before, &after_text) {
            Ok(summary) => Verdict::new(
                Decision::Allow,
                "monotonic-tighten",
                format!(
                    "[ratchet:monotonic-tighten] Auto-allowed strictly tightening edit on {rel}: {summary}"
                ),
                None,
            ),
            Err(why) => hit_verdict(
                hit,
                &format!(" Semantic check rejected loosening: {why}."),
                None,
            ),
        },
    )
}

fn evaluate_edit_hit(
    reported: &str,
    after: Option<String>,
    hit: &Hit,
    ctx: &RepoGuardContext,
) -> Option<Verdict> {
    if hit.group.name == MANIFEST_GROUP {
        let reason = match (after.as_deref(), ctx.checkout_manifest(&hit.canonical)) {
            (Some(text), Some((_, manifest))) => manifest_grown(&manifest, text),
            _ => Some(format!(
                "the guard cannot tell what this {reported} call would write"
            )),
        };
        if let Some(why) = reason {
            return Some(hit_verdict(
                hit,
                &format!(" This edit is not an addition: {why}."),
                None,
            ));
        }
        if ctx.lands_now(&hit.canonical) {
            return Some(hit_verdict(hit, "", Some("guard-path-default")));
        }
        return None;
    }
    if hit.group.is_locked() || !hit.group.is_additive() {
        return Some(
            try_monotonic_verdict(reported, after, hit, ctx)
                .unwrap_or_else(|| hit_verdict(hit, "", None)),
        );
    }
    let (Some(root), Some(after_text)) = (find_repo_root(&hit.canonical), after) else {
        return Some(hit_verdict(
            hit,
            &format!(
                " This edit is not an addition: the guard cannot tell what this {reported} call would write"
            ),
            None,
        ));
    };
    let canon_root = crate::locator::canonicalize_loose(&root);
    let rel = hit
        .canonical
        .strip_prefix(&canon_root)
        .unwrap_or(&hit.canonical)
        .to_string_lossy()
        .into_owned();
    let Some(before) = merge_base_file(&root, &rel) else {
        return Some(hit_verdict(
            hit,
            " This edit is not an addition: there is no merge base with the default branch to compare it with",
            None,
        ));
    };
    match check_additions(&rel, &before, Some(&after_text)) {
        Ok(()) => None,
        Err(why) => Some(hit_verdict(
            hit,
            &format!(" This edit is not an addition: {why}"),
            None,
        )),
    }
}

fn extract_patch_text(tool_input: &JsonValue) -> String {
    if let Some(raw) = tool_input.as_str() {
        return String::from(raw);
    }
    let chunks: Vec<&str> = tool_input
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(_, value)| value.as_str())
        .collect();
    chunks.join("\n")
}

fn check_ticket_on_edit(
    path: &Path,
    reported: &str,
    before: Option<&str>,
    after: Option<&str>,
    verdicts: &mut Vec<Verdict>,
) {
    let canonical = crate::locator::canonicalize_loose(path);
    if !is_local_ticket_path(path) && !is_local_ticket_path(&canonical) {
        return;
    }
    if let Some(after_text) = after {
        if let Some(detail) = check_ticket_ready_edit(path, before.unwrap_or(""), after_text) {
            verdicts.push(make_verdict("agent-ready-label", &detail, ""));
        }
    } else {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("ticket.md");
        verdicts.push(make_verdict(
            "ticket-edit-unreadable",
            &format!("{reported} on {name}"),
            "",
        ));
    }
}

fn check_apply_patch(
    tool_input: &JsonValue,
    cwd: &Path,
    ctx: &RepoGuardContext,
) -> Option<Verdict> {
    let text = extract_patch_text(tool_input);
    let sections = parse_patch_sections(&text);
    if sections.is_empty() {
        return Some(make_verdict(
            "unreadable-patch",
            "apply_patch input yielded no target file paths",
            "",
        ));
    }
    let mut verdicts = Vec::new();
    for section in &sections {
        let path = cwd.join(&section.path);
        let source_path = section
            .move_from
            .as_ref()
            .map_or_else(|| path.clone(), |from| cwd.join(from));
        let destructive =
            matches!(section.verb.as_str(), "Delete File" | "Move to") || section.moved;
        if let Some((rule, rel)) = ctx.is_acting_file(&path) {
            verdicts.push(make_verdict(rule, &rel, ""));
        }
        let source_existing = fs::read_to_string(&source_path).ok();
        let after_patch = patch_after(section, source_existing.as_deref());
        if section.verb != "Delete File" {
            let ticket_before = if section.move_from.is_some() {
                fs::read_to_string(&path).ok()
            } else {
                source_existing
            };
            check_ticket_on_edit(
                &path,
                "apply_patch",
                ticket_before.as_deref(),
                after_patch.as_deref(),
                &mut verdicts,
            );
        }
        let Some(hit) = ctx.classify(&path, destructive, None) else {
            continue;
        };
        if !(hit.group.is_locked()
            || hit.group.is_additive_locked()
            || ctx.lands_now(&hit.canonical))
        {
            continue;
        }
        if destructive {
            verdicts.push(hit_verdict(&hit, "", None));
            continue;
        }
        let existing_canon = fs::read_to_string(&hit.canonical).ok();
        let after = patch_after(section, existing_canon.as_deref());
        if let Some(v) = evaluate_edit_hit("apply_patch", after, &hit, ctx) {
            verdicts.push(v);
        }
    }
    strictest(verdicts)
}

fn resolved_target_paths(target_str: &str, cwd: &Path) -> Vec<PathBuf> {
    let mut paths = vec![cwd.join(target_str)];
    if target_str
        .as_bytes()
        .get(..5)
        .is_some_and(|b| b.eq_ignore_ascii_case(b"file:"))
        && let Some(uri_path) = resolve_filesystem_target(target_str)
    {
        paths.push(cwd.join(uri_path));
    }
    paths
}

fn evaluate_resolved_path(
    reported_name: &str,
    mapped: &str,
    path: &Path,
    tool_input: &JsonValue,
    ctx: &RepoGuardContext,
    verdicts: &mut Vec<Verdict>,
) {
    if let Some((rule, rel)) = ctx.is_acting_file(path) {
        verdicts.push(make_verdict(rule, &rel, ""));
    }
    let raw_existing = fs::read_to_string(path).ok();
    let after_raw = written_from_tool(mapped, tool_input, raw_existing.as_deref());
    check_ticket_on_edit(
        path,
        reported_name,
        raw_existing.as_deref(),
        after_raw.as_deref(),
        verdicts,
    );
    if let Some(hit) = ctx.classify(path, false, None)
        && (hit.group.is_locked()
            || hit.group.is_additive_locked()
            || ctx.lands_now(&hit.canonical))
    {
        let existing = fs::read_to_string(&hit.canonical).ok();
        let after = written_from_tool(mapped, tool_input, existing.as_deref());
        if let Some(v) = evaluate_edit_hit(reported_name, after, &hit, ctx) {
            verdicts.push(v);
        }
    }
}

fn evaluate_file_target(
    reported_name: &str,
    mapped: &str,
    target_str: &str,
    tool_input: &JsonValue,
    cwd: &Path,
    ctx: &RepoGuardContext,
    verdicts: &mut Vec<Verdict>,
) {
    for path in resolved_target_paths(target_str, cwd) {
        evaluate_resolved_path(reported_name, mapped, &path, tool_input, ctx, verdicts);
    }
}

fn push_multiedit_group(
    groups: &mut Vec<(PathBuf, Vec<JsonValue>)>,
    canon: PathBuf,
    chunk: Option<&JsonValue>,
) {
    if let Some((_, list)) = groups.iter_mut().find(|(p, _)| *p == canon) {
        list.extend(chunk.cloned());
    } else {
        let list = chunk.map_or_else(Vec::new, |c| vec![c.clone()]);
        groups.push((canon, list));
    }
}

fn evaluate_multiedit_targets(
    reported_name: &str,
    mapped: &str,
    path_key: &str,
    top_target: Option<&str>,
    tool_input: &JsonValue,
    cwd: &Path,
    ctx: &RepoGuardContext,
) -> Option<Verdict> {
    let Some(chunks) = tool_input.get("edits").and_then(JsonValue::as_array) else {
        let Some(target_str) = top_target else {
            return Some(make_verdict(
                "unreadable",
                &format!("{mapped} input has no {path_key}"),
                "",
            ));
        };
        let mut verdicts = Vec::new();
        evaluate_file_target(
            reported_name,
            mapped,
            target_str,
            tool_input,
            cwd,
            ctx,
            &mut verdicts,
        );
        return strictest(verdicts);
    };
    let mut groups: Vec<(PathBuf, Vec<JsonValue>)> = Vec::new();
    let mut missing_chunk_path = false;
    if let Some(t) = top_target {
        for raw_p in resolved_target_paths(t, cwd) {
            push_multiedit_group(&mut groups, canonicalize_loose(&raw_p), None);
        }
    }
    for chunk in chunks {
        let effective = chunk
            .get("file_path")
            .and_then(JsonValue::as_str)
            .filter(|s| !s.is_empty())
            .or(top_target);
        if let Some(target_str) = effective {
            for raw_p in resolved_target_paths(target_str, cwd) {
                push_multiedit_group(&mut groups, canonicalize_loose(&raw_p), Some(chunk));
            }
        } else {
            missing_chunk_path = true;
        }
    }
    if groups.is_empty() {
        return Some(make_verdict(
            "unreadable",
            &format!("{mapped} input has no {path_key}"),
            "",
        ));
    }
    let mut verdicts = Vec::new();
    if missing_chunk_path {
        verdicts.push(make_verdict(
            "unreadable",
            &format!("{mapped} edit chunk has no {path_key}"),
            "",
        ));
    }
    for (canon_path, group_chunks) in groups {
        let scoped = JsonValue::Object(vec![(
            String::from("edits"),
            JsonValue::Array(group_chunks),
        )]);
        evaluate_resolved_path(
            reported_name,
            mapped,
            &canon_path,
            &scoped,
            ctx,
            &mut verdicts,
        );
    }
    strictest(verdicts)
}

fn check_manage_task(
    tool_input: &JsonValue,
    cwd: &Path,
    plugin_root: Option<PathBuf>,
) -> Option<Verdict> {
    let Some(raw_action) = tool_input.get("action").and_then(JsonValue::as_str) else {
        return Some(make_verdict(
            "unreadable",
            "manage_task input has no Action",
            "",
        ));
    };
    let normalized = raw_action.trim().to_ascii_lowercase().replace('-', "_");
    if normalized != "send_input" {
        return None;
    }
    let Some(cmd) = tool_input.get("input").and_then(JsonValue::as_str) else {
        return Some(make_verdict(
            "unreadable",
            "manage_task send_input has no Input",
            "",
        ));
    };
    if is_trivial_noop(cmd) {
        return None;
    }
    let ctx = RepoGuardContext::new(cwd, plugin_root);
    strictest(check_bash(cmd, cwd, &ctx))
}

fn accepts_tool_input(name: &str, val: &JsonValue) -> bool {
    val.as_object().is_some() || (matches!(name, "apply_patch" | "patch") && val.as_str().is_some())
}

#[must_use]
pub fn evaluate_pre_tool(
    payload: &JsonValue,
    fallback_cwd: &Path,
    plugin_root: Option<PathBuf>,
) -> Option<Verdict> {
    if payload.as_object().is_none() {
        return Some(make_verdict(
            "unreadable",
            "the hook input is not a JSON object",
            "",
        ));
    }
    let (reported_name, tool_input, cwd) = if let Some(call) = payload.get("toolCall") {
        let Some(name) = call.get("name").and_then(JsonValue::as_str) else {
            return Some(make_verdict(
                "unreadable",
                "the hook input lacks tool_name, tool_input or cwd",
                "",
            ));
        };
        let Some(raw_args) = call.get("args").filter(|v| accepts_tool_input(name, v)) else {
            return Some(make_verdict(
                "unreadable",
                "the hook input lacks tool_name, tool_input or cwd",
                "",
            ));
        };
        let eff_cwd = extract_root(payload, fallback_cwd);
        (name, normalize_args(raw_args, name), eff_cwd)
    } else {
        let Some(name) = payload.get("tool_name").and_then(JsonValue::as_str) else {
            return Some(make_verdict(
                "unreadable",
                "the hook input lacks tool_name, tool_input or cwd",
                "",
            ));
        };
        let (Some(raw_input), Some(cwd_str)) = (
            payload
                .get("tool_input")
                .filter(|v| accepts_tool_input(name, v)),
            payload.get("cwd").and_then(JsonValue::as_str),
        ) else {
            return Some(make_verdict(
                "unreadable",
                "the hook input lacks tool_name, tool_input or cwd",
                "",
            ));
        };
        (
            name,
            normalize_args(raw_input, name),
            PathBuf::from(cwd_str),
        )
    };

    let mapped = map_tool_name(reported_name, &tool_input);
    if mapped.is_empty() {
        return None;
    }
    if mapped == "manage_task" {
        return check_manage_task(&tool_input, &cwd, plugin_root);
    }
    if mapped == "Bash" {
        let Some(cmd) = tool_input.get("command").and_then(JsonValue::as_str) else {
            return Some(make_verdict("unreadable", "Bash input has no command", ""));
        };
        if is_trivial_noop(cmd) {
            return None;
        }
        let ctx = RepoGuardContext::new(&cwd, plugin_root);
        return strictest(check_bash(cmd, &cwd, &ctx));
    }
    let ctx = RepoGuardContext::new(&cwd, plugin_root);
    if mapped == "apply_patch" {
        return check_apply_patch(&tool_input, &cwd, &ctx);
    }
    let path_key = if mapped == "NotebookEdit" {
        "notebook_path"
    } else {
        "file_path"
    };
    let target = tool_input
        .get(path_key)
        .or_else(|| tool_input.get("file_path"))
        .or_else(|| tool_input.get("notebook_path"))
        .or_else(|| tool_input.get("target_notebook"))
        .and_then(JsonValue::as_str)
        .filter(|s| !s.is_empty());
    if mapped == "MultiEdit" {
        return evaluate_multiedit_targets(
            reported_name,
            mapped,
            path_key,
            target,
            &tool_input,
            &cwd,
            &ctx,
        );
    }
    let Some(target_str) = target else {
        return Some(make_verdict(
            "unreadable",
            &format!("{mapped} input has no {path_key}"),
            "",
        ));
    };
    let mut verdicts = Vec::new();
    evaluate_file_target(
        reported_name,
        mapped,
        target_str,
        &tool_input,
        &cwd,
        &ctx,
        &mut verdicts,
    );
    strictest(verdicts)
}

fn render_pre_tool(verdict: Option<&Verdict>, format: RuntimeFormat) -> String {
    match format {
        RuntimeFormat::V2 => match verdict {
            Some(v) => v.to_json(),
            None => Verdict::new(Decision::Allow, "ok", "allowed", None).to_json(),
        },
        RuntimeFormat::Antigravity => match verdict {
            None => String::from("{\"decision\":\"ask\"}"),
            Some(v) => {
                let decision = match v.decision {
                    Decision::Deny => "deny",
                    Decision::Ask => "force_ask",
                    Decision::Allow => "ask",
                };
                JsonValue::Object(vec![
                    (
                        String::from("decision"),
                        JsonValue::Str(String::from(decision)),
                    ),
                    (String::from("reason"), JsonValue::Str(v.message.clone())),
                ])
                .to_json()
            }
        },
        RuntimeFormat::Claude
        | RuntimeFormat::Codex
        | RuntimeFormat::Grok
        | RuntimeFormat::Pi
        | RuntimeFormat::OpenCode
        | RuntimeFormat::Auto => match verdict {
            None => String::new(),
            Some(v) => {
                let decision = match v.decision {
                    Decision::Deny => "deny",
                    Decision::Ask => "ask",
                    Decision::Allow => "allow",
                };
                let inner = JsonValue::Object(vec![
                    (
                        String::from("hookEventName"),
                        JsonValue::Str(String::from("PreToolUse")),
                    ),
                    (
                        String::from("permissionDecision"),
                        JsonValue::Str(String::from(decision)),
                    ),
                    (
                        String::from("permissionDecisionReason"),
                        JsonValue::Str(v.message.clone()),
                    ),
                ]);
                JsonValue::Object(vec![(String::from("hookSpecificOutput"), inner)]).to_json()
            }
        },
    }
}

fn render_stop(reason: Option<String>, format: RuntimeFormat) -> String {
    match format {
        RuntimeFormat::V2 => match reason {
            Some(msg) => Verdict::new(
                Decision::Deny,
                "ci-watch",
                msg,
                Some(String::from("gh run watch")),
            )
            .to_json(),
            None => Verdict::new(Decision::Allow, "ci-watch", "ok", None).to_json(),
        },
        RuntimeFormat::Antigravity => match reason {
            Some(msg) => JsonValue::Object(vec![
                (
                    String::from("decision"),
                    JsonValue::Str(String::from("continue")),
                ),
                (String::from("reason"), JsonValue::Str(msg)),
            ])
            .to_json(),
            None => String::from("{}"),
        },
        _ => match reason {
            Some(msg) => JsonValue::Object(vec![
                (
                    String::from("decision"),
                    JsonValue::Str(String::from("block")),
                ),
                (String::from("reason"), JsonValue::Str(msg)),
            ])
            .to_json(),
            None => String::new(),
        },
    }
}

#[must_use]
pub fn run_hook(
    event: HookEvent,
    stdin_text: &str,
    format: RuntimeFormat,
    fallback_cwd: &Path,
) -> String {
    let parsed = parse_json(stdin_text);
    let effective_format = match &parsed {
        Ok(val) => resolve_format(format, val),
        Err(_) => match format {
            RuntimeFormat::Auto => {
                if stdin_text.contains("\"toolCall\"") || stdin_text.contains("\"hookEventName\"") {
                    RuntimeFormat::Antigravity
                } else {
                    RuntimeFormat::Claude
                }
            }
            other => other,
        },
    };
    let plugin_root = plugin_root_from_env();
    match event {
        HookEvent::PreToolUse => {
            let verdict = match &parsed {
                Ok(val) => evaluate_pre_tool(val, fallback_cwd, plugin_root),
                Err(err) => Some(make_verdict("unreadable", &err.to_string(), "")),
            };
            let log_cwd = parsed.as_ref().map_or_else(
                |_| fallback_cwd.to_path_buf(),
                |val| extract_root(val, fallback_cwd),
            );
            let repo_root = find_repo_root(&log_cwd);
            let shadow_mode = verdict.as_ref().is_some_and(|v| {
                matches!(v.decision, Decision::Deny | Decision::Ask)
                    && repo_root
                        .as_deref()
                        .is_some_and(ratchet_core::shadow::is_shadow_mode_enabled)
            });
            if let Some(ref v) = verdict {
                let tool_name = parsed.as_ref().ok().and_then(|val| {
                    val.get("toolCall")
                        .and_then(|c| c.get("name"))
                        .or_else(|| val.get("tool_name"))
                        .and_then(JsonValue::as_str)
                });
                if let Some(dirs) = repo_root.as_deref().and_then(git_dirs) {
                    let branch =
                        read_head(&dirs.git_dir).and_then(|h| h.branch().map(String::from));
                    let logged_decision = if shadow_mode {
                        "shadow-warn"
                    } else {
                        v.decision.as_str()
                    };
                    let _ = append_event(
                        &dirs.common_dir.join(LOG_NAME),
                        logged_decision,
                        tool_name,
                        &v.rule,
                        &v.message,
                        branch.as_deref(),
                    );
                }
            }
            if shadow_mode {
                let shadow_verdict = verdict.as_ref().map(|v| {
                    Verdict::new(
                        Decision::Allow,
                        format!("shadow:{}", v.rule),
                        format!("[ratchet:shadow-warn] {}", v.message),
                        v.next_step.clone(),
                    )
                });
                let emitted = (effective_format == RuntimeFormat::V2)
                    .then_some(shadow_verdict)
                    .flatten();
                render_pre_tool(emitted.as_ref(), effective_format)
            } else {
                render_pre_tool(verdict.as_ref(), effective_format)
            }
        }
        HookEvent::PostToolUse => {
            if let Ok(val) = &parsed {
                let cwd = extract_root(val, fallback_cwd);
                handle_post_tool(val, &cwd);
            }
            match effective_format {
                RuntimeFormat::V2 => {
                    Verdict::new(Decision::Allow, "post-tool", "ok", None).to_json()
                }
                RuntimeFormat::Antigravity => String::from("{}"),
                _ => String::new(),
            }
        }
        HookEvent::Stop => {
            let reason = parsed.ok().and_then(|val| {
                let cwd = extract_root(&val, fallback_cwd);
                handle_stop(&val, &cwd)
            });
            render_stop(reason, effective_format)
        }
        HookEvent::SessionStart | HookEvent::SubagentStart => {
            let cwd = parsed.as_ref().map_or_else(
                |_| fallback_cwd.to_path_buf(),
                |v| extract_root(v, fallback_cwd),
            );
            let subagent = matches!(event, HookEvent::SubagentStart);
            let skip_readonly = subagent
                && parsed
                    .as_ref()
                    .is_ok_and(crate::session::is_readonly_subagent_payload);
            let banner = if skip_readonly {
                None
            } else {
                session_message_for(&cwd, plugin_root.as_deref(), subagent)
            };
            match effective_format {
                RuntimeFormat::V2 => Verdict::new(
                    Decision::Allow,
                    event.as_str(),
                    banner.unwrap_or_default(),
                    None,
                )
                .to_json(),
                RuntimeFormat::Antigravity => match banner {
                    Some(text) => JsonValue::Object(vec![(
                        String::from("injectSteps"),
                        JsonValue::Array(vec![JsonValue::Object(vec![(
                            String::from("systemMessage"),
                            JsonValue::Object(vec![(
                                String::from("systemMessage"),
                                JsonValue::Str(text),
                            )]),
                        )])]),
                    )])
                    .to_json(),
                    None => String::new(),
                },
                _ => match (event, banner) {
                    (HookEvent::SubagentStart, Some(text)) => JsonValue::Object(vec![(
                        String::from("hookSpecificOutput"),
                        JsonValue::Object(vec![
                            (
                                String::from("hookEventName"),
                                JsonValue::Str(String::from("SubagentStart")),
                            ),
                            (String::from("additionalContext"), JsonValue::Str(text)),
                        ]),
                    )])
                    .to_json(),
                    (_, Some(text)) => text,
                    (_, None) => String::new(),
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::{
        Decision, HookEvent, PROTOCOL_VERSION, RuntimeFormat, Verdict, extract_root_with,
        normalize_args, plugin_root_from_opt, render_pre_tool, render_stop, run_hook, self_check,
    };

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "ratchet-guards-lib-{label}-{}-{id}",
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

    fn adopted_repo(label: &str) -> (PathBuf, PathBuf) {
        let base = temp_dir(label);
        let repo = base.join("repo");
        let _ = fs::create_dir_all(&repo);
        run_git(&repo, &["init", "-q", "-b", "main"]);
        let manifest = r#"
[[group]]
name = "ratchets"
reason = "Thresholds only rise."
paths = ["quality/**"]

[[group]]
name = "records"
reason = "Records are additive."
edit = "append"
paths = ["GLOSSARY.md", "docs/adr/**"]

[[group]]
name = "test-contracts"
reason = "Contracts are additive."
edit = "append"
paths = ["tests/contracts/**", "tests/ground-truth/**"]
"#;
        let _ = fs::create_dir_all(repo.join("guards"));
        let _ = fs::write(repo.join("guards/manifest.toml"), manifest);
        let _ = fs::create_dir_all(repo.join("quality"));
        let _ = fs::write(repo.join("quality/thresholds.toml"), "min = 100\n");
        let _ = fs::write(
            repo.join("GLOSSARY.md"),
            "# Glossary\n\n## Core\n\n**Client**:\nA buyer.\n",
        );
        let _ = fs::create_dir_all(repo.join("tests/contracts"));
        let _ = fs::write(repo.join("tests/contracts/api.test"), "test_one()\n");
        let _ = fs::create_dir_all(repo.join("tests/ground-truth"));
        let _ = fs::write(repo.join("tests/ground-truth/vectors.json"), "{}\n");
        let _ = fs::write(repo.join("AGENTS.md"), "Follow ratchet:method\n");
        let _ = fs::create_dir_all(repo.join("docs/process"));
        let _ = fs::write(repo.join("docs/process/binding.md"), "# Binding\n");
        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "-q", "-m", "init"]);
        (base, repo)
    }

    #[test]
    fn hook_events_formats_and_decisions_serialize_canonically() {
        let events = [
            (HookEvent::PreToolUse, "PreToolUse", "pre-tool"),
            (HookEvent::PostToolUse, "PostToolUse", "post-tool"),
            (HookEvent::SessionStart, "SessionStart", "session-start"),
            (HookEvent::SubagentStart, "SubagentStart", "subagent-start"),
            (HookEvent::Stop, "Stop", "stop"),
        ];
        for (event, expected, cli) in events {
            assert_eq!(event.as_str(), expected);
            assert_eq!(HookEvent::from_cli_arg(cli), Some(event));
            assert_eq!(HookEvent::from_cli_arg(expected), Some(event));
        }
        assert_eq!(HookEvent::from_cli_arg("bad"), None);

        for (raw, expected) in [
            ("auto", RuntimeFormat::Auto),
            ("claude", RuntimeFormat::Claude),
            ("antigravity", RuntimeFormat::Antigravity),
            ("codex", RuntimeFormat::Codex),
            ("grok", RuntimeFormat::Grok),
            ("pi", RuntimeFormat::Pi),
            ("opencode", RuntimeFormat::OpenCode),
            ("v2", RuntimeFormat::V2),
        ] {
            assert_eq!(RuntimeFormat::parse(raw), Some(expected));
        }
        assert_eq!(RuntimeFormat::parse("bad"), None);

        for (decision, expected) in [
            (Decision::Allow, "allow"),
            (Decision::Ask, "ask"),
            (Decision::Deny, "deny"),
        ] {
            assert_eq!(decision.as_str(), expected);
        }
        assert_eq!(PROTOCOL_VERSION, 2);
        assert!(self_check());

        let allow_v = Verdict::new(Decision::Allow, "ok", "allowed", None);
        assert!(render_pre_tool(Some(&allow_v), RuntimeFormat::Antigravity).contains("\"ask\""));
        assert!(render_pre_tool(Some(&allow_v), RuntimeFormat::Claude).contains("\"allow\""));
    }

    #[test]
    fn end_to_end_hook_dispatch_across_events_and_formats() {
        let (base, repo) = adopted_repo("e2e");
        let cwd_str = repo.to_string_lossy();

        let echo = format!(
            "{{\"tool_name\":\"Bash\",\"tool_input\":{{\"command\":\"echo hi\"}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert_eq!(
            run_hook(HookEvent::PreToolUse, &echo, RuntimeFormat::Auto, &repo),
            ""
        );
        assert!(
            run_hook(HookEvent::PreToolUse, &echo, RuntimeFormat::V2, &repo)
                .contains("\"decision\":\"allow\"")
        );

        let bash_deny = format!(
            "{{\"tool_name\":\"Bash\",\"tool_input\":{{\"command\":\"git commit --no-verify -m x\"}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert!(
            run_hook(
                HookEvent::PreToolUse,
                &bash_deny,
                RuntimeFormat::Claude,
                &repo
            )
            .contains("\"permissionDecision\":\"deny\"")
        );

        let guard_edit = format!(
            "{{\"tool_name\":\"Edit\",\"tool_input\":{{\"file_path\":\"quality/thresholds.toml\",\"old_string\":\"100\",\"new_string\":\"90\"}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert!(
            run_hook(
                HookEvent::PreToolUse,
                &guard_edit,
                RuntimeFormat::Claude,
                &repo
            )
            .contains("\"permissionDecision\":\"deny\"")
        );

        let agy_edits = format!(
            "{{\"toolCall\":{{\"name\":\"edit_file\",\"args\":{{\"Path\":\"quality/thresholds.toml\",\"Edits\":[{{\"Target\":\"100\",\"Replacement\":\"90\"}}]}}}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert!(
            run_hook(
                HookEvent::PreToolUse,
                &agy_edits,
                RuntimeFormat::Auto,
                &repo
            )
            .contains("\"decision\":\"deny\"")
        );

        let agy_empty = format!(
            "{{\"toolCall\":{{\"name\":\"edit_file\",\"args\":{{\"Path\":\"src/app.py\",\"Edits\":[]}}}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert_eq!(
            run_hook(
                HookEvent::PreToolUse,
                &agy_empty,
                RuntimeFormat::Auto,
                &repo
            ),
            "{\"decision\":\"ask\"}"
        );

        let patch_deny = format!(
            "{{\"tool_name\":\"apply_patch\",\"tool_input\":{{\"patch\":\"*** Begin Patch\\n*** Update File: quality/thresholds.toml\\n@@\\n-min = 100\\n+min = 50\\n*** End Patch\"}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert!(
            run_hook(
                HookEvent::PreToolUse,
                &patch_deny,
                RuntimeFormat::Codex,
                &repo
            )
            .contains("\"permissionDecision\":\"deny\"")
        );

        let patch_del = format!(
            "{{\"tool_name\":\"apply_patch\",\"tool_input\":{{\"patch\":\"*** Begin Patch\\n*** Delete File: quality/thresholds.toml\\n*** End Patch\"}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert!(
            run_hook(
                HookEvent::PreToolUse,
                &patch_del,
                RuntimeFormat::Codex,
                &repo
            )
            .contains("\"permissionDecision\":\"deny\"")
        );

        let patch_ok = format!(
            "{{\"tool_name\":\"apply_patch\",\"tool_input\":{{\"patch\":\"*** Begin Patch\\n*** Update File: src/app.py\\n@@\\n-a\\n+b\\n*** End Patch\"}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert_eq!(
            run_hook(
                HookEvent::PreToolUse,
                &patch_ok,
                RuntimeFormat::Codex,
                &repo
            ),
            ""
        );

        let glossary_ok = format!(
            "{{\"tool_name\":\"Edit\",\"tool_input\":{{\"file_path\":\"GLOSSARY.md\",\"old_string\":\"A buyer.\",\"new_string\":\"A buyer.\\n\\n**Order**:\\nA purchase.\"}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert_eq!(
            run_hook(
                HookEvent::PreToolUse,
                &glossary_ok,
                RuntimeFormat::Claude,
                &repo
            ),
            ""
        );

        let glossary_bad = format!(
            "{{\"tool_name\":\"Edit\",\"tool_input\":{{\"file_path\":\"GLOSSARY.md\",\"old_string\":\"A buyer.\",\"new_string\":\"A shopper.\"}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert!(
            run_hook(
                HookEvent::PreToolUse,
                &glossary_bad,
                RuntimeFormat::Claude,
                &repo
            )
            .contains("\"permissionDecision\":\"deny\"")
        );

        let contract_ok = format!(
            "{{\"tool_name\":\"Edit\",\"tool_input\":{{\"file_path\":\"tests/contracts/api.test\",\"old_string\":\"test_one()\",\"new_string\":\"test_one()\\ntest_two()\"}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert_eq!(
            run_hook(
                HookEvent::PreToolUse,
                &contract_ok,
                RuntimeFormat::Claude,
                &repo
            ),
            ""
        );

        let contract_bad = format!(
            "{{\"tool_name\":\"Edit\",\"tool_input\":{{\"file_path\":\"tests/contracts/api.test\",\"old_string\":\"test_one()\",\"new_string\":\"changed()\"}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert!(
            run_hook(
                HookEvent::PreToolUse,
                &contract_bad,
                RuntimeFormat::Claude,
                &repo
            )
            .contains("\"permissionDecision\":\"deny\"")
        );

        let gt_bad = format!(
            "{{\"tool_name\":\"Write\",\"tool_input\":{{\"file_path\":\"tests/ground-truth/vectors.json\",\"content\":\"{{}}\"}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert!(
            run_hook(HookEvent::PreToolUse, &gt_bad, RuntimeFormat::Claude, &repo)
                .contains("\"permissionDecision\":\"deny\"")
        );

        let manifest_bad = format!(
            "{{\"tool_name\":\"Write\",\"tool_input\":{{\"file_path\":\"guards/manifest.toml\",\"content\":\"bad\"}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert!(
            run_hook(
                HookEvent::PreToolUse,
                &manifest_bad,
                RuntimeFormat::Claude,
                &repo
            )
            .contains("\"permissionDecision\":\"deny\"")
        );

        let nb_no_path =
            format!("{{\"tool_name\":\"NotebookEdit\",\"tool_input\":{{}},\"cwd\":\"{cwd_str}\"}}");
        assert!(
            run_hook(
                HookEvent::PreToolUse,
                &nb_no_path,
                RuntimeFormat::Claude,
                &repo
            )
            .contains("\"permissionDecision\":\"ask\"")
        );

        let bash_no_cmd =
            format!("{{\"tool_name\":\"Bash\",\"tool_input\":{{}},\"cwd\":\"{cwd_str}\"}}");
        assert!(
            run_hook(
                HookEvent::PreToolUse,
                &bash_no_cmd,
                RuntimeFormat::Claude,
                &repo
            )
            .contains("\"permissionDecision\":\"ask\"")
        );

        let unknown_tool = format!(
            "{{\"tool_name\":\"Read\",\"tool_input\":{{\"file_path\":\"a\"}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert_eq!(
            run_hook(
                HookEvent::PreToolUse,
                &unknown_tool,
                RuntimeFormat::Claude,
                &repo
            ),
            ""
        );

        assert!(
            run_hook(HookEvent::PreToolUse, "[]", RuntimeFormat::Claude, &repo)
                .contains("\"permissionDecision\":\"ask\"")
        );
        assert!(
            run_hook(HookEvent::PreToolUse, "{bad", RuntimeFormat::Auto, &repo)
                .contains("\"permissionDecision\":\"ask\"")
        );
        assert!(
            run_hook(
                HookEvent::PreToolUse,
                "{\"toolCall\":bad",
                RuntimeFormat::Auto,
                &repo
            )
            .contains("\"decision\":\"force_ask\"")
        );
        assert!(
            run_hook(
                HookEvent::PreToolUse,
                "{\"toolCall\":{}}",
                RuntimeFormat::Auto,
                &repo
            )
            .contains("\"decision\":\"force_ask\"")
        );
        assert!(
            run_hook(
                HookEvent::PreToolUse,
                "{\"toolCall\":{\"name\":\"edit_file\"}}",
                RuntimeFormat::Auto,
                &repo
            )
            .contains("\"decision\":\"force_ask\"")
        );
        assert!(
            run_hook(HookEvent::PreToolUse, "{}", RuntimeFormat::Claude, &repo)
                .contains("\"permissionDecision\":\"ask\"")
        );

        assert_eq!(
            run_hook(HookEvent::PostToolUse, &echo, RuntimeFormat::Claude, &repo),
            ""
        );
        assert_eq!(
            run_hook(
                HookEvent::PostToolUse,
                &echo,
                RuntimeFormat::Antigravity,
                &repo
            ),
            "{}"
        );
        assert!(
            run_hook(HookEvent::PostToolUse, &echo, RuntimeFormat::V2, &repo)
                .contains("\"decision\":\"allow\"")
        );

        assert_eq!(
            run_hook(HookEvent::Stop, "{}", RuntimeFormat::Claude, &repo),
            ""
        );
        assert_eq!(
            run_hook(HookEvent::Stop, "{}", RuntimeFormat::Antigravity, &repo),
            "{}"
        );
        assert!(
            run_hook(HookEvent::Stop, "{}", RuntimeFormat::V2, &repo)
                .contains("\"decision\":\"allow\"")
        );

        let session_in = format!("{{\"cwd\":\"{cwd_str}\"}}");
        assert!(
            run_hook(
                HookEvent::SessionStart,
                &session_in,
                RuntimeFormat::Claude,
                &repo
            )
            .starts_with("Ratchet Method:")
        );
        assert!(
            run_hook(
                HookEvent::SessionStart,
                &session_in,
                RuntimeFormat::Antigravity,
                &repo
            )
            .contains("injectSteps")
        );
        assert!(
            run_hook(
                HookEvent::SessionStart,
                &session_in,
                RuntimeFormat::V2,
                &repo
            )
            .contains("Ratchet Method:")
        );
        assert!(
            run_hook(
                HookEvent::SubagentStart,
                &session_in,
                RuntimeFormat::Claude,
                &repo
            )
            .contains("additionalContext")
        );
        assert_eq!(
            run_hook(
                HookEvent::SessionStart,
                "{\"cwd\":\"/\"}",
                RuntimeFormat::Claude,
                Path::new("/")
            ),
            ""
        );
        assert_eq!(
            run_hook(
                HookEvent::SessionStart,
                "{\"cwd\":\"/\"}",
                RuntimeFormat::Antigravity,
                Path::new("/")
            ),
            ""
        );
        assert!(
            run_hook(
                HookEvent::SessionStart,
                "{bad",
                RuntimeFormat::Claude,
                &repo
            )
            .starts_with("Ratchet Method:")
        );
        assert!(
            run_hook(HookEvent::PreToolUse, "{bad", RuntimeFormat::V2, &repo)
                .contains("\"decision\":\"ask\"")
        );

        let agy_cwd = format!(
            "{{\"toolCall\":{{\"name\":\"run_command\",\"args\":{{\"CommandLine\":\"echo hi\",\"Cwd\":\"{cwd_str}\"}}}},\"cwd\":\"/\"}}"
        );
        assert_eq!(
            run_hook(
                HookEvent::PreToolUse,
                &agy_cwd,
                RuntimeFormat::Auto,
                Path::new("/")
            ),
            "{\"decision\":\"ask\"}"
        );
        assert_eq!(
            extract_root_with(
                &ratchet_core::JsonValue::Null,
                Path::new("/a"),
                Some("/proj")
            ),
            PathBuf::from("/proj")
        );
        assert_eq!(plugin_root_from_opt(None), None);
        assert_eq!(plugin_root_from_opt(Some(String::new())), None);
        assert_eq!(
            plugin_root_from_opt(Some(String::from("/opt/r"))),
            Some(PathBuf::from("/opt/r"))
        );
        assert_eq!(
            normalize_args(&ratchet_core::JsonValue::Null, "edit_file"),
            ratchet_core::JsonValue::Null
        );
        let agy_allow_mult = format!(
            "{{\"toolCall\":{{\"name\":\"edit_file\",\"args\":{{\"Path\":\"src/app.py\",\"Target\":\"a\",\"Replacement\":\"b\",\"AllowMultiple\":false}}}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert_eq!(
            run_hook(
                HookEvent::PreToolUse,
                &agy_allow_mult,
                RuntimeFormat::Auto,
                &repo
            ),
            "{\"decision\":\"ask\"}"
        );
        let agy_write_append = format!(
            "{{\"toolCall\":{{\"name\":\"write_file\",\"args\":{{\"Path\":\"src/app.py\",\"Content\":\"x\",\"Append\":true}}}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert_eq!(
            run_hook(
                HookEvent::PreToolUse,
                &agy_write_append,
                RuntimeFormat::Auto,
                &repo
            ),
            "{\"decision\":\"ask\"}"
        );
        let agy_multi = format!(
            "{{\"toolCall\":{{\"name\":\"multi_replace_file_content\",\"args\":{{\"TargetFile\":\"src/app.py\",\"CodeContent\":\"x\",\"ReplacementChunks\":[]}}}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert_eq!(
            run_hook(
                HookEvent::PreToolUse,
                &agy_multi,
                RuntimeFormat::Auto,
                &repo
            ),
            "{\"decision\":\"ask\"}"
        );
        let patch_glossary_ok = format!(
            "{{\"tool_name\":\"apply_patch\",\"tool_input\":{{\"patch\":\"*** Begin Patch\\n*** Update File: GLOSSARY.md\\n@@\\n A buyer.\\n+\\n+**Order**:\\n+A purchase.\\n*** End Patch\"}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert_eq!(
            run_hook(
                HookEvent::PreToolUse,
                &patch_glossary_ok,
                RuntimeFormat::Codex,
                &repo
            ),
            ""
        );
        assert_eq!(
            run_hook(HookEvent::PostToolUse, "{bad", RuntimeFormat::Claude, &repo),
            ""
        );

        let edit_agents = format!(
            "{{\"tool_name\":\"Edit\",\"tool_input\":{{\"file_path\":\"AGENTS.md\",\"old_string\":\"x\",\"new_string\":\"y\"}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert!(
            run_hook(
                HookEvent::PreToolUse,
                &edit_agents,
                RuntimeFormat::Claude,
                &repo
            )
            .contains("\"permissionDecision\":\"ask\"")
        );

        let patch_wf = format!(
            "{{\"tool_name\":\"apply_patch\",\"tool_input\":{{\"patch\":\"*** Begin Patch\\n*** Add File: .github/workflows/ci.yml\\n+name: ci\\n*** End Patch\"}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert!(
            run_hook(
                HookEvent::PreToolUse,
                &patch_wf,
                RuntimeFormat::Claude,
                &repo
            )
            .contains("\"permissionDecision\":\"ask\"")
        );

        let glossary_unmatched = format!(
            "{{\"tool_name\":\"Edit\",\"tool_input\":{{\"file_path\":\"GLOSSARY.md\",\"old_string\":\"MISSING\",\"new_string\":\"x\"}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert!(
            run_hook(
                HookEvent::PreToolUse,
                &glossary_unmatched,
                RuntimeFormat::Claude,
                &repo
            )
            .contains("\"permissionDecision\":\"deny\"")
        );

        let manifest_unmatched = format!(
            "{{\"tool_name\":\"Edit\",\"tool_input\":{{\"file_path\":\"guards/manifest.toml\",\"old_string\":\"MISSING\",\"new_string\":\"x\"}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert!(
            run_hook(
                HookEvent::PreToolUse,
                &manifest_unmatched,
                RuntimeFormat::Claude,
                &repo
            )
            .contains("\"permissionDecision\":\"deny\"")
        );

        let manifest_add_main = format!(
            "{{\"tool_name\":\"Write\",\"tool_input\":{{\"file_path\":\"guards/manifest.toml\",\"append\":true,\"content\":\"\\n[[group]]\\nname = \\\"extra\\\"\\nreason = \\\"r\\\"\\npaths = [\\\"extra/**\\\"]\\n\"}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert!(
            run_hook(
                HookEvent::PreToolUse,
                &manifest_add_main,
                RuntimeFormat::Claude,
                &repo
            )
            .contains("guard-path-default")
        );

        run_git(&repo, &["switch", "-q", "-c", "feat/branch"]);
        assert_eq!(
            run_hook(
                HookEvent::PreToolUse,
                &manifest_add_main,
                RuntimeFormat::Claude,
                &repo
            ),
            ""
        );
        assert_eq!(
            run_hook(
                HookEvent::PreToolUse,
                &patch_deny,
                RuntimeFormat::Codex,
                &repo
            ),
            ""
        );

        assert!(
            render_stop(Some(String::from("pending")), RuntimeFormat::V2)
                .contains("\"decision\":\"deny\"")
        );
        assert!(
            render_stop(Some(String::from("pending")), RuntimeFormat::Antigravity)
                .contains("\"decision\":\"continue\"")
        );
        assert!(
            render_stop(Some(String::from("pending")), RuntimeFormat::Claude)
                .contains("\"decision\":\"block\"")
        );

        let _ = fs::create_dir_all(repo.join(".ratchet"));
        let _ = fs::write(
            repo.join(".ratchet/holdout-lock.json"),
            r#"{"version":1,"slug":"demo","active":true,"paths":["tests/acceptance/test_demo.py"]}"#,
        );
        let holdout_edit = format!(
            "{{\"tool_name\":\"Edit\",\"tool_input\":{{\"file_path\":\"tests/acceptance/test_demo.py\",\"old_string\":\"a\",\"new_string\":\"b\"}},\"cwd\":\"{cwd_str}\"}}"
        );
        let holdout_verdict = run_hook(
            HookEvent::PreToolUse,
            &holdout_edit,
            RuntimeFormat::Claude,
            &repo,
        );
        assert!(holdout_verdict.contains("[ratchet:holdout-lock]"));
        assert!(holdout_verdict.contains("/ratchet:dispute"));
        let lock_shell = format!(
            "{{\"tool_name\":\"Bash\",\"tool_input\":{{\"command\":\"echo x > .ratchet/holdout-lock.json\"}},\"cwd\":\"{cwd_str}\"}}"
        );
        let lock_verdict = run_hook(
            HookEvent::PreToolUse,
            &lock_shell,
            RuntimeFormat::Claude,
            &repo,
        );
        assert!(lock_verdict.contains("[ratchet:holdout-lock]"));
        let unlocked_edit = format!(
            "{{\"tool_name\":\"Edit\",\"tool_input\":{{\"file_path\":\"src/app.py\",\"old_string\":\"1\",\"new_string\":\"2\"}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert_eq!(
            run_hook(
                HookEvent::PreToolUse,
                &unlocked_edit,
                RuntimeFormat::Claude,
                &repo,
            ),
            ""
        );

        let att_home_path = crate::locator::home_dir()
            .join(".ratchet/attestations/demo/abc.sig.json")
            .to_string_lossy()
            .into_owned();
        let att_write = format!(
            "{{\"tool_name\":\"Write\",\"tool_input\":{{\"file_path\":\"{att_home_path}\",\"content\":\"forged\"}},\"cwd\":\"{cwd_str}\"}}"
        );
        let att_write_verdict = run_hook(
            HookEvent::PreToolUse,
            &att_write,
            RuntimeFormat::Claude,
            &repo,
        );
        assert!(att_write_verdict.contains("[ratchet:attestation-lock]"));

        let att_bash = format!(
            "{{\"tool_name\":\"Bash\",\"tool_input\":{{\"command\":\"echo forged > ~/.ratchet/attestations/reviewer.key\"}},\"cwd\":\"{cwd_str}\"}}"
        );
        let att_bash_verdict = run_hook(
            HookEvent::PreToolUse,
            &att_bash,
            RuntimeFormat::Claude,
            &repo,
        );
        assert!(att_bash_verdict.contains("[ratchet:attestation-lock]"));

        let att_read = format!(
            "{{\"tool_name\":\"Read\",\"tool_input\":{{\"file_path\":\"~/.ratchet/attestations/demo/abc.sig.json\"}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert_eq!(
            run_hook(
                HookEvent::PreToolUse,
                &att_read,
                RuntimeFormat::Claude,
                &repo,
            ),
            ""
        );

        let _ = fs::create_dir_all(repo.join(".scratch/feat-a/issues"));
        let _ = fs::write(
            repo.join(".scratch/feat-a/issues/001.md"),
            "# T1\n\nStatus: draft\n",
        );
        let ticket_edit = format!(
            "{{\"tool_name\":\"Edit\",\"tool_input\":{{\"file_path\":\".scratch/feat-a/issues/001.md\",\"old_string\":\"Status: draft\",\"new_string\":\"Status: ready-for-agent\"}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert!(
            run_hook(
                HookEvent::PreToolUse,
                &ticket_edit,
                RuntimeFormat::Claude,
                &repo,
            )
            .contains("[ratchet:agent-ready-label]")
        );
        let ticket_patch = format!(
            "{{\"tool_name\":\"apply_patch\",\"tool_input\":{{\"patch\":\"*** Begin Patch\\n*** Update File: .scratch/feat-a/issues/001.md\\n@@\\n-Status: draft\\n+Status: ready-for-agent\\n*** End Patch\\n\"}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert!(
            run_hook(
                HookEvent::PreToolUse,
                &ticket_patch,
                RuntimeFormat::Codex,
                &repo,
            )
            .contains("[ratchet:agent-ready-label]")
        );

        assert!(
            run_hook(HookEvent::PreToolUse, "{bad", RuntimeFormat::Claude, &base,)
                .contains("[ratchet:unreadable]")
        );

        let orphan_repo = base.join("orphan-repo");
        let _ = fs::create_dir_all(orphan_repo.join("guards"));
        let _ = fs::create_dir_all(orphan_repo.join("tests/contracts"));
        run_git(&orphan_repo, &["init", "-q", "-b", "main"]);
        let _ = fs::write(
            orphan_repo.join("guards/manifest.toml"),
            "[[group]]\nname = \"test-contracts\"\nreason = \"Additive.\"\nedit = \"append\"\npaths = [\"tests/contracts/**\"]\n",
        );
        let _ = fs::write(orphan_repo.join("tests/contracts/api.test"), "t1()\n");
        run_git(&orphan_repo, &["add", "."]);
        run_git(&orphan_repo, &["commit", "-q", "-m", "init"]);
        run_git(
            &orphan_repo,
            &["checkout", "-q", "--orphan", "unborn-branch"],
        );
        run_git(
            &orphan_repo,
            &["commit", "-q", "--allow-empty", "-m", "orphan"],
        );
        let orphan_cwd = orphan_repo.to_string_lossy().replace('\\', "\\\\");
        let orphan_write = format!(
            "{{\"tool_name\":\"Write\",\"tool_input\":{{\"file_path\":\"tests/contracts/api.test\",\"content\":\"t1()\\nt2()\\n\"}},\"cwd\":\"{orphan_cwd}\"}}"
        );
        let orphan_res = run_hook(
            HookEvent::PreToolUse,
            &orphan_write,
            RuntimeFormat::Claude,
            &orphan_repo,
        );
        assert!(orphan_res.contains("no merge base"));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn manage_task_notebook_keys_codex_patch_and_hashline_ticket_guards() {
        let (base, repo) = adopted_repo("r1-bypasses");
        let cwd_str = repo.to_string_lossy();

        let mt_deny = format!(
            "{{\"toolCall\":{{\"name\":\"manage_task\",\"args\":{{\"Action\":\"SEND_INPUT\",\"Input\":\"git push --force origin main\"}}}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert!(
            run_hook(HookEvent::PreToolUse, &mt_deny, RuntimeFormat::Auto, &repo)
                .contains("\"decision\":\"deny\"")
        );

        let mt_unclosed = format!(
            "{{\"toolCall\":{{\"name\":\"manage_task\",\"args\":{{\"Action\":\"send_input\",\"Input\":\"echo 'unclosed\"}}}},\"cwd\":\"{cwd_str}\"}}"
        );
        let mt_unclosed_out = run_hook(
            HookEvent::PreToolUse,
            &mt_unclosed,
            RuntimeFormat::Auto,
            &repo,
        );
        assert!(mt_unclosed_out.contains("\"decision\":\"deny\""));
        assert!(mt_unclosed_out.contains("[ratchet:shell-syntax]"));

        let mt_noop = format!(
            "{{\"toolCall\":{{\"name\":\"manage_task\",\"args\":{{\"Action\":\"send_input\",\"Input\":\"echo hi\"}}}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert_eq!(
            run_hook(HookEvent::PreToolUse, &mt_noop, RuntimeFormat::Auto, &repo),
            "{\"decision\":\"ask\"}"
        );

        let mt_status = format!(
            "{{\"toolCall\":{{\"name\":\"manage_task\",\"args\":{{\"Action\":\"status\",\"TaskId\":\"t1\"}}}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert_eq!(
            run_hook(
                HookEvent::PreToolUse,
                &mt_status,
                RuntimeFormat::Auto,
                &repo
            ),
            "{\"decision\":\"ask\"}"
        );

        let mt_no_action =
            format!("{{\"tool_name\":\"manage_task\",\"tool_input\":{{}},\"cwd\":\"{cwd_str}\"}}");
        assert!(
            run_hook(
                HookEvent::PreToolUse,
                &mt_no_action,
                RuntimeFormat::Claude,
                &repo
            )
            .contains("[ratchet:unreadable]")
        );
        let mt_no_input = format!(
            "{{\"tool_name\":\"manage_task\",\"tool_input\":{{\"action\":\"send_input\"}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert!(
            run_hook(
                HookEvent::PreToolUse,
                &mt_no_input,
                RuntimeFormat::Claude,
                &repo
            )
            .contains("[ratchet:unreadable]")
        );
        let missing_name = format!("{{\"tool_input\":{{}},\"cwd\":\"{cwd_str}\"}}");
        assert!(
            run_hook(
                HookEvent::PreToolUse,
                &missing_name,
                RuntimeFormat::Claude,
                &repo
            )
            .contains("[ratchet:unreadable]")
        );
        let missing_input = format!("{{\"tool_name\":\"Edit\",\"cwd\":\"{cwd_str}\"}}");
        assert!(
            run_hook(
                HookEvent::PreToolUse,
                &missing_input,
                RuntimeFormat::Claude,
                &repo
            )
            .contains("[ratchet:unreadable]")
        );

        let nb_target = format!(
            "{{\"toolCall\":{{\"name\":\"EditNotebook\",\"args\":{{\"TargetNotebook\":\"quality/nb.ipynb\"}}}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert!(
            run_hook(
                HookEvent::PreToolUse,
                &nb_target,
                RuntimeFormat::Auto,
                &repo
            )
            .contains("\"decision\":\"deny\"")
        );
        let nb_path = format!(
            "{{\"tool_name\":\"notebook_edit\",\"tool_input\":{{\"NotebookPath\":\"quality/nb.ipynb\"}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert!(
            run_hook(
                HookEvent::PreToolUse,
                &nb_path,
                RuntimeFormat::Claude,
                &repo
            )
            .contains("\"permissionDecision\":\"deny\"")
        );

        let raw_str_patch = format!(
            "{{\"tool_name\":\"apply_patch\",\"tool_input\":\"--- a/quality/thresholds.toml\\n+++ b/quality/thresholds.toml\\n@@ -1 +1 @@\\n-min = 100\\n+min = 50\\n\",\"cwd\":\"{cwd_str}\"}}"
        );
        assert!(
            run_hook(
                HookEvent::PreToolUse,
                &raw_str_patch,
                RuntimeFormat::Codex,
                &repo
            )
            .contains("\"permissionDecision\":\"deny\"")
        );

        let empty_targets_patch = format!(
            "{{\"tool_name\":\"apply_patch\",\"tool_input\":\"not a valid patch header\",\"cwd\":\"{cwd_str}\"}}"
        );
        let empty_patch_out = run_hook(
            HookEvent::PreToolUse,
            &empty_targets_patch,
            RuntimeFormat::Codex,
            &repo,
        );
        assert!(empty_patch_out.contains("\"permissionDecision\":\"deny\""));
        assert!(empty_patch_out.contains("[ratchet:unreadable-patch]"));

        let _ = fs::create_dir_all(repo.join(".scratch/feat-a/issues"));
        let _ = fs::write(
            repo.join(".scratch/feat-a/issues/001.md"),
            "# T1\n\nStatus: draft\n",
        );

        let move_ticket_patch = format!(
            "{{\"tool_name\":\"apply_patch\",\"tool_input\":\"*** Begin Patch\\n*** Update File: .scratch/feat-a/issues/001.md\\n*** Move to: .scratch/feat-a/issues/002.md\\n@@ -1,3 +1,3 @@\\n # T1\\n \\n-Status: draft\\n+Status: ready-for-agent\\n*** End Patch\\n\",\"cwd\":\"{cwd_str}\"}}"
        );
        assert!(
            run_hook(
                HookEvent::PreToolUse,
                &move_ticket_patch,
                RuntimeFormat::Codex,
                &repo
            )
            .contains("[ratchet:agent-ready-label]")
        );

        let hl_ticket_ready = format!(
            "{{\"tool_name\":\"hashline_edit\",\"tool_input\":{{\"path\":\".scratch/feat-a/issues/001.md\",\"start_line\":3,\"end_line\":3,\"content\":\"Status: ready-for-agent\"}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert!(
            run_hook(
                HookEvent::PreToolUse,
                &hl_ticket_ready,
                RuntimeFormat::Grok,
                &repo
            )
            .contains("[ratchet:agent-ready-label]")
        );

        let hl_ticket_opaque = format!(
            "{{\"tool_name\":\"hashline_edit\",\"tool_input\":{{\"path\":\".scratch/feat-a/issues/001.md\"}},\"cwd\":\"{cwd_str}\"}}"
        );
        let hl_opaque_out = run_hook(
            HookEvent::PreToolUse,
            &hl_ticket_opaque,
            RuntimeFormat::Grok,
            &repo,
        );
        assert!(hl_opaque_out.contains("\"permissionDecision\":\"deny\""));
        assert!(hl_opaque_out.contains("[ratchet:ticket-edit-unreadable]"));

        let pi_edit_chunks = format!(
            "{{\"tool_name\":\"Edit\",\"tool_input\":{{\"file_path\":\"GLOSSARY.md\",\"edits\":[{{\"oldText\":\"A buyer.\",\"newText\":\"A buyer.\\n\\n**Order**:\\nA purchase.\"}}]}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert_eq!(
            run_hook(
                HookEvent::PreToolUse,
                &pi_edit_chunks,
                RuntimeFormat::Pi,
                &repo
            ),
            ""
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn blocks_file_uri_writes_and_multiedit_per_chunk_paths() {
        let base = temp_dir("lib-fix-fwd-1");
        let repo = base.join("repo");
        let _ = fs::create_dir_all(repo.join("guards"));
        let _ = fs::create_dir_all(repo.join("src"));
        run_git(&repo, &["init", "-q", "-b", "main"]);
        let _ = fs::write(
            repo.join("guards/manifest.toml"),
            "[[group]]\nname = \"ratchets\"\nreason = \"Only rises.\"\npaths = [\"justfile\"]\n",
        );
        let _ = fs::write(repo.join("justfile"), "check:\n    true\n");
        let _ = fs::write(repo.join("src/a.rs"), "pub fn a() {}\n");
        let _ = fs::write(repo.join("src/b.rs"), "pub fn b() {}\n");
        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "-q", "-m", "init"]);
        run_git(&repo, &["checkout", "-q", "-b", "feat/x"]);

        let cwd_str = repo.to_string_lossy();

        for (file_path, expected_decision, expected_rule) in [
            (
                "file:/../.github/workflows/pwn.yml",
                "ask",
                "workflow-write",
            ),
            ("file:/../AGENTS.md", "ask", "instructions-write"),
            ("file:/../guards/manifest.toml", "deny", "guard-path-locked"),
        ] {
            let payload = format!(
                "{{\"tool_name\":\"Write\",\"tool_input\":{{\"file_path\":\"{file_path}\",\"content\":\"pwn\"}},\"cwd\":\"{cwd_str}\"}}"
            );
            let out = run_hook(
                HookEvent::PreToolUse,
                &payload,
                RuntimeFormat::Claude,
                &repo,
            );
            assert!(
                out.contains(&format!("\"permissionDecision\":\"{expected_decision}\""))
                    && out.contains(&format!("[ratchet:{expected_rule}]")),
                "expected {expected_decision} ({expected_rule}) for Write `{file_path}`, got `{out}`"
            );
        }

        let abs_file_uri = format!("file://{}", repo.join("guards/manifest.toml").display());
        let abs_uri_payload = format!(
            "{{\"tool_name\":\"Write\",\"tool_input\":{{\"file_path\":\"{abs_file_uri}\",\"content\":\"pwn\"}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert!(
            run_hook(
                HookEvent::PreToolUse,
                &abs_uri_payload,
                RuntimeFormat::Claude,
                &repo
            )
            .contains("\"permissionDecision\":\"deny\"")
        );

        let me_top_and_locked_chunk = format!(
            "{{\"tool_name\":\"MultiEdit\",\"tool_input\":{{\"file_path\":\"src/a.rs\",\"edits\":[{{\"file_path\":\"guards/manifest.toml\",\"old_string\":\"justfile\",\"new_string\":\"\"}}]}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert!(
            run_hook(
                HookEvent::PreToolUse,
                &me_top_and_locked_chunk,
                RuntimeFormat::Claude,
                &repo
            )
            .contains("\"permissionDecision\":\"deny\"")
        );

        let edit_with_locked_chunk = format!(
            "{{\"tool_name\":\"Edit\",\"tool_input\":{{\"file_path\":\"src/a.rs\",\"edits\":[{{\"file_path\":\"guards/manifest.toml\",\"old_string\":\"justfile\",\"new_string\":\"\"}}]}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert!(
            run_hook(
                HookEvent::PreToolUse,
                &edit_with_locked_chunk,
                RuntimeFormat::Claude,
                &repo
            )
            .contains("\"permissionDecision\":\"deny\"")
        );

        let me_no_top_with_locked = format!(
            "{{\"tool_name\":\"MultiEdit\",\"tool_input\":{{\"edits\":[{{\"file_path\":\"src/a.rs\",\"old_string\":\"a\",\"new_string\":\"b\"}},{{\"file_path\":\"guards/manifest.toml\",\"old_string\":\"justfile\",\"new_string\":\"\"}}]}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert!(
            run_hook(
                HookEvent::PreToolUse,
                &me_no_top_with_locked,
                RuntimeFormat::Claude,
                &repo
            )
            .contains("\"permissionDecision\":\"deny\"")
        );

        let me_no_top_all_unlocked = format!(
            "{{\"tool_name\":\"MultiEdit\",\"tool_input\":{{\"edits\":[{{\"file_path\":\"src/a.rs\",\"old_string\":\"a\",\"new_string\":\"b\"}},{{\"file_path\":\"src/b.rs\",\"old_string\":\"b\",\"new_string\":\"c\"}},{{\"file_path\":\"src/a.rs\",\"old_string\":\"b\",\"new_string\":\"d\"}}]}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert_eq!(
            run_hook(
                HookEvent::PreToolUse,
                &me_no_top_all_unlocked,
                RuntimeFormat::Claude,
                &repo
            ),
            ""
        );

        let me_no_top_empty = format!(
            "{{\"tool_name\":\"MultiEdit\",\"tool_input\":{{\"edits\":[]}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert!(
            run_hook(
                HookEvent::PreToolUse,
                &me_no_top_empty,
                RuntimeFormat::Claude,
                &repo
            )
            .contains("\"permissionDecision\":\"ask\"")
        );

        let me_no_top_mixed_missing = format!(
            "{{\"tool_name\":\"MultiEdit\",\"tool_input\":{{\"edits\":[{{\"old_string\":\"a\",\"new_string\":\"b\"}},{{\"file_path\":\"src/a.rs\",\"old_string\":\"a\",\"new_string\":\"b\"}}]}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert!(
            run_hook(
                HookEvent::PreToolUse,
                &me_no_top_mixed_missing,
                RuntimeFormat::Claude,
                &repo
            )
            .contains("\"permissionDecision\":\"ask\"")
        );

        let me_no_top_missing_plus_locked = format!(
            "{{\"tool_name\":\"MultiEdit\",\"tool_input\":{{\"edits\":[{{\"old_string\":\"a\",\"new_string\":\"b\"}},{{\"file_path\":\"guards/manifest.toml\",\"old_string\":\"justfile\",\"new_string\":\"\"}}]}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert!(
            run_hook(
                HookEvent::PreToolUse,
                &me_no_top_missing_plus_locked,
                RuntimeFormat::Claude,
                &repo
            )
            .contains("\"permissionDecision\":\"deny\"")
        );

        let me_no_edits_field = format!(
            "{{\"tool_name\":\"MultiEdit\",\"tool_input\":{{\"file_path\":\"src/a.rs\"}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert_eq!(
            run_hook(
                HookEvent::PreToolUse,
                &me_no_edits_field,
                RuntimeFormat::Claude,
                &repo
            ),
            ""
        );

        let me_no_edits_no_path =
            format!("{{\"tool_name\":\"MultiEdit\",\"tool_input\":{{}},\"cwd\":\"{cwd_str}\"}}");
        assert!(
            run_hook(
                HookEvent::PreToolUse,
                &me_no_edits_no_path,
                RuntimeFormat::Claude,
                &repo
            )
            .contains("\"permissionDecision\":\"ask\"")
        );

        let utf8_edit = format!(
            "{{\"tool_name\":\"Edit\",\"tool_input\":{{\"file_path\":\"src/über.rs\",\"old_string\":\"a\",\"new_string\":\"b\"}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert_eq!(
            run_hook(
                HookEvent::PreToolUse,
                &utf8_edit,
                RuntimeFormat::Claude,
                &repo
            ),
            ""
        );

        let ro_abs_uri = format!(
            "file://{}?mode=ro",
            repo.join("guards/manifest.toml").display()
        );
        let imm_rel_uri = "file:guards/manifest.toml?immutable=1";
        let pct_claude_uri = format!("file://{}/CLAU%44E.md?mode=ro", repo.display());
        for (tool, path, expected) in [
            (
                "Write",
                ro_abs_uri.as_str(),
                "\"permissionDecision\":\"deny\"",
            ),
            ("Edit", imm_rel_uri, "\"permissionDecision\":\"deny\""),
            (
                "NotebookEdit",
                imm_rel_uri,
                "\"permissionDecision\":\"deny\"",
            ),
            (
                "hashline_edit",
                ro_abs_uri.as_str(),
                "\"permissionDecision\":\"deny\"",
            ),
            (
                "Write",
                pct_claude_uri.as_str(),
                "[ratchet:instructions-write]",
            ),
        ] {
            let key = if tool == "NotebookEdit" {
                "notebook_path"
            } else {
                "file_path"
            };
            let payload = format!(
                "{{\"tool_name\":\"{tool}\",\"tool_input\":{{\"{key}\":\"{path}\",\"content\":\"pwn\"}},\"cwd\":\"{cwd_str}\"}}"
            );
            let out = run_hook(
                HookEvent::PreToolUse,
                &payload,
                RuntimeFormat::Claude,
                &repo,
            );
            assert!(
                out.contains(expected),
                "expected `{expected}` for {tool} on `{path}`, got `{out}`"
            );
        }

        let _ = fs::create_dir_all(repo.join(".scratch/feat-a/issues"));
        let _ = fs::write(
            repo.join(".scratch/feat-a/issues/T-1.md"),
            "# T1\n\nStatus: draft\n",
        );
        let split_ticket = format!(
            "{{\"tool_name\":\"MultiEdit\",\"tool_input\":{{\"edits\":[{{\"file_path\":\".scratch/feat-a/issues/T-1.md\",\"old_string\":\"Status: \",\"new_string\":\"Status: ready-\"}},{{\"file_path\":\"./.scratch/feat-a/issues/T-1.md\",\"old_string\":\"draft\",\"new_string\":\"for-agent\"}}]}},\"cwd\":\"{cwd_str}\"}}"
        );
        let split_out = run_hook(
            HookEvent::PreToolUse,
            &split_ticket,
            RuntimeFormat::Claude,
            &repo,
        );
        assert!(
            split_out.contains("[ratchet:agent-ready-label]"),
            "expected split MultiEdit ticket bypass to be denied, got `{split_out}`"
        );

        let _ = fs::write(
            repo.join(".scratch/feat-a/issues/001.md"),
            "# T1\n\nStatus: draft\n",
        );
        let apply_ts_ticket = format!(
            "{{\"tool_name\":\"apply_patch\",\"tool_input\":{{\"input\":\"--- a/.scratch/feat-a/issues/001.md 2026-01-01\\n+++ b/.scratch/feat-a/issues/001.md 2026-01-01\\n@@ -1,3 +1,3 @@\\n # T1\\n \\n-Status: draft\\n+Status: ready-for-agent\\n\"}},\"cwd\":\"{cwd_str}\"}}"
        );
        let apply_ts_out = run_hook(
            HookEvent::PreToolUse,
            &apply_ts_ticket,
            RuntimeFormat::Claude,
            &repo,
        );
        assert!(
            apply_ts_out.contains("[ratchet:agent-ready-label]"),
            "expected trailing-timestamp apply_patch ticket edit to be denied, got `{apply_ts_out}`"
        );

        let apply_null_existing = format!(
            "{{\"tool_name\":\"apply_patch\",\"tool_input\":{{\"input\":\"--- /dev/null 1970-01-01\\n+++ b/.scratch/feat-a/issues/001.md 2026-01-01\\n@@ -0,0 +1,3 @@\\n+# T1\\n+\\n+Status: ready-for-agent\\n\"}},\"cwd\":\"{cwd_str}\"}}"
        );
        let apply_null_existing_out = run_hook(
            HookEvent::PreToolUse,
            &apply_null_existing,
            RuntimeFormat::Claude,
            &repo,
        );
        assert!(
            apply_null_existing_out.contains("[ratchet:ticket-edit-unreadable]"),
            "expected /dev/null trailing-timestamp apply_patch on existing ticket to be denied, got `{apply_null_existing_out}`"
        );

        let apply_null_new = format!(
            "{{\"tool_name\":\"apply_patch\",\"tool_input\":{{\"input\":\"--- /dev/null 1970-01-01\\n+++ b/.scratch/feat-a/issues/002.md 2026-01-01\\n@@ -0,0 +1,3 @@\\n+# T2\\n+\\n+Status: ready-for-agent\\n\"}},\"cwd\":\"{cwd_str}\"}}"
        );
        let apply_null_new_out = run_hook(
            HookEvent::PreToolUse,
            &apply_null_new,
            RuntimeFormat::Claude,
            &repo,
        );
        assert!(
            apply_null_new_out.contains("[ratchet:agent-ready-label]"),
            "expected /dev/null trailing-timestamp apply_patch creating ready ticket to be denied, got `{apply_null_new_out}`"
        );

        let apply_safe_ticket = format!(
            "{{\"tool_name\":\"apply_patch\",\"tool_input\":{{\"input\":\"--- a/.scratch/feat-a/issues/001.md\\n+++ b/.scratch/feat-a/issues/001.md\\n@@ -1,3 +1,3 @@\\n-# T1\\n+# T1 updated\\n \\n Status: draft\\n\"}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert_eq!(
            run_hook(
                HookEvent::PreToolUse,
                &apply_safe_ticket,
                RuntimeFormat::Claude,
                &repo,
            ),
            ""
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn monotonic_tightening_and_shadow_mode_behave_safely() {
        let (base, repo) = adopted_repo("monotonic-shadow");
        let _ = fs::write(
            repo.join("guards/manifest.toml"),
            "[[group]]\nname = \"ratchets\"\nreason = \"Thresholds only rise.\"\nedit = \"deny\"\npaths = [\"quality/**\"]\n",
        );
        let _ = fs::write(
            repo.join("quality/mutation-register.toml"),
            "[[survivor]]\nidentity = \"stale\"\n[[survivor]]\nidentity = \"keep\"\n",
        );
        let _ = fs::write(
            repo.join("quality/bites.toml"),
            "setup = [\"true\"]\n[[bite]]\ngate = \"lint\"\nname = \"b1\"\n",
        );
        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "-q", "-m", "seed monotonic files"]);
        run_git(&repo, &["switch", "-q", "-c", "feat/tighten"]);
        let cwd_str = repo.to_string_lossy();

        let tighten = format!(
            "{{\"tool_name\":\"Edit\",\"tool_input\":{{\"file_path\":\"quality/thresholds.toml\",\"old_string\":\"min = 100\",\"new_string\":\"min = 105\"}},\"cwd\":\"{cwd_str}\"}}"
        );
        let tighten_out = run_hook(HookEvent::PreToolUse, &tighten, RuntimeFormat::V2, &repo);
        assert!(tighten_out.contains("\"decision\":\"allow\""));
        assert!(tighten_out.contains("monotonic-tighten"));

        let prune_register = format!(
            "{{\"tool_name\":\"Write\",\"tool_input\":{{\"file_path\":\"quality/mutation-register.toml\",\"content\":\"[[survivor]]\\nidentity = \\\"keep\\\"\\n\"}},\"cwd\":\"{cwd_str}\"}}"
        );
        let prune_out = run_hook(
            HookEvent::PreToolUse,
            &prune_register,
            RuntimeFormat::Claude,
            &repo,
        );
        assert!(prune_out.contains("\"permissionDecision\":\"allow\""));

        let weaken_bite = format!(
            "{{\"tool_name\":\"Write\",\"tool_input\":{{\"file_path\":\"quality/bites.toml\",\"content\":\"setup = [\\\"true\\\"]\\n\"}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert!(
            run_hook(
                HookEvent::PreToolUse,
                &weaken_bite,
                RuntimeFormat::Claude,
                &repo
            )
            .contains("\"permissionDecision\":\"deny\"")
        );

        let unreadable_edit = format!(
            "{{\"tool_name\":\"Edit\",\"tool_input\":{{\"file_path\":\"quality/thresholds.toml\",\"old_string\":\"missing\",\"new_string\":\"105\"}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert!(
            run_hook(
                HookEvent::PreToolUse,
                &unreadable_edit,
                RuntimeFormat::Claude,
                &repo
            )
            .contains("\"permissionDecision\":\"deny\"")
        );

        let new_file = format!(
            "{{\"tool_name\":\"Write\",\"tool_input\":{{\"file_path\":\"quality/new/thresholds.toml\",\"content\":\"min = 1\\n\"}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert!(
            run_hook(
                HookEvent::PreToolUse,
                &new_file,
                RuntimeFormat::Claude,
                &repo
            )
            .contains("\"permissionDecision\":\"deny\"")
        );

        let event_log =
            fs::read_to_string(repo.join(".git").join(super::LOG_NAME)).unwrap_or_default();
        assert!(event_log.contains("monotonic-tighten"));

        let _ = fs::write(
            repo.join("ratchet.toml"),
            "[project]\nname = \"s\"\nschema_version = 1\n[opt_ins]\nshadow_mode = true\n",
        );
        let force_push = format!(
            "{{\"tool_name\":\"Bash\",\"tool_input\":{{\"command\":\"git push --force origin main\"}},\"cwd\":\"{cwd_str}\"}}"
        );
        assert_eq!(
            run_hook(
                HookEvent::PreToolUse,
                &force_push,
                RuntimeFormat::Claude,
                &repo
            ),
            ""
        );
        assert_eq!(
            run_hook(
                HookEvent::PreToolUse,
                &force_push,
                RuntimeFormat::Antigravity,
                &repo
            ),
            "{\"decision\":\"ask\"}"
        );
        let v2_shadow = run_hook(HookEvent::PreToolUse, &force_push, RuntimeFormat::V2, &repo);
        assert!(v2_shadow.contains("\"decision\":\"allow\""));
        assert!(v2_shadow.contains("[ratchet:shadow-warn]"));

        let shadow_log =
            fs::read_to_string(repo.join(".git").join(super::LOG_NAME)).unwrap_or_default();
        assert!(shadow_log.contains("shadow-warn"));

        run_git(&repo, &["switch", "-q", "main"]);
        let _ = fs::remove_file(repo.join("ratchet.toml"));
        assert!(
            run_hook(
                HookEvent::PreToolUse,
                &tighten,
                RuntimeFormat::Claude,
                &repo
            )
            .contains("\"permissionDecision\":\"deny\"")
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn subagent_start_skips_banner_for_readonly_subagents() {
        let (base, repo) = adopted_repo("subagent-ro");
        let cwd_str = repo.to_string_lossy();
        let ro_payload = format!(
            "{{\"subagent_type\":\"research\",\"role\":\"Auditor\",\"cwd\":\"{cwd_str}\"}}"
        );
        let ro_out = run_hook(
            HookEvent::SubagentStart,
            &ro_payload,
            RuntimeFormat::Claude,
            &repo,
        );
        assert_eq!(ro_out, "");

        let writer_payload = format!(
            "{{\"subagent_type\":\"self\",\"role\":\"Implementer\",\"cwd\":\"{cwd_str}\"}}"
        );
        let writer_out = run_hook(
            HookEvent::SubagentStart,
            &writer_payload,
            RuntimeFormat::Claude,
            &repo,
        );
        assert!(writer_out.contains("additionalContext"));
        let _ = fs::remove_dir_all(&base);
    }
}
