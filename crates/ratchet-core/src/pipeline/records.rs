use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use crate::ci_ops::{
    base_commit, markdown_bullets, markdown_section, markdown_tables, markdown_ticked,
    to_json_pretty,
};
use crate::config::glob_matches;
use crate::crypto::encode_hex;
use crate::json::{JsonValue, parse_json};
use crate::pipeline::workflow::parse_local_ticket;
use crate::pipeline::{git_run, git_trimmed, sha1, today_iso};

#[derive(Debug, Clone)]
pub struct QuoteDocument {
    pub text: String,
    pub markdown: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuoteEntry {
    pub index: usize,
    pub title: String,
    pub record: String,
    pub quote: String,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuotesVerdict {
    pub found: Vec<QuoteEntry>,
    pub not_found: Vec<QuoteEntry>,
}

impl QuotesVerdict {
    #[must_use]
    pub fn to_json_pretty(&self) -> String {
        let map_entry = |e: &QuoteEntry| {
            let mut fields = vec![
                (String::from("index"), JsonValue::U64(e.index as u64)),
                (String::from("title"), JsonValue::Str(e.title.clone())),
                (String::from("record"), JsonValue::Str(e.record.clone())),
                (String::from("quote"), JsonValue::Str(e.quote.clone())),
            ];
            if let Some(ref reason) = e.reason {
                fields.push((String::from("reason"), JsonValue::Str(reason.clone())));
            }
            JsonValue::Object(fields)
        };
        let obj = JsonValue::Object(vec![
            (
                String::from("found"),
                JsonValue::Array(self.found.iter().map(map_entry).collect()),
            ),
            (
                String::from("not_found"),
                JsonValue::Array(self.not_found.iter().map(map_entry).collect()),
            ),
        ]);
        to_json_pretty(&obj)
    }
}

fn strip_blockquote(mut line: &str) -> &str {
    loop {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix('>') {
            line = rest;
        } else {
            return trimmed;
        }
    }
}

fn strip_heading(line: &str) -> Option<&str> {
    let hashes = line.bytes().take_while(|&b| b == b'#').count();
    let rest = line.get(hashes..)?;
    if (1..=6).contains(&hashes) && (rest.is_empty() || rest.starts_with(char::is_whitespace)) {
        Some(rest.trim_start())
    } else {
        None
    }
}

fn strip_list_item(line: &str) -> Option<&str> {
    if let Some(first) = line.chars().next()
        && matches!(first, '-' | '*' | '+')
    {
        let rest = &line[1..];
        if rest.is_empty() || rest.starts_with(char::is_whitespace) {
            return Some(strip_checkbox(rest.trim_start()));
        }
    }
    let digits = line.bytes().take_while(u8::is_ascii_digit).count();
    let after = line.get(digits..)?;
    if digits > 0
        && (after.starts_with('.') || after.starts_with(')'))
        && (after[1..].is_empty() || after[1..].starts_with(char::is_whitespace))
    {
        Some(strip_checkbox(after[1..].trim_start()))
    } else {
        None
    }
}

fn strip_checkbox(text: &str) -> &str {
    for prefix in ["[ ] ", "[x] ", "[X] "] {
        if let Some(rest) = text.strip_prefix(prefix) {
            return rest.trim_start();
        }
    }
    text
}

fn split_table_cells(line: &str) -> Vec<String> {
    let mut cells = Vec::new();
    let mut cur = String::new();
    let mut prev_bs = false;
    for ch in line.chars() {
        if ch == '|' && !prev_bs {
            cells.push(std::mem::take(&mut cur));
        } else {
            cur.push(ch);
        }
        prev_bs = ch == '\\' && !prev_bs;
    }
    cells.push(cur);
    cells
}

fn is_sentence_end(word: &str) -> bool {
    let trimmed = word.trim_end_matches(['"', '\'', '\u{2019}', '\u{201d}', ')', ']']);
    trimmed.ends_with(['.', '!', '?'])
}

fn quote_blocks(doc: &QuoteDocument) -> (Vec<Vec<String>>, Vec<Vec<String>>) {
    if !doc.markdown {
        let units = doc
            .text
            .lines()
            .map(|l| l.split_whitespace().map(str::to_owned).collect::<Vec<_>>())
            .filter(|w| !w.is_empty())
            .collect();
        return (units, Vec::new());
    }
    let mut units = Vec::new();
    let mut paragraphs = Vec::new();
    let mut current: Vec<String> = Vec::new();
    let flush = |cur: &mut Vec<String>, u: &mut Vec<Vec<String>>, p: &mut Vec<Vec<String>>| {
        if !cur.is_empty() {
            u.push(cur.clone());
            p.push(std::mem::take(cur));
        }
    };
    for line in doc.text.lines() {
        let text = strip_blockquote(line);
        let item = strip_list_item(text);
        let heading = strip_heading(text);
        if text.is_empty() || text.starts_with('|') || heading.is_some() || item.is_some() {
            flush(&mut current, &mut units, &mut paragraphs);
        }
        if text.starts_with('|') {
            for cell in split_table_cells(text) {
                let words: Vec<String> = cell.split_whitespace().map(str::to_owned).collect();
                if !words.is_empty() {
                    units.push(words);
                }
            }
        } else if let Some(h) = heading {
            let words: Vec<String> = h.split_whitespace().map(str::to_owned).collect();
            if !words.is_empty() {
                units.push(words);
            }
        } else if let Some(it) = item {
            current.extend(it.split_whitespace().map(str::to_owned));
        } else {
            current.extend(text.split_whitespace().map(str::to_owned));
        }
    }
    flush(&mut current, &mut units, &mut paragraphs);
    (units, paragraphs)
}

#[must_use]
pub fn document_holds_quote(doc: &QuoteDocument, quote: &str) -> bool {
    if !quote.chars().any(char::is_alphanumeric) {
        return false;
    }
    let wanted: Vec<String> = quote.split_whitespace().map(str::to_owned).collect();
    let (units, paragraphs) = quote_blocks(doc);
    if units.contains(&wanted) {
        return true;
    }
    let size = wanted.len();
    for para in &paragraphs {
        if para.len() < size {
            continue;
        }
        for start in 0..=(para.len() - size) {
            if para[start..start + size] == wanted
                && (start == 0 || is_sentence_end(&para[start - 1]))
                && (start + size == para.len() || wanted.last().is_some_and(|w| is_sentence_end(w)))
            {
                return true;
            }
        }
    }
    false
}

fn collect_docs_in_dir(dir: &Path, out: &mut Vec<QuoteDocument>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for p in paths {
        if p.is_dir() {
            collect_docs_in_dir(&p, out);
        } else if let Ok(text) = fs::read_to_string(&p) {
            out.push(QuoteDocument {
                text,
                markdown: p.extension().is_none_or(|e| e != "toml"),
            });
        }
    }
}

#[must_use]
pub fn load_record_files(root: &Path, relative: &str) -> Option<Vec<QuoteDocument>> {
    let path = root.join(relative);
    if path.is_dir() {
        let mut docs = Vec::new();
        collect_docs_in_dir(&path, &mut docs);
        return Some(docs);
    }
    if path.is_file() {
        let Ok(text) = fs::read_to_string(&path) else {
            return Some(Vec::new());
        };
        return Some(vec![QuoteDocument {
            text,
            markdown: path.extension().is_none_or(|e| e != "toml"),
        }]);
    }
    None
}

fn resolve_quote_record_path(name: &str) -> Option<&str> {
    match name {
        "AGENTS.md" | "GLOSSARY.md" | "DESIGN.md" | "guards/manifest.toml" => Some(name),
        "binding" | "docs/process/binding.md" => Some("docs/process/binding.md"),
        "docs/adr" | "docs/adr/" => Some("docs/adr"),
        _ => {
            if (name.starts_with("docs/adr/") && !name.split('/').any(|p| p == ".."))
                || (name.starts_with("docs/features/")
                    && name.ends_with("/spec.md")
                    && name.matches('/').count() == 3)
            {
                Some(name)
            } else {
                None
            }
        }
    }
}

#[must_use]
pub fn check_quotes(
    findings: &[JsonValue],
    root: &Path,
    given: &BTreeMap<String, Option<Vec<QuoteDocument>>>,
) -> QuotesVerdict {
    let mut found = Vec::new();
    let mut not_found = Vec::new();
    for (index, item) in findings.iter().enumerate() {
        if item.as_object().is_none() {
            not_found.push(QuoteEntry {
                index,
                title: String::new(),
                record: String::new(),
                quote: String::new(),
                reason: Some(String::from("it is not an object")),
            });
            continue;
        }
        let sev = item
            .get("severity")
            .and_then(JsonValue::as_str)
            .unwrap_or("");
        let has_breaks = item.get("breaks").is_some();
        if !matches!(sev, "blocker" | "major") && !has_breaks {
            continue;
        }
        let title = item
            .get("title")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .to_owned();
        let breaks = item.get("breaks");
        let rec = breaks
            .and_then(|b| b.get("record"))
            .and_then(JsonValue::as_str);
        let quote = breaks
            .and_then(|b| b.get("quote"))
            .and_then(JsonValue::as_str);
        let (Some(record_name), Some(quote_text)) = (rec, quote) else {
            not_found.push(QuoteEntry {
                index,
                title,
                record: rec.unwrap_or("").to_owned(),
                quote: quote.unwrap_or("").to_owned(),
                reason: Some(String::from(
                    "it carries no `breaks` with a `record` and a `quote`, both text",
                )),
            });
            continue;
        };
        let docs_res: Result<Option<Vec<QuoteDocument>>, String> =
            if let Some(custom) = given.get(record_name) {
                Ok(custom.clone())
            } else if let Some(rel) = resolve_quote_record_path(record_name) {
                Ok(load_record_files(root, rel))
            } else {
                Err(format!("`{record_name}` is not a record the ADR lists"))
            };
        match docs_res {
            Err(reason) => not_found.push(QuoteEntry {
                index,
                title,
                record: record_name.to_owned(),
                quote: quote_text.to_owned(),
                reason: Some(reason),
            }),
            Ok(None) => not_found.push(QuoteEntry {
                index,
                title,
                record: record_name.to_owned(),
                quote: quote_text.to_owned(),
                reason: Some(format!("the record `{record_name}` is absent")),
            }),
            Ok(Some(docs)) => {
                if docs.iter().any(|d| document_holds_quote(d, quote_text)) {
                    found.push(QuoteEntry {
                        index,
                        title,
                        record: record_name.to_owned(),
                        quote: quote_text.to_owned(),
                        reason: None,
                    });
                } else {
                    not_found.push(QuoteEntry {
                        index,
                        title,
                        record: record_name.to_owned(),
                        quote: quote_text.to_owned(),
                        reason: Some(format!(
                            "the record `{record_name}` does not hold the quote: copy the whole sentence, list item, cell or line as the record writes it"
                        )),
                    });
                }
            }
        }
    }
    QuotesVerdict { found, not_found }
}

#[allow(clippy::missing_errors_doc)]
pub fn run_quotes_file(
    findings_path: &Path,
    root: &Path,
    record_pairs: &[String],
) -> Result<QuotesVerdict, String> {
    let raw = fs::read_to_string(findings_path)
        .map_err(|_| String::from("there is no such file, or it is not text"))?;
    let val = parse_json(&raw).map_err(|e| format!("it is not JSON ({e})"))?;
    let list = match &val {
        JsonValue::Array(items) => items.as_slice(),
        JsonValue::Object(_) => val
            .get("findings")
            .and_then(JsonValue::as_array)
            .ok_or_else(|| {
                String::from(
                    "it is neither a list of findings nor an object with a `findings` list",
                )
            })?,
        _ => {
            return Err(String::from(
                "it is neither a list of findings nor an object with a `findings` list",
            ));
        }
    };
    let mut given = BTreeMap::new();
    for pair in record_pairs {
        let Some((name, rel)) = pair.split_once('=') else {
            return Err(format!("`--record {pair}` is not NAME=PATH"));
        };
        if name.is_empty() || rel.is_empty() {
            return Err(format!("`--record {pair}` is not NAME=PATH"));
        }
        given.insert(name.to_owned(), load_record_files(root, rel));
    }
    Ok(check_quotes(list, root, &given))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenumberOutcome {
    pub old_rel: String,
    pub new_rel: String,
    pub updated: Vec<(String, usize)>,
}

fn replace_word_boundary(
    line: &str,
    needle: &str,
    replacement: &str,
    check_left_digit: bool,
) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(pos) = rest.find(needle) {
        let left = &rest[..pos];
        let after_pos = pos + needle.len();
        let left_ok = if check_left_digit {
            !left.chars().next_back().is_some_and(|c| c.is_ascii_digit())
        } else {
            !left
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
        };
        let right_ok = !rest[after_pos..]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
        if left_ok && right_ok {
            out.push_str(left);
            out.push_str(replacement);
        } else {
            out.push_str(&rest[..after_pos]);
        }
        rest = &rest[after_pos..];
    }
    out.push_str(rest);
    out
}

#[allow(clippy::needless_pass_by_value)]
fn rec_io_err(e: std::io::Error) -> String {
    e.to_string()
}

fn rewrite_adr_line(
    line: &str,
    old_name: &str,
    new_name: &str,
    from_tag: &str,
    to_tag: &str,
) -> String {
    let s1 = replace_word_boundary(line, old_name, new_name, true);
    let s2 = replace_word_boundary(
        &s1,
        &format!("ADR {from_tag}"),
        &format!("ADR {to_tag}"),
        false,
    );
    let s3 = replace_word_boundary(
        &s2,
        &format!("ADR-{from_tag}"),
        &format!("ADR-{to_tag}"),
        false,
    );
    replace_word_boundary(
        &s3,
        &format!("superseded-by: {from_tag}"),
        &format!("superseded-by: {to_tag}"),
        false,
    )
}

fn has_ext(path: &str, ext: &str) -> bool {
    Path::new(path)
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case(ext))
}

#[allow(clippy::missing_errors_doc, clippy::too_many_lines)]
pub fn run_adr_renumber(
    root: &Path,
    source: u32,
    target: u32,
    file_arg: Option<&str>,
    explicit_base: Option<&str>,
) -> Result<RenumberOutcome, String> {
    if source == target {
        return Err(format!(
            "source and target ADR numbers are both {source:04}"
        ));
    }
    let from_tag = format!("{source:04}");
    let to_tag = format!("{target:04}");
    let adr_dir = root.join("docs/adr");
    let old_path = if let Some(explicit) = file_arg {
        let cand = if Path::new(explicit).is_absolute() {
            PathBuf::from(explicit)
        } else {
            root.join(explicit)
        };
        let fname = cand.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if !cand.is_file() || !fname.starts_with(&format!("{from_tag}-")) || !has_ext(fname, "md") {
            return Err(format!(
                "--file '{explicit}' must be an existing docs/adr/{from_tag}-*.md"
            ));
        }
        cand
    } else {
        let mut matches: Vec<PathBuf> = fs::read_dir(&adr_dir)
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with(&format!("{from_tag}-")) && has_ext(n, "md"))
            })
            .collect();
        matches.sort();
        if matches.is_empty() {
            return Err(format!("no ADR file matching docs/adr/{from_tag}-*.md"));
        }
        if matches.len() > 1 {
            let names: Vec<String> = matches
                .iter()
                .filter_map(|p| p.file_name().and_then(|n| n.to_str()))
                .map(|n| format!("docs/adr/{n}"))
                .collect();
            return Err(format!(
                "multiple ADRs match {from_tag} ({}); pass --file",
                names.join(", ")
            ));
        }
        matches.remove(0)
    };
    let target_exists = fs::read_dir(&adr_dir)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            p.is_file()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with(&format!("{to_tag}-")) && has_ext(n, "md"))
        });
    if let Some(existing) = target_exists {
        let name = existing.file_name().and_then(|n| n.to_str()).unwrap_or("");
        return Err(format!(
            "target ADR {to_tag} already exists: docs/adr/{name}"
        ));
    }
    let old_name = old_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_owned();
    let slug = old_name
        .strip_prefix(&format!("{from_tag}-"))
        .unwrap_or(&old_name);
    let new_name = format!("{to_tag}-{slug}");
    let old_rel = format!("docs/adr/{old_name}");
    let new_rel = format!("docs/adr/{new_name}");
    if git_run(root, &["ls-files", "--error-unmatch", "--", &old_rel]).is_some() {
        let _ = git_run(root, &["mv", "--", &old_rel, &new_rel]);
    } else {
        fs::rename(root.join(&old_rel), root.join(&new_rel)).map_err(rec_io_err)?;
    }

    let mut files = BTreeSet::new();
    files.insert(new_rel.clone());
    if let Some(base) = base_commit(root, explicit_base) {
        for p in git_run(root, &["diff", "--name-only", "--no-renames", "-z", &base])
            .unwrap_or_default()
            .split('\0')
            .filter(|s| !s.is_empty())
        {
            files.insert(p.to_owned());
        }
    } else {
        for p in git_run(root, &["ls-files", "-z"])
            .unwrap_or_default()
            .split('\0')
            .filter(|s| !s.is_empty())
        {
            files.insert(p.to_owned());
        }
    }
    for p in git_run(root, &["ls-files", "--others", "--exclude-standard", "-z"])
        .unwrap_or_default()
        .split('\0')
        .filter(|s| !s.is_empty())
    {
        files.insert(p.to_owned());
    }

    let mut updated = Vec::new();
    for rel in files {
        let path = root.join(&rel);
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        if bytes.iter().take(8000).any(|&b| b == 0) {
            continue;
        }
        let Ok(text) = String::from_utf8(bytes) else {
            continue;
        };
        let mut count = 0usize;
        let mut out = String::with_capacity(text.len());
        for line in text.split_inclusive('\n') {
            let next = rewrite_adr_line(line, &old_name, &new_name, &from_tag, &to_tag);
            if next != line {
                count += 1;
            }
            out.push_str(&next);
        }
        if count > 0 {
            let _ = fs::write(&path, out);
            updated.push((rel, count));
        }
    }
    Ok(RenumberOutcome {
        old_rel,
        new_rel,
        updated,
    })
}

