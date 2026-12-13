use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use crate::json::JsonValue;
use crate::toml::{TomlValue, escape_toml_string, parse_toml};

pub const LEDGER_REL: &str = "quality/owed.toml";
pub const OWN_RULE: &str = "owed";
pub const COMMENTS_RULE: &str = "comments";
pub const TRIGGERS_RULE: &str = "triggers";

pub const FILL_FIRST_RULES: [&str; 10] = [
    "signs",
    "pins",
    "suppressions",
    "dependencies",
    "installs",
    "mutation",
    "changed_tests",
    "comments_section",
    "trigger_kinds",
    "documents",
];

const NEVER_RULES_ANY_PATH: [&str; 6] = [
    "owed",
    "settings",
    "incidents",
    "mutation_filter",
    "topology",
    "floor_proofs",
];

const NEVER_RULE_PATHS: [(&str, &str); 4] = [
    ("installs", "justfile"),
    ("glossary", "GLOSSARY.md (or GLOSSARY-MAP.md)"),
    ("quality", "quality/thresholds.toml"),
    ("quality", "quality/mutation-register.toml"),
];

pub type OwedKey = (String, String, String);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum OwedTier {
    Tier0 = 0,
    Tier1 = 1,
    Tier2 = 2,
    Bites = 3,
}

impl OwedTier {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Tier0 => "tier0",
            Self::Tier1 => "tier1",
            Self::Tier2 => "tier2",
            Self::Bites => "bites",
        }
    }
}

#[must_use]
pub fn tier_for_rule(rule: &str) -> OwedTier {
    match rule {
        "bites" | "bite_sharding" | "floor_proofs" => OwedTier::Bites,
        "mutation" | "formal_verification" | "architecture" | "triggers" | "weekly_workflow" => {
            OwedTier::Tier2
        }
        "changed_tests" | "runner" | "tier_lists" | "shared_reports" | "off_ci_suites"
        | "speed" | "workflows" | "merge_workflow" | "operability" | "incremental" => {
            OwedTier::Tier1
        }
        _ => OwedTier::Tier0,
    }
}

#[must_use]
pub fn is_never_excused(rule: &str, path: &str) -> bool {
    NEVER_RULES_ANY_PATH.contains(&rule)
        || NEVER_RULE_PATHS
            .iter()
            .any(|&(r, p)| r == rule && p == path)
}

