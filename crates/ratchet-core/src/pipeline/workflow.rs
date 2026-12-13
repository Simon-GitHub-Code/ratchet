use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::ci_ops::{markdown_section, markdown_tables, shell_split, to_json_pretty};
use crate::config::CONFIG_FILENAME;
use crate::gates::run_hooks_installed;
use crate::json::{JsonValue, parse_json};
use crate::owed::read_ledger;
use crate::pipeline::parity::stamp_run_start;
use crate::pipeline::records::{decline_drift, measure_drift};
use crate::pipeline::utils::question_proposals;
use crate::pipeline::{git_run, git_trimmed, today_iso};
use crate::runner::{
    MergeReadyOptions, SystemExecutor, evaluate_merge_ready_with_options, list_disputes,
    load_config_or_manifest,
};
use crate::toml::{TomlValue, parse_toml};

const OPTIONAL_PLUGINS: &[(&str, &str)] = &[
    ("mattpocock-skills", "mattpocock"),
    ("pstack", "pstack-claude"),
    ("impeccable", "impeccable"),
];

const STAGE_ROLES: &[&str] = &["spec", "holdout", "write", "critic", "review", "fix", "ui"];

#[derive(Debug, Clone, Default)]
#[allow(clippy::struct_excessive_bools)]
pub struct CompanionsOptions {
    pub check: bool,
    pub require_installed: bool,
    pub as_json: bool,
    pub preamble: bool,
    pub roles: bool,
    pub config: bool,
    pub discover: bool,
    pub home: Option<PathBuf>,
    pub root: Option<PathBuf>,
    pub plugin_dirs: BTreeMap<String, PathBuf>,
}

#[derive(Debug, Clone, Default)]
pub struct CompanionConfig {
    pub worker_preamble: String,
    pub preamble_lines: Vec<String>,
    pub roles: BTreeMap<String, Vec<String>>,
    pub playbooks: Vec<String>,
    pub warnings: Vec<String>,
    pub user_config: Option<PathBuf>,
    pub repo_config: Option<PathBuf>,
}

fn discover_plugin_root(
    plugin: &str,
    market: &str,
    home: &Path,
    overrides: &BTreeMap<String, PathBuf>,
) -> Option<PathBuf> {
    if let Some(p) = overrides.get(plugin) {
        return p.is_dir().then(|| p.clone());
    }
    let candidates = [
        home.join(".gemini/config/plugins").join(plugin),
        home.join(".claude/plugins/cache").join(market).join(plugin),
        home.join(".codex/plugins").join(plugin),
        home.join(".pi/agent/skills").join(plugin),
        home.join(".grok/installed-plugins").join(plugin),
        home.join(".config/opencode/plugins").join(plugin),
    ];
    for cand in candidates {
        if cand.join("skills").is_dir() {
            return Some(cand);
        }
        if cand.is_dir()
            && let Ok(entries) = fs::read_dir(&cand)
        {
            let mut vers: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir() && p.join("skills").is_dir())
                .collect();
            vers.sort();
            if let Some(last) = vers.pop() {
                return Some(last);
            }
        }
    }
    None
}

struct CompanionLayer {
    path: Option<PathBuf>,
    lines: Vec<String>,
    roles: BTreeMap<String, Vec<String>>,
    playbooks: Vec<String>,
    warnings: Vec<String>,
}

fn load_companion_layer(path: &Path, base: &Path, record_missing: bool) -> CompanionLayer {
    if !path.is_file() {
        return CompanionLayer {
            path: None,
            lines: Vec::new(),
            roles: BTreeMap::new(),
            playbooks: Vec::new(),
            warnings: Vec::new(),
        };
    }
    let Ok(raw) = fs::read_to_string(path) else {
        return CompanionLayer {
            path: Some(path.to_path_buf()),
            lines: Vec::new(),
            roles: BTreeMap::new(),
            playbooks: Vec::new(),
            warnings: vec![format!("{}: unreadable file", path.display())],
        };
    };
    let parsed = match parse_toml(&raw) {
        Ok(t) => t,
        Err(e) => {
            return CompanionLayer {
                path: Some(path.to_path_buf()),
                lines: Vec::new(),
                roles: BTreeMap::new(),
                playbooks: Vec::new(),
                warnings: vec![format!("{}: unreadable TOML ({e})", path.display())],
            };
        }
    };
    let comp = parsed.get("companions").and_then(TomlValue::as_table);
    let mut lines = Vec::new();
    let mut warnings = Vec::new();
    let mut files = parsed
        .get("worker_preamble_files")
        .and_then(TomlValue::as_string_list)
        .unwrap_or_default();
    if let Some(c) = comp {
        files.extend(
            c.get("worker_preamble_files")
                .and_then(TomlValue::as_string_list)
                .unwrap_or_default(),
        );
    }
    for raw_f in files {
        let p = if Path::new(&raw_f).is_absolute() {
            PathBuf::from(&raw_f)
        } else {
            base.join(&raw_f)
        };
        if p.is_file() {
            lines.push(format!("Read {} before anything else.", p.display()));
        } else if record_missing {
            warnings.push(format!("missing worker preamble file: {}", p.display()));
        }
    }
    lines.extend(
        parsed
            .get("worker_preamble_lines")
            .and_then(TomlValue::as_string_list)
            .unwrap_or_default(),
    );
    let mut roles = BTreeMap::new();
    let mut playbooks = Vec::new();
    if let Some(c) = comp {
        lines.extend(
            c.get("worker_preamble_lines")
                .and_then(TomlValue::as_string_list)
                .unwrap_or_default(),
        );
        if let Some(rtbl) = c.get("roles").and_then(TomlValue::as_table) {
            for (k, v) in rtbl {
                if let Some(list) = v.as_string_list() {
                    roles.insert(k.clone(), list);
                } else if let Some(s) = v.as_str() {
                    roles.insert(k.clone(), vec![s.to_owned()]);
                }
            }
        }
        playbooks.extend(
            c.get("playbooks")
                .and_then(TomlValue::as_string_list)
                .unwrap_or_default(),
        );
    }
    CompanionLayer {
        path: Some(path.to_path_buf()),
        lines,
        roles,
        playbooks,
        warnings,
    }
}

fn plugin_has_skill(plugin_root: &Path, skill: &str) -> bool {
    let skills_dir = plugin_root.join("skills");
    if skills_dir.join(skill).join("SKILL.md").is_file() {
        return true;
    }
    fs::read_dir(&skills_dir)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .any(|entry| entry.path().join(skill).join("SKILL.md").is_file())
}

fn is_skill_installed(
    skill: &str,
    discovered: &BTreeMap<String, PathBuf>,
    root: Option<&Path>,
    home: &Path,
) -> bool {
    if let Some((plugin, name)) = skill.split_once(':') {
        return discovered
            .get(plugin)
            .is_some_and(|p| plugin_has_skill(p, name));
    }
    if let Some(r) = root
        && (r
            .join(".agents/skills")
            .join(skill)
            .join("SKILL.md")
            .is_file()
            || r.join(".claude/skills")
                .join(skill)
                .join("SKILL.md")
                .is_file())
    {
        return true;
    }
    for base in [
        home.join(".agents/skills"),
        home.join(".claude/skills"),
        home.join(".gemini/skills"),
        home.join(".codex/skills"),
    ] {
        if base.join(skill).join("SKILL.md").is_file() {
            return true;
        }
    }
    discovered.values().any(|p| plugin_has_skill(p, skill))
}

#[must_use]
pub fn resolve_companion_config(
    root: Option<&Path>,
    home: Option<&Path>,
    overrides: &BTreeMap<String, PathBuf>,
) -> CompanionConfig {
    let resolved_home = home.map_or_else(
        || {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_default()
        },
        Path::to_path_buf,
    );
    let user_cfg_path = std::env::var_os("RATCHET_USER_CONFIG")
        .map_or_else(|| resolved_home.join(".ratchet/config.toml"), PathBuf::from);
    let user_base = user_cfg_path.parent().unwrap_or(&resolved_home);
    let user_layer = load_companion_layer(&user_cfg_path, user_base, true);
    let repo_layer = root.map_or_else(
        || CompanionLayer {
            path: None,
            lines: Vec::new(),
            roles: BTreeMap::new(),
            playbooks: Vec::new(),
            warnings: Vec::new(),
        },
        |r| load_companion_layer(&r.join(CONFIG_FILENAME), r, false),
    );
    let mut preamble_lines = Vec::new();
    for line in user_layer.lines.into_iter().chain(repo_layer.lines) {
        if !preamble_lines.contains(&line) {
            preamble_lines.push(line);
        }
    }
    let mut raw_roles = repo_layer.roles;
    for (k, v) in user_layer.roles {
        raw_roles.insert(k, v);
    }
    let mut discovered = BTreeMap::new();
    for &(plugin, market) in OPTIONAL_PLUGINS {
        if let Some(p) = discover_plugin_root(plugin, market, &resolved_home, overrides) {
            discovered.insert(plugin.to_owned(), p);
        }
    }
    for (name, p) in overrides {
        if p.is_dir() {
            discovered.insert(name.clone(), p.clone());
        }
    }
    let mut roles = BTreeMap::new();
    for (role, skills) in raw_roles {
        let kept: Vec<String> = skills
            .into_iter()
            .filter(|s| is_skill_installed(s, &discovered, root, &resolved_home))
            .collect();
        if !kept.is_empty() {
            roles.insert(role, kept);
        }
    }
    let playbooks = root.map_or_else(Vec::new, |r| {
        repo_layer
            .playbooks
            .into_iter()
            .filter(|pb| r.join(pb).is_file())
            .collect()
    });
    let mut warnings = user_layer.warnings;
    warnings.extend(repo_layer.warnings);
    CompanionConfig {
        worker_preamble: preamble_lines.join("\n"),
        preamble_lines,
        roles,
        playbooks,
        warnings,
        user_config: user_layer.path,
        repo_config: repo_layer.path,
    }
}

#[must_use]
#[allow(clippy::too_many_lines)]
pub fn run_companions(opts: &CompanionsOptions) -> (i32, String) {
    let home = opts.home.clone().unwrap_or_else(|| {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_default()
    });
    let cfg = resolve_companion_config(opts.root.as_deref(), Some(&home), &opts.plugin_dirs);
    if opts.preamble {
        let out = if cfg.worker_preamble.is_empty() {
            String::new()
        } else {
            format!("{}\n", cfg.worker_preamble)
        };
        return (0, out);
    }
    if opts.roles {
        let map: Vec<(String, JsonValue)> = cfg
            .roles
            .iter()
            .map(|(k, v)| {
                (
                    k.clone(),
                    JsonValue::Array(v.iter().cloned().map(JsonValue::Str).collect()),
                )
            })
            .collect();
        return (0, format!("{}\n", to_json_pretty(&JsonValue::Object(map))));
    }
    if opts.config {
        let stage_roles: Vec<(String, JsonValue)> = STAGE_ROLES
            .iter()
            .filter_map(|&st| {
                cfg.roles.get(st).map(|v| {
                    (
                        st.to_owned(),
                        JsonValue::Array(v.iter().cloned().map(JsonValue::Str).collect()),
                    )
                })
            })
            .collect();
        let all_roles: Vec<(String, JsonValue)> = cfg
            .roles
            .iter()
            .map(|(k, v)| {
                (
                    k.clone(),
                    JsonValue::Array(v.iter().cloned().map(JsonValue::Str).collect()),
                )
            })
            .collect();
        let obj = JsonValue::Object(vec![
            (
                String::from("worker_preamble"),
                JsonValue::Str(cfg.worker_preamble),
            ),
            (
                String::from("worker_preamble_lines"),
                JsonValue::Array(cfg.preamble_lines.into_iter().map(JsonValue::Str).collect()),
            ),
            (String::from("roles"), JsonValue::Object(stage_roles)),
            (String::from("all_roles"), JsonValue::Object(all_roles)),
            (
                String::from("playbooks"),
                JsonValue::Array(cfg.playbooks.into_iter().map(JsonValue::Str).collect()),
            ),
            (
                String::from("warnings"),
                JsonValue::Array(cfg.warnings.into_iter().map(JsonValue::Str).collect()),
            ),
            (
                String::from("user_config"),
                cfg.user_config
                    .map_or(JsonValue::Null, |p| JsonValue::Str(p.display().to_string())),
            ),
            (
                String::from("repo_config"),
                cfg.repo_config
                    .map_or(JsonValue::Null, |p| JsonValue::Str(p.display().to_string())),
            ),
        ]);
        return (0, format!("{}\n", to_json_pretty(&obj)));
    }
    if opts.discover {
        let mut found = Vec::new();
        for &(plugin, market) in OPTIONAL_PLUGINS {
            if let Some(p) = discover_plugin_root(plugin, market, &home, &opts.plugin_dirs) {
                found.push((plugin, p));
            }
        }
        if found.is_empty() {
            return (0, String::new());
        }
        let names = found.iter().map(|(n, _)| *n).collect::<Vec<_>>().join(", ");
        return (
            0,
            format!(
                "[companions.roles]\n# Discovered plugins ({names}); map skills to: {}\n",
                STAGE_ROLES.join(", ")
            ),
        );
    }
    if opts.as_json {
        let mut fields = Vec::new();
        for &(plugin, market) in OPTIONAL_PLUGINS {
            let installed =
                discover_plugin_root(plugin, market, &home, &opts.plugin_dirs).is_some();
            fields.push((plugin.to_owned(), JsonValue::Bool(installed)));
        }
        fields.push((
            String::from("worker_preamble"),
            JsonValue::Str(cfg.worker_preamble),
        ));
        let roles_val: Vec<(String, JsonValue)> = cfg
            .roles
            .iter()
            .map(|(k, v)| {
                (
                    k.clone(),
                    JsonValue::Array(v.iter().cloned().map(JsonValue::Str).collect()),
                )
            })
            .collect();
        fields.push((String::from("roles"), JsonValue::Object(roles_val)));
        return (
            0,
            format!("{}\n", to_json_pretty(&JsonValue::Object(fields))),
        );
    }
    let mut problems = Vec::new();
    for &(plugin, market) in OPTIONAL_PLUGINS {
        let root = discover_plugin_root(plugin, market, &home, &opts.plugin_dirs);
        if root.is_none() && opts.require_installed {
            problems.push(format!("companions: {plugin}: plugin not installed"));
        }
    }
    if !problems.is_empty() {
        return (1, format!("{}\n", problems.join("\n")));
    }
    if opts.check {
        return (0, String::from("companions: green\n"));
    }
    (0, String::new())
}

#[derive(Debug, Clone)]
pub struct LocalTicket {
    pub ticket_ref: String,
    pub number: Option<u64>,
    pub title: String,
    pub body: String,
    pub labels: Vec<String>,
    pub is_open: bool,
    pub blockers: Vec<String>,
    pub parent: Option<String>,
}

fn is_md_path(path: &str) -> bool {
    Path::new(path)
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("md"))
}

fn parse_status_line(body: &str) -> Option<String> {
    for line in body.lines() {
        let trimmed = line.trim();
        let low = trimmed.to_ascii_lowercase();
        let rest = low
            .strip_prefix("**status:**")
            .or_else(|| low.strip_prefix("status:"))
            .map(|r| &trimmed[trimmed.len() - r.len()..]);
        if let Some(r) = rest {
            let cleaned = r.trim().trim_matches('`').trim();
            if !cleaned.is_empty() {
                return Some(cleaned.to_owned());
            }
        }
    }
    None
}

fn parse_blockers(body: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in body.lines() {
        let trimmed = line.trim();
        let low = trimmed.to_ascii_lowercase();
        let rest = low
            .strip_prefix("**blocked by:**")
            .or_else(|| low.strip_prefix("blocked by:"))
            .map(|r| &trimmed[trimmed.len() - r.len()..]);
        if let Some(r) = rest {
            for tok in r.split([',', ' ']) {
                let t = tok.trim().trim_matches('`');
                if !t.is_empty()
                    && !t.eq_ignore_ascii_case("none")
                    && (is_md_path(t)
                        || t.starts_with('#')
                        || t.bytes().all(|b| b.is_ascii_digit()))
                {
                    out.push(t.to_owned());
                }
            }
        }
    }
    out
}

fn parse_parent(body: &str, ticket_ref: &str) -> Option<String> {
    for line in body.lines() {
        let trimmed = line.trim();
        let low = trimmed.to_ascii_lowercase();
        let rest = low
            .strip_prefix("**parent:**")
            .or_else(|| low.strip_prefix("parent:"))
            .map(|r| &trimmed[trimmed.len() - r.len()..]);
        if let Some(r) = rest
            && let Some(first) = r.split_whitespace().next()
        {
            let clean = first.trim_matches('`');
            if is_md_path(clean) {
                if let Some(parent_dir) = Path::new(ticket_ref).parent()
                    && !clean.starts_with(".scratch/")
                    && !clean.starts_with("docs/")
                {
                    return Some(parent_dir.join(clean).to_string_lossy().into_owned());
                }
                return Some(clean.to_owned());
            }
        }
    }
    None
}

