#[allow(clippy::wildcard_imports)]
use super::*;
use crate::config::{CONFIG_FILENAME, RatchetConfig, glob_matches};
use crate::gates::{base_commit, check_expires_markers};
use crate::toml::{TomlValue, parse_toml};
use crate::triggers::{
    BINDING_REL, find_outbound_call_evidence, format_listing, unbound_outbound_call_rows,
};
use std::fs;
use std::path::Path;

pub(super) fn check_justfile(
    root: &Path,
    justfile: &str,
    has_binding: bool,
    findings: &mut Vec<ConformanceFinding>,
) {
    let recipes = parse_justfile_recipes(justfile);
    let vars = parse_justfile_vars(justfile);
    if has_binding {
        for var in ["tier0_gates", "tier1_gates"] {
            if !vars.contains_key(var) {
                findings.push(ConformanceFinding::new(
                    "tier_lists",
                    "justfile",
                    format!("missing required tier gate list variable `{var}`"),
                ));
            }
        }
    }
    for (var, recipe) in [("tier1_sharded", "bite"), ("tier2_sharded", "bite-all")] {
        if vars
            .get(var)
            .is_some_and(|v| v.split_whitespace().any(|tok| tok == recipe))
            && recipes.contains(recipe)
        {
            let body = extract_justfile_recipe_body(justfile, recipe);
            if !body.contains("--shard") {
                findings.push(ConformanceFinding::new(
                    "bite_sharding",
                    "justfile",
                    format!("`{recipe}` is in `{var}`, but its recipe does not pass `--shard`"),
                ));
            }
        }
    }
    if recipes.contains("coverage") {
        let body = extract_justfile_recipe_body(justfile, "coverage");
        let calls_cov = body.contains("coverage_groups.py") || body.contains("coverage-groups");
        if calls_cov && !body.contains("--check-unrecorded") && has_absolute_coverage_group(root) {
            findings.push(ConformanceFinding::new(
                "floor_proofs",
                "justfile",
                "the `coverage` recipe invokes `coverage-groups` without `--check-unrecorded` while an `absolute = true` group exists (ADR 0107)",
            ));
        }
    }
    for recipe in ["check", "check-fast"] {
        if recipes.contains(recipe) {
            let body = extract_justfile_recipe_body(justfile, recipe);
            let uses_runner = body.contains("--first {{tier0_gates}}")
                || body.contains("ratchet check")
                || body.contains("ratchet gate")
                || body.contains("parallel.py")
                || body.contains("{{parallel}}");
            if !uses_runner {
                findings.push(ConformanceFinding::new(
                    "runner",
                    "justfile",
                    format!(
                        "recipe `{recipe}` does not run through `--first {{{{tier0_gates}}}}`, `parallel.py`, or `ratchet check`"
                    ),
                ));
            }
        }
    }
    for (recipe, line) in find_unsafe_timeouts(justfile) {
        findings.push(ConformanceFinding::new(
            "justfile_timeouts",
            "justfile",
            format!(
                "recipe `{recipe}` calls `timeout` without `--foreground` and `--kill-after` ({line})"
            ),
        ));
    }
}

pub(super) fn has_absolute_coverage_group(root: &Path) -> bool {
    let Ok(text) = fs::read_to_string(root.join(THRESHOLDS_REL)) else {
        return false;
    };
    let Ok(table) = parse_toml(&text) else {
        return false;
    };
    for (lang, val) in &table {
        if lang == "ceilings" {
            continue;
        }
        if let Some(cov) = val
            .as_table()
            .and_then(|t| t.get("coverage"))
            .and_then(TomlValue::as_table)
            && cov
                .values()
                .filter_map(TomlValue::as_table)
                .any(|g| g.get("absolute").and_then(TomlValue::as_bool) == Some(true))
        {
            return true;
        }
    }
    false
}

