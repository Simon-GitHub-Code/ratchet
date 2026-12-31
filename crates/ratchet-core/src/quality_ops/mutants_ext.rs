use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::json::{JsonValue, parse_json};
use crate::workspace::{Ecosystem, WorkspaceGraph, normalize_rel_path};

use super::lexer::{
    SourceLang, TokKind, is_product_exempt_test_path, lex_source, load_configured_test_globs,
};
use super::{
    MUTATION_REGISTER_REL, Mutant, MutationSurvivorsOptions, MutationSurvivorsReport,
    changed_mutation_scope, evaluate_mutation_survivors, git_changed_files, git_seen_files,
    has_ext_ci, hash_unit_lines, json_strings, lexical_normalize, merge_line_spans,
    mutation_unit_bounds, normalize_mutation_items, parse_mutation_register, parse_range_suffix,
    path_to_posix, resolve_base_commit, run_process_with_timeout, safe_atomic_write,
};

fn map_cargo_mutant_summary(summary: &str) -> &'static str {
    match summary {
        "CaughtMutant" => "killed",
        "MissedMutant" => "survived",
        "Timeout" => "timeout",
        "Unviable" => "unviable",
        "Skipped" => "skipped",
        _ => "undecided",
    }
}

fn read_span_line_col(span: Option<&JsonValue>) -> Option<((usize, usize), (usize, usize))> {
    let sp = span?;
    let st = sp.get("start")?;
    let en = sp.get("end").unwrap_or(st);
    let sl = usize::try_from(st.get("line")?.as_i64()?).ok()?;
    let sc = usize::try_from(st.get("column").and_then(JsonValue::as_i64).unwrap_or(1)).ok()?;
    let el = usize::try_from(
        en.get("line")
            .and_then(JsonValue::as_i64)
            .unwrap_or(st.get("line")?.as_i64()?),
    )
    .ok()?;
    let ec = usize::try_from(en.get("column").and_then(JsonValue::as_i64).unwrap_or(1)).ok()?;
    (sl > 0).then_some(((sl, sc), (el.max(sl), ec)))
}

