use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::{self, Write as _};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::crypto::sha256_hex;
use crate::dst::{
    DstOptions, ReachSiteSpec, TargetDstOptions, TraceStep, run_dst_suite, run_target_dst_campaign,
};
use crate::git::git_dirs;
use crate::json::{JsonValue, parse_json};
use crate::runner::{CommandExecutor, CommandOutput};
use crate::toml::{TomlValue, parse_toml};

pub const MANIFEST_PATH: &str = "formal/manifest.toml";
pub const MODEL_BITES_PATH: &str = "formal/model-bites.toml";
pub const CACHE_PATH: &str = ".ratchet/formal-cache.json";
pub const COMMON_CACHE_REL: &str = "ratchet/formal-cache.json";
pub const CACHE_VERSION: u64 = 2;
pub const DEFAULT_FORMAL_SEED: &str = "20261202";

const DEFAULT_LEAN_AXIOMS: [&str; 3] = ["propext", "Quot.sound", "Classical.choice"];
const PINNED_TLA_LINUX_X64_SHA256: &str =
    "89fb6d988160e40b8c14f45bf05f1502bdb145e4c446b86278a8262130dbe7b3";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormalError {
    InvalidBackend(String),
    AlreadyExists(String),
    InvalidManifest(String),
    InvalidSpec(String),
    InvalidExpr(String),
    InvalidTrace(String),
    Io(String),
}

impl fmt::Display for FormalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidBackend(name) => write!(f, "unknown formal backend '{name}'"),
            Self::AlreadyExists(path) => {
                write!(f, "{path} already exists (use --force to overwrite)")
            }
            Self::InvalidManifest(msg) => write!(f, "invalid formal manifest: {msg}"),
            Self::InvalidSpec(msg) => write!(f, "invalid formal spec: {msg}"),
            Self::InvalidExpr(msg) => write!(f, "invalid expression: {msg}"),
            Self::InvalidTrace(msg) => write!(f, "invalid counterexample trace: {msg}"),
            Self::Io(msg) => write!(f, "formal I/O error: {msg}"),
        }
    }
}

impl std::error::Error for FormalError {}

impl From<std::io::Error> for FormalError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err.to_string())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnknownReason {
    NoTrials,
    AllRejected,
    EmptyProperties,
    IncompleteSpace,
    DriftedReplay,
    DriftedMirrors,
    MissingCaller,
    ForbiddenAxiom,
    UnverifiedModel,
}

impl UnknownReason {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NoTrials => "no_trials",
            Self::AllRejected => "all_rejected",
            Self::EmptyProperties => "empty_properties",
            Self::IncompleteSpace => "incomplete_space",
            Self::DriftedReplay => "drifted_replay",
            Self::DriftedMirrors => "drifted_mirrors",
            Self::MissingCaller => "missing_caller",
            Self::ForbiddenAxiom => "forbidden_axiom",
            Self::UnverifiedModel => "unverified_model",
        }
    }

    #[must_use]
    pub fn from_tag(raw: &str) -> Option<Self> {
        match raw {
            "no_trials" => Some(Self::NoTrials),
            "all_rejected" => Some(Self::AllRejected),
            "empty_properties" => Some(Self::EmptyProperties),
            "incomplete_space" => Some(Self::IncompleteSpace),
            "drifted_replay" => Some(Self::DriftedReplay),
            "drifted_mirrors" => Some(Self::DriftedMirrors),
            "missing_caller" => Some(Self::MissingCaller),
            "forbidden_axiom" => Some(Self::ForbiddenAxiom),
            "unverified_model" => Some(Self::UnverifiedModel),
            _ => None,
        }
    }
}

impl fmt::Display for UnknownReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProofVerdict {
    Proved {
        states: u64,
        depth: u64,
        detail: String,
    },
    Bounded {
        states: u64,
        depth: u64,
        reason: String,
    },
    Sampled {
        accepted: u64,
        rejected: u64,
        masked_bits: u64,
    },
    Violated {
        invariant: String,
        detail: String,
        witness: String,
    },
    Unknown {
        reason: UnknownReason,
        detail: String,
    },
}

