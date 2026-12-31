use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::config::{CONFIG_FILENAME, GateConfig, RatchetConfig, glob_matches};
use crate::crypto::{encode_hex, sha256};
use crate::git::{find_repo_root, git_dirs, git_output, read_head, resolve_ref};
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
pub const TRACKED_COMPILATION_ENV_VARS: [&str; 5] = [
    "RUSTFLAGS",
    "CARGO_PROFILE_DEV_DEBUG",
    "CARGO_PROFILE_TEST_DEBUG",
    "CARGO_TARGET_DIR",
    "SQLX_OFFLINE",
];
const JUSTFILE_NAMES: [&str; 3] = ["justfile", "Justfile", ".justfile"];
const ROOT_NODE_EXCLUDED_DIRS: [&str; 5] = ["docs", "formal", "quality", "crates", "db"];
const ROOT_NODE_EXACT_FILES: [&str; 10] = [
    "package.json",
    "pnpm-lock.yaml",
    "pnpm-workspace.yaml",
    "package-lock.json",
    "yarn.lock",
    "bun.lock",
    "bun.lockb",
    "biome.json",
    "biome.jsonc",
    "index.html",
];
const ROOT_NODE_WEB_EXTS: [&str; 8] = ["ts", "tsx", "js", "jsx", "mjs", "cjs", "css", "html"];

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
    has_root_src_cargo: bool,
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

pub fn push_framed(buf: &mut Vec<u8>, tag: &str, value: &[u8]) {
    buf.extend_from_slice(&(tag.len() as u64).to_le_bytes());
    buf.extend_from_slice(tag.as_bytes());
    buf.extend_from_slice(&(value.len() as u64).to_le_bytes());
    buf.extend_from_slice(value);
}

#[must_use]
pub fn resolve_git_common_dir(repo_root: &Path) -> Option<PathBuf> {
    if let Some(dirs) = git_dirs(repo_root) {
        return Some(dirs.common_dir);
    }
    if !repo_root.join(CONFIG_FILENAME).is_file() {
        return find_repo_root(repo_root)
            .and_then(|r| git_dirs(&r))
            .map(|d| d.common_dir);
    }
    None
}

fn pnpm_biome_platform_suffix(os: &str, arch: &str) -> Option<&'static str> {
    match (os, arch) {
        ("linux", "x86_64") => Some("cli-linux-x64"),
        ("linux", "aarch64") => Some("cli-linux-arm64"),
        ("macos", "aarch64") => Some("cli-darwin-arm64"),
        ("macos", "x86_64") => Some("cli-darwin-x64"),
        _ => None,
    }
}

fn find_pnpm_native_biome(pnpm_dir: &Path) -> Option<PathBuf> {
    let suffix = pnpm_biome_platform_suffix(std::env::consts::OS, std::env::consts::ARCH)?;
    let prefix = format!("@biomejs+{suffix}@");
    let entries = fs::read_dir(pnpm_dir).ok()?;
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(&prefix))
        .map(|e| e.path())
        .collect();
    dirs.sort();
    dirs.pop()
        .map(|pkg_dir| {
            pkg_dir
                .join("node_modules")
                .join("@biomejs")
                .join(suffix)
                .join("biome")
        })
        .filter(|bin| bin.is_file())
}

#[must_use]
pub fn resolve_node_tool_binary(repo_root: &Path, tool: &str) -> Option<PathBuf> {
    if tool.is_empty() || tool.contains('/') || tool.contains('\\') {
        return None;
    }
    if tool == "biome"
        && let Some(native) = find_pnpm_native_biome(&repo_root.join("node_modules/.pnpm"))
    {
        return Some(native);
    }
    let bin = repo_root.join("node_modules/.bin").join(tool);
    bin.is_file().then_some(bin)
}

#[must_use]
pub fn resolve_local_or_path_tool(repo_root: &Path, tool: &str) -> Option<PathBuf> {
    if tool.is_empty() {
        return None;
    }
    if tool.contains('/') || tool.contains('\\') {
        let p = Path::new(tool);
        let candidate = if p.is_absolute() {
            p.to_path_buf()
        } else {
            repo_root.join(p)
        };
        return candidate.is_file().then_some(candidate);
    }
    if let Some(local) = resolve_node_tool_binary(repo_root, tool) {
        return Some(local);
    }
    let path_env = std::env::var_os("PATH")?;
    std::env::split_paths(&path_env)
        .map(|dir| dir.join(tool))
        .find(|candidate| candidate.is_file())
}

#[must_use]
pub fn tool_stat_stamp(path: &Path) -> Option<(u64, u128)> {
    let meta = fs::metadata(path).ok()?;
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    Some((meta.len(), mtime_ns))
}

fn extract_command_tools(command: &str) -> Vec<String> {
    let mut tools = Vec::new();
    let tokens: Vec<&str> = command
        .split(|c: char| c.is_ascii_whitespace() || matches!(c, ';' | '&' | '|' | '(' | ')'))
        .filter(|t| !t.is_empty())
        .collect();
    let mut idx = 0usize;
    while idx < tokens.len() {
        let tok = tokens[idx];
        if tok == "env" || tok == "export" || tok.contains('=') || tok.starts_with('-') {
            idx += 1;
            continue;
        }
        tools.push(tok.to_owned());
        if (tok == "pnpm" || tok.ends_with("/pnpm"))
            && tokens.get(idx + 1) == Some(&"exec")
            && let Some(&sub) = tokens.get(idx + 2)
            && !sub.starts_with('-')
        {
            tools.push(sub.to_owned());
        } else if (tok == "npx" || tok.ends_with("/npx"))
            && let Some(&sub) = tokens.get(idx + 1)
            && !sub.starts_with('-')
        {
            tools.push(sub.to_owned());
        }
        break;
    }
    tools.sort();
    tools.dedup();
    tools
}

