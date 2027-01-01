use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::ci_ops::to_json_pretty;
use crate::json::{JsonValue, parse_json};
use crate::pipeline::{git_run, git_trimmed};

use super::{
    fetch_ticket, git_common_dir, local_default_branch, ready_local_tickets, run_feature_preflight,
    run_local_merge, run_split, slug_of,
};

#[derive(Debug, Clone, Default)]
#[allow(clippy::struct_excessive_bools)]
pub struct DrainOptions {
    pub action: String,
    pub ticket_ref: Option<String>,
    pub concurrency: usize,
    pub offline: bool,
    pub outcome: String,
    pub reasons: Vec<String>,
    pub result_path: Option<PathBuf>,
    pub plan_path: Option<PathBuf>,
    pub everything: bool,
    pub final_check: bool,
    pub drain_token: String,
    pub take_over: bool,
}

fn queue_dir(root: &Path) -> PathBuf {
    root.join(".ratchet/queue")
}

pub(super) fn queue_note_path(top: &Path, slug: &str) -> PathBuf {
    git_common_dir(top)
        .join("ratchet-queue")
        .join(format!("{slug}.json"))
}

pub(super) fn kept_patch_path(top: &Path, branch: &str) -> PathBuf {
    let safe = branch.replace('/', "__");
    git_common_dir(top)
        .join("ratchet-kept")
        .join(format!("{safe}.patch"))
}

pub(super) struct QueueNote {
    pub(super) branch: String,
    pub(super) base: String,
    pub(super) worktree: PathBuf,
    pub(super) start_head: String,
}

fn read_queue_note(top: &Path, slug: &str) -> Option<QueueNote> {
    let raw = fs::read_to_string(queue_note_path(top, slug)).ok()?;
    let val = parse_json(&raw).ok()?;
    let branch = val.get("branch")?.as_str()?.to_owned();
    let base = val.get("base")?.as_str()?.to_owned();
    let worktree = PathBuf::from(val.get("worktree")?.as_str()?);
    let start_head = val
        .get("start")
        .and_then(|s| s.get("head"))
        .and_then(JsonValue::as_str)?
        .to_owned();
    Some(QueueNote {
        branch,
        base,
        worktree,
        start_head,
    })
}

pub(super) fn write_queue_note(top: &Path, slug: &str, tref: &str, note: &QueueNote) {
    let path = queue_note_path(top, slug);
    let _ = path.parent().map(fs::create_dir_all);
    let obj = JsonValue::Object(vec![
        (String::from("ref"), JsonValue::Str(tref.to_owned())),
        (String::from("branch"), JsonValue::Str(note.branch.clone())),
        (String::from("base"), JsonValue::Str(note.base.clone())),
        (
            String::from("worktree"),
            JsonValue::Str(note.worktree.display().to_string()),
        ),
        (
            String::from("start"),
            JsonValue::Object(vec![
                (String::from("branch"), JsonValue::Str(note.branch.clone())),
                (
                    String::from("head"),
                    JsonValue::Str(note.start_head.clone()),
                ),
                (String::from("forge"), JsonValue::Null),
            ]),
        ),
    ]);
    let _ = fs::write(path, format!("{}\n", to_json_pretty(&obj)));
}

pub(super) fn read_quarantine(root: &Path) -> BTreeMap<String, String> {
    let path = queue_dir(root).join("quarantine.json");
    let Ok(raw) = fs::read_to_string(path) else {
        return BTreeMap::new();
    };
    let Ok(val) = parse_json(&raw) else {
        return BTreeMap::new();
    };
    let mut map = BTreeMap::new();
    if let Some(pairs) = val.as_object() {
        for (k, v) in pairs {
            if let Some(s) = v.as_str() {
                map.insert(k.clone(), s.to_owned());
            }
        }
    }
    map
}

fn write_quarantine(root: &Path, map: &BTreeMap<String, String>) {
    let dir = queue_dir(root);
    let _ = fs::create_dir_all(&dir);
    let pairs: Vec<(String, JsonValue)> = map
        .iter()
        .map(|(k, v)| (k.clone(), JsonValue::Str(v.clone())))
        .collect();
    let _ = fs::write(
        dir.join("quarantine.json"),
        format!("{}\n", to_json_pretty(&JsonValue::Object(pairs))),
    );
}

