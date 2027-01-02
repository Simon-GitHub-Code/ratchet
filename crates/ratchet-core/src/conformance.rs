use crate::json::JsonValue;
use crate::owed::{self, LEDGER_REL, OwedKey};
use crate::toml::{TomlValue, parse_toml};
use crate::triggers::{BINDING_REL, list_tracked_files};
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

mod binding_sections;
mod checks;
mod justfile_helpers;
mod markdown_helpers;
mod repo_checks;
mod templates;
mod workflows;

#[allow(clippy::wildcard_imports)]
use binding_sections::*;
#[allow(clippy::wildcard_imports)]
use checks::*;
#[allow(clippy::wildcard_imports)]
use justfile_helpers::*;
#[allow(clippy::wildcard_imports)]
use markdown_helpers::*;
#[allow(clippy::wildcard_imports)]
use repo_checks::*;
#[allow(clippy::wildcard_imports)]
pub use templates::*;
#[allow(clippy::wildcard_imports)]
pub use workflows::*;

pub const MANIFEST_REL: &str = "guards/manifest.toml";
pub const BITES_REL: &str = "quality/bites.toml";
pub const THRESHOLDS_REL: &str = "quality/thresholds.toml";
pub const MUTATION_REGISTER_REL: &str = "quality/mutation-register.toml";
pub const INCIDENTS_DIR: &str = "docs/incidents";
pub const WORKFLOWS_DIR: &str = ".github/workflows";

const KNOWN_APP_TYPES: [&str; 6] = ["service", "web-ui", "app", "cli", "job", "library"];
const KNOWN_STAKES: [&str; 2] = ["standard", "high-consequence"];
const KNOWN_COMPANIONS: [&str; 3] = ["mattpocock-skills", "pstack", "impeccable"];
const DOOR_KINDS: [&str; 3] = ["change", "rewrite", "removal"];
const MANIFEST_EDIT_MODES: [&str; 3] = ["deny", "ask", "append"];

const REQUIRED_ENTRY_POINTS: [&str; 31] = [
    "tier0",
    "tier0-tree",
    "pre-commit",
    "commit-msg",
    "hooks-installed",
    "hooks-install",
    "tier1",
    "tier2",
    "ci-job",
    "check",
    "check-fast",
    "check-deep",
    "ratchet",
    "ratchet-lowered",
    "snapshots",
    "snapshots-check",
    "suppressions",
    "comments",
    "comments-list",
    "commits",
    "guard-diff",
    "settings",
    "settings-check",
    "conformance",
    "merge-ready",
    "merge",
    "weekly",
    "reports",
    "budget",
    "bite-one",
    "triggers",
];

const SPEED_PARTS: [&str; 7] = [
    "Parallel",
    "One pipeline",
    "Shards",
    "Cache",
    "Incremental",
    "Affected only",
    "Ceilings",
];

const CI_TIER_VARS: [&str; 8] = [
    "tier0_gates",
    "tier0_tree_gates",
    "tier0_staged_gates",
    "tier1_gates",
    "tier2_gates",
    "push_gates",
    "tier1_sharded",
    "tier2_sharded",
];

const SHIPPED_DOC_GLOBS: [&str; 18] = [
    "AGENTS.md",
    "**/AGENTS.md",
    ".github/pull_request_template.md",
    "docs/process/**",
    "docs/agents/**",
    "GLOSSARY.md",
    "GLOSSARY-MAP.md",
    "docs/adr/*.md",
    "docs/disputes/*.md",
    "docs/incidents/*.md",
    "PRODUCT.md",
    "DESIGN.md",
    "docs/design-brief.md",
    "README.md",
    "**/README.md",
    ".scratch/changes/*.md",
    ".scratch/*/spec.md",
    ".scratch/*/issues/*.md",
];

