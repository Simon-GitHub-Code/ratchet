use std::path::Path;

use ratchet_core::git::{MANIFEST_CACHE, MANIFEST_PATH};
use ratchet_core::{JsonValue, parse_json};

use crate::glob::{glob_match, normalize_posix};

pub const TEST_CONTRACTS_GROUP: &str = "test-contracts";
pub const GROUND_TRUTH_GROUP: &str = "ground-truth";
pub const MANIFEST_GROUP: &str = "manifest-file";
pub const HOLDOUT_LOCK_PATH: &str = ".ratchet/holdout-lock.json";
pub const HOLDOUT_LOCK_GROUP: &str = "holdout-lock";
pub const HOLDOUT_LOCK_REASON: &str = "Active blind spec-first holdout tests and their lockfile are write-locked while implementing; if the spec itself is wrong, stop and file a dispute via /ratchet:dispute.";
pub const HOLDOUT_LOCK_SOURCE: &str = "Locked by .ratchet/holdout-lock.json.";
pub const ATTESTATION_LOCK_GROUP: &str = "attestation-lock";
pub const ATTESTATION_LOCK_REASON: &str = "Out-of-band review attestations and signing keys are write-locked so coding agents cannot forge or overwrite review verdicts or keys.";
pub const ATTESTATION_LOCK_SOURCE: &str = "Locked by Ratchet out-of-band attestation guard.";
pub const COMMITTED_SOURCE: &str =
    "Guard paths come from guards/manifest.toml as committed on the default branch.";
pub const GONE_SOURCE: &str = "guards/manifest.toml is gone from the default branch, which held it, so every guard path it named is locked until the owner puts it back.";
pub const MANIFEST_REASON: &str = "The guards are read from this file as the default branch holds it, so an agent only adds to it: a path after the others in a group's or door's paths, or whole [[group]] or [[door]] tables after the ones there, with an Edit or Write on a branch. Any other change, a deletion or a rename is the owner's, by hand.";

const HOME_PREFIX: &str = "~/";

const PLUGIN_HOME_PATTERNS: [&str; 31] = [
    "~/.claude/plugins",
    "~/.claude/plugins/**",
    "~/.claude/settings.json",
    "~/.claude/settings.local.json",
    "~/.grok/installed-plugins",
    "~/.grok/installed-plugins/**",
    "~/.grok/hooks",
    "~/.grok/hooks/**",
    "~/.grok/config.toml",
    "~/.codex/plugins",
    "~/.codex/plugins/**",
    "~/.codex/hooks.json",
    "~/.codex/config.toml",
    "~/.pi/agent/extensions",
    "~/.pi/agent/extensions/**",
    "~/.pi/agent/git",
    "~/.pi/agent/git/**",
    "~/.pi/agent/settings.json",
    "~/.config/opencode/plugins",
    "~/.config/opencode/plugins/**",
    "~/.config/opencode/ratchet",
    "~/.config/opencode/ratchet/**",
    "~/.config/opencode/opencode.json",
    "~/.gemini/config/plugins",
    "~/.gemini/config/plugins/**",
    "~/.gemini/config/hooks.json",
    "~/.gemini/config/config.json",
    "~/.ratchet/bin",
    "~/.ratchet/bin/**",
    "~/.ratchet/versions",
    "~/.ratchet/versions/**",
];

const GIT_STATE_PATTERNS: [&str; 10] = [
    ".git/hooks/**",
    ".git/refs",
    ".git/refs/**",
    ".git/packed-refs",
    ".git/HEAD",
    ".git/info/grafts",
    ".git/shallow",
    ".git/objects/info",
    ".git/objects/info/**",
    ".git/config",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Repository,
    Home,
    Absolute,
}

