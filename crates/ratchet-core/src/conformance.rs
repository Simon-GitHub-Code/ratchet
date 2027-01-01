use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::process::Command;

use crate::config::{CONFIG_FILENAME, RatchetConfig, glob_matches};
use crate::gates::{SettingsMode, base_commit, check_expires_markers, run_settings};
use crate::json::JsonValue;
use crate::owed::{self, LEDGER_REL, OwedKey};
use crate::toml::{TomlValue, parse_toml};
use crate::triggers::{
    BINDING_REL, BindingGateRow, extract_markdown_section, find_outbound_call_evidence,
    format_listing, list_tracked_files, parse_binding_gate_rows, parse_markdown_table_rows,
    parse_trigger_expr, parse_triggers_table, unbound_outbound_call_rows, unwrap_cell,
};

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
        let mut replaces = Vec::new();
        if let Some(rep) = table.get("replace") {
            collect_replaces(rep, &mut replaces);
        }
        out.entries.push(BiteEntry {
            gate,
            name,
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

fn check_agent_instructions(
    root: &Path,
    is_full_binding: bool,
    findings: &mut Vec<ConformanceFinding>,
) {
    let (name, text) = if let Ok(t) = fs::read_to_string(root.join("AGENTS.md")) {
        ("AGENTS.md", t)
    } else if let Ok(t) = fs::read_to_string(root.join("CLAUDE.md")) {
        ("CLAUDE.md", t)
    } else {
        findings.push(ConformanceFinding::new(
            "agent_instructions",
            "AGENTS.md (or CLAUDE.md)",
            "missing",
        ));
        return;
    };
    if !text.contains("ratchet:method") {
        findings.push(ConformanceFinding::new(
            "agent_instructions",
            name,
            "does not tell agents to load the ratchet:method skill",
        ));
    }
    if is_full_binding && extract_markdown_section(&text, "## Asking the owner").is_none() {
        findings.push(ConformanceFinding::new(
            "agent_instructions",
            name,
            "has no '## Asking the owner' section; copy it from the template AGENTS.md",
        ));
    }
    let preamble = text.split("\n## ").next().unwrap_or("");
    let mut seen = BTreeSet::new();
    for line in preamble.lines() {
        if let Some(rest) = line.strip_prefix("- ") {
            for plugin in KNOWN_COMPANIONS {
                if (rest.contains(&format!("`{plugin}`"))
                    || rest.contains(&format!("**{plugin}**")))
                    && !seen.insert(plugin)
                {
                    findings.push(ConformanceFinding::new(
                        "companion_lines",
                        name,
                        format!("companion plugin '{plugin}' is listed more than once"),
                    ));
                }
            }
        }
    }
}

fn check_ratchet_config(
    root: &Path,
    findings: &mut Vec<ConformanceFinding>,
) -> Option<RatchetConfig> {
    let path = root.join(CONFIG_FILENAME);
    if !path.is_file() {
        return None;
    }
    match RatchetConfig::load(&path) {
        Ok(cfg) => Some(cfg),
        Err(err) => {
            findings.push(ConformanceFinding::new(
                "binding",
                CONFIG_FILENAME,
                err.to_string(),
            ));
            None
        }
    }
}

fn check_ratchet_config_parity(
    cfg: &RatchetConfig,
    justfile: Option<&str>,
    tracked: &[String],
    findings: &mut Vec<ConformanceFinding>,
) {
    for gate in &cfg.gates {
        if gate.command.trim_start().starts_with('#') {
            findings.push(ConformanceFinding::new(
                "ratchet_config",
                CONFIG_FILENAME,
                format!(
                    "gate '{}' command starts with '#' and runs as a bash comment no-op",
                    gate.name
                ),
            ));
        }
    }
    if let Some(jf) = justfile {
        let vars = parse_justfile_vars(jf);
        let declared: BTreeSet<&str> = cfg.gates.iter().map(|g| g.name.as_str()).collect();
        for tier_var in ["tier0_gates", "tier1_gates", "tier2_gates"] {
            if let Some(val) = vars.get(tier_var) {
                for gate_name in val.split_whitespace() {
                    if !declared.contains(gate_name) {
                        findings.push(ConformanceFinding::new(
                            "ratchet_config",
                            CONFIG_FILENAME,
                            format!(
                                "justfile {tier_var} declares gate '{gate_name}', which is missing from {CONFIG_FILENAME} [[gate]]"
                            ),
                        ));
                    }
                }
            }
        }
    }
    for part in &cfg.architecture.parts {
        for pat in &part.paths {
            let matched = tracked.iter().any(|path| {
                glob_matches(pat, path) || (pat.ends_with('/') && path.starts_with(pat.as_str()))
            });
            if !matched {
                findings.push(ConformanceFinding::new(
                    "architecture",
                    CONFIG_FILENAME,
                    format!(
                        "architecture part '{}' path glob '{pat}' matches zero files in the repository",
                        part.name
                    ),
                ));
            }
        }
    }
}

fn check_binding(
    root: &Path,
    binding: &str,
    tracked: &[String],
    justfile: Option<&str>,
    findings: &mut Vec<ConformanceFinding>,
) {
    if extract_markdown_section(binding, "## Gates").is_none() {
        findings.push(ConformanceFinding::new(
            "binding",
            BINDING_REL,
            "has no '## Gates' section",
        ));
    }
    check_default_branch_line(binding, findings);
    check_architecture_section(root, binding, findings);
    check_topology_section(binding, findings);
    check_entry_points_section(binding, justfile, findings);
    check_gates_section(root, binding, findings);
    check_trigger_kinds_consistency(binding, findings);
    check_suppressions_section(binding, findings);
    check_signs_section(binding, findings);
    check_operability_section(root, binding, findings);
    check_tests_section(binding, findings);
    check_speed_section(binding, findings);
    check_comments_section(binding, findings);
    check_shared_reports_section(binding, justfile, findings);
    check_off_ci_section(root, binding, justfile, findings);
    check_documents_section(binding, tracked, findings);
    check_gate_reads_section(binding, findings);
    check_optional_sections(binding, findings);
    let (_, trigger_problems) = parse_triggers_table(binding);
    for prob in trigger_problems {
        findings.push(ConformanceFinding::new("triggers", BINDING_REL, prob));
    }
}

fn check_plugin_pin_line(binding: &str, findings: &mut Vec<ConformanceFinding>) {
    if parse_plugin_pin(binding).is_none() {
        findings.push(ConformanceFinding::new(
            "plugin_pin",
            BINDING_REL,
            "missing `- Ratchet plugin: <version> at <40-hex-sha>` pin line",
        ));
    }
}

fn check_glossary(root: &Path, findings: &mut Vec<ConformanceFinding>) {
    if root.join("GLOSSARY-MAP.md").is_file() {
        return;
    }
    let Ok(text) = fs::read_to_string(root.join("GLOSSARY.md")) else {
        findings.push(ConformanceFinding::new(
            "glossary",
            "GLOSSARY.md (or GLOSSARY-MAP.md)",
            "missing",
        ));
        return;
    };
    if extract_markdown_section(&text, "## Language").is_none() {
        findings.push(ConformanceFinding::new(
            "glossary",
            "GLOSSARY.md",
            "has no '## Language' section",
        ));
    } else if text.contains("<project>") {
        findings.push(ConformanceFinding::new(
            "glossary",
            "GLOSSARY.md",
            "still names '<project>'; name the project",
        ));
    }
}

fn check_brief(root: &Path, findings: &mut Vec<ConformanceFinding>) {
    let rel = "docs/design-brief.md";
    let Ok(text) = fs::read_to_string(root.join(rel)) else {
        findings.push(ConformanceFinding::new("brief", rel, "missing"));
        return;
    };
    for heading in ["## Slice one", "## Explicitly out"] {
        if extract_markdown_section(&text, heading).is_none() {
            findings.push(ConformanceFinding::new(
                "brief",
                rel,
                format!("has no '{heading}' section"),
            ));
        }
    }
}

fn numbered_md_files(dir: &Path) -> Vec<(u32, String, std::path::PathBuf)> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(stem) = name.strip_suffix(".md") else {
            continue;
        };
        if stem.len() > 5
            && stem.as_bytes()[4] == b'-'
            && let Ok(num) = stem[..4].parse::<u32>()
        {
            found.push((num, name, p));
        }
    }
    found.sort_by(|a, b| a.1.cmp(&b.1));
    found
}

