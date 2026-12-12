use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use super::common::{GateOutcome, THRESHOLDS_PATH, base_commit, git_raw, git_show, read_text_file};
use crate::toml::{TomlValue, parse_toml};

const CEILINGS_PREFIX: &str = "ceilings.";
const ADRS_DIR: &str = "docs/adr";
const MOVED_KEYS: [(&str, &str); 2] = [
    ("ceilings.change.files", "ceilings.change.product_files"),
    ("ceilings.change.lines", "ceilings.change.product_lines"),
];

pub struct LoweredOptions {
    pub base: Option<String>,
    pub file: String,
}

impl Default for LoweredOptions {
    fn default() -> Self {
        Self {
            base: None,
            file: String::from(THRESHOLDS_PATH),
        }
    }
}

#[derive(Clone, Copy)]
enum MetricValue {
    Bool(bool),
    Num(f64),
}

impl MetricValue {
    fn show(self) -> String {
        match self {
            Self::Bool(b) => String::from(if b { "true" } else { "false" }),
            Self::Num(n) => {
                if n.fract() == 0.0 {
                    format!("{n:.1}")
                } else {
                    format!("{n}")
                }
            }
        }
    }
}

#[allow(clippy::cast_precision_loss)]
fn flatten_table(
    table: &BTreeMap<String, TomlValue>,
    prefix: &str,
    out: &mut BTreeMap<String, MetricValue>,
) {
    for (key, value) in table {
        let name = if prefix.is_empty() {
            key.clone()
        } else {
            format!("{prefix}.{key}")
        };
        match value {
            TomlValue::Table(sub) => flatten_table(sub, &name, out),
            TomlValue::Bool(b) => {
                out.insert(name, MetricValue::Bool(*b));
            }
            TomlValue::Int(n) => {
                out.insert(name, MetricValue::Num(*n as f64));
            }
            TomlValue::Float(f) => {
                out.insert(name, MetricValue::Num(*f));
            }
            TomlValue::Str(_) | TomlValue::Array(_) => {}
        }
    }
}

fn flatten_toml(text: &str) -> Result<BTreeMap<String, MetricValue>, String> {
    let parsed = parse_toml(text).map_err(|err| err.to_string())?;
    let mut flat = BTreeMap::new();
    flatten_table(&parsed, "", &mut flat);
    Ok(flat)
}

fn apply_renames(
    before: &BTreeMap<String, MetricValue>,
    after: &BTreeMap<String, MetricValue>,
) -> BTreeMap<String, MetricValue> {
    let mut moved = before.clone();
    for (old, new) in MOVED_KEYS {
        if moved.contains_key(old)
            && !after.contains_key(old)
            && after.contains_key(new)
            && !moved.contains_key(new)
            && let Some(val) = moved.remove(old)
        {
            moved.insert(String::from(new), val);
        }
    }
    moved
}

struct Loosening {
    key: String,
    old: MetricValue,
    new: Option<MetricValue>,
    message: String,
}

fn find_loosenings(
    before: &BTreeMap<String, MetricValue>,
    after: &BTreeMap<String, MetricValue>,
) -> Vec<Loosening> {
    let aligned = apply_renames(before, after);
    let mut found = Vec::new();
    for (key, &old) in &aligned {
        let Some(&new) = after.get(key) else {
            found.push(Loosening {
                key: key.clone(),
                old,
                new: None,
                message: format!("{key}: removed (was {})", old.show()),
            });
            continue;
        };
        match (old, new) {
            (MetricValue::Bool(_), MetricValue::Num(_)) => {
                found.push(Loosening {
                    key: key.clone(),
                    old,
                    new: Some(new),
                    message: format!("{key}: changed from a boolean to a number"),
                });
            }
            (MetricValue::Num(_), MetricValue::Bool(_)) => {
                found.push(Loosening {
                    key: key.clone(),
                    old,
                    new: Some(new),
                    message: format!("{key}: changed from a number to a boolean"),
                });
            }
            (MetricValue::Bool(true), MetricValue::Bool(false)) => {
                found.push(Loosening {
                    key: key.clone(),
                    old,
                    new: Some(new),
                    message: format!("{key}: turned off"),
                });
            }
            (MetricValue::Num(o), MetricValue::Num(n)) => {
                if key.starts_with(CEILINGS_PREFIX) && n > o {
                    found.push(Loosening {
                        key: key.clone(),
                        old,
                        new: Some(new),
                        message: format!(
                            "{key}: ceiling raised from {} to {}",
                            old.show(),
                            new.show()
                        ),
                    });
                } else if !key.starts_with(CEILINGS_PREFIX) && n < o {
                    found.push(Loosening {
                        key: key.clone(),
                        old,
                        new: Some(new),
                        message: format!("{key}: lowered from {} to {}", old.show(), new.show()),
                    });
                }
            }
            (MetricValue::Bool(_), MetricValue::Bool(_)) => {}
        }
    }
    found
}

fn spell_value(token: &str) -> Option<String> {
    if matches!(token, "removed" | "true" | "false") {
        return Some(token.to_owned());
    }
    let n = token.parse::<f64>().ok()?;
    Some(MetricValue::Num(n).show())
}

