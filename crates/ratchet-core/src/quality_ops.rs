use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, TcpStream, ToSocketAddrs};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::config::glob_matches;
use crate::crypto::sha256_hex;
use crate::git::{atomic_write, default_branch_and_oid, git_output};
use crate::json::{JsonValue, escape_json_string, parse_json};
use crate::toml::{TomlValue, parse_toml};
use crate::workspace::{Ecosystem, WorkspaceGraph};

#[path = "quality_ops/antitautology_ext.rs"]
pub mod antitautology_ext;
#[path = "quality_ops/diff_cov.rs"]
pub mod diff_cov;
#[path = "quality_ops/lexer.rs"]
pub mod lexer;
#[path = "quality_ops/metrics.rs"]
pub mod metrics;
#[path = "quality_ops/mutants_ext.rs"]
pub mod mutants_ext;

pub use antitautology_ext::{KIND_VACUOUS_CONDITION, KIND_WEAK_ASSERTION};
pub use diff_cov::{
    DiffCoverageOptions, DiffCoverageReport, evaluate_diff_coverage, parse_llvm_cov_json,
};
pub use lexer::{
    SourceLang, TokKind, Token, is_product_exempt_test_path, lex_source,
    load_configured_test_globs, rust_has_cfg_test, strip_comments_preserving_lines,
    strip_rust_cfg_test_tokens,
};
pub use metrics::{
    CloneFinding, DiffClonesOptions, DiffClonesReport, FileMetrics, FunctionMetrics,
    HalsteadMetrics, HotspotEntry, HotspotOptions, HotspotReport, MetricSummaryStats,
    MetricViolation, MetricsCeilings, MetricsCeilingsOverride, MetricsOptions, MetricsReport,
    analyze_source_metrics, evaluate_code_metrics, evaluate_diff_clones,
    evaluate_hotspot_complexity, load_metrics_ceilings,
};
pub use mutants_ext::{
    MutateHunksOptions, MutateHunksReport, clamp_effective_shards, compute_escalation_stages,
    discover_paired_product_targets, parse_cargo_mutants_outcomes_json, plan_or_run_mutate_hunks,
};

pub const THRESHOLDS_REL: &str = "quality/thresholds.toml";
pub const MUTATION_REGISTER_REL: &str = "quality/mutation-register.toml";
pub const BINDING_REL: &str = "docs/process/binding.md";
pub const FLAGS_REL: &str = "docs/process/flags.md";
pub const HOLDOUT_LOCK_REL: &str = ".ratchet/holdout-lock.json";
pub const TIMING_LOG_REL: &str = ".ratchet/timing.jsonl";
pub const TELEMETRY_LOG_REL: &str = ".ratchet/telemetry.jsonl";
pub const PROBE_FIELD: &str = "__ratchet_forward_compat_probe__";
pub const PROBE_VALUE: &str = "additive-v-next";
pub const DEFAULT_MAX_SIMILARITY: f64 = 0.75;
pub const DEFAULT_SHINGLE_SIZE: usize = 5;
pub const KIND_ZERO_ASSERTION: &str = "zero-assertion";
pub const KIND_SELF_COMPARISON: &str = "self-comparison";
pub const KIND_EARLY_RETURN_SKIP: &str = "early-return-skip";
pub const KIND_MOCK_ONLY: &str = "mock-only";
pub const KIND_GROUND_TRUTH_MUTATED: &str = "ground-truth-mutated";
pub const DEFAULT_BLACK_BOX_PREFIXES: &[&str] = &[
    "tests/acceptance/",
    "tests/contracts/",
    "tests/spec/",
    "tests/ground-truth/",
];

const EXCLUDED_FROM_COVERAGE_SCAN: &[&str] = &[".xml", ".toml", ".md", ".json", ".lock", ".d.ts"];
const TS_JS_SUFFIXES: &[&str] = &[".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs"];
const BRACE_SUFFIXES: &[&str] = &[
    ".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs", ".rs", ".go", ".kt", ".cs", ".cpp", ".cc", ".c",
    ".swift", ".zig",
];
const SOURCE_SUFFIXES: &[&str] = &[
    ".py", ".pyi", ".rs", ".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs", ".go",
    ".c", ".cc", ".cpp", ".cxx", ".h", ".hpp", ".cs", ".kt", ".kts", ".swift", ".scala", ".ex",
    ".exs", ".zig", ".php", ".lua",
];
const DEFAULT_TEST_PATTERNS: &[&str] = &[
    "tests/**",
    "test/**",
    "**/tests/**",
    "**/__tests__/**",
    "**/*_test.*",
    "**/*.test.*",
    "**/*.spec.*",
    "**/test_*.*",
];
const NON_PRODUCT_PATTERNS: &[&str] = &[
    ".github/**",
    ".claude/**",
    ".gemini/**",
    ".codex/**",
    ".grok/**",
    ".opencode/**",
    ".pi/**",
    ".agents/**",
    ".scratch/**",
    ".ratchet/**",
    "guards/**",
    "quality/**",
    "docs/**",
    "formal/**",
    "evals/**",
];
const INTERFACE_SUFFIXES: &[&str] = &[
    ".pyi", ".d.ts", ".h", ".hpp", ".proto", ".graphql", ".wit", ".idl", ".sql", ".yaml", ".yml",
    ".json", ".md",
];
const BLOCKED_HOST_EXACT: &[&str] = &["localhost", "metadata.google.internal", "metadata"];
const BLOCKED_HOST_SUFFIXES: &[&str] = &[".localhost", ".local", ".internal"];
const INTERNAL_PATH_ROOTS: &[&str] = &[
    "/home/",
    "/Users/",
    "/srv/",
    "/var/",
    "/opt/",
    "/app/",
    "/workspace/",
    "/etc/",
    "/root/",
];
const HTTP_METHODS: &[&str] = &["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];
const MUTANT_STATES: &[&str] = &[
    "killed",
    "survived",
    "uncovered",
    "timeout",
    "undecided",
    "unviable",
    "skipped",
];
const BROAD_EXCLUSION_PATTERNS: &[&str] = &["*", "**", "**/*", "."];
const INACTIVE_ADR_STATUSES: &[&str] = &["superseded", "deprecated", "rejected", "retired"];
const WHOLE_FILE_LINES: usize = 1_000_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum XmlEvent {
    Start {
        name: String,
        attrs: BTreeMap<String, String>,
    },
    End(String),
    Text(String),
}

fn decode_xml_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp..];
        if let Some(semi) = rest.find(';') {
            let entity = &rest[1..semi];
            let decoded = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                    u32::from_str_radix(&entity[2..], 16)
                        .ok()
                        .and_then(char::from_u32)
                }
                _ if entity.starts_with('#') => {
                    entity[1..].parse::<u32>().ok().and_then(char::from_u32)
                }
                _ => None,
            };
            if let Some(ch) = decoded {
                out.push(ch);
                rest = &rest[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = &rest[1..];
    }
    out.push_str(rest);
    out
}

fn parse_xml_attrs(raw: &str) -> Result<BTreeMap<String, String>, String> {
    let mut attrs = BTreeMap::new();
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' {
            i += 1;
        }
        let name = raw[start..i].trim();
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            return Err(format!("expected '=' after attribute '{name}'"));
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || !matches!(bytes[i], b'"' | b'\'') {
            return Err(format!("expected quoted value for attribute '{name}'"));
        }
        let quote = bytes[i];
        i += 1;
        let vstart = i;
        while i < bytes.len() && bytes[i] != quote {
            i += 1;
        }
        if i >= bytes.len() {
            return Err(format!("unterminated attribute value for '{name}'"));
        }
        attrs.insert(name.to_owned(), decode_xml_entities(&raw[vstart..i]));
        i += 1;
    }
    Ok(attrs)
}

fn find_tag_end(input: &str, start: usize) -> Option<usize> {
    let bytes = input.as_bytes();
    let mut quote = None;
    for (i, &b) in bytes.iter().enumerate().skip(start) {
        if quote == Some(b) {
            quote = None;
        } else if quote.is_none() && matches!(b, b'"' | b'\'') {
            quote = Some(b);
        } else if quote.is_none() && b == b'>' {
            return Some(i);
        }
    }
    None
}

#[allow(clippy::missing_errors_doc)]
pub fn parse_xml_events(input: &str) -> Result<Vec<XmlEvent>, String> {
    let mut events = Vec::new();
    let mut stack: Vec<String> = Vec::new();
    let bytes = input.as_bytes();
    let mut i = 0;
    let mut saw_root = false;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            if let Some(rest) = input[i..].strip_prefix("<!--") {
                let end = rest.find("-->").ok_or("unterminated XML comment")?;
                i += 4 + end + 3;
                continue;
            }
            if let Some(rest) = input[i..].strip_prefix("<![CDATA[") {
                let end = rest.find("]]>").ok_or("unterminated CDATA section")?;
                events.push(XmlEvent::Text(rest[..end].to_owned()));
                i += 9 + end + 3;
                continue;
            }
            if let Some(rest) = input[i..].strip_prefix("<?") {
                let end = rest.find("?>").ok_or("unterminated XML PI")?;
                i += 2 + end + 2;
                continue;
            }
            let end_idx = find_tag_end(input, i + 1).ok_or("unterminated XML tag")?;
            let raw_tag = input[i + 1..end_idx].trim();
            if raw_tag.starts_with('!') {
                i = end_idx + 1;
                continue;
            }
            if let Some(closing) = raw_tag.strip_prefix('/') {
                let name = closing.trim();
                let expected = stack
                    .pop()
                    .ok_or_else(|| format!("unexpected closing tag </{name}>"))?;
                if expected != name {
                    return Err(format!("mismatched closing tag </{name}> for <{expected}>"));
                }
                events.push(XmlEvent::End(name.to_owned()));
            } else {
                let (body, self_closing) = raw_tag
                    .strip_suffix('/')
                    .map_or((raw_tag, false), |s| (s.trim_end(), true));
                let split_at = body.find(char::is_whitespace).unwrap_or(body.len());
                let name = body[..split_at].trim();
                if name.is_empty() {
                    return Err(String::from("missing XML tag name"));
                }
                let attrs = parse_xml_attrs(&body[split_at..])?;
                saw_root = true;
                events.push(XmlEvent::Start {
                    name: name.to_owned(),
                    attrs,
                });
                if self_closing {
                    events.push(XmlEvent::End(name.to_owned()));
                } else {
                    stack.push(name.to_owned());
                }
            }
            i = end_idx + 1;
        } else {
            let next_lt = input[i..].find('<').map_or(bytes.len(), |r| i + r);
            events.push(XmlEvent::Text(decode_xml_entities(&input[i..next_lt])));
            i = next_lt;
        }
    }
    if let Some(unclosed) = stack.last() {
        return Err(format!("unclosed XML tag <{unclosed}>"));
    }
    if !saw_root {
        return Err(String::from("empty XML document"));
    }
    Ok(events)
}

fn matches_any_glob(path: &str, patterns: &[String]) -> bool {
    patterns.iter().any(|p| glob_matches(p, path))
}

fn matches_any_glob_str(path: &str, patterns: &[&str]) -> bool {
    patterns.iter().any(|p| glob_matches(p, path))
}

fn has_ext_ci(path: &str, ext: &str) -> bool {
    Path::new(path)
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case(ext))
}

fn path_to_posix(path: &Path) -> String {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(os) => Some(os.to_string_lossy().into_owned()),
            Component::ParentDir => Some(String::from("..")),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn canon_or_keep(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn normalize_rel_within_root(raw: &str, root: &Path) -> Option<String> {
    let cleaned = raw.trim().replace('\\', "/");
    if cleaned.is_empty() {
        return None;
    }
    let resolved_root = canon_or_keep(root);
    let candidate = Path::new(&cleaned);
    let joined = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        resolved_root.join(candidate)
    };
    let normalized = fs::canonicalize(&joined).unwrap_or_else(|_| lexical_normalize(&joined));
    let rel = normalized.strip_prefix(&resolved_root).ok()?;
    let posix = path_to_posix(rel);
    (!posix.is_empty() && posix != ".").then_some(posix)
}

fn resolve_under(root: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
    }
}

fn safe_atomic_write(path: &Path, content: &str) -> bool {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty())
        && fs::create_dir_all(parent).is_err()
    {
        return false;
    }
    atomic_write(path, content)
}

fn walk_files_recursive(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut sorted: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    sorted.sort();
    for path in sorted {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if matches!(
            name,
            ".git"
                | "__pycache__"
                | ".venv"
                | "node_modules"
                | "target"
                | ".mypy_cache"
                | ".ruff_cache"
        ) {
            continue;
        }
        if path.is_dir() {
            walk_files_recursive(&path, out);
        } else {
            out.push(path);
        }
    }
}

fn git_raw_output(cwd: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

fn resolve_base_commit(root: &Path, explicit: Option<&str>) -> Option<String> {
    if let Some(r) = explicit {
        return git_output(root, &["rev-parse", "--verify", r])
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
    }
    let mut candidates: Vec<String> = default_branch_and_oid(root)
        .map(|(b, _)| vec![b])
        .unwrap_or_default();
    candidates.extend(
        ["main", "master", "origin/main", "origin/master", "HEAD~1"]
            .into_iter()
            .map(str::to_owned),
    );
    candidates.into_iter().find_map(|c| {
        git_output(root, &["merge-base", "HEAD", &c])
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    })
}

fn git_show_file(root: &Path, rev: &str, rel_path: &str) -> Option<String> {
    git_raw_output(root, &["show", &format!("{rev}:{rel_path}")])
}

fn git_tracked_files(root: &Path) -> Option<Vec<String>> {
    let raw = git_raw_output(root, &["ls-files", "-z"])?;
    let mut files: Vec<String> = raw
        .split('\0')
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    files.sort();
    files.dedup();
    Some(files)
}

fn parse_git_ls_files_tagged(root: &Path, raw: Option<String>) -> (Vec<String>, Vec<String>) {
    let Some(raw) = raw else {
        let mut disk = Vec::new();
        walk_files_recursive(root, &mut disk);
        let mut files: Vec<String> = disk
            .into_iter()
            .filter_map(|p| p.strip_prefix(root).ok().map(path_to_posix))
            .collect();
        files.sort();
        files.dedup();
        return (files, Vec::new());
    };
    let mut deleted = BTreeSet::new();
    let mut untracked = Vec::new();
    let mut entries = Vec::new();
    for rec in raw.split('\0').filter(|s| s.len() > 2) {
        let tag = rec.as_bytes()[0];
        let path = &rec[2..];
        if tag == b'R' {
            deleted.insert(path);
        } else {
            if tag == b'?' {
                untracked.push(path.to_owned());
            }
            entries.push(path);
        }
    }
    let mut files: Vec<String> = entries
        .into_iter()
        .filter(|p| !deleted.contains(p))
        .map(str::to_owned)
        .collect();
    files.sort();
    files.dedup();
    (files, untracked)
}

fn git_seen_files(root: &Path) -> Vec<String> {
    let raw = git_raw_output(
        root,
        &[
            "ls-files",
            "-z",
            "-t",
            "--cached",
            "--deleted",
            "--others",
            "--exclude-standard",
        ],
    );
    parse_git_ls_files_tagged(root, raw).0
}

fn parse_git_status_porcelain_z(raw: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut it = raw.split('\0');
    while let Some(rec) = it.next() {
        if rec.len() > 3 {
            let x = rec.as_bytes()[0];
            out.push(&rec[3..]);
            if matches!(x, b'R' | b'C') {
                let _ = it.next();
            }
        }
    }
    out
}

fn git_changed_and_seen_files(root: &Path, base: &str) -> (Vec<String>, Vec<String>) {
    let (committed, dirty, ls_raw) = std::thread::scope(|s| {
        let h_committed = (base != "HEAD").then(|| {
            s.spawn(|| {
                git_raw_output(
                    root,
                    &[
                        "diff",
                        "--name-only",
                        "-z",
                        "--no-renames",
                        "--diff-filter=d",
                        base,
                        "HEAD",
                    ],
                )
            })
        });
        let h_dirty = s.spawn(|| {
            git_raw_output(
                root,
                &["status", "--porcelain=v1", "-z", "-uno", "--no-renames"],
            )
        });
        let ls_raw = git_raw_output(
            root,
            &[
                "ls-files",
                "-z",
                "-t",
                "--cached",
                "--deleted",
                "--others",
                "--exclude-standard",
            ],
        );
        let committed = h_committed.and_then(|h| h.join().ok().flatten());
        let dirty = h_dirty.join().ok().flatten();
        (committed, dirty, ls_raw)
    });
    let (all_files, untracked) = parse_git_ls_files_tagged(root, ls_raw);
    let mut set = BTreeSet::new();
    if let Some(raw) = committed {
        for item in raw
            .split('\0')
            .filter(|s| !s.is_empty() && root.join(s).is_file())
        {
            set.insert(item.to_owned());
        }
    }
    if let Some(raw) = dirty {
        for item in parse_git_status_porcelain_z(&raw)
            .into_iter()
            .filter(|s| root.join(s).is_file())
        {
            set.insert(item.to_owned());
        }
    }
    set.extend(untracked);
    (set.into_iter().collect(), all_files)
}

fn git_changed_files(root: &Path, base: &str) -> Vec<String> {
    git_changed_and_seen_files(root, base).0
}

fn shlex_split(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_tok = false;
    let mut quote: Option<char> = None;
    let mut chars = input.chars();
    while let Some(ch) = chars.next() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            } else if q == '"' && ch == '\\' {
                if let Some(next) = chars.next() {
                    cur.push(next);
                }
            } else {
                cur.push(ch);
            }
        } else if matches!(ch, '\'' | '"') {
            quote = Some(ch);
            in_tok = true;
        } else if ch == '\\' {
            if let Some(next) = chars.next() {
                cur.push(next);
                in_tok = true;
            }
        } else if ch.is_ascii_whitespace() {
            if in_tok {
                tokens.push(std::mem::take(&mut cur));
                in_tok = false;
            }
        } else {
            cur.push(ch);
            in_tok = true;
        }
    }
    if in_tok {
        tokens.push(cur);
    }
    tokens
}

fn unix_secs_to_ymd_hms(secs: u64) -> (i64, u32, u32, u32, u32, u32) {
    let days = i64::try_from(secs / 86_400).unwrap_or(0);
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = u64::try_from(z - era * 146_097).unwrap_or(0);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = i64::try_from(yoe).unwrap_or(0) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (
        year,
        u32::try_from(m).unwrap_or(1),
        u32::try_from(d).unwrap_or(1),
        u32::try_from(rem / 3600).unwrap_or(0),
        u32::try_from((rem % 3600) / 60).unwrap_or(0),
        u32::try_from(rem % 60).unwrap_or(0),
    )
}

fn utc_now_iso() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let (y, m, d, hh, mm, ss) = unix_secs_to_ymd_hms(secs);
    format!("{y:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}Z")
}

fn today_iso() -> String {
    utc_now_iso()[..10].to_owned()
}

fn is_valid_iso_date(text: &str) -> bool {
    let b = text.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return false;
    }
    let (Ok(y), Ok(m), Ok(d)) = (
        text[0..4].parse::<u32>(),
        text[5..7].parse::<u32>(),
        text[8..10].parse::<u32>(),
    ) else {
        return false;
    };
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let max_d = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if leap {
                29
            } else {
                28
            }
        }
        _ => return false,
    };
    d >= 1 && d <= max_d
}

fn markdown_section(text: &str, heading: &str) -> String {
    let mut out = Vec::new();
    let mut active = false;
    let level = heading.chars().take_while(|&c| c == '#').count();
    for line in text.lines() {
        let t = line.trim();
        if !active {
            active = t == heading;
            continue;
        }
        let hashes = t.chars().take_while(|&c| c == '#').count();
        if hashes > 0 && hashes <= level && t[hashes..].starts_with(' ') {
            break;
        }
        out.push(line);
    }
    out.join("\n")
}

fn extract_backticked(text: &str) -> Vec<String> {
    let mut items = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find('`') {
        let after = &rest[start + 1..];
        let Some(end) = after.find('`') else { break };
        let tok = after[..end].trim();
        if !tok.is_empty() {
            items.push(tok.to_owned());
        }
        rest = &after[end + 1..];
    }
    items
}

fn markdown_bullets(body: &str) -> BTreeMap<String, String> {
    body.lines()
        .filter_map(|line| line.trim().strip_prefix("- ")?.split_once(':'))
        .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
        .collect()
}

fn markdown_table_rows(body: &str) -> Vec<Vec<String>> {
    body.lines()
        .filter_map(|line| {
            let t = line.trim();
            if !t.starts_with('|') {
                return None;
            }
            let cells: Vec<String> = t
                .trim_matches('|')
                .split('|')
                .map(|c| c.trim().to_owned())
                .collect();
            let sep = cells.iter().all(|c| {
                !c.is_empty()
                    && c.chars()
                        .all(|ch| matches!(ch, '-' | ':') || ch.is_ascii_whitespace())
            });
            (!sep).then_some(cells)
        })
        .collect()
}

struct ProcessOutcome {
    exit_code: Option<i32>,
    timed_out: bool,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

fn run_process_with_timeout(
    argv: &[String],
    cwd: &Path,
    stdin_bytes: Option<&[u8]>,
    timeout: Duration,
    extra_env: &[(&str, &str)],
) -> Result<ProcessOutcome, String> {
    let (prog, cmd_args) = argv.split_first().ok_or("empty command")?;
    let mut cmd = Command::new(prog);
    cmd.args(cmd_args)
        .current_dir(cwd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(if stdin_bytes.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        });
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("cannot execute {prog}: {e}"))?;
    if let Some(payload) = stdin_bytes
        && let Some(mut handle) = child.stdin.take()
    {
        let _ = handle.write_all(payload);
    }
    let out_pipe = child.stdout.take();
    let err_pipe = child.stderr.take();
    let t_out = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = out_pipe.map(|mut p| p.read_to_end(&mut buf));
        buf
    });
    let t_err = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = err_pipe.map(|mut p| p.read_to_end(&mut buf));
        buf
    });
    let start = Instant::now();
    let mut timed_out = false;
    let status = loop {
        if let Ok(Some(st)) = child.try_wait() {
            break Some(st);
        }
        if start.elapsed() >= timeout {
            timed_out = true;
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        thread::sleep(Duration::from_millis(5));
    };
    Ok(ProcessOutcome {
        exit_code: status.and_then(|s| s.code()),
        timed_out,
        stdout: t_out.join().unwrap_or_default(),
        stderr: t_err.join().unwrap_or_default(),
    })
}

fn round_one_decimal(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

fn round_four_decimals(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

fn format_rate(v: f64) -> String {
    format!("{:.1}", round_one_decimal(v))
}

fn json_f64(v: f64) -> JsonValue {
    JsonValue::Float(format!("{v}"))
}

fn json_strings(items: &[String]) -> JsonValue {
    JsonValue::Array(items.iter().map(|s| JsonValue::Str(s.clone())).collect())
}

#[derive(Debug, Clone, PartialEq)]
pub struct CoverageGroup {
    pub key: String,
    pub paths: Vec<String>,
    pub absolute: bool,
    pub line: Option<f64>,
    pub branch: Option<f64>,
}

#[derive(Debug, Clone, Default)]
pub struct FileTally {
    pub lines: usize,
    pub lines_hit: usize,
    pub branches: usize,
    pub branches_hit: usize,
    pub files: Vec<String>,
    line_hits: BTreeMap<String, bool>,
    branch_hits: BTreeMap<String, BTreeMap<String, bool>>,
    branch_counts: BTreeMap<String, (usize, usize)>,
}

impl FileTally {
    #[must_use]
    pub fn measured(&self) -> bool {
        !self.files.is_empty() || self.lines > 0 || self.branches > 0
    }

    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn rate(&self, kind: &str) -> f64 {
        let (total, hit) = if kind == "line" {
            (self.lines, self.lines_hit)
        } else {
            (self.branches, self.branches_hit)
        };
        if total == 0 {
            100.0
        } else {
            round_one_decimal((hit as f64 / total as f64) * 100.0)
        }
    }

    pub fn record_line(&mut self, number: &str, hit: bool) {
        let e = self.line_hits.entry(number.to_owned()).or_insert(false);
        *e = *e || hit;
    }

    pub fn record_branch(&mut self, line: &str, branch_id: &str, hit: bool) {
        let e = self
            .branch_hits
            .entry(line.to_owned())
            .or_default()
            .entry(branch_id.to_owned())
            .or_insert(false);
        *e = *e || hit;
    }

    pub fn record_branch_counts(&mut self, line: &str, hit: usize, total: usize) {
        let e = self.branch_counts.entry(line.to_owned()).or_insert((0, 0));
        e.0 = e.0.max(hit);
        e.1 = e.1.max(total);
    }

    pub fn sync(&mut self) {
        self.lines = self.line_hits.len();
        self.lines_hit = self.line_hits.values().filter(|&&v| v).count();
        let all: BTreeSet<&String> = self
            .branch_hits
            .keys()
            .chain(self.branch_counts.keys())
            .collect();
        let (mut branches, mut branches_hit) = (0, 0);
        for line in all {
            let (nh, nt) = self
                .branch_hits
                .get(line)
                .map_or((0, 0), |m| (m.values().filter(|&&v| v).count(), m.len()));
            let (ch, ct) = self.branch_counts.get(line).copied().unwrap_or((0, 0));
            branches_hit += nh.max(ch);
            branches += nt.max(ct);
        }
        self.branches = branches;
        self.branches_hit = branches_hit;
    }
}

#[derive(Debug, Clone)]
pub struct CoverageOptions {
    pub reports: Vec<PathBuf>,
    pub write_back: bool,
    pub check_unrecorded: bool,
    pub only: Vec<String>,
    pub ignore: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct CoverageGroupSummary {
    pub key: String,
    pub measured: bool,
    pub line_rate: f64,
    pub branch_rate: f64,
    pub files: usize,
}

#[derive(Debug, Clone)]
pub struct CoverageReport {
    pub ok: bool,
    pub summaries: Vec<CoverageGroupSummary>,
    pub problems: Vec<String>,
}

impl CoverageReport {
    fn fail(problems: Vec<String>) -> Self {
        Self {
            ok: false,
            summaries: Vec::new(),
            problems,
        }
    }

    #[must_use]
    pub fn format_text(&self) -> String {
        let mut out = String::new();
        for s in &self.summaries {
            if s.measured {
                let _ = writeln!(
                    out,
                    "{}: {}% lines, {}% branches",
                    s.key,
                    format_rate(s.line_rate),
                    format_rate(s.branch_rate)
                );
            } else {
                let _ = writeln!(
                    out,
                    "{}: not measured; no file in the report falls in it",
                    s.key
                );
            }
        }
        if self.problems.is_empty() {
            let _ = writeln!(out, "coverage: green");
        } else {
            for p in &self.problems {
                let _ = writeln!(out, "coverage: red: {p}");
            }
        }
        out
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        let groups = self
            .summaries
            .iter()
            .map(|s| {
                JsonValue::Object(vec![
                    (String::from("key"), JsonValue::Str(s.key.clone())),
                    (String::from("measured"), JsonValue::Bool(s.measured)),
                    (String::from("line_rate"), json_f64(s.line_rate)),
                    (String::from("branch_rate"), json_f64(s.branch_rate)),
                    (String::from("files"), JsonValue::U64(s.files as u64)),
                ])
            })
            .collect();
        JsonValue::Object(vec![
            (String::from("ok"), JsonValue::Bool(self.ok)),
            (String::from("groups"), JsonValue::Array(groups)),
            (String::from("problems"), json_strings(&self.problems)),
        ])
        .to_json()
    }
}

fn parse_condition_coverage(raw: &str) -> Option<(usize, usize)> {
    let open = raw.find('(')?;
    let close = raw[open + 1..].find(')')?;
    let (h, t) = raw[open + 1..open + 1 + close].split_once('/')?;
    Some((h.trim().parse().ok()?, t.trim().parse().ok()?))
}

fn relative_coverage_path(filename: &str, sources: &[String], root: &Path) -> String {
    let resolved_root = canon_or_keep(root);
    let mut fallback = None;
    for source in sources
        .iter()
        .map(String::as_str)
        .chain(std::iter::once(""))
    {
        let candidate = if source.is_empty() {
            PathBuf::from(filename)
        } else {
            Path::new(source).join(filename)
        };
        if candidate.is_absolute() {
            let resolved =
                fs::canonicalize(&candidate).unwrap_or_else(|_| lexical_normalize(&candidate));
            if let Ok(rel) = resolved.strip_prefix(&resolved_root) {
                let posix = path_to_posix(rel);
                if root.join(&posix).is_file() {
                    return posix;
                }
                fallback.get_or_insert(posix);
            }
        } else if root.join(&candidate).is_file() {
            return path_to_posix(&candidate);
        }
    }
    fallback.unwrap_or_else(|| filename.replace('\\', "/"))
}

#[allow(clippy::missing_errors_doc)]
pub fn parse_cobertura_xml(
    xml_text: &str,
    root: &Path,
    tallies: &mut BTreeMap<String, FileTally>,
) -> Result<usize, String> {
    let events = parse_xml_events(xml_text)?;
    let mut sources = Vec::new();
    let mut in_source = false;
    let mut source_buf = String::new();
    for ev in &events {
        match ev {
            XmlEvent::Start { name, .. } if name == "source" => {
                in_source = true;
                source_buf.clear();
            }
            XmlEvent::Text(t) if in_source => source_buf.push_str(t),
            XmlEvent::End(name) if name == "source" => {
                in_source = false;
                if !source_buf.trim().is_empty() {
                    sources.push(source_buf.trim().to_owned());
                }
            }
            _ => {}
        }
    }
    let mut current: Option<String> = None;
    let mut in_lines = false;
    let mut idx = 0usize;
    let mut seen = BTreeSet::new();
    for ev in &events {
        match (ev, in_lines, current.as_deref()) {
            (XmlEvent::Start { name, attrs }, _, _) if name == "class" => {
                let fname = attrs.get("filename").map_or("", String::as_str);
                let path = relative_coverage_path(fname, &sources, root);
                let tally = tallies.entry(path.clone()).or_default();
                tally.files = vec![path.clone()];
                seen.insert(path.clone());
                current = Some(path);
                idx = 0;
            }
            (XmlEvent::End(name), _, _) if name == "class" => {
                current = None;
                in_lines = false;
            }
            (XmlEvent::Start { name, .. }, _, Some(_)) if name == "lines" => in_lines = true,
            (XmlEvent::End(name), _, _) if name == "lines" => in_lines = false,
            (XmlEvent::Start { name, attrs }, true, Some(path)) if name == "line" => {
                let tally = tallies.entry(path.to_owned()).or_default();
                let num = attrs
                    .get("number")
                    .filter(|s| !s.is_empty())
                    .cloned()
                    .unwrap_or_else(|| format!("#{idx}"));
                idx += 1;
                let hits = attrs
                    .get("hits")
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(0);
                tally.record_line(&num, hits > 0);
                if let Some(cond) = attrs.get("condition-coverage")
                    && let Some((h, t)) = parse_condition_coverage(cond)
                {
                    tally.record_branch_counts(&num, h, t);
                }
            }
            _ => {}
        }
    }
    for path in &seen {
        let _ = tallies.get_mut(path).map(FileTally::sync);
    }
    Ok(seen.len())
}

#[allow(clippy::missing_errors_doc)]
pub fn parse_lcov(
    text: &str,
    root: &Path,
    tallies: &mut BTreeMap<String, FileTally>,
) -> Result<usize, String> {
    let mut seen = BTreeSet::new();
    let mut current: Option<String> = None;
    for raw in text.lines() {
        let trimmed = raw.trim();
        let Some((kind, value)) = trimmed.split_once(':') else {
            if trimmed == "end_of_record" {
                current = None;
            }
            continue;
        };
        match kind {
            "SF" => {
                let path = relative_coverage_path(value.trim(), &[], root);
                let tally = tallies.entry(path.clone()).or_default();
                tally.files = vec![path.clone()];
                seen.insert(path.clone());
                current = Some(path);
            }
            "DA" => {
                if let Some(ref path) = current
                    && let Some(tally) = tallies.get_mut(path)
                    && let Some((line_no, rest)) = value.split_once(',')
                {
                    let hits_str = rest.split(',').next().unwrap_or("0").trim();
                    let hits = hits_str
                        .parse::<i64>()
                        .map_err(|_| format!("invalid LCOV DA record: {trimmed}"))?;
                    tally.record_line(line_no.trim(), hits > 0);
                }
            }
            "BRDA" => {
                if let Some(ref path) = current
                    && let Some(tally) = tallies.get_mut(path)
                    && let Some((where_part, taken)) = value.rsplit_once(',')
                {
                    let line_no = where_part.split(',').next().unwrap_or("");
                    let t = taken.trim();
                    tally.record_branch(line_no.trim(), where_part.trim(), t != "-" && t != "0");
                }
            }
            _ => {}
        }
    }
    for path in &seen {
        let _ = tallies.get_mut(path).map(FileTally::sync);
    }
    Ok(seen.len())
}

#[must_use]
pub fn load_coverage_groups(thresholds: &BTreeMap<String, TomlValue>) -> Vec<CoverageGroup> {
    let mut found = Vec::new();
    for (lang, tables) in thresholds {
        if lang == "ceilings" {
            continue;
        }
        let Some(cov) = tables
            .as_table()
            .and_then(|t| t.get("coverage"))
            .and_then(TomlValue::as_table)
        else {
            continue;
        };
        for (name, val) in cov {
            let Some(tbl) = val.as_table() else { continue };
            found.push(CoverageGroup {
                key: format!("{lang}.coverage.{name}"),
                paths: tbl
                    .get("paths")
                    .and_then(TomlValue::as_string_list)
                    .unwrap_or_default(),
                absolute: tbl
                    .get("absolute")
                    .and_then(TomlValue::as_bool)
                    .unwrap_or(false),
                line: tbl.get("line").and_then(TomlValue::as_f64),
                branch: tbl.get("branch").and_then(TomlValue::as_f64),
            });
        }
    }
    found
}

fn raise_group_threshold_in_text(text: &str, group: &CoverageGroup, tally: &FileTally) -> String {
    if !tally.measured() || group.absolute {
        return text.to_owned();
    }
    let header = format!("[{}]", group.key);
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let Some(header_idx) = lines.iter().position(|l| l.trim() == header) else {
        return text.to_owned();
    };
    let mut end_idx = header_idx + 1;
    while end_idx < lines.len() && !lines[end_idx].trim_start().starts_with('[') {
        end_idx += 1;
    }
    for (kind, recorded) in [("line", group.line), ("branch", group.branch)] {
        let rate = tally.rate(kind);
        if recorded.is_some_and(|prev| rate <= prev) {
            continue;
        }
        let formatted = format!("{kind} = {}", format_rate(rate));
        let prefix = format!("{kind} =");
        if let Some(pos) =
            (header_idx + 1..end_idx).find(|&idx| lines[idx].trim_start().starts_with(&prefix))
        {
            lines[pos] = formatted;
        } else {
            let mut insert_at = end_idx;
            while insert_at > header_idx + 1 && lines[insert_at - 1].trim().is_empty() {
                insert_at -= 1;
            }
            lines.insert(insert_at, formatted);
            end_idx += 1;
        }
    }
    format!("{}\n", lines.join("\n"))
}

fn strip_c_comments(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let mut quote = None;
    while i < bytes.len() {
        if let Some(q) = quote {
            if bytes[i] == b'\\'
                && let Some(escaped) = text[i + 1..].chars().next()
            {
                out.push('\\');
                out.push(escaped);
                i += 1 + escaped.len_utf8();
                continue;
            }
            if bytes[i] == q {
                quote = None;
            }
        } else if matches!(bytes[i], b'"' | b'\'' | b'`') {
            quote = Some(bytes[i]);
        } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                out.push(' ');
                i += 1;
            }
            continue;
        } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            out.push_str("  ");
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                out.push(if bytes[i] == b'\n' { '\n' } else { ' ' });
                i += 1;
            }
            if i + 1 < bytes.len() {
                out.push_str("  ");
                i += 2;
            } else {
                out.push(' ');
                i += 1;
            }
            continue;
        }
        for ch in text[i..].chars().take(1) {
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn has_executable_code(path: &str, text: &str) -> bool {
    if has_ext_ci(path, "rs") {
        return text.contains("fn ") || text.contains("#[derive(");
    }
    if has_ext_ci(path, "py") {
        return text.lines().map(str::trim).any(|t| {
            !t.is_empty()
                && !t.starts_with('#')
                && !t.starts_with("import ")
                && !t.starts_with("from ")
                && t != "pass"
        });
    }
    if has_ext_ci(path, "go") {
        return strip_c_comments(text)
            .lines()
            .map(str::trim)
            .any(|t| !t.is_empty() && !t.starts_with("package "));
    }
    if TS_JS_SUFFIXES.iter().any(|s| path.ends_with(s)) {
        return strip_c_comments(text).lines().map(str::trim).any(|t| {
            !t.is_empty()
                && !t.starts_with("export interface ")
                && !t.starts_with("interface ")
                && !t.starts_with("export type ")
                && !t.starts_with("type ")
                && !t.starts_with("import type ")
                && !t.starts_with("declare ")
        });
    }
    true
}

#[must_use]
#[allow(clippy::too_many_lines)]
pub fn evaluate_coverage_groups(root: &Path, options: &CoverageOptions) -> CoverageReport {
    if !options.only.is_empty() && options.write_back {
        return CoverageReport::fail(vec![String::from("--only cannot be used with --write")]);
    }
    let report_paths: Vec<PathBuf> = if options.reports.is_empty() {
        vec![root.join("coverage.xml")]
    } else {
        options
            .reports
            .iter()
            .map(|r| resolve_under(root, r))
            .collect()
    };
    let missing: Vec<String> = report_paths
        .iter()
        .filter(|p| !p.is_file())
        .map(|p| {
            format!(
                "{}: missing; run the suite with a Cobertura or LCOV report first",
                p.display()
            )
        })
        .collect();
    if !missing.is_empty() {
        return CoverageReport::fail(missing);
    }
    let thresholds_path = root.join(THRESHOLDS_REL);
    let thresholds_text = match fs::read_to_string(&thresholds_path) {
        Ok(t) => t,
        Err(e) => return CoverageReport::fail(vec![format!("{THRESHOLDS_REL}: {e}")]),
    };
    let parsed_thresholds = match parse_toml(&thresholds_text) {
        Ok(t) => t,
        Err(e) => return CoverageReport::fail(vec![format!("{THRESHOLDS_REL}: {e}")]),
    };
    let mut found = load_coverage_groups(&parsed_thresholds);
    if found.is_empty() {
        return CoverageReport::fail(vec![format!(
            "{THRESHOLDS_REL}: no [<language>.coverage.<group>] table with paths"
        )]);
    }

    let mut files: BTreeMap<String, FileTally> = BTreeMap::new();
    for report in &report_paths {
        let raw = match fs::read_to_string(report) {
            Ok(t) => t,
            Err(e) => return CoverageReport::fail(vec![format!("{}: {e}", report.display())]),
        };
        let res = diff_cov::parse_any_coverage_report(&raw, report, root, false, &mut files);
        if let Err(err) = res {
            return CoverageReport::fail(vec![err]);
        }
    }

    if !options.only.is_empty() {
        files.retain(|p, _| matches_any_glob(p, &options.only));
        if files.is_empty() {
            return CoverageReport::fail(vec![format!(
                "--only matched no measured file ({})",
                options.only.join(", ")
            )]);
        }
    }

    let mut totals: BTreeMap<String, FileTally> = found
        .iter()
        .map(|g| (g.key.clone(), FileTally::default()))
        .collect();
    let mut problems = Vec::new();
    for (path, tally) in &files {
        if let Some(group) = found.iter().find(|g| matches_any_glob(path, &g.paths)) {
            let total = totals.entry(group.key.clone()).or_default();
            total.lines += tally.lines;
            total.lines_hit += tally.lines_hit;
            total.branches += tally.branches;
            total.branches_hit += tally.branches_hit;
            total.files.push(path.clone());
        } else {
            problems.push(format!("{path}: measured but in no coverage group"));
        }
    }

    if options.write_back {
        let mut updated = thresholds_text;
        for group in &found {
            let tally = totals.entry(group.key.clone()).or_default();
            updated = raise_group_threshold_in_text(&updated, group, tally);
        }
        let _ = safe_atomic_write(&thresholds_path, &updated);
        found = parse_toml(&updated)
            .map(|reloaded| load_coverage_groups(&reloaded))
            .unwrap_or(found);
    }

    let mut summaries = Vec::new();
    for group in &found {
        let tally = totals.get(&group.key).cloned().unwrap_or_default();
        summaries.push(CoverageGroupSummary {
            key: group.key.clone(),
            measured: tally.measured(),
            line_rate: tally.rate("line"),
            branch_rate: tally.rate("branch"),
            files: tally.files.len(),
        });
        if !tally.measured() {
            continue;
        }
        for (kind, recorded) in [("line", group.line), ("branch", group.branch)] {
            let rate = tally.rate(kind);
            if group.absolute {
                if rate < 100.0 {
                    for loc in diff_cov::collect_absolute_uncovered_items(group, &files, kind) {
                        problems.push(format!(
                            "{loc}: uncovered {kind} on absolute path ({}, needs 100%)",
                            group.key
                        ));
                    }
                    problems.push(format!(
                        "{}: {kind} coverage {}% on an absolute path, needs 100%",
                        group.key,
                        format_rate(rate)
                    ));
                }
            } else if let Some(floor) = recorded {
                if rate < floor {
                    problems.push(format!(
                        "{}: {kind} coverage {}% below the ratchet {}%",
                        group.key,
                        format_rate(rate),
                        format_rate(floor)
                    ));
                }
            } else {
                problems.push(format!(
                    "{}: no {kind} threshold recorded; `--write` records {}%",
                    group.key,
                    format_rate(rate)
                ));
            }
        }
    }

    if options.check_unrecorded {
        let candidates: Vec<String> = git_seen_files(root)
            .into_iter()
            .filter(|p| {
                !EXCLUDED_FROM_COVERAGE_SCAN.iter().any(|e| p.ends_with(e))
                    && (options.only.is_empty() || matches_any_glob(p, &options.only))
                    && !matches_any_glob(p, &options.ignore)
                    && fs::read_to_string(root.join(p))
                        .is_ok_and(|t| !t.trim().is_empty() && has_executable_code(p, &t))
            })
            .collect();
        for group in found.iter().filter(|g| g.absolute) {
            let matched: Vec<&String> = candidates
                .iter()
                .filter(|p| matches_any_glob(p, &group.paths))
                .collect();
            if options.only.is_empty()
                && matched.is_empty()
                && !files.keys().any(|p| matches_any_glob(p, &group.paths))
            {
                problems.push(format!(
                    "{} matches no tracked file on disk (stale absolute path)",
                    group.key
                ));
                continue;
            }
            for path in matched {
                if files.get(path.as_str()).map_or(0, |t| t.lines) == 0 {
                    problems.push(format!(
                        "{path} in {} has no recorded executable lines in the coverage report",
                        group.key
                    ));
                }
            }
        }
    }

    CoverageReport {
        ok: problems.is_empty(),
        summaries,
        problems,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MutationPlanFormat {
    Lines,
    Csv,
    Diff,
    Json,
}

#[derive(Debug, Clone)]
pub struct MutationPlanOptions {
    pub items: Vec<String>,
    pub includes: Vec<String>,
    pub excludes: Vec<String>,
    pub shard_index: usize,
    pub shard_total: usize,
    pub weights: BTreeMap<String, f64>,
    pub balance: bool,
    pub format: MutationPlanFormat,
    pub base: Option<String>,
    pub hunk_scoped: bool,
    pub include_paired_tests: bool,
    pub min_per_shard: usize,
}

impl Default for MutationPlanOptions {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            includes: Vec::new(),
            excludes: Vec::new(),
            shard_index: 1,
            shard_total: 1,
            weights: BTreeMap::new(),
            balance: false,
            format: MutationPlanFormat::Lines,
            base: None,
            hunk_scoped: false,
            include_paired_tests: false,
            min_per_shard: 1,
        }
    }
}

#[allow(clippy::missing_errors_doc)]
pub fn parse_shard_spec(spec: &str) -> Result<(usize, usize), String> {
    let err = || format!("invalid shard '{spec}': expected K/N with 1 <= K <= N");
    let (l, r) = spec.split_once('/').ok_or_else(err)?;
    let (index, total) = (
        l.parse::<usize>().map_err(|_| err())?,
        r.parse::<usize>().map_err(|_| err())?,
    );
    if index < 1 || index > total {
        return Err(err());
    }
    Ok((index, total))
}

#[allow(clippy::missing_errors_doc)]
pub fn parse_weight_spec(raw: &str) -> Result<(String, f64), String> {
    let (target, cost_raw) = raw
        .rsplit_once('=')
        .ok_or_else(|| format!("invalid weight '{raw}': expected TARGET=COST"))?;
    let target = target.trim();
    let cost = cost_raw
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|c| c.is_finite() && *c > 0.0)
        .ok_or_else(|| format!("invalid weight '{raw}': cost must be a positive finite number"))?;
    if target.is_empty() {
        return Err(format!("invalid weight '{raw}': expected TARGET=COST"));
    }
    Ok((target.to_owned(), cost))
}

fn parse_range_suffix(item: &str) -> Option<(&str, usize, usize)> {
    let (path, suffix) = item.rsplit_once(':')?;
    let (s, e) = suffix.split_once('-')?;
    if path.is_empty() {
        return None;
    }
    Some((path, s.parse().ok()?, e.parse().ok()?))
}

fn merge_line_spans(mut spans: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    spans.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (lo, hi) in spans {
        if let Some(last) = merged.last_mut()
            && lo <= last.1.saturating_add(1)
        {
            last.1 = last.1.max(hi);
        } else {
            merged.push((lo, hi));
        }
    }
    merged
}

#[must_use]
pub fn normalize_mutation_items(
    raw: &[String],
    includes: &[String],
    excludes: &[String],
) -> Vec<String> {
    let mut whole = BTreeSet::new();
    let mut ranges: BTreeMap<String, Vec<(usize, usize)>> = BTreeMap::new();
    for entry in raw.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
        let parsed = parse_range_suffix(entry);
        let path = parsed.map_or(entry, |(p, _, _)| p);
        if (!includes.is_empty() && !matches_any_glob(path, includes))
            || (!excludes.is_empty() && matches_any_glob(path, excludes))
        {
            continue;
        }
        if let Some((p, s, e)) = parsed {
            ranges
                .entry(p.to_owned())
                .or_default()
                .push((s.min(e), s.max(e)));
        } else {
            whole.insert(path.to_owned());
        }
    }
    let all: BTreeSet<String> = whole.iter().chain(ranges.keys()).cloned().collect();
    let mut out = Vec::new();
    for path in all {
        if whole.contains(&path) {
            out.push(path);
        } else {
            for (lo, hi) in merge_line_spans(ranges.remove(&path).unwrap_or_default()) {
                out.push(format!("{path}:{lo}-{hi}"));
            }
        }
    }
    out
}

#[allow(clippy::cast_precision_loss)]
fn mutation_item_cost(item: &str, weights: &BTreeMap<String, f64>, root: &Path) -> f64 {
    if let Some(&w) = weights.get(item).filter(|&&w| w > 0.0) {
        return w;
    }
    let parsed = parse_range_suffix(item);
    let path = parsed.map_or(item, |(p, _, _)| p);
    if let Some(&w) = weights.get(path).filter(|&&w| w > 0.0) {
        return w;
    }
    if let Some((_, s, e)) = parsed {
        return (e.saturating_sub(s) + 1) as f64;
    }
    fs::read_to_string(root.join(path)).map_or(1.0, |t| t.lines().count().max(1) as f64)
}

#[allow(clippy::missing_errors_doc)]
pub fn load_mutation_weights(path: &Path) -> Result<BTreeMap<String, f64>, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(BTreeMap::new());
    }
    if let Ok(JsonValue::Object(entries)) = parse_json(trimmed) {
        return Ok(entries
            .into_iter()
            .filter_map(|(k, v)| {
                let n = v.as_f64().filter(|n| n.is_finite() && *n > 0.0)?;
                (!k.trim().is_empty()).then(|| (k.trim().to_owned(), n))
            })
            .collect());
    }
    let mut samples: BTreeMap<String, Vec<f64>> = BTreeMap::new();
    for line in trimmed.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if let Ok(row) = parse_json(line)
            && let Some(t) = ["item", "path", "target", "key"]
                .iter()
                .find_map(|f| row.get(f).and_then(JsonValue::as_str))
                .map(str::trim)
                .filter(|s| !s.is_empty())
            && let Some(c) = ["weight", "seconds", "mutants", "cost"]
                .iter()
                .find_map(|f| row.get(f).and_then(JsonValue::as_f64))
                .filter(|v| v.is_finite() && *v > 0.0)
        {
            samples.entry(t.to_owned()).or_default().push(c);
        }
    }
    Ok(samples
        .into_iter()
        .map(|(k, mut vals)| {
            vals.sort_by(f64::total_cmp);
            let mid = vals.len() / 2;
            let med = if vals.len() % 2 == 0 {
                f64::midpoint(vals[mid - 1], vals[mid])
            } else {
                vals[mid]
            };
            (k, med)
        })
        .collect())
}

fn render_mutation_plan_output(
    root: &Path,
    sliced: &[String],
    eff_shards: usize,
    format: MutationPlanFormat,
) -> String {
    if format == MutationPlanFormat::Json {
        let ws = WorkspaceGraph::discover(root);
        let mut pkgs = BTreeSet::new();
        for item in sliced {
            let p = parse_range_suffix(item).map_or(item.as_str(), |(path, _, _)| path);
            for owner in ws
                .owner_packages(p)
                .into_iter()
                .filter(|o| o.ecosystem == Ecosystem::Cargo)
            {
                pkgs.insert(owner.name.clone());
            }
        }
        let pkg_vec: Vec<String> = pkgs.into_iter().collect();
        let stages: Vec<JsonValue> = compute_escalation_stages(root, &pkg_vec)
            .iter()
            .map(|s| json_strings(s))
            .collect();
        return JsonValue::Object(vec![
            (String::from("idle"), JsonValue::Bool(false)),
            (
                String::from("effective_shards"),
                JsonValue::U64(eff_shards as u64),
            ),
            (String::from("packages"), json_strings(&pkg_vec)),
            (String::from("items"), json_strings(sliced)),
            (String::from("stages"), JsonValue::Array(stages)),
        ])
        .to_json()
            + "\n";
    }
    if sliced.is_empty() {
        return String::new();
    }
    match format {
        MutationPlanFormat::Lines | MutationPlanFormat::Json => format!("{}\n", sliced.join("\n")),
        MutationPlanFormat::Csv => format!("{}\n", sliced.join(",")),
        MutationPlanFormat::Diff => {
            let mut by_file: BTreeMap<String, Vec<(usize, usize)>> = BTreeMap::new();
            for item in sliced {
                if let Some((p, s, e)) = parse_range_suffix(item) {
                    by_file.entry(p.to_owned()).or_default().push((s, e));
                } else {
                    by_file
                        .entry(item.clone())
                        .or_default()
                        .push((1, WHOLE_FILE_LINES));
                }
            }
            let mut out = String::new();
            for (path, spans) in by_file {
                let _ = writeln!(out, "--- a/{path}\n+++ b/{path}");
                for (lo, hi) in spans {
                    let count = hi.saturating_sub(lo) + 1;
                    let _ = writeln!(out, "@@ -{lo},0 +{lo},{count} @@");
                    let rep = if count == WHOLE_FILE_LINES { 1 } else { count };
                    for _ in 0..rep {
                        out.push_str("+\n");
                    }
                }
            }
            out
        }
    }
}

#[must_use]
pub fn run_mutation_plan(root: &Path, options: &MutationPlanOptions) -> String {
    let source_items = if options.hunk_scoped || options.include_paired_tests {
        mutants_ext::collect_hunk_mutation_items(
            root,
            options.base.as_deref(),
            &options.items,
            options.include_paired_tests,
            options.hunk_scoped,
        )
        .0
    } else {
        options.items.clone()
    };
    let planned = normalize_mutation_items(&source_items, &options.includes, &options.excludes);
    let eff_shards =
        clamp_effective_shards(options.shard_total, planned.len(), options.min_per_shard);
    if options.shard_index > eff_shards {
        return if options.format == MutationPlanFormat::Json {
            JsonValue::Object(vec![
                (String::from("idle"), JsonValue::Bool(true)),
                (
                    String::from("effective_shards"),
                    JsonValue::U64(eff_shards as u64),
                ),
                (String::from("items"), JsonValue::Array(Vec::new())),
                (String::from("stages"), JsonValue::Array(Vec::new())),
            ])
            .to_json()
                + "\n"
        } else {
            String::new()
        };
    }
    let sliced: Vec<String> = if !options.weights.is_empty() || options.balance {
        let mut scored: Vec<(usize, &str, f64)> = planned
            .iter()
            .enumerate()
            .map(|(i, s)| (i, s.as_str(), mutation_item_cost(s, &options.weights, root)))
            .collect();
        scored.sort_by(|a, b| b.2.total_cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
        let mut loads = vec![0.0f64; eff_shards];
        let mut bins: Vec<Vec<(usize, String)>> = vec![Vec::new(); eff_shards];
        for (pos, item, cost) in scored {
            let best = (0..eff_shards)
                .min_by(|&a, &b| {
                    loads[a]
                        .total_cmp(&loads[b])
                        .then_with(|| bins[a].len().cmp(&bins[b].len()))
                        .then_with(|| a.cmp(&b))
                })
                .unwrap_or(0);
            bins[best].push((pos, item.to_owned()));
            loads[best] += cost;
        }
        let mut chosen = bins.swap_remove(options.shard_index - 1);
        chosen.sort_by_key(|(p, _)| *p);
        chosen.into_iter().map(|(_, s)| s).collect()
    } else {
        planned
            .into_iter()
            .enumerate()
            .filter(|(pos, _)| (pos % eff_shards) + 1 == options.shard_index)
            .map(|(_, s)| s)
            .collect()
    };
    render_mutation_plan_output(root, &sliced, eff_shards, options.format)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MutationRegisterEntry {
    pub tool: String,
    pub identity: String,
    pub function_hash: String,
    pub reason: String,
    pub date: String,
}

#[derive(Debug, Clone)]
pub struct Mutant {
    pub identity: String,
    pub status: String,
    pub function_hash: String,
    pub killed_by: Vec<String>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct KillSplit {
    pub tested: usize,
    pub overall_killed: usize,
    pub black_box_killed: usize,
    pub white_box_only_killed: usize,
}

impl KillSplit {
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn ratio(num: usize, den: usize) -> f64 {
        if den == 0 {
            0.0
        } else {
            num as f64 / den as f64
        }
    }
}

fn preprocess_bare_toml_dates(input: &str) -> String {
    input
        .lines()
        .map(|line| {
            if let Some((lhs, rhs)) = line.trim().split_once('=')
                && lhs.trim() == "date"
            {
                let v = rhs.split('#').next().unwrap_or("").trim();
                if is_valid_iso_date(v) {
                    return format!("date = \"{v}\"");
                }
            }
            line.to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[must_use]
pub fn parse_mutation_register(text: &str) -> (Vec<MutationRegisterEntry>, Vec<String>) {
    let data = match parse_toml(&preprocess_bare_toml_dates(text)) {
        Ok(d) => d,
        Err(e) => {
            return (
                Vec::new(),
                vec![format!("{MUTATION_REGISTER_REL}: does not parse: {e}")],
            );
        }
    };
    let mut problems: Vec<String> = data
        .keys()
        .filter(|k| k.as_str() != "survivor")
        .map(|k| format!("{MUTATION_REGISTER_REL}: unexpected key '{k}'"))
        .collect();
    let Some(raw) = data.get("survivor") else {
        return (Vec::new(), problems);
    };
    let Some(list) = raw.as_array() else {
        problems.push(format!(
            "{MUTATION_REGISTER_REL}: `survivor` is not a list of tables"
        ));
        return (Vec::new(), problems);
    };
    let mut entries = Vec::new();
    for (idx, item) in list.iter().enumerate() {
        let num = idx + 1;
        let Some(tbl) = item.as_table() else {
            problems.push(format!(
                "{MUTATION_REGISTER_REL}: survivor {num}: not a table"
            ));
            continue;
        };
        let get_s = |k: &str| {
            tbl.get(k)
                .and_then(TomlValue::as_str)
                .filter(|s| !s.is_empty())
        };
        let (tool, id, fh, reason, entry_date) = (
            get_s("tool"),
            get_s("identity"),
            get_s("function_hash"),
            get_s("reason"),
            get_s("date").filter(|s| is_valid_iso_date(s)),
        );
        let mut faults = Vec::new();
        for (k, v) in [
            ("tool", tool),
            ("identity", id),
            ("function_hash", fh),
            ("reason", reason),
        ] {
            if v.is_none() {
                faults.push(format!("`{k}` missing"));
            }
        }
        if fh.is_some_and(|s| !s.starts_with("sha256:")) {
            faults.push(String::from(
                "`function_hash` does not start with `sha256:`",
            ));
        }
        if reason.is_some_and(|s| s.chars().count() < 20) {
            faults.push(String::from("`reason` shorter than 20 characters"));
        }
        if entry_date.is_none() {
            faults.push(String::from("`date` missing or not a TOML date"));
        }
        if faults.is_empty()
            && let (Some(t), Some(i), Some(h), Some(r), Some(d)) =
                (tool, id, fh, reason, entry_date)
        {
            entries.push(MutationRegisterEntry {
                tool: t.to_owned(),
                identity: i.to_owned(),
                function_hash: h.to_owned(),
                reason: r.to_owned(),
                date: d.to_owned(),
            });
        } else {
            problems.push(format!(
                "{MUTATION_REGISTER_REL}: survivor {num}: {}",
                faults.join("; ")
            ));
        }
    }
    (entries, problems)
}

fn opens_unit(line: &str) -> bool {
    !line.trim().is_empty()
        && !line.starts_with("//")
        && !matches!(
            line.as_bytes().first(),
            Some(b' ' | b'\t' | b'}' | b')' | b']')
        )
}

fn closes_unit(line: &str) -> bool {
    !line.trim().is_empty() && matches!(line.as_bytes().first(), Some(b'}' | b')' | b']'))
}

#[must_use]
pub fn mutation_unit_bounds(lines: &[&str], line: usize) -> (usize, usize) {
    if lines.is_empty() {
        return (0, 0);
    }
    let mut start = line.min(lines.len()).saturating_sub(1);
    while start > 0 && !opens_unit(lines[start]) {
        start -= 1;
    }
    let mut end = start + 1;
    while end < lines.len() && !opens_unit(lines[end]) && !closes_unit(lines[end]) {
        end += 1;
    }
    if end < lines.len() && closes_unit(lines[end]) {
        end += 1;
    }
    (start, end)
}

fn hash_unit_lines(lines: &[&str], start: usize, end: usize) -> String {
    if lines.is_empty() {
        return String::from("unknown");
    }
    let text = lines[start.min(lines.len())..end.min(lines.len())]
        .iter()
        .map(|l| l.trim_end())
        .collect::<Vec<_>>()
        .join("\n");
    format!("sha256:{}", sha256_hex(text.as_bytes()))
}

fn parse_pos_pair(val: Option<&JsonValue>) -> Option<(usize, usize)> {
    let items = val?.as_array()?;
    if items.len() != 2 {
        return None;
    }
    let first = usize::try_from(items[0].as_i64()?).ok()?;
    let second = usize::try_from(items[1].as_i64()?).ok()?;
    (first > 0).then_some((first, second))
}

fn normalize_test_path(raw: &str) -> String {
    let cleaned = raw.trim().replace('\\', "/");
    let stripped = cleaned.strip_prefix("./").unwrap_or(&cleaned);
    stripped
        .split_once("::")
        .map_or(stripped, |(h, _)| h)
        .to_owned()
}

fn parse_neutral_mutants(text: &str, root: &Path) -> (Vec<Mutant>, Vec<String>) {
    let mut mutants = Vec::new();
    let mut problems = Vec::new();
    let mut cache: BTreeMap<String, String> = BTreeMap::new();
    for (idx, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let num = idx + 1;
        let Ok(raw) = parse_json(line) else {
            problems.push(format!("mutants line {num}: not a JSON object"));
            continue;
        };
        let (file, mutator, repl, status) = (
            raw.get("file")
                .and_then(JsonValue::as_str)
                .filter(|s| !s.is_empty()),
            raw.get("mutator")
                .and_then(JsonValue::as_str)
                .filter(|s| !s.is_empty()),
            raw.get("replacement").map_or(Some(""), JsonValue::as_str),
            raw.get("status")
                .and_then(JsonValue::as_str)
                .filter(|s| MUTANT_STATES.contains(s)),
        );
        let start = parse_pos_pair(raw.get("start"));
        let end = parse_pos_pair(raw.get("end").or_else(|| raw.get("start")));
        let unit = raw.get("unit").map(|v| parse_pos_pair(Some(v)));
        let (
            Some(file_s),
            Some(mut_s),
            Some(repl_s),
            Some(state_str),
            Some((sl, sc)),
            Some((el, ec)),
        ) = (file, mutator, repl, status, start, end)
        else {
            problems.push(format!("mutants line {num}: invalid mutant record"));
            continue;
        };
        let unit_opt = match unit {
            Some(Some((u0, u1))) if u0 <= sl && sl <= u1 => Some((u0, u1)),
            Some(_) => {
                problems.push(format!("mutants line {num}: invalid `unit` range"));
                continue;
            }
            None => None,
        };
        let src = cache
            .entry(file_s.to_owned())
            .or_insert_with(|| fs::read_to_string(root.join(file_s)).unwrap_or_default());
        let src_lines: Vec<&str> = src.lines().collect();
        let (us, ue) =
            unit_opt.map_or_else(|| mutation_unit_bounds(&src_lines, sl), |(a, b)| (a - 1, b));
        let rel_start = sl.saturating_sub(us);
        let rel_end = el.saturating_sub(us);
        let collapsed: String = repl_s
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(60)
            .collect();
        let killed_by = match raw.get("killed_by") {
            Some(JsonValue::Str(s)) if !s.trim().is_empty() => vec![normalize_test_path(s)],
            Some(JsonValue::Array(arr)) => arr
                .iter()
                .filter_map(JsonValue::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(normalize_test_path)
                .collect(),
            _ => Vec::new(),
        };
        mutants.push(Mutant {
            identity: format!("{file_s}:{mut_s}:{collapsed}@{rel_start}:{sc}-{rel_end}:{ec}"),
            status: state_str.to_owned(),
            function_hash: hash_unit_lines(&src_lines, us, ue),
            killed_by,
        });
    }
    (mutants, problems)
}

#[derive(Debug, Clone)]
pub struct MutationSurvivorsOptions {
    pub tool: Option<String>,
    pub mutants_path: Option<PathBuf>,
    pub mutants_stdin: Option<String>,
    pub register_path: Option<PathBuf>,
    pub only: Vec<String>,
    pub black_box_prefixes: Vec<String>,
    pub min_black_box_kill_rate: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct MutationSurvivorsReport {
    pub ok: bool,
    pub tool: String,
    pub mutants_count: usize,
    pub split: KillSplit,
    pub black_box_prefixes: Vec<String>,
    pub min_black_box_kill_rate: Option<f64>,
    pub lines: Vec<String>,
    pub problems: Vec<String>,
}

impl MutationSurvivorsReport {
    #[must_use]
    pub fn format_text(&self) -> String {
        let mut out = String::new();
        for l in &self.lines {
            let _ = writeln!(out, "{l}");
        }
        if self.problems.is_empty() {
            let _ = writeln!(out, "mutation: green");
        } else {
            for p in &self.problems {
                let _ = writeln!(out, "mutation: red: {p}");
            }
        }
        out
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        JsonValue::Object(vec![
            (String::from("tool"), JsonValue::Str(self.tool.clone())),
            (String::from("green"), JsonValue::Bool(self.ok)),
            (
                String::from("mutants"),
                JsonValue::U64(self.mutants_count as u64),
            ),
            (
                String::from("tested"),
                JsonValue::U64(self.split.tested as u64),
            ),
            (
                String::from("overall_killed"),
                JsonValue::U64(self.split.overall_killed as u64),
            ),
            (
                String::from("overall_kill_rate"),
                json_f64(round_four_decimals(KillSplit::ratio(
                    self.split.overall_killed,
                    self.split.tested,
                ))),
            ),
            (
                String::from("black_box_killed"),
                JsonValue::U64(self.split.black_box_killed as u64),
            ),
            (
                String::from("black_box_kill_rate"),
                json_f64(round_four_decimals(KillSplit::ratio(
                    self.split.black_box_killed,
                    self.split.tested,
                ))),
            ),
            (
                String::from("white_box_only_killed"),
                JsonValue::U64(self.split.white_box_only_killed as u64),
            ),
            (
                String::from("min_black_box_kill_rate"),
                self.min_black_box_kill_rate
                    .map_or(JsonValue::Null, json_f64),
            ),
            (
                String::from("black_box_prefixes"),
                json_strings(&self.black_box_prefixes),
            ),
            (String::from("problems"), json_strings(&self.problems)),
        ])
        .to_json()
    }
}

#[must_use]
pub fn changed_mutation_scope(root: &Path, base: Option<&str>, ranges: bool) -> Vec<String> {
    let resolved = resolve_base_commit(root, base);
    if !ranges {
        return match resolved {
            Some(ref b) => git_changed_files(root, b),
            None => git_tracked_files(root).unwrap_or_default(),
        };
    }
    let mut by_file: BTreeMap<String, Vec<(usize, usize)>> = BTreeMap::new();
    if let Some(ref b) = resolved {
        let diff = git_raw_output(
            root,
            &[
                "-c",
                "core.quotepath=false",
                "diff",
                "-U0",
                "-M",
                "--diff-filter=AMCR",
                b,
            ],
        )
        .unwrap_or_default();
        let mut cur: Option<String> = None;
        for line in diff.lines() {
            if let Some(p) = line.strip_prefix("+++ b/") {
                cur = Some(p.trim_end_matches('\t').to_owned());
            } else if let Some(rest) = line.strip_prefix("@@ ")
                && let Some(idx) = rest.find(" +")
            {
                let tok = rest[idx + 2..].split_whitespace().next().unwrap_or("");
                let (s, c) = tok.split_once(',').unwrap_or((tok, "1"));
                if let (Ok(st), Ok(cnt), Some(p)) = (s.parse::<usize>(), c.parse::<usize>(), &cur)
                    && cnt > 0
                {
                    by_file
                        .entry(p.clone())
                        .or_default()
                        .push((st, st + cnt - 1));
                }
            }
        }
    }
    let mut out = Vec::new();
    for (p, spans) in by_file {
        for (lo, hi) in merge_line_spans(spans) {
            out.push(format!("{p}:{lo}-{hi}"));
        }
    }
    out
}

#[must_use]
#[allow(clippy::too_many_lines)]
pub fn evaluate_mutation_survivors(
    root: &Path,
    options: &MutationSurvivorsOptions,
) -> MutationSurvivorsReport {
    let prefixes: Vec<String> = if options.black_box_prefixes.is_empty() {
        DEFAULT_BLACK_BOX_PREFIXES
            .iter()
            .map(|s| (*s).to_owned())
            .collect()
    } else {
        options
            .black_box_prefixes
            .iter()
            .flat_map(|s| s.split(','))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect()
    };
    let register_path = options.register_path.as_ref().map_or_else(
        || root.join(MUTATION_REGISTER_REL),
        |p| resolve_under(root, p),
    );
    let (registered, mut problems) = if register_path.exists() {
        fs::read_to_string(&register_path).map_or_else(
            |e| (Vec::new(), vec![e.to_string()]),
            |t| parse_mutation_register(&t),
        )
    } else if options.register_path.is_some()
        && options.mutants_path.is_none()
        && options.mutants_stdin.is_none()
    {
        (
            Vec::new(),
            vec![format!(
                "{}: missing mutation register",
                register_path.display()
            )],
        )
    } else {
        (Vec::new(), Vec::new())
    };

    let tool = options
        .tool
        .clone()
        .unwrap_or_else(|| String::from("default"));
    let raw_mutants = match (&options.mutants_stdin, &options.mutants_path) {
        (Some(s), _) => s.clone(),
        (None, Some(p)) => {
            let Ok(t) = fs::read_to_string(resolve_under(root, p)) else {
                problems.push(format!(
                    "{}: missing; convert the tool's report to it first",
                    p.display()
                ));
                return MutationSurvivorsReport {
                    ok: false,
                    tool,
                    mutants_count: 0,
                    split: KillSplit::default(),
                    black_box_prefixes: prefixes,
                    min_black_box_kill_rate: options.min_black_box_kill_rate,
                    lines: Vec::new(),
                    problems,
                };
            };
            t
        }
        (None, None) => {
            return MutationSurvivorsReport {
                ok: problems.is_empty(),
                tool: options
                    .tool
                    .clone()
                    .unwrap_or_else(|| String::from("register")),
                mutants_count: 0,
                split: KillSplit::default(),
                black_box_prefixes: prefixes,
                min_black_box_kill_rate: options.min_black_box_kill_rate,
                lines: vec![format!(
                    "mutation-register: {} valid survivor entry/entries",
                    registered.len()
                )],
                problems,
            };
        }
    };

    let (mutants, unread) = parse_cargo_mutants_outcomes_json(&raw_mutants, root)
        .unwrap_or_else(|| parse_neutral_mutants(&raw_mutants, root));
    problems.extend(unread);
    let scope_files: BTreeSet<String> = options
        .only
        .iter()
        .flat_map(|s| s.split(','))
        .filter(|s| !s.is_empty())
        .map(|s| parse_range_suffix(s).map_or(s, |(p, _, _)| p).to_owned())
        .collect();
    let mutant_files: BTreeSet<String> = mutants
        .iter()
        .map(|m| m.identity.split(':').next().unwrap_or("").to_owned())
        .collect();
    let in_scope: Vec<&MutationRegisterEntry> = registered
        .iter()
        .filter(|e| {
            let file = e.identity.split(':').next().unwrap_or("");
            e.tool == tool && (scope_files.contains(file) || mutant_files.contains(file))
        })
        .collect();

    if mutants.is_empty() {
        problems.push(format!(
            "{tool}: no mutant reported; the run did not happen or its results were not read"
        ));
        return MutationSurvivorsReport {
            ok: false,
            tool,
            mutants_count: 0,
            split: KillSplit::default(),
            black_box_prefixes: prefixes,
            min_black_box_kill_rate: options.min_black_box_kill_rate,
            lines: Vec::new(),
            problems,
        };
    }

    let mut unclaimed: BTreeMap<(String, String), usize> = BTreeMap::new();
    for e in &in_scope {
        *unclaimed
            .entry((e.identity.clone(), e.function_hash.clone()))
            .or_insert(0) += 1;
    }
    let mut claim = |id: &str, hash: &str| -> bool {
        if let Some(c) = unclaimed.get_mut(&(id.to_owned(), hash.to_owned()))
            && *c > 0
        {
            *c -= 1;
            return true;
        }
        false
    };

    for m in &mutants {
        if m.status == "undecided" {
            problems.push(format!(
                "{}: undecided; the run did not decide it",
                m.identity
            ));
        } else if matches!(m.status.as_str(), "survived" | "uncovered")
            && !claim(&m.identity, &m.function_hash)
        {
            let stanza = format!(
                "[[survivor]]\ntool = {}\nidentity = {}\nfunction_hash = \"{}\"\nreason = \"<why this mutant is equivalent, twenty characters or more>\"\ndate = {}",
                escape_json_string(&tool),
                escape_json_string(&m.identity),
                m.function_hash,
                today_iso()
            );
            problems.push(format!(
                "{}: {} and not in {MUTATION_REGISTER_REL}; register if equivalent:\n{stanza}",
                m.identity, m.status
            ));
        } else if m.status == "timeout" && claim(&m.identity, &m.function_hash) {
            problems.push(format!("{}: timeout matches a register entry", m.identity));
        }
    }
    for e in &in_scope {
        if claim(&e.identity, &e.function_hash) {
            problems.push(format!(
                "{}: register entry is stale; delete it from {MUTATION_REGISTER_REL}",
                e.identity
            ));
        }
    }

    let mut split = KillSplit::default();
    let norm_prefs: Vec<String> = prefixes
        .iter()
        .map(|p| format!("{}/", p.trim().replace('\\', "/").trim_end_matches('/')))
        .collect();
    for m in &mutants {
        if matches!(
            m.status.as_str(),
            "killed" | "survived" | "uncovered" | "timeout"
        ) {
            split.tested += 1;
        }
        if matches!(m.status.as_str(), "killed" | "timeout") {
            split.overall_killed += 1;
            if m.killed_by
                .iter()
                .any(|p| norm_prefs.iter().any(|pref| p.starts_with(pref)))
            {
                split.black_box_killed += 1;
            } else if !m.killed_by.is_empty() {
                split.white_box_only_killed += 1;
            }
        }
    }
    let live_count = mutants
        .iter()
        .filter(|m| matches!(m.status.as_str(), "survived" | "uncovered"))
        .count();
    let mut lines = vec![format!(
        "{tool}: {}/{} killed, {live_count} live, {} registered in scope",
        split.overall_killed,
        mutants.len(),
        in_scope.len()
    )];
    let bb_rate = KillSplit::ratio(split.black_box_killed, split.tested);
    if let Some(min_bb) = options.min_black_box_kill_rate
        && bb_rate < min_bb
    {
        problems.push(format!(
            "{tool}: black-box kill rate {:.1}% ({}/{}) is below minimum {:.1}%",
            bb_rate * 100.0,
            split.black_box_killed,
            split.tested,
            min_bb * 100.0
        ));
    }
    if mutants.iter().any(|m| !m.killed_by.is_empty()) || options.min_black_box_kill_rate.is_some()
    {
        lines.push(format!(
            "mutation: kill-rate: overall {:.1}% ({}/{}), black-box {:.1}% ({}/{})",
            KillSplit::ratio(split.overall_killed, split.tested) * 100.0,
            split.overall_killed,
            split.tested,
            bb_rate * 100.0,
            split.black_box_killed,
            split.tested
        ));
    }
    MutationSurvivorsReport {
        ok: problems.is_empty(),
        tool,
        mutants_count: mutants.len(),
        split,
        black_box_prefixes: prefixes,
        min_black_box_kill_rate: options.min_black_box_kill_rate,
        lines,
        problems,
    }
}

#[derive(Debug, Clone, Default)]
pub struct ChangedTestsOptions {
    pub base: Option<String>,
    pub suites: Vec<String>,
    pub include_tier1: bool,
    pub list_only: bool,
}

#[derive(Debug, Clone)]
pub struct ChangedTestsReport {
    pub ok: bool,
    pub base: Option<String>,
    pub changed_files: Vec<String>,
    pub impacted_tests: Vec<String>,
    pub messages: Vec<String>,
}

impl ChangedTestsReport {
    #[must_use]
    pub fn format_text(&self) -> String {
        let mut out = String::new();
        for m in &self.messages {
            let _ = writeln!(out, "{m}");
        }
        for t in &self.impacted_tests {
            let _ = writeln!(out, "{t}");
        }
        out
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        JsonValue::Object(vec![
            (String::from("ok"), JsonValue::Bool(self.ok)),
            (
                String::from("base"),
                self.base
                    .as_ref()
                    .map_or(JsonValue::Null, |b| JsonValue::Str(b.clone())),
            ),
            (
                String::from("changed_files"),
                json_strings(&self.changed_files),
            ),
            (
                String::from("impacted_tests"),
                json_strings(&self.impacted_tests),
            ),
            (String::from("messages"), json_strings(&self.messages)),
        ])
        .to_json()
    }
}

fn is_test_file_heuristic(path: &str) -> bool {
    if !SOURCE_SUFFIXES.iter().any(|ext| path.ends_with(ext)) {
        return false;
    }
    let fname = Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    if has_ext_ci(path, "rs") {
        return fname == "tests.rs"
            || fname.ends_with("_test.rs")
            || fname.ends_with("_tests.rs")
            || path.starts_with("tests/")
            || path.contains("/tests/");
    }
    if TS_JS_SUFFIXES.iter().any(|ext| path.ends_with(ext)) {
        return fname.contains(".test.")
            || fname.contains(".spec.")
            || fname.starts_with("test_")
            || path.contains("/__tests__/");
    }
    fname.starts_with("test_")
        || fname.ends_with("_test.py")
        || fname.ends_with("_test.go")
        || fname.contains(".test.")
        || fname.contains(".spec.")
        || path.starts_with("tests/")
        || path.contains("/tests/")
        || path.contains("/__tests__/")
}

fn pkg_tests_prefix(pkg_root: &str) -> String {
    if pkg_root == "." {
        String::from("tests")
    } else {
        format!("{pkg_root}/tests")
    }
}

fn is_rust_integration_entrypoint(cand: &str, tests_prefix: &str) -> bool {
    let Some(rest) = cand
        .strip_prefix(tests_prefix)
        .and_then(|s| s.strip_prefix('/'))
    else {
        return false;
    };
    if !has_ext_ci(rest, "rs") {
        return false;
    }
    match rest.split_once('/') {
        None => true,
        Some((_, tail)) => tail == "main.rs",
    }
}

fn is_rust_integration_submodule(path: &str, cargo_roots: &[String]) -> bool {
    if !has_ext_ci(path, "rs") {
        return false;
    }
    for proot in cargo_roots {
        let tpref = pkg_tests_prefix(proot);
        if let Some(rest) = path.strip_prefix(&tpref).and_then(|s| s.strip_prefix('/'))
            && let Some((_, tail)) = rest.split_once('/')
            && tail != "main.rs"
        {
            return true;
        }
    }
    false
}

fn resolve_rust_test_path_to_entrypoints(
    root: &Path,
    path: &str,
    cargo_roots: &[String],
    all_set: &BTreeSet<&str>,
) -> Vec<String> {
    for proot in cargo_roots {
        let tpref = pkg_tests_prefix(proot);
        if let Some(rest) = path.strip_prefix(&tpref).and_then(|s| s.strip_prefix('/'))
            && let Some((subdir, tail)) = rest.split_once('/')
        {
            if tail == "main.rs" {
                return vec![path.to_owned()];
            }
            let main_cand = format!("{tpref}/{subdir}/main.rs");
            if all_set.contains(main_cand.as_str()) {
                return vec![main_cand];
            }
            let mod_decl = format!("mod {subdir};");
            let mut importers = Vec::new();
            for &cand in all_set {
                if is_rust_integration_entrypoint(cand, &tpref)
                    && fs::read_to_string(root.join(cand)).is_ok_and(|c| c.contains(&mod_decl))
                {
                    importers.push(cand.to_owned());
                }
            }
            if !importers.is_empty() {
                return importers;
            }
        }
    }
    vec![path.to_owned()]
}

fn collect_same_crate_unit_tests(
    path: &str,
    stem: &str,
    tests_prefix: &str,
    all_set: &BTreeSet<&str>,
    impacted: &mut BTreeSet<String>,
) {
    let dir = path.rsplit_once('/').map_or("", |(d, _)| d);
    let prefix = if dir.is_empty() {
        String::new()
    } else {
        format!("{dir}/")
    };
    for cand in [
        format!("{prefix}{stem}_tests.rs"),
        format!("{prefix}{stem}_test.rs"),
        format!("{prefix}tests.rs"),
        format!("{prefix}{stem}/tests.rs"),
    ] {
        if all_set.contains(cand.as_str()) {
            impacted.insert(cand);
        }
    }
    if stem != "mod" && stem != "main" {
        for exact in [
            format!("{tests_prefix}/{stem}.rs"),
            format!("{tests_prefix}/{stem}_test.rs"),
            format!("{tests_prefix}/{stem}_tests.rs"),
        ] {
            if all_set.contains(exact.as_str()) {
                impacted.insert(exact);
            }
        }
        if stem != "lib" {
            let pref = format!("{tests_prefix}/{stem}_");
            for &cand in all_set {
                if cand.starts_with(&pref) && is_rust_integration_entrypoint(cand, tests_prefix) {
                    impacted.insert(cand.to_owned());
                }
            }
        }
    }
}

fn pkg_src_prefix(pkg_root: &str) -> String {
    if pkg_root == "." {
        String::from("src")
    } else {
        format!("{pkg_root}/src")
    }
}

fn expand_cargo_reverse_cone(
    root: &Path,
    ws: &WorkspaceGraph,
    cone_trigger_paths: &[String],
    all_set: &BTreeSet<&str>,
    impacted: &mut BTreeSet<String>,
) {
    if cone_trigger_paths.is_empty() {
        return;
    }
    let affected_names: BTreeSet<String> = ws
        .affected_packages(cone_trigger_paths)
        .into_iter()
        .collect();
    for pkg in ws
        .packages
        .iter()
        .filter(|p| p.ecosystem == Ecosystem::Cargo)
    {
        if !affected_names.contains(&pkg.name) {
            continue;
        }
        let tpref = pkg_tests_prefix(&pkg.root);
        for &cand in all_set.range(tpref.as_str()..) {
            if !cand.starts_with(&tpref) {
                break;
            }
            if is_rust_integration_entrypoint(cand, &tpref) {
                impacted.insert(cand.to_owned());
            }
        }
        let src_pref = format!("{}/", pkg_src_prefix(&pkg.root));
        let lib_rs = format!("{src_pref}lib.rs");
        let main_rs = format!("{src_pref}main.rs");
        let mut src_files = Vec::new();
        let mut first_unit_test: Option<&str> = None;
        for &cand in all_set.range(src_pref.as_str()..) {
            if !cand.starts_with(&src_pref) {
                break;
            }
            if has_ext_ci(cand, "rs") {
                if is_test_file_heuristic(cand) {
                    first_unit_test = Some(cand);
                    break;
                }
                src_files.push(cand);
            }
        }
        if first_unit_test.is_none() {
            let mut probe = Vec::with_capacity(src_files.len());
            for entry in [lib_rs.as_str(), main_rs.as_str()] {
                if let Some(&cand) = all_set.get(entry) {
                    probe.push(cand);
                }
            }
            for cand in src_files {
                if cand != lib_rs && cand != main_rs {
                    probe.push(cand);
                }
            }
            first_unit_test = probe.into_iter().find(|&cand| {
                fs::read_to_string(root.join(cand)).is_ok_and(|c| rust_has_cfg_test(&c))
            });
        }
        if let Some(found) = first_unit_test {
            let bin_pref = format!("{src_pref}bin/");
            if found.starts_with(&bin_pref)
                || (!all_set.contains(lib_rs.as_str()) && !all_set.contains(main_rs.as_str()))
            {
                impacted.insert(found.to_owned());
            } else {
                if all_set.contains(lib_rs.as_str()) {
                    impacted.insert(lib_rs);
                }
                if all_set.contains(main_rs.as_str()) {
                    impacted.insert(main_rs);
                }
            }
        }
    }
}

#[must_use]
pub fn map_changed_files_to_tests(
    root: &Path,
    changed: &[String],
    all_files: &[String],
) -> Vec<String> {
    let ws = WorkspaceGraph::discover_from_files(root, all_files);
    let cargo_roots: Vec<String> = ws
        .packages
        .iter()
        .filter(|p| p.ecosystem == Ecosystem::Cargo)
        .map(|p| p.root.clone())
        .collect();
    let effective_roots = if cargo_roots.is_empty() {
        vec![String::from(".")]
    } else {
        cargo_roots
    };
    let all_set: BTreeSet<&str> = all_files.iter().map(String::as_str).collect();
    let test_candidates: Vec<&String> = all_files
        .iter()
        .filter(|p| is_test_file_heuristic(p))
        .collect();

    let mut impacted = BTreeSet::new();
    let mut cone_trigger_paths: Vec<String> = Vec::new();

    for path in changed {
        if is_test_file_heuristic(path) {
            if has_ext_ci(path, "rs") {
                for ep in
                    resolve_rust_test_path_to_entrypoints(root, path, &effective_roots, &all_set)
                {
                    impacted.insert(ep);
                }
            } else {
                impacted.insert(path.clone());
            }
            continue;
        }
        let p = Path::new(path);
        let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("");
        if ext == "rs" {
            if path.contains("/benches/")
                || path.starts_with("benches/")
                || path.contains("/examples/")
                || path.starts_with("examples/")
            {
                continue;
            }
            if fs::read_to_string(root.join(path)).is_ok_and(|c| rust_has_cfg_test(&c)) {
                impacted.insert(path.clone());
            }
            let owners: Vec<_> = ws
                .owner_packages(path)
                .into_iter()
                .filter(|pkg| pkg.ecosystem == Ecosystem::Cargo)
                .collect();
            if owners.is_empty() {
                collect_same_crate_unit_tests(path, stem, "tests", &all_set, &mut impacted);
                for &cand in &all_set {
                    if is_rust_integration_entrypoint(cand, "tests") {
                        impacted.insert(cand.to_owned());
                    }
                }
            } else {
                for owner in owners {
                    let tpref = pkg_tests_prefix(&owner.root);
                    collect_same_crate_unit_tests(path, stem, &tpref, &all_set, &mut impacted);
                }
                cone_trigger_paths.push(path.clone());
            }
        } else if path.ends_with("Cargo.toml") {
            cone_trigger_paths.push(path.clone());
        } else if ext == "py" {
            let (a, b) = (format!("test_{stem}.py"), format!("{stem}_test.py"));
            for cand in &test_candidates {
                let cname = Path::new(cand.as_str())
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("");
                if cname == a || cname == b {
                    impacted.insert((*cand).clone());
                }
            }
        } else if matches!(ext, "ts" | "tsx" | "js" | "jsx" | "mts" | "mjs") {
            let (a, b) = (format!("{stem}.test."), format!("{stem}.spec."));
            for cand in &test_candidates {
                let cname = Path::new(cand.as_str())
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("");
                if cname.starts_with(&a) || cname.starts_with(&b) {
                    impacted.insert((*cand).clone());
                }
            }
        }
    }
    expand_cargo_reverse_cone(root, &ws, &cone_trigger_paths, &all_set, &mut impacted);
    impacted.into_iter().collect()
}

struct BindingSuiteRow {
    name: String,
    gate: String,
    globs: Vec<String>,
    run_files: Option<String>,
}

fn parse_binding_suites(binding: &str) -> Vec<BindingSuiteRow> {
    let rows = markdown_table_rows(&markdown_section(binding, "## Tests"));
    rows.iter()
        .filter(|r| r.len() == 4 && !r[0].eq_ignore_ascii_case("suite") && !r[0].starts_with('<'))
        .filter_map(|r| {
            let globs = extract_backticked(&r[2]);
            if globs.is_empty() {
                return None;
            }
            let raw_run = r[3].trim();
            let run_trimmed = raw_run.trim_matches('`').trim();
            let run_files = if run_trimmed.is_empty()
                || run_trimmed.starts_with("none")
                || run_trimmed.starts_with('<')
            {
                None
            } else {
                extract_backticked(raw_run)
                    .into_iter()
                    .next()
                    .or_else(|| Some(run_trimmed.to_owned()))
            };
            Some(BindingSuiteRow {
                name: r[0].trim_matches('`').trim().to_owned(),
                gate: r[1].trim_matches('`').trim().to_owned(),
                globs,
                run_files,
            })
        })
        .collect()
}

fn select_suites<'a>(
    binding: &str,
    suites: &'a [BindingSuiteRow],
    options: &ChangedTestsOptions,
) -> Result<Vec<&'a BindingSuiteRow>, String> {
    let named: Vec<&str> = options
        .suites
        .iter()
        .map(String::as_str)
        .filter(|s| *s != "all")
        .collect();
    if !named.is_empty() {
        let mut selected = Vec::new();
        for req in named {
            let Some(found) = suites.iter().find(|s| s.name == req) else {
                return Err(format!("changed_tests: red: unknown suite '{req}'"));
            };
            selected.push(found);
        }
        return Ok(selected);
    }
    let push_env = std::env::var("RATCHET_CHECK_PUSH").unwrap_or_default();
    let everything = options.suites.iter().any(|s| s == "all")
        || options.include_tier1
        || !push_env.trim().is_empty();
    if everything {
        return Ok(suites.iter().collect());
    }
    let gate_rows = crate::triggers::parse_binding_gate_rows(binding);
    let deferred: Vec<&BindingSuiteRow> = suites
        .iter()
        .filter(|suite| {
            gate_rows.iter().any(|row| {
                row.command.trim() == suite.gate && row.tier.trim() != "0" && row.tier.trim() != "1"
            })
        })
        .collect();
    if deferred.is_empty() {
        Ok(suites.iter().collect())
    } else {
        Ok(deferred)
    }
}

fn build_batched_cargo_test_args(
    root: &Path,
    parts: &[String],
    files: &[String],
    ws: &WorkspaceGraph,
) -> Option<Vec<String>> {
    if parts.first().map(String::as_str) != Some("cargo")
        || !matches!(parts.get(1).map(String::as_str), Some("nextest" | "test"))
        || !files.iter().all(|f| has_ext_ci(f, "rs"))
    {
        return None;
    }
    let mut pkgs = BTreeSet::new();
    let mut all_pkgs_have_lib = true;
    let mut has_unit = false;
    let mut has_bin_unit = false;
    let mut has_integ = false;
    for f in files {
        let owners: Vec<_> = ws
            .owner_packages(f)
            .into_iter()
            .filter(|p| p.ecosystem == Ecosystem::Cargo)
            .collect();
        for owner in owners {
            pkgs.insert(owner.name.clone());
            let src_pref = pkg_src_prefix(&owner.root);
            if !root.join(format!("{src_pref}/lib.rs")).is_file() {
                all_pkgs_have_lib = false;
            }
            let tpref = pkg_tests_prefix(&owner.root);
            if f.starts_with(&format!("{tpref}/")) {
                has_integ = true;
            } else {
                has_unit = true;
                if f == &format!("{src_pref}/main.rs") || f.starts_with(&format!("{src_pref}/bin/"))
                {
                    has_bin_unit = true;
                }
            }
        }
    }
    if pkgs.is_empty() {
        return None;
    }
    let (head, tail) = parts
        .iter()
        .position(|p| p == "--")
        .map_or((parts, &[][..]), |idx| (&parts[..idx], &parts[idx..]));
    let mut argv: Vec<String> = head
        .iter()
        .filter(|p| p.as_str() != "--workspace")
        .cloned()
        .collect();
    for pkg in &pkgs {
        argv.push(String::from("-p"));
        argv.push(pkg.clone());
    }
    if has_unit && !has_integ && all_pkgs_have_lib && !has_bin_unit {
        argv.push(String::from("--lib"));
    } else if has_integ {
        argv.push(String::from("--tests"));
    }
    let trailing: Vec<String> = tail
        .iter()
        .skip_while(|p| p.as_str() == "--")
        .cloned()
        .collect();
    if !trailing.is_empty() {
        argv.push(String::from("--"));
        argv.extend(trailing);
    }
    Some(argv)
}

fn execute_suite_files(
    root: &Path,
    suite: &BindingSuiteRow,
    files: &[String],
    ws: &WorkspaceGraph,
    messages: &mut Vec<String>,
) -> bool {
    let Some(ref cmd_str) = suite.run_files else {
        messages.push(format!(
            "changed_tests: {}: {} file(s) not run (cannot run by file); `{}` runs it whole",
            suite.name,
            files.len(),
            suite.gate
        ));
        return true;
    };
    messages.push(format!(
        "changed_tests: {}: running {} file(s) through `{cmd_str}`",
        suite.name,
        files.len()
    ));
    let mut parts = shlex_split(cmd_str);
    if let Some(batched) = build_batched_cargo_test_args(root, &parts, files, ws) {
        parts = batched;
    } else {
        parts.extend(files.iter().cloned());
    }
    let prog = &parts[0];
    let args = &parts[1..];
    match Command::new(prog).args(args).current_dir(root).output() {
        Ok(out) => {
            let stdout_s = String::from_utf8_lossy(&out.stdout);
            let stderr_s = String::from_utf8_lossy(&out.stderr);
            if !stdout_s.trim().is_empty() {
                messages.push(stdout_s.trim_end().to_owned());
            }
            if !stderr_s.trim().is_empty() {
                messages.push(stderr_s.trim_end().to_owned());
            }
            out.status.success()
        }
        Err(err) => {
            messages.push(format!(
                "changed_tests: {}: cannot run {prog}: {err}",
                suite.name
            ));
            false
        }
    }
}

#[must_use]
#[allow(clippy::too_many_lines)]
pub fn run_changed_tests(root: &Path, options: &ChangedTestsOptions) -> ChangedTestsReport {
    let Some(base_ref) = resolve_base_commit(root, options.base.as_deref()) else {
        return ChangedTestsReport {
            ok: true,
            base: None,
            changed_files: Vec::new(),
            impacted_tests: Vec::new(),
            messages: vec![String::from(
                "changed_tests: green: there is no commit to compare the tree with; nothing is run",
            )],
        };
    };
    let (changed, all_files) = git_changed_and_seen_files(root, &base_ref);
    let mut impacted: BTreeSet<String> = map_changed_files_to_tests(root, &changed, &all_files)
        .into_iter()
        .collect();
    let mut clashes = Vec::new();
    let binding = fs::read_to_string(root.join(BINDING_REL)).unwrap_or_default();
    let suites = parse_binding_suites(&binding);
    if !binding.is_empty() {
        for path in &changed {
            let owners: Vec<&str> = suites
                .iter()
                .filter(|s| matches_any_glob(path, &s.globs))
                .map(|s| s.name.as_str())
                .collect();
            if owners.len() > 1 {
                clashes.push(format!(
                    "{path} matches multiple suites: {}",
                    owners.join(", ")
                ));
            }
        }
        let rows = markdown_table_rows(&markdown_section(&binding, "## Tests"));
        for r in rows
            .iter()
            .filter(|r| r.len() == 3 && !r[0].eq_ignore_ascii_case("sources"))
        {
            let (srcs, tests) = (extract_backticked(&r[0]), extract_backticked(&r[2]));
            if changed.iter().any(|p| matches_any_glob(p, &srcs)) {
                for cand in &all_files {
                    if matches_any_glob(cand, &tests) {
                        impacted.insert(cand.clone());
                    }
                }
            }
        }
    }
    if !clashes.is_empty() {
        return ChangedTestsReport {
            ok: false,
            base: Some(base_ref),
            changed_files: changed,
            impacted_tests: Vec::new(),
            messages: vec![format!(
                "changed_tests: red: {BINDING_REL}: {}",
                clashes.join("; ")
            )],
        };
    }
    if options.list_only || suites.is_empty() {
        let impacted_vec: Vec<String> = impacted.into_iter().collect();
        let msg = if impacted_vec.is_empty() {
            String::from("changed_tests: green: no impacted test files found")
        } else {
            format!(
                "changed_tests: green: {} impacted test file(s)",
                impacted_vec.len()
            )
        };
        return ChangedTestsReport {
            ok: true,
            base: Some(base_ref),
            changed_files: changed,
            impacted_tests: impacted_vec,
            messages: vec![msg],
        };
    }

    let scoped = match select_suites(&binding, &suites, options) {
        Ok(s) => s,
        Err(msg) => {
            return ChangedTestsReport {
                ok: false,
                base: Some(base_ref),
                changed_files: changed,
                impacted_tests: Vec::new(),
                messages: vec![msg],
            };
        }
    };

    let ws = WorkspaceGraph::discover_from_files(root, &all_files);
    let cargo_roots: Vec<String> = ws
        .packages
        .iter()
        .filter(|p| p.ecosystem == Ecosystem::Cargo)
        .map(|p| p.root.clone())
        .collect();
    let mut messages = Vec::new();
    let mut ran_suites = 0usize;
    let mut all_ok = true;
    let mut scoped_impacted = BTreeSet::new();
    for suite in &scoped {
        let mut suite_files = BTreeSet::new();
        for path in impacted.iter().chain(
            changed
                .iter()
                .filter(|p| !is_rust_integration_submodule(p, &cargo_roots)),
        ) {
            if matches_any_glob(path, &suite.globs) {
                suite_files.insert(path.clone());
                scoped_impacted.insert(path.clone());
            }
        }
        if !suite_files.is_empty() {
            let files_vec: Vec<String> = suite_files.into_iter().collect();
            if !execute_suite_files(root, suite, &files_vec, &ws, &mut messages) {
                all_ok = false;
            }
            ran_suites += 1;
        }
    }
    let impacted_vec: Vec<String> = scoped_impacted.into_iter().collect();
    if ran_suites == 0 {
        messages.push(String::from(
            "changed_tests: green: no impacted test files found",
        ));
    } else if all_ok {
        messages.push(format!(
            "changed_tests: green: {ran_suites} suite(s) ran ({} impacted test file(s))",
            impacted_vec.len()
        ));
    } else {
        messages.push(format!(
            "changed_tests: red: {ran_suites} suite(s) ran with failures"
        ));
    }
    ChangedTestsReport {
        ok: all_ok,
        base: Some(base_ref),
        changed_files: changed,
        impacted_tests: impacted_vec,
        messages,
    }
}

#[derive(Debug, Clone)]
pub struct TestCountsOptions {
    pub head: Option<i64>,
    pub base_count: Option<i64>,
    pub reports: Vec<PathBuf>,
    pub base: Option<String>,
    pub write_back: bool,
}

#[derive(Debug, Clone)]
pub struct TestCountsReport {
    pub exit_code: u8,
    pub head: i64,
    pub base_count: i64,
    pub message: String,
}

impl TestCountsReport {
    #[must_use]
    pub fn to_json(&self) -> String {
        JsonValue::Object(vec![
            (String::from("ok"), JsonValue::Bool(self.exit_code == 0)),
            (String::from("head"), JsonValue::I64(self.head)),
            (String::from("base_count"), JsonValue::I64(self.base_count)),
            (
                String::from("message"),
                JsonValue::Str(self.message.clone()),
            ),
        ])
        .to_json()
    }
}

#[allow(clippy::missing_errors_doc)]
pub fn count_tests_in_report(path: &Path) -> Result<i64, String> {
    let raw = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let trimmed = raw.trim_start();
    if trimmed.starts_with('<') {
        let events = parse_xml_events(trimmed)
            .map_err(|e| format!("{}: invalid JUnit XML: {e}", path.display()))?;
        let mut cases = 0i64;
        let mut suites = 0i64;
        for ev in &events {
            if let XmlEvent::Start { name, attrs } = ev {
                if name == "testcase" {
                    cases += 1;
                } else if name == "testsuite"
                    && let Some(n) = attrs.get("tests").and_then(|s| s.parse::<i64>().ok())
                {
                    suites += n;
                }
            }
        }
        return Ok(if cases > 0 { cases } else { suites });
    }
    let parsed =
        parse_json(trimmed).map_err(|e| format!("{}: invalid Vitest JSON: {e}", path.display()))?;
    if let Some(total) = parsed.get("numTotalTests").and_then(JsonValue::as_i64) {
        return Ok(total);
    }
    if let Some(results) = parsed.get("testResults").and_then(JsonValue::as_array) {
        let count: usize = results
            .iter()
            .filter_map(|s| s.get("assertionResults").and_then(JsonValue::as_array))
            .map(<[JsonValue]>::len)
            .sum();
        return Ok(i64::try_from(count).unwrap_or(0));
    }
    Err(format!(
        "{}: unrecognized test report format",
        path.display()
    ))
}

fn read_recorded_test_floor(root: &Path) -> Option<i64> {
    let parsed = parse_toml(&fs::read_to_string(root.join(THRESHOLDS_REL)).ok()?).ok()?;
    for section in ["tests", "test_counts"] {
        if let Some(tbl) = parsed.get(section).and_then(TomlValue::as_table)
            && let Some(n) = ["count", "floor", "min"]
                .iter()
                .find_map(|k| tbl.get(*k).and_then(TomlValue::as_i64))
        {
            return Some(n);
        }
    }
    None
}

fn write_test_floor(root: &Path, new_floor: i64) {
    let path = root.join(THRESHOLDS_REL);
    let existing = fs::read_to_string(&path).unwrap_or_default();
    let updated = if let Some(idx) = existing.lines().position(|l| l.trim() == "[tests]") {
        let mut lines: Vec<String> = existing.lines().map(str::to_owned).collect();
        let mut end = idx + 1;
        while end < lines.len() && !lines[end].trim_start().starts_with('[') {
            end += 1;
        }
        if let Some(pos) = (idx + 1..end).find(|&i| lines[i].trim_start().starts_with("count =")) {
            lines[pos] = format!("count = {new_floor}");
        } else {
            lines.insert(idx + 1, format!("count = {new_floor}"));
        }
        format!("{}\n", lines.join("\n"))
    } else if existing.trim().is_empty() {
        format!("[tests]\ncount = {new_floor}\n")
    } else {
        format!("{}\n\n[tests]\ncount = {new_floor}\n", existing.trim_end())
    };
    let _ = safe_atomic_write(&path, &updated);
}

fn find_retirement_authority(root: &Path, base: &str) -> Option<(String, String)> {
    let flag_names = |text: &str| -> BTreeSet<String> {
        markdown_table_rows(text)
            .into_iter()
            .filter_map(|r| {
                let s = r
                    .first()
                    .map_or("", String::as_str)
                    .trim_matches('`')
                    .trim()
                    .to_owned();
                (!s.is_empty() && !s.eq_ignore_ascii_case("flag") && !s.starts_with('<'))
                    .then_some(s)
            })
            .collect()
    };
    if let (Some(before), Ok(after)) = (
        git_show_file(root, base, FLAGS_REL),
        fs::read_to_string(root.join(FLAGS_REL)),
    ) {
        let removed: Vec<String> = flag_names(&before)
            .difference(&flag_names(&after))
            .cloned()
            .collect();
        if !removed.is_empty() {
            return Some((
                String::from("retired flag"),
                format!("{FLAGS_REL} removes {}", removed.join(", ")),
            ));
        }
    }
    let mut adrs: Vec<PathBuf> = fs::read_dir(root.join("docs/adr"))
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "md"))
        .collect();
    adrs.sort();
    for adr in adrs {
        let rel = path_to_posix(adr.strip_prefix(root).unwrap_or(&adr));
        let before = git_show_file(root, base, &rel).unwrap_or_default();
        let mut held: BTreeMap<&str, usize> = BTreeMap::new();
        for l in before.lines() {
            *held.entry(l).or_insert(0) += 1;
        }
        if let Ok(after) = fs::read_to_string(&adr) {
            for line in after.lines() {
                if let Some(c) = held.get_mut(line)
                    && *c > 0
                {
                    *c -= 1;
                    continue;
                }
                let trimmed = line.trim_start_matches(|c: char| !c.is_alphanumeric());
                if let Some(subj) = trimmed
                    .strip_prefix("Retires:")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    return Some((
                        String::from("retirement ADR"),
                        format!("{rel} (Retires: {subj})"),
                    ));
                }
            }
        }
    }
    None
}

#[must_use]
pub fn evaluate_test_counts(root: &Path, options: &TestCountsOptions) -> TestCountsReport {
    let head = if let Some(h) = options.head {
        h
    } else if !options.reports.is_empty() {
        let mut sum = 0i64;
        for r in &options.reports {
            match count_tests_in_report(&resolve_under(root, r)) {
                Ok(n) => sum += n,
                Err(e) => {
                    return TestCountsReport {
                        exit_code: 1,
                        head: 0,
                        base_count: 0,
                        message: format!("test-counts: red: {e}"),
                    };
                }
            }
        }
        sum
    } else {
        return TestCountsReport {
            exit_code: 2,
            head: 0,
            base_count: 0,
            message: String::from("test-counts: provide --head or --report"),
        };
    };
    let recorded = read_recorded_test_floor(root);
    let base_count = options.base_count.or(recorded).unwrap_or(0);
    if head < 0 || base_count < 0 {
        return TestCountsReport {
            exit_code: 2,
            head,
            base_count,
            message: format!("test-counts: invalid counts (head={head}, base={base_count})"),
        };
    }
    if head >= base_count {
        if options.write_back && (recorded.is_none() || head > base_count) {
            write_test_floor(root, head);
        }
        return TestCountsReport {
            exit_code: 0,
            head,
            base_count,
            message: format!("test-counts: green: {head} >= {base_count}"),
        };
    }
    if let Some(b) = resolve_base_commit(root, options.base.as_deref())
        && let Some((kind, detail)) = find_retirement_authority(root, &b)
    {
        return TestCountsReport {
            exit_code: 0,
            head,
            base_count,
            message: format!(
                "test-counts: green (re-baselined: {head} < {base_count}, authorized by {kind} in {detail}; merge: owner)"
            ),
        };
    }
    TestCountsReport {
        exit_code: 1,
        head,
        base_count,
        message: format!(
            "test-counts: red: collected test count fell from {base_count} to {head} (remove a retired flag in {FLAGS_REL} or add a 'Retires: <subject>' line in an ADR under docs/adr/ to re-baseline for owner review)"
        ),
    }
}

#[derive(Debug, Clone)]
pub struct TestStabilityOptions {
    pub runs: usize,
    pub seeds: Vec<u32>,
    pub changed: bool,
    pub suites: Vec<String>,
    pub base: Option<String>,
    pub command: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct TestStabilityReport {
    pub exit_code: i32,
    pub runs_completed: usize,
    pub lines: Vec<String>,
}

#[must_use]
pub fn run_test_stability(root: &Path, options: &TestStabilityOptions) -> TestStabilityReport {
    let mut lines = Vec::new();
    let files = if options.changed {
        let rep = run_changed_tests(
            root,
            &ChangedTestsOptions {
                base: options.base.clone(),
                suites: options.suites.clone(),
                list_only: true,
                ..ChangedTestsOptions::default()
            },
        );
        if !rep.ok || rep.impacted_tests.is_empty() {
            return TestStabilityReport {
                exit_code: i32::from(!rep.ok),
                runs_completed: 0,
                lines: rep.messages,
            };
        }
        rep.impacted_tests
    } else {
        Vec::new()
    };
    let seeds: Vec<u32> = if options.seeds.is_empty() {
        let mut st = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(1u64, |d| u64::try_from(d.as_nanos()).unwrap_or(1) | 1);
        let mut out = Vec::with_capacity(options.runs);
        while out.len() < options.runs {
            st ^= st << 13;
            st ^= st >> 7;
            st ^= st << 17;
            let cand = u32::try_from((st % 0x7FFF_FFFF) + 1).unwrap_or(1);
            out.push(cand);
        }
        out
    } else {
        options.seeds.clone()
    };
    let total = seeds.len();
    for (idx, seed) in seeds.iter().enumerate() {
        let run_num = idx + 1;
        lines.push(format!("test_stability: run {run_num}/{total} seed {seed}"));
        let seed_text = seed.to_string();
        let mut argv: Vec<String> = options
            .command
            .iter()
            .map(|t| t.replace("{seed}", &seed_text))
            .collect();
        if !files.is_empty() {
            if argv.iter().any(|t| t == "{files}") {
                argv = argv
                    .into_iter()
                    .flat_map(|t| {
                        if t == "{files}" {
                            files.clone()
                        } else {
                            vec![t]
                        }
                    })
                    .collect();
            } else {
                argv.extend(files.iter().cloned());
            }
        }
        match run_process_with_timeout(&argv, root, None, Duration::from_secs(300), &[]) {
            Ok(out) if out.exit_code == Some(0) && !out.timed_out => {}
            other => {
                let code = other.ok().and_then(|o| o.exit_code).unwrap_or(1);
                lines.push(format!("replay: {}", argv.join(" ")));
                lines.push(format!(
                    "test_stability: red: failed on run {run_num}/{total} with seed {seed}"
                ));
                return TestStabilityReport {
                    exit_code: code,
                    runs_completed: run_num,
                    lines,
                };
            }
        }
    }
    lines.push(format!(
        "test_stability: green: {total} shuffled runs passed"
    ));
    TestStabilityReport {
        exit_code: 0,
        runs_completed: total,
        lines,
    }
}

#[derive(Debug, Clone)]
pub struct JunitSliceOptions {
    pub report: PathBuf,
    pub matches: Vec<String>,
    pub allow_skipped: bool,
    pub check_skipped: bool,
    pub allow_skipped_prefixes: Vec<String>,
    pub allow_skipped_reasons: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct JunitSliceResult {
    pub ok: bool,
    pub matched: usize,
    pub passed: usize,
    pub skipped: usize,
    pub allowed_skipped: usize,
    pub failures: Vec<String>,
    pub unexpected_skipped: Vec<String>,
    pub error: Option<String>,
}

impl JunitSliceResult {
    fn err(msg: String) -> Self {
        Self {
            ok: false,
            matched: 0,
            passed: 0,
            skipped: 0,
            allowed_skipped: 0,
            failures: Vec::new(),
            unexpected_skipped: Vec::new(),
            error: Some(msg),
        }
    }

    #[must_use]
    pub fn format_text(&self, report: &Path, options: &JunitSliceOptions) -> String {
        if let Some(ref e) = self.error {
            return format!("junit-slice: red: {e}\n");
        }
        let mut out = String::new();
        if options.check_skipped {
            if self.matched == 0 {
                let _ = writeln!(out, "junit-slice: red: 0 tests in {}", report.display());
            } else if !self.unexpected_skipped.is_empty() {
                for l in self.unexpected_skipped.iter().take(40) {
                    let _ = writeln!(out, "junit-slice: SKIPPED {l}");
                }
                let _ = writeln!(
                    out,
                    "junit-slice: red: {} unexpected skipped test(s) across {} test(s)",
                    self.unexpected_skipped.len(),
                    self.matched
                );
            } else {
                let _ = writeln!(
                    out,
                    "junit-slice: green: 0 unexpected skipped test(s) across {} test(s) ({} allowed)",
                    self.matched, self.allowed_skipped
                );
            }
            return out;
        }
        if self.matched == 0 {
            let joined = if options.matches.is_empty() {
                String::from("*")
            } else {
                options.matches.join(", ")
            };
            let _ = writeln!(
                out,
                "junit-slice: red: 0 tests matched ({joined}) in {}",
                report.display()
            );
        } else if !self.failures.is_empty() {
            for l in self.failures.iter().take(40) {
                let _ = writeln!(out, "junit-slice: FAIL {l}");
            }
            let _ = writeln!(
                out,
                "junit-slice: red: {} failure(s) across {} test(s)",
                self.failures.len(),
                self.matched
            );
        } else {
            let _ = writeln!(out, "junit-slice: green: {} test(s) passed", self.passed);
        }
        out
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        JsonValue::Object(vec![
            (String::from("ok"), JsonValue::Bool(self.ok)),
            (String::from("matched"), JsonValue::U64(self.matched as u64)),
            (String::from("passed"), JsonValue::U64(self.passed as u64)),
            (String::from("skipped"), JsonValue::U64(self.skipped as u64)),
            (
                String::from("allowed_skipped"),
                JsonValue::U64(self.allowed_skipped as u64),
            ),
            (String::from("failures"), json_strings(&self.failures)),
            (
                String::from("unexpected_skipped"),
                json_strings(&self.unexpected_skipped),
            ),
            (
                String::from("error"),
                self.error
                    .as_ref()
                    .map_or(JsonValue::Null, |e| JsonValue::Str(e.clone())),
            ),
        ])
        .to_json()
    }
}

struct CurCase {
    label: String,
    fields: [String; 3],
    outcome: &'static str,
    msg: String,
    sk_txt: String,
    in_sk: bool,
}

#[must_use]
#[allow(clippy::too_many_lines)]
pub fn evaluate_junit_slice(options: &JunitSliceOptions) -> JunitSliceResult {
    let Ok(raw) = fs::read_to_string(&options.report) else {
        return JunitSliceResult::err(format!("missing report {}", options.report.display()));
    };
    let events = match parse_xml_events(&raw) {
        Ok(e) => e,
        Err(e) => {
            return JunitSliceResult::err(format!(
                "invalid XML in {}: {e}",
                options.report.display()
            ));
        }
    };
    let patterns: &[String] = if options.check_skipped {
        &[]
    } else {
        &options.matches
    };
    let allow_skipped = !options.check_skipped && options.allow_skipped;
    let (mut matched, mut passed, mut skipped, mut allowed_skipped) = (0, 0, 0, 0);
    let (mut failures, mut unexpected_skipped) = (Vec::new(), Vec::new());
    let mut cur: Option<CurCase> = None;

    for ev in &events {
        match ev {
            XmlEvent::Start { name, attrs } if name == "testcase" => {
                let fields = [
                    attrs.get("file").cloned().unwrap_or_default(),
                    attrs.get("classname").cloned().unwrap_or_default(),
                    attrs.get("name").cloned().unwrap_or_default(),
                ];
                if patterns.is_empty()
                    || patterns
                        .iter()
                        .any(|p| fields.iter().any(|f| f.contains(p.as_str())))
                {
                    matched += 1;
                    let label = fields
                        .iter()
                        .filter(|s| !s.is_empty())
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(" :: ");
                    cur = Some(CurCase {
                        label,
                        fields,
                        outcome: "pass",
                        msg: String::new(),
                        sk_txt: String::new(),
                        in_sk: false,
                    });
                }
            }
            XmlEvent::Start { name, attrs } if name == "failure" || name == "error" => {
                if let Some(c) = cur.as_mut() {
                    c.outcome = "fail";
                    c.msg.clear();
                    c.msg
                        .push_str(attrs.get("message").map_or("", String::as_str).trim());
                }
            }
            XmlEvent::Start { name, attrs } if name == "skipped" => {
                if let Some(c) = cur.as_mut()
                    && c.outcome == "pass"
                {
                    c.outcome = "skipped";
                    let m = attrs
                        .get("message")
                        .or_else(|| attrs.get("type"))
                        .map_or("", String::as_str)
                        .trim();
                    c.msg.clear();
                    c.msg.push_str(m);
                    c.in_sk = true;
                }
            }
            XmlEvent::Text(t) => {
                if let Some(c) = cur.as_mut()
                    && c.in_sk
                {
                    c.sk_txt.push_str(t);
                }
            }
            XmlEvent::End(name) if name == "skipped" => {
                if let Some(c) = cur.as_mut() {
                    c.in_sk = false;
                }
            }
            XmlEvent::End(name) if name == "testcase" => {
                if let Some(c) = cur.take() {
                    match c.outcome {
                        "fail" => failures.push(if c.msg.is_empty() {
                            c.label
                        } else {
                            format!("{}: {}", c.label, c.msg)
                        }),
                        "skipped" => {
                            skipped += 1;
                            let reason = if c.msg.is_empty() {
                                c.sk_txt.trim().to_owned()
                            } else {
                                c.msg
                            };
                            let pref_ok = options
                                .allow_skipped_prefixes
                                .iter()
                                .any(|p| c.fields.iter().any(|f| f.starts_with(p.as_str())));
                            let rlow = reason.to_ascii_lowercase();
                            let reason_ok = options
                                .allow_skipped_reasons
                                .iter()
                                .any(|t| !t.is_empty() && rlow.contains(&t.to_ascii_lowercase()));
                            if allow_skipped || pref_ok || reason_ok {
                                allowed_skipped += 1;
                            } else {
                                let detail = if reason.is_empty() {
                                    format!("{}: skipped", c.label)
                                } else {
                                    format!("{}: skipped ({reason})", c.label)
                                };
                                unexpected_skipped.push(detail.clone());
                                failures.push(detail);
                            }
                        }
                        _ => passed += 1,
                    }
                }
            }
            _ => {}
        }
    }
    let ok = matched > 0
        && if options.check_skipped {
            unexpected_skipped.is_empty()
        } else {
            failures.is_empty()
        };
    JunitSliceResult {
        ok,
        matched,
        passed,
        skipped,
        allowed_skipped,
        failures,
        unexpected_skipped,
        error: None,
    }
}

fn has_word_boundary_before(bytes: &[u8], idx: usize) -> bool {
    idx == 0 || !(bytes[idx - 1].is_ascii_alphanumeric() || bytes[idx - 1] == b'_')
}

fn has_word_boundary_after(bytes: &[u8], end: usize) -> bool {
    end >= bytes.len() || !(bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_')
}

fn is_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+' | b'/' | b'=')
}

fn has_stack_trace_leak(text: &str) -> bool {
    if text.contains("Traceback (most recent call last):") || text.contains("stack backtrace:") {
        return true;
    }
    let bytes = text.as_bytes();
    for (idx, _) in text.match_indices("panic:") {
        if has_word_boundary_before(bytes, idx)
            && bytes.get(idx + 6).is_some_and(u8::is_ascii_whitespace)
        {
            return true;
        }
    }
    for (idx, _) in text.match_indices("File \"") {
        if let Some(q) = text[idx + 6..].find('"')
            && let Some(rest) = text[idx + 7 + q..].strip_prefix(", line ")
            && rest.bytes().next().is_some_and(|b| b.is_ascii_digit())
        {
            return true;
        }
    }
    text.lines().any(|line| {
        let t = line.trim_start_matches([' ', '\t']);
        t.len() < line.len()
            && t.strip_prefix("at ")
                .and_then(|r| r.split_once('('))
                .and_then(|(_, after)| after.split_once(')'))
                .and_then(|(inside, _)| inside.rsplit_once(':'))
                .is_some_and(|(_, num)| num.bytes().next().is_some_and(|b| b.is_ascii_digit()))
    })
}

fn has_internal_path_leak(text: &str) -> bool {
    let bytes = text.as_bytes();
    INTERNAL_PATH_ROOTS.iter().any(|root| {
        text.match_indices(root).any(|(idx, _)| {
            let prev_ok = idx == 0
                || matches!(
                    bytes[idx - 1],
                    b' ' | b'\t' | b'\n' | b'\r' | b'"' | b'\'' | b'=' | b'('
                );
            let next_ok = bytes.get(idx + root.len()).is_some_and(|&b| {
                !b.is_ascii_whitespace() && !matches!(b, b'"' | b'\'' | b')' | b'>')
            });
            prev_ok && next_ok
        })
    })
}

fn has_credential_leak(text: &str) -> bool {
    if text
        .find("-----BEGIN ")
        .is_some_and(|i| text[i..].contains("PRIVATE KEY-----"))
    {
        return true;
    }
    let lower = text.to_ascii_lowercase();
    let lb = lower.as_bytes();
    let ob = text.as_bytes();
    for (idx, _) in lower.match_indices("bearer") {
        if has_word_boundary_before(lb, idx) {
            let mut cur = idx + 6;
            while cur < ob.len() && matches!(ob[cur], b' ' | b'\t') {
                cur += 1;
            }
            if cur > idx + 6 {
                let start = cur;
                while cur < ob.len() && is_token_char(ob[cur]) {
                    cur += 1;
                }
                if cur - start >= 8 {
                    return true;
                }
            }
        }
    }
    for (idx, _) in text.match_indices("AKIA") {
        if has_word_boundary_before(ob, idx)
            && idx + 20 <= ob.len()
            && has_word_boundary_after(ob, idx + 20)
            && ob[idx + 4..idx + 20]
                .iter()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        {
            return true;
        }
    }
    for (pref, min_len) in [
        ("sk_live_", 8usize),
        ("ghp_", 20),
        ("gho_", 20),
        ("ghu_", 20),
        ("ghs_", 20),
        ("ghr_", 20),
    ] {
        for (idx, _) in text.match_indices(pref) {
            if has_word_boundary_before(ob, idx) {
                let mut cur = idx + pref.len();
                while cur < ob.len() && ob[cur].is_ascii_alphanumeric() {
                    cur += 1;
                }
                if cur - (idx + pref.len()) >= min_len && has_word_boundary_after(ob, cur) {
                    return true;
                }
            }
        }
    }
    for kw in [
        "api_key",
        "api-key",
        "apikey",
        "secret",
        "passwd",
        "auth_token",
        "auth-token",
        "authtoken",
    ] {
        for (idx, _) in lower.match_indices(kw) {
            if !has_word_boundary_before(lb, idx) {
                continue;
            }
            let mut cur = idx + kw.len();
            while cur < ob.len() && matches!(ob[cur], b' ' | b'\t') {
                cur += 1;
            }
            if ob.get(cur).is_some_and(|&b| matches!(b, b':' | b'=')) {
                cur += 1;
                while cur < ob.len() && matches!(ob[cur], b' ' | b'\t') {
                    cur += 1;
                }
                if ob.get(cur).is_some_and(|&b| matches!(b, b'"' | b'\'')) {
                    cur += 1;
                }
                let start = cur;
                while cur < ob.len() && is_token_char(ob[cur]) {
                    cur += 1;
                }
                if cur - start >= 8 {
                    return true;
                }
            }
        }
    }
    false
}

#[must_use]
pub fn scan_error_envelope(text: &str) -> Vec<&'static str> {
    let mut leaks = Vec::new();
    if has_stack_trace_leak(text) {
        leaks.push("stack-trace");
    }
    if has_internal_path_leak(text) {
        leaks.push("internal-path");
    }
    if has_credential_leak(text) {
        leaks.push("credential-pattern");
    }
    leaks
}

#[must_use]
pub fn check_error_envelopes(samples: &[PathBuf]) -> (usize, Vec<String>) {
    if samples.is_empty() {
        return (0, vec![String::from("no error envelope samples provided")]);
    }
    let mut checked = 0;
    let mut findings = Vec::new();
    for sample in samples {
        let Ok(text) = fs::read_to_string(sample) else {
            findings.push(format!("{}: missing sample file", sample.display()));
            continue;
        };
        checked += 1;
        let leaks = scan_error_envelope(&text);
        if !leaks.is_empty() {
            findings.push(format!("{}: leaked {}", sample.display(), leaks.join(", ")));
        }
    }
    (checked, findings)
}

#[must_use]
pub fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let stripped = raw.trim().strip_prefix('v').unwrap_or(raw.trim());
    if stripped.chars().any(char::is_whitespace) {
        return None;
    }
    let core = stripped.split(['-', '+']).next().unwrap_or(stripped);
    let mut parts = core.split('.');
    let triple = (
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
    );
    parts.next().is_none().then_some(triple)
}

#[derive(Debug, Clone, Default)]
pub struct WireCompatOptions {
    pub base_version: Option<String>,
    pub head_version: Option<String>,
    pub reader_cmd: Option<String>,
    pub payload_path: Option<PathBuf>,
    pub lifecycle: Option<String>,
    pub root: Option<PathBuf>,
}

fn load_json_object(path: &Path, label: &str) -> Result<JsonValue, String> {
    let text = fs::read_to_string(path)
        .map_err(|_| format!("{label}: missing file {}", path.display()))?;
    let val = parse_json(&text)
        .map_err(|e| format!("{label}: invalid JSON in {}: {e}", path.display()))?;
    if val.as_object().is_none() {
        return Err(format!(
            "{label}: JSON root in {} must be an object",
            path.display()
        ));
    }
    Ok(val)
}

fn openapi_type_sig(schema: Option<&JsonValue>) -> String {
    let Some(obj) = schema else {
        return String::from("unknown");
    };
    if let Some(r) = obj.get("$ref").and_then(JsonValue::as_str) {
        return format!("ref:{r}");
    }
    let ty = obj
        .get("type")
        .and_then(JsonValue::as_str)
        .unwrap_or("object");
    if ty == "array" {
        return format!("array<{}>", openapi_type_sig(obj.get("items")));
    }
    if let Some(fmt) = obj.get("format").and_then(JsonValue::as_str) {
        return format!("{ty}:{fmt}");
    }
    ty.to_owned()
}

fn project_openapi_doc_fields(doc: &JsonValue) -> Option<BTreeMap<String, (String, bool)>> {
    let paths = doc.get("paths")?.as_object()?;
    let mut fields = BTreeMap::new();
    for (route, methods_val) in paths {
        let Some(methods) = methods_val.as_object() else {
            continue;
        };
        for (method, op_val) in methods {
            let upper = method.to_ascii_uppercase();
            if !HTTP_METHODS.contains(&upper.as_str()) {
                continue;
            }
            let op_key = format!("op:{upper} {route}");
            fields.insert(op_key.clone(), (String::from("operation"), true));
            if let Some(params) = op_val.get("parameters").and_then(JsonValue::as_array) {
                for p in params {
                    if let Some(pname) = p.get("name").and_then(JsonValue::as_str) {
                        let pin = p.get("in").and_then(JsonValue::as_str).unwrap_or("query");
                        let req = p
                            .get("required")
                            .and_then(JsonValue::as_bool)
                            .unwrap_or(false);
                        fields.insert(
                            format!("{op_key}:param:{pin}:{pname}"),
                            (openapi_type_sig(p.get("schema")), req),
                        );
                    }
                }
            }
            if let Some(rb) = op_val.get("requestBody") {
                let req = rb
                    .get("required")
                    .and_then(JsonValue::as_bool)
                    .unwrap_or(false);
                let sch = rb
                    .get("content")
                    .and_then(|c| c.get("application/json"))
                    .and_then(|m| m.get("schema"));
                fields.insert(format!("{op_key}:req"), (openapi_type_sig(sch), req));
            }
            if let Some(resps) = op_val.get("responses").and_then(JsonValue::as_object) {
                for (code, rval) in resps {
                    let sch = rval
                        .get("content")
                        .and_then(|c| c.get("application/json"))
                        .and_then(|m| m.get("schema"));
                    let rty = if sch.is_some() {
                        openapi_type_sig(sch)
                    } else {
                        String::from("empty")
                    };
                    fields.insert(format!("{op_key}:resp:{code}"), (rty, true));
                }
            }
        }
    }
    if let Some(schemas) = doc
        .get("components")
        .and_then(|c| c.get("schemas"))
        .and_then(JsonValue::as_object)
    {
        for (sname, sdef) in schemas {
            let skey = format!("schema:{sname}");
            fields.insert(skey.clone(), (openapi_type_sig(Some(sdef)), true));
            let req_set: BTreeSet<&str> = sdef
                .get("required")
                .and_then(JsonValue::as_array)
                .into_iter()
                .flatten()
                .filter_map(JsonValue::as_str)
                .collect();
            if let Some(props) = sdef.get("properties").and_then(JsonValue::as_object) {
                for (pname, pdef) in props {
                    fields.insert(
                        format!("{skey}.{pname}"),
                        (
                            openapi_type_sig(Some(pdef)),
                            req_set.contains(pname.as_str()),
                        ),
                    );
                }
            }
        }
    }
    Some(fields)
}

fn normalize_schema_fields(
    schema: &JsonValue,
    label: &str,
) -> (BTreeMap<String, (String, bool)>, Vec<String>) {
    if schema.get("fields").is_none()
        && let Some(projected) = project_openapi_doc_fields(schema)
    {
        return (projected, Vec::new());
    }
    let Some(obj) = schema.get("fields").and_then(JsonValue::as_object) else {
        return (
            BTreeMap::new(),
            vec![format!("{label}: schema must define a 'fields' object")],
        );
    };
    let mut parsed = BTreeMap::new();
    let mut errors = Vec::new();
    for (name, spec) in obj {
        if let Some(ty) = spec.as_str() {
            parsed.insert(name.clone(), (ty.to_owned(), false));
        } else if let Some(ty) = spec.get("type").and_then(JsonValue::as_str) {
            let req = spec
                .get("required")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false);
            parsed.insert(name.clone(), (ty.to_owned(), req));
        } else {
            errors.push(format!(
                "{label}: field '{name}' must be a type string or {{type, required}}"
            ));
        }
    }
    (parsed, errors)
}

fn extract_schema_refs_from_type(ty: &str, out: &mut BTreeSet<String>) {
    let marker = "#/components/schemas/";
    let mut rest = ty;
    while let Some(idx) = rest.find(marker) {
        let after = &rest[idx + marker.len()..];
        let end = after
            .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-')))
            .unwrap_or(after.len());
        if end > 0 {
            out.insert(format!("schema:{}", &after[..end]));
        }
        rest = &after[end..];
    }
}

fn collect_request_bound_schemas(
    base_fields: &BTreeMap<String, (String, bool)>,
    base_ops: &BTreeSet<&str>,
) -> BTreeSet<String> {
    let mut req_schemas = BTreeSet::new();
    for (k, (ty, _)) in base_fields {
        if let Some(op_pos) = k.strip_prefix("op:").and_then(|s| s.find(':')) {
            let op_key = &k[..3 + op_pos];
            let tail = &k[4 + op_pos..];
            if base_ops.contains(op_key) && (tail == "req" || tail.starts_with("param:")) {
                extract_schema_refs_from_type(ty, &mut req_schemas);
            }
        }
    }
    loop {
        let before = req_schemas.len();
        let current: Vec<String> = req_schemas.iter().cloned().collect();
        for (k, (ty, _)) in base_fields {
            let top = k.split(['.', '#']).next().unwrap_or(k.as_str());
            if current.iter().any(|s| s == top) {
                extract_schema_refs_from_type(ty, &mut req_schemas);
            }
        }
        if req_schemas.len() == before {
            break;
        }
    }
    req_schemas
}

fn is_additive_wire_addition(
    name: &str,
    base_ops: &BTreeSet<&str>,
    base_schemas: &BTreeSet<&str>,
    req_schemas: &BTreeSet<String>,
) -> bool {
    if let Some(after_op) = name.strip_prefix("op:") {
        return match after_op.split_once(':') {
            None => !base_ops.contains(name),
            Some((route_part, tail)) => {
                let op_key = format!("op:{route_part}");
                !base_ops.contains(op_key.as_str()) || tail.starts_with("resp:")
            }
        };
    }
    if name.starts_with("schema:") {
        let top = name.split(['.', '#']).next().unwrap_or(name);
        if !base_schemas.contains(top) {
            return true;
        }
        if !base_ops.is_empty() && !req_schemas.contains(top) {
            return true;
        }
    }
    false
}

#[must_use]
pub fn resolve_wire_lifecycle(explicit: Option<&str>, root: Option<&Path>) -> Option<String> {
    if let Some(lc) = explicit {
        return Some(lc.to_owned());
    }
    let root_dir = root?;
    let text = fs::read_to_string(root_dir.join("ratchet.toml")).ok()?;
    let parsed = parse_toml(&text).ok()?;
    parsed
        .get("project")
        .and_then(TomlValue::as_table)
        .and_then(|t| t.get("lifecycle"))
        .and_then(TomlValue::as_str)
        .map(str::to_owned)
}

#[must_use]
#[allow(clippy::too_many_lines)]
pub fn check_wire_compat(
    base_schema_path: &Path,
    head_schema_path: &Path,
    options: &WireCompatOptions,
) -> Vec<String> {
    let mut errors = Vec::new();
    let effective_lifecycle =
        resolve_wire_lifecycle(options.lifecycle.as_deref(), options.root.as_deref());
    if let Some(ref lc) = effective_lifecycle
        && !matches!(lc.as_str(), "draft" | "active" | "deployed")
    {
        errors.push(format!(
            "invalid lifecycle '{lc}'; expected draft, active, or deployed"
        ));
        return errors;
    }
    let base_obj = load_json_object(base_schema_path, "base-schema")
        .map_err(|e| errors.push(e))
        .ok();
    let head_obj = load_json_object(head_schema_path, "head-schema")
        .map_err(|e| errors.push(e))
        .ok();
    let (Some(base_obj), Some(head_obj)) = (base_obj, head_obj) else {
        return errors;
    };
    let (base_fields, b_errs) = normalize_schema_fields(&base_obj, "base-schema");
    let (head_fields, h_errs) = normalize_schema_fields(&head_obj, "head-schema");
    errors.extend(b_errs);
    errors.extend(h_errs);
    let raw_b = options
        .base_version
        .as_deref()
        .or_else(|| base_obj.get("version").and_then(JsonValue::as_str))
        .or_else(|| {
            base_obj
                .get("info")
                .and_then(|i| i.get("version"))
                .and_then(JsonValue::as_str)
        });
    let raw_h = options
        .head_version
        .as_deref()
        .or_else(|| head_obj.get("version").and_then(JsonValue::as_str))
        .or_else(|| {
            head_obj
                .get("info")
                .and_then(|i| i.get("version"))
                .and_then(JsonValue::as_str)
        });
    let (bver, hver) = (raw_b.and_then(parse_semver), raw_h.and_then(parse_semver));
    if bver.is_none() {
        errors.push(format!(
            "base-schema: invalid or missing SemVer version {raw_b:?}"
        ));
    }
    if hver.is_none() {
        errors.push(format!(
            "head-schema: invalid or missing SemVer version {raw_h:?}"
        ));
    }
    let (Some(bv), Some(hv)) = (bver, hver) else {
        return errors;
    };
    if !errors.is_empty() {
        return errors;
    }

    let is_draft = effective_lifecycle.as_deref() == Some("draft");
    let base_ops: BTreeSet<&str> = base_fields
        .keys()
        .map(String::as_str)
        .filter(|k| k.starts_with("op:") && !k[3..].contains(':'))
        .collect();
    let base_schemas: BTreeSet<&str> = base_fields
        .keys()
        .filter(|k| k.starts_with("schema:"))
        .map(|k| k.split(['.', '#']).next().unwrap_or(k.as_str()))
        .collect();
    let req_schemas = collect_request_bound_schemas(&base_fields, &base_ops);

    let mut findings = Vec::new();
    let mut breaking = Vec::new();
    for (name, (bty, breq)) in &base_fields {
        match head_fields.get(name) {
            None => breaking.push(format!("removed field '{name}'")),
            Some((hty, _)) if hty != bty => {
                breaking.push(format!(
                    "changed type of field '{name}' from '{bty}' to '{hty}'"
                ));
            }
            Some((_, true)) if !breq => {
                if !is_additive_wire_addition(name, &base_ops, &base_schemas, &req_schemas) {
                    breaking.push(format!(
                        "tightened field '{name}' from optional to required"
                    ));
                }
            }
            Some(_) => {}
        }
    }
    for (name, (_, hreq)) in &head_fields {
        if !base_fields.contains_key(name)
            && *hreq
            && !is_additive_wire_addition(name, &base_ops, &base_schemas, &req_schemas)
        {
            breaking.push(format!("added required field '{name}'"));
        }
    }
    if !is_draft && !breaking.is_empty() && hv.0 <= bv.0 {
        findings.push(format!(
            "breaking wire change without major version bump ({}.{}.{} -> {}.{}.{}): {}",
            bv.0,
            bv.1,
            bv.2,
            hv.0,
            hv.1,
            hv.2,
            breaking.join("; ")
        ));
    }
    let rejects_unknown = base_obj
        .get("additionalProperties")
        .and_then(JsonValue::as_bool)
        == Some(false)
        || base_obj.get("unknown_fields").and_then(JsonValue::as_str) == Some("reject")
        || base_obj.get("strict").and_then(JsonValue::as_bool) == Some(true);
    if rejects_unknown {
        findings.push(String::from(
            "N-1 base schema rejects additive unknown fields",
        ));
    }
    if let Some(ref reader_cmd) = options.reader_cmd {
        let mut pairs: Vec<(String, JsonValue)> = if let Some(ref pp) = options.payload_path {
            match load_json_object(pp, "payload") {
                Ok(obj) => obj.as_object().map_or_else(Vec::new, ToOwned::to_owned),
                Err(e) => {
                    findings.push(e);
                    return findings;
                }
            }
        } else {
            head_fields
                .iter()
                .map(|(k, (ty, _))| {
                    let val = match ty.as_str() {
                        "integer" => JsonValue::I64(1),
                        "number" => JsonValue::Float(String::from("1.0")),
                        "boolean" => JsonValue::Bool(true),
                        "array" => JsonValue::Array(Vec::new()),
                        "object" => JsonValue::Object(Vec::new()),
                        _ => JsonValue::Str(String::from("sample")),
                    };
                    (k.clone(), val)
                })
                .collect()
        };
        pairs.push((
            String::from(PROBE_FIELD),
            JsonValue::Str(String::from(PROBE_VALUE)),
        ));
        let payload = JsonValue::Object(pairs).to_json();
        let argv = shlex_split(reader_cmd);
        match run_process_with_timeout(
            &argv,
            Path::new("."),
            Some(payload.as_bytes()),
            Duration::from_secs(30),
            &[],
        ) {
            Ok(out) if out.exit_code == Some(0) && !out.timed_out => {}
            Ok(out) => {
                let err_s = String::from_utf8_lossy(&out.stderr);
                let out_s = String::from_utf8_lossy(&out.stdout);
                let detail = if err_s.trim().is_empty() {
                    out_s.trim()
                } else {
                    err_s.trim()
                };
                findings.push(format!(
                    "N-1 reader rejected additive unknown field '{PROBE_FIELD}': {detail}"
                ));
            }
            Err(e) => findings.push(e),
        }
    }
    findings
}

fn parse_numeric_ip(host: &str) -> Option<IpAddr> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Some(ip);
    }
    let numeric = if let Some(hex) = host.strip_prefix("0x").or_else(|| host.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).ok()?
    } else if host.len() > 1
        && host.starts_with('0')
        && host.bytes().all(|b| matches!(b, b'0'..=b'7'))
    {
        u64::from_str_radix(&host[1..], 8).ok()?
    } else if host.bytes().all(|b| b.is_ascii_digit()) {
        host.parse::<u64>().ok()?
    } else {
        return None;
    };
    u32::try_from(numeric)
        .ok()
        .map(|b| IpAddr::V4(Ipv4Addr::from(b)))
}

fn ipv4_refusal_reason(ip: Ipv4Addr) -> Option<&'static str> {
    let [a, b, c, _] = ip.octets();
    if ip.is_loopback() {
        return Some("loopback address");
    }
    if ip.is_link_local() {
        return Some("link-local/metadata address");
    }
    if ip.is_private() {
        return Some("private address");
    }
    let non_global = a == 0
        || (a == 100 && (64..=127).contains(&b))
        || (a == 192 && b == 0 && (c == 0 || c == 2))
        || (a == 198 && (b == 18 || b == 19 || (b == 51 && c == 100)))
        || (a == 203 && b == 0 && c == 113)
        || a >= 224;
    non_global.then_some("non-global address")
}

fn ip_refusal_reason(addr: IpAddr) -> Option<String> {
    match addr {
        IpAddr::V4(v4) => ipv4_refusal_reason(v4).map(str::to_owned),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return ipv4_refusal_reason(mapped).map(|r| format!("ipv4-mapped {r}"));
            }
            let s0 = v6.segments()[0];
            if v6.is_loopback() {
                Some(String::from("loopback address"))
            } else if (s0 & 0xffc0) == 0xfe80 {
                Some(String::from("link-local/metadata address"))
            } else if (s0 & 0xfe00) == 0xfc00 {
                Some(String::from("private address"))
            } else if v6.is_unspecified()
                || v6.is_multicast()
                || (s0 == 0x2001 && v6.segments()[1] == 0x0db8)
            {
                Some(String::from("non-global address"))
            } else {
                None
            }
        }
    }
}

#[must_use]
pub fn ssrf_target_problem(target: &str, allowed_schemes: &[String]) -> Option<String> {
    let raw = target.trim();
    if raw.is_empty() {
        return Some(String::from("empty target"));
    }
    let host = if let Some((scheme, rest)) = raw.split_once("://") {
        let low = scheme.to_ascii_lowercase();
        if !allowed_schemes.iter().any(|s| s == &low) {
            return Some(format!("disallowed scheme '{low}'"));
        }
        let authority = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
        let hp = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        hp.strip_prefix('[').map_or_else(
            || hp.split(':').next().unwrap_or(""),
            |a| a.split(']').next().unwrap_or(""),
        )
    } else {
        raw.trim_matches(|c| c == '[' || c == ']')
    };
    if host.is_empty() {
        return Some(String::from("missing hostname"));
    }
    let norm = host.trim_end_matches('.').to_ascii_lowercase();
    if BLOCKED_HOST_EXACT.contains(&norm.as_str())
        || BLOCKED_HOST_SUFFIXES.iter().any(|s| norm.ends_with(s))
    {
        return Some(format!("blocked internal hostname '{norm}'"));
    }
    parse_numeric_ip(&norm).and_then(ip_refusal_reason)
}

#[must_use]
pub fn check_ssrf_targets(targets: &[String], allowed_schemes: &[String]) -> (usize, Vec<String>) {
    if targets.is_empty() {
        return (0, vec![String::from("no outbound targets provided")]);
    }
    let findings = targets
        .iter()
        .filter_map(|t| {
            ssrf_target_problem(t, allowed_schemes)
                .map(|p| format!("SSRF target refused: {t} ({p})"))
        })
        .collect();
    (targets.len(), findings)
}

#[must_use]
pub fn parse_budget_spec(raw: &str) -> Option<(String, u64)> {
    let (pat, lim) = raw.rsplit_once('=')?;
    let trimmed = pat.trim();
    let limit = lim.trim().parse::<u64>().ok()?;
    (!trimmed.is_empty() && limit > 0).then(|| (trimmed.to_owned(), limit))
}

#[must_use]
pub fn load_bundle_budget_config(
    config_path: &Path,
) -> (Vec<(String, u64)>, Option<u64>, Vec<String>) {
    let Ok(text) = fs::read_to_string(config_path) else {
        return (
            Vec::new(),
            None,
            vec![format!("missing budget config {}", config_path.display())],
        );
    };
    let data = match parse_toml(&text) {
        Ok(d) => d,
        Err(e) => {
            return (
                Vec::new(),
                None,
                vec![format!("invalid TOML in {}: {e}", config_path.display())],
            );
        }
    };
    let mut rules = Vec::new();
    let mut errors = Vec::new();
    if let Some(raw_b) = data.get("budgets") {
        if let Some(tbl) = raw_b.as_table() {
            for (pat, val) in tbl {
                if let Some(u) = val
                    .as_i64()
                    .filter(|&n| n > 0)
                    .and_then(|n| u64::try_from(n).ok())
                {
                    rules.push((pat.clone(), u));
                } else {
                    errors.push(format!(
                        "{}: budget for '{pat}' must be a positive integer",
                        config_path.display()
                    ));
                }
            }
        } else {
            errors.push(format!(
                "{}: [budgets] must be a table",
                config_path.display()
            ));
        }
    }
    let total_max = data.get("total_max_bytes").and_then(|v| {
        v.as_i64()
            .filter(|&n| n > 0)
            .and_then(|n| u64::try_from(n).ok())
            .or_else(|| {
                errors.push(format!(
                    "{}: total_max_bytes must be a positive integer",
                    config_path.display()
                ));
                None
            })
    });
    (rules, total_max, errors)
}

#[must_use]
pub fn check_bundle_budget(
    root: &Path,
    rules: &[(String, u64)],
    total_max: Option<u64>,
) -> (u64, Vec<String>) {
    if rules.is_empty() {
        return (0, vec![String::from("no bundle budget rules configured")]);
    }
    let mut disk = Vec::new();
    walk_files_recursive(root, &mut disk);
    let rel_files: Vec<(String, PathBuf)> = disk
        .into_iter()
        .map(|p| {
            let rel = path_to_posix(p.strip_prefix(root).unwrap_or(&p));
            (rel, p)
        })
        .collect();
    let mut findings = Vec::new();
    let mut matched_sizes: BTreeMap<PathBuf, u64> = BTreeMap::new();
    for (pat, ceiling) in rules {
        let matched: Vec<&PathBuf> = rel_files
            .iter()
            .filter(|(rel, _)| glob_matches(pat, rel))
            .map(|(_, p)| p)
            .collect();
        if matched.is_empty() {
            findings.push(format!("bundle budget glob '{pat}' matched 0 files"));
            continue;
        }
        let mut group_bytes = 0u64;
        for full in matched {
            let sz = fs::metadata(full).map_or(0, |m| m.len());
            matched_sizes.insert(full.clone(), sz);
            group_bytes = group_bytes.saturating_add(sz);
        }
        if group_bytes > *ceiling {
            findings.push(format!(
                "bundle budget exceeded for '{pat}': {group_bytes} bytes > {ceiling} bytes"
            ));
        }
    }
    let total: u64 = matched_sizes.values().copied().sum();
    if let Some(max) = total_max
        && total > max
    {
        findings.push(format!(
            "total bundle budget exceeded: {total} bytes > {max} bytes"
        ));
    }
    (total, findings)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TautologyFinding {
    pub path: String,
    pub line: usize,
    pub kind: String,
    pub test_name: String,
    pub detail: String,
}

impl TautologyFinding {
    fn new(path: &str, line: usize, kind: &str, test_name: &str, detail: &str) -> Self {
        Self {
            path: path.to_owned(),
            line,
            kind: kind.to_owned(),
            test_name: test_name.to_owned(),
            detail: detail.to_owned(),
        }
    }

    #[must_use]
    pub fn format_text(&self) -> String {
        let loc = if self.line > 0 {
            format!("{}:{}", self.path, self.line)
        } else {
            self.path.clone()
        };
        format!("{loc}: [{}] {}: {}", self.kind, self.test_name, self.detail)
    }

    #[must_use]
    pub fn to_json_value(&self) -> JsonValue {
        JsonValue::Object(vec![
            (String::from("path"), JsonValue::Str(self.path.clone())),
            (String::from("line"), JsonValue::U64(self.line as u64)),
            (String::from("kind"), JsonValue::Str(self.kind.clone())),
            (
                String::from("test_name"),
                JsonValue::Str(self.test_name.clone()),
            ),
            (String::from("detail"), JsonValue::Str(self.detail.clone())),
        ])
    }
}

#[derive(Debug, Clone)]
pub struct AntiTautologyReport {
    pub passed: bool,
    pub ground_truth_preserved: usize,
    pub findings: Vec<TautologyFinding>,
}

impl AntiTautologyReport {
    #[must_use]
    pub fn format_text(&self) -> String {
        if self.findings.is_empty() {
            return String::from("anti-tautology: green\n");
        }
        format!(
            "{}\n",
            self.findings
                .iter()
                .map(TautologyFinding::format_text)
                .collect::<Vec<_>>()
                .join("\n")
        )
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        JsonValue::Object(vec![
            (String::from("passed"), JsonValue::Bool(self.passed)),
            (
                String::from("ground_truth_preserved"),
                JsonValue::U64(self.ground_truth_preserved as u64),
            ),
            (
                String::from("findings"),
                JsonValue::Array(
                    self.findings
                        .iter()
                        .map(TautologyFinding::to_json_value)
                        .collect(),
                ),
            ),
        ])
        .to_json()
    }
}

#[derive(Debug, Clone)]
pub struct IndependenceResult {
    pub oracle: String,
    pub impl_path: String,
    pub similarity: f64,
    pub max_similarity: f64,
    pub passed: bool,
    pub mode: String,
    pub error: Option<String>,
}

impl IndependenceResult {
    #[must_use]
    pub fn format_text(&self) -> String {
        if let Some(ref e) = self.error {
            return format!("oracle-independence: red: {e}\n");
        }
        if self.passed {
            format!(
                "oracle-independence: green: similarity {:.4} <= {:.4} ({})\n",
                self.similarity, self.max_similarity, self.mode
            )
        } else {
            format!(
                "oracle-independence: red: similarity {:.4} > {:.4} ({}); oracle duplicates implementation under test\n",
                self.similarity, self.max_similarity, self.mode
            )
        }
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        JsonValue::Object(vec![
            (String::from("oracle"), JsonValue::Str(self.oracle.clone())),
            (String::from("impl"), JsonValue::Str(self.impl_path.clone())),
            (String::from("similarity"), json_f64(self.similarity)),
            (
                String::from("max_similarity"),
                json_f64(self.max_similarity),
            ),
            (String::from("passed"), JsonValue::Bool(self.passed)),
            (String::from("mode"), JsonValue::Str(self.mode.clone())),
            (
                String::from("error"),
                self.error
                    .as_ref()
                    .map_or(JsonValue::Null, |e| JsonValue::Str(e.clone())),
            ),
        ])
        .to_json()
    }
}

#[derive(Debug, Clone)]
pub struct VerifyOracleResult {
    pub oracle: String,
    pub passed: bool,
    pub mutation: Option<String>,
    pub detail: String,
}

impl VerifyOracleResult {
    #[must_use]
    pub fn format_text(&self) -> String {
        format!(
            "verify-oracle: {}: {}\n",
            if self.passed { "green" } else { "red" },
            self.detail
        )
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        JsonValue::Object(vec![
            (String::from("oracle"), JsonValue::Str(self.oracle.clone())),
            (String::from("passed"), JsonValue::Bool(self.passed)),
            (
                String::from("mutation"),
                self.mutation
                    .as_ref()
                    .map_or(JsonValue::Null, |m| JsonValue::Str(m.clone())),
            ),
            (String::from("detail"), JsonValue::Str(self.detail.clone())),
        ])
        .to_json()
    }
}

fn is_ground_truth_path(path: &Path) -> bool {
    let parts: Vec<String> = path
        .components()
        .filter_map(|c| match c {
            Component::Normal(os) => Some(os.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    parts
        .windows(2)
        .any(|w| w[0] == "tests" && w[1] == "ground-truth")
}

fn is_allowed_skip_reason(reason: &str, allow_reasons: &[String]) -> bool {
    let bytes = reason.as_bytes();
    let has_ticket = (0..bytes.len()).any(|i| {
        (bytes[i] == b'#' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit))
            || (bytes[i..].starts_with(b"owner:") && !reason[i + 6..].trim_start().is_empty())
            || (bytes[i].is_ascii_uppercase() && {
                let mut j = i + 1;
                while j < bytes.len()
                    && (bytes[j].is_ascii_uppercase() || bytes[j].is_ascii_digit())
                {
                    j += 1;
                }
                j > i + 1
                    && bytes.get(j) == Some(&b'-')
                    && bytes.get(j + 1).is_some_and(u8::is_ascii_digit)
            })
    });
    has_ticket
        || allow_reasons
            .iter()
            .any(|a| !a.is_empty() && reason.contains(a.as_str()))
}

fn collapse_ws(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

fn split_top_level_args(inner: &str) -> Vec<String> {
    let (mut args, mut cur, mut depth, mut quote) = (Vec::new(), String::new(), 0usize, None);
    for ch in inner.chars() {
        if let Some(q) = quote {
            cur.push(ch);
            if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '\'' | '"' => {
                quote = Some(ch);
                cur.push(ch);
            }
            '(' | '[' | '{' => {
                depth += 1;
                cur.push(ch);
            }
            ')' | ']' | '}' => {
                depth = depth.saturating_sub(1);
                cur.push(ch);
            }
            ',' if depth == 0 => args.push(std::mem::take(&mut cur)),
            _ => cur.push(ch),
        }
    }
    if !cur.trim().is_empty() {
        args.push(cur);
    }
    args
}

#[must_use]
#[allow(clippy::too_many_lines)]
pub fn check_python_tautologies(
    label: &str,
    text: &str,
    allow_skip_reasons: &[String],
) -> Vec<TautologyFinding> {
    const PY_MOCK_CALLS: &[&str] = &[
        ".assert_called",
        ".assert_called_once",
        ".assert_called_with",
        ".assert_called_once_with",
        ".assert_any_call",
        ".assert_has_calls",
        ".assert_not_called",
    ];
    let lines: Vec<&str> = text.lines().collect();
    let mut findings = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let trimmed = lines[i].trim();
        let Some(after_def) = trimmed
            .strip_prefix("def ")
            .or_else(|| trimmed.strip_prefix("async def "))
        else {
            i += 1;
            continue;
        };
        let fn_name = after_def.split(['(', ':']).next().unwrap_or("").trim();
        if !fn_name.starts_with("test_") {
            i += 1;
            continue;
        }
        let fn_indent = lines[i].len() - lines[i].trim_start().len();
        let mut fn_findings = Vec::new();
        let mut dec = i;
        while dec > 0 && lines[dec - 1].trim().starts_with('@') {
            let p = lines[dec - 1].trim();
            let is_skip = (p.contains(".skip") || p.starts_with("@skip"))
                && !p.contains("skipif(")
                && !p.contains("skipIf(");
            let is_true_skipif = (p.contains("skipif(") || p.contains("skipIf("))
                && p.split_once('(')
                    .is_some_and(|(_, a)| a.trim_start().starts_with("True"));
            if (is_skip || is_true_skipif) && !is_allowed_skip_reason(p, allow_skip_reasons) {
                fn_findings.push(TautologyFinding::new(
                    label,
                    dec,
                    KIND_EARLY_RETURN_SKIP,
                    fn_name,
                    "unconditional skip decorator without ticket or owner",
                ));
            }
            dec -= 1;
        }
        let mut end = i + 1;
        while end < lines.len() {
            let l = lines[end];
            if !l.trim().is_empty()
                && !l.trim().starts_with('#')
                && l.len() - l.trim_start().len() <= fn_indent
            {
                break;
            }
            end += 1;
        }
        let (mut obs, mut mock, mut saw_assert) = (0usize, 0usize, false);
        for (off, &raw) in lines[i + 1..end].iter().enumerate() {
            let line_no = i + 2 + off;
            let bt = raw.trim();
            if bt.is_empty() || bt.starts_with('#') {
                continue;
            }
            if !saw_assert
                && raw.len() - raw.trim_start().len() <= fn_indent + 4
                && (bt == "return" || bt.starts_with("return "))
            {
                fn_findings.push(TautologyFinding::new(
                    label,
                    line_no,
                    KIND_EARLY_RETURN_SKIP,
                    fn_name,
                    "unconditional return before assert",
                ));
                saw_assert = true;
                continue;
            }
            if (bt.contains("pytest.skip(") || bt.contains(".skipTest("))
                && !is_allowed_skip_reason(bt, allow_skip_reasons)
            {
                fn_findings.push(TautologyFinding::new(
                    label,
                    line_no,
                    KIND_EARLY_RETURN_SKIP,
                    fn_name,
                    "unconditional skip() without ticket or owner",
                ));
            }
            if PY_MOCK_CALLS.iter().any(|c| bt.contains(c))
                || (bt.starts_with("assert ")
                    && [".called", ".call_count"].iter().any(|a| bt.contains(a))
                    && !bt.contains('('))
            {
                mock += 1;
                saw_assert = true;
            } else if let Some(expr) = bt.strip_prefix("assert ") {
                saw_assert = true;
                obs += 1;
                let t = expr.trim();
                let is_const = matches!(t, "True" | "1" | "not False");
                let is_self = ["==", "<=", ">=", " is "].iter().any(|op| {
                    t.split_once(op).is_some_and(|(l, r)| {
                        let ln = collapse_ws(l);
                        let rn = collapse_ws(r.split(',').next().unwrap_or(r));
                        !ln.is_empty() && ln == rn
                    })
                });
                if is_const || is_self {
                    fn_findings.push(TautologyFinding::new(
                        label,
                        line_no,
                        KIND_SELF_COMPARISON,
                        fn_name,
                        if is_const {
                            "tautological constant assertion"
                        } else {
                            "self-comparison assertion"
                        },
                    ));
                }
            } else if bt.contains("raises(") || bt.contains("assertRaises") || bt.contains("assert")
            {
                saw_assert = true;
                obs += 1;
                if let Some(idx) = bt.find("assertEqual(")
                    && let Some(close) = bt[idx + 12..].rfind(')')
                {
                    let args = split_top_level_args(&bt[idx + 12..idx + 12 + close]);
                    if args.len() >= 2 && collapse_ws(&args[0]) == collapse_ws(&args[1]) {
                        fn_findings.push(TautologyFinding::new(
                            label,
                            line_no,
                            KIND_SELF_COMPARISON,
                            fn_name,
                            "self-comparison in assertEqual()",
                        ));
                    }
                }
            }
        }
        let has_skip = fn_findings.iter().any(|f| f.kind == KIND_EARLY_RETURN_SKIP);
        if obs == 0 && mock > 0 {
            fn_findings.push(TautologyFinding::new(
                label,
                i + 1,
                KIND_MOCK_ONLY,
                fn_name,
                "test only asserts mock calls with no observable state or output assertion",
            ));
        } else if obs == 0 && mock == 0 && !has_skip {
            fn_findings.push(TautologyFinding::new(
                label,
                i + 1,
                KIND_ZERO_ASSERTION,
                fn_name,
                "test has zero assertions",
            ));
        }
        findings.extend(fn_findings);
        i = end;
    }
    findings
}

#[cfg(test)]
fn extract_brace_body_from(text: &str, open_idx: usize) -> &str {
    let bytes = text.as_bytes();
    let (mut depth, mut quote, mut i) = (0usize, None, open_idx);
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
        } else if matches!(b, b'"' | b'\'' | b'`') {
            quote = Some(b);
        } else if b == b'{' {
            depth += 1;
        } else if b == b'}' {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return &text[open_idx + 1..i];
            }
        }
        i += 1;
    }
    &text[open_idx + 1..]
}

#[must_use]
pub fn check_brace_tautologies(
    label: &str,
    text: &str,
    allow_skip_reasons: &[String],
) -> Vec<TautologyFinding> {
    antitautology_ext::check_brace_tautologies_upgraded(label, text, allow_skip_reasons)
}

#[must_use]
pub fn check_anti_tautology_paths(
    paths: &[PathBuf],
    root: Option<&Path>,
    allow_skip_reasons: &[String],
    base: Option<&str>,
) -> AntiTautologyReport {
    let mut files = Vec::new();
    let mut gt_skipped = 0usize;
    for target in paths {
        if target.is_dir() {
            let mut walked = Vec::new();
            walk_files_recursive(target, &mut walked);
            for child in walked {
                if is_ground_truth_path(&child) {
                    gt_skipped += 1;
                } else {
                    let s = child.to_string_lossy();
                    if has_ext_ci(&s, "py") || BRACE_SUFFIXES.iter().any(|e| s.ends_with(e)) {
                        files.push(child);
                    }
                }
            }
        } else if target.is_file() {
            if is_ground_truth_path(target) {
                gt_skipped += 1;
            } else {
                files.push(target.clone());
            }
        }
    }
    let resolved_root = root.map(canon_or_keep);
    let mut findings = Vec::new();
    for f in files {
        let Ok(text) = fs::read_to_string(&f) else {
            continue;
        };
        let label = resolved_root.as_ref().map_or_else(
            || path_to_posix(&f),
            |rr| {
                canon_or_keep(&f)
                    .strip_prefix(rr)
                    .map_or_else(|_| path_to_posix(&f), path_to_posix)
            },
        );
        if has_ext_ci(&label, "py") {
            findings.extend(check_python_tautologies(&label, &text, allow_skip_reasons));
        } else {
            findings.extend(check_brace_tautologies(&label, &text, allow_skip_reasons));
        }
    }
    if let (Some(b), Some(r)) = (base, root) {
        let raw = git_raw_output(r, &["diff", "--name-status", "--no-renames", "-z", b])
            .unwrap_or_default();
        let fields: Vec<&str> = raw.split('\0').filter(|s| !s.is_empty()).collect();
        for pair in fields.chunks_exact(2) {
            if pair[0] != "A" && is_ground_truth_path(Path::new(pair[1])) {
                findings.push(TautologyFinding::new(
                    pair[1],
                    0,
                    KIND_GROUND_TRUTH_MUTATED,
                    "<ground-truth>",
                    &format!(
                        "ground-truth fixture is immutable once committed (git status {})",
                        pair[0]
                    ),
                ));
            }
        }
    }
    AntiTautologyReport {
        passed: findings.is_empty(),
        ground_truth_preserved: gt_skipped,
        findings,
    }
}

fn tokenize_for_independence(text: &str) -> Vec<String> {
    const KEYWORDS: &[&str] = &[
        "if", "else", "elif", "for", "while", "return", "def", "fn", "func", "function", "match",
        "true", "false", "let", "const", "var", "mut", "and", "or", "not", "in",
    ];
    let mut cleaned = String::new();
    for line in strip_c_comments(text).lines() {
        cleaned.push_str(line.split('#').next().unwrap_or(line));
        cleaned.push('\n');
    }
    let bytes = cleaned.as_bytes();
    let (mut tokens, mut i) = (Vec::new(), 0);
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
        } else if matches!(b, b'"' | b'\'' | b'`') {
            i += 1;
            while i < bytes.len() && bytes[i] != b {
                i += if bytes[i] == b'\\' { 2 } else { 1 };
            }
            i = (i + 1).min(bytes.len());
            tokens.push(String::from("STR"));
        } else if b.is_ascii_digit() {
            while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                i += 1;
            }
            tokens.push(String::from("NUM"));
        } else if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = &cleaned[start..i];
            tokens.push(if KEYWORDS.contains(&word.to_ascii_lowercase().as_str()) {
                word.to_owned()
            } else {
                String::from("ID")
            });
        } else {
            tokens.push((b as char).to_string());
            i += 1;
        }
    }
    tokens
}

#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn check_oracle_independence(
    oracle_path: &Path,
    impl_path: &Path,
    max_similarity: f64,
    shingle_size: usize,
) -> IndependenceResult {
    let (Ok(ot), Ok(it)) = (
        fs::read_to_string(oracle_path),
        fs::read_to_string(impl_path),
    ) else {
        return IndependenceResult {
            oracle: path_to_posix(oracle_path),
            impl_path: path_to_posix(impl_path),
            similarity: 0.0,
            max_similarity,
            passed: false,
            mode: String::from("none"),
            error: Some(String::from("oracle or implementation file missing")),
        };
    };
    let size = shingle_size.max(1);
    let shingles = |s: &str| -> BTreeSet<Vec<String>> {
        let toks = tokenize_for_independence(s);
        if toks.is_empty() {
            BTreeSet::new()
        } else if toks.len() < size {
            BTreeSet::from([toks])
        } else {
            toks.windows(size).map(<[String]>::to_vec).collect()
        }
    };
    let (left, right) = (shingles(&ot), shingles(&it));
    let union = left.union(&right).count();
    let sim = if union == 0 {
        0.0
    } else {
        round_four_decimals(left.intersection(&right).count() as f64 / union as f64)
    };
    IndependenceResult {
        oracle: path_to_posix(oracle_path),
        impl_path: path_to_posix(impl_path),
        similarity: sim,
        max_similarity,
        passed: sim <= max_similarity,
        mode: String::from("tokens"),
        error: None,
    }
}

#[must_use]
#[allow(clippy::too_many_lines)]
pub fn verify_oracle(oracle_path: &Path, cmd: &[String], root: &Path) -> VerifyOracleResult {
    let make = |passed: bool, mutation: Option<&str>, detail: String| VerifyOracleResult {
        oracle: path_to_posix(oracle_path),
        passed,
        mutation: mutation.map(str::to_owned),
        detail,
    };
    let resolved_root = canon_or_keep(root);
    let resolved_oracle = canon_or_keep(oracle_path);
    let Ok(text) = fs::read_to_string(&resolved_oracle) else {
        return make(
            false,
            None,
            format!("{}: oracle file missing", oracle_path.display()),
        );
    };
    let mutated = [
        ("==", "!=", "== -> !="),
        ("!=", "==", "!= -> =="),
        ("True", "False", "True -> False"),
        ("true", "false", "true -> false"),
    ]
    .into_iter()
    .find_map(|(old, new, desc)| {
        let idx = text.find(old)?;
        Some((
            format!("{}{new}{}", &text[..idx], &text[idx + old.len()..]),
            desc,
        ))
    });
    let Some((mutated_text, desc)) = mutated else {
        return make(
            false,
            None,
            String::from("no deterministic fault could be planted in oracle"),
        );
    };
    let src_dir = if resolved_oracle.starts_with(&resolved_root) {
        resolved_root.clone()
    } else {
        resolved_oracle
            .parent()
            .map_or(resolved_root, Path::to_path_buf)
    };
    let rel = resolved_oracle
        .strip_prefix(&src_dir)
        .unwrap_or(oracle_path);
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let tmp_root =
        std::env::temp_dir().join(format!("ratchet-oracle-{}-{stamp}", std::process::id()));
    let mut disk = Vec::new();
    walk_files_recursive(&src_dir, &mut disk);
    for (f, r) in disk
        .iter()
        .filter_map(|f| f.strip_prefix(&src_dir).ok().map(|r| (f, r)))
    {
        let dst = tmp_root.join(r);
        let _ = dst.parent().map(fs::create_dir_all);
        let _ = fs::copy(f, &dst);
    }
    let tmp_oracle = tmp_root.join(rel);
    let rewritten: Vec<String> = cmd
        .iter()
        .map(|a| {
            a.replace(
                resolved_oracle.to_string_lossy().as_ref(),
                tmp_oracle.to_string_lossy().as_ref(),
            )
            .replace(
                src_dir.to_string_lossy().as_ref(),
                tmp_root.to_string_lossy().as_ref(),
            )
        })
        .collect();
    let clean_ok =
        run_process_with_timeout(&rewritten, &tmp_root, None, Duration::from_secs(60), &[])
            .is_ok_and(|o| o.exit_code == Some(0) && !o.timed_out);
    if !clean_ok {
        let _ = fs::remove_dir_all(&tmp_root);
        return make(
            false,
            Some(desc),
            String::from("verification command failed on clean oracle before mutation"),
        );
    }
    let _ = fs::write(&tmp_oracle, mutated_text);
    let stayed_green = run_process_with_timeout(
        &rewritten,
        &tmp_root,
        None,
        Duration::from_secs(60),
        &[("RATCHET_ORACLE_MUTATED", "1")],
    )
    .is_ok_and(|o| o.exit_code == Some(0) && !o.timed_out);
    let _ = fs::remove_dir_all(&tmp_root);
    if stayed_green {
        make(
            false,
            Some(desc),
            format!("test suite stayed green after planting fault ({desc}) in oracle"),
        )
    } else {
        make(
            true,
            Some(desc),
            format!("test suite caught planted fault ({desc}) in oracle"),
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TamperFinding {
    pub path: String,
    pub line: usize,
    pub text: String,
    pub deleted_file: bool,
}

impl TamperFinding {
    #[must_use]
    pub fn format_text(&self) -> String {
        if self.deleted_file {
            format!("{}: {}", self.path, self.text)
        } else {
            format!("{}:{}: {}", self.path, self.line, self.text)
        }
    }

    #[must_use]
    pub fn to_json_value(&self) -> JsonValue {
        JsonValue::Object(vec![
            (String::from("path"), JsonValue::Str(self.path.clone())),
            (String::from("line"), JsonValue::U64(self.line as u64)),
            (String::from("text"), JsonValue::Str(self.text.clone())),
            (
                String::from("deleted_file"),
                JsonValue::Bool(self.deleted_file),
            ),
        ])
    }
}

#[derive(Debug, Clone)]
pub struct TestTamperReport {
    pub base: Option<String>,
    pub head: String,
    pub findings: Vec<TamperFinding>,
}

impl TestTamperReport {
    #[must_use]
    pub fn format_text(&self) -> String {
        if self.base.is_none() {
            return String::from(
                "test-tamper: none: there is no commit to compare the tree with\n",
            );
        }
        if self.findings.is_empty() {
            return String::from("test-tamper: none\n");
        }
        format!(
            "{}\n",
            self.findings
                .iter()
                .map(TamperFinding::format_text)
                .collect::<Vec<_>>()
                .join("\n")
        )
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        JsonValue::Object(vec![
            (
                String::from("base"),
                self.base
                    .as_ref()
                    .map_or(JsonValue::Null, |b| JsonValue::Str(b.clone())),
            ),
            (String::from("head"), JsonValue::Str(self.head.clone())),
            (
                String::from("findings"),
                JsonValue::Array(
                    self.findings
                        .iter()
                        .map(TamperFinding::to_json_value)
                        .collect(),
                ),
            ),
        ])
        .to_json()
    }
}

#[must_use]
pub fn is_assertion_line(line: &str) -> bool {
    const COMMENTS: &[&str] = &["#", "//", "/*", "*", "--", "<!--", "'''", "\"\"\""];
    const IMPORTS: &[&str] = &[
        "import ",
        "from ",
        "use ",
        "using ",
        "package ",
        "#include ",
        "require '",
        "require \"",
    ];
    const TOKENS: &[&str] = &[
        "assert", "expect(", "should", "toBe", "toEqual", "toThrow", "raises", "t.Error",
        "t.Fatal", "require.", "verify", "rejects", "resolves", "check(", "==", "!=",
    ];
    let t = line.trim();
    !t.is_empty()
        && !COMMENTS.iter().any(|p| t.starts_with(p))
        && !IMPORTS.iter().any(|p| t.starts_with(p))
        && TOKENS.iter().any(|tok| t.contains(tok))
}

#[must_use]
pub fn detect_test_tamper(root: &Path, base: Option<&str>, head: Option<&str>) -> TestTamperReport {
    antitautology_ext::detect_test_tamper_upgraded(root, base, head)
}

#[derive(Debug, Clone)]
pub struct HoldoutLockOptions {
    pub slug: String,
    pub paths: Vec<String>,
    pub prove_red_cmd: Option<Vec<String>>,
    pub expect: Option<String>,
    pub verdict_path: Option<String>,
}

#[derive(Debug, Clone)]
pub struct HoldoutResult {
    pub exit_code: u8,
    pub text: String,
    pub json: String,
}

impl HoldoutResult {
    fn err(msg: &str) -> Self {
        Self {
            exit_code: 1,
            text: format!("holdout: {msg}\n"),
            json: JsonValue::Object(vec![
                (String::from("ok"), JsonValue::Bool(false)),
                (String::from("error"), JsonValue::Str(msg.to_owned())),
            ])
            .to_json(),
        }
    }
}

fn check_holdout_digests(
    root: &Path,
    lock: &JsonValue,
) -> (Vec<JsonValue>, Vec<(String, String, JsonValue)>) {
    let paths: Vec<String> = lock
        .get("paths")
        .and_then(JsonValue::as_array)
        .map(|a| {
            a.iter()
                .filter_map(JsonValue::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let digests: BTreeMap<String, String> = lock
        .get("digests")
        .and_then(JsonValue::as_object)
        .map(|o| {
            o.iter()
                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
                .collect()
        })
        .unwrap_or_default();
    let (mut verified, mut mismatches) = (Vec::new(), Vec::new());
    for rel in paths {
        let expected = digests.get(&rel).cloned().unwrap_or_default();
        let target = root.join(&rel);
        let (status, actual) = match fs::read(&target) {
            Ok(bytes) => {
                let hex = sha256_hex(&bytes);
                (if hex == expected { "ok" } else { "modified" }, hex)
            }
            Err(_) => ("missing", String::new()),
        };
        let entry = JsonValue::Object(vec![
            (String::from("path"), JsonValue::Str(rel.clone())),
            (String::from("status"), JsonValue::Str(String::from(status))),
            (String::from("expected"), JsonValue::Str(expected)),
            (String::from("actual"), JsonValue::Str(actual)),
        ]);
        if status == "ok" {
            verified.push(entry);
        } else {
            mismatches.push((String::from(status), rel, entry));
        }
    }
    (verified, mismatches)
}

#[must_use]
#[allow(clippy::too_many_lines)]
pub fn holdout_lock(root: &Path, options: &HoldoutLockOptions) -> HoldoutResult {
    let slug = options.slug.trim();
    if slug.is_empty() {
        return HoldoutResult::err("slug must be non-empty");
    }
    let mut ordered = BTreeSet::new();
    for raw in &options.paths {
        let Some(rel) = normalize_rel_within_root(raw, root) else {
            return HoldoutResult::err(&format!("holdout path escapes repository root: {raw}"));
        };
        if !root.join(&rel).is_file() {
            return HoldoutResult::err(&format!("holdout path does not exist: {rel}"));
        }
        ordered.insert(rel);
    }
    if ordered.is_empty() {
        return HoldoutResult::err("at least one holdout path is required");
    }
    let paths: Vec<String> = ordered.into_iter().collect();
    let digests: Vec<(String, JsonValue)> = paths
        .iter()
        .map(|rel| {
            let hex = fs::read(root.join(rel))
                .map(|b| sha256_hex(&b))
                .unwrap_or_default();
            (rel.clone(), JsonValue::Str(hex))
        })
        .collect();
    let (mut proved_red, mut excerpt) = (false, String::new());
    if let Some(ref cmd) = options.prove_red_cmd {
        let argv = if cmd.len() == 1 {
            shlex_split(&cmd[0])
        } else {
            cmd.clone()
        };
        match run_process_with_timeout(&argv, root, None, Duration::from_secs(120), &[]) {
            Err(e) => return HoldoutResult::err(&format!("red-proof command could not run: {e}")),
            Ok(out) if out.exit_code == Some(0) && !out.timed_out => {
                return HoldoutResult::err(
                    "holdout tests passed green before implementation; refusing to lock",
                );
            }
            Ok(out) => {
                let combined = format!(
                    "{}\n{}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr)
                );
                if let Some(ref expect) = options.expect
                    && !combined.contains(expect.as_str())
                {
                    return HoldoutResult::err(&format!(
                        "red-proof output did not match expected pattern {expect:?}"
                    ));
                }
                proved_red = true;
                excerpt = combined.trim().chars().take(1000).collect();
            }
        }
    }
    let paths_json = json_strings(&paths);
    let digests_json = JsonValue::Object(digests);
    let lock_data = JsonValue::Object(vec![
        (String::from("active"), JsonValue::Bool(true)),
        (String::from("created_at"), JsonValue::Str(utc_now_iso())),
        (String::from("digests"), digests_json.clone()),
        (String::from("paths"), paths_json.clone()),
        (String::from("proved_red"), JsonValue::Bool(proved_red)),
        (String::from("red_output_excerpt"), JsonValue::Str(excerpt)),
        (String::from("slug"), JsonValue::Str(slug.to_owned())),
        (String::from("version"), JsonValue::U64(1)),
    ]);
    let _ = safe_atomic_write(
        &root.join(HOLDOUT_LOCK_REL),
        &format!("{}\n", lock_data.to_json()),
    );
    let verdict_target = options
        .verdict_path
        .as_deref()
        .and_then(|v| normalize_rel_within_root(v, root))
        .map(|rel| root.join(rel))
        .or_else(|| {
            let d = root.join("docs/features").join(slug);
            d.is_dir().then(|| d.join("verdict.json"))
        });
    let verdict_rel = verdict_target.map(|t| {
        let mut pairs = fs::read_to_string(&t)
            .ok()
            .and_then(|s| parse_json(&s).ok())
            .and_then(|v| match v {
                JsonValue::Object(e) => Some(e),
                _ => None,
            })
            .unwrap_or_default();
        let summary = JsonValue::Object(vec![
            (String::from("slug"), JsonValue::Str(slug.to_owned())),
            (String::from("paths"), paths_json),
            (String::from("digests"), digests_json),
            (String::from("proved_red"), JsonValue::Bool(proved_red)),
        ]);
        pairs.retain(|(k, _)| k != "holdouts");
        pairs.push((String::from("holdouts"), summary));
        let _ = safe_atomic_write(&t, &format!("{}\n", JsonValue::Object(pairs).to_json()));
        path_to_posix(t.strip_prefix(root).unwrap_or(&t))
    });
    let payload = JsonValue::Object(vec![
        (String::from("ok"), JsonValue::Bool(true)),
        (
            String::from("lock_path"),
            JsonValue::Str(String::from(HOLDOUT_LOCK_REL)),
        ),
        (
            String::from("verdict_path"),
            verdict_rel.map_or(JsonValue::Null, JsonValue::Str),
        ),
        (String::from("lock"), lock_data),
    ]);
    HoldoutResult {
        exit_code: 0,
        text: format!(
            "holdout: locked {} file(s) for {slug} (proved_red={proved_red}) in {HOLDOUT_LOCK_REL}\n",
            paths.len()
        ),
        json: payload.to_json(),
    }
}

#[must_use]
pub fn holdout_verify(root: &Path, slug: Option<&str>) -> HoldoutResult {
    let lock = fs::read_to_string(root.join(HOLDOUT_LOCK_REL))
        .ok()
        .and_then(|t| parse_json(&t).ok())
        .filter(|v| v.get("active").and_then(JsonValue::as_bool) == Some(true));
    let Some(lock) = lock else {
        return HoldoutResult::err("no active holdout lock");
    };
    let lock_slug = lock.get("slug").and_then(JsonValue::as_str).unwrap_or("");
    if let Some(exp) = slug
        && lock_slug != exp
    {
        return HoldoutResult::err(&format!(
            "active holdout slug is '{lock_slug}', not '{exp}'"
        ));
    }
    let (verified, mismatches) = check_holdout_digests(root, &lock);
    let ok = mismatches.is_empty();
    let mut text = format!(
        "holdout: active slug={lock_slug} verified={} mismatches={}\n",
        verified.len(),
        mismatches.len()
    );
    for (st, p, _) in &mismatches {
        let _ = writeln!(text, "holdout: {st}: {p}");
    }
    let payload = JsonValue::Object(vec![
        (String::from("ok"), JsonValue::Bool(ok)),
        (String::from("slug"), JsonValue::Str(lock_slug.to_owned())),
        (String::from("verified"), JsonValue::Array(verified)),
        (
            String::from("mismatches"),
            JsonValue::Array(mismatches.into_iter().map(|(_, _, e)| e).collect()),
        ),
    ]);
    HoldoutResult {
        exit_code: u8::from(!ok),
        text,
        json: payload.to_json(),
    }
}

#[must_use]
pub fn holdout_status(root: &Path) -> HoldoutResult {
    let lock_file = root.join(HOLDOUT_LOCK_REL);
    if !lock_file.is_file() {
        return HoldoutResult {
            exit_code: 0,
            text: String::from("holdout: inactive (no lockfile)\n"),
            json: JsonValue::Object(vec![
                (String::from("lock_exists"), JsonValue::Bool(false)),
                (String::from("active"), JsonValue::Bool(false)),
            ])
            .to_json(),
        };
    }
    let Some(lock) = fs::read_to_string(&lock_file)
        .ok()
        .and_then(|t| parse_json(&t).ok())
        .filter(|v| v.as_object().is_some())
    else {
        return HoldoutResult::err("malformed holdout lock");
    };
    let active = lock.get("active").and_then(JsonValue::as_bool) == Some(true);
    let slug = lock.get("slug").and_then(JsonValue::as_str).unwrap_or("");
    let (verified, mismatches) = check_holdout_digests(root, &lock);
    let exit_code = u8::from(active && !mismatches.is_empty());
    let state = if active { "active" } else { "inactive" };
    let text = format!(
        "holdout: {state} slug={slug} verified={} mismatches={}\n",
        verified.len(),
        mismatches.len()
    );
    let payload = JsonValue::Object(vec![
        (String::from("lock_exists"), JsonValue::Bool(true)),
        (String::from("active"), JsonValue::Bool(active)),
        (String::from("slug"), JsonValue::Str(slug.to_owned())),
        (String::from("verified"), JsonValue::Array(verified)),
        (
            String::from("mismatches"),
            JsonValue::Array(mismatches.into_iter().map(|(_, _, e)| e).collect()),
        ),
    ]);
    HoldoutResult {
        exit_code,
        text,
        json: payload.to_json(),
    }
}

#[must_use]
pub fn holdout_unlock(root: &Path, slug: &str, dispute: Option<&str>) -> HoldoutResult {
    let lock_file = root.join(HOLDOUT_LOCK_REL);
    let Some(JsonValue::Object(mut pairs)) = fs::read_to_string(&lock_file)
        .ok()
        .and_then(|t| parse_json(&t).ok())
    else {
        return HoldoutResult::err("no holdout lock found");
    };
    let lock_slug = pairs
        .iter()
        .find(|(k, _)| k == "slug")
        .and_then(|(_, v)| v.as_str())
        .unwrap_or("")
        .to_owned();
    if lock_slug != slug {
        return HoldoutResult::err(&format!(
            "active holdout slug is '{lock_slug}', not '{slug}'"
        ));
    }
    let dispute_rel = if let Some(d) = dispute {
        let Some(rel) = normalize_rel_within_root(d, root).filter(|r| root.join(r).is_file())
        else {
            return HoldoutResult::err(&format!("dispute file does not exist: {d}"));
        };
        Some(rel)
    } else {
        None
    };
    pairs.retain(|(k, _)| !matches!(k.as_str(), "active" | "unlocked_at" | "dispute"));
    pairs.push((String::from("active"), JsonValue::Bool(false)));
    pairs.push((String::from("unlocked_at"), JsonValue::Str(utc_now_iso())));
    if let Some(ref drel) = dispute_rel {
        pairs.push((String::from("dispute"), JsonValue::Str(drel.clone())));
    }
    let _ = safe_atomic_write(
        &lock_file,
        &format!("{}\n", JsonValue::Object(pairs).to_json()),
    );
    HoldoutResult {
        exit_code: 0,
        text: format!("holdout: unlocked {lock_slug} in {HOLDOUT_LOCK_REL}\n"),
        json: JsonValue::Object(vec![
            (String::from("ok"), JsonValue::Bool(true)),
            (String::from("slug"), JsonValue::Str(lock_slug)),
            (String::from("active"), JsonValue::Bool(false)),
            (
                String::from("dispute"),
                dispute_rel.map_or(JsonValue::Null, JsonValue::Str),
            ),
        ])
        .to_json(),
    }
}

#[must_use]
#[allow(clippy::too_many_lines)]
pub fn holdout_context(
    root: &Path,
    ticket: &str,
    glossary: Option<&str>,
    adr_dir: Option<&str>,
    interfaces: &[String],
) -> HoldoutResult {
    let Some(trel) = normalize_rel_within_root(ticket, root) else {
        return HoldoutResult::err(&format!("ticket does not exist: {ticket}"));
    };
    let Ok(tcontent) = fs::read_to_string(root.join(&trel)) else {
        return HoldoutResult::err(&format!("ticket does not exist: {ticket}"));
    };
    let glossary_doc = match glossary {
        Some(g) => {
            let Some(rel) = normalize_rel_within_root(g, root) else {
                return HoldoutResult::err(&format!("file does not exist: {g}"));
            };
            let Ok(c) = fs::read_to_string(root.join(&rel)) else {
                return HoldoutResult::err(&format!("file does not exist: {g}"));
            };
            Some((rel, c))
        }
        None => fs::read_to_string(root.join("GLOSSARY.md"))
            .ok()
            .map(|c| (String::from("GLOSSARY.md"), c)),
    };
    let mut adr_docs = Vec::new();
    let adir = adr_dir
        .and_then(|d| normalize_rel_within_root(d, root).map(|r| root.join(r)))
        .unwrap_or_else(|| root.join("docs/adr"));
    if adir.is_dir() {
        let mut paths: Vec<PathBuf> = fs::read_dir(&adir)
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file() && p.extension().is_some_and(|e| e == "md"))
            .collect();
        paths.sort();
        for p in paths {
            if let Ok(c) = fs::read_to_string(&p) {
                adr_docs.push((path_to_posix(p.strip_prefix(root).unwrap_or(&p)), c));
            }
        }
    }
    let mut ifaces = Vec::new();
    for raw in interfaces {
        let Some(rel) = normalize_rel_within_root(raw, root) else {
            return HoldoutResult::err(&format!("interface file does not exist: {raw}"));
        };
        if rel.starts_with(".scratch/") {
            return HoldoutResult::err(&format!("draft path excluded from blind context: {rel}"));
        }
        let Ok(c) = fs::read_to_string(root.join(&rel)) else {
            return HoldoutResult::err(&format!("interface file does not exist: {raw}"));
        };
        if INTERFACE_SUFFIXES.iter().any(|s| rel.ends_with(s)) {
            ifaces.push((rel, String::from("verbatim"), c));
        } else {
            let sigs: Vec<&str> = c
                .lines()
                .filter(|l| {
                    let t = l.trim_start();
                    [
                        "export ",
                        "pub fn ",
                        "pub struct ",
                        "pub enum ",
                        "def ",
                        "class ",
                        "func ",
                    ]
                    .iter()
                    .any(|p| t.starts_with(p))
                        && !t.starts_with("def _")
                })
                .collect();
            ifaces.push((rel, String::from("signatures"), sigs.join("\n")));
        }
    }
    let mut md = format!(
        "# Blind Spec-Test Author Context\n\n## Ticket ({trel})\n\n{}",
        tcontent.trim_end()
    );
    if let Some((ref gp, ref gc)) = glossary_doc {
        let _ = write!(md, "\n\n## Glossary ({gp})\n\n{}", gc.trim_end());
    }
    for (ap, ac) in &adr_docs {
        let _ = write!(md, "\n\n### {ap}\n\n{}", ac.trim_end());
    }
    for (ip, im, ic) in &ifaces {
        let _ = write!(md, "\n\n### {ip} ({im})\n\n{}", ic.trim_end());
    }
    md.push('\n');
    let payload = JsonValue::Object(vec![
        (String::from("ok"), JsonValue::Bool(true)),
        (String::from("blind"), JsonValue::Bool(true)),
        (String::from("ticket"), JsonValue::Str(trel)),
        (String::from("adrs"), JsonValue::U64(adr_docs.len() as u64)),
        (
            String::from("interfaces"),
            JsonValue::U64(ifaces.len() as u64),
        ),
    ]);
    HoldoutResult {
        exit_code: 0,
        text: md,
        json: payload.to_json(),
    }
}

#[derive(Debug, Clone)]
pub struct UniverseReport {
    pub exit_code: u8,
    pub ok: bool,
    pub product_files: usize,
    pub accounted: Vec<(String, String)>,
    pub excluded: Vec<(String, String, String)>,
    pub unaccounted: Vec<String>,
    pub errors: Vec<String>,
    pub fatal_error: Option<String>,
}

impl UniverseReport {
    #[must_use]
    pub fn format_text(&self) -> String {
        if let Some(ref e) = self.fatal_error {
            return format!("universe: {e}\n");
        }
        let mut out = String::new();
        for e in &self.errors {
            let _ = writeln!(out, "universe: config error: {e}");
        }
        for p in &self.unaccounted {
            let _ = writeln!(out, "universe: unaccounted product file: {p}");
        }
        if self.exit_code == 0 {
            let _ = writeln!(
                out,
                "universe: ok ({} product file(s): {} accounted, {} excluded)",
                self.product_files,
                self.accounted.len(),
                self.excluded.len()
            );
        }
        out
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        if let Some(ref e) = self.fatal_error {
            return JsonValue::Object(vec![
                (String::from("ok"), JsonValue::Bool(false)),
                (String::from("error"), JsonValue::Str(e.clone())),
            ])
            .to_json();
        }
        JsonValue::Object(vec![
            (String::from("ok"), JsonValue::Bool(self.ok)),
            (
                String::from("product_files"),
                JsonValue::U64(self.product_files as u64),
            ),
            (
                String::from("accounted"),
                JsonValue::Array(
                    self.accounted
                        .iter()
                        .map(|(path, group)| {
                            JsonValue::Object(vec![
                                (String::from("group"), JsonValue::Str(group.clone())),
                                (String::from("path"), JsonValue::Str(path.clone())),
                            ])
                        })
                        .collect(),
                ),
            ),
            (
                String::from("excluded"),
                JsonValue::Array(
                    self.excluded
                        .iter()
                        .map(|(path, reason, source)| {
                            JsonValue::Object(vec![
                                (String::from("path"), JsonValue::Str(path.clone())),
                                (String::from("reason"), JsonValue::Str(reason.clone())),
                                (String::from("source"), JsonValue::Str(source.clone())),
                            ])
                        })
                        .collect(),
                ),
            ),
            (String::from("unaccounted"), json_strings(&self.unaccounted)),
            (String::from("errors"), json_strings(&self.errors)),
        ])
        .to_json()
    }
}

fn toml_string_list(val: Option<&TomlValue>) -> Vec<String> {
    match val {
        Some(TomlValue::Str(s)) if !s.trim().is_empty() => vec![s.trim().to_owned()],
        Some(TomlValue::Array(items)) => items
            .iter()
            .filter_map(TomlValue::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    }
}

fn parse_universe_table(
    table: Option<&TomlValue>,
    source: &str,
    groups: &mut Vec<(String, Vec<String>)>,
    exclusions: &mut Vec<(String, String, String)>,
    errors: &mut Vec<String>,
) {
    let Some(tbl) = table.and_then(TomlValue::as_table) else {
        return;
    };
    let direct = toml_string_list(tbl.get("paths"));
    if !direct.is_empty() {
        groups.push((format!("{source}:universe"), direct));
    }
    if let Some(sub) = tbl.get("group").and_then(TomlValue::as_array) {
        for (idx, entry) in sub.iter().enumerate() {
            if let Some(etbl) = entry.as_table() {
                let name = etbl
                    .get("name")
                    .and_then(TomlValue::as_str)
                    .map_or_else(|| format!("group-{}", idx + 1), str::to_owned);
                let pats = toml_string_list(etbl.get("paths"));
                if !pats.is_empty() {
                    groups.push((format!("{source}:universe.{name}"), pats));
                }
            }
        }
    }
    for key in ["excluded", "exclude_paths"] {
        if let Some(raw) = tbl.get(key) {
            let src = format!("{source}.{key}");
            let Some(items) = raw.as_array() else {
                errors.push(format!("{src}: exclusions must be a list of tables"));
                continue;
            };
            for item in items {
                let pat = item
                    .get("path")
                    .or_else(|| item.get("pattern"))
                    .and_then(TomlValue::as_str)
                    .map_or("", str::trim);
                let reason = item
                    .get("reason")
                    .and_then(TomlValue::as_str)
                    .map_or("", str::trim);
                if pat.is_empty() || BROAD_EXCLUSION_PATTERNS.contains(&pat) {
                    errors.push(format!(
                        "{src}: invalid or overly broad exclusion pattern '{pat}'"
                    ));
                } else if reason.is_empty() {
                    errors.push(format!(
                        "{src}: exclusion '{pat}' requires a non-empty reason"
                    ));
                } else {
                    exclusions.push((pat.to_owned(), reason.to_owned(), src.clone()));
                }
            }
        }
    }
}

#[must_use]
#[allow(clippy::too_many_lines)]
pub fn audit_universe(root: &Path) -> UniverseReport {
    let Some(tracked) = git_tracked_files(root) else {
        return UniverseReport {
            exit_code: 2,
            ok: false,
            product_files: 0,
            accounted: Vec::new(),
            excluded: Vec::new(),
            unaccounted: Vec::new(),
            errors: Vec::new(),
            fatal_error: Some(String::from("not a git repository")),
        };
    };
    let (mut groups, mut exclusions, mut errors) = (Vec::new(), Vec::new(), Vec::new());
    if let Ok(t) = fs::read_to_string(root.join("guards/manifest.toml")) {
        match parse_toml(&t) {
            Ok(doc) => parse_universe_table(
                doc.get("universe"),
                "guards/manifest.toml",
                &mut groups,
                &mut exclusions,
                &mut errors,
            ),
            Err(e) => errors.push(format!("manifest.toml: {e}")),
        }
    }
    if let Ok(t) = fs::read_to_string(root.join(THRESHOLDS_REL)) {
        match parse_toml(&t) {
            Ok(doc) => {
                for g in load_coverage_groups(&doc) {
                    if !g.paths.is_empty() {
                        groups.push((format!("thresholds:{}", g.key), g.paths));
                    }
                }
            }
            Err(e) => errors.push(format!("thresholds.toml: {e}")),
        }
    }
    let binding_text = fs::read_to_string(root.join(BINDING_REL)).ok();
    if let Some(ref b) = binding_text {
        for row in markdown_table_rows(&markdown_section(b, "## Architecture")) {
            if row.len() >= 2 && !row[0].eq_ignore_ascii_case("part") && !row[0].starts_with('<') {
                let globs = extract_backticked(&row[1]);
                if !globs.is_empty() {
                    groups.push((format!("binding:{}", row[0].trim_matches('`')), globs));
                }
            }
        }
    }
    if let Ok(t) = fs::read_to_string(root.join("ratchet.toml")) {
        match parse_toml(&t) {
            Ok(doc) => {
                if let Some(parts) = doc
                    .get("architecture")
                    .and_then(TomlValue::as_table)
                    .and_then(|a| a.get("part"))
                    .and_then(TomlValue::as_array)
                {
                    for (idx, part) in parts.iter().enumerate() {
                        let name = part
                            .get("name")
                            .and_then(TomlValue::as_str)
                            .map_or_else(|| format!("part-{}", idx + 1), str::to_owned);
                        let pats = toml_string_list(part.get("paths").or_else(|| part.get("path")));
                        if !pats.is_empty() {
                            groups.push((format!("ratchet.toml:architecture.{name}"), pats));
                        }
                    }
                }
                if let Some(cov) = doc.get("coverage").and_then(TomlValue::as_table) {
                    for (name, entry) in cov {
                        let pats = toml_string_list(entry.get("paths"));
                        if !pats.is_empty() {
                            groups.push((format!("ratchet.toml:coverage.{name}"), pats));
                        }
                    }
                }
                parse_universe_table(
                    doc.get("universe"),
                    "ratchet.toml",
                    &mut groups,
                    &mut exclusions,
                    &mut errors,
                );
            }
            Err(e) => errors.push(format!("ratchet.toml: {e}")),
        }
    }
    let mut test_pats: Vec<String> = DEFAULT_TEST_PATTERNS
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    if let Some(ref b) = binding_text {
        let bullets = markdown_bullets(&markdown_section(b, "## Test paths"));
        for k in ["Tests", "Generated"] {
            if let Some(v) = bullets.get(k)
                && !v.starts_with("none:")
            {
                test_pats.extend(extract_backticked(v));
            }
        }
    }
    let product_files: Vec<String> = tracked
        .into_iter()
        .filter(|p| {
            let low = p.to_ascii_lowercase();
            SOURCE_SUFFIXES.iter().any(|s| low.ends_with(s))
                && !matches_any_glob_str(p, NON_PRODUCT_PATTERNS)
                && !matches_any_glob(p, &test_pats)
        })
        .collect();
    let (mut accounted, mut excluded, mut unaccounted) = (Vec::new(), Vec::new(), Vec::new());
    for path in &product_files {
        if let Some((gname, _)) = groups.iter().find(|(_, pats)| matches_any_glob(path, pats)) {
            accounted.push((path.clone(), gname.clone()));
        } else if let Some((_, reason, src)) = exclusions
            .iter()
            .find(|(pat, _, _)| glob_matches(pat, path))
        {
            excluded.push((path.clone(), reason.clone(), src.clone()));
        } else {
            unaccounted.push(path.clone());
        }
    }
    let ok = errors.is_empty() && unaccounted.is_empty();
    UniverseReport {
        exit_code: u8::from(!ok),
        ok,
        product_files: product_files.len(),
        accounted,
        excluded,
        unaccounted,
        errors,
        fatal_error: None,
    }
}

#[derive(Debug, Clone)]
enum YamlVal {
    Str(String),
    Num(f64),
    List(Vec<Self>),
    Map(BTreeMap<String, Self>),
}

impl YamlVal {
    fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Num(n) if n.is_finite() => Some(*n),
            _ => None,
        }
    }

    fn as_map(&self) -> Option<&BTreeMap<String, Self>> {
        match self {
            Self::Map(m) => Some(m),
            _ => None,
        }
    }

    fn as_list(&self) -> Option<&[Self]> {
        match self {
            Self::List(v) => Some(v.as_slice()),
            _ => None,
        }
    }
}

fn parse_yaml_scalar(raw: &str) -> YamlVal {
    let v = raw.trim();
    if v.starts_with('[') && v.ends_with(']') {
        let items = v[1..v.len() - 1]
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(parse_yaml_scalar)
            .collect();
        return YamlVal::List(items);
    }
    if v.len() >= 2
        && ((v.starts_with('"') && v.ends_with('"')) || (v.starts_with('\'') && v.ends_with('\'')))
    {
        return YamlVal::Str(v[1..v.len() - 1].to_owned());
    }
    if let Ok(n) = v.parse::<f64>()
        && n.is_finite()
    {
        return YamlVal::Num(n);
    }
    YamlVal::Str(v.to_owned())
}

fn parse_yaml_mapping(lines: &[(usize, String)]) -> BTreeMap<String, YamlVal> {
    let mut map: BTreeMap<String, YamlVal> = BTreeMap::new();
    let mut active_list: Option<(String, usize, Vec<YamlVal>)> = None;
    for (indent, text) in lines {
        if let Some((_, li, ref mut items)) = active_list
            && *indent > li
            && let Some(item) = text.strip_prefix("- ")
        {
            items.push(parse_yaml_scalar(item));
            continue;
        }
        if let Some((k, _, items)) = active_list.take() {
            map.insert(k, YamlVal::List(items));
        }
        if let Some((k, v)) = text.split_once(':') {
            let key = k.trim().to_owned();
            if v.trim().is_empty() {
                active_list = Some((key, *indent, Vec::new()));
            } else {
                map.insert(key, parse_yaml_scalar(v));
            }
        }
    }
    if let Some((k, _, items)) = active_list {
        map.insert(k, YamlVal::List(items));
    }
    map
}

fn parse_adr_frontmatter(text: &str) -> BTreeMap<String, YamlVal> {
    let lines: Vec<&str> = text.lines().collect();
    if lines.first().map(|l| l.trim()) != Some("---") {
        return BTreeMap::new();
    }
    let Some(end_idx) = lines.iter().skip(1).position(|l| l.trim() == "---") else {
        return BTreeMap::new();
    };
    let mut result = BTreeMap::new();
    let mut section: Option<String> = None;
    let mut sec_lines: Vec<(usize, String)> = Vec::new();
    let flush = |res: &mut BTreeMap<String, YamlVal>, name: String, sl: &[(usize, String)]| {
        if sl
            .first()
            .is_some_and(|(_, t)| t == "-" || t.starts_with("- "))
        {
            let base = sl[0].0;
            let mut groups: Vec<Vec<(usize, String)>> = Vec::new();
            for (ind, txt) in sl {
                if *ind == base && (txt == "-" || txt.starts_with("- ")) {
                    let rest = txt.strip_prefix('-').unwrap_or("").trim();
                    groups.push(if rest.is_empty() {
                        Vec::new()
                    } else {
                        vec![(*ind + 2, rest.to_owned())]
                    });
                } else {
                    let _ = groups.last_mut().map(|last| last.push((*ind, txt.clone())));
                }
            }
            res.insert(
                name,
                YamlVal::List(
                    groups
                        .into_iter()
                        .filter(|g| !g.is_empty())
                        .map(|g| YamlVal::Map(parse_yaml_mapping(&g)))
                        .collect(),
                ),
            );
        } else {
            res.insert(name, YamlVal::Map(parse_yaml_mapping(sl)));
        }
    };
    for &line in &lines[1..=end_idx] {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        let indent = line.len() - line.trim_start_matches(' ').len();
        if indent == 0 {
            if let Some(sec) = section.take() {
                flush(&mut result, sec, &sec_lines);
                sec_lines.clear();
            }
            if let Some((k, v)) = t.split_once(':') {
                if v.trim().is_empty() {
                    section = Some(k.trim().to_owned());
                } else {
                    result.insert(k.trim().to_owned(), parse_yaml_scalar(v));
                }
            }
        } else if section.is_some() {
            sec_lines.push((indent, t.to_owned()));
        }
    }
    if let Some(sec) = section {
        flush(&mut result, sec, &sec_lines);
    }
    result
}

#[derive(Debug, Clone)]
pub struct TripwireEvaluation {
    pub adr_path: String,
    pub kind: String,
    pub status: String,
    pub detail: String,
    pub metric: String,
    pub value: Option<f64>,
    pub threshold: Option<f64>,
    pub op: String,
    pub message: String,
}

impl TripwireEvaluation {
    #[must_use]
    pub fn to_json_value(&self) -> JsonValue {
        JsonValue::Object(vec![
            (
                String::from("adr_path"),
                JsonValue::Str(self.adr_path.clone()),
            ),
            (String::from("kind"), JsonValue::Str(self.kind.clone())),
            (String::from("status"), JsonValue::Str(self.status.clone())),
            (String::from("detail"), JsonValue::Str(self.detail.clone())),
            (String::from("metric"), JsonValue::Str(self.metric.clone())),
            (
                String::from("value"),
                self.value.map_or(JsonValue::Null, json_f64),
            ),
            (
                String::from("threshold"),
                self.threshold.map_or(JsonValue::Null, json_f64),
            ),
            (String::from("op"), JsonValue::Str(self.op.clone())),
            (
                String::from("message"),
                JsonValue::Str(self.message.clone()),
            ),
        ])
    }
}

#[derive(Debug, Clone)]
pub struct LoopBreakerPrompt {
    pub gate: String,
    pub consecutive_failures: usize,
    pub required_hypotheses: usize,
    pub message: String,
}

impl LoopBreakerPrompt {
    #[must_use]
    pub fn to_json_value(&self) -> JsonValue {
        JsonValue::Object(vec![
            (String::from("gate"), JsonValue::Str(self.gate.clone())),
            (
                String::from("consecutive_failures"),
                JsonValue::U64(self.consecutive_failures as u64),
            ),
            (
                String::from("required_hypotheses"),
                JsonValue::U64(self.required_hypotheses as u64),
            ),
            (
                String::from("message"),
                JsonValue::Str(self.message.clone()),
            ),
        ])
    }
}

fn read_jsonl_records(path: &Path) -> Vec<JsonValue> {
    fs::read_to_string(path)
        .map(|t| {
            t.lines()
                .filter(|l| !l.trim().is_empty())
                .filter_map(|l| parse_json(l).ok())
                .filter(|v| v.as_object().is_some())
                .collect()
        })
        .unwrap_or_default()
}

fn record_matches_gate(rec: &JsonValue, gate: Option<&str>) -> bool {
    gate.is_none_or(|g| {
        rec.get("key").and_then(JsonValue::as_str) == Some(g)
            || rec.get("gate").and_then(JsonValue::as_str) == Some(g)
    })
}

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn compute_telemetry_metric(
    records: &[JsonValue],
    metric: &str,
    gate: Option<&str>,
    window: Option<usize>,
) -> Option<f64> {
    let trim_win = |mut v: Vec<f64>| -> Vec<f64> {
        if let Some(w) = window
            && v.len() > w
        {
            v = v.split_off(v.len() - w);
        }
        v
    };
    if metric == "gate_duration_seconds" || metric == "gate_p95_seconds" {
        let mut vals = trim_win(
            records
                .iter()
                .filter(|r| r.get("kind").is_none() && record_matches_gate(r, gate))
                .filter_map(|r| r.get("seconds").and_then(JsonValue::as_f64))
                .collect(),
        );
        if vals.is_empty() {
            return None;
        }
        if metric == "gate_duration_seconds" {
            return vals.last().copied();
        }
        vals.sort_by(f64::total_cmp);
        let idx = ((0.95 * vals.len() as f64).ceil() as usize)
            .saturating_sub(1)
            .min(vals.len() - 1);
        return Some(vals[idx]);
    }
    if metric == "flake_rate" {
        let mut outcomes: BTreeMap<(String, String), BTreeSet<bool>> = BTreeMap::new();
        for r in records
            .iter()
            .filter(|r| r.get("kind").is_none() && record_matches_gate(r, gate))
        {
            if let (Some(k), Some(t), Some(c)) = (
                r.get("key").and_then(JsonValue::as_str),
                r.get("tree")
                    .and_then(JsonValue::as_str)
                    .filter(|s| *s != "none"),
                r.get("exit").and_then(JsonValue::as_i64),
            ) {
                outcomes
                    .entry((k.to_owned(), t.to_owned()))
                    .or_default()
                    .insert(c == 0);
            }
        }
        return (!outcomes.is_empty()).then(|| {
            outcomes.values().filter(|s| s.len() > 1).count() as f64 / outcomes.len() as f64
        });
    }
    if metric == "guard_denial_rate" {
        let decisions: Vec<String> = records
            .iter()
            .filter(|r| record_matches_gate(r, gate))
            .filter_map(|r| r.get("decision").and_then(JsonValue::as_str))
            .map(str::to_ascii_lowercase)
            .collect();
        if !decisions.is_empty() {
            let denied = decisions
                .iter()
                .filter(|d| *d == "deny" || *d == "denied")
                .count();
            return Some(denied as f64 / decisions.len() as f64);
        }
    }
    let vals = trim_win(
        records
            .iter()
            .filter(|r| record_matches_gate(r, gate))
            .filter_map(|r| {
                let raw = if r.get("metric").and_then(JsonValue::as_str) == Some(metric) {
                    r.get("value")
                } else {
                    r.get(metric)
                };
                raw.and_then(JsonValue::as_f64)
            })
            .collect(),
    );
    vals.last().copied()
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::too_many_lines
)]
fn eval_tripwire_entry(
    adr_path: &str,
    raw: &YamlVal,
    records: &[JsonValue],
    root: &Path,
    run_commands: bool,
) -> TripwireEvaluation {
    let mk = |kind: &str, status: &str, detail: String| TripwireEvaluation {
        adr_path: adr_path.to_owned(),
        kind: kind.to_owned(),
        status: status.to_owned(),
        detail,
        metric: String::new(),
        value: None,
        threshold: None,
        op: String::new(),
        message: String::new(),
    };
    let Some(map) = raw.as_map() else {
        return mk(
            "unknown",
            "error",
            String::from("tripwire entry must be a mapping"),
        );
    };
    let kind = map
        .get("kind")
        .and_then(YamlVal::as_str)
        .unwrap_or("unknown");
    let message = map
        .get("message")
        .and_then(YamlVal::as_str)
        .unwrap_or("")
        .to_owned();
    if kind == "telemetry" {
        let (Some(metric), Some(op), Some(threshold)) = (
            map.get("metric")
                .and_then(YamlVal::as_str)
                .filter(|s| !s.is_empty()),
            map.get("op")
                .and_then(YamlVal::as_str)
                .filter(|s| matches!(*s, ">" | ">=" | "<" | "<=")),
            map.get("threshold").and_then(YamlVal::as_f64),
        ) else {
            return mk(
                "telemetry",
                "error",
                String::from("invalid telemetry tripwire fields"),
            );
        };
        let gate = map
            .get("gate")
            .and_then(YamlVal::as_str)
            .filter(|s| !s.is_empty());
        let window = map
            .get("window_runs")
            .and_then(YamlVal::as_f64)
            .filter(|&v| v > 0.0)
            .map(|v| v as usize);
        let label = gate.map_or_else(|| metric.to_owned(), |g| format!("{metric}[{g}]"));
        let Some(value) = compute_telemetry_metric(records, metric, gate, window) else {
            return TripwireEvaluation {
                metric: metric.to_owned(),
                threshold: Some(threshold),
                op: op.to_owned(),
                message,
                ..mk(
                    "telemetry",
                    "no_data",
                    format!("{label}: no telemetry data yet"),
                )
            };
        };
        let tripped = match op {
            ">" => value > threshold,
            ">=" => value >= threshold,
            "<" => value < threshold,
            _ => value <= threshold,
        };
        let status = if tripped { "tripped" } else { "ok" };
        let detail = format!("{label}={value} ({op} {threshold})");
        return TripwireEvaluation {
            metric: metric.to_owned(),
            value: Some(value),
            threshold: Some(threshold),
            op: op.to_owned(),
            message,
            ..mk("telemetry", status, detail)
        };
    }
    if kind == "command" {
        let argv: Vec<String> = map
            .get("command")
            .and_then(YamlVal::as_list)
            .map(|l| {
                l.iter()
                    .filter_map(YamlVal::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        if argv.is_empty() {
            return mk(
                "command",
                "error",
                String::from("`command` must be a non-empty list of strings"),
            );
        }
        let expected = map
            .get("expect_exit")
            .and_then(YamlVal::as_f64)
            .map_or(0, |v| v as i32);
        let timeout = map
            .get("timeout")
            .and_then(YamlVal::as_f64)
            .filter(|&v| v > 0.0)
            .unwrap_or(30.0);
        let cmd_text = argv.join(" ");
        if !run_commands {
            return TripwireEvaluation {
                message,
                ..mk(
                    "command",
                    "skipped",
                    format!("command `{cmd_text}` skipped"),
                )
            };
        }
        return match run_process_with_timeout(
            &argv,
            root,
            None,
            Duration::from_secs_f64(timeout),
            &[],
        ) {
            Ok(out) if !out.timed_out && out.exit_code == Some(expected) => mk(
                "command",
                "ok",
                format!("command `{cmd_text}` exited {expected}"),
            ),
            Ok(out) => mk(
                "command",
                "tripped",
                format!(
                    "command `{cmd_text}` exited {:?} (expected {expected})",
                    out.exit_code
                ),
            ),
            Err(e) => mk(
                "command",
                "error",
                format!("command `{cmd_text}` could not run: {e}"),
            ),
        };
    }
    mk(kind, "error", format!("unsupported kind `{kind}`"))
}

#[must_use]
pub fn evaluate_adr_tripwires(root: &Path, run_commands: bool) -> Vec<TripwireEvaluation> {
    let adr_dir = root.join("docs/adr");
    if !adr_dir.is_dir() {
        return Vec::new();
    }
    let mut records = read_jsonl_records(&root.join(TIMING_LOG_REL));
    records.extend(read_jsonl_records(&root.join(TELEMETRY_LOG_REL)));
    let mut paths: Vec<PathBuf> = fs::read_dir(&adr_dir)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "md"))
        .collect();
    paths.sort();
    let mut results = Vec::new();
    for path in paths {
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let meta = parse_adr_frontmatter(&text);
        let status = meta
            .get("status")
            .and_then(YamlVal::as_str)
            .unwrap_or("accepted")
            .trim()
            .to_ascii_lowercase();
        if INACTIVE_ADR_STATUSES.iter().any(|s| status.starts_with(s)) {
            continue;
        }
        let rel = path_to_posix(path.strip_prefix(root).unwrap_or(&path));
        if let Some(single) = meta.get("tripwire") {
            results.push(eval_tripwire_entry(
                &rel,
                single,
                &records,
                root,
                run_commands,
            ));
        }
        if let Some(many) = meta.get("tripwires").and_then(YamlVal::as_list) {
            for item in many {
                results.push(eval_tripwire_entry(
                    &rel,
                    item,
                    &records,
                    root,
                    run_commands,
                ));
            }
        }
    }
    results
}

#[must_use]
pub fn render_tripwire_evaluations_text(evaluations: &[TripwireEvaluation]) -> String {
    let count = |s: &str| evaluations.iter().filter(|e| e.status == s).count();
    let (tripped, errors) = (count("tripped"), count("error"));
    let verdict = if tripped > 0 || errors > 0 {
        "red"
    } else {
        "green"
    };
    let mut out = format!(
        "adr-tripwires: {verdict} ({tripped} tripped, {errors} error(s), {} ok, {} skipped, {} no-data)\n",
        count("ok"),
        count("skipped"),
        count("no_data")
    );
    for e in evaluations {
        let tag = if e.status == "tripped" {
            "refuted"
        } else {
            e.status.as_str()
        };
        let _ = writeln!(out, "  - [{tag}] {}: {}", e.adr_path, e.detail);
    }
    out
}

#[must_use]
pub fn check_loop_breaker(root: &Path, gate_filter: Option<&str>) -> Vec<LoopBreakerPrompt> {
    let mut streaks: BTreeMap<String, usize> = BTreeMap::new();
    for rec in read_jsonl_records(&root.join(TIMING_LOG_REL)) {
        if rec.get("kind").is_some() {
            continue;
        }
        if let (Some(key), Some(code)) = (
            rec.get("key")
                .and_then(JsonValue::as_str)
                .filter(|s| !s.is_empty()),
            rec.get("exit").and_then(JsonValue::as_i64),
        ) && gate_filter.is_none_or(|f| f == key)
        {
            let e = streaks.entry(key.to_owned()).or_insert(0);
            *e = if code == 0 { 0 } else { *e + 1 };
        }
    }
    streaks
        .into_iter()
        .filter(|(_, c)| *c >= 2)
        .map(|(gate, count)| LoopBreakerPrompt {
            message: format!(
                "gate `{gate}` failed {count} times in a row: write at least 2 competing hypotheses and run one discriminating check before attempting another patch"
            ),
            gate,
            consecutive_failures: count,
            required_hypotheses: 2,
        })
        .collect()
}

#[must_use]
pub fn render_loop_breaker_text(prompts: &[LoopBreakerPrompt]) -> String {
    if prompts.is_empty() {
        return String::from("loop-breaker: green (no gate failed twice in a row)\n");
    }
    let mut out = format!(
        "loop-breaker: stop ({} gate(s) failed repeatedly)\n",
        prompts.len()
    );
    for p in prompts {
        let _ = writeln!(out, "  - {}", p.message);
    }
    out
}

#[derive(Debug, Clone)]
pub struct LoadTarget {
    pub method: String,
    pub url: String,
    pub expected_status: Option<u16>,
    pub body: Option<Vec<u8>>,
}

impl LoadTarget {
    #[must_use]
    pub fn label(&self) -> String {
        format!("{} {}", self.method, self.url)
    }

    #[must_use]
    pub fn announcement_line(&self) -> String {
        let mut line = format!("{} {}", self.method, self.url);
        if let Some(status) = self.expected_status {
            let _ = write!(line, " {status}");
            if let Some(body) = &self.body {
                let _ = write!(line, " {}", String::from_utf8_lossy(body));
            }
        }
        line
    }

    #[must_use]
    pub const fn accepts(&self, status: u16) -> bool {
        match self.expected_status {
            Some(exp) => status == exp,
            None => status < 400,
        }
    }
}

#[allow(clippy::missing_errors_doc)]
pub fn parse_load_target(spec: &str) -> Result<LoadTarget, String> {
    let trimmed = spec.trim();
    let first = trimmed.split_whitespace().next().unwrap_or("");
    let (method, rest) = if HTTP_METHODS.contains(&first) {
        (first.to_owned(), trimmed[first.len()..].trim_start())
    } else {
        (String::from("GET"), trimmed)
    };
    let url = rest.split_whitespace().next().unwrap_or("");
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(format!("'{url}' is not an http or https URL"));
    }
    let tail = rest[url.len()..].trim_start();
    let (expected_status, body) = if tail.is_empty() {
        (None, None)
    } else {
        let tok = tail.split_whitespace().next().unwrap_or("");
        let code = (tok.len() == 3)
            .then(|| tok.parse::<u16>().ok())
            .flatten()
            .ok_or_else(|| format!("'{spec}' is not [METHOD] URL [STATUS [BODY]]"))?;
        let b = tail[tok.len()..].trim_start();
        (Some(code), (!b.is_empty()).then(|| b.as_bytes().to_vec()))
    };
    Ok(LoadTarget {
        method,
        url: url.to_owned(),
        expected_status,
        body,
    })
}

enum ProbeError {
    Refused(String),
    ConnectionLost(String),
    Other(String),
}

impl ProbeError {
    fn message(self) -> String {
        match self {
            Self::Refused(m) | Self::ConnectionLost(m) | Self::Other(m) => m,
        }
    }
}

fn classify_io_error(phase: &str, err: &std::io::Error) -> ProbeError {
    let msg = format!("{phase} error: {err}");
    if err.kind() == std::io::ErrorKind::ConnectionRefused {
        ProbeError::Refused(msg)
    } else if matches!(
        err.kind(),
        std::io::ErrorKind::ConnectionReset
            | std::io::ErrorKind::BrokenPipe
            | std::io::ErrorKind::UnexpectedEof
            | std::io::ErrorKind::ConnectionAborted
    ) {
        ProbeError::ConnectionLost(msg)
    } else {
        ProbeError::Other(msg)
    }
}

fn send_http_probe(target: &LoadTarget, timeout: Duration) -> Result<(f64, u16), ProbeError> {
    let rest = target
        .url
        .strip_prefix("http://")
        .ok_or_else(|| ProbeError::Other(format!("unsupported scheme in '{}'", target.url)))?;
    let (auth, path) = rest
        .find('/')
        .map_or((rest, "/"), |i| (&rest[..i], &rest[i..]));
    let (host, port) = auth
        .rsplit_once(':')
        .and_then(|(h, p)| Some((h, p.parse::<u16>().ok()?)))
        .unwrap_or((auth, 80));
    let addr = format!("{host}:{port}")
        .to_socket_addrs()
        .ok()
        .and_then(|mut it| it.next())
        .ok_or_else(|| ProbeError::Other(format!("unable to resolve {host}:{port}")))?;
    let started = Instant::now();
    let mut stream =
        TcpStream::connect_timeout(&addr, timeout).map_err(|e| classify_io_error("connect", &e))?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let body = target.body.as_deref().unwrap_or(&[]);
    let mut req = format!(
        "{} {path} HTTP/1.1\r\nHost: {host}:{port}\r\nConnection: close\r\n",
        target.method
    );
    if !body.is_empty() {
        req.push_str("Content-Type: application/json\r\n");
        let _ = write!(req, "Content-Length: {}\r\n", body.len());
    }
    req.push_str("\r\n");
    let mut raw_req = req.into_bytes();
    raw_req.extend_from_slice(body);
    let _ = stream.write_all(&raw_req);
    let mut response = Vec::new();
    let read_res = stream.read_to_end(&mut response);
    if response.is_empty() {
        if let Err(e) = read_res {
            return Err(classify_io_error("read", &e));
        }
        return Err(ProbeError::ConnectionLost(String::from(
            "connection closed before response",
        )));
    }
    let elapsed = started.elapsed().as_secs_f64();
    let first_line = String::from_utf8_lossy(&response)
        .lines()
        .next()
        .unwrap_or("")
        .to_owned();
    let status = first_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| ProbeError::Other(format!("malformed HTTP response: '{first_line}'")))?;
    Ok((elapsed, status))
}

#[must_use]
pub fn same_url_place(a: &str, b: &str) -> bool {
    let split = |u: &str| -> (String, String, String) {
        let rest = u
            .strip_prefix("http://")
            .or_else(|| u.strip_prefix("https://"))
            .unwrap_or(u);
        let (netloc, after_host) = rest
            .find(['/', '?'])
            .map_or((rest, ""), |i| (&rest[..i], &rest[i..]));
        let (path_raw, query) = after_host
            .split_once('?')
            .map_or((after_host, ""), |(p, q)| (p, q));
        let path = if path_raw.is_empty() { "/" } else { path_raw };
        (netloc.to_owned(), path.to_owned(), query.to_owned())
    };
    split(a) == split(b)
}

/// Resolve load-smoke targets enforcing the readiness-only guard unless `--health-only` is set.
///
/// # Errors
/// Returns `(is_usage, message)` when no target can be resolved or when every target is the
/// readiness URL without `--health-only`.
pub fn resolve_load_smoke_targets(
    urls: Vec<LoadTarget>,
    ready: Option<&LoadTarget>,
    health_only: bool,
) -> Result<(Vec<LoadTarget>, Option<String>), (bool, String)> {
    let targets = if !urls.is_empty() {
        urls
    } else if health_only {
        if let Some(r) = ready {
            vec![r.clone()]
        } else {
            return Err((
                true,
                String::from(
                    "ratchet quality load-smoke: --health-only requires --ready or RATCHET_READY",
                ),
            ));
        }
    } else {
        return Err((
            true,
            String::from(
                "ratchet quality load-smoke: name a --url per route, or --health-only while readiness is the only route",
            ),
        ));
    };
    if let Some(ready_target) = ready
        && targets
            .iter()
            .all(|t| same_url_place(&t.url, &ready_target.url))
    {
        if health_only {
            return Ok((
                targets,
                Some(String::from(
                    "load-smoke: health only: readiness is the one route requested (--health-only); name the first real route here when it lands",
                )),
            ));
        }
        return Err((
            false,
            format!(
                "every --url is the readiness URL {}: the smoke overlaps no request a user makes; add a --url per route worth overlapping, or pass --health-only while readiness is the service's only route",
                ready_target.url
            ),
        ));
    }
    Ok((targets, None))
}

#[derive(Debug, Clone, PartialEq)]
pub struct UntilStoppedConfig {
    pub stopping: PathBuf,
    pub sending: PathBuf,
    pub hold_within_secs: f64,
}

#[must_use]
pub fn holding_marker_path(sending: &Path) -> PathBuf {
    let mut os = sending.as_os_str().to_os_string();
    os.push(".holding");
    PathBuf::from(os)
}

fn announce_and_wait_hold(cfg: &UntilStoppedConfig, targets: &[LoadTarget]) -> Result<(), String> {
    let body = targets
        .iter()
        .map(LoadTarget::announcement_line)
        .collect::<Vec<_>>()
        .join("\n");
    let mut pending = cfg.sending.as_os_str().to_os_string();
    pending.push(".pending");
    let pending_path = PathBuf::from(pending);
    fs::write(&pending_path, format!("{body}\n"))
        .and_then(|()| fs::rename(&pending_path, &cfg.sending))
        .map_err(|e| format!("cannot announce sending targets: {e}"))?;
    let holding = holding_marker_path(&cfg.sending);
    let deadline = Instant::now() + Duration::from_secs_f64(cfg.hold_within_secs.max(0.01));
    while !holding.exists() && !cfg.stopping.exists() {
        if Instant::now() >= deadline {
            return Err(format!(
                "the gate did not release load-smoke within {}s",
                cfg.hold_within_secs
            ));
        }
        thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct LoadSmokeOptions {
    pub targets: Vec<LoadTarget>,
    pub concurrency: usize,
    pub requests: Option<usize>,
    pub seconds: f64,
    pub min_requests: usize,
    pub timeout_secs: f64,
    pub until_stopped: Option<UntilStoppedConfig>,
}

#[derive(Debug, Clone)]
pub struct LoadSmokeReport {
    pub ok: bool,
    pub answered: usize,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub max_ms: f64,
    pub problems: Vec<String>,
}

impl LoadSmokeReport {
    #[must_use]
    pub fn format_text(&self) -> String {
        let mut out = String::new();
        if self.answered > 0 {
            let _ = writeln!(
                out,
                "load-smoke: {} answered; latency ms p50 {:.0} p95 {:.0} p99 {:.0} max {:.0} (printed, not judged)",
                self.answered, self.p50_ms, self.p95_ms, self.p99_ms, self.max_ms
            );
        }
        if self.problems.is_empty() {
            let _ = writeln!(out, "load-smoke: green");
        } else {
            for p in &self.problems {
                let _ = writeln!(out, "load-smoke: red: {p}");
            }
        }
        out
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        JsonValue::Object(vec![
            (String::from("ok"), JsonValue::Bool(self.ok)),
            (
                String::from("answered"),
                JsonValue::U64(self.answered as u64),
            ),
            (
                String::from("p50_ms"),
                json_f64(round_one_decimal(self.p50_ms)),
            ),
            (
                String::from("p95_ms"),
                json_f64(round_one_decimal(self.p95_ms)),
            ),
            (
                String::from("p99_ms"),
                json_f64(round_one_decimal(self.p99_ms)),
            ),
            (
                String::from("max_ms"),
                json_f64(round_one_decimal(self.max_ms)),
            ),
            (String::from("problems"), json_strings(&self.problems)),
        ])
        .to_json()
    }
}

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn latency_percentile(sorted: &[f64], frac: f64) -> f64 {
    if sorted.is_empty() {
        0.0
    } else {
        sorted[((frac * sorted.len() as f64) as usize).min(sorted.len() - 1)] * 1000.0
    }
}

fn run_load_worker(
    wid: usize,
    targets: &[LoadTarget],
    max_reqs: Option<usize>,
    issued: &AtomicUsize,
    stopping: Option<&Path>,
    timeout: Duration,
    deadline: Instant,
) -> (Vec<f64>, BTreeMap<String, usize>) {
    let (mut lats, mut errs, mut turn) = (Vec::new(), BTreeMap::new(), wid);
    loop {
        if let Some(lim) = max_reqs {
            let prev = issued.fetch_add(1, Ordering::Relaxed);
            if prev >= lim {
                break;
            }
            turn = prev;
        }
        let after_stop = stopping.is_some_and(Path::exists);
        let goal = &targets[turn % targets.len()];
        match send_http_probe(goal, timeout) {
            Ok((secs, status)) => {
                lats.push(secs);
                if !goal.accepts(status) {
                    *errs
                        .entry(format!("{}: HTTP {status}", goal.label()))
                        .or_insert(0) += 1;
                }
            }
            Err(e) => {
                let stopped = stopping.is_some_and(Path::exists);
                if stopped {
                    match e {
                        ProbeError::Refused(_) => break,
                        ProbeError::ConnectionLost(_) if after_stop => break,
                        other => {
                            *errs
                                .entry(format!("{}: {}", goal.label(), other.message()))
                                .or_insert(0) += 1;
                            break;
                        }
                    }
                }
                *errs
                    .entry(format!("{}: {}", goal.label(), e.message()))
                    .or_insert(0) += 1;
            }
        }
        turn += 1;
        if stopping.is_some_and(Path::exists) {
            break;
        }
        if max_reqs.is_none() && Instant::now() >= deadline {
            break;
        }
    }
    (lats, errs)
}

#[must_use]
pub fn run_load_smoke(options: &LoadSmokeOptions) -> LoadSmokeReport {
    if let Some(cfg) = &options.until_stopped
        && let Err(problem) = announce_and_wait_hold(cfg, &options.targets)
    {
        return LoadSmokeReport {
            ok: false,
            answered: 0,
            p50_ms: 0.0,
            p95_ms: 0.0,
            p99_ms: 0.0,
            max_ms: 0.0,
            problems: vec![problem],
        };
    }
    let targets = Arc::new(options.targets.clone());
    let latencies_acc: Arc<Mutex<Vec<f64>>> = Arc::new(Mutex::new(Vec::new()));
    let errors_acc: Arc<Mutex<BTreeMap<String, usize>>> = Arc::new(Mutex::new(BTreeMap::new()));
    let issued = Arc::new(AtomicUsize::new(0));
    let stopping_path = options.until_stopped.as_ref().map(|c| c.stopping.clone());
    let timeout = Duration::from_secs_f64(options.timeout_secs.max(0.05));
    let deadline = Instant::now() + Duration::from_secs_f64(options.seconds.max(0.01));
    let max_reqs = options.requests;
    let handles: Vec<_> = (0..options.concurrency.max(1))
        .map(|wid| {
            let (targets_arc, lats_arc, errs_arc, issued_arc, stopping_arc) = (
                Arc::clone(&targets),
                Arc::clone(&latencies_acc),
                Arc::clone(&errors_acc),
                Arc::clone(&issued),
                stopping_path.clone(),
            );
            thread::spawn(move || {
                let (lats, errs) = run_load_worker(
                    wid,
                    &targets_arc,
                    max_reqs,
                    &issued_arc,
                    stopping_arc.as_deref(),
                    timeout,
                    deadline,
                );
                lats_arc
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .extend(lats);
                let mut g = errs_arc
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                for (k, v) in errs {
                    *g.entry(k).or_insert(0) += v;
                }
            })
        })
        .collect();
    for h in handles {
        let _ = h.join();
    }
    let mut latencies = latencies_acc.lock().map(|g| g.clone()).unwrap_or_default();
    latencies.sort_by(f64::total_cmp);
    let errors = errors_acc.lock().map(|g| g.clone()).unwrap_or_default();
    let mut problems: Vec<String> = errors
        .into_iter()
        .take(5)
        .map(|(w, c)| format!("{c} x {w}"))
        .collect();
    if latencies.len() < options.min_requests {
        problems.push(format!(
            "{} requests answered, under the floor of {}",
            latencies.len(),
            options.min_requests
        ));
    }
    LoadSmokeReport {
        ok: problems.is_empty(),
        answered: latencies.len(),
        p50_ms: latency_percentile(&latencies, 0.5),
        p95_ms: latency_percentile(&latencies, 0.95),
        p99_ms: latency_percentile(&latencies, 0.99),
        max_ms: latency_percentile(&latencies, 1.0),
        problems,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParserFuzzMode {
    Parser,
    Lister,
}

#[derive(Debug, Clone)]
pub struct ParserFuzzOptions {
    pub mode: ParserFuzzMode,
    pub timeout_secs: f64,
    pub extension: String,
    pub command: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ParserFuzzReport {
    pub ok: bool,
    pub cases_run: usize,
    pub problems: Vec<String>,
}

impl ParserFuzzReport {
    #[must_use]
    pub fn format_text(&self) -> String {
        if self.problems.is_empty() {
            return format!("parser-fuzz: green ({} cases passed)\n", self.cases_run);
        }
        format!(
            "{}\n",
            self.problems
                .iter()
                .map(|p| format!("parser-fuzz: red: {p}"))
                .collect::<Vec<_>>()
                .join("\n")
        )
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        JsonValue::Object(vec![
            (String::from("ok"), JsonValue::Bool(self.ok)),
            (
                String::from("cases_run"),
                JsonValue::U64(self.cases_run as u64),
            ),
            (String::from("problems"), json_strings(&self.problems)),
        ])
        .to_json()
    }
}

#[must_use]
pub fn parser_fuzz_corpus() -> Vec<(&'static str, Vec<u8>)> {
    let mut long_line = b"x = ".to_vec();
    long_line.extend(std::iter::repeat_n(b'a', 8192));
    long_line.push(b'\n');
    vec![
        ("empty", Vec::new()),
        ("utf8-bom", b"\xef\xbb\xbfalpha = 1\n".to_vec()),
        (
            "crlf-and-cr",
            b"alpha = 1\r\nbeta = 2\rgamma = 3\r\n".to_vec(),
        ),
        ("no-final-newline", b"alpha = 1".to_vec()),
        ("unclosed-quote", b"text = \"unterminated string\n".to_vec()),
        (
            "unclosed-comment",
            b"/* unterminated block comment\n".to_vec(),
        ),
        ("unclosed-bracket", b"items = ([{1, 2\n".to_vec()),
        (
            "escaped-quotes",
            b"a = \"escaped \\\" quote \\\\\" + 'single \\' \\\\'\n".to_vec(),
        ),
        (
            "nested-comments",
            b"/* outer /* inner */ still open? */\n".to_vec(),
        ),
        (
            "null-and-invalid-utf8",
            b"alpha\x00beta\xff\xfe\xfd\n".to_vec(),
        ),
        ("long-single-line", long_line),
        (
            "multibyte-unicode",
            "emoji = '\u{2697}' # caf\u{00e9} \u{2014} \u{03c0}\n"
                .as_bytes()
                .to_vec(),
        ),
    ]
}

#[must_use]
pub fn validate_lister_output(name: &str, data: &[u8], stdout: &[u8]) -> Vec<String> {
    let src = String::from_utf8_lossy(data);
    let src_lines: Vec<&str> = src.split('\n').map(|l| l.trim_end_matches('\r')).collect();
    let out = String::from_utf8_lossy(stdout);
    let mut problems = Vec::new();
    for row in out.lines().filter(|l| !l.trim().is_empty()) {
        let fields: Vec<&str> = row.splitn(4, '\t').collect();
        if fields.len() != 4 || fields[0].is_empty() || !matches!(fields[2], "comment" | "doc") {
            problems.push(format!("{name}: malformed lister record: {row:?}"));
            continue;
        }
        let Ok(line_no) = fields[1].parse::<usize>() else {
            problems.push(format!("{name}: malformed lister line: {row:?}"));
            continue;
        };
        if line_no == 0 || line_no > src_lines.len() {
            problems.push(format!("{name}: lister line {line_no} out of range"));
        } else if !src_lines[line_no - 1].contains(fields[3]) {
            problems.push(format!(
                "{name}: lister text {:?} not found on line {line_no}",
                fields[3]
            ));
        }
    }
    problems
}

#[must_use]
pub fn run_parser_fuzz(root: &Path, options: &ParserFuzzOptions) -> ParserFuzzReport {
    let corpus = parser_fuzz_corpus();
    let timeout = Duration::from_secs_f64(options.timeout_secs.max(0.05));
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let temp_dir =
        std::env::temp_dir().join(format!("ratchet-fuzz-{}-{stamp}", std::process::id()));
    let _ = fs::create_dir_all(&temp_dir);
    let mut problems = Vec::new();
    for (name, data) in &corpus {
        let sample = temp_dir.join(format!("case_{name}{}", options.extension));
        let _ = fs::write(&sample, data);
        let target = sample.to_string_lossy();
        let argv: Vec<String> = if options.command.iter().any(|p| p.contains("{file}")) {
            options
                .command
                .iter()
                .map(|p| p.replace("{file}", target.as_ref()))
                .collect()
        } else {
            let mut v = options.command.clone();
            v.push(target.into_owned());
            v
        };
        let run = || match run_process_with_timeout(&argv, root, None, timeout, &[]) {
            Ok(o) if o.timed_out => Err(format!("{name}: timed out")),
            Ok(o) if o.exit_code.is_none() => Err(format!("{name}: crashed with signal")),
            Ok(o) => Ok(o),
            Err(e) => Err(format!("{name}: {e}")),
        };
        match run().and_then(|first| run().map(|second| (first, second))) {
            Ok((first, second)) => {
                if first.exit_code != second.exit_code || first.stdout != second.stdout {
                    problems.push(format!(
                        "{name}: non-deterministic result across repeated runs"
                    ));
                } else if options.mode == ParserFuzzMode::Lister && first.exit_code == Some(0) {
                    problems.extend(validate_lister_output(name, data, &first.stdout));
                }
            }
            Err(e) => problems.push(e),
        }
    }
    let _ = fs::remove_dir_all(&temp_dir);
    ParserFuzzReport {
        ok: problems.is_empty(),
        cases_run: corpus.len(),
        problems,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    static SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(prefix: &str) -> PathBuf {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "rq-ops-{prefix}-{}-{stamp}-{id}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    fn write_rel(root: &Path, rel: &str, content: &str) {
        let path = root.join(rel);
        let _ = path.parent().map(fs::create_dir_all);
        let _ = fs::write(path, content);
    }

    fn git_run(root: &Path, args: &[&str]) {
        let res = Command::new("git")
            .args(args)
            .current_dir(root)
            .env("GIT_AUTHOR_NAME", "T")
            .env("GIT_AUTHOR_EMAIL", "t@e.com")
            .env("GIT_COMMITTER_NAME", "T")
            .env("GIT_COMMITTER_EMAIL", "t@e.com")
            .output();
        assert!(res.is_ok_and(|o| o.status.success()));
    }

    fn init_git(root: &Path) {
        git_run(root, &["init", "-b", "main"]);
        git_run(root, &["config", "user.name", "T"]);
        git_run(root, &["config", "user.email", "t@e.com"]);
    }

    #[test]
    fn xml_and_helper_utilities_cover_edge_cases() {
        let xml = "<?xml version=\"1.0\"?><!DOCTYPE root><!-- c --><root a='&amp;&lt;&gt;&quot;&apos;&#65;&#x42;&unknown;'><![CDATA[raw]]><empty/></root>";
        let evs = parse_xml_events(xml);
        assert!(evs.is_ok());
        for bad in [
            "<!-- unclosed",
            "<![CDATA[unclosed",
            "<?unclosed",
            "<unclosed",
            "<a b></a>",
            "<a b=unquoted></a>",
            "<a b='unclosed></a>",
            "</a>",
            "<a></b>",
            "<></>",
            "<a>",
            "   ",
        ] {
            assert!(parse_xml_events(bad).is_err(), "expected err on {bad}");
        }

        assert_eq!(
            shlex_split("a 'b c' \"d \\\"e\" f\\ g"),
            vec!["a", "b c", "d \"e", "f g"]
        );
        assert!(is_valid_iso_date("2024-02-29"));
        assert!(!is_valid_iso_date("2023-02-29"));
        assert!(!is_valid_iso_date("2024-04-31"));
        assert!(!is_valid_iso_date("2024-13-01"));
        assert!(!is_valid_iso_date("bad"));
        assert!(!is_valid_iso_date("abcd-ef-gh"));
        assert_eq!(unix_secs_to_ymd_hms(0), (1970, 1, 1, 0, 0, 0));
        assert_eq!(
            unix_secs_to_ymd_hms(86_400 * 365 * 50),
            (2019, 12, 20, 0, 0, 0)
        );
        assert_eq!(
            lexical_normalize(Path::new("/a/./b/../c")),
            PathBuf::from("/a/c")
        );
        assert!(normalize_rel_within_root("", Path::new(".")).is_none());
        assert!(normalize_rel_within_root(".", Path::new(".")).is_none());
        assert!(normalize_rel_within_root("/etc/passwd", Path::new("/tmp")).is_none());
        assert_eq!(
            extract_backticked("`a` and `b` and `unclosed"),
            vec!["a", "b"]
        );
        assert!(has_executable_code("a.rs", "fn main() {}"));
        assert!(!has_executable_code("a.rs", "struct S;"));
        assert!(has_executable_code("a.py", "x = 1\n"));
        assert!(!has_executable_code(
            "a.py",
            "# c\nimport os\nfrom x import y\npass\n"
        ));
        assert!(has_executable_code(
            "a.go",
            "package p\n/* c */\nfunc f() {}\n"
        ));
        assert!(!has_executable_code("a.go", "package p // c\n"));
        assert!(has_executable_code("a.ts", "const x = \"a\\\"b\";\n"));
        assert!(!has_executable_code(
            "a.ts",
            "export interface X {}\nexport type Y = string;\n"
        ));
        assert!(has_executable_code("a.rb", "puts 1"));
        assert!(
            run_process_with_timeout(&[], Path::new("."), None, Duration::from_secs(1), &[])
                .is_err()
        );
        let tout = run_process_with_timeout(
            &[
                String::from("sh"),
                String::from("-c"),
                String::from("sleep 1"),
            ],
            Path::new("."),
            None,
            Duration::from_millis(30),
            &[],
        );
        assert!(tout.is_ok_and(|o| o.timed_out));
        let root = temp_dir("helpers");
        write_rel(&root, "a/b.txt", "x");
        write_rel(&root, ".git/ignored", "x");
        assert_ne!(git_seen_files(&root), Vec::<String>::new());
        assert_eq!(mutation_unit_bounds(&[], 1), (0, 0));
        assert_eq!(hash_unit_lines(&[], 0, 0), "unknown");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn coverage_groups_full_branch_matrix() {
        let root = temp_dir("cov-all");
        let bad_combo = evaluate_coverage_groups(
            &root,
            &CoverageOptions {
                reports: vec![],
                write_back: true,
                check_unrecorded: false,
                only: vec![String::from("src/**")],
                ignore: vec![],
            },
        );
        assert!(!bad_combo.ok);
        assert_ne!(bad_combo.format_text(), "");
        assert!(bad_combo.to_json().contains("\"ok\":false"));

        let missing_rep = evaluate_coverage_groups(
            &root,
            &CoverageOptions {
                reports: vec![],
                write_back: false,
                check_unrecorded: false,
                only: vec![],
                ignore: vec![],
            },
        );
        assert!(!missing_rep.ok);

        write_rel(&root, "coverage.xml", "<coverage/>");
        let no_thresh = evaluate_coverage_groups(
            &root,
            &CoverageOptions {
                reports: vec![PathBuf::from("coverage.xml")],
                write_back: false,
                check_unrecorded: false,
                only: vec![],
                ignore: vec![],
            },
        );
        assert!(!no_thresh.ok);

        write_rel(&root, THRESHOLDS_REL, "bad = [");
        let bad_toml = evaluate_coverage_groups(
            &root,
            &CoverageOptions {
                reports: vec![PathBuf::from("coverage.xml")],
                write_back: false,
                check_unrecorded: false,
                only: vec![],
                ignore: vec![],
            },
        );
        assert!(!bad_toml.ok);

        write_rel(&root, THRESHOLDS_REL, "[ceilings]\nseconds = 10\n");
        let empty_groups = evaluate_coverage_groups(
            &root,
            &CoverageOptions {
                reports: vec![PathBuf::from("coverage.xml")],
                write_back: false,
                check_unrecorded: false,
                only: vec![],
                ignore: vec![],
            },
        );
        assert!(!empty_groups.ok);

        write_rel(&root, "src/core.rs", "pub fn a() -> i32 { 1 }\n");
        write_rel(&root, "src/unrec.rs", "pub fn u() -> i32 { 2 }\n");
        write_rel(&root, "src/app.rs", "pub fn b() -> i32 { 3 }\n");
        write_rel(&root, "src/orphan.rs", "pub fn o() -> i32 { 4 }\n");
        write_rel(
            &root,
            THRESHOLDS_REL,
            "[ceilings]\nx = 1\n[rust.coverage.core]\npaths = [\"src/core.rs\", \"src/unrec.rs\"]\nabsolute = true\n\n[rust.coverage.stale]\npaths = [\"src/missing.rs\"]\nabsolute = true\n\n[rust.coverage.app]\npaths = [\"src/app.rs\"]\n\n[rust.coverage.unused]\npaths = [\"src/unused.rs\"]\n",
        );

        write_rel(&root, "bad.lcov", "TN:test\n");
        assert!(
            !evaluate_coverage_groups(
                &root,
                &CoverageOptions {
                    reports: vec![PathBuf::from("bad.lcov")],
                    write_back: false,
                    check_unrecorded: false,
                    only: vec![],
                    ignore: vec![],
                },
            )
            .ok
        );
        write_rel(
            &root,
            "bad_da.lcov",
            "SF:src/core.rs\nDA:1,notanint\nend_of_record\n",
        );
        assert!(
            !evaluate_coverage_groups(
                &root,
                &CoverageOptions {
                    reports: vec![PathBuf::from("bad_da.lcov")],
                    write_back: false,
                    check_unrecorded: false,
                    only: vec![],
                    ignore: vec![],
                },
            )
            .ok
        );

        let abs_core = root.join("src/core.rs");
        let lcov = format!(
            "SF:{}\nDA:1,1\nBRDA:1,0,0,1\nBRDA:1,0,1,0\nend_of_record\nSF:src/app.rs\nDA:1,1\nDA:2,0\nend_of_record\nSF:src/orphan.rs\nDA:1,1\nend_of_record\n",
            abs_core.display()
        );
        write_rel(&root, "cov.lcov", &lcov);
        let rep_fail = evaluate_coverage_groups(
            &root,
            &CoverageOptions {
                reports: vec![root.join("cov.lcov")],
                write_back: false,
                check_unrecorded: true,
                only: vec![],
                ignore: vec![],
            },
        );
        assert!(!rep_fail.ok);
        let txt = rep_fail.format_text();
        assert!(txt.contains("needs 100%"));
        assert!(txt.contains("no line threshold recorded"));
        assert!(txt.contains("measured but in no coverage group"));
        assert!(txt.contains("stale absolute path"));
        assert!(txt.contains("no recorded executable lines"));

        let only_none = evaluate_coverage_groups(
            &root,
            &CoverageOptions {
                reports: vec![PathBuf::from("cov.lcov")],
                write_back: false,
                check_unrecorded: false,
                only: vec![String::from("nope/**")],
                ignore: vec![],
            },
        );
        assert!(!only_none.ok);

        write_rel(
            &root,
            "cobertura.xml",
            "<coverage><sources><source>src</source></sources><packages><package><classes><class filename=\"core.rs\"><lines><line number=\"1\" hits=\"1\" condition-coverage=\"100% (2/2)\"/></lines></class><class filename=\"app.rs\"><lines><line hits=\"1\"/></lines></class></classes></package></packages></coverage>",
        );
        let write_ok = evaluate_coverage_groups(
            &root,
            &CoverageOptions {
                reports: vec![PathBuf::from("cobertura.xml")],
                write_back: true,
                check_unrecorded: false,
                only: vec![],
                ignore: vec![],
            },
        );
        assert!(write_ok.ok, "{:?}", write_ok.problems);
        assert!(write_ok.format_text().contains("coverage: green"));

        write_rel(
            &root,
            "app_low.lcov",
            "SF:src/app.rs\nDA:1,0\nend_of_record\n",
        );
        let low = evaluate_coverage_groups(
            &root,
            &CoverageOptions {
                reports: vec![PathBuf::from("app_low.lcov")],
                write_back: true,
                check_unrecorded: false,
                only: vec![],
                ignore: vec![],
            },
        );
        assert!(!low.ok);
        assert!(low.problems.iter().any(|p| p.contains("below the ratchet")));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn mutation_plan_and_survivors_full_matrix() {
        let root = temp_dir("mut-all");
        init_git(&root);
        assert_eq!(parse_shard_spec("1/2"), Ok((1, 2)));
        assert!(parse_shard_spec("bad").is_err());
        assert!(parse_shard_spec("0/2").is_err());
        assert!(parse_shard_spec("3/2").is_err());
        assert_eq!(
            parse_weight_spec("a.rs=2.5"),
            Ok((String::from("a.rs"), 2.5))
        );
        assert!(parse_weight_spec("noequals").is_err());
        assert!(parse_weight_spec("=1").is_err());
        assert!(parse_weight_spec("a.rs=-1").is_err());

        write_rel(&root, "empty.json", "   ");
        assert_eq!(
            load_mutation_weights(&root.join("empty.json")),
            Ok(BTreeMap::new())
        );
        write_rel(&root, "dict.json", r#"{"a.rs": 4.0}"#);
        assert_eq!(
            load_mutation_weights(&root.join("dict.json")).map(|m| m.len()),
            Ok(1)
        );
        write_rel(
            &root,
            "rows.jsonl",
            "{\"path\":\"a.rs\",\"seconds\":2}\n{\"path\":\"a.rs\",\"seconds\":6}\n{\"item\":\"b.rs\",\"cost\":3}\n",
        );
        let w = load_mutation_weights(&root.join("rows.jsonl")).unwrap_or_default();
        assert_eq!(w.get("a.rs"), Some(&4.0));
        assert_eq!(w.get("b.rs"), Some(&3.0));

        write_rel(&root, "src/a.rs", "fn a() {\n  1\n}\n");
        let plan_lines = run_mutation_plan(
            &root,
            &MutationPlanOptions {
                items: vec![
                    String::from("src/a.rs"),
                    String::from("src/b.rs:1-3"),
                    String::from("src/b.rs:4-6"),
                    String::from("src/b.rs:10-12"),
                    String::from("skip.rs"),
                    String::new(),
                ],
                includes: vec![String::from("src/**")],
                excludes: vec![String::from("skip.rs")],
                shard_index: 1,
                shard_total: 2,
                weights: BTreeMap::from([(String::from("src/a.rs"), 10.0)]),
                balance: true,
                format: MutationPlanFormat::Lines,
                ..MutationPlanOptions::default()
            },
        );
        assert!(plan_lines.contains("src/a.rs"));
        assert_eq!(
            run_mutation_plan(
                &root,
                &MutationPlanOptions {
                    items: vec![],
                    includes: vec![],
                    excludes: vec![],
                    shard_index: 1,
                    shard_total: 1,
                    weights: BTreeMap::new(),
                    balance: false,
                    format: MutationPlanFormat::Csv,
                    ..MutationPlanOptions::default()
                }
            ),
            ""
        );
        let diff_out = run_mutation_plan(
            &root,
            &MutationPlanOptions {
                items: vec![String::from("src/a.rs"), String::from("src/b.rs:2-3")],
                includes: vec![],
                excludes: vec![],
                shard_index: 1,
                shard_total: 1,
                weights: BTreeMap::new(),
                balance: false,
                format: MutationPlanFormat::Diff,
                ..MutationPlanOptions::default()
            },
        );
        assert!(diff_out.contains("+++ b/src/a.rs"));
        assert!(diff_out.contains("@@ -2,0 +2,2 @@"));

        let (_, p_bad_toml) = parse_mutation_register("bad = [");
        assert_ne!(p_bad_toml, Vec::<String>::new());
        let (_, p_extra) = parse_mutation_register("extra = 1\nsurvivor = \"nope\"\n");
        assert_eq!(p_extra.len(), 2);
        let (_, p_nottbl) = parse_mutation_register("survivor = [1]\n");
        assert_ne!(p_nottbl, Vec::<String>::new());

        write_rel(
            &root,
            "src/calc.rs",
            "fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n",
        );
        git_run(&root, &["add", "."]);
        git_run(&root, &["commit", "-m", "base"]);
        write_rel(
            &root,
            "src/calc.rs",
            "fn add(a: i32, b: i32) -> i32 {\n    a + b + 0\n}\n",
        );
        assert_ne!(
            changed_mutation_scope(&root, Some("HEAD"), false),
            Vec::<String>::new()
        );
        assert_ne!(
            changed_mutation_scope(&root, Some("HEAD"), true),
            Vec::<String>::new()
        );

        let lines = ["fn add(a: i32, b: i32) -> i32 {", "    a + b + 0", "}"];
        let hash = hash_unit_lines(&lines, 0, 3);
        let reg = format!(
            "[[survivor]]\ntool = \"m\"\nidentity = \"src/calc.rs:Op:-@2:5-2:6\"\nfunction_hash = \"{hash}\"\nreason = \"equivalent mutant documented carefully\"\ndate = 2026-04-01\n\
             [[survivor]]\ntool = \"m\"\nidentity = \"src/calc.rs:Op:stale@2:5-2:6\"\nfunction_hash = \"{hash}\"\nreason = \"stale entry for testing stale detection\"\ndate = 2026-04-01\n\
             [[survivor]]\ntool = \"m\"\nidentity = \"src/calc.rs:Op:to@2:5-2:6\"\nfunction_hash = \"{hash}\"\nreason = \"timeout entry for testing timeout check\"\ndate = 2026-04-01\n"
        );
        write_rel(&root, MUTATION_REGISTER_REL, &reg);

        let mutants = "\
not-json
{\"file\":\"src/calc.rs\",\"mutator\":\"\",\"status\":\"bad\",\"start\":[0,1]}
{\"file\":\"src/calc.rs\",\"mutator\":\"Op\",\"status\":\"killed\",\"start\":[2,5],\"unit\":[9,10]}
{\"file\":\"src/calc.rs\",\"mutator\":\"Op\",\"replacement\":\"*\",\"status\":\"killed\",\"start\":[2,5],\"end\":[2,6],\"unit\":[1,3],\"killed_by\":[\"tests/unit/a.rs\"]}
{\"file\":\"src/calc.rs\",\"mutator\":\"Op\",\"replacement\":\"-\",\"status\":\"survived\",\"start\":[2,5],\"end\":[2,6]}
{\"file\":\"src/calc.rs\",\"mutator\":\"Op\",\"replacement\":\"/\",\"status\":\"survived\",\"start\":[2,5],\"end\":[2,6]}
{\"file\":\"src/calc.rs\",\"mutator\":\"Op\",\"replacement\":\"+\",\"status\":\"undecided\",\"start\":[2,5],\"end\":[2,6]}
{\"file\":\"src/calc.rs\",\"mutator\":\"Op\",\"replacement\":\"to\",\"status\":\"timeout\",\"start\":[2,5],\"end\":[2,6]}
";
        let rep = evaluate_mutation_survivors(
            &root,
            &MutationSurvivorsOptions {
                tool: Some(String::from("m")),
                mutants_path: None,
                mutants_stdin: Some(mutants.to_owned()),
                register_path: None,
                only: vec![String::from("src/calc.rs:1-3")],
                black_box_prefixes: vec![String::from("tests/acceptance/")],
                min_black_box_kill_rate: Some(0.5),
            },
        );
        assert!(!rep.ok);
        assert!(rep.format_text().contains("mutation: red:"));
        assert!(rep.to_json().contains("\"green\":false"));

        let missing_m = evaluate_mutation_survivors(
            &root,
            &MutationSurvivorsOptions {
                tool: Some(String::from("m")),
                mutants_path: Some(PathBuf::from("nope.jsonl")),
                mutants_stdin: None,
                register_path: None,
                only: vec![],
                black_box_prefixes: vec![],
                min_black_box_kill_rate: None,
            },
        );
        assert!(!missing_m.ok);

        let empty_m = evaluate_mutation_survivors(
            &root,
            &MutationSurvivorsOptions {
                tool: Some(String::from("m")),
                mutants_path: None,
                mutants_stdin: Some(String::new()),
                register_path: None,
                only: vec![],
                black_box_prefixes: vec![],
                min_black_box_kill_rate: None,
            },
        );
        assert!(!empty_m.ok);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn changed_tests_counts_stability_and_junit_slice_full_matrix() {
        let root = temp_dir("ct-tc-js");
        let no_git = run_changed_tests(&root, &ChangedTestsOptions::default());
        assert!(no_git.ok);
        assert!(no_git.to_json().contains("\"base\":null"));

        init_git(&root);
        write_rel(
            &root,
            BINDING_REL,
            "## Tests\n| Suite | Gate | Files | Run files |\n| --- | --- | --- | --- |\n| unit | `just test` | `tests/**` | `just t` |\n\n| Sources | Suite | Tests |\n| --- | --- | --- |\n| `src/**` | unit | `tests/test_extra.py` |\n",
        );
        write_rel(
            &root,
            FLAGS_REL,
            "| Flag | Owner |\n| --- | --- |\n| `old_flag` | team |\n",
        );
        write_rel(
            &root,
            "src/lib.rs",
            "pub fn f() {}\n#[cfg(test)]\nmod t {}\n",
        );
        write_rel(&root, "tests/lib_test.rs", "fn t() {}\n");
        write_rel(&root, "app/a.py", "x = 1\n");
        write_rel(&root, "tests/test_a.py", "def test_a(): assert 1 == 1\n");
        write_rel(
            &root,
            "tests/test_extra.py",
            "def test_e(): assert 1 == 1\n",
        );
        write_rel(&root, "web/b.ts", "export const b = 1;\n");
        write_rel(
            &root,
            "web/b.spec.ts",
            "test('b', () => expect(1).toBe(1));\n",
        );
        git_run(&root, &["add", "."]);
        git_run(&root, &["commit", "-m", "base"]);

        write_rel(
            &root,
            "src/lib.rs",
            "pub fn f() { let _ = 1; }\n#[cfg(test)]\nmod t {}\n",
        );
        write_rel(&root, "app/a.py", "x = 2\n");
        write_rel(&root, "web/b.ts", "export const b = 2;\n");
        write_rel(&root, "tests/test_a.py", "def test_a(): assert 2 == 2\n");
        let ct = run_changed_tests(
            &root,
            &ChangedTestsOptions {
                base: Some(String::from("HEAD")),
                list_only: true,
                ..ChangedTestsOptions::default()
            },
        );
        assert!(ct.ok);
        assert!(ct.format_text().contains("tests/test_extra.py"));
        assert!(ct.impacted_tests.contains(&String::from("web/b.spec.ts")));
        assert!(
            ct.impacted_tests
                .contains(&String::from("tests/lib_test.rs"))
        );

        // Actual test execution + named suites + deferred suite + none run_files + failing runner + unknown suite
        write_rel(
            &root,
            BINDING_REL,
            "\
## Gates
| Question | Tool | Tier | Threshold source | Entry point |
| --- | --- | --- | --- | --- |
| unit | `pytest` | 1 | | `just test` |
| e2e | `pytest` | 2 | | `just e2e` |

## Tests
| Suite | Gate | Files | Run files |
| --- | --- | --- | --- |
| main | `just test` | `tests/**` | `echo RAN` |
| e2e | `just e2e` | `e2e/**` | `echo E2E` |
| unrunnable | `just slow` | `slow/**` | none: full db only |
| fail_suite | `just fail` | `fail/**` | `sh -c 'echo boom >&2; exit 1' --` |
| bad_bin | `just bad` | `bad/**` | `/nonexistent-ratchet-test-runner` |
| empty_globs | `just empty` | no_globs | echo plain |
| plain_run | `just plain` | `plain/**` | echo plain |
",
        );
        write_rel(&root, "e2e/test_e2e.py", "def test_e(): pass\n");
        write_rel(&root, "slow/test_s.py", "def test_s(): pass\n");
        write_rel(&root, "fail/test_f.py", "def test_f(): pass\n");
        write_rel(&root, "bad/test_b.py", "def test_b(): pass\n");

        // Default scope selects deferred (tier 2) suite `e2e`
        let ct_def = run_changed_tests(
            &root,
            &ChangedTestsOptions {
                base: Some(String::from("HEAD")),
                ..ChangedTestsOptions::default()
            },
        );
        assert!(ct_def.ok);
        assert!(ct_def.format_text().contains("E2E"));

        // Named suite `main` executes `echo RAN`
        let ct_main = run_changed_tests(
            &root,
            &ChangedTestsOptions {
                base: Some(String::from("HEAD")),
                suites: vec![String::from("main")],
                ..ChangedTestsOptions::default()
            },
        );
        assert!(ct_main.ok);
        assert!(ct_main.format_text().contains("RAN"));

        // `none:` Run files reports skipped cleanly
        let ct_unrun = run_changed_tests(
            &root,
            &ChangedTestsOptions {
                base: Some(String::from("HEAD")),
                suites: vec![String::from("unrunnable")],
                ..ChangedTestsOptions::default()
            },
        );
        assert!(ct_unrun.ok);
        assert!(ct_unrun.format_text().contains("not run"));

        // Failing runner exits red with stderr
        let ct_fail = run_changed_tests(
            &root,
            &ChangedTestsOptions {
                base: Some(String::from("HEAD")),
                suites: vec![String::from("fail_suite")],
                ..ChangedTestsOptions::default()
            },
        );
        assert!(!ct_fail.ok);
        assert!(ct_fail.format_text().contains("boom"));
        assert!(ct_fail.format_text().contains("changed_tests: red"));

        // Missing binary runner fails cleanly
        let ct_bad_bin = run_changed_tests(
            &root,
            &ChangedTestsOptions {
                base: Some(String::from("HEAD")),
                suites: vec![String::from("bad_bin")],
                ..ChangedTestsOptions::default()
            },
        );
        assert!(!ct_bad_bin.ok);
        assert!(ct_bad_bin.format_text().contains("cannot run"));

        // Unknown suite name fails cleanly
        let ct_unk = run_changed_tests(
            &root,
            &ChangedTestsOptions {
                base: Some(String::from("HEAD")),
                suites: vec![String::from("nope")],
                ..ChangedTestsOptions::default()
            },
        );
        assert!(!ct_unk.ok);
        assert!(ct_unk.format_text().contains("unknown suite"));

        // `all` and default non-deferred suite (tier 1 only)
        write_rel(
            &root,
            BINDING_REL,
            "## Tests\n| Suite | Gate | Files | Run files |\n| --- | --- | --- | --- |\n| empty_match | `just x` | `nomatch/**` | `echo x` |\n",
        );
        let ct_zero = run_changed_tests(
            &root,
            &ChangedTestsOptions {
                base: Some(String::from("HEAD")),
                ..ChangedTestsOptions::default()
            },
        );
        assert!(ct_zero.ok);
        assert!(ct_zero.format_text().contains("no impacted test files"));
        let ct_all_zero = run_changed_tests(
            &root,
            &ChangedTestsOptions {
                base: Some(String::from("HEAD")),
                suites: vec![String::from("all")],
                ..ChangedTestsOptions::default()
            },
        );
        assert!(ct_all_zero.ok);

        write_rel(
            &root,
            BINDING_REL,
            "## Tests\n| Suite | Gate | Files | Run files |\n| --- | --- | --- | --- |\n| a | `just a` | `tests/**` | `just a` |\n| b | `just b` | `tests/**` | `just b` |\n",
        );
        let clash = run_changed_tests(
            &root,
            &ChangedTestsOptions {
                base: Some(String::from("HEAD")),
                ..ChangedTestsOptions::default()
            },
        );
        assert!(!clash.ok);

        write_rel(&root, "suite_only.xml", "<testsuite tests=\"5\"/>");
        assert_eq!(count_tests_in_report(&root.join("suite_only.xml")), Ok(5));
        write_rel(
            &root,
            "vitest_arr.json",
            r#"{"testResults":[{"assertionResults":[{"title":"a"},{"title":"b"}]}]}"#,
        );
        assert_eq!(count_tests_in_report(&root.join("vitest_arr.json")), Ok(2));
        write_rel(&root, "bad_rep.json", r#"{"other":1}"#);
        assert!(count_tests_in_report(&root.join("bad_rep.json")).is_err());

        assert_eq!(
            evaluate_test_counts(
                &root,
                &TestCountsOptions {
                    head: None,
                    base_count: None,
                    reports: vec![],
                    base: None,
                    write_back: false,
                }
            )
            .exit_code,
            2
        );
        assert_eq!(
            evaluate_test_counts(
                &root,
                &TestCountsOptions {
                    head: Some(-1),
                    base_count: Some(1),
                    reports: vec![],
                    base: None,
                    write_back: false,
                }
            )
            .exit_code,
            2
        );
        assert_eq!(
            evaluate_test_counts(
                &root,
                &TestCountsOptions {
                    head: None,
                    base_count: None,
                    reports: vec![PathBuf::from("missing.xml")],
                    base: None,
                    write_back: false,
                }
            )
            .exit_code,
            1
        );
        write_rel(&root, THRESHOLDS_REL, "[tests]\ncount = 2\n");
        let raised = evaluate_test_counts(
            &root,
            &TestCountsOptions {
                head: Some(5),
                base_count: None,
                reports: vec![],
                base: None,
                write_back: true,
            },
        );
        assert_eq!(raised.exit_code, 0);
        assert!(raised.to_json().contains("\"ok\":true"));

        write_rel(&root, FLAGS_REL, "| Flag | Owner |\n| --- | --- |\n");
        let retired_flag = evaluate_test_counts(
            &root,
            &TestCountsOptions {
                head: Some(3),
                base_count: Some(5),
                reports: vec![],
                base: Some(String::from("HEAD")),
                write_back: false,
            },
        );
        assert_eq!(retired_flag.exit_code, 0);
        assert!(retired_flag.message.contains("retired flag"));

        let stab_auto = run_test_stability(
            &root,
            &TestStabilityOptions {
                runs: 2,
                seeds: vec![],
                changed: true,
                suites: vec![],
                base: Some(String::from("HEAD")),
                command: vec![
                    String::from("sh"),
                    String::from("-c"),
                    String::from("echo {seed} {files}"),
                ],
            },
        );
        assert_eq!(stab_auto.exit_code, 1);

        write_rel(&root, BINDING_REL, "# empty\n");
        let stab_ok = run_test_stability(
            &root,
            &TestStabilityOptions {
                runs: 1,
                seeds: vec![],
                changed: true,
                suites: vec![],
                base: Some(String::from("HEAD")),
                command: vec![
                    String::from("sh"),
                    String::from("-c"),
                    String::from("echo {seed}"),
                    String::from("{files}"),
                ],
            },
        );
        assert_eq!(stab_ok.exit_code, 0);

        let js_missing = evaluate_junit_slice(&JunitSliceOptions {
            report: root.join("nope.xml"),
            matches: vec![],
            allow_skipped: false,
            check_skipped: false,
            allow_skipped_prefixes: vec![],
            allow_skipped_reasons: vec![],
        });
        assert!(!js_missing.ok);
        assert!(
            js_missing
                .format_text(
                    &root.join("nope.xml"),
                    &JunitSliceOptions {
                        report: root.join("nope.xml"),
                        matches: vec![],
                        allow_skipped: false,
                        check_skipped: false,
                        allow_skipped_prefixes: vec![],
                        allow_skipped_reasons: vec![],
                    }
                )
                .contains("missing report")
        );

        write_rel(&root, "bad.xml", "<broken");
        assert!(
            !evaluate_junit_slice(&JunitSliceOptions {
                report: root.join("bad.xml"),
                matches: vec![],
                allow_skipped: false,
                check_skipped: false,
                allow_skipped_prefixes: vec![],
                allow_skipped_reasons: vec![],
            })
            .ok
        );

        write_rel(
            &root,
            "full.xml",
            "<testsuite><testcase file=\"a.py\" name=\"t1\"/><testcase file=\"b.py\" name=\"t2\"><error/></testcase><testcase file=\"c.py\" name=\"t3\"><skipped>body reason</skipped></testcase><testcase file=\"d.py\" name=\"t4\"><skipped/></testcase></testsuite>",
        );
        let opts_zero = JunitSliceOptions {
            report: root.join("full.xml"),
            matches: vec![String::from("none")],
            allow_skipped: false,
            check_skipped: false,
            allow_skipped_prefixes: vec![],
            allow_skipped_reasons: vec![],
        };
        let r_zero = evaluate_junit_slice(&opts_zero);
        assert!(!r_zero.ok);
        assert!(
            r_zero
                .format_text(&opts_zero.report, &opts_zero)
                .contains("0 tests matched")
        );

        let opts_all = JunitSliceOptions {
            report: root.join("full.xml"),
            matches: vec![],
            allow_skipped: false,
            check_skipped: false,
            allow_skipped_prefixes: vec![String::from("c.py")],
            allow_skipped_reasons: vec![],
        };
        let r_all = evaluate_junit_slice(&opts_all);
        assert!(!r_all.ok);
        assert!(
            r_all
                .format_text(&opts_all.report, &opts_all)
                .contains("FAIL")
        );
        assert!(r_all.to_json().contains("\"ok\":false"));

        write_rel(&root, "empty.xml", "<testsuite/>");
        let opts_empty = JunitSliceOptions {
            report: root.join("empty.xml"),
            matches: vec![],
            allow_skipped: false,
            check_skipped: true,
            allow_skipped_prefixes: vec![],
            allow_skipped_reasons: vec![],
        };
        let r_empty = evaluate_junit_slice(&opts_empty);
        assert!(
            r_empty
                .format_text(&opts_empty.report, &opts_empty)
                .contains("0 tests")
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn high_assurance_anti_tautology_holdout_universe_tripwires_smoke_fuzz()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_dir("ha-at-hu-tsf");
        init_git(&root);

        assert_eq!(check_error_envelopes(&[]).1.len(), 1);
        assert_eq!(check_error_envelopes(&[root.join("missing")]).1.len(), 1);
        assert!(scan_error_envelope("panic: boom").contains(&"stack-trace"));
        assert!(scan_error_envelope("  at fn (app.js:12)").contains(&"stack-trace"));
        assert!(
            scan_error_envelope(concat!("-----BEGIN ", "RSA PRIVATE KEY-----"))
                .contains(&"credential-pattern")
        );
        assert!(
            scan_error_envelope(concat!("AKIA", "1234567890ABCDEF"))
                .contains(&"credential-pattern")
        );
        assert!(
            scan_error_envelope(concat!("sk_live_", "abcdefgh1234"))
                .contains(&"credential-pattern")
        );
        assert!(scan_error_envelope("api_key = 'supersecret99'").contains(&"credential-pattern"));

        assert_eq!(parse_semver("v1.2.3-rc1"), Some((1, 2, 3)));
        assert_eq!(parse_semver("1.2"), None);
        assert_eq!(parse_semver("1. 2.3"), None);

        write_rel(&root, "arr.json", "[]");
        write_rel(&root, "nofields.json", r#"{"version":"1.0.0"}"#);
        write_rel(
            &root,
            "badfield.json",
            r#"{"version":"bad","fields":{"a":123}}"#,
        );
        assert_ne!(
            check_wire_compat(
                &root.join("missing"),
                &root.join("arr.json"),
                &WireCompatOptions::default()
            ),
            Vec::<String>::new()
        );
        assert_ne!(
            check_wire_compat(
                &root.join("nofields.json"),
                &root.join("badfield.json"),
                &WireCompatOptions::default()
            ),
            Vec::<String>::new()
        );

        write_rel(
            &root,
            "wbase.json",
            r#"{"version":"1.0.0","additionalProperties":false,"fields":{"a":"string","b":{"type":"integer","required":false},"c":"boolean","d":"number","e":"array","f":"object"}}"#,
        );
        write_rel(
            &root,
            "whead.json",
            r#"{"version":"1.1.0","fields":{"b":{"type":"integer","required":true},"c":"string","g":{"type":"string","required":true}}}"#,
        );
        write_rel(&root, "payload.json", r#"{"b":1}"#);
        let wc_fail = check_wire_compat(
            &root.join("wbase.json"),
            &root.join("whead.json"),
            &WireCompatOptions {
                base_version: None,
                head_version: None,
                reader_cmd: Some(String::from("sh -c 'exit 1'")),
                payload_path: Some(root.join("payload.json")),
                ..WireCompatOptions::default()
            },
        );
        assert!(wc_fail.len() >= 3);
        let wc_ok_reader = check_wire_compat(
            &root.join("wbase.json"),
            &root.join("wbase.json"),
            &WireCompatOptions {
                base_version: Some(String::from("1.0.0")),
                head_version: Some(String::from("2.0.0")),
                reader_cmd: Some(String::from("sh -c 'cat >/dev/null'")),
                payload_path: None,
                ..WireCompatOptions::default()
            },
        );
        assert_eq!(wc_ok_reader.len(), 1);
        let wc_bad_payload = check_wire_compat(
            &root.join("wbase.json"),
            &root.join("wbase.json"),
            &WireCompatOptions {
                base_version: None,
                head_version: None,
                reader_cmd: Some(String::from("true")),
                payload_path: Some(root.join("missing.json")),
                ..WireCompatOptions::default()
            },
        );
        assert_ne!(wc_bad_payload, Vec::<String>::new());

        let schemes = vec![String::from("http"), String::from("https")];
        assert_eq!(check_ssrf_targets(&[], &schemes).1.len(), 1);
        for target in [
            "",
            "http:///",
            "http://localhost/",
            "http://foo.local/",
            "http://[::1]/",
            "http://[fe80::1]/",
            "http://[fc00::1]/",
            "http://[2001:db8::1]/",
            "http://[::ffff:127.0.0.1]/",
            "http://017700000001/",
            "http://2130706433/",
            "http://0.0.0.0/",
            "http://100.64.0.1/",
            "10.0.0.1",
            "http://169.254.169.254/",
        ] {
            assert!(
                ssrf_target_problem(target, &schemes).is_some(),
                "expected refuse {target}"
            );
        }
        assert!(ssrf_target_problem("https://[2606:4700::1111]/", &schemes).is_none());
        assert!(ssrf_target_problem("https://1.1.1.1/", &schemes).is_none());

        assert!(parse_budget_spec("bad").is_none());
        assert!(parse_budget_spec("=10").is_none());
        assert!(parse_budget_spec("a=0").is_none());
        assert_ne!(
            load_bundle_budget_config(&root.join("nope.toml")).2,
            Vec::<String>::new()
        );
        write_rel(&root, "bad_b.toml", "bad = [");
        assert_ne!(
            load_bundle_budget_config(&root.join("bad_b.toml")).2,
            Vec::<String>::new()
        );
        write_rel(
            &root,
            "b_cfg.toml",
            "total_max_bytes = -1\n[budgets]\n\"a.js\" = 0\n\"b.js\" = 100\n",
        );
        let (rules, _, errs) = load_bundle_budget_config(&root.join("b_cfg.toml"));
        assert_eq!(rules.len(), 1);
        assert_eq!(errs.len(), 2);
        write_rel(&root, "b_nottbl.toml", "budgets = 1\n");
        assert_ne!(
            load_bundle_budget_config(&root.join("b_nottbl.toml")).2,
            Vec::<String>::new()
        );
        assert_ne!(
            check_bundle_budget(&root, &[], None).1,
            Vec::<String>::new()
        );
        assert_ne!(
            check_bundle_budget(&root, &[(String::from("nope/*.js"), 10)], None).1,
            Vec::<String>::new()
        );
        write_rel(&root, "dist/a.js", "0123456789");
        assert_ne!(
            check_bundle_budget(&root, &[(String::from("dist/*.js"), 20)], Some(5)).1,
            Vec::<String>::new()
        );

        let py_cases = "\
@pytest.mark.skip()
def test_dec_skip():
    assert 1 == 2

@pytest.mark.skipif(True, reason='PROJ-1')
def test_allowed_skip():
    assert 1 == 2

def test_early():
    return
    assert 1 == 2

def test_call_skip():
    pytest.skip('no reason')

def test_const_and_eq():
    assert True
    self.assertEqual(x, x)

def test_mock_attr():
    assert m.called

def helper():
    pass
";
        let pf = check_python_tautologies("t.py", py_cases, &[]);
        assert!(pf.len() >= 5);

        let br_cases = "\
func TestGo(t *testing.T) {
    return
}
test.skip('ts skip', () => {
    expect(1).toBe(1);
});
test('mock only', () => {
    expect(fn).toHaveBeenCalled();
});
test('zero', () => {
    const x = 1;
});
#[test]
fn test_const() {
    assert!(true);
}
#[should_panic]
#[test]
fn test_panic() {
    panic!();
}
";
        let bf = check_brace_tautologies("t.ts", br_cases, &[]);
        assert!(bf.len() >= 5);

        write_rel(&root, "tests/ground-truth/gt.py", "def test_gt(): pass\n");
        write_rel(
            &root,
            "tests/test_dir.py",
            "def test_ok():\n    assert 1 + 1 == 2\n",
        );
        git_run(&root, &["add", "."]);
        git_run(&root, &["commit", "-m", "gt"]);
        write_rel(&root, "tests/ground-truth/gt.py", "def test_gt(): return\n");
        let at_rep = check_anti_tautology_paths(
            &[root.join("tests"), root.join("tests/ground-truth/gt.py")],
            Some(&root),
            &[],
            Some("HEAD"),
        );
        assert!(!at_rep.passed);
        assert!(at_rep.ground_truth_preserved >= 2);
        assert!(at_rep.format_text().contains("ground-truth-mutated"));
        assert!(at_rep.to_json().contains("\"passed\":false"));

        let ind_missing =
            check_oracle_independence(&root.join("nope1"), &root.join("nope2"), 0.75, 5);
        assert!(ind_missing.format_text().contains("red:"));
        assert!(ind_missing.to_json().contains("\"passed\":false"));

        write_rel(&root, "o.py", "def check():\n    assert 1 == 1\n");
        let vo_ok = verify_oracle(
            &root.join("o.py"),
            &[
                String::from("python3"),
                String::from("-B"),
                String::from("-c"),
                String::from("import o; o.check()"),
            ],
            &root,
        );
        assert!(vo_ok.passed, "{}", vo_ok.detail);
        assert!(vo_ok.format_text().contains("green"));
        assert!(vo_ok.to_json().contains("\"passed\":true"));
        let vo_green = verify_oracle(&root.join("o.py"), &[String::from("true")], &root);
        assert!(!vo_green.passed);
        let vo_fail = verify_oracle(&root.join("o.py"), &[String::from("false")], &root);
        assert!(!vo_fail.passed);
        assert!(!verify_oracle(&root.join("missing.py"), &[String::from("true")], &root).passed);
        write_rel(&root, "nomut.py", "x = 1\n");
        assert!(!verify_oracle(&root.join("nomut.py"), &[String::from("true")], &root).passed);

        assert!(!is_assertion_line(""));
        assert!(!is_assertion_line("# assert 1"));
        assert!(!is_assertion_line("import assert_lib"));
        let _ = fs::remove_file(root.join("tests/test_dir.py"));
        let tt = detect_test_tamper(&root, Some("HEAD"), None);
        assert!(tt.findings.iter().any(|f| f.deleted_file));
        assert!(tt.format_text().contains("(deleted test file)"));
        assert!(tt.to_json().contains("\"deleted_file\":true"));

        assert_eq!(
            holdout_lock(
                &root,
                &HoldoutLockOptions {
                    slug: String::new(),
                    paths: vec![],
                    prove_red_cmd: None,
                    expect: None,
                    verdict_path: None
                }
            )
            .exit_code,
            1
        );
        assert_eq!(
            holdout_lock(
                &root,
                &HoldoutLockOptions {
                    slug: String::from("s"),
                    paths: vec![String::from("/etc/passwd")],
                    prove_red_cmd: None,
                    expect: None,
                    verdict_path: None
                }
            )
            .exit_code,
            1
        );
        assert_eq!(
            holdout_lock(
                &root,
                &HoldoutLockOptions {
                    slug: String::from("s"),
                    paths: vec![String::from("missing.py")],
                    prove_red_cmd: None,
                    expect: None,
                    verdict_path: None
                }
            )
            .exit_code,
            1
        );
        assert_eq!(
            holdout_lock(
                &root,
                &HoldoutLockOptions {
                    slug: String::from("s"),
                    paths: vec![],
                    prove_red_cmd: None,
                    expect: None,
                    verdict_path: None
                }
            )
            .exit_code,
            1
        );
        assert_eq!(holdout_verify(&root, None).exit_code, 1);
        assert_eq!(holdout_unlock(&root, "s", None).exit_code, 1);

        write_rel(&root, "tests/h.py", "assert 1 == 2\n");
        write_rel(&root, "docs/features/s/verdict.json", "{}");
        assert_eq!(
            holdout_lock(
                &root,
                &HoldoutLockOptions {
                    slug: String::from("s"),
                    paths: vec![String::from("tests/h.py")],
                    prove_red_cmd: Some(vec![String::from("true")]),
                    expect: None,
                    verdict_path: None,
                }
            )
            .exit_code,
            1
        );
        assert_eq!(
            holdout_lock(
                &root,
                &HoldoutLockOptions {
                    slug: String::from("s"),
                    paths: vec![String::from("tests/h.py")],
                    prove_red_cmd: Some(vec![String::from("sh -c 'echo nope && exit 1'")]),
                    expect: Some(String::from("wanted")),
                    verdict_path: None,
                }
            )
            .exit_code,
            1
        );
        assert_eq!(
            holdout_lock(
                &root,
                &HoldoutLockOptions {
                    slug: String::from("s"),
                    paths: vec![String::from("tests/h.py")],
                    prove_red_cmd: None,
                    expect: None,
                    verdict_path: Some(String::from("docs/features/s/verdict.json")),
                }
            )
            .exit_code,
            0
        );
        assert_eq!(holdout_verify(&root, Some("wrong")).exit_code, 1);
        let _ = fs::remove_file(root.join("tests/h.py"));
        assert_eq!(holdout_verify(&root, Some("s")).exit_code, 1);
        assert_eq!(holdout_status(&root).exit_code, 1);
        assert_eq!(holdout_unlock(&root, "wrong", None).exit_code, 1);
        assert_eq!(holdout_unlock(&root, "s", Some("nope.md")).exit_code, 1);
        write_rel(&root, "dispute.md", "# dispute\n");
        assert_eq!(holdout_unlock(&root, "s", Some("dispute.md")).exit_code, 0);
        assert_eq!(holdout_status(&root).exit_code, 0);
        write_rel(&root, HOLDOUT_LOCK_REL, "not-json");
        assert_eq!(holdout_status(&root).exit_code, 1);

        write_rel(&root, "ticket.md", "# Ticket\n");
        write_rel(&root, "GLOSSARY.md", "# Glossary\n");
        write_rel(&root, "docs/adr/0001.md", "# ADR\n");
        write_rel(&root, "iface.d.ts", "export type X = number;\n");
        write_rel(&root, "mod.rs", "pub fn exported() {}\nfn private() {}\n");
        write_rel(&root, ".scratch/draft.rs", "pub fn nope() {}\n");
        assert_eq!(
            holdout_context(&root, "missing.md", None, None, &[]).exit_code,
            1
        );
        assert_eq!(
            holdout_context(&root, "ticket.md", Some("missing.md"), None, &[]).exit_code,
            1
        );
        assert_eq!(
            holdout_context(
                &root,
                "ticket.md",
                None,
                None,
                &[String::from(".scratch/draft.rs")]
            )
            .exit_code,
            1
        );
        assert_eq!(
            holdout_context(
                &root,
                "ticket.md",
                None,
                None,
                &[String::from("missing.rs")]
            )
            .exit_code,
            1
        );
        let ctx_ok = holdout_context(
            &root,
            "ticket.md",
            Some("GLOSSARY.md"),
            Some("docs/adr"),
            &[String::from("iface.d.ts"), String::from("mod.rs")],
        );
        assert_eq!(ctx_ok.exit_code, 0);
        assert!(ctx_ok.text.contains("pub fn exported()"));

        let not_git = temp_dir("not-git");
        let u_nogit = audit_universe(&not_git);
        assert_eq!(u_nogit.exit_code, 2);
        assert!(u_nogit.format_text().contains("not a git repository"));
        assert!(u_nogit.to_json().contains("not a git repository"));
        let _ = fs::remove_dir_all(&not_git);

        write_rel(
            &root,
            "guards/manifest.toml",
            "[universe]\npaths = [\"mod.rs\"]\n[[universe.group]]\nname = \"g1\"\npaths = [\"o.py\"]\n[[universe.excluded]]\npath = \"nomut.py\"\nreason = \"fixture\"\n[[universe.exclude_paths]]\npath = \"*\"\nreason = \"too broad\"\n[[universe.exclude_paths]]\npath = \"x.py\"\nreason = \"\"\n",
        );
        write_rel(
            &root,
            BINDING_REL,
            "## Architecture\n| Part | Paths |\n| --- | --- |\n| core | `src/**` |\n## Test paths\n- Tests: `tests/**`\n",
        );
        write_rel(
            &root,
            "ratchet.toml",
            "[[architecture.part]]\nname = \"p\"\npaths = [\"p/**\"]\n[coverage.c]\npaths = [\"c/**\"]\n",
        );
        let u_rep = audit_universe(&root);
        assert!(!u_rep.ok);
        assert!(u_rep.format_text().contains("config error"));
        assert!(u_rep.to_json().contains("\"ok\":false"));

        write_rel(
            &root,
            "docs/adr/0002-tw.md",
            "---\nstatus: accepted\ntripwires:\n  - kind: telemetry\n    metric: gate_p95_seconds\n    gate: test\n    op: \">=\"\n    threshold: 5.0\n    window_runs: 2\n  - kind: telemetry\n    metric: flake_rate\n    op: \">\"\n    threshold: 0.1\n  - kind: telemetry\n    metric: guard_denial_rate\n    op: \">\"\n    threshold: 0.1\n  - kind: telemetry\n    metric: custom_m\n    op: \"<\"\n    threshold: 10\n  - kind: telemetry\n    metric: missing_m\n    op: \"<=\"\n    threshold: 1\n  - kind: command\n    command: [\"sh\", \"-c\", \"exit 0\"]\n    expect_exit: 0\n  - kind: command\n    command: [\"sh\", \"-c\", \"exit 1\"]\n    expect_exit: 0\n  - kind: bogus\n---\n# ADR\n",
        );
        write_rel(
            &root,
            "docs/adr/0003-old.md",
            "---\nstatus: superseded\ntripwire:\n  kind: bogus\n---\n",
        );
        write_rel(
            &root,
            TIMING_LOG_REL,
            "{\"key\":\"test\",\"seconds\":6.0,\"exit\":0,\"tree\":\"t1\"}\n{\"key\":\"test\",\"seconds\":7.0,\"exit\":1,\"tree\":\"t1\"}\n{\"key\":\"test\",\"seconds\":8.0,\"exit\":1,\"tree\":\"t2\"}\n",
        );
        write_rel(
            &root,
            TELEMETRY_LOG_REL,
            "{\"kind\":\"guard\",\"decision\":\"deny\"}\n{\"metric\":\"custom_m\",\"value\":5}\n",
        );
        let ev_skip = evaluate_adr_tripwires(&root, false);
        assert!(render_tripwire_evaluations_text(&ev_skip).contains("[skipped]"));
        let ev_run = evaluate_adr_tripwires(&root, true);
        assert!(render_tripwire_evaluations_text(&ev_run).contains("[refuted]"));
        assert_ne!(ev_run[0].to_json_value().to_json(), "");
        let lb = check_loop_breaker(&root, Some("test"));
        assert_eq!(lb.len(), 1);
        assert!(render_loop_breaker_text(&lb).contains("loop-breaker: stop"));
        assert!(render_loop_breaker_text(&[]).contains("loop-breaker: green"));
        assert_ne!(lb[0].to_json_value().to_json(), "");

        assert_eq!(
            parse_load_target("POST http://127.0.0.1:80/x 201 {\"a\":1}")
                .map(|t| (t.method, t.expected_status)),
            Ok((String::from("POST"), Some(201)))
        );
        assert!(parse_load_target("ftp://x").is_err());
        assert!(parse_load_target("http://x bad").is_err());
        let bad_smoke = run_load_smoke(&LoadSmokeOptions {
            targets: vec![LoadTarget {
                method: String::from("GET"),
                url: String::from("https://127.0.0.1:1/"),
                expected_status: None,
                body: None,
            }],
            concurrency: 1,
            requests: Some(1),
            seconds: 0.1,
            min_requests: 1,
            timeout_secs: 0.1,
            until_stopped: None,
        });
        assert!(!bad_smoke.ok);
        assert!(bad_smoke.format_text().contains("load-smoke: red:"));
        assert!(bad_smoke.to_json().contains("\"ok\":false"));

        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_srv = std::sync::Arc::clone(&stop);
        let srv = thread::spawn(move || {
            for mut s in listener.incoming().flatten() {
                if stop_srv.load(Ordering::Relaxed) {
                    break;
                }
                let mut b = [0u8; 256];
                let _ = s.read(&mut b);
                let _ = s.write_all(
                    b"HTTP/1.1 201 Created\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                );
            }
        });
        let target = LoadTarget {
            method: String::from("POST"),
            url: format!("http://{addr}/x"),
            expected_status: Some(201),
            body: Some(b"hi".to_vec()),
        };
        let ok_smoke = run_load_smoke(&LoadSmokeOptions {
            targets: vec![target],
            concurrency: 1,
            requests: None,
            seconds: 0.02,
            min_requests: 1,
            timeout_secs: 1.0,
            until_stopped: None,
        });
        stop.store(true, Ordering::Relaxed);
        let _ = std::net::TcpStream::connect(addr);
        let _ = srv.join();
        assert!(ok_smoke.ok);
        assert!(ok_smoke.format_text().contains("load-smoke: green"));

        assert!(same_url_place(
            "http://127.0.0.1:8080",
            "http://127.0.0.1:8080/"
        ));
        assert!(same_url_place(
            "https://127.0.0.1:8443/api?k=1",
            "https://127.0.0.1:8443/api?k=1"
        ));
        assert!(!same_url_place(
            "http://127.0.0.1:8080/health",
            "http://127.0.0.1:8080/api"
        ));
        let ready_t = parse_load_target("http://127.0.0.1:8080/health").ok();
        let api_t = parse_load_target("http://127.0.0.1:8080/api").ok();
        assert!(resolve_load_smoke_targets(Vec::new(), None, false).is_err());
        assert!(resolve_load_smoke_targets(Vec::new(), None, true).is_err());
        assert!(
            resolve_load_smoke_targets(Vec::new(), ready_t.as_ref(), true)
                .is_ok_and(|(ts, note)| ts.len() == 1 && note.is_some())
        );
        assert!(
            resolve_load_smoke_targets(
                ready_t.clone().into_iter().collect(),
                ready_t.as_ref(),
                false
            )
            .is_err_and(|(is_usage, msg)| !is_usage && msg.contains("--health-only"))
        );
        assert!(
            resolve_load_smoke_targets(api_t.into_iter().collect(), ready_t.as_ref(), false)
                .is_ok_and(|(ts, note)| ts.len() == 1 && note.is_none())
        );

        let fuzz_lister = run_parser_fuzz(
            &root,
            &ParserFuzzOptions {
                mode: ParserFuzzMode::Lister,
                timeout_secs: 2.0,
                extension: String::from(".txt"),
                command: vec![
                    String::from("sh"),
                    String::from("-c"),
                    String::from("echo 'f\t1\tcomment\tnotpresent'"),
                    String::from("{file}"),
                ],
            },
        );
        assert!(!fuzz_lister.ok);
        assert!(fuzz_lister.format_text().contains("parser-fuzz: red:"));
        assert!(fuzz_lister.to_json().contains("\"ok\":false"));
        assert_ne!(
            validate_lister_output("c", b"a\n", b"f\tbad\tcomment\ta\n"),
            Vec::<String>::new()
        );
        assert_ne!(
            validate_lister_output("c", b"a\n", b"f\t99\tcomment\ta\n"),
            Vec::<String>::new()
        );
        assert_eq!(
            validate_lister_output("c", b"alpha\n", b"f\t1\tdoc\talpha\n"),
            Vec::<String>::new()
        );
        let fuzz_nondet = run_parser_fuzz(
            &root,
            &ParserFuzzOptions {
                mode: ParserFuzzMode::Parser,
                timeout_secs: 2.0,
                extension: String::from(".txt"),
                command: vec![
                    String::from("sh"),
                    String::from("-c"),
                    String::from("date +%N"),
                ],
            },
        );
        assert!(!fuzz_nondet.ok);
        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn remaining_edge_cases_for_full_coverage() -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_dir("rem-cov");
        assert_eq!(decode_xml_entities("&unknown;&amp;"), "&unknown;&");
        assert!(parse_xml_events("<a k = \"v\" />").is_ok());
        assert!(parse_xml_events("<a k=\"unterminated>").is_err());
        assert_eq!(path_to_posix(Path::new("../a/b")), "../a/b");
        assert_eq!(lexical_normalize(Path::new("./a/../b")), PathBuf::from("b"));
        let ghost = Path::new("/nonexistent/ratchet/cov/path");
        assert_eq!(canon_or_keep(ghost), ghost);
        write_rel(&root, "blocker", "x");
        assert!(!safe_atomic_write(&root.join("blocker/child.txt"), "x"));
        let mut walked = Vec::new();
        walk_files_recursive(&root.join("nope"), &mut walked);
        assert_eq!(walked.len(), 0);
        assert!(is_valid_iso_date("2026-01-31"));
        assert!(
            run_process_with_timeout(
                &[String::from("__ratchet_no_such_bin__")],
                &root,
                None,
                Duration::from_secs(1),
                &[],
            )
            .is_err()
        );

        let canon_root = canon_or_keep(&root);
        let abs_ghost = canon_root.join("missing_file.rs");
        assert_eq!(
            relative_coverage_path(&abs_ghost.to_string_lossy(), &[], &root),
            "missing_file.rs"
        );
        assert_eq!(
            relative_coverage_path("sub\\ghost.rs", &[], &root),
            "sub/ghost.rs"
        );
        let mut tallies = BTreeMap::new();
        assert_eq!(
            parse_cobertura_xml(
                "<coverage><classes><class filename=\"sub/ghost.rs\"><lines><line number=\"1\" hits=\"1\"/></lines></class></classes></coverage>",
                &root,
                &mut tallies
            ),
            Ok(1)
        );
        assert_eq!(
            parse_lcov(
                "DA:1,1\nBRDA:1,0,0,1\nSF:sub/ghost.rs\nDA:bad\nBRDA:bad\nend_of_record\n",
                &root,
                &mut tallies
            ),
            Ok(1)
        );
        let dummy_group = CoverageGroup {
            key: String::from("missing.group"),
            paths: vec![],
            line: Some(0.0),
            branch: None,
            absolute: false,
        };
        let mut dummy_tally = FileTally::default();
        dummy_tally.record_line("1", true);
        dummy_tally.sync();
        assert_eq!(
            raise_group_threshold_in_text("other = 1\n", &dummy_group, &dummy_tally),
            "other = 1\n"
        );
        write_rel(
            &root,
            THRESHOLDS_REL,
            "[core.coverage.all]\npaths = [\"src/**\"]\nline = 10.0\n",
        );
        assert!(
            !evaluate_coverage_groups(
                &root,
                &CoverageOptions {
                    reports: vec![root.join("no_report.lcov")],
                    write_back: false,
                    check_unrecorded: false,
                    only: vec![String::from("src/**")],
                    ignore: vec![],
                }
            )
            .ok
        );

        assert!(parse_shard_spec("a/2").is_err());
        assert!(parse_shard_spec("1/b").is_err());
        assert!(parse_range_suffix(":1-2").is_none());
        let norm_items = normalize_mutation_items(
            &[
                String::from("src/a.rs"),
                String::from("src/a.rs:1-2"),
                String::from("src/b.rs:1-2"),
            ],
            &[],
            &[],
        );
        assert_eq!(norm_items, vec!["src/a.rs", "src/b.rs:1-2"]);
        write_rel(&root, "src/c.rs", "a\nb\nc\n");
        let weights = BTreeMap::from([(String::from("src/a.rs"), 5.0)]);
        assert!((mutation_item_cost("src/a.rs:1-2", &weights, &root) - 5.0).abs() < f64::EPSILON);
        assert!((mutation_item_cost("src/c.rs", &weights, &root) - 3.0).abs() < f64::EPSILON);
        let tied = run_mutation_plan(
            &root,
            &MutationPlanOptions {
                items: vec![String::from("src/z.rs"), String::from("src/a.rs")],
                includes: vec![],
                excludes: vec![],
                shard_index: 1,
                shard_total: 1,
                weights: BTreeMap::from([
                    (String::from("src/a.rs"), 2.0),
                    (String::from("src/z.rs"), 2.0),
                ]),
                balance: true,
                format: MutationPlanFormat::Csv,
                ..MutationPlanOptions::default()
            },
        );
        assert_eq!(tied.trim(), "src/a.rs,src/z.rs");

        let (_, reg_empty_probs) = parse_mutation_register("");
        assert_eq!(reg_empty_probs.len(), 0);
        let (_, reg_bad_probs) = parse_mutation_register(
            "[[survivor]]\nidentity = \"x\"\nfunction_hash = \"bad\"\nreason = \"short\"\ndate = \"nope\"\n",
        );
        assert_eq!(reg_bad_probs.len(), 1);
        assert!(!opens_unit("  indented"));
        assert!(parse_pos_pair(Some(&JsonValue::Array(vec![JsonValue::I64(1)]))).is_none());
        let (pm, _) = parse_neutral_mutants(
            "\n{\"file\":\"src/c.rs\",\"mutator\":\"Op\",\"replacement\":\"x\",\"start\":[1,1],\"status\":\"killed\",\"killed_by\":\"tests/bb/t.py\"}\n",
            &root,
        );
        assert_eq!(pm.len(), 1);
        assert_eq!(changed_mutation_scope(&root, None, false).len(), 0);
        assert_eq!(changed_mutation_scope(&root, None, true).len(), 0);
        fs::create_dir_all(root.join("dir_reg"))?;
        let mut_dir_err = evaluate_mutation_survivors(
            &root,
            &MutationSurvivorsOptions {
                tool: None,
                mutants_path: None,
                mutants_stdin: None,
                register_path: Some(root.join("dir_reg")),
                only: vec![],
                black_box_prefixes: vec![],
                min_black_box_kill_rate: None,
            },
        );
        assert!(!mut_dir_err.ok);
        let mut_miss_reg = evaluate_mutation_survivors(
            &root,
            &MutationSurvivorsOptions {
                tool: None,
                mutants_path: None,
                mutants_stdin: None,
                register_path: Some(root.join("nope_reg.toml")),
                only: vec![],
                black_box_prefixes: vec![],
                min_black_box_kill_rate: None,
            },
        );
        assert!(!mut_miss_reg.ok);
        write_rel(&root, "good_reg.toml", "");
        write_rel(
            &root,
            "mutants.jsonl",
            "{\"file\":\"src/c.rs\",\"mutator\":\"Op\",\"replacement\":\"x\",\"start\":[1,1],\"status\":\"killed\",\"killed_by\":[\"tests/bb/t.py\"]}\n",
        );
        let mut_bb = evaluate_mutation_survivors(
            &root,
            &MutationSurvivorsOptions {
                tool: None,
                mutants_path: Some(root.join("mutants.jsonl")),
                mutants_stdin: None,
                register_path: Some(root.join("good_reg.toml")),
                only: vec![],
                black_box_prefixes: vec![String::from("tests/bb")],
                min_black_box_kill_rate: Some(0.5),
            },
        );
        assert!(mut_bb.ok);
        assert_eq!(mut_bb.split.black_box_killed, 1);
        let mut_none = evaluate_mutation_survivors(
            &root,
            &MutationSurvivorsOptions {
                tool: None,
                mutants_path: None,
                mutants_stdin: None,
                register_path: Some(root.join("good_reg.toml")),
                only: vec![],
                black_box_prefixes: vec![],
                min_black_box_kill_rate: None,
            },
        );
        assert!(mut_none.ok);

        write_rel(&root, "bad.xml", "<broken");
        assert!(count_tests_in_report(&root.join("bad.xml")).is_err());
        write_rel(&root, "bad.json", "{broken");
        assert!(count_tests_in_report(&root.join("bad.json")).is_err());
        write_rel(&root, "vitest_total.json", r#"{"numTotalTests":7}"#);
        assert_eq!(
            count_tests_in_report(&root.join("vitest_total.json")),
            Ok(7)
        );
        write_rel(&root, THRESHOLDS_REL, "[tests]\nother = 1\n");
        write_test_floor(&root, 9);
        assert!(fs::read_to_string(root.join(THRESHOLDS_REL))?.contains("count = 9"));
        write_rel(&root, THRESHOLDS_REL, "");
        write_test_floor(&root, 4);
        assert!(fs::read_to_string(root.join(THRESHOLDS_REL))?.contains("count = 4"));

        write_rel(
            &root,
            "skip.xml",
            "<testsuite><testcase name=\"t1\"><skipped message=\"ticket-1\"/></testcase><testcase name=\"t2\"><skipped message=\"other\"/></testcase><testcase name=\"t3\"><failure message=\"boom\"/></testcase></testsuite>",
        );
        let js_opts = JunitSliceOptions {
            report: root.join("skip.xml"),
            matches: vec![],
            allow_skipped: false,
            check_skipped: true,
            allow_skipped_prefixes: vec![],
            allow_skipped_reasons: vec![String::from("ticket-1")],
        };
        let js_rep = evaluate_junit_slice(&js_opts);
        assert!(!js_rep.ok);
        assert!(
            js_rep
                .format_text(&js_opts.report, &js_opts)
                .contains("SKIPPED")
        );
        let mut js_err_rep = js_rep;
        js_err_rep.error = Some(String::from("io fail"));
        assert!(js_err_rep.to_json().contains("io fail"));

        assert!(scan_error_envelope("Traceback (most recent call last):").contains(&"stack-trace"));
        assert!(scan_error_envelope("File \"a.py\", line 12").contains(&"stack-trace"));
        assert!(scan_error_envelope("at /home/alice/app.py").contains(&"internal-path"));
        assert!(
            scan_error_envelope("Authorization: Bearer abcdef123456")
                .contains(&"credential-pattern")
        );
        assert!(
            scan_error_envelope("mysecret=12345678 secret=12345678")
                .contains(&"credential-pattern")
        );
        write_rel(&root, "leak.txt", "panic: boom /home/alice/x");
        assert_eq!(check_error_envelopes(&[root.join("leak.txt")]).1.len(), 1);

        write_rel(&root, "bad_wire.json", "{nope");
        assert!(load_json_object(&root.join("bad_wire.json"), "x").is_err());
        write_rel(
            &root,
            "bad_base_ver.json",
            r#"{"version":"nope","fields":{"a":"string"}}"#,
        );
        write_rel(
            &root,
            "good_ver.json",
            r#"{"version":"1.0.0","fields":{"a":"string"}}"#,
        );
        write_rel(
            &root,
            "bad_field_ok_ver.json",
            r#"{"version":"1.0.0","fields":{"a":1}}"#,
        );
        assert_ne!(
            check_wire_compat(
                &root.join("bad_base_ver.json"),
                &root.join("good_ver.json"),
                &WireCompatOptions::default()
            ),
            Vec::<String>::new()
        );
        assert_ne!(
            check_wire_compat(
                &root.join("good_ver.json"),
                &root.join("bad_field_ok_ver.json"),
                &WireCompatOptions::default()
            ),
            Vec::<String>::new()
        );
        assert_eq!(
            check_wire_compat(
                &root.join("good_ver.json"),
                &root.join("good_ver.json"),
                &WireCompatOptions::default()
            ),
            Vec::<String>::new()
        );
        assert_ne!(
            check_wire_compat(
                &root.join("good_ver.json"),
                &root.join("good_ver.json"),
                &WireCompatOptions {
                    reader_cmd: Some(String::from("sh -c 'echo err >&2; exit 1'")),
                    ..WireCompatOptions::default()
                }
            ),
            Vec::<String>::new()
        );
        assert_ne!(
            check_wire_compat(
                &root.join("good_ver.json"),
                &root.join("good_ver.json"),
                &WireCompatOptions {
                    reader_cmd: Some(String::from("__ratchet_no_such_bin__")),
                    ..WireCompatOptions::default()
                }
            ),
            Vec::<String>::new()
        );

        let schemes = vec![String::from("http"), String::from("https")];
        assert!(ssrf_target_problem("http://0x7f000001/", &schemes).is_some());
        assert!(ssrf_target_problem("ftp://example.com/", &schemes).is_some());
        assert_eq!(
            check_ssrf_targets(&[String::from("http://127.0.0.1/")], &schemes)
                .1
                .len(),
            1
        );
        write_rel(&root, "dist/big.js", "0123456789");
        write_rel(
            &root,
            "ok_bud.toml",
            "total_max_bytes = 50\n[budgets]\n\"dist/*.js\" = 20\n",
        );
        assert_eq!(
            load_bundle_budget_config(&root.join("ok_bud.toml")).1,
            Some(50)
        );
        assert_eq!(
            check_bundle_budget(&root, &[(String::from("dist/*.js"), 5)], None)
                .1
                .len(),
            1
        );

        let ind_red = IndependenceResult {
            oracle: String::from("o.py"),
            impl_path: String::from("i.py"),
            passed: false,
            similarity: 0.9,
            max_similarity: 0.5,
            mode: String::from("tokens"),
            error: None,
        };
        assert!(ind_red.format_text().contains("oracle duplicates"));
        let py_extra = "\
@pytest.mark.skip(reason='PROJ-1')
def test_skip_ok():
    assert 1 == 2

def test_self_var():
    x = 1
    assert x == x
    self.assertEqual(f('a,b', [1, 2]), f('a,b', [1, 2]))
";
        let py_f = check_python_tautologies("t.py", py_extra, &[String::from("PROJ-1")]);
        assert!(py_f.iter().any(|f| f.detail == "self-comparison assertion"));
        assert!(
            py_f.iter()
                .any(|f| f.detail == "self-comparison in assertEqual()")
        );
        assert_eq!(extract_brace_body_from("{ \"a\\\"b\" ", 0), " \"a\\\"b\" ");
        write_rel(
            &root,
            "tests/brace.rs",
            "#[test]\nfn t() {\n    let s = \"a\\\"b\";\n    assert_eq!(s, s);\n}\n",
        );
        fs::create_dir_all(root.join("tests/unreadable.rs"))?;
        let outside = temp_dir("outside-at");
        write_rel(
            &outside,
            "out.rs",
            "#[test]\nfn t() { assert_eq!(x, x); }\n",
        );
        let at_brace = check_anti_tautology_paths(
            &[
                root.join("tests"),
                root.join("tests/missing.rs"),
                outside.join("out.rs"),
            ],
            Some(&root),
            &[],
            None,
        );
        assert!(!at_brace.passed);
        write_rel(&root, "empty_a.py", "");
        write_rel(&root, "short_a.py", "x = \"hi\\\"there\"");
        let ind_empty =
            check_oracle_independence(&root.join("empty_a.py"), &root.join("short_a.py"), 0.5, 5);
        assert!(ind_empty.passed);
        write_rel(&outside, "ext_o.py", "def f():\n    return 1 == 1\n");
        let vo_ext = verify_oracle(
            &outside.join("ext_o.py"),
            &[
                String::from("sh"),
                String::from("-c"),
                String::from("grep -q '==' ext_o.py"),
            ],
            &root,
        );
        assert!(vo_ext.passed);
        let _ = fs::remove_dir_all(&outside);

        let tt_nogit = detect_test_tamper(&root, None, None);
        assert!(tt_nogit.base.is_none());
        assert!(tt_nogit.format_text().contains("test-tamper: none"));

        assert_eq!(holdout_status(&root).exit_code, 0);
        write_rel(&root, "h.py", "assert True\n");
        assert_eq!(
            holdout_lock(
                &root,
                &HoldoutLockOptions {
                    slug: String::from("s1"),
                    paths: vec![String::from("h.py")],
                    prove_red_cmd: Some(vec![String::from("__ratchet_no_such_bin__")]),
                    expect: None,
                    verdict_path: None,
                }
            )
            .exit_code,
            1
        );
        write_rel(&root, "docs/features/s1/verdict.json", "[]");
        assert_eq!(
            holdout_lock(
                &root,
                &HoldoutLockOptions {
                    slug: String::from("s1"),
                    paths: vec![String::from("h.py")],
                    prove_red_cmd: None,
                    expect: None,
                    verdict_path: None,
                }
            )
            .exit_code,
            0
        );
        assert_eq!(
            holdout_lock(
                &root,
                &HoldoutLockOptions {
                    slug: String::from("s1"),
                    paths: vec![String::from("h.py")],
                    prove_red_cmd: None,
                    expect: None,
                    verdict_path: None,
                }
            )
            .exit_code,
            0
        );
        let _ = fs::remove_file(root.join("h.py"));
        assert_eq!(holdout_verify(&root, None).exit_code, 1);
        assert_eq!(holdout_unlock(&root, "s1", None).exit_code, 0);
        assert_eq!(
            holdout_context(&root, "missing.md", None, None, &[]).exit_code,
            1
        );
        write_rel(&root, "ticket.md", "# T\n");
        assert_eq!(
            holdout_context(&root, "ticket.md", Some("nope.md"), None, &[]).exit_code,
            1
        );
        assert_eq!(
            holdout_context(&root, "ticket.md", None, None, &[String::from("nope.rs")]).exit_code,
            1
        );

        assert!(YamlVal::Num(1.0).as_str().is_none());
        assert!(YamlVal::Str(String::from("x")).as_f64().is_none());
        assert!(YamlVal::Str(String::from("x")).as_map().is_none());
        assert!(YamlVal::Str(String::from("x")).as_list().is_none());
        assert_eq!(parse_adr_frontmatter("---\nno closing").len(), 0);
        write_rel(
            &root,
            "docs/adr/0002-extra.md",
            "---\n# comment\n\ntripwire:\n  kind: command\n  timeout: 5\n  command:\n    - \"__ratchet_no_such_bin__\"\ntripwires:\n  - kind: telemetry\n    metric: gate_duration_seconds\n    gate: missing\n    op: \"<=\"\n    threshold: 5\n  - kind: telemetry\n    metric: gate_duration_seconds\n    gate: g1\n    op: \"<=\"\n    threshold: 5\n  - kind: telemetry\n    metric: \"\"\n  - kind: command\n    command: []\nempty_sec:\n---\n",
        );
        fs::create_dir_all(root.join("docs/adr/dir_skip.md"))?;
        write_rel(
            &root,
            TIMING_LOG_REL,
            "{\"kind\":\"meta\"}\n{\"key\":\"g1\",\"exit\":0,\"seconds\":2.0}\n",
        );
        let evs = evaluate_adr_tripwires(&root, true);
        assert!(evs.iter().any(|e| e.status == "error"));
        assert!(evs.iter().any(|e| e.status == "no_data"));
        assert!(evs.iter().any(|e| e.status == "tripped"));
        let non_map = eval_tripwire_entry(
            "a.md",
            &YamlVal::Str(String::from("bad")),
            &[],
            &root,
            false,
        );
        assert_eq!(non_map.status, "error");
        assert_eq!(check_loop_breaker(&root, None).len(), 0);

        let bad_host = run_load_smoke(&LoadSmokeOptions {
            targets: vec![LoadTarget {
                method: String::from("GET"),
                url: String::from("http://nonexistent.invalid:80/"),
                expected_status: Some(200),
                body: None,
            }],
            concurrency: 1,
            requests: Some(1),
            seconds: 0.1,
            min_requests: 1,
            timeout_secs: 0.2,
            until_stopped: None,
        });
        assert!(!bad_host.ok);
        let closed_l = TcpListener::bind("127.0.0.1:0")?;
        let closed_addr = closed_l.local_addr()?;
        drop(closed_l);
        let conn_ref = run_load_smoke(&LoadSmokeOptions {
            targets: vec![LoadTarget {
                method: String::from("GET"),
                url: format!("http://{closed_addr}/"),
                expected_status: Some(200),
                body: None,
            }],
            concurrency: 1,
            requests: Some(1),
            seconds: 0.1,
            min_requests: 1,
            timeout_secs: 0.2,
            until_stopped: None,
        });
        assert!(!conn_ref.ok);

        let err_l = TcpListener::bind("127.0.0.1:0")?;
        let err_addr = err_l.local_addr()?;
        let err_srv = thread::spawn(move || {
            for (idx, mut s) in err_l.incoming().take(2).flatten().enumerate() {
                let mut b = [0u8; 256];
                let _ = s.read(&mut b);
                if idx == 0 {
                    let _ = s.write_all(b"GARBAGE\r\n");
                } else {
                    let _ = s.write_all(b"HTTP/1.1 500 Err\r\nContent-Length: 0\r\n\r\n");
                }
            }
        });
        let bad_resp = run_load_smoke(&LoadSmokeOptions {
            targets: vec![LoadTarget {
                method: String::from("GET"),
                url: format!("http://{err_addr}/"),
                expected_status: Some(200),
                body: None,
            }],
            concurrency: 1,
            requests: Some(2),
            seconds: 1.0,
            min_requests: 1,
            timeout_secs: 1.0,
            until_stopped: None,
        });
        let _ = err_srv.join();
        assert!(!bad_resp.ok);

        assert_ne!(
            validate_lister_output("c", b"a\n", b"bad\trow\n"),
            Vec::<String>::new()
        );
        assert!(
            !run_parser_fuzz(
                &root,
                &ParserFuzzOptions {
                    mode: ParserFuzzMode::Parser,
                    timeout_secs: 0.02,
                    extension: String::from(".txt"),
                    command: vec![
                        String::from("sh"),
                        String::from("-c"),
                        String::from("exec sleep 1"),
                        String::from("_"),
                        String::from("{file}"),
                    ],
                }
            )
            .ok
        );
        assert!(
            !run_parser_fuzz(
                &root,
                &ParserFuzzOptions {
                    mode: ParserFuzzMode::Parser,
                    timeout_secs: 1.0,
                    extension: String::from(".txt"),
                    command: vec![String::from("__ratchet_no_such_bin__")],
                }
            )
            .ok
        );

        init_git(&root);
        write_rel(&root, "src/p.rs", "pub fn p() {}\n");
        write_rel(&root, "src/ex.rs", "pub fn ex() {}\n");
        write_rel(
            &root,
            "tests/test_x.py",
            "def test_x():\n    assert 1 == 1\n    assert 2 == 2\n",
        );
        write_rel(
            &root,
            FLAGS_REL,
            "| Flag | Owner |\n| --- | --- |\n| `f1` | a |\n",
        );
        write_rel(&root, "docs/adr/0009-ret.md", "# ADR\nKeep line\n");
        write_rel(
            &root,
            BINDING_REL,
            "## Test paths\n- Tests: `tests/**`\n\n## Invariant\n| Sources | Tests | Reason |\n| --- | --- | --- |\n| `other/**` | `tests/test_x.py` | r |\n",
        );
        git_run(
            &root,
            &[
                "add",
                "src/p.rs",
                "src/ex.rs",
                "tests/test_x.py",
                FLAGS_REL,
                "docs/adr/0009-ret.md",
                BINDING_REL,
            ],
        );
        git_run(&root, &["commit", "-m", "init"]);
        write_rel(&root, "src/p.rs", "pub fn p() { let _ = 1; }\n");
        let _ = fs::remove_file(root.join("src/p.rs"));
        let _ = changed_mutation_scope(&root, Some("HEAD"), true);
        write_rel(&root, "src/p.rs", "pub fn p() { let _ = 2; }\n");
        let _ = run_changed_tests(
            &root,
            &ChangedTestsOptions {
                base: Some(String::from("HEAD")),
                ..ChangedTestsOptions::default()
            },
        );
        write_rel(
            &root,
            "docs/adr/0009-ret.md",
            "# ADR\nKeep line\n- Retires: old api\n",
        );
        assert!(find_retirement_authority(&root, "HEAD").is_some());
        write_rel(
            &root,
            "tests/test_x.py",
            "def test_x():\n    assert 1 == 1\n",
        );
        assert_eq!(
            run_test_stability(
                &root,
                &TestStabilityOptions {
                    runs: 1,
                    seeds: vec![1],
                    base: Some(String::from("HEAD")),
                    changed: true,
                    suites: vec![],
                    command: vec![String::from("true")],
                }
            )
            .exit_code,
            0
        );
        git_run(&root, &["add", "tests/test_x.py"]);
        git_run(&root, &["commit", "-m", "drop assert"]);
        let tt_del = detect_test_tamper(&root, Some("HEAD~1"), Some("HEAD"));
        assert_eq!(tt_del.findings.len(), 1);
        assert!(tt_del.format_text().contains("tests/test_x.py:"));

        write_rel(&root, "guards/manifest.toml", "bad = [");
        write_rel(&root, THRESHOLDS_REL, "bad = [");
        write_rel(&root, "ratchet.toml", "bad = [");
        assert!(!audit_universe(&root).ok);
        write_rel(
            &root,
            "guards/manifest.toml",
            "[universe]\nexcluded = \"bad\"\n[[universe.group]]\npaths = [\"none/**\"]\n[[universe.exclude_paths]]\npattern = \"src/ex.rs\"\nreason = \"gen\"\n",
        );
        write_rel(&root, THRESHOLDS_REL, "");
        write_rel(
            &root,
            "ratchet.toml",
            "[[architecture.part]]\npath = \"src/p.rs\"\n[coverage.empty]\npaths = 123\n",
        );
        let uni = audit_universe(&root);
        assert_ne!(uni.excluded.len(), 0);

        assert_eq!(decode_xml_entities("a & b"), "a & b");
        assert!(parse_xml_attrs("k=\"v\" ").is_ok());
        assert!(parse_xml_attrs("k=\"unterminated").is_err());
        assert_eq!(
            relative_coverage_path("/other/outside/x.rs", &[], &root),
            "/other/outside/x.rs"
        );
        let mut t2 = BTreeMap::new();
        assert_eq!(
            parse_cobertura_xml(
                "<coverage><line number=\"1\" hits=\"1\"/></coverage>",
                &root,
                &mut t2
            ),
            Ok(0)
        );
        write_rel(
            &root,
            THRESHOLDS_REL,
            "[core.coverage.all]\npaths = [\"src/p.rs\"]\nline = 10.0\nbranch = 10.0\n",
        );
        fs::write(root.join("bad_utf8.lcov"), [0xff, 0xfe])?;
        assert!(
            !evaluate_coverage_groups(
                &root,
                &CoverageOptions {
                    reports: vec![root.join("bad_utf8.lcov")],
                    write_back: false,
                    check_unrecorded: false,
                    only: vec![],
                    ignore: vec![],
                }
            )
            .ok
        );
        write_rel(&root, "ok_cov.lcov", "SF:src/p.rs\nDA:1,1\nend_of_record\n");
        let cov_only_ok = evaluate_coverage_groups(
            &root,
            &CoverageOptions {
                reports: vec![root.join("ok_cov.lcov")],
                write_back: false,
                check_unrecorded: false,
                only: vec![String::from("src/p.rs")],
                ignore: vec![],
            },
        );
        assert!(cov_only_ok.ok);
        write_rel(&root, "empty_suite.xml", "<testsuite/>");
        let js_zero_opts = JunitSliceOptions {
            report: root.join("empty_suite.xml"),
            matches: vec![],
            allow_skipped: false,
            check_skipped: false,
            allow_skipped_prefixes: vec![],
            allow_skipped_reasons: vec![],
        };
        assert!(
            evaluate_junit_slice(&js_zero_opts)
                .format_text(&js_zero_opts.report, &js_zero_opts)
                .contains('*')
        );

        assert_eq!(
            scan_error_envelope(concat!(
                "panic:nospace File \"a.py\", line x foo/home/x bearer short bearer:x mybearer abcdef123456 ",
                "AKIA",
                "short ",
                "sk_live_",
                "123 my",
                "sk_live_",
                "abcdefgh1234 secret=short secret foo"
            )),
            Vec::<&str>::new()
        );
        assert!(scan_error_envelope("/home/alice/start.py").contains(&"internal-path"));
        write_rel(&root, "no_budgets.toml", "total_max_bytes = 10\n");
        assert_eq!(
            load_bundle_budget_config(&root.join("no_budgets.toml")).1,
            Some(10)
        );

        assert!(is_allowed_skip_reason("owner:alice", &[]));
        assert!(is_allowed_skip_reason(
            "custom_allow",
            &[String::from("custom_allow")]
        ));
        let py_ok_eq = "def test_ok_eq():\n    self.assertEqual(x, y)\n";
        assert_eq!(check_python_tautologies("ok.py", py_ok_eq, &[]).len(), 0);
        assert_eq!(
            extract_brace_body_from("{ if true { 1 } }", 0),
            " if true { 1 } "
        );
        fs::write(root.join("tests/bad_utf8.rs"), [0xff, 0xfe])?;
        let _ =
            check_anti_tautology_paths(&[root.join("tests/bad_utf8.rs")], Some(&root), &[], None);
        let ind_zero =
            check_oracle_independence(&root.join("empty_a.py"), &root.join("empty_a.py"), 0.5, 5);
        assert!(ind_zero.passed);

        assert_eq!(
            holdout_context(&root, "../escape.md", None, None, &[]).exit_code,
            1
        );
        assert_eq!(
            holdout_context(&root, "ticket.md", Some("../escape.md"), None, &[]).exit_code,
            1
        );
        assert_eq!(
            holdout_context(
                &root,
                "ticket.md",
                None,
                None,
                &[String::from("../escape.rs")]
            )
            .exit_code,
            1
        );

        write_rel(
            &root,
            BINDING_REL,
            "## Invariant\n| Sources | Tests | Reason |\n| --- | --- | --- |\n| `src/**` | `tests/missing_inv.py` | r |\n",
        );
        let _ = run_changed_tests(
            &root,
            &ChangedTestsOptions {
                base: Some(String::from("HEAD")),
                ..ChangedTestsOptions::default()
            },
        );
        fs::create_dir_all(root.join("docs/adr/0000-dir.md"))?;
        let _ = find_retirement_authority(&root, "HEAD");

        let bare_root = temp_dir("bare-uni-adr");
        assert_eq!(evaluate_adr_tripwires(&bare_root, false).len(), 0);
        init_git(&bare_root);
        write_rel(&bare_root, "src/u.rs", "pub fn u() {}\n");
        write_rel(
            &bare_root,
            "guards/manifest.toml",
            "[universe]\n[[universe.group]]\npaths = []\n",
        );
        git_run(&bare_root, &["add", "src/u.rs", "guards/manifest.toml"]);
        git_run(&bare_root, &["commit", "-m", "u"]);
        let _ = audit_universe(&bare_root);
        write_rel(
            &bare_root,
            "guards/manifest.toml",
            "[universe]\npaths = [\"src/**\"]\n",
        );
        write_rel(&bare_root, "ratchet.toml", "[architecture]\n");
        assert!(audit_universe(&bare_root).ok);
        write_rel(
            &bare_root,
            "docs/adr/0001-yaml.md",
            "---\nno_colon_top\ntripwires:\n  -\n    no_colon_inner\n    kind: telemetry\n    metric: guard_denial_rate\n    op: \">\"\n    threshold: 0.5\n---\n",
        );
        write_rel(&bare_root, TIMING_LOG_REL, "{}\n");
        let _ = evaluate_adr_tripwires(&bare_root, false);
        assert_eq!(check_loop_breaker(&bare_root, None).len(), 0);
        let _ = fs::remove_dir_all(&bare_root);

        assert!(cov_only_ok.to_json().contains("core.coverage.all"));
        let doc_cov = parse_toml("[tests]\ncount = 5\n[core.coverage.a]\npaths = [\"src/**\"]\n")
            .unwrap_or_default();
        assert_eq!(load_coverage_groups(&doc_cov).len(), 1);
        let grp_up = CoverageGroup {
            key: String::from("core.coverage.a"),
            paths: vec![],
            line: Some(10.0),
            branch: None,
            absolute: false,
        };
        let raised = raise_group_threshold_in_text(
            "[core.coverage.a]\nline = 10.0\n",
            &grp_up,
            &dummy_tally,
        );
        assert!(raised.contains("line = 100.0"));
        assert!((KillSplit::ratio(0, 0) - 0.0).abs() < f64::EPSILON);
        assert!(mut_bb.format_text().contains("mutation: green"));
        let mut_noreg_stdin = evaluate_mutation_survivors(
            &root,
            &MutationSurvivorsOptions {
                tool: None,
                mutants_path: None,
                mutants_stdin: Some(String::from(
                    "{\"file\":\"src/c.rs\",\"mutator\":\"Op\",\"replacement\":\"x\",\"start\":[1,1],\"status\":\"killed\"}\n",
                )),
                register_path: Some(root.join("no_such_reg.toml")),
                only: vec![],
                black_box_prefixes: vec![],
                min_black_box_kill_rate: None,
            },
        );
        assert!(mut_noreg_stdin.ok);

        write_rel(&root, "src/p.rs", "pub fn p() { let _ = 99; }\n");
        let _ = run_changed_tests(
            &root,
            &ChangedTestsOptions {
                base: Some(String::from("HEAD")),
                ..ChangedTestsOptions::default()
            },
        );
        let _ = fs::remove_file(root.join(BINDING_REL));

        write_rel(
            &root,
            "one_case.xml",
            "<testsuite><testcase name=\"t1\"/></testsuite>",
        );
        assert_eq!(count_tests_in_report(&root.join("one_case.xml")), Ok(1));
        write_rel(&root, THRESHOLDS_REL, "[tests]\nother = 1\n");
        assert!(read_recorded_test_floor(&root).is_none());
        write_rel(&root, THRESHOLDS_REL, "[other]\na = 1\n");
        write_test_floor(&root, 12);
        assert_eq!(read_recorded_test_floor(&root), Some(12));
        write_rel(&root, "docs/adr/0009-ret.md", "# ADR\nKeep line\n");
        assert!(find_retirement_authority(&root, "HEAD").is_none());
        let tc_drop = evaluate_test_counts(
            &root,
            &TestCountsOptions {
                head: None,
                reports: vec![root.join("one_case.xml")],
                base_count: Some(5),
                base: Some(String::from("HEAD")),
                write_back: false,
            },
        );
        assert_eq!(tc_drop.exit_code, 1);

        let stab_fail = run_test_stability(
            &root,
            &TestStabilityOptions {
                runs: 1,
                seeds: vec![1],
                base: None,
                changed: false,
                suites: vec![],
                command: vec![String::from("false")],
            },
        );
        assert_ne!(stab_fail.exit_code, 0);

        let js_pass_opts = JunitSliceOptions {
            report: root.join("one_case.xml"),
            matches: vec![],
            allow_skipped: false,
            check_skipped: false,
            allow_skipped_prefixes: vec![],
            allow_skipped_reasons: vec![],
        };
        assert!(
            evaluate_junit_slice(&js_pass_opts)
                .format_text(&js_pass_opts.report, &js_pass_opts)
                .contains("green:")
        );
        let js_skip_ok = JunitSliceOptions {
            report: root.join("one_case.xml"),
            matches: vec![],
            allow_skipped: false,
            check_skipped: true,
            allow_skipped_prefixes: vec![],
            allow_skipped_reasons: vec![],
        };
        assert!(
            evaluate_junit_slice(&js_skip_ok)
                .format_text(&js_skip_ok.report, &js_skip_ok)
                .contains("0 unexpected skipped")
        );

        assert!(parse_numeric_ip("not-a-number").is_none());
        assert!(
            TautologyFinding::new("a.py", 5, KIND_ZERO_ASSERTION, "t", "d")
                .format_text()
                .contains("a.py:5")
        );
        assert!(
            AntiTautologyReport {
                passed: true,
                ground_truth_preserved: 0,
                findings: vec![],
            }
            .format_text()
            .contains("anti-tautology: green")
        );
        assert!(
            IndependenceResult {
                oracle: String::from("o.py"),
                impl_path: String::from("i.py"),
                passed: true,
                similarity: 0.1,
                max_similarity: 0.5,
                mode: String::from("tokens"),
                error: None,
            }
            .format_text()
            .contains("oracle-independence: green")
        );
        let py_more =
            "def test_zero():\n    x = 1\n\ndef test_assert_true():\n    self.assertTrue(x)\n";
        assert_eq!(check_python_tautologies("m.py", py_more, &[]).len(), 1);
        let _ = check_anti_tautology_paths(&[root.join("tests/test_x.py")], None, &[], None);
        write_rel(
            &root,
            "tok_a.py",
            "def f(x):\n    if x > 123.4:\n        return x + 1\n    return 0\n",
        );
        write_rel(
            &root,
            "tok_b.py",
            "def g(y):\n    while y < 9.5:\n        y = y + 2\n    return y\n",
        );
        assert!(
            check_oracle_independence(&root.join("tok_a.py"), &root.join("tok_b.py"), 0.99, 5)
                .passed
        );

        let tt_clean = detect_test_tamper(&root, Some("HEAD"), None);
        assert_eq!(tt_clean.format_text(), "test-tamper: none\n");

        write_rel(&root, "h2.py", "assert True\n");
        assert_eq!(
            holdout_lock(
                &root,
                &HoldoutLockOptions {
                    slug: String::from("s2"),
                    paths: vec![String::from("h2.py")],
                    prove_red_cmd: Some(vec![
                        String::from("sh"),
                        String::from("-c"),
                        String::from("echo FAIL; exit 1"),
                    ]),
                    expect: Some(String::from("FAIL")),
                    verdict_path: None,
                }
            )
            .exit_code,
            0
        );
        assert_eq!(holdout_verify(&root, None).exit_code, 0);
        write_rel(&root, "h2.py", "assert False\n");
        assert_eq!(holdout_verify(&root, None).exit_code, 1);

        let uni_clean = temp_dir("uni-clean");
        init_git(&uni_clean);
        write_rel(&uni_clean, "src/ok.rs", "pub fn ok() {}\n");
        write_rel(
            &uni_clean,
            THRESHOLDS_REL,
            "[core.coverage.a]\npaths = [\"src/**\"]\nline = 10.0\n",
        );
        git_run(&uni_clean, &["add", "src/ok.rs", THRESHOLDS_REL]);
        git_run(&uni_clean, &["commit", "-m", "ok"]);
        let uni_ok = audit_universe(&uni_clean);
        assert!(uni_ok.ok);
        assert!(uni_ok.format_text().contains("universe: ok"));
        write_rel(
            &uni_clean,
            "guards/manifest.toml",
            "[universe]\ngroup = [1]\n",
        );
        let _ = audit_universe(&uni_clean);
        assert!(resolve_base_commit(&uni_clean, None).is_some());
        assert!(find_retirement_authority(&uni_clean, "HEAD").is_none());
        assert!(load_mutation_weights(&uni_clean.join("missing_w.json")).is_err());
        assert_eq!(
            parse_budget_spec("dist/*.js=50"),
            Some((String::from("dist/*.js"), 50))
        );
        write_rel(
            &uni_clean,
            BINDING_REL,
            "## Tests\n| Sources | Suite | Tests |\n| --- | --- | --- |\n| `other/**` | s | `tests/**` |\n",
        );
        write_rel(&uni_clean, "src/ok.rs", "pub fn ok() { let _ = 1; }\n");
        let ct_none = run_changed_tests(
            &uni_clean,
            &ChangedTestsOptions {
                base: Some(String::from("HEAD")),
                ..ChangedTestsOptions::default()
            },
        );
        assert!(ct_none.messages[0].contains("no impacted test files"));
        assert!(ct_none.to_json().contains("\"base\":"));
        let _ = fs::remove_file(uni_clean.join(BINDING_REL));
        let _ = run_changed_tests(
            &uni_clean,
            &ChangedTestsOptions {
                base: Some(String::from("HEAD")),
                ..ChangedTestsOptions::default()
            },
        );
        let _ = fs::remove_dir_all(&uni_clean);

        assert_eq!(shlex_split("\"abc\\"), vec!["abc"]);
        assert_eq!(shlex_split("abc\\"), vec!["abc"]);
        assert_eq!(shlex_split("a  b "), vec!["a", "b"]);
        assert_eq!(extract_backticked("`` `a`"), vec!["a"]);
        let mut t3 = BTreeMap::new();
        assert_eq!(
            parse_cobertura_xml(
                "<coverage><sources><source>  </source></sources></coverage>",
                &root,
                &mut t3
            ),
            Ok(0)
        );
        assert_eq!(parse_lcov("\nTN\n", &root, &mut t3), Ok(0));
        assert_eq!(strip_c_comments("/* open"), "       ");
        assert_eq!(strip_c_comments("\"\\é\" // c"), "\"\\é\"     ");
        assert!(is_allowed_skip_reason("café owner:alice", &[]));
        write_rel(
            &root,
            "mixed_w.jsonl",
            "bad\n{\"item\":\"a\",\"weight\":2}\n",
        );
        assert!(load_mutation_weights(&root.join("mixed_w.jsonl")).is_ok());

        let del_repo = temp_dir("del-hunk");
        init_git(&del_repo);
        write_rel(&del_repo, "src/d.rs", "line1\nline2\n");
        git_run(&del_repo, &["add", "src/d.rs"]);
        git_run(&del_repo, &["commit", "-m", "d"]);
        write_rel(&del_repo, "src/d.rs", "line1\n");
        let _ = changed_mutation_scope(&del_repo, Some("HEAD"), true);
        let _ = fs::remove_dir_all(&del_repo);

        assert_eq!(
            evaluate_test_counts(
                &root,
                &TestCountsOptions {
                    head: Some(12),
                    reports: vec![],
                    base_count: Some(12),
                    base: Some(String::from("HEAD")),
                    write_back: false,
                }
            )
            .exit_code,
            0
        );
        assert_eq!(split_top_level_args("a, "), vec!["a"]);
        assert_eq!(
            check_brace_tautologies("ok.rs", "#[test]\nfn t() { assert_eq!(a, b); }\n", &[]).len(),
            0
        );
        write_rel(&root, "tests/notes.md", "plain markdown\n");
        let _ = check_anti_tautology_paths(&[root.join("tests")], Some(&root), &[], None);

        let hc_repo = temp_dir("hc-nogloss");
        write_rel(&hc_repo, "ticket.md", "# T\n");
        fs::create_dir_all(hc_repo.join("docs/adr"))?;
        fs::write(hc_repo.join("docs/adr/bad.md"), [0xff, 0xfe])?;
        assert_eq!(
            holdout_context(&hc_repo, "ticket.md", None, Some("docs/adr"), &[]).exit_code,
            0
        );
        let _ = fs::remove_dir_all(&hc_repo);

        let uni_edge = temp_dir("uni-edge");
        init_git(&uni_edge);
        write_rel(&uni_edge, "src/e.rs", "pub fn e() {}\n");
        write_rel(
            &uni_edge,
            THRESHOLDS_REL,
            "[core.coverage.empty]\npaths = []\n",
        );
        write_rel(
            &uni_edge,
            BINDING_REL,
            "## Architecture\n| Part | Paths |\n| --- | --- |\n| p | no_backticks |\n",
        );
        write_rel(
            &uni_edge,
            "ratchet.toml",
            "[[architecture.part]]\npaths = []\n",
        );
        git_run(&uni_edge, &["add", "."]);
        git_run(&uni_edge, &["commit", "-m", "e"]);
        let _ = audit_universe(&uni_edge);
        let _ = fs::remove_dir_all(&uni_edge);

        let fm1 = parse_adr_frontmatter(
            "---\n  indented_before: 1\nstatus: accepted\ntripwires:\n  orphan: 1\n  - kind: x\n---\n",
        );
        assert!(fm1.contains_key("tripwires"));
        let fm2 = parse_adr_frontmatter("---\nstatus: accepted\n---\n");
        assert!(fm2.contains_key("status"));
        let ym = parse_yaml_mapping(&[
            (0, String::from("a:")),
            (2, String::from("- 1")),
            (0, String::from("b: 2")),
        ]);
        assert!(ym.contains_key("a"));

        let doc_nottbl =
            parse_toml("[core.coverage]\nscalar = 1\n[core.coverage.a]\npaths = [\"src/**\"]\n")
                .unwrap_or_default();
        assert_eq!(load_coverage_groups(&doc_nottbl).len(), 1);
        assert_eq!(strip_c_comments("/* a\nb */"), "    \n    ");
        write_rel(
            &root,
            THRESHOLDS_REL,
            "[core.coverage.all]\npaths = [\"src/**\"]\nline = 10.0\nbranch = 10.0\n",
        );
        let _ = evaluate_coverage_groups(
            &root,
            &CoverageOptions {
                reports: vec![root.join("ok_cov.lcov")],
                write_back: false,
                check_unrecorded: true,
                only: vec![String::from("src/**")],
                ignore: vec![],
            },
        );
        write_rel(&root, "clean_env.json", r#"{"error":"not found"}"#);
        assert_eq!(
            check_error_envelopes(&[root.join("clean_env.json")])
                .1
                .len(),
            0
        );
        assert_eq!(
            scan_error_envelope(concat!(
                "AKIA",
                "1234567890ABCDEFx ",
                "AKIA",
                "1234567890ABCDEF_"
            )),
            Vec::<&str>::new()
        );
        let _ = check_anti_tautology_paths(
            &[root.join("tests/test_x.py")],
            Some(&root),
            &[],
            Some("HEAD"),
        );
        for ip in [
            "http://192.0.0.1/",
            "http://192.0.2.1/",
            "http://198.18.0.1/",
            "http://198.19.0.1/",
            "http://198.51.100.1/",
            "http://203.0.113.1/",
        ] {
            assert!(ssrf_target_problem(ip, &schemes).is_some());
        }
        assert!(
            VerifyOracleResult {
                oracle: String::from("o.py"),
                passed: false,
                mutation: None,
                detail: String::from("fail"),
            }
            .format_text()
            .contains("red:")
        );
        assert!(is_allowed_skip_reason("#123", &[]));
        assert_eq!(
            check_python_tautologies("s.py", "@skip\ndef test_a():\n    assert 1 == 2\n", &[])
                .len(),
            1
        );
        assert_eq!(
            check_brace_tautologies(
                "pa.rs",
                "pub async fn test_pa() { assert_eq!(a, b); }\n",
                &[],
            )
            .len(),
            0
        );
        assert_eq!(parse_yaml_scalar("'sq'").as_str(), Some("sq"));
        let denied_recs = vec![
            JsonValue::Object(vec![(
                String::from("decision"),
                JsonValue::Str(String::from("denied")),
            )]),
            JsonValue::Object(vec![
                (String::from("key"), JsonValue::Str(String::from("g1"))),
                (
                    String::from("seconds"),
                    JsonValue::Float(String::from("1.0")),
                ),
            ]),
        ];
        assert!(compute_telemetry_metric(&denied_recs, "guard_denial_rate", None, None).is_some());
        let ok_tw = eval_tripwire_entry(
            "a.md",
            &YamlVal::Map(BTreeMap::from([
                (
                    String::from("kind"),
                    YamlVal::Str(String::from("telemetry")),
                ),
                (
                    String::from("metric"),
                    YamlVal::Str(String::from("gate_duration_seconds")),
                ),
                (String::from("gate"), YamlVal::Str(String::from("g1"))),
                (String::from("op"), YamlVal::Str(String::from(">"))),
                (String::from("threshold"), YamlVal::Num(999.0)),
            ])),
            &denied_recs,
            &root,
            false,
        );
        assert_eq!(ok_tw.status, "ok");
        assert!(
            !run_parser_fuzz(
                &root,
                &ParserFuzzOptions {
                    mode: ParserFuzzMode::Parser,
                    timeout_secs: 2.0,
                    extension: String::from(".txt"),
                    command: vec![
                        String::from("sh"),
                        String::from("-c"),
                        String::from("kill -9 $$"),
                        String::from("_"),
                        String::from("{file}"),
                    ],
                }
            )
            .ok
        );

        assert!(
            run_parser_fuzz(
                &root,
                &ParserFuzzOptions {
                    mode: ParserFuzzMode::Parser,
                    timeout_secs: 2.0,
                    extension: String::from(".txt"),
                    command: vec![
                        String::from("sh"),
                        String::from("-c"),
                        String::from("exit 0"),
                        String::from("_"),
                        String::from("{file}"),
                    ],
                }
            )
            .ok
        );

        assert!(render_tripwire_evaluations_text(&[]).contains("adr-tripwires: green"));

        assert!(git_raw_output(Path::new("/nonexistent/ratchet/cwd"), &["status"]).is_none());
        assert_eq!(markdown_bullets("no dash\n- a: b\n").len(), 1);
        for bad_cond in ["no paren", "(unclosed", "(noslash)", "(bad/2)", "(1/bad)"] {
            assert!(parse_condition_coverage(bad_cond).is_none());
        }
        let mut t4 = BTreeMap::new();
        assert!(parse_cobertura_xml("<broken", &root, &mut t4).is_err());
        for bad_rng in ["a:nodash", "a:bad-2", "a:1-bad"] {
            assert!(parse_range_suffix(bad_rng).is_none());
        }
        write_rel(&root, "bad_w_val.json", r#"{"a":"bad"}"#);
        assert!(load_mutation_weights(&root.join("bad_w_val.json")).is_ok());
        assert!(parse_pos_pair(None).is_none());
        assert!(parse_pos_pair(Some(&JsonValue::Bool(true))).is_none());
        assert!(
            parse_pos_pair(Some(&JsonValue::Array(vec![
                JsonValue::Bool(true),
                JsonValue::I64(1),
            ])))
            .is_none()
        );
        assert!(
            parse_pos_pair(Some(&JsonValue::Array(vec![
                JsonValue::I64(-1),
                JsonValue::I64(1),
            ])))
            .is_none()
        );
        assert!(
            parse_pos_pair(Some(&JsonValue::Array(vec![
                JsonValue::I64(1),
                JsonValue::Bool(true),
            ])))
            .is_none()
        );
        assert!(
            parse_pos_pair(Some(&JsonValue::Array(vec![
                JsonValue::I64(1),
                JsonValue::I64(-1),
            ])))
            .is_none()
        );
        write_rel(&root, THRESHOLDS_REL, "bad = [");
        assert!(read_recorded_test_floor(&root).is_none());
        for bad_sv in ["1", "1.2", "a.2.3", "1.b.3", "1.2.c"] {
            assert!(parse_semver(bad_sv).is_none());
        }
        for bad_ip in [
            "0xzz",
            "0777777777777777777777777",
            "9999999999999999999999999",
        ] {
            assert!(parse_numeric_ip(bad_ip).is_none());
        }
        assert!(parse_budget_spec("a=notnum").is_none());
        let _ = check_brace_tautologies("nb.ts", "test('nobrace')", &[]);
        let _ = check_brace_tautologies(
            "edge.ts",
            "test(123)\ntest('unclosed\n#[test]\nfn t() { assert_eq!(a, b }\n",
            &[],
        );
        let non_str_lock = JsonValue::Object(vec![
            (String::from("paths"), JsonValue::Array(vec![])),
            (
                String::from("digests"),
                JsonValue::Object(vec![(String::from("a"), JsonValue::I64(1))]),
            ),
        ]);
        assert_eq!(check_holdout_digests(&root, &non_str_lock).0.len(), 0);
        assert!(
            send_http_probe(
                &LoadTarget {
                    method: String::from("GET"),
                    url: String::from("http://127.0.0.1:bad/"),
                    expected_status: None,
                    body: None,
                },
                Duration::from_millis(50)
            )
            .is_err()
        );
        let lt_any = parse_load_target("http://127.0.0.1:80/a");
        assert!(lt_any.is_ok_and(|t| t.accepts(200)));
        assert!(
            ParserFuzzReport {
                ok: true,
                cases_run: 5,
                problems: vec![],
            }
            .format_text()
            .contains("parser-fuzz: green")
        );

        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn load_smoke_until_stopped_and_probe_errors() -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_dir("load-smoke-until-stopped");
        let target_body = LoadTarget {
            method: String::from("POST"),
            url: String::from("http://127.0.0.1:9/auth"),
            expected_status: Some(422),
            body: Some(b"{}".to_vec()),
        };
        assert_eq!(
            target_body.announcement_line(),
            "POST http://127.0.0.1:9/auth 422 {}"
        );
        assert_eq!(
            LoadTarget {
                method: String::from("GET"),
                url: String::from("http://127.0.0.1:9/h"),
                expected_status: None,
                body: None,
            }
            .announcement_line(),
            "GET http://127.0.0.1:9/h"
        );
        assert!(matches!(
            classify_io_error(
                "c",
                &std::io::Error::from(std::io::ErrorKind::ConnectionRefused)
            ),
            ProbeError::Refused(_)
        ));
        assert!(matches!(
            classify_io_error(
                "r",
                &std::io::Error::from(std::io::ErrorKind::ConnectionReset)
            ),
            ProbeError::ConnectionLost(_)
        ));
        assert!(matches!(
            classify_io_error("r", &std::io::Error::from(std::io::ErrorKind::TimedOut)),
            ProbeError::Other(_)
        ));

        // Nonexistent parent dir fails announcement cleanly
        assert!(
            announce_and_wait_hold(
                &UntilStoppedConfig {
                    stopping: root.join("missing/dir/stopping"),
                    sending: root.join("missing/dir/sending"),
                    hold_within_secs: 0.1,
                },
                std::slice::from_ref(&target_body),
            )
            .is_err()
        );

        // Gate never releases -> timeout failure
        let no_release = run_load_smoke(&LoadSmokeOptions {
            targets: vec![target_body.clone()],
            concurrency: 1,
            requests: Some(1),
            seconds: 0.1,
            min_requests: 0,
            timeout_secs: 0.1,
            until_stopped: Some(UntilStoppedConfig {
                stopping: root.join("never.stopping"),
                sending: root.join("never.sending"),
                hold_within_secs: 0.03,
            }),
        });
        assert!(!no_release.ok);
        assert!(no_release.problems[0].contains("did not release"));

        // Post-stopping refused connection exits cleanly
        let closed = TcpListener::bind("127.0.0.1:0")?;
        let closed_addr = closed.local_addr()?;
        drop(closed);
        let stopping_ref = root.join("ref.stopping");
        let sending_ref = root.join("ref.sending");
        fs::write(&stopping_ref, "stopping\n")?;
        let ref_ok = run_load_smoke(&LoadSmokeOptions {
            targets: vec![LoadTarget {
                method: String::from("GET"),
                url: format!("http://{closed_addr}/h"),
                expected_status: Some(200),
                body: None,
            }],
            concurrency: 1,
            requests: None,
            seconds: 1.0,
            min_requests: 0,
            timeout_secs: 0.2,
            until_stopped: Some(UntilStoppedConfig {
                stopping: stopping_ref,
                sending: sending_ref,
                hold_within_secs: 0.2,
            }),
        });
        assert!(ref_ok.ok, "{:?}", ref_ok.problems);
        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn load_smoke_until_stopped_cutoffs_and_timeout() -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_dir("load-smoke-until-stopped-cutoffs");

        // Post-stopping late connection closed cleanly -> excused; early close -> error
        let drop_l = TcpListener::bind("127.0.0.1:0")?;
        let drop_addr = drop_l.local_addr()?;
        let stopping_late = root.join("late.stopping");
        let stopping_early = root.join("early.stopping");
        let stopping_early_srv = stopping_early.clone();
        let drop_srv = thread::spawn(move || {
            for (i, mut stream) in drop_l.incoming().take(2).flatten().enumerate() {
                let mut buf = [0u8; 256];
                let _ = stream.read(&mut buf);
                if i == 1 {
                    let _ = fs::write(&stopping_early_srv, "stopping\n");
                    thread::sleep(Duration::from_millis(20));
                }
                drop(stream);
            }
        });
        fs::write(&stopping_late, "stopping\n")?;
        let late_res = run_load_smoke(&LoadSmokeOptions {
            targets: vec![LoadTarget {
                method: String::from("GET"),
                url: format!("http://{drop_addr}/h"),
                expected_status: Some(200),
                body: None,
            }],
            concurrency: 1,
            requests: None,
            seconds: 1.0,
            min_requests: 0,
            timeout_secs: 0.5,
            until_stopped: Some(UntilStoppedConfig {
                stopping: stopping_late,
                sending: root.join("late.sending"),
                hold_within_secs: 0.2,
            }),
        });
        assert!(late_res.ok, "{:?}", late_res.problems);

        let sending_early = root.join("early.sending");
        fs::write(holding_marker_path(&sending_early), "held")?;
        let early_res = run_load_smoke(&LoadSmokeOptions {
            targets: vec![LoadTarget {
                method: String::from("GET"),
                url: format!("http://{drop_addr}/h"),
                expected_status: Some(200),
                body: None,
            }],
            concurrency: 1,
            requests: None,
            seconds: 1.0,
            min_requests: 0,
            timeout_secs: 0.5,
            until_stopped: Some(UntilStoppedConfig {
                stopping: stopping_early,
                sending: sending_early,
                hold_within_secs: 0.2,
            }),
        });
        let _ = drop_srv.join();
        assert!(!early_res.ok);
        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn load_smoke_until_stopped_timeout_and_ok() -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_dir("load-smoke-until-stopped-timeout");

        // Read timeout (non-connection-lost error) + clean exit when stopping appears after OK
        let slow_l = TcpListener::bind("127.0.0.1:0")?;
        let slow_addr = slow_l.local_addr()?;
        let stopping_ok = root.join("ok.stopping");
        let stopping_ok_srv = stopping_ok.clone();
        let slow_srv = thread::spawn(move || {
            for (i, mut stream) in slow_l.incoming().take(2).flatten().enumerate() {
                let mut b = [0u8; 256];
                let _ = stream.read(&mut b);
                if i == 0 {
                    thread::sleep(Duration::from_millis(120));
                } else {
                    let _ = fs::write(&stopping_ok_srv, "stopping\n");
                    let _ = stream.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    );
                }
            }
        });
        let timeout_res = send_http_probe(
            &LoadTarget {
                method: String::from("GET"),
                url: format!("http://{slow_addr}/slow"),
                expected_status: Some(200),
                body: None,
            },
            Duration::from_millis(40),
        );
        assert!(matches!(timeout_res, Err(ProbeError::Other(_))));

        let sending_ok = root.join("ok.sending");
        fs::write(holding_marker_path(&sending_ok), "held")?;
        let ok_res = run_load_smoke(&LoadSmokeOptions {
            targets: vec![LoadTarget {
                method: String::from("GET"),
                url: format!("http://{slow_addr}/ok"),
                expected_status: Some(200),
                body: None,
            }],
            concurrency: 1,
            requests: None,
            seconds: 2.0,
            min_requests: 1,
            timeout_secs: 1.0,
            until_stopped: Some(UntilStoppedConfig {
                stopping: stopping_ok,
                sending: sending_ok,
                hold_within_secs: 0.2,
            }),
        });
        let _ = slow_srv.join();
        assert!(ok_res.ok, "{:?}", ok_res.problems);

        let univ = UniverseReport {
            ok: true,
            exit_code: 0,
            fatal_error: None,
            product_files: 1,
            accounted: vec![(String::from("src/a.rs"), String::from("core"))],
            excluded: vec![(
                String::from("gen/x.rs"),
                String::from("generated"),
                String::from("binding"),
            )],
            unaccounted: Vec::new(),
            errors: Vec::new(),
        };
        let univ_json = univ.to_json();
        assert!(univ_json.contains("\"group\":\"core\""));
        assert!(univ_json.contains("\"reason\":\"generated\""));

        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn r4_cone_changed_tests_isolates_unrelated_crates_and_batches_cargo() {
        let ws_dir = temp_dir("r4-cone");
        init_git(&ws_dir);
        for (rel, body) in [
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"crates/a\", \"crates/b\", \"crates/unrelated\"]\n",
            ),
            (
                "crates/a/Cargo.toml",
                "[package]\nname = \"pkg-a\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
            ),
            (
                "crates/b/Cargo.toml",
                "[package]\nname = \"pkg-b\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[dependencies]\npkg-a = { path = \"../a\" }\n",
            ),
            (
                "crates/unrelated/Cargo.toml",
                "[package]\nname = \"pkg-unrelated\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
            ),
            ("crates/a/src/mod.rs", "pub fn fa() -> i32 { 1 }\n"),
            (
                "crates/a/src/mod_tests.rs",
                "#[test]\nfn ta() { assert_eq!(1, 1); }\n",
            ),
            (
                "crates/a/tests/int_a.rs",
                "mod support;\n#[test]\nfn ia() { assert_eq!(1, 1); }\n",
            ),
            ("crates/a/tests/support/helper.rs", "pub fn h() {}\n"),
            (
                "crates/b/tests/integration/main.rs",
                "#[test]\nfn ib() { assert_eq!(1, 1); }\n",
            ),
            ("crates/b/tests/integration/sub.rs", "pub fn s() {}\n"),
            (
                "crates/unrelated/src/models_tests.rs",
                "#[test]\nfn tu() { assert_eq!(1, 1); }\n",
            ),
            (
                "crates/unrelated/tests/modern.rs",
                "#[test]\nfn iu() { assert_eq!(1, 1); }\n",
            ),
        ] {
            write_rel(&ws_dir, rel, body);
        }
        git_run(&ws_dir, &["add", "."]);
        git_run(&ws_dir, &["commit", "-m", "ws-init"]);

        write_rel(&ws_dir, "crates/a/src/mod.rs", "pub fn fa() -> i32 { 2 }\n");
        let all_files = git_seen_files(&ws_dir);
        let mapped =
            map_changed_files_to_tests(&ws_dir, &[String::from("crates/a/src/mod.rs")], &all_files);
        assert!(mapped.contains(&String::from("crates/a/src/mod_tests.rs")));
        assert!(mapped.contains(&String::from("crates/a/tests/int_a.rs")));
        assert!(mapped.contains(&String::from("crates/b/tests/integration/main.rs")));
        assert!(
            !mapped.iter().any(|p| p.contains("unrelated")),
            "{mapped:?}"
        );
        assert!(
            !mapped
                .iter()
                .any(|p| p.ends_with("sub.rs") || p.ends_with("helper.rs"))
        );

        let sub_mapped = map_changed_files_to_tests(
            &ws_dir,
            &[
                String::from("crates/b/tests/integration/sub.rs"),
                String::from("crates/a/tests/support/helper.rs"),
            ],
            &all_files,
        );
        assert!(sub_mapped.contains(&String::from("crates/b/tests/integration/main.rs")));
        assert!(sub_mapped.contains(&String::from("crates/a/tests/int_a.rs")));

        let ws_graph = WorkspaceGraph::discover_from_files(&ws_dir, &all_files);
        let batched = build_batched_cargo_test_args(
            &ws_dir,
            &[
                String::from("cargo"),
                String::from("nextest"),
                String::from("run"),
            ],
            &[
                String::from("crates/a/src/mod_tests.rs"),
                String::from("crates/b/tests/integration/main.rs"),
            ],
            &ws_graph,
        );
        assert!(batched.is_some_and(
            |a| a.contains(&String::from("pkg-a")) && a.contains(&String::from("pkg-b"))
        ));
        let _ = fs::remove_dir_all(&ws_dir);
    }

    #[test]
    fn r4_changed_tests_includes_src_only_reverse_dependents_and_handles_bin_crates() {
        let ws_dir = temp_dir("r4-cone-src-bin");
        git_run(&ws_dir, &["init", "-b", "main"]);
        git_run(&ws_dir, &["config", "user.email", "t@example.com"]);
        git_run(&ws_dir, &["config", "user.name", "Test"]);
        for (rel, body) in [
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"crates/core\", \"crates/guards\", \"crates/cli\"]\n",
            ),
            (
                "crates/core/Cargo.toml",
                "[package]\nname = \"demo-core\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
            ),
            (
                "crates/guards/Cargo.toml",
                "[package]\nname = \"demo-guards\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[dependencies]\ndemo-core = { path = \"../core\" }\n",
            ),
            (
                "crates/cli/Cargo.toml",
                "[package]\nname = \"demo-cli\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[dependencies]\ndemo-core = { path = \"../core\" }\n",
            ),
            ("crates/core/src/lib.rs", "pub fn val() -> i32 { 1 }\n"),
            (
                "crates/guards/src/lib.rs",
                "pub fn check() -> i32 { demo_core::val() }\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn ok() { assert_eq!(1, 1); }\n}\n",
            ),
            (
                "crates/cli/src/main.rs",
                "fn main() { let _ = demo_core::val(); }\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn ok_cli() { assert_eq!(1, 1); }\n}\n",
            ),
        ] {
            write_rel(&ws_dir, rel, body);
        }
        git_run(&ws_dir, &["add", "."]);
        git_run(&ws_dir, &["commit", "-m", "init"]);

        let all_files = git_seen_files(&ws_dir);
        let mapped = map_changed_files_to_tests(
            &ws_dir,
            &[String::from("crates/core/src/lib.rs")],
            &all_files,
        );
        assert!(
            mapped.contains(&String::from("crates/guards/src/lib.rs")),
            "{mapped:?}"
        );
        assert!(
            mapped.contains(&String::from("crates/cli/src/main.rs")),
            "{mapped:?}"
        );

        let ws_graph = WorkspaceGraph::discover_from_files(&ws_dir, &all_files);
        let lib_args = build_batched_cargo_test_args(
            &ws_dir,
            &[
                String::from("cargo"),
                String::from("test"),
                String::from("--workspace"),
            ],
            &[String::from("crates/guards/src/lib.rs")],
            &ws_graph,
        );
        assert_eq!(
            lib_args,
            Some(vec![
                String::from("cargo"),
                String::from("test"),
                String::from("-p"),
                String::from("demo-guards"),
                String::from("--lib"),
            ])
        );

        let bin_args = build_batched_cargo_test_args(
            &ws_dir,
            &[
                String::from("cargo"),
                String::from("test"),
                String::from("--workspace"),
                String::from("--"),
                String::from("--"),
                String::from("--nocapture"),
            ],
            &[String::from("crates/cli/src/main.rs")],
            &ws_graph,
        );
        assert_eq!(
            bin_args,
            Some(vec![
                String::from("cargo"),
                String::from("test"),
                String::from("-p"),
                String::from("demo-cli"),
                String::from("--"),
                String::from("--nocapture"),
            ])
        );
        assert_eq!(pkg_src_prefix("."), "src");
        let _ = fs::remove_dir_all(&ws_dir);
    }

    #[test]
    fn r4_changed_tests_sidecar_submod_and_deleted_ls_files() {
        let ws_dir = temp_dir("r4-cone-sidecar");
        init_git(&ws_dir);
        for (rel, body) in [
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"crates/core\", \"crates/sidecar\", \"crates/submod\", \"crates/tool\"]\n",
            ),
            (
                "crates/core/Cargo.toml",
                "[package]\nname = \"demo-core\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
            ),
            (
                "crates/sidecar/Cargo.toml",
                "[package]\nname = \"demo-sidecar\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[dependencies]\ndemo-core = { path = \"../core\" }\n",
            ),
            (
                "crates/submod/Cargo.toml",
                "[package]\nname = \"demo-submod\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[dependencies]\ndemo-core = { path = \"../core\" }\n",
            ),
            (
                "crates/tool/Cargo.toml",
                "[package]\nname = \"demo-tool\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[dependencies]\ndemo-core = { path = \"../core\" }\n",
            ),
            ("crates/core/src/lib.rs", "pub fn val() -> i32 { 1 }\n"),
            (
                "crates/sidecar/src/lib.rs",
                "pub fn s() -> i32 { demo_core::val() }\n",
            ),
            (
                "crates/sidecar/src/extra_tests.rs",
                "#[test]\nfn ok_sidecar() { assert_eq!(1, 1); }\n",
            ),
            (
                "crates/submod/src/lib.rs",
                "mod inner;\npub fn m() -> i32 { demo_core::val() }\n",
            ),
            ("crates/submod/src/notes.txt", "doc\n"),
            (
                "crates/submod/src/inner.rs",
                "#[cfg(test)]\nmod tests {\n    #[test]\n    fn ok_sub() { assert_eq!(1, 1); }\n}\n",
            ),
            (
                "crates/tool/src/bin/run.rs",
                "fn main() {}\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn ok_bin() { assert_eq!(1, 1); }\n}\n",
            ),
        ] {
            write_rel(&ws_dir, rel, body);
        }
        git_run(&ws_dir, &["add", "."]);
        git_run(&ws_dir, &["commit", "-m", "init"]);

        write_rel(
            &ws_dir,
            "crates/core/src/lib.rs",
            "pub fn val() -> i32 { 2 }\n",
        );
        git_run(&ws_dir, &["add", "."]);
        git_run(&ws_dir, &["commit", "-m", "bump"]);

        let (committed_changed, all_files) = git_changed_and_seen_files(&ws_dir, "HEAD~1");
        assert!(committed_changed.contains(&String::from("crates/core/src/lib.rs")));
        let mapped = map_changed_files_to_tests(
            &ws_dir,
            &[String::from("crates/core/src/lib.rs")],
            &all_files,
        );
        assert!(mapped.contains(&String::from("crates/sidecar/src/lib.rs")));
        assert!(mapped.contains(&String::from("crates/submod/src/lib.rs")));
        assert!(mapped.contains(&String::from("crates/tool/src/bin/run.rs")));

        write_rel(&ws_dir, "untracked.txt", "u\n");
        let _ = fs::remove_file(ws_dir.join("crates/sidecar/src/extra_tests.rs"));
        let after_del = git_seen_files(&ws_dir);
        assert!(after_del.contains(&String::from("untracked.txt")));
        assert!(!after_del.contains(&String::from("crates/sidecar/src/extra_tests.rs")));
        assert_eq!(
            parse_git_status_porcelain_z("M  a.rs\0R  b.rs\0old.rs\0"),
            vec!["a.rs", "b.rs"]
        );
        let no_git = temp_dir("r4-no-git-changed");
        assert_eq!(git_changed_files(&no_git, "HEAD"), Vec::<String>::new());
        let _ = fs::remove_dir_all(&no_git);
        let _ = fs::remove_dir_all(&ws_dir);
    }

    #[test]
    fn r4_changed_tests_emits_both_integ_and_src_unit_tests_and_bin_entry() {
        let ws_dir = temp_dir("r4-cone-both-and-bin");
        init_git(&ws_dir);
        for (rel, body) in [
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"crates/core\", \"crates/both\", \"crates/libbin\"]\n",
            ),
            (
                "crates/core/Cargo.toml",
                "[package]\nname = \"demo-core\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
            ),
            (
                "crates/both/Cargo.toml",
                "[package]\nname = \"demo-both\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[dependencies]\ndemo-core = { path = \"../core\" }\n",
            ),
            (
                "crates/libbin/Cargo.toml",
                "[package]\nname = \"demo-libbin\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[dependencies]\ndemo-core = { path = \"../core\" }\n",
            ),
            ("crates/core/src/lib.rs", "pub fn val() -> i32 { 1 }\n"),
            (
                "crates/both/src/lib.rs",
                "pub fn b() -> i32 { demo_core::val() }\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn ok_unit() { assert_eq!(1, 1); }\n}\n",
            ),
            (
                "crates/both/tests/cli.rs",
                "#[test]\nfn ok_integ() { assert_eq!(1, 1); }\n",
            ),
            (
                "crates/libbin/src/lib.rs",
                "pub fn helper() -> i32 { demo_core::val() }\n",
            ),
            (
                "crates/libbin/src/bin/tool.rs",
                "fn main() { let _ = demo_libbin::helper(); }\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn ok_tool() { assert_eq!(1, 1); }\n}\n",
            ),
        ] {
            write_rel(&ws_dir, rel, body);
        }
        git_run(&ws_dir, &["add", "."]);
        git_run(&ws_dir, &["commit", "-m", "init"]);

        let all_files = git_seen_files(&ws_dir);
        let mapped = map_changed_files_to_tests(
            &ws_dir,
            &[String::from("crates/core/src/lib.rs")],
            &all_files,
        );
        assert!(
            mapped.contains(&String::from("crates/both/tests/cli.rs")),
            "{mapped:?}"
        );
        assert!(
            mapped.contains(&String::from("crates/both/src/lib.rs")),
            "{mapped:?}"
        );
        assert!(
            mapped.contains(&String::from("crates/libbin/src/bin/tool.rs")),
            "{mapped:?}"
        );
        assert!(
            !mapped.contains(&String::from("crates/libbin/src/lib.rs")),
            "{mapped:?}"
        );

        let ws_graph = WorkspaceGraph::discover_from_files(&ws_dir, &all_files);
        let tool_args = build_batched_cargo_test_args(
            &ws_dir,
            &[
                String::from("cargo"),
                String::from("test"),
                String::from("--workspace"),
            ],
            &[String::from("crates/libbin/src/bin/tool.rs")],
            &ws_graph,
        );
        assert_eq!(
            tool_args,
            Some(vec![
                String::from("cargo"),
                String::from("test"),
                String::from("-p"),
                String::from("demo-libbin"),
            ])
        );
        let _ = fs::remove_dir_all(&ws_dir);
    }

    #[test]
    fn r4_wire_compat_draft_additive_openapi_and_absolute_cov_lines() {
        let ws_dir = temp_dir("r4-wire-cov");
        write_rel(
            &ws_dir,
            "oa_base.json",
            r##"{"openapi":"3.1.0","info":{"version":"1.0.0-draft"},"paths":{"/items":{"get":{"parameters":[{"$ref":"#/components/parameters/P"},{"name":"q","in":"query","required":false,"schema":{"type":"string"}}],"responses":{"200":{"content":{"application/json":{"schema":{"$ref":"#/components/schemas/ItemResp"}}}},"400":{"content":{"application/json":{"schema":{"$ref":"#/components/schemas/"}}}}}}}},"components":{"schemas":{"ItemResp":{"type":"object","required":["id"],"properties":{"id":{"type":"string"},"extra":{"type":"integer"}}}}}}"##,
        );
        write_rel(
            &ws_dir,
            "oa_head.json",
            r##"{"openapi":"3.1.0","info":{"version":"1.0.0-draft"},"paths":{"/items":{"get":{"parameters":[{"$ref":"#/components/parameters/P"},{"name":"q","in":"query","required":false,"schema":{"type":"string"}}],"responses":{"200":{"content":{"application/json":{"schema":{"$ref":"#/components/schemas/ItemResp"}}}},"400":{"content":{"application/json":{"schema":{"$ref":"#/components/schemas/"}}}}}}},"/orders":{"post":{"requestBody":{"required":true,"content":{"application/json":{"schema":{"$ref":"#/components/schemas/NewOrder"}}}},"responses":{"201":{}}}}},"components":{"schemas":{"ItemResp":{"type":"object","required":["id","extra"],"properties":{"id":{"type":"string"},"extra":{"type":"integer"}}},"NewOrder":{"type":"object","required":["sku"],"properties":{"sku":{"type":"string"}}}}}}"##,
        );
        assert_eq!(
            check_wire_compat(
                &ws_dir.join("oa_base.json"),
                &ws_dir.join("oa_head.json"),
                &WireCompatOptions {
                    lifecycle: Some(String::from("deployed")),
                    ..WireCompatOptions::default()
                }
            ),
            Vec::<String>::new()
        );
        write_rel(
            &ws_dir,
            "ratchet.toml",
            "[project]\nname = \"demo\"\nschema_version = 1\nlifecycle = \"draft\"\n",
        );
        write_rel(
            &ws_dir,
            "oa_break.json",
            r#"{"openapi":"3.1.0","info":{"version":"1.0.0-draft"},"paths":{}}"#,
        );
        assert_eq!(
            check_wire_compat(
                &ws_dir.join("oa_base.json"),
                &ws_dir.join("oa_break.json"),
                &WireCompatOptions {
                    root: Some(ws_dir.clone()),
                    ..WireCompatOptions::default()
                }
            ),
            Vec::<String>::new()
        );
        assert_ne!(
            check_wire_compat(
                &ws_dir.join("oa_base.json"),
                &ws_dir.join("oa_break.json"),
                &WireCompatOptions {
                    lifecycle: Some(String::from("deployed")),
                    ..WireCompatOptions::default()
                }
            ),
            Vec::<String>::new()
        );

        write_rel(&ws_dir, "crates/a/src/mod.rs", "pub fn fa() -> i32 { 1 }\n");
        write_rel(
            &ws_dir,
            THRESHOLDS_REL,
            "[rust.coverage.abs]\npaths = [\"crates/a/**\"]\nabsolute = true\n",
        );
        write_rel(
            &ws_dir,
            "abs.lcov",
            "SF:crates/a/src/mod.rs\nDA:1,0\nDA:2,1\nBRDA:1,0,0,0\nBRDA:2,0,0,1\nend_of_record\n",
        );
        let abs_rep = evaluate_coverage_groups(
            &ws_dir,
            &CoverageOptions {
                reports: vec![PathBuf::from("abs.lcov")],
                write_back: false,
                check_unrecorded: false,
                only: vec![],
                ignore: vec![],
            },
        );
        assert!(!abs_rep.ok);
        assert!(
            abs_rep
                .problems
                .iter()
                .any(|p| p.contains("crates/a/src/mod.rs:1:"))
        );
        let mut empty_refs = BTreeSet::new();
        extract_schema_refs_from_type("#/components/schemas/", &mut empty_refs);
        assert_eq!(empty_refs.len(), 0);
        let _ = fs::remove_dir_all(&ws_dir);
    }

    #[test]
    fn r4_changed_tests_mutation_plan_and_openapi_edge_paths() {
        let ws_dir = temp_dir("r4-edges");
        init_git(&ws_dir);
        write_rel(
            &ws_dir,
            "Cargo.toml",
            "[workspace]\nmembers = [\"crates/a\"]\n",
        );
        write_rel(
            &ws_dir,
            "crates/a/Cargo.toml",
            "[package]\nname = \"pkg-a\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        );
        write_rel(&ws_dir, "root_lib.rs", "pub fn r() -> i32 { 1 }\n");
        write_rel(&ws_dir, "crates/a/src/calc.rs", "pub fn c() -> i32 { 1 }\n");
        write_rel(
            &ws_dir,
            "crates/a/src/calc_tests.rs",
            "#[test]\nfn u() {}\n",
        );
        write_rel(&ws_dir, "crates/a/benches/b.rs", "fn main() {}\n");
        write_rel(
            &ws_dir,
            "crates/a/tests/calc_extra.rs",
            "#[test]\nfn e() {}\n",
        );
        write_rel(&ws_dir, "crates/a/tests/top.rs", "#[test]\nfn t() {}\n");
        write_rel(
            &ws_dir,
            "crates/a/tests/suite/main.rs",
            "#[test]\nfn m() {}\n",
        );
        write_rel(&ws_dir, "crates/a/tests/suite/helper.rs", "pub fn h() {}\n");
        write_rel(&ws_dir, "crates/a/tests/unlinked/sub.rs", "pub fn u() {}\n");
        write_rel(&ws_dir, "tests/readme.txt", "note\n");
        write_rel(
            &ws_dir,
            BINDING_REL,
            "## Tests\n| Suite | Gate | Test files | Run files |\n| --- | --- | --- | --- |\n| unit | `just u` | `crates/a/src/*_tests.rs` | `cargo test --help` |\n| orphan | `just o` | `root_*.rs` | `cargo test --help` |\n",
        );
        git_run(&ws_dir, &["add", "."]);
        git_run(&ws_dir, &["commit", "-m", "init"]);

        write_rel(&ws_dir, "crates/a/src/calc.rs", "pub fn c() -> i32 { 2 }\n");
        write_rel(
            &ws_dir,
            "crates/a/tests/suite/helper.rs",
            "pub fn h() { let _ = 1; }\n",
        );
        write_rel(&ws_dir, "tests/readme.txt", "note2\n");
        write_rel(&ws_dir, "root_lib.rs", "pub fn r() -> i32 { 2 }\n");

        let all = git_seen_files(&ws_dir);
        let mapped = map_changed_files_to_tests(
            &ws_dir,
            &[
                String::from("root_lib.rs"),
                String::from("crates/a/src/calc.rs"),
                String::from("crates/a/benches/b.rs"),
                String::from("crates/a/Cargo.toml"),
                String::from("crates/a/tests/top.rs"),
                String::from("crates/a/tests/suite/main.rs"),
                String::from("crates/a/tests/unlinked/sub.rs"),
            ],
            &all,
        );
        assert!(mapped.contains(&String::from("crates/a/tests/calc_extra.rs")));
        assert!(mapped.contains(&String::from("crates/a/tests/top.rs")));
        assert!(mapped.contains(&String::from("crates/a/tests/suite/main.rs")));

        let exec_rep = run_changed_tests(
            &ws_dir,
            &ChangedTestsOptions {
                base: Some(String::from("HEAD")),
                suites: vec![String::from("all")],
                include_tier1: true,
                list_only: false,
            },
        );
        assert!(exec_rep.ok, "{:?}", exec_rep.messages);

        let plan_hunk_scoped = run_mutation_plan(
            &ws_dir,
            &MutationPlanOptions {
                base: Some(String::from("HEAD")),
                hunk_scoped: true,
                include_paired_tests: true,
                shard_index: 1,
                shard_total: 2,
                min_per_shard: 1,
                format: MutationPlanFormat::Lines,
                ..MutationPlanOptions::default()
            },
        );
        assert!(plan_hunk_scoped.contains("crates/a/src/calc.rs:1-1"));

        let plan_active = run_mutation_plan(
            &ws_dir,
            &MutationPlanOptions {
                items: vec![String::from("crates/a/src/calc.rs:1-1")],
                shard_index: 1,
                shard_total: 4,
                min_per_shard: 5,
                format: MutationPlanFormat::Json,
                ..MutationPlanOptions::default()
            },
        );
        assert!(plan_active.contains("\"pkg-a\""));
        let plan_idle_json = run_mutation_plan(
            &ws_dir,
            &MutationPlanOptions {
                items: vec![String::from("crates/a/src/calc.rs:1-1")],
                shard_index: 4,
                shard_total: 4,
                min_per_shard: 5,
                format: MutationPlanFormat::Json,
                ..MutationPlanOptions::default()
            },
        );
        assert!(plan_idle_json.contains("\"idle\":true"));
        let plan_idle_lines = run_mutation_plan(
            &ws_dir,
            &MutationPlanOptions {
                items: vec![String::from("crates/a/src/calc.rs:1-1")],
                shard_index: 4,
                shard_total: 4,
                min_per_shard: 5,
                format: MutationPlanFormat::Lines,
                ..MutationPlanOptions::default()
            },
        );
        assert_eq!(plan_idle_lines, "");
        let _ = fs::remove_dir_all(&ws_dir);
    }

    #[test]
    fn r4_openapi_transitive_ref_and_flat_field_edges() {
        let ws_dir = temp_dir("r4-oa-edges");
        write_rel(
            &ws_dir,
            "oa1.json",
            r##"{"info":{"version":"1.0.0"},"paths":{"/bad":"str","/x":{"summary":"x","delete":{},"post":{"parameters":[{"name":"p"}],"requestBody":{"required":true,"content":{"application/json":{"schema":{"$ref":"#/components/schemas/ReqA"}}}},"responses":{"204":{},"200":{"content":{"application/json":{"schema":{"type":"array","items":{"type":"integer","format":"int64"}}}}}}}}},"components":{"schemas":{"Token":{"type":"string"},"ReqA":{"type":"object","properties":{"addr":{"$ref":"#/components/schemas/Addr"}}},"Addr":{"type":"object","properties":{"zip":{"type":"string"}}}}}}"##,
        );
        write_rel(
            &ws_dir,
            "oa2.json",
            r##"{"info":{"version":"1.1.0"},"paths":{"/x":{"post":{"parameters":[{"name":"p"}],"requestBody":{"required":true,"content":{"application/json":{"schema":{"$ref":"#/components/schemas/ReqA"}}}},"responses":{"204":{},"200":{"content":{"application/json":{"schema":{"type":"array","items":{"type":"integer","format":"int64"}}}}}}}}},"components":{"schemas":{"ReqA":{"type":"object","properties":{"addr":{"$ref":"#/components/schemas/Addr"}}},"Addr":{"type":"object","required":["street"],"properties":{"zip":{"type":"string"},"street":{"type":"string"}}}}}}"##,
        );
        assert_ne!(
            check_wire_compat(
                &ws_dir.join("oa1.json"),
                &ws_dir.join("oa2.json"),
                &WireCompatOptions {
                    lifecycle: Some(String::from("active")),
                    ..WireCompatOptions::default()
                }
            ),
            Vec::<String>::new()
        );
        assert_ne!(
            check_wire_compat(
                &ws_dir.join("oa1.json"),
                &ws_dir.join("oa2.json"),
                &WireCompatOptions {
                    lifecycle: Some(String::from("invalid-lc")),
                    ..WireCompatOptions::default()
                }
            ),
            Vec::<String>::new()
        );
        write_rel(
            &ws_dir,
            "flat1.json",
            r#"{"version":"1.0.0","fields":{"op:GET /a":{"type":"operation","required":true}}}"#,
        );
        write_rel(
            &ws_dir,
            "flat2.json",
            r#"{"version":"1.1.0","fields":{"op:GET /a":{"type":"operation","required":true},"op:POST /b":{"type":"operation","required":true},"schema:Resp.id":{"type":"string","required":true}}}"#,
        );
        assert_eq!(
            check_wire_compat(
                &ws_dir.join("flat1.json"),
                &ws_dir.join("flat2.json"),
                &WireCompatOptions::default()
            ),
            Vec::<String>::new()
        );
        let _ = fs::remove_dir_all(&ws_dir);
    }
}