pub(super) fn check_workflows(
    root: &Path,
    binding: Option<&str>,
    is_full_binding: bool,
    findings: &mut Vec<ConformanceFinding>,
) {
    let wf_dir = root.join(WORKFLOWS_DIR);
    if !wf_dir.is_dir() {
        if is_full_binding {
            findings.push(ConformanceFinding::new(
                "workflows",
                WORKFLOWS_DIR,
                "directory is missing",
            ));
        }
        return;
    }
    let pin = binding.and_then(parse_plugin_pin);

    let ci_path = wf_dir.join("ci.yml");
    if let Ok(text) = fs::read_to_string(&ci_path) {
        check_ci_workflow(&text, is_full_binding, findings);
        check_workflow_pin_refs("ci.yml", &text, pin.as_ref(), findings);
    } else if is_full_binding {
        findings.push(ConformanceFinding::new(
            "workflows",
            format!("{WORKFLOWS_DIR}/ci.yml"),
            "missing",
        ));
    }

    let deep_path = wf_dir.join("deep.yml");
    if let Ok(text) = fs::read_to_string(&deep_path) {
        check_deep_workflow(&text, findings);
        check_workflow_pin_refs("deep.yml", &text, pin.as_ref(), findings);
    } else if is_full_binding {
        findings.push(ConformanceFinding::new(
            "workflows",
            format!("{WORKFLOWS_DIR}/deep.yml"),
            "missing",
        ));
    }

    let merge_path = wf_dir.join("merge.yml");
    if let Ok(text) = fs::read_to_string(&merge_path) {
        check_merge_workflow(&text, findings);
        check_workflow_pin_refs("merge.yml", &text, pin.as_ref(), findings);
    } else if is_full_binding {
        findings.push(ConformanceFinding::new(
            "merge_workflow",
            format!("{WORKFLOWS_DIR}/merge.yml"),
            "missing",
        ));
    }

    let weekly_path = wf_dir.join("weekly.yml");
    if let Ok(text) = fs::read_to_string(&weekly_path) {
        check_weekly_workflow(&text, findings);
        check_workflow_pin_refs("weekly.yml", &text, pin.as_ref(), findings);
    } else if is_full_binding {
        findings.push(ConformanceFinding::new(
            "weekly_workflow",
            format!("{WORKFLOWS_DIR}/weekly.yml"),
            "missing",
        ));
    }
}

pub(super) fn check_ci_workflow(
    text: &str,
    is_full_binding: bool,
    findings: &mut Vec<ConformanceFinding>,
) {
    let path = format!("{WORKFLOWS_DIR}/ci.yml");
    if !text.contains("concurrency:") {
        findings.push(ConformanceFinding::new(
            "workflows",
            &path,
            "missing `concurrency:` block to cancel superseded runs",
        ));
    }
    if !text.contains("permissions:") {
        findings.push(ConformanceFinding::new(
            "workflows",
            &path,
            "missing `permissions:` block",
        ));
    }
    let is_reusable = is_reusable_caller("ci.yml", text);
    if is_full_binding && !is_reusable && !text.contains("ci_jobs.py") && !text.contains("ci jobs")
    {
        findings.push(ConformanceFinding::new(
            "workflows",
            &path,
            "neither calls reusable-ci.yml nor runs `ratchet ci jobs` / `ci_jobs.py`",
        ));
    }
    check_pinned_action_shas(&path, text, findings);
}

pub(super) fn check_deep_workflow(text: &str, findings: &mut Vec<ConformanceFinding>) {
    let path = format!("{WORKFLOWS_DIR}/deep.yml");
    if !is_reusable_caller("deep.yml", text) {
        if !text.contains("ci_jobs.py") && !text.contains("ci jobs") {
            findings.push(ConformanceFinding::new(
                "workflows",
                &path,
                "missing `ci jobs` / `ci_jobs.py` (runs `ratchet ci jobs` for tier 2 jobs)",
            ));
        }
        if !text.contains("cancel-in-progress: false") {
            findings.push(ConformanceFinding::new(
                "workflows",
                &path,
                "missing `cancel-in-progress: false` (lets a started deep run finish)",
            ));
        }
    }
    check_pinned_action_shas(&path, text, findings);
}