fn command_references_just(command: &str) -> bool {
    command
        .split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '/' | '.')))
        .any(|tok| tok == "just" || tok.ends_with("/just"))
}

#[must_use]
pub fn effective_command_hash_with_env(
    repo_root: &Path,
    command: &str,
    file_cache: &mut FileFingerprintCache,
    env_lookup: &dyn Fn(&str) -> Option<String>,
) -> String {
    let mut buf = Vec::new();
    push_framed(&mut buf, "schema", b"ratchet-cache-key-v2");
    push_framed(&mut buf, "cmd", command.as_bytes());
    if let Some(cfg_digest) = file_cache.hash_file(repo_root, CONFIG_FILENAME) {
        push_framed(&mut buf, "cfg", cfg_digest.as_bytes());
    } else {
        push_framed(&mut buf, "cfg", b"none");
    }
    if command_references_just(command) {
        for candidate in JUSTFILE_NAMES {
            if let Some(just_digest) = file_cache.hash_file(repo_root, candidate) {
                let tag = format!("just:{candidate}");
                push_framed(&mut buf, &tag, just_digest.as_bytes());
            }
        }
    }
    for env_name in TRACKED_COMPILATION_ENV_VARS {
        let tag = format!("env:{env_name}");
        match env_lookup(env_name) {
            Some(val) => {
                let mut v = Vec::with_capacity(4 + val.len());
                v.extend_from_slice(b"set:");
                v.extend_from_slice(val.as_bytes());
                push_framed(&mut buf, &tag, &v);
            }
            None => push_framed(&mut buf, &tag, b"unset"),
        }
    }
    for tool in extract_command_tools(command) {
        let tag = format!("tool:{tool}");
        if let Some(resolved) = resolve_local_or_path_tool(repo_root, &tool)
            && let Some((size, mtime_ns)) = tool_stat_stamp(&resolved)
        {
            let stamp = format!("{size}:{mtime_ns}");
            push_framed(&mut buf, &tag, stamp.as_bytes());
        } else {
            push_framed(&mut buf, &tag, b"missing");
        }
    }
    encode_hex(&sha256(&buf))
}

#[must_use]
pub fn effective_command_hash(
    repo_root: &Path,
    command: &str,
    file_cache: &mut FileFingerprintCache,
) -> String {
    effective_command_hash_with_env(repo_root, command, file_cache, &|name| {
        std::env::var(name).ok()
    })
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

#[must_use]
pub fn root_node_owns_path(rel_path: &str, cargo_owns_root_src: bool) -> bool {
    let norm = normalize_rel_path(rel_path);
    if norm == "." {
        return false;
    }
    let top = norm.split('/').next().unwrap_or("");
    if ROOT_NODE_EXCLUDED_DIRS.contains(&top) {
        return false;
    }
    let file_name = norm.rsplit('/').next().unwrap_or(&norm);
    let ext_lower = Path::new(file_name)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    if matches!(ext_lower.as_deref(), Some("md" | "toml" | "rs")) {
        return false;
    }
    if ROOT_NODE_EXACT_FILES.contains(&norm.as_str()) {
        return true;
    }
    if !norm.contains('/')
        && ((file_name.starts_with("tsconfig") && ext_lower.as_deref() == Some("json"))
            || file_name.starts_with("eslint")
            || file_name.starts_with(".eslint")
            || file_name.starts_with("vite.config.")
            || file_name.starts_with("vitest.config."))
    {
        return true;
    }
    if norm.contains('/')
        && (matches!(top, "web" | "app" | "frontend") || (top == "src" && !cargo_owns_root_src))
    {
        return true;
    }
    ext_lower
        .as_deref()
        .is_some_and(|ext| ROOT_NODE_WEB_EXTS.contains(&ext))
}

fn path_in_root(rel_path: &str, pkg_root: &str) -> bool {
    if pkg_root == "." {
        true
    } else {
        rel_path == pkg_root || rel_path.starts_with(&format!("{pkg_root}/"))
    }
}

const fn ecosystem_sample_rel(ecosystem: Ecosystem) -> &'static str {
    match ecosystem {
        Ecosystem::Cargo => "src/lib.rs",
        Ecosystem::Python => "mod.py",
        Ecosystem::Node => "index.ts",
        Ecosystem::Go => "main.go",
    }
}

fn package_sample_files(pkg: &WorkspacePackage, has_root_src_cargo: bool) -> Vec<String> {
    if pkg.root == "." {
        if pkg.ecosystem == Ecosystem::Node {
            let mut samples = vec![
                pkg.manifest_path.clone(),
                String::from("index.ts"),
                String::from("web/index.ts"),
                String::from("app/index.ts"),
                String::from("frontend/index.ts"),
                String::from("src/web/index.ts"),
            ];
            if !has_root_src_cargo {
                samples.push(String::from("src/index.ts"));
            }
            samples
        } else {
            vec![
                pkg.manifest_path.clone(),
                String::from(ecosystem_sample_rel(pkg.ecosystem)),
            ]
        }
    } else {
        vec![
            pkg.manifest_path.clone(),
            format!("{}/file", pkg.root),
            format!("{}/{}", pkg.root, ecosystem_sample_rel(pkg.ecosystem)),
        ]
    }
}

