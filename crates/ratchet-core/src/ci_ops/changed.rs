#[allow(clippy::wildcard_imports)]
use super::*;
use crate::json::JsonValue;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::{self};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullSpec {
    pub number: i64,
    pub sha: String,
    pub branch: String,
    pub base: String,
    pub repository: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForgeDoubt {
    pub code: &'static str,
    pub text: String,
    pub owner: bool,
}

impl PullSpec {
    fn is_twin(&self, pull: &JsonValue) -> bool {
        json_at(pull, &["head", "ref"]).and_then(JsonValue::as_str) == Some(self.branch.as_str())
            && json_at(pull, &["head", "repo", "full_name"]).and_then(JsonValue::as_str)
                == Some(self.repository.as_str())
    }

    fn is_this(&self, pull: &JsonValue) -> bool {
        pull.get("number").and_then(JsonValue::as_i64) == Some(self.number)
            && pull.get("state").and_then(JsonValue::as_str) == Some("open")
            && json_at(pull, &["head", "sha"]).and_then(JsonValue::as_str)
                == Some(self.sha.as_str())
            && json_at(pull, &["base", "ref"]).and_then(JsonValue::as_str)
                == Some(self.base.as_str())
    }

    fn tested(&self, run: &JsonValue) -> bool {
        let Some(named) = run.get("pull_requests").and_then(JsonValue::as_array) else {
            return false;
        };
        run.get("event").and_then(JsonValue::as_str) == Some("pull_request")
            && run.get("path").and_then(JsonValue::as_str) == Some(CI_WORKFLOW_PATH)
            && run.get("head_sha").and_then(JsonValue::as_str) == Some(self.sha.as_str())
            && run.get("head_branch").and_then(JsonValue::as_str) == Some(self.branch.as_str())
            && json_at(run, &["head_repository", "full_name"]).and_then(JsonValue::as_str)
                == Some(self.repository.as_str())
            && named.iter().any(|pr| {
                pr.get("number").and_then(JsonValue::as_i64) == Some(self.number)
                    && json_at(pr, &["base", "ref"]).and_then(JsonValue::as_str)
                        == Some(self.base.as_str())
            })
    }
}

pub(super) fn parse_rows(text: Option<&str>) -> Option<Vec<JsonValue>> {
    let pages = parse_json_stream(text?)?;
    let mut items = Vec::new();
    for page in pages {
        let JsonValue::Array(arr) = page else {
            return None;
        };
        items.extend(arr);
    }
    Some(items)
}

pub(super) fn parse_newest_page(text: &str) -> Option<(Vec<JsonValue>, bool)> {
    let mut pages = parse_json_stream(text)?;
    if pages.len() != 1 {
        return None;
    }
    let page = pages.pop()?;
    let runs = page.get("workflow_runs")?.as_array()?.to_vec();
    let total = page.get("total_count")?.as_u64()?;
    let total_usize = usize::try_from(total).ok()?;
    if total_usize < runs.len() {
        return None;
    }
    let whole = total_usize == runs.len();
    Some((runs, whole))
}

fn newest_run<'a>(runs: &'a [&'a JsonValue]) -> Option<&'a JsonValue> {
    runs.iter().copied().max_by(|a, b| {
        let ka = (
            a.get("created_at")
                .and_then(JsonValue::as_str)
                .unwrap_or(""),
            a.get("id").map(JsonValue::to_json).unwrap_or_default(),
        );
        let kb = (
            b.get("created_at")
                .and_then(JsonValue::as_str)
                .unwrap_or(""),
            b.get("id").map(JsonValue::to_json).unwrap_or_default(),
        );
        ka.cmp(&kb)
    })
}

fn stacked_message(target: &str, default: &str, beside: Option<i64>) -> String {
    let wrong = format!(
        "the pull request targets `{target}`, not the default branch `{default}`, and the method judges a change against `{default}`"
    );
    if let Some(num) = beside {
        format!(
            "{wrong}. #{num}, from the same branch, already targets `{default}`, so the owner merges or closes this one. If it is merged, its commits are on `{target}` and the owner merges #{num} to bring them to `{default}`; if it is closed, the owner merges #{num}. The merge job leaves #{num} to the owner either way, since its branch has had a pull request against another base"
        )
    } else {
        format!(
            "{wrong}. Change its target to `{default}` on the pull request's page on the forge, which keeps it open; the owner then merges it. The change of target starts no ci run; once it targets `{default}`, a new commit on its branch starts one. If it is already closed, open a new pull request from its branch against `{default}`"
        )
    }
}

pub(super) fn collect_pr_doubts(
    pull: &PullSpec,
    pulls: &[JsonValue],
    doubts: &mut Vec<ForgeDoubt>,
) {
    let twins: Vec<&JsonValue> = pulls.iter().filter(|p| pull.is_twin(p)).collect();
    if !twins.iter().any(|t| pull.is_this(t)) {
        let this = twins
            .iter()
            .copied()
            .find(|t| t.get("number").and_then(JsonValue::as_i64) == Some(pull.number));
        let this_base = this.and_then(|t| json_at(t, &["base", "ref"]).and_then(JsonValue::as_str));
        let this_open =
            this.and_then(|t| t.get("state").and_then(JsonValue::as_str)) == Some("open");
        if this_open
            && let Some(base) = this_base
            && base != pull.base
        {
            let beside = twins.iter().find_map(|t| {
                let open = t.get("state").and_then(JsonValue::as_str) == Some("open");
                let same_base = json_at(t, &["base", "ref"]).and_then(JsonValue::as_str)
                    == Some(pull.base.as_str());
                if open && same_base {
                    t.get("number").and_then(JsonValue::as_i64)
                } else {
                    None
                }
            });
            doubts.push(ForgeDoubt {
                code: "target",
                text: stacked_message(base, &pull.base, beside),
                owner: true,
            });
        } else {
            doubts.push(ForgeDoubt {
                code: "moved",
                text: format!("it is not open on {} against `{}`", pull.sha, pull.base),
                owner: false,
            });
        }
    }
    for twin in &twins {
        let base = json_at(twin, &["base", "ref"]).and_then(JsonValue::as_str);
        let num = twin.get("number").and_then(JsonValue::as_i64);
        if base != Some(pull.base.as_str()) && num != Some(pull.number) {
            let num_s = num.map_or_else(|| String::from("?"), |n| n.to_string());
            let base_s = base.unwrap_or("None");
            doubts.push(ForgeDoubt {
                code: "twin",
                text: format!(
                    "#{num_s} is a pull request from `{}` against `{base_s}`, so ci on this commit may have run against that branch",
                    pull.branch
                ),
                owner: true,
            });
        }
    }
}

#[must_use]
pub fn evaluate_forge_ci(
    pull: &PullSpec,
    runs_text: &str,
    pulls_text: Option<&str>,
    events_text: Option<&str>,
) -> Vec<ForgeDoubt> {
    let (Some(pulls), Some(events), Some((runs, whole))) = (
        parse_rows(pulls_text),
        parse_rows(events_text),
        parse_newest_page(runs_text),
    ) else {
        return vec![ForgeDoubt {
            code: "unreadable",
            text: String::from(FORGE_UNREADABLE),
            owner: false,
        }];
    };
    if !whole || pulls.len() >= FORGE_PAGE_LIMIT {
        return vec![ForgeDoubt {
            code: "unreadable",
            text: String::from(FORGE_UNREADABLE),
            owner: false,
        }];
    }
    let mut doubts = Vec::new();
    collect_pr_doubts(pull, &pulls, &mut doubts);
    let retargeted = events.iter().any(|ev| {
        matches!(
            ev.get("event").and_then(JsonValue::as_str),
            Some("base_ref_changed" | "automatic_base_change_succeeded")
        )
    });
    if retargeted {
        doubts.push(ForgeDoubt {
            code: "retargeted",
            text: String::from(
                "its base branch was changed, so ci may have run against the earlier one; the owner merges this one, and a new commit on its branch starts a ci run against the branch it targets now",
            ),
            owner: true,
        });
    }
    let counted: Vec<&JsonValue> = runs.iter().filter(|r| pull.tested(r)).collect();
    if counted.is_empty() {
        let finished = runs
            .iter()
            .any(|r| r.get("status").and_then(JsonValue::as_str) == Some("completed"));
        doubts.push(ForgeDoubt {
            code: "unnamed",
            text: format!(
                "no ci run on {} names it against `{}`; while it targets `{}`, a new commit on its branch starts one, and the merge job judges it again when that run is green",
                pull.sha, pull.base, pull.base
            ),
            owner: finished,
        });
    } else if let Some(top) = newest_run(&counted)
        && (top.get("status").and_then(JsonValue::as_str) != Some("completed")
            || top.get("conclusion").and_then(JsonValue::as_str) != Some("success"))
    {
        doubts.push(ForgeDoubt {
            code: "ci",
            text: format!("ci is not green on {}", pull.sha),
            owner: false,
        });
    }
    doubts
}

#[must_use]
pub fn format_forge_ci_report(pull: &PullSpec, owners: &[ForgeDoubt]) -> String {
    let mut rows = String::new();
    for doubt in owners {
        let _ = writeln!(rows, "- `{}`: {}", doubt.code, doubt.text);
    }
    let short_sha: String = pull.sha.chars().take(12).collect();
    format!(
        "{FORGE_MARKER}\n**{FORGE_OWNER}** at `{short_sha}`. The merge job leaves this pull request to the owner:\n\n{rows}"
    )
}

pub(super) fn commit_distance(root: &Path, sha: &str, tip: &str) -> Option<usize> {
    if !is_hex_commit(sha) {
        return None;
    }
    let range = format!("{sha}...{tip}");
    let out = run_git(root, &["rev-list", "--left-right", "--count", &range])?;
    let (only_sha, only_tip) = out.split_once('\t')?;
    if only_sha == "0" {
        only_tip.parse().ok()
    } else {
        None
    }
}

#[must_use]
pub fn evaluate_on_tip(
    runs_text: &str,
    root: &Path,
    tip: &str,
    repository: &str,
    deep: bool,
) -> &'static str {
    let Some((runs, whole)) = parse_newest_page(runs_text) else {
        return "red";
    };
    let mut nearest: BTreeMap<usize, Vec<&JsonValue>> = BTreeMap::new();
    for run in &runs {
        if json_at(run, &["head_repository", "full_name"]).and_then(JsonValue::as_str)
            != Some(repository)
        {
            continue;
        }
        if run.get("status").and_then(JsonValue::as_str) != Some("completed") {
            continue;
        }
        let conclusion = run.get("conclusion").and_then(JsonValue::as_str);
        if matches!(conclusion, Some("cancelled" | "skipped")) {
            continue;
        }
        let Some(event) = run.get("event").and_then(JsonValue::as_str) else {
            continue;
        };
        let event_ok = if deep {
            matches!(event, "push" | "schedule" | "workflow_dispatch")
        } else {
            event == "push"
        };
        if !event_ok {
            continue;
        }
        let Some(sha) = run.get("head_sha").and_then(JsonValue::as_str) else {
            continue;
        };
        if let Some(dist) = commit_distance(root, sha, tip) {
            nearest.entry(dist).or_default().push(run);
        }
    }
    let Some((_, closest)) = nearest.iter().next() else {
        return if whole { "none" } else { "red" };
    };
    let is_green = newest_run(closest)
        .and_then(|r| r.get("conclusion"))
        .and_then(JsonValue::as_str)
        == Some("success");
    if is_green { "green" } else { "red" }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeepState {
    Green,
    Red,
    Running,
}

impl DeepState {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Green => "green",
            Self::Red => "red",
            Self::Running => "running",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeepRunRecord {
    pub commit: String,
    pub state: DeepState,
    pub at_iso: String,
    pub at_micros: i64,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LandedCommit {
    pub commit: String,
    pub subject: String,
    pub merged: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeepAnswer {
    pub runs: Option<Vec<DeepRunRecord>>,
    pub start: String,
}

#[must_use]
pub fn git_first_parent_chain(root: &Path, tip: &str, commits: &[String]) -> Vec<LandedCommit> {
    let listed = run_git(root, &["log", "--format=%H %P%x09%s", tip, "--"]).unwrap_or_default();
    parse_first_parent_log(&listed, commits)
}

pub(super) fn parse_first_parent_log(listed: &str, commits: &[String]) -> Vec<LandedCommit> {
    let mut parents: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut subjects: BTreeMap<String, String> = BTreeMap::new();
    let mut first_sha: Option<String> = None;
    for row in listed.lines() {
        let (shas_part, subject) = row.split_once('\t').unwrap_or((row, ""));
        let mut parts = shas_part.split_whitespace();
        let Some(sha) = parts.next() else {
            continue;
        };
        if first_sha.is_none() {
            first_sha = Some(sha.to_owned());
        }
        parents.insert(sha.to_owned(), parts.map(str::to_owned).collect());
        subjects.insert(sha.to_owned(), subject.to_owned());
    }
    let mut line = Vec::new();
    let mut cur = first_sha;
    while let Some(sha) = cur {
        let next = parents.get(&sha).and_then(|p| p.first()).cloned();
        line.push(sha);
        cur = next;
    }
    let mut landing: BTreeMap<String, usize> = BTreeMap::new();
    for (idx, head_sha) in line.iter().enumerate().rev() {
        let mut stack = vec![head_sha.clone()];
        while let Some(one) = stack.pop() {
            if !landing.contains_key(&one) {
                landing.insert(one.clone(), idx);
                for p in parents.get(&one).into_iter().flatten() {
                    stack.push(p.clone());
                }
            }
        }
    }
    let line_set: BTreeSet<&str> = line.iter().map(String::as_str).collect();
    let mut merged: BTreeMap<usize, BTreeSet<String>> = BTreeMap::new();
    for c in commits {
        if !line_set.contains(c.as_str())
            && let Some(&idx) = landing.get(c)
        {
            merged.entry(idx).or_default().insert(c.clone());
        }
    }
    line.into_iter()
        .enumerate()
        .map(|(idx, sha)| LandedCommit {
            subject: subjects.get(&sha).cloned().unwrap_or_default(),
            merged: merged.remove(&idx).unwrap_or_default(),
            commit: sha,
        })
        .collect()
}

pub(super) fn parse_deep_runs(items: &[JsonValue], repository: &str) -> Option<Vec<DeepRunRecord>> {
    let mut found = Vec::new();
    for item in items {
        if json_at(item, &["head_repository", "full_name"]).and_then(JsonValue::as_str)
            != Some(repository)
        {
            continue;
        }
        let Some(event) = item.get("event").and_then(JsonValue::as_str) else {
            continue;
        };
        if !matches!(event, "push" | "schedule" | "workflow_dispatch") {
            continue;
        }
        let state = if item.get("status").and_then(JsonValue::as_str) == Some("completed") {
            match item.get("conclusion").and_then(JsonValue::as_str) {
                Some("cancelled" | "skipped") => None,
                Some("success") => Some(DeepState::Green),
                _ => Some(DeepState::Red),
            }
        } else {
            Some(DeepState::Running)
        };
        let Some(state) = state else {
            continue;
        };
        let Some(sha) = item.get("head_sha").and_then(JsonValue::as_str) else {
            continue;
        };
        if !is_hex_commit(sha) {
            continue;
        }
        let at_iso = item.get("created_at").and_then(JsonValue::as_str)?;
        let at_micros = parse_iso_instant_micros(at_iso)?;
        let url = item
            .get("html_url")
            .and_then(JsonValue::as_str)
            .filter(|s| !s.is_empty() && s.chars().all(|c| !c.is_control()))
            .map_or_else(
                || {
                    let id_str = item
                        .get("id")
                        .and_then(|v| {
                            v.as_i64()
                                .map(|n| n.to_string())
                                .or_else(|| v.as_str().map(str::to_owned))
                        })
                        .unwrap_or_else(|| String::from("?"));
                    format!("run {id_str}")
                },
                str::to_owned,
            );
        found.push(DeepRunRecord {
            commit: sha.to_owned(),
            state,
            at_iso: at_iso.to_owned(),
            at_micros,
            name: url,
        });
    }
    Some(found)
}

fn deciders_map<'a>(
    line: &[LandedCommit],
    runs: &'a [DeepRunRecord],
) -> BTreeMap<usize, &'a DeepRunRecord> {
    let places: BTreeMap<&str, usize> = line
        .iter()
        .enumerate()
        .map(|(i, l)| (l.commit.as_str(), i))
        .collect();
    let mut off: BTreeMap<&str, usize> = BTreeMap::new();
    for (i, l) in line.iter().enumerate() {
        for m in &l.merged {
            off.insert(m.as_str(), i);
        }
    }
    let mut finished: Vec<&DeepRunRecord> = runs
        .iter()
        .filter(|r| r.state != DeepState::Running)
        .collect();
    finished.sort_by(|a, b| {
        (a.at_micros, a.state == DeepState::Red, a.name.as_str()).cmp(&(
            b.at_micros,
            b.state == DeepState::Red,
            b.name.as_str(),
        ))
    });
    let mut out = BTreeMap::new();
    for run in &finished {
        if run.state == DeepState::Red
            && let Some(&idx) = off.get(run.commit.as_str())
        {
            out.insert(idx, *run);
        }
    }
    for run in &finished {
        if let Some(&idx) = places.get(run.commit.as_str()) {
            out.insert(idx, *run);
        }
    }
    out
}

pub(super) fn deep_reading<'a>(
    line: &[LandedCommit],
    runs: &'a [DeepRunRecord],
) -> (usize, Option<&'a DeepRunRecord>, Option<&'a DeepRunRecord>) {
    let places: BTreeMap<&str, usize> = line
        .iter()
        .enumerate()
        .map(|(i, l)| (l.commit.as_str(), i))
        .collect();
    let decided_map = deciders_map(line, runs);
    let nearest = decided_map.keys().next().copied().unwrap_or(line.len());
    let winner = decided_map.get(&nearest).copied();
    let mut nearer: Vec<&DeepRunRecord> = runs
        .iter()
        .filter(|r| {
            r.state == DeepState::Running
                && places.get(r.commit.as_str()).copied().unwrap_or(nearest) < nearest
        })
        .collect();
    nearer.sort_by(|a, b| (a.at_micros, a.name.as_str()).cmp(&(b.at_micros, b.name.as_str())));
    (nearest, winner, nearer.first().copied())
}

#[must_use]
pub fn build_deep_answer(
    runs_text: &str,
    root: &Path,
    tip: &str,
    repository: &str,
    extra_commits: &[String],
) -> (Vec<LandedCommit>, DeepAnswer) {
    let page = parse_newest_page(runs_text);
    let found = page
        .as_ref()
        .and_then(|(items, _)| parse_deep_runs(items, repository));
    let mut seen: Vec<String> = found
        .as_ref()
        .map(|list| list.iter().map(|r| r.commit.clone()).collect())
        .unwrap_or_default();
    seen.extend(extra_commits.iter().cloned());
    let line = git_first_parent_chain(root, tip, &seen);
    let covered = found
        .as_ref()
        .is_some_and(|list| deep_reading(&line, list).1.is_some());
    let whole = page.is_some_and(|(_, w)| w);
    let kept = if whole || covered { found } else { None };
    (
        line,
        DeepAnswer {
            runs: kept,
            start: String::from(FORGE_STARTS),
        },
    )
}

#[must_use]
pub fn asks_deep_start(line: &[LandedCommit], answer: &DeepAnswer) -> bool {
    let Some(ref runs) = answer.runs else {
        return false;
    };
    let (nearest, _decider, ender) = deep_reading(line, runs);
    nearest > 0 && ender.is_none()
}

#[must_use]
pub fn format_deep_answer_json(answer: &DeepAnswer) -> String {
    let runs_val = match &answer.runs {
        None => JsonValue::Null,
        Some(list) => JsonValue::Array(
            list.iter()
                .map(|r| {
                    JsonValue::Object(vec![
                        (String::from("commit"), JsonValue::Str(r.commit.clone())),
                        (
                            String::from("state"),
                            JsonValue::Str(String::from(r.state.as_str())),
                        ),
                        (String::from("at"), JsonValue::Str(r.at_iso.clone())),
                        (String::from("name"), JsonValue::Str(r.name.clone())),
                    ])
                })
                .collect(),
        ),
    };
    let obj = JsonValue::Object(vec![
        (String::from("runs"), runs_val),
        (String::from("start"), JsonValue::Str(answer.start.clone())),
    ]);
    format!("{}\n", to_json_pretty(&obj))
}

#[must_use]
pub fn format_speaks(
    line: &[LandedCommit],
    answer: &DeepAnswer,
    sha: &str,
    state: DeepState,
) -> String {
    let short: String = sha.chars().take(12).collect();
    let head = format!("deep: {} at `{short}`.", state.as_str());
    let Some(ref runs) = answer.runs else {
        return format!(
            "{head} The forge's answer could not be read, so which merges of the default branch it speaks for is not known.\n"
        );
    };
    let start_idx = line.iter().position(|l| l.commit == sha).or_else(|| {
        if state == DeepState::Red {
            line.iter().position(|l| l.merged.contains(sha))
        } else {
            None
        }
    });
    let mut rows = String::new();
    if let Some(start) = start_idx {
        let decided = deciders_map(line, runs);
        let end = decided
            .iter()
            .filter(|(i, d)| **i > start && d.state == DeepState::Green)
            .map(|(i, _)| *i)
            .min()
            .unwrap_or(line.len());
        for merge in &line[start..end] {
            let mshort: String = merge.commit.chars().take(12).collect();
            let _ = writeln!(rows, "- `{mshort}` {}", merge.subject);
        }
    }
    format!("{head} The merges of the default branch it speaks for:\n{rows}")
}

// --- Forge Runs: `loop` subcommand ---

fn strip_yaml_comment(text: &str) -> String {
    let mut quote: Option<char> = None;
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    for (pos, &(byte_idx, ch)) in chars.iter().enumerate() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            }
        } else if ch == '\'' || ch == '"' {
            quote = Some(ch);
        } else if ch == '#' && (pos == 0 || chars[pos - 1].1.is_whitespace()) {
            return text[..byte_idx].trim_end().to_owned();
        }
    }
    text.trim_end().to_owned()
}

