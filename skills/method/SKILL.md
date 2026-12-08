---
name: method
description: The Ratchet method says what must be true before a merge. Load when AGENTS.md names it, a gate goes red, an edit or command is denied, a threshold, guard path or dispute is in play, a binding or tier is being written, or a feature ticket is agent-ready.
---

# The Ratchet method

Every change is a **conjecture** that **stands** only while no **criticism** of it is **open**. The **gates** are criticism made deterministic: they run in **tiers**, they only **ratchet** tighter, and every exception to them is a written **record**.

## Standalone and optional composition

Ratchet runs **standalone** with zero required dependencies: its guards, tiered deterministic gates, records, route, and four-role feature pipeline all work on their own. When any subset of the optional companion plugins below is installed, Ratchet detects it automatically via `scripts/companions.py` and composes with it without tight coupling:

- `mattpocock-skills` *(optional)*: how the work is done. `tdd`, `prototype`, `codebase-design`, `/mattpocock-skills:improve-codebase-architecture`, `domain-modeling`, `code-review`, `diagnosing-bugs`, `grilling`, `pr`, `research`.
- `pstack` *(optional)*: in what style and with which levers. `poteto-mode`, `architect`, `blast-radius`, `interrogate`, `arena`, `benchmark-checklist`, `correct`, `principle-attack-the-premise`, the formal verification skills.
- `impeccable` *(optional)*: how anything a person sees is designed. Every user interface goes through it when installed.
- This method (`ratchet`, standalone core): what must be true before a merge, and which command or installed companion skill comes next at each stage (the **route**).

### Precedence and composition

- **Zero tight coupling.** Installing 0, 1, 2, or all 3 optional companions works cleanly. When a companion is absent, Ratchet falls back to self-contained instructions with zero softened gates or broken commands.
- **Ratchet wins on merge safety.** Whenever an installed companion skill's default conflicts with Ratchet's guards, binding (`docs/process/binding.md`), or merge judge (for example rebasing onto `main`, force-pushing, merging behind the judge, deleting prose comments in a repo that forbids or requires specific comment rules, or editing guard paths on the default branch), Ratchet's rule wins.
- **Paired builds with `pstack` use `.agents/playbooks/ratchet.md`.** Repositories using `pstack` ship `.agents/playbooks/ratchet.md` (a native `pstack` `extends:` playbook, verified by `scripts/companions.py --check --root .`) so `pstack:poteto-mode` runs as the paired Ratchet build lane with zero conflict against the guards or merge judge.
- **`tdd` tie-breaker.** When both `mattpocock-skills` and `pstack` are installed, always use `mattpocock-skills:tdd` (vertical-slice red-green-refactor), never pstack's `tdd` skill.

## Words

Use these words in code, tests, records and prose.

### Gates

- **gate**: one deterministic check answering one question the method asks. It is *red* or *green*, nothing in between.
- **red**, **green**: a test or gate's observable state. A test that was never red proves nothing.
- **bite**: a gate shown to go red on a planted fault, and on an empty collection when it judges one. `quality/bites.toml` holds the faults. A gate nobody has seen fail is a gate nobody can trust.
- **tier**: when a gate runs. Tier 0 on every commit, tier 1 on every pull request, tier 2 on the default branch and nightly.
- **entry point**: one named command per tier and per method gate, in whatever runner the binding names.
- **binding**: `docs/process/binding.md`, the repository's table mapping each question to the tool that answers it, or to `none` with a reason. It names the runner and the forge too. It also declares the repository's **application types** (`service`, `web-ui`, `app`, `cli`, `job`, `library`), which decide the questions that apply and never the tool.
- **ratchet**: a recorded threshold that only rises. The `ratchet` entry point raises it to the measured value.
- **ceiling**: a recorded wall-clock limit per tier or gate, in seconds, that only falls. The `budget` entry point measures against it.
- **absolute path**: code held at 100% coverage with no exclusion reaching it: the gate tools, and whatever the binding declares pure.

### Triggers and what is owed

