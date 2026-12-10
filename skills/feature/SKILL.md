---
name: feature
description: Build a single agent-ready ticket end-to-end with the Ratchet pipeline (including --resume), guarded by preflight checks and ending in a clean hand-over. For draining multiple queued tickets autonomously, use /ratchet:drain.
disable-model-invocation: true
---

# Build a feature ticket

Load the `ratchet:method` skill first. [pipeline.md](../method/pipeline.md) says what the roles do, and [records.md](../method/records.md) what the ticket carries.

- **One ticket**, `/ratchet:feature <ticket>`: a number on the tracker (`4` or `#4`) or the path of a local ticket file (`.scratch/<slug>/issues/02-<slug>.md`). Pass `--resume` to resume an interrupted run from `.ratchet/runs/<ticket>.json`. Follow [One ticket](#one-ticket). (To pair on a single ticket instead of spawning the unattended pipeline, use `pstack:poteto-mode` in a repository carrying `.agents/playbooks/ratchet.md`.)
- **Multiple queued tickets**, `/ratchet:drain` (or `/ratchet:feature` / `/ratchet:feature all` with no ticket): drain every agent-ready ticket autonomously in parallel work trees using [drain](../drain/SKILL.md).

## Shared rules

- **The input.** A ticket the owner's `/mattpocock-skills:to-spec`, `to-tickets` or `triage` wrote, with the method's `## Intent & Invariants` (or legacy `## Conjecture`) and `## Operability` sections. It carries the agent-ready label the owner applies (`ready-for-agent` in mattpocock-skills, spelled as `docs/agents/triage-labels.md` maps it). The label is the owner's agreement: nothing here infers it or applies it.
- **Competing-hypotheses loop-breaker.** When the same gate fails twice on a branch (check with `python3 -E -s -B -X pycache_prefix=/nonexistent/ratchet-no-bytecode "${CLAUDE_PLUGIN_ROOT}/scripts/adr_tripwires.py" --check-loop-breaker --root .`), stop patching and write at least two explicit competing hypotheses plus one discriminating check that separates them before attempting a third patch.
- **The Workflow call.** Call the Workflow tool by the workflow's name, `ratchet:pipeline`, in every Workflow call on this page. A harness that lists no plugin workflow by name takes `scriptPath: "${CLAUDE_PLUGIN_ROOT}/workflows/pipeline.js"` instead (or `ScriptPath: "${CLAUDE_PLUGIN_ROOT}/workflows/pipeline.py"` with `Args` on a harness whose workflow tool runs Python scripts, which delegates to the same `workflows/pipeline.js` definition), once you have read that file: a fresh install refuses a script path the session has not read.
- **The turn.** Stay in the turn until every workflow you start has returned. In a headless session (`claude -p`) the session ends with your turn and takes a running workflow with it.
- **Companion hooks & worker preambles.** Optional user-level `~/.ratchet/config.toml` (overridable via `RATCHET_USER_CONFIG`) supports `worker_preamble_files` (each existing file prepended on line 1 of every spawned pipeline subagent as `Read <path> before anything else.`), optional inline `worker_preamble_lines`, and `[companions.roles]` mapping pipeline stages (`spec`, `holdout`, `write`, `critic`, `review`, `fix`, `ui`) or legacy role names to installed skill identifiers. Optional repository-level `ratchet.toml` `[companions]` declares advisory stage skills, preambles, and playbooks. User config overrides and extends repo config, missing files and uninstalled advisory skills skip gracefully, subagents keep full harness inheritance, and standalone runs require zero external plugins.

## One ticket

1. **Preflight, before any agent exists.**
   - Run, in one Bash call: `python3 -E -s -B -X pycache_prefix=/nonexistent/ratchet-no-bytecode "${CLAUDE_PLUGIN_ROOT}/scripts/feature_preflight.py" "<ticket>" --root .`.
   - It prints JSON (`ok`, `failures`, `number`, `title`, `slug`, `branch`, `base`, `label`, `critic`, `critic_reason`, `parent`, `deployed`, `flag`, `named_gates`) and exits 1 when red.
   - **Red on `size` alone** (the ticket's own `## Size` passes a product ceiling): split it as [Too large](#too-large-the-agent-splits-it) says, then build the first part that is free.
   - **A `hooks` failure whose `produce` does not start `the owner:`** is yours to repair. Run the command it names in one Bash call, then the preflight again.
   - **A `hooks` failure whose `produce` starts `the owner:`** is a change of git config, which the guard refuses from an agent. Report it with the rest below; do not run it.
   - **Still red after your own repair,** on anything but `size` alone, an owner's `hooks` failure included: report `verdict: blocked` and, for each failure, its `check`, `detail` and `produce` (the skill or act that supplies the missing piece). Spawn nothing, create nothing, label nothing. Stop.

   Done when the preflight is green, or you have reported every failure and stopped.

2. **The branch.**
   - When `git rev-parse --verify --quiet <branch>` finds the branch, `git switch <branch>`. Otherwise `git switch -c <branch> <base>`.
   - Run the preflight again with `--branch <branch>`, its report written to a file made with `mktemp`, outside the work tree. It must stay green.
   - **Red with `--branch`:** report `verdict: blocked` and, for each failure, its `check`, `detail` and `produce`. Spawn nothing. Stop.

   Done when you are on the branch and the preflight with `--branch` is green, or you have reported every failure and stopped.

3. **The pipeline.** Call the Workflow tool:

   ```
   name: "ratchet:pipeline"
   args: { "ref": "<ticket>", "branch": "<branch>", "base": "<base>", "preflight": "${CLAUDE_PLUGIN_ROOT}/scripts/feature_preflight.py", "holdout": true, "namedGates": <the preflight's named_gates> }
   ```

   The run is the one [pipeline.md](../method/pipeline.md) describes. Before `implement` runs, the always-on Blind Spec-Test Author stage (`holdout`) receives only the ticket, `GLOSSARY.md`, `docs/adr/`, and declared public interfaces (zero implementation code or drafts), writes black-box tests into `tests/acceptance/` or `tests/spec/`, proves them red, locks them via `scripts/holdout.py lock` (enforced by `[ratchet:holdout-lock]`), and verifies SHA-256 holdout integrity after `implement` finishes. For interactive sessions outside `/ratchet:feature`, use [`/ratchet:holdout`](../holdout/SKILL.md). The critic runs whenever `- Life events:` declares `depended-on` or `- Stakes:` declares `high-consequence`, and both `critic` and `review` apply the 5-class [Cross-Boundary Interaction Rubric](../method/pipeline.md#cross-boundary-interaction-rubric) (combined fault modes in one payload, temporal/bitemporal monotonicity and omitted predicates, multi-transaction atomicity, object-level/sub-tenant scope on writes and nested references, and live execution of every touched acceptance/qualification spec; ADR 0121).

   **The publish check, each time the run returns or errors,** before anything is committed and before a resume: write the run's result, as JSON, to `<the report file of step 2>.result.json`, then run `python3 -E -s -B -X pycache_prefix=/nonexistent/ratchet-no-bytecode "${CLAUDE_PLUGIN_ROOT}/scripts/publish_check.py" <the report file of step 2> --root .` in one Bash call. A run that errored has no result: write none and add `--before-resume`.
   - **Exit 0:** nothing moved. Go on.
   - **Exit 1:** a role committed, pushed or opened a pull request, or you committed before this check, or a finding the run treated as owed quotes what its record does not hold. Run `git stash push -u -m "<branch>: blocked run"`, then `git switch <base>`. Tell the owner what the check printed, and stop. Never commit on that branch.
   - **Exit 2 or 3:** the start, the result or the present state cannot be read, and none of them is a pass. Report what it printed and stop.

   **Checkpoints and `--resume`.** Each completed stage is persisted atomically in `.ratchet/runs/<ticket>.json`. When a run is interrupted (crash, timeout, or paused waiting for owner answers), pass `"resume": true` in `args` to resume from the last completed stage without repeating completed work.

   **The run errors instead of returning** (an agent died): resume it once (with `"resume": true`). If it errors again, tell the owner which stage died and stop.

   **The run's time, when it returns and before step 4 clears the work:** run `python3 -E -s -B -X pycache_prefix=/nonexistent/ratchet-no-bytecode "${CLAUDE_PLUGIN_ROOT}/scripts/run_time.py" end --root .`, then the same command with `line` in place of `end`. State the line it prints with the result.

   Done when the workflow has returned a result and the publish check is green, or you have stopped as the check or a second error says.

4. **A result that is not approved.** A `verdict` other than `approve`, an open `unresolvedBlockingFindings` or a red `checkOutput` tail commits nothing. An approved result goes to step 5.
   - Clear what the agents left with `git stash push -u -m "<branch>: <verdict> run"`, then `git switch <base>`.
   - Name the stash in the hand-over.

   Then, for each of these the result holds:
   - **`designApprovalRequired`:** print the result's concise `programDesign` card (`fileTreeDiff`, `callStackDiff`, `keySignatures`, and which risk triggers fired; ADR 0109) directly in the terminal and ask `architecture.program-design` as [Questions for the owner](#questions-for-the-owner) says. When the owner confirms the layout, record `- Design approved: <summary>` under `## Answers` on the ticket and rerun the pipeline with `"designApproved": true` in `args`. When the owner requests shape changes, record their steering under `## Answers` and rerun from step 1.
   - **`openQuestions`:** ask each as `feature.open-question`, as [Questions for the owner](#questions-for-the-owner) says. When every one is answered and there is no guard edit, build the ticket again from step 1 in the same turn.
   - **`guardEdits`:** declaring `guardEdits` in Spec no longer aborts before Implement. The pipeline builds the branch, runs verification and independent review, and routes the green PR to `merge: owner` (`mergeRoute: "owner"` in the result and `verdictRecord`; zero-touch `merge: agent` is forbidden). If a run still stopped on `openQuestions` alongside `guardEdits`, list both for the owner.
   - **`tooLarge`:** split it yourself and go on, as [Too large](#too-large-the-agent-splits-it) says. Splitting by size is no product decision, so the owner is asked nothing and is told afterwards, in the hand-over.
   - **A dispute:** relay it to the owner.
   - **`unresolvedBlockingFindings`, and `reviewIssues` when a review ran:** list each blocker or major in the hand-over with the record it breaks and the sentence it quotes. A result with `stop` `carried` ran no review, so its findings are in `unresolvedBlockingFindings` alone; its `openQuestions` hold each critic finding no role classified, with the critic's view as the first option.
   - **`ticketFindings`:** the build lost a promise of the ticket, or left a case of an input undecided, that the plan had kept. The owner has nothing to decide and the ticket nothing to change. Build the ticket again once, from step 1 in the same turn, with `"ticketFindings": <the result's ticketFindings>` added to the pipeline's args, so the spec role writes the next spec with them in hand. If that run is refused for the same reason, report the findings to the owner.
   - **A `triggers:` red line in `checkOutput`:** the ticket adds another instance of a kind whose safeguard is owed, or whose architecture review is owed (`triggers: architecture review owed:`). Tell the owner to type `/ratchet:safeguard`, or `/ratchet:architecture` for a review, then build the ticket again. Nothing in the ticket needs to change.

   Done when the stash is made, you are on `<base>`, and every field above that the result holds has had its case done.

5. **Commit an approved change,** in the order [The records of an approved change](#the-records-of-an-approved-change) gives, with this result's records.

   Done when the verdict record is the branch's last commit and holds nothing else.

6. **Publish.**
   - **With a forge:** push, and open the pull request as [The pull request](#the-pull-request) says.
   - **With no forge:** `just merge <branch>` judges the branch, runs `check` on the merge result and merges it, or prints why the merge is the owner's. On `merge: wait`, run `just merge --deep` in the background, wait on its exit, then run the merge once more.

   Done when the pull request is open with every section filled, or `just merge` has printed its lines.

7. **Hand over.**
   - List the result's `assumptions` under **Assumed**, one plain line each with what changing it later costs and what the owner can say to change it, as the method's rule on asking describes.
   - Say what the merge judge says (`just merge-ready`: `merge: agent`, `merge: wait` with its reasons, or `merge: owner` with its reasons). The judge decides the merge: never merge by hand.
   - When the merge is the owner's, name the passes the change warrants before they merge, from [route.md](../method/route.md) stage 8.
   - When the change built a surface and the repository has `PRODUCT.md` but no `DESIGN.md`, say that an agent runs `impeccable document` on a branch once this merges, and that the owner merges that change, since `DESIGN.md` is a guard path.
   - The last lines are the route: run `python3 -E -s -B -X pycache_prefix=/nonexistent/ratchet-no-bytecode "${CLAUDE_PLUGIN_ROOT}/scripts/route.py" --root .` in one Bash call and print its lines.

   Done when the hand-over holds each line above that applies and ends with the route's lines.

## Draining multiple tickets

Multi-ticket autonomous draining lives in [`/ratchet:drain`](../drain/SKILL.md). Follow it whenever the owner invokes `/ratchet:drain`, `/ratchet:feature` with no ticket, or `/ratchet:feature all`.

## The records of an approved change

Both modes make these commits in this order ([pipeline.md](../method/pipeline.md), the orchestrator).

1. The change and the raised `quality/` files:
   - **One ticket:** run `ratchet` when it is bound, then commit everything the work tree holds (`git add -A`: the roles' `filesChanged` can miss the spec and a record they added) with the raised `quality/` files, the message naming the slug.
   - **The drain:** run `ratchet` when it is bound, and commit the raised `quality/` files.
2. Write the ADR the result suggests under the next free number.
3. **With no forge:** write the change description at `.scratch/changes/<branch>.md` (the branch's `/` written as `-`) and set the local ticket's `Status:` line to `resolved` in the same commit.
4. Run `python3 -E -s -B -X pycache_prefix=/nonexistent/ratchet-no-bytecode "${CLAUDE_PLUGIN_ROOT}/scripts/documents.py" expire --root .` and commit what it deletes, in a commit of its own.
5. Last and alone, the verdict record: the result's `verdictRecord` on stdin of `just merge-ready record`, its file committed.

## The pull request

With a forge, open the pull request with every section of the template filled (follow `mattpocock-skills:pr` for the description shape: summary, motivation, verification, and risks).

- **Intent & Invariants:** each of the result's `assumptions` with its falsification check.
- **Guard paths:** each of its `dependencies` with its reason, beside the versions in `dependencyNotes`.
- **Decisions:** every addition in `recordNotes`. Name a new term by its name only: a glossary's _Avoid_ words quoted there fail the prose gate.
- **Evidence (UI changes):** when `touchesUI` is true, include the visually inspected surfaces, defects fixed, and any preview reference from `visualVerification` (plus run the binding's optional `ui-preview` convenience when configured; ADR 0105, ADR 0109).
- **Evidence (scale or latency criteria):** when a ticket carries a production-volume, scale, or wall-clock latency/throughput criterion, record the release-mode off-CI command from `## Off-CI suites` (`just bench`, `just scale`, `just perf`, or `just load`) and its `pstack:benchmark-checklist`-verified measurement here rather than placing scale fixtures or wall-clock SLA assertions inside Tier 1/Tier 2 CI suites (ADR 0123).

When the critic did not run, the pull request says so and why, from the result's `critic`, in both modes.

## Too large: the agent splits it

A ticket that passes the hard product ceilings (`product_lines_hard` / `product_files_hard` when declared, otherwise `product_lines` / `product_files`) or the `test_lines` ceiling (including critic test headroom — the preflight's `size` failure, the spec stage's estimate, or the measured stop) is split by size by you, never by the owner and never with a question. Do not split a coherent ticket that sits between the autonomous ceiling and the hard ceiling: it finishes and routes to `merge: owner` (`size`, ADR 0104). Never compress formatting, weaken or delete tests, or line-golf product code or tests to squeeze an oversized change under a hard product or `test_lines` ceiling; return the measured size and split it into clean slices instead. The parts are tickets in the project's tracker, so they are built like any other.

1. **The plan.** Write a JSON file made with `mktemp`: `{"parts": [{"title": "...", "summary": "...", "promises": ["..."]}]}`.
   - **`tooLarge.proposedSplit` is there:** start from it. Take each part's `title` and `promises`, and its `summary` from its `criteria`.
   - **None is there:** divide the ticket yourself into thin **vertical tracer-bullet slices** (each runnable and usable end-to-end, never horizontal schema-only or store-only layers; ADR 0108) that fit both ceilings.
   - A part's `promises` are the ticket's own `- [ ]` lines, copied verbatim without the checkbox. Every such line of the ticket goes in exactly one part: add none, drop none, reword none.
   - A part waits on the one before, unless a part gives `after` as a list of part indexes.

   Done when every `- [ ]` line of the ticket is in exactly one part, word for word.

2. **Check the plan.** In the repository's own checkout, run `python3 -E -s -B -X pycache_prefix=/nonexistent/ratchet-no-bytecode "${CLAUDE_PLUGIN_ROOT}/scripts/split.py" check <ticket> --plan <file> --root .`. It judges the plan as `split` will and files nothing.
   - **Exit 0:** go to step 3.
   - **Exit 1 or 2:** it prints `split: refused: <line>` for each line it refuses, or `split: the plan does not read: <why>`. Fix the plan once and check it again.
   - **Refused a second time:** do not run the plan. Park the ticket as too large, which is the owner's. Write the pipeline's result to a file made with `mktemp`, or `{"tooLarge": true}` when the preflight's `size` failure sent you here, and run `python3 -E -s -B -X pycache_prefix=/nonexistent/ratchet-no-bytecode "${CLAUDE_PLUGIN_ROOT}/scripts/drain.py" close <ticket> --outcome parked --result <file> --root .` with one `--reason "too large, and the split was refused: <line>"` per line the second check refused.
   - **The refusal says the ticket is itself a part:** a part is not split again, and the check refuses every plan for it. Park it as too large at once, as the bullet above says, with that line as the reason. The report names it, which is the owner's.

   Done when the check has passed the plan, or the ticket is parked as too large: after a second refusal, or at once for a part.

3. **File it.** In the repository's own checkout, on the default branch, run `python3 -E -s -B -X pycache_prefix=/nonexistent/ratchet-no-bytecode "${CLAUDE_PLUGIN_ROOT}/scripts/drain.py" split <ticket> --plan <file> --root .`, only with a plan the check passed. With local tickets and no forge it also lands the parts on the default branch, as records alone. Relay to the owner in the hand-over each `split:` line it prints that a part does not carry its ticket's answers and `Parent:` line.
   - **Exit 0 with a `next:` line:** local tickets and a forge. Do what it says: commit the parts it names on a branch of their own, push it, open the pull request, and switch back to the default branch.
   - **Exit 1:** it refused the plan and has already parked the ticket as too large: it prints `closed: <ref>: parked`, and the report gives the reason. The ticket is the owner's. Do not run it again.
   - **Exit 2:** the checkout is in the middle of a merge or a rebase, or its index holds a conflict, and nothing was filed. Relay its `split:` line to the owner in the hand-over.
   - **Exit 4:** the parts are filed and the ticket is closed as split, and they did not land: its `not landed:` line says why, where the parts are, and the command that tries again. Relay that line to the owner in the hand-over, with each `records:` line before it: a file the owner staged that a commit hook or another process deleted, changed or put back, or a stash the hooks moved, is named there, with the object that holds the bytes the file had. Do not put those files back yourself. Once the cause is gone, that command lands each part once.

   Done when the parts are printed and on the default branch or in a pull request, or `split` has parked the ticket as too large, or exit 4's lines are in the hand-over.

4. **Go on.** The hand-over says the ticket was split, into what, and why.

   Done when you hold the split's parts and its reason for the hand-over.

## Questions for the owner

A question reaches the owner only when it is a product question: its answer shapes the product (`direction`) or cannot be taken back (`irreversible`). Never ask the owner to confirm what you would do anyway, and never ask whether to go on.

1. **Ask** `feature.open-question`: "<the question the build stopped on, in the words of someone using the product>" All of them in one message, each as the spec role wrote it, so the owner can accept them all at once. The recommended option is first and its label ends with `(recommended)`; the description gives the reason.
   - When `designApprovalRequired` stopped the run, **Ask** `architecture.program-design`: "Before writing code for this cross-cutting change, does this layout of files, calls, and public functions match what you want?" beside the printed `programDesign` card.
2. **Write each answer on the ticket** under `## Answers`, the question and the answer in one line each.
   - **A local ticket:** write them at the end of the file and land it from the default branch. With no forge, `just merge --records` (the `merge` entry point) commits it on a branch of its own. With a forge it goes on a branch of its own and through a pull request. Never commit on the default branch itself.
     - **A ticket that already carries the agent-ready label, or the spec such a ticket inherits from,** changes only by the owner's merge, with a forge or without (only a ticket's link paths may change alone). With no forge, the run prints `merge: owner` and the owner's command: relay both as they are. With a forge, the merge job leaves the pull request to the owner and comments why: relay that comment as it is.
   - **A tracker ticket:** `gh issue edit <n> --body-file <file>` with the full body, no label flag.
3. **Record how the owner answered,** one Bash call per answer: `python3 -E -s -B -X pycache_prefix=/nonexistent/ratchet-no-bytecode "${CLAUDE_PLUGIN_ROOT}/scripts/questions.py" record --skill feature --key "feature.<slug>.<n>" --kind <direction|irreversible> --recommended <yes|no> --root .`, where `<n>` is the question's place in the result.

   Done when every answer is on its ticket and has its line in the log.
