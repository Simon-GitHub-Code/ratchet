use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::Path;
use std::process::Command;

use crate::config::{CONFIG_FILENAME, RatchetConfig, glob_matches};
use crate::json::{JsonValue, parse_json};

const DEFAULT_TARGET_SECONDS: u64 = 120;
const MUTATION_SECS_PER_FILE: u64 = 60;
const BITE_SECS_PER_UNIT: u64 = 20;
const STABILITY_SECS_PER_UNIT: u64 = 30;
const SUITE_SECS_PER_UNIT: u64 = 45;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CiPlanOptions {
    pub base: Option<String>,
    pub head: Option<String>,
    pub target_seconds: u64,
    pub max_shards: usize,
    pub mutation_max_shards: usize,
    pub bite_max_shards: usize,
    pub stability_max_shards: usize,
    pub suite_max_shards: usize,
    pub changed_override: Option<Vec<String>>,
}

impl Default for CiPlanOptions {
    fn default() -> Self {
        Self {
            base: None,
            head: None,
            target_seconds: DEFAULT_TARGET_SECONDS,
            max_shards: 16,
            mutation_max_shards: 14,
            bite_max_shards: 24,
            stability_max_shards: 4,
            suite_max_shards: 8,
            changed_override: None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct ScopeFlags {
    pub run_rust: bool,
    pub run_python: bool,
    pub run_js: bool,
    pub run_shell: bool,
    pub run_formal: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JobPlan {
    pub run: bool,
    pub work_units: usize,
    pub shards: Vec<usize>,
}

impl JobPlan {
    fn to_json_value(&self) -> JsonValue {
        JsonValue::Object(vec![
            (String::from("run"), JsonValue::Bool(self.run)),
            (
                String::from("work_units"),
                JsonValue::U64(u64::try_from(self.work_units).unwrap_or(u64::MAX)),
            ),
            (
                String::from("shards"),
                JsonValue::Array(
                    self.shards
                        .iter()
                        .map(|&s| JsonValue::U64(u64::try_from(s).unwrap_or(u64::MAX)))
                        .collect(),
                ),
            ),
        ])
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CiPlanReport {
    pub changed_files: Vec<String>,
    pub docs_only: bool,
    pub scopes: ScopeFlags,
    pub mutation: JobPlan,
    pub bite: JobPlan,
    pub stability: JobPlan,
    pub suite: JobPlan,
}

impl CiPlanReport {
    #[must_use]
    pub fn to_json(&self) -> String {
        JsonValue::Object(vec![
            (
                String::from("changed_files"),
                JsonValue::Array(
                    self.changed_files
                        .iter()
                        .cloned()
                        .map(JsonValue::Str)
                        .collect(),
                ),
            ),
            (String::from("docs_only"), JsonValue::Bool(self.docs_only)),
            (
                String::from("scopes"),
                JsonValue::Object(vec![
                    (
                        String::from("run_rust"),
                        JsonValue::Bool(self.scopes.run_rust),
                    ),
                    (
                        String::from("run_python"),
                        JsonValue::Bool(self.scopes.run_python),
                    ),
                    (String::from("run_js"), JsonValue::Bool(self.scopes.run_js)),
                    (
                        String::from("run_shell"),
                        JsonValue::Bool(self.scopes.run_shell),
                    ),
                    (
                        String::from("run_formal"),
                        JsonValue::Bool(self.scopes.run_formal),
                    ),
                ]),
            ),
            (
                String::from("jobs"),
                JsonValue::Object(vec![
                    (String::from("mutation"), self.mutation.to_json_value()),
                    (String::from("bite"), self.bite.to_json_value()),
                    (String::from("stability"), self.stability.to_json_value()),
                    (String::from("suite"), self.suite.to_json_value()),
                ]),
            ),
        ])
        .to_json()
    }

    #[must_use]
    pub fn format_text(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "ci-plan: {} file(s), docs_only={}",
            self.changed_files.len(),
            self.docs_only
        );
        let _ = writeln!(
            out,
            "  scopes: rust={} python={} js={} shell={} formal={}",
            self.scopes.run_rust,
            self.scopes.run_python,
            self.scopes.run_js,
            self.scopes.run_shell,
            self.scopes.run_formal
        );
        let _ = writeln!(
            out,
            "  jobs: mutation={}({}u) bite={}({}u) stability={}({}u) suite={}({}u)",
            self.mutation.shards.len(),
            self.mutation.work_units,
            self.bite.shards.len(),
            self.bite.work_units,
            self.stability.shards.len(),
            self.stability.work_units,
            self.suite.shards.len(),
            self.suite.work_units
        );
        out
    }
}

#[must_use]
pub fn compute_shard_matrix(
    work_units: usize,
    seconds_per_unit: u64,
    target_seconds: u64,
    max_shards: usize,
) -> Vec<usize> {
    if work_units == 0 || max_shards == 0 {
        return Vec::new();
    }
    let total_secs = u64::try_from(work_units)
        .unwrap_or(u64::MAX)
        .saturating_mul(seconds_per_unit.max(1));
    let raw = usize::try_from(total_secs.div_ceil(target_seconds.max(1))).unwrap_or(max_shards);
    let count = raw.clamp(1, max_shards.min(work_units));
    (1..=count).collect()
}

fn has_ext(path: &str, exts: &[&str]) -> bool {
    Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| exts.iter().any(|x| e.eq_ignore_ascii_case(x)))
}

fn file_name_of(path: &str) -> &str {
    Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
}

fn is_docs_file(path: &str) -> bool {
    let fname = file_name_of(path);
    has_ext(path, &["md", "txt", "rst"])
        || path.starts_with("docs/")
        || fname.eq_ignore_ascii_case("CHANGELOG.md")
        || fname.starts_with("LICENSE")
        || fname == ".gitignore"
}

fn is_shared_ci_file(path: &str) -> bool {
    let fname = file_name_of(path);
    fname == CONFIG_FILENAME || fname == "justfile" || path.starts_with(".github/workflows/")
}

fn is_product_source_file(path: &str) -> bool {
    if !has_ext(
        path,
        &["rs", "py", "ts", "tsx", "js", "jsx", "mjs", "cjs", "go"],
    ) {
        return false;
    }
    let fname = file_name_of(path);
    !(path.starts_with("tests/")
        || path.contains("/tests/")
        || path.contains("/__tests__/")
        || fname.starts_with("test_")
        || fname.ends_with("_test.rs")
        || fname.ends_with("_tests.rs")
        || fname.ends_with("_test.py")
        || fname.ends_with("_test.go")
        || fname.contains(".test.")
        || fname.contains(".spec."))
}

fn is_stability_candidate(path: &str) -> bool {
    is_product_source_file(path)
        || path.contains("sched")
        || path.contains("daemon")
        || path.contains("state")
        || path.contains("concurrency")
}

fn git_diff_names(root: &Path, args: &[&str]) -> Option<Vec<String>> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["diff", "--name-only"])
        .args(args)
        .output()
        .ok()?;
    out.status.success().then(|| {
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_owned)
            .collect()
    })
}

fn changed_files_for_plan(root: &Path, opts: &CiPlanOptions) -> Vec<String> {
    if let Some(ref items) = opts.changed_override {
        return items.clone();
    }
    let base = opts.base.as_deref().unwrap_or("HEAD~1");
    let head = opts.head.as_deref().unwrap_or("HEAD");
    let triple = format!("{base}...{head}");
    git_diff_names(root, &[&triple])
        .or_else(|| git_diff_names(root, &[base, head]))
        .unwrap_or_default()
}

fn classify_scopes(changed: &[String]) -> (bool, ScopeFlags) {
    let docs_only = !changed.is_empty() && changed.iter().all(|p| is_docs_file(p));
    let mut scopes = ScopeFlags::default();
    if docs_only {
        return (true, scopes);
    }
    for path in changed {
        let fname = file_name_of(path);
        let shared = is_shared_ci_file(path);
        scopes.run_rust |= shared
            || has_ext(path, &["rs"])
            || matches!(fname, "Cargo.toml" | "Cargo.lock" | "clippy.toml")
            || fname.starts_with("rust-toolchain");
        scopes.run_python |= shared
            || has_ext(path, &["py"])
            || matches!(fname, "pyproject.toml" | "uv.lock" | "ruff.toml");
        scopes.run_js |= shared
            || has_ext(path, &["js", "mjs", "cjs", "ts", "tsx"])
            || matches!(fname, "package.json" | "pnpm-lock.yaml")
            || fname.starts_with("tsconfig")
            || path.starts_with("workflows/")
            || path.starts_with("adapters/")
            || path.starts_with("scripts/");
        scopes.run_shell |= shared || has_ext(path, &["sh"]) || path.starts_with("hooks/");
        scopes.run_formal |= path.starts_with("formal/") || has_ext(path, &["tla", "lean"]);
    }
    (false, scopes)
}

fn affected_bite_units(root: &Path, changed: &[String], cfg: Option<&RatchetConfig>) -> usize {
    if changed.iter().any(|p| p.starts_with("quality/bites")) {
        return crate::runner::load_bites(root).map_or(1, |b| b.len().max(1));
    }
    let Some(c) = cfg else {
        return usize::from(!changed.is_empty());
    };
    let mut gates = BTreeSet::new();
    for gate in &c.gates {
        let matched = gate.paths.is_empty()
            || changed
                .iter()
                .any(|p| gate.paths.iter().any(|pat| glob_matches(pat, p)));
        if matched {
            gates.insert(gate.name.as_str());
        }
    }
    gates.len()
}

fn affected_suite_units(changed: &[String], cfg: Option<&RatchetConfig>) -> usize {
    let Some(c) = cfg else {
        return usize::from(!changed.is_empty());
    };
    if c.suites.is_empty() {
        return usize::from(!changed.is_empty());
    }
    let count = c
        .suites
        .iter()
        .filter(|s| {
            s.paths.is_empty()
                || changed
                    .iter()
                    .any(|p| s.paths.iter().any(|pat| glob_matches(pat, p)))
        })
        .count();
    count.max(usize::from(!changed.is_empty()))
}

fn make_job_plan(work_units: usize, secs_per_unit: u64, target_secs: u64, max: usize) -> JobPlan {
    let shards = compute_shard_matrix(work_units, secs_per_unit, target_secs, max);
    JobPlan {
        run: !shards.is_empty(),
        work_units,
        shards,
    }
}

#[must_use]
pub fn plan_ci(root: &Path, opts: &CiPlanOptions) -> CiPlanReport {
    let changed = changed_files_for_plan(root, opts);
    let (docs_only, scopes) = classify_scopes(&changed);
    if docs_only || changed.is_empty() {
        return CiPlanReport {
            changed_files: changed,
            docs_only,
            scopes,
            mutation: JobPlan::default(),
            bite: JobPlan::default(),
            stability: JobPlan::default(),
            suite: JobPlan::default(),
        };
    }
    let cfg = RatchetConfig::load(&root.join(CONFIG_FILENAME)).ok();
    let mutation_units = changed.iter().filter(|p| is_product_source_file(p)).count();
    let bite_units = affected_bite_units(root, &changed, cfg.as_ref());
    let stability_units = changed.iter().filter(|p| is_stability_candidate(p)).count();
    let suite_units = affected_suite_units(&changed, cfg.as_ref());
    let cap = |limit: usize| limit.min(opts.max_shards);
    CiPlanReport {
        changed_files: changed,
        docs_only: false,
        scopes,
        mutation: make_job_plan(
            mutation_units,
            MUTATION_SECS_PER_FILE,
            opts.target_seconds,
            cap(opts.mutation_max_shards),
        ),
        bite: make_job_plan(
            bite_units,
            BITE_SECS_PER_UNIT,
            opts.target_seconds,
            cap(opts.bite_max_shards),
        ),
        stability: make_job_plan(
            stability_units,
            STABILITY_SECS_PER_UNIT,
            opts.target_seconds,
            cap(opts.stability_max_shards),
        ),
        suite: make_job_plan(
            suite_units,
            SUITE_SECS_PER_UNIT,
            opts.target_seconds,
            cap(opts.suite_max_shards),
        ),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduleGateReport {
    pub target_sha: String,
    pub action: String,
    pub should_run: bool,
    pub fail_fast: bool,
    pub matched_run_id: Option<String>,
    pub prev_good_sha: Option<String>,
    pub reason: String,
}

impl ScheduleGateReport {
    #[must_use]
    pub fn to_json(&self) -> String {
        JsonValue::Object(vec![
            (
                String::from("target_sha"),
                JsonValue::Str(self.target_sha.clone()),
            ),
            (String::from("action"), JsonValue::Str(self.action.clone())),
            (String::from("should_run"), JsonValue::Bool(self.should_run)),
            (String::from("fail_fast"), JsonValue::Bool(self.fail_fast)),
            (
                String::from("matched_run_id"),
                self.matched_run_id
                    .as_ref()
                    .map_or(JsonValue::Null, |v| JsonValue::Str(v.clone())),
            ),
            (
                String::from("prev_good_sha"),
                self.prev_good_sha
                    .as_ref()
                    .map_or(JsonValue::Null, |v| JsonValue::Str(v.clone())),
            ),
            (String::from("reason"), JsonValue::Str(self.reason.clone())),
        ])
        .to_json()
    }

    #[must_use]
    pub fn format_text(&self) -> String {
        format!(
            "schedule-gate: action={} should_run={} fail_fast={} prev_good_sha={} ({})\n",
            self.action,
            self.should_run,
            self.fail_fast,
            self.prev_good_sha.as_deref().unwrap_or("none"),
            self.reason
        )
    }
}

fn run_str_field<'a>(obj: &'a JsonValue, camel: &str, snake: &str) -> &'a str {
    obj.get(camel)
        .or_else(|| obj.get(snake))
        .and_then(JsonValue::as_str)
        .unwrap_or("")
}

fn run_id_string(obj: &JsonValue) -> String {
    obj.get("databaseId").or_else(|| obj.get("id")).map_or_else(
        || String::from("unknown"),
        |v| {
            v.as_u64().map_or_else(
                || v.as_str().unwrap_or("unknown").to_owned(),
                |n| n.to_string(),
            )
        },
    )
}

#[allow(clippy::missing_errors_doc)]
pub fn evaluate_schedule_gate(
    target_sha: &str,
    runs_json: &str,
) -> Result<ScheduleGateReport, String> {
    let parsed = parse_json(runs_json).map_err(|e| format!("invalid runs JSON: {e}"))?;
    let runs = parsed
        .as_array()
        .or_else(|| parsed.get("workflow_runs").and_then(JsonValue::as_array))
        .ok_or_else(|| String::from("expected JSON array or {workflow_runs: [...]}"))?;
    let needle = target_sha.trim();
    let mut prev_good_sha: Option<String> = None;
    let mut matched: Option<(String, String)> = None;
    for run in runs {
        let status = run_str_field(run, "status", "status");
        if !status.eq_ignore_ascii_case("completed") {
            continue;
        }
        let conclusion = run_str_field(run, "conclusion", "conclusion");
        let sha = run_str_field(run, "headSha", "head_sha");
        if prev_good_sha.is_none() && conclusion.eq_ignore_ascii_case("success") && !sha.is_empty()
        {
            prev_good_sha = Some(sha.to_owned());
        }
        if matched.is_none() && !needle.is_empty() && sha == needle {
            matched = Some((run_id_string(run), conclusion.to_ascii_lowercase()));
        }
    }
    let (action, should_run, fail_fast, matched_run_id, reason) = match matched {
        Some((id, conc)) if conc == "success" => (
            String::from("skip"),
            false,
            false,
            Some(id.clone()),
            format!("target SHA already proven green by run {id}"),
        ),
        Some((id, conc)) => (
            String::from("fail-fast"),
            false,
            true,
            Some(id.clone()),
            format!("target SHA already failed run {id} ({conc})"),
        ),
        None => (
            String::from("run"),
            true,
            false,
            None,
            String::from("no completed scheduled verdict for target SHA"),
        ),
    };
    Ok(ScheduleGateReport {
        target_sha: needle.to_owned(),
        action,
        should_run,
        fail_fast,
        matched_run_id,
        prev_good_sha,
        reason,
    })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::{CiPlanOptions, compute_shard_matrix, evaluate_schedule_gate, plan_ci};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "ratchet-ci-plan-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn sizes_shards_dynamically_and_skips_docs_only_prs() {
        assert_eq!(compute_shard_matrix(0, 60, 120, 14), Vec::<usize>::new());
        assert_eq!(compute_shard_matrix(2, 60, 120, 14), vec![1]);
        assert_eq!(compute_shard_matrix(3, 60, 120, 14), vec![1, 2]);
        assert_eq!(compute_shard_matrix(20, 60, 120, 14).len(), 10);

        let dir = temp_dir("plan");
        let docs_rep = plan_ci(
            &dir,
            &CiPlanOptions {
                changed_override: Some(vec![
                    String::from("docs/guide.md"),
                    String::from("README.md"),
                ]),
                ..CiPlanOptions::default()
            },
        );
        assert!(docs_rep.docs_only);
        assert!(!docs_rep.scopes.run_rust);
        assert!(!docs_rep.mutation.run);
        assert!(docs_rep.to_json().contains("\"docs_only\":true"));
        assert!(docs_rep.format_text().contains("docs_only=true"));

        let empty_rep = plan_ci(
            &dir,
            &CiPlanOptions {
                changed_override: Some(Vec::new()),
                ..CiPlanOptions::default()
            },
        );
        assert!(!empty_rep.docs_only);
        assert!(!empty_rep.mutation.run);

        let two_rs = plan_ci(
            &dir,
            &CiPlanOptions {
                changed_override: Some(vec![
                    String::from("crates/a/src/lib.rs"),
                    String::from("crates/b/src/state.rs"),
                ]),
                ..CiPlanOptions::default()
            },
        );
        assert!(!two_rs.docs_only);
        assert!(two_rs.scopes.run_rust);
        assert!(!two_rs.scopes.run_python);
        assert!(!two_rs.scopes.run_js);
        assert!(two_rs.mutation.run);
        assert!(two_rs.mutation.shards.len() <= 2);
        assert!(two_rs.to_json().contains("\"shards\":[1]"));

        let _ = fs::write(
            dir.join("ratchet.toml"),
            "[project]\nname = \"p\"\nschema_version = 1\n[[gate]]\nname = \"py\"\ntier = \"0\"\ncommand = \"true\"\npaths = [\"*.py\"]\n[[suite]]\nname = \"web\"\ntier = \"1\"\ncommand = \"true\"\npaths = [\"web/**\"]\n",
        );
        let poly = plan_ci(
            &dir,
            &CiPlanOptions {
                changed_override: Some(vec![
                    String::from("app.py"),
                    String::from("web/app.ts"),
                    String::from("hooks/run.sh"),
                    String::from("formal/m.tla"),
                    String::from("quality/bites.d/a.toml"),
                ]),
                ..CiPlanOptions::default()
            },
        );
        assert!(
            poly.scopes.run_python
                && poly.scopes.run_js
                && poly.scopes.run_shell
                && poly.scopes.run_formal
        );

        let status = Command::new("git")
            .args(["init", "-q", "-b", "main"])
            .current_dir(&dir)
            .status();
        assert!(status.is_ok_and(|s| s.success()));
        let git_cfg = |args: &[&str]| {
            let s = Command::new("git")
                .args(args)
                .current_dir(&dir)
                .env("GIT_AUTHOR_NAME", "T")
                .env("GIT_AUTHOR_EMAIL", "t@e")
                .env("GIT_COMMITTER_NAME", "T")
                .env("GIT_COMMITTER_EMAIL", "t@e")
                .status();
            assert!(s.is_ok_and(|st| st.success()));
        };
        let _ = fs::write(dir.join("a.txt"), "1\n");
        git_cfg(&["add", "."]);
        git_cfg(&["commit", "-q", "-m", "init"]);
        let _ = fs::write(dir.join("b.rs"), "fn main() {}\n");
        git_cfg(&["add", "."]);
        git_cfg(&["commit", "-q", "-m", "add rs"]);
        let git_rep = plan_ci(&dir, &CiPlanOptions::default());
        assert!(git_rep.scopes.run_rust);
        let fallback_rep = plan_ci(
            &dir,
            &CiPlanOptions {
                base: Some(String::from("HEAD~1")),
                head: Some(String::from("HEAD")),
                ..CiPlanOptions::default()
            },
        );
        assert!(fallback_rep.scopes.run_rust);
        let _ = plan_ci(
            &dir,
            &CiPlanOptions {
                base: Some(String::from("nonexistent-base")),
                head: Some(String::from("HEAD")),
                ..CiPlanOptions::default()
            },
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn evaluates_schedule_gate_skip_fail_fast_and_run() {
        let json = r#"[
            {"databaseId": 10, "headSha": "pending1", "status": "in_progress", "conclusion": ""},
            {"databaseId": 11, "headSha": "good1", "status": "completed", "conclusion": "success"},
            {"databaseId": 12, "headSha": "bad1", "status": "completed", "conclusion": "failure"}
        ]"#;
        let skip = evaluate_schedule_gate("good1", json).ok();
        assert!(skip.as_ref().is_some_and(|r| {
            r.action == "skip"
                && !r.should_run
                && !r.fail_fast
                && r.prev_good_sha.as_deref() == Some("good1")
                && r.to_json().contains("\"action\":\"skip\"")
                && r.format_text().contains("action=skip")
        }));
        let fail = evaluate_schedule_gate("bad1", json).ok();
        assert!(fail.as_ref().is_some_and(|r| {
            r.action == "fail-fast"
                && !r.should_run
                && r.fail_fast
                && r.prev_good_sha.as_deref() == Some("good1")
        }));
        let run = evaluate_schedule_gate("newsha", json).ok();
        assert!(run.as_ref().is_some_and(|r| {
            r.action == "run" && r.should_run && !r.fail_fast && r.matched_run_id.is_none()
        }));
        let ns_dir = temp_dir("ns");
        let no_suites_cfg = "[project]\nname = \"ns\"\nschema_version = 1\n[[gate]]\nname = \"rs\"\ntier = \"0\"\ncommand = \"true\"\npaths = [\"*.rs\"]\n";
        let _ = fs::write(ns_dir.join("ratchet.toml"), no_suites_cfg);
        let ns_rep = plan_ci(
            &ns_dir,
            &CiPlanOptions {
                changed_override: Some(vec![String::from("main.rs")]),
                ..CiPlanOptions::default()
            },
        );
        assert_eq!(ns_rep.bite.work_units, 1);
        assert_eq!(ns_rep.suite.work_units, 1);
        let _ = fs::remove_dir_all(&ns_dir);

        let wrapped = r#"{"workflow_runs":[{"id":99,"head_sha":"wsha","status":"completed","conclusion":"success"},{"id":"str-id","head_sha":"ssha","status":"completed","conclusion":"success"},{"head_sha":"noid","status":"completed","conclusion":"success"}]}"#;
        assert!(
            evaluate_schedule_gate("wsha", wrapped)
                .is_ok_and(|r| r.action == "skip" && r.matched_run_id.as_deref() == Some("99"))
        );
        assert!(
            evaluate_schedule_gate("ssha", wrapped)
                .is_ok_and(|r| r.matched_run_id.as_deref() == Some("str-id"))
        );
        assert!(
            evaluate_schedule_gate("noid", wrapped)
                .is_ok_and(|r| r.matched_run_id.as_deref() == Some("unknown"))
        );
        assert!(evaluate_schedule_gate("x", "not-json").is_err());
        assert!(evaluate_schedule_gate("x", "{}").is_err());
    }
}
