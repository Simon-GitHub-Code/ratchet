use crate::attest::{
    DEFAULT_REVIEW_PUB_FILE, ReviewAttestation, VerifyReviewOptions, default_attestation_dir,
    load_key_32, review_attestation_path, verify_review_attestation,
};
use crate::config::{CONFIG_FILENAME, GateConfig, GuardConfig, RatchetConfig, glob_matches};
use crate::git::git_dirs;
use crate::json::{JsonValue, parse_json};
use crate::toml::{TomlValue, parse_toml};
use crate::triggers::{BINDING_REL, extract_markdown_section};
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::CommandExecutor;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeReadyReport {
    pub ready: bool,
    pub merge_policy: String,
    pub touched_guards: Vec<String>,
    pub gate_count: usize,
    pub reasons: Vec<String>,
}

impl MergeReadyReport {
    #[must_use]
    pub fn verdict_line(&self) -> &'static str {
        if self.ready {
            return "merge: agent";
        }
        let has_unproven = self.reasons.iter().any(|r| r.starts_with("unproven:"));
        let all_wait = self
            .reasons
            .iter()
            .all(|r| r.starts_with("unproven:") || r.starts_with("current:"));
        if has_unproven && all_wait {
            "merge: wait"
        } else {
            "merge: owner"
        }
    }

    #[must_use]
    pub fn format_workflow_text(&self) -> String {
        let mut out = format!("{}\n", self.verdict_line());
        for reason in &self.reasons {
            let _ = writeln!(out, "{reason}");
        }
        out
    }

    #[must_use]
    pub fn format_markdown_report(&self, head: &str) -> String {
        let short: String = head.chars().take(12).collect();
        let verdict = self.verdict_line();
        if self.ready {
            return format!(
                "<!-- ratchet:merge -->\n**{verdict}** at `{short}`: the merge judge found nothing to wait for.\n"
            );
        }
        let lead = if verdict == "merge: wait" {
            "Nothing here is the owner's to decide: the merge judge holds this pull request until what each reason waits for has happened"
        } else {
            "The merge judge leaves this pull request to the owner"
        };
        let mut out = format!("<!-- ratchet:merge -->\n**{verdict}** at `{short}`. {lead}:\n\n");
        for reason in &self.reasons {
            if let Some((code, text)) = reason.split_once(": ") {
                let _ = writeln!(out, "- `{code}`: {text}");
            } else {
                let _ = writeln!(out, "- {reason}");
            }
        }
        out
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        JsonValue::Object(vec![
            (String::from("ready"), JsonValue::Bool(self.ready)),
            (
                String::from("merge_policy"),
                JsonValue::Str(self.merge_policy.clone()),
            ),
            (
                String::from("touched_guards"),
                JsonValue::Array(
                    self.touched_guards
                        .iter()
                        .cloned()
                        .map(JsonValue::Str)
                        .collect(),
                ),
            ),
            (
                String::from("gate_count"),
                JsonValue::U64(self.gate_count as u64),
            ),
            (
                String::from("reasons"),
                JsonValue::Array(self.reasons.iter().cloned().map(JsonValue::Str).collect()),
            ),
        ])
        .to_json()
    }

    #[must_use]
    pub fn format_text(&self) -> String {
        let verdict = if self.ready {
            "agent-merge-ready"
        } else {
            "owner-review-required"
        };
        let mut out = format!(
            "merge-ready: {verdict} (policy={}, gates={})\n",
            self.merge_policy, self.gate_count
        );
        for reason in &self.reasons {
            let _ = writeln!(out, "  - {reason}");
        }
        out
    }
}

#[derive(Debug, Clone, Default)]
pub struct MergeReadyOptions {
    pub attestation: Option<PathBuf>,
    pub attestation_pubkey: Option<String>,
    pub attestation_dir: Option<PathBuf>,
    pub require_attestation: bool,
    pub target: Option<String>,
    pub current: bool,
    pub tier1: Option<String>,
    pub tier2: Option<String>,
    pub deep: Option<String>,
    pub pr_tier2: Option<String>,
    pub fixes_tier2: bool,
    pub report_path: Option<PathBuf>,
}

#[must_use]
pub fn load_config_or_manifest(root: &Path) -> Option<RatchetConfig> {
    if let Ok(cfg) = RatchetConfig::load(&root.join(CONFIG_FILENAME)) {
        return Some(cfg);
    }
    let manifest_path = root.join("guards/manifest.toml");
    let text = fs::read_to_string(&manifest_path).ok()?;
    let parsed = parse_toml(&text).ok()?;
    let mut cfg = RatchetConfig::default();
    if let Some(groups) = parsed.get("group").and_then(TomlValue::as_array) {
        for tbl in groups.iter().filter_map(TomlValue::as_table) {
            let name = tbl
                .get("name")
                .and_then(TomlValue::as_str)
                .unwrap_or("guard")
                .to_owned();
            let paths = tbl
                .get("paths")
                .and_then(TomlValue::as_string_list)
                .unwrap_or_default();
            let mode = tbl
                .get("edit")
                .and_then(TomlValue::as_str)
                .unwrap_or("deny")
                .to_owned();
            cfg.guards.push(GuardConfig {
                name,
                reason: String::new(),
                paths,
                mode,
            });
        }
    }
    cfg.gates.push(GateConfig {
        name: String::from("manifest"),
        question: String::from("guards"),
        tier: String::from("0"),
        command: String::from("true"),
        timeout_seconds: None,
        shards: None,
        paths: Vec::new(),
        tool: String::new(),
        resource_lock: None,
        depends_on: Vec::new(),
    });
    Some(cfg)
}

