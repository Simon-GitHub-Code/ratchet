#[allow(clippy::wildcard_imports)]
use super::*;
use crate::json::{JsonValue, parse_json};
use crate::toml::parse_toml;
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeHead {
    pub base: String,
    pub head: String,
    pub tree: String,
    pub head_tree: String,
}

pub(super) fn resolve_merge_head(
    root: &Path,
    tree: String,
    parents: &[&str],
    pr_head: Option<&str>,
) -> Result<MergeHead, String> {
    if parents.len() == 1
        && is_hex_commit(parents[0])
        && let Some(pr_sha) = pr_head
    {
        if !is_hex_commit(pr_sha) {
            return Err(String::from("invalid --head commit"));
        }
        return Ok(MergeHead {
            base: parents[0].to_owned(),
            head: pr_sha.to_owned(),
            tree: tree.clone(),
            head_tree: tree,
        });
    }
    if parents.len() != 2 || !parents.iter().all(|s| is_hex_commit(s)) {
        return Err(String::from("HEAD does not have exactly 2 parents"));
    }
    let head_tree_spec = format!("{}^{{tree}}", parents[1]);
    let Some(head_tree) = run_git(root, &["rev-parse", "--verify", &head_tree_spec]) else {
        return Err(String::from("HEAD tree could not be read from git"));
    };
    Ok(MergeHead {
        base: parents[0].to_owned(),
        head: parents[1].to_owned(),
        tree,
        head_tree,
    })
}

/// # Errors
/// Returns an error description if HEAD is not a valid merge/squash commit.
pub fn read_merge_head(root: &Path, pr_head: Option<&str>) -> Result<MergeHead, String> {
    let Some(raw) = run_git(root, &["show", "-s", "--format=%T%n%P", "HEAD"]) else {
        return Err(String::from("HEAD could not be read from git"));
    };
    let mut lines = raw.lines();
    let tree = lines.next().unwrap_or_default().trim().to_owned();
    let parents: Vec<&str> = lines
        .next()
        .unwrap_or_default()
        .split_whitespace()
        .collect();
    resolve_merge_head(root, tree, &parents, pr_head)
}

pub(super) fn append_kv_output(path: Option<&Path>, key: &str, value: &str) {
    let Some(path) = path else {
        return;
    };
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{key}={value}");
    }
}

pub fn record_already_proven(root: &Path, out: &Path, pr_head: Option<&str>) {
    let Ok(head) = read_merge_head(root, pr_head) else {
        return;
    };
    let payload = JsonValue::Object(vec![
        (String::from("schema"), JsonValue::U64(PROVEN_SCHEMA)),
        (String::from("base"), JsonValue::Str(head.base)),
        (String::from("head"), JsonValue::Str(head.head)),
        (String::from("tree"), JsonValue::Str(head.tree)),
    ]);
    let _ = atomic_write(out, &format!("{}\n", payload.to_json()));
}