#[must_use]
pub fn scope_of(pattern: &str) -> Scope {
    if pattern.starts_with(HOME_PREFIX) {
        Scope::Home
    } else if pattern.starts_with('/') {
        Scope::Absolute
    } else {
        Scope::Repository
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditRule {
    Ask,
    Deny,
    Append,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub name: String,
    pub reason: String,
    pub patterns: Vec<String>,
    pub edit: EditRule,
    pub excluded: Vec<String>,
    pub source: String,
}

impl Group {
    #[must_use]
    pub const fn is_locked(&self) -> bool {
        matches!(self.edit, EditRule::Deny)
    }

    #[must_use]
    pub const fn is_additive(&self) -> bool {
        matches!(self.edit, EditRule::Append)
    }

    #[must_use]
    pub fn is_additive_locked(&self) -> bool {
        self.is_additive()
            && matches!(
                self.name.as_str(),
                TEST_CONTRACTS_GROUP | GROUND_TRUTH_GROUP
            )
    }

    #[must_use]
    pub fn excludes(&self, path: &str) -> bool {
        self.excluded.iter().any(|pat| glob_match(path, pat))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Door {
    pub name: String,
    pub reason: String,
    pub patterns: Vec<String>,
    pub on: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Manifest {
    pub groups: Vec<Group>,
    pub doors: Vec<Door>,
}

impl Manifest {
    #[must_use]
    pub fn group_of(&self, path: &str, scope: Scope) -> Option<&Group> {
        let normal = normalize_posix(path);
        for group in &self.groups {
            for pattern in &group.patterns {
                if scope_of(pattern) != scope {
                    continue;
                }
                let effective = pattern.strip_prefix(HOME_PREFIX).unwrap_or(pattern);
                if glob_match(&normal, effective) && !group.excludes(&normal) {
                    return Some(group);
                }
            }
        }
        None
    }

    #[must_use]
    pub fn group_below(&self, directory: &str, scope: Scope) -> Option<&Group> {
        self.group_below_with_root(directory, scope, false)
    }

    #[must_use]
    pub fn group_below_with_root(
        &self,
        directory: &str,
        scope: Scope,
        removing_root: bool,
    ) -> Option<&Group> {
        let normal = normalize_posix(directory);
        if scope == Scope::Absolute && normal.is_empty() {
            return None;
        }
        let prefix = if normal.is_empty() {
            String::new()
        } else {
            format!("{}/", normal.trim_end_matches('/'))
        };
        let mut below: Vec<&Group> = Vec::new();
        for group in &self.groups {
            if normal.is_empty() && !removing_root && group.name == MANIFEST_GROUP {
                continue;
            }
            for pattern in &group.patterns {
                if scope_of(pattern) != scope {
                    continue;
                }
                let effective = pattern.strip_prefix(HOME_PREFIX).unwrap_or(pattern);
                if effective.starts_with(&prefix) {
                    below.push(group);
                }
            }
        }
        let holding = self.group_of(directory, scope);
        let first = below.first().copied().or(holding);
        below
            .into_iter()
            .chain(holding)
            .find(|group| group.is_locked() || group.is_additive_locked())
            .or(first)
    }

    #[must_use]
    pub fn with_manifest_lock(&self) -> Self {
        if let Some(own) = self.group_of(MANIFEST_PATH, Scope::Repository)
            && own.is_locked()
        {
            return self.clone();
        }
        let mut groups = Vec::with_capacity(self.groups.len() + 1);
        groups.push(manifest_lock_group());
        groups.extend(self.groups.iter().cloned());
        Self {
            groups,
            doors: self.doors.clone(),
        }
    }

    #[must_use]
    pub fn as_gone(&self) -> Self {
        let groups = self
            .groups
            .iter()
            .map(|group| {
                let mut locked = group.clone();
                locked.edit = EditRule::Deny;
                locked.source = String::from(GONE_SOURCE);
                locked
            })
            .collect();
        Self {
            groups,
            doors: self.doors.clone(),
        }
    }

    #[must_use]
    pub fn with_plugin_group(&self, plugin_root: Option<&Path>) -> Self {
        let mut groups = Vec::with_capacity(self.groups.len() + 1);
        groups.push(plugin_group(plugin_root));
        groups.extend(self.groups.iter().cloned());
        Self {
            groups,
            doors: self.doors.clone(),
        }
    }
}

#[must_use]
pub fn manifest_lock_group() -> Group {
    Group {
        name: String::from(MANIFEST_GROUP),
        reason: String::from(MANIFEST_REASON),
        patterns: vec![String::from(MANIFEST_PATH)],
        edit: EditRule::Deny,
        excluded: Vec::new(),
        source: String::new(),
    }
}

#[must_use]
pub fn plugin_group(plugin_root: Option<&Path>) -> Group {
    let mut patterns: Vec<String> = Vec::new();
    if let Some(root) = plugin_root {
        let root_str = root.to_string_lossy().into_owned();
        if root_str.starts_with('/') {
            patterns.push(root_str.clone());
            patterns.push(format!("{root_str}/**"));
        }
    }
    patterns.extend(PLUGIN_HOME_PATTERNS.iter().map(|s| String::from(*s)));
    Group {
        name: String::from("plugin"),
        reason: String::from(
            "The guard's own code, the installed plugins and the user settings that enable them: changing them can switch the guard off, so the owner changes them by hand.",
        ),
        patterns,
        edit: EditRule::Deny,
        excluded: Vec::new(),
        source: String::new(),
    }
}

#[must_use]
pub fn attestation_lock_manifest(extra_dir: Option<&Path>) -> Manifest {
    let mut patterns = vec![
        String::from("~/.ratchet/attestations"),
        String::from("~/.ratchet/attestations/**"),
    ];
    if let Some(dir) = extra_dir {
        let raw = dir.to_string_lossy();
        let trimmed = raw.trim_end_matches('/');
        if trimmed.starts_with('/') && trimmed.len() > 1 {
            patterns.push(String::from(trimmed));
            patterns.push(format!("{trimmed}/**"));
        }
    }
    Manifest {
        groups: vec![Group {
            name: String::from(ATTESTATION_LOCK_GROUP),
            reason: String::from(ATTESTATION_LOCK_REASON),
            patterns,
            edit: EditRule::Deny,
            excluded: Vec::new(),
            source: String::from(ATTESTATION_LOCK_SOURCE),
        }],
        doors: Vec::new(),
    }
}

#[must_use]
pub fn git_state_manifest() -> Manifest {
    Manifest {
        groups: vec![
            Group {
                name: String::from("git-state"),
                reason: String::from(
                    "The refs, packed refs, HEAD, grafts and object-store pointers of a checkout's git directory: the path guards and the additive-records check read the default branch through them, so a write to one can switch the guards off, and git writes them itself (ADR 0016).",
                ),
                patterns: GIT_STATE_PATTERNS
                    .iter()
                    .map(|s| String::from(*s))
                    .collect(),
                edit: EditRule::Deny,
                excluded: Vec::new(),
                source: String::new(),
            },
            Group {
                name: String::from("guard-log"),
                reason: String::from("The guard's log of each tool call it denied or asked about."),
                patterns: vec![
                    String::from(".git/ratchet-guard-events.jsonl"),
                    String::from(".git/ratchet-guard-events.jsonl.lock"),
                ],
                edit: EditRule::Deny,
                excluded: Vec::new(),
                source: String::new(),
            },
            Group {
                name: String::from("plugin-record"),
                reason: String::from("The record of the plugin folder a session runs from."),
                patterns: vec![String::from(".git/ratchet-plugin")],
                edit: EditRule::Deny,
                excluded: Vec::new(),
                source: String::new(),
            },
            Group {
                name: String::from("feature-starts"),
                reason: String::from("The start a one-ticket feature run records."),
                patterns: vec![
                    String::from(".git/ratchet-feature-starts"),
                    String::from(".git/ratchet-feature-starts/**"),
                ],
                edit: EditRule::Deny,
                excluded: Vec::new(),
                source: String::new(),
            },
            Group {
                name: String::from("ci-watch"),
                reason: String::from("The CI watch record tracking the push or pull request."),
                patterns: vec![
                    String::from(".git/ratchet-ci-watch.json"),
                    String::from(".git/ratchet-ci-watch.json.lock"),
                ],
                edit: EditRule::Deny,
                excluded: Vec::new(),
                source: String::new(),
            },
            Group {
                name: String::from("manifest-cache"),
                reason: String::from("The cached default-branch guard manifest."),
                patterns: vec![format!(".git/{MANIFEST_CACHE}")],
                edit: EditRule::Deny,
                excluded: Vec::new(),
                source: String::new(),
            },
        ],
        doors: Vec::new(),
    }
}

struct TomlScanner<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> TomlScanner<'a> {
    const fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws_and_comments(&mut self) {
        while let Some(b) = self.peek() {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else if b == b'#' {
                while let Some(c) = self.peek() {
                    self.pos += 1;
                    if c == b'\n' {
                        break;
                    }
                }
            } else {
                break;
            }
        }
    }

    fn skip_line(&mut self) {
        while let Some(b) = self.peek() {
            self.pos += 1;
            if b == b'\n' {
                break;
            }
        }
    }

    fn is_universe_header(&self) -> bool {
        let rest = &self.src[self.pos..];
        rest.starts_with("[universe]")
            || rest.starts_with("[universe.")
            || rest.starts_with("[[universe.")
    }

    fn skip_inline_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t')) {
            self.pos += 1;
        }
    }

    fn read_key(&mut self) -> Option<String> {
        let start = self.pos;
        while let Some(b) = self.peek() {
            if b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-') {
                self.pos += 1;
            } else {
                break;
            }
        }
        (self.pos > start).then(|| String::from(&self.src[start..self.pos]))
    }

    fn parse_string(&mut self) -> Result<String, String> {
        let quote = self.peek().ok_or_else(|| String::from("unexpected EOF"))?;
        if quote == b'\'' {
            self.pos += 1;
            let start = self.pos;
            while let Some(b) = self.peek() {
                if b == b'\'' {
                    let out = String::from(&self.src[start..self.pos]);
                    self.pos += 1;
                    return Ok(out);
                }
                self.pos += 1;
            }
            return Err(String::from("unterminated literal string"));
        }
        if quote != b'"' {
            return Err(String::from("expected string"));
        }
        self.pos += 1;
        let mut out = String::new();
        while let Some(b) = self.peek() {
            if b == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            if b == b'\\' {
                self.pos += 1;
                let esc = self
                    .peek()
                    .ok_or_else(|| String::from("unterminated escape"))?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    _ => return Err(String::from("invalid string escape")),
                }
            } else {
                let ch = self.src[self.pos..].chars().next().unwrap_or('\0');
                out.push(ch);
                self.pos += ch.len_utf8();
            }
        }
        Err(String::from("unterminated string"))
    }

    fn parse_string_array(&mut self) -> Result<Vec<String>, String> {
        if self.peek() != Some(b'[') {
            return Err(String::from("expected '['"));
        }
        self.pos += 1;
        let mut items = Vec::new();
        loop {
            self.skip_ws_and_comments();
            if self.peek() == Some(b']') {
                self.pos += 1;
                return Ok(items);
            }
            items.push(self.parse_string()?);
            self.skip_ws_and_comments();
            if self.peek() == Some(b',') {
                self.pos += 1;
            } else if self.peek() == Some(b']') {
                self.pos += 1;
                return Ok(items);
            } else {
                return Err(String::from("expected ',' or ']' in array"));
            }
        }
    }
}

