use crate::ci_ops::{append_jsonl, read_jsonl};
use crate::config::{CONFIG_FILENAME, GateConfig, RatchetConfig, glob_matches};
use crate::gates::{
    DiffGateOptions, FlagsOptions, check_workflow, run_flags, run_markers, run_prose,
    subject_faults,
};
use crate::git::git_dirs;
use crate::json::JsonValue;
use crate::telemetry::measure_child_cpu;
use crate::toml::{TomlValue, parse_toml};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;

pub use super::bite_cache::compute_bite_verdict_key;
use super::bite_sandbox::{
    acquire_bite_slot, compute_root_slot_stamp, make_temp_sandbox, plant_bite_fault,
    prepare_bite_sandbox, prune_dead_origin_bite_slots, run_bite_setup,
};
use super::merge::{mr_git, mr_git_show};
use super::ops::bite_expect_hygiene_violation;
use super::{CommandExecutor, SystemExecutor};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum BiteMode {
    #[default]
    Live,
    Fixture,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BiteFault {
    Write { path: String, content: String },
    Replace(Vec<(String, String, String)>),
    RegexReplace(Vec<(String, String, String)>),
    JsonPointer(Vec<(String, String, JsonValue)>),
    Remove(Vec<String>),
    Patch(String),
    Fixture(String),
}

impl BiteFault {
    #[must_use]
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::Write { .. } => "write",
            Self::Replace(_) => "replace",
            Self::RegexReplace(_) => "regex_replace",
            Self::JsonPointer(_) => "json_pointer",
            Self::Remove(_) => "remove",
            Self::Patch(_) => "patch",
            Self::Fixture(_) => "fixture",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct BiteSpec {
    pub gate: String,
    pub name: String,
    pub mode: BiteMode,
    pub fixture: Option<String>,
    pub expect: Vec<String>,
    pub forbid: Vec<String>,
    pub args: Vec<String>,
    pub reads: Vec<String>,
    pub allow_crash: bool,
    pub stage: bool,
    pub commit: bool,
    pub alone: bool,
    pub fault: BiteFault,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BitesConfig {
    pub setup: Vec<String>,
    pub bites: Vec<BiteSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BiteOutcome {
    pub gate: String,
    pub name: String,
    pub fault_kind: String,
    pub passed: bool,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BiteReport {
    pub passed: bool,
    pub outcomes: Vec<BiteOutcome>,
    pub contradictions: Vec<String>,
}

impl BiteReport {
    #[must_use]
    pub fn format_text(&self) -> String {
        let mut out = String::new();
        for item in &self.outcomes {
            let status = if item.passed { "BIT" } else { "MISS" };
            let _ = writeln!(
                out,
                "[{status}] {} :: {} ({}) - {}",
                item.gate, item.name, item.fault_kind, item.detail
            );
        }
        for c in &self.contradictions {
            let _ = writeln!(out, "{c}");
        }
        let summary = if self.passed { "ok" } else { "failed" };
        let _ = writeln!(
            out,
            "ratchet bite: {summary} ({} bites)",
            self.outcomes.len()
        );
        out
    }
}

fn parse_bite_expect(tbl: &BTreeMap<String, TomlValue>) -> Vec<String> {
    match tbl.get("expect") {
        Some(TomlValue::Str(s)) => vec![s.clone()],
        Some(v) => v.as_string_list().unwrap_or_default(),
        None => Vec::new(),
    }
}

pub(super) fn toml_to_json_value(val: &TomlValue) -> JsonValue {
    match val {
        TomlValue::Str(s) => JsonValue::Str(s.clone()),
        TomlValue::Int(n) => JsonValue::I64(*n),
        TomlValue::Float(f) => JsonValue::Float(format!("{f}")),
        TomlValue::Bool(b) => JsonValue::Bool(*b),
        TomlValue::Array(items) => JsonValue::Array(items.iter().map(toml_to_json_value).collect()),
        TomlValue::Table(map) => JsonValue::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), toml_to_json_value(v)))
                .collect(),
        ),
    }
}

#[derive(Clone, Debug)]
enum RxAtom {
    Any,
    Digit,
    Word,
    Space,
    Literal(char),
    Set {
        neg: bool,
        ranges: Vec<(char, char)>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RxQuant {
    One,
    Opt,
    Star,
    Plus,
}

#[derive(Clone, Debug)]
pub(super) struct MiniRegex {
    anchored_start: bool,
    anchored_end: bool,
    steps: Vec<(RxAtom, RxQuant)>,
}

impl RxAtom {
    fn matches(&self, ch: char) -> bool {
        match self {
            Self::Any => ch != '\n',
            Self::Digit => ch.is_ascii_digit(),
            Self::Word => ch.is_ascii_alphanumeric() || ch == '_',
            Self::Space => ch.is_ascii_whitespace(),
            Self::Literal(expected) => ch == *expected,
            Self::Set { neg, ranges } => {
                let hit = ranges.iter().any(|&(lo, hi)| ch >= lo && ch <= hi);
                if *neg { !hit } else { hit }
            }
        }
    }
}

fn parse_rx_char_set(chars: &[char], start: usize) -> Option<(RxAtom, usize)> {
    let mut pos = start;
    let neg = chars.get(pos) == Some(&'^');
    if neg {
        pos += 1;
    }
    let mut ranges = Vec::new();
    while pos < chars.len() && chars[pos] != ']' {
        let lo = if chars[pos] == '\\' {
            pos += 1;
            *chars.get(pos)?
        } else {
            chars[pos]
        };
        pos += 1;
        if chars.get(pos) == Some(&'-') && chars.get(pos + 1).is_some_and(|&c| c != ']') {
            pos += 1;
            let hi = *chars.get(pos)?;
            pos += 1;
            ranges.push((lo, hi));
        } else {
            ranges.push((lo, lo));
        }
    }
    if chars.get(pos) != Some(&']') || ranges.is_empty() {
        return None;
    }
    Some((RxAtom::Set { neg, ranges }, pos + 1))
}

pub(super) fn compile_mini_regex(pattern: &str) -> Option<MiniRegex> {
    if pattern.is_empty() {
        return None;
    }
    let chars: Vec<char> = pattern.chars().collect();
    let mut pos = 0;
    let anchored_start = chars.first() == Some(&'^');
    if anchored_start {
        pos += 1;
    }
    let anchored_end = chars.len() > pos
        && chars.last() == Some(&'$')
        && (chars.len() < 2 || chars[chars.len() - 2] != '\\');
    let end = if anchored_end {
        chars.len() - 1
    } else {
        chars.len()
    };
    let mut steps = Vec::new();
    while pos < end {
        let (atom, next_pos) = match chars[pos] {
            '.' => (RxAtom::Any, pos + 1),
            '[' => parse_rx_char_set(&chars[..end], pos + 1)?,
            '\\' => {
                let esc = *chars.get(pos + 1)?;
                let mapped = match esc {
                    'd' => RxAtom::Digit,
                    'w' => RxAtom::Word,
                    's' => RxAtom::Space,
                    'n' => RxAtom::Literal('\n'),
                    't' => RxAtom::Literal('\t'),
                    other => RxAtom::Literal(other),
                };
                (mapped, pos + 2)
            }
            ch => (RxAtom::Literal(ch), pos + 1),
        };
        pos = next_pos;
        let quant = match chars.get(pos).copied().filter(|_| pos < end) {
            Some('?') => {
                pos += 1;
                RxQuant::Opt
            }
            Some('*') => {
                pos += 1;
                RxQuant::Star
            }
            Some('+') => {
                pos += 1;
                RxQuant::Plus
            }
            _ => RxQuant::One,
        };
        steps.push((atom, quant));
    }
    (!steps.is_empty() || anchored_start || anchored_end).then_some(MiniRegex {
        anchored_start,
        anchored_end,
        steps,
    })
}

fn match_rx_steps(
    steps: &[(RxAtom, RxQuant)],
    anchored_end: bool,
    hay: &[(usize, char)],
    hpos: usize,
    line_byte_len: usize,
) -> Option<usize> {
    let Some((first, rest)) = steps.split_first() else {
        if anchored_end && hpos != hay.len() {
            return None;
        }
        return Some(hay.get(hpos).map_or(line_byte_len, |&(b, _)| b));
    };
    let (min_rep, max_rep) = match first.1 {
        RxQuant::One => (1usize, 1usize),
        RxQuant::Opt => (0, 1),
        RxQuant::Star => (0, hay.len().saturating_sub(hpos)),
        RxQuant::Plus => (1, hay.len().saturating_sub(hpos)),
    };
    let mut matched = 0usize;
    while matched < max_rep {
        if hay
            .get(hpos + matched)
            .is_some_and(|&(_, ch)| first.0.matches(ch))
        {
            matched += 1;
        } else {
            break;
        }
    }
    if matched < min_rep {
        return None;
    }
    for count in (min_rep..=matched).rev() {
        if let Some(end_byte) = match_rx_steps(rest, anchored_end, hay, hpos + count, line_byte_len)
        {
            return Some(end_byte);
        }
    }
    None
}

pub(super) fn mini_regex_replace_first(
    text: &str,
    pattern: &str,
    replacement: &str,
) -> Result<String, String> {
    let Some(rx) = compile_mini_regex(pattern) else {
        return Err(format!("invalid regex pattern '{pattern}'"));
    };
    let mut line_offset = 0usize;
    for raw_line in text.split_inclusive('\n') {
        let line = raw_line.strip_suffix('\n').unwrap_or(raw_line);
        let hay: Vec<(usize, char)> = line.char_indices().collect();
        let max_start = if rx.anchored_start { 0 } else { hay.len() };
        for start_idx in 0..=max_start {
            let start_byte = hay.get(start_idx).map_or(line.len(), |&(b, _)| b);
            if let Some(end_byte) =
                match_rx_steps(&rx.steps, rx.anchored_end, &hay, start_idx, line.len())
            {
                let abs_start = line_offset + start_byte;
                let abs_end = line_offset + end_byte;
                let mut out =
                    String::with_capacity(text.len() - (abs_end - abs_start) + replacement.len());
                out.push_str(&text[..abs_start]);
                out.push_str(replacement);
                out.push_str(&text[abs_end..]);
                return Ok(out);
            }
        }
        line_offset += raw_line.len();
    }
    Err(format!("regex_replace pattern '{pattern}' did not match"))
}

fn parse_table_or_array(val: &TomlValue) -> Option<Vec<&BTreeMap<String, TomlValue>>> {
    match val {
        TomlValue::Table(t) => Some(vec![t]),
        TomlValue::Array(arr) => {
            let tables: Vec<&BTreeMap<String, TomlValue>> =
                arr.iter().filter_map(TomlValue::as_table).collect();
            (tables.len() == arr.len() && !tables.is_empty()).then_some(tables)
        }
        _ => None,
    }
}

pub(super) fn parse_bite_fault(tbl: &BTreeMap<String, TomlValue>) -> Option<BiteFault> {
    if let Some(w) = tbl.get("write").and_then(TomlValue::as_table) {
        let path = w.get("path").and_then(TomlValue::as_str)?.to_owned();
        let content = match w.get("content") {
            Some(TomlValue::Str(s)) => s.clone(),
            Some(v) => v.as_string_list()?.join(""),
            None => return None,
        };
        return Some(BiteFault::Write { path, content });
    }
    if let Some(r) = tbl.get("replace") {
        let mut swaps = Vec::new();
        for entry in parse_table_or_array(r)? {
            let path = entry.get("path").and_then(TomlValue::as_str)?.to_owned();
            let old = entry.get("old").and_then(TomlValue::as_str)?.to_owned();
            let new = entry.get("new").and_then(TomlValue::as_str)?.to_owned();
            swaps.push((path, old, new));
        }
        return Some(BiteFault::Replace(swaps));
    }
    if let Some(rx_val) = tbl.get("regex_replace") {
        let mut swaps = Vec::new();
        for entry in parse_table_or_array(rx_val)? {
            let path = entry.get("path").and_then(TomlValue::as_str)?.to_owned();
            let pattern = entry.get("pattern").and_then(TomlValue::as_str)?.to_owned();
            let replacement = entry
                .get("replacement")
                .and_then(TomlValue::as_str)?
                .to_owned();
            let _ = compile_mini_regex(&pattern)?;
            swaps.push((path, pattern, replacement));
        }
        return Some(BiteFault::RegexReplace(swaps));
    }
    if let Some(jp_val) = tbl.get("json_pointer") {
        let mut edits = Vec::new();
        for entry in parse_table_or_array(jp_val)? {
            let path = entry.get("path").and_then(TomlValue::as_str)?.to_owned();
            let pointer = entry.get("pointer").and_then(TomlValue::as_str)?.to_owned();
            if !pointer.is_empty() && !pointer.starts_with('/') {
                return None;
            }
            let value = toml_to_json_value(entry.get("value")?);
            edits.push((path, pointer, value));
        }
        return Some(BiteFault::JsonPointer(edits));
    }
    if let Some(rm) = tbl.get("remove").and_then(TomlValue::as_string_list)
        && !rm.is_empty()
    {
        return Some(BiteFault::Remove(rm));
    }
    if let Some(p) = tbl.get("patch").and_then(TomlValue::as_str) {
        return Some(BiteFault::Patch(p.to_owned()));
    }
    None
}

#[allow(clippy::needless_pass_by_value)]
pub(super) fn io_err(err: std::io::Error) -> String {
    err.to_string()
}

fn parse_bite_setup(
    label: &str,
    parsed: &BTreeMap<String, TomlValue>,
) -> Result<Vec<String>, String> {
    let Some(val) = parsed.get("setup") else {
        return Ok(Vec::new());
    };
    let Some(cmds) = val.as_string_list() else {
        return Err(format!(
            "{label}: setup must be an array of non-empty strings"
        ));
    };
    if cmds.iter().any(|cmd| cmd.trim().is_empty()) {
        return Err(format!(
            "{label}: setup must be an array of non-empty strings"
        ));
    }
    Ok(cmds)
}

fn parse_bites_manifest_text(label: &str, text: &str, out: &mut BitesConfig) -> Result<(), String> {
    let parsed = parse_toml(text).map_err(|e| format!("{label}: {e}"))?;
    out.setup.extend(parse_bite_setup(label, &parsed)?);
    let Some(items) = parsed.get("bite").and_then(TomlValue::as_array) else {
        return Ok(());
    };
    for item in items {
        let Some(tbl) = item.as_table() else {
            continue;
        };
        let gate = tbl
            .get("gate")
            .and_then(TomlValue::as_str)
            .unwrap_or("")
            .to_owned();
        let name = tbl
            .get("name")
            .and_then(TomlValue::as_str)
            .unwrap_or("")
            .to_owned();
        let mode = match tbl.get("mode").and_then(TomlValue::as_str) {
            None | Some("live") => BiteMode::Live,
            Some("fixture") => BiteMode::Fixture,
            Some(other) => {
                return Err(format!(
                    "bite '{name}' has invalid mode '{other}' (expected 'live' or 'fixture')"
                ));
            }
        };
        let fixture = tbl
            .get("fixture")
            .and_then(TomlValue::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let fault = if mode == BiteMode::Fixture {
            let Some(fix) = fixture.clone() else {
                return Err(format!(
                    "bite '{name}' with mode = 'fixture' requires a non-empty 'fixture' path"
                ));
            };
            BiteFault::Fixture(fix)
        } else {
            let Some(fault) = parse_bite_fault(tbl) else {
                return Err(format!("bite '{name}' is missing a valid fault"));
            };
            fault
        };
        let stage = tbl
            .get("stage")
            .and_then(TomlValue::as_bool)
            .unwrap_or(false);
        let commit = tbl
            .get("commit")
            .and_then(TomlValue::as_bool)
            .unwrap_or(false);
        if stage && commit {
            return Err(format!("bite '{name}' cannot set both stage and commit"));
        }
        let alone = tbl
            .get("alone")
            .and_then(TomlValue::as_bool)
            .unwrap_or(false);
        out.bites.push(BiteSpec {
            gate,
            name,
            mode,
            fixture,
            expect: parse_bite_expect(tbl),
            forbid: tbl
                .get("forbid")
                .and_then(TomlValue::as_string_list)
                .unwrap_or_default(),
            args: tbl
                .get("args")
                .and_then(TomlValue::as_string_list)
                .unwrap_or_default(),
            reads: tbl
                .get("reads")
                .and_then(TomlValue::as_string_list)
                .unwrap_or_default(),
            allow_crash: tbl
                .get("allow_crash")
                .and_then(TomlValue::as_bool)
                .unwrap_or(false),
            stage,
            commit,
            alone,
            fault,
        });
    }
    Ok(())
}

#[allow(clippy::missing_errors_doc)]
pub fn list_bites_files(root: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    let mut files = Vec::new();
    let main_path = root.join("quality/bites.toml");
    if main_path.is_file() {
        files.push((String::from("quality/bites.toml"), main_path));
    }
    let dir_path = root.join("quality/bites.d");
    if dir_path.is_dir() {
        let mut fragments: Vec<PathBuf> = fs::read_dir(&dir_path)
            .map_err(io_err)?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file() && p.extension().is_some_and(|ext| ext == "toml"))
            .collect();
        fragments.sort();
        for frag in fragments {
            let label = frag
                .strip_prefix(root)
                .unwrap_or(&frag)
                .to_string_lossy()
                .replace('\\', "/");
            files.push((label, frag));
        }
    }
    Ok(files)
}

#[allow(clippy::missing_errors_doc)]
pub fn load_bites_config(root: &Path) -> Result<BitesConfig, String> {
    let mut cfg = BitesConfig::default();
    for (label, path) in list_bites_files(root)? {
        let text = fs::read_to_string(&path).map_err(io_err)?;
        parse_bites_manifest_text(&label, &text, &mut cfg)?;
    }
    Ok(cfg)
}

#[allow(clippy::missing_errors_doc)]
pub fn load_bites(root: &Path) -> Result<Vec<BiteSpec>, String> {
    load_bites_config(root).map(|cfg| cfg.bites)
}

pub(super) fn posix_shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

pub(super) fn resolve_bite_cargo_target_with(
    root: &Path,
    sandbox: &Path,
    slot: usize,
    env_target: Option<&OsStr>,
) -> (PathBuf, bool) {
    let slot_name = format!("slot-{slot}");
    if let Some(val) = env_target.filter(|v| !v.is_empty()) {
        let base = PathBuf::from(val);
        let abs = fs::canonicalize(&base).unwrap_or(base);
        return (abs.join(".ratchet-bite").join(&slot_name), true);
    }
    let root_target = root.join("target");
    if root_target.is_dir() {
        let abs = fs::canonicalize(&root_target).unwrap_or(root_target);
        return (abs.join(".ratchet-bite").join(&slot_name), true);
    }
    (
        sandbox
            .join("target")
            .join(".ratchet-bite")
            .join(&slot_name),
        false,
    )
}

pub(super) fn resolve_bite_cargo_target(
    root: &Path,
    sandbox: &Path,
    slot: usize,
    ephemeral: bool,
) -> (PathBuf, bool) {
    if ephemeral {
        return (sandbox.join("target"), false);
    }
    let env_val = std::env::var_os("CARGO_TARGET_DIR");
    resolve_bite_cargo_target_with(root, sandbox, slot, env_val.as_deref())
}

pub(super) fn is_cargo_meta_path(path: &str) -> bool {
    path.split('/')
        .any(|seg| matches!(seg, "Cargo.toml" | "Cargo.lock" | "build.rs" | ".cargo"))
}

pub(super) fn fault_scrub_scope(fault: &BiteFault) -> (Vec<String>, bool) {
    let raw: Vec<&str> = match fault {
        BiteFault::Write { path, .. } => vec![path.as_str()],
        BiteFault::Replace(swaps) | BiteFault::RegexReplace(swaps) => {
            swaps.iter().map(|(p, _, _)| p.as_str()).collect()
        }
        BiteFault::JsonPointer(edits) => edits.iter().map(|(p, _, _)| p.as_str()).collect(),
        BiteFault::Remove(paths) => paths.iter().map(String::as_str).collect(),
        BiteFault::Patch(_) => return (Vec::new(), true),
        BiteFault::Fixture(_) => return (Vec::new(), false),
    };
    let mutated: Vec<String> = raw
        .into_iter()
        .map(|p| p.trim_start_matches("./").replace('\\', "/"))
        .collect();
    let full_workspace = mutated.iter().any(|p| is_cargo_meta_path(p));
    (mutated, full_workspace)
}

pub(super) fn extract_cargo_dep_hash(file_name: &str) -> Option<&str> {
    let stem = file_name.strip_suffix(".d")?;
    let (_, hash) = stem.rsplit_once('-')?;
    (hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit())).then_some(hash)
}

pub(super) fn sandbox_dep_prefixes(sandbox: Option<&Path>) -> Vec<String> {
    let Some(sb) = sandbox else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let raw = sb
        .to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_owned();
    if !raw.is_empty() {
        out.push(raw);
    }
    if let Ok(canon) = fs::canonicalize(sb) {
        let norm = canon
            .to_string_lossy()
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_owned();
        if !norm.is_empty() && !out.contains(&norm) {
            out.push(norm);
        }
    }
    out
}

fn normalize_dep_token(raw: &str, sandbox_prefixes: &[String]) -> String {
    let norm = raw.replace('\\', "/");
    for prefix in sandbox_prefixes {
        if let Some(rest) = norm.strip_prefix(prefix.as_str())
            && let Some(rel) = rest.strip_prefix('/')
        {
            return rel.trim_start_matches("./").to_owned();
        }
    }
    norm.trim_start_matches("./").to_owned()
}

pub(super) fn dep_file_matches_sandbox_fault(
    text: &str,
    sandbox_prefixes: &[String],
    mutated: &[String],
    full_workspace: bool,
) -> bool {
    for line in text.lines() {
        let Some((_, rhs)) = line.split_once(':') else {
            continue;
        };
        for raw in rhs.split_whitespace() {
            let dep = normalize_dep_token(raw, sandbox_prefixes);
            if dep.starts_with('/') {
                continue;
            }
            if full_workspace || mutated.iter().any(|m| m == &dep || glob_matches(m, &dep)) {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
pub(super) fn dep_file_matches_fault(text: &str, mutated: &[String], full_workspace: bool) -> bool {
    dep_file_matches_sandbox_fault(text, &[], mutated, full_workspace)
}

fn scrub_cargo_profile_dir(
    profile_dir: &Path,
    sandbox_prefixes: &[String],
    mutated: &[String],
    full_workspace: bool,
) {
    let deps_dir = profile_dir.join("deps");
    let Ok(entries) = fs::read_dir(&deps_dir) else {
        return;
    };
    let mut hashes = BTreeSet::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let Some(hash) = extract_cargo_dep_hash(&name_str) else {
            continue;
        };
        if let Ok(text) = fs::read_to_string(entry.path())
            && dep_file_matches_sandbox_fault(&text, sandbox_prefixes, mutated, full_workspace)
        {
            hashes.insert(hash.to_owned());
        }
    }
    if hashes.is_empty() {
        return;
    }
    let suffixes: Vec<String> = hashes.iter().map(|h| format!("-{h}")).collect();
    for entry in fs::read_dir(&deps_dir).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if suffixes.iter().any(|s| name_str.contains(s.as_str())) {
            let _ = fs::remove_file(entry.path());
        }
    }
    let fp_dir = profile_dir.join(".fingerprint");
    for entry in fs::read_dir(&fp_dir).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if suffixes.iter().any(|s| name_str.ends_with(s.as_str())) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

fn scrub_cargo_target_artifacts_in_sandbox(
    target_dir: &Path,
    sandbox: Option<&Path>,
    fault: &BiteFault,
) {
    let Ok(profiles) = fs::read_dir(target_dir) else {
        return;
    };
    let prefixes = sandbox_dep_prefixes(sandbox);
    let (mutated, full_workspace) = fault_scrub_scope(fault);
    for entry in profiles.flatten() {
        let path = entry.path();
        if path.is_dir() {
            scrub_cargo_profile_dir(&path, &prefixes, &mutated, full_workspace);
        }
    }
}

#[cfg(test)]
pub(super) fn scrub_cargo_target_artifacts(target_dir: &Path, fault: &BiteFault) {
    scrub_cargo_target_artifacts_in_sandbox(target_dir, None, fault);
}

pub(super) fn build_bite_shell_command(
    cargo_target: &Path,
    gate_command: &str,
    args: &[String],
) -> String {
    let mut cmd = String::from(
        "export RATCHET_BITING=1; export npm_config_verify_deps_before_run=false; unset SHARD SHARDS VIRTUAL_ENV RATCHET_RUN; ",
    );
    let quoted_target = posix_shell_quote(&cargo_target.to_string_lossy());
    let _ = write!(cmd, "export CARGO_TARGET_DIR={quoted_target}; ");
    cmd.push_str(gate_command);
    for arg in args {
        cmd.push(' ');
        cmd.push_str(&posix_shell_quote(arg));
    }
    cmd
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct BiteOptions {
    pub gates: Vec<String>,
    pub list_only: bool,
    pub changed: bool,
    pub only_changed: bool,
    pub base: Option<String>,
    pub verdict_shadow: bool,
    pub no_cache: bool,
    pub cache_dir: Option<PathBuf>,
    pub pull_request_gates: bool,
    pub shard: Option<(usize, usize)>,
    pub shard_check: Option<usize>,
    pub timing: Option<PathBuf>,
    pub check_plantable: bool,
    pub jobs: Option<usize>,
    pub limit: Option<usize>,
}

#[allow(clippy::missing_errors_doc)]
pub fn parse_bite_shard(spec: &str) -> Result<(usize, usize), String> {
    let Some((left, right)) = spec.split_once('/') else {
        return Err(format!("invalid --shard '{spec}': expected K/N"));
    };
    let index = left
        .parse::<usize>()
        .map_err(|_| format!("invalid --shard '{spec}': expected K/N"))?;
    let total = right
        .parse::<usize>()
        .map_err(|_| format!("invalid --shard '{spec}': expected K/N"))?;
    if total == 0 || index == 0 || index > total {
        return Err(format!("invalid --shard '{spec}': require 1 <= K <= N"));
    }
    Ok((index, total))
}

fn load_bite_timing_weights(path: &Path) -> BTreeMap<(String, String), u64> {
    let mut out = BTreeMap::new();
    for val in read_jsonl(path) {
        if let (Some(gate), Some(bite), Some(secs)) = (
            val.get("gate").and_then(JsonValue::as_str),
            val.get("bite").and_then(JsonValue::as_str),
            val.get("seconds").and_then(JsonValue::as_f64),
        ) && secs.is_finite()
            && secs > 0.0
        {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let weight = (secs * 1000.0).max(1.0) as u64;
            out.insert((gate.to_owned(), bite.to_owned()), weight);
        }
    }
    out
}

fn partition_bite_indices(
    bites: &[BiteSpec],
    total: usize,
    weights: &BTreeMap<(String, String), u64>,
) -> Vec<usize> {
    let mut order: Vec<(usize, u64)> = bites
        .iter()
        .enumerate()
        .map(|(idx, b)| {
            let w = weights
                .get(&(b.gate.clone(), b.name.clone()))
                .copied()
                .unwrap_or(1);
            (idx, w)
        })
        .collect();
    order.sort_by_key(|&(idx, w)| (std::cmp::Reverse(w), idx));
    let mut loads = vec![0u64; total];
    let mut assigned = vec![0usize; bites.len()];
    for (idx, w) in order {
        let mut best = 0usize;
        for cand in 1..total {
            if loads[cand] < loads[best] {
                best = cand;
            }
        }
        assigned[idx] = best + 1;
        loads[best] = loads[best].saturating_add(w);
    }
    assigned
}

#[must_use]
pub fn check_bite_shards(
    bites: &[BiteSpec],
    shards: usize,
    timing: Option<&Path>,
) -> (bool, String) {
    if shards == 0 {
        return (
            false,
            String::from("bite: shard-check: need at least 1 shard"),
        );
    }
    let weights = timing.map(load_bite_timing_weights).unwrap_or_default();
    let assigned = partition_bite_indices(bites, shards, &weights);
    let mut count = 0usize;
    for slice in 1..=shards {
        count += assigned.iter().filter(|&&b| b == slice).count();
    }
    (
        count == bites.len(),
        format!(
            "bite: shard-check: green: {} faults partitioned across {shards} slices",
            bites.len()
        ),
    )
}

fn collect_jsonl_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut items: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    items.sort();
    for path in items {
        if path.is_dir() {
            collect_jsonl_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "jsonl") {
            out.push(path);
        }
    }
}

#[allow(clippy::missing_errors_doc)]
pub fn merge_bite_timings(source_dir: &Path, out: &Path) -> Result<String, String> {
    let mut files = Vec::new();
    collect_jsonl_files(source_dir, &mut files);
    let mut seen = BTreeSet::new();
    let mut lines = Vec::new();
    for path in files {
        let raw = fs::read_to_string(&path).map_err(io_err)?;
        for line in raw.lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() && seen.insert(trimmed.to_owned()) {
                lines.push(trimmed.to_owned());
            }
        }
    }
    if lines.is_empty() {
        return Ok(String::from("bite: no timing records to merge"));
    }
    let _ = out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(fs::create_dir_all);
    fs::write(out, format!("{}\n", lines.join("\n"))).map_err(io_err)?;
    Ok(format!(
        "bite: merged {} timing records into {}",
        lines.len(),
        out.display()
    ))
}

fn collect_changed_paths(
    root: &Path,
    base: Option<&str>,
    executor: &dyn CommandExecutor,
) -> Vec<String> {
    let diff = executor.run_program("git", &["diff", "--name-only", "HEAD"], root);
    let untracked =
        executor.run_program("git", &["ls-files", "--others", "--exclude-standard"], root);
    let mut paths: Vec<String> = diff
        .stdout
        .lines()
        .chain(untracked.stdout.lines())
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect();
    if let Some(base_ref) = base.map(str::to_owned).or_else(|| {
        paths
            .is_empty()
            .then(|| crate::ci_ops::base_commit(root, None))
            .flatten()
    }) {
        let range = format!("{base_ref}...HEAD");
        let branch_diff = executor.run_program("git", &["diff", "--name-only", &range], root);
        paths.extend(
            branch_diff
                .stdout
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_owned),
        );
    }
    paths
}

fn is_bite_manifest_path(path: &str) -> bool {
    let norm = path.trim_start_matches("./");
    norm == "quality/bites.toml"
        || (norm.starts_with("quality/bites.d/")
            && Path::new(norm).extension().is_some_and(|ext| ext == "toml"))
}

fn is_non_manifest_gate_meta_path(path: &str) -> bool {
    let norm = path.trim_start_matches("./");
    norm == CONFIG_FILENAME
        || norm.starts_with("quality/bites/")
        || norm == "docs/process/binding.md"
        || norm == "justfile"
        || norm.starts_with(".github/workflows/")
}

pub(super) fn bite_target_paths(fault: &BiteFault) -> Vec<&str> {
    match fault {
        BiteFault::Write { path, .. } => vec![path.as_str()],
        BiteFault::Replace(swaps) | BiteFault::RegexReplace(swaps) => {
            swaps.iter().map(|(p, _, _)| p.as_str()).collect()
        }
        BiteFault::JsonPointer(edits) => edits.iter().map(|(p, _, _)| p.as_str()).collect(),
        BiteFault::Remove(paths) => paths.iter().map(String::as_str).collect(),
        BiteFault::Patch(patch) => vec![patch.as_str()],
        BiteFault::Fixture(fixture) => vec![fixture.as_str()],
    }
}

fn arg_matches_changed_path(arg: &str, changed: &str) -> bool {
    let token = arg.split_once('=').map_or(arg, |(_, rhs)| rhs);
    let trimmed = token.trim_start_matches("./").trim_end_matches('/');
    !trimmed.is_empty()
        && !trimmed.starts_with('-')
        && (trimmed == changed
            || glob_matches(trimmed, changed)
            || changed
                .strip_prefix(trimmed)
                .is_some_and(|rest| rest.starts_with('/')))
}

fn bite_matches_changed_path(
    bite: &BiteSpec,
    gate: Option<&GateConfig>,
    root: &Path,
    changed: &str,
) -> bool {
    let norm = changed.trim_start_matches("./");
    gate.is_some_and(|g| {
        g.paths.iter().any(|pat| glob_matches(pat, norm))
            || super::bite_cache::gate_impl_paths(g, root)
                .iter()
                .any(|p| p == norm || glob_matches(p, norm))
    }) || bite.reads.iter().any(|pat| glob_matches(pat, norm))
        || bite_target_paths(&bite.fault).into_iter().any(|target| {
            let norm_target = target.trim_start_matches("./").trim_end_matches('/');
            norm_target == norm
                || glob_matches(norm_target, norm)
                || norm
                    .strip_prefix(norm_target)
                    .is_some_and(|rest| rest.starts_with('/'))
        })
        || bite
            .args
            .iter()
            .any(|arg| arg_matches_changed_path(arg, norm))
}

pub(super) fn load_base_bites_from_git_ref(root: &Path, base: Option<&str>) -> Option<BitesConfig> {
    git_dirs(root)?;
    let base_sha = base
        .map(str::to_owned)
        .or_else(|| crate::ci_ops::base_commit(root, None))?;
    let mut cfg = BitesConfig::default();
    let mut base_sources: Vec<String> = Vec::new();
    if mr_git_show(root, &base_sha, "quality/bites.toml").is_some() {
        base_sources.push(String::from("quality/bites.toml"));
    }
    let listed = mr_git(
        root,
        &[
            "ls-tree",
            "-r",
            "--name-only",
            &base_sha,
            "--",
            "quality/bites.d",
        ],
    )
    .unwrap_or_default();
    let mut frags: Vec<&str> = listed
        .lines()
        .map(str::trim)
        .filter(|p| !p.is_empty() && Path::new(p).extension().is_some_and(|ext| ext == "toml"))
        .collect();
    frags.sort_unstable();
    base_sources.extend(frags.into_iter().map(str::to_owned));
    for rel in &base_sources {
        let raw = mr_git_show(root, &base_sha, rel)?;
        parse_bites_manifest_text(rel, &raw, &mut cfg).ok()?;
    }
    Some(cfg)
}

#[cfg(test)]
pub(super) fn load_base_bites_from_git(root: &Path) -> Option<BitesConfig> {
    load_base_bites_from_git_ref(root, None)
}

fn partition_changed_bites(
    config: &RatchetConfig,
    setup: &[String],
    bites: Vec<BiteSpec>,
    root: &Path,
    base: Option<&str>,
    executor: &dyn CommandExecutor,
) -> (Vec<BiteSpec>, Vec<BiteSpec>) {
    let changed_paths = collect_changed_paths(root, base, executor);
    if changed_paths.is_empty() {
        return (Vec::new(), Vec::new());
    }
    if changed_paths
        .iter()
        .any(|p| is_non_manifest_gate_meta_path(p))
    {
        return (bites, Vec::new());
    }
    let gate_map: BTreeMap<&str, &GateConfig> =
        config.gates.iter().map(|g| (g.name.as_str(), g)).collect();
    if changed_paths.iter().any(|p| is_bite_manifest_path(p)) {
        let Some(base_cfg) = load_base_bites_from_git_ref(root, base) else {
            return (bites, Vec::new());
        };
        if base_cfg.setup != setup {
            return (bites, Vec::new());
        }
        let base_bites = base_cfg.bites;
        let non_manifest_paths: Vec<&String> = changed_paths
            .iter()
            .filter(|p| !is_bite_manifest_path(p))
            .collect();
        let mut full_run = Vec::new();
        let mut plantable_only = Vec::new();
        for bite in bites {
            let gate = gate_map.get(bite.gate.as_str()).copied();
            let modified_in_manifest = !base_bites.contains(&bite);
            let matched_code = non_manifest_paths
                .iter()
                .any(|p| bite_matches_changed_path(&bite, gate, root, p));
            if modified_in_manifest || matched_code {
                full_run.push(bite);
            } else {
                plantable_only.push(bite);
            }
        }
        return (full_run, plantable_only);
    }
    let full_run = bites
        .into_iter()
        .filter(|bite| {
            let gate = gate_map.get(bite.gate.as_str()).copied();
            changed_paths
                .iter()
                .any(|path| bite_matches_changed_path(bite, gate, root, path))
        })
        .collect();
    (full_run, Vec::new())
}

#[cfg(test)]
pub(super) fn filter_changed_bites(
    config: &RatchetConfig,
    bites: Vec<BiteSpec>,
    root: &Path,
    executor: &dyn CommandExecutor,
) -> Vec<BiteSpec> {
    partition_changed_bites(config, &[], bites, root, None, executor).0
}

#[allow(clippy::missing_errors_doc)]
pub fn run_bites(
    config: &RatchetConfig,
    root: &Path,
    gate_filter: Option<&str>,
    list_only: bool,
    executor: &dyn CommandExecutor,
) -> Result<BiteReport, String> {
    run_bites_with_options(
        config,
        root,
        &BiteOptions {
            gates: gate_filter.into_iter().map(str::to_owned).collect(),
            list_only,
            ..BiteOptions::default()
        },
        executor,
    )
}

struct BiteRunRecord {
    idx: usize,
    outcome: BiteOutcome,
    dur_ms: u64,
    cpu_secs: f64,
    exit_code: i32,
    silent_if_passed: bool,
    contradiction: Option<String>,
}

fn run_plantable_bite_in_slot(
    bite: &BiteSpec,
    root: &Path,
    sandbox: &Path,
    root_stamp: &str,
) -> (BiteOutcome, u64, f64, i32) {
    let prep = prepare_bite_sandbox(root, sandbox, root_stamp)
        .and_then(|()| plant_bite_fault(sandbox, bite));
    match prep {
        Ok(()) => (
            BiteOutcome {
                gate: bite.gate.clone(),
                name: bite.name.clone(),
                fault_kind: String::from(bite.fault.kind()),
                passed: true,
                detail: String::from("plantable"),
            },
            0,
            0.0,
            0,
        ),
        Err(err) => (
            BiteOutcome {
                gate: bite.gate.clone(),
                name: bite.name.clone(),
                fault_kind: String::from(bite.fault.kind()),
                passed: false,
                detail: err,
            },
            0,
            0.0,
            1,
        ),
    }
}

#[allow(clippy::too_many_arguments)]
fn run_gate_bite_in_slot(
    bite: &BiteSpec,
    gate: &GateConfig,
    setup: &[String],
    root: &Path,
    sandbox: &Path,
    root_stamp: &str,
    cargo_target: &Path,
    executor: &dyn CommandExecutor,
) -> (BiteOutcome, u64, f64, i32) {
    let _ = fs::create_dir_all(cargo_target);
    let prep = prepare_bite_sandbox(root, sandbox, root_stamp)
        .and_then(|()| run_bite_setup(cargo_target, sandbox, setup, executor))
        .and_then(|()| plant_bite_fault(sandbox, bite));
    if let Err(err) = prep {
        return (
            BiteOutcome {
                gate: bite.gate.clone(),
                name: bite.name.clone(),
                fault_kind: String::from(bite.fault.kind()),
                passed: false,
                detail: err,
            },
            0,
            0.0,
            1,
        );
    }
    let bite_cmd = build_bite_shell_command(cargo_target, &gate.command, &bite.args);
    let (res, cpu_secs) = measure_child_cpu(|| executor.run_shell(&bite_cmd, sandbox));
    let combined = format!("{}\n{}", res.stdout, res.stderr);
    let (passed, detail) = evaluate_bite_output(bite, res.exit_code, &combined);
    (
        BiteOutcome {
            gate: bite.gate.clone(),
            name: bite.name.clone(),
            fault_kind: String::from(bite.fault.kind()),
            passed,
            detail,
        },
        res.duration_ms,
        cpu_secs,
        res.exit_code,
    )
}

#[allow(clippy::struct_excessive_bools)]
struct BiteExecCtx<'a> {
    setup: &'a [String],
    root: &'a Path,
    root_stamp: &'a str,
    check_plantable: bool,
    silent_if_passed: bool,
    verdict_store: &'a crate::verdict_cache::VerdictStore,
    verdict_shadow: bool,
    no_cache: bool,
}

fn execute_single_bite(
    idx: usize,
    slot: usize,
    bite: &BiteSpec,
    gate: Option<&GateConfig>,
    ctx: &BiteExecCtx<'_>,
    executor: &dyn CommandExecutor,
) -> BiteRunRecord {
    if let Some(violation) = bite_expect_hygiene_violation(bite) {
        return BiteRunRecord {
            idx,
            outcome: BiteOutcome {
                gate: bite.gate.clone(),
                name: bite.name.clone(),
                fault_kind: String::from(bite.fault.kind()),
                passed: false,
                detail: violation,
            },
            dur_ms: 0,
            cpu_secs: 0.0,
            exit_code: 1,
            silent_if_passed: false,
            contradiction: None,
        };
    }
    if ctx.check_plantable && bite.mode == BiteMode::Fixture {
        let fix = bite.fixture.as_deref().unwrap_or("");
        let exists = ctx.root.join(fix).exists();
        let detail = if exists {
            String::from("plantable")
        } else {
            format!("missing fixture path '{fix}'")
        };
        return BiteRunRecord {
            idx,
            outcome: BiteOutcome {
                gate: bite.gate.clone(),
                name: bite.name.clone(),
                fault_kind: String::from(bite.fault.kind()),
                passed: exists,
                detail,
            },
            dur_ms: 0,
            cpu_secs: 0.0,
            exit_code: i32::from(!exists),
            silent_if_passed: ctx.silent_if_passed,
            contradiction: None,
        };
    }
    let verdict_key_and_cache = (!ctx.check_plantable).then_some(gate).flatten().map(|g| {
        let key = super::bite_cache::compute_bite_verdict_key(ctx.root, g, bite);
        let cached = (!ctx.no_cache)
            .then(|| ctx.verdict_store.get(&key))
            .flatten();
        (g, key, cached)
    });
    if let Some((_, _, Some(_))) = &verdict_key_and_cache
        && !ctx.verdict_shadow
    {
        return BiteRunRecord {
            idx,
            outcome: BiteOutcome {
                gate: bite.gate.clone(),
                name: bite.name.clone(),
                fault_kind: String::from(bite.fault.kind()),
                passed: true,
                detail: String::from("cached bit"),
            },
            dur_ms: 0,
            cpu_secs: 0.0,
            exit_code: 0,
            silent_if_passed: ctx.silent_if_passed,
            contradiction: None,
        };
    }
    if !ctx.check_plantable
        && bite.mode == BiteMode::Fixture
        && let Some((g, key, cached)) = verdict_key_and_cache.as_ref()
    {
        let (mut outcome, dur_ms, cpu_secs, exit_code) =
            super::bite_cache::run_fixture_bite(bite, g, ctx.root, executor);
        let contradiction = super::bite_cache::record_or_verify_bite_verdict(
            ctx.verdict_store,
            key,
            g,
            bite,
            cached.as_ref(),
            &mut outcome,
            dur_ms,
            ctx.no_cache,
        );
        return BiteRunRecord {
            idx,
            outcome,
            dur_ms,
            cpu_secs,
            exit_code,
            silent_if_passed: ctx.silent_if_passed,
            contradiction,
        };
    }
    let lease = acquire_bite_slot(ctx.root, slot);
    let sandbox = &lease.path;
    let (cargo_target, persistent_target) =
        resolve_bite_cargo_target(ctx.root, sandbox, slot, lease.ephemeral);
    let (mut outcome, dur_ms, cpu_secs, exit_code) = if ctx.check_plantable {
        run_plantable_bite_in_slot(bite, ctx.root, sandbox, ctx.root_stamp)
    } else if let Some(g) = gate {
        run_gate_bite_in_slot(
            bite,
            g,
            ctx.setup,
            ctx.root,
            sandbox,
            ctx.root_stamp,
            &cargo_target,
            executor,
        )
    } else {
        (
            BiteOutcome {
                gate: bite.gate.clone(),
                name: bite.name.clone(),
                fault_kind: String::from(bite.fault.kind()),
                passed: false,
                detail: format!("gate '{}' not found in ratchet.toml", bite.gate),
            },
            0,
            0.0,
            1,
        )
    };
    if !ctx.check_plantable && (persistent_target || cargo_target.is_dir()) {
        scrub_cargo_target_artifacts_in_sandbox(&cargo_target, Some(sandbox), &bite.fault);
    }
    drop(lease);
    let contradiction = verdict_key_and_cache.as_ref().and_then(|(g, key, cached)| {
        super::bite_cache::record_or_verify_bite_verdict(
            ctx.verdict_store,
            key,
            g,
            bite,
            cached.as_ref(),
            &mut outcome,
            dur_ms,
            ctx.no_cache,
        )
    });
    BiteRunRecord {
        idx,
        outcome,
        dur_ms,
        cpu_secs,
        exit_code,
        silent_if_passed: ctx.silent_if_passed,
        contradiction,
    }
}

type IndexedBites<'a> = Vec<(usize, &'a BiteSpec, bool, bool)>;

#[allow(clippy::missing_errors_doc, clippy::cast_precision_loss)]
pub fn run_bites_with_options(
    config: &RatchetConfig,
    root: &Path,
    opts: &BiteOptions,
    executor: &dyn CommandExecutor,
) -> Result<BiteReport, String> {
    prune_dead_origin_bite_slots();
    let bites_cfg = load_bites_config(root)?;
    let setup = bites_cfg.setup;
    let bites = bites_cfg.bites;
    let pr_gates: BTreeSet<&str> = config
        .gates
        .iter()
        .filter(|g| matches!(g.tier.as_str(), "0" | "1"))
        .map(|g| g.name.as_str())
        .collect();
    let scope_to_pr_tiers = (opts.pull_request_gates || opts.changed) && opts.gates.is_empty();
    let mut filtered: Vec<BiteSpec> = bites
        .into_iter()
        .filter(|b| opts.gates.is_empty() || opts.gates.iter().any(|g| g == &b.gate))
        .filter(|b| !scope_to_pr_tiers || pr_gates.contains(b.gate.as_str()))
        .collect();
    let mut unchanged_plantable = Vec::new();
    if opts.changed || opts.only_changed {
        let (full, plant_only) = partition_changed_bites(
            config,
            &setup,
            filtered,
            root,
            opts.base.as_deref(),
            executor,
        );
        filtered = full;
        unchanged_plantable = plant_only;
    }
    if let Some((index, total)) = opts.shard {
        let weights = opts
            .timing
            .as_deref()
            .map(load_bite_timing_weights)
            .unwrap_or_default();
        let assigned = partition_bite_indices(&filtered, total, &weights);
        filtered = filtered
            .into_iter()
            .enumerate()
            .filter_map(|(i, b)| (assigned[i] == index).then_some(b))
            .collect();
        unchanged_plantable.clear();
    }
    if let Some(limit) = opts.limit {
        filtered.truncate(limit);
        unchanged_plantable.truncate(limit.saturating_sub(filtered.len()));
    }
    if opts.list_only {
        let outcomes = filtered
            .into_iter()
            .map(|b| BiteOutcome {
                gate: b.gate,
                name: b.name,
                fault_kind: String::from(b.fault.kind()),
                passed: true,
                detail: String::from("listed"),
            })
            .collect();
        return Ok(BiteReport {
            passed: true,
            outcomes,
            contradictions: Vec::new(),
        });
    }
    let root_stamp = compute_root_slot_stamp(root);
    let effective_no_cache =
        opts.no_cache || (opts.cache_dir.is_none() && !executor.supports_parallel());
    let verdict_store = super::bite_cache::open_bite_verdict_store(opts.cache_dir.as_deref());
    let gate_map: BTreeMap<&str, &GateConfig> =
        config.gates.iter().map(|g| (g.name.as_str(), g)).collect();
    let workers = if executor.supports_parallel() {
        opts.jobs
            .unwrap_or_else(|| std::thread::available_parallelism().map_or(1, |n| n.get().min(4)))
            .max(1)
    } else {
        1
    };
    let mut scheduled: IndexedBites<'_> =
        Vec::with_capacity(filtered.len() + unchanged_plantable.len());
    for (idx, bite) in filtered.iter().enumerate() {
        scheduled.push((idx, bite, opts.check_plantable, false));
    }
    let base_idx = filtered.len();
    for (offset, bite) in unchanged_plantable.iter().enumerate() {
        scheduled.push((base_idx + offset, bite, true, true));
    }
    let (parallel_items, alone_items): (IndexedBites<'_>, IndexedBites<'_>) = scheduled
        .into_iter()
        .partition(|&(_, b, plant_only, _)| !b.alone || plant_only);
    let mut records = Vec::with_capacity(parallel_items.len() + alone_items.len());
    if workers > 1 && parallel_items.len() > 1 {
        let next_idx = AtomicUsize::new(0);
        let pool_size = workers.min(parallel_items.len());
        let (tx, rx) = mpsc::channel();
        let stamp_ref = root_stamp.as_str();
        let store_ref = &verdict_store;
        std::thread::scope(|s| {
            for slot in 0..pool_size {
                let tx_w = tx.clone();
                let items_ref = &parallel_items;
                let gate_map_ref = &gate_map;
                let setup_ref = &setup;
                let next_ref = &next_idx;
                s.spawn(move || {
                    let sys = SystemExecutor;
                    loop {
                        let pos = next_ref.fetch_add(1, Ordering::Relaxed);
                        let Some(&(idx, bite, plant_mode, silent_pass)) = items_ref.get(pos) else {
                            break;
                        };
                        let gate = gate_map_ref.get(bite.gate.as_str()).copied();
                        let ctx = BiteExecCtx {
                            setup: setup_ref,
                            root,
                            root_stamp: stamp_ref,
                            check_plantable: plant_mode,
                            silent_if_passed: silent_pass,
                            verdict_store: store_ref,
                            verdict_shadow: opts.verdict_shadow,
                            no_cache: effective_no_cache,
                        };
                        let rec = execute_single_bite(idx, slot, bite, gate, &ctx, &sys);
                        let _ = tx_w.send(rec);
                    }
                });
            }
            drop(tx);
            for rec in rx {
                records.push(rec);
            }
        });
    } else {
        for &(idx, bite, plant_mode, silent_pass) in &parallel_items {
            let gate = gate_map.get(bite.gate.as_str()).copied();
            let ctx = BiteExecCtx {
                setup: &setup,
                root,
                root_stamp: &root_stamp,
                check_plantable: plant_mode,
                silent_if_passed: silent_pass,
                verdict_store: &verdict_store,
                verdict_shadow: opts.verdict_shadow,
                no_cache: effective_no_cache,
            };
            records.push(execute_single_bite(idx, 0, bite, gate, &ctx, executor));
        }
    }
    for &(idx, bite, plant_mode, silent_pass) in &alone_items {
        let gate = gate_map.get(bite.gate.as_str()).copied();
        let ctx = BiteExecCtx {
            setup: &setup,
            root,
            root_stamp: &root_stamp,
            check_plantable: plant_mode,
            silent_if_passed: silent_pass,
            verdict_store: &verdict_store,
            verdict_shadow: opts.verdict_shadow,
            no_cache: effective_no_cache,
        };
        records.push(execute_single_bite(idx, 0, bite, gate, &ctx, executor));
    }
    records.sort_by_key(|r| r.idx);
    let mut outcomes = Vec::with_capacity(records.len());
    let mut contradictions = Vec::new();
    let mut all_passed = true;
    for rec in records {
        if let Some(msg) = rec.contradiction {
            contradictions.push(msg);
        }
        if rec.silent_if_passed && rec.outcome.passed {
            continue;
        }
        if let Some(timing_path) = opts.timing.as_deref() {
            let mut fields = vec![
                (String::from("kind"), JsonValue::Str(String::from("fault"))),
                (
                    String::from("key"),
                    JsonValue::Str(format!("bite:{}/{}", rec.outcome.gate, rec.outcome.name)),
                ),
                (
                    String::from("gate"),
                    JsonValue::Str(rec.outcome.gate.clone()),
                ),
                (
                    String::from("bite"),
                    JsonValue::Str(rec.outcome.name.clone()),
                ),
                (
                    String::from("seconds"),
                    JsonValue::Float(format!("{:.3}", (rec.dur_ms as f64) / 1000.0)),
                ),
                (
                    String::from("cpu"),
                    JsonValue::Float(format!("{:.3}", rec.cpu_secs)),
                ),
                (
                    String::from("status"),
                    JsonValue::Str(String::from(if rec.outcome.passed {
                        "green"
                    } else {
                        "red"
                    })),
                ),
                (
                    String::from("exit"),
                    JsonValue::I64(i64::from(rec.exit_code)),
                ),
            ];
            fields.extend(crate::ci_ops::run_stamp(root, None));
            let _ = append_jsonl(timing_path, &JsonValue::Object(fields));
        }
        if !rec.outcome.passed {
            all_passed = false;
        }
        outcomes.push(rec.outcome);
    }
    Ok(BiteReport {
        passed: all_passed && contradictions.is_empty(),
        outcomes,
        contradictions,
    })
}

fn self_bite_git_init(dir: &Path) {
    let run = |args: &[&str]| {
        let _ = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "bite")
            .env("GIT_AUTHOR_EMAIL", "bite@example.invalid")
            .env("GIT_COMMITTER_NAME", "bite")
            .env("GIT_COMMITTER_EMAIL", "bite@example.invalid")
            .output();
    };
    run(&["init", "-q", "-b", "main"]);
    run(&["add", "-A"]);
    run(&["commit", "-q", "--no-gpg-sign", "-m", "feat(core): clean"]);
}