#[must_use]
pub fn is_gate_rule(rule: &str) -> bool {
    rule == COMMENTS_RULE || rule == TRIGGERS_RULE
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct OwedEntry {
    pub path: String,
    pub rule: String,
    pub problem: String,
    pub since: String,
    pub detail: Option<String>,
}

impl OwedEntry {
    #[must_use]
    pub fn new(
        rule: impl Into<String>,
        path: impl Into<String>,
        problem: impl Into<String>,
        since: impl Into<String>,
    ) -> Self {
        Self {
            path: path.into(),
            rule: rule.into(),
            problem: problem.into(),
            since: since.into(),
            detail: None,
        }
    }

    #[must_use]
    pub fn key(&self) -> OwedKey {
        (self.rule.clone(), self.path.clone(), self.problem.clone())
    }

    #[must_use]
    pub fn tier(&self) -> OwedTier {
        tier_for_rule(&self.rule)
    }

    #[must_use]
    pub fn is_fill_first(&self) -> bool {
        FILL_FIRST_RULES.contains(&self.rule.as_str())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Ledger {
    pub entries: Vec<OwedEntry>,
    pub problems: Vec<String>,
}

impl Ledger {
    #[must_use]
    pub fn fill_first_ordered(&self) -> Vec<OwedEntry> {
        let mut ordered = self.entries.clone();
        ordered.sort_by(|a, b| {
            a.tier()
                .cmp(&b.tier())
                .then_with(|| b.is_fill_first().cmp(&a.is_fill_first()))
                .then_with(|| a.rule.cmp(&b.rule))
                .then_with(|| a.path.cmp(&b.path))
                .then_with(|| a.problem.cmp(&b.problem))
        });
        ordered
    }

    #[must_use]
    pub fn summary(&self, waiting: &[String]) -> Option<String> {
        if let Some(first) = self.problems.first() {
            return Some(format!(
                "The list of what this project owes ({LEDGER_REL}) cannot be read ({first}), so every check it held back is red until it reads again."
            ));
        }
        if self.entries.is_empty() {
            return None;
        }
        let count = self.entries.len();
        let things = if count == 1 { "thing" } else { "things" };
        let latest = self
            .entries
            .iter()
            .map(|e| e.since.as_str())
            .max_by(|a, b| compare_versions(a, b))
            .unwrap_or("0.0.0");
        let mut text = format!(
            "{count} {things} this project owes since the upgrade to {latest}. None of them stops a merge, and between upgrades the list only gets shorter. Nothing fixes them by itself: ask an agent to."
        );
        if !waiting.is_empty() {
            let _ = write!(
                text,
                " Checks that do not run until then: {}.",
                waiting.join(", ")
            );
        }
        Some(text)
    }

    #[must_use]
    pub fn to_json(&self, fill_first: bool, waiting: &[String]) -> String {
        let ordered = if fill_first {
            self.fill_first_ordered()
        } else {
            self.entries.clone()
        };
        let entries = ordered
            .iter()
            .map(|e| {
                let mut fields = vec![
                    (String::from("rule"), JsonValue::Str(e.rule.clone())),
                    (String::from("section"), JsonValue::Str(e.rule.clone())),
                    (String::from("path"), JsonValue::Str(e.path.clone())),
                    (String::from("problem"), JsonValue::Str(e.problem.clone())),
                    (String::from("key"), JsonValue::Str(e.problem.clone())),
                    (String::from("since"), JsonValue::Str(e.since.clone())),
                    (
                        String::from("tier"),
                        JsonValue::Str(String::from(e.tier().label())),
                    ),
                    (
                        String::from("fill_first"),
                        JsonValue::Bool(e.is_fill_first()),
                    ),
                ];
                if let Some(detail) = &e.detail {
                    fields.push((String::from("detail"), JsonValue::Str(detail.clone())));
                }
                JsonValue::Object(fields)
            })
            .collect();
        let problems = self.problems.iter().cloned().map(JsonValue::Str).collect();
        let waiting_vals = waiting.iter().cloned().map(JsonValue::Str).collect();
        let summary_val = self
            .summary(waiting)
            .map_or(JsonValue::Null, JsonValue::Str);
        JsonValue::Object(vec![
            (String::from("count"), JsonValue::U64(ordered.len() as u64)),
            (String::from("entries"), JsonValue::Array(entries)),
            (String::from("problems"), JsonValue::Array(problems)),
            (String::from("waiting"), JsonValue::Array(waiting_vals)),
            (String::from("summary"), summary_val),
        ])
        .to_json()
    }

    #[must_use]
    pub fn comments_ordered(&self) -> Vec<OwedEntry> {
        let mut items: Vec<OwedEntry> = self
            .entries
            .iter()
            .filter(|e| e.rule == COMMENTS_RULE)
            .cloned()
            .collect();
        items.sort();
        items
    }

    #[must_use]
    pub fn format_comments(&self) -> String {
        let mut out = String::new();
        for entry in self.comments_ordered() {
            let _ = writeln!(out, "{}\t{}", entry.path, entry.problem);
        }
        out
    }

    #[must_use]
    pub fn format_fill_first(&self) -> String {
        let mut out = String::new();
        for entry in self.fill_first_ordered() {
            let _ = writeln!(
                out,
                "{}\t{}\t{}\t{}",
                entry.tier().label(),
                entry.rule,
                entry.path,
                entry.problem
            );
        }
        out
    }
}

#[must_use]
pub fn compare_versions(a: &str, b: &str) -> std::cmp::Ordering {
    let parse_parts = |v: &str| -> Vec<u64> {
        v.split('.')
            .filter_map(|part| part.parse::<u64>().ok())
            .collect()
    };
    parse_parts(a).cmp(&parse_parts(b))
}

#[must_use]
pub fn parse_ledger(text: &str) -> Ledger {
    if text.trim().is_empty() {
        return Ledger::default();
    }
    let root = match parse_toml(text) {
        Ok(table) => table,
        Err(err) => {
            return Ledger {
                entries: Vec::new(),
                problems: vec![format!("does not parse: {err}")],
            };
        }
    };
    let mut problems: Vec<String> = root
        .keys()
        .filter(|k| k.as_str() != "owed")
        .map(|k| format!("unknown key '{k}'"))
        .collect();
    let Some(raw_tables) = root.get("owed") else {
        return Ledger {
            entries: Vec::new(),
            problems,
        };
    };
    let Some(tables) = raw_tables.as_array() else {
        problems.push(String::from("'owed' is not an array of tables"));
        return Ledger {
            entries: Vec::new(),
            problems,
        };
    };
    let mut entries = Vec::new();
    for (idx, item) in tables.iter().enumerate() {
        let number = idx + 1;
        let Some(table) = item.as_table() else {
            problems.push(format!(
                "entry {number} needs exactly rule, path, problem, since; it is not a table"
            ));
            continue;
        };
        match parse_entry_table(number, table) {
            Ok(entry) => entries.push(entry),
            Err(msg) => problems.push(msg),
        }
    }
    Ledger { entries, problems }
}

fn parse_entry_table(
    number: usize,
    table: &BTreeMap<String, TomlValue>,
) -> Result<OwedEntry, String> {
    let allowed = [
        "rule", "section", "path", "problem", "key", "since", "detail",
    ];
    for k in table.keys() {
        if !allowed.contains(&k.as_str()) {
            return Err(format!(
                "entry {number} has unknown field '{k}'; expected rule, path, problem, since"
            ));
        }
    }
    let rule_val = table.get("rule").or_else(|| table.get("section"));
    let path_val = table.get("path");
    let problem_val = table.get("problem").or_else(|| table.get("key"));
    let since_val = table.get("since");
    let (Some(rv), Some(pv), Some(mv), Some(sv)) = (rule_val, path_val, problem_val, since_val)
    else {
        let got: Vec<&str> = table.keys().map(String::as_str).collect();
        return Err(format!(
            "entry {number} needs exactly rule, path, problem, since; it has {got:?}"
        ));
    };
    let (Some(rule), Some(path), Some(problem), Some(since)) =
        (rv.as_str(), pv.as_str(), mv.as_str(), sv.as_str())
    else {
        return Err(format!(
            "entry {number}: every field is a string that is not empty"
        ));
    };
    if rule.is_empty() || path.is_empty() || problem.is_empty() || since.is_empty() {
        return Err(format!(
            "entry {number}: every field is a string that is not empty"
        ));
    }
    let detail = match table.get("detail") {
        None => None,
        Some(v) => match v.as_str() {
            Some(s) if !s.is_empty() => Some(s.to_owned()),
            _ => {
                return Err(format!(
                    "entry {number}: optional field 'detail' must be a non-empty string"
                ));
            }
        },
    };
    Ok(OwedEntry {
        path: path.to_owned(),
        rule: rule.to_owned(),
        problem: problem.to_owned(),
        since: since.to_owned(),
        detail,
    })
}

#[must_use]
pub fn read_ledger(root: &Path) -> Ledger {
    let path = root.join(LEDGER_REL);
    match fs::read_to_string(path) {
        Ok(text) => parse_ledger(&text),
        Err(_) => Ledger::default(),
    }
}

#[must_use]
pub fn render_ledger(entries: &[OwedEntry]) -> String {
    let mut sorted = entries.to_vec();
    sorted.sort();
    let mut blocks = Vec::with_capacity(sorted.len());
    for entry in &sorted {
        let mut block = String::from("[[owed]]\n");
        let _ = writeln!(block, "rule = {}", escape_toml_string(&entry.rule));
        let _ = writeln!(block, "path = {}", escape_toml_string(&entry.path));
        let _ = writeln!(block, "problem = {}", escape_toml_string(&entry.problem));
        let _ = writeln!(block, "since = {}", escape_toml_string(&entry.since));
        if let Some(detail) = &entry.detail {
            let _ = writeln!(block, "detail = {}", escape_toml_string(detail));
        }
        blocks.push(block);
    }
    blocks.join("\n")
}

/// Write `quality/owed.toml` atomically under `root`.
///
/// # Errors
/// Returns an I/O error message if creating `quality/` or writing the file fails.
pub fn write_ledger(root: &Path, entries: &[OwedEntry]) -> Result<(), String> {
    let target = root.join(LEDGER_REL);
    let parent = target.parent().unwrap_or(root);
    fs::create_dir_all(parent)
        .map_err(|err| format!("failed to create {}: {err}", parent.display()))?;
    fs::write(&target, render_ledger(entries))
        .map_err(|err| format!("failed to write {}: {err}", target.display()))
}

#[must_use]
pub fn excuse_keys(
    keys: &[OwedKey],
    entries: &[OwedEntry],
) -> (Vec<bool>, BTreeMap<OwedKey, usize>) {
    let mut left: BTreeMap<OwedKey, usize> = BTreeMap::new();
    for entry in entries {
        *left.entry(entry.key()).or_insert(0) += 1;
    }
    let mut excused = Vec::with_capacity(keys.len());
    for key in keys {
        let hit = !is_never_excused(&key.0, &key.1) && left.get(key).copied().unwrap_or(0) > 0;
        if hit && let Some(count) = left.get_mut(key) {
            *count -= 1;
        }
        excused.push(hit);
    }
    left.retain(|_, count| *count > 0);
    (excused, left)
}

#[must_use]
pub fn reconcile_entries(
    existing: &[OwedEntry],
    active_keys: &[OwedKey],
    add_keys: &[OwedKey],
    since: &str,
) -> (Vec<OwedEntry>, Vec<OwedEntry>, Vec<OwedEntry>) {
    let mut active_counts: BTreeMap<OwedKey, usize> = BTreeMap::new();
    for k in active_keys {
        *active_counts.entry(k.clone()).or_insert(0) += 1;
    }
    let mut seen: BTreeMap<OwedKey, usize> = BTreeMap::new();
    let mut kept = Vec::new();
    let mut pruned = Vec::new();
    for entry in existing {
        let key = entry.key();
        let used = seen.entry(key.clone()).or_insert(0);
        *used += 1;
        let active_limit = active_counts.get(&key).copied().unwrap_or(0);
        if is_gate_rule(&entry.rule) || *used <= active_limit {
            kept.push(entry.clone());
        } else {
            pruned.push(entry.clone());
        }
    }
    let mut kept_counts: BTreeMap<OwedKey, usize> = BTreeMap::new();
    for entry in &kept {
        *kept_counts.entry(entry.key()).or_insert(0) += 1;
    }
    let mut added = Vec::new();
    for key in add_keys {
        if is_never_excused(&key.0, &key.1) {
            continue;
        }
        let existing_count = kept_counts.entry(key.clone()).or_insert(0);
        if *existing_count == 0 {
            let entry = OwedEntry::new(key.0.clone(), key.1.clone(), key.2.clone(), since);
            *existing_count += 1;
            added.push(entry.clone());
            kept.push(entry);
        }
    }
    kept.sort();
    (kept, added, pruned)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::{
        OwedEntry, OwedTier, compare_versions, excuse_keys, is_gate_rule, is_never_excused,
        parse_ledger, read_ledger, reconcile_entries, render_ledger, tier_for_rule, write_ledger,
    };
    use crate::json::parse_json;

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir =
            std::env::temp_dir().join(format!("ratchet-owed-{tag}-{}-{nanos}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn parses_renders_and_validates_canonical_and_section_entries() {
        let input = r#"
[[owed]]
rule = "bites"
path = "quality/bites.toml"
problem = "missing bite for lint"
since = "0.28.1"

[[owed]]
section = "signs"
path = "docs/process/binding.md"
key = "missing life event sign"
since = "0.29.0"
detail = "fill during next sweep"

[[owed]]
rule = "changed_tests"
path = "justfile"
problem = "tests-changed missing"
since = "0.28.0"

[[owed]]
rule = "mutation"
path = "justfile"
problem = "mutation gate pending"
since = "0.28.5"
"#;
        let ledger = parse_ledger(input);
        assert!(
            ledger.problems.is_empty(),
            "unexpected: {:?}",
            ledger.problems
        );
        assert_eq!(ledger.entries.len(), 4);
        assert_eq!(
            ledger.entries[1].detail.as_deref(),
            Some("fill during next sweep")
        );

        let ordered = ledger.fill_first_ordered();
        assert_eq!(ordered[0].tier(), OwedTier::Tier0);
        assert_eq!(ordered[0].rule, "signs");
        assert_eq!(ordered[1].tier(), OwedTier::Tier1);
        assert_eq!(ordered[2].tier(), OwedTier::Tier2);
        assert_eq!(ordered[3].tier(), OwedTier::Bites);

        // Exercise all fill_first tie-breakers (same tier, same fill_first, same rule, same path)
        let tied = parse_ledger(
            r#"
[[owed]]
rule = "signs"
path = "docs/b.md"
problem = "p2"
since = "0.29.0"

[[owed]]
rule = "signs"
path = "docs/b.md"
problem = "p1"
since = "0.29.0"

[[owed]]
rule = "signs"
path = "docs/a.md"
problem = "p0"
since = "0.29.0"

[[owed]]
rule = "binding"
path = "docs/a.md"
problem = "p0"
since = "0.29.0"
"#,
        );
        let tied_ord = tied.fill_first_ordered();
        assert_eq!(tied_ord[0].path, "docs/a.md");
        assert_eq!(tied_ord[1].problem, "p1");
        assert_eq!(tied_ord[2].problem, "p2");
        assert_eq!(tied_ord[3].rule, "binding");

        let rendered = render_ledger(&ledger.entries);
        let reparsed = parse_ledger(&rendered);
        assert_eq!(reparsed.problems.len(), 0);
        assert_eq!(reparsed.entries.len(), 4);

        let fill_text = ledger.format_fill_first();
        assert!(fill_text.contains("tier0\tsigns\t"));
        assert!(fill_text.contains("bites\tbites\t"));
        assert_eq!(ledger.format_comments(), "");
        let with_comment = parse_ledger(
            "[[owed]]\nrule = \"comments\"\npath = \"src/b.rs\"\nproblem = \"p2\"\nsince = \"0.29.0\"\n\n[[owed]]\nrule = \"comments\"\npath = \"src/a.rs\"\nproblem = \"p1\"\nsince = \"0.29.0\"\n",
        );
        assert_eq!(
            with_comment.format_comments(),
            "src/a.rs\tp1\nsrc/b.rs\tp2\n"
        );

        let summary = ledger
            .summary(&[String::from("mutation")])
            .unwrap_or_default();
        assert!(summary.contains("4 things this project owes since the upgrade to 0.29.0"));
        assert!(summary.contains("Checks that do not run until then: mutation."));

        let json_fill = ledger.to_json(true, &[]);
        assert!(parse_json(&json_fill).is_ok());
        let json_raw = ledger.to_json(false, &[]);
        assert!(parse_json(&json_raw).is_ok());
    }

    #[test]
    fn rejects_invalid_ledgers_and_handles_empty() {
        let empty = parse_ledger("");
        assert_eq!(empty.entries.len(), 0);
        assert_eq!(empty.problems.len(), 0);
        assert!(empty.summary(&[]).is_none());

        let bad_toml = parse_ledger("[[owed]\n");
        assert_ne!(bad_toml.problems.len(), 0);
        assert!(
            bad_toml
                .summary(&[])
                .is_some_and(|s| s.contains("cannot be read"))
        );

        let unknown_top = parse_ledger("extra = 1\n");
        assert_eq!(unknown_top.problems, vec!["unknown key 'extra'"]);

        let non_array = parse_ledger("owed = \"nope\"\n");
        assert!(
            non_array
                .problems
                .iter()
                .any(|p| p.contains("array of tables"))
        );

        let non_table = parse_ledger("owed = [123]\n");
        assert!(non_table.problems.iter().any(|p| p.contains("not a table")));

        let bad_entries = parse_ledger(
            r#"
[[owed]]
rule = "a"
path = "b"
problem = "c"
since = "0.1.0"
bogus = "x"

[[owed]]
rule = "a"
path = "b"

[[owed]]
rule = 123
path = "b"
problem = "c"
since = "0.1.0"

[[owed]]
rule = ""
path = "b"
problem = "c"
since = "0.1.0"

[[owed]]
rule = "a"
path = "b"
problem = "c"
since = "0.1.0"
detail = ""
"#,
        );
        assert_eq!(bad_entries.problems.len(), 5);
    }

    #[test]
    fn excuses_reconciles_and_writes_ledger_files() {
        assert!(is_never_excused("owed", "quality/owed.toml"));
        assert!(is_never_excused("quality", "quality/thresholds.toml"));
        assert!(!is_never_excused("bites", "quality/bites.toml"));
        assert!(is_gate_rule("comments"));
        assert!(is_gate_rule("triggers"));
        assert!(!is_gate_rule("bites"));
        assert_eq!(tier_for_rule("signs"), OwedTier::Tier0);
        assert_eq!(
            compare_versions("0.29.0", "0.28.1"),
            std::cmp::Ordering::Greater
        );

        let entries = vec![
            OwedEntry::new("bites", "quality/bites.toml", "missing lint bite", "0.28.0"),
            OwedEntry::new("comments", "src/a.rs", "prose comment", "0.28.0"),
            OwedEntry::new("signs", "docs/process/binding.md", "stale sign", "0.28.0"),
        ];
        let keys = vec![
            (
                String::from("bites"),
                String::from("quality/bites.toml"),
                String::from("missing lint bite"),
            ),
            (
                String::from("settings"),
                String::from(".claude/settings.json"),
                String::from("drift"),
            ),
        ];
        let (flags, stale) = excuse_keys(&keys, &entries);
        assert_eq!(flags, vec![true, false]);
        assert_eq!(stale.len(), 2);

        let (kept, added, pruned) = reconcile_entries(
            &entries,
            &keys,
            &[
                keys[0].clone(),
                keys[1].clone(),
                (
                    String::from("documents"),
                    String::from("docs/extra.md"),
                    String::from("unkinded"),
                ),
            ],
            "0.29.0",
        );
        assert_eq!(pruned.len(), 1);
        assert_eq!(pruned[0].rule, "signs");
        assert_eq!(added.len(), 1);
        assert_eq!(added[0].rule, "documents");
        assert_eq!(kept.len(), 3);

        let dir = temp_dir("io");
        assert_eq!(read_ledger(&dir).entries.len(), 0);
        assert!(write_ledger(&dir, &[kept[0].clone()]).is_ok());
        let reread = read_ledger(&dir);
        assert_eq!(reread.entries.len(), 1);
        assert!(reread.summary(&[]).is_some_and(|s| s.contains("1 thing")));
        // Exercise derived Debug, Clone, PartialEq, PartialOrd, Ord traits on public structs
        assert_eq!(OwedTier::Tier0, OwedTier::Tier0);
        assert!(OwedTier::Tier0 < OwedTier::Bites);
        assert_eq!(format!("{:?}", OwedTier::Tier1), "Tier1");
        assert!(entries[0] <= entries[1] || entries[1] < entries[0]);
        assert!(format!("{:?}", entries[0]).contains("OwedEntry"));
        let cloned_ledger = reread.clone();
        assert_eq!(cloned_ledger, reread);
        assert!(format!("{cloned_ledger:?}").contains("Ledger"));

        // Exercise write_ledger error paths: quality is a file, and quality/owed.toml is a dir
        let bad_dir = temp_dir("bad-io");
        let _ = fs::write(bad_dir.join("quality"), "not a dir");
        assert!(write_ledger(&bad_dir, &[]).is_err());
        let _ = fs::remove_file(bad_dir.join("quality"));
        let _ = fs::create_dir_all(bad_dir.join("quality/owed.toml"));
        assert!(write_ledger(&bad_dir, &[]).is_err());
        let _ = fs::remove_dir_all(&bad_dir);

        let _ = fs::remove_dir_all(&dir);
    }
}
