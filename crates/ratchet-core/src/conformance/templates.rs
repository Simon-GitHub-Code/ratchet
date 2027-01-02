#[allow(clippy::wildcard_imports)]
use super::*;
use crate::config::RatchetConfig;
use crate::toml::{TomlValue, parse_toml};
use crate::triggers::{
    BindingGateRow, extract_markdown_section, parse_binding_gate_rows, parse_trigger_expr,
    parse_triggers_table,
};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::process::Command;

pub(super) fn check_guards_and_doors(
    root: &Path,
    ratchet_cfg: Option<&RatchetConfig>,
    is_full_binding: bool,
    tracked: &[String],
    findings: &mut Vec<ConformanceFinding>,
) {
    let manifest_path = root.join(MANIFEST_REL);
    let Ok(text) = fs::read_to_string(&manifest_path) else {
        if is_full_binding && ratchet_cfg.is_none_or(|c| c.guards.is_empty()) {
            findings.push(ConformanceFinding::new("manifest", MANIFEST_REL, "missing"));
        }
        let cfg_groups: Vec<(Vec<String>, Vec<String>)> = ratchet_cfg
            .map(|c| {
                c.guards
                    .iter()
                    .map(|g| (g.paths.clone(), Vec::new()))
                    .collect()
            })
            .unwrap_or_default();
        check_unguarded_allowlist_files(tracked, &cfg_groups, findings);
        return;
    };
    let table = match parse_toml(&text) {
        Ok(t) => t,
        Err(err) => {
            findings.push(ConformanceFinding::new(
                "manifest",
                MANIFEST_REL,
                format!("does not parse: {err}"),
            ));
            return;
        }
    };
    let mut guards_protected = false;
    let mut manifest_groups: Vec<(Vec<String>, Vec<String>)> = Vec::new();
    if let Some(groups) = table.get("group").and_then(TomlValue::as_array) {
        let mut seen = BTreeSet::new();
        for (idx, item) in groups.iter().enumerate() {
            let Some(g) = item.as_table() else {
                findings.push(ConformanceFinding::new(
                    "manifest",
                    MANIFEST_REL,
                    format!("group {} is not a table", idx + 1),
                ));
                continue;
            };
            let name = g.get("name").and_then(TomlValue::as_str).unwrap_or("");
            if name.is_empty() || !seen.insert(name.to_owned()) {
                findings.push(ConformanceFinding::new(
                    "manifest",
                    MANIFEST_REL,
                    format!("group {} has missing or duplicate name '{name}'", idx + 1),
                ));
            }
            if let Some(edit) = g.get("edit").and_then(TomlValue::as_str)
                && !MANIFEST_EDIT_MODES.contains(&edit)
            {
                findings.push(ConformanceFinding::new(
                    "manifest",
                    MANIFEST_REL,
                    format!("group '{name}' has invalid edit mode '{edit}'"),
                ));
            }
            let paths = g
                .get("paths")
                .and_then(TomlValue::as_string_list)
                .unwrap_or_default();
            let exclude = g
                .get("exclude")
                .and_then(TomlValue::as_string_list)
                .unwrap_or_default();
            if paths.is_empty() {
                findings.push(ConformanceFinding::new(
                    "manifest",
                    MANIFEST_REL,
                    format!("group '{name}' has empty paths list"),
                ));
            } else {
                manifest_groups.push((paths.clone(), exclude));
            }
            if paths.iter().any(|p| p == "guards/**" || p == MANIFEST_REL) {
                guards_protected = true;
            }
        }
    } else {
        findings.push(ConformanceFinding::new(
            "manifest",
            MANIFEST_REL,
            "defines no [[group]] entries",
        ));
    }
    check_unguarded_allowlist_files(tracked, &manifest_groups, findings);
    if !guards_protected {
        findings.push(ConformanceFinding::new(
            "manifest",
            MANIFEST_REL,
            "no guard group protects `guards/**`",
        ));
    }
    check_manifest_doors(&table, findings);
}

