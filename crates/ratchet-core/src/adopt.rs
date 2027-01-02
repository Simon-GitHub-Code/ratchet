use std::collections::BTreeSet;
use std::fmt::{self, Write as _};
use std::fs;
use std::path::{Path, PathBuf};

use crate::config::{
    CONFIG_FILENAME, CURRENT_SCHEMA_VERSION, CeilingsConfig, ConfigError, GateConfig, GuardConfig,
    ProjectConfig, RatchetConfig, glob_matches,
};
use crate::json::JsonValue;
use crate::packs::{
    PackError, PackGate, PackTrigger, REGISTRY_FILENAME, VerifiedPack, detect_packs,
    load_verified_registry,
};
use crate::toml::{TomlValue, escape_toml_string, parse_toml};

pub const GUARDS_MANIFEST_REL: &str = "guards/manifest.toml";
pub const BITES_REGISTRY_REL: &str = "quality/bites.toml";
pub const DEFAULT_TIER0_SECONDS: f64 = 60.0;
pub const DEFAULT_TIER1_SECONDS: f64 = 300.0;
pub const DEFAULT_TIER2_SECONDS: f64 = 900.0;
pub const DEFAULT_DECISION_POINTS: u64 = 100;
pub const DEFAULT_ARCHITECTURE_PARTS: u64 = 4;

const FLOOR_TIER0_GATES: [&str; 4] = ["format", "lint", "types", "secrets"];
const COARSE_PACK_TRIGGERS: [&str; 4] = ["service", "cli", "library", "web-ui"];
const IGNORED_SCAN_DIRS: [&str; 8] = [
    ".git",
    "target",
    ".venv",
    "node_modules",
    "__pycache__",
    ".ratchet",
    "guards",
    "quality",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdoptError {
    Io(String),
    Config(ConfigError),
    Pack(PackError),
    AlreadyExists(PathBuf),
    Validation(String),
}

impl fmt::Display for AdoptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(msg) => write!(f, "adopt I/O error: {msg}"),
            Self::Config(err) => write!(f, "{err}"),
            Self::Pack(err) => write!(f, "{err}"),
            Self::AlreadyExists(path) => write!(
                f,
                "{} already exists (pass --force to overwrite)",
                path.display()
            ),
            Self::Validation(msg) => write!(f, "adopt validation error: {msg}"),
        }
    }
}

impl std::error::Error for AdoptError {}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AdoptOptions {
    pub pack_id: Option<String>,
    pub apply: bool,
    pub force: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AdoptReport {
    pub detected_packs: Vec<String>,
    pub selected_pack: Option<String>,
    pub fallback: Option<String>,
    pub config: RatchetConfig,
    pub toml: String,
    pub guards_manifest_toml: String,
    pub bites_toml: String,
    pub applied: bool,
    pub written_paths: Vec<PathBuf>,
}

impl AdoptReport {
    #[must_use]
    pub fn to_json(&self) -> String {
        let detected = self
            .detected_packs
            .iter()
            .cloned()
            .map(JsonValue::Str)
            .collect();
        let gates = self
            .config
            .gates
            .iter()
            .map(|g| JsonValue::Str(g.name.clone()))
            .collect();
        let app_types = self
            .config
            .project
            .application_types
            .iter()
            .cloned()
            .map(JsonValue::Str)
            .collect();
        let written = self
            .written_paths
            .iter()
            .map(|p| JsonValue::Str(p.display().to_string()))
            .collect();
        let selected = self
            .selected_pack
            .as_ref()
            .map_or(JsonValue::Null, |id| JsonValue::Str(id.clone()));
        let fallback = self
            .fallback
            .as_ref()
            .map_or(JsonValue::Null, |fb| JsonValue::Str(fb.clone()));
        JsonValue::Object(vec![
            (String::from("detected_packs"), JsonValue::Array(detected)),
            (String::from("selected_pack"), selected),
            (String::from("fallback"), fallback),
            (String::from("applied"), JsonValue::Bool(self.applied)),
            (
                String::from("line_count"),
                JsonValue::U64(self.toml.lines().count() as u64),
            ),
            (
                String::from("application_types"),
                JsonValue::Array(app_types),
            ),
            (String::from("gates"), JsonValue::Array(gates)),
            (String::from("written_paths"), JsonValue::Array(written)),
            (String::from("toml"), JsonValue::Str(self.toml.clone())),
        ])
        .to_json()
    }