pub const DRIFT_DEFAULT_WINDOW: usize = 15;
const DRIFT_MIN_COMMITS: usize = 5;
const DRIFT_MAX_COMMIT_FILES: usize = 30;
const DRIFT_MIN_COCHANGE: usize = 4;
const DRIFT_MIN_HOTSPOT: usize = 5;
const DRIFT_MIN_CROWDED: usize = 5;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriftCoChange {
    pub first: String,
    pub second: String,
    pub count: usize,
    pub total: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriftHotspot {
    pub path: String,
    pub count: usize,
    pub total: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriftCrowding {
    pub crowded: usize,
    pub total: usize,
    pub ceiling: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriftReport {
    pub commits: usize,
    pub cochanges: Vec<DriftCoChange>,
    pub hotspots: Vec<DriftHotspot>,
    pub crowding: Option<DriftCrowding>,
    pub proposal: Option<String>,
}

impl DriftReport {
    #[must_use]
    pub fn signals(&self) -> BTreeMap<String, usize> {
        let mut out = BTreeMap::new();
        for p in self.cochanges.iter().take(2) {
            out.insert(format!("cochange:{}<->{}", p.first, p.second), p.count);
        }
        for h in self.hotspots.iter().take(2) {
            out.insert(format!("hotspot:{}", h.path), h.count);
        }
        if let Some(ref c) = self.crowding {
            out.insert(String::from("crowding"), c.crowded);
        }
        out
    }

    #[must_use]
    pub fn to_json_pretty(&self) -> String {
        let cochanges = self
            .cochanges
            .iter()
            .map(|c| {
                JsonValue::Object(vec![
                    (String::from("first"), JsonValue::Str(c.first.clone())),
                    (String::from("second"), JsonValue::Str(c.second.clone())),
                    (String::from("count"), JsonValue::U64(c.count as u64)),
                    (String::from("total"), JsonValue::U64(c.total as u64)),
                ])
            })
            .collect();
        let hotspots = self
            .hotspots
            .iter()
            .map(|h| {
                JsonValue::Object(vec![
                    (String::from("path"), JsonValue::Str(h.path.clone())),
                    (String::from("count"), JsonValue::U64(h.count as u64)),
                    (String::from("total"), JsonValue::U64(h.total as u64)),
                ])
            })
            .collect();
        let crowding = self.crowding.as_ref().map_or(JsonValue::Null, |c| {
            JsonValue::Object(vec![
                (String::from("crowded"), JsonValue::U64(c.crowded as u64)),
                (String::from("total"), JsonValue::U64(c.total as u64)),
                (String::from("ceiling"), JsonValue::U64(c.ceiling as u64)),
            ])
        });
        let proposal = self
            .proposal
            .as_ref()
            .map_or(JsonValue::Null, |p| JsonValue::Str(p.clone()));
        to_json_pretty(&JsonValue::Object(vec![
            (String::from("commits"), JsonValue::U64(self.commits as u64)),
            (String::from("cochanges"), JsonValue::Array(cochanges)),
            (String::from("hotspots"), JsonValue::Array(hotspots)),
            (String::from("crowding"), crowding),
            (String::from("proposal"), proposal),
        ]))
    }
}

fn is_drift_product_path(path: &str) -> bool {
    let low = path.to_ascii_lowercase();
    if has_ext(&low, "md")
        || has_ext(&low, "lock")
        || low.ends_with("lock.json")
        || low.ends_with("lock.yaml")
    {
        return false;
    }
    for prefix in [
        "docs/",
        ".github/",
        "quality/",
        "guards/",
        ".ratchet/",
        ".scratch/",
        "tests/",
        "test/",
    ] {
        if low.starts_with(prefix) {
            return false;
        }
    }
    let name = Path::new(&low)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    !matches!(name, "justfile" | "makefile" | "license" | "readme.md")
        && !name.contains("test")
        && !name.contains("spec")
}

fn drift_declined_scores(root: &Path) -> BTreeMap<String, usize> {
    let mut scores = BTreeMap::new();
    let Ok(raw) = fs::read_to_string(root.join(".ratchet/events.tsv")) else {
        return scores;
    };
    for line in raw.lines().skip(1) {
        let cells: Vec<&str> = line.split('\t').collect();
        if cells.len() == 4
            && cells[1] == "drift"
            && let Some((k, v)) = cells[2].rsplit_once('=')
            && let Ok(n) = v.parse::<usize>()
        {
            let entry = scores.entry(k.to_owned()).or_insert(0);
            if n > *entry {
                *entry = n;
            }
        }
    }
    scores
}

#[must_use]
#[allow(clippy::cast_precision_loss, clippy::too_many_lines)]
pub fn measure_drift(root: &Path, window: usize) -> DriftReport {
    let max_n = format!("-n{}", window.saturating_mul(4).max(1));
    let raw_log = git_run(
        root,
        &[
            "log",
            "--first-parent",
            &max_n,
            "--format=format:RATCHET_DRIFT_COMMIT",
            "--name-only",
        ],
    )
    .unwrap_or_default();
    let mut commits: Vec<Vec<String>> = Vec::new();
    let mut current: Option<BTreeSet<String>> = None;
    for line in raw_log.lines() {
        let trimmed = line.trim();
        if trimmed == "RATCHET_DRIFT_COMMIT" {
            if let Some(set) = current.take()
                && (1..=DRIFT_MAX_COMMIT_FILES).contains(&set.len())
            {
                commits.push(set.into_iter().collect());
            }
            current = Some(BTreeSet::new());
        } else if !trimmed.is_empty()
            && is_drift_product_path(trimmed)
            && let Some(ref mut set) = current
        {
            set.insert(trimmed.to_owned());
        }
    }
    if let Some(set) = current
        && (1..=DRIFT_MAX_COMMIT_FILES).contains(&set.len())
    {
        commits.push(set.into_iter().collect());
    }
    commits.truncate(window);
    let total = commits.len();
    let mut cochanges = Vec::new();
    let mut hotspots = Vec::new();
    if total >= DRIFT_MIN_COMMITS {
        let mut churn: BTreeMap<String, usize> = BTreeMap::new();
        let mut pairs: BTreeMap<(String, String), usize> = BTreeMap::new();
        for files in &commits {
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
        for (path, count) in churn {
            if count >= DRIFT_MIN_HOTSPOT && (count as f64) / (total as f64) >= 0.35 {
                hotspots.push(DriftHotspot { path, count, total });
            }
        }
        hotspots.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.path.cmp(&b.path)));
        for ((first, second), count) in pairs {
            if count >= DRIFT_MIN_COCHANGE && (count as f64) / (total as f64) >= 0.40 {
                cochanges.push(DriftCoChange {
                    first,
                    second,
                    count,
                    total,
                });
            }
        }
        cochanges.sort_by(|a, b| {
            b.count
                .cmp(&a.count)
                .then_with(|| a.first.cmp(&b.first))
                .then_with(|| a.second.cmp(&b.second))
        });
    }
    let crowding = compute_drift_crowding(root);
    let mut report = DriftReport {
        commits: total,
        cochanges,
        hotspots,
        crowding,
        proposal: None,
    };
    let declined = drift_declined_scores(root);
    let fresh: BTreeMap<String, usize> = report
        .signals()
        .into_iter()
        .filter(|(k, v)| declined.get(k).is_none_or(|d| v > d))
        .collect();
    if !fresh.is_empty() {
        let mut snippets: Vec<String> = report
            .cochanges
            .iter()
            .take(2)
            .filter(|p| fresh.contains_key(&format!("cochange:{}<->{}", p.first, p.second)))
            .map(|p| {
                format!(
                    "co-change `{}` <-> `{}` ({}/{} PRs)",
                    p.first, p.second, p.count, p.total
                )
            })
            .collect();
        snippets.extend(
            report
                .hotspots
                .iter()
                .take(2)
                .filter(|h| fresh.contains_key(&format!("hotspot:{}", h.path)))
                .map(|h| format!("hotspot `{}` ({}/{} PRs)", h.path, h.count, h.total)),
        );
        if let Some(ref c) = report.crowding
            && fresh.contains_key("crowding")
        {
            snippets.push(format!(
                "file-cap crowding ({}/{} files near {}-line limit)",
                c.crowded, c.total, c.ceiling
            ));
        }
        report.proposal = Some(format!(
            "structural-drift tripwire over the last {} product changes: {}. Consider `/ratchet:architecture` or a structural refactoring pass (run `route.py --decline drift` to snooze until metrics worsen)",
            report.commits,
            snippets.join("; ")
        ));
    }
    report
}

#[allow(clippy::cast_precision_loss)]
fn compute_drift_crowding(root: &Path) -> Option<DriftCrowding> {
    let binding = fs::read_to_string(root.join("docs/process/binding.md")).ok()?;
    let limits = markdown_section(&binding, "## Limits");
    let ceiling = limits
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| s.len() >= 3 && s.len() <= 4)
        .filter_map(|s| s.parse::<usize>().ok())
        .find(|&n| (100..=5000).contains(&n))?;
    let tracked = git_run(root, &["ls-files", "-z"])?;
    let mut counts = Vec::new();
    for rel in tracked.split('\0').filter(|s| !s.is_empty()) {
        if is_drift_product_path(rel)
            && let Ok(text) = fs::read_to_string(root.join(rel))
        {
            counts.push(text.lines().count());
        }
    }
    if counts.len() < DRIFT_MIN_CROWDED {
        return None;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let floor = ((ceiling as f64) * 0.85) as usize;
    let crowded = counts.iter().filter(|&&c| c >= floor).count();
    if crowded >= DRIFT_MIN_CROWDED && (crowded as f64) / (counts.len() as f64) >= 0.20 {
        Some(DriftCrowding {
            crowded,
            total: counts.len(),
            ceiling,
        })
    } else {
        None
    }
}

#[allow(clippy::missing_errors_doc)]
pub fn decline_drift(root: &Path) -> Result<String, (i32, String)> {
    let report = measure_drift(root, DRIFT_DEFAULT_WINDOW);
    let declined = drift_declined_scores(root);
    let fresh: BTreeMap<String, usize> = report
        .signals()
        .into_iter()
        .filter(|(k, v)| declined.get(k).is_none_or(|d| v > d))
        .collect();
    if fresh.is_empty() {
        return Err((
            2,
            String::from(
                "route: no structural-drift tripwire is active, so there is nothing to decline",
            ),
        ));
    }
    let log = root.join(".ratchet/events.tsv");
    let _ = log.parent().map(fs::create_dir_all);
    if !log.is_file() {
        let _ = fs::write(&log, "date\tevent\tsign\tstatus\n");
    }
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log)
        .map_err(|e| (1, rec_io_err(e)))?;
    let today = today_iso();
    for (k, v) in fresh {
        let _ = writeln!(file, "{today}\tdrift\t{k}={v}\tdeclined");
    }
    Ok(String::from(
        "route: `drift` is snoozed until a new signal appears or an existing one worsens",
    ))
}

#[derive(Debug, Clone)]
pub struct DocKind {
    pub name: String,
    pub paths: Vec<String>,
    pub prune: String,
    pub keeps: Vec<String>,
}

fn default_doc_kinds() -> Vec<DocKind> {
    vec![
        DocKind {
            name: String::from("steering"),
            paths: vec![
                String::from(".scratch/**/*.md"),
                String::from("docs/features/*/spec.md"),
            ],
            prune: String::from("never"),
            keeps: Vec::new(),
        },
        DocKind {
            name: String::from("binding"),
            paths: vec![String::from("docs/process/binding.md")],
            prune: String::from("never"),
            keeps: Vec::new(),
        },
        DocKind {
            name: String::from("architecture"),
            paths: vec![
                String::from("docs/adr/**"),
                String::from("docs/design-brief.md"),
            ],
            prune: String::from("never"),
            keeps: Vec::new(),
        },
        DocKind {
            name: String::from("docs"),
            paths: vec![String::from("docs/**/*.md"), String::from("README.md")],
            prune: String::from("pass"),
            keeps: Vec::new(),
        },
    ]
}

fn load_doc_kinds(root: &Path) -> Vec<DocKind> {
    let mut kinds = default_doc_kinds();
    let Ok(binding) = fs::read_to_string(root.join("docs/process/binding.md")) else {
        return kinds;
    };
    let sec = markdown_section(&binding, "## Documents");
    for table in markdown_tables(&sec) {
        if table.header.len() >= 3 && table.header[0] == "Kind" {
            for row in table.rows {
                let name = row[0].trim_matches(|c| c == '`' || c == ' ').to_owned();
                if name.is_empty() || name.starts_with('<') {
                    continue;
                }
                let paths: Vec<String> = markdown_ticked(&row[1])
                    .into_iter()
                    .flat_map(|item| {
                        item.split(',')
                            .map(|s| s.trim().to_owned())
                            .collect::<Vec<_>>()
                    })
                    .filter(|s| !s.is_empty())
                    .collect();
                let prune_cell = row[2].trim();
                let prune = if prune_cell.starts_with("pass") || prune_cell.starts_with("`pass`") {
                    String::from("pass")
                } else {
                    String::from("never")
                };
                let keeps = if let Some((_, tail)) = prune_cell.split_once("keeping") {
                    markdown_ticked(tail)
                } else {
                    Vec::new()
                };
                if !paths.is_empty() {
                    kinds.insert(
                        0,
                        DocKind {
                            name,
                            paths,
                            prune,
                            keeps,
                        },
                    );
                }
            }
        }
    }
    kinds
}

fn doc_kind_of<'a>(path: &str, kinds: &'a [DocKind]) -> Option<&'a DocKind> {
    kinds
        .iter()
        .find(|k| k.paths.iter().any(|p| glob_matches(p, path)))
}

