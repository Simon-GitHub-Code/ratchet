use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use crate::json::JsonValue;
use crate::toml::TomlValue;
use crate::workspace::{WorkspaceGraph, list_workspace_files, normalize_rel_path};

use super::diff_cov::{line_has_only_rust_try_branch, parse_llvm_cov_json};
use super::lexer::{SourceLang, strip_comments_preserving_lines};
use super::rustdoc_checks::read_quality_section;
use super::{FileTally, has_ext_ci, json_strings, parse_lcov, round_one_decimal};

#[derive(Debug, Clone)]
pub struct CovRustOptions {
    pub json_reports: Vec<PathBuf>,
    pub lcov_reports: Vec<PathBuf>,
    pub io_try_branch_mode: bool,
    pub io_crates: Vec<String>,
    pub min_line: f64,
    pub min_branch: f64,
    pub changed_files: Vec<String>,
}

impl Default for CovRustOptions {
    fn default() -> Self {
        Self {
            json_reports: Vec::new(),
            lcov_reports: Vec::new(),
            io_try_branch_mode: false,
            io_crates: Vec::new(),
            min_line: 100.0,
            min_branch: 100.0,
            changed_files: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AffectedTestBatches {
    pub rust_packages: Vec<String>,
    pub nextest_cmd: Option<String>,
    pub vitest_files: Vec<String>,
    pub vitest_cmd: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CovRustReport {
    pub ok: bool,
    pub line_pct: f64,
    pub branch_pct: f64,
    pub lines_total: usize,
    pub lines_hit: usize,
    pub branches_total: usize,
    pub branches_hit: usize,
    pub discounted_try_branches: usize,
    pub uncovered_lines: Vec<String>,
    pub uncovered_branches: Vec<String>,
    pub batches: AffectedTestBatches,
    pub problems: Vec<String>,
}

impl CovRustReport {
    #[must_use]
    pub fn format_text(&self) -> String {
        let status = if self.ok { "green" } else { "red" };
        let mut out = String::new();
        let _ = writeln!(
            out,
            "cov-rust: {status} (lines={:.1}% [{}/{}], branches={:.1}% [{}/{}], try_discounted={})",
            self.line_pct,
            self.lines_hit,
            self.lines_total,
            self.branch_pct,
            self.branches_hit,
            self.branches_total,
            self.discounted_try_branches
        );
        for p in &self.problems {
            let _ = writeln!(out, "cov-rust: problem: {p}");
        }
        for u in &self.uncovered_lines {
            let _ = writeln!(out, "cov-rust: uncovered-line: {u}");
        }
        for u in &self.uncovered_branches {
            let _ = writeln!(out, "cov-rust: uncovered-branch: {u}");
        }
        out
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        JsonValue::Object(vec![
            (String::from("ok"), JsonValue::Bool(self.ok)),
            (
                String::from("line_pct"),
                JsonValue::Float(format!("{:.1}", self.line_pct)),
            ),
            (
                String::from("branch_pct"),
                JsonValue::Float(format!("{:.1}", self.branch_pct)),
            ),
            (
                String::from("discounted_try_branches"),
                JsonValue::U64(self.discounted_try_branches as u64),
            ),
            (
                String::from("uncovered_lines"),
                json_strings(&self.uncovered_lines),
            ),
            (
                String::from("uncovered_branches"),
                json_strings(&self.uncovered_branches),
            ),
            (
                String::from("nextest_cmd"),
                self.batches
                    .nextest_cmd
                    .as_deref()
                    .map_or(JsonValue::Null, |s| JsonValue::Str(s.to_owned())),
            ),
            (
                String::from("vitest_cmd"),
                self.batches
                    .vitest_cmd
                    .as_deref()
                    .map_or(JsonValue::Null, |s| JsonValue::Str(s.to_owned())),
            ),
            (String::from("problems"), json_strings(&self.problems)),
        ])
        .to_json()
    }
}

fn is_in_io_crate(rel_path: &str, io_crates: &[String]) -> bool {
    let norm = normalize_rel_path(rel_path);
    io_crates.iter().any(|c| {
        let trimmed = c.trim().trim_matches('/');
        !trimmed.is_empty()
            && (norm.starts_with(&format!("crates/{trimmed}/"))
                || norm.starts_with(&format!("{trimmed}/")))
    })
}

fn apply_io_try_branch_discount(
    root: &Path,
    io_crates: &[String],
    tallies: &mut BTreeMap<String, FileTally>,
) -> usize {
    let mut discounted = 0usize;
    for (path, tally) in tallies.iter_mut() {
        if !has_ext_ci(path, "rs") || !is_in_io_crate(path, io_crates) {
            continue;
        }
        let Ok(raw) = fs::read_to_string(root.join(path)) else {
            continue;
        };
        let clean = strip_comments_preserving_lines(SourceLang::Rust, &raw);
        let lines: Vec<&str> = clean.lines().collect();
        let line_keys: Vec<String> = tally
            .branch_hits
            .keys()
            .chain(tally.branch_counts.keys())
            .cloned()
            .collect();
        for ln_s in line_keys {
            let ln = ln_s.parse::<usize>().unwrap_or(0);
            let is_try_only = ln > 0
                && lines
                    .get(ln - 1)
                    .is_some_and(|l| line_has_only_rust_try_branch(l));
            if !is_try_only {
                continue;
            }
            discounted += tally
                .branch_hits
                .remove(&ln_s)
                .map_or(0, |bmap| bmap.values().filter(|&&hit| !hit).count());
            discounted += tally
                .branch_counts
                .remove(&ln_s)
                .map_or(0, |(hit, total)| total.saturating_sub(hit));
        }
        tally.sync();
    }
    discounted
}

#[must_use]
pub fn plan_affected_test_batches(root: &Path, changed_files: &[String]) -> AffectedTestBatches {
    if changed_files.is_empty() {
        return AffectedTestBatches::default();
    }
    let all_files = list_workspace_files(root);
    let graph = WorkspaceGraph::discover_from_files(root, &all_files);
    let mut rust_pkgs = BTreeSet::new();
    let mut vitest_files = BTreeSet::new();
    for raw in changed_files {
        let norm = normalize_rel_path(raw);
        if has_ext_ci(&norm, "rs") {
            let pkg = graph
                .packages
                .iter()
                .find(|u| !u.root.is_empty() && norm.starts_with(&format!("{}/", u.root)))
                .map_or_else(
                    || {
                        norm.strip_prefix("crates/")
                            .and_then(|r| r.split('/').next())
                            .map(str::to_owned)
                    },
                    |u| Some(u.name.clone()),
                );
            rust_pkgs.extend(pkg);
        } else if [".ts", ".tsx", ".js", ".jsx", ".mts", ".cts"]
            .iter()
            .any(|ext| norm.ends_with(ext))
        {
            vitest_files.insert(norm);
        }
    }
    let rust_packages: Vec<String> = rust_pkgs.into_iter().collect();
    let nextest_cmd = (!rust_packages.is_empty()).then(|| {
        let args: Vec<String> = rust_packages.iter().map(|p| format!("-p {p}")).collect();
        format!("cargo nextest run {}", args.join(" "))
    });
    let vitest_list: Vec<String> = vitest_files.into_iter().collect();
    let vitest_cmd = (!vitest_list.is_empty())
        .then(|| format!("vitest run --related {}", vitest_list.join(" ")));
    AffectedTestBatches {
        rust_packages,
        nextest_cmd,
        vitest_files: vitest_list,
        vitest_cmd,
    }
}

#[allow(clippy::cast_precision_loss)]
fn pct(hit: usize, total: usize) -> f64 {
    if total == 0 {
        100.0
    } else {
        round_one_decimal((hit as f64 / total as f64) * 100.0)
    }
}

fn collect_uncovered_items(tallies: &BTreeMap<String, FileTally>) -> (Vec<String>, Vec<String>) {
    let mut uncovered_lines = Vec::new();
    let mut uncovered_branches = Vec::new();
    for (path, tally) in tallies {
        uncovered_lines.extend(
            tally
                .line_hits
                .iter()
                .filter(|&(_, &hit)| !hit)
                .map(|(ln, _)| format!("{path}:{ln}")),
        );
        let mut bad_br = BTreeSet::new();
        bad_br.extend(
            tally
                .branch_hits
                .iter()
                .filter(|(_, bmap)| bmap.values().any(|&v| !v))
                .map(|(ln, _)| ln.clone()),
        );
        bad_br.extend(
            tally
                .branch_counts
                .iter()
                .filter(|&(_, &(hit, total))| hit < total)
                .map(|(ln, _)| ln.clone()),
        );
        uncovered_branches.extend(bad_br.into_iter().map(|ln| format!("{path}:{ln}")));
    }
    uncovered_lines.sort();
    uncovered_branches.sort();
    (uncovered_lines, uncovered_branches)
}

#[must_use]
pub fn evaluate_cov_rust(root: &Path, options: &CovRustOptions) -> CovRustReport {
    let mut io_try_branch_mode = options.io_try_branch_mode;
    let mut io_crates = options.io_crates.clone();
    if let Some(tbl) = read_quality_section(root, "cov_rust") {
        io_try_branch_mode = io_try_branch_mode
            || tbl
                .get("io_try_branch_mode")
                .and_then(TomlValue::as_bool)
                .unwrap_or(false);
        if io_crates.is_empty() {
            io_crates = tbl
                .get("io_crates")
                .and_then(TomlValue::as_string_list)
                .unwrap_or_default();
        }
    }

    let mut tallies: BTreeMap<String, FileTally> = BTreeMap::new();
    let mut problems = Vec::new();
    for jp in &options.json_reports {
        let resolved = if jp.is_absolute() {
            jp.clone()
        } else {
            root.join(jp)
        };
        match fs::read_to_string(&resolved) {
            Ok(raw) => {
                problems.extend(
                    parse_llvm_cov_json(&raw, root, io_try_branch_mode, &mut tallies)
                        .err()
                        .map(|err| format!("{}: {err}", jp.display())),
                );
            }
            Err(err) => problems.push(format!("{}: {err}", jp.display())),
        }
    }
    for lp in &options.lcov_reports {
        let resolved = if lp.is_absolute() {
            lp.clone()
        } else {
            root.join(lp)
        };
        match fs::read_to_string(&resolved) {
            Ok(raw) => {
                let _ = parse_lcov(&raw, root, &mut tallies);
            }
            Err(err) => problems.push(format!("{}: {err}", lp.display())),
        }
    }
    let discounted_try_branches = if io_try_branch_mode {
        apply_io_try_branch_discount(root, &io_crates, &mut tallies)
    } else {
        0
    };

    let (mut lines_total, mut lines_hit, mut branches_total, mut branches_hit) = (0, 0, 0, 0);
    for tally in tallies.values() {
        lines_total += tally.lines;
        lines_hit += tally.lines_hit;
        branches_total += tally.branches;
        branches_hit += tally.branches_hit;
    }
    let (uncovered_lines, uncovered_branches) = collect_uncovered_items(&tallies);
    let line_pct = pct(lines_hit, lines_total);
    let branch_pct = pct(branches_hit, branches_total);
    let ok =
        problems.is_empty() && line_pct >= options.min_line && branch_pct >= options.min_branch;
    let batches = plan_affected_test_batches(root, &options.changed_files);
    CovRustReport {
        ok,
        line_pct,
        branch_pct,
        lines_total,
        lines_hit,
        branches_total,
        branches_hit,
        discounted_try_branches,
        uncovered_lines,
        uncovered_branches,
        batches,
        problems,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static CR_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let seq = CR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("ratchet-covrs-{tag}-{}-{seq}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn cov_rust_discounts_io_try_branch_and_fails_real_uncovered_branch() {
        let root = temp_dir("try");
        let _ = fs::create_dir_all(root.join("crates/io/src"));
        let _ = fs::write(
            root.join("crates/io/Cargo.toml"),
            "[package]\nname = \"io\"\nversion = \"0.1.0\"\n",
        );
        let _ = fs::write(
            root.join("crates/io/src/lib.rs"),
            "fn a() {\n    let x = work()?;\n    if x > 0 {\n        ok();\n    }\n}\n",
        );
        let _ = fs::create_dir_all(root.join("quality"));
        let _ = fs::write(
            root.join("quality/thresholds.toml"),
            "[quality.cov_rust]\nio_try_branch_mode = true\nio_crates = [\"io\"]\n",
        );
        let lcov_try_only =
            "SF:crates/io/src/lib.rs\nDA:2,1\nBRDA:2,0,0,1\nBRDA:2,0,1,0\nend_of_record\n";
        let _ = fs::write(root.join("try.lcov"), lcov_try_only);
        let rep_ok = evaluate_cov_rust(
            &root,
            &CovRustOptions {
                lcov_reports: vec![PathBuf::from("try.lcov")],
                changed_files: vec![
                    String::from("crates/io/src/lib.rs"),
                    String::from("crates/fallback/src/lib.rs"),
                    String::from("web/src/app.ts"),
                    String::from("README.md"),
                ],
                ..CovRustOptions::default()
            },
        );
        assert!(rep_ok.ok, "{}", rep_ok.format_text());
        assert_eq!(rep_ok.discounted_try_branches, 1);
        assert!(rep_ok.to_json().contains("\"ok\":true"));
        assert!(rep_ok.format_text().contains("green"));
        assert!(rep_ok.batches.nextest_cmd.as_deref().is_some_and(|c| {
            c.contains("cargo nextest run") && c.contains("-p io") && c.contains("-p fallback")
        }));
        assert!(
            rep_ok
                .batches
                .vitest_cmd
                .as_deref()
                .is_some_and(|c| c.contains("vitest run --related web/src/app.ts"))
        );

        let mut t_try = FileTally::default();
        t_try.record_branch_counts("2", 0, 1);
        t_try.sync();
        let mut try_tallies = BTreeMap::new();
        try_tallies.insert(String::from("crates/io/src/lib.rs"), t_try);
        assert_eq!(
            apply_io_try_branch_discount(&root, &[String::from("io")], &mut try_tallies),
            1
        );
        let lcov_real =
            "SF:crates/io/src/lib.rs\nDA:2,1\nDA:3,0\nBRDA:3,0,0,1\nBRDA:3,0,1,0\nend_of_record\n";
        let _ = fs::write(root.join("real.lcov"), lcov_real);
        let rep_red = evaluate_cov_rust(
            &root,
            &CovRustOptions {
                lcov_reports: vec![PathBuf::from("real.lcov")],
                io_try_branch_mode: true,
                io_crates: vec![String::from("io")],
                ..CovRustOptions::default()
            },
        );
        assert!(!rep_red.ok);
        assert!(
            rep_red
                .uncovered_lines
                .contains(&String::from("crates/io/src/lib.rs:3"))
        );
        assert!(
            rep_red
                .uncovered_branches
                .contains(&String::from("crates/io/src/lib.rs:3"))
        );
        assert!(rep_red.format_text().contains("uncovered-branch:"));

        let json_rep = root.join("cov.json");
        let _ = fs::write(
            &json_rep,
            r#"{"data":[{"files":[{"filename":"crates/io/src/lib.rs","segments":[[2,1,1,true,true,false]],"branches":[[2,0,2,1,1,0]]}]}]}"#,
        );
        let rep_json = evaluate_cov_rust(
            &root,
            &CovRustOptions {
                json_reports: vec![json_rep, root.join("missing.json")],
                lcov_reports: vec![root.join("missing.lcov")],
                io_try_branch_mode: true,
                io_crates: vec![String::from("io")],
                ..CovRustOptions::default()
            },
        );
        assert!(!rep_json.ok);
        assert!(rep_json.problems.len() >= 2);
        assert!(rep_json.format_text().contains("problem:"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cov_rust_handles_empty_json_bad_input_and_non_io_crates() {
        let root = temp_dir("edges");
        let _ = fs::write(root.join("bad.json"), "{");
        let _ = fs::write(root.join("bad.lcov"), "");
        let rep = evaluate_cov_rust(
            &root,
            &CovRustOptions {
                json_reports: vec![PathBuf::from("bad.json")],
                lcov_reports: vec![PathBuf::from("bad.lcov")],
                io_try_branch_mode: false,
                ..CovRustOptions::default()
            },
        );
        assert!(!rep.ok);
        assert_eq!(rep.line_pct, 100.0);
        assert_eq!(rep.branch_pct, 100.0);
        assert!(rep.to_json().contains("\"nextest_cmd\":null"));

        let mut tallies = BTreeMap::new();
        let mut t = FileTally::default();
        t.record_branch("2", "b0", false);
        t.record_branch_counts("2", 0, 1);
        t.sync();
        tallies.insert(String::from("crates/missing/src/lib.rs"), t.clone());
        tallies.insert(String::from("crates/other/src/lib.rs"), t.clone());
        tallies.insert(String::from("notes.md"), t);
        let (_, unc_br) = collect_uncovered_items(&tallies);
        assert!(unc_br.iter().any(|u| u.ends_with(":2")));
        assert_eq!(
            apply_io_try_branch_discount(&root, &[String::from("missing")], &mut tallies),
            0
        );
        assert_eq!(
            plan_affected_test_batches(&root, &[]).rust_packages.len(),
            0
        );
        let _ = fs::remove_dir_all(&root);
    }
}