#[derive(Default)]
struct RawSection {
    is_door: bool,
    name: Option<String>,
    reason: Option<String>,
    edit: Option<String>,
    on: Option<String>,
    none: Option<String>,
    paths: Option<Vec<String>>,
    exclude: Option<Vec<String>>,
}

fn validate_pattern(pattern: &str) -> Result<String, String> {
    if pattern.is_empty() || pattern.starts_with('/') || pattern.contains("..") {
        return Err(format!(
            "pattern '{pattern}' must be a non-empty relative glob without '..'"
        ));
    }
    Ok(String::from(pattern))
}

fn finalize_section(raw: RawSection, manifest: &mut Manifest) -> Result<(), String> {
    let name = raw
        .name
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| String::from("section 'name' must be a non-empty string"))?;
    let reason = raw
        .reason
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| String::from("section 'reason' must be a non-empty string"))?;
    if raw.is_door {
        let paths = match (raw.paths, raw.none) {
            (Some(list), _) => list,
            (None, Some(note)) if !note.trim().is_empty() => Vec::new(),
            _ => return Err(String::from("door 'paths' must be a list")),
        };
        let validated: Result<Vec<String>, String> =
            paths.iter().map(|p| validate_pattern(p)).collect();
        let on = raw.on.unwrap_or_else(|| String::from("change"));
        if !matches!(on.as_str(), "change" | "rewrite" | "removal") {
            return Err(format!("invalid door 'on' rule: {on}"));
        }
        manifest.doors.push(Door {
            name,
            reason,
            patterns: validated?,
            on,
        });
        return Ok(());
    }
    let paths = raw
        .paths
        .ok_or_else(|| String::from("group 'paths' must be a list"))?;
    let validated: Result<Vec<String>, String> =
        paths.iter().map(|p| validate_pattern(p)).collect();
    let excluded: Result<Vec<String>, String> = raw
        .exclude
        .unwrap_or_default()
        .iter()
        .map(|p| validate_pattern(p))
        .collect();
    let edit = match raw.edit.as_deref().unwrap_or("ask") {
        "ask" => EditRule::Ask,
        "deny" => EditRule::Deny,
        "append" => EditRule::Append,
        other => return Err(format!("invalid group 'edit' rule: {other}")),
    };
    manifest.groups.push(Group {
        name,
        reason,
        patterns: validated?,
        edit,
        excluded: excluded?,
        source: String::from(COMMITTED_SOURCE),
    });
    Ok(())
}

