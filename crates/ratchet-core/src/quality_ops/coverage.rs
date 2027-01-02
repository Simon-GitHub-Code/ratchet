#[allow(clippy::wildcard_imports)]
use super::*;
use crate::json::JsonValue;
use crate::toml::{TomlValue, parse_toml};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq)]
pub struct CoverageGroup {
    pub key: String,
    pub paths: Vec<String>,
    pub absolute: bool,
    pub line: Option<f64>,
    pub branch: Option<f64>,
}

#[derive(Debug, Clone, Default)]
pub struct FileTally {
    pub lines: usize,
    pub lines_hit: usize,
    pub branches: usize,
    pub branches_hit: usize,
    pub files: Vec<String>,
    pub(super) line_hits: BTreeMap<String, bool>,
    pub(super) branch_hits: BTreeMap<String, BTreeMap<String, bool>>,
    pub(super) branch_counts: BTreeMap<String, (usize, usize)>,
}

impl FileTally {
    #[must_use]
    pub fn measured(&self) -> bool {
        !self.files.is_empty() || self.lines > 0 || self.branches > 0
    }

    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn rate(&self, kind: &str) -> f64 {
        let (total, hit) = if kind == "line" {
            (self.lines, self.lines_hit)
        } else {
            (self.branches, self.branches_hit)
        };
        if total == 0 {
            100.0
        } else {
            round_one_decimal((hit as f64 / total as f64) * 100.0)
        }
    }

    pub fn record_line(&mut self, number: &str, hit: bool) {
        let e = self.line_hits.entry(number.to_owned()).or_insert(false);
        *e = *e || hit;
    }

    pub fn record_branch(&mut self, line: &str, branch_id: &str, hit: bool) {
        let e = self
            .branch_hits
            .entry(line.to_owned())
            .or_default()
            .entry(branch_id.to_owned())
            .or_insert(false);
        *e = *e || hit;
    }

    pub fn record_branch_counts(&mut self, line: &str, hit: usize, total: usize) {
        let e = self.branch_counts.entry(line.to_owned()).or_insert((0, 0));
        e.0 = e.0.max(hit);
        e.1 = e.1.max(total);
    }

    pub fn sync(&mut self) {
        self.lines = self.line_hits.len();
        self.lines_hit = self.line_hits.values().filter(|&&v| v).count();
        let all: BTreeSet<&String> = self
            .branch_hits
            .keys()
            .chain(self.branch_counts.keys())
            .collect();
        let (mut branches, mut branches_hit) = (0, 0);
        for line in all {
            let (nh, nt) = self
                .branch_hits
                .get(line)
                .map_or((0, 0), |m| (m.values().filter(|&&v| v).count(), m.len()));
            let (ch, ct) = self.branch_counts.get(line).copied().unwrap_or((0, 0));
            branches_hit += nh.max(ch);
            branches += nt.max(ct);
        }
        self.branches = branches;
        self.branches_hit = branches_hit;
    }
}

#[derive(Debug, Clone)]
pub struct CoverageOptions {
    pub reports: Vec<PathBuf>,
    pub write_back: bool,
    pub check_unrecorded: bool,
    pub only: Vec<String>,
    pub ignore: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct CoverageGroupSummary {
    pub key: String,
    pub measured: bool,
    pub line_rate: f64,
    pub branch_rate: f64,
    pub files: usize,
}

#[derive(Debug, Clone)]
pub struct CoverageReport {
    pub ok: bool,
    pub summaries: Vec<CoverageGroupSummary>,
    pub problems: Vec<String>,
}

impl CoverageReport {
    fn fail(problems: Vec<String>) -> Self {
        Self {
            ok: false,
            summaries: Vec::new(),
            problems,
        }
    }