fn check_manifest_doors(
    table: &BTreeMap<String, TomlValue>,
    findings: &mut Vec<ConformanceFinding>,
) {
    if let Some(doors) = table.get("door").and_then(TomlValue::as_array) {
        let mut seen_doors = BTreeSet::new();
        for (idx, item) in doors.iter().enumerate() {
            let Some(d) = item.as_table() else {
                findings.push(ConformanceFinding::new(
                    "doors",
                    MANIFEST_REL,
                    format!("door {} is not a table", idx + 1),
                ));
                continue;
            };
            let name = d.get("name").and_then(TomlValue::as_str).unwrap_or("");
            if name.is_empty() || !seen_doors.insert(name.to_owned()) {
                findings.push(ConformanceFinding::new(
                    "doors",
                    MANIFEST_REL,
                    format!("door {} has missing or duplicate name '{name}'", idx + 1),
                ));
            }
            let kind = d
                .get("on")
                .or_else(|| d.get("kind"))
                .and_then(TomlValue::as_str)
                .unwrap_or("change");
            if !DOOR_KINDS.contains(&kind) {
                findings.push(ConformanceFinding::new(
                    "doors",
                    MANIFEST_REL,
                    format!("door '{name}' has invalid trigger '{kind}'; expected change, rewrite, or removal"),
                ));
            }
            let paths = d
                .get("paths")
                .and_then(TomlValue::as_string_list)
                .unwrap_or_default();
            if paths.is_empty() {
                findings.push(ConformanceFinding::new(
                    "doors",
                    MANIFEST_REL,
                    format!("door '{name}' has empty paths list"),
                ));
            }
            let reason = d.get("reason").and_then(TomlValue::as_str).unwrap_or("");
            if reason.trim().len() < 10 {
                findings.push(ConformanceFinding::new(
                    "doors",
                    MANIFEST_REL,
                    format!("door '{name}' needs a reason of at least 10 characters"),
                ));
            }
        }
    }
}

pub(super) fn check_bites(
    root: &Path,
    binding: Option<&str>,
    ratchet_cfg: Option<&RatchetConfig>,
    tracked: &[String],
    findings: &mut Vec<ConformanceFinding>,
) {
    let gate_rows: Vec<BindingGateRow> = binding.map(parse_binding_gate_rows).unwrap_or_default();
    let has_binding_gates = binding.is_some() && !gate_rows.is_empty();
    let bound_gates: Vec<(String, String)> = if has_binding_gates {
        gate_rows
            .iter()
            .filter(|r| r.is_bound() && !r.gate().is_empty())
            .map(|r| (r.question.clone(), r.gate().to_owned()))
            .collect()
    } else if let Some(cfg) = ratchet_cfg {
        cfg.gates
            .iter()
            .filter(|g| !g.name.is_empty())
            .map(|g| (g.question.clone(), g.name.clone()))
            .collect()
    } else {
        Vec::new()
    };

    let loaded = load_parsed_bites(root);
    if !loaded.present {
        if !bound_gates.is_empty() {
            findings.push(ConformanceFinding::new(
                "bites",
                BITES_REL,
                "missing; every gate bound to a tool needs a [[bite]]",
            ));
        }
        return;
    }

    for (file, prob) in loaded.problems {
        findings.push(ConformanceFinding::new("bites", file, prob));
    }

    let known_gates: BTreeSet<String> = if has_binding_gates {
        gate_rows.iter().map(|r| r.gate().to_owned()).collect()
    } else {
        bound_gates.iter().map(|(_, g)| g.clone()).collect()
    };
    let tracked_set: BTreeSet<&str> = tracked.iter().map(String::as_str).collect();

    let mut gates_with_bites = BTreeSet::new();
    let mut proofs_by_gate: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    validate_bite_entries(
        root,
        &loaded.entries,
        &known_gates,
        &tracked_set,
        &mut gates_with_bites,
        &mut proofs_by_gate,
        findings,
    );
    check_required_gate_bites(
        &bound_gates,
        binding.is_some_and(has_composition_root_path),
        &gates_with_bites,
        &proofs_by_gate,
        findings,
    );
}