#[must_use]
pub fn run_self_bites() -> BiteReport {
    let mut outcomes = Vec::new();

    let commits_bit = subject_faults("feat(core): add gate").is_empty()
        && !subject_faults("fixed stuff.").is_empty();
    outcomes.push(BiteOutcome {
        gate: String::from("commits"),
        name: String::from("bad commit subject"),
        fault_kind: String::from("self"),
        passed: commits_bit,
        detail: String::from(if commits_bit { "bites" } else { "did not bite" }),
    });

    let clean_wf = "name: ci\non: [push]\npermissions:\n  contents: read\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@fbc6f3992d24b796d5a048ff273f7fcc4a7b6c09 # v5\n";
    let bad_wf = clean_wf.replace("@fbc6f3992d24b796d5a048ff273f7fcc4a7b6c09 # v5", "@v5");
    let pins_bit = check_workflow(".github/workflows/ci.yml", clean_wf).is_empty()
        && !check_workflow(".github/workflows/ci.yml", &bad_wf).is_empty();
    outcomes.push(BiteOutcome {
        gate: String::from("pins"),
        name: String::from("unpinned action"),
        fault_kind: String::from("self"),
        passed: pins_bit,
        detail: String::from(if pins_bit { "bites" } else { "did not bite" }),
    });

    let sandbox = make_temp_sandbox("self");
    let _ = fs::create_dir_all(sandbox.join("src"));
    let _ = fs::write(sandbox.join("src/a.py"), "def f(a, b):\n    return a + b\n");
    let _ = fs::write(
        sandbox.join("GLOSSARY.md"),
        "# Glossary\n\n**Customer**: Who buys.\n_Avoid_: client\n",
    );
    let _ = fs::write(sandbox.join("README.md"), "# Demo\n\nThe customer pays.\n");
    let _ = fs::write(
        sandbox.join("flags.toml"),
        "[[flag]]\nkey = \"dark\"\nowner = \"core\"\ndefault = false\nremove-by = 2999-01-01\nreason = \"dark\"\n",
    );
    self_bite_git_init(&sandbox);

    let marker_opts = DiffGateOptions {
        base: Some(String::from("HEAD")),
        ..DiffGateOptions::default()
    };
    let clean_markers = run_markers(&sandbox, &marker_opts).passed;
    let _ = fs::write(
        sandbox.join("src/a.py"),
        "def f(a, b):\n    return a + b  # TODO later\n",
    );
    let faulty_markers = !run_markers(&sandbox, &marker_opts).passed;
    let markers_bit = clean_markers && faulty_markers;
    outcomes.push(BiteOutcome {
        gate: String::from("markers"),
        name: String::from("planted TODO marker"),
        fault_kind: String::from("self"),
        passed: markers_bit,
        detail: String::from(if markers_bit { "bites" } else { "did not bite" }),
    });

    let clean_prose = run_prose(&sandbox, Some("HEAD")).passed;
    let _ = fs::write(sandbox.join("README.md"), "# Demo\n\nThe client pays.\n");
    let faulty_prose = !run_prose(&sandbox, Some("HEAD")).passed;
    let prose_bit = clean_prose && faulty_prose;
    outcomes.push(BiteOutcome {
        gate: String::from("prose"),
        name: String::from("avoided glossary word"),
        fault_kind: String::from("self"),
        passed: prose_bit,
        detail: String::from(if prose_bit { "bites" } else { "did not bite" }),
    });

    let flag_opts = FlagsOptions {
        expired: true,
        ..FlagsOptions::default()
    };
    let clean_flags = run_flags(&sandbox, &flag_opts).passed;
    let _ = fs::write(
        sandbox.join("flags.toml"),
        "[[flag]]\nkey = \"dark\"\nowner = \"core\"\ndefault = false\nremove-by = 2000-01-01\nreason = \"overdue\"\n",
    );
    let faulty_flags = !run_flags(&sandbox, &flag_opts).passed;
    let flags_bit = clean_flags && faulty_flags;
    outcomes.push(BiteOutcome {
        gate: String::from("flags"),
        name: String::from("overdue feature flag"),
        fault_kind: String::from("self"),
        passed: flags_bit,
        detail: String::from(if flags_bit { "bites" } else { "did not bite" }),
    });

    let shadow_cache = sandbox.join("verdict-cache");
    let shadow_store = crate::verdict_cache::VerdictStore::with_max_bytes(shadow_cache, None);
    let shadow_key =
        crate::verdict_cache::compute_verdict_key(&crate::verdict_cache::VerdictKeyInput {
            gate_id: "self-bite",
            command: &[String::from("false")],
            tool_digests: &[],
            env_vars: &[],
            input_cone: &[(String::from("src/a.py"), String::from("poison"))],
        });
    let poisoned = crate::verdict_cache::VerdictRecord {
        schema_version: crate::verdict_cache::VERDICT_SCHEMA_VERSION,
        key: shadow_key.clone(),
        gate_id: String::from("self-bite"),
        command: String::from("false"),
        passed: true,
        exit_code: 0,
        duration_ms: 1,
        stdout: String::new(),
        stderr: String::new(),
        recorded_at_secs: 0,
    };
    let recorded = shadow_store.record_pass(&poisoned);
    let shadow_check =
        crate::verdict_cache::check_shadow_contradiction(&shadow_store, &poisoned, 1);
    let shadow_bit = recorded
        && shadow_check.contradiction
        && shadow_check
            .report
            .as_deref()
            .is_some_and(|r| r.contains("CONTRADICTION:"))
        && shadow_store.get(&shadow_key).is_none();
    outcomes.push(BiteOutcome {
        gate: String::from("verdict-shadow"),
        name: String::from("poisoned cache verdict"),
        fault_kind: String::from("self"),
        passed: shadow_bit,
        detail: String::from(if shadow_bit { "bites" } else { "did not bite" }),
    });

    let waivers_dir = sandbox.join("waivers");
    let _ = fs::create_dir_all(&waivers_dir);
    let _ = fs::write(
        waivers_dir.join("sample.rs"),
        "// ratchet:waive lint expires: 2020-01-01 (#1) -- expired self-bite\n",
    );
    let waivers_out = crate::gates::run_waivers(&waivers_dir, &DiffGateOptions::default());
    outcomes.push(BiteOutcome {
        gate: String::from("waivers"),
        name: String::from("expired waiver tag"),
        fault_kind: String::from("self"),
        passed: !waivers_out.passed,
        detail: String::from(["bites", "did not bite"][usize::from(waivers_out.passed)]),
    });

    let docs_plan = crate::ci_plan::plan_ci(
        &sandbox,
        &crate::ci_plan::CiPlanOptions {
            changed_override: Some(vec![String::from("docs/guide.md")]),
            ..crate::ci_plan::CiPlanOptions::default()
        },
    );
    let code_plan = crate::ci_plan::plan_ci(
        &sandbox,
        &crate::ci_plan::CiPlanOptions {
            changed_override: Some(vec![String::from("crates/a/src/lib.rs")]),
            ..crate::ci_plan::CiPlanOptions::default()
        },
    );
    let ci_plan_bit = docs_plan.docs_only
        && !docs_plan.scopes.run_rust
        && !docs_plan.mutation.run
        && code_plan.scopes.run_rust
        && code_plan.mutation.run;
    outcomes.push(BiteOutcome {
        gate: String::from("ci-plan"),
        name: String::from("scope-skip on docs vs rust"),
        fault_kind: String::from("self"),
        passed: ci_plan_bit,
        detail: String::from(["did not bite", "bites"][usize::from(ci_plan_bit)]),
    });

    let cov_dir = sandbox.join("unmapped-cov");
    let _ = fs::create_dir_all(cov_dir.join("tests"));
    let _ = fs::write(cov_dir.join("tests/test_orphan.py"), "def test_o(): pass\n");
    self_bite_git_init(&cov_dir);
    let cov_rep = crate::quality_ops::run_changed_tests(
        &cov_dir,
        &crate::quality_ops::ChangedTestsOptions {
            base: Some(String::from("HEAD")),
            list_only: true,
            check_coverage: true,
            max_unmapped: Some(0),
            ..crate::quality_ops::ChangedTestsOptions::default()
        },
    );
    outcomes.push(BiteOutcome {
        gate: String::from("changed-tests-coverage"),
        name: String::from("unmapped test ceiling"),
        fault_kind: String::from("self"),
        passed: !cov_rep.ok,
        detail: String::from(["bites", "did not bite"][usize::from(cov_rep.ok)]),
    });

    run_r32_self_bites(&sandbox, &mut outcomes);

    let _ = fs::remove_dir_all(&sandbox);
    let passed = outcomes.iter().all(|o| o.passed);
    BiteReport {
        passed,
        outcomes,
        contradictions: Vec::new(),
    }
}