fn posix_normpath(folder: &str, target: &str) -> String {
    let combined = if target.starts_with('/') || folder.is_empty() {
        target.to_owned()
    } else {
        format!("{folder}/{target}")
    };
    let mut stack: Vec<&str> = Vec::new();
    for part in combined.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if stack.last().is_some_and(|&p| p != "..") {
                    stack.pop();
                } else {
                    stack.push("..");
                }
            }
            other => stack.push(other),
        }
    }
    stack.join("/")
}

fn extract_markdown_links(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'[' {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j] != b']' && bytes[j] != b'\n' {
                j += 1;
            }
            if j + 1 < bytes.len() && bytes[j] == b']' && bytes[j + 1] == b'(' {
                let start = j + 2;
                let mut k = start;
                while k < bytes.len()
                    && bytes[k] != b')'
                    && bytes[k] != b'\n'
                    && !bytes[k].is_ascii_whitespace()
                {
                    k += 1;
                }
                if k < bytes.len() && bytes[k] == b')' && k > start {
                    let raw = &text[start..k];
                    let target = raw.split('#').next().unwrap_or("");
                    if !target.is_empty() {
                        out.push(target.to_owned());
                    }
                    i = k + 1;
                    continue;
                }
            }
        }
        i += 1;
    }
    out
}