    #[must_use]
    pub fn format_text(&self) -> String {
        if !self.applied {
            return self.toml.clone();
        }
        let source = self
            .selected_pack
            .as_deref()
            .or(self.fallback.as_deref())
            .unwrap_or("stack-neutral");
        let mut out = String::new();
        let _ = writeln!(
            out,
            "adopted instant floor (pack={source}, gates={}, lines={})",
            self.config.gates.len(),
            self.toml.lines().count()
        );
        for path in &self.written_paths {
            let _ = writeln!(out, "wrote {}", path.display());
        }
        out
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SafeguardOptions {
    pub pack_id: Option<String>,
    pub triggers: Vec<String>,
    pub apply: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriggerMatch {
    pub application_type: String,
    pub matched_files: Vec<String>,
    pub added_gates: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SafeguardReport {
    pub selected_pack: Option<String>,
    pub matched_triggers: Vec<TriggerMatch>,
    pub added_application_types: Vec<String>,
    pub added_gates: Vec<String>,
    pub added_bites: Vec<String>,
    pub applied: bool,
    pub written_paths: Vec<PathBuf>,
    pub toml: String,
    pub bites_toml_delta: String,
}

impl SafeguardReport {
    #[must_use]
    pub fn is_empty_delta(&self) -> bool {
        self.added_application_types.is_empty()
            && self.added_gates.is_empty()
            && self.added_bites.is_empty()
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        let selected = self
            .selected_pack
            .as_ref()
            .map_or(JsonValue::Null, |id| JsonValue::Str(id.clone()));
        let triggers = self
            .matched_triggers
            .iter()
            .map(|m| {
                JsonValue::Object(vec![
                    (
                        String::from("application_type"),
                        JsonValue::Str(m.application_type.clone()),
                    ),
                    (
                        String::from("matched_files"),
                        JsonValue::Array(
                            m.matched_files
                                .iter()
                                .cloned()
                                .map(JsonValue::Str)
                                .collect(),
                        ),
                    ),
                    (
                        String::from("added_gates"),
                        JsonValue::Array(
                            m.added_gates.iter().cloned().map(JsonValue::Str).collect(),
                        ),
                    ),
                ])
            })
            .collect();
        let written = self
            .written_paths
            .iter()
            .map(|p| JsonValue::Str(p.display().to_string()))
            .collect();
        JsonValue::Object(vec![
            (String::from("selected_pack"), selected),
            (String::from("applied"), JsonValue::Bool(self.applied)),
            (
                String::from("added_application_types"),
                JsonValue::Array(
                    self.added_application_types
                        .iter()
                        .cloned()
                        .map(JsonValue::Str)
                        .collect(),
                ),
            ),
            (
                String::from("added_gates"),
                JsonValue::Array(
                    self.added_gates
                        .iter()
                        .cloned()
                        .map(JsonValue::Str)
                        .collect(),
                ),
            ),
            (
                String::from("added_bites"),
                JsonValue::Array(
                    self.added_bites
                        .iter()
                        .cloned()
                        .map(JsonValue::Str)
                        .collect(),
                ),
            ),
            (String::from("matched_triggers"), JsonValue::Array(triggers)),
            (String::from("written_paths"), JsonValue::Array(written)),
        ])
        .to_json()
    }

    #[must_use]
    pub fn format_text(&self) -> String {
        if self.is_empty_delta() {
            return String::from("ratchet safeguard: up to date (0 new safeguards)\n");
        }
        let mut out = String::new();
        for item in &self.matched_triggers {
            let reason = if item.matched_files.is_empty() {
                String::from("explicit")
            } else {
                item.matched_files.join(", ")
            };
            let _ = writeln!(
                out,
                "trigger {} ({reason}) -> gates: [{}]",
                item.application_type,
                item.added_gates.join(", ")
            );
        }
        if self.applied {
            for path in &self.written_paths {
                let _ = writeln!(out, "wrote {}", path.display());
            }
        } else {
            let _ = writeln!(
                out,
                "dry-run: {} new type(s), {} new gate(s), {} new bite(s) (pass --apply to materialize)",
                self.added_application_types.len(),
                self.added_gates.len(),
                self.added_bites.len()
            );
        }
        out
    }
}

struct BuiltinTrigger {
    application_type: &'static str,
    globs: &'static [&'static str],
    gates: &'static [&'static str],
}

const BUILTIN_PROGRESSIVE_TRIGGERS: [BuiltinTrigger; 4] = [
    BuiltinTrigger {
        application_type: "code:entry-point",
        globs: &[
            "routes/**",
            "**/routes/**",
            "api/**",
            "**/api/**",
            "handlers/**",
            "**/handlers/**",
            "endpoints/**",
            "**/endpoints/**",
            "schemas/**",
            "**/schemas/**",
            "cmd/**",
        ],
        gates: &["wire-compat"],
    },
    BuiltinTrigger {
        application_type: "code:stored-format",
        globs: &[
            "migrations/**",
            "**/migrations/**",
            "db/**",
            "**/persistence/**",
        ],
        gates: &["persistence"],
    },
    BuiltinTrigger {
        application_type: "code:outbound-call",
        globs: &[
            "clients/**",
            "**/clients/**",
            "http/**",
            "**/http/**",
            "tests/security/**",
        ],
        gates: &["ssrf-envelope"],
    },
    BuiltinTrigger {
        application_type: "code:user-interface",
        globs: &["**/*.tsx", "**/*.jsx", "e2e/**", "ui/**"],
        gates: &["ui-e2e", "bundle-budget"],
    },
];

#[derive(Debug, Clone, PartialEq, Eq)]
struct MaterializedBite {
    gate: String,
    name: String,
    proof: String,
    expect: String,
}

#[derive(Debug, Clone)]
struct CandidateTrigger {
    application_type: String,
    globs: Vec<String>,
    gates: Vec<String>,
}

fn infer_project_name(repo_dir: &Path) -> String {
    let direct = repo_dir
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty());
    if let Some(name) = direct {
        return name.to_owned();
    }
    repo_dir
        .canonicalize()
        .ok()
        .and_then(|p| p.file_name().and_then(|n| n.to_str()).map(str::to_owned))
        .unwrap_or_else(|| String::from("project"))
}

fn gate_from_pack(pg: &PackGate, name_override: Option<&str>) -> GateConfig {
    GateConfig {
        name: name_override.unwrap_or(&pg.name).to_owned(),
        question: pg.question.clone(),
        tier: pg.tier.clone(),
        command: pg.command.clone(),
        timeout_seconds: pg.timeout_seconds,
        shards: pg.shards,
        paths: pg.paths.clone(),
        tool: pg.tool.clone(),
        resource_lock: None,
        depends_on: Vec::new(),
    }
}

fn fallback_gate(name: &str) -> GateConfig {
    let (question, tier, timeout_seconds) = match name {
        "format" => ("Is every file in one canonical form?", "0", 30),
        "lint" => ("Does the code break any rule a linter can state?", "0", 30),
        "types" => ("Is every type as strict as the language allows?", "0", 60),
        "secrets" => (
            "Is anything secret in the commit, tree, or history?",
            "0",
            30,
        ),
        "unit" => ("Does the code do what its tests claim?", "1", 300),
        "wire-compat" => (
            "Do the published interfaces and wire schemas match the code?",
            "1",
            180,
        ),
        "persistence" => (
            "Does old persisted data still load and enforce schema integrity?",
            "1",
            180,
        ),
        "ssrf-envelope" => (
            "Do HTTP boundaries reject SSRF targets and enforce typed error envelopes?",
            "1",
            180,
        ),
        "ui-e2e" => (
            "Do real browser journeys render, respond, and stay accessible?",
            "1",
            300,
        ),
        _ => ("Does the safeguard gate pass?", "1", 180),
    };
    GateConfig {
        name: name.to_owned(),
        question: question.to_owned(),
        tier: tier.to_owned(),
        command: format!("echo 'bind: {name}'"),
        timeout_seconds: Some(timeout_seconds),
        shards: None,
        paths: Vec::new(),
        tool: String::from("unassigned"),
        resource_lock: None,
        depends_on: Vec::new(),
    }
}

fn instant_floor_gates(pack: Option<&VerifiedPack>) -> Vec<GateConfig> {
    let Some(vp) = pack else {
        return ["format", "lint", "types", "secrets", "unit"]
            .into_iter()
            .map(fallback_gate)
            .collect();
    };
    let mut gates = Vec::new();
    for wanted in FLOOR_TIER0_GATES {
        if let Some(pg) = vp
            .manifest
            .gates
            .iter()
            .find(|g| g.name == wanted && g.tier == "0")
        {
            gates.push(gate_from_pack(pg, None));
        }
    }
    if let Some(unit_gate) = vp
        .manifest
        .gates
        .iter()
        .find(|g| g.name == "unit" || g.name == "test")
    {
        gates.push(gate_from_pack(unit_gate, Some("unit")));
    }
    gates
}

fn core_guards() -> Vec<GuardConfig> {
    vec![
        GuardConfig {
            name: String::from("ratchet-core"),
            reason: String::from(
                "Guard manifest and declarative ratchet configuration belong to the owner.",
            ),
            paths: vec![
                String::from(GUARDS_MANIFEST_REL),
                String::from(CONFIG_FILENAME),
            ],
            mode: String::from("immutable"),
        },
        GuardConfig {
            name: String::from("test-contracts"),
            reason: String::from(
                "Contract and ground-truth tests lock promised behavior (additive only).",
            ),
            paths: vec![
                String::from("tests/contracts/**"),
                String::from("tests/ground-truth/**"),
            ],
            mode: String::from("additive"),
        },
        GuardConfig {
            name: String::from("allowlists-and-oracles"),
            reason: String::from(
                "Allowlists, exemptions, waivers, and clean-room reference oracles belong to the owner.",
            ),
            paths: vec![
                String::from("quality/**"),
                String::from("deny.toml"),
                String::from("**/*allowlist*"),
                String::from("**/*exempt*"),
                String::from("**/*waiver*"),
                String::from("specs/**oracle*/**"),
            ],
            mode: String::from("immutable"),
        },
    ]
}

#[must_use]
pub fn render_guards_manifest_toml() -> String {
    String::from(
        r#"[[group]]
name = "ratchet-core"
reason = "Guard manifest and declarative ratchet configuration belong to the owner."
paths = [
    "guards/manifest.toml",
    "ratchet.toml",
]

[[group]]
name = "test-contracts"
reason = "Contract and ground-truth tests lock promised behavior (additive only)."
edit = "append"
paths = [
    "tests/contracts/**",
    "tests/ground-truth/**",
]

[[group]]
name = "allowlists-and-oracles"
reason = "Allowlists, exemptions, waivers, and clean-room reference oracles belong to the owner."
paths = [
    "quality/**",
    "deny.toml",
    "**/*allowlist*",
    "**/*exempt*",
    "**/*waiver*",
    "specs/**oracle*/**",
]
"#,
    )
}

fn materialize_bites(
    gates: &[GateConfig],
    pack: Option<&VerifiedPack>,
    existing: &BTreeSet<(String, String)>,
) -> Vec<MaterializedBite> {
    let mut out = Vec::new();
    let mut seen = existing.clone();
    for gate in gates {
        let mut matched_any = false;
        if let Some(vp) = pack {
            for bite in &vp.manifest.bites {
                let applies =
                    bite.gate == gate.name || (gate.name == "unit" && bite.gate == "test");
                if applies {
                    matched_any = true;
                    let key = (gate.name.clone(), bite.name.clone());
                    if seen.insert(key) {
                        out.push(MaterializedBite {
                            gate: gate.name.clone(),
                            name: bite.name.clone(),
                            proof: bite.proof.clone(),
                            expect: bite.expect.clone(),
                        });
                    }
                }
            }
        }
        if !matched_any {
            let synth_name = format!("{}-bite", gate.name);
            let key = (gate.name.clone(), synth_name.clone());
            if seen.insert(key) {
                out.push(MaterializedBite {
                    gate: gate.name.clone(),
                    name: synth_name,
                    proof: format!("{}-fault", gate.name),
                    expect: gate.name.clone(),
                });
            }
        }
    }
    out
}

fn render_bites_toml(bites: &[MaterializedBite]) -> String {
    let mut out = String::new();
    for (idx, bite) in bites.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        let fault_path = format!("quality/bites/_ratchet_bite_{}.txt", bite.name);
        let fault_content = format!("ratchet-planted-fault: {}\n", bite.name);
        let _ = writeln!(out, "[[bite]]");
        let _ = writeln!(out, "gate = {}", escape_toml_string(&bite.gate));
        let _ = writeln!(out, "name = {}", escape_toml_string(&bite.name));
        let _ = writeln!(out, "proof = {}", escape_toml_string(&bite.proof));
        let _ = writeln!(out, "expect = {}", escape_toml_string(&bite.expect));
        let _ = writeln!(
            out,
            "write = {{ path = {}, content = {} }}",
            escape_toml_string(&fault_path),
            escape_toml_string(&fault_content)
        );
    }
    out
}

fn select_pack(
    repo_dir: &Path,
    registry_dir: &Path,
    explicit_pack_id: Option<&str>,
) -> Result<(Vec<String>, Option<VerifiedPack>), AdoptError> {
    if let Some(wanted) = explicit_pack_id {
        let (_, packs) = load_verified_registry(registry_dir, None).map_err(AdoptError::Pack)?;
        let found = packs
            .into_iter()
            .find(|vp| vp.manifest.pack.id == wanted)
            .ok_or_else(|| {
                AdoptError::Validation(format!("unknown stack pack '{wanted}' in registry"))
            })?;
        let id = found.manifest.pack.id.clone();
        return Ok((vec![id], Some(found)));
    }
    if !registry_dir.join(REGISTRY_FILENAME).is_file() {
        return Ok((Vec::new(), None));
    }
    let matches = detect_packs(repo_dir, registry_dir, None).map_err(AdoptError::Pack)?;
    let detected: Vec<String> = matches
        .iter()
        .map(|m| m.pack.manifest.pack.id.clone())
        .collect();
    let primary = matches.into_iter().next().map(|m| m.pack);
    Ok((detected, primary))
}

fn write_in_dir(dir: &Path, filename: &str, content: &str) -> Result<PathBuf, AdoptError> {
    fs::create_dir_all(dir)
        .map_err(|e| AdoptError::Io(format!("cannot create {}: {e}", dir.display())))?;
    let path = dir.join(filename);
    fs::write(&path, content)
        .map_err(|e| AdoptError::Io(format!("cannot write {}: {e}", path.display())))?;
    Ok(path)
}

#[allow(clippy::missing_errors_doc)]
pub fn adopt_instant_floor(
    repo_dir: &Path,
    registry_dir: &Path,
    options: &AdoptOptions,
) -> Result<AdoptReport, AdoptError> {
    let config_path = repo_dir.join(CONFIG_FILENAME);
    if options.apply && !options.force && config_path.exists() {
        return Err(AdoptError::AlreadyExists(config_path));
    }

    let (detected_packs, selected) =
        select_pack(repo_dir, registry_dir, options.pack_id.as_deref())?;
    let gates = instant_floor_gates(selected.as_ref());
    let default_suites: Vec<crate::config::SuiteConfig> = gates
        .iter()
        .find(|g| g.name == "unit")
        .map(|g| crate::config::SuiteConfig {
            name: String::from("unit"),
            tier: g.tier.clone(),
            command: g.command.clone(),
            off_ci: false,
            paths: vec![
                String::from("tests/**"),
                String::from("src/**"),
                String::from("crates/**"),
                String::from("**/*_test.*"),
                String::from("**/test_*.*"),
            ],
            gate: Some(String::from("unit")),
            run_files: None,
        })
        .into_iter()
        .collect();
    let config = RatchetConfig {
        project: ProjectConfig {
            name: infer_project_name(repo_dir),
            ratchet_version: String::from(crate::VERSION),
            schema_version: CURRENT_SCHEMA_VERSION,
            application_types: vec![String::from("code:source")],
            lifecycle: String::from("draft"),
            merge: String::from("owner"),
            default_branch: String::from("main"),
        },
        architecture: crate::config::ArchitectureConfig::default(),
        gates,
        ceilings: CeilingsConfig {
            tier0_seconds: Some(DEFAULT_TIER0_SECONDS),
            tier1_seconds: Some(DEFAULT_TIER1_SECONDS),
            tier2_seconds: Some(DEFAULT_TIER2_SECONDS),
            decision_points: Some(DEFAULT_DECISION_POINTS),
            architecture_parts: Some(DEFAULT_ARCHITECTURE_PARTS),
            ..CeilingsConfig::default()
        },
        guards: core_guards(),
        suites: default_suites,
        formal: Vec::new(),
        ci: crate::config::CiConfig::default(),
        opt_ins: std::collections::BTreeMap::new(),
        companions: std::collections::BTreeMap::new(),
        review_attestation: crate::config::ReviewAttestationConfig::default(),
    };

    let toml = config.to_toml();
    let guards_manifest_toml = render_guards_manifest_toml();
    let bites = materialize_bites(&config.gates, selected.as_ref(), &BTreeSet::new());
    let bites_toml = render_bites_toml(&bites);

    let mut written_paths = Vec::new();
    if options.apply {
        written_paths.push(write_in_dir(repo_dir, CONFIG_FILENAME, &toml)?);

        let manifest_path = repo_dir.join(GUARDS_MANIFEST_REL);
        if options.force || !manifest_path.exists() {
            let guards_dir = repo_dir.join("guards");
            let written = write_in_dir(&guards_dir, "manifest.toml", &guards_manifest_toml)?;
            written_paths.push(written);
        }

        let bites_path = repo_dir.join(BITES_REGISTRY_REL);
        if options.force || !bites_path.exists() {
            let quality_dir = repo_dir.join("quality");
            let written = write_in_dir(&quality_dir, "bites.toml", &bites_toml)?;
            written_paths.push(written);
        }
    }

    let selected_pack = selected.as_ref().map(|vp| vp.manifest.pack.id.clone());
    let fallback = if selected_pack.is_none() {
        Some(String::from("stack-neutral"))
    } else {
        None
    };

    Ok(AdoptReport {
        detected_packs,
        selected_pack,
        fallback,
        config,
        toml,
        guards_manifest_toml,
        bites_toml,
        applied: options.apply,
        written_paths,
    })
}

fn collect_repo_files_inner(dir: &Path, prefix: &str, out: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut children: Vec<(String, PathBuf)> = entries
        .flatten()
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
        .collect();
    children.sort_by(|a, b| a.0.cmp(&b.0));
    for (name, path) in children {
        if path.is_dir() {
            if IGNORED_SCAN_DIRS.contains(&name.as_str()) {
                continue;
            }
            let next_prefix = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            collect_repo_files_inner(&path, &next_prefix, out);
        } else {
            let rel = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            if rel != CONFIG_FILENAME {
                out.push(rel);
            }
        }
    }
}

fn collect_repo_files(root: &Path) -> Vec<String> {
    let mut files = Vec::new();
    collect_repo_files_inner(root, "", &mut files);
    files.sort();
    files
}

fn is_auto_scannable_pack_trigger(trigger: &PackTrigger, pack: &VerifiedPack) -> bool {
    if trigger.application_type.starts_with("code:") {
        return true;
    }
    if COARSE_PACK_TRIGGERS.contains(&trigger.application_type.as_str()) {
        return false;
    }
    let detect_targets: Vec<&str> = pack
        .manifest
        .pack
        .detect_files
        .iter()
        .chain(pack.manifest.pack.detect_lockfiles.iter())
        .map(String::as_str)
        .collect();
    !trigger
        .globs
        .iter()
        .any(|g| detect_targets.iter().any(|f| glob_matches(g, f)))
}

fn auto_scan_candidates(pack: Option<&VerifiedPack>) -> Vec<CandidateTrigger> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    if let Some(vp) = pack {
        for trigger in &vp.manifest.triggers {
            if is_auto_scannable_pack_trigger(trigger, vp)
                && seen.insert(trigger.application_type.clone())
            {
                out.push(CandidateTrigger {
                    application_type: trigger.application_type.clone(),
                    globs: trigger.globs.clone(),
                    gates: trigger.gates.clone(),
                });
            }
        }
    }
    for builtin in BUILTIN_PROGRESSIVE_TRIGGERS {
        if seen.insert(builtin.application_type.to_owned()) {
            out.push(CandidateTrigger {
                application_type: builtin.application_type.to_owned(),
                globs: builtin.globs.iter().map(|g| (*g).to_owned()).collect(),
                gates: builtin.gates.iter().map(|g| (*g).to_owned()).collect(),
            });
        }
    }
    out
}

