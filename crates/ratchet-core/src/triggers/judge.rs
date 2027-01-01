use crate::json::JsonValue;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::process::Command;

use super::{
    BINDING_REL, OwedTrigger, Regex, TriggerKind, TriggerMatch, TriggersReport,
    apply_outbound_call_trigger, apply_ui_e2e_trigger, check_declined_deployed_reevaluation,
    compute_owed_triggers_for_lifecycle, default_trigger_kinds, extract_markdown_section,
    find_outbound_call_evidence, format_listing, list_tracked_files, parse_binding_gate_rows,
    parse_life_events, parse_trigger_expr, parse_triggers_table, read_project_lifecycle,
    scan_kinds, trigger_code_kinds, unbound_outbound_call_rows, unwrap_cell,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriggerJudgeOutcome {
    pub passed: bool,
    pub lines: Vec<String>,
}

impl TriggerJudgeOutcome {
    #[must_use]
    pub fn format_text(&self) -> String {
        let mut out = String::new();
        for line in &self.lines {
            out.push_str(line);
            out.push('\n');
        }
        out
    }
}

fn git_raw_triggers(root: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

fn tracked_files_at_ref(root: &Path, rev: &str) -> Vec<String> {
    let raw =
        git_raw_triggers(root, &["ls-tree", "-r", "--name-only", "-z", rev]).unwrap_or_default();
    let mut files: Vec<String> = raw
        .split('\0')
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect();
    files.sort();
    files
}

pub(super) fn scan_kinds_at_ref(
    root: &Path,
    kinds: &[TriggerKind],
    rev: &str,
) -> Vec<TriggerMatch> {
    let tracked = tracked_files_at_ref(root, rev);
    let mut file_cache: BTreeMap<String, String> = BTreeMap::new();
    let mut results = Vec::with_capacity(kinds.len());
    for kind in kinds {
        if !kind.never.is_empty() {
            results.push(TriggerMatch {
                name: kind.name.clone(),
                count: 0,
                never: kind.never.clone(),
                instances: Vec::new(),
            });
            continue;
        }
        let matched: Vec<String> = tracked
            .iter()
            .filter(|path| kind.matches_path(path))
            .cloned()
            .collect();
        let instances = match &kind.pattern {
            None => matched,
            Some(pat) => match Regex::compile(pat) {
                Err(_) => Vec::new(),
                Ok(regex) => {
                    let mut hits = Vec::new();
                    for path in matched {
                        let content = file_cache.entry(path.clone()).or_insert_with(|| {
                            let spec = format!("{rev}:{path}");
                            git_raw_triggers(root, &["show", &spec]).unwrap_or_default()
                        });
                        for (idx, line) in content.lines().enumerate() {
                            if regex.is_match(line) {
                                hits.push(format!("{path}:{}", idx + 1));
                            }
                        }
                    }
                    hits
                }
            },
        };
        let count = instances.len();
        results.push(TriggerMatch {
            name: kind.name.clone(),
            count,
            never: String::new(),
            instances,
        });
    }
    results
}

pub(super) fn held_before(root: &Path, base: &str, kind: &TriggerKind) -> Option<String> {
    let raw = git_raw_triggers(
        root,
        &[
            "log",
            "-m",
            "--first-parent",
            "--no-renames",
            "--name-only",
            "--format=%x00%H",
            base,
        ],
    )?;
    for (commit, names_text) in raw
        .split('\0')
        .skip(1)
        .filter_map(|block| block.split_once('\n'))
    {
        let touches_kind = names_text
            .lines()
            .filter(|p| !p.is_empty())
            .any(|p| kind.matches_path(p));
        if touches_kind {
            let found = scan_kinds_at_ref(root, std::slice::from_ref(kind), commit);
            if found.first().is_some_and(|m| m.count > 0) {
                return Some(commit.to_owned());
            }
        }
    }
    None
}

#[must_use]
pub fn judge_triggers(root: &Path, explicit_base: Option<&str>) -> TriggerJudgeOutcome {
    let Some(base) = crate::gates::base_commit(root, explicit_base) else {
        return TriggerJudgeOutcome {
            passed: true,
            lines: vec![String::from(
                "triggers: green: there is no commit to compare the tree with; nothing is judged",
            )],
        };
    };
    let spec = format!("{base}:{BINDING_REL}");
    let Some(before_binding) = git_raw_triggers(root, &["show", &spec]) else {
        let short: String = base.chars().take(9).collect();
        return TriggerJudgeOutcome {
            passed: true,
            lines: vec![format!(
                "triggers: green: the base {short} holds no {BINDING_REL}, so this change is the adoption and nothing is judged; the route lists what is owed"
            )],
        };
    };
    let (kinds, _) = parse_triggers_table(&before_binding);
    let head_binding = fs::read_to_string(root.join(BINDING_REL)).unwrap_or_default();
    let bound_at_head: BTreeSet<String> = parse_binding_gate_rows(&head_binding)
        .into_iter()
        .filter(|row| row.later_trigger().is_none())
        .map(|row| row.question)
        .collect();
    let at_base = scan_kinds_at_ref(root, &kinds, &base);
    let head_tracked = list_tracked_files(root);
    let at_head = scan_kinds(root, &kinds, &head_tracked);
    let before_rows = parse_binding_gate_rows(&before_binding);
    let before_events = parse_life_events(&before_binding);
    let lifecycle = read_project_lifecycle(root);
    let owing: Vec<OwedTrigger> =
        compute_owed_triggers_for_lifecycle(&before_rows, &at_head, &before_events, &lifecycle)
            .into_iter()
            .filter(|row| !bound_at_head.contains(&row.question))
            .collect();

    let mut notes = Vec::new();
    let mut problems = Vec::new();
    let unbound_outbound = unbound_outbound_call_rows(&head_binding);
    if !unbound_outbound.is_empty() {
        let outbound_ev = find_outbound_call_evidence(root, &head_binding, &head_tracked);
        if !outbound_ev.is_empty() {
            let names: Vec<&str> = unbound_outbound
                .iter()
                .map(|r| r.question.as_str())
                .collect();
            problems.push(format!(
                "triggers: 'outbound-call' detected ({}) while outbound safeguard rows remain `later:`: {}",
                format_listing(&outbound_ev),
                names.join(", ")
            ));
        }
    }
    for (idx, kind) in kinds.iter().enumerate() {
        let rows: Vec<&OwedTrigger> = owing.iter().filter(|r| r.name == kind.name).collect();
        let before_inst = &at_base[idx].instances;
        let head_inst = &at_head[idx].instances;
        if rows.is_empty() || head_inst.len() <= before_inst.len() {
            continue;
        }
        let names = rows
            .iter()
            .map(|r| r.question.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let earlier = if before_inst.is_empty() {
            held_before(root, &base, kind)
        } else {
            None
        };
        if before_inst.is_empty() && earlier.is_none() {
            notes.push(format!(
                "triggers: note: '{}' has arrived ({}) and owes {names}; the change that brings a kind is free. Run /ratchet:safeguard next to bind them before another is added (ADR 0030)",
                kind.name,
                format_listing(head_inst)
            ));
            continue;
        }
        let before_set: BTreeSet<&str> = before_inst.iter().map(String::as_str).collect();
        let added: Vec<String> = head_inst
            .iter()
            .filter(|label| !before_set.contains(label.as_str()))
            .cloned()
            .collect();
        let (held, adr) = match earlier {
            None => (
                format!("the base already held {}", before_inst.len()),
                "0028",
            ),
            Some(ref commit) => {
                let short: String = commit.chars().take(9).collect();
                (
                    format!(
                        "the base holds none but {short} did, so it is returning, not arriving,"
                    ),
                    "0048",
                )
            }
        };
        problems.push(format!(
            "triggers: '{}' gained {} instance(s) ({}) while {held} and these rows are still `later:`: {names}. Run /ratchet:safeguard to bind them before adding more (ADR {adr})",
            kind.name,
            added.len(),
            format_listing(&added)
        ));
    }

    let life_only_events: BTreeSet<String> = owing
        .iter()
        .filter(|row| {
            parse_trigger_expr(&row.trigger).is_ok_and(|expr| trigger_code_kinds(&expr).is_empty())
        })
        .map(|row| row.name.clone())
        .collect();
    for event in life_only_events {
        let target = format!("life:{event}");
        let names = owing
            .iter()
            .filter(|r| r.trigger == target)
            .map(|r| r.question.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        notes.push(format!(
            "triggers: note: life event '{event}' is declared and owes {names}; run /ratchet:safeguard to bind them (ADR 0028)"
        ));
    }

    let passed = problems.is_empty();
    let short_base: String = base.chars().take(12).collect();
    let verdict = if passed { "green" } else { "red" };
    let mut lines = notes;
    lines.extend(problems);
    lines.push(format!("triggers: {verdict} against {short_base}"));
    TriggerJudgeOutcome { passed, lines }
}

#[must_use]
pub fn scan_repo_triggers(root: &Path) -> TriggersReport {
    let binding_text = fs::read_to_string(root.join(BINDING_REL)).unwrap_or_default();
    let (parsed_kinds, mut problems) = parse_triggers_table(&binding_text);
    let (source, kinds) = if parsed_kinds.is_empty() && problems.is_empty() {
        (String::from("built-in"), default_trigger_kinds())
    } else {
        (String::from(BINDING_REL), parsed_kinds)
    };
    let tracked = list_tracked_files(root);
    let mut matches = scan_kinds(root, &kinds, &tracked);
    apply_ui_e2e_trigger(root, &tracked, &mut matches);
    let outbound_ev = find_outbound_call_evidence(root, &binding_text, &tracked);
    apply_outbound_call_trigger(&outbound_ev, &mut matches, &mut problems);
    let gate_rows = parse_binding_gate_rows(&binding_text);
    let life_events = parse_life_events(&binding_text);
    let lifecycle = read_project_lifecycle(root);
    let mut owed =
        compute_owed_triggers_for_lifecycle(&gate_rows, &matches, &life_events, &lifecycle);
    if !outbound_ev.is_empty() {
        for row in unbound_outbound_call_rows(&binding_text) {
            if !owed.iter().any(|o| o.question == row.question) {
                owed.push(OwedTrigger {
                    question: row.question.clone(),
                    trigger: row
                        .later_trigger()
                        .unwrap_or("code:outbound-call")
                        .to_owned(),
                    name: String::from("outbound-call"),
                    count: outbound_ev.len(),
                });
            }
        }
    }
    check_declined_deployed_reevaluation(
        root,
        &tracked,
        &life_events,
        &lifecycle,
        &mut problems,
        &mut owed,
    );
    TriggersReport {
        source,
        kinds: matches,
        owed,
        problems,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwedArchitectureReview {
    pub question: String,
    pub trigger: String,
    pub name: String,
    pub count: usize,
    pub reopens: String,
}

const REVIEW_QUESTION: &str = "architecture reviewed when its shape changes";

pub(super) fn is_iso_date(raw: &str) -> bool {
    let b = raw.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b[0..4].iter().all(u8::is_ascii_digit)
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[8..10].iter().all(u8::is_ascii_digit)
}

fn section_has_content(text: &str, heading: &str) -> bool {
    extract_markdown_section(text, heading).is_some_and(|s| !s.trim().is_empty())
}

fn count_option_bullets(section: &str) -> usize {
    section
        .lines()
        .filter(|line| {
            if let Some(rest) = line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")) {
                return rest.chars().next().is_some_and(|c| !c.is_whitespace());
            }
            let digits_end = line.bytes().take_while(u8::is_ascii_digit).count();
            digits_end > 0
                && line[digits_end..]
                    .strip_prefix(". ")
                    .is_some_and(|r| r.chars().next().is_some_and(|c| !c.is_whitespace()))
        })
        .count()
}

pub(super) fn settled_review_keys(root: &Path, tracked: &[String]) -> BTreeSet<String> {
    let mut settled = BTreeSet::new();
    for path in tracked {
        if !path.starts_with("docs/adr/")
            || !Path::new(path)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
        {
            continue;
        }
        let Ok(text) = fs::read_to_string(root.join(path)) else {
            continue;
        };
        let Some(review_line) = text
            .lines()
            .find_map(|l| l.strip_prefix("- Architecture review:"))
        else {
            continue;
        };
        let outcome = text
            .lines()
            .find_map(|l| l.strip_prefix("- Outcome:"))
            .map(unwrap_cell);
        let decided_ok = text
            .lines()
            .find_map(|l| l.strip_prefix("- Decided:"))
            .is_some_and(|d| is_iso_date(d.trim()));
        let valid_outcome = matches!(outcome.as_deref(), Some("holds" | "changes"));
        let options_ok = outcome.as_deref() != Some("changes")
            || extract_markdown_section(&text, "## Considered options")
                .is_some_and(|s| count_option_bullets(&s) >= 2);
        if valid_outcome
            && decided_ok
            && section_has_content(&text, "## Decision")
            && section_has_content(&text, "## Refutation criterion")
            && options_ok
        {
            for key in review_line.split(',').map(unwrap_cell) {
                if !key.is_empty() {
                    settled.insert(key);
                }
            }
        }
    }
    settled
}

#[must_use]
pub fn scan_owed_reviews(root: &Path) -> Vec<OwedArchitectureReview> {
    let binding_text = fs::read_to_string(root.join(BINDING_REL)).unwrap_or_default();
    let gate_rows = parse_binding_gate_rows(&binding_text);
    let bound = gate_rows
        .iter()
        .any(|row| row.question == REVIEW_QUESTION && row.is_shipped());
    if !bound {
        return Vec::new();
    }
    let (kinds, _) = parse_triggers_table(&binding_text);
    let tracked = list_tracked_files(root);
    let matches = scan_kinds(root, &kinds, &tracked);
    let counts: BTreeMap<&str, usize> =
        matches.iter().map(|m| (m.name.as_str(), m.count)).collect();
    let life_events = parse_life_events(&binding_text);
    let settled = settled_review_keys(root, &tracked);
    let reopening = crate::application_types::load_catalogue().architecture;
    let mut owed = Vec::new();
    for (key, reopens) in reopening {
        if settled.contains(&key) {
            continue;
        }
        if let Some(kind_name) = key.strip_prefix("code:") {
            let count = counts.get(kind_name).copied().unwrap_or(0);
            if count > 0 {
                let name = kind_name.to_owned();
                owed.push(OwedArchitectureReview {
                    question: String::from("architecture review"),
                    trigger: key,
                    name,
                    count,
                    reopens,
                });
            }
        } else if let Some(event_name) = key.strip_prefix("life:")
            && life_events.contains(event_name)
        {
            let name = event_name.to_owned();
            owed.push(OwedArchitectureReview {
                question: String::from("architecture review"),
                trigger: key,
                name,
                count: 0,
                reopens,
            });
        }
    }
    owed
}

#[must_use]
pub fn format_owed_reviews_json(reviews: &[OwedArchitectureReview]) -> String {
    JsonValue::Array(
        reviews
            .iter()
            .map(|r| {
                JsonValue::Object(vec![
                    (String::from("question"), JsonValue::Str(r.question.clone())),
                    (String::from("trigger"), JsonValue::Str(r.trigger.clone())),
                    (String::from("name"), JsonValue::Str(r.name.clone())),
                    (String::from("count"), JsonValue::U64(r.count as u64)),
                    (String::from("reopens"), JsonValue::Str(r.reopens.clone())),
                ])
            })
            .collect(),
    )
    .to_json()
}
