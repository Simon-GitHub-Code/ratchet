---
name: drain
description: Drain multiple queued agent-ready tickets autonomously in parallel work trees using scripts/drain.py, quarantining blocked tickets while continuing independent siblings and ending in one report.
disable-model-invocation: true
---

# Drain queued tickets

Load the `ratchet:method` skill first. [pipeline.md](../method/pipeline.md) says what the roles do, and [records.md](../method/records.md) what each ticket carries.

`/ratchet:drain` (with `--concurrency N` when the owner wants another cap than three) builds every agent-ready ticket autonomously in parallel work trees and merges what the merge judge passes. To build a single ticket end-to-end (including `--resume`), use `/ratchet:feature <ticket>` ([feature](../feature/SKILL.md)).

The owner types `/ratchet:drain` once and steps away, so nothing asks the owner anything until the report is printed.

- **The input.** Agent-ready tickets carrying the method's `## Intent & Invariants` (or legacy `## Conjecture`) and `## Operability` sections and the owner's agent-ready label (`ready-for-agent`, mapped in `docs/agents/triage-labels.md`).
- **Competing-hypotheses loop-breaker.** When the same gate fails twice on a ticket's branch (check with `python3 -E -s -B -X pycache_prefix=/nonexistent/ratchet-no-bytecode "${CLAUDE_PLUGIN_ROOT}/scripts/adr_tripwires.py" --check-loop-breaker --root <worktree>`), require at least two explicit competing hypotheses and one discriminating check before attempting a third patch.
- **The Workflow call.** Call the Workflow tool by the workflow's name, `ratchet:pipeline`, in every Workflow call on this page. A harness that lists no plugin workflow by name takes `scriptPath: "${CLAUDE_PLUGIN_ROOT}/workflows/pipeline.js"` instead (or `ScriptPath: "${CLAUDE_PLUGIN_ROOT}/workflows/pipeline.py"` with `Args` on a harness whose workflow tool runs workflow scripts, which delegates to the same `workflows/pipeline.js` definition), once you have read that file.
- **The turn.** Stay in the turn until every workflow you start has returned.
- **Companion hooks & worker preambles.** Every parallel worktree pipeline run automatically inherits optional user `~/.ratchet/config.toml` (`worker_preamble_files`, `worker_preamble_lines`, `[companions.roles]`) and repository advisory `ratchet.toml` `[companions]` via `scripts/companions.py`, preserving full harness inheritance while staying silent and self-contained standalone.
- `scripts/drain.py` decides the order, the cap, each ticket's state, quarantine isolation, and the report.
- The merge judge merges and `D update` rebases: never merge by hand and never rebase by hand. Open questions go to the owner at step 7: never answer a question for the owner.

Run every command below from the repository's own checkout, on the default branch. `D` stands for `python3 -E -s -B -X pycache_prefix=/nonexistent/ratchet-no-bytecode "${CLAUDE_PLUGIN_ROOT}/scripts/drain.py"`.

## Steps

1. **Clear what an interrupted drain left.**
   - Run `D clean --all --root .`.
   - It prints this drain's token on stderr (`drain: <token>`). Keep it. When you resume this drain, pass `--drain <token>` to `clean --all` and to `report`.
   - **Exit 2 with `another drain is running`:** another session's drain holds the repository. Stop and report it. `--take-over` is for the owner to say, when that drain is gone for good.

   Done when you hold the token, or you have reported the other drain and stopped.

2. **The plan.**
   - Run `D plan --root .`, with `--concurrency N` when given. It prints JSON: `base`, `forge`, `blocked`, `start`, `agents_at_most`, and per ticket its `state`, `branch`, `worktree`, `why` and `waits_on`.
   - **`blocked` is not empty:** the checkout is not fit to build on, and each buildable ticket's `why` says so. A `hooks:` line that does not end in an `the owner:` command is yours to repair: run the command it names in one Bash call, then plan again. Otherwise report each line, which ends with what fixes it, and stop.
   - **`blocked` is empty:** say in one or two sentences what the drain will do, and go on without asking. Say how many tickets it builds and how many at once, which are refused or held and why, and the cost: at most `agents_at_most` agents.

   Done when `blocked` is empty and you have said what the drain will do, or you have reported each line and stopped.

