use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use crate::adopt::{
    AdoptError, AdoptOptions, AdoptReport, BITES_REGISTRY_REL, DEFAULT_TIER0_SECONDS,
    DEFAULT_TIER1_SECONDS, GUARDS_MANIFEST_REL, adopt_instant_floor,
};
use crate::config::{CONFIG_FILENAME, ConfigError, RatchetConfig, glob_matches};
use crate::json::{JsonValue, parse_json};
use crate::runner::{CheckFilter, CommandExecutor, run_gates};
use crate::toml::{TomlValue, escape_toml_string, format_float, parse_toml};

pub const SHADOW_BASELINE_REL: &str = ".ratchet/shadow-baseline.toml";
pub const SHADOW_LOG_REL: &str = ".ratchet/shadow-log.jsonl";
pub const SHADOW_ENFORCE_PR_REL: &str = ".ratchet/enforce-pr.md";
pub const THRESHOLDS_REL: &str = "quality/thresholds.toml";
pub const EVENTS_TSV_REL: &str = ".ratchet/events.tsv";
pub const SHADOW_MODE_OPT_IN: &str = "shadow_mode";
pub const DEFAULT_ENFORCE_BRANCH: &str = "ratchet/enforce";

const CYCLOMATIC_HEADROOM: u64 = 2;
const MIN_CYCLOMATIC_BASELINE: u64 = 10;
const TOP_GUARD_RULES_LIMIT: usize = 10;

const IGNORED_DIRS: [&str; 11] = [
    ".git",
    "target",
    ".venv",
    "venv",
    "node_modules",
    "__pycache__",
    ".ratchet",
    "guards",
    "quality",
    "dist",
    "build",
];

const SOURCE_EXTENSIONS: [&str; 22] = [
    "py", "rs", "ts", "tsx", "js", "jsx", "mjs", "cjs", "go", "java", "kt", "rb", "c", "cc", "cpp",
    "h", "hpp", "cs", "php", "swift", "zig", "ex",
];

const SUPPRESSION_MARKERS: [&str; 9] = [
    "noqa",
    "type: ignore",
    "#[allow(",
    "lint-disable",
    "@ts-ignore",
    "@ts-expect-error",
    "nolint",
    "pragma: no cover",
    "suppresswarnings",
];

const BRANCH_KEYWORDS: [&str; 12] = [
    "if", "elif", "for", "while", "match", "switch", "case", "catch", "except", "when", "and", "or",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShadowError {
    Io(String),
    Adopt(AdoptError),
    Config(ConfigError),
    Validation(String),
    Git(String),
}

impl fmt::Display for ShadowError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(msg) => write!(f, "shadow I/O error: {msg}"),
            Self::Adopt(err) => write!(f, "{err}"),
            Self::Config(err) => write!(f, "{err}"),
            Self::Validation(msg) => write!(f, "shadow validation error: {msg}"),
            Self::Git(msg) => write!(f, "shadow git error: {msg}"),
        }
    }
}

impl std::error::Error for ShadowError {}

#[derive(Debug, Clone, PartialEq)]
pub struct ShadowBaseline {
    pub mode: String,
    pub coverage_pct: f64,
    pub coverage_source: String,
    pub max_cyclomatic: u64,
    pub suppressions: u64,
    pub legacy_prose_comments: u64,
    pub test_count: u64,
    pub source_files: u64,
}