pub(super) fn check_deep_status(
    root: &Path,
    spec: &str,
    opts: &MergeReadyOptions,
    reasons: &mut Vec<String>,
) {
    let tier2_fixed = opts.fixes_tier2 && opts.pr_tier2.as_deref() == Some("green");
    match spec {
        "green" | "none" => return,
        "red" => {
            if !tier2_fixed {
                reasons.push(String::from("tier2: default branch tier 2 is red"));
            }
            return;
        }
        "wait" | "unproven" => {
            reasons.push(String::from(
                "unproven: default branch tip is not yet proven by tier 2",
            ));
            return;
        }
        _ => {}
    }
    let path = if Path::new(spec).is_absolute() {
        PathBuf::from(spec)
    } else {
        root.join(spec)
    };
    let Ok(raw) = fs::read_to_string(&path) else {
        reasons.push(format!("tier2: deep answer '{spec}' cannot be read"));
        return;
    };
    let Ok(val) = parse_json(&raw) else {
        reasons.push(format!("tier2: deep answer '{spec}' is not valid JSON"));
        return;
    };
    if let Some(status) = val.get("status").and_then(JsonValue::as_str) {
        check_deep_status(root, status, opts, reasons);
        return;
    }
    let Some(runs) = val.get("runs").and_then(JsonValue::as_array) else {
        reasons.push(String::from(
            "tier2: deep answer could not read forge runs for the default branch",
        ));
        return;
    };
    let mut saw_green = false;
    for run in runs {
        match run.get("state").and_then(JsonValue::as_str) {
            Some("red") => {
                if !tier2_fixed {
                    reasons.push(String::from("tier2: default branch tier 2 is red"));
                }
                return;
            }
            Some("green") => saw_green = true,
            _ => {}
        }
    }
    if !saw_green {
        let start = val
            .get("start")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .trim();
        let detail = if start.is_empty() {
            String::from("unproven: default branch tip is not yet proven by tier 2")
        } else {
            format!("unproven: {start}")
        };
        reasons.push(detail);
    }
}

#[must_use]
pub fn evaluate_merge_ready(
    config: &RatchetConfig,
    root: &Path,
    base: &str,
    head: &str,
    executor: &dyn CommandExecutor,
) -> MergeReadyReport {
    evaluate_merge_ready_with_options(
        config,
        root,
        base,
        head,
        &MergeReadyOptions::default(),
        executor,
    )
}

fn check_review_attestation(
    config: &RatchetConfig,
    root: &Path,
    head: &str,
    opts: &MergeReadyOptions,
    executor: &dyn CommandExecutor,
    reasons: &mut Vec<String>,
) {
    let active = opts.require_attestation
        || opts.attestation.is_some()
        || config.review_attestation.required;
    if !active {
        return;
    }
    let commit_out = executor.run_program("git", &["rev-parse", "--verify", "--quiet", head], root);
    let tree_ref = format!("{head}^{{tree}}");
    let tree_out = executor.run_program(
        "git",
        &["rev-parse", "--verify", "--quiet", &tree_ref],
        root,
    );
    let commit_sha = commit_out.stdout.trim();
    let tree_hash = tree_out.stdout.trim();
    if commit_out.exit_code != 0
        || tree_out.exit_code != 0
        || commit_sha.is_empty()
        || tree_hash.is_empty()
    {
        reasons.push(String::from(
            "review-attestation: could not resolve head commit or tree hash",
        ));
        return;
    }
    let att_dir = opts
        .attestation_dir
        .clone()
        .or_else(|| {
            config
                .review_attestation
                .attestation_dir
                .as_deref()
                .map(PathBuf::from)
        })
        .unwrap_or_else(default_attestation_dir);
    let repo_name = if config.project.name.trim().is_empty() {
        root.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("repo")
            .to_owned()
    } else {
        config.project.name.clone()
    };
    let att_path = opts
        .attestation
        .clone()
        .unwrap_or_else(|| review_attestation_path(&att_dir, &repo_name, tree_hash));
    let Ok(raw) = fs::read_to_string(&att_path) else {
        reasons.push(format!(
            "review-attestation: missing attestation at {}",
            att_path.display()
        ));
        return;
    };
    let att = match ReviewAttestation::parse_json(&raw) {
        Ok(parsed) => parsed,
        Err(err) => {
            reasons.push(format!("review-attestation: {err}"));
            return;
        }
    };
    let pubkey_spec = opts
        .attestation_pubkey
        .clone()
        .or_else(|| config.review_attestation.pubkey_path.clone())
        .or_else(|| {
            let candidate = att_dir.join(DEFAULT_REVIEW_PUB_FILE);
            candidate
                .is_file()
                .then(|| candidate.to_string_lossy().into_owned())
        });
    let Some(pk_spec) = pubkey_spec else {
        reasons.push(String::from(
            "review-attestation: no trusted reviewer public key configured",
        ));
        return;
    };
    let trusted_pubkey = match load_key_32(&pk_spec) {
        Ok(pk) => pk,
        Err(err) => {
            reasons.push(format!(
                "review-attestation: invalid trusted public key: {err}"
            ));
            return;
        }
    };
    let verification = verify_review_attestation(
        &att,
        &VerifyReviewOptions {
            expected_tree_hash: Some(tree_hash.to_owned()),
            expected_commit_sha: Some(commit_sha.to_owned()),
            trusted_pubkey: Some(trusted_pubkey),
            require_approve: true,
            expected_issuer: None,
            expected_subject: None,
        },
    );
    if !verification.valid {
        for err in verification.errors {
            reasons.push(format!("review-attestation: {err}"));
        }
    }
}