fn unquote_yaml(raw: &str) -> String {
    let cleaned = strip_yaml_comment(raw);
    let trimmed = cleaned.trim();
    if trimmed.len() > 1 {
        let bytes = trimmed.as_bytes();
        if bytes[0] == bytes[bytes.len() - 1] && matches!(bytes[0], b'\'' | b'"') {
            return trimmed[1..trimmed.len() - 1].to_owned();
        }
    }
    trimmed.to_owned()
}

#[must_use]
pub fn parse_workflow_needs(content: &str) -> BTreeMap<String, Vec<String>> {
    let lines: Vec<&str> = content.lines().collect();
    let Some(jobs_at) = lines.iter().position(|l| strip_yaml_comment(l) == "jobs:") else {
        return BTreeMap::new();
    };
    let mut collected: Vec<(String, Vec<&str>)> = Vec::new();
    let mut job_indent: Option<usize> = None;
    for &line in &lines[jobs_at + 1..] {
        let stripped = line.trim_start_matches(' ');
        if stripped.is_empty() || stripped.starts_with('#') {
            continue;
        }
        let indent = line.len() - stripped.len();
        if indent == 0 {
            break;
        }
        let target_indent = *job_indent.get_or_insert(indent);
        if indent == target_indent {
            if let Some((job_name, after)) = stripped.split_once(':')
                && is_valid_ident(job_name)
                && (after.is_empty() || after.starts_with(char::is_whitespace))
            {
                collected.push((job_name.to_owned(), Vec::new()));
            }
        } else if indent > target_indent
            && let Some(last) = collected.last_mut()
        {
            last.1.push(line);
        }
    }
    let mut dag = BTreeMap::new();
    for (job, body) in collected {
        if job == LOOP_JOB {
            continue;
        }
        let deps: Vec<String> = parse_job_needs_lines(&body)
            .into_iter()
            .filter(|d| d != LOOP_JOB)
            .collect();
        dag.insert(job, deps);
    }
    dag
}

