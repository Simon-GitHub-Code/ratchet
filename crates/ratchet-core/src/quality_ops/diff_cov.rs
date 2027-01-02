use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use crate::json::{JsonValue, parse_json};
use crate::workspace::normalize_rel_path;

use super::lexer::{
    SourceLang, is_product_exempt_test_path, load_configured_test_globs,
    strip_comments_preserving_lines,
};
use super::metrics::collect_added_lines_since_base;
use super::{
    CoverageGroup, FileTally, format_rate, has_ext_ci, json_f64, json_strings, matches_any_glob,
    parse_cobertura_xml, parse_lcov, relative_coverage_path, resolve_base_commit, resolve_under,
    round_one_decimal,
};

fn is_rust_try_column(clean_line: &str, col_1based: usize) -> bool {
    let idx = col_1based.saturating_sub(1);
    let bytes = clean_line.as_bytes();
    [idx.saturating_sub(1), idx, idx + 1]
        .into_iter()
        .any(|k| bytes.get(k) == Some(&b'?'))
}

pub(super) fn line_has_only_rust_try_branch(clean_line: &str) -> bool {
    let t = clean_line.trim();
    t.contains('?')
        && !t.contains("&&")
        && !t.contains("||")
        && !["if ", "if(", "match ", "while ", "for "]
            .iter()
            .any(|kw| t.contains(kw))
}

fn is_covered_closing_try_line(clean_lines: &[&str], ln_1based: usize, tally: &FileTally) -> bool {
    if (2..=clean_lines.len()).contains(&ln_1based) {
        let cur = clean_lines[ln_1based - 1].trim();
        let is_closing =
            cur.starts_with(")?") || cur.starts_with("}?") || matches!(cur, "?" | "?;" | "?,");
        if is_closing {
            for prev in (1..ln_1based).rev() {
                if tally.line_hits.get(&prev.to_string()).copied() == Some(true) {
                    return true;
                }
                let text = clean_lines[prev - 1].trim();
                if text.is_empty() || text.ends_with(';') || text.ends_with('{') {
                    break;
                }
            }
        }
    }
    false
}

#[allow(clippy::missing_errors_doc)]
pub fn parse_llvm_cov_json(
    json_text: &str,
    root: &Path,
    ignore_rust_try_regions: bool,
    tallies: &mut BTreeMap<String, FileTally>,
) -> Result<usize, String> {
    let parsed = parse_json(json_text).map_err(|e| format!("invalid llvm-cov JSON: {e}"))?;
    let Some(data_arr) = parsed.get("data").and_then(JsonValue::as_array) else {
        return Err(String::from("invalid llvm-cov JSON: missing 'data' array"));
    };
    let mut seen = BTreeSet::new();
    for entry in data_arr {
        let Some(files) = entry.get("files").and_then(JsonValue::as_array) else {
            continue;
        };
        for fobj in files {
            let Some(fname) = fobj.get("filename").and_then(JsonValue::as_str) else {
                continue;
            };
            let path = relative_coverage_path(fname, &[], root);
            let clean_src = if ignore_rust_try_regions && has_ext_ci(&path, "rs") {
                fs::read_to_string(root.join(&path))
                    .ok()
                    .map(|s| strip_comments_preserving_lines(SourceLang::Rust, &s))
            } else {
                None
            };
            let clean_lines: Vec<&str> = clean_src
                .as_deref()
                .map_or_else(Vec::new, |s| s.lines().collect());

            let tally = tallies.entry(path.clone()).or_default();
            tally.files = vec![path.clone()];
            seen.insert(path.clone());
            record_llvm_cov_segments(fobj, ignore_rust_try_regions, &clean_lines, tally);
            record_llvm_cov_branches(fobj, tally);
        }
    }
    for path in &seen {
        tallies.entry(path.clone()).and_modify(FileTally::sync);
    }
    Ok(seen.len())
}

