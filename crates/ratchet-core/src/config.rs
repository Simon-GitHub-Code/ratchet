use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};
use std::fs;
use std::path::Path;

use crate::toml::{
    TomlError, TomlValue, escape_toml_string, format_float, format_toml_key, format_toml_value,
    parse_toml,
};

pub const CURRENT_SCHEMA_VERSION: u32 = 1;
pub const CONFIG_FILENAME: &str = "ratchet.toml";

const ALLOWED_TOP_KEYS: [&str; 12] = [
    "project",
    "architecture",
    "gate",
    "ceilings",
    "thresholds",
    "guard",
    "suite",
    "formal",
    "ci",
    "opt_ins",
    "companions",
    "review_attestation",
];

const VALID_TIERS: [&str; 4] = ["0", "1", "2", "off-ci"];
const VALID_LIFECYCLES: [&str; 2] = ["draft", "deployed"];
const VALID_MERGES: [&str; 2] = ["agent", "owner"];
const VALID_GUARD_MODES: [&str; 3] = ["deny", "additive", "immutable"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    Io(String),
    Parse(TomlError),
    Validation(Vec<String>),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(msg) => write!(f, "config I/O error: {msg}"),
            Self::Parse(err) => write!(f, "config TOML parse error: {err}"),
            Self::Validation(errs) => write!(f, "config validation failed: {}", errs.join("; ")),
        }
    }
}

impl std::error::Error for ConfigError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectConfig {
    pub name: String,
    pub ratchet_version: String,
    pub schema_version: u32,
    pub application_types: Vec<String>,
    pub lifecycle: String,
    pub merge: String,
    pub default_branch: String,
}