fn parse_relaxes_line(line: &str) -> Option<(String, String, String)> {
    let trimmed = line.trim_start_matches(|c: char| !c.is_alphanumeric() && c != '_');
    let rest = trimmed.strip_prefix("Relaxes:")?.trim();
    let parts: Vec<&str> = rest.split_whitespace().collect();
    if parts.len() != 5 || parts[1] != "from" || parts[3] != "to" {
        return None;
    }
    let old = spell_value(parts[2])?;
    let new = spell_value(parts[4])?;
    Some((parts[0].to_owned(), old, new))
}

fn adr_relaxations(root: &Path, base: &str) -> BTreeMap<(String, String, String), String> {
    let mut named = BTreeMap::new();
    let dir = root.join(ADRS_DIR);
    let Ok(entries) = fs::read_dir(&dir) else {
        return named;
    };
    let mut paths: Vec<_> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "md"))
        .collect();
    paths.sort();
    for adr in paths {
        let relative = adr
            .strip_prefix(root)
            .unwrap_or(&adr)
            .to_string_lossy()
            .replace('\\', "/");
        let prev = git_show(root, base, &relative).unwrap_or_default();
        let mut held: BTreeMap<&str, usize> = BTreeMap::new();
        for line in prev.lines() {
            *held.entry(line).or_insert(0) += 1;
        }
        let current = read_text_file(&adr).unwrap_or_default();
        for line in current.lines() {
            if let Some(count) = held.get_mut(line)
                && *count > 0
            {
                *count -= 1;
                continue;
            }
            if let Some(key) = parse_relaxes_line(line) {
                named.insert(key, relative.clone());
            }
        }
    }
    named
}

fn forgotten_keys(
    root: &Path,
    base: &str,
    file: &str,
    wanted: &BTreeSet<String>,
) -> BTreeMap<String, MetricValue> {
    let mut found = BTreeMap::new();
    let listed = git_raw(root, &["log", "--format=%H", base, "--", file]).unwrap_or_default();
    for commit in listed.split_whitespace() {
        let Some(text) = git_show(root, commit, file) else {
            continue;
        };
        let Ok(flat) = flatten_toml(&text) else {
            continue;
        };
        for key in wanted {
            if !found.contains_key(key)
                && let Some(&val) = flat.get(key)
            {
                found.insert(key.clone(), val);
            }
        }
        if found.len() == wanted.len() {
            break;
        }
    }
    found
}

#[must_use]
pub fn run_ratchet_lowered(root: &Path, options: &LoweredOptions) -> GateOutcome {
    let current_path = root.join(&options.file);
    let Some(current_text) = read_text_file(&current_path) else {
        return GateOutcome {
            gate: String::from("ratchet-lowered"),
            passed: false,
            lines: vec![format!("{}: missing", options.file)],
            summary: None,
        };
    };
    let Some(base) = base_commit(root, options.base.as_deref()) else {
        return GateOutcome {
            gate: String::from("ratchet-lowered"),
            passed: true,
            lines: Vec::new(),
            summary: Some(format!(
                "ratchet-lowered: no base commit yet; {} accepted as is",
                options.file
            )),
        };
    };
    let Some(previous_text) = git_show(root, &base, &options.file) else {
        let short: String = base.chars().take(12).collect();
        return GateOutcome {
            gate: String::from("ratchet-lowered"),
            passed: true,
            lines: Vec::new(),
            summary: Some(format!(
                "ratchet-lowered: {} is new at {short}; accepted as is",
                options.file
            )),
        };
    };
    let mut before = match flatten_toml(&previous_text) {
        Ok(flat) => flat,
        Err(err) => {
            return GateOutcome::report(
                "ratchet-lowered",
                vec![format!("{}: merge base parse error: {err}", options.file)],
                Some(&base),
            );
        }
    };
    let after = match flatten_toml(&current_text) {
        Ok(flat) => flat,
        Err(err) => {
            return GateOutcome::report(
                "ratchet-lowered",
                vec![format!("{}: parse error: {err}", options.file)],
                Some(&base),
            );
        }
    };
    let absent: BTreeSet<String> = after
        .keys()
        .filter(|k| !before.contains_key(*k))
        .cloned()
        .collect();
    if !absent.is_empty() {
        for (k, v) in forgotten_keys(root, &base, &options.file, &absent) {
            before.entry(k).or_insert(v);
        }
    }
    let relaxations = adr_relaxations(root, &base);
    let mut notes = Vec::new();
    let mut problems = Vec::new();
    for item in find_loosenings(&before, &after) {
        let new_named = item
            .new
            .map_or_else(|| String::from("removed"), MetricValue::show);
        let lookup = (item.key, item.old.show(), new_named);
        if let Some(adr) = relaxations.get(&lookup) {
            notes.push(format!("{}, relaxed by {adr}", item.message));
        } else {
            problems.push(item.message);
        }
    }
    let mut outcome = GateOutcome::report("ratchet-lowered", problems, Some(&base));
    if !notes.is_empty() {
        notes.extend(outcome.lines);
        outcome.lines = notes;
    }
    outcome
}