fn record_llvm_cov_segments(
    fobj: &JsonValue,
    ignore_rust_try: bool,
    clean_lines: &[&str],
    tally: &mut FileTally,
) {
    let Some(segments) = fobj.get("segments").and_then(JsonValue::as_array) else {
        return;
    };
    let mut parsed: Vec<(usize, usize, u64, bool, bool, bool)> = Vec::with_capacity(segments.len());
    for seg in segments {
        let Some(arr) = seg.as_array() else {
            continue;
        };
        if arr.len() < 6 {
            continue;
        }
        let Some(ln) = arr[0].as_i64().and_then(|v| usize::try_from(v).ok()) else {
            continue;
        };
        if ln == 0 {
            continue;
        }
        let col = arr[1]
            .as_i64()
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(0);
        let cnt = arr[2]
            .as_i64()
            .and_then(|v| u64::try_from(v).ok())
            .unwrap_or(0);
        let has_count = arr[3].as_bool().unwrap_or(false) || arr[3].as_i64() == Some(1);
        let is_entry = arr[4].as_bool().unwrap_or(false) || arr[4].as_i64() == Some(1);
        let is_gap = arr[5].as_bool().unwrap_or(false) || arr[5].as_i64() == Some(1);
        parsed.push((ln, col, cnt, has_count, is_entry, is_gap));
    }

    let mut line_max_hits: BTreeMap<usize, u64> = BTreeMap::new();
    let mut region_entries: Vec<(usize, usize, u64)> = Vec::new();
    let mut seen_pos: BTreeSet<(usize, usize)> = BTreeSet::new();
    for (idx, &(ln, col, cnt, has_count, is_entry, is_gap)) in parsed.iter().enumerate() {
        if !has_count || is_gap {
            continue;
        }
        let cur = line_max_hits.entry(ln).or_insert(0);
        *cur = (*cur).max(cnt);
        if is_entry && seen_pos.insert((ln, col)) {
            region_entries.push((ln, col, cnt));
        }
        if let Some(&(next_ln, _, _, _, _, _)) = parsed.get(idx + 1) {
            for interior in (ln + 1)..next_ln {
                let entry = line_max_hits.entry(interior).or_insert(0);
                *entry = (*entry).max(cnt);
            }
        }
    }
    for (&ln, &hits) in &line_max_hits {
        tally.record_line(&ln.to_string(), hits > 0);
    }
    for (ln, col, cnt) in region_entries {
        if cnt == 0
            && ignore_rust_try
            && ((line_max_hits.get(&ln).copied().unwrap_or(0) > 0
                && clean_lines
                    .get(ln.saturating_sub(1))
                    .is_some_and(|&src_ln| is_rust_try_column(src_ln, col)))
                || is_covered_closing_try_line(clean_lines, ln, tally))
        {
            continue;
        }
        tally.record_branch(&ln.to_string(), &format!("reg:{col}"), cnt > 0);
    }
}

fn record_llvm_cov_branches(fobj: &JsonValue, tally: &mut FileTally) {
    let Some(branches) = fobj.get("branches").and_then(JsonValue::as_array) else {
        return;
    };
    for (idx, br) in branches.iter().enumerate() {
        let Some(arr) = br.as_array() else {
            continue;
        };
        if arr.len() < 6 {
            continue;
        }
        let Some(ln) = arr[0].as_i64().and_then(|v| usize::try_from(v).ok()) else {
            continue;
        };
        let true_cnt = arr[4].as_i64().unwrap_or(0);
        let false_cnt = arr[5].as_i64().unwrap_or(0);
        let ln_s = ln.to_string();
        tally.record_branch(&ln_s, &format!("br:{idx}:0"), true_cnt > 0);
        tally.record_branch(&ln_s, &format!("br:{idx}:1"), false_cnt > 0);
    }
}

pub(crate) fn collect_absolute_uncovered_items(
    group: &CoverageGroup,
    files: &BTreeMap<String, FileTally>,
    kind: &str,
) -> Vec<String> {
    let mut items: Vec<(String, usize)> = Vec::new();
    for (path, tally) in files {
        if !matches_any_glob(path, &group.paths) {
            continue;
        }
        if kind == "line" {
            for (ln_s, &hit) in &tally.line_hits {
                if !hit {
                    let ln_num = ln_s.parse::<usize>().unwrap_or(0);
                    items.push((path.clone(), ln_num));
                }
            }
        } else {
            let mut bad_lines: BTreeSet<usize> = BTreeSet::new();
            for (ln_s, bmap) in &tally.branch_hits {
                if bmap.values().any(|&v| !v) {
                    bad_lines.insert(ln_s.parse::<usize>().unwrap_or(0));
                }
            }
            for (ln_s, &(hit, total)) in &tally.branch_counts {
                if hit < total {
                    bad_lines.insert(ln_s.parse::<usize>().unwrap_or(0));
                }
            }
            for ln_num in bad_lines {
                items.push((path.clone(), ln_num));
            }
        }
    }
    items.sort();
    items
        .into_iter()
        .map(|(p, ln)| format!("{p}:{ln}"))
        .collect()
}

