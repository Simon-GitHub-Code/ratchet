#[allow(clippy::wildcard_imports)]
use super::*;
use crate::json::JsonValue;
use crate::toml::{TomlValue, parse_toml};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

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

pub(super) fn toml_string_list(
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

pub(super) fn toml_opt_str(
    table: &BTreeMap<String, TomlValue>,
    key: &str,
    default: &str,
) -> String {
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

pub(super) fn toml_opt_usize(
    table: &BTreeMap<String, TomlValue>,
    key: &str,
    default: usize,
) -> usize {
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