fn parse_job_needs_lines(job_lines: &[&str]) -> Vec<String> {
    let Some(attr_indent) = job_lines
        .iter()
        .filter(|l| !strip_yaml_comment(l.trim_start_matches(' ')).is_empty())
        .map(|l| l.len() - l.trim_start_matches(' ').len())
        .min()
    else {
        return Vec::new();
    };
    for (idx, &line) in job_lines.iter().enumerate() {
        let stripped = line.trim_start_matches(' ');
        let indent = line.len() - stripped.len();
        let cleaned = strip_yaml_comment(stripped);
        if indent != attr_indent || !(cleaned == "needs:" || cleaned.starts_with("needs: ")) {
            continue;
        }
        let rhs = cleaned.split_once(':').map_or("", |(_, r)| r.trim());
        if rhs.starts_with('[') {
            let mut joined = String::from(rhs);
            for &follow in &job_lines[idx + 1..] {
                if joined.contains(']') {
                    break;
                }
                joined.push(' ');
                joined.push_str(&strip_yaml_comment(follow));
            }
            let inner = joined
                .trim_start_matches('[')
                .split(']')
                .next()
                .unwrap_or("");
            return inner
                .split(',')
                .map(|part| unquote_yaml(part.trim()))
                .filter(|s| !s.is_empty())
                .collect();
        }
        if !rhs.is_empty() {
            let val = unquote_yaml(rhs);
            return if val.is_empty() {
                Vec::new()
            } else {
                vec![val]
            };
        }
        let mut items = Vec::new();
        for &follow in &job_lines[idx + 1..] {
            let fs = follow.trim_start_matches(' ');
            let fc = strip_yaml_comment(fs);
            let fi = follow.len() - fs.len();
            if fi <= attr_indent && !fc.starts_with("- ") {
                break;
            }
            if let Some(after) = fc.strip_prefix("- ") {
                let val = unquote_yaml(after);
                if !val.is_empty() {
                    items.push(val);
                }
            }
        }
        return items;
    }
    Vec::new()
}