3. **Start the pipelines.**
   - For each ticket in `start`, run `D open <ticket> --root .`. Exit 0 prints its `branch`, `worktree`, `base` and `named_gates`. Exit 1 means the plan does not start it. Exit 1 with a line that says `cannot be written` means stop the drain: report that line to the owner word for word, and do not retry or commit.
   - `open` is the gate on the order and the cap, so make every branch and work tree through it, none by hand.
   - Call the Workflow tool once per ticket opened, every call in one message so the runs are concurrent:

   ```
   name: "ratchet:pipeline"
   args: { "ref": "<ticket>", "branch": "<branch>", "base": "<base>", "root": "<worktree>", "preflight": "${CLAUDE_PLUGIN_ROOT}/scripts/feature_preflight.py", "holdout": true, "namedGates": <the open's named_gates> }
   ```

   Each drained ticket runs the always-on Blind Spec-Test Author (`holdout`) stage before `implement`, write-locking its red-proved holdout tests in `.ratchet/holdout-lock.json` (`[ratchet:holdout-lock]`) and verifying their SHA-256 digests after `implement` finishes.

   **A run that errors.** An agent that dies ends the run in a thrown error ("resume the run to retry") and no result.
   - First run `D check <ticket> --root .`, with no `--final`, since a role can still commit in the resume. On any exit but 0, settle it as [The publish check](#the-publish-check) says, and do not resume.
   - Resume that run once: the same Workflow call with its resume.
   - If it errors again, the ticket is not parked and the drain does not stop. Run `D close <ticket> --outcome waits --reason "errored: the pipeline run errored twice: <the error's first line>" --root .`.
   - A run that returns a result, even a refused one, never takes this path.
   - The same holds for the rejudge of step 4.4: resume it once, then close the ticket the same way.

   Done when every ticket in `start` is opened and its run started, or `open` refused it.

4. **Settle each result, one ticket at a time,** in the order they arrive, finishing one before the next: two changes that passed apart can fail together. Each sub-step runs in the ticket's work tree.

   1. **Not approved.**
      - **A result with `tooLarge`** is split as [Too large](../feature/SKILL.md#too-large-the-agent-splits-it) says, or parked there when its split is refused. The parts join the plan and the drain goes on.
      - **Any other `verdict` than `approve`** quarantines the ticket so the drain does not loop infinitely while independent queued tickets continue. Write the result to a file made with `mktemp` and run `D quarantine <ticket> --result <file> --root .` (or `D close <ticket> --outcome parked --result <file> --root .`). It removes the work tree, sets what the agents left aside as a file under the git directory with a `kept:` line that names the file and `drain.py restore <branch>`, records the quarantine reason in `.ratchet/queue/quarantine.json`, and holds the ticket until each kind of hold the result names is met. A file that holds no JSON object is refused and nothing is closed: write the result there again and rerun.
      - Keep the result's `openQuestions` for step 7.
   2. **Commit.** On `approve`:
      - First run `D check <ticket> --final --root .`. On any exit but 0, settle it as [The publish check](#the-publish-check) says, and commit nothing.
      - Commit everything the work tree holds (`git add -A`) with the subject `<type>(<scope>): <the slug, hyphens as spaces>`. The type is `feat` for a ticket that adds behaviour and `fix` for one that repairs it.
      - The subject is at most 72 characters (tier 0 refuses more). When it is longer, drop whole words from the end of the slug until it fits, never cutting a word or leaving a trailing `and`, `a`, `the`, `of` or `to`, and put the ticket's full title in the body.
      - The body holds `Closes <ref>`, whether or not the subject was shortened.
   3. **Bring it up to date.** Run `D update <ticket> --root .`. When it prints JSON, the JSON decides, whatever `drain:` or `merge:` line came before it.
      - **Exit 0 with `"moved": false`:** go to step 4.5.
      - **Exit 0 with `"moved": true`:** run `check` and note whether it is red. Then step 4.4.
      - **Exit 2 with JSON:** the rebase stopped on the `conflicts` it prints, and the branch is as it was. Then step 4.4.
      - **Exit 1 with `update: <ref> is merged and is not rebased`:** the ticket has landed. Do not close it. Go on at step 5 (`D plan`); the report lists it under Merged.
      - **Any other exit 1** (`update: <ref> is not rebased: <why>`): close the ticket with `--outcome waits --reason "<the line it printed>"`.
   4. **Judge it again.** After a rebase or a conflict the first review no longer describes the change:

      ```
      name: "ratchet:pipeline"
      args: { "ref": "<ticket>", "branch": "<branch>", "base": "<base>", "root": "<worktree>", "rejudge": { "slug": "<slug>", "specPath": "<specPath>", "conflicts": [<the conflicts>], "checkRed": <true when check was red>, "dependencies": <the first result's dependencies>, "namedGates": <the first result's namedGates>, "assumptions": <the first result's assumptions>, "settled": <the first result's settled>, "parent": <the first result's parent>, "deployed": <the first result's deployed>, "flag": <the first result's flag> } }
      ```

      - One agent finishes the rebase and gets `check` green, only when there was a conflict or a red `check`.
      - Then the reviewer judges the change as it stands, held to the readings the first run's ticket check settled (`settled`), so a case the first run assumed is not read as open again.
      - **Not `approve`:** park or quarantine as in step 4.1.
      - **Otherwise:** run `D check <ticket> --final --root .` first, since the rebase recorded a new start that `land` refuses until a final check passes it. On any exit but 0, settle it as [The publish check](#the-publish-check) says. On 0, commit its `filesChanged`, if any, and use its `verdictRecord` in place of the first.
   5. **The records.** Make them as [The records of an approved change](../feature/SKILL.md#the-records-of-an-approved-change) says, with the verdict record from the latest result.
   6. **Land it.**
      - **With no forge:** `D land <ticket> --root .` runs the binding's `merge` entry point, prints the judge's lines, removes the work tree and records merged or waiting with every reason. Exit 2 means it could not ask: report what it printed and leave the ticket.
        - **It printed `merge: wait` with a reason that names `merge --deep`:** run `just merge --deep` in the background and wait on its exit, never on a timer, then run `D land <ticket> --root .` once more.
      - **With a forge:** push, and open the pull request as [The pull request](../feature/SKILL.md#the-pull-request) says. Watch `ci` for `HEAD` to completion (`python3 -E -s -B -X pycache_prefix=/nonexistent/ratchet-no-bytecode "${CLAUDE_PLUGIN_ROOT}/scripts/watch_ci.py"` or `gh run list` + `gh run watch`, never `gh pr checks`), then wait for the `merge` run that follows it (`gh run list --workflow merge.yml --limit 1` + `gh run watch <id>`).
        - When `gh pr view <n> --json state` says `MERGED`, run `git pull --ff-only` on the default branch and `D close <ticket> --outcome merged --root .`.
        - When the judge's comment on the pull request says `merge: wait` and an `unproven` reason names a deep run, wait for that deep run (polling its status once a minute in a background command) and the `merge` run that follows it, then read the pull request's state again.
        - Otherwise (including `merge: wait` naming no run, or `merge: owner`) run `D close <ticket> --outcome waits --root .`, with one `--reason` per line of the judge's comment on the pull request (`unproven` is mechanical, so a later drain retries it up to `RETRIES`).

   **Exit 3 from `update`, `close` or `split`:** a landing of that ticket is still running (for example a `land` the shell gave up waiting on), or only its merge is (its line says "a merge"). Leave the ticket: do not close, reconcile or split it. Wait for that landing to end, and go on at step 5 (`D plan`). The landing records the outcome itself; with only a merge running, a `report` or an `update` records it afterwards.

   **Exit 2 from `update`, `close` or `split` with a `drain:` or `merge:` line and no JSON:** the command refused before any work on the ticket. Report the line, leave the ticket as it is, and go on at step 5 (`D plan`). A line that says `cannot be written` means stop the drain instead: report that line to the owner word for word, and do not retry or commit.

   **A close refused with `<ref> merged, and a merge is not unsaid by closing it as <outcome>`:** the close has recorded that merge and removed a work tree its landing left. The ticket has landed: do not close it again, and go on at step 5 (`D plan`).

   **A ticket the plan lists as `built`** was committed by an earlier drain and has no run.
   - When its `why` says it is behind the default branch, start it at step 4.3. Then step 4.4 judges it again and 4.5 writes the new record.
   - Otherwise start it at step 4.6.

   Done when the ticket is closed, quarantined, split, landed as `update` said, or left as step 4.6, exit 3 or a refusal with exit 2 says.

5. **Start what a merge released.** After each ticket is closed or quarantined, run `D plan --root .` again and start every ticket now in `start` as in step 3. Independent sibling tickets continue even when one ticket is quarantined.

   Done when every ticket the new plan starts has its run started.

6. **The report.**
   - When no run is in progress and the plan starts nothing more, run `D report --drain <token> --root .`.
   - Print it to the owner whole, adding the `kept:` line each parked or quarantined ticket printed and noting every quarantined entry in `.ratchet/queue/quarantine.json`.
   - `git worktree list` then lists no queue work tree but one a `left:` or `kept:` line named. That one stays as the script left it.

   Done when the report is printed whole, with the `kept:` and quarantine lines added.

7. **The questions, then the route.**
   - After the report, ask every parked ticket's open questions as `feature.open-question`, all in one message, as [Questions for the owner](../feature/SKILL.md#questions-for-the-owner) says. Present any `design` hold (`designApprovalRequired`) in the same hand-over. An answer written to a ticket releases it.
   - **An answer released a ticket:** say so and run `/ratchet:drain` again from step 1 in the same turn.
   - **Otherwise:** the last lines are the route. Run `python3 -E -s -B -X pycache_prefix=/nonexistent/ratchet-no-bytecode "${CLAUDE_PLUGIN_ROOT}/scripts/route.py" --root .` in one Bash call and print its lines as they are.

   Done when the drain runs again for what was released, or the route's lines are the last lines you print.

### The publish check

Pass `--final` only on the check just before a commit.

- **Exit 0:** nothing moved. Go on.
- **Exit 1:** a role committed, pushed or opened a pull request, or the orchestrator committed before the final check. The check has parked the ticket, set what was uncommitted aside as its `kept:` line says, and holds the ticket until its text changes. Commit nothing and land nothing. Go on at step 5 (`D plan`), and the report names it. When the line is `check: <ref> is merged and is not checked`, the ticket has landed instead: go on at step 5.
- **Exit 2 with a line that says `cannot be written`:** stop the drain. Report that line to the owner word for word. Do not retry, and commit nothing.
- **Any other exit 2:** the note holds no start, which `open` records. Report the line, leave the ticket, and go on at step 5.
- **Exit 3:** either the check found a rebase left unfinished or a state it cannot read, and has closed the ticket as waiting for a later drain to retry; or it refused before checking, since the ticket is held or its branch has no commit of its own and no work tree. Report the line and go on at step 5.