fn drain_plan(top: &Path, conc: usize, quarantine: &BTreeMap<String, String>) -> (i32, String) {
    let mut ready = Vec::new();
    let mut quarantined = Vec::new();
    let mut blocked = Vec::new();
    for t in ready_local_tickets(top) {
        if quarantine.contains_key(&t.ticket_ref) {
            quarantined.push(JsonValue::Str(t.ticket_ref));
        } else {
            let pre = run_feature_preflight(top, &t.ticket_ref, None, None);
            if pre.ok {
                ready.push(JsonValue::Str(t.ticket_ref));
            } else {
                blocked.push(JsonValue::Str(t.ticket_ref));
            }
        }
    }
    let obj = JsonValue::Object(vec![
        (String::from("concurrency"), JsonValue::U64(conc as u64)),
        (String::from("ready"), JsonValue::Array(ready)),
        (String::from("blocked"), JsonValue::Array(blocked)),
        (String::from("quarantined"), JsonValue::Array(quarantined)),
    ]);
    (0, format!("{}\n", to_json_pretty(&obj)))
}

fn drain_open(
    top: &Path,
    opts: &DrainOptions,
    quarantine: &BTreeMap<String, String>,
) -> (i32, String) {
    let Some(ref tref) = opts.ticket_ref else {
        return (2, String::from("drain: open requires a ticket ref\n"));
    };
    if let Some(reason) = quarantine.get(tref) {
        return (1, format!("open: `{tref}` is quarantined: {reason}\n"));
    }
    let pre = run_feature_preflight(top, tref, None, None);
    if !pre.ok {
        let first = pre
            .failures
            .first()
            .map_or("preflight failed", |f| f.detail.as_str());
        return (1, format!("open: {first}\n"));
    }
    let wt = top.join(".ratchet/worktrees").join(&pre.slug);
    let _ = fs::create_dir_all(top.join(".ratchet/worktrees"));
    let base_opt = local_default_branch(top);
    let base = base_opt.as_deref().unwrap_or("main");
    let _ = git_run(
        top,
        &[
            "worktree",
            "add",
            "--quiet",
            "-B",
            &pre.branch,
            &wt.to_string_lossy(),
            base,
        ],
    );
    let start_head = git_trimmed(&wt, &["rev-parse", "HEAD"]).unwrap_or_default();
    let note = QueueNote {
        branch: pre.branch.clone(),
        base: base.to_owned(),
        worktree: wt.clone(),
        start_head,
    };
    write_queue_note(top, &pre.slug, tref, &note);
    let obj = JsonValue::Object(vec![
        (String::from("ref"), JsonValue::Str(pre.ticket_ref)),
        (String::from("branch"), JsonValue::Str(pre.branch)),
        (String::from("base"), JsonValue::Str(base.to_owned())),
        (
            String::from("worktree"),
            JsonValue::Str(wt.display().to_string()),
        ),
        (String::from("named_gates"), JsonValue::Array(Vec::new())),
    ]);
    (0, format!("{}\n", to_json_pretty(&obj)))
}

fn drain_quarantine(
    top: &Path,
    opts: &DrainOptions,
    mut quarantine: BTreeMap<String, String>,
) -> (i32, String) {
    let Some(ref tref) = opts.ticket_ref else {
        return (2, String::from("drain: quarantine requires a ticket ref\n"));
    };
    if let Some(ref res_path) = opts.result_path {
        let Ok(raw) = fs::read_to_string(res_path) else {
            return (
                2,
                format!("drain: result file {} cannot be read\n", res_path.display()),
            );
        };
        if parse_json(&raw)
            .ok()
            .and_then(|v| v.as_object().map(|_| ()))
            .is_none()
        {
            return (
                2,
                format!(
                    "drain: result file {} holds no JSON object\n",
                    res_path.display()
                ),
            );
        }
    }
    let reason = if opts.reasons.is_empty() {
        String::from("quarantined by drain")
    } else {
        opts.reasons.join("; ")
    };
    quarantine.insert(tref.clone(), reason.clone());
    write_quarantine(top, &quarantine);
    (0, format!("quarantined: {tref} ({reason})\n"))
}

