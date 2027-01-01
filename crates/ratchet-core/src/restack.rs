use std::fmt::Write as _;
use std::path::Path;
use std::process::Command;

use crate::ci_ops::{append_jsonl, now_utc_iso};
use crate::git::{default_branch_names, find_repo_root, git_dirs, git_output, read_head};
use crate::json::JsonValue;

pub const RESTACK_LOG_NAME: &str = "ratchet-restack-log.jsonl";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestackOptions {
    pub onto: Option<String>,
    pub remote: String,
    pub push: bool,
    pub dry_run: bool,
}

impl Default for RestackOptions {
    fn default() -> Self {
        Self {
            onto: None,
            remote: String::from("origin"),
            push: false,
            dry_run: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestackReport {
    pub branch: String,
    pub onto: String,
    pub onto_oid: String,
    pub old_head: String,
    pub new_head: String,
    pub commits_replayed: usize,
    pub remote_lease_oid: Option<String>,
    pub pushed: bool,
    pub dry_run: bool,
}

impl RestackReport {
    #[must_use]
    pub fn to_json(&self) -> String {
        let lease = self
            .remote_lease_oid
            .as_ref()
            .map_or(JsonValue::Null, |v| JsonValue::Str(v.clone()));
        JsonValue::Object(vec![
            (String::from("branch"), JsonValue::Str(self.branch.clone())),
            (String::from("onto"), JsonValue::Str(self.onto.clone())),
            (
                String::from("onto_oid"),
                JsonValue::Str(self.onto_oid.clone()),
            ),
            (
                String::from("old_head"),
                JsonValue::Str(self.old_head.clone()),
            ),
            (
                String::from("new_head"),
                JsonValue::Str(self.new_head.clone()),
            ),
            (
                String::from("commits_replayed"),
                JsonValue::U64(self.commits_replayed as u64),
            ),
            (String::from("remote_lease_oid"), lease),
            (String::from("pushed"), JsonValue::Bool(self.pushed)),
            (String::from("dry_run"), JsonValue::Bool(self.dry_run)),
        ])
        .to_json()
    }

    #[must_use]
    pub fn format_text(&self) -> String {
        let mut out = String::new();
        let verb = if self.dry_run {
            "would restack"
        } else {
            "restacked"
        };
        let _ = writeln!(
            out,
            "ratchet restack: {verb} '{}' onto '{}' ({} commit(s), {} -> {})",
            self.branch,
            self.onto,
            self.commits_replayed,
            &self.old_head[..self.old_head.len().min(8)],
            &self.new_head[..self.new_head.len().min(8)]
        );
        if self.pushed {
            let _ = writeln!(out, "pushed with lease");
        }
        out
    }
}

fn git_run_bin(program: &str, root: &Path, args: &[&str]) -> Result<String, String> {
    let Ok(output) = Command::new(program)
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
    else {
        return Err(format!("failed to run {program} {}", args.join(" ")));
    };
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned());
    }
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let detail = if stderr.is_empty() { stdout } else { stderr };
    Err(format!("{program} {} failed: {detail}", args.join(" ")))
}

fn git_run(root: &Path, args: &[&str]) -> Result<String, String> {
    git_run_bin("git", root, args)
}

fn git_is_ancestor(root: &Path, ancestor: &str, descendant: &str) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["merge-base", "--is-ancestor", ancestor, descendant])
        .status()
        .is_ok_and(|s| s.success())
}

fn resolve_onto_ref(
    root: &Path,
    opts: &RestackOptions,
    defaults: &[String],
) -> Result<String, String> {
    if let Some(ref explicit) = opts.onto {
        return Ok(explicit.clone());
    }
    for name in defaults {
        let remote_ref = format!("{}/{name}", opts.remote);
        if git_output(root, &["rev-parse", "--verify", &remote_ref]).is_some() {
            return Ok(remote_ref);
        }
    }
    for name in defaults {
        if git_output(root, &["rev-parse", "--verify", name]).is_some() {
            return Ok(name.clone());
        }
    }
    Err(String::from(
        "could not resolve default branch target for restack (pass --onto <ref>)",
    ))
}

