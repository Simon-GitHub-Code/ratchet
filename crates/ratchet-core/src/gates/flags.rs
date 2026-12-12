use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::common::{
    GateOutcome, SimpleDate, base_commit, git_show, read_text_file, tracked_paths,
};
use crate::toml::{TomlValue, parse_toml};

pub const FLAGS_FILE: &str = "flags.toml";
const MIN_REASON_LEN: usize = 20;
const DATE_MARKER: &str = "__ratchet_toml_date__:";

#[derive(Default)]
pub struct FlagsOptions {
    pub base: Option<String>,
    pub used_in: Vec<String>,
    pub expired: bool,
    pub changed: bool,
    pub temporary: bool,
    pub today: Option<SimpleDate>,
}

#[derive(PartialEq)]
struct FlagEntry {
    raw: BTreeMap<String, TomlValue>,
}

impl FlagEntry {
    fn display_key(&self) -> String {
        match self.raw.get("key") {
            Some(TomlValue::Str(s)) => s.clone(),
            Some(other) => format!("{other:?}"),
            None => String::from("<no key>"),
        }
    }

    fn remove_by_date(&self) -> Option<SimpleDate> {
        let s = self.raw.get("remove-by")?.as_str()?;
        let iso = s.strip_prefix(DATE_MARKER)?;
        SimpleDate::parse_iso(iso)
    }
}

fn preprocess_bare_dates(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut in_multiline: Option<&str> = None;
    for line in src.split_inclusive('\n') {
        if let Some(delim) = in_multiline {
            if line.contains(delim) {
                in_multiline = None;
            }
            out.push_str(line);
            continue;
        }
        let trimmed = line.trim_start();
        if !trimmed.starts_with('#') && !trimmed.starts_with('[') {
            if trimmed.contains("\"\"\"") && trimmed.matches("\"\"\"").count() % 2 == 1 {
                in_multiline = Some("\"\"\"");
                out.push_str(line);
                continue;
            }
            if trimmed.contains("'''") && trimmed.matches("'''").count() % 2 == 1 {
                in_multiline = Some("'''");
                out.push_str(line);
                continue;
            }
            if let Some(eq_idx) = line.find('=') {
                let lhs = &line[..=eq_idx];
                let rhs = &line[eq_idx + 1..];
                let (val_part, comment_part) = match rhs.find('#') {
                    Some(c) => (&rhs[..c], &rhs[c..]),
                    None => (rhs, ""),
                };
                let val_trimmed = val_part.trim();
                if SimpleDate::parse_iso(val_trimmed).is_some() {
                    let trailing_nl = if comment_part.is_empty() && line.ends_with('\n') {
                        "\n"
                    } else {
                        ""
                    };
                    out.push_str(lhs);
                    out.push_str(" \"");
                    out.push_str(DATE_MARKER);
                    out.push_str(val_trimmed);
                    out.push('"');
                    if comment_part.is_empty() {
                        out.push_str(trailing_nl);
                    } else {
                        out.push(' ');
                        out.push_str(comment_part);
                    }
                    continue;
                }
            }
        }
        out.push_str(line);
    }
    out
}

fn parse_flags(text: &str) -> (Vec<FlagEntry>, Vec<String>) {
    let normalized = preprocess_bare_dates(text);
    let data = match parse_toml(&normalized) {
        Ok(map) => map,
        Err(err) => {
            return (
                Vec::new(),
                vec![format!("{FLAGS_FILE}: does not parse: {err}")],
            );
        }
    };
    let Some(entries_val) = data.get("flag") else {
        return (Vec::new(), Vec::new());
    };
    let Some(items) = entries_val.as_array() else {
        return (
            Vec::new(),
            vec![format!(
                "{FLAGS_FILE}: 'flag' is not an array of tables; write [[flag]]"
            )],
        );
    };
    let entries = items
        .iter()
        .filter_map(TomlValue::as_table)
        .map(|tbl| FlagEntry { raw: tbl.clone() })
        .collect();
    (entries, Vec::new())
}

fn valid_flag_key(key: &str) -> bool {
    let bytes = key.as_bytes();
    if bytes.is_empty() || !bytes[0].is_ascii_lowercase() {
        return false;
    }
    let mut prev_sep = false;
    for &b in &bytes[1..] {
        if b.is_ascii_lowercase() || b.is_ascii_digit() {
            prev_sep = false;
        } else if matches!(b, b'.' | b'_' | b'-') {
            if prev_sep {
                return false;
            }
            prev_sep = true;
        } else {
            return false;
        }
    }
    !prev_sep
}