#[derive(Debug, Clone)]
pub struct AlreadyProvenSelectOptions {
    pub root: PathBuf,
    pub repository: String,
    pub base_branch: String,
    pub attempt: String,
    pub max_age: f64,
    pub now: Option<String>,
    pub head: Option<String>,
    pub output: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct AlreadyProvenJudgeOptions {
    pub root: PathBuf,
    pub repository: String,
    pub attempt: String,
    pub run_path: PathBuf,
    pub proven_path: PathBuf,
    pub timings_dir: PathBuf,
    pub head: Option<String>,
    pub max_age: f64,
    pub now: Option<String>,
    pub output: Option<PathBuf>,
}

pub(super) fn preflight_proven(
    root: &Path,
    attempt: &str,
    now_raw: Option<&str>,
    max_age: f64,
    pr_head: Option<&str>,
) -> Result<(MergeHead, i64), String> {
    let trimmed = attempt.trim();
    if trimmed.is_empty()
        || !trimmed.bytes().all(|b| b.is_ascii_digit())
        || trimmed.parse::<u64>().ok() != Some(1)
    {
        return Err(String::from("attempt is not 1"));
    }
    let now_micros = match now_raw {
        None => now_epoch_micros(),
        Some(raw) => {
            parse_iso_instant_micros(raw).ok_or_else(|| String::from("invalid --now timestamp"))?
        }
    };
    if !max_age.is_finite() || max_age < 0.0 {
        return Err(String::from("invalid --max-age"));
    }
    let head = read_merge_head(root, pr_head)?;
    if head.tree != head.head_tree {
        return Err(String::from("HEAD tree differs from PR head tree"));
    }
    Ok((head, now_micros))
}

fn run_timestamp_micros(run: &JsonValue) -> Option<(i64, i64)> {
    let created = run
        .get("created_at")
        .and_then(JsonValue::as_str)
        .and_then(parse_iso_instant_micros)?;
    match run.get("run_started_at") {
        None | Some(JsonValue::Null) => Some((created, created)),
        Some(other) => {
            let started = other.as_str().and_then(parse_iso_instant_micros)?;
            Some((created.min(started), created))
        }
    }
}

fn within_age_window(ts_micros: i64, now_micros: i64, max_age: f64) -> bool {
    #[allow(clippy::cast_precision_loss)]
    let age_secs = (now_micros - ts_micros) as f64 / 1_000_000.0;
    (-FUTURE_SKEW_SECS..=max_age).contains(&age_secs)
}

pub(super) fn run_matches_common(run: &JsonValue, repository: &str, head_sha: &str) -> Option<u64> {
    let run_id = run.get("id").and_then(JsonValue::as_u64)?;
    let ok = run_id > 0
        && json_at(run, &["repository", "full_name"]).and_then(JsonValue::as_str)
            == Some(repository)
        && run.get("path").and_then(JsonValue::as_str) == Some(CI_WORKFLOW_PATH)
        && run.get("event").and_then(JsonValue::as_str) == Some("pull_request")
        && run.get("status").and_then(JsonValue::as_str) == Some("completed")
        && run.get("conclusion").and_then(JsonValue::as_str) == Some("success")
        && run.get("head_sha").and_then(JsonValue::as_str) == Some(head_sha);
    ok.then_some(run_id)
}

pub(super) fn run_matches_branch(run: &JsonValue, base_branch: &str) -> bool {
    match run.get("pull_requests") {
        None | Some(JsonValue::Null) => true,
        Some(JsonValue::Array(prs)) if prs.is_empty() => true,
        Some(JsonValue::Array(prs)) => prs.iter().any(|pr| {
            json_at(pr, &["base", "ref"]).and_then(JsonValue::as_str) == Some(base_branch)
        }),
        Some(_) => false,
    }
}

#[must_use]
pub fn select_already_proven(opts: &AlreadyProvenSelectOptions, runs_text: Option<&str>) -> String {
    let res: Result<u64, String> = (|| {
        let (head, now_micros) = preflight_proven(
            &opts.root,
            &opts.attempt,
            opts.now.as_deref(),
            opts.max_age,
            opts.head.as_deref(),
        )?;
        let raw = runs_text.ok_or_else(|| String::from("runs input could not be read"))?;
        let parsed = parse_json(raw).map_err(|_| String::from("malformed JSON"))?;
        let runs = parsed
            .get("workflow_runs")
            .and_then(JsonValue::as_array)
            .ok_or_else(|| String::from("workflow_runs is not a list"))?;
        let mut best: Option<(i64, u64)> = None;
        for item in runs {
            if item.as_object().is_none() {
                continue;
            }
            let Some(run_id) = run_matches_common(item, &opts.repository, &head.head) else {
                continue;
            };
            if !run_matches_branch(item, &opts.base_branch) {
                continue;
            }
            let Some((ts, created)) = run_timestamp_micros(item) else {
                continue;
            };
            if !within_age_window(ts, now_micros, opts.max_age) {
                continue;
            }
            let key = (created, run_id);
            if best.is_none_or(|b| key > b) {
                best = Some(key);
            }
        }
        best.map(|(_, id)| id)
            .ok_or_else(|| String::from("no qualifying pull_request run found"))
    })();
    match res {
        Ok(id) => {
            append_kv_output(opts.output.as_deref(), "run_id", &id.to_string());
            format!("already_proven: candidate {id}")
        }
        Err(reason) => {
            append_kv_output(opts.output.as_deref(), "run_id", "");
            format!("already_proven: run: {reason}")
        }
    }
}

pub(super) fn parse_jsonl_strict(path: &Path) -> Result<Vec<JsonValue>, String> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("timing.jsonl");
    let raw = fs::read_to_string(path).map_err(|_| format!("could not read {name}"))?;
    let lines: Vec<&str> = raw.lines().collect();
    if lines.is_empty() {
        return Err(format!("empty timing file {name}"));
    }
    let mut records = Vec::with_capacity(lines.len());
    for line in lines {
        if line.trim().is_empty() {
            return Err(format!("blank line in {name}"));
        }
        let item = parse_json(line).map_err(|_| format!("corrupt JSON line in {name}"))?;
        if item.as_object().is_none() {
            return Err(format!("non-object record in {name}"));
        }
        records.push(item);
    }
    Ok(records)
}

pub(super) fn collect_jsonl_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_jsonl_files(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("jsonl") {
            out.push(path);
        }
    }
}

fn validate_single_proven_record(
    rec: &JsonValue,
    thresholds_text: &str,
    unshared: &BTreeSet<String>,
    in_ci: bool,
    counts: &mut BTreeMap<String, usize>,
) -> Result<(), String> {
    if let Some(over_val) = rec.get("over")
        && over_val != &JsonValue::Bool(false)
    {
        return Err(String::from("timing record has over != false"));
    }
    if let Some(st) = rec.get("status")
        && !matches!(st.as_str(), Some("green" | "unbounded"))
    {
        return Err(format!("timing record has status {}", st.to_json()));
    }
    if let Some(ex) = rec.get("exit")
        && ex.as_i64() != Some(0)
    {
        return Err(format!("timing record has exit {}", ex.to_json()));
    }
    if rec.get("kind").is_some() {
        return Ok(());
    }
    let Some(key) = rec
        .get("key")
        .and_then(JsonValue::as_str)
        .filter(|k| !k.is_empty())
    else {
        return Err(String::from("budget record missing key"));
    };
    let Some(secs) = rec
        .get("seconds")
        .and_then(JsonValue::as_f64)
        .filter(|s| s.is_finite() && *s >= 0.0)
    else {
        return Err(format!("budget record {key} has invalid seconds"));
    };
    if rec.get("exit").is_none() {
        return Err(format!("budget record {key} missing exit"));
    }
    let tier = if key == "tier0" || unshared.contains(key) {
        None
    } else {
        Some("tier1")
    };
    let (ceiling, _) = held_ceiling(thresholds_text, key, tier, in_ci);
    if let Some(c) = ceiling
        && secs > c
    {
        return Err(format!(
            "{key} took {}s over ceiling {}s",
            format_compact_f64(secs),
            format_compact_f64(c)
        ));
    }
    *counts.entry(key.to_owned()).or_insert(0) += 1;
    Ok(())
}