#[must_use]
pub fn parse_local_ticket(ticket_ref: &str, body: &str) -> LocalTicket {
    let fname = Path::new(ticket_ref)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    let digits: String = fname.chars().take_while(char::is_ascii_digit).collect();
    let number = (!digits.is_empty())
        .then(|| digits.parse::<u64>().ok())
        .flatten();
    let title = body
        .lines()
        .find_map(|l| l.trim().strip_prefix("# ").map(str::trim))
        .unwrap_or(fname)
        .to_owned();
    let status = parse_status_line(body);
    let is_open = !status.as_deref().is_some_and(|s| {
        matches!(
            s.to_ascii_lowercase().as_str(),
            "resolved" | "closed" | "done" | "wontfix"
        )
    });
    let labels = status
        .into_iter()
        .filter(|_| is_open)
        .collect::<Vec<String>>();
    let blockers = parse_blockers(body);
    let parent = parse_parent(body, ticket_ref);
    LocalTicket {
        ticket_ref: ticket_ref.to_owned(),
        number,
        title,
        body: body.to_owned(),
        labels,
        is_open,
        blockers,
        parent,
    }
}

fn slug_of(title: &str, number: Option<u64>) -> String {
    let mut slug = String::new();
    let mut prev_dash = true;
    for ch in title.to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch);
            prev_dash = false;
        } else if !prev_dash {
            slug.push('-');
            prev_dash = true;
        }
    }
    let trimmed = slug.trim_matches('-');
    let truncated: String = trimmed.chars().take(40).collect();
    let clean = truncated.trim_matches('-');
    if !clean.is_empty() {
        return clean.to_owned();
    }
    number.map_or_else(|| String::from("ticket"), |n| format!("ticket-{n}"))
}

fn find_local_tickets(root: &Path) -> Vec<String> {
    let scratch = root.join(".scratch");
    let mut found = Vec::new();
    let Ok(features) = fs::read_dir(&scratch) else {
        return found;
    };
    for feat in features.flatten() {
        let issues = feat.path().join("issues");
        if let Ok(entries) = fs::read_dir(&issues) {
            for e in entries.flatten() {
                let p = e.path();
                if p.is_file()
                    && p.extension().is_some_and(|ext| ext == "md")
                    && let Ok(rel) = p.strip_prefix(root)
                {
                    found.push(rel.to_string_lossy().into_owned());
                }
            }
        }
    }
    found.sort();
    found
}

fn fetch_ticket(root: &Path, ticket_ref: &str) -> Option<LocalTicket> {
    let direct = root.join(ticket_ref);
    if direct.is_file() {
        let body = fs::read_to_string(&direct).ok()?;
        return Some(parse_local_ticket(ticket_ref, &body));
    }
    let stripped = ticket_ref.trim_start_matches('#');
    if let Ok(num) = stripped.parse::<u64>() {
        for rel in find_local_tickets(root) {
            if let Ok(body) = fs::read_to_string(root.join(&rel)) {
                let t = parse_local_ticket(&rel, &body);
                if t.number == Some(num) {
                    return Some(t);
                }
            }
        }
    }
    None
}

#[derive(Debug, Clone)]
pub struct PreflightFailure {
    pub check: String,
    pub detail: String,
    pub produce: String,
}

#[derive(Debug, Clone)]
pub struct PreflightReport {
    pub ticket_ref: String,
    pub ok: bool,
    pub failures: Vec<PreflightFailure>,
    pub number: Option<u64>,
    pub title: String,
    pub slug: String,
    pub branch: String,
    pub base: String,
    pub label: String,
    pub parent: Option<String>,
    pub worker_preamble: String,
    pub start: Option<JsonValue>,
}

impl PreflightReport {
    #[must_use]
    pub fn to_json_pretty(&self) -> String {
        let fails: Vec<JsonValue> = self
            .failures
            .iter()
            .map(|f| {
                JsonValue::Object(vec![
                    (String::from("check"), JsonValue::Str(f.check.clone())),
                    (String::from("detail"), JsonValue::Str(f.detail.clone())),
                    (String::from("produce"), JsonValue::Str(f.produce.clone())),
                ])
            })
            .collect();
        let mut fields = vec![
            (String::from("ref"), JsonValue::Str(self.ticket_ref.clone())),
            (String::from("ok"), JsonValue::Bool(self.ok)),
            (String::from("failures"), JsonValue::Array(fails)),
            (
                String::from("number"),
                self.number.map_or(JsonValue::Null, JsonValue::U64),
            ),
            (String::from("title"), JsonValue::Str(self.title.clone())),
            (String::from("slug"), JsonValue::Str(self.slug.clone())),
            (String::from("branch"), JsonValue::Str(self.branch.clone())),
            (String::from("base"), JsonValue::Str(self.base.clone())),
            (String::from("label"), JsonValue::Str(self.label.clone())),
            (
                String::from("parent"),
                self.parent
                    .as_ref()
                    .map_or(JsonValue::Null, |p| JsonValue::Str(p.clone())),
            ),
            (
                String::from("worker_preamble"),
                JsonValue::Str(self.worker_preamble.clone()),
            ),
        ];
        if let Some(ref start) = self.start {
            fields.push((String::from("start"), start.clone()));
        }
        to_json_pretty(&JsonValue::Object(fields))
    }
}

fn at_a_ticket_path(ticket_ref: &str, root: &Path) -> bool {
    let Ok(canon_root) = fs::canonicalize(root) else {
        return false;
    };
    let candidate = root.join(ticket_ref);
    let Ok(canon_file) = fs::canonicalize(&candidate) else {
        return false;
    };
    let Ok(rel) = canon_file.strip_prefix(&canon_root) else {
        return false;
    };
    let parts: Vec<&str> = rel
        .components()
        .filter_map(|c| c.as_os_str().to_str())
        .collect();
    if parts.len() != 4 || parts[0] != ".scratch" || parts[2] != "issues" || !is_md_path(parts[3]) {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if fs::symlink_metadata(&canon_file).is_ok_and(|m| m.nlink() != 1) {
            return false;
        }
    }
    true
}

fn branch_names_number(branch: &str, number: u64) -> bool {
    let needle = number.to_string();
    let bytes = branch.as_bytes();
    let mut start = 0;
    while let Some(pos) = branch[start..].find(&needle) {
        let abs = start + pos;
        let left_digit = abs > 0 && bytes[abs - 1].is_ascii_digit();
        let right_idx = abs + needle.len();
        let right_digit = right_idx < bytes.len() && bytes[right_idx].is_ascii_digit();
        if !left_digit && !right_digit {
            return true;
        }
        start = abs + 1;
    }
    false
}

#[must_use]
#[allow(clippy::too_many_lines)]
pub fn run_feature_preflight(
    root: &Path,
    ticket_ref: &str,
    explicit_base: Option<&str>,
    branch: Option<&str>,
) -> PreflightReport {
    let base = explicit_base.unwrap_or("main").to_owned();
    let label = String::from("ready-for-agent");
    let comp = resolve_companion_config(Some(root), None, &BTreeMap::new());
    let mut report = PreflightReport {
        ticket_ref: ticket_ref.to_owned(),
        ok: true,
        failures: Vec::new(),
        number: None,
        title: String::new(),
        slug: String::new(),
        branch: String::new(),
        base: base.clone(),
        label: label.clone(),
        parent: None,
        worker_preamble: comp.worker_preamble,
        start: None,
    };
    let mut fail = |check: &str, detail: String, produce: &str| {
        report.ok = false;
        report.failures.push(PreflightFailure {
            check: check.to_owned(),
            detail,
            produce: produce.to_owned(),
        });
    };
    if let Some(ticket) = fetch_ticket(root, ticket_ref) {
        if root.join(&ticket.ticket_ref).is_file() && !at_a_ticket_path(&ticket.ticket_ref, root) {
            fail(
                "ticket",
                format!(
                    "{ticket_ref}: a local ticket is a file at .scratch/<feature>/issues/<name>.md with no second name (a hard link), the one file the guard asks the owner about before an agent writes the agent-ready label"
                ),
                "write local tickets under .scratch/<feature>/issues/<name>.md",
            );
        } else {
            report.number = ticket.number;
            report.title.clone_from(&ticket.title);
            report.slug = slug_of(&ticket.title, ticket.number);
            report.branch = match ticket.number {
                Some(n) => format!("feature/{n}-{}", report.slug),
                None => format!("feature/{}", report.slug),
            };
            report.parent.clone_from(&ticket.parent);
            if !ticket.is_open {
                fail(
                    "open",
                    format!("{} is not open", ticket.ticket_ref),
                    "a closed ticket is done or rejected; pick an open one",
                );
            }
            let intent = markdown_section(&ticket.body, "## Intent & Invariants");
            let conj = markdown_section(&ticket.body, "## Conjecture");
            let combined_len = intent.trim().len() + conj.trim().len();
            if combined_len < 40 {
                fail(
                    "conjecture",
                    format!(
                        "{} lacks `## Intent & Invariants` (or `## Conjecture`) with at least 40 characters",
                        ticket.ticket_ref
                    ),
                    "the owner adds `## Intent & Invariants` to the ticket",
                );
            }
            if !ticket.labels.iter().any(|l| l == &label) {
                fail(
                    "label",
                    format!(
                        "{} does not carry `{label}`; labels: {:?}",
                        ticket.ticket_ref, ticket.labels
                    ),
                    "the owner applies the ready-for-agent label",
                );
            }
            for blocker_ref in &ticket.blockers {
                let resolved = if is_md_path(blocker_ref) {
                    Path::new(&ticket.ticket_ref)
                        .parent()
                        .map(|d| d.join(blocker_ref))
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned()
                } else {
                    blocker_ref.clone()
                };
                match fetch_ticket(root, &resolved) {
                    None => fail(
                        "blocked",
                        format!("{}: blocker {blocker_ref} was not found", ticket.ticket_ref),
                        "build the blocking tickets first",
                    ),
                    Some(b) if b.is_open => fail(
                        "blocked",
                        format!(
                            "{}: blocker {} is still open",
                            ticket.ticket_ref, b.ticket_ref
                        ),
                        "build the blocking tickets first",
                    ),
                    Some(_) => {}
                }
            }
        }
    } else {
        fail(
            "ticket",
            format!("{ticket_ref}: no such ticket (a number on the tracker, or a file path)"),
            "open an issue on the tracker or write a local ticket under .scratch/<feature>/issues/<name>.md",
        );
    }
    match git_run(root, &["status", "--porcelain", "--untracked-files=all"]) {
        None => fail(
            "clean",
            format!("{} is not a git checkout", root.display()),
            "commit or stash the working tree",
        ),
        Some(st) if !st.trim().is_empty() => fail(
            "clean",
            format!("the working tree has changes:\n{}", st.trim()),
            "commit or stash the working tree",
        ),
        Some(_) => {
            if let Some(expected_branch) = branch {
                let head_b =
                    git_trimmed(root, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap_or_default();
                if head_b != expected_branch {
                    fail(
                        "branch",
                        format!("HEAD is `{head_b}`, not `{expected_branch}`"),
                        "`git switch -c <branch> <base>`",
                    );
                }
                if expected_branch == base {
                    fail(
                        "branch",
                        format!("`{expected_branch}` is the base branch"),
                        "`git switch -c <branch> <base>`",
                    );
                } else if let Some(num) = report.number
                    && !branch_names_number(expected_branch, num)
                {
                    let suggested = format!("git switch -c {} {base}", report.branch);
                    fail(
                        "branch",
                        format!(
                            "`{expected_branch}` does not name ticket #{num}; refusing to lock another ticket's branch"
                        ),
                        &suggested,
                    );
                }
            }
        }
    }
    if root.join("docs/process/binding.md").is_file() {
        let hooks = run_hooks_installed(root);
        if !hooks.passed {
            let detail = hooks
                .lines
                .first()
                .map_or("git hooks are not installed", String::as_str)
                .to_owned();
            fail("hooks", detail, "ratchet gate hooks-install");
        }
    }
    let ledger = read_ledger(root);
    let fill_count = ledger.entries.iter().filter(|e| e.is_fill_first()).count();
    if fill_count > 0 {
        fail(
            "fill",
            format!(
                "{fill_count} owed items an agent writes from the repository are not written yet"
            ),
            "/ratchet:fill",
        );
    }
    if let Some(expected_branch) = branch
        && report.ok
        && let Some(head_sha) = git_trimmed(
            root,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("refs/heads/{expected_branch}"),
            ],
        )
    {
        let forge = if git_run(root, &["remote", "get-url", "origin"]).is_some() {
            let ref_name = format!("refs/heads/{expected_branch}");
            let remote = git_run(root, &["ls-remote", "origin", &ref_name]).and_then(|listed| {
                listed
                    .lines()
                    .filter_map(|l| l.split_once('\t'))
                    .find(|&(_, n)| n == ref_name)
                    .map(|(s, _)| s.to_owned())
            });
            JsonValue::Object(vec![
                (
                    String::from("remote"),
                    remote.map_or(JsonValue::Null, JsonValue::Str),
                ),
                (String::from("pull_requests"), JsonValue::Array(Vec::new())),
            ])
        } else {
            JsonValue::Null
        };
        report.start = Some(JsonValue::Object(vec![
            (
                String::from("branch"),
                JsonValue::Str(expected_branch.to_owned()),
            ),
            (String::from("head"), JsonValue::Str(head_sha)),
            (String::from("forge"), forge),
        ]));
        stamp_run_start(root, Some(expected_branch));
    }
    report
}

#[derive(Debug, Clone)]
pub struct SplitPart {
    pub title: String,
    pub promises: Vec<String>,
    pub summary: String,
    pub after: Vec<usize>,
}

fn extract_checkbox_promises(body: &str) -> Vec<String> {
    body.lines()
        .filter_map(|line| {
            let t = line.trim();
            t.strip_prefix("- [ ] ")
                .or_else(|| t.strip_prefix("* [ ] "))
                .map(|s| s.trim().to_owned())
        })
        .filter(|s| !s.is_empty())
        .collect()
}

