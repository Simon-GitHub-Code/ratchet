#[allow(clippy::wildcard_imports)]
use super::*;
use crate::config::glob_matches;
use crate::triggers::{
    BINDING_REL, BindingGateRow, extract_markdown_section, parse_binding_gate_rows,
    parse_markdown_table_rows, parse_trigger_expr, unwrap_cell,
};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

pub(super) fn check_architecture_section(
    root: &Path,
    binding: &str,
    findings: &mut Vec<ConformanceFinding>,
) {
    let Some(section) = extract_markdown_section(binding, "## Architecture") else {
        findings.push(ConformanceFinding::new(
            "architecture",
            BINDING_REL,
            "has no '## Architecture' section",
        ));
        return;
    };
    let bullets = parse_bullets(&section);
    let decision = bullets.get("Decision").map_or("", String::as_str);
    let decision_path = extract_ticked(decision).into_iter().next();
    match decision_path {
        Some(rel) if !decision.starts_with('<') => {
            if !rel.starts_with("docs/adr/") || rel.contains("..") {
                findings.push(ConformanceFinding::new(
                    "architecture",
                    BINDING_REL,
                    format!("the architecture decision record {rel} is not under docs/adr/"),
                ));
            } else if let Ok(adr_text) = fs::read_to_string(root.join(&rel)) {
                check_architecture_adr(&rel, &adr_text, findings);
            } else {
                findings.push(ConformanceFinding::new(
                    "architecture",
                    BINDING_REL,
                    format!("the architecture decision record {rel} is missing"),
                ));
            }
        }
        _ => findings.push(ConformanceFinding::new(
            "architecture",
            BINDING_REL,
            "the Architecture section's '- Decision:' line names no record",
        )),
    }
    let rows = parse_markdown_table_rows(&section);
    if rows.is_empty() {
        findings.push(ConformanceFinding::new(
            "architecture",
            BINDING_REL,
            "the Architecture section declares no part",
        ));
        return;
    }
    let part_names: BTreeSet<String> = rows
        .iter()
        .filter_map(|r| r.first())
        .map(|s| s.trim().to_owned())
        .collect();
    for row in &rows {
        let name = row.first().map_or("", String::as_str);
        let path_cell = row.get(1).map_or("", String::as_str);
        let deps_cell = row.get(2).map_or("", String::as_str);
        if name.is_empty()
            || name.starts_with('<')
            || path_cell.is_empty()
            || path_cell.starts_with('<')
            || deps_cell.is_empty()
            || deps_cell.starts_with('<')
        {
            findings.push(ConformanceFinding::new(
                "architecture",
                BINDING_REL,
                format!("the Architecture table's row '{name}' has a cell still to fill"),
            ));
            continue;
        }
        if extract_ticked(path_cell).is_empty() {
            findings.push(ConformanceFinding::new(
                "architecture",
                BINDING_REL,
                format!("part '{name}' gives no path in backticks"),
            ));
        }
        for dep in deps_cell.split(',') {
            let cleaned = dep.trim().trim_matches('`');
            if cleaned != "nothing" && !part_names.contains(cleaned) {
                findings.push(ConformanceFinding::new(
                    "architecture",
                    BINDING_REL,
                    format!(
                        "part '{name}' may depend on '{cleaned}', which the Architecture table does not declare"
                    ),
                ));
            }
        }
    }
}

pub(super) fn check_architecture_adr(
    rel: &str,
    text: &str,
    findings: &mut Vec<ConformanceFinding>,
) {
    let decision = extract_markdown_section(text, "## Decision").unwrap_or_default();
    if decision.trim().is_empty() {
        findings.push(ConformanceFinding::new(
            "architecture",
            rel,
            "has no '## Decision' section",
        ));
    }
    let chosen = parse_bullets(&decision)
        .get("Chosen by")
        .cloned()
        .unwrap_or_default();
    if chosen.is_empty() || chosen.starts_with('<') {
        findings.push(ConformanceFinding::new(
            "architecture",
            rel,
            "has no '- Chosen by:' line under '## Decision'",
        ));
    }
    let options = extract_markdown_section(text, "## Considered options").unwrap_or_default();
    let alt_count = options
        .lines()
        .filter(|l| l.starts_with("- ") && l.len() > 2)
        .count();
    if alt_count < 2 {
        findings.push(ConformanceFinding::new(
            "architecture",
            rel,
            format!(
                "lists {alt_count} alternatives under '## Considered options'; needs at least 2"
            ),
        ));
    }
    for heading in ["## Reversal cost", "## Refutation criterion"] {
        let body = extract_markdown_section(text, heading).unwrap_or_default();
        if body.trim().is_empty() {
            findings.push(ConformanceFinding::new(
                "architecture",
                rel,
                format!("says nothing under '{heading}'"),
            ));
        }
    }
}

