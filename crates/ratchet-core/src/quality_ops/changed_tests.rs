#[allow(clippy::wildcard_imports)]
use super::*;
use crate::json::{JsonValue, parse_json};
use crate::toml::{TomlValue, parse_toml};
use crate::workspace::{Ecosystem, WorkspaceGraph};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Default)]
pub struct ChangedTestsOptions {
    pub base: Option<String>,
    pub suites: Vec<String>,
    pub include_tier1: bool,
    pub list_only: bool,
    pub check_coverage: bool,
    pub max_unmapped: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct ChangedTestsReport {
    pub ok: bool,
    pub base: Option<String>,
    pub changed_files: Vec<String>,
    pub impacted_tests: Vec<String>,
    pub unmapped_tests: Vec<String>,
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
        for u in &self.unmapped_tests {
            let _ = writeln!(out, "unmapped: {u}");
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
            (
                String::from("unmapped_tests"),
                json_strings(&self.unmapped_tests),
            ),
            (String::from("messages"), json_strings(&self.messages)),
        ])
        .to_json()
    }
}

#[must_use]
pub fn find_unmapped_tests(root: &Path, all_files: &[String]) -> Vec<String> {
    let all_tests: BTreeSet<String> = all_files
        .iter()
        .filter(|p| is_test_file_heuristic(p))
        .cloned()
        .collect();
    if all_tests.is_empty() {
        return Vec::new();
    }
    let product_files: Vec<String> = all_files
        .iter()
        .filter(|p| {
            SOURCE_SUFFIXES.iter().any(|ext| p.ends_with(ext)) && !is_test_file_heuristic(p)
        })
        .cloned()
        .collect();
    let mut reachable: BTreeSet<String> =
        map_changed_files_to_tests(root, &product_files, all_files)
            .into_iter()
            .collect();
    let cfg_suites = load_config_suites(root);
    let binding = fs::read_to_string(root.join(BINDING_REL)).unwrap_or_default();
    let suites = if cfg_suites.is_empty() {
        parse_binding_suites(&binding)
    } else {
        cfg_suites
    };
    for test_path in &all_tests {
        if suites.iter().any(|s| matches_any_glob(test_path, &s.globs)) {
            reachable.insert(test_path.clone());
        }
    }
    all_tests.difference(&reachable).cloned().collect()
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

pub(super) fn pkg_src_prefix(pkg_root: &str) -> String {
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

fn load_config_suites(root: &Path) -> Vec<BindingSuiteRow> {
    let Ok(cfg) = crate::RatchetConfig::load(&root.join(crate::CONFIG_FILENAME)) else {
        return Vec::new();
    };
    cfg.suites
        .into_iter()
        .filter(|s| !s.name.is_empty())
        .map(|s| {
            let globs = if s.paths.is_empty() {
                vec![
                    String::from("tests/**"),
                    String::from("src/**"),
                    String::from("crates/**"),
                ]
            } else {
                s.paths
            };
            let gate = s.gate.unwrap_or_else(|| s.name.clone());
            let run_files = s
                .run_files
                .or_else(|| (!s.command.trim().is_empty()).then_some(s.command));
            BindingSuiteRow {
                name: s.name,
                gate,
                globs,
                run_files,
            }
        })
        .collect()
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

pub(super) fn build_batched_cargo_test_args(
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
pub fn run_changed_tests(root: &Path, options: &ChangedTestsOptions) -> ChangedTestsReport {
    let Some(base_ref) = resolve_base_commit(root, options.base.as_deref()) else {
        return ChangedTestsReport {
            ok: true,
            base: None,
            changed_files: Vec::new(),
            impacted_tests: Vec::new(),
            unmapped_tests: Vec::new(),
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
    let cfg_suites = load_config_suites(root);
    let using_config = !cfg_suites.is_empty();
    let suites = if using_config {
        cfg_suites
    } else {
        parse_binding_suites(&binding)
    };
    let suite_source = if using_config {
        crate::CONFIG_FILENAME
    } else {
        BINDING_REL
    };
    if !suites.is_empty() {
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
    }
    if !binding.is_empty() {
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
            unmapped_tests: Vec::new(),
            messages: vec![format!(
                "changed_tests: red: {suite_source}: {}",
                clashes.join("; ")
            )],
        };
    }
    let unmapped_tests = if options.check_coverage {
        find_unmapped_tests(root, &all_files)
    } else {
        Vec::new()
    };
    let coverage_over = options
        .max_unmapped
        .is_some_and(|max| options.check_coverage && unmapped_tests.len() > max);
    if options.list_only || suites.is_empty() {
        let impacted_vec: Vec<String> = impacted.into_iter().collect();
        let mut messages = vec![if impacted_vec.is_empty() {
            String::from("changed_tests: green: no impacted test files found")
        } else {
            format!(
                "changed_tests: green: {} impacted test file(s)",
                impacted_vec.len()
            )
        }];
        if coverage_over && let Some(max) = options.max_unmapped {
            messages.push(format!(
                "changed_tests: red: {} unmapped test file(s) exceed ceiling --max-unmapped {max}",
                unmapped_tests.len()
            ));
        }
        return ChangedTestsReport {
            ok: !coverage_over,
            base: Some(base_ref),
            changed_files: changed,
            impacted_tests: impacted_vec,
            unmapped_tests,
            messages,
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
                unmapped_tests,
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
    if coverage_over && let Some(max) = options.max_unmapped {
        all_ok = false;
        messages.push(format!(
            "changed_tests: red: {} unmapped test file(s) exceed ceiling --max-unmapped {max}",
            unmapped_tests.len()
        ));
    }
    ChangedTestsReport {
        ok: all_ok,
        base: Some(base_ref),
        changed_files: changed,
        impacted_tests: impacted_vec,
        unmapped_tests,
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

pub(super) fn read_recorded_test_floor(root: &Path) -> Option<i64> {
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

pub(super) fn write_test_floor(root: &Path, new_floor: i64) {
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

pub(super) fn find_retirement_authority(root: &Path, base: &str) -> Option<(String, String)> {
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

#[derive(Default)]
struct JunitSliceAcc {
    matched: usize,
    passed: usize,
    skipped: usize,
    allowed_skipped: usize,
    failures: Vec<String>,
    unexpected_skipped: Vec<String>,
    cur: Option<CurCase>,
}

fn start_junit_testcase(
    attrs: &BTreeMap<String, String>,
    patterns: &[String],
    acc: &mut JunitSliceAcc,
) {
    let fields = [
        attrs.get("file").cloned().unwrap_or_default(),
        attrs.get("classname").cloned().unwrap_or_default(),
        attrs.get("name").cloned().unwrap_or_default(),
    ];
    if !patterns.is_empty()
        && !patterns
            .iter()
            .any(|p| fields.iter().any(|f| f.contains(p.as_str())))
    {
        return;
    }
    acc.matched += 1;
    let label = fields
        .iter()
        .filter(|s| !s.is_empty())
        .cloned()
        .collect::<Vec<_>>()
        .join(" :: ");
    acc.cur = Some(CurCase {
        label,
        fields,
        outcome: "pass",
        msg: String::new(),
        sk_txt: String::new(),
        in_sk: false,
    });
}

fn finish_junit_testcase(
    options: &JunitSliceOptions,
    allow_skipped: bool,
    acc: &mut JunitSliceAcc,
) {
    let Some(c) = acc.cur.take() else {
        return;
    };
    match c.outcome {
        "fail" => acc.failures.push(if c.msg.is_empty() {
            c.label
        } else {
            format!("{}: {}", c.label, c.msg)
        }),
        "skipped" => {
            acc.skipped += 1;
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
                acc.allowed_skipped += 1;
            } else {
                let detail = if reason.is_empty() {
                    format!("{}: skipped", c.label)
                } else {
                    format!("{}: skipped ({reason})", c.label)
                };
                acc.unexpected_skipped.push(detail.clone());
                acc.failures.push(detail);
            }
        }
        _ => acc.passed += 1,
    }
}

fn handle_junit_event(
    ev: &XmlEvent,
    options: &JunitSliceOptions,
    patterns: &[String],
    allow_skipped: bool,
    acc: &mut JunitSliceAcc,
) {
    match ev {
        XmlEvent::Start { name, attrs } if name == "testcase" => {
            start_junit_testcase(attrs, patterns, acc);
        }
        XmlEvent::Start { name, attrs } if name == "failure" || name == "error" => {
            if let Some(c) = acc.cur.as_mut() {
                c.outcome = "fail";
                c.msg.clear();
                c.msg
                    .push_str(attrs.get("message").map_or("", String::as_str).trim());
            }
        }
        XmlEvent::Start { name, attrs } if name == "skipped" => {
            if let Some(c) = acc.cur.as_mut()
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
            if let Some(c) = acc.cur.as_mut()
                && c.in_sk
            {
                c.sk_txt.push_str(t);
            }
        }
        XmlEvent::End(name) if name == "skipped" => {
            if let Some(c) = acc.cur.as_mut() {
                c.in_sk = false;
            }
        }
        XmlEvent::End(name) if name == "testcase" => {
            finish_junit_testcase(options, allow_skipped, acc);
        }
        _ => {}
    }
}

#[must_use]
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
    let mut acc = JunitSliceAcc::default();
    for ev in &events {
        handle_junit_event(ev, options, patterns, allow_skipped, &mut acc);
    }
    let ok = acc.matched > 0
        && if options.check_skipped {
            acc.unexpected_skipped.is_empty()
        } else {
            acc.failures.is_empty()
        };
    JunitSliceResult {
        ok,
        matched: acc.matched,
        passed: acc.passed,
        skipped: acc.skipped,
        allowed_skipped: acc.allowed_skipped,
        failures: acc.failures,
        unexpected_skipped: acc.unexpected_skipped,
        error: None,
    }
}