#[allow(clippy::missing_errors_doc)]
pub fn parse_manifest(text: &str) -> Result<Manifest, String> {
    let mut scanner = TomlScanner::new(text);
    let mut manifest = Manifest::default();
    let mut current: Option<RawSection> = None;
    let mut in_universe = false;
    loop {
        scanner.skip_ws_and_comments();
        let Some(byte) = scanner.peek() else {
            break;
        };
        if byte == b'[' {
            if let Some(section) = current.take() {
                finalize_section(section, &mut manifest)?;
            }
            if scanner.is_universe_header() {
                in_universe = true;
                scanner.skip_line();
                continue;
            }
            in_universe = false;
            if !scanner.src[scanner.pos..].starts_with("[[") {
                return Err(String::from("expected '[[group]]' or '[[door]]'"));
            }
            scanner.pos += 2;
            scanner.skip_inline_ws();
            let header = scanner
                .read_key()
                .ok_or_else(|| String::from("expected section name"))?;
            scanner.skip_inline_ws();
            if !scanner.src[scanner.pos..].starts_with("]]") {
                return Err(String::from("expected ']]'"));
            }
            scanner.pos += 2;
            let is_door = match header.as_str() {
                "group" => false,
                "door" => true,
                other => return Err(format!("unexpected table '[[{other}]]'")),
            };
            current = Some(RawSection {
                is_door,
                ..RawSection::default()
            });
            continue;
        }
        if in_universe {
            scanner.skip_line();
            continue;
        }
        let section = current
            .as_mut()
            .ok_or_else(|| String::from("key outside [[group]] or [[door]]"))?;
        let key = scanner
            .read_key()
            .ok_or_else(|| String::from("expected key"))?;
        scanner.skip_inline_ws();
        if scanner.peek() != Some(b'=') {
            return Err(format!("expected '=' after '{key}'"));
        }
        scanner.pos += 1;
        scanner.skip_inline_ws();
        match key.as_str() {
            "name" => section.name = Some(scanner.parse_string()?),
            "reason" => section.reason = Some(scanner.parse_string()?),
            "edit" => section.edit = Some(scanner.parse_string()?),
            "on" => section.on = Some(scanner.parse_string()?),
            "none" => section.none = Some(scanner.parse_string()?),
            "paths" => section.paths = Some(scanner.parse_string_array()?),
            "exclude" => section.exclude = Some(scanner.parse_string_array()?),
            other => return Err(format!("unknown key '{other}'")),
        }
    }
    if let Some(section) = current {
        finalize_section(section, &mut manifest)?;
    }
    if manifest.groups.is_empty() {
        return Err(String::from("the manifest needs at least one [[group]]"));
    }
    Ok(manifest)
}