- **trigger**: when a question starts to be asked of a repository. `always` is the floor, `code:<kind>` is the first instance of a kind of code, and `life:<event>` is a life event the owner declares. A row whose trigger has not fired is bound `later: <trigger>`. Read [tiers.md](tiers.md#triggers) for each question's trigger and which triggers reopen the architecture.
- **the floor**: the questions asked from the first commit. They need no setup and run in seconds: format, lint, strict types, secrets, commit subjects, the guards, the method's own gates and the tests that exist.
- **instance**: one occurrence of a kind of code: a route, command, job handler or screen a user or caller reaches (the `entry-point` kind), an outbound call, a listener, a configuration read, a stored format, a user interface. The binding's `## Triggers` table says what marks one in this stack.
- **life event**: something that happens to the project, not to its code: `deployed` (others can reach it), `irreplaceable-data` (it holds data the owner could not recreate), `depended-on` (people outside rely on it). The owner declares it on the binding's `- Life events:` line.
- **owed**: a row whose trigger has fired and which is still bound `later:`. Until its trigger fires, a `later:` row is not owed.
  - **The first one is free**: the change that brings a kind is never red for it, however many files it touches.
  - A later change that adds another instance while a row is still owed is red.
  - A declared life event makes its rows owed too. The event itself is never red.
  - An **architecture review** is owed the same way when a kind that changes the project's shape first arrives, or a life event is declared, until a decision record names that trigger (`/ratchet:architecture`).

### Guards and merging

- **owner**: the human. Decides disputes, changes gates by hand, and merges every change the merge judge does not pass.
- **guard path**: a file that defines, runs or records a gate, listed in `guards/manifest.toml`.
  - An agent changes one on a branch, and the merge judge sends the change to the owner.
  - The hook denies each change it reads to one that would land on the default branch. That denial is about where the commit lands: the way out is a branch.
  - Edit-time control stays for exactly the files whose effect comes before the merge. On every branch, two kinds get a verdict at edit time:
    - a file that acts at once, a CI workflow or an agent-instruction file, guard path or not: the hook asks the owner before each write it reads;
    - a locked file: the hook denies each change it reads.
  - The hook checks ordinary writes. It is not a boundary against an agent that sets out to get round it.
- **merge judge**: the shipped script that decides who merges a change.
  - It passes one whose gates are green, whose review approves with no finding open, and that changes no guard path.
  - In any change, changing a labelled ticket (save a build closing its own ticket to `resolved`, or rewriting link paths to the same files in records alone) or what it reads, or changing whether a blocker a labelled ticket waits on is open, sends the merge to the owner.
  - Records alone (a spec, a ticket, a change description, a glossary term, each in the shape a skill writes it) need no review unless they do one of these:
    - give a ticket the agent-ready label;
    - change a labelled ticket (other than the paths of its links, to the same files) or what it reads;
    - close a ticket;
    - bring an ADR, which the owner agrees to.
  - The adoption is judged by the gates it brings.
  - Before `deployed`, in a project asked about flags, the flag registry's doors hold from the first commit, a ticket whose `Flag:` line is a yes requires that key off in `flags.toml` with a `remove-by` date, and new surface with no flag goes to the owner unless the change's own ticket carries the owner's no and no open labelled ticket reads a yes. Once the project is `deployed`, a change through a one-way door or adding surface without a flag goes to the owner. Once it holds `irreplaceable-data`, a one-way door goes to the owner.
  - Read [guards.md](guards.md) for how the judge decides each case.
- **one-way door**: a change that cannot be taken back once it ships: a migration, stored data rewritten, a contract line removed, a flag turned on for everyone. The manifest lists the paths. Before others can reach the project or it holds data the owner could not recreate, nothing is lost by walking back through one.
- **dispute**: the record an agent writes when it believes a gate, not the code, is wrong. The owner decides.
- **record**: the design brief, the glossary, an ADR, a feature brief, a dispute, an incident record, and for a user interface `PRODUCT.md` and `DESIGN.md`. Records are the standards a review judges against.
- **route**: which skill comes next at each stage. Most skills of the four plugins are the owner's keystrokes, which the harness refuses to an agent, so the route names the one to type and `/ratchet:next` prints it. Read [route.md](route.md) for the stages, or when a skill is refused to you.

### The merge rule

- **conjecture**, **alternative**, **refuter**, **criticism**, **open**, **stands**: the merge rule's six words. Read [epistemology.md](epistemology.md) for where each is written down.

## The contract

The method fixes the contract. A repository's `AGENTS.md` holds only what the method leaves to the project: its purpose, its declared paths, its non-negotiables. A project may add rules and tighten limits. Loosening one is a method change and needs a superseding ADR in the project.

Every repository on the method keeps all eleven. The conformance gate checks the artefacts; the owner reads for the rest.

1. **One set of entry points.** The binding's table is the only list of gates: one row per question, the application types deciding which rows apply, each row's trigger deciding when it is asked, and the repository choosing each tool once the row is owed. CI runs the same entry points. A gate once asked is red with nothing to run. Every gate the repository bound to a tool carries a fault in `quality/bites.toml` that shows it red. Read [tiers.md](tiers.md#application-types) for the rows each application type applies.
2. **Three tiers, two aggregates.** `check` is tier 0 plus tier 1 and runs before every pull request; on forge-backed repositories that define `check-push` (ADR 0113), run `just check-push` locally before pushing and let forge CI run the sharded heavy Tier 1 gates (`mutation-changed`, `bite`, `test-stability-changed`) in parallel. `check-deep` adds tier 2 and runs on the default branch and nightly. A red tier 2 there is the next piece of work.
   - A question that applies and has no tool in the stack is bound to `none` with a reason and an ADR. The row is green, and a standing criticism of the binding.
   - A question the application types leave out is bound `none: not a <type>`, and one whose trigger has not fired is bound `later: <trigger>`. Both rows stay.

   Read [tiers.md](tiers.md) before you choose a tier for a question.
3. **The ratchet.** Thresholds live in `quality/thresholds.toml` and only rise. Absolute paths need 100%. Counts that could be gamed (suppressions, test counts) are computed from both trees on every run, never stored. Each gate config the `tool-config` group of the guard manifest lists is snapshotted, so loosening it shows as a reviewed diff, and a config the group does not list is neither guarded nor recorded. Mutation testing gates on zero unexplained survivors: kill the mutant, or register it with a reason tied to the function's hash. Read [ratchet.md](ratchet.md) before you change a threshold, a listed config or the mutant register.
4. **Guards.** Guard paths are enforced by the harness, which the model cannot override, and surfaced in the diff for whatever slips past. A denial is the dispute signal. Read [guards.md](guards.md) for the manifest, the hook and the diff check.
5. **Disputes.** When a gate blocks and you believe the gate is wrong, stop on that gate and write `docs/disputes/NNNN-<slug>.md`. The owner upholds or rejects it. An upheld dispute that relaxes a rule also needs an ADR. Read [guards.md](guards.md#disputes) for the format before you write one.
6. **Records.** Each repository keeps:
   - a dated design brief with a first slice and an explicit out-list;
   - a glossary whose *Avoid* lists are banned identifiers;
   - one ADR per lasting decision, each with its refutation criterion, superseded in writing;
   - a feature brief per feature;
   - an incident record per incident, naming the bite that now catches it.

   Every machine-enforced rule cites the ADR that justifies it. Formats come from `domain-modeling`; the method adds its sections. Read [records.md](records.md) before you write a record.
7. **The pipeline.** A feature is built by roles with fixed sight lines, each working with the skill the role names. The orchestrator reads only the ticket, the structured result and the spec, and opens the pull request when the gates are green. Read [pipeline.md](pipeline.md) when you work in a role.
8. **Verifiable shape.** Logic sits where every verifier reaches it. The architecture is chosen with the owner at adoption from whole options, and recorded in a decision record with its alternatives, reversal cost and refuter. Its parts are declared in the binding and checked by a tool and a fitness test. Read [architecture.md](architecture.md) before an architecture choice. Limits are hard: split the unit. A red test stays red. Suppressions and policy constants cite their rule and their ADR. Read [code.md](code.md) before you shape code the gates judge.
9. **Speed.** Fast local runs and fast CI are asked from the first commit, by concept:
   - the suite on every core;
   - one pipeline that runs the same locally and in CI;
   - the long gates sharded over a count the binding holds (1 on day one);
   - everything cached;
   - only what the change can affect run.

   The binding's Speed section says how this stack meets each. Each tier has a ceiling in seconds that only falls, measured by the `budget` entry point and set at adoption from the first run. A tier over its ceiling on the default branch is the next piece of work. Read [tiers.md](tiers.md#speed) when a tier is slow.
10. **The merge rule.** A change is merged when no criticism of it is open. A test is a refuter made executable, a gate is a refuter made deterministic, a review finding is a criticism, a dispute is a counter. A criticism is answered by revision or by a counter, in writing. Before you write a counter, read [epistemology.md](epistemology.md) for where it goes.
11. **Operable by the time it matters.** A safeguard arrives with the first thing it guards, and the first one is free. The floor holds from the first commit.
    - A question about a kind of code is asked once the first instance of that kind exists: a span and a load smoke with the first code of the `entry-point` kind, a timeout and a failing-dependency test with the first outbound call, a refusal of bad configuration with the first setting read, a graceful shutdown with the first listener.
    - A question about the project's life is asked once the owner declares the event: the scans and a check that production answers once it is `deployed`, a restore drill once it holds `irreplaceable-data`, load and performance budgets once it is `depended-on`.

    The change that brings a kind is never red for it, however many files it touches. A later one that adds another while a safeguard is owed is red. Each safeguard is split across the tiers so the pull request pays only for the cheap part. Three gates ship with the method for any service, whatever it is written in: it boots and answers, it holds under a load smoke, and its telemetry arrives. The binding names the seams and what marks an instance. Read [tiers.md](tiers.md#triggers) when a trigger fires.

## The stance

Work as a critical rationalist. Every claim about the software, yours included, is a conjecture held because it has survived the criticism aimed at it, never because it was justified. A test is a refuter made executable and a gate is a refuter made deterministic. Green means unrefuted so far, never verified, and you say so.

- Before you claim anything, write the refuter: the observation that would show the claim wrong. Then look. "Holds unless X; I checked X by Y" replaces "I'm fairly confident".
- Before you fix anything, name the alternative explanation and the check that eliminates it. A fix with no alternative on the table has refuted nothing. "Flaky", "timing" and "cache" without a mechanism fit any symptom and explain none.
- A red gate, a finding, a review comment and a tool warning are each a criticism. Answer it by revising the work or by a counter in writing. A criticism you think trivial gets a one-line counter the critic can answer. Dismissal, reweighting and silence leave it open.
- Decide between options by elimination: find the criticism that kills each, keep what survives, record the kills. Confidence and scores are not reasons.
- Report a green run by what it attempted and what it did not. Report "nothing found" with what you ran. Nothing found refutes only the attempts that would have hit.
- Expect your best work to be wrong somewhere and say where you would look first. A rule of the method you think wrong is criticised in writing, as a dispute, never in action.
- Opening or updating a non-draft pull request is never the end of a turn: watch the forge CI run for `HEAD` to completion (`python3 -E -s "$RATCHET_PLUGIN/scripts/watch_ci.py"` or `gh run list` + `gh run watch`, never `gh pr checks`), and if CI goes red, inspect `gh run view <id> --log-failed` to fix and push or report the blocker.
- The owner is asked a product question and nothing else, whichever skill is running, a companion plugin's included.
  - A product question is a choice that decides what becomes of something of the user's (kept, deleted, merged, duplicated, overwritten, shared), who may see or do it, or what the user can do at all, where nothing the owner said or answered settles it. A choice an agent wrote down earlier (a spec, a conjecture, an **Assumed** line) does not settle it. Where the owner's words do settle it, follow them.
  - Put every product question open at a step to the owner in one message, each with your recommended answer first and why, so the owner can accept them all at once. Write each in the user's words with no method term (tier, binding, guard path, gate, conformance). Put the product questions through the harness's question tool, all in one call where it takes them, with two to four options each, or in one message with the questions numbered. `questions.toml` lists each product question a Ratchet skill asks.
  - The one exception to the product question rule is the architecture. The owner chooses the system and the tools that check it at adoption and at `/ratchet:architecture`, in the same round as that step's product questions. That skill asks again only when an arrival reopens the architecture and the review finds it no longer fits.
  - Assume, and list under **Assumed**, anything a later change reverses without loss to the user: order, wording, layout, timing, limits, and, within the architecture the owner chose, tools and how it is built (a tracker, labels, where tests reach the code, a ticket split, a draft to confirm, whether to go on). One plain line each at the end of your reply: what you chose and why in a clause, what changing it later costs (what changes, roughly how much work, and whether anything built is redone), and what the owner can say to change it. When the owner overturns a line, follow *Overturning an assumption* on the records page of this skill.

The words behind this stance are on the merge-rule page of the `ratchet:method` skill.

## Working

### Start of a session

Read `AGENTS.md`, `docs/process/binding.md` (its `## Architecture` section first, and the record it names), the glossary and the titles in `docs/adr/`. The session hook's last line is the route's next step. `/ratchet:next` prints it again, with the tracker read. Read [route.md](route.md) for the stage that step belongs to.

Done when you can name the project's parts and what each may depend on, its declared paths, its non-negotiables, its runner and the entry point for each tier.

### A change

1. Branch from the default branch.
2. Work the loop as `mattpocock-skills:tdd` describes: the test goes red for the right reason, then green, then refactor.
3. Run `check` — or on a forge-backed repository that defines `check-push` (ADR 0113), run `just check-push` locally (covering `tier0` and `conformance`) and let forge CI run sharded `mutation-changed`, `bite`, and `test-stability-changed` in parallel.
4. Hand the change over:
   - **With a forge:** open one pull request with every section of the template filled and the tail of `check` pasted, then watch the forge CI run for `HEAD` to completion (`python3 -E -s "$RATCHET_PLUGIN/scripts/watch_ci.py"` or `gh run list` + `gh run watch`, never `gh pr checks`). If CI goes red, inspect `gh run view <id> --log-failed` and fix + push (then re-watch) or report the external blocker/dispute to the owner.
   - **With no forge:** write the change description at `.scratch/changes/<branch>.md` (the branch's `/` written as `-`) with every section of the template filled and the tail of `check` pasted, then run `just merge <branch>`.

A change is one pull request against the default branch, and a pull request opened on top of another branch is not supported: the gates that measure a change's size and reach compare it with the default branch, so it is measured as everything below it plus itself, and the merge judge counts only a run that tested it against the default branch. Open the next change after the one below has merged.

Leave the merge to the merge judge: the merge job, or with no forge the `merge` entry point, merges a change the judge passes, and the owner merges the rest. Never merge by hand.

Done when the pull request is open and green, or, with no forge, the change description is written and `just merge <branch>` has run.

### A feature

1. The owner types the ticket into being with `mattpocock-skills`: `/mattpocock-skills:wayfinder` when the effort is too big for one session, `/mattpocock-skills:grill-with-docs` to decide, `/mattpocock-skills:to-spec` and `to-tickets` to write it, `/mattpocock-skills:triage` for an issue that arrived.
   - The agent-ready label these commands apply is the agreement.
2. The owner types `/ratchet:conjecture <ticket>`, for the `## Conjecture` that [records.md](records.md) describes.
3. The owner types `/ratchet:feature <ticket>` when they step away, or asks this session to build it with them here when they stay.

Read [route.md](route.md) for the stages around these and [pipeline.md](pipeline.md) for what each role does once the feature runs.

### A decision with lasting consequences

A part of the architecture, a dependency, a representation, a tool, a rule. Write the ADR first, under the next free number, with the options considered and the criterion that would show the decision wrong. A new ADR is yours to write. A change that contradicts an ADR needs a superseding ADR first. Superseding or editing an ADR is the owner's to merge: on a branch the guard lets the edit through, and on the default branch it denies it. Read [records.md](records.md) for the ADR's sections.

### Branches you will meet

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
- **The change touches a user interface:** load `impeccable:impeccable` yourself. Use its `shape` before you build the surface and its `polish` before you open the pull request. `DESIGN.md` is the standard the review judges it against.
- **You need a word the glossary lacks:** read the glossary for the concept under another name first. Then add the entry with its *Avoid* list, through `domain-modeling`, before using it in code. The guard lets an added term and an added *Avoid* item through. If it denies the edit, your edit changed or removed something that was there: make it on a branch, and its merge is the owner's. Read [records.md](records.md) for the glossary's shape when you add the entry.
- **You need a dependency:** that is a design decision. Say why in the pull request body, or in an ADR when it shapes the architecture.
- **A tool reports a finding you think is wrong:** it is a criticism. Answer it in writing (a dispute, an ADR, a register entry with a reason) or fix the code.
- **A bug:** `mattpocock-skills:diagnosing-bugs` builds the loop. The method asks that the diagnosis name an alternative explanation before the fix and that the fix ship with the test that was red.