fn drain_close(top: &Path, opts: &DrainOptions) -> (i32, String) {
    let Some(ref tref) = opts.ticket_ref else {
        return (2, String::from("drain: close requires a ticket ref\n"));
    };
    if let Some(ticket) = fetch_ticket(top, tref) {
        let slug = slug_of(&ticket.title, ticket.number);
        let note = read_queue_note(top, &slug);
        let wt = note.as_ref().map_or_else(
            || top.join(".ratchet/worktrees").join(&slug),
            |n| n.worktree.clone(),
        );
        if wt.exists() {
            if let Some(ref n) = note
                && let Some(patch) = git_run(&wt, &["diff", "HEAD"])
                && !patch.trim().is_empty()
            {
                let kept = kept_patch_path(top, &n.branch);
                let _ = kept.parent().map(fs::create_dir_all);
                let _ = fs::write(kept, patch);
            }
            let _ = git_run(
                top,
                &["worktree", "remove", "--force", &wt.to_string_lossy()],
            );
        }
        let _ = fs::remove_file(queue_note_path(top, &slug));
    }
    let outcome = if opts.outcome.is_empty() {
        "waits"
    } else {
        opts.outcome.as_str()
    };
    (0, format!("closed: {tref} ({outcome})\n"))
}

fn drain_split(top: &Path, opts: &DrainOptions) -> (i32, String) {
    let (Some(tref), Some(plan_p)) = (&opts.ticket_ref, &opts.plan_path) else {
        return (
            2,
            String::from("drain: split requires <ref> and --plan <file>\n"),
        );
    };
    match run_split(top, "apply", tref, plan_p) {
        Ok((children, refused)) if refused.is_empty() => {
            let obj = JsonValue::Object(vec![(
                String::from("children"),
                JsonValue::Array(children.into_iter().map(JsonValue::Str).collect()),
            )]);
            (0, format!("{}\n", obj.to_json()))
        }
        Ok((_, refused)) => (1, format!("split: refused: {}\n", refused.join("; "))),
        Err(e) => (2, format!("split: the plan does not read: {e}\n")),
    }
}

fn drain_clean(top: &Path, opts: &DrainOptions) -> (i32, String) {
    let wt_root = top.join(".ratchet/worktrees");
    if let Ok(entries) = fs::read_dir(&wt_root) {
        for e in entries.flatten() {
            let _ = git_run(
                top,
                &["worktree", "remove", "--force", &e.path().to_string_lossy()],
            );
        }
    }
    let _ = fs::remove_dir_all(git_common_dir(top).join("ratchet-queue"));
    if opts.everything {
        let _ = fs::remove_file(queue_dir(top).join("quarantine.json"));
    }
    let token = if opts.drain_token.is_empty() {
        format!("drain-{}", std::process::id())
    } else {
        opts.drain_token.clone()
    };
    (0, format!("drain: cleaned (token={token})\n"))
}

fn drain_report(top: &Path, quarantine: &BTreeMap<String, String>) -> (i32, String) {
    let q_count = quarantine.len();
    let ready_count = ready_local_tickets(top).len();
    (
        0,
        format!("drain report: ready={ready_count} quarantined={q_count}\n"),
    )
}

