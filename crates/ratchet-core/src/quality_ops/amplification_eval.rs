use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::crypto::sha256_hex;
use crate::json::{JsonValue, parse_json};
use crate::workspace::normalize_rel_path;

use super::json_f64;

pub const DEFAULT_MAX_QUERY_DELTA: usize = 2;
pub const DEFAULT_MAX_QUERY_RATIO: f64 = 1.5;
pub const DEFAULT_BENCH_N: usize = 1000;
pub const DEFAULT_BENCH_RUNS: usize = 3;
pub const DEFAULT_MIN_LIVENESS_SCALE: f64 = 8.5;
pub const DEFAULT_MAX_LIVENESS_SCALE: f64 = 11.5;
pub const DEFAULT_PARITY_RUNS: usize = 2;

static WORKTREE_SEQ: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug, Clone)]
pub struct QueryAmplificationOptions {
    pub trace_file: Option<PathBuf>,
    pub command: Vec<String>,
    pub max_delta: usize,
    pub max_ratio: f64,
}

impl Default for QueryAmplificationOptions {
    fn default() -> Self {
        Self {
            trace_file: None,
            command: Vec::new(),
            max_delta: DEFAULT_MAX_QUERY_DELTA,
            max_ratio: DEFAULT_MAX_QUERY_RATIO,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct QueryAmpCase {
    pub name: String,
    pub small_n: usize,
    pub small_queries: usize,
    pub large_n: usize,
    pub large_queries: usize,
    pub max_delta: Option<usize>,
    pub max_ratio: Option<f64>,
    pub source: String,
    pub line: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryAmpFinding {
    pub file: String,
    pub line: u32,
    pub case: String,
    pub detail: String,
}

#[derive(Debug, Clone)]
pub struct QueryAmplificationReport {
    pub ok: bool,
    pub cases_checked: usize,
    pub findings: Vec<QueryAmpFinding>,
}

impl QueryAmplificationReport {
    #[must_use]
    pub fn format_text(&self) -> String {
        if self.ok {
            return format!(
                "query-amplification: green ({} case(s) stayed within constant query bounds)\n",
                self.cases_checked
            );
        }
        let mut out = String::new();
        for f in &self.findings {
            let _ = writeln!(
                out,
                "query-amplification: red: {}:{}: {}: {}",
                f.file, f.line, f.case, f.detail
            );
        }
        out
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        let findings: Vec<JsonValue> = self
            .findings
            .iter()
            .map(|f| {
                JsonValue::Object(vec![
                    (String::from("file"), JsonValue::Str(f.file.clone())),
                    (String::from("line"), JsonValue::U64(u64::from(f.line))),
                    (String::from("case"), JsonValue::Str(f.case.clone())),
                    (String::from("detail"), JsonValue::Str(f.detail.clone())),
                ])
            })
            .collect();
        JsonValue::Object(vec![
            (String::from("ok"), JsonValue::Bool(self.ok)),
            (
                String::from("cases_checked"),
                JsonValue::U64(self.cases_checked as u64),
            ),
            (String::from("findings"), JsonValue::Array(findings)),
        ])
        .to_json()
    }
}

fn json_usize(v: &JsonValue, key: &str) -> Option<usize> {
    v.get(key)
        .and_then(JsonValue::as_u64)
        .and_then(|n| usize::try_from(n).ok())
}

fn json_f64_field(v: &JsonValue, key: &str) -> Option<f64> {
    v.get(key).and_then(JsonValue::as_f64)
}

fn parse_case_obj(obj: &JsonValue, source: &str, line: u32) -> Option<QueryAmpCase> {
    let name = obj.get("name").and_then(JsonValue::as_str)?.to_owned();
    let small_n = json_usize(obj, "small_n")?;
    let small_queries = json_usize(obj, "small_queries")?;
    let large_n = json_usize(obj, "large_n")?;
    let large_queries = json_usize(obj, "large_queries")?;
    Some(QueryAmpCase {
        name,
        small_n,
        small_queries,
        large_n,
        large_queries,
        max_delta: json_usize(obj, "max_delta"),
        max_ratio: json_f64_field(obj, "max_ratio"),
        source: source.to_owned(),
        line,
    })
}

fn parse_kv_query_line(line: &str) -> Option<(String, usize, usize)> {
    let rest = line.trim().strip_prefix("QUERY_COUNT ")?;
    let mut name = None;
    let mut n_val = None;
    let mut q_val = None;
    for tok in rest.split_whitespace() {
        if let Some(v) = tok.strip_prefix("name=") {
            name = Some(v.to_owned());
        } else if let Some(v) = tok.strip_prefix("n=") {
            n_val = v.parse::<usize>().ok();
        } else if let Some(v) = tok.strip_prefix("queries=") {
            q_val = v.parse::<usize>().ok();
        }
    }
    Some((name?, n_val?, q_val?))
}

#[must_use]
pub fn parse_query_amplification_cases(raw: &str, source: &str) -> Vec<QueryAmpCase> {
    let trimmed = raw.trim();
    if let Ok(doc) = parse_json(trimmed) {
        let arr = doc
            .as_array()
            .or_else(|| doc.get("cases").and_then(JsonValue::as_array));
        if let Some(items) = arr {
            let mut cases = Vec::new();
            for (idx, item) in items.iter().enumerate() {
                let line = u32::try_from(idx + 1).unwrap_or(1);
                if let Some(c) = parse_case_obj(item, source, line) {
                    cases.push(c);
                }
            }
            if !cases.is_empty() {
                return cases;
            }
        }
    }

    let mut cases = Vec::new();
    let mut grouped: BTreeMap<String, Vec<(usize, usize, u32)>> = BTreeMap::new();
    for (idx, line) in raw.lines().enumerate() {
        let line_no = u32::try_from(idx + 1).unwrap_or(u32::MAX);
        let t = line.trim();
        if let Ok(obj) = parse_json(t) {
            if let Some(c) = parse_case_obj(&obj, source, line_no) {
                cases.push(c);
            } else if let (Some(name), Some(n), Some(q)) = (
                obj.get("name").and_then(JsonValue::as_str),
                json_usize(&obj, "n"),
                json_usize(&obj, "queries"),
            ) {
                grouped
                    .entry(name.to_owned())
                    .or_default()
                    .push((n, q, line_no));
            }
        } else if let Some((name, n, q)) = parse_kv_query_line(t) {
            grouped.entry(name).or_default().push((n, q, line_no));
        }
    }

    for (name, mut samples) in grouped {
        samples.sort_by_key(|&(n, _, _)| n);
        if let (Some(&(small_n, small_q, line)), Some(&(large_n, large_q, _))) =
            (samples.first(), samples.last())
            && samples.len() >= 2
        {
            cases.push(QueryAmpCase {
                name,
                small_n,
                small_queries: small_q,
                large_n,
                large_queries: large_q,
                max_delta: None,
                max_ratio: None,
                source: source.to_owned(),
                line,
            });
        }
    }
    cases
}

#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn evaluate_query_amplification(
    root: &Path,
    opts: &QueryAmplificationOptions,
) -> QueryAmplificationReport {
    let (raw, source) = if let Some(path) = &opts.trace_file {
        let abs = if path.is_absolute() {
            path.clone()
        } else {
            root.join(path)
        };
        let label = normalize_rel_path(&path.to_string_lossy());
        match fs::read_to_string(&abs) {
            Ok(s) => (s, label),
            Err(err) => {
                return QueryAmplificationReport {
                    ok: false,
                    cases_checked: 0,
                    findings: vec![QueryAmpFinding {
                        file: label,
                        line: 1,
                        case: String::from("trace"),
                        detail: format!("cannot read trace file: {err}"),
                    }],
                };
            }
        }
    } else if !opts.command.is_empty() {
        let mut cmd = Command::new(&opts.command[0]);
        cmd.current_dir(root).args(&opts.command[1..]);
        match cmd.output() {
            Ok(out) if out.status.success() => (
                String::from_utf8_lossy(&out.stdout).into_owned(),
                opts.command[0].clone(),
            ),
            Ok(out) => {
                let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
                return QueryAmplificationReport {
                    ok: false,
                    cases_checked: 0,
                    findings: vec![QueryAmpFinding {
                        file: opts.command[0].clone(),
                        line: 1,
                        case: String::from("command"),
                        detail: format!(
                            "measurement command exited {:?}: {err}",
                            out.status.code()
                        ),
                    }],
                };
            }
            Err(err) => {
                return QueryAmplificationReport {
                    ok: false,
                    cases_checked: 0,
                    findings: vec![QueryAmpFinding {
                        file: opts.command[0].clone(),
                        line: 1,
                        case: String::from("command"),
                        detail: format!("failed to run measurement command: {err}"),
                    }],
                };
            }
        }
    } else {
        return QueryAmplificationReport {
            ok: false,
            cases_checked: 0,
            findings: vec![QueryAmpFinding {
                file: String::from("query-amplification"),
                line: 1,
                case: String::from("config"),
                detail: String::from("provide --trace <file> or -- <measurement command>"),
            }],
        };
    };

    let cases = parse_query_amplification_cases(&raw, &source);
    if cases.is_empty() {
        return QueryAmplificationReport {
            ok: false,
            cases_checked: 0,
            findings: vec![QueryAmpFinding {
                file: source,
                line: 1,
                case: String::from("parse"),
                detail: String::from("no query-amplification cases found in measurement output"),
            }],
        };
    }

    let mut findings = Vec::new();
    for case in &cases {
        if case.large_n <= case.small_n {
            findings.push(QueryAmpFinding {
                file: case.source.clone(),
                line: case.line,
                case: case.name.clone(),
                detail: format!(
                    "large_n ({}) must exceed small_n ({})",
                    case.large_n, case.small_n
                ),
            });
            continue;
        }
        if case.small_queries == 0 {
            findings.push(QueryAmpFinding {
                file: case.source.clone(),
                line: case.line,
                case: case.name.clone(),
                detail: String::from(
                    "small_queries is 0 (measurement must observe real SQL queries)",
                ),
            });
            continue;
        }
        let max_delta = case.max_delta.unwrap_or(opts.max_delta);
        let max_ratio = case.max_ratio.unwrap_or(opts.max_ratio);
        let delta = case.large_queries.saturating_sub(case.small_queries);
        let ratio = case.large_queries as f64 / case.small_queries as f64;
        if delta > max_delta || !(max_ratio.is_finite() && ratio.is_finite() && ratio <= max_ratio)
        {
            findings.push(QueryAmpFinding {
                file: case.source.clone(),
                line: case.line,
                case: case.name.clone(),
                detail: format!(
                    "amplified queries from Q({})={} to Q({})={} (delta=+{delta}, ratio={ratio:.2}x; ceiling max_delta={max_delta}, max_ratio={max_ratio:.2}x)",
                    case.small_n, case.small_queries, case.large_n, case.large_queries
                ),
            });
        }
    }

    QueryAmplificationReport {
        ok: findings.is_empty(),
        cases_checked: cases.len(),
        findings,
    }
}

#[derive(Debug, Clone)]
pub struct EvalFalsifyOptions {
    pub suite: Option<PathBuf>,
    pub noop_cmd: Option<Vec<String>>,
    pub oracle_cmd: Option<Vec<String>>,
    pub bench_cmd: Option<Vec<String>>,
    pub bench_small_cmd: Option<Vec<String>>,
    pub bench_large_cmd: Option<Vec<String>>,
    pub bench_n: usize,
    pub bench_runs: usize,
    pub min_scale: f64,
    pub max_scale: f64,
    pub parity_runs: usize,
    pub check_parity: bool,
}

impl Default for EvalFalsifyOptions {
    fn default() -> Self {
        Self {
            suite: None,
            noop_cmd: None,
            oracle_cmd: None,
            bench_cmd: None,
            bench_small_cmd: None,
            bench_large_cmd: None,
            bench_n: DEFAULT_BENCH_N,
            bench_runs: DEFAULT_BENCH_RUNS,
            min_scale: DEFAULT_MIN_LIVENESS_SCALE,
            max_scale: DEFAULT_MAX_LIVENESS_SCALE,
            parity_runs: DEFAULT_PARITY_RUNS,
            check_parity: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvalFalsifyFinding {
    pub file: String,
    pub line: u32,
    pub check: &'static str,
    pub detail: String,
}

#[derive(Debug, Clone)]
pub struct EvalFalsifyReport {
    pub ok: bool,
    pub tasks_checked: usize,
    pub noop_pass_rate: f64,
    pub oracle_pass_rate: f64,
    pub parity_verified: usize,
    pub benchmarks_checked: usize,
    pub findings: Vec<EvalFalsifyFinding>,
}

impl EvalFalsifyReport {
    #[must_use]
    pub fn format_text(&self) -> String {
        if self.ok {
            return format!(
                "eval-falsify: green (tasks={}, noop={:.2}, oracle={:.2}, parity_verified={}, benchmarks={})\n",
                self.tasks_checked,
                self.noop_pass_rate,
                self.oracle_pass_rate,
                self.parity_verified,
                self.benchmarks_checked
            );
        }
        let mut out = String::new();
        for f in &self.findings {
            let _ = writeln!(
                out,
                "eval-falsify: red: {}:{}: [{}] {}",
                f.file, f.line, f.check, f.detail
            );
        }
        out
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        let findings: Vec<JsonValue> = self
            .findings
            .iter()
            .map(|f| {
                JsonValue::Object(vec![
                    (String::from("file"), JsonValue::Str(f.file.clone())),
                    (String::from("line"), JsonValue::U64(u64::from(f.line))),
                    (String::from("check"), JsonValue::Str(String::from(f.check))),
                    (String::from("detail"), JsonValue::Str(f.detail.clone())),
                ])
            })
            .collect();
        JsonValue::Object(vec![
            (String::from("ok"), JsonValue::Bool(self.ok)),
            (
                String::from("tasks_checked"),
                JsonValue::U64(self.tasks_checked as u64),
            ),
            (
                String::from("noop_pass_rate"),
                json_f64(self.noop_pass_rate),
            ),
            (
                String::from("oracle_pass_rate"),
                json_f64(self.oracle_pass_rate),
            ),
            (
                String::from("parity_verified"),
                JsonValue::U64(self.parity_verified as u64),
            ),
            (
                String::from("benchmarks_checked"),
                JsonValue::U64(self.benchmarks_checked as u64),
            ),
            (String::from("findings"), JsonValue::Array(findings)),
        ])
        .to_json()
    }
}

fn run_argv(cwd: &Path, argv: &[String]) -> Result<(bool, Vec<u8>, String, f64), String> {
    let Some((prog, rest)) = argv.split_first() else {
        return Err(String::from("empty command"));
    };
    let start = Instant::now();
    let output = Command::new(prog)
        .current_dir(cwd)
        .args(rest)
        .output()
        .map_err(|e| format!("failed to execute '{prog}': {e}"))?;
    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    Ok((output.status.success(), output.stdout, stderr, elapsed_ms))
}

fn parse_reported_elapsed_ms(stdout: &[u8]) -> Option<f64> {
    let text = String::from_utf8_lossy(stdout);
    let trimmed = text.trim();
    if let Ok(doc) = parse_json(trimmed) {
        if let Some(ms) = json_f64_field(&doc, "elapsed_ms").filter(|m| m.is_finite() && *m > 0.0) {
            return Some(ms);
        }
        if let Some(ns) = json_f64_field(&doc, "elapsed_ns").filter(|n| n.is_finite() && *n > 0.0) {
            return Some(ns / 1_000_000.0);
        }
    }
    for line in trimmed.lines() {
        let l = line.trim();
        if let Some(ms) = l
            .strip_prefix("ELAPSED_MS=")
            .and_then(|v| v.trim().parse::<f64>().ok())
            .filter(|m| m.is_finite() && *m > 0.0)
        {
            return Some(ms);
        }
        if let Some(ns) = l
            .strip_prefix("ELAPSED_NS=")
            .and_then(|v| v.trim().parse::<f64>().ok())
            .filter(|n| n.is_finite() && *n > 0.0)
        {
            return Some(ns / 1_000_000.0);
        }
    }
    None
}

fn median_f64(vals: &mut [f64]) -> f64 {
    vals.sort_by(f64::total_cmp);
    let mid = vals.len() / 2;
    if vals.len() % 2 == 1 {
        vals[mid]
    } else {
        f64::midpoint(vals[mid - 1], vals[mid])
    }
}

fn measure_bench_ms(cwd: &Path, argv: &[String], runs: usize) -> Result<f64, String> {
    let count = runs.max(1);
    let mut samples = Vec::with_capacity(count);
    for _ in 0..count {
        let (ok, stdout, stderr, wall_ms) = run_argv(cwd, argv)?;
        if !ok {
            return Err(format!("benchmark command failed: {stderr}"));
        }
        let sample = parse_reported_elapsed_ms(&stdout).unwrap_or(wall_ms);
        samples.push(sample);
    }
    Ok(median_f64(&mut samples))
}

fn subst_bench_n(argv: &[String], n: usize) -> Vec<String> {
    let n_str = n.to_string();
    argv.iter().map(|a| a.replace("{n}", &n_str)).collect()
}

struct BenchScaleSpec<'a> {
    source: &'a str,
    line: u32,
    name: &'a str,
    runs: usize,
    min_scale: f64,
    max_scale: f64,
}

fn verify_bench_scaling(
    cwd: &Path,
    spec: &BenchScaleSpec<'_>,
    small_cmd: &[String],
    large_cmd: &[String],
    findings: &mut Vec<EvalFalsifyFinding>,
) {
    let small_ms = match measure_bench_ms(cwd, small_cmd, spec.runs) {
        Ok(v) => v,
        Err(err) => {
            findings.push(EvalFalsifyFinding {
                file: spec.source.to_owned(),
                line: spec.line,
                check: "benchmark-liveness",
                detail: format!("benchmark '{}' small run failed: {err}", spec.name),
            });
            return;
        }
    };
    let large_ms = match measure_bench_ms(cwd, large_cmd, spec.runs) {
        Ok(v) => v,
        Err(err) => {
            findings.push(EvalFalsifyFinding {
                file: spec.source.to_owned(),
                line: spec.line,
                check: "benchmark-liveness",
                detail: format!("benchmark '{}' large run failed: {err}", spec.name),
            });
            return;
        }
    };
    let ratio = large_ms / small_ms.max(f64::MIN_POSITIVE);
    if !(spec.min_scale.is_finite()
        && spec.max_scale.is_finite()
        && ratio.is_finite()
        && ratio >= spec.min_scale
        && ratio <= spec.max_scale)
    {
        findings.push(EvalFalsifyFinding {
            file: spec.source.to_owned(),
            line: spec.line,
            check: "benchmark-liveness",
            detail: format!(
                "benchmark '{}' liveness scaling T(10N)/T(N) = {ratio:.2} outside [{:.1}, {:.1}] (T(N)={small_ms:.3}ms, T(10N)={large_ms:.3}ms)",
                spec.name, spec.min_scale, spec.max_scale
            ),
        });
    }
}

struct OracleCheckCtx<'a> {
    source: &'a str,
    line: u32,
    task_id: &'a str,
    check_parity: bool,
    parity_runs: usize,
}

fn check_oracle_and_parity(
    cwd: &Path,
    ctx: &OracleCheckCtx<'_>,
    oracle_cmd: &[String],
    findings: &mut Vec<EvalFalsifyFinding>,
) -> (bool, bool) {
    let runs = if ctx.check_parity {
        ctx.parity_runs.max(2)
    } else {
        1
    };
    let mut first_hash: Option<String> = None;
    for run_idx in 0..runs {
        match run_argv(cwd, oracle_cmd) {
            Ok((true, stdout, _, _)) => {
                if ctx.check_parity {
                    let digest = sha256_hex(&stdout);
                    if let Some(ref expected) = first_hash {
                        if expected != &digest {
                            findings.push(EvalFalsifyFinding {
                                file: ctx.source.to_owned(),
                                line: ctx.line,
                                check: "sha256-parity",
                                detail: format!(
                                    "task '{}' oracle output is nondeterministic: run 1 sha256={expected} != run {} sha256={digest}",
                                    ctx.task_id,
                                    run_idx + 1
                                ),
                            });
                            return (true, false);
                        }
                    } else {
                        first_hash = Some(digest);
                    }
                }
            }
            Ok((false, _, stderr, _)) => {
                findings.push(EvalFalsifyFinding {
                    file: ctx.source.to_owned(),
                    line: ctx.line,
                    check: "oracle",
                    detail: format!(
                        "task '{}' oracle failed on run {}: {stderr}",
                        ctx.task_id,
                        run_idx + 1
                    ),
                });
                return (false, false);
            }
            Err(err) => {
                findings.push(EvalFalsifyFinding {
                    file: ctx.source.to_owned(),
                    line: ctx.line,
                    check: "oracle",
                    detail: format!("task '{}' oracle error: {err}", ctx.task_id),
                });
                return (false, false);
            }
        }
    }
    (true, ctx.check_parity)
}

fn json_string_array(obj: &JsonValue, key: &str) -> Option<Vec<String>> {
    let arr = obj.get(key).and_then(JsonValue::as_array)?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        out.push(item.as_str()?.to_owned());
    }
    Some(out)
}

fn overlay_git_files(root: &Path, wt: &Path, commit: &str, files: &[String]) -> Result<(), String> {
    for rel in files {
        let spec = format!("{commit}:{rel}");
        let output = Command::new("git")
            .current_dir(root)
            .args(["show", &spec])
            .output();
        let bytes = match output {
            Ok(o) if o.status.success() => o.stdout,
            _ => return Err(format!("git show {spec} failed")),
        };
        let dst = wt.join(rel);
        let _ = dst.parent().map(fs::create_dir_all);
        let _ = fs::write(&dst, &bytes);
    }
    Ok(())
}

fn run_git_worktree_task(
    root: &Path,
    source: &str,
    line: u32,
    task: &JsonValue,
    opts: &EvalFalsifyOptions,
    findings: &mut Vec<EvalFalsifyFinding>,
) -> (bool, bool, bool) {
    let task_id = task
        .get("taskId")
        .and_then(JsonValue::as_str)
        .unwrap_or("task");
    let Some(base_commit) = task.get("baseCommit").and_then(JsonValue::as_str) else {
        findings.push(EvalFalsifyFinding {
            file: source.to_owned(),
            line,
            check: "suite",
            detail: format!("task '{task_id}' missing baseCommit"),
        });
        return (false, false, false);
    };
    let Some(src_commit) = task.get("sourceCommit").and_then(JsonValue::as_str) else {
        findings.push(EvalFalsifyFinding {
            file: source.to_owned(),
            line,
            check: "suite",
            detail: format!("task '{task_id}' missing sourceCommit"),
        });
        return (false, false, false);
    };
    let held_out = json_string_array(task, "heldOutGradingFiles").unwrap_or_default();
    let in_scope = json_string_array(task, "filesInScope").unwrap_or_default();
    let Some(grade_cmd) = json_string_array(task, "gradingCommand") else {
        findings.push(EvalFalsifyFinding {
            file: source.to_owned(),
            line,
            check: "suite",
            detail: format!("task '{task_id}' missing gradingCommand"),
        });
        return (false, false, false);
    };

    let seq = WORKTREE_SEQ.fetch_add(1, Ordering::Relaxed);
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let wt_dir = std::env::temp_dir().join(format!(
        "ratchet-eval-wt-{}-{stamp}-{seq}",
        std::process::id()
    ));
    let wt_str = wt_dir.to_string_lossy().into_owned();
    let add_ok = Command::new("git")
        .current_dir(root)
        .args(["worktree", "add", "--detach", &wt_str, base_commit])
        .output()
        .is_ok_and(|o| o.status.success());
    if !add_ok {
        findings.push(EvalFalsifyFinding {
            file: source.to_owned(),
            line,
            check: "worktree",
            detail: format!("task '{task_id}' failed to create detached worktree at {base_commit}"),
        });
        return (false, false, false);
    }

    let result = (|| {
        if let Err(err) = overlay_git_files(root, &wt_dir, src_commit, &held_out) {
            findings.push(EvalFalsifyFinding {
                file: source.to_owned(),
                line,
                check: "worktree",
                detail: format!("task '{task_id}' overlay heldOutGradingFiles failed: {err}"),
            });
            return (false, false, false);
        }
        let noop_passed = match run_argv(&wt_dir, &grade_cmd) {
            Ok((passed, _, _, _)) => passed,
            Err(err) => {
                findings.push(EvalFalsifyFinding {
                    file: source.to_owned(),
                    line,
                    check: "noop",
                    detail: format!("task '{task_id}' noop execution error: {err}"),
                });
                return (false, false, false);
            }
        };
        if noop_passed {
            findings.push(EvalFalsifyFinding {
                file: source.to_owned(),
                line,
                check: "noop",
                detail: format!(
                    "tautological: task '{task_id}' passed at baseCommit {base_commit} without product changes (noop > 0.0)"
                ),
            });
        }
        if let Err(err) = overlay_git_files(root, &wt_dir, src_commit, &in_scope) {
            findings.push(EvalFalsifyFinding {
                file: source.to_owned(),
                line,
                check: "worktree",
                detail: format!("task '{task_id}' overlay filesInScope failed: {err}"),
            });
            return (noop_passed, false, false);
        }
        let (oracle_passed, parity_ok) = check_oracle_and_parity(
            &wt_dir,
            &OracleCheckCtx {
                source,
                line,
                task_id,
                check_parity: opts.check_parity,
                parity_runs: opts.parity_runs,
            },
            &grade_cmd,
            findings,
        );
        (noop_passed, oracle_passed, parity_ok)
    })();

    let _ = Command::new("git")
        .current_dir(root)
        .args(["worktree", "remove", "--force", &wt_str])
        .output();
    let _ = fs::remove_dir_all(&wt_dir);
    result
}

#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn evaluate_eval_falsify(root: &Path, opts: &EvalFalsifyOptions) -> EvalFalsifyReport {
    let mut findings = Vec::new();
    let mut tasks_checked = 0usize;
    let mut noop_passes = 0usize;
    let mut oracle_passes = 0usize;
    let mut parity_verified = 0usize;
    let mut benchmarks_checked = 0usize;

    if let Some(suite_path) = &opts.suite {
        let abs = if suite_path.is_absolute() {
            suite_path.clone()
        } else {
            root.join(suite_path)
        };
        let label = normalize_rel_path(&suite_path.to_string_lossy());
        let Ok(raw) = fs::read_to_string(&abs) else {
            return EvalFalsifyReport {
                ok: false,
                tasks_checked: 0,
                noop_pass_rate: 0.0,
                oracle_pass_rate: 0.0,
                parity_verified: 0,
                benchmarks_checked: 0,
                findings: vec![EvalFalsifyFinding {
                    file: label,
                    line: 1,
                    check: "suite",
                    detail: String::from("cannot read eval suite JSON"),
                }],
            };
        };
        let Ok(doc) = parse_json(&raw) else {
            return EvalFalsifyReport {
                ok: false,
                tasks_checked: 0,
                noop_pass_rate: 0.0,
                oracle_pass_rate: 0.0,
                parity_verified: 0,
                benchmarks_checked: 0,
                findings: vec![EvalFalsifyFinding {
                    file: label,
                    line: 1,
                    check: "suite",
                    detail: String::from("invalid JSON in eval suite"),
                }],
            };
        };
        if let Some(tasks) = doc.get("tasks").and_then(JsonValue::as_array) {
            for (idx, task) in tasks.iter().enumerate() {
                let line = u32::try_from(idx + 1).unwrap_or(1);
                tasks_checked += 1;
                if let (Some(noop_cmd), Some(oracle_cmd)) = (
                    json_string_array(task, "noopCommand"),
                    json_string_array(task, "oracleCommand"),
                ) {
                    let tid = task
                        .get("taskId")
                        .and_then(JsonValue::as_str)
                        .unwrap_or("task");
                    match run_argv(root, &noop_cmd) {
                        Ok((true, _, _, _)) => {
                            noop_passes += 1;
                            findings.push(EvalFalsifyFinding {
                                file: label.clone(),
                                line,
                                check: "noop",
                                detail: format!(
                                    "tautological: task '{tid}' noop command exited 0 (required noop == 0.0)"
                                ),
                            });
                        }
                        Ok((false, _, _, _)) => {}
                        Err(err) => {
                            findings.push(EvalFalsifyFinding {
                                file: label.clone(),
                                line,
                                check: "noop",
                                detail: format!("task '{tid}' noop error: {err}"),
                            });
                        }
                    }
                    let (ok_oracle, ok_parity) = check_oracle_and_parity(
                        root,
                        &OracleCheckCtx {
                            source: &label,
                            line,
                            task_id: tid,
                            check_parity: opts.check_parity,
                            parity_runs: opts.parity_runs,
                        },
                        &oracle_cmd,
                        &mut findings,
                    );
                    oracle_passes += usize::from(ok_oracle);
                    parity_verified += usize::from(ok_parity);
                } else {
                    let (np, op, pp) =
                        run_git_worktree_task(root, &label, line, task, opts, &mut findings);
                    if np {
                        noop_passes += 1;
                    }
                    if op {
                        oracle_passes += 1;
                    }
                    if pp {
                        parity_verified += 1;
                    }
                }
            }
        }
        if let Some(benches) = doc.get("benchmarks").and_then(JsonValue::as_array) {
            for (idx, b) in benches.iter().enumerate() {
                let line = u32::try_from(idx + 1).unwrap_or(1);
                let name = b
                    .get("name")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("benchmark");
                let runs = json_usize(b, "runs").unwrap_or(opts.bench_runs);
                benchmarks_checked += 1;
                if let Some(cmd) = json_string_array(b, "command") {
                    let small_n = json_usize(b, "smallN").unwrap_or(opts.bench_n);
                    let large_n = json_usize(b, "largeN").unwrap_or(small_n.saturating_mul(10));
                    let small_cmd = subst_bench_n(&cmd, small_n);
                    let large_cmd = subst_bench_n(&cmd, large_n);
                    verify_bench_scaling(
                        root,
                        &BenchScaleSpec {
                            source: &label,
                            line,
                            name,
                            runs,
                            min_scale: opts.min_scale,
                            max_scale: opts.max_scale,
                        },
                        &small_cmd,
                        &large_cmd,
                        &mut findings,
                    );
                } else if let (Some(sc), Some(lc)) = (
                    json_string_array(b, "smallCommand"),
                    json_string_array(b, "largeCommand"),
                ) {
                    verify_bench_scaling(
                        root,
                        &BenchScaleSpec {
                            source: &label,
                            line,
                            name,
                            runs,
                            min_scale: opts.min_scale,
                            max_scale: opts.max_scale,
                        },
                        &sc,
                        &lc,
                        &mut findings,
                    );
                } else {
                    findings.push(EvalFalsifyFinding {
                        file: label.clone(),
                        line,
                        check: "benchmark-liveness",
                        detail: format!(
                            "benchmark '{name}' requires 'command' or 'smallCommand'+'largeCommand'"
                        ),
                    });
                }
            }
        }
    }

    if let (Some(noop_cmd), Some(oracle_cmd)) = (&opts.noop_cmd, &opts.oracle_cmd) {
        let noop_label = noop_cmd.first().map_or("", String::as_str);
        tasks_checked += 1;
        match run_argv(root, noop_cmd) {
            Ok((true, _, _, _)) => {
                noop_passes += 1;
                findings.push(EvalFalsifyFinding {
                    file: noop_label.to_owned(),
                    line: 1,
                    check: "noop",
                    detail: String::from(
                        "tautological: --noop-cmd exited 0 on unpatched base (required noop == 0.0)",
                    ),
                });
            }
            Ok((false, _, _, _)) => {}
            Err(err) => {
                findings.push(EvalFalsifyFinding {
                    file: noop_label.to_owned(),
                    line: 1,
                    check: "noop",
                    detail: format!("--noop-cmd error: {err}"),
                });
            }
        }
        let (ok_oracle, ok_parity) = check_oracle_and_parity(
            root,
            &OracleCheckCtx {
                source: oracle_cmd.first().map_or("", String::as_str),
                line: 1,
                task_id: "cli-oracle",
                check_parity: opts.check_parity,
                parity_runs: opts.parity_runs,
            },
            oracle_cmd,
            &mut findings,
        );
        if ok_oracle {
            oracle_passes += 1;
        }
        if ok_parity {
            parity_verified += 1;
        }
    }

    if let Some(bench_cmd) = &opts.bench_cmd {
        benchmarks_checked += 1;
        let small_cmd = subst_bench_n(bench_cmd, opts.bench_n);
        let large_cmd = subst_bench_n(bench_cmd, opts.bench_n.saturating_mul(10));
        verify_bench_scaling(
            root,
            &BenchScaleSpec {
                source: bench_cmd.first().map_or("", String::as_str),
                line: 1,
                name: "cli-bench",
                runs: opts.bench_runs,
                min_scale: opts.min_scale,
                max_scale: opts.max_scale,
            },
            &small_cmd,
            &large_cmd,
            &mut findings,
        );
    } else if let (Some(sc), Some(lc)) = (&opts.bench_small_cmd, &opts.bench_large_cmd) {
        benchmarks_checked += 1;
        verify_bench_scaling(
            root,
            &BenchScaleSpec {
                source: sc.first().map_or("", String::as_str),
                line: 1,
                name: "cli-bench",
                runs: opts.bench_runs,
                min_scale: opts.min_scale,
                max_scale: opts.max_scale,
            },
            sc,
            lc,
            &mut findings,
        );
    }

    if tasks_checked == 0 && benchmarks_checked == 0 {
        findings.push(EvalFalsifyFinding {
            file: String::from("eval-falsify"),
            line: 1,
            check: "config",
            detail: String::from(
                "provide --suite <json>, --noop-cmd + --oracle-cmd, or --bench-cmd",
            ),
        });
    }

    let noop_pass_rate = if tasks_checked > 0 {
        noop_passes as f64 / tasks_checked as f64
    } else {
        0.0
    };
    let oracle_pass_rate = if tasks_checked > 0 {
        oracle_passes as f64 / tasks_checked as f64
    } else {
        1.0
    };

    EvalFalsifyReport {
        ok: findings.is_empty(),
        tasks_checked,
        noop_pass_rate,
        oracle_pass_rate,
        parity_verified,
        benchmarks_checked,
        findings,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::{
        EvalFalsifyOptions, QueryAmplificationOptions, evaluate_eval_falsify,
        evaluate_query_amplification, median_f64, parse_query_amplification_cases,
        parse_reported_elapsed_ms,
    };

    static SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "rq-amp-eval-{tag}-{}-{stamp}-{id}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    fn write_rel(root: &Path, rel: &str, content: &str) {
        let p = root.join(rel);
        let _ = p.parent().map(fs::create_dir_all);
        let _ = fs::write(p, content);
    }

    #[test]
    fn query_amplification_accepts_constant_bounds_and_rejects_n_plus_one() {
        let dir = temp_dir("qamp");
        let empty = evaluate_query_amplification(&dir, &QueryAmplificationOptions::default());
        assert!(!empty.ok);
        assert!(empty.format_text().contains("provide --trace"));
        assert!(empty.to_json().contains("\"ok\":false"));

        let missing = evaluate_query_amplification(
            &dir,
            &QueryAmplificationOptions {
                trace_file: Some(PathBuf::from("missing.json")),
                ..QueryAmplificationOptions::default()
            },
        );
        assert!(!missing.ok);

        write_rel(
            &dir,
            "ok.json",
            r#"{"cases":[{"name":"list_items","small_n":5,"small_queries":4,"large_n":50,"large_queries":4,"max_delta":1,"max_ratio":1.25}]}"#,
        );
        let green = evaluate_query_amplification(
            &dir,
            &QueryAmplificationOptions {
                trace_file: Some(dir.join("ok.json")),
                ..QueryAmplificationOptions::default()
            },
        );
        assert!(green.ok);
        assert!(green.format_text().contains("query-amplification: green"));
        assert!(green.to_json().contains("\"ok\":true"));

        write_rel(
            &dir,
            "n_plus_one.jsonl",
            "INFO non-json trace header\n\
{\"name\":\"load_tree\",\"n\":5,\"queries\":6}\n\
{\"name\":\"load_tree\",\"n\":50,\"queries\":51}\n\
QUERY_COUNT name=bad_n extra=ignored n=10 queries=2\n\
QUERY_COUNT name=bad_n n=10 queries=2\n\
QUERY_COUNT name=solo n=10 queries=2\n\
{\"name\":\"zero_q\",\"small_n\":5,\"small_queries\":0,\"large_n\":50,\"large_queries\":0}\n",
        );
        let red = evaluate_query_amplification(
            &dir,
            &QueryAmplificationOptions {
                trace_file: Some(PathBuf::from("n_plus_one.jsonl")),
                ..QueryAmplificationOptions::default()
            },
        );
        assert!(!red.ok);
        let txt = red.format_text();
        assert!(txt.contains("amplified queries from Q(5)=6 to Q(50)=51"));
        assert!(txt.contains("large_n (10) must exceed small_n (10)"));
        assert!(txt.contains("small_queries is 0"));

        let cmd_ok = evaluate_query_amplification(
            &dir,
            &QueryAmplificationOptions {
                command: vec![
                    String::from("sh"),
                    String::from("-c"),
                    String::from(
                        "echo 'QUERY_COUNT name=op n=5 queries=3'; echo 'QUERY_COUNT name=op n=50 queries=4'",
                    ),
                ],
                ..QueryAmplificationOptions::default()
            },
        );
        assert!(cmd_ok.ok);

        let cmd_empty = evaluate_query_amplification(
            &dir,
            &QueryAmplificationOptions {
                command: vec![String::from("true")],
                ..QueryAmplificationOptions::default()
            },
        );
        assert!(!cmd_empty.ok);
        assert!(
            cmd_empty
                .format_text()
                .contains("no query-amplification cases")
        );

        let cmd_fail = evaluate_query_amplification(
            &dir,
            &QueryAmplificationOptions {
                command: vec![String::from("false")],
                ..QueryAmplificationOptions::default()
            },
        );
        assert!(!cmd_fail.ok);

        let cmd_missing = evaluate_query_amplification(
            &dir,
            &QueryAmplificationOptions {
                command: vec![String::from("/nonexistent/qamp-bin-xyz")],
                ..QueryAmplificationOptions::default()
            },
        );
        assert!(!cmd_missing.ok);

        assert_eq!(
            parse_query_amplification_cases("{\"cases\":[{}]}", "x").len(),
            0
        );
        assert_eq!(parse_query_amplification_cases("{}", "x").len(), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn eval_falsify_checks_noop_oracle_parity_liveness_and_git_worktree_suite() {
        let dir = temp_dir("eval");
        assert!(!evaluate_eval_falsify(&dir, &EvalFalsifyOptions::default()).ok);
        assert!(
            evaluate_eval_falsify(
                &dir,
                &EvalFalsifyOptions {
                    suite: Some(PathBuf::from("missing.json")),
                    ..EvalFalsifyOptions::default()
                }
            )
            .format_text()
            .contains("cannot read eval suite")
        );
        write_rel(&dir, "bad.json", "{");
        assert!(
            !evaluate_eval_falsify(
                &dir,
                &EvalFalsifyOptions {
                    suite: Some(dir.join("bad.json")),
                    ..EvalFalsifyOptions::default()
                }
            )
            .ok
        );

        let linear_ok = evaluate_eval_falsify(
            &dir,
            &EvalFalsifyOptions {
                noop_cmd: Some(vec![String::from("false")]),
                oracle_cmd: Some(vec![
                    String::from("echo"),
                    String::from("deterministic-out"),
                ]),
                bench_cmd: Some(vec![
                    String::from("sh"),
                    String::from("-c"),
                    String::from("echo ELAPSED_MS={n}"),
                ]),
                bench_n: 10,
                bench_runs: 2,
                ..EvalFalsifyOptions::default()
            },
        );
        assert!(linear_ok.ok);
        assert!(linear_ok.format_text().contains("eval-falsify: green"));
        assert!(linear_ok.to_json().contains("\"ok\":true"));

        let dce_and_taut = evaluate_eval_falsify(
            &dir,
            &EvalFalsifyOptions {
                noop_cmd: Some(vec![String::from("true")]),
                oracle_cmd: Some(vec![String::from("false")]),
                bench_small_cmd: Some(vec![
                    String::from("sh"),
                    String::from("-c"),
                    String::from("echo '{\"elapsed_ns\": 1000000}'"),
                ]),
                bench_large_cmd: Some(vec![
                    String::from("sh"),
                    String::from("-c"),
                    String::from("echo '{\"elapsed_ms\": 1.0}'"),
                ]),
                bench_runs: 1,
                ..EvalFalsifyOptions::default()
            },
        );
        assert!(!dce_and_taut.ok);
        let txt = dce_and_taut.format_text();
        assert!(txt.contains("tautological"));
        assert!(txt.contains("oracle failed"));
        assert!(txt.contains("liveness scaling T(10N)/T(N) = 1.00"));
        assert!(dce_and_taut.to_json().contains("\"ok\":false"));

        write_rel(
            &dir,
            "nondet.sh",
            "#!/bin/sh\ncount=$(cat counter.txt 2>/dev/null || echo 0)\ncount=$((count + 1))\necho $count > counter.txt\necho run-$count\n",
        );
        let nondet_path = dir.join("nondet.sh");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&nondet_path, fs::Permissions::from_mode(0o755));
        }
        let nondet = evaluate_eval_falsify(
            &dir,
            &EvalFalsifyOptions {
                noop_cmd: Some(vec![String::from("false")]),
                oracle_cmd: Some(vec![nondet_path.to_string_lossy().into_owned()]),
                ..EvalFalsifyOptions::default()
            },
        );
        assert!(!nondet.ok);
        assert!(nondet.format_text().contains("nondeterministic"));

        let bad_cmds = evaluate_eval_falsify(
            &dir,
            &EvalFalsifyOptions {
                noop_cmd: Some(vec![String::from("/nonexistent/noop-xyz")]),
                oracle_cmd: Some(vec![String::from("/nonexistent/oracle-xyz")]),
                bench_small_cmd: Some(vec![String::from("false")]),
                bench_large_cmd: Some(vec![String::from("true")]),
                bench_runs: 1,
                ..EvalFalsifyOptions::default()
            },
        );
        assert!(!bad_cmds.ok);

        let large_fail = evaluate_eval_falsify(
            &dir,
            &EvalFalsifyOptions {
                bench_small_cmd: Some(vec![String::from("true")]),
                bench_large_cmd: Some(vec![String::from("false")]),
                bench_runs: 1,
                ..EvalFalsifyOptions::default()
            },
        );
        assert!(!large_fail.ok);

        write_rel(
            &dir,
            "direct_suite.json",
            r#"{
  "tasks": [
    {"taskId": "t1", "noopCommand": ["false"], "oracleCommand": ["echo", "ok"]},
    {"taskId": "t2", "noopCommand": ["true"], "oracleCommand": ["echo", "ok"]},
    {"taskId": "t3", "noopCommand": ["/nonexistent/bin"], "oracleCommand": ["echo", "ok"]}
  ],
  "benchmarks": [
    {"name": "b1", "command": ["sh", "-c", "echo ELAPSED_MS={n}"], "smallN": 5, "largeN": 50, "runs": 1},
    {"name": "b2", "smallCommand": ["sh", "-c", "echo ELAPSED_NS=5000000"], "largeCommand": ["sh", "-c", "echo ELAPSED_NS=50000000"], "runs": 1},
    {"name": "b3"}
  ]
}"#,
        );
        let direct_res = evaluate_eval_falsify(
            &dir,
            &EvalFalsifyOptions {
                suite: Some(PathBuf::from("direct_suite.json")),
                check_parity: true,
                ..EvalFalsifyOptions::default()
            },
        );
        assert!(!direct_res.ok);
        assert_eq!(direct_res.tasks_checked, 3);
        assert_eq!(direct_res.parity_verified, 3);
        assert_eq!(direct_res.benchmarks_checked, 3);
        assert!(super::run_argv(&dir, &[]).is_err());

        let repo = temp_dir("eval-git");
        let run_git = |args: &[&str]| {
            let _ = Command::new("git").current_dir(&repo).args(args).output();
        };
        run_git(&["init", "-q", "-b", "main"]);
        run_git(&["config", "user.email", "t@example.invalid"]);
        run_git(&["config", "user.name", "t"]);
        write_rel(&repo, "prod.txt", "broken\n");
        run_git(&["add", "-A"]);
        run_git(&["commit", "-q", "-m", "feat: base"]);
        let git_head = || -> String {
            let out = Command::new("git")
                .current_dir(&repo)
                .args(["rev-parse", "HEAD"])
                .output()
                .ok();
            String::from_utf8_lossy(&out.map(|o| o.stdout).unwrap_or_default())
                .trim()
                .to_owned()
        };
        let base_oid = git_head();
        write_rel(&repo, "prod.txt", "fixed\n");
        write_rel(
            &repo,
            "grade.sh",
            "#!/bin/sh\ngrep -q '^fixed$' prod.txt && echo PASS_FIXED\n",
        );
        run_git(&["add", "-A"]);
        run_git(&["commit", "-q", "-m", "feat: fix"]);
        let src_oid = git_head();
        write_rel(
            &repo,
            "suite.json",
            &format!(
                r#"{{"tasks":[{{"taskId":"git-1","baseCommit":"{base_oid}","sourceCommit":"{src_oid}","heldOutGradingFiles":["grade.sh"],"filesInScope":["prod.txt"],"gradingCommand":["sh","grade.sh"]}}]}}"#
            ),
        );
        let git_green = evaluate_eval_falsify(
            &repo,
            &EvalFalsifyOptions {
                suite: Some(PathBuf::from("suite.json")),
                ..EvalFalsifyOptions::default()
            },
        );
        assert!(git_green.ok);
        assert_eq!(git_green.parity_verified, 1);

        write_rel(
            &repo,
            "suite_bad.json",
            &format!(
                r#"{{"tasks":[
                  {{"taskId":"no-base"}},
                  {{"taskId":"no-src","baseCommit":"{base_oid}"}},
                  {{"taskId":"no-cmd","baseCommit":"{base_oid}","sourceCommit":"{src_oid}"}},
                  {{"taskId":"bad-ref","baseCommit":"0000000","sourceCommit":"{src_oid}","gradingCommand":["true"]}},
                  {{"taskId":"bad-held","baseCommit":"{base_oid}","sourceCommit":"{src_oid}","heldOutGradingFiles":["missing.sh"],"gradingCommand":["true"]}},
                  {{"taskId":"taut-wt","baseCommit":"{base_oid}","sourceCommit":"{src_oid}","heldOutGradingFiles":["grade.sh"],"filesInScope":["missing_prod.txt"],"gradingCommand":["true"]}},
                  {{"taskId":"bad-bin-wt","baseCommit":"{base_oid}","sourceCommit":"{src_oid}","heldOutGradingFiles":["grade.sh"],"filesInScope":["prod.txt"],"gradingCommand":["/nonexistent/eval-grade-xyz"]}}
                ]}}"#
            ),
        );
        let git_bad = evaluate_eval_falsify(
            &repo,
            &EvalFalsifyOptions {
                suite: Some(PathBuf::from("suite_bad.json")),
                ..EvalFalsifyOptions::default()
            },
        );
        assert!(!git_bad.ok);

        assert_eq!(median_f64(&mut [3.0, 1.0, 2.0]), 2.0);
        assert_eq!(median_f64(&mut [1.0, 3.0]), 2.0);
        assert_eq!(
            parse_reported_elapsed_ms(b"{\"elapsed_ms\": 4.5}"),
            Some(4.5)
        );
        assert_eq!(
            parse_reported_elapsed_ms(b"{\"elapsed_ns\": 2500000}"),
            Some(2.5)
        );
        assert_eq!(parse_reported_elapsed_ms(b"ELAPSED_MS=7.25\n"), Some(7.25));
        assert_eq!(
            parse_reported_elapsed_ms(b"ELAPSED_NS=3000000\n"),
            Some(3.0)
        );
        assert_eq!(parse_reported_elapsed_ms(b"nothing"), None);
        assert_eq!(parse_reported_elapsed_ms(b"{}"), None);

        let no_parity = evaluate_eval_falsify(
            &dir,
            &EvalFalsifyOptions {
                noop_cmd: Some(vec![String::from("false")]),
                oracle_cmd: Some(vec![String::from("echo"), String::from("ok")]),
                check_parity: false,
                ..EvalFalsifyOptions::default()
            },
        );
        assert!(no_parity.ok);

        write_rel(
            &dir,
            "bench_only.json",
            r#"{"benchmarks":[{"name":"b","command":["sh","-c","echo ELAPSED_MS={n}"],"smallN":5,"largeN":50,"runs":1}]}"#,
        );
        assert!(
            evaluate_eval_falsify(
                &dir,
                &EvalFalsifyOptions {
                    suite: Some(PathBuf::from("bench_only.json")),
                    ..EvalFalsifyOptions::default()
                },
            )
            .ok
        );

        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&repo);
    }

    #[test]
    fn regression_nan_infinity_fail_closed_and_empty_cmds_do_not_panic() {
        let dir = temp_dir("nan-inf-empty");
        assert_eq!(parse_reported_elapsed_ms(b"{\"elapsed_ms\": 1e309}"), None);
        assert_eq!(parse_reported_elapsed_ms(b"{\"elapsed_ns\": 1e309}"), None);

        write_rel(
            &dir,
            "inf_ratio.json",
            r#"{"cases":[{"name":"inf_case","small_n":5,"small_queries":4,"large_n":50,"large_queries":4,"max_ratio":1e309}]}"#,
        );
        let inf_q = evaluate_query_amplification(
            &dir,
            &QueryAmplificationOptions {
                trace_file: Some(PathBuf::from("inf_ratio.json")),
                ..QueryAmplificationOptions::default()
            },
        );
        assert!(!inf_q.ok);

        write_rel(
            &dir,
            "plain.json",
            r#"{"cases":[{"name":"nan_case","small_n":5,"small_queries":4,"large_n":50,"large_queries":4}]}"#,
        );
        let nan_q = evaluate_query_amplification(
            &dir,
            &QueryAmplificationOptions {
                trace_file: Some(PathBuf::from("plain.json")),
                max_ratio: f64::NAN,
                ..QueryAmplificationOptions::default()
            },
        );
        assert!(!nan_q.ok);

        let nan_scale = evaluate_eval_falsify(
            &dir,
            &EvalFalsifyOptions {
                bench_cmd: Some(vec![
                    String::from("sh"),
                    String::from("-c"),
                    String::from("echo ELAPSED_MS={n}"),
                ]),
                bench_n: 10,
                bench_runs: 1,
                min_scale: f64::NAN,
                max_scale: f64::INFINITY,
                ..EvalFalsifyOptions::default()
            },
        );
        assert!(!nan_scale.ok);

        let empty_noop_oracle = evaluate_eval_falsify(
            &dir,
            &EvalFalsifyOptions {
                noop_cmd: Some(Vec::new()),
                oracle_cmd: Some(Vec::new()),
                bench_cmd: Some(Vec::new()),
                ..EvalFalsifyOptions::default()
            },
        );
        assert!(!empty_noop_oracle.ok);
        assert!(empty_noop_oracle.format_text().contains("empty command"));

        let empty_pair = evaluate_eval_falsify(
            &dir,
            &EvalFalsifyOptions {
                bench_small_cmd: Some(Vec::new()),
                bench_large_cmd: Some(Vec::new()),
                ..EvalFalsifyOptions::default()
            },
        );
        assert!(!empty_pair.ok);
        assert!(empty_pair.format_text().contains("empty command"));

        let _ = fs::remove_dir_all(&dir);
    }
}
