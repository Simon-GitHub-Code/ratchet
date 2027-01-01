use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::json::{JsonValue, parse_json};

pub const MANIFEST_PATH: &str = "guards/manifest.toml";
pub const MANIFEST_CACHE: &str = ".ratchet-manifest-cache.json";
pub const MAIN_BRANCHES: [&str; 2] = ["main", "master"];

const FALLBACK_REFS: [&str; 4] = [
    "refs/remotes/origin/main",
    "refs/remotes/origin/master",
    "refs/heads/main",
    "refs/heads/master",
];
const REMOTE_HEAD: &str = "refs/remotes/origin/HEAD";
const MAX_SYMREF_DEPTH: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitDirs {
    pub git_dir: PathBuf,
    pub common_dir: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeadState {
    Symbolic(String),
    Detached(String),
}

impl HeadState {
    #[must_use]
    pub fn branch(&self) -> Option<&str> {
        match self {
            Self::Symbolic(r) => r.strip_prefix("refs/heads/"),
            Self::Detached(_) => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommittedManifest {
    pub text: String,
    pub gone: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeBaseFile {
    pub text: Option<String>,
    pub siblings: Vec<String>,
}

#[must_use]
pub fn find_repo_root(path: &Path) -> Option<PathBuf> {
    let mut current = if path.is_file() {
        path.parent().unwrap_or(path).to_path_buf()
    } else {
        path.to_path_buf()
    };
    loop {
        if current.join(".git").exists() {
            return Some(current);
        }
        if !current.pop() {
            return None;
        }
    }
}

fn resolve_pointer(base: &Path, raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let candidate = Path::new(trimmed);
    let target = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        base.join(candidate)
    };
    let canonical = fs::canonicalize(&target).unwrap_or(target);
    canonical.is_dir().then_some(canonical)
}

#[must_use]
pub fn git_dirs(repo_root: &Path) -> Option<GitDirs> {
    let marker = repo_root.join(".git");
    if marker.is_dir() {
        let dir = fs::canonicalize(&marker).unwrap_or(marker);
        return Some(GitDirs {
            git_dir: dir.clone(),
            common_dir: dir,
        });
    }
    if !marker.is_file() {
        return None;
    }
    let content = fs::read_to_string(&marker).ok()?;
    let first = content.lines().next()?.trim();
    let raw = first.strip_prefix("gitdir:")?.trim();
    let git_dir = resolve_pointer(repo_root, raw)?;
    let commondir_file = git_dir.join("commondir");
    let common_dir = if commondir_file.is_file() {
        let rel = fs::read_to_string(&commondir_file).ok()?;
        resolve_pointer(&git_dir, &rel).unwrap_or_else(|| git_dir.clone())
    } else {
        git_dir.clone()
    };
    Some(GitDirs {
        git_dir,
        common_dir,
    })
}

#[must_use]
pub fn read_head(git_dir: &Path) -> Option<HeadState> {
    let raw = fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(target) = trimmed.strip_prefix("ref:") {
        return Some(HeadState::Symbolic(String::from(target.trim())));
    }
    Some(HeadState::Detached(String::from(trimmed)))
}

fn read_packed_ref(common_dir: &Path, ref_name: &str) -> Option<String> {
    let content = fs::read_to_string(common_dir.join("packed-refs")).ok()?;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('^') {
            continue;
        }
        if let Some((oid, name)) = trimmed.split_once(' ')
            && name.trim() == ref_name
        {
            return Some(String::from(oid));
        }
    }
    None
}

fn read_loose_ref(dir: &Path, ref_name: &str) -> Option<String> {
    let path = dir.join(ref_name);
    if !path.is_file() {
        return None;
    }
    let raw = fs::read_to_string(path).ok()?;
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| String::from(trimmed))
}

#[must_use]
pub fn resolve_ref(git_dir: &Path, common_dir: &Path, ref_name: &str) -> Option<String> {
    let mut current = String::from(ref_name);
    for _ in 0..MAX_SYMREF_DEPTH {
        let raw = read_loose_ref(git_dir, &current)
            .or_else(|| read_loose_ref(common_dir, &current))
            .or_else(|| read_packed_ref(common_dir, &current))?;
        if let Some(target) = raw.strip_prefix("ref:") {
            current = String::from(target.trim());
        } else {
            return Some(raw);
        }
    }
    None
}

fn read_symref_target(git_dir: &Path, common_dir: &Path, ref_name: &str) -> Option<String> {
    let raw = read_loose_ref(git_dir, ref_name).or_else(|| read_loose_ref(common_dir, ref_name))?;
    raw.strip_prefix("ref:")
        .map(|target| String::from(target.trim()))
}

fn default_branch_with_dirs(repo_root: &Path) -> Option<(GitDirs, String, String)> {
    let dirs = git_dirs(repo_root)?;
    if let Some(remote_target) = read_symref_target(&dirs.git_dir, &dirs.common_dir, REMOTE_HEAD)
        && let Some(oid) = resolve_ref(&dirs.git_dir, &dirs.common_dir, &remote_target)
    {
        return Some((dirs, remote_target, oid));
    }
    for candidate in FALLBACK_REFS {
        if let Some(oid) = resolve_ref(&dirs.git_dir, &dirs.common_dir, candidate) {
            return Some((dirs, String::from(candidate), oid));
        }
    }
    if let Some(HeadState::Symbolic(ref_name)) = read_head(&dirs.git_dir)
        && let Some(oid) = resolve_ref(&dirs.git_dir, &dirs.common_dir, &ref_name)
    {
        return Some((dirs, ref_name, oid));
    }
    None
}

#[must_use]
pub fn default_branch_and_oid(repo_root: &Path) -> Option<(String, String)> {
    default_branch_with_dirs(repo_root).map(|(_, ref_name, oid)| (ref_name, oid))
}

#[must_use]
pub fn default_branch_names(repo_root: &Path) -> Vec<String> {
    let mut names: Vec<String> = MAIN_BRANCHES.iter().map(|s| String::from(*s)).collect();
    if let Some((ref_name, _)) = default_branch_and_oid(repo_root) {
        let stripped = ref_name
            .strip_prefix("refs/remotes/origin/")
            .or_else(|| ref_name.strip_prefix("refs/heads/"))
            .unwrap_or(&ref_name);
        if !stripped.is_empty() && !names.iter().any(|n| n == stripped) {
            names.push(String::from(stripped));
        }
    }
    names
}

#[must_use]
pub fn git_output(cwd: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(args)
        .output()
        .ok()
        .filter(|done| done.status.success())?;
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn cache_disabled(common_dir: &Path) -> bool {
    let replace_dir = common_dir.join("refs").join("replace");
    if replace_dir.is_dir()
        && fs::read_dir(&replace_dir).is_ok_and(|mut entries| entries.next().is_some())
    {
        return true;
    }
    let packed = common_dir.join("packed-refs");
    packed.is_file() && fs::read_to_string(packed).is_ok_and(|text| text.contains(" refs/replace/"))
}

enum CacheHit {
    Miss,
    Absent,
    Present(CommittedManifest),
}

fn read_manifest_cache(path: &Path, expected_ref: &str, expected_oid: &str) -> CacheHit {
    let Ok(text) = fs::read_to_string(path) else {
        return CacheHit::Miss;
    };
    let Ok(value) = parse_json(&text) else {
        return CacheHit::Miss;
    };
    if value.get("ref").and_then(JsonValue::as_str) != Some(expected_ref)
        || value.get("oid").and_then(JsonValue::as_str) != Some(expected_oid)
    {
        return CacheHit::Miss;
    }
    let Some(present) = value.get("present").and_then(JsonValue::as_bool) else {
        return CacheHit::Miss;
    };
    if !present {
        return CacheHit::Absent;
    }
    let (Some(body), Some(gone)) = (
        value.get("text").and_then(JsonValue::as_str),
        value.get("gone").and_then(JsonValue::as_bool),
    ) else {
        return CacheHit::Miss;
    };
    CacheHit::Present(CommittedManifest {
        text: String::from(body),
        gone,
    })
}

#[must_use]
pub fn atomic_write(path: &Path, content: &str) -> bool {
    let Some(parent) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) else {
        return false;
    };
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let tmp = parent.join(format!(".{name}.{}.tmp", std::process::id()));
    if fs::write(&tmp, content).is_err() {
        return false;
    }
    fs::rename(&tmp, path).is_ok()
}

fn write_manifest_cache(path: &Path, ref_name: &str, oid: &str, found: Option<&CommittedManifest>) {
    let (present, text, gone) = match found {
        Some(item) => (true, JsonValue::Str(item.text.clone()), item.gone),
        None => (false, JsonValue::Null, false),
    };
    let payload = JsonValue::Object(vec![
        (String::from("gone"), JsonValue::Bool(gone)),
        (String::from("oid"), JsonValue::Str(String::from(oid))),
        (String::from("present"), JsonValue::Bool(present)),
        (String::from("ref"), JsonValue::Str(String::from(ref_name))),
        (String::from("text"), text),
    ]);
    let mut rendered = payload.to_json();
    rendered.push('\n');
    let _ = atomic_write(path, &rendered);
}

#[must_use]
pub fn read_committed_manifest(repo_root: &Path) -> Option<CommittedManifest> {
    let (dirs, ref_name, oid) = default_branch_with_dirs(repo_root)?;
    let cache_path =
        (!cache_disabled(&dirs.common_dir)).then(|| dirs.common_dir.join(MANIFEST_CACHE));
    if let Some(ref path) = cache_path {
        match read_manifest_cache(path, &ref_name, &oid) {
            CacheHit::Present(cached) => return Some(cached),
            CacheHit::Absent => return None,
            CacheHit::Miss => {}
        }
    }
    let spec = format!("{ref_name}:{MANIFEST_PATH}");
    let found = if let Some(text) = git_output(repo_root, &["show", &spec]) {
        Some(CommittedManifest { text, gone: false })
    } else {
        let last = git_output(
            repo_root,
            &[
                "-c",
                "log.follow=false",
                "log",
                "-1",
                "--format=%H",
                "--diff-filter=AM",
                &ref_name,
                "--",
                MANIFEST_PATH,
            ],
        )
        .map(|s| String::from(s.trim()))
        .filter(|s| !s.is_empty());
        last.and_then(|commit| {
            let old_spec = format!("{commit}:{MANIFEST_PATH}");
            git_output(repo_root, &["show", &old_spec])
                .map(|text| CommittedManifest { text, gone: true })
        })
    };
    if let Some(ref path) = cache_path {
        write_manifest_cache(path, &ref_name, &oid, found.as_ref());
    }
    found
}

#[must_use]
pub fn read_committed_ratchet_config(repo_root: &Path) -> Option<String> {
    let (ref_name, _) = default_branch_and_oid(repo_root)?;
    let spec = format!("{ref_name}:{}", crate::CONFIG_FILENAME);
    git_output(repo_root, &["show", &spec])
}

#[must_use]
pub fn merge_base_file(repo_root: &Path, relative: &str) -> Option<MergeBaseFile> {
    let (ref_name, _) = default_branch_and_oid(repo_root)?;
    let commit = git_output(repo_root, &["merge-base", &ref_name, "HEAD"])
        .map(|s| String::from(s.trim()))
        .filter(|s| !s.is_empty())?;
    let parent = Path::new(relative)
        .parent()
        .and_then(Path::to_str)
        .unwrap_or("");
    let file_name = Path::new(relative).file_name().and_then(|n| n.to_str())?;
    let dir_arg = if parent.is_empty() {
        None
    } else {
        Some(format!("{parent}/"))
    };
    let mut args = vec!["ls-tree", "--full-tree", "-z", "--name-only", &commit];
    if let Some(ref dir) = dir_arg {
        args.push(dir);
    }
    let listing = git_output(repo_root, &args)?;
    let siblings: Vec<String> = listing
        .split('\0')
        .filter(|entry| !entry.is_empty())
        .filter_map(|entry| Path::new(entry).file_name().and_then(|n| n.to_str()))
        .map(String::from)
        .collect();
    if !siblings.iter().any(|name| name == file_name) {
        return Some(MergeBaseFile {
            text: None,
            siblings,
        });
    }
    let spec = format!("{commit}:{relative}");
    let text = git_output(repo_root, &["show", &spec])?;
    Some(MergeBaseFile {
        text: Some(text),
        siblings,
    })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::{
        CommittedManifest, HeadState, MANIFEST_CACHE, MANIFEST_PATH, atomic_write,
        default_branch_and_oid, default_branch_names, find_repo_root, git_dirs, git_output,
        merge_base_file, read_committed_manifest, read_head, resolve_ref,
    };

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "ratchet-core-git-{label}-{}-{id}",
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
        assert!(status.is_ok_and(|s| s.success()), "git {args:?} failed");
    }

    fn init_repo(dir: &Path, branch: &str) {
        run_git(dir, &["init", "-q", "-b", branch]);
        let _ = fs::write(dir.join("README.md"), "hello\n");
        run_git(dir, &["add", "README.md"]);
        run_git(dir, &["commit", "-q", "-m", "init"]);
    }

    #[test]
    fn find_root_git_dirs_head_and_worktree() -> Result<(), String> {
        let base = temp_dir("worktree");
        let repo = base.join("repo");
        let wt = base.join("wt");
        let _ = fs::create_dir_all(&repo);
        init_repo(&repo, "main");
        run_git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feat/x",
                &wt.to_string_lossy(),
            ],
        );

        let sub = repo.join("a").join("b");
        let _ = fs::create_dir_all(&sub);
        let file = sub.join("f.txt");
        let _ = fs::write(&file, "x");
        assert_eq!(find_repo_root(&file), Some(repo.clone()));
        assert_eq!(find_repo_root(&sub), Some(repo.clone()));
        assert_eq!(find_repo_root(Path::new("/")), None);
        assert_eq!(default_branch_names(Path::new("/")), vec!["main", "master"]);
        assert_eq!(default_branch_names(&repo), vec!["main", "master"]);

        let dirs = git_dirs(&repo).ok_or("no main dirs")?;
        assert_eq!(dirs.git_dir, dirs.common_dir);
        let head = read_head(&dirs.git_dir);
        assert_eq!(
            head,
            Some(HeadState::Symbolic(String::from("refs/heads/main")))
        );
        assert_eq!(head.as_ref().and_then(HeadState::branch), Some("main"));

        let wt_dirs = git_dirs(&wt).ok_or("no wt dirs")?;
        assert_ne!(wt_dirs.git_dir, wt_dirs.common_dir);
        let wt_head = read_head(&wt_dirs.git_dir);
        assert_eq!(wt_head.as_ref().and_then(HeadState::branch), Some("feat/x"));

        run_git(&wt, &["checkout", "-q", "--detach", "HEAD"]);
        let det_dirs = git_dirs(&wt).ok_or("no det dirs")?;
        let det_head = read_head(&det_dirs.git_dir);
        assert!(det_head.is_some());
        assert_eq!(det_head.as_ref().and_then(HeadState::branch), None);

        let _ = fs::remove_dir_all(&base);
        Ok(())
    }

    #[test]
    fn refs_packed_symref_and_default_branch_resolution() -> Result<(), String> {
        let base = temp_dir("refs");
        let repo = base.join("repo");
        let _ = fs::create_dir_all(&repo);
        init_repo(&repo, "trunk");
        assert_eq!(default_branch_names(&repo), vec!["main", "master", "trunk"]);
        run_git(&repo, &["pack-refs", "--all"]);
        let dirs = git_dirs(&repo).ok_or("no dirs")?;
        let hash =
            resolve_ref(&dirs.git_dir, &dirs.common_dir, "refs/heads/trunk").ok_or("no oid")?;
        assert_eq!(
            resolve_ref(&dirs.git_dir, &dirs.common_dir, "refs/heads/nope"),
            None
        );
        let _ = fs::create_dir_all(dirs.common_dir.join("refs/remotes/origin"));
        let _ = fs::write(
            dirs.common_dir.join("refs/remotes/origin/HEAD"),
            "ref: refs/remotes/origin/trunk\n",
        );
        let _ = fs::write(
            dirs.common_dir.join("refs/remotes/origin/trunk"),
            format!("{hash}\n"),
        );
        let resolved = default_branch_and_oid(&repo);
        assert_eq!(
            resolved.as_ref().map(|(r, _)| r.as_str()),
            Some("refs/remotes/origin/trunk")
        );
        let _ = fs::write(
            dirs.common_dir.join("refs/heads/loop"),
            "ref: refs/heads/loop\n",
        );
        assert_eq!(
            resolve_ref(&dirs.git_dir, &dirs.common_dir, "refs/heads/loop"),
            None
        );
        let _ = fs::remove_dir_all(&base);
        Ok(())
    }

    #[test]
    fn manifest_cache_hit_miss_gone_replace_and_merge_base() -> Result<(), String> {
        let base = temp_dir("manifest");
        let repo = base.join("repo");
        let _ = fs::create_dir_all(&repo);
        init_repo(&repo, "main");
        assert_eq!(read_committed_manifest(&repo), None);
        assert_eq!(read_committed_manifest(&repo), None);

        let manifest_text = "[[group]]\nname = \"r\"\nreason = \"x\"\npaths = [\"quality/**\"]\n";
        let _ = fs::create_dir_all(repo.join("guards"));
        let _ = fs::write(repo.join(MANIFEST_PATH), manifest_text);
        let _ = fs::write(repo.join("GLOSSARY.md"), "# Glossary\n");
        let _ = fs::create_dir_all(repo.join("docs/adr"));
        let _ = fs::write(repo.join("docs/adr/0001-init.md"), "# Init\n");
        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "-q", "-m", "add manifest"]);

        let first = read_committed_manifest(&repo);
        assert_eq!(
            first,
            Some(CommittedManifest {
                text: String::from(manifest_text),
                gone: false
            })
        );
        let second = read_committed_manifest(&repo);
        assert_eq!(second, first);

        let mb_glossary = merge_base_file(&repo, "GLOSSARY.md").ok_or("no glossary")?;
        assert_eq!(mb_glossary.text.as_deref(), Some("# Glossary\n"));
        let mb_new_adr = merge_base_file(&repo, "docs/adr/0002-new.md").ok_or("no adr")?;
        assert_eq!(mb_new_adr.text, None);
        assert_eq!(mb_new_adr.siblings, vec![String::from("0001-init.md")]);
        assert_eq!(merge_base_file(&repo, ""), None);

        let dirs = git_dirs(&repo).ok_or("no dirs")?;
        let head_oid = git_output(&repo, &["rev-parse", "HEAD"])
            .map_or_else(String::new, |s| String::from(s.trim()));
        let cache_path = dirs.common_dir.join(MANIFEST_CACHE);
        let _ = fs::write(&cache_path, "not-json");
        assert_eq!(read_committed_manifest(&repo), first);
        let _ = fs::write(
            &cache_path,
            format!("{{\"ref\":\"refs/heads/main\",\"oid\":\"{head_oid}\"}}"),
        );
        assert_eq!(read_committed_manifest(&repo), first);
        let _ = fs::write(
            &cache_path,
            format!("{{\"ref\":\"refs/heads/main\",\"oid\":\"{head_oid}\",\"present\":true}}"),
        );
        assert_eq!(read_committed_manifest(&repo), first);

        let prev_oid = git_output(&repo, &["rev-parse", "HEAD~1"])
            .map_or_else(String::new, |s| String::from(s.trim()));
        let _ = fs::create_dir_all(dirs.common_dir.join("refs/replace"));
        let _ = fs::write(
            dirs.common_dir.join(format!("refs/replace/{prev_oid}")),
            format!("{head_oid}\n"),
        );
        assert_eq!(read_committed_manifest(&repo), first);
        let _ = fs::remove_dir_all(dirs.common_dir.join("refs/replace"));
        let _ = fs::write(
            dirs.common_dir.join("packed-refs"),
            format!(
                "# pack-refs with: peeled fully-peeled sorted\n{head_oid} refs/replace/{prev_oid}\n"
            ),
        );
        assert_eq!(read_committed_manifest(&repo), first);
        let _ = fs::remove_file(dirs.common_dir.join("packed-refs"));

        run_git(&repo, &["checkout", "-q", "--orphan", "orphan-branch"]);
        let _ = fs::write(repo.join("orphan.txt"), "x\n");
        run_git(&repo, &["add", "orphan.txt"]);
        run_git(&repo, &["commit", "-q", "-m", "orphan"]);
        assert_eq!(merge_base_file(&repo, "GLOSSARY.md"), None);
        run_git(&repo, &["checkout", "-q", "main"]);

        run_git(&repo, &["rm", "-q", MANIFEST_PATH]);
        run_git(&repo, &["commit", "-q", "-m", "delete manifest"]);
        let gone = read_committed_manifest(&repo);
        assert_eq!(
            gone,
            Some(CommittedManifest {
                text: String::from(manifest_text),
                gone: true
            })
        );
        let _ = fs::remove_dir_all(&base);
        Ok(())
    }

    #[test]
    fn edge_cases_for_malformed_git_files_and_atomic_write() {
        let base = temp_dir("edge");
        assert_eq!(git_dirs(&base), None);
        assert_eq!(default_branch_and_oid(&base), None);
        assert_eq!(read_committed_manifest(&base), None);
        assert_eq!(read_head(&base), None);
        assert_eq!(git_output(&base, &["status"]), None);
        assert_eq!(merge_base_file(&base, "GLOSSARY.md"), None);

        let _ = fs::write(base.join(".git"), [0xff, 0xfe]);
        assert_eq!(git_dirs(&base), None);
        let _ = fs::write(base.join(".git"), "");
        assert_eq!(git_dirs(&base), None);
        let _ = fs::write(base.join(".git"), "invalid\n");
        assert_eq!(git_dirs(&base), None);
        let _ = fs::write(base.join(".git"), "gitdir:   \n");
        assert_eq!(git_dirs(&base), None);

        let real_git = base.join("actual-git");
        let _ = fs::create_dir_all(&real_git);
        let _ = fs::write(base.join(".git"), "gitdir: actual-git\n");
        assert!(git_dirs(&base).is_some());
        let _ = fs::write(real_git.join("commondir"), [0xff, 0xfe]);
        assert_eq!(git_dirs(&base), None);
        let _ = fs::write(real_git.join("commondir"), "missing-common\n");
        assert!(git_dirs(&base).is_some());
        let _ = fs::write(real_git.join("HEAD"), [0xff, 0xfe]);
        assert_eq!(read_head(&real_git), None);
        let _ = fs::write(real_git.join("HEAD"), "   \n");
        assert_eq!(read_head(&real_git), None);
        let _ = fs::write(real_git.join("HEAD"), "ref: refs/heads/missing\n");
        assert_eq!(default_branch_and_oid(&base), None);

        assert!(!atomic_write(Path::new(""), "x"));
        assert!(!atomic_write(Path::new("/"), "x"));
        assert!(!atomic_write(Path::new("/tmp/.."), "x"));
        assert!(!atomic_write(&base.join("no-such-dir/file.txt"), "x"));
        let ok_file = base.join("ok.txt");
        assert!(atomic_write(&ok_file, "hello"));
        assert_eq!(fs::read_to_string(&ok_file).ok().as_deref(), Some("hello"));
        let _ = fs::remove_dir_all(&base);
    }
}
