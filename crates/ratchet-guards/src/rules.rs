use crate::{Decision, Verdict};

const DISPUTE: &str = "Do not work around it. If you believe the gate is wrong, stop, write a gate dispute (docs/disputes/NNNN-<slug>.md) and report it to whoever started you.";
const ON_A_BRANCH: &str = "Make the change on a branch (`git switch -c <name>`) and commit it there: the merge judge reads it and sends it to the owner when it must.";
const WITHOUT_REWRITING: &str = "Bring the branch up to date without rewriting it: merge the default branch into it, or add a new commit. The merge job lands it, or with no forge the `merge` entry point does.";
const ALLOW: &str = "Allow it?";
const NAME_THE_DIRECTORY: &str = "Give the file a path the guard can follow, an absolute one or one after a `cd` to a literal directory, and it is judged where it lands.";
const SWITCH_ALONE: &str = "Run the branch switch in a tool call of its own and make the change in the next one: the guard reads the branch then.";
const OWNERS_HAND: &str = "A merge the judge leaves to the owner is the owner's to make, in the forge's interface or their own terminal: report its reasons to them.";
const WAITS: &str = "`just merge-ready --head <branch>` prints each reason one waits, one a line.";
const LOCALLY: &str = "Where the default branch tracks a remote, `git pull --ff-only` brings it up to date. To try a merge, a cherry-pick or a read-tree, first move to a detached `HEAD` (`git switch --detach`) or a scratch branch in a tool call of its own, and run it there.";
const MERGE_PR_WAY_OUT: &str = "Leave it to the merge job: it merges a pull request by itself once its checks pass and nothing in it needs the owner, and `just merge-ready --head <branch>` prints each reason one waits, one a line. A merge the judge leaves to the owner is the owner's to make, in the forge's interface or their own terminal: report its reasons to them.";
const MERGE_DEFAULT_WAY_OUT: &str = "Leave it to what merges by itself: with no forge `just merge <branch>` merges a branch when the merge judge and `check` pass it, and on a forge the merge job merges its pull request.";

struct RuleSpec {
    decision: Decision,
    because: &'static str,
    way_out: &'static str,
    owner_ask: bool,
}