impl Default for ProjectConfig {
    fn default() -> Self {
        Self {
            name: String::new(),
            ratchet_version: String::from(crate::VERSION),
            schema_version: CURRENT_SCHEMA_VERSION,
            application_types: Vec::new(),
            lifecycle: String::from("draft"),
            merge: String::from("agent"),
            default_branch: String::from("main"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchitecturePart {
    pub name: String,
    pub paths: Vec<String>,
    pub depends_on: Vec<String>,
    pub layer: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ArchitectureConfig {
    pub layers: Vec<String>,
    pub parts: Vec<ArchitecturePart>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateConfig {
    pub name: String,
    pub question: String,
    pub tier: String,
    pub command: String,
    pub timeout_seconds: Option<u64>,
    pub shards: Option<u32>,
    pub paths: Vec<String>,
    pub tool: String,
    pub resource_lock: Option<String>,
    pub depends_on: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CeilingsConfig {
    pub tier0_seconds: Option<f64>,
    pub tier1_seconds: Option<f64>,
    pub tier2_seconds: Option<f64>,
    pub decision_points: Option<u64>,
    pub architecture_parts: Option<u64>,
    pub per_gate: BTreeMap<String, f64>,
    pub thresholds: BTreeMap<String, f64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuardConfig {
    pub name: String,
    pub reason: String,
    pub paths: Vec<String>,
    pub mode: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SuiteConfig {
    pub name: String,
    pub tier: String,
    pub command: String,
    pub off_ci: bool,
    pub paths: Vec<String>,
    pub gate: Option<String>,
    pub run_files: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormalConfig {
    pub name: String,
    pub tool: String,
    pub spec: String,
    pub command: String,
    pub mirrors: Vec<String>,
    pub synced: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CiConfig {
    pub runner: String,
    pub shards: Option<u32>,
    pub workflow: Option<String>,
    pub timeout_minutes: Option<u64>,
}

impl CiConfig {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.runner.is_empty()
            && self.shards.is_none()
            && self.workflow.is_none()
            && self.timeout_minutes.is_none()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReviewAttestationConfig {
    pub required: bool,
    pub pubkey_path: Option<String>,
    pub attestation_dir: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct RatchetConfig {
    pub project: ProjectConfig,
    pub architecture: ArchitectureConfig,
    pub gates: Vec<GateConfig>,
    pub ceilings: CeilingsConfig,
    pub guards: Vec<GuardConfig>,
    pub suites: Vec<SuiteConfig>,
    pub formal: Vec<FormalConfig>,
    pub ci: CiConfig,
    pub opt_ins: BTreeMap<String, bool>,
    pub companions: BTreeMap<String, TomlValue>,
    pub review_attestation: ReviewAttestationConfig,
}

fn read_opt_string(
    table: &BTreeMap<String, TomlValue>,
    key: &str,
    ctx: &str,
    errors: &mut Vec<String>,
) -> Option<String> {
    let value = table.get(key)?;
    if let Some(s) = value.as_str() {
        Some(s.to_owned())
    } else {
        errors.push(format!("{ctx}.{key} must be a string"));
        None
    }
}

fn read_opt_string_list(
    table: &BTreeMap<String, TomlValue>,
    key: &str,
    ctx: &str,
    errors: &mut Vec<String>,
) -> Vec<String> {
    let Some(value) = table.get(key) else {
        return Vec::new();
    };
    if let Some(list) = value.as_string_list() {
        list
    } else {
        errors.push(format!("{ctx}.{key} must be an array of strings"));
        Vec::new()
    }
}

fn read_opt_u64(
    table: &BTreeMap<String, TomlValue>,
    key: &str,
    ctx: &str,
    errors: &mut Vec<String>,
) -> Option<u64> {
    let value = table.get(key)?;
    if let Some(n) = value.as_i64().and_then(|v| u64::try_from(v).ok()) {
        Some(n)
    } else {
        errors.push(format!("{ctx}.{key} must be a non-negative integer"));
        None
    }
}

fn read_opt_f64(
    table: &BTreeMap<String, TomlValue>,
    key: &str,
    ctx: &str,
    errors: &mut Vec<String>,
) -> Option<f64> {
    let value = table.get(key)?;
    if let Some(n) = value.as_f64() {
        Some(n)
    } else {
        errors.push(format!("{ctx}.{key} must be a number"));
        None
    }
}

fn read_float_map(
    table: &BTreeMap<String, TomlValue>,
    key: &str,
    ctx: &str,
    errors: &mut Vec<String>,
) -> BTreeMap<String, f64> {
    let mut out = BTreeMap::new();
    let Some(value) = table.get(key) else {
        return out;
    };
    let Some(map) = value.as_table() else {
        errors.push(format!("{ctx}.{key} must be a table"));
        return out;
    };
    for (k, v) in map {
        if let Some(num) = v.as_f64() {
            out.insert(k.clone(), num);
        } else {
            errors.push(format!("{ctx}.{key}.{k} must be a number"));
        }
    }
    out
}

fn parse_project(root: &BTreeMap<String, TomlValue>, errors: &mut Vec<String>) -> ProjectConfig {
    let mut proj = ProjectConfig::default();
    let Some(val) = root.get("project") else {
        errors.push(String::from("missing [project] table"));
        return proj;
    };
    let Some(tbl) = val.as_table() else {
        errors.push(String::from("[project] must be a table"));
        return proj;
    };
    if let Some(name) = read_opt_string(tbl, "name", "project", errors) {
        proj.name = name;
    }
    if let Some(ver) = read_opt_string(tbl, "ratchet_version", "project", errors)
        .or_else(|| read_opt_string(tbl, "version", "project", errors))
    {
        proj.ratchet_version = ver;
    }
    if let Some(sv) = read_opt_u64(tbl, "schema_version", "project", errors) {
        proj.schema_version = u32::try_from(sv).unwrap_or(u32::MAX);
    } else if !tbl.contains_key("schema_version") {
        errors.push(String::from("project.schema_version is required"));
        proj.schema_version = 0;
    }
    proj.application_types = read_opt_string_list(tbl, "application_types", "project", errors);
    if let Some(lifecycle) = read_opt_string(tbl, "lifecycle", "project", errors) {
        proj.lifecycle = lifecycle;
    }
    if let Some(merge) = read_opt_string(tbl, "merge", "project", errors) {
        proj.merge = merge;
    }
    if let Some(branch) = read_opt_string(tbl, "default_branch", "project", errors) {
        proj.default_branch = branch;
    }
    proj
}

fn parse_architecture(
    root: &BTreeMap<String, TomlValue>,
    errors: &mut Vec<String>,
) -> ArchitectureConfig {
    let mut arch = ArchitectureConfig::default();
    let Some(val) = root.get("architecture") else {
        return arch;
    };
    let Some(tbl) = val.as_table() else {
        errors.push(String::from("[architecture] must be a table"));
        return arch;
    };
    arch.layers = read_opt_string_list(tbl, "layers", "architecture", errors);
    if let Some(parts_val) = tbl.get("part") {
        if let Some(items) = parts_val.as_array() {
            for (idx, item) in items.iter().enumerate() {
                let ctx = format!("architecture.part[{idx}]");
                let Some(part_tbl) = item.as_table() else {
                    errors.push(format!("{ctx} must be a table"));
                    continue;
                };
                arch.parts.push(ArchitecturePart {
                    name: read_opt_string(part_tbl, "name", &ctx, errors).unwrap_or_default(),
                    paths: read_opt_string_list(part_tbl, "paths", &ctx, errors),
                    depends_on: read_opt_string_list(part_tbl, "depends_on", &ctx, errors),
                    layer: read_opt_string(part_tbl, "layer", &ctx, errors).unwrap_or_default(),
                });
            }
        } else {
            errors.push(String::from("architecture.part must be an array of tables"));
        }
    }
    arch
}

fn parse_gates(root: &BTreeMap<String, TomlValue>, errors: &mut Vec<String>) -> Vec<GateConfig> {
    let mut gates = Vec::new();
    let Some(val) = root.get("gate") else {
        return gates;
    };
    let Some(items) = val.as_array() else {
        errors.push(String::from("gate must be an array of tables"));
        return gates;
    };
    for (idx, item) in items.iter().enumerate() {
        let ctx = format!("gate[{idx}]");
        let Some(tbl) = item.as_table() else {
            errors.push(format!("{ctx} must be a table"));
            continue;
        };
        let shards =
            read_opt_u64(tbl, "shards", &ctx, errors).map(|n| u32::try_from(n).unwrap_or(u32::MAX));
        gates.push(GateConfig {
            name: read_opt_string(tbl, "name", &ctx, errors).unwrap_or_default(),
            question: read_opt_string(tbl, "question", &ctx, errors).unwrap_or_default(),
            tier: read_opt_string(tbl, "tier", &ctx, errors).unwrap_or_else(|| String::from("0")),
            command: read_opt_string(tbl, "command", &ctx, errors).unwrap_or_default(),
            timeout_seconds: read_opt_u64(tbl, "timeout_seconds", &ctx, errors),
            shards,
            paths: read_opt_string_list(tbl, "paths", &ctx, errors),
            tool: read_opt_string(tbl, "tool", &ctx, errors).unwrap_or_default(),
            resource_lock: read_opt_string(tbl, "resource_lock", &ctx, errors)
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty()),
            depends_on: read_opt_string_list(tbl, "depends_on", &ctx, errors),
        });
    }
    gates
}

fn parse_ceilings(root: &BTreeMap<String, TomlValue>, errors: &mut Vec<String>) -> CeilingsConfig {
    let mut ceilings = CeilingsConfig::default();
    let Some(val) = root.get("ceilings") else {
        return ceilings;
    };
    let Some(tbl) = val.as_table() else {
        errors.push(String::from("[ceilings] must be a table"));
        return ceilings;
    };
    ceilings.tier0_seconds = read_opt_f64(tbl, "tier0_seconds", "ceilings", errors);
    ceilings.tier1_seconds = read_opt_f64(tbl, "tier1_seconds", "ceilings", errors);
    ceilings.tier2_seconds = read_opt_f64(tbl, "tier2_seconds", "ceilings", errors);
    ceilings.decision_points = read_opt_u64(tbl, "decision_points", "ceilings", errors);
    ceilings.architecture_parts = read_opt_u64(tbl, "architecture_parts", "ceilings", errors);
    ceilings.per_gate = read_float_map(tbl, "per_gate", "ceilings", errors);
    ceilings.thresholds = read_float_map(tbl, "thresholds", "ceilings", errors);
    ceilings
}

fn parse_guards(root: &BTreeMap<String, TomlValue>, errors: &mut Vec<String>) -> Vec<GuardConfig> {
    let mut guards = Vec::new();
    let Some(val) = root.get("guard") else {
        return guards;
    };
    let Some(items) = val.as_array() else {
        errors.push(String::from("guard must be an array of tables"));
        return guards;
    };
    for (idx, item) in items.iter().enumerate() {
        let ctx = format!("guard[{idx}]");
        let Some(tbl) = item.as_table() else {
            errors.push(format!("{ctx} must be a table"));
            continue;
        };
        guards.push(GuardConfig {
            name: read_opt_string(tbl, "name", &ctx, errors).unwrap_or_default(),
            reason: read_opt_string(tbl, "reason", &ctx, errors).unwrap_or_default(),
            paths: read_opt_string_list(tbl, "paths", &ctx, errors),
            mode: read_opt_string(tbl, "mode", &ctx, errors)
                .unwrap_or_else(|| String::from("immutable")),
        });
    }
    guards
}

fn parse_suites(root: &BTreeMap<String, TomlValue>, errors: &mut Vec<String>) -> Vec<SuiteConfig> {
    let mut suites = Vec::new();
    let Some(val) = root.get("suite") else {
        return suites;
    };
    let Some(items) = val.as_array() else {
        errors.push(String::from("suite must be an array of tables"));
        return suites;
    };
    for (idx, item) in items.iter().enumerate() {
        let ctx = format!("suite[{idx}]");
        let Some(tbl) = item.as_table() else {
            errors.push(format!("{ctx} must be a table"));
            continue;
        };
        let off_ci = match tbl.get("off_ci") {
            None => false,
            Some(v) => {
                if let Some(b) = v.as_bool() {
                    b
                } else {
                    errors.push(format!("{ctx}.off_ci must be a boolean"));
                    false
                }
            }
        };
        suites.push(SuiteConfig {
            name: read_opt_string(tbl, "name", &ctx, errors).unwrap_or_default(),
            tier: read_opt_string(tbl, "tier", &ctx, errors).unwrap_or_else(|| String::from("1")),
            command: read_opt_string(tbl, "command", &ctx, errors).unwrap_or_default(),
            off_ci,
            paths: read_opt_string_list(tbl, "paths", &ctx, errors),
            gate: read_opt_string(tbl, "gate", &ctx, errors),
            run_files: read_opt_string(tbl, "run_files", &ctx, errors),
        });
    }
    suites
}

fn parse_formal(root: &BTreeMap<String, TomlValue>, errors: &mut Vec<String>) -> Vec<FormalConfig> {
    let mut items_out = Vec::new();
    let Some(val) = root.get("formal") else {
        return items_out;
    };
    let Some(items) = val.as_array() else {
        errors.push(String::from("formal must be an array of tables"));
        return items_out;
    };
    for (idx, item) in items.iter().enumerate() {
        let ctx = format!("formal[{idx}]");
        let Some(tbl) = item.as_table() else {
            errors.push(format!("{ctx} must be a table"));
            continue;
        };
        items_out.push(FormalConfig {
            name: read_opt_string(tbl, "name", &ctx, errors).unwrap_or_default(),
            tool: read_opt_string(tbl, "tool", &ctx, errors).unwrap_or_default(),
            spec: read_opt_string(tbl, "spec", &ctx, errors).unwrap_or_default(),
            command: read_opt_string(tbl, "command", &ctx, errors).unwrap_or_default(),
            mirrors: read_opt_string_list(tbl, "mirrors", &ctx, errors),
            synced: read_opt_string(tbl, "synced", &ctx, errors),
        });
    }
    items_out
}

fn parse_ci(root: &BTreeMap<String, TomlValue>, errors: &mut Vec<String>) -> CiConfig {
    let mut cfg = CiConfig::default();
    let Some(val) = root.get("ci") else {
        return cfg;
    };
    let Some(tbl) = val.as_table() else {
        errors.push(String::from("[ci] must be a table"));
        return cfg;
    };
    cfg.runner = read_opt_string(tbl, "runner", "ci", errors).unwrap_or_default();
    cfg.shards = read_opt_u64(tbl, "shards", "ci", errors).and_then(|v| u32::try_from(v).ok());
    cfg.workflow = read_opt_string(tbl, "workflow", "ci", errors);
    cfg.timeout_minutes = read_opt_u64(tbl, "timeout_minutes", "ci", errors);
    cfg
}

fn merge_top_thresholds(
    root: &BTreeMap<String, TomlValue>,
    ceilings: &mut CeilingsConfig,
    errors: &mut Vec<String>,
) {
    let Some(val) = root.get("thresholds") else {
        return;
    };
    let Some(tbl) = val.as_table() else {
        errors.push(String::from("[thresholds] must be a table"));
        return;
    };
    for (k, v) in tbl {
        if let Some(num) = v.as_f64() {
            ceilings.thresholds.entry(k.clone()).or_insert(num);
        } else if let Some(sub) = v.as_table() {
            for (sk, sv) in sub {
                if let Some(num) = sv.as_f64() {
                    ceilings
                        .thresholds
                        .entry(format!("{k}.{sk}"))
                        .or_insert(num);
                } else {
                    errors.push(format!("thresholds.{k}.{sk} must be a number"));
                }
            }
        } else {
            errors.push(format!("thresholds.{k} must be a number or table"));
        }
    }
}

fn parse_opt_ins(
    root: &BTreeMap<String, TomlValue>,
    errors: &mut Vec<String>,
) -> BTreeMap<String, bool> {
    let mut out = BTreeMap::new();
    let Some(val) = root.get("opt_ins") else {
        return out;
    };
    let Some(tbl) = val.as_table() else {
        errors.push(String::from("[opt_ins] must be a table"));
        return out;
    };
    for (k, v) in tbl {
        if let Some(b) = v.as_bool() {
            out.insert(k.clone(), b);
        } else {
            errors.push(format!("opt_ins.{k} must be a boolean"));
        }
    }
    out
}

fn parse_companions(
    root: &BTreeMap<String, TomlValue>,
    errors: &mut Vec<String>,
) -> BTreeMap<String, TomlValue> {
    let Some(val) = root.get("companions") else {
        return BTreeMap::new();
    };
    if let Some(tbl) = val.as_table() {
        tbl.clone()
    } else {
        errors.push(String::from("[companions] must be a table"));
        BTreeMap::new()
    }
}

fn parse_review_attestation(
    root: &BTreeMap<String, TomlValue>,
    errors: &mut Vec<String>,
) -> ReviewAttestationConfig {
    let mut cfg = ReviewAttestationConfig::default();
    let Some(val) = root.get("review_attestation") else {
        return cfg;
    };
    let Some(tbl) = val.as_table() else {
        errors.push(String::from("[review_attestation] must be a table"));
        return cfg;
    };
    if let Some(req) = tbl.get("required") {
        if let Some(flag) = req.as_bool() {
            cfg.required = flag;
        } else {
            errors.push(String::from(
                "review_attestation.required must be a boolean",
            ));
        }
    }
    cfg.pubkey_path = read_opt_string(tbl, "pubkey_path", "review_attestation", errors);
    cfg.attestation_dir = read_opt_string(tbl, "attestation_dir", "review_attestation", errors);
    cfg
}

fn format_string_array(items: &[String]) -> String {
    let escaped: Vec<String> = items.iter().map(|s| escape_toml_string(s)).collect();
    format!("[{}]", escaped.join(", "))
}

impl RatchetConfig {
    #[allow(clippy::missing_errors_doc)]
    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        let root = parse_toml(text).map_err(ConfigError::Parse)?;
        let mut errors = Vec::new();
        for key in root.keys() {
            if !ALLOWED_TOP_KEYS.contains(&key.as_str()) {
                errors.push(format!("unknown top-level key '{key}'"));
            }
        }
        let mut ceilings = parse_ceilings(&root, &mut errors);
        merge_top_thresholds(&root, &mut ceilings, &mut errors);
        let cfg = Self {
            project: parse_project(&root, &mut errors),
            architecture: parse_architecture(&root, &mut errors),
            gates: parse_gates(&root, &mut errors),
            ceilings,
            guards: parse_guards(&root, &mut errors),
            suites: parse_suites(&root, &mut errors),
            formal: parse_formal(&root, &mut errors),
            ci: parse_ci(&root, &mut errors),
            opt_ins: parse_opt_ins(&root, &mut errors),
            companions: parse_companions(&root, &mut errors),
            review_attestation: parse_review_attestation(&root, &mut errors),
        };
        if let Err(mut val_errs) = cfg.validate() {
            errors.append(&mut val_errs);
        }
        if errors.is_empty() {
            Ok(cfg)
        } else {
            Err(ConfigError::Validation(errors))
        }
    }

    #[allow(clippy::missing_errors_doc)]
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = fs::read_to_string(path)
            .map_err(|err| ConfigError::Io(format!("{}: {err}", path.display())))?;
        Self::parse(&text)
    }

    #[allow(clippy::missing_errors_doc)]
    pub fn validate(&self) -> Result<(), Vec<String>> {
        let mut errors = Vec::new();
        self.validate_project(&mut errors);
        self.validate_architecture(&mut errors);
        self.validate_gates(&mut errors);
        self.validate_ceilings(&mut errors);
        self.validate_guards(&mut errors);
        self.validate_suites_and_formal(&mut errors);
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }

    fn validate_project(&self, errors: &mut Vec<String>) {
        if self.project.schema_version != CURRENT_SCHEMA_VERSION {
            errors.push(format!(
                "project.schema_version must be {CURRENT_SCHEMA_VERSION}, got {}",
                self.project.schema_version
            ));
        }
        if self.project.name.trim().is_empty() {
            errors.push(String::from("project.name must be non-empty"));
        }
        if !VALID_LIFECYCLES.contains(&self.project.lifecycle.as_str()) {
            errors.push(format!(
                "project.lifecycle must be one of draft|deployed, got '{}'",
                self.project.lifecycle
            ));
        }
        if !VALID_MERGES.contains(&self.project.merge.as_str()) {
            errors.push(format!(
                "project.merge must be one of agent|owner, got '{}'",
                self.project.merge
            ));
        }
    }

    fn validate_architecture(&self, errors: &mut Vec<String>) {
        let mut part_names = BTreeSet::new();
        for part in &self.architecture.parts {
            if part.name.trim().is_empty() {
                errors.push(String::from("architecture.part.name must be non-empty"));
            } else if !part_names.insert(part.name.clone()) {
                errors.push(format!("duplicate architecture.part name '{}'", part.name));
            }
        }
        for part in &self.architecture.parts {
            for dep in &part.depends_on {
                if dep == &part.name || !part_names.contains(dep) {
                    errors.push(format!(
                        "architecture.part '{}' has invalid depends_on reference '{dep}'",
                        part.name
                    ));
                }
            }
        }
    }

    fn validate_gates(&self, errors: &mut Vec<String>) {
        let mut gate_names = BTreeSet::new();
        for gate in &self.gates {
            if gate.name.trim().is_empty() {
                errors.push(String::from("gate.name must be non-empty"));
            } else if !gate_names.insert(gate.name.clone()) {
                errors.push(format!("duplicate gate name '{}'", gate.name));
            }
            if !VALID_TIERS.contains(&gate.tier.as_str()) {
                errors.push(format!(
                    "gate '{}' has invalid tier '{}'",
                    gate.name, gate.tier
                ));
            }
            if gate.command.trim().is_empty() {
                errors.push(format!("gate '{}' must define a command", gate.name));
            }
        }
        for gate in &self.gates {
            for dep in &gate.depends_on {
                if dep == &gate.name || !gate_names.contains(dep) {
                    errors.push(format!(
                        "gate '{}' has invalid depends_on reference '{dep}'",
                        gate.name
                    ));
                }
            }
        }
    }

    fn validate_ceilings(&self, errors: &mut Vec<String>) {
        for (label, val) in [
            ("ceilings.tier0_seconds", self.ceilings.tier0_seconds),
            ("ceilings.tier1_seconds", self.ceilings.tier1_seconds),
            ("ceilings.tier2_seconds", self.ceilings.tier2_seconds),
        ] {
            if let Some(num) = val
                && num < 0.0
            {
                errors.push(format!("{label} must be non-negative"));
            }
        }
        for (k, v) in &self.ceilings.per_gate {
            if *v < 0.0 {
                errors.push(format!("ceilings.per_gate.{k} must be non-negative"));
            }
        }
        for (k, v) in &self.ceilings.thresholds {
            if *v < 0.0 {
                errors.push(format!("ceilings.thresholds.{k} must be non-negative"));
            }
        }
    }

    fn validate_guards(&self, errors: &mut Vec<String>) {
        let mut guard_names = BTreeSet::new();
        for guard in &self.guards {
            if guard.name.trim().is_empty() {
                errors.push(String::from("guard.name must be non-empty"));
            } else if !guard_names.insert(guard.name.clone()) {
                errors.push(format!("duplicate guard name '{}'", guard.name));
            }
            if !VALID_GUARD_MODES.contains(&guard.mode.as_str()) {
                errors.push(format!(
                    "guard '{}' has invalid mode '{}'",
                    guard.name, guard.mode
                ));
            }
        }
    }

    fn validate_suites_and_formal(&self, errors: &mut Vec<String>) {
        let mut suite_names = BTreeSet::new();
        for suite in &self.suites {
            if suite.name.trim().is_empty() {
                errors.push(String::from("suite.name must be non-empty"));
            } else if !suite_names.insert(suite.name.clone()) {
                errors.push(format!("duplicate suite name '{}'", suite.name));
            }
            if !VALID_TIERS.contains(&suite.tier.as_str()) {
                errors.push(format!(
                    "suite '{}' has invalid tier '{}'",
                    suite.name, suite.tier
                ));
            }
        }
        let mut formal_names = BTreeSet::new();
        for formal in &self.formal {
            if formal.name.trim().is_empty() {
                errors.push(String::from("formal.name must be non-empty"));
            } else if !formal_names.insert(formal.name.clone()) {
                errors.push(format!("duplicate formal name '{}'", formal.name));
            }
        }
    }

    #[must_use]
    pub fn to_toml(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "[project]");
        let _ = writeln!(out, "name = {}", escape_toml_string(&self.project.name));
        let _ = writeln!(
            out,
            "ratchet_version = {}",
            escape_toml_string(&self.project.ratchet_version)
        );
        let _ = writeln!(out, "schema_version = {}", self.project.schema_version);
        let _ = writeln!(
            out,
            "application_types = {}",
            format_string_array(&self.project.application_types)
        );
        let _ = writeln!(
            out,
            "lifecycle = {}",
            escape_toml_string(&self.project.lifecycle)
        );
        let _ = writeln!(out, "merge = {}", escape_toml_string(&self.project.merge));
        let _ = writeln!(
            out,
            "default_branch = {}",
            escape_toml_string(&self.project.default_branch)
        );

        self.write_architecture_toml(&mut out);
        self.write_gates_toml(&mut out);
        self.write_ceilings_toml(&mut out);
        self.write_guards_toml(&mut out);
        self.write_suites_formal_opt_ins_toml(&mut out);
        out
    }

    fn write_architecture_toml(&self, out: &mut String) {
        if self.architecture.layers.is_empty() && self.architecture.parts.is_empty() {
            return;
        }
        let _ = writeln!(out, "\n[architecture]");
        let _ = writeln!(
            out,
            "layers = {}",
            format_string_array(&self.architecture.layers)
        );
        for part in &self.architecture.parts {
            let _ = writeln!(out, "\n[[architecture.part]]");
            let _ = writeln!(out, "name = {}", escape_toml_string(&part.name));
            let _ = writeln!(out, "paths = {}", format_string_array(&part.paths));
            let _ = writeln!(
                out,
                "depends_on = {}",
                format_string_array(&part.depends_on)
            );
            if !part.layer.is_empty() {
                let _ = writeln!(out, "layer = {}", escape_toml_string(&part.layer));
            }
        }
    }

    fn write_gates_toml(&self, out: &mut String) {
        for gate in &self.gates {
            let _ = writeln!(out, "\n[[gate]]");
            let _ = writeln!(out, "name = {}", escape_toml_string(&gate.name));
            if !gate.question.is_empty() {
                let _ = writeln!(out, "question = {}", escape_toml_string(&gate.question));
            }
            let _ = writeln!(out, "tier = {}", escape_toml_string(&gate.tier));
            let _ = writeln!(out, "command = {}", escape_toml_string(&gate.command));
            if let Some(timeout) = gate.timeout_seconds {
                let _ = writeln!(out, "timeout_seconds = {timeout}");
            }
            if let Some(shards) = gate.shards {
                let _ = writeln!(out, "shards = {shards}");
            }
            if !gate.paths.is_empty() {
                let _ = writeln!(out, "paths = {}", format_string_array(&gate.paths));
            }
            if !gate.tool.is_empty() {
                let _ = writeln!(out, "tool = {}", escape_toml_string(&gate.tool));
            }
            if !gate.depends_on.is_empty() {
                let _ = writeln!(
                    out,
                    "depends_on = {}",
                    format_string_array(&gate.depends_on)
                );
            }
        }
    }

    fn write_ceilings_toml(&self, out: &mut String) {
        let has_top = self.ceilings.tier0_seconds.is_some()
            || self.ceilings.tier1_seconds.is_some()
            || self.ceilings.tier2_seconds.is_some()
            || self.ceilings.decision_points.is_some()
            || self.ceilings.architecture_parts.is_some();
        if has_top {
            let _ = writeln!(out, "\n[ceilings]");
            if let Some(v) = self.ceilings.tier0_seconds {
                let _ = writeln!(out, "tier0_seconds = {}", format_float(v));
            }
            if let Some(v) = self.ceilings.tier1_seconds {
                let _ = writeln!(out, "tier1_seconds = {}", format_float(v));
            }
            if let Some(v) = self.ceilings.tier2_seconds {
                let _ = writeln!(out, "tier2_seconds = {}", format_float(v));
            }
            if let Some(v) = self.ceilings.decision_points {
                let _ = writeln!(out, "decision_points = {v}");
            }
            if let Some(v) = self.ceilings.architecture_parts {
                let _ = writeln!(out, "architecture_parts = {v}");
            }
        }
        if !self.ceilings.per_gate.is_empty() {
            let _ = writeln!(out, "\n[ceilings.per_gate]");
            for (k, v) in &self.ceilings.per_gate {
                let _ = writeln!(out, "{} = {}", format_toml_key(k), format_float(*v));
            }
        }
        if !self.ceilings.thresholds.is_empty() {
            let _ = writeln!(out, "\n[ceilings.thresholds]");
            for (k, v) in &self.ceilings.thresholds {
                let _ = writeln!(out, "{} = {}", format_toml_key(k), format_float(*v));
            }
        }
    }

    fn write_guards_toml(&self, out: &mut String) {
        for guard in &self.guards {
            let _ = writeln!(out, "\n[[guard]]");
            let _ = writeln!(out, "name = {}", escape_toml_string(&guard.name));
            if !guard.reason.is_empty() {
                let _ = writeln!(out, "reason = {}", escape_toml_string(&guard.reason));
            }
            let _ = writeln!(out, "mode = {}", escape_toml_string(&guard.mode));
            let _ = writeln!(out, "paths = {}", format_string_array(&guard.paths));
        }
    }

    fn write_suites_formal_opt_ins_toml(&self, out: &mut String) {
        for suite in &self.suites {
            let _ = writeln!(out, "\n[[suite]]");
            let _ = writeln!(out, "name = {}", escape_toml_string(&suite.name));
            let _ = writeln!(out, "tier = {}", escape_toml_string(&suite.tier));
            let _ = writeln!(out, "command = {}", escape_toml_string(&suite.command));
            let _ = writeln!(out, "off_ci = {}", suite.off_ci);
            let _ = writeln!(out, "paths = {}", format_string_array(&suite.paths));
            if let Some(ref gate) = suite.gate {
                let _ = writeln!(out, "gate = {}", escape_toml_string(gate));
            }
            if let Some(ref run_files) = suite.run_files {
                let _ = writeln!(out, "run_files = {}", escape_toml_string(run_files));
            }
        }
        for formal in &self.formal {
            let _ = writeln!(out, "\n[[formal]]");
            let _ = writeln!(out, "name = {}", escape_toml_string(&formal.name));
            let _ = writeln!(out, "tool = {}", escape_toml_string(&formal.tool));
            let _ = writeln!(out, "spec = {}", escape_toml_string(&formal.spec));
            let _ = writeln!(out, "command = {}", escape_toml_string(&formal.command));
            if !formal.mirrors.is_empty() {
                let _ = writeln!(out, "mirrors = {}", format_string_array(&formal.mirrors));
            }
            if let Some(ref synced) = formal.synced {
                let _ = writeln!(out, "synced = {}", escape_toml_string(synced));
            }
        }
        if !self.ci.is_empty() {
            let _ = writeln!(out, "\n[ci]");
            let _ = (!self.ci.runner.is_empty())
                .then(|| writeln!(out, "runner = {}", escape_toml_string(&self.ci.runner)));
            let _ = self
                .ci
                .shards
                .map(|shards| writeln!(out, "shards = {shards}"));
            let _ = self
                .ci
                .workflow
                .as_ref()
                .map(|wf| writeln!(out, "workflow = {}", escape_toml_string(wf)));
            let _ = self
                .ci
                .timeout_minutes
                .map(|tm| writeln!(out, "timeout_minutes = {tm}"));
        }
        if !self.opt_ins.is_empty() {
            let _ = writeln!(out, "\n[opt_ins]");
            for (k, v) in &self.opt_ins {
                let _ = writeln!(out, "{} = {v}", format_toml_key(k));
            }
        }
        if !self.companions.is_empty() {
            let _ = writeln!(out, "\n[companions]");
            for (k, v) in &self.companions {
                let _ = writeln!(out, "{} = {}", format_toml_key(k), format_toml_value(v));
            }
        }
        if self.review_attestation.required
            || self.review_attestation.pubkey_path.is_some()
            || self.review_attestation.attestation_dir.is_some()
        {
            let _ = writeln!(out, "\n[review_attestation]");
            let _ = writeln!(out, "required = {}", self.review_attestation.required);
            if let Some(ref pk) = self.review_attestation.pubkey_path {
                let _ = writeln!(out, "pubkey_path = {}", escape_toml_string(pk));
            }
            if let Some(ref dir) = self.review_attestation.attestation_dir {
                let _ = writeln!(out, "attestation_dir = {}", escape_toml_string(dir));
            }
        }
    }

    #[must_use]
    pub fn render_binding_md(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "# Binding");
        let _ = writeln!(
            out,
            "\nRead-only view generated from `ratchet.toml` (schema v{}).",
            self.project.schema_version
        );
        let _ = writeln!(out, "\n## Project\n");
        let _ = writeln!(out, "- Name: `{}`", self.project.name);
        let _ = writeln!(out, "- Ratchet version: `{}`", self.project.ratchet_version);
        let _ = writeln!(out, "- Default branch: `{}`", self.project.default_branch);
        let _ = writeln!(out, "- Lifecycle: `{}`", self.project.lifecycle);
        let _ = writeln!(out, "- Merge policy: `{}`", self.project.merge);
        let app_types = if self.project.application_types.is_empty() {
            String::from("none")
        } else {
            self.project
                .application_types
                .iter()
                .map(|t| format!("`{t}`"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let _ = writeln!(out, "- Application types: {app_types}");

        if !self.architecture.parts.is_empty() {
            let _ = writeln!(out, "\n## Architecture\n");
            let _ = writeln!(out, "| Part | Layer | Paths | May depend on |");
            let _ = writeln!(out, "| --- | --- | --- | --- |");
            for part in &self.architecture.parts {
                let paths = part
                    .paths
                    .iter()
                    .map(|p| format!("`{p}`"))
                    .collect::<Vec<_>>()
                    .join(", ");
                let deps = if part.depends_on.is_empty() {
                    String::from("nothing")
                } else {
                    part.depends_on.join(", ")
                };
                let _ = writeln!(
                    out,
                    "| {} | {} | {} | {} |",
                    part.name, part.layer, paths, deps
                );
            }
        }

        let _ = writeln!(out, "\n## Gates\n");
        let _ = writeln!(out, "| Gate | Question | Tier | Tool | Command |");
        let _ = writeln!(out, "| --- | --- | --- | --- | --- |");
        for gate in &self.gates {
            let _ = writeln!(
                out,
                "| `{}` | {} | {} | {} | `{}` |",
                gate.name, gate.question, gate.tier, gate.tool, gate.command
            );
        }

        self.render_binding_tables(&mut out);
        out
    }

    fn render_binding_tables(&self, out: &mut String) {
        if !self.guards.is_empty() {
            let _ = writeln!(out, "\n## Guards\n");
            let _ = writeln!(out, "| Guard | Mode | Paths | Reason |");
            let _ = writeln!(out, "| --- | --- | --- | --- |");
            for guard in &self.guards {
                let paths = guard
                    .paths
                    .iter()
                    .map(|p| format!("`{p}`"))
                    .collect::<Vec<_>>()
                    .join(", ");
                let _ = writeln!(
                    out,
                    "| `{}` | `{}` | {} | {} |",
                    guard.name, guard.mode, paths, guard.reason
                );
            }
        }

        if !self.ceilings.per_gate.is_empty() || !self.ceilings.thresholds.is_empty() {
            let _ = writeln!(out, "\n## Ceilings and Thresholds\n");
            for (k, v) in &self.ceilings.per_gate {
                let _ = writeln!(out, "- Ceiling `{k}`: {}s", format_float(*v));
            }
            for (k, v) in &self.ceilings.thresholds {
                let _ = writeln!(out, "- Threshold `{k}`: {}", format_float(*v));
            }
        }

        if !self.suites.is_empty() {
            let _ = writeln!(out, "\n## Suites\n");
            let _ = writeln!(out, "| Suite | Tier | Off-CI | Command |");
            let _ = writeln!(out, "| --- | --- | --- | --- |");
            for suite in &self.suites {
                let _ = writeln!(
                    out,
                    "| `{}` | {} | {} | `{}` |",
                    suite.name, suite.tier, suite.off_ci, suite.command
                );
            }
        }

        if !self.formal.is_empty() {
            let _ = writeln!(out, "\n## Formal Verification\n");
            for formal in &self.formal {
                let _ = writeln!(
                    out,
                    "- `{}` ({}): `{}` -> `{}`",
                    formal.name, formal.tool, formal.spec, formal.command
                );
            }
        }
    }
}

#[must_use]
pub fn glob_matches(pattern: &str, path: &str) -> bool {
    let pattern_parts: Vec<&str> = pattern.split('/').filter(|s| !s.is_empty()).collect();
    let target_parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    match_segments(&pattern_parts, &target_parts)
}

fn match_segments(pat: &[&str], path: &[&str]) -> bool {
    match (pat.first(), path.first()) {
        (None, None) => true,
        (Some(&"**"), _) => {
            match_segments(&pat[1..], path) || (!path.is_empty() && match_segments(pat, &path[1..]))
        }
        (Some(p), Some(s)) => segment_matches(p, s) && match_segments(&pat[1..], &path[1..]),
        _ => false,
    }
}

fn segment_matches(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let mut dp = vec![vec![false; t.len() + 1]; p.len() + 1];
    dp[0][0] = true;
    for i in 1..=p.len() {
        if p[i - 1] == '*' {
            dp[i][0] = dp[i - 1][0];
        }
        for j in 1..=t.len() {
            dp[i][j] = match p[i - 1] {
                '*' => dp[i - 1][j] || dp[i][j - 1],
                '?' => dp[i - 1][j - 1],
                ch => ch == t[j - 1] && dp[i - 1][j - 1],
            };
        }
    }
    dp[p.len()][t.len()]
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{RatchetConfig, glob_matches};

    const FULL_TOML: &str = r#"
[project]
name = "morpheus"
ratchet_version = "0.28.1"
schema_version = 1
application_types = ["service", "web-ui", "cli"]
lifecycle = "deployed"
merge = "agent"
default_branch = "main"

[architecture]
layers = ["domain", "adapters"]

[[architecture.part]]
name = "domain"
paths = ["src/domain/**"]
depends_on = []
layer = "domain"

[[architecture.part]]
name = "api"
paths = ["src/api/**"]
depends_on = ["domain"]
layer = "adapters"

[[gate]]
name = "lint"
question = "lint and format"
tier = "0"
command = "echo lint"
timeout_seconds = 30
paths = ["src/**"]
tool = "linter"

[[gate]]
name = "test"
question = "unit tests"
tier = "1"
command = "echo test"
shards = 4
tool = "runner"

[ceilings]
tier0_seconds = 60.0
tier1_seconds = 180.0
tier2_seconds = 600.0
decision_points = 100
architecture_parts = 4

[ceilings.per_gate]
lint = 30.0
test = 120.0

[ceilings.thresholds]
"coverage.core" = 100.0

[[guard]]
name = "harness"
reason = "Protects hooks"
mode = "deny"
paths = [".claude/**"]

[[guard]]
name = "records"
reason = "Append only ADRs"
mode = "additive"
paths = ["docs/adr/**"]

[[suite]]
name = "unit"
tier = "1"
command = "echo unit"
off_ci = false
paths = ["tests/**"]

[[formal]]
name = "state-machine"
tool = "checker"
spec = "formal/model.spec"
command = "echo formal"

[opt_ins]
mutation_changed = true

[companions]
pstack = { enabled = true, mode = "auto" }
"#;

    #[test]
    fn parses_round_trips_and_renders_full_config() {
        let parsed = RatchetConfig::parse(FULL_TOML);
        assert!(parsed.is_ok());
        let cfg = parsed.unwrap_or_default();
        assert_eq!(cfg.project.name, "morpheus");
        assert_eq!(cfg.gates.len(), 2);
        assert_eq!(cfg.guards.len(), 2);
        assert_eq!(cfg.suites.len(), 1);
        assert_eq!(cfg.formal.len(), 1);
        assert_eq!(cfg.opt_ins.get("mutation_changed"), Some(&true));
        assert!(cfg.companions.contains_key("pstack"));

        let rendered_toml = cfg.to_toml();
        let reparsed = RatchetConfig::parse(&rendered_toml);
        assert_eq!(reparsed, Ok(cfg.clone()));

        let mut req_only = cfg.clone();
        req_only.review_attestation = super::ReviewAttestationConfig {
            required: true,
            pubkey_path: None,
            attestation_dir: None,
        };
        let req_toml = req_only.to_toml();
        assert!(req_toml.contains("required = true"));
        assert!(!req_toml.contains("pubkey_path ="));
        assert!(!req_toml.contains("attestation_dir ="));

        let md = cfg.render_binding_md();
        assert!(md.contains("# Binding"));
        assert!(md.contains("`morpheus`"));
        assert!(md.contains("| domain | domain |"));
        assert!(md.contains("| `lint` |"));
        assert!(md.contains("| `harness` | `deny` |"));
        assert!(md.contains("Threshold `coverage.core`: 100.0"));
        assert!(md.contains("| `unit` | 1 | false |"));
        assert!(md.contains("`state-machine` (checker)"));
    }

    #[test]
    fn parses_minimal_config_with_version_alias_and_empty_sections() {
        let bare = r#"
[project]
name = "bare"
version = "0.28.0"
schema_version = 1

[architecture]
layers = ["core"]
"#;
        let bare_cfg = RatchetConfig::parse(bare).unwrap_or_default();
        assert_eq!(bare_cfg.project.ratchet_version, "0.28.0");
        assert!(
            bare_cfg
                .render_binding_md()
                .contains("- Application types: none")
        );

        let minimal = r#"
[project]
name = "mini"
version = "0.28.0"
schema_version = 1

[architecture]
layers = ["core"]

[[architecture.part]]
name = "core"
paths = ["src/**"]

[[gate]]
name = "g1"
command = "true"

[ceilings]
decision_points = 50

[[guard]]
name = "gr1"
paths = ["a"]

[[suite]]
name = "s1"
command = "true"
"#;
        let cfg = RatchetConfig::parse(minimal).unwrap_or_default();
        assert_eq!(cfg.project.ratchet_version, "0.28.0");
        assert_eq!(cfg.project.lifecycle, "draft");
        assert_eq!(cfg.project.merge, "agent");
        assert!(cfg.to_toml().contains("name = \"mini\""));
        let md = cfg.render_binding_md();
        assert!(md.contains("- Application types: none"));

        let with_att = r#"
[project]
name = "att"
schema_version = 1

[review_attestation]
required = true
pubkey_path = "/tmp/reviewer.pub"
attestation_dir = "/tmp/attestations"
"#;
        let att_cfg = RatchetConfig::parse(with_att).unwrap_or_default();
        assert!(att_cfg.review_attestation.required);
        let serialized = att_cfg.to_toml();
        assert!(serialized.contains("[review_attestation]"));
        assert!(serialized.contains("pubkey_path = \"/tmp/reviewer.pub\""));
        assert!(serialized.contains("attestation_dir = \"/tmp/attestations\""));
        assert_eq!(RatchetConfig::parse(&serialized).ok(), Some(att_cfg));

        let optional_att = RatchetConfig::parse(
            "[project]\nname = \"opt\"\nschema_version = 1\n[review_attestation]\npubkey_path = \"/p\"\n",
        )
        .unwrap_or_default();
        assert!(!optional_att.review_attestation.required);
        assert_eq!(
            optional_att.review_attestation.pubkey_path.as_deref(),
            Some("/p")
        );
    }

    #[test]
    fn rejects_invalid_schema_and_types() {
        let bad_cases = [
            "unknown_top = 1\n[project]\nname = \"a\"\nschema_version = 1\n",
            "[project]\nname = \"a\"\n",
            "project = 1\n",
            "[ceilings]\ntier0_seconds = -1\n",
            "[project]\nname = \"\"\nschema_version = 2\nlifecycle = \"bad\"\nmerge = \"bad\"\n",
            "[project]\nname = 1\nschema_version = \"x\"\napplication_types = 1\n",
            "architecture = 1\n[project]\nname = \"a\"\nschema_version = 1\n",
            "[project]\nname = \"a\"\nschema_version = 1\n[architecture]\npart = 1\n",
            "[project]\nname = \"a\"\nschema_version = 1\n[architecture]\npart = [1]\n",
            "[project]\nname = \"a\"\nschema_version = 1\n[[architecture.part]]\nname = \"\"\n[[architecture.part]]\nname = \"p\"\ndepends_on = [\"p\"]\n[[architecture.part]]\nname = \"p\"\n",
            "gate = 1\n[project]\nname = \"a\"\nschema_version = 1\n",
            "gate = [1]\n[project]\nname = \"a\"\nschema_version = 1\n",
            "[project]\nname = \"a\"\nschema_version = 1\n[[gate]]\nname = \"\"\ntier = \"9\"\ncommand = \"\"\n[[gate]]\nname = \"g\"\ntier = \"0\"\ncommand = \"true\"\n[[gate]]\nname = \"g\"\ntier = \"0\"\ncommand = \"true\"\n",
            "ceilings = 1\n[project]\nname = \"a\"\nschema_version = 1\n",
            "[project]\nname = \"a\"\nschema_version = 1\n[ceilings]\ntier0_seconds = \"x\"\nper_gate = 1\n[ceilings.thresholds]\na = \"x\"\n",
            "[project]\nname = \"a\"\nschema_version = 1\n[ceilings.per_gate]\na = -1.0\n[ceilings.thresholds]\nb = -2.0\n",
            "guard = 1\n[project]\nname = \"a\"\nschema_version = 1\n",
            "guard = [1]\n[project]\nname = \"a\"\nschema_version = 1\n",
            "[project]\nname = \"a\"\nschema_version = 1\n[[guard]]\nname = \"\"\nmode = \"bad\"\n[[guard]]\nname = \"g\"\nmode = \"deny\"\n[[guard]]\nname = \"g\"\nmode = \"deny\"\n",
            "suite = 1\n[project]\nname = \"a\"\nschema_version = 1\n",
            "suite = [1]\n[project]\nname = \"a\"\nschema_version = 1\n",
            "[project]\nname = \"a\"\nschema_version = 1\n[[suite]]\nname = \"\"\ntier = \"9\"\noff_ci = \"no\"\n[[suite]]\nname = \"s\"\ntier = \"1\"\n[[suite]]\nname = \"s\"\ntier = \"1\"\n",
            "formal = 1\n[project]\nname = \"a\"\nschema_version = 1\n",
            "formal = [1]\n[project]\nname = \"a\"\nschema_version = 1\n",
            "[project]\nname = \"a\"\nschema_version = 1\n[[formal]]\nname = \"\"\n[[formal]]\nname = \"f\"\n[[formal]]\nname = \"f\"\n",
            "opt_ins = 1\n[project]\nname = \"a\"\nschema_version = 1\n",
            "[project]\nname = \"a\"\nschema_version = 1\n[opt_ins]\nx = 1\n",
            "companions = 1\n[project]\nname = \"a\"\nschema_version = 1\n",
            "review_attestation = 1\n[project]\nname = \"a\"\nschema_version = 1\n",
            "[project]\nname = \"a\"\nschema_version = 1\n[review_attestation]\nrequired = \"yes\"\n",
            "bad = [\n",
        ];
        for src in bad_cases {
            let err = RatchetConfig::parse(src).err();
            assert!(err.is_some(), "expected error for: {src}");
            let rendered = err.map_or_default(|e| e.to_string());
            assert_ne!(rendered, "");
        }
        let missing = RatchetConfig::load(&PathBuf::from("/nonexistent/ratchet.toml"));
        assert!(missing.is_err());
        let missing_msg = missing.err().map_or_default(|e| e.to_string());
        assert!(missing_msg.contains("I/O error"));
    }

    #[test]
    fn glob_matcher_handles_wildcards_and_double_stars() {
        assert!(glob_matches("src/**", "src/a/b/c.rs"));
        assert!(glob_matches("src/**", "src"));
        assert!(glob_matches("src/*.rs", "src/lib.rs"));
        assert!(!glob_matches("src/*.rs", "src/sub/lib.rs"));
        assert!(glob_matches("a/?/c", "a/x/c"));
        assert!(!glob_matches("a/?/c", "a/xy/c"));
        assert!(glob_matches("docs/adr/**", "docs/adr/0001.md"));
        assert!(!glob_matches("docs/adr/**", "src/main.rs"));
    }

    #[test]
    fn parses_optional_gate_resource_lock() {
        let src = "[project]\nname = \"lk\"\nschema_version = 1\n[[gate]]\nname = \"c\"\ntier = \"0\"\ncommand = \"cargo check\"\nresource_lock = \"cargo\"\n[[gate]]\nname = \"b\"\ntier = \"0\"\ncommand = \"echo ok\"\ndepends_on = [\"c\"]\n";
        let cfg = RatchetConfig::parse(src);
        assert!(cfg.as_ref().is_ok_and(|c| {
            c.gates.len() == 2
                && c.gates[0].resource_lock.as_deref() == Some("cargo")
                && c.gates[1].resource_lock.is_none()
                && c.gates[1].depends_on == vec![String::from("c")]
        }));
        let parsed = cfg.ok();
        assert!(parsed.is_some());
        assert!(
            parsed
                .as_ref()
                .is_some_and(|p| p.to_toml().contains("depends_on = [\"c\"]"))
        );
        let self_dep = "[project]\nname = \"x\"\nschema_version = 1\n[[gate]]\nname = \"a\"\ntier = \"0\"\ncommand = \"true\"\ndepends_on = [\"a\"]\n";
        assert!(RatchetConfig::parse(self_dep).is_err());
        let unknown_dep = "[project]\nname = \"x\"\nschema_version = 1\n[[gate]]\nname = \"a\"\ntier = \"0\"\ncommand = \"true\"\ndepends_on = [\"missing\"]\n";
        assert!(RatchetConfig::parse(unknown_dep).is_err());

        let extended = "[project]\nname = \"e\"\nschema_version = 1\n[[suite]]\nname = \"unit\"\ntier = \"1\"\ncommand = \"cargo test\"\npaths = [\"tests/**\"]\ngate = \"unit\"\nrun_files = \"cargo test --test\"\n[[formal]]\nname = \"fsm\"\ntool = \"tlc\"\nspec = \"formal/m.tla\"\ncommand = \"just formal\"\nmirrors = [\"src/state.rs\"]\nsynced = \"abc123\"\n[ci]\nrunner = \"ubuntu-latest\"\nshards = 4\nworkflow = \".github/workflows/ci.yml\"\ntimeout_minutes = 20\n[thresholds]\ncoverage = 100.0\n[thresholds.branch]\nmin = 95.0\n";
        let ext_cfg = RatchetConfig::parse(extended);
        assert!(ext_cfg.is_ok());
        let rendered = ext_cfg.as_ref().map_or_default(RatchetConfig::to_toml);
        assert!(rendered.contains("gate = \"unit\""));
        assert!(rendered.contains("run_files = \"cargo test --test\""));
        assert!(rendered.contains("mirrors = [\"src/state.rs\"]"));
        assert!(rendered.contains("synced = \"abc123\""));
        assert!(rendered.contains("[ci]"));
        assert!(rendered.contains("shards = 4"));
        assert!(rendered.contains("timeout_minutes = 20"));
        assert!(rendered.contains("coverage = 100.0"));
        assert!(rendered.contains("\"branch.min\" = 95.0"));
        assert_eq!(RatchetConfig::parse(&rendered), ext_cfg);

        for bad in [
            "ci = 1\n[project]\nname = \"a\"\nschema_version = 1\n",
            "thresholds = 1\n[project]\nname = \"a\"\nschema_version = 1\n",
            "[project]\nname = \"a\"\nschema_version = 1\n[thresholds]\nx = \"bad\"\n",
            "[project]\nname = \"a\"\nschema_version = 1\n[thresholds.sub]\nx = \"bad\"\n",
        ] {
            assert!(RatchetConfig::parse(bad).is_err(), "expected err for {bad}");
        }
    }
}
