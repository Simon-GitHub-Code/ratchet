use std::env;
use std::fs;
use std::path::{Component, Path, PathBuf};

use ratchet_core::git::{
    default_branch_names, find_repo_root, git_dirs, read_committed_manifest, read_head,
};

use crate::manifest::{
    Group, HOLDOUT_LOCK_PATH, Manifest, Scope, attestation_lock_manifest, git_state_manifest,
    parse_holdout_lock, parse_manifest,
};

#[derive(Debug, Clone)]
pub struct Hit {
    pub path: String,
    pub group: Group,
    pub canonical: PathBuf,
}

#[must_use]
pub fn canonicalize_loose(path: &Path) -> PathBuf {
    if let Ok(canon) = fs::canonicalize(path) {
        return canon;
    }
    let mut existing = path.to_path_buf();
    let mut suffix: Vec<std::ffi::OsString> = Vec::new();
    while !existing.exists() {
        let Some(name) = existing.file_name().map(std::ffi::OsStr::to_os_string) else {
            break;
        };
        suffix.push(name);
        let _ = existing.pop();
    }
    let mut base = fs::canonicalize(&existing).unwrap_or(existing);
    for part in suffix.into_iter().rev() {
        base.push(part);
    }
    normalize_lexical(&base)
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

fn expand_word_with_tmpdir(word: &str, tmpdir: Option<&str>) -> String {
    let home = home_dir();
    let expanded_tilde = if word == "~" {
        home.to_string_lossy().into_owned()
    } else if let Some(rest) = word.strip_prefix("~/") {
        format!("{}/{rest}", home.to_string_lossy())
    } else {
        String::from(word)
    };
    if let Some(dir) = tmpdir.filter(|s| !s.is_empty()) {
        if let Some(rest) = expanded_tilde.strip_prefix("$TMPDIR/") {
            return format!("{dir}/{rest}");
        }
        if expanded_tilde == "$TMPDIR" {
            return String::from(dir);
        }
    }
    expanded_tilde
}

#[must_use]
pub fn expand_word(word: &str) -> String {
    expand_word_with_tmpdir(word, env::var("TMPDIR").ok().as_deref())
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
    #[allow(clippy::too_many_lines)]
    pub fn classify(
        &self,
        path: &Path,
        destructive: bool,
        removing_from: Option<&Path>,
    ) -> Option<Hit> {
        let canonical = canonicalize_loose(path);
        let canon_str = canonical.to_string_lossy();
        if let Some(group) = match_manifest(
            &self.attestation_lock,
            &canon_str,
            destructive,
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
            if let Some(group) =
                match_manifest(&self.attestation_lock, &rel_str, destructive, Scope::Home)
            {
                return Some(Hit {
                    path: format!("~/{rel_str}"),
                    group: group.clone(),
                    canonical,
                });
            }
            if let Some(group) =
                match_manifest(&self.session_manifest, &rel_str, destructive, Scope::Home)
            {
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
                if let Some(group) =
                    match_manifest(&holdout, &rel_str, destructive, Scope::Repository)
                {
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
                if let Some(group) =
                    match_manifest(&locked, &rel_str, destructive, Scope::Repository)
                {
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
                if let Some(group) =
                    match_manifest(&self.git_state, &rel_str, destructive, Scope::Repository)
                {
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
    pub fn lands_now(&self, path: &Path) -> bool {
        let canonical = canonicalize_loose(path);
        let Some(root) = find_repo_root(&canonical) else {
            return true;
        };
        let defaults = default_branch_names(&root);
        let branch = git_dirs(&root)
            .and_then(|dirs| read_head(&dirs.git_dir))
            .and_then(|head| head.branch().map(String::from));
        match branch {
            Some(name) => defaults.iter().any(|d| d == &name),
            None => false,
        }
    }

    #[must_use]
    pub fn on_default_branch(&self, cwd: &Path) -> bool {
        let canonical = canonicalize_loose(cwd);
        let Some(root) = find_repo_root(&canonical) else {
            return false;
        };
        let defaults = default_branch_names(&root);
        git_dirs(&root)
            .and_then(|dirs| read_head(&dirs.git_dir))
            .and_then(|head| head.branch().map(String::from))
            .is_some_and(|name| defaults.iter().any(|d| d == &name))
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
    let committed = read_committed_manifest(root)?;
    let parsed = parse_manifest(&committed.text).ok()?;
    Some(if committed.gone {
        parsed.as_gone()
    } else {
        parsed
    })
}

fn match_manifest<'a>(
    manifest: &'a Manifest,
    relative: &str,
    destructive: bool,
    scope: Scope,
) -> Option<&'a Group> {
    if destructive {
        manifest.group_below(relative, scope)
    } else {
        manifest.group_of(relative, scope)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::{
        RepoGuardContext, canonicalize_loose, expand_word, expand_word_with_tmpdir, home_dir,
        is_disposable_checkout, normalize_lexical, temp_roots_with,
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
    fn canonicalize_expand_and_disposable_checks() {
        assert_eq!(normalize_lexical(Path::new("./a/../b")), PathBuf::from("b"));
        assert_eq!(canonicalize_loose(Path::new("")), PathBuf::from(""));
        let nonexist = Path::new("/tmp/ratchet-nonexistent-xyz/sub/file.txt");
        assert!(canonicalize_loose(nonexist).ends_with("sub/file.txt"));
        assert_ne!(expand_word("~"), "");
        assert!(expand_word("~/foo").ends_with("/foo"));
        assert_eq!(expand_word("rel/path"), "rel/path");
        assert_eq!(
            expand_word_with_tmpdir("$TMPDIR", Some("/var/tmp")),
            "/var/tmp"
        );
        assert_eq!(
            expand_word_with_tmpdir("$TMPDIR/sub", Some("/var/tmp")),
            "/var/tmp/sub"
        );
        assert_eq!(expand_word_with_tmpdir("plain", Some("/var/tmp")), "plain");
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
        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "-q", "-m", "init"]);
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
        assert!(!ctx.on_default_branch(Path::new("/")));
        assert!(ctx.lands_now(&repo.join("quality/thresholds.toml")));
        assert!(!ctx.lands_now(&wt.join("quality/thresholds.toml")));
        run_git(&wt, &["checkout", "-q", "--detach", "HEAD"]);
        assert!(!ctx.lands_now(&wt.join("quality/thresholds.toml")));
        assert!(ctx.lands_now(Path::new("/tmp/no-repo-here-abc")));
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
        assert_eq!(ctx.is_acting_file(&repo.join("src/app.py")), None);

        let _ = fs::remove_dir_all(&base);
    }
}