fn validate_bite_entries(
    root: &Path,
    entries: &[BiteEntry],
    known_gates: &BTreeSet<String>,
    tracked_set: &BTreeSet<&str>,
    gates_with_bites: &mut BTreeSet<String>,
    proofs_by_gate: &mut BTreeMap<String, BTreeSet<String>>,
    findings: &mut Vec<ConformanceFinding>,
) {
    let mut seen_pairs = BTreeSet::new();
    for bite in entries {
        gates_with_bites.insert(bite.gate.clone());
        if let Some(proof) = &bite.proof {
            proofs_by_gate
                .entry(bite.gate.clone())
                .or_default()
                .insert(proof.clone());
        }
        if !known_gates.is_empty() && !known_gates.contains(&bite.gate) {
            findings.push(ConformanceFinding::new(
                "bites",
                BITES_REL,
                format!(
                    "bite '{}' names gate '{}', which is no row's entry point",
                    bite.name, bite.gate
                ),
            ));
        }
        if !seen_pairs.insert((bite.gate.clone(), bite.name.clone())) {
            findings.push(ConformanceFinding::new(
                "bites",
                BITES_REL,
                format!("gate '{}' has two bites named '{}'", bite.gate, bite.name),
            ));
        }
        if bite.expect.is_empty() {
            findings.push(ConformanceFinding::new(
                "bites",
                BITES_REL,
                format!(
                    "bite '{}' of gate '{}' has no 'expect' diagnostic pattern",
                    bite.name, bite.gate
                ),
            ));
        }
        if bite.mode == "fixture"
            && let Some(fix) = &bite.fixture
            && !root.join(fix).exists()
        {
            findings.push(ConformanceFinding::new(
                "bites",
                BITES_REL,
                format!("bite '{}' uses fixture {fix}, which is missing", bite.name),
            ));
        }
        if let Some(patch) = &bite.patch_path
            && !root.join(patch).is_file()
        {
            findings.push(ConformanceFinding::new(
                "bites",
                BITES_REL,
                format!("bite '{}' applies {patch}, which is missing", bite.name),
            ));
        }
        for (target_rel, old_text) in &bite.replaces {
            let identity = format!(
                "bite '{}' of gate '{}' cannot be planted",
                bite.name, bite.gate
            );
            if !tracked_set.is_empty()
                && !tracked_set.contains(target_rel.as_str())
                && !root.join(target_rel).is_file()
            {
                findings.push(
                    ConformanceFinding::new(
                        "bites",
                        BITES_REL,
                        format!("{identity}: {target_rel} is not a file git sees"),
                    )
                    .with_identity(identity),
                );
            } else if let Ok(content) = fs::read_to_string(root.join(target_rel))
                && !content.contains(old_text.as_str())
            {
                findings.push(
                    ConformanceFinding::new(
                        "bites",
                        BITES_REL,
                        format!(
                            "{identity}: {target_rel} no longer holds the text the fault replaces"
                        ),
                    )
                    .with_identity(identity),
                );
            }
        }
    }
}

fn check_required_gate_bites(
    bound_gates: &[(String, String)],
    has_comp_root: bool,
    gates_with_bites: &BTreeSet<String>,
    proofs_by_gate: &BTreeMap<String, BTreeSet<String>>,
    findings: &mut Vec<ConformanceFinding>,
) {
    for (question, gate) in bound_gates {
        if !gates_with_bites.contains(gate) {
            findings.push(ConformanceFinding::new(
                "bites",
                BITES_REL,
                format!("gate '{gate}' ({question}) has no [[bite]]"),
            ));
        }
        if let Some(&(_, required_proofs)) = REQUIRED_PROOFS
            .iter()
            .find(|&&(q, _)| q == question.as_str())
        {
            let gate_proofs = proofs_by_gate.get(gate);
            for &proof in required_proofs {
                if proof == "adapter-wired-outside-root" && !has_comp_root {
                    continue;
                }
                let present = gate_proofs.is_some_and(|set| set.contains(proof));
                if !present {
                    let rule = if matches!(proof, "type-escape" | "silent-catch") {
                        "floor_proofs"
                    } else {
                        "bites"
                    };
                    findings.push(ConformanceFinding::new(
                        rule,
                        BITES_REL,
                        format!("gate '{gate}' ({question}) lacks required proof `{proof}`"),
                    ));
                }
            }
        }
    }
}

fn has_composition_root_path(binding: &str) -> bool {
    let Some(section) = extract_markdown_section(binding, "## Architecture") else {
        return false;
    };
    let bullets = parse_bullets(&section);
    let Some(val) = bullets.get("Composition root") else {
        return false;
    };
    let trimmed = val.trim();
    !trimmed.is_empty()
        && !trimmed.starts_with('<')
        && !trimmed.starts_with("none:")
        && !extract_ticked(trimmed).is_empty()
}

