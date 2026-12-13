use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::config::{CONFIG_FILENAME, GateConfig, RatchetConfig, glob_matches};
use crate::crypto::{encode_hex, sha256};
use crate::json::{JsonValue, parse_json};
use crate::toml::{TomlValue, parse_toml};

pub const SKIPPED_DIRS: [&str; 27] = [
    ".git",
    ".ratchet",
    "target",
    "node_modules",
    ".venv",
    "venv",
    ".ruff_cache",
    ".pytest_cache",
    ".mypy_cache",
    ".hypothesis",
    "__pycache__",
    "coverage",
    "dist",
    "build",
    ".impeccable",
    ".next",
    ".turbo",
    ".worktrees",
    ".claude",
    "mutants.out",
    ".cache",
    "htmlcov",
    ".scratch",
    "vendor",
    ".dart_tool",
    ".gradle",
    "out",
];

pub const SKIPPED_REL_DIRS: [&str; 1] = ["quality/snapshots"];
pub const SKIPPED_FILE_SUFFIXES: [&str; 1] = [".tsbuildinfo"];
const JUSTFILE_NAMES: [&str; 3] = ["justfile", "Justfile", ".justfile"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Ecosystem {
    Cargo,
    Python,
    Node,
    Go,
}

impl Ecosystem {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cargo => "cargo",
            Self::Python => "python",
            Self::Node => "node",
            Self::Go => "go",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspacePackage {
    pub name: String,
    pub root: String,
    pub ecosystem: Ecosystem,
    pub manifest_path: String,
    pub dependencies: Vec<String>,
}

impl WorkspacePackage {
    #[must_use]
    pub fn to_json_value(&self) -> JsonValue {
        JsonValue::Object(vec![
            (String::from("name"), JsonValue::Str(self.name.clone())),
            (String::from("root"), JsonValue::Str(self.root.clone())),
            (
                String::from("ecosystem"),
                JsonValue::Str(String::from(self.ecosystem.as_str())),
            ),
            (
                String::from("manifest_path"),
                JsonValue::Str(self.manifest_path.clone()),
            ),
            (
                String::from("dependencies"),
                JsonValue::Array(
                    self.dependencies
                        .iter()
                        .cloned()
                        .map(JsonValue::Str)
                        .collect(),
                ),
            ),
        ])
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileStatEntry {
    pub mtime_ns: u128,
    pub size: u64,
    pub content_sha256: String,
}

#[derive(Debug, Clone, Default)]
pub struct FileFingerprintCache {
    entries: BTreeMap<String, FileStatEntry>,
}

impl FileFingerprintCache {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn hash_file(&mut self, root: &Path, rel_path: &str) -> Option<String> {
        let full = root.join(rel_path);
        let meta = fs::metadata(&full).ok()?;
        let size = meta.len();
        let mtime_ns = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos());
        if let Some(cached) = self.entries.get(rel_path)
            && cached.size == size
            && cached.mtime_ns == mtime_ns
        {
            return Some(cached.content_sha256.clone());
        }
        let bytes = fs::read(&full).ok()?;
        let digest = encode_hex(&sha256(&bytes));
        self.entries.insert(
            rel_path.to_owned(),
            FileStatEntry {
                mtime_ns,
                size,
                content_sha256: digest.clone(),
            },
        );
        Some(digest)
    }

    pub fn prune(&mut self, live_paths: &BTreeSet<String>) {
        self.entries.retain(|k, _| live_paths.contains(k));
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceGraph {
    pub packages: Vec<WorkspacePackage>,
    pub workspace_members: Vec<String>,
}

struct RawPackage {
    name: String,
    root: String,
    ecosystem: Ecosystem,
    manifest_path: String,
    dep_names: Vec<String>,
    dep_paths: Vec<String>,
}

#[must_use]
pub fn normalize_rel_path(path: &str) -> String {
    let replaced = path.replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for segment in replaced.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        String::from(".")
    } else {
        parts.join("/")
    }
}

fn resolve_rel_path(base_root: &str, target: &str) -> String {
    let joined = if base_root == "." {
        target.to_owned()
    } else {
        format!("{base_root}/{target}")
    };
    normalize_rel_path(&joined)
}

fn path_to_rel_posix(root: &Path, path: &Path) -> String {
    let rel = path.strip_prefix(root).unwrap_or(path);
    normalize_rel_path(&rel.to_string_lossy())
}

fn is_skipped_dir(name: &str) -> bool {
    SKIPPED_DIRS.contains(&name)
}

#[must_use]
pub fn is_ignored_workspace_path(rel_path: &str) -> bool {
    let norm = normalize_rel_path(rel_path);
    if norm.split('/').any(is_skipped_dir) {
        return true;
    }
    if SKIPPED_REL_DIRS
        .iter()
        .any(|prefix| norm == *prefix || norm.starts_with(&format!("{prefix}/")))
    {
        return true;
    }
    SKIPPED_FILE_SUFFIXES
        .iter()
        .any(|suffix| norm.ends_with(suffix))
}

#[must_use]
pub fn load_gitignore_ignores(root: &Path) -> Vec<String> {
    let Ok(text) = fs::read_to_string(root.join(".gitignore")) else {
        return Vec::new();
    };
    let mut patterns = Vec::new();
    for raw in text.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('!') {
            continue;
        }
        let anchored = trimmed.starts_with('/');
        let cleaned = normalize_rel_path(trimmed.trim_matches('/'));
        if cleaned == "." {
            continue;
        }
        if anchored {
            patterns.push(format!("/{cleaned}"));
        } else {
            patterns.push(cleaned);
        }
    }
    patterns
}

fn matches_gitignore_pattern(rel: &str, pat: &str) -> bool {
    let has_glob = pat.contains('*') || pat.contains('?');
    if let Some(prefix) = pat
        .strip_prefix('/')
        .or_else(|| pat.contains('/').then_some(pat))
    {
        return rel
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
            || (has_glob && glob_matches(prefix, rel));
    }
    if has_glob {
        rel.split('/').any(|seg| glob_matches(pat, seg))
    } else {
        rel.split('/').any(|seg| seg == pat)
    }
}

#[must_use]
pub fn list_workspace_files_with_meta(root: &Path) -> BTreeMap<String, (u128, u64)> {
    let gitignore_patterns = load_gitignore_ignores(root);
    let mut files = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut children: Vec<PathBuf> = entries.filter_map(Result::ok).map(|e| e.path()).collect();
        children.sort();
        for (path, meta) in children
            .into_iter()
            .filter_map(|p| fs::symlink_metadata(&p).ok().map(|m| (p, m)))
        {
            if meta.file_type().is_symlink() {
                continue;
            }
            let rel = path_to_rel_posix(root, &path);
            if is_ignored_workspace_path(&rel)
                || gitignore_patterns
                    .iter()
                    .any(|pat| matches_gitignore_pattern(&rel, pat))
            {
                continue;
            }
            if meta.is_dir() {
                stack.push(path);
            } else {
                let mtime_ns = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_nanos());
                files.insert(rel, (mtime_ns, meta.len()));
            }
        }
    }
    files
}

#[must_use]
pub fn list_workspace_files(root: &Path) -> Vec<String> {
    list_workspace_files_with_meta(root).into_keys().collect()
}

fn command_references_just(command: &str) -> bool {
    command
        .split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '/' | '.')))
        .any(|tok| tok == "just" || tok.ends_with("/just"))
}

