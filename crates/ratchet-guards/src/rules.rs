use crate::{Decision, Verdict};

const DISPUTE: &str = "Do not work around it. If you believe the gate is wrong, stop, write a gate dispute (docs/disputes/NNNN-<slug>.md) and report it to whoever started you.";
const ON_A_BRANCH: &str = "Make the change on a branch (`git switch -c <name>`) and commit it there: the merge judge reads it and sends it to the owner when it must.";
const WITHOUT_REWRITING: &str = "Bring the branch up to date without rewriting it: merge the default branch into it, or add a new commit. The merge job lands it, or with no forge the `merge` entry point does.";
const ALLOW: &str = "Allow it?";

struct RuleSpec {
    decision: Decision,
    because: &'static str,
    way_out: &'static str,
    owner_ask: bool,
}

#[allow(clippy::too_many_lines)]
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
        "no-verify" => RuleSpec {
            decision: Decision::Deny,
            because: "skips the git hooks",
            way_out: "Rerun the git command without `--no-verify` or `-n`, and fix what the hook reports.",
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
        "rewrite-history" => RuleSpec {
            decision: Decision::Deny,
            because: "rewrites history",
            way_out: WITHOUT_REWRITING,
            owner_ask: false,
        },
        "merge-pr" => RuleSpec {
            decision: Decision::Deny,
            because: "merges a pull request, which in a project on the method only the merge job or the owner does",
            way_out: DISPUTE,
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
        _ => RuleSpec {
            decision: Decision::Ask,
            because: "The guard could not check this tool call",
            way_out: "Allow it only if you know what it does.",
            owner_ask: true,
        },
    }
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
        format!(
            "{prefix} Ratchet guard denied this tool call; no part of it ran. It {}: {detail}{stop} Next: {} If the call also did unrelated work, redo that in a tool call of its own.",
            spec.because, spec.way_out
        )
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
            "no-verify",
            "skip-hooks",
            "hooks-path",
            "force-push",
            "push-main",
            "reset-main",
            "default-ref",
            "rewrite-history",
            "merge-pr",
            "branch-protection",
            "repo-settings",
            "labels",
            "agent-ready-label",
            "workflow-runs",
            "nested-settings",
            "plugin-removal",
            "workflow-write",
            "instructions-write",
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
}