fn gate_overlaps_package(
    gate_paths: &[String],
    pkg: &WorkspacePackage,
    has_root_src_cargo: bool,
) -> bool {
    let root_prefix = format!("{}/", pkg.root);
    let samples = package_sample_files(pkg, has_root_src_cargo);
    gate_paths.iter().any(|pat| {
        let norm_pat = normalize_rel_path(pat);
        samples.iter().any(|s| glob_matches(&norm_pat, s))
            || (pkg.root != "." && (norm_pat == pkg.root || norm_pat.starts_with(&root_prefix)))
    })
}

fn is_worktree_diff_git_state_gate(gate: &GateConfig) -> bool {
    matches!(
        gate.name.as_str(),
        "markers" | "suppressions" | "guard-diff" | "change-size" | "ratchet-lowered"
    ) || [
        "gate markers",
        "gate suppressions",
        "gate guard-diff",
        "gate change-size",
        "gate ratchet-lowered",
    ]
    .iter()
    .any(|needle| gate.command.contains(needle))
}

fn worktree_dirty_fingerprint(root: &Path, cache: &mut FileFingerprintCache) -> Option<String> {
    git_dirs(root)?;
    let raw = git_output(root, &["status", "--porcelain", "-z"])?;
    let mut buf = Vec::new();
    push_framed(&mut buf, "status_z", raw.as_bytes());
    let mut tokens = raw.split('\0').filter(|s| !s.is_empty());
    while let Some(entry) = tokens.next() {
        let status = entry.get(..2).unwrap_or("");
        let rel = entry.get(3..).unwrap_or("");
        if status.bytes().any(|b| matches!(b, b'R' | b'C')) {
            let _ = tokens.next();
        }
        if !rel.is_empty()
            && let Some(digest) = cache.hash_file(root, rel)
        {
            push_framed(&mut buf, rel, digest.as_bytes());
        }
    }
    Some(encode_hex(&sha256(&buf)))
}

#[must_use]
pub fn is_git_state_gate(gate: &GateConfig) -> bool {
    matches!(
        gate.name.as_str(),
        "commits"
            | "markers"
            | "markers-staged"
            | "suppressions"
            | "suppressions-staged"
            | "guard-diff"
            | "change-size"
            | "secrets-staged"
            | "ratchet-lowered"
    ) || [
        "gate commits",
        "gate markers",
        "gate suppressions",
        "gate guard-diff",
        "gate change-size",
        "gate ratchet-lowered",
    ]
    .iter()
    .any(|needle| gate.command.contains(needle))
}

fn parse_dirc_index_logical_digest(bytes: &[u8]) -> Option<String> {
    if bytes.len() < 12 || bytes.get(0..4) != Some(b"DIRC") {
        return None;
    }
    let version = u32::from_be_bytes(bytes.get(4..8)?.try_into().ok()?);
    if !matches!(version, 2 | 3) {
        return None;
    }
    let count = u32::from_be_bytes(bytes.get(8..12)?.try_into().ok()?);
    let mut offset = 12usize;
    let mut buf = Vec::new();
    push_framed(&mut buf, "dirc_count", &count.to_be_bytes());
    for _ in 0..count {
        let mode = bytes.get(offset + 24..offset + 28)?;
        let size = bytes.get(offset + 36..offset + 40)?;
        let oid = bytes.get(offset + 40..offset + 60)?;
        let flags = u16::from_be_bytes(bytes.get(offset + 60..offset + 62)?.try_into().ok()?);
        let name_start = if (flags & 0x4000) != 0 {
            offset + 64
        } else {
            offset + 62
        };
        let rel_nul = bytes.get(name_start..)?.iter().position(|&b| b == 0)?;
        let nul_pos = name_start + rel_nul;
        let path = bytes.get(name_start..nul_pos)?;
        let stage = (flags >> 12) & 0x3;
        let mut entry = Vec::with_capacity(26 + path.len());
        entry.extend_from_slice(mode);
        entry.extend_from_slice(size);
        entry.extend_from_slice(oid);
        entry.extend_from_slice(&stage.to_be_bytes());
        push_framed(&mut buf, &String::from_utf8_lossy(path), &entry);
        let unpadded = (nul_pos + 1) - offset;
        offset = offset.checked_add((unpadded + 7) & !7)?;
    }
    Some(encode_hex(&sha256(&buf)))
}

