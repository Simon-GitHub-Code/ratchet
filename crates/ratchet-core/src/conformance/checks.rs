#[allow(clippy::wildcard_imports)]
use super::*;
use crate::config::{CONFIG_FILENAME, RatchetConfig, glob_matches};
use crate::triggers::{
    BINDING_REL, extract_markdown_section, parse_binding_gate_rows, parse_markdown_table_rows,
    parse_triggers_table, unwrap_cell,
};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

pub(super) fn check_agent_instructions(
    root: &Path,
    is_full_binding: bool,
    findings: &mut Vec<ConformanceFinding>,
) {
    let (name, text) = if let Ok(t) = fs::read_to_string(root.join("AGENTS.md")) {
        ("AGENTS.md", t)
    } else if let Ok(t) = fs::read_to_string(root.join("CLAUDE.md")) {
        ("CLAUDE.md", t)
    } else {
        findings.push(ConformanceFinding::new(
            "agent_instructions",
            "AGENTS.md (or CLAUDE.md)",
            "missing",
        ));
        return;
    };
    if !text.contains("ratchet:method") {
        findings.push(ConformanceFinding::new(
            "agent_instructions",
            name,
            "does not tell agents to load the ratchet:method skill",
        ));
    }
    if is_full_binding && extract_markdown_section(&text, "## Asking the owner").is_none() {
        findings.push(ConformanceFinding::new(
            "agent_instructions",
            name,
            "has no '## Asking the owner' section; copy it from the template AGENTS.md",
        ));
    }
    let preamble = text.split("\n## ").next().unwrap_or("");
    let mut seen = BTreeSet::new();
    for line in preamble.lines() {
        if let Some(rest) = line.strip_prefix("- ") {
            for plugin in KNOWN_COMPANIONS {
                if (rest.contains(&format!("`{plugin}`"))
                    || rest.contains(&format!("**{plugin}**")))
                    && !seen.insert(plugin)
                {
                    findings.push(ConformanceFinding::new(
                        "companion_lines",
                        name,
                        format!("companion plugin '{plugin}' is listed more than once"),
                    ));
                }
            }
        }
    }
}

pub(super) fn check_ratchet_config(
    root: &Path,
    findings: &mut Vec<ConformanceFinding>,
) -> Option<RatchetConfig> {
    let path = root.join(CONFIG_FILENAME);
    if !path.is_file() {
        return None;
    }
    match RatchetConfig::load(&path) {
        Ok(cfg) => Some(cfg),
        Err(err) => {
            findings.push(ConformanceFinding::new(
                "binding",
                CONFIG_FILENAME,
                err.to_string(),
            ));
            None
        }
    }
}

pub(super) fn check_ratchet_config_parity(
    cfg: &RatchetConfig,
    justfile: Option<&str>,
    tracked: &[String],
    findings: &mut Vec<ConformanceFinding>,
) {
    for gate in &cfg.gates {
        if gate.command.trim_start().starts_with('#') {
            findings.push(ConformanceFinding::new(
                "ratchet_config",
                CONFIG_FILENAME,
                format!(
                    "gate '{}' command starts with '#' and runs as a bash comment no-op",
                    gate.name
                ),
            ));
        }
    }
    if let Some(jf) = justfile {
        let vars = parse_justfile_vars(jf);
        let declared: BTreeSet<&str> = cfg.gates.iter().map(|g| g.name.as_str()).collect();
        for tier_var in ["tier0_gates", "tier1_gates", "tier2_gates"] {
            if let Some(val) = vars.get(tier_var) {
                for gate_name in val.split_whitespace() {
                    if !declared.contains(gate_name) {
                        findings.push(ConformanceFinding::new(
                            "ratchet_config",
                            CONFIG_FILENAME,
                            format!(
                                "justfile {tier_var} declares gate '{gate_name}', which is missing from {CONFIG_FILENAME} [[gate]]"
                            ),
                        ));
                    }
                }
            }
        }
    }
    for part in &cfg.architecture.parts {
        for pat in &part.paths {
            let matched = tracked.iter().any(|path| {
                glob_matches(pat, path) || (pat.ends_with('/') && path.starts_with(pat.as_str()))
            });
            if !matched {
                findings.push(ConformanceFinding::new(
                    "architecture",
                    CONFIG_FILENAME,
                    format!(
                        "architecture part '{}' path glob '{pat}' matches zero files in the repository",
                        part.name
                    ),
                ));
            }
        }
    }
}