impl ProofVerdict {
    #[must_use]
    pub const fn status_str(&self) -> &'static str {
        match self {
            Self::Proved { .. } => "proved",
            Self::Bounded { .. } => "bounded",
            Self::Sampled { .. } => "sampled",
            Self::Violated { .. } => "violated",
            Self::Unknown { .. } => "unknown",
        }
    }

    #[must_use]
    pub const fn is_admissible(&self, allow_bounded: bool) -> bool {
        match self {
            Self::Proved { .. } => true,
            Self::Bounded { .. } => allow_bounded,
            Self::Sampled { .. } | Self::Violated { .. } | Self::Unknown { .. } => false,
        }
    }

    #[must_use]
    pub const fn is_admissible_with_sampling(&self, allow_bounded: bool) -> bool {
        match self {
            Self::Proved { .. } => true,
            Self::Bounded { .. } => allow_bounded,
            Self::Sampled { accepted, .. } => *accepted > 0,
            Self::Violated { .. } | Self::Unknown { .. } => false,
        }
    }

    #[must_use]
    pub fn meet(self, other: Self) -> Self {
        match (self, other) {
            (v @ Self::Violated { .. }, _) | (_, v @ Self::Violated { .. }) => v,
            (u @ Self::Unknown { .. }, _) | (_, u @ Self::Unknown { .. }) => u,
            (
                Self::Sampled {
                    accepted: a1,
                    rejected: r1,
                    masked_bits: m1,
                },
                Self::Sampled {
                    accepted: a2,
                    rejected: r2,
                    masked_bits: m2,
                },
            ) => Self::Sampled {
                accepted: a1.saturating_add(a2),
                rejected: r1.saturating_add(r2),
                masked_bits: m1.saturating_add(m2),
            },
            (s @ Self::Sampled { .. }, _) | (_, s @ Self::Sampled { .. }) => s,
            (
                Self::Bounded {
                    states: s1,
                    depth: d1,
                    reason,
                },
                Self::Bounded {
                    states: s2,
                    depth: d2,
                    ..
                },
            ) => Self::Bounded {
                states: s1.saturating_add(s2),
                depth: d1.max(d2),
                reason,
            },
            (b @ Self::Bounded { .. }, _) | (_, b @ Self::Bounded { .. }) => b,
            (
                Self::Proved {
                    states: s1,
                    depth: d1,
                    detail,
                },
                Self::Proved {
                    states: s2,
                    depth: d2,
                    ..
                },
            ) => Self::Proved {
                states: s1.saturating_add(s2),
                depth: d1.max(d2),
                detail,
            },
        }
    }

    #[must_use]
    pub fn to_json_value(&self) -> JsonValue {
        match self {
            Self::Proved {
                states,
                depth,
                detail,
            } => JsonValue::Object(vec![
                (
                    String::from("status"),
                    JsonValue::Str(String::from("proved")),
                ),
                (String::from("states"), JsonValue::U64(*states)),
                (String::from("depth"), JsonValue::U64(*depth)),
                (String::from("detail"), JsonValue::Str(detail.clone())),
            ]),
            Self::Bounded {
                states,
                depth,
                reason,
            } => JsonValue::Object(vec![
                (
                    String::from("status"),
                    JsonValue::Str(String::from("bounded")),
                ),
                (String::from("states"), JsonValue::U64(*states)),
                (String::from("depth"), JsonValue::U64(*depth)),
                (String::from("reason"), JsonValue::Str(reason.clone())),
            ]),
            Self::Sampled {
                accepted,
                rejected,
                masked_bits,
            } => JsonValue::Object(vec![
                (
                    String::from("status"),
                    JsonValue::Str(String::from("sampled")),
                ),
                (String::from("accepted"), JsonValue::U64(*accepted)),
                (String::from("rejected"), JsonValue::U64(*rejected)),
                (String::from("masked_bits"), JsonValue::U64(*masked_bits)),
            ]),
            Self::Violated {
                invariant,
                detail,
                witness,
            } => JsonValue::Object(vec![
                (
                    String::from("status"),
                    JsonValue::Str(String::from("violated")),
                ),
                (String::from("invariant"), JsonValue::Str(invariant.clone())),
                (String::from("detail"), JsonValue::Str(detail.clone())),
                (String::from("witness"), JsonValue::Str(witness.clone())),
            ]),
            Self::Unknown { reason, detail } => JsonValue::Object(vec![
                (
                    String::from("status"),
                    JsonValue::Str(String::from("unknown")),
                ),
                (
                    String::from("reason"),
                    JsonValue::Str(String::from(reason.as_str())),
                ),
                (String::from("detail"), JsonValue::Str(detail.clone())),
            ]),
        }
    }

    fn from_json_value(val: &JsonValue) -> Option<Self> {
        let status = val.get("status").and_then(JsonValue::as_str)?;
        match status {
            "proved" => Some(Self::Proved {
                states: val.get("states").and_then(JsonValue::as_u64).unwrap_or(0),
                depth: val.get("depth").and_then(JsonValue::as_u64).unwrap_or(0),
                detail: val
                    .get("detail")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("")
                    .to_owned(),
            }),
            "bounded" => Some(Self::Bounded {
                states: val.get("states").and_then(JsonValue::as_u64).unwrap_or(0),
                depth: val.get("depth").and_then(JsonValue::as_u64).unwrap_or(0),
                reason: val
                    .get("reason")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("bounded")
                    .to_owned(),
            }),
            "sampled" => Some(Self::Sampled {
                accepted: val.get("accepted").and_then(JsonValue::as_u64).unwrap_or(0),
                rejected: val.get("rejected").and_then(JsonValue::as_u64).unwrap_or(0),
                masked_bits: val
                    .get("masked_bits")
                    .and_then(JsonValue::as_u64)
                    .unwrap_or(0),
            }),
            "violated" => Some(Self::Violated {
                invariant: val
                    .get("invariant")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("invariant")
                    .to_owned(),
                detail: val
                    .get("detail")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("")
                    .to_owned(),
                witness: val
                    .get("witness")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("")
                    .to_owned(),
            }),
            "unknown" => {
                let reason_tag = val.get("reason").and_then(JsonValue::as_str)?;
                let reason = UnknownReason::from_tag(reason_tag)?;
                Some(Self::Unknown {
                    reason,
                    detail: val
                        .get("detail")
                        .and_then(JsonValue::as_str)
                        .unwrap_or("")
                        .to_owned(),
                })
            }
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormalBackend {
    Tla,
    Quint,
    Lean,
    Kani,
    Aeneas,
    Bounded,
    Stateful,
    Dst,
}

impl FormalBackend {
    #[allow(clippy::missing_errors_doc)]
    pub fn parse(raw: &str) -> Result<Self, FormalError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "tla" | "state-machine-spec" | "tla-spec" | "tlc" | "tla-rs" => Ok(Self::Tla),
            "quint" | "state-machine-json" => Ok(Self::Quint),
            "lean" | "lean4" | "theorem-proof" => Ok(Self::Lean),
            "kani" | "cargo-kani" => Ok(Self::Kani),
            "aeneas" | "charon-aeneas" => Ok(Self::Aeneas),
            "bounded" | "bounded-checker" => Ok(Self::Bounded),
            "stateful" | "stateful-model" => Ok(Self::Stateful),
            "dst" | "deterministic-sim" => Ok(Self::Dst),
            other => Err(FormalError::InvalidBackend(other.to_owned())),
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Tla => "tla",
            Self::Quint => "quint",
            Self::Lean => "lean",
            Self::Kani => "kani",
            Self::Aeneas => "aeneas",
            Self::Bounded => "bounded",
            Self::Stateful => "stateful",
            Self::Dst => "dst",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FormalMeta {
    pub tla_rs_version: String,
    pub lean_version: String,
    pub aeneas_version: String,
    pub charon_toolchain: String,
    pub tla_bin: String,
    pub lean_bin: String,
    pub charon_bin: String,
    pub aeneas_bin: String,
    pub kani_cmd: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextMutation {
    pub find: String,
    pub replace: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelBite {
    pub name: String,
    pub model: String,
    pub spec: String,
    pub find: String,
    pub replace: String,
    pub expect_violation: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelEntry {
    pub name: String,
    pub backend: FormalBackend,
    pub spec: String,
    pub config: String,
    pub sources: Vec<String>,
    pub mirrors: Vec<String>,
    pub prover_cmd: String,
    pub prover_version: String,
    pub allowed_axioms: Vec<String>,
    pub differential_cmd: String,
    pub differential_pkg: String,
    pub differential_test: String,
    pub driver_cmd: String,
    pub driver_pkg: String,
    pub driver_test: String,
    pub needs_pg: bool,
    pub mode: String,
    pub max_states: usize,
    pub min_states: usize,
    pub min_states_explicit: Option<usize>,
    pub min_depth: usize,
    pub min_depth_explicit: Option<usize>,
    pub max_depth: Option<usize>,
    pub allow_bounded: bool,
    pub hazard_reachability: Vec<String>,
    pub required_actions: Vec<String>,
    pub negative_actions: Vec<String>,
    pub negative_mutation: Option<TextMutation>,
    pub theorems: Vec<String>,
    pub witness_theorems: Vec<String>,
    pub aeneas_source: Option<String>,
    pub aeneas_crate_name: String,
    pub aeneas_output: Option<String>,
    pub code_bites: Vec<String>,
    pub planted_fault_spec: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormalManifest {
    pub version: u64,
    pub meta: FormalMeta,
    pub models: Vec<ModelEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitReport {
    pub backend: String,
    pub manifest_path: String,
    pub spec_path: String,
    pub files_written: Vec<String>,
}

impl InitReport {
    #[must_use]
    pub fn to_json(&self) -> String {
        let written = self
            .files_written
            .iter()
            .map(|p| JsonValue::Str(p.clone()))
            .collect();
        JsonValue::Object(vec![
            (
                String::from("backend"),
                JsonValue::Str(self.backend.clone()),
            ),
            (
                String::from("manifest_path"),
                JsonValue::Str(self.manifest_path.clone()),
            ),
            (
                String::from("spec_path"),
                JsonValue::Str(self.spec_path.clone()),
            ),
            (String::from("files_written"), JsonValue::Array(written)),
        ])
        .to_json()
    }

    #[must_use]
    pub fn format_text(&self) -> String {
        format!(
            "initialized formal verification (backend={})\n  manifest: {}\n  spec:     {}\n",
            self.backend, self.manifest_path, self.spec_path
        )
    }
}

fn starter_spec_content(backend: FormalBackend, name: &str) -> (String, String) {
    match backend {
        FormalBackend::Lean | FormalBackend::Aeneas => (
            format!("formal/{name}.proof"),
            format!(
                "theorem {name}_preserves_bounds (n : Nat) : n <= n := by\n  exact Nat.le_refl n\n"
            ),
        ),
        FormalBackend::Kani => (
            format!("symbolic/src/{name}.rs"),
            format!(
                "#[cfg(kani)]\n#[kani::proof]\nfn verify_{name}() {{\n    let x: u8 = kani::any();\n    assert!(x <= u8::MAX);\n    kani::cover!(x == 0, \"zero reachable\");\n}}\n"
            ),
        ),
        FormalBackend::Dst => (
            format!("formal/{name}.toml"),
            String::from("scenario = \"all\"\nseeds = 16\ninject_bug = false\n"),
        ),
        FormalBackend::Tla
        | FormalBackend::Quint
        | FormalBackend::Bounded
        | FormalBackend::Stateful => (
            format!("formal/{name}.toml"),
            String::from(
                "max_states = 2000\n\n\
                 [init]\n\
                 locked = false\n\
                 count = 0\n\n\
                 [[action]]\n\
                 name = \"acquire\"\n\
                 guard = \"locked == false && count < 3\"\n\
                 updates = [\"locked = true\", \"count = count + 1\"]\n\n\
                 [[action]]\n\
                 name = \"release\"\n\
                 guard = \"locked == true\"\n\
                 updates = [\"locked = false\"]\n\n\
                 [[invariant]]\n\
                 name = \"bounded_count\"\n\
                 expr = \"count <= 3\"\n",
            ),
        ),
    }
}

#[allow(clippy::missing_errors_doc)]
pub fn init_formal(
    root: &Path,
    backend_raw: &str,
    model_name: &str,
    force: bool,
) -> Result<InitReport, FormalError> {
    let backend = FormalBackend::parse(backend_raw)?;
    let name = model_name.trim();
    if name.is_empty() {
        return Err(FormalError::InvalidManifest(String::from(
            "model name must not be empty",
        )));
    }
    let manifest_rel = String::from(MANIFEST_PATH);
    let (spec_rel, spec_body) = starter_spec_content(backend, name);
    let manifest_file = root.join(&manifest_rel);
    let spec_file = root.join(&spec_rel);
    if !force && manifest_file.exists() {
        return Err(FormalError::AlreadyExists(manifest_rel));
    }
    if !force && spec_file.exists() {
        return Err(FormalError::AlreadyExists(spec_rel));
    }
    let parent = manifest_file.parent().unwrap_or(root);
    fs::create_dir_all(parent).map_err(FormalError::from)?;
    let spec_parent = spec_file.parent().unwrap_or(root);
    fs::create_dir_all(spec_parent).map_err(FormalError::from)?;
    let manifest_body = format!(
        "version = 1\n\n\
         [[model]]\n\
         name = \"{name}\"\n\
         backend = \"{}\"\n\
         spec = \"{spec_rel}\"\n\
         mirrors = []\n\
         prover_version = \"builtin-1\"\n\
         min_states = 1\n\
         max_states = 2000\n",
        backend.as_str()
    );
    fs::write(&manifest_file, manifest_body).map_err(FormalError::from)?;
    fs::write(&spec_file, spec_body).map_err(FormalError::from)?;
    Ok(InitReport {
        backend: String::from(backend.as_str()),
        manifest_path: manifest_rel.clone(),
        spec_path: spec_rel.clone(),
        files_written: vec![manifest_rel, spec_rel],
    })
}

fn toml_string_list(
    table: &BTreeMap<String, TomlValue>,
    key: &str,
) -> Result<Vec<String>, FormalError> {
    let Some(val) = table.get(key) else {
        return Ok(Vec::new());
    };
    let Some(arr) = val.as_array() else {
        return Err(FormalError::InvalidManifest(format!(
            "'{key}' must be an array of strings"
        )));
    };
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(s) = item.as_str() else {
            return Err(FormalError::InvalidManifest(format!(
                "'{key}' entries must be strings"
            )));
        };
        out.push(s.to_owned());
    }
    Ok(out)
}

fn toml_opt_str(table: &BTreeMap<String, TomlValue>, key: &str, default: &str) -> String {
    table
        .get(key)
        .and_then(TomlValue::as_str)
        .map_or_else(|| default.to_owned(), str::to_owned)
}

fn toml_explicit_usize(table: &BTreeMap<String, TomlValue>, key: &str) -> Option<usize> {
    table
        .get(key)
        .and_then(TomlValue::as_i64)
        .and_then(|v| usize::try_from(v).ok())
}

fn toml_opt_usize(table: &BTreeMap<String, TomlValue>, key: &str, default: usize) -> usize {
    toml_explicit_usize(table, key).unwrap_or(default)
}

fn parse_meta_table(parsed: &BTreeMap<String, TomlValue>) -> FormalMeta {
    let Some(tbl) = parsed.get("meta").and_then(TomlValue::as_table) else {
        return FormalMeta::default();
    };
    FormalMeta {
        tla_rs_version: toml_opt_str(tbl, "tla_rs_version", "v0.24.11"),
        lean_version: toml_opt_str(tbl, "lean_version", "v4.36.0"),
        aeneas_version: toml_opt_str(tbl, "aeneas_version", "nightly-2026.12.22-6aaefc2"),
        charon_toolchain: toml_opt_str(tbl, "charon_toolchain", "nightly-2026-11-25"),
        tla_bin: toml_opt_str(tbl, "tla_bin", ""),
        lean_bin: toml_opt_str(tbl, "lean_bin", ""),
        charon_bin: toml_opt_str(tbl, "charon_bin", ""),
        aeneas_bin: toml_opt_str(tbl, "aeneas_bin", ""),
        kani_cmd: toml_opt_str(tbl, "kani_cmd", ""),
    }
}

fn extract_pair_from_table(
    sub: &BTreeMap<String, TomlValue>,
    primary_a: &str,
    fallback_a: &str,
    primary_b: &str,
    fallback_b: &str,
) -> (String, String) {
    let first = sub.get(primary_a).or_else(|| sub.get(fallback_a));
    let second = sub.get(primary_b).or_else(|| sub.get(fallback_b));
    (
        first.and_then(TomlValue::as_str).unwrap_or("").to_owned(),
        second.and_then(TomlValue::as_str).unwrap_or("").to_owned(),
    )
}

fn parse_text_mutation(
    table: &BTreeMap<String, TomlValue>,
    key: &str,
) -> Result<Option<TextMutation>, FormalError> {
    let Some(val) = table.get(key) else {
        return Ok(None);
    };
    let Some(sub) = val.as_table() else {
        return Err(FormalError::InvalidManifest(format!(
            "'{key}' must be an inline table with 'find' and 'replace'"
        )));
    };
    let (find, replace) = extract_pair_from_table(sub, "find", "old", "replace", "new");
    Ok(Some(TextMutation { find, replace }))
}

fn parse_model_entry(
    tbl: &BTreeMap<String, TomlValue>,
    implicit_backend: Option<FormalBackend>,
) -> Result<ModelEntry, FormalError> {
    let name = toml_opt_str(tbl, "name", "");
    if name.trim().is_empty() {
        return Err(FormalError::InvalidManifest(String::from(
            "model entry missing non-empty 'name'",
        )));
    }
    let backend = if let Some(b) = implicit_backend {
        let override_raw = toml_opt_str(tbl, "backend", "");
        if override_raw.is_empty() {
            b
        } else {
            FormalBackend::parse(&override_raw)?
        }
    } else {
        FormalBackend::parse(&toml_opt_str(tbl, "backend", ""))?
    };
    let sources = toml_string_list(tbl, "sources")?;
    let aeneas_source = tbl
        .get("aeneas_source")
        .and_then(TomlValue::as_str)
        .map(str::to_owned);
    let aeneas_output = tbl
        .get("aeneas_output")
        .and_then(TomlValue::as_str)
        .map(str::to_owned);
    let spec = resolve_model_spec(
        tbl,
        &name,
        backend,
        &sources,
        aeneas_output.as_deref(),
        aeneas_source.as_deref(),
    )?;
    let mut hazards = toml_string_list(tbl, "hazard_reachability")?;
    if hazards.is_empty() {
        hazards = toml_string_list(tbl, "hazards")?;
    }
    let min_states_explicit = toml_explicit_usize(tbl, "min_states");
    let min_depth_explicit = toml_explicit_usize(tbl, "min_depth");
    Ok(ModelEntry {
        name,
        backend,
        spec,
        config: toml_opt_str(tbl, "config", ""),
        sources,
        mirrors: toml_string_list(tbl, "mirrors")?,
        prover_cmd: toml_opt_str(tbl, "prover_cmd", ""),
        prover_version: toml_opt_str(tbl, "prover_version", "builtin-1"),
        allowed_axioms: toml_string_list(tbl, "allowed_axioms")?,
        differential_cmd: toml_opt_str(tbl, "differential_cmd", ""),
        differential_pkg: toml_opt_str(tbl, "differential_pkg", ""),
        differential_test: toml_opt_str(tbl, "differential_test", ""),
        driver_cmd: toml_opt_str(tbl, "driver_cmd", ""),
        driver_pkg: toml_opt_str(tbl, "driver_pkg", ""),
        driver_test: toml_opt_str(tbl, "driver_test", ""),
        needs_pg: tbl
            .get("needs_pg")
            .and_then(TomlValue::as_bool)
            .unwrap_or(false),
        mode: toml_opt_str(tbl, "mode", ""),
        max_states: toml_opt_usize(tbl, "max_states", 10_000),
        min_states: min_states_explicit.unwrap_or(1),
        min_states_explicit,
        min_depth: min_depth_explicit.unwrap_or(0),
        min_depth_explicit,
        max_depth: toml_explicit_usize(tbl, "max_depth"),
        allow_bounded: tbl
            .get("allow_bounded")
            .and_then(TomlValue::as_bool)
            .unwrap_or(false),
        hazard_reachability: hazards,
        required_actions: toml_string_list(tbl, "required_actions")?,
        negative_actions: toml_string_list(tbl, "negative_actions")?,
        negative_mutation: parse_text_mutation(tbl, "negative_mutation")?,
        theorems: toml_string_list(tbl, "theorems")?,
        witness_theorems: toml_string_list(tbl, "witness_theorems")?,
        aeneas_source,
        aeneas_crate_name: toml_opt_str(tbl, "aeneas_crate_name", "verified_kernels"),
        aeneas_output,
        code_bites: toml_string_list(tbl, "code_bites")?,
        planted_fault_spec: toml_opt_str(tbl, "planted_fault_spec", ""),
    })
}

fn resolve_model_spec(
    tbl: &BTreeMap<String, TomlValue>,
    name: &str,
    backend: FormalBackend,
    sources: &[String],
    aeneas_output: Option<&str>,
    aeneas_source: Option<&str>,
) -> Result<String, FormalError> {
    let explicit = toml_opt_str(tbl, "spec", "");
    if !explicit.trim().is_empty() {
        return Ok(explicit);
    }
    let root_attr = toml_opt_str(tbl, "root", "");
    if !root_attr.trim().is_empty() {
        return Ok(root_attr);
    }
    let harness_attr = toml_opt_str(tbl, "harness", "");
    if !harness_attr.trim().is_empty() {
        return Ok(harness_attr);
    }
    if let Some(first) = sources.first()
        && !first.trim().is_empty()
    {
        return Ok(first.clone());
    }
    if backend == FormalBackend::Aeneas
        && let Some(out) = aeneas_output.or(aeneas_source)
        && !out.trim().is_empty()
    {
        return Ok(out.to_owned());
    }
    if backend == FormalBackend::Kani {
        return Ok(String::from("symbolic/src/lib.rs"));
    }
    Err(FormalError::InvalidManifest(format!(
        "model '{name}' missing 'spec'"
    )))
}

#[allow(clippy::missing_errors_doc)]
pub fn parse_manifest(text: &str) -> Result<FormalManifest, FormalError> {
    let parsed = parse_toml(text).map_err(|e| FormalError::InvalidManifest(e.to_string()))?;
    let version = parsed
        .get("version")
        .and_then(TomlValue::as_i64)
        .and_then(|v| u64::try_from(v).ok())
        .unwrap_or(1);
    let meta = parse_meta_table(&parsed);
    let sections: [(&str, Option<FormalBackend>); 6] = [
        ("model", None),
        ("models", None),
        ("tla_model", Some(FormalBackend::Tla)),
        ("lean_proof", Some(FormalBackend::Lean)),
        ("kani_model", Some(FormalBackend::Kani)),
        ("aeneas_model", Some(FormalBackend::Aeneas)),
    ];
    let mut models = Vec::new();
    let mut saw_any_section = false;
    for (key, implicit_backend) in sections {
        let Some(val) = parsed.get(key) else {
            continue;
        };
        saw_any_section = true;
        let Some(arr) = val.as_array() else {
            return Err(FormalError::InvalidManifest(format!(
                "'{key}' must be an array of tables"
            )));
        };
        for item in arr {
            let Some(tbl) = item.as_table() else {
                return Err(FormalError::InvalidManifest(format!(
                    "[[{key}]] entry must be a table"
                )));
            };
            models.push(parse_model_entry(tbl, implicit_backend)?);
        }
    }
    if !saw_any_section || models.is_empty() {
        return Err(FormalError::InvalidManifest(String::from(
            "manifest must contain at least one model entry",
        )));
    }
    Ok(FormalManifest {
        version,
        meta,
        models,
    })
}

#[allow(clippy::missing_errors_doc)]
pub fn load_manifest(path: &Path) -> Result<FormalManifest, FormalError> {
    let text = fs::read_to_string(path).map_err(|e| FormalError::Io(e.to_string()))?;
    parse_manifest(&text)
}

#[allow(clippy::missing_errors_doc)]
pub fn parse_model_bites(text: &str) -> Result<Vec<ModelBite>, FormalError> {
    let parsed = parse_toml(text).map_err(|e| FormalError::InvalidManifest(e.to_string()))?;
    let mut out = Vec::new();
    for key in ["model_bite", "model_bites", "bite"] {
        let Some(val) = parsed.get(key) else {
            continue;
        };
        let Some(arr) = val.as_array() else {
            return Err(FormalError::InvalidManifest(format!(
                "'{key}' in model-bites.toml must be an array"
            )));
        };
        for (idx, item) in arr.iter().enumerate() {
            let Some(tbl) = item.as_table() else {
                return Err(FormalError::InvalidManifest(format!(
                    "[[{key}]] entry {idx} must be a table"
                )));
            };
            let name = toml_opt_str(tbl, "name", &format!("model-bite-{}", idx + 1));
            let model = toml_opt_str(tbl, "model", "");
            let spec = toml_opt_str(tbl, "spec", "");
            let expect_violation = toml_opt_str(tbl, "expect_violation", "");
            let (find, replace) =
                if let Some(rep_tbl) = tbl.get("replace").and_then(TomlValue::as_table) {
                    extract_pair_from_table(rep_tbl, "old", "find", "new", "replace")
                } else {
                    (
                        toml_opt_str(tbl, "find", ""),
                        toml_opt_str(tbl, "replace", ""),
                    )
                };
            out.push(ModelBite {
                name,
                model,
                spec,
                find,
                replace,
                expect_violation,
            });
        }
    }
    Ok(out)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExprValue {
    Int(i64),
    Bool(bool),
    Str(String),
}

impl ExprValue {
    #[must_use]
    pub fn display_str(&self) -> String {
        match self {
            Self::Int(n) => n.to_string(),
            Self::Bool(b) => b.to_string(),
            Self::Str(s) => s.clone(),
        }
    }

    fn as_int(&self) -> Result<i64, FormalError> {
        match self {
            Self::Int(n) => Ok(*n),
            _ => Err(FormalError::InvalidExpr(format!(
                "expected integer, got {}",
                self.display_str()
            ))),
        }
    }

    fn as_bool(&self) -> Result<bool, FormalError> {
        match self {
            Self::Bool(b) => Ok(*b),
            _ => Err(FormalError::InvalidExpr(format!(
                "expected boolean, got {}",
                self.display_str()
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    Int(i64),
    Bool(bool),
    Str(String),
    Ident(String),
    LParen,
    RParen,
    Or,
    And,
    Not,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
}

fn next_two_char_op(a: u8, b: Option<&u8>) -> Option<Token> {
    match (a, b) {
        (b'|', Some(b'|')) | (b'\\', Some(b'/')) => Some(Token::Or),
        (b'&', Some(b'&')) | (b'/', Some(b'\\')) => Some(Token::And),
        (b'/' | b'!', Some(b'=')) => Some(Token::Ne),
        (b'=', Some(b'=')) => Some(Token::Eq),
        (b'<', Some(b'=')) => Some(Token::Le),
        (b'>', Some(b'=')) => Some(Token::Ge),
        _ => None,
    }
}

fn next_single_char_op(ch: u8) -> Option<Token> {
    match ch {
        b'(' => Some(Token::LParen),
        b')' => Some(Token::RParen),
        b'+' => Some(Token::Plus),
        b'-' => Some(Token::Minus),
        b'*' => Some(Token::Star),
        b'/' => Some(Token::Slash),
        b'%' => Some(Token::Percent),
        b'~' | b'!' => Some(Token::Not),
        b'=' => Some(Token::Eq),
        b'<' => Some(Token::Lt),
        b'>' => Some(Token::Gt),
        _ => None,
    }
}

fn tokenize(input: &str) -> Result<Vec<Token>, FormalError> {
    let bytes = input.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    while i < bytes.len() {
        let ch = bytes[i];
        if ch.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if let Some(tok) = next_two_char_op(ch, bytes.get(i + 1)) {
            out.push(tok);
            i += 2;
        } else if let Some(tok) = next_single_char_op(ch) {
            out.push(tok);
            i += 1;
        } else if ch == b'"' {
            i += 1;
            let start = i;
            while i < bytes.len() && bytes[i] != b'"' {
                i += 1;
            }
            if i >= bytes.len() {
                return Err(FormalError::InvalidExpr(String::from(
                    "unterminated string",
                )));
            }
            out.push(Token::Str(input[start..i].to_owned()));
            i += 1;
        } else if ch.is_ascii_digit() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            let num: i64 = input[start..i]
                .parse()
                .map_err(|_| FormalError::InvalidExpr(String::from("integer overflow")))?;
            out.push(Token::Int(num));
        } else if ch.is_ascii_alphabetic() || ch == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = &input[start..i];
            match word {
                "true" | "TRUE" => out.push(Token::Bool(true)),
                "false" | "FALSE" => out.push(Token::Bool(false)),
                "and" => out.push(Token::And),
                "or" => out.push(Token::Or),
                "not" => out.push(Token::Not),
                _ => out.push(Token::Ident(word.to_owned())),
            }
        } else {
            return Err(FormalError::InvalidExpr(format!(
                "unexpected character '{}'",
                ch as char
            )));
        }
    }
    Ok(out)
}

struct ExprParser<'a> {
    tokens: &'a [Token],
    pos: usize,
    env: &'a BTreeMap<String, ExprValue>,
}

impl ExprParser<'_> {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn parse_or(&mut self) -> Result<ExprValue, FormalError> {
        let mut left = self.parse_and()?;
        while self.peek() == Some(&Token::Or) {
            self.pos += 1;
            let right = self.parse_and()?;
            left = ExprValue::Bool(left.as_bool()? || right.as_bool()?);
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<ExprValue, FormalError> {
        let mut left = self.parse_cmp()?;
        while self.peek() == Some(&Token::And) {
            self.pos += 1;
            let right = self.parse_cmp()?;
            left = ExprValue::Bool(left.as_bool()? && right.as_bool()?);
        }
        Ok(left)
    }

    fn parse_cmp(&mut self) -> Result<ExprValue, FormalError> {
        let left = self.parse_add()?;
        let op = match self.peek() {
            Some(Token::Eq) => 0u8,
            Some(Token::Ne) => 1u8,
            Some(Token::Lt) => 2u8,
            Some(Token::Le) => 3u8,
            Some(Token::Gt) => 4u8,
            Some(Token::Ge) => 5u8,
            _ => return Ok(left),
        };
        self.pos += 1;
        let right = self.parse_add()?;
        let res = match op {
            0 => left == right,
            1 => left != right,
            2 => left.as_int()? < right.as_int()?,
            3 => left.as_int()? <= right.as_int()?,
            4 => left.as_int()? > right.as_int()?,
            _ => left.as_int()? >= right.as_int()?,
        };
        Ok(ExprValue::Bool(res))
    }

    fn parse_add(&mut self) -> Result<ExprValue, FormalError> {
        let mut left = self.parse_mul()?;
        while matches!(self.peek(), Some(Token::Plus | Token::Minus)) {
            let is_add = self.peek() == Some(&Token::Plus);
            self.pos += 1;
            let right = self.parse_mul()?;
            let a = left.as_int()?;
            let b = right.as_int()?;
            left = ExprValue::Int(if is_add {
                a.saturating_add(b)
            } else {
                a.saturating_sub(b)
            });
        }
        Ok(left)
    }

    fn parse_mul(&mut self) -> Result<ExprValue, FormalError> {
        let mut left = self.parse_unary()?;
        loop {
            let op = match self.peek() {
                Some(Token::Star) => 0u8,
                Some(Token::Slash) => 1u8,
                Some(Token::Percent) => 2u8,
                _ => break,
            };
            self.pos += 1;
            let right = self.parse_unary()?;
            let a = left.as_int()?;
            let b = right.as_int()?;
            let val = if op == 0 {
                a.saturating_mul(b)
            } else if op == 1 {
                if b == 0 {
                    return Err(FormalError::InvalidExpr(String::from("division by zero")));
                }
                a / b
            } else {
                if b == 0 {
                    return Err(FormalError::InvalidExpr(String::from("modulo by zero")));
                }
                a % b
            };
            left = ExprValue::Int(val);
        }
        Ok(left)
    }

    fn parse_unary(&mut self) -> Result<ExprValue, FormalError> {
        match self.peek() {
            Some(Token::Not) => {
                self.pos += 1;
                let v = self.parse_unary()?;
                Ok(ExprValue::Bool(!v.as_bool()?))
            }
            Some(Token::Minus) => {
                self.pos += 1;
                let v = self.parse_unary()?;
                Ok(ExprValue::Int(-v.as_int()?))
            }
            _ => self.parse_primary(),
        }
    }

    fn parse_primary(&mut self) -> Result<ExprValue, FormalError> {
        match self.peek().cloned() {
            Some(Token::Int(n)) => {
                self.pos += 1;
                Ok(ExprValue::Int(n))
            }
            Some(Token::Bool(b)) => {
                self.pos += 1;
                Ok(ExprValue::Bool(b))
            }
            Some(Token::Str(s)) => {
                self.pos += 1;
                Ok(ExprValue::Str(s))
            }
            Some(Token::Ident(name)) => {
                self.pos += 1;
                self.env.get(&name).cloned().ok_or_else(|| {
                    FormalError::InvalidExpr(format!("unknown state variable '{name}'"))
                })
            }
            Some(Token::LParen) => {
                self.pos += 1;
                let inner = self.parse_or()?;
                if self.peek() != Some(&Token::RParen) {
                    return Err(FormalError::InvalidExpr(String::from(
                        "missing closing ')'",
                    )));
                }
                self.pos += 1;
                Ok(inner)
            }
            _ => Err(FormalError::InvalidExpr(String::from(
                "unexpected end of expression",
            ))),
        }
    }
}

#[allow(clippy::missing_errors_doc)]
pub fn eval_expr(expr: &str, env: &BTreeMap<String, ExprValue>) -> Result<ExprValue, FormalError> {
    let tokens = tokenize(expr)?;
    if tokens.is_empty() {
        return Err(FormalError::InvalidExpr(String::from("empty expression")));
    }
    let mut parser = ExprParser {
        tokens: &tokens,
        pos: 0,
        env,
    };
    let value = parser.parse_or()?;
    if parser.pos != tokens.len() {
        return Err(FormalError::InvalidExpr(format!(
            "trailing tokens in '{expr}'"
        )));
    }
    Ok(value)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionSpec {
    pub name: String,
    pub guard: String,
    pub updates: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvariantSpec {
    pub name: String,
    pub expr: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateMachineSpec {
    pub max_states: usize,
    pub init: BTreeMap<String, ExprValue>,
    pub actions: Vec<ActionSpec>,
    pub invariants: Vec<InvariantSpec>,
}

fn parse_update_assignment(raw: &str) -> Result<(String, String), FormalError> {
    let Some((lhs, rhs)) = raw.split_once('=') else {
        return Err(FormalError::InvalidSpec(format!(
            "update '{raw}' must be 'var = expr'"
        )));
    };
    let var = lhs.trim().trim_end_matches('\'').trim();
    let expr = rhs.trim();
    if var.is_empty() || expr.is_empty() {
        return Err(FormalError::InvalidSpec(format!(
            "malformed update '{raw}'"
        )));
    }
    Ok((var.to_owned(), expr.to_owned()))
}

fn toml_to_expr_value(val: &TomlValue) -> Result<ExprValue, FormalError> {
    match val {
        TomlValue::Int(n) => Ok(ExprValue::Int(*n)),
        TomlValue::Bool(b) => Ok(ExprValue::Bool(*b)),
        TomlValue::Str(s) => Ok(ExprValue::Str(s.clone())),
        _ => Err(FormalError::InvalidSpec(String::from(
            "[init] values must be int, bool, or string",
        ))),
    }
}

#[allow(clippy::missing_errors_doc)]
pub fn parse_toml_spec(
    text: &str,
    default_max_states: usize,
) -> Result<StateMachineSpec, FormalError> {
    let parsed = parse_toml(text).map_err(|e| FormalError::InvalidSpec(e.to_string()))?;
    let max_states = toml_opt_usize(&parsed, "max_states", default_max_states);
    let Some(init_tbl) = parsed.get("init").and_then(TomlValue::as_table) else {
        return Err(FormalError::InvalidSpec(String::from(
            "missing [init] table",
        )));
    };
    let mut init = BTreeMap::new();
    for (k, v) in init_tbl {
        init.insert(k.clone(), toml_to_expr_value(v)?);
    }
    let mut actions = Vec::new();
    if let Some(raw_actions) = parsed.get("action").and_then(TomlValue::as_array) {
        for item in raw_actions {
            let Some(tbl) = item.as_table() else {
                return Err(FormalError::InvalidSpec(String::from(
                    "[[action]] must be a table",
                )));
            };
            let name = toml_opt_str(tbl, "name", "");
            let guard = toml_opt_str(tbl, "guard", "true");
            let raw_updates = toml_string_list(tbl, "updates")
                .map_err(|e| FormalError::InvalidSpec(e.to_string()))?;
            let mut updates = Vec::with_capacity(raw_updates.len());
            for u in raw_updates {
                updates.push(parse_update_assignment(&u)?);
            }
            actions.push(ActionSpec {
                name: if name.is_empty() {
                    String::from("step")
                } else {
                    name
                },
                guard,
                updates,
            });
        }
    }
    let mut invariants = Vec::new();
    if let Some(raw_invs) = parsed.get("invariant").and_then(TomlValue::as_array) {
        for item in raw_invs {
            let Some(tbl) = item.as_table() else {
                return Err(FormalError::InvalidSpec(String::from(
                    "[[invariant]] must be a table",
                )));
            };
            let name = toml_opt_str(tbl, "name", "invariant");
            let expr = toml_opt_str(tbl, "expr", "");
            if expr.trim().is_empty() {
                return Err(FormalError::InvalidSpec(format!(
                    "invariant '{name}' missing 'expr'"
                )));
            }
            invariants.push(InvariantSpec { name, expr });
        }
    }
    if invariants.is_empty() {
        return Err(FormalError::InvalidSpec(String::from(
            "spec must declare at least one [[invariant]]",
        )));
    }
    Ok(StateMachineSpec {
        max_states,
        init,
        actions,
        invariants,
    })
}

fn collect_tla_definitions(text: &str) -> BTreeMap<String, String> {
    let mut defs: BTreeMap<String, String> = BTreeMap::new();
    let mut current: Option<String> = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("\\*")
            || trimmed.starts_with("----")
            || trimmed.starts_with("====")
            || trimmed.starts_with("EXTENDS ")
            || trimmed.starts_with("VARIABLES ")
            || trimmed.starts_with("VARIABLE ")
        {
            continue;
        }
        if let Some((lhs, rhs)) = trimmed.split_once("==") {
            let name = lhs.trim().to_owned();
            defs.insert(name.clone(), rhs.trim().to_owned());
            current = Some(name);
        } else if let Some(active) = &current
            && let Some(body) = defs.get_mut(active)
        {
            body.push(' ');
            body.push_str(trimmed);
        }
    }
    defs
}

#[allow(clippy::missing_errors_doc)]
pub fn parse_tla_spec(text: &str, max_states: usize) -> Result<StateMachineSpec, FormalError> {
    let defs = collect_tla_definitions(text);
    let Some(init_body) = defs.get("Init") else {
        return Err(FormalError::InvalidSpec(String::from(
            "TLA spec missing 'Init =='",
        )));
    };
    let mut init = BTreeMap::new();
    let empty_env = BTreeMap::new();
    for clause in init_body.split("/\\") {
        let trimmed = clause.trim();
        if trimmed.is_empty() {
            continue;
        }
        let (var, rhs) = parse_update_assignment(trimmed)?;
        init.insert(var, eval_expr(&rhs, &empty_env)?);
    }
    let Some(next_body) = defs.get("Next") else {
        return Err(FormalError::InvalidSpec(String::from(
            "TLA spec missing 'Next =='",
        )));
    };
    let mut actions = Vec::new();
    for act_name in next_body
        .split("\\/")
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let Some(body) = defs.get(act_name) else {
            return Err(FormalError::InvalidSpec(format!(
                "Next references undefined action '{act_name}'"
            )));
        };
        let mut guards = Vec::new();
        let mut updates = Vec::new();
        for clause in body.split("/\\") {
            let trimmed = clause.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some((lhs, _)) = trimmed.split_once('=')
                && lhs.trim().ends_with('\'')
            {
                updates.push(parse_update_assignment(trimmed)?);
            } else {
                guards.push(trimmed.to_owned());
            }
        }
        let guard = if guards.is_empty() {
            String::from("true")
        } else {
            guards.join(" && ")
        };
        actions.push(ActionSpec {
            name: act_name.to_owned(),
            guard,
            updates,
        });
    }
    let mut invariants = Vec::new();
    for (name, body) in &defs {
        if name.starts_with("Inv") || name.starts_with("Safety") {
            invariants.push(InvariantSpec {
                name: name.clone(),
                expr: body.clone(),
            });
        }
    }
    if invariants.is_empty() {
        return Err(FormalError::InvalidSpec(String::from(
            "TLA spec missing Invariant definition (Inv* or Safety*)",
        )));
    }
    Ok(StateMachineSpec {
        max_states,
        init,
        actions,
        invariants,
    })
}

fn canonical_state_key(state: &BTreeMap<String, ExprValue>) -> String {
    let mut out = String::new();
    for (idx, (k, v)) in state.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        let _ = write!(out, "{k}={}", v.display_str());
    }
    out
}

fn state_to_strings(state: &BTreeMap<String, ExprValue>) -> BTreeMap<String, String> {
    state
        .iter()
        .map(|(k, v)| (k.clone(), v.display_str()))
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CounterexampleTrace {
    pub model: String,
    pub invariant: Option<String>,
    pub seed: Option<u64>,
    pub steps: Vec<TraceStep>,
}

impl CounterexampleTrace {
    #[must_use]
    pub fn to_json(&self) -> String {
        let steps = self
            .steps
            .iter()
            .map(|step| {
                let state = step
                    .state
                    .iter()
                    .map(|(k, v)| (k.clone(), JsonValue::Str(v.clone())))
                    .collect();
                JsonValue::Object(vec![
                    (String::from("step"), JsonValue::U64(step.step as u64)),
                    (String::from("action"), JsonValue::Str(step.action.clone())),
                    (String::from("state"), JsonValue::Object(state)),
                ])
            })
            .collect();
        JsonValue::Object(vec![
            (String::from("model"), JsonValue::Str(self.model.clone())),
            (
                String::from("invariant"),
                self.invariant
                    .as_ref()
                    .map_or(JsonValue::Null, |v| JsonValue::Str(v.clone())),
            ),
            (
                String::from("seed"),
                self.seed.map_or(JsonValue::Null, JsonValue::U64),
            ),
            (String::from("steps"), JsonValue::Array(steps)),
        ])
        .to_json()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BfsOutcome {
    pub passed: bool,
    pub verdict: ProofVerdict,
    pub states_explored: usize,
    pub max_depth: usize,
    pub violated_invariant: Option<String>,
    pub trace: Option<CounterexampleTrace>,
    pub detail: String,
}

fn check_invariants(
    spec: &StateMachineSpec,
    state: &BTreeMap<String, ExprValue>,
) -> Result<Option<String>, FormalError> {
    for inv in &spec.invariants {
        if !eval_expr(&inv.expr, state)?.as_bool()? {
            return Ok(Some(inv.name.clone()));
        }
    }
    Ok(None)
}

#[allow(clippy::missing_errors_doc)]
pub fn run_bfs_model_check(
    model_name: &str,
    spec: &StateMachineSpec,
    min_states: usize,
) -> Result<BfsOutcome, FormalError> {
    run_bfs_model_check_with_bounds(model_name, spec, min_states, 0, None, false)
}

#[allow(clippy::missing_errors_doc)]
pub fn run_bfs_model_check_with_bounds(
    model_name: &str,
    spec: &StateMachineSpec,
    min_states: usize,
    min_depth: usize,
    max_depth_limit: Option<usize>,
    allow_bounded: bool,
) -> Result<BfsOutcome, FormalError> {
    let mut visited: BTreeSet<String> = BTreeSet::new();
    let mut queue: VecDeque<(BTreeMap<String, ExprValue>, Vec<TraceStep>)> = VecDeque::new();
    let init_step = TraceStep {
        step: 0,
        action: String::from("Init"),
        state: state_to_strings(&spec.init),
    };
    if let Some(violated) = check_invariants(spec, &spec.init)? {
        let trace = CounterexampleTrace {
            model: model_name.to_owned(),
            invariant: Some(violated.clone()),
            seed: None,
            steps: vec![init_step],
        };
        let detail = format!("invariant '{violated}' violated in initial state");
        return Ok(BfsOutcome {
            passed: false,
            verdict: ProofVerdict::Violated {
                invariant: violated.clone(),
                detail: detail.clone(),
                witness: trace.to_json(),
            },
            states_explored: 1,
            max_depth: 0,
            violated_invariant: Some(violated),
            trace: Some(trace),
            detail,
        });
    }
    visited.insert(canonical_state_key(&spec.init));
    queue.push_back((spec.init.clone(), vec![init_step]));

    let mut max_depth = 0usize;
    let mut bounded_reason: Option<String> = None;
    while let Some((state, path)) = queue.pop_front() {
        let depth = path.len().saturating_sub(1);
        max_depth = max_depth.max(depth);
        if let Some(limit) = max_depth_limit
            && depth >= limit
        {
            if spec.actions.iter().any(|a| {
                eval_expr(&a.guard, &state)
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false)
            }) {
                bounded_reason.get_or_insert_with(|| format!("MaxDepth({limit})"));
            }
            continue;
        }
        if let Some(violation) = expand_bfs_state(
            model_name,
            spec,
            &state,
            &path,
            &mut visited,
            &mut queue,
            &mut bounded_reason,
        )? {
            return Ok(violation);
        }
    }
    Ok(finalize_bfs_outcome(
        spec,
        visited.len(),
        max_depth,
        min_states,
        min_depth,
        bounded_reason,
        allow_bounded,
    ))
}

fn expand_bfs_state(
    model_name: &str,
    spec: &StateMachineSpec,
    state: &BTreeMap<String, ExprValue>,
    path: &[TraceStep],
    visited: &mut BTreeSet<String>,
    queue: &mut VecDeque<(BTreeMap<String, ExprValue>, Vec<TraceStep>)>,
    bounded_reason: &mut Option<String>,
) -> Result<Option<BfsOutcome>, FormalError> {
    for action in &spec.actions {
        if !eval_expr(&action.guard, state)?.as_bool()? {
            continue;
        }
        let mut next_state = state.clone();
        for (var, rhs) in &action.updates {
            next_state.insert(var.clone(), eval_expr(rhs, state)?);
        }
        let key = canonical_state_key(&next_state);
        if visited.contains(&key) {
            continue;
        }
        if visited.len() >= spec.max_states {
            bounded_reason.get_or_insert_with(|| format!("MaxStates({})", spec.max_states));
            break;
        }
        visited.insert(key);
        let mut next_path = path.to_vec();
        next_path.push(TraceStep {
            step: next_path.len(),
            action: action.name.clone(),
            state: state_to_strings(&next_state),
        });
        if let Some(violated) = check_invariants(spec, &next_state)? {
            let trace = CounterexampleTrace {
                model: model_name.to_owned(),
                invariant: Some(violated.clone()),
                seed: None,
                steps: next_path,
            };
            let detail = format!(
                "invariant '{violated}' violated after action '{}' ({} states explored)",
                action.name,
                visited.len()
            );
            return Ok(Some(BfsOutcome {
                passed: false,
                verdict: ProofVerdict::Violated {
                    invariant: violated.clone(),
                    detail: detail.clone(),
                    witness: trace.to_json(),
                },
                states_explored: visited.len(),
                max_depth: trace.steps.len().saturating_sub(1),
                violated_invariant: Some(violated),
                trace: Some(trace),
                detail,
            }));
        }
        queue.push_back((next_state, next_path));
    }
    Ok(None)
}

fn finalize_bfs_outcome(
    spec: &StateMachineSpec,
    states: usize,
    max_depth: usize,
    min_states: usize,
    min_depth: usize,
    bounded_reason: Option<String>,
    allow_bounded: bool,
) -> BfsOutcome {
    if states < min_states {
        let detail = format!("explored {states} state(s), below min_states floor {min_states}");
        return BfsOutcome {
            passed: false,
            verdict: ProofVerdict::Unknown {
                reason: UnknownReason::IncompleteSpace,
                detail: detail.clone(),
            },
            states_explored: states,
            max_depth,
            violated_invariant: Some(String::from("min_states_floor")),
            trace: None,
            detail,
        };
    }
    if max_depth < min_depth {
        let detail = format!("reached depth {max_depth}, below min_depth floor {min_depth}");
        return BfsOutcome {
            passed: false,
            verdict: ProofVerdict::Unknown {
                reason: UnknownReason::IncompleteSpace,
                detail: detail.clone(),
            },
            states_explored: states,
            max_depth,
            violated_invariant: Some(String::from("min_depth_floor")),
            trace: None,
            detail,
        };
    }
    if let Some(reason) = bounded_reason {
        let verdict = ProofVerdict::Bounded {
            states: states as u64,
            depth: max_depth as u64,
            reason: reason.clone(),
        };
        let passed = verdict.is_admissible(allow_bounded);
        let detail = if passed {
            format!(
                "bounded search stopped at {reason} across {states} state(s) (allow_bounded=true)"
            )
        } else {
            format!(
                "bounded search stopped at {reason} across {states} state(s); exhaustive Proved verdict required"
            )
        };
        return BfsOutcome {
            passed,
            verdict,
            states_explored: states,
            max_depth,
            violated_invariant: (!passed).then(|| String::from("bounded_cutoff")),
            trace: None,
            detail,
        };
    }
    let detail = format!(
        "all {} invariant(s) held across {states} reachable state(s) (depth={max_depth})",
        spec.invariants.len()
    );
    BfsOutcome {
        passed: true,
        verdict: ProofVerdict::Proved {
            states: states as u64,
            depth: max_depth as u64,
            detail: detail.clone(),
        },
        states_explored: states,
        max_depth,
        violated_invariant: None,
        trace: None,
        detail,
    }
}

const fn is_lean_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'\''
}

fn match_lean_char_literal(text: &str, start: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    if bytes.get(start) != Some(&b'\'') || (start > 0 && is_lean_ident_byte(bytes[start - 1])) {
        return None;
    }
    let rest = text.get(start + 1..)?;
    let first = rest.chars().next()?;
    if first == '\\' {
        let esc_rest = &rest[1..];
        let esc = esc_rest.chars().next()?;
        if esc == '\n' {
            return None;
        }
        if matches!(esc, 'x' | 'u') {
            let hex_len = if esc == 'x' { 2 } else { 4 };
            if esc_rest.len() > 1 + hex_len
                && esc_rest.as_bytes()[1..=hex_len]
                    .iter()
                    .all(u8::is_ascii_hexdigit)
                && esc_rest.as_bytes()[1 + hex_len] == b'\''
            {
                return Some(start + 3 + hex_len + 1);
            }
        }
        let after_esc = start + 2 + esc.len_utf8();
        return (bytes.get(after_esc) == Some(&b'\'')).then_some(after_esc + 1);
    }
    if first == '\'' || first == '\n' {
        return None;
    }
    let after = start + 1 + first.len_utf8();
    (bytes.get(after) == Some(&b'\'')).then_some(after + 1)
}

#[must_use]
pub fn strip_lean_comments(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let mut depth = 0_usize;
    let mut in_str = false;
    while i < bytes.len() {
        let ch = bytes[i];
        let nxt = bytes.get(i + 1).copied();
        if depth > 0 {
            if ch == b'/' && nxt == Some(b'-') {
                depth += 1;
                i += 2;
            } else if ch == b'-' && nxt == Some(b'/') {
                depth -= 1;
                i += 2;
            } else {
                if ch == b'\n' {
                    out.push('\n');
                }
                i += 1;
            }
            continue;
        }
        if in_str {
            let s = &text[i..];
            let c = s.chars().next().unwrap_or('\0');
            if c == '\\'
                && let Some(esc) = s[c.len_utf8()..].chars().next()
            {
                if esc == '\n' {
                    out.push('\n');
                }
                i += c.len_utf8() + esc.len_utf8();
                continue;
            }
            if c == '"' {
                out.push('"');
                in_str = false;
            } else if c == '\n' {
                out.push('\n');
            }
            i += c.len_utf8();
            continue;
        }
        if ch == b'\''
            && let Some(end) = match_lean_char_literal(text, i)
        {
            out.push_str("''");
            i = end;
        } else if ch == b'"' {
            in_str = true;
            out.push('"');
            i += 1;
        } else if ch == b'/' && nxt == Some(b'-') {
            depth = 1;
            i += 2;
        } else if ch == b'-' && nxt == Some(b'-') {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else {
            let c = text[i..].chars().next().unwrap_or('\0');
            out.push(c);
            i += c.len_utf8();
        }
    }
    out
}

fn strip_proof_comments(text: &str) -> Vec<(usize, String)> {
    let stripped = strip_lean_comments(text);
    stripped
        .lines()
        .enumerate()
        .map(|(idx, line)| (idx + 1, line.to_owned()))
        .collect()
}

fn split_ident_words(line: &str) -> Vec<&str> {
    line.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '.'))
        .filter(|w| !w.is_empty())
        .collect()
}

#[must_use]
pub fn scan_proof_text(text: &str, allowed_axioms: &[String]) -> Vec<String> {
    let allowed: BTreeSet<&str> = allowed_axioms.iter().map(String::as_str).collect();
    let mut findings = Vec::new();
    for (line_no, cleaned) in strip_proof_comments(text) {
        let words = split_ident_words(&cleaned);
        for (pos, word) in words.iter().enumerate() {
            if matches!(*word, "sorry" | "admit" | "native_decide") {
                findings.push(format!("line {line_no}: forbidden proof escape '{word}'"));
            } else if *word == "axiom" {
                let axiom_name = words.get(pos + 1).copied().unwrap_or("<unnamed>");
                if !allowed.contains(axiom_name) {
                    findings.push(format!(
                        "line {line_no}: unapproved axiom '{axiom_name}' not in allowed_axioms"
                    ));
                }
            }
        }
    }
    findings
}

fn scan_lean_audit_escapes(rel_path: &str, text: &str) -> Vec<(UnknownReason, String)> {
    let mut findings = Vec::new();
    for (line_no, cleaned) in strip_proof_comments(text) {
        for word in split_ident_words(&cleaned) {
            if word == "axiom" {
                findings.push((
                    UnknownReason::ForbiddenAxiom,
                    format!(
                        "{rel_path}:{line_no}: forbidden custom 'axiom' declaration in Lean source"
                    ),
                ));
            } else if matches!(word, "sorry" | "admit" | "native_decide") {
                findings.push((
                    UnknownReason::ForbiddenAxiom,
                    format!(
                        "{rel_path}:{line_no}: forbidden Lean construct '{word}' in proof source"
                    ),
                ));
            }
        }
    }
    findings
}

fn parse_tlc_trace(model_name: &str, text: &str) -> Option<CounterexampleTrace> {
    let mut invariant: Option<String> = None;
    let mut steps: Vec<TraceStep> = Vec::new();
    let mut current_action: Option<String> = None;
    let mut current_state: BTreeMap<String, String> = BTreeMap::new();

    for line in text.lines() {
        let trimmed = line.trim();
        if let Some((_, rest)) = trimmed.split_once("Invariant ")
            && let Some(inv_name) = rest.trim_end_matches('.').strip_suffix(" is violated")
        {
            invariant = Some(inv_name.trim().to_owned());
        }
        if trimmed.starts_with("State ")
            && let Some((_, after_colon)) = trimmed.split_once(':')
        {
            if let Some(act) = current_action.take() {
                steps.push(TraceStep {
                    step: steps.len(),
                    action: act,
                    state: std::mem::take(&mut current_state),
                });
            }
            let act_label = after_colon
                .trim()
                .trim_start_matches('<')
                .trim_end_matches('>')
                .split_whitespace()
                .next()
                .unwrap_or("Step");
            current_action = Some(if act_label == "Initial" {
                String::from("Init")
            } else {
                act_label.to_owned()
            });
        } else if current_action.is_some()
            && let Some(assign) = trimmed.strip_prefix("/\\")
            && let Some((k, v)) = assign.split_once('=')
        {
            current_state.insert(k.trim().to_owned(), v.trim().to_owned());
        }
    }
    if let Some(act) = current_action.take() {
        steps.push(TraceStep {
            step: steps.len(),
            action: act,
            state: current_state,
        });
    }
    if steps.is_empty() {
        return None;
    }
    Some(CounterexampleTrace {
        model: model_name.to_owned(),
        invariant,
        seed: None,
        steps,
    })
}

fn json_state_map(val: &JsonValue) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    if let Some(fields) = val.as_object() {
        for (k, v) in fields {
            let rendered = match v {
                JsonValue::Str(s) => s.clone(),
                other => other.to_json(),
            };
            out.insert(k.clone(), rendered);
        }
    }
    out
}

#[allow(clippy::missing_errors_doc)]
pub fn parse_trace_input(text: &str) -> Result<CounterexampleTrace, FormalError> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(FormalError::InvalidTrace(String::from("empty trace input")));
    }
    if trimmed.starts_with('{') {
        let val = parse_json(trimmed).map_err(|e| FormalError::InvalidTrace(e.to_string()))?;
        let model = val
            .get("model")
            .and_then(JsonValue::as_str)
            .unwrap_or("model")
            .to_owned();
        let invariant = val
            .get("invariant")
            .and_then(JsonValue::as_str)
            .map(str::to_owned);
        let seed = val.get("seed").and_then(JsonValue::as_u64);
        let raw_steps = val
            .get("steps")
            .or_else(|| val.get("trace"))
            .or_else(|| val.get("states"))
            .and_then(JsonValue::as_array)
            .ok_or_else(|| {
                FormalError::InvalidTrace(String::from(
                    "JSON trace must contain 'steps', 'trace', or 'states' array",
                ))
            })?;
        let mut steps = Vec::with_capacity(raw_steps.len());
        for (idx, item) in raw_steps.iter().enumerate() {
            let action = item.get("action").and_then(JsonValue::as_str).map_or_else(
                || {
                    if idx == 0 {
                        String::from("Init")
                    } else {
                        format!("step_{idx}")
                    }
                },
                str::to_owned,
            );
            let state = item
                .get("state")
                .map_or_else(|| json_state_map(item), json_state_map);
            steps.push(TraceStep {
                step: idx,
                action,
                state,
            });
        }
        if steps.is_empty() {
            return Err(FormalError::InvalidTrace(String::from(
                "trace contains zero steps",
            )));
        }
        return Ok(CounterexampleTrace {
            model,
            invariant,
            seed,
            steps,
        });
    }
    parse_tlc_trace("model", trimmed).ok_or_else(|| {
        FormalError::InvalidTrace(String::from(
            "could not parse trace as JSON or state-machine counterexample",
        ))
    })
}

fn format_state_label(state: &BTreeMap<String, String>) -> String {
    let mut parts = Vec::with_capacity(state.len());
    for (k, v) in state {
        parts.push(format!("{k}={v}"));
    }
    parts.join(", ")
}

#[must_use]
pub fn render_mermaid_statechart(trace: &CounterexampleTrace) -> String {
    let mut out = String::from("stateDiagram-v2\n");
    let inv = trace.invariant.as_deref().unwrap_or("invariant");
    let last_idx = trace.steps.len().saturating_sub(1);
    for (idx, step) in trace.steps.iter().enumerate() {
        let node = format!("S{idx}");
        let summary = format_state_label(&step.state).replace('"', "'");
        let suffix = if idx == last_idx {
            format!(" [VIOLATES {inv}]")
        } else {
            String::new()
        };
        let _ = writeln!(out, "    state \"{node}: {summary}{suffix}\" as {node}");
        if idx == 0 {
            let _ = writeln!(out, "    [*] --> {node}: {}", step.action);
        } else {
            let prev = format!("S{}", idx - 1);
            let _ = writeln!(out, "    {prev} --> {node}: {}", step.action);
        }
    }
    if !trace.steps.is_empty() {
        let _ = writeln!(out, "    S{last_idx} --> [*]");
    }
    out
}

fn sanitize_ident(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() {
        String::from("model")
    } else {
        trimmed.to_owned()
    }
}

#[must_use]
pub fn render_regression_stub(trace: &CounterexampleTrace, lang: &str) -> String {
    let fn_name = format!(
        "test_formal_counterexample_{}",
        sanitize_ident(&trace.model)
    );
    let inv = trace.invariant.as_deref().unwrap_or("invariant");
    let mut out = String::new();
    if lang.eq_ignore_ascii_case("rust") {
        let _ = writeln!(out, "#[test]");
        let _ = writeln!(out, "fn {fn_name}() {{");
        let _ = writeln!(out, "    let trace: &[(&str, &str)] = &[");
        for step in &trace.steps {
            let label = format_state_label(&step.state).replace('"', "'");
            let _ = writeln!(out, "        (\"{}\", \"{label}\"),", step.action);
        }
        let _ = writeln!(out, "    ];");
        let _ = writeln!(out, "    assert!(!trace.is_empty());");
        let _ = writeln!(
            out,
            "    panic!(\"formal invariant '{inv}' violated at step {}\");",
            trace.steps.len().saturating_sub(1)
        );
        let _ = writeln!(out, "}}");
        return out;
    }
    let _ = writeln!(out, "def {fn_name}() -> None:");
    let _ = writeln!(out, "    trace = [");
    for step in &trace.steps {
        let label = format_state_label(&step.state).replace('"', "'");
        let _ = writeln!(out, "        (\"{}\", \"{label}\"),", step.action);
    }
    let _ = writeln!(out, "    ]");
    if let Some(seed) = trace.seed {
        let _ = writeln!(out, "    seed = {seed}");
        let _ = writeln!(out, "    assert seed >= 0");
    }
    let _ = writeln!(out, "    assert len(trace) == {}", trace.steps.len());
    let _ = writeln!(
        out,
        "    raise AssertionError(\"formal invariant '{inv}' violated at step {}\")",
        trace.steps.len().saturating_sub(1)
    );
    out
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuditOptions {
    pub manifest: Option<PathBuf>,
    pub paths: Vec<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditFinding {
    pub check: String,
    pub reason: UnknownReason,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormalAuditReport {
    pub passed: bool,
    pub verdict: ProofVerdict,
    pub models_checked: usize,
    pub findings: Vec<AuditFinding>,
}

impl FormalAuditReport {
    #[must_use]
    pub fn to_json(&self) -> String {
        let rows = self
            .findings
            .iter()
            .map(|f| {
                JsonValue::Object(vec![
                    (String::from("check"), JsonValue::Str(f.check.clone())),
                    (
                        String::from("reason"),
                        JsonValue::Str(String::from(f.reason.as_str())),
                    ),
                    (String::from("message"), JsonValue::Str(f.message.clone())),
                ])
            })
            .collect();
        JsonValue::Object(vec![
            (String::from("passed"), JsonValue::Bool(self.passed)),
            (String::from("verdict"), self.verdict.to_json_value()),
            (
                String::from("models_checked"),
                JsonValue::U64(self.models_checked as u64),
            ),
            (String::from("findings"), JsonValue::Array(rows)),
        ])
        .to_json()
    }

    #[must_use]
    pub fn format_text(&self) -> String {
        if self.passed {
            return format!(
                "ratchet formal audit: pass (verdict={}, models={})\n",
                self.verdict.status_str(),
                self.models_checked
            );
        }
        let mut out = String::new();
        let _ = writeln!(
            out,
            "ratchet formal audit: fail (verdict={}, findings={})",
            self.verdict.status_str(),
            self.findings.len()
        );
        for f in &self.findings {
            let _ = writeln!(out, "  [{}] ({}) {}", f.check, f.reason.as_str(), f.message);
        }
        out
    }
}

fn push_audit(
    findings: &mut Vec<AuditFinding>,
    check: &str,
    reason: UnknownReason,
    message: String,
) {
    findings.push(AuditFinding {
        check: check.to_owned(),
        reason,
        message,
    });
}

fn parse_backticked_items(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = line;
    while let Some(start) = rest.find('`') {
        let after_start = &rest[start + 1..];
        let Some(end) = after_start.find('`') else {
            break;
        };
        let token = after_start[..end].trim();
        if !token.is_empty() {
            out.push(token.to_owned());
        }
        rest = &after_start[end + 1..];
    }
    out
}

fn parse_binding_formal_meta(
    root: &Path,
    findings: &mut Vec<AuditFinding>,
) -> (BTreeSet<String>, Option<String>) {
    let binding_path = root.join("docs/process/binding.md");
    let Ok(text) = fs::read_to_string(&binding_path) else {
        push_audit(
            findings,
            "binding",
            UnknownReason::DriftedMirrors,
            String::from("missing docs/process/binding.md"),
        );
        return (BTreeSet::new(), None);
    };
    let mut mirrors_line: Option<&str> = None;
    let mut synced_line: Option<&str> = None;
    let mut in_formal_section = false;
    let mut fence_marker: Option<char> = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(ch) = fence_marker {
            if trimmed.starts_with(if ch == '`' { "```" } else { "~~~" }) {
                fence_marker = None;
            }
            continue;
        }
        if trimmed.starts_with("```") {
            fence_marker = Some('`');
            continue;
        }
        if trimmed.starts_with("~~~") {
            fence_marker = Some('~');
            continue;
        }
        if let Some(h2) = trimmed.strip_prefix("## ") {
            in_formal_section = h2.trim().eq_ignore_ascii_case("Formal verification");
            continue;
        }
        if trimmed.starts_with("# ") {
            in_formal_section = false;
            continue;
        }
        if !in_formal_section {
            continue;
        }
        if mirrors_line.is_none()
            && let Some(rest) = trimmed.strip_prefix("- Mirrors:")
        {
            mirrors_line = Some(rest.trim());
        } else if synced_line.is_none()
            && let Some(rest) = trimmed.strip_prefix("- Synced:")
        {
            synced_line = Some(rest.trim());
        }
    }
    let mut mirrors = BTreeSet::new();
    if let Some(raw) = mirrors_line {
        if raw.contains('<') {
            push_audit(
                findings,
                "binding-mirrors",
                UnknownReason::DriftedMirrors,
                String::from("docs/process/binding.md '- Mirrors:' still has template placeholder"),
            );
        } else {
            for item in parse_backticked_items(raw) {
                mirrors.insert(normalize_rel(&item));
            }
        }
    } else {
        push_audit(
            findings,
            "binding-mirrors",
            UnknownReason::DriftedMirrors,
            String::from("docs/process/binding.md missing '- Mirrors:' under Formal verification"),
        );
    }
    let synced = parse_synced_sha(synced_line, findings);
    (mirrors, synced)
}

fn parse_synced_sha(synced_line: Option<&str>, findings: &mut Vec<AuditFinding>) -> Option<String> {
    let Some(raw) = synced_line else {
        push_audit(
            findings,
            "binding-synced",
            UnknownReason::DriftedMirrors,
            String::from("docs/process/binding.md missing '- Synced:' commit SHA"),
        );
        return None;
    };
    let candidate = parse_backticked_items(raw)
        .into_iter()
        .next()
        .unwrap_or_else(|| raw.split_whitespace().next().unwrap_or("").to_owned());
    let valid_sha = candidate.len() >= 7 && candidate.bytes().all(|b| b.is_ascii_hexdigit());
    if !valid_sha {
        push_audit(
            findings,
            "binding-synced",
            UnknownReason::DriftedMirrors,
            format!("docs/process/binding.md '- Synced:' has invalid commit SHA '{raw}'"),
        );
        return None;
    }
    Some(candidate)
}

fn audit_synced_git_ancestry(
    root: &Path,
    synced_sha: &str,
    mirrors: &BTreeSet<String>,
    executor: &dyn CommandExecutor,
    findings: &mut Vec<AuditFinding>,
) {
    let anc = executor.run_program(
        "git",
        &["merge-base", "--is-ancestor", synced_sha, "HEAD"],
        root,
    );
    if anc.exit_code != 0 {
        push_audit(
            findings,
            "synced-ancestry",
            UnknownReason::DriftedMirrors,
            format!("docs/process/binding.md '- Synced: {synced_sha}' is not an ancestor of HEAD"),
        );
        return;
    }
    if mirrors.is_empty() {
        return;
    }
    let range = format!("{synced_sha}..HEAD");
    let mut args: Vec<&str> = vec!["log", "--format=%H", &range, "--"];
    let mirror_list: Vec<&str> = mirrors.iter().map(String::as_str).collect();
    args.extend_from_slice(&mirror_list);
    let log_out = executor.run_program("git", &args, root);
    if log_out.exit_code != 0 {
        push_audit(
            findings,
            "synced-ancestry",
            UnknownReason::DriftedMirrors,
            format!("failed to check git log {range} for formal mirrors"),
        );
        return;
    }
    let commits: Vec<&str> = log_out
        .stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if commits.is_empty() {
        return;
    }
    push_audit(
        findings,
        "synced-drift",
        UnknownReason::DriftedMirrors,
        format!(
            "'- Mirrors:' drifted by {} commit(s) since '- Synced: {synced_sha}' (latest {}); update formal models and advance '- Synced:'",
            commits.len(),
            commits[0]
        ),
    );
}

fn normalize_rel(raw: &str) -> String {
    let replaced = raw.replace('\\', "/");
    replaced
        .strip_prefix("./")
        .unwrap_or(&replaced)
        .trim()
        .to_owned()
}

fn load_quality_formal_bites(
    root: &Path,
    findings: &mut Vec<AuditFinding>,
) -> (bool, BTreeSet<String>) {
    let mut files = Vec::new();
    let main_bites = root.join("quality/bites.toml");
    if main_bites.is_file() {
        files.push(main_bites);
    }
    let bites_dir = root.join("quality/bites.d");
    if let Ok(entries) = fs::read_dir(&bites_dir) {
        let mut sub: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "toml"))
            .collect();
        sub.sort();
        files.extend(sub);
    }
    if files.is_empty() {
        return (false, BTreeSet::new());
    }
    let mut names = BTreeSet::new();
    for path in &files {
        let Ok(text) = fs::read_to_string(path) else {
            continue;
        };
        let Ok(parsed) = parse_toml(&text) else {
            push_audit(
                findings,
                "code-bites",
                UnknownReason::UnverifiedModel,
                format!("{}: invalid TOML", path.display()),
            );
            continue;
        };
        for key in ["bite", "bites"] {
            let Some(arr) = parsed.get(key).and_then(TomlValue::as_array) else {
                continue;
            };
            for item in arr {
                let Some(tbl) = item.as_table() else {
                    continue;
                };
                let gate = toml_opt_str(tbl, "gate", "formal");
                let name = toml_opt_str(tbl, "name", "");
                if !name.is_empty() && gate.starts_with("formal") {
                    names.insert(name);
                }
            }
        }
    }
    (true, names)
}

fn extract_tla_next_actions(spec_text: &str) -> BTreeSet<String> {
    let lines: Vec<&str> = spec_text.lines().collect();
    let mut in_next = false;
    let mut body = String::new();
    for line in lines {
        let trimmed = line.trim();
        if !in_next {
            if let Some(rest) = trimmed.strip_prefix("Next")
                && let Some(after_eq) = rest.trim_start().strip_prefix("==")
            {
                in_next = true;
                body.push_str(after_eq);
                body.push('\n');
            }
            continue;
        }
        if trimmed.is_empty() || trimmed.starts_with("====") {
            break;
        }
        if let Some((lhs, _)) = trimmed.split_once("==")
            && lhs
                .trim()
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_uppercase())
            && !trimmed.starts_with("\\/")
        {
            break;
        }
        body.push_str(trimmed);
        body.push('\n');
    }
    let mut actions = BTreeSet::new();
    for part in body.split("\\/") {
        if let Some(tok) = part
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .find(|w| !w.is_empty())
        {
            actions.insert(tok.to_owned());
        }
    }
    actions
}

fn tla_defines_predicate(spec_text: &str, pred: &str) -> bool {
    spec_text.lines().any(|line| {
        let trimmed = line.trim_start();
        trimmed
            .strip_prefix(pred)
            .is_some_and(|rest| rest.trim_start().starts_with("=="))
    })
}

fn is_concrete_violation_name(raw: &str) -> bool {
    let trimmed = raw.trim();
    !trimmed.is_empty()
        && !trimmed.eq_ignore_ascii_case("fail")
        && !trimmed.eq_ignore_ascii_case("error")
        && !trimmed.eq_ignore_ascii_case("true")
        && !trimmed.eq_ignore_ascii_case("false")
}

fn matching_bites_for_model<'a>(model: &ModelEntry, bites: &'a [ModelBite]) -> Vec<&'a ModelBite> {
    let norm_spec = normalize_rel(&model.spec);
    bites
        .iter()
        .filter(|b| {
            (!b.model.is_empty() && b.model == model.name)
                || (!b.spec.is_empty() && normalize_rel(&b.spec) == norm_spec)
        })
        .collect()
}

fn audit_tla_or_sm_model(
    root: &Path,
    model: &ModelEntry,
    model_bites: &[ModelBite],
    findings: &mut Vec<AuditFinding>,
) {
    let spec_path = root.join(&model.spec);
    let Ok(spec_text) = fs::read_to_string(&spec_path) else {
        push_audit(
            findings,
            "tla-model",
            UnknownReason::UnverifiedModel,
            format!("formal/manifest.toml: missing spec '{}'", model.spec),
        );
        return;
    };
    if !model.config.is_empty() && !root.join(&model.config).is_file() {
        push_audit(
            findings,
            "tla-model",
            UnknownReason::UnverifiedModel,
            format!("formal/manifest.toml: missing config '{}'", model.config),
        );
    }
    if !model.mode.is_empty() && !matches!(model.mode.as_str(), "seeded" | "exhaustive") {
        push_audit(
            findings,
            "tla-model",
            UnknownReason::UnverifiedModel,
            format!("model '{}' has invalid mode '{}'", model.name, model.mode),
        );
    }
    if model.min_states == 0 {
        push_audit(
            findings,
            "tla-floors",
            UnknownReason::IncompleteSpace,
            format!("model '{}' must set min_states >= 1", model.name),
        );
    }
    if is_tla_extension(&model.spec) && !model.config.is_empty() {
        audit_full_tla_contract(model, &spec_text, findings);
    }
    let matching = matching_bites_for_model(model, model_bites);
    if matching.is_empty() {
        push_audit(
            findings,
            "model-bites",
            UnknownReason::EmptyProperties,
            format!(
                "formal/model-bites.toml: model '{}' has no fail-first mechanism witness",
                model.name
            ),
        );
    }
    for mb in matching {
        if mb.find.is_empty() || !spec_text.contains(&mb.find) || mb.find == mb.replace {
            push_audit(
                findings,
                "model-bites",
                UnknownReason::UnverifiedModel,
                format!(
                    "formal/model-bites.toml: bite '{}' find anchor missing in '{}'",
                    mb.name, model.spec
                ),
            );
        }
        if !is_concrete_violation_name(&mb.expect_violation) {
            push_audit(
                findings,
                "model-bites",
                UnknownReason::EmptyProperties,
                format!(
                    "formal/model-bites.toml: bite '{}' must set a concrete expect_violation",
                    mb.name
                ),
            );
        }
    }
}

fn audit_full_tla_contract(model: &ModelEntry, spec_text: &str, findings: &mut Vec<AuditFinding>) {
    let next_actions = extract_tla_next_actions(spec_text);
    for act in model
        .required_actions
        .iter()
        .chain(model.negative_actions.iter())
    {
        if !next_actions.contains(act) {
            push_audit(
                findings,
                "tla-actions",
                UnknownReason::IncompleteSpace,
                format!("model '{}' action '{act}' is not in Next ==", model.name),
            );
        }
    }
    for pred in &model.hazard_reachability {
        if !tla_defines_predicate(spec_text, pred) {
            push_audit(
                findings,
                "tla-hazards",
                UnknownReason::IncompleteSpace,
                format!(
                    "model '{}' hazard predicate '{pred}' is not defined in '{}'",
                    model.name, model.spec
                ),
            );
        }
    }
    let has_driver = !model.driver_cmd.is_empty() || !model.driver_pkg.is_empty();
    if has_driver {
        let valid_neg = model
            .negative_mutation
            .as_ref()
            .is_some_and(|m| !m.find.is_empty() && !m.replace.is_empty());
        if !valid_neg {
            push_audit(
                findings,
                "tla-negative-mutation",
                UnknownReason::EmptyProperties,
                format!(
                    "model '{}' with trace driver must declare negative_mutation.find and .replace",
                    model.name
                ),
            );
        }
    }
}

fn lean_declares_theorem(cleaned_text: &str, full_or_short: &str) -> bool {
    let short = full_or_short.rsplit('.').next().unwrap_or(full_or_short);
    for line in cleaned_text.lines() {
        let words = split_ident_words(line);
        for (idx, w) in words.iter().enumerate() {
            if matches!(*w, "theorem" | "lemma")
                && let Some(name) = words.get(idx + 1)
                && (*name == full_or_short || *name == short)
            {
                return true;
            }
        }
    }
    false
}

fn audit_lean_model(root: &Path, model: &ModelEntry, findings: &mut Vec<AuditFinding>) {
    let sources: Vec<String> = if model.sources.is_empty() {
        vec![model.spec.clone()]
    } else {
        model.sources.clone()
    };
    let mut combined_cleaned = String::new();
    for src_rel in &sources {
        let path = root.join(src_rel);
        let Ok(raw) = fs::read_to_string(&path) else {
            push_audit(
                findings,
                "lean-source",
                UnknownReason::UnverifiedModel,
                format!("formal/manifest.toml: missing Lean source '{src_rel}'"),
            );
            continue;
        };
        for (reason, msg) in scan_lean_audit_escapes(src_rel, &raw) {
            push_audit(findings, "lean-escape", reason, msg);
        }
        combined_cleaned.push_str(&strip_lean_comments(&raw));
        combined_cleaned.push('\n');
    }
    if model.witness_theorems.is_empty() {
        push_audit(
            findings,
            "lean-witness",
            UnknownReason::EmptyProperties,
            format!(
                "lean model '{}' must declare non-empty witness_theorems",
                model.name
            ),
        );
    }
    for witness in &model.witness_theorems {
        if !witness.contains("witness") {
            push_audit(
                findings,
                "lean-witness",
                UnknownReason::EmptyProperties,
                format!(
                    "lean model '{}' witness_theorem '{witness}' must carry a *_witness name",
                    model.name
                ),
            );
        }
        if !model.theorems.is_empty() && !model.theorems.contains(witness) {
            push_audit(
                findings,
                "lean-witness",
                UnknownReason::EmptyProperties,
                format!(
                    "lean model '{}' witness_theorem '{witness}' must also appear in theorems",
                    model.name
                ),
            );
        }
        if !combined_cleaned.is_empty() && !lean_declares_theorem(&combined_cleaned, witness) {
            push_audit(
                findings,
                "lean-witness",
                UnknownReason::EmptyProperties,
                format!(
                    "lean model '{}' witness_theorem '{witness}' not found in Lean sources",
                    model.name
                ),
            );
        }
    }
    if let Some(aeneas_out) = &model.aeneas_output
        && !sources
            .iter()
            .any(|s| normalize_rel(s) == normalize_rel(aeneas_out))
    {
        push_audit(
            findings,
            "aeneas-output",
            UnknownReason::UnverifiedModel,
            format!(
                "model '{}' aeneas_output '{aeneas_out}' must be listed in sources",
                model.name
            ),
        );
    }
}

fn strip_rust_comments_and_strings(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let mut block_depth = 0_usize;
    while i < bytes.len() {
        let ch = bytes[i];
        let nxt = bytes.get(i + 1).copied();
        if block_depth > 0 {
            if ch == b'/' && nxt == Some(b'*') {
                block_depth += 1;
                i += 2;
            } else if ch == b'*' && nxt == Some(b'/') {
                block_depth -= 1;
                i += 2;
            } else {
                out.push(if ch == b'\n' { '\n' } else { ' ' });
                i += 1;
            }
            continue;
        }
        if ch == b'/' && nxt == Some(b'/') {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if ch == b'/' && nxt == Some(b'*') {
            block_depth = 1;
            i += 2;
            continue;
        }
        if ch == b'r'
            && matches!(nxt, Some(b'"' | b'#'))
            && let Some(next_idx) = skip_rust_raw_string(bytes, i, &mut out)
        {
            i = next_idx;
            continue;
        }
        if ch == b'"' {
            out.push_str("\"\"");
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i += 2;
                } else if bytes[i] == b'"' {
                    i += 1;
                    break;
                } else {
                    if bytes[i] == b'\n' {
                        out.push('\n');
                    }
                    i += 1;
                }
            }
            continue;
        }
        if ch == b'\''
            && let Some(next_idx) = skip_rust_char_lit(bytes, i, &mut out)
        {
            i = next_idx;
            continue;
        }
        let c = text[i..].chars().next().unwrap_or('\0');
        out.push(c);
        i += c.len_utf8();
    }
    out
}

fn skip_rust_raw_string(bytes: &[u8], start: usize, out: &mut String) -> Option<usize> {
    let mut i = start + 1;
    let mut hashes = 0_usize;
    while i < bytes.len() && bytes[i] == b'#' {
        hashes += 1;
        i += 1;
    }
    if i >= bytes.len() || bytes[i] != b'"' {
        return None;
    }
    out.push_str("\"\"");
    i += 1;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            out.push('\n');
        }
        if bytes[i] == b'"'
            && bytes
                .get(i + 1..i + 1 + hashes)
                .is_some_and(|s| s.iter().all(|b| *b == b'#'))
        {
            return Some(i + 1 + hashes);
        }
        i += 1;
    }
    Some(bytes.len())
}

fn skip_rust_char_lit(bytes: &[u8], start: usize, out: &mut String) -> Option<usize> {
    if bytes.get(start + 1) == Some(&b'\\') {
        let mut i = start + 3;
        while i < bytes.len() && i <= start + 10 {
            if bytes[i] == b'\'' {
                out.push(' ');
                return Some(i + 1);
            }
            i += 1;
        }
        return None;
    }
    if bytes.get(start + 2) == Some(&b'\'') {
        out.push(' ');
        return Some(start + 3);
    }
    None
}

fn strip_rust_cfg_test_blocks(cleaned: &str) -> String {
    let bytes = cleaned.as_bytes();
    let mut out = String::with_capacity(cleaned.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'#'
            && let Some(after_attr) = match_cfg_test_attr(bytes, i)
        {
            i = skip_attributed_item(bytes, after_attr, &mut out);
            continue;
        }
        let c = cleaned[i..].chars().next().unwrap_or('\0');
        out.push(c);
        i += c.len_utf8();
    }
    out
}

fn match_cfg_test_attr(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = start + 1;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if bytes.get(i) != Some(&b'[') {
        return None;
    }
    let mut depth = 1_usize;
    i += 1;
    let mut compact = String::new();
    while i < bytes.len() && depth > 0 {
        let b = bytes[i];
        if b == b'[' {
            depth += 1;
        } else if b == b']' {
            depth -= 1;
        }
        if depth > 0 && !b.is_ascii_whitespace() {
            compact.push(b as char);
        }
        i += 1;
    }
    (compact == "cfg(test)").then_some(i)
}

fn skip_attributed_item(bytes: &[u8], mut i: usize, out: &mut String) -> usize {
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            if bytes[i] == b'\n' {
                out.push('\n');
            }
            i += 1;
        }
        if bytes.get(i) == Some(&b'#') {
            while i < bytes.len() && bytes[i] != b']' {
                if bytes[i] == b'\n' {
                    out.push('\n');
                }
                i += 1;
            }
            i = (i + 1).min(bytes.len());
            continue;
        }
        break;
    }
    while i < bytes.len() && bytes[i] != b'{' && bytes[i] != b';' {
        if bytes[i] == b'\n' {
            out.push('\n');
        }
        i += 1;
    }
    if bytes.get(i) == Some(&b';') {
        return i + 1;
    }
    if bytes.get(i) == Some(&b'{') {
        let mut depth = 1_usize;
        i += 1;
        while i < bytes.len() && depth > 0 {
            if bytes[i] == b'{' {
                depth += 1;
            } else if bytes[i] == b'}' {
                depth -= 1;
            } else if bytes[i] == b'\n' {
                out.push('\n');
            }
            i += 1;
        }
    }
    i
}