    #[must_use]
    pub fn format_text(&self) -> String {
        let mut out = String::new();
        for s in &self.summaries {
            if s.measured {
                let _ = writeln!(
                    out,
                    "{}: {}% lines, {}% branches",
                    s.key,
                    format_rate(s.line_rate),
                    format_rate(s.branch_rate)
                );
            } else {
                let _ = writeln!(
                    out,
                    "{}: not measured; no file in the report falls in it",
                    s.key
                );
            }
        }
        if self.problems.is_empty() {
            let _ = writeln!(out, "coverage: green");
        } else {
            for p in &self.problems {
                let _ = writeln!(out, "coverage: red: {p}");
            }
        }
        out
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        let groups = self
            .summaries
            .iter()
            .map(|s| {
                JsonValue::Object(vec![
                    (String::from("key"), JsonValue::Str(s.key.clone())),
                    (String::from("measured"), JsonValue::Bool(s.measured)),
                    (String::from("line_rate"), json_f64(s.line_rate)),
                    (String::from("branch_rate"), json_f64(s.branch_rate)),
                    (String::from("files"), JsonValue::U64(s.files as u64)),
                ])
            })
            .collect();
        JsonValue::Object(vec![
            (String::from("ok"), JsonValue::Bool(self.ok)),
            (String::from("groups"), JsonValue::Array(groups)),
            (String::from("problems"), json_strings(&self.problems)),
        ])
        .to_json()
    }
}

pub(super) fn parse_condition_coverage(raw: &str) -> Option<(usize, usize)> {
    let open = raw.find('(')?;
    let close = raw[open + 1..].find(')')?;
    let (h, t) = raw[open + 1..open + 1 + close].split_once('/')?;
    Some((h.trim().parse().ok()?, t.trim().parse().ok()?))
}

pub(super) fn relative_coverage_path(filename: &str, sources: &[String], root: &Path) -> String {
    let resolved_root = canon_or_keep(root);
    let mut fallback = None;
    for source in sources
        .iter()
        .map(String::as_str)
        .chain(std::iter::once(""))
    {
        let candidate = if source.is_empty() {
            PathBuf::from(filename)
        } else {
            Path::new(source).join(filename)
        };
        if candidate.is_absolute() {
            let resolved =
                fs::canonicalize(&candidate).unwrap_or_else(|_| lexical_normalize(&candidate));
            if let Ok(rel) = resolved.strip_prefix(&resolved_root) {
                let posix = path_to_posix(rel);
                if root.join(&posix).is_file() {
                    return posix;
                }
                fallback.get_or_insert(posix);
            }
        } else if root.join(&candidate).is_file() {
            return path_to_posix(&candidate);
        }
    }
    fallback.unwrap_or_else(|| filename.replace('\\', "/"))
}

#[allow(clippy::missing_errors_doc)]
pub fn parse_cobertura_xml(
    xml_text: &str,
    root: &Path,
    tallies: &mut BTreeMap<String, FileTally>,
) -> Result<usize, String> {
    let events = parse_xml_events(xml_text)?;
    let mut sources = Vec::new();
    let mut in_source = false;
    let mut source_buf = String::new();
    for ev in &events {
        match ev {
            XmlEvent::Start { name, .. } if name == "source" => {
                in_source = true;
                source_buf.clear();
            }
            XmlEvent::Text(t) if in_source => source_buf.push_str(t),
            XmlEvent::End(name) if name == "source" => {
                in_source = false;
                if !source_buf.trim().is_empty() {
                    sources.push(source_buf.trim().to_owned());
                }
            }
            _ => {}
        }
    }
    let mut current: Option<String> = None;
    let mut in_lines = false;
    let mut idx = 0usize;
    let mut seen = BTreeSet::new();
    for ev in &events {
        match (ev, in_lines, current.as_deref()) {
            (XmlEvent::Start { name, attrs }, _, _) if name == "class" => {
                let fname = attrs.get("filename").map_or("", String::as_str);
                let path = relative_coverage_path(fname, &sources, root);
                let tally = tallies.entry(path.clone()).or_default();
                tally.files = vec![path.clone()];
                seen.insert(path.clone());
                current = Some(path);
                idx = 0;
            }
            (XmlEvent::End(name), _, _) if name == "class" => {
                current = None;
                in_lines = false;
            }
            (XmlEvent::Start { name, .. }, _, Some(_)) if name == "lines" => in_lines = true,
            (XmlEvent::End(name), _, _) if name == "lines" => in_lines = false,
            (XmlEvent::Start { name, attrs }, true, Some(path)) if name == "line" => {
                let tally = tallies.entry(path.to_owned()).or_default();
                let num = attrs
                    .get("number")
                    .filter(|s| !s.is_empty())
                    .cloned()
                    .unwrap_or_else(|| format!("#{idx}"));
                idx += 1;
                let hits = attrs
                    .get("hits")
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(0);
                tally.record_line(&num, hits > 0);
                if let Some(cond) = attrs.get("condition-coverage")
                    && let Some((h, t)) = parse_condition_coverage(cond)
                {
                    tally.record_branch_counts(&num, h, t);
                }
            }
            _ => {}
        }
    }
    for path in &seen {
        let _ = tallies.get_mut(path).map(FileTally::sync);
    }
    Ok(seen.len())
}

#[allow(clippy::missing_errors_doc)]
pub fn parse_lcov(
    text: &str,
    root: &Path,
    tallies: &mut BTreeMap<String, FileTally>,
) -> Result<usize, String> {
    let mut seen = BTreeSet::new();
    let mut current: Option<String> = None;
    for raw in text.lines() {
        let trimmed = raw.trim();
        let Some((kind, value)) = trimmed.split_once(':') else {
            if trimmed == "end_of_record" {
                current = None;
            }
            continue;
        };
        match kind {
            "SF" => {
                let path = relative_coverage_path(value.trim(), &[], root);
                let tally = tallies.entry(path.clone()).or_default();
                tally.files = vec![path.clone()];
                seen.insert(path.clone());
                current = Some(path);
            }
            "DA" => {
                if let Some(ref path) = current
                    && let Some(tally) = tallies.get_mut(path)
                    && let Some((line_no, rest)) = value.split_once(',')
                {
                    let hits_str = rest.split(',').next().unwrap_or("0").trim();
                    let hits = hits_str
                        .parse::<i64>()
                        .map_err(|_| format!("invalid LCOV DA record: {trimmed}"))?;
                    tally.record_line(line_no.trim(), hits > 0);
                }
            }
            "BRDA" => {
                if let Some(ref path) = current
                    && let Some(tally) = tallies.get_mut(path)
                    && let Some((where_part, taken)) = value.rsplit_once(',')
                {
                    let line_no = where_part.split(',').next().unwrap_or("");
                    let t = taken.trim();
                    tally.record_branch(line_no.trim(), where_part.trim(), t != "-" && t != "0");
                }
            }
            _ => {}
        }
    }
    for path in &seen {
        let _ = tallies.get_mut(path).map(FileTally::sync);
    }
    Ok(seen.len())
}

#[must_use]
pub fn load_coverage_groups(thresholds: &BTreeMap<String, TomlValue>) -> Vec<CoverageGroup> {
    let mut found = Vec::new();
    for (lang, tables) in thresholds {
        if lang == "ceilings" {
            continue;
        }
        let Some(cov) = tables
            .as_table()
            .and_then(|t| t.get("coverage"))
            .and_then(TomlValue::as_table)
        else {
            continue;
        };
        for (name, val) in cov {
            let Some(tbl) = val.as_table() else { continue };
            found.push(CoverageGroup {
                key: format!("{lang}.coverage.{name}"),
                paths: tbl
                    .get("paths")
                    .and_then(TomlValue::as_string_list)
                    .unwrap_or_default(),
                absolute: tbl
                    .get("absolute")
                    .and_then(TomlValue::as_bool)
                    .unwrap_or(false),
                line: tbl.get("line").and_then(TomlValue::as_f64),
                branch: tbl.get("branch").and_then(TomlValue::as_f64),
            });
        }
    }
    found
}

pub(super) fn raise_group_threshold_in_text(
    text: &str,
    group: &CoverageGroup,
    tally: &FileTally,
) -> String {
    if !tally.measured() || group.absolute {
        return text.to_owned();
    }
    let header = format!("[{}]", group.key);
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let Some(header_idx) = lines.iter().position(|l| l.trim() == header) else {
        return text.to_owned();
    };
    let mut end_idx = header_idx + 1;
    while end_idx < lines.len() && !lines[end_idx].trim_start().starts_with('[') {
        end_idx += 1;
    }
    for (kind, recorded) in [("line", group.line), ("branch", group.branch)] {
        let rate = tally.rate(kind);
        if recorded.is_some_and(|prev| rate <= prev) {
            continue;
        }
        let formatted = format!("{kind} = {}", format_rate(rate));
        let prefix = format!("{kind} =");
        if let Some(pos) =
            (header_idx + 1..end_idx).find(|&idx| lines[idx].trim_start().starts_with(&prefix))
        {
            lines[pos] = formatted;
        } else {
            let mut insert_at = end_idx;
            while insert_at > header_idx + 1 && lines[insert_at - 1].trim().is_empty() {
                insert_at -= 1;
            }
            lines.insert(insert_at, formatted);
            end_idx += 1;
        }
    }
    format!("{}\n", lines.join("\n"))
}

pub(super) fn strip_c_comments(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let mut quote = None;
    while i < bytes.len() {
        if let Some(q) = quote {
            if bytes[i] == b'\\'
                && let Some(escaped) = text[i + 1..].chars().next()
            {
                out.push('\\');
                out.push(escaped);
                i += 1 + escaped.len_utf8();
                continue;
            }
            if bytes[i] == q {
                quote = None;
            }
        } else if matches!(bytes[i], b'"' | b'\'' | b'`') {
            quote = Some(bytes[i]);
        } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                out.push(' ');
                i += 1;
            }
            continue;
        } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            out.push_str("  ");
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                out.push(if bytes[i] == b'\n' { '\n' } else { ' ' });
                i += 1;
            }
            if i + 1 < bytes.len() {
                out.push_str("  ");
                i += 2;
            } else {
                out.push(' ');
                i += 1;
            }
            continue;
        }
        for ch in text[i..].chars().take(1) {
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

pub(super) fn has_executable_code(path: &str, text: &str) -> bool {
    if has_ext_ci(path, "rs") {
        return text.contains("fn ") || text.contains("#[derive(");
    }
    if has_ext_ci(path, "py") {
        return text.lines().map(str::trim).any(|t| {
            !t.is_empty()
                && !t.starts_with('#')
                && !t.starts_with("import ")
                && !t.starts_with("from ")
                && t != "pass"
        });
    }
    if has_ext_ci(path, "go") {
        return strip_c_comments(text)
            .lines()
            .map(str::trim)
            .any(|t| !t.is_empty() && !t.starts_with("package "));
    }
    if TS_JS_SUFFIXES.iter().any(|s| path.ends_with(s)) {
        return strip_c_comments(text).lines().map(str::trim).any(|t| {
            !t.is_empty()
                && !t.starts_with("export interface ")
                && !t.starts_with("interface ")
                && !t.starts_with("export type ")
                && !t.starts_with("type ")
                && !t.starts_with("import type ")
                && !t.starts_with("declare ")
        });
    }
    true
}

#[must_use]
pub fn evaluate_coverage_groups(root: &Path, options: &CoverageOptions) -> CoverageReport {
    if !options.only.is_empty() && options.write_back {
        return CoverageReport::fail(vec![String::from("--only cannot be used with --write")]);
    }
    let report_paths: Vec<PathBuf> = if options.reports.is_empty() {
        vec![root.join("coverage.xml")]
    } else {
        options
            .reports
            .iter()
            .map(|r| resolve_under(root, r))
            .collect()
    };
    let missing: Vec<String> = report_paths
        .iter()
        .filter(|p| !p.is_file())
        .map(|p| {
            format!(
                "{}: missing; run the suite with a Cobertura or LCOV report first",
                p.display()
            )
        })
        .collect();
    if !missing.is_empty() {
        return CoverageReport::fail(missing);
    }
    let thresholds_path = root.join(THRESHOLDS_REL);
    let thresholds_text = match fs::read_to_string(&thresholds_path) {
        Ok(t) => t,
        Err(e) => return CoverageReport::fail(vec![format!("{THRESHOLDS_REL}: {e}")]),
    };
    let parsed_thresholds = match parse_toml(&thresholds_text) {
        Ok(t) => t,
        Err(e) => return CoverageReport::fail(vec![format!("{THRESHOLDS_REL}: {e}")]),
    };
    let mut found = load_coverage_groups(&parsed_thresholds);
    if found.is_empty() {
        return CoverageReport::fail(vec![format!(
            "{THRESHOLDS_REL}: no [<language>.coverage.<group>] table with paths"
        )]);
    }

    let mut files: BTreeMap<String, FileTally> = BTreeMap::new();
    for report in &report_paths {
        let raw = match fs::read_to_string(report) {
            Ok(t) => t,
            Err(e) => return CoverageReport::fail(vec![format!("{}: {e}", report.display())]),
        };
        let res = diff_cov::parse_any_coverage_report(&raw, report, root, false, &mut files);
        if let Err(err) = res {
            return CoverageReport::fail(vec![err]);
        }
    }

    if !options.only.is_empty() {
        files.retain(|p, _| matches_any_glob(p, &options.only));
        if files.is_empty() {
            return CoverageReport::fail(vec![format!(
                "--only matched no measured file ({})",
                options.only.join(", ")
            )]);
        }
    }

    let mut totals: BTreeMap<String, FileTally> = found
        .iter()
        .map(|g| (g.key.clone(), FileTally::default()))
        .collect();
    let mut problems = Vec::new();
    for (path, tally) in &files {
        if let Some(group) = found.iter().find(|g| matches_any_glob(path, &g.paths)) {
            let total = totals.entry(group.key.clone()).or_default();
            total.lines += tally.lines;
            total.lines_hit += tally.lines_hit;
            total.branches += tally.branches;
            total.branches_hit += tally.branches_hit;
            total.files.push(path.clone());
        } else {
            problems.push(format!("{path}: measured but in no coverage group"));
        }
    }

    if options.write_back {
        let mut updated = thresholds_text;
        for group in &found {
            let tally = totals.entry(group.key.clone()).or_default();
            updated = raise_group_threshold_in_text(&updated, group, tally);
        }
        let _ = safe_atomic_write(&thresholds_path, &updated);
        found = parse_toml(&updated)
            .map(|reloaded| load_coverage_groups(&reloaded))
            .unwrap_or(found);
    }

    let mut summaries = Vec::new();
    for group in &found {
        let tally = totals.get(&group.key).cloned().unwrap_or_default();
        summaries.push(CoverageGroupSummary {
            key: group.key.clone(),
            measured: tally.measured(),
            line_rate: tally.rate("line"),
            branch_rate: tally.rate("branch"),
            files: tally.files.len(),
        });
        if !tally.measured() {
            continue;
        }
        for (kind, recorded) in [("line", group.line), ("branch", group.branch)] {
            let rate = tally.rate(kind);
            if group.absolute {
                if rate < 100.0 {
                    for loc in diff_cov::collect_absolute_uncovered_items(group, &files, kind) {
                        problems.push(format!(
                            "{loc}: uncovered {kind} on absolute path ({}, needs 100%)",
                            group.key
                        ));
                    }
                    problems.push(format!(
                        "{}: {kind} coverage {}% on an absolute path, needs 100%",
                        group.key,
                        format_rate(rate)
                    ));
                }
            } else if let Some(floor) = recorded {
                if rate < floor {
                    problems.push(format!(
                        "{}: {kind} coverage {}% below the ratchet {}%",
                        group.key,
                        format_rate(rate),
                        format_rate(floor)
                    ));
                }
            } else {
                problems.push(format!(
                    "{}: no {kind} threshold recorded; `--write` records {}%",
                    group.key,
                    format_rate(rate)
                ));
            }
        }
    }

    if options.check_unrecorded {
        let candidates: Vec<String> = git_seen_files(root)
            .into_iter()
            .filter(|p| {
                !EXCLUDED_FROM_COVERAGE_SCAN.iter().any(|e| p.ends_with(e))
                    && (options.only.is_empty() || matches_any_glob(p, &options.only))
                    && !matches_any_glob(p, &options.ignore)
                    && fs::read_to_string(root.join(p))
                        .is_ok_and(|t| !t.trim().is_empty() && has_executable_code(p, &t))
            })
            .collect();
        for group in found.iter().filter(|g| g.absolute) {
            let matched: Vec<&String> = candidates
                .iter()
                .filter(|p| matches_any_glob(p, &group.paths))
                .collect();
            if options.only.is_empty()
                && matched.is_empty()
                && !files.keys().any(|p| matches_any_glob(p, &group.paths))
            {
                problems.push(format!(
                    "{} matches no tracked file on disk (stale absolute path)",
                    group.key
                ));
                continue;
            }
            for path in matched {
                if files.get(path.as_str()).map_or(0, |t| t.lines) == 0 {
                    problems.push(format!(
                        "{path} in {} has no recorded executable lines in the coverage report",
                        group.key
                    ));
                }
            }
        }
    }

    CoverageReport {
        ok: problems.is_empty(),
        summaries,
        problems,
    }
}