/// Safely rebase the current non-default feature branch onto its stack parent or default branch.
///
/// # Errors
///
/// Returns an error if the directory is not a clean git repo, HEAD is detached or on a default
/// branch, a rebase/merge is already active, the branch is unrelated or already merged into `onto`,
/// or `git rebase` / `git push --force-with-lease` fails.
pub fn run_restack(cwd: &Path, opts: &RestackOptions) -> Result<RestackReport, String> {
    let root = find_repo_root(cwd)
        .ok_or_else(|| format!("not inside a git repository: {}", cwd.display()))?;
    let Some(dirs) = git_dirs(&root) else {
        return Err(format!(
            "could not inspect git metadata for {}",
            root.display()
        ));
    };
    if dirs.git_dir.join("rebase-merge").exists()
        || dirs.git_dir.join("rebase-apply").exists()
        || dirs.git_dir.join("MERGE_HEAD").exists()
    {
        return Err(String::from(
            "another rebase or merge is already in progress",
        ));
    }
    let status = git_run(&root, &["status", "--porcelain"])?;
    if !status.is_empty() {
        return Err(String::from(
            "working tree is dirty; commit or stash changes before running ratchet restack",
        ));
    }
    let branch = read_head(&dirs.git_dir)
        .and_then(|h| h.branch().map(String::from))
        .ok_or_else(|| String::from("HEAD is detached; switch to a feature branch to restack"))?;
    let defaults = default_branch_names(&root);
    if defaults.iter().any(|d| d == &branch) {
        return Err(format!("refusing to restack default branch '{branch}'"));
    }
    let onto = resolve_onto_ref(&root, opts, &defaults)?;
    let onto_oid = git_run(&root, &["rev-parse", "--verify", &onto])?;
    if git_output(&root, &["merge-base", &onto, "HEAD"]).is_none() {
        return Err(format!(
            "branch '{branch}' shares no common ancestor with '{onto}'"
        ));
    }
    let range = format!("{onto}..HEAD");
    let count_raw = git_run(&root, &["rev-list", "--count", &range])?;
    let commits_replayed = count_raw.parse::<usize>().unwrap_or(0);
    if commits_replayed == 0 && git_is_ancestor(&root, "HEAD", &onto) {
        return Err(format!(
            "branch '{branch}' is already merged or up to date with '{onto}'"
        ));
    }
    let old_head = git_run(&root, &["rev-parse", "HEAD"])?;
    let remote_ref = format!("refs/remotes/{}/{branch}", opts.remote);
    let remote_lease_oid =
        git_output(&root, &["rev-parse", "--verify", &remote_ref]).map(|s| s.trim().to_owned());
    if opts.dry_run {
        return Ok(RestackReport {
            branch,
            onto,
            onto_oid,
            old_head: old_head.clone(),
            new_head: old_head,
            commits_replayed,
            remote_lease_oid,
            pushed: false,
            dry_run: true,
        });
    }
    git_run(&root, &["rebase", &onto])?;
    let new_head = git_run(&root, &["rev-parse", "HEAD"])?;
    if opts.push {
        let lease_arg = remote_lease_oid.as_ref().map_or_else(
            || String::from("--force-with-lease"),
            |oid| format!("--force-with-lease={branch}:{oid}"),
        );
        git_run(&root, &["push", &lease_arg, &opts.remote, &branch])?;
    }
    let lease_json = remote_lease_oid
        .as_ref()
        .map_or(JsonValue::Null, |v| JsonValue::Str(v.clone()));
    let record = JsonValue::Object(vec![
        (String::from("ts"), JsonValue::Str(now_utc_iso())),
        (String::from("branch"), JsonValue::Str(branch.clone())),
        (String::from("onto"), JsonValue::Str(onto.clone())),
        (String::from("onto_oid"), JsonValue::Str(onto_oid.clone())),
        (String::from("old_head"), JsonValue::Str(old_head.clone())),
        (String::from("new_head"), JsonValue::Str(new_head.clone())),
        (String::from("remote_lease_oid"), lease_json),
        (String::from("pushed"), JsonValue::Bool(opts.push)),
    ]);
    let _ = append_jsonl(&dirs.common_dir.join(RESTACK_LOG_NAME), &record);
    Ok(RestackReport {
        branch,
        onto,
        onto_oid,
        old_head,
        new_head,
        commits_replayed,
        remote_lease_oid,
        pushed: opts.push,
        dry_run: false,
    })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::{RESTACK_LOG_NAME, RestackOptions, run_restack};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "ratchet-restack-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::create_dir_all(&dir);
        dir
    }

    fn run_git(cwd: &Path, args: &[&str]) {
        let ok = Command::new("git")
            .arg("-C")
            .arg(cwd)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .status()
            .is_ok_and(|s| s.success());
        assert!(ok, "git {args:?} failed in {}", cwd.display());
    }

    #[test]
    fn restack_rebases_pushes_with_lease_and_refuses_unsafe_states() {
        let base = temp_dir("flow");
        let outside = base.join("outside");
        let _ = fs::create_dir_all(&outside);
        assert!(run_restack(&outside, &RestackOptions::default()).is_err());

        let origin = base.join("origin.git");
        let repo = base.join("repo");
        let _ = fs::create_dir_all(&origin);
        let _ = fs::create_dir_all(&repo);
        run_git(&origin, &["init", "--bare", "-q", "-b", "main"]);
        run_git(&repo, &["init", "-q", "-b", "main"]);
        run_git(&repo, &["config", "user.name", "Test"]);
        run_git(&repo, &["config", "user.email", "test@example.com"]);
        run_git(
            &repo,
            &["remote", "add", "origin", &origin.to_string_lossy()],
        );
        let _ = fs::write(repo.join("a.txt"), "base\n");
        run_git(&repo, &["add", "a.txt"]);
        run_git(&repo, &["commit", "-q", "-m", "init"]);
        run_git(&repo, &["push", "-q", "-u", "origin", "main"]);

        assert!(run_restack(&repo, &RestackOptions::default()).is_err());

        run_git(&repo, &["switch", "-q", "-c", "feat/stack"]);
        let _ = fs::write(repo.join("feat.txt"), "feat\n");
        run_git(&repo, &["add", "feat.txt"]);
        run_git(&repo, &["commit", "-q", "-m", "feat"]);
        run_git(&repo, &["push", "-q", "-u", "origin", "feat/stack"]);

        let _ = fs::write(repo.join("feat.txt"), "dirty\n");
        assert!(run_restack(&repo, &RestackOptions::default()).is_err());
        let _ = fs::write(repo.join("feat.txt"), "feat\n");

        run_git(&repo, &["switch", "-q", "main"]);
        let _ = fs::write(repo.join("a.txt"), "base2\n");
        run_git(&repo, &["add", "a.txt"]);
        run_git(&repo, &["commit", "-q", "-m", "advance main"]);
        run_git(&repo, &["push", "-q", "origin", "main"]);

        run_git(&repo, &["switch", "-q", "--detach", "HEAD"]);
        assert!(run_restack(&repo, &RestackOptions::default()).is_err());

        run_git(&repo, &["switch", "-q", "feat/stack"]);
        let dry = run_restack(
            &repo,
            &RestackOptions {
                onto: Some(String::from("origin/main")),
                remote: String::from("origin"),
                push: true,
                dry_run: true,
            },
        );
        assert!(dry.is_ok_and(|rep| {
            rep.dry_run
                && rep.to_json().contains("\"dry_run\":true")
                && rep.format_text().contains("would restack")
        }));

        let res = run_restack(
            &repo,
            &RestackOptions {
                onto: None,
                remote: String::from("origin"),
                push: true,
                dry_run: false,
            },
        );
        assert!(res.is_ok_and(|rep| {
            rep.pushed
                && rep.commits_replayed == 1
                && rep.old_head != rep.new_head
                && rep.to_json().contains("\"pushed\":true")
                && rep.format_text().contains("pushed with lease")
        }));
        let log = fs::read_to_string(repo.join(".git").join(RESTACK_LOG_NAME)).unwrap_or_default();
        assert!(log.contains("\"branch\":\"feat/stack\""));

        run_git(&repo, &["switch", "-q", "-c", "feat/merged", "origin/main"]);
        assert!(run_restack(&repo, &RestackOptions::default()).is_err());

        run_git(&repo, &["checkout", "-q", "--orphan", "feat/orphan"]);
        let _ = fs::write(repo.join("orphan.txt"), "o\n");
        run_git(&repo, &["add", "orphan.txt"]);
        run_git(&repo, &["commit", "-q", "-m", "orphan"]);
        assert!(run_restack(&repo, &RestackOptions::default()).is_err());

        let _ = fs::write(repo.join(".git/MERGE_HEAD"), "0000\n");
        assert!(run_restack(&repo, &RestackOptions::default()).is_err());
        let _ = fs::remove_file(repo.join(".git/MERGE_HEAD"));

        let no_remote = temp_dir("local-only");
        run_git(&no_remote, &["init", "-q", "-b", "main"]);
        run_git(&no_remote, &["config", "user.name", "Test"]);
        run_git(&no_remote, &["config", "user.email", "test@example.com"]);
        let _ = fs::write(no_remote.join("x.txt"), "1\n");
        run_git(&no_remote, &["add", "x.txt"]);
        run_git(&no_remote, &["commit", "-q", "-m", "init"]);
        run_git(&no_remote, &["switch", "-q", "-c", "feat/local"]);
        let _ = fs::write(no_remote.join("y.txt"), "2\n");
        run_git(&no_remote, &["add", "y.txt"]);
        run_git(&no_remote, &["commit", "-q", "-m", "local"]);
        assert!(run_restack(&no_remote, &RestackOptions::default()).is_ok());

        let no_default = temp_dir("no-default");
        run_git(&no_default, &["init", "-q", "-b", "feat/only"]);
        let _ = fs::write(no_default.join("z.txt"), "3\n");
        run_git(&no_default, &["add", "z.txt"]);
        run_git(&no_default, &["commit", "-q", "-m", "only"]);
        assert!(run_restack(&no_default, &RestackOptions::default()).is_err());
        assert_eq!(
            super::resolve_onto_ref(
                &no_default,
                &RestackOptions::default(),
                &[String::from("nonexistent"), String::from("feat/only")],
            )
            .as_deref(),
            Ok("feat/only")
        );
        assert!(
            super::resolve_onto_ref(
                &no_default,
                &RestackOptions::default(),
                &[String::from("nonexistent")],
            )
            .is_err()
        );
        assert!(
            super::git_run_bin("ratchet-nonexistent-git-bin", &no_default, &["status"]).is_err()
        );
        assert!(super::git_run_bin("false", &no_default, &[]).is_err());

        let corrupt = base.join("corrupt");
        let _ = fs::create_dir_all(&corrupt);
        let _ = fs::write(corrupt.join(".git"), "not a gitdir\n");
        assert!(run_restack(&corrupt, &RestackOptions::default()).is_err());

        let _ = fs::remove_dir_all(&base);
        let _ = fs::remove_dir_all(&no_remote);
        let _ = fs::remove_dir_all(&no_default);
    }
}