fn rule_spec(rule: &str) -> RuleSpec {
    match rule {
        "attestation-lock" => RuleSpec {
            decision: Decision::Deny,
            because: "writes, edits, or deletes out-of-band review attestations or signing keys",
            way_out: "Leave ~/.ratchet/attestations intact. Only the out-of-band reviewer or owner generates and signs review attestations outside the coding-agent session.",
            owner_ask: false,
        },
        "holdout-lock" => RuleSpec {
            decision: Decision::Deny,
            because: "modifies or deletes an active blind holdout test or its lockfile",
            way_out: "Do not edit or weaken locked holdout tests or remove .ratchet/holdout-lock.json. Fix the implementation so the holdout tests pass, or if the spec itself is wrong, stop and file a dispute via `/ratchet:dispute` (docs/disputes/NNNN-<slug>.md).",
            owner_ask: false,
        },
        "guard-path-default" => RuleSpec {
            decision: Decision::Deny,
            because: "changes a guard path where the commit lands on the default branch, which no merge judge reads",
            way_out: ON_A_BRANCH,
            owner_ask: false,
        },
        "guard-path-locked" => RuleSpec {
            decision: Decision::Deny,
            because: "edits a guard path that only the owner changes, by hand, outside an agent session",
            way_out: DISPUTE,
            owner_ask: false,
        },
        "guard-path-write" => RuleSpec {
            decision: Decision::Deny,
            because: "writes, moves or deletes, from the shell, a guard path that only the owner changes",
            way_out: DISPUTE,
            owner_ask: false,
        },
        "guard-path-unseen-switch" => RuleSpec {
            decision: Decision::Deny,
            because: "changes a guard path after a command that may switch branches in a way the guard cannot read, so the change may land on the default branch",
            way_out: SWITCH_ALONE,
            owner_ask: false,
        },
        "no-verify" => RuleSpec {
            decision: Decision::Deny,
            because: "skips the git hooks",
            way_out: "Rerun the git command without `--no-verify` or `-n`, and fix what the hook reports.",
            owner_ask: false,
        },
        "queue-final-check" => RuleSpec {
            decision: Decision::Deny,
            because: "a commit in a queue work tree before `ratchet drain check <ticket> --final` has passed, or on a one-ticket run's branch before `ratchet publish-check` has passed, leaves nothing to tell the orchestrator's commit from a role's",
            way_out: "First run `ratchet drain check <ticket> --final` in a drain, or `ratchet publish-check` in a one-ticket run, and commit when it is green.",
            owner_ask: false,
        },
        "skip-hooks" => RuleSpec {
            decision: Decision::Deny,
            because: "skips or uninstalls the pre-commit hooks",
            way_out: "Rerun without skipping or uninstalling pre-commit hooks (unset `SKIP`, keep hooks installed), and fix what the hook reports.",
            owner_ask: false,
        },
        "hooks-path" => RuleSpec {
            decision: Decision::Deny,
            because: "redirects git hooks or overrides git config",
            way_out: "Rerun the git command without overriding `core.hooksPath` or hook config.",
            owner_ask: false,
        },
        "force-push" => RuleSpec {
            decision: Decision::Deny,
            because: "force-pushes, which rewrites published history",
            way_out: WITHOUT_REWRITING,
            owner_ask: false,
        },
        "push-main" => RuleSpec {
            decision: Decision::Deny,
            because: "pushes to the default branch directly, where the method lands a change only through a merged pull request",
            way_out: "Push a branch and open a pull request instead.",
            owner_ask: false,
        },
        "reset-main" => RuleSpec {
            decision: Decision::Deny,
            because: "moves main back or sideways with a reset",
            way_out: "Work on a branch (`git switch -c <name>`) or update the default branch with `git pull --ff-only` instead of resetting it.",
            owner_ask: false,
        },
        "default-ref" => RuleSpec {
            decision: Decision::Deny,
            because: "moves, deletes or re-points the default branch, or a ref or setting it is read through",
            way_out: "Fetch instead (`git fetch origin <default>`) and work against `origin/<default>` without moving the local default branch.",
            owner_ask: false,
        },
        "pr-title" => RuleSpec {
            decision: Decision::Deny,
            because: "sets a pull-request title that fails the `commits` gate (`type(scope): summary`, at most 72 characters, no trailing full stop)",
            way_out: "Shorten or reformat `--title` to `type(scope): summary` (<= 72 chars, no trailing full stop) and rerun `gh pr create`/`edit`.",
            owner_ask: false,
        },
        "amend-pushed" => RuleSpec {
            decision: Decision::Deny,
            because: "amends a commit that is already pushed",
            way_out: WITHOUT_REWRITING,
            owner_ask: false,
        },
        "rewrite-history" => RuleSpec {
            decision: Decision::Deny,
            because: "rewrites history",
            way_out: WITHOUT_REWRITING,
            owner_ask: false,
        },
        "merge-pr" => RuleSpec {
            decision: Decision::Deny,
            because: "merges a pull request, which in a project on the method only the merge job or the owner does",
            way_out: MERGE_PR_WAY_OUT,
            owner_ask: false,
        },
        "merge-pr-unadopted" => RuleSpec {
            decision: Decision::Ask,
            because: "merges a pull request",
            way_out: "The merge job merges a pull request by itself once its checks pass and nothing in it needs you. Once they pass, it comments on the pull request with each reason it waits for you, one a line, and `just merge-ready --head <branch>` prints the same reasons here.",
            owner_ask: false,
        },
        "merge-pr-no-job" => RuleSpec {
            decision: Decision::Deny,
            because: "merges a pull request, which in a project on the method only a merge job or the owner does",
            way_out: OWNERS_HAND,
            owner_ask: false,
        },
        "merge-default" => RuleSpec {
            decision: Decision::Deny,
            because: "merges another branch into the default branch, which in a project on the method only the merge entry point, the merge job or the owner does",
            way_out: MERGE_DEFAULT_WAY_OUT,
            owner_ask: false,
        },
        "merge-default-no-job" => RuleSpec {
            decision: Decision::Deny,
            because: "merges another branch into the default branch, which in a project on the method only the merge entry point, a merge job or the owner does",
            way_out: LOCALLY,
            owner_ask: false,
        },
        "merge-default-unadopted" => RuleSpec {
            decision: Decision::Ask,
            because: "merges another branch into the default branch",
            way_out: WAITS,
            owner_ask: false,
        },
        "sync-default" => RuleSpec {
            decision: Decision::Deny,
            because: "brings the default branch up to date with what its remote holds, on a line where a setting, another repository or an earlier command may point the sync at another branch instead",
            way_out: "Where the default branch tracks a remote, run the sync in a tool call of its own: `git pull --ff-only` then passes.",
            owner_ask: false,
        },
        "sync-default-unadopted" => RuleSpec {
            decision: Decision::Ask,
            because: "This brings the default branch up to date with what its remote holds, on a line where a setting, another repository or an earlier command may point the sync at another branch instead",
            way_out: "Run in a tool call of its own, the sync passes with no question. Allow it only if you know what the line points it at.",
            owner_ask: true,
        },
        "unread-query" => RuleSpec {
            decision: Decision::Ask,
            because: "The guard cannot read a forge query whose body is in a file, so it cannot tell a read from a merge",
            way_out: "Written on the command line, the same query is read and judged, and a read passes with no question. Allow it only if you know what the file holds.",
            owner_ask: true,
        },
        "unresolved-directory" => RuleSpec {
            decision: Decision::Deny,
            because: "writes a relative path after a cd the guard cannot follow; it may be a guard path that only the owner changes, or one on the default branch",
            way_out: NAME_THE_DIRECTORY,
            owner_ask: false,
        },
        "branch-protection" => RuleSpec {
            decision: Decision::Deny,
            because: "reads or changes branch protection or rulesets",
            way_out: "Ask the owner to inspect or change branch protection and rulesets directly.",
            owner_ask: false,
        },
        "repo-settings" => RuleSpec {
            decision: Decision::Deny,
            because: "changes repository, secret, variable or workflow settings",
            way_out: "Ask the owner to change repository, secret, variable, or workflow settings directly.",
            owner_ask: false,
        },
        "labels" => RuleSpec {
            decision: Decision::Deny,
            because: "manages labels",
            way_out: "Ask the owner to create, edit, or delete repository labels directly.",
            owner_ask: false,
        },
        "agent-ready-label" => RuleSpec {
            decision: Decision::Ask,
            because: "This marks a ticket ready for agents to build without you, which is yours to decide",
            way_out: ALLOW,
            owner_ask: true,
        },
        "workflow-runs" => RuleSpec {
            decision: Decision::Deny,
            because: "deletes or cancels workflow runs",
            way_out: "Let CI runs finish, or ask the owner to cancel or delete workflow runs directly.",
            owner_ask: false,
        },
        "nested-settings" => RuleSpec {
            decision: Decision::Deny,
            because: "starts a coding harness with alternate settings sources or with hooks or plugins off",
            way_out: "Run the harness with its normal settings, hooks, and plugins enabled.",
            owner_ask: false,
        },
        "plugin-removal" => RuleSpec {
            decision: Decision::Deny,
            because: "disables or removes a harness plugin, package or marketplace",
            way_out: "Leave harness plugins, packages, and marketplaces intact; only the owner disables or removes them.",
            owner_ask: false,
        },
        "workflow-write" => RuleSpec {
            decision: Decision::Ask,
            because: "This changes what GitHub runs with this repository's secrets, before any merge",
            way_out: ALLOW,
            owner_ask: true,
        },
        "instructions-write" => RuleSpec {
            decision: Decision::Ask,
            because: "This changes the instructions agents follow in this project, starting now",
            way_out: ALLOW,
            owner_ask: true,
        },
        "ci-sharded-local" => RuleSpec {
            decision: Decision::Deny,
            because: "runs a sharded heavy gate locally in a forge-backed repository that runs it in CI (`ci.yml`)",
            way_out: "Run `just check-push`, push the branch, and watch CI (`gh run list --branch <branch>` / `gh run watch <id>`), or narrow to a single file/test when debugging a CI failure.",
            owner_ask: false,
        },
        "shell-syntax" => RuleSpec {
            decision: Decision::Deny,
            because: "contains an unclosed quote, backtick, or command substitution that the shell parser cannot read",
            way_out: "Close every single quote, double quote, backtick, and `$(...)` substitution in the shell command and rerun.",
            owner_ask: false,
        },
        "unreadable-patch" => RuleSpec {
            decision: Decision::Deny,
            because: "passes a patch whose target file paths cannot be parsed",
            way_out: "Format the patch with `*** Add File:` / `*** Update File:` / `*** Delete File:` headers or unified diff `--- a/<path>` / `+++ b/<path>` headers and rerun.",
            owner_ask: false,
        },
        "ticket-edit-unreadable" => RuleSpec {
            decision: Decision::Deny,
            because: "edits a local ticket record with arguments whose resulting text cannot be reconstructed to check ticket triage status",
            way_out: "Edit the ticket with explicit `old_string`/`new_string`, valid line range and replacement content, or `Write` so the guard can verify its `Status` line.",
            owner_ask: false,
        },
        _ => RuleSpec {
            decision: Decision::Ask,
            because: "The guard could not check this tool call",
            way_out: "Allow it only if you know what it does.",
            owner_ask: true,
        },
    }
}