pub(super) fn validate_timings_for_proven(
    timings_dir: &Path,
    thresholds_text: &str,
    tier0_gates: &BTreeSet<String>,
    run_id: &str,
) -> Result<BTreeMap<String, usize>, String> {
    if !timings_dir.is_dir() {
        return Err(String::from("timings directory missing"));
    }
    let mut files = Vec::new();
    collect_jsonl_files(timings_dir, &mut files);
    files.sort();
    if files.is_empty() {
        return Err(String::from("no timing jsonl files found"));
    }
    let in_ci = is_ci();
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for path in files {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("timing.jsonl");
        let records = parse_jsonl_strict(&path)?;
        let has_run = records.iter().any(|r| r.get("run").is_some());
        let selected: Vec<&JsonValue> = if has_run {
            let matched: Vec<&JsonValue> = records
                .iter()
                .filter(|r| r.get("run").and_then(JsonValue::as_str) == Some(run_id))
                .collect();
            if matched.is_empty() {
                return Err(format!("no timing record for run {run_id} in {name}"));
            }
            matched
        } else {
            records.iter().collect()
        };
        let mut unshared: BTreeSet<String> = tier0_gates.clone();
        let has_tier0 = selected.iter().any(|r| {
            r.get("kind").is_none() && r.get("key").and_then(JsonValue::as_str) == Some("tier0")
        });
        for rec in &selected {
            if rec.get("kind").and_then(JsonValue::as_str) == Some(GROUP_KIND)
                && let Some(job) = rec.get("job").and_then(JsonValue::as_str)
            {
                unshared.insert(job.to_owned());
            }
            if has_tier0
                && rec.get("kind").and_then(JsonValue::as_str) == Some("tier")
                && let Some(gates) = rec.get("gates").and_then(JsonValue::as_array)
            {
                unshared.extend(
                    gates
                        .iter()
                        .filter_map(JsonValue::as_str)
                        .map(str::to_owned),
                );
            }
        }
        for rec in &selected {
            validate_single_proven_record(rec, thresholds_text, &unshared, in_ci, &mut counts)?;
        }
    }
    Ok(counts)
}

fn verify_run_and_proven_files(
    opts: &AlreadyProvenJudgeOptions,
    head: &MergeHead,
    now_micros: i64,
) -> Result<u64, String> {
    let run_raw = fs::read_to_string(&opts.run_path)
        .map_err(|_| String::from("run file could not be read"))?;
    let run_obj = parse_json(&run_raw).map_err(|_| String::from("malformed JSON"))?;
    if run_obj.as_object().is_none() {
        return Err(String::from("run JSON is not an object"));
    }
    let Some(run_id) = run_matches_common(&run_obj, &opts.repository, &head.head) else {
        return Err(String::from(
            "run does not match repository, workflow, event, status, conclusion, or head",
        ));
    };
    let (ts, _) = run_timestamp_micros(&run_obj)
        .ok_or_else(|| String::from("run timestamp is outside allowed age window"))?;
    if !within_age_window(ts, now_micros, opts.max_age) {
        return Err(String::from("run timestamp is outside allowed age window"));
    }
    let proven_raw = fs::read_to_string(&opts.proven_path)
        .map_err(|_| String::from("proven file could not be read"))?;
    let proven_obj = parse_json(&proven_raw).map_err(|_| String::from("malformed JSON"))?;
    if proven_obj.as_object().is_none() {
        return Err(String::from("proven JSON is not an object"));
    }
    if proven_obj.get("schema").and_then(JsonValue::as_u64) != Some(PROVEN_SCHEMA)
        || proven_obj.get("base").and_then(JsonValue::as_str) != Some(head.base.as_str())
        || proven_obj.get("head").and_then(JsonValue::as_str) != Some(head.head.as_str())
        || proven_obj.get("tree").and_then(JsonValue::as_str) != Some(head.tree.as_str())
    {
        return Err(String::from(
            "proven.json does not match HEAD base, head, and tree",
        ));
    }
    if proven_obj.get("lane").and_then(JsonValue::as_str) == Some("pages") {
        return Err(String::from("PR ran in pages lane"));
    }
    Ok(run_id)
}