pub(super) fn check_binding(
    root: &Path,
    binding: &str,
    tracked: &[String],
    justfile: Option<&str>,
    findings: &mut Vec<ConformanceFinding>,
) {
    if extract_markdown_section(binding, "## Gates").is_none() {
        findings.push(ConformanceFinding::new(
            "binding",
            BINDING_REL,
            "has no '## Gates' section",
        ));
    }
    check_default_branch_line(binding, findings);
    check_architecture_section(root, binding, findings);
    check_topology_section(binding, findings);
    check_entry_points_section(binding, justfile, findings);
    check_gates_section(root, binding, findings);
    check_trigger_kinds_consistency(binding, findings);
    check_suppressions_section(binding, findings);
    check_signs_section(binding, findings);
    check_operability_section(root, binding, findings);
    check_tests_section(binding, findings);
    check_speed_section(binding, findings);
    check_comments_section(binding, findings);
    check_shared_reports_section(binding, justfile, findings);
    check_off_ci_section(root, binding, justfile, findings);
    check_documents_section(binding, tracked, findings);
    check_gate_reads_section(binding, findings);
    check_optional_sections(binding, findings);
    let (_, trigger_problems) = parse_triggers_table(binding);
    for prob in trigger_problems {
        findings.push(ConformanceFinding::new("triggers", BINDING_REL, prob));
    }
}

pub(super) fn check_plugin_pin_line(binding: &str, findings: &mut Vec<ConformanceFinding>) {
    if parse_plugin_pin(binding).is_none() {
        findings.push(ConformanceFinding::new(
            "plugin_pin",
            BINDING_REL,
            "missing `- Ratchet plugin: <version> at <40-hex-sha>` pin line",
        ));
    }
}

pub(super) fn check_glossary(root: &Path, findings: &mut Vec<ConformanceFinding>) {
    if root.join("GLOSSARY-MAP.md").is_file() {
        return;
    }
    let Ok(text) = fs::read_to_string(root.join("GLOSSARY.md")) else {
        findings.push(ConformanceFinding::new(
            "glossary",
            "GLOSSARY.md (or GLOSSARY-MAP.md)",
            "missing",
        ));
        return;
    };
    if extract_markdown_section(&text, "## Language").is_none() {
        findings.push(ConformanceFinding::new(
            "glossary",
            "GLOSSARY.md",
            "has no '## Language' section",
        ));
    } else if text.contains("<project>") {
        findings.push(ConformanceFinding::new(
            "glossary",
            "GLOSSARY.md",
            "still names '<project>'; name the project",
        ));
    }
}

pub(super) fn check_brief(root: &Path, findings: &mut Vec<ConformanceFinding>) {
    let rel = "docs/design-brief.md";
    let Ok(text) = fs::read_to_string(root.join(rel)) else {
        findings.push(ConformanceFinding::new("brief", rel, "missing"));
        return;
    };
    for heading in ["## Slice one", "## Explicitly out"] {
        if extract_markdown_section(&text, heading).is_none() {
            findings.push(ConformanceFinding::new(
                "brief",
                rel,
                format!("has no '{heading}' section"),
            ));
        }
    }
}

pub(super) fn numbered_md_files(dir: &Path) -> Vec<(u32, String, std::path::PathBuf)> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(stem) = name.strip_suffix(".md") else {
            continue;
        };
        if stem.len() > 5
            && stem.as_bytes()[4] == b'-'
            && let Ok(num) = stem[..4].parse::<u32>()
        {
            found.push((num, name, p));
        }
    }
    found.sort_by(|a, b| a.1.cmp(&b.1));
    found
}

