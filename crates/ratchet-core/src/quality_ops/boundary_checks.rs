use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::config::glob_matches;
use crate::json::{JsonValue, parse_json};
use crate::toml::{TomlValue, parse_toml};
use crate::workspace::normalize_rel_path;

use super::THRESHOLDS_REL;
use super::hazards::check_symbol_anchor;
use super::lexer::{SourceLang, TokKind, Token, lex_source};

pub const DEFAULT_PURITY_TARGET: &str = "wasm32-unknown-unknown";
pub const DEFAULT_KERNEL_ANCHORS_REL: &str = "quality/kernel-anchors.toml";
pub const DEFAULT_ORACLES_REL: &str = "quality/oracles.toml";
pub const DEFAULT_GUARDS_MANIFEST_REL: &str = "guards/manifest.toml";

const PYTHON_STDLIB: &[&str] = &[
    "__future__",
    "_abc",
    "_ast",
    "_bisect",
    "_blake2",
    "_collections",
    "_collections_abc",
    "_compat_pickle",
    "_compression",
    "_contextvars",
    "_csv",
    "_ctypes",
    "_datetime",
    "_decimal",
    "_elementtree",
    "_functools",
    "_hashlib",
    "_heapq",
    "_io",
    "_json",
    "_locale",
    "_lzma",
    "_markupbase",
    "_md5",
    "_opcode",
    "_operator",
    "_pickle",
    "_posixsubprocess",
    "_py_abc",
    "_pydatetime",
    "_pydecimal",
    "_pyio",
    "_pylong",
    "_queue",
    "_random",
    "_sha1",
    "_sha2",
    "_sha256",
    "_sha3",
    "_sha512",
    "_signal",
    "_sitebuiltins",
    "_socket",
    "_sqlite3",
    "_sre",
    "_ssl",
    "_stat",
    "_statistics",
    "_string",
    "_strptime",
    "_struct",
    "_symtable",
    "_sysconfig",
    "_thread",
    "_threading_local",
    "_tkinter",
    "_tokenize",
    "_tracemalloc",
    "_typing",
    "_uuid",
    "_warnings",
    "_weakref",
    "_weakrefset",
    "_zoneinfo",
    "abc",
    "aifc",
    "antigravity",
    "argparse",
    "array",
    "ast",
    "asynchat",
    "asyncio",
    "asyncore",
    "atexit",
    "audioop",
    "base64",
    "bdb",
    "binascii",
    "bisect",
    "builtins",
    "bz2",
    "cProfile",
    "calendar",
    "cgi",
    "cgitb",
    "chunk",
    "cmath",
    "cmd",
    "code",
    "codecs",
    "codeop",
    "collections",
    "colorsys",
    "compileall",
    "concurrent",
    "configparser",
    "contextlib",
    "contextvars",
    "copy",
    "copyreg",
    "crypt",
    "csv",
    "ctypes",
    "curses",
    "dataclasses",
    "datetime",
    "dbm",
    "decimal",
    "difflib",
    "dis",
    "distutils",
    "doctest",
    "email",
    "encodings",
    "ensurepip",
    "enum",
    "errno",
    "faulthandler",
    "fcntl",
    "filecmp",
    "fileinput",
    "fnmatch",
    "fractions",
    "ftplib",
    "functools",
    "gc",
    "genericpath",
    "getopt",
    "getpass",
    "gettext",
    "glob",
    "graphlib",
    "grp",
    "gzip",
    "hashlib",
    "heapq",
    "hmac",
    "html",
    "http",
    "idlelib",
    "imaplib",
    "imghdr",
    "inspect",
    "io",
    "ipaddress",
    "itertools",
    "json",
    "keyword",
    "lib2to3",
    "linecache",
    "locale",
    "logging",
    "lzma",
    "mailbox",
    "mailcap",
    "marshal",
    "math",
    "mimetypes",
    "mmap",
    "modulefinder",
    "msilib",
    "msvcrt",
    "multiprocessing",
    "netrc",
    "nis",
    "nntplib",
    "nt",
    "ntpath",
    "nturl2path",
    "numbers",
    "opcode",
    "operator",
    "optparse",
    "os",
    "ossaudiodev",
    "pathlib",
    "pdb",
    "pickle",
    "pickletools",
    "pipes",
    "pkgutil",
    "platform",
    "plistlib",
    "poplib",
    "posix",
    "posixpath",
    "pprint",
    "profile",
    "pstats",
    "pty",
    "pwd",
    "py_compile",
    "pyclbr",
    "pydoc",
    "pydoc_data",
    "pyexpat",
    "queue",
    "quopri",
    "random",
    "re",
    "readline",
    "reprlib",
    "resource",
    "rlcompleter",
    "runpy",
    "sched",
    "secrets",
    "select",
    "selectors",
    "shelve",
    "shlex",
    "shutil",
    "signal",
    "site",
    "smtpd",
    "smtplib",
    "sndhdr",
    "socket",
    "socketserver",
    "spwd",
    "sqlite3",
    "sre_compile",
    "sre_constants",
    "sre_parse",
    "ssl",
    "stat",
    "statistics",
    "string",
    "stringprep",
    "struct",
    "subprocess",
    "sunau",
    "symtable",
    "sys",
    "sysconfig",
    "syslog",
    "tabnanny",
    "tarfile",
    "telnetlib",
    "tempfile",
    "termios",
    "textwrap",
    "this",
    "threading",
    "time",
    "timeit",
    "tkinter",
    "token",
    "tokenize",
    "tomllib",
    "trace",
    "traceback",
    "tracemalloc",
    "tty",
    "turtle",
    "turtledemo",
    "types",
    "typing",
    "unicodedata",
    "unittest",
    "urllib",
    "uu",
    "uuid",
    "venv",
    "warnings",
    "wave",
    "weakref",
    "webbrowser",
    "winreg",
    "winsound",
    "wsgiref",
    "xdrlib",
    "xml",
    "xmlrpc",
    "zipapp",
    "zipfile",
    "zipimport",
    "zlib",
    "zoneinfo",
];

fn read_quality_section(root: &Path, section: &str) -> Option<BTreeMap<String, TomlValue>> {
    for rel in ["ratchet.toml", THRESHOLDS_REL] {
        if let Ok(raw) = fs::read_to_string(root.join(rel))
            && let Ok(parsed) = parse_toml(&raw)
            && let Some(tbl) = parsed
                .get("quality")
                .and_then(TomlValue::as_table)
                .and_then(|q| q.get(section))
                .and_then(TomlValue::as_table)
        {
            return Some(tbl.clone());
        }
    }
    None
}

#[derive(Debug, Clone)]
pub struct RustPurityOptions {
    pub crates: Vec<String>,
    pub target: String,
    pub cargo_bin: Option<String>,
}