pub(super) fn check_entry_points_section(
    binding: &str,
    justfile: Option<&str>,
    findings: &mut Vec<ConformanceFinding>,
) {
    let Some(section) = extract_markdown_section(binding, "## Entry points") else {
        findings.push(ConformanceFinding::new(
            "binding",
            BINDING_REL,
            "has no '## Entry points' section",
        ));
        return;
    };
    let mut commands = BTreeMap::new();
    for row in parse_markdown_table_rows(&section) {
        if row.len() >= 2 {
            commands.insert(unwrap_cell(&row[0]), row[1].clone());
        }
    }
    let recipes = justfile.map(parse_justfile_recipes).unwrap_or_default();
    for name in REQUIRED_ENTRY_POINTS {
        let Some(cmd) = commands.get(name) else {
            findings.push(ConformanceFinding::new(
                "binding",
                BINDING_REL,
                format!("entry point '{name}' is missing from '## Entry points'"),
            ));
            continue;
        };
        if cmd.trim().is_empty() || cmd.contains('<') {
            findings.push(ConformanceFinding::new(
                "binding",
                BINDING_REL,
                format!("entry point '{name}' names no command"),
            ));
            continue;
        }
        if justfile.is_some()
            && let Some(recipe) = extract_just_recipe(&unwrap_cell(cmd))
            && !recipes.contains(&recipe)
        {
            findings.push(ConformanceFinding::new(
                "binding",
                "justfile",
                format!("recipe `{recipe}` named by entry point '{name}' is missing"),
            ));
        }
    }
}

pub(super) fn check_gates_section(
    root: &Path,
    binding: &str,
    findings: &mut Vec<ConformanceFinding>,
) {
    let app_types = parse_application_types(binding);
    match &app_types {
        None => findings.push(ConformanceFinding::new(
            "binding",
            BINDING_REL,
            "has no '- Application types:' line",
        )),
        Some(list) if list.is_empty() => findings.push(ConformanceFinding::new(
            "binding",
            BINDING_REL,
            "'- Application types:' names nothing",
        )),
        Some(list) => {
            for t in list {
                if !KNOWN_APP_TYPES.contains(&t.as_str()) {
                    findings.push(ConformanceFinding::new(
                        "binding",
                        BINDING_REL,
                        format!("'- Application types:' names unknown type '{t}'"),
                    ));
                }
            }
        }
    }
    for line in binding.lines() {
        if let Some(rest) = line.strip_prefix("- Stakes:") {
            let val = rest.trim().trim_matches('`').trim();
            if !KNOWN_STAKES.contains(&val) {
                findings.push(ConformanceFinding::new(
                    "binding",
                    BINDING_REL,
                    format!("'- Stakes:' names '{val}'; write standard or high-consequence"),
                ));
            }
        }
    }
    let adrs = numbered_adr_ids(root);
    let rows = parse_binding_gate_rows(binding);
    for row in &rows {
        check_gate_row(row, &adrs, findings);
    }
}