fn extract_rust_pub_fns(product_code: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in product_code.lines() {
        let words: Vec<&str> = line
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .filter(|w| !w.is_empty())
            .collect();
        for idx in 0..words.len() {
            if words[idx] == "pub" {
                let fn_pos = if words.get(idx + 1) == Some(&"fn") {
                    Some(idx + 2)
                } else if words.get(idx + 1) == Some(&"const") && words.get(idx + 2) == Some(&"fn")
                {
                    Some(idx + 3)
                } else {
                    None
                };
                if let Some(p) = fn_pos
                    && let Some(name) = words.get(p)
                    && !out.iter().any(|existing| existing == name)
                {
                    out.push((*name).to_owned());
                }
            }
        }
    }
    out
}

fn contains_rust_fn_call(product_code: &str, fn_name: &str) -> bool {
    let bytes = product_code.as_bytes();
    let needle = fn_name.as_bytes();
    let mut pos = 0;
    while let Some(offset) = product_code[pos..].find(fn_name) {
        let idx = pos + offset;
        let before_ok =
            idx == 0 || !(bytes[idx - 1].is_ascii_alphanumeric() || bytes[idx - 1] == b'_');
        let after_idx = idx + needle.len();
        let after_ok = after_idx == bytes.len()
            || !(bytes[after_idx].is_ascii_alphanumeric() || bytes[after_idx] == b'_');
        if before_ok && after_ok {
            let prev_tok = product_code[..idx]
                .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .rfind(|w| !w.is_empty());
            let mut next_non_ws = after_idx;
            while next_non_ws < bytes.len() && bytes[next_non_ws].is_ascii_whitespace() {
                next_non_ws += 1;
            }
            if prev_tok != Some("fn") && bytes.get(next_non_ws) == Some(&b'(') {
                return true;
            }
        }
        pos = after_idx;
    }
    false
}

fn is_rust_test_source_path(rel: &str) -> bool {
    if rel.starts_with("crates/test-support/") || rel.contains("/tests/") {
        return true;
    }
    let file_name = Path::new(rel)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    file_name == "tests.rs"
        || file_name == "test.rs"
        || file_name.ends_with("_test.rs")
        || file_name.ends_with("_tests.rs")
}

fn collect_product_rs_files(root: &Path) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    let crates_dir = root.join("crates");
    if let Ok(entries) = fs::read_dir(&crates_dir) {
        let mut crate_dirs: Vec<PathBuf> =
            entries.filter_map(Result::ok).map(|e| e.path()).collect();
        crate_dirs.sort();
        for cdir in crate_dirs {
            walk_rs_files(root, &cdir.join("src"), &mut out);
        }
    }
    walk_rs_files(root, &root.join("src"), &mut out);
    out.retain(|(rel, _)| !is_rust_test_source_path(rel));
    out
}

fn walk_rs_files(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(Result::ok).map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            walk_rs_files(root, &path, out);
        } else if path.extension().is_some_and(|e| e == "rs")
            && let Ok(rel) = path.strip_prefix(root)
        {
            out.push((normalize_rel(&rel.to_string_lossy()), path));
        }
    }
}

fn audit_aeneas_callers(root: &Path, models: &[ModelEntry], findings: &mut Vec<AuditFinding>) {
    let aeneas_sources: Vec<String> = models
        .iter()
        .filter_map(|m| m.aeneas_source.as_ref())
        .map(|s| normalize_rel(s))
        .collect();
    if aeneas_sources.is_empty() {
        return;
    }
    let mut uncalled_by_src: Vec<(String, BTreeSet<String>)> = Vec::new();
    for src_rel in &aeneas_sources {
        let src_path = root.join(src_rel);
        let Ok(raw) = fs::read_to_string(&src_path) else {
            push_audit(
                findings,
                "aeneas-caller",
                UnknownReason::UnverifiedModel,
                format!("missing aeneas_source '{src_rel}'"),
            );
            continue;
        };
        let stripped = strip_rust_cfg_test_blocks(&strip_rust_comments_and_strings(&raw));
        let pub_fns = extract_rust_pub_fns(&stripped);
        if pub_fns.is_empty() {
            push_audit(
                findings,
                "aeneas-caller",
                UnknownReason::MissingCaller,
                format!("{src_rel}: aeneas_source declares zero pub fn kernels"),
            );
            continue;
        }
        uncalled_by_src.push((src_rel.clone(), pub_fns.into_iter().collect()));
    }
    if uncalled_by_src.is_empty() {
        return;
    }
    for (rel, path) in collect_product_rs_files(root) {
        if uncalled_by_src
            .iter()
            .all(|(_, pending)| pending.is_empty())
        {
            break;
        }
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let any_mention = uncalled_by_src.iter().any(|(src_rel, pending)| {
            *src_rel != rel && pending.iter().any(|fn_name| raw.contains(fn_name.as_str()))
        });
        if !any_mention {
            continue;
        }
        let product = strip_rust_cfg_test_blocks(&strip_rust_comments_and_strings(&raw));
        for (src_rel, pending) in &mut uncalled_by_src {
            if *src_rel == rel {
                continue;
            }
            pending.retain(|fn_name| !contains_rust_fn_call(&product, fn_name));
        }
    }
    for (src_rel, pending) in uncalled_by_src {
        for fn_name in pending {
            push_audit(
                findings,
                "aeneas-caller",
                UnknownReason::MissingCaller,
                format!(
                    "aeneas-uncalled-kernel: {src_rel}: pub fn '{fn_name}' has zero production callers"
                ),
            );
        }
    }
}

fn audit_kani_file(rel: &str, raw_text: &str, findings: &mut Vec<AuditFinding>) {
    let cleaned = strip_rust_comments_and_strings(raw_text);
    let compact_all: String = cleaned
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .collect();
    let mut search_from = 0_usize;
    while let Some(attr_off) = cleaned[search_from..].find("#[kani::proof") {
        let attr_idx = search_from + attr_off;
        let after_header = &cleaned[attr_idx..];
        let contract_target = after_header
            .strip_prefix("#[kani::proof_for_contract(")
            .and_then(|rest| rest.split_once(")]"))
            .map(|(target, _)| target.trim().rsplit("::").next().unwrap_or(target.trim()));
        let Some(fn_off) = after_header.find("fn ") else {
            break;
        };
        let fn_rest = &after_header[fn_off + 3..];
        let fn_name: String = fn_rest
            .trim_start()
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        let Some(open_off) = fn_rest.find('{') else {
            break;
        };
        let body_start = attr_idx + fn_off + 3 + open_off + 1;
        let bytes = cleaned.as_bytes();
        let mut depth = 1_usize;
        let mut idx = body_start;
        while idx < bytes.len() && depth > 0 {
            if bytes[idx] == b'{' {
                depth += 1;
            } else if bytes[idx] == b'}' {
                depth -= 1;
            }
            idx += 1;
        }
        let body_end = if depth == 0 {
            idx.saturating_sub(1)
        } else {
            cleaned.len()
        };
        let body = &cleaned[body_start..body_end];
        check_kani_harness_body(rel, &fn_name, contract_target, body, &compact_all, findings);
        search_from = idx;
    }
}

fn check_kani_harness_body(
    rel: &str,
    fn_name: &str,
    contract_target: Option<&str>,
    body: &str,
    compact_all: &str,
    findings: &mut Vec<AuditFinding>,
) {
    let body_compact: String = body.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    let has_assert = body_compact.contains("assert!(")
        || body_compact.contains("assert_eq!(")
        || body_compact.contains("assert_ne!(")
        || body_compact.contains("kani::assert(");
    if let Some(target_fn) = contract_target {
        let needle = format!("fn{target_fn}(");
        let has_ensures = compact_all.contains("#[kani::ensures(") && compact_all.contains(&needle);
        if !has_ensures && !has_assert {
            push_audit(
                findings,
                "kani-postcondition",
                UnknownReason::EmptyProperties,
                format!(
                    "{rel}: #[kani::proof_for_contract({target_fn})] '{fn_name}' lacks #[kani::ensures(...)] postcondition"
                ),
            );
        }
    } else if !has_assert {
        push_audit(
            findings,
            "kani-postcondition",
            UnknownReason::EmptyProperties,
            format!("{rel}: #[kani::proof] '{fn_name}' has no assert! postcondition"),
        );
    }
    if !body_compact.contains("kani::cover!(") {
        push_audit(
            findings,
            "kani-cover",
            UnknownReason::EmptyProperties,
            format!("{rel}: #[kani::proof] '{fn_name}' has no kani::cover! reachability check"),
        );
    }
}

fn audit_kani_targets(
    root: &Path,
    models: &[ModelEntry],
    explicit_paths: &[PathBuf],
    findings: &mut Vec<AuditFinding>,
) {
    let mut targets: Vec<(String, PathBuf)> = Vec::new();
    if explicit_paths.is_empty() {
        for m in models.iter().filter(|m| m.backend == FormalBackend::Kani) {
            let mut files = vec![m.spec.clone()];
            files.extend(m.sources.iter().cloned());
            for rel in files {
                let full = root.join(&rel);
                if full.is_file() {
                    targets.push((normalize_rel(&rel), full));
                } else {
                    push_audit(
                        findings,
                        "kani-source",
                        UnknownReason::UnverifiedModel,
                        format!("missing Kani harness file '{rel}'"),
                    );
                }
            }
        }
        walk_rs_files(root, &root.join("symbolic/src"), &mut targets);
    } else {
        for p in explicit_paths {
            let full = if p.is_absolute() {
                p.clone()
            } else {
                root.join(p)
            };
            if full.extension().is_some_and(|e| e == "rs") && full.is_file() {
                let rel = full.strip_prefix(root).map_or_else(
                    |_| p.to_string_lossy().into_owned(),
                    |r| r.to_string_lossy().into_owned(),
                );
                targets.push((normalize_rel(&rel), full));
            }
        }
    }
    targets.sort_by(|a, b| a.0.cmp(&b.0));
    targets.dedup_by(|a, b| a.0 == b.0);
    for (rel, full) in targets {
        if let Ok(raw) = fs::read_to_string(&full) {
            audit_kani_file(&rel, &raw, findings);
        }
    }
}

fn audit_orphan_formal_files(
    root: &Path,
    declared_files: &BTreeSet<String>,
    findings: &mut Vec<AuditFinding>,
) {
    let formal_dir = root.join("formal");
    let mut found = Vec::new();
    collect_formal_artifacts(root, &formal_dir, &mut found);
    found.sort();
    for rel in found {
        if !declared_files.contains(&rel) {
            push_audit(
                findings,
                "orphan-formal-file",
                UnknownReason::UnverifiedModel,
                format!(
                    "undeclared formal model file '{rel}': register it in formal/manifest.toml"
                ),
            );
        }
    }
}

fn collect_formal_artifacts(root: &Path, dir: &Path, out: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if path.is_dir() {
            collect_formal_artifacts(root, &path, out);
        } else if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| matches!(ext, "tla" | "cfg" | "lean"))
            && let Ok(rel) = path.strip_prefix(root)
        {
            out.push(normalize_rel(&rel.to_string_lossy()));
        }
    }
}

fn collect_declared_files_and_mirrors(
    root: &Path,
    models: &[ModelEntry],
    has_quality_bites: bool,
    quality_bites: &BTreeSet<String>,
    findings: &mut Vec<AuditFinding>,
) -> (BTreeSet<String>, BTreeSet<String>) {
    let mut declared_files = BTreeSet::new();
    let mut declared_mirrors = BTreeSet::new();
    for m in models {
        if !m.spec.is_empty() {
            declared_files.insert(normalize_rel(&m.spec));
        }
        if !m.config.is_empty() {
            declared_files.insert(normalize_rel(&m.config));
        }
        if !m.planted_fault_spec.is_empty() {
            declared_files.insert(normalize_rel(&m.planted_fault_spec));
        }
        for s in &m.sources {
            declared_files.insert(normalize_rel(s));
        }
        if let Some(a_out) = &m.aeneas_output {
            declared_files.insert(normalize_rel(a_out));
        }
        for mir in &m.mirrors {
            let norm = normalize_rel(mir);
            if !root.join(&norm).is_file() {
                push_audit(
                    findings,
                    "mirrors",
                    UnknownReason::DriftedMirrors,
                    format!("model '{}' mirror missing on disk: '{norm}'", m.name),
                );
            }
            declared_mirrors.insert(norm);
        }
        if has_quality_bites && m.code_bites.is_empty() {
            push_audit(
                findings,
                "code-bites",
                UnknownReason::EmptyProperties,
                format!("model '{}' must declare non-empty code_bites", m.name),
            );
        }
        for cb in &m.code_bites {
            if !quality_bites.contains(cb) {
                push_audit(
                    findings,
                    "code-bites",
                    UnknownReason::UnverifiedModel,
                    format!(
                        "model '{}' references unknown quality formal bite '{cb}'",
                        m.name
                    ),
                );
            }
        }
    }
    (declared_files, declared_mirrors)
}

fn resolve_formal_root(root: &Path) -> PathBuf {
    let abs = if root.is_absolute() {
        root.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(root)
    };
    fs::canonicalize(&abs).unwrap_or(abs)
}

#[must_use]
pub fn run_formal_audit(
    root: &Path,
    options: &AuditOptions,
    executor: &dyn CommandExecutor,
) -> FormalAuditReport {
    let resolved_root = resolve_formal_root(root);
    let root = resolved_root.as_path();
    let mut findings = Vec::new();
    let only_symbolic = !options.paths.is_empty()
        && options.paths.iter().all(|p| {
            let s = normalize_rel(&p.to_string_lossy());
            s.starts_with("symbolic/") || Path::new(&s).extension().is_some_and(|e| e == "rs")
        });
    if only_symbolic {
        audit_kani_targets(root, &[], &options.paths, &mut findings);
        return build_audit_report(0, findings);
    }

    let manifest_path = options
        .manifest
        .clone()
        .unwrap_or_else(|| root.join(MANIFEST_PATH));
    let manifest = match load_manifest(&manifest_path) {
        Ok(m) => m,
        Err(err) => {
            push_audit(
                &mut findings,
                "manifest",
                UnknownReason::UnverifiedModel,
                format!("{}: {err}", manifest_path.display()),
            );
            return build_audit_report(0, findings);
        }
    };
    let model_bites = load_audit_model_bites(root, &manifest.models, &mut findings);
    let (has_qbites, quality_bites) = load_quality_formal_bites(root, &mut findings);
    let (binding_mirrors, synced_sha) = parse_binding_formal_meta(root, &mut findings);

    for model in &manifest.models {
        match model.backend {
            FormalBackend::Tla
            | FormalBackend::Quint
            | FormalBackend::Bounded
            | FormalBackend::Stateful => {
                audit_tla_or_sm_model(root, model, &model_bites, &mut findings);
            }
            FormalBackend::Lean | FormalBackend::Aeneas => {
                if !model.sources.is_empty() || is_lean_extension(&model.spec) {
                    audit_lean_model(root, model, &mut findings);
                }
            }
            FormalBackend::Kani | FormalBackend::Dst => {}
        }
    }
    audit_aeneas_callers(root, &manifest.models, &mut findings);
    let (declared_files, declared_mirrors) = collect_declared_files_and_mirrors(
        root,
        &manifest.models,
        has_qbites,
        &quality_bites,
        &mut findings,
    );
    audit_orphan_formal_files(root, &declared_files, &mut findings);
    audit_mirror_parity(&declared_mirrors, &binding_mirrors, &mut findings);
    if let Some(sha) = &synced_sha {
        audit_synced_git_ancestry(root, sha, &binding_mirrors, executor, &mut findings);
    }
    audit_kani_targets(root, &manifest.models, &options.paths, &mut findings);
    build_audit_report(manifest.models.len(), findings)
}

fn load_audit_model_bites(
    root: &Path,
    models: &[ModelEntry],
    findings: &mut Vec<AuditFinding>,
) -> Vec<ModelBite> {
    let needs_bites = models.iter().any(|m| {
        matches!(
            m.backend,
            FormalBackend::Tla
                | FormalBackend::Quint
                | FormalBackend::Bounded
                | FormalBackend::Stateful
        )
    });
    let bites_path = root.join(MODEL_BITES_PATH);
    if !bites_path.is_file() {
        if needs_bites {
            push_audit(
                findings,
                "model-bites",
                UnknownReason::EmptyProperties,
                format!("missing required {MODEL_BITES_PATH}"),
            );
        }
        return Vec::new();
    }
    match fs::read_to_string(&bites_path)
        .map_err(FormalError::from)
        .and_then(|t| parse_model_bites(&t))
    {
        Ok(b) => b,
        Err(err) => {
            push_audit(
                findings,
                "model-bites",
                UnknownReason::UnverifiedModel,
                format!("{MODEL_BITES_PATH}: {err}"),
            );
            Vec::new()
        }
    }
}

fn audit_mirror_parity(
    declared_mirrors: &BTreeSet<String>,
    binding_mirrors: &BTreeSet<String>,
    findings: &mut Vec<AuditFinding>,
) {
    let missing_in_binding: Vec<&String> = declared_mirrors.difference(binding_mirrors).collect();
    if !missing_in_binding.is_empty() {
        push_audit(
            findings,
            "mirror-parity",
            UnknownReason::DriftedMirrors,
            format!(
                "docs/process/binding.md '- Mirrors:' missing paths declared in formal/manifest.toml: {missing_in_binding:?}"
            ),
        );
    }
    let extra_in_binding: Vec<&String> = binding_mirrors.difference(declared_mirrors).collect();
    if !extra_in_binding.is_empty() {
        push_audit(
            findings,
            "mirror-parity",
            UnknownReason::DriftedMirrors,
            format!(
                "formal/manifest.toml mirrors missing paths listed in docs/process/binding.md: {extra_in_binding:?}"
            ),
        );
    }
}