pub(crate) fn parse_any_coverage_report(
    raw: &str,
    report_path: &Path,
    root: &Path,
    ignore_rust_try_regions: bool,
    files: &mut BTreeMap<String, FileTally>,
) -> Result<usize, String> {
    let trimmed = raw.trim_start();
    if trimmed.starts_with('<') {
        parse_cobertura_xml(trimmed, root, files)
    } else if trimmed.starts_with('{') {
        parse_llvm_cov_json(trimmed, root, ignore_rust_try_regions, files)
    } else {
        parse_lcov(raw, root, files).and_then(|n| {
            if n == 0 {
                Err(format!(
                    "{}: neither Cobertura XML, llvm-cov JSON, nor LCOV naming a source file",
                    report_path.display()
                ))
            } else {
                Ok(n)
            }
        })
    }
}

#[derive(Debug, Clone)]
pub struct DiffCoverageOptions {
    pub base: Option<String>,
    pub reports: Vec<PathBuf>,
    pub min_pct: f64,
    pub files: Vec<String>,
    pub ignore_rust_try_regions: bool,
    pub check_branches: bool,
}

impl Default for DiffCoverageOptions {
    fn default() -> Self {
        Self {
            base: None,
            reports: Vec::new(),
            min_pct: 100.0,
            files: Vec::new(),
            ignore_rust_try_regions: false,
            check_branches: true,
        }
    }
}

#[derive(Debug, Clone)]
pub struct DiffCoverageReport {
    pub ok: bool,
    pub base: Option<String>,
    pub covered_lines: usize,
    pub executable_changed_lines: usize,
    pub line_pct: f64,
    pub min_pct: f64,
    pub uncovered_lines: Vec<String>,
    pub uncovered_branches: Vec<String>,
    pub problems: Vec<String>,
}

impl DiffCoverageReport {
    fn fail(min_pct: f64, problems: Vec<String>) -> Self {
        Self {
            ok: false,
            base: None,
            covered_lines: 0,
            executable_changed_lines: 0,
            line_pct: 0.0,
            min_pct,
            uncovered_lines: Vec::new(),
            uncovered_branches: Vec::new(),
            problems,
        }
    }

    #[must_use]
    pub fn format_text(&self) -> String {
        let mut out = String::new();
        for u in &self.uncovered_lines {
            let _ = writeln!(out, "diff-coverage: {u}: changed line is uncovered");
        }
        for b in &self.uncovered_branches {
            let _ = writeln!(out, "diff-coverage: {b}: changed branch is uncovered");
        }
        if self.ok {
            let _ = writeln!(
                out,
                "diff-coverage: green: {}/{} changed executable line(s) covered ({}% >= {}%)",
                self.covered_lines,
                self.executable_changed_lines,
                format_rate(self.line_pct),
                format_rate(self.min_pct)
            );
        } else {
            for p in &self.problems {
                let _ = writeln!(out, "diff-coverage: red: {p}");
            }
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
                String::from("covered_lines"),
                JsonValue::U64(self.covered_lines as u64),
            ),
            (
                String::from("executable_changed_lines"),
                JsonValue::U64(self.executable_changed_lines as u64),
            ),
            (String::from("line_pct"), json_f64(self.line_pct)),
            (String::from("min_pct"), json_f64(self.min_pct)),
            (
                String::from("uncovered_lines"),
                json_strings(&self.uncovered_lines),
            ),
            (
                String::from("uncovered_branches"),
                json_strings(&self.uncovered_branches),
            ),
            (String::from("problems"), json_strings(&self.problems)),
        ])
        .to_json()
    }
}