#[must_use]
pub fn judge_already_proven(opts: &AlreadyProvenJudgeOptions) -> String {
    let res: Result<(u64, MergeHead), String> = (|| {
        let (head, now_micros) = preflight_proven(
            &opts.root,
            &opts.attempt,
            opts.now.as_deref(),
            opts.max_age,
            opts.head.as_deref(),
        )?;
        let run_id = verify_run_and_proven_files(opts, &head, now_micros)?;
        let thresholds_path = opts.root.join(THRESHOLDS_PATH);
        let thresholds_text = if thresholds_path.is_file() {
            let text = fs::read_to_string(&thresholds_path)
                .map_err(|_| String::from("thresholds.toml could not be read"))?;
            parse_toml(&text).map_err(|_| String::from("thresholds.toml is invalid"))?;
            text
        } else {
            String::new()
        };
        let mut expected: BTreeMap<String, usize> = BTreeMap::new();
        let mut tier0_gates: BTreeSet<String> = BTreeSet::new();
        let justfile_path = opts.root.join("justfile");
        if justfile_path.is_file() {
            let jf = fs::read_to_string(&justfile_path).unwrap_or_default();
            for g in justfile_ordered(&jf, "tier0_gates").unwrap_or_default() {
                tier0_gates.insert(g);
            }
            if let Ok(shape) = shape_ci_jobs(&opts.root, false) {
                for job in &shape.short {
                    expected.insert(job.clone(), 1);
                    tier0_gates.insert(job.clone());
                }
                for entry in &shape.matrix {
                    expected.insert(entry.gate.clone(), entry.shards);
                }
            }
        }
        let counts = validate_timings_for_proven(
            &opts.timings_dir,
            &thresholds_text,
            &tier0_gates,
            &run_id.to_string(),
        )?;
        if counts.get("tier0").copied().unwrap_or(0) < 1 {
            return Err(String::from("missing passing tier0 timing record"));
        }
        for (job, need) in expected {
            if counts.get(&job).copied().unwrap_or(0) < need {
                return Err(format!("missing passing timing record for {job}"));
            }
        }
        Ok((run_id, head))
    })();
    match res {
        Ok((run_id, head)) => {
            append_kv_output(opts.output.as_deref(), "skip", "true");
            let tree12: String = head.tree.chars().take(12).collect();
            let base12: String = head.base.chars().take(12).collect();
            format!(
                "already_proven: skip: PR run {run_id} already settled tree {tree12} against base {base12}"
            )
        }
        Err(reason) => {
            append_kv_output(opts.output.as_deref(), "skip", "false");
            format!("already_proven: run: {reason}")
        }
    }
}

// ============================================================================
// 5. CACHE RESTORE (`ratchet ci cache-restore`)
// ============================================================================

#[derive(Debug, Clone)]
pub struct CacheRestoreOptions {
    pub root: PathBuf,
    pub report: Option<PathBuf>,
    pub hit: Option<String>,
    pub paths: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheRestoreOutcome {
    pub bytes: u64,
    pub line: String,
}

pub(super) fn path_bytes(path: &Path) -> u64 {
    let Ok(meta) = path.symlink_metadata() else {
        return 0;
    };
    if meta.is_file() {
        return meta.len();
    }
    if !meta.is_dir() {
        return 0;
    }
    let mut total: u64 = 0;
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            match p.symlink_metadata() {
                Ok(m) if m.is_file() => total = total.saturating_add(m.len()),
                Ok(m) if m.is_dir() => stack.push(p),
                _ => {}
            }
        }
    }
    total
}

#[must_use]
pub fn measure_cache_paths(root: &Path, patterns: &[String]) -> u64 {
    let mut seen: BTreeSet<PathBuf> = BTreeSet::new();
    let mut total: u64 = 0;
    for raw in patterns {
        for matched in expand_glob_paths(root, raw) {
            if seen.insert(matched.clone()) {
                total = total.saturating_add(path_bytes(&matched));
            }
        }
    }
    total
}

pub(super) fn ci_cache_paths_from_binding(binding: &str) -> Vec<String> {
    let speed = markdown_section(binding, SPEED_SECTION);
    let bullets = markdown_bullets(&speed);
    let Some(line) = bullets.get("Cache") else {
        return Vec::new();
    };
    let lower = line.to_ascii_lowercase();
    if line.starts_with('<') || lower.starts_with("none:") {
        return Vec::new();
    }
    markdown_ticked(line)
        .into_iter()
        .filter(|span| !span.contains(' '))
        .collect()
}

#[must_use]
pub fn run_cache_restore(opts: &CacheRestoreOptions) -> CacheRestoreOutcome {
    let patterns = if opts.paths.is_empty() {
        let binding = fs::read_to_string(opts.root.join(BINDING_PATH)).unwrap_or_default();
        ci_cache_paths_from_binding(&binding)
    } else {
        opts.paths.clone()
    };
    if patterns.is_empty() {
        return CacheRestoreOutcome {
            bytes: 0,
            line: String::from("ratchet-cache: no cache paths configured"),
        };
    }
    let total = measure_cache_paths(&opts.root, &patterns);
    let joined = patterns.join(", ");
    let detail = if total == 0 {
        let why = if opts.hit.as_deref() == Some("") {
            "cold miss"
        } else {
            "nothing restored"
        };
        format!("{joined}: {why}")
    } else {
        joined
    };
    let line = format!("ratchet-cache: restored {total} bytes ({detail})");
    if let Some(ref rep) = opts.report {
        let mut fields = vec![
            (
                String::from("kind"),
                JsonValue::Str(String::from("cache-restore")),
            ),
            (String::from("bytes"), JsonValue::U64(total)),
            (
                String::from("paths"),
                JsonValue::Array(patterns.into_iter().map(JsonValue::Str).collect()),
            ),
        ];
        fields.extend(run_stamp(&opts.root, None));
        match opts.hit.as_deref() {
            Some("true") => fields.push((String::from("hit"), JsonValue::Bool(true))),
            Some("false") => fields.push((String::from("hit"), JsonValue::Bool(false))),
            Some("") => fields.push((String::from("miss"), JsonValue::Bool(true))),
            _ => {}
        }
        let _ = append_jsonl(&opts.root.join(rep), &JsonValue::Object(fields));
    }
    CacheRestoreOutcome { bytes: total, line }
}