fn extract_citations(text: &str, page: &str) -> Vec<(String, Option<String>)> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for item in markdown_ticked(text) {
        let (path_part, sym) = match item.split_once(':') {
            Some((p, s)) if !s.is_empty() && !p.contains("://") => (p, Some(s.to_owned())),
            _ => (item.as_str(), None),
        };
        if path_part.contains('/')
            && !path_part.contains(' ')
            && !path_part.contains("://")
            && seen.insert((path_part.to_owned(), sym.clone()))
        {
            out.push((path_part.to_owned(), sym));
        }
    }
    let folder = page.rsplit_once('/').map_or("", |(dir, _)| dir);
    for target in extract_markdown_links(text) {
        if target.contains(':') {
            continue;
        }
        let norm = posix_normpath(folder, &target);
        let first = norm.split('/').next().unwrap_or("");
        if !matches!(first, "" | "." | "..") && seen.insert((norm.clone(), None)) {
            out.push((norm, None));
        }
    }
    out
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn holds_whole_word(text: &str, symbol: &str) -> bool {
    if symbol.is_empty() {
        return false;
    }
    let mut start = 0;
    while let Some(rel) = text[start..].find(symbol) {
        let pos = start + rel;
        let end = pos + symbol.len();
        let left_ok = !text[..pos].chars().next_back().is_some_and(is_word_char);
        let right_ok = !text[end..].chars().next().is_some_and(is_word_char);
        if left_ok && right_ok {
            return true;
        }
        start = pos + symbol.chars().next().map_or(1, char::len_utf8);
    }
    false
}

#[must_use]
pub fn documents_cited(root: &Path, pages: &[String]) -> Vec<String> {
    let tracked: BTreeSet<String> = git_run(root, &["ls-files", "-z"])
        .unwrap_or_default()
        .split('\0')
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    let mut findings = Vec::new();
    for page in pages {
        let text = fs::read_to_string(root.join(page)).unwrap_or_default();
        for (cited_path, sym) in extract_citations(&text, page) {
            let exists = tracked.contains(&cited_path)
                || tracked
                    .iter()
                    .any(|t| t.starts_with(&format!("{cited_path}/")))
                || root.join(&cited_path).exists();
            if !exists {
                findings.push(format!("cited: {page}: `{cited_path}` is not in the tree"));
            } else if let Some(symbol) = sym {
                let target = fs::read_to_string(root.join(&cited_path)).unwrap_or_default();
                if !holds_whole_word(&target, &symbol) {
                    findings.push(format!(
                        "cited: {page}: `{cited_path}` does not hold `{symbol}` as a whole word"
                    ));
                }
            }
        }
    }
    findings
}