pub(super) struct MrGuardGroup {
    name: String,
    paths: Vec<String>,
    exclude: Vec<String>,
    additive: bool,
}

impl MrGuardGroup {
    fn matches(&self, path: &str, fold_case: bool) -> bool {
        let candidate = if fold_case {
            path.to_ascii_lowercase()
        } else {
            path.to_owned()
        };
        let included = self.paths.iter().any(|p| {
            let pat = if fold_case {
                p.to_ascii_lowercase()
            } else {
                p.clone()
            };
            glob_matches(&pat, &candidate)
        });
        let excluded = self.exclude.iter().any(|p| {
            let pat = if fold_case {
                p.to_ascii_lowercase()
            } else {
                p.clone()
            };
            glob_matches(&pat, &candidate)
        });
        included && !excluded
    }
}

pub(super) struct MrDoor {
    name: String,
    reason: String,
    paths: Vec<String>,
    on: String,
}

impl MrDoor {
    fn matches(&self, path: &str) -> bool {
        let lower = path.to_ascii_lowercase();
        self.paths
            .iter()
            .any(|p| glob_matches(p, path) || glob_matches(&p.to_ascii_lowercase(), &lower))
    }
}

pub(super) struct MrManifest {
    pub(super) groups: Vec<MrGuardGroup>,
    pub(super) doors: Vec<MrDoor>,
}