// ============================================================================
// 6. SHARED REPORT (`ratchet ci report`)
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedReportSpec {
    pub name: String,
    pub producer: String,
    pub paths: Vec<String>,
    pub inputs: Vec<String>,
    pub readers: Vec<String>,
    pub judge: String,
}

pub(super) fn recipe_of_command(cmd: &str) -> Option<String> {
    let rest = cmd.strip_prefix("just ")?;
    let first = rest.split_whitespace().next()?;
    is_valid_ident(first).then(|| first.to_owned())
}

fn resolve_report_row_inputs(
    row: &[String],
    name: &str,
    scope_bullets: &BTreeMap<String, String>,
) -> Vec<String> {
    let from_col = row
        .get(5)
        .map(|cell| markdown_ticked(cell))
        .unwrap_or_default();
    if !from_col.is_empty() {
        return from_col;
    }
    scope_bullets
        .get(&format!("Scope ({name})"))
        .or_else(|| scope_bullets.get(&format!("Inputs ({name})")))
        .map(|v| markdown_ticked(v))
        .unwrap_or_default()
}

/// # Errors
/// Returns a list of binding problems if the shared reports table is missing or invalid.
pub fn parse_shared_reports(binding: Option<&str>) -> Result<Vec<SharedReportSpec>, Vec<String>> {
    let Some(doc) = binding else {
        return Err(vec![format!("has no '{SHARED_REPORTS_SECTION}' section")]);
    };
    if !markdown_has_section(doc, SHARED_REPORTS_SECTION) {
        return Err(vec![format!("has no '{SHARED_REPORTS_SECTION}' section")]);
    }
    let section = markdown_section(doc, SHARED_REPORTS_SECTION);
    let scope_bullets = markdown_bullets(&section);
    let expected_header: Vec<String> = REPORT_COLUMNS.iter().map(|s| (*s).to_owned()).collect();
    let mut expected_with_inputs = expected_header.clone();
    expected_with_inputs.push(String::from("Inputs"));
    let Some(table) = markdown_tables(&section)
        .into_iter()
        .find(|t| t.header == expected_header || t.header == expected_with_inputs)
    else {
        return Err(vec![format!(
            "'{SHARED_REPORTS_SECTION}' lacks its table with the columns {}",
            REPORT_COLUMNS.join(" | ")
        )]);
    };
    let mut problems = Vec::new();
    let mut reports = Vec::new();
    for row in &table.rows {
        let name = row[0].trim().trim_matches('`');
        if row.iter().any(|c| c.trim().starts_with('<')) {
            problems.push(String::from(
                "the shared reports table still has the template's placeholder row",
            ));
            continue;
        }
        if name.to_ascii_lowercase().starts_with("none:") {
            if name.get(5..).unwrap_or("").trim().len() < REPORT_MIN_REASON {
                problems.push(String::from(
                    "a shared reports row says none with no reason: say why",
                ));
            }
            continue;
        }
        let commands = markdown_ticked(&row[1]);
        let files = markdown_ticked(&row[2]);
        let listed = markdown_ticked(&row[3]);
        let valid_name = name.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
        if !valid_name
            || commands.len() != 1
            || recipe_of_command(&commands[0]).is_none()
            || files.is_empty()
            || listed.is_empty()
            || !listed.iter().all(|r| recipe_of_command(r).is_some())
        {
            problems.push(format!(
                "the shared reports row '{name}' needs a name, one `just <recipe>` producer, backticked paths and backticked `just <recipe>` readers"
            ));
            continue;
        }
        let judges = markdown_ticked(&row[4]);
        if judges.len() != 1 || !listed.contains(&judges[0]) {
            problems.push(format!(
                "the shared reports row '{name}' needs exactly one judge in `Judged by`, and it is one of the row's readers"
            ));
            continue;
        }
        if listed.len() < REPORT_MIN_READERS {
            problems.push(format!(
                "the shared reports row '{name}' has fewer than two readers, so it is not shared: say `none: <reason>` in its Report cell"
            ));
            continue;
        }
        reports.push(SharedReportSpec {
            name: name.to_owned(),
            producer: commands[0].clone(),
            paths: files,
            inputs: resolve_report_row_inputs(row, name, &scope_bullets),
            readers: listed,
            judge: judges[0].clone(),
        });
    }
    let unique: BTreeSet<&str> = reports.iter().map(|r| r.name.as_str()).collect();
    if unique.len() != reports.len() {
        problems.push(String::from("two shared reports rows have one name"));
    }
    if problems.is_empty() {
        Ok(reports)
    } else {
        Err(problems)
    }
}