#[allow(clippy::missing_errors_doc)]
pub fn parse_manifest_from_ratchet_config(text: &str) -> Result<Manifest, String> {
    let cfg = ratchet_core::RatchetConfig::parse(text).map_err(|err| err.to_string())?;
    if cfg.guards.is_empty() {
        return Err(String::from("ratchet.toml defines no [[guard]] entries"));
    }
    let mut groups: Vec<Group> = cfg
        .guards
        .into_iter()
        .map(|g| Group {
            name: g.name,
            reason: g.reason,
            patterns: g.paths,
            edit: if g.mode == "additive" {
                EditRule::Append
            } else {
                EditRule::Deny
            },
            excluded: Vec::new(),
            source: String::from(
                "Guard paths come from ratchet.toml as committed on the default branch.",
            ),
        })
        .collect();
    groups.push(Group {
        name: String::from(MANIFEST_GROUP),
        reason: String::from(MANIFEST_REASON),
        patterns: vec![String::from(ratchet_core::CONFIG_FILENAME)],
        edit: EditRule::Append,
        excluded: Vec::new(),
        source: String::from(
            "Guard paths come from ratchet.toml as committed on the default branch.",
        ),
    });
    Ok(Manifest {
        groups,
        doors: Vec::new(),
    })
}

#[must_use]
pub fn manifest_grown(before: &Manifest, after_text: &str) -> Option<String> {
    let after = match parse_manifest(after_text) {
        Ok(parsed) => parsed,
        Err(err) => return Some(format!("the manifest it leaves does not parse ({err})")),
    };
    if after.groups.len() < before.groups.len() {
        return Some(String::from(
            "it changes, removes or reorders a [[group]] the default branch holds",
        ));
    }
    for (old, new) in before.groups.iter().zip(after.groups.iter()) {
        if new.name != old.name
            || new.reason != old.reason
            || new.edit != old.edit
            || new.excluded != old.excluded
            || new.patterns.len() < old.patterns.len()
            || new.patterns[..old.patterns.len()] != old.patterns[..]
        {
            return Some(String::from(
                "it changes, removes or reorders a [[group]] the default branch holds",
            ));
        }
    }
    if after.doors.len() < before.doors.len() {
        return Some(String::from(
            "it changes, removes or reorders a [[door]] the default branch holds",
        ));
    }
    for (old, new) in before.doors.iter().zip(after.doors.iter()) {
        if new.name != old.name
            || new.reason != old.reason
            || new.on != old.on
            || new.patterns.len() < old.patterns.len()
            || new.patterns[..old.patterns.len()] != old.patterns[..]
        {
            return Some(String::from(
                "it changes, removes or reorders a [[door]] the default branch holds",
            ));
        }
    }
    for (index, (old, new)) in before.groups.iter().zip(after.groups.iter()).enumerate() {
        for pattern in &new.patterns[old.patterns.len()..] {
            for below in &after.groups[index + 1..] {
                if below
                    .patterns
                    .iter()
                    .any(|other| glob_match(other, pattern) || glob_match(pattern, other))
                {
                    return Some(format!(
                        "its pattern '{pattern}' in [[group]] '{}' also matches paths of '{}', a group below it",
                        new.name, below.name
                    ));
                }
            }
        }
    }
    None
}