pub(super) fn check_gate_row(
    row: &BindingGateRow,
    adrs: &BTreeSet<u32>,
    findings: &mut Vec<ConformanceFinding>,
) {
    if row.tool.trim().is_empty() {
        findings.push(ConformanceFinding::new(
            "binding",
            BINDING_REL,
            format!("gate '{}' names no tool", row.question),
        ));
        return;
    }
    if let Some(trigger) = row.later_trigger() {
        if let Err(err) = parse_trigger_expr(trigger) {
            findings.push(ConformanceFinding::new(
                "binding",
                BINDING_REL,
                format!(
                    "gate '{}' has invalid later trigger '{trigger}': {err}",
                    row.question
                ),
            ));
        }
        return;
    }
    if !row.is_none() {
        return;
    }
    let reason = row
        .tool
        .trim()
        .trim_matches('`')
        .strip_prefix("none")
        .unwrap_or("")
        .trim_start_matches(|c: char| c.is_whitespace() || matches!(c, ':' | ',' | ';' | '-'))
        .trim();
    let exempt_not_a = reason.contains("not a ")
        || reason.contains("not an ")
        || reason.contains("standard stakes")
        || reason.contains("not high-consequence");
    if exempt_not_a {
        return;
    }
    if reason.len() < 10 {
        findings.push(ConformanceFinding::new(
            "binding",
            BINDING_REL,
            format!(
                "gate '{}' is bound to none without a reason of 10+ characters",
                row.question
            ),
        ));
        return;
    }
    let cited = extract_adr_numbers(reason);
    if cited.is_empty() {
        findings.push(ConformanceFinding::new(
            "binding",
            BINDING_REL,
            format!(
                "gate '{}' is bound to none and names no ADR that accepts the gap",
                row.question
            ),
        ));
    } else if let Some(missing) = cited.into_iter().find(|n| !adrs.contains(n)) {
        findings.push(ConformanceFinding::new(
            "binding",
            BINDING_REL,
            format!(
                "gate '{}' is bound to none under ADR {missing:04}, which docs/adr does not hold",
                row.question
            ),
        ));
    }
}

pub(super) fn check_tests_section(binding: &str, findings: &mut Vec<ConformanceFinding>) {
    let Some(section) = extract_markdown_section(binding, "## Tests") else {
        findings.push(ConformanceFinding::new(
            "binding",
            BINDING_REL,
            "has no '## Tests' section",
        ));
        return;
    };
    let rows = parse_markdown_table_rows(&section);
    for row in &rows {
        if row.iter().any(|cell| cell.starts_with('<')) {
            findings.push(ConformanceFinding::new(
                "changed_tests",
                BINDING_REL,
                "the Tests section table still has a placeholder row",
            ));
            break;
        }
    }
    if extract_markdown_section(binding, "## Test paths").is_none() {
        findings.push(ConformanceFinding::new(
            "binding",
            BINDING_REL,
            "has no '## Test paths' section",
        ));
    }
}

pub(super) fn check_speed_section(binding: &str, findings: &mut Vec<ConformanceFinding>) {
    let Some(section) = extract_markdown_section(binding, "## Speed") else {
        findings.push(ConformanceFinding::new(
            "speed",
            BINDING_REL,
            "has no '## Speed' section",
        ));
        return;
    };
    let bullets = parse_bullets(&section);
    for part in SPEED_PARTS {
        match bullets.get(part) {
            None => findings.push(ConformanceFinding::new(
                "speed",
                BINDING_REL,
                format!("the Speed section has no '- {part}:' line"),
            )),
            Some(val) if val.trim().is_empty() || val.trim().starts_with('<') => {
                findings.push(ConformanceFinding::new(
                    "speed",
                    BINDING_REL,
                    format!("the Speed section's '- {part}:' line is still unfilled"),
                ));
            }
            Some(val) if part == "Shards" => {
                let valid = val.trim().parse::<u32>().is_ok_and(|n| n > 0);
                if !valid {
                    findings.push(ConformanceFinding::new(
                        "speed",
                        BINDING_REL,
                        "the Speed section's '- Shards:' line is not a positive whole number",
                    ));
                }
            }
            _ => {}
        }
    }
    if let Some(runner) = bullets.get("Benchmark runner") {
        let lower = runner.trim().to_ascii_lowercase();
        if lower.starts_with("none")
            && (!lower.starts_with("none:") || runner.trim()[5..].trim().len() < 10)
        {
            findings.push(ConformanceFinding::new(
                "off_ci_suites",
                BINDING_REL,
                "the Speed section's '- Benchmark runner:' line says none with no reason",
            ));
        }
    }
}

pub(super) fn check_comments_section(binding: &str, findings: &mut Vec<ConformanceFinding>) {
    let Some(section) = extract_markdown_section(binding, "## Comments") else {
        findings.push(ConformanceFinding::new(
            "comments_section",
            BINDING_REL,
            "has no '## Comments' section",
        ));
        return;
    };
    let rows = parse_markdown_table_rows(&section);
    if rows.is_empty() {
        findings.push(ConformanceFinding::new(
            "comments_section",
            BINDING_REL,
            "the Comments section lacks its file-kinds table",
        ));
        return;
    }
    for row in &rows {
        if row.iter().any(|c| c.starts_with('<')) {
            findings.push(ConformanceFinding::new(
                "comments_section",
                BINDING_REL,
                "the Comments table still has the template's placeholder row",
            ));
            break;
        }
    }
}

