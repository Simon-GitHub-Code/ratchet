#[allow(clippy::wildcard_imports)]
use super::*;
use crate::gates::{SettingsMode, run_settings};
use crate::triggers::extract_markdown_section;
use std::fs;
use std::path::Path;

pub(super) fn check_commit_hooks(
    root: &Path,
    binding: &str,
    findings: &mut Vec<ConformanceFinding>,
) {
    let hook_rel = binding
        .lines()
        .find_map(|l| {
            l.trim()
                .strip_prefix("- Commit hooks:")
                .and_then(|rest| extract_ticked(rest).into_iter().next())
        })
        .unwrap_or_else(|| String::from(".pre-commit-config.yaml"));
    let target = root.join(&hook_rel);
    if hook_rel == ".pre-commit-config.yaml" {
        let Ok(text) = fs::read_to_string(&target) else {
            findings.push(ConformanceFinding::new(
                "commit_hooks",
                &hook_rel,
                "missing; the tier 0 commit hooks are installed from it",
            ));
            return;
        };
        let has_default = text
            .lines()
            .any(|l| l.starts_with("default_install_hook_types:") && l.contains("commit-msg"));
        let has_stage = text
            .lines()
            .any(|l| l.trim().starts_with("stages:") && l.contains("commit-msg"));
        if !(has_default && has_stage) {
            findings.push(ConformanceFinding::new(
                "commit_hooks",
                &hook_rel,
                "no commit-msg hook installed, so a bad subject is first seen in CI",
            ));
        }
        let whole_tier0 = text.lines().any(|l| {
            let t = l.trim();
            t.starts_with("entry:") && t.split_whitespace().any(|w| w == "tier0")
        });
        if whole_tier0 {
            findings.push(ConformanceFinding::new(
                "commit_hooks",
                &hook_rel,
                "a hook runs the whole tier0; run `pre-commit` and `commit-msg` instead",
            ));
        }
    } else if !target.exists() {
        findings.push(ConformanceFinding::new(
            "commit_hooks",
            &hook_rel,
            "missing; the tier 0 commit hooks are installed from it",
        ));
    }
}

pub(super) fn check_settings_sync(root: &Path, findings: &mut Vec<ConformanceFinding>) {
    if !root.join(MANIFEST_REL).is_file() {
        return;
    }
    let outcome = run_settings(root, SettingsMode::Check);
    if !outcome.passed {
        for prob in outcome.lines {
            findings.push(ConformanceFinding::new(
                "settings",
                ".claude/settings.json",
                prob,
            ));
        }
    }
}

pub(super) fn check_disputes_dir(
    root: &Path,
    required: bool,
    findings: &mut Vec<ConformanceFinding>,
) {
    let dir = root.join("docs/disputes");
    if !dir.is_dir() {
        if required {
            findings.push(ConformanceFinding::new(
                "disputes",
                "docs/disputes/.gitkeep",
                "the directory docs/disputes is missing",
            ));
        }
        return;
    }
    for (_, name, path) in numbered_md_files(&dir) {
        let rel = format!("docs/disputes/{name}");
        let text = fs::read_to_string(&path).unwrap_or_default();
        let status = text
            .lines()
            .find_map(|l| l.trim().strip_prefix("- Status:").map(str::trim));
        if !status.is_some_and(|s| matches!(s, "open" | "upheld" | "rejected")) {
            findings.push(ConformanceFinding::new(
                "disputes",
                &rel,
                "needs '- Status: open|upheld|rejected'",
            ));
        }
        for section in [
            "## Gate",
            "## Exact failure",
            "## Why the gate is wrong",
            "## Options",
            "## Recommendation",
        ] {
            if extract_markdown_section(&text, section).is_none() {
                findings.push(ConformanceFinding::new(
                    "disputes",
                    &rel,
                    format!("has no '{section}' section"),
                ));
            }
        }
    }
}

pub(super) fn check_features_dir(root: &Path, findings: &mut Vec<ConformanceFinding>) {
    if !root.join("docs/features").is_dir() {
        findings.push(ConformanceFinding::new(
            "features",
            "docs/features/.gitkeep",
            "the directory docs/features is missing",
        ));
    }
}

pub(super) fn check_pr_template(
    root: &Path,
    binding: &str,
    findings: &mut Vec<ConformanceFinding>,
) {
    let rel = binding
        .lines()
        .find_map(|l| {
            let t = l.trim();
            t.strip_prefix("- Pull request template:")
                .or_else(|| t.strip_prefix("- Change template:"))
                .and_then(|r| extract_ticked(r).into_iter().next())
        })
        .unwrap_or_else(|| String::from(".github/pull_request_template.md"));
    let Ok(text) = fs::read_to_string(root.join(&rel)) else {
        findings.push(ConformanceFinding::new(
            "pr_template",
            &rel,
            "missing (the binding names the pull request template)",
        ));
        return;
    };
    let required: [(&str, &[&str]); 6] = [
        (
            "## Intent & Invariants",
            &["## Intent & Invariants", "## Conjecture"],
        ),
        ("## Operability", &["## Operability"]),
        ("## Criticism", &["## Criticism"]),
        ("## Guard paths", &["## Guard paths"]),
        ("## Decisions", &["## Decisions"]),
        ("## Gates", &["## Gates"]),
    ];
    for (label, aliases) in required {
        if !aliases
            .iter()
            .any(|h| extract_markdown_section(&text, h).is_some())
        {
            findings.push(ConformanceFinding::new(
                "pr_template",
                &rel,
                format!("has no '{label}' section"),
            ));
        }
    }
}
