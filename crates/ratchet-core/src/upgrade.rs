use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use crate::VERSION;
use crate::config::{CONFIG_FILENAME, RatchetConfig};
use crate::conformance::{
    ConformanceFinding, WORKFLOWS_DIR, extract_ratchet_workflow_refs, is_hex40, parse_plugin_pin,
    run_conformance,
};
use crate::json::{JsonValue, parse_json};
use crate::owed::{
    self, LEDGER_REL, OwedEntry, OwedKey, is_never_excused, read_ledger, reconcile_entries,
    render_ledger,
};
use crate::triggers::{BINDING_REL, scan_repo_triggers};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpgradeOptions {
    pub apply: bool,
    pub record_owed: bool,
    pub version: Option<String>,
    pub git_ref: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpgradeChange {
    pub path: String,
    pub summary: String,
    pub before: Option<String>,
    pub after: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpgradeReport {
    pub old_version: String,
    pub new_version: String,
    pub old_ref: Option<String>,
    pub new_ref: Option<String>,
    pub applied: bool,
    pub changes: Vec<UpgradeChange>,
    pub newly_owed: Vec<OwedEntry>,
    pub pruned_owed: Vec<OwedEntry>,
    pub red_remaining: Vec<ConformanceFinding>,
}

impl UpgradeReport {
    #[must_use]
    pub fn to_json(&self) -> String {
        let changes = self
            .changes
            .iter()
            .map(|c| {
                JsonValue::Object(vec![
                    (String::from("path"), JsonValue::Str(c.path.clone())),
                    (String::from("summary"), JsonValue::Str(c.summary.clone())),
                ])
            })
            .collect();
        let newly_owed = self
            .newly_owed
            .iter()
            .map(|e| {
                JsonValue::Object(vec![
                    (String::from("rule"), JsonValue::Str(e.rule.clone())),
                    (String::from("path"), JsonValue::Str(e.path.clone())),
                    (String::from("problem"), JsonValue::Str(e.problem.clone())),
                    (String::from("since"), JsonValue::Str(e.since.clone())),
                ])
            })
            .collect();
        let pruned_owed = self
            .pruned_owed
            .iter()
            .map(|e| {
                JsonValue::Object(vec![
                    (String::from("rule"), JsonValue::Str(e.rule.clone())),
                    (String::from("path"), JsonValue::Str(e.path.clone())),
                    (String::from("problem"), JsonValue::Str(e.problem.clone())),
                    (String::from("since"), JsonValue::Str(e.since.clone())),
                ])
            })
            .collect();
        let red = self
            .red_remaining
            .iter()
            .map(|f| {
                JsonValue::Object(vec![
                    (String::from("rule"), JsonValue::Str(f.rule.clone())),
                    (String::from("path"), JsonValue::Str(f.path.clone())),
                    (String::from("problem"), JsonValue::Str(f.problem.clone())),
                ])
            })
            .collect();
        JsonValue::Object(vec![
            (
                String::from("old_version"),
                JsonValue::Str(self.old_version.clone()),
            ),
            (
                String::from("new_version"),
                JsonValue::Str(self.new_version.clone()),
            ),
            (
                String::from("old_ref"),
                self.old_ref
                    .as_ref()
                    .map_or(JsonValue::Null, |r| JsonValue::Str(r.clone())),
            ),
            (
                String::from("new_ref"),
                self.new_ref
                    .as_ref()
                    .map_or(JsonValue::Null, |r| JsonValue::Str(r.clone())),
            ),
            (String::from("applied"), JsonValue::Bool(self.applied)),
            (String::from("changes"), JsonValue::Array(changes)),
            (String::from("newly_owed"), JsonValue::Array(newly_owed)),
            (String::from("pruned_owed"), JsonValue::Array(pruned_owed)),
            (String::from("red_remaining"), JsonValue::Array(red)),
            (
                String::from("summary"),
                JsonValue::Str(self.plain_summary()),
            ),
        ])
        .to_json()
    }

    #[must_use]
    pub fn plain_summary(&self) -> String {
        let moves = if self.applied { "moves" } else { "would move" };
        let made = if self.applied { "made" } else { "would make" };
        let mut text = if self.changes.is_empty() {
            format!(
                "This project is on Ratchet {}, and the upgrade has nothing to change.",
                self.new_version
            )
        } else {
            let files = if self.changes.len() == 1 {
                "file"
            } else {
                "files"
            };
            format!(
                "This project {moves} from Ratchet {} to {}. The upgrade {made} edits in {} {files}.",
                self.old_version,
                self.new_version,
                self.changes.len()
            )
        };
        if !self.newly_owed.is_empty() {
            let count = self.newly_owed.len();
            let things = if count == 1 { "thing" } else { "things" };
            let _ = write!(
                text,
                " Recorded {count} newly owed {things} in {LEDGER_REL} so CI stays green; between upgrades the list only gets shorter."
            );
        }
        if !self.pruned_owed.is_empty() {
            let count = self.pruned_owed.len();
            let entries = if count == 1 { "entry" } else { "entries" };
            let _ = write!(
                text,
                " Pruned {count} resolved owed {entries} from {LEDGER_REL}."
            );
        }
        if !self.red_remaining.is_empty() {
            let count = self.red_remaining.len();
            let verb = if count == 1 {
                "thing stops"
            } else {
                "things stop"
            };
            let _ = write!(text, " {count} {verb} a merge until fixed.");
        }
        text
    }

    #[must_use]
    pub fn format_text(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "upgrade: {} -> {}{}",
            self.old_version,
            self.new_version,
            self.new_ref
                .as_deref()
                .map_or_else(String::new, |r| format!(" at {}", &r[..r.len().min(12)]))
        );
        if !self.changes.is_empty() {
            let verb = if self.applied { "Wrote" } else { "Would write" };
            let hint = if self.applied {
                ""
            } else {
                " (run with --apply)"
            };
            let _ = writeln!(out, "\n{verb} {} files{hint}:", self.changes.len());
            for change in &self.changes {
                let _ = writeln!(out, "  {}", change.path);
                let _ = writeln!(out, "    - {}", change.summary);
            }
        }
        if !self.red_remaining.is_empty() {
            let _ = writeln!(
                out,
                "\nRed until fixed (never-excused invariants in conformance):"
            );
            for f in &self.red_remaining {
                let _ = writeln!(out, "  {}: {}", f.path, f.problem);
            }
        }
        let _ = writeln!(out, "\nIn plain words:\n{}", self.plain_summary());
        out
    }
}

/// Plan (and optionally apply) a Ratchet upgrade on `root`.
///
/// # Errors
/// Returns an error message when `--ref` is not a 40-hex commit SHA, the repository lacks both
/// `ratchet.toml` and `docs/process/binding.md`, or writing files fails.
pub fn run_upgrade(root: &Path, options: &UpgradeOptions) -> Result<UpgradeReport, String> {
    if let Some(ref_str) = &options.git_ref
        && !is_hex40(ref_str)
    {
        return Err(format!(
            "--ref '{ref_str}' must be a full 40-character commit SHA"
        ));
    }

    let config_path = root.join(CONFIG_FILENAME);
    let binding_path = root.join(BINDING_REL);
    let has_config = config_path.is_file();
    let has_binding = binding_path.is_file();
    if !has_config && !has_binding {
        return Err(format!(
            "neither {CONFIG_FILENAME} nor {BINDING_REL} found; adopt Ratchet first"
        ));
    }

    let config_text = fs::read_to_string(&config_path).ok();
    let binding_text = fs::read_to_string(&binding_path).ok();
    let existing_pin = binding_text.as_deref().and_then(parse_plugin_pin);

    let old_version = detect_old_version(
        &config_path,
        existing_pin.as_ref().map(|p| p.version.as_str()),
    );
    let new_version = options
        .version
        .clone()
        .unwrap_or_else(|| String::from(VERSION));
    let old_ref = existing_pin
        .as_ref()
        .map(|p| p.commit.clone())
        .or_else(|| first_workflow_ref(root));
    let new_ref = options
        .git_ref
        .clone()
        .or_else(|| matching_plugin_commit(root, &new_version))
        .or_else(|| old_ref.clone());

    let mut changes = Vec::new();
    let mut fixed_pin_paths = Vec::new();

    if let Some(text) = &config_text {
        let updated = rewrite_ratchet_toml_version(text, &new_version);
        if updated != *text {
            changes.push(UpgradeChange {
                path: String::from(CONFIG_FILENAME),
                summary: format!("bump ratchet_version from {old_version} to {new_version}"),
                before: Some(text.clone()),
                after: updated,
            });
        }
    }

    if let Some(text) = &binding_text
        && let Some(target_ref) = &new_ref
    {
        let tree = computed_plugin_tree(root, target_ref);
        let updated =
            rewrite_binding_pin_with_tree(text, &new_version, target_ref, tree.as_deref());
        if updated != *text {
            fixed_pin_paths.push(String::from(BINDING_REL));
            changes.push(UpgradeChange {
                path: String::from(BINDING_REL),
                summary: format!(
                    "pin Ratchet plugin to {new_version} at {}",
                    &target_ref[..12]
                ),
                before: Some(text.clone()),
                after: updated,
            });
        }
    }

    if let Some(target_ref) = &new_ref {
        collect_workflow_changes(root, target_ref, &mut changes, &mut fixed_pin_paths);
    }

    let (newly_owed, pruned_owed, red_remaining) = reconcile_upgrade_owed(
        root,
        &new_version,
        &fixed_pin_paths,
        options.record_owed,
        &mut changes,
    );

    changes.sort_by(|a, b| {
        (a.path == BINDING_REL)
            .cmp(&(b.path == BINDING_REL))
            .then_with(|| a.path.cmp(&b.path))
    });

    if options.apply {
        apply_changes(root, &changes)?;
    }

    Ok(UpgradeReport {
        old_version,
        new_version,
        old_ref,
        new_ref,
        applied: options.apply,
        changes,
        newly_owed,
        pruned_owed,
        red_remaining,
    })
}

fn is_fail_closed_verification_finding(finding: &ConformanceFinding) -> bool {
    is_never_excused(&finding.rule, &finding.path)
        || matches!(
            finding.rule.as_str(),
            "outbound_call"
                | "markers"
                | "manifest"
                | "formal"
                | "formal_verification"
                | "anti_tautology"
                | "vacuous_tests"
                | "test_hygiene"
        )
        || (finding.rule == "bites" && finding.problem.contains("expect"))
        || finding.problem.contains("Synced:")
        || finding.problem.contains("vacuous")
        || finding.problem.contains("assertion-free")
}

fn reconcile_upgrade_owed(
    root: &Path,
    new_version: &str,
    fixed_pin_paths: &[String],
    record_owed: bool,
    changes: &mut Vec<UpgradeChange>,
) -> (Vec<OwedEntry>, Vec<OwedEntry>, Vec<ConformanceFinding>) {
    let conformance = run_conformance(root);
    let triggers_report = scan_repo_triggers(root);
    let ledger = read_ledger(root);

    let mut active_keys: Vec<OwedKey> = Vec::new();
    let mut candidate_add_keys: Vec<OwedKey> = Vec::new();
    let mut red_remaining = Vec::new();

    for finding in &conformance.findings {
        if finding.rule == owed::OWN_RULE {
            continue;
        }
        if finding.rule == "plugin_pin" && fixed_pin_paths.contains(&finding.path) {
            continue;
        }
        let key = finding.key();
        active_keys.push(key.clone());
        if !finding.owed {
            if !record_owed || is_fail_closed_verification_finding(finding) {
                red_remaining.push(finding.clone());
            } else {
                candidate_add_keys.push(key);
            }
        }
    }

    for trig in &triggers_report.owed {
        let problem = format!(
            "gate '{}' is owed because `{}` fired",
            trig.question, trig.trigger
        );
        let key = (
            String::from("triggers"),
            String::from(BINDING_REL),
            problem.clone(),
        );
        active_keys.push(key.clone());
        let already_recorded = ledger.entries.iter().any(|e| e.key() == key);
        if !already_recorded {
            if !record_owed || trig.trigger.contains("code:outbound-call") {
                red_remaining.push(ConformanceFinding::new("triggers", BINDING_REL, problem));
            } else {
                candidate_add_keys.push(key);
            }
        }
    }

    let (next_entries, newly_owed, pruned_owed) = if ledger.problems.is_empty() {
        reconcile_entries(
            &ledger.entries,
            &active_keys,
            &candidate_add_keys,
            new_version,
        )
    } else {
        (ledger.entries, Vec::new(), Vec::new())
    };

    if !newly_owed.is_empty() || !pruned_owed.is_empty() {
        let before = fs::read_to_string(root.join(LEDGER_REL)).ok();
        let after = render_ledger(&next_entries);
        let mut parts = Vec::new();
        if !newly_owed.is_empty() {
            parts.push(format!(
                "record {} newly owed item(s) since {new_version}",
                newly_owed.len()
            ));
        }
        if !pruned_owed.is_empty() {
            parts.push(format!("prune {} resolved owed item(s)", pruned_owed.len()));
        }
        changes.push(UpgradeChange {
            path: String::from(LEDGER_REL),
            summary: parts.join("; "),
            before,
            after,
        });
    }
    (newly_owed, pruned_owed, red_remaining)
}

fn apply_changes(root: &Path, changes: &[UpgradeChange]) -> Result<(), String> {
    for change in changes {
        let target = root.join(&change.path);
        let parent = target.parent().unwrap_or(root);
        fs::create_dir_all(parent)
            .map_err(|err| format!("failed to create {}: {err}", parent.display()))?;
        fs::write(&target, &change.after)
            .map_err(|err| format!("failed to write {}: {err}", target.display()))?;
    }
    Ok(())
}

fn detect_old_version(config_path: &Path, pin_version: Option<&str>) -> String {
    if let Some(v) = pin_version {
        return v.to_owned();
    }
    if let Ok(cfg) = RatchetConfig::load(config_path)
        && !cfg.project.ratchet_version.is_empty()
    {
        return cfg.project.ratchet_version;
    }
    String::from("unpinned")
}

fn first_workflow_ref(root: &Path) -> Option<String> {
    let dir = root.join(WORKFLOWS_DIR);
    let entries = fs::read_dir(dir).ok()?;
    let mut paths: Vec<_> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if path.extension().and_then(|e| e.to_str()) != Some("yml") {
            continue;
        }
        if let Ok(text) = fs::read_to_string(&path)
            && let Some(found) = extract_ratchet_workflow_refs(&text)
                .into_iter()
                .find(|r| is_hex40(r))
        {
            return Some(found);
        }
    }
    None
}

