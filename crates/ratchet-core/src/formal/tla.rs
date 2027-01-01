#[allow(clippy::wildcard_imports)]
use super::*;
use crate::crypto::sha256_hex;
use crate::git::git_dirs;
use crate::json::{JsonValue, parse_json};
use crate::runner::{CommandExecutor, CommandOutput};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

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
pub(super) struct CacheRecord {
    pub(super) name: String,
    pub(super) backend: String,
    pub(super) passed: bool,
    pub(super) verdict: ProofVerdict,
    pub(super) states_explored: usize,
    pub(super) max_depth: usize,
    pub(super) violated_invariant: Option<String>,
    pub(super) detail: String,
}

#[must_use]
pub fn resolve_formal_cache_path(root: &Path) -> PathBuf {
    if let Some(dirs) = git_dirs(root) {
        dirs.common_dir.join(COMMON_CACHE_REL)
    } else {
        root.join(CACHE_PATH)
    }
}

pub(super) fn load_cache(root: &Path) -> BTreeMap<String, CacheRecord> {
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

pub(super) fn save_cache(
    root: &Path,
    entries: &BTreeMap<String, CacheRecord>,
) -> Result<(), FormalError> {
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

pub(super) fn collect_transitive_formal_inputs(root: &Path, model: &ModelEntry) -> Vec<String> {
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
pub(super) fn compute_cache_key(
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

pub(super) fn parse_prover_states_and_depth(output: &str) -> (Option<usize>, Option<usize>) {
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

pub(super) fn is_tla_extension(spec_path: &str) -> bool {
    Path::new(spec_path)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("tla"))
}

pub(super) fn is_lean_extension(spec_path: &str) -> bool {
    Path::new(spec_path)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("lean"))
}

pub(super) fn shell_quote(raw: &str) -> String {
    format!("'{}'", raw.replace('\'', "'\\''"))
}

pub(super) fn unique_formal_temp_dir(label: &str) -> Result<PathBuf, FormalError> {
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

pub(super) fn first_env_var(keys: &[&str]) -> String {
    for key in keys {
        if let Ok(val) = std::env::var(key)
            && !val.trim().is_empty()
        {
            return val;
        }
    }
    String::new()
}

pub(super) fn cache_roots_from(custom: &str) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if !custom.is_empty() {
        roots.push(PathBuf::from(custom));
    }
    roots.push(std::env::temp_dir());
    roots.push(PathBuf::from("/tmp"));
    roots
}

pub(super) fn resolve_formal_env_with(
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

pub(super) fn resolve_formal_env_into(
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

pub(super) fn cache_roots() -> Vec<PathBuf> {
    cache_roots_from(&resolve_formal_env(
        &["RATCHET_FORMAL_CACHE_DIR", "RATCHET_TIER2_CACHE_DIR"],
        "MORPHEUS_TIER2_CACHE_DIR",
    ))
}

pub(super) fn resolve_tla_binary(meta: &FormalMeta) -> Result<String, FormalError> {
    let env_override = resolve_formal_env(&["RATCHET_TLA_BIN"], "MORPHEUS_TLA_BIN");
    resolve_tla_binary_in(meta, &env_override, &cache_roots())
}

pub(super) fn resolve_tla_binary_in(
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

pub(super) fn resolve_lean_binary(meta: &FormalMeta) -> String {
    let env_override = resolve_formal_env(&["RATCHET_LEAN_BIN"], "MORPHEUS_LEAN_BIN");
    resolve_lean_binary_in(meta, &env_override, &cache_roots())
}

pub(super) fn resolve_lean_binary_in(
    meta: &FormalMeta,
    env_override: &str,
    roots: &[PathBuf],
) -> String {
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

pub(super) fn resolve_charon_and_aeneas(meta: &FormalMeta) -> (String, String) {
    let env_charon = first_env_var(&["RATCHET_CHARON_BIN"]);
    let env_aeneas = first_env_var(&["RATCHET_AENEAS_BIN"]);
    resolve_charon_and_aeneas_in(meta, &env_charon, &env_aeneas, &cache_roots())
}

pub(super) fn resolve_charon_and_aeneas_in(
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

pub(super) fn evaluate_external_prover(
    root: &Path,
    model: &ModelEntry,
    prover_cmd: &str,
    allow_bounded: bool,
    executor: &dyn CommandExecutor,
) -> BfsOutcome {
    let out = executor.run_shell(prover_cmd, root);
    prover_output_to_outcome(&model.name, model, &out, allow_bounded)
}

pub(super) fn prover_output_to_outcome(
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

pub(super) fn extract_violated_tla_invariants(output: &str) -> BTreeSet<String> {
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

pub(super) fn unknown_outcome(reason: UnknownReason, inv_tag: &str, detail: String) -> BfsOutcome {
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

pub(super) fn observed_scenario_actions(trace_text: &str) -> BTreeSet<String> {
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
pub(super) fn build_tla_driver_shell_with(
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
pub(super) fn evaluate_full_tla_workflow(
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