#[derive(Debug, Clone)]
pub struct ReportOptions {
    pub root: PathBuf,
    pub name: String,
    pub reader: Option<String>,
    pub produce: Option<String>,
    pub path: Option<String>,
    pub reuse_tree: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportOutcome {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

const DEFAULT_LOCK_EMPTY_GRACE: Duration = Duration::from_secs(2);
static LOCK_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ExistingLockState {
    Live,
    StaleEmpty,
    StaleDeadPid,
}

#[cfg(target_os = "linux")]
pub(super) fn pid_is_alive(pid: u32) -> bool {
    pid != 0 && Path::new(&format!("/proc/{pid}")).exists()
}

#[cfg(not(target_os = "linux"))]
pub(super) fn pid_is_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_or(true, |s| s.success())
}

pub(super) fn classify_existing_lock(
    lock_path: &Path,
    now: SystemTime,
    empty_grace: Duration,
) -> ExistingLockState {
    let Ok(meta) = fs::metadata(lock_path) else {
        return ExistingLockState::Live;
    };
    let Ok(raw) = fs::read_to_string(lock_path) else {
        return ExistingLockState::Live;
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        let expired = meta
            .modified()
            .ok()
            .and_then(|m| now.duration_since(m).ok())
            .is_some_and(|age| age >= empty_grace);
        return if expired {
            ExistingLockState::StaleEmpty
        } else {
            ExistingLockState::Live
        };
    }
    if let Ok(pid) = trimmed.parse::<u32>()
        && !pid_is_alive(pid)
    {
        return ExistingLockState::StaleDeadPid;
    }
    ExistingLockState::Live
}

pub(super) fn sibling_lock_path(lock_path: &Path, suffix: &str) -> PathBuf {
    let mut raw = lock_path.as_os_str().to_os_string();
    raw.push(suffix);
    PathBuf::from(raw)
}

fn write_lock_tmp(tmp_path: &Path) -> std::io::Result<()> {
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(tmp_path)?;
    writeln!(f, "{}", std::process::id())
}

fn try_acquire_atomic(lock_path: &Path) -> std::io::Result<()> {
    let seq = LOCK_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = sibling_lock_path(lock_path, &format!(".tmp.{}.{seq}", std::process::id()));
    let res = write_lock_tmp(&tmp_path).and_then(|()| fs::hard_link(&tmp_path, lock_path));
    let _ = fs::remove_file(&tmp_path);
    res
}

fn acquire_reclaim_lock(reclaim_path: &Path, empty_grace: Duration) -> Option<FileLockGuard> {
    if OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(reclaim_path)
        .is_ok()
    {
        return Some(FileLockGuard {
            lock_path: reclaim_path.to_path_buf(),
        });
    }
    let expired = fs::metadata(reclaim_path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| SystemTime::now().duration_since(t).ok())
        .is_some_and(|age| age >= empty_grace);
    if !expired {
        return None;
    }
    let _ = fs::remove_file(reclaim_path);
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(reclaim_path)
        .ok()
        .map(|_| FileLockGuard {
            lock_path: reclaim_path.to_path_buf(),
        })
}

pub(super) fn try_reclaim_stale_lock(lock_path: &Path, empty_grace: Duration) -> bool {
    let reclaim_path = sibling_lock_path(lock_path, ".reclaim");
    let Some(_reclaim_guard) = acquire_reclaim_lock(&reclaim_path, empty_grace) else {
        return false;
    };
    let still_stale = classify_existing_lock(lock_path, SystemTime::now(), empty_grace)
        != ExistingLockState::Live;
    still_stale && fs::remove_file(lock_path).is_ok()
}

pub(super) struct FileLockGuard {
    pub(super) lock_path: PathBuf,
}

impl FileLockGuard {
    pub(super) fn acquire(lock_path: PathBuf, timeout: Duration) -> Result<(Self, f64), String> {
        Self::acquire_with_stale_grace(lock_path, timeout, DEFAULT_LOCK_EMPTY_GRACE)
    }

    pub(super) fn acquire_with_stale_grace(
        lock_path: PathBuf,
        timeout: Duration,
        empty_grace: Duration,
    ) -> Result<(Self, f64), String> {
        let started = Instant::now();
        loop {
            match try_acquire_atomic(&lock_path) {
                Ok(()) => {
                    return Ok((Self { lock_path }, started.elapsed().as_secs_f64()));
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    let state = classify_existing_lock(&lock_path, SystemTime::now(), empty_grace);
                    if state != ExistingLockState::Live
                        && try_reclaim_stale_lock(&lock_path, empty_grace)
                    {
                        continue;
                    }
                    if started.elapsed() >= timeout {
                        return Err(format!(
                            "timed out waiting for lock {}",
                            lock_path.display()
                        ));
                    }
                    thread::sleep(Duration::from_millis(25));
                }
                Err(e) => {
                    return Err(format!("cannot create lock {}: {e}", lock_path.display()));
                }
            }
        }
    }
}

impl Drop for FileLockGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.lock_path);
    }
}