#[must_use]
pub fn topological_sort(dag: &BTreeMap<String, Vec<String>>) -> Option<Vec<String>> {
    let mut indegree: BTreeMap<&str, usize> = BTreeMap::new();
    for (job, deps) in dag {
        let count = deps.iter().filter(|d| dag.contains_key(d.as_str())).count();
        indegree.insert(job.as_str(), count);
    }
    let mut ready: VecDeque<&str> = indegree
        .iter()
        .filter(|&(_, &deg)| deg == 0)
        .map(|(&j, _)| j)
        .collect();
    let mut order = Vec::with_capacity(dag.len());
    while let Some(cur) = ready.pop_front() {
        order.push(cur.to_owned());
        for (job, deps) in dag {
            if deps.iter().any(|d| d == cur)
                && let Some(deg) = indegree.get_mut(job.as_str())
            {
                *deg -= 1;
                if *deg == 0 {
                    ready.push_back(job.as_str());
                }
            }
        }
    }
    (order.len() == dag.len()).then_some(order)
}

#[derive(Debug, Clone)]
pub struct JobSpan {
    pub name: String,
    pub wf_job: String,
    pub created_at: Option<i64>,
    pub started_at: i64,
    pub completed_at: i64,
    pub seconds: f64,
    pub wait: f64,
}