fn build_audit_report(models_checked: usize, findings: Vec<AuditFinding>) -> FormalAuditReport {
    if let Some(first) = findings.first() {
        let verdict = ProofVerdict::Unknown {
            reason: first.reason,
            detail: first.message.clone(),
        };
        FormalAuditReport {
            passed: false,
            verdict,
            models_checked,
            findings,
        }
    } else {
        let detail = format!("audited {models_checked} formal model(s) with zero static gaps");
        FormalAuditReport {
            passed: true,
            verdict: ProofVerdict::Proved {
                states: models_checked as u64,
                depth: 1,
                detail,
            },
            models_checked,
            findings,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelCheckResult {
    pub name: String,
    pub backend: String,
    pub passed: bool,
    pub verdict: ProofVerdict,
    pub cached: bool,
    pub cache_key: String,
    pub states_explored: usize,
    pub max_depth: usize,
    pub violated_invariant: Option<String>,
    pub detail: String,
    pub bite_verified: Option<bool>,
    pub trace: Option<CounterexampleTrace>,
}

impl ModelCheckResult {
    fn to_json_value(&self) -> JsonValue {
        JsonValue::Object(vec![
            (String::from("name"), JsonValue::Str(self.name.clone())),
            (
                String::from("backend"),
                JsonValue::Str(self.backend.clone()),
            ),
            (String::from("passed"), JsonValue::Bool(self.passed)),
            (String::from("verdict"), self.verdict.to_json_value()),
            (String::from("cached"), JsonValue::Bool(self.cached)),
            (
                String::from("cache_key"),
                JsonValue::Str(self.cache_key.clone()),
            ),
            (
                String::from("states_explored"),
                JsonValue::U64(self.states_explored as u64),
            ),
            (
                String::from("max_depth"),
                JsonValue::U64(self.max_depth as u64),
            ),
            (
                String::from("violated_invariant"),
                self.violated_invariant
                    .as_ref()
                    .map_or(JsonValue::Null, |v| JsonValue::Str(v.clone())),
            ),
            (String::from("detail"), JsonValue::Str(self.detail.clone())),
            (
                String::from("bite_verified"),
                self.bite_verified.map_or(JsonValue::Null, JsonValue::Bool),
            ),
        ])
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormalCheckReport {
    pub passed: bool,
    pub verdict: ProofVerdict,
    pub results: Vec<ModelCheckResult>,
}

impl FormalCheckReport {
    #[must_use]
    pub fn to_json(&self) -> String {
        let rows = self
            .results
            .iter()
            .map(ModelCheckResult::to_json_value)
            .collect();
        JsonValue::Object(vec![
            (String::from("passed"), JsonValue::Bool(self.passed)),
            (String::from("verdict"), self.verdict.to_json_value()),
            (String::from("results"), JsonValue::Array(rows)),
        ])
        .to_json()
    }

    #[must_use]
    pub fn format_text(&self) -> String {
        let mut out = String::new();
        let status = if self.passed { "pass" } else { "fail" };
        let _ = writeln!(
            out,
            "ratchet formal check: {status} (verdict={}, models={})",
            self.verdict.status_str(),
            self.results.len()
        );
        for res in &self.results {
            let tag = if res.passed { "PASS" } else { "FAIL" };
            let cache_note = if res.cached { " [cached]" } else { "" };
            let _ = writeln!(
                out,
                "  [{tag}] {} ({}, {}){cache_note}: {} (states={})",
                res.name,
                res.backend,
                res.verdict.status_str(),
                res.detail,
                res.states_explored
            );
            if let Some(trace) = &res.trace {
                let chart = render_mermaid_statechart(trace);
                for line in chart.lines() {
                    let _ = writeln!(out, "    {line}");
                }
            }
        }
        out
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CacheRecord {
    name: String,
    backend: String,
    passed: bool,
    verdict: ProofVerdict,
    states_explored: usize,
    max_depth: usize,
    violated_invariant: Option<String>,
    detail: String,
}

#[must_use]
pub fn resolve_formal_cache_path(root: &Path) -> PathBuf {
    if let Some(dirs) = git_dirs(root) {
        dirs.common_dir.join(COMMON_CACHE_REL)
    } else {
        root.join(CACHE_PATH)
    }
}

fn load_cache(root: &Path) -> BTreeMap<String, CacheRecord> {
    let path = resolve_formal_cache_path(root);
    let Ok(text) = fs::read_to_string(path) else {
        return BTreeMap::new();
    };
    let Ok(val) = parse_json(&text) else {
        return BTreeMap::new();
    };
    let Some(entries) = val.get("entries").and_then(JsonValue::as_object) else {
        return BTreeMap::new();
    };
    let mut map = BTreeMap::new();
    for (key, rec) in entries {
        let passed = rec
            .get("passed")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false);
        let states_explored = rec
            .get("states_explored")
            .and_then(JsonValue::as_u64)
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(0);
        let max_depth = rec
            .get("max_depth")
            .and_then(JsonValue::as_u64)
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(0);
        let detail = rec
            .get("detail")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .to_owned();
        let verdict = rec
            .get("verdict")
            .and_then(ProofVerdict::from_json_value)
            .unwrap_or_else(|| {
                if passed {
                    ProofVerdict::Proved {
                        states: states_explored as u64,
                        depth: max_depth as u64,
                        detail: detail.clone(),
                    }
                } else {
                    ProofVerdict::Unknown {
                        reason: UnknownReason::UnverifiedModel,
                        detail: detail.clone(),
                    }
                }
            });
        map.insert(
            key.clone(),
            CacheRecord {
                name: rec
                    .get("name")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("")
                    .to_owned(),
                backend: rec
                    .get("backend")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("")
                    .to_owned(),
                passed,
                verdict,
                states_explored,
                max_depth,
                violated_invariant: rec
                    .get("violated_invariant")
                    .and_then(JsonValue::as_str)
                    .map(str::to_owned),
                detail,
            },
        );
    }
    map
}

fn save_cache(root: &Path, entries: &BTreeMap<String, CacheRecord>) -> Result<(), FormalError> {
    let path = resolve_formal_cache_path(root);
    let parent = path.parent().unwrap_or(root);
    fs::create_dir_all(parent).map_err(|e| FormalError::Io(e.to_string()))?;
    let obj_fields = entries
        .iter()
        .map(|(k, rec)| {
            (
                k.clone(),
                JsonValue::Object(vec![
                    (String::from("name"), JsonValue::Str(rec.name.clone())),
                    (String::from("backend"), JsonValue::Str(rec.backend.clone())),
                    (String::from("passed"), JsonValue::Bool(rec.passed)),
                    (String::from("verdict"), rec.verdict.to_json_value()),
                    (
                        String::from("states_explored"),
                        JsonValue::U64(rec.states_explored as u64),
                    ),
                    (
                        String::from("max_depth"),
                        JsonValue::U64(rec.max_depth as u64),
                    ),
                    (
                        String::from("violated_invariant"),
                        rec.violated_invariant
                            .as_ref()
                            .map_or(JsonValue::Null, |v| JsonValue::Str(v.clone())),
                    ),
                    (String::from("detail"), JsonValue::Str(rec.detail.clone())),
                ]),
            )
        })
        .collect();
    let payload = JsonValue::Object(vec![
        (String::from("version"), JsonValue::U64(CACHE_VERSION)),
        (String::from("entries"), JsonValue::Object(obj_fields)),
    ])
    .to_json();
    fs::write(path, format!("{payload}\n")).map_err(|e| FormalError::Io(e.to_string()))
}

fn collect_transitive_formal_inputs(root: &Path, model: &ModelEntry) -> Vec<String> {
    let mut visited = BTreeSet::new();
    let mut queue = VecDeque::new();
    for initial in [&model.spec, &model.config, &model.planted_fault_spec] {
        if !initial.is_empty() {
            queue.push_back(normalize_rel(initial));
        }
    }
    if root.join(MODEL_BITES_PATH).is_file() {
        queue.push_back(String::from(MODEL_BITES_PATH));
    }
    for s in &model.sources {
        queue.push_back(normalize_rel(s));
    }
    for mir in &model.mirrors {
        queue.push_back(normalize_rel(mir));
    }
    if let Some(a_src) = &model.aeneas_source {
        queue.push_back(normalize_rel(a_src));
    }
    if let Some(a_out) = &model.aeneas_output {
        queue.push_back(normalize_rel(a_out));
    }
    for test_name in [&model.differential_test, &model.driver_test] {
        if !test_name.is_empty() {
            enqueue_matching_test_files(root, test_name, &mut queue);
        }
    }
    while let Some(rel) = queue.pop_front() {
        if rel.is_empty() || !visited.insert(rel.clone()) {
            continue;
        }
        let full = root.join(&rel);
        let Ok(text) = fs::read_to_string(&full) else {
            continue;
        };
        if is_lean_extension(&rel) {
            enqueue_lean_imports(root, &full, &text, &mut queue);
        } else if is_tla_extension(&rel) {
            enqueue_tla_extends(root, &full, &text, &mut queue);
        }
    }
    visited.into_iter().collect()
}

fn enqueue_lean_imports(root: &Path, file: &Path, text: &str, queue: &mut VecDeque<String>) {
    let parent = file.parent().unwrap_or(root);
    for line in strip_lean_comments(text).lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("import ") else {
            continue;
        };
        for mod_tok in rest.split_whitespace() {
            let rel_mod = format!("{}.lean", mod_tok.replace('.', "/"));
            let leaf_mod = format!("{}.lean", mod_tok.rsplit('.').next().unwrap_or(mod_tok));
            for cand in [
                parent.join(&rel_mod),
                parent.join(&leaf_mod),
                root.join("formal/lean").join(&rel_mod),
                root.join("formal").join(&rel_mod),
            ] {
                if cand.is_file()
                    && let Ok(rel) = cand.strip_prefix(root)
                {
                    queue.push_back(normalize_rel(&rel.to_string_lossy()));
                }
            }
        }
    }
}

fn enqueue_tla_extends(root: &Path, file: &Path, text: &str, queue: &mut VecDeque<String>) {
    let parent = file.parent().unwrap_or(root);
    for line in text.lines() {
        let Some(rest) = line.trim().strip_prefix("EXTENDS ") else {
            continue;
        };
        for item in rest.split(',') {
            let mod_name = item.trim();
            if mod_name.is_empty() {
                continue;
            }
            let cand = parent.join(format!("{mod_name}.tla"));
            if cand.is_file()
                && let Ok(rel) = cand.strip_prefix(root)
            {
                queue.push_back(normalize_rel(&rel.to_string_lossy()));
            }
        }
    }
}

fn enqueue_matching_test_files(root: &Path, test_target: &str, queue: &mut VecDeque<String>) {
    let crates_dir = root.join("crates");
    let Ok(entries) = fs::read_dir(&crates_dir) else {
        return;
    };
    let target_rs = format!("{test_target}.rs");
    for entry in entries.filter_map(Result::ok) {
        let tests_dir = entry.path().join("tests");
        let direct = tests_dir.join(&target_rs);
        if direct.is_file()
            && let Ok(rel) = direct.strip_prefix(root)
        {
            queue.push_back(normalize_rel(&rel.to_string_lossy()));
        }
        let nested_main = tests_dir.join(test_target).join("main.rs");
        if nested_main.is_file()
            && let Ok(rel) = nested_main.strip_prefix(root)
        {
            queue.push_back(normalize_rel(&rel.to_string_lossy()));
        }
    }
}

fn fingerprint_binary_path(bin_path: &str) -> String {
    let p = Path::new(bin_path);
    if p.is_file()
        && let Ok(meta) = fs::metadata(p)
    {
        let mtime_ns = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos());
        return format!("{bin_path}|size={}|mtime={mtime_ns}", meta.len());
    }
    bin_path.to_owned()
}

fn append_prover_fingerprint(
    material: &mut String,
    meta: &FormalMeta,
    model: &ModelEntry,
    prover_cmd: &str,
) {
    let _ = writeln!(
        material,
        "meta={}|{}|{}|{}|{}|{}|{}|{}|{}",
        meta.tla_rs_version,
        meta.lean_version,
        meta.aeneas_version,
        meta.charon_toolchain,
        meta.tla_bin,
        meta.lean_bin,
        meta.charon_bin,
        meta.aeneas_bin,
        meta.kani_cmd
    );
    match model.backend {
        FormalBackend::Tla => {
            let bin = if prover_cmd.trim().is_empty() {
                resolve_tla_binary(meta).unwrap_or_default()
            } else {
                prover_cmd.to_owned()
            };
            let _ = writeln!(material, "resolved_tla={}", fingerprint_binary_path(&bin));
        }
        FormalBackend::Lean | FormalBackend::Aeneas => {
            let lean_bin = if !prover_cmd.trim().is_empty() && model.aeneas_source.is_none() {
                prover_cmd.to_owned()
            } else {
                resolve_lean_binary(meta)
            };
            let (charon, aeneas) = resolve_charon_and_aeneas(meta);
            let _ = writeln!(
                material,
                "resolved_lean={}|{}|{}",
                fingerprint_binary_path(&lean_bin),
                fingerprint_binary_path(&charon),
                fingerprint_binary_path(&aeneas)
            );
        }
        FormalBackend::Kani => {
            let env_kani = first_env_var(&["RATCHET_KANI_CMD"]);
            let cmd = resolve_kani_cmd(meta, prover_cmd, &env_kani);
            let _ = writeln!(material, "resolved_kani={}", fingerprint_binary_path(cmd));
        }
        FormalBackend::Quint
        | FormalBackend::Bounded
        | FormalBackend::Stateful
        | FormalBackend::Dst => {
            let _ = writeln!(
                material,
                "resolved_prover={}",
                fingerprint_binary_path(prover_cmd)
            );
        }
    }
    for key in [
        "RATCHET_FORMAL_CACHE_DIR",
        "RATCHET_TIER2_CACHE_DIR",
        "RATCHET_TLA_BIN",
        "MORPHEUS_TLA_BIN",
        "RATCHET_LEAN_BIN",
        "MORPHEUS_LEAN_BIN",
        "RATCHET_CHARON_BIN",
        "RATCHET_AENEAS_BIN",
        "RATCHET_KANI_CMD",
        "RATCHET_TEST_POSTGRES_URL",
        "RATCHET_PG_WRAPPER",
    ] {
        let val = first_env_var(&[key]);
        let _ = writeln!(material, "env:{key}={val}");
    }
}

#[allow(clippy::too_many_arguments)]
fn compute_cache_key(
    root: &Path,
    manifest_path: &Path,
    meta: &FormalMeta,
    model: &ModelEntry,
    prover_cmd: &str,
    allow_bounded: bool,
    model_bites_only: bool,
    seed: &str,
) -> String {
    let mut material = String::new();
    let manifest_bytes = fs::read(manifest_path).unwrap_or_default();
    let _ = writeln!(material, "manifest_sha={}", sha256_hex(&manifest_bytes));
    let _ = writeln!(material, "name={}", model.name);
    let _ = writeln!(material, "backend={}", model.backend.as_str());
    let _ = writeln!(material, "spec={}", model.spec);
    let _ = writeln!(material, "config={}", model.config);
    let _ = writeln!(material, "mode={}", model.mode);
    let _ = writeln!(material, "needs_pg={}", model.needs_pg);
    let _ = writeln!(material, "prover_cmd={prover_cmd}");
    let _ = writeln!(material, "prover_version={}", model.prover_version);
    let _ = writeln!(material, "min_states={}", model.min_states);
    let _ = writeln!(material, "max_states={}", model.max_states);
    let _ = writeln!(material, "min_depth={}", model.min_depth);
    let _ = writeln!(material, "max_depth={:?}", model.max_depth);
    let _ = writeln!(material, "allow_bounded={allow_bounded}");
    let _ = writeln!(material, "model_bites_only={model_bites_only}");
    let _ = writeln!(material, "seed={seed}");
    let _ = writeln!(
        material,
        "hazard_reachability={}",
        model.hazard_reachability.join(",")
    );
    let _ = writeln!(
        material,
        "required_actions={}",
        model.required_actions.join(",")
    );
    let _ = writeln!(
        material,
        "negative_actions={}",
        model.negative_actions.join(",")
    );
    if let Some(neg) = &model.negative_mutation {
        let _ = writeln!(material, "negative_mutation={}->{}", neg.find, neg.replace);
    }
    let _ = writeln!(material, "theorems={}", model.theorems.join(","));
    let _ = writeln!(
        material,
        "witness_theorems={}",
        model.witness_theorems.join(",")
    );
    let _ = writeln!(
        material,
        "aeneas={:?}:{}:{:?}",
        model.aeneas_source, model.aeneas_crate_name, model.aeneas_output
    );
    let _ = writeln!(material, "differential_cmd={}", model.differential_cmd);
    let _ = writeln!(
        material,
        "differential_target={}:{}",
        model.differential_pkg, model.differential_test
    );
    let _ = writeln!(
        material,
        "driver={}:{}:{}",
        model.driver_cmd, model.driver_pkg, model.driver_test
    );
    let _ = writeln!(
        material,
        "allowed_axioms={}",
        model.allowed_axioms.join(",")
    );
    append_prover_fingerprint(&mut material, meta, model, prover_cmd);
    for rel in collect_transitive_formal_inputs(root, model) {
        let bytes = fs::read(root.join(&rel)).unwrap_or_default();
        let _ = writeln!(material, "file:{rel}:{}", sha256_hex(&bytes));
    }
    sha256_hex(material.as_bytes())
}

fn extract_metric(stdout: &str, key: &str) -> Option<usize> {
    for token in stdout.split_whitespace() {
        if let Some(rest) = token.strip_prefix(&format!("{key}="))
            && let Ok(n) = rest
                .trim_matches(|c: char| !c.is_ascii_digit())
                .parse::<usize>()
        {
            return Some(n);
        }
    }
    None
}

fn parse_prover_states_and_depth(output: &str) -> (Option<usize>, Option<usize>) {
    let mut states = extract_metric(output, "states");
    let mut depth = extract_metric(output, "depth");
    for line in output.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("Reachable states:")
            && let Ok(n) = rest.trim().parse::<usize>()
        {
            states = Some(n);
        } else if let Some(before) = trimmed.strip_suffix("distinct states found.")
            && let Some(num_tok) = before.split_whitespace().last()
            && let Ok(n) = num_tok.replace(',', "").parse::<usize>()
        {
            states = Some(n);
        }
        if let Some(rest) = trimmed.strip_prefix("Max depth:")
            && let Ok(n) = rest.trim().parse::<usize>()
        {
            depth = Some(n);
        } else if let Some(rest) =
            trimmed.strip_prefix("The depth of the complete state graph search is")
            && let Ok(n) = rest.trim().trim_end_matches('.').parse::<usize>()
        {
            depth = Some(n);
        }
    }
    (states, depth)
}

fn detect_prover_bounded_cutoff(output: &str) -> Option<String> {
    let lower = output.to_ascii_lowercase();
    for (marker, label) in [
        ("bounded=true", "MaxStates(external)"),
        ("state limit reached", "MaxStates(tla-rs)"),
        ("stopping exploration at state limit", "MaxStates(tla-rs)"),
        ("depth limit reached", "MaxDepth(prover)"),
        ("maxstates", "MaxStates(prover)"),
        ("maxdepth", "MaxDepth(prover)"),
    ] {
        if lower.contains(marker) {
            return Some(String::from(label));
        }
    }
    None
}

fn is_tla_extension(spec_path: &str) -> bool {
    Path::new(spec_path)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("tla"))
}

fn is_lean_extension(spec_path: &str) -> bool {
    Path::new(spec_path)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("lean"))
}

fn shell_quote(raw: &str) -> String {
    format!("'{}'", raw.replace('\'', "'\\''"))
}

fn unique_formal_temp_dir(label: &str) -> Result<PathBuf, FormalError> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!(
        "ratchet-formal-{label}-{}-{nanos}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).map_err(FormalError::from)?;
    Ok(dir)
}

fn first_env_var(keys: &[&str]) -> String {
    for key in keys {
        if let Ok(val) = std::env::var(key)
            && !val.trim().is_empty()
        {
            return val;
        }
    }
    String::new()
}

fn cache_roots_from(custom: &str) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if !custom.is_empty() {
        roots.push(PathBuf::from(custom));
    }
    roots.push(std::env::temp_dir());
    roots.push(PathBuf::from("/tmp"));
    roots
}

fn resolve_formal_env_with(
    primary: &[&str],
    legacy: &str,
    lookup: &dyn Fn(&str) -> String,
) -> (String, Option<String>) {
    for key in primary {
        let val = lookup(key);
        if !val.trim().is_empty() {
            return (val, None);
        }
    }
    let fallback = lookup(legacy);
    if !fallback.trim().is_empty() {
        let preferred = primary.first().copied().unwrap_or("");
        let warn = format!("warning: {legacy} is deprecated; use {preferred} instead");
        return (fallback, Some(warn));
    }
    (String::new(), None)
}

fn resolve_formal_env_into(
    primary: &[&str],
    legacy: &str,
    lookup: &dyn Fn(&str) -> String,
    warn_out: &mut dyn std::io::Write,
) -> String {
    let (val, warning) = resolve_formal_env_with(primary, legacy, lookup);
    if let Some(msg) = warning {
        let _ = std::io::Write::write_fmt(warn_out, format_args!("{msg}\n"));
    }
    val
}

fn resolve_formal_env(primary: &[&str], legacy: &str) -> String {
    resolve_formal_env_into(
        primary,
        legacy,
        &|key| std::env::var(key).unwrap_or_default(),
        &mut std::io::stderr(),
    )
}

fn cache_roots() -> Vec<PathBuf> {
    cache_roots_from(&resolve_formal_env(
        &["RATCHET_FORMAL_CACHE_DIR", "RATCHET_TIER2_CACHE_DIR"],
        "MORPHEUS_TIER2_CACHE_DIR",
    ))
}

fn resolve_tla_binary(meta: &FormalMeta) -> Result<String, FormalError> {
    let env_override = resolve_formal_env(&["RATCHET_TLA_BIN"], "MORPHEUS_TLA_BIN");
    resolve_tla_binary_in(meta, &env_override, &cache_roots())
}

fn resolve_tla_binary_in(
    meta: &FormalMeta,
    env_override: &str,
    roots: &[PathBuf],
) -> Result<String, FormalError> {
    if !meta.tla_bin.trim().is_empty() {
        return Ok(meta.tla_bin.clone());
    }
    if !env_override.trim().is_empty() {
        return Ok(env_override.to_owned());
    }
    let ver = if meta.tla_rs_version.is_empty() {
        "v0.24.11"
    } else {
        meta.tla_rs_version.as_str()
    };
    for root in roots {
        for asset in ["tla-linux-amd64", "tla-macos-arm64", "tla-macos-amd64"] {
            let cand = root.join(format!("morpheus-tla-rs-{ver}")).join(asset);
            if cand.is_file() {
                if ver == "v0.24.11"
                    && asset == "tla-linux-amd64"
                    && let Ok(bytes) = fs::read(&cand)
                    && sha256_hex(&bytes) != PINNED_TLA_LINUX_X64_SHA256
                {
                    return Err(FormalError::Io(format!(
                        "SHA-256 mismatch on cached tla-rs binary {}",
                        cand.display()
                    )));
                }
                return Ok(cand.to_string_lossy().into_owned());
            }
        }
    }
    Ok(String::from("tla-rs"))
}

fn resolve_lean_binary(meta: &FormalMeta) -> String {
    let env_override = resolve_formal_env(&["RATCHET_LEAN_BIN"], "MORPHEUS_LEAN_BIN");
    resolve_lean_binary_in(meta, &env_override, &cache_roots())
}

fn resolve_lean_binary_in(meta: &FormalMeta, env_override: &str, roots: &[PathBuf]) -> String {
    if !meta.lean_bin.trim().is_empty() {
        return meta.lean_bin.clone();
    }
    if !env_override.trim().is_empty() {
        return env_override.to_owned();
    }
    let ver = if meta.lean_version.is_empty() {
        "v4.36.0"
    } else {
        meta.lean_version.as_str()
    };
    let ver_num = ver.trim_start_matches('v');
    for root in roots {
        for arch_dir in [
            format!("lean-{ver_num}-linux"),
            format!("lean-{ver_num}-linux_aarch64"),
            format!("lean-{ver_num}-darwin_aarch64"),
            format!("lean-{ver_num}-darwin"),
        ] {
            let cand = root
                .join(format!("morpheus-lean-{ver}"))
                .join(arch_dir)
                .join("bin/lean");
            if cand.is_file() {
                return cand.to_string_lossy().into_owned();
            }
        }
    }
    String::from("lean")
}

fn resolve_charon_and_aeneas(meta: &FormalMeta) -> (String, String) {
    let env_charon = first_env_var(&["RATCHET_CHARON_BIN"]);
    let env_aeneas = first_env_var(&["RATCHET_AENEAS_BIN"]);
    resolve_charon_and_aeneas_in(meta, &env_charon, &env_aeneas, &cache_roots())
}

fn resolve_charon_and_aeneas_in(
    meta: &FormalMeta,
    env_charon: &str,
    env_aeneas: &str,
    roots: &[PathBuf],
) -> (String, String) {
    let mut charon = if meta.charon_bin.is_empty() {
        env_charon.to_owned()
    } else {
        meta.charon_bin.clone()
    };
    let mut aeneas = if meta.aeneas_bin.is_empty() {
        env_aeneas.to_owned()
    } else {
        meta.aeneas_bin.clone()
    };
    let ver = if meta.aeneas_version.is_empty() {
        "nightly-2026.12.22-6aaefc2"
    } else {
        meta.aeneas_version.as_str()
    };
    if charon.is_empty() || aeneas.is_empty() {
        for root in roots {
            let dir = root.join(format!("morpheus-aeneas-{ver}"));
            if charon.is_empty() && dir.join("charon").is_file() {
                charon = dir.join("charon").to_string_lossy().into_owned();
            }
            if aeneas.is_empty() && dir.join("aeneas").is_file() {
                aeneas = dir.join("aeneas").to_string_lossy().into_owned();
            }
        }
    }
    if charon.is_empty() {
        charon = String::from("charon");
    }
    if aeneas.is_empty() {
        aeneas = String::from("aeneas");
    }
    (charon, aeneas)
}

fn evaluate_external_prover(
    root: &Path,
    model: &ModelEntry,
    prover_cmd: &str,
    allow_bounded: bool,
    executor: &dyn CommandExecutor,
) -> BfsOutcome {
    let out = executor.run_shell(prover_cmd, root);
    prover_output_to_outcome(&model.name, model, &out, allow_bounded)
}

fn prover_output_to_outcome(
    model_name: &str,
    model: &ModelEntry,
    out: &CommandOutput,
    allow_bounded: bool,
) -> BfsOutcome {
    let combined = format!("{}\n{}", out.stdout, out.stderr);
    let (parsed_states, parsed_depth) = parse_prover_states_and_depth(&combined);
    let states = parsed_states.unwrap_or(1);
    let depth = parsed_depth.unwrap_or(0);
    if out.exit_code != 0 {
        let trace = parse_trace_input(&out.stdout)
            .ok()
            .or_else(|| parse_tlc_trace(model_name, &combined));
        let inv = trace
            .as_ref()
            .and_then(|t| t.invariant.clone())
            .unwrap_or_else(|| String::from("external_prover_failure"));
        let detail = format!("external prover failed (exit={})", out.exit_code);
        return BfsOutcome {
            passed: false,
            verdict: ProofVerdict::Violated {
                invariant: inv.clone(),
                detail: detail.clone(),
                witness: trace
                    .as_ref()
                    .map_or_else(|| combined.trim().to_owned(), CounterexampleTrace::to_json),
            },
            states_explored: states,
            max_depth: depth,
            violated_invariant: Some(inv),
            trace,
            detail,
        };
    }
    if states < model.min_states {
        let detail = format!(
            "prover explored {states} state(s), below min_states floor {}",
            model.min_states
        );
        return BfsOutcome {
            passed: false,
            verdict: ProofVerdict::Unknown {
                reason: UnknownReason::IncompleteSpace,
                detail: detail.clone(),
            },
            states_explored: states,
            max_depth: depth,
            violated_invariant: Some(String::from("min_states_floor")),
            trace: None,
            detail,
        };
    }
    if depth < model.min_depth {
        let detail = format!(
            "prover reached depth {depth}, below min_depth floor {}",
            model.min_depth
        );
        return BfsOutcome {
            passed: false,
            verdict: ProofVerdict::Unknown {
                reason: UnknownReason::IncompleteSpace,
                detail: detail.clone(),
            },
            states_explored: states,
            max_depth: depth,
            violated_invariant: Some(String::from("min_depth_floor")),
            trace: None,
            detail,
        };
    }
    if let Some(reason) = detect_prover_bounded_cutoff(&combined) {
        let verdict = ProofVerdict::Bounded {
            states: states as u64,
            depth: depth as u64,
            reason: reason.clone(),
        };
        let passed = verdict.is_admissible(allow_bounded);
        let detail = format!(
            "external prover stopped at bounded cutoff {reason} (states={states}, depth={depth})"
        );
        return BfsOutcome {
            passed,
            verdict,
            states_explored: states,
            max_depth: depth,
            violated_invariant: (!passed).then(|| String::from("bounded_cutoff")),
            trace: None,
            detail,
        };
    }
    let detail = format!("external prover exited 0 (states={states}, depth={depth})");
    BfsOutcome {
        passed: true,
        verdict: ProofVerdict::Proved {
            states: states as u64,
            depth: depth as u64,
            detail: detail.clone(),
        },
        states_explored: states,
        max_depth: depth,
        violated_invariant: None,
        trace: None,
        detail,
    }
}

fn splice_tla_cfg_invariant(cfg_text: &str, inv_name: &str) -> String {
    let mut lines = Vec::new();
    let mut inserted = false;
    for line in cfg_text.lines() {
        lines.push(line.to_owned());
        if !inserted && line.trim() == "INVARIANTS" {
            lines.push(format!("  {inv_name}"));
            inserted = true;
        }
    }
    if !inserted {
        lines.push(format!("INVARIANT {inv_name}"));
    }
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

fn run_tla_cmd(
    tla_bin: &str,
    spec_file: &Path,
    cfg_file: Option<&Path>,
    scenario_file: Option<&Path>,
    root: &Path,
    executor: &dyn CommandExecutor,
) -> CommandOutput {
    let mut cmd = format!(
        "{} {}",
        shell_quote(tla_bin),
        shell_quote(&spec_file.to_string_lossy())
    );
    if let Some(cfg) = cfg_file {
        let _ = write!(cmd, " --config {}", shell_quote(&cfg.to_string_lossy()));
    }
    if let Some(sc) = scenario_file {
        let arg = format!("@{}", sc.to_string_lossy());
        let _ = write!(cmd, " --scenario {}", shell_quote(&arg));
    }
    executor.run_shell(&cmd, root)
}

fn extract_violated_tla_invariants(output: &str) -> BTreeSet<String> {
    let mut violated = BTreeSet::new();
    for raw_line in output.lines() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with("Warning:") || trimmed.starts_with("warning:") {
            continue;
        }
        let Some((_, rest)) = trimmed.split_once("Invariant ") else {
            continue;
        };
        if let Some((idx_part, after_open)) = rest.split_once('(') {
            let idx_trimmed = idx_part.trim();
            if !idx_trimmed.is_empty()
                && idx_trimmed.bytes().all(|b| b.is_ascii_digit())
                && let Some((name, after_close)) = after_open.split_once(')')
                && after_close
                    .trim()
                    .trim_end_matches(['!', '.'])
                    .eq_ignore_ascii_case("violated")
            {
                let clean_name = name.trim();
                if !clean_name.is_empty() {
                    violated.insert(clean_name.to_owned());
                }
                continue;
            }
        }
        let cleaned = rest.trim().trim_end_matches(['!', '.']);
        if let Some(name) = cleaned
            .strip_suffix(" is violated")
            .or_else(|| cleaned.strip_suffix(" violated"))
        {
            let clean_name = name.trim();
            if !clean_name.is_empty() && !clean_name.contains(char::is_whitespace) {
                violated.insert(clean_name.to_owned());
            }
        }
    }
    violated
}

fn verify_tla_hazards(
    root: &Path,
    tla_bin: &str,
    model: &ModelEntry,
    spec_text: &str,
    cfg_text: &str,
    executor: &dyn CommandExecutor,
) -> Result<Option<BfsOutcome>, FormalError> {
    if model.hazard_reachability.is_empty() {
        return Ok(None);
    }
    let Some(end_idx) = spec_text.rfind("====") else {
        return Err(FormalError::InvalidSpec(format!(
            "TLA+ spec '{}' missing '====' module footer",
            model.spec
        )));
    };
    let spec_file_name = Path::new(&model.spec)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("Model.tla");
    let cfg_file_name = Path::new(if model.config.is_empty() {
        "Model.cfg"
    } else {
        &model.config
    })
    .file_name()
    .and_then(|s| s.to_str())
    .unwrap_or("Model.cfg");

    for pred in &model.hazard_reachability {
        let neg_inv = format!("Not{pred}");
        let patched_spec = format!(
            "{}\n{neg_inv} == ~({pred})\n{}",
            &spec_text[..end_idx],
            &spec_text[end_idx..]
        );
        let patched_cfg = splice_tla_cfg_invariant(cfg_text, &neg_inv);
        let tmp = unique_formal_temp_dir("hazard")?;
        let h_spec = tmp.join(spec_file_name);
        let h_cfg = tmp.join(cfg_file_name);
        fs::write(&h_spec, patched_spec).map_err(FormalError::from)?;
        fs::write(&h_cfg, patched_cfg).map_err(FormalError::from)?;
        let out = run_tla_cmd(tla_bin, &h_spec, Some(&h_cfg), None, root, executor);
        let _ = fs::remove_dir_all(&tmp);
        let combined = format!("{}\n{}", out.stdout, out.stderr);
        let violated = extract_violated_tla_invariants(&combined);
        if out.exit_code == 0 || !violated.contains(&neg_inv) {
            let detail = format!(
                "hazard '{pred}' was never reached in state space (Not{pred} held without counterexample)"
            );
            return Ok(Some(BfsOutcome {
                passed: false,
                verdict: ProofVerdict::Unknown {
                    reason: UnknownReason::IncompleteSpace,
                    detail: detail.clone(),
                },
                states_explored: 0,
                max_depth: 0,
                violated_invariant: Some(format!("unreachable_hazard:{pred}")),
                trace: None,
                detail,
            }));
        }
    }
    Ok(None)
}

fn verify_tla_model_bites(
    root: &Path,
    tla_bin: &str,
    model: &ModelEntry,
    spec_text: &str,
    cfg_text: &str,
    bites: &[&ModelBite],
    executor: &dyn CommandExecutor,
) -> Result<Option<BfsOutcome>, FormalError> {
    let spec_file_name = Path::new(&model.spec)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("Model.tla");
    let cfg_file_name = Path::new(if model.config.is_empty() {
        "Model.cfg"
    } else {
        &model.config
    })
    .file_name()
    .and_then(|s| s.to_str())
    .unwrap_or("Model.cfg");

    for bite in bites {
        if bite.find.is_empty() || !spec_text.contains(&bite.find) {
            let detail = format!(
                "model_bite '{}' anchor not found in '{}'",
                bite.name, model.spec
            );
            return Ok(Some(unknown_outcome(
                UnknownReason::UnverifiedModel,
                "model_bite_anchor_missing",
                detail,
            )));
        }
        if !is_concrete_violation_name(&bite.expect_violation) {
            let detail = format!(
                "model_bite '{}' missing concrete expect_violation",
                bite.name
            );
            return Ok(Some(unknown_outcome(
                UnknownReason::EmptyProperties,
                "model_bite_invalid_expect",
                detail,
            )));
        }
        let mutated = spec_text.replacen(&bite.find, &bite.replace, 1);
        let tmp = unique_formal_temp_dir("mbite")?;
        let m_spec = tmp.join(spec_file_name);
        fs::write(&m_spec, mutated).map_err(FormalError::from)?;
        let m_cfg = if cfg_text.is_empty() {
            None
        } else {
            let p = tmp.join(cfg_file_name);
            fs::write(&p, cfg_text).map_err(FormalError::from)?;
            Some(p)
        };
        let out = run_tla_cmd(tla_bin, &m_spec, m_cfg.as_deref(), None, root, executor);
        let _ = fs::remove_dir_all(&tmp);
        let combined = format!("{}\n{}", out.stdout, out.stderr);
        let violated = extract_violated_tla_invariants(&combined);
        if out.exit_code == 0 || !violated.contains(&bite.expect_violation) {
            let detail = format!(
                "model_bite '{}' failed to trigger '{}' (exit={})",
                bite.name, bite.expect_violation, out.exit_code
            );
            return Ok(Some(BfsOutcome {
                passed: false,
                verdict: ProofVerdict::Violated {
                    invariant: String::from("model_bite_survived"),
                    detail: detail.clone(),
                    witness: bite.name.clone(),
                },
                states_explored: 0,
                max_depth: 0,
                violated_invariant: Some(String::from("model_bite_survived")),
                trace: None,
                detail,
            }));
        }
    }
    Ok(None)
}

fn unknown_outcome(reason: UnknownReason, inv_tag: &str, detail: String) -> BfsOutcome {
    BfsOutcome {
        passed: false,
        verdict: ProofVerdict::Unknown {
            reason,
            detail: detail.clone(),
        },
        states_explored: 0,
        max_depth: 0,
        violated_invariant: Some(inv_tag.to_owned()),
        trace: None,
        detail,
    }
}

fn observed_scenario_actions(trace_text: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    for line in trace_text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("action:") {
            let act: String = rest
                .trim_start()
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            if !act.is_empty() {
                found.insert(act);
            }
        }
    }
    found
}