impl ShadowBaseline {
    #[must_use]
    pub fn to_toml(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "mode = {}", escape_toml_string(&self.mode));
        let _ = writeln!(out, "coverage_pct = {}", format_float(self.coverage_pct));
        let _ = writeln!(
            out,
            "coverage_source = {}",
            escape_toml_string(&self.coverage_source)
        );
        let _ = writeln!(out, "max_cyclomatic = {}", self.max_cyclomatic);
        let _ = writeln!(out, "suppressions = {}", self.suppressions);
        let _ = writeln!(
            out,
            "legacy_prose_comments = {}",
            self.legacy_prose_comments
        );
        let _ = writeln!(out, "test_count = {}", self.test_count);
        let _ = writeln!(out, "source_files = {}", self.source_files);
        out
    }

    #[allow(clippy::missing_errors_doc)]
    pub fn from_toml(text: &str) -> Result<Self, ShadowError> {
        let root = parse_toml(text)
            .map_err(|e| ShadowError::Validation(format!("invalid shadow baseline TOML: {e}")))?;
        let mode = root
            .get("mode")
            .and_then(TomlValue::as_str)
            .unwrap_or("shadow")
            .to_owned();
        let coverage_pct = root
            .get("coverage_pct")
            .and_then(TomlValue::as_f64)
            .unwrap_or(0.0);
        let coverage_source = root
            .get("coverage_source")
            .and_then(TomlValue::as_str)
            .unwrap_or("default")
            .to_owned();
        let max_cyclomatic = read_u64_toml(&root, "max_cyclomatic", MIN_CYCLOMATIC_BASELINE);
        let suppressions = read_u64_toml(&root, "suppressions", 0);
        let legacy_prose_comments = read_u64_toml(&root, "legacy_prose_comments", 0);
        let test_count = read_u64_toml(&root, "test_count", 0);
        let source_files = read_u64_toml(&root, "source_files", 0);
        Ok(Self {
            mode,
            coverage_pct: round1(coverage_pct),
            coverage_source,
            max_cyclomatic,
            suppressions,
            legacy_prose_comments,
            test_count,
            source_files,
        })
    }

    #[must_use]
    pub fn to_json_value(&self) -> JsonValue {
        JsonValue::Object(vec![
            (String::from("mode"), JsonValue::Str(self.mode.clone())),
            (
                String::from("coverage_pct"),
                JsonValue::Float(format_float(round1(self.coverage_pct))),
            ),
            (
                String::from("coverage_source"),
                JsonValue::Str(self.coverage_source.clone()),
            ),
            (
                String::from("max_cyclomatic"),
                JsonValue::U64(self.max_cyclomatic),
            ),
            (
                String::from("suppressions"),
                JsonValue::U64(self.suppressions),
            ),
            (
                String::from("legacy_prose_comments"),
                JsonValue::U64(self.legacy_prose_comments),
            ),
            (String::from("test_count"), JsonValue::U64(self.test_count)),
            (
                String::from("source_files"),
                JsonValue::U64(self.source_files),
            ),
        ])
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ShadowAdoptOptions {
    pub pack_id: Option<String>,
    pub apply: bool,
    pub force: bool,
    pub coverage: Option<f64>,
    pub max_cyclomatic: Option<u64>,
    pub test_count: Option<u64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ShadowAdoptReport {
    pub adopt: AdoptReport,
    pub baseline: ShadowBaseline,
    pub baseline_toml: String,
    pub thresholds_toml: String,
    pub written_paths: Vec<PathBuf>,
}

impl ShadowAdoptReport {
    #[must_use]
    pub fn to_json(&self) -> String {
        let written = self
            .written_paths
            .iter()
            .map(|p| JsonValue::Str(p.display().to_string()))
            .collect();
        let selected = self
            .adopt
            .selected_pack
            .as_ref()
            .map_or(JsonValue::Null, |id| JsonValue::Str(id.clone()));
        let fallback = self
            .adopt
            .fallback
            .as_ref()
            .map_or(JsonValue::Null, |fb| JsonValue::Str(fb.clone()));
        let gates = self
            .adopt
            .config
            .gates
            .iter()
            .map(|g| JsonValue::Str(g.name.clone()))
            .collect();
        JsonValue::Object(vec![
            (String::from("mode"), JsonValue::Str(String::from("shadow"))),
            (String::from("selected_pack"), selected),
            (String::from("fallback"), fallback),
            (String::from("applied"), JsonValue::Bool(self.adopt.applied)),
            (String::from("gates"), JsonValue::Array(gates)),
            (String::from("baseline"), self.baseline.to_json_value()),
            (String::from("written_paths"), JsonValue::Array(written)),
            (
                String::from("toml"),
                JsonValue::Str(self.adopt.toml.clone()),
            ),
        ])
        .to_json()
    }

    #[must_use]
    pub fn format_text(&self) -> String {
        let mut out = String::new();
        let source = self
            .adopt
            .selected_pack
            .as_deref()
            .or(self.adopt.fallback.as_deref())
            .unwrap_or("stack-neutral");
        let action = if self.adopt.applied {
            "adopted shadow mode"
        } else {
            "dry-run shadow mode"
        };
        let _ = writeln!(
            out,
            "{action} (pack={source}, coverage={}%, max_cyclomatic={}, suppressions={}, legacy_prose_comments={}, tests={})",
            format_float(self.baseline.coverage_pct),
            self.baseline.max_cyclomatic,
            self.baseline.suppressions,
            self.baseline.legacy_prose_comments,
            self.baseline.test_count
        );
        for path in &self.written_paths {
            let _ = writeln!(out, "wrote {}", path.display());
        }
        out
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShadowViolation {
    pub category: String,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShadowEvalRecord {
    pub commit: String,
    pub branch: String,
    pub passed: bool,
    pub violations: Vec<ShadowViolation>,
    pub guard_hits: Vec<String>,
    pub tier0_ms: u64,
    pub tier1_ms: u64,
    pub flaky_checks: Vec<String>,
}

impl ShadowEvalRecord {
    #[must_use]
    pub fn to_json(&self) -> String {
        let violations = self
            .violations
            .iter()
            .map(|v| {
                JsonValue::Object(vec![
                    (String::from("category"), JsonValue::Str(v.category.clone())),
                    (String::from("detail"), JsonValue::Str(v.detail.clone())),
                ])
            })
            .collect();
        let guard_hits = self
            .guard_hits
            .iter()
            .cloned()
            .map(JsonValue::Str)
            .collect();
        let flaky = self
            .flaky_checks
            .iter()
            .cloned()
            .map(JsonValue::Str)
            .collect();
        JsonValue::Object(vec![
            (String::from("commit"), JsonValue::Str(self.commit.clone())),
            (String::from("branch"), JsonValue::Str(self.branch.clone())),
            (String::from("passed"), JsonValue::Bool(self.passed)),
            (String::from("violations"), JsonValue::Array(violations)),
            (String::from("guard_hits"), JsonValue::Array(guard_hits)),
            (String::from("tier0_ms"), JsonValue::U64(self.tier0_ms)),
            (String::from("tier1_ms"), JsonValue::U64(self.tier1_ms)),
            (String::from("flaky_checks"), JsonValue::Array(flaky)),
        ])
        .to_json()
    }

    #[allow(clippy::missing_errors_doc)]
    pub fn from_json(line: &str) -> Result<Self, ShadowError> {
        let val = parse_json(line)
            .map_err(|e| ShadowError::Validation(format!("invalid shadow log JSON: {e}")))?;
        let commit = val
            .get("commit")
            .and_then(JsonValue::as_str)
            .unwrap_or("unknown")
            .to_owned();
        let branch = val
            .get("branch")
            .and_then(JsonValue::as_str)
            .unwrap_or("local")
            .to_owned();
        let passed = val
            .get("passed")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false);
        let mut violations = Vec::new();
        if let Some(items) = val.get("violations").and_then(JsonValue::as_array) {
            for item in items {
                let category = item
                    .get("category")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("unknown")
                    .to_owned();
                let detail = item
                    .get("detail")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("")
                    .to_owned();
                violations.push(ShadowViolation { category, detail });
            }
        }
        let guard_hits = json_string_list(&val, "guard_hits");
        let tier0_ms = val.get("tier0_ms").and_then(JsonValue::as_u64).unwrap_or(0);
        let tier1_ms = val.get("tier1_ms").and_then(JsonValue::as_u64).unwrap_or(0);
        let flaky_checks = json_string_list(&val, "flaky_checks");
        Ok(Self {
            commit,
            branch,
            passed,
            violations,
            guard_hits,
            tier0_ms,
            tier1_ms,
            flaky_checks,
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShadowReportOptions {
    pub since_commits: usize,
    pub eval: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TierHeadroom {
    pub tier: String,
    pub ceiling_ms: u64,
    pub max_elapsed_ms: u64,
    pub avg_elapsed_ms: u64,
    pub headroom_pct: f64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuardHitStat {
    pub rule_id: String,
    pub count: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ShadowReport {
    pub mode: String,
    pub evaluated_count: u64,
    pub would_auto_merge_count: u64,
    pub would_auto_merge_pct: f64,
    pub would_catch_count: u64,
    pub would_catch_breakdown: BTreeMap<String, u64>,
    pub guard_hits_count: u64,
    pub top_guard_rules: Vec<GuardHitStat>,
    pub ceiling_headroom: Vec<TierHeadroom>,
    pub baseline: ShadowBaseline,
}

impl ShadowReport {
    #[must_use]
    pub fn to_json_value(&self) -> JsonValue {
        let breakdown = self
            .would_catch_breakdown
            .iter()
            .map(|(k, v)| (k.clone(), JsonValue::U64(*v)))
            .collect();
        let top_rules = self
            .top_guard_rules
            .iter()
            .map(|stat| {
                JsonValue::Object(vec![
                    (
                        String::from("rule_id"),
                        JsonValue::Str(stat.rule_id.clone()),
                    ),
                    (String::from("count"), JsonValue::U64(stat.count)),
                ])
            })
            .collect();
        let headroom = self
            .ceiling_headroom
            .iter()
            .map(|tier| {
                JsonValue::Object(vec![
                    (String::from("tier"), JsonValue::Str(tier.tier.clone())),
                    (String::from("ceiling_ms"), JsonValue::U64(tier.ceiling_ms)),
                    (
                        String::from("max_elapsed_ms"),
                        JsonValue::U64(tier.max_elapsed_ms),
                    ),
                    (
                        String::from("avg_elapsed_ms"),
                        JsonValue::U64(tier.avg_elapsed_ms),
                    ),
                    (
                        String::from("headroom_pct"),
                        JsonValue::Float(format_float(round1(tier.headroom_pct))),
                    ),
                ])
            })
            .collect();
        JsonValue::Object(vec![
            (String::from("mode"), JsonValue::Str(self.mode.clone())),
            (
                String::from("evaluated_count"),
                JsonValue::U64(self.evaluated_count),
            ),
            (
                String::from("would_auto_merge"),
                JsonValue::Object(vec![
                    (
                        String::from("count"),
                        JsonValue::U64(self.would_auto_merge_count),
                    ),
                    (
                        String::from("percentage"),
                        JsonValue::Float(format_float(round1(self.would_auto_merge_pct))),
                    ),
                ]),
            ),
            (
                String::from("would_catch"),
                JsonValue::Object(vec![
                    (
                        String::from("count"),
                        JsonValue::U64(self.would_catch_count),
                    ),
                    (String::from("breakdown"), JsonValue::Object(breakdown)),
                ]),
            ),
            (
                String::from("guard_hits"),
                JsonValue::Object(vec![
                    (String::from("count"), JsonValue::U64(self.guard_hits_count)),
                    (String::from("top_rules"), JsonValue::Array(top_rules)),
                ]),
            ),
            (String::from("ceiling_headroom"), JsonValue::Array(headroom)),
            (String::from("baseline"), self.baseline.to_json_value()),
        ])
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        self.to_json_value().to_json()
    }

    #[must_use]
    pub fn format_text(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "ratchet shadow-report (mode={}, evaluated={})",
            self.mode, self.evaluated_count
        );
        let _ = writeln!(
            out,
            "  would_auto_merge: {}/{} ({}%)",
            self.would_auto_merge_count,
            self.evaluated_count,
            format_float(self.would_auto_merge_pct)
        );
        let _ = writeln!(out, "  would_catch: {}", self.would_catch_count);
        for (cat, cnt) in &self.would_catch_breakdown {
            let _ = writeln!(out, "    - {cat}: {cnt}");
        }
        let _ = writeln!(out, "  guard_hits: {}", self.guard_hits_count);
        for stat in &self.top_guard_rules {
            let _ = writeln!(out, "    - {}: {}", stat.rule_id, stat.count);
        }
        let _ = writeln!(out, "  ceiling_headroom:");
        for tier in &self.ceiling_headroom {
            let _ = writeln!(
                out,
                "    - {}: max {}ms / ceiling {}ms ({}% headroom)",
                tier.tier,
                tier.max_elapsed_ms,
                tier.ceiling_ms,
                format_float(tier.headroom_pct)
            );
        }
        let _ = writeln!(
            out,
            "  baseline: coverage={}% ({}), max_cyclomatic={}, suppressions={}, legacy_prose_comments={}, tests={}",
            format_float(self.baseline.coverage_pct),
            self.baseline.coverage_source,
            self.baseline.max_cyclomatic,
            self.baseline.suppressions,
            self.baseline.legacy_prose_comments,
            self.baseline.test_count
        );
        out
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EnforceOptions {
    pub branch: Option<String>,
    pub apply: bool,
    pub dry_run: bool,
    pub open_pr: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EnforceReport {
    pub applied: bool,
    pub branch: String,
    pub branch_created: bool,
    pub pr_opened: bool,
    pub pr_title: String,
    pub pr_body: String,
    pub pr_body_path: Option<PathBuf>,
    pub updated_toml: String,
    pub baseline: ShadowBaseline,
    pub evidence: ShadowReport,
    pub written_paths: Vec<PathBuf>,
}

impl EnforceReport {
    #[must_use]
    pub fn to_json(&self) -> String {
        let written = self
            .written_paths
            .iter()
            .map(|p| JsonValue::Str(p.display().to_string()))
            .collect();
        let pr_body_path = self
            .pr_body_path
            .as_ref()
            .map_or(JsonValue::Null, |p| JsonValue::Str(p.display().to_string()));
        JsonValue::Object(vec![
            (String::from("applied"), JsonValue::Bool(self.applied)),
            (String::from("branch"), JsonValue::Str(self.branch.clone())),
            (
                String::from("branch_created"),
                JsonValue::Bool(self.branch_created),
            ),
            (String::from("pr_opened"), JsonValue::Bool(self.pr_opened)),
            (
                String::from("pr_title"),
                JsonValue::Str(self.pr_title.clone()),
            ),
            (
                String::from("pr_body"),
                JsonValue::Str(self.pr_body.clone()),
            ),
            (String::from("pr_body_path"), pr_body_path),
            (String::from("baseline"), self.baseline.to_json_value()),
            (String::from("evidence"), self.evidence.to_json_value()),
            (String::from("written_paths"), JsonValue::Array(written)),
        ])
        .to_json()
    }

    #[must_use]
    pub fn format_text(&self) -> String {
        let mut out = String::new();
        let mode = if self.applied { "enforced" } else { "dry-run" };
        let _ = writeln!(
            out,
            "ratchet enforce: {mode} (branch={}, baseline_coverage={}%)",
            self.branch,
            format_float(self.baseline.coverage_pct)
        );
        let _ = writeln!(out, "pr_title: {}", self.pr_title);
        for path in &self.written_paths {
            let _ = writeln!(out, "wrote {}", path.display());
        }
        if !self.applied {
            let _ = writeln!(out, "\n{}", self.pr_body);
        }
        out
    }
}

fn round1(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

fn read_u64_toml(root: &BTreeMap<String, TomlValue>, key: &str, default: u64) -> u64 {
    root.get(key)
        .and_then(TomlValue::as_i64)
        .and_then(|v| u64::try_from(v).ok())
        .unwrap_or(default)
}

fn json_string_list(val: &JsonValue, key: &str) -> Vec<String> {
    val.get(key)
        .and_then(JsonValue::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(JsonValue::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

#[allow(clippy::needless_pass_by_value)]
fn io_err(err: std::io::Error) -> ShadowError {
    ShadowError::Io(err.to_string())
}

fn write_in_dir(dir: &Path, filename: &str, content: &str) -> Result<PathBuf, ShadowError> {
    fs::create_dir_all(dir).map_err(io_err)?;
    let path = dir.join(filename);
    fs::write(&path, content).map_err(io_err)?;
    Ok(path)
}

fn is_source_file(rel: &str) -> bool {
    let Some(ext) = Path::new(rel).extension().and_then(|e| e.to_str()) else {
        return false;
    };
    let lower = ext.to_ascii_lowercase();
    SOURCE_EXTENSIONS.contains(&lower.as_str())
}

fn is_test_path(rel: &str) -> bool {
    let lower = rel.to_ascii_lowercase();
    lower.starts_with("tests/")
        || lower.contains("/tests/")
        || lower.starts_with("test/")
        || lower.contains("/test/")
        || lower.contains("_test.")
        || lower.contains(".test.")
        || lower.contains(".spec.")
        || Path::new(&lower)
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("test_"))
}

fn collect_source_files_inner(dir: &Path, prefix: &str, out: &mut Vec<String>) {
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
            if IGNORED_DIRS.contains(&name.as_str()) {
                continue;
            }
            let next_prefix = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            collect_source_files_inner(&path, &next_prefix, out);
        } else {
            let rel = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            if is_source_file(&rel) {
                out.push(rel);
            }
        }
    }
}

fn collect_source_files(root: &Path) -> Vec<String> {
    let mut files = Vec::new();
    collect_source_files_inner(root, "", &mut files);
    files.sort();
    files
}

fn extract_xml_attr(text: &str, attr: &str) -> Option<f64> {
    let needle = format!("{attr}=\"");
    let start = text.find(&needle)? + needle.len();
    let rest = &text[start..];
    let end = rest.find('"')?;
    rest[..end].parse::<f64>().ok().filter(|v| v.is_finite())
}

fn parse_coverage_xml(text: &str) -> Option<f64> {
    if let Some(rate) = extract_xml_attr(text, "line-rate") {
        let pct = if rate <= 1.0 { rate * 100.0 } else { rate };
        return Some(round1(pct.clamp(0.0, 100.0)));
    }
    let valid = extract_xml_attr(text, "lines-valid")?;
    let covered = extract_xml_attr(text, "lines-covered")?;
    if valid > 0.0 {
        Some(round1(((covered / valid) * 100.0).clamp(0.0, 100.0)))
    } else {
        None
    }
}

#[allow(clippy::cast_precision_loss)]
fn parse_lcov_info(text: &str) -> Option<f64> {
    let mut found: u64 = 0;
    let mut hit: u64 = 0;
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("LF:")
            && let Ok(n) = rest.trim().parse::<u64>()
        {
            found = found.saturating_add(n);
        } else if let Some(rest) = trimmed.strip_prefix("LH:")
            && let Ok(n) = rest.trim().parse::<u64>()
        {
            hit = hit.saturating_add(n);
        }
    }
    if found > 0 {
        Some(round1(
            ((hit as f64 / found as f64) * 100.0).clamp(0.0, 100.0),
        ))
    } else {
        None
    }
}

fn parse_coverage_json(text: &str) -> Option<f64> {
    let val = parse_json(text).ok()?;
    let pct = val
        .get("totals")
        .and_then(|t| t.get("percent_covered"))
        .and_then(JsonValue::as_f64)
        .or_else(|| {
            val.get("total")
                .and_then(|t| t.get("lines"))
                .and_then(|l| l.get("pct"))
                .and_then(JsonValue::as_f64)
        })
        .or_else(|| val.get("coverage_pct").and_then(JsonValue::as_f64))
        .or_else(|| val.get("line_coverage").and_then(JsonValue::as_f64))?;
    Some(round1(pct.clamp(0.0, 100.0)))
}

fn detect_coverage(repo_dir: &Path) -> (f64, String) {
    let xml_path = repo_dir.join("coverage.xml");
    if let Ok(text) = fs::read_to_string(&xml_path)
        && let Some(pct) = parse_coverage_xml(&text)
    {
        return (pct, String::from("coverage.xml"));
    }
    let lcov_path = repo_dir.join("lcov.info");
    if let Ok(text) = fs::read_to_string(&lcov_path)
        && let Some(pct) = parse_lcov_info(&text)
    {
        return (pct, String::from("lcov.info"));
    }
    let json_path = repo_dir.join("coverage.json");
    if let Ok(text) = fs::read_to_string(&json_path)
        && let Some(pct) = parse_coverage_json(&text)
    {
        return (pct, String::from("coverage.json"));
    }
    (0.0, String::from("default"))
}

fn line_has_suppression(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    SUPPRESSION_MARKERS.iter().any(|m| lower.contains(m))
}

fn is_standalone_prose_comment(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with("#!") || line_has_suppression(trimmed) {
        return false;
    }
    if trimmed.starts_with("#[") {
        return false;
    }
    trimmed.starts_with('#')
        || trimmed.starts_with("//")
        || trimmed.starts_with("/*")
        || trimmed.starts_with("* ")
}

fn is_function_header(trimmed: &str) -> bool {
    trimmed.starts_with("fn ")
        || trimmed.starts_with("pub fn ")
        || trimmed.starts_with("async fn ")
        || trimmed.starts_with("def ")
        || trimmed.starts_with("async def ")
        || trimmed.starts_with("func ")
        || trimmed.starts_with("function ")
        || trimmed.contains("=> {")
}

fn count_line_branches(line: &str) -> u64 {
    let trimmed = line.trim();
    if trimmed.is_empty() || is_standalone_prose_comment(trimmed) {
        return 0;
    }
    let mut count = 0u64;
    for token in trimmed.split(|c: char| !c.is_ascii_alphanumeric() && c != '_') {
        if BRANCH_KEYWORDS.contains(&token) {
            count += 1;
        }
    }
    if trimmed.contains("&&") {
        count += 1;
    }
    if trimmed.contains("||") {
        count += 1;
    }
    if trimmed.contains(" ? ") {
        count += 1;
    }
    count
}

fn max_cyclomatic_in_text(text: &str) -> u64 {
    let mut max_cc = 1u64;
    let mut current = 1u64;
    let mut saw_fn = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if is_function_header(trimmed) {
            if saw_fn && current > max_cc {
                max_cc = current;
            }
            saw_fn = true;
            current = 1;
        }
        current = current.saturating_add(count_line_branches(line));
    }
    if current > max_cc {
        max_cc = current;
    }
    max_cc
}

fn count_tests_in_text(text: &str) -> u64 {
    let mut count = 0u64;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("def test_")
            || trimmed.starts_with("async def test_")
            || trimmed.starts_with("#[test]")
            || trimmed.starts_with("#[tokio::test]")
            || trimmed.starts_with("func Test")
            || trimmed.starts_with("it(")
            || trimmed.starts_with("test(")
            || trimmed.starts_with("@Test")
        {
            count += 1;
        }
    }
    count
}

struct RepoScan {
    source_files: u64,
    observed_max_cyclomatic: u64,
    suppressions: u64,
    legacy_prose_comments: u64,
    test_count: u64,
    coverage_pct: f64,
    coverage_source: String,
}

fn scan_repo_metrics(repo_dir: &Path) -> RepoScan {
    let files = collect_source_files(repo_dir);
    let mut observed_max = 1u64;
    let mut suppressions = 0u64;
    let mut legacy_prose = 0u64;
    let mut test_count = 0u64;
    for rel in &files {
        let Ok(text) = fs::read_to_string(repo_dir.join(rel)) else {
            continue;
        };
        let cc = max_cyclomatic_in_text(&text);
        if cc > observed_max {
            observed_max = cc;
        }
        for line in text.lines() {
            if line_has_suppression(line) {
                suppressions += 1;
            } else if is_standalone_prose_comment(line) {
                legacy_prose += 1;
            }
        }
        if is_test_path(rel) {
            test_count += count_tests_in_text(&text);
        }
    }
    let (coverage_pct, coverage_source) = detect_coverage(repo_dir);
    RepoScan {
        source_files: files.len() as u64,
        observed_max_cyclomatic: observed_max,
        suppressions,
        legacy_prose_comments: legacy_prose,
        test_count,
        coverage_pct,
        coverage_source,
    }
}

#[allow(clippy::missing_errors_doc)]
pub fn scan_baseline(
    repo_dir: &Path,
    options: &ShadowAdoptOptions,
) -> Result<ShadowBaseline, ShadowError> {
    if let Some(cov) = options.coverage
        && (!cov.is_finite() || !(0.0..=100.0).contains(&cov))
    {
        return Err(ShadowError::Validation(String::from(
            "coverage must be a finite number between 0 and 100",
        )));
    }
    if let Some(cc) = options.max_cyclomatic
        && cc == 0
    {
        return Err(ShadowError::Validation(String::from(
            "max_cyclomatic must be at least 1",
        )));
    }
    let metrics = scan_repo_metrics(repo_dir);
    let (coverage_pct, coverage_source) = match options.coverage {
        Some(pct) => (round1(pct), String::from("override")),
        None => (metrics.coverage_pct, metrics.coverage_source),
    };
    let max_cyclomatic = options.max_cyclomatic.unwrap_or_else(|| {
        metrics
            .observed_max_cyclomatic
            .saturating_add(CYCLOMATIC_HEADROOM)
            .max(MIN_CYCLOMATIC_BASELINE)
    });
    let test_count = options.test_count.unwrap_or(metrics.test_count);
    Ok(ShadowBaseline {
        mode: String::from("shadow"),
        coverage_pct,
        coverage_source,
        max_cyclomatic,
        suppressions: metrics.suppressions,
        legacy_prose_comments: metrics.legacy_prose_comments,
        test_count,
        source_files: metrics.source_files,
    })
}

#[must_use]
pub fn render_thresholds_toml(baseline: &ShadowBaseline) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "[coverage]");
    let _ = writeln!(out, "baseline = {}", format_float(baseline.coverage_pct));
    let _ = writeln!(out, "\n[tests]");
    let _ = writeln!(out, "min_count = {}", baseline.test_count);
    let _ = writeln!(out, "\n[ceilings.complexity]");
    let _ = writeln!(out, "max_cyclomatic = {}", baseline.max_cyclomatic);
    let _ = writeln!(out, "\n[ceilings.suppressions]");
    let _ = writeln!(out, "max = {}", baseline.suppressions);
    let _ = writeln!(out, "\n[ceilings.comments]");
    let _ = writeln!(out, "legacy_prose = {}", baseline.legacy_prose_comments);
    out
}

#[allow(clippy::cast_precision_loss)]
fn apply_baseline_to_config(cfg: &mut RatchetConfig, baseline: &ShadowBaseline, shadow: bool) {
    cfg.opt_ins.insert(String::from(SHADOW_MODE_OPT_IN), shadow);
    cfg.ceilings
        .thresholds
        .insert(String::from("coverage.baseline"), baseline.coverage_pct);
    cfg.ceilings.thresholds.insert(
        String::from("complexity.max_cyclomatic"),
        baseline.max_cyclomatic as f64,
    );
    cfg.ceilings.thresholds.insert(
        String::from("suppressions.max"),
        baseline.suppressions as f64,
    );
    cfg.ceilings.thresholds.insert(
        String::from("comments.legacy_prose"),
        baseline.legacy_prose_comments as f64,
    );
    cfg.ceilings
        .thresholds
        .insert(String::from("tests.min_count"), baseline.test_count as f64);
}

fn ensure_shadow_log_gitignored(repo_dir: &Path) -> Result<Option<PathBuf>, ShadowError> {
    let gitignore_path = repo_dir.join(".gitignore");
    let existing = fs::read_to_string(&gitignore_path).unwrap_or_default();
    let already_covered = existing.lines().any(|line| {
        let trimmed = line.trim();
        matches!(
            trimmed,
            ".ratchet" | ".ratchet/" | "/.ratchet/" | ".ratchet/shadow-log.jsonl"
        )
    });
    if already_covered {
        return Ok(None);
    }
    let mut updated = existing;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    updated.push_str(".ratchet/shadow-log.jsonl\n");
    write_in_dir(repo_dir, ".gitignore", &updated).map(Some)
}

#[allow(clippy::missing_errors_doc)]
pub fn adopt_shadow(
    repo_dir: &Path,
    registry_dir: &Path,
    options: &ShadowAdoptOptions,
) -> Result<ShadowAdoptReport, ShadowError> {
    let config_path = repo_dir.join(CONFIG_FILENAME);
    if options.apply && !options.force && config_path.exists() {
        return Err(ShadowError::Adopt(AdoptError::AlreadyExists(config_path)));
    }
    let baseline = scan_baseline(repo_dir, options)?;
    let mut adopt = adopt_instant_floor(
        repo_dir,
        registry_dir,
        &AdoptOptions {
            pack_id: options.pack_id.clone(),
            apply: false,
            force: options.force,
        },
    )
    .map_err(ShadowError::Adopt)?;
    apply_baseline_to_config(&mut adopt.config, &baseline, true);
    adopt.toml = adopt.config.to_toml();
    adopt.applied = options.apply;

    let baseline_toml = baseline.to_toml();
    let thresholds_toml = render_thresholds_toml(&baseline);
    let mut written_paths = Vec::new();
    if options.apply {
        written_paths.push(write_in_dir(repo_dir, CONFIG_FILENAME, &adopt.toml)?);
        let manifest_path = repo_dir.join(GUARDS_MANIFEST_REL);
        if options.force || !manifest_path.exists() {
            let guards_dir = repo_dir.join("guards");
            let p = write_in_dir(&guards_dir, "manifest.toml", &adopt.guards_manifest_toml)?;
            written_paths.push(p);
        }
        let bites_path = repo_dir.join(BITES_REGISTRY_REL);
        if options.force || !bites_path.exists() {
            let quality_dir = repo_dir.join("quality");
            let p = write_in_dir(&quality_dir, "bites.toml", &adopt.bites_toml)?;
            written_paths.push(p);
        }
        let thresholds_path = repo_dir.join(THRESHOLDS_REL);
        if options.force || !thresholds_path.exists() {
            let quality_dir = repo_dir.join("quality");
            let p = write_in_dir(&quality_dir, "thresholds.toml", &thresholds_toml)?;
            written_paths.push(p);
        }
        let ratchet_dir = repo_dir.join(".ratchet");
        let base_written = write_in_dir(&ratchet_dir, "shadow-baseline.toml", &baseline_toml)?;
        written_paths.push(base_written);
        let log_path = repo_dir.join(SHADOW_LOG_REL);
        if !log_path.exists() {
            written_paths.push(write_in_dir(&ratchet_dir, "shadow-log.jsonl", "")?);
        }
        if let Some(gi) = ensure_shadow_log_gitignored(repo_dir)? {
            written_paths.push(gi);
        }
        adopt.written_paths.clone_from(&written_paths);
    }

    Ok(ShadowAdoptReport {
        adopt,
        baseline,
        baseline_toml,
        thresholds_toml,
        written_paths,
    })
}

#[allow(clippy::missing_errors_doc)]
pub fn record_shadow_eval(
    repo_dir: &Path,
    record: &ShadowEvalRecord,
) -> Result<PathBuf, ShadowError> {
    let ratchet_dir = repo_dir.join(".ratchet");
    fs::create_dir_all(&ratchet_dir).map_err(io_err)?;
    let path = ratchet_dir.join("shadow-log.jsonl");
    let opened = OpenOptions::new().create(true).append(true).open(&path);
    let mut file = opened.map_err(io_err)?;
    writeln!(file, "{}", record.to_json()).map_err(io_err)?;
    Ok(path)
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn load_baseline(repo_dir: &Path, cfg: &RatchetConfig) -> Result<ShadowBaseline, ShadowError> {
    let path = repo_dir.join(SHADOW_BASELINE_REL);
    if path.is_file() {
        let text = fs::read_to_string(&path).map_err(io_err)?;
        return ShadowBaseline::from_toml(&text);
    }
    let mode = if cfg.opt_ins.get(SHADOW_MODE_OPT_IN) == Some(&true) {
        String::from("shadow")
    } else {
        String::from("enforced")
    };
    let cov = cfg
        .ceilings
        .thresholds
        .get("coverage.baseline")
        .copied()
        .unwrap_or(0.0);
    let max_cc = cfg
        .ceilings
        .thresholds
        .get("complexity.max_cyclomatic")
        .copied()
        .map_or(MIN_CYCLOMATIC_BASELINE, |v| v.max(1.0) as u64);
    let supp = cfg
        .ceilings
        .thresholds
        .get("suppressions.max")
        .copied()
        .map_or(0, |v| v.max(0.0) as u64);
    let comments = cfg
        .ceilings
        .thresholds
        .get("comments.legacy_prose")
        .copied()
        .map_or(0, |v| v.max(0.0) as u64);
    let tests = cfg
        .ceilings
        .thresholds
        .get("tests.min_count")
        .copied()
        .map_or(0, |v| v.max(0.0) as u64);
    Ok(ShadowBaseline {
        mode,
        coverage_pct: round1(cov),
        coverage_source: String::from("config"),
        max_cyclomatic: max_cc,
        suppressions: supp,
        legacy_prose_comments: comments,
        test_count: tests,
        source_files: 0,
    })
}

fn evaluate_tree_against_baseline(
    repo_dir: &Path,
    cfg: &RatchetConfig,
    baseline: &ShadowBaseline,
    executor: &dyn CommandExecutor,
) -> (Vec<ShadowViolation>, Vec<String>, u64, u64) {
    let metrics = scan_repo_metrics(repo_dir);
    let mut violations = Vec::new();
    if metrics.coverage_source != "default" && metrics.coverage_pct + 1e-6 < baseline.coverage_pct {
        violations.push(ShadowViolation {
            category: String::from("coverage_drop"),
            detail: format!(
                "coverage dropped to {}% (baseline {}%)",
                format_float(metrics.coverage_pct),
                format_float(baseline.coverage_pct)
            ),
        });
    }
    if metrics.observed_max_cyclomatic > baseline.max_cyclomatic {
        violations.push(ShadowViolation {
            category: String::from("complexity_spike"),
            detail: format!(
                "max cyclomatic {} exceeded baseline {}",
                metrics.observed_max_cyclomatic, baseline.max_cyclomatic
            ),
        });
    }
    if metrics.suppressions > baseline.suppressions {
        violations.push(ShadowViolation {
            category: String::from("new_suppressions"),
            detail: format!(
                "suppressions increased to {} (baseline {})",
                metrics.suppressions, baseline.suppressions
            ),
        });
    }
    if metrics.test_count < baseline.test_count {
        violations.push(ShadowViolation {
            category: String::from("failing_check"),
            detail: format!(
                "test count dropped to {} (baseline {})",
                metrics.test_count, baseline.test_count
            ),
        });
    }

    let check = run_gates(
        cfg,
        repo_dir,
        &CheckFilter {
            tiers: vec![String::from("0"), String::from("1")],
            ..CheckFilter::default()
        },
        executor,
    );
    let mut tier0_ms = 0u64;
    let mut tier1_ms = 0u64;
    let mut flaky_checks = Vec::new();
    for res in &check.results {
        if res.tier == "0" {
            tier0_ms = tier0_ms.saturating_add(res.duration_ms);
        } else {
            tier1_ms = tier1_ms.saturating_add(res.duration_ms);
        }
        if !res.passed {
            let retry = executor.run_shell(&res.command, repo_dir);
            if retry.exit_code == 0 {
                flaky_checks.push(res.name.clone());
                violations.push(ShadowViolation {
                    category: String::from("flaky_check"),
                    detail: format!("gate '{}' failed then passed on retry", res.name),
                });
            } else {
                violations.push(ShadowViolation {
                    category: String::from("failing_check"),
                    detail: format!("gate '{}' exited with {}", res.name, res.exit_code),
                });
            }
        }
    }
    (violations, flaky_checks, tier0_ms, tier1_ms)
}

fn find_guard_hits_for_files(cfg: &RatchetConfig, files: &[String]) -> Vec<String> {
    let mut hits = BTreeSet::new();
    for file in files {
        for guard in &cfg.guards {
            if guard.paths.iter().any(|p| glob_matches(p, file)) {
                hits.insert(format!("guard:{}", guard.name));
            }
        }
    }
    hits.into_iter().collect()
}

fn current_branch_name(repo_dir: &Path, executor: &dyn CommandExecutor) -> String {
    let out = executor.run_program("git", &["rev-parse", "--abbrev-ref", "HEAD"], repo_dir);
    let trimmed = out.stdout.trim();
    if out.exit_code == 0 && !trimmed.is_empty() {
        trimmed.to_owned()
    } else {
        String::from("local")
    }
}

fn recent_commits(repo_dir: &Path, limit: usize, executor: &dyn CommandExecutor) -> Vec<String> {
    if limit == 0 {
        return Vec::new();
    }
    let count = limit.to_string();
    let out = executor.run_program("git", &["log", "-n", &count, "--format=%H"], repo_dir);
    if out.exit_code != 0 {
        return Vec::new();
    }
    out.stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect()
}

fn commit_changed_files(repo_dir: &Path, sha: &str, executor: &dyn CommandExecutor) -> Vec<String> {
    let out = executor.run_program(
        "git",
        &["diff-tree", "--no-commit-id", "--name-only", "-r", sha],
        repo_dir,
    );
    if out.exit_code != 0 {
        return Vec::new();
    }
    out.stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect()
}

fn commit_added_suppressions(repo_dir: &Path, sha: &str, executor: &dyn CommandExecutor) -> u64 {
    let out = executor.run_program("git", &["show", "--format=", "-U0", sha], repo_dir);
    if out.exit_code != 0 {
        return 0;
    }
    out.stdout
        .lines()
        .filter(|line| line.starts_with('+') && !line.starts_with("+++"))
        .filter(|line| line_has_suppression(&line[1..]))
        .count() as u64
}

#[allow(clippy::missing_errors_doc)]
pub fn evaluate_shadow(
    repo_dir: &Path,
    since_commits: usize,
    executor: &dyn CommandExecutor,
) -> Result<Vec<ShadowEvalRecord>, ShadowError> {
    let cfg = RatchetConfig::load(&repo_dir.join(CONFIG_FILENAME)).map_err(ShadowError::Config)?;
    let baseline = load_baseline(repo_dir, &cfg)?;
    let branch = current_branch_name(repo_dir, executor);
    let (tree_violations, flaky_checks, tier0_ms, tier1_ms) =
        evaluate_tree_against_baseline(repo_dir, &cfg, &baseline, executor);
    let commits = recent_commits(repo_dir, since_commits, executor);
    let mut records = Vec::new();

    if commits.is_empty() {
        let record = ShadowEvalRecord {
            commit: String::from("working-tree"),
            branch,
            passed: tree_violations.is_empty(),
            violations: tree_violations,
            guard_hits: Vec::new(),
            tier0_ms,
            tier1_ms,
            flaky_checks,
        };
        record_shadow_eval(repo_dir, &record)?;
        records.push(record);
        return Ok(records);
    }

    for (idx, sha) in commits.iter().enumerate() {
        let touched = commit_changed_files(repo_dir, sha, executor);
        let guard_hits = find_guard_hits_for_files(&cfg, &touched);
        let mut violations = Vec::new();
        for hit in &guard_hits {
            violations.push(ShadowViolation {
                category: String::from("guard_hit"),
                detail: format!("commit {sha} touched {hit}"),
            });
        }
        let (rec_t0, rec_t1, rec_flaky) = if idx == 0 {
            violations.extend(tree_violations.clone());
            (tier0_ms, tier1_ms, flaky_checks.clone())
        } else {
            let added_supp = commit_added_suppressions(repo_dir, sha, executor);
            if added_supp > 0 {
                violations.push(ShadowViolation {
                    category: String::from("new_suppressions"),
                    detail: format!("commit {sha} added {added_supp} suppression(s)"),
                });
            }
            (0, 0, Vec::new())
        };
        let record = ShadowEvalRecord {
            commit: sha.clone(),
            branch: branch.clone(),
            passed: violations.is_empty(),
            violations,
            guard_hits,
            tier0_ms: rec_t0,
            tier1_ms: rec_t1,
            flaky_checks: rec_flaky,
        };
        record_shadow_eval(repo_dir, &record)?;
        records.push(record);
    }
    Ok(records)
}

fn read_shadow_log(repo_dir: &Path) -> Result<Vec<ShadowEvalRecord>, ShadowError> {
    let path = repo_dir.join(SHADOW_LOG_REL);
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let text = fs::read_to_string(&path).map_err(io_err)?;
    let mut records = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        records.push(ShadowEvalRecord::from_json(trimmed)?);
    }
    Ok(records)
}

fn read_events_guard_hits(repo_dir: &Path) -> Vec<String> {
    let path = repo_dir.join(EVENTS_TSV_REL);
    let Ok(text) = fs::read_to_string(&path) else {
        return Vec::new();
    };
    let mut hits = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("date\t") {
            continue;
        }
        let cols: Vec<&str> = trimmed.split('\t').collect();
        if cols.len() >= 3 {
            let event = cols[1].trim();
            let sign = cols[2].trim();
            if matches!(event, "guard" | "guard_hit" | "deny") || sign.starts_with("guard:") {
                hits.push(sign.to_owned());
            }
        }
    }
    hits
}

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn compute_tier_headroom(tier: &str, ceiling_secs: f64, samples: &[u64]) -> TierHeadroom {
    let ceiling_ms = (ceiling_secs.max(0.0) * 1000.0).round() as u64;
    let max_elapsed_ms = samples.iter().copied().max().unwrap_or(0);
    let avg_elapsed_ms = if samples.is_empty() {
        0
    } else {
        samples.iter().copied().sum::<u64>() / (samples.len() as u64)
    };
    let headroom_pct = if ceiling_ms == 0 {
        0.0
    } else {
        let remaining = ceiling_ms.saturating_sub(max_elapsed_ms);
        round1((remaining as f64 / ceiling_ms as f64) * 100.0)
    };
    TierHeadroom {
        tier: tier.to_owned(),
        ceiling_ms,
        max_elapsed_ms,
        avg_elapsed_ms,
        headroom_pct,
    }
}

#[allow(clippy::missing_errors_doc, clippy::cast_precision_loss)]
pub fn shadow_report(
    repo_dir: &Path,
    options: &ShadowReportOptions,
    executor: &dyn CommandExecutor,
) -> Result<ShadowReport, ShadowError> {
    let cfg = RatchetConfig::load(&repo_dir.join(CONFIG_FILENAME)).map_err(ShadowError::Config)?;
    if options.eval {
        let _ = evaluate_shadow(repo_dir, options.since_commits, executor)?;
    }
    let baseline = load_baseline(repo_dir, &cfg)?;
    let records = read_shadow_log(repo_dir)?;
    let evaluated_count = records.len() as u64;
    let would_auto_merge_count = records.iter().filter(|r| r.passed).count() as u64;
    let would_auto_merge_pct = if evaluated_count == 0 {
        0.0
    } else {
        round1((would_auto_merge_count as f64 / evaluated_count as f64) * 100.0)
    };

    let mut breakdown: BTreeMap<String, u64> = BTreeMap::new();
    let mut guard_counts: BTreeMap<String, u64> = BTreeMap::new();
    let mut tier0_samples = Vec::new();
    let mut tier1_samples = Vec::new();

    for rec in &records {
        for v in &rec.violations {
            *breakdown.entry(v.category.clone()).or_insert(0) += 1;
        }
        for hit in &rec.guard_hits {
            *guard_counts.entry(hit.clone()).or_insert(0) += 1;
        }
        tier0_samples.push(rec.tier0_ms);
        tier1_samples.push(rec.tier1_ms);
    }
    for hit in read_events_guard_hits(repo_dir) {
        *guard_counts.entry(hit).or_insert(0) += 1;
    }

    let would_catch_count: u64 = breakdown.values().copied().sum();
    let guard_hits_count: u64 = guard_counts.values().copied().sum();
    let mut top_guard_rules: Vec<GuardHitStat> = guard_counts
        .into_iter()
        .map(|(rule_id, count)| GuardHitStat { rule_id, count })
        .collect();
    top_guard_rules.sort_by(|a, b| {
        b.count
            .cmp(&a.count)
            .then_with(|| a.rule_id.cmp(&b.rule_id))
    });
    top_guard_rules.truncate(TOP_GUARD_RULES_LIMIT);

    let tier0_ceil = cfg.ceilings.tier0_seconds.unwrap_or(DEFAULT_TIER0_SECONDS);
    let tier1_ceil = cfg.ceilings.tier1_seconds.unwrap_or(DEFAULT_TIER1_SECONDS);
    let ceiling_headroom = vec![
        compute_tier_headroom("tier0", tier0_ceil, &tier0_samples),
        compute_tier_headroom("tier1", tier1_ceil, &tier1_samples),
    ];

    let mode = if cfg.opt_ins.get(SHADOW_MODE_OPT_IN) == Some(&true) {
        String::from("shadow")
    } else {
        baseline.mode.clone()
    };

    Ok(ShadowReport {
        mode,
        evaluated_count,
        would_auto_merge_count,
        would_auto_merge_pct,
        would_catch_count,
        would_catch_breakdown: breakdown,
        guard_hits_count,
        top_guard_rules,
        ceiling_headroom,
        baseline,
    })
}

fn render_enforce_pr_body(baseline: &ShadowBaseline, evidence: &ShadowReport) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "## Why\n");
    let _ = writeln!(
        out,
        "Transition this repository from Ratchet brownfield shadow mode to enforced Ratchet Method using the recorded Day-1 baseline floor without rewriting legacy files."
    );
    let _ = writeln!(out, "\n## Shadow Evidence\n");
    let _ = writeln!(out, "- Evaluations recorded: {}", evidence.evaluated_count);
    let _ = writeln!(
        out,
        "- Would auto-merge: {}/{} ({}%)",
        evidence.would_auto_merge_count,
        evidence.evaluated_count,
        format_float(evidence.would_auto_merge_pct)
    );
    let _ = writeln!(out, "- Would catch: {}", evidence.would_catch_count);
    for (cat, cnt) in &evidence.would_catch_breakdown {
        let _ = writeln!(out, "  - `{cat}`: {cnt}");
    }
    let _ = writeln!(out, "- Guard hits recorded: {}", evidence.guard_hits_count);
    let _ = writeln!(out, "\n## Day-1 Ratchet Floor\n");
    let _ = writeln!(
        out,
        "- Coverage floor: `{}%` (source: `{}`)",
        format_float(baseline.coverage_pct),
        baseline.coverage_source
    );
    let _ = writeln!(
        out,
        "- Max cyclomatic complexity ceiling: `{}`",
        baseline.max_cyclomatic
    );
    let _ = writeln!(out, "- Suppressions ceiling: `{}`", baseline.suppressions);
    let _ = writeln!(
        out,
        "- Legacy prose comments ceiling: `{}`",
        baseline.legacy_prose_comments
    );
    let _ = writeln!(out, "- Minimum test count floor: `{}`", baseline.test_count);
    let _ = writeln!(out, "\n## What changed\n");
    let _ = writeln!(
        out,
        "- Flipped `opt_ins.shadow_mode` to `false` in `ratchet.toml`."
    );
    let _ = writeln!(
        out,
        "- Preserved all recorded baselines in `ratchet.toml` and `quality/thresholds.toml`."
    );
    let _ = writeln!(out, "- Zero legacy source files modified.");
    out
}

#[allow(clippy::missing_errors_doc)]
pub fn enforce_shadow(
    repo_dir: &Path,
    options: &EnforceOptions,
    executor: &dyn CommandExecutor,
) -> Result<EnforceReport, ShadowError> {
    let config_path = repo_dir.join(CONFIG_FILENAME);
    let mut cfg = RatchetConfig::load(&config_path).map_err(ShadowError::Config)?;
    let mut baseline = load_baseline(repo_dir, &cfg)?;
    let in_shadow = cfg.opt_ins.get(SHADOW_MODE_OPT_IN) == Some(&true) || baseline.mode == "shadow";
    if !in_shadow {
        return Err(ShadowError::Validation(String::from(
            "repository is not currently in shadow mode",
        )));
    }
    let evidence = shadow_report(repo_dir, &ShadowReportOptions::default(), executor)?;

    baseline.mode = String::from("enforced");
    apply_baseline_to_config(&mut cfg, &baseline, false);
    let updated_toml = cfg.to_toml();
    let thresholds_toml = render_thresholds_toml(&baseline);
    let branch = options
        .branch
        .clone()
        .unwrap_or_else(|| String::from(DEFAULT_ENFORCE_BRANCH));
    let pr_title = format!(
        "chore(ratchet): enforce Ratchet from {}% baseline",
        format_float(baseline.coverage_pct)
    );
    let pr_body = render_enforce_pr_body(&baseline, &evidence);

    let should_apply = options.apply && !options.dry_run;
    let mut branch_created = false;
    let mut pr_opened = false;
    let mut pr_body_path = None;
    let mut written_paths = Vec::new();

    if should_apply {
        if let Some(ref requested_branch) = options.branch {
            let out = executor.run_program("git", &["checkout", "-B", requested_branch], repo_dir);
            if out.exit_code != 0 {
                return Err(ShadowError::Git(format!(
                    "git checkout -B {requested_branch} failed: {}",
                    out.stderr.trim()
                )));
            }
            branch_created = true;
        }
        written_paths.push(write_in_dir(repo_dir, CONFIG_FILENAME, &updated_toml)?);
        let quality_dir = repo_dir.join("quality");
        let t_written = write_in_dir(&quality_dir, "thresholds.toml", &thresholds_toml)?;
        written_paths.push(t_written);
        let ratchet_dir = repo_dir.join(".ratchet");
        let baseline_rendered = baseline.to_toml();
        let b_written = write_in_dir(&ratchet_dir, "shadow-baseline.toml", &baseline_rendered)?;
        written_paths.push(b_written);
        let pr_file = write_in_dir(&ratchet_dir, "enforce-pr.md", &pr_body)?;
        written_paths.push(pr_file.clone());
        pr_body_path = Some(pr_file);

        if options.open_pr {
            let out = executor.run_program(
                "gh",
                &[
                    "pr",
                    "create",
                    "--title",
                    &pr_title,
                    "--body-file",
                    SHADOW_ENFORCE_PR_REL,
                ],
                repo_dir,
            );
            if out.exit_code != 0 {
                return Err(ShadowError::Git(format!(
                    "gh pr create failed: {}",
                    out.stderr.trim()
                )));
            }
            pr_opened = true;
        }
    }

    Ok(EnforceReport {
        applied: should_apply,
        branch,
        branch_created,
        pr_opened,
        pr_title,
        pr_body,
        pr_body_path,
        updated_toml,
        baseline,
        evidence,
        written_paths,
    })
}

#[must_use]
pub fn is_shadow_mode_enabled(root: &Path) -> bool {
    let Ok(text) = fs::read_to_string(root.join(CONFIG_FILENAME)) else {
        return false;
    };
    RatchetConfig::parse(&text).is_ok_and(|cfg| cfg.opt_ins.get(SHADOW_MODE_OPT_IN) == Some(&true))
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    use crate::adopt::AdoptError;
    use crate::config::{CONFIG_FILENAME, ConfigError, RatchetConfig};
    use crate::runner::{CommandExecutor, CommandOutput, SystemExecutor, run_audit};

    use super::{
        EVENTS_TSV_REL, EnforceOptions, SHADOW_BASELINE_REL, SHADOW_ENFORCE_PR_REL, SHADOW_LOG_REL,
        SHADOW_MODE_OPT_IN, ShadowAdoptOptions, ShadowBaseline, ShadowError, ShadowEvalRecord,
        ShadowReportOptions, ShadowViolation, THRESHOLDS_REL, adopt_shadow, collect_source_files,
        commit_added_suppressions, commit_changed_files, compute_tier_headroom, enforce_shadow,
        evaluate_shadow, parse_coverage_json, parse_coverage_xml, parse_lcov_info, recent_commits,
        record_shadow_eval, scan_baseline, shadow_report, write_in_dir,
    };

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "ratchet-core-shadow-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::create_dir_all(&dir);
        dir
    }

    fn packs_registry() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs")
    }

    fn run_git(cwd: &Path, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(cwd)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .status();
        assert!(status.is_ok_and(|s| s.success()), "git {args:?} failed");
    }

    struct RecordingExecutor {
        inner: SystemExecutor,
        programs: RefCell<Vec<String>>,
        gh_exit: Option<i32>,
        fail_git_checkout: bool,
    }

    impl RecordingExecutor {
        fn new() -> Self {
            Self {
                inner: SystemExecutor,
                programs: RefCell::new(Vec::new()),
                gh_exit: None,
                fail_git_checkout: false,
            }
        }
    }

    impl CommandExecutor for RecordingExecutor {
        fn run_shell(&self, command: &str, cwd: &Path) -> CommandOutput {
            self.inner.run_shell(command, cwd)
        }

        fn run_program(&self, program: &str, args: &[&str], cwd: &Path) -> CommandOutput {
            self.programs
                .borrow_mut()
                .push(format!("{program} {}", args.join(" ")));
            if program == "gh"
                && let Some(code) = self.gh_exit
            {
                return CommandOutput {
                    exit_code: code,
                    stdout: String::from("https://example.invalid/pr/1\n"),
                    stderr: if code == 0 {
                        String::new()
                    } else {
                        String::from("gh error")
                    },
                    duration_ms: 1,
                };
            }
            if self.fail_git_checkout && program == "git" && args.first() == Some(&"checkout") {
                return CommandOutput {
                    exit_code: 1,
                    stdout: String::new(),
                    stderr: String::from("checkout refused"),
                    duration_ms: 1,
                };
            }
            self.inner.run_program(program, args, cwd)
        }
    }

    #[test]
    fn synthetic_brownfield_end_to_end_shadow_report_and_enforce()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_dir("brownfield-e2e");
        let repo = root.join("legacy-app");
        fs::create_dir_all(repo.join("src"))?;
        fs::create_dir_all(repo.join("tests"))?;
        run_git(&repo, &["init", "-q", "-b", "main"]);

        let legacy_src = "\
#!/usr/bin/env python3
# legacy header prose comment
# second legacy explanation
def compute(x, y):
    if x > 0 and y > 0:
        return x + y  # noqa: E501
    elif x < 0 or y < 0:
        return x - y  # type: ignore
    return 0
";
        let legacy_js = "\
/* legacy block comment */
* continuation line
// legacy line comment
function check(a, b) {
    // eslint-disable-next-line
    if (a > 0 && b > 0 || a < -1) {
        return a > 0 ? 1 : 0;
    }
    return 0;
}
";
        let legacy_test = "\
def test_one():
    assert True

async def test_two():
    assert True
";
        fs::write(repo.join("src/legacy.py"), legacy_src)?;
        fs::write(repo.join("src/helper.js"), legacy_js)?;
        fs::write(repo.join("tests/test_legacy.py"), legacy_test)?;
        let cov_xml = "<coverage line-rate=\"0.62\" lines-valid=\"100\" lines-covered=\"62\"/>\n";
        fs::write(repo.join("coverage.xml"), cov_xml)?;
        fs::write(repo.join(".gitignore"), "*.pyc")?;
        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "-q", "-m", "legacy initial"]);

        let reg = packs_registry();
        let dry = adopt_shadow(&repo, &reg, &ShadowAdoptOptions::default())?;
        assert!(!dry.adopt.applied);
        assert_eq!(dry.written_paths.len(), 0);
        assert_eq!(dry.baseline.coverage_pct, 62.0);
        assert_eq!(dry.baseline.coverage_source, "coverage.xml");
        assert_eq!(dry.baseline.suppressions, 3);
        assert_eq!(dry.baseline.legacy_prose_comments, 5);
        assert_eq!(dry.baseline.test_count, 2);
        assert!(dry.format_text().contains("dry-run shadow mode"));
        assert!(dry.to_json().contains("\"mode\":\"shadow\""));

        let apply_opts = ShadowAdoptOptions {
            pack_id: Some(String::from("python-uv")),
            apply: true,
            ..ShadowAdoptOptions::default()
        };
        let applied = adopt_shadow(&repo, &reg, &apply_opts)?;
        assert!(applied.adopt.applied);
        assert!(
            applied
                .to_json()
                .contains("\"selected_pack\":\"python-uv\"")
        );
        assert!(applied.format_text().contains("adopted shadow mode"));
        assert!(applied.format_text().contains("wrote "));
        assert_eq!(fs::read_to_string(repo.join("src/legacy.py"))?, legacy_src);
        assert_eq!(fs::read_to_string(repo.join("src/helper.js"))?, legacy_js);
        assert!(fs::read_to_string(repo.join(".gitignore"))?.contains(".ratchet/shadow-log.jsonl"));
        assert!(repo.join(SHADOW_BASELINE_REL).is_file());
        assert!(repo.join(SHADOW_LOG_REL).is_file());
        assert!(repo.join(THRESHOLDS_REL).is_file());
        let audit = run_audit(&repo);
        assert!(audit.ok, "audit failed: {}", audit.format_text());

        let flake_marker = root.join("flaky.flag");
        let flaky_cmd = format!(
            "if [ ! -f '{}' ]; then touch '{}'; exit 1; else exit 0; fi",
            flake_marker.display(),
            flake_marker.display()
        );
        let mut cfg = RatchetConfig::load(&repo.join(CONFIG_FILENAME))?;
        for g in &mut cfg.gates {
            if g.name == "unit" {
                g.command.clone_from(&flaky_cmd);
            } else {
                g.command = String::from("true");
            }
        }
        fs::write(repo.join(CONFIG_FILENAME), cfg.to_toml())?;
        run_git(
            &repo,
            &[
                "add",
                "ratchet.toml",
                "guards/manifest.toml",
                "quality/bites.toml",
                "quality/thresholds.toml",
                ".gitignore",
            ],
        );
        run_git(&repo, &["commit", "-q", "-m", "adopt shadow"]);

        let exec = RecordingExecutor::new();
        let clean_rec = ShadowEvalRecord {
            commit: String::from("clean123"),
            branch: String::from("feat/clean"),
            passed: true,
            violations: Vec::new(),
            guard_hits: Vec::new(),
            tier0_ms: 120,
            tier1_ms: 450,
            flaky_checks: Vec::new(),
        };
        record_shadow_eval(&repo, &clean_rec)?;
        let events_tsv = "date\tevent\tsign\tanswer\nshort\n2026-12-10\tguard\tguard:ratchet-core\tdenied\n2026-12-10\tdeny\tguard:test-contracts\tdenied\n2026-12-10\tdeny\tguard:alpha-tie\tdenied\n2026-12-10\tdrift\thotspot:a\tdeclined\n";
        fs::write(repo.join(EVENTS_TSV_REL), events_tsv)?;

        let cov_drop = "<coverage line-rate=\"0.55\"/>\n";
        fs::write(repo.join("coverage.xml"), cov_drop)?;
        let spiky = "\
def giant(a, b, c, d, e, f):
    if a:
        if b:
            if c:
                for i in d:
                    while e:
                        if f and a or b:
                            if c:
                                if d:
                                    if e:
                                        return 1  # noqa: C901
    return 0
";
        fs::write(repo.join("src/spiky.py"), spiky)?;
        run_git(&repo, &["add", "src/spiky.py", "coverage.xml"]);
        run_git(&repo, &["commit", "-q", "-m", "risky change"]);

        let rep_opts = ShadowReportOptions {
            since_commits: 3,
            eval: true,
        };
        let report = shadow_report(&repo, &rep_opts, &exec)?;
        assert_eq!(report.mode, "shadow");
        assert_eq!(report.evaluated_count, 4);
        assert_eq!(report.would_auto_merge_count, 1);
        assert!(report.would_catch_count >= 5);
        assert!(report.would_catch_breakdown.contains_key("coverage_drop"));
        assert!(
            report
                .would_catch_breakdown
                .contains_key("complexity_spike")
        );
        assert!(
            report
                .would_catch_breakdown
                .contains_key("new_suppressions")
        );
        assert!(report.would_catch_breakdown.contains_key("guard_hit"));
        assert!(report.would_catch_breakdown.contains_key("flaky_check"));
        assert!(report.guard_hits_count >= 3);
        assert_ne!(report.top_guard_rules.len(), 0);
        assert_eq!(report.ceiling_headroom.len(), 2);
        assert!(report.format_text().contains("would_auto_merge:"));
        assert!(report.to_json().contains("\"would_catch\""));
        assert!(!exec.programs.borrow().iter().any(|p| p.starts_with("gh ")));

        let dry_enf_opts = EnforceOptions {
            branch: Some(String::from("ratchet/enforce")),
            apply: true,
            dry_run: true,
            open_pr: false,
        };
        let dry_enforce = enforce_shadow(&repo, &dry_enf_opts, &exec)?;
        assert!(!dry_enforce.applied);
        assert!(!dry_enforce.branch_created);
        assert!(dry_enforce.pr_body.contains("62.0%"));
        assert!(dry_enforce.format_text().contains("dry-run"));
        assert!(dry_enforce.to_json().contains("\"applied\":false"));

        let enf_opts = EnforceOptions {
            branch: Some(String::from("ratchet/enforce")),
            apply: true,
            dry_run: false,
            open_pr: false,
        };
        let enforced = enforce_shadow(&repo, &enf_opts, &exec)?;
        assert!(enforced.applied);
        assert!(enforced.branch_created);
        assert!(!enforced.pr_opened);
        assert!(repo.join(SHADOW_ENFORCE_PR_REL).is_file());
        assert!(enforced.format_text().contains("ratchet enforce: enforced"));
        assert!(enforced.to_json().contains("\"branch_created\":true"));
        let post_cfg = RatchetConfig::load(&repo.join(CONFIG_FILENAME))?;
        assert_eq!(post_cfg.opt_ins.get(SHADOW_MODE_OPT_IN), Some(&false));
        assert_eq!(
            post_cfg.ceilings.thresholds.get("coverage.baseline"),
            Some(&62.0)
        );
        assert_eq!(fs::read_to_string(repo.join("src/legacy.py"))?, legacy_src);
        assert!(!exec.programs.borrow().iter().any(|p| p.starts_with("gh ")));

        let second_enforce = enforce_shadow(&repo, &EnforceOptions::default(), &exec);
        assert!(matches!(second_enforce, Err(ShadowError::Validation(_))));

        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn parsers_overrides_edge_cases_and_errors_are_covered()
    -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(
            parse_coverage_xml("<coverage line-rate=\"0.755\"/>"),
            Some(75.5)
        );
        assert_eq!(
            parse_coverage_xml("<coverage line-rate=\"80\"/>"),
            Some(80.0)
        );
        assert_eq!(
            parse_coverage_xml("<coverage lines-valid=\"200\" lines-covered=\"124\"/>"),
            Some(62.0)
        );
        assert_eq!(
            parse_coverage_xml("<coverage lines-valid=\"0\" lines-covered=\"0\"/>"),
            None
        );
        assert_eq!(parse_coverage_xml("<coverage/>"), None);

        assert_eq!(
            parse_lcov_info("SF:a.rs\nLF:bad\nLH:bad\nLF:50\nLH:31\nend_of_record\n"),
            Some(62.0)
        );
        assert_eq!(parse_lcov_info("SF:a.rs\nLF:0\nLH:0\n"), None);

        assert_eq!(
            parse_coverage_json("{\"totals\":{\"percent_covered\":64.25}}"),
            Some(64.3)
        );
        assert_eq!(
            parse_coverage_json("{\"total\":{\"lines\":{\"pct\":71.0}}}"),
            Some(71.0)
        );
        assert_eq!(parse_coverage_json("{\"coverage_pct\":58.0}"), Some(58.0));
        assert_eq!(parse_coverage_json("{\"line_coverage\":49.5}"), Some(49.5));
        assert_eq!(parse_coverage_json("{\"other\":1}"), None);
        assert_eq!(parse_coverage_json("not-json"), None);

        let root = temp_dir("edge-cases");
        let lcov_repo = root.join("lcov-repo");
        fs::create_dir_all(lcov_repo.join("sub/nested"))?;
        fs::create_dir_all(lcov_repo.join("node_modules"))?;
        fs::write(lcov_repo.join("node_modules/ignored.js"), "// ignored\n")?;
        fs::write(lcov_repo.join("lcov.info"), "LF:100\nLH:68\n")?;
        fs::write(lcov_repo.join("README.md"), "not source\n")?;
        fs::write(lcov_repo.join("sub/bad.rs"), [0xff, 0xfe])?;
        let rust_src = "#[derive(Debug)]\n#[allow(dead_code)]\nfn a() {\n  if x {}\n}\nfn b() {\n  match y { _ => {} }\n}\n";
        fs::write(lcov_repo.join("sub/nested/mod.rs"), rust_src)?;
        let b_lcov = scan_baseline(&lcov_repo, &ShadowAdoptOptions::default())?;
        assert_eq!(b_lcov.coverage_pct, 68.0);
        assert_eq!(b_lcov.coverage_source, "lcov.info");
        assert_eq!(collect_source_files(&root.join("no-such-dir")).len(), 0);

        let json_repo = root.join("json-repo");
        fs::create_dir_all(&json_repo)?;
        fs::write(json_repo.join("coverage.json"), "{\"coverage_pct\":73.5}\n")?;
        let b_json = scan_baseline(&json_repo, &ShadowAdoptOptions::default())?;
        assert_eq!(b_json.coverage_pct, 73.5);
        assert_eq!(b_json.coverage_source, "coverage.json");

        let override_opts = ShadowAdoptOptions {
            coverage: Some(81.25),
            max_cyclomatic: Some(15),
            test_count: Some(9),
            ..ShadowAdoptOptions::default()
        };
        let b_ov = scan_baseline(&json_repo, &override_opts)?;
        assert_eq!(b_ov.coverage_pct, 81.3);
        assert_eq!(b_ov.coverage_source, "override");
        assert_eq!(b_ov.max_cyclomatic, 15);
        assert_eq!(b_ov.test_count, 9);

        assert!(matches!(
            scan_baseline(
                &json_repo,
                &ShadowAdoptOptions {
                    coverage: Some(105.0),
                    ..ShadowAdoptOptions::default()
                }
            ),
            Err(ShadowError::Validation(_))
        ));
        assert!(matches!(
            scan_baseline(
                &json_repo,
                &ShadowAdoptOptions {
                    max_cyclomatic: Some(0),
                    ..ShadowAdoptOptions::default()
                }
            ),
            Err(ShadowError::Validation(_))
        ));

        let round = ShadowBaseline::from_toml(&b_ov.to_toml())?;
        assert_eq!(round, b_ov);
        assert!(ShadowBaseline::from_toml("bad = [").is_err());

        let rec = ShadowEvalRecord {
            commit: String::from("abc"),
            branch: String::from("main"),
            passed: false,
            violations: vec![ShadowViolation {
                category: String::from("failing_check"),
                detail: String::from("boom"),
            }],
            guard_hits: vec![String::from("guard:core")],
            tier0_ms: 10,
            tier1_ms: 20,
            flaky_checks: vec![String::from("unit")],
        };
        assert_eq!(ShadowEvalRecord::from_json(&rec.to_json())?, rec);
        assert!(ShadowEvalRecord::from_json("{").is_err());

        let empty_hr = compute_tier_headroom("tier0", 0.0, &[]);
        assert_eq!(empty_hr.headroom_pct, 0.0);
        assert_eq!(empty_hr.avg_elapsed_ms, 0);

        for err in [
            ShadowError::Io(String::from("io")),
            ShadowError::Adopt(AdoptError::Validation(String::from("ad"))),
            ShadowError::Config(ConfigError::Io(String::from("cf"))),
            ShadowError::Validation(String::from("va")),
            ShadowError::Git(String::from("gt")),
        ] {
            assert_ne!(err.to_string(), "");
        }

        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn non_git_working_tree_fallback_and_enforce_error_and_open_pr_paths()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_dir("working-tree");
        let repo = root.join("plain");
        fs::create_dir_all(&repo)?;
        fs::write(repo.join(".gitignore"), ".ratchet/\n")?;
        let reg = packs_registry();

        let adopt_opts = ShadowAdoptOptions {
            apply: true,
            test_count: Some(2),
            ..ShadowAdoptOptions::default()
        };
        let adopted = adopt_shadow(&repo, &reg, &adopt_opts)?;
        assert!(adopted.adopt.applied);
        assert!(matches!(
            adopt_shadow(
                &repo,
                &reg,
                &ShadowAdoptOptions {
                    apply: true,
                    ..ShadowAdoptOptions::default()
                }
            ),
            Err(ShadowError::Adopt(AdoptError::AlreadyExists(_)))
        ));
        let force_opts = ShadowAdoptOptions {
            apply: true,
            force: true,
            test_count: Some(2),
            ..ShadowAdoptOptions::default()
        };
        let forced = adopt_shadow(&repo, &reg, &force_opts)?;
        assert!(forced.adopt.applied);

        let mut cfg = RatchetConfig::load(&repo.join(CONFIG_FILENAME))?;
        for g in &mut cfg.gates {
            g.command = if g.name == "unit" {
                String::from("exit 2")
            } else {
                String::from("true")
            };
        }
        fs::write(repo.join(CONFIG_FILENAME), cfg.to_toml())?;
        fs::remove_file(repo.join(SHADOW_BASELINE_REL))?;
        fs::remove_file(repo.join(SHADOW_LOG_REL))?;

        let exec = RecordingExecutor::new();
        let empty_rep = shadow_report(&repo, &ShadowReportOptions::default(), &exec)?;
        assert_eq!(empty_rep.evaluated_count, 0);
        assert_eq!(empty_rep.would_auto_merge_pct, 0.0);
        assert_eq!(empty_rep.baseline.coverage_source, "config");

        let eval_records = evaluate_shadow(&repo, 0, &exec)?;
        assert_eq!(eval_records.len(), 1);
        assert_eq!(eval_records[0].commit, "working-tree");
        assert!(!eval_records[0].passed);
        assert!(
            eval_records[0]
                .violations
                .iter()
                .any(|v| v.category == "failing_check")
        );

        let _ = fs::write(
            repo.join(SHADOW_LOG_REL),
            "\n{\"commit\":\"x\",\"passed\":true}\n",
        );
        let rep = shadow_report(&repo, &ShadowReportOptions::default(), &exec)?;
        assert_eq!(rep.evaluated_count, 1);

        let mut fail_checkout = RecordingExecutor::new();
        fail_checkout.fail_git_checkout = true;
        let co_err = enforce_shadow(
            &repo,
            &EnforceOptions {
                branch: Some(String::from("ratchet/enforce")),
                apply: true,
                dry_run: false,
                open_pr: false,
            },
            &fail_checkout,
        );
        assert!(matches!(co_err, Err(ShadowError::Git(_))));

        let mut fail_gh = RecordingExecutor::new();
        fail_gh.gh_exit = Some(1);
        let gh_err = enforce_shadow(
            &repo,
            &EnforceOptions {
                branch: None,
                apply: true,
                dry_run: false,
                open_pr: true,
            },
            &fail_gh,
        );
        assert!(matches!(gh_err, Err(ShadowError::Git(_))));

        let mut ok_gh = RecordingExecutor::new();
        ok_gh.gh_exit = Some(0);
        let re_opts = ShadowAdoptOptions {
            apply: true,
            force: true,
            ..ShadowAdoptOptions::default()
        };
        let _ = adopt_shadow(&repo, &reg, &re_opts)?;
        let open_opts = EnforceOptions {
            branch: None,
            apply: true,
            dry_run: false,
            open_pr: true,
        };
        let opened = enforce_shadow(&repo, &open_opts, &ok_gh)?;
        assert!(opened.pr_opened);

        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn enforces_fallback_config_not_in_shadow_and_io_errors()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_dir("io-errs");
        let repo = root.join("not-shadow");
        fs::create_dir_all(&repo)?;
        let reg = packs_registry();
        let floor_opts = crate::adopt::AdoptOptions {
            pack_id: None,
            apply: true,
            force: false,
        };
        let _ = crate::adopt::adopt_instant_floor(&repo, &reg, &floor_opts)?;
        let exec = RecordingExecutor::new();
        let rep = shadow_report(&repo, &ShadowReportOptions::default(), &exec)?;
        assert_eq!(rep.mode, "enforced");
        assert!(matches!(
            enforce_shadow(&repo, &EnforceOptions::default(), &exec),
            Err(ShadowError::Validation(_))
        ));

        assert_eq!(recent_commits(&repo, 2, &exec).len(), 0);
        assert_eq!(commit_changed_files(&repo, "deadbeef", &exec).len(), 0);
        assert_eq!(commit_added_suppressions(&repo, "deadbeef", &exec), 0);

        let blocker = root.join("blocker");
        fs::write(&blocker, "file")?;
        let bad_target = blocker.join("nested");
        assert!(matches!(
            write_in_dir(&bad_target, "a.txt", "x"),
            Err(ShadowError::Io(_))
        ));

        let pre_existing = root.join("pre-existing");
        fs::create_dir_all(pre_existing.join("guards"))?;
        fs::create_dir_all(pre_existing.join("quality"))?;
        fs::create_dir_all(pre_existing.join(".ratchet"))?;
        fs::write(pre_existing.join("guards/manifest.toml"), "# existing\n")?;
        fs::write(pre_existing.join("quality/bites.toml"), "# existing\n")?;
        fs::write(pre_existing.join("quality/thresholds.toml"), "# existing\n")?;
        fs::write(pre_existing.join(".ratchet/shadow-log.jsonl"), "")?;
        let pre_opts = ShadowAdoptOptions {
            apply: true,
            ..ShadowAdoptOptions::default()
        };
        let pre_rep = adopt_shadow(&pre_existing, &reg, &pre_opts)?;
        assert_eq!(pre_rep.written_paths.len(), 3);
        assert!(matches!(
            record_shadow_eval(
                &bad_target,
                &ShadowEvalRecord {
                    commit: String::from("a"),
                    branch: String::from("b"),
                    passed: true,
                    violations: Vec::new(),
                    guard_hits: Vec::new(),
                    tier0_ms: 0,
                    tier1_ms: 0,
                    flaky_checks: Vec::new(),
                }
            ),
            Err(ShadowError::Io(_))
        ));

        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn is_shadow_mode_enabled_reads_opt_ins_fail_closed() {
        let dir = temp_dir("shadow-enabled");
        assert!(!super::is_shadow_mode_enabled(&dir));
        let _ = fs::write(dir.join(CONFIG_FILENAME), "bad = [");
        assert!(!super::is_shadow_mode_enabled(&dir));
        let _ = fs::write(
            dir.join(CONFIG_FILENAME),
            "[project]\nname = \"x\"\nschema_version = 1\n[opt_ins]\nshadow_mode = false\n",
        );
        assert!(!super::is_shadow_mode_enabled(&dir));
        let _ = fs::write(
            dir.join(CONFIG_FILENAME),
            "[project]\nname = \"x\"\nschema_version = 1\n[opt_ins]\nshadow_mode = true\n",
        );
        assert!(super::is_shadow_mode_enabled(&dir));
        let _ = fs::remove_dir_all(&dir);
    }
}
