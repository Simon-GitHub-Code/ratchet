use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

use ratchet_core::JsonValue;
use ratchet_core::git::{MergeBaseFile, find_repo_root};

const GLOSSARY: &str = "GLOSSARY.md";
const CONTRACT_DIRS: [&str; 3] = [
    "tests/contracts/",
    "tests/regressions/",
    "tests/acceptance/",
];
const GROUND_TRUTH_PREFIX: &str = "tests/ground-truth/";
const ADR_PREFIX: &str = "docs/adr/";
const RECORD_PREFIXES: [&str; 2] = ["docs/incidents/", "docs/disputes/"];
const READY_ROLE: &str = "ready-for-agent";
const LABELS_RECORD: &str = "docs/agents/triage-labels.md";

const LOOKALIKES_FROM: &str = "АВЕЅІЈКМНОРСТУХԚԜаеѕіјкорсухԁԛԝһӏΑΒΕΖΗΙΚΜΝΟΡΤΥΧαικνορυϲϳ";
const LOOKALIKES_TO: &str = "ABESIJKMHOPCTYXQWaesijkopcyxdqwhlABEZHIKMNOPTYXaikvopucj";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchSection {
    pub verb: String,
    pub path: String,
    pub body: String,
    pub moved: bool,
    pub move_from: Option<String>,
}

