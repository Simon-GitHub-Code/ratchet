use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::crypto::sha256_hex;
use crate::json::{JsonValue, parse_json};
use crate::pipeline::records::{QuoteDocument, check_quotes, load_record_files};
use crate::pipeline::{git_run, git_trimmed, git_with_stdin};

const PLUGIN_MANIFEST: &str = ".claude-plugin/plugin.json";
const COMMIT_FILE: &str = ".claude-plugin/commit";
const CHANGELOG: &str = "CHANGELOG.md";

fn parse_dotted(v: &str) -> Option<Vec<u64>> {
    let parts: Option<Vec<u64>> = v.split('.').map(|p| p.parse::<u64>().ok()).collect();
    parts.filter(|p| !p.is_empty())
}

fn version_in_commit(repo: &Path, commit: &str) -> Option<String> {
    let raw = git_run(repo, &["show", &format!("{commit}:{PLUGIN_MANIFEST}")])?;
    let val = parse_json(&raw).ok()?;
    val.get("version")
        .and_then(JsonValue::as_str)
        .map(str::to_owned)
}

fn bump_commit(repo: &Path, ref_name: &str, version: &str) -> Option<String> {
    let log = git_run(
        repo,
        &[
            "log",
            "--first-parent",
            "--format=%H",
            ref_name,
            "--",
            PLUGIN_MANIFEST,
        ],
    )?;
    for sha in log.lines().rev() {
        let trimmed = sha.trim();
        if !trimmed.is_empty() && version_in_commit(repo, trimmed).as_deref() == Some(version) {
            return Some(trimmed.to_owned());
        }
    }
    None
}

#[allow(clippy::missing_errors_doc)]
pub fn release_notes(repo: &Path, version: &str) -> Result<String, String> {
    let raw = fs::read_to_string(repo.join(CHANGELOG))
        .map_err(|_| format!("{CHANGELOG} cannot be read"))?;
    let heading = format!("## {version}");
    let lines: Vec<&str> = raw.lines().collect();
    let Some(pos) = lines.iter().position(|&l| l == heading) else {
        return Err(format!("{CHANGELOG} has no section {heading}"));
    };
    let mut body = Vec::new();
    for &line in &lines[pos + 1..] {
        if line.starts_with("## ") {
            break;
        }
        body.push(line);
    }
    let text = body.join("\n").trim().to_owned();
    if text.is_empty() {
        return Err(format!("{CHANGELOG} section {heading} is empty"));
    }
    Ok(text)
}