fn build_tla_driver_shell(
    root: &Path,
    model: &ModelEntry,
    primary_trace: &Path,
    alt_trace: &Path,
    seed: &str,
    alt_seed: &str,
) -> String {
    let pg_url = resolve_formal_env(&["RATCHET_TEST_POSTGRES_URL"], "MORPHEUS_TEST_POSTGRES_URL");
    let pg_wrapper = first_env_var(&["RATCHET_PG_WRAPPER"]);
    build_tla_driver_shell_with(
        root,
        model,
        primary_trace,
        alt_trace,
        seed,
        alt_seed,
        &pg_url,
        &pg_wrapper,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_tla_driver_shell_with(
    root: &Path,
    model: &ModelEntry,
    primary_trace: &Path,
    alt_trace: &Path,
    seed: &str,
    alt_seed: &str,
    pg_url: &str,
    pg_wrapper: &str,
) -> String {
    let base_cmd = if model.driver_cmd.trim().is_empty() {
        let cargo_part = format!(
            "cargo nextest run --locked --no-tests=fail -p {} --test {}",
            shell_quote(&model.driver_pkg),
            shell_quote(&model.driver_test)
        );
        if model.needs_pg && pg_url.trim().is_empty() {
            if !pg_wrapper.trim().is_empty() {
                format!("{pg_wrapper} {cargo_part}")
            } else if root.join("scripts/with_pg.py").is_file() {
                format!("python3 scripts/with_pg.py -- {cargo_part}")
            } else {
                cargo_part
            }
        } else {
            cargo_part
        }
    } else {
        model.driver_cmd.clone()
    };
    let primary_q = shell_quote(&primary_trace.to_string_lossy());
    let seed_q = shell_quote(seed);
    let mut exports = format!(
        "export RATCHET_FORMAL_TRACE_OUT={primary_q} MORPHEUS_FORMAL_TRACE_OUT={primary_q} RATCHET_FORMAL_SEED={seed_q} MORPHEUS_FORMAL_SEED={seed_q} CARGO_INCREMENTAL=0"
    );
    if model.mode == "seeded" {
        let alt_trace_q = shell_quote(&alt_trace.to_string_lossy());
        let alt_seed_q = shell_quote(alt_seed);
        let _ = write!(
            exports,
            " RATCHET_FORMAL_TRACE_OUT_ALT={alt_trace_q} MORPHEUS_FORMAL_TRACE_OUT_ALT={alt_trace_q} RATCHET_FORMAL_SEED_ALT={alt_seed_q} MORPHEUS_FORMAL_SEED_ALT={alt_seed_q}"
        );
    }
    format!("{exports}; {base_cmd}")
}

fn verify_tla_trace_conformance(
    root: &Path,
    tla_bin: &str,
    model: &ModelEntry,
    seed: &str,
    executor: &dyn CommandExecutor,
) -> Result<Option<BfsOutcome>, FormalError> {
    let has_driver = !model.driver_cmd.trim().is_empty()
        || (!model.driver_pkg.is_empty() && !model.driver_test.is_empty());
    if !has_driver {
        return Ok(None);
    }
    let tmp = unique_formal_temp_dir("scenario")?;
    let primary_path = tmp.join(format!("{}.scenario", model.name));
    let alt_path = tmp.join(format!("{}.alt.scenario", model.name));
    let alt_seed = seed.parse::<u64>().map_or_else(
        |_| format!("{seed}-alt"),
        |n| (n.saturating_add(17)).to_string(),
    );
    let driver_shell =
        build_tla_driver_shell(root, model, &primary_path, &alt_path, seed, &alt_seed);
    let drv_out = executor.run_shell(&driver_shell, root);
    if drv_out.exit_code != 0 {
        let _ = fs::remove_dir_all(&tmp);
        let detail = format!("trace driver failed (exit={})", drv_out.exit_code);
        return Ok(Some(BfsOutcome {
            passed: false,
            verdict: ProofVerdict::Violated {
                invariant: String::from("trace_driver_failed"),
                detail: detail.clone(),
                witness: drv_out.stderr,
            },
            states_explored: 0,
            max_depth: 0,
            violated_invariant: Some(String::from("trace_driver_failed")),
            trace: None,
            detail,
        }));
    }
    let outcome = check_emitted_tla_scenarios(
        root,
        tla_bin,
        model,
        &tmp,
        &primary_path,
        &alt_path,
        executor,
    );
    let _ = fs::remove_dir_all(&tmp);
    outcome
}

fn check_emitted_tla_scenarios(
    root: &Path,
    tla_bin: &str,
    model: &ModelEntry,
    tmp: &Path,
    primary_path: &Path,
    alt_path: &Path,
    executor: &dyn CommandExecutor,
) -> Result<Option<BfsOutcome>, FormalError> {
    let primary_text = fs::read_to_string(primary_path).unwrap_or_default();
    if primary_text.trim().is_empty() {
        return Ok(Some(unknown_outcome(
            UnknownReason::NoTrials,
            "empty_scenario_trace",
            format!("model '{}' trace driver emitted zero steps", model.name),
        )));
    }
    let spec_full = root.join(&model.spec);
    let cfg_full = (!model.config.is_empty()).then(|| root.join(&model.config));
    let rep = run_tla_cmd(
        tla_bin,
        &spec_full,
        cfg_full.as_deref(),
        Some(primary_path),
        root,
        executor,
    );
    if rep.exit_code != 0 {
        let detail = format!(
            "primary scenario trace rejected by tla-rs (exit={})",
            rep.exit_code
        );
        return Ok(Some(BfsOutcome {
            passed: false,
            verdict: ProofVerdict::Violated {
                invariant: String::from("scenario_conformance"),
                detail: detail.clone(),
                witness: rep.stderr,
            },
            states_explored: 0,
            max_depth: 0,
            violated_invariant: Some(String::from("scenario_conformance")),
            trace: None,
            detail,
        }));
    }
    let mut seen = observed_scenario_actions(&primary_text);
    if model.mode == "seeded" {
        let alt_text = fs::read_to_string(alt_path).unwrap_or_default();
        if alt_text.trim().is_empty() {
            return Ok(Some(unknown_outcome(
                UnknownReason::NoTrials,
                "missing_alt_scenario",
                format!(
                    "seeded driver for '{}' emitted no alternate trace",
                    model.name
                ),
            )));
        }
        if alt_text == primary_text {
            return Ok(Some(unknown_outcome(
                UnknownReason::DriftedReplay,
                "seed_blind_trace",
                format!(
                    "seeded driver for '{}' ignored formal seed (primary and alternate traces identical)",
                    model.name
                ),
            )));
        }
        let alt_rep = run_tla_cmd(
            tla_bin,
            &spec_full,
            cfg_full.as_deref(),
            Some(alt_path),
            root,
            executor,
        );
        if alt_rep.exit_code != 0 {
            let detail = format!(
                "alternate scenario trace rejected by tla-rs (exit={})",
                alt_rep.exit_code
            );
            return Ok(Some(BfsOutcome {
                passed: false,
                verdict: ProofVerdict::Violated {
                    invariant: String::from("scenario_conformance_alt"),
                    detail: detail.clone(),
                    witness: alt_rep.stderr,
                },
                states_explored: 0,
                max_depth: 0,
                violated_invariant: Some(String::from("scenario_conformance_alt")),
                trace: None,
                detail,
            }));
        }
        seen.extend(observed_scenario_actions(&alt_text));
    }
    check_scenario_coverage_and_neg_mut(
        root,
        tla_bin,
        model,
        tmp,
        &spec_full,
        cfg_full.as_deref(),
        &primary_text,
        &seen,
        executor,
    )
}

#[allow(clippy::too_many_arguments)]
fn check_scenario_coverage_and_neg_mut(
    root: &Path,
    tla_bin: &str,
    model: &ModelEntry,
    tmp: &Path,
    spec_full: &Path,
    cfg_full: Option<&Path>,
    primary_text: &str,
    seen: &BTreeSet<String>,
    executor: &dyn CommandExecutor,
) -> Result<Option<BfsOutcome>, FormalError> {
    let missing: Vec<&String> = model
        .required_actions
        .iter()
        .chain(model.negative_actions.iter())
        .filter(|a| !seen.contains(a.as_str()))
        .collect();
    if !missing.is_empty() {
        return Ok(Some(unknown_outcome(
            UnknownReason::IncompleteSpace,
            "missing_trace_actions",
            format!(
                "model '{}' trace missed declared actions: {missing:?}",
                model.name
            ),
        )));
    }
    if let Some(neg) = &model.negative_mutation {
        if neg.find.is_empty() || !primary_text.contains(&neg.find) {
            return Ok(Some(unknown_outcome(
                UnknownReason::IncompleteSpace,
                "negative_mutation_absent",
                format!(
                    "model '{}' negative_mutation target '{}' absent from trace",
                    model.name, neg.find
                ),
            )));
        }
        let corrupted = primary_text.replacen(&neg.find, &neg.replace, 1);
        let bad_path = tmp.join("corrupted.scenario");
        fs::write(&bad_path, corrupted).map_err(FormalError::from)?;
        let bad_out = run_tla_cmd(
            tla_bin,
            spec_full,
            cfg_full,
            Some(&bad_path),
            root,
            executor,
        );
        if bad_out.exit_code == 0 {
            let detail = format!(
                "tla-rs accepted corrupted trace for '{}' ({} -> {})",
                model.name, neg.find, neg.replace
            );
            return Ok(Some(BfsOutcome {
                passed: false,
                verdict: ProofVerdict::Violated {
                    invariant: String::from("negative_conformance_accepted"),
                    detail: detail.clone(),
                    witness: neg.replace.clone(),
                },
                states_explored: 0,
                max_depth: 0,
                violated_invariant: Some(String::from("negative_conformance_accepted")),
                trace: None,
                detail,
            }));
        }
    }
    Ok(None)
}

#[allow(clippy::too_many_arguments)]
fn evaluate_full_tla_workflow(
    root: &Path,
    meta: &FormalMeta,
    model: &ModelEntry,
    spec_text: &str,
    prover_override: &str,
    all_bites: &[ModelBite],
    options: &CheckOptions,
    allow_bounded: bool,
    executor: &dyn CommandExecutor,
) -> Result<(BfsOutcome, Option<bool>), FormalError> {
    let tla_bin = if prover_override.trim().is_empty() {
        resolve_tla_binary(meta)?
    } else {
        prover_override.to_owned()
    };
    let cfg_text = if model.config.is_empty() {
        String::new()
    } else {
        fs::read_to_string(root.join(&model.config)).map_err(FormalError::from)?
    };
    let cfg_p = (!model.config.is_empty()).then(|| root.join(&model.config));
    let primary_out = run_tla_cmd(
        &tla_bin,
        &root.join(&model.spec),
        cfg_p.as_deref(),
        None,
        root,
        executor,
    );
    let base = prover_output_to_outcome(&model.name, model, &primary_out, allow_bounded);
    if !base.passed {
        return Ok((base, None));
    }
    if let Some(h_fail) = verify_tla_hazards(root, &tla_bin, model, spec_text, &cfg_text, executor)?
    {
        return Ok((h_fail, None));
    }
    let bites = matching_bites_for_model(model, all_bites);
    let mut bite_verified = None;
    if !bites.is_empty() {
        let b_res = verify_tla_model_bites(
            root, &tla_bin, model, spec_text, &cfg_text, &bites, executor,
        );
        if let Some(b_fail) = b_res? {
            return Ok((b_fail, Some(false)));
        }
        bite_verified = Some(true);
    }
    if !options.model_bites_only
        && let Some(t_fail) =
            verify_tla_trace_conformance(root, &tla_bin, model, &options.seed, executor)?
    {
        return Ok((t_fail, bite_verified));
    }
    Ok((base, bite_verified))
}

fn verify_aeneas_zero_diff(
    root: &Path,
    meta: &FormalMeta,
    model: &ModelEntry,
    prover_override: &str,
    executor: &dyn CommandExecutor,
) -> Result<Option<BfsOutcome>, FormalError> {
    let Some(src_rel) = &model.aeneas_source else {
        return Ok(None);
    };
    let out_rel = model
        .aeneas_output
        .as_deref()
        .unwrap_or(model.spec.as_str());
    let committed_path = root.join(out_rel);
    let committed_text = fs::read_to_string(&committed_path).map_err(FormalError::from)?;
    let committed_name = committed_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("Extracted.lean");

    let tmp = unique_formal_temp_dir("aeneas")?;
    let lean_out_dir = tmp.join("lean");
    fs::create_dir_all(&lean_out_dir).map_err(FormalError::from)?;
    let generated_file = lean_out_dir.join(committed_name);

    let extract_out = if prover_override.trim().is_empty() {
        let (charon_bin, aeneas_bin) = resolve_charon_and_aeneas(meta);
        let toolchain = if meta.charon_toolchain.is_empty() {
            "nightly-2026-11-25"
        } else {
            meta.charon_toolchain.as_str()
        };
        let llbc_path = tmp.join("extracted.llbc");
        let cmd = format!(
            "RUSTUP_TOOLCHAIN={} RUSTC_WRAPPER='' CARGO_BUILD_RUSTC_WRAPPER='' {} rustc --preset=aeneas --dest-file {} -- --crate-name {} --crate-type lib --edition 2024 {} && {} -backend lean -use-lean-modules false -dest {} {}",
            shell_quote(toolchain),
            shell_quote(&charon_bin),
            shell_quote(&llbc_path.to_string_lossy()),
            shell_quote(&model.aeneas_crate_name),
            shell_quote(&root.join(src_rel).to_string_lossy()),
            shell_quote(&aeneas_bin),
            shell_quote(&lean_out_dir.to_string_lossy()),
            shell_quote(&llbc_path.to_string_lossy())
        );
        executor.run_shell(&cmd, root)
    } else {
        let cmd = format!(
            "export RATCHET_AENEAS_OUT_DIR={} RATCHET_AENEAS_OUT_FILE={}; {prover_override}",
            shell_quote(&lean_out_dir.to_string_lossy()),
            shell_quote(&generated_file.to_string_lossy())
        );
        executor.run_shell(&cmd, root)
    };

    if extract_out.exit_code != 0 {
        let _ = fs::remove_dir_all(&tmp);
        let detail = format!(
            "Charon/Aeneas extraction failed for '{}' (exit={})",
            model.name, extract_out.exit_code
        );
        return Ok(Some(BfsOutcome {
            passed: false,
            verdict: ProofVerdict::Violated {
                invariant: String::from("aeneas_extraction_failed"),
                detail: detail.clone(),
                witness: extract_out.stderr,
            },
            states_explored: 0,
            max_depth: 0,
            violated_invariant: Some(String::from("aeneas_extraction_failed")),
            trace: None,
            detail,
        }));
    }
    let generated_text = fs::read_to_string(&generated_file).unwrap_or_default();
    let _ = fs::remove_dir_all(&tmp);
    if generated_text != committed_text {
        let detail = format!("extracted Lean from '{src_rel}' diverged from committed '{out_rel}'");
        return Ok(Some(BfsOutcome {
            passed: false,
            verdict: ProofVerdict::Violated {
                invariant: String::from("aeneas_mir_drift"),
                detail: detail.clone(),
                witness: out_rel.to_owned(),
            },
            states_explored: 0,
            max_depth: 0,
            violated_invariant: Some(String::from("aeneas_mir_drift")),
            trace: None,
            detail,
        }));
    }
    Ok(None)
}

fn validate_lean_axiom_list(
    thm: &str,
    inner: &str,
    allowed: &BTreeSet<String>,
) -> Result<(), (UnknownReason, String)> {
    let disallowed: Vec<&str> = inner
        .split(',')
        .map(str::trim)
        .filter(|a| !a.is_empty() && !allowed.contains(*a))
        .collect();
    if !disallowed.is_empty() {
        return Err((
            UnknownReason::ForbiddenAxiom,
            format!("theorem '{thm}' depends on disallowed axioms {disallowed:?}"),
        ));
    }
    Ok(())
}

fn parse_lean_axiom_output(
    output: &str,
    expected_theorems: &[String],
    allowed: &BTreeSet<String>,
) -> Result<(), (UnknownReason, String)> {
    let mut observed = BTreeSet::new();
    let mut pending: Option<(String, String)> = None;
    for line in output.lines() {
        let trimmed = line.trim();
        if let Some((thm, mut acc)) = pending.take() {
            if trimmed.starts_with('\'') {
                return Err((
                    UnknownReason::ForbiddenAxiom,
                    format!("unclosed axiom list for theorem '{thm}'"),
                ));
            }
            if let Some((before_close, after_close)) = trimmed.split_once(']') {
                if !after_close.trim().is_empty() {
                    return Err((
                        UnknownReason::ForbiddenAxiom,
                        format!("malformed axiom list for theorem '{thm}'"),
                    ));
                }
                acc.push(' ');
                acc.push_str(before_close);
                validate_lean_axiom_list(&thm, &acc, allowed)?;
                observed.insert(thm);
            } else {
                acc.push(' ');
                acc.push_str(trimmed);
                pending = Some((thm, acc));
            }
            continue;
        }
        let Some(after_quote) = trimmed.strip_prefix('\'') else {
            continue;
        };
        let Some((thm, rest)) = after_quote.split_once('\'') else {
            continue;
        };
        let rest = rest.trim();
        if rest == "does not depend on any axioms" {
            observed.insert(thm.to_owned());
        } else if let Some(list_part) = rest.strip_prefix("depends on axioms:") {
            let list_trimmed = list_part.trim();
            let Some(after_open) = list_trimmed.strip_prefix('[') else {
                return Err((
                    UnknownReason::ForbiddenAxiom,
                    format!("malformed axiom list for theorem '{thm}'"),
                ));
            };
            if let Some((inner, after_close)) = after_open.split_once(']') {
                if !after_close.trim().is_empty() {
                    return Err((
                        UnknownReason::ForbiddenAxiom,
                        format!("malformed axiom list for theorem '{thm}'"),
                    ));
                }
                validate_lean_axiom_list(thm, inner, allowed)?;
                observed.insert(thm.to_owned());
            } else {
                pending = Some((thm.to_owned(), after_open.to_owned()));
            }
        }
    }
    if let Some((thm, _)) = pending {
        return Err((
            UnknownReason::ForbiddenAxiom,
            format!("unclosed axiom list for theorem '{thm}'"),
        ));
    }
    let missing: Vec<&String> = expected_theorems
        .iter()
        .filter(|t| {
            let short = t.rsplit('.').next().unwrap_or(t.as_str());
            !observed.contains(t.as_str()) && !observed.contains(short)
        })
        .collect();
    if !missing.is_empty() {
        return Err((
            UnknownReason::EmptyProperties,
            format!("theorems missing from Lean #print axioms output: {missing:?}"),
        ));
    }
    Ok(())
}

fn extract_lean_theorem_names(cleaned: &str) -> Vec<String> {
    let mut names = Vec::new();
    for line in cleaned.lines() {
        let words = split_ident_words(line);
        for (idx, w) in words.iter().enumerate() {
            if matches!(*w, "theorem" | "lemma")
                && let Some(name) = words.get(idx + 1)
            {
                names.push((*name).to_owned());
            }
        }
    }
    names
}

fn evaluate_lean_model(
    root: &Path,
    meta: &FormalMeta,
    model: &ModelEntry,
    spec_text: &str,
    prover_override: &str,
    seed: &str,
    executor: &dyn CommandExecutor,
) -> Result<BfsOutcome, FormalError> {
    let sources: Vec<String> = if model.sources.is_empty() {
        vec![model.spec.clone()]
    } else {
        model.sources.clone()
    };
    let is_real_lean = sources.iter().any(|s| is_lean_extension(s)) || !model.theorems.is_empty();
    let effective_allowed: Vec<String> = if model.allowed_axioms.is_empty() && is_real_lean {
        DEFAULT_LEAN_AXIOMS
            .iter()
            .map(|s| (*s).to_owned())
            .collect()
    } else {
        model.allowed_axioms.clone()
    };

    let mut all_cleaned = String::new();
    for src_rel in &sources {
        let text = if src_rel == &model.spec {
            spec_text.to_owned()
        } else {
            fs::read_to_string(root.join(src_rel)).map_err(FormalError::from)?
        };
        let findings = scan_proof_text(&text, &effective_allowed);
        if !findings.is_empty() {
            return Ok(unknown_outcome(
                UnknownReason::ForbiddenAxiom,
                "proof_soundness",
                findings.join("; "),
            ));
        }
        all_cleaned.push_str(&strip_lean_comments(&text));
        all_cleaned.push('\n');
    }

    if let Some(a_fail) = verify_aeneas_zero_diff(root, meta, model, prover_override, executor)? {
        return Ok(a_fail);
    }

    if is_real_lean {
        let lean_res = run_lean_compiler_and_axioms(
            root,
            meta,
            model,
            &sources,
            &all_cleaned,
            &effective_allowed,
            prover_override,
            seed,
            executor,
        );
        if let Some(l_fail) = lean_res? {
            return Ok(l_fail);
        }
    } else if !model.differential_cmd.trim().is_empty() {
        let diff = executor.run_shell(&model.differential_cmd, root);
        if diff.exit_code != 0 {
            let detail = format!("differential check failed (exit={})", diff.exit_code);
            return Ok(BfsOutcome {
                passed: false,
                verdict: ProofVerdict::Violated {
                    invariant: String::from("differential_check"),
                    detail: detail.clone(),
                    witness: diff.stderr,
                },
                states_explored: 1,
                max_depth: 0,
                violated_invariant: Some(String::from("differential_check")),
                trace: None,
                detail,
            });
        }
    }

    let thm_count = if model.theorems.is_empty() {
        1
    } else {
        model.theorems.len()
    };
    let detail = format!("proved {thm_count} theorem(s) with zero escapes and approved axioms");
    Ok(BfsOutcome {
        passed: true,
        verdict: ProofVerdict::Proved {
            states: thm_count as u64,
            depth: 1,
            detail: detail.clone(),
        },
        states_explored: thm_count,
        max_depth: 1,
        violated_invariant: None,
        trace: None,
        detail,
    })
}

#[allow(clippy::too_many_arguments)]
fn run_lean_compiler_and_axioms(
    root: &Path,
    meta: &FormalMeta,
    model: &ModelEntry,
    sources: &[String],
    all_cleaned: &str,
    effective_allowed: &[String],
    prover_override: &str,
    seed: &str,
    executor: &dyn CommandExecutor,
) -> Result<Option<BfsOutcome>, FormalError> {
    let lean_bin = if !prover_override.trim().is_empty() && model.aeneas_source.is_none() {
        prover_override.to_owned()
    } else {
        resolve_lean_binary(meta)
    };
    let build_dir = unique_formal_temp_dir("lean-build")?;
    let build_str = shell_quote(&build_dir.to_string_lossy());
    let lean_q = shell_quote(&lean_bin);

    for src_rel in sources {
        let src_full = root.join(src_rel);
        let parent = src_full.parent().unwrap_or(root);
        let stem = src_full
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Proof");
        let olean = build_dir.join(format!("{stem}.olean"));
        let cmd = format!(
            "LEAN_PATH={build_str} {lean_q} -R {} -o {} {}",
            shell_quote(&parent.to_string_lossy()),
            shell_quote(&olean.to_string_lossy()),
            shell_quote(&src_full.to_string_lossy())
        );
        let out = executor.run_shell(&cmd, root);
        if out.exit_code != 0 {
            let _ = fs::remove_dir_all(&build_dir);
            let detail = format!(
                "Lean compilation failed on '{src_rel}' (exit={})",
                out.exit_code
            );
            return Ok(Some(BfsOutcome {
                passed: false,
                verdict: ProofVerdict::Violated {
                    invariant: String::from("lean_typecheck"),
                    detail: detail.clone(),
                    witness: format!("{}\n{}", out.stdout, out.stderr),
                },
                states_explored: 0,
                max_depth: 0,
                violated_invariant: Some(String::from("lean_typecheck")),
                trace: None,
                detail,
            }));
        }
    }

    let theorems = if model.theorems.is_empty() {
        extract_lean_theorem_names(all_cleaned)
    } else {
        model.theorems.clone()
    };
    if theorems.is_empty() {
        let _ = fs::remove_dir_all(&build_dir);
        return Ok(Some(unknown_outcome(
            UnknownReason::EmptyProperties,
            "no_lean_theorems",
            format!("Lean model '{}' declares zero theorems", model.name),
        )));
    }
    let root_stem = Path::new(&model.spec)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Main");
    let mut ax_src = format!("import {root_stem}\n");
    for thm in &theorems {
        let _ = writeln!(ax_src, "#print axioms {thm}");
    }
    let ax_file = build_dir.join("_AxiomCheck.lean");
    fs::write(&ax_file, ax_src).map_err(FormalError::from)?;
    let ax_cmd = format!(
        "LEAN_PATH={build_str} {lean_q} {}",
        shell_quote(&ax_file.to_string_lossy())
    );
    let ax_out = executor.run_shell(&ax_cmd, root);
    if ax_out.exit_code != 0 {
        let _ = fs::remove_dir_all(&build_dir);
        let detail = format!("Lean #print axioms failed (exit={})", ax_out.exit_code);
        return Ok(Some(BfsOutcome {
            passed: false,
            verdict: ProofVerdict::Violated {
                invariant: String::from("lean_axiom_check"),
                detail: detail.clone(),
                witness: ax_out.stderr,
            },
            states_explored: 0,
            max_depth: 0,
            violated_invariant: Some(String::from("lean_axiom_check")),
            trace: None,
            detail,
        }));
    }
    let allowed_set: BTreeSet<String> = effective_allowed.iter().cloned().collect();
    let combined_ax = format!("{}\n{}", ax_out.stdout, ax_out.stderr);
    if let Err((reason, msg)) = parse_lean_axiom_output(&combined_ax, &theorems, &allowed_set) {
        let _ = fs::remove_dir_all(&build_dir);
        return Ok(Some(unknown_outcome(reason, "lean_axioms", msg)));
    }

    let diff_fail =
        run_lean_differential_bridge(root, model, &lean_bin, &build_dir, seed, executor);
    let _ = fs::remove_dir_all(&build_dir);
    Ok(diff_fail)
}

fn run_lean_differential_bridge(
    root: &Path,
    model: &ModelEntry,
    lean_bin: &str,
    build_dir: &Path,
    seed: &str,
    executor: &dyn CommandExecutor,
) -> Option<BfsOutcome> {
    let base_cmd = if !model.differential_cmd.trim().is_empty() {
        model.differential_cmd.clone()
    } else if !model.differential_pkg.is_empty() && !model.differential_test.is_empty() {
        format!(
            "cargo nextest run --locked --no-tests=fail -p {} --test {}",
            shell_quote(&model.differential_pkg),
            shell_quote(&model.differential_test)
        )
    } else {
        return None;
    };
    let lb = shell_quote(lean_bin);
    let lp = shell_quote(&build_dir.to_string_lossy());
    let sd = shell_quote(seed);
    let full_cmd = format!(
        "export RATCHET_LEAN_BIN={lb} MORPHEUS_LEAN_BIN={lb} RATCHET_LEAN_PATH={lp} MORPHEUS_LEAN_PATH={lp} RATCHET_LEAN_REQUIRE=1 MORPHEUS_LEAN_REQUIRE=1 RATCHET_FORMAL_SEED={sd} MORPHEUS_FORMAL_SEED={sd} CARGO_INCREMENTAL=0; {base_cmd}"
    );
    let out = executor.run_shell(&full_cmd, root);
    if out.exit_code != 0 {
        let detail = format!("differential check failed (exit={})", out.exit_code);
        return Some(BfsOutcome {
            passed: false,
            verdict: ProofVerdict::Violated {
                invariant: String::from("differential_check"),
                detail: detail.clone(),
                witness: out.stderr,
            },
            states_explored: 0,
            max_depth: 0,
            violated_invariant: Some(String::from("differential_check")),
            trace: None,
            detail,
        });
    }
    None
}

fn evaluate_aeneas_model(
    root: &Path,
    meta: &FormalMeta,
    model: &ModelEntry,
    spec_text: &str,
    prover_override: &str,
    seed: &str,
    executor: &dyn CommandExecutor,
) -> Result<BfsOutcome, FormalError> {
    if model.aeneas_source.is_none() {
        return Ok(unknown_outcome(
            UnknownReason::UnverifiedModel,
            "missing_aeneas_source",
            format!("Aeneas model '{}' missing 'aeneas_source'", model.name),
        ));
    }
    if !model.theorems.is_empty() || model.sources.iter().any(|s| is_lean_extension(s)) {
        return evaluate_lean_model(
            root,
            meta,
            model,
            spec_text,
            prover_override,
            seed,
            executor,
        );
    }
    if let Some(fail) = verify_aeneas_zero_diff(root, meta, model, prover_override, executor)? {
        return Ok(fail);
    }
    let detail = format!(
        "Charon/Aeneas extraction matched committed '{}'",
        model.aeneas_output.as_deref().unwrap_or(&model.spec)
    );
    Ok(BfsOutcome {
        passed: true,
        verdict: ProofVerdict::Proved {
            states: 1,
            depth: 1,
            detail: detail.clone(),
        },
        states_explored: 1,
        max_depth: 1,
        violated_invariant: None,
        trace: None,
        detail,
    })
}

fn resolve_kani_cmd<'a>(
    meta: &'a FormalMeta,
    prover_override: &'a str,
    env_kani: &'a str,
) -> &'a str {
    if !prover_override.trim().is_empty() {
        prover_override
    } else if !meta.kani_cmd.trim().is_empty() {
        meta.kani_cmd.as_str()
    } else if !env_kani.trim().is_empty() {
        env_kani
    } else {
        "cargo kani"
    }
}

struct KaniCoverSummary {
    check_satisfied: u64,
    summary_satisfied: u64,
    unsatisfied: Vec<String>,
    saw_verification_success: bool,
}

fn parse_kani_cover_summary_line(line: &str) -> Option<(u64, u64)> {
    let lower = line.to_ascii_lowercase();
    if !lower.contains("cover propert") || !lower.contains("satisfied") {
        return None;
    }
    let stripped = line.trim_start_matches('*').trim();
    let mut toks = stripped.split_whitespace();
    let sat = toks.next()?.parse::<u64>().ok()?;
    let of_tok = toks.next()?;
    let total = toks.next()?.parse::<u64>().ok()?;
    (of_tok == "of").then_some((sat, total))
}

fn parse_kani_status_value(line: &str) -> Option<&str> {
    let trimmed = line.trim().trim_start_matches('-').trim();
    let (label, rest) = trimmed.split_once(':')?;
    label
        .trim()
        .eq_ignore_ascii_case("status")
        .then(|| rest.split_whitespace().next())
        .flatten()
}

fn parse_kani_cover_output(combined: &str) -> KaniCoverSummary {
    let mut summary = KaniCoverSummary {
        check_satisfied: 0,
        summary_satisfied: 0,
        unsatisfied: Vec::new(),
        saw_verification_success: false,
    };
    let mut in_cover_check = false;
    for raw_line in combined.lines() {
        let line = raw_line.trim();
        let upper = line.to_ascii_uppercase();
        if line.contains("VERIFICATION:- SUCCESSFUL") {
            summary.saw_verification_success = true;
        }
        if let Some((sat, total)) = parse_kani_cover_summary_line(line) {
            if sat < total {
                summary.unsatisfied.push(line.to_owned());
            } else if total > 0 {
                summary.summary_satisfied = summary.summary_satisfied.max(sat);
            }
            in_cover_check = false;
            continue;
        }
        if upper.starts_with("CHECK ") {
            in_cover_check = upper.contains(".COVER.")
                || upper.contains("COVER")
                || line.contains("kani::cover");
            continue;
        }
        if line.is_empty() || upper.starts_with("SUMMARY:") || upper.starts_with("CHECKING HARNESS")
        {
            in_cover_check = false;
            continue;
        }
        if in_cover_check && let Some(status) = parse_kani_status_value(line) {
            let st_upper = status.to_ascii_uppercase();
            if matches!(st_upper.as_str(), "UNSATISFIED" | "UNREACHABLE" | "FAILURE") {
                summary.unsatisfied.push(line.to_owned());
            } else if st_upper == "SATISFIED" {
                summary.check_satisfied += 1;
            }
            in_cover_check = false;
            continue;
        }
        let is_cover_line = upper.contains("COVER") || line.contains("kani::cover");
        if is_cover_line && (upper.contains("UNSATISFIED") || upper.contains("UNREACHABLE")) {
            summary.unsatisfied.push(line.to_owned());
        } else if is_cover_line && upper.contains("SATISFIED") {
            summary.check_satisfied += 1;
        }
    }
    summary
}

fn evaluate_kani_model(
    root: &Path,
    meta: &FormalMeta,
    model: &ModelEntry,
    spec_text: &str,
    prover_override: &str,
    executor: &dyn CommandExecutor,
) -> BfsOutcome {
    let mut findings = Vec::new();
    audit_kani_file(&model.spec, spec_text, &mut findings);
    for src_rel in &model.sources {
        if let Ok(raw) = fs::read_to_string(root.join(src_rel)) {
            audit_kani_file(src_rel, &raw, &mut findings);
        }
    }
    if let Some(first) = findings.first() {
        return unknown_outcome(first.reason, "kani_anti_vacuity", first.message.clone());
    }
    let env_kani = first_env_var(&["RATCHET_KANI_CMD"]);
    let kani_cmd = resolve_kani_cmd(meta, prover_override, &env_kani);
    let out = executor.run_shell(kani_cmd, root);
    let combined = format!("{}\n{}", out.stdout, out.stderr);
    let summary = parse_kani_cover_output(&combined);
    if out.exit_code != 0 || combined.contains("VERIFICATION:- FAILED") {
        let detail = format!("Kani verification failed (exit={})", out.exit_code);
        return BfsOutcome {
            passed: false,
            verdict: ProofVerdict::Violated {
                invariant: String::from("kani_proof"),
                detail: detail.clone(),
                witness: combined.trim().to_owned(),
            },
            states_explored: 0,
            max_depth: 0,
            violated_invariant: Some(String::from("kani_proof")),
            trace: None,
            detail,
        };
    }
    if !summary.unsatisfied.is_empty() {
        return unknown_outcome(
            UnknownReason::IncompleteSpace,
            "kani_cover_unsatisfied",
            format!(
                "Kani cover property unsatisfied: {}",
                summary.unsatisfied[0]
            ),
        );
    }
    let satisfied_covers = summary.check_satisfied.max(summary.summary_satisfied);
    if satisfied_covers == 0 {
        return if summary.saw_verification_success {
            unknown_outcome(
                UnknownReason::EmptyProperties,
                "kani_no_satisfied_covers",
                String::from("Kani reported zero satisfied cover properties"),
            )
        } else {
            unknown_outcome(
                UnknownReason::NoTrials,
                "kani_no_harnesses",
                String::from("Kani executed zero verification harnesses"),
            )
        };
    }
    let detail = format!("Kani proved harnesses ({satisfied_covers} cover check(s) satisfied)");
    BfsOutcome {
        passed: true,
        verdict: ProofVerdict::Proved {
            states: satisfied_covers,
            depth: 1,
            detail: detail.clone(),
        },
        states_explored: usize::try_from(satisfied_covers).unwrap_or(1),
        max_depth: 1,
        violated_invariant: None,
        trace: None,
        detail,
    }
}

fn evaluate_dst_spec(
    root: &Path,
    spec_text: &str,
    executor: &dyn CommandExecutor,
) -> Result<BfsOutcome, FormalError> {
    let parsed = parse_toml(spec_text).map_err(|e| FormalError::InvalidSpec(e.to_string()))?;
    if let Some(cmd) = parsed
        .get("command")
        .or_else(|| parsed.get("cmd"))
        .and_then(TomlValue::as_str)
    {
        let seeds_spec = match parsed.get("seeds") {
            Some(TomlValue::Int(n)) => Some(n.to_string()),
            Some(TomlValue::Str(s)) => Some(s.clone()),
            _ => None,
        };
        let mut reach_sites = Vec::new();
        for raw in toml_string_list(&parsed, "reach_sites")? {
            reach_sites.push(
                ReachSiteSpec::parse(&raw).map_err(|e| FormalError::InvalidSpec(e.to_string()))?,
            );
        }
        let rep = run_target_dst_campaign(
            root,
            &TargetDstOptions {
                command: Some(cmd.to_owned()),
                seeds_spec,
                reach_sites,
                ..TargetDstOptions::default()
            },
            executor,
        )
        .map_err(|e| FormalError::InvalidSpec(e.to_string()))?;
        return Ok(BfsOutcome {
            passed: rep.passed,
            verdict: rep.verdict,
            states_explored: usize::try_from(rep.accepted_trials).unwrap_or(0),
            max_depth: 1,
            violated_invariant: (!rep.passed).then(|| String::from("dst_campaign")),
            trace: None,
            detail: rep.detail,
        });
    }
    let scenario = toml_opt_str(&parsed, "scenario", "all");
    let seeds = parsed
        .get("seeds")
        .and_then(TomlValue::as_i64)
        .and_then(|v| u64::try_from(v).ok())
        .unwrap_or(16);
    let inject_bug = parsed
        .get("inject_bug")
        .and_then(TomlValue::as_bool)
        .unwrap_or(false);
    let report = run_dst_suite(&DstOptions {
        scenario,
        seeds,
        exact_seed: None,
        inject_bug,
    })
    .map_err(|e| FormalError::InvalidSpec(e.to_string()))?;
    let failing = report.outcomes.iter().find(|o| !o.passed);
    let trace = failing.map(|f| CounterexampleTrace {
        model: f.scenario.clone(),
        invariant: f.violated_invariant.clone(),
        seed: f.failing_seed,
        steps: f.trace.clone(),
    });
    Ok(BfsOutcome {
        passed: report.passed,
        verdict: report.verdict,
        states_explored: usize::try_from(report.total_seeds).unwrap_or(1),
        max_depth: failing.map_or(0, |f| f.trace.len().saturating_sub(1)),
        violated_invariant: failing.and_then(|f| f.violated_invariant.clone()),
        trace,
        detail: if report.passed {
            format!("DST passed across {} seed(s)", report.total_seeds)
        } else {
            failing.map_or_else(String::new, |f| f.detail.clone())
        },
    })
}

fn uses_full_tla_prover(model: &ModelEntry, prover_cmd: &str) -> bool {
    model.backend == FormalBackend::Tla
        && is_tla_extension(&model.spec)
        && (!model.config.is_empty()
            || !model.hazard_reachability.is_empty()
            || !model.driver_cmd.is_empty()
            || !model.driver_pkg.is_empty()
            || (!prover_cmd.trim().is_empty() && !prover_cmd.contains(' ')))
}

#[allow(clippy::too_many_arguments)]
fn evaluate_single_model(
    root: &Path,
    meta: &FormalMeta,
    model: &ModelEntry,
    spec_text: &str,
    prover_cmd: &str,
    all_bites: &[ModelBite],
    options: &CheckOptions,
    allow_bounded: bool,
    executor: &dyn CommandExecutor,
) -> Result<(BfsOutcome, Option<bool>), FormalError> {
    if uses_full_tla_prover(model, prover_cmd) {
        return evaluate_full_tla_workflow(
            root,
            meta,
            model,
            spec_text,
            prover_cmd,
            all_bites,
            options,
            allow_bounded,
            executor,
        );
    }
    match model.backend {
        FormalBackend::Lean => evaluate_lean_model(
            root,
            meta,
            model,
            spec_text,
            prover_cmd,
            &options.seed,
            executor,
        )
        .map(|out| (out, None)),
        FormalBackend::Aeneas => evaluate_aeneas_model(
            root,
            meta,
            model,
            spec_text,
            prover_cmd,
            &options.seed,
            executor,
        )
        .map(|out| (out, None)),
        FormalBackend::Kani => Ok((
            evaluate_kani_model(root, meta, model, spec_text, prover_cmd, executor),
            None,
        )),
        FormalBackend::Dst => {
            if !prover_cmd.trim().is_empty() {
                return Ok((
                    evaluate_external_prover(root, model, prover_cmd, allow_bounded, executor),
                    None,
                ));
            }
            Ok((evaluate_dst_spec(root, spec_text, executor)?, None))
        }
        FormalBackend::Tla
        | FormalBackend::Quint
        | FormalBackend::Bounded
        | FormalBackend::Stateful => {
            if !prover_cmd.trim().is_empty() {
                return Ok((
                    evaluate_external_prover(root, model, prover_cmd, allow_bounded, executor),
                    None,
                ));
            }
            let spec = if is_tla_extension(&model.spec) {
                parse_tla_spec(spec_text, model.max_states)?
            } else {
                parse_toml_spec(spec_text, model.max_states)?
            };
            run_bfs_model_check_with_bounds(
                &model.name,
                &spec,
                model.min_states,
                model.min_depth,
                model.max_depth,
                allow_bounded,
            )
            .map(|out| (out, None))
        }
    }
}

