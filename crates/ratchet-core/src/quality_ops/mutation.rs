#[allow(clippy::wildcard_imports)]
use super::*;
use crate::crypto::sha256_hex;
use crate::json::{JsonValue, escape_json_string, parse_json};
use crate::toml::{TomlValue, parse_toml};
use crate::workspace::{Ecosystem, WorkspaceGraph};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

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

pub(super) fn parse_range_suffix(item: &str) -> Option<(&str, usize, usize)> {
    let (path, suffix) = item.rsplit_once(':')?;
    let (s, e) = suffix.split_once('-')?;
    if path.is_empty() {
        return None;
    }
    Some((path, s.parse().ok()?, e.parse().ok()?))
}

pub(super) fn merge_line_spans(mut spans: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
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
pub(super) fn mutation_item_cost(item: &str, weights: &BTreeMap<String, f64>, root: &Path) -> f64 {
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

pub(super) fn opens_unit(line: &str) -> bool {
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

pub(super) fn hash_unit_lines(lines: &[&str], start: usize, end: usize) -> String {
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

pub(super) fn parse_pos_pair(val: Option<&JsonValue>) -> Option<(usize, usize)> {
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

pub(super) fn parse_neutral_mutants(text: &str, root: &Path) -> (Vec<Mutant>, Vec<String>) {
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