fn git_with_index(repo: &Path, idx_str: &str, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_INDEX_FILE", idx_str)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .ok_or_else(|| format!("git {} failed", args[0]))?;
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

#[allow(clippy::missing_errors_doc)]
pub fn release_bump(repo: &Path, existing_only: bool) -> Result<String, String> {
    let version = version_in_commit(repo, "HEAD").ok_or_else(|| {
        format!("{PLUGIN_MANIFEST} at HEAD is missing, not JSON or has no version")
    })?;
    let here = parse_dotted(&version)
        .ok_or_else(|| format!("the version {version} is not dotted numbers"))?;
    let tags = git_run(repo, &["tag", "--list", "v*"]).unwrap_or_default();
    let mut highest: Option<(Vec<u64>, String)> = None;
    for tag_name in tags.lines() {
        if let Some(stripped) = tag_name.strip_prefix('v')
            && let Some(parsed) = parse_dotted(stripped)
            && highest.as_ref().is_none_or(|(h, _)| parsed > *h)
        {
            highest = Some((parsed, tag_name.to_owned()));
        }
    }
    if let Some((ref high, ref name)) = highest
        && *high > here
    {
        return Err(format!(
            "the version {version} is not above the tagged {name}; versions only go up"
        ));
    }
    let tag = format!("v{version}");
    if git_trimmed(
        repo,
        &["rev-parse", "-q", "--verify", &format!("refs/tags/{tag}")],
    )
    .is_some()
    {
        return Ok(format!("exists {tag}"));
    }
    if existing_only {
        return Err(format!(
            "{tag} has no tag, and a manual run never makes one"
        ));
    }
    let _ = release_notes(repo, &version)?;
    let base = bump_commit(repo, "HEAD", &version).unwrap_or_default();
    let idx_path = std::env::temp_dir().join(format!(
        "ratchet-rel-idx-{}-{}.idx",
        std::process::id(),
        version.replace('.', "_")
    ));
    let idx_str = idx_path.to_string_lossy().into_owned();
    let blob = git_with_stdin(
        repo,
        &["hash-object", "-w", "--stdin"],
        &format!("{base}\n"),
    )
    .map(|s| s.trim().to_owned())
    .ok_or("git hash-object failed")?;
    let tree_res = git_with_index(repo, &idx_str, &["read-tree", &base])
        .and_then(|_| {
            git_with_index(
                repo,
                &idx_str,
                &[
                    "update-index",
                    "--add",
                    "--cacheinfo",
                    &format!("100644,{blob},{COMMIT_FILE}"),
                ],
            )
        })
        .and_then(|_| git_with_index(repo, &idx_str, &["write-tree"]));
    let _ = fs::remove_file(&idx_path);
    let tree = tree_res?;
    let msg = format!("release: {tag}");
    let commit = git_trimmed(repo, &["commit-tree", &tree, "-p", &base, "-m", &msg])
        .ok_or("git commit-tree failed")?;
    let _ = git_run(repo, &["tag", &tag, &commit]).ok_or("git tag failed")?;
    Ok(format!("created {tag} {commit}"))
}

fn tree_without_commit_file(repo: &Path, commit: &str) -> Option<String> {
    let listing = git_run(repo, &["ls-tree", "-r", commit])?;
    let suffix = format!("\t{COMMIT_FILE}");
    let kept: Vec<&str> = listing.lines().filter(|l| !l.ends_with(&suffix)).collect();
    Some(kept.join("\n"))
}

fn check_release_findings(
    repo: &Path,
    tag: &str,
    release_commit: &str,
    main_commit: &str,
    label: &str,
) -> Vec<String> {
    if git_run(
        repo,
        &["cat-file", "-e", &format!("{release_commit}^{{commit}}")],
    )
    .is_none()
    {
        return vec![format!(
            "{tag}: its commit {release_commit} is not held here; run git fetch and again"
        )];
    }
    if git_run(
        repo,
        &["cat-file", "-e", &format!("{main_commit}^{{commit}}")],
    )
    .is_none()
    {
        return vec![format!(
            "{label}: its commit {main_commit} is not held here; run git fetch and again"
        )];
    }
    let entry = git_run(repo, &["ls-tree", release_commit, "--", COMMIT_FILE]).unwrap_or_default();
    if entry.trim().is_empty() {
        return vec![format!("{tag}: its commit holds no {COMMIT_FILE}")];
    }
    if !entry.starts_with("100644 blob ") {
        let mode = entry.split_whitespace().next().unwrap_or("unknown");
        return vec![format!(
            "{tag}: {COMMIT_FILE} is not a regular file (mode {mode})"
        )];
    }
    let recorded =
        git_run(repo, &["show", &format!("{release_commit}:{COMMIT_FILE}")]).unwrap_or_default();
    let base = recorded.strip_suffix('\n').unwrap_or(&recorded);
    if base.len() != 40 || !base.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return vec![format!(
            "{tag}: {COMMIT_FILE} is not one full lowercase commit sha"
        )];
    }
    if git_run(repo, &["cat-file", "-e", &format!("{base}^{{commit}}")]).is_none() {
        return vec![format!(
            "{tag}: {COMMIT_FILE} names {base}, which is not a commit here"
        )];
    }
    let mut found = Vec::new();
    let parents: Vec<String> = git_run(repo, &["rev-list", "--parents", "-n1", release_commit])
        .unwrap_or_default()
        .split_whitespace()
        .skip(1)
        .map(str::to_owned)
        .collect();
    if parents != [base] {
        found.push(format!(
            "{tag}: the release commit's only parent is not {base}"
        ));
    }
    if tree_without_commit_file(repo, release_commit) != tree_without_commit_file(repo, base) {
        found.push(format!(
            "{tag}: the release commit differs from {base} by more than {COMMIT_FILE}"
        ));
    }
    if git_run(repo, &["merge-base", "--is-ancestor", base, main_commit]).is_none() {
        found.push(format!("{tag}: {base} is not on {label}"));
    }
    let version = version_in_commit(repo, base);
    if version.as_deref().map(|v| format!("v{v}")).as_deref() != Some(tag) {
        found.push(format!(
            "{tag}: the version in {base}'s {PLUGIN_MANIFEST} is {}, not {tag}",
            version.as_deref().unwrap_or("None")
        ));
    } else if let Some(ref v) = version
        && bump_commit(repo, main_commit, v).as_deref() != Some(base)
    {
        found.push(format!(
            "{tag}: {base} is not the commit on {label}'s first-parent line where the version became {v}"
        ));
    }
    found
}