#[must_use]
pub fn rewrite_ratchet_toml_version(text: &str, new_version: &str) -> String {
    let mut out = Vec::new();
    let mut in_project = false;
    let mut replaced = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_project = trimmed == "[project]";
        }
        if in_project
            && !replaced
            && trimmed.starts_with("ratchet_version")
            && trimmed.contains('=')
        {
            let indent_len = line.len() - line.trim_start().len();
            let indent = &line[..indent_len];
            out.push(format!("{indent}ratchet_version = \"{new_version}\""));
            replaced = true;
            continue;
        }
        out.push(line.to_owned());
    }
    let mut joined = out.join("\n");
    if text.ends_with('\n') {
        joined.push('\n');
    }
    joined
}

fn matching_plugin_commit(root: &Path, target_version: &str) -> Option<String> {
    let plugin_dir = crate::pipeline::records::resolve_plugin_dir(root)?;
    let plugin_json = fs::read_to_string(plugin_dir.join(".claude-plugin/plugin.json")).ok()?;
    let parsed = parse_json(&plugin_json).ok()?;
    let ver = parsed.get("version").and_then(JsonValue::as_str)?;
    if ver != target_version {
        return None;
    }
    let (file_commit, git_commit) = crate::pipeline::records::plugin_commits(&plugin_dir);
    file_commit.or(git_commit).filter(|s| is_hex40(s))
}