fn parse_split_parts(plan_val: &JsonValue) -> Vec<SplitPart> {
    let Some(arr) = plan_val.get("parts").and_then(JsonValue::as_array) else {
        return Vec::new();
    };
    let mut parts = Vec::new();
    for (idx, item) in arr.iter().enumerate() {
        if item.as_object().is_none() {
            continue;
        }
        let title = item
            .get("title")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        let summary = item
            .get("summary")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        let promises = item
            .get("promises")
            .and_then(JsonValue::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(JsonValue::as_str)
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let after = item.get("after").and_then(JsonValue::as_array).map_or_else(
            || if idx > 0 { vec![idx - 1] } else { Vec::new() },
            |a| {
                a.iter()
                    .filter_map(JsonValue::as_u64)
                    .filter_map(|u| usize::try_from(u).ok())
                    .collect()
            },
        );
        parts.push(SplitPart {
            title,
            promises,
            summary,
            after,
        });
    }
    parts
}

#[allow(clippy::needless_pass_by_value)]
fn wf_io_err(e: std::io::Error) -> String {
    e.to_string()
}

#[allow(clippy::missing_errors_doc, clippy::too_many_lines)]
pub fn run_split(
    root: &Path,
    action: &str,
    ticket_ref: &str,
    plan_path: &Path,
) -> Result<(Vec<String>, Vec<String>), String> {
    let raw = fs::read_to_string(plan_path).map_err(wf_io_err)?;
    let plan_val = parse_json(&raw).map_err(|e| e.to_string())?;
    let Some(parent) = fetch_ticket(root, ticket_ref) else {
        return Ok((Vec::new(), vec![String::from("the ticket is not there")]));
    };
    let label = String::from("ready-for-agent");
    let parts = parse_split_parts(&plan_val);
    let mut refused = Vec::new();
    if !parent.labels.iter().any(|l| l == &label) {
        refused.push(format!(
            "the ticket does not carry `{label}` now, so there is no agreement to inherit"
        ));
    }
    if parent
        .body
        .lines()
        .any(|l| l.trim().starts_with("Split from:"))
    {
        refused.push(String::from(
            "the ticket is itself a part, and a part is not split again: the owner is asked",
        ));
    }
    if parts.len() < 2 {
        refused.push(String::from("a split has two parts at least"));
    }
    for (idx, p) in parts.iter().enumerate() {
        if p.title.is_empty() {
            refused.push(format!("part {} has no title", idx + 1));
        }
    }
    let parent_promises = extract_checkbox_promises(&parent.body);
    let mut seen_counts: BTreeMap<String, usize> = BTreeMap::new();
    for p in &parts {
        for pr in &p.promises {
            *seen_counts.entry(pr.clone()).or_insert(0) += 1;
        }
    }
    let mut expected_counts: BTreeMap<String, usize> = BTreeMap::new();
    for pr in &parent_promises {
        *expected_counts.entry(pr.clone()).or_insert(0) += 1;
    }
    if seen_counts != expected_counts {
        refused.push(String::from(
            "split parts must partition every `- [ ]` promise of the parent exactly once",
        ));
    }
    if !refused.is_empty() || action == "check" {
        return Ok((Vec::new(), refused));
    }
    let parent_full = root.join(&parent.ticket_ref);
    let folder = parent_full.parent().unwrap_or(root);
    let mut max_num = 0u64;
    for e in fs::read_dir(folder).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let d: String = name.chars().take_while(char::is_ascii_digit).collect();
        if let Ok(n) = d.parse::<u64>() {
            max_num = max_num.max(n);
        }
    }
    let mut names: Vec<String> = Vec::new();
    let mut children = Vec::new();
    for (idx, part) in parts.iter().enumerate() {
        max_num += 1;
        let slug = slug_of(&part.title, Some(max_num));
        let filename = format!("{max_num:02}-{slug}.md");
        let mut waits: Vec<String> = part
            .after
            .iter()
            .copied()
            .filter(|&a| a < idx)
            .map(|a| names[a].clone())
            .collect();
        if idx == 0 {
            for b in &parent.blockers {
                waits.insert(0, b.clone());
            }
        }
        let blocked_str = if waits.is_empty() {
            String::from("none")
        } else {
            waits.join(", ")
        };
        let mut body = format!(
            "# {}\n\n**Status:** `{label}`\n\nSplit from: {}\nBlocked by: {blocked_str}\n\n## What to build\n\n{}\n\n## Acceptance criteria\n\n",
            part.title,
            parent.ticket_ref,
            if part.summary.is_empty() {
                &part.title
            } else {
                &part.summary
            }
        );
        for pr in &part.promises {
            body.push_str("- [ ] ");
            body.push_str(pr);
            body.push('\n');
        }
        for heading in ["## Intent & Invariants", "## Conjecture", "## Operability"] {
            let sec = markdown_section(&parent.body, heading);
            if !sec.trim().is_empty() {
                body.push('\n');
                body.push_str(heading);
                body.push_str("\n\n");
                body.push_str(sec.trim());
                body.push('\n');
            }
        }
        let dest = folder.join(&filename);
        fs::write(&dest, body).map_err(wf_io_err)?;
        let rel = dest
            .strip_prefix(root)
            .unwrap_or(&dest)
            .to_string_lossy()
            .into_owned();
        names.push(filename);
        children.push(rel);
    }
    Ok((children, Vec::new()))
}

#[derive(Debug, Clone)]
pub struct RouteStep {
    pub stage: String,
    pub command: String,
    pub why: String,
    pub then: String,
}

#[derive(Debug, Clone)]
pub struct RouteStateHeader {
    pub branch: String,
    pub dirty: bool,
    pub pr_ci: String,
    pub disputes: usize,
    pub owed: usize,
    pub ready: usize,
}

impl RouteStateHeader {
    #[must_use]
    pub fn format_line(&self) -> String {
        let branch_tag = if self.dirty {
            format!("{}*", self.branch)
        } else {
            self.branch.clone()
        };
        format!(
            "state: branch={branch_tag} | pr={} | disputes={} | owed={} | ready={}",
            self.pr_ci, self.disputes, self.owed, self.ready
        )
    }

    #[must_use]
    pub fn to_json(&self) -> JsonValue {
        JsonValue::Object(vec![
            (String::from("branch"), JsonValue::Str(self.branch.clone())),
            (String::from("dirty"), JsonValue::Bool(self.dirty)),
            (String::from("pr_ci"), JsonValue::Str(self.pr_ci.clone())),
            (
                String::from("disputes"),
                JsonValue::U64(self.disputes as u64),
            ),
            (String::from("owed"), JsonValue::U64(self.owed as u64)),
            (String::from("ready"), JsonValue::U64(self.ready as u64)),
        ])
    }
}

#[derive(Debug, Clone, Default)]
#[allow(clippy::struct_excessive_bools)]
pub struct RouteOptions {
    pub offline: bool,
    pub fast: bool,
    pub as_json: bool,
    pub decline: Option<String>,
    pub summary: bool,
    pub fleet: bool,
    pub repos: Vec<PathBuf>,
}

fn ready_local_tickets(root: &Path) -> Vec<LocalTicket> {
    let mut ready = Vec::new();
    for rel in find_local_tickets(root) {
        if let Ok(body) = fs::read_to_string(root.join(&rel)) {
            let t = parse_local_ticket(&rel, &body);
            if t.is_open && t.labels.iter().any(|l| l == "ready-for-agent") {
                ready.push(t);
            }
        }
    }
    ready
}

#[must_use]
pub fn decide_route_step(root: &Path) -> RouteStep {
    if !root.join(".git").exists() {
        return RouteStep {
            stage: String::from("init"),
            command: String::from("/ratchet:init"),
            why: String::from("not a git repository yet"),
            then: String::from("/ratchet:adopt"),
        };
    }
    let has_binding =
        root.join(CONFIG_FILENAME).is_file() || root.join("docs/process/binding.md").is_file();
    if !has_binding {
        return RouteStep {
            stage: String::from("adopt"),
            command: String::from("/ratchet:adopt"),
            why: String::from("no ratchet.toml or docs/process/binding.md found"),
            then: String::from("/ratchet:next"),
        };
    }
    let open_disputes = list_disputes(root)
        .into_iter()
        .filter(|d| d.status == "open")
        .count();
    if open_disputes > 0 {
        return RouteStep {
            stage: String::from("dispute"),
            command: String::from("/ratchet:dispute"),
            why: format!("{open_disputes} open dispute(s) in docs/disputes/"),
            then: String::from("/ratchet:next"),
        };
    }
    let ledger = read_ledger(root);
    let fill_count = ledger.entries.iter().filter(|e| e.is_fill_first()).count();
    if fill_count > 0 {
        return RouteStep {
            stage: String::from("fill"),
            command: String::from("/ratchet:fill"),
            why: format!("{fill_count} owed item(s) waiting to be filled"),
            then: String::from("/ratchet:next"),
        };
    }
    let ready = ready_local_tickets(root);
    if ready.len() > 1 {
        return RouteStep {
            stage: String::from("drain"),
            command: String::from("/ratchet:drain"),
            why: format!("{} agent-ready tickets queued", ready.len()),
            then: String::from("/ratchet:next"),
        };
    }
    if let Some(first) = ready.first() {
        return RouteStep {
            stage: String::from("feature"),
            command: format!("/ratchet:feature {}", first.ticket_ref),
            why: format!("ticket {} is ready-for-agent", first.ticket_ref),
            then: String::from("/ratchet:next"),
        };
    }
    RouteStep {
        stage: String::from("ready"),
        command: String::from("ratchet check"),
        why: String::from("repository is clean with no queued tickets"),
        then: String::from("file a ticket or cut a feature branch"),
    }
}

fn route_state_header(root: &Path, offline: bool) -> RouteStateHeader {
    let branch = git_trimmed(root, &["rev-parse", "--abbrev-ref", "HEAD"])
        .unwrap_or_else(|| String::from("none"));
    let dirty = git_run(root, &["status", "--porcelain"]).is_some_and(|s| !s.trim().is_empty());
    let has_origin = git_run(root, &["remote", "get-url", "origin"]).is_some();
    let pr_ci = if !has_origin {
        String::from("local")
    } else if offline {
        String::from("offline")
    } else {
        String::from("none")
    };
    let disputes = list_disputes(root)
        .into_iter()
        .filter(|d| d.status == "open")
        .count();
    let owed = read_ledger(root).entries.len();
    let ready = ready_local_tickets(root).len();
    RouteStateHeader {
        branch,
        dirty,
        pr_ci,
        disputes,
        owed,
        ready,
    }
}

#[must_use]
#[allow(clippy::too_many_lines)]
pub fn run_route(root: &Path, opts: &RouteOptions) -> (i32, String) {
    if let Some(ref event) = opts.decline {
        if event == "drift" {
            return match decline_drift(root) {
                Ok(msg) => (0, format!("{msg}\n")),
                Err((code, msg)) => (code, format!("{msg}\n")),
            };
        }
        return (
            2,
            format!("route: unknown event '{event}' to decline (expected 'drift')\n"),
        );
    }
    if opts.fleet || !opts.repos.is_empty() {
        let repos = if opts.repos.is_empty() {
            let mut kids: Vec<PathBuf> = fs::read_dir(root)
                .ok()
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.is_dir()
                        && !p
                            .file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| n.starts_with('.'))
                        && p.join(".git").exists()
                })
                .collect();
            kids.sort();
            if kids.is_empty() && root.join(".git").exists() {
                kids.push(root.to_path_buf());
            }
            kids
        } else {
            opts.repos.clone()
        };
        if opts.as_json {
            let entries: Vec<JsonValue> = repos
                .iter()
                .map(|r| {
                    let step = decide_route_step(r);
                    let hdr = route_state_header(r, opts.offline);
                    let name = r
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("repo")
                        .to_owned();
                    JsonValue::Object(vec![
                        (
                            String::from("root"),
                            JsonValue::Str(r.display().to_string()),
                        ),
                        (String::from("name"), JsonValue::Str(name)),
                        (String::from("state"), hdr.to_json()),
                        (String::from("stage"), JsonValue::Str(step.stage)),
                        (String::from("command"), JsonValue::Str(step.command)),
                        (String::from("why"), JsonValue::Str(step.why)),
                        (String::from("then"), JsonValue::Str(step.then)),
                    ])
                })
                .collect();
            let payload =
                JsonValue::Object(vec![(String::from("fleet"), JsonValue::Array(entries))]);
            return (0, format!("{}\n", to_json_pretty(&payload)));
        }
        if repos.is_empty() {
            return (0, String::from("fleet: no git repositories found\n"));
        }
        let mut out = format!("fleet: {} repository(ies)\n", repos.len());
        for r in &repos {
            let step = decide_route_step(r);
            let hdr = route_state_header(r, opts.offline);
            let name = r.file_name().and_then(|n| n.to_str()).unwrap_or("repo");
            let mode = if r.join(CONFIG_FILENAME).is_file()
                || r.join("docs/process/binding.md").is_file()
            {
                "method"
            } else {
                "safety"
            };
            let _ = writeln!(
                out,
                "- {name} [{mode}] branch={} | next: {} (disputes={}, owed={}, ready={})",
                hdr.branch, step.command, hdr.disputes, hdr.owed, hdr.ready
            );
        }
        return (0, out);
    }
    let step = decide_route_step(root);
    let mut also = Vec::new();
    if !opts.fast {
        also.extend(question_proposals(root));
        if let Some(p) = measure_drift(root, 15).proposal {
            also.push(p);
        }
    }
    let header = opts.summary.then(|| route_state_header(root, opts.offline));
    if opts.as_json {
        let mut fields = vec![
            (String::from("stage"), JsonValue::Str(step.stage)),
            (String::from("command"), JsonValue::Str(step.command)),
            (String::from("why"), JsonValue::Str(step.why)),
            (String::from("then"), JsonValue::Str(step.then)),
            (
                String::from("also"),
                JsonValue::Array(also.into_iter().map(JsonValue::Str).collect()),
            ),
        ];
        if let Some(hdr) = header {
            fields.push((String::from("state"), hdr.to_json()));
        }
        return (
            0,
            format!("{}\n", to_json_pretty(&JsonValue::Object(fields))),
        );
    }
    let mut out = String::new();
    if let Some(hdr) = header {
        out.push_str(&hdr.format_line());
        out.push('\n');
    }
    let _ = writeln!(out, "next: {}", step.command);
    let _ = writeln!(out, "why: {}", step.why);
    let _ = writeln!(out, "then: {}", step.then);
    for line in also {
        let _ = writeln!(out, "also: {line}");
    }
    (0, out)
}

fn local_default_branch(root: &Path) -> Option<String> {
    for candidate in ["main", "master"] {
        if git_trimmed(
            root,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("refs/heads/{candidate}^{{commit}}"),
            ],
        )
        .is_some()
        {
            return Some(candidate.to_owned());
        }
    }
    None
}

fn add_detach_worktree(top: &Path, commit: &str, label: &str) -> Option<PathBuf> {
    let tree_dir = std::env::temp_dir().join(format!(
        "ratchet-merge-{label}-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    ));
    git_run(
        top,
        &[
            "worktree",
            "add",
            "--quiet",
            "--detach",
            &tree_dir.to_string_lossy(),
            commit,
        ],
    )?;
    Some(tree_dir)
}

fn git_common_dir(root: &Path) -> PathBuf {
    git_trimmed(root, &["rev-parse", "--git-common-dir"]).map_or_else(
        || root.join(".git"),
        |shown| {
            let p = PathBuf::from(&shown);
            if p.is_absolute() { p } else { root.join(p) }
        },
    )
}

fn unwrap_md_cell(cell: &str) -> String {
    let t = cell.trim();
    t.strip_prefix('`')
        .and_then(|s| s.strip_suffix('`'))
        .unwrap_or(t)
        .trim()
        .to_owned()
}

fn binding_entry_point(tree: &Path, name: &str) -> Option<String> {
    let raw = fs::read_to_string(tree.join("docs/process/binding.md")).ok()?;
    let sec = markdown_section(&raw, "## Entry points");
    for table in markdown_tables(&sec) {
        for row in table.rows {
            if let (Some(first), Some(second)) = (row.first(), row.get(1))
                && unwrap_md_cell(first) == name
            {
                let cmd = unwrap_md_cell(second);
                if !cmd.is_empty() && !cmd.starts_with('<') {
                    return Some(cmd);
                }
            }
        }
    }
    None
}

fn run_shell_entry(tree: &Path, command: &str) -> Result<i32, String> {
    let parts = shell_split(command);
    let Some((prog, args)) = parts.split_first() else {
        return Err(format!("`{command}` is empty"));
    };
    let status = Command::new(prog)
        .args(args)
        .current_dir(tree)
        .status()
        .map_err(|err| format!("`{command}` could not run: {err}"))?;
    Ok(status.code().unwrap_or(1))
}

#[derive(Debug, Clone)]
struct DeepRecord {
    commit: String,
    status: String,
}

fn parse_deep_records(path: &Path) -> Result<Vec<DeepRecord>, String> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let raw = fs::read_to_string(path).map_err(|e| e.to_string())?;
    let mut records = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let val = parse_json(trimmed).map_err(|e| e.to_string())?;
        let commit = val
            .get("commit")
            .and_then(JsonValue::as_str)
            .filter(|s| {
                (s.len() == 40 || s.len() == 64)
                    && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            })
            .ok_or_else(|| String::from("invalid commit in ratchet-deep.jsonl"))?;
        let status = val
            .get("status")
            .and_then(JsonValue::as_str)
            .filter(|s| matches!(*s, "green" | "red" | "unrun"))
            .ok_or_else(|| String::from("invalid status in ratchet-deep.jsonl"))?;
        records.push(DeepRecord {
            commit: commit.to_owned(),
            status: status.to_owned(),
        });
    }
    Ok(records)
}

fn latest_deep_red_on_default(top: &Path, default: &str) -> Result<Option<String>, String> {
    let path = git_common_dir(top).join("ratchet-deep.jsonl");
    let records = parse_deep_records(&path)?;
    if records.is_empty() {
        return Ok(None);
    }
    let chain: BTreeSet<String> = git_run(
        top,
        &[
            "rev-list",
            "--first-parent",
            &format!("refs/heads/{default}"),
        ],
    )
    .unwrap_or_default()
    .lines()
    .map(str::trim)
    .filter(|s| !s.is_empty())
    .map(str::to_owned)
    .collect();
    let latest_finished = records
        .iter()
        .rev()
        .find(|r| r.status != "unrun" && chain.contains(&r.commit));
    if let Some(rec) = latest_finished
        && rec.status == "red"
    {
        return Ok(Some(rec.commit.clone()));
    }
    Ok(None)
}

fn dirty_porcelain_paths(top: &Path) -> Vec<String> {
    let raw = git_run(top, &["status", "--porcelain=v1", "-z", "-uall"]).unwrap_or_default();
    let entries: Vec<&str> = raw.split('\0').collect();
    let mut paths = BTreeSet::new();
    let mut idx = 0;
    while idx < entries.len() {
        let item = entries[idx];
        idx += 1;
        if item.len() < 4 {
            continue;
        }
        let xy = &item[..2];
        paths.insert(item[3..].to_owned());
        if (xy.contains('R') || xy.contains('C')) && idx < entries.len() {
            paths.insert(entries[idx].to_owned());
            idx += 1;
        }
    }
    paths.into_iter().filter(|p| !p.is_empty()).collect()
}

