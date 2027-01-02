use std::collections::{HashMap, VecDeque};
use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::{Component, Path, PathBuf};

use ratchet_core::git::{
    HeadState, default_branch_and_oid, default_branch_names, find_repo_root, git_dirs, git_output,
    read_committed_manifest, read_committed_ratchet_config, read_head,
};

use crate::glob::glob_match;
use crate::manifest::{
    Group, HOLDOUT_LOCK_PATH, Manifest, Scope, attestation_lock_manifest, git_state_manifest,
    parse_holdout_lock, parse_manifest, parse_manifest_from_ratchet_config,
};

const MAX_SYMLINK_HOPS: usize = 40;
const MERGE_JOB_PATH: &str = ".github/workflows/merge.yml";

#[derive(Debug, Clone)]
pub struct Hit {
    pub path: String,
    pub group: Group,
    pub canonical: PathBuf,
}

enum PathStep {
    Root,
    Parent,
    Normal(OsString),
}

fn push_components_front(queue: &mut VecDeque<PathStep>, path: &Path) {
    let mut items = Vec::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::RootDir => items.push(PathStep::Root),
            Component::ParentDir => items.push(PathStep::Parent),
            other => items.push(PathStep::Normal(other.as_os_str().to_os_string())),
        }
    }
    for item in items.into_iter().rev() {
        queue.push_front(item);
    }
}

#[must_use]
pub fn canonicalize_loose(path: &Path) -> PathBuf {
    if let Ok(canon) = fs::canonicalize(path) {
        return canon;
    }
    let mut queue = VecDeque::new();
    push_components_front(&mut queue, path);
    let mut resolved = PathBuf::new();
    let mut hops = 0usize;
    while let Some(step) = queue.pop_front() {
        match step {
            PathStep::Root => {
                resolved.clear();
                resolved.push("/");
            }
            PathStep::Parent => {
                let _ = resolved.pop();
            }
            PathStep::Normal(seg) => {
                resolved.push(&seg);
                if hops < MAX_SYMLINK_HOPS
                    && let Ok(meta) = fs::symlink_metadata(&resolved)
                    && meta.file_type().is_symlink()
                    && let Ok(target) = fs::read_link(&resolved)
                {
                    hops += 1;
                    let _ = resolved.pop();
                    if target.is_absolute() {
                        resolved.clear();
                    }
                    push_components_front(&mut queue, &target);
                }
            }
        }
    }
    normalize_lexical(&resolved)
}