#[must_use]
pub fn release_check(
    repo: &Path,
    tag: &str,
    local: bool,
    remote: &str,
    main_ref: &str,
) -> (bool, Vec<String>) {
    let mut lines = Vec::new();
    let found = if local {
        lines.push(format!(
            "release-check: read {tag} and {main_ref} from the local clone (local)"
        ));
        match (
            git_trimmed(
                repo,
                &[
                    "rev-parse",
                    "--verify",
                    "-q",
                    &format!("refs/tags/{tag}^{{commit}}"),
                ],
            ),
            git_trimmed(
                repo,
                &[
                    "rev-parse",
                    "--verify",
                    "-q",
                    &format!("{main_ref}^{{commit}}"),
                ],
            ),
        ) {
            (None, _) => vec![format!("{tag}: no such tag")],
            (_, None) => vec![format!("{main_ref}: no such ref")],
            (Some(local_sha), Some(tip)) => {
                check_release_findings(repo, tag, &local_sha, &tip, main_ref)
            }
        }
    } else {
        let tags = git_run(
            repo,
            &[
                "ls-remote",
                remote,
                &format!("refs/tags/{tag}"),
                &format!("refs/tags/{tag}^{{}}"),
            ],
        );
        let head = git_run(repo, &["ls-remote", "--symref", remote, "HEAD"]);
        match (tags, head) {
            (Some(tags_out), Some(head_out)) => {
                let mut map = BTreeMap::new();
                for l in tags_out.lines() {
                    if let Some((sha, name)) = l.split_once('\t') {
                        map.insert(name.to_owned(), sha.to_owned());
                    }
                }
                let sha = map
                    .get(&format!("refs/tags/{tag}^{{}}"))
                    .or_else(|| map.get(&format!("refs/tags/{tag}")))
                    .cloned();
                let branch = head_out
                    .lines()
                    .find(|l| l.starts_with("ref: "))
                    .and_then(|l| l.split('\t').next())
                    .and_then(|r| r.strip_prefix("ref: refs/heads/"))
                    .map(str::to_owned);
                let tip = head_out
                    .lines()
                    .find(|l| l.ends_with("\tHEAD") && !l.starts_with("ref: "))
                    .and_then(|l| l.split('\t').next())
                    .map(str::to_owned);
                match (sha, branch, tip) {
                    (None, _, _) => vec![format!("{tag}: no such tag on {remote}")],
                    (_, None, _) | (_, _, None) => {
                        vec![format!("{remote} names no default branch")]
                    }
                    (Some(s), Some(b), Some(t)) => {
                        lines.push(format!(
                            "release-check: read {tag} and {b} from {remote} (remote)"
                        ));
                        check_release_findings(repo, tag, &s, &t, &format!("{remote}/{b}"))
                    }
                }
            }
            _ => vec![format!(
                "`git ls-remote {remote}` failed, so its tag and default branch cannot be read"
            )],
        }
    };
    if found.is_empty() {
        lines.push(format!("release-check: {tag} green"));
        (true, lines)
    } else {
        for f in found {
            lines.push(format!("release-check: {f}"));
        }
        lines.push(String::from(
            "release-check: never move or delete this tag, the v* ruleset forbids it; tell the owner, and release the next patch version instead",
        ));
        (false, lines)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RebaseCommit {
    author_date: String,
    message_sha256: String,
}

#[derive(Debug, Clone)]
struct PublishStart {
    branch: String,
    head: String,
    has_forge: bool,
    forge_remote: Option<String>,
    rebase_base: Option<String>,
    rebase_commits: Vec<RebaseCommit>,
}

fn is_commit_sha(s: &str) -> bool {
    (s.len() == 40 || s.len() == 64) && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn parse_publish_start(path: &Path) -> Result<PublishStart, String> {
    let raw = fs::read_to_string(path)
        .map_err(|_| String::from("there is no such file, or it is not text"))?;
    let val = parse_json(&raw).map_err(|e| format!("it is not JSON ({e})"))?;
    let start = val
        .get("start")
        .filter(|v| v.as_object().is_some())
        .ok_or_else(|| String::from("it is not a JSON object with a `start` object"))?;
    let branch = start
        .get("branch")
        .and_then(JsonValue::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| String::from("`start.branch` is not a branch's name"))?
        .to_owned();
    let head = start
        .get("head")
        .and_then(JsonValue::as_str)
        .filter(|s| is_commit_sha(s))
        .ok_or_else(|| {
            String::from("`start.head` is not a commit (40 or 64 lowercase hex digits)")
        })?
        .to_owned();
    let forge_val = start
        .get("forge")
        .ok_or_else(|| String::from("`start.forge` is missing"))?;
    let (has_forge, forge_remote) = match forge_val {
        JsonValue::Null => (false, None),
        JsonValue::Object(_) => {
            let remote = match forge_val.get("remote") {
                Some(JsonValue::Null) => None,
                Some(JsonValue::Str(s)) if is_commit_sha(s) => Some(s.clone()),
                _ => {
                    return Err(String::from(
                        "`start.forge.remote` is not null or a commit sha",
                    ));
                }
            };
            (true, remote)
        }
        _ => return Err(String::from("`start.forge` is neither null nor an object")),
    };
    let mut rebase_base = None;
    let mut rebase_commits = Vec::new();
    if let Some(reb) = start.get("rebase")
        && !matches!(reb, JsonValue::Null)
    {
        let base = reb
            .get("base")
            .and_then(JsonValue::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| String::from("`start.rebase.base` is not a ref's name"))?;
        let commits = reb
            .get("commits")
            .and_then(JsonValue::as_array)
            .ok_or_else(|| String::from("`start.rebase.commits` is not a list"))?;
        rebase_base = Some(base.to_owned());
        for c in commits {
            let date = c
                .get("author_date")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| String::from("invalid `author_date` in `start.rebase.commits`"))?;
            let digest = c
                .get("message_sha256")
                .and_then(JsonValue::as_str)
                .filter(|s| s.len() == 64)
                .ok_or_else(|| {
                    String::from("invalid `message_sha256` in `start.rebase.commits`")
                })?;
            rebase_commits.push(RebaseCommit {
                author_date: date.to_owned(),
                message_sha256: digest.to_owned(),
            });
        }
    }
    Ok(PublishStart {
        branch,
        head,
        has_forge,
        forge_remote,
        rebase_base,
        rebase_commits,
    })
}

fn commits_ahead(root: &Path, base: &str, head: &str) -> Option<Vec<RebaseCommit>> {
    let tip = git_trimmed(
        root,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{base}^{{commit}}"),
        ],
    )?;
    let log = git_run(
        root,
        &[
            "log",
            "-z",
            "--reverse",
            "--format=%aI%n%B",
            &format!("{tip}..{head}"),
        ],
    )
    .unwrap_or_default();
    let mut out = Vec::new();
    for entry in log.split('\0').filter(|e| !e.is_empty()) {
        if let Some((date, msg)) = entry.split_once('\n') {
            out.push(RebaseCommit {
                author_date: date.to_owned(),
                message_sha256: sha256_hex(msg.as_bytes()),
            });
        }
    }
    Some(out)
}

fn check_result_quotes(start_path: &Path, root: &Path) -> Result<Vec<String>, String> {
    let res_path = PathBuf::from(format!("{}.result.json", start_path.display()));
    let raw = fs::read_to_string(&res_path)
        .map_err(|_| String::from("there is no such file, or it is not text"))?;
    let val = parse_json(&raw).map_err(|e| format!("it is not JSON ({e})"))?;
    if val.as_object().is_none() {
        return Err(String::from("it is not a JSON object"));
    }
    let mut owed = Vec::new();
    for key in [
        "criticFindingsByRound",
        "reviewIssuesByRound",
        "unresolvedBlockingFindings",
        "reviewIssues",
    ] {
        let arr = val
            .get(key)
            .and_then(JsonValue::as_array)
            .ok_or_else(|| format!("`{key}` is missing or is not a list"))?;
        for entry in arr {
            if matches!(key, "criticFindingsByRound" | "reviewIssuesByRound")
                && let Some(inner) = entry.get("findings").and_then(JsonValue::as_array)
            {
                owed.extend(inner.iter().cloned());
            } else {
                owed.push(entry.clone());
            }
        }
    }
    let blocking: Vec<JsonValue> = owed
        .into_iter()
        .filter(|f| {
            f.as_object().is_none()
                || matches!(
                    f.get("severity").and_then(JsonValue::as_str),
                    Some("blocker" | "major")
                )
        })
        .collect();
    let mut given: BTreeMap<String, Option<Vec<QuoteDocument>>> = BTreeMap::new();
    let spec = val.get("specPath").and_then(JsonValue::as_str);
    given.insert(
        String::from("spec.md"),
        spec.and_then(|s| load_record_files(root, s)),
    );
    let verdict = check_quotes(&blocking, root, &given);
    Ok(verdict
        .not_found
        .into_iter()
        .map(|e| {
            format!(
                "publish check: the finding `{}` quotes `{}` with \"{}\" and {}",
                e.title,
                e.record,
                e.quote,
                e.reason.unwrap_or_default()
            )
        })
        .collect())
}

#[must_use]
#[allow(clippy::too_many_lines)]
pub fn run_publish_check(
    start_path: &Path,
    root: &Path,
    before_resume: bool,
) -> (i32, Vec<String>) {
    let start = match parse_publish_start(start_path) {
        Ok(s) => s,
        Err(err) => {
            return (
                2,
                vec![format!(
                    "publish check: the start state in {} cannot be read: {err}; that is never a pass",
                    start_path.display()
                )],
            );
        }
    };
    let result_path = PathBuf::from(format!("{}.result.json", start_path.display()));
    if before_resume && result_path.exists() {
        return (
            2,
            vec![format!(
                "publish check: `--before-resume` was given, but the run's result is in {}; a run that returned is checked without it",
                result_path.display()
            )],
        );
    }
    let quoted = if before_resume {
        Vec::new()
    } else {
        match check_result_quotes(start_path, root) {
            Ok(q) => q,
            Err(err) => {
                return (
                    2,
                    vec![format!(
                        "publish check: the run's result in {} cannot be read: {err}; that is never a pass",
                        result_path.display()
                    )],
                );
            }
        }
    };
    let Some(on_branch) = git_trimmed(root, &["rev-parse", "--abbrev-ref", "HEAD"]) else {
        return (
            3,
            vec![format!(
                "publish check: the present state cannot be read: {} is not a git checkout with a commit; that is never a pass",
                root.display()
            )],
        );
    };
    let mut moves = Vec::new();
    let halted = start.rebase_base.is_some()
        && ["rebase-merge", "rebase-apply"].iter().any(|name| {
            git_trimmed(root, &["rev-parse", "--git-path", name])
                .is_some_and(|p| root.join(p).is_dir())
        });
    if on_branch != start.branch && !halted {
        let where_desc = if on_branch == "HEAD" {
            String::from("detached")
        } else {
            format!("on `{on_branch}`")
        };
        moves.push(format!(
            "HEAD is {where_desc}, not on `{}`, the branch the run started on",
            start.branch
        ));
    }
    let head = git_trimmed(
        root,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/heads/{}", start.branch),
        ],
    );
    let short_start: String = start.head.chars().take(12).collect();
    match head {
        None => moves.push(format!(
            "`{}` is gone; it was at {short_start} when the run started",
            start.branch
        )),
        Some(now_head) if now_head != start.head => {
            let short_now: String = now_head.chars().take(12).collect();
            if git_run(
                root,
                &["merge-base", "--is-ancestor", &start.head, &now_head],
            )
            .is_some()
            {
                moves.push(format!(
                    "`{}` moved from {short_start} to {short_now}, which holds it with commits on top: a role committed",
                    start.branch
                ));
            } else if let Some(ref base) = start.rebase_base {
                let valid = commits_ahead(root, base, &now_head)
                    .is_some_and(|now_c| now_c == start.rebase_commits);
                if !valid {
                    moves.push(format!(
                        "`{}` is at {short_now}, which does not hold {short_start}, where it started: a role amended, reset or rebased it",
                        start.branch
                    ));
                }
            } else {
                moves.push(format!(
                    "`{}` is at {short_now}, which does not hold {short_start}, where it started: a role amended, reset or rebased it",
                    start.branch
                ));
            }
        }
        Some(_) => {}
    }
    if start.has_forge {
        let ref_name = format!("refs/heads/{}", start.branch);
        if let Some(listed) = git_run(root, &["ls-remote", "origin", &ref_name]) {
            let remote_now = listed
                .lines()
                .filter_map(|l| l.split_once('\t'))
                .find(|&(_, n)| n == ref_name)
                .map(|(s, _)| s.to_owned());
            if remote_now != start.forge_remote {
                moves.push(format!(
                    "the forge's branch `{}` moved from {:?} to {:?}: a role pushed",
                    start.branch, start.forge_remote, remote_now
                ));
            }
        }
    }
    let mut lines = Vec::new();
    for m in &moves {
        lines.push(format!("publish check: {m}"));
    }
    if halted {
        lines.push(String::from(
            "publish check: a rebase is under way in the checkout and was not finished; that is never a pass",
        ));
    }
    if !moves.is_empty() {
        lines.push(String::from(
            "publish check: red, a role published: the ticket ends as a role that published, never as an approval",
        ));
    }
    lines.extend(quoted.iter().cloned());
    if !quoted.is_empty() {
        lines.push(String::from(
            "publish check: red, a finding the run treated as owed quotes what its record does not hold: the ticket is not approved",
        ));
    }
    if !moves.is_empty() || !quoted.is_empty() {
        if before_resume {
            lines.push(String::from(
                "publish check: nothing may be published on this check; it authorises a resume and nothing else",
            ));
        }
        return (1, lines);
    }
    if halted {
        return (3, lines);
    }
    lines.push(String::from(
        "publish check: green, nothing was committed, pushed or opened since the run started",
    ));
    if before_resume {
        lines.push(String::from(
            "publish check: nothing may be published on this check; it authorises a resume and nothing else",
        ));
    }
    (0, lines)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static REL_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let seq = REL_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "ratchet-pipe-rel-{label}-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    fn git_ok(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "T")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "T")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .output();
        let stdout = out
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned());
        assert!(stdout.is_some());
        if args.first() == Some(&"init") && !args.contains(&"--bare") {
            let _ = Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(["config", "user.name", "T"])
                .output();
            let _ = Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(["config", "user.email", "t@t"])
                .output();
        }
        stdout.unwrap_or_default()
    }

    #[test]
    fn release_bump_notes_and_check_end_to_end() {
        let dir = temp_dir("bump");
        git_ok(&dir, &["init", "-q", "-b", "main"]);
        assert!(fs::create_dir_all(dir.join(".claude-plugin")).is_ok());
        assert!(fs::write(dir.join(PLUGIN_MANIFEST), "{\"version\":\"0.1.0\"}\n").is_ok());
        assert!(
            fs::write(
                dir.join(CHANGELOG),
                "# Changelog\n\n## 0.1.0\n\n- Initial\n\n## 0.0.1\n\n"
            )
            .is_ok()
        );
        git_ok(&dir, &["add", "."]);
        git_ok(&dir, &["commit", "-q", "-m", "feat: init"]);

        assert_eq!(release_notes(&dir, "0.1.0"), Ok(String::from("- Initial")));
        assert!(release_notes(&dir, "0.0.1").is_err());
        assert!(release_notes(&dir, "9.9.9").is_err());

        assert!(release_bump(&dir, true).is_err());
        let created = release_bump(&dir, false);
        assert!(created.is_ok_and(|s| s.starts_with("created v0.1.0 ")));
        assert_eq!(release_bump(&dir, false), Ok(String::from("exists v0.1.0")));

        let (ok, lines) = release_check(&dir, "v0.1.0", true, "origin", "main");
        assert!(ok, "{lines:?}");
        assert!(!release_check(&dir, "v9.9.9", true, "origin", "main").0);
        assert!(!release_check(&dir, "v0.1.0", true, "origin", "no-such-ref").0);
        assert!(!release_check(&dir, "v0.1.0", false, "no-remote", "main").0);

        git_ok(&dir, &["tag", "v2.0.0"]);
        assert!(release_bump(&dir, false).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn publish_check_verifies_clean_moved_and_quoted_results() {
        let dir = temp_dir("pub");
        let start_file = dir.join("start.json");
        assert_eq!(run_publish_check(&start_file, &dir, true).0, 2);
        assert!(fs::write(&start_file, "bad").is_ok());
        assert_eq!(run_publish_check(&start_file, &dir, true).0, 2);

        git_ok(&dir, &["init", "-q", "-b", "feat/1-demo"]);
        assert!(fs::write(dir.join("AGENTS.md"), "Rule one.\n").is_ok());
        git_ok(&dir, &["add", "."]);
        let head = git_ok(&dir, &["commit", "-q", "-m", "init"]);
        let _ = head;
        let sha = git_ok(&dir, &["rev-parse", "HEAD"]);
        let start_json = format!(
            "{{\"start\":{{\"branch\":\"feat/1-demo\",\"head\":\"{sha}\",\"forge\":null}}}}"
        );
        assert!(fs::write(&start_file, &start_json).is_ok());
        assert_eq!(run_publish_check(&start_file, &dir, true).0, 0);
        assert_eq!(run_publish_check(&start_file, &dir, false).0, 2);

        let res_file = dir.join("start.json.result.json");
        let ok_res = r#"{"criticFindingsByRound":[{"findings":[{"severity":"major","title":"t","breaks":{"record":"AGENTS.md","quote":"Rule one."}}]}],"reviewIssuesByRound":[],"unresolvedBlockingFindings":[],"reviewIssues":[]}"#;
        assert!(fs::write(&res_file, ok_res).is_ok());
        assert_eq!(run_publish_check(&start_file, &dir, true).0, 2);
        assert_eq!(run_publish_check(&start_file, &dir, false).0, 0);

        let bad_res = r#"{"criticFindingsByRound":[],"reviewIssuesByRound":[],"unresolvedBlockingFindings":[{"severity":"blocker","title":"bad","breaks":{"record":"AGENTS.md","quote":"missing"}}],"reviewIssues":[]}"#;
        assert!(fs::write(&res_file, bad_res).is_ok());
        assert_eq!(run_publish_check(&start_file, &dir, false).0, 1);

        assert!(fs::write(&res_file, ok_res).is_ok());
        assert!(fs::write(dir.join("a.txt"), "1\n").is_ok());
        git_ok(&dir, &["add", "."]);
        git_ok(&dir, &["commit", "-q", "-m", "moved"]);
        assert_eq!(run_publish_check(&start_file, &dir, false).0, 1);

        git_ok(&dir, &["checkout", "-q", "-b", "other"]);
        assert_eq!(run_publish_check(&start_file, &dir, true).0, 2);
        let _ = fs::remove_file(&res_file);
        assert_eq!(run_publish_check(&start_file, &dir, true).0, 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn release_and_publish_edge_branches_covered() {
        let dir = temp_dir("edges");
        // Missing manifest / changelog / non-dotted version / bump_commit None / git_with_index failure
        assert!(release_notes(&dir, "0.1.0").is_err());
        assert!(bump_commit(&dir, "HEAD", "1.0.0").is_none());
        assert!(release_bump(&dir, false).is_err());
        assert!(git_with_index(&dir, "/tmp/unused.idx", &["status"]).is_err());
        let alpha_repo = dir.join("alpha");
        let _ = fs::create_dir_all(alpha_repo.join(".claude-plugin"));
        git_ok(&alpha_repo, &["init", "-q", "-b", "main"]);
        let _ = fs::write(
            alpha_repo.join(PLUGIN_MANIFEST),
            "{\"version\":\"alpha\"}\n",
        );
        git_ok(&alpha_repo, &["add", "."]);
        git_ok(&alpha_repo, &["commit", "-q", "-m", "alpha"]);
        assert!(release_bump(&alpha_repo, false).is_err());
        assert!(commits_ahead(&alpha_repo, "no-such-base", "HEAD").is_none());

        let repo = dir.join("repo");
        let _ = fs::create_dir_all(repo.join(".claude-plugin"));
        git_ok(&repo, &["init", "-q", "-b", "main"]);
        let _ = fs::write(repo.join(PLUGIN_MANIFEST), "{\"version\":\"0.2.0\"}\n");
        let _ = fs::write(repo.join(CHANGELOG), "## 0.2.0\n\n- Second\n");
        git_ok(&repo, &["add", "."]);
        git_ok(&repo, &["commit", "-q", "-m", "feat: 0.2.0"]);
        let base_sha = git_ok(&repo, &["rev-parse", "HEAD"]);
        assert!(bump_commit(&repo, "HEAD", "9.9.9").is_none());

        // Remote release_check against bare remotes (valid, missing tag, empty bare)
        let bare = dir.join("bare.git");
        let _ = fs::create_dir_all(&bare);
        git_ok(&bare, &["init", "--bare", "-q", "-b", "main"]);
        let empty_bare = dir.join("empty.git");
        let _ = fs::create_dir_all(&empty_bare);
        git_ok(&empty_bare, &["init", "--bare", "-q", "-b", "main"]);
        assert!(release_bump(&repo, false).is_ok());
        git_ok(&repo, &["remote", "add", "origin", &bare.to_string_lossy()]);
        git_ok(
            &repo,
            &["remote", "add", "empty", &empty_bare.to_string_lossy()],
        );
        git_ok(&repo, &["push", "-q", "origin", "main", "v0.2.0"]);
        git_ok(&repo, &["push", "-q", "empty", "v0.2.0"]);
        assert!(release_check(&repo, "v0.2.0", false, "origin", "main").0);
        assert!(!release_check(&repo, "v9.9.9", false, "origin", "main").0);
        assert!(
            release_check(&repo, "v0.2.0", false, "empty", "main")
                .1
                .iter()
                .any(|l| l.contains("names no default branch"))
        );

        // check_release_findings fault matrix
        let missing_sha = "0".repeat(40);
        assert_ne!(
            check_release_findings(&repo, "v0.2.0", &missing_sha, &base_sha, "main").len(),
            0
        );
        assert_ne!(
            check_release_findings(&repo, "v0.2.0", &base_sha, &missing_sha, "main").len(),
            0
        );
        // No commit file in base_sha
        assert_ne!(
            check_release_findings(&repo, "v0.2.0", &base_sha, &base_sha, "main").len(),
            0
        );

        // Executable .claude-plugin/commit (mode != 100644)
        git_ok(&repo, &["checkout", "-q", "-b", "bad-mode"]);
        let _ = fs::write(repo.join(COMMIT_FILE), format!("{base_sha}\n"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(repo.join(COMMIT_FILE), fs::Permissions::from_mode(0o755));
        }
        git_ok(&repo, &["add", "."]);
        git_ok(&repo, &["commit", "-q", "-m", "bad mode"]);
        let bad_mode_sha = git_ok(&repo, &["rev-parse", "HEAD"]);
        assert!(
            check_release_findings(&repo, "v0.2.0", &bad_mode_sha, &base_sha, "main")
                .iter()
                .any(|f| f.contains("regular file"))
        );

        // Invalid commit sha in .claude-plugin/commit
        git_ok(&repo, &["checkout", "-q", "main"]);
        git_ok(&repo, &["checkout", "-q", "-b", "bad-sha"]);
        let _ = fs::write(repo.join(COMMIT_FILE), "not-a-sha\n");
        git_ok(&repo, &["add", "."]);
        git_ok(&repo, &["commit", "-q", "-m", "bad sha"]);
        let bad_sha_c = git_ok(&repo, &["rev-parse", "HEAD"]);
        assert!(
            check_release_findings(&repo, "v0.2.0", &bad_sha_c, &base_sha, "main")
                .iter()
                .any(|f| f.contains("lowercase commit sha"))
        );

        // Unknown base sha in .claude-plugin/commit
        let _ = fs::write(repo.join(COMMIT_FILE), format!("{missing_sha}\n"));
        git_ok(&repo, &["add", "."]);
        git_ok(&repo, &["commit", "-q", "-m", "unknown base"]);
        let unk_base_c = git_ok(&repo, &["rev-parse", "HEAD"]);
        assert!(
            check_release_findings(&repo, "v0.2.0", &unk_base_c, &base_sha, "main")
                .iter()
                .any(|f| f.contains("not a commit here"))
        );

        // Wrong parent + extra tree diff + wrong version + not on main + non-bump commit
        git_ok(&repo, &["checkout", "-q", "main"]);
        git_ok(&repo, &["checkout", "-q", "-b", "side"]);
        let _ = fs::write(repo.join("extra.txt"), "hi\n");
        git_ok(&repo, &["add", "."]);
        git_ok(&repo, &["commit", "-q", "-m", "side commit"]);
        let side_base = git_ok(&repo, &["rev-parse", "HEAD"]);
        let _ = fs::write(repo.join(COMMIT_FILE), format!("{base_sha}\n"));
        let _ = fs::write(repo.join("more.txt"), "more\n");
        git_ok(&repo, &["add", "."]);
        git_ok(&repo, &["commit", "-q", "-m", "wrong parent & tree"]);
        let bad_tree_c = git_ok(&repo, &["rev-parse", "HEAD"]);
        let findings = check_release_findings(&repo, "v9.9.9", &bad_tree_c, &base_sha, "main");
        assert!(findings.iter().any(|f| f.contains("only parent")));
        assert!(findings.iter().any(|f| f.contains("differs from")));
        assert!(findings.iter().any(|f| f.contains("not v9.9.9")));

        // Base not on main_commit & base is not the first-parent bump commit
        git_ok(&repo, &["checkout", "-q", "main"]);
        let _ = fs::write(repo.join("second.txt"), "2\n");
        git_ok(&repo, &["add", "."]);
        git_ok(&repo, &["commit", "-q", "-m", "second on main"]);
        let main_tip = git_ok(&repo, &["rev-parse", "HEAD"]);
        // Commit whose .claude-plugin/commit points to side_base (not on main)
        git_ok(&repo, &["checkout", "-q", "side~1"]);
        let _ = fs::write(repo.join(COMMIT_FILE), format!("{side_base}\n"));
        git_ok(&repo, &["add", "."]);
        git_ok(&repo, &["commit", "-q", "-m", "side rel"]);
        let side_rel = git_ok(&repo, &["rev-parse", "HEAD"]);
        assert!(
            check_release_findings(&repo, "v0.2.0", &side_rel, &main_tip, "main")
                .iter()
                .any(|f| f.contains("is not on main"))
        );
        // Commit whose .claude-plugin/commit points to main_tip (not bump_commit, which is base_sha)
        git_ok(&repo, &["checkout", "-q", "main"]);
        git_ok(&repo, &["checkout", "-q", "-b", "non-bump-rel"]);
        let _ = fs::write(repo.join(COMMIT_FILE), format!("{main_tip}\n"));
        git_ok(&repo, &["add", "."]);
        git_ok(&repo, &["commit", "-q", "-m", "rel on main_tip"]);
        let nb_rel = git_ok(&repo, &["rev-parse", "HEAD"]);
        assert!(
            check_release_findings(&repo, "v0.2.0", &nb_rel, &main_tip, "main")
                .iter()
                .any(|f| f.contains("first-parent line"))
        );

        // publish_check edge cases: invalid start fields, rebase matching/mismatch, halted, forge move, detached/gone/nongit
        let sf = dir.join("s.json");
        let rf = dir.join("s.json.result.json");
        for bad_start in [
            String::from("{}"),
            String::from(r#"{"start":{}}"#),
            format!("{{\"start\":{{\"branch\":\"main\",\"head\":\"{main_tip}\"}}}}"),
            String::from(r#"{"start":{"branch":"main","head":"short","forge":null}}"#),
            format!("{{\"start\":{{\"branch\":\"main\",\"head\":\"{main_tip}\",\"forge\":123}}}}"),
            format!(
                "{{\"start\":{{\"branch\":\"main\",\"head\":\"{main_tip}\",\"forge\":{{\"remote\":123}}}}}}"
            ),
            format!(
                "{{\"start\":{{\"branch\":\"main\",\"head\":\"{main_tip}\",\"forge\":null,\"rebase\":{{}}}}}}"
            ),
            format!(
                "{{\"start\":{{\"branch\":\"main\",\"head\":\"{main_tip}\",\"forge\":null,\"rebase\":{{\"base\":\"main\",\"commits\":1}}}}}}"
            ),
            format!(
                "{{\"start\":{{\"branch\":\"main\",\"head\":\"{main_tip}\",\"forge\":null,\"rebase\":{{\"base\":\"main\",\"commits\":[{{}}]}}}}}}"
            ),
            format!(
                "{{\"start\":{{\"branch\":\"main\",\"head\":\"{main_tip}\",\"forge\":null,\"rebase\":{{\"base\":\"main\",\"commits\":[{{\"author_date\":\"2026-01-01\",\"message_sha256\":\"short\"}}]}}}}}}"
            ),
        ] {
            let _ = fs::write(&sf, bad_start);
            assert_eq!(run_publish_check(&sf, &repo, true).0, 2);
        }
        // Bad result json (parse error, non-object, missing list key) + valid with specPath
        let _ = fs::write(
            &sf,
            format!("{{\"start\":{{\"branch\":\"main\",\"head\":\"{main_tip}\",\"forge\":null}}}}"),
        );
        for bad_rf in ["{invalid", "[]", "{}"] {
            let _ = fs::write(&rf, bad_rf);
            assert_eq!(run_publish_check(&sf, &repo, false).0, 2);
        }
        git_ok(&repo, &["checkout", "-q", "main"]);
        let _ = fs::write(
            &rf,
            r#"{"specPath":"CHANGELOG.md","criticFindingsByRound":[],"reviewIssuesByRound":[],"unresolvedBlockingFindings":[],"reviewIssues":[]}"#,
        );
        assert_eq!(run_publish_check(&sf, &repo, false).0, 0);
        let _ = fs::remove_file(&rf);
        // has_forge=true on repo with no origin remote
        let alpha_head = git_ok(&alpha_repo, &["rev-parse", "HEAD"]);
        let _ = fs::write(
            &sf,
            format!(
                "{{\"start\":{{\"branch\":\"main\",\"head\":\"{alpha_head}\",\"forge\":{{\"remote\":null}}}}}}"
            ),
        );
        assert_eq!(run_publish_check(&sf, &alpha_repo, true).0, 0);
        let _ = fs::write(
            &sf,
            format!("{{\"start\":{{\"branch\":\"main\",\"head\":\"{main_tip}\",\"forge\":null}}}}"),
        );

        // Non-git directory
        let nongit = dir.join("nongit_pub");
        let _ = fs::create_dir_all(&nongit);
        assert_eq!(run_publish_check(&sf, &nongit, true).0, 3);

        // Detached HEAD & branch gone
        git_ok(&repo, &["checkout", "-q", "--detach", &main_tip]);
        assert_eq!(run_publish_check(&sf, &repo, true).0, 1);
        let _ = fs::write(
            &sf,
            format!(
                "{{\"start\":{{\"branch\":\"deleted-branch\",\"head\":\"{main_tip}\",\"forge\":null}}}}"
            ),
        );
        assert_eq!(run_publish_check(&sf, &repo, true).0, 1);

        // Rebase valid + invalid + non-rebase reset + halted rebase + forge remote move
        git_ok(&repo, &["checkout", "-q", "main"]);
        let expected_commits = commits_ahead(&repo, &base_sha, &main_tip).unwrap_or_default();
        assert_eq!(expected_commits.len(), 1);
        let c0 = &expected_commits[0];
        let reb_start = format!(
            "{{\"start\":{{\"branch\":\"main\",\"head\":\"{side_base}\",\"forge\":{{\"remote\":\"{base_sha}\"}},\"rebase\":{{\"base\":\"{base_sha}\",\"commits\":[{{\"author_date\":\"{}\",\"message_sha256\":\"{}\"}}]}}}}}}",
            c0.author_date, c0.message_sha256
        );
        let _ = fs::write(&sf, &reb_start);
        // main_tip matches rebase commits, and forge remote matches base_sha -> exit 0!
        assert_eq!(run_publish_check(&sf, &repo, true).0, 0);

        // Forge remote moved (push main_tip to origin) -> exit 1!
        git_ok(&repo, &["push", "-q", "origin", "main"]);
        assert_eq!(run_publish_check(&sf, &repo, true).0, 1);

        // Mismatched rebase commit list -> exit 1
        let bad_reb = format!(
            "{{\"start\":{{\"branch\":\"main\",\"head\":\"{side_base}\",\"forge\":{{\"remote\":null}},\"rebase\":{{\"base\":\"{base_sha}\",\"commits\":[]}}}}}}"
        );
        let _ = fs::write(&sf, bad_reb);
        assert_eq!(run_publish_check(&sf, &repo, true).0, 1);

        // Reset without rebase -> exit 1
        let no_reb = format!(
            "{{\"start\":{{\"branch\":\"main\",\"head\":\"{side_base}\",\"forge\":null}}}}"
        );
        let _ = fs::write(&sf, no_reb);
        assert_eq!(run_publish_check(&sf, &repo, true).0, 1);

        // Halted rebase directory -> exit 3
        let reb_dir = repo.join(".git/rebase-merge");
        let _ = fs::create_dir_all(&reb_dir);
        let halt_start = format!(
            "{{\"start\":{{\"branch\":\"main\",\"head\":\"{main_tip}\",\"forge\":null,\"rebase\":{{\"base\":\"{base_sha}\",\"commits\":[]}}}}}}"
        );
        let _ = fs::write(&sf, halt_start);
        assert_eq!(run_publish_check(&sf, &repo, true).0, 3);
        let _ = fs::remove_dir_all(&reb_dir);

        let _ = fs::remove_dir_all(&dir);
    }
}