fn read_held_report(record_path: &Path) -> Option<(String, String, i32)> {
    let raw = fs::read_to_string(record_path).ok()?;
    let val = parse_json(&raw).ok()?;
    let run = val.get("run")?.as_str()?.to_owned();
    let content = val.get("content")?.as_str()?.to_owned();
    let status = i32::try_from(val.get("status")?.as_i64()?).ok()?;
    Some((run, content, status))
}

pub(super) fn resolve_report_spec(
    opts: &ReportOptions,
) -> Result<(SharedReportSpec, String), ReportOutcome> {
    if let Some(ref prod_cmd) = opts.produce {
        let paths = opts.path.clone().into_iter().collect::<Vec<_>>();
        let reader_name = opts
            .reader
            .clone()
            .unwrap_or_else(|| String::from("direct"));
        return Ok((
            SharedReportSpec {
                name: opts.name.clone(),
                producer: prod_cmd.clone(),
                paths,
                inputs: Vec::new(),
                readers: vec![format!("just {reader_name}")],
                judge: format!("just {reader_name}"),
            },
            reader_name,
        ));
    }
    let binding = fs::read_to_string(opts.root.join(BINDING_PATH)).ok();
    let reports = parse_shared_reports(binding.as_deref()).map_err(|problems| ReportOutcome {
        exit_code: 1,
        stdout: String::new(),
        stderr: format!("report: {BINDING_PATH}: {}\n", problems.join("; ")),
    })?;
    let Some(found) = reports.into_iter().find(|r| r.name == opts.name) else {
        return Err(ReportOutcome {
            exit_code: 1,
            stdout: String::new(),
            stderr: format!(
                "report: '{SHARED_REPORTS_SECTION}' names no report '{}'\n",
                opts.name
            ),
        });
    };
    let reader = opts
        .reader
        .clone()
        .unwrap_or_else(|| recipe_of_command(&found.judge).unwrap_or_default());
    let reader_recipes: Vec<String> = found
        .readers
        .iter()
        .filter_map(|r| recipe_of_command(r))
        .collect();
    if opts.reader.is_some() && !reader_recipes.contains(&reader) {
        return Err(ReportOutcome {
            exit_code: 2,
            stdout: String::new(),
            stderr: format!(
                "report {}: '{reader}' is not one of its readers in '{SHARED_REPORTS_SECTION}'\n",
                found.name
            ),
        });
    }
    if let Some(ref p) = opts.path
        && !found.paths.contains(p)
    {
        return Err(ReportOutcome {
            exit_code: 2,
            stdout: String::new(),
            stderr: format!(
                "report {}: '{p}' is not a path the {} row of {SHARED_REPORTS_SECTION} in {BINDING_PATH} lists\n",
                found.name, found.name
            ),
        });
    }
    Ok((found, reader))
}

pub(super) fn obtain_shared_report(
    opts: &ReportOptions,
    spec: &SharedReportSpec,
    scope_paths: &[String],
    (record_path, log_path): (&Path, &Path),
    run_id: &str,
    reuse_disabled: bool,
    stderr: &mut String,
) -> i32 {
    let effective_scope: &[String] = if scope_paths.is_empty() {
        &spec.inputs
    } else {
        scope_paths
    };
    let content = tree_id_scoped(&opts.root, effective_scope, &spec.paths, false);
    let stored = read_held_report(record_path);
    if !run_id.is_empty()
        && let Some((ref s_run, ref s_content, s_status)) = stored
        && s_run == run_id
        && s_content == &content
    {
        return s_status;
    }
    if opts.reuse_tree
        && !reuse_disabled
        && let Some((_, ref s_content, 0)) = stored
        && s_content == &content
        && spec.paths.iter().all(|p| opts.root.join(p).exists())
    {
        return 0;
    }
    if !run_id.is_empty()
        && let Some((ref s_run, _, _)) = stored
        && s_run == run_id
    {
        let _ = writeln!(
            stderr,
            "report {}: produced again, because the tree's content changed since this run produced it",
            spec.name
        );
    }
    let _ = fs::remove_file(record_path);
    let words = shell_split(&spec.producer);
    let run_status = if let Some((prog, args)) = words.split_first() {
        match Command::new(prog)
            .args(args)
            .current_dir(&opts.root)
            .output()
        {
            Ok(out) => {
                let mut combined = out.stdout;
                combined.extend_from_slice(&out.stderr);
                let _ = fs::write(log_path, &combined);
                out.status.code().unwrap_or(1)
            }
            Err(e) => {
                let _ = fs::write(log_path, format!("failed to execute {prog}: {e}\n"));
                127
            }
        }
    } else {
        let _ = fs::write(log_path, "empty producer command\n");
        1
    };
    let payload = JsonValue::Object(vec![
        (String::from("run"), JsonValue::Str(run_id.to_owned())),
        (String::from("content"), JsonValue::Str(content.clone())),
        (
            String::from("status"),
            JsonValue::I64(i64::from(run_status)),
        ),
    ]);
    let _ = atomic_write(record_path, &payload.to_json());
    if !run_id.is_empty() {
        let producer_name =
            recipe_of_command(&spec.producer).unwrap_or_else(|| spec.producer.clone());
        let mut fields = vec![
            (
                String::from("kind"),
                JsonValue::Str(String::from("report-producer")),
            ),
            (String::from("report"), JsonValue::Str(spec.name.clone())),
            (String::from("producer"), JsonValue::Str(producer_name)),
        ];
        fields.extend(run_stamp(&opts.root, Some(&content)));
        let _ = append_jsonl(&opts.root.join(TIMING_PATH), &JsonValue::Object(fields));
    }
    run_status
}

