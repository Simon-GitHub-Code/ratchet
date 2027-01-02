#[allow(clippy::wildcard_imports)]
use super::*;
use crate::config::{CONFIG_FILENAME, RatchetConfig};
use crate::json::JsonValue;
use crate::telemetry::measure_child_cpu;
use crate::toml::{TomlValue, parse_toml};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::{self};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Instant;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CiJob {
    pub name: String,
    pub gates: Vec<String>,
}

impl CiJob {
    #[must_use]
    pub fn alone(&self) -> bool {
        self.gates.len() == 1 && self.gates[0] == self.name
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CiJobLists {
    pub gates: Vec<String>,
    pub sharded: BTreeSet<String>,
    pub words: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CiLongEntry {
    pub gate: String,
    pub shard: usize,
    pub shards: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CiShape {
    pub count: usize,
    pub tier: String,
    pub short: Vec<String>,
    pub long: Vec<String>,
    pub matrix: Vec<CiLongEntry>,
    pub notices: Vec<String>,
}

impl CiShape {
    #[must_use]
    pub fn to_github_output(&self) -> String {
        let list_json =
            JsonValue::Array((1..=self.count).map(|n| JsonValue::U64(n as u64)).collect())
                .to_json();
        let short_json = JsonValue::Array(
            self.short
                .iter()
                .map(|s| JsonValue::Str(s.clone()))
                .collect(),
        )
        .to_json();
        let long_json = JsonValue::Array(
            self.long
                .iter()
                .map(|s| JsonValue::Str(s.clone()))
                .collect(),
        )
        .to_json();
        let matrix_json = JsonValue::Array(
            self.matrix
                .iter()
                .map(|entry| {
                    JsonValue::Object(vec![
                        (String::from("gate"), JsonValue::Str(entry.gate.clone())),
                        (String::from("shard"), JsonValue::U64(entry.shard as u64)),
                        (String::from("shards"), JsonValue::U64(entry.shards as u64)),
                    ])
                })
                .collect(),
        )
        .to_json();
        format!(
            "count={}\nlist={list_json}\n{}={short_json}\n{}_long={long_json}\n{}_long_matrix={matrix_json}\n",
            self.count, self.tier, self.tier, self.tier
        )
    }
}

#[must_use]
pub fn justfile_defines_var(justfile: &str, name: &str) -> bool {
    justfile.lines().any(|line| {
        let trimmed = line.trim_start();
        let rest = trimmed.strip_prefix("export").map_or(trimmed, |after| {
            if after.starts_with([' ', '\t']) {
                after.trim_start()
            } else {
                trimmed
            }
        });
        let Some(after_name) = rest.strip_prefix(name) else {
            return false;
        };
        after_name.trim_start().starts_with(":=")
    })
}

#[must_use]
pub fn justfile_plain_var(justfile: &str, name: &str) -> Option<String> {
    let lines: Vec<&str> = justfile.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim_start();
        let rest = trimmed.strip_prefix("export").map_or(trimmed, |after| {
            if after.starts_with([' ', '\t']) {
                after.trim_start()
            } else {
                trimmed
            }
        });
        if let Some(after_name) = rest.strip_prefix(name)
            && let Some(rhs) = after_name.trim_start().strip_prefix(":=")
        {
            let rhs = rhs.trim_start();
            let quote = rhs.chars().next()?;
            if quote != '"' && quote != '\'' {
                return None;
            }
            let after_open = &rhs[1..];
            if let Some(val) = parse_quoted_just_value(after_open, quote, &lines[i + 1..]) {
                return Some(val);
            }
            return None;
        }
        i += 1;
    }
    None
}

fn parse_quoted_just_value(first_rest: &str, quote: char, following: &[&str]) -> Option<String> {
    let mut buf = String::new();
    let mut current = first_rest;
    let mut next_idx = 0;
    loop {
        let mut escaped = false;
        for (idx, ch) in current.char_indices() {
            if escaped {
                buf.push(ch);
                escaped = false;
                continue;
            }
            if quote == '"' && ch == '\\' {
                escaped = true;
                continue;
            }
            if ch == quote {
                let tail = current[idx + 1..].trim();
                if tail.is_empty() || tail.starts_with('#') {
                    return Some(buf);
                }
                return None;
            }
            buf.push(ch);
        }
        if next_idx >= following.len() {
            return None;
        }
        buf.push('\n');
        current = following[next_idx];
        next_idx += 1;
    }
}

#[must_use]
pub fn justfile_ordered(justfile: &str, name: &str) -> Option<Vec<String>> {
    let raw = justfile_plain_var(justfile, name)?;
    Some(raw.split_whitespace().map(str::to_owned).collect())
}

#[must_use]
pub(super) fn justfile_echoed_recipe(justfile: &str, recipe: &str) -> Option<String> {
    let lines: Vec<&str> = justfile.lines().collect();
    for (idx, line) in lines.iter().enumerate() {
        let stripped = line.strip_prefix('@').unwrap_or(line);
        let Some(after) = stripped.strip_prefix(recipe) else {
            continue;
        };
        let is_header = after.starts_with(':') && !after.starts_with(":=")
            || (after.starts_with([' ', '\t']) && after.contains(':') && !after.contains(":="));
        if !is_header {
            continue;
        }
        let mut body = Vec::new();
        for follow in &lines[idx + 1..] {
            if follow.starts_with([' ', '\t']) {
                let t = follow.trim();
                if !t.is_empty() && !t.starts_with('#') {
                    body.push(t);
                }
            } else if !follow.trim().is_empty() {
                break;
            }
        }
        if body.len() != 1 {
            return None;
        }
        let stmt = body[0].strip_prefix('@').unwrap_or(body[0]).trim();
        let echoed = stmt
            .strip_prefix("echo ")
            .or_else(|| stmt.strip_prefix("printf "))?;
        let unquoted = echoed.trim().trim_matches(['"', '\'']);
        return Some(unquoted.to_owned());
    }
    None
}

pub(super) fn is_valid_ident(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn is_valid_gate_token(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// # Errors
/// Returns an error if the variables are malformed or reference unknown gates.
pub fn parse_justfile_job_lists(
    justfile: &str,
    gates_var: &str,
    sharded_var: &str,
    jobs_var: &str,
) -> Result<Option<CiJobLists>, String> {
    if !justfile_defines_var(justfile, gates_var)
        || !justfile_defines_var(justfile, sharded_var)
        || !justfile_defines_var(justfile, jobs_var)
    {
        return Ok(None);
    }
    let Some(gates) = justfile_ordered(justfile, gates_var) else {
        return Err(format!("`{gates_var}` is not a value read exactly"));
    };
    let Some(sharded) = justfile_ordered(justfile, sharded_var) else {
        return Err(format!("`{sharded_var}` is not a value read exactly"));
    };
    let Some(words) = justfile_ordered(justfile, jobs_var) else {
        return Err(format!("`{jobs_var}` is not one plain string"));
    };
    let gate_set: BTreeSet<&str> = gates.iter().map(String::as_str).collect();
    for word in &words {
        if word == "rest" || gate_set.contains(word.as_str()) {
            continue;
        }
        let valid_group = word.split_once('=').is_some_and(|(group_name, rhs)| {
            let members: Vec<&str> = rhs.split(',').collect();
            is_valid_ident(group_name)
                && !members.is_empty()
                && members
                    .iter()
                    .all(|m| is_valid_gate_token(m) && gate_set.contains(*m))
        });
        if !valid_group {
            return Err(format!(
                "`{jobs_var}` holds `{word}`, which is no gate of `{gates_var}`, `rest` or `NAME=gate,gate`"
            ));
        }
    }
    Ok(Some(CiJobLists {
        gates,
        sharded: sharded.into_iter().collect(),
        words,
    }))
}

#[must_use]
pub fn validate_job_lists(found: &CiJobLists, gates_var: &str, jobs_var: &str) -> Vec<String> {
    let mut errors = Vec::new();
    let named = parse_named_jobs(&found.words);
    let mut name_counts: BTreeMap<&str, usize> = BTreeMap::new();
    for (name, _) in &named {
        *name_counts.entry(name.as_str()).or_insert(0) += 1;
    }
    for (name, count) in name_counts {
        if count > 1 {
            errors.push(format!("`{jobs_var}` names the job `{name}` {count} times"));
        }
    }
    let gate_set: BTreeSet<&str> = found.gates.iter().map(String::as_str).collect();
    for (name, gates) in &named {
        if let Some(members) = gates {
            let is_singleton_self = members.len() == 1 && members[0] == *name;
            if !is_singleton_self && (gate_set.contains(name.as_str()) || name == "rest") {
                let what = if name == "rest" {
                    "every gate no other job names"
                } else {
                    "a gate of the tier"
                };
                errors.push(format!(
                    "the group `{name}` of `{jobs_var}` has the name of {what}, whose ceiling would hold it; give the group a name of its own"
                ));
            }
        }
    }
    let mut seen: BTreeMap<String, String> = BTreeMap::new();
    for (name, gates) in &named {
        if let Some(members) = gates {
            for gate in members {
                if let Some(prev) = seen.get(gate) {
                    if prev != name {
                        errors.push(format!(
                            "`{gate}` runs in the jobs `{prev}` and `{name}` of `{jobs_var}`; name it in one"
                        ));
                    }
                } else {
                    seen.insert(gate.clone(), name.clone());
                }
            }
        }
    }
    let has_rest = found.words.iter().any(|w| w == "rest");
    if !has_rest {
        for gate in &found.gates {
            if !seen.contains_key(gate) {
                errors.push(format!(
                    "`{gate}` is in `{gates_var}` and no job of `{jobs_var}` runs it; add `rest`, the job of every gate no other job names"
                ));
            }
        }
    }
    errors
}

fn parse_named_jobs(words: &[String]) -> Vec<(String, Option<Vec<String>>)> {
    let mut out = Vec::new();
    for word in words {
        if word == "rest" {
            out.push((String::from("rest"), None));
        } else if let Some((name, rhs)) = word.split_once('=') {
            let members: Vec<String> = rhs
                .split(',')
                .filter(|g| !g.is_empty())
                .map(str::to_owned)
                .collect();
            out.push((name.to_owned(), Some(members)));
        } else {
            out.push((word.clone(), Some(vec![word.clone()])));
        }
    }
    out
}

#[must_use]
pub fn resolve_jobs(found: &CiJobLists) -> Vec<CiJob> {
    let named = parse_named_jobs(&found.words);
    let mut taken: BTreeSet<String> = BTreeSet::new();
    for (_, members) in &named {
        if let Some(list) = members {
            for g in list {
                taken.insert(g.clone());
            }
        }
    }
    let rest: Vec<String> = found
        .gates
        .iter()
        .filter(|g| !taken.contains(*g))
        .cloned()
        .collect();
    named
        .into_iter()
        .map(|(name, members)| CiJob {
            name,
            gates: members.unwrap_or_else(|| rest.clone()),
        })
        .collect()
}

#[must_use]
pub fn read_shard_count(binding: &str) -> Option<usize> {
    read_positive_bullet(binding, "Shards")
}

fn read_positive_bullet(binding: &str, key: &str) -> Option<usize> {
    let speed = markdown_section(binding, SPEED_SECTION);
    let bullets = markdown_bullets(&speed);
    let raw = bullets.get(key)?;
    let parsed: usize = raw.trim().parse().ok()?;
    (parsed >= 1).then_some(parsed)
}

pub(super) fn gate_shard_cap(binding: &str, gate: &str, default: usize) -> usize {
    let bullet = match gate {
        PROOF_GATE | FULL_PROOF_GATE => Some("Bite shards"),
        "mutation-changed" | "mutation" => Some("Mutation shards"),
        "test-stability-changed" | "test-stability" => Some("Stability shards"),
        _ => None,
    };
    bullet
        .and_then(|key| read_positive_bullet(binding, key))
        .unwrap_or(default)
}

pub(super) fn waiting_gates(binding: &str, justfile: &str) -> BTreeMap<String, String> {
    let mut rows_by_gate: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let gates_section = markdown_section(binding, "## Gates");
    for table in markdown_tables(&gates_section) {
        let gate_col = table
            .header
            .iter()
            .position(|h| h.eq_ignore_ascii_case("gate") || h.eq_ignore_ascii_case("recipe"));
        let tool_col = table
            .header
            .iter()
            .position(|h| h.eq_ignore_ascii_case("tool") || h.eq_ignore_ascii_case("command"));
        let (Some(gi), Some(ti)) = (gate_col, tool_col) else {
            continue;
        };
        for row in &table.rows {
            let gate = row[gi].trim().trim_matches('`');
            let tool = row[ti].trim();
            if !gate.is_empty() {
                rows_by_gate
                    .entry(gate.to_owned())
                    .or_default()
                    .push(tool.to_owned());
            }
        }
    }
    let mut idle = BTreeMap::new();
    for (gate, tools) in rows_by_gate {
        let all_wait = !tools.is_empty()
            && tools.iter().all(|t| {
                let lower = t.trim().trim_matches('`').to_ascii_lowercase();
                lower.starts_with("none:") || lower.starts_with("later:")
            });
        if all_wait
            && let Some(said) = justfile_echoed_recipe(justfile, &gate)
            && (said.to_ascii_lowercase().starts_with("none:")
                || said.to_ascii_lowercase().starts_with("later:"))
        {
            idle.insert(gate, tools[0].clone());
        }
    }
    idle
}

fn format_idle_line(idle: &BTreeMap<String, String>) -> String {
    let parts: Vec<String> = idle
        .iter()
        .map(|(gate, tool)| format!("`{gate}` ({})", tool.trim_matches('`')))
        .collect();
    format!(
        "ci_jobs: no runner for the gates whose every row of the binding's Gates table says none: or later: and whose recipe only says so, so each is green by its row: {}",
        parts.join(", ")
    )
}

#[must_use]
pub fn clamp_shards_by_min_mutants(
    configured_shards: usize,
    estimated_mutants: usize,
    min_mutants_per_shard: usize,
) -> usize {
    let per_shard = min_mutants_per_shard.max(1);
    let needed = estimated_mutants.div_ceil(per_shard).max(1);
    configured_shards.max(1).min(needed)
}

pub(super) fn read_min_mutants_per_shard(root: &Path, binding: &str) -> usize {
    if let Some(from_binding) = read_positive_bullet(binding, "Min mutants per shard") {
        return from_binding;
    }
    if let Ok(raw) = fs::read_to_string(root.join(THRESHOLDS_PATH))
        && let Ok(parsed) = parse_toml(&raw)
    {
        for section in ["mutation", "ceilings"] {
            if let Some(val) = parsed
                .get(section)
                .and_then(TomlValue::as_table)
                .and_then(|t| t.get("min_mutants_per_shard"))
                .and_then(TomlValue::as_i64)
                .and_then(|n| usize::try_from(n).ok())
                .filter(|&n| n >= 1)
            {
                return val;
            }
        }
    }
    DEFAULT_MIN_MUTANTS_PER_SHARD
}

fn count_line_mutant_sites(code_line: &str) -> usize {
    let mut ops = 1usize;
    for needle in [
        "==", "!=", "&&", "||", "<=", ">=", " + ", " - ", " * ", "if ", "match ", "return ",
    ] {
        ops = ops.saturating_add(code_line.matches(needle).count());
    }
    ops
}

fn estimate_changed_mutants(root: &Path) -> Option<usize> {
    let base = base_commit(root, None)?;
    let range = format!("{base}...HEAD");
    let diff = run_git(
        root,
        &[
            "diff",
            "--unified=0",
            "--no-color",
            &range,
            "--",
            "*.rs",
            "*.ts",
            "*.tsx",
            "*.js",
            "*.jsx",
            "*.mjs",
            "*.py",
            "*.go",
        ],
    )
    .unwrap_or_default();
    let mut mutants = 0usize;
    for raw in diff.lines() {
        let Some(added) = raw.strip_prefix('+') else {
            continue;
        };
        if raw.starts_with("+++") {
            continue;
        }
        let trimmed = added.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("//")
            || trimmed.starts_with('#')
            || trimmed.starts_with("/*")
            || trimmed.starts_with('*')
            || trimmed.starts_with("use ")
            || trimmed.starts_with("import ")
            || matches!(trimmed, "{" | "}" | "};" | ")" | ");")
        {
            continue;
        }
        mutants = mutants.saturating_add(count_line_mutant_sites(trimmed));
    }
    Some(mutants)
}

fn effective_gate_shards(
    root: Option<&Path>,
    binding: &str,
    gate: &str,
    configured: usize,
) -> usize {
    if gate == "mutation-changed"
        && configured > 1
        && let Some(r) = root
        && let Some(est) = estimate_changed_mutants(r)
    {
        let min_per = read_min_mutants_per_shard(r, binding);
        return clamp_shards_by_min_mutants(configured, est, min_per);
    }
    configured
}

pub(super) fn shape_from_ratchet_toml(root: &Path, deep: bool) -> Result<Option<CiShape>, String> {
    let cfg_path = root.join(CONFIG_FILENAME);
    if !cfg_path.is_file() {
        return Ok(None);
    }
    let cfg = RatchetConfig::load(&cfg_path).map_err(|e| format!("{CONFIG_FILENAME}: {e}"))?;
    let binding = fs::read_to_string(root.join(BINDING_PATH)).unwrap_or_default();
    let tier_str = if deep { "2" } else { "1" };
    let tier_label = if deep { "tier2" } else { "tier1" };
    let mut short = Vec::new();
    let mut long = Vec::new();
    let mut matrix = Vec::new();
    let mut max_shards: usize = read_shard_count(&binding).unwrap_or(1);
    for gate in &cfg.gates {
        if gate.tier != tier_str {
            continue;
        }
        let raw_shards = gate.shards.map_or(1, |s| s as usize);
        if raw_shards > 1 {
            let shards = effective_gate_shards(Some(root), &binding, &gate.name, raw_shards);
            max_shards = max_shards.max(shards);
            long.push(gate.name.clone());
            for shard in 1..=shards {
                matrix.push(CiLongEntry {
                    gate: gate.name.clone(),
                    shard,
                    shards,
                });
            }
        } else {
            short.push(gate.name.clone());
        }
    }
    Ok(Some(CiShape {
        count: max_shards,
        tier: String::from(tier_label),
        short,
        long,
        matrix,
        notices: Vec::new(),
    }))
}

/// # Errors
/// Returns an error if `justfile`/`ratchet.toml` or `docs/process/binding.md` is missing or invalid.
pub fn shape_ci_jobs(root: &Path, deep: bool) -> Result<CiShape, String> {
    let justfile_path = root.join("justfile");
    let binding = fs::read_to_string(root.join(BINDING_PATH)).unwrap_or_default();
    if !justfile_path.is_file() {
        if let Some(shape) = shape_from_ratchet_toml(root, deep)? {
            return Ok(shape);
        }
        return Err(if deep {
            String::from("justfile: no `tier2_gates` to read the tier 2 jobs from")
        } else {
            String::from(
                "justfile: no `tier1_gates`, `tier1_sharded` and `tier1_jobs` to read the jobs from",
            )
        });
    }
    let justfile =
        fs::read_to_string(&justfile_path).map_err(|e| format!("justfile: cannot read: {e}"))?;
    if deep {
        if justfile_defines_var(&justfile, "tier2_jobs")
            && let Some(found) =
                parse_justfile_job_lists(&justfile, "tier2_gates", "tier2_sharded", "tier2_jobs")?
        {
            return shape_from_lists(Some(root), &justfile, &binding, &found, "tier2");
        }
        let Some(gates) = justfile_ordered(&justfile, "tier2_gates") else {
            if let Some(shape) = shape_from_ratchet_toml(root, true)? {
                return Ok(shape);
            }
            return Err(String::from(
                "justfile: no `tier2_gates` to read the tier 2 jobs from",
            ));
        };
        let Some(sharded) = justfile_ordered(&justfile, "tier2_sharded") else {
            return Err(String::from(
                "justfile: no `tier2_sharded` to read the tier 2 jobs from",
            ));
        };
        let Some(count) = read_shard_count(&binding) else {
            return Err(format!("{BINDING_PATH}: no '- Shards: N' line"));
        };
        let idle = waiting_gates(&binding, &justfile);
        let mut shown = BTreeMap::new();
        for g in gates.iter().chain(sharded.iter()) {
            if let Some(tool) = idle.get(g) {
                shown.insert(g.clone(), tool.clone());
            }
        }
        let notices = if shown.is_empty() {
            Vec::new()
        } else {
            vec![format_idle_line(&shown)]
        };
        let long: Vec<String> = sharded
            .into_iter()
            .filter(|g| !idle.contains_key(g))
            .collect();
        let long_set: BTreeSet<&str> = long.iter().map(String::as_str).collect();
        let short: Vec<String> = gates
            .into_iter()
            .filter(|g| !idle.contains_key(g) && !long_set.contains(g.as_str()))
            .collect();
        let matrix = build_long_matrix(Some(root), &binding, &long, count);
        return Ok(CiShape {
            count,
            tier: String::from("tier2"),
            short,
            long,
            matrix,
            notices,
        });
    }
    let maybe_found =
        parse_justfile_job_lists(&justfile, "tier1_gates", "tier1_sharded", "tier1_jobs")?;
    let Some(found) = maybe_found else {
        if let Some(shape) = shape_from_ratchet_toml(root, false)? {
            return Ok(shape);
        }
        return Err(String::from(
            "justfile: no `tier1_gates`, `tier1_sharded` and `tier1_jobs` to read the jobs from",
        ));
    };
    shape_from_lists(Some(root), &justfile, &binding, &found, "tier1")
}

fn shape_from_lists(
    root: Option<&Path>,
    justfile: &str,
    binding: &str,
    found: &CiJobLists,
    tier: &str,
) -> Result<CiShape, String> {
    let Some(count) = read_shard_count(binding) else {
        return Err(format!("{BINDING_PATH}: no '- Shards: N' line"));
    };
    let (gates_var, jobs_var) = if tier == "tier2" {
        ("tier2_gates", "tier2_jobs")
    } else {
        ("tier1_gates", "tier1_jobs")
    };
    let problems = validate_job_lists(found, gates_var, jobs_var);
    if !problems.is_empty() {
        return Err(problems
            .into_iter()
            .map(|p| format!("justfile: {p}"))
            .collect::<Vec<_>>()
            .join("\n"));
    }
    let idle = waiting_gates(binding, justfile);
    let resolved = resolve_jobs(found);
    let mut kept_jobs = Vec::new();
    let mut shown_idle = BTreeMap::new();
    for job in resolved {
        let mut active_gates = Vec::new();
        for g in job.gates {
            if let Some(tool) = idle.get(&g) {
                shown_idle.insert(g, tool.clone());
            } else {
                active_gates.push(g);
            }
        }
        if !active_gates.is_empty() {
            kept_jobs.push(CiJob {
                name: job.name,
                gates: active_gates,
            });
        }
    }
    let notices = if shown_idle.is_empty() {
        Vec::new()
    } else {
        vec![format_idle_line(&shown_idle)]
    };
    let long: Vec<String> = kept_jobs
        .iter()
        .filter(|j| j.alone() && found.sharded.contains(&j.name))
        .map(|j| j.name.clone())
        .collect();
    let long_set: BTreeSet<&str> = long.iter().map(String::as_str).collect();
    let short: Vec<String> = kept_jobs
        .iter()
        .filter(|j| !long_set.contains(j.name.as_str()))
        .map(|j| j.name.clone())
        .collect();
    let matrix = build_long_matrix(root, binding, &long, count);
    Ok(CiShape {
        count,
        tier: tier.to_owned(),
        short,
        long,
        matrix,
        notices,
    })
}

fn build_long_matrix(
    root: Option<&Path>,
    binding: &str,
    long: &[String],
    count: usize,
) -> Vec<CiLongEntry> {
    let mut entries = Vec::new();
    for gate in long {
        let configured = gate_shard_cap(binding, gate, count);
        let shards = effective_gate_shards(root, binding, gate, configured);
        for shard in 1..=shards {
            entries.push(CiLongEntry {
                gate: gate.clone(),
                shard,
                shards,
            });
        }
    }
    entries
}

#[derive(Debug, Clone)]
pub struct CiRunJobOptions {
    pub root: PathBuf,
    pub name: String,
    pub deep: bool,
    pub runner: String,
    pub jobs: Option<usize>,
    pub report: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CiRunJobOutcome {
    pub exit_code: i32,
    pub stdout: String,
}

pub(super) fn select_ci_job(root: &Path, name: &str, deep: bool) -> Result<CiJob, String> {
    let justfile_path = root.join("justfile");
    if justfile_path.is_file() {
        let justfile = fs::read_to_string(&justfile_path)
            .map_err(|e| format!("justfile: cannot read: {e}"))?;
        let (gates_var, sharded_var, jobs_var) = if deep {
            ("tier2_gates", "tier2_sharded", "tier2_jobs")
        } else {
            ("tier1_gates", "tier1_sharded", "tier1_jobs")
        };
        if let Some(found) =
            parse_justfile_job_lists(&justfile, gates_var, sharded_var, jobs_var)
                .map_err(|r| format!("justfile: {r}, so no job `{name}` is read from it"))?
        {
            if let Some(job) = resolve_jobs(&found).into_iter().find(|j| j.name == name) {
                return Ok(job);
            }
            return Err(format!("justfile: `{jobs_var}` names no job `{name}`"));
        }
        if deep {
            let gates = justfile_ordered(&justfile, "tier2_gates").unwrap_or_default();
            if gates.iter().any(|g| g == name) {
                return Ok(CiJob {
                    name: name.to_owned(),
                    gates: vec![name.to_owned()],
                });
            }
            return Err(format!("justfile: `tier2_gates` names no gate `{name}`"));
        }
        return Err(format!("justfile: `tier1_jobs` names no job `{name}`"));
    }
    let cfg_path = root.join(CONFIG_FILENAME);
    if cfg_path.is_file() {
        let cfg = RatchetConfig::load(&cfg_path).map_err(|e| format!("{CONFIG_FILENAME}: {e}"))?;
        let tier_str = if deep { "2" } else { "1" };
        if cfg
            .gates
            .iter()
            .any(|g| g.tier == tier_str && g.name == name)
        {
            return Ok(CiJob {
                name: name.to_owned(),
                gates: vec![name.to_owned()],
            });
        }
    }
    Err(format!("justfile: `tier1_jobs` names no job `{name}`"))
}

struct GateRunRecord {
    gate: String,
    code: i32,
    secs: f64,
    cpu_secs: f64,
    body: String,
}

fn execute_parallel_gates(
    opts: &CiRunJobOptions,
    gates: &[String],
    prog: &str,
    base_args: &[String],
) -> Vec<GateRunRecord> {
    let max_workers = opts.jobs.unwrap_or(4).max(1);
    let queue = Arc::new(Mutex::new(VecDeque::from(gates.to_vec())));
    let results: Arc<Mutex<Vec<GateRunRecord>>> = Arc::new(Mutex::new(Vec::new()));
    let worker_count = max_workers.min(gates.len());
    let mut handles = Vec::with_capacity(worker_count);
    for _ in 0..worker_count {
        let q = Arc::clone(&queue);
        let res = Arc::clone(&results);
        let prog_s = prog.to_owned();
        let base_s = base_args.to_vec();
        let root_p = opts.root.clone();
        handles.push(thread::spawn(move || {
            loop {
                let gate = q
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .pop_front();
                let Some(gate) = gate else {
                    break;
                };
                let started = Instant::now();
                let (run, cpu_secs) = measure_child_cpu(|| {
                    Command::new(&prog_s)
                        .args(&base_s)
                        .arg(&gate)
                        .current_dir(&root_p)
                        .output()
                });
                let secs = started.elapsed().as_secs_f64();
                let (code, body) = match run {
                    Ok(out) => {
                        let mut s = String::from_utf8_lossy(&out.stdout).into_owned();
                        s.push_str(&String::from_utf8_lossy(&out.stderr));
                        (out.status.code().unwrap_or(1), s)
                    }
                    Err(e) => (127, format!("failed to execute {prog_s} {gate}: {e}\n")),
                };
                res.lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(GateRunRecord {
                        gate,
                        code,
                        secs,
                        cpu_secs,
                        body,
                    });
            }
        }));
    }
    for handle in handles {
        let _ = handle.join();
    }
    std::mem::take(
        &mut *results
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    )
}

fn append_gate_timing_record(
    root: &Path,
    rep: &Path,
    key: &str,
    secs: f64,
    cpu_secs: f64,
    code: i32,
    stamp: &[(String, JsonValue)],
) {
    let mut fields = vec![
        (String::from("key"), JsonValue::Str(key.to_owned())),
        (String::from("seconds"), json_f64(secs)),
        (String::from("cpu"), json_f64(cpu_secs)),
        (
            String::from("status"),
            JsonValue::Str(String::from(if code == 0 { "green" } else { "failed" })),
        ),
        (String::from("exit"), JsonValue::I64(i64::from(code))),
    ];
    fields.extend(stamp.iter().cloned());
    let _ = append_jsonl(&root.join(rep), &JsonValue::Object(fields));
}

/// # Errors
/// Returns an error if the requested job name is unknown or cannot be executed.
pub fn run_ci_job(opts: &CiRunJobOptions) -> Result<CiRunJobOutcome, String> {
    let job = select_ci_job(&opts.root, &opts.name, opts.deep)?;
    let runner_words = shell_split(&opts.runner);
    let Some((prog, base_args)) = runner_words.split_first() else {
        return Err(String::from("ci jobs: --runner is empty"));
    };
    if job.alone() {
        let started = Instant::now();
        let (output_res, cpu_secs) = measure_child_cpu(|| {
            Command::new(prog)
                .args(base_args)
                .arg(&job.name)
                .current_dir(&opts.root)
                .output()
        });
        let output = output_res.map_err(|e| format!("ci jobs: failed to run {prog}: {e}"))?;
        let secs = started.elapsed().as_secs_f64();
        let code = output.status.code().unwrap_or(1);
        let mut combined = String::from_utf8_lossy(&output.stdout).into_owned();
        if !output.stderr.is_empty() {
            combined.push_str(&String::from_utf8_lossy(&output.stderr));
        }
        if let Some(ref rep) = opts.report {
            let stamp = run_stamp(&opts.root, None);
            append_gate_timing_record(&opts.root, rep, &job.name, secs, cpu_secs, code, &stamp);
        }
        return Ok(CiRunJobOutcome {
            exit_code: code,
            stdout: combined,
        });
    }
    let finished = execute_parallel_gates(opts, &job.gates, prog, base_args);
    let mut out_text = String::new();
    let mut overall_exit = 0;
    let stamp = run_stamp(&opts.root, None);
    for item in &finished {
        let _ = writeln!(out_text, "==> {} <==", item.gate);
        out_text.push_str(&item.body);
        if !item.body.is_empty() && !item.body.ends_with('\n') {
            out_text.push('\n');
        }
        let how = if item.code == 0 {
            String::from("green")
        } else {
            overall_exit = item.code;
            format!("red (exit {})", item.code)
        };
        let _ = writeln!(
            out_text,
            "parallel: {}: {how} in {:.1}s",
            item.gate, item.secs
        );
        if let Some(ref rep) = opts.report {
            append_gate_timing_record(
                &opts.root,
                rep,
                &item.gate,
                item.secs,
                item.cpu_secs,
                item.code,
                &stamp,
            );
        }
    }
    if let Some(ref rep) = opts.report {
        let mut fields = vec![
            (
                String::from("kind"),
                JsonValue::Str(String::from(GROUP_KIND)),
            ),
            (String::from("job"), JsonValue::Str(job.name)),
            (
                String::from("gates"),
                JsonValue::Array(job.gates.into_iter().map(JsonValue::Str).collect()),
            ),
        ];
        fields.extend(stamp);
        let _ = append_jsonl(&opts.root.join(rep), &JsonValue::Object(fields));
    }
    Ok(CiRunJobOutcome {
        exit_code: overall_exit,
        stdout: out_text,
    })
}

// ============================================================================
// 2. BUDGET & LOOP BUDGET (`ratchet ci budget`)
// ============================================================================