fn computed_plugin_tree(root: &Path, target_ref: &str) -> Option<String> {
    let plugin_dir = crate::pipeline::records::resolve_plugin_dir(root)?;
    let (file_commit, git_commit) = crate::pipeline::records::plugin_commits(&plugin_dir);
    let matches_ref =
        file_commit.as_deref() == Some(target_ref) || git_commit.as_deref() == Some(target_ref);
    matches_ref
        .then(|| crate::pipeline::records::plugin_tree_id(&plugin_dir))
        .flatten()
}

#[must_use]
pub fn rewrite_binding_pin(text: &str, new_version: &str, new_ref: &str) -> String {
    rewrite_binding_pin_with_tree(text, new_version, new_ref, None)
}

#[must_use]
pub fn rewrite_binding_pin_with_tree(
    text: &str,
    new_version: &str,
    new_ref: &str,
    computed_tree: Option<&str>,
) -> String {
    let existing = parse_plugin_pin(text);
    let tree = computed_tree.map(str::to_owned).or_else(|| {
        existing
            .filter(|pin| pin.commit == new_ref)
            .and_then(|pin| pin.tree)
    });
    let new_line = match tree {
        Some(t) => format!("- Ratchet plugin: {new_version} at {new_ref} tree {t}"),
        None => format!("- Ratchet plugin: {new_version} at {new_ref}"),
    };
    let mut replaced = false;
    let mut out: Vec<String> = Vec::new();
    for line in text.lines() {
        if !replaced && line.starts_with("- Ratchet plugin:") {
            out.push(new_line.clone());
            replaced = true;
        } else {
            out.push(line.to_owned());
        }
    }
    if !replaced {
        let mut inserted = Vec::new();
        let mut in_runner = false;
        let mut did_insert = false;
        for line in out {
            let is_heading = line.starts_with("## ");
            if in_runner && is_heading && !did_insert {
                inserted.push(new_line.clone());
                inserted.push(String::new());
                did_insert = true;
            }
            if line.trim() == "## Runner" {
                in_runner = true;
            }
            inserted.push(line);
        }
        if in_runner && !did_insert {
            inserted.push(String::new());
            inserted.push(new_line);
        }
        out = inserted;
    }
    let mut joined = out.join("\n");
    if text.ends_with('\n') {
        joined.push('\n');
    }
    joined
}

