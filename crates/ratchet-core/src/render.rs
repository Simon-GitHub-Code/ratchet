use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use crate::config::{CONFIG_FILENAME, ConfigError, RatchetConfig};
use crate::gates::{SETTINGS_PATH, render_settings_for_config};
use crate::json::JsonValue;

pub const BINDING_PATH: &str = "docs/process/binding.md";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderReport {
    pub passed: bool,
    pub mode: String,
    pub files: Vec<String>,
    pub drifts: Vec<String>,
}

impl RenderReport {
    #[must_use]
    pub fn to_json(&self) -> String {
        JsonValue::Object(vec![
            (String::from("passed"), JsonValue::Bool(self.passed)),
            (String::from("mode"), JsonValue::Str(self.mode.clone())),
            (
                String::from("files"),
                JsonValue::Array(self.files.iter().cloned().map(JsonValue::Str).collect()),
            ),
            (
                String::from("drifts"),
                JsonValue::Array(self.drifts.iter().cloned().map(JsonValue::Str).collect()),
            ),
        ])
        .to_json()
    }

    #[must_use]
    pub fn format_text(&self) -> String {
        let mut out = String::new();
        for drift in &self.drifts {
            let _ = writeln!(out, "render: drift: {drift}");
        }
        let verdict = if self.passed { "green" } else { "red" };
        let _ = writeln!(
            out,
            "ratchet render ({}): {verdict} ({} files)",
            self.mode,
            self.files.len()
        );
        out
    }
}

#[must_use]
pub fn render_binding_markdown(cfg: &RatchetConfig) -> String {
    cfg.render_binding_md()
}

#[must_use]
pub fn render_claude_settings(cfg: &RatchetConfig) -> String {
    render_settings_for_config(cfg)
}

#[allow(clippy::needless_pass_by_value)]
fn io_err(err: std::io::Error) -> ConfigError {
    ConfigError::Io(err.to_string())
}

#[allow(clippy::missing_errors_doc)]
pub fn run_render(root: &Path, write: bool) -> Result<RenderReport, ConfigError> {
    let cfg = RatchetConfig::load(&root.join(CONFIG_FILENAME))?;
    let targets = [
        (String::from(BINDING_PATH), render_binding_markdown(&cfg)),
        (String::from(SETTINGS_PATH), render_claude_settings(&cfg)),
    ];
    let mut files = Vec::with_capacity(targets.len());
    let mut drifts = Vec::new();
    for (rel, expected) in targets {
        let full = root.join(&rel);
        if write {
            fs::create_dir_all(full.parent().unwrap_or(root)).map_err(io_err)?;
            fs::write(&full, &expected).map_err(io_err)?;
        } else {
            let actual = fs::read_to_string(&full).ok();
            match actual.as_deref() {
                None => drifts.push(format!("{rel}: missing; run `ratchet render --write`")),
                Some(text) if text != expected => {
                    drifts.push(format!(
                        "{rel}: out of sync with {CONFIG_FILENAME}; run `ratchet render --write`"
                    ));
                }
                Some(_) => {}
            }
        }
        files.push(rel);
    }
    Ok(RenderReport {
        passed: drifts.is_empty(),
        mode: String::from(if write { "write" } else { "check" }),
        files,
        drifts,
    })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::{BINDING_PATH, SETTINGS_PATH, run_render};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "ratchet-render-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn renders_and_checks_binding_and_claude_settings_deterministically() {
        let dir = temp_dir("ok");
        let _ = fs::write(
            dir.join("ratchet.toml"),
            "[project]\nname = \"demo\"\nschema_version = 1\n[[gate]]\nname = \"lint\"\ntier = \"0\"\ncommand = \"echo lint\"\n[[guard]]\nname = \"harness\"\nmode = \"deny\"\npaths = [\".claude/**\"]\n",
        );
        let missing = run_render(&dir, false).ok();
        assert!(missing.as_ref().is_some_and(|r| {
            !r.passed
                && r.drifts.len() == 2
                && r.format_text().contains("render: drift:")
                && r.to_json().contains("\"passed\":false")
        }));
        let wrote = run_render(&dir, true).ok();
        assert!(
            wrote
                .as_ref()
                .is_some_and(|r| r.passed && r.mode == "write")
        );
        assert!(dir.join(BINDING_PATH).is_file());
        assert!(dir.join(SETTINGS_PATH).is_file());
        let checked = run_render(&dir, false).ok();
        assert!(
            checked
                .as_ref()
                .is_some_and(|r| r.passed && r.drifts.is_empty() && r.mode == "check")
        );

        let _ = fs::write(dir.join(BINDING_PATH), "# drifted\n");
        let drifted = run_render(&dir, false).ok();
        assert!(
            drifted
                .as_ref()
                .is_some_and(|r| !r.passed && r.drifts.iter().any(|d| d.contains("out of sync")))
        );

        let _ = fs::remove_dir_all(dir.join("docs"));
        let _ = fs::write(dir.join("docs"), "blocking file");
        assert!(run_render(&dir, true).is_err());

        let _ = fs::remove_file(dir.join("docs"));
        let _ = fs::create_dir_all(dir.join(BINDING_PATH));
        assert!(run_render(&dir, true).is_err());

        let _ = fs::remove_dir_all(&dir);
    }
}