#[must_use]
pub fn effective_command_hash(
    repo_root: &Path,
    command: &str,
    file_cache: &mut FileFingerprintCache,
) -> String {
    let mut payload = String::from("cmd:");
    payload.push_str(command);
    if let Some(cfg_digest) = file_cache.hash_file(repo_root, CONFIG_FILENAME) {
        payload.push_str("\ncfg:");
        payload.push_str(&cfg_digest);
    } else {
        payload.push_str("\ncfg:none");
    }
    if command_references_just(command) {
        for candidate in JUSTFILE_NAMES {
            if let Some(just_digest) = file_cache.hash_file(repo_root, candidate) {
                payload.push_str("\njust:");
                payload.push_str(candidate);
                payload.push('=');
                payload.push_str(&just_digest);
            }
        }
    }
    encode_hex(&sha256(payload.as_bytes()))
}

fn normalize_python_name(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if matches!(ch, '-' | '_' | '.') && !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    out.trim_end_matches('-').to_owned()
}

fn parse_pep508_name(spec: &str) -> Option<String> {
    let trimmed = spec.trim();
    let end = trimmed
        .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')))
        .unwrap_or(trimmed.len());
    let name = normalize_python_name(&trimmed[..end]);
    (!name.is_empty()).then_some(name)
}

fn parse_cargo_manifest(
    manifest_rel: &str,
    pkg_root: &str,
    text: &str,
    members_out: &mut Vec<String>,
) -> Option<RawPackage> {
    let root = parse_toml(text).ok()?;
    if let Some(ws) = root.get("workspace").and_then(TomlValue::as_table)
        && let Some(members) = ws.get("members").and_then(TomlValue::as_string_list)
    {
        for m in members {
            members_out.push(resolve_rel_path(pkg_root, &m));
        }
    }
    let pkg_name = root
        .get("package")
        .and_then(|p| p.get("name"))
        .and_then(TomlValue::as_str)?
        .trim()
        .to_owned();
    if pkg_name.is_empty() {
        return None;
    }
    let mut dep_names = Vec::new();
    let mut dep_paths = Vec::new();
    for section in ["dependencies", "dev-dependencies", "build-dependencies"] {
        if let Some(tbl) = root.get(section).and_then(TomlValue::as_table) {
            for (dep_key, dep_val) in tbl {
                let mut resolved_name = dep_key.clone();
                if let Some(dep_tbl) = dep_val.as_table() {
                    if let Some(renamed) = dep_tbl.get("package").and_then(TomlValue::as_str) {
                        renamed.clone_into(&mut resolved_name);
                    }
                    if let Some(rel_path) = dep_tbl.get("path").and_then(TomlValue::as_str) {
                        dep_paths.push(resolve_rel_path(pkg_root, rel_path));
                    }
                }
                dep_names.push(resolved_name);
            }
        }
    }
    Some(RawPackage {
        name: pkg_name,
        root: pkg_root.to_owned(),
        ecosystem: Ecosystem::Cargo,
        manifest_path: manifest_rel.to_owned(),
        dep_names,
        dep_paths,
    })
}

fn parse_pyproject_manifest(
    manifest_rel: &str,
    pkg_root: &str,
    text: &str,
    members_out: &mut Vec<String>,
) -> Option<RawPackage> {
    let root = parse_toml(text).ok()?;
    if let Some(members) = root
        .get("tool")
        .and_then(|t| t.get("uv"))
        .and_then(|u| u.get("workspace"))
        .and_then(|w| w.get("members"))
        .and_then(TomlValue::as_string_list)
    {
        for m in members {
            members_out.push(resolve_rel_path(pkg_root, &m));
        }
    }
    let project = root.get("project")?.as_table()?;
    let pkg_name = project.get("name")?.as_str()?.trim().to_owned();
    if pkg_name.is_empty() {
        return None;
    }
    let mut dep_names = Vec::new();
    if let Some(deps) = project
        .get("dependencies")
        .and_then(TomlValue::as_string_list)
    {
        dep_names.extend(deps.iter().filter_map(|s| parse_pep508_name(s)));
    }
    if let Some(opt_tbl) = project
        .get("optional-dependencies")
        .and_then(TomlValue::as_table)
    {
        for specs in opt_tbl.values().filter_map(TomlValue::as_string_list) {
            dep_names.extend(specs.iter().filter_map(|s| parse_pep508_name(s)));
        }
    }
    Some(RawPackage {
        name: pkg_name,
        root: pkg_root.to_owned(),
        ecosystem: Ecosystem::Python,
        manifest_path: manifest_rel.to_owned(),
        dep_names,
        dep_paths: Vec::new(),
    })
}

fn collect_package_json_workspaces(val: &JsonValue, pkg_root: &str, members_out: &mut Vec<String>) {
    let list = val
        .as_array()
        .or_else(|| val.get("packages").and_then(JsonValue::as_array));
    for pat in list.into_iter().flatten().filter_map(JsonValue::as_str) {
        members_out.push(resolve_rel_path(pkg_root, pat));
    }
}