#[must_use]
pub fn documents_prunable_line(root: &Path) -> String {
    let kinds = load_doc_kinds(root);
    let tracked: Vec<String> = git_run(root, &["ls-files", "-z"])
        .unwrap_or_default()
        .split('\0')
        .filter(|s| !s.is_empty() && has_ext(s, "md"))
        .map(str::to_owned)
        .collect();
    let mut counts: Vec<(String, usize)> = Vec::new();
    for kind in kinds.iter().filter(|k| k.prune == "pass") {
        let mut total = 0usize;
        for page in &tracked {
            if doc_kind_of(page, &kinds).is_some_and(|matched| matched.name == kind.name) {
                let text = fs::read_to_string(root.join(page)).unwrap_or_default();
                let filled = text.lines().filter(|l| !l.trim().is_empty()).count();
                let kept: usize = kind
                    .keeps
                    .iter()
                    .map(|h| {
                        let sec = markdown_section(&text, h);
                        let sec_filled = sec.lines().filter(|l| !l.trim().is_empty()).count();
                        let has_head = usize::from(text.lines().any(|l| l.trim() == h));
                        has_head + sec_filled
                    })
                    .sum();
                total += filled.saturating_sub(kept);
            }
        }
        counts.push((kind.name.clone(), total));
    }
    let summary = counts
        .iter()
        .map(|(n, c)| format!("{n} {c}"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "prunable lines: {summary} (a count, not a gate; /ratchet:prune pages cuts them when a pass is due)"
    )
}

#[must_use]
pub fn documents_stale(root: &Path) -> Vec<(String, String)> {
    let kinds = load_doc_kinds(root);
    let tracked: BTreeSet<String> = git_run(root, &["ls-files", "-z"])
        .unwrap_or_default()
        .split('\0')
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    let mut stale = Vec::new();
    let mut seen_pairs = BTreeSet::new();
    for page in tracked.iter().filter(|p| has_ext(p, "md")) {
        if doc_kind_of(page, &kinds).is_none_or(|k| k.prune != "pass") {
            continue;
        }
        let text = fs::read_to_string(root.join(page)).unwrap_or_default();
        let Some(last) = git_trimmed(root, &["log", "-1", "--format=%H", "--", page]) else {
            continue;
        };
        for (cited_path, _) in extract_citations(&text, page) {
            if tracked.contains(&cited_path)
                && seen_pairs.insert((page.clone(), cited_path.clone()))
                && let Some(cnt) = git_trimmed(
                    root,
                    &[
                        "rev-list",
                        "--count",
                        &format!("{last}..HEAD"),
                        "--",
                        &cited_path,
                    ],
                )
                && cnt.parse::<usize>().unwrap_or(0) > 0
            {
                stale.push((page.clone(), cited_path));
            }
        }
    }
    stale
}

#[allow(clippy::missing_errors_doc)]
pub fn documents_passed(root: &Path) -> Result<String, String> {
    let Some(commit) = git_trimmed(root, &["rev-parse", "--verify", "HEAD"]) else {
        return Err(String::from(
            "passed: the default branch has no commit to count from",
        ));
    };
    let dest = root.join(".ratchet/prune-pass");
    let _ = dest.parent().map(fs::create_dir_all);
    fs::write(&dest, format!("{commit}\n")).map_err(rec_io_err)?;
    let short: String = commit.chars().take(12).collect();
    Ok(format!("passed: merges are counted from {short}"))
}

fn is_steering_doc(path: &str) -> bool {
    glob_matches(".scratch/**/*.md", path) || glob_matches("docs/features/*/spec.md", path)
}

fn is_steering_ticket(path: &str) -> bool {
    let parent = path.rsplit_once('/').map_or("", |(d, _)| d);
    is_steering_doc(path) && parent.rsplit_once('/').map_or(parent, |(_, last)| last) == "issues"
}

fn steering_unit_of(path: &str) -> String {
    let folder = path.rsplit_once('/').map_or("", |(d, _)| d);
    if folder.rsplit_once('/').map_or(folder, |(_, last)| last) == "issues" {
        folder.rsplit_once('/').map_or("", |(d, _)| d).to_owned()
    } else {
        folder.to_owned()
    }
}

fn parse_answer_line(line: &str) -> (Option<String>, String) {
    let trimmed = line.trim();
    let text = trimmed.strip_prefix("- ").unwrap_or(trimmed);
    if let Some((head, rest)) = text.split_once(": ") {
        let b = head.as_bytes();
        if b.len() == 10
            && b[4] == b'-'
            && b[7] == b'-'
            && b[..4].iter().all(u8::is_ascii_digit)
            && b[5..7].iter().all(u8::is_ascii_digit)
            && b[8..10].iter().all(u8::is_ascii_digit)
        {
            return (Some(head.to_owned()), rest.trim().to_owned());
        }
    }
    (None, text.to_owned())
}

fn insert_owners_words(brief: &str, new_lines: &[String]) -> Option<String> {
    let rows: Vec<&str> = brief.split('\n').collect();
    let start = rows
        .iter()
        .position(|r| r.trim() == "## In the owner's words")?;
    let end = rows
        .iter()
        .enumerate()
        .skip(start + 1)
        .find(|(_, r)| r.starts_with("## "))
        .map_or(rows.len(), |(idx, _)| idx);
    let last = rows[start + 1..end]
        .iter()
        .enumerate()
        .rev()
        .find(|(_, r)| !r.trim().is_empty())
        .map_or(start, |(offset, _)| start + 1 + offset);
    let tail = &rows[last + 1..];
    let empty = last == start;
    let mut out: Vec<String> = rows[..=last].iter().map(|s| (*s).to_owned()).collect();
    if empty {
        out.push(String::new());
    }
    out.extend(new_lines.iter().cloned());
    if empty && tail.first().is_some_and(|s| !s.trim().is_empty()) {
        out.push(String::new());
    }
    out.extend(tail.iter().map(|s| (*s).to_owned()));
    Some(out.join("\n"))
}

fn prune_empty_parents(root: &Path, path: &Path) {
    let mut cur = path.parent();
    while let Some(dir) = cur {
        if dir == root {
            break;
        }
        if fs::remove_dir(dir).is_err() {
            break;
        }
        cur = dir.parent();
    }
}

#[must_use]
#[allow(clippy::too_many_lines)]
pub fn documents_expire(root: &Path) -> (bool, Vec<String>) {
    let tracked: Vec<String> = git_run(root, &["ls-files", "-z"])
        .unwrap_or_default()
        .split('\0')
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    let mut tree: BTreeMap<String, String> = BTreeMap::new();
    for path in tracked {
        let is_verdict = path.rsplit_once('/').map_or(path.as_str(), |(_, f)| f) == "verdict.json";
        if (is_steering_doc(&path) || is_verdict)
            && let Ok(text) = fs::read_to_string(root.join(&path))
        {
            tree.insert(path, text);
        }
    }
    let mut units: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for path in tree.keys() {
        if is_steering_doc(path) {
            units
                .entry(steering_unit_of(path))
                .or_default()
                .push(path.clone());
        }
    }
    let mut open_tickets: BTreeSet<String> = BTreeSet::new();
    for (path, text) in &tree {
        if is_steering_ticket(path) && parse_local_ticket(path, text).is_open {
            open_tickets.insert(path.clone());
        }
    }
    let mut expired_files: Vec<String> = Vec::new();
    for (unit, files) in &units {
        let mine: Vec<&String> = files.iter().filter(|p| is_steering_ticket(p)).collect();
        let shut = !mine.is_empty() && mine.iter().all(|p| !open_tickets.contains(*p));
        let has_verdict = mine.is_empty() && tree.contains_key(&format!("{unit}/verdict.json"));
        if shut || has_verdict {
            expired_files.extend(files.iter().cloned());
        }
    }
    expired_files.sort();
    expired_files.dedup();

    let brief_path = root.join("docs/design-brief.md");
    let brief_opt = fs::read_to_string(&brief_path).ok();
    let mut held: BTreeSet<String> = brief_opt
        .as_deref()
        .map(|b| {
            markdown_section(b, "## In the owner's words")
                .lines()
                .map(|row| parse_answer_line(row).1)
                .filter(|body| !body.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let today = today_iso();
    let mut fresh_lines: Vec<String> = Vec::new();
    for text in expired_files.iter().filter_map(|p| tree.get(p)) {
        for line in markdown_section(text, "## Answers")
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
        {
            let (date, body) = parse_answer_line(line);
            if !body.is_empty() && held.insert(body.clone()) {
                let d = date.as_deref().unwrap_or(&today);
                fresh_lines.push(format!("- {d}: {body}"));
            }
        }
    }
    if !fresh_lines.is_empty() {
        let Some(updated) = brief_opt
            .as_deref()
            .and_then(|b| insert_owners_words(b, &fresh_lines))
        else {
            return (
                false,
                vec![String::from(
                    "expire: docs/design-brief.md has no `## In the owner's words` section, so nothing expired was deleted: add the heading, then run `documents.py expire` again",
                )],
            );
        };
        let _ = fs::write(&brief_path, updated);
    }
    let mut out = Vec::new();
    for path in &expired_files {
        let full = root.join(path);
        let _ = fs::remove_file(&full);
        prune_empty_parents(root, &full);
        out.push(format!("expire: deleted {path}"));
    }
    for line in &fresh_lines {
        out.push(format!("expire: carried {line} to docs/design-brief.md"));
    }
    if expired_files.is_empty() {
        out.push(String::from("expire: nothing has expired"));
    }
    (true, out)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginPinRecord {
    pub version: String,
    pub commit: String,
    pub tree: Option<String>,
}

#[must_use]
pub fn parse_plugin_pin(binding: &str) -> Option<PluginPinRecord> {
    for line in binding.lines() {
        if let Some(rest) = line.trim().strip_prefix("- Ratchet plugin:") {
            let words: Vec<&str> = rest.split_whitespace().collect();
            if words.len() >= 3 && words[1] == "at" && words[2].len() == 40 {
                let tree = if words.len() >= 5 && words[3] == "tree" && words[4].len() == 40 {
                    Some(words[4].to_owned())
                } else {
                    None
                };
                return Some(PluginPinRecord {
                    version: words[0].to_owned(),
                    commit: words[2].to_owned(),
                    tree,
                });
            }
        }
    }
    None
}

fn is_excluded_plugin_path(rel: &str, name: &str) -> bool {
    matches!(name, "__pycache__" | ".venv")
        || matches!(
            rel,
            ".git"
                | ".claude-plugin/commit"
                | ".in_use"
                | ".orphaned_at"
                | "package-lock.json"
                | "hooks.json"
                | "plugin.json"
                | "hooks/hooks.json"
                | "skills/init/templates/CLAUDE.md"
        )
}

fn git_object_sha1(kind: &[u8], body: &[u8]) -> [u8; 20] {
    let mut buf = Vec::with_capacity(kind.len() + 24 + body.len());
    buf.extend_from_slice(kind);
    buf.push(b' ');
    buf.extend_from_slice(body.len().to_string().as_bytes());
    buf.push(0);
    buf.extend_from_slice(body);
    sha1(&buf)
}

fn compute_dir_tree_sha1(dir: &Path, rel_prefix: &str) -> Option<[u8; 20]> {
    let mut entries: Vec<(Vec<u8>, &[u8], [u8; 20])> = Vec::new();
    let rd = fs::read_dir(dir).ok()?;
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let rel = format!("{rel_prefix}{name}");
        if is_excluded_plugin_path(&rel, &name) {
            continue;
        }
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).ok();
        if meta.as_ref().is_some_and(fs::Metadata::is_dir) {
            if let Some(sub) = compute_dir_tree_sha1(&path, &format!("{rel}/")) {
                let mut sort_name = name.into_bytes();
                sort_name.push(b'/');
                entries.push((sort_name, b"40000", sub));
            }
        } else if let Some(m) = meta.filter(fs::Metadata::is_file)
            && let Ok(data) = fs::read(&path)
        {
            #[cfg(unix)]
            let mode: &[u8] = {
                use std::os::unix::fs::PermissionsExt;
                if m.permissions().mode() & 0o111 != 0 {
                    b"100755"
                } else {
                    b"100644"
                }
            };
            #[cfg(not(unix))]
            let mode: &[u8] = b"100644";
            entries.push((name.into_bytes(), mode, git_object_sha1(b"blob", &data)));
        }
    }
    if entries.is_empty() {
        return None;
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let mut body = Vec::new();
    for (sort_name, mode, digest) in entries {
        let clean = sort_name.strip_suffix(b"/").unwrap_or(&sort_name);
        body.extend_from_slice(mode);
        body.push(b' ');
        body.extend_from_slice(clean);
        body.push(0);
        body.extend_from_slice(&digest);
    }
    Some(git_object_sha1(b"tree", &body))
}

#[must_use]
pub fn plugin_tree_id(plugin: &Path) -> Option<String> {
    if !plugin.is_dir() {
        return None;
    }
    let digest = compute_dir_tree_sha1(plugin, "").unwrap_or_else(|| git_object_sha1(b"tree", b""));
    Some(encode_hex(&digest))
}

fn parse_dotted_version(v: &str) -> Option<Vec<u64>> {
    let parts: Option<Vec<u64>> = v.split('.').map(|p| p.parse::<u64>().ok()).collect();
    parts.filter(|p| !p.is_empty())
}

#[must_use]
pub fn resolve_plugin_dir_from(
    root: &Path,
    env_plugin: Option<&str>,
    env_plugin_root: Option<&str>,
) -> Option<PathBuf> {
    if let Some(p) = env_plugin.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(p));
    }
    if let Some(p) = env_plugin_root.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(p));
    }
    let common = git_trimmed(root, &["rev-parse", "--git-common-dir"])?;
    let recorded = fs::read_to_string(root.join(common).join("ratchet-plugin")).ok()?;
    let trimmed = recorded.trim();
    (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
}

#[must_use]
pub fn resolve_plugin_dir(root: &Path) -> Option<PathBuf> {
    let env_plugin = std::env::var("RATCHET_PLUGIN").ok();
    let env_plugin_root = std::env::var("RATCHET_PLUGIN_ROOT").ok();
    resolve_plugin_dir_from(root, env_plugin.as_deref(), env_plugin_root.as_deref())
}

#[must_use]
pub fn plugin_commits(plugin: &Path) -> (Option<String>, Option<String>) {
    let file_commit = fs::read_to_string(plugin.join(".claude-plugin/commit"))
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| s.len() == 40);
    let git_commit = git_trimmed(plugin, &["rev-parse", "HEAD"]).filter(|s| s.len() == 40);
    (file_commit, git_commit)
}