#[must_use]
pub fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                let _ = out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn expand_vars_with<F>(input: &str, lookup: F) -> String
where
    F: Fn(&str) -> Option<String>,
{
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'$' {
            if bytes.get(i + 1) == Some(&b'{')
                && let Some(rel_end) = input[i + 2..].find('}')
            {
                let name = &input[i + 2..i + 2 + rel_end];
                if is_var_name(name)
                    && let Some(val) = lookup(name)
                {
                    out.push_str(&val);
                    i += 3 + rel_end;
                    continue;
                }
            } else if bytes
                .get(i + 1)
                .is_some_and(|&b| b.is_ascii_alphabetic() || b == b'_')
            {
                let start = i + 1;
                let mut end = start;
                while end < bytes.len()
                    && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_')
                {
                    end += 1;
                }
                let name = &input[start..end];
                if let Some(val) = lookup(name) {
                    out.push_str(&val);
                    i = end;
                    continue;
                }
            }
        }
        let ch = input[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn is_var_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn expand_tilde(word: &str, home: &Path) -> String {
    if word == "~" {
        home.to_string_lossy().into_owned()
    } else if let Some(rest) = word.strip_prefix("~/") {
        format!("{}/{rest}", home.to_string_lossy())
    } else {
        String::from(word)
    }
}

#[must_use]
pub fn expand_word_with_vars<S: std::hash::BuildHasher>(
    word: &str,
    vars: &HashMap<String, String, S>,
) -> String {
    let home = vars.get("HOME").map_or_else(home_dir, PathBuf::from);
    let tilde = expand_tilde(word, &home);
    expand_vars_with(&tilde, |name| {
        vars.get(name)
            .cloned()
            .or_else(|| env::var(name).ok().filter(|v| !v.is_empty()))
    })
}

#[must_use]
pub fn expand_word(word: &str) -> String {
    expand_word_with_vars(word, &HashMap::new())
}

#[must_use]
pub fn has_glob_meta(word: &str) -> bool {
    word.contains(['*', '?', '['])
}

fn strip_uri_query_and_fragment(raw: &str) -> &str {
    let without_frag = raw.split('#').next().unwrap_or(raw);
    without_frag.split('?').next().unwrap_or(without_frag)
}

const fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn percent_decode_uri_path(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let (Some(&hi), Some(&lo)) = (bytes.get(i + 1), bytes.get(i + 2))
            && let (Some(h), Some(l)) = (hex_nibble(hi), hex_nibble(lo))
        {
            out.push((h << 4) | l);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[must_use]
pub fn is_readonly_sqlite_uri(raw: &str) -> bool {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    let Some(after) = lower
        .strip_prefix("file:")
        .or_else(|| lower.strip_prefix("sqlite:"))
    else {
        return false;
    };
    let Some((path_part, query_and_frag)) = after.split_once('?') else {
        return false;
    };
    let path_no_frag = path_part.split('#').next().unwrap_or(path_part);
    if path_no_frag.split(['/', '\\']).any(|seg| seg == "..") {
        return false;
    }
    let query = query_and_frag.split('#').next().unwrap_or(query_and_frag);
    query
        .split('&')
        .any(|param| matches!(param, "mode=ro" | "immutable=1"))
}

#[must_use]
pub fn resolve_filesystem_target(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case(":memory:") {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(after) = lower.strip_prefix("file:") {
        let orig_after = &trimmed[5..];
        let body = if after.starts_with("//localhost/") {
            &orig_after[11..]
        } else if after.starts_with("///") {
            &orig_after[2..]
        } else if after.starts_with("//") {
            return None;
        } else {
            orig_after
        };
        let path_part = percent_decode_uri_path(strip_uri_query_and_fragment(body));
        return (!path_part.is_empty()).then_some(path_part);
    }
    if let Some(after) = lower.strip_prefix("sqlite:") {
        if after.starts_with(":memory:") {
            return None;
        }
        let orig_after = &trimmed[7..];
        let body = if after.starts_with("//") {
            &orig_after[2..]
        } else {
            orig_after
        };
        let path_part = strip_uri_query_and_fragment(body);
        return (!path_part.is_empty() && !path_part.eq_ignore_ascii_case(":memory:"))
            .then(|| String::from(path_part));
    }
    if let Some(colon) = trimmed.find(':') {
        let scheme = &trimmed[..colon];
        let is_scheme = colon >= 2
            && scheme
                .bytes()
                .next()
                .is_some_and(|b| b.is_ascii_alphabetic())
            && scheme
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'));
        if is_scheme {
            let rest = &trimmed[colon + 1..];
            if rest.starts_with("//")
                || matches!(
                    scheme.to_ascii_lowercase().as_str(),
                    "mailto" | "data" | "urn" | "tel" | "about" | "blob" | "javascript"
                )
            {
                return None;
            }
        }
    }
    Some(String::from(trimmed))
}

fn walk_glob_segments(base: &Path, first: &str, rest: &[String], out: &mut Vec<PathBuf>) {
    if !has_glob_meta(first) {
        let next = base.join(first);
        if let Some((next_first, next_rest)) = rest.split_first() {
            if next.is_dir() {
                walk_glob_segments(&next, next_first, next_rest, out);
            }
        } else if fs::symlink_metadata(&next).is_ok() {
            out.push(next);
        }
        return;
    }
    let Ok(entries) = fs::read_dir(base) else {
        return;
    };
    let mut names: Vec<PathBuf> = entries
        .flatten()
        .filter(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            glob_match(&name, first)
        })
        .map(|entry| entry.path())
        .collect();
    names.sort();
    for entry_path in names {
        if let Some((next_first, next_rest)) = rest.split_first() {
            if entry_path.is_dir() {
                walk_glob_segments(&entry_path, next_first, next_rest, out);
            }
        } else {
            out.push(entry_path);
        }
    }
}

#[must_use]
pub fn expand_globs(path: &Path) -> Vec<PathBuf> {
    let mut base = PathBuf::new();
    let mut rest: Vec<String> = Vec::new();
    let mut seen_glob = false;
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::RootDir => {
                base.push("/");
            }
            Component::ParentDir if !seen_glob => {
                let _ = base.pop();
            }
            other => {
                let seg = other.as_os_str().to_string_lossy().into_owned();
                if !seen_glob && !has_glob_meta(&seg) {
                    base.push(&seg);
                } else {
                    seen_glob = true;
                    rest.push(seg);
                }
            }
        }
    }
    if base.as_os_str().is_empty() {
        base.push(".");
    }
    let mut matches = Vec::new();
    if let Some((first, tail)) = rest.split_first() {
        walk_glob_segments(&base, first, tail, &mut matches);
    }
    if matches.is_empty() {
        vec![path.to_path_buf()]
    } else {
        matches
    }
}

#[must_use]
pub fn home_dir() -> PathBuf {
    env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

fn temp_roots_with(tmpdir: Option<&str>) -> Vec<PathBuf> {
    let home = canonicalize_loose(&home_dir());
    let mut roots = vec![canonicalize_loose(Path::new("/tmp"))];
    let mut candidates = vec![env::temp_dir()];
    if let Some(dir) = tmpdir.map(PathBuf::from).filter(|p| p.is_absolute()) {
        candidates.push(dir);
    }
    for cand in candidates {
        let resolved = canonicalize_loose(&cand);
        if resolved.components().count() > 1
            && !home.starts_with(&resolved)
            && !roots.contains(&resolved)
        {
            roots.push(resolved);
        }
    }
    roots
}

fn temp_roots() -> Vec<PathBuf> {
    temp_roots_with(env::var("TMPDIR").ok().as_deref())
}

#[must_use]
pub fn is_disposable_checkout(root: &Path, cwd: &Path, session_root: Option<&Path>) -> bool {
    let canon_root = canonicalize_loose(root);
    let in_temp = temp_roots()
        .iter()
        .any(|temp| canon_root != *temp && canon_root.starts_with(temp));
    if !in_temp {
        return false;
    }
    let canon_cwd = canonicalize_loose(cwd);
    if canon_cwd.starts_with(&canon_root) {
        return false;
    }
    if let Some(session) = session_root.and_then(|s| find_repo_root(&canonicalize_loose(s))) {
        let canon_session = canonicalize_loose(&session);
        if canon_session.starts_with(&canon_root) || canon_root.starts_with(&canon_session) {
            return false;
        }
    }
    let marker = canon_root.join(".git");
    fs::symlink_metadata(&marker).is_ok_and(|meta| !meta.file_type().is_symlink())
}

fn resolve_attestation_env(raw: Option<&str>) -> Option<PathBuf> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| canonicalize_loose(Path::new(s)))
}

#[must_use]
pub fn defines_just_recipe(justfile: &str, name: &str) -> bool {
    for line in justfile.lines() {
        if line.starts_with([' ', '\t', '#']) {
            continue;
        }
        let trimmed = line.strip_prefix('@').unwrap_or(line);
        let Some(after) = trimmed.strip_prefix(name) else {
            continue;
        };
        let next = after.chars().next();
        if matches!(next, Some(':' | ' ' | '\t'))
            && after.contains(':')
            && !after.trim_start().starts_with(":=")
        {
            return true;
        }
    }
    false
}

#[must_use]
pub fn read_forge_check_push_justfile(root: &Path) -> Option<String> {
    if !root.join(".github/workflows/ci.yml").is_file() {
        return None;
    }
    let text = fs::read_to_string(root.join("justfile")).ok()?;
    defines_just_recipe(&text, "check-push").then_some(text)
}

#[derive(Debug, Clone)]
pub struct RepoGuardContext {
    pub session_root: PathBuf,
    pub plugin_root: Option<PathBuf>,
    session_manifest: Manifest,
    attestation_lock: Manifest,
    git_state: Manifest,
}

impl RepoGuardContext {
    #[must_use]
    pub fn new(cwd: &Path, plugin_root: Option<PathBuf>) -> Self {
        let session_root = canonicalize_loose(cwd);
        let base_manifest = find_repo_root(&session_root)
            .and_then(|root| load_manifest(&root))
            .unwrap_or_default();
        let session_manifest = base_manifest.with_plugin_group(plugin_root.as_deref());
        let env_att = resolve_attestation_env(env::var("RATCHET_ATTESTATION_DIR").ok().as_deref());
        let attestation_lock = attestation_lock_manifest(env_att.as_deref());
        Self {
            session_root,
            plugin_root,
            session_manifest,
            attestation_lock,
            git_state: git_state_manifest(),
        }
    }

    #[must_use]
    pub fn checkout_manifest(&self, path: &Path) -> Option<(PathBuf, Manifest)> {
        let root = find_repo_root(path)?;
        let manifest = load_manifest(&root)?;
        Some((root, manifest))
    }

    #[must_use]
    pub fn default_file(&self, root: &Path, relative: &str) -> Option<String> {
        let (default_ref, _) = default_branch_and_oid(root)?;
        let spec = format!("{default_ref}:{relative}");
        git_output(root, &["show", &spec])
    }

    #[must_use]
    pub fn merging_rule(&self, rule: &'static str, cwd: &Path) -> &'static str {
        let canonical = canonicalize_loose(cwd);
        let adopted = self.checkout_manifest(&canonical).is_some_and(|(root, _)| {
            self.default_file(&root, "justfile").is_some_and(|text| {
                defines_just_recipe(&text, "merge-ready") && defines_just_recipe(&text, "merge")
            })
        });
        if !adopted {
            return match rule {
                "merge-pr" => "merge-pr-unadopted",
                "merge-default" => "merge-default-unadopted",
                "sync-default" => "sync-default-unadopted",
                other => other,
            };
        }
        if matches!(rule, "merge-pr" | "merge-default") {
            let has_job = find_repo_root(&canonical)
                .and_then(|root| self.default_file(&root, MERGE_JOB_PATH))
                .is_some();
            if !has_job {
                return if rule == "merge-pr" {
                    "merge-pr-no-job"
                } else {
                    "merge-default-no-job"
                };
            }
        }
        rule
    }

    #[must_use]
    pub fn could_hit(&self, word: &str, destructive: bool) -> bool {
        let expanded = expand_word(word);
        if expanded.is_empty() || expanded.starts_with(['/', '~']) {
            return false;
        }
        let norm = normalize_lexical(Path::new(&expanded));
        let clean: PathBuf = norm
            .components()
            .filter(|c| !matches!(c, Component::ParentDir))
            .collect();
        let rel = clean.to_string_lossy();
        match_manifest(
            &self.session_manifest,
            &rel,
            destructive,
            false,
            Scope::Repository,
        )
        .is_some()
            || match_manifest(&self.git_state, &rel, destructive, false, Scope::Repository)
                .is_some()
    }

    #[must_use]
    pub fn classify(
        &self,
        path: &Path,
        destructive: bool,
        removing_from: Option<&Path>,
    ) -> Option<Hit> {
        self.classify_with_root(path, destructive, removing_from, removing_from.is_some())
    }

    #[must_use]
    pub fn classify_with_root(
        &self,
        path: &Path,
        destructive: bool,
        removing_from: Option<&Path>,
        removing_root: bool,
    ) -> Option<Hit> {
        let canonical = canonicalize_loose(path);
        let canon_str = canonical.to_string_lossy();
        if let Some(group) = match_manifest(
            &self.attestation_lock,
            &canon_str,
            destructive,
            removing_root,
            Scope::Absolute,
        ) {
            return Some(Hit {
                path: canon_str.into_owned(),
                group: group.clone(),
                canonical,
            });
        }
        if let Some(group) = match_manifest(
            &self.session_manifest,
            &canon_str,
            destructive,
            removing_root,
            Scope::Absolute,
        ) {
            return Some(Hit {
                path: canon_str.into_owned(),
                group: group.clone(),
                canonical,
            });
        }
        let home = canonicalize_loose(&home_dir());
        if let Ok(rel_home) = canonical.strip_prefix(&home) {
            let rel_str = rel_home.to_string_lossy();
            if let Some(group) = match_manifest(
                &self.attestation_lock,
                &rel_str,
                destructive,
                removing_root,
                Scope::Home,
            ) {
                return Some(Hit {
                    path: format!("~/{rel_str}"),
                    group: group.clone(),
                    canonical,
                });
            }
            if let Some(group) = match_manifest(
                &self.session_manifest,
                &rel_str,
                destructive,
                removing_root,
                Scope::Home,
            ) {
                return Some(Hit {
                    path: format!("~/{rel_str}"),
                    group: group.clone(),
                    canonical,
                });
            }
        }
        if let Some(root) = find_repo_root(&canonical) {
            let canon_root = canonicalize_loose(&root);
            let disposable = removing_from.is_some_and(|from| {
                canonical == canon_root
                    && is_disposable_checkout(&canon_root, from, Some(&self.session_root))
            });
            if !disposable
                && let Ok(rel) = canonical.strip_prefix(&canon_root)
                && let Some(holdout) = load_holdout_lock(&canon_root)
            {
                let rel_str = rel.to_string_lossy();
                if let Some(group) = match_manifest(
                    &holdout,
                    &rel_str,
                    destructive,
                    removing_root,
                    Scope::Repository,
                ) {
                    return Some(Hit {
                        path: rel_str.into_owned(),
                        group: group.clone(),
                        canonical,
                    });
                }
            }
        }
        if let Some((root, manifest)) = self.checkout_manifest(&canonical) {
            let canon_root = canonicalize_loose(&root);
            let disposable = removing_from.is_some_and(|from| {
                canonical == canon_root
                    && is_disposable_checkout(&canon_root, from, Some(&self.session_root))
            });
            if !disposable && let Ok(rel) = canonical.strip_prefix(&canon_root) {
                let rel_str = rel.to_string_lossy();
                let locked = manifest.with_manifest_lock();
                if let Some(group) = match_manifest(
                    &locked,
                    &rel_str,
                    destructive,
                    removing_root,
                    Scope::Repository,
                ) {
                    return Some(Hit {
                        path: rel_str.into_owned(),
                        group: group.clone(),
                        canonical,
                    });
                }
            }
        }
        if let Some(root) = find_repo_root(&canonical) {
            let canon_root = canonicalize_loose(&root);
            if canonical != canon_root
                && let Ok(rel) = canonical.strip_prefix(&canon_root)
            {
                let rel_str = rel.to_string_lossy();
                if let Some(group) = match_manifest(
                    &self.git_state,
                    &rel_str,
                    destructive,
                    removing_root,
                    Scope::Repository,
                ) {
                    return Some(Hit {
                        path: rel_str.into_owned(),
                        group: group.clone(),
                        canonical,
                    });
                }
            }
        }
        None
    }

    #[must_use]
    pub fn lands_now_with_branch(
        &self,
        path: &Path,
        active_branch: Option<&str>,
        active_cwd: Option<&Path>,
    ) -> bool {
        let canonical = canonicalize_loose(path);
        let Some(root) = find_repo_root(&canonical) else {
            return true;
        };
        let defaults = default_branch_names(&root);
        if let (Some(branch), Some(cwd)) = (active_branch, active_cwd)
            && find_repo_root(&canonicalize_loose(cwd)).as_deref() == Some(root.as_path())
        {
            return defaults.iter().any(|d| d == branch);
        }
        let Some(head) = git_dirs(&root).and_then(|dirs| read_head(&dirs.git_dir)) else {
            return true;
        };
        match head {
            HeadState::Detached(_) => false,
            HeadState::Symbolic(ref_name) => {
                let name = ref_name.strip_prefix("refs/heads/").unwrap_or(&ref_name);
                defaults.iter().any(|d| d == name)
            }
        }
    }

    #[must_use]
    pub fn lands_now(&self, path: &Path) -> bool {
        self.lands_now_with_branch(path, None, None)
    }

    #[must_use]
    pub fn on_default_branch_with_branch(&self, cwd: &Path, active_branch: Option<&str>) -> bool {
        let canonical = canonicalize_loose(cwd);
        let Some(root) = find_repo_root(&canonical) else {
            return false;
        };
        let defaults = default_branch_names(&root);
        if let Some(branch) = active_branch {
            return defaults.iter().any(|d| d == branch);
        }
        git_dirs(&root)
            .and_then(|dirs| read_head(&dirs.git_dir))
            .and_then(|head| head.branch().map(String::from))
            .is_some_and(|name| defaults.iter().any(|d| d == &name))
    }

    #[must_use]
    pub fn on_default_branch(&self, cwd: &Path) -> bool {
        self.on_default_branch_with_branch(cwd, None)
    }

    #[must_use]
    pub fn is_acting_file(&self, path: &Path) -> Option<(&'static str, String)> {
        let canonical = canonicalize_loose(path);
        let (root, _) = self.checkout_manifest(&canonical)?;
        let canon_root = canonicalize_loose(&root);
        let rel = canonical.strip_prefix(&canon_root).ok()?;
        let rel_str = rel.to_string_lossy().into_owned();
        let parts: Vec<String> = rel_str
            .split('/')
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase)
            .collect();
        if parts.is_empty() {
            return None;
        }
        if parts.len() <= 3
            && parts.first().map(String::as_str) == Some(".github")
            && (parts.len() == 1 || parts.get(1).map(String::as_str) == Some("workflows"))
        {
            return Some(("workflow-write", rel_str));
        }
        let last = parts.last().map_or("", String::as_str);
        let instr_names = ["claude.md", "claude.local.md", "agents.md", "gemini.md"];
        let instr_dirs = [".claude", ".gemini", ".codex", ".grok", ".opencode", ".pi"];
        let below = parts
            .windows(2)
            .any(|w| instr_dirs.contains(&w[0].as_str()) && w[1] != "worktrees");
        let playbooks = parts
            .windows(2)
            .any(|w| w[0] == ".agents" && w[1] == "playbooks");
        if instr_names.contains(&last) || instr_dirs.contains(&last) || below || playbooks {
            return Some(("instructions-write", rel_str));
        }
        None
    }
}

fn load_holdout_lock(root: &Path) -> Option<Manifest> {
    let text = fs::read_to_string(root.join(HOLDOUT_LOCK_PATH)).ok()?;
    parse_holdout_lock(&text)
}

fn load_manifest(root: &Path) -> Option<Manifest> {
    if let Some(committed) = read_committed_manifest(root) {
        if !committed.gone {
            return parse_manifest(&committed.text).ok();
        }
        if let Some(cfg_text) = read_committed_ratchet_config(root)
            && let Ok(manifest) = parse_manifest_from_ratchet_config(&cfg_text)
        {
            return Some(manifest);
        }
        return parse_manifest(&committed.text).ok().map(|m| m.as_gone());
    }
    let cfg_text = read_committed_ratchet_config(root)?;
    parse_manifest_from_ratchet_config(&cfg_text).ok()
}

fn match_manifest<'a>(
    manifest: &'a Manifest,
    relative: &str,
    destructive: bool,
    removing_root: bool,
    scope: Scope,
) -> Option<&'a Group> {
    if destructive {
        manifest.group_below_with_root(relative, scope, removing_root)
    } else {
        manifest.group_of(relative, scope)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::{
        RepoGuardContext, canonicalize_loose, defines_just_recipe, expand_globs, expand_word,
        expand_word_with_vars, home_dir, is_disposable_checkout, normalize_lexical,
        temp_roots_with,
    };

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "ratchet-guards-locator-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::create_dir_all(&dir);
        dir
    }

    fn run_git(cwd: &Path, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(cwd)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .status();
        assert!(status.is_ok_and(|s| s.success()));
    }

    #[test]
    fn canonicalize_expand_globs_and_disposable_checks() {
        assert_eq!(normalize_lexical(Path::new("./a/../b")), PathBuf::from("b"));
        assert_eq!(canonicalize_loose(Path::new("")), PathBuf::from(""));
        assert_eq!(
            canonicalize_loose(Path::new("./a/../nonexist-xyz")),
            PathBuf::from("nonexist-xyz")
        );
        let nonexist = Path::new("/tmp/ratchet-nonexistent-xyz/sub/file.txt");
        assert!(canonicalize_loose(nonexist).ends_with("sub/file.txt"));
        assert_ne!(expand_word("~"), "");
        assert_ne!(expand_word("$HOME"), "$HOME");
        assert!(expand_word("~/foo").ends_with("/foo"));
        assert_eq!(expand_word("rel/path"), "rel/path");
        let mut vars = HashMap::new();
        vars.insert(String::from("TMPDIR"), String::from("/var/tmp"));
        vars.insert(String::from("DIR"), String::from("quality"));
        assert_eq!(expand_word_with_vars("$TMPDIR", &vars), "/var/tmp");
        assert_eq!(
            expand_word_with_vars("${TMPDIR}/sub", &vars),
            "/var/tmp/sub"
        );
        assert_eq!(
            expand_word_with_vars("$DIR/a.toml", &vars),
            "quality/a.toml"
        );
        assert_eq!(
            expand_word_with_vars("${}/$NO_SUCH_VAR_XYZ/$1", &vars),
            "${}/$NO_SUCH_VAR_XYZ/$1"
        );
        assert!(
            temp_roots_with(Some("/var/tmp"))
                .iter()
                .any(|p| p.ends_with("tmp"))
        );

        let base = temp_dir("disp");
        let repo = base.join("repo");
        let wt = base.join("wt");
        let _ = fs::create_dir_all(&repo);
        run_git(&repo, &["init", "-q", "-b", "main"]);
        let manifest = "[[group]]\nname = \"ratchets\"\nreason = \"r\"\npaths = [\"quality/**\"]\n";
        let _ = fs::create_dir_all(repo.join("guards"));
        let _ = fs::write(repo.join("guards/manifest.toml"), manifest);
        let _ = fs::create_dir_all(repo.join("quality"));
        let _ = fs::write(repo.join("quality/thresholds.toml"), "line = 100\n");
        let _ = fs::write(
            repo.join("justfile"),
            "# comment\n  indented\nx := 1\n@merge-ready *args:\n    echo ok\nmerge branch:\n    echo ok\n",
        );
        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "-q", "-m", "init"]);

        #[cfg(unix)]
        {
            let _ =
                std::os::unix::fs::symlink("quality/new_guard.toml", repo.join("dangling_guard"));
            let _ = std::os::unix::fs::symlink(
                repo.join("quality/abs_new.toml"),
                repo.join("abs_dangling"),
            );
            assert!(
                canonicalize_loose(&repo.join("dangling_guard"))
                    .ends_with("quality/new_guard.toml")
            );
            assert!(
                canonicalize_loose(&repo.join("abs_dangling")).ends_with("quality/abs_new.toml")
            );
        }

        let globbed = expand_globs(&repo.join("q*/thresholds.toml"));
        assert_eq!(globbed.len(), 1);
        assert!(globbed[0].ends_with("quality/thresholds.toml"));
        let _ = fs::create_dir_all(repo.join("quality/sub"));
        let _ = fs::write(repo.join("quality/sub/deep.toml"), "x = 1\n");
        let deep_glob = expand_globs(&repo.join("q*/sub/*.toml"));
        assert_eq!(deep_glob.len(), 1);
        assert_eq!(
            expand_globs(&repo.join("q*/thresholds.toml/*.toml")),
            vec![repo.join("q*/thresholds.toml/*.toml")]
        );
        assert_eq!(
            expand_globs(&repo.join("q*/missing.toml")),
            vec![repo.join("q*/missing.toml")]
        );
        let mixed_glob = expand_globs(&repo.join("quality/*/*.toml"));
        assert_eq!(mixed_glob.len(), 1);
        assert!(mixed_glob[0].ends_with("quality/sub/deep.toml"));
        assert_eq!(
            expand_globs(Path::new("/tmp/no-such-glob-root-xyz/*.toml")).len(),
            1
        );
        assert_eq!(expand_globs(Path::new("./nonexist_glob_*.rs")).len(), 1);
        assert_eq!(expand_globs(&repo.join("plain.txt")).len(), 1);
        assert_eq!(expand_globs(&repo.join("no_match_*/x.txt")).len(), 1);
        assert_eq!(expand_globs(Path::new("nonexist_glob_*.rs")).len(), 1);
        assert_eq!(expand_globs(&repo.join("../repo/quality/*.toml")).len(), 1);
        assert!(defines_just_recipe("merge-ready:\n", "merge-ready"));
        assert!(!defines_just_recipe("merge-ready := 1\n", "merge-ready"));

        run_git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feat/wt",
                &wt.to_string_lossy(),
            ],
        );

        assert!(is_disposable_checkout(&wt, &repo, Some(&repo)));
        assert!(!is_disposable_checkout(&wt, &wt, Some(&repo)));
        assert!(!is_disposable_checkout(&repo, &base, Some(&repo)));
        assert!(!is_disposable_checkout(
            Path::new("/usr"),
            &repo,
            Some(&repo)
        ));
        assert!(is_disposable_checkout(&wt, &repo, None));

        let ctx = RepoGuardContext::new(&repo, Some(PathBuf::from("/opt/plugin")));
        assert!(ctx.on_default_branch(&repo));
        assert!(ctx.on_default_branch_with_branch(&wt, Some("main")));
        assert!(!ctx.on_default_branch(Path::new("/")));
        assert!(ctx.lands_now(&repo.join("quality/thresholds.toml")));
        assert!(!ctx.lands_now(&wt.join("quality/thresholds.toml")));
        assert!(ctx.lands_now_with_branch(
            &wt.join("quality/thresholds.toml"),
            Some("main"),
            Some(&wt),
        ));
        assert!(ctx.could_hit("quality/thresholds.toml", false));
        assert!(!ctx.could_hit("/abs/path", false));
        assert!(!ctx.could_hit("src/app.py", false));
        assert_eq!(ctx.merging_rule("merge-pr", &repo), "merge-pr-no-job");
        assert_eq!(
            ctx.merging_rule("merge-default", &repo),
            "merge-default-no-job"
        );
        assert_eq!(ctx.merging_rule("sync-default", &repo), "sync-default");

        let _ = fs::create_dir_all(repo.join(".github/workflows"));
        let _ = fs::write(repo.join(".github/workflows/merge.yml"), "name: Merge\n");
        run_git(&repo, &["add", ".github/workflows/merge.yml"]);
        run_git(&repo, &["commit", "-q", "-m", "add merge job"]);
        assert_eq!(ctx.merging_rule("merge-pr", &repo), "merge-pr");

        run_git(&wt, &["checkout", "-q", "--detach", "HEAD"]);
        assert!(!ctx.lands_now(&wt.join("quality/thresholds.toml")));
        assert!(ctx.lands_now(Path::new("/tmp/no-repo-here-abc")));

        let broken_head = base.join("broken-head");
        let _ = fs::create_dir_all(broken_head.join(".git"));
        assert!(ctx.lands_now(&broken_head.join("quality/thresholds.toml")));

        assert!(
            ctx.classify(&repo.join("quality/thresholds.toml"), false, None)
                .is_some()
        );
        assert!(
            ctx.classify(
                &home_dir().join(".ratchet/attestations/reviewer.key"),
                false,
                None
            )
            .is_some_and(|h| h.group.name == "attestation-lock")
        );
        assert!(super::resolve_attestation_env(Some("/tmp/att-env")).is_some());
        assert!(super::resolve_attestation_env(Some("  ")).is_none());
        assert!(super::resolve_attestation_env(None).is_none());
        let mut att_ctx = ctx.clone();
        att_ctx.attestation_lock =
            crate::manifest::attestation_lock_manifest(Some(&base.join("custom-att")));
        assert!(
            att_ctx
                .classify(&base.join("custom-att/demo/x.sig.json"), false, None)
                .is_some_and(|h| h.group.name == "attestation-lock")
        );
        assert!(
            ctx.classify(&home_dir().join(".claude/settings.json"), false, None)
                .is_some()
        );
        assert!(
            ctx.classify(&home_dir().join("normal.txt"), false, None)
                .is_none()
        );
        assert!(
            ctx.classify(&repo.join(".git/hooks/pre-commit"), false, None)
                .is_some()
        );
        assert!(
            ctx.classify(Path::new("/opt/plugin/x.py"), false, None)
                .is_some()
        );
        assert!(ctx.classify(&wt, true, Some(&repo)).is_none());
        assert!(ctx.classify(&repo, true, Some(&base)).is_some());
        run_git(&repo, &["rm", "-q", "guards/manifest.toml"]);
        run_git(&repo, &["commit", "-q", "-m", "drop manifest"]);
        assert!(ctx.checkout_manifest(&repo).is_some());

        let invalid_repo = base.join("invalid-manifest");
        let _ = fs::create_dir_all(invalid_repo.join("guards"));
        run_git(&invalid_repo, &["init", "-q", "-b", "main"]);
        let _ = fs::write(invalid_repo.join("guards/manifest.toml"), "not valid toml");
        run_git(&invalid_repo, &["add", "."]);
        run_git(&invalid_repo, &["commit", "-q", "-m", "bad"]);
        assert!(ctx.checkout_manifest(&invalid_repo).is_none());

        let plain_repo = base.join("plain-repo");
        let _ = fs::create_dir_all(&plain_repo);
        run_git(&plain_repo, &["init", "-q", "-b", "main"]);
        let _ = fs::write(plain_repo.join("README.md"), "hi\n");
        run_git(&plain_repo, &["add", "."]);
        run_git(&plain_repo, &["commit", "-q", "-m", "init"]);
        assert!(ctx.checkout_manifest(&plain_repo).is_none());

        let _ = fs::write(
            plain_repo.join("ratchet.toml"),
            "[project]\nname = \"single\"\nschema_version = 1\n[[guard]]\nname = \"ratchets\"\nmode = \"deny\"\npaths = [\"quality/**\"]\n",
        );
        run_git(&plain_repo, &["add", "ratchet.toml"]);
        run_git(&plain_repo, &["commit", "-q", "-m", "single source"]);
        assert!(ctx.checkout_manifest(&plain_repo).is_some());

        let _ = fs::write(
            repo.join("ratchet.toml"),
            "[project]\nname = \"migrated\"\nschema_version = 1\n[[guard]]\nname = \"ratchets\"\nmode = \"deny\"\npaths = [\"quality/**\"]\n",
        );
        run_git(&repo, &["add", "ratchet.toml"]);
        run_git(
            &repo,
            &["commit", "-q", "-m", "migrate guards to ratchet.toml"],
        );
        assert!(ctx.checkout_manifest(&repo).is_some());
        assert_eq!(
            ctx.merging_rule("merge-pr", &plain_repo),
            "merge-pr-unadopted"
        );
        assert_eq!(
            ctx.merging_rule("merge-default", &plain_repo),
            "merge-default-unadopted"
        );
        assert_eq!(
            ctx.merging_rule("sync-default", &plain_repo),
            "sync-default-unadopted"
        );
        assert_eq!(ctx.merging_rule("other", &plain_repo), "other");
        assert_eq!(
            ctx.is_acting_file(&repo.join(".github/workflows/ci.yml"))
                .map(|(r, _)| r),
            Some("workflow-write")
        );
        assert_eq!(
            ctx.is_acting_file(&repo.join("AGENTS.md")).map(|(r, _)| r),
            Some("instructions-write")
        );
        assert_eq!(
            ctx.is_acting_file(&repo.join(".claude/rules/a.md"))
                .map(|(r, _)| r),
            Some("instructions-write")
        );
        assert_eq!(
            ctx.is_acting_file(&repo.join(".agents/playbooks/p.md"))
                .map(|(r, _)| r),
            Some("instructions-write")
        );
        assert_eq!(ctx.is_acting_file(&repo), None);
        assert_eq!(ctx.is_acting_file(&repo.join("src/app.py")), None);
        assert_eq!(
            ctx.is_acting_file(&repo.join("file:/../.github/workflows/pwn.yml")),
            Some(("workflow-write", String::from(".github/workflows/pwn.yml")))
        );
        assert_eq!(
            ctx.is_acting_file(&repo.join("file:/../AGENTS.md")),
            Some(("instructions-write", String::from("AGENTS.md")))
        );
        assert_eq!(
            ctx.is_acting_file(&repo.join("http://a/../../.github/workflows/pwn.yml")),
            Some(("workflow-write", String::from(".github/workflows/pwn.yml")))
        );
        assert_eq!(
            ctx.is_acting_file(&repo.join("a?mode=ro/../AGENTS.md")),
            Some(("instructions-write", String::from("AGENTS.md")))
        );
        assert_eq!(
            ctx.is_acting_file(&PathBuf::from(format!(
                "{}/AGENTS.md?mode=ro",
                repo.to_string_lossy()
            ))),
            None
        );
        assert_eq!(
            ctx.is_acting_file(Path::new("https://example.com/.gemini/rules.md")),
            None
        );
        assert_eq!(super::resolve_filesystem_target(""), None);
        assert_eq!(super::resolve_filesystem_target(":memory:"), None);
        assert_eq!(super::resolve_filesystem_target("sqlite::memory:"), None);
        assert_eq!(
            super::resolve_filesystem_target("sqlite:///tmp/test.db").as_deref(),
            Some("/tmp/test.db")
        );
        assert_eq!(
            super::resolve_filesystem_target("sqlite:/tmp/test.db?cache=shared").as_deref(),
            Some("/tmp/test.db")
        );
        assert_eq!(
            super::resolve_filesystem_target("sqlite:/tmp/test.db?mode=ro").as_deref(),
            Some("/tmp/test.db")
        );
        assert_eq!(
            super::resolve_filesystem_target("file://localhost/tmp/a.db").as_deref(),
            Some("/tmp/a.db")
        );
        assert_eq!(
            super::resolve_filesystem_target("file:///tmp/a.db#frag").as_deref(),
            Some("/tmp/a.db")
        );
        assert_eq!(
            super::resolve_filesystem_target("file://remote/share/a.db"),
            None
        );
        assert_eq!(
            super::resolve_filesystem_target("file:/home/u/.gemini/db?mode=ro").as_deref(),
            Some("/home/u/.gemini/db")
        );
        assert_eq!(
            super::resolve_filesystem_target("file:///tmp/CLAU%44E.md?immutable=1").as_deref(),
            Some("/tmp/CLAUDE.md")
        );
        assert_eq!(
            super::resolve_filesystem_target("file:///tmp/a%2fb%ZZ?mode=ro").as_deref(),
            Some("/tmp/a/b%ZZ")
        );
        assert_eq!(
            super::resolve_filesystem_target("file:///tmp/a%2Fb?mode=ro").as_deref(),
            Some("/tmp/a/b")
        );
        assert_eq!(
            super::resolve_filesystem_target("postgres://localhost/db"),
            None
        );
        assert_eq!(super::resolve_filesystem_target("mailto:a@b.c"), None);
        assert_eq!(
            super::resolve_filesystem_target("plain/file.db?mode=ro").as_deref(),
            Some("plain/file.db?mode=ro")
        );
        assert_eq!(
            super::resolve_filesystem_target("plain/file.db?cache=shared").as_deref(),
            Some("plain/file.db?cache=shared")
        );
        assert_eq!(
            super::resolve_filesystem_target("custom:local/path").as_deref(),
            Some("custom:local/path")
        );
        assert_eq!(
            super::resolve_filesystem_target("crates/a/src/lib.rs:10").as_deref(),
            Some("crates/a/src/lib.rs:10")
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn detects_readonly_sqlite_uris_strictly() {
        assert!(super::is_readonly_sqlite_uri("file:/tmp/a.db?mode=ro"));
        assert!(super::is_readonly_sqlite_uri(
            "sqlite:/tmp/a.db?cache=shared&immutable=1#frag"
        ));
        assert!(!super::is_readonly_sqlite_uri("/tmp/a.db?mode=ro"));
        assert!(!super::is_readonly_sqlite_uri("file:/tmp/a.db"));
        assert!(!super::is_readonly_sqlite_uri("file:/tmp/../a.db?mode=ro"));
        assert!(!super::is_readonly_sqlite_uri("file:/tmp/a.db?mode=rw"));
    }
}