fn run_r32_self_bites(sandbox: &Path, outcomes: &mut Vec<BiteOutcome>) {
    let av_rs = "#[test]\nfn zero_a() { let _x = 1; }\n\
#[test]\nfn cond_a() { if let Some(v) = Some(1) { assert_eq!(v, 1); } }\n\
#[test]\nfn bare_e() { let r: Result<i32, &str> = Err(\"e\"); assert!(r.is_err()); }\n\
#[test]\nfn sleep_a() { std::thread::sleep(std::time::Duration::from_millis(1)); assert_eq!(1, 1); }\n\
#[test]\nfn disc_a() { let _ = verify_ok(); assert_eq!(1, 2); }\n";
    let ts_sample = "test('sc', () => { try { work(); } catch (e) {} expect(1).toBe(2); });\n";
    let av_f = crate::quality_ops::antitautology_ext::check_brace_tautologies_upgraded(
        "tests/av.rs",
        av_rs,
        &[],
    );
    let ts_findings = crate::quality_ops::antitautology_ext::check_brace_tautologies_upgraded(
        "tests/av.test.ts",
        ts_sample,
        &[],
    );
    let av_bit = av_f
        .iter()
        .any(|f| f.kind == crate::quality_ops::KIND_ZERO_ASSERTION)
        && av_f
            .iter()
            .any(|f| f.kind == crate::quality_ops::KIND_VACUOUS_CONDITION)
        && av_f
            .iter()
            .any(|f| f.kind == crate::quality_ops::KIND_WEAK_ASSERTION)
        && av_f
            .iter()
            .any(|f| f.kind == crate::quality_ops::KIND_SLEEP_IN_TEST)
        && av_f
            .iter()
            .any(|f| f.kind == crate::quality_ops::KIND_DISCARDED_VERDICT)
        && ts_findings
            .iter()
            .any(|f| f.kind == crate::quality_ops::KIND_SILENT_CATCH);
    outcomes.push(BiteOutcome {
        gate: String::from("anti-vacuity"),
        name: String::from("vacuous tests across kinds"),
        fault_kind: String::from("self"),
        passed: av_bit,
        detail: String::from(["did not bite", "bites"][usize::from(av_bit)]),
    });

    let fa_dir = sandbox.join("formal-honesty");
    let _ = fs::create_dir_all(fa_dir.join("formal/lean"));
    let _ = fs::create_dir_all(fa_dir.join("symbolic/src"));
    let _ = fs::create_dir_all(fa_dir.join("fuzz/fuzz_targets"));
    let _ = fs::write(
        fa_dir.join("formal/lean/T.lean"),
        "theorem bad : 1 = 1 := rfl\ntheorem bad_witness : 1 = 1 := by rfl\n",
    );
    let _ = fs::write(
        fa_dir.join("symbolic/src/lib.rs"),
        "#[kani::requires(x > 0)]\nfn f(x: u8) -> u8 { x }\n\
#[kani::proof_for_contract(f)]\nfn p() { let _ = f(1); kani::cover!(true, \"ok\"); }\n",
    );
    let _ = fs::write(
        fa_dir.join("fuzz/fuzz_targets/ft.rs"),
        "fuzz_target!(|data: &[u8]| { let _ = data; });\n",
    );
    let _ = fs::write(
        fa_dir.join("formal/manifest.toml"),
        "[[lean_proof]]\nname = \"t\"\nroot = \"formal/lean/T.lean\"\nsources = [\"formal/lean/T.lean\"]\ntheorems = [\"bad\", \"bad_witness\"]\nwitness_theorems = [\"bad_witness\"]\n",
    );
    let fa_rep = crate::formal::run_formal_audit(
        &fa_dir,
        &crate::formal::AuditOptions::default(),
        &SystemExecutor,
    );
    let fa_bit = !fa_rep.passed
        && fa_rep.findings.iter().any(|f| f.check == "lean-escape")
        && fa_rep
            .findings
            .iter()
            .any(|f| f.check == "kani-one-sided-contract")
        && fa_rep.findings.iter().any(|f| f.check == "fuzz-panic-only");
    outcomes.push(BiteOutcome {
        gate: String::from("formal-audit-honesty"),
        name: String::from("lean rfl, one-sided kani, panic-only fuzz"),
        fault_kind: String::from("self"),
        passed: fa_bit,
        detail: String::from(["did not bite", "bites"][usize::from(fa_bit)]),
    });

    run_diff_ratchet_self_bite(sandbox, outcomes);
}