#[must_use]
pub fn rewrite_workflow_refs(text: &str, new_ref: &str) -> String {
    let mut out = Vec::new();
    let mut saw_ratchet_repo_block = false;
    for line in text.lines() {
        let updated = rewrite_workflow_line(line, new_ref, &mut saw_ratchet_repo_block);
        out.push(updated);
    }
    let mut joined = out.join("\n");
    if text.ends_with('\n') {
        joined.push('\n');
    }
    joined
}

fn rewrite_workflow_line(line: &str, new_ref: &str, saw_repo_block: &mut bool) -> String {
    let marker = "Simon-GitHub-Code/ratchet/.github/workflows/reusable-";
    if let Some(m_idx) = line.find(marker)
        && let Some(at_rel) = line[m_idx..].find('@')
    {
        let rev_start = m_idx + at_rel + 1;
        let rev_len = line[rev_start..]
            .find(|c: char| c.is_whitespace() || matches!(c, '#' | '"' | '\''))
            .unwrap_or(line.len() - rev_start);
        *saw_repo_block = false;
        return format!(
            "{}{}{}",
            &line[..rev_start],
            new_ref,
            &line[rev_start + rev_len..]
        );
    }
    let trimmed = line.trim();
    if trimmed.starts_with("ratchet_ref:")
        && let Some(colon) = line.find("ratchet_ref:")
    {
        let after = &line[colon + "ratchet_ref:".len()..];
        let trimmed_after = after.trim_start();
        let ws_len = after.len() - trimmed_after.len();
        let quote = trimmed_after
            .chars()
            .next()
            .filter(|&c| c == '"' || c == '\'');
        let val_start = colon + "ratchet_ref:".len() + ws_len + usize::from(quote.is_some());
        let val_len = line[val_start..]
            .find(|c: char| c.is_whitespace() || matches!(c, '#' | '"' | '\''))
            .unwrap_or(line.len() - val_start);
        *saw_repo_block = false;
        return format!(
            "{}{}{}",
            &line[..val_start],
            new_ref,
            &line[val_start + val_len..]
        );
    }
    if line.contains("Simon-GitHub-Code/ratchet") && line.contains("ref:") {
        *saw_repo_block = false;
        return rewrite_inline_ref(line, new_ref);
    }
    if line.contains("repository:") && line.contains("Simon-GitHub-Code/ratchet") {
        *saw_repo_block = true;
        return line.to_owned();
    }
    if *saw_repo_block && trimmed.starts_with("ref:") {
        *saw_repo_block = false;
        return rewrite_inline_ref(line, new_ref);
    }
    if trimmed.starts_with("- uses:") || trimmed.starts_with("uses:") {
        *saw_repo_block = false;
    }
    line.to_owned()
}

fn rewrite_inline_ref(line: &str, new_ref: &str) -> String {
    let ref_idx = line.find("ref:").unwrap_or(0);
    let after = &line[ref_idx + 4..];
    let trimmed = after.trim_start();
    let ws_len = after.len() - trimmed.len();
    let quote = trimmed.chars().next().filter(|&c| c == '"' || c == '\'');
    let val_start = ref_idx + 4 + ws_len + usize::from(quote.is_some());
    let val_len = line[val_start..]
        .find(|c: char| c.is_whitespace() || matches!(c, ',' | '}' | '#' | '"' | '\''))
        .unwrap_or(line.len() - val_start);
    format!(
        "{}{}{}",
        &line[..val_start],
        new_ref,
        &line[val_start + val_len..]
    )
}