pub(super) fn mr_git(root: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

pub(super) fn mr_git_show(root: &Path, rev: &str, path: &str) -> Option<String> {
    mr_git(root, &["show", &format!("{rev}:{path}")])
}

fn mr_path_exists_at(root: &Path, rev: &str, path: &str) -> bool {
    Command::new("git")
        .args(["cat-file", "-e", &format!("{rev}:{path}")])
        .current_dir(root)
        .status()
        .is_ok_and(|s| s.success())
}

static MR_IDX_SEQ: AtomicUsize = AtomicUsize::new(0);

pub(super) fn mr_reviewed_tree(root: &Path, head: &str, record_rel: &str) -> Option<String> {
    let seq = MR_IDX_SEQ.fetch_add(1, Ordering::Relaxed);
    let idx_path =
        std::env::temp_dir().join(format!("ratchet-mr-idx-{}-{seq}", std::process::id()));
    let run_step = |args: &[&str]| -> Option<String> {
        let out = Command::new("git")
            .args(args)
            .env("GIT_INDEX_FILE", &idx_path)
            .current_dir(root)
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
    };
    let read_ok = run_step(&["read-tree", head]).is_some();
    let rm_ok =
        read_ok && run_step(&["update-index", "--force-remove", "--", record_rel]).is_some();
    let tree = if rm_ok {
        run_step(&["write-tree"])
    } else {
        None
    };
    let _ = fs::remove_file(&idx_path);
    tree.filter(|t| !t.is_empty())
}

pub(super) fn load_mr_manifest(root: &Path, base_sha: &str, config: &RatchetConfig) -> MrManifest {
    if let Some(raw) = mr_git_show(root, base_sha, "guards/manifest.toml")
        && let Ok(parsed) = parse_toml(&raw)
    {
        let groups = parsed
            .get("group")
            .and_then(TomlValue::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(TomlValue::as_table)
                    .map(|tbl| {
                        let edit = tbl
                            .get("edit")
                            .and_then(TomlValue::as_str)
                            .unwrap_or("deny");
                        MrGuardGroup {
                            name: tbl
                                .get("name")
                                .and_then(TomlValue::as_str)
                                .unwrap_or("guard")
                                .to_owned(),
                            paths: tbl
                                .get("paths")
                                .and_then(TomlValue::as_string_list)
                                .unwrap_or_default(),
                            exclude: tbl
                                .get("exclude")
                                .and_then(TomlValue::as_string_list)
                                .unwrap_or_default(),
                            additive: edit == "append",
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        let doors = parsed
            .get("door")
            .and_then(TomlValue::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(TomlValue::as_table)
                    .map(|tbl| MrDoor {
                        name: tbl
                            .get("name")
                            .and_then(TomlValue::as_str)
                            .unwrap_or("door")
                            .to_owned(),
                        reason: tbl
                            .get("reason")
                            .and_then(TomlValue::as_str)
                            .unwrap_or("one-way door")
                            .to_owned(),
                        paths: tbl
                            .get("paths")
                            .and_then(TomlValue::as_string_list)
                            .unwrap_or_default(),
                        on: tbl
                            .get("on")
                            .or_else(|| tbl.get("kind"))
                            .and_then(TomlValue::as_str)
                            .unwrap_or("change")
                            .to_owned(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        return MrManifest { groups, doors };
    }
    let groups = config
        .guards
        .iter()
        .map(|g| MrGuardGroup {
            name: g.name.clone(),
            paths: g.paths.clone(),
            exclude: Vec::new(),
            additive: matches!(g.mode.as_str(), "additive" | "append"),
        })
        .collect();
    MrManifest {
        groups,
        doors: Vec::new(),
    }
}

fn mr_diff_removes_lines(root: &Path, fork_sha: &str, head_sha: &str, path: &str) -> bool {
    let diff = mr_git(
        root,
        &[
            "--literal-pathspecs",
            "diff",
            "-U0",
            "--no-renames",
            fork_sha,
            head_sha,
            "--",
            path,
        ],
    )
    .unwrap_or_default();
    diff.lines()
        .any(|l| l.starts_with('-') && !l.starts_with("---"))
}

fn mr_is_valid_slug(slug: &str) -> bool {
    !slug.is_empty()
        && !slug.starts_with('-')
        && !slug.ends_with('-')
        && !slug.contains("--")
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn mr_verdict_slug(path: &str) -> Option<&str> {
    let rest = path.strip_prefix("docs/features/")?;
    let slug = rest.strip_suffix("/verdict.json")?;
    mr_is_valid_slug(slug).then_some(slug)
}

pub(super) fn mr_is_dispute_path(path: &str) -> bool {
    let Some(name) = path.strip_prefix("docs/disputes/") else {
        return false;
    };
    let Some(stem) = name.strip_suffix(".md") else {
        return false;
    };
    let bytes = stem.as_bytes();
    bytes.len() > 5
        && bytes[..4].iter().all(u8::is_ascii_digit)
        && bytes[4] == b'-'
        && bytes[5..]
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

pub(super) fn mr_is_adr_path(path: &str) -> bool {
    let Some(name) = path.strip_prefix("docs/adr/") else {
        return false;
    };
    let Some(stem) = name.strip_suffix(".md") else {
        return false;
    };
    let bytes = stem.as_bytes();
    bytes.len() > 5
        && bytes[..4].iter().all(u8::is_ascii_digit)
        && bytes[4] == b'-'
        && mr_is_valid_slug(&stem[5..])
}

pub(super) fn mr_is_pure_record_path(path: &str) -> bool {
    path == "GLOSSARY.md"
        || path == "docs/design-brief.md"
        || mr_is_adr_path(path)
        || (path.starts_with(".scratch/")
            && Path::new(path)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("md")))
        || (path.starts_with("docs/features/") && path.ends_with("/spec.md"))
}

pub(super) fn mr_extract_backticks(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find('`') {
        let after = &rest[start + 1..];
        let Some(end) = after.find('`') else {
            break;
        };
        let item = after[..end].trim();
        if !item.is_empty() {
            out.push(item.to_owned());
        }
        rest = &after[end + 1..];
    }
    out
}

fn mr_binding_stakes_and_events(binding: &str) -> (bool, Option<BTreeSet<String>>) {
    let mut high_consequence = false;
    let mut events: Option<BTreeSet<String>> = None;
    for line in binding.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("- Stakes:")
            && rest.trim().trim_matches('`').trim() == "high-consequence"
        {
            high_consequence = true;
        }
        if let Some(rest) = trimmed.strip_prefix("- Life events:") {
            let mut set = BTreeSet::new();
            for part in rest.split(',') {
                let tok = part.trim().trim_matches('`').trim();
                if !tok.is_empty() && tok != "none" {
                    set.insert(tok.to_owned());
                }
            }
            events = Some(set);
        }
    }
    (high_consequence, events)
}

pub(super) fn mr_test_path_globs(binding: &str) -> Vec<String> {
    let Some(section) = extract_markdown_section(binding, "## Test paths") else {
        return Vec::new();
    };
    for line in section.lines() {
        if let Some(rest) = line.trim().strip_prefix("- Tests:") {
            let plain = rest.trim().trim_matches('`').trim();
            if plain.to_ascii_lowercase().starts_with("none:") {
                return Vec::new();
            }
            return mr_extract_backticks(rest);
        }
    }
    Vec::new()
}

pub(super) fn mr_guard_reasons(
    root: &Path,
    fork_sha: &str,
    head_sha: &str,
    changed_files: &[String],
    manifest: &MrManifest,
    touched_guards: &mut BTreeSet<String>,
    reasons: &mut Vec<String>,
) {
    for path in changed_files {
        let direct = manifest.groups.iter().find(|g| g.matches(path, false));
        let group_info = if let Some(g) = direct {
            Some((g.name.as_str(), g.additive))
        } else if path == "guards/manifest.toml" {
            Some(("harness", false))
        } else {
            None
        };
        if let Some((name, additive)) = group_info {
            if additive {
                let kept = mr_path_exists_at(root, head_sha, path);
                let held = mr_path_exists_at(root, fork_sha, path);
                if !kept || (held && mr_diff_removes_lines(root, fork_sha, head_sha, path)) {
                    touched_guards.insert(format!("{name}:{path}"));
                    reasons.push(format!(
                        "guard: {path} ({name}): removes or modifies existing lines in an append-only guard path"
                    ));
                }
            } else {
                touched_guards.insert(format!("{name}:{path}"));
                reasons.push(format!("guard: {path} ({name})"));
            }
        } else if let Some(folded) = manifest.groups.iter().find(|g| g.matches(path, true)) {
            touched_guards.insert(format!("{}:{path}", folded.name));
            reasons.push(format!(
                "guard: {path} ({}): matches a guard pattern but for its case",
                folded.name
            ));
        }
    }
}

pub(super) fn mr_stakes_reasons(
    changed_files: &[String],
    binding_before: Option<&str>,
    binding_tip: Option<&str>,
    thresh_before: Option<&str>,
    thresh_tip: Option<&str>,
    reasons: &mut Vec<String>,
) {
    let high = [binding_before, binding_tip]
        .into_iter()
        .flatten()
        .any(|b| mr_binding_stakes_and_events(b).0);
    if !high {
        return;
    }
    let mut globs = Vec::new();
    for text in [binding_before, binding_tip].into_iter().flatten() {
        if let Some(section) = extract_markdown_section(text, "## Absolute paths") {
            globs.extend(mr_extract_backticks(&section));
        }
    }
    for text in [thresh_before, thresh_tip].into_iter().flatten() {
        if let Ok(parsed) = parse_toml(text) {
            for (lang, val) in &parsed {
                if lang == "ceilings" {
                    continue;
                }
                if let Some(cov) = val
                    .as_table()
                    .and_then(|t| t.get("coverage"))
                    .and_then(TomlValue::as_table)
                {
                    for group in cov.values().filter_map(TomlValue::as_table) {
                        if group.get("absolute").and_then(TomlValue::as_bool) == Some(true)
                            && let Some(paths) =
                                group.get("paths").and_then(TomlValue::as_string_list)
                        {
                            globs.extend(paths);
                        }
                    }
                }
            }
        }
    }
    let hits: Vec<&str> = changed_files
        .iter()
        .filter(|path| globs.iter().any(|g| glob_matches(g, path)))
        .map(String::as_str)
        .collect();
    if !hits.is_empty() {
        reasons.push(format!(
            "stakes: {}: touches an absolute path in a high-consequence repository, which is the owner's merge (ADR 0101)",
            hits.join(", ")
        ));
    }
}

fn mr_door_reasons(
    root: &Path,
    fork_sha: &str,
    head_sha: &str,
    changed_files: &[String],
    manifest: &MrManifest,
    doors_active: bool,
    reasons: &mut Vec<String>,
) {
    if !doors_active {
        return;
    }
    for path in changed_files {
        for door in manifest.doors.iter().filter(|d| d.matches(path)) {
            match door.on.as_str() {
                "rewrite" => {
                    if mr_path_exists_at(root, fork_sha, path) {
                        reasons.push(format!(
                            "door: {path} ({}): rewrites or deletes a file the default branch holds. {}",
                            door.name, door.reason
                        ));
                    }
                }
                "removal" => {
                    if mr_path_exists_at(root, fork_sha, path)
                        && (!mr_path_exists_at(root, head_sha, path)
                            || mr_diff_removes_lines(root, fork_sha, head_sha, path))
                    {
                        reasons.push(format!(
                            "door: {path} ({}): removes or alters content the default branch holds. {}",
                            door.name, door.reason
                        ));
                    }
                }
                _ => {
                    reasons.push(format!("door: {path} ({}): {}", door.name, door.reason));
                }
            }
        }
    }
}

pub(super) fn mr_size_reasons(
    root: &Path,
    fork_sha: &str,
    head_sha: &str,
    binding_before: Option<&str>,
    binding_tip: Option<&str>,
    thresh_before: Option<&str>,
    reasons: &mut Vec<String>,
) {
    let deployed = [binding_before, binding_tip]
        .into_iter()
        .flatten()
        .any(|b| {
            mr_binding_stakes_and_events(b)
                .1
                .is_some_and(|e| e.contains("deployed"))
        });
    if !deployed {
        return;
    }
    let Some(parsed) = thresh_before.and_then(|t| parse_toml(t).ok()) else {
        return;
    };
    let Some(change_tbl) = parsed
        .get("ceilings")
        .and_then(TomlValue::as_table)
        .and_then(|c| c.get("change"))
        .and_then(TomlValue::as_table)
    else {
        return;
    };
    let max_files = change_tbl
        .get("product_files")
        .and_then(TomlValue::as_i64)
        .and_then(|n| usize::try_from(n).ok());
    let max_lines = change_tbl
        .get("product_lines")
        .and_then(TomlValue::as_i64)
        .and_then(|n| usize::try_from(n).ok());
    if max_files.is_none() && max_lines.is_none() {
        return;
    }
    let test_globs = binding_before.map(mr_test_path_globs).unwrap_or_default();
    let numstat = mr_git(
        root,
        &["diff", "--numstat", "--no-renames", fork_sha, head_sha],
    )
    .unwrap_or_default();
    let mut product_files = 0usize;
    let mut product_added = 0usize;
    let mut product_deleted = 0usize;
    for (a, d, path) in numstat.lines().filter_map(|line| {
        let mut parts = line.splitn(3, '\t');
        Some((parts.next()?, parts.next()?, parts.next()?))
    }) {
        if mr_verdict_slug(path).is_some()
            || mr_is_pure_record_path(path)
            || mr_is_dispute_path(path)
            || test_globs.iter().any(|g| glob_matches(g, path))
        {
            continue;
        }
        product_files += 1;
        product_added += a.parse::<usize>().unwrap_or(0);
        product_deleted += d.parse::<usize>().unwrap_or(0);
    }
    if product_files > 0 && product_added <= product_deleted {
        return;
    }
    if let Some(limit) = max_files
        && product_files > limit
    {
        reasons.push(format!(
            "size: product files: {product_files} changed, over autonomous ceiling {limit}; the owner merges changes past the autonomous ceiling (ADR 0124)"
        ));
    }
    if let Some(limit) = max_lines
        && product_added > limit
    {
        reasons.push(format!(
            "size: product lines: {product_added} added, over autonomous ceiling {limit}; the owner merges changes past the autonomous ceiling (ADR 0124)"
        ));
    }
}

fn mr_dispute_reasons(
    root: &Path,
    head_sha: &str,
    changed_files: &[String],
    reasons: &mut Vec<String>,
) {
    let changed_set: BTreeSet<&str> = changed_files.iter().map(String::as_str).collect();
    for path in changed_files {
        if mr_is_dispute_path(path) {
            reasons.push(format!(
                "dispute: {path}: the change adds or edits a dispute, and the owner decides one"
            ));
        }
    }
    let listed = mr_git(
        root,
        &[
            "ls-tree",
            "-r",
            "--name-only",
            head_sha,
            "--",
            "docs/disputes",
        ],
    )
    .unwrap_or_default();
    for path in listed.lines().map(str::trim).filter(|p| !p.is_empty()) {
        if !mr_is_dispute_path(path) || changed_set.contains(path) {
            continue;
        }
        let text = mr_git_show(root, head_sha, path).unwrap_or_default();
        let status = text
            .lines()
            .find_map(|l| l.trim().strip_prefix("- Status:").map(str::trim))
            .unwrap_or("open");
        if matches!(status, "upheld" | "rejected") {
            continue;
        }
        let named: Vec<&str> = changed_files
            .iter()
            .filter(|touched| text.contains(touched.as_str()))
            .map(String::as_str)
            .collect();
        if !named.is_empty() {
            reasons.push(format!(
                "dispute: {path} is open and names {}",
                named.join(", ")
            ));
        }
    }
}

fn mr_json_string_list(val: Option<&JsonValue>) -> Option<Vec<&str>> {
    let arr = val?.as_array()?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        out.push(item.as_str()?);
    }
    Some(out)
}

fn mr_verdict_reasons(
    root: &Path,
    head_sha: &str,
    changed_files: &[String],
    require_verdict: bool,
    reasons: &mut Vec<String>,
) {
    let found: Vec<(&str, &str)> = changed_files
        .iter()
        .filter_map(|p| mr_verdict_slug(p).map(|slug| (p.as_str(), slug)))
        .collect();
    if found.is_empty() {
        if !require_verdict {
            return;
        }
        let all_records =
            !changed_files.is_empty() && changed_files.iter().all(|p| mr_is_pure_record_path(p));
        if all_records {
            for path in changed_files.iter().filter(|p| mr_is_adr_path(p)) {
                reasons.push(format!(
                    "record: {path} records a decision. Yours to agree."
                ));
            }
        } else {
            reasons.push(String::from(
                "record: no verdict record (docs/features/<slug>/verdict.json) is part of the change, so it is not the product of the pipeline",
            ));
        }
        return;
    }
    if found.len() > 1 {
        let names: Vec<&str> = found.iter().map(|(p, _)| *p).collect();
        reasons.push(format!(
            "record: the change touches {} verdict records ({}), and one change carries one",
            found.len(),
            names.join(", ")
        ));
        return;
    }
    let (vpath, expected_slug) = found[0];
    let parsed = mr_git_show(root, head_sha, vpath)
        .and_then(|raw| parse_json(&raw).ok())
        .filter(|v| v.as_object().is_some());
    let Some(data) = parsed else {
        reasons.push(format!("record: {vpath} is gone or is not a JSON object"));
        return;
    };
    if data.get("slug").and_then(JsonValue::as_str) != Some(expected_slug) {
        reasons.push(format!(
            "record: {vpath}: it names the feature {:?} and sits under '{expected_slug}'",
            data.get("slug").and_then(JsonValue::as_str)
        ));
    }
    let actual_tree = mr_reviewed_tree(root, head_sha, vpath);
    if actual_tree.is_none()
        || data.get("tree").and_then(JsonValue::as_str) != actual_tree.as_deref()
    {
        reasons.push(format!(
            "record: {vpath}: tree hash does not match the head's tree without the record: a commit came after the review, or the record is another change's"
        ));
    }
    if data.get("verdict").and_then(JsonValue::as_str) != Some("approve") {
        reasons.push(format!(
            "record: {vpath}: its verdict is {:?}, not 'approve'",
            data.get("verdict").and_then(JsonValue::as_str)
        ));
    }
    for (key, what) in [
        ("unresolved", "unresolved blocker or major finding"),
        ("openQuestions", "open question"),
    ] {
        match mr_json_string_list(data.get(key)) {
            None => reasons.push(format!(
                "record: {vpath}: its `{key}` is not a list of texts"
            )),
            Some(items) if !items.is_empty() => reasons.push(format!(
                "record: {vpath}: {} {what}(s): {}",
                items.len(),
                items.join("; ")
            )),
            Some(_) => {}
        }
    }
    let planned_guards = mr_json_string_list(data.get("guardEdits")).unwrap_or_default();
    if data.get("mergeRoute").and_then(JsonValue::as_str) == Some("owner")
        || !planned_guards.is_empty()
    {
        reasons.push(format!(
            "record: {vpath}: routed to merge: owner for planned guard edits"
        ));
    }
}

pub(super) fn mr_is_assertion_line(line: &str) -> bool {
    let s = line.trim();
    if s.is_empty()
        || s.starts_with('#')
        || s.starts_with("//")
        || s.starts_with("/*")
        || s.starts_with('*')
        || s.starts_with("import ")
        || s.starts_with("from ")
        || s.starts_with("use ")
    {
        return false;
    }
    s.contains("assert")
        || s.contains("expect(")
        || s.contains("toBe")
        || s.contains("toEqual")
        || s.contains("toThrow")
        || s.contains("==")
        || s.contains("!=")
}

fn mr_test_tamper_reasons(
    root: &Path,
    fork_sha: &str,
    head_sha: &str,
    changed_files: &[String],
    binding_before: Option<&str>,
    reasons: &mut Vec<String>,
) {
    let globs = binding_before.map(mr_test_path_globs).unwrap_or_default();
    if globs.is_empty() {
        return;
    }
    let mut tampered = Vec::new();
    for path in changed_files {
        if !globs.iter().any(|g| glob_matches(g, path)) || !mr_path_exists_at(root, fork_sha, path)
        {
            continue;
        }
        if !mr_path_exists_at(root, head_sha, path) {
            tampered.push(path.as_str());
            continue;
        }
        let diff = mr_git(
            root,
            &[
                "--literal-pathspecs",
                "diff",
                "-U0",
                "--no-renames",
                fork_sha,
                head_sha,
                "--",
                path,
            ],
        )
        .unwrap_or_default();
        if diff
            .lines()
            .any(|l| l.starts_with('-') && !l.starts_with("---") && mr_is_assertion_line(&l[1..]))
        {
            tampered.push(path.as_str());
        }
    }
    if !tampered.is_empty() {
        reasons.push(format!(
            "test-contract-change: {}: modifies or deletes pre-existing test assertion(s) or test file(s); the owner merges test-contract changes (ADR 0125)",
            tampered.join(", ")
        ));
    }
}

fn evaluate_merge_ready_real_git(
    config: &RatchetConfig,
    root: &Path,
    base: &str,
    head: &str,
    touched_guards: &mut BTreeSet<String>,
    reasons: &mut Vec<String>,
) {
    let Some(base_sha) = mr_git(
        root,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{base}^{{commit}}"),
        ],
    )
    .map(|s| s.trim().to_owned())
    .filter(|s| !s.is_empty()) else {
        reasons.push(format!(
            "refs: `{base}` names no commit here, so there is nothing to judge"
        ));
        return;
    };
    let Some(head_sha) = mr_git(
        root,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{head}^{{commit}}"),
        ],
    )
    .map(|s| s.trim().to_owned())
    .filter(|s| !s.is_empty()) else {
        reasons.push(format!(
            "refs: `{head}` names no commit here, so there is nothing to judge"
        ));
        return;
    };
    let Some(fork_sha) = mr_git(root, &["merge-base", &base_sha, &head_sha])
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
    else {
        reasons.push(format!(
            "refs: `{base}` and `{head}` share no history the judge can read"
        ));
        return;
    };
    let listed = mr_git(
        root,
        &[
            "diff",
            "--name-only",
            "--no-renames",
            "-z",
            &fork_sha,
            &head_sha,
        ],
    )
    .unwrap_or_default();
    let mut changed_files: Vec<String> = listed
        .split('\0')
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .collect();
    changed_files.sort();

    let manifest = load_mr_manifest(root, &base_sha, config);
    let binding_before = mr_git_show(root, &fork_sha, BINDING_REL);
    let binding_tip = mr_git_show(root, &base_sha, BINDING_REL);
    let thresh_before = mr_git_show(root, &fork_sha, "quality/thresholds.toml");
    let thresh_tip = mr_git_show(root, &base_sha, "quality/thresholds.toml");

    let high_consequence = [binding_before.as_deref(), binding_tip.as_deref()]
        .into_iter()
        .flatten()
        .any(|b| mr_binding_stakes_and_events(b).0);
    let doors_active = high_consequence
        || [binding_before.as_deref(), binding_tip.as_deref()]
            .into_iter()
            .flatten()
            .any(|b| {
                mr_binding_stakes_and_events(b)
                    .1
                    .is_none_or(|e| e.contains("deployed") || e.contains("irreplaceable-data"))
            });
    let require_verdict =
        binding_tip.is_some() || mr_path_exists_at(root, &base_sha, CONFIG_FILENAME);

    mr_guard_reasons(
        root,
        &fork_sha,
        &head_sha,
        &changed_files,
        &manifest,
        touched_guards,
        reasons,
    );
    mr_stakes_reasons(
        &changed_files,
        binding_before.as_deref(),
        binding_tip.as_deref(),
        thresh_before.as_deref(),
        thresh_tip.as_deref(),
        reasons,
    );
    mr_size_reasons(
        root,
        &fork_sha,
        &head_sha,
        binding_before.as_deref(),
        binding_tip.as_deref(),
        thresh_before.as_deref(),
        reasons,
    );
    mr_door_reasons(
        root,
        &fork_sha,
        &head_sha,
        &changed_files,
        &manifest,
        doors_active,
        reasons,
    );
    mr_dispute_reasons(root, &head_sha, &changed_files, reasons);
    mr_verdict_reasons(root, &head_sha, &changed_files, require_verdict, reasons);
    mr_test_tamper_reasons(
        root,
        &fork_sha,
        &head_sha,
        &changed_files,
        binding_before.as_deref(),
        reasons,
    );
}

fn normalize_branch_ref(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed
        .strip_prefix("refs/remotes/origin/")
        .or_else(|| trimmed.strip_prefix("refs/heads/"))
        .or_else(|| trimmed.strip_prefix("origin/"))
        .unwrap_or(trimmed)
}

pub(super) fn is_default_base_ref(root: &Path, candidate: &str) -> bool {
    let branch = normalize_branch_ref(candidate);
    if matches!(branch, "main" | "master" | "trunk") {
        return true;
    }
    if git_dirs(root).is_some()
        && let Some(sym) = mr_git(
            root,
            &[
                "symbolic-ref",
                "--quiet",
                "--short",
                "refs/remotes/origin/HEAD",
            ],
        )
    {
        let origin_default = normalize_branch_ref(&sym);
        if !origin_default.is_empty() && branch == origin_default {
            return true;
        }
    }
    false
}

fn default_branch_ref(root: &Path) -> Option<String> {
    git_dirs(root)?;
    let mut candidates: Vec<String> = mr_git(
        root,
        &[
            "symbolic-ref",
            "--quiet",
            "--short",
            "refs/remotes/origin/HEAD",
        ],
    )
    .map(|sym| sym.trim().to_owned())
    .filter(|s| !s.is_empty())
    .into_iter()
    .collect();
    for name in [
        "origin/main",
        "main",
        "origin/master",
        "master",
        "origin/trunk",
        "trunk",
    ] {
        candidates.push(String::from(name));
    }
    for cand in candidates {
        let rev = format!("{cand}^{{commit}}");
        if mr_git(root, &["rev-parse", "--verify", "--quiet", &rev]).is_some() {
            return Some(cand);
        }
    }
    None
}

pub(super) fn is_hex_base_on_default_branch(root: &Path, sha: &str) -> bool {
    let Some(default_ref) = default_branch_ref(root) else {
        return false;
    };
    mr_git(root, &["merge-base", "--is-ancestor", sha, &default_ref]).is_some()
}

#[derive(Clone, Copy)]
pub(super) struct GitHubBaseEnv<'a> {
    pub(super) event: Option<&'a str>,
    pub(super) base_ref: Option<&'a str>,
    pub(super) workspace: Option<&'a str>,
}

pub(super) fn github_env_applies_to_root(root: &Path, gh_workspace: Option<&str>) -> bool {
    let Some(ws) = gh_workspace.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    let root_canon = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let ws_canon = fs::canonicalize(ws).unwrap_or_else(|_| PathBuf::from(ws));
    root_canon.starts_with(&ws_canon)
}

pub(super) fn check_non_default_base_reasons(
    root: &Path,
    base: &str,
    target: Option<&str>,
    gh: GitHubBaseEnv<'_>,
    reasons: &mut Vec<String>,
) {
    if let Some(t) = target.map(str::trim).filter(|s| !s.is_empty())
        && !is_default_base_ref(root, t)
    {
        reasons.push(format!(
            "non-default-base: pull request targets stacked branch '{t}'; retarget to default branch before merging"
        ));
    }
    let trimmed_base = base.trim();
    if !trimmed_base.is_empty() {
        let base_is_default = if crate::ci_ops::is_hex_commit(trimmed_base) {
            is_hex_base_on_default_branch(root, trimmed_base)
        } else {
            is_default_base_ref(root, trimmed_base)
        };
        if !base_is_default {
            reasons.push(format!(
                "non-default-base: merge-ready evaluated against stacked base '{trimmed_base}'; verify against default branch before merging"
            ));
        }
    }
    if github_env_applies_to_root(root, gh.workspace)
        && matches!(gh.event, Some("pull_request" | "pull_request_target"))
        && let Some(gh_b) = gh.base_ref.map(str::trim).filter(|s| !s.is_empty())
        && !is_default_base_ref(root, gh_b)
    {
        reasons.push(format!(
            "non-default-base: GITHUB_BASE_REF targets stacked branch '{gh_b}'; retarget to default branch before merging"
        ));
    }
}

#[must_use]
pub fn evaluate_merge_ready_with_options(
    config: &RatchetConfig,
    root: &Path,
    base: &str,
    head: &str,
    opts: &MergeReadyOptions,
    executor: &dyn CommandExecutor,
) -> MergeReadyReport {
    let mut touched_guards = BTreeSet::new();
    let mut reasons = Vec::new();
    if config.project.merge == "owner" {
        reasons.push(String::from("project.merge policy is set to 'owner'"));
    }
    if config.gates.is_empty() {
        reasons.push(String::from("no gates defined in ratchet.toml"));
    }
    let gh_event = std::env::var("GITHUB_EVENT_NAME").ok();
    let gh_base_ref = std::env::var("GITHUB_BASE_REF").ok();
    let gh_workspace = std::env::var("GITHUB_WORKSPACE").ok();
    check_non_default_base_reasons(
        root,
        base,
        opts.target.as_deref(),
        GitHubBaseEnv {
            event: gh_event.as_deref(),
            base_ref: gh_base_ref.as_deref(),
            workspace: gh_workspace.as_deref(),
        },
        &mut reasons,
    );
    if git_dirs(root).is_some() {
        evaluate_merge_ready_real_git(config, root, base, head, &mut touched_guards, &mut reasons);
    } else {
        let range = format!("{base}...{head}");
        let diff = executor.run_program("git", &["diff", "--name-only", &range], root);
        let mut changed_files: Vec<String> = if diff.exit_code == 0 {
            diff.stdout
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_owned)
                .collect()
        } else {
            let fallback = executor.run_program("git", &["diff", "--name-only", base, head], root);
            fallback
                .stdout
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_owned)
                .collect()
        };
        changed_files.sort();
        for file in &changed_files {
            for guard in &config.guards {
                if guard.paths.iter().any(|p| glob_matches(p, file)) {
                    touched_guards.insert(format!("{}:{file}", guard.name));
                }
            }
        }
        if !touched_guards.is_empty() {
            reasons.push(format!(
                "diff touches {} guarded path(s)",
                touched_guards.len()
            ));
        }
    }
    if let Some(target) = opts.target.as_deref() {
        let expected_base = base.strip_prefix("origin/").unwrap_or(base);
        if target != expected_base {
            reasons.push(format!(
                "target: pull request targets '{target}', not '{expected_base}'"
            ));
        }
    }
    if opts.current {
        let anc = executor.run_program("git", &["merge-base", "--is-ancestor", base, head], root);
        if anc.exit_code != 0 {
            reasons.push(format!("current: branch is behind '{base}'"));
        }
    }
    if opts.tier1.as_deref() == Some("red") {
        reasons.push(String::from("tier1: default branch tier 1 is red"));
    }
    if opts.tier2.as_deref() == Some("red")
        && !(opts.fixes_tier2 && opts.pr_tier2.as_deref() == Some("green"))
    {
        reasons.push(String::from("tier2: default branch tier 2 is red"));
    }
    if let Some(deep) = opts.deep.as_deref() {
        check_deep_status(root, deep, opts, &mut reasons);
    }
    check_review_attestation(config, root, head, opts, executor, &mut reasons);

    let ready = reasons.is_empty();
    MergeReadyReport {
        ready,
        merge_policy: config.project.merge.clone(),
        touched_guards: touched_guards.into_iter().collect(),
        gate_count: config.gates.len(),
        reasons,
    }
}