fn run_diff_ratchet_self_bite(sandbox: &Path, outcomes: &mut Vec<BiteOutcome>) {
    let dr_dir = sandbox.join("diff-ratchet");
    let _ = fs::create_dir_all(&dr_dir);
    let _ = fs::write(
        dr_dir.join("base.json"),
        "[{\"rule\":\"r1\",\"file\":\"src/a.rs\",\"definition\":\"fn_a\",\"line\":1}]\n",
    );
    let _ = fs::write(
        dr_dir.join("head_mask.json"),
        "[{\"rule\":\"r1\",\"file\":\"src/b.rs\",\"definition\":\"fn_b\",\"line\":1}]\n",
    );
    let _ = fs::write(
        dr_dir.join("head_shift.json"),
        "[{\"rule\":\"r1\",\"file\":\"src/a.rs\",\"definition\":\"fn_a\",\"line\":42}]\n",
    );
    let mask_rep = crate::gates::run_diff_ratchet(
        &dr_dir,
        &crate::gates::DiffRatchetOptions {
            base_json: Some(PathBuf::from("base.json")),
            head_json: Some(PathBuf::from("head_mask.json")),
            ..crate::gates::DiffRatchetOptions::default()
        },
    );
    let shift_rep = crate::gates::run_diff_ratchet(
        &dr_dir,
        &crate::gates::DiffRatchetOptions {
            base_json: Some(PathBuf::from("base.json")),
            head_json: Some(PathBuf::from("head_shift.json")),
            ..crate::gates::DiffRatchetOptions::default()
        },
    );
    let dr_bit = mask_rep.exit_code == 1 && shift_rep.exit_code == 0;
    outcomes.push(BiteOutcome {
        gate: String::from("diff-ratchet"),
        name: String::from("cross-file credit masking vs line shift"),
        fault_kind: String::from("self"),
        passed: dr_bit,
        detail: String::from(["did not bite", "bites"][usize::from(dr_bit)]),
    });
}