impl Default for RustPurityOptions {
    fn default() -> Self {
        Self {
            crates: Vec::new(),
            target: String::from(DEFAULT_PURITY_TARGET),
            cargo_bin: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RustPurityReport {
    pub ok: bool,
    pub target: String,
    pub crates: Vec<String>,
    pub diagnostics: Vec<String>,
}

impl RustPurityReport {
    #[must_use]
    pub fn format_text(&self) -> String {
        if self.ok {
            return format!(
                "rust-purity: green ({} crate(s) clean for target {})\n",
                self.crates.len(),
                self.target
            );
        }
        let mut out = String::new();
        for d in &self.diagnostics {
            let _ = writeln!(out, "rust-purity: red: {d}");
        }
        out
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        JsonValue::Object(vec![
            (String::from("ok"), JsonValue::Bool(self.ok)),
            (String::from("target"), JsonValue::Str(self.target.clone())),
            (
                String::from("crates"),
                JsonValue::Array(self.crates.iter().cloned().map(JsonValue::Str).collect()),
            ),
            (
                String::from("diagnostics"),
                JsonValue::Array(
                    self.diagnostics
                        .iter()
                        .cloned()
                        .map(JsonValue::Str)
                        .collect(),
                ),
            ),
        ])
        .to_json()
    }
}

fn extract_rustc_diagnostics(stderr: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut pending_err: Option<String> = None;
    for line in stderr.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("error") && trimmed.contains(':') {
            pending_err = Some(trimmed.to_owned());
        } else if let Some(loc) = trimmed.strip_prefix("--> ") {
            let msg = pending_err
                .take()
                .unwrap_or_else(|| String::from("compile error"));
            out.push(format!("{loc}: {msg}"));
        }
    }
    if out.is_empty()
        && let Some(err) = pending_err
    {
        out.push(err);
    }
    if out.is_empty() {
        let summary: String = stderr
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .take(5)
            .collect::<Vec<_>>()
            .join(" | ");
        if !summary.is_empty() {
            out.push(summary);
        }
    }
    out
}

#[must_use]
pub fn evaluate_rust_purity(root: &Path, opts: &RustPurityOptions) -> RustPurityReport {
    let mut crates = opts.crates.clone();
    if crates.is_empty()
        && let Some(tbl) = read_quality_section(root, "rust_purity")
        && let Some(list) = tbl.get("crates").and_then(TomlValue::as_string_list)
    {
        crates = list;
    }
    if crates.is_empty() {
        return RustPurityReport {
            ok: false,
            target: opts.target.clone(),
            crates,
            diagnostics: vec![String::from(
                "no pure crates specified (pass --crate <name> or configure [quality.rust_purity].crates)",
            )],
        };
    }

    let cargo_bin = opts.cargo_bin.as_deref().unwrap_or("cargo");
    let mut cmd = Command::new(cargo_bin);
    cmd.current_dir(root)
        .arg("check")
        .arg("--target")
        .arg(&opts.target);
    cmd.args(root.join("Cargo.lock").is_file().then_some("--locked"));
    for krate in &crates {
        cmd.arg("-p").arg(krate);
    }
    let output = match cmd.output() {
        Ok(o) => o,
        Err(err) => {
            return RustPurityReport {
                ok: false,
                target: opts.target.clone(),
                crates,
                diagnostics: vec![format!("failed to invoke '{cargo_bin}': {err}")],
            };
        }
    };
    if output.status.success() {
        return RustPurityReport {
            ok: true,
            target: opts.target.clone(),
            crates,
            diagnostics: Vec::new(),
        };
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let mut diags = extract_rustc_diagnostics(&stderr);
    if diags.is_empty() {
        diags.push(format!(
            "cargo check --target {} exited with status {:?}",
            opts.target,
            output.status.code()
        ));
    }
    RustPurityReport {
        ok: false,
        target: opts.target.clone(),
        crates,
        diagnostics: diags,
    }
}

#[derive(Debug, Clone, Default)]
pub struct CrateDisjointOptions {
    pub monitor_crates: Vec<String>,
    pub monitored_crates: Vec<String>,
    pub allow_shared: Vec<String>,
    pub metadata_file: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrateDisjointViolation {
    pub file: String,
    pub line: u32,
    pub monitor: String,
    pub monitored: String,
    pub shared_dep: String,
}

#[derive(Debug, Clone)]
pub struct CrateDisjointReport {
    pub ok: bool,
    pub monitor_crates: Vec<String>,
    pub monitored_crates: Vec<String>,
    pub violations: Vec<CrateDisjointViolation>,
    pub error: Option<String>,
}

impl CrateDisjointReport {
    #[must_use]
    pub fn format_text(&self) -> String {
        if let Some(err) = &self.error {
            return format!("crate-disjoint: red: {err}\n");
        }
        if self.ok {
            return format!(
                "crate-disjoint: green ({} monitor crate(s) disjoint from {} monitored crate(s))\n",
                self.monitor_crates.len(),
                self.monitored_crates.len()
            );
        }
        let mut out = String::new();
        for v in &self.violations {
            let _ = writeln!(
                out,
                "crate-disjoint: red: {}:{}: monitor crate '{}' shares dependency '{}' with monitored crate '{}'",
                v.file, v.line, v.monitor, v.shared_dep, v.monitored
            );
        }
        out
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        let viols: Vec<JsonValue> = self
            .violations
            .iter()
            .map(|v| {
                JsonValue::Object(vec![
                    (String::from("file"), JsonValue::Str(v.file.clone())),
                    (String::from("line"), JsonValue::U64(u64::from(v.line))),
                    (String::from("monitor"), JsonValue::Str(v.monitor.clone())),
                    (
                        String::from("monitored"),
                        JsonValue::Str(v.monitored.clone()),
                    ),
                    (
                        String::from("shared_dep"),
                        JsonValue::Str(v.shared_dep.clone()),
                    ),
                ])
            })
            .collect();
        JsonValue::Object(vec![
            (String::from("ok"), JsonValue::Bool(self.ok)),
            (
                String::from("monitor_crates"),
                JsonValue::Array(
                    self.monitor_crates
                        .iter()
                        .cloned()
                        .map(JsonValue::Str)
                        .collect(),
                ),
            ),
            (
                String::from("monitored_crates"),
                JsonValue::Array(
                    self.monitored_crates
                        .iter()
                        .cloned()
                        .map(JsonValue::Str)
                        .collect(),
                ),
            ),
            (
                String::from("error"),
                self.error
                    .as_ref()
                    .map_or(JsonValue::Null, |e| JsonValue::Str(e.clone())),
            ),
            (String::from("violations"), JsonValue::Array(viols)),
        ])
        .to_json()
    }
}

fn find_dep_line(manifest_abs: &Path, dep_name: &str) -> u32 {
    let text = fs::read_to_string(manifest_abs).unwrap_or_default();
    let underscore = dep_name.replace('-', "_");
    for (idx, line) in text.lines().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.starts_with(dep_name) || trimmed.starts_with(&underscore) {
            return u32::try_from(idx + 1).unwrap_or(1);
        }
    }
    1
}

fn rel_manifest_path(root: &Path, manifest_path: &str) -> String {
    let abs = Path::new(manifest_path);
    abs.strip_prefix(root).map_or_else(
        |_| manifest_path.to_owned(),
        |r| normalize_rel_path(&r.to_string_lossy()),
    )
}

fn dep_is_non_dev(dep_obj: &JsonValue) -> bool {
    let Some(kinds) = dep_obj.get("dep_kinds").and_then(JsonValue::as_array) else {
        return true;
    };
    if kinds.is_empty() {
        return true;
    }
    kinds
        .iter()
        .any(|k| k.get("kind").and_then(JsonValue::as_str) != Some("dev"))
}

fn transitive_dep_names(
    start_id: &str,
    adj: &BTreeMap<String, Vec<String>>,
    id_to_name: &BTreeMap<String, String>,
) -> BTreeSet<String> {
    let mut visited = BTreeSet::new();
    let mut queue = VecDeque::new();
    visited.insert(start_id.to_owned());
    queue.push_back(start_id.to_owned());
    let mut names = BTreeSet::new();
    while let Some(cur) = queue.pop_front() {
        for child in adj.get(&cur).into_iter().flatten() {
            if visited.insert(child.clone()) {
                names.extend(id_to_name.get(child).cloned());
                queue.push_back(child.clone());
            }
        }
    }
    names
}

fn load_cargo_metadata_json(root: &Path, metadata_file: Option<&Path>) -> Result<String, String> {
    if let Some(path) = metadata_file {
        let abs = if path.is_absolute() {
            path.to_path_buf()
        } else {
            root.join(path)
        };
        return fs::read_to_string(&abs)
            .map_err(|e| format!("cannot read metadata file {}: {e}", abs.display()));
    }
    let mut cmd = Command::new("cargo");
    cmd.current_dir(root)
        .args(["metadata", "--format-version", "1"]);
    match cmd.output() {
        Ok(output) if output.status.success() => {
            Ok(String::from_utf8_lossy(&output.stdout).into_owned())
        }
        other => {
            let err = other
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stderr).trim().to_owned())
                .unwrap_or_default();
            Err(format!("cargo metadata failed: {err}"))
        }
    }
}

#[must_use]
pub fn evaluate_crate_disjoint(root: &Path, opts: &CrateDisjointOptions) -> CrateDisjointReport {
    let mut monitors = opts.monitor_crates.clone();
    let mut monitored = opts.monitored_crates.clone();
    let mut allow_shared: BTreeSet<String> = opts.allow_shared.iter().cloned().collect();
    if let Some(tbl) = read_quality_section(root, "crate_disjoint") {
        if monitors.is_empty()
            && let Some(list) = tbl.get("monitor").and_then(TomlValue::as_string_list)
        {
            monitors = list;
        }
        if monitored.is_empty()
            && let Some(list) = tbl.get("monitored").and_then(TomlValue::as_string_list)
        {
            monitored = list;
        }
        allow_shared.extend(
            tbl.get("allow_shared")
                .and_then(TomlValue::as_string_list)
                .into_iter()
                .flatten(),
        );
    }
    if monitors.is_empty() || monitored.is_empty() {
        return CrateDisjointReport {
            ok: false,
            monitor_crates: monitors,
            monitored_crates: monitored,
            violations: Vec::new(),
            error: Some(String::from(
                "specify at least one --monitor and one --monitored crate (or configure [quality.crate_disjoint])",
            )),
        };
    }

    let raw_meta = match load_cargo_metadata_json(root, opts.metadata_file.as_deref()) {
        Ok(s) => s,
        Err(e) => {
            return CrateDisjointReport {
                ok: false,
                monitor_crates: monitors,
                monitored_crates: monitored,
                violations: Vec::new(),
                error: Some(e),
            };
        }
    };
    let Ok(doc) = parse_json(&raw_meta) else {
        return CrateDisjointReport {
            ok: false,
            monitor_crates: monitors,
            monitored_crates: monitored,
            violations: Vec::new(),
            error: Some(String::from("failed to parse cargo metadata JSON")),
        };
    };

    let mut id_to_name: BTreeMap<String, String> = BTreeMap::new();
    let mut name_to_id: BTreeMap<String, String> = BTreeMap::new();
    let mut id_to_manifest: BTreeMap<String, String> = BTreeMap::new();
    for (id, name, mp) in doc
        .get("packages")
        .and_then(JsonValue::as_array)
        .into_iter()
        .flatten()
        .filter_map(|pkg| {
            Some((
                pkg.get("id").and_then(JsonValue::as_str)?,
                pkg.get("name").and_then(JsonValue::as_str)?,
                pkg.get("manifest_path").and_then(JsonValue::as_str),
            ))
        })
    {
        id_to_name.insert(id.to_owned(), name.to_owned());
        name_to_id.insert(name.to_owned(), id.to_owned());
        if let Some(mp) = mp {
            id_to_manifest.insert(id.to_owned(), mp.to_owned());
        }
    }

    let mut adj: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (id, node) in doc
        .get("resolve")
        .and_then(|r| r.get("nodes"))
        .and_then(JsonValue::as_array)
        .into_iter()
        .flatten()
        .filter_map(|n| Some((n.get("id").and_then(JsonValue::as_str)?, n)))
    {
        let mut deps = Vec::new();
        if let Some(dep_objs) = node.get("deps").and_then(JsonValue::as_array) {
            deps.extend(
                dep_objs
                    .iter()
                    .filter(|d| dep_is_non_dev(d))
                    .filter_map(|d| d.get("pkg").and_then(JsonValue::as_str))
                    .map(str::to_owned),
            );
        } else {
            deps.extend(
                node.get("dependencies")
                    .and_then(JsonValue::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(JsonValue::as_str)
                    .map(str::to_owned),
            );
        }
        adj.insert(id.to_owned(), deps);
    }

    let mut mon_ids = Vec::with_capacity(monitors.len());
    for mon in &monitors {
        let Some(id) = name_to_id.get(mon) else {
            let msg = format!("crate '{mon}' not found in cargo metadata");
            return CrateDisjointReport {
                ok: false,
                monitor_crates: monitors,
                monitored_crates: monitored,
                violations: Vec::new(),
                error: Some(msg),
            };
        };
        mon_ids.push((mon.clone(), id.clone()));
    }
    let mut target_ids = Vec::with_capacity(monitored.len());
    for target in &monitored {
        let Some(id) = name_to_id.get(target) else {
            let msg = format!("crate '{target}' not found in cargo metadata");
            return CrateDisjointReport {
                ok: false,
                monitor_crates: monitors,
                monitored_crates: monitored,
                violations: Vec::new(),
                error: Some(msg),
            };
        };
        target_ids.push((target.clone(), id.clone()));
    }

    let mut violations = Vec::new();
    for (mon, mon_id) in &mon_ids {
        let mon_deps = transitive_dep_names(mon_id, &adj, &id_to_name);
        let mon_manifest = id_to_manifest
            .get(mon_id)
            .map_or_else(|| String::from("Cargo.toml"), Clone::clone);
        let rel_file = rel_manifest_path(root, &mon_manifest);

        for (target, target_id) in &target_ids {
            let target_deps = transitive_dep_names(target_id, &adj, &id_to_name);
            let mut shared: BTreeSet<String> = mon_deps
                .intersection(&target_deps)
                .filter(|d| !allow_shared.contains(*d))
                .cloned()
                .collect();
            if mon_deps.contains(target) && !allow_shared.contains(target) {
                shared.insert(target.clone());
            }
            if target_deps.contains(mon) && !allow_shared.contains(mon) {
                shared.insert(mon.clone());
            }
            for dep in shared {
                let line = find_dep_line(Path::new(&mon_manifest), &dep);
                violations.push(CrateDisjointViolation {
                    file: rel_file.clone(),
                    line,
                    monitor: mon.clone(),
                    monitored: target.clone(),
                    shared_dep: dep,
                });
            }
        }
    }

    CrateDisjointReport {
        ok: violations.is_empty(),
        monitor_crates: monitors,
        monitored_crates: monitored,
        violations,
        error: None,
    }
}

#[derive(Debug, Clone, Default)]
pub struct KernelAnchorsOptions {
    pub manifest: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KernelAnchorViolation {
    pub file: String,
    pub line: u32,
    pub anchor: String,
    pub role: &'static str,
    pub detail: String,
}

#[derive(Debug, Clone)]
pub struct KernelAnchorsReport {
    pub ok: bool,
    pub manifest: String,
    pub checked: usize,
    pub violations: Vec<KernelAnchorViolation>,
}

impl KernelAnchorsReport {
    #[must_use]
    pub fn format_text(&self) -> String {
        if self.ok {
            return format!(
                "kernel-anchors: green ({} anchor(s) verified across Kernel, Reference, and Test in {})\n",
                self.checked, self.manifest
            );
        }
        let mut out = String::new();
        for v in &self.violations {
            let _ = writeln!(
                out,
                "kernel-anchors: red: {}:{}: {} [{}]: {}",
                v.file, v.line, v.anchor, v.role, v.detail
            );
        }
        out
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        let viols: Vec<JsonValue> = self
            .violations
            .iter()
            .map(|v| {
                JsonValue::Object(vec![
                    (String::from("file"), JsonValue::Str(v.file.clone())),
                    (String::from("line"), JsonValue::U64(u64::from(v.line))),
                    (String::from("anchor"), JsonValue::Str(v.anchor.clone())),
                    (String::from("role"), JsonValue::Str(String::from(v.role))),
                    (String::from("detail"), JsonValue::Str(v.detail.clone())),
                ])
            })
            .collect();
        JsonValue::Object(vec![
            (String::from("ok"), JsonValue::Bool(self.ok)),
            (
                String::from("manifest"),
                JsonValue::Str(self.manifest.clone()),
            ),
            (String::from("checked"), JsonValue::U64(self.checked as u64)),
            (String::from("violations"), JsonValue::Array(viols)),
        ])
        .to_json()
    }
}

fn find_anchor_line(raw: &str, name: &str) -> u32 {
    raw.lines()
        .enumerate()
        .find(|(_, line)| line.contains(name))
        .map_or(1, |(idx, _)| u32::try_from(idx + 1).unwrap_or(1))
}

#[must_use]
pub fn evaluate_kernel_anchors(root: &Path, opts: &KernelAnchorsOptions) -> KernelAnchorsReport {
    let manifest_rel = opts
        .manifest
        .clone()
        .unwrap_or_else(|| PathBuf::from(DEFAULT_KERNEL_ANCHORS_REL));
    let manifest_abs = if manifest_rel.is_absolute() {
        manifest_rel.clone()
    } else {
        root.join(&manifest_rel)
    };
    let manifest_display = manifest_rel.to_string_lossy().replace('\\', "/");
    let Ok(raw) = fs::read_to_string(&manifest_abs) else {
        return KernelAnchorsReport {
            ok: false,
            manifest: manifest_display.clone(),
            checked: 0,
            violations: vec![KernelAnchorViolation {
                file: manifest_display,
                line: 1,
                anchor: String::from("manifest"),
                role: "manifest",
                detail: String::from("missing kernel-anchors manifest"),
            }],
        };
    };
    let Ok(parsed) = parse_toml(&raw) else {
        return KernelAnchorsReport {
            ok: false,
            manifest: manifest_display.clone(),
            checked: 0,
            violations: vec![KernelAnchorViolation {
                file: manifest_display,
                line: 1,
                anchor: String::from("manifest"),
                role: "manifest",
                detail: String::from("invalid TOML in kernel-anchors manifest"),
            }],
        };
    };
    let entries = parsed
        .get("anchor")
        .and_then(TomlValue::as_array)
        .or_else(|| {
            parsed
                .get("quality")
                .and_then(TomlValue::as_table)
                .and_then(|q| q.get("kernel_anchors"))
                .and_then(TomlValue::as_array)
        });
    let Some(items) = entries.filter(|a| !a.is_empty()) else {
        return KernelAnchorsReport {
            ok: false,
            manifest: manifest_display.clone(),
            checked: 0,
            violations: vec![KernelAnchorViolation {
                file: manifest_display,
                line: 1,
                anchor: String::from("manifest"),
                role: "manifest",
                detail: String::from("no [[anchor]] entries declared"),
            }],
        };
    };

    let mut violations = Vec::new();
    let mut checked = 0usize;
    for (idx, item) in items.iter().enumerate() {
        let Some(tbl) = item.as_table() else {
            violations.push(KernelAnchorViolation {
                file: manifest_display.clone(),
                line: 1,
                anchor: format!("anchor[{idx}]"),
                role: "manifest",
                detail: String::from("entry must be a TOML table"),
            });
            continue;
        };
        checked += 1;
        let name = tbl
            .get("name")
            .and_then(TomlValue::as_str)
            .unwrap_or("unnamed")
            .to_owned();
        let line_no = find_anchor_line(&raw, &name);
        for role in ["kernel", "reference", "test"] {
            match tbl.get(role).and_then(TomlValue::as_str) {
                Some(spec) => {
                    if let Err(err) = check_symbol_anchor(root, spec, false) {
                        violations.push(KernelAnchorViolation {
                            file: manifest_display.clone(),
                            line: line_no,
                            anchor: name.clone(),
                            role,
                            detail: err,
                        });
                    }
                }
                None => {
                    violations.push(KernelAnchorViolation {
                        file: manifest_display.clone(),
                        line: line_no,
                        anchor: name.clone(),
                        role,
                        detail: format!("missing required '{role}' anchor field"),
                    });
                }
            }
        }
    }

    KernelAnchorsReport {
        ok: violations.is_empty(),
        manifest: manifest_display,
        checked,
        violations,
    }
}

#[derive(Debug, Clone)]
pub struct CleanRoomOracleOptions {
    pub scripts: Vec<PathBuf>,
    pub command: Vec<String>,
    pub guards_path: PathBuf,
    pub allow_imports: Vec<String>,
    pub static_only: bool,
}

impl Default for CleanRoomOracleOptions {
    fn default() -> Self {
        Self {
            scripts: Vec::new(),
            command: Vec::new(),
            guards_path: PathBuf::from(DEFAULT_GUARDS_MANIFEST_REL),
            allow_imports: Vec::new(),
            static_only: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanRoomFinding {
    pub file: String,
    pub line: u32,
    pub rule: &'static str,
    pub detail: String,
}

#[derive(Debug, Clone)]
pub struct CleanRoomOracleReport {
    pub ok: bool,
    pub scripts_checked: usize,
    pub command_ran: bool,
    pub findings: Vec<CleanRoomFinding>,
}

impl CleanRoomOracleReport {
    #[must_use]
    pub fn format_text(&self) -> String {
        if self.ok {
            return format!(
                "clean-room-oracle: green ({} script(s) stdlib-only and guard-protected, command_ran={})\n",
                self.scripts_checked, self.command_ran
            );
        }
        let mut out = String::new();
        for f in &self.findings {
            let _ = writeln!(
                out,
                "clean-room-oracle: red: {}:{}: [{}] {}",
                f.file, f.line, f.rule, f.detail
            );
        }
        out
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        let findings: Vec<JsonValue> = self
            .findings
            .iter()
            .map(|f| {
                JsonValue::Object(vec![
                    (String::from("file"), JsonValue::Str(f.file.clone())),
                    (String::from("line"), JsonValue::U64(u64::from(f.line))),
                    (String::from("rule"), JsonValue::Str(String::from(f.rule))),
                    (String::from("detail"), JsonValue::Str(f.detail.clone())),
                ])
            })
            .collect();
        JsonValue::Object(vec![
            (String::from("ok"), JsonValue::Bool(self.ok)),
            (
                String::from("scripts_checked"),
                JsonValue::U64(self.scripts_checked as u64),
            ),
            (
                String::from("command_ran"),
                JsonValue::Bool(self.command_ran),
            ),
            (String::from("findings"), JsonValue::Array(findings)),
        ])
        .to_json()
    }
}

fn load_guard_globs(root: &Path, guards_path: &Path) -> Vec<String> {
    let mut globs = Vec::new();
    let abs = if guards_path.is_absolute() {
        guards_path.to_path_buf()
    } else {
        root.join(guards_path)
    };
    if let Ok(raw) = fs::read_to_string(&abs)
        && let Ok(parsed) = parse_toml(&raw)
        && let Some(groups) = parsed.get("group").and_then(TomlValue::as_array)
    {
        for group in groups {
            globs.extend(
                group
                    .as_table()
                    .and_then(|t| t.get("paths"))
                    .and_then(TomlValue::as_string_list)
                    .into_iter()
                    .flatten(),
            );
        }
    }
    if let Ok(raw) = fs::read_to_string(root.join("ratchet.toml"))
        && let Ok(parsed) = parse_toml(&raw)
        && let Some(guards) = parsed.get("guard").and_then(TomlValue::as_array)
    {
        for guard in guards {
            globs.extend(
                guard
                    .as_table()
                    .and_then(|t| t.get("paths"))
                    .and_then(TomlValue::as_string_list)
                    .into_iter()
                    .flatten(),
            );
        }
    }
    globs
}

fn is_py_dot(tok: &Token<'_>) -> bool {
    tok.kind == TokKind::Op && matches!(tok.text, "." | ".." | "...")
}

fn is_forbidden_dynamic_primitive(tokens: &[Token<'_>], idx: usize) -> bool {
    let text = tokens[idx].text;
    if matches!(text, "__import__" | "importlib") {
        return true;
    }
    if matches!(text, "exec" | "eval" | "compile") {
        let preceded_by_dot =
            idx > 0 && tokens[idx - 1].kind == TokKind::Op && tokens[idx - 1].text == ".";
        if !preceded_by_dot {
            return true;
        }
        return idx >= 2
            && tokens[idx - 2].kind == TokKind::Ident
            && tokens[idx - 2].text == "builtins";
    }
    false
}

struct PyOracleScan {
    imports: Vec<(u32, String)>,
    escapes: Vec<(u32, String)>,
}

fn same_py_logical_line(src: &str, prev: &Token<'_>, next: &Token<'_>) -> bool {
    src.get(prev.start + prev.text.len()..next.start)
        .is_some_and(|gap| {
            let bytes = gap.as_bytes();
            let mut k = 0usize;
            while k < bytes.len() {
                if bytes[k] == b'\\' && bytes.get(k + 1) == Some(&b'\n') {
                    k += 2;
                } else if matches!(bytes[k], b' ' | b'\t' | b'\x0c') {
                    k += 1;
                } else {
                    return false;
                }
            }
            true
        })
}

fn starts_py_stmt(src: &str, tokens: &[Token<'_>], i: usize) -> bool {
    i == 0
        || matches!(
            tokens[i - 1].kind,
            TokKind::Semi | TokKind::Colon | TokKind::OpenBrace | TokKind::CloseBrace
        )
        || !same_py_logical_line(src, &tokens[i - 1], &tokens[i])
}

fn scan_python_oracle_source(src: &str) -> PyOracleScan {
    let normalized = src.replace("\r\n", "\n").replace('\r', "\n");
    let src = normalized.as_str();
    let tokens = lex_source(SourceLang::Python, src);
    let mut imports = Vec::new();
    let mut escapes = Vec::new();
    let mut i = 0usize;
    while i < tokens.len() {
        if tokens[i].kind == TokKind::Ident
            && tokens[i].text == "from"
            && starts_py_stmt(src, &tokens, i)
        {
            let line = tokens[i].line;
            let mut j = i + 1;
            let mut dots = String::new();
            while j < tokens.len()
                && same_py_logical_line(src, &tokens[j - 1], &tokens[j])
                && is_py_dot(&tokens[j])
            {
                dots.push_str(tokens[j].text);
                j += 1;
            }
            let mut first_mod = None;
            if j < tokens.len()
                && same_py_logical_line(src, &tokens[j - 1], &tokens[j])
                && tokens[j].kind == TokKind::Ident
                && tokens[j].text != "import"
            {
                first_mod = Some(tokens[j].text);
                j += 1;
                while j + 1 < tokens.len()
                    && same_py_logical_line(src, &tokens[j - 1], &tokens[j])
                    && tokens[j].kind == TokKind::Op
                    && tokens[j].text == "."
                    && same_py_logical_line(src, &tokens[j], &tokens[j + 1])
                    && tokens[j + 1].kind == TokKind::Ident
                {
                    j += 2;
                }
            }
            if tokens.get(j).is_some_and(|t| {
                same_py_logical_line(src, &tokens[j - 1], t)
                    && t.kind == TokKind::Ident
                    && t.text == "import"
            }) {
                imports.extend(
                    (!dots.is_empty())
                        .then(|| (line, format!("{dots}{}", first_mod.unwrap_or(""))))
                        .or_else(|| first_mod.map(|m| (line, m.to_owned()))),
                );
                i = j + 1;
                continue;
            }
        } else if tokens[i].kind == TokKind::Ident && tokens[i].text == "import" {
            let mut j = i + 1;
            while j < tokens.len() && tokens[j].kind == TokKind::Ident {
                imports.push((tokens[j].line, tokens[j].text.to_owned()));
                j += 1;
                while j + 1 < tokens.len()
                    && tokens[j].kind == TokKind::Op
                    && tokens[j].text == "."
                    && tokens[j + 1].kind == TokKind::Ident
                {
                    j += 2;
                }
                if j + 1 < tokens.len()
                    && tokens[j].kind == TokKind::Ident
                    && tokens[j].text == "as"
                {
                    j += 2;
                }
                if j < tokens.len() && tokens[j].kind == TokKind::Comma {
                    j += 1;
                } else {
                    break;
                }
            }
            i = j;
            continue;
        }
        if tokens[i].kind == TokKind::Ident && is_forbidden_dynamic_primitive(&tokens, i) {
            escapes.push((tokens[i].line, tokens[i].text.to_owned()));
        }
        i += 1;
    }
    PyOracleScan { imports, escapes }
}

fn is_python_stdlib(module: &str) -> bool {
    PYTHON_STDLIB.binary_search(&module).is_ok()
}

fn load_oracle_config_fallback(root: &Path) -> (Vec<PathBuf>, Vec<String>) {
    let mut scripts = Vec::new();
    let mut cmd = Vec::new();
    if let Some(tbl) = read_quality_section(root, "clean_room_oracle") {
        scripts.extend(
            tbl.get("scripts")
                .and_then(TomlValue::as_string_list)
                .into_iter()
                .flatten()
                .map(PathBuf::from),
        );
        cmd = tbl
            .get("command")
            .and_then(TomlValue::as_string_list)
            .unwrap_or_default();
    }
    if scripts.is_empty()
        && let Ok(raw) = fs::read_to_string(root.join(DEFAULT_ORACLES_REL))
        && let Ok(parsed) = parse_toml(&raw)
        && let Some(arr) = parsed.get("oracle").and_then(TomlValue::as_array)
    {
        for tbl in arr.iter().filter_map(TomlValue::as_table) {
            scripts.extend(
                tbl.get("script")
                    .and_then(TomlValue::as_str)
                    .map(PathBuf::from),
            );
            if cmd.is_empty() {
                cmd = tbl
                    .get("command")
                    .and_then(TomlValue::as_string_list)
                    .unwrap_or_default();
            }
        }
    }
    (scripts, cmd)
}

#[must_use]
pub fn evaluate_clean_room_oracle(
    root: &Path,
    opts: &CleanRoomOracleOptions,
) -> CleanRoomOracleReport {
    let (cfg_scripts, cfg_cmd) = load_oracle_config_fallback(root);
    let scripts = if opts.scripts.is_empty() {
        cfg_scripts
    } else {
        opts.scripts.clone()
    };
    let command = if opts.command.is_empty() {
        cfg_cmd
    } else {
        opts.command.clone()
    };
    if scripts.is_empty() {
        return CleanRoomOracleReport {
            ok: false,
            scripts_checked: 0,
            command_ran: false,
            findings: vec![CleanRoomFinding {
                file: String::from(DEFAULT_ORACLES_REL),
                line: 1,
                rule: "config",
                detail: String::from(
                    "no oracle scripts specified (pass --script <path> or configure quality/oracles.toml)",
                ),
            }],
        };
    }

    let guard_globs = load_guard_globs(root, &opts.guards_path);
    let allow_set: BTreeSet<&str> = opts.allow_imports.iter().map(String::as_str).collect();
    let mut findings = Vec::new();
    let mut scripts_checked = 0usize;

    for script in &scripts {
        let abs = if script.is_absolute() {
            script.clone()
        } else {
            root.join(script)
        };
        let rel = abs.strip_prefix(root).map_or_else(
            |_| normalize_rel_path(&script.to_string_lossy()),
            |r| normalize_rel_path(&r.to_string_lossy()),
        );
        let Ok(src) = fs::read_to_string(&abs) else {
            findings.push(CleanRoomFinding {
                file: rel,
                line: 1,
                rule: "missing-script",
                detail: String::from("oracle script file does not exist or cannot be read"),
            });
            continue;
        };
        scripts_checked += 1;

        let scan = scan_python_oracle_source(&src);
        for (line_no, module) in scan.imports {
            if !is_python_stdlib(&module) && !allow_set.contains(module.as_str()) {
                findings.push(CleanRoomFinding {
                    file: rel.clone(),
                    line: line_no,
                    rule: "stdlib-only",
                    detail: format!(
                        "non-stdlib import '{module}' forbidden in clean-room oracle script"
                    ),
                });
            }
        }
        for (line_no, primitive) in scan.escapes {
            findings.push(CleanRoomFinding {
                file: rel.clone(),
                line: line_no,
                rule: "dynamic-import",
                detail: format!(
                    "dynamic import/eval primitive '{primitive}' forbidden in clean-room oracle script"
                ),
            });
        }

        let protected = guard_globs.iter().any(|g| glob_matches(g, &rel));
        if !protected {
            findings.push(CleanRoomFinding {
                file: rel,
                line: 1,
                rule: "guard-protected",
                detail: format!(
                    "clean-room oracle is not protected in {}",
                    opts.guards_path.display()
                ),
            });
        }
    }

    let mut command_ran = false;
    if !opts.static_only {
        if command.is_empty() {
            findings.push(CleanRoomFinding {
                file: scripts
                    .first()
                    .map_or_else(String::new, |p| normalize_rel_path(&p.to_string_lossy())),
                line: 1,
                rule: "verify-command",
                detail: String::from(
                    "no verification command provided (pass -- <cmd...> or --static-only)",
                ),
            });
        } else {
            command_ran = true;
            let mut proc = Command::new(&command[0]);
            proc.current_dir(root).args(&command[1..]);
            match proc.output() {
                Ok(out) if out.status.success() => {}
                Ok(out) => {
                    let detail = String::from_utf8_lossy(&out.stderr).trim().to_owned();
                    let fallback = String::from_utf8_lossy(&out.stdout).trim().to_owned();
                    let msg = if detail.is_empty() { fallback } else { detail };
                    findings.push(CleanRoomFinding {
                        file: normalize_rel_path(&scripts[0].to_string_lossy()),
                        line: 1,
                        rule: "verify-command",
                        detail: format!(
                            "oracle verification command exited {:?}: {msg}",
                            out.status.code()
                        ),
                    });
                }
                Err(err) => {
                    findings.push(CleanRoomFinding {
                        file: normalize_rel_path(&scripts[0].to_string_lossy()),
                        line: 1,
                        rule: "verify-command",
                        detail: format!("failed to run oracle command '{}': {err}", command[0]),
                    });
                }
            }
        }
    }

    CleanRoomOracleReport {
        ok: findings.is_empty(),
        scripts_checked,
        command_ran,
        findings,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::{
        CleanRoomOracleOptions, CrateDisjointOptions, KernelAnchorsOptions, PYTHON_STDLIB,
        RustPurityOptions, evaluate_clean_room_oracle, evaluate_crate_disjoint,
        evaluate_kernel_anchors, evaluate_rust_purity, extract_rustc_diagnostics,
    };

    static SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "rq-boundary-{tag}-{}-{stamp}-{id}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    fn write_rel(root: &Path, rel: &str, content: &str) {
        let p = root.join(rel);
        let _ = p.parent().map(fs::create_dir_all);
        let _ = fs::write(p, content);
    }

    #[test]
    fn stdlib_table_is_strictly_sorted() {
        for pair in PYTHON_STDLIB.windows(2) {
            assert!(
                pair[0] < pair[1],
                "PYTHON_STDLIB must be sorted for binary_search"
            );
        }
    }

    #[test]
    fn rust_purity_handles_missing_config_success_and_compiler_errors() {
        let dir = temp_dir("purity");
        let empty = evaluate_rust_purity(&dir, &RustPurityOptions::default());
        assert!(!empty.ok);
        assert!(empty.format_text().contains("no pure crates"));
        assert!(empty.to_json().contains("\"ok\":false"));

        write_rel(
            &dir,
            "ratchet.toml",
            "[quality.rust_purity]\ncrates = [\"kernel\"]\n",
        );
        write_rel(&dir, "Cargo.lock", "");

        let ok_rep = evaluate_rust_purity(
            &dir,
            &RustPurityOptions {
                crates: Vec::new(),
                target: String::from("wasm32-unknown-unknown"),
                cargo_bin: Some(String::from("true")),
            },
        );
        assert!(ok_rep.ok);
        assert!(ok_rep.format_text().contains("rust-purity: green"));
        assert!(ok_rep.to_json().contains("\"ok\":true"));

        let missing_bin = evaluate_rust_purity(
            &dir,
            &RustPurityOptions {
                crates: vec![String::from("kernel")],
                target: String::from("wasm32-unknown-unknown"),
                cargo_bin: Some(String::from("/nonexistent/cargo-bin-xyz")),
            },
        );
        assert!(!missing_bin.ok);
        assert!(missing_bin.format_text().contains("failed to invoke"));

        let fail_script = dir.join("fake_cargo.sh");
        write_rel(
            &dir,
            "fake_cargo.sh",
            "#!/bin/sh\necho 'error[E0433]: failed to resolve' >&2\necho ' --> crates/kernel/src/lib.rs:12:5' >&2\nexit 1\n",
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&fail_script, fs::Permissions::from_mode(0o755));
        }
        let red_rep = evaluate_rust_purity(
            &dir,
            &RustPurityOptions {
                crates: vec![String::from("kernel")],
                target: String::from("wasm32-unknown-unknown"),
                cargo_bin: Some(fail_script.to_string_lossy().into_owned()),
            },
        );
        assert!(!red_rep.ok);
        assert!(
            red_rep
                .format_text()
                .contains("crates/kernel/src/lib.rs:12:5")
        );

        let silent_fail = evaluate_rust_purity(
            &dir,
            &RustPurityOptions {
                crates: vec![String::from("kernel")],
                target: String::from("wasm32-unknown-unknown"),
                cargo_bin: Some(String::from("false")),
            },
        );
        assert!(!silent_fail.ok);
        assert!(silent_fail.format_text().contains("exited with status"));

        assert_eq!(
            extract_rustc_diagnostics("error: target missing\n"),
            vec!["error: target missing"]
        );
        assert_eq!(
            extract_rustc_diagnostics("plain failure line\n"),
            vec!["plain failure line"]
        );
        assert_eq!(
            extract_rustc_diagnostics(" --> src/lib.rs:5:1\n"),
            vec!["src/lib.rs:5:1: compile error"]
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn crate_disjoint_detects_shared_and_direct_dependencies_and_respects_allowlist() {
        let dir = temp_dir("disjoint");
        let empty = evaluate_crate_disjoint(&dir, &CrateDisjointOptions::default());
        assert!(!empty.ok);
        assert!(empty.format_text().contains("specify at least one"));

        let mon_manifest = dir.join("crates/mon/Cargo.toml");
        write_rel(
            &dir,
            "crates/mon/Cargo.toml",
            "[package]\nname = \"mon\"\n[dependencies]\nshared-lib = \"1\"\n",
        );
        let meta = format!(
            r#"{{
  "packages": [
    {{"id": "mon", "name": "mon", "manifest_path": "{}"}},
    {{"id": "com", "name": "com", "manifest_path": "{}"}},
    {{"id": "shared", "name": "shared-lib", "manifest_path": "/ext/shared/Cargo.toml"}},
    {{"id": "devonly", "name": "dev-only", "manifest_path": "/ext/dev/Cargo.toml"}},
    {{"id": "kern", "name": "kernel", "manifest_path": "/ext/kern/Cargo.toml"}}
  ],
  "resolve": {{
    "nodes": [
      {{"id": "mon", "deps": [
        {{"pkg": "shared", "dep_kinds": [{{"kind": null}}]}},
        {{"pkg": "devonly", "dep_kinds": [{{"kind": "dev"}}]}},
        {{"pkg": "kern", "dep_kinds": []}}
      ]}},
      {{"id": "com", "dependencies": ["shared", "kern", "devonly"]}},
      {{"id": "shared", "deps": []}},
      {{"id": "devonly", "deps": []}},
      {{"id": "kern", "deps": []}}
    ]
  }}
}}"#,
            mon_manifest.display(),
            dir.join("crates/com/Cargo.toml").display()
        );
        write_rel(&dir, "meta.json", &meta);
        write_rel(
            &dir,
            "ratchet.toml",
            "[quality.crate_disjoint]\nmonitor = [\"mon\"]\nmonitored = [\"com\"]\nallow_shared = [\"kernel\"]\n",
        );

        let red = evaluate_crate_disjoint(
            &dir,
            &CrateDisjointOptions {
                metadata_file: Some(PathBuf::from("meta.json")),
                ..CrateDisjointOptions::default()
            },
        );
        assert!(!red.ok);
        assert_eq!(red.violations.len(), 1);
        assert_eq!(red.violations[0].shared_dep, "shared-lib");
        assert_eq!(red.violations[0].line, 4);
        assert!(red.format_text().contains("crates/mon/Cargo.toml:4"));
        assert!(red.to_json().contains("\"shared_dep\":\"shared-lib\""));

        let green = evaluate_crate_disjoint(
            &dir,
            &CrateDisjointOptions {
                monitor_crates: vec![String::from("mon")],
                monitored_crates: vec![String::from("com")],
                allow_shared: vec![String::from("shared-lib"), String::from("kernel")],
                metadata_file: Some(dir.join("meta.json")),
            },
        );
        assert!(green.ok);
        assert!(green.format_text().contains("crate-disjoint: green"));
        assert!(green.to_json().contains("\"ok\":true"));

        let missing_crate = evaluate_crate_disjoint(
            &dir,
            &CrateDisjointOptions {
                monitor_crates: vec![String::from("unknown")],
                monitored_crates: vec![String::from("com")],
                allow_shared: Vec::new(),
                metadata_file: Some(PathBuf::from("meta.json")),
            },
        );
        assert!(!missing_crate.ok);
        assert!(missing_crate.format_text().contains("not found"));
        assert!(missing_crate.to_json().contains("not found"));

        write_rel(&dir, "bad.json", "{");
        let bad_json = evaluate_crate_disjoint(
            &dir,
            &CrateDisjointOptions {
                monitor_crates: vec![String::from("mon")],
                monitored_crates: vec![String::from("com")],
                allow_shared: Vec::new(),
                metadata_file: Some(PathBuf::from("bad.json")),
            },
        );
        assert!(!bad_json.ok);

        let missing_file = evaluate_crate_disjoint(
            &dir,
            &CrateDisjointOptions {
                monitor_crates: vec![String::from("mon")],
                monitored_crates: vec![String::from("com")],
                allow_shared: Vec::new(),
                metadata_file: Some(PathBuf::from("nope.json")),
            },
        );
        assert!(!missing_file.ok);

        let direct_meta = r#"{
  "packages": [
    {"id": "mon", "name": "mon"},
    {"id": "com", "name": "com"}
  ],
  "resolve": {
    "nodes": [
      {"id": "mon", "deps": [{"pkg": "com"}]},
      {"id": "com", "deps": [{"pkg": "mon"}]}
    ]
  }
}"#;
        write_rel(&dir, "direct.json", direct_meta);
        let direct = evaluate_crate_disjoint(
            &dir,
            &CrateDisjointOptions {
                monitor_crates: vec![String::from("mon")],
                monitored_crates: vec![String::from("com")],
                allow_shared: Vec::new(),
                metadata_file: Some(PathBuf::from("direct.json")),
            },
        );
        assert!(!direct.ok);
        assert_eq!(direct.violations.len(), 2);

        let no_cargo = evaluate_crate_disjoint(
            &dir,
            &CrateDisjointOptions {
                monitor_crates: vec![String::from("mon")],
                monitored_crates: vec![String::from("com")],
                allow_shared: Vec::new(),
                metadata_file: None,
            },
        );
        assert!(!no_cargo.ok);

        let missing_target = evaluate_crate_disjoint(
            &dir,
            &CrateDisjointOptions {
                monitor_crates: vec![String::from("mon")],
                monitored_crates: vec![String::from("unknown_target")],
                allow_shared: Vec::new(),
                metadata_file: Some(PathBuf::from("meta.json")),
            },
        );
        assert!(!missing_target.ok);

        let real_ws_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let real_meta = evaluate_crate_disjoint(
            &real_ws_root,
            &CrateDisjointOptions {
                monitor_crates: vec![String::from("ratchet-guards")],
                monitored_crates: vec![String::from("ratchet-core")],
                allow_shared: Vec::new(),
                metadata_file: None,
            },
        );
        assert!(!real_meta.ok);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn kernel_anchors_verifies_three_way_links_and_reports_breaks() {
        let dir = temp_dir("anchors");
        assert!(!evaluate_kernel_anchors(&dir, &KernelAnchorsOptions::default()).ok);

        write_rel(&dir, "quality/kernel-anchors.toml", "bad = [");
        assert!(!evaluate_kernel_anchors(&dir, &KernelAnchorsOptions::default()).ok);

        write_rel(&dir, "quality/kernel-anchors.toml", "version = 1\n");
        assert!(!evaluate_kernel_anchors(&dir, &KernelAnchorsOptions::default()).ok);

        write_rel(&dir, "src/kernel.rs", "pub fn conserve() {}\n");
        write_rel(&dir, "specs/ref.py", "def conserve():\n    return True\n");
        write_rel(&dir, "tests/conserve.rs", "fn test_conserve() {}\n");
        write_rel(
            &dir,
            "quality/kernel-anchors.toml",
            "[[anchor]]\nname = \"conserve\"\nkernel = \"src/kernel.rs::conserve\"\nreference = \"specs/ref.py::conserve\"\ntest = \"tests/conserve.rs::test_conserve\"\n",
        );
        let green = evaluate_kernel_anchors(&dir, &KernelAnchorsOptions::default());
        assert!(green.ok);
        assert!(green.format_text().contains("kernel-anchors: green"));
        assert!(green.to_json().contains("\"ok\":true"));

        write_rel(
            &dir,
            "custom.toml",
            "[quality]\nkernel_anchors = [1, { name = \"broken\", kernel = \"src/kernel.rs::missing\", reference = \"specs/ref.py::conserve\" }]\n",
        );
        let red = evaluate_kernel_anchors(
            &dir,
            &KernelAnchorsOptions {
                manifest: Some(dir.join("custom.toml")),
            },
        );
        assert!(!red.ok);
        let txt = red.format_text();
        assert!(txt.contains("entry must be a TOML table"));
        assert!(txt.contains("not found"));
        assert!(txt.contains("missing required 'test'"));
        assert!(red.to_json().contains("\"ok\":false"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn clean_room_oracle_enforces_stdlib_guards_and_verify_cmd() {
        let dir = temp_dir("oracle");
        let empty = evaluate_clean_room_oracle(&dir, &CleanRoomOracleOptions::default());
        assert!(!empty.ok);
        assert!(empty.format_text().contains("no oracle scripts"));

        write_rel(
            &dir,
            "specs/oracle.py",
            "\"\"\"\nimport requests\n\"\"\"\n# stdlib comment\nfrom __future__ import annotations\nimport json, math as m  # inline comment\nfrom decimal import Decimal\n",
        );
        write_rel(
            &dir,
            "guards/manifest.toml",
            "[[group]]\nname = \"oracles\"\npaths = [\"specs/**\"]\n",
        );
        write_rel(
            &dir,
            "quality/oracles.toml",
            "[[oracle]]\nscript = \"specs/oracle.py\"\ncommand = [\"true\"]\n[[oracle]]\ncommand = [\"false\"]\n",
        );
        let green = evaluate_clean_room_oracle(&dir, &CleanRoomOracleOptions::default());
        assert!(green.ok);
        assert!(green.format_text().contains("clean-room-oracle: green"));
        assert!(green.to_json().contains("\"ok\":true"));

        write_rel(
            &dir,
            "specs/bad.py",
            "import requests\nfrom .local_helper import x\nfrom numpy.linalg import norm\n",
        );
        write_rel(
            &dir,
            "ratchet.toml",
            "[[guard]]\nname = \"g\"\npaths = [\"other/**\"]\n",
        );
        let red = evaluate_clean_room_oracle(
            &dir,
            &CleanRoomOracleOptions {
                scripts: vec![
                    PathBuf::from("specs/bad.py"),
                    PathBuf::from("specs/missing.py"),
                ],
                command: vec![String::from("false")],
                guards_path: dir.join("missing_guards.toml"),
                allow_imports: Vec::new(),
                static_only: false,
            },
        );
        assert!(!red.ok);
        let txt = red.format_text();
        assert!(txt.contains("non-stdlib import 'requests'"));
        assert!(txt.contains("non-stdlib import '.local_helper'"));
        assert!(txt.contains("non-stdlib import 'numpy'"));
        assert!(txt.contains("not protected"));
        assert!(txt.contains("does not exist"));
        assert!(txt.contains("exited Some(1)"));
        assert!(red.to_json().contains("\"ok\":false"));

        let _ = fs::remove_file(dir.join("quality/oracles.toml"));
        let no_cmd = evaluate_clean_room_oracle(
            &dir,
            &CleanRoomOracleOptions {
                scripts: vec![dir.join("specs/oracle.py")],
                command: Vec::new(),
                guards_path: PathBuf::from("guards/manifest.toml"),
                allow_imports: Vec::new(),
                static_only: false,
            },
        );
        assert!(!no_cmd.ok);
        assert!(no_cmd.format_text().contains("no verification command"));

        let bad_cmd = evaluate_clean_room_oracle(
            &dir,
            &CleanRoomOracleOptions {
                scripts: vec![PathBuf::from("specs/oracle.py")],
                command: vec![String::from("/nonexistent/oracle-runner-xyz")],
                guards_path: PathBuf::from("guards/manifest.toml"),
                allow_imports: Vec::new(),
                static_only: false,
            },
        );
        assert!(!bad_cmd.ok);
        assert!(
            bad_cmd
                .format_text()
                .contains("failed to run oracle command")
        );

        let static_ok = evaluate_clean_room_oracle(
            &dir,
            &CleanRoomOracleOptions {
                scripts: vec![PathBuf::from("specs/oracle.py")],
                command: Vec::new(),
                guards_path: PathBuf::from("guards/manifest.toml"),
                allow_imports: Vec::new(),
                static_only: true,
            },
        );
        assert!(static_ok.ok);

        write_rel(
            &dir,
            "ratchet.toml",
            "[quality.clean_room_oracle]\nscripts = [\"specs/oracle.py\"]\ncommand = [\"true\"]\n[[guard]]\nname = \"g\"\npaths = [\"other/**\"]\n",
        );
        let cfg_green = evaluate_clean_room_oracle(&dir, &CleanRoomOracleOptions::default());
        assert!(cfg_green.ok);

        let outside = temp_dir("oracle-outside");
        write_rel(&outside, "ext.py", "import json\n");
        let ext_res = evaluate_clean_room_oracle(
            &dir,
            &CleanRoomOracleOptions {
                scripts: vec![outside.join("ext.py")],
                command: Vec::new(),
                guards_path: PathBuf::from("guards/manifest.toml"),
                allow_imports: Vec::new(),
                static_only: true,
            },
        );
        assert!(!ext_res.ok);
        let _ = fs::remove_dir_all(&outside);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn regression_clean_room_oracle_catches_all_python_import_and_eval_bypasses() {
        let dir = temp_dir("oracle-bypasses");
        write_rel(
            &dir,
            "guards/manifest.toml",
            "[[group]]\nname = \"oracles\"\npaths = [\"specs/**\"]\n",
        );
        let cases: &[(&str, &str, &str)] = &[
            (
                "triple_hash.py",
                "s = \"\"\"#\"\"\"\nimport thirdparty\n",
                "non-stdlib import 'thirdparty'",
            ),
            (
                "triple_mixed.py",
                "s = \"\"\"'''\"\"\"\nimport thirdparty\n",
                "non-stdlib import 'thirdparty'",
            ),
            (
                "semicolon.py",
                "x = 1; import thirdparty\n",
                "non-stdlib import 'thirdparty'",
            ),
            (
                "inline_if.py",
                "if True: import thirdparty\n",
                "non-stdlib import 'thirdparty'",
            ),
            (
                "tab_import.py",
                "import\tthirdparty\n",
                "non-stdlib import 'thirdparty'",
            ),
            (
                "tab_from.py",
                "from\tthirdparty import x\n",
                "non-stdlib import 'thirdparty'",
            ),
            (
                "from_dot_no_space.py",
                "from.pkg import x\nfrom . import y\n",
                "non-stdlib import '.pkg'",
            ),
            (
                "dynamic_escapes.py",
                "import importlib\nfrom importlib import import_module\nimportlib.import_module('thirdparty')\n__import__('thirdparty')\nexec('import thirdparty')\neval('1+1')\ncompile('1', '<x>', 'eval')\nbuiltins.eval('1')\n",
                "dynamic import/eval primitive",
            ),
        ];
        for (name, body, expected) in cases {
            let rel = format!("specs/{name}");
            write_rel(&dir, &rel, body);
            let rep = evaluate_clean_room_oracle(
                &dir,
                &CleanRoomOracleOptions {
                    scripts: vec![PathBuf::from(&rel)],
                    command: Vec::new(),
                    guards_path: PathBuf::from("guards/manifest.toml"),
                    allow_imports: Vec::new(),
                    static_only: true,
                },
            );
            assert!(!rep.ok);
            let txt = rep.format_text();
            assert!(txt.contains(expected));
        }

        write_rel(
            &dir,
            "specs/legit.py",
            "import os.path as p, re\nfrom decimal import Decimal\ndef run(items):\n    pat = re.compile(r'\\d+')\n    yield from items\n    if not pat:\n        raise ValueError('bad') from None\n",
        );
        let legit = evaluate_clean_room_oracle(
            &dir,
            &CleanRoomOracleOptions {
                scripts: vec![PathBuf::from("specs/legit.py")],
                command: Vec::new(),
                guards_path: PathBuf::from("guards/manifest.toml"),
                allow_imports: Vec::new(),
                static_only: true,
            },
        );
        assert!(legit.ok);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn regression_clean_room_oracle_yield_and_raise_from_do_not_swallow_next_line_import() {
        let dir = temp_dir("oracle-from-stmt");
        write_rel(
            &dir,
            "guards/manifest.toml",
            "[[group]]\nname = \"oracles\"\npaths = [\"specs/**\"]\n",
        );

        let fail_cases: &[(&str, &str)] = &[
            (
                "yield_from_bypass.py",
                "def f(os):\n    yield from os\n    import thirdparty\n",
            ),
            (
                "raise_from_bypass.py",
                "def f(os):\n    if False:\n        raise ValueError() from os\n        import thirdparty\n",
            ),
            (
                "yield_cont_bypass.py",
                "def f(os):\n    yield \\\n        from os\n    import thirdparty\n",
            ),
            ("semi_from.py", "x = 1; from thirdparty import foo\n"),
            ("colon_from.py", "if True: from thirdparty import foo\n"),
            (
                "indented_from.py",
                "def f():\n    from thirdparty import foo\n",
            ),
            (
                "dedented_from.py",
                "if True:\n    x = 1\nfrom thirdparty import foo\n",
            ),
            ("from_line_cont.py", "from thirdparty \\\n    import os\n"),
            (
                "from_cont_form_feed.py",
                "from thirdparty \\\n\x0cimport os\n",
            ),
            ("bare_cr_from.py", "x = 1\rfrom thirdparty import os\r"),
            (
                "from_cont_crlf.py",
                "from thirdparty \\\r\n    import os\r\n",
            ),
            ("from_cont_cr.py", "from thirdparty \\\r    import os\r"),
            ("dangling_from_newline.py", "from foo\nimport thirdparty\n"),
        ];
        for (name, body) in fail_cases {
            let rel = format!("specs/{name}");
            write_rel(&dir, &rel, body);
            let rep = evaluate_clean_room_oracle(
                &dir,
                &CleanRoomOracleOptions {
                    scripts: vec![PathBuf::from(&rel)],
                    command: Vec::new(),
                    guards_path: PathBuf::from("guards/manifest.toml"),
                    allow_imports: Vec::new(),
                    static_only: true,
                },
            );
            assert!(!rep.ok);
            assert_eq!(rep.findings.len(), 1);
            assert_eq!(rep.findings[0].rule, "stdlib-only");
            assert!(
                rep.findings[0]
                    .detail
                    .contains("non-stdlib import 'thirdparty'")
            );
        }

        let pass_cases: &[(&str, &str)] = &[
            (
                "yield_from_stdlib.py",
                "def f(items):\n    yield from items\n    import math\n",
            ),
            (
                "yield_cont_stdlib.py",
                "def f(items):\n    yield \\\n        from items\n    import math\n",
            ),
            (
                "yield_cont_crlf_stdlib.py",
                "yield \\\r\n    from items\r\n    import math\r\n",
            ),
        ];
        for (name, body) in pass_cases {
            let rel = format!("specs/{name}");
            write_rel(&dir, &rel, body);
            let rep = evaluate_clean_room_oracle(
                &dir,
                &CleanRoomOracleOptions {
                    scripts: vec![PathBuf::from(&rel)],
                    command: Vec::new(),
                    guards_path: PathBuf::from("guards/manifest.toml"),
                    allow_imports: Vec::new(),
                    static_only: true,
                },
            );
            assert!(rep.ok && rep.findings.is_empty());
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn regression_clean_room_oracle_normalizes_universal_newlines_after_comments() {
        let dir = temp_dir("oracle-cr-comments");
        write_rel(
            &dir,
            "guards/manifest.toml",
            "[[group]]\nname = \"oracles\"\npaths = [\"specs/**\"]\n",
        );

        let cases: &[(&str, &str, u32, &str, &str)] = &[
            (
                "comment_cr_from.py",
                "# comment\rfrom thirdparty import os\r",
                2,
                "stdlib-only",
                "non-stdlib import 'thirdparty'",
            ),
            (
                "shebang_cr_import.py",
                "#!/usr/bin/env python3\rimport thirdparty\r",
                2,
                "stdlib-only",
                "non-stdlib import 'thirdparty'",
            ),
            (
                "inline_comment_cr_eval.py",
                "x = 1 # note\reval(\"1\")\r",
                2,
                "dynamic-import",
                "dynamic import/eval primitive 'eval'",
            ),
        ];
        for &(name, body, expected_line, expected_rule, expected_detail) in cases {
            let rel = format!("specs/{name}");
            write_rel(&dir, &rel, body);
            let rep = evaluate_clean_room_oracle(
                &dir,
                &CleanRoomOracleOptions {
                    scripts: vec![PathBuf::from(&rel)],
                    command: Vec::new(),
                    guards_path: PathBuf::from("guards/manifest.toml"),
                    allow_imports: Vec::new(),
                    static_only: true,
                },
            );
            assert!(!rep.ok);
            assert_eq!(rep.findings.len(), 1);
            assert_eq!(rep.findings[0].line, expected_line);
            assert_eq!(rep.findings[0].rule, expected_rule);
            assert!(rep.findings[0].detail.contains(expected_detail));
        }

        let _ = fs::remove_dir_all(&dir);
    }
}