#[derive(Debug, Clone)]
pub struct ForgeLoopOptions {
    pub root: PathBuf,
    pub workflow: PathBuf,
    pub jobs_status: i32,
    pub artifacts: Option<PathBuf>,
    pub place: String,
    pub report: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct ForgeLoopOutcome {
    pub exit_code: i32,
    pub lines: Vec<String>,
}

fn map_workflow_job(name: &str, dag: &BTreeMap<String, Vec<String>>) -> Option<String> {
    if name == LOOP_JOB || name.starts_with(&format!("{LOOP_JOB} (")) {
        return None;
    }
    if dag.contains_key(name) {
        return Some(name.to_owned());
    }
    let (prefix, _) = name.split_once(" (")?;
    dag.contains_key(prefix).then(|| prefix.to_owned())
}

pub(super) fn parse_loop_spans(
    jobs_text: &str,
    jobs_status: i32,
    dag: &BTreeMap<String, Vec<String>>,
) -> Result<Vec<JobSpan>, String> {
    if jobs_status != 0 {
        return Err(format!("gh exited {jobs_status}"));
    }
    if jobs_text.trim().is_empty() {
        return Err(String::from("jobs JSON is empty"));
    }
    let Some(pages) = parse_json_stream(jobs_text) else {
        return Err(String::from("jobs JSON is malformed"));
    };
    let mut jobs = Vec::new();
    let mut total_count: Option<usize> = None;
    for page in pages {
        if page.as_object().is_none() {
            return Err(String::from("jobs JSON is malformed"));
        }
        let Some(page_jobs) = page.get("jobs").and_then(JsonValue::as_array) else {
            return Err(String::from("jobs JSON has no jobs list"));
        };
        jobs.extend(page_jobs.iter().cloned());
        if let Some(tc) = page.get("total_count").and_then(JsonValue::as_u64) {
            total_count = usize::try_from(tc).ok();
        }
    }
    if let Some(tc) = total_count
        && jobs.len() < tc
    {
        return Err(format!("jobs JSON is truncated ({} of {tc})", jobs.len()));
    }
    let mut spans = Vec::new();
    for entry in &jobs {
        let Some(name) = entry.get("name").and_then(JsonValue::as_str) else {
            continue;
        };
        let Some(wf_job) = map_workflow_job(name, dag) else {
            continue;
        };
        let status = entry.get("status").and_then(JsonValue::as_str);
        let conclusion = entry.get("conclusion").and_then(JsonValue::as_str);
        if matches!(status, Some("queued" | "waiting" | "pending" | "requested"))
            || matches!(conclusion, Some("cancelled" | "skipped"))
        {
            continue;
        }
        let start = entry
            .get("started_at")
            .and_then(JsonValue::as_str)
            .and_then(parse_iso_instant_micros);
        let end = entry
            .get("completed_at")
            .and_then(JsonValue::as_str)
            .and_then(parse_iso_instant_micros);
        let (Some(start), Some(end)) = (start, end) else {
            return Err(format!("job '{name}' has missing timestamps"));
        };
        if end < start {
            return Err(format!("job '{name}' completed before it started"));
        }
        let created = entry
            .get("created_at")
            .and_then(JsonValue::as_str)
            .and_then(parse_iso_instant_micros);
        #[allow(clippy::cast_precision_loss)]
        let seconds = (end - start) as f64 / 1_000_000.0;
        spans.push(JobSpan {
            name: name.to_owned(),
            wf_job,
            created_at: created,
            started_at: start,
            completed_at: end,
            seconds,
            wait: 0.0,
        });
    }
    if spans.is_empty() {
        return Err(String::from("no completed jobs found"));
    }
    Ok(spans)
}

fn assign_span_waits(spans: &mut [JobSpan], dag: &BTreeMap<String, Vec<String>>) {
    let mut by_wf: BTreeMap<String, Vec<i64>> = BTreeMap::new();
    for s in spans.iter() {
        by_wf
            .entry(s.wf_job.clone())
            .or_default()
            .push(s.completed_at);
    }
    let earliest_created = spans
        .iter()
        .filter_map(|s| s.created_at)
        .min()
        .or_else(|| spans.iter().map(|s| s.started_at).min())
        .unwrap_or(0);
    for span in spans.iter_mut() {
        let dep_max = dag.get(&span.wf_job).and_then(|deps| {
            deps.iter()
                .filter_map(|d| by_wf.get(d))
                .flatten()
                .copied()
                .max()
        });
        let ready_at = dep_max.or(span.created_at).unwrap_or(earliest_created);
        #[allow(clippy::cast_precision_loss)]
        let wait = ((span.started_at - ready_at) as f64 / 1_000_000.0).max(0.0);
        span.wait = wait;
    }
}

pub(super) fn compute_critical_path(
    spans: &[JobSpan],
    dag: &BTreeMap<String, Vec<String>>,
    order: &[String],
) -> (f64, Vec<JobSpan>) {
    let mut by_wf: BTreeMap<&str, Vec<&JobSpan>> = BTreeMap::new();
    for s in spans {
        by_wf.entry(s.wf_job.as_str()).or_default().push(s);
    }
    let mut end_time: BTreeMap<&str, f64> = BTreeMap::new();
    let mut paths: BTreeMap<&str, Vec<JobSpan>> = BTreeMap::new();
    for wf_job in order {
        let deps = dag.get(wf_job.as_str()).map_or(&[][..], Vec::as_slice);
        let best_dep = deps
            .iter()
            .filter_map(|d| end_time.get(d.as_str()).map(|&t| (d.as_str(), t)))
            .max_by(|a, b| a.1.total_cmp(&b.1));
        let (base_t, base_path) = match best_dep {
            Some((dep, t)) => (t, paths.get(dep).cloned().unwrap_or_default()),
            None => (0.0, Vec::new()),
        };
        if let Some(job_spans) = by_wf.get(wf_job.as_str())
            && let Some(slowest) = job_spans
                .iter()
                .copied()
                .max_by(|a, b| a.seconds.total_cmp(&b.seconds))
        {
            end_time.insert(wf_job.as_str(), base_t + slowest.seconds);
            let mut next_path = base_path;
            next_path.push(slowest.clone());
            paths.insert(wf_job.as_str(), next_path);
        } else {
            end_time.insert(wf_job.as_str(), base_t);
            paths.insert(wf_job.as_str(), base_path);
        }
    }
    let Some((&best_job, &raw_wp)) = end_time.iter().max_by(|a, b| a.1.total_cmp(b.1)) else {
        return (0.0, Vec::new());
    };
    (raw_wp, paths.remove(best_job).unwrap_or_default())
}

pub(super) fn collect_artifact_gates(artifacts_dir: Option<&Path>) -> Vec<(String, f64, bool)> {
    let Some(dir) = artifacts_dir else {
        return Vec::new();
    };
    if !dir.is_dir() {
        return Vec::new();
    }
    let mut files = Vec::new();
    collect_files_named(dir, "timing.jsonl", &mut files);
    files.sort();
    let mut gates: BTreeMap<String, (f64, bool)> = BTreeMap::new();
    for path in files {
        for rec in read_jsonl(&path) {
            if rec.get("kind").is_some() {
                continue;
            }
            let Some(key) = rec.get("key").and_then(JsonValue::as_str) else {
                continue;
            };
            let Some(sec) = rec.get("seconds").and_then(JsonValue::as_f64) else {
                continue;
            };
            if !sec.is_finite() || sec < 0.0 {
                continue;
            }
            let green = matches!(
                rec.get("status").and_then(JsonValue::as_str),
                Some("green" | "unbounded")
            );
            gates
                .entry(key.to_owned())
                .and_modify(|(prev_s, prev_g)| {
                    *prev_s = prev_s.max(sec);
                    *prev_g = *prev_g && green;
                })
                .or_insert((sec, green));
        }
    }
    gates.into_iter().map(|(k, (s, g))| (k, s, g)).collect()
}

pub(super) fn collect_files_named(dir: &Path, target_name: &str, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files_named(&path, target_name, out);
        } else if path.file_name().and_then(|n| n.to_str()) == Some(target_name) {
            out.push(path);
        }
    }
}