#[must_use]
pub fn run_plugin_pin(root: &Path, plugin: &Path) -> (bool, Vec<String>) {
    if !plugin.exists() {
        return (
            false,
            vec![String::from(
                "plugin-pin: no plugin recorded for this repository: start an agent session here once, or set RATCHET_PLUGIN to the plugin's folder",
            )],
        );
    }
    let version = fs::read_to_string(plugin.join(".claude-plugin/plugin.json"))
        .ok()
        .and_then(|s| parse_json(&s).ok())
        .and_then(|v| {
            v.get("version")
                .and_then(JsonValue::as_str)
                .map(str::to_owned)
        });
    let (file_commit, git_commit) = plugin_commits(plugin);
    let commit = file_commit.clone().or_else(|| git_commit.clone());
    let used_label = match (&version, &commit) {
        (Some(v), Some(c)) => format!("{v} at {c}"),
        (Some(v), None) => v.clone(),
        (None, Some(c)) => format!("an unknown version at {c}"),
        (None, None) => String::from("an unknown version"),
    };
    let mut lines = vec![format!(
        "plugin-pin: using {used_label}, in {}",
        plugin.display()
    )];
    let binding = fs::read_to_string(root.join("docs/process/binding.md")).unwrap_or_default();
    let Some(pin) = parse_plugin_pin(&binding) else {
        lines.push(format!(
            "plugin-pin: docs/process/binding.md: no `- Ratchet plugin: <version> at <commit>` line, so nothing says which plugin the gates run at; this run uses {used_label}"
        ));
        return (false, lines);
    };
    let commit_matches = commit.is_none()
        || file_commit.as_deref() == Some(pin.commit.as_str())
        || git_commit.as_deref() == Some(pin.commit.as_str());
    if version.as_deref() == Some(pin.version.as_str()) && commit_matches {
        if let Some(ref pinned_tree) = pin.tree {
            let actual_tree = plugin_tree_id(plugin);
            if actual_tree.as_deref() != Some(pinned_tree.as_str()) {
                lines.push(format!(
                    "plugin-pin: the plugin at {} is tree {}, not the {pinned_tree} that docs/process/binding.md pins",
                    plugin.display(),
                    actual_tree.as_deref().unwrap_or("unreadable")
                ));
                return (false, lines);
            }
        }
        let short = if commit.is_some() {
            format!(" at {}", pin.commit.chars().take(12).collect::<String>())
        } else {
            String::new()
        };
        lines.push(format!(
            "plugin-pin: {}{short}, as docs/process/binding.md pins",
            pin.version
        ));
        return (true, lines);
    }
    let relation = match (
        version.as_deref().and_then(parse_dotted_version),
        parse_dotted_version(&pin.version),
    ) {
        (Some(u), Some(p)) if u > p => "newer than",
        (Some(u), Some(p)) if u < p => "older than",
        _ => "different from",
    };
    lines.push(format!(
        "plugin-pin: the plugin at {} is {used_label}, {relation} the {} at {} that docs/process/binding.md pins",
        plugin.display(),
        pin.version,
        pin.commit
    ));
    (false, lines)
}

