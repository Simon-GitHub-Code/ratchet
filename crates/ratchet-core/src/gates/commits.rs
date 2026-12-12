use std::fs;
use std::path::{Path, PathBuf};

use super::common::{GateOutcome, base_commit, commit_subjects, git_trimmed};
use crate::json::{JsonValue, parse_json};

pub const COMMIT_TYPES: [&str; 11] = [
    "build", "chore", "ci", "docs", "feat", "fix", "perf", "refactor", "revert", "style", "test",
];

pub const MAX_SUBJECT_LEN: usize = 72;

#[derive(Default)]
pub struct CommitsOptions {
    pub base: Option<String>,
    pub message_file: Option<PathBuf>,
}

fn valid_scope(scope: &str) -> bool {
    let mut bytes = scope.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return false;
    }
    bytes.all(|b| {
        b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'/' | b'.' | b'_' | b'-')
    })
}

fn matches_conventional_subject(subject: &str) -> bool {
    let Some((prefix, rest)) = subject.split_once(": ") else {
        return false;
    };
    if rest.is_empty() || rest.starts_with(char::is_whitespace) {
        return false;
    }
    let without_bang = prefix.strip_suffix('!').unwrap_or(prefix);
    if let Some((kind, scoped)) = without_bang.split_once('(') {
        let Some(scope) = scoped.strip_suffix(')') else {
            return false;
        };
        COMMIT_TYPES.contains(&kind) && valid_scope(scope)
    } else {
        COMMIT_TYPES.contains(&without_bang)
    }
}

fn split_squash_number(subject: &str) -> (&str, Option<&str>) {
    if let Some(open) = subject.rfind(" (#")
        && let Some(tail) = subject.get(open + 3..)
        && let Some(digits) = tail.strip_suffix(')')
        && !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
    {
        return (&subject[..open], Some(&subject[open..]));
    }
    (subject, None)
}

#[must_use]
pub fn subject_faults(subject: &str) -> Vec<String> {
    let mut found = Vec::new();
    if !matches_conventional_subject(subject) {
        let joined = COMMIT_TYPES.join(", ");
        found.push(format!(
            "'{subject}': not `type(scope): summary` with a type in {joined}"
        ));
    }
    let (written, number) = split_squash_number(subject);
    let len = written.chars().count();
    if len > MAX_SUBJECT_LEN {
        let uncounted = number.map_or_else(String::new, |n| format!(", not counting '{n}'"));
        let preview: String = subject.chars().take(30).collect();
        found.push(format!(
            "'{preview}...': {len} characters, at most {MAX_SUBJECT_LEN}{uncounted}"
        ));
    }
    if subject.ends_with('.') {
        found.push(format!("'{subject}': ends with a full stop"));
    }
    found
}

#[must_use]
pub fn extract_subject(message: &str) -> Option<String> {
    for line in message.lines() {
        if !line.trim().is_empty() && !line.starts_with('#') {
            return Some(line.trim_end().to_owned());
        }
    }
    None
}

pub(crate) fn pr_title_from_values(
    root: &Path,
    event: Option<&str>,
    workspace: Option<&str>,
    event_path: Option<&str>,
) -> Option<String> {
    if !matches!(event, Some("pull_request" | "pull_request_target")) {
        return None;
    }
    if let Some(ws) = workspace.map(str::trim).filter(|s| !s.is_empty()) {
        let ws_canon = fs::canonicalize(ws).unwrap_or(PathBuf::from(ws));
        let root_canon = fs::canonicalize(root).unwrap_or(root.to_path_buf());
        if ws_canon != root_canon {
            return None;
        }
    }
    let path = event_path.map(str::trim).filter(|s| !s.is_empty())?;
    let text = fs::read_to_string(path).ok()?;
    let payload = parse_json(&text).ok()?;
    let title = payload
        .get("pull_request")
        .and_then(|pr| pr.get("title"))
        .and_then(JsonValue::as_str)?
        .trim();
    (!title.is_empty()).then(|| title.to_owned())
}

fn pr_title_from_env(root: &Path) -> Option<String> {
    pr_title_from_values(
        root,
        std::env::var("GITHUB_EVENT_NAME").ok().as_deref(),
        std::env::var("GITHUB_WORKSPACE").ok().as_deref(),
        std::env::var("GITHUB_EVENT_PATH").ok().as_deref(),
    )
}

#[must_use]
pub fn run_commits(root: &Path, options: &CommitsOptions) -> GateOutcome {
    run_commits_with_pr_title(root, options, pr_title_from_env(root).as_deref())
}

pub(crate) fn run_commits_with_pr_title(
    root: &Path,
    options: &CommitsOptions,
    pr_title: Option<&str>,
) -> GateOutcome {
    if let Some(msg_file) = &options.message_file {
        let Ok(bytes) = fs::read(msg_file) else {
            return GateOutcome::report(
                "commits",
                vec![format!("{}: unreadable message file", msg_file.display())],
                None,
            );
        };
        let text = String::from_utf8_lossy(&bytes);
        let merging = git_trimmed(root, &["rev-parse", "-q", "--verify", "MERGE_HEAD"]).is_some();
        let problems = if merging {
            Vec::new()
        } else {
            extract_subject(&text)
                .map(|subj| subject_faults(&subj))
                .unwrap_or_default()
        };
        return GateOutcome::report("commits", problems, None);
    }

    let base = base_commit(root, options.base.as_deref());
    let subjects = if let Some(ref rev) = base {
        commit_subjects(root, rev, "HEAD")
    } else {
        git_trimmed(root, &["log", "-1", "--format=%s"])
            .filter(|s| !s.is_empty())
            .into_iter()
            .collect()
    };
    let mut found: Vec<String> = subjects
        .iter()
        .flat_map(|subj| subject_faults(subj))
        .collect();
    if let Some(title) = pr_title {
        for fault in subject_faults(title) {
            found.push(format!("PR title: {fault}"));
        }
    }
    GateOutcome::report("commits", found, base.as_deref())
}
