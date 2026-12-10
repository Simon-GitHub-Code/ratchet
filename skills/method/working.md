# Working on a Ratchet repository

## Start of a session

Read `AGENTS.md`, `docs/process/binding.md` (its `## Architecture` section first, and the record it names), the glossary and the titles in `docs/adr/`. The session hook's last line is the route's next step. `/ratchet:next` prints it again, with the tracker read. Read [route.md](route.md) for the stage that step belongs to.

Done when you can name the project's parts and what each may depend on, its declared paths, its non-negotiables, its runner and the entry point for each tier.

## A change

1. Branch from the default branch.
2. Work the red-green-refactor loop (using `mattpocock-skills:tdd` when `mattpocock-skills` is installed): the test goes red for the right reason, then green, then refactor.
3. Run `check` — or on a forge-backed repository that defines `check-push` (ADR 0113), run `just check-push` locally (covering `tier0` and `conformance`) and let forge CI run sharded `mutation-changed`, `bite`, and `test-stability-changed` in parallel.
4. Hand the change over:
   - **With a forge:** open one pull request with every section of the template filled and the tail of `check` pasted, then watch the forge CI run for `HEAD` to completion (`python3 -E -s -B "${CLAUDE_PLUGIN_ROOT:-${RATCHET_PLUGIN_DIR:-${RATCHET_PLUGIN:-$(cat "$(git rev-parse --git-common-dir 2>/dev/null)/ratchet-plugin" 2>/dev/null || printf %s "$HOME/.gemini/config/plugins/ratchet")}}}/scripts/ratchet_run.py" --no-timing watch-ci` or `gh run list` + `gh run watch`, never `gh pr checks`). If CI goes red, inspect `gh run view <id> --log-failed` and fix + push (then re-watch) or report the external blocker/dispute to the owner.
   - **With no forge:** write the change description at `.scratch/changes/<branch>.md` (the branch's `/` written as `-`) with every section of the template filled and the tail of `check` pasted, then run `just merge <branch>`.

A change is one pull request against the default branch, and a pull request opened on top of another branch is not supported: the gates that measure a change's size and reach compare it with the default branch, so it is measured as everything below it plus itself, and the merge judge counts only a run that tested it against the default branch. Open the next change after the one below has merged.

Leave the merge to the merge judge: the merge job, or with no forge the `merge` entry point, merges a change the judge passes, and the owner merges the rest. Never merge by hand.

Done when the pull request is open and green, or, with no forge, the change description is written and `just merge <branch>` has run.

## A feature

1. The owner creates the ticket and applies the agent-ready label (standalone in the tracker or `.scratch/<feature>/issues/*.md`, or when `mattpocock-skills` is installed via `/mattpocock-skills:wayfinder`, `/mattpocock-skills:grill-with-docs`, `/mattpocock-skills:to-spec`, `/mattpocock-skills:to-tickets`, or `/mattpocock-skills:triage`).
   - The agent-ready label is the owner's agreement.
2. The owner types `/ratchet:conjecture <ticket>`, for the `## Conjecture` that [records.md](records.md) describes.
3. The owner types `/ratchet:feature <ticket>` when they step away, or asks this session to build it with them here when they stay.

Read [route.md](route.md) for the stages around these and [pipeline.md](pipeline.md) for what each role does once the feature runs.

## A decision with lasting consequences

A part of the architecture, a dependency, a representation, a tool, a rule. Write the ADR first, under the next free number, with the options considered and the criterion that would show the decision wrong. A new ADR is yours to write. A change that contradicts an ADR needs a superseding ADR first. Superseding or editing an ADR is the owner's to merge: on a branch the guard lets the edit through, and on the default branch it denies it. Read [records.md](records.md) for the ADR's sections.

## Branches you will meet

- **A gate goes red:** fix the code. Split the unit, write the test, narrow the change.
- **`change-size` warns over the autonomous ceiling (within the hard ceiling):** that is green, not a blocker (ADR 0104). Do not split, trim, or refuse coherent work to stay under `product_lines` / `product_files`; finish the change and let `merge: owner` (`size`) route it to the owner. Only exceeding `product_lines_hard` / `product_files_hard` (or `product_lines` / `product_files` when no `_hard` key is set) or `test_lines` is red. When a change exceeds a hard product ceiling or `test_lines`, split it into thin **vertical tracer-bullet slices** (each runnable and verifiable end-to-end, such as a minimal working path before additional modes or edge cases, rather than horizontal schema-only or store-only layers; ADR 0108) instead of compressing formatting, weakening or deleting tests, or line-golfing product code or tests to squeeze under the cap.
- **You believe the gate is wrong:** write a dispute, report it, and continue with the work the gate leaves open. Read [guards.md](guards.md#disputes) for the format before you write it.
- **An edit or command is denied, or asks for approval you cannot give:** that is the dispute signal. Stop on that gate there. A denied Bash call runs no part of itself, so keep a command the guard may refuse (a forge CLI call, a push, anything near a guard path) in a tool call of its own. An unrelated write chained with it is lost with it.
- **The change brings the first of a kind of code** (the first route, outbound call, setting read, listener or migration), in one file or several: it is not red for it. Say in the pull request which rows it made owed, and whether it reopened the architecture.
- **A gate is red because the change adds another instance while a row is still owed:** bind the row first, in a change of its own, or take the instance out of this change. Never bind the row `none` to get past it.
- **You see a sign of a life event** (a deploy file, a migrations directory, a ticket about users): tell the owner. Declaring it is theirs.
- **The change adds behaviour a user could meet:** before the project is `deployed`, follow the ticket's `Flag:` line (where `/ratchet:conjecture` asked the owner whether it stays hidden behind a switch or appears as soon as it is finished); when it names a switch, or once the project is `deployed`, declare its flag in `flags.toml` with `default = false` and a `remove-by` date, read it through the flag seam, and test the behaviour with the flag off. A fix, a refactoring or the owner's choice to have it appear before deployment ships with no flag and says so.
- **The change adds or alters code of the `entry-point` kind** (a route, a job, a command) **once `telemetry emitted` is bound:** register it through the telemetry seam, and write the test that reads its span from the in-memory exporter.
- **The owner reports an incident:** write the incident record with them, and the fault in `quality/bites.toml` that reproduces it. Read [records.md](records.md#incident-record-docsincidentsnnnn-slugmd) for the record's sections.
- **A mutant survives:** if the spec, the ticket or a caller needs what it changed, kill it with a test; if nothing does, delete that code; if it is equivalent, register it with a reason of twenty characters or more.
- **A measured value is above its threshold:** run `ratchet`, and commit the result with the change that earned it.
- **The loop is over its budget:** narrow the gate the red names to what the change reaches, or move it to tier 2 where the red offers that; never raise the budget, which is the owner's, and when the red says the loop was over before this change, report it as a blocker.
- **The change touches a user interface:** load `impeccable:impeccable` yourself when `impeccable` is installed (use its `shape` before building the surface and `polish` before opening the pull request); otherwise design and review the surface directly against `DESIGN.md`. `DESIGN.md` is the standard the review judges it against.
- **You need a word the glossary lacks:** read the glossary for the concept under another name first. Then add the entry with its *Avoid* list (through `domain-modeling` when `mattpocock-skills` is installed, or directly per [records.md](records.md)) before using it in code. The guard lets an added term and an added *Avoid* item through. If it denies the edit, your edit changed or removed something that was there: make it on a branch, and its merge is the owner's. Read [records.md](records.md) for the glossary's shape when you add the entry.
- **You need a dependency:** that is a design decision. Say why in the pull request body, or in an ADR when it shapes the architecture.
- **A tool reports a finding you think is wrong:** it is a criticism. Answer it in writing (a dispute, an ADR, a register entry with a reason) or fix the code.
- **A bug:** follow a diagnosis loop (`mattpocock-skills:diagnosing-bugs` when `mattpocock-skills` is installed). The method asks that the diagnosis name an alternative explanation before the fix and that the fix ship with the test that was red.