fn check_adr_front_matter(
    rel: &str,
    text: &str,
    adrs: &BTreeSet<u32>,
    findings: &mut Vec<ConformanceFinding>,
) {
    let body = if let Some(after) = text.strip_prefix("---\n") {
        let Some((fm, rest)) = after.split_once("\n---\n") else {
            findings.push(ConformanceFinding::new(
                "adrs",
                rel,
                "opens with a '# ' title, optionally after 'status:' front matter",
            ));
            return;
        };
        let mut status: Option<&str> = None;
        let mut superseded_by: Option<&str> = None;
        for line in fm.lines() {
            if let Some(s) = line.strip_prefix("status: ") {
                status = Some(s.trim());
            } else if let Some(b) = line.strip_prefix("superseded-by: ") {
                superseded_by = Some(b.trim());
            }
        }
        if let Some(st) = status {
            let valid = matches!(
                st,
                "proposed" | "accepted" | "deprecated" | "rejected" | "superseded"
            ) || st
                .strip_prefix("superseded by ADR-")
                .is_some_and(|n| n.len() == 4 && n.bytes().all(|b| b.is_ascii_digit()));
            if !valid {
                findings.push(ConformanceFinding::new(
                    "adrs",
                    rel,
                    format!(
                        "status '{st}' is not proposed|accepted|deprecated|rejected|superseded"
                    ),
                ));
            }
            if st == "superseded" && superseded_by.is_none() {
                findings.push(ConformanceFinding::new(
                    "adrs",
                    rel,
                    "a superseded ADR names its successor: 'superseded-by: NNNN'",
                ));
            }
        }
        if let Some(by) = superseded_by
            && by.parse::<u32>().ok().is_none_or(|n| !adrs.contains(&n))
        {
            findings.push(ConformanceFinding::new(
                "adrs",
                rel,
                format!("superseded-by: {by} names no ADR in docs/adr"),
            ));
        }
        rest.trim_start_matches('\n')
    } else {
        text
    };
    if !body.starts_with("# ") {
        findings.push(ConformanceFinding::new(
            "adrs",
            rel,
            "opens with a '# ' title, optionally after 'status:' front matter",
        ));
    }
}

pub(super) fn check_adrs(root: &Path, required: bool, findings: &mut Vec<ConformanceFinding>) {
    let dir = root.join("docs/adr");
    if !dir.is_dir() {
        if required {
            findings.push(ConformanceFinding::new("adrs", "docs/adr", "missing"));
        }
        return;
    }
    let files = numbered_md_files(&dir);
    if files.is_empty() {
        if required {
            findings.push(ConformanceFinding::new(
                "adrs",
                "docs/adr",
                "no NNNN-<slug>.md record",
            ));
        }
        return;
    }
    let numbers: Vec<u32> = files.iter().map(|(n, _, _)| *n).collect();
    let expected: Vec<u32> = (1..=u32::try_from(numbers.len()).unwrap_or(u32::MAX)).collect();
    if numbers != expected {
        findings.push(ConformanceFinding::new(
            "adrs",
            "docs/adr",
            format!("numbering has gaps or duplicates: {numbers:?}"),
        ));
    }
    let adrs: BTreeSet<u32> = numbers.iter().copied().collect();
    let names: BTreeSet<String> = files.iter().map(|(_, name, _)| name.clone()).collect();
    for (num, name, path) in &files {
        let rel = format!("docs/adr/{name}");
        let text = fs::read_to_string(path).unwrap_or_default();
        check_adr_front_matter(&rel, &text, &adrs, findings);
        match extract_markdown_section(&text, "## Refutation criterion") {
            None => findings.push(ConformanceFinding::new(
                "adrs",
                &rel,
                "has no '## Refutation criterion' section",
            )),
            Some(sec) if sec.trim().is_empty() => findings.push(ConformanceFinding::new(
                "adrs",
                &rel,
                "'## Refutation criterion' names no observation that would show it wrong",
            )),
            Some(_) => {}
        }
        if *num == 1 && !text.contains("Ratchet method") {
            findings.push(ConformanceFinding::new(
                "adrs",
                &rel,
                "ADR 0001 records adopting the Ratchet method",
            ));
        }
    }
    let mut cite_targets = vec![String::from(BINDING_REL), String::from(THRESHOLDS_REL)];
    for (_, name, _) in &files {
        cite_targets.push(format!("docs/adr/{name}"));
    }
    for rel in cite_targets {
        let Ok(text) = fs::read_to_string(root.join(&rel)) else {
            continue;
        };
        let mut seen = BTreeSet::new();
        let mut rest = text.as_str();
        while let Some(idx) = rest.find("docs/adr/") {
            let after = &rest[idx + 9..];
            let token: String = after
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.'))
                .collect();
            if Path::new(&token)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
                && token.len() > 8
                && token.as_bytes()[..4].iter().all(u8::is_ascii_digit)
                && token.as_bytes()[4] == b'-'
                && seen.insert(token.clone())
                && !names.contains(&token)
            {
                findings.push(ConformanceFinding::new(
                    "adrs",
                    &rel,
                    format!("references missing ADR docs/adr/{token}"),
                ));
            }
            rest = after;
        }
        if rel == THRESHOLDS_REL {
            let mut seen_nums = BTreeSet::new();
            for num in extract_adr_numbers(&text) {
                if seen_nums.insert(num) && !adrs.contains(&num) {
                    findings.push(ConformanceFinding::new(
                        "adrs",
                        &rel,
                        format!("cites ADR {num:04}, which docs/adr does not hold"),
                    ));
                }
            }
        }
    }
}