pub(super) fn check_merge_workflow(text: &str, findings: &mut Vec<ConformanceFinding>) {
    let path = format!("{WORKFLOWS_DIR}/merge.yml");
    let reusable = is_reusable_caller("merge.yml", text);
    let common: &[(&str, &str)] = &[
        ("workflow_run:", "runs after ci/deep"),
        ("workflows: [ci, deep]", "watches both ci and deep"),
        ("workflow_dispatch:", "allows deep to wake merge"),
        ("issues: write", "may close linked issues"),
        ("contents: write", "may merge approved PRs"),
        ("pull-requests: write", "may comment verdict on PRs"),
        ("actions: write", "may dispatch deep workflow"),
    ];
    for &(marker, why) in common {
        if !text.contains(marker) {
            findings.push(ConformanceFinding::new(
                "merge_workflow",
                &path,
                format!("missing `{marker}` ({why})"),
            ));
        }
    }
    if !reusable {
        for &(primary, legacy, why) in &[
            ("merge-ready", "merge_ready.py", "asks the merge judge"),
            (
                "ci forge-runs",
                "forge_runs.py",
                "identifies counted ci/deep runs",
            ),
        ] {
            if !text.contains(primary) && !text.contains(legacy) {
                findings.push(ConformanceFinding::new(
                    "merge_workflow",
                    &path,
                    format!("missing `{primary}` / `{legacy}` ({why})"),
                ));
            }
        }
    }
    check_pinned_action_shas(&path, text, findings);
}

fn check_weekly_workflow(text: &str, findings: &mut Vec<ConformanceFinding>) {
    let path = format!("{WORKFLOWS_DIR}/weekly.yml");
    for (marker, why) in [
        ("schedule:", "runs weekly gates on a schedule"),
        ("issues: write", "may open an issue on findings"),
        ("just weekly", "runs the weekly entry point"),
        ("gh issue create", "opens an issue on findings"),
    ] {
        if !text.contains(marker) {
            findings.push(ConformanceFinding::new(
                "weekly_workflow",
                &path,
                format!("missing `{marker}` ({why})"),
            ));
        }
    }
    check_pinned_action_shas(&path, text, findings);
}

#[must_use]
pub fn is_reusable_caller(filename: &str, text: &str) -> bool {
    let target = match filename {
        "ci.yml" => "reusable-ci.yml",
        "deep.yml" => "reusable-deep.yml",
        "merge.yml" => "reusable-merge.yml",
        _ => return false,
    };
    text.contains(&format!(
        "Simon-GitHub-Code/ratchet/.github/workflows/{target}@"
    ))
}

fn check_pinned_action_shas(path: &str, text: &str, findings: &mut Vec<ConformanceFinding>) {
    for (idx, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        let Some(rest) = trimmed
            .strip_prefix("- uses:")
            .or_else(|| trimmed.strip_prefix("uses:"))
        else {
            continue;
        };
        let target = rest
            .split('#')
            .next()
            .unwrap_or("")
            .trim()
            .trim_matches('"')
            .trim_matches('\'');
        if target.starts_with("./") || target.starts_with("docker://") {
            continue;
        }
        let Some((_, rev)) = target.rsplit_once('@') else {
            continue;
        };
        if !is_hex40(rev) {
            findings.push(ConformanceFinding::new(
                "plugin_pin",
                path,
                format!(
                    "line {} uses `{target}`, which is not pinned to a 40-character commit SHA",
                    idx + 1
                ),
            ));
        }
    }
}

fn check_workflow_pin_refs(
    wf_name: &str,
    text: &str,
    pin: Option<&ParsedPin>,
    findings: &mut Vec<ConformanceFinding>,
) {
    let path = format!("{WORKFLOWS_DIR}/{wf_name}");
    if text.contains("<ratchet-sha>") {
        findings.push(ConformanceFinding::new(
            "plugin_pin",
            &path,
            "still contains unreplaced `<ratchet-sha>` placeholder",
        ));
    }
    let Some(expected) = pin else {
        return;
    };
    for found_ref in extract_ratchet_workflow_refs(text) {
        if found_ref != expected.commit {
            findings.push(ConformanceFinding::new(
                "plugin_pin",
                &path,
                format!(
                    "references ratchet at `{found_ref}`, which does not match binding pin `{}`",
                    expected.commit
                ),
            ));
        }
    }
}