fn collect_workflow_changes(
    root: &Path,
    new_ref: &str,
    changes: &mut Vec<UpgradeChange>,
    fixed_pin_paths: &mut Vec<String>,
) {
    let wf_dir = root.join(WORKFLOWS_DIR);
    let Ok(entries) = fs::read_dir(wf_dir) else {
        return;
    };
    let mut paths: Vec<_> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if path.extension().and_then(|e| e.to_str()) != Some("yml") || !path.is_file() {
            continue;
        }
        let text = fs::read_to_string(&path).unwrap_or_default();
        let updated = rewrite_workflow_refs(&text, new_ref);
        if updated != text {
            let file_name = path
                .file_name()
                .and_then(std::ffi::OsStr::to_str)
                .unwrap_or("");
            let rel = format!("{WORKFLOWS_DIR}/{file_name}");
            fixed_pin_paths.push(rel.clone());
            changes.push(UpgradeChange {
                path: rel,
                summary: format!(
                    "update pinned Simon-GitHub-Code/ratchet ref to {}",
                    &new_ref[..12]
                ),
                before: Some(text),
                after: updated,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::{
        UpgradeOptions, rewrite_binding_pin, rewrite_ratchet_toml_version, rewrite_workflow_refs,
        run_upgrade,
    };
    use crate::json::parse_json;
    use crate::owed::{OwedEntry, read_ledger, write_ledger};

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "ratchet-upgrade-{tag}-{}-{nanos}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    fn write(root: &Path, rel: &str, content: &str) {
        let target = root.join(rel);
        let _ = fs::create_dir_all(target.parent().unwrap_or(root));
        let _ = fs::write(target, content);
    }

    fn seed_upgrade_fixture(dir: &Path, old_sha: &str) {
        write(dir, "AGENTS.md", "# App\n\nload `ratchet:method`\n");
        write(
            dir,
            "ratchet.toml",
            "[project]\nname = \"demo\"\nratchet_version = \"0.28.0\"\nschema_version = 1\napplication_types = [\"cli\"]\nlifecycle = \"draft\"\nmerge = \"agent\"\ndefault_branch = \"main\"\n",
        );
        write(
            dir,
            "docs/process/binding.md",
            &format!(
                "# Binding\n\n## Runner\n\n- Ratchet plugin: 0.28.0 at {old_sha}\n\n## Gates\n\n| Question | Tool | Tier | Threshold source | Entry point |\n| --- | --- | --- | --- | --- |\n| bad config | later: code:config-read | 1 | `none` | `just cfg` |\n\n## Triggers\n\n| Kind | Paths | Pattern |\n| --- | --- | --- |\n| config-read | `src/**/*.rs` | `std::env::var` |\n"
            ),
        );
        write(
            dir,
            "src/main.rs",
            "fn main() { let _ = std::env::var(\"X\"); }\n",
        );
        write(
            dir,
            ".github/workflows/ci.yml",
            &format!(
                "name: ci\njobs:\n  ci:\n    uses: Simon-GitHub-Code/ratchet/.github/workflows/reusable-ci.yml@{old_sha}\n    with:\n      ratchet_ref: \"{old_sha}\"\n"
            ),
        );
        write(
            dir,
            ".github/workflows/weekly.yml",
            &format!(
                "name: weekly\njobs:\n  w:\n    steps:\n      - uses: actions/checkout@{old_sha}\n        with: {{ repository: Simon-GitHub-Code/ratchet, ref: \"{old_sha}\" }}\n"
            ),
        );
        assert!(
            write_ledger(
                dir,
                &[
                    OwedEntry::new(
                        "documents",
                        "docs/already-fixed.md",
                        "stale entry",
                        "0.27.0"
                    ),
                    OwedEntry::new(
                        "agent_instructions",
                        "AGENTS.md",
                        "has no '## Asking the owner' section; copy it from the template AGENTS.md",
                        "0.28.0"
                    ),
                ]
            )
            .is_ok()
        );
    }

    #[test]
    fn upgrade_dry_run_fails_closed_by_default_without_populating_owed() -> Result<(), String> {
        let old_sha = "1111111111111111111111111111111111111111";
        let new_sha = "2222222222222222222222222222222222222222";
        let dir = temp_dir("apply-dry");
        seed_upgrade_fixture(&dir, old_sha);

        let opts_dry = UpgradeOptions {
            apply: false,
            record_owed: false,
            version: Some(String::from("0.29.0")),
            git_ref: Some(String::from(new_sha)),
        };
        assert_eq!(opts_dry.clone(), opts_dry);
        assert!(format!("{opts_dry:?}").contains("UpgradeOptions"));
        let rep = run_upgrade(&dir, &opts_dry)?;
        assert_eq!(rep.clone(), rep);
        assert!(format!("{rep:?}").contains("UpgradeReport"));
        assert_eq!(rep.changes[0].clone(), rep.changes[0]);
        assert!(format!("{:?}", rep.changes[0]).contains("UpgradeChange"));
        assert!(!rep.applied);
        assert_eq!(rep.old_version, "0.28.0");
        assert_eq!(rep.new_version, "0.29.0");
        assert!(rep.changes.iter().any(|c| c.path == "ratchet.toml"));
        assert!(
            rep.changes
                .iter()
                .any(|c| c.path == "docs/process/binding.md")
        );
        assert!(
            rep.changes
                .iter()
                .any(|c| c.path == ".github/workflows/ci.yml")
        );
        assert!(
            rep.changes
                .iter()
                .any(|c| c.path == ".github/workflows/weekly.yml")
        );
        assert_eq!(rep.newly_owed.len(), 0);
        assert_eq!(rep.pruned_owed.len(), 1);
        assert_ne!(rep.red_remaining.len(), 0);
        assert!(rep.format_text().contains("Would write"));
        assert!(rep.format_text().contains("Red until fixed"));
        assert!(rep.format_text().contains("In plain words:"));
        assert!(parse_json(&rep.to_json()).is_ok());
        let on_disk = fs::read_to_string(dir.join("ratchet.toml")).unwrap_or_default();
        assert!(on_disk.contains("0.28.0"));

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn upgrade_record_owed_blocks_fail_closed_verification_findings() -> Result<(), String> {
        let old_sha = "1111111111111111111111111111111111111111";
        let new_sha = "2222222222222222222222222222222222222222";
        let dir = temp_dir("apply-record");
        seed_upgrade_fixture(&dir, old_sha);
        write(
            &dir,
            "quality/thresholds.toml",
            "[ceilings.change]\nproduct_lines = 500\n",
        );
        write(
            &dir,
            "quality/bites.toml",
            "[[bite]]\ngate = \"cfg\"\nname = \"missing-exp\"\n",
        );
        let opts_record = UpgradeOptions {
            apply: true,
            record_owed: true,
            version: Some(String::from("0.29.0")),
            git_ref: Some(String::from(new_sha)),
        };
        let rep2 = run_upgrade(&dir, &opts_record)?;
        assert!(rep2.applied);
        assert!(rep2.format_text().contains("Wrote"));
        assert!(parse_json(&rep2.to_json()).is_ok());
        assert!(
            rep2.red_remaining
                .iter()
                .any(|f| f.path == "quality/thresholds.toml" && f.problem.contains("product_lines"))
        );
        assert!(
            rep2.red_remaining
                .iter()
                .any(|f| f.rule == "bites" && f.problem.contains("expect"))
        );
        let ledger = read_ledger(&dir);
        assert!(
            !ledger
                .entries
                .iter()
                .any(|e| e.path == "quality/thresholds.toml" || e.rule == "bites")
        );
        assert!(
            ledger
                .entries
                .iter()
                .any(|e| e.rule == "triggers" && e.since == "0.29.0")
        );

        for (rule, path, problem) in [
            ("formal", "docs/process/binding.md", "- Synced: drifted"),
            ("anti_tautology", "tests/t.rs", "vacuous test"),
            ("custom", "docs/process/binding.md", "- Synced: missing"),
            ("custom", "tests/t.rs", "vacuous branch"),
            ("custom", "tests/t.rs", "assertion-free check"),
        ] {
            let finding = crate::conformance::ConformanceFinding::new(rule, path, problem);
            assert!(super::is_fail_closed_verification_finding(&finding));
        }

        let rep_idem = run_upgrade(&dir, &opts_record)?;
        assert_eq!(rep_idem.changes.len(), 0);

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn validates_errors_helpers_and_noop_upgrade() -> Result<(), String> {
        let dir = temp_dir("edge");
        let bad_ref = run_upgrade(
            &dir,
            &UpgradeOptions {
                apply: false,
                record_owed: false,
                version: None,
                git_ref: Some(String::from("not-a-sha")),
            },
        );
        assert!(bad_ref.is_err());

        let missing = run_upgrade(&dir, &UpgradeOptions::default());
        assert!(missing.is_err());

        let sha = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let sha2 = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        assert_eq!(
            rewrite_ratchet_toml_version("[project]\nratchet_version = \"0.1.0\"\n", "0.2.0"),
            "[project]\nratchet_version = \"0.2.0\"\n"
        );
        assert!(
            rewrite_binding_pin(
                &format!("## Runner\n\n- Ratchet plugin: 0.1.0 at {sha} tree {sha}\n"),
                "0.2.0",
                sha
            )
            .contains(&format!("0.2.0 at {sha} tree {sha}"))
        );
        assert!(
            rewrite_binding_pin("## Runner\n\n`just`\n\n## Gates\n", "0.2.0", sha)
                .contains(&format!("- Ratchet plugin: 0.2.0 at {sha}"))
        );
        assert!(
            rewrite_binding_pin("## Runner\n\n`just`\n", "0.2.0", sha)
                .contains(&format!("- Ratchet plugin: 0.2.0 at {sha}"))
        );
        let multiline_wf = format!(
            "steps:\n  - uses: actions/checkout@{sha}\n    with:\n      repository: Simon-GitHub-Code/ratchet\n      ref: {sha}\n  - uses: actions/setup-node@{sha}\n  - with:\n      ratchet_ref: '{sha}'\n"
        );
        let rewritten_wf = rewrite_workflow_refs(&multiline_wf, sha2);
        assert!(rewritten_wf.contains(&format!("ref: {sha2}")));
        assert!(rewritten_wf.contains(&format!("ratchet_ref: '{sha2}'")));

        write(
            &dir,
            "ratchet.toml",
            &format!(
                "[project]\nname = \"demo\"\nratchet_version = \"{}\"\nschema_version = 1\napplication_types = [\"cli\"]\nlifecycle = \"draft\"\nmerge = \"agent\"\ndefault_branch = \"main\"\n",
                crate::VERSION
            ),
        );
        write(&dir, "AGENTS.md", "load ratchet:method\n");
        let opts_noop = UpgradeOptions {
            apply: false,
            record_owed: false,
            version: None,
            git_ref: Some(String::from(sha)),
        };
        let noop = run_upgrade(&dir, &opts_noop)?;
        assert!(noop.plain_summary().contains("has nothing to change"));
        assert!(noop.format_text().contains("In plain words:"));
        let mut single_owed = noop;
        single_owed.newly_owed.push(OwedEntry::new(
            "triggers",
            "docs/process/binding.md",
            "later: x",
            "0.29.0",
        ));
        assert!(single_owed.plain_summary().contains("1 newly owed thing"));
        assert_eq!(
            rewrite_ratchet_toml_version("[project]\nratchet_version = \"0.1.0\"", "0.2.0"),
            "[project]\nratchet_version = \"0.2.0\""
        );
        assert!(rewrite_binding_pin("## Runner", "0.2.0", sha).contains("0.2.0"));
        assert_eq!(rewrite_workflow_refs("name: ci", sha), "name: ci");
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn unpinned_and_missing_ref_upgrade_paths() -> Result<(), String> {
        let sha = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let dir2 = temp_dir("edge2");
        write(&dir2, "AGENTS.md", "load ratchet:method\n");
        write(&dir2, "docs/process/binding.md", "## Runner\n## Gates\n");
        write(&dir2, ".github/workflows/README.txt", "ignored\n");
        write(
            &dir2,
            ".github/workflows/ci.yml",
            &format!(
                "name: ci\njobs:\n  c:\n    uses: Simon-GitHub-Code/ratchet/.github/workflows/reusable-ci.yml@{sha}\n"
            ),
        );
        write(&dir2, "docs/incidents/0001-a.md", "# a\n");
        write(&dir2, "docs/incidents/0002-b.md", "# b\n");
        write(&dir2, "quality/owed.toml", "broken = [[\n");
        let opts_edge = UpgradeOptions {
            apply: false,
            record_owed: false,
            version: Some(String::from("0.30.0")),
            git_ref: None,
        };
        let rep_edge = run_upgrade(&dir2, &opts_edge)?;
        assert_eq!(rep_edge.old_version, "unpinned");
        assert_eq!(rep_edge.new_ref.as_deref(), Some(sha));
        assert!(rep_edge.plain_summary().contains("things stop"));
        assert!(rep_edge.format_text().contains("Red until fixed"));
        assert!(parse_json(&rep_edge.to_json()).is_ok());

        let dir3 = temp_dir("edge3");
        write(&dir3, "AGENTS.md", "load ratchet:method\n");
        write(&dir3, "docs/process/binding.md", "## Gates\n");
        write(&dir3, ".github/workflows/plain.yml", "name: plain\n");
        let opts3 = UpgradeOptions {
            apply: false,
            record_owed: false,
            version: Some(String::from("0.30.0")),
            git_ref: None,
        };
        let rep3 = run_upgrade(&dir3, &opts3)?;
        assert!(rep3.new_ref.is_none());

        let _ = fs::remove_dir_all(&dir2);
        let _ = fs::remove_dir_all(&dir3);
        Ok(())
    }

    #[test]
    fn apply_changes_reports_parent_and_write_io_errors() {
        let bad_dir = temp_dir("apply-err");
        let _ = fs::write(bad_dir.join("blocked"), "file");
        let c1 = super::UpgradeChange {
            path: String::from("blocked/file.toml"),
            summary: String::from("test"),
            before: None,
            after: String::from("x"),
        };
        assert!(super::apply_changes(&bad_dir, &[c1]).is_err());
        let _ = fs::create_dir_all(bad_dir.join("is_a_dir"));
        let c2 = super::UpgradeChange {
            path: String::from("is_a_dir"),
            summary: String::from("test"),
            before: None,
            after: String::from("x"),
        };
        assert!(super::apply_changes(&bad_dir, &[c2]).is_err());

        // Exercise `apply_changes(...)?;` error propagation through `run_upgrade`
        let bad_upg = temp_dir("upg-apply-err");
        write(&bad_upg, "AGENTS.md", "load ratchet:method\n");
        write(
            &bad_upg,
            "ratchet.toml",
            "[project]\nname = \"d\"\nratchet_version = \"0.1.0\"\nschema_version = 1\napplication_types = [\"cli\"]\nlifecycle = \"draft\"\nmerge = \"agent\"\ndefault_branch = \"main\"\n",
        );
        let _ = fs::create_dir_all(bad_upg.join("quality/owed.toml"));
        write(&bad_upg, "docs/process/binding.md", "## Runner\n## Gates\n");
        assert!(
            run_upgrade(
                &bad_upg,
                &UpgradeOptions {
                    apply: true,
                    record_owed: true,
                    version: Some(String::from("0.29.0")),
                    git_ref: None,
                }
            )
            .is_err()
        );
        let _ = fs::remove_dir_all(&bad_dir);
        let _ = fs::remove_dir_all(&bad_upg);
    }

    #[test]
    fn prune_only_upgrade_drops_resolved_entries() -> Result<(), String> {
        let dir = temp_dir("prune-only");
        write(&dir, "AGENTS.md", "load ratchet:method\n");
        write(
            &dir,
            "ratchet.toml",
            &format!(
                "[project]\nname = \"demo\"\nratchet_version = \"{}\"\nschema_version = 1\napplication_types = [\"cli\"]\nlifecycle = \"draft\"\nmerge = \"agent\"\ndefault_branch = \"main\"\n",
                crate::VERSION
            ),
        );
        assert!(
            write_ledger(
                &dir,
                &[
                    OwedEntry::new("documents", "docs/old1.md", "gone1", "0.27.0"),
                    OwedEntry::new("documents", "docs/old2.md", "gone2", "0.27.0"),
                ]
            )
            .is_ok()
        );
        let pruned_only = run_upgrade(&dir, &UpgradeOptions::default())?;
        assert_eq!(pruned_only.newly_owed.len(), 0);
        assert_eq!(pruned_only.pruned_owed.len(), 2);
        assert!(
            pruned_only
                .plain_summary()
                .contains("Pruned 2 resolved owed entries")
        );
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn upgrade_preserves_and_computes_plugin_tree() -> Result<(), String> {
        let sha = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let sha2 = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let tree_old = "cccccccccccccccccccccccccccccccccccccccc";
        let rewritten_diff_ref = rewrite_binding_pin(
            &format!("## Runner\n\n- Ratchet plugin: 0.1.0 at {sha} tree {tree_old}\n"),
            "0.2.0",
            sha2,
        );
        assert!(rewritten_diff_ref.contains(&format!("- Ratchet plugin: 0.2.0 at {sha2}\n")));
        assert!(!rewritten_diff_ref.contains("tree"));

        let rewritten_same_ref = rewrite_binding_pin(
            &format!("## Runner\n\n- Ratchet plugin: 0.1.0 at {sha} tree {tree_old}\n"),
            "0.2.0",
            sha,
        );
        assert!(rewritten_same_ref.contains(&format!("0.2.0 at {sha} tree {tree_old}")));

        assert!(
            super::rewrite_binding_pin_with_tree(
                &format!("## Runner\n\n- Ratchet plugin: 0.1.0 at {sha}\n"),
                "0.2.0",
                sha2,
                Some(sha2),
            )
            .contains(&format!("0.2.0 at {sha2} tree {sha2}"))
        );

        let plug_repo = temp_dir("plug-tree");
        let plug_src = plug_repo.join("plugin");
        let _ = fs::create_dir_all(plug_src.join(".claude-plugin"));
        let _ = fs::write(
            plug_src.join(".claude-plugin/plugin.json"),
            "{\"version\":\"1.0.5\"}\n",
        );
        let _ = fs::write(plug_src.join(".claude-plugin/commit"), format!("{sha2}\n"));
        let _ = std::process::Command::new("git")
            .arg("-C")
            .arg(&plug_repo)
            .args(["init", "-q", "-b", "main"])
            .output();
        let _ = fs::write(
            plug_repo.join(".git/ratchet-plugin"),
            format!("{}\n", plug_src.display()),
        );
        let expected_tree = super::computed_plugin_tree(&plug_repo, sha2);
        assert!(expected_tree.is_some());
        assert!(super::computed_plugin_tree(&plug_repo, sha).is_none());

        write(&plug_repo, "AGENTS.md", "load `ratchet:method`\n");
        write(
            &plug_repo,
            "ratchet.toml",
            "[project]\nname = \"demo\"\nratchet_version = \"1.0.3\"\nschema_version = 1\napplication_types = [\"cli\"]\nlifecycle = \"draft\"\nmerge = \"agent\"\ndefault_branch = \"main\"\n",
        );
        write(
            &plug_repo,
            "docs/process/binding.md",
            &format!(
                "# Binding\n\n## Runner\n\n- Ratchet plugin: 1.0.3 at {sha} tree {tree_old}\n\n## Gates\n"
            ),
        );

        let mismatch_opts = UpgradeOptions {
            apply: false,
            record_owed: false,
            version: Some(String::from("1.0.6")),
            git_ref: None,
        };
        let mismatch_rep = run_upgrade(&plug_repo, &mismatch_opts)?;
        assert_eq!(mismatch_rep.new_ref.as_deref(), Some(sha));

        let auto_opts = UpgradeOptions {
            apply: true,
            record_owed: false,
            version: Some(String::from("1.0.5")),
            git_ref: None,
        };
        let auto_rep = run_upgrade(&plug_repo, &auto_opts)?;
        assert_eq!(auto_rep.new_ref.as_deref(), Some(sha2));
        let updated_binding =
            fs::read_to_string(plug_repo.join("docs/process/binding.md")).unwrap_or_default();
        assert!(updated_binding.contains(&format!(
            "- Ratchet plugin: 1.0.5 at {sha2} tree {}",
            expected_tree.as_deref().unwrap_or("")
        )));

        let sha3 = "dddddddddddddddddddddddddddddddddddddddd";
        let drop_tree_opts = UpgradeOptions {
            apply: true,
            record_owed: false,
            version: Some(String::from("1.0.6")),
            git_ref: Some(String::from(sha3)),
        };
        let drop_tree_rep = run_upgrade(&plug_repo, &drop_tree_opts)?;
        assert_eq!(drop_tree_rep.new_ref.as_deref(), Some(sha3));
        let dropped_binding =
            fs::read_to_string(plug_repo.join("docs/process/binding.md")).unwrap_or_default();
        assert!(dropped_binding.contains(&format!("- Ratchet plugin: 1.0.6 at {sha3}\n")));
        assert!(!dropped_binding.contains("tree"));

        let _ = fs::remove_dir_all(&plug_repo);
        Ok(())
    }
}