fn line_has_uncovered_branch(
    rel: &str,
    ln: usize,
    ln_s: &str,
    tally: &FileTally,
    ignore_rust_try: bool,
    clean_lines: &[&str],
) -> bool {
    let mut has_miss = false;
    if let Some(bmap) = tally.branch_hits.get(ln_s)
        && bmap.values().any(|&v| !v)
    {
        has_miss = true;
    }
    if let Some(&(hit, total)) = tally.branch_counts.get(ln_s)
        && hit < total
    {
        has_miss = true;
    }
    if !has_miss {
        return false;
    }
    if ignore_rust_try
        && has_ext_ci(rel, "rs")
        && (tally.line_hits.get(ln_s).copied() == Some(true)
            || is_covered_closing_try_line(clean_lines, ln, tally))
        && let Some(&clean_ln) = clean_lines.get(ln.saturating_sub(1))
        && line_has_only_rust_try_branch(clean_ln)
    {
        return false;
    }
    true
}

#[derive(Default)]
struct DiffCovAcc {
    covered_lines: usize,
    executable_changed: usize,
    uncovered_lines: Vec<String>,
    uncovered_branches: Vec<String>,
}

fn tally_changed_file_coverage(
    root: &Path,
    rel: &str,
    line_nos: &BTreeSet<u32>,
    tally: &FileTally,
    options: &DiffCoverageOptions,
    acc: &mut DiffCovAcc,
) {
    let clean_src = if options.ignore_rust_try_regions && has_ext_ci(rel, "rs") {
        fs::read_to_string(root.join(rel))
            .ok()
            .map(|s| strip_comments_preserving_lines(SourceLang::Rust, &s))
    } else {
        None
    };
    let clean_lines: Vec<&str> = clean_src
        .as_deref()
        .map_or_else(Vec::new, |s| s.lines().collect());

    for &ln_u32 in line_nos {
        let ln = ln_u32 as usize;
        let ln_s = ln.to_string();
        if let Some(&hit) = tally.line_hits.get(&ln_s) {
            acc.executable_changed += 1;
            if hit
                || (options.ignore_rust_try_regions
                    && is_covered_closing_try_line(&clean_lines, ln, tally))
            {
                acc.covered_lines += 1;
            } else {
                acc.uncovered_lines.push(format!("{rel}:{ln}"));
            }
        }
        if options.check_branches
            && line_has_uncovered_branch(
                rel,
                ln,
                &ln_s,
                tally,
                options.ignore_rust_try_regions,
                &clean_lines,
            )
        {
            acc.uncovered_branches.push(format!("{rel}:{ln}"));
        }
    }
}

