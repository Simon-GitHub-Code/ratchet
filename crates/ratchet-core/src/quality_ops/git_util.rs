use crate::config::glob_matches;
use crate::git::{atomic_write, default_branch_and_oid, git_output};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

pub(super) fn matches_any_glob(path: &str, patterns: &[String]) -> bool {
    patterns.iter().any(|p| glob_matches(p, path))
}

pub(super) fn matches_any_glob_str(path: &str, patterns: &[&str]) -> bool {
    patterns.iter().any(|p| glob_matches(p, path))
}

pub(super) fn has_ext_ci(path: &str, ext: &str) -> bool {
    Path::new(path)
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case(ext))
}

pub(super) fn path_to_posix(path: &Path) -> String {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(os) => Some(os.to_string_lossy().into_owned()),
            Component::ParentDir => Some(String::from("..")),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

pub(super) fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

pub(super) fn canon_or_keep(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

pub(super) fn normalize_rel_within_root(raw: &str, root: &Path) -> Option<String> {
    let cleaned = raw.trim().replace('\\', "/");
    if cleaned.is_empty() {
        return None;
    }
    let resolved_root = canon_or_keep(root);
    let candidate = Path::new(&cleaned);
    let joined = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        resolved_root.join(candidate)
    };
    let normalized = fs::canonicalize(&joined).unwrap_or_else(|_| lexical_normalize(&joined));
    let rel = normalized.strip_prefix(&resolved_root).ok()?;
    let posix = path_to_posix(rel);
    (!posix.is_empty() && posix != ".").then_some(posix)
}

pub(super) fn resolve_under(root: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
    }
}

pub(super) fn safe_atomic_write(path: &Path, content: &str) -> bool {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty())
        && fs::create_dir_all(parent).is_err()
    {
        return false;
    }
    atomic_write(path, content)
}

pub(super) fn walk_files_recursive(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut sorted: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    sorted.sort();
    for path in sorted {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if matches!(
            name,
            ".git"
                | "__pycache__"
                | ".venv"
                | "node_modules"
                | "target"
                | ".mypy_cache"
                | ".ruff_cache"
        ) {
            continue;
        }
        if path.is_dir() {
            walk_files_recursive(&path, out);
        } else {
            out.push(path);
        }
    }
}

pub(super) fn git_raw_output(cwd: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

pub(super) fn resolve_base_commit(root: &Path, explicit: Option<&str>) -> Option<String> {
    if let Some(r) = explicit {
        return git_output(root, &["rev-parse", "--verify", r])
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
    }
    let mut candidates: Vec<String> = default_branch_and_oid(root)
        .map(|(b, _)| vec![b])
        .unwrap_or_default();
    candidates.extend(
        ["main", "master", "origin/main", "origin/master", "HEAD~1"]
            .into_iter()
            .map(str::to_owned),
    );
    candidates.into_iter().find_map(|c| {
        git_output(root, &["merge-base", "HEAD", &c])
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    })
}

pub(super) fn git_show_file(root: &Path, rev: &str, rel_path: &str) -> Option<String> {
    git_raw_output(root, &["show", &format!("{rev}:{rel_path}")])
}

pub(super) fn git_tracked_files(root: &Path) -> Option<Vec<String>> {
    let raw = git_raw_output(root, &["ls-files", "-z"])?;
    let mut files: Vec<String> = raw
        .split('\0')
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    files.sort();
    files.dedup();
    Some(files)
}

pub(super) fn parse_git_ls_files_tagged(
    root: &Path,
    raw: Option<String>,
) -> (Vec<String>, Vec<String>) {
    let Some(raw) = raw else {
        let mut disk = Vec::new();
        walk_files_recursive(root, &mut disk);
        let mut files: Vec<String> = disk
            .into_iter()
            .filter_map(|p| p.strip_prefix(root).ok().map(path_to_posix))
            .collect();
        files.sort();
        files.dedup();
        return (files, Vec::new());
    };
    let mut deleted = BTreeSet::new();
    let mut untracked = Vec::new();
    let mut entries = Vec::new();
    for rec in raw.split('\0').filter(|s| s.len() > 2) {
        let tag = rec.as_bytes()[0];
        let path = &rec[2..];
        if tag == b'R' {
            deleted.insert(path);
        } else {
            if tag == b'?' {
                untracked.push(path.to_owned());
            }
            entries.push(path);
        }
    }
    let mut files: Vec<String> = entries
        .into_iter()
        .filter(|p| !deleted.contains(p))
        .map(str::to_owned)
        .collect();
    files.sort();
    files.dedup();
    (files, untracked)
}

pub(super) fn git_seen_files(root: &Path) -> Vec<String> {
    let raw = git_raw_output(
        root,
        &[
            "ls-files",
            "-z",
            "-t",
            "--cached",
            "--deleted",
            "--others",
            "--exclude-standard",
        ],
    );
    parse_git_ls_files_tagged(root, raw).0
}

pub(super) fn parse_git_status_porcelain_z(raw: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut it = raw.split('\0');
    while let Some(rec) = it.next() {
        if rec.len() > 3 {
            let x = rec.as_bytes()[0];
            out.push(&rec[3..]);
            if matches!(x, b'R' | b'C') {
                let _ = it.next();
            }
        }
    }
    out
}

pub(super) fn git_changed_and_seen_files(root: &Path, base: &str) -> (Vec<String>, Vec<String>) {
    let (committed, dirty, ls_raw) = std::thread::scope(|s| {
        let h_committed = (base != "HEAD").then(|| {
            s.spawn(|| {
                git_raw_output(
                    root,
                    &[
                        "diff",
                        "--name-only",
                        "-z",
                        "--no-renames",
                        "--diff-filter=d",
                        base,
                        "HEAD",
                    ],
                )
            })
        });
        let h_dirty = s.spawn(|| {
            git_raw_output(
                root,
                &["status", "--porcelain=v1", "-z", "-uno", "--no-renames"],
            )
        });
        let ls_raw = git_raw_output(
            root,
            &[
                "ls-files",
                "-z",
                "-t",
                "--cached",
                "--deleted",
                "--others",
                "--exclude-standard",
            ],
        );
        let committed = h_committed.and_then(|h| h.join().ok().flatten());
        let dirty = h_dirty.join().ok().flatten();
        (committed, dirty, ls_raw)
    });
    let (all_files, untracked) = parse_git_ls_files_tagged(root, ls_raw);
    let mut set = BTreeSet::new();
    if let Some(raw) = committed {
        for item in raw
            .split('\0')
            .filter(|s| !s.is_empty() && root.join(s).is_file())
        {
            set.insert(item.to_owned());
        }
    }
    if let Some(raw) = dirty {
        for item in parse_git_status_porcelain_z(&raw)
            .into_iter()
            .filter(|s| root.join(s).is_file())
        {
            set.insert(item.to_owned());
        }
    }
    set.extend(untracked);
    (set.into_iter().collect(), all_files)
}

pub(super) fn git_changed_files(root: &Path, base: &str) -> Vec<String> {
    git_changed_and_seen_files(root, base).0
}