struct LoopRecordParams<'a> {
    opts: &'a ForgeLoopOptions,
    spans: &'a [JobSpan],
    artifact_gates: &'a [(String, f64, bool)],
    raw_wp: Option<f64>,
    wall_wait: f64,
    max_wait: f64,
    budget: Option<f64>,
    judgement: &'a str,
    reason: Option<&'a str>,
    unread_detail: Option<&'a str>,
    pub(super) exit_code: i32,
    run_id: &'a str,
    tree: &'a str,
}

fn write_loop_records(rep: &Path, params: &LoopRecordParams<'_>) {
    let rep_path = params.opts.root.join(rep);
    for span in params.spans {
        let rec = JsonValue::Object(vec![
            (String::from("kind"), JsonValue::Str(String::from("wait"))),
            (String::from("job"), JsonValue::Str(span.name.clone())),
            (
                String::from("workflow_job"),
                JsonValue::Str(span.wf_job.clone()),
            ),
            (String::from("seconds"), json_f64(span.seconds)),
            (String::from("wait"), json_f64(span.wait)),
            (
                String::from("run"),
                JsonValue::Str(params.run_id.to_owned()),
            ),
            (String::from("tree"), JsonValue::Str(params.tree.to_owned())),
        ]);
        let _ = append_jsonl(&rep_path, &rec);
    }
    for (name, sec, green) in params.artifact_gates {
        let rec = JsonValue::Object(vec![
            (String::from("key"), JsonValue::Str(name.clone())),
            (String::from("seconds"), json_f64(*sec)),
            (
                String::from("status"),
                JsonValue::Str(String::from(if *green { "green" } else { "red" })),
            ),
            (
                String::from("run"),
                JsonValue::Str(params.run_id.to_owned()),
            ),
            (String::from("tree"), JsonValue::Str(params.tree.to_owned())),
        ]);
        let _ = append_jsonl(&rep_path, &rec);
    }
    let mut tier_fields = vec![
        (String::from("kind"), JsonValue::Str(String::from("tier"))),
        (String::from("tier"), JsonValue::Str(String::from(LOOP_JOB))),
        (
            String::from("place"),
            JsonValue::Str(params.opts.place.clone()),
        ),
        (
            String::from("gates"),
            JsonValue::Array(
                params
                    .artifact_gates
                    .iter()
                    .map(|(n, _, _)| JsonValue::Str(n.clone()))
                    .collect(),
            ),
        ),
        (
            String::from("seconds"),
            json_f64(params.raw_wp.unwrap_or(0.0)),
        ),
        (String::from("runner_wait"), json_f64(params.wall_wait)),
        (String::from("max_wait"), json_f64(params.max_wait)),
        (
            String::from("status"),
            JsonValue::Str(String::from(if params.exit_code == 0 {
                "green"
            } else {
                "red"
            })),
        ),
        (
            String::from("budget"),
            params.budget.map_or(JsonValue::Null, json_f64),
        ),
        (
            String::from("judgement"),
            JsonValue::Str(params.judgement.to_owned()),
        ),
    ];
    if let Some(r) = params.reason {
        tier_fields.push((String::from("reason"), JsonValue::Str(r.to_owned())));
    }
    if let Some(detail) = params.unread_detail {
        tier_fields.push((String::from("missing"), JsonValue::Str(detail.to_owned())));
    }
    tier_fields.push((
        String::from("run"),
        JsonValue::Str(params.run_id.to_owned()),
    ));
    tier_fields.push((String::from("tree"), JsonValue::Str(params.tree.to_owned())));
    let _ = append_jsonl(&rep_path, &JsonValue::Object(tier_fields));
}