fn synthesize_fault_spec(model: &ModelEntry, spec_text: &str) -> String {
    match model.backend {
        FormalBackend::Lean | FormalBackend::Aeneas => {
            format!("{spec_text}\ntheorem planted_bite_fault : True := by\n  sorry\n")
        }
        FormalBackend::Kani => {
            String::from("#[kani::proof]\nfn planted_vacuous_kani() {\n    let _x: u8 = 1;\n}\n")
        }
        FormalBackend::Dst => {
            if spec_text.contains("inject_bug = false") {
                spec_text.replace("inject_bug = false", "inject_bug = true")
            } else {
                format!("{spec_text}\ninject_bug = true\n")
            }
        }
        FormalBackend::Tla
        | FormalBackend::Quint
        | FormalBackend::Bounded
        | FormalBackend::Stateful => {
            if is_tla_extension(&model.spec) {
                format!("{spec_text}\nInvPlantedBite == 1 = 0\n")
            } else {
                format!(
                    "{spec_text}\n[[invariant]]\nname = \"planted_bite_violation\"\nexpr = \"1 == 0\"\n"
                )
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn verify_prove_bite_for_model(
    root: &Path,
    meta: &FormalMeta,
    model: &ModelEntry,
    spec_text: &str,
    prover_cmd: &str,
    all_bites: &[ModelBite],
    options: &CheckOptions,
    allow_bounded: bool,
    executor: &dyn CommandExecutor,
) -> Result<bool, FormalError> {
    let matching = matching_bites_for_model(model, all_bites);
    if !matching.is_empty() {
        for mb in matching {
            if mb.find.is_empty()
                || !spec_text.contains(&mb.find)
                || !is_concrete_violation_name(&mb.expect_violation)
            {
                return Ok(false);
            }
            let mutated = spec_text.replacen(&mb.find, &mb.replace, 1);
            let eval_res = evaluate_single_model(
                root,
                meta,
                model,
                &mutated,
                prover_cmd,
                &[],
                options,
                allow_bounded,
                executor,
            );
            let (fault_out, _) = eval_res?;
            let matched_expect = fault_out
                .violated_invariant
                .as_deref()
                .is_some_and(|v| v == mb.expect_violation)
                || fault_out.detail.contains(&mb.expect_violation);
            if fault_out.passed || !matched_expect {
                return Ok(false);
            }
        }
        return Ok(true);
    }

    let fault_text = if model.planted_fault_spec.trim().is_empty() {
        synthesize_fault_spec(model, spec_text)
    } else {
        fs::read_to_string(root.join(&model.planted_fault_spec))
            .map_err(|e| FormalError::Io(format!("{}: {e}", model.planted_fault_spec)))?
    };
    evaluate_single_model(
        root,
        meta,
        model,
        &fault_text,
        prover_cmd,
        &[],
        options,
        allow_bounded,
        executor,
    )
    .map(|(fault_out, _)| !fault_out.passed)
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct CheckOptions {
    pub manifest: PathBuf,
    pub model_filter: Option<String>,
    pub prover_cmd_override: Option<String>,
    pub seed: String,
    pub no_cache: bool,
    pub prove_bite: bool,
    pub model_bites_only: bool,
    pub allow_bounded: bool,
}

impl CheckOptions {
    #[must_use]
    pub fn new(manifest: PathBuf) -> Self {
        Self {
            manifest,
            model_filter: None,
            prover_cmd_override: None,
            seed: String::from(DEFAULT_FORMAL_SEED),
            no_cache: false,
            prove_bite: false,
            model_bites_only: false,
            allow_bounded: false,
        }
    }
}

fn load_optional_model_bites(root: &Path) -> Result<Vec<ModelBite>, FormalError> {
    let path = root.join(MODEL_BITES_PATH);
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let text = fs::read_to_string(&path).map_err(FormalError::from)?;
    parse_model_bites(&text)
}

fn cached_outcome_from_record(hit: &CacheRecord) -> BfsOutcome {
    BfsOutcome {
        passed: hit.passed,
        verdict: hit.verdict.clone(),
        states_explored: hit.states_explored,
        max_depth: hit.max_depth,
        violated_invariant: hit.violated_invariant.clone(),
        trace: None,
        detail: hit.detail.clone(),
    }
}

#[allow(clippy::too_many_arguments)]
fn check_single_manifest_model(
    root: &Path,
    meta: &FormalMeta,
    model: &ModelEntry,
    all_bites: &[ModelBite],
    options: &CheckOptions,
    cache: &mut BTreeMap<String, CacheRecord>,
    cache_dirty: &mut bool,
    executor: &dyn CommandExecutor,
) -> Result<ModelCheckResult, FormalError> {
    let allow_bounded = options.allow_bounded || model.allow_bounded;
    let effective_prover = options
        .prover_cmd_override
        .as_deref()
        .unwrap_or(model.prover_cmd.as_str());
    let cache_key = compute_cache_key(
        root,
        &options.manifest,
        meta,
        model,
        effective_prover,
        allow_bounded,
        options.model_bites_only,
        &options.seed,
    );
    let spec_text = fs::read_to_string(root.join(&model.spec))
        .map_err(|e| FormalError::Io(format!("{}: {e}", model.spec)))?;

    let (mut outcome, cached, mut bite_verified) = if !options.no_cache
        && !options.prove_bite
        && let Some(hit) = cache.get(&cache_key)
    {
        (cached_outcome_from_record(hit), true, None)
    } else {
        let (fresh, inline_bite) = evaluate_single_model(
            root,
            meta,
            model,
            &spec_text,
            effective_prover,
            all_bites,
            options,
            allow_bounded,
            executor,
        )?;
        cache.insert(
            cache_key.clone(),
            CacheRecord {
                name: model.name.clone(),
                backend: String::from(model.backend.as_str()),
                passed: fresh.passed,
                verdict: fresh.verdict.clone(),
                states_explored: fresh.states_explored,
                max_depth: fresh.max_depth,
                violated_invariant: fresh.violated_invariant.clone(),
                detail: fresh.detail.clone(),
            },
        );
        *cache_dirty = true;
        (fresh, false, inline_bite)
    };

    if options.prove_bite && outcome.passed && bite_verified.is_none() {
        let killed = verify_prove_bite_for_model(
            root,
            meta,
            model,
            &spec_text,
            effective_prover,
            all_bites,
            options,
            allow_bounded,
            executor,
        )?;
        if killed {
            bite_verified = Some(true);
        } else {
            bite_verified = Some(false);
            outcome.passed = false;
            outcome.violated_invariant = Some(String::from("model_bite_failed"));
            outcome.detail =
                String::from("model bite failed: planted violation was not caught by formal check");
            outcome.verdict = ProofVerdict::Violated {
                invariant: String::from("model_bite_failed"),
                detail: outcome.detail.clone(),
                witness: model.name.clone(),
            };
        }
    }

    Ok(ModelCheckResult {
        name: model.name.clone(),
        backend: String::from(model.backend.as_str()),
        passed: outcome.passed,
        verdict: outcome.verdict,
        cached,
        cache_key,
        states_explored: outcome.states_explored,
        max_depth: outcome.max_depth,
        violated_invariant: outcome.violated_invariant,
        detail: outcome.detail,
        bite_verified,
        trace: outcome.trace,
    })
}

#[allow(clippy::missing_errors_doc)]
pub fn run_formal_check(
    root: &Path,
    options: &CheckOptions,
    executor: &dyn CommandExecutor,
) -> Result<FormalCheckReport, FormalError> {
    let resolved_root = resolve_formal_root(root);
    let root = resolved_root.as_path();
    let manifest = load_manifest(&options.manifest)?;
    let all_bites = load_optional_model_bites(root)?;
    let mut cache = load_cache(root);
    let mut cache_dirty = false;
    let mut results = Vec::new();
    let mut all_passed = true;
    let mut aggregate_verdict: Option<ProofVerdict> = None;

    for model in &manifest.models {
        if let Some(target) = &options.model_filter
            && model.name != *target
        {
            continue;
        }
        let res = check_single_manifest_model(
            root,
            &manifest.meta,
            model,
            &all_bites,
            options,
            &mut cache,
            &mut cache_dirty,
            executor,
        )?;
        if !res.passed {
            all_passed = false;
        }
        aggregate_verdict = Some(match aggregate_verdict.take() {
            Some(prev) => prev.meet(res.verdict.clone()),
            None => res.verdict.clone(),
        });
        results.push(res);
    }

    let Some(verdict) = aggregate_verdict else {
        return Err(FormalError::InvalidManifest(String::from(
            "no matching model found in manifest",
        )));
    };
    if cache_dirty {
        save_cache(root, &cache)?;
    }
    Ok(FormalCheckReport {
        passed: all_passed,
        verdict,
        results,
    })
}

#[allow(clippy::missing_errors_doc)]
pub fn write_first_trace(report: &FormalCheckReport, dest: &Path) -> Result<bool, FormalError> {
    let Some(trace) = report.results.iter().find_map(|r| r.trace.as_ref()) else {
        return Ok(false);
    };
    if let Some(parent) = dest.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|e| FormalError::Io(e.to_string()))?;
    }
    fs::write(dest, trace.to_json()).map_err(|e| FormalError::Io(e.to_string()))?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    use crate::runner::{CommandExecutor, CommandOutput};

    use super::{
        AuditOptions, CheckOptions, DEFAULT_FORMAL_SEED, ExprValue, FormalBackend, FormalError,
        MANIFEST_PATH, MODEL_BITES_PATH, ProofVerdict, UnknownReason, eval_expr, init_formal,
        load_manifest, parse_manifest, parse_model_bites, parse_tla_spec, parse_toml_spec,
        parse_trace_input, render_mermaid_statechart, render_regression_stub,
        resolve_formal_cache_path, run_bfs_model_check, run_bfs_model_check_with_bounds,
        run_formal_audit, run_formal_check, scan_proof_text, strip_lean_comments,
        write_first_trace,
    };

    struct StubExec {
        code: i32,
        stdout: String,
    }

    impl CommandExecutor for StubExec {
        fn run_shell(&self, _command: &str, _cwd: &Path) -> CommandOutput {
            CommandOutput {
                exit_code: self.code,
                stdout: self.stdout.clone(),
                stderr: String::new(),
                duration_ms: 1,
            }
        }

        fn run_program(&self, _program: &str, _args: &[&str], cwd: &Path) -> CommandOutput {
            self.run_shell("", cwd)
        }
    }

    type DynamicHandler = Box<dyn Fn(&str, &[&str]) -> (i32, String, String)>;

    struct DynamicExec {
        handler: DynamicHandler,
        calls: RefCell<Vec<String>>,
    }

    impl DynamicExec {
        fn new(handler: impl Fn(&str, &[&str]) -> (i32, String, String) + 'static) -> Self {
            Self {
                handler: Box::new(handler),
                calls: RefCell::new(Vec::new()),
            }
        }
    }

    impl CommandExecutor for DynamicExec {
        fn run_shell(&self, command: &str, _cwd: &Path) -> CommandOutput {
            self.calls.borrow_mut().push(command.to_owned());
            let (exit_code, stdout, stderr) = (self.handler)(command, &[]);
            CommandOutput {
                exit_code,
                stdout,
                stderr,
                duration_ms: 1,
            }
        }

        fn run_program(&self, program: &str, args: &[&str], _cwd: &Path) -> CommandOutput {
            let joined = format!("{program} {}", args.join(" "));
            self.calls.borrow_mut().push(joined);
            let (exit_code, stdout, stderr) = (self.handler)(program, args);
            CommandOutput {
                exit_code,
                stdout,
                stderr,
                duration_ms: 1,
            }
        }
    }

    fn temp_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "ratchet-formal-{name}-{}-{nanos}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    fn opts(
        dir: &Path,
        model: Option<&str>,
        prover: Option<&str>,
        no_cache: bool,
        prove_bite: bool,
    ) -> CheckOptions {
        CheckOptions {
            manifest: dir.join(MANIFEST_PATH),
            model_filter: model.map(str::to_owned),
            prover_cmd_override: prover.map(str::to_owned),
            seed: String::from(DEFAULT_FORMAL_SEED),
            no_cache,
            prove_bite,
            model_bites_only: false,
            allow_bounded: false,
        }
    }

    #[test]
    fn proof_verdict_lattice_and_unknown_reasons_cover_all_variants() {
        for reason in [
            UnknownReason::NoTrials,
            UnknownReason::AllRejected,
            UnknownReason::EmptyProperties,
            UnknownReason::IncompleteSpace,
            UnknownReason::DriftedReplay,
            UnknownReason::DriftedMirrors,
            UnknownReason::MissingCaller,
            UnknownReason::ForbiddenAxiom,
            UnknownReason::UnverifiedModel,
        ] {
            assert_eq!(UnknownReason::from_tag(reason.as_str()), Some(reason));
            assert_eq!(reason.to_string(), reason.as_str());
        }
        assert_eq!(UnknownReason::from_tag("bogus"), None);

        let proved = ProofVerdict::Proved {
            states: 10,
            depth: 3,
            detail: String::from("ok"),
        };
        let bounded = ProofVerdict::Bounded {
            states: 5,
            depth: 2,
            reason: String::from("MaxStates(5)"),
        };
        let sampled = ProofVerdict::Sampled {
            accepted: 8,
            rejected: 1,
            masked_bits: 16,
        };
        let empty_sampled = ProofVerdict::Sampled {
            accepted: 0,
            rejected: 2,
            masked_bits: 0,
        };
        let violated = ProofVerdict::Violated {
            invariant: String::from("inv"),
            detail: String::from("bad"),
            witness: String::from("w"),
        };
        let unknown = ProofVerdict::Unknown {
            reason: UnknownReason::NoTrials,
            detail: String::from("none"),
        };

        assert!(proved.is_admissible(false));
        assert!(proved.is_admissible_with_sampling(false));
        assert!(!bounded.is_admissible(false));
        assert!(bounded.is_admissible(true));
        assert!(bounded.is_admissible_with_sampling(true));
        assert!(!sampled.is_admissible(true));
        assert!(sampled.is_admissible_with_sampling(false));
        assert!(!empty_sampled.is_admissible_with_sampling(true));
        assert!(!violated.is_admissible(true));
        assert!(!violated.is_admissible_with_sampling(true));
        assert!(!unknown.is_admissible(true));
        assert!(!unknown.is_admissible_with_sampling(true));

        assert_eq!(proved.clone().meet(proved.clone()).status_str(), "proved");
        assert_eq!(proved.clone().meet(bounded.clone()).status_str(), "bounded");
        assert_eq!(
            bounded.clone().meet(bounded.clone()).status_str(),
            "bounded"
        );
        assert_eq!(
            bounded.clone().meet(sampled.clone()).status_str(),
            "sampled"
        );
        assert_eq!(
            sampled.clone().meet(sampled.clone()).status_str(),
            "sampled"
        );
        assert_eq!(
            sampled.clone().meet(unknown.clone()).status_str(),
            "unknown"
        );
        assert_eq!(
            unknown.clone().meet(violated.clone()).status_str(),
            "violated"
        );
        assert_eq!(
            violated.clone().meet(proved.clone()).status_str(),
            "violated"
        );

        for v in [&proved, &bounded, &sampled, &violated, &unknown] {
            let jv = v.to_json_value();
            assert_eq!(
                super::ProofVerdict::from_json_value(&jv),
                Some((*v).clone())
            );
        }
    }

    #[test]
    fn backend_parsing_and_error_formatting_cover_all_variants()
    -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(FormalBackend::parse("tla")?, FormalBackend::Tla);
        assert_eq!(
            FormalBackend::parse("state-machine-spec")?,
            FormalBackend::Tla
        );
        assert_eq!(FormalBackend::parse("quint")?, FormalBackend::Quint);
        assert_eq!(FormalBackend::parse("lean")?, FormalBackend::Lean);
        assert_eq!(FormalBackend::parse("theorem-proof")?, FormalBackend::Lean);
        assert_eq!(FormalBackend::parse("kani")?, FormalBackend::Kani);
        assert_eq!(FormalBackend::parse("aeneas")?, FormalBackend::Aeneas);
        assert_eq!(FormalBackend::parse("bounded")?, FormalBackend::Bounded);
        assert_eq!(FormalBackend::parse("stateful")?, FormalBackend::Stateful);
        assert_eq!(FormalBackend::parse("dst")?, FormalBackend::Dst);
        assert_eq!(FormalBackend::Tla.as_str(), "tla");
        assert_eq!(FormalBackend::Quint.as_str(), "quint");
        assert_eq!(FormalBackend::Lean.as_str(), "lean");
        assert_eq!(FormalBackend::Kani.as_str(), "kani");
        assert_eq!(FormalBackend::Aeneas.as_str(), "aeneas");
        assert_eq!(FormalBackend::Bounded.as_str(), "bounded");
        assert_eq!(FormalBackend::Stateful.as_str(), "stateful");
        assert_eq!(FormalBackend::Dst.as_str(), "dst");
        assert!(matches!(
            FormalBackend::parse("bogus"),
            Err(FormalError::InvalidBackend(_))
        ));

        for err in [
            FormalError::InvalidBackend(String::from("a")),
            FormalError::AlreadyExists(String::from("b")),
            FormalError::InvalidManifest(String::from("c")),
            FormalError::InvalidSpec(String::from("d")),
            FormalError::InvalidExpr(String::from("e")),
            FormalError::InvalidTrace(String::from("f")),
            FormalError::Io(String::from("g")),
        ] {
            assert_ne!(err.to_string(), "");
        }
        Ok(())
    }

    #[test]
    fn expression_evaluator_handles_all_operators_and_errors()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut env = BTreeMap::new();
        env.insert(String::from("x"), ExprValue::Int(6));
        env.insert(String::from("y"), ExprValue::Int(2));
        env.insert(String::from("flag"), ExprValue::Bool(true));
        env.insert(String::from("mode"), ExprValue::Str(String::from("ready")));

        assert_eq!(
            eval_expr("(x + y) * 2 - 4 / 2 + x % 4", &env)?,
            ExprValue::Int(16)
        );
        assert_eq!(eval_expr("-y", &env)?, ExprValue::Int(-2));
        assert_eq!(
            eval_expr("x > y && y < x && x >= 6 && y <= 2", &env)?,
            ExprValue::Bool(true)
        );
        assert_eq!(
            eval_expr("mode == \"ready\" /\\ mode /= \"bad\"", &env)?,
            ExprValue::Bool(true)
        );
        assert_eq!(
            eval_expr(
                "flag == TRUE \\/ !flag || ~false && not false and true or false",
                &env
            )
            .ok(),
            Some(ExprValue::Bool(true))
        );
        assert_eq!(ExprValue::Str(String::from("hi")).display_str(), "hi");
        assert_eq!(eval_expr("x != y", &env)?, ExprValue::Bool(true));

        for bad in [
            "",
            "x +",
            "(x + 1",
            "x 1",
            "\"unterminated",
            "99999999999999999999999999",
            "@",
            "unknown_var",
            "x / 0",
            "x % 0",
            "flag + 1",
            "x && true",
        ] {
            assert!(eval_expr(bad, &env).is_err(), "expected err for {bad}");
        }
        Ok(())
    }

    #[test]
    fn init_check_caching_and_prove_bite_work_across_backends()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_dir("init-check");
        let exec = StubExec {
            code: 0,
            stdout: String::from("states=42 depth=3"),
        };

        assert!(init_formal(&dir, "tla", "  ", false).is_err());
        let report = init_formal(&dir, "tla", "mutex", false)?;
        assert!(report.format_text().contains("backend=tla"));
        assert!(report.to_json().contains("formal/mutex.toml"));
        assert!(matches!(
            init_formal(&dir, "tla", "mutex", false),
            Err(FormalError::AlreadyExists(_))
        ));
        fs::remove_file(dir.join(MANIFEST_PATH))?;
        assert!(matches!(
            init_formal(&dir, "tla", "mutex", false),
            Err(FormalError::AlreadyExists(_))
        ));
        let _ = init_formal(&dir, "tla", "mutex", true)?;

        let first = run_formal_check(&dir, &opts(&dir, None, None, false, false), &exec)?;
        assert!(first.passed);
        assert!(!first.results[0].cached);
        assert!(first.results[0].states_explored >= 4);
        assert!(first.format_text().contains("PASS"));
        assert!(first.to_json().contains("\"cached\":false"));

        let second = run_formal_check(&dir, &opts(&dir, None, None, false, false), &exec)?;
        assert!(second.passed);
        assert!(second.results[0].cached);
        assert!(second.format_text().contains("[cached]"));

        let bitten = run_formal_check(&dir, &opts(&dir, Some("mutex"), None, false, true), &exec)?;
        assert!(bitten.passed);
        assert_eq!(bitten.results[0].bite_verified, Some(true));
        assert!(
            run_formal_check(
                &dir,
                &opts(&dir, Some("missing"), None, false, false),
                &exec
            )
            .is_err()
        );

        let lean_dir = temp_dir("lean");
        let _ = init_formal(&lean_dir, "lean", "arith", false)?;
        let lean_ok =
            run_formal_check(&lean_dir, &opts(&lean_dir, None, None, false, true), &exec)?;
        assert!(lean_ok.passed);
        assert_eq!(lean_ok.results[0].bite_verified, Some(true));

        let kani_dir = temp_dir("kani");
        let _ = init_formal(&kani_dir, "kani", "parse_u8", false)?;
        let kani_exec = StubExec {
            code: 0,
            stdout: String::from(
                "Check 1: verify_parse_u8.cover.1\n - Status: SATISFIED\n** 1 of 1 cover properties satisfied\nVERIFICATION:- SUCCESSFUL\n",
            ),
        };
        let kani_opts = opts(&kani_dir, None, None, false, true);
        let kani_ok = run_formal_check(&kani_dir, &kani_opts, &kani_exec)?;
        assert!(kani_ok.passed);
        assert_eq!(kani_ok.results[0].bite_verified, Some(true));

        let dst_dir = temp_dir("dst-backend");
        let _ = init_formal(&dst_dir, "dst", "sim", false)?;
        let dst_ok = run_formal_check(&dst_dir, &opts(&dst_dir, None, None, false, true), &exec)?;
        assert!(dst_ok.passed);
        assert_eq!(dst_ok.results[0].bite_verified, Some(true));
        let sim_path = dst_dir.join("formal/sim.toml");
        fs::write(&sim_path, "scenario = \"all\"\nseeds = 2\n")?;
        let dst_ok_default =
            run_formal_check(&dst_dir, &opts(&dst_dir, None, None, true, true), &exec)?;
        assert!(dst_ok_default.passed);
        assert_eq!(exec.run_program("x", &[], &dir).exit_code, 0);

        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&lean_dir);
        let _ = fs::remove_dir_all(&kani_dir);
        let _ = fs::remove_dir_all(&dst_dir);
        Ok(())
    }

    #[test]
    fn bfs_tla_proof_scanner_external_prover_and_trace_rendering()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_dir("bfs-trace");
        let tla_text = "\
---- MODULE Counter ----
EXTENDS Naturals
VARIABLES n
\\* comment
LOCAL_HEADER
Init ==
  /\\ n = 0
Inc ==
  /\\ n < 3
  /\\ n' = n + 1
