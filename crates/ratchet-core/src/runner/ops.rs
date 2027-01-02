use crate::config::{CONFIG_FILENAME, GateConfig, RatchetConfig};
use crate::git::{git_dirs, read_head};
use crate::json::{JsonValue, parse_json};
use crate::toml::{TomlValue, parse_toml};
use crate::triggers::{BINDING_REL, parse_binding_gate_rows};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use super::CommandExecutor;
use super::bite::{BiteFault, BiteSpec, io_err, load_bites_config};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchCiReport {
    pub ok: bool,
    pub message: String,
}

#[must_use]
pub fn run_watch_ci(
    branch: Option<&str>,
    repo: Option<&str>,
    root: &Path,
    executor: &dyn CommandExecutor,
) -> WatchCiReport {
    let mut args = vec!["run", "list", "--limit", "5"];
    if let Some(b) = branch {
        args.push("--branch");
        args.push(b);
    }
    if let Some(r) = repo {
        args.push("--repo");
        args.push(r);
    }
    let list = executor.run_program("gh", &args, root);
    if list.exit_code != 0 {
        return WatchCiReport {
            ok: false,
            message: format!("gh run list failed: {}", list.stderr.trim()),
        };
    }
    let trimmed = list.stdout.trim();
    if trimmed.is_empty() {
        return WatchCiReport {
            ok: true,
            message: String::from("watch-ci: no workflow runs found"),
        };
    }
    WatchCiReport {
        ok: true,
        message: format!("watch-ci:\n{trimmed}"),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NextRecommendation {
    pub action: String,
    pub reason: String,
}

impl NextRecommendation {
    #[must_use]
    pub fn format_text(&self) -> String {
        format!("next: {}\nwhy: {}\n", self.action, self.reason)
    }
}

#[must_use]
pub fn recommend_next(root: &Path) -> NextRecommendation {
    let config_path = root.join(CONFIG_FILENAME);
    let legacy_binding = root.join("docs/process/binding.md");
    if !config_path.is_file() {
        if legacy_binding.is_file() {
            return NextRecommendation {
                action: String::from("ratchet migrate --apply"),
                reason: String::from("legacy docs/process/binding.md found without ratchet.toml"),
            };
        }
        return NextRecommendation {
            action: String::from("adopt ratchet and create ratchet.toml"),
            reason: String::from("no ratchet.toml or legacy binding found"),
        };
    }
    let open_disputes = list_disputes(root)
        .into_iter()
        .filter(|d| d.status == "open")
        .count();
    if open_disputes > 0 {
        return NextRecommendation {
            action: String::from("ratchet dispute --list"),
            reason: format!("{open_disputes} open dispute(s) in docs/disputes/"),
        };
    }
    let owed_count = count_owed_items(root);
    if owed_count > 0 {
        return NextRecommendation {
            action: String::from("resolve owed items in quality/owed.toml"),
            reason: format!("{owed_count} owed item(s) recorded"),
        };
    }
    let features_dir = root.join("docs/features");
    if let Ok(entries) = fs::read_dir(&features_dir)
        && let Some(active) = entries
            .flatten()
            .filter(|e| e.path().is_dir())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .next()
    {
        return NextRecommendation {
            action: format!("continue feature '{active}' and run ratchet check"),
            reason: format!("active feature directory docs/features/{active}"),
        };
    }
    if let Some(dirs) = git_dirs(root)
        && let Some(head) = read_head(&dirs.git_dir)
        && let Some(branch) = head.branch()
        && matches!(branch, "main" | "master")
    {
        return NextRecommendation {
            action: String::from("create a feature branch off main"),
            reason: format!("currently on default branch '{branch}'"),
        };
    }
    NextRecommendation {
        action: String::from("ratchet check"),
        reason: String::from("workspace is ready for gate verification"),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditFinding {
    pub severity: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditReport {
    pub ok: bool,
    pub findings: Vec<AuditFinding>,
}

impl AuditReport {
    #[must_use]
    pub fn to_json(&self) -> String {
        let items = self
            .findings
            .iter()
            .map(|f| {
                JsonValue::Object(vec![
                    (String::from("severity"), JsonValue::Str(f.severity.clone())),
                    (String::from("message"), JsonValue::Str(f.message.clone())),
                ])
            })
            .collect();
        JsonValue::Object(vec![
            (String::from("ok"), JsonValue::Bool(self.ok)),
            (String::from("findings"), JsonValue::Array(items)),
        ])
        .to_json()
    }

    #[must_use]
    pub fn format_text(&self) -> String {
        let mut out = String::new();
        for f in &self.findings {
            let _ = writeln!(out, "[{}] {}", f.severity, f.message);
        }
        let verdict = if self.ok { "ok" } else { "failed" };
        let _ = writeln!(
            out,
            "ratchet audit: {verdict} ({} findings)",
            self.findings.len()
        );
        out
    }
}

const BUILTIN_PLUGIN_GATE_NAMES: [&str; 21] = [
    "flags",
    "markers",
    "markers-staged",
    "prose",
    "snapshots-check",
    "ratchet-lowered",
    "suppressions",
    "suppressions-staged",
    "comments",
    "commits",
    "bite",
    "change-size",
    "guard-diff",
    "settings-check",
    "conformance",
    "incidents",
    "triggers",
    "pins",
    "secrets",
    "secrets-staged",
    "hooks-installed",
];

const BUILTIN_PLUGIN_CMD_PREFIXES: [&str; 4] = [
    "ratchet gate ",
    "ratchet conformance",
    "ratchet triggers",
    "ratchet bite",
];

const TEST_OR_TOOL_DOMAIN_GATES: [&str; 9] = [
    "pins",
    "supply-chain",
    "test-counts",
    "lint-workflows",
    "test-hygiene",
    "bite",
    "settings-check",
    "conformance",
    "incidents",
];

fn is_builtin_plugin_gate(gate: &GateConfig) -> bool {
    BUILTIN_PLUGIN_GATE_NAMES.contains(&gate.name.as_str())
        || BUILTIN_PLUGIN_CMD_PREFIXES
            .iter()
            .any(|prefix| gate.command.contains(prefix))
}

pub(super) fn bite_mutated_paths(fault: &BiteFault) -> Vec<&str> {
    match fault {
        BiteFault::Write { path, .. } => vec![path.as_str()],
        BiteFault::Replace(swaps) | BiteFault::RegexReplace(swaps) => {
            swaps.iter().map(|(p, _, _)| p.as_str()).collect()
        }
        BiteFault::JsonPointer(edits) => edits.iter().map(|(p, _, _)| p.as_str()).collect(),
        BiteFault::Remove(paths) => paths.iter().map(String::as_str).collect(),
        BiteFault::Patch(_) | BiteFault::Fixture(_) => Vec::new(),
    }
}

fn is_adopt_scaffold_bite(bite: &BiteSpec) -> bool {
    matches!(
        &bite.fault,
        BiteFault::Write { path, .. } if path.starts_with("quality/bites/_ratchet_bite_")
    )
}

fn is_generic_expect_phrase(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    lower.is_empty() || matches!(lower.as_str(), "fail" | "failed" | "error" | "exit code 1")
}

pub(super) fn bite_expect_hygiene_violation(bite: &BiteSpec) -> Option<String> {
    if is_adopt_scaffold_bite(bite) {
        return None;
    }
    if bite.expect.is_empty() {
        return Some(format!(
            "bite '{}/{}' has empty expect; specify a concrete diagnostic phrase (>= 6 chars)",
            bite.gate, bite.name
        ));
    }
    for exp in &bite.expect {
        let trimmed = exp.trim();
        if is_generic_expect_phrase(trimmed) {
            return Some(format!(
                "bite '{}/{}' uses generic expect = {trimmed:?}; specify a concrete diagnostic phrase (>= 6 chars)",
                bite.gate, bite.name
            ));
        }
        if trimmed.chars().count() < 6 {
            return Some(format!(
                "bite '{}/{}' uses short expect = {trimmed:?} (< 6 chars); specify a concrete diagnostic phrase",
                bite.gate, bite.name
            ));
        }
    }
    None
}

fn audit_bites(root: &Path, cfg: &RatchetConfig, findings: &mut Vec<AuditFinding>) {
    let Ok(bites_cfg) = load_bites_config(root) else {
        return;
    };
    let bites = &bites_cfg.bites;
    if bites.is_empty() {
        return;
    }
    let bit_gates: BTreeSet<&str> = bites.iter().map(|b| b.gate.as_str()).collect();
    for gate in &cfg.gates {
        if matches!(gate.tier.as_str(), "0" | "1")
            && !is_builtin_plugin_gate(gate)
            && !bit_gates.contains(gate.name.as_str())
        {
            findings.push(AuditFinding {
                severity: String::from("warn"),
                message: format!("gate '{}' has no [[bite]] in quality/bites.toml", gate.name),
            });
        }
    }
    for bite in bites {
        if !TEST_OR_TOOL_DOMAIN_GATES.contains(&bite.gate.as_str()) {
            let paths = bite_mutated_paths(&bite.fault);
            if !paths.is_empty()
                && paths
                    .iter()
                    .all(|p| p.starts_with("tests/") || p.starts_with("tools/"))
            {
                findings.push(AuditFinding {
                    severity: String::from("warn"),
                    message: format!(
                        "bite '{}/{}' only mutates files under tests/ or tools/",
                        bite.gate, bite.name
                    ),
                });
            }
        }
        if let Some(msg) = bite_expect_hygiene_violation(bite) {
            findings.push(AuditFinding {
                severity: String::from("error"),
                message: msg,
            });
        }
    }
}

#[must_use]
pub fn run_audit(root: &Path) -> AuditReport {
    let mut findings = Vec::new();
    let cfg_path = root.join(CONFIG_FILENAME);
    let cfg = match RatchetConfig::load(&cfg_path) {
        Ok(loaded) => loaded,
        Err(err) => {
            findings.push(AuditFinding {
                severity: String::from("error"),
                message: err.to_string(),
            });
            return AuditReport {
                ok: false,
                findings,
            };
        }
    };

    if cfg.gates.is_empty() {
        findings.push(AuditFinding {
            severity: String::from("error"),
            message: String::from("ratchet.toml declares no [[gate]] entries"),
        });
    }

    for gate in &cfg.gates {
        if gate.command.trim_start().starts_with('#') {
            findings.push(AuditFinding {
                severity: String::from("error"),
                message: format!(
                    "gate '{}' command starts with '#' and runs as a bash comment no-op",
                    gate.name
                ),
            });
        }
    }

    let manifest_path = root.join("guards/manifest.toml");
    if manifest_path.is_file()
        && let Ok(text) = fs::read_to_string(&manifest_path)
        && let Ok(parsed) = parse_toml(&text)
        && let Some(groups) = parsed.get("group").and_then(TomlValue::as_array)
    {
        let covered: BTreeSet<&str> = cfg
            .guards
            .iter()
            .flat_map(|g| g.paths.iter().map(String::as_str))
            .collect();
        for group in groups {
            if let Some(paths) = group.get("paths").and_then(TomlValue::as_string_list) {
                for p in paths {
                    if !covered.contains(p.as_str()) {
                        findings.push(AuditFinding {
                            severity: String::from("error"),
                            message: format!(
                                "guard path '{p}' from guards/manifest.toml is missing in ratchet.toml"
                            ),
                        });
                    }
                }
            }
        }
    }

    audit_bites(root, &cfg, &mut findings);

    let ok = !findings.iter().any(|f| f.severity == "error");
    AuditReport { ok, findings }
}

#[derive(Debug, Clone, Default)]
pub struct DoctorOptions {
    pub repair_pins: bool,
    pub prune_pins: bool,
    pub repair_locks: bool,
    pub versions_dir: Option<PathBuf>,
    pub bin_cache_dir: Option<PathBuf>,
    pub sibling_roots: Vec<PathBuf>,
}

fn check_stale_locks(root: &Path, repair: bool) -> DoctorCheck {
    let state_dir = root.join(".ratchet");
    let mut stale: Vec<(String, PathBuf)> = Vec::new();
    let pid_path = state_dir.join("ratchetd.pid");
    if pid_path.is_file() && !crate::fleet::pid_file_is_alive(&pid_path) {
        stale.push((String::from("ratchetd.pid"), pid_path));
    }
    for entry in fs::read_dir(state_dir.join("reports"))
        .into_iter()
        .flatten()
        .flatten()
    {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if path.is_file()
            && Path::new(&name)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("lock"))
            && !crate::fleet::pid_file_is_alive(&path)
        {
            stale.push((format!("reports/{name}"), path));
        }
    }
    stale.sort_by(|a, b| a.0.cmp(&b.0));
    if stale.is_empty() {
        return DoctorCheck {
            name: String::from("stale-locks"),
            ok: true,
            detail: String::from("no stale lock or pid files"),
        };
    }
    let labels: Vec<String> = stale.iter().map(|(label, _)| label.clone()).collect();
    if repair {
        for (_, path) in stale {
            let _ = fs::remove_file(path);
        }
        return DoctorCheck {
            name: String::from("stale-locks"),
            ok: true,
            detail: format!("reaped stale lock/pid files: [{}]", labels.join(", ")),
        };
    }
    DoctorCheck {
        name: String::from("stale-locks"),
        ok: false,
        detail: format!(
            "stale lock/pid files: [{}]; run `ratchet doctor --repair-locks` to remove",
            labels.join(", ")
        ),
    }
}

pub(super) fn resolve_cache_dir(env_val: Option<&str>, home: Option<&str>, leaf: &str) -> PathBuf {
    if let Some(dir) = env_val.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(dir);
    }
    home.map(str::trim).filter(|s| !s.is_empty()).map_or_else(
        || PathBuf::from(".ratchet").join(leaf),
        |h| PathBuf::from(h).join(".ratchet").join(leaf),
    )
}

fn default_bin_cache_dir() -> PathBuf {
    let env_dir = std::env::var("RATCHET_BIN_CACHE_DIR").ok();
    let home = std::env::var("HOME").ok();
    resolve_cache_dir(env_dir.as_deref(), home.as_deref(), "bin")
}

fn read_pinned_version(repo_root: &Path) -> Option<String> {
    if let Ok(toml_text) = fs::read_to_string(repo_root.join(CONFIG_FILENAME))
        && let Ok(parsed) = parse_toml(&toml_text)
        && let Some(project) = parsed.get("project")
        && let Some(ver) = project
            .get("pin")
            .or_else(|| project.get("ratchet_version"))
            .or_else(|| project.get("version"))
            .and_then(TomlValue::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.starts_with('<'))
    {
        return Some(ver.to_owned());
    }
    if let Ok(binding) = fs::read_to_string(repo_root.join("docs/process/binding.md")) {
        for line in binding.lines() {
            if let Some(rest) = line.trim().strip_prefix("- Ratchet plugin:")
                && let Some(ver) = rest
                    .split_whitespace()
                    .next()
                    .filter(|s| !s.is_empty() && !s.starts_with('<'))
            {
                return Some(ver.to_owned());
            }
        }
    }
    None
}

pub(super) fn check_pin_cache(
    root: &Path,
    versions_dir: &Path,
    bin_cache_dir: &Path,
) -> DoctorCheck {
    let Some(pinned) = read_pinned_version(root) else {
        return DoctorCheck {
            name: String::from("pin-cache"),
            ok: true,
            detail: String::from("no version pin configured"),
        };
    };
    if pinned == crate::VERSION {
        return DoctorCheck {
            name: String::from("pin-cache"),
            ok: true,
            detail: format!("pin {pinned} matches running ratchet {}", crate::VERSION),
        };
    }
    if bin_cache_dir.join(&pinned).exists() || versions_dir.join(&pinned).exists() {
        return DoctorCheck {
            name: String::from("pin-cache"),
            ok: true,
            detail: format!("pin {pinned} cached"),
        };
    }
    DoctorCheck {
        name: String::from("pin-cache"),
        ok: false,
        detail: format!(
            "pinned version {pinned} missing from {} and {}",
            versions_dir.display(),
            bin_cache_dir.display()
        ),
    }
}

pub(super) fn find_repair_target(
    pinned: Option<&str>,
    versions_dir: &Path,
    bin_cache_dir: &Path,
    active_plugin_dir: Option<&Path>,
) -> Option<PathBuf> {
    let target_ver = pinned.unwrap_or(crate::VERSION);
    let ver_dir = versions_dir.join(target_ver);
    if ver_dir.is_dir() {
        return Some(ver_dir);
    }
    let bin_dir = bin_cache_dir.join(target_ver);
    if bin_dir.is_dir() {
        return Some(bin_dir);
    }
    if target_ver == crate::VERSION {
        return active_plugin_dir
            .filter(|p| p.is_dir())
            .map(Path::to_path_buf);
    }
    None
}

pub(super) fn repair_plugin_pin(
    root: &Path,
    versions_dir: &Path,
    bin_cache_dir: &Path,
    active_plugin_dir: Option<&Path>,
) -> DoctorCheck {
    let Some(dirs) = git_dirs(root) else {
        return DoctorCheck {
            name: String::from("repair-pins"),
            ok: false,
            detail: String::from("not a git repository; cannot locate git common dir"),
        };
    };
    let pointer = dirs.common_dir.join("ratchet-plugin");
    if let Ok(raw) = fs::read_to_string(&pointer) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && Path::new(trimmed).is_dir() {
            return DoctorCheck {
                name: String::from("repair-pins"),
                ok: true,
                detail: format!("ratchet-plugin pointer valid ({trimmed})"),
            };
        }
    }
    let pinned = read_pinned_version(root);
    let Some(target) = find_repair_target(
        pinned.as_deref(),
        versions_dir,
        bin_cache_dir,
        active_plugin_dir,
    ) else {
        return DoctorCheck {
            name: String::from("repair-pins"),
            ok: false,
            detail: format!(
                "cannot repair {}: no matching cached plugin directory found",
                pointer.display()
            ),
        };
    };
    let written = fs::write(&pointer, format!("{}\n", target.display()));
    DoctorCheck {
        name: String::from("repair-pins"),
        ok: written.is_ok(),
        detail: match written {
            Ok(()) => format!("repaired {} -> {}", pointer.display(), target.display()),
            Err(err) => format!("failed writing {}: {err}", pointer.display()),
        },
    }
}

fn collect_pins_under(dir: &Path, protected: &mut BTreeSet<String>) {
    if let Some(pin) = read_pinned_version(dir) {
        protected.insert(pin);
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir()
            && let Some(pin) = read_pinned_version(&path)
        {
            protected.insert(pin);
        }
    }
}

pub(super) fn prune_unreferenced_pins(
    root: &Path,
    versions_dir: &Path,
    sibling_roots: &[PathBuf],
) -> DoctorCheck {
    let mut protected = BTreeSet::new();
    protected.insert(String::from(crate::VERSION));
    if let Some(pin) = read_pinned_version(root) {
        protected.insert(pin);
    }
    for dir in root
        .parent()
        .into_iter()
        .chain(sibling_roots.iter().map(PathBuf::as_path))
    {
        collect_pins_under(dir, &mut protected);
    }
    let protected_list: Vec<String> = protected.iter().cloned().collect();
    let Ok(entries) = fs::read_dir(versions_dir) else {
        return DoctorCheck {
            name: String::from("prune-pins"),
            ok: true,
            detail: format!(
                "versions dir {} absent; protected: [{}]",
                versions_dir.display(),
                protected_list.join(", ")
            ),
        };
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    let mut pruned = Vec::new();
    for path in paths {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_owned();
        if name.is_empty() || protected.contains(&name) {
            continue;
        }
        let removed = if path.is_dir() {
            fs::remove_dir_all(&path)
        } else {
            fs::remove_file(&path)
        };
        let _ = removed.map(|()| pruned.push(name));
    }
    DoctorCheck {
        name: String::from("prune-pins"),
        ok: true,
        detail: format!(
            "pruned: [{}]; protected: [{}]",
            pruned.join(", "),
            protected_list.join(", ")
        ),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctorCheck {
    pub name: String,
    pub ok: bool,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctorReport {
    pub ok: bool,
    pub checks: Vec<DoctorCheck>,
}

impl DoctorReport {
    #[must_use]
    pub fn to_json(&self) -> String {
        let items = self
            .checks
            .iter()
            .map(|c| {
                JsonValue::Object(vec![
                    (String::from("name"), JsonValue::Str(c.name.clone())),
                    (String::from("ok"), JsonValue::Bool(c.ok)),
                    (String::from("detail"), JsonValue::Str(c.detail.clone())),
                ])
            })
            .collect();
        JsonValue::Object(vec![
            (String::from("ok"), JsonValue::Bool(self.ok)),
            (String::from("checks"), JsonValue::Array(items)),
        ])
        .to_json()
    }

    #[must_use]
    pub fn format_text(&self) -> String {
        let mut out = String::new();
        for c in &self.checks {
            let tag = if c.ok { "OK" } else { "FAIL" };
            let _ = writeln!(out, "[{tag}] {}: {}", c.name, c.detail);
        }
        out
    }
}

#[must_use]
pub fn run_doctor_with_options(
    root: &Path,
    executor: &dyn CommandExecutor,
    opts: &DoctorOptions,
) -> DoctorReport {
    let mut checks = Vec::new();
    let git_out = executor.run_program("git", &["--version"], root);
    checks.push(DoctorCheck {
        name: String::from("git"),
        ok: git_out.exit_code == 0,
        detail: if git_out.exit_code == 0 {
            git_out.stdout.trim().to_owned()
        } else {
            String::from("git not found")
        },
    });
    let cfg_path = root.join(CONFIG_FILENAME);
    let (cfg_ok, cfg_detail, has_guards) = match RatchetConfig::load(&cfg_path) {
        Ok(c) => (
            true,
            format!(
                "schema v{} ({} gates)",
                c.project.schema_version,
                c.gates.len()
            ),
            !c.guards.is_empty(),
        ),
        Err(err) => (false, err.to_string(), false),
    };
    checks.push(DoctorCheck {
        name: String::from("ratchet.toml"),
        ok: cfg_ok,
        detail: cfg_detail,
    });
    let manifest_exists = root.join("guards/manifest.toml").is_file();
    checks.push(DoctorCheck {
        name: String::from("guards"),
        ok: has_guards || manifest_exists,
        detail: if has_guards {
            String::from("configured in ratchet.toml")
        } else if manifest_exists {
            String::from("configured in legacy guards/manifest.toml")
        } else {
            String::from("no guard rules found")
        },
    });
    checks.push(DoctorCheck {
        name: String::from("binary"),
        ok: true,
        detail: format!("ratchet {} ({})", crate::VERSION, crate::TARGET),
    });

    let versions_dir = opts
        .versions_dir
        .clone()
        .unwrap_or_else(crate::fleet::default_versions_dir);
    let bin_cache_dir = opts
        .bin_cache_dir
        .clone()
        .unwrap_or_else(default_bin_cache_dir);
    checks.push(check_pin_cache(root, &versions_dir, &bin_cache_dir));
    checks.push(check_stale_locks(root, opts.repair_locks));

    if opts.repair_pins {
        let active = std::env::var("RATCHET_PLUGIN_ROOT")
            .or_else(|_| std::env::var("CLAUDE_PLUGIN_ROOT"))
            .ok()
            .map(PathBuf::from);
        checks.push(repair_plugin_pin(
            root,
            &versions_dir,
            &bin_cache_dir,
            active.as_deref(),
        ));
    }
    if opts.prune_pins {
        checks.push(prune_unreferenced_pins(
            root,
            &versions_dir,
            &opts.sibling_roots,
        ));
    }

    let ok = checks.iter().all(|c| c.ok);
    DoctorReport { ok, checks }
}

#[must_use]
pub fn run_doctor(root: &Path, executor: &dyn CommandExecutor) -> DoctorReport {
    run_doctor_with_options(root, executor, &DoctorOptions::default())
}

fn count_owed_items(root: &Path) -> usize {
    let owed_path = root.join("quality/owed.toml");
    let Ok(text) = fs::read_to_string(&owed_path) else {
        return 0;
    };
    let Ok(parsed) = parse_toml(&text) else {
        return 0;
    };
    parsed
        .get("owed")
        .and_then(TomlValue::as_array)
        .map_or(0, <[TomlValue]>::len)
}

fn flatten_json_numbers(prefix: &str, val: &JsonValue, out: &mut BTreeMap<String, f64>) {
    if let Some(n) = val.as_f64()
        && n.is_finite()
        && !prefix.is_empty()
    {
        out.insert(prefix.to_owned(), n);
    } else if let JsonValue::Object(entries) = val {
        for (k, v) in entries {
            let next = if prefix.is_empty() {
                k.clone()
            } else {
                format!("{prefix}.{k}")
            };
            flatten_json_numbers(&next, v, out);
        }
    }
}

fn load_measured_coverage(root: &Path) -> BTreeMap<String, f64> {
    let mut measured = BTreeMap::new();
    for rel in [
        ".ratchet/coverage-actual.json",
        ".ratchet/status-metrics.json",
    ] {
        if let Ok(text) = fs::read_to_string(root.join(rel))
            && let Ok(val) = parse_json(&text)
        {
            flatten_json_numbers("", &val, &mut measured);
            if !measured.is_empty() {
                return measured;
            }
        }
    }
    for rel in [".ratchet/telemetry.jsonl", ".ratchet/timing.jsonl"] {
        let Ok(text) = fs::read_to_string(root.join(rel)) else {
            continue;
        };
        for line in text.lines().rev() {
            if let Ok(val) = parse_json(line.trim())
                && (val.get("coverage").is_some()
                    || val.get("coverage_pct").is_some()
                    || val.get("kind").and_then(JsonValue::as_str) == Some("coverage"))
            {
                flatten_json_numbers("", &val, &mut measured);
                if !measured.is_empty() {
                    return measured;
                }
            }
        }
    }
    measured
}

fn lookup_measured_coverage(
    measured: &BTreeMap<String, f64>,
    candidates: &[String],
) -> Option<f64> {
    candidates.iter().find_map(|k| measured.get(k).copied())
}

fn collect_coverage_headroom_warnings(root: &Path) -> Vec<String> {
    let Ok(text) = fs::read_to_string(root.join("quality/thresholds.toml")) else {
        return Vec::new();
    };
    let Ok(parsed) = parse_toml(&text) else {
        return Vec::new();
    };
    let mut targets: Vec<(String, Vec<String>, f64)> = Vec::new();
    for group in crate::quality_ops::load_coverage_groups(&parsed) {
        let leaf = group.key.rsplit('.').next().unwrap_or(&group.key);
        for (metric, threshold) in [("line", group.line), ("branch", group.branch)] {
            if let Some(t) = threshold {
                let mut keys = vec![
                    format!("{}.{metric}", group.key),
                    format!("coverage.{}.{metric}", group.key),
                    format!("{leaf}.{metric}"),
                    format!("coverage.{leaf}.{metric}"),
                ];
                if metric == "line" {
                    keys.push(group.key.clone());
                    keys.push(format!("coverage.{leaf}"));
                    keys.push(leaf.to_owned());
                    keys.push(String::from("coverage_pct"));
                    keys.push(String::from("coverage"));
                }
                targets.push((format!("{}.{metric}", group.key), keys, t));
            }
        }
    }
    if let Some(cov) = parsed.get("coverage").and_then(TomlValue::as_table) {
        for (k, v) in cov {
            if let Some(t) = v.as_f64() {
                targets.push((
                    format!("coverage.{k}"),
                    vec![
                        format!("coverage.{k}"),
                        k.clone(),
                        String::from("coverage_pct"),
                        String::from("coverage"),
                    ],
                    t,
                ));
            }
        }
    }
    if targets.is_empty() {
        return Vec::new();
    }
    let measured = load_measured_coverage(root);
    if measured.is_empty() {
        return Vec::new();
    }
    let mut warnings = Vec::new();
    for (label, candidates, threshold) in targets {
        if let Some(actual) = lookup_measured_coverage(&measured, &candidates)
            && actual - threshold >= 0.5
        {
            warnings.push(format!(
                "coverage headroom: {label} measured {actual:.1}% exceeds threshold {threshold:.1}% by +{:.1}%",
                actual - threshold
            ));
        }
    }
    warnings
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusReport {
    pub project: String,
    pub schema_version: u32,
    pub branch: String,
    pub tier0_gates: usize,
    pub tier1_gates: usize,
    pub tier2_gates: usize,
    pub off_ci_gates: usize,
    pub guards: usize,
    pub owed: usize,
    pub warnings: Vec<String>,
}

impl StatusReport {
    #[must_use]
    pub fn to_json(&self) -> String {
        let warnings = self.warnings.iter().cloned().map(JsonValue::Str).collect();
        JsonValue::Object(vec![
            (
                String::from("project"),
                JsonValue::Str(self.project.clone()),
            ),
            (
                String::from("schema_version"),
                JsonValue::U64(u64::from(self.schema_version)),
            ),
            (String::from("branch"), JsonValue::Str(self.branch.clone())),
            (
                String::from("tier0_gates"),
                JsonValue::U64(self.tier0_gates as u64),
            ),
            (
                String::from("tier1_gates"),
                JsonValue::U64(self.tier1_gates as u64),
            ),
            (
                String::from("tier2_gates"),
                JsonValue::U64(self.tier2_gates as u64),
            ),
            (
                String::from("off_ci_gates"),
                JsonValue::U64(self.off_ci_gates as u64),
            ),
            (String::from("guards"), JsonValue::U64(self.guards as u64)),
            (String::from("owed"), JsonValue::U64(self.owed as u64)),
            (String::from("warnings"), JsonValue::Array(warnings)),
        ])
        .to_json()
    }

    #[must_use]
    pub fn format_text(&self) -> String {
        let mut out = format!(
            "project: {} (schema v{})\nbranch: {}\ngates: tier0={} tier1={} tier2={} off-ci={}\nguards: {}\nowed: {}\n",
            self.project,
            self.schema_version,
            self.branch,
            self.tier0_gates,
            self.tier1_gates,
            self.tier2_gates,
            self.off_ci_gates,
            self.guards,
            self.owed,
        );
        for warning in &self.warnings {
            let _ = writeln!(out, "warning: {warning}");
        }
        out
    }
}

#[allow(clippy::missing_errors_doc)]
pub fn run_status(root: &Path) -> Result<StatusReport, String> {
    let branch = git_dirs(root)
        .and_then(|d| read_head(&d.git_dir))
        .and_then(|h| h.branch().map(str::to_owned))
        .unwrap_or_else(|| String::from("detached"));
    let owed = count_owed_items(root);
    let warnings = collect_coverage_headroom_warnings(root);
    let config_path = root.join(CONFIG_FILENAME);
    if config_path.is_file() {
        let cfg = RatchetConfig::load(&config_path).map_err(|e| e.to_string())?;
        let count_tier = |t: &str| cfg.gates.iter().filter(|g| g.tier == t).count();
        return Ok(StatusReport {
            project: cfg.project.name,
            schema_version: cfg.project.schema_version,
            branch,
            tier0_gates: count_tier("0"),
            tier1_gates: count_tier("1"),
            tier2_gates: count_tier("2"),
            off_ci_gates: count_tier("off-ci"),
            guards: cfg.guards.len(),
            owed,
            warnings,
        });
    }
    let binding_path = root.join(BINDING_REL);
    let manifest_path = root.join("guards/manifest.toml");
    if !binding_path.is_file() && !manifest_path.is_file() && git_dirs(root).is_none() {
        return Err(format!(
            "no {CONFIG_FILENAME} or {BINDING_REL} found in {}",
            root.display()
        ));
    }
    let binding_text = fs::read_to_string(&binding_path).unwrap_or_default();
    let gate_rows = parse_binding_gate_rows(&binding_text);
    let count_tier = |t: &str| gate_rows.iter().filter(|g| g.tier == t).count();
    let guards = fs::read_to_string(&manifest_path)
        .ok()
        .and_then(|t| parse_toml(&t).ok())
        .and_then(|tbl| {
            tbl.get("group")
                .and_then(TomlValue::as_array)
                .map(<[TomlValue]>::len)
        })
        .unwrap_or(0);
    let project = root
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("repo")
        .to_owned();
    Ok(StatusReport {
        project,
        schema_version: 0,
        branch,
        tier0_gates: count_tier("0"),
        tier1_gates: count_tier("1"),
        tier2_gates: count_tier("2"),
        off_ci_gates: count_tier("off-ci"),
        guards,
        owed,
        warnings,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisputeRecord {
    pub slug: String,
    pub path: String,
    pub status: String,
    pub title: String,
}

#[must_use]
pub fn list_disputes(root: &Path) -> Vec<DisputeRecord> {
    let dir = root.join("docs/disputes");
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "md"))
        .collect();
    paths.sort();
    let mut out = Vec::new();
    for path in paths {
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let slug = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_owned();
        let title = text
            .lines()
            .find_map(|l| l.trim().strip_prefix("# ").map(str::to_owned))
            .unwrap_or_else(|| slug.clone());
        let status = text
            .lines()
            .find_map(|l| {
                l.trim()
                    .strip_prefix("- Status:")
                    .map(|v| v.trim().to_ascii_lowercase())
            })
            .unwrap_or_else(|| String::from("open"));
        let rel = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .into_owned();
        out.push(DisputeRecord {
            slug,
            path: rel,
            status,
            title,
        });
    }
    out
}

#[allow(clippy::missing_errors_doc)]
pub fn create_dispute(root: &Path, slug: &str, reason: &str) -> Result<PathBuf, String> {
    let clean_slug: String = slug
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    if clean_slug.trim_matches('-').is_empty() {
        return Err(String::from(
            "dispute slug must contain alphanumeric characters",
        ));
    }
    let dir = root.join("docs/disputes");
    fs::create_dir_all(&dir).map_err(io_err)?;
    let next_num = list_disputes(root).len() + 1;
    let file_path = dir.join(format!("{next_num:04}-{clean_slug}.md"));
    let body = format!(
        "# Dispute: {clean_slug}\n\n- Status: open\n- Raised by: agent\n\n## Reason\n\n{reason}\n\n## Resolution\n\nPending owner decision.\n"
    );
    fs::write(&file_path, body).map_err(io_err)?;
    Ok(file_path)
}