#[must_use]
pub fn extract_ratchet_workflow_refs(text: &str) -> Vec<String> {
    let mut refs = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(idx) = trimmed.find("Simon-GitHub-Code/ratchet/.github/workflows/reusable-")
            && let Some(at_idx) = trimmed[idx..].find('@')
        {
            let rev = trimmed[idx + at_idx + 1..]
                .split(|c: char| c.is_whitespace() || c == '#' || c == '"' || c == '\'')
                .next()
                .unwrap_or("");
            if !rev.is_empty() {
                refs.push(rev.to_owned());
            }
        }
        if let Some(rest) = trimmed.strip_prefix("ratchet_ref:") {
            let rev = rest
                .split('#')
                .next()
                .unwrap_or("")
                .trim()
                .trim_matches('"')
                .trim_matches('\'');
            if !rev.is_empty() {
                refs.push(rev.to_owned());
            }
        }
        if trimmed.contains("Simon-GitHub-Code/ratchet")
            && let Some(ref_idx) = trimmed.find("ref:")
        {
            let after = trimmed[ref_idx + 4..].trim();
            let rev = after
                .trim_start_matches(['"', '\''])
                .split(|c: char| c.is_whitespace() || matches!(c, ',' | '}' | '"' | '\''))
                .next()
                .unwrap_or("");
            if !rev.is_empty() {
                refs.push(rev.to_owned());
            }
        }
    }
    refs
}

fn is_custom_allowlist_path(path: &str) -> bool {
    if !path.starts_with("scripts/") && !path.starts_with("quality/") {
        return false;
    }
    if path.starts_with("quality/snapshots/") {
        return false;
    }
    let lower = path.to_ascii_lowercase();
    lower.contains("allowlist") || lower.contains("exempt") || lower.contains("waiver")
}

pub(super) fn check_unguarded_allowlist_files(
    tracked: &[String],
    manifest_groups: &[(Vec<String>, Vec<String>)],
    findings: &mut Vec<ConformanceFinding>,
) {
    for path in tracked {
        if !is_custom_allowlist_path(path) {
            continue;
        }
        let protected = manifest_groups.iter().any(|(paths, exclude)| {
            paths.iter().any(|pat| glob_matches(pat, path))
                && !exclude.iter().any(|ex| glob_matches(ex, path))
        });
        if !protected {
            findings.push(ConformanceFinding::new(
                "manifest",
                path.clone(),
                format!(
                    "custom allowlist/exemption file '{path}' is not protected by a [[group]] in {MANIFEST_REL}"
                ),
            ));
        }
    }
}

pub(super) fn check_outbound_call_safeguards(
    root: &Path,
    binding_text: Option<&str>,
    ratchet_cfg: Option<&RatchetConfig>,
    tracked: &[String],
    findings: &mut Vec<ConformanceFinding>,
) {
    if let Some(binding) = binding_text {
        let unbound = unbound_outbound_call_rows(binding);
        if unbound.is_empty() {
            return;
        }
        let evidence = find_outbound_call_evidence(root, binding, tracked);
        if !evidence.is_empty() {
            let names: Vec<&str> = unbound.iter().map(|r| r.question.as_str()).collect();
            findings.push(ConformanceFinding::new(
                "outbound_call",
                BINDING_REL,
                format!(
                    "outbound HTTP/network client usage detected ({}) while `code:outbound-call` row(s) remain unbound as `later:`: {}",
                    format_listing(&evidence),
                    names.join(", ")
                ),
            ));
        }
    } else if let Some(cfg) = ratchet_cfg
        && !cfg
            .project
            .application_types
            .iter()
            .any(|t| t == "code:outbound-call")
    {
        let evidence = find_outbound_call_evidence(root, "", tracked);
        if !evidence.is_empty() {
            findings.push(ConformanceFinding::new(
                "outbound_call",
                CONFIG_FILENAME,
                format!(
                    "outbound HTTP/network client usage detected ({}) while {CONFIG_FILENAME} lacks `code:outbound-call` safeguards; run `ratchet safeguard --apply`",
                    format_listing(&evidence)
                ),
            ));
        }
    }
}

pub(super) fn check_expires_markers_conformance(
    root: &Path,
    findings: &mut Vec<ConformanceFinding>,
) {
    let base = base_commit(root, None);
    for line in check_expires_markers(root, base.as_deref(), false, None) {
        let loc = line.split_once(": ").map_or(line.as_str(), |(l, _)| l);
        let path = loc.split(':').next().unwrap_or(loc).to_owned();
        findings.push(ConformanceFinding::new("markers", path, line));
    }
}