pub(super) const DEFAULT_REPORT_LOCK_TIMEOUT_SECS: u64 = 900;

#[must_use]
pub fn run_shared_report(opts: &ReportOptions) -> ReportOutcome {
    run_shared_report_scoped(opts, &[])
}

#[must_use]
pub fn run_shared_report_scoped(opts: &ReportOptions, scope_paths: &[String]) -> ReportOutcome {
    let run_id = env::var(RUN_ENV).unwrap_or_default();
    let reuse_disabled = is_ci() || env_non_empty(BITING_ENV).is_some();
    let lock_wait = env::var(LOCK_WAIT_ENV).ok();
    run_shared_report_with_scope(
        opts,
        scope_paths,
        Duration::from_secs(DEFAULT_REPORT_LOCK_TIMEOUT_SECS),
        &run_id,
        reuse_disabled,
        lock_wait.as_deref(),
    )
}

#[cfg(test)]
pub(super) fn run_shared_report_with(
    opts: &ReportOptions,
    lock_timeout: Duration,
    run_id: &str,
    reuse_disabled: bool,
    lock_wait_log: Option<&str>,
) -> ReportOutcome {
    run_shared_report_with_scope(
        opts,
        &[],
        lock_timeout,
        run_id,
        reuse_disabled,
        lock_wait_log,
    )
}

pub(super) fn run_shared_report_with_scope(
    opts: &ReportOptions,
    scope_paths: &[String],
    lock_timeout: Duration,
    run_id: &str,
    reuse_disabled: bool,
    lock_wait_log: Option<&str>,
) -> ReportOutcome {
    let (spec, effective_reader) = match resolve_report_spec(opts) {
        Ok(pair) => pair,
        Err(early) => return early,
    };
    let wanted: Vec<String> = match &opts.path {
        Some(p) => vec![p.clone()],
        None => spec.paths.clone(),
    };
    let shard = env_non_empty_or("SHARD", "1");
    let shards = env_non_empty_or("SHARDS", "1");
    let folder = opts.root.join(STATE_DIR).join("reports");
    if let Err(err) = fs::create_dir_all(&folder) {
        return ReportOutcome {
            exit_code: 1,
            stdout: String::new(),
            stderr: format!("report {}: cannot create state dir: {err}\n", spec.name),
        };
    }
    let key = format!("{}-{shard}of{shards}", spec.name);
    let lock_path = folder.join(format!("{key}.lock"));
    let record_path = folder.join(format!("{key}.json"));
    let log_path = folder.join(format!("{key}.log"));
    let (_guard, wait_secs) = match FileLockGuard::acquire(lock_path, lock_timeout) {
        Ok(g) => g,
        Err(err) => {
            return ReportOutcome {
                exit_code: 1,
                stdout: String::new(),
                stderr: format!("report {}: {err}\n", spec.name),
            };
        }
    };
    if let Some(target) = lock_wait_log {
        let trimmed = target.trim();
        if !trimmed.is_empty()
            && let Ok(mut f) = OpenOptions::new().create(true).append(true).open(trimmed)
        {
            let _ = writeln!(f, "{:.6}", wait_secs.max(0.0));
        }
    }
    let mut stderr = String::new();
    let status = obtain_shared_report(
        opts,
        &spec,
        scope_paths,
        (&record_path, &log_path),
        run_id,
        reuse_disabled,
        &mut stderr,
    );
    if status != 0 {
        let judge = recipe_of_command(&spec.judge).unwrap_or_default();
        if effective_reader == judge
            && let Ok(log_text) = fs::read_to_string(&log_path)
        {
            stderr.push_str(&log_text);
        }
        let _ = writeln!(
            stderr,
            "report {}: `{}` exited {status}; `{judge}` judges the failure",
            spec.name, spec.producer
        );
        return ReportOutcome {
            exit_code: 1,
            stdout: String::new(),
            stderr,
        };
    }
    let missing: Vec<&String> = wanted
        .iter()
        .filter(|p| !opts.root.join(p).exists())
        .collect();
    if !missing.is_empty() {
        let joined: Vec<&str> = missing.iter().map(|s| s.as_str()).collect();
        let _ = writeln!(
            stderr,
            "report {}: `{}` wrote no {}",
            spec.name,
            spec.producer,
            joined.join(", ")
        );
        return ReportOutcome {
            exit_code: 1,
            stdout: String::new(),
            stderr,
        };
    }
    let stdout = if wanted.is_empty() {
        String::new()
    } else {
        format!("{}\n", wanted.join("\n"))
    };
    ReportOutcome {
        exit_code: 0,
        stdout,
        stderr,
    }
}

// ============================================================================
// 7. RED GATES (`ratchet ci red-gates`)
// ============================================================================