Next == Inc
InvSmall == n <= 1
====";
        let parsed_tla = parse_tla_spec(tla_text, 100)?;
        let res = run_bfs_model_check("counter", &parsed_tla, 1)?;
        assert!(!res.passed);
        assert_eq!(res.violated_invariant.as_deref(), Some("InvSmall"));
        let trace = res.trace.as_ref().ok_or("expected counterexample trace")?;
        let mermaid = render_mermaid_statechart(trace);
        assert!(mermaid.starts_with("stateDiagram-v2"));
        assert!(mermaid.contains("VIOLATES InvSmall"));
        let empty_trace = super::CounterexampleTrace {
            model: String::from("empty"),
            invariant: None,
            seed: None,
            steps: Vec::new(),
        };
        assert_eq!(render_mermaid_statechart(&empty_trace), "stateDiagram-v2\n");
        let py_stub = render_regression_stub(trace, "python");
        assert!(py_stub.contains("def test_formal_counterexample_counter"));
        let rs_stub = render_regression_stub(trace, "rust");
        assert!(rs_stub.contains("fn test_formal_counterexample_counter"));

        let parsed_back = parse_trace_input(&trace.to_json())?;
        assert_eq!(parsed_back.steps.len(), trace.steps.len());

        let tlc_out = "\
Error: Invariant Bounded is violated.
State 1: <Initial predicate>
/\\ x = 0
State 2: <Bump line 10>
/\\ x = 4
";
        let from_tlc = parse_trace_input(tlc_out)?;
        assert_eq!(from_tlc.invariant.as_deref(), Some("Bounded"));
        assert_eq!(from_tlc.steps.len(), 2);

        let quint_json = r#"{"states":[{"x":0},{"x":2}]}"#;
        let from_quint = parse_trace_input(quint_json)?;
        assert_eq!(from_quint.steps.len(), 2);
        assert_eq!(from_quint.steps[0].action, "Init");

        let non_obj_state = parse_trace_input(r#"{"steps":[{"action":"a","state":1}]}"#)?;
        assert_eq!(non_obj_state.steps[0].state.len(), 0);

        let seeded_raw = r#"{"model":"---","invariant":"inv","seed":7,"steps":[{"action":"a","state":{"k":"1"}}]}"#;
        let seeded = parse_trace_input(seeded_raw)?;
        assert!(render_regression_stub(&seeded, "python").contains("seed = 7"));
        assert!(render_regression_stub(&seeded, "python").contains("counterexample_model"));

        assert!(parse_trace_input("").is_err());
        assert!(parse_trace_input("{}").is_err());
        assert!(parse_trace_input(r#"{"steps":[]}"#).is_err());
        assert!(parse_trace_input("no states here").is_err());

        let init_viol_src =
            "[init]\nx = 5\nmode = \"bad\"\n[[invariant]]\nname = \"small\"\nexpr = \"x < 2\"\n";
        let init_viol = parse_toml_spec(init_viol_src, 10)?;
        assert!(!run_bfs_model_check("m", &init_viol, 1)?.passed);

        let min_fail_src = "[init]\nx = 0\n[[invariant]]\nname = \"ok\"\nexpr = \"x == 0\"\n";
        let min_fail = parse_toml_spec(min_fail_src, 10)?;
        let under = run_bfs_model_check("m", &min_fail, 5)?;
        assert!(!under.passed);
        assert_eq!(
            under.violated_invariant.as_deref(),
            Some("min_states_floor")
        );
        let depth_fail = run_bfs_model_check_with_bounds("m", &min_fail, 1, 2, None, false)?;
        assert!(!depth_fail.passed);
        assert_eq!(
            depth_fail.violated_invariant.as_deref(),
            Some("min_depth_floor")
        );

        let capped_src = "max_states = 2\n[init]\nx = 0\n[[action]]\nname = \"\"\nguard = \"true\"\nupdates = [\"x = x + 1\"]\n[[invariant]]\nname = \"ok\"\nexpr = \"x >= 0\"\n";
        let capped = parse_toml_spec(capped_src, 2)?;
        let capped_out = run_bfs_model_check("m", &capped, 1)?;
        assert_eq!(capped_out.states_explored, 2);
        assert!(!capped_out.passed);
        assert!(matches!(capped_out.verdict, ProofVerdict::Bounded { .. }));
        let capped_allowed = run_bfs_model_check_with_bounds("m", &capped, 1, 0, None, true)?;
        assert!(capped_allowed.passed);
        let depth_capped = run_bfs_model_check_with_bounds("m", &capped, 1, 0, Some(0), false)?;
        assert!(!depth_capped.passed);
        assert!(matches!(depth_capped.verdict, ProofVerdict::Bounded { .. }));

        let nested_comment = "-- sorry in comment\n/- outer /- inner -/ still comment: sorry -/\nlet s := \"sorry \\\" admit\"\naxiom propext : Prop\n";
        assert!(!strip_lean_comments(nested_comment).contains("still comment"));
        assert_eq!(
            scan_proof_text(nested_comment, &[String::from("propext")]).len(),
            0
        );
        let proof_bad = "axiom unapproved : Prop\ntheorem t : True := by sorry\ntheorem u : True := by admit\ntheorem v : True := by native_decide\n";
        assert_eq!(scan_proof_text(proof_bad, &[]).len(), 4);

        let _ = fs::create_dir_all(dir.join("formal"));
        let _ = fs::write(dir.join("formal/c.tla"), tla_text);
        let _ = fs::write(
            dir.join("formal/ok.tla"),
            tla_text.replace("n <= 1", "n <= 3"),
        );
        let _ = fs::write(dir.join("formal/p.proof"), proof_bad);
        let _ = fs::write(dir.join("formal/p_ok.proof"), nested_comment);
        let _ = fs::write(
            dir.join("formal/dst_bad.toml"),
            "scenario = \"clock-skew-bug\"\nseeds = 2\ninject_bug = true\n",
        );
        let manifest_text = "version = 1\n\
             [[model]]\nname = \"tla_bad\"\nbackend = \"tla\"\nspec = \"formal/c.tla\"\n\
             [[model]]\nname = \"tla_ok\"\nbackend = \"tla\"\nspec = \"formal/ok.tla\"\nplanted_fault_spec = \"formal/ok.tla\"\n\
             [[model]]\nname = \"proof_bad\"\nbackend = \"lean\"\nspec = \"formal/p.proof\"\n\
             [[model]]\nname = \"proof_diff\"\nbackend = \"lean\"\nspec = \"formal/p_ok.proof\"\nallowed_axioms = [\"propext\"]\ndifferential_cmd = \"check-diff\"\n\
             [[model]]\nname = \"dst_bad\"\nbackend = \"dst\"\nspec = \"formal/dst_bad.toml\"\n";
        let _ = fs::write(dir.join(MANIFEST_PATH), manifest_text);

        let fail_exec = StubExec {
            code: 1,
            stdout: tlc_out.to_owned(),
        };
        let report = run_formal_check(&dir, &opts(&dir, None, None, true, true), &fail_exec)?;
        assert!(!report.passed);
        assert!(report.format_text().contains("stateDiagram-v2"));
        let trace_file = dir.join("out/trace.json");
        assert!(write_first_trace(&report, &trace_file)?);
        assert!(trace_file.is_file());

        let ok_exec = StubExec {
            code: 0,
            stdout: String::from("states=99 depth=4"),
        };
        let diff_cfg = opts(&dir, Some("proof_diff"), None, true, false);
        let ok_diff = run_formal_check(&dir, &diff_cfg, &ok_exec)?;
        assert!(ok_diff.passed);

        let ext_cfg = opts(&dir, Some("tla_ok"), Some("my-prover --fast"), true, false);
        let ext_ok = run_formal_check(&dir, &ext_cfg, &ok_exec)?;
        assert!(ext_ok.passed);
        assert_eq!(ext_ok.results[0].states_explored, 99);
        assert!(!write_first_trace(&ext_ok, &dir.join("out/none.json"))?);

        let ext_fail = run_formal_check(&dir, &ext_cfg, &fail_exec)?;
        assert!(!ext_fail.passed);
        assert!(ext_fail.results[0].trace.is_some());

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn manifest_and_spec_validation_errors_are_covered() -> Result<(), Box<dyn std::error::Error>> {
        for bad_manifest in [
            "not = [",
            "version = 1\n",
            "model = []\n",
            "model = 1\n",
            "model = [1]\n",
            "[[model]]\nbackend = \"tla\"\nspec = \"a\"\n",
            "[[model]]\nname = \"a\"\nbackend = \"tla\"\n",
            "[[model]]\nname = \"a\"\nbackend = \"tla\"\nspec = \"a\"\nmirrors = \"bad\"\n",
            "[[model]]\nname = \"a\"\nbackend = \"tla\"\nspec = \"a\"\nmirrors = [1]\n",
            "[[model]]\nname = \"a\"\nbackend = \"tla\"\nspec = \"a\"\nnegative_mutation = 1\n",
        ] {
            assert!(
                parse_manifest(bad_manifest).is_err(),
                "expected err for {bad_manifest}"
            );
        }
        assert!(load_manifest(Path::new("/nonexistent/formal/manifest.toml")).is_err());

        for bad_bites in ["not = [", "model_bite = 1\n", "model_bite = [1]\n"] {
            assert!(parse_model_bites(bad_bites).is_err());
        }
        let bites_res = parse_model_bites(
            "[[model_bite]]\nmodel = \"m\"\nexpect_violation = \"Inv\"\nreplace = { old = \"a\", new = \"b\" }\n[[bite]]\nspec = \"formal/m.tla\"\nfind = \"x\"\nreplace = \"y\"\nexpect_violation = \"Inv2\"\n",
        );
        assert_eq!(bites_res?.len(), 2);

        for bad_toml in [
            "not = [",
            "max_states = 1\n",
            "[init]\nx = [1]\n",
            "action = [1]\n[init]\nx = 0\n[[invariant]]\nname = \"i\"\nexpr = \"true\"\n",
            "[init]\nx = 0\n[[action]]\nname = \"a\"\nupdates = [\"bad\"]\n[[invariant]]\nname = \"i\"\nexpr = \"true\"\n",
            "[init]\nx = 0\n[[action]]\nname = \"a\"\nupdates = [\" = 1\"]\n[[invariant]]\nname = \"i\"\nexpr = \"true\"\n",
            "invariant = [1]\n[init]\nx = 0\n",
            "[init]\nx = 0\n[[invariant]]\nname = \"i\"\nexpr = \"\"\n",
            "[init]\nx = 0\n",
        ] {
            assert!(
                parse_toml_spec(bad_toml, 10).is_err(),
                "expected err for {bad_toml}"
            );
        }
        for bad_tla in [
            "Next == A\n",
            "Init == x = 0\n",
            "Init == x = 0\nNext == Missing\n",
            "Init == x = 0\nA == x' = 1\nNext == A\n",
        ] {
            assert!(
                parse_tla_spec(bad_tla, 10).is_err(),
                "expected err for {bad_tla}"
            );
        }
        let dir = temp_dir("cache-corrupt");
        let _ = fs::create_dir_all(dir.join(".ratchet"));
        let _ = fs::write(dir.join(".ratchet/formal-cache.json"), "{bad");
        let _ = init_formal(&dir, "tla", "ok", false)?;
        let exec = StubExec {
            code: 0,
            stdout: String::new(),
        };
        let checked = run_formal_check(&dir, &opts(&dir, None, None, false, false), &exec)?;
        assert!(checked.passed);
        let _ = fs::write(dir.join(".ratchet/formal-cache.json"), "{}");
        let checked_empty_cache =
            run_formal_check(&dir, &opts(&dir, None, None, false, false), &exec)?;
        assert!(checked_empty_cache.passed);
        let blocker = dir.join("blocker");
        let _ = fs::write(&blocker, "x");
        assert!(write_first_trace(&checked, &blocker.join("x.json")).is_ok());

        let tla_spec = "Init == x = 0\nA == x' = 0\nNext == A\nInv == x = 0\n";
        let _ = fs::write(dir.join("formal/ok.tla"), tla_spec);
        let m_ok =
            "version = 1\n[[model]]\nname = \"ok\"\nbackend = \"tla\"\nspec = \"formal/ok.tla\"\n";
        let _ = fs::write(dir.join(MANIFEST_PATH), m_ok);
        let tla_bite = run_formal_check(&dir, &opts(&dir, None, None, true, true), &exec)?;
        assert!(tla_bite.passed);

        let _ = fs::write(
            dir.join("formal/fail.tla"),
            "Init == x = 0\nA == x' = 1\nNext == A\nInv == x = 0\n",
        );
        let m_fail = "version = 1\n[[model]]\nname = \"fail\"\nbackend = \"tla\"\nspec = \"formal/fail.tla\"\n";
        let _ = fs::write(dir.join(MANIFEST_PATH), m_fail);
        let tla_fail = run_formal_check(&dir, &opts(&dir, None, None, true, false), &exec)?;
        assert!(write_first_trace(&tla_fail, &blocker.join("t.json")).is_err());
        assert!(write_first_trace(&tla_fail, &dir).is_err());
        assert!(write_first_trace(&tla_fail, Path::new("")).is_err());
        assert!(tla_fail.to_json().contains("\"passed\":false"));

        assert!(parse_trace_input("{bad json").is_err());
        assert!(parse_toml_spec("[init]\nx = 0\n[[action]]\nname = \"a\"\nupdates = [1]\n[[invariant]]\nname = \"i\"\nexpr = \"true\"\n", 10).is_err());

        let plain_fail = StubExec {
            code: 1,
            stdout: String::from("prover crashed"),
        };
        let o_plain = opts(&dir, None, Some("crash-prover --flag"), true, false);
        let plain_res = run_formal_check(&dir, &o_plain, &plain_fail)?;
        assert!(!plain_res.passed);
        assert!(plain_res.to_json().contains("external_prover_failure"));

        let _ = fs::write(dir.join("formal/bad_dst.toml"), "not = [");
        let _ = fs::write(
            dir.join(MANIFEST_PATH),
            "version = 1\n[[model]]\nname = \"d\"\nbackend = \"dst\"\nspec = \"formal/bad_dst.toml\"\n",
        );
        assert!(run_formal_check(&dir, &opts(&dir, None, None, true, false), &exec).is_err());

        let _ = fs::write(dir.join("formal/bad_dst.toml"), "scenario = \"bogus\"\n");
        assert!(run_formal_check(&dir, &opts(&dir, None, None, true, false), &exec).is_err());
        let _ = fs::write(
            dir.join("formal/bad_dst.toml"),
            "command = \"sim\"\nreach_sites = [1]\n",
        );
        assert!(run_formal_check(&dir, &opts(&dir, None, None, true, false), &exec).is_err());
        let _ = fs::write(
            dir.join("formal/bad_dst.toml"),
            "command = \"sim\"\nreach_sites = [\"bad\"]\n",
        );
        assert!(run_formal_check(&dir, &opts(&dir, None, None, true, false), &exec).is_err());
        let _ = fs::write(
            dir.join("formal/bad_dst.toml"),
            "command = \"sim\"\nseeds = \"bad\"\n",
        );
        assert!(run_formal_check(&dir, &opts(&dir, None, None, true, false), &exec).is_err());

        let _ = fs::write(
            dir.join(MANIFEST_PATH),
            "version = 1\n[[model]]\nname = \"m\"\nbackend = \"tla\"\nspec = \"formal/no_such.toml\"\n",
        );
        assert!(run_formal_check(&dir, &opts(&dir, None, None, true, false), &exec).is_err());

        let _ = fs::write(
            dir.join(MANIFEST_PATH),
            "version = 1\n[[model]]\nname = \"ok\"\nbackend = \"tla\"\nspec = \"formal/ok.tla\"\nplanted_fault_spec = \"formal/no_fault.tla\"\n",
        );
        assert!(run_formal_check(&dir, &opts(&dir, None, None, true, true), &exec).is_err());

        let io_dir = temp_dir("formal-io-err");
        assert_eq!(
            resolve_formal_cache_path(&io_dir),
            io_dir.join(".ratchet/formal-cache.json")
        );
        let _ = fs::write(io_dir.join("formal"), "file-blocker");
        assert!(init_formal(&io_dir, "tla", "x", true).is_err());
        let _ = fs::remove_file(io_dir.join("formal"));
        let _ = fs::create_dir_all(io_dir.join("formal/manifest.toml"));
        assert!(init_formal(&io_dir, "tla", "x", true).is_err());
        let _ = fs::remove_dir_all(io_dir.join("formal/manifest.toml"));
        let _ = fs::create_dir_all(io_dir.join("formal/x.toml"));
        assert!(init_formal(&io_dir, "tla", "x", true).is_err());
        let _ = fs::remove_dir_all(io_dir.join("formal/x.toml"));
        let _ = init_formal(&io_dir, "tla", "x", true)?;
        let _ = fs::write(io_dir.join(".ratchet"), "file-blocker");
        assert!(run_formal_check(&io_dir, &opts(&io_dir, None, None, true, false), &exec).is_err());
        let _ = fs::remove_file(io_dir.join(".ratchet"));
        let _ = fs::create_dir_all(io_dir.join(".ratchet/formal-cache.json"));
        assert!(run_formal_check(&io_dir, &opts(&io_dir, None, None, true, false), &exec).is_err());
        let _ = fs::remove_dir_all(&io_dir);
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn formal_audit_enforces_all_seven_tier0_anti_tautology_checks() {
        let dir = temp_dir("audit-all");
        let _ = fs::create_dir_all(dir.join("formal/lean"));
        let _ = fs::create_dir_all(dir.join("docs/process"));
        let _ = fs::create_dir_all(dir.join("quality/bites.d"));
        let _ = fs::create_dir_all(dir.join("crates/kernel/src"));
        let _ = fs::create_dir_all(dir.join("crates/app/src"));
        let _ = fs::create_dir_all(dir.join("crates/test-support/src"));
        let _ = fs::create_dir_all(dir.join("symbolic/src"));

        let _ = fs::write(
            dir.join("crates/kernel/src/verified.rs"),
            "pub fn checked_add(a: i64, b: i64) -> Option<i64> { a.checked_add(b) }\n\
             pub const fn helper_id(x: i64) -> i64 { x }\n\
             #[cfg(test)]\nmod tests {\n    use super::*;\n    fn t() { let _ = checked_add(1, 2); }\n}\n",
        );
        let _ = fs::write(
            dir.join("crates/app/src/lib.rs"),
            "// checked_add(1, 2) in comment\n\
             const S: &str = \"helper_id(0)\";\n\
             const R: &str = r#\"helper_id(1)\"#;\n\
             const C: char = 'x';\n\
             const E: char = '\\n';\n\
             pub fn run<'a>(s: &'a str) -> Option<i64> { let _ = s; crate::checked_add(helper_id(1), 2) }\n",
        );
        let _ = fs::write(
            dir.join("crates/test-support/src/lib.rs"),
            "pub fn ignore() { let _ = helper_id(1); }\n",
        );
        let _ = fs::write(
            dir.join("symbolic/src/lib.rs"),
            "#[kani::ensures(|res: &u8| *res >= x)]\nfn inc_sat(x: u8) -> u8 { x.saturating_add(1) }\n\
             #[kani::proof_for_contract(inc_sat)]\nfn proof_contract() { let x: u8 = 1; let _ = inc_sat(x); kani::cover!(true, \"ok\"); }\n\
             #[kani::proof]\nfn proof_plain() { let x: u8 = 1; assert_eq!(x, 1); kani::cover!(x == 1, \"hit\"); }\n",
        );
        let _ = fs::write(
            dir.join("formal/Mutex.tla"),
            "---- MODULE Mutex ----\nInit == x = 0\nAcquire == x = 0 /\\ x' = 1\nReject == x = 1 /\\ x' = 1\nNext ==\n  \\/ Acquire\n  \\/ Reject\nInvBound == x <= 1\nHazardRejectReached == x = 1\n====\n",
        );
        let _ = fs::write(
            dir.join("formal/Mutex.cfg"),
            "SPECIFICATION Spec\nINVARIANTS\n  InvBound\n",
        );
        let _ = fs::write(
            dir.join("formal/lean/Verified.lean"),
            "/- nested /- sorry -/ block -/\nnamespace Demo\ntheorem add_ok : 1 = 1 := rfl\ntheorem add_ok_non_vacuous_witness : 1 = 1 := rfl\nend Demo\n",
        );
        let _ = fs::write(
            dir.join(MODEL_BITES_PATH),
            "[[model_bite]]\nmodel = \"mutex\"\nname = \"drop guard\"\nexpect_violation = \"InvBound\"\nreplace = { old = \"x = 0 /\\\\ x' = 1\", new = \"x' = 2\" }\n",
        );
        let _ = fs::write(
            dir.join("quality/bites.toml"),
            "[[bite]]\ngate = \"formal\"\nname = \"mutex code departs\"\n",
        );
        let _ = fs::write(
            dir.join("quality/bites.d/lean.toml"),
            "[[bite]]\ngate = \"formal\"\nname = \"lean kernel departs\"\n",
        );
        let _ = fs::write(
            dir.join("docs/process/binding.md"),
            "## Formal verification\n- Model: `formal/**`\n- Mirrors: `crates/app/src/lib.rs`, `crates/kernel/src/verified.rs`\n- Synced: `abcdef1234567`\n",
        );
        let _ = fs::write(
            dir.join(MANIFEST_PATH),
            "[meta]\ntla_rs_version = \"v0.24.11\"\n\n\
             [[tla_model]]\nname = \"mutex\"\nspec = \"formal/Mutex.tla\"\nconfig = \"formal/Mutex.cfg\"\n\
             mode = \"seeded\"\nmin_states = 2\nmin_depth = 1\n\
             required_actions = [\"Acquire\"]\nnegative_actions = [\"Reject\"]\n\
             hazard_reachability = [\"HazardRejectReached\"]\n\
             driver_cmd = \"emit\"\n\
             negative_mutation = { find = \"x' = 1\", replace = \"x' = 9\" }\n\
             mirrors = [\"crates/app/src/lib.rs\"]\n\
             code_bites = [\"mutex code departs\"]\n\n\
             [[lean_proof]]\nname = \"kernels\"\nroot = \"formal/lean/Verified.lean\"\n\
             aeneas_source = \"crates/kernel/src/verified.rs\"\n\
             aeneas_output = \"formal/lean/Verified.lean\"\n\
             sources = [\"formal/lean/Verified.lean\"]\n\
             theorems = [\"Demo.add_ok\", \"Demo.add_ok_non_vacuous_witness\"]\n\
             witness_theorems = [\"Demo.add_ok_non_vacuous_witness\"]\n\
             allowed_axioms = [\"propext\"]\n\
             mirrors = [\"crates/kernel/src/verified.rs\"]\n\
             code_bites = [\"lean kernel departs\"]\n",
        );

        let clean_git = DynamicExec::new(|_prog, _args| (0, String::new(), String::new()));
        let green = run_formal_audit(&dir, &AuditOptions::default(), &clean_git);
        assert!(green.passed, "findings: {:?}", green.findings);
        assert!(green.format_text().contains("audit: pass"));
        assert!(green.to_json().contains("\"passed\":true"));

        let drifted_git = DynamicExec::new(|_prog, args| {
            if args.first() == Some(&"log") {
                (0, String::from("1111111\n2222222\n"), String::new())
            } else {
                (0, String::new(), String::new())
            }
        });
        let drifted = run_formal_audit(&dir, &AuditOptions::default(), &drifted_git);
        assert!(!drifted.passed);
        assert_eq!(
            drifted.verdict,
            ProofVerdict::Unknown {
                reason: UnknownReason::DriftedMirrors,
                detail: drifted.findings[0].message.clone(),
            }
        );
        assert!(drifted.format_text().contains("drifted_mirrors"));
        assert!(drifted.to_json().contains("drifted_mirrors"));

        let branch_with_formal_edit = DynamicExec::new(|_prog, args| {
            if args.first() == Some(&"log") {
                (0, String::from("1111111\n"), String::new())
            } else {
                (0, String::new(), String::new())
            }
        });
        assert!(!run_formal_audit(&dir, &AuditOptions::default(), &branch_with_formal_edit).passed);

        let _ = fs::write(
            dir.join("formal/Orphan.tla"),
            "---- MODULE Orphan ----\n====\n",
        );
        let _ = fs::write(
            dir.join("crates/kernel/src/verified.rs"),
            "pub fn checked_add(a: i64, b: i64) -> Option<i64> { a.checked_add(b) }\n\
             pub fn helper_id(x: i64) -> i64 { x }\n\
             pub fn dead_kernel(x: i64) -> i64 { x }\n",
        );
        let _ = fs::write(
            dir.join("symbolic/src/bad.rs"),
            "#[kani::proof]\nfn vacuous() { let _x = 1; }\n",
        );
        let multi_fail = run_formal_audit(&dir, &AuditOptions::default(), &clean_git);
        assert!(!multi_fail.passed);
        let has_missing_caller = multi_fail
            .findings
            .iter()
            .any(|f| f.reason == UnknownReason::MissingCaller);
        assert!(has_missing_caller);
        let has_orphan = multi_fail
            .findings
            .iter()
            .any(|f| f.check == "orphan-formal-file");
        assert!(has_orphan);
        let has_post = multi_fail
            .findings
            .iter()
            .any(|f| f.check == "kani-postcondition");
        assert!(has_post);
        assert!(multi_fail.findings.iter().any(|f| f.check == "kani-cover"));

        let sym_only = run_formal_audit(
            &dir,
            &AuditOptions {
                manifest: None,
                paths: vec![PathBuf::from("symbolic/src/bad.rs")],
            },
            &clean_git,
        );
        assert!(!sym_only.passed);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn four_wall_formal_check_drives_tla_lean_aeneas_and_kani()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_dir("four-wall");
        let _ = fs::create_dir_all(dir.join("formal/lean"));
        let _ = fs::create_dir_all(dir.join("crates/kernel/src"));
        let _ = fs::create_dir_all(dir.join("symbolic/src"));

        let _ = fs::write(
            dir.join("formal/Lock.tla"),
            "---- MODULE Lock ----\nEXTENDS Extra\nInit == x = 0\nTake == x = 0 /\\ x' = 1\nDeny == x = 1 /\\ x' = 1\nNext == Take \\/ Deny\nInvSafe == x <= 1\nHazardDeny == x = 1\n====\n",
        );
        let _ = fs::write(
            dir.join("formal/Extra.tla"),
            "---- MODULE Extra ----\n====\n",
        );
        let _ = fs::write(
            dir.join("formal/Lock.cfg"),
            "SPECIFICATION Spec\nINVARIANTS\n  InvSafe\n",
        );
        let _ = fs::write(
            dir.join(MODEL_BITES_PATH),
            "[[model_bite]]\nmodel = \"lock\"\nname = \"break safety\"\nexpect_violation = \"InvSafe\"\nreplace = { old = \"x <= 1\", new = \"x < 0\" }\n",
        );
        let _ = fs::write(
            dir.join("crates/kernel/src/k.rs"),
            "pub fn id(x: i64) -> i64 { x }\n",
        );
        let _ = fs::write(
            dir.join("formal/lean/Base.lean"),
            "def baseVal : Nat := 1\n",
        );
        let _ = fs::write(
            dir.join("formal/lean/Extracted.lean"),
            "import Base\ntheorem id_ok : baseVal = 1 := rfl\n",
        );
        let _ = fs::write(
            dir.join("symbolic/src/lib.rs"),
            "#[kani::proof]\nfn verify_id() { let x: u8 = 1; assert!(x == 1); kani::cover!(x == 1, \"one\"); }\n",
        );

        let _ = fs::write(
            dir.join(MANIFEST_PATH),
            "[meta]\ntla_bin = \"fake-tla\"\nlean_bin = \"fake-lean\"\nkani_cmd = \"fake-kani\"\n\n\
             [[tla_model]]\nname = \"lock\"\nspec = \"formal/Lock.tla\"\nconfig = \"formal/Lock.cfg\"\n\
             mode = \"seeded\"\nmin_states = 10\nmin_depth = 3\n\
             required_actions = [\"Take\"]\nnegative_actions = [\"Deny\"]\n\
             hazard_reachability = [\"HazardDeny\"]\n\
             driver_cmd = \"emit-traces\"\n\
             negative_mutation = { find = \"action: Deny\", replace = \"action: Bogus\" }\n\n\
             [[lean_proof]]\nname = \"lean_id\"\nroot = \"formal/lean/Extracted.lean\"\n\
             sources = [\"formal/lean/Base.lean\", \"formal/lean/Extracted.lean\"]\n\
             theorems = [\"id_ok\"]\n\
             allowed_axioms = [\"propext\"]\n\
             differential_cmd = \"run-diff\"\n\n\
             [[aeneas_model]]\nname = \"aeneas_only\"\n\
             aeneas_source = \"crates/kernel/src/k.rs\"\n\
             aeneas_output = \"formal/lean/Base.lean\"\n\
             prover_cmd = \"fake-aeneas\"\n\n\
             [[kani_model]]\nname = \"kani_id\"\nspec = \"symbolic/src/lib.rs\"\n",
        );

        let exec = DynamicExec::new(|cmd, _args| {
            if cmd.contains("emit-traces") {
                for tok in cmd.split_whitespace() {
                    if let Some(val) = tok.strip_prefix("RATCHET_FORMAL_TRACE_OUT=") {
                        let p = val.trim_matches('\'');
                        let _ = fs::write(p, "action: Take\naction: Deny\nseed: primary\n");
                    } else if let Some(val) = tok.strip_prefix("RATCHET_FORMAL_TRACE_OUT_ALT=") {
                        let p = val.trim_matches('\'');
                        let _ = fs::write(p, "action: Deny\naction: Take\nseed: alt\n");
                    }
                }
                return (0, String::new(), String::new());
            }
            if cmd.contains("fake-tla") {
                if cmd.contains("--scenario") {
                    let is_bad = cmd.contains("corrupted.scenario");
                    return if is_bad {
                        (1, String::new(), String::from("corrupted trace rejected"))
                    } else {
                        (0, String::from("scenario ok"), String::new())
                    };
                }
                for part in cmd.split('\'') {
                    if part.ends_with("Lock.tla")
                        && let Ok(spec_body) = fs::read_to_string(part)
                    {
                        if spec_body.contains("NotHazardDeny") {
                            return (
                                1,
                                String::from("Invariant NotHazardDeny is violated."),
                                String::new(),
                            );
                        }
                        if spec_body.contains("x < 0") {
                            return (
                                1,
                                String::from("Invariant InvSafe is violated."),
                                String::new(),
                            );
                        }
                    }
                }
                return (
                    0,
                    String::from("Reachable states: 25\nMax depth: 4\n"),
                    String::new(),
                );
            }
            if cmd.contains("fake-aeneas") {
                for tok in cmd.split([';', ' ']) {
                    if let Some(val) = tok.strip_prefix("RATCHET_AENEAS_OUT_FILE=") {
                        let p = val.trim_matches('\'');
                        let _ = fs::write(p, "def baseVal : Nat := 1\n");
                    }
                }
                return (0, String::new(), String::new());
            }
            if cmd.contains("fake-lean") {
                if cmd.contains("_AxiomCheck.lean") {
                    return (
                        0,
                        String::from("'id_ok' depends on axioms: [propext]\n"),
                        String::new(),
                    );
                }
                return (0, String::new(), String::new());
            }
            (
                0,
                String::from("Status: SATISFIED (kani::cover one)\nVERIFICATION:- SUCCESSFUL\n"),
                String::new(),
            )
        });

        let check_opts = CheckOptions::new(dir.join(MANIFEST_PATH));
        let report = run_formal_check(&dir, &check_opts, &exec)?;
        assert!(report.passed, "results: {:?}", report.results);
        assert_eq!(report.results.len(), 4);
        assert_eq!(report.verdict.status_str(), "proved");

        let bad_kani_exec = DynamicExec::new(|_cmd, _args| {
            (
                0,
                String::from("Property cover 1: Status: UNSATISFIED\n"),
                String::new(),
            )
        });
        let mut kani_only = CheckOptions::new(dir.join(MANIFEST_PATH));
        kani_only.model_filter = Some(String::from("kani_id"));
        kani_only.no_cache = true;
        let kani_fail = run_formal_check(&dir, &kani_only, &bad_kani_exec)?;
        assert!(!kani_fail.passed);
        let is_kani_inc = matches!(
            kani_fail.results[0].verdict,
            ProofVerdict::Unknown {
                reason: UnknownReason::IncompleteSpace,
                ..
            }
        );
        assert!(is_kani_inc);

        let bad_axiom_exec = DynamicExec::new(|cmd, _args| {
            if cmd.contains("_AxiomCheck.lean") {
                (
                    0,
                    String::from("'id_ok' depends on axioms: [ custom_bad_axiom ]\n"),
                    String::new(),
                )
            } else {
                (0, String::new(), String::new())
            }
        });
        let mut lean_only = CheckOptions::new(dir.join(MANIFEST_PATH));
        lean_only.model_filter = Some(String::from("lean_id"));
        lean_only.no_cache = true;
        let lean_fail = run_formal_check(&dir, &lean_only, &bad_axiom_exec)?;
        assert!(!lean_fail.passed);
        let is_forbidden_ax = matches!(
            lean_fail.results[0].verdict,
            ProofVerdict::Unknown {
                reason: UnknownReason::ForbiddenAxiom,
                ..
            }
        );
        assert!(is_forbidden_ax);

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn prover_resolvers_metrics_and_worktree_cache_cover_all_paths()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::json::JsonValue;

        assert_eq!(ProofVerdict::from_json_value(&JsonValue::Null), None);
        let bogus_v = JsonValue::Object(vec![(
            String::from("status"),
            JsonValue::Str(String::from("other")),
        )]);
        assert_eq!(ProofVerdict::from_json_value(&bogus_v), None);

        let mf_res = parse_manifest(
            "[[lean_proof]]\nname = \"ov\"\nbackend = \"aeneas\"\nsources = [\"formal/lean/S.lean\"]\n\
             [[kani_model]]\nname = \"kh\"\nharness = \"symbolic/src/h.rs\"\n\
             [[kani_model]]\nname = \"kd\"\n",
        );
        let mf = mf_res?;
        assert_eq!(mf.models[0].backend, FormalBackend::Aeneas);
        assert_eq!(mf.models[1].spec, "symbolic/src/h.rs");
        assert_eq!(mf.models[2].spec, "symbolic/src/lib.rs");

        assert_ne!(super::first_env_var(&["__RATCHET_NO_VAR__", "PATH"]), "");
        assert_eq!(super::first_env_var(&["__RATCHET_NO_VAR__"]), "");
        assert_eq!(
            super::cache_roots_from("/custom")[0],
            PathBuf::from("/custom")
        );
        assert!(super::cache_roots_from("").len() >= 2);
        assert!(super::cache_roots().len() >= 2);

        let dir = temp_dir("resolvers");
        let mut meta = super::FormalMeta::default();
        assert_eq!(
            super::resolve_tla_binary_in(&meta, "env-tla", &[])?,
            "env-tla"
        );
        meta.tla_bin = String::from("meta-tla");
        assert_eq!(
            super::resolve_tla_binary_in(&meta, "env-tla", &[])?,
            "meta-tla"
        );
        meta.tla_bin.clear();
        assert_eq!(super::resolve_tla_binary_in(&meta, "", &[])?, "tla-rs");
        meta.tla_rs_version = String::from("v0.99.0");
        let mac_dir = dir.join("morpheus-tla-rs-v0.99.0");
        let _ = fs::create_dir_all(&mac_dir);
        let _ = fs::write(mac_dir.join("tla-macos-arm64"), "bin");
        assert!(
            super::resolve_tla_binary_in(&meta, "", std::slice::from_ref(&dir))?
                .contains("tla-macos-arm64")
        );
        meta.tla_rs_version.clear();
        let lin_dir = dir.join("morpheus-tla-rs-v0.24.11");
        let _ = fs::create_dir_all(&lin_dir);
        let _ = fs::write(lin_dir.join("tla-linux-amd64"), "corrupt");
        assert!(super::resolve_tla_binary_in(&meta, "", std::slice::from_ref(&dir)).is_err());
        let _ = super::resolve_tla_binary(&super::FormalMeta::default());

        assert_eq!(
            super::resolve_lean_binary_in(&meta, "env-lean", &[]),
            "env-lean"
        );
        meta.lean_bin = String::from("meta-lean");
        assert_eq!(super::resolve_lean_binary_in(&meta, "", &[]), "meta-lean");
        meta.lean_bin.clear();
        assert_eq!(super::resolve_lean_binary_in(&meta, "", &[]), "lean");
        meta.lean_version = String::from("v4.99.0");
        let ldir = dir.join("morpheus-lean-v4.99.0/lean-4.99.0-darwin/bin");
        let _ = fs::create_dir_all(&ldir);
        let _ = fs::write(ldir.join("lean"), "bin");
        assert!(
            super::resolve_lean_binary_in(&meta, "", std::slice::from_ref(&dir)).contains("4.99.0")
        );
        let _ = super::resolve_lean_binary(&super::FormalMeta::default());

        let both_set = |k: &str| {
            if k == "RATCHET_TLA_BIN" {
                String::from("/opt/tla")
            } else if k == "MORPHEUS_TLA_BIN" {
                String::from("/old/tla")
            } else {
                String::new()
            }
        };
        assert_eq!(
            super::resolve_formal_env_with(&["RATCHET_TLA_BIN"], "MORPHEUS_TLA_BIN", &both_set),
            (String::from("/opt/tla"), None)
        );
        assert_eq!(
            super::resolve_formal_env_with(&["MISSING_PRIMARY"], "MORPHEUS_TLA_BIN", &both_set),
            (
                String::from("/old/tla"),
                Some(String::from(
                    "warning: MORPHEUS_TLA_BIN is deprecated; use MISSING_PRIMARY instead"
                ))
            )
        );
        assert_eq!(
            super::resolve_formal_env_with(&["RATCHET_TLA_BIN"], "MORPHEUS_TLA_BIN", &|k| {
                if k == "MORPHEUS_TLA_BIN" {
                    String::from("/old/tla")
                } else {
                    String::new()
                }
            }),
            (
                String::from("/old/tla"),
                Some(String::from(
                    "warning: MORPHEUS_TLA_BIN is deprecated; use RATCHET_TLA_BIN instead"
                ))
            )
        );
        assert_eq!(
            super::resolve_formal_env_with(&["RATCHET_TLA_BIN"], "MORPHEUS_TLA_BIN", &|_| {
                String::new()
            }),
            (String::new(), None)
        );
        let mut warn_buf = Vec::new();
        assert_eq!(
            super::resolve_formal_env_into(
                &["RATCHET_TLA_BIN"],
                "MORPHEUS_TLA_BIN",
                &|k| if k == "MORPHEUS_TLA_BIN" {
                    String::from("/old/tla")
                } else {
                    String::new()
                },
                &mut warn_buf,
            ),
            "/old/tla"
        );
        assert!(String::from_utf8_lossy(&warn_buf).contains("MORPHEUS_TLA_BIN is deprecated"));

        let pg_model = super::ModelEntry {
            name: String::from("pg_test"),
            backend: super::FormalBackend::Tla,
            spec: String::new(),
            config: String::new(),
            sources: Vec::new(),
            mirrors: Vec::new(),
            prover_cmd: String::new(),
            prover_version: String::new(),
            allowed_axioms: Vec::new(),
            differential_cmd: String::new(),
            differential_pkg: String::new(),
            differential_test: String::new(),
            driver_cmd: String::new(),
            driver_pkg: String::from("pkg"),
            driver_test: String::from("tst"),
            needs_pg: true,
            mode: String::new(),
            max_states: 0,
            min_states: 0,
            min_states_explicit: None,
            min_depth: 0,
            min_depth_explicit: None,
            max_depth: None,
            allow_bounded: false,
            hazard_reachability: Vec::new(),
            required_actions: Vec::new(),
            negative_actions: Vec::new(),
            negative_mutation: None,
            theorems: Vec::new(),
            witness_theorems: Vec::new(),
            aeneas_source: None,
            aeneas_crate_name: String::new(),
            aeneas_output: None,
            code_bites: Vec::new(),
            planted_fault_spec: String::new(),
        };
        let trace = dir.join("t.scenario");
        let alt = dir.join("a.scenario");
        let wrapped = super::build_tla_driver_shell_with(
            &dir,
            &pg_model,
            &trace,
            &alt,
            "1",
            "2",
            "",
            "custom-pg --",
        );
        assert!(wrapped.contains("custom-pg -- cargo nextest run"));
        let plain =
            super::build_tla_driver_shell_with(&dir, &pg_model, &trace, &alt, "1", "2", "", "");
        assert!(!plain.contains("with_pg.py"));
        let scripts_dir = dir.join("scripts");
        let _ = fs::create_dir_all(&scripts_dir);
        let _ = fs::write(scripts_dir.join("with_pg.py"), "");
        let legacy_pg =
            super::build_tla_driver_shell_with(&dir, &pg_model, &trace, &alt, "1", "2", "", "");
        assert!(legacy_pg.contains("python3 scripts/with_pg.py -- cargo nextest run"));

        meta.aeneas_version = String::from("vtest");
        let adir = dir.join("morpheus-aeneas-vtest");
        let _ = fs::create_dir_all(&adir);
        let _ = fs::write(adir.join("charon"), "c");
        let _ = fs::write(adir.join("aeneas"), "a");
        let (ch, ae) =
            super::resolve_charon_and_aeneas_in(&meta, "", "", std::slice::from_ref(&dir));
        assert!(ch.contains("charon") && ae.contains("aeneas"));
        assert_eq!(
            super::resolve_charon_and_aeneas_in(&meta, "", "", &[]),
            (String::from("charon"), String::from("aeneas"))
        );
        meta.charon_bin = String::from("mc");
        meta.aeneas_bin = String::from("ma");
        assert_eq!(
            super::resolve_charon_and_aeneas_in(&meta, "", "", &[]),
            (String::from("mc"), String::from("ma"))
        );
        let _ = super::resolve_charon_and_aeneas(&super::FormalMeta::default());

        meta.kani_cmd.clear();
        assert_eq!(
            super::resolve_kani_cmd(&meta, "ov-kani", "env-k"),
            "ov-kani"
        );
        assert_eq!(super::resolve_kani_cmd(&meta, "", "env-k"), "env-k");
        assert_eq!(super::resolve_kani_cmd(&meta, "", ""), "cargo kani");
        meta.kani_cmd = String::from("meta-k");
        assert_eq!(super::resolve_kani_cmd(&meta, "", "env-k"), "meta-k");

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn prover_outcomes_and_shared_worktree_cache_cover_all_branches()
    -> Result<(), Box<dyn std::error::Error>> {
        let tlc =
            "1,234 distinct states found.\nThe depth of the complete state graph search is 9.\n";
        assert_eq!(
            super::parse_prover_states_and_depth(tlc),
            (Some(1234), Some(9))
        );

        let mut model = parse_manifest("[[tla_model]]\nname = \"m\"\nspec = \"formal/M.tla\"\nmin_states = 20\nmin_depth = 5\n")?.models.remove(0);
        let low_states = CommandOutput {
            exit_code: 0,
            stdout: String::from("Reachable states: 5\nMax depth: 6\n"),
            stderr: String::new(),
            duration_ms: 1,
        };
        assert_eq!(
            super::prover_output_to_outcome("m", &model, &low_states, false)
                .violated_invariant
                .as_deref(),
            Some("min_states_floor")
        );
        let low_depth = CommandOutput {
            exit_code: 0,
            stdout: String::from("Reachable states: 25\nMax depth: 2\n"),
            stderr: String::new(),
            duration_ms: 1,
        };
        assert_eq!(
            super::prover_output_to_outcome("m", &model, &low_depth, false)
                .violated_invariant
                .as_deref(),
            Some("min_depth_floor")
        );
        let bounded_out = CommandOutput {
            exit_code: 0,
            stdout: String::from("State limit reached\nReachable states: 25\nMax depth: 6\n"),
            stderr: String::new(),
            duration_ms: 1,
        };
        assert!(!super::prover_output_to_outcome("m", &model, &bounded_out, false).passed);
        assert!(super::prover_output_to_outcome("m", &model, &bounded_out, true).passed);

        let repo = temp_dir("git-common-cache");
        let wt = temp_dir("git-common-wt");
        let _ = fs::remove_dir_all(&wt);
        let _ = fs::create_dir_all(repo.join("formal"));
        let _ = fs::create_dir_all(repo.join("crates/c1/tests"));
        let _ = fs::create_dir_all(repo.join("crates/c2/tests/diff_t"));
        let _ = fs::write(repo.join("formal/M.tla"), "EXTENDS A, , B\n");
        let _ = fs::write(repo.join("formal/A.tla"), "---- MODULE A ----\n====\n");
        let _ = fs::write(repo.join("crates/c1/tests/diff_t.rs"), "fn t() {}\n");
        let _ = fs::write(repo.join("crates/c2/tests/diff_t/main.rs"), "fn m() {}\n");
        let _ = fs::write(repo.join("crates/c1/lib.rs"), "pub fn k() {}\n");
        model.mirrors = vec![String::from("crates/c1/lib.rs")];
        model.differential_test = String::from("diff_t");
        let inputs = super::collect_transitive_formal_inputs(&repo, &model);
        assert!(inputs.iter().any(|p| p == "formal/A.tla"));
        assert!(inputs.iter().any(|p| p == "crates/c1/tests/diff_t.rs"));
        assert!(inputs.iter().any(|p| p == "crates/c2/tests/diff_t/main.rs"));

        for args in [
            &["init"][..],
            &["config", "user.email", "t@example.com"],
            &["config", "user.name", "Tester"],
            &["add", "."],
            &["commit", "-m", "init"],
        ] {
            let status = std::process::Command::new("git")
                .args(args)
                .current_dir(&repo)
                .status()?;
            assert!(status.success());
        }
        let wt_str = wt.to_string_lossy().into_owned();
        let wt_ok = std::process::Command::new("git")
            .args(["worktree", "add", &wt_str, "-b", "wt-test"])
            .current_dir(&repo)
            .status()?;
        assert!(wt_ok.success());
        let cache_p = resolve_formal_cache_path(&wt);
        assert_eq!(cache_p, resolve_formal_cache_path(&repo));
        let _ = fs::create_dir_all(cache_p.parent().unwrap_or(&repo));
        let _ = fs::write(
            &cache_p,
            "{\"version\":2,\"entries\":{\"k1\":{\"passed\":true,\"states_explored\":3},\"k2\":{\"passed\":false}}}\n",
        );
        let loaded = super::load_cache(&wt);
        assert_eq!(
            loaded.get("k1").map(|r| r.verdict.status_str()),
            Some("proved")
        );
        assert_eq!(
            loaded.get("k2").map(|r| r.verdict.status_str()),
            Some("unknown")
        );

        let _ = fs::remove_dir_all(&wt);
        let _ = fs::remove_dir_all(&repo);
        Ok(())
    }

    #[test]
    fn rust_and_lean_lexers_and_bfs_edge_cases_cover_all_branches()
    -> Result<(), Box<dyn std::error::Error>> {
        let term_res = parse_toml_spec(
            "[init]\nx = 0\n[[action]]\nname = \"once\"\nguard = \"x == 0\"\nupdates = [\"x = 1\"]\n[[invariant]]\nname = \"ok\"\nexpr = \"x <= 1\"\n",
            10,
        );
        let term = term_res?;
        let done_at_1 = run_bfs_model_check_with_bounds("m", &term, 1, 1, Some(1), false)?;
        assert!(done_at_1.passed);
        let bad_res = parse_toml_spec(
            "[init]\nx = 0\n[[action]]\nname = \"bad\"\nguard = \"1 + true\"\nupdates = [\"x = 1\"]\n[[invariant]]\nname = \"ok\"\nexpr = \"true\"\n",
            10,
        );
        let bad_guard = bad_res?;
        assert!(run_bfs_model_check("m", &bad_guard, 1).is_err());

        let lean_txt = "/- multi\nline -/\nlet s := \"a\\\nb\nc\"\n";
        assert!(strip_lean_comments(lean_txt).contains('\n'));
        let esc = super::scan_lean_audit_escapes(
            "x.lean",
            "axiom a : Prop\nprivate axiom b : Prop\ntheorem t : True := by sorry\n",
        );
        assert_eq!(esc.len(), 3);
        assert_eq!(
            super::parse_backticked_items("`one` `unclosed"),
            vec!["one"]
        );

        let rust_sample = "/* outer /* inner */ \n end */\n\
            let s = \"a\\\"b\nc\";\n\
            let r#type = 1;\n\
            let raw = r#\"line1\nline2\"#;\n\
            let ch = '\\x41';\n\
            let bad_ch = '\\x123456789012;\n\
            let unterm = r\"eof";
        let stripped_rs = super::strip_rust_comments_and_strings(rust_sample);
        assert!(stripped_rs.contains("r#type"));

        let cfg_sample = "# [ cfg(not( [test] )) ]\n#foo\n\
            #[cfg(test)]\n#[allow(\ndead_code)]\nmod tests;\n\
            #[cfg(test)]\nmod inline\n{\n    fn inner() { if true { } }\n}\n\
            pub struct S;\npub fn real_fn() {}\n\
            #[cfg(test)]\nmod eof_unterminated";
        let prod = super::strip_rust_cfg_test_blocks(cfg_sample);
        assert!(!prod.contains("inner"));
        assert_eq!(super::extract_rust_pub_fns(&prod), vec!["real_fn"]);
        assert!(super::contains_rust_fn_call(
            "foo_bar(1); fn foo() {} foo  (2);",
            "foo"
        ));
        assert!(!super::contains_rust_fn_call(
            "foo_bar(1); fn foo() {}",
            "foo"
        ));
        assert!(super::is_rust_test_source_path("crates/a/src/foo_tests.rs"));

        let mut kfindings = Vec::new();
        super::audit_kani_file("s.rs", "#[kani::proof]\nstruct NoFn;", &mut kfindings);
        super::audit_kani_file("s.rs", "#[kani::proof]\nfn decl();", &mut kfindings);
        super::audit_kani_file(
            "s.rs",
            "#[kani::proof]\nfn ok() { if true { assert!(true); } kani::cover!(true, \"c\"); }\n\
             #[kani::proof_for_contract(target)]\nfn bad_c() { kani::cover!(true, \"c\"); }\n",
            &mut kfindings,
        );
        assert_eq!(kfindings.len(), 1);
        Ok(())
    }

    #[test]
    fn formal_audit_binding_synced_and_quality_bite_edges() {
        let dir = temp_dir("audit-edges-1");
        let noop = DynamicExec::new(|_, _| (0, String::new(), String::new()));

        let missing_mf = run_formal_audit(&dir, &AuditOptions::default(), &noop);
        assert!(!missing_mf.passed);

        let _ = fs::create_dir_all(dir.join("formal"));
        let _ = fs::write(
            dir.join(MANIFEST_PATH),
            "[[model]]\nname = \"d\"\nbackend = \"dst\"\nspec = \"formal/d.toml\"\n",
        );
        let no_binding = run_formal_audit(&dir, &AuditOptions::default(), &noop);
        assert!(no_binding.findings.iter().any(|f| f.check == "binding"));

        let _ = fs::create_dir_all(dir.join("docs/process"));
        let _ = fs::write(dir.join("docs/process/binding.md"), "# Empty\n");
        let r1 = run_formal_audit(&dir, &AuditOptions::default(), &noop);
        assert!(r1.findings.iter().any(|f| f.check == "binding-mirrors"));
        assert!(r1.findings.iter().any(|f| f.check == "binding-synced"));

        let _ = fs::write(
            dir.join("docs/process/binding.md"),
            "## Formal verification\n- Mirrors: <paths>\n- Synced: bad-sha\n",
        );
        let r2 = run_formal_audit(&dir, &AuditOptions::default(), &noop);
        assert!(
            r2.findings
                .iter()
                .any(|f| f.message.contains("placeholder"))
        );
        assert!(
            r2.findings
                .iter()
                .any(|f| f.message.contains("invalid commit SHA"))
        );

        let _ = fs::write(
            dir.join("docs/process/binding.md"),
            "## Formal verification\n- Mirrors: none\n- Synced: `1234567`\n",
        );
        let non_anc = DynamicExec::new(|_, _| (1, String::new(), String::new()));
        let r3 = run_formal_audit(&dir, &AuditOptions::default(), &non_anc);
        assert!(r3.findings.iter().any(|f| f.check == "synced-ancestry"));
        let r_empty_mir = run_formal_audit(&dir, &AuditOptions::default(), &noop);
        assert!(r_empty_mir.passed);

        let _ = fs::write(dir.join("src_mir.rs"), "pub fn m() {}\n");
        let _ = fs::write(
            dir.join(MANIFEST_PATH),
            "[[model]]\nname = \"d\"\nbackend = \"dst\"\nspec = \"formal/d.toml\"\nmirrors = [\"src_mir.rs\"]\n",
        );
        let _ = fs::write(
            dir.join("docs/process/binding.md"),
            "## Formal verification\n- Mirrors: `src_mir.rs`\n- Synced: `1234567`\n",
        );
        let log_err = DynamicExec::new(|_, args| {
            if args.first() == Some(&"log") {
                (1, String::new(), String::from("bad range"))
            } else {
                (0, String::new(), String::new())
            }
        });
        assert!(!run_formal_audit(&dir, &AuditOptions::default(), &log_err).passed);

        let drifted_log = DynamicExec::new(|_, args| match args.first().copied() {
            Some("log") => (0, String::from("aaaa111\n"), String::new()),
            _ => (0, String::new(), String::new()),
        });
        let r_drift = run_formal_audit(&dir, &AuditOptions::default(), &drifted_log);
        assert!(!r_drift.passed);
        assert!(r_drift.findings.iter().any(|f| f.check == "synced-drift"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn formal_audit_aeneas_kani_and_missing_bites_edges() {
        let dir = temp_dir("audit-edges-2a");
        let noop = StubExec {
            code: 0,
            stdout: String::new(),
        };
        let _ = fs::create_dir_all(dir.join("docs/process"));
        let _ = fs::create_dir_all(dir.join("src"));
        let _ = fs::write(dir.join("src/k0.rs"), "pub fn k0() {}\n");
        let mf_nocrate = dir.join("nocrate.toml");
        let _ = fs::write(
            &mf_nocrate,
            "[[aeneas_model]]\nname = \"a0\"\naeneas_source = \"src/k0.rs\"\n",
        );
        let r_nocrate = run_formal_audit(
            &dir,
            &AuditOptions {
                manifest: Some(mf_nocrate),
                paths: Vec::new(),
            },
            &noop,
        );
        assert!(!r_nocrate.passed);

        let ext_kani = temp_dir("audit-ext-kani");
        let ext_rs = ext_kani.join("ext.rs");
        let _ = fs::write(&ext_rs, "#[kani::proof]\nfn ext_bad() {}\n");
        let ext_rep = run_formal_audit(
            &dir,
            &AuditOptions {
                manifest: None,
                paths: vec![ext_rs, PathBuf::from("symbolic/README.md")],
            },
            &noop,
        );
        assert!(!ext_rep.passed);
        let _ = fs::remove_dir_all(&ext_kani);

        let mf_path = dir.join("custom-manifest.toml");
        let _ = fs::write(
            &mf_path,
            "[[tla_model]]\nname = \"m_missing\"\nspec = \"formal/No.tla\"\nmirrors = [\"missing_mir.rs\"]\n\
             [[aeneas_model]]\nname = \"a_miss\"\naeneas_source = \"src/no_such.rs\"\n",
        );
        let r_no_formal_dir = run_formal_audit(
            &dir,
            &AuditOptions {
                manifest: Some(mf_path),
                paths: Vec::new(),
            },
            &noop,
        );
        let has_req = r_no_formal_dir
            .findings
            .iter()
            .any(|f| f.message.contains("missing required"));
        assert!(has_req);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn formal_audit_tla_lean_and_model_bite_negative_edges() {
        let dir = temp_dir("audit-edges-2b");
        let noop = DynamicExec::new(|_, _| (0, String::new(), String::new()));
        let _ = fs::create_dir_all(dir.join("docs/process"));
        let _ = fs::create_dir_all(dir.join("quality/bites.d"));
        let _ = fs::create_dir_all(dir.join("crates/a/src/sub"));
        let _ = fs::create_dir_all(dir.join("symbolic/src"));
        let _ = fs::create_dir_all(dir.join("formal"));
        let _ = fs::write(dir.join("quality/bites.toml"), "not = [");
        let _ = fs::write(dir.join("quality/bites.d/non_utf8.toml"), [0xff]);
        let _ = fs::write(dir.join("quality/bites.d/non_tbl.toml"), "bite = [1]\n");
        let _ = fs::write(dir.join("crates/a/src/bad.rs"), [0xff]);
        let _ = fs::write(dir.join("crates/a/src/empty_k.rs"), "const X: i32 = 1;\n");
        let _ = fs::write(
            dir.join("crates/a/src/real_k.rs"),
            "pub fn k1() { let _ = k2(); }\n",
        );
        let _ = fs::write(dir.join("crates/a/src/real_k2.rs"), "pub fn k2() {}\n");
        let _ = fs::write(dir.join("crates/a/src/sub/mod.rs"), "pub fn sub() {}\n");
        let _ = fs::write(
            dir.join("symbolic/src/existing.rs"),
            "#[kani::proof]\nfn ok() { assert!(true); kani::cover!(true, \"c\"); }\n",
        );
        let _ = fs::write(
            dir.join("docs/process/binding.md"),
            "## Formal verification\n- Mirrors: `extra_only_in_binding.rs`\n- Synced: `1234567`\n",
        );
        let _ = fs::write(dir.join(MODEL_BITES_PATH), "not = [");
        let _ = fs::write(
            dir.join("formal/M.tla"),
            "---- MODULE M ----\nInit == x = 0\nAct == x' = 1\nNext ==\n  \\/ Act\n\nInv == x <= 1\n====\n",
        );
        let _ = fs::write(
            dir.join("formal/L.lean"),
            "axiom bad : Prop\ntheorem t : True := by sorry\n",
        );
        let _ = fs::write(dir.join("formal/M2.cfg"), "SPECIFICATION Spec\n");
        let _ = fs::write(
            dir.join(MANIFEST_PATH),
            "[[tla_model]]\nname = \"m\"\nspec = \"formal/M.tla\"\nconfig = \"formal/Missing.cfg\"\n\
             planted_fault_spec = \"formal/Fault.tla\"\n\
             mode = \"bogus\"\nmin_states = 0\nrequired_actions = [\"MissingAct\"]\n\
             hazard_reachability = [\"MissingHaz\"]\ndriver_cmd = \"drv\"\ncode_bites = [\"unknown_cb\"]\n\
             [[tla_model]]\nname = \"m_nodrv\"\nspec = \"formal/M.tla\"\nconfig = \"formal/M2.cfg\"\n\
             [[lean_proof]]\nname = \"l1\"\nspec = \"formal/Missing.lean\"\n\
             aeneas_source = \"crates/a/src/missing_k.rs\"\naeneas_output = \"formal/Other.lean\"\n\
             [[lean_proof]]\nname = \"l2\"\nspec = \"formal/L.lean\"\n\
             aeneas_source = \"crates/a/src/empty_k.rs\"\n\
             theorems = [\"t\"]\nwitness_theorems = [\"bad_name\", \"not_in_thms_witness\"]\n\
             [[aeneas_model]]\nname = \"a1\"\naeneas_source = \"crates/a/src/real_k.rs\"\n\
             [[aeneas_model]]\nname = \"a2\"\naeneas_source = \"crates/a/src/real_k2.rs\"\n\
             [[kani_model]]\nname = \"k_ok\"\nspec = \"symbolic/src/existing.rs\"\n\
             [[kani_model]]\nname = \"k_miss\"\nspec = \"symbolic/src/no_such.rs\"\n",
        );
        assert!(!run_formal_audit(&dir, &AuditOptions::default(), &noop).passed);

        let _ = fs::write(
            dir.join(MODEL_BITES_PATH),
            "[[bite]]\nspec = \"formal/M.tla\"\nfind = \"not-there\"\nreplace = \"y\"\nexpect_violation = \"FAIL\"\n",
        );
        let r_bad_bite = run_formal_audit(&dir, &AuditOptions::default(), &noop);
        let has_anc = r_bad_bite
            .findings
            .iter()
            .any(|f| f.message.contains("anchor missing"));
        let has_exp = r_bad_bite
            .findings
            .iter()
            .any(|f| f.message.contains("concrete expect_violation"));
        assert!(has_anc && has_exp);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn four_wall_tla_hazard_and_bite_failures_are_covered() -> Result<(), Box<dyn std::error::Error>>
    {
        let dir = temp_dir("tla-neg-1");
        let _ = fs::create_dir_all(dir.join("formal"));
        let base_tla = "---- MODULE T ----\nInit == x = 0\nA == x' = 1\nNext == A\nInv == x <= 1\nHaz == x = 1\n====\n";
        let _ = fs::write(
            dir.join("formal/NoEnd.tla"),
            "Init == x = 0\nNext == x' = 0\n",
        );
        let _ = fs::write(dir.join("formal/T.tla"), base_tla);

        let ok_prover = DynamicExec::new(|_, _| {
            (
                0,
                String::from("Reachable states: 4\nMax depth: 2\n"),
                String::new(),
            )
        });

        let _ = fs::write(
            dir.join(MANIFEST_PATH),
            "[meta]\ntla_bin = \"ftla\"\n[[tla_model]]\nname = \"t\"\nspec = \"formal/NoEnd.tla\"\nhazard_reachability = [\"Haz\"]\n",
        );
        assert!(run_formal_check(&dir, &opts(&dir, None, None, true, false), &ok_prover).is_err());

        let _ = fs::write(
            dir.join(MANIFEST_PATH),
            "[meta]\ntla_bin = \"ftla\"\n[[tla_model]]\nname = \"t\"\nspec = \"formal/T.tla\"\nhazard_reachability = [\"Haz\"]\n",
        );
        let unreach = run_formal_check(&dir, &opts(&dir, None, None, true, false), &ok_prover)?;
        assert!(!unreach.passed);

        let _ = fs::write(dir.join("formal/T.cfg"), "SPECIFICATION Spec\n");
        let _ = fs::write(
            dir.join(MANIFEST_PATH),
            "[meta]\ntla_bin = \"ftla\"\n[[tla_model]]\nname = \"t\"\nspec = \"formal/T.tla\"\nconfig = \"formal/T.cfg\"\n",
        );
        let ok_nodrv = run_formal_check(&dir, &opts(&dir, None, None, true, false), &ok_prover)?;
        assert!(ok_nodrv.passed);
        let fail_base = DynamicExec::new(|_, _| (1, String::from("boom"), String::new()));
        let b0 = run_formal_check(&dir, &opts(&dir, None, None, true, false), &fail_base)?;
        assert!(!b0.passed);

        let _ = fs::write(
            dir.join(MANIFEST_PATH),
            "[meta]\ntla_bin = \"ftla\"\n[[tla_model]]\nname = \"t\"\nspec = \"formal/T.tla\"\n",
        );
        let _ = fs::write(
            dir.join(MODEL_BITES_PATH),
            "[[model_bite]]\nmodel = \"t\"\nfind = \"missing_anchor\"\nreplace = \"y\"\nexpect_violation = \"Inv\"\n",
        );
        let o_ftla = opts(&dir, None, Some("ftla"), true, false);
        let b1 = run_formal_check(&dir, &o_ftla, &ok_prover)?;
        assert!(!b1.passed);

        let _ = fs::write(
            dir.join(MODEL_BITES_PATH),
            "[[model_bite]]\nmodel = \"t\"\nfind = \"x <= 1\"\nreplace = \"x < 0\"\nexpect_violation = \"FAIL\"\n",
        );
        let b2 = run_formal_check(&dir, &o_ftla, &ok_prover)?;
        assert!(!b2.passed);

        let _ = fs::write(
            dir.join(MODEL_BITES_PATH),
            "[[model_bite]]\nmodel = \"t\"\nfind = \"x <= 1\"\nreplace = \"x < 0\"\nexpect_violation = \"Inv\"\n",
        );
        let b3 = run_formal_check(&dir, &o_ftla, &ok_prover)?;
        assert!(!b3.passed);

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn four_wall_tla_trace_conformance_failures_are_covered()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_dir("tla-neg-2");
        let _ = fs::create_dir_all(dir.join("formal"));
        let _ = fs::write(
            dir.join("formal/T.tla"),
            "---- MODULE T ----\nInit == x = 0\nA == x' = 1\nNext == A\nInv == x <= 1\n====\n",
        );
        let _ = fs::write(dir.join("formal/T.cfg"), "SPECIFICATION Spec\n");
        for case in 0..9 {
            let needs_pg = case < 4;
            let neg_line = if case == 8 {
                ""
            } else {
                "negative_mutation = { find = \"target_tok\", replace = \"bad_tok\" }\n"
            };
            let _ = fs::write(
                dir.join(MANIFEST_PATH),
                format!(
                    "[meta]\ntla_bin = \"ftla\"\n[[tla_model]]\nname = \"t\"\nspec = \"formal/T.tla\"\nconfig = \"formal/T.cfg\"\n\
                     mode = \"seeded\"\nrequired_actions = [\"A\"]\ndriver_pkg = \"pkg\"\ndriver_test = \"tst\"\nneeds_pg = {needs_pg}\n{neg_line}"
                ),
            );
            let ex = DynamicExec::new(move |cmd, _| {
                if cmd.contains("nextest") {
                    if case == 0 {
                        return (1, String::new(), String::from("drv fail"));
                    }
                    for tok in cmd.split_whitespace() {
                        if let Some(v) = tok.strip_prefix("RATCHET_FORMAL_TRACE_OUT=")
                            && case >= 2
                        {
                            let body = if case >= 7 {
                                "action: A\ntarget_tok\n"
                            } else if case == 5 {
                                "action: Other\n"
                            } else {
                                "action: A\n1\n"
                            };
                            let _ = fs::write(v.trim_matches('\''), body);
                        }
                        if let Some(v) = tok.strip_prefix("RATCHET_FORMAL_TRACE_OUT_ALT=")
                            && case >= 4
                        {
                            let body = if case == 4 {
                                "action: A\n1\n"
                            } else {
                                "action: A\n2\n"
                            };
                            let _ = fs::write(v.trim_matches('\''), body);
                        }
                    }
                    return (0, String::new(), String::new());
                }
                if cmd.contains("--scenario") {
                    if case == 2 || (case == 6 && cmd.contains(".alt.scenario")) {
                        return (1, String::new(), String::from("rej"));
                    }
                    return (0, String::new(), String::new());
                }
                (
                    0,
                    String::from("Reachable states: 4\nMax depth: 2\n"),
                    String::new(),
                )
            });
            let mut c_opts = opts(&dir, None, None, true, false);
            if case == 8 {
                c_opts.seed = String::from("alpha");
            }
            let r = run_formal_check(&dir, &c_opts, &ex)?;
            assert_eq!(r.passed, case == 8, "unexpected status on case {case}");
        }
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn four_wall_tla_missing_actions_and_neg_mutation_absent_are_covered()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_dir("tla-neg-3");
        let _ = fs::create_dir_all(dir.join("formal"));
        let _ = fs::write(
            dir.join("formal/T.tla"),
            "---- MODULE T ----\nInit == x = 0\nA == x' = 1\nNext == A\nInv == x <= 1\n====\n",
        );
        let _ = fs::write(dir.join("formal/T.cfg"), "SPECIFICATION Spec\n");
        let _ = fs::write(
            dir.join(MANIFEST_PATH),
            "[meta]\ntla_bin = \"ftla\"\n[[tla_model]]\nname = \"t\"\nspec = \"formal/T.tla\"\nconfig = \"formal/T.cfg\"\n\
             required_actions = [\"A\"]\ndriver_cmd = \"emit\"\n",
        );
        let miss_act_ex = DynamicExec::new(|cmd, _| {
            if cmd.contains("emit") {
                for tok in cmd.split_whitespace() {
                    if let Some(v) = tok.strip_prefix("RATCHET_FORMAL_TRACE_OUT=") {
                        let _ = fs::write(v.trim_matches('\''), "action: Other\n");
                    }
                }
                return (0, String::new(), String::new());
            }
            (
                0,
                String::from("Reachable states: 4\nMax depth: 2\n"),
                String::new(),
            )
        });
        let r_act = run_formal_check(&dir, &opts(&dir, None, None, true, false), &miss_act_ex)?;
        assert!(!r_act.passed);

        let _ = fs::write(
            dir.join(MANIFEST_PATH),
            "[meta]\ntla_bin = \"ftla\"\n[[tla_model]]\nname = \"t\"\nspec = \"formal/T.tla\"\nconfig = \"formal/T.cfg\"\n\
             driver_cmd = \"emit\"\nnegative_mutation = { find = \"missing_tok\", replace = \"bad\" }\n",
        );
        let miss_neg_ex = DynamicExec::new(|cmd, _| {
            if cmd.contains("emit") {
                for tok in cmd.split_whitespace() {
                    if let Some(v) = tok.strip_prefix("RATCHET_FORMAL_TRACE_OUT=") {
                        let _ = fs::write(v.trim_matches('\''), "action: A\n");
                    }
                }
                return (0, String::new(), String::new());
            }
            (
                0,
                String::from("Reachable states: 4\nMax depth: 2\n"),
                String::new(),
            )
        });
        let r_neg = run_formal_check(&dir, &opts(&dir, None, None, true, false), &miss_neg_ex)?;
        assert!(!r_neg.passed);
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn four_wall_lean_aeneas_kani_and_target_dst_edges() -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_dir("wall-edges-1");
        let _ = fs::create_dir_all(dir.join("formal/lean"));
        let _ = fs::create_dir_all(dir.join("symbolic/src"));
        let _ = fs::write(dir.join("formal/lean/NoThm.lean"), "def x : Nat := 1\n");
        let _ = fs::write(
            dir.join("formal/lean/Thm.lean"),
            "theorem t1 : 1 = 1 := rfl\n",
        );
        let _ = fs::write(dir.join("formal/p.proof"), "theorem p : 1 = 1 := rfl\n");
        let _ = fs::write(
            dir.join("symbolic/src/lib.rs"),
            "#[kani::proof]\nfn k() { assert!(true); kani::cover!(true, \"c\"); }\n",
        );
        let _ = fs::write(
            dir.join("formal/target_dst.toml"),
            "command = \"sim\"\nseeds = 2\nreach_sites = [\"always:boot\"]\n",
        );
        let _ = fs::write(
            dir.join("formal/target_dst_str.toml"),
            "cmd = \"sim\"\nseeds = \"1..2\"\n",
        );
        let _ = fs::write(dir.join("formal/target_dst_def.toml"), "cmd = \"sim\"\n");
        let _ = fs::write(
            dir.join(MANIFEST_PATH),
            "[meta]\ncharon_toolchain = \"nightly-custom\"\n\
             [[aeneas_model]]\nname = \"a_nosrc\"\nspec = \"formal/lean/Thm.lean\"\n\
             [[aeneas_model]]\nname = \"a_fail\"\naeneas_source = \"k.rs\"\naeneas_output = \"formal/lean/NoThm.lean\"\n\
             [[aeneas_model]]\nname = \"a_drift\"\naeneas_source = \"k.rs\"\naeneas_output = \"formal/lean/NoThm.lean\"\nprover_cmd = \"gen-drift\"\n\
             [[aeneas_model]]\nname = \"a_lean\"\naeneas_source = \"k.rs\"\naeneas_output = \"formal/lean/Thm.lean\"\nsources = [\"formal/lean/Thm.lean\"]\nprover_cmd = \"gen-match\"\n\
             [[lean_proof]]\nname = \"l_aeneas_fail\"\nspec = \"formal/lean/Thm.lean\"\naeneas_source = \"k.rs\"\naeneas_output = \"formal/lean/Thm.lean\"\n\
             [[lean_proof]]\nname = \"l_nothm\"\nspec = \"formal/lean/NoThm.lean\"\n\
             [[lean_proof]]\nname = \"l_proof_diff\"\nspec = \"formal/p.proof\"\ndifferential_cmd = \"fail-diff\"\n\
             [[lean_proof]]\nname = \"l_pkg_diff\"\nspec = \"formal/lean/Thm.lean\"\ndifferential_pkg = \"p\"\ndifferential_test = \"t\"\n\
             [[kani_model]]\nname = \"k_fail\"\nspec = \"symbolic/src/lib.rs\"\nsources = [\"symbolic/src/lib.rs\"]\n\
             [[model]]\nname = \"d1\"\nbackend = \"dst\"\nspec = \"formal/target_dst.toml\"\n\
             [[model]]\nname = \"d2\"\nbackend = \"dst\"\nspec = \"formal/target_dst_str.toml\"\n\
             [[model]]\nname = \"d3\"\nbackend = \"dst\"\nspec = \"formal/target_dst_def.toml\"\n",
        );
        let ex = DynamicExec::new(|cmd, _| {
            if cmd.contains("nextest") {
                return (1, String::new(), String::from("nextest diff failed"));
            }
            if cmd.contains("gen-drift") {
                return (0, String::new(), String::new());
            }
            if cmd.contains("gen-match") {
                for tok in cmd.split([';', ' ']) {
                    if let Some(v) = tok.strip_prefix("RATCHET_AENEAS_OUT_FILE=") {
                        let _ = fs::write(v.trim_matches('\''), "theorem t1 : 1 = 1 := rfl\n");
                    }
                }
                return (0, String::new(), String::new());
            }
            if cmd.contains("_AxiomCheck.lean") {
                return (
                    0,
                    String::from(
                        "noise\n'unclosed\n't1' : Nat\n't1' does not depend on any axioms\n",
                    ),
                    String::new(),
                );
            }
            if cmd.contains("lean") && !cmd.contains("RUSTUP_TOOLCHAIN") {
                return (0, String::new(), String::new());
            }
            if cmd.contains("sim") {
                return (0, String::from("RATCHET_REACH:boot:true\n"), String::new());
            }
            (1, String::new(), String::from("failed"))
        });
        let rep = run_formal_check(&dir, &opts(&dir, None, None, true, false), &ex)?;
        assert!(!rep.passed);
        assert!(rep.results.iter().any(|r| r.name == "a_lean" && r.passed));
        assert!(rep.results.iter().any(|r| r.name == "d1" && r.passed));
        let o_ext = opts(&dir, Some("d2"), Some("ext-dst"), true, false);
        let dst_ext = run_formal_check(&dir, &o_ext, &ex)?;
        assert!(!dst_ext.passed);
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn lean_axiom_failures_and_model_bite_prove_bite_edges()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_dir("wall-edges-2");
        let _ = fs::create_dir_all(dir.join("formal/lean"));
        let _ = fs::write(
            dir.join("formal/lean/Thm.lean"),
            "theorem t1 : 1 = 1 := rfl\n",
        );
        let _ = fs::write(
            dir.join(MANIFEST_PATH),
            "[[lean_proof]]\nname = \"l_pkg_diff\"\nspec = \"formal/lean/Thm.lean\"\ndifferential_pkg = \"p\"\ndifferential_test = \"t\"\n\
             [[aeneas_model]]\nname = \"a_def\"\naeneas_source = \"k.rs\"\naeneas_output = \"formal/lean/Thm.lean\"\n",
        );
        let ax_fail_ex = DynamicExec::new(|cmd, _| {
            if cmd.contains("_AxiomCheck.lean") || cmd.contains("RUSTUP_TOOLCHAIN") {
                (1, String::new(), String::from("ax err"))
            } else {
                (0, String::new(), String::new())
            }
        });
        let o_def = opts(&dir, Some("a_def"), None, true, false);
        let r_def = run_formal_check(&dir, &o_def, &ax_fail_ex)?;
        assert!(!r_def.passed);
        let o_lean = opts(&dir, Some("l_pkg_diff"), Some("custom-lean"), true, false);
        let r1 = run_formal_check(&dir, &o_lean, &ax_fail_ex)?;
        assert!(!r1.passed);
        let ax_miss_ex = DynamicExec::new(|_, _| (0, String::new(), String::new()));
        let r2 = run_formal_check(&dir, &o_lean, &ax_miss_ex)?;
        assert!(!r2.passed);
        let comp_fail_ex = DynamicExec::new(|_, _| (1, String::new(), String::from("compile err")));
        let r3 = run_formal_check(&dir, &o_lean, &comp_fail_ex)?;
        assert!(!r3.passed);

        let _ = fs::write(
            dir.join("formal/B.tla"),
            "Init == x = 0\nA == x' = 0\nNext == A\nInv == x = 0\n",
        );
        let _ = fs::write(
            dir.join(MANIFEST_PATH),
            "[[model]]\nname = \"b\"\nbackend = \"tla\"\nspec = \"formal/B.tla\"\n",
        );
        let _ = fs::write(
            dir.join(MODEL_BITES_PATH),
            "[[model_bite]]\nmodel = \"b\"\nfind = \"x' = 0\"\nreplace = \"x' = 1\"\nexpect_violation = \"Inv\"\n",
        );
        let b_ok = run_formal_check(&dir, &opts(&dir, None, None, true, true), &ax_miss_ex)?;
        assert!(b_ok.passed);
        let _ = fs::write(
            dir.join(MODEL_BITES_PATH),
            "[[model_bite]]\nmodel = \"b\"\nfind = \"missing\"\nreplace = \"x\"\nexpect_violation = \"Inv\"\n",
        );
        let b_miss = run_formal_check(&dir, &opts(&dir, None, None, true, true), &ax_miss_ex)?;
        assert!(!b_miss.passed);
        let _ = fs::write(
            dir.join(MODEL_BITES_PATH),
            "[[model_bite]]\nmodel = \"b\"\nreplace = { find = \"x' = 0\", replace = \"x' = 1\" }\nexpect_violation = \"WrongInv\"\n",
        );
        let b_wrong = run_formal_check(&dir, &opts(&dir, None, None, true, true), &ax_miss_ex)?;
        assert!(!b_wrong.passed);

        let _ = fs::write(
            dir.join("formal/dst_fail.toml"),
            "command = \"dst-fail\"\nseeds = \"1\"\n",
        );
        let _ = fs::write(
            dir.join(MANIFEST_PATH),
            "[[model]]\nname = \"dst_fail\"\nbackend = \"dst\"\nspec = \"formal/dst_fail.toml\"\n",
        );
        let o_dst = opts(&dir, Some("dst_fail"), None, true, false);
        let dst_fail = run_formal_check(&dir, &o_dst, &comp_fail_ex)?;
        assert!(!dst_fail.passed);

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn fix1_lean_multiline_axioms_and_malformed_lists_fail_closed() {
        let allowed: std::collections::BTreeSet<String> =
            ["Classical.choice", "propext", "Quot.sound"]
                .into_iter()
                .map(str::to_owned)
                .collect();
        let expected = vec![String::from("LongNamespace.t")];

        let wrapped_evil = "'LongNamespace.t' depends on axioms: [Classical.choice,\n custom_evil_axiom_one,\n custom_evil_axiom_two]\n";
        let err = super::parse_lean_axiom_output(wrapped_evil, &expected, &allowed);
        assert!(matches!(err, Err((UnknownReason::ForbiddenAxiom, _))));

        let wrapped_ok =
            "'LongNamespace.t' depends on axioms: [Classical.choice,\n propext,\n Quot.sound]\n";
        assert!(super::parse_lean_axiom_output(wrapped_ok, &expected, &allowed).is_ok());

        let unclosed_eof = "'LongNamespace.t' depends on axioms: [Classical.choice,\n propext\n";
        assert!(matches!(
            super::parse_lean_axiom_output(unclosed_eof, &expected, &allowed),
            Err((UnknownReason::ForbiddenAxiom, _))
        ));

        let unclosed_next = "'LongNamespace.t' depends on axioms: [Classical.choice,\n'Other.t' does not depend on any axioms\n";
        assert!(matches!(
            super::parse_lean_axiom_output(unclosed_next, &expected, &allowed),
            Err((UnknownReason::ForbiddenAxiom, _))
        ));

        let no_bracket = "'LongNamespace.t' depends on axioms: Classical.choice\n";
        assert!(matches!(
            super::parse_lean_axiom_output(no_bracket, &expected, &allowed),
            Err((UnknownReason::ForbiddenAxiom, _))
        ));

        let trailing_single = "'LongNamespace.t' depends on axioms: [propext] extra\n";
        assert!(matches!(
            super::parse_lean_axiom_output(trailing_single, &expected, &allowed),
            Err((UnknownReason::ForbiddenAxiom, _))
        ));

        let trailing_multi = "'LongNamespace.t' depends on axioms: [propext,\n Quot.sound] extra\n";
        assert!(matches!(
            super::parse_lean_axiom_output(trailing_multi, &expected, &allowed),
            Err((UnknownReason::ForbiddenAxiom, _))
        ));
    }

    #[test]
    fn fix2_kani_two_line_covers_summary_and_zero_harnesses_fail_closed()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_dir("kani-068-covers");
        let _ = fs::create_dir_all(dir.join("formal"));
        let _ = fs::create_dir_all(dir.join("symbolic/src"));
        let _ = fs::write(
            dir.join("symbolic/src/lib.rs"),
            "#[kani::proof]\nfn verify_foo() { assert!(true); kani::cover!(true, \"ok\"); }\n",
        );
        let _ = fs::write(
            dir.join(MANIFEST_PATH),
            "[[kani_model]]\nname = \"k\"\nspec = \"symbolic/src/lib.rs\"\n",
        );

        let fail_cases: [(&str, UnknownReason); 5] = [
            (
                "Checking harness verify_foo...\nRESULTS:\nCheck 5: verify_foo.cover.1\n  - Status: UNSATISFIED\nSUMMARY:\n ** 0 of 1 cover properties satisfied\nVERIFICATION:- SUCCESSFUL\n",
                UnknownReason::IncompleteSpace,
            ),
            (
                "Check 5: verify_foo.cover.1\n - Status: UNREACHABLE\n",
                UnknownReason::IncompleteSpace,
            ),
            (
                "SUMMARY:\n ** 0 of 1 cover properties satisfied\nVERIFICATION:- SUCCESSFUL\n",
                UnknownReason::IncompleteSpace,
            ),
            ("", UnknownReason::NoTrials),
            (
                "SUMMARY:\n ** 0 of 0 cover properties satisfied\nVERIFICATION:- SUCCESSFUL\n",
                UnknownReason::EmptyProperties,
            ),
        ];
        for (stdout, expected_reason) in fail_cases {
            let ex = StubExec {
                code: 0,
                stdout: stdout.to_owned(),
            };
            let rep = run_formal_check(&dir, &opts(&dir, None, None, true, false), &ex)?;
            assert!(!rep.passed, "expected failure for stdout={stdout:?}");
            assert!(matches!(
                rep.results[0].verdict,
                ProofVerdict::Unknown { reason, .. } if reason == expected_reason
            ));
        }

        let valid = StubExec {
            code: 0,
            stdout: String::from(
                "Checking harness verify_foo...\nRESULTS:\n\
                 Check 1: verify_foo.assertion.1\n  - Status: SUCCESS\n\n\
                 Check 2: verify_foo.cover.1\n  - Description: \"ok\"\n  - Status: SATISFIED\n\
                 SUMMARY:\n ** 1 of 1 cover properties satisfied\n\
                 VERIFICATION:- SUCCESSFUL\n",
            ),
        };
        let r_ok = run_formal_check(&dir, &opts(&dir, None, None, true, false), &valid)?;
        assert!(r_ok.passed);
        assert_eq!(r_ok.results[0].states_explored, 1);

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn fix3_cache_key_tracks_manifest_model_and_prover_fields()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_dir("cache-key-fields");
        let _ = fs::create_dir_all(dir.join("formal"));
        let manifest_path = dir.join(MANIFEST_PATH);
        let _ = fs::write(&manifest_path, "version = 1\n");
        let fake_bin = dir.join("fake-tla");
        let _ = fs::write(&fake_bin, "v1");

        let mut meta = super::FormalMeta {
            tla_bin: fake_bin.to_string_lossy().into_owned(),
            ..super::FormalMeta::default()
        };
        let mf_raw =
            "[[tla_model]]\nname = \"m\"\nspec = \"formal/M.tla\"\nmode = \"exhaustive\"\n";
        let mut model = parse_manifest(mf_raw)?.models.remove(0);

        let k_base =
            super::compute_cache_key(&dir, &manifest_path, &meta, &model, "", false, false, "1");

        model.theorems.push(String::from("thm_a"));
        let k_thm =
            super::compute_cache_key(&dir, &manifest_path, &meta, &model, "", false, false, "1");
        assert_ne!(k_base, k_thm);

        model.hazard_reachability.push(String::from("Haz"));
        let k_haz =
            super::compute_cache_key(&dir, &manifest_path, &meta, &model, "", false, false, "1");
        assert_ne!(k_thm, k_haz);

        model.required_actions.push(String::from("Act"));
        let k_act =
            super::compute_cache_key(&dir, &manifest_path, &meta, &model, "", false, false, "1");
        assert_ne!(k_haz, k_act);

        model.negative_mutation = Some(super::TextMutation {
            find: String::from("a"),
            replace: String::from("b"),
        });
        let k_neg =
            super::compute_cache_key(&dir, &manifest_path, &meta, &model, "", false, false, "1");
        assert_ne!(k_act, k_neg);

        model.mode = String::from("seeded");
        let k_mode =
            super::compute_cache_key(&dir, &manifest_path, &meta, &model, "", false, false, "1");
        assert_ne!(k_neg, k_mode);

        meta.tla_rs_version = String::from("v0.99.0");
        let k_meta =
            super::compute_cache_key(&dir, &manifest_path, &meta, &model, "", false, false, "1");
        assert_ne!(k_mode, k_meta);

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn fix4_and_fix5_lean_char_lit_axiom_binding_scope_and_kani_utf8() {
        let lean_char_bypass = "def q : Char := '\"'\n\
            def sq : Char := '\\''\n\
            def bs : Char := '\\\\'\n\
            def hx : Char := '\\x22'\n\
            def hu : Char := '\\u0022'\n\
            def bad_hx := '\\x'\n\
            def prime' := 1\n\
            def empty := ''\n\
            def nl := '\\\n'\n\
            def bad_q := 'ab\n\
            theorem sneaky : True := by sorry\n";
        let stripped = strip_lean_comments(lean_char_bypass);
        assert!(stripped.contains("sorry"), "stripped={stripped}");
        let char_findings = super::scan_lean_audit_escapes("c.lean", lean_char_bypass);
        assert!(char_findings.iter().any(|(_, m)| m.contains("sorry")));

        let axiom_variants = "noncomputable axiom a1 : Prop\n\
            @[simp] axiom a2 : Prop\n\
            private  axiom a3 : Prop\n\
            axiom\ta4 : Prop\n\
            axiom\n  a5 : Prop\n";
        let ax_findings = super::scan_lean_audit_escapes("ax.lean", axiom_variants);
        assert_eq!(ax_findings.len(), 5, "ax_findings={ax_findings:?}");

        let dir = temp_dir("binding-section-scope");
        let _ = fs::create_dir_all(dir.join("docs/process"));
        let _ = fs::write(
            dir.join("docs/process/binding.md"),
            "# Binding\n\n\
             ## Intro\n\
             - Mirrors: `fake_before.rs`\n\
             - Synced: `0000000`\n\n\
             ## Formal verification\n\
             ```markdown\n\
             - Mirrors: `fenced_backtick.rs`\n\
             - Synced: `1111111`\n\
             ```\n\
             ~~~markdown\n\
             - Mirrors: `fenced_tilde.rs`\n\
             - Synced: `2222222`\n\
             ~~~\n\
             - Mirrors: `real.rs`\n\
             - Synced: `abcdef1`\n\
             - Synced: `9999999`\n\n\
             ## Documents\n\
             - Mirrors: `spoof_after.rs`\n\
             - Synced: `8888888`\n\n\
             # Appendix\n\
             - Mirrors: `spoof_h1.rs`\n",
        );
        let mut bfindings = Vec::new();
        let (mirrors, synced) = super::parse_binding_formal_meta(&dir, &mut bfindings);
        assert!(bfindings.is_empty(), "bfindings={bfindings:?}");
        assert_eq!(mirrors.len(), 1);
        assert!(mirrors.contains("real.rs"));
        assert_eq!(synced.as_deref(), Some("abcdef1"));
        let _ = fs::remove_dir_all(&dir);

        let mut kani_utf8_findings = Vec::new();
        super::audit_kani_file(
            "utf8.rs",
            "#[kani::proof]\nfn unclosed_utf8() { let _x = 1; €",
            &mut kani_utf8_findings,
        );
        assert_eq!(kani_utf8_findings.len(), 2);

        let resolved_rel = super::resolve_formal_root(Path::new("."));
        assert!(resolved_rel.is_absolute());
    }

    #[test]
    fn fix7_tla_stderr_warning_does_not_false_match_expect_violation()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_dir("tla-warning-exact");
        let _ = fs::create_dir_all(dir.join("formal"));
        let _ = fs::write(
            dir.join("formal/M.tla"),
            "---- MODULE M ----\nInit == x = 0\nNext == x' = x + 1\nBoundedCount == x <= 1\nHaz == x = 1\n====\n",
        );
        let _ = fs::write(
            dir.join("formal/M.cfg"),
            "INIT Init\nNEXT Next\nINVARIANT BoundedCount\n",
        );
        let _ = fs::write(
            dir.join(MANIFEST_PATH),
            "[meta]\ntla_bin = \"ftla\"\n[[tla_model]]\nname = \"m\"\nspec = \"formal/M.tla\"\nconfig = \"formal/M.cfg\"\nhazard_reachability = [\"Haz\"]\n",
        );
        let _ = fs::write(
            dir.join(MODEL_BITES_PATH),
            "[[model_bite]]\nmodel = \"m\"\nfind = \"x <= 1\"\nreplace = \"x < 0\"\nexpect_violation = \"TypeOK\"\n",
        );

        let tla_with_warning = DynamicExec::new(|cmd, _| {
            for part in cmd.split('\'') {
                if part.ends_with("M.tla")
                    && let Ok(body) = fs::read_to_string(part)
                {
                    if body.contains("NotHaz") {
                        return (
                            1,
                            String::from("Invariant 0 (NotHaz) violated!\n"),
                            String::from(
                                "Warning: No invariants matched. Name one with an Inv or TypeOK prefix.\n",
                            ),
                        );
                    }
                    if body.contains("x < 0") {
                        return (
                            1,
                            String::from("Invariant 0 (BoundedCount) violated!\n"),
                            String::from(
                                "Warning: No invariants matched. Name one with an Inv or TypeOK prefix.\n",
                            ),
                        );
                    }
                }
            }
            (
                0,
                String::from("Reachable states: 4\nMax depth: 2\n"),
                String::new(),
            )
        });

        let check_opts = opts(&dir, None, None, true, false);
        let r_wrong = run_formal_check(&dir, &check_opts, &tla_with_warning)?;
        assert!(!r_wrong.passed);
        assert_eq!(
            r_wrong.results[0].violated_invariant.as_deref(),
            Some("model_bite_survived")
        );

        let _ = fs::write(
            dir.join(MODEL_BITES_PATH),
            "[[model_bite]]\nmodel = \"m\"\nfind = \"x <= 1\"\nreplace = \"x < 0\"\nexpect_violation = \"BoundedCount\"\n",
        );
        let r_right = run_formal_check(&dir, &check_opts, &tla_with_warning)?;
        assert!(r_right.passed);

        let haz_warning_only = DynamicExec::new(|cmd, _| {
            for part in cmd.split('\'') {
                if part.ends_with("M.tla")
                    && let Ok(body) = fs::read_to_string(part)
                    && body.contains("NotHaz")
                {
                    return (
                        1,
                        String::from(
                            "Invariant check (non-numeric) skipped\n\
                             Invariant summary ok.\n\
                             Invariant 0 (OtherInv) violated!\n",
                        ),
                        String::from("Warning: predicate NotHaz unchecked\n"),
                    );
                }
            }
            (
                0,
                String::from("Reachable states: 4\nMax depth: 2\n"),
                String::new(),
            )
        });
        let r_haz_fail = run_formal_check(&dir, &check_opts, &haz_warning_only)?;
        assert!(!r_haz_fail.passed);

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn formal_parser_and_lexer_false_paths_are_covered() {
        assert_eq!(
            super::parse_backticked_items("`   ` `one`"),
            vec![String::from("one")]
        );

        let stripped =
            super::strip_rust_cfg_test_blocks("#[cfg(test)]  mod spaced {}\npub fn kept() {}\n");
        assert!(stripped.contains("kept"));
        assert!(!stripped.contains("spaced"));

        assert!(super::extract_violated_tla_invariants("Invariant 0 (   ) violated!\n").is_empty());
        assert!(
            super::extract_violated_tla_invariants("Invariant two words is violated!\n").is_empty()
        );

        let actions = super::observed_scenario_actions("action: !\naction: Good\n");
        assert_eq!(actions.len(), 1);
        assert!(actions.contains("Good"));

        let cover =
            super::parse_kani_cover_output("Check 1: foo.cover.1\n  - Status: UNDETERMINED\n");
        assert_eq!(cover.unsatisfied.len(), 0);
        assert_eq!(cover.check_satisfied, 0);
    }

    #[test]
    fn formal_audit_and_kani_fs_false_paths_are_covered() -> Result<(), Box<dyn std::error::Error>>
    {
        let dir = temp_dir("formal-false-paths");
        let _ = fs::create_dir_all(dir.join("quality/bites.d"));
        let _ = fs::create_dir_all(dir.join("src"));
        let _ = fs::create_dir_all(dir.join("formal"));
        let _ = fs::create_dir_all(dir.join("symbolic/src"));
        let _ = fs::create_dir_all(dir.join("docs/process"));
        let _ = fs::write(
            dir.join("docs/process/binding.md"),
            "## Formal verification\n- Mirrors: none\n- Synced: `1234567`\n",
        );
        let _ = fs::write(
            dir.join("quality/bites.d/mixed.toml"),
            "[[bite]]\nname = \"\"\ngate = \"formal\"\n\
             [[bite]]\nname = \"lint_only\"\ngate = \"lint\"\n\
             [[bite]]\nname = \"formal_ok\"\ngate = \"formal\"\n",
        );
        let mut findings = Vec::new();
        let (has_bites, bite_names) = super::load_quality_formal_bites(&dir, &mut findings);
        assert!(has_bites);
        assert_eq!(bite_names.len(), 1);
        assert!(bite_names.contains("formal_ok"));

        let _ = fs::write(dir.join("src/README.md"), "not rust\n");
        let _ = fs::write(dir.join("src/good.rs"), "pub fn ok() {}\n");
        let mut rs_files = Vec::new();
        super::walk_rs_files(&dir, &dir.join("src"), &mut rs_files);
        assert_eq!(rs_files.len(), 1);
        let unrelated_root = dir.join("other_root");
        let mut outside_files = Vec::new();
        super::walk_rs_files(&unrelated_root, &dir.join("src"), &mut outside_files);
        assert_eq!(outside_files.len(), 0);

        let bad_utf8_rs = dir.join("symbolic/src/bad_utf8.rs");
        let _ = fs::write(&bad_utf8_rs, [0xff, 0xfe]);
        let mut kani_findings = Vec::new();
        super::audit_kani_targets(&dir, &[], &[bad_utf8_rs], &mut kani_findings);
        assert_eq!(kani_findings.len(), 0);

        let _ = fs::write(
            dir.join("formal/M.tla"),
            "---- MODULE M ----\nInit == x = 0\nNext == x' = 0\nInv == x = 0\n====\n",
        );
        let _ = fs::write(
            dir.join("formal/m.toml"),
            "[init]\nx = 0\n[[action]]\nname = \"a\"\nguard = \"true\"\nupdates = [\"x = 0\"]\n[[invariant]]\nname = \"ok\"\nexpr = \"x == 0\"\n",
        );
        let _ = fs::write(
            dir.join(MANIFEST_PATH),
            "[[tla_model]]\nname = \"no_cfg\"\nspec = \"formal/M.tla\"\n\
             [[model]]\nname = \"sm_toml\"\nbackend = \"tla\"\nspec = \"formal/m.toml\"\n",
        );
        let noop = StubExec {
            code: 0,
            stdout: String::new(),
        };
        let audit_rep = run_formal_audit(&dir, &AuditOptions::default(), &noop);
        assert!(!audit_rep.passed);

        let mut empty_spec_model =
            parse_manifest("[[tla_model]]\nname = \"empty_spec\"\nspec = \"formal/M.tla\"\n")?
                .models
                .remove(0);
        empty_spec_model.spec.clear();
        let mut decl_findings = Vec::new();
        let (decl_files, _) = super::collect_declared_files_and_mirrors(
            &dir,
            &[empty_spec_model],
            false,
            &std::collections::BTreeSet::new(),
            &mut decl_findings,
        );
        assert!(decl_files.is_empty());

        let _ = fs::write(
            dir.join("symbolic/src/lib.rs"),
            "#[kani::proof]\nfn verify_ok() { assert!(true); kani::cover!(true, \"ok\"); }\n",
        );
        let _ = fs::write(
            dir.join(MANIFEST_PATH),
            "[[kani_model]]\nname = \"k_miss_src\"\nspec = \"symbolic/src/lib.rs\"\nsources = [\"symbolic/src/missing.rs\"]\n",
        );
        let kani_ok = StubExec {
            code: 0,
            stdout: String::from(
                "Check 1: verify_ok.cover.1\n  - Status: SATISFIED\n\
                 SUMMARY:\n ** 1 of 1 cover properties satisfied\n\
                 VERIFICATION:- SUCCESSFUL\n",
            ),
        };
        let kani_rep = run_formal_check(&dir, &opts(&dir, None, None, true, false), &kani_ok)?;
        assert!(kani_rep.passed);

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }
}