fn check_shape(flag: &FlagEntry) -> Vec<String> {
    let mut problems = Vec::new();
    let key_ok = flag
        .raw
        .get("key")
        .and_then(TomlValue::as_str)
        .is_some_and(valid_flag_key);
    if !key_ok {
        problems.push(String::from(
            "key is missing or is not lower-case words joined by . _ or -",
        ));
    }
    let owner_ok = flag
        .raw
        .get("owner")
        .and_then(TomlValue::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    if !owner_ok {
        problems.push(String::from("owner is missing"));
    }
    if flag
        .raw
        .get("default")
        .and_then(TomlValue::as_bool)
        .is_none()
    {
        problems.push(String::from("default is missing or is not true or false"));
    }
    let reason_ok = flag
        .raw
        .get("reason")
        .and_then(TomlValue::as_str)
        .is_some_and(|s| s.trim().chars().count() >= MIN_REASON_LEN);
    if !reason_ok {
        problems.push(format!(
            "reason is missing or under {MIN_REASON_LEN} characters"
        ));
    }
    let dated = flag.remove_by_date().is_some();
    let permanent = flag
        .raw
        .get("permanent")
        .and_then(TomlValue::as_bool)
        .unwrap_or(false);
    if dated == permanent {
        problems.push(String::from(
            "needs exactly one of remove-by = <date> and permanent = true",
        ));
    }
    let label = flag.display_key();
    problems
        .into_iter()
        .map(|p| format!("{FLAGS_FILE}: flag '{label}': {p}"))
        .collect()
}

fn check_duplicates(flags: &[FlagEntry]) -> Vec<String> {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for flag in flags {
        *counts.entry(flag.display_key()).or_insert(0) += 1;
    }
    counts
        .into_iter()
        .filter(|(_, count)| *count > 1)
        .map(|(key, count)| format!("{FLAGS_FILE}: flag '{key}': declared {count} times"))
        .collect()
}

fn check_born_on(flags: &[FlagEntry], before: &[FlagEntry]) -> Vec<String> {
    let known: BTreeSet<String> = before.iter().map(FlagEntry::display_key).collect();
    let mut problems = Vec::new();
    for flag in flags {
        let key = flag.display_key();
        let default_on = flag
            .raw
            .get("default")
            .and_then(TomlValue::as_bool)
            .unwrap_or(false);
        if !known.contains(&key) && default_on {
            problems.push(format!(
                "{FLAGS_FILE}: flag '{key}': a new flag defaults to false, so the change ships off"
            ));
        }
    }
    problems
}

fn check_unused(root: &Path, flags: &[FlagEntry], directories: &[String]) -> Vec<String> {
    if directories.is_empty() {
        return Vec::new();
    }
    let prefixes: Vec<String> = directories
        .iter()
        .map(|d| format!("{}/", d.trim_end_matches('/')))
        .collect();
    let texts: Vec<String> = tracked_paths(root)
        .into_iter()
        .filter(|path| prefixes.iter().any(|pref| path.starts_with(pref)))
        .filter_map(|path| read_text_file(&root.join(path)))
        .collect();
    let dir_list = directories.join(", ");
    flags
        .iter()
        .filter_map(|flag| {
            let key = flag.display_key();
            if texts.iter().any(|text| text.contains(&key)) {
                None
            } else {
                Some(format!(
                    "{FLAGS_FILE}: flag '{key}': no file under {dir_list} names it; remove the entry with the code"
                ))
            }
        })
        .collect()
}

fn check_expired(flags: &[FlagEntry], today: SimpleDate) -> Vec<String> {
    flags
        .iter()
        .filter_map(|flag| {
            let due = flag.remove_by_date()?;
            if due < today {
                Some(format!(
                    "{FLAGS_FILE}: flag '{}': remove-by {due} has passed; remove the flag and the branch it guards, or move the date in a change that says why",
                    flag.display_key()
                ))
            } else {
                None
            }
        })
        .collect()
}

fn listing_outcome(gate: &str, mut keys: Vec<String>, parse_problems: &[String]) -> GateOutcome {
    keys.sort();
    GateOutcome {
        gate: String::from(gate),
        passed: parse_problems.is_empty(),
        lines: keys,
        summary: None,
    }
}

#[must_use]
pub fn run_flags(root: &Path, options: &FlagsOptions) -> GateOutcome {
    let Some(text) = read_text_file(&root.join(FLAGS_FILE)) else {
        return GateOutcome::report(
            "flags",
            vec![format!(
                "{FLAGS_FILE}: missing; an empty file declares no flags"
            )],
            None,
        );
    };
    let (flags, mut problems) = parse_flags(&text);
    if options.expired {
        let today = options.today.unwrap_or_else(SimpleDate::today_utc);
        problems.extend(check_expired(&flags, today));
        return GateOutcome::report("flags-expired", problems, None);
    }
    if options.temporary {
        let keys: Vec<String> = flags
            .iter()
            .filter(|f| f.remove_by_date().is_some())
            .map(FlagEntry::display_key)
            .collect();
        return listing_outcome("flags", keys, &problems);
    }
    let base = base_commit(root, options.base.as_deref());
    let before = base
        .as_deref()
        .and_then(|rev| git_show(root, rev, FLAGS_FILE))
        .map(|prev| parse_flags(&prev).0)
        .unwrap_or_default();
    if options.changed {
        let keys: Vec<String> = flags
            .iter()
            .filter(|f| !before.contains(f))
            .map(FlagEntry::display_key)
            .collect();
        return listing_outcome("flags", keys, &problems);
    }
    for flag in &flags {
        problems.extend(check_shape(flag));
    }
    problems.extend(check_duplicates(&flags));
    problems.extend(check_born_on(&flags, &before));
    problems.extend(check_unused(root, &flags, &options.used_in));
    GateOutcome::report("flags", problems, base.as_deref())
}