fn load_diff_cov_tallies(
    root: &Path,
    options: &DiffCoverageOptions,
) -> Result<BTreeMap<String, FileTally>, Vec<String>> {
    let report_paths: Vec<PathBuf> = if options.reports.is_empty() {
        vec![root.join("lcov.info")]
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
        .map(|p| format!("{}: missing coverage report", p.display()))
        .collect();
    if !missing.is_empty() {
        return Err(missing);
    }
    let mut tallies: BTreeMap<String, FileTally> = BTreeMap::new();
    for rp in &report_paths {
        let raw = fs::read_to_string(rp).map_err(|e| vec![format!("{}: {e}", rp.display())])?;
        parse_any_coverage_report(
            &raw,
            rp,
            root,
            options.ignore_rust_try_regions,
            &mut tallies,
        )
        .map_err(|err| vec![err])?;
    }
    Ok(tallies)
}

#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn evaluate_diff_coverage(root: &Path, options: &DiffCoverageOptions) -> DiffCoverageReport {
    let check_missing_first = options
        .reports
        .iter()
        .map(|r| resolve_under(root, r))
        .any(|p| !p.is_file());
    if check_missing_first || (options.reports.is_empty() && !root.join("lcov.info").is_file()) {
        let errs = load_diff_cov_tallies(root, options)
            .err()
            .unwrap_or_default();
        return DiffCoverageReport::fail(options.min_pct, errs);
    }
    let Some(base_ref) = resolve_base_commit(root, options.base.as_deref()) else {
        return DiffCoverageReport {
            ok: true,
            base: None,
            covered_lines: 0,
            executable_changed_lines: 0,
            line_pct: 100.0,
            min_pct: options.min_pct,
            uncovered_lines: Vec::new(),
            uncovered_branches: Vec::new(),
            problems: Vec::new(),
        };
    };
    let tallies = match load_diff_cov_tallies(root, options) {
        Ok(t) => t,
        Err(errs) => return DiffCoverageReport::fail(options.min_pct, errs),
    };

    let test_globs = load_configured_test_globs(root);
    let scope_filters: Vec<String> = options
        .files
        .iter()
        .map(|f| normalize_rel_path(f))
        .collect();
    let mut changed = collect_added_lines_since_base(root, &base_ref);
    changed.retain(|rel, _| {
        SourceLang::from_path(rel).is_some()
            && !is_product_exempt_test_path(rel, &test_globs)
            && (scope_filters.is_empty() || matches_any_glob(rel, &scope_filters))
    });

    let mut acc = DiffCovAcc::default();
    for (rel, line_nos) in &changed {
        if let Some(tally) = tallies.get(rel) {
            tally_changed_file_coverage(root, rel, line_nos, tally, options, &mut acc);
        }
    }

    let line_pct = if acc.executable_changed == 0 {
        100.0
    } else {
        round_one_decimal((acc.covered_lines as f64 / acc.executable_changed as f64) * 100.0)
    };
    let mut problems = Vec::new();
    if line_pct < options.min_pct {
        problems.push(format!(
            "changed line coverage {}% ({}/{}) is below --min-pct {}%",
            format_rate(line_pct),
            acc.covered_lines,
            acc.executable_changed,
            format_rate(options.min_pct)
        ));
    }
    if !acc.uncovered_branches.is_empty() && options.min_pct >= 100.0 {
        problems.push(format!(
            "{} uncovered changed branch(es)",
            acc.uncovered_branches.len()
        ));
    }
    DiffCoverageReport {
        ok: problems.is_empty(),
        base: Some(base_ref),
        covered_lines: acc.covered_lines,
        executable_changed_lines: acc.executable_changed,
        line_pct,
        min_pct: options.min_pct,
        uncovered_lines: acc.uncovered_lines,
        uncovered_branches: acc.uncovered_branches,
        problems,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    fn temp_repo(tag: &str) -> PathBuf {
        let ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("rq-dcov-{tag}-{}-{ns}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let _ = Command::new("git")
            .args(["init", "-q", "-b", "main"])
            .current_dir(&dir)
            .output();
        let _ = Command::new("git")
            .args(["config", "user.name", "T"])
            .current_dir(&dir)
            .output();
        let _ = Command::new("git")
            .args(["config", "user.email", "t@e"])
            .current_dir(&dir)
            .output();
        dir
    }

    fn git(dir: &Path, args: &[&str]) {
        let _ = Command::new("git").args(args).current_dir(dir).output();
    }

    #[test]
    fn diff_coverage_parses_lcov_and_llvm_json_and_ignores_rust_try_regions() {
        let bare = std::env::temp_dir().join(format!("rq-dcov-nogit-{}", std::process::id()));
        let _ = fs::create_dir_all(&bare);
        let _ = fs::write(
            bare.join("lcov.info"),
            "SF:src/a.rs\nDA:1,1\nend_of_record\n",
        );
        let no_git_rep = evaluate_diff_coverage(&bare, &DiffCoverageOptions::default());
        assert!(no_git_rep.ok);
        let _ = fs::remove_dir_all(&bare);

        let dir = temp_repo("main");
        let _ = fs::create_dir_all(dir.join("src"));
        let _ = fs::write(dir.join("src/lib.rs"), "pub fn old() -> i32 { 1 }\n");
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-q", "-m", "init"]);

        let missing = evaluate_diff_coverage(&dir, &DiffCoverageOptions::default());
        assert!(!missing.ok);
        assert!(missing.format_text().contains("diff-coverage: red:"));

        let new_src = "\
pub fn old() -> i32 { 1 }
pub fn run(x: Result<i32, &'static str>) -> Result<i32, &'static str> {
    let a = x?;
    let b = multi(
        a,
    )?;
    Ok(a + b)
}
fn multi(v: i32) -> Result<i32, &'static str> { Ok(v) }
";
        let _ = fs::write(dir.join("src/lib.rs"), new_src);
        let llvm_json = r#"{
  "data": [{
    "files": [{
      "filename": "src/lib.rs",
      "segments": [
        [2, 1, 5, true, true, false],
        [3, 5, 5, true, true, false],
        [3, 14, 0, true, true, false],
        [4, 5, 5, true, true, false],
        [5, 9, 5, true, true, false],
        [6, 5, 0, true, true, false],
        [7, 5, 5, true, true, false],
        [9, 1, 5, true, true, false]
      ],
      "branches": [
        [7, 1, 7, 10, 5, 5]
      ]
    }]
  }]
}"#;
        let _ = fs::write(dir.join("cov.json"), llvm_json);

        let strict_rep = evaluate_diff_coverage(
            &dir,
            &DiffCoverageOptions {
                base: Some(String::from("HEAD")),
                reports: vec![PathBuf::from("cov.json")],
                min_pct: 100.0,
                files: vec![String::from("src/lib.rs")],
                ignore_rust_try_regions: false,
                check_branches: true,
            },
        );
        assert!(!strict_rep.ok);
        assert_ne!(strict_rep.uncovered_lines, Vec::<String>::new());
        assert_ne!(strict_rep.uncovered_branches, Vec::<String>::new());
        assert!(
            strict_rep
                .format_text()
                .contains("changed line is uncovered")
        );
        assert!(
            strict_rep
                .format_text()
                .contains("changed branch is uncovered")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn diff_coverage_honors_ignore_rust_try_regions_and_rejects_invalid_json() {
        let dir = temp_repo("try-regions");
        let _ = fs::create_dir_all(dir.join("src"));
        let _ = fs::write(dir.join("src/lib.rs"), "pub fn old() -> i32 { 1 }\n");
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-q", "-m", "init"]);
        let new_src = "\
pub fn old() -> i32 { 1 }
pub fn run(x: Result<i32, &'static str>) -> Result<i32, &'static str> {
    let a = x?;
    let b = multi(
        a,
    )?;
    Ok(a + b)
}
fn multi(v: i32) -> Result<i32, &'static str> { Ok(v) }
";
        let _ = fs::write(dir.join("src/lib.rs"), new_src);
        let llvm_json = r#"{"data":[{"files":[{"filename":"src/lib.rs","segments":[[2,1,5,true,true,false],[3,5,5,true,true,false],[3,14,0,true,true,false],[4,5,5,true,true,false],[5,9,5,true,true,false],[6,5,0,true,true,false],[7,5,5,true,true,false],[9,1,5,true,true,false]],"branches":[[7,1,7,10,5,5]]}]}]}"#;
        let _ = fs::write(dir.join("cov.json"), llvm_json);

        let try_rep = evaluate_diff_coverage(
            &dir,
            &DiffCoverageOptions {
                base: Some(String::from("HEAD")),
                reports: vec![PathBuf::from("cov.json")],
                min_pct: 100.0,
                files: vec![],
                ignore_rust_try_regions: true,
                check_branches: true,
            },
        );
        assert!(try_rep.ok, "{:?}", try_rep.problems);
        assert!(try_rep.format_text().contains("diff-coverage: green:"));
        assert!(try_rep.to_json().contains("\"ok\":true"));

        let _ = fs::write(
            dir.join("lcov_try.info"),
            "SF:src/lib.rs\nDA:2,1\nDA:3,1\nBRDA:3,0,0,1\nBRDA:3,0,1,0\nDA:4,1\nDA:5,1\nDA:6,0\nBRDA:6,0,0,0\nDA:7,1\nDA:9,1\nend_of_record\n",
        );
        let lcov_try_ok = evaluate_diff_coverage(
            &dir,
            &DiffCoverageOptions {
                base: Some(String::from("HEAD")),
                reports: vec![PathBuf::from("lcov_try.info")],
                min_pct: 100.0,
                files: vec![],
                ignore_rust_try_regions: true,
                check_branches: true,
            },
        );
        assert!(lcov_try_ok.ok, "{:?}", lcov_try_ok.problems);

        let _ = fs::write(dir.join("bad.json"), "{broken");
        assert!(
            !evaluate_diff_coverage(
                &dir,
                &DiffCoverageOptions {
                    reports: vec![PathBuf::from("bad.json")],
                    ..DiffCoverageOptions::default()
                }
            )
            .ok
        );
        let _ = fs::write(dir.join("nodata.json"), "{\"other\":1}");
        assert!(
            !evaluate_diff_coverage(
                &dir,
                &DiffCoverageOptions {
                    reports: vec![PathBuf::from("nodata.json")],
                    ..DiffCoverageOptions::default()
                }
            )
            .ok
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn diff_coverage_handles_cobertura_branches_malformed_llvm_and_uncovered_closing_try() {
        let dir = temp_repo("edge-cov");
        let _ = fs::create_dir_all(dir.join("src"));
        let _ = fs::write(dir.join("src/lib.rs"), "pub fn base() -> i32 { 0 }\n");
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-q", "-m", "init"]);
        let src = "\
)?;
pub fn run(x: Result<i32, &'static str>) -> Result<i32, &'static str> {
    let done = 1;
    let b = multi(
        done,
    )?;
    if done > 0 { Ok(b) } else { Ok(0) }
}
fn multi(v: i32) -> Result<i32, &'static str> { Ok(v) }
";
        let _ = fs::write(dir.join("src/lib.rs"), src);

        let mut tallies = BTreeMap::new();
        let noisy_llvm = r#"{"data":[{},{"files":[{},{"filename":"src/lib.rs"},{"filename":"src/lib.rs","segments":["bad",[1,2],["x",1,1,true,true,false],[1,1,0,false,true,false],[1,1,0,true,true,false],[3,5,0,true,true,false],[4,5,0,true,true,false],[6,5,0,true,true,false]],"branches":["bad",[1,2],["x",0,0,0,1,0]]}]}]}"#;
        assert_eq!(
            parse_llvm_cov_json(noisy_llvm, &dir, true, &mut tallies),
            Ok(1)
        );

        let cob_xml = "\
<coverage><packages><package><classes><class filename=\"src/lib.rs\"><lines>\
<line number=\"1\" hits=\"0\" branch=\"false\"/>\
<line number=\"4\" hits=\"0\" branch=\"false\"/>\
<line number=\"6\" hits=\"0\" branch=\"false\"/>\
<line number=\"7\" hits=\"1\" branch=\"true\" condition-coverage=\"50% (1/2)\"/>\
</lines></class></classes></package></packages></coverage>";
        let _ = fs::write(dir.join("cob.xml"), cob_xml);
        let mut cob_tallies = BTreeMap::new();
        assert_eq!(
            parse_any_coverage_report(cob_xml, &dir.join("cob.xml"), &dir, true, &mut cob_tallies),
            Ok(1)
        );
        let grp = CoverageGroup {
            key: String::from("core"),
            paths: vec![String::from("src/**")],
            line: None,
            branch: None,
            absolute: true,
        };
        let branch_items = collect_absolute_uncovered_items(&grp, &cob_tallies, "branch");
        assert!(branch_items.contains(&String::from("src/lib.rs:7")));

        let cob_diff = evaluate_diff_coverage(
            &dir,
            &DiffCoverageOptions {
                base: Some(String::from("HEAD")),
                reports: vec![PathBuf::from("cob.xml")],
                min_pct: 100.0,
                files: vec![String::from("src/*.rs")],
                ignore_rust_try_regions: true,
                check_branches: true,
            },
        );
        assert!(!cob_diff.ok);
        assert!(
            cob_diff
                .uncovered_lines
                .contains(&String::from("src/lib.rs:6"))
        );
        assert!(
            cob_diff
                .uncovered_branches
                .contains(&String::from("src/lib.rs:7"))
        );

        let _ = fs::write(dir.join("bad_utf8.lcov"), [0xff, 0xfe]);
        let bad_utf8_diff = evaluate_diff_coverage(
            &dir,
            &DiffCoverageOptions {
                base: Some(String::from("HEAD")),
                reports: vec![PathBuf::from("bad_utf8.lcov")],
                min_pct: 100.0,
                files: vec![],
                ignore_rust_try_regions: true,
                check_branches: false,
            },
        );
        assert!(!bad_utf8_diff.ok);
        assert!(
            bad_utf8_diff
                .problems
                .iter()
                .any(|p| p.contains("bad_utf8.lcov"))
        );

        let empty_scope_diff = evaluate_diff_coverage(
            &dir,
            &DiffCoverageOptions {
                base: Some(String::from("HEAD")),
                reports: vec![PathBuf::from("cob.xml")],
                min_pct: 100.0,
                files: vec![String::from("src/unmatched.rs")],
                ignore_rust_try_regions: true,
                check_branches: false,
            },
        );
        assert!(empty_scope_diff.ok);
        assert_eq!(empty_scope_diff.executable_changed_lines, 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn llvm_cov_segments_propagate_across_interior_lines_and_stop_on_uncounted_segment() {
        let dir = temp_repo("llvm-interior");
        let _ = fs::create_dir_all(dir.join("src"));
        let _ = fs::write(
            dir.join("src/lib.rs"),
            "pub fn live() -> i32 {\n    1\n}\n\npub fn dead(x: i32) -> i32 {\n    let a = x + 1;\n    let b = a * 2;\n    b\n}\n",
        );
        let _ = fs::write(dir.join("src/other.rs"), "pub fn o() -> i32 { 1 }\n");
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-q", "-m", "init"]);

        let _ = fs::write(
            dir.join("src/lib.rs"),
            "pub fn live() -> i32 {\n    1\n}\n\npub fn dead(x: i32) -> i32 {\n    let a = x + 1;\n    let b = a * 3;\n    b\n}\n",
        );
        let _ = fs::write(dir.join("src/other.rs"), "pub fn o() -> i32 { 2 }\n");
        let llvm_json = r#"{"data":[{"files":[{"filename":"src/lib.rs","segments":[[0,1,1,true,true,false],[1,1,4,true,true,false],[2,1,4,true,false,false],[3,2,0,false,false,false],[5,1,0,true,true,false],[9,2,0,false,false,false]]}]}]}"#;
        let _ = fs::write(dir.join("cov.json"), llvm_json);

        let rep = evaluate_diff_coverage(
            &dir,
            &DiffCoverageOptions {
                base: Some(String::from("HEAD")),
                reports: vec![PathBuf::from("cov.json")],
                min_pct: 100.0,
                files: vec![],
                ignore_rust_try_regions: true,
                check_branches: false,
            },
        );
        assert!(!rep.ok);
        assert_eq!(rep.executable_changed_lines, 1);
        assert_eq!(rep.covered_lines, 0);
        assert!(rep.line_pct < 0.01);
        assert_eq!(rep.uncovered_lines, vec![String::from("src/lib.rs:7")]);

        let mut tallies = BTreeMap::new();
        assert_eq!(
            parse_llvm_cov_json(llvm_json, &dir, true, &mut tallies),
            Ok(1)
        );
        let t = &tallies["src/lib.rs"];
        assert_eq!(t.line_hits.get("2").copied(), Some(true));
        assert_eq!(t.line_hits.get("4").copied(), None);
        assert_eq!(t.line_hits.get("6").copied(), Some(false));
        assert_eq!(t.line_hits.get("7").copied(), Some(false));
        assert_eq!(t.line_hits.get("8").copied(), Some(false));

        let mix_group = CoverageGroup {
            key: String::from("mix"),
            paths: vec![String::from("src/**")],
            absolute: true,
            line: None,
            branch: None,
        };
        let mut mix_tally = FileTally::default();
        mix_tally.record_line("1", true);
        mix_tally.record_line("2", false);
        mix_tally.record_branch("1", "b0", true);
        mix_tally.record_branch("2", "b0", false);
        mix_tally.record_branch_counts("3", 2, 2);
        mix_tally.record_branch_counts("4", 1, 2);
        let mut mix_map = BTreeMap::new();
        mix_map.insert(String::from("src/mix.rs"), mix_tally);
        let uncov_lines = collect_absolute_uncovered_items(&mix_group, &mix_map, "line");
        assert_eq!(uncov_lines, vec![String::from("src/mix.rs:2")]);
        let uncov_br = collect_absolute_uncovered_items(&mix_group, &mix_map, "branch");
        assert_eq!(
            uncov_br,
            vec![String::from("src/mix.rs:2"), String::from("src/mix.rs:4"),]
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