fn normalize_holdout_pattern(raw: &str) -> Option<String> {
    let mut cleaned = raw.trim().replace('\\', "/");
    while let Some(rest) = cleaned.strip_prefix("./") {
        cleaned = String::from(rest);
    }
    if cleaned.is_empty() || cleaned.starts_with('/') || cleaned.split('/').any(|part| part == "..")
    {
        return None;
    }
    Some(cleaned)
}

#[must_use]
pub fn parse_holdout_lock(text: &str) -> Option<Manifest> {
    let parsed = parse_json(text).ok()?;
    if parsed.get("active").and_then(JsonValue::as_bool) != Some(true) {
        return None;
    }
    let mut patterns = vec![String::from(HOLDOUT_LOCK_PATH)];
    if let Some(items) = parsed.get("paths").and_then(JsonValue::as_array) {
        for item in items {
            if let Some(raw) = item.as_str()
                && let Some(pattern) = normalize_holdout_pattern(raw)
                && !patterns.contains(&pattern)
            {
                patterns.push(pattern);
            }
        }
    }
    Some(Manifest {
        groups: vec![Group {
            name: String::from(HOLDOUT_LOCK_GROUP),
            reason: String::from(HOLDOUT_LOCK_REASON),
            patterns,
            edit: EditRule::Deny,
            excluded: Vec::new(),
            source: String::from(HOLDOUT_LOCK_SOURCE),
        }],
        doors: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{
        EditRule, Scope, git_state_manifest, manifest_grown, parse_manifest, plugin_group, scope_of,
    };

    const SAMPLE: &str = r#"
# comment
[[group]]
name = "ratchets"
reason = "Recorded thresholds only rise."
paths = [
    "quality/**",
]
exclude = ["quality/tmp/**"]

[[group]]
name = "harness"
reason = 'Locked.'
edit = "deny"
paths = [".claude/hooks/**", "~/.claude/settings.json"]

[[group]]
name = "test-contracts"
reason = "Append-only\n\"contracts\"\\t\r\t"
edit = "append"
paths = ["tests/contracts/**"]

[[door]]
name = "one-way"
reason = "Irreversible"
none = "none yet"
on = "removal"
"#;

    #[test]
    fn parses_manifest_and_matches_scopes_and_groups() -> Result<(), String> {
        let manifest = parse_manifest(SAMPLE)?;
        assert_eq!(manifest.groups.len(), 3);
        assert_eq!(manifest.doors.len(), 1);
        assert_eq!(
            manifest
                .group_of("quality/thresholds.toml", Scope::Repository)
                .map(|g| g.name.as_str()),
            Some("ratchets")
        );
        assert_eq!(manifest.group_of("quality/tmp/x", Scope::Repository), None);
        assert_eq!(
            manifest
                .group_of(".claude/settings.json", Scope::Home)
                .map(|g| g.name.as_str()),
            Some("harness")
        );
        assert_eq!(
            manifest
                .group_below(".", Scope::Repository)
                .map(|g| g.name.as_str()),
            Some("harness")
        );
        assert_eq!(
            manifest
                .group_below("tests/contracts", Scope::Repository)
                .map(|g| g.name.as_str()),
            Some("test-contracts")
        );
        let att_m = super::attestation_lock_manifest(Some(Path::new("/tmp/custom-att/")));
        assert_eq!(
            att_m
                .group_of(".ratchet/attestations/reviewer.key", Scope::Home)
                .map(|g| g.name.as_str()),
            Some("attestation-lock")
        );
        assert_eq!(
            att_m
                .group_of("/tmp/custom-att/demo/abc.sig.json", Scope::Absolute)
                .map(|g| g.name.as_str()),
            Some("attestation-lock")
        );
        assert!(manifest.groups[2].is_additive_locked());
        let gt_toml = "[[group]]\nname = \"ground-truth\"\nreason = \"Immutable.\"\nedit = \"append\"\npaths = [\"tests/ground-truth/**\"]\n";
        let gt_manifest = parse_manifest(gt_toml)?;
        assert!(gt_manifest.groups[0].is_additive_locked());
        assert_eq!(scope_of("/abs/path"), Scope::Absolute);
        let locked = manifest.with_manifest_lock();
        assert_eq!(locked.groups[0].name, "manifest-file");
        assert_eq!(
            locked.with_manifest_lock().groups.len(),
            locked.groups.len()
        );
        let gone = manifest.as_gone();
        assert_eq!(gone.groups[0].edit, EditRule::Deny);
        let with_plugin = manifest.with_plugin_group(Some(Path::new("/opt/ratchet")));
        assert_eq!(with_plugin.groups[0].name, "plugin");
        assert_eq!(plugin_group(Some(Path::new("relative"))).name, "plugin");
        assert_eq!(plugin_group(None).name, "plugin");
        assert!(
            git_state_manifest()
                .group_of(".git/hooks/pre-commit", Scope::Repository)
                .is_some()
        );
        assert_eq!(
            super::attestation_lock_manifest(Some(Path::new("relative"))).groups[0]
                .patterns
                .len(),
            2
        );
        Ok(())
    }

    #[test]
    fn manifest_grown_allows_appends_and_rejects_edits_and_overlaps() -> Result<(), String> {
        let before = parse_manifest(SAMPLE)?;
        let extended = format!(
            "{SAMPLE}\n[[group]]\nname = \"extra\"\nreason = \"Extra\"\npaths = [\"extra/**\"]\n[[door]]\nname = \"default-on\"\nreason = \"Default on\"\npaths = [\"db/**\"]\n"
        );
        assert_eq!(manifest_grown(&before, &extended), None);
        assert!(manifest_grown(&before, "bad").is_some());
        let shrunk = "[[group]]\nname = \"ratchets\"\nreason = \"x\"\npaths = []\n";
        assert!(manifest_grown(&before, shrunk).is_some());
        let mutated_group = SAMPLE.replace("Recorded thresholds only rise.", "Changed");
        assert!(manifest_grown(&before, &mutated_group).is_some());
        let no_doors = SAMPLE.split("[[door]]").next().unwrap_or("");
        assert!(manifest_grown(&before, no_doors).is_some());
        let mutated_door = SAMPLE.replace("Irreversible", "Changed");
        assert!(manifest_grown(&before, &mutated_door).is_some());
        let overlap = SAMPLE.replace("\"quality/**\",", "\"quality/**\", \"tests/contracts/**\",");
        assert!(manifest_grown(&before, &overlap).is_some());
        assert_eq!(
            super::attestation_lock_manifest(Some(Path::new("relative"))).groups[0]
                .patterns
                .len(),
            2
        );
        Ok(())
    }

    #[test]
    fn parse_manifest_rejects_malformed_inputs() {
        let bad_cases = [
            "",
            "[group]",
            "[[ ]]",
            "[[group]",
            "[[other]]\nname = \"a\"\nreason = \"b\"\npaths = []",
            "name = \"a\"",
            "[[group]]\n123 = \"a\"",
            "[[group]]\nname \"a\"",
            "[[group]]\nunknown = \"a\"",
            "[[group]]\nname = 123",
            "[[group]]\nname = \"unterminated",
            "[[group]]\nname = 'unterminated",
            "[[group]]\nname = \"\\q\"",
            "[[group]]\nname = \"\\",
            "[[group]]\npaths = \"not-array\"",
            "[[group]]\npaths = [\"a\" \"b\"]",
            "[[group]]\nreason = \"x\"\npaths = []",
            "[[group]]\nname = \"a\"\npaths = []",
            "[[group]]\nname = \"a\"\nreason = \"b\"",
            "[[group]]\nname = \"a\"\nreason = \"b\"\npaths = [\"../x\"]",
            "[[group]]\nname = \"a\"\nreason = \"b\"\npaths = []\nedit = \"bad\"",
            "[[door]]\nname = \"a\"\nreason = \"b\"",
            "[[door]]\nname = \"a\"\nreason = \"b\"\npaths = [\"x\"]\non = \"bad\"",
            "[[group]]\npaths = [123]",
            "[[group]]\nreason = 123",
            "[[group]]\nedit = 123",
            "[[group]]\non = 123",
            "[[group]]\nnone = 123",
            "[[group]]\nexclude = 123",
            "[[door]]\nname = \"a\"\nreason = \"b\"\npaths = [\"../x\"]",
            "[[group]]\nname = \"\"\n[[group]]\nname = \"b\"\nreason = \"r\"\npaths = []",
            "[[group]]\nname = \"a\"\nreason = \"b\"\npaths = []\nexclude = [\"../x\"]",
            "[[group]]\nname = ",
            "[[group]]\n= \"a\"",
            "[[group]]\nname = \"a\"\nreason = \"b\"\npaths = []\n[[group]]\nname = \"\"\n",
        ];
        for bad in bad_cases {
            assert!(parse_manifest(bad).is_err(), "expected error for {bad:?}");
        }
    }

    #[test]
    fn parse_manifest_skips_universe_sections_and_parses_holdout_lock() -> Result<(), String> {
        let with_universe = format!(
            "{SAMPLE}\n[universe]\npaths = [\"src/**\"]\n\n[[universe.excluded]]\npath = \"gen/**\"\nreason = \"generated\"\n\n[[group]]\nname = \"after\"\nreason = \"After universe\"\npaths = [\"after/**\"]\n"
        );
        let parsed = parse_manifest(&with_universe)?;
        assert!(parsed.group_of("after/a.py", Scope::Repository).is_some());
        let trailing_universe = format!("{SAMPLE}\n[universe.extra]\npaths = [\"x/**\"]");
        assert!(parse_manifest(&trailing_universe).is_ok());

        assert!(super::parse_holdout_lock("not-json").is_none());
        assert!(super::parse_holdout_lock("{\"active\": false}").is_none());
        assert!(
            super::parse_holdout_lock("{\"active\": true}").is_some_and(|m| {
                m.group_of(".ratchet/holdout-lock.json", Scope::Repository)
                    .map(|g| g.name.as_str())
                    == Some("holdout-lock")
            })
        );
        assert!(super::parse_holdout_lock(
            r#"{"version":1,"slug":"demo","active":true,"paths":["./tests/acceptance/test_a.py","tests/acceptance/test_a.py","","/abs","../escape",123]}"#,
        )
        .is_some_and(|m| {
            m.group_of(".ratchet/holdout-lock.json", Scope::Repository)
                .map(|g| g.name.as_str())
                == Some("holdout-lock")
                && m.group_of("tests/acceptance/test_a.py", Scope::Repository)
                    .map(|g| g.name.as_str())
                    == Some("holdout-lock")
                && m.group_of("src/app.py", Scope::Repository).is_none()
        }));
        assert_eq!(
            super::attestation_lock_manifest(Some(Path::new("relative"))).groups[0]
                .patterns
                .len(),
            2
        );
        Ok(())
    }

    #[test]
    fn plugin_group_locks_ratchet_bin_cache() -> Result<(), String> {
        let manifest = parse_manifest(SAMPLE)?.with_plugin_group(None);
        let bin_file = manifest.group_of(".ratchet/bin/1.0.3/linux-x86_64/ratchet", Scope::Home);
        assert_eq!(bin_file.map(|g| g.name.as_str()), Some("plugin"));
        assert!(bin_file.is_some_and(super::Group::is_locked));
        let bin_dir = manifest.group_of(".ratchet/bin", Scope::Home);
        assert_eq!(bin_dir.map(|g| g.name.as_str()), Some("plugin"));
        assert!(bin_dir.is_some_and(super::Group::is_locked));
        let opencode_home = manifest.group_of(
            ".config/opencode/ratchet/hooks/ratchet-hook.sh",
            Scope::Home,
        );
        assert_eq!(opencode_home.map(|g| g.name.as_str()), Some("plugin"));
        let pi_git_home = manifest.group_of(
            ".pi/agent/git/github.com/Simon-GitHub-Code/ratchet/package.json",
            Scope::Home,
        );
        assert_eq!(pi_git_home.map(|g| g.name.as_str()), Some("plugin"));

        let ask_only = parse_manifest(
            "[[group]]\nname = \"ratchets\"\nreason = \"Only rises.\"\npaths = [\"quality/**\"]\n",
        )
        .unwrap_or_default()
        .with_manifest_lock();
        assert_eq!(
            ask_only
                .group_below(".", Scope::Repository)
                .map(|g| g.name.as_str()),
            Some("ratchets")
        );
        assert_eq!(
            ask_only
                .group_below_with_root(".", Scope::Repository, true)
                .map(|g| g.name.as_str()),
            Some("manifest-file")
        );
        assert_eq!(
            ask_only
                .with_plugin_group(Some(Path::new("/opt/ratchet")))
                .group_below("", Scope::Absolute),
            None
        );
        Ok(())
    }

    #[test]
    fn parses_guard_manifest_from_ratchet_config() {
        let ok = super::parse_manifest_from_ratchet_config(
            "[project]\nname = \"m\"\nschema_version = 1\n[[guard]]\nname = \"ratchets\"\nmode = \"deny\"\npaths = [\"quality/**\"]\n[[guard]]\nname = \"records\"\nmode = \"additive\"\npaths = [\"docs/adr/**\"]\n",
        );
        assert!(ok.as_ref().is_ok_and(|m| {
            m.groups.len() == 3
                && m.groups[0].is_locked()
                && m.groups[1].is_additive()
                && m.groups[2].name == super::MANIFEST_GROUP
        }));
        assert!(
            super::parse_manifest_from_ratchet_config(
                "[project]\nname = \"empty\"\nschema_version = 1\n"
            )
            .is_err()
        );
        assert!(super::parse_manifest_from_ratchet_config("not = [valid").is_err());
    }
}