fn parse_package_json_manifest(
    manifest_rel: &str,
    pkg_root: &str,
    text: &str,
    members_out: &mut Vec<String>,
) -> Option<RawPackage> {
    let root = parse_json(text).ok()?;
    if let Some(ws) = root.get("workspaces") {
        collect_package_json_workspaces(ws, pkg_root, members_out);
    }
    let pkg_name = root.get("name")?.as_str()?.trim().to_owned();
    if pkg_name.is_empty() {
        return None;
    }
    let mut dep_names = Vec::new();
    let mut dep_paths = Vec::new();
    for section in ["dependencies", "devDependencies", "peerDependencies"] {
        if let Some(entries) = root.get(section).and_then(JsonValue::as_object) {
            for (dep_key, dep_val) in entries {
                dep_names.push(dep_key.clone());
                if let Some(spec) = dep_val.as_str()
                    && let Some(rel) = spec
                        .strip_prefix("file:")
                        .or_else(|| spec.strip_prefix("link:"))
                {
                    dep_paths.push(resolve_rel_path(pkg_root, rel));
                }
            }
        }
    }
    Some(RawPackage {
        name: pkg_name,
        root: pkg_root.to_owned(),
        ecosystem: Ecosystem::Node,
        manifest_path: manifest_rel.to_owned(),
        dep_names,
        dep_paths,
    })
}

fn strip_go_comment(line: &str) -> &str {
    line.split_once("//").map_or(line, |(head, _)| head).trim()
}

fn parse_go_replace_target(
    line: &str,
    pkg_root: &str,
    dep_names: &mut Vec<String>,
    dep_paths: &mut Vec<String>,
) {
    let Some((left, right)) = line.split_once("=>") else {
        return;
    };
    dep_names.extend(left.split_whitespace().next().map(str::to_owned));
    if let Some(new_target) = right.split_whitespace().next() {
        if new_target.starts_with("./") || new_target.starts_with("../") {
            dep_paths.push(resolve_rel_path(pkg_root, new_target));
        } else {
            dep_names.push(new_target.to_owned());
        }
    }
}