fn check_default_branch_line(binding: &str, findings: &mut Vec<ConformanceFinding>) {
    let found = binding.lines().find_map(|l| {
        l.trim()
            .strip_prefix("- Default branch:")
            .map(|r| r.trim().trim_matches('`').trim())
    });
    if found.is_none_or(|v| v.is_empty() || v.starts_with('<')) {
        findings.push(ConformanceFinding::new(
            "default_branch",
            BINDING_REL,
            "missing or unfilled '- Default branch:' line",
        ));
    }
}

fn check_topology_section(binding: &str, findings: &mut Vec<ConformanceFinding>) {
    let Some(section) = extract_markdown_section(binding, "## Architecture") else {
        return;
    };
    let bullets = parse_bullets(&section);
    if let Some(val) = bullets.get("Composition root") {
        let trimmed = val.trim().trim_matches('`').trim();
        if trimmed.is_empty() || trimmed.starts_with('<') {
            findings.push(ConformanceFinding::new(
                "topology",
                BINDING_REL,
                "'- Composition root:' is still unfilled",
            ));
        } else if let Some(reason) = trimmed.strip_prefix("none:")
            && reason.trim().len() < 10
        {
            findings.push(ConformanceFinding::new(
                "topology",
                BINDING_REL,
                "'- Composition root: none:' needs a reason of 10+ characters",
            ));
        }
    }
}

pub(super) fn check_trigger_kinds_consistency(
    binding: &str,
    findings: &mut Vec<ConformanceFinding>,
) {
    let (kinds, _) = parse_triggers_table(binding);
    let declared: BTreeSet<&str> = kinds.iter().map(|k| k.name.as_str()).collect();
    for row in parse_binding_gate_rows(binding) {
        if let Some(expr) = row.later_trigger() {
            for token in expr.split(|c: char| c.is_whitespace() || matches!(c, '(' | ')')) {
                if let Some(code_kind) = token.strip_prefix("code:")
                    && !code_kind.is_empty()
                    && !declared.contains(code_kind)
                {
                    findings.push(ConformanceFinding::new(
                        "trigger_kinds",
                        BINDING_REL,
                        format!(
                            "gate '{}' waits on `code:{code_kind}`, which '## Triggers' does not declare",
                            row.question
                        ),
                    ));
                }
            }
        }
    }
}