fn resolve_explicit_trigger(
    app_type: &str,
    pack: Option<&VerifiedPack>,
) -> Result<CandidateTrigger, AdoptError> {
    if let Some(vp) = pack
        && let Some(trigger) = vp
            .manifest
            .triggers
            .iter()
            .find(|t| t.application_type == app_type)
    {
        return Ok(CandidateTrigger {
            application_type: trigger.application_type.clone(),
            globs: trigger.globs.clone(),
            gates: trigger.gates.clone(),
        });
    }
    if let Some(builtin) = BUILTIN_PROGRESSIVE_TRIGGERS
        .iter()
        .find(|t| t.application_type == app_type)
    {
        return Ok(CandidateTrigger {
            application_type: builtin.application_type.to_owned(),
            globs: builtin.globs.iter().map(|g| (*g).to_owned()).collect(),
            gates: builtin.gates.iter().map(|g| (*g).to_owned()).collect(),
        });
    }
    Err(AdoptError::Validation(format!(
        "unknown trigger '{app_type}'"
    )))
}

fn resolve_trigger_gates(gate_names: &[String], pack: Option<&VerifiedPack>) -> Vec<GateConfig> {
    let Some(vp) = pack else {
        return gate_names
            .first()
            .map(|first| vec![fallback_gate(first)])
            .unwrap_or_default();
    };
    let mut resolved = Vec::new();
    for name in gate_names {
        if let Some(pg) = vp.manifest.gates.iter().find(|g| &g.name == name) {
            resolved.push(gate_from_pack(pg, None));
        }
    }
    if resolved.is_empty()
        && let Some(first) = gate_names.first()
    {
        resolved.push(fallback_gate(first));
    }
    resolved
}