pub(super) struct LoopVerdict {
    judgement: &'static str,
    reason: Option<&'static str>,
    annotation: bool,
    pub(super) exit_code: i32,
    message: String,
}

pub(super) fn judge_loop_reading(
    budget: Option<f64>,
    raw_wp: Option<f64>,
    unread_detail: Option<&str>,
    work_path: &str,
    place: &str,
) -> LoopVerdict {
    match (budget, raw_wp) {
        (None, _) => LoopVerdict {
            judgement: "not judged",
            reason: Some("no budget is declared"),
            annotation: true,
            exit_code: 0,
            message: String::from("loop: not judged: no budget is declared"),
        },
        (Some(b), None) => {
            let detail = unread_detail.unwrap_or("unknown");
            LoopVerdict {
                judgement: "not judged",
                reason: Some("the run's times could not be read"),
                annotation: true,
                exit_code: 0,
                message: format!(
                    "loop: not judged: the run's times could not be read ({detail}; budget {}s)",
                    format_compact_f64(b)
                ),
            }
        }
        (Some(b), Some(sec)) if sec <= b => LoopVerdict {
            judgement: "within",
            reason: None,
            annotation: false,
            exit_code: 0,
            message: format!("loop: within: {sec:.1}s of {}s", format_compact_f64(b)),
        },
        (Some(b), Some(sec)) => {
            let is_pr = place == "pull-request";
            let wp_tail = if work_path.is_empty() {
                String::new()
            } else {
                format!("; {work_path}")
            };
            LoopVerdict {
                judgement: "over",
                reason: None,
                annotation: !is_pr,
                exit_code: i32::from(is_pr),
                message: format!(
                    "loop: over: {sec:.1}s of {}s{wp_tail}",
                    format_compact_f64(b)
                ),
            }
        }
    }
}