#[must_use]
pub fn parse_cargo_mutants_outcomes_json(
    text: &str,
    root: &Path,
) -> Option<(Vec<Mutant>, Vec<String>)> {
    let trimmed = text.trim();
    if !trimmed.starts_with('{') {
        return None;
    }
    let parsed = parse_json(trimmed).ok()?;
    let outcomes = parsed.get("outcomes")?.as_array()?;
    let mut mutants = Vec::new();
    let mut problems = Vec::new();
    let mut cache: BTreeMap<String, String> = BTreeMap::new();

    for (idx, item) in outcomes.iter().enumerate() {
        let Some(scenario) = item.get("scenario").and_then(JsonValue::as_object) else {
            continue;
        };
        let Some((_, m_val)) = scenario.iter().find(|(k, _)| k == "Mutant") else {
            continue;
        };
        let Some(raw_file) = m_val
            .get("file")
            .and_then(JsonValue::as_str)
            .filter(|s| !s.is_empty())
        else {
            problems.push(format!("outcomes[{idx}]: missing Mutant.file"));
            continue;
        };
        let file_s = normalize_rel_path(raw_file);
        let genre = m_val
            .get("genre")
            .and_then(JsonValue::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("Unknown");
        let repl = m_val
            .get("replacement")
            .and_then(JsonValue::as_str)
            .unwrap_or("");
        let summary = item
            .get("summary")
            .and_then(JsonValue::as_str)
            .unwrap_or("Failure");
        let Some(((sl, sc), (el, ec))) = read_span_line_col(m_val.get("span")) else {
            problems.push(format!("outcomes[{idx}]: invalid Mutant.span"));
            continue;
        };
        let fn_span = m_val
            .get("function")
            .and_then(|f| read_span_line_col(f.get("span")));

        let src = cache
            .entry(file_s.clone())
            .or_insert_with(|| fs::read_to_string(root.join(&file_s)).unwrap_or_default());
        let src_lines: Vec<&str> = src.lines().collect();
        let (us, ue) = fn_span.map_or_else(
            || mutation_unit_bounds(&src_lines, sl),
            |((fsl, _), (fel, _))| (fsl.saturating_sub(1), fel),
        );
        let rel_start = sl.saturating_sub(us);
        let rel_end = el.saturating_sub(us);
        let collapsed: String = repl
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(60)
            .collect();
        mutants.push(Mutant {
            identity: format!("{file_s}:{genre}:{collapsed}@{rel_start}:{sc}-{rel_end}:{ec}"),
            status: String::from(map_cargo_mutant_summary(summary)),
            function_hash: hash_unit_lines(&src_lines, us, ue),
            killed_by: Vec::new(),
        });
    }
    Some((mutants, problems))
}

fn resolve_ts_imported_product_file(test_rel: &str, spec: &str, root: &Path) -> Option<String> {
    if !spec.starts_with('.') {
        return None;
    }
    let test_full = root.join(test_rel);
    let parent = test_full.parent()?;
    let joined = lexical_normalize(&parent.join(spec));
    let mut candidates = vec![joined.clone()];
    for ext in ["ts", "tsx", "js", "jsx", "mjs"] {
        candidates.push(joined.with_extension(ext));
        candidates.push(joined.join(format!("index.{ext}")));
    }
    let test_globs = load_configured_test_globs(root);
    for cand in candidates {
        if !cand.is_file() {
            continue;
        }
        if let Some(rel) = cand
            .strip_prefix(root)
            .ok()
            .map(|p| normalize_rel_path(&path_to_posix(p)))
            .filter(|r| !is_product_exempt_test_path(r, &test_globs))
        {
            return Some(rel);
        }
    }
    None
}

fn resolve_rust_paired_product(rel: &str, root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(stem_path) = rel
        .strip_suffix("_tests.rs")
        .or_else(|| rel.strip_suffix("_test.rs"))
    {
        let direct = format!("{stem_path}.rs");
        if root.join(&direct).is_file() {
            out.push(direct);
        }
        if let Some((pkg_prefix, test_tail)) = stem_path.split_once("/tests/") {
            let leaf = test_tail.rsplit_once('/').map_or(test_tail, |(_, n)| n);
            let src_cand = format!("{pkg_prefix}/src/{leaf}.rs");
            if root.join(&src_cand).is_file() {
                out.push(src_cand);
            }
        }
    } else if let Some(dir) = rel.strip_suffix("/tests.rs") {
        for cand_name in ["mod.rs", "lib.rs"] {
            let cand = format!("{dir}/{cand_name}");
            if root.join(&cand).is_file() {
                out.push(cand);
                break;
            }
        }
    } else if has_ext_ci(rel, "rs")
        && let Some((pkg_prefix, test_tail)) = rel.split_once("/tests/")
    {
        let stem = Path::new(test_tail)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        if !stem.is_empty() && stem != "main" && stem != "mod" {
            let src_cand = format!("{pkg_prefix}/src/{stem}.rs");
            if root.join(&src_cand).is_file() {
                out.push(src_cand);
            }
        }
    }
    out
}

fn resolve_other_paired_product(
    rel: &str,
    root: &Path,
    all_files: &[String],
    test_globs: &[String],
) -> Vec<String> {
    let mut out = Vec::new();
    let lower = rel.to_ascii_lowercase();
    if let Some(go_base) = rel.strip_suffix("_test.go") {
        let cand = format!("{go_base}.go");
        if root.join(&cand).is_file() {
            out.push(cand);
        }
        return out;
    }
    let fname = Path::new(rel)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    if has_ext_ci(rel, "py") {
        let stem = fname
            .strip_prefix("test_")
            .and_then(|s| s.strip_suffix(".py"))
            .or_else(|| fname.strip_suffix("_test.py"));
        if let Some(st) = stem {
            let target_name = format!("{st}.py");
            for cand in all_files {
                if (cand.ends_with(&format!("/{target_name}")) || cand == &target_name)
                    && !is_product_exempt_test_path(cand, test_globs)
                {
                    out.push(cand.clone());
                }
            }
        }
        return out;
    }
    if [
        ".test.ts",
        ".test.tsx",
        ".spec.ts",
        ".spec.tsx",
        ".test.js",
        ".test.jsx",
        ".spec.js",
        ".spec.jsx",
    ]
    .iter()
    .any(|suf| lower.ends_with(suf))
    {
        for suf in [
            ".test.ts",
            ".spec.ts",
            ".test.tsx",
            ".spec.tsx",
            ".test.js",
            ".spec.js",
            ".test.jsx",
            ".spec.jsx",
        ] {
            if let Some(prefix) = rel.strip_suffix(suf) {
                let ext = suf.rsplit_once('.').map_or("ts", |(_, e)| e);
                let colocated = format!("{prefix}.{ext}");
                if root.join(&colocated).is_file()
                    && !is_product_exempt_test_path(&colocated, test_globs)
                {
                    out.push(colocated);
                }
            }
        }
        if let Ok(src) = fs::read_to_string(root.join(rel)) {
            let toks = lex_source(SourceLang::TsJs, &src);
            for w in toks.windows(2) {
                if w[0].text == "from" && w[1].kind == TokKind::Literal {
                    let spec = w[1].text.trim_matches(['"', '\'', '`']);
                    if let Some(resolved) = resolve_ts_imported_product_file(rel, spec, root) {
                        out.push(resolved);
                    }
                }
            }
        }
    }
    out
}

#[must_use]
pub fn discover_paired_product_targets(
    root: &Path,
    changed_files: &[String],
    all_files: &[String],
    with_line_ranges: bool,
) -> Vec<String> {
    let test_globs = load_configured_test_globs(root);
    let mut targets = BTreeSet::new();
    for raw in changed_files {
        let rel = normalize_rel_path(raw);
        if !is_product_exempt_test_path(&rel, &test_globs) {
            continue;
        }
        for found in resolve_rust_paired_product(&rel, root) {
            if !is_product_exempt_test_path(&found, &test_globs) {
                targets.insert(found);
            }
        }
        for found in resolve_other_paired_product(&rel, root, all_files, &test_globs) {
            targets.insert(found);
        }
    }
    let mut out = Vec::new();
    for rel in targets {
        if with_line_ranges {
            let count = fs::read_to_string(root.join(&rel))
                .unwrap_or_default()
                .lines()
                .count();
            if count > 0 {
                out.push(format!("{rel}:1-{count}"));
            }
        } else {
            out.push(rel);
        }
    }
    out
}

#[must_use]
pub fn clamp_effective_shards(
    requested_shards: usize,
    work_units: usize,
    min_per_shard: usize,
) -> usize {
    if requested_shards <= 1 || min_per_shard <= 1 {
        return requested_shards.max(1);
    }
    if work_units == 0 {
        return 1;
    }
    let needed = work_units.div_ceil(min_per_shard).max(1);
    requested_shards.min(needed)
}

#[must_use]
pub fn compute_escalation_stages(root: &Path, packages: &[String]) -> Vec<Vec<String>> {
    if packages.is_empty() {
        return vec![Vec::new()];
    }
    let ws = WorkspaceGraph::discover(root);
    let has_integration = packages.iter().any(|pkg_name| {
        ws.package_by_name(pkg_name).is_some_and(|pkg| {
            let tests_dir = if pkg.root == "." {
                root.join("tests")
            } else {
                root.join(&pkg.root).join("tests")
            };
            tests_dir.join("integration.rs").is_file()
                || tests_dir.join("integration").join("main.rs").is_file()
        })
    });
    let mut stages = vec![vec![String::from("--lib")]];
    if has_integration {
        stages.push(vec![String::from("--test"), String::from("integration")]);
    }
    stages.push(Vec::new());
    stages
}

fn build_hunk_unified_diff(root: &Path, items: &[String]) -> (Vec<String>, String) {
    let reg_files: BTreeSet<String> = fs::read_to_string(root.join(MUTATION_REGISTER_REL))
        .ok()
        .map(|t| {
            parse_mutation_register(&t)
                .0
                .into_iter()
                .filter_map(|e| e.identity.split(':').next().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();

    let mut by_file: BTreeMap<String, Vec<Option<(usize, usize)>>> = BTreeMap::new();
    for item in items {
        if let Some((p, s, e)) = parse_range_suffix(item) {
            by_file
                .entry(normalize_rel_path(p))
                .or_default()
                .push(Some((s.min(e), s.max(e))));
        } else {
            by_file
                .entry(normalize_rel_path(item))
                .or_default()
                .push(None);
        }
    }

    let mut expanded_ranges = Vec::new();
    let mut diff_out = String::new();
    for (rel, raw_spans) in by_file {
        let Ok(text) = fs::read_to_string(root.join(&rel)) else {
            continue;
        };
        let flines: Vec<&str> = text.lines().collect();
        if flines.is_empty() {
            continue;
        }
        let mut spans: Vec<(usize, usize)> = raw_spans
            .into_iter()
            .map(|sp| sp.unwrap_or((1, flines.len())))
            .collect();
        if reg_files.contains(&rel) {
            let mut extra = Vec::new();
            for &(s, e) in &spans {
                let (us0, ue0) = mutation_unit_bounds(&flines, s);
                let (us1, ue1) = mutation_unit_bounds(&flines, e);
                extra.push((us0 + 1, ue0.max(1)));
                extra.push((us1 + 1, ue1.max(1)));
            }
            spans.extend(extra);
        }
        let clamped: Vec<(usize, usize)> = spans
            .into_iter()
            .filter_map(|(s, e)| {
                let lo = s.max(1);
                let hi = e.min(flines.len());
                (lo <= hi).then_some((lo, hi))
            })
            .collect();
        let merged = merge_line_spans(clamped);
        if merged.is_empty() {
            continue;
        }
        let _ = writeln!(
            diff_out,
            "diff --git a/{rel} b/{rel}\n--- a/{rel}\n+++ b/{rel}"
        );
        for (lo, hi) in merged {
            expanded_ranges.push(format!("{rel}:{lo}-{hi}"));
            let cnt = hi - lo + 1;
            let _ = writeln!(diff_out, "@@ -{lo},0 +{lo},{cnt} @@");
            for ln in lo..=hi {
                let _ = writeln!(diff_out, "+{}", flines[ln - 1]);
            }
        }
    }
    (expanded_ranges, diff_out)
}

#[derive(Debug, Clone)]
pub struct MutateHunksOptions {
    pub base: Option<String>,
    pub items: Vec<String>,
    pub includes: Vec<String>,
    pub excludes: Vec<String>,
    pub include_paired_tests: bool,
    pub shard_index: usize,
    pub shard_total: usize,
    pub min_per_shard: usize,
    pub out_diff: Option<PathBuf>,
    pub out_ranges: Option<PathBuf>,
    pub outcomes_path: Option<PathBuf>,
    pub run_mutants_bin: Option<String>,
}

impl Default for MutateHunksOptions {
    fn default() -> Self {
        Self {
            base: None,
            items: Vec::new(),
            includes: Vec::new(),
            excludes: Vec::new(),
            include_paired_tests: false,
            shard_index: 1,
            shard_total: 1,
            min_per_shard: 12,
            out_diff: None,
            out_ranges: None,
            outcomes_path: None,
            run_mutants_bin: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct MutateHunksReport {
    pub ok: bool,
    pub idle: bool,
    pub requested_shards: usize,
    pub effective_shards: usize,
    pub packages: Vec<String>,
    pub ranges: Vec<String>,
    pub paired_targets: Vec<String>,
    pub stages: Vec<Vec<String>>,
    pub diff_text: String,
    pub survivors: Option<MutationSurvivorsReport>,
    pub problems: Vec<String>,
}

impl MutateHunksReport {
    #[must_use]
    pub fn format_text(&self) -> String {
        let mut out = String::new();
        if self.idle {
            let _ = writeln!(
                out,
                "mutate-hunks: green: shard {}/{} idle (clamped to {} effective shard(s))",
                self.requested_shards.min(self.effective_shards + 1),
                self.requested_shards,
                self.effective_shards
            );
            return out;
        }
        let _ = writeln!(
            out,
            "mutate-hunks: {} range(s) across {} package(s), effective shards {}, {} escalation stage(s)",
            self.ranges.len(),
            self.packages.len(),
            self.effective_shards,
            self.stages.len()
        );
        for r in &self.ranges {
            let _ = writeln!(out, "{r}");
        }
        if let Some(ref surv) = self.survivors {
            out.push_str(&surv.format_text());
        } else if self.problems.is_empty() {
            let _ = writeln!(out, "mutate-hunks: green");
        } else {
            for p in &self.problems {
                let _ = writeln!(out, "mutate-hunks: red: {p}");
            }
        }
        out
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        let stages_json: Vec<JsonValue> = self.stages.iter().map(|st| json_strings(st)).collect();
        JsonValue::Object(vec![
            (String::from("ok"), JsonValue::Bool(self.ok)),
            (String::from("idle"), JsonValue::Bool(self.idle)),
            (
                String::from("requested_shards"),
                JsonValue::U64(self.requested_shards as u64),
            ),
            (
                String::from("effective_shards"),
                JsonValue::U64(self.effective_shards as u64),
            ),
            (String::from("packages"), json_strings(&self.packages)),
            (String::from("ranges"), json_strings(&self.ranges)),
            (
                String::from("paired_targets"),
                json_strings(&self.paired_targets),
            ),
            (String::from("stages"), JsonValue::Array(stages_json)),
            (String::from("problems"), json_strings(&self.problems)),
        ])
        .to_json()
    }
}

pub(crate) fn collect_hunk_mutation_items(
    root: &Path,
    base: Option<&str>,
    explicit_items: &[String],
    include_paired_tests: bool,
    hunk_scoped: bool,
) -> (Vec<String>, Vec<String>) {
    let test_globs = load_configured_test_globs(root);
    let mut raw_items: Vec<String> = if explicit_items.is_empty() {
        changed_mutation_scope(root, base, hunk_scoped)
    } else {
        explicit_items.to_vec()
    };
    raw_items.retain(|entry| {
        let path = parse_range_suffix(entry).map_or(entry.as_str(), |(p, _, _)| p);
        SourceLang::from_path(path).is_some() && !is_product_exempt_test_path(path, &test_globs)
    });

    let mut paired = Vec::new();
    if include_paired_tests && let Some(base_ref) = resolve_base_commit(root, base) {
        let changed = git_changed_files(root, &base_ref);
        let all_files = git_seen_files(root);
        paired = discover_paired_product_targets(root, &changed, &all_files, hunk_scoped);
        raw_items.extend(paired.clone());
    }
    (raw_items, paired)
}

fn write_optional_hunk_outputs(
    root: &Path,
    options: &MutateHunksOptions,
    diff_text: &str,
    ranges: &[String],
) {
    if let Some(ref dp) = options.out_diff {
        let target = if dp.is_absolute() {
            dp.clone()
        } else {
            root.join(dp)
        };
        let _ = safe_atomic_write(&target, diff_text);
    }
    if let Some(ref rp) = options.out_ranges {
        let target = if rp.is_absolute() {
            rp.clone()
        } else {
            root.join(rp)
        };
        let content = if ranges.is_empty() {
            String::new()
        } else {
            format!("{}\n", ranges.join("\n"))
        };
        let _ = safe_atomic_write(&target, &content);
    }
}

#[must_use]
pub fn plan_or_run_mutate_hunks(root: &Path, options: &MutateHunksOptions) -> MutateHunksReport {
    let (raw_items, paired_targets) = collect_hunk_mutation_items(
        root,
        options.base.as_deref(),
        &options.items,
        options.include_paired_tests,
        true,
    );
    let normalized = normalize_mutation_items(&raw_items, &options.includes, &options.excludes);
    let work_lines: usize = normalized
        .iter()
        .map(|it| parse_range_suffix(it).map_or(10, |(_, s, e)| e.saturating_sub(s) + 1))
        .sum();
    let effective_shards =
        clamp_effective_shards(options.shard_total, work_lines, options.min_per_shard)
            .min(normalized.len().max(1));
    if options.shard_index > effective_shards {
        return MutateHunksReport {
            ok: true,
            idle: true,
            requested_shards: options.shard_total,
            effective_shards,
            packages: Vec::new(),
            ranges: Vec::new(),
            paired_targets,
            stages: Vec::new(),
            diff_text: String::new(),
            survivors: None,
            problems: Vec::new(),
        };
    }

    let sliced: Vec<String> = normalized
        .into_iter()
        .enumerate()
        .filter(|(idx, _)| (idx % effective_shards) + 1 == options.shard_index)
        .map(|(_, s)| s)
        .collect();
    let (ranges, diff_text) = build_hunk_unified_diff(root, &sliced);
    write_optional_hunk_outputs(root, options, &diff_text, &ranges);

    let all_files = git_seen_files(root);
    let ws = WorkspaceGraph::discover_from_files(root, &all_files);
    let mut pkg_set = BTreeSet::new();
    for item in &ranges {
        let path = parse_range_suffix(item).map_or(item.as_str(), |(p, _, _)| p);
        for owner in ws
            .owner_packages(path)
            .into_iter()
            .filter(|o| o.ecosystem == Ecosystem::Cargo)
        {
            pkg_set.insert(owner.name.clone());
        }
    }
    let packages: Vec<String> = pkg_set.into_iter().collect();
    let stages = compute_escalation_stages(root, &packages);

    let mut problems = Vec::new();
    let mut survivors = None;
    if let Some(ref bin) = options.run_mutants_bin
        && !ranges.is_empty()
        && let Err(err) = execute_escalated_mutants(
            root,
            bin,
            &packages,
            &diff_text,
            &stages,
            options.outcomes_path.is_some(),
        )
    {
        problems.push(err);
    }
    if let Some(ref op) = options.outcomes_path {
        let surv = evaluate_mutation_survivors(
            root,
            &MutationSurvivorsOptions {
                tool: Some(String::from("cargo-mutants")),
                mutants_path: Some(op.clone()),
                mutants_stdin: None,
                register_path: None,
                only: ranges.clone(),
                black_box_prefixes: Vec::new(),
                min_black_box_kill_rate: None,
            },
        );
        if !surv.ok {
            problems.extend(surv.problems.clone());
        }
        survivors = Some(surv);
    }

    MutateHunksReport {
        ok: problems.is_empty(),
        idle: false,
        requested_shards: options.shard_total,
        effective_shards,
        packages,
        ranges,
        paired_targets,
        stages,
        diff_text,
        survivors,
        problems,
    }
}

fn execute_escalated_mutants(
    root: &Path,
    bin: &str,
    packages: &[String],
    diff_text: &str,
    stages: &[Vec<String>],
    has_outcomes: bool,
) -> Result<(), String> {
    static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp_dir = std::env::temp_dir().join(format!("ratchet-mutate-{}-{seq}", std::process::id()));
    let _ = fs::create_dir_all(&tmp_dir);
    let diff_file = tmp_dir.join("hunks.diff");
    let _ = fs::write(&diff_file, diff_text);
    let mut last_exit: Option<i32> = None;
    for stage in stages {
        let mut argv = vec![
            bin.to_owned(),
            String::from("--in-diff"),
            diff_file.to_string_lossy().into_owned(),
        ];
        for pkg in packages {
            argv.push(String::from("-p"));
            argv.push(pkg.clone());
        }
        if !stage.is_empty() {
            argv.push(String::from("--"));
            argv.extend(stage.iter().cloned());
        }
        let res = run_process_with_timeout(&argv, root, None, Duration::from_secs(300), &[]);
        match res {
            Ok(out) if out.exit_code == Some(0) && !out.timed_out => {
                let _ = fs::remove_dir_all(&tmp_dir);
                return Ok(());
            }
            Ok(out) if matches!(out.exit_code, Some(2 | 3)) && !out.timed_out => {
                last_exit = out.exit_code;
            }
            Ok(out) => {
                let _ = fs::remove_dir_all(&tmp_dir);
                return Err(format!(
                    "mutants runner failed with exit {:?}",
                    out.exit_code
                ));
            }
            Err(e) => {
                let _ = fs::remove_dir_all(&tmp_dir);
                return Err(e);
            }
        }
    }
    let _ = fs::remove_dir_all(&tmp_dir);
    if !has_outcomes && let Some(code) = last_exit {
        return Err(format!(
            "mutants runner reported survivors or timeouts (exit {code})"
        ));
    }
    Ok(())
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
        let dir = std::env::temp_dir().join(format!("rq-mext-{tag}-{}-{ns}", std::process::id()));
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
    fn parses_cargo_mutants_outcomes_json() {
        let dir = temp_repo("outcomes");
        let _ = fs::create_dir_all(dir.join("crates/demo/src"));
        let _ = fs::write(
            dir.join("crates/demo/src/calc.rs"),
            "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n",
        );
        let outcomes = r#"{"outcomes":[{"scenario":"Baseline","summary":"Success"},{"scenario":{"Mutant":{"file":"crates/demo/src/calc.rs","genre":"FnValue","replacement":"0","function":{"span":{"start":{"line":1,"column":1},"end":{"line":3,"column":2}}},"span":{"start":{"line":2,"column":5},"end":{"line":2,"column":10}}}},"summary":"CaughtMutant"},{"scenario":{"Mutant":{"file":"crates/demo/src/calc.rs","genre":"BinaryOp","replacement":"-","span":{"start":{"line":2,"column":7},"end":{"line":2,"column":8}}}},"summary":"Timeout"},{"scenario":{"Mutant":{"file":"crates/demo/src/calc.rs","genre":"BinaryOp","replacement":"*","span":{"start":{"line":2,"column":7},"end":{"line":2,"column":8}}}},"summary":"MissedMutant"},{"scenario":{"Mutant":{"file":"crates/demo/src/calc.rs","genre":"BinaryOp","replacement":"/","span":{"start":{"line":2,"column":7},"end":{"line":2,"column":8}}}},"summary":"Unviable"},{"scenario":{"Mutant":{"file":"crates/demo/src/calc.rs","genre":"BinaryOp","replacement":"%","span":{"start":{"line":2,"column":7},"end":{"line":2,"column":8}}}},"summary":"Skipped"},{"scenario":{"Mutant":{"file":"crates/demo/src/calc.rs","genre":"BinaryOp","replacement":"^","span":{"start":{"line":2,"column":7},"end":{"line":2,"column":8}}}},"summary":"Failure"},{"scenario":{"Mutant":{"file":""}},"summary":"Unviable"},{"scenario":{"Mutant":{"file":"crates/demo/src/calc.rs"}},"summary":"Skipped"}]}"#;
        let parsed = parse_cargo_mutants_outcomes_json(outcomes, &dir);
        assert!(parsed.is_some());
        let (muts, probs) = parsed.unwrap_or_default();
        assert_eq!(muts.len(), 6);
        assert_eq!(probs.len(), 2);
        assert_eq!(muts[0].status, "killed");
        assert_eq!(muts[1].status, "timeout");
        assert_eq!(muts[2].status, "survived");
        assert_eq!(muts[3].status, "unviable");
        assert_eq!(muts[4].status, "skipped");
        assert_eq!(muts[5].status, "undecided");
        assert!(parse_cargo_mutants_outcomes_json("not-json", &dir).is_none());
        let other_scen =
            parse_cargo_mutants_outcomes_json(r#"{"outcomes":[{"scenario":{"Other":{}}}]}"#, &dir);
        assert!(other_scen.is_some_and(|(m, p)| m.is_empty() && p.is_empty()));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn discovers_paired_tests_across_languages() {
        let dir = temp_repo("paired");
        let _ = fs::create_dir_all(dir.join("crates/demo/src"));
        let _ = fs::create_dir_all(dir.join("crates/demo/tests"));
        let _ = fs::create_dir_all(dir.join("src/web"));
        let _ = fs::create_dir_all(dir.join("tests/unit"));
        let _ = fs::create_dir_all(dir.join("pkg"));
        let _ = fs::write(
            dir.join("crates/demo/src/calc.rs"),
            "pub fn add() -> i32 { 1 }\n",
        );
        let _ = fs::write(dir.join("crates/demo/src/mod.rs"), "pub mod calc;\n");
        let _ = fs::write(
            dir.join("crates/demo/src/calc_tests.rs"),
            "#[test]\nfn t() { assert_eq!(1, 1); }\n",
        );
        let _ = fs::write(
            dir.join("crates/demo/src/tests.rs"),
            "#[test]\nfn tm() { assert_eq!(2, 2); }\n",
        );
        let _ = fs::write(
            dir.join("crates/demo/tests/calc.rs"),
            "#[test]\nfn ti() { assert_eq!(3, 3); }\n",
        );
        let _ = fs::write(
            dir.join("crates/demo/tests/calc_test.rs"),
            "#[test]\nfn ti2() { assert_eq!(3, 3); }\n",
        );
        let _ = fs::write(
            dir.join("src/web/util.ts"),
            "export const u = (x: number) => x + 1;\n",
        );
        let _ = fs::write(dir.join("src/web/coloc.ts"), "export const c = 1;\n");
        let _ = fs::write(
            dir.join("src/web/coloc.test.ts"),
            "test('c', () => expect(1).toBe(1));\n",
        );
        let _ = fs::write(
            dir.join("tests/unit/util.test.ts"),
            "import { u } from '../../src/web/util';\nimport 'vitest';\ntest('u', () => expect(u(1)).toBe(2));\n",
        );
        let _ = fs::write(dir.join("pkg/math.py"), "def dbl(x):\n    return x * 2\n");
        let _ = fs::write(
            dir.join("tests/test_math.py"),
            "def test_dbl():\n    assert 2 == 2\n",
        );
        let _ = fs::write(
            dir.join("pkg/srv.go"),
            "package pkg\nfunc S() int { return 1 }\n",
        );
        let _ = fs::write(dir.join("pkg/srv_test.go"), "package pkg\n");
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-q", "-m", "init"]);

        let all_files = git_seen_files(&dir);
        let changed_tests = vec![
            String::from("crates/demo/src/calc.rs"),
            String::from("crates/demo/src/calc_tests.rs"),
            String::from("crates/demo/src/tests.rs"),
            String::from("crates/demo/tests/calc.rs"),
            String::from("crates/demo/tests/calc_test.rs"),
            String::from("crates/demo/tests/orphan_test.rs"),
            String::from("src/web/coloc.test.ts"),
            String::from("tests/unit/util.test.ts"),
            String::from("tests/test_math.py"),
            String::from("pkg/srv_test.go"),
            String::from("pkg/orphan_test.go"),
        ];
        let paired = discover_paired_product_targets(&dir, &changed_tests, &all_files, true);
        let paired_plain = discover_paired_product_targets(&dir, &changed_tests, &all_files, false);
        assert!(paired_plain.contains(&String::from("crates/demo/src/calc.rs")));
        assert!(
            paired
                .iter()
                .any(|p| p.starts_with("crates/demo/src/calc.rs:1-"))
        );
        assert!(
            paired
                .iter()
                .any(|p| p.starts_with("crates/demo/src/mod.rs:1-"))
        );
        assert!(paired.iter().any(|p| p.starts_with("src/web/util.ts:1-")));
        assert!(paired.iter().any(|p| p.starts_with("src/web/coloc.ts:1-")));
        assert!(paired.iter().any(|p| p.starts_with("pkg/math.py:1-")));
        assert!(paired.iter().any(|p| p.starts_with("pkg/srv.go:1-")));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mutate_hunks_clamps_shards_plans_escalation_and_evaluates_outcomes() {
        let dir = temp_repo("hunks-exec");
        let _ = fs::create_dir_all(dir.join("crates/demo/src"));
        let _ = fs::create_dir_all(dir.join("crates/demo/tests/integration"));
        let _ = fs::write(
            dir.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/demo\"]\n",
        );
        let _ = fs::write(
            dir.join("crates/demo/Cargo.toml"),
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        );
        let _ = fs::write(
            dir.join("crates/demo/src/calc.rs"),
            "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n",
        );
        let _ = fs::write(
            dir.join("crates/demo/src/calc_tests.rs"),
            "#[test]\nfn t() { assert_eq!(1 + 1, 2); }\n",
        );
        let _ = fs::write(
            dir.join("crates/demo/tests/integration/main.rs"),
            "#[test]\nfn tint() { assert_eq!(4, 4); }\n",
        );
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-q", "-m", "init"]);

        let stages = compute_escalation_stages(&dir, &[String::from("demo")]);
        assert_eq!(stages.len(), 3);
        assert_eq!(clamp_effective_shards(24, 0, 12), 1);
        assert_eq!(clamp_effective_shards(24, 15, 12), 2);
        assert_eq!(clamp_effective_shards(1, 15, 12), 1);

        let _ = fs::write(
            dir.join("crates/demo/src/calc_tests.rs"),
            "#[test]\nfn t() { assert_eq!(2 + 2, 4); }\n",
        );
        let _ = fs::write(
            dir.join("outcomes_ok.json"),
            r#"{"outcomes":[{"scenario":{"Mutant":{"file":"crates/demo/src/calc.rs","genre":"FnValue","replacement":"0","span":{"start":{"line":2,"column":5},"end":{"line":2,"column":10}}}},"summary":"CaughtMutant"}]}"#,
        );
        let rep = plan_or_run_mutate_hunks(
            &dir,
            &MutateHunksOptions {
                base: Some(String::from("HEAD")),
                include_paired_tests: true,
                shard_index: 1,
                shard_total: 8,
                min_per_shard: 12,
                out_diff: Some(PathBuf::from("out.diff")),
                out_ranges: Some(PathBuf::from("out.ranges")),
                outcomes_path: Some(PathBuf::from("outcomes_ok.json")),
                run_mutants_bin: Some(String::from("true")),
                ..MutateHunksOptions::default()
            },
        );
        assert!(rep.ok, "{:?}", rep.problems);
        assert!(rep.format_text().contains("mutate-hunks:"));
        assert!(rep.to_json().contains("\"effective_shards\":"));
        assert!(dir.join("out.diff").is_file());
        assert!(dir.join("out.ranges").is_file());

        let idle_rep = plan_or_run_mutate_hunks(
            &dir,
            &MutateHunksOptions {
                base: Some(String::from("HEAD")),
                include_paired_tests: true,
                shard_index: 8,
                shard_total: 8,
                min_per_shard: 12,
                ..MutateHunksOptions::default()
            },
        );
        assert!(idle_rep.idle);
        assert!(idle_rep.format_text().contains("idle"));

        let fail_bin_rep = plan_or_run_mutate_hunks(
            &dir,
            &MutateHunksOptions {
                base: Some(String::from("HEAD")),
                include_paired_tests: true,
                run_mutants_bin: Some(String::from("false")),
                ..MutateHunksOptions::default()
            },
        );
        assert!(!fail_bin_rep.ok);
        assert!(fail_bin_rep.format_text().contains("mutate-hunks: red:"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mutate_hunks_and_paired_discovery_cover_register_expansion_and_edge_cases() {
        let dir = temp_repo("mext-edges");
        let _ = fs::create_dir_all(dir.join("crates/demo/src"));
        let _ = fs::create_dir_all(dir.join("crates/demo/tests"));
        let _ = fs::create_dir_all(dir.join("tests"));
        let _ = fs::create_dir_all(dir.join("src/web"));
        let _ = fs::create_dir_all(dir.join("quality"));
        let _ = fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname = \"root-pkg\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        );
        let _ = fs::write(dir.join("tests/integration.rs"), "#[test]\nfn r() {}\n");
        let _ = fs::write(
            dir.join("crates/demo/src/calc.rs"),
            "pub fn add(a: i32) -> i32 {\n    a + 1\n}\n",
        );
        let _ = fs::write(
            dir.join("crates/demo/tests/calc_test.rs"),
            "#[test]\nfn ct() {}\n",
        );
        let _ = fs::write(
            dir.join("crates/demo/tests/calc.rs"),
            "#[test]\nfn c2() {}\n",
        );
        let _ = fs::write(dir.join("app.py"), "def run():\n    return 1\n");
        let _ = fs::write(
            dir.join("tests/app_test.py"),
            "def test_r():\n    assert True\n",
        );
        let _ = fs::write(dir.join("src/web/coloc.ts"), "export const x = 1;\n");
        let _ = fs::write(
            dir.join("src/web/coloc.test.ts"),
            "import { t } from 'vitest';\nimport { m } from './missing';\nimport { h } from './coloc.test.ts';\nimport { c } from './coloc';\n",
        );
        let _ = fs::write(dir.join("crates/demo/src/empty.rs"), "");
        let _ = fs::write(
            dir.join("crates/demo/src/empty_tests.rs"),
            "#[test]\nfn et() {}\n",
        );
        let _ = fs::write(dir.join("crates/orphan/tests.rs"), "#[test]\nfn ot() {}\n");
        let _ = fs::write(
            dir.join(MUTATION_REGISTER_REL),
            "[[survivor]]\ntool = \"cargo-mutants\"\nidentity = \"crates/demo/src/calc.rs:FnValue:0@1:5-1:10\"\nfunction_hash = \"sha256:deadbeef\"\nreason = \"equivalent arithmetic branch for coverage\"\ndate = \"2026-01-01\"\n",
        );

        let all = vec![
            String::from("app.py"),
            String::from("crates/demo/src/calc.rs"),
            String::from("src/web/coloc.ts"),
        ];
        let paired_plain = discover_paired_product_targets(
            &dir,
            &[
                String::from("crates/demo/src/calc.rs"),
                String::from("crates/demo/tests/calc_test.rs"),
                String::from("crates/demo/tests/calc.rs"),
                String::from("crates/demo/tests/integration.rs"),
                String::from("crates/demo/tests/sub/main.rs"),
                String::from("crates/orphan/tests.rs"),
                String::from("tests/app_test.py"),
                String::from("tests/conftest.py"),
                String::from("src/web/coloc.test.ts"),
                String::from("src/web/ghost.test.ts"),
            ],
            &all,
            false,
        );
        assert!(paired_plain.contains(&String::from("crates/demo/src/calc.rs")));
        assert!(paired_plain.contains(&String::from("app.py")));
        assert!(paired_plain.contains(&String::from("src/web/coloc.ts")));
        let _ = discover_paired_product_targets(
            &dir,
            &[String::from("crates/demo/src/empty_tests.rs")],
            &all,
            true,
        );
        assert_eq!(
            compute_escalation_stages(&dir, &[]),
            vec![Vec::<String>::new()]
        );
        assert_eq!(
            compute_escalation_stages(&dir, &[String::from("root-pkg")]).len(),
            3
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mutate_hunks_register_expansion_abs_outputs_and_missed_mutants() {
        let dir = temp_repo("mext-reg");
        let _ = fs::create_dir_all(dir.join("crates/demo/src"));
        let _ = fs::create_dir_all(dir.join("src/web"));
        let _ = fs::create_dir_all(dir.join("quality"));
        let _ = fs::write(
            dir.join("crates/demo/src/calc.rs"),
            "pub fn add(a: i32) -> i32 {\n    a + 1\n}\n",
        );
        let _ = fs::write(dir.join("crates/demo/src/empty.rs"), "");
        let _ = fs::write(dir.join("src/web/coloc.ts"), "export const x = 1;\n");
        let _ = fs::write(
            dir.join(MUTATION_REGISTER_REL),
            "[[survivor]]\ntool = \"cargo-mutants\"\nidentity = \"crates/demo/src/calc.rs:FnValue:0@1:5-1:10\"\nfunction_hash = \"sha256:deadbeef\"\nreason = \"equivalent arithmetic branch for coverage\"\ndate = \"2026-01-01\"\n",
        );
        let _ = fs::write(
            dir.join("missed.json"),
            r#"{"outcomes":[{"scenario":{"Mutant":{"file":"crates/demo/src/calc.rs","genre":"FnValue","replacement":"0","span":{"start":{"line":2,"column":5},"end":{"line":2,"column":10}}}},"summary":"MissedMutant"}]}"#,
        );
        let reg_rep = plan_or_run_mutate_hunks(
            &dir,
            &MutateHunksOptions {
                items: vec![
                    String::from("crates/demo/src/calc.rs"),
                    String::from("crates/demo/src/empty.rs"),
                    String::from("crates/demo/src/empty.rs:1-2"),
                    String::from("crates/demo/src/ghost.rs:1-2"),
                ],
                out_diff: Some(dir.join("abs.diff")),
                out_ranges: Some(dir.join("abs.ranges")),
                outcomes_path: Some(PathBuf::from("missed.json")),
                run_mutants_bin: Some(String::from("/nonexistent-ratchet-mutants-bin")),
                ..MutateHunksOptions::default()
            },
        );
        assert!(!reg_rep.ok);
        assert_ne!(reg_rep.ranges.len(), 0);

        let out_of_bounds_rep = plan_or_run_mutate_hunks(
            &dir,
            &MutateHunksOptions {
                items: vec![String::from("src/web/coloc.ts:99-105")],
                out_ranges: Some(PathBuf::from("empty.ranges")),
                ..MutateHunksOptions::default()
            },
        );
        assert_eq!(out_of_bounds_rep.ranges.len(), 0);
        assert!(
            out_of_bounds_rep
                .format_text()
                .contains("mutate-hunks: green")
        );
        assert_eq!(
            fs::read_to_string(dir.join("empty.ranges")).unwrap_or_default(),
            ""
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    fn write_exec_script(dir: &Path, name: &str, content: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;

        let p = dir.join(name);
        let _ = fs::write(&p, content);
        let _ = fs::set_permissions(&p, fs::Permissions::from_mode(0o755));
        p
    }

    #[cfg(unix)]
    fn setup_escalation_repo(tag: &str) -> PathBuf {
        let dir = temp_repo(tag);
        let _ = fs::create_dir_all(dir.join("crates/demo/src"));
        let _ = fs::create_dir_all(dir.join("crates/demo/tests"));
        let _ = fs::write(
            dir.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/demo\"]\n",
        );
        let _ = fs::write(
            dir.join("crates/demo/Cargo.toml"),
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        );
        let mut body = String::new();
        for i in 1..=40 {
            let _ = writeln!(body, "pub fn f{i}() -> i32 {{ {i} }}");
        }
        let _ = fs::write(dir.join("crates/demo/src/lib.rs"), &body);
        let _ = fs::write(
            dir.join("crates/demo/tests/int.rs"),
            "#[test]\nfn ti() { assert_eq!(demo::f1(), 1); }\n",
        );
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-q", "-m", "init"]);
        dir
    }

    #[cfg(unix)]
    #[test]
    fn mutate_hunks_short_circuits_on_stage1_green_and_clamps_shards() {
        let dir = setup_escalation_repo("mext-esc-ok");

        let idle_single_item = plan_or_run_mutate_hunks(
            &dir,
            &MutateHunksOptions {
                items: vec![String::from("crates/demo/src/lib.rs:1-40")],
                shard_index: 2,
                shard_total: 4,
                min_per_shard: 12,
                ..MutateHunksOptions::default()
            },
        );
        assert!(idle_single_item.idle);
        assert_eq!(idle_single_item.effective_shards, 1);

        let log_ok = dir.join("stage1_ok.log");
        let bin_ok = write_exec_script(
            &dir,
            "runner_ok.sh",
            &format!(
                "#!/bin/sh\necho \"$*\" >> \"{}\"\nexit 0\n",
                log_ok.display()
            ),
        );
        let ok_rep = plan_or_run_mutate_hunks(
            &dir,
            &MutateHunksOptions {
                items: vec![String::from("crates/demo/src/lib.rs:1-5")],
                run_mutants_bin: Some(bin_ok.to_string_lossy().into_owned()),
                ..MutateHunksOptions::default()
            },
        );
        assert!(ok_rep.ok, "{:?}", ok_rep.problems);
        assert_eq!(
            fs::read_to_string(&log_ok)
                .unwrap_or_default()
                .lines()
                .count(),
            1
        );

        let log_esc = dir.join("stage_esc.log");
        let bin_esc = write_exec_script(
            &dir,
            "runner_esc.sh",
            &format!(
                "#!/bin/sh\necho \"$*\" >> \"{}\"\ncase \"$*\" in *--lib*) exit 2 ;; *) exit 0 ;; esac\n",
                log_esc.display()
            ),
        );
        let esc_rep = plan_or_run_mutate_hunks(
            &dir,
            &MutateHunksOptions {
                items: vec![String::from("crates/demo/src/lib.rs:1-5")],
                run_mutants_bin: Some(bin_esc.to_string_lossy().into_owned()),
                ..MutateHunksOptions::default()
            },
        );
        assert!(esc_rep.ok, "{:?}", esc_rep.problems);
        assert_eq!(
            fs::read_to_string(&log_esc)
                .unwrap_or_default()
                .lines()
                .count(),
            2
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn mutate_hunks_rejects_final_exit_2_without_outcomes_and_accepts_with_outcomes() {
        let dir = setup_escalation_repo("mext-esc-surv");
        let bin_surv = write_exec_script(&dir, "runner_surv.sh", "#!/bin/sh\nexit 2\n");
        let surv_rep = plan_or_run_mutate_hunks(
            &dir,
            &MutateHunksOptions {
                items: vec![String::from("crates/demo/src/lib.rs:1-5")],
                run_mutants_bin: Some(bin_surv.to_string_lossy().into_owned()),
                ..MutateHunksOptions::default()
            },
        );
        assert!(!surv_rep.ok);
        assert!(
            surv_rep
                .problems
                .iter()
                .any(|p| p.contains("survivors or timeouts (exit 2)"))
        );

        let _ = fs::write(
            dir.join("outcomes_caught.json"),
            r#"{"outcomes":[{"scenario":{"Mutant":{"file":"crates/demo/src/lib.rs","genre":"FnValue","replacement":"0","span":{"start":{"line":1,"column":1},"end":{"line":1,"column":20}}}},"summary":"CaughtMutant"}]}"#,
        );
        let with_outcomes = plan_or_run_mutate_hunks(
            &dir,
            &MutateHunksOptions {
                items: vec![String::from("crates/demo/src/lib.rs:1-5")],
                run_mutants_bin: Some(bin_surv.to_string_lossy().into_owned()),
                outcomes_path: Some(PathBuf::from("outcomes_caught.json")),
                ..MutateHunksOptions::default()
            },
        );
        assert!(with_outcomes.ok, "{:?}", with_outcomes.problems);
        let neg_end = crate::json::parse_json(
            r#"{"span":{"start":{"line":1,"column":1},"end":{"line":-1,"column":1}}}"#,
        )
        .unwrap_or(JsonValue::Null);
        assert_eq!(read_span_line_col(neg_end.get("span")), None);
        let _ = fs::remove_dir_all(&dir);
    }
}