fn load_existing_bite_keys(bites_path: &Path) -> BTreeSet<(String, String)> {
    let mut keys = BTreeSet::new();
    let Ok(text) = fs::read_to_string(bites_path) else {
        return keys;
    };
    let Ok(parsed) = parse_toml(&text) else {
        return keys;
    };
    let Some(items) = parsed.get("bite").and_then(TomlValue::as_array) else {
        return keys;
    };
    for item in items {
        if let Some(tbl) = item.as_table()
            && let (Some(gate), Some(name)) = (
                tbl.get("gate").and_then(TomlValue::as_str),
                tbl.get("name").and_then(TomlValue::as_str),
            )
        {
            keys.insert((gate.to_owned(), name.to_owned()));
        }
    }
    keys
}

fn collect_triggered_candidates(
    repo_dir: &Path,
    selected: Option<&VerifiedPack>,
    explicit_triggers: &[String],
) -> Result<Vec<(CandidateTrigger, Vec<String>)>, AdoptError> {
    if explicit_triggers.is_empty() {
        let files = collect_repo_files(repo_dir);
        return Ok(auto_scan_candidates(selected)
            .into_iter()
            .filter_map(|cand| {
                let matched: Vec<String> = files
                    .iter()
                    .filter(|f| cand.globs.iter().any(|g| glob_matches(g, f)))
                    .cloned()
                    .collect();
                if matched.is_empty() {
                    None
                } else {
                    Some((cand, matched))
                }
            })
            .collect());
    }
    let mut explicit = Vec::with_capacity(explicit_triggers.len());
    for trigger_name in explicit_triggers {
        let cand = resolve_explicit_trigger(trigger_name, selected)?;
        explicit.push((cand, Vec::new()));
    }
    Ok(explicit)
}