fn check_adr_front_matter(
    rel: &str,
    text: &str,
    adrs: &BTreeSet<u32>,
    findings: &mut Vec<ConformanceFinding>,
) {
    let body = if let Some(after) = text.strip_prefix("---\n") {
        let Some((fm, rest)) = after.split_once("\n---\n") else {
            findings.push(ConformanceFinding::new(
                "adrs",
                rel,
                "opens with a '# ' title, optionally after 'status:' front matter",
            ));
            return;
        };
        let mut status: Option<&str> = None;
        let mut superseded_by: Option<&str> = None;
        for line in fm.lines() {
            if let Some(s) = line.strip_prefix("status: ") {
                status = Some(s.trim());
            } else if let Some(b) = line.strip_prefix("superseded-by: ") {
                superseded_by = Some(b.trim());
            }
        }
        if let Some(st) = status {
            let valid = matches!(
                st,
                "proposed" | "accepted" | "deprecated" | "rejected" | "superseded"
            ) || st
                .strip_prefix("superseded by ADR-")
                .is_some_and(|n| n.len() == 4 && n.bytes().all(|b| b.is_ascii_digit()));
            if !valid {
                findings.push(ConformanceFinding::new(
                    "adrs",
                    rel,
                    format!(
                        "status '{st}' is not proposed|accepted|deprecated|rejected|superseded"
                    ),
                ));
            }
            if st == "superseded" && superseded_by.is_none() {
                findings.push(ConformanceFinding::new(
                    "adrs",
                    rel,
                    "a superseded ADR names its successor: 'superseded-by: NNNN'",
                ));
            }
        }
        if let Some(by) = superseded_by
            && by.parse::<u32>().ok().is_none_or(|n| !adrs.contains(&n))
        {
            findings.push(ConformanceFinding::new(
                "adrs",
                rel,
                format!("superseded-by: {by} names no ADR in docs/adr"),
            ));
        }
        rest.trim_start_matches('\n')
    } else {
        text
    };
    if !body.starts_with("# ") {
        findings.push(ConformanceFinding::new(
            "adrs",
            rel,
            "opens with a '# ' title, optionally after 'status:' front matter",
        ));
    }
}

fn check_adrs(root: &Path, required: bool, findings: &mut Vec<ConformanceFinding>) {
    let dir = root.join("docs/adr");
    if !dir.is_dir() {
        if required {
            findings.push(ConformanceFinding::new("adrs", "docs/adr", "missing"));
        }
        return;
    }
    let files = numbered_md_files(&dir);
    if files.is_empty() {
        if required {
            findings.push(ConformanceFinding::new(
                "adrs",
                "docs/adr",
                "no NNNN-<slug>.md record",
            ));
        }
        return;
    }
    let numbers: Vec<u32> = files.iter().map(|(n, _, _)| *n).collect();
    let expected: Vec<u32> = (1..=u32::try_from(numbers.len()).unwrap_or(u32::MAX)).collect();
    if numbers != expected {
        findings.push(ConformanceFinding::new(
            "adrs",
            "docs/adr",
            format!("numbering has gaps or duplicates: {numbers:?}"),
        ));
    }
    let adrs: BTreeSet<u32> = numbers.iter().copied().collect();
    let names: BTreeSet<String> = files.iter().map(|(_, name, _)| name.clone()).collect();
    for (num, name, path) in &files {
        let rel = format!("docs/adr/{name}");
        let text = fs::read_to_string(path).unwrap_or_default();
        check_adr_front_matter(&rel, &text, &adrs, findings);
        match extract_markdown_section(&text, "## Refutation criterion") {
            None => findings.push(ConformanceFinding::new(
                "adrs",
                &rel,
                "has no '## Refutation criterion' section",
            )),
            Some(sec) if sec.trim().is_empty() => findings.push(ConformanceFinding::new(
                "adrs",
                &rel,
                "'## Refutation criterion' names no observation that would show it wrong",
            )),
            Some(_) => {}
        }
        if *num == 1 && !text.contains("Ratchet method") {
            findings.push(ConformanceFinding::new(
                "adrs",
                &rel,
                "ADR 0001 records adopting the Ratchet method",
            ));
        }
    }
    let mut cite_targets = vec![String::from(BINDING_REL), String::from(THRESHOLDS_REL)];
    for (_, name, _) in &files {
        cite_targets.push(format!("docs/adr/{name}"));
    }
    for rel in cite_targets {
        let Ok(text) = fs::read_to_string(root.join(&rel)) else {
            continue;
        };
        let mut seen = BTreeSet::new();
        let mut rest = text.as_str();
        while let Some(idx) = rest.find("docs/adr/") {
            let after = &rest[idx + 9..];
            let token: String = after
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.'))
                .collect();
            if Path::new(&token)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
                && token.len() > 8
                && token.as_bytes()[..4].iter().all(u8::is_ascii_digit)
                && token.as_bytes()[4] == b'-'
                && seen.insert(token.clone())
                && !names.contains(&token)
            {
                findings.push(ConformanceFinding::new(
                    "adrs",
                    &rel,
                    format!("references missing ADR docs/adr/{token}"),
                ));
            }
            rest = after;
        }
        if rel == THRESHOLDS_REL {
            let mut seen_nums = BTreeSet::new();
            for num in extract_adr_numbers(&text) {
                if seen_nums.insert(num) && !adrs.contains(&num) {
                    findings.push(ConformanceFinding::new(
                        "adrs",
                        &rel,
                        format!("cites ADR {num:04}, which docs/adr does not hold"),
                    ));
                }
            }
        }
    }
}

fn check_default_branch_line(binding: &str, findings: &mut Vec<ConformanceFinding>) {
    let found = binding.lines().find_map(|l| {
        l.trim()
            .strip_prefix("- Default branch:")
            .map(|r| r.trim().trim_matches('`').trim())
    });
    if found.is_none_or(|v| v.is_empty() || v.starts_with('<')) {
        findings.push(ConformanceFinding::new(
            "default_branch",
            BINDING_REL,
            "missing or unfilled '- Default branch:' line",
        ));
    }
}

fn check_topology_section(binding: &str, findings: &mut Vec<ConformanceFinding>) {
    let Some(section) = extract_markdown_section(binding, "## Architecture") else {
        return;
    };
    let bullets = parse_bullets(&section);
    if let Some(val) = bullets.get("Composition root") {
        let trimmed = val.trim().trim_matches('`').trim();
        if trimmed.is_empty() || trimmed.starts_with('<') {
            findings.push(ConformanceFinding::new(
                "topology",
                BINDING_REL,
                "'- Composition root:' is still unfilled",
            ));
        } else if let Some(reason) = trimmed.strip_prefix("none:")
            && reason.trim().len() < 10
        {
            findings.push(ConformanceFinding::new(
                "topology",
                BINDING_REL,
                "'- Composition root: none:' needs a reason of 10+ characters",
            ));
        }
    }
}

fn check_trigger_kinds_consistency(binding: &str, findings: &mut Vec<ConformanceFinding>) {
    let (kinds, _) = parse_triggers_table(binding);
    let declared: BTreeSet<&str> = kinds.iter().map(|k| k.name.as_str()).collect();
    for row in parse_binding_gate_rows(binding) {
        if let Some(expr) = row.later_trigger() {
            for token in expr.split(|c: char| c.is_whitespace() || matches!(c, '(' | ')')) {
                if let Some(code_kind) = token.strip_prefix("code:")
                    && !code_kind.is_empty()
                    && !declared.contains(code_kind)
                {
                    findings.push(ConformanceFinding::new(
                        "trigger_kinds",
                        BINDING_REL,
                        format!(
                            "gate '{}' waits on `code:{code_kind}`, which '## Triggers' does not declare",
                            row.question
                        ),
                    ));
                }
            }
        }
    }
}

fn check_suppressions_section(binding: &str, findings: &mut Vec<ConformanceFinding>) {
    let Some(section) = extract_markdown_section(binding, "## Suppressions") else {
        findings.push(ConformanceFinding::new(
            "suppressions",
            BINDING_REL,
            "has no '## Suppressions' section",
        ));
        return;
    };
    let rows = parse_markdown_table_rows(&section);
    if rows.is_empty() {
        findings.push(ConformanceFinding::new(
            "suppressions",
            BINDING_REL,
            "the Suppressions section has no rows",
        ));
        return;
    }
    for row in &rows {
        if row.iter().any(|c| c.starts_with('<')) {
            findings.push(ConformanceFinding::new(
                "suppressions",
                BINDING_REL,
                "the Suppressions table still has the template's placeholder row",
            ));
            break;
        }
        if row.len() >= 3 {
            let rule = unwrap_cell(&row[2]).to_ascii_lowercase();
            if !matches!(rule.as_str(), "rises" | "never" | "kept") && !rule.starts_with("none:") {
                findings.push(ConformanceFinding::new(
                    "suppressions",
                    BINDING_REL,
                    format!(
                        "Suppressions row '{}' has invalid rule '{rule}'",
                        unwrap_cell(&row[0])
                    ),
                ));
            }
        }
    }
}

fn check_signs_section(binding: &str, findings: &mut Vec<ConformanceFinding>) {
    let Some(section) = extract_markdown_section(binding, "## Life event signs")
        .or_else(|| extract_markdown_section(binding, "## Signs"))
    else {
        findings.push(ConformanceFinding::new(
            "signs",
            BINDING_REL,
            "has no '## Signs' or '## Life event signs' section",
        ));
        return;
    };
    for row in parse_markdown_table_rows(&section) {
        if row.iter().any(|c| c.starts_with('<')) {
            findings.push(ConformanceFinding::new(
                "signs",
                BINDING_REL,
                "the Signs table still has the template's placeholder row",
            ));
            break;
        }
    }
}

