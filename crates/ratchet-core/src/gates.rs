mod commits;
mod common;
mod config_digest;
mod diff_ratchet;
mod flags;
mod guard_diff;
mod lowered;
mod markers;
mod ops;
mod pins;
mod prose;
#[cfg(test)]
mod tests;
mod waivers;

pub use commits::{
    COMMIT_TYPES, CommitsOptions, MAX_SUBJECT_LEN, extract_subject, run_commits, subject_faults,
};
pub(crate) use common::rust_char_literal_end;
pub use common::{
    BINDING_PATH, GateOutcome, MANIFEST_PATH, SimpleDate, THRESHOLDS_PATH, base_commit, glob_match,
};
#[allow(clippy::wildcard_imports)]
pub use config_digest::*;
#[allow(clippy::wildcard_imports)]
pub use diff_ratchet::*;
pub use flags::{FLAGS_FILE, FlagsOptions, run_flags};
pub use guard_diff::{
    ChangeSizeOptions, GuardDiffOptions, SetCeilingsOptions, run_change_size, run_change_size_set,
    run_guard_diff,
};
#[allow(clippy::wildcard_imports)]
pub use lowered::*;
pub(crate) use markers::check_expires_markers;
pub use markers::{DiffGateOptions, MARKERS, run_markers, run_suppressions};
#[allow(clippy::wildcard_imports)]
pub use ops::*;
pub use pins::{check_workflow, run_pins};
pub use prose::{
    CommentsRecordsOptions, GLOSSARY_FILE, comments_listed_files, run_comments, run_comments_files,
    run_comments_records, run_prose,
};
#[allow(clippy::wildcard_imports)]
pub use waivers::*;

#[derive(Clone, Copy)]
pub struct BuiltinGateInfo {
    pub name: &'static str,
    pub usage: &'static str,
    pub summary: &'static str,
}

pub const BUILTIN_GATES: [BuiltinGateInfo; 16] = [
    BuiltinGateInfo {
        name: "commits",
        usage: "commits [--root <dir>] [--base <ref>] [--message-file <path>] [--json]",
        summary: "Validate Conventional Commits subjects (<=72 chars, no trailing period)",
    },
    BuiltinGateInfo {
        name: "flags",
        usage: "flags [--root <dir>] [--base <ref>] [--used-in <dir>...] [--expired] [--changed] [--temporary] [--today YYYY-MM-DD] [--json]",
        summary: "Validate flags.toml shape, default-off birth, expiry, and usage",
    },
    BuiltinGateInfo {
        name: "pins",
        usage: "pins [--root <dir>] [--json]",
        summary: "Verify workflow permissions, 40-hex SHA action pins, and image digests",
    },
    BuiltinGateInfo {
        name: "markers",
        usage: "markers [--root <dir>] [--base <ref>] [--staged] [--today YYYY-MM-DD] [--json]",
        summary: "Fail if TODO/FIXME/HACK/XXX count rose or an expires: marker is past due",
    },
    BuiltinGateInfo {
        name: "suppressions",
        usage: "suppressions [--root <dir>] [--base <ref>] [--staged] [--json]",
        summary: "Fail if lint/type suppression directives rose or hit a never-rule",
    },
    BuiltinGateInfo {
        name: "prose",
        usage: "prose [--root <dir>] [--base <ref>] [--json]",
        summary: "Check tracked prose and comments against GLOSSARY.md Avoid lists",
    },
    BuiltinGateInfo {
        name: "ratchet-lowered",
        usage: "ratchet-lowered [--root <dir>] [--base <ref>] [--file <path>] [--json]",
        summary: "Fail if quality/thresholds.toml floors fell or ceilings rose without an ADR",
    },
    BuiltinGateInfo {
        name: "guard-diff",
        usage: "guard-diff [--root <dir>] [--base <ref>] [--fail-if-present] [--fail-unless-additive] [--annotate] [--summary <path>] [--json]",
        summary: "List changed files matching guards/manifest.toml or ratchet.toml guards",
    },
    BuiltinGateInfo {
        name: "change-size",
        usage: "change-size [--root <dir>] [--base <ref>] [--set [--decision-points <n>] [--cognitive-delta <n>] [--halstead-bugs-delta <f>] [--architecture-parts <n>]] [--enforce-pre-deployed] [--strict] [--json]",
        summary: "Measure changed complexity deltas (decision points, cognitive, Halstead bugs) and architectural parts against ceilings",
    },
    BuiltinGateInfo {
        name: "snapshots",
        usage: "snapshots [--root <dir>] [--group <name>] [--digest] (--write | --check) [--json]",
        summary: "Capture or verify effective tool-config snapshots or canonical AST digests",
    },
    BuiltinGateInfo {
        name: "settings",
        usage: "settings [--root <dir>] [--write | --check] [--json]",
        summary: "Generate or verify .claude/settings.json deny rules from guard manifest",
    },
    BuiltinGateInfo {
        name: "hooks-installed",
        usage: "hooks-installed [--root <dir>] [--json]",
        summary: "Verify .git/hooks/{pre-commit,commit-msg} enforce Tier 0",
    },
    BuiltinGateInfo {
        name: "hooks-install",
        usage: "hooks-install [--root <dir>] [--force] [--json]",
        summary: "Install executable .git/hooks/{pre-commit,commit-msg} invoking just",
    },
    BuiltinGateInfo {
        name: "comments",
        usage: "comments [--root <dir>] [--base <ref>] [--staged] [--changed] [--record] [--files] [--json] [paths...]",
        summary: "Fail on prose or doc comments while honoring tool directives, pins, and lister stdin",
    },
    BuiltinGateInfo {
        name: "waivers",
        usage: "waivers [--root <dir>] [--base <ref>] [--staged] [--today YYYY-MM-DD] [--json]",
        summary: "Fail on expired, >30-day, unlinked, or malformed inline ratchet:waive tags",
    },
    BuiltinGateInfo {
        name: "diff-ratchet",
        usage: "diff-ratchet [--root <dir>] --base <ref> [--head <ref>] [--shadow] [--enforce-rule <id>...] [--base-json <p> --head-json <p>] [--cmd <analyzer>] [--json]",
        summary: "Compare HEAD analyzer findings on BASE and HEAD with move-aware credit preservation",
    },
];