fn decode_c_quoted_path(inner: &str) -> String {
    let bytes = inner.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            let next = bytes[i + 1];
            if (b'0'..=b'7').contains(&next)
                && let (Some(&d1), Some(&d2)) = (bytes.get(i + 2), bytes.get(i + 3))
                && (b'0'..=b'7').contains(&d1)
                && (b'0'..=b'7').contains(&d2)
            {
                let val = (((next - b'0') & 0b11) << 6) | ((d1 - b'0') << 3) | (d2 - b'0');
                out.push(val);
                i += 4;
                continue;
            }
            let decoded = match next {
                b'a' => 0x07,
                b'b' => 0x08,
                b'f' => 0x0c,
                b'n' => b'\n',
                b'r' => b'\r',
                b't' => b'\t',
                b'v' => 0x0b,
                other => other,
            };
            out.push(decoded);
            i += 2;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn unquote_diff_path(raw: &str) -> String {
    let field = raw.trim().split('\t').next().unwrap_or("").trim();
    if field.starts_with('"')
        && let Some(close) = find_closing_quote(field)
    {
        return decode_c_quoted_path(&field[1..close]);
    }
    String::from(field)
}

fn unquoted_first_token(raw: &str) -> Option<String> {
    let field = raw.trim().split('\t').next().unwrap_or("").trim();
    if field.starts_with('"') {
        return None;
    }
    field
        .split_whitespace()
        .next()
        .filter(|first| *first != field && *first != "/dev/null")
        .map(String::from)
}

fn find_closing_quote(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = 1;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if bytes[i] == b'"' {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn parse_diff_git_header(line: &str) -> Option<(String, String)> {
    let rest = line.strip_prefix("diff --git ")?.trim();
    if rest.starts_with('"') {
        let close = find_closing_quote(rest)?;
        let after = rest[close + 1..].strip_prefix(' ')?.trim();
        return Some((unquote_diff_path(&rest[..=close]), unquote_diff_path(after)));
    }
    if let Some(split_pos) = rest.find(" b/").or_else(|| rest.find(" \"b/")) {
        return Some((
            unquote_diff_path(&rest[..split_pos]),
            unquote_diff_path(&rest[split_pos + 1..]),
        ));
    }
    let (first, second) = rest.split_once(' ')?;
    let second = second.trim();
    if first.is_empty() || second.is_empty() || (second.contains(' ') && !second.starts_with('"')) {
        return None;
    }
    Some((unquote_diff_path(first), unquote_diff_path(second)))
}

fn strip_leading_components(path: &str, strip_p: usize) -> String {
    let mut cur = path;
    for _ in 0..strip_p {
        let trimmed = cur.trim_start_matches('/');
        if let Some((_, rest)) = trimmed.split_once('/')
            && !rest.is_empty()
        {
            cur = rest;
        } else {
            break;
        }
    }
    String::from(cur)
}

#[derive(Default, PartialEq, Eq)]
enum HeaderPath {
    #[default]
    Unset,
    DevNull,
    Path(String),
}

impl HeaderPath {
    fn into_path(self) -> Option<String> {
        match self {
            Self::Path(p) => Some(p),
            Self::Unset | Self::DevNull => None,
        }
    }
}

fn clean_unified_path(raw: &str) -> HeaderPath {
    let unquoted = unquote_diff_path(raw);
    if unquoted.is_empty() || unquoted == "/dev/null" {
        HeaderPath::DevNull
    } else {
        HeaderPath::Path(unquoted)
    }
}

#[derive(Default, PartialEq, Eq)]
enum UnifiedFileMode {
    #[default]
    Modify,
    New,
    Deleted,
}

#[derive(Default)]
struct UnifiedBlock {
    in_git: bool,
    mode: UnifiedFileMode,
    git_old: Option<String>,
    git_new: Option<String>,
    rename_from: Option<String>,
    rename_to: Option<String>,
    minus_header: HeaderPath,
    plus_header: HeaderPath,
    minus_first_token: Option<String>,
    plus_first_token: Option<String>,
    in_hunk: bool,
    hunk_lines: Vec<String>,
}

impl UnifiedBlock {
    fn has_any(&self) -> bool {
        self.in_git
            || self.minus_header != HeaderPath::Unset
            || self.plus_header != HeaderPath::Unset
            || self.rename_from.is_some()
            || self.rename_to.is_some()
    }

    fn finish(self, strip_p: usize, out: &mut Vec<PatchSection>) {
        if !self.has_any() {
            return;
        }
        let strip = |opt: Option<String>, n: usize| opt.map(|p| strip_leading_components(&p, n));
        let minus_was_null = self.minus_header == HeaderPath::DevNull;
        let plus_was_null = self.plus_header == HeaderPath::DevNull;
        let git_old = strip(self.git_old, strip_p);
        let git_new = strip(self.git_new, strip_p);
        let minus = strip(self.minus_header.into_path(), strip_p);
        let plus = strip(self.plus_header.into_path(), strip_p);
        let minus_first = strip(self.minus_first_token, strip_p);
        let plus_first = strip(self.plus_first_token, strip_p);
        let rename_strip = strip_p.saturating_sub(1);
        let rename_from = strip(self.rename_from, rename_strip);
        let rename_to = strip(self.rename_to, rename_strip);
        let old_p = if self.mode == UnifiedFileMode::New || minus_was_null {
            None
        } else {
            rename_from
                .clone()
                .or_else(|| minus.clone())
                .or_else(|| git_old.clone())
        };
        let new_p = if self.mode == UnifiedFileMode::Deleted || plus_was_null {
            None
        } else {
            rename_to
                .clone()
                .or_else(|| plus.clone())
                .or_else(|| git_new.clone())
        };
        let plus_verb = if old_p.is_none() && new_p.is_some() {
            "Add File"
        } else {
            "Update File"
        };
        let mut covered = Vec::new();
        let body = self.hunk_lines.join("\n");
        match (old_p, new_p) {
            (None, Some(path)) => {
                covered.push(path.clone());
                out.push(simple_section("Add File", path, body.clone()));
            }
            (Some(path), None) => {
                covered.push(path.clone());
                out.push(simple_section("Delete File", path, body.clone()));
            }
            (Some(old_file), Some(new_file)) if old_file == new_file => {
                covered.push(new_file.clone());
                out.push(simple_section("Update File", new_file, body.clone()));
            }
            (Some(old_file), Some(new_file)) => {
                covered.push(old_file.clone());
                covered.push(new_file.clone());
                out.push(PatchSection {
                    verb: String::from("Update File"),
                    path: old_file.clone(),
                    body: body.clone(),
                    moved: true,
                    move_from: None,
                });
                out.push(PatchSection {
                    verb: String::from("Move to"),
                    path: new_file,
                    body: body.clone(),
                    moved: false,
                    move_from: Some(old_file),
                });
            }
            (None, None) => {}
        }
        push_extra_unified_targets(
            plus_first,
            plus_verb,
            body,
            [
                git_old,
                git_new,
                minus,
                plus,
                minus_first,
                rename_from,
                rename_to,
            ],
            &mut covered,
            out,
        );
    }
}

fn simple_section(verb: &str, path: String, body: String) -> PatchSection {
    PatchSection {
        verb: String::from(verb),
        path,
        body,
        moved: false,
        move_from: None,
    }
}

fn push_extra_unified_targets(
    plus_first: Option<String>,
    plus_verb: &str,
    body: String,
    candidates: [Option<String>; 7],
    covered: &mut Vec<String>,
    out: &mut Vec<PatchSection>,
) {
    if let Some(extra_plus) = plus_first
        && !covered.iter().any(|c| c == &extra_plus)
    {
        covered.push(extra_plus.clone());
        out.push(simple_section(plus_verb, extra_plus, body));
    }
    for extra in candidates.into_iter().flatten() {
        if !covered.iter().any(|c| c == &extra) {
            covered.push(extra.clone());
            out.push(simple_section("Delete File", extra, String::new()));
        }
    }
}

#[must_use]
pub fn parse_unified_diff_sections(text: &str, strip_p: usize) -> Vec<PatchSection> {
    let raw_lines: Vec<&str> = text
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();
    let mut sections = Vec::new();
    let mut cur = UnifiedBlock::default();
    let mut idx = 0;
    while idx < raw_lines.len() {
        let line = raw_lines[idx];
        idx += 1;
        if line.starts_with("diff --git ") {
            std::mem::take(&mut cur).finish(strip_p, &mut sections);
            cur.in_git = true;
            if let Some((old, new)) = parse_diff_git_header(line) {
                cur.git_old = Some(old);
                cur.git_new = Some(new);
            }
            continue;
        }
        if !cur.in_hunk && line.starts_with("new file mode ") {
            cur.mode = UnifiedFileMode::New;
        } else if !cur.in_hunk && line.starts_with("deleted file mode ") {
            cur.mode = UnifiedFileMode::Deleted;
        } else if !cur.in_hunk
            && let Some(from) = line.strip_prefix("rename from ")
        {
            cur.rename_from = Some(unquote_diff_path(from));
        } else if !cur.in_hunk
            && let Some(to) = line.strip_prefix("rename to ")
        {
            cur.rename_to = Some(unquote_diff_path(to));
        } else if let Some(raw_old) = line.strip_prefix("--- ")
            && let Some(raw_new) = raw_lines
                .get(idx)
                .and_then(|next| next.strip_prefix("+++ "))
        {
            if cur.plus_header != HeaderPath::Unset || cur.in_hunk {
                std::mem::take(&mut cur).finish(strip_p, &mut sections);
            }
            cur.minus_header = clean_unified_path(raw_old);
            cur.minus_first_token = unquoted_first_token(raw_old);
            idx += 1;
            cur.plus_header = clean_unified_path(raw_new);
            cur.plus_first_token = unquoted_first_token(raw_new);
            cur.in_hunk = false;
        } else if (cur.plus_header != HeaderPath::Unset || cur.in_git) && line.starts_with("@@") {
            cur.in_hunk = true;
            cur.hunk_lines.push(String::from(line));
        } else if cur.in_hunk {
            if line.starts_with([' ', '+', '-', '\\']) {
                cur.hunk_lines.push(String::from(line));
            } else if line.is_empty()
                && raw_lines
                    .get(idx)
                    .is_some_and(|next| next.starts_with([' ', '+', '-', '@']))
            {
                cur.hunk_lines.push(String::from(" "));
            } else {
                cur.in_hunk = false;
            }
        }
    }
    cur.finish(strip_p, &mut sections);
    sections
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
    if headers.is_empty() {
        return parse_unified_diff_sections(text, 1);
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
            move_from: None,
        });
    }
    let mut idx = 0;
    while idx + 1 < sections.len() {
        if sections[idx].verb == "Update File" && sections[idx + 1].verb == "Move to" {
            let src = sections[idx].path.clone();
            sections[idx + 1].move_from = Some(src);
            if sections[idx].body.trim().is_empty() && !sections[idx + 1].body.trim().is_empty() {
                let shared = sections[idx + 1].body.clone();
                sections[idx].body = shared;
            } else if !sections[idx].body.trim().is_empty()
                && sections[idx + 1].body.trim().is_empty()
            {
                let shared = sections[idx].body.clone();
                sections[idx + 1].body = shared;
            }
            idx += 2;
        } else {
            idx += 1;
        }
    }
    for unified in parse_unified_diff_sections(text, 1) {
        if !sections
            .iter()
            .any(|s| s.verb == unified.verb && s.path == unified.path)
        {
            sections.push(unified);
        }
    }
    sections
}

#[must_use]
pub fn patch_after(section: &PatchSection, existing: Option<&str>) -> Option<String> {
    if section.verb == "Delete File" {
        return None;
    }
    let lines: Vec<&str> = section
        .body
        .lines()
        .filter(|line| *line != "*** End of File" && !line.starts_with("\\ "))
        .collect();
    if section.verb == "Add File" {
        let content_lines: Vec<&str> = lines
            .into_iter()
            .filter(|line| !line.starts_with("@@"))
            .collect();
        if content_lines.is_empty() || content_lines.iter().any(|line| !line.starts_with('+')) {
            return None;
        }
        let joined: Vec<&str> = content_lines.iter().map(|line| &line[1..]).collect();
        return Some(format!("{}\n", joined.join("\n")));
    }
    if (section.moved || section.move_from.is_some()) && lines.is_empty() {
        return existing.map(String::from);
    }
    let mut hunks: Vec<Vec<&str>> = Vec::new();
    for (idx, &line) in lines.iter().enumerate() {
        if line.starts_with("@@") {
            hunks.push(Vec::new());
        } else if let Some(current) = hunks.last_mut()
            && line.starts_with([' ', '-', '+'])
        {
            current.push(line);
        } else if let Some(current) = hunks.last_mut()
            && line.is_empty()
            && lines
                .get(idx + 1)
                .is_some_and(|next| next.starts_with([' ', '-', '+']))
        {
            current.push(" ");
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

fn apply_multi_edit(text: &str, edits: &[JsonValue]) -> Option<String> {
    if edits.is_empty() {
        return None;
    }
    if edits.len() == 1
        && edits[0]
            .get("old_string")
            .and_then(JsonValue::as_str)
            .is_some_and(str::is_empty)
    {
        return apply_single_edit(text, &edits[0]);
    }
    let mut spans: Vec<(usize, usize, usize, &str)> = Vec::new();
    for (chunk_idx, edit) in edits.iter().enumerate() {
        let old = edit.get("old_string").and_then(JsonValue::as_str)?;
        let new = edit.get("new_string").and_then(JsonValue::as_str)?;
        let replace_all = match edit.get("replace_all") {
            None => false,
            Some(val) => val.as_bool()?,
        };
        if old.is_empty() {
            return None;
        }
        let matches: Vec<(usize, &str)> = text.match_indices(old).collect();
        if matches.is_empty() || (!replace_all && matches.len() > 1) {
            return None;
        }
        for (start, _) in matches {
            spans.push((start, start + old.len(), chunk_idx, new));
        }
    }
    spans.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    for pair in spans.windows(2) {
        if pair[1].0 < pair[0].1 || pair[0].0 == pair[1].0 {
            return None;
        }
    }
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    for (start, end, _, replacement) in spans {
        out.push_str(&text[cursor..start]);
        out.push_str(replacement);
        cursor = end;
    }
    out.push_str(&text[cursor..]);
    Some(out)
}

fn parse_line_anchor(val: &JsonValue) -> Option<usize> {
    if let Some(n) = val.as_u64() {
        return usize::try_from(n).ok();
    }
    if let Some(raw) = val.as_str() {
        let trimmed = raw.trim();
        let unprefixed = trimmed.strip_prefix(['L', 'l']).unwrap_or(trimmed);
        let head = unprefixed.split([':', '#', '-']).next().unwrap_or("");
        return (!head.is_empty() && head.bytes().all(|b| b.is_ascii_digit()))
            .then(|| head.parse::<usize>().ok())
            .flatten();
    }
    val.get("line").and_then(parse_line_anchor)
}

fn first_key<'a>(obj: &'a JsonValue, keys: &[&str]) -> Option<&'a JsonValue> {
    for &key in keys {
        if let Some(val) = obj.get(key) {
            return Some(val);
        }
    }
    None
}

fn extract_replacement_lines(item: &JsonValue) -> Option<Vec<String>> {
    let val = first_key(
        item,
        &[
            "content",
            "replacement",
            "new_string",
            "new_text",
            "newText",
            "lines",
        ],
    )?;
    if let Some(s) = val.as_str() {
        let body = s.strip_suffix('\n').unwrap_or(s);
        return Some(body.split('\n').map(String::from).collect());
    }
    let arr = val.as_array()?;
    let mut out = Vec::with_capacity(arr.len());
    for entry in arr {
        let line = entry.as_str()?;
        let clean = line.strip_suffix('\n').unwrap_or(line);
        out.extend(clean.split('\n').map(String::from));
    }
    Some(out)
}

fn parse_hashline_splice(
    item: &JsonValue,
    line_count: usize,
    is_empty_file: bool,
) -> Option<(usize, usize, Vec<String>)> {
    let kind = first_key(item, &["op", "operation", "mode", "action"])
        .and_then(JsonValue::as_str)
        .unwrap_or("replace")
        .to_ascii_lowercase();
    let start = first_key(
        item,
        &[
            "start_line",
            "startLine",
            "line",
            "from_line",
            "fromLine",
            "pos",
            "anchor",
            "start_ref",
            "target",
        ],
    )
    .and_then(parse_line_anchor)?;
    let end = first_key(
        item,
        &["end_line", "endLine", "to_line", "toLine", "end", "end_ref"],
    )
    .and_then(parse_line_anchor)
    .unwrap_or(start);

    match kind.as_str() {
        "delete" | "delete_lines" | "remove" => {
            if start == 0 || start > end || end > line_count {
                return None;
            }
            Some((start - 1, end, Vec::new()))
        }
        "insert_after" | "after" | "append" => {
            if start > line_count {
                return None;
            }
            Some((start, start, extract_replacement_lines(item)?))
        }
        "insert_before" | "before" | "prepend" => {
            if start == 0 || start > line_count + 1 {
                return None;
            }
            Some((start - 1, start - 1, extract_replacement_lines(item)?))
        }
        "replace" | "replace_lines" | "edit" => {
            let lines = extract_replacement_lines(item)?;
            if is_empty_file && start == 1 && end == 1 {
                return Some((0, 0, lines));
            }
            if start == 0 || start > end || end > line_count {
                return None;
            }
            Some((start - 1, end, lines))
        }
        _ => None,
    }
}

fn apply_hashline_edit(existing: Option<&str>, tool_input: &JsonValue) -> Option<String> {
    if tool_input.get("old_string").is_some() && tool_input.get("new_string").is_some() {
        return apply_single_edit(existing.unwrap_or(""), tool_input);
    }
    let raw = existing?;
    let ops_slice: &[JsonValue] = if let Some(arr) =
        first_key(tool_input, &["edits", "operations", "changes"]).and_then(JsonValue::as_array)
    {
        if arr.is_empty() {
            return None;
        }
        arr
    } else {
        std::slice::from_ref(tool_input)
    };

    let trailing_nl = raw.ends_with('\n');
    let body = raw.strip_suffix('\n').unwrap_or(raw);
    let orig_lines: Vec<&str> = if raw.is_empty() {
        Vec::new()
    } else {
        body.split('\n').collect()
    };

    let mut splices: Vec<(usize, usize, usize, Vec<String>)> = Vec::with_capacity(ops_slice.len());
    for (idx, item) in ops_slice.iter().enumerate() {
        let (s, e, lines) = parse_hashline_splice(item, orig_lines.len(), raw.is_empty())?;
        splices.push((s, e, idx, lines));
    }
    splices.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    for pair in splices.windows(2) {
        if pair[1].0 < pair[0].1 {
            return None;
        }
    }

    let mut out_lines: Vec<String> = Vec::with_capacity(orig_lines.len());
    let mut cursor = 0;
    for (s, e, _, repl) in splices {
        out_lines.extend(orig_lines[cursor..s].iter().map(|&l| String::from(l)));
        out_lines.extend(repl);
        cursor = e;
    }
    out_lines.extend(orig_lines[cursor..].iter().map(|&l| String::from(l)));
    if out_lines.is_empty() {
        return Some(String::new());
    }
    let joined = out_lines.join("\n");
    Some(if trailing_nl || raw.is_empty() {
        format!("{joined}\n")
    } else {
        joined
    })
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
        return apply_multi_edit(existing.unwrap_or(""), edits);
    }
    if tool == "hashline_edit" {
        return apply_hashline_edit(existing, tool_input);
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

fn is_invisible_format(ch: char) -> bool {
    matches!(
        ch,
        '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{00AD}'
    )
}

fn fold_term(name: &str) -> String {
    let visible: String = name.chars().filter(|&c| !is_invisible_format(c)).collect();
    let cleaned = visible
        .trim()
        .trim_matches(|c| matches!(c, '`' | '*' | '_' | ' '))
        .to_lowercase();
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn map_lookalike(ch: char) -> char {
    for (from, to) in LOOKALIKES_FROM.chars().zip(LOOKALIKES_TO.chars()) {
        if ch == from {
            return to;
        }
    }
    ch
}

fn skeleton(name: &str) -> String {
    let mapped: String = name.chars().map(map_lookalike).collect();
    fold_term(&mapped)
}

fn detect_scripts(name: &str) -> Vec<&'static str> {
    let mut has_latin = false;
    let mut has_cyrillic = false;
    let mut has_greek = false;
    for ch in name.chars() {
        if matches!(ch, 'A'..='Z' | 'a'..='z' | '\u{00C0}'..='\u{024F}') {
            has_latin = true;
        } else if matches!(ch, '\u{0400}'..='\u{052F}') {
            has_cyrillic = true;
        } else if matches!(ch, '\u{0370}'..='\u{03FF}') {
            has_greek = true;
        }
    }
    let mut out = Vec::new();
    if has_latin {
        out.push("Latin");
    }
    if has_cyrillic {
        out.push("Cyrillic");
    }
    if has_greek {
        out.push("Greek");
    }
    out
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

fn has_raw_html(line: &str) -> bool {
    let bytes = line.as_bytes();
    for i in 0..bytes.len() {
        if bytes[i] == b'<'
            && let Some(&next) = bytes.get(i + 1)
            && (next.is_ascii_alphabetic() || matches!(next, b'/' | b'!' | b'?'))
        {
            return true;
        }
    }
    false
}

fn has_hidden_markup(line: &str) -> bool {
    line.contains("```")
        || line.contains("~~~")
        || line.contains("<!--")
        || line.contains("-->")
        || has_raw_html(line)
}

fn is_underline_line(line: &str) -> bool {
    let trimmed = line.trim();
    !trimmed.is_empty()
        && (trimmed.bytes().all(|b| b == b'=') || trimmed.bytes().all(|b| b == b'-'))
}

fn check_no_term_avoided(
    term: &str,
    items: &[String],
    term_skeletons: &HashMap<String, String>,
) -> Result<(), String> {
    for item in items {
        let skel = skeleton(item);
        if let Some(existing) = term_skeletons.get(&skel) {
            return Err(format!(
                "it puts {item} under _Avoid_ for {term}, and {existing} is a term"
            ));
        }
    }
    Ok(())
}

fn check_new_glossary_entry(
    entry: &GlossaryEntry,
    new: &GlossaryDoc,
    term_skeletons: &HashMap<String, String>,
) -> Result<(), String> {
    let scripts = detect_scripts(&entry.term);
    if scripts.len() > 1 {
        return Err(format!(
            "the new term {} mixes {} letters",
            entry.term,
            scripts.join(" and ")
        ));
    }
    if entry
        .lines
        .iter()
        .chain(entry.avoid.iter())
        .any(|line| has_hidden_markup(line))
        || entry
            .lines
            .iter()
            .skip(1)
            .any(|line| is_underline_line(line))
    {
        return Err(format!(
            "the new term {} holds hidden markup or a heading underline",
            entry.term
        ));
    }
    let entry_skel = skeleton(&entry.term);
    for other in new.entries.values() {
        if other.term != entry.term && skeleton(&other.term) == entry_skel {
            return Err(format!(
                "it adds the term {}, which reads as the term {}",
                entry.term, other.term
            ));
        }
        if other.avoid.iter().any(|item| skeleton(item) == entry_skel) {
            return Err(format!(
                "it adds the term {}, which {} lists under _Avoid_",
                entry.term, other.term
            ));
        }
    }
    check_no_term_avoided(&entry.term, &entry.avoid, term_skeletons)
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
    let term_skeletons: HashMap<String, String> = new
        .entries
        .keys()
        .map(|name| (skeleton(name), name.clone()))
        .collect();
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
                new.entries.get(&item.text).map_or(Ok(()), |entry| {
                    check_new_glossary_entry(entry, &new, &term_skeletons)
                })?;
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
        let gained: Vec<String> = now
            .avoid
            .iter()
            .filter(|item| !was.avoid.contains(item))
            .cloned()
            .collect();
        if gained.iter().any(|item| has_hidden_markup(item)) {
            return Err(format!(
                "a new _Avoid_ item of {} holds hidden markup",
                was.term
            ));
        }
        check_no_term_avoided(&was.term, &gained, &term_skeletons)?;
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

fn parse_table_cells(line: &str) -> Vec<String> {
    line.trim()
        .trim_matches('|')
        .split('|')
        .map(|c| String::from(c.trim().trim_matches('`').trim()))
        .collect()
}

#[must_use]
pub fn ready_label_for(cwd: &Path) -> String {
    let Some(root) = find_repo_root(cwd) else {
        return String::from(READY_ROLE);
    };
    let Ok(record) = fs::read_to_string(root.join(LABELS_RECORD)) else {
        return String::from(READY_ROLE);
    };
    let mut role_col: Option<usize> = None;
    let mut tracker_col: Option<usize> = None;
    for line in record.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('|') {
            continue;
        }
        let cells = parse_table_cells(trimmed);
        if role_col.is_none() {
            for (idx, cell) in cells.iter().enumerate() {
                let lower = cell.to_lowercase();
                if lower == "label in mattpocock/skills" {
                    role_col = Some(idx);
                } else if lower == "label in our tracker" {
                    tracker_col = Some(idx);
                }
            }
            continue;
        }
        if let (Some(r), Some(t)) = (role_col, tracker_col)
            && cells.get(r).map(String::as_str) == Some(READY_ROLE)
            && let Some(label) = cells.get(t)
            && !label.is_empty()
        {
            return label.clone();
        }
    }
    String::from(READY_ROLE)
}

#[must_use]
pub fn listed_triage_labels(cwd: &Path) -> HashSet<String> {
    let mut labels = HashSet::new();
    let Some(root) = find_repo_root(cwd) else {
        return labels;
    };
    let Ok(record) = fs::read_to_string(root.join(LABELS_RECORD)) else {
        return labels;
    };
    let mut tracker_col: Option<usize> = None;
    for line in record.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('|') {
            continue;
        }
        let cells = parse_table_cells(trimmed);
        if tracker_col.is_none() {
            tracker_col = cells
                .iter()
                .position(|c| c.eq_ignore_ascii_case("label in our tracker"));
            continue;
        }
        if let Some(col) = tracker_col
            && let Some(val) = cells.get(col)
            && !val.is_empty()
            && !val.chars().all(|c| matches!(c, '-' | ':' | ' '))
        {
            labels.insert(val.clone());
        }
    }
    labels
}

#[must_use]
pub fn is_local_ticket_path(path: &Path) -> bool {
    let parts: Vec<String> = path
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
        .collect();
    if parts.len() < 4 {
        return false;
    }
    let n = parts.len();
    parts[n - 4] == ".scratch"
        && parts[n - 2] == "issues"
        && Path::new(&parts[n - 1])
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
}

#[must_use]
pub fn extract_ticket_statuses(text: &str) -> HashSet<String> {
    let mut found = HashSet::new();
    for line in text.lines() {
        let stripped = line.trim().trim_start_matches('*');
        let lower = stripped.to_ascii_lowercase();
        let Some(after_word) = lower.strip_prefix("status") else {
            continue;
        };
        let rest_orig = &stripped[6..];
        let trimmed_after = rest_orig.trim_start_matches(['*', ':']);
        if trimmed_after.len() == rest_orig.len() && !after_word.starts_with([':', '*']) {
            continue;
        }
        let value = trimmed_after.trim().trim_matches('`').trim();
        if !value.is_empty() {
            found.insert(String::from(value));
        }
    }
    found
}

#[must_use]
pub fn check_ticket_ready_edit(path: &Path, before: &str, after: &str) -> Option<String> {
    let canonical = crate::locator::canonicalize_loose(path);
    if !is_local_ticket_path(path) && !is_local_ticket_path(&canonical) {
        return None;
    }
    let parent = canonical.parent().unwrap_or(path);
    let label = ready_label_for(parent);
    let before_statuses = extract_ticket_statuses(before);
    let after_statuses = extract_ticket_statuses(after);
    if after_statuses.contains(&label) && !before_statuses.contains(&label) {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("ticket.md");
        return Some(format!("{name} gets the status `{label}`"));
    }
    None
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    use ratchet_core::JsonValue;
    use ratchet_core::git::MergeBaseFile;

    use super::{
        check_additions, check_ticket_ready_edit, extract_ticket_statuses, is_local_ticket_path,
        listed_triage_labels, parse_patch_sections, patch_after, ready_label_for,
        written_from_tool,
    };

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "ratchet-guards-records-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::create_dir_all(&dir);
        dir
    }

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
    #[allow(clippy::too_many_lines)]
    fn glossary_adr_record_contract_and_ticket_checks() {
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

        let bad_mixed = format!("{base_glossary}\n**\u{0421}lient**:\nCyrillic C fake.\n");
        assert!(check_additions("GLOSSARY.md", &before_g, Some(&bad_mixed)).is_err());

        let bad_greek = format!("{base_glossary}\n**\u{0391}lpha**:\nGreek A fake.\n");
        assert!(check_additions("GLOSSARY.md", &before_g, Some(&bad_greek)).is_err());

        let pure_cyr_base = "# Glossary\n\n## Core\n\n**AO**:\nLatin term.\n_Avoid_: customer\n";
        let pure_cyr_before = MergeBaseFile {
            text: Some(String::from(pure_cyr_base)),
            siblings: vec![],
        };
        let bad_lookalike =
            format!("{pure_cyr_base}\n**\u{0410}\u{041E}**:\nPure Cyrillic lookalike.\n");
        assert!(check_additions("GLOSSARY.md", &pure_cyr_before, Some(&bad_lookalike)).is_err());

        let ok_num = format!("{base_glossary}\n**Order-2**:\nAn order.\n");
        assert!(check_additions("GLOSSARY.md", &before_g, Some(&ok_num)).is_ok());

        let bad_avoid_conflict = format!("{base_glossary}\n**Customer**:\nSneaky conflict.\n");
        assert!(check_additions("GLOSSARY.md", &before_g, Some(&bad_avoid_conflict)).is_err());

        let bad_avoid_existing =
            base_glossary.replace("_Avoid_: customer", "_Avoid_: customer, Client");
        assert!(check_additions("GLOSSARY.md", &before_g, Some(&bad_avoid_existing)).is_err());

        let bad_avoid_html =
            base_glossary.replace("_Avoid_: customer", "_Avoid_: customer, <script>");
        assert!(check_additions("GLOSSARY.md", &before_g, Some(&bad_avoid_html)).is_err());

        let bad_underline = format!("{base_glossary}\n**Order**:\n===\n");
        assert!(check_additions("GLOSSARY.md", &before_g, Some(&bad_underline)).is_err());

        let bad_indent_avoid = format!("{base_glossary}\n  _Avoid_: x\n");
        assert!(check_additions("GLOSSARY.md", &before_g, Some(&bad_indent_avoid)).is_err());

        let bad_def = base_glossary.replace("A buyer.", "A shopper.");
        assert!(check_additions("GLOSSARY.md", &before_g, Some(&bad_def)).is_err());

        let bad_drop_avoid = base_glossary.replace("_Avoid_: customer", "_Avoid_: user");
        assert!(check_additions("GLOSSARY.md", &before_g, Some(&bad_drop_avoid)).is_err());

        let bad_dup = format!("{base_glossary}\n**cl\u{200B}\u{202A}\u{2060}ient**:\nDup.\n");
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

        let base = temp_dir("tickets");
        assert_eq!(ready_label_for(&base), "ready-for-agent");
        assert!(listed_triage_labels(&base).is_empty());
        let _ = fs::create_dir_all(base.join(".git"));
        assert_eq!(ready_label_for(&base), "ready-for-agent");
        assert!(listed_triage_labels(&base).is_empty());
        let _ = fs::create_dir_all(base.join("docs/agents"));
        let _ = fs::write(
            base.join("docs/agents/triage-labels.md"),
            "| Label in mattpocock/skills | Label in our tracker |\n| --- | --- |\n| `other` | `other` |\n",
        );
        assert_eq!(ready_label_for(&base), "ready-for-agent");
        let _ = fs::write(
            base.join("docs/agents/triage-labels.md"),
            "Note\n| Label in mattpocock/skills | Label in our tracker |\n| --- | --- |\n| `ready-for-agent` | `agent-ready` |\n",
        );
        assert_eq!(ready_label_for(&base), "agent-ready");
        assert!(listed_triage_labels(&base).contains("agent-ready"));
        assert!(!is_local_ticket_path(Path::new("a/b.md")));
        assert!(!is_local_ticket_path(&base.join("src/a.md")));
        let ticket = base.join(".scratch/feat-a/issues/001.md");
        assert!(is_local_ticket_path(&ticket));
        assert!(
            extract_ticket_statuses("Other line\nStatus: agent-ready\nStatus plain\nStatus: ``\n")
                .contains("agent-ready")
        );
        assert!(
            check_ticket_ready_edit(&ticket, "Status: draft\n", "Status: agent-ready\n").is_some()
        );
        assert!(
            check_ticket_ready_edit(&ticket, "Status: agent-ready\n", "Status: agent-ready\n")
                .is_none()
        );
        assert!(
            check_ticket_ready_edit(
                &base.join("README.md"),
                "Status: draft",
                "Status: agent-ready"
            )
            .is_none()
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn unified_diff_codex_move_parallel_multiedit_and_hashline_edit() {
        let codex_move = "*** Begin Patch\n*** Update File: old.md\n*** Move to: new.md\n@@ -1 +1 @@\n-Status: draft\n+Status: ready-for-agent\n*** End Patch\n";
        let move_secs = parse_patch_sections(codex_move);
        assert_eq!(move_secs.len(), 2);
        assert!(move_secs[0].moved);
        assert_eq!(move_secs[1].move_from.as_deref(), Some("old.md"));
        assert_eq!(
            patch_after(&move_secs[0], Some("Status: draft\n")).as_deref(),
            Some("Status: ready-for-agent\n")
        );
        assert_eq!(
            patch_after(&move_secs[1], Some("Status: draft\n")).as_deref(),
            Some("Status: ready-for-agent\n")
        );

        let pure_move =
            "*** Begin Patch\n*** Update File: a.md\n*** Move to: b.md\n*** End Patch\n";
        let pure_secs = parse_patch_sections(pure_move);
        assert_eq!(
            patch_after(&pure_secs[1], Some("hello\n")).as_deref(),
            Some("hello\n")
        );
        let blank_ctx = parse_patch_sections(
            "*** Begin Patch\n*** Update File: ctx.txt\n@@\n top\n\n-mid\n+new\n*** End Patch\n",
        );
        assert_eq!(
            patch_after(&blank_ctx[0], Some("top\n\nmid\n")).as_deref(),
            Some("top\n\nnew\n")
        );
        let del_sec = parse_patch_sections("*** Delete File: z.txt\n");
        assert_eq!(patch_after(&del_sec[0], Some("z")), None);

        let unified = concat!(
            "diff --git a/src/a.rs b/src/a.rs\n",
            "index 111..222 100644\n",
            "--- a/src/a.rs\t2026-01-01\n",
            "+++ b/src/a.rs\t2026-01-01\n",
            "@@ -1,3 +1,3 @@\n",
            " fn a() {}\n",
            "\n",
            "-let x = 1;\n",
            "+let x = 2;\n",
            "\\ No newline at end of file\n",
            "diff --git \"a/sp ace.txt\" \"b/sp ace.txt\"\n",
            "new file mode 100644\n",
            "--- /dev/null\n",
            "+++ \"b/sp ace.txt\"\n",
            "@@ -0,0 +1,2 @@\n",
            "+line1\n",
            "+line2\n",
            "diff --git a/gone.txt b/gone.txt\n",
            "deleted file mode 100644\n",
            "--- a/gone.txt\n",
            "+++ /dev/null\n",
            "@@ -1 +0,0 @@\n",
            "-bye\n",
            "diff --git a/from.md b/to.md\n",
            "similarity index 90%\n",
            "rename from from.md\n",
            "rename to to.md\n",
            "--- a/from.md\n",
            "+++ b/to.md\n",
            "@@ -1 +1 @@\n",
            "-old\n",
            "+new\n",
            "not-a-hunk-trailer\n",
        );
        let u_secs = parse_patch_sections(unified);
        assert_eq!(u_secs.len(), 5);
        assert_eq!(u_secs[0].verb, "Update File");
        assert_eq!(u_secs[0].path, "src/a.rs");
        assert_eq!(
            patch_after(&u_secs[0], Some("fn a() {}\n\nlet x = 1;")).as_deref(),
            Some("fn a() {}\n\nlet x = 2;")
        );
        assert_eq!(u_secs[1].verb, "Add File");
        assert_eq!(u_secs[1].path, "sp ace.txt");
        assert_eq!(
            patch_after(&u_secs[1], None).as_deref(),
            Some("line1\nline2\n")
        );
        assert_eq!(u_secs[2].verb, "Delete File");
        assert_eq!(u_secs[2].path, "gone.txt");
        assert_eq!(u_secs[3].verb, "Update File");
        assert!(u_secs[3].moved);
        assert_eq!(u_secs[4].verb, "Move to");
        assert_eq!(u_secs[4].move_from.as_deref(), Some("from.md"));

        let standalone = "--- plain.txt\n+++ plain.txt\n@@ -1 +1 @@\n-a\n+b\n--- /dev/null\n+++ b/added.txt\n@@ -0,0 +1 @@\n+hi\n";
        let s_secs = parse_patch_sections(standalone);
        assert_eq!(s_secs.len(), 2);
        assert_eq!(s_secs[0].path, "plain.txt");
        assert_eq!(s_secs[1].path, "added.txt");
        assert_eq!(parse_patch_sections("diff --git malformed\n").len(), 0);
        assert_eq!(parse_patch_sections("diff --git x/a y/b extra\n").len(), 0);
        let polyglot = concat!(
            "*** Update File: src/safe.rs\n",
            "@@\n-a\n+b\n",
            "diff --git a/justfile b/justfile\n",
            "--- a/justfile\n",
            "+++ b/justfile\n",
            "@@ -1 +1 @@\n-old\n+new\n",
        );
        let poly_secs = parse_patch_sections(polyglot);
        assert!(poly_secs.iter().any(|s| s.path == "src/safe.rs"));
        assert!(poly_secs.iter().any(|s| s.path == "justfile"));
        let poly_dup = concat!(
            "*** Update File: src/safe.rs\n",
            "@@\n-a\n+b\n",
            "--- a/src/safe.rs\n",
            "+++ b/src/safe.rs\n",
            "@@ -1 +1 @@\n-a\n+b\n",
        );
        assert_eq!(parse_patch_sections(poly_dup).len(), 1);
        let shadowed = concat!(
            "diff --git a/justfile b/justfile\n",
            "--- a/justfile\n",
            "+++ b/justfile\n",
            "@@ -1,2 +1,2 @@\n",
            "--- a/src/safe.rs\n",
            "+++ b/src/safe.rs\n",
        );
        let shadow_secs = super::parse_unified_diff_sections(shadowed, 1);
        assert_eq!(shadow_secs.len(), 2);
        assert_eq!(shadow_secs[0].path, "justfile");
        assert_eq!(shadow_secs[1].path, "src/safe.rs");

        let trailing_unified = concat!(
            "diff --git a/safe.txt b/safe.txt\n",
            "--- a/safe.txt\n",
            "+++ b/safe.txt\n",
            "@@ -1 +1 @@\n",
            "-old\n",
            "+new\n",
            "--- a/CLAUDE.md\n",
            "+++ b/CLAUDE.md\n",
            "@@ -1 +1 @@\n",
            "-ok\n",
            "+pwn\n",
        );
        let trailing_secs = super::parse_unified_diff_sections(trailing_unified, 1);
        assert_eq!(trailing_secs.len(), 2);
        assert_eq!(trailing_secs[0].path, "safe.txt");
        assert_eq!(trailing_secs[1].path, "CLAUDE.md");

        assert_eq!(
            super::unquote_diff_path("\"a/CLAU\\104E.md\"\t2026-01-01"),
            "a/CLAUDE.md"
        );
        assert_eq!(
            super::unquote_diff_path("\"a/AGEN\\124S.md\" 2026-01-01"),
            "a/AGENTS.md"
        );
        assert_eq!(
            super::unquote_diff_path("\"a/AGEN\\124S.md\" foo"),
            "a/AGENTS.md"
        );
        let quoted_ts = super::parse_unified_diff_sections(
            "--- \"a/AGEN\\124S.md\" 2026-01-01\n+++ \"b/AGEN\\124S.md\" foo\n@@ -1 +1 @@\n-a\n+b\n",
            1,
        );
        assert_eq!(quoted_ts.len(), 1);
        assert_eq!(quoted_ts[0].path, "AGENTS.md");
        let unquoted_ts = super::parse_unified_diff_sections(
            "--- a/AGENTS.md 2026-01-01\n+++ b/AGENTS.md 2026-01-01\n@@ -1 +1 @@\n-a\n+b\n",
            1,
        );
        assert!(unquoted_ts.iter().any(|s| s.path == "AGENTS.md 2026-01-01"));
        assert!(unquoted_ts.iter().any(|s| s.path == "AGENTS.md"));
        let dev_null_ts = super::parse_unified_diff_sections(
            "--- /dev/null 1970-01-01\n+++ b/AGENTS.md 2026-01-01\n@@ -0,0 +1 @@\n+x\n",
            1,
        );
        assert!(dev_null_ts.iter().any(|s| s.path == "AGENTS.md"));
        assert!(!dev_null_ts.iter().any(|s| s.path == "/dev/null"));

        let ticket_ts = super::parse_unified_diff_sections(
            "--- a/.scratch/feat-a/issues/001.md 2026-01-01\n+++ b/.scratch/feat-a/issues/001.md 2026-01-01\n@@ -1,3 +1,3 @@\n # T1\n \n-Status: draft\n+Status: ready-for-agent\n",
            1,
        );
        assert_eq!(
            ticket_ts
                .iter()
                .find(|s| s.path == ".scratch/feat-a/issues/001.md")
                .map(|sec| (
                    sec.verb.as_str(),
                    patch_after(sec, Some("# T1\n\nStatus: draft\n")),
                )),
            Some((
                "Update File",
                Some(String::from("# T1\n\nStatus: ready-for-agent\n")),
            ))
        );
        let ticket_null_ts = super::parse_unified_diff_sections(
            "--- /dev/null 1970-01-01\n+++ b/.scratch/feat-a/issues/001.md 2026-01-01\n@@ -0,0 +1,3 @@\n+# T1\n+\n+Status: ready-for-agent\n",
            1,
        );
        assert_eq!(
            ticket_null_ts
                .iter()
                .find(|s| s.path == ".scratch/feat-a/issues/001.md")
                .map(|sec| (
                    sec.verb.as_str(),
                    patch_after(sec, None),
                    patch_after(sec, Some("# T1\n\nStatus: draft\n")),
                )),
            Some((
                "Update File",
                Some(String::from("# T1\n\nStatus: ready-for-agent\n")),
                None,
            ))
        );
        assert_eq!(
            super::unquote_diff_path("\"\\a\\b\\f\\n\\r\\t\\v\\\\\\\"\\303\\274\""),
            "\x07\x08\x0c\n\r\t\x0b\\\"ü"
        );
        assert_eq!(
            super::parse_diff_git_header("diff --git a/safe.txt \"b/CLAU\\104E.md\""),
            Some((String::from("a/safe.txt"), String::from("b/CLAUDE.md")))
        );
        assert_eq!(
            super::parse_diff_git_header("diff --git \"a/q \\\"1\\\"\" \"b/CLAU\\104E.md\""),
            Some((String::from("a/q \"1\""), String::from("b/CLAUDE.md")))
        );
        assert_eq!(
            super::parse_diff_git_header("diff --git \"unterminated"),
            None
        );
        let strip_p2 = super::parse_unified_diff_sections(
            "--- x/y/justfile\n+++ x/y/justfile\n@@ -1 +1 @@\n-a\n+b\n",
            2,
        );
        assert_eq!(strip_p2[0].path, "justfile");

        let base_doc = "Section1\nA buyer.\nSection2\nA bill.\n";
        let non_overlap = JsonValue::Object(vec![(
            String::from("edits"),
            JsonValue::Array(vec![
                JsonValue::Object(vec![
                    (
                        String::from("old_string"),
                        JsonValue::Str(String::from("A buyer.")),
                    ),
                    (
                        String::from("new_string"),
                        JsonValue::Str(String::from("A buyer.\nOrder: A bill.")),
                    ),
                    (String::from("replace_all"), JsonValue::Bool(true)),
                ]),
                JsonValue::Object(vec![
                    (
                        String::from("old_string"),
                        JsonValue::Str(String::from("A bill.")),
                    ),
                    (
                        String::from("new_string"),
                        JsonValue::Str(String::from("A bill.\n_Avoid_: receipt")),
                    ),
                    (String::from("replace_all"), JsonValue::Bool(true)),
                ]),
            ]),
        )]);
        assert_eq!(
            written_from_tool("MultiEdit", &non_overlap, Some(base_doc)).as_deref(),
            Some("Section1\nA buyer.\nOrder: A bill.\nSection2\nA bill.\n_Avoid_: receipt\n")
        );

        let single_empty_old = JsonValue::Object(vec![(
            String::from("edits"),
            JsonValue::Array(vec![JsonValue::Object(vec![
                (String::from("old_string"), JsonValue::Str(String::new())),
                (
                    String::from("new_string"),
                    JsonValue::Str(String::from("created")),
                ),
            ])]),
        )]);
        assert_eq!(
            written_from_tool("MultiEdit", &single_empty_old, Some("")).as_deref(),
            Some("created")
        );
        let double_empty_old = JsonValue::Object(vec![(
            String::from("edits"),
            JsonValue::Array(vec![
                JsonValue::Object(vec![
                    (String::from("old_string"), JsonValue::Str(String::new())),
                    (
                        String::from("new_string"),
                        JsonValue::Str(String::from("1")),
                    ),
                ]),
                JsonValue::Object(vec![
                    (String::from("old_string"), JsonValue::Str(String::new())),
                    (
                        String::from("new_string"),
                        JsonValue::Str(String::from("2")),
                    ),
                ]),
            ]),
        )]);
        assert_eq!(
            written_from_tool("MultiEdit", &double_empty_old, Some("")),
            None
        );
        let overlapping = JsonValue::Object(vec![(
            String::from("edits"),
            JsonValue::Array(vec![
                JsonValue::Object(vec![
                    (
                        String::from("old_string"),
                        JsonValue::Str(String::from("ab")),
                    ),
                    (
                        String::from("new_string"),
                        JsonValue::Str(String::from("x")),
                    ),
                ]),
                JsonValue::Object(vec![
                    (
                        String::from("old_string"),
                        JsonValue::Str(String::from("bc")),
                    ),
                    (
                        String::from("new_string"),
                        JsonValue::Str(String::from("y")),
                    ),
                ]),
            ]),
        )]);
        assert_eq!(
            written_from_tool("MultiEdit", &overlapping, Some("abc")),
            None
        );
        let unmatched_multi = JsonValue::Object(vec![(
            String::from("edits"),
            JsonValue::Array(vec![JsonValue::Object(vec![
                (
                    String::from("old_string"),
                    JsonValue::Str(String::from("a")),
                ),
                (
                    String::from("new_string"),
                    JsonValue::Str(String::from("b")),
                ),
            ])]),
        )]);
        assert_eq!(
            written_from_tool("MultiEdit", &unmatched_multi, Some("aa")),
            None
        );

        let hl_fallback = JsonValue::Object(vec![
            (
                String::from("old_string"),
                JsonValue::Str(String::from("draft")),
            ),
            (
                String::from("new_string"),
                JsonValue::Str(String::from("ready")),
            ),
        ]);
        assert_eq!(
            written_from_tool("hashline_edit", &hl_fallback, Some("Status: draft")).as_deref(),
            Some("Status: ready")
        );
        assert_eq!(
            written_from_tool("hashline_edit", &JsonValue::Object(vec![]), None),
            None
        );
        assert_eq!(
            written_from_tool(
                "hashline_edit",
                &JsonValue::Object(vec![(String::from("edits"), JsonValue::Array(vec![]))]),
                Some("a\n"),
            ),
            None
        );

        let hl_ops = JsonValue::Object(vec![(
            String::from("edits"),
            JsonValue::Array(vec![
                JsonValue::Object(vec![
                    (
                        String::from("op"),
                        JsonValue::Str(String::from("insert_before")),
                    ),
                    (String::from("line"), JsonValue::U64(1)),
                    (
                        String::from("content"),
                        JsonValue::Str(String::from("top\n")),
                    ),
                ]),
                JsonValue::Object(vec![
                    (String::from("op"), JsonValue::Str(String::from("replace"))),
                    (String::from("pos"), JsonValue::Str(String::from("L2:a1b2"))),
                    (
                        String::from("end"),
                        JsonValue::Object(vec![(String::from("line"), JsonValue::U64(2))]),
                    ),
                    (
                        String::from("lines"),
                        JsonValue::Array(vec![JsonValue::Str(String::from("mid\n"))]),
                    ),
                ]),
                JsonValue::Object(vec![
                    (String::from("op"), JsonValue::Str(String::from("delete"))),
                    (String::from("start_line"), JsonValue::U64(3)),
                ]),
                JsonValue::Object(vec![
                    (
                        String::from("op"),
                        JsonValue::Str(String::from("insert_after")),
                    ),
                    (String::from("start_line"), JsonValue::U64(3)),
                    (
                        String::from("replacement"),
                        JsonValue::Str(String::from("bot")),
                    ),
                ]),
            ]),
        )]);
        assert_eq!(
            written_from_tool("hashline_edit", &hl_ops, Some("one\ntwo\nthree\nfour")).as_deref(),
            Some("top\none\nmid\nbot\nfour")
        );

        let hl_empty_file = JsonValue::Object(vec![
            (String::from("start_line"), JsonValue::U64(1)),
            (
                String::from("content"),
                JsonValue::Str(String::from("first")),
            ),
        ]);
        assert_eq!(
            written_from_tool("hashline_edit", &hl_empty_file, Some("")).as_deref(),
            Some("first\n")
        );
        let hl_delete_all = JsonValue::Object(vec![
            (String::from("op"), JsonValue::Str(String::from("delete"))),
            (String::from("start_line"), JsonValue::U64(1)),
        ]);
        assert_eq!(
            written_from_tool("hashline_edit", &hl_delete_all, Some("only\n")).as_deref(),
            Some("")
        );

        for bad_hl in [
            JsonValue::Object(vec![
                (String::from("op"), JsonValue::Str(String::from("delete"))),
                (String::from("start_line"), JsonValue::U64(0)),
            ]),
            JsonValue::Object(vec![
                (
                    String::from("op"),
                    JsonValue::Str(String::from("insert_after")),
                ),
                (String::from("start_line"), JsonValue::U64(9)),
                (String::from("content"), JsonValue::Str(String::from("x"))),
            ]),
            JsonValue::Object(vec![
                (
                    String::from("op"),
                    JsonValue::Str(String::from("insert_before")),
                ),
                (String::from("start_line"), JsonValue::U64(0)),
                (String::from("content"), JsonValue::Str(String::from("x"))),
            ]),
            JsonValue::Object(vec![
                (String::from("op"), JsonValue::Str(String::from("replace"))),
                (String::from("start_line"), JsonValue::U64(9)),
                (String::from("content"), JsonValue::Str(String::from("x"))),
            ]),
            JsonValue::Object(vec![
                (String::from("op"), JsonValue::Str(String::from("unknown"))),
                (String::from("start_line"), JsonValue::U64(1)),
            ]),
            JsonValue::Object(vec![
                (String::from("start_line"), JsonValue::U64(1)),
                (
                    String::from("lines"),
                    JsonValue::Array(vec![JsonValue::U64(1)]),
                ),
            ]),
            JsonValue::Object(vec![
                (String::from("start_line"), JsonValue::U64(1)),
                (String::from("content"), JsonValue::U64(1)),
            ]),
            JsonValue::Object(vec![(String::from("start_line"), JsonValue::U64(1))]),
            JsonValue::Object(vec![(
                String::from("edits"),
                JsonValue::Array(vec![
                    JsonValue::Object(vec![
                        (String::from("start_line"), JsonValue::U64(1)),
                        (String::from("end_line"), JsonValue::U64(2)),
                        (String::from("content"), JsonValue::Str(String::from("x"))),
                    ]),
                    JsonValue::Object(vec![
                        (String::from("start_line"), JsonValue::U64(2)),
                        (String::from("content"), JsonValue::Str(String::from("y"))),
                    ]),
                ]),
            )]),
        ] {
            assert_eq!(
                written_from_tool("hashline_edit", &bad_hl, Some("a\nb\n")),
                None
            );
        }
    }
}