fn check_operability_section(root: &Path, binding: &str, findings: &mut Vec<ConformanceFinding>) {
    let rows = parse_binding_gate_rows(binding);
    let is_bound = |q: &str| rows.iter().any(|r| r.question == q && r.is_bound());
    if (is_bound("telemetry emitted") || is_bound("telemetry arrives"))
        && extract_markdown_section(binding, "## Telemetry").is_none()
    {
        findings.push(ConformanceFinding::new(
            "operability",
            BINDING_REL,
            "a telemetry gate is bound and '## Telemetry' is missing",
        ));
    }
    if is_bound("changed flags off and on") || is_bound("no flag past its removal date") {
        if extract_markdown_section(binding, "## Feature flags").is_none() {
            findings.push(ConformanceFinding::new(
                "operability",
                BINDING_REL,
                "a feature-flag gate is bound and '## Feature flags' is missing",
            ));
        }
        if !root.join("flags.toml").is_file() {
            findings.push(ConformanceFinding::new(
                "operability",
                "flags.toml",
                "missing while a feature-flag gate is bound",
            ));
        }
    }
}

fn check_gate_reads_section(binding: &str, findings: &mut Vec<ConformanceFinding>) {
    let Some(section) = extract_markdown_section(binding, "## Gate reads") else {
        return;
    };
    let known: BTreeSet<String> = parse_binding_gate_rows(binding)
        .into_iter()
        .map(|r| r.gate().to_owned())
        .filter(|g| !g.is_empty())
        .collect();
    for line in section.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("- ")
            && let Some((gate_raw, paths_raw)) = rest.split_once(':')
        {
            let gate = gate_raw.trim().trim_matches('`');
            if !known.is_empty() && !known.contains(gate) {
                findings.push(ConformanceFinding::new(
                    "gate_reads",
                    BINDING_REL,
                    format!("'## Gate reads' has a bullet for '{gate}', no entry point"),
                ));
            }
            if extract_ticked(paths_raw).is_empty() {
                findings.push(ConformanceFinding::new(
                    "gate_reads",
                    BINDING_REL,
                    format!("'## Gate reads' has an empty bullet for '{gate}'"),
                ));
            }
        }
    }
}

