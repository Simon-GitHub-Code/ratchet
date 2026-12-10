use std::collections::{HashMap, HashSet};
use std::path::Path;

use ratchet_core::JsonValue;
use ratchet_core::git::MergeBaseFile;

const GLOSSARY: &str = "GLOSSARY.md";
const CONTRACT_DIRS: [&str; 3] = [
    "tests/contracts/",
    "tests/regressions/",
    "tests/acceptance/",
];
const GROUND_TRUTH_PREFIX: &str = "tests/ground-truth/";
const ADR_PREFIX: &str = "docs/adr/";
const RECORD_PREFIXES: [&str; 2] = ["docs/incidents/", "docs/disputes/"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchSection {
    pub verb: String,
    pub path: String,
    pub body: String,
    pub moved: bool,
}

#[must_use]
pub fn parse_patch_sections(text: &str) -> Vec<PatchSection> {
    let mut headers: Vec<(usize, usize, String, String)> = Vec::new();
    let mut offset = 0;
    for line in text.split('\n') {
        let trimmed = line.strip_suffix('\r').unwrap_or(line);
        let line_len = line.len();
        for verb in ["Add File", "Update File", "Delete File", "Move to"] {
            let prefix = format!("*** {verb}: ");
            if let Some(rest) = trimmed.strip_prefix(&prefix) {
                headers.push((
                    offset,
                    offset + line_len,
                    String::from(verb),
                    String::from(rest.trim()),
                ));
                break;
            }
        }
        offset += line_len + 1;
    }
    let mut sections = Vec::with_capacity(headers.len());
    for (idx, (_, end_header, verb, path)) in headers.iter().enumerate() {
        let next_start = headers
            .get(idx + 1)
            .map_or(text.len(), |(start, _, _, _)| *start);
        let raw_body = text.get(*end_header..next_start).unwrap_or("");
        let body_cut = raw_body
            .find("\n*** End Patch")
            .map_or(raw_body, |pos| &raw_body[..pos]);
        let body = body_cut
            .strip_prefix('\r')
            .unwrap_or(body_cut)
            .strip_prefix('\n')
            .unwrap_or(body_cut);
        let moved = verb == "Update File"
            && headers
                .get(idx + 1)
                .is_some_and(|(_, _, next_verb, _)| next_verb == "Move to");
        sections.push(PatchSection {
            verb: verb.clone(),
            path: path.clone(),
            body: String::from(body),
            moved,
        });
    }
    sections
}

#[must_use]
pub fn patch_after(section: &PatchSection, existing: Option<&str>) -> Option<String> {
    let lines: Vec<&str> = section
        .body
        .lines()
        .filter(|line| *line != "*** End of File")
        .collect();
    if section.verb == "Add File" {
        if lines.is_empty() || lines.iter().any(|line| !line.starts_with('+')) {
            return None;
        }
        let joined: Vec<&str> = lines.iter().map(|line| &line[1..]).collect();
        return Some(format!("{}\n", joined.join("\n")));
    }
    let mut hunks: Vec<Vec<&str>> = Vec::new();
    for line in &lines {
        if line.starts_with("@@") {
            hunks.push(Vec::new());
        } else if let Some(current) = hunks.last_mut()
            && line.starts_with([' ', '-', '+'])
        {
            current.push(line);
        } else {
            return None;
        }
    }
    if hunks.is_empty() || hunks.iter().any(Vec::is_empty) {
        return None;
    }
    let mut text = String::from(existing.unwrap_or(""));
    for hunk in hunks {
        let old_lines: Vec<&str> = hunk
            .iter()
            .filter(|line| line.starts_with([' ', '-']))
            .map(|line| &line[1..])
            .collect();
        let new_lines: Vec<&str> = hunk
            .iter()
            .filter(|line| line.starts_with([' ', '+']))
            .map(|line| &line[1..])
            .collect();
        let old = old_lines.join("\n");
        let new = new_lines.join("\n");
        if old.is_empty() {
            if !text.is_empty() {
                return None;
            }
            text = format!("{new}\n");
        } else if text.matches(&old).count() != 1 {
            return None;
        } else {
            text = text.replacen(&old, &new, 1);
        }
    }
    Some(text)
}

fn apply_single_edit(text: &str, edit: &JsonValue) -> Option<String> {
    let old = edit.get("old_string").and_then(JsonValue::as_str)?;
    let new = edit.get("new_string").and_then(JsonValue::as_str)?;
    let replace_all = match edit.get("replace_all") {
        None => false,
        Some(val) => val.as_bool()?,
    };
    if old.is_empty() {
        return text.is_empty().then(|| String::from(new));
    }
    let count = text.matches(old).count();
    if count == 0 || (!replace_all && count > 1) {
        return None;
    }
    Some(text.replace(old, new))
}

#[must_use]
pub fn written_from_tool(
    tool: &str,
    tool_input: &JsonValue,
    existing: Option<&str>,
) -> Option<String> {
    if tool == "Write" {
        let content = tool_input.get("content").and_then(JsonValue::as_str)?;
        let append = tool_input
            .get("append")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false);
        return Some(if append {
            format!("{}{content}", existing.unwrap_or(""))
        } else {
            String::from(content)
        });
    }
    if tool == "Edit" {
        return apply_single_edit(existing.unwrap_or(""), tool_input);
    }
    if tool == "MultiEdit" {
        let edits = tool_input.get("edits").and_then(JsonValue::as_array)?;
        if edits.is_empty() {
            return None;
        }
        let mut current = String::from(existing.unwrap_or(""));
        for edit in edits {
            current = apply_single_edit(&current, edit)?;
        }
        return Some(current);
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum GlossaryItemKind {
    Heading,
    Loose,
    Entry,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct GlossaryItem {
    kind: GlossaryItemKind,
    text: String,
    under: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct GlossaryEntry {
    term: String,
    lines: Vec<String>,
    avoid: Vec<String>,
}

struct GlossaryDoc {
    outline: Vec<GlossaryItem>,
    entries: HashMap<String, GlossaryEntry>,
}

fn fold_term(name: &str) -> String {
    let cleaned = name
        .trim()
        .trim_matches(|c| matches!(c, '`' | '*' | '_' | ' '))
        .to_lowercase();
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn parse_term_line(line: &str) -> Option<String> {
    let rest = line.strip_prefix("**")?;
    if let Some(idx) = rest.find(":**") {
        let term = rest[..idx].trim();
        return (!term.is_empty() && !term.contains('*')).then(|| String::from(term));
    }
    let idx = rest.find("**")?;
    let term = rest[..idx].trim();
    let after = rest[idx + 2..].trim_start();
    (after.starts_with(':') && !term.is_empty() && !term.contains('*')).then(|| String::from(term))
}

fn heading_level(line: &str) -> Option<usize> {
    let hashes = line.bytes().take_while(|&b| b == b'#').count();
    let rest = &line[hashes..];
    ((1..=6).contains(&hashes) && rest.starts_with([' ', '\t']) && !rest.trim().is_empty())
        .then_some(hashes)
}

#[allow(clippy::too_many_lines)]
fn parse_glossary(text: &str) -> Result<GlossaryDoc, String> {
    let mut outline: Vec<GlossaryItem> = Vec::new();
    let mut entries: HashMap<String, GlossaryEntry> = HashMap::new();
    let mut folded: HashSet<String> = HashSet::new();
    let mut under = String::new();
    let mut current_term: Option<String> = None;
    let mut current_lines: Vec<String> = Vec::new();
    let mut current_avoid: Vec<String> = Vec::new();

    let close_term = |term_opt: &mut Option<String>,
                      lines: &mut Vec<String>,
                      avoid: &mut Vec<String>,
                      entries_map: &mut HashMap<String, GlossaryEntry>,
                      outline_vec: &mut Vec<GlossaryItem>,
                      cur_under: &str| {
        if let Some(term) = term_opt.take() {
            while lines.last().is_some_and(String::is_empty) {
                lines.pop();
            }
            entries_map.insert(
                term.clone(),
                GlossaryEntry {
                    term: term.clone(),
                    lines: std::mem::take(lines),
                    avoid: std::mem::take(avoid),
                },
            );
            outline_vec.push(GlossaryItem {
                kind: GlossaryItemKind::Entry,
                text: term,
                under: String::from(cur_under),
            });
        }
    };

    for (idx, raw) in text.split('\n').enumerate() {
        let number = idx + 1;
        let line = raw.trim_end();
        let flush = line.trim_start();
        let is_heading = heading_level(flush).is_some();
        let parsed_term = parse_term_line(flush);
        let is_avoid = flush.starts_with("_Avoid_:");
        if flush != line && (is_heading || parsed_term.is_some() || is_avoid) {
            return Err(format!(
                "line {number} is an indented heading, term or _Avoid_ line"
            ));
        }
        if let Some(term) = parsed_term {
            close_term(
                &mut current_term,
                &mut current_lines,
                &mut current_avoid,
                &mut entries,
                &mut outline,
                &under,
            );
            let key = fold_term(&term);
            if !folded.insert(key) {
                return Err(format!("it defines {term} twice"));
            }
            current_term = Some(term);
            current_lines.push(String::from(line));
        } else if is_heading {
            close_term(
                &mut current_term,
                &mut current_lines,
                &mut current_avoid,
                &mut entries,
                &mut outline,
                &under,
            );
            outline.push(GlossaryItem {
                kind: GlossaryItemKind::Heading,
                text: String::from(line),
                under: String::new(),
            });
            under = String::from(line);
        } else if current_term.is_none() {
            if !line.is_empty() {
                outline.push(GlossaryItem {
                    kind: GlossaryItemKind::Loose,
                    text: String::from(line),
                    under: under.clone(),
                });
            }
        } else if let Some(avoid_rest) = line.strip_prefix("_Avoid_:") {
            for part in avoid_rest.split(',') {
                let item = part.trim();
                if !item.is_empty() {
                    current_avoid.push(String::from(item));
                }
            }
        } else {
            current_lines.push(String::from(line));
        }
    }
    close_term(
        &mut current_term,
        &mut current_lines,
        &mut current_avoid,
        &mut entries,
        &mut outline,
        &under,
    );
    Ok(GlossaryDoc { outline, entries })
}

fn has_hidden_markup(line: &str) -> bool {
    line.contains("```") || line.contains("~~~") || line.contains("<!--") || line.contains("-->")
}

fn check_glossary_additive(before: Option<&str>, after: &str) -> Result<(), String> {
    let Some(before_text) = before else {
        return Err(String::from(
            "it creates a glossary, and a new vocabulary is the owner's",
        ));
    };
    let old = parse_glossary(before_text)
        .map_err(|err| format!("the merge base's copy cannot be read: {err}"))?;
    let new = parse_glossary(after)?;
    let mut kept = 0;
    let mut added = Vec::new();
    for item in &new.outline {
        if kept < old.outline.len() && *item == old.outline[kept] {
            kept += 1;
        } else {
            added.push(item);
        }
    }
    if kept < old.outline.len() {
        let gone = &old.outline[kept];
        return Err(format!(
            "the item '{}' is gone, changed or moved",
            gone.text
        ));
    }
    for item in added {
        match item.kind {
            GlossaryItemKind::Loose => {
                return Err(format!(
                    "it adds text outside any term's entry: '{}'",
                    item.text
                ));
            }
            GlossaryItemKind::Heading => {
                let level = heading_level(&item.text).unwrap_or(0);
                if level < 3 || has_hidden_markup(&item.text) {
                    return Err(format!(
                        "it adds the heading '{}', which is not a cluster heading (### or deeper)",
                        item.text
                    ));
                }
            }
            GlossaryItemKind::Entry => {
                if let Some(entry) = new.entries.get(&item.text)
                    && entry
                        .lines
                        .iter()
                        .chain(entry.avoid.iter())
                        .any(|line| has_hidden_markup(line))
                {
                    return Err(format!(
                        "the new term {} holds a code fence or an HTML comment",
                        entry.term
                    ));
                }
            }
        }
    }
    for (term, was) in &old.entries {
        let now = new.entries.get(term).unwrap_or(was);
        if now.lines != was.lines {
            return Err(format!("it changes the definition of {}", was.term));
        }
        let dropped: Vec<&str> = was
            .avoid
            .iter()
            .filter(|item| !now.avoid.contains(item))
            .map(String::as_str)
            .collect();
        if !dropped.is_empty() {
            return Err(format!(
                "it drops {} from the _Avoid_ list of {}",
                dropped.join(", "),
                was.term
            ));
        }
    }
    Ok(())
}

fn check_adr_additive(path: &str, before: &MergeBaseFile, after: &str) -> Result<(), String> {
    if before.text.is_some() {
        return Err(String::from(
            "it changes a decision record the default branch already holds",
        ));
    }
    let name = Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    let Some((num_part, slug)) = name.strip_suffix(".md").and_then(|s| s.split_once('-')) else {
        return Err(format!("{name} is not named NNNN-<slug>.md"));
    };
    let ok_num = num_part.len() == 4 && num_part.bytes().all(|b| b.is_ascii_digit());
    let ok_slug = !slug.is_empty()
        && slug.split('-').all(|seg| {
            !seg.is_empty()
                && seg
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        });
    if !ok_num || !ok_slug {
        return Err(format!("{name} is not named NNNN-<slug>.md"));
    }
    let number: u32 = num_part.parse().unwrap_or(0);
    let highest = before
        .siblings
        .iter()
        .filter_map(|sib| {
            let digits: String = sib.chars().take_while(char::is_ascii_digit).collect();
            digits.parse::<u32>().ok()
        })
        .max()
        .unwrap_or(0);
    if number <= highest {
        return Err(format!(
            "its number {number:04} is not above {highest:04}, the highest at the merge base"
        ));
    }
    let lower = after.to_lowercase();
    if lower.contains("relaxes:") {
        return Err(String::from(
            "it carries a Relaxes: line, and relaxing a ratchet is the owner's",
        ));
    }
    if lower.contains("supersed") || lower.contains("superced") {
        return Err(String::from(
            "it speaks of superseding, and superseding a decision record is the owner's",
        ));
    }
    if !after
        .lines()
        .any(|line| line.starts_with("# ") && !line[2..].trim().is_empty())
    {
        return Err(String::from("it has no '# ' title"));
    }
    Ok(())
}

fn check_contract_test_additive(before: Option<&str>, after: &str) -> Result<(), String> {
    let Some(before_text) = before else {
        return Ok(());
    };
    let old_lines: Vec<&str> = before_text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let new_lines: Vec<&str> = after
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let mut kept = 0;
    for line in new_lines {
        if kept < old_lines.len() && line == old_lines[kept] {
            kept += 1;
        }
    }
    if kept < old_lines.len() {
        return Err(String::from(
            "modifies or removes existing contract test lines",
        ));
    }
    Ok(())
}

#[allow(clippy::missing_errors_doc)]
pub fn check_additions(
    relative: &str,
    before: &MergeBaseFile,
    after: Option<&str>,
) -> Result<(), String> {
    let Some(after_text) = after else {
        return Err(String::from("it is deleted"));
    };
    let file_name = Path::new(relative)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    if file_name == GLOSSARY {
        return check_glossary_additive(before.text.as_deref(), after_text);
    }
    if relative.starts_with(ADR_PREFIX) {
        return check_adr_additive(relative, before, after_text);
    }
    if RECORD_PREFIXES
        .iter()
        .any(|prefix| relative.starts_with(prefix))
    {
        if before.text.is_some() {
            return Err(String::from(
                "it changes a record the default branch already holds",
            ));
        }
        return Ok(());
    }
    if relative.starts_with(GROUND_TRUTH_PREFIX) {
        if before.text.is_some() {
            return Err(String::from(
                "ground-truth fixtures are immutable once committed",
            ));
        }
        return Ok(());
    }
    if CONTRACT_DIRS
        .iter()
        .any(|prefix| relative.starts_with(prefix))
    {
        return check_contract_test_additive(before.text.as_deref(), after_text);
    }
    Err(format!(
        "{file_name} is neither a GLOSSARY.md nor a record under docs/adr/ nor a test contract"
    ))
}

#[cfg(test)]
mod tests {
    use ratchet_core::JsonValue;
    use ratchet_core::git::MergeBaseFile;

    use super::{check_additions, parse_patch_sections, patch_after, written_from_tool};

    #[test]
    fn patch_sections_and_application() {
        let text = "*** Begin Patch\n*** Add File: a.txt\n+one\n+two\n*** Update File: b.txt\n@@ -1 +1 @@\n-old\n+new\n*** Move to: c.txt\n*** Delete File: d.txt\n*** End Patch\n";
        let sections = parse_patch_sections(text);
        assert_eq!(sections.len(), 4);
        assert_eq!(sections[0].verb, "Add File");
        assert_eq!(
            patch_after(&sections[0], None).as_deref(),
            Some("one\ntwo\n")
        );
        assert!(sections[1].moved);
        assert_eq!(
            patch_after(&sections[1], Some("old")).as_deref(),
            Some("new")
        );
        assert_eq!(patch_after(&sections[1], Some("old old")), None);

        let add_only = parse_patch_sections("*** Update File: x\n@@\n+hello\n*** End of File\n");
        assert_eq!(patch_after(&add_only[0], None).as_deref(), Some("hello\n"));
        assert_eq!(patch_after(&add_only[0], Some("nonempty")), None);

        let bad_add = parse_patch_sections("*** Add File: x\nno-plus\n");
        assert_eq!(patch_after(&bad_add[0], None), None);
        let bad_hunk = parse_patch_sections("*** Update File: x\nnot-a-hunk\n");
        assert_eq!(patch_after(&bad_hunk[0], Some("x")), None);
        let empty_hunk = parse_patch_sections("*** Update File: x\n@@\n");
        assert_eq!(patch_after(&empty_hunk[0], Some("x")), None);
    }

    #[test]
    fn written_from_tool_simulates_write_edit_and_multiedit() {
        let write_in = JsonValue::Object(vec![
            (String::from("content"), JsonValue::Str(String::from("abc"))),
            (String::from("append"), JsonValue::Bool(true)),
        ]);
        assert_eq!(
            written_from_tool("Write", &write_in, Some("0")).as_deref(),
            Some("0abc")
        );
        let write_plain = JsonValue::Object(vec![(
            String::from("content"),
            JsonValue::Str(String::from("abc")),
        )]);
        assert_eq!(
            written_from_tool("Write", &write_plain, Some("0")).as_deref(),
            Some("abc")
        );
        let edit_in = JsonValue::Object(vec![
            (
                String::from("old_string"),
                JsonValue::Str(String::from("a")),
            ),
            (
                String::from("new_string"),
                JsonValue::Str(String::from("b")),
            ),
        ]);
        assert_eq!(
            written_from_tool("Edit", &edit_in, Some("a")).as_deref(),
            Some("b")
        );
        assert_eq!(written_from_tool("Edit", &edit_in, Some("aa")), None);
        let edit_empty = JsonValue::Object(vec![
            (String::from("old_string"), JsonValue::Str(String::new())),
            (
                String::from("new_string"),
                JsonValue::Str(String::from("x")),
            ),
            (String::from("replace_all"), JsonValue::Bool(true)),
        ]);
        assert_eq!(
            written_from_tool("Edit", &edit_empty, None).as_deref(),
            Some("x")
        );
        let multi = JsonValue::Object(vec![(
            String::from("edits"),
            JsonValue::Array(vec![edit_in]),
        )]);
        assert_eq!(
            written_from_tool("MultiEdit", &multi, Some("a")).as_deref(),
            Some("b")
        );
        let empty_multi =
            JsonValue::Object(vec![(String::from("edits"), JsonValue::Array(vec![]))]);
        assert_eq!(
            written_from_tool("MultiEdit", &empty_multi, Some("a")),
            None
        );
        assert_eq!(written_from_tool("Other", &empty_multi, Some("a")), None);
        let empty_obj = JsonValue::Object(vec![]);
        assert_eq!(written_from_tool("Write", &empty_obj, Some("a")), None);
        assert_eq!(written_from_tool("Edit", &empty_obj, Some("a")), None);
        let only_old = JsonValue::Object(vec![(
            String::from("old_string"),
            JsonValue::Str(String::from("a")),
        )]);
        assert_eq!(written_from_tool("Edit", &only_old, Some("a")), None);
        let bad_flag = JsonValue::Object(vec![
            (
                String::from("old_string"),
                JsonValue::Str(String::from("a")),
            ),
            (
                String::from("new_string"),
                JsonValue::Str(String::from("b")),
            ),
            (String::from("replace_all"), JsonValue::U64(1)),
        ]);
        assert_eq!(written_from_tool("Edit", &bad_flag, Some("a")), None);
        assert_eq!(written_from_tool("MultiEdit", &empty_obj, Some("a")), None);
        let bad_multi = JsonValue::Object(vec![(
            String::from("edits"),
            JsonValue::Array(vec![bad_flag]),
        )]);
        assert_eq!(written_from_tool("MultiEdit", &bad_multi, Some("a")), None);
    }

    #[test]
    fn glossary_adr_record_and_contract_additivity() {
        let base_glossary =
            "# Glossary\n\nIntro\n\n## Core\n\n**Client**:\nA buyer.\n_Avoid_: customer\n";
        let before_g = MergeBaseFile {
            text: Some(String::from(base_glossary)),
            siblings: vec![],
        };
        let good_g = format!("{base_glossary}\n### Extra\n\n**Order:**\nA purchase.\n");
        assert!(check_additions("GLOSSARY.md", &before_g, Some(&good_g)).is_ok());

        let good_avoid = base_glossary.replace("_Avoid_: customer", "_Avoid_: customer, , user");
        assert!(check_additions("GLOSSARY.md", &before_g, Some(&good_avoid)).is_ok());

        let good_bold_line = format!("{base_glossary}\n**Order**:\n**not-a-term\n");
        assert!(check_additions("GLOSSARY.md", &before_g, Some(&good_bold_line)).is_ok());

        let bad_indent_avoid = format!("{base_glossary}\n  _Avoid_: x\n");
        assert!(check_additions("GLOSSARY.md", &before_g, Some(&bad_indent_avoid)).is_err());

        let bad_def = base_glossary.replace("A buyer.", "A shopper.");
        assert!(check_additions("GLOSSARY.md", &before_g, Some(&bad_def)).is_err());

        let bad_drop_avoid = base_glossary.replace("_Avoid_: customer", "_Avoid_: user");
        assert!(check_additions("GLOSSARY.md", &before_g, Some(&bad_drop_avoid)).is_err());

        let bad_dup = format!("{base_glossary}\n**client**:\nDup.\n");
        assert!(check_additions("GLOSSARY.md", &before_g, Some(&bad_dup)).is_err());

        let bad_indent = format!("{base_glossary}\n  **Indented**:\nBad.\n");
        assert!(check_additions("GLOSSARY.md", &before_g, Some(&bad_indent)).is_err());

        let bad_loose = base_glossary.replace("Intro\n", "Intro\nExtra loose text.\n");
        assert!(check_additions("GLOSSARY.md", &before_g, Some(&bad_loose)).is_err());

        let bad_h2 = format!("{base_glossary}\n## NewSection\n");
        assert!(check_additions("GLOSSARY.md", &before_g, Some(&bad_h2)).is_err());

        let bad_fence = format!("{base_glossary}\n**Fence**:\n```\n");
        assert!(check_additions("GLOSSARY.md", &before_g, Some(&bad_fence)).is_err());

        let bad_remove = "# Glossary\n";
        assert!(check_additions("GLOSSARY.md", &before_g, Some(bad_remove)).is_err());

        let missing_g = MergeBaseFile {
            text: None,
            siblings: vec![],
        };
        assert!(check_additions("GLOSSARY.md", &missing_g, Some("# G\n")).is_err());
        let invalid_base = MergeBaseFile {
            text: Some(String::from("  **Bad**:\n")),
            siblings: vec![],
        };
        assert!(check_additions("GLOSSARY.md", &invalid_base, Some("# G\n")).is_err());
        assert!(check_additions("GLOSSARY.md", &before_g, None).is_err());

        let adr_before = MergeBaseFile {
            text: None,
            siblings: vec![String::from("0001-first.md")],
        };
        assert!(check_additions("docs/adr/0002-second.md", &adr_before, Some("# Title\n")).is_ok());
        assert!(check_additions("docs/adr/0001-dup.md", &adr_before, Some("# Title\n")).is_err());
        assert!(check_additions("docs/adr/bad.md", &adr_before, Some("# Title\n")).is_err());
        assert!(check_additions("docs/adr/0002-BAD.md", &adr_before, Some("# Title\n")).is_err());
        assert!(
            check_additions("docs/adr/0002-x.md", &adr_before, Some("# T\nRelaxes: x\n")).is_err()
        );
        assert!(
            check_additions(
                "docs/adr/0002-x.md",
                &adr_before,
                Some("# T\nSupersedes 1\n")
            )
            .is_err()
        );
        assert!(check_additions("docs/adr/0002-x.md", &adr_before, Some("no title\n")).is_err());
        let adr_existing = MergeBaseFile {
            text: Some(String::from("# Old\n")),
            siblings: vec![],
        };
        assert!(check_additions("docs/adr/0001-first.md", &adr_existing, Some("# New\n")).is_err());

        assert!(check_additions("docs/disputes/0001-d.md", &missing_g, Some("# D\n")).is_ok());
        assert!(check_additions("docs/disputes/0001-d.md", &adr_existing, Some("# D\n")).is_err());

        assert!(check_additions("tests/ground-truth/v.json", &missing_g, Some("{}")).is_ok());
        assert!(check_additions("tests/ground-truth/v.json", &adr_existing, Some("{}")).is_err());

        let ct_before = MergeBaseFile {
            text: Some(String::from("test_one()\ntest_two()\n")),
            siblings: vec![],
        };
        assert!(check_additions("tests/contracts/a.test", &missing_g, Some("x\n")).is_ok());
        assert!(
            check_additions(
                "tests/contracts/a.test",
                &ct_before,
                Some("test_one()\ntest_two()\ntest_three()\n")
            )
            .is_ok()
        );
        assert!(
            check_additions(
                "tests/contracts/a.test",
                &ct_before,
                Some("test_one()\nchanged()\n")
            )
            .is_err()
        );
        assert!(check_additions("other/file.txt", &missing_g, Some("x")).is_err());
    }
}