#[must_use]
pub fn git_state_fingerprint(root: &Path) -> Option<String> {
    let dirs = git_dirs(root)?;
    let (git_dir, common_dir) = (dirs.git_dir, dirs.common_dir);
    let head_raw = fs::read_to_string(git_dir.join("HEAD")).unwrap_or_default();
    let resolved_oid = match read_head(&git_dir) {
        Some(crate::git::HeadState::Symbolic(ref r)) => {
            resolve_ref(&git_dir, &common_dir, r).unwrap_or_default()
        }
        Some(crate::git::HeadState::Detached(oid)) => oid,
        None => String::new(),
    };
    let subject = git_output(root, &["log", "-1", "--format=%s", "HEAD"])
        .map(|s| s.trim().to_owned())
        .or_else(|| {
            fs::read_to_string(git_dir.join("COMMIT_EDITMSG"))
                .ok()
                .map(|s| s.lines().next().unwrap_or("").trim().to_owned())
        })
        .unwrap_or_default();
    let index_digest = fs::read(git_dir.join("index"))
        .ok()
        .map(|b| parse_dirc_index_logical_digest(&b).unwrap_or_else(|| encode_hex(&sha256(&b))))
        .unwrap_or_default();
    if head_raw.is_empty() && resolved_oid.is_empty() && index_digest.is_empty() {
        return None;
    }
    let mut buf = Vec::new();
    if resolved_oid.is_empty() {
        push_framed(&mut buf, "head_raw", head_raw.trim().as_bytes());
    } else {
        push_framed(&mut buf, "head_oid", resolved_oid.as_bytes());
    }
    push_framed(&mut buf, "subject", subject.as_bytes());
    push_framed(&mut buf, "index", index_digest.as_bytes());
    Some(encode_hex(&sha256(&buf)))
}

