use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use ratchet_core::git::{atomic_write, find_repo_root, git_dirs};
use ratchet_core::pipeline::workflow::decide_route_step;
use ratchet_core::{CONFIG_FILENAME, JsonValue, TomlValue, parse_json, parse_toml};

use crate::locator::{home_dir, read_forge_check_push_justfile};

const INSTRUCTION_FILES: [&str; 2] = ["AGENTS.md", "CLAUDE.md"];
const STANZA: &str = "ratchet:method";
const BINDING_PATH: &str = "docs/process/binding.md";
const THRESHOLDS_PATH: &str = "quality/thresholds.toml";
const IGNORE_FILE: &str = ".ratchet-ignore";
const METHOD_SKILL: &str = "skills/method/SKILL.md";
const STANCE_HEADING: &str = "## The stance";
const PLUGIN_RECORD: &str = "ratchet-plugin";
const VERSIONS_ENV: &str = "RATCHET_VERSIONS_DIR";
const CACHE_SKIP: [&str; 4] = [".git", "__pycache__", ".in_use", ".orphaned_at"];
const INSTALLED_MARKERS: [&[&str]; 4] = [
    &[".gemini", "config", "plugins"],
    &[".claude", "plugins", "cache"],
    &[".codex", "plugins", "cache"],
    &[".grok", "installed-plugins"],
];

static STAGE_COUNTER: AtomicU64 = AtomicU64::new(0);

fn names_method(root: &Path) -> bool {
    INSTRUCTION_FILES.iter().any(|name| {
        let path = root.join(name);
        path.is_file() && fs::read_to_string(path).is_ok_and(|content| content.contains(STANZA))
    })
}

fn has_binding_or_config(root: &Path) -> bool {
    root.join(BINDING_PATH).is_file() || root.join(CONFIG_FILENAME).is_file()
}

fn read_stance(base: &Path) -> Option<String> {
    let path = base.join(METHOD_SKILL);
    let text = fs::read_to_string(path).ok()?;
    let start = text.find(STANCE_HEADING)?;
    let body = &text[start..];
    let end = body[STANCE_HEADING.len()..]
        .find("\n## ")
        .map_or(body.len(), |offset| STANCE_HEADING.len() + offset);
    Some(String::from(body[..end].trim()))
}

fn record_plugin_root(root: &Path, plugin_root: &Path) {
    if let Some(dirs) = git_dirs(root) {
        let record = dirs.common_dir.join(PLUGIN_RECORD);
        let content = format!("{}\n", plugin_root.to_string_lossy());
        let _ = atomic_write(&record, &content);
    }
}

fn is_installed_plugin_path(plugin_root: &Path) -> bool {
    let parts: Vec<String> = plugin_root
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    INSTALLED_MARKERS.iter().any(|marker| {
        parts
            .windows(marker.len())
            .any(|win| win.iter().map(String::as_str).eq(marker.iter().copied()))
    })
}

