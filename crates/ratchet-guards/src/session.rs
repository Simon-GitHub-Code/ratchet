use std::fs;
use std::path::Path;

use ratchet_core::git::{atomic_write, find_repo_root, git_dirs};

const INSTRUCTION_FILES: [&str; 2] = ["AGENTS.md", "CLAUDE.md"];
const STANZA: &str = "ratchet:method";
const BINDING_PATH: &str = "docs/process/binding.md";
const IGNORE_FILE: &str = ".ratchet-ignore";
const METHOD_SKILL: &str = "skills/method/SKILL.md";
const STANCE_HEADING: &str = "## The stance";
const PLUGIN_RECORD: &str = "ratchet-plugin";

fn names_method(root: &Path) -> bool {
    INSTRUCTION_FILES.iter().any(|name| {
        let path = root.join(name);
        path.is_file() && fs::read_to_string(path).is_ok_and(|content| content.contains(STANZA))
    })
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

#[must_use]
pub fn session_message(cwd: &Path, plugin_root: Option<&Path>) -> Option<String> {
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
    if !root.join(BINDING_PATH).is_file() {
        return Some(format!(
            "Ratchet Method (unbound; Ratchet Safety active): {root_str} names the method in AGENTS.md but has no docs/process/binding.md, so no gate is bound yet. Load ratchet:method and ask the owner to run /ratchet:adopt before building; until then, say in your first reply that nothing checks the code."
        ));
    }
    if let Some(plugin) = plugin_root {
        record_plugin_root(&root, plugin);
    }
    let mut parts = vec![format!(
        "Ratchet Method: {root_str} is on the method. Load the ratchet:method skill before any work; the binding's `check` entry point is the gate, and a denied edit is a dispute, not a puzzle."
    )];
    let stance = plugin_root
        .and_then(read_stance)
        .or_else(|| read_stance(&root));
    if let Some(body) = stance {
        parts.push(body);
    }
    Some(parts.join("\n\n"))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::session_message;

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
    fn emits_safety_unbound_adopted_and_ignored_modes() {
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
                .is_some_and(|s| s.starts_with("Ratchet Method (unbound;"))
        );

        let _ = fs::create_dir_all(base.join("docs/process"));
        let _ = fs::write(base.join("docs/process/binding.md"), "# Binding\n");
        let _ = fs::create_dir_all(base.join("skills/method"));
        let _ = fs::write(
            base.join("skills/method/SKILL.md"),
            "# Method\n\nNo stance.\n",
        );
        let no_stance = session_message(&base, None);
        assert!(
            no_stance
                .as_deref()
                .is_some_and(|s| s.starts_with("Ratchet Method:"))
        );
        let _ = fs::write(
            base.join("skills/method/SKILL.md"),
            "# Method\n\n## The stance\n\nWork carefully.\n\n## Next\nOther.\n",
        );
        let adopted = session_message(&base, None);
        assert!(
            adopted
                .as_deref()
                .is_some_and(|s| s.starts_with("Ratchet Method:"))
        );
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
        let with_plugin = session_message(&base, Some(&plugin_dir));
        assert!(
            with_plugin
                .as_deref()
                .is_some_and(|s| s.contains("Plugin stance."))
        );
        let recorded = fs::read_to_string(base.join(".git/ratchet-plugin")).unwrap_or_default();
        assert_eq!(recorded, format!("{}\n", plugin_dir.to_string_lossy()));
        super::record_plugin_root(&plugin_dir, &plugin_dir);

        let _ = fs::write(base.join(".ratchet-ignore"), "");
        assert_eq!(session_message(&base, None), None);
        let _ = fs::remove_dir_all(&plugin_dir);
        let _ = fs::remove_dir_all(&base);
    }
}