pub(super) fn check_thresholds_and_register(
    root: &Path,
    is_full_binding: bool,
    findings: &mut Vec<ConformanceFinding>,
) {
    let thresh_path = root.join(THRESHOLDS_REL);
    if let Ok(text) = fs::read_to_string(&thresh_path) {
        match parse_toml(&text) {
            Err(err) => findings.push(ConformanceFinding::new(
                "quality",
                THRESHOLDS_REL,
                format!("does not parse: {err}"),
            )),
            Ok(table) => {
                validate_thresholds_table(&table, is_full_binding, findings);
            }
        }
    } else if is_full_binding {
        findings.push(ConformanceFinding::new(
            "quality",
            THRESHOLDS_REL,
            "missing",
        ));
    }

    let reg_path = root.join(MUTATION_REGISTER_REL);
    if let Ok(text) = fs::read_to_string(&reg_path) {
        let normalized = normalize_toml_dates(&text);
        match parse_toml(&normalized) {
            Err(err) => findings.push(ConformanceFinding::new(
                "quality",
                MUTATION_REGISTER_REL,
                format!("does not parse: {err}"),
            )),
            Ok(table) => {
                if let Some(survivors) = table.get("survivor").and_then(TomlValue::as_array) {
                    for (idx, s) in survivors
                        .iter()
                        .enumerate()
                        .filter_map(|(i, item)| item.as_table().map(|t| (i, t)))
                    {
                        for key in ["tool", "identity", "reason", "date"] {
                            if !s.contains_key(key) {
                                findings.push(ConformanceFinding::new(
                                    "quality",
                                    MUTATION_REGISTER_REL,
                                    format!("survivor {} lacks '{key}'", idx + 1),
                                ));
                            }
                        }
                        let reason = s.get("reason").and_then(TomlValue::as_str).unwrap_or("");
                        if reason.trim().len() < 20 {
                            findings.push(ConformanceFinding::new(
                                "quality",
                                MUTATION_REGISTER_REL,
                                format!(
                                    "survivor {} needs a reason of at least 20 characters",
                                    idx + 1
                                ),
                            ));
                        }
                    }
                }
            }
        }
    } else if is_full_binding {
        findings.push(ConformanceFinding::new(
            "quality",
            MUTATION_REGISTER_REL,
            "missing",
        ));
    }
    if is_full_binding
        && !root.join("quality/snapshots").is_dir()
        && !root.join(crate::gates::CONFIG_DIGESTS_PATH).is_file()
    {
        findings.push(ConformanceFinding::new(
            "quality",
            "quality/snapshots",
            "missing",
        ));
    }
}

fn normalize_toml_dates(text: &str) -> String {
    let mut lines = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some((lhs, rhs)) = trimmed.split_once('=') {
            let val = rhs.trim();
            if val.len() == 10
                && val.as_bytes()[4] == b'-'
                && val.as_bytes()[7] == b'-'
                && val
                    .bytes()
                    .enumerate()
                    .all(|(i, b)| i == 4 || i == 7 || b.is_ascii_digit())
            {
                lines.push(format!("{} = \"{val}\"", lhs.trim()));
                continue;
            }
        }
        lines.push(line.to_owned());
    }
    lines.join("\n")
}

fn validate_thresholds_table(
    table: &BTreeMap<String, TomlValue>,
    is_full_binding: bool,
    findings: &mut Vec<ConformanceFinding>,
) {
    let ceilings = table.get("ceilings").and_then(TomlValue::as_table);
    let change_tbl = ceilings
        .and_then(|c| c.get("change"))
        .and_then(TomlValue::as_table);
    if is_full_binding && change_tbl.is_none() {
        findings.push(ConformanceFinding::new(
            "quality",
            THRESHOLDS_REL,
            "missing `[ceilings.change]` section",
        ));
    }
    if let Some(ct) = change_tbl {
        let legacy_raw_keys: Vec<&str> = [
            "files",
            "lines",
            "product_files",
            "product_files_hard",
            "product_lines",
            "product_lines_hard",
            "test_lines",
        ]
        .into_iter()
        .filter(|k| ct.contains_key(*k))
        .collect();
        if !legacy_raw_keys.is_empty() {
            findings.push(ConformanceFinding::new(
                "quality",
                THRESHOLDS_REL,
                format!(
                    "`[ceilings.change]` holds raw line/file ceiling key(s) ({}); migrate `[ceilings.change]` to `decision_points` and `architecture_parts` (and optional `cognitive_delta` / `halstead_bugs_delta`)",
                    legacy_raw_keys.join(", ")
                ),
            ));
        }
    }
    if let Some(secs) = ceilings
        .and_then(|c| c.get("seconds"))
        .and_then(TomlValue::as_table)
        && !secs.contains_key("bite-all")
    {
        findings.push(ConformanceFinding::new(
            "bite_all_ceiling",
            THRESHOLDS_REL,
            "`[ceilings.seconds]` has no `bite-all` ceiling",
        ));
    }
    for (lang, val) in table {
        if lang == "ceilings" {
            continue;
        }
        let Some(cov) = val
            .as_table()
            .and_then(|t| t.get("coverage"))
            .and_then(TomlValue::as_table)
        else {
            continue;
        };
        for (group_name, group_val) in cov {
            let Some(g) = group_val.as_table() else {
                continue;
            };
            let paths = g
                .get("paths")
                .and_then(TomlValue::as_string_list)
                .unwrap_or_default();
            if paths.is_empty() {
                findings.push(ConformanceFinding::new(
                    "quality",
                    THRESHOLDS_REL,
                    format!("coverage group `{lang}.coverage.{group_name}` has empty `paths`"),
                ));
            }
            for metric in ["line", "branch"] {
                if let Some(v) = g.get(metric).and_then(TomlValue::as_f64)
                    && !(0.0..=100.0).contains(&v)
                {
                    findings.push(ConformanceFinding::new(
                        "quality",
                        THRESHOLDS_REL,
                        format!(
                            "coverage group `{lang}.coverage.{group_name}` has `{metric}` = {v} outside 0..=100"
                        ),
                    ));
                }
            }
        }
    }
}