const REQUIRED_PROOFS: [(&str, &[&str]); 20] = [
    ("lint, near-all rules", &["silent-catch"]),
    ("strict types", &["type-escape"]),
    ("no prose comments", &["prose-comment", "doc-comment"]),
    (
        "dead code and dependency hygiene",
        &["pass-through-wrapper"],
    ),
    (
        "size and complexity limits",
        &["split-responsibility-module"],
    ),
    ("duplication", &["new-clone-introduced"]),
    (
        "hotspot complexity did not rise",
        &["hotspot-complexity-rose"],
    ),
    ("telemetry emitted", &["outside-the-seam"]),
    ("changed flags off and on", &["broken-flag-state"]),
    ("load smoke", &["erroring-route"]),
    (
        "bounded query and call amplification",
        &["n-plus-one-query"],
    ),
    ("fuzzing", &["guarded-crash"]),
    (
        "no skipped or assertion-free tests",
        &["vacuous-or-skipped-test"],
    ),
    (
        "authorization and tenant isolation",
        &[
            "unprotected-route",
            "cross-tenant-read",
            "policy-escalation-gap",
        ],
    ),
    ("sensitive data kept out of logs", &["secret-logged"]),
    ("outbound SSRF refusal", &["ssrf-private-ip-allowed"]),
    (
        "error envelopes hide internals",
        &["stack-trace-leaked-in-response"],
    ),
    (
        "exact-value and unit safety",
        &["imprecise-or-untyped-quantity", "conservation-leak"],
    ),
    (
        "dependency direction",
        &["intra-part-cycle", "adapter-wired-outside-root"],
    ),
    ("symbolic checking", &["related-fields"]),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConformanceFinding {
    pub rule: String,
    pub path: String,
    pub problem: String,
    pub identity: String,
    pub owed: bool,
}

impl ConformanceFinding {
    #[must_use]
    pub fn new(
        rule: impl Into<String>,
        path: impl Into<String>,
        problem: impl Into<String>,
    ) -> Self {
        let problem_str = problem.into();
        Self {
            rule: rule.into(),
            path: path.into(),
            identity: problem_str.clone(),
            problem: problem_str,
            owed: false,
        }
    }

    #[must_use]
    pub fn with_identity(mut self, identity: impl Into<String>) -> Self {
        self.identity = identity.into();
        self
    }

    #[must_use]
    pub fn key(&self) -> OwedKey {
        (self.rule.clone(), self.path.clone(), self.identity.clone())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriftSummary {
    pub commits: usize,
    pub hotspots: Vec<(String, usize)>,
    pub cochanges: Vec<(String, String, usize)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConformanceReport {
    pub findings: Vec<ConformanceFinding>,
    pub red_count: usize,
    pub owed_count: usize,
    pub waiting: Vec<String>,
    pub drift: Option<DriftSummary>,
}

impl ConformanceReport {
    #[must_use]
    pub const fn is_green(&self) -> bool {
        self.red_count == 0
    }

    #[must_use]
    pub fn red_findings(&self) -> Vec<&ConformanceFinding> {
        self.findings.iter().filter(|f| !f.owed).collect()
    }

    #[must_use]
    pub fn owed_findings(&self) -> Vec<&ConformanceFinding> {
        self.findings.iter().filter(|f| f.owed).collect()
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        let findings = self
            .findings
            .iter()
            .map(|f| {
                JsonValue::Object(vec![
                    (String::from("rule"), JsonValue::Str(f.rule.clone())),
                    (String::from("path"), JsonValue::Str(f.path.clone())),
                    (String::from("problem"), JsonValue::Str(f.problem.clone())),
                    (String::from("identity"), JsonValue::Str(f.identity.clone())),
                    (String::from("owed"), JsonValue::Bool(f.owed)),
                ])
            })
            .collect();
        let waiting = self.waiting.iter().cloned().map(JsonValue::Str).collect();
        let drift_val = match &self.drift {
            None => JsonValue::Null,
            Some(d) => JsonValue::Object(vec![
                (String::from("commits"), JsonValue::U64(d.commits as u64)),
                (
                    String::from("hotspots"),
                    JsonValue::Array(
                        d.hotspots
                            .iter()
                            .map(|(p, c)| {
                                JsonValue::Object(vec![
                                    (String::from("path"), JsonValue::Str(p.clone())),
                                    (String::from("count"), JsonValue::U64(*c as u64)),
                                ])
                            })
                            .collect(),
                    ),
                ),
                (
                    String::from("cochanges"),
                    JsonValue::Array(
                        d.cochanges
                            .iter()
                            .map(|(a, b, c)| {
                                JsonValue::Object(vec![
                                    (String::from("first"), JsonValue::Str(a.clone())),
                                    (String::from("second"), JsonValue::Str(b.clone())),
                                    (String::from("count"), JsonValue::U64(*c as u64)),
                                ])
                            })
                            .collect(),
                    ),
                ),
            ]),
        };
        JsonValue::Object(vec![
            (
                String::from("status"),
                JsonValue::Str(String::from(if self.is_green() { "green" } else { "red" })),
            ),
            (
                String::from("red_count"),
                JsonValue::U64(self.red_count as u64),
            ),
            (
                String::from("owed_count"),
                JsonValue::U64(self.owed_count as u64),
            ),
            (String::from("findings"), JsonValue::Array(findings)),
            (String::from("waiting"), JsonValue::Array(waiting)),
            (String::from("drift"), drift_val),
        ])
        .to_json()
    }

    #[must_use]
    pub fn format_text(&self) -> String {
        let mut out = String::new();
        for f in self.red_findings() {
            let _ = writeln!(out, "{}: {}", f.path, f.problem);
        }
        for f in self.owed_findings() {
            let _ = writeln!(out, "owed: {}: {}", f.path, f.problem);
        }
        let status = if self.is_green() { "green" } else { "red" };
        let since = if self.owed_count > 0 {
            format!(
                "; {} owed since an upgrade, listed in {LEDGER_REL}",
                self.owed_count
            )
        } else {
            String::new()
        };
        let waiting = if self.waiting.is_empty() {
            String::new()
        } else {
            format!("; not running until fixed: {}", self.waiting.join(", "))
        };
        let _ = writeln!(
            out,
            "conformance: {status} ({} failures{since}{waiting})",
            self.red_count
        );
        out
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncidentsReport {
    pub findings: Vec<ConformanceFinding>,
    pub checked_files: usize,
}

impl IncidentsReport {
    #[must_use]
    pub fn is_green(&self) -> bool {
        self.findings.is_empty()
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        let findings = self
            .findings
            .iter()
            .map(|f| {
                JsonValue::Object(vec![
                    (String::from("path"), JsonValue::Str(f.path.clone())),
                    (String::from("problem"), JsonValue::Str(f.problem.clone())),
                ])
            })
            .collect();
        JsonValue::Object(vec![
            (
                String::from("status"),
                JsonValue::Str(String::from(if self.is_green() { "green" } else { "red" })),
            ),
            (
                String::from("checked_files"),
                JsonValue::U64(self.checked_files as u64),
            ),
            (
                String::from("failures"),
                JsonValue::U64(self.findings.len() as u64),
            ),
            (String::from("findings"), JsonValue::Array(findings)),
        ])
        .to_json()
    }

    #[must_use]
    pub fn format_text(&self) -> String {
        let mut out = String::new();
        for f in &self.findings {
            let _ = writeln!(out, "{}: {}", f.path, f.problem);
        }
        let status = if self.is_green() { "green" } else { "red" };
        let _ = writeln!(
            out,
            "incidents: {status} ({} failures)",
            self.findings.len()
        );
        out
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedPin {
    pub version: String,
    pub commit: String,
    pub tree: Option<String>,
}

#[must_use]
pub fn parse_plugin_pin(binding: &str) -> Option<ParsedPin> {
    for line in binding.lines() {
        if let Some(rest) = line.strip_prefix("- Ratchet plugin:") {
            let parts: Vec<&str> = rest.split_whitespace().collect();
            if parts.len() >= 3 && parts[1] == "at" && is_hex40(parts[2]) {
                let tree = if parts.len() >= 5 && parts[3] == "tree" && is_hex40(parts[4]) {
                    Some(parts[4].to_owned())
                } else {
                    None
                };
                return Some(ParsedPin {
                    version: parts[0].to_owned(),
                    commit: parts[2].to_owned(),
                    tree,
                });
            }
        }
    }
    None
}

#[must_use]
pub fn is_hex40(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

#[derive(Debug, Clone)]
struct BiteEntry {
    gate: String,
    name: String,
    mode: String,
    fixture: Option<String>,
    expect: Vec<String>,
    proof: Option<String>,
    patch_path: Option<String>,
    replaces: Vec<(String, String)>,
}

#[derive(Debug, Default)]
struct ParsedBites {
    entries: Vec<BiteEntry>,
    problems: Vec<String>,
}

fn parse_bites_toml(text: &str) -> ParsedBites {
    let mut out = ParsedBites::default();
    let root = match parse_toml(text) {
        Ok(t) => t,
        Err(err) => {
            out.problems.push(format!("does not parse: {err}"));
            return out;
        }
    };
    let Some(raw_bites) = root.get("bite") else {
        return out;
    };
    let Some(items) = raw_bites.as_array() else {
        out.problems
            .push(String::from("'bite' is not an array of tables"));
        return out;
    };
    for (idx, item) in items.iter().enumerate() {
        let Some(table) = item.as_table() else {
            out.problems
                .push(format!("bite {} is not a table", idx + 1));
            continue;
        };
        let gate = table
            .get("gate")
            .and_then(TomlValue::as_str)
            .unwrap_or("")
            .to_owned();
        let name = table
            .get("name")
            .and_then(TomlValue::as_str)
            .unwrap_or("")
            .to_owned();
        if gate.is_empty() || name.is_empty() {
            out.problems.push(format!(
                "bite {} needs non-empty 'gate' and 'name'",
                idx + 1
            ));
            continue;
        }
        let expect = match table.get("expect") {
            Some(TomlValue::Str(s)) if !s.is_empty() => vec![s.clone()],
            Some(TomlValue::Array(arr)) => arr
                .iter()
                .filter_map(TomlValue::as_str)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect(),
            _ => Vec::new(),
        };
        let proof = table
            .get("proof")
            .and_then(TomlValue::as_str)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let patch_path = table
            .get("patch")
            .and_then(TomlValue::as_str)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let mode = match table.get("mode").and_then(TomlValue::as_str) {
            None | Some("live") => String::from("live"),
            Some("fixture") => String::from("fixture"),
            Some(other) => {
                out.problems.push(format!(
                    "bite '{name}' has invalid mode '{other}' (expected 'live' or 'fixture')"
                ));
                continue;
            }
        };
        let fixture = table
            .get("fixture")
            .and_then(TomlValue::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(String::from);
        if mode == "fixture" && fixture.is_none() {
            out.problems.push(format!(
                "bite '{name}' with mode = 'fixture' requires a non-empty 'fixture' path"
            ));
            continue;
        }
        let mut replaces = Vec::new();
        if let Some(rep) = table.get("replace") {
            collect_replaces(rep, &mut replaces);
        }
        out.entries.push(BiteEntry {
            gate,
            name,
            mode,
            fixture,
            expect,
            proof,
            patch_path,
            replaces,
        });
    }
    out
}

fn collect_replaces(val: &TomlValue, out: &mut Vec<(String, String)>) {
    match val {
        TomlValue::Table(tbl) => {
            if let (Some(p), Some(old)) = (
                tbl.get("path").and_then(TomlValue::as_str),
                tbl.get("old").and_then(TomlValue::as_str),
            ) {
                out.push((p.to_owned(), old.to_owned()));
            }
        }
        TomlValue::Array(items) => {
            for item in items {
                collect_replaces(item, out);
            }
        }
        _ => {}
    }
}

#[derive(Debug, Default)]
struct LoadedBites {
    present: bool,
    entries: Vec<BiteEntry>,
    problems: Vec<(String, String)>,
}

fn load_parsed_bites(root: &Path) -> LoadedBites {
    let mut out = LoadedBites::default();
    let files = match crate::runner::list_bites_files(root) {
        Ok(files) => files,
        Err(err) => {
            out.present = true;
            out.problems.push((
                String::from("quality/bites.d"),
                format!("could not list bites files: {err}"),
            ));
            return out;
        }
    };
    if files.is_empty() {
        return out;
    }
    out.present = true;
    for (label, path) in files {
        match fs::read_to_string(&path) {
            Ok(text) => {
                let parsed = parse_bites_toml(&text);
                out.entries.extend(parsed.entries);
                for prob in parsed.problems {
                    out.problems.push((label.clone(), prob));
                }
            }
            Err(err) => {
                out.problems.push((label, format!("could not read: {err}")));
            }
        }
    }
    out
}

#[must_use]
pub fn check_incidents(root: &Path) -> IncidentsReport {
    let mut findings = Vec::new();
    let dir = root.join(INCIDENTS_DIR);
    let mut paths = Vec::new();
    if let Ok(entries) = fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) == Some("md") && p.is_file() {
                paths.push(p);
            }
        }
    }
    paths.sort();
    let parsed_bites = load_parsed_bites(root);
    let held: BTreeSet<String> = parsed_bites
        .entries
        .iter()
        .map(|b| format!("{}/{}", b.gate, b.name))
        .collect();
    for path in &paths {
        let file_name = path
            .file_name()
            .and_then(std::ffi::OsStr::to_str)
            .unwrap_or("");
        let rel = format!("{INCIDENTS_DIR}/{file_name}");
        let text = fs::read_to_string(path).unwrap_or_default();
        let named = extract_incident_bites(&text);
        if named.is_empty() {
            findings.push(ConformanceFinding::new(
                "incidents",
                rel,
                format!(
                    "names no bite; add a line `bite: <gate>/<name>` for a [[bite]] of {BITES_REL} that reproduces it"
                ),
            ));
            continue;
        }
        for bite_ref in named {
            if !held.contains(&bite_ref) {
                findings.push(ConformanceFinding::new(
                    "incidents",
                    rel.clone(),
                    format!("names bite '{bite_ref}', which {BITES_REL} does not hold"),
                ));
            }
        }
    }
    IncidentsReport {
        findings,
        checked_files: paths.len(),
    }
}

fn extract_incident_bites(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    for raw in text.lines() {
        let trimmed = raw.trim_start_matches(|c: char| c.is_whitespace() || c == '-' || c == '*');
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("bite:") {
            let value = trimmed[5..].trim().trim_matches('`').trim();
            if !value.is_empty() {
                found.push(value.to_owned());
            }
        }
    }
    found
}

#[must_use]
pub fn run_conformance(root: &Path) -> ConformanceReport {
    let mut findings = Vec::new();
    let binding_text = fs::read_to_string(root.join(BINDING_REL)).ok();
    let has_binding = binding_text.is_some();
    let tracked = list_tracked_files(root);
    let justfile_text = read_justfile_with_imports(root);

    check_agent_instructions(root, has_binding, &mut findings);
    let ratchet_cfg = check_ratchet_config(root, &mut findings);
    if let Some(cfg) = &ratchet_cfg {
        check_ratchet_config_parity(cfg, justfile_text.as_deref(), &tracked, &mut findings);
    }
    if let Some(binding) = &binding_text {
        check_plugin_pin_line(binding, &mut findings);
        check_glossary(root, &mut findings);
        check_brief(root, &mut findings);
        check_adrs(root, true, &mut findings);
        check_binding(
            root,
            binding,
            &tracked,
            justfile_text.as_deref(),
            &mut findings,
        );
        check_commit_hooks(root, binding, &mut findings);
        check_settings_sync(root, &mut findings);
        check_features_dir(root, &mut findings);
        check_pr_template(root, binding, &mut findings);
    } else {
        if ratchet_cfg.is_none() {
            findings.push(ConformanceFinding::new("binding", BINDING_REL, "missing"));
        }
        check_adrs(root, false, &mut findings);
    }
    if let Some(jf) = &justfile_text {
        check_justfile(root, jf, has_binding, &mut findings);
    }
    check_workflows(root, binding_text.as_deref(), has_binding, &mut findings);
    check_guards_and_doors(
        root,
        ratchet_cfg.as_ref(),
        has_binding,
        &tracked,
        &mut findings,
    );
    check_outbound_call_safeguards(
        root,
        binding_text.as_deref(),
        ratchet_cfg.as_ref(),
        &tracked,
        &mut findings,
    );
    check_expires_markers_conformance(root, &mut findings);
    check_bites(
        root,
        binding_text.as_deref(),
        ratchet_cfg.as_ref(),
        &tracked,
        &mut findings,
    );
    check_thresholds_and_register(root, has_binding, &mut findings);
    check_disputes_dir(root, has_binding, &mut findings);

    let incidents = check_incidents(root);
    findings.extend(incidents.findings);
    reconcile_conformance_owed_ledger(root, &mut findings);

    let owed_count = findings.iter().filter(|f| f.owed).count();
    let red_count = findings.len() - owed_count;
    let waiting = compute_waiting(binding_text.as_deref());
    let drift = measure_drift_summary(root);

    ConformanceReport {
        findings,
        red_count,
        owed_count,
        waiting,
        drift,
    }
}

fn reconcile_conformance_owed_ledger(root: &Path, findings: &mut Vec<ConformanceFinding>) {
    let ledger = owed::read_ledger(root);
    for prob in &ledger.problems {
        findings.push(ConformanceFinding::new(
            owed::OWN_RULE,
            LEDGER_REL,
            prob.clone(),
        ));
    }
    let keys: Vec<OwedKey> = findings.iter().map(ConformanceFinding::key).collect();
    let non_gate_entries: Vec<_> = ledger
        .entries
        .iter()
        .filter(|e| !owed::is_gate_rule(&e.rule))
        .cloned()
        .collect();
    let (excused, stale) = owed::excuse_keys(&keys, &non_gate_entries);
    for (finding, hit) in findings.iter_mut().zip(excused) {
        if hit {
            finding.owed = true;
        }
    }
    if !stale.is_empty() {
        let total_stale: usize = stale.values().sum();
        let named: Vec<String> = stale
            .iter()
            .map(|((r, p, prob), _)| format!("'{prob}' for {p} ({r})"))
            .collect();
        findings.push(ConformanceFinding::new(
            owed::OWN_RULE,
            LEDGER_REL,
            format!(
                "{total_stale} owed entry(ies) match no active finding: {}; an entry goes once its finding is fixed",
                named.join("; ")
            ),
        ));
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::{
        analyze_drift_log, check_incidents, extract_ratchet_workflow_refs, is_reusable_caller,
        parse_plugin_pin, run_conformance,
    };
    use crate::json::parse_json;
    use crate::owed::{OwedEntry, write_ledger};

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "ratchet-conformance-{tag}-{}-{nanos}",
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

    fn build_pristine_repo(root: &Path) {
        let sha = "e5e1a62b7677631488f246eb66ddf2edd64fbed8";
        write(
            root,
            "AGENTS.md",
            "# Demo\n\n- `pstack`\n- load `ratchet:method`\n\n## Asking the owner\n\nAsk product questions only.\n",
        );
        write(
            root,
            "GLOSSARY.md",
            "# Demo glossary\n\n## Language\n\nTerms.\n",
        );
        write(
            root,
            "docs/design-brief.md",
            "# Design Brief\n\n## Slice one\n\nShip CLI.\n\n## Explicitly out\n\nWeb UI.\n",
        );
        write(
            root,
            "docs/adr/0001-arch.md",
            "# Architecture\n\nAdopts the Ratchet method.\n\n## Decision\n\nModular CLI.\n\n- Chosen by: the owner\n\n## Considered options\n\n- Option A\n- Option B\n\n## Reversal cost\n\nOne day.\n\n## Refutation criterion\n\nWrong if coupled.\n",
        );
        write(root, "src/lib.rs", "pub fn ok() -> i32 { 1 }\n");
        let binding = format!(
            "\
# Binding

## Runner

`just`

- Ratchet plugin: 0.29.0 at {sha} tree {sha}

## Forge

- Default branch: `main`

## Architecture

- Decision: `docs/adr/0001-arch.md`
- Composition root: `src/main.rs`

| Part | Path | May depend on |
| --- | --- | --- |
| core | `src/**` | nothing |

## Entry points

| Entry point | Command |
| --- | --- |
| tier0 | `just tier0` |
| tier0-tree | `just tier0-tree` |
| pre-commit | `just pre-commit` |
| commit-msg | `just commit-msg` |
| hooks-installed | `just hooks-installed` |
| hooks-install | `just hooks-install` |
| tier1 | `just tier1` |
| tier2 | `just tier2` |
| ci-job | `just ci-job` |
| check | `just check` |
| check-fast | `just check-fast` |
| check-deep | `just check-deep` |
| ratchet | `just ratchet` |
| ratchet-lowered | `just ratchet-lowered` |
| snapshots | `just snapshots` |
| snapshots-check | `just snapshots-check` |
| suppressions | `just suppressions` |
| comments | `just comments` |
| comments-list | `just comments-list` |
| commits | `just commits` |
| guard-diff | `just guard-diff` |
| settings | `just settings` |
| settings-check | `just settings-check` |
| conformance | `just conformance` |
| merge-ready | `just merge-ready` |
| merge | `just merge` |
| weekly | `just weekly` |
| reports | `just reports` |
| budget | `just budget` |
| bite-one | `just bite-one` |
| triggers | `just triggers` |

## Gates

- Application types: cli
- Stakes: standard

| Question | Tool | Tier | Threshold source | Entry point |
| --- | --- | --- | --- | --- |
| lint, near-all rules | clippy | 0 | `Cargo.toml` | `just lint` |
| strict types | rustc | 0 | `Cargo.toml` | `just types` |
| dead code and dependency hygiene | machete | 0 | `Cargo.toml` | `just deadcode` |
| size and complexity limits | limits | 0 | `Cargo.toml` | `just limits` |
| duplication | jscpd | 0 | `Cargo.toml` | `just dup` |
| contract drift | none: not a service | 1 | `none` | `none` |
| fuzzing | later: code:untrusted-input | 2 | `none` | `just fuzz` |

## Triggers

| Kind | Paths | Pattern |
| --- | --- | --- |
| source | `src/**/*.rs` | |
| untrusted-input | `none: no parser yet` | |

## Tests

| Suite | Gate | Files | Run files |
| --- | --- | --- | --- |
| unit | `just test` | `tests/**` | `just test-files` |

## Test paths

- Tests: `tests/**`

## Speed

- Parallel: parallel.py
- One pipeline: just
- Shards: 2
- Cache: cargo cache
- Incremental: none: fast workspace
- Affected only: git diff
- Ceilings: quality/thresholds.toml
- Benchmark runner: none: no benchmarks yet

## Suppressions

| Kind | Pattern | Rule |
| --- | --- | --- |
| `allow` | `#\\[allow\\(` | `rises` |

## Signs

| Event | Signal |
| --- | --- |
| `deployed` | `release tag` |

## Comments

| Files | Comments |
| --- | --- |
| `src/**` | listed |

## Shared reports

| Report | Producer | Paths | Readers | Judged by |
| --- | --- | --- | --- | --- |
| none: no shared reports | none | none | none | none |

## Off-CI suites

| Suite | Entry point | Why off-CI | Excluded from CI by |
| --- | --- | --- | --- |
| bench | `just bench` | requires quiet dedicated hardware for stable numbers | separate cargo bench target excluded by default |

## Documents

| Kind | Paths | Prune |
| --- | --- | --- |
| notes | `docs/notes/*.md` | never |

- Prune after: 10

## Formal verification

- Model: `formal/**`

## Image pins

| File | Pin |
| --- | --- |
| none: no images | none |

## Recorded outputs

| Paths | Pattern |
| --- | --- |
| `tests/__snapshots__/**` | |
"
        );
        write(root, "docs/process/binding.md", &binding);
        write(
            root,
            "justfile",
            "\
tier0_gates := \"lint types deadcode limits dup\"
tier1_gates := \"test\"
tier2_gates := \"fuzz\"

tier0:
    @true
tier0-tree:
    @true
pre-commit:
    @true
commit-msg:
    @true
hooks-installed:
    @true
hooks-install:
    @true
tier1:
    @true
tier2:
    @true
ci-job:
    @true
check:
    python3 parallel.py --first {{tier0_gates}} -- {{tier0_gates}} {{tier1_gates}}
check-fast:
    ratchet check --tier 0
check-deep:
    @true
ratchet:
    @true
ratchet-lowered:
    @true
snapshots:
    @true
snapshots-check:
    @true
suppressions:
    @true
comments:
    @true
comments-list:
    @true
commits:
    @true
guard-diff:
    @true
settings:
    @true
settings-check:
    @true
conformance:
    @true
merge-ready:
    @true
merge:
    @true
weekly:
    @true
reports:
    @true
budget:
    @true
bite-one:
    @true
triggers:
    @true
bench:
    @true
",
        );
        write(
            root,
            ".github/workflows/ci.yml",
            &format!(
                "name: ci\npermissions:\n  contents: read\nconcurrency:\n  group: ci\njobs:\n  ci:\n    uses: Simon-GitHub-Code/ratchet/.github/workflows/reusable-ci.yml@{sha}\n    with:\n      ratchet_ref: \"{sha}\"\n"
            ),
        );
        write(
            root,
            ".github/workflows/deep.yml",
            &format!(
                "name: deep\njobs:\n  deep:\n    uses: Simon-GitHub-Code/ratchet/.github/workflows/reusable-deep.yml@{sha}\n"
            ),
        );
        write(
            root,
            ".github/workflows/merge.yml",
            &format!(
                "name: merge\non:\n  workflow_run:\n    workflows: [ci, deep]\n  workflow_dispatch:\npermissions:\n  contents: write\n  pull-requests: write\n  issues: write\n  actions: write\njobs:\n  merge:\n    uses: Simon-GitHub-Code/ratchet/.github/workflows/reusable-merge.yml@{sha}\n"
            ),
        );
        write(
            root,
            ".github/workflows/weekly.yml",
            &format!(
                "name: weekly\non:\n  schedule:\n    - cron: '0 5 * * 1'\npermissions:\n  issues: write\njobs:\n  w:\n    steps:\n      - uses: actions/checkout@{sha}\n        with: {{ repository: Simon-GitHub-Code/ratchet, ref: \"{sha}\" }}\n      - run: just weekly || gh issue create\n"
            ),
        );
        write(
            root,
            "guards/manifest.toml",
            "\
[[group]]
name = \"guards\"
edit = \"deny\"
paths = [\"guards/**\"]

[[door]]
name = \"migrations\"
kind = \"change\"
paths = [\"db/migrations/**\"]
reason = \"database schema migrations cannot be reversed once shipped\"
",
        );
        write(
            root,
            "quality/bites.toml",
            "\
[[bite]]
gate = \"lint\"
name = \"silent catch\"
proof = \"silent-catch\"
expect = \"empty catch\"
replace = { path = \"src/lib.rs\", old = \"pub fn ok()\", new = \"pub fn bad()\" }

[[bite]]
gate = \"types\"
name = \"type escape\"
proof = \"type-escape\"
expect = \"type error\"

[[bite]]
gate = \"deadcode\"
name = \"wrapper\"
proof = \"pass-through-wrapper\"
expect = \"unused wrapper\"

[[bite]]
gate = \"limits\"
name = \"split module\"
proof = \"split-responsibility-module\"
expect = \"cohesion\"

[[bite]]
gate = \"dup\"
name = \"new clone\"
proof = \"new-clone-introduced\"
expect = \"clone\"
",
        );
        write(
            root,
            "quality/thresholds.toml",
            "\
[ceilings.change]
decision_points = 40
architecture_parts = 4

[rust.coverage.core]
paths = [\"src/**\"]
line = 100.0
branch = 100.0
",
        );
        write(
            root,
            "quality/mutation-register.toml",
            "[[survivor]]\ntool = \"mutants\"\nidentity = \"x\"\nreason = \"equivalent mutant on unreachable branch\"\ndate = 2026-01-01\n",
        );
        write(
            root,
            ".pre-commit-config.yaml",
            "default_install_hook_types: [pre-commit, commit-msg]\nrepos:\n  - repo: local\n    hooks:\n      - id: commit-msg\n        stages: [commit-msg]\n        entry: just commit-msg\n",
        );
        write(
            root,
            ".github/pull_request_template.md",
            "## Intent & Invariants\n\n## Operability\n\n## Criticism\n\n## Guard paths\n\n## Decisions\n\n## Gates\n",
        );
        let _ = fs::create_dir_all(root.join("quality/snapshots"));
        let _ = fs::create_dir_all(root.join("docs/disputes"));
        let _ = fs::create_dir_all(root.join("docs/features"));
        let _ = crate::gates::run_settings(root, crate::gates::SettingsMode::Write);
        write(
            root,
            "docs/incidents/0001-catch.md",
            "# Incident\n\n- bite: `lint/silent catch`\n",
        );
    }

    #[test]
    fn pristine_repo_passes_conformance_and_incidents() {
        let dir = temp_dir("pristine");
        build_pristine_repo(&dir);
        let report = run_conformance(&dir);
        assert!(report.is_green(), "{}", report.format_text());
        assert_eq!(report.red_count, 0);
        assert_eq!(report.owed_count, 0);
        assert!(parse_json(&report.to_json()).is_ok());
        assert!(
            report
                .format_text()
                .contains("conformance: green (0 failures)")
        );

        let one_red = crate::upgrade::UpgradeReport {
            old_version: String::from("0.28.0"),
            new_version: String::from("0.29.0"),
            old_ref: None,
            new_ref: None,
            applied: false,
            changes: Vec::new(),
            newly_owed: Vec::new(),
            pruned_owed: Vec::new(),
            red_remaining: vec![super::ConformanceFinding::new(
                "agents",
                "AGENTS.md",
                "missing",
            )],
        };
        assert!(one_red.plain_summary().contains("thing stops"));
        let inc = check_incidents(&dir);
        assert!(inc.is_green());
        assert_eq!(inc.checked_files, 1);
        assert!(parse_json(&inc.to_json()).is_ok());
        assert!(inc.format_text().contains("incidents: green (0 failures)"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_planted_violations_and_honors_owed_exemptions() {
        let dir = temp_dir("violations");
        build_pristine_repo(&dir);

        // Plant a missing proof, a broken replace bite, an unkinded markdown, and an invalid incident
        write(
            &dir,
            "quality/bites.toml",
            "\
[[bite]]
gate = \"lint\"
name = \"silent catch\"
proof = \"silent-catch\"
expect = \"empty catch\"
replace = { path = \"src/lib.rs\", old = \"NO_SUCH_TEXT\", new = \"x\" }

[[bite]]
gate = \"types\"
name = \"type escape\"
proof = \"type-escape\"
expect = \"type error\"

[[bite]]
gate = \"deadcode\"
name = \"wrapper\"
expect = \"unused wrapper\"

[[bite]]
gate = \"limits\"
name = \"split module\"
proof = \"split-responsibility-module\"
expect = \"cohesion\"

[[bite]]
gate = \"dup\"
name = \"new clone\"
proof = \"new-clone-introduced\"
expect = \"clone\"
",
        );
        write(&dir, "docs/untracked_kind.md", "# Stray doc\n");
        write(
            &dir,
            "docs/incidents/0002-bad.md",
            "# Bad\n\n- bite: `lint/missing`\n",
        );
        write(&dir, "docs/incidents/0003-none.md", "# No bite\n");

        let report = run_conformance(&dir);
        assert!(!report.is_green());
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.problem.contains("pass-through-wrapper"))
        );
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.problem.contains("no longer holds the text"))
        );
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.path == "docs/untracked_kind.md")
        );
        assert!(report.findings.iter().any(|f| f.rule == "incidents"));

        // Excuse the unkinded doc and pass-through-wrapper via quality/owed.toml, plus add a stale owed entry
        let owed_entries = vec![
            OwedEntry::new(
                "documents",
                "docs/untracked_kind.md",
                "tracked Markdown file matches no kind in '## Documents'",
                "0.29.0",
            ),
            OwedEntry::new(
                "bites",
                "quality/bites.toml",
                "gate 'deadcode' (dead code and dependency hygiene) lacks required proof `pass-through-wrapper`",
                "0.29.0",
            ),
            OwedEntry::new("documents", "docs/fixed.md", "already fixed", "0.28.0"),
        ];
        assert!(write_ledger(&dir, &owed_entries).is_ok());

        let report2 = run_conformance(&dir);
        assert_eq!(report2.owed_count, 2);
        assert!(
            report2
                .format_text()
                .contains("owed: docs/untracked_kind.md")
        );
        assert!(
            report2
                .findings
                .iter()
                .any(|f| f.rule == "owed" && f.problem.contains("match no active finding"))
        );

        let inc = check_incidents(&dir);
        assert!(!inc.is_green());
        assert_eq!(inc.findings.len(), 2);
        assert!(inc.format_text().contains("incidents: red (2 failures)"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn covers_malformed_sections_workflows_guards_thresholds_and_drift() {
        let dir = temp_dir("malformed");
        write(&dir, "CLAUDE.md", "# No method\n- `pstack`\n- `pstack`\n");
        write(&dir, "GLOSSARY.md", "# <project>\n");
        write(&dir, "ratchet.toml", "not valid = [toml\n");
        write(
            &dir,
            "docs/process/binding.md",
            "\
## Runner
- Ratchet plugin: broken

## Architecture
- Decision: `outside/adr.md`

| Part | Path | May depend on |
| --- | --- | --- |
| core | no-backticks | nonexistent |
| <part> | <path> | <deps> |

## Entry points
| Entry point | Command |
| --- | --- |
| tier0 | <fill> |
| tier1 | `just missing-recipe` |

## Gates
- Application types: bogus
- Stakes: invalid

| Question | Tool | Tier | Threshold source | Entry point |
| --- | --- | --- | --- | --- |
| q1 | | 0 | `none` | `just q1` |
| q2 | later: (broken | 1 | `none` | `just q2` |
| q3 | none: short | 1 | `none` | `none` |
| q4 | none: long enough without adr reference | 1 | `none` | `none` |
| q5 | none: accepted under ADR 9999 missing | 1 | `none` | `none` |
| q6 | later: code:missing-kind | 2 | `none` | `just q6` |

## Triggers
| Kind | Paths | Pattern |
| --- | --- | --- |
| source | `src/**` | |

## Tests
| Suite | Gate | Files | Run files |
| --- | --- | --- | --- |
| <suite> | <gate> | <files> | <run> |

## Speed
- Shards: 0
- Benchmark runner: none

## Comments
| Files | Comments |
| --- | --- |
| <files> | <comments> |

## Shared reports
| Report | Producer | Paths | Readers | Judged by |
| --- | --- | --- | --- | --- |
| <r> | <p> | <p> | <r> | <j> |
| rep | `just ghost` | `a` | `b` | `c` |

## Off-CI suites
| Suite | Entry point | Why off-CI | Excluded from CI by |
| --- | --- | --- | --- |
| <suite> | <entry> | <why> | <ex> |
| none: short | none | none | none |
| s1 | `not-just` | short | short |
| s2 | `just bench` | short | short |
| s2 | `just bench` | valid long reason here | valid long exclusion here |

## Documents
| Kind | Paths | Prune |
| --- | --- | --- |
| <k> | <p> | <p> |
| dup | no-ticks | bogus |
| dup | `a.md` | never |

- Prune after: 0

## Image pins
| File | Pin |
| --- | --- |
| <file> | <pin> |
",
        );
        write(
            &dir,
            "justfile",
            "\
import 'extra.just'
tier1_gates := \"bench\"
check:
    echo raw
slow:
    timeout 30 cargo test
",
        );
        write(&dir, "extra.just", "extra:\n    @true\n");
        write(
            &dir,
            ".github/workflows/ci.yml",
            "# comment\nname: ci\njobs:\n  t:\n    steps:\n      - uses: actions/checkout@v4\n      - run: just bench\n# <ratchet-sha>\n",
        );
        write(
            &dir,
            ".github/workflows/deep.yml",
            "name: deep\njobs:\n  d:\n    steps:\n      - run: just ci-job bench\n",
        );
        write(&dir, ".github/workflows/merge.yml", "name: merge\n");
        write(&dir, ".github/workflows/weekly.yml", "name: weekly\n");
        write(
            &dir,
            "guards/manifest.toml",
            "\
[[group]]
name = \"bad\"
edit = \"bogus\"
paths = []

[[door]]
name = \"d1\"
kind = \"bogus\"
paths = []
reason = \"short\"
",
        );
        write(
            &dir,
            "quality/thresholds.toml",
            "[rust.coverage.bad]\npaths = []\nline = 120.0\n",
        );
        write(
            &dir,
            "quality/mutation-register.toml",
            "[[survivor]]\nreason = \"too short\"\n",
        );
        write(&dir, "quality/owed.toml", "bad = [[\n");

        let report = run_conformance(&dir);
        assert!(!report.is_green());
        assert!(report.waiting.contains(&String::from("q6")));
        assert!(report.format_text().contains("not running until fixed: q6"));

        let sha = "e5e1a62b7677631488f246eb66ddf2edd64fbed8";
        let pin = parse_plugin_pin(&format!(
            "- Ratchet plugin: 0.29.0 at {sha} tree {sha}

## Forge

- Default branch: `main`\n"
        ));
        assert!(pin.is_some_and(|p| p.version == "0.29.0" && p.tree.is_some()));
        assert!(!is_reusable_caller("other.yml", "anything"));
        let refs = extract_ratchet_workflow_refs(&format!(
            "uses: Simon-GitHub-Code/ratchet/.github/workflows/reusable-ci.yml@{sha}\nratchet_ref: \"{sha}\"\nrepository: Simon-GitHub-Code/ratchet, ref: \"{sha}\"\n"
        ));
        assert_eq!(refs.len(), 3);

        let mut drift_log = String::from("RATCHET_DRIFT_COMMIT\nREADME.md\n");
        for _ in 0..16 {
            drift_log.push_str("RATCHET_DRIFT_COMMIT\nsrc/a.rs\nsrc/b.rs\nsrc/c.rs\nREADME.md\n");
        }
        let drift = analyze_drift_log(&drift_log);
        assert_eq!(drift.commits, 15);
        assert_eq!(drift.hotspots.len(), 3);
        assert_eq!(drift.cochanges.len(), 3);
        let short_drift = analyze_drift_log("RATCHET_DRIFT_COMMIT\nsrc/a.rs\n");
        assert_eq!(short_drift.commits, 1);
        assert_eq!(short_drift.hotspots.len(), 0);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn covers_empty_directory_and_bad_adr_and_toml_errors() {
        let dir = temp_dir("empty");
        let report = run_conformance(&dir);
        assert!(!report.is_green());
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.rule == "agent_instructions")
        );
        assert!(report.findings.iter().any(|f| f.rule == "binding"));

        write(&dir, "AGENTS.md", "load ratchet:method\n");
        write(&dir, "docs/adr/0001-empty.md", "# Empty ADR\n");
        write(
            &dir,
            "docs/process/binding.md",
            "## Runner\n## Architecture\n- Decision: `docs/adr/0001-empty.md`\n",
        );
        write(&dir, "guards/manifest.toml", "broken = [[\n");
        write(&dir, "quality/thresholds.toml", "broken = [[\n");
        write(&dir, "quality/mutation-register.toml", "broken = [[\n");
        write(&dir, "quality/bites.toml", "broken = [[\n");
        let report2 = run_conformance(&dir);
        assert!(!report2.is_green());
        assert!(
            report2
                .findings
                .iter()
                .any(|f| f.path == "docs/adr/0001-empty.md")
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn covers_dogfood_bites_and_git_drift_edge_cases() {
        let d1 = temp_dir("dogfood");
        write(&d1, "AGENTS.md", "load `ratchet:method`\n");
        write(&d1, "docs/process/binding.md", "# Binding\n\n## Gates\n");
        write(
            &d1,
            "ratchet.toml",
            "[project]\nname = \"d\"\nratchet_version = \"0.29.0\"\nschema_version = 1\napplication_types = [\"cli\"]\nlifecycle = \"draft\"\nmerge = \"agent\"\ndefault_branch = \"main\"\n\n[[gate]]\nname = \"lint\"\nquestion = \"lint, near-all rules\"\ntier = \"0\"\ncommand = \"just lint\"\n",
        );
        let r1 = run_conformance(&d1);
        assert!(!r1.is_green());
        assert!(parse_json(&r1.to_json()).is_ok());

        write(&d1, "justfile", "check:\n    ratchet check\n");
        write(
            &d1,
            "quality/bites.toml",
            "[[bite]]\ngate = \"lint\"\nname = \"b1\"\nexpect = [\"err1\"]\npatch = \"quality/bites/missing.patch\"\nreplace = [{ path = \"src/gone.rs\", old = \"x\", new = \"y\" }]\n\n[[bite]]\ngate = \"lint\"\nname = \"b1\"\nexpect = 123\nreplace = \"bad\"\n\n[[bite]]\ngate = \"unknown\"\nname = \"b2\"\nexpect = \"err\"\n\n[[bite]]\ngate = \"\"\nname = \"\"\n",
        );
        let r1b = run_conformance(&d1);
        assert!(r1b.findings.iter().any(|f| f.rule == "floor_proofs"));
        assert!(
            r1b.findings
                .iter()
                .any(|f| f.problem.contains("no row's entry point"))
        );
        assert!(
            r1b.findings
                .iter()
                .any(|f| f.problem.contains("two bites named"))
        );
        assert!(
            r1b.findings
                .iter()
                .any(|f| f.problem.contains("no 'expect'"))
        );
        assert!(
            r1b.findings
                .iter()
                .any(|f| f.problem.contains("which is missing"))
        );
        assert!(
            r1b.findings
                .iter()
                .any(|f| f.problem.contains("is not a file git sees"))
        );

        write(&d1, "quality/bites.toml", "bite = \"bad\"\n");
        assert!(!run_conformance(&d1).is_green());
        write(&d1, "quality/bites.toml", "bite = [1]\n");
        assert!(!run_conformance(&d1).is_green());

        let d3 = temp_dir("git-drift");
        let run_git = |args: &[&str]| {
            let _ = std::process::Command::new("git")
                .args(["-C", &d3.to_string_lossy()])
                .args(args)
                .status();
        };
        run_git(&["init", "-q"]);
        run_git(&["config", "user.name", "test"]);
        run_git(&["config", "user.email", "test@example.com"]);
        write(&d3, "AGENTS.md", "load `ratchet:method`\n");
        write(&d3, "docs/process/binding.md", "# B\n\n## Gates\n");
        for i in 0..5 {
            write(&d3, "src/a.rs", &format!("// {i}\n"));
            write(&d3, "src/b.rs", &format!("// {i}\n"));
            run_git(&["add", "."]);
            run_git(&[
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--no-verify",
                "-q",
                "-m",
                &format!("c{i}"),
            ]);
        }
        let r3 = run_conformance(&d3);
        assert!(r3.drift.is_some());
        assert!(parse_json(&r3.to_json()).is_ok());

        let _ = fs::remove_dir_all(&d1);
        let _ = fs::remove_dir_all(&d3);

        let d_nogit = temp_dir("empty-git");
        let _ = std::process::Command::new("git")
            .args(["-C", &d_nogit.to_string_lossy(), "init", "-q"])
            .status();
        write(&d_nogit, "AGENTS.md", "load `ratchet:method`\n");
        write(&d_nogit, "docs/process/binding.md", "# B\n\n## Gates\n");
        assert!(run_conformance(&d_nogit).drift.is_none());
        assert_eq!(super::extract_ticked("`unclosed").len(), 0);
        assert_eq!(super::extract_adr_numbers("ADR ABCD").len(), 0);
        let _ = fs::remove_dir_all(&d_nogit);
    }

    #[test]
    fn covers_full_binding_workflow_manifest_and_register_edge_cases() {
        let sha1 = "1111111111111111111111111111111111111111";
        let sha2 = "2222222222222222222222222222222222222222";
        let d2 = temp_dir("full-edges");
        write(
            &d2,
            "AGENTS.md",
            "load `ratchet:method`\n\n## Asking the owner\n\nOk.\n",
        );
        write(
            &d2,
            "docs/process/binding.md",
            &format!(
                "## Runner\n- Ratchet plugin: 0.29.0 at {sha1}\n\n## Architecture\n- Decision: <missing>\n\n## Gates\n- Application types: cli\n\n| Question | Tool | Tier | Threshold source | Entry point |\n| --- | --- | --- | --- | --- |\n| dependency direction | dep | 0 | `Cargo.toml` | `just dep` |\n\n## Triggers\n| Kind | Paths | Pattern |\n| --- | --- | --- |\n| bad | | |\n\n## Speed\n- Parallel: <todo>\n\n## Comments\n\n## Off-CI suites\n"
            ),
        );
        write(
            &d2,
            "justfile",
            "import 'justfile'\nimport 'missing.just'\nimport \"missing2.just\"\nimport 'unclosed\n# comment\nno_colon_line\ncheck:\n    # comment\n    timed.py 10 -- echo ok\n    echo ok\n",
        );
        write(
            &d2,
            ".github/workflows/ci.yml",
            "# comment line\nname: ci\n",
        );
        write(
            &d2,
            ".github/workflows/deep.yml",
            &format!(
                "name: deep\n# comment\njobs:\n  d:\n    steps:\n      - uses: ./local-action\n      - uses: actions/checkout\n      - uses: Simon-GitHub-Code/ratchet/.github/workflows/reusable-deep.yml@{sha2}\n"
            ),
        );
        write(
            &d2,
            "guards/manifest.toml",
            "group = [1, { name = \"\", paths = [] }]\ndoor = [1, { name = \"\", paths = [], reason = \"short\" }]\n",
        );
        write(
            &d2,
            "quality/bites.toml",
            "[[bite]]\ngate = \"dep\"\nname = \"cycle\"\nproof = \"intra-part-cycle\"\nexpect = \"cycle\"\n",
        );
        write(
            &d2,
            "quality/thresholds.toml",
            "[ceilings.change]\nproduct_files = 10\n[rust]\nother = 1\n[py.coverage]\nscalar = 1\n",
        );
        write(
            &d2,
            "quality/mutation-register.toml",
            "[[survivor]]\nreason = \"long enough valid survivor explanation text\"\ndate = 2026-12-01\n",
        );
        write(&d2, "docs/incidents/0001-bad.md", "# Bad\n");
        assert!(!run_conformance(&d2).is_green());
        assert!(parse_json(&check_incidents(&d2).to_json()).is_ok());

        write(
            &d2,
            "docs/process/binding.md",
            "## Architecture\n- Decision: `docs/adr/0099-missing.md`\n- Extra: `unclosed\n",
        );
        write(&d2, "guards/manifest.toml", "other = 1\n");
        assert!(!run_conformance(&d2).is_green());

        let d4 = temp_dir("no-gate-bite");
        write(&d4, "AGENTS.md", "load `ratchet:method`\n");
        write(
            &d4,
            "docs/process/binding.md",
            "## Runner\n## Gates\n| Q | T | Tier | Src | Cmd |\n| --- | --- | --- | --- | --- |\n| q | tool | 0 | `s` | `just g1` |\n",
        );
        write(&d4, "quality/bites.toml", "# empty\n");
        write(&d4, "quality/mutation-register.toml", "# empty\n");
        let _ = fs::create_dir_all(d4.join(".github/workflows"));
        let r4 = run_conformance(&d4);
        assert!(
            r4.findings
                .iter()
                .any(|f| f.problem.contains("has no [[bite]]"))
        );
        assert!(
            r4.findings
                .iter()
                .any(|f| f.path == ".github/workflows/ci.yml")
        );
        assert_eq!(r4.clone(), r4);
        assert!(format!("{r4:?}").contains("ConformanceReport"));
        let inc4 = check_incidents(&d4);
        assert_eq!(inc4.clone(), inc4);
        assert!(format!("{inc4:?}").contains("IncidentsReport"));
        let pin = parse_plugin_pin(&format!("- Ratchet plugin: 0.29.0 at {sha1}\n"));
        assert_eq!(pin.clone(), pin);
        assert!(format!("{pin:?}").contains("ParsedPin"));

        let _ = fs::remove_dir_all(&d2);
        let _ = fs::remove_dir_all(&d4);
    }

    #[test]
    fn covers_remaining_branch_edges() {
        let dir = temp_dir("branch-edges");
        write(&dir, "AGENTS.md", "load `ratchet:method`\n");
        write(&dir, "docs/adr/0001-accepted-gap.md", "# ADR 0001\n");
        write(&dir, "docs/adr/README.md", "# ADR index\n");
        write(&dir, "docs/incidents/README.txt", "ignored\n");
        write(
            &dir,
            "docs/incidents/0001-empty-bite.md",
            "# Incident\n\nbite:   \n",
        );
        write(
            &dir,
            "justfile",
            "test:\n    echo ok\ncheck:\n    echo ok\ntier0:\n    echo ok\n",
        );
        write(
            &dir,
            "docs/process/binding.md",
            "\
## Entry points
| Name | Command |
| --- | --- |
| onlyone |
| `check` | `just check` |

## Gates
- Application types:   

| Question | Tool | Tier | Threshold source | Entry point |
| --- | --- | --- | --- | --- |
| gap check | none (accepted gap per ADR 0001) | 2 | none | none |
| test check | cargo test | 1 | `Cargo.toml` | `just test` |

## Shared reports
| Report | Producer |
| --- | --- |
| timing | `just test` |

## Off-CI suites
| Name | Reason |
| --- | --- |
| none: no nightly bench needed yet | all suites run in CI |
",
        );
        write(
            &dir,
            "quality/bites.toml",
            "\
[[bite]]
gate = \"test\"
name = \"partial replace\"
expect = \"fail\"
replace = [{ path = \"src/lib.rs\" }]
",
        );
        write(
            &dir,
            ".github/workflows/deep.yml",
            "\
name: deep
concurrency:
  cancel-in-progress: false
jobs:
  d:
    runs-on: ubuntu-latest
    steps:
      - run: python3 scripts/ci_jobs.py
",
        );
        let report = run_conformance(&dir);
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.problem.contains("names nothing"))
        );
        assert!(
            !report
                .findings
                .iter()
                .any(|f| f.rule == "shared_reports" && f.problem.contains("no recipe"))
        );
        assert!(
            !report
                .findings
                .iter()
                .any(|f| f.rule == "off_ci_suites" && f.problem.contains("no reason"))
        );
        assert!(!check_incidents(&dir).is_green());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn covers_parser_helper_edges() {
        assert_eq!(
            super::extract_ratchet_workflow_refs(
                "uses: Simon-GitHub-Code/ratchet/.github/workflows/reusable-ci.yml@\n\
                 ratchet_ref:\n\
                 repository: Simon-GitHub-Code/ratchet ref:\n"
            )
            .len(),
            0
        );
        assert_eq!(super::analyze_drift_log("").commits, 0);
        assert_eq!(super::extract_ticked("`` `x`"), vec!["x"]);
        assert_eq!(
            super::parse_justfile_recipes("bad!name: dep\n: empty\nok:\n"),
            std::collections::BTreeSet::from([String::from("ok")])
        );
        let vars = super::parse_justfile_vars(":= empty\nfoo := bar\n");
        assert_eq!(vars.get("foo").map(String::as_str), Some("bar"));
        assert_eq!(vars.len(), 1);

        let mut ci_f = Vec::new();
        super::check_ci_workflow(
            "concurrency:\npermissions:\nsteps:\n  - run: ratchet ci jobs --tier 1\n",
            true,
            &mut ci_f,
        );
        assert_eq!(ci_f.len(), 0);

        let mut deep_f = Vec::new();
        super::check_deep_workflow(
            "concurrency:\n  cancel-in-progress: false\nsteps:\n  - run: ratchet ci jobs --tier 2\n",
            &mut deep_f,
        );
        assert_eq!(deep_f.len(), 0);

        let mut merge_f = Vec::new();
        super::check_merge_workflow(
            "on:\n  workflow_run:\n    workflows: [ci, deep]\n  workflow_dispatch:\npermissions:\n  issues: write\n  contents: write\n  pull-requests: write\n  actions: write\nsteps:\n  - run: ratchet merge-ready\n  - run: ratchet ci forge-runs\n",
            &mut merge_f,
        );
        assert_eq!(merge_f.len(), 0);

        let safe_timeouts = super::find_unsafe_timeouts(
            "a:\n    ratchet timed 30 -- timeout 5 cmd\nb:\n    $RATCHET_BIN timed 30 -- timeout 5 cmd\n",
        );
        assert_eq!(safe_timeouts.len(), 0);
    }

    #[test]
    fn conformance_checks_ratchet_toml_justfile_tier_parity_comment_commands_and_arch_globs() {
        let dir = temp_dir("ratchet-toml-parity");
        write(&dir, "AGENTS.md", "load `ratchet:method`\n");
        write(&dir, "src/domain/model.rs", "pub struct Model;\n");
        write(
            &dir,
            "justfile",
            concat!(
                "tier0_gates := \"lint types\"\n",
                "tier1_gates := \"test security\"\n",
                "tier2_gates := \"fuzz\"\n",
                "lint:\n    echo ok\n",
                "types:\n    echo ok\n",
                "test:\n    echo ok\n",
                "security:\n    echo ok\n",
                "fuzz:\n    echo ok\n",
            ),
        );
        write(
            &dir,
            "ratchet.toml",
            concat!(
                "[project]\nname = \"demo\"\nschema_version = 1\n\n",
                "[architecture]\nlayers = [\"domain\", \"ghost\"]\n",
                "[[architecture.part]]\nname = \"domain\"\npaths = [\"src/domain/**\"]\nlayer = \"domain\"\n",
                "[[architecture.part]]\nname = \"ghost\"\npaths = [\"src/missing/**\"]\nlayer = \"ghost\"\n\n",
                "[[gate]]\nname = \"lint\"\ntier = \"0\"\ncommand = \"#!/usr/bin/env bash && echo hi\"\n",
                "[[gate]]\nname = \"test\"\ntier = \"1\"\ncommand = \"cargo test\"\n\n",
                "[[guard]]\nname = \"g\"\npaths = [\"guards/**\"]\nmode = \"immutable\"\n",
            ),
        );
        write(
            &dir,
            "quality/bites.toml",
            concat!(
                "[[bite]]\ngate = \"lint\"\nname = \"b1\"\nexpect = \"err\"\nwrite = { path = \"x\", content = \"y\" }\n",
                "[[bite]]\ngate = \"test\"\nname = \"b2\"\nexpect = \"err\"\nwrite = { path = \"x\", content = \"y\" }\n",
            ),
        );

        let report = run_conformance(&dir);
        assert!(!report.is_green());
        assert!(report.findings.iter().any(|f| {
            f.path == "ratchet.toml"
                && f.problem.contains("tier0_gates")
                && f.problem.contains("types")
        }));
        assert!(report.findings.iter().any(|f| {
            f.path == "ratchet.toml"
                && f.problem.contains("tier1_gates")
                && f.problem.contains("security")
        }));
        assert!(report.findings.iter().any(|f| {
            f.path == "ratchet.toml"
                && f.problem.contains("tier2_gates")
                && f.problem.contains("fuzz")
        }));
        assert!(report.findings.iter().any(|f| {
            f.path == "ratchet.toml"
                && f.problem.contains("gate 'lint'")
                && f.problem.contains("starts with '#'")
        }));
        assert!(report.findings.iter().any(|f| {
            f.path == "ratchet.toml"
                && f.problem.contains("ghost")
                && f.problem.contains("src/missing/**")
                && f.problem.contains("matches zero files")
        }));
        assert!(
            !report
                .findings
                .iter()
                .any(|f| { f.path == "ratchet.toml" && f.problem.contains("src/domain/**") })
        );

        write(&dir, "src/missing/file.rs", "pub fn x() {}\n");
        write(
            &dir,
            "ratchet.toml",
            concat!(
                "[project]\nname = \"demo\"\nschema_version = 1\n\n",
                "[architecture]\nlayers = [\"domain\", \"ghost\"]\n",
                "[[architecture.part]]\nname = \"domain\"\npaths = [\"src/domain/\"]\nlayer = \"domain\"\n",
                "[[architecture.part]]\nname = \"ghost\"\npaths = [\"src/missing/**\"]\nlayer = \"ghost\"\n\n",
                "[[gate]]\nname = \"lint\"\ntier = \"0\"\ncommand = \"just lint\"\n",
                "[[gate]]\nname = \"types\"\ntier = \"0\"\ncommand = \"just types\"\n",
                "[[gate]]\nname = \"test\"\ntier = \"1\"\ncommand = \"just test\"\n",
                "[[gate]]\nname = \"security\"\ntier = \"1\"\ncommand = \"just security\"\n",
                "[[gate]]\nname = \"fuzz\"\ntier = \"2\"\ncommand = \"just fuzz\"\n\n",
                "[[guard]]\nname = \"g\"\npaths = [\"guards/**\"]\nmode = \"immutable\"\n",
            ),
        );
        write(
            &dir,
            "quality/bites.toml",
            concat!(
                "[[bite]]\ngate = \"lint\"\nname = \"b1\"\nexpect = \"err\"\nwrite = { path = \"x\", content = \"y\" }\n",
                "[[bite]]\ngate = \"types\"\nname = \"b2\"\nexpect = \"err\"\nwrite = { path = \"x\", content = \"y\" }\n",
                "[[bite]]\ngate = \"test\"\nname = \"b3\"\nexpect = \"err\"\nwrite = { path = \"x\", content = \"y\" }\n",
                "[[bite]]\ngate = \"security\"\nname = \"b4\"\nexpect = \"err\"\nwrite = { path = \"x\", content = \"y\" }\n",
                "[[bite]]\ngate = \"fuzz\"\nname = \"b5\"\nexpect = \"err\"\nwrite = { path = \"x\", content = \"y\" }\n",
            ),
        );
        let clean = run_conformance(&dir);
        assert!(clean.is_green(), "{}", clean.format_text());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn conformance_expands_justfile_concatenated_tier_gate_vars() {
        let vars = super::parse_justfile_vars(concat!(
            "tier0_tree_gates := \"lint types\"\n",
            "tier0_gates := tier0_tree_gates + ' pins' + \" extra+literal\"\n",
            "cycle_a := cycle_b\n",
            "cycle_b := cycle_a\n",
        ));
        assert_eq!(
            vars.get("tier0_gates").map(String::as_str),
            Some("lint types pins extra+literal")
        );
        assert!(vars.contains_key("cycle_a"));

        let dir = temp_dir("ratchet-toml-concat");
        write(&dir, "AGENTS.md", "load `ratchet:method`\n");
        write(
            &dir,
            "justfile",
            concat!(
                "tier0_tree_gates := \"lint types\"\n",
                "tier0_gates := tier0_tree_gates + \" pins\"\n",
                "lint:\n    echo ok\n",
                "types:\n    echo ok\n",
                "pins:\n    echo ok\n",
            ),
        );
        write(
            &dir,
            "ratchet.toml",
            concat!(
                "[project]\nname = \"demo\"\nschema_version = 1\n\n",
                "[[gate]]\nname = \"lint\"\ntier = \"0\"\ncommand = \"just lint\"\n",
                "[[gate]]\nname = \"types\"\ntier = \"0\"\ncommand = \"just types\"\n\n",
                "[[guard]]\nname = \"g\"\npaths = [\"guards/**\"]\nmode = \"immutable\"\n",
            ),
        );
        write(
            &dir,
            "quality/bites.toml",
            concat!(
                "[[bite]]\ngate = \"lint\"\nname = \"b1\"\nexpect = \"err\"\nwrite = { path = \"x\", content = \"y\" }\n",
                "[[bite]]\ngate = \"types\"\nname = \"b2\"\nexpect = \"err\"\nwrite = { path = \"x\", content = \"y\" }\n",
            ),
        );
        let missing_pins = run_conformance(&dir);
        assert!(
            missing_pins
                .findings
                .iter()
                .any(|f| f.problem.contains("gate 'pins'"))
        );
        for bogus in ["tier0_tree_gates", "+", "\""] {
            assert!(
                !missing_pins
                    .findings
                    .iter()
                    .any(|f| f.problem.contains(bogus))
            );
        }

        write(
            &dir,
            "ratchet.toml",
            concat!(
                "[project]\nname = \"demo\"\nschema_version = 1\n\n",
                "[[gate]]\nname = \"lint\"\ntier = \"0\"\ncommand = \"just lint\"\n",
                "[[gate]]\nname = \"types\"\ntier = \"0\"\ncommand = \"just types\"\n",
                "[[gate]]\nname = \"pins\"\ntier = \"0\"\ncommand = \"just pins\"\n\n",
                "[[guard]]\nname = \"g\"\npaths = [\"guards/**\"]\nmode = \"immutable\"\n",
            ),
        );
        write(
            &dir,
            "quality/bites.toml",
            concat!(
                "[[bite]]\ngate = \"lint\"\nname = \"b1\"\nexpect = \"err\"\nwrite = { path = \"x\", content = \"y\" }\n",
                "[[bite]]\ngate = \"types\"\nname = \"b2\"\nexpect = \"err\"\nwrite = { path = \"x\", content = \"y\" }\n",
                "[[bite]]\ngate = \"pins\"\nname = \"b3\"\nexpect = \"err\"\nwrite = { path = \"x\", content = \"y\" }\n",
            ),
        );
        let report = run_conformance(&dir);
        assert!(report.is_green(), "{}", report.format_text());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn restored_conformance_checks_catch_all_violations() {
        let dir = temp_dir("restored-checks");
        build_pristine_repo(&dir);
        let rep0 = run_conformance(&dir);
        assert!(rep0.is_green(), "{}", rep0.format_text());

        // Glossary variants: GLOSSARY-MAP.md short-circuit, missing, no Language, placeholder
        write(&dir, "GLOSSARY-MAP.md", "# Map\n");
        let rep0 = run_conformance(&dir);
        assert!(rep0.is_green(), "{}", rep0.format_text());
        let _ = fs::remove_file(dir.join("GLOSSARY-MAP.md"));
        let _ = fs::remove_file(dir.join("GLOSSARY.md"));
        assert!(
            run_conformance(&dir)
                .findings
                .iter()
                .any(|f| f.rule == "glossary" && f.problem == "missing")
        );
        write(&dir, "GLOSSARY.md", "# Glossary\n");
        assert!(
            run_conformance(&dir)
                .findings
                .iter()
                .any(|f| f.problem.contains("## Language"))
        );
        write(
            &dir,
            "GLOSSARY.md",
            "# Glossary\n\n## Language\n<project>\n",
        );
        assert!(
            run_conformance(&dir)
                .findings
                .iter()
                .any(|f| f.problem.contains("<project>"))
        );
        write(&dir, "GLOSSARY.md", "# Glossary\n\n## Language\nok\n");

        // Brief missing and missing sections
        let _ = fs::remove_file(dir.join("docs/design-brief.md"));
        assert!(
            run_conformance(&dir)
                .findings
                .iter()
                .any(|f| f.rule == "brief" && f.problem == "missing")
        );
        write(&dir, "docs/design-brief.md", "# Brief\n");
        assert_eq!(
            run_conformance(&dir)
                .findings
                .iter()
                .filter(|f| f.rule == "brief")
                .count(),
            2
        );
        write(
            &dir,
            "docs/design-brief.md",
            "# Brief\n\n## Slice one\nx\n\n## Explicitly out\ny\n",
        );

        // ADRs: missing dir, empty dir, gaps, bad front matter, bad status, superseded without successor,
        // dangling superseded-by, missing/empty refutation, ADR 0001 missing Ratchet method, broken citations
        let _ = fs::remove_dir_all(dir.join("docs/adr"));
        assert!(
            run_conformance(&dir)
                .findings
                .iter()
                .any(|f| f.rule == "adrs" && f.problem == "missing")
        );
        let _ = fs::create_dir_all(dir.join("docs/adr"));
        write(&dir, "docs/adr/README.txt", "ignore\n");
        let _ = fs::create_dir_all(dir.join("docs/adr/sub"));
        assert!(
            run_conformance(&dir)
                .findings
                .iter()
                .any(|f| f.problem.contains("no NNNN"))
        );
        write(
            &dir,
            "docs/adr/0001-first.md",
            "---\nstatus: bogus\n---\nNo title\n",
        );
        write(
            &dir,
            "docs/adr/0003-gap.md",
            "---\nstatus: superseded\n---\n# Gap\n\n## Refutation criterion\n\n",
        );
        write(
            &dir,
            "docs/adr/0004-bad-fm.md",
            "---\nstatus: accepted\nno closing fence\n",
        );
        write(
            &dir,
            "docs/adr/0005-sup.md",
            "---\nstatus: superseded by ADR-0001\nsuperseded-by: 0099\n---\n# Sup\n\nSee docs/adr/0088-missing.md\n\n## Refutation criterion\nok\n",
        );
        write(
            &dir,
            "docs/adr/0006-nostatus.md",
            "---\nauthor: owner\n---\n# No status\n\n## Refutation criterion\nok\n",
        );
        write(
            &dir,
            "quality/thresholds.toml",
            "[ceilings.change]\nfiles = 10\n\n[ceilings.seconds]\nlint = 5\n# ADR 0077\n\n[rust.coverage.core]\npaths = [\"src/**\"]\nabsolute = true\nline = 100.0\n",
        );
        let adr_rep = run_conformance(&dir);
        for needle in [
            "gaps or duplicates",
            "status 'bogus'",
            "opens with a '# '",
            "names its successor",
            "names no ADR in docs/adr",
            "names no observation",
            "ADR 0001 records adopting",
            "docs/adr/0088-missing.md",
            "cites ADR 0077",
            "raw line/file ceiling key(s)",
            "no `bite-all` ceiling",
        ] {
            assert!(adr_rep.findings.iter().any(|f| f.problem.contains(needle)));
        }

        // Restored binding sections: missing/placeholder Suppressions, Signs, Operability, Gate reads,
        // Default branch, Topology, Trigger kinds, Commit hooks (custom & pre-commit), Disputes, Features, PR template, Settings, Justfile sharding & coverage
        let broken_binding = "\
# Binding

## Architecture

- Composition root: none: short

## Gates

| Question | Tool | Tier | Threshold source | Entry point |
| --- | --- | --- | --- | --- |
| telemetry emitted | otel | 1 | `x` | `just tel` |
| changed flags off and on | pytest | 1 | `x` | `just flg` |
| fuzzing | later: code:undeclared-kind | 2 | `none` | `just fuzz` |

## Suppressions

| Kind | Pattern | Rule |
| --- | --- | --- |
| `x` | `p` | `badrule` |

| Question | Kinds |
| --- | --- |
| Lint | `x` |

## Signs

| Event | Signal |
| --- | --- |
| <event> | <sig> |

## Gate reads

- unknown-gate:
";
        write(&dir, "docs/process/binding.md", broken_binding);
        write(
            &dir,
            ".pre-commit-config.yaml",
            "repos:\n  - repo: local\n    hooks:\n      - id: t0\n        entry: just tier0\n",
        );
        write(&dir, ".claude/settings.json", "{}\n");
        write(
            &dir,
            "justfile",
            "tier1_sharded := \"bite\"\nbite:\n    ratchet bite\ncoverage:\n    ratchet quality coverage-groups\n",
        );
        write(
            &dir,
            "docs/disputes/0001-bad.md",
            "# Dispute\n- Status: bogus\n",
        );
        let _ = fs::remove_dir_all(dir.join("docs/features"));
        let _ = fs::remove_dir_all(dir.join("quality/snapshots"));
        let _ = fs::remove_file(dir.join("quality/mutation-register.toml"));
        write(&dir, ".github/pull_request_template.md", "# Empty PR\n");
        let rep2 = run_conformance(&dir);
        for needle in [
            "missing `- Ratchet plugin:",
            "missing or unfilled '- Default branch:'",
            "Composition root: none:",
            "code:undeclared-kind",
            "invalid rule 'badrule'",
            "Signs table still has",
            "## Telemetry",
            "## Feature flags",
            "flags.toml",
            "no entry point",
            "empty bullet",
            "no commit-msg hook",
            "runs the whole tier0",
            "does not pass `--shard`",
            "--check-unrecorded",
            "needs '- Status: open|upheld|rejected'",
            "has no '## Gate' section",
            "docs/features is missing",
            "has no '## Operability' section",
        ] {
            assert!(
                rep2.findings
                    .iter()
                    .any(|f| f.problem.contains(needle) || f.path.contains(needle))
            );
        }

        // Empty suppressions, missing sections, custom commit hook missing, missing PR template, missing disputes dir, unfilled composition root, mutation register missing key
        write(
            &dir,
            "docs/process/binding.md",
            "# Binding\n\n- Commit hooks: `.githooks`\n- Pull request template: `.github/custom_pr.md`\n\n## Architecture\n\n- Composition root: <fill>\n\n## Suppressions\n\n| Kind | Pattern | Rule |\n| --- | --- | --- |\n| <k> | <p> | rises |\n",
        );
        let _ = fs::remove_dir_all(dir.join("docs/disputes"));
        let _ = fs::remove_file(dir.join(".github/pull_request_template.md"));
        write(
            &dir,
            "quality/mutation-register.toml",
            "[[survivor]]\nreason = \"short\"\n",
        );
        let rep3 = run_conformance(&dir);
        assert!(
            rep3.findings
                .iter()
                .any(|f| f.path == "quality/snapshots" && f.problem == "missing")
        );
        write(
            &dir,
            "quality/config-digests.toml",
            "version = 1\n\n[digests]\n",
        );
        let rep3_digests = run_conformance(&dir);
        assert!(
            !rep3_digests
                .findings
                .iter()
                .any(|f| f.path == "quality/snapshots")
        );
        for needle in [
            "Composition root:' is still unfilled",
            "Suppressions table still has",
            "has no '## Signs'",
            "docs/disputes is missing",
            "survivor 1 lacks 'tool'",
            ".githooks",
            ".github/custom_pr.md",
        ] {
            assert!(
                rep3.findings
                    .iter()
                    .any(|f| f.problem.contains(needle) || f.path.contains(needle))
            );
        }
        // Empty suppressions table (no rows) + missing suppressions section
        write(
            &dir,
            "docs/process/binding.md",
            "# Binding\n\n## Suppressions\n\nempty\n",
        );
        assert!(
            run_conformance(&dir)
                .findings
                .iter()
                .any(|f| f.problem.contains("Suppressions section has no rows"))
        );
        write(&dir, "docs/process/binding.md", "# Binding\n");
        assert!(
            run_conformance(&dir)
                .findings
                .iter()
                .any(|f| f.problem.contains("has no '## Suppressions'"))
        );
        // Missing pre-commit-config.yaml
        let _ = fs::remove_file(dir.join(".pre-commit-config.yaml"));
        assert!(
            run_conformance(&dir)
                .findings
                .iter()
                .any(|f| f.rule == "commit_hooks")
        );
        // has_absolute_coverage_group false branches (valid without absolute, missing, bad)
        write(
            &dir,
            "quality/thresholds.toml",
            "[ceilings.change]\nproduct_files = 10\n\n[rust.coverage.core]\npaths = [\"src/**\"]\nline = 90.0\n",
        );
        assert!(!super::has_absolute_coverage_group(&dir));
        write(&dir, "quality/thresholds.toml", "bad = [\n");
        assert!(!super::has_absolute_coverage_group(&dir));
        let _ = fs::remove_file(dir.join("quality/thresholds.toml"));
        assert!(!super::has_absolute_coverage_group(&dir));

        // Positive (false-branch) coverage for all restored single-branch checks
        let pos = temp_dir("restored-positive");
        build_pristine_repo(&pos);
        write(
            &pos,
            "quality/thresholds.toml",
            "[ceilings.change]\ndecision_points = 40\n# ADR 0001\n\n[rust.coverage.core]\npaths = [\"src/**\"]\nabsolute = true\nline = 100.0\n",
        );
        write(
            &pos,
            "docs/disputes/0001-valid.md",
            "# Valid\n\n- Status: open\n\n## Gate\nx\n\n## Exact failure\nx\n\n## Why the gate is wrong\nx\n\n## Options\nx\n\n## Recommendation\nx\n",
        );
        write(&pos, "flags.toml", "[[flag]]\nkey = \"f\"\n");
        let _ = fs::create_dir_all(pos.join(".githooks"));
        let base_b = fs::read_to_string(pos.join("docs/process/binding.md")).unwrap_or_default();
        let ext_b = base_b.replace(
            "| duplication | jscpd | 0 | `Cargo.toml` | `just dup` |",
            "| duplication | jscpd | 0 | `Cargo.toml` | `just dup` |\n| changed flags off and on | flags | 1 | `flags.toml` | `just flg` |",
        ) + "\n- Commit hooks: `.githooks`\n\n## Feature flags\n\n- Registry: `flags.toml`\n\n## Gate reads\n\n- lint: `src/**`\n";
        write(&pos, "docs/process/binding.md", &ext_b);
        let base_jf = fs::read_to_string(pos.join("justfile")).unwrap_or_default();
        let ext_jf = format!(
            "tier1_sharded := \"bite\"\n{base_jf}\nbite:\n    ratchet bite --shard 1/1\ncoverage:\n    ratchet quality coverage-groups --check-unrecorded\n"
        );
        write(&pos, "justfile", &ext_jf);
        let _ = run_conformance(&pos);
        // Non-binding repo with empty docs/adr dir (required == false)
        let _ = fs::remove_file(pos.join("docs/process/binding.md"));
        let _ = fs::remove_dir_all(pos.join("docs/adr"));
        let _ = fs::create_dir_all(pos.join("docs/adr"));
        let _ = run_conformance(&pos);
        let _ = fs::remove_dir_all(&pos);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn check_workflows_ignores_missing_files_without_full_binding() {
        let dir = temp_dir("workflows-no-full-binding");
        let _ = fs::create_dir_all(dir.join(".github/workflows"));
        let mut findings = Vec::new();
        super::check_workflows(&dir, None, false, &mut findings);
        assert_eq!(findings, Vec::new());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn check_trigger_kinds_consistency_handles_parenthesized_boolean_expressions() {
        let declared_binding = "\
# Binding

## Triggers

| Kind | Where it lives | How to spot it |
| --- | --- | --- |
| scheduled-work | `src/` | cron |
| concurrency | `src/` | lock |
| outbound-call | `src/` | http |

## Gates

| Question | Tool | Tier | Config | Entry |
| --- | --- | --- | --- | --- |
| idempotent retries | later: code:scheduled-work or (code:concurrency and code:outbound-call) | 1 | `none` | `just retry` |
";
        let mut ok_findings = Vec::new();
        super::check_trigger_kinds_consistency(declared_binding, &mut ok_findings);
        assert_eq!(ok_findings, Vec::new());

        let undeclared_binding = "\
# Binding

## Triggers

| Kind | Where it lives | How to spot it |
| --- | --- | --- |
| scheduled-work | `src/` | cron |
| concurrency | `src/` | lock |

## Gates

| Question | Tool | Tier | Config | Entry |
| --- | --- | --- | --- | --- |
| idempotent retries | later: code:scheduled-work or (code:concurrency and not (code:outbound-call)) | 1 | `none` | `just retry` |
";
        let mut bad_findings = Vec::new();
        super::check_trigger_kinds_consistency(undeclared_binding, &mut bad_findings);
        assert_eq!(bad_findings.len(), 1);
        assert_eq!(bad_findings[0].rule, "trigger_kinds");
        assert!(bad_findings[0].problem.contains("code:outbound-call"));
    }

    #[test]
    fn accepts_life_event_signs_and_kept_suppressions_and_catches_outbound_and_expires() {
        let dir = temp_dir("r2-conformance");
        build_pristine_repo(&dir);
        write(&dir, "Dockerfile", "FROM scratch\n");
        write(&dir, "Containerfile", "FROM scratch\n");
        let base_binding =
            fs::read_to_string(dir.join("docs/process/binding.md")).unwrap_or_default();
        let aligned_binding = base_binding
            .replace("## Signs", "## Life event signs")
            .replace(
                "| `allow` | `#\\[allow\\(` | `rises` |",
                "| `allow` | `#\\[allow\\(` | `rises` |\n| `shebang` | `^#!` | `kept` |",
            )
            .replace(
                "| fuzzing | later: code:untrusted-input | 2 | `none` | `just fuzz` |",
                "| fuzzing | later: code:untrusted-input | 2 | `none` | `just fuzz` |\n| survives failing dependencies | later: code:outbound-call | 1 | `none` | `just dependency-faults` |\n| outbound SSRF refusal | later: code:outbound-call and code:untrusted-input | 1 | `none` | `just ssrf-refusal` |",
            )
            .replace(
                "| untrusted-input | `none: no parser yet` | |",
                "| untrusted-input | `none: no parser yet` | |\n| outbound-call | `src/**/*.rs` | `reqwest` |",
            );
        write(&dir, "docs/process/binding.md", &aligned_binding);
        let clean = run_conformance(&dir);
        assert!(clean.is_green(), "{}", clean.format_text());

        write(
            &dir,
            "quality/thresholds.toml",
            "[ceilings.change]\nproduct_lines = 500\nproduct_files = 10\ntest_lines = 1000\n\n[rust.coverage.core]\npaths = [\"src/**\"]\nline = 100.0\nbranch = 100.0\n",
        );
        write(
            &dir,
            "Cargo.toml",
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n\n[dependencies]\nreqwest = \"0.12\"\n",
        );
        write(
            &dir,
            "src/lib.rs",
            "// TODO: remove shim expires: 2020-01-01 (#12)\npub fn ok() -> i32 { 1 }\n",
        );
        let red = run_conformance(&dir);
        assert!(!red.is_green());
        assert!(red.findings.iter().any(|f| {
            f.rule == "quality"
                && f.problem.contains("product_lines")
                && f.problem.contains("decision_points")
        }));
        assert!(red.findings.iter().any(|f| {
            f.rule == "outbound_call"
                && f.problem.contains("Cargo.toml:6")
                && f.problem.contains("survives failing dependencies")
                && f.problem.contains("outbound SSRF refusal")
        }));
        assert!(
            red.findings
                .iter()
                .any(|f| { f.rule == "markers" && f.problem.contains("expired before") })
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn catches_unguarded_custom_allowlist_and_toml_only_outbound_calls() {
        let dir = temp_dir("r2-allowlists");
        build_pristine_repo(&dir);
        write(&dir, "scripts/lint_allowlist.toml", "exempt = []\n");
        write(&dir, "quality/waiver_list.toml", "waivers = []\n");
        let _ = crate::gates::run_snapshots(
            &dir,
            &crate::gates::SnapshotsOptions {
                group: String::from("guards"),
                mode: crate::gates::SnapshotMode::Write,
                digest: false,
            },
        );
        write(
            &dir,
            "quality/snapshots/ignored_allowlist.toml",
            "snap = 1\n",
        );
        let red = run_conformance(&dir);
        assert!(
            red.findings
                .iter()
                .any(|f| { f.rule == "manifest" && f.path == "scripts/lint_allowlist.toml" })
        );
        assert!(
            red.findings
                .iter()
                .any(|f| { f.rule == "manifest" && f.path == "quality/waiver_list.toml" })
        );
        assert!(
            !red.findings
                .iter()
                .any(|f| { f.path == "quality/snapshots/ignored_allowlist.toml" })
        );

        write(
            &dir,
            "guards/manifest.toml",
            "[[group]]\nname = \"guards\"\nedit = \"deny\"\npaths = [\"guards/**\", \"scripts/**\", \"quality/**\"]\nexclude = [\"quality/waiver_list.toml\"]\n",
        );
        let _ = crate::gates::run_settings(&dir, crate::gates::SettingsMode::Write);
        let partial = run_conformance(&dir);
        assert!(
            !partial
                .findings
                .iter()
                .any(|f| f.path == "scripts/lint_allowlist.toml")
        );
        assert!(
            partial
                .findings
                .iter()
                .any(|f| f.path == "quality/waiver_list.toml")
        );

        let minimal = temp_dir("r2-conf-toml-only");
        write(&minimal, "AGENTS.md", "load `ratchet:method`\n");
        write(
            &minimal,
            "ratchet.toml",
            "[project]\nname = \"m\"\nratchet_version = \"1.0.12\"\nschema_version = 1\napplication_types = [\"code:source\"]\nlifecycle = \"draft\"\nmerge = \"owner\"\ndefault_branch = \"main\"\n",
        );
        write(
            &minimal,
            "Cargo.toml",
            "[package]\nname = \"m\"\nversion = \"0.1.0\"\n[dependencies]\nureq = \"2\"\n",
        );
        write(&minimal, "scripts/exemptions.txt", "x\n");
        let min_rep = run_conformance(&minimal);
        assert!(min_rep.findings.iter().any(|f| f.rule == "outbound_call"));
        assert!(
            min_rep
                .findings
                .iter()
                .any(|f| f.rule == "manifest" && f.path == "scripts/exemptions.txt")
        );

        write(
            &minimal,
            "ratchet.toml",
            "[project]\nname = \"m\"\nratchet_version = \"1.0.12\"\nschema_version = 1\napplication_types = [\"code:source\"]\nlifecycle = \"draft\"\nmerge = \"owner\"\ndefault_branch = \"main\"\n\n[[guard]]\nname = \"allowlists\"\npaths = [\"scripts/**\"]\n",
        );
        write(&minimal, "quality/waiver.toml", "waivers = []\n");
        let guarded_rep = run_conformance(&minimal);
        assert!(
            !guarded_rep
                .findings
                .iter()
                .any(|f| f.rule == "manifest" && f.path == "scripts/exemptions.txt")
        );
        assert!(
            guarded_rep
                .findings
                .iter()
                .any(|f| f.rule == "manifest" && f.path == "quality/waiver.toml")
        );

        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&minimal);
    }

    #[test]
    fn conformance_loads_bites_d_only_combined_empty_and_malformed() {
        let base_cfg = "[project]\nname = \"bd\"\nratchet_version = \"1.1.1\"\nschema_version = 1\napplication_types = [\"cli\"]\nlifecycle = \"draft\"\nmerge = \"agent\"\ndefault_branch = \"main\"\n\n[[gate]]\nname = \"lint\"\nquestion = \"lint\"\ntier = \"0\"\ncommand = \"just lint\"\n\n[[gate]]\nname = \"test\"\nquestion = \"test\"\ntier = \"1\"\ncommand = \"just test\"\n";
        let bite_lint = "[[bite]]\ngate = \"lint\"\nname = \"l1\"\nexpect = [\"lint-err\"]\nwrite = { path = \"src/a.rs\", content = \"x\" }\n";
        let bite_test = "[[bite]]\ngate = \"test\"\nname = \"t1\"\nexpect = [\"test-err\"]\nwrite = { path = \"src/b.rs\", content = \"y\" }\n";

        let d_only = temp_dir("bites-d-only");
        write(&d_only, "ratchet.toml", base_cfg);
        write(&d_only, "quality/bites.d/01-lint.toml", bite_lint);
        write(&d_only, "quality/bites.d/02-test.toml", bite_test);
        write(&d_only, "docs/incidents/0001.md", "bite: test/t1\n");
        let rep_d_only = run_conformance(&d_only);
        assert!(
            !rep_d_only
                .findings
                .iter()
                .any(|f| f.rule == "bites" || f.rule == "incidents"),
            "{:?}",
            rep_d_only.findings
        );

        let d_main = temp_dir("bites-toml-only");
        write(&d_main, "ratchet.toml", base_cfg);
        write(
            &d_main,
            "quality/bites.toml",
            &format!("{bite_lint}\n{bite_test}"),
        );
        let rep_main = run_conformance(&d_main);
        assert!(
            !rep_main.findings.iter().any(|f| f.rule == "bites"),
            "{:?}",
            rep_main.findings
        );

        let d_combo = temp_dir("bites-combined");
        write(&d_combo, "ratchet.toml", base_cfg);
        write(&d_combo, "quality/bites.toml", bite_lint);
        write(&d_combo, "quality/bites.d/02-test.toml", bite_test);
        let rep_combo = run_conformance(&d_combo);
        assert!(
            !rep_combo.findings.iter().any(|f| f.rule == "bites"),
            "{:?}",
            rep_combo.findings
        );

        let d_empty = temp_dir("bites-d-empty");
        write(&d_empty, "ratchet.toml", base_cfg);
        let _ = fs::create_dir_all(d_empty.join("quality/bites.d"));
        let rep_empty = run_conformance(&d_empty);
        assert!(
            rep_empty
                .findings
                .iter()
                .any(|f| f.rule == "bites" && f.problem.contains("missing")),
            "{:?}",
            rep_empty.findings
        );

        let d_bad = temp_dir("bites-d-malformed");
        write(&d_bad, "ratchet.toml", base_cfg);
        write(&d_bad, "quality/bites.d/01-lint.toml", bite_lint);
        write(&d_bad, "quality/bites.d/99-bad.toml", "broken = [[\n");
        let rep_bad = run_conformance(&d_bad);
        assert!(
            rep_bad
                .findings
                .iter()
                .any(|f| f.rule == "bites" && f.path == "quality/bites.d/99-bad.toml"),
            "{:?}",
            rep_bad.findings
        );

        let d_utf8 = temp_dir("bites-d-utf8");
        write(&d_utf8, "ratchet.toml", base_cfg);
        write(&d_utf8, "quality/bites.d/01-lint.toml", bite_lint);
        let _ = fs::write(d_utf8.join("quality/bites.d/bad-utf8.toml"), [0xff, 0xfe]);
        let rep_utf8 = run_conformance(&d_utf8);
        assert!(
            rep_utf8.findings.iter().any(|f| f.rule == "bites"
                && f.path == "quality/bites.d/bad-utf8.toml"
                && f.problem.contains("could not read")),
            "{:?}",
            rep_utf8.findings
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let d_unreadable = temp_dir("bites-d-unreadable");
            write(&d_unreadable, "ratchet.toml", base_cfg);
            write(&d_unreadable, "quality/bites.toml", bite_lint);
            let bites_d = d_unreadable.join("quality/bites.d");
            let _ = fs::create_dir_all(&bites_d);
            write(&d_unreadable, "quality/bites.d/01-test.toml", bite_test);
            let _ = fs::set_permissions(&bites_d, fs::Permissions::from_mode(0o000));
            let unreadable = fs::read_dir(&bites_d).is_err();
            let rep_unreadable = run_conformance(&d_unreadable);
            assert!(
                !unreadable
                    || rep_unreadable.findings.iter().any(|f| f.rule == "bites"
                        && f.path == "quality/bites.d"
                        && f.problem.contains("could not list bites files")),
                "{:?}",
                rep_unreadable.findings
            );
            let _ = fs::set_permissions(&bites_d, fs::Permissions::from_mode(0o755));
            let _ = fs::remove_dir_all(&d_unreadable);
        }

        for p in [d_only, d_main, d_combo, d_empty, d_bad, d_utf8] {
            let _ = fs::remove_dir_all(&p);
        }
    }

    #[test]
    fn conformance_accepts_fixture_and_live_bites_and_rejects_invalid_mode() {
        let cfg = "[project]\nname = \"fx\"\nschema_version = 1\n[[gate]]\nname = \"lint\"\ntier = \"0\"\ncommand = \"true\"\n[[gate]]\nname = \"test\"\ntier = \"1\"\ncommand = \"true\"\n";
        let d_ok = temp_dir("fx-ok");
        write(&d_ok, "ratchet.toml", cfg);
        write(&d_ok, "src/a.rs", "fn main() {}\n");
        write(&d_ok, "quality/bites.d/fx/bad.txt", "BAD\n");
        write(
            &d_ok,
            "quality/bites.d/01-mix.toml",
            "[[bite]]\ngate = \"lint\"\nname = \"fix\"\nmode = \"fixture\"\nfixture = \"quality/bites.d/fx\"\nexpect = [\"BAD_DIAG\"]\n\n[[bite]]\ngate = \"test\"\nname = \"live\"\nmode = \"live\"\nreplace = { path = \"src/a.rs\", old = \"main\", new = \"bad\" }\nexpect = [\"TEST_DIAG\"]\n",
        );
        let rep_ok = run_conformance(&d_ok);
        assert!(
            !rep_ok.findings.iter().any(|f| f.rule == "bites"),
            "{:?}",
            rep_ok.findings
        );

        let d_bad = temp_dir("fx-bad");
        write(&d_bad, "ratchet.toml", cfg);
        write(
            &d_bad,
            "quality/bites.d/01-bad.toml",
            "[[bite]]\ngate = \"lint\"\nname = \"bad-mode\"\nmode = \"weird\"\nexpect = [\"BAD_DIAG\"]\n\n[[bite]]\ngate = \"test\"\nname = \"no-fix\"\nmode = \"fixture\"\nexpect = [\"TEST_DIAG\"]\n",
        );
        let rep_bad = run_conformance(&d_bad);
        assert!(
            rep_bad
                .findings
                .iter()
                .any(|f| f.rule == "bites" && f.problem.contains("invalid mode")),
            "{:?}",
            rep_bad.findings
        );
        assert!(
            rep_bad
                .findings
                .iter()
                .any(|f| f.rule == "bites" && f.problem.contains("requires a non-empty 'fixture'")),
            "{:?}",
            rep_bad.findings
        );

        let d_miss = temp_dir("fx-miss");
        write(&d_miss, "ratchet.toml", cfg);
        write(
            &d_miss,
            "quality/bites.d/01-miss.toml",
            "[[bite]]\ngate = \"lint\"\nname = \"miss\"\nmode = \"fixture\"\nfixture = \"quality/bites.d/nope\"\nexpect = [\"BAD_DIAG\"]\n",
        );
        let rep_miss = run_conformance(&d_miss);
        assert!(
            rep_miss
                .findings
                .iter()
                .any(|f| f.rule == "bites" && f.problem.contains("which is missing")),
            "{:?}",
            rep_miss.findings
        );

        let _ = fs::remove_dir_all(&d_ok);
        let _ = fs::remove_dir_all(&d_bad);
        let _ = fs::remove_dir_all(&d_miss);
    }
}