#[must_use]
pub fn binding_bullet(binding: &str, section: &str, key: &str) -> Option<String> {
    let sec = markdown_section(binding, section);
    markdown_bullets(&sec).get(key).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    static REC_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let seq = REC_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "ratchet-pipe-rec-{label}-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    fn git_ok(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "T")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "T")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .output();
        assert!(out.is_ok_and(|o| o.status.success()));
    }

    #[test]
    fn quotes_checks_blocks_sentences_tables_and_errors() {
        let dir = temp_dir("quotes");
        assert!(fs::write(
            dir.join("AGENTS.md"),
            "# Rules\n\n> - [x] First sentence here. Second sentence here!\n\n| ColA | Col\\|B |\n| --- | --- |\n| Cell one | Cell two |\n\n1. Numbered item\n",
        ).is_ok());
        assert!(fs::create_dir_all(dir.join("guards")).is_ok());
        assert!(fs::write(dir.join("guards/manifest.toml"), "name = \"guard\"\n").is_ok());
        assert!(fs::create_dir_all(dir.join("docs/adr")).is_ok());
        assert!(fs::write(dir.join("docs/adr/0001-a.md"), "Decision text.\n").is_ok());
        let findings = dir.join("findings.json");
        assert!(fs::write(
            &findings,
            r#"{
              "findings": [
                {"severity":"blocker","title":"ok-sentence","breaks":{"record":"AGENTS.md","quote":"First sentence here."}},
                {"severity":"major","title":"ok-cell","breaks":{"record":"AGENTS.md","quote":"Cell one"}},
                {"severity":"major","title":"ok-toml","breaks":{"record":"guards/manifest.toml","quote":"name = \"guard\""}},
                {"severity":"major","title":"ok-adr","breaks":{"record":"docs/adr/","quote":"Decision text."}},
                {"severity":"minor","title":"skip-minor"},
                {"severity":"blocker","title":"no-breaks"},
                {"severity":"blocker","title":"bad-rec","breaks":{"record":"README.md","quote":"x"}},
                {"severity":"blocker","title":"absent","breaks":{"record":"GLOSSARY.md","quote":"x"}},
                {"severity":"blocker","title":"miss","breaks":{"record":"AGENTS.md","quote":"not there"}},
                {"severity":"blocker","title":"punct","breaks":{"record":"AGENTS.md","quote":"---"}},
                123
              ]
            }"#,
        ).is_ok());
        let verdict = run_quotes_file(&findings, &dir, &[String::from("ticket=AGENTS.md")]);
        assert!(verdict.is_ok_and(|v| {
            v.found.len() == 4 && v.not_found.len() == 6 && v.to_json_pretty().contains("\"found\"")
        }));
        assert!(run_quotes_file(&dir.join("missing.json"), &dir, &[]).is_err());
        assert!(fs::write(&findings, "not json").is_ok());
        assert!(run_quotes_file(&findings, &dir, &[]).is_err());
        assert!(fs::write(&findings, "{}").is_ok());
        assert!(run_quotes_file(&findings, &dir, &[]).is_err());
        assert!(fs::write(&findings, "42").is_ok());
        assert!(run_quotes_file(&findings, &dir, &[]).is_err());
        assert!(fs::write(&findings, "[]").is_ok());
        assert!(run_quotes_file(&findings, &dir, &[String::from("bad")]).is_err());
        assert!(run_quotes_file(&findings, &dir, &[String::from("=x")]).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn adr_renumber_moves_file_and_rewrites_citations() {
        let dir = temp_dir("adr");
        git_ok(&dir, &["init", "-q", "-b", "main"]);
        assert!(fs::create_dir_all(dir.join("docs/adr")).is_ok());
        assert!(
            fs::write(
                dir.join("docs/adr/0001-first.md"),
                "# ADR 0001\nsuperseded-by: 0001\n"
            )
            .is_ok()
        );
        assert!(fs::write(dir.join("README.md"), "See ADR-0001 and 0001-first.md\n").is_ok());
        git_ok(&dir, &["add", "."]);
        git_ok(&dir, &["commit", "-q", "-m", "init"]);

        assert!(run_adr_renumber(&dir, 1, 1, None, None).is_err());
        assert!(run_adr_renumber(&dir, 9, 2, None, None).is_err());
        let res = run_adr_renumber(&dir, 1, 2, None, None);
        assert!(res.is_ok_and(|r| {
            r.old_rel == "docs/adr/0001-first.md"
                && r.new_rel == "docs/adr/0002-first.md"
                && !r.updated.is_empty()
        }));
        assert!(dir.join("docs/adr/0002-first.md").is_file());
        let readme = fs::read_to_string(dir.join("README.md")).unwrap_or_default();
        assert!(readme.contains("ADR-0002"));
        assert!(readme.contains("0002-first.md"));

        assert!(fs::write(dir.join("docs/adr/0002-dup.md"), "# dup\n").is_ok());
        assert!(run_adr_renumber(&dir, 2, 3, None, None).is_err());
        assert!(run_adr_renumber(&dir, 2, 3, Some("docs/adr/nope.md"), None).is_err());
        assert!(run_adr_renumber(&dir, 2, 3, Some("docs/adr/0002-dup.md"), Some("HEAD")).is_ok());
        assert!(run_adr_renumber(&dir, 3, 2, None, None).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn drift_detects_hotspots_cochanges_crowding_and_decline() {
        let dir = temp_dir("drift");
        git_ok(&dir, &["init", "-q", "-b", "main"]);
        assert!(fs::create_dir_all(dir.join("src")).is_ok());
        assert!(fs::create_dir_all(dir.join("docs/process")).is_ok());
        assert!(
            fs::write(
                dir.join("docs/process/binding.md"),
                "## Limits\n- 100 lines per file\n",
            )
            .is_ok()
        );
        let big = "x = 1\n".repeat(95);
        for i in 0..5 {
            assert!(fs::write(dir.join(format!("src/f{i}.py")), &big).is_ok());
        }
        git_ok(&dir, &["add", "."]);
        git_ok(&dir, &["commit", "-q", "-m", "c0"]);
        for i in 1..=6 {
            assert!(fs::write(dir.join("src/f0.py"), format!("{big}# {i}\n")).is_ok());
            assert!(fs::write(dir.join("src/f1.py"), format!("{big}# {i}\n")).is_ok());
            git_ok(&dir, &["add", "."]);
            git_ok(&dir, &["commit", "-q", "-m", &format!("c{i}")]);
        }
        let rep = measure_drift(&dir, 15);
        assert!(rep.commits >= 5);
        assert_ne!(rep.hotspots.len(), 0);
        assert_ne!(rep.cochanges.len(), 0);
        assert!(rep.crowding.is_some());
        assert!(rep.proposal.is_some());
        assert!(rep.to_json_pretty().contains("\"hotspots\""));

        assert!(decline_drift(&dir).is_ok());
        assert!(decline_drift(&dir).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn documents_and_plugin_pin_operations() {
        let dir = temp_dir("docs");
        git_ok(&dir, &["init", "-q", "-b", "main"]);
        assert!(fs::create_dir_all(dir.join("docs/process")).is_ok());
        assert!(fs::create_dir_all(dir.join("docs/features/demo")).is_ok());
        assert!(fs::create_dir_all(dir.join("src")).is_ok());
        assert!(fs::write(
            dir.join("docs/process/binding.md"),
            "## Documents\n| Kind | Paths | Prune |\n| --- | --- | --- |\n| guides | `docs/guide.md` | `pass` keeping `## Keep` |\n",
        ).is_ok());
        assert!(fs::write(dir.join("src/app.py"), "def hello(): pass\n").is_ok());
        assert!(fs::write(
            dir.join("docs/guide.md"),
            "## Keep\nKept\n## Cut\nSee `src/app.py:hello`, `src/app.py:missing`, `src/nope.py`\n",
        ).is_ok());
        assert!(fs::write(dir.join("docs/features/demo/spec.md"), "# Spec\n").is_ok());
        assert!(fs::write(dir.join("docs/features/demo/verdict.json"), "{}\n").is_ok());
        git_ok(&dir, &["add", "."]);
        git_ok(&dir, &["commit", "-q", "-m", "init"]);
        assert!(fs::write(dir.join("src/app.py"), "def hello(): return 1\n").is_ok());
        git_ok(&dir, &["add", "."]);
        git_ok(&dir, &["commit", "-q", "-m", "change app"]);

        let cited = documents_cited(&dir, &[String::from("docs/guide.md")]);
        assert_eq!(cited.len(), 2);
        let prunable = documents_prunable_line(&dir);
        assert!(prunable.contains("guides"));
        let stale = documents_stale(&dir);
        assert_eq!(stale.len(), 1);
        assert!(documents_passed(&dir).is_ok());
        let (ok, lines) = documents_expire(&dir);
        assert!(ok);
        assert!(lines[0].contains("deleted"));
        let (_, lines2) = documents_expire(&dir);
        assert!(lines2[0].contains("nothing has expired"));

        let plug = dir.join("plugin");
        assert!(!run_plugin_pin(&dir, &plug).0);
        assert!(fs::create_dir_all(plug.join(".claude-plugin")).is_ok());
        assert!(
            fs::write(
                plug.join(".claude-plugin/plugin.json"),
                "{\"version\":\"1.0.0\"}\n"
            )
            .is_ok()
        );
        let sha = "a".repeat(40);
        assert!(fs::write(plug.join(".claude-plugin/commit"), format!("{sha}\n")).is_ok());
        assert!(fs::write(plug.join("README.md"), "hi\n").is_ok());
        assert!(!run_plugin_pin(&dir, &plug).0);

        let tree = plugin_tree_id(&plug).unwrap_or_default();
        assert!(
            fs::write(
                dir.join("docs/process/binding.md"),
                format!("- Ratchet plugin: 1.0.0 at {sha} tree {tree}\n"),
            )
            .is_ok()
        );
        assert!(run_plugin_pin(&dir, &plug).0);

        assert!(
            fs::write(
                dir.join("docs/process/binding.md"),
                format!("- Ratchet plugin: 1.0.0 at {sha} tree {}\n", "b".repeat(40)),
            )
            .is_ok()
        );
        assert!(!run_plugin_pin(&dir, &plug).0);

        assert!(
            fs::write(
                dir.join("docs/process/binding.md"),
                format!("- Ratchet plugin: 0.9.0 at {sha}\n"),
            )
            .is_ok()
        );
        assert!(
            run_plugin_pin(&dir, &plug)
                .1
                .iter()
                .any(|l| l.contains("newer"))
        );

        assert!(
            fs::write(
                dir.join("docs/process/binding.md"),
                format!("- Ratchet plugin: 2.0.0 at {sha}\n"),
            )
            .is_ok()
        );
        assert!(
            run_plugin_pin(&dir, &plug)
                .1
                .iter()
                .any(|l| l.contains("older"))
        );
        assert_eq!(
            binding_bullet("## Sec\n- Key: Val\n", "## Sec", "Key").as_deref(),
            Some("Val")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn records_edge_branches_covered() {
        let dir = temp_dir("rec_edges");
        // Quote helpers: heading without space, list without space, numbered item, short para, dir/non-utf8
        assert_eq!(strip_heading("#nospace"), None);
        assert_eq!(strip_list_item("-nospace"), None);
        assert_eq!(strip_list_item("1. numbered item"), Some("numbered item"));
        assert_eq!(strip_list_item("2) paren item"), Some("paren item"));
        assert!(!document_holds_quote(
            &QuoteDocument {
                text: String::from("#\nShort."),
                markdown: true,
            },
            "much longer quote than the paragraph holds"
        ));
        let mut docs = Vec::new();
        collect_docs_in_dir(&dir.join("missing_dir"), &mut docs);
        let sub = dir.join("docs/adr/nested");
        let _ = fs::create_dir_all(&sub);
        let _ = fs::write(sub.join("0005-a.md"), "Nested ADR text.\n");
        let _ = fs::write(sub.join("bad.bin"), [0xff, 0xfe]);
        assert!(load_record_files(&dir, "docs/adr").is_some_and(|d| d.len() == 1));
        assert!(load_record_files(&dir, "docs/adr/nested/bad.bin").is_some_and(|d| d.is_empty()));
        assert_eq!(
            resolve_quote_record_path("docs/features/x/spec.md"),
            Some("docs/features/x/spec.md")
        );
        assert_eq!(
            resolve_quote_record_path("binding"),
            Some("docs/process/binding.md")
        );
        assert_eq!(
            resolve_quote_record_path("docs/adr/0001-demo.md"),
            Some("docs/adr/0001-demo.md")
        );
        let mut given = BTreeMap::new();
        given.insert(
            String::from("custom"),
            Some(vec![QuoteDocument {
                text: String::from("Given rule holds."),
                markdown: true,
            }]),
        );
        let fv = parse_json(
            r#"[{"severity":"blocker","breaks":{"record":"custom","quote":"Given rule holds."}}]"#,
        );
        assert!(fv.is_ok_and(|v| {
            let arr = v.as_array().unwrap_or(&[]);
            check_quotes(arr, &dir, &given).found.len() == 1
        }));

        // adr_renumber: absolute file path, non-boundary match, binary & invalid UTF-8 files
        let adr_repo = dir.join("adr_e");
        let _ = fs::create_dir_all(adr_repo.join("docs/adr"));
        git_ok(&adr_repo, &["init", "-q", "-b", "main"]);
        let adr_file = adr_repo.join("docs/adr/0004-item.md");
        let _ = fs::write(&adr_file, "# ADR 0004\nXADR 0004Y stays\n");
        let _ = fs::write(adr_repo.join("bin.dat"), [0u8, 1, 2]);
        let _ = fs::write(adr_repo.join("bad.txt"), [0xffu8, 0xfe]);
        git_ok(&adr_repo, &["add", "."]);
        git_ok(&adr_repo, &["commit", "-q", "-m", "init"]);
        let abs_str = adr_file.to_string_lossy().into_owned();
        assert!(run_adr_renumber(&adr_repo, 4, 5, Some(&abs_str), None).is_ok());

        // drift: ignored prefix, multiple cochanges sorted, declined scores with > and <=, low crowding
        assert!(!is_drift_product_path("docs/guide.md"));
        let drift_repo = dir.join("drift_e");
        let _ = fs::create_dir_all(drift_repo.join("src"));
        let _ = fs::create_dir_all(drift_repo.join("docs/process"));
        let _ = fs::create_dir_all(drift_repo.join(".ratchet"));
        git_ok(&drift_repo, &["init", "-q", "-b", "main"]);
        let _ = fs::write(
            drift_repo.join("docs/process/binding.md"),
            "## Limits\n- 100 lines per file\n",
        );
        let _ = fs::write(drift_repo.join("src/a.py"), "x = 1\n");
        git_ok(&drift_repo, &["add", "."]);
        git_ok(&drift_repo, &["commit", "-q", "-m", "c0"]);
        assert!(compute_drift_crowding(&drift_repo).is_none());
        for i in 1..=5 {
            let _ = fs::write(drift_repo.join(format!("src/f{i}.py")), "x = 1\n");
        }
        let _ = fs::write(
            drift_repo.join(".ratchet/events.tsv"),
            "ts\tkind\tref\tmsg\n1\tdrift\thotspot:src/f1.py=2\ts\n2\tdrift\thotspot:src/f1.py=1\ts\nbad_line\n",
        );
        git_ok(&drift_repo, &["add", "."]);
        git_ok(&drift_repo, &["commit", "-q", "-m", "c1"]);
        assert!(compute_drift_crowding(&drift_repo).is_none());
        for i in 2..=7 {
            let _ = fs::write(drift_repo.join("src/f1.py"), format!("x = {i}\n"));
            let _ = fs::write(drift_repo.join("src/f2.py"), format!("x = {i}\n"));
            let _ = fs::write(drift_repo.join("src/f3.py"), format!("x = {i}\n"));
            git_ok(&drift_repo, &["add", "."]);
            git_ok(&drift_repo, &["commit", "-q", "-m", &format!("c{i}")]);
        }
        let dr = measure_drift(&drift_repo, 15);
        assert!(dr.cochanges.len() >= 2);
        // Decline while events.tsv already exists (hits !log.is_file() == false)
        assert!(decline_drift(&drift_repo).is_ok());
        // Trigger events.tsv write error in decline_drift after adding a worsening commit
        let _ = fs::write(drift_repo.join("src/f1.py"), "x = 999\n");
        git_ok(&drift_repo, &["add", "."]);
        git_ok(&drift_repo, &["commit", "-q", "-m", "c_worsen"]);
        let _ = fs::remove_file(drift_repo.join(".ratchet/events.tsv"));
        let _ = fs::create_dir_all(drift_repo.join(".ratchet/events.tsv"));
        assert!(decline_drift(&drift_repo).is_err());

        // documents: placeholder row, empty-paths row, never prune, no keeping, non-Kind table, plain path citation, stale uncommitted file, passed non-git & write error
        let docs_repo = dir.join("docs_e");
        let _ = fs::create_dir_all(docs_repo.join("docs/process"));
        let _ = fs::create_dir_all(docs_repo.join("docs/concepts"));
        let _ = fs::create_dir_all(docs_repo.join("src"));
        git_ok(&docs_repo, &["init", "-q", "-b", "main"]);
        let _ = fs::write(
            docs_repo.join("docs/process/binding.md"),
            "## Documents\n\n| Kind | Paths | Prune |\n| --- | --- | --- |\n| <skip> | `x` | `pass` |\n| nopath | none | `pass` |\n| fixed | `docs/fixed.md` | `never` |\n| loose | `docs/concepts/*.md` | `pass` |\n\n| Other | A | B |\n| --- | --- | --- |\n| x | y | z |\n",
        );
        let _ = fs::write(docs_repo.join("src/ok.py"), "x = 1\n");
        let _ = fs::write(
            docs_repo.join("docs/concepts/uncommitted.md"),
            "# New\nSee `src/ok.py` and `plainword`.\n",
        );
        git_ok(
            &docs_repo,
            &["add", "docs/concepts/uncommitted.md", "src/ok.py"],
        );
        assert_eq!(
            documents_cited(&docs_repo, &[String::from("docs/concepts/uncommitted.md")]).len(),
            0
        );
        assert_eq!(documents_stale(&docs_repo).len(), 0);
        let nongit = dir.join("nongit");
        let _ = fs::create_dir_all(&nongit);
        assert!(documents_passed(&nongit).is_err());
        assert_ne!(load_doc_kinds(&nongit).len(), 0);
        assert!(documents_expire(&nongit).0);
        git_ok(&docs_repo, &["commit", "-q", "-m", "init"]);
        let _ = fs::create_dir_all(docs_repo.join(".ratchet/prune-pass"));
        assert!(documents_passed(&docs_repo).is_err());

        // plugin_pin: non-dir, empty dir, subdir + exec file + symlink, partial version/commit, no-tree pin, non-dotted version
        assert!(plugin_tree_id(&dir.join("missing_plug")).is_none());
        let empty_plug = dir.join("empty_plug");
        let _ = fs::create_dir_all(&empty_plug);
        assert!(plugin_tree_id(&empty_plug).is_some());
        let rich_plug = dir.join("rich_plug");
        let _ = fs::create_dir_all(rich_plug.join("sub"));
        let _ = fs::create_dir_all(rich_plug.join(".claude-plugin"));
        let exec_f = rich_plug.join("sub/run.sh");
        let _ = fs::write(&exec_f, "#!/bin/sh\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&exec_f, fs::Permissions::from_mode(0o755));
            let _ = std::os::unix::fs::symlink("run.sh", rich_plug.join("sub/link.sh"));
        }
        assert!(plugin_tree_id(&rich_plug).is_some());
        assert_eq!(parse_plugin_pin("- Ratchet plugin: 1.0.0 at short\n"), None);
        let _ = fs::write(
            rich_plug.join(".claude-plugin/plugin.json"),
            "{\"version\":\"1.0.0\"}\n",
        );
        let pin_root = dir.join("pin_root");
        let _ = fs::create_dir_all(pin_root.join("docs/process"));
        let sha = "a".repeat(40);
        let _ = fs::write(
            pin_root.join("docs/process/binding.md"),
            format!("- Ratchet plugin: 1.0.0 at {sha}\n"),
        );
        // Version present, commit absent -> (Some(v), None)
        assert!(run_plugin_pin(&pin_root, &rich_plug).0);
        let _ = fs::write(rich_plug.join(".claude-plugin/commit"), format!("{sha}\n"));
        assert!(run_plugin_pin(&pin_root, &rich_plug).0);
        let _ = fs::write(
            rich_plug.join(".claude-plugin/plugin.json"),
            "{\"version\":\"v-alpha\"}\n",
        );
        assert!(
            run_plugin_pin(&pin_root, &rich_plug)
                .1
                .iter()
                .any(|l| l.contains("different from"))
        );
        let _ = fs::remove_file(rich_plug.join(".claude-plugin/plugin.json"));
        assert!(!run_plugin_pin(&pin_root, &rich_plug).0);
        let _ = fs::remove_file(rich_plug.join(".claude-plugin/commit"));
        assert!(!run_plugin_pin(&pin_root, &rich_plug).0);

        // resolve_plugin_dir_from and git HEAD vs .claude-plugin/commit matching
        assert_eq!(
            resolve_plugin_dir_from(&pin_root, Some("/p1"), Some("/p2")),
            Some(PathBuf::from("/p1"))
        );
        assert_eq!(
            resolve_plugin_dir_from(&pin_root, Some(" "), Some("/p2")),
            Some(PathBuf::from("/p2"))
        );
        assert_eq!(resolve_plugin_dir_from(&pin_root, None, None), None);
        let git_plug = dir.join("git_plug");
        let _ = fs::create_dir_all(git_plug.join(".claude-plugin"));
        git_ok(&git_plug, &["init", "-q", "-b", "main"]);
        git_ok(&git_plug, &["config", "user.email", "t@t"]);
        git_ok(&git_plug, &["config", "user.name", "t"]);
        let _ = fs::write(
            git_plug.join(".claude-plugin/plugin.json"),
            "{\"version\":\"1.0.0\"}\n",
        );
        let _ = fs::write(git_plug.join(".claude-plugin/commit"), format!("{sha}\n"));
        git_ok(&git_plug, &["add", "."]);
        git_ok(&git_plug, &["commit", "-q", "-m", "seed"]);
        let head_sha = git_trimmed(&git_plug, &["rev-parse", "HEAD"]).unwrap_or_default();
        let _ = fs::write(
            pin_root.join("docs/process/binding.md"),
            format!("- Ratchet plugin: 1.0.0 at {head_sha}\n"),
        );
        // Matches git HEAD even when .claude-plugin/commit holds a different 40-hex SHA
        assert!(run_plugin_pin(&pin_root, &git_plug).0);
        // Git common-dir ratchet-plugin lookup
        let _ = fs::write(
            git_plug.join(".git/ratchet-plugin"),
            format!("{}\n", git_plug.display()),
        );
        assert_eq!(
            resolve_plugin_dir_from(&git_plug, None, None),
            Some(git_plug.clone())
        );
        let _ = resolve_plugin_dir(&git_plug);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn documents_cited_links_whole_word_and_expire_scratch_answers() {
        let dir = temp_dir("docs-parity");
        git_ok(&dir, &["init", "-q", "-b", "main"]);
        let _ = fs::create_dir_all(dir.join("src"));
        let _ = fs::create_dir_all(dir.join("docs"));
        let _ = fs::create_dir_all(dir.join(".scratch/done/issues"));
        let _ = fs::create_dir_all(dir.join(".scratch/open/issues"));
        let _ = fs::write(
            dir.join("src/math.py"),
            "def addition_helper():\n    return 1\n",
        );
        let _ = fs::write(
            dir.join("docs/guide.md"),
            concat!(
                "# Guide\n",
                "See `src/math.py:add`, `src/math.py:addition_helper`, ",
                "[missing](docs/nope.md), [url](https://example.com), ",
                "[up](../../outside.md), [ok](../src/math.py#top), ",
                "[empty](#frag), [blank](), [unclosed\n](x.md).\n",
            ),
        );
        let _ = fs::write(
            dir.join(".scratch/done/spec.md"),
            "# Done Spec\n\n## Answers\n\n- 2026-02-01: keep option B\n- undated answer\n",
        );
        let _ = fs::write(
            dir.join(".scratch/done/issues/01-done.md"),
            "# Done\n\n**Status:** `closed`\n",
        );
        let _ = fs::write(dir.join(".scratch/open/spec.md"), "# Open Spec\n");
        let _ = fs::write(
            dir.join(".scratch/open/issues/01-open.md"),
            "# Open\n\n**Status:** `ready-for-agent`\n",
        );
        git_ok(&dir, &["add", "."]);
        git_ok(&dir, &["commit", "-q", "-m", "init"]);

        assert!(!holds_whole_word("addition_helper", ""));
        assert!(!holds_whole_word("addition_helper", "add"));
        assert!(holds_whole_word("def add():", "add"));
        assert_eq!(posix_normpath("", "a/./b/../c"), "a/c");
        assert_eq!(posix_normpath("a", "../../c"), "../c");
        assert_eq!(
            parse_answer_line("- not-a-date: plain body"),
            (None, String::from("not-a-date: plain body"))
        );
        prune_empty_parents(&dir, &dir.join("top.md"));

        let cited = documents_cited(&dir, &[String::from("docs/guide.md")]);
        assert!(cited.iter().any(|l| l.contains("does not hold `add`")));
        assert!(cited.iter().any(|l| l.contains("docs/docs/nope.md")));
        assert!(!cited.iter().any(|l| l.contains("addition_helper")));

        let (ok_no_brief, lines_nb) = documents_expire(&dir);
        assert!(!ok_no_brief);
        assert!(lines_nb[0].contains("In the owner's words"));
        assert!(dir.join(".scratch/done/spec.md").is_file());

        let _ = fs::write(dir.join("docs/design-brief.md"), "# Brief\n\nNo section.\n");
        let (ok_no_heading, heading_msgs) = documents_expire(&dir);
        assert!(!ok_no_heading);
        assert!(heading_msgs[0].contains("In the owner's words"));
        assert!(dir.join(".scratch/done/spec.md").is_file());

        // With empty ## In the owner's words followed by another heading -> carries answers and deletes expired .scratch/done
        let _ = fs::write(
            dir.join("docs/design-brief.md"),
            "# Brief\n\n## In the owner's words\n## Next\n\nTail.\n",
        );
        let (ok_exp, lines_exp) = documents_expire(&dir);
        assert!(ok_exp, "{lines_exp:?}");
        assert!(!dir.join(".scratch/done/spec.md").exists());
        assert!(dir.join(".scratch/open/spec.md").exists());
        let brief = fs::read_to_string(dir.join("docs/design-brief.md")).unwrap_or_default();
        assert!(brief.contains("keep option B"));
        assert!(brief.contains("undated answer"));
        assert!(lines_exp.iter().any(|l| l.contains("carried")));

        // Second expire with non-empty ## In the owner's words and duplicate + fresh answers
        let _ = fs::create_dir_all(dir.join(".scratch/done2/issues"));
        let _ = fs::write(
            dir.join(".scratch/done2/spec.md"),
            "# Done2\n\n## Answers\n\n- 2026-02-01: keep option B\n- 2026-02-02: fresh C\n",
        );
        let _ = fs::write(
            dir.join(".scratch/done2/issues/01-d2.md"),
            "# D2\n\n**Status:** `closed`\n",
        );
        git_ok(&dir, &["add", ".scratch/done2"]);
        git_ok(&dir, &["commit", "-q", "-m", "add done2"]);
        let (ok_exp2, _) = documents_expire(&dir);
        assert!(ok_exp2);
        let brief2 = fs::read_to_string(dir.join("docs/design-brief.md")).unwrap_or_default();
        assert!(brief2.contains("fresh C"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn documents_helper_edge_cases() {
        assert!(!holds_whole_word("foo_add", "add"));
        assert_eq!(posix_normpath("a", "/b/c"), "b/c");
        assert_eq!(
            parse_answer_line("- short: plain body"),
            (None, String::from("short: plain body"))
        );
        assert_eq!(
            insert_owners_words(
                "# Brief\n\nNo section.\n",
                &[String::from("- 2026-02-01: x")]
            ),
            None
        );
        assert!(
            insert_owners_words(
                "# Brief\n\n## In the owner's words\n",
                &[String::from("- 2026-02-01: tail")]
            )
            .is_some_and(|s| s.contains("- 2026-02-01: tail"))
        );
        assert_eq!(
            extract_citations("[a](a.md) [a](a.md) [s](a b) [e](x [eof", "docs/p.md"),
            vec![(String::from("docs/a.md"), None)]
        );
        prune_empty_parents(Path::new("/tmp"), Path::new(""));
    }
}