#[allow(clippy::missing_errors_doc)]
pub fn materialize_safeguards(
    repo_dir: &Path,
    registry_dir: &Path,
    options: &SafeguardOptions,
) -> Result<SafeguardReport, AdoptError> {
    let config_path = repo_dir.join(CONFIG_FILENAME);
    let mut config = RatchetConfig::load(&config_path).map_err(AdoptError::Config)?;
    let (_, selected) = select_pack(repo_dir, registry_dir, options.pack_id.as_deref())?;
    let triggered = collect_triggered_candidates(repo_dir, selected.as_ref(), &options.triggers)?;

    let mut existing_types: BTreeSet<String> =
        config.project.application_types.iter().cloned().collect();
    let mut existing_gates: BTreeSet<String> =
        config.gates.iter().map(|g| g.name.clone()).collect();
    let has_unit_gate = existing_gates.contains("unit");

    let mut matched_triggers = Vec::new();
    let mut added_application_types = Vec::new();
    let mut new_gate_configs = Vec::new();

    for (cand, matched_files) in triggered {
        let resolved_gates = resolve_trigger_gates(&cand.gates, selected.as_ref());
        let mut added_for_trigger = Vec::new();
        for gate in resolved_gates {
            if has_unit_gate && gate.name == "test" {
                continue;
            }
            if existing_gates.insert(gate.name.clone()) {
                added_for_trigger.push(gate.name.clone());
                new_gate_configs.push(gate);
            }
        }
        let type_is_new = existing_types.insert(cand.application_type.clone());
        if type_is_new {
            added_application_types.push(cand.application_type.clone());
        }
        if type_is_new || !added_for_trigger.is_empty() {
            matched_triggers.push(TriggerMatch {
                application_type: cand.application_type,
                matched_files,
                added_gates: added_for_trigger,
            });
        }
    }

    let bites_path = repo_dir.join(BITES_REGISTRY_REL);
    let existing_bite_keys = load_existing_bite_keys(&bites_path);
    let new_bites = materialize_bites(&new_gate_configs, selected.as_ref(), &existing_bite_keys);
    let bites_toml_delta = render_bites_toml(&new_bites);
    let added_gates: Vec<String> = new_gate_configs.iter().map(|g| g.name.clone()).collect();
    let added_bites: Vec<String> = new_bites.iter().map(|b| b.name.clone()).collect();

    config
        .project
        .application_types
        .extend(added_application_types.iter().cloned());
    config.gates.extend(new_gate_configs);
    let toml = config.to_toml();

    let has_changes =
        !added_application_types.is_empty() || !added_gates.is_empty() || !added_bites.is_empty();
    let mut written_paths = Vec::new();
    let applied = options.apply && has_changes;
    if applied {
        written_paths.push(write_in_dir(repo_dir, CONFIG_FILENAME, &toml)?);
        if !bites_toml_delta.is_empty() {
            let existing_text = fs::read_to_string(&bites_path).unwrap_or_default();
            let updated_bites = if existing_text.trim().is_empty() {
                bites_toml_delta.clone()
            } else {
                format!("{}\n\n{bites_toml_delta}", existing_text.trim_end())
            };
            let quality_dir = repo_dir.join("quality");
            let written = write_in_dir(&quality_dir, "bites.toml", &updated_bites)?;
            written_paths.push(written);
        }
    }

    Ok(SafeguardReport {
        selected_pack: selected.map(|vp| vp.manifest.pack.id),
        matched_triggers,
        added_application_types,
        added_gates,
        added_bites,
        applied,
        written_paths,
        toml,
        bites_toml_delta,
    })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    use crate::config::{CONFIG_FILENAME, RatchetConfig};
    use crate::crypto::decode_hex_array;
    use crate::packs::{sign_pack, update_registry};
    use crate::runner::{load_bites, run_audit};

    use super::{
        AdoptError, AdoptOptions, BITES_REGISTRY_REL, GUARDS_MANIFEST_REL, SafeguardOptions,
        adopt_instant_floor, collect_repo_files, fallback_gate, infer_project_name,
        materialize_safeguards,
    };

    const TEST_SEED_HEX: &str = "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60";

    fn workspace_packs_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs")
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "ratchet-adopt-{tag}-{}-{nanos}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    fn verify_first_party_stack_adopt(
        registry: &Path,
        expected_pack: &str,
        markers: &[&str],
    ) -> Result<(), Box<dyn std::error::Error>> {
        let repo = temp_dir(expected_pack);
        for marker in markers {
            let _ = fs::write(repo.join(marker), "");
        }
        let dry_rep = adopt_instant_floor(&repo, registry, &AdoptOptions::default())?;
        assert_eq!(dry_rep.selected_pack.as_deref(), Some(expected_pack));
        assert_eq!(dry_rep.fallback, None);
        assert!(!dry_rep.applied);
        assert_eq!(dry_rep.written_paths.len(), 0);
        assert!(!repo.join(CONFIG_FILENAME).exists());
        assert!(dry_rep.toml.lines().count() < 100);
        assert!(!dry_rep.toml.contains("later:"));
        assert_eq!(dry_rep.format_text(), dry_rep.toml);
        assert!(dry_rep.to_json().contains(expected_pack));

        let apply_opts = AdoptOptions {
            pack_id: None,
            apply: true,
            force: false,
        };
        let app_rep = adopt_instant_floor(&repo, registry, &apply_opts)?;
        assert!(app_rep.applied);
        assert_eq!(app_rep.written_paths.len(), 3);
        assert!(app_rep.format_text().contains("adopted instant floor"));
        assert!(app_rep.format_text().contains("wrote"));

        let cfg = RatchetConfig::load(&repo.join(CONFIG_FILENAME))?;
        assert_eq!(cfg.project.application_types, vec!["code:source"]);
        assert_eq!(cfg.project.lifecycle, "draft");
        assert_eq!(cfg.project.merge, "owner");
        let gate_names: Vec<&str> = cfg.gates.iter().map(|g| g.name.as_str()).collect();
        assert_eq!(
            gate_names,
            vec!["format", "lint", "types", "secrets", "unit"]
        );
        assert_eq!(cfg.ceilings.tier0_seconds, Some(60.0));
        assert_eq!(cfg.ceilings.tier1_seconds, Some(300.0));
        assert_eq!(cfg.ceilings.tier2_seconds, Some(900.0));
        assert_eq!(cfg.ceilings.decision_points, Some(100));
        assert_eq!(cfg.ceilings.architecture_parts, Some(4));

        let bites = load_bites(&repo);
        assert!(bites.is_ok());
        assert_eq!(bites.map_or(0, |b| b.len()), 5);

        let audit = run_audit(&repo);
        assert!(
            audit.ok,
            "audit failed for {expected_pack}: {:?}",
            audit.findings
        );
        assert_eq!(audit.findings.len(), 0);

        let refused = adopt_instant_floor(&repo, registry, &apply_opts);
        assert!(matches!(refused, Err(AdoptError::AlreadyExists(_))));
        assert!(
            refused
                .err()
                .map_or_default(|e| e.to_string())
                .contains("--force")
        );

        let force_opts = AdoptOptions {
            pack_id: Some(expected_pack.to_owned()),
            apply: true,
            force: true,
        };
        assert!(adopt_instant_floor(&repo, registry, &force_opts).is_ok());

        let _ = fs::remove_dir_all(&repo);
        Ok(())
    }

    #[test]
    fn adopt_all_four_first_party_stacks_produces_compact_active_only_floor()
    -> Result<(), Box<dyn std::error::Error>> {
        let registry = workspace_packs_dir();
        let cases = [
            ("python-uv", &["pyproject.toml", "uv.lock"][..]),
            ("rust-cargo", &["Cargo.toml", "Cargo.lock"][..]),
            (
                "ts-pnpm",
                &["package.json", "tsconfig.json", "pnpm-lock.yaml"][..],
            ),
            ("go", &["go.mod", "go.sum"][..]),
        ];
        for (expected_pack, markers) in cases {
            verify_first_party_stack_adopt(&registry, expected_pack, markers)?;
        }
        Ok(())
    }

    #[test]
    fn adopt_unlisted_stack_falls_back_cleanly_and_safeguard_materializes_progressively()
    -> Result<(), Box<dyn std::error::Error>> {
        let registry = workspace_packs_dir();
        let repo = temp_dir("unlisted");
        let _ = fs::write(repo.join("main.zig"), "const x = 1;\n");

        let adopt_opts = AdoptOptions {
            pack_id: None,
            apply: true,
            force: false,
        };
        let rep = adopt_instant_floor(&repo, &registry, &adopt_opts)?;
        assert_eq!(rep.selected_pack, None);
        assert_eq!(rep.fallback.as_deref(), Some("stack-neutral"));
        assert!(rep.toml.lines().count() < 100);
        assert!(!rep.toml.contains("later:"));
        assert!(rep.to_json().contains("stack-neutral"));
        assert!(rep.format_text().contains("pack=stack-neutral"));
        assert!(run_audit(&repo).ok);

        let empty_rep = materialize_safeguards(&repo, &registry, &SafeguardOptions::default())?;
        assert!(empty_rep.is_empty_delta());
        assert!(empty_rep.format_text().contains("up to date"));

        let _ = fs::create_dir_all(repo.join("migrations"));
        let _ = fs::write(
            repo.join("migrations/001_init.sql"),
            "CREATE TABLE t(id INT);\n",
        );

        let dry_sg = materialize_safeguards(&repo, &registry, &SafeguardOptions::default())?;
        assert!(!dry_sg.applied);
        assert_eq!(dry_sg.added_application_types, vec!["code:stored-format"]);
        assert_eq!(dry_sg.added_gates, vec!["persistence"]);
        assert_eq!(dry_sg.added_bites, vec!["persistence-bite"]);
        assert!(dry_sg.format_text().contains("dry-run:"));
        assert!(dry_sg.to_json().contains("code:stored-format"));

        let sg_apply = SafeguardOptions {
            pack_id: None,
            triggers: Vec::new(),
            apply: true,
        };
        let app_sg = materialize_safeguards(&repo, &registry, &sg_apply)?;
        assert!(app_sg.applied);
        assert_eq!(app_sg.written_paths.len(), 2);
        assert!(app_sg.format_text().contains("wrote"));

        let cfg = RatchetConfig::load(&repo.join(CONFIG_FILENAME))?;
        assert_eq!(
            cfg.project.application_types,
            vec!["code:source", "code:stored-format"]
        );
        assert_eq!(cfg.gates.len(), 6);
        assert_eq!(cfg.gates[5].name, "persistence");
        assert!(!cfg.to_toml().contains("later:"));

        let rerun = materialize_safeguards(&repo, &registry, &sg_apply);
        assert!(rerun.is_ok_and(|r| !r.applied && r.is_empty_delta()));

        let _ = fs::remove_dir_all(&repo);
        Ok(())
    }

    #[test]
    fn safeguard_on_detected_pack_materializes_only_newly_triggered_safeguards()
    -> Result<(), Box<dyn std::error::Error>> {
        let registry = workspace_packs_dir();
        let repo = temp_dir("py-progressive");
        let _ = fs::write(repo.join("pyproject.toml"), "[project]\nname = \"demo\"\n");
        let _ = fs::write(repo.join("uv.lock"), "");
        let _ = fs::create_dir_all(repo.join(".git"));
        let _ = fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n");

        let adopt_opts = AdoptOptions {
            pack_id: None,
            apply: true,
            force: false,
        };
        let _ = adopt_instant_floor(&repo, &registry, &adopt_opts)?;

        let initial_sg = materialize_safeguards(&repo, &registry, &SafeguardOptions::default());
        assert!(initial_sg.is_ok_and(|r| r.is_empty_delta()));

        let _ = fs::create_dir_all(repo.join("src/routes"));
        let _ = fs::write(repo.join("src/routes/health.py"), "def ok(): return 200\n");

        let ep_opts = SafeguardOptions {
            pack_id: None,
            triggers: Vec::new(),
            apply: true,
        };
        let ep_rep = materialize_safeguards(&repo, &registry, &ep_opts)?;
        assert_eq!(ep_rep.selected_pack.as_deref(), Some("python-uv"));
        assert_eq!(ep_rep.added_application_types, vec!["code:entry-point"]);
        assert_eq!(ep_rep.added_gates, vec!["wire-compat"]);
        assert_eq!(ep_rep.added_bites, vec!["wire-compat-bite"]);

        let ui_opts = SafeguardOptions {
            pack_id: Some(String::from("python-uv")),
            triggers: vec![String::from("code:user-interface")],
            apply: true,
        };
        let ui_rep = materialize_safeguards(&repo, &registry, &ui_opts)?;
        assert_eq!(ui_rep.added_gates, vec!["ui-e2e"]);
        assert!(ui_rep.format_text().contains("explicit"));

        let svc_opts = SafeguardOptions {
            pack_id: Some(String::from("python-uv")),
            triggers: vec![String::from("service")],
            apply: true,
        };
        let svc_rep = materialize_safeguards(&repo, &registry, &svc_opts)?;
        assert!(!svc_rep.added_gates.contains(&String::from("test")));
        assert!(!svc_rep.added_gates.contains(&String::from("wire-compat")));
        assert!(svc_rep.added_gates.contains(&String::from("persistence")));
        assert!(svc_rep.added_gates.contains(&String::from("ssrf-envelope")));
        assert!(svc_rep.added_gates.contains(&String::from("coverage")));
        assert!(run_audit(&repo).ok);

        let _ = fs::remove_dir_all(&repo);
        Ok(())
    }

    #[test]
    fn custom_pack_triggers_edge_cases_and_error_paths_are_covered()
    -> Result<(), Box<dyn std::error::Error>> {
        let reg = temp_dir("custom-reg");
        let pack_dir = reg.join("mini");
        let _ = fs::create_dir_all(&pack_dir);
        let _ = fs::write(
            pack_dir.join("pack.toml"),
            r#"[pack]
id = "mini"
version = "1.0.0"
schema_version = 1
description = "Minimal custom pack"
detect_files = ["mini.toml"]

[[gate]]
name = "lint"
question = "Lint?"
tier = "0"
command = "echo lint"
tool = "mini-lint"

[[gate]]
name = "unit"
question = "Unit?"
tier = "1"
command = "echo unit"
tool = "mini-unit"

[[gate]]
name = "custom-check"
question = "Custom?"
tier = "1"
command = "echo custom"
tool = "mini-custom"

[[gate]]
name = "extra-check"
question = "Extra?"
tier = "1"
command = "echo extra"
tool = "mini-extra"

[[trigger]]
application_type = "code:stored-format"
globs = ["custom-db/**"]
gates = ["custom-check"]

[[trigger]]
application_type = "special"
globs = ["special/**"]
gates = ["extra-check"]

[[trigger]]
application_type = "noisy"
globs = ["mini.toml"]
gates = ["lint"]
"#,
        );
        let seed = decode_hex_array::<32>(TEST_SEED_HEX).unwrap_or([0u8; 32]);
        assert!(sign_pack(&pack_dir, &seed, "k1").is_ok());
        assert!(update_registry(&reg, &seed, "k1").is_ok());

        let repo = temp_dir("custom-repo");
        let _ = fs::write(repo.join("mini.toml"), "");
        let _ = fs::create_dir_all(repo.join("guards"));
        let _ = fs::write(repo.join(GUARDS_MANIFEST_REL), "existing = true\n");
        let _ = fs::create_dir_all(repo.join("quality"));
        let _ = fs::write(repo.join(BITES_REGISTRY_REL), "");

        let adopt_opts = AdoptOptions {
            pack_id: None,
            apply: true,
            force: false,
        };
        let adopted = adopt_instant_floor(&repo, &reg, &adopt_opts)?;
        assert_eq!(adopted.written_paths.len(), 1);

        let _ = fs::create_dir_all(repo.join("custom-db/sub"));
        let _ = fs::write(repo.join("custom-db/sub/a.txt"), "x");
        let _ = fs::create_dir_all(repo.join("special"));
        let _ = fs::write(repo.join("special/b.txt"), "y");
        let _ = fs::write(repo.join(BITES_REGISTRY_REL), "not valid toml = [\n");

        let sg_opts = SafeguardOptions {
            pack_id: None,
            triggers: Vec::new(),
            apply: true,
        };
        let sg_rep = materialize_safeguards(&repo, &reg, &sg_opts)?;
        assert_eq!(
            sg_rep.added_application_types,
            vec!["code:stored-format", "special"]
        );
        assert_eq!(sg_rep.added_gates, vec!["custom-check", "extra-check"]);

        let _ = fs::remove_file(repo.join(BITES_REGISTRY_REL));
        let _ = fs::create_dir_all(repo.join("clients"));
        let _ = fs::write(repo.join("clients/api.txt"), "x");
        assert!(materialize_safeguards(&repo, &reg, &sg_opts).is_ok());

        let _ = fs::write(repo.join(BITES_REGISTRY_REL), "empty = true\n");
        let type_only_opts = SafeguardOptions {
            pack_id: None,
            triggers: vec![String::from("noisy")],
            apply: true,
        };
        let type_only = materialize_safeguards(&repo, &reg, &type_only_opts)?;
        assert_eq!(type_only.written_paths.len(), 1);

        assert_eq!(
            collect_repo_files(&repo.join("definitely-missing-dir")).len(),
            0
        );

        let unknown_pack = adopt_instant_floor(
            &repo,
            &reg,
            &AdoptOptions {
                pack_id: Some(String::from("nope")),
                apply: false,
                force: false,
            },
        );
        assert!(matches!(unknown_pack, Err(AdoptError::Validation(_))));
        assert!(
            unknown_pack
                .err()
                .map_or_default(|e| e.to_string())
                .contains("unknown stack pack")
        );

        let unknown_trigger = materialize_safeguards(
            &repo,
            &reg,
            &SafeguardOptions {
                pack_id: None,
                triggers: vec![String::from("code:unknown")],
                apply: false,
            },
        );
        assert!(matches!(unknown_trigger, Err(AdoptError::Validation(_))));

        let missing_cfg = materialize_safeguards(&reg, &reg, &SafeguardOptions::default());
        assert!(matches!(missing_cfg, Err(AdoptError::Config(_))));
        assert!(
            missing_cfg
                .err()
                .map_or_default(|e| e.to_string())
                .contains("config I/O error")
        );

        let missing_reg = temp_dir("no-reg");
        let no_reg_adopt = adopt_instant_floor(&repo, &missing_reg, &AdoptOptions::default());
        assert!(no_reg_adopt.is_ok());
        let bad_explicit = adopt_instant_floor(
            &repo,
            &missing_reg,
            &AdoptOptions {
                pack_id: Some(String::from("mini")),
                apply: false,
                force: false,
            },
        );
        assert!(matches!(bad_explicit, Err(AdoptError::Pack(_))));
        assert!(
            bad_explicit
                .err()
                .map_or_default(|e| e.to_string())
                .contains("pack I/O error")
        );

        let file_as_dir = temp_dir("file-as-dir").join("blocker");
        let _ = fs::write(&file_as_dir, "not a dir");
        let io_err = adopt_instant_floor(
            &file_as_dir,
            &missing_reg,
            &AdoptOptions {
                pack_id: None,
                apply: true,
                force: true,
            },
        );
        assert!(matches!(io_err, Err(AdoptError::Io(_))));
        assert!(
            io_err
                .err()
                .map_or_default(|e| e.to_string())
                .contains("adopt I/O error")
        );

        let ro_repo = temp_dir("write-err");
        let _ = fs::create_dir_all(ro_repo.join(CONFIG_FILENAME));
        let write_err = adopt_instant_floor(
            &ro_repo,
            &missing_reg,
            &AdoptOptions {
                pack_id: None,
                apply: true,
                force: true,
            },
        );
        assert!(matches!(write_err, Err(AdoptError::Io(_))));

        assert_eq!(fallback_gate("other").name, "other");
        assert_eq!(fallback_gate("wire-compat").tier, "1");
        assert_eq!(fallback_gate("ssrf-envelope").tier, "1");
        assert_ne!(infer_project_name(Path::new(".")), "");
        assert_eq!(infer_project_name(Path::new("/")), "project");

        let no_unit_pack = reg.join("lint-only");
        let _ = fs::create_dir_all(&no_unit_pack);
        let _ = fs::write(
            no_unit_pack.join("pack.toml"),
            r#"[pack]
id = "lint-only"
version = "1.0.0"
schema_version = 1
description = "Lint only pack"
detect_files = ["lo.toml"]

[[gate]]
name = "lint"
question = "Lint?"
tier = "0"
command = "echo lint"
tool = "lo"

[[gate]]
name = "persistence"
question = "Persist?"
tier = "1"
command = "echo persist"
tool = "lo"

[[bite]]
gate = "persistence"
name = "persist-bite"
proof = "schema"
expect = "FAIL"
fault_kind = "replace_first"
target_glob = "migrations/**"
"#,
        );
        assert!(sign_pack(&no_unit_pack, &seed, "k1").is_ok());
        assert!(update_registry(&reg, &seed, "k1").is_ok());
        let lo_repo = temp_dir("lint-only-repo");
        let _ = fs::write(lo_repo.join("lo.toml"), "");
        let lo_opts = AdoptOptions {
            pack_id: None,
            apply: true,
            force: false,
        };
        let lo_rep = adopt_instant_floor(&lo_repo, &reg, &lo_opts)?;
        assert_eq!(lo_rep.config.gates.len(), 1);
        let _ = fs::write(
            lo_repo.join(BITES_REGISTRY_REL),
            "[[bite]]\ngate = \"only-gate\"\n\n\
[[bite]]\ngate = \"persistence\"\nname = \"persist-bite\"\n\n\
[[bite]]\ngate = \"wire-compat\"\nname = \"wire-compat-bite\"\n",
        );
        let dedup_opts = SafeguardOptions {
            pack_id: None,
            triggers: vec![
                String::from("code:stored-format"),
                String::from("code:entry-point"),
            ],
            apply: false,
        };
        let dedup_rep = materialize_safeguards(&lo_repo, &reg, &dedup_opts)?;
        assert_eq!(dedup_rep.added_bites.len(), 0);
        let _ = fs::remove_dir_all(&lo_repo);

        let _ = fs::remove_dir_all(&reg);
        let _ = fs::remove_dir_all(&repo);
        let _ = fs::remove_dir_all(&missing_reg);
        let _ = fs::remove_dir_all(file_as_dir.parent().unwrap_or(Path::new("/tmp")));
        let _ = fs::remove_dir_all(&ro_repo);
        Ok(())
    }

    #[test]
    fn adopt_apply_enables_changed_tests_without_binding_md() {
        let repo = temp_dir("adopt-changed-tests");
        let reg = temp_dir("adopt-changed-tests-reg");
        let status = std::process::Command::new("git")
            .args(["init", "-q", "-b", "main"])
            .current_dir(&repo)
            .status();
        assert!(status.is_ok_and(|s| s.success()));
        let _ = fs::write(repo.join("src_a.py"), "x = 1\n");
        let _ = fs::create_dir_all(repo.join("tests"));
        let _ = fs::write(repo.join("tests/test_a.py"), "def test_ok(): pass\n");
        let run_git = |args: &[&str]| {
            let s = std::process::Command::new("git")
                .args(args)
                .current_dir(&repo)
                .env("GIT_AUTHOR_NAME", "T")
                .env("GIT_AUTHOR_EMAIL", "t@e")
                .env("GIT_COMMITTER_NAME", "T")
                .env("GIT_COMMITTER_EMAIL", "t@e")
                .status();
            assert!(s.is_ok_and(|st| st.success()));
        };
        run_git(&["add", "."]);
        run_git(&["commit", "-q", "-m", "init"]);
        let adopted = adopt_instant_floor(
            &repo,
            &reg,
            &AdoptOptions {
                apply: true,
                force: false,
                pack_id: None,
            },
        );
        assert!(adopted.is_ok());
        assert!(!repo.join("docs/process/binding.md").exists());
        let _ = fs::write(repo.join("tests/test_a.py"), "def test_ok(): assert True\n");
        let ct = crate::quality_ops::run_changed_tests(
            &repo,
            &crate::quality_ops::ChangedTestsOptions {
                base: Some(String::from("HEAD")),
                list_only: true,
                ..crate::quality_ops::ChangedTestsOptions::default()
            },
        );
        assert!(ct.ok);
        assert!(ct.impacted_tests.iter().any(|p| p == "tests/test_a.py"));
        let _ = fs::remove_dir_all(&repo);
        let _ = fs::remove_dir_all(&reg);
    }
}