pub(super) fn check_shared_reports_section(
    binding: &str,
    justfile: Option<&str>,
    findings: &mut Vec<ConformanceFinding>,
) {
    let Some(section) = extract_markdown_section(binding, "## Shared reports") else {
        findings.push(ConformanceFinding::new(
            "shared_reports",
            BINDING_REL,
            "has no '## Shared reports' section",
        ));
        return;
    };
    let recipes = justfile.map(parse_justfile_recipes).unwrap_or_default();
    for row in parse_markdown_table_rows(&section) {
        if row.iter().any(|c| c.starts_with('<')) {
            findings.push(ConformanceFinding::new(
                "shared_reports",
                BINDING_REL,
                "the Shared reports table still has the template's placeholder row",
            ));
            continue;
        }
        let first = unwrap_cell(row.first().map_or("", String::as_str));
        if first.to_ascii_lowercase().starts_with("none:") {
            continue;
        }
        if let Some(prod) = row.get(1)
            && justfile.is_some()
            && let Some(recipe) = extract_just_recipe(&unwrap_cell(prod))
            && !recipes.contains(&recipe)
        {
            findings.push(ConformanceFinding::new(
                "shared_reports",
                BINDING_REL,
                format!("Shared reports row '{first}' names producer `{recipe}`, which is no recipe of justfile"),
            ));
        }
    }
}

pub(super) fn check_off_ci_section(
    root: &Path,
    binding: &str,
    justfile: Option<&str>,
    findings: &mut Vec<ConformanceFinding>,
) {
    let Some(section) = extract_markdown_section(binding, "## Off-CI suites") else {
        findings.push(ConformanceFinding::new(
            "off_ci_suites",
            BINDING_REL,
            "has no '## Off-CI suites' section",
        ));
        return;
    };
    let rows = parse_markdown_table_rows(&section);
    if rows.is_empty() {
        findings.push(ConformanceFinding::new(
            "off_ci_suites",
            BINDING_REL,
            "'## Off-CI suites' table has no rows; name each off-CI suite or write `none: <reason>`",
        ));
        return;
    }
    let just_vars = justfile.map(parse_justfile_vars).unwrap_or_default();
    let ci_text = fs::read_to_string(root.join(WORKFLOWS_DIR).join("ci.yml")).unwrap_or_default();
    let deep_text =
        fs::read_to_string(root.join(WORKFLOWS_DIR).join("deep.yml")).unwrap_or_default();
    let mut seen_names = BTreeSet::new();
    for row in &rows {
        if row.iter().any(|c| c.starts_with('<')) {
            findings.push(ConformanceFinding::new(
                "off_ci_suites",
                BINDING_REL,
                "the Off-CI suites table still has the template's placeholder row",
            ));
            continue;
        }
        let name = unwrap_cell(row.first().map_or("", String::as_str));
        if name.to_ascii_lowercase().starts_with("none:") {
            if name[5..].trim().len() < 10 {
                findings.push(ConformanceFinding::new(
                    "off_ci_suites",
                    BINDING_REL,
                    "an Off-CI suites row says none with no reason: say why",
                ));
            }
            continue;
        }
        if !seen_names.insert(name.clone()) {
            findings.push(ConformanceFinding::new(
                "off_ci_suites",
                BINDING_REL,
                format!("the Off-CI suites table names '{name}' more than once"),
            ));
            continue;
        }
        let entry = row.get(1).map_or("", String::as_str);
        let why = row.get(2).map_or("", String::as_str).trim();
        let excluded = row.get(3).map_or("", String::as_str).trim();
        let Some(rec) = extract_just_recipe(&unwrap_cell(entry)) else {
            findings.push(ConformanceFinding::new(
                "off_ci_suites",
                BINDING_REL,
                format!("the Off-CI suites row '{name}' needs one backticked `just <recipe>` Entry point"),
            ));
            continue;
        };
        if why.len() < 10 {
            findings.push(ConformanceFinding::new(
                "off_ci_suites",
                BINDING_REL,
                format!("the Off-CI suites row '{name}' needs a concrete Why off-CI reason (10+ characters)"),
            ));
        }
        if excluded.len() < 10 {
            findings.push(ConformanceFinding::new(
                "off_ci_suites",
                BINDING_REL,
                format!("the Off-CI suites row '{name}' needs a concrete Excluded from CI by mechanism (10+ characters)"),
            ));
        }
        for var in CI_TIER_VARS {
            if let Some(val) = just_vars.get(var)
                && val.split_whitespace().any(|tok| tok == rec)
            {
                findings.push(ConformanceFinding::new(
                    "off_ci_suites",
                    "justfile",
                    format!(
                        "off-CI suite '{name}' recipe `{rec}` appears in CI tier variable `{var}`"
                    ),
                ));
            }
        }
        for (wf_name, wf_text) in [("ci.yml", &ci_text), ("deep.yml", &deep_text)] {
            if workflow_invokes_recipe(wf_text, &rec) {
                findings.push(ConformanceFinding::new(
                    "off_ci_suites",
                    format!("{WORKFLOWS_DIR}/{wf_name}"),
                    format!("off-CI suite '{name}' recipe `{rec}` is invoked in {wf_name}"),
                ));
            }
        }
    }
}