fn is_allowed_record_path(path: &str) -> bool {
    if matches!(path, "GLOSSARY.md" | "docs/design-brief.md") {
        return true;
    }
    let parts: Vec<&str> = path.split('/').collect();
    match parts.as_slice() {
        ["docs", "adr", file] => {
            file.len() > 8
                && is_md_path(file)
                && file.as_bytes()[..4].iter().all(u8::is_ascii_digit)
                && file.as_bytes()[4] == b'-'
        }
        ["docs", "features", slug, "spec.md"] | [".scratch", slug, "spec.md"] => !slug.is_empty(),
        [".scratch", "changes", file] => file.len() > 3 && is_md_path(file),
        [".scratch", slug, "issues", file] => {
            let digits = file.bytes().take_while(u8::is_ascii_digit).count();
            !slug.is_empty()
                && digits > 0
                && is_md_path(file)
                && file.as_bytes().get(digits) == Some(&b'-')
                && file.len() > digits + 4
        }
        _ => false,
    }
}

#[must_use]
#[allow(clippy::too_many_lines)]
pub fn run_local_merge(
    root: &Path,
    branch: Option<&str>,
    records: bool,
    deep: bool,
) -> (i32, Vec<String>) {
    let Some(top_str) = git_trimmed(root, &["rev-parse", "--show-toplevel"]) else {
        return (
            2,
            vec![format!("merge: {} is not a git repository", root.display())],
        );
    };
    let top = PathBuf::from(top_str);
    if git_run(&top, &["remote", "get-url", "origin"]).is_some() {
        let msg = if deep {
            "merge: this repository has a forge (`origin`): its deep workflow proves the tip"
        } else if records {
            "merge: this repository has a forge (`origin`): commit the records on a branch of their own and open the pull request; its merge job merges records alone"
        } else {
            "merge: this repository has a forge (`origin`): the pull request's merge job merges"
        };
        return (2, vec![String::from(msg)]);
    }
    let Some(default) = local_default_branch(&top) else {
        return (
            2,
            vec![String::from(
                "merge: there is no local default branch to merge into",
            )],
        );
    };
    if deep {
        let rec_path = git_common_dir(&top).join("ratchet-deep.jsonl");
        if parse_deep_records(&rec_path).is_err() {
            return (
                2,
                vec![format!(
                    "merge: {} does not parse; the owner removes it, then runs `merge --deep` again",
                    rec_path.display()
                )],
            );
        }
        let commit =
            git_trimmed(&top, &["rev-parse", &format!("refs/heads/{default}")]).unwrap_or_default();
        let tree_sha =
            git_trimmed(&top, &["rev-parse", &format!("{commit}^{{tree}}")]).unwrap_or_default();
        let short: String = commit.chars().take(12).collect();
        let start = Instant::now();
        let Some(tree_dir) = add_detach_worktree(&top, &commit, "deep") else {
            return (
                2,
                vec![format!(
                    "deep: unrun on `{default}` at {short}: could not create scratch worktree"
                )],
            );
        };
        let (status, exit_opt, entry, why) =
            if let Some(cmd) = binding_entry_point(&tree_dir, "check-deep") {
                match run_shell_entry(&tree_dir, &cmd) {
                    Ok(0) => ("green", Some(0i64), cmd, String::new()),
                    Ok(code) => (
                        "red",
                        Some(i64::from(code)),
                        cmd.clone(),
                        format!("`{cmd}` exited {code}"),
                    ),
                    Err(err) => ("unrun", None, cmd, err),
                }
            } else if tree_dir.join("docs/process/binding.md").is_file() {
                (
                    "unrun",
                    None,
                    String::new(),
                    String::from("the binding names no `check-deep` entry point"),
                )
            } else {
                ("green", Some(0i64), String::new(), String::new())
            };
        let secs = start.elapsed().as_secs_f64();
        let _ = git_run(
            &top,
            &["worktree", "remove", "--force", &tree_dir.to_string_lossy()],
        );
        let _ = fs::remove_dir_all(&tree_dir);
        let record = JsonValue::Object(vec![
            (String::from("schema"), JsonValue::U64(1)),
            (String::from("commit"), JsonValue::Str(commit)),
            (String::from("tree"), JsonValue::Str(tree_sha)),
            (String::from("status"), JsonValue::Str(status.to_owned())),
            (
                String::from("exit"),
                exit_opt.map_or(JsonValue::Null, JsonValue::I64),
            ),
            (
                String::from("seconds"),
                JsonValue::Float(format!("{secs:.1}")),
            ),
            (
                String::from("at"),
                JsonValue::Str(format!("{}T00:00:00Z", today_iso())),
            ),
            (String::from("entry"), JsonValue::Str(entry)),
            (String::from("speaks_for"), JsonValue::Array(Vec::new())),
            (String::from("why"), JsonValue::Str(why.clone())),
        ]);
        let _ = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&rec_path)
            .and_then(|mut f| writeln!(f, "{}", record.to_json()));
        let code = match status {
            "green" => 0,
            "red" => 1,
            _ => 2,
        };
        let said = if why.is_empty() {
            format!("deep: {status} on `{default}` at {short} in {secs:.1}s")
        } else {
            format!("deep: {status} on `{default}` at {short} in {secs:.1}s: {why}")
        };
        return (code, vec![said]);
    }
    if records {
        let cur =
            git_trimmed(&top, &["symbolic-ref", "--quiet", "--short", "HEAD"]).unwrap_or_default();
        if cur != default {
            return (
                2,
                vec![String::from(
                    "merge: records land from the default branch; on a working branch, commit them there",
                )],
            );
        }
        let paths = dirty_porcelain_paths(&top);
        if paths.is_empty() {
            return (
                2,
                vec![String::from(
                    "merge: --records lands records alone, and the work tree holds nothing uncommitted",
                )],
            );
        }
        let strangers: Vec<&str> = paths
            .iter()
            .map(String::as_str)
            .filter(|p| !is_allowed_record_path(p))
            .collect();
        if !strangers.is_empty() {
            return (
                2,
                vec![format!(
                    "merge: --records lands records alone, and the work tree holds {}; a change goes on a branch of its own and through `merge <branch>`",
                    strangers.join(", ")
                )],
            );
        }
        let mut add_args = vec!["add", "--"];
        for p in &paths {
            add_args.push(p.as_str());
        }
        let _ = git_run(&top, &add_args);
        let _ = Command::new("git")
            .arg("-C")
            .arg(&top)
            .args([
                "commit",
                "-q",
                "--no-gpg-sign",
                "-m",
                "docs(records): land what the owner's conversation wrote",
            ])
            .env("GIT_AUTHOR_NAME", "ratchet")
            .env("GIT_AUTHOR_EMAIL", "ratchet@example.invalid")
            .env("GIT_COMMITTER_NAME", "ratchet")
            .env("GIT_COMMITTER_EMAIL", "ratchet@example.invalid")
            .output();
        let tip = git_trimmed(&top, &["rev-parse", "HEAD"]).unwrap_or_default();
        let short: String = tip.chars().take(12).collect();
        return (
            0,
            vec![format!("merged: records into `{default}` at {short}")],
        );
    }
    let Some(target_branch) = branch else {
        return (
            2,
            vec![String::from("merge: name a branch, or pass --records")],
        );
    };
    if target_branch == default
        || git_trimmed(
            &top,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("refs/heads/{target_branch}^{{commit}}"),
            ],
        )
        .is_none()
    {
        return (
            2,
            vec![format!(
                "merge: `{target_branch}` is not a local branch to merge into a local default branch"
            )],
        );
    }
    match latest_deep_red_on_default(&top, &default) {
        Err(err) => {
            return (
                1,
                vec![
                    String::from("merge: owner"),
                    format!("tier2: ratchet-deep.jsonl does not parse ({err})"),
                ],
            );
        }
        Ok(Some(red_commit)) => {
            let short: String = red_commit.chars().take(12).collect();
            return (
                1,
                vec![
                    String::from("merge: owner"),
                    format!(
                        "tier2: `{default}` at {short} failed `check-deep`; fix tier 2 before merging `{target_branch}`"
                    ),
                ],
            );
        }
        Ok(None) => {}
    }
    if let Some(cfg) = load_config_or_manifest(&top) {
        let exec = SystemExecutor;
        let report = evaluate_merge_ready_with_options(
            &cfg,
            &top,
            &default,
            target_branch,
            &MergeReadyOptions::default(),
            &exec,
        );
        if !report.ready {
            let mut out = vec![String::from(report.verdict_line())];
            out.extend(report.reasons);
            return (1, out);
        }
    }
    let old =
        git_trimmed(&top, &["rev-parse", &format!("refs/heads/{default}")]).unwrap_or_default();
    let head = git_trimmed(&top, &["rev-parse", &format!("refs/heads/{target_branch}")])
        .unwrap_or_default();
    let Some(tree_dir) = add_detach_worktree(&top, &old, "tree") else {
        return (
            1,
            vec![
                String::from("merge: owner"),
                format!("refs: no work tree of `{default}` could be made"),
            ],
        );
    };
    let msg = format!("Merge branch '{target_branch}'");
    let merged_ok = Command::new("git")
        .arg("-C")
        .arg(&tree_dir)
        .args([
            "merge",
            "--no-ff",
            "--quiet",
            "--no-gpg-sign",
            "-m",
            &msg,
            &head,
        ])
        .env("GIT_AUTHOR_NAME", "ratchet")
        .env("GIT_AUTHOR_EMAIL", "ratchet@example.invalid")
        .env("GIT_COMMITTER_NAME", "ratchet")
        .env("GIT_COMMITTER_EMAIL", "ratchet@example.invalid")
        .output()
        .is_ok_and(|o| o.status.success());
    let new_sha = if merged_ok {
        git_trimmed(&tree_dir, &["rev-parse", "HEAD"])
    } else {
        None
    };
    let gate_err = if new_sha.is_some() && tree_dir.join("docs/process/binding.md").is_file() {
        if let Some(cmd) = binding_entry_point(&tree_dir, "check") {
            match run_shell_entry(&tree_dir, &cmd) {
                Ok(0) => None,
                Ok(code) => Some(format!(
                    "gates: `{cmd}` is red on the merge result (exit {code})"
                )),
                Err(err) => Some(format!(
                    "gates: `{cmd}` could not run on the merge result: {err}"
                )),
            }
        } else {
            Some(String::from(
                "gates: the binding names no `check` entry point, so no gate ran",
            ))
        }
    } else {
        None
    };
    let _ = git_run(
        &top,
        &["worktree", "remove", "--force", &tree_dir.to_string_lossy()],
    );
    let _ = fs::remove_dir_all(&tree_dir);
    let Some(merged_sha) = new_sha else {
        return (
            1,
            vec![
                String::from("merge: owner"),
                format!("conflict: `{target_branch}` does not merge into `{default}` cleanly"),
            ],
        );
    };
    if let Some(reason) = gate_err {
        return (1, vec![String::from("merge: owner"), reason]);
    }
    let on_default = git_trimmed(&top, &["symbolic-ref", "--quiet", "--short", "HEAD"]).as_deref()
        == Some(default.as_str());
    let landed = if on_default {
        git_run(&top, &["merge", "--ff-only", "--quiet", &merged_sha]).is_some()
    } else {
        git_run(
            &top,
            &[
                "update-ref",
                &format!("refs/heads/{default}"),
                &merged_sha,
                &old,
            ],
        )
        .is_some()
    };
    if !landed {
        return (
            1,
            vec![
                String::from("merge: owner"),
                format!("moved: `{default}` could not be moved forward to the merge"),
            ],
        );
    }
    let short: String = merged_sha.chars().take(12).collect();
    (
        0,
        vec![
            String::from("merge: agent"),
            format!("merged: `{target_branch}` into `{default}` at {short}"),
        ],
    )
}

#[derive(Debug, Clone, Default)]
#[allow(clippy::struct_excessive_bools)]
pub struct DrainOptions {
    pub action: String,
    pub ticket_ref: Option<String>,
    pub concurrency: usize,
    pub offline: bool,
    pub outcome: String,
    pub reasons: Vec<String>,
    pub result_path: Option<PathBuf>,
    pub plan_path: Option<PathBuf>,
    pub everything: bool,
    pub final_check: bool,
    pub drain_token: String,
    pub take_over: bool,
}

fn queue_dir(root: &Path) -> PathBuf {
    root.join(".ratchet/queue")
}

fn queue_note_path(top: &Path, slug: &str) -> PathBuf {
    git_common_dir(top)
        .join("ratchet-queue")
        .join(format!("{slug}.json"))
}

fn kept_patch_path(top: &Path, branch: &str) -> PathBuf {
    let safe = branch.replace('/', "__");
    git_common_dir(top)
        .join("ratchet-kept")
        .join(format!("{safe}.patch"))
}

struct QueueNote {
    branch: String,
    base: String,
    worktree: PathBuf,
    start_head: String,
}

fn read_queue_note(top: &Path, slug: &str) -> Option<QueueNote> {
    let raw = fs::read_to_string(queue_note_path(top, slug)).ok()?;
    let val = parse_json(&raw).ok()?;
    let branch = val.get("branch")?.as_str()?.to_owned();
    let base = val.get("base")?.as_str()?.to_owned();
    let worktree = PathBuf::from(val.get("worktree")?.as_str()?);
    let start_head = val
        .get("start")
        .and_then(|s| s.get("head"))
        .and_then(JsonValue::as_str)?
        .to_owned();
    Some(QueueNote {
        branch,
        base,
        worktree,
        start_head,
    })
}

fn write_queue_note(top: &Path, slug: &str, tref: &str, note: &QueueNote) {
    let path = queue_note_path(top, slug);
    let _ = path.parent().map(fs::create_dir_all);
    let obj = JsonValue::Object(vec![
        (String::from("ref"), JsonValue::Str(tref.to_owned())),
        (String::from("branch"), JsonValue::Str(note.branch.clone())),
        (String::from("base"), JsonValue::Str(note.base.clone())),
        (
            String::from("worktree"),
            JsonValue::Str(note.worktree.display().to_string()),
        ),
        (
            String::from("start"),
            JsonValue::Object(vec![
                (String::from("branch"), JsonValue::Str(note.branch.clone())),
                (
                    String::from("head"),
                    JsonValue::Str(note.start_head.clone()),
                ),
                (String::from("forge"), JsonValue::Null),
            ]),
        ),
    ]);
    let _ = fs::write(path, format!("{}\n", to_json_pretty(&obj)));
}

fn read_quarantine(root: &Path) -> BTreeMap<String, String> {
    let path = queue_dir(root).join("quarantine.json");
    let Ok(raw) = fs::read_to_string(path) else {
        return BTreeMap::new();
    };
    let Ok(val) = parse_json(&raw) else {
        return BTreeMap::new();
    };
    let mut map = BTreeMap::new();
    if let Some(pairs) = val.as_object() {
        for (k, v) in pairs {
            if let Some(s) = v.as_str() {
                map.insert(k.clone(), s.to_owned());
            }
        }
    }
    map
}

fn write_quarantine(root: &Path, map: &BTreeMap<String, String>) {
    let dir = queue_dir(root);
    let _ = fs::create_dir_all(&dir);
    let pairs: Vec<(String, JsonValue)> = map
        .iter()
        .map(|(k, v)| (k.clone(), JsonValue::Str(v.clone())))
        .collect();
    let _ = fs::write(
        dir.join("quarantine.json"),
        format!("{}\n", to_json_pretty(&JsonValue::Object(pairs))),
    );
}

