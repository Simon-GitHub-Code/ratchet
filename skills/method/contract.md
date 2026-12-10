# The Ratchet contract and vocabulary

Every change is a **conjecture** that **stands** only while no **criticism** of it is **open**. The **gates** are criticism made deterministic: they run in **tiers**, they only **ratchet** tighter, and every exception to them is a written **record**.

## Standalone and optional composition

Ratchet runs **standalone** with zero required dependencies: its guards, tiered deterministic gates, records, route, and isolated-role feature pipeline all work on their own. When any subset of the optional companion plugins below is installed, Ratchet detects it automatically via `scripts/companions.py` and composes with it without tight coupling:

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
- **route**: which skill comes next at each stage. Most skills of Ratchet (and optional companion plugins) are the owner's keystrokes, which the harness refuses to an agent, so the route names the one to type and `/ratchet:next` prints it. Read [route.md](route.md) for the stages, or when a skill is refused to you.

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

   Every machine-enforced rule cites the ADR that justifies it. Formats come from `domain-modeling` when `mattpocock-skills` is installed, or directly from [records.md](records.md) standalone; the method adds its sections. Read [records.md](records.md) before you write a record.
7. **The pipeline.** A feature is built by roles with fixed sight lines, each working with the skill the role names (or self-contained instructions standalone). The orchestrator reads only the ticket, the structured result and the spec, and opens the pull request when the gates are green. Read [pipeline.md](pipeline.md) when you work in a role.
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