fn check_commit_hooks(root: &Path, binding: &str, findings: &mut Vec<ConformanceFinding>) {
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

fn check_settings_sync(root: &Path, findings: &mut Vec<ConformanceFinding>) {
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

fn check_disputes_dir(root: &Path, required: bool, findings: &mut Vec<ConformanceFinding>) {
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

fn check_features_dir(root: &Path, findings: &mut Vec<ConformanceFinding>) {
    if !root.join("docs/features").is_dir() {
        findings.push(ConformanceFinding::new(
            "features",
            "docs/features/.gitkeep",
            "the directory docs/features is missing",
        ));
    }
}

fn check_pr_template(root: &Path, binding: &str, findings: &mut Vec<ConformanceFinding>) {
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

fn check_architecture_section(root: &Path, binding: &str, findings: &mut Vec<ConformanceFinding>) {
    let Some(section) = extract_markdown_section(binding, "## Architecture") else {
        findings.push(ConformanceFinding::new(
            "architecture",
            BINDING_REL,
            "has no '## Architecture' section",
        ));
        return;
    };
    let bullets = parse_bullets(&section);
    let decision = bullets.get("Decision").map_or("", String::as_str);
    let decision_path = extract_ticked(decision).into_iter().next();
    match decision_path {
        Some(rel) if !decision.starts_with('<') => {
            if !rel.starts_with("docs/adr/") || rel.contains("..") {
                findings.push(ConformanceFinding::new(
                    "architecture",
                    BINDING_REL,
                    format!("the architecture decision record {rel} is not under docs/adr/"),
                ));
            } else if let Ok(adr_text) = fs::read_to_string(root.join(&rel)) {
                check_architecture_adr(&rel, &adr_text, findings);
            } else {
                findings.push(ConformanceFinding::new(
                    "architecture",
                    BINDING_REL,
                    format!("the architecture decision record {rel} is missing"),
                ));
            }
        }
        _ => findings.push(ConformanceFinding::new(
            "architecture",
            BINDING_REL,
            "the Architecture section's '- Decision:' line names no record",
        )),
    }
    let rows = parse_markdown_table_rows(&section);
    if rows.is_empty() {
        findings.push(ConformanceFinding::new(
            "architecture",
            BINDING_REL,
            "the Architecture section declares no part",
        ));
        return;
    }
    let part_names: BTreeSet<String> = rows
        .iter()
        .filter_map(|r| r.first())
        .map(|s| s.trim().to_owned())
        .collect();
    for row in &rows {
        let name = row.first().map_or("", String::as_str);
        let path_cell = row.get(1).map_or("", String::as_str);
        let deps_cell = row.get(2).map_or("", String::as_str);
        if name.is_empty()
            || name.starts_with('<')
            || path_cell.is_empty()
            || path_cell.starts_with('<')
            || deps_cell.is_empty()
            || deps_cell.starts_with('<')
        {
            findings.push(ConformanceFinding::new(
                "architecture",
                BINDING_REL,
                format!("the Architecture table's row '{name}' has a cell still to fill"),
            ));
            continue;
        }
        if extract_ticked(path_cell).is_empty() {
            findings.push(ConformanceFinding::new(
                "architecture",
                BINDING_REL,
                format!("part '{name}' gives no path in backticks"),
            ));
        }
        for dep in deps_cell.split(',') {
            let cleaned = dep.trim().trim_matches('`');
            if cleaned != "nothing" && !part_names.contains(cleaned) {
                findings.push(ConformanceFinding::new(
                    "architecture",
                    BINDING_REL,
                    format!(
                        "part '{name}' may depend on '{cleaned}', which the Architecture table does not declare"
                    ),
                ));
            }
        }
    }
}

fn check_architecture_adr(rel: &str, text: &str, findings: &mut Vec<ConformanceFinding>) {
    let decision = extract_markdown_section(text, "## Decision").unwrap_or_default();
    if decision.trim().is_empty() {
        findings.push(ConformanceFinding::new(
            "architecture",
            rel,
            "has no '## Decision' section",
        ));
    }
    let chosen = parse_bullets(&decision)
        .get("Chosen by")
        .cloned()
        .unwrap_or_default();
    if chosen.is_empty() || chosen.starts_with('<') {
        findings.push(ConformanceFinding::new(
            "architecture",
            rel,
            "has no '- Chosen by:' line under '## Decision'",
        ));
    }
    let options = extract_markdown_section(text, "## Considered options").unwrap_or_default();
    let alt_count = options
        .lines()
        .filter(|l| l.starts_with("- ") && l.len() > 2)
        .count();
    if alt_count < 2 {
        findings.push(ConformanceFinding::new(
            "architecture",
            rel,
            format!(
                "lists {alt_count} alternatives under '## Considered options'; needs at least 2"
            ),
        ));
    }
    for heading in ["## Reversal cost", "## Refutation criterion"] {
        let body = extract_markdown_section(text, heading).unwrap_or_default();
        if body.trim().is_empty() {
            findings.push(ConformanceFinding::new(
                "architecture",
                rel,
                format!("says nothing under '{heading}'"),
            ));
        }
    }
}

fn check_entry_points_section(
    binding: &str,
    justfile: Option<&str>,
    findings: &mut Vec<ConformanceFinding>,
) {
    let Some(section) = extract_markdown_section(binding, "## Entry points") else {
        findings.push(ConformanceFinding::new(
            "binding",
            BINDING_REL,
            "has no '## Entry points' section",
        ));
        return;
    };
    let mut commands = BTreeMap::new();
    for row in parse_markdown_table_rows(&section) {
        if row.len() >= 2 {
            commands.insert(unwrap_cell(&row[0]), row[1].clone());
        }
    }
    let recipes = justfile.map(parse_justfile_recipes).unwrap_or_default();
    for name in REQUIRED_ENTRY_POINTS {
        let Some(cmd) = commands.get(name) else {
            findings.push(ConformanceFinding::new(
                "binding",
                BINDING_REL,
                format!("entry point '{name}' is missing from '## Entry points'"),
            ));
            continue;
        };
        if cmd.trim().is_empty() || cmd.contains('<') {
            findings.push(ConformanceFinding::new(
                "binding",
                BINDING_REL,
                format!("entry point '{name}' names no command"),
            ));
            continue;
        }
        if justfile.is_some()
            && let Some(recipe) = extract_just_recipe(&unwrap_cell(cmd))
            && !recipes.contains(&recipe)
        {
            findings.push(ConformanceFinding::new(
                "binding",
                "justfile",
                format!("recipe `{recipe}` named by entry point '{name}' is missing"),
            ));
        }
    }
}

fn check_gates_section(root: &Path, binding: &str, findings: &mut Vec<ConformanceFinding>) {
    let app_types = parse_application_types(binding);
    match &app_types {
        None => findings.push(ConformanceFinding::new(
            "binding",
            BINDING_REL,
            "has no '- Application types:' line",
        )),
        Some(list) if list.is_empty() => findings.push(ConformanceFinding::new(
            "binding",
            BINDING_REL,
            "'- Application types:' names nothing",
        )),
        Some(list) => {
            for t in list {
                if !KNOWN_APP_TYPES.contains(&t.as_str()) {
                    findings.push(ConformanceFinding::new(
                        "binding",
                        BINDING_REL,
                        format!("'- Application types:' names unknown type '{t}'"),
                    ));
                }
            }
        }
    }
    for line in binding.lines() {
        if let Some(rest) = line.strip_prefix("- Stakes:") {
            let val = rest.trim().trim_matches('`').trim();
            if !KNOWN_STAKES.contains(&val) {
                findings.push(ConformanceFinding::new(
                    "binding",
                    BINDING_REL,
                    format!("'- Stakes:' names '{val}'; write standard or high-consequence"),
                ));
            }
        }
    }
    let adrs = numbered_adr_ids(root);
    let rows = parse_binding_gate_rows(binding);
    for row in &rows {
        check_gate_row(row, &adrs, findings);
    }
}

fn check_gate_row(
    row: &BindingGateRow,
    adrs: &BTreeSet<u32>,
    findings: &mut Vec<ConformanceFinding>,
) {
    if row.tool.trim().is_empty() {
        findings.push(ConformanceFinding::new(
            "binding",
            BINDING_REL,
            format!("gate '{}' names no tool", row.question),
        ));
        return;
    }
    if let Some(trigger) = row.later_trigger() {
        if let Err(err) = parse_trigger_expr(trigger) {
            findings.push(ConformanceFinding::new(
                "binding",
                BINDING_REL,
                format!(
                    "gate '{}' has invalid later trigger '{trigger}': {err}",
                    row.question
                ),
            ));
        }
        return;
    }
    if !row.is_none() {
        return;
    }
    let reason = row
        .tool
        .trim()
        .trim_matches('`')
        .strip_prefix("none")
        .unwrap_or("")
        .trim_start_matches(|c: char| c.is_whitespace() || matches!(c, ':' | ',' | ';' | '-'))
        .trim();
    let exempt_not_a = reason.contains("not a ")
        || reason.contains("not an ")
        || reason.contains("standard stakes")
        || reason.contains("not high-consequence");
    if exempt_not_a {
        return;
    }
    if reason.len() < 10 {
        findings.push(ConformanceFinding::new(
            "binding",
            BINDING_REL,
            format!(
                "gate '{}' is bound to none without a reason of 10+ characters",
                row.question
            ),
        ));
        return;
    }
    let cited = extract_adr_numbers(reason);
    if cited.is_empty() {
        findings.push(ConformanceFinding::new(
            "binding",
            BINDING_REL,
            format!(
                "gate '{}' is bound to none and names no ADR that accepts the gap",
                row.question
            ),
        ));
    } else if let Some(missing) = cited.into_iter().find(|n| !adrs.contains(n)) {
        findings.push(ConformanceFinding::new(
            "binding",
            BINDING_REL,
            format!(
                "gate '{}' is bound to none under ADR {missing:04}, which docs/adr does not hold",
                row.question
            ),
        ));
    }
}

fn check_tests_section(binding: &str, findings: &mut Vec<ConformanceFinding>) {
    let Some(section) = extract_markdown_section(binding, "## Tests") else {
        findings.push(ConformanceFinding::new(
            "binding",
            BINDING_REL,
            "has no '## Tests' section",
        ));
        return;
    };
    let rows = parse_markdown_table_rows(&section);
    for row in &rows {
        if row.iter().any(|cell| cell.starts_with('<')) {
            findings.push(ConformanceFinding::new(
                "changed_tests",
                BINDING_REL,
                "the Tests section table still has a placeholder row",
            ));
            break;
        }
    }
    if extract_markdown_section(binding, "## Test paths").is_none() {
        findings.push(ConformanceFinding::new(
            "binding",
            BINDING_REL,
            "has no '## Test paths' section",
        ));
    }
}

fn check_speed_section(binding: &str, findings: &mut Vec<ConformanceFinding>) {
    let Some(section) = extract_markdown_section(binding, "## Speed") else {
        findings.push(ConformanceFinding::new(
            "speed",
            BINDING_REL,
            "has no '## Speed' section",
        ));
        return;
    };
    let bullets = parse_bullets(&section);
    for part in SPEED_PARTS {
        match bullets.get(part) {
            None => findings.push(ConformanceFinding::new(
                "speed",
                BINDING_REL,
                format!("the Speed section has no '- {part}:' line"),
            )),
            Some(val) if val.trim().is_empty() || val.trim().starts_with('<') => {
                findings.push(ConformanceFinding::new(
                    "speed",
                    BINDING_REL,
                    format!("the Speed section's '- {part}:' line is still unfilled"),
                ));
            }
            Some(val) if part == "Shards" => {
                let valid = val.trim().parse::<u32>().is_ok_and(|n| n > 0);
                if !valid {
                    findings.push(ConformanceFinding::new(
                        "speed",
                        BINDING_REL,
                        "the Speed section's '- Shards:' line is not a positive whole number",
                    ));
                }
            }
            _ => {}
        }
    }
    if let Some(runner) = bullets.get("Benchmark runner") {
        let lower = runner.trim().to_ascii_lowercase();
        if lower.starts_with("none")
            && (!lower.starts_with("none:") || runner.trim()[5..].trim().len() < 10)
        {
            findings.push(ConformanceFinding::new(
                "off_ci_suites",
                BINDING_REL,
                "the Speed section's '- Benchmark runner:' line says none with no reason",
            ));
        }
    }
}

fn check_comments_section(binding: &str, findings: &mut Vec<ConformanceFinding>) {
    let Some(section) = extract_markdown_section(binding, "## Comments") else {
        findings.push(ConformanceFinding::new(
            "comments_section",
            BINDING_REL,
            "has no '## Comments' section",
        ));
        return;
    };
    let rows = parse_markdown_table_rows(&section);
    if rows.is_empty() {
        findings.push(ConformanceFinding::new(
            "comments_section",
            BINDING_REL,
            "the Comments section lacks its file-kinds table",
        ));
        return;
    }
    for row in &rows {
        if row.iter().any(|c| c.starts_with('<')) {
            findings.push(ConformanceFinding::new(
                "comments_section",
                BINDING_REL,
                "the Comments table still has the template's placeholder row",
            ));
            break;
        }
    }
}

fn check_shared_reports_section(
    binding: &str,
    justfile: Option<&str>,
    findings: &mut Vec<ConformanceFinding>,
) {
    let Some(section) = extract_markdown_section(binding, "## Shared reports") else {
        findings.push(ConformanceFinding::new(
            "shared_reports",
            BINDING_REL,
            "has no '## Shared reports' section",
        ));
        return;
    };
    let recipes = justfile.map(parse_justfile_recipes).unwrap_or_default();
    for row in parse_markdown_table_rows(&section) {
        if row.iter().any(|c| c.starts_with('<')) {
            findings.push(ConformanceFinding::new(
                "shared_reports",
                BINDING_REL,
                "the Shared reports table still has the template's placeholder row",
            ));
            continue;
        }
        let first = unwrap_cell(row.first().map_or("", String::as_str));
        if first.to_ascii_lowercase().starts_with("none:") {
            continue;
        }
        if let Some(prod) = row.get(1)
            && justfile.is_some()
            && let Some(recipe) = extract_just_recipe(&unwrap_cell(prod))
            && !recipes.contains(&recipe)
        {
            findings.push(ConformanceFinding::new(
                "shared_reports",
                BINDING_REL,
                format!("Shared reports row '{first}' names producer `{recipe}`, which is no recipe of justfile"),
            ));
        }
    }
}

fn check_off_ci_section(
    root: &Path,
    binding: &str,
    justfile: Option<&str>,
    findings: &mut Vec<ConformanceFinding>,
) {
    let Some(section) = extract_markdown_section(binding, "## Off-CI suites") else {
        findings.push(ConformanceFinding::new(
            "off_ci_suites",
            BINDING_REL,
            "has no '## Off-CI suites' section",
        ));
        return;
    };
    let rows = parse_markdown_table_rows(&section);
    if rows.is_empty() {
        findings.push(ConformanceFinding::new(
            "off_ci_suites",
            BINDING_REL,
            "'## Off-CI suites' table has no rows; name each off-CI suite or write `none: <reason>`",
        ));
        return;
    }
    let just_vars = justfile.map(parse_justfile_vars).unwrap_or_default();
    let ci_text = fs::read_to_string(root.join(WORKFLOWS_DIR).join("ci.yml")).unwrap_or_default();
    let deep_text =
        fs::read_to_string(root.join(WORKFLOWS_DIR).join("deep.yml")).unwrap_or_default();
    let mut seen_names = BTreeSet::new();
    for row in &rows {
        if row.iter().any(|c| c.starts_with('<')) {
            findings.push(ConformanceFinding::new(
                "off_ci_suites",
                BINDING_REL,
                "the Off-CI suites table still has the template's placeholder row",
            ));
            continue;
        }
        let name = unwrap_cell(row.first().map_or("", String::as_str));
        if name.to_ascii_lowercase().starts_with("none:") {
            if name[5..].trim().len() < 10 {
                findings.push(ConformanceFinding::new(
                    "off_ci_suites",
                    BINDING_REL,
                    "an Off-CI suites row says none with no reason: say why",
                ));
            }
            continue;
        }
        if !seen_names.insert(name.clone()) {
            findings.push(ConformanceFinding::new(
                "off_ci_suites",
                BINDING_REL,
                format!("the Off-CI suites table names '{name}' more than once"),
            ));
            continue;
        }
        let entry = row.get(1).map_or("", String::as_str);
        let why = row.get(2).map_or("", String::as_str).trim();
        let excluded = row.get(3).map_or("", String::as_str).trim();
        let Some(rec) = extract_just_recipe(&unwrap_cell(entry)) else {
            findings.push(ConformanceFinding::new(
                "off_ci_suites",
                BINDING_REL,
                format!("the Off-CI suites row '{name}' needs one backticked `just <recipe>` Entry point"),
            ));
            continue;
        };
        if why.len() < 10 {
            findings.push(ConformanceFinding::new(
                "off_ci_suites",
                BINDING_REL,
                format!("the Off-CI suites row '{name}' needs a concrete Why off-CI reason (10+ characters)"),
            ));
        }
        if excluded.len() < 10 {
            findings.push(ConformanceFinding::new(
                "off_ci_suites",
                BINDING_REL,
                format!("the Off-CI suites row '{name}' needs a concrete Excluded from CI by mechanism (10+ characters)"),
            ));
        }
        for var in CI_TIER_VARS {
            if let Some(val) = just_vars.get(var)
                && val.split_whitespace().any(|tok| tok == rec)
            {
                findings.push(ConformanceFinding::new(
                    "off_ci_suites",
                    "justfile",
                    format!(
                        "off-CI suite '{name}' recipe `{rec}` appears in CI tier variable `{var}`"
                    ),
                ));
            }
        }
        for (wf_name, wf_text) in [("ci.yml", &ci_text), ("deep.yml", &deep_text)] {
            if workflow_invokes_recipe(wf_text, &rec) {
                findings.push(ConformanceFinding::new(
                    "off_ci_suites",
                    format!("{WORKFLOWS_DIR}/{wf_name}"),
                    format!("off-CI suite '{name}' recipe `{rec}` is invoked in {wf_name}"),
                ));
            }
        }
    }
}

fn check_documents_section(
    binding: &str,
    tracked: &[String],
    findings: &mut Vec<ConformanceFinding>,
) {
    let Some(section) = extract_markdown_section(binding, "## Documents") else {
        findings.push(ConformanceFinding::new(
            "documents",
            BINDING_REL,
            "has no '## Documents' section",
        ));
        return;
    };
    let bullets = parse_bullets(&section);
    if let Some(after) = bullets.get("Prune after")
        && after.trim().parse::<u32>().map_or(true, |n| n == 0)
    {
        findings.push(ConformanceFinding::new(
            "documents",
            BINDING_REL,
            "`- Prune after:` is not a whole number of merges, one or more",
        ));
    }
    let mut globs: Vec<String> = SHIPPED_DOC_GLOBS.iter().map(|s| String::from(*s)).collect();
    globs.push(String::from("docs/features/*/spec.md"));
    let mut seen = BTreeSet::new();
    for row in parse_markdown_table_rows(&section) {
        let name = unwrap_cell(row.first().map_or("", String::as_str));
        let path_cell = row.get(1).map_or("", String::as_str);
        let prune_cell = row.get(2).map_or("", String::as_str).trim();
        if name.starts_with('<') || path_cell.starts_with('<') || prune_cell.starts_with('<') {
            findings.push(ConformanceFinding::new(
                "documents",
                BINDING_REL,
                "the Documents table still has the template's placeholder row",
            ));
            continue;
        }
        if !seen.insert(name.clone()) {
            findings.push(ConformanceFinding::new(
                "documents",
                BINDING_REL,
                format!("the Documents table lists kind '{name}' twice"),
            ));
            continue;
        }
        let row_globs = extract_ticked(path_cell);
        if row_globs.is_empty() {
            findings.push(ConformanceFinding::new(
                "documents",
                BINDING_REL,
                format!("Documents kind '{name}' names no paths in backticks"),
            ));
        }
        let prune_word = prune_cell
            .trim_matches('`')
            .split_whitespace()
            .next()
            .unwrap_or("");
        if prune_word != "never" && prune_word != "pass" {
            findings.push(ConformanceFinding::new(
                "documents",
                BINDING_REL,
                format!("Documents kind '{name}' has Prune of neither `never` nor `pass`"),
            ));
        }
        globs.extend(row_globs);
    }
    for path in tracked {
        let is_md = Path::new(path)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("md"));
        if is_md && !globs.iter().any(|g| glob_matches(g, path)) {
            findings.push(ConformanceFinding::new(
                "documents",
                path.clone(),
                "tracked Markdown file matches no kind in '## Documents'",
            ));
        }
    }
}

fn check_optional_sections(binding: &str, findings: &mut Vec<ConformanceFinding>) {
    for heading in [
        "## Formal verification",
        "## Image pins",
        "## Container images",
        "## Recorded outputs",
        "## Expect outputs",
    ] {
        if let Some(section) = extract_markdown_section(binding, heading) {
            for row in parse_markdown_table_rows(&section) {
                if row.iter().any(|c| c.starts_with('<')) {
                    findings.push(ConformanceFinding::new(
                        "pins",
                        BINDING_REL,
                        format!("'{heading}' still has the template's placeholder row"),
                    ));
                    break;
                }
            }
        }
    }
}

fn check_justfile(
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

fn has_absolute_coverage_group(root: &Path) -> bool {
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

fn check_workflows(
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

fn check_ci_workflow(text: &str, is_full_binding: bool, findings: &mut Vec<ConformanceFinding>) {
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

fn check_deep_workflow(text: &str, findings: &mut Vec<ConformanceFinding>) {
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

fn check_merge_workflow(text: &str, findings: &mut Vec<ConformanceFinding>) {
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

fn check_unguarded_allowlist_files(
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

fn check_outbound_call_safeguards(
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

fn check_expires_markers_conformance(root: &Path, findings: &mut Vec<ConformanceFinding>) {
    let base = base_commit(root, None);
    for line in check_expires_markers(root, base.as_deref(), false, None) {
        let loc = line.split_once(": ").map_or(line.as_str(), |(l, _)| l);
        let path = loc.split(':').next().unwrap_or(loc).to_owned();
        findings.push(ConformanceFinding::new("markers", path, line));
    }
}

fn check_guards_and_doors(
    root: &Path,
    ratchet_cfg: Option<&RatchetConfig>,
    is_full_binding: bool,
    tracked: &[String],
    findings: &mut Vec<ConformanceFinding>,
) {
    let manifest_path = root.join(MANIFEST_REL);
    let Ok(text) = fs::read_to_string(&manifest_path) else {
        if is_full_binding && ratchet_cfg.is_none_or(|c| c.guards.is_empty()) {
            findings.push(ConformanceFinding::new("manifest", MANIFEST_REL, "missing"));
        }
        let cfg_groups: Vec<(Vec<String>, Vec<String>)> = ratchet_cfg
            .map(|c| {
                c.guards
                    .iter()
                    .map(|g| (g.paths.clone(), Vec::new()))
                    .collect()
            })
            .unwrap_or_default();
        check_unguarded_allowlist_files(tracked, &cfg_groups, findings);
        return;
    };
    let table = match parse_toml(&text) {
        Ok(t) => t,
        Err(err) => {
            findings.push(ConformanceFinding::new(
                "manifest",
                MANIFEST_REL,
                format!("does not parse: {err}"),
            ));
            return;
        }
    };
    let mut guards_protected = false;
    let mut manifest_groups: Vec<(Vec<String>, Vec<String>)> = Vec::new();
    if let Some(groups) = table.get("group").and_then(TomlValue::as_array) {
        let mut seen = BTreeSet::new();
        for (idx, item) in groups.iter().enumerate() {
            let Some(g) = item.as_table() else {
                findings.push(ConformanceFinding::new(
                    "manifest",
                    MANIFEST_REL,
                    format!("group {} is not a table", idx + 1),
                ));
                continue;
            };
            let name = g.get("name").and_then(TomlValue::as_str).unwrap_or("");
            if name.is_empty() || !seen.insert(name.to_owned()) {
                findings.push(ConformanceFinding::new(
                    "manifest",
                    MANIFEST_REL,
                    format!("group {} has missing or duplicate name '{name}'", idx + 1),
                ));
            }
            if let Some(edit) = g.get("edit").and_then(TomlValue::as_str)
                && !MANIFEST_EDIT_MODES.contains(&edit)
            {
                findings.push(ConformanceFinding::new(
                    "manifest",
                    MANIFEST_REL,
                    format!("group '{name}' has invalid edit mode '{edit}'"),
                ));
            }
            let paths = g
                .get("paths")
                .and_then(TomlValue::as_string_list)
                .unwrap_or_default();
            let exclude = g
                .get("exclude")
                .and_then(TomlValue::as_string_list)
                .unwrap_or_default();
            if paths.is_empty() {
                findings.push(ConformanceFinding::new(
                    "manifest",
                    MANIFEST_REL,
                    format!("group '{name}' has empty paths list"),
                ));
            } else {
                manifest_groups.push((paths.clone(), exclude));
            }
            if paths.iter().any(|p| p == "guards/**" || p == MANIFEST_REL) {
                guards_protected = true;
            }
        }
    } else {
        findings.push(ConformanceFinding::new(
            "manifest",
            MANIFEST_REL,
            "defines no [[group]] entries",
        ));
    }
    check_unguarded_allowlist_files(tracked, &manifest_groups, findings);
    if !guards_protected {
        findings.push(ConformanceFinding::new(
            "manifest",
            MANIFEST_REL,
            "no guard group protects `guards/**`",
        ));
    }
    check_manifest_doors(&table, findings);
}

fn check_manifest_doors(
    table: &BTreeMap<String, TomlValue>,
    findings: &mut Vec<ConformanceFinding>,
) {
    if let Some(doors) = table.get("door").and_then(TomlValue::as_array) {
        let mut seen_doors = BTreeSet::new();
        for (idx, item) in doors.iter().enumerate() {
            let Some(d) = item.as_table() else {
                findings.push(ConformanceFinding::new(
                    "doors",
                    MANIFEST_REL,
                    format!("door {} is not a table", idx + 1),
                ));
                continue;
            };
            let name = d.get("name").and_then(TomlValue::as_str).unwrap_or("");
            if name.is_empty() || !seen_doors.insert(name.to_owned()) {
                findings.push(ConformanceFinding::new(
                    "doors",
                    MANIFEST_REL,
                    format!("door {} has missing or duplicate name '{name}'", idx + 1),
                ));
            }
            let kind = d
                .get("on")
                .or_else(|| d.get("kind"))
                .and_then(TomlValue::as_str)
                .unwrap_or("change");
            if !DOOR_KINDS.contains(&kind) {
                findings.push(ConformanceFinding::new(
                    "doors",
                    MANIFEST_REL,
                    format!("door '{name}' has invalid trigger '{kind}'; expected change, rewrite, or removal"),
                ));
            }
            let paths = d
                .get("paths")
                .and_then(TomlValue::as_string_list)
                .unwrap_or_default();
            if paths.is_empty() {
                findings.push(ConformanceFinding::new(
                    "doors",
                    MANIFEST_REL,
                    format!("door '{name}' has empty paths list"),
                ));
            }
            let reason = d.get("reason").and_then(TomlValue::as_str).unwrap_or("");
            if reason.trim().len() < 10 {
                findings.push(ConformanceFinding::new(
                    "doors",
                    MANIFEST_REL,
                    format!("door '{name}' needs a reason of at least 10 characters"),
                ));
            }
        }
    }
}

fn check_bites(
    root: &Path,
    binding: Option<&str>,
    ratchet_cfg: Option<&RatchetConfig>,
    tracked: &[String],
    findings: &mut Vec<ConformanceFinding>,
) {
    let gate_rows: Vec<BindingGateRow> = binding.map(parse_binding_gate_rows).unwrap_or_default();
    let has_binding_gates = binding.is_some() && !gate_rows.is_empty();
    let bound_gates: Vec<(String, String)> = if has_binding_gates {
        gate_rows
            .iter()
            .filter(|r| r.is_bound() && !r.gate().is_empty())
            .map(|r| (r.question.clone(), r.gate().to_owned()))
            .collect()
    } else if let Some(cfg) = ratchet_cfg {
        cfg.gates
            .iter()
            .filter(|g| !g.name.is_empty())
            .map(|g| (g.question.clone(), g.name.clone()))
            .collect()
    } else {
        Vec::new()
    };

    let loaded = load_parsed_bites(root);
    if !loaded.present {
        if !bound_gates.is_empty() {
            findings.push(ConformanceFinding::new(
                "bites",
                BITES_REL,
                "missing; every gate bound to a tool needs a [[bite]]",
            ));
        }
        return;
    }

    for (file, prob) in loaded.problems {
        findings.push(ConformanceFinding::new("bites", file, prob));
    }

    let known_gates: BTreeSet<String> = if has_binding_gates {
        gate_rows.iter().map(|r| r.gate().to_owned()).collect()
    } else {
        bound_gates.iter().map(|(_, g)| g.clone()).collect()
    };
    let tracked_set: BTreeSet<&str> = tracked.iter().map(String::as_str).collect();

    let mut gates_with_bites = BTreeSet::new();
    let mut proofs_by_gate: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    validate_bite_entries(
        root,
        &loaded.entries,
        &known_gates,
        &tracked_set,
        &mut gates_with_bites,
        &mut proofs_by_gate,
        findings,
    );
    check_required_gate_bites(
        &bound_gates,
        binding.is_some_and(has_composition_root_path),
        &gates_with_bites,
        &proofs_by_gate,
        findings,
    );
}

fn validate_bite_entries(
    root: &Path,
    entries: &[BiteEntry],
    known_gates: &BTreeSet<String>,
    tracked_set: &BTreeSet<&str>,
    gates_with_bites: &mut BTreeSet<String>,
    proofs_by_gate: &mut BTreeMap<String, BTreeSet<String>>,
    findings: &mut Vec<ConformanceFinding>,
) {
    let mut seen_pairs = BTreeSet::new();
    for bite in entries {
        gates_with_bites.insert(bite.gate.clone());
        if let Some(proof) = &bite.proof {
            proofs_by_gate
                .entry(bite.gate.clone())
                .or_default()
                .insert(proof.clone());
        }
        if !known_gates.is_empty() && !known_gates.contains(&bite.gate) {
            findings.push(ConformanceFinding::new(
                "bites",
                BITES_REL,
                format!(
                    "bite '{}' names gate '{}', which is no row's entry point",
                    bite.name, bite.gate
                ),
            ));
        }
        if !seen_pairs.insert((bite.gate.clone(), bite.name.clone())) {
            findings.push(ConformanceFinding::new(
                "bites",
                BITES_REL,
                format!("gate '{}' has two bites named '{}'", bite.gate, bite.name),
            ));
        }
        if bite.expect.is_empty() {
            findings.push(ConformanceFinding::new(
                "bites",
                BITES_REL,
                format!(
                    "bite '{}' of gate '{}' has no 'expect' diagnostic pattern",
                    bite.name, bite.gate
                ),
            ));
        }
        if let Some(patch) = &bite.patch_path
            && !root.join(patch).is_file()
        {
            findings.push(ConformanceFinding::new(
                "bites",
                BITES_REL,
                format!("bite '{}' applies {patch}, which is missing", bite.name),
            ));
        }
        for (target_rel, old_text) in &bite.replaces {
            let identity = format!(
                "bite '{}' of gate '{}' cannot be planted",
                bite.name, bite.gate
            );
            if !tracked_set.is_empty()
                && !tracked_set.contains(target_rel.as_str())
                && !root.join(target_rel).is_file()
            {
                findings.push(
                    ConformanceFinding::new(
                        "bites",
                        BITES_REL,
                        format!("{identity}: {target_rel} is not a file git sees"),
                    )
                    .with_identity(identity),
                );
            } else if let Ok(content) = fs::read_to_string(root.join(target_rel))
                && !content.contains(old_text.as_str())
            {
                findings.push(
                    ConformanceFinding::new(
                        "bites",
                        BITES_REL,
                        format!(
                            "{identity}: {target_rel} no longer holds the text the fault replaces"
                        ),
                    )
                    .with_identity(identity),
                );
            }
        }
    }
}

fn check_required_gate_bites(
    bound_gates: &[(String, String)],
    has_comp_root: bool,
    gates_with_bites: &BTreeSet<String>,
    proofs_by_gate: &BTreeMap<String, BTreeSet<String>>,
    findings: &mut Vec<ConformanceFinding>,
) {
    for (question, gate) in bound_gates {
        if !gates_with_bites.contains(gate) {
            findings.push(ConformanceFinding::new(
                "bites",
                BITES_REL,
                format!("gate '{gate}' ({question}) has no [[bite]]"),
            ));
        }
        if let Some(&(_, required_proofs)) = REQUIRED_PROOFS
            .iter()
            .find(|&&(q, _)| q == question.as_str())
        {
            let gate_proofs = proofs_by_gate.get(gate);
            for &proof in required_proofs {
                if proof == "adapter-wired-outside-root" && !has_comp_root {
                    continue;
                }
                let present = gate_proofs.is_some_and(|set| set.contains(proof));
                if !present {
                    let rule = if matches!(proof, "type-escape" | "silent-catch") {
                        "floor_proofs"
                    } else {
                        "bites"
                    };
                    findings.push(ConformanceFinding::new(
                        rule,
                        BITES_REL,
                        format!("gate '{gate}' ({question}) lacks required proof `{proof}`"),
                    ));
                }
            }
        }
    }
}

fn has_composition_root_path(binding: &str) -> bool {
    let Some(section) = extract_markdown_section(binding, "## Architecture") else {
        return false;
    };
    let bullets = parse_bullets(&section);
    let Some(val) = bullets.get("Composition root") else {
        return false;
    };
    let trimmed = val.trim();
    !trimmed.is_empty()
        && !trimmed.starts_with('<')
        && !trimmed.starts_with("none:")
        && !extract_ticked(trimmed).is_empty()
}

fn check_thresholds_and_register(
    root: &Path,
    is_full_binding: bool,
    findings: &mut Vec<ConformanceFinding>,
) {
    let thresh_path = root.join(THRESHOLDS_REL);
    if let Ok(text) = fs::read_to_string(&thresh_path) {
        match parse_toml(&text) {
            Err(err) => findings.push(ConformanceFinding::new(
                "quality",
                THRESHOLDS_REL,
                format!("does not parse: {err}"),
            )),
            Ok(table) => {
                validate_thresholds_table(&table, is_full_binding, findings);
            }
        }
    } else if is_full_binding {
        findings.push(ConformanceFinding::new(
            "quality",
            THRESHOLDS_REL,
            "missing",
        ));
    }

    let reg_path = root.join(MUTATION_REGISTER_REL);
    if let Ok(text) = fs::read_to_string(&reg_path) {
        let normalized = normalize_toml_dates(&text);
        match parse_toml(&normalized) {
            Err(err) => findings.push(ConformanceFinding::new(
                "quality",
                MUTATION_REGISTER_REL,
                format!("does not parse: {err}"),
            )),
            Ok(table) => {
                if let Some(survivors) = table.get("survivor").and_then(TomlValue::as_array) {
                    for (idx, s) in survivors
                        .iter()
                        .enumerate()
                        .filter_map(|(i, item)| item.as_table().map(|t| (i, t)))
                    {
                        for key in ["tool", "identity", "reason", "date"] {
                            if !s.contains_key(key) {
                                findings.push(ConformanceFinding::new(
                                    "quality",
                                    MUTATION_REGISTER_REL,
                                    format!("survivor {} lacks '{key}'", idx + 1),
                                ));
                            }
                        }
                        let reason = s.get("reason").and_then(TomlValue::as_str).unwrap_or("");
                        if reason.trim().len() < 20 {
                            findings.push(ConformanceFinding::new(
                                "quality",
                                MUTATION_REGISTER_REL,
                                format!(
                                    "survivor {} needs a reason of at least 20 characters",
                                    idx + 1
                                ),
                            ));
                        }
                    }
                }
            }
        }
    } else if is_full_binding {
        findings.push(ConformanceFinding::new(
            "quality",
            MUTATION_REGISTER_REL,
            "missing",
        ));
    }
    if is_full_binding && !root.join("quality/snapshots").is_dir() {
        findings.push(ConformanceFinding::new(
            "quality",
            "quality/snapshots",
            "missing",
        ));
    }
}

fn normalize_toml_dates(text: &str) -> String {
    let mut lines = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some((lhs, rhs)) = trimmed.split_once('=') {
            let val = rhs.trim();
            if val.len() == 10
                && val.as_bytes()[4] == b'-'
                && val.as_bytes()[7] == b'-'
                && val
                    .bytes()
                    .enumerate()
                    .all(|(i, b)| i == 4 || i == 7 || b.is_ascii_digit())
            {
                lines.push(format!("{} = \"{val}\"", lhs.trim()));
                continue;
            }
        }
        lines.push(line.to_owned());
    }
    lines.join("\n")
}

fn validate_thresholds_table(
    table: &BTreeMap<String, TomlValue>,
    is_full_binding: bool,
    findings: &mut Vec<ConformanceFinding>,
) {
    let ceilings = table.get("ceilings").and_then(TomlValue::as_table);
    let change_tbl = ceilings
        .and_then(|c| c.get("change"))
        .and_then(TomlValue::as_table);
    if is_full_binding && change_tbl.is_none() {
        findings.push(ConformanceFinding::new(
            "quality",
            THRESHOLDS_REL,
            "missing `[ceilings.change]` section",
        ));
    }
    if let Some(ct) = change_tbl {
        let legacy_raw_keys: Vec<&str> = [
            "files",
            "lines",
            "product_files",
            "product_files_hard",
            "product_lines",
            "product_lines_hard",
            "test_lines",
        ]
        .into_iter()
        .filter(|k| ct.contains_key(*k))
        .collect();
        if !legacy_raw_keys.is_empty() {
            findings.push(ConformanceFinding::new(
                "quality",
                THRESHOLDS_REL,
                format!(
                    "`[ceilings.change]` holds raw line/file ceiling key(s) ({}); migrate `[ceilings.change]` to `decision_points` and `architecture_parts` (and optional `cognitive_delta` / `halstead_bugs_delta`)",
                    legacy_raw_keys.join(", ")
                ),
            ));
        }
    }
    if let Some(secs) = ceilings
        .and_then(|c| c.get("seconds"))
        .and_then(TomlValue::as_table)
        && !secs.contains_key("bite-all")
    {
        findings.push(ConformanceFinding::new(
            "bite_all_ceiling",
            THRESHOLDS_REL,
            "`[ceilings.seconds]` has no `bite-all` ceiling",
        ));
    }
    for (lang, val) in table {
        if lang == "ceilings" {
            continue;
        }
        let Some(cov) = val
            .as_table()
            .and_then(|t| t.get("coverage"))
            .and_then(TomlValue::as_table)
        else {
            continue;
        };
        for (group_name, group_val) in cov {
            let Some(g) = group_val.as_table() else {
                continue;
            };
            let paths = g
                .get("paths")
                .and_then(TomlValue::as_string_list)
                .unwrap_or_default();
            if paths.is_empty() {
                findings.push(ConformanceFinding::new(
                    "quality",
                    THRESHOLDS_REL,
                    format!("coverage group `{lang}.coverage.{group_name}` has empty `paths`"),
                ));
            }
            for metric in ["line", "branch"] {
                if let Some(v) = g.get(metric).and_then(TomlValue::as_f64)
                    && !(0.0..=100.0).contains(&v)
                {
                    findings.push(ConformanceFinding::new(
                        "quality",
                        THRESHOLDS_REL,
                        format!(
                            "coverage group `{lang}.coverage.{group_name}` has `{metric}` = {v} outside 0..=100"
                        ),
                    ));
                }
            }
        }
    }
}

fn compute_waiting(binding: Option<&str>) -> Vec<String> {
    let Some(text) = binding else {
        return Vec::new();
    };
    let (kinds, _) = parse_triggers_table(text);
    let kind_names: BTreeSet<String> = kinds.into_iter().map(|k| k.name).collect();
    if kind_names.is_empty() {
        return Vec::new();
    }
    let mut stuck = Vec::new();
    for row in parse_binding_gate_rows(text) {
        if let Some(trigger) = row.later_trigger()
            && let Ok(expr) = parse_trigger_expr(trigger)
        {
            let missing = crate::triggers::trigger_code_kinds(&expr)
                .into_iter()
                .any(|k| !kind_names.contains(&k));
            if missing && !stuck.contains(&row.question) {
                stuck.push(row.question);
            }
        }
    }
    stuck
}

fn measure_drift_summary(root: &Path) -> Option<DriftSummary> {
    if !root.join(".git").exists() {
        return None;
    }
    let output = Command::new("git")
        .args([
            "-C",
            &root.to_string_lossy(),
            "log",
            "--first-parent",
            "-n30",
            "--format=format:RATCHET_DRIFT_COMMIT",
            "--name-only",
        ])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    Some(analyze_drift_log(&text))
}

#[must_use]
pub fn analyze_drift_log(log_text: &str) -> DriftSummary {
    let mut commits: Vec<Vec<String>> = Vec::new();
    let mut current: Option<Vec<String>> = None;
    for raw in log_text.lines() {
        let line = raw.trim();
        if line == "RATCHET_DRIFT_COMMIT" {
            if let Some(files) = current.take() {
                commits.push(files);
            }
            current = Some(Vec::new());
        } else if !line.is_empty()
            && let Some(cur) = current.as_mut()
            && !Path::new(line).extension().is_some_and(|ext| {
                ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("lock")
            })
        {
            cur.push(line.to_owned());
        }
    }
    if let Some(files) = current {
        commits.push(files);
    }
    let mut scoped: Vec<Vec<String>> = Vec::new();
    for files in commits {
        let uniq: Vec<String> = files
            .into_iter()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if !uniq.is_empty() && uniq.len() <= 30 {
            scoped.push(uniq);
            if scoped.len() >= 15 {
                break;
            }
        }
    }
    let total = scoped.len();
    if total < 5 {
        return DriftSummary {
            commits: total,
            hotspots: Vec::new(),
            cochanges: Vec::new(),
        };
    }
    let mut churn: BTreeMap<String, usize> = BTreeMap::new();
    let mut pairs: BTreeMap<(String, String), usize> = BTreeMap::new();
    for files in &scoped {
        for f in files {
            *churn.entry(f.clone()).or_insert(0) += 1;
        }
        for i in 0..files.len() {
            for j in (i + 1)..files.len() {
                *pairs
                    .entry((files[i].clone(), files[j].clone()))
                    .or_insert(0) += 1;
            }
        }
    }
    let mut hotspots: Vec<(String, usize)> = churn
        .into_iter()
        .filter(|&(_, c)| c >= 5 && c * 100 >= total * 35)
        .collect();
    hotspots.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let mut cochanges: Vec<(String, String, usize)> = pairs
        .into_iter()
        .filter(|&(_, c)| c >= 4 && c * 100 >= total * 40)
        .map(|((a, b), c)| (a, b, c))
        .collect();
    cochanges.sort_by(|a, b| {
        b.2.cmp(&a.2)
            .then_with(|| a.0.cmp(&b.0))
            .then_with(|| a.1.cmp(&b.1))
    });
    DriftSummary {
        commits: total,
        hotspots,
        cochanges,
    }
}

fn parse_bullets(section: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for line in section.lines() {
        if let Some(rest) = line.strip_prefix("- ")
            && let Some((k, v)) = rest.split_once(':')
        {
            map.insert(k.trim().to_owned(), v.trim().to_owned());
        }
    }
    map
}

fn extract_ticked(text: &str) -> Vec<String> {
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

fn parse_application_types(binding: &str) -> Option<Vec<String>> {
    for line in binding.lines() {
        if let Some(rest) = line.strip_prefix("- Application types:") {
            let items: Vec<String> = rest
                .split(',')
                .map(|s| s.trim().trim_matches('`').trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect();
            return Some(items);
        }
    }
    None
}

fn numbered_adr_ids(root: &Path) -> BTreeSet<u32> {
    let mut ids = BTreeSet::new();
    let Ok(entries) = fs::read_dir(root.join("docs/adr")) else {
        return ids;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let s = name.to_string_lossy();
        if s.len() >= 5
            && s.ends_with(".md")
            && s.as_bytes()[4] == b'-'
            && let Ok(num) = s[..4].parse::<u32>()
        {
            ids.insert(num);
        }
    }
    ids
}

fn extract_adr_numbers(text: &str) -> Vec<u32> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i + 7 <= bytes.len() {
        if &bytes[i..i + 3] == b"ADR" && (bytes[i + 3] == b' ' || bytes[i + 3] == b'-') {
            let digits = &text[i + 4..];
            if digits.len() >= 4
                && digits.as_bytes()[..4].iter().all(u8::is_ascii_digit)
                && let Ok(num) = digits[..4].parse::<u32>()
            {
                out.push(num);
                i += 8;
                continue;
            }
        }
        i += 1;
    }
    out
}

fn read_justfile_with_imports(root: &Path) -> Option<String> {
    let first = root.join("justfile");
    if !first.is_file() {
        return None;
    }
    let mut combined = String::new();
    let mut visited = BTreeSet::new();
    let mut queue = vec![first];
    while let Some(path) = queue.pop() {
        let Ok(key) = fs::canonicalize(&path) else {
            continue;
        };
        if !visited.insert(key) {
            continue;
        }
        let text = fs::read_to_string(&path).unwrap_or_default();
        for line in text.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("import")
                && let Some(start) = rest.find('\'').or_else(|| rest.find('"'))
            {
                let quote = rest.as_bytes()[start] as char;
                if let Some(end) = rest[start + 1..].find(quote) {
                    let rel = &rest[start + 1..start + 1 + end];
                    queue.push(path.parent().unwrap_or(root).join(rel));
                }
            }
        }
        combined.push_str(&text);
        combined.push('\n');
    }
    Some(combined)
}

fn parse_justfile_recipes(justfile: &str) -> BTreeSet<String> {
    let mut recipes = BTreeSet::new();
    for line in justfile.lines() {
        if line.is_empty()
            || line.starts_with([' ', '\t', '#', '['])
            || line.starts_with("set ")
            || line.starts_with("export ")
            || line.starts_with("import")
            || line.starts_with("alias ")
        {
            continue;
        }
        let cleaned = line.strip_prefix('@').unwrap_or(line);
        let Some((head, tail)) = cleaned.split_once(':') else {
            continue;
        };
        if tail.starts_with('=') {
            continue;
        }
        let name = head.split_whitespace().next().unwrap_or("");
        if !name.is_empty()
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            recipes.insert(name.to_owned());
        }
    }
    recipes
}

fn split_just_concat(expr: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut quote: Option<char> = None;
    let mut start = 0;
    for (idx, ch) in expr.char_indices() {
        match quote {
            Some(q) if ch == q => quote = None,
            None if ch == '"' || ch == '\'' => quote = Some(ch),
            None if ch == '+' => {
                parts.push(&expr[start..idx]);
                start = idx + 1;
            }
            Some(_) | None => {}
        }
    }
    parts.push(&expr[start..]);
    parts
}

fn eval_just_expr(expr: &str, raw: &BTreeMap<String, String>, depth: usize) -> String {
    let mut out = String::new();
    for piece in split_just_concat(expr) {
        let tok = piece.trim();
        let is_quoted = tok.len() >= 2
            && ((tok.starts_with('"') && tok.ends_with('"'))
                || (tok.starts_with('\'') && tok.ends_with('\'')));
        if is_quoted {
            out.push_str(&tok[1..tok.len() - 1]);
        } else if depth < 8
            && let Some(val) = raw.get(tok)
        {
            out.push_str(&eval_just_expr(val, raw, depth + 1));
        } else {
            out.push_str(tok.trim_matches('"').trim_matches('\''));
        }
    }
    out
}

fn parse_justfile_vars(justfile: &str) -> BTreeMap<String, String> {
    let mut raw = BTreeMap::new();
    for line in justfile.lines() {
        if line.starts_with([' ', '\t', '#']) {
            continue;
        }
        let cleaned = line.strip_prefix("export ").unwrap_or(line);
        if let Some((name, rhs)) = cleaned.split_once(":=") {
            let key = name.trim();
            if !key.is_empty() {
                raw.insert(key.to_owned(), rhs.trim().to_owned());
            }
        }
    }
    raw.iter()
        .map(|(k, v)| (k.clone(), eval_just_expr(v, &raw, 0)))
        .collect()
}

fn extract_justfile_recipe_body(justfile: &str, recipe: &str) -> String {
    let mut body = Vec::new();
    let mut in_recipe = false;
    for line in justfile.lines() {
        if !in_recipe {
            let cleaned = line.strip_prefix('@').unwrap_or(line);
            if let Some((head, tail)) = cleaned.split_once(':')
                && !tail.starts_with('=')
                && head.split_whitespace().next() == Some(recipe)
            {
                in_recipe = true;
            }
            continue;
        }
        if line.starts_with(' ') || line.starts_with('\t') || line.trim().is_empty() {
            body.push(line);
        } else {
            break;
        }
    }
    body.join("\n")
}

fn extract_just_recipe(cmd: &str) -> Option<String> {
    let mut parts = cmd.split_whitespace();
    if parts.next() != Some("just") {
        return None;
    }
    let next = parts.next()?.trim_start_matches('@');
    (!next.is_empty()).then(|| next.to_owned())
}

fn workflow_invokes_recipe(wf_text: &str, recipe: &str) -> bool {
    for line in wf_text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') {
            continue;
        }
        let tokens: Vec<&str> = trimmed.split_whitespace().collect();
        for win in tokens.windows(2) {
            if win[0] == "just" && win[1].trim_matches(['"', '\'']) == recipe {
                return true;
            }
        }
        for win in tokens.windows(3) {
            if win[0] == "just" && win[1] == "ci-job" && win[2].trim_matches(['"', '\'']) == recipe
            {
                return true;
            }
        }
    }
    false
}

fn find_unsafe_timeouts(justfile: &str) -> Vec<(String, String)> {
    let mut found = Vec::new();
    let mut current_recipe = String::new();
    for line in justfile.lines() {
        if !line.starts_with([' ', '\t']) {
            let cleaned = line.strip_prefix('@').unwrap_or(line);
            if let Some((head, tail)) = cleaned.split_once(':')
                && !tail.starts_with('=')
            {
                head.split_whitespace()
                    .next()
                    .unwrap_or("")
                    .clone_into(&mut current_recipe);
            }
            continue;
        }
        let trimmed = line.trim();
        if trimmed.starts_with('#')
            || trimmed.contains("timed.py")
            || trimmed.contains("ratchet timed")
            || trimmed.contains(" timed ")
        {
            continue;
        }
        let has_timeout_cmd = trimmed.split_whitespace().any(|w| w == "timeout");
        if has_timeout_cmd
            && (!trimmed.contains("--foreground") || !trimmed.contains("--kill-after"))
        {
            found.push((current_recipe.clone(), trimmed.to_owned()));
        }
    }
    found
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
}