#[must_use]
#[allow(clippy::too_many_lines)]
pub fn run_drain(root: &Path, opts: &DrainOptions) -> (i32, String) {
    let Some(top_str) = git_trimmed(root, &["rev-parse", "--show-toplevel"]) else {
        return (
            2,
            format!("drain: {} is not a git repository\n", root.display()),
        );
    };
    let top = PathBuf::from(top_str);
    let conc = opts.concurrency.max(1);
    let quarantine = read_quarantine(&top);
    match opts.action.as_str() {
        "plan" => {
            let mut ready = Vec::new();
            let mut quarantined = Vec::new();
            let mut blocked = Vec::new();
            for t in ready_local_tickets(&top) {
                if quarantine.contains_key(&t.ticket_ref) {
                    quarantined.push(JsonValue::Str(t.ticket_ref));
                } else {
                    let pre = run_feature_preflight(&top, &t.ticket_ref, None, None);
                    if pre.ok {
                        ready.push(JsonValue::Str(t.ticket_ref));
                    } else {
                        blocked.push(JsonValue::Str(t.ticket_ref));
                    }
                }
            }
            let obj = JsonValue::Object(vec![
                (String::from("concurrency"), JsonValue::U64(conc as u64)),
                (String::from("ready"), JsonValue::Array(ready)),
                (String::from("blocked"), JsonValue::Array(blocked)),
                (String::from("quarantined"), JsonValue::Array(quarantined)),
            ]);
            (0, format!("{}\n", to_json_pretty(&obj)))
        }
        "open" => {
            let Some(ref tref) = opts.ticket_ref else {
                return (2, String::from("drain: open requires a ticket ref\n"));
            };
            if let Some(reason) = quarantine.get(tref) {
                return (1, format!("open: `{tref}` is quarantined: {reason}\n"));
            }
            let pre = run_feature_preflight(&top, tref, None, None);
            if !pre.ok {
                let first = pre
                    .failures
                    .first()
                    .map_or("preflight failed", |f| f.detail.as_str());
                return (1, format!("open: {first}\n"));
            }
            let wt = top.join(".ratchet/worktrees").join(&pre.slug);
            let _ = fs::create_dir_all(top.join(".ratchet/worktrees"));
            let base_opt = local_default_branch(&top);
            let base = base_opt.as_deref().unwrap_or("main");
            let _ = git_run(
                &top,
                &[
                    "worktree",
                    "add",
                    "--quiet",
                    "-B",
                    &pre.branch,
                    &wt.to_string_lossy(),
                    base,
                ],
            );
            let start_head = git_trimmed(&wt, &["rev-parse", "HEAD"]).unwrap_or_default();
            let note = QueueNote {
                branch: pre.branch.clone(),
                base: base.to_owned(),
                worktree: wt.clone(),
                start_head,
            };
            write_queue_note(&top, &pre.slug, tref, &note);
            let obj = JsonValue::Object(vec![
                (String::from("ref"), JsonValue::Str(pre.ticket_ref)),
                (String::from("branch"), JsonValue::Str(pre.branch)),
                (String::from("base"), JsonValue::Str(base.to_owned())),
                (
                    String::from("worktree"),
                    JsonValue::Str(wt.display().to_string()),
                ),
                (String::from("named_gates"), JsonValue::Array(Vec::new())),
            ]);
            (0, format!("{}\n", to_json_pretty(&obj)))
        }
        "quarantine" => {
            let Some(ref tref) = opts.ticket_ref else {
                return (2, String::from("drain: quarantine requires a ticket ref\n"));
            };
            if let Some(ref res_path) = opts.result_path {
                let Ok(raw) = fs::read_to_string(res_path) else {
                    return (
                        2,
                        format!("drain: result file {} cannot be read\n", res_path.display()),
                    );
                };
                if parse_json(&raw)
                    .ok()
                    .and_then(|v| v.as_object().map(|_| ()))
                    .is_none()
                {
                    return (
                        2,
                        format!(
                            "drain: result file {} holds no JSON object\n",
                            res_path.display()
                        ),
                    );
                }
            }
            let mut q = quarantine;
            let reason = if opts.reasons.is_empty() {
                String::from("quarantined by drain")
            } else {
                opts.reasons.join("; ")
            };
            q.insert(tref.clone(), reason.clone());
            write_quarantine(&top, &q);
            (0, format!("quarantined: {tref} ({reason})\n"))
        }
        "close" => {
            let Some(ref tref) = opts.ticket_ref else {
                return (2, String::from("drain: close requires a ticket ref\n"));
            };
            if let Some(ticket) = fetch_ticket(&top, tref) {
                let slug = slug_of(&ticket.title, ticket.number);
                let note = read_queue_note(&top, &slug);
                let wt = note.as_ref().map_or_else(
                    || top.join(".ratchet/worktrees").join(&slug),
                    |n| n.worktree.clone(),
                );
                if wt.exists() {
                    if let Some(ref n) = note
                        && let Some(patch) = git_run(&wt, &["diff", "HEAD"])
                        && !patch.trim().is_empty()
                    {
                        let kept = kept_patch_path(&top, &n.branch);
                        let _ = kept.parent().map(fs::create_dir_all);
                        let _ = fs::write(kept, patch);
                    }
                    let _ = git_run(
                        &top,
                        &["worktree", "remove", "--force", &wt.to_string_lossy()],
                    );
                }
                let _ = fs::remove_file(queue_note_path(&top, &slug));
            }
            let outcome = if opts.outcome.is_empty() {
                "waits"
            } else {
                opts.outcome.as_str()
            };
            (0, format!("closed: {tref} ({outcome})\n"))
        }
        "split" => {
            let (Some(tref), Some(plan_p)) = (&opts.ticket_ref, &opts.plan_path) else {
                return (
                    2,
                    String::from("drain: split requires <ref> and --plan <file>\n"),
                );
            };
            match run_split(&top, "apply", tref, plan_p) {
                Ok((children, refused)) if refused.is_empty() => {
                    let obj = JsonValue::Object(vec![(
                        String::from("children"),
                        JsonValue::Array(children.into_iter().map(JsonValue::Str).collect()),
                    )]);
                    (0, format!("{}\n", obj.to_json()))
                }
                Ok((_, refused)) => (1, format!("split: refused: {}\n", refused.join("; "))),
                Err(e) => (2, format!("split: the plan does not read: {e}\n")),
            }
        }
        "clean" => {
            let wt_root = top.join(".ratchet/worktrees");
            if let Ok(entries) = fs::read_dir(&wt_root) {
                for e in entries.flatten() {
                    let _ = git_run(
                        &top,
                        &["worktree", "remove", "--force", &e.path().to_string_lossy()],
                    );
                }
            }
            let _ = fs::remove_dir_all(git_common_dir(&top).join("ratchet-queue"));
            if opts.everything {
                let _ = fs::remove_file(queue_dir(&top).join("quarantine.json"));
            }
            let token = if opts.drain_token.is_empty() {
                format!("drain-{}", std::process::id())
            } else {
                opts.drain_token.clone()
            };
            (0, format!("drain: cleaned (token={token})\n"))
        }
        "report" => {
            let q_count = quarantine.len();
            let ready_count = ready_local_tickets(&top).len();
            (
                0,
                format!("drain report: ready={ready_count} quarantined={q_count}\n"),
            )
        }
        "check" => {
            let Some(ref tref) = opts.ticket_ref else {
                return (2, String::from("drain: check requires a ticket ref\n"));
            };
            let Some(ticket) = fetch_ticket(&top, tref) else {
                return (2, format!("check: {tref} was not found\n"));
            };
            let slug = slug_of(&ticket.title, ticket.number);
            let Some(note) = read_queue_note(&top, &slug) else {
                return (
                    2,
                    format!("check: {tref} has no start to check against: `open` records it\n"),
                );
            };
            if !note.worktree.is_dir() {
                return (3, format!("check: {tref} has no queue work tree\n"));
            }
            let cur_branch = git_trimmed(&note.worktree, &["rev-parse", "--abbrev-ref", "HEAD"])
                .unwrap_or_default();
            let cur_head = git_trimmed(&note.worktree, &["rev-parse", "HEAD"]).unwrap_or_default();
            if cur_branch != note.branch || cur_head != note.start_head {
                return (
                    1,
                    format!(
                        "publish check: `{}` moved since `open`; a role published\n",
                        note.branch
                    ),
                );
            }
            let tag = if opts.final_check { " (final)" } else { "" };
            (0, format!("drain: check ok for {tref}{tag}\n"))
        }
        "update" => {
            let Some(ref tref) = opts.ticket_ref else {
                return (2, String::from("drain: update requires a ticket ref\n"));
            };
            let Some(ticket) = fetch_ticket(&top, tref) else {
                return (
                    1,
                    format!("update: {tref} is not rebased: ticket not found\n"),
                );
            };
            let slug = slug_of(&ticket.title, ticket.number);
            let Some(mut note) = read_queue_note(&top, &slug) else {
                let branch = match ticket.number {
                    Some(n) => format!("feature/{n}-{slug}"),
                    None => format!("feature/{slug}"),
                };
                return (
                    1,
                    format!("update: {tref} is not rebased: `{branch}` has no queue work tree\n"),
                );
            };
            if !note.worktree.is_dir() {
                return (
                    1,
                    format!(
                        "update: {tref} is not rebased: `{}` has no queue work tree\n",
                        note.branch
                    ),
                );
            }
            if git_run(
                &note.worktree,
                &["merge-base", "--is-ancestor", &note.base, "HEAD"],
            )
            .is_some()
            {
                let obj = JsonValue::Object(vec![
                    (String::from("moved"), JsonValue::Bool(false)),
                    (String::from("conflicts"), JsonValue::Array(Vec::new())),
                ]);
                return (0, format!("{}\n", to_json_pretty(&obj)));
            }
            let rebased = git_run(&note.worktree, &["rebase", "--quiet", &note.base]).is_some();
            if rebased {
                let new_head =
                    git_trimmed(&note.worktree, &["rev-parse", "HEAD"]).unwrap_or_default();
                note.start_head = new_head;
                write_queue_note(&top, &slug, tref, &note);
                let obj = JsonValue::Object(vec![
                    (String::from("moved"), JsonValue::Bool(true)),
                    (String::from("conflicts"), JsonValue::Array(Vec::new())),
                ]);
                return (0, format!("{}\n", to_json_pretty(&obj)));
            }
            let conflicts: Vec<JsonValue> =
                git_run(&note.worktree, &["diff", "--name-only", "--diff-filter=U"])
                    .unwrap_or_default()
                    .lines()
                    .filter(|l| !l.trim().is_empty())
                    .map(|l| JsonValue::Str(l.trim().to_owned()))
                    .collect();
            let _ = git_run(&note.worktree, &["rebase", "--abort"]);
            let obj = JsonValue::Object(vec![
                (String::from("moved"), JsonValue::Bool(false)),
                (String::from("conflicts"), JsonValue::Array(conflicts)),
            ]);
            (2, format!("{}\n", to_json_pretty(&obj)))
        }
        "land" => {
            let Some(ref tref) = opts.ticket_ref else {
                return (2, String::from("drain: land requires a ticket ref\n"));
            };
            let (code, lines) = run_local_merge(&top, Some(tref), false, false);
            (code, format!("{}\n", lines.join("\n")))
        }
        "restore" => {
            let branch = opts.ticket_ref.as_deref().unwrap_or("");
            let kept = kept_patch_path(&top, branch);
            if kept.is_file() {
                let dirty =
                    git_run(&top, &["status", "--porcelain"]).is_some_and(|s| !s.trim().is_empty());
                if !dirty && git_run(&top, &["apply", &kept.to_string_lossy()]).is_some() {
                    let _ = fs::remove_file(&kept);
                    return (0, format!("restored: `{branch}`\n"));
                }
            }
            (1, format!("restore: nothing of `{branch}` is set aside\n"))
        }
        other => (2, format!("drain: unknown action '{other}'\n")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static WF_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let seq = WF_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "ratchet-pipe-wf-{label}-{}-{seq}",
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
    fn companions_resolves_config_discover_and_check() {
        let dir = temp_dir("comp");
        let home = dir.join("home");
        let plug = dir.join("pstack");
        assert!(fs::create_dir_all(plug.join("skills/tdd")).is_ok());
        assert!(fs::write(plug.join("skills/tdd/SKILL.md"), "---\nname: tdd\n---\n").is_ok());
        assert!(fs::create_dir_all(&home).is_ok());
        assert!(fs::write(dir.join("worker.md"), "hello\n").is_ok());
        assert!(fs::write(
            dir.join(CONFIG_FILENAME),
            "worker_preamble_files = [\"worker.md\"]\nworker_preamble_lines = [\"Be concise.\"]\n[companions]\nplaybooks = [\"worker.md\"]\n[companions.roles]\nwrite = [\"pstack:tdd\"]\nspec = \"pstack:architect\"\n",
        ).is_ok());
        let mut overrides = BTreeMap::new();
        overrides.insert(String::from("pstack"), plug);
        overrides.insert(String::from("missing"), dir.join("no_such_plugin"));

        let base_opts = CompanionsOptions {
            home: Some(home),
            root: Some(dir.clone()),
            plugin_dirs: overrides,
            ..CompanionsOptions::default()
        };
        let (c1, o1) = run_companions(&CompanionsOptions {
            preamble: true,
            ..base_opts.clone()
        });
        assert_eq!(c1, 0);
        assert!(o1.contains("Be concise."));

        let (c2, o2) = run_companions(&CompanionsOptions {
            roles: true,
            ..base_opts.clone()
        });
        assert_eq!(c2, 0);
        assert!(o2.contains("pstack:tdd"));

        let (c3, o3) = run_companions(&CompanionsOptions {
            config: true,
            ..base_opts.clone()
        });
        assert_eq!(c3, 0);
        assert!(o3.contains("worker_preamble"));

        let (c4, o4) = run_companions(&CompanionsOptions {
            discover: true,
            ..base_opts.clone()
        });
        assert_eq!(c4, 0);
        assert!(o4.contains("pstack"));

        let (c5, o5) = run_companions(&CompanionsOptions {
            as_json: true,
            ..base_opts.clone()
        });
        assert_eq!(c5, 0);
        assert!(o5.contains("\"pstack\": true"));

        let (c6, o6) = run_companions(&CompanionsOptions {
            check: true,
            ..base_opts.clone()
        });
        assert_eq!(c6, 0);
        assert!(o6.contains("green"));

        let (c7, _) = run_companions(&CompanionsOptions {
            check: true,
            require_installed: true,
            ..base_opts
        });
        assert_eq!(c7, 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn preflight_split_route_merge_and_drain_end_to_end() {
        let dir = temp_dir("e2e");
        assert_eq!(decide_route_step(&dir).stage, "init");

        git_ok(&dir, &["init", "-q", "-b", "main"]);
        assert_eq!(decide_route_step(&dir).stage, "adopt");

        assert!(fs::create_dir_all(dir.join("docs/process")).is_ok());
        assert!(fs::create_dir_all(dir.join(".scratch/demo/issues")).is_ok());
        assert!(
            fs::write(
                dir.join("docs/process/binding.md"),
                "# Binding\n\n## Entry points\n\n| Name | Command |\n| --- | --- |\n| check | `true` |\n| check-deep | `true` |\n",
            )
            .is_ok()
        );
        let hooks_dir = dir.join(".git/hooks");
        assert!(fs::create_dir_all(&hooks_dir).is_ok());
        for hook in ["pre-commit", "commit-msg"] {
            let hp = hooks_dir.join(hook);
            assert!(
                fs::write(
                    &hp,
                    format!(
                        "#!/bin/sh\nif [ -n \"${{RATCHET_HOOK_PROBE:-}}\" ]; then printf \"%s\\n\" \"{hook}\" > \"$RATCHET_HOOK_PROBE\"; exit 0; fi\nexit 0\n"
                    ),
                )
                .is_ok()
            );
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                assert!(fs::set_permissions(&hp, fs::Permissions::from_mode(0o755)).is_ok());
            }
        }
        let ticket_rel = ".scratch/demo/issues/01-add-feature.md";
        assert!(fs::write(
            dir.join(ticket_rel),
            "# Add Feature\n\n**Status:** `ready-for-agent`\nBlocked by: none\nParent: ../spec.md\n\n## Intent & Invariants\n\nImplement clean feature with full test coverage and invariants proven.\n\n## Acceptance criteria\n\n- [ ] First promise\n- [ ] Second promise\n",
        ).is_ok());
        git_ok(&dir, &["add", "."]);
        git_ok(&dir, &["commit", "-q", "-m", "init"]);

        let pre = run_feature_preflight(&dir, ticket_rel, Some("main"), None);
        assert!(pre.ok, "{:?}", pre.failures);
        assert!(pre.to_json_pretty().contains("\"ok\": true"));

        let pre_by_num = run_feature_preflight(&dir, "#1", Some("main"), None);
        assert!(pre_by_num.ok);

        let pre_missing = run_feature_preflight(&dir, "#99", Some("main"), None);
        assert!(!pre_missing.ok);

        let pre_bad_branch = run_feature_preflight(&dir, ticket_rel, Some("main"), Some("main"));
        assert!(!pre_bad_branch.ok);

        let plan_file = dir.join("split-plan.json");
        assert!(fs::write(
            &plan_file,
            r#"{"parts":[{"title":"Part A","summary":"A","promises":["First promise"]},{"title":"Part B","summary":"B","promises":["Second promise"]}]}"#,
        ).is_ok());
        let chk = run_split(&dir, "check", ticket_rel, &plan_file);
        assert!(chk.is_ok_and(|(_, r)| r.is_empty()));
        let app = run_split(&dir, "apply", ticket_rel, &plan_file);
        assert!(app.is_ok_and(|(c, r)| r.is_empty() && c.len() == 2));

        let bad_plan = dir.join("bad-plan.json");
        assert!(
            fs::write(
                &bad_plan,
                r#"{"parts":[{"title":"","promises":["Wrong"]}]}"#
            )
            .is_ok()
        );
        assert!(run_split(&dir, "check", ticket_rel, &bad_plan).is_ok_and(|(_, r)| !r.is_empty()));
        let _ = fs::remove_file(&plan_file);
        let _ = fs::remove_file(&bad_plan);
        git_ok(&dir, &["add", "."]);
        git_ok(&dir, &["commit", "-q", "-m", "add split parts"]);

        let (rc, ro) = run_route(
            &dir,
            &RouteOptions {
                summary: true,
                fast: true,
                ..RouteOptions::default()
            },
        );
        assert_eq!(rc, 0);
        assert!(ro.contains("drain"));
        assert_eq!(
            run_route(
                &dir,
                &RouteOptions {
                    as_json: true,
                    fast: true,
                    ..RouteOptions::default()
                }
            )
            .0,
            0
        );
        assert_eq!(
            run_route(
                &dir,
                &RouteOptions {
                    fleet: true,
                    offline: true,
                    ..RouteOptions::default()
                }
            )
            .0,
            0
        );
        assert_eq!(
            run_route(
                &dir,
                &RouteOptions {
                    fleet: true,
                    as_json: true,
                    offline: true,
                    ..RouteOptions::default()
                }
            )
            .0,
            0
        );
        assert_eq!(
            run_route(
                &dir,
                &RouteOptions {
                    decline: Some(String::from("drift")),
                    ..RouteOptions::default()
                }
            )
            .0,
            2
        );
        assert_eq!(
            run_route(
                &dir,
                &RouteOptions {
                    decline: Some(String::from("unknown")),
                    ..RouteOptions::default()
                }
            )
            .0,
            2
        );

        assert_eq!(
            run_drain(
                &dir,
                &DrainOptions {
                    action: String::from("plan"),
                    concurrency: 2,
                    ..DrainOptions::default()
                }
            )
            .0,
            0
        );
        assert_eq!(
            run_drain(
                &dir,
                &DrainOptions {
                    action: String::from("open"),
                    ticket_ref: Some(String::from(ticket_rel)),
                    ..DrainOptions::default()
                }
            )
            .0,
            0
        );
        assert_eq!(
            run_drain(
                &dir,
                &DrainOptions {
                    action: String::from("check"),
                    ticket_ref: Some(String::from(ticket_rel)),
                    final_check: true,
                    ..DrainOptions::default()
                }
            )
            .0,
            0
        );
        assert_eq!(
            run_drain(
                &dir,
                &DrainOptions {
                    action: String::from("close"),
                    ticket_ref: Some(String::from(ticket_rel)),
                    outcome: String::from("waits"),
                    ..DrainOptions::default()
                }
            )
            .0,
            0
        );
        assert_eq!(
            run_drain(
                &dir,
                &DrainOptions {
                    action: String::from("quarantine"),
                    ticket_ref: Some(String::from(ticket_rel)),
                    reasons: vec![String::from("blocked")],
                    ..DrainOptions::default()
                }
            )
            .0,
            0
        );
        assert_eq!(
            run_drain(
                &dir,
                &DrainOptions {
                    action: String::from("open"),
                    ticket_ref: Some(String::from(ticket_rel)),
                    ..DrainOptions::default()
                }
            )
            .0,
            1
        );
        assert_eq!(
            run_drain(
                &dir,
                &DrainOptions {
                    action: String::from("report"),
                    ..DrainOptions::default()
                }
            )
            .0,
            0
        );
        assert_eq!(
            run_drain(
                &dir,
                &DrainOptions {
                    action: String::from("clean"),
                    everything: true,
                    ..DrainOptions::default()
                }
            )
            .0,
            0
        );
        assert_eq!(
            run_drain(
                &dir,
                &DrainOptions {
                    action: String::from("restore"),
                    ticket_ref: Some(String::from("feat/x")),
                    ..DrainOptions::default()
                }
            )
            .0,
            1
        );

        git_ok(&dir, &["checkout", "-q", "-b", "feat/ok"]);
        assert!(fs::write(dir.join("new.txt"), "hello\n").is_ok());
        git_ok(&dir, &["add", "."]);
        git_ok(&dir, &["commit", "-q", "-m", "feat: add new"]);
        git_ok(&dir, &["checkout", "-q", "main"]);
        let (mc, mo) = run_local_merge(&dir, Some("feat/ok"), false, false);
        assert_eq!(mc, 0, "{mo:?}");
        let (dc, do_lines) = run_local_merge(&dir, None, false, true);
        assert_eq!(dc, 0, "{do_lines:?}");
        assert!(fs::write(dir.join("GLOSSARY.md"), "# Glossary\n").is_ok());
        let (rec_c, _) = run_local_merge(&dir, None, true, false);
        assert_eq!(rec_c, 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn workflow_edge_branches_covered() {
        let dir = temp_dir("wf_edges");
        // 1. Companions: cache version dir discovery, direct dir discovery, unreadable UTF-8, invalid TOML, missing preamble warning, absolute preamble, user roles override, default empty check/preamble
        let home = dir.join("home_e");
        let _ = fs::create_dir_all(home.join(".gemini/config/plugins/pstack/skills"));
        let _ = fs::create_dir_all(
            home.join(".claude/plugins/cache/mattpocock/mattpocock-skills/1.0.0/skills"),
        );
        let _ = fs::create_dir_all(home.join(".codex/plugins/impeccable/empty_ver"));
        assert!(discover_plugin_root("pstack", "pstack-claude", &home, &BTreeMap::new()).is_some());
        assert!(
            discover_plugin_root("mattpocock-skills", "mattpocock", &home, &BTreeMap::new())
                .is_some()
        );
        assert!(
            discover_plugin_root("impeccable", "impeccable", &home, &BTreeMap::new()).is_none()
        );
        let _ = run_companions(&CompanionsOptions::default());
        let empty_home = dir.join("empty_home");
        let _ = fs::create_dir_all(&empty_home);
        assert_eq!(
            run_companions(&CompanionsOptions {
                home: Some(empty_home.clone()),
                ..CompanionsOptions::default()
            }),
            (0, String::new())
        );
        assert_eq!(
            run_companions(&CompanionsOptions {
                home: Some(empty_home.clone()),
                preamble: true,
                ..CompanionsOptions::default()
            }),
            (0, String::new())
        );
        assert_eq!(
            run_companions(&CompanionsOptions {
                home: Some(empty_home.clone()),
                discover: true,
                ..CompanionsOptions::default()
            }),
            (0, String::new())
        );

        let bin_toml = dir.join("bin.toml");
        let _ = fs::write(&bin_toml, [0xffu8, 0xfe]);
        assert_ne!(
            load_companion_layer(&bin_toml, &dir, true).warnings.len(),
            0
        );

        let bad_toml = dir.join("bad.toml");
        let _ = fs::write(&bad_toml, "[[bad\n");
        assert_ne!(
            load_companion_layer(&bad_toml, &dir, true).warnings.len(),
            0
        );
        let no_comp_toml = dir.join("no_comp.toml");
        let _ = fs::write(
            &no_comp_toml,
            "worker_preamble_files = [\"missing_ignored.md\"]\nworker_preamble_lines = [\"hi\"]\n",
        );
        assert_eq!(
            load_companion_layer(&no_comp_toml, &dir, false).lines.len(),
            1
        );
        let dup_repo = dir.join("dup_repo");
        let _ = fs::create_dir_all(&dup_repo);
        let _ = fs::write(
            dup_repo.join(CONFIG_FILENAME),
            "worker_preamble_lines = [\"dup\"]\n",
        );
        let dup_home = dir.join("dup_home");
        let _ = fs::create_dir_all(dup_home.join(".ratchet"));
        let _ = fs::write(
            dup_home.join(".ratchet/config.toml"),
            "worker_preamble_lines = [\"dup\"]\n",
        );
        assert_eq!(
            resolve_companion_config(Some(&dup_repo), Some(&dup_home), &BTreeMap::new())
                .preamble_lines
                .len(),
            1
        );
        let no_roles_toml = dir.join("no_roles.toml");
        let _ = fs::write(&no_roles_toml, "[companions]\nplaybooks = []\n");
        assert_eq!(
            load_companion_layer(&no_roles_toml, &dir, false)
                .roles
                .len(),
            0
        );

        let abs_pre = dir.join("abs_pre.md");
        let _ = fs::write(&abs_pre, "abs\n");
        let user_cfg = home.join(".ratchet/config.toml");
        let _ = fs::create_dir_all(home.join(".ratchet"));
        let _ = fs::write(
            &user_cfg,
            format!(
                "worker_preamble_files = [\"{}\", \"missing_pre.md\"]\n[companions.roles]\nwrite = [\"user:write\"]\nignored = 42\n",
                abs_pre.display()
            ),
        );
        let user_plug = dir.join("user_plug");
        let _ = fs::create_dir_all(user_plug.join("skills/write"));
        let _ = fs::write(user_plug.join("skills/write/SKILL.md"), "---\n---\n");
        let mut user_overrides = BTreeMap::new();
        user_overrides.insert(String::from("user"), user_plug);
        let cc = resolve_companion_config(None, Some(&home), &user_overrides);
        assert!(cc.roles.contains_key("write"));
        let cc_uninstalled = resolve_companion_config(None, Some(&home), &BTreeMap::new());
        assert!(!cc_uninstalled.roles.contains_key("write"));
        assert_ne!(cc.warnings.len(), 0);
        assert_ne!(cc.preamble_lines.len(), 0);
        assert_eq!(
            run_companions(&CompanionsOptions {
                config: true,
                home: Some(home.clone()),
                ..CompanionsOptions::default()
            })
            .0,
            0
        );

        // 2. Ticket parsing & preflight failures: closed, short conjecture, missing label, missing blocker, open blocker, closed blocker, non-git, dirty, wrong branch, fill-first owed, non-numeric slug
        assert_eq!(parse_status_line("**Status:**   \n"), None);
        assert_eq!(parse_blockers("Blocked by: 7\n"), vec![String::from("7")]);
        assert_eq!(parse_parent("Parent: not-a-md-file\n", "a/b.md"), None);
        assert_eq!(slug_of("!!!", None), "ticket");
        assert_eq!(slug_of("!!!", Some(7)), "ticket-7");
        let repo = dir.join("pf_repo");
        let _ = fs::create_dir_all(repo.join(".scratch/f/issues"));
        let _ = fs::create_dir_all(repo.join(".scratch/no_issues_dir"));
        let _ = fs::create_dir_all(repo.join("docs/process"));
        let _ = fs::write(repo.join(".scratch/f/issues/98-bin.md"), [0xffu8, 0xfe]);
        let _ = fs::write(repo.join(".scratch/f/issues/ignore.txt"), "not md\n");
        let bad_json_plan = dir.join("bad_json_plan.json");
        let _ = fs::write(&bad_json_plan, "{bad");
        assert!(run_split(&repo, "check", "#999", &bad_json_plan).is_err());
        let t_closed = ".scratch/f/issues/02-closed.md";
        let _ = fs::write(
            repo.join(t_closed),
            "# Closed\n\n**Status:** `closed`\n**Parent:** .scratch/f/spec.md\n**Blocked by:** #999, 03-open.md, 04-done.md\n",
        );
        let _ = fs::write(
            repo.join(".scratch/f/issues/03-open.md"),
            "# Open\n\n**Status:** `ready-for-agent`\n",
        );
        let _ = fs::write(
            repo.join(".scratch/f/issues/04-done.md"),
            "# Done\n\n**Status:** `done`\n",
        );
        let _ = fs::write(
            repo.join(".scratch/f/issues/no-num.md"),
            "# No Number\n\n**Status:** `ready-for-agent`\n**Parent:** ../parent.md\n",
        );
        // Non-git preflight
        let pf_ng = run_feature_preflight(&repo, t_closed, None, None);
        assert!(!pf_ng.ok);
        assert!(pf_ng.failures.iter().any(|f| f.check == "clean"));

        git_ok(&repo, &["init", "-q", "-b", "main"]);
        let _ = fs::write(repo.join("docs/process/binding.md"), "# B\n");
        let _ = fs::create_dir_all(repo.join("quality"));
        let _ = fs::write(
            repo.join("quality/owed.toml"),
            "[[owed]]\npath = \"x\"\nrule = \"pins\"\nproblem = \"missing\"\nsince = \"2026-01-01\"\n",
        );
        // Dirty repo + wrong branch + owed fill-first + non-numbered ticket
        let pf_dirty = run_feature_preflight(&repo, ".scratch/f/issues/no-num.md", None, None);
        assert!(pf_dirty.failures.iter().any(|f| f.check == "clean"));
        git_ok(&repo, &["add", "."]);
        git_ok(&repo, &["commit", "-q", "-m", "init"]);
        let pf_clean =
            run_feature_preflight(&repo, ".scratch/f/issues/no-num.md", None, Some("other"));
        assert!(pf_clean.failures.iter().any(|f| f.check == "branch"));
        assert!(pf_clean.failures.iter().any(|f| f.check == "fill"));
        let pf_closed = run_feature_preflight(&repo, t_closed, None, None);
        assert!(pf_closed.failures.iter().any(|f| f.check == "open"));
        assert!(pf_closed.failures.iter().any(|f| f.check == "label"));
        assert!(pf_closed.failures.iter().any(|f| f.check == "conjecture"));
        assert!(pf_closed.failures.iter().any(|f| f.check == "blocked"));
        assert!(fetch_ticket(&repo, "#999").is_none());
        assert!(fetch_ticket(&repo, "missing-non-numeric.md").is_none());
        assert!(ready_local_tickets(&repo).len() >= 2);

        // 3. Split edge cases: missing ticket, missing parts array, non-object part, explicit `after`, already-split, missing label, parent blockers inherited
        let empty_plan = dir.join("empty_plan.json");
        let _ = fs::write(&empty_plan, "{}");
        assert!(run_split(&repo, "check", "#999", &empty_plan).is_ok_and(|(_, r)| !r.is_empty()));
        assert!(run_split(&repo, "check", t_closed, &empty_plan).is_ok_and(|(_, r)| !r.is_empty()));

        let already_split = ".scratch/f/issues/05-part.md";
        let _ = fs::write(
            repo.join(already_split),
            "# Part\n\n**Status:** `ready-for-agent`\nSplit from: 01.md\nBlocked by: 04-done.md\n- [ ] P1\n- [ ] P2\n",
        );
        let after_plan = dir.join("after_plan.json");
        let _ = fs::write(
            &after_plan,
            r#"{"parts":[42,{"title":"A","promises":["P1"],"after":[]},{"title":"B","promises":["P2"],"after":[0]}]}"#,
        );
        assert!(
            run_split(&repo, "check", already_split, &after_plan)
                .is_ok_and(|(_, r)| r.iter().any(|m| m.contains("part is not split again")))
        );

        let blocked_parent = ".scratch/f/issues/06-parent.md";
        let _ = fs::write(
            repo.join(blocked_parent),
            "# Parent\n\n**Status:** `ready-for-agent`\nBlocked by: 04-done.md\n- [ ] P1\n- [ ] P2\n",
        );
        assert!(
            run_split(&repo, "apply", blocked_parent, &after_plan)
                .is_ok_and(|(c, r)| r.is_empty() && c.len() == 2)
        );

        // 4. Route stages: dispute, fill, feature (single ready), ready (0 ready), fleet empty + safety repo, non-fast with drift & questions, origin offline/online
        let r_repo = dir.join("route_e");
        let _ = fs::create_dir_all(r_repo.join("docs/process"));
        let _ = fs::create_dir_all(r_repo.join("docs/disputes"));
        git_ok(&r_repo, &["init", "-q", "-b", "main"]);
        let _ = fs::write(r_repo.join("docs/process/binding.md"), "# B\n");
        let _ = fs::write(
            r_repo.join("docs/disputes/001-open.md"),
            "# Dispute\nStatus: open\n",
        );
        assert_eq!(decide_route_step(&r_repo).stage, "dispute");
        assert_eq!(route_state_header(&r_repo, false).disputes, 1);
        let _ = fs::remove_file(r_repo.join("docs/disputes/001-open.md"));
        let _ = fs::create_dir_all(r_repo.join("quality"));
        let _ = fs::write(
            r_repo.join("quality/owed.toml"),
            "[[owed]]\npath = \"x\"\nrule = \"pins\"\nproblem = \"missing\"\nsince = \"2026-01-01\"\n",
        );
        assert_eq!(decide_route_step(&r_repo).stage, "fill");
        let _ = fs::remove_file(r_repo.join("quality/owed.toml"));
        assert_eq!(decide_route_step(&r_repo).stage, "ready");
        let _ = fs::create_dir_all(r_repo.join(".scratch/one/issues"));
        let _ = fs::write(
            r_repo.join(".scratch/one/issues/01-only.md"),
            "# Only\n\n**Status:** `ready-for-agent`\n",
        );
        assert_eq!(decide_route_step(&r_repo).stage, "feature");

        // Route non-fast with drift proposal + summary + JSON
        let _ = fs::create_dir_all(r_repo.join("src"));
        git_ok(&r_repo, &["add", "."]);
        git_ok(&r_repo, &["commit", "-q", "-m", "c0"]);
        for i in 1..=7 {
            let _ = fs::write(r_repo.join("src/hot.py"), format!("x = {i}\n"));
            git_ok(&r_repo, &["add", "."]);
            git_ok(&r_repo, &["commit", "-q", "-m", &format!("c{i}")]);
        }
        let _ = fs::write(r_repo.join("untracked_dirty.txt"), "dirty\n");
        let (nf_c, nf_out) = run_route(
            &r_repo,
            &RouteOptions {
                summary: true,
                fast: false,
                ..RouteOptions::default()
            },
        );
        assert_eq!(nf_c, 0);
        assert!(nf_out.contains("also:"));
        assert!(nf_out.contains("main*"));
        let _ = fs::remove_file(r_repo.join("untracked_dirty.txt"));
        assert_eq!(
            run_route(
                &dir,
                &RouteOptions {
                    repos: vec![r_repo.clone()],
                    ..RouteOptions::default()
                }
            )
            .0,
            0
        );
        assert_eq!(
            run_route(
                &r_repo,
                &RouteOptions {
                    summary: true,
                    as_json: true,
                    fast: true,
                    ..RouteOptions::default()
                }
            )
            .0,
            0
        );
        // Decline drift succeeds now
        assert_eq!(
            run_route(
                &r_repo,
                &RouteOptions {
                    decline: Some(String::from("drift")),
                    ..RouteOptions::default()
                }
            )
            .0,
            0
        );

        // Origin remote: online vs offline header
        git_ok(
            &r_repo,
            &["remote", "add", "origin", "https://example.invalid/x.git"],
        );
        assert_eq!(route_state_header(&r_repo, true).pr_ci, "offline");
        assert_eq!(route_state_header(&r_repo, false).pr_ci, "none");

        // Fleet empty dir & safety-mode repo
        let empty_fleet = dir.join("empty_fleet");
        let _ = fs::create_dir_all(&empty_fleet);
        assert!(
            run_route(
                &empty_fleet,
                &RouteOptions {
                    fleet: true,
                    ..RouteOptions::default()
                }
            )
            .1
            .contains("no git repositories")
        );
        let safety_repo = empty_fleet.join("safety");
        let _ = fs::create_dir_all(&safety_repo);
        git_ok(&safety_repo, &["init", "-q", "-b", "main"]);
        assert!(
            run_route(
                &empty_fleet,
                &RouteOptions {
                    fleet: true,
                    ..RouteOptions::default()
                }
            )
            .1
            .contains("[safety]")
        );

        // 5. Merge edge cases: non-git, origin refusal (branch/records/deep), no default branch, records off default & clean, missing branch, invalid branch, guarded refusal, conflict, off-default update-ref, dirty ff-only fail
        assert_eq!(run_local_merge(&empty_home, Some("x"), false, false).0, 2);
        assert_eq!(run_local_merge(&r_repo, Some("x"), false, false).0, 2);
        assert_eq!(run_local_merge(&r_repo, None, true, false).0, 2);
        assert_eq!(run_local_merge(&r_repo, None, false, true).0, 2);
        assert!(
            add_detach_worktree(&r_repo, "0000000000000000000000000000000000000000", "bad")
                .is_none()
        );

        let m_repo = dir.join("merge_e");
        let _ = fs::create_dir_all(&m_repo);
        git_ok(&m_repo, &["init", "-q", "-b", "unusual"]);
        let _ = fs::write(m_repo.join("a.txt"), "base\n");
        git_ok(&m_repo, &["add", "."]);
        git_ok(&m_repo, &["commit", "-q", "-m", "init"]);
        assert_eq!(run_local_merge(&m_repo, None, false, false).0, 2);

        git_ok(&m_repo, &["branch", "-m", "main"]);
        assert_eq!(run_local_merge(&m_repo, None, false, false).0, 2);
        assert_eq!(run_local_merge(&m_repo, Some("nope"), false, false).0, 2);
        assert_eq!(run_local_merge(&m_repo, None, true, false).0, 2);

        // Conflict branch
        git_ok(&m_repo, &["checkout", "-q", "-b", "feat/conflict"]);
        assert_eq!(run_local_merge(&m_repo, None, true, false).0, 2);
        let _ = fs::write(m_repo.join("a.txt"), "branch\n");
        git_ok(&m_repo, &["add", "."]);
        git_ok(&m_repo, &["commit", "-q", "-m", "branch edit"]);
        git_ok(&m_repo, &["checkout", "-q", "main"]);
        let _ = fs::write(m_repo.join("a.txt"), "main\n");
        git_ok(&m_repo, &["add", "."]);
        git_ok(&m_repo, &["commit", "-q", "-m", "main edit"]);
        assert_eq!(
            run_local_merge(&m_repo, Some("feat/conflict"), false, false).0,
            1
        );

        // Merge while checked out on feature branch (hits update-ref path)
        git_ok(&m_repo, &["checkout", "-q", "-b", "feat/clean"]);
        let _ = fs::write(m_repo.join("b.txt"), "clean\n");
        git_ok(&m_repo, &["add", "."]);
        git_ok(&m_repo, &["commit", "-q", "-m", "clean"]);
        assert_eq!(
            run_local_merge(&m_repo, Some("feat/clean"), false, false).0,
            0
        );

        // Merge fails ff-only when main has uncommitted conflict with incoming file
        git_ok(&m_repo, &["checkout", "-q", "-b", "feat/ff"]);
        let _ = fs::write(m_repo.join("c.txt"), "incoming\n");
        git_ok(&m_repo, &["add", "."]);
        git_ok(&m_repo, &["commit", "-q", "-m", "add c"]);
        git_ok(&m_repo, &["checkout", "-q", "main"]);
        let _ = fs::write(m_repo.join("c.txt"), "dirty untracked\n");
        assert_eq!(run_local_merge(&m_repo, Some("feat/ff"), false, false).0, 1);
        let _ = fs::remove_file(m_repo.join("c.txt"));

        // Guarded refusal via guards/manifest.toml
        let _ = fs::create_dir_all(m_repo.join("guards"));
        let _ = fs::write(
            m_repo.join("guards/manifest.toml"),
            "[[group]]\nname = \"g\"\npaths = [\"secret/**\"]\nedit = \"deny\"\n",
        );
        git_ok(&m_repo, &["add", "."]);
        git_ok(&m_repo, &["commit", "-q", "-m", "add manifest"]);
        git_ok(&m_repo, &["checkout", "-q", "-b", "feat/guard"]);
        let _ = fs::create_dir_all(m_repo.join("secret"));
        let _ = fs::write(m_repo.join("secret/x.txt"), "no\n");
        git_ok(&m_repo, &["add", "."]);
        git_ok(&m_repo, &["commit", "-q", "-m", "touch secret"]);
        git_ok(&m_repo, &["checkout", "-q", "main"]);
        assert_eq!(
            run_local_merge(&m_repo, Some("feat/guard"), false, false).0,
            1
        );
        // Clean branch passes guard check (covers report.ready == true under guards/manifest.toml)
        git_ok(&m_repo, &["checkout", "-q", "-b", "feat/safe"]);
        let _ = fs::write(m_repo.join("safe.txt"), "ok\n");
        git_ok(&m_repo, &["add", "."]);
        git_ok(&m_repo, &["commit", "-q", "-m", "safe"]);
        git_ok(&m_repo, &["checkout", "-q", "main"]);
        assert_eq!(
            run_local_merge(&m_repo, Some("feat/safe"), false, false).0,
            0
        );
        // Trigger worktree creation failure by blocking .git/worktrees with a file
        git_ok(&m_repo, &["checkout", "-q", "-b", "feat/wtfail"]);
        let _ = fs::write(m_repo.join("w.txt"), "w\n");
        git_ok(&m_repo, &["add", "."]);
        git_ok(&m_repo, &["commit", "-q", "-m", "w"]);
        git_ok(&m_repo, &["checkout", "-q", "main"]);
        let wt_meta = m_repo.join(".git/worktrees");
        let _ = fs::remove_dir_all(&wt_meta);
        let _ = fs::write(&wt_meta, "block");
        assert_eq!(run_local_merge(&m_repo, None, false, true).0, 2);
        assert_eq!(
            run_local_merge(&m_repo, Some("feat/wtfail"), false, false).0,
            1
        );
        let _ = fs::remove_file(&wt_meta);

        // 6. Drain edge cases: bad quarantine json, missing refs, open preflight fail, quarantine bad result json & empty reasons, close default outcome, split apply/refuse/err/missing, clean with token & worktree, land/update/unknown
        let d_repo = dir.join("drain_e");
        let _ = fs::create_dir_all(d_repo.join(".ratchet/queue"));
        let _ = fs::create_dir_all(d_repo.join(".scratch/d/issues"));
        git_ok(&d_repo, &["init", "-q", "-b", "main"]);
        let _ = fs::write(d_repo.join(".ratchet/queue/quarantine.json"), "not json");
        assert!(read_quarantine(&d_repo).is_empty());
        let _ = fs::write(d_repo.join(".ratchet/queue/quarantine.json"), "[]");
        assert!(read_quarantine(&d_repo).is_empty());
        let _ = fs::write(
            d_repo.join(".ratchet/queue/quarantine.json"),
            r#"{"a":"r","n":1}"#,
        );
        assert_eq!(read_quarantine(&d_repo).len(), 1);
        let t_ok = ".scratch/d/issues/01-ok.md";
        let _ = fs::write(
            d_repo.join(t_ok),
            "# OK\n\n**Status:** `ready-for-agent`\n\n## Intent & Invariants\n\nLong enough intent description to pass preflight checks cleanly.\n\n- [ ] One\n- [ ] Two\n",
        );
        let t_q = ".scratch/d/issues/02-q.md";
        let _ = fs::write(d_repo.join(t_q), "# Q\n\n**Status:** `ready-for-agent`\n");
        let _ = fs::write(d_repo.join(".gitignore"), ".ratchet/\n");
        git_ok(&d_repo, &["add", "."]);
        git_ok(&d_repo, &["commit", "-q", "-m", "init"]);
        // Non-fast route on clean repo with no drift proposal
        assert_eq!(
            run_route(
                &d_repo,
                &RouteOptions {
                    fast: false,
                    ..RouteOptions::default()
                }
            )
            .0,
            0
        );

        // Missing refs on open/quarantine/close/split/update/unknown
        for act in ["open", "quarantine", "close", "split", "update", "bogus"] {
            assert_eq!(
                run_drain(
                    &d_repo,
                    &DrainOptions {
                        action: String::from(act),
                        ..DrainOptions::default()
                    }
                )
                .0,
                2
            );
        }
        // Open fails preflight on t_q (short conjecture)
        assert_eq!(
            run_drain(
                &d_repo,
                &DrainOptions {
                    action: String::from("open"),
                    ticket_ref: Some(String::from(t_q)),
                    ..DrainOptions::default()
                }
            )
            .0,
            1
        );
        // Quarantine with non-object result JSON, missing result, and empty reasons
        let bad_res_f = dir.join("bad_drain_res.json");
        let _ = fs::write(&bad_res_f, "[]");
        assert_eq!(
            run_drain(
                &d_repo,
                &DrainOptions {
                    action: String::from("quarantine"),
                    ticket_ref: Some(String::from(t_q)),
                    result_path: Some(bad_res_f),
                    ..DrainOptions::default()
                }
            )
            .0,
            2
        );
        assert_eq!(
            run_drain(
                &empty_home,
                &DrainOptions {
                    action: String::from("plan"),
                    ..DrainOptions::default()
                }
            )
            .0,
            2
        );
        assert_eq!(
            run_drain(
                &d_repo,
                &DrainOptions {
                    action: String::from("quarantine"),
                    ticket_ref: Some(String::from(t_q)),
                    result_path: Some(dir.join("missing_drain_res.json")),
                    ..DrainOptions::default()
                }
            )
            .0,
            2
        );
        let ok_res_f = dir.join("ok_drain_res.json");
        let _ = fs::write(&ok_res_f, "{}");
        assert_eq!(
            run_drain(
                &d_repo,
                &DrainOptions {
                    action: String::from("quarantine"),
                    ticket_ref: Some(String::from(t_q)),
                    result_path: Some(ok_res_f),
                    ..DrainOptions::default()
                }
            )
            .0,
            0
        );
        assert_eq!(
            run_drain(
                &d_repo,
                &DrainOptions {
                    action: String::from("clean"),
                    ..DrainOptions::default()
                }
            )
            .0,
            0
        );
        assert_eq!(
            run_drain(
                &d_repo,
                &DrainOptions {
                    action: String::from("close"),
                    ticket_ref: Some(String::from("#9999")),
                    ..DrainOptions::default()
                }
            )
            .0,
            0
        );
        // Plan now sees quarantined + ready
        assert_eq!(
            run_drain(
                &d_repo,
                &DrainOptions {
                    action: String::from("plan"),
                    ..DrainOptions::default()
                }
            )
            .0,
            0
        );
        // Open then clean with explicit drain_token
        assert_eq!(
            run_drain(
                &d_repo,
                &DrainOptions {
                    action: String::from("open"),
                    ticket_ref: Some(String::from(t_ok)),
                    ..DrainOptions::default()
                }
            )
            .0,
            0
        );
        assert_eq!(
            run_drain(
                &d_repo,
                &DrainOptions {
                    action: String::from("clean"),
                    drain_token: String::from("tok1"),
                    ..DrainOptions::default()
                }
            )
            .0,
            0
        );
        // Close with default outcome (empty string)
        assert_eq!(
            run_drain(
                &d_repo,
                &DrainOptions {
                    action: String::from("close"),
                    ticket_ref: Some(String::from(t_ok)),
                    ..DrainOptions::default()
                }
            )
            .0,
            0
        );
        // Drain split: ok, refused, bad plan
        let good_sp = dir.join("sp_ok.json");
        let _ = fs::write(
            &good_sp,
            r#"{"parts":[{"title":"A","promises":["One"]},{"title":"B","promises":["Two"]}]}"#,
        );
        assert_eq!(
            run_drain(
                &d_repo,
                &DrainOptions {
                    action: String::from("split"),
                    ticket_ref: Some(String::from(t_ok)),
                    plan_path: Some(good_sp),
                    ..DrainOptions::default()
                }
            )
            .0,
            0
        );
        assert_eq!(
            run_drain(
                &d_repo,
                &DrainOptions {
                    action: String::from("split"),
                    ticket_ref: Some(String::from(t_q)),
                    plan_path: Some(empty_plan),
                    ..DrainOptions::default()
                }
            )
            .0,
            1
        );
        assert_eq!(
            run_drain(
                &d_repo,
                &DrainOptions {
                    action: String::from("split"),
                    ticket_ref: Some(String::from(t_q)),
                    plan_path: Some(dir.join("missing_sp.json")),
                    ..DrainOptions::default()
                }
            )
            .0,
            2
        );
        // Drain update on unopened ticket refuses (exit 1) & land unknown branch (exit 2)
        assert_eq!(
            run_drain(
                &d_repo,
                &DrainOptions {
                    action: String::from("update"),
                    ticket_ref: Some(String::from(t_ok)),
                    ..DrainOptions::default()
                }
            )
            .0,
            1
        );
        assert_eq!(
            run_drain(
                &d_repo,
                &DrainOptions {
                    action: String::from("land"),
                    ticket_ref: Some(String::from("no-branch")),
                    ..DrainOptions::default()
                }
            )
            .0,
            2
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn parity_merge_deep_records_drain_preflight_and_companions_edges() {
        let dir = temp_dir("wf-parity");
        let home = dir.join("home");
        let repo = dir.join("repo");
        let _ = fs::create_dir_all(home.join(".claude/skills/bare-home"));
        let _ = fs::write(home.join(".claude/skills/bare-home/SKILL.md"), "---\n---\n");
        let _ = fs::create_dir_all(repo.join(".agents/skills/bare-repo"));
        let _ = fs::write(repo.join(".agents/skills/bare-repo/SKILL.md"), "---\n---\n");
        let plug = dir.join("plug");
        let _ = fs::create_dir_all(plug.join("skills/nested/deep-skill"));
        let _ = fs::write(plug.join("skills/nested/deep-skill/SKILL.md"), "---\n---\n");
        let mut disc = BTreeMap::new();
        disc.insert(String::from("plug"), plug);
        assert!(is_skill_installed("bare-repo", &disc, Some(&repo), &home));
        assert!(is_skill_installed("bare-home", &disc, Some(&repo), &home));
        assert!(is_skill_installed("deep-skill", &disc, Some(&repo), &home));
        assert!(!is_skill_installed(
            "missing-skill",
            &disc,
            Some(&repo),
            &home
        ));

        let _ = fs::create_dir_all(repo.join("docs/process"));
        let _ = fs::create_dir_all(repo.join(".scratch/w/issues"));
        git_ok(&repo, &["init", "-q", "-b", "main"]);
        let _ = fs::write(
            repo.join("docs/process/binding.md"),
            "# B\n\n## Entry points\n\n| Name | Command |\n| --- | --- |\n| check | `sh -c true` |\n| check-deep | `sh -c false` |\n",
        );
        let tref = ".scratch/w/issues/01-widget.md";
        let ticket_body = "# Widget\n\n**Status:** `ready-for-agent`\n\n## Intent & Invariants\n\nBuild the widget cleanly with deterministic results and zero side effects.\n";
        let _ = fs::write(repo.join(tref), ticket_body);
        let _ = fs::write(repo.join("evil.md"), ticket_body);
        let hooks_dir = repo.join(".git/hooks");
        let _ = fs::create_dir_all(&hooks_dir);
        for hook in ["pre-commit", "commit-msg"] {
            let hp = hooks_dir.join(hook);
            let _ = fs::write(
                &hp,
                format!(
                    "#!/bin/sh\nif [ -n \"${{RATCHET_HOOK_PROBE:-}}\" ]; then printf \"%s\\n\" \"{hook}\" > \"$RATCHET_HOOK_PROBE\"; exit 0; fi\nexit 0\n"
                ),
            );
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&hp, fs::Permissions::from_mode(0o755));
            }
        }
        git_ok(&repo, &["add", "."]);
        git_ok(&repo, &["commit", "-q", "-m", "init"]);

        assert!(!at_a_ticket_path(
            "missing.md",
            &dir.join("nonexistent-root")
        ));
        assert!(!at_a_ticket_path("missing.md", &repo));
        let outside = dir.join("outside.md");
        let _ = fs::write(&outside, "# Outside\n");
        assert!(!at_a_ticket_path("../outside.md", &repo));
        let hard_link_ticket = repo.join(".scratch/w/issues/02-link.md");
        let _ = fs::hard_link(repo.join(tref), &hard_link_ticket);
        assert!(!at_a_ticket_path(".scratch/w/issues/02-link.md", &repo));
        let _ = fs::remove_file(&hard_link_ticket);
        assert!(!at_a_ticket_path("evil.md", &repo));
        assert!(at_a_ticket_path(tref, &repo));
        assert!(!branch_names_number("feature/10-x", 1));
        assert!(branch_names_number("feature/1-x", 1));

        // Non-git common dir, binding_entry_point short row/placeholder, run_shell_entry empty, parse_deep_records blank line
        let nogit_dir = dir.join("nogit_common");
        let _ = fs::create_dir_all(&nogit_dir);
        assert_eq!(git_common_dir(&nogit_dir), nogit_dir.join(".git"));
        let _ = fs::create_dir_all(nogit_dir.join("docs/process"));
        let _ = fs::write(
            nogit_dir.join("docs/process/binding.md"),
            "## Entry points\n\n| Name | Command |\n| --- | --- |\n| check | `<cmd>` |\n",
        );
        assert_eq!(binding_entry_point(&nogit_dir, "check"), None);
        assert!(run_shell_entry(&nogit_dir, "").is_err());
        assert!(parse_deep_records(&nogit_dir).is_err());
        let bad_commit_p = nogit_dir.join("bad_commit.jsonl");
        let _ = fs::write(&bad_commit_p, "{\"commit\":\"bad\",\"status\":\"green\"}\n");
        assert!(parse_deep_records(&bad_commit_p).is_err());
        let bad_status_p = nogit_dir.join("bad_status.jsonl");
        let _ = fs::write(
            &bad_status_p,
            "{\"commit\":\"0000000000000000000000000000000000000000\",\"status\":\"bogus\"}\n",
        );
        assert!(parse_deep_records(&bad_status_p).is_err());

        // Repo without binding.md for merge --deep green fallback
        let nobind = dir.join("nobind_repo");
        let _ = fs::create_dir_all(&nobind);
        git_ok(&nobind, &["init", "-q", "-b", "main"]);
        let _ = fs::write(nobind.join("a.txt"), "hi\n");
        git_ok(&nobind, &["add", "."]);
        git_ok(&nobind, &["commit", "-q", "-m", "init"]);
        let linked_wt = dir.join("nobind_linked_wt");
        git_ok(
            &nobind,
            &[
                "worktree",
                "add",
                "--quiet",
                "--detach",
                &linked_wt.to_string_lossy(),
                "HEAD",
            ],
        );
        assert!(git_common_dir(&linked_wt).is_absolute());
        git_ok(
            &nobind,
            &[
                "worktree",
                "remove",
                "--force",
                &linked_wt.to_string_lossy(),
            ],
        );
        assert_eq!(run_local_merge(&nobind, None, false, true).0, 0);
        // Append blank line to ratchet-deep.jsonl and check latest_deep_red_on_default returns Ok(None) on green
        let _ = OpenOptions::new()
            .append(true)
            .open(nobind.join(".git/ratchet-deep.jsonl"))
            .and_then(|mut f| writeln!(f));
        assert_eq!(latest_deep_red_on_default(&nobind, "main"), Ok(None));
        // Staged rename for dirty_porcelain_paths
        git_ok(&nobind, &["mv", "a.txt", "b.txt"]);
        let renamed = dirty_porcelain_paths(&nobind);
        assert!(renamed.contains(&String::from("b.txt")));
        assert!(renamed.contains(&String::from("a.txt")));

        let bad_path_pf = run_feature_preflight(&repo, "evil.md", Some("main"), None);
        assert!(!bad_path_pf.ok);
        git_ok(&repo, &["checkout", "-q", "-b", "feature/99-wrong"]);
        let wrong_b = run_feature_preflight(&repo, tref, Some("main"), Some("feature/99-wrong"));
        assert!(!wrong_b.ok);
        git_ok(&repo, &["checkout", "-q", "-b", "feature/1-widget"]);
        let armed = run_feature_preflight(&repo, tref, Some("main"), Some("feature/1-widget"));
        assert!(armed.ok, "{:?}", armed.failures);
        assert!(armed.start.is_some());
        assert!(armed.to_json_pretty().contains("\"start\""));

        // Armed preflight with origin remote present (hits forge branch in run_feature_preflight)
        let bare_pf = dir.join("bare_pf.git");
        let _ = fs::create_dir_all(&bare_pf);
        git_ok(&bare_pf, &["init", "--bare", "-q", "-b", "main"]);
        git_ok(
            &repo,
            &["remote", "add", "origin", &bare_pf.to_string_lossy()],
        );
        git_ok(&repo, &["push", "-q", "origin", "feature/1-widget"]);
        let _ = fs::remove_dir_all(repo.join(".ratchet"));
        let armed_forge =
            run_feature_preflight(&repo, tref, Some("main"), Some("feature/1-widget"));
        assert!(armed_forge.ok, "{:?}", armed_forge.failures);
        let _ = fs::remove_dir_all(repo.join(".ratchet"));
        git_ok(&repo, &["remote", "remove", "origin"]);

        git_ok(&repo, &["checkout", "-q", "main"]);
        assert!(is_allowed_record_path("docs/adr/0001-a.md"));
        assert!(is_allowed_record_path("docs/features/x/spec.md"));
        assert!(is_allowed_record_path(".scratch/x/spec.md"));
        assert!(is_allowed_record_path(".scratch/changes/c.md"));
        assert!(is_allowed_record_path(".scratch/x/issues/01-a.md"));
        assert!(!is_allowed_record_path("src/evil.py"));

        let (dc, dlines) = run_local_merge(&repo, None, false, true);
        assert_eq!(dc, 1, "{dlines:?}");

        let (held_c, held_l) = run_local_merge(&repo, Some("feature/1-widget"), false, false);
        assert_eq!(held_c, 1, "{held_l:?}");
        assert!(held_l.iter().any(|l| l.contains("tier2:")));

        let deep_jsonl = repo.join(".git/ratchet-deep.jsonl");
        let _ = fs::write(&deep_jsonl, "not-json\n");
        assert_eq!(run_local_merge(&repo, None, false, true).0, 2);
        assert_eq!(
            run_local_merge(&repo, Some("feature/1-widget"), false, false).0,
            1
        );
        let _ = fs::remove_file(&deep_jsonl);

        let _ = fs::write(
            repo.join("docs/process/binding.md"),
            "# B\n\n## Entry points\n\n| Name | Command |\n| --- | --- |\n| check | `sh -c false` |\n| check-deep | `/nonexistent-ratchet-cmd-xyz` |\n",
        );
        git_ok(&repo, &["add", "."]);
        git_ok(&repo, &["commit", "-q", "-m", "chore: red check"]);
        assert_eq!(run_local_merge(&repo, None, false, true).0, 2);
        let _ = fs::remove_file(&deep_jsonl);
        let (fail_g, fail_gl) = run_local_merge(&repo, Some("feature/1-widget"), false, false);
        assert_eq!(fail_g, 1, "{fail_gl:?}");
        assert!(fail_gl.iter().any(|l| l.contains("gates:")));

        // Unrunnable check command + missing check entry point + missing check-deep
        let _ = fs::write(
            repo.join("docs/process/binding.md"),
            "# B\n\n## Entry points\n\n| Name | Command |\n| --- | --- |\n| check | `/nonexistent-ratchet-cmd-xyz` |\n",
        );
        git_ok(&repo, &["add", "."]);
        git_ok(&repo, &["commit", "-q", "-m", "chore: bad check bin"]);
        assert_eq!(run_local_merge(&repo, None, false, true).0, 2);
        let _ = fs::remove_file(&deep_jsonl);
        assert_eq!(
            run_local_merge(&repo, Some("feature/1-widget"), false, false).0,
            1
        );

        let _ = fs::write(repo.join("docs/process/binding.md"), "# B\n");
        git_ok(&repo, &["add", "."]);
        git_ok(&repo, &["commit", "-q", "-m", "chore: no check entry"]);
        assert_eq!(
            run_local_merge(&repo, Some("feature/1-widget"), false, false).0,
            1
        );

        let _ = fs::create_dir_all(repo.join("src"));
        let _ = fs::write(repo.join("src/evil.py"), "x = 1\n");
        let (rec_bad, rec_bl) = run_local_merge(&repo, None, true, false);
        assert_eq!(rec_bad, 2, "{rec_bl:?}");
        assert!(rec_bl[0].contains("src/evil.py"));
        let _ = fs::remove_file(repo.join("src/evil.py"));

        let (op_c, _) = run_drain(
            &repo,
            &DrainOptions {
                action: String::from("open"),
                ticket_ref: Some(String::from(tref)),
                ..DrainOptions::default()
            },
        );
        assert_eq!(op_c, 0);
        assert_eq!(
            run_drain(
                &repo,
                &DrainOptions {
                    action: String::from("check"),
                    ticket_ref: Some(String::from("#999")),
                    ..DrainOptions::default()
                }
            )
            .0,
            2
        );
        let (u0, u0o) = run_drain(
            &repo,
            &DrainOptions {
                action: String::from("update"),
                ticket_ref: Some(String::from(tref)),
                ..DrainOptions::default()
            },
        );
        assert_eq!(u0, 0, "{u0o}");
        assert!(u0o.contains("\"moved\": false"));

        let _ = fs::write(repo.join("main_only.txt"), "m\n");
        git_ok(&repo, &["add", "."]);
        git_ok(&repo, &["commit", "-q", "-m", "chore: advance main"]);
        let (u1, u1o) = run_drain(
            &repo,
            &DrainOptions {
                action: String::from("update"),
                ticket_ref: Some(String::from(tref)),
                ..DrainOptions::default()
            },
        );
        assert_eq!(u1, 0, "{u1o}");
        assert!(u1o.contains("\"moved\": true"));

        let wt = repo.join(".ratchet/worktrees/widget");
        let _ = fs::write(wt.join("main_only.txt"), "conflict-wt\n");
        git_ok(&wt, &["add", "."]);
        git_ok(&wt, &["commit", "-q", "-m", "role committed"]);
        assert_eq!(
            run_drain(
                &repo,
                &DrainOptions {
                    action: String::from("check"),
                    ticket_ref: Some(String::from(tref)),
                    ..DrainOptions::default()
                }
            )
            .0,
            1
        );

        let _ = fs::write(repo.join("main_only.txt"), "conflict-main\n");
        git_ok(&repo, &["add", "."]);
        git_ok(&repo, &["commit", "-q", "-m", "main conflict"]);
        let (u2, u2o) = run_drain(
            &repo,
            &DrainOptions {
                action: String::from("update"),
                ticket_ref: Some(String::from(tref)),
                ..DrainOptions::default()
            },
        );
        assert_eq!(u2, 2, "{u2o}");
        assert!(u2o.contains("main_only.txt"));

        let _ = fs::write(wt.join("main_only.txt"), "dirty-kept\n");
        let _ = fs::write(repo.join("main_only.txt"), "conflict-wt\n");
        git_ok(&repo, &["add", "."]);
        git_ok(&repo, &["commit", "-q", "-m", "align for apply"]);
        assert_eq!(
            run_drain(
                &repo,
                &DrainOptions {
                    action: String::from("close"),
                    ticket_ref: Some(String::from(tref)),
                    ..DrainOptions::default()
                }
            )
            .0,
            0
        );
        assert_eq!(
            run_drain(
                &repo,
                &DrainOptions {
                    action: String::from("check"),
                    ticket_ref: Some(String::from(tref)),
                    ..DrainOptions::default()
                }
            )
            .0,
            2
        );
        // Missing ticket ref on check/update/land + missing ticket on update + unnumbered ticket update
        for act in ["check", "update", "land"] {
            assert_eq!(
                run_drain(
                    &repo,
                    &DrainOptions {
                        action: String::from(act),
                        ticket_ref: None,
                        ..DrainOptions::default()
                    }
                )
                .0,
                2
            );
        }
        assert_eq!(
            run_drain(
                &repo,
                &DrainOptions {
                    action: String::from("update"),
                    ticket_ref: Some(String::from("#999")),
                    ..DrainOptions::default()
                }
            )
            .0,
            1
        );
        let unnum = ".scratch/w/issues/unnumbered.md";
        let _ = fs::write(repo.join(unnum), ticket_body);
        assert_eq!(
            run_drain(
                &repo,
                &DrainOptions {
                    action: String::from("update"),
                    ticket_ref: Some(String::from(unnum)),
                    ..DrainOptions::default()
                }
            )
            .0,
            1
        );
        let _ = fs::remove_file(repo.join(unnum));

        // Missing worktree directory while queue note still exists -> check exit 3, update exit 1
        let ghost_note = QueueNote {
            branch: String::from("feature/1-widget"),
            base: String::from("main"),
            worktree: dir.join("missing_wt_dir"),
            start_head: String::from("0000000000000000000000000000000000000000"),
        };
        write_queue_note(&repo, "widget", tref, &ghost_note);
        assert_eq!(
            run_drain(
                &repo,
                &DrainOptions {
                    action: String::from("check"),
                    ticket_ref: Some(String::from(tref)),
                    ..DrainOptions::default()
                }
            )
            .0,
            3
        );
        assert_eq!(
            run_drain(
                &repo,
                &DrainOptions {
                    action: String::from("update"),
                    ticket_ref: Some(String::from(tref)),
                    ..DrainOptions::default()
                }
            )
            .0,
            1
        );
        let _ = fs::remove_file(queue_note_path(&repo, "widget"));

        // Restore refused when dirty checkout holds a kept patch
        let kept_dirty = kept_patch_path(&repo, "feature/1-widget");
        assert!(kept_dirty.is_file());
        assert_eq!(
            run_drain(
                &repo,
                &DrainOptions {
                    action: String::from("restore"),
                    ticket_ref: Some(String::from("feature/1-widget")),
                    ..DrainOptions::default()
                }
            )
            .0,
            1
        );
        let _ = fs::remove_dir_all(repo.join(".ratchet"));
        git_ok(&repo, &["add", "-A"]);
        git_ok(&repo, &["commit", "-q", "-m", "clean before restore"]);
        let (rc_res, rc_out) = run_drain(
            &repo,
            &DrainOptions {
                action: String::from("restore"),
                ticket_ref: Some(String::from("feature/1-widget")),
                ..DrainOptions::default()
            },
        );
        assert_eq!(rc_res, 0, "out={rc_out}");

        let _ = fs::remove_dir_all(&dir);
    }
}