#[must_use]
pub fn evaluate_forge_loop(opts: &ForgeLoopOptions, jobs_text: Option<&str>) -> ForgeLoopOutcome {
    let mut lines = Vec::new();
    let run_id = env_non_empty_or(RUN_ENV, NO_RUN);
    let tree = tree_id(&opts.root);
    let (_, thresholds_text) = load_thresholds_text(&opts.root, Path::new(THRESHOLDS_PATH));
    let budget = read_loop_ceiling(&thresholds_text, false);
    let artifact_gates = collect_artifact_gates(opts.artifacts.as_deref());
    let wf_text = fs::read_to_string(&opts.workflow).ok();
    let resolved = match (wf_text, jobs_text) {
        (None, _) => Err(format!(
            "workflow {} could not be read",
            opts.workflow.display()
        )),
        (Some(_), None) => Err(String::from("jobs input could not be read")),
        (Some(wf), Some(jt)) => {
            let dag = parse_workflow_needs(&wf);
            match topological_sort(&dag) {
                None => Err(String::from("workflow needs graph has a cycle")),
                Some(order) => parse_loop_spans(jt, opts.jobs_status, &dag).map(|mut spans| {
                    assign_span_waits(&mut spans, &dag);
                    (dag, order, spans)
                }),
            }
        }
    };
    let (spans, raw_wp, wall_wait, max_wait, work_path, unread_detail) = match resolved {
        Ok((dag, order, spans)) => {
            let (raw_wp, path_spans) = compute_critical_path(&spans, &dag, &order);
            let start_anchor = spans
                .iter()
                .map(|s| s.created_at.unwrap_or(s.started_at))
                .min()
                .unwrap_or(0);
            let end_anchor = spans.iter().map(|s| s.completed_at).max().unwrap_or(0);
            #[allow(clippy::cast_precision_loss)]
            let run_wall = ((end_anchor - start_anchor) as f64 / 1_000_000.0).max(0.0);
            let wall_wait = (run_wall - raw_wp).max(0.0);
            let max_wait = spans.iter().map(|s| s.wait).fold(0.0_f64, f64::max);
            if run_wall > 0.0 && max_wait > WAIT_THRESHOLD * run_wall {
                lines.push(format!(
                    "loop: runner wait: {max_wait:.1}s max ({wall_wait:.1}s across {run_wall:.1}s run, not judged)"
                ));
            }
            let chain: Vec<String> = path_spans
                .iter()
                .map(|s| format!("{} ({:.1}s)", s.name, s.seconds))
                .collect();
            let wp_str = format!("work path: {}", chain.join(" -> "));
            (spans, Some(raw_wp), wall_wait, max_wait, wp_str, None)
        }
        Err(detail) => (Vec::new(), None, 0.0, 0.0, String::new(), Some(detail)),
    };
    let verdict = judge_loop_reading(
        budget,
        raw_wp,
        unread_detail.as_deref(),
        &work_path,
        &opts.place,
    );
    if verdict.annotation {
        lines.push(format!("::warning title=ratchet-loop::{}", verdict.message));
    }
    lines.push(verdict.message);
    if let Some(ref rep) = opts.report {
        write_loop_records(
            rep,
            &LoopRecordParams {
                opts,
                spans: &spans,
                artifact_gates: &artifact_gates,
                raw_wp,
                wall_wait,
                max_wait,
                budget,
                judgement: verdict.judgement,
                reason: verdict.reason,
                unread_detail: unread_detail.as_deref(),
                exit_code: verdict.exit_code,
                run_id: &run_id,
                tree: &tree,
            },
        );
    }
    ForgeLoopOutcome {
        exit_code: verdict.exit_code,
        lines,
    }
}

// ============================================================================
// 4. ALREADY PROVEN (`ratchet ci already-proven`)
// ============================================================================