fn is_safe_version(version: &str) -> bool {
    !version.is_empty()
        && version != "."
        && version != ".."
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn read_plugin_version(plugin_root: &Path) -> Option<String> {
    let plugin_json = plugin_root.join(".claude-plugin/plugin.json");
    if let Ok(raw) = fs::read_to_string(plugin_json)
        && let Ok(parsed) = parse_json(&raw)
        && let Some(ver) = parsed.get("version").and_then(JsonValue::as_str)
        && is_safe_version(ver)
    {
        return Some(String::from(ver));
    }
    let pyproject = plugin_root.join("pyproject.toml");
    if let Ok(raw) = fs::read_to_string(pyproject)
        && let Ok(parsed) = parse_toml(&raw)
        && let Some(ver) = parsed
            .get("project")
            .and_then(|p| p.get("version"))
            .and_then(TomlValue::as_str)
        && is_safe_version(ver)
    {
        return Some(String::from(ver));
    }
    None
}

fn copy_release_dir(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if CACHE_SKIP.contains(&name_str.as_ref()) {
            continue;
        }
        let from = entry.path();
        let to = dst.join(&name);
        let meta = fs::symlink_metadata(&from)?;
        if meta.file_type().is_dir() {
            copy_release_dir(&from, &to)?;
        } else if meta.file_type().is_file() {
            let _ = fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

fn versions_directory_with(override_dir: Option<&Path>, env_val: Option<&str>) -> PathBuf {
    if let Some(dir) = override_dir {
        return dir.to_path_buf();
    }
    if let Some(trimmed) = env_val.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(trimmed);
    }
    home_dir().join(".ratchet/versions")
}

fn stage_release_tree(plugin_root: &Path, base: &Path, target: &Path) -> std::io::Result<()> {
    fs::create_dir_all(base)?;
    let id = STAGE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let staging = base.join(format!(".staging-{}-{id}", std::process::id()));
    let result =
        copy_release_dir(plugin_root, &staging).and_then(|()| fs::rename(&staging, target));
    if result.is_err() {
        let _ = fs::remove_dir_all(&staging);
    }
    result
}

#[must_use]
pub fn cache_release(plugin_root: &Path, versions_dir: Option<&Path>) -> Option<PathBuf> {
    if plugin_root.join(".git").exists() && !is_installed_plugin_path(plugin_root) {
        return None;
    }
    let version = read_plugin_version(plugin_root)?;
    let base = versions_directory_with(versions_dir, env::var(VERSIONS_ENV).ok().as_deref());
    if fs::symlink_metadata(&base).is_ok_and(|m| m.file_type().is_symlink()) {
        return None;
    }
    let target = base.join(&version);
    if fs::symlink_metadata(&target).is_ok_and(|m| m.file_type().is_dir()) {
        return Some(target);
    }
    stage_release_tree(plugin_root, &base, &target).ok()?;
    Some(target)
}

fn format_ceiling(table: &TomlValue, key: &str) -> Option<String> {
    match table.get(key)? {
        TomlValue::Int(n) if *n >= 0 => Some(n.to_string()),
        TomlValue::Float(f) if *f >= 0.0 && f.is_finite() => Some(format!("{f}")),
        _ => None,
    }
}

fn change_size_note(root: &Path) -> Option<String> {
    let raw = fs::read_to_string(root.join(THRESHOLDS_PATH)).ok()?;
    if !raw.contains("ceilings") {
        return None;
    }
    let parsed = parse_toml(&raw).ok()?;
    let change = parsed.get("ceilings")?.get("change")?;
    let metrics = [
        (
            format_ceiling(change, "decision_points"),
            "added decision points",
        ),
        (
            format_ceiling(change, "cognitive_delta"),
            "cognitive complexity delta",
        ),
        (
            format_ceiling(change, "halstead_bugs_delta"),
            "Halstead bugs delta",
        ),
        (
            format_ceiling(change, "architecture_parts"),
            "touched architecture parts",
        ),
    ];
    let parts: Vec<String> = metrics
        .into_iter()
        .filter_map(|(limit, label)| limit.map(|n| format!("{n} {label}")))
        .collect();
    if parts.is_empty() {
        return None;
    }
    Some(format!(
        "Change size (ADR 0124): soft escalation at {}. `change-size` never fails CI red; changes past complexity or architectural-breadth ceilings route to owner merge (`merge: owner`) once `deployed`, while net-negative refactors and pre-`deployed` builds are exempt.",
        parts.join(", ")
    ))
}

fn check_push_note(root: &Path) -> Option<String> {
    let _ = read_forge_check_push_justfile(root)?;
    Some(String::from(
        "Fast local loop (ADR 0113): this forge-backed repository defines `just check-push`. Run `just check-push` (which runs `tier0`, changed Tier-1 and Tier-2 tests, and `conformance`) before pushing, and let forge CI run sharded `mutation-changed`, `bite`, and `test-stability-changed` in parallel instead of duplicating them locally.",
    ))
}

fn next_step_note(root: &Path) -> String {
    let step = decide_route_step(root);
    format!(
        "Next, for the owner to type: {}. Why: {}. Then: {}.",
        step.command, step.why, step.then
    )
}

#[must_use]
pub fn is_readonly_subagent_payload(payload: &JsonValue) -> bool {
    const READONLY_ROLES: [&str; 11] = [
        "research",
        "explore",
        "explorer",
        "reader",
        "search",
        "read-only",
        "readonly",
        "plan",
        "planner",
        "audit",
        "inspector",
    ];
    let checks_obj = |obj: &JsonValue| -> bool {
        if obj.get("read_only").and_then(JsonValue::as_bool) == Some(true)
            || obj.get("readOnly").and_then(JsonValue::as_bool) == Some(true)
        {
            return true;
        }
        for key in [
            "agent_type",
            "subagent_type",
            "subagentType",
            "type",
            "role",
            "mode",
        ] {
            if let Some(val) = obj.get(key).and_then(JsonValue::as_str) {
                let lower = val.to_ascii_lowercase();
                if READONLY_ROLES.iter().any(|r| lower.contains(r)) {
                    return true;
                }
            }
        }
        false
    };
    checks_obj(payload)
        || payload.get("subagent").is_some_and(checks_obj)
        || payload.get("agent").is_some_and(checks_obj)
}

#[must_use]
pub fn session_message_for(
    cwd: &Path,
    plugin_root: Option<&Path>,
    subagent: bool,
) -> Option<String> {
    let root = find_repo_root(cwd)?;
    if root.join(IGNORE_FILE).is_file() {
        return None;
    }
    let root_str = root.to_string_lossy();
    if !names_method(&root) {
        return Some(format!(
            "Ratchet Safety: active for {root_str} (protecting git history, default branch, and harness files; add `.ratchet-ignore` to silence, or run `/ratchet:init` to adopt Ratchet Method)."
        ));
    }
    if !has_binding_or_config(&root) {
        let mut parts = vec![format!(
            "Ratchet Method (unbound; Ratchet Safety active): {root_str} names the method in AGENTS.md but has no docs/process/binding.md, so no gate is bound yet. Load ratchet:method and ask the owner to run /ratchet:adopt before building; until then, say in your first reply that nothing checks the code."
        )];
        if !subagent {
            parts.push(next_step_note(&root));
        }
        return Some(parts.join("\n\n"));
    }
    if !subagent && let Some(plugin) = plugin_root {
        let _ = cache_release(plugin, None);
        record_plugin_root(&root, plugin);
    }
    let mut parts = vec![format!(
        "Ratchet Method: {root_str} is on the method. Load the ratchet:method skill before any work; the binding's `check` entry point is the gate, and a denied edit is a dispute, not a puzzle."
    )];
    if let Some(note) = change_size_note(&root) {
        parts.push(note);
    }
    if let Some(note) = check_push_note(&root) {
        parts.push(note);
    }
    let stance = plugin_root
        .and_then(read_stance)
        .or_else(|| read_stance(&root));
    if let Some(body) = stance {
        parts.push(body);
    }
    if !subagent {
        parts.push(next_step_note(&root));
    }
    Some(parts.join("\n\n"))
}

#[must_use]
pub fn session_message(cwd: &Path, plugin_root: Option<&Path>) -> Option<String> {
    session_message_for(cwd, plugin_root, false)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::{cache_release, session_message, session_message_for};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "ratchet-guards-session-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn emits_safety_unbound_adopted_subagent_cache_and_ignored_modes() {
        let base = temp_dir("modes");
        assert_eq!(session_message(&base, None), None);

        let _ = fs::create_dir_all(base.join(".git"));
        let safety = session_message(&base, None);
        assert!(
            safety
                .as_deref()
                .is_some_and(|s| s.starts_with("Ratchet Safety:"))
        );

        let _ = fs::write(base.join("AGENTS.md"), "Follow ratchet:method\n");
        let unbound = session_message(&base, None);
        assert!(
            unbound
                .as_deref()
                .is_some_and(|s| s.starts_with("Ratchet Method (unbound;")
                    && s.contains("Next, for the owner to type:"))
        );
        let unbound_sub = session_message_for(&base, None, true);
        assert!(
            unbound_sub
                .as_deref()
                .is_some_and(|s| !s.contains("Next, for the owner to type:"))
        );

        let _ = fs::write(base.join("ratchet.toml"), "[project]\nschema_version = 1\n");
        let toml_adopted = session_message(&base, None);
        assert!(
            toml_adopted
                .as_deref()
                .is_some_and(|s| s.starts_with("Ratchet Method:"))
        );

        let _ = fs::create_dir_all(base.join("docs/process"));
        let _ = fs::write(base.join("docs/process/binding.md"), "# Binding\n");
        let _ = fs::create_dir_all(base.join("quality"));
        let _ = fs::write(
            base.join("quality/thresholds.toml"),
            "[ceilings.change]\ndecision_points = 100\ncognitive_delta = 45\nhalstead_bugs_delta = 1.5\narchitecture_parts = -1\nproduct_lines = 400\nproduct_files = 20\n",
        );
        let _ = fs::write(base.join("justfile"), "check-push:\n    @echo ok\n");
        let _ = fs::create_dir_all(base.join(".github/workflows"));
        let _ = fs::write(base.join(".github/workflows/ci.yml"), "name: CI\n");
        let _ = fs::create_dir_all(base.join("skills/method"));
        let _ = fs::write(
            base.join("skills/method/SKILL.md"),
            "# Method\n\nNo stance.\n",
        );
        let no_stance = session_message(&base, None);
        assert!(no_stance.as_deref().is_some_and(|s| {
            s.contains("Change size (ADR 0124)")
                && s.contains("100 added decision points")
                && s.contains("45 cognitive complexity delta")
                && s.contains("1.5 Halstead bugs delta")
                && !s.contains("product lines")
                && !s.contains("product files")
                && !s.contains("400")
                && s.contains("just check-push")
                && s.contains("Next, for the owner to type:")
        }));
        let _ = fs::write(
            base.join("skills/method/SKILL.md"),
            "# Method\n\n## The stance\n\nWork carefully.\n\n## Next\nOther.\n",
        );
        let adopted = session_message(&base, None);
        assert!(
            adopted
                .as_deref()
                .is_some_and(|s| s.contains("Work carefully."))
        );

        let plugin_dir = temp_dir("plugin");
        let _ = fs::create_dir_all(plugin_dir.join("skills/method"));
        let _ = fs::write(
            plugin_dir.join("skills/method/SKILL.md"),
            "# Method\n\n## The stance\n\nPlugin stance.\n",
        );
        let _ = fs::create_dir_all(plugin_dir.join(".claude-plugin"));
        let _ = fs::write(
            plugin_dir.join(".claude-plugin/plugin.json"),
            "{\"version\":\"1.0.6\"}\n",
        );
        let _ = fs::create_dir_all(plugin_dir.join("__pycache__"));
        let _ = fs::write(plugin_dir.join("__pycache__/x.pyc"), "x");

        let sub_only = session_message_for(&base, Some(&plugin_dir), true);
        assert!(
            sub_only
                .as_deref()
                .is_some_and(|s| s.contains("Plugin stance."))
        );
        assert!(!base.join(".git/ratchet-plugin").exists());

        let with_plugin = session_message(&base, Some(&plugin_dir));
        assert!(
            with_plugin
                .as_deref()
                .is_some_and(|s| s.contains("Plugin stance."))
        );
        let recorded = fs::read_to_string(base.join(".git/ratchet-plugin")).unwrap_or_default();
        assert_eq!(recorded, format!("{}\n", plugin_dir.to_string_lossy()));
        super::record_plugin_root(&plugin_dir, &plugin_dir);

        let vcache = temp_dir("vcache");
        let cached = cache_release(&plugin_dir, Some(&vcache));
        assert!(
            cached
                .as_ref()
                .is_some_and(|p| p.join("skills/method/SKILL.md").is_file())
        );
        assert!(!vcache.join("1.0.6/__pycache__").exists());
        assert_eq!(cache_release(&plugin_dir, Some(&vcache)), cached);

        let py_plugin = temp_dir("py-plugin");
        let _ = fs::write(
            py_plugin.join("pyproject.toml"),
            "[project]\nversion = \"2.0.0\"\n",
        );
        #[cfg(unix)]
        let _ = std::os::unix::fs::symlink("missing", py_plugin.join("dangling"));
        assert!(cache_release(&py_plugin, Some(&vcache)).is_some());

        let empty_plugin = temp_dir("empty-plugin");
        assert_eq!(cache_release(&empty_plugin, Some(&vcache)), None);
        assert!(super::versions_directory_with(None, Some("/tmp/v")).ends_with("v"));
        assert!(super::versions_directory_with(None, None).ends_with(".ratchet/versions"));
        #[cfg(unix)]
        {
            let link_v = base.join("vcache-link");
            let _ = std::os::unix::fs::symlink(&vcache, &link_v);
            assert_eq!(cache_release(&py_plugin, Some(&link_v)), None);
        }
        let blocker = temp_dir("blocker");
        let _ = fs::write(blocker.join("2.0.0"), "not a dir");
        assert_eq!(cache_release(&py_plugin, Some(&blocker)), None);
        let _ = fs::remove_dir_all(&blocker);
        let _ = fs::remove_dir_all(&empty_plugin);

        let git_dev = temp_dir("git-dev");
        let _ = fs::create_dir_all(git_dev.join(".git"));
        assert_eq!(cache_release(&git_dev, Some(&vcache)), None);

        let installed_git = base.join(".gemini/config/plugins/ratchet");
        let _ = fs::create_dir_all(installed_git.join(".git"));
        let _ = fs::write(
            installed_git.join("pyproject.toml"),
            "[project]\nversion = \"2.1.0\"\n",
        );
        assert!(cache_release(&installed_git, Some(&vcache)).is_some());

        let _ = fs::write(
            base.join("quality/thresholds.toml"),
            "[coverage]\nline = 100\n",
        );
        assert!(super::change_size_note(&base).is_none());
        let _ = fs::write(base.join("quality/thresholds.toml"), "[ceilings.change]\n");
        assert!(super::change_size_note(&base).is_none());
        let _ = fs::write(base.join("justfile"), "other:\n    @echo ok\n");
        assert!(super::check_push_note(&base).is_none());

        let _ = fs::write(base.join(".ratchet-ignore"), "");
        assert_eq!(session_message(&base, None), None);
        let _ = fs::remove_dir_all(&py_plugin);
        let _ = fs::remove_dir_all(&git_dev);
        let _ = fs::remove_dir_all(&vcache);
        let _ = fs::remove_dir_all(&plugin_dir);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn detects_readonly_subagent_payloads() {
        let ro =
            ratchet_core::parse_json(r#"{"subagent_type":"research","prompt":"read code"}"#).ok();
        assert!(ro.as_ref().is_some_and(super::is_readonly_subagent_payload));
        let ro_nested = ratchet_core::parse_json(r#"{"agent":{"type":"Explore"}}"#).ok();
        assert!(
            ro_nested
                .as_ref()
                .is_some_and(super::is_readonly_subagent_payload)
        );
        let ro_desc = ratchet_core::parse_json(r#"{"role":"Read-Only Auditor"}"#).ok();
        assert!(
            ro_desc
                .as_ref()
                .is_some_and(super::is_readonly_subagent_payload)
        );
        let ro_bool = ratchet_core::parse_json(r#"{"read_only":true}"#).ok();
        assert!(
            ro_bool
                .as_ref()
                .is_some_and(super::is_readonly_subagent_payload)
        );
        let writer =
            ratchet_core::parse_json(r#"{"subagent_type":"self","role":"Implementer"}"#).ok();
        assert!(
            writer
                .as_ref()
                .is_some_and(|p| !super::is_readonly_subagent_payload(p))
        );
    }
}