fn parse_go_mod_manifest(manifest_rel: &str, pkg_root: &str, text: &str) -> Option<RawPackage> {
    let mut module_name = String::new();
    let mut dep_names = Vec::new();
    let mut dep_paths = Vec::new();
    let mut block: Option<&str> = None;
    for raw in text.lines() {
        let line = strip_go_comment(raw);
        if line.is_empty() {
            continue;
        }
        if let Some(kind) = block {
            if line == ")" {
                block = None;
                continue;
            }
            if kind == "require" {
                dep_names.extend(line.split_whitespace().next().map(str::to_owned));
            } else {
                parse_go_replace_target(line, pkg_root, &mut dep_names, &mut dep_paths);
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("module ") {
            rest.trim().trim_matches('"').clone_into(&mut module_name);
        } else if line == "require (" || line.starts_with("require(") {
            block = Some("require");
        } else if let Some(rest) = line.strip_prefix("require ") {
            dep_names.extend(rest.split_whitespace().next().map(str::to_owned));
        } else if line == "replace (" || line.starts_with("replace(") {
            block = Some("replace");
        } else if let Some(rest) = line.strip_prefix("replace ") {
            parse_go_replace_target(rest, pkg_root, &mut dep_names, &mut dep_paths);
        }
    }
    if module_name.is_empty() {
        return None;
    }
    Some(RawPackage {
        name: module_name,
        root: pkg_root.to_owned(),
        ecosystem: Ecosystem::Go,
        manifest_path: manifest_rel.to_owned(),
        dep_names,
        dep_paths,
    })
}

fn parent_rel_root(manifest_rel: &str) -> String {
    match manifest_rel.rsplit_once('/') {
        Some((dir, _)) => dir.to_owned(),
        None => String::from("."),
    }
}

fn resolve_raw_packages(raws: Vec<RawPackage>) -> Vec<WorkspacePackage> {
    let mut by_name: BTreeMap<String, String> = BTreeMap::new();
    let mut by_py_norm: BTreeMap<String, String> = BTreeMap::new();
    let mut by_root: BTreeMap<(Ecosystem, String), String> = BTreeMap::new();
    for raw in &raws {
        by_name.insert(raw.name.clone(), raw.name.clone());
        if raw.ecosystem == Ecosystem::Python {
            by_py_norm.insert(normalize_python_name(&raw.name), raw.name.clone());
        }
        by_root.insert((raw.ecosystem, raw.root.clone()), raw.name.clone());
    }
    let mut packages: Vec<WorkspacePackage> = raws
        .into_iter()
        .map(|raw| {
            let mut deps = BTreeSet::new();
            for dep in &raw.dep_names {
                if let Some(target) = by_name.get(dep)
                    && target != &raw.name
                {
                    deps.insert(target.clone());
                } else if raw.ecosystem == Ecosystem::Python
                    && let Some(target) = by_py_norm.get(&normalize_python_name(dep))
                    && target != &raw.name
                {
                    deps.insert(target.clone());
                }
            }
            for dep_path in &raw.dep_paths {
                if let Some(target) = by_root.get(&(raw.ecosystem, dep_path.clone()))
                    && target != &raw.name
                {
                    deps.insert(target.clone());
                }
            }
            WorkspacePackage {
                name: raw.name,
                root: raw.root,
                ecosystem: raw.ecosystem,
                manifest_path: raw.manifest_path,
                dependencies: deps.into_iter().collect(),
            }
        })
        .collect();
    packages.sort_by(|a, b| a.root.cmp(&b.root).then(a.name.cmp(&b.name)));
    packages
}

fn path_in_root(rel_path: &str, pkg_root: &str) -> bool {
    if pkg_root == "." {
        true
    } else {
        rel_path == pkg_root || rel_path.starts_with(&format!("{pkg_root}/"))
    }
}

fn gate_overlaps_package(gate_paths: &[String], pkg: &WorkspacePackage) -> bool {
    let root_prefix = format!("{}/", pkg.root);
    let sample_file = if pkg.root == "." {
        pkg.manifest_path.clone()
    } else {
        format!("{}/file", pkg.root)
    };
    gate_paths.iter().any(|pat| {
        let norm_pat = normalize_rel_path(pat);
        glob_matches(&norm_pat, &pkg.manifest_path)
            || glob_matches(&norm_pat, &sample_file)
            || (pkg.root != "." && (norm_pat == pkg.root || norm_pat.starts_with(&root_prefix)))
    })
}

fn fingerprint_file_list(
    root: &Path,
    files: &[String],
    cache: &mut FileFingerprintCache,
) -> String {
    let mut payload = String::new();
    for (rel, digest) in files
        .iter()
        .filter_map(|rel| cache.hash_file(root, rel).map(|d| (rel, d)))
    {
        payload.push_str(rel);
        payload.push('\0');
        payload.push_str(&digest);
        payload.push('\n');
    }
    encode_hex(&sha256(payload.as_bytes()))
}

impl WorkspaceGraph {
    #[must_use]
    pub fn discover(root: &Path) -> Self {
        let files = list_workspace_files(root);
        Self::discover_from_files(root, &files)
    }

    #[must_use]
    pub fn discover_from_files(root: &Path, files: &[String]) -> Self {
        let mut raws = Vec::new();
        let mut workspace_members = Vec::new();
        for rel in files {
            let file_name = rel.rsplit_once('/').map_or(rel.as_str(), |(_, n)| n);
            if !matches!(
                file_name,
                "Cargo.toml" | "pyproject.toml" | "package.json" | "go.mod"
            ) {
                continue;
            }
            let Ok(text) = fs::read_to_string(root.join(rel)) else {
                continue;
            };
            let pkg_root = parent_rel_root(rel);
            let parsed = match file_name {
                "Cargo.toml" => parse_cargo_manifest(rel, &pkg_root, &text, &mut workspace_members),
                "pyproject.toml" => {
                    parse_pyproject_manifest(rel, &pkg_root, &text, &mut workspace_members)
                }
                "package.json" => {
                    parse_package_json_manifest(rel, &pkg_root, &text, &mut workspace_members)
                }
                _ => parse_go_mod_manifest(rel, &pkg_root, &text),
            };
            if let Some(pkg) = parsed {
                raws.push(pkg);
            }
        }
        workspace_members.sort();
        workspace_members.dedup();
        Self {
            packages: resolve_raw_packages(raws),
            workspace_members,
        }
    }

    #[must_use]
    pub fn package_by_name(&self, name: &str) -> Option<&WorkspacePackage> {
        self.packages.iter().find(|p| p.name == name)
    }

    #[must_use]
    pub fn owner_packages(&self, rel_path: &str) -> Vec<&WorkspacePackage> {
        let norm = normalize_rel_path(rel_path);
        let mut matching: Vec<&WorkspacePackage> = self
            .packages
            .iter()
            .filter(|p| path_in_root(&norm, &p.root))
            .collect();
        if matching.is_empty() {
            return matching;
        }
        let max_depth = matching
            .iter()
            .map(|p| if p.root == "." { 0 } else { p.root.len() })
            .max()
            .unwrap_or(0);
        matching.retain(|p| {
            let depth = if p.root == "." { 0 } else { p.root.len() };
            depth == max_depth
        });
        matching
    }

    #[must_use]
    pub fn affected_packages(&self, changed_paths: &[String]) -> Vec<String> {
        let mut reverse: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for pkg in &self.packages {
            for dep in &pkg.dependencies {
                reverse
                    .entry(dep.as_str())
                    .or_default()
                    .push(pkg.name.as_str());
            }
        }
        let mut visited: BTreeSet<String> = BTreeSet::new();
        let mut queue: VecDeque<String> = VecDeque::new();
        for path in changed_paths {
            for owner in self.owner_packages(path) {
                if visited.insert(owner.name.clone()) {
                    queue.push_back(owner.name.clone());
                }
            }
        }
        while let Some(current) = queue.pop_front() {
            if let Some(dependents) = reverse.get(current.as_str()) {
                for dep in dependents {
                    if visited.insert((*dep).to_owned()) {
                        queue.push_back((*dep).to_owned());
                    }
                }
            }
        }
        visited.into_iter().collect()
    }

    #[must_use]
    pub fn transitive_dependencies(&self, pkg_name: &str) -> Vec<String> {
        let mut visited: BTreeSet<String> = BTreeSet::new();
        let mut queue: VecDeque<String> = VecDeque::new();
        if self.package_by_name(pkg_name).is_some() {
            visited.insert(pkg_name.to_owned());
            queue.push_back(pkg_name.to_owned());
        }
        while let Some(pkg) = queue.pop_front().and_then(|c| self.package_by_name(&c)) {
            for dep in &pkg.dependencies {
                if visited.insert(dep.clone()) {
                    queue.push_back(dep.clone());
                }
            }
        }
        visited.into_iter().collect()
    }

    #[must_use]
    pub fn affected_gates(&self, config: &RatchetConfig, changed_paths: &[String]) -> Vec<String> {
        if changed_paths.is_empty() {
            return Vec::new();
        }
        let norm_changed: Vec<String> = changed_paths
            .iter()
            .map(|p| normalize_rel_path(p))
            .collect();
        let affected_pkg_names: BTreeSet<String> =
            self.affected_packages(&norm_changed).into_iter().collect();
        let affected_pkgs: Vec<&WorkspacePackage> = self
            .packages
            .iter()
            .filter(|p| affected_pkg_names.contains(&p.name))
            .collect();

        let meta_changed = norm_changed
            .iter()
            .any(|p| p == CONFIG_FILENAME || JUSTFILE_NAMES.contains(&p.as_str()));

        let mut out = Vec::new();
        for gate in &config.gates {
            if meta_changed || gate.paths.is_empty() {
                out.push(gate.name.clone());
                continue;
            }
            let direct_match = norm_changed.iter().any(|changed| {
                gate.paths
                    .iter()
                    .any(|pat| glob_matches(&normalize_rel_path(pat), changed))
            });
            let pkg_match = affected_pkgs
                .iter()
                .any(|pkg| gate_overlaps_package(&gate.paths, pkg));
            if direct_match || pkg_match {
                out.push(gate.name.clone());
            }
        }
        out
    }

    #[must_use]
    pub fn package_fingerprints(
        &self,
        root: &Path,
        files: &[String],
        cache: &mut FileFingerprintCache,
    ) -> BTreeMap<String, String> {
        let mut per_pkg_files: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for pkg in &self.packages {
            per_pkg_files.insert(pkg.name.clone(), Vec::new());
        }
        for file in files {
            for owner in self.owner_packages(file) {
                per_pkg_files
                    .entry(owner.name.clone())
                    .or_default()
                    .push(file.clone());
            }
        }
        let mut out = BTreeMap::new();
        for (name, pkg_files) in per_pkg_files {
            out.insert(name, fingerprint_file_list(root, &pkg_files, cache));
        }
        out
    }

    #[must_use]
    pub fn repo_fingerprint(
        root: &Path,
        files: &[String],
        cache: &mut FileFingerprintCache,
    ) -> String {
        fingerprint_file_list(root, files, cache)
    }

    #[must_use]
    pub fn gate_fingerprint(
        &self,
        root: &Path,
        files: &[String],
        gate: &GateConfig,
        pkg_fingerprints: &BTreeMap<String, String>,
        repo_fp: &str,
        cache: &mut FileFingerprintCache,
    ) -> String {
        if gate.paths.is_empty() {
            return repo_fp.to_owned();
        }
        let mut related_pkgs = BTreeSet::new();
        for pkg in &self.packages {
            if gate_overlaps_package(&gate.paths, pkg) {
                for dep in self.transitive_dependencies(&pkg.name) {
                    related_pkgs.insert(dep);
                }
            }
        }
        let matched_files: Vec<String> = files
            .iter()
            .filter(|file| {
                gate.paths
                    .iter()
                    .any(|pat| glob_matches(&normalize_rel_path(pat), file))
            })
            .cloned()
            .collect();
        let mut payload = String::new();
        for (pkg_name, fp) in related_pkgs
            .iter()
            .filter_map(|n| pkg_fingerprints.get(n).map(|f| (n, f)))
        {
            payload.push_str("pkg:");
            payload.push_str(pkg_name);
            payload.push('=');
            payload.push_str(fp);
            payload.push('\n');
        }
        let files_fp = fingerprint_file_list(root, &matched_files, cache);
        payload.push_str("files:");
        payload.push_str(&files_fp);
        for meta_file in [CONFIG_FILENAME, "justfile", "Justfile", ".justfile"] {
            if let Some(digest) = cache.hash_file(root, meta_file) {
                payload.push_str("\nmeta:");
                payload.push_str(meta_file);
                payload.push('=');
                payload.push_str(&digest);
            }
        }
        encode_hex(&sha256(payload.as_bytes()))
    }

    #[must_use]
    pub fn to_json_value(&self) -> JsonValue {
        JsonValue::Object(vec![
            (
                String::from("packages"),
                JsonValue::Array(
                    self.packages
                        .iter()
                        .map(WorkspacePackage::to_json_value)
                        .collect(),
                ),
            ),
            (
                String::from("workspace_members"),
                JsonValue::Array(
                    self.workspace_members
                        .iter()
                        .cloned()
                        .map(JsonValue::Str)
                        .collect(),
                ),
            ),
        ])
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    use crate::config::RatchetConfig;

    use super::{
        Ecosystem, FileFingerprintCache, WorkspaceGraph, list_workspace_files, normalize_rel_path,
    };

    fn temp_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir =
            std::env::temp_dir().join(format!("ratchet-ws-{name}-{}-{nanos}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    fn write_file(root: &Path, rel: &str, content: &str) {
        let full = root.join(rel);
        let _ = full.parent().map(fs::create_dir_all);
        let _ = fs::write(full, content);
    }

    #[test]
    fn discovers_polyglot_workspace_across_all_four_ecosystems() {
        let dir = temp_dir("polyglot");
        write_file(
            &dir,
            "Cargo.toml",
            "[workspace]\nmembers = [\"crates/*\"]\n",
        );
        write_file(
            &dir,
            "crates/core/Cargo.toml",
            "[package]\nname = \"demo-core\"\nversion = \"0.1.0\"\n",
        );
        write_file(&dir, "crates/core/src/lib.rs", "pub fn a() {}\n");
        write_file(
            &dir,
            "crates/app/Cargo.toml",
            "[package]\nname = \"demo-app\"\nversion = \"0.1.0\"\n[dependencies]\nc = { package = \"demo-core\", path = \"../core\" }\next = { version = \"1.0\" }\nmissing = { path = \"../missing\" }\n[dev-dependencies]\nunused = \"1.0\"\n",
        );
        write_file(&dir, "crates/app/src/main.rs", "fn main() {}\n");
        write_file(
            &dir,
            "crates/sibling/Cargo.toml",
            "[package]\nname = \"demo-sibling\"\nversion = \"0.1.0\"\n[dependencies]\ndemo-core = { path = \"../core\" }\ndemo-app = { path = \"../app\" }\n",
        );
        write_file(&dir, "crates/sibling/src/lib.rs", "pub fn b() {}\n");

        write_file(
            &dir,
            "pyproject.toml",
            "[tool.uv.workspace]\nmembers = [\"py/*\"]\n",
        );
        write_file(
            &dir,
            "py/lib_a/pyproject.toml",
            "[project]\nname = \"Py__Lib.A\"\nversion = \"0.1.0\"\n",
        );
        write_file(&dir, "py/lib_a/mod.py", "X = 1\n");
        write_file(
            &dir,
            "py/svc/pyproject.toml",
            "[project]\nname = \"py-svc\"\ndependencies = [\"py-lib-a>=0.1\", \"requests\"]\n[project.optional-dependencies]\ndev = [\"py_lib_a[extra]\"]\n",
        );
        write_file(&dir, "py/svc/app.py", "Y = 2\n");

        write_file(
            &dir,
            "package.json",
            "{\"workspaces\":{\"packages\":[\"js/*\"]}}",
        );
        write_file(
            &dir,
            "js/ui/package.json",
            "{\"name\":\"@demo/ui\",\"dependencies\":{}}",
        );
        write_file(&dir, "js/ui/index.ts", "export const u = 1;\n");
        write_file(
            &dir,
            "js/web/package.json",
            "{\"name\":\"@demo/web\",\"dependencies\":{\"@demo/ui\":\"workspace:*\"},\"devDependencies\":{\"local\":\"file:../ui\"}}",
        );
        write_file(&dir, "js/web/index.ts", "export const w = 2;\n");

        write_file(&dir, "go/pkg/go.mod", "module example.com/pkg\n\ngo 1.22\n");
        write_file(&dir, "go/pkg/pkg.go", "package pkg\n");
        write_file(
            &dir,
            "go/cmd/go.mod",
            "module example.com/cmd\n\nrequire (\n\texample.com/pkg v0.0.0 // indirect\n)\n\nreplace example.com/pkg => ../pkg\n",
        );
        write_file(&dir, "go/cmd/main.go", "package main\n");

        write_file(
            &dir,
            "node_modules/fake/package.json",
            "{\"name\":\"ignored\"}",
        );
        write_file(
            &dir,
            "target/debug/Cargo.toml",
            "[package]\nname = \"ignored\"\n",
        );
        write_file(
            &dir,
            ".venv/lib/pyproject.toml",
            "[project]\nname = \"ignored\"\n",
        );
        write_file(&dir, ".ratchet/daemon-cache.json", "{}");

        let graph = WorkspaceGraph::discover(&dir);
        assert_eq!(graph.packages.len(), 9);
        assert!(!graph.workspace_members.len().eq(&0));

        let app = graph.package_by_name("demo-app");
        assert!(app.is_some());
        assert_eq!(
            app.map(|p| p.dependencies.clone()),
            Some(vec![String::from("demo-core")])
        );
        assert_eq!(app.map(|p| p.ecosystem.as_str()), Some("cargo"));

        let py_svc = graph.package_by_name("py-svc");
        assert_eq!(
            py_svc.map(|p| p.dependencies.clone()),
            Some(vec![String::from("Py__Lib.A")])
        );
        assert_eq!(py_svc.map(|p| p.ecosystem.as_str()), Some("python"));

        let web = graph.package_by_name("@demo/web");
        assert_eq!(
            web.map(|p| p.dependencies.clone()),
            Some(vec![String::from("@demo/ui")])
        );
        assert_eq!(web.map(|p| p.ecosystem.as_str()), Some("node"));

        let go_cmd = graph.package_by_name("example.com/cmd");
        assert_eq!(
            go_cmd.map(|p| p.dependencies.clone()),
            Some(vec![String::from("example.com/pkg")])
        );
        assert_eq!(go_cmd.map(|p| p.ecosystem.as_str()), Some("go"));

        assert_eq!(
            graph.affected_packages(&[
                String::from("crates/core/src/lib.rs"),
                String::from("crates/core/Cargo.toml"),
                String::from("crates/app/src/main.rs"),
            ]),
            vec![
                String::from("demo-app"),
                String::from("demo-core"),
                String::from("demo-sibling"),
            ]
        );
        assert_eq!(
            graph.affected_packages(&[String::from("crates/sibling/src/lib.rs")]),
            vec![String::from("demo-sibling")]
        );
        assert_eq!(
            graph.affected_packages(&[String::from("py/lib_a/mod.py")]),
            vec![String::from("Py__Lib.A"), String::from("py-svc")]
        );
        assert_eq!(
            graph.affected_packages(&[String::from("js/ui/index.ts")]),
            vec![String::from("@demo/ui"), String::from("@demo/web")]
        );
        assert_eq!(
            graph.affected_packages(&[String::from("go/pkg/pkg.go")]),
            vec![
                String::from("example.com/cmd"),
                String::from("example.com/pkg")
            ]
        );
        assert_eq!(
            graph.transitive_dependencies("demo-app"),
            vec![String::from("demo-app"), String::from("demo-core")]
        );
        assert_eq!(
            graph.transitive_dependencies("demo-sibling"),
            vec![
                String::from("demo-app"),
                String::from("demo-core"),
                String::from("demo-sibling"),
            ]
        );
        assert_eq!(graph.transitive_dependencies("missing").len(), 0);

        let json = graph.to_json_value().to_json();
        assert!(json.contains("\"demo-app\""));
        assert!(json.contains("\"ecosystem\":\"go\""));
        assert_eq!(Ecosystem::Cargo.as_str(), "cargo");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn selective_gate_invalidation_and_fingerprints_isolate_siblings()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_dir("selective");
        write_file(
            &dir,
            "crates/a/Cargo.toml",
            "[package]\nname = \"pkg-a\"\nversion = \"0.1.0\"\n",
        );
        write_file(&dir, "crates/a/src/lib.rs", "pub const A: u32 = 1;\n");
        write_file(
            &dir,
            "crates/b/Cargo.toml",
            "[package]\nname = \"pkg-b\"\nversion = \"0.1.0\"\n",
        );
        write_file(&dir, "crates/b/src/lib.rs", "pub const B: u32 = 1;\n");
        write_file(
            &dir,
            "crates/c/Cargo.toml",
            "[package]\nname = \"pkg-c\"\nversion = \"0.1.0\"\n[dependencies]\npkg-b = { path = \"../b\" }\n",
        );
        write_file(&dir, "crates/c/src/lib.rs", "pub const C: u32 = 1;\n");

        let config_text = r#"
[project]
name = "poly"
schema_version = 1

[[gate]]
name = "gate-a"
tier = "1"
command = "echo a"
paths = ["crates/a/**"]

[[gate]]
name = "gate-b"
tier = "1"
command = "echo b"
paths = ["crates/b/**"]

[[gate]]
name = "gate-c"
tier = "1"
command = "echo c"
paths = ["crates/c/**"]

[[gate]]
name = "repo-wide"
tier = "0"
command = "echo all"
"#;
        let cfg = RatchetConfig::parse(config_text)?;
        let files = list_workspace_files(&dir);
        let graph = WorkspaceGraph::discover_from_files(&dir, &files);
        assert_eq!(graph.affected_gates(&cfg, &[]).len(), 0);

        let affected = graph.affected_gates(&cfg, &[String::from("crates/b/src/lib.rs")]);
        assert!(affected.contains(&String::from("gate-b")));
        assert!(affected.contains(&String::from("gate-c")));
        assert!(affected.contains(&String::from("repo-wide")));
        assert!(!affected.contains(&String::from("gate-a")));

        let mut cache = FileFingerprintCache::new();
        assert!(cache.is_empty());
        let repo_fp1 = WorkspaceGraph::repo_fingerprint(&dir, &files, &mut cache);
        let pkg_fps1 = graph.package_fingerprints(&dir, &files, &mut cache);
        assert!(!cache.is_empty());
        let cached_count = cache.len();
        let alpha_before = graph.gate_fingerprint(
            &dir,
            &files,
            &cfg.gates[0],
            &pkg_fps1,
            &repo_fp1,
            &mut cache,
        );
        let beta_before = graph.gate_fingerprint(
            &dir,
            &files,
            &cfg.gates[1],
            &pkg_fps1,
            &repo_fp1,
            &mut cache,
        );
        let gamma_before = graph.gate_fingerprint(
            &dir,
            &files,
            &cfg.gates[2],
            &pkg_fps1,
            &repo_fp1,
            &mut cache,
        );
        let repo_gate_before = graph.gate_fingerprint(
            &dir,
            &files,
            &cfg.gates[3],
            &pkg_fps1,
            &repo_fp1,
            &mut cache,
        );
        assert_eq!(repo_gate_before, repo_fp1);
        assert_eq!(cache.len(), cached_count);

        write_file(&dir, "crates/b/src/lib.rs", "pub const B: u32 = 2;\n");
        let files2 = list_workspace_files(&dir);
        let live: BTreeSet<String> = files2.iter().cloned().collect();
        cache.prune(&live);
        let repo_fp2 = WorkspaceGraph::repo_fingerprint(&dir, &files2, &mut cache);
        let pkg_fps2 = graph.package_fingerprints(&dir, &files2, &mut cache);
        let alpha_after = graph.gate_fingerprint(
            &dir,
            &files2,
            &cfg.gates[0],
            &pkg_fps2,
            &repo_fp2,
            &mut cache,
        );
        let beta_after = graph.gate_fingerprint(
            &dir,
            &files2,
            &cfg.gates[1],
            &pkg_fps2,
            &repo_fp2,
            &mut cache,
        );
        let gamma_after = graph.gate_fingerprint(
            &dir,
            &files2,
            &cfg.gates[2],
            &pkg_fps2,
            &repo_fp2,
            &mut cache,
        );

        assert_eq!(alpha_before, alpha_after);
        assert_ne!(beta_before, beta_after);
        assert_ne!(gamma_before, gamma_after);
        assert_ne!(repo_fp1, repo_fp2);

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn handles_edge_cases_in_manifests_paths_and_go_mod() -> Result<(), Box<dyn std::error::Error>>
    {
        assert_eq!(normalize_rel_path("./a\\b/../c/"), "a/c");
        assert_eq!(normalize_rel_path("."), ".");
        assert_eq!(normalize_rel_path(""), ".");

        let dir = temp_dir("edges");
        write_file(&dir, "Cargo.toml", "[package]\nname = \"\"\n");
        write_file(&dir, "pyproject.toml", "[project]\nname = \"\"\n");
        write_file(
            &dir,
            "package.json",
            "{\"name\":\"\",\"workspaces\":[\"a\"]}",
        );
        write_file(
            &dir,
            "go.mod",
            "module example.com/root\nrequire example.com/sub v1.0.0\nreplace (\nexample.com/sub => ./sub\nexample.com/ext => example.com/other v1.0.0\nexample.com/empty =>\ninvalid_replace_line\n)\n",
        );
        write_file(&dir, "sub/go.mod", "module example.com/sub\n");
        write_file(&dir, "empty/go.mod", "// empty mod\n");
        write_file(&dir, "bad/package.json", "{invalid");
        write_file(&dir, "root.txt", "hello");
        #[cfg(unix)]
        {
            let _ = std::os::unix::fs::symlink(dir.join("root.txt"), dir.join("link.txt"));
        }

        let files = list_workspace_files(&dir);
        assert!(!files.contains(&String::from("link.txt")));
        let graph = WorkspaceGraph::discover_from_files(&dir, &files);
        assert_eq!(graph.packages.len(), 2);
        let root_pkg = graph.package_by_name("example.com/root");
        assert_eq!(
            root_pkg.map(|p| p.dependencies.clone()),
            Some(vec![String::from("example.com/sub")])
        );
        assert_eq!(graph.owner_packages("root.txt").len(), 1);

        let empty_graph = WorkspaceGraph::default();
        assert_eq!(empty_graph.owner_packages("anything.txt").len(), 0);

        let mut cache = FileFingerprintCache::new();
        assert!(cache.hash_file(&dir, "does-not-exist.txt").is_none());

        let missing = dir.join("nonexistent-dir");
        assert_eq!(list_workspace_files(&missing).len(), 0);

        let missing_manifest =
            WorkspaceGraph::discover_from_files(&dir, &[String::from("missing/Cargo.toml")]);
        assert_eq!(missing_manifest.packages.len(), 0);

        let root_toml = "[project]\nname = \"r\"\nschema_version = 1\n[[gate]]\nname = \"g\"\ntier = \"0\"\ncommand = \"true\"\npaths = [\"go.mod\"]\n";
        let root_cfg = RatchetConfig::parse(root_toml)?;
        assert_eq!(
            graph.affected_gates(&root_cfg, &[String::from("root.txt")]),
            vec![String::from("g")]
        );

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn ignores_cache_build_metadata_dirs_snapshots_and_tsbuildinfo_files() {
        let dir = temp_dir("ignores");
        write_file(&dir, "src/lib.rs", "pub fn ok() {}\n");
        write_file(&dir, ".ratchet/daemon-cache.json", "{}\n");
        write_file(&dir, ".git/index", "x");
        write_file(&dir, "target/debug/app", "x");
        write_file(&dir, "node_modules/pkg/index.js", "x");
        write_file(&dir, ".venv/lib/a.py", "x");
        write_file(&dir, "venv/lib/b.py", "x");
        write_file(&dir, ".ruff_cache/0.1/entry", "x");
        write_file(&dir, ".pytest_cache/v/cache/lastfailed", "{}");
        write_file(&dir, ".mypy_cache/3.12/mod.json", "{}");
        write_file(&dir, ".hypothesis/examples/abc", "x");
        write_file(&dir, "pkg/__pycache__/mod.pyc", "x");
        write_file(&dir, "coverage/lcov.info", "x");
        write_file(&dir, "dist/bundle.js", "x");
        write_file(&dir, "build/out.o", "x");
        write_file(&dir, ".impeccable/comp.png", "x");
        write_file(&dir, "quality/snapshots/ruff.toml", "x");
        write_file(&dir, "quality/thresholds.toml", "min = 100\n");
        write_file(&dir, "web/tsconfig.tsbuildinfo", "{}");

        let files = list_workspace_files(&dir);
        assert_eq!(
            files,
            vec![
                String::from("quality/thresholds.toml"),
                String::from("src/lib.rs"),
            ]
        );
        assert!(super::is_ignored_workspace_path(".ruff_cache/foo"));
        assert!(super::is_ignored_workspace_path("quality/snapshots"));
        assert!(super::is_ignored_workspace_path(
            "quality/snapshots/tool.json"
        ));
        assert!(super::is_ignored_workspace_path("app.tsbuildinfo"));
        assert!(!super::is_ignored_workspace_path("src/lib.rs"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ignores_extended_build_dirs_and_root_gitignore_entries() {
        let dir = temp_dir("gitignore-and-extended");
        write_file(
            &dir,
            ".gitignore",
            "# comment\n\n!keep.txt\n/\n/anchored_out/\ncustom_gen/\n*.log\nsub/ignored_dir/\n",
        );
        write_file(&dir, "src/lib.rs", "pub fn ok() {}\n");
        write_file(&dir, "sub/anchored_out/keep.rs", "pub fn keep() {}\n");
        write_file(&dir, "anchored_out/drop.rs", "drop\n");
        write_file(&dir, "custom_gen/a.rs", "drop\n");
        write_file(&dir, "nested/custom_gen/b.rs", "drop\n");
        write_file(&dir, "app.log", "drop\n");
        write_file(&dir, "sub/ignored_dir/c.rs", "drop\n");
        for skipped in [
            ".next/cache/a",
            ".turbo/a",
            ".worktrees/a/src/lib.rs",
            ".claude/settings.json",
            "mutants.out/log.txt",
            ".cache/x",
            "htmlcov/index.html",
            ".scratch/tmp.txt",
            "vendor/pkg/a.go",
            ".dart_tool/package_config.json",
            ".gradle/cache.bin",
            "out/app.js",
        ] {
            write_file(&dir, skipped, "x");
        }

        let files = list_workspace_files(&dir);
        assert_eq!(
            files,
            vec![
                String::from(".gitignore"),
                String::from("src/lib.rs"),
                String::from("sub/anchored_out/keep.rs"),
            ]
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn gitignore_meta_walk_and_effective_command_hash_invalidate_on_config_and_justfile_edits()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_dir("meta-and-hash");
        assert_eq!(super::load_gitignore_ignores(&dir), Vec::<String>::new());

        write_file(&dir, ".gitignore", "/root_*.tmp\nsub/*/drop\n");
        write_file(&dir, "root_a.tmp", "skip");
        write_file(&dir, "sub/x/drop", "skip");
        write_file(&dir, "src/lib.rs", "pub fn x() {}\n");
        write_file(&dir, "justfile", "lint:\n\techo v1\n");
        write_file(
            &dir,
            "ratchet.toml",
            "[project]\nname = \"demo\"\nschema_version = 1\n\n[[gate]]\nname = \"g\"\ntier = \"0\"\ncommand = \"just lint\"\npaths = [\"src/**\"]\n",
        );

        let patterns = super::load_gitignore_ignores(&dir);
        assert_eq!(
            patterns,
            vec![String::from("/root_*.tmp"), String::from("sub/*/drop")]
        );
        let meta = super::list_workspace_files_with_meta(&dir);
        assert!(meta.contains_key("src/lib.rs"));
        assert!(!meta.contains_key("root_a.tmp"));
        assert!(!meta.contains_key("sub/x/drop"));
        assert_eq!(meta.get("src/lib.rs").map(|&(_, len)| len), Some(14));

        let mut cache = FileFingerprintCache::new();
        let h_just_1 = super::effective_command_hash(&dir, "just lint", &mut cache);
        let h_echo_1 = super::effective_command_hash(&dir, "echo justfile", &mut cache);
        assert_ne!(h_just_1, h_echo_1);

        let cfg = RatchetConfig::load(&dir.join("ratchet.toml"))?;
        let files = list_workspace_files(&dir);
        let graph = WorkspaceGraph::discover_from_files(&dir, &files);
        let repo_fp = WorkspaceGraph::repo_fingerprint(&dir, &files, &mut cache);
        let pkg_fps = graph.package_fingerprints(&dir, &files, &mut cache);
        let gate_fp_1 =
            graph.gate_fingerprint(&dir, &files, &cfg.gates[0], &pkg_fps, &repo_fp, &mut cache);

        assert_eq!(
            graph.affected_gates(&cfg, &[String::from("justfile")]),
            vec![String::from("g")]
        );
        assert_eq!(
            graph.affected_gates(&cfg, &[String::from("ratchet.toml")]),
            vec![String::from("g")]
        );

        write_file(&dir, "justfile", "lint:\n\techo v2-changed\n");
        let h_just_2 = super::effective_command_hash(&dir, "just lint", &mut cache);
        let h_echo_2 = super::effective_command_hash(&dir, "echo justfile", &mut cache);
        let gate_fp_2 =
            graph.gate_fingerprint(&dir, &files, &cfg.gates[0], &pkg_fps, &repo_fp, &mut cache);
        assert_ne!(h_just_1, h_just_2);
        assert_eq!(h_echo_1, h_echo_2);
        assert_ne!(gate_fp_1, gate_fp_2);

        write_file(
            &dir,
            "ratchet.toml",
            "[project]\nname = \"demo-v2\"\nschema_version = 1\n\n[[gate]]\nname = \"g\"\ntier = \"0\"\ncommand = \"just lint\"\npaths = [\"src/**\"]\n",
        );
        let h_just_3 = super::effective_command_hash(&dir, "just lint", &mut cache);
        let h_echo_3 = super::effective_command_hash(&dir, "echo justfile", &mut cache);
        assert_ne!(h_just_2, h_just_3);
        assert_ne!(h_echo_2, h_echo_3);

        let _ = fs::remove_file(dir.join("ratchet.toml"));
        let h_no_cfg = super::effective_command_hash(&dir, "echo justfile", &mut cache);
        assert_ne!(h_echo_3, h_no_cfg);

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }
}