pub(super) fn format_bite_output_tail(combined: &str) -> String {
    const MAX_LINES: usize = 5;
    const MAX_CHARS: usize = 240;
    let non_empty: Vec<&str> = combined
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if non_empty.is_empty() {
        return String::new();
    }
    let start = non_empty.len().saturating_sub(MAX_LINES);
    let joined = non_empty[start..].join(" | ");
    let mut clipped: String = joined.chars().take(MAX_CHARS).collect();
    if joined.chars().count() > MAX_CHARS {
        clipped.push_str("...");
    }
    format!(" (output tail: {clipped})")
}

pub(super) fn evaluate_bite_output(
    bite: &BiteSpec,
    exit_code: i32,
    combined: &str,
) -> (bool, String) {
    if exit_code == 0 {
        return (
            false,
            String::from("gate passed on planted fault (did not bite)"),
        );
    }
    for forbidden in &bite.forbid {
        if combined.contains(forbidden.as_str()) {
            return (
                false,
                format!("output matched forbidden pattern '{forbidden}'"),
            );
        }
    }
    for expected in &bite.expect {
        if !combined.contains(expected.as_str()) {
            if !bite.allow_crash
                && (combined.contains("Traceback (most recent call last)")
                    || combined.contains("panicked at"))
            {
                return (
                    false,
                    String::from("gate crashed instead of emitting expected diagnostic"),
                );
            }
            let tail = format_bite_output_tail(combined);
            return (
                false,
                format!("output missing expected diagnostic '{expected}'{tail}"),
            );
        }
    }
    (true, format!("bit with exit code {exit_code}"))
}