pub(super) fn compute_waiting(binding: Option<&str>) -> Vec<String> {
    let Some(text) = binding else {
        return Vec::new();
    };
    let (kinds, _) = parse_triggers_table(text);
    let kind_names: BTreeSet<String> = kinds.into_iter().map(|k| k.name).collect();
    if kind_names.is_empty() {
        return Vec::new();
    }
    let mut stuck = Vec::new();
    for row in parse_binding_gate_rows(text) {
        if let Some(trigger) = row.later_trigger()
            && let Ok(expr) = parse_trigger_expr(trigger)
        {
            let missing = crate::triggers::trigger_code_kinds(&expr)
                .into_iter()
                .any(|k| !kind_names.contains(&k));
            if missing && !stuck.contains(&row.question) {
                stuck.push(row.question);
            }
        }
    }
    stuck
}

pub(super) fn measure_drift_summary(root: &Path) -> Option<DriftSummary> {
    if !root.join(".git").exists() {
        return None;
    }
    let output = Command::new("git")
        .args([
            "-C",
            &root.to_string_lossy(),
            "log",
            "--first-parent",
            "-n30",
            "--format=format:RATCHET_DRIFT_COMMIT",
            "--name-only",
        ])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    Some(analyze_drift_log(&text))
}

#[must_use]
pub fn analyze_drift_log(log_text: &str) -> DriftSummary {
    let mut commits: Vec<Vec<String>> = Vec::new();
    let mut current: Option<Vec<String>> = None;
    for raw in log_text.lines() {
        let line = raw.trim();
        if line == "RATCHET_DRIFT_COMMIT" {
            if let Some(files) = current.take() {
                commits.push(files);
            }
            current = Some(Vec::new());
        } else if !line.is_empty()
            && let Some(cur) = current.as_mut()
            && !Path::new(line).extension().is_some_and(|ext| {
                ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("lock")
            })
        {
            cur.push(line.to_owned());
        }
    }
    if let Some(files) = current {
        commits.push(files);
    }
    let mut scoped: Vec<Vec<String>> = Vec::new();
    for files in commits {
        let uniq: Vec<String> = files
            .into_iter()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if !uniq.is_empty() && uniq.len() <= 30 {
            scoped.push(uniq);
            if scoped.len() >= 15 {
                break;
            }
        }
    }
    let total = scoped.len();
    if total < 5 {
        return DriftSummary {
            commits: total,
            hotspots: Vec::new(),
            cochanges: Vec::new(),
        };
    }
    let mut churn: BTreeMap<String, usize> = BTreeMap::new();
    let mut pairs: BTreeMap<(String, String), usize> = BTreeMap::new();
    for files in &scoped {
        for f in files {
            *churn.entry(f.clone()).or_insert(0) += 1;
        }
        for i in 0..files.len() {
            for j in (i + 1)..files.len() {
                *pairs
                    .entry((files[i].clone(), files[j].clone()))
                    .or_insert(0) += 1;
            }
        }
    }
    let mut hotspots: Vec<(String, usize)> = churn
        .into_iter()
        .filter(|&(_, c)| c >= 5 && c * 100 >= total * 35)
        .collect();
    hotspots.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let mut cochanges: Vec<(String, String, usize)> = pairs
        .into_iter()
        .filter(|&(_, c)| c >= 4 && c * 100 >= total * 40)
        .map(|((a, b), c)| (a, b, c))
        .collect();
    cochanges.sort_by(|a, b| {
        b.2.cmp(&a.2)
            .then_with(|| a.0.cmp(&b.0))
            .then_with(|| a.1.cmp(&b.1))
    });
    DriftSummary {
        commits: total,
        hotspots,
        cochanges,
    }
}