fn fingerprint_file_list(
    root: &Path,
    files: &[String],
    cache: &mut FileFingerprintCache,
) -> String {
    let mut buf = Vec::new();
    for (rel, digest) in files
        .iter()
        .filter_map(|rel| cache.hash_file(root, rel).map(|d| (rel, d)))
    {
        push_framed(&mut buf, rel, digest.as_bytes());
    }
    encode_hex(&sha256(&buf))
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
        let mut has_src_cargo_toml = false;
        for rel in files {
            if rel == "src/Cargo.toml" {
                has_src_cargo_toml = true;
            }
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
        let packages = resolve_raw_packages(raws);
        let has_root_src_cargo = has_src_cargo_toml
            || packages
                .iter()
                .any(|p| p.ecosystem == Ecosystem::Cargo && matches!(p.root.as_str(), "." | "src"));
        Self {
            packages,
            workspace_members,
            has_root_src_cargo,
        }
    }

    #[must_use]
    pub fn package_by_name(&self, name: &str) -> Option<&WorkspacePackage> {
        self.packages.iter().find(|p| p.name == name)
    }

    fn package_owns_path(&self, pkg: &WorkspacePackage, norm_rel_path: &str) -> bool {
        if pkg.root == "." && pkg.ecosystem == Ecosystem::Node {
            root_node_owns_path(norm_rel_path, self.has_root_src_cargo)
        } else {
            path_in_root(norm_rel_path, &pkg.root)
        }
    }

    #[must_use]
    pub fn owner_packages(&self, rel_path: &str) -> Vec<&WorkspacePackage> {
        let norm = normalize_rel_path(rel_path);
        let mut matching: Vec<&WorkspacePackage> = self
            .packages
            .iter()
            .filter(|p| self.package_owns_path(p, &norm))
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
                .any(|pkg| gate_overlaps_package(&gate.paths, pkg, self.has_root_src_cargo));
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
        let worktree_diff = is_worktree_diff_git_state_gate(gate);
        let git_state = is_git_state_gate(gate)
            .then(|| git_state_fingerprint(root))
            .flatten();
        let worktree_dirty = worktree_diff
            .then(|| worktree_dirty_fingerprint(root, cache))
            .flatten();
        if gate.paths.is_empty() {
            if let Some(gs) = git_state {
                let mut buf = Vec::new();
                push_framed(&mut buf, "repo_fp", repo_fp.as_bytes());
                push_framed(&mut buf, "git_state", gs.as_bytes());
                if let Some(wd) = worktree_dirty {
                    push_framed(&mut buf, "worktree_dirty", wd.as_bytes());
                }
                return encode_hex(&sha256(&buf));
            }
            return repo_fp.to_owned();
        }
        let mut related_pkgs = BTreeSet::new();
        for pkg in &self.packages {
            if gate_overlaps_package(&gate.paths, pkg, self.has_root_src_cargo) {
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
        let mut buf = Vec::new();
        for (pkg_name, fp) in related_pkgs
            .iter()
            .filter_map(|n| pkg_fingerprints.get(n).map(|f| (n, f)))
        {
            let tag = format!("pkg:{pkg_name}");
            push_framed(&mut buf, &tag, fp.as_bytes());
        }
        let files_fp = fingerprint_file_list(root, &matched_files, cache);
        push_framed(&mut buf, "files", files_fp.as_bytes());
        for meta_file in [CONFIG_FILENAME, "justfile", "Justfile", ".justfile"] {
            if let Some(digest) = cache.hash_file(root, meta_file) {
                let tag = format!("meta:{meta_file}");
                push_framed(&mut buf, &tag, digest.as_bytes());
            }
        }
        if worktree_diff {
            push_framed(&mut buf, "repo_fp", repo_fp.as_bytes());
        }
        if let Some(gs) = git_state {
            push_framed(&mut buf, "git_state", gs.as_bytes());
        }
        if let Some(wd) = worktree_dirty {
            push_framed(&mut buf, "worktree_dirty", wd.as_bytes());
        }
        encode_hex(&sha256(&buf))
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

    #[test]
    fn root_node_package_owns_only_web_files_and_never_docs_formal_quality_crates_or_md() {
        let dir = temp_dir("root-node-scope");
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
        write_file(&dir, "crates/core/src/lib.rs", "pub fn ok() {}\n");
        write_file(
            &dir,
            "package.json",
            "{\"name\":\"root-web\",\"dependencies\":{}}",
        );
        write_file(&dir, "tsconfig.base.json", "{}\n");
        write_file(&dir, "eslint.config.mjs", "export default [];\n");
        write_file(&dir, "vite.config.ts", "export default {};\n");
        write_file(&dir, "biome.json", "{}\n");
        write_file(&dir, "index.html", "<html></html>\n");
        write_file(&dir, "src/web/App.tsx", "export const App = 1;\n");
        write_file(&dir, "web/style.css", "body {}\n");
        write_file(&dir, "app/main.js", "const a = 1;\n");
        write_file(&dir, "frontend/view.jsx", "export const V = 1;\n");
        write_file(&dir, "docs/guide.md", "# Guide\n");
        write_file(&dir, "formal/spec.tla", "---- MODULE spec ----\n");
        write_file(&dir, "quality/thresholds.toml", "[cov]\nmin = 100\n");
        write_file(&dir, "db/001.sql", "SELECT 1;\n");
        write_file(&dir, "README.md", "# Readme\n");

        let files = list_workspace_files(&dir);
        let graph = WorkspaceGraph::discover_from_files(&dir, &files);
        assert_eq!(graph.packages.len(), 2);

        for owned in [
            "package.json",
            "tsconfig.base.json",
            "eslint.config.mjs",
            "vite.config.ts",
            "biome.json",
            "index.html",
            "src/web/App.tsx",
            "web/style.css",
            "app/main.js",
            "frontend/view.jsx",
        ] {
            let owners = graph.owner_packages(owned);
            assert_eq!(
                owners.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
                vec!["root-web"],
                "expected root-web to own {owned}"
            );
        }

        for unowned in [
            ".",
            "docs/guide.md",
            "formal/spec.tla",
            "quality/thresholds.toml",
            "db/001.sql",
            "README.md",
            "Cargo.toml",
            "scripts/check.py",
        ] {
            assert!(
                graph.owner_packages(unowned).is_empty(),
                "expected no package owner for {unowned}"
            );
        }
        assert_eq!(
            graph
                .owner_packages("crates/core/src/lib.rs")
                .iter()
                .map(|p| p.name.as_str())
                .collect::<Vec<_>>(),
            vec!["demo-core"]
        );

        let cfg = RatchetConfig::parse(
            "[project]\nname = \"p\"\nschema_version = 1\n\
             [[gate]]\nname = \"rust-lint\"\ntier = \"0\"\ncommand = \"cargo clippy\"\npaths = [\"Cargo.toml\", \"crates/*/Cargo.toml\", \"package.json\"]\n",
        )
        .unwrap_or_default();
        let mut cache = FileFingerprintCache::new();
        let repo_fp1 = WorkspaceGraph::repo_fingerprint(&dir, &files, &mut cache);
        let pkg_fps1 = graph.package_fingerprints(&dir, &files, &mut cache);
        let gfp1 = graph.gate_fingerprint(
            &dir,
            &files,
            &cfg.gates[0],
            &pkg_fps1,
            &repo_fp1,
            &mut cache,
        );

        write_file(&dir, "docs/guide.md", "# Updated Guide\n");
        let files2 = list_workspace_files(&dir);
        let repo_fp2 = WorkspaceGraph::repo_fingerprint(&dir, &files2, &mut cache);
        let pkg_fps2 = graph.package_fingerprints(&dir, &files2, &mut cache);
        let gfp2 = graph.gate_fingerprint(
            &dir,
            &files2,
            &cfg.gates[0],
            &pkg_fps2,
            &repo_fp2,
            &mut cache,
        );
        assert_eq!(gfp1, gfp2);
        assert_eq!(
            graph.affected_gates(&cfg, &[String::from("docs/guide.md")]),
            Vec::<String>::new()
        );

        assert!(!super::root_node_owns_path("src/data.json", true));
        assert!(super::root_node_owns_path("src/data.json", false));

        let src_cargo_dir = temp_dir("src-cargo-root");
        write_file(&src_cargo_dir, "src/Cargo.toml", "[workspace]\n");
        write_file(
            &src_cargo_dir,
            "package.json",
            "{\"name\":\"w\",\"dependencies\":{}}",
        );
        let sc_files = list_workspace_files(&src_cargo_dir);
        let sc_graph = WorkspaceGraph::discover_from_files(&src_cargo_dir, &sc_files);
        assert_eq!(sc_graph.owner_packages("src/data.json").len(), 0);

        let _ = fs::remove_dir_all(&src_cargo_dir);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn git_common_dir_and_git_state_gates_invalidate_cleanly()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_dir("git-state-gates");
        let run_git = |cwd: &Path, args: &[&str]| {
            let status = std::process::Command::new("git")
                .arg("-C")
                .arg(cwd)
                .args(args)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .status();
            assert!(status.is_ok_and(|s| s.success()));
        };
        assert!(super::resolve_git_common_dir(&dir).is_none());
        assert!(super::git_state_fingerprint(&dir).is_none());

        let empty_git_dir = temp_dir("empty-dotgit");
        let _ = fs::create_dir_all(empty_git_dir.join(".git"));
        assert!(super::git_state_fingerprint(&empty_git_dir).is_none());
        let _ = fs::write(
            empty_git_dir.join(".git/COMMIT_EDITMSG"),
            "chore: fallback\n",
        );
        let _ = fs::write(empty_git_dir.join(".git/HEAD"), "0123456789abcdef\n");
        assert!(super::git_state_fingerprint(&empty_git_dir).is_some());
        let _ = fs::remove_dir_all(&empty_git_dir);

        run_git(&dir, &["init", "-q", "-b", "main"]);
        write_file(&dir, "docs/process/binding.md", "# Binding\n");
        write_file(
            &dir,
            "ratchet.toml",
            "[project]\nname = \"g\"\nschema_version = 1\n\
             [[gate]]\nname = \"commits\"\ntier = \"0\"\ncommand = \"just commits\"\npaths = [\"docs/process/binding.md\"]\n\
             [[gate]]\nname = \"commits-wide\"\ntier = \"0\"\ncommand = \"ratchet gate commits\"\n",
        );
        run_git(&dir, &["add", "."]);
        run_git(&dir, &["commit", "-q", "-m", "feat(core): initial"]);

        let sub = dir.join("nested/sub");
        let _ = fs::create_dir_all(&sub);
        let common_main = super::resolve_git_common_dir(&dir);
        assert!(common_main.is_some());
        assert_eq!(common_main, super::resolve_git_common_dir(&sub));

        let wt = temp_dir("linked-wt");
        let _ = fs::remove_dir_all(&wt);
        run_git(
            &dir,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feat/wt",
                &wt.to_string_lossy(),
            ],
        );
        assert_eq!(super::resolve_git_common_dir(&wt), common_main);

        let cfg = RatchetConfig::load(&dir.join("ratchet.toml"))?;
        let files = list_workspace_files(&dir);
        let graph = WorkspaceGraph::discover_from_files(&dir, &files);
        let mut cache = FileFingerprintCache::new();
        let repo_fp = WorkspaceGraph::repo_fingerprint(&dir, &files, &mut cache);
        let pkg_fps = graph.package_fingerprints(&dir, &files, &mut cache);
        let fp_commit_1 =
            graph.gate_fingerprint(&dir, &files, &cfg.gates[0], &pkg_fps, &repo_fp, &mut cache);
        let fp_wide_1 =
            graph.gate_fingerprint(&dir, &files, &cfg.gates[1], &pkg_fps, &repo_fp, &mut cache);

        write_file(&dir, "notes.txt", "staged change\n");
        run_git(&dir, &["add", "notes.txt"]);
        let fp_staged =
            graph.gate_fingerprint(&dir, &files, &cfg.gates[0], &pkg_fps, &repo_fp, &mut cache);
        assert_ne!(fp_commit_1, fp_staged);

        run_git(&dir, &["commit", "-q", "-m", "bad subject"]);
        let fp_commit_2 =
            graph.gate_fingerprint(&dir, &files, &cfg.gates[0], &pkg_fps, &repo_fp, &mut cache);
        let fp_wide_2 =
            graph.gate_fingerprint(&dir, &files, &cfg.gates[1], &pkg_fps, &repo_fp, &mut cache);
        assert_ne!(fp_staged, fp_commit_2);
        assert_ne!(fp_wide_1, fp_wide_2);

        let _ = fs::remove_dir_all(&wt);
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn env_tool_stamps_and_dirc_index_digest_work() {
        let dir = temp_dir("env-tool-stamps");
        let mut cache = FileFingerprintCache::new();
        let h_env_a = super::effective_command_hash_with_env(
            &dir,
            "ENV=1 pnpm exec biome check",
            &mut cache,
            &|_| None,
        );
        let h_env_b = super::effective_command_hash_with_env(
            &dir,
            "ENV=1 pnpm exec biome check",
            &mut cache,
            &|k| (k == "RUSTFLAGS").then(|| String::from("-D warnings")),
        );
        assert_ne!(h_env_a, h_env_b);

        let suffix =
            super::pnpm_biome_platform_suffix(std::env::consts::OS, std::env::consts::ARCH)
                .unwrap_or("cli-linux-x64");
        let native_biome = dir
            .join("node_modules/.pnpm")
            .join(format!("@biomejs+{suffix}@1.9.0"))
            .join("node_modules/@biomejs")
            .join(suffix)
            .join("biome");
        write_file(
            &dir,
            &native_biome
                .strip_prefix(&dir)
                .unwrap_or(&native_biome)
                .to_string_lossy(),
            "#!/bin/sh\n",
        );
        write_file(&dir, "node_modules/.bin/vitest", "#!/bin/sh\n");
        assert_eq!(
            super::resolve_local_or_path_tool(&dir, "biome"),
            Some(native_biome)
        );
        assert_eq!(
            super::resolve_local_or_path_tool(&dir, "vitest"),
            Some(dir.join("node_modules/.bin/vitest"))
        );
        assert_eq!(
            super::resolve_local_or_path_tool(&dir, "node_modules/.bin/vitest"),
            Some(dir.join("node_modules/.bin/vitest"))
        );
        let abs_vitest = dir.join("node_modules/.bin/vitest");
        assert_eq!(
            super::resolve_local_or_path_tool(&dir, &abs_vitest.to_string_lossy()),
            Some(abs_vitest)
        );
        assert!(super::resolve_local_or_path_tool(&dir, "").is_none());
        assert!(super::resolve_node_tool_binary(&dir, "a/b").is_none());
        let h_npx =
            super::effective_command_hash_with_env(&dir, "npx vitest run", &mut cache, &|_| None);
        assert_eq!(h_npx.len(), 64);
        assert!(super::parse_dirc_index_logical_digest(b"short").is_none());
        assert!(
            super::parse_dirc_index_logical_digest(b"DIRC\x00\x00\x00\x04\x00\x00\x00\x00")
                .is_none()
        );
        let mut ext_dirc = Vec::new();
        ext_dirc.extend_from_slice(b"DIRC\x00\x00\x00\x03\x00\x00\x00\x01");
        ext_dirc.extend_from_slice(&[0u8; 60]);
        ext_dirc.extend_from_slice(&0x4000u16.to_be_bytes());
        ext_dirc.extend_from_slice(&[0u8; 2]);
        ext_dirc.extend_from_slice(b"a.rs\0\0\0\0");
        assert!(super::parse_dirc_index_logical_digest(&ext_dirc).is_some());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn platform_suffixes_and_root_node_config_patterns_covered() {
        assert_eq!(
            super::pnpm_biome_platform_suffix("linux", "x86_64"),
            Some("cli-linux-x64")
        );
        assert_eq!(
            super::pnpm_biome_platform_suffix("linux", "aarch64"),
            Some("cli-linux-arm64")
        );
        assert_eq!(
            super::pnpm_biome_platform_suffix("macos", "aarch64"),
            Some("cli-darwin-arm64")
        );
        assert_eq!(
            super::pnpm_biome_platform_suffix("macos", "x86_64"),
            Some("cli-darwin-x64")
        );
        assert_eq!(super::pnpm_biome_platform_suffix("windows", "x86_64"), None);

        for owned in [
            "tsconfig.app.json",
            "eslint.config.mjs",
            ".eslintrc.cjs",
            "vite.config.mts",
            "vitest.config.mts",
            "scripts/helper.ts",
        ] {
            assert!(super::root_node_owns_path(owned, true), "{owned}");
        }
        assert!(!super::root_node_owns_path("scripts/blob.bin", true));
        assert_eq!(super::ecosystem_sample_rel(Ecosystem::Python), "mod.py");
        assert_eq!(super::ecosystem_sample_rel(Ecosystem::Node), "index.ts");
        assert_eq!(super::ecosystem_sample_rel(Ecosystem::Go), "main.go");
    }

    #[test]
    fn root_node_src_web_and_pure_node_src_invalidate_on_manifest_edits() {
        let dir = temp_dir("morpheus-web-invalidation");
        write_file(
            &dir,
            "Cargo.toml",
            "[workspace]\nmembers = [\"crates/core\"]\n",
        );
        write_file(
            &dir,
            "crates/core/Cargo.toml",
            "[package]\nname = \"morpheus-core\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        );
        write_file(&dir, "crates/core/src/lib.rs", "pub fn core() {}\n");
        write_file(
            &dir,
            "package.json",
            "{\"name\":\"morpheus-web\",\"version\":\"1.0.0\"}\n",
        );
        write_file(&dir, "tsconfig.json", "{\"compilerOptions\":{}}\n");
        write_file(&dir, "biome.json", "{\"linter\":{\"enabled\":true}}\n");
        write_file(&dir, "pnpm-lock.yaml", "lockfileVersion: '9.0'\n");
        write_file(&dir, "vite.config.ts", "export default { base: '/' };\n");
        write_file(&dir, "src/web/app.ts", "export const ok = true;\n");

        let cfg = RatchetConfig::parse(concat!(
            "[project]\nname = \"morpheus\"\nschema_version = 1\n",
            "[[gate]]\nname = \"web-lint\"\ntier = \"0\"\ncommand = \"biome check src/web\"\npaths = [\"src/web/**\"]\n",
            "[[gate]]\nname = \"rust-lint\"\ntier = \"0\"\ncommand = \"cargo clippy\"\npaths = [\"crates/**/*.rs\"]\n",
        ))
        .unwrap_or_default();

        let compute_fps = |root: &Path| {
            let files = list_workspace_files(root);
            let graph = WorkspaceGraph::discover_from_files(root, &files);
            let mut cache = FileFingerprintCache::new();
            let repo_fp = WorkspaceGraph::repo_fingerprint(root, &files, &mut cache);
            let pkg_fps = graph.package_fingerprints(root, &files, &mut cache);
            let web_fp =
                graph.gate_fingerprint(root, &files, &cfg.gates[0], &pkg_fps, &repo_fp, &mut cache);
            let rust_fp =
                graph.gate_fingerprint(root, &files, &cfg.gates[1], &pkg_fps, &repo_fp, &mut cache);
            (graph, web_fp, rust_fp)
        };

        let (graph0, mut prev_web, base_rust) = compute_fps(&dir);
        for (rel, body) in [
            (
                "package.json",
                "{\"name\":\"morpheus-web\",\"version\":\"1.0.1\"}\n",
            ),
            ("biome.json", "{\"linter\":{\"enabled\":false}}\n"),
            ("tsconfig.json", "{\"compilerOptions\":{\"strict\":true}}\n"),
            ("pnpm-lock.yaml", "lockfileVersion: '9.1'\n"),
            ("vite.config.ts", "export default { base: '/app' };\n"),
        ] {
            assert_eq!(
                graph0.affected_gates(&cfg, &[String::from(rel)]),
                vec![String::from("web-lint")],
                "expected {rel} to affect only web-lint"
            );
            write_file(&dir, rel, body);
            let (_, next_web, next_rust) = compute_fps(&dir);
            assert_ne!(
                next_web, prev_web,
                "expected {rel} edit to invalidate web-lint"
            );
            assert_eq!(
                next_rust, base_rust,
                "expected {rel} edit not to invalidate rust-lint"
            );
            prev_web = next_web;
        }

        let pure_node = temp_dir("pure-node-src");
        write_file(&pure_node, "package.json", "{\"name\":\"only-node\"}\n");
        write_file(&pure_node, "src/index.ts", "export const x = 1;\n");
        let pure_cfg = RatchetConfig::parse(
            "[project]\nname = \"n\"\nschema_version = 1\n[[gate]]\nname = \"node-lint\"\ntier = \"0\"\ncommand = \"biome check src\"\npaths = [\"src/**\"]\n",
        )
        .unwrap_or_default();
        let pure_files = list_workspace_files(&pure_node);
        let pure_graph = WorkspaceGraph::discover_from_files(&pure_node, &pure_files);
        assert_eq!(
            pure_graph.affected_gates(&pure_cfg, &[String::from("package.json")]),
            vec![String::from("node-lint")]
        );
        let root_node_pkg = pure_graph.packages[0].clone();
        assert!(
            !super::package_sample_files(&root_node_pkg, true)
                .iter()
                .any(|p| p == "src/index.ts")
        );
        let _ = fs::remove_dir_all(&pure_node);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn worktree_diffing_git_state_gates_invalidate_on_unstaged_edits_even_with_paths() {
        let dir = temp_dir("wt-git-state-invalidation");
        let wt2 = temp_dir("wt-git-state-invalidation-wt2");
        let _ = fs::remove_dir_all(&wt2);
        write_file(&dir, "src/lib.rs", "pub fn clean() -> i32 { 1 }\n");
        write_file(&dir, "other/notes.txt", "clean note\n");
        write_file(&dir, ".claude/settings.json", "{}\n");
        let run_git = |cwd: &Path, args: &[&str]| {
            let st = std::process::Command::new("git")
                .arg("-C")
                .arg(cwd)
                .args(args)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
                .status();
            assert!(st.is_ok_and(|s| s.success()), "git {args:?} failed");
        };
        run_git(&dir, &["init", "-q", "-b", "main"]);
        run_git(
            &dir,
            &[
                "add",
                "-f",
                "src/lib.rs",
                "other/notes.txt",
                ".claude/settings.json",
            ],
        );
        run_git(&dir, &["commit", "-q", "--no-gpg-sign", "-m", "feat: base"]);
        run_git(
            &dir,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                &wt2.to_string_lossy(),
                "HEAD",
            ],
        );

        let cfg = RatchetConfig::parse(concat!(
            "[project]\nname = \"wt\"\nschema_version = 1\n",
            "[[gate]]\nname = \"markers\"\ntier = \"0\"\ncommand = \"ratchet gate markers\"\npaths = [\"src/**\"]\n",
            "[[gate]]\nname = \"markers-all\"\ntier = \"0\"\ncommand = \"ratchet gate markers\"\n",
            "[[gate]]\nname = \"suppressions\"\ntier = \"0\"\ncommand = \"ratchet gate suppressions\"\npaths = [\"src/**\"]\n",
            "[[gate]]\nname = \"guard-diff\"\ntier = \"0\"\ncommand = \"ratchet gate guard-diff\"\npaths = [\"src/**\"]\n",
        ))
        .unwrap_or_default();

        let fps_for = |root: &Path| -> Vec<String> {
            let files = list_workspace_files(root);
            let graph = WorkspaceGraph::discover_from_files(root, &files);
            let mut cache = FileFingerprintCache::new();
            let repo_fp = WorkspaceGraph::repo_fingerprint(root, &files, &mut cache);
            let pkg_fps = graph.package_fingerprints(root, &files, &mut cache);
            cfg.gates
                .iter()
                .map(|g| graph.gate_fingerprint(root, &files, g, &pkg_fps, &repo_fp, &mut cache))
                .collect()
        };

        let clean_wt1 = fps_for(&dir);
        let clean_wt2 = fps_for(&wt2);
        assert_eq!(clean_wt1, clean_wt2);

        write_file(
            &wt2,
            "other/notes.txt",
            "TODO unstaged edit outside gate paths\n",
        );
        let dirty_outside_wt2 = fps_for(&wt2);
        assert_ne!(clean_wt1[0], dirty_outside_wt2[0]);
        assert_ne!(clean_wt1[1], dirty_outside_wt2[1]);
        assert_ne!(clean_wt1[2], dirty_outside_wt2[2]);
        assert_ne!(clean_wt1[3], dirty_outside_wt2[3]);

        run_git(&wt2, &["checkout", "--", "other/notes.txt"]);
        write_file(&wt2, ".claude/settings.json", "{\"bypass\":true}\n");
        let dirty_claude_wt2 = fps_for(&wt2);
        assert_ne!(clean_wt1[3], dirty_claude_wt2[3]);

        run_git(&wt2, &["checkout", "--", ".claude/settings.json"]);
        run_git(&wt2, &["mv", "other/notes.txt", "other/renamed.txt"]);
        let renamed_wt2 = fps_for(&wt2);
        assert_ne!(clean_wt1[0], renamed_wt2[0]);

        let _ = fs::remove_file(wt2.join("other/renamed.txt"));
        let deleted_wt2 = fps_for(&wt2);
        assert_ne!(renamed_wt2[0], deleted_wt2[0]);

        run_git(
            &dir,
            &["worktree", "remove", "--force", &wt2.to_string_lossy()],
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