pub const RULE_NAMES: [&str; 41] = [
    "attestation-lock",
    "holdout-lock",
    "guard-path-default",
    "guard-path-locked",
    "guard-path-write",
    "guard-path-unseen-switch",
    "no-verify",
    "queue-final-check",
    "skip-hooks",
    "hooks-path",
    "force-push",
    "push-main",
    "reset-main",
    "default-ref",
    "pr-title",
    "amend-pushed",
    "rewrite-history",
    "merge-pr",
    "merge-pr-unadopted",
    "merge-pr-no-job",
    "merge-default",
    "merge-default-no-job",
    "merge-default-unadopted",
    "sync-default",
    "sync-default-unadopted",
    "unread-query",
    "unresolved-directory",
    "branch-protection",
    "repo-settings",
    "labels",
    "agent-ready-label",
    "workflow-runs",
    "nested-settings",
    "plugin-removal",
    "workflow-write",
    "instructions-write",
    "ci-sharded-local",
    "shell-syntax",
    "unreadable-patch",
    "ticket-edit-unreadable",
    "unreadable",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleExplanation {
    pub rule: &'static str,
    pub decision: Decision,
    pub because: &'static str,
    pub way_out: &'static str,
}

#[must_use]
pub fn explain_rule(rule: &str) -> Option<RuleExplanation> {
    let &known = RULE_NAMES.iter().find(|&&name| name == rule)?;
    let spec = rule_spec(known);
    Some(RuleExplanation {
        rule: known,
        decision: spec.decision,
        because: spec.because,
        way_out: spec.way_out,
    })
}

#[must_use]
pub fn make_verdict(rule: &str, detail: &str, source: &str) -> Verdict {
    let spec = rule_spec(rule);
    let prefix = format!("[ratchet:{rule}]");
    let message = if spec.owner_ask {
        format!(
            "{prefix} {} ({detail}). Next: {}",
            spec.because, spec.way_out
        )
    } else {
        let mut stop = if detail.ends_with('.') {
            String::new()
        } else {
            String::from(".")
        };
        if !source.is_empty() {
            stop.push(' ');
            stop.push_str(source);
        }
        if matches!(spec.decision, Decision::Deny) {
            format!(
                "{prefix} Ratchet guard denied this tool call; no part of it ran. It {}: {detail}{stop} Next: {} If the call also did unrelated work, redo that in a tool call of its own.",
                spec.because, spec.way_out
            )
        } else {
            format!(
                "{prefix} An agent asks to run a tool call that {}: {detail}{stop} Next: {} Approve only if you have read them and want this change in now.",
                spec.because, spec.way_out
            )
        }
    };
    Verdict::new(
        spec.decision,
        rule,
        message,
        Some(String::from(spec.way_out)),
    )
}

#[must_use]
pub fn strictest(verdicts: Vec<Verdict>) -> Option<Verdict> {
    let mut best: Option<Verdict> = None;
    for verdict in verdicts {
        let rank = match verdict.decision {
            Decision::Allow => 0,
            Decision::Ask => 1,
            Decision::Deny => 2,
        };
        let best_rank = best.as_ref().map_or(0, |v| match v.decision {
            Decision::Allow => 0,
            Decision::Ask => 1,
            Decision::Deny => 2,
        });
        if best.is_none() || rank > best_rank {
            best = Some(verdict);
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use crate::{Decision, Verdict};

    use super::{make_verdict, strictest};

    #[test]
    fn renders_all_rule_messages_and_picks_strictest() {
        let rules = [
            "attestation-lock",
            "holdout-lock",
            "guard-path-default",
            "guard-path-locked",
            "guard-path-write",
            "guard-path-unseen-switch",
            "no-verify",
            "queue-final-check",
            "skip-hooks",
            "hooks-path",
            "force-push",
            "push-main",
            "reset-main",
            "default-ref",
            "pr-title",
            "amend-pushed",
            "rewrite-history",
            "merge-pr",
            "merge-pr-unadopted",
            "merge-pr-no-job",
            "merge-default",
            "merge-default-no-job",
            "merge-default-unadopted",
            "sync-default",
            "sync-default-unadopted",
            "unread-query",
            "unresolved-directory",
            "branch-protection",
            "repo-settings",
            "labels",
            "agent-ready-label",
            "workflow-runs",
            "nested-settings",
            "plugin-removal",
            "workflow-write",
            "instructions-write",
            "ci-sharded-local",
            "shell-syntax",
            "unreadable-patch",
            "ticket-edit-unreadable",
            "unreadable",
        ];
        for rule in rules {
            let v = make_verdict(rule, "detail.", "source");
            assert!(v.message.starts_with(&format!("[ratchet:{rule}]")));
            assert!(v.message.contains("Next:"));
        }
        let plain = make_verdict("no-verify", "git commit --no-verify", "");
        assert!(plain.message.contains("git commit --no-verify. Next:"));

        let ask = make_verdict("agent-ready-label", "gh issue edit agent-ready", "");
        let deny = make_verdict("no-verify", "git commit --no-verify", "");
        let allow = Verdict::new(Decision::Allow, "ok", "ok", None);
        assert_eq!(strictest(vec![]), None);
        assert_eq!(
            strictest(vec![allow, ask.clone(), deny.clone()]).map(|v| v.rule),
            Some(String::from("no-verify"))
        );
        assert_eq!(
            strictest(vec![deny, ask]).map(|v| v.rule),
            Some(String::from("no-verify"))
        );
    }

    #[test]
    fn explains_every_known_rule_and_rejects_unknown() {
        for rule in super::RULE_NAMES {
            let exp = super::explain_rule(rule);
            assert!(exp.is_some(), "missing explanation for rule {rule}");
            let info = exp.as_ref().map(|e| (&e.rule, &e.because, &e.way_out));
            assert!(info.is_some_and(|(r, b, w)| *r == rule && !b.is_empty() && !w.is_empty()));
        }
        assert!(super::explain_rule("no-such-rule").is_none());
    }
}