pub(super) fn check_documents_section(
    binding: &str,
    tracked: &[String],
    findings: &mut Vec<ConformanceFinding>,
) {
    let Some(section) = extract_markdown_section(binding, "## Documents") else {
        findings.push(ConformanceFinding::new(
            "documents",
            BINDING_REL,
            "has no '## Documents' section",
        ));
        return;
    };
    let bullets = parse_bullets(&section);
    if let Some(after) = bullets.get("Prune after")
        && after.trim().parse::<u32>().map_or(true, |n| n == 0)
    {
        findings.push(ConformanceFinding::new(
            "documents",
            BINDING_REL,
            "`- Prune after:` is not a whole number of merges, one or more",
        ));
    }
    let mut globs: Vec<String> = SHIPPED_DOC_GLOBS.iter().map(|s| String::from(*s)).collect();
    globs.push(String::from("docs/features/*/spec.md"));
    let mut seen = BTreeSet::new();
    for row in parse_markdown_table_rows(&section) {
        let name = unwrap_cell(row.first().map_or("", String::as_str));
        let path_cell = row.get(1).map_or("", String::as_str);
        let prune_cell = row.get(2).map_or("", String::as_str).trim();
        if name.starts_with('<') || path_cell.starts_with('<') || prune_cell.starts_with('<') {
            findings.push(ConformanceFinding::new(
                "documents",
                BINDING_REL,
                "the Documents table still has the template's placeholder row",
            ));
            continue;
        }
        if !seen.insert(name.clone()) {
            findings.push(ConformanceFinding::new(
                "documents",
                BINDING_REL,
                format!("the Documents table lists kind '{name}' twice"),
            ));
            continue;
        }
        let row_globs = extract_ticked(path_cell);
        if row_globs.is_empty() {
            findings.push(ConformanceFinding::new(
                "documents",
                BINDING_REL,
                format!("Documents kind '{name}' names no paths in backticks"),
            ));
        }
        let prune_word = prune_cell
            .trim_matches('`')
            .split_whitespace()
            .next()
            .unwrap_or("");
        if prune_word != "never" && prune_word != "pass" {
            findings.push(ConformanceFinding::new(
                "documents",
                BINDING_REL,
                format!("Documents kind '{name}' has Prune of neither `never` nor `pass`"),
            ));
        }
        globs.extend(row_globs);
    }
    for path in tracked {
        let is_md = Path::new(path)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("md"));
        if is_md && !globs.iter().any(|g| glob_matches(g, path)) {
            findings.push(ConformanceFinding::new(
                "documents",
                path.clone(),
                "tracked Markdown file matches no kind in '## Documents'",
            ));
        }
    }
}

pub(super) fn check_optional_sections(binding: &str, findings: &mut Vec<ConformanceFinding>) {
    for heading in [
        "## Formal verification",
        "## Image pins",
        "## Container images",
        "## Recorded outputs",
        "## Expect outputs",
    ] {
        if let Some(section) = extract_markdown_section(binding, heading) {
            for row in parse_markdown_table_rows(&section) {
                if row.iter().any(|c| c.starts_with('<')) {
                    findings.push(ConformanceFinding::new(
                        "pins",
                        BINDING_REL,
                        format!("'{heading}' still has the template's placeholder row"),
                    ));
                    break;
                }
            }
        }
    }
}