fn drain_check(top: &Path, opts: &DrainOptions) -> (i32, String) {
    let Some(ref tref) = opts.ticket_ref else {
        return (2, String::from("drain: check requires a ticket ref\n"));
    };
    let Some(ticket) = fetch_ticket(top, tref) else {
        return (2, format!("check: {tref} was not found\n"));
    };
    let slug = slug_of(&ticket.title, ticket.number);
    let Some(note) = read_queue_note(top, &slug) else {
        return (
            2,
            format!("check: {tref} has no start to check against: `open` records it\n"),
        );
    };
    if !note.worktree.is_dir() {
        return (3, format!("check: {tref} has no queue work tree\n"));
    }
    let cur_branch =
        git_trimmed(&note.worktree, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap_or_default();
    let cur_head = git_trimmed(&note.worktree, &["rev-parse", "HEAD"]).unwrap_or_default();
    if cur_branch != note.branch || cur_head != note.start_head {
        return (
            1,
            format!(
                "publish check: `{}` moved since `open`; a role published\n",
                note.branch
            ),
        );
    }
    let tag = if opts.final_check { " (final)" } else { "" };
    (0, format!("drain: check ok for {tref}{tag}\n"))
}

fn drain_update(top: &Path, opts: &DrainOptions) -> (i32, String) {
    let Some(ref tref) = opts.ticket_ref else {
        return (2, String::from("drain: update requires a ticket ref\n"));
    };
    let Some(ticket) = fetch_ticket(top, tref) else {
        return (
            1,
            format!("update: {tref} is not rebased: ticket not found\n"),
        );
    };
    let slug = slug_of(&ticket.title, ticket.number);
    let Some(mut note) = read_queue_note(top, &slug) else {
        let branch = match ticket.number {
            Some(n) => format!("feature/{n}-{slug}"),
            None => format!("feature/{slug}"),
        };
        return (
            1,
            format!("update: {tref} is not rebased: `{branch}` has no queue work tree\n"),
        );
    };
    if !note.worktree.is_dir() {
        return (
            1,
            format!(
                "update: {tref} is not rebased: `{}` has no queue work tree\n",
                note.branch
            ),
        );
    }
    if git_run(
        &note.worktree,
        &["merge-base", "--is-ancestor", &note.base, "HEAD"],
    )
    .is_some()
    {
        let obj = JsonValue::Object(vec![
            (String::from("moved"), JsonValue::Bool(false)),
            (String::from("conflicts"), JsonValue::Array(Vec::new())),
        ]);
        return (0, format!("{}\n", to_json_pretty(&obj)));
    }
    let rebased = git_run(&note.worktree, &["rebase", "--quiet", &note.base]).is_some();
    if rebased {
        let new_head = git_trimmed(&note.worktree, &["rev-parse", "HEAD"]).unwrap_or_default();
        note.start_head = new_head;
        write_queue_note(top, &slug, tref, &note);
        let obj = JsonValue::Object(vec![
            (String::from("moved"), JsonValue::Bool(true)),
            (String::from("conflicts"), JsonValue::Array(Vec::new())),
        ]);
        return (0, format!("{}\n", to_json_pretty(&obj)));
    }
    let conflicts: Vec<JsonValue> =
        git_run(&note.worktree, &["diff", "--name-only", "--diff-filter=U"])
            .unwrap_or_default()
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| JsonValue::Str(l.trim().to_owned()))
            .collect();
    let _ = git_run(&note.worktree, &["rebase", "--abort"]);
    let obj = JsonValue::Object(vec![
        (String::from("moved"), JsonValue::Bool(false)),
        (String::from("conflicts"), JsonValue::Array(conflicts)),
    ]);
    (2, format!("{}\n", to_json_pretty(&obj)))
}

fn drain_land(top: &Path, opts: &DrainOptions) -> (i32, String) {
    let Some(ref tref) = opts.ticket_ref else {
        return (2, String::from("drain: land requires a ticket ref\n"));
    };
    let (code, lines) = run_local_merge(top, Some(tref), false, false);
    (code, format!("{}\n", lines.join("\n")))
}

fn drain_restore(top: &Path, opts: &DrainOptions) -> (i32, String) {
    let branch = opts.ticket_ref.as_deref().unwrap_or("");
    let kept = kept_patch_path(top, branch);
    if kept.is_file() {
        let dirty = git_run(top, &["status", "--porcelain"]).is_some_and(|s| !s.trim().is_empty());
        if !dirty && git_run(top, &["apply", &kept.to_string_lossy()]).is_some() {
            let _ = fs::remove_file(&kept);
            return (0, format!("restored: `{branch}`\n"));
        }
    }
    (1, format!("restore: nothing of `{branch}` is set aside\n"))
}

#[must_use]
pub fn run_drain(root: &Path, opts: &DrainOptions) -> (i32, String) {
    let Some(top_str) = git_trimmed(root, &["rev-parse", "--show-toplevel"]) else {
        return (
            2,
            format!("drain: {} is not a git repository\n", root.display()),
        );
    };
    let top = PathBuf::from(top_str);
    let conc = opts.concurrency.max(1);
    let quarantine = read_quarantine(&top);
    match opts.action.as_str() {
        "plan" => drain_plan(&top, conc, &quarantine),
        "open" => drain_open(&top, opts, &quarantine),
        "quarantine" => drain_quarantine(&top, opts, quarantine),
        "close" => drain_close(&top, opts),
        "split" => drain_split(&top, opts),
        "clean" => drain_clean(&top, opts),
        "report" => drain_report(&top, &quarantine),
        "check" => drain_check(&top, opts),
        "update" => drain_update(&top, opts),
        "land" => drain_land(&top, opts),
        "restore" => drain_restore(&top, opts),
        other => (2, format!("drain: unknown action '{other}'\n")),
    }
}