fn check_suppressions_section(binding: &str, findings: &mut Vec<ConformanceFinding>) {
    let Some(section) = extract_markdown_section(binding, "## Suppressions") else {
        findings.push(ConformanceFinding::new(
            "suppressions",
            BINDING_REL,
            "has no '## Suppressions' section",
        ));
        return;
    };
    let rows = parse_markdown_table_rows(&section);
    if rows.is_empty() {
        findings.push(ConformanceFinding::new(
            "suppressions",
            BINDING_REL,
            "the Suppressions section has no rows",
        ));
        return;
    }
    for row in &rows {
        if row.iter().any(|c| c.starts_with('<')) {
            findings.push(ConformanceFinding::new(
                "suppressions",
                BINDING_REL,
                "the Suppressions table still has the template's placeholder row",
            ));
            break;
        }
        if row.len() >= 3 {
            let rule = unwrap_cell(&row[2]).to_ascii_lowercase();
            if !matches!(rule.as_str(), "rises" | "never" | "kept") && !rule.starts_with("none:") {
                findings.push(ConformanceFinding::new(
                    "suppressions",
                    BINDING_REL,
                    format!(
                        "Suppressions row '{}' has invalid rule '{rule}'",
                        unwrap_cell(&row[0])
                    ),
                ));
            }
        }
    }
}

fn check_signs_section(binding: &str, findings: &mut Vec<ConformanceFinding>) {
    let Some(section) = extract_markdown_section(binding, "## Life event signs")
        .or_else(|| extract_markdown_section(binding, "## Signs"))
    else {
        findings.push(ConformanceFinding::new(
            "signs",
            BINDING_REL,
            "has no '## Signs' or '## Life event signs' section",
        ));
        return;
    };
    for row in parse_markdown_table_rows(&section) {
        if row.iter().any(|c| c.starts_with('<')) {
            findings.push(ConformanceFinding::new(
                "signs",
                BINDING_REL,
                "the Signs table still has the template's placeholder row",
            ));
            break;
        }
    }
}

fn check_operability_section(root: &Path, binding: &str, findings: &mut Vec<ConformanceFinding>) {
    let rows = parse_binding_gate_rows(binding);
    let is_bound = |q: &str| rows.iter().any(|r| r.question == q && r.is_bound());
    if (is_bound("telemetry emitted") || is_bound("telemetry arrives"))
        && extract_markdown_section(binding, "## Telemetry").is_none()
    {
        findings.push(ConformanceFinding::new(
            "operability",
            BINDING_REL,
            "a telemetry gate is bound and '## Telemetry' is missing",
        ));
    }
    if is_bound("changed flags off and on") || is_bound("no flag past its removal date") {
        if extract_markdown_section(binding, "## Feature flags").is_none() {
            findings.push(ConformanceFinding::new(
                "operability",
                BINDING_REL,
                "a feature-flag gate is bound and '## Feature flags' is missing",
            ));
        }
        if !root.join("flags.toml").is_file() {
            findings.push(ConformanceFinding::new(
                "operability",
                "flags.toml",
                "missing while a feature-flag gate is bound",
            ));
        }
    }
}

fn check_gate_reads_section(binding: &str, findings: &mut Vec<ConformanceFinding>) {
    let Some(section) = extract_markdown_section(binding, "## Gate reads") else {
        return;
    };
    let known: BTreeSet<String> = parse_binding_gate_rows(binding)
        .into_iter()
        .map(|r| r.gate().to_owned())
        .filter(|g| !g.is_empty())
        .collect();
    for line in section.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("- ")
            && let Some((gate_raw, paths_raw)) = rest.split_once(':')
        {
            let gate = gate_raw.trim().trim_matches('`');
            if !known.is_empty() && !known.contains(gate) {
                findings.push(ConformanceFinding::new(
                    "gate_reads",
                    BINDING_REL,
                    format!("'## Gate reads' has a bullet for '{gate}', no entry point"),
                ));
            }
            if extract_ticked(paths_raw).is_empty() {
                findings.push(ConformanceFinding::new(
                    "gate_reads",
                    BINDING_REL,
                    format!("'## Gate reads' has an empty bullet for '{gate}'"),
                ));
            }
        }
    }
}
