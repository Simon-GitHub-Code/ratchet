# Ratchet

[![ci](https://github.com/Simon-GitHub-Code/ratchet/actions/workflows/ci.yml/badge.svg)](https://github.com/Simon-GitHub-Code/ratchet/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

When agents write most of your code, approving every pull request is either your bottleneck or a rubber stamp. Ratchet moves that judgement into deterministic checks that only ever tighten.

A change the checks can judge merges without you. Your attention goes to what the product should do, and to the few changes that need you.

Ratchet is a plugin for coding agents. It is built for Claude Code, and its checks and its guard are also wired for Grok, Codex, Antigravity, pi and OpenCode. It names no language and no tool: it ships the questions a change must answer, and the agent chooses a current tool for each one when your project first needs it.

> **Status: pre-1.0.** One person's working method, shared in the open and changing quickly. Read [Limits](#limits) before you rely on it, and the [changelog](CHANGELOG.md) for what each version changed.

## Contents

- [The thesis](#the-thesis)
- [Who it is for](#who-it-is-for)
- [Quick start](#quick-start)
- [Day to day](#day-to-day)
- [What it costs](#what-it-costs)
- [How it works](#how-it-works)
- [Commands](#commands)
- [Harness support](#harness-support)
- [Upgrading](#upgrading)
- [Limits](#limits)
- [Documentation](#documentation)
- [Developing the plugin](#developing-the-plugin)
- [Contributing](#contributing)
- [Credits](#credits)
- [License](#license)

## The thesis

Agents write code faster than a person can review it. That leaves two bad options. Read every pull request, and you are the bottleneck. Approve without reading, and the approval controls nothing.

Ratchet takes a third. Each thing you would look for in a review becomes a check a machine runs: a script that passes or fails the same way every time. The checks decide, and you are kept for the decisions a machine cannot make. Four ideas hold it together.

1. **A change merges when no failing check or open finding remains.** Every change is an engineering hypothesis that could be wrong. A failing check, a review blocker, or an unanswered product question keeps it from merging until it is fixed or formally disputed in writing. A green run means the change survived every check run so far, never that it is bug-free, and agents report what ran and what did not.
2. **Checks only tighten.** A recorded threshold only rises. A time limit only falls. The files that define a check are protected, so an agent cannot loosen the thing that judges it. That is the ratchet.
3. **A safeguard arrives with the first thing it guards.** The first commit runs only the checks that cost seconds. A smoke test arrives with your first route, a timeout with your first outbound call, a restore drill once you hold data you could not recreate. The change that brings the first of anything is never blocked for it. Ratchet must not stop you in the middle of an idea.
4. **You are asked what only you can decide.** What the product should do and what happens to your users' things are yours. So is how it is built, because the foundations are the hardest choice to take back: the agent proposes two or three whole designs, with what each would cost to change later, and you pick one. Everything a later change can undo is decided for you and listed under **Assumed**, with what changing it would cost. You change any line by saying so.

## Who it is for

One person, or a small team, who has agents write most of the code and wants the checks a software team would have without approving every pull request. Hobby projects and solo founders come first. The first hour is designed for, and [measured against](evals/first-hour/README.md), someone who is not an engineer: every step ends by naming the one command to type next.

It is probably not for you if you want to review every change yourself, if you want a fixed toolchain handed to you, or if your team already has a merge process it trusts.

## Quick start

### 1. Check the machine

- `git` 2.36 or later
- `python3` 3.11 or later
- [`just`](https://github.com/casey/just), the command runner the templates are written for
- the [`pre-commit`](https://pre-commit.com) framework
- `gh`, signed in, when the repository is on GitHub

### 2. Install, in Claude Code

Ratchet works **standalone** with zero required dependencies:

```bash
claude plugin marketplace add Simon-GitHub-Code/ratchet
claude plugin install ratchet@ratchet
```

Ratchet installs from its latest release's tag, never from the default branch. For another harness, see [Harness support](#harness-support).

#### Optionally compose with companion plugins

Ratchet has zero tight coupling to any other plugin, and auto-detects whichever optional companions you choose to install alongside it (0, 1, 2, or all 3):

| Optional plugin | What it adds when installed |
| --- | --- |
| [`mattpocock-skills`](https://github.com/mattpocock/skills) | Discovery (`grill-with-docs`, `wayfinder`), spec/ticket slicing (`to-spec`, `to-tickets`, `triage`), vertical-slice `tdd`, deep-module design (`codebase-design`, `/mattpocock-skills:improve-codebase-architecture`), `diagnosing-bugs`, `prototype`, `pr`, and `retro`. |
| [`pstack`](https://github.com/michael-denyer/pstack-claude) | Paired `poteto-mode` (automatically aligned to Ratchet's guards and merge judge via `.agents/playbooks/ratchet.md`), engineering principles (`principle-attack-the-premise`, etc.), `architect`, `blast-radius`, `arena`, `interrogate`, `benchmark-checklist`, `correct`, and TLA+ formal verification. |
| [`impeccable`](https://github.com/pbakaus/impeccable) | Product and visual design (`PRODUCT.md`, `DESIGN.md`, `shape`, `audit`, `critique`, `polish`) for projects with a user interface. |

To install the full composed stack alongside Ratchet:

```bash
claude plugin marketplace add mattpocock/skills
claude plugin install mattpocock-skills@mattpocock
claude plugin marketplace add michael-denyer/pstack-claude
claude plugin install pstack@pstack-claude
claude plugin marketplace add pbakaus/impeccable
claude plugin install impeccable@impeccable
```

If an install or update fails with `Permission denied (publickey)`, the harness cloned over SSH on a machine with no SSH key. Run the same command with `CLAUDE_CODE_PLUGIN_PREFER_HTTPS=1` in front of it, as the [plugin troubleshooting page](https://code.claude.com/docs/en/plugins/troubleshooting) says.

### 3. Type three commands (four with `mattpocock-skills`)

Run these in your repository. It can be empty.

| You type | What happens |
| --- | --- |
| `/ratchet:init` | Asks four or five questions about what you are making and who it is for. Writes `AGENTS.md`, makes the first commit and, if you say so, a private copy on GitHub. In standalone mode it writes a minimal `docs/agents/issue-tracker.md` so you can go straight to `/ratchet:adopt`. |
| `/mattpocock-skills:setup-matt-pocock-skills` *(only if `mattpocock-skills` is installed)* | Records where your tickets live, triage labels, and domain docs. |
| `/ratchet:adopt` | Asks what you want to be able to do first, what can wait, and how it should be built: two or three whole designs, each with the tools that would check it. Then it sets up the first checks, shows each one fail on a planted mistake, and hands over one change. On GitHub it is a pull request you merge; with no remote, one command merges it once its checks pass. About 35 to 45 minutes on an empty repository, and over an hour when it first installs the language's tools or they are slow to set up. |
| `/ratchet:next` | Prints the command to type next, why, and the step after it. |

No sample app is built. After adoption, the next thing written in an empty repository is your idea.

### 4. Follow the route

You never need to remember the order. `/ratchet:next` reads the repository and your tickets and prints three lines:

```text
next: /ratchet:init
why: AGENTS.md does not name the method
then: /ratchet:adopt
```

When `mattpocock-skills` is installed, `then:` names `/mattpocock-skills:setup-matt-pocock-skills` before `/ratchet:adopt`. Every Ratchet command ends by naming the next one, and so does the start of every session.

## Day to day

A feature goes from an idea to a merge in five steps. You type the first four, and each one is short.

1. **Describe it.** Write a spec (a tracker issue or `.scratch/<feature>/spec.md`), or use `/mattpocock-skills:to-spec` when `mattpocock-skills` is installed.
2. **Write the spec.** `/ratchet:spec <spec>` writes down `## Intent & Invariants` (how it will be built, the invariants that must hold, and the falsification checks or holdouts that would catch a failure) and what each thing you said became. It asks you, in one message, every product choice your words did not settle.
3. **Split it.** Split the spec into tickets and apply the agent-ready label (directly in your tracker, or via `/mattpocock-skills:to-tickets` when `mattpocock-skills` is installed). The label is your agreement that a ticket may be built, so applying it asks you once.
4. **Build it.** `/ratchet:feature` builds every agent-ready ticket while you are away, each in its own work tree, and merges them one at a time. `/ratchet:feature <ticket>` builds one. If you would sooner stay at the keyboard, ask this session to build the ticket with you here instead.
5. **Read the report.** It says what merged, and what waits for you and why. Each change lists what was assumed on your behalf.

### What merges without you

A change merges itself when all of these hold:

- every check is green,
- an independent review approved it with no finding left open,
- it changes none of the protected files.

### What waits for you

- A change to a protected file: a check, its settings, a threshold, the dependency list, a decision record, the instructions agents read.
- A disagreement an agent has written down about a check it believes is wrong.
- A review that did not end in a clean approval.
- A change to a ticket you have marked agent-ready, or to the spec it is built from. A path fix in one of its links is the exception.
- Once other people can reach your project: a change that cannot be taken back, such as a data migration, and new behaviour with no switch to turn it off.

### What you are asked

Questions about the product: what it should do, for whom, and what happens to a user's things. And one about its foundations: how it should be built, asked once at adoption.

Ratchet also asks you to say when the project's situation changes, because a machine cannot see it reliably. There are three such events: other people can reach it, it holds data you could not recreate, and people rely on it. Each one switches on the safeguards that only then have something to protect.

### As the project grows

`/ratchet:next` names two more commands when they are due, each before the next feature.

- `/ratchet:safeguard`, when a change has brought the first of a kind of code or you have declared one of the three events. An agent chooses the tool, sets up the check and shows it fail on a planted mistake.
- `/ratchet:architecture`, when the project's shape has changed: the first stored data, the first screen, the first call to an outside system. An agent reads the way it is built against the code. It records that the design still fits, or asks you once to choose between two or three ways to change it.

Carrying on is free in both cases until a change adds another of the same kind.

## What it costs

- **Standalone or composed.** Ratchet runs standalone with zero required dependencies. It optionally composes with any subset of [`mattpocock-skills`](https://github.com/mattpocock/skills) (how the work is done), [`pstack`](https://github.com/michael-denyer/pstack-claude) (style and specialist levers), and [`impeccable`](https://github.com/pbakaus/impeccable) (visual and product design), auto-detecting whichever ones are installed.
- **Time at adoption.** Measured on empty repositories, one run at a time: 35 and 42 minutes where the language's tools were quick to install and run, 81 minutes where adoption first installed the language's tools, and still unfinished after 87 minutes where they were slowest to set up. A repository with code takes longer, because the safeguards its code already needs are set up at once.
- **Agents.** A ticket built while you are away takes five agents, or seven when its plan is sent back once, or nine when the review also finds a blocker and it gets its one fix pass. After you declare that people rely on the project, a critic and its fix loop join and the most is twelve. A ticket judged again behind another merge takes one more, or two when its rebase conflicted or its check went red. A run over several tickets states its largest possible count before it starts.
- **Your keystrokes.** Four or five questions at init, one optional setup command if `mattpocock-skills` is installed, up to seven questions at adoption (ten on a repository that already has code), and on GitHub one merge of the adoption (on another forge, every merge until its merge job is written). After that: tickets, the agent-ready label, product questions, and the merges the checks leave to you.

## How it works

This section uses the method's own words. Each links to the page that defines it; the founding document is [`skills/method/SKILL.md`](skills/method/SKILL.md).

**Gates and tiers.** A *gate* is one deterministic check that answers one question. It is red or green. Tier 0 runs on every commit, tier 1 on every pull request, tier 2 on the default branch and nightly. `check` runs tiers 0 and 1; `check-deep` adds tier 2. CI runs the same entry points you run locally. [Tiers](skills/method/tiers.md)

**The binding.** `docs/process/binding.md` is the one list of gates in a repository: a row per question, with the tool that answers it. A question with no tool yet says `later:` and names what will trigger it. A row is never deleted. [Tiers](skills/method/tiers.md)

**The ratchet.** Thresholds live in `quality/thresholds.toml` and only rise, checked against the merge base. Each tier has a ceiling in seconds that only falls. Mutation testing gates on zero unexplained survivors. [The ratchet](skills/method/ratchet.md)

**Every gate is shown to bite.** A gate nobody has seen fail is a gate nobody can trust. `quality/bites.toml` holds a planted fault for each gate, and a gate must go red with its fault and green without it. A gate that has been asked is red when it finds nothing to run. [Tiers](skills/method/tiers.md)

**Guards.** The files that define, run or record a gate are *guard paths*, listed in `guards/manifest.toml`. A hook in the harness reads each file edit and shell command before it runs, and the model cannot override its verdict. An agent may change a guard path on a branch; the change then waits for you at the merge. The hook refuses a change that would land on the default branch, and asks you before a write to a CI workflow or an agent-instruction file, since those act the moment they are written. [Guards](skills/method/guards.md)

**The merge judge.** A shipped script reads the commits and prints `merge: agent` or `merge: owner` with every reason. It reads the rules from the default branch, so a change cannot loosen its own judge. [Guards](skills/method/guards.md)

**Disputes.** An agent that believes a gate is wrong, not the code, writes a dispute and stops work on that gate. You decide. A rule of the method is criticised in writing, never in action. [Guards](skills/method/guards.md)

**Records.** A design brief, a glossary whose _Avoid_ lists are banned identifiers, one decision record (ADR) per lasting decision with the observation that would show it wrong, and a brief per feature. A review judges a change against them. [Records](skills/method/records.md)

**The pipeline.** One agent grading its own work is confirmation, not criticism. A ticket is built by separate agents in fixed roles, each limited in what it may read: one writes the spec and its failing tests, one checks the spec against the ticket, one implements from the spec alone, one reviews without the implementer's notes. Until people rely on the project, a blocker or major issue the review finds in the change itself gets one fix pass by a fresh agent and a second review. Once they do, a critic attacks the change before the review, with a fix loop of its own. [The pipeline](skills/method/pipeline.md)

**The architecture.** At adoption the agent drafts two or three whole systems: what it is written in, where it runs, where its data is kept, how its parts talk, and what changing it later costs. You pick one. The choice is a decision record with its alternatives, its reversal cost and the observation that would show it wrong. The binding declares the parts and what each may depend on, and a gate holds that direction. An arrival that changes the project's shape reopens it. [The architecture](skills/method/architecture.md)

**Triggers.** Every question says when it starts to be asked. `always` is the floor: format, lint, strict types, secrets, commit subjects and the method's own gates. `code:<kind>` fires at the first instance of a kind of code, such as an entry point, an outbound call or a stored format. `life:<event>` fires when you declare `deployed`, `irreplaceable-data` or `depended-on`. The change that brings a kind is green however many files it touches; the next one that adds another is red until the safeguard is set up, which `/ratchet:safeguard` does. [Tiers](skills/method/tiers.md#triggers)

**Application types.** A repository declares what kind of software it is: `service`, `web-ui`, `app`, `cli`, `job`, `library`, or several. The types decide which questions apply. A library is not asked whether it boots; accessibility is asked only of something with a screen. [Tiers](skills/method/tiers.md#application-types)

**No presets.** A type never decides the tool, and the plugin names no language, framework or tool anywhere. The tools that check the work are proposed with the architecture, looked up in their current documentation, with versions taken from the package registry. What a gate needs to know about your stack (which paths are tests, how dependencies are read, which comments silence a check) is written in your repository's binding. A tool named in a plugin ages at the plugin's pace; one chosen on the day it is needed is current that day.

**The stance.** A session hook puts a short text in every agent's context: state what would show a claim wrong before you make it, name the alternative explanation before a fix, report a green run by what it tried and what it did not. [The merge rule](skills/method/epistemology.md)

### What adoption adds to a repository

```text
AGENTS.md                    what the project is and its non-negotiables
GLOSSARY.md                  the project's words, and the words to avoid
docs/process/binding.md      every question, the tool that answers it, when it is asked,
                             and the parts of the architecture
docs/design-brief.md         what is being built first, and what is left out
docs/adr/                    one record per lasting decision
docs/disputes/               an agent's written case that a gate is wrong
docs/features/               a brief, a spec and a verdict per feature
guards/manifest.toml         the protected files, in groups, each with its reason
quality/thresholds.toml      the recorded thresholds and ceilings
quality/bites.toml           the planted fault that shows each gate fail
flags.toml                   the feature flags
justfile                     one entry point per tier and per gate
.claude/settings.json        permission rules, generated from the manifest
.pre-commit-config.yaml      tier 0 on every commit
.github/workflows/           the same entry points in CI, and the merge job
```

## Which lane fits?

You do not need the full unattended pipeline for every task. Pick the lane that fits what you are doing right now (companion skills listed below are optional; every lane works standalone without them):

| Need | Lane | What handles it |
| --- | --- | --- |
| Explore an idea or UI without gate friction | **Spike & Explore** | Throwaway directory with `.ratchet-ignore` to silence the session banner (or `mattpocock-skills:prototype` / `pstack:arena` when installed) |
| Pair on one ticket or fix | **Interactive Build** | Pair directly on a branch with `just check` (or `pstack:poteto-mode` when installed, which reads `.agents/playbooks/ratchet.md` to obey Ratchet's guards, `mattpocock-skills:tdd`, and merge judge) |
| Ship one or more ready tickets while away | **Unattended Pipeline** | `/ratchet:feature [ticket]` (preflight, isolated spec/implement/review roles, merge judge, single report) |
| Diagnose a hard bug or performance regression | **Bug & Perf** | Hypothesis-driven diagnosis with a red regression test (or `mattpocock-skills:diagnosing-bugs` and `pstack:benchmark-checklist` when installed) |
| Deepen modules, prune debt, or bind new checks | **Maintain & Harden** | `/ratchet:prune`, `/ratchet:safeguard`, `/ratchet:architecture` (plus `/mattpocock-skills:improve-codebase-architecture` and `pstack:correct` when installed) |

## Commands

Each command is yours to type. Claude Code refuses them to an agent, so the order of work stays in your hands.

| Command | What it does |
| --- | --- |
| `/ratchet:init` | Lays down the bare bones of a repository: `AGENTS.md`, standalone tracker config or setup for installed optional companions, the first commit, and the remote. |
| `/ratchet:adopt` | Brings a repository onto the method: the binding, the floor, the guards, CI and the records. |
| `/ratchet:next` | Prints the command to type next, why, and the step after it. |
| `/ratchet:spec <ticket or spec>` | Writes `## Intent & Invariants` (approach, invariants, falsification checks, rejected alternatives, and traceability to what you asked for), `## Operability`, and `## Size`. |
| `/ratchet:feature [ticket]` | Builds one agent-ready ticket, or every one when no ticket is given. |
| `/ratchet:safeguard [event]` | Sets up the safeguards the project now owes. With `deployed`, `irreplaceable-data` or `depended-on`, declares that event first. |
| `/ratchet:architecture` | Reviews how the project is built when its shape changes, or lets you revisit the choice. |
| `/ratchet:fill` | After an upgrade, writes what the new version needs that an agent can write from the repository alone. Asks you nothing. |
| `/ratchet:prune` | Sweeps owed comment cleanups (`comments`) or stale docs and pages (`pages`) on a branch of its own. |
| `/ratchet:audit` | Runs a read-only compliance audit across conformance, pin, hooks, settings, triggers, formal-model sync, owed debt, opt-ins, budgets, records, and binding honesty. |

Agents load one more skill, `ratchet:method`, by themselves. It is a compact routing index and behavioral card that links to on-demand topic pages in `skills/method/`.

## Harness support

The feature pipeline runs on Claude Code's Workflow tool. The method, its gates and its guard are written to run in six harnesses, and each has a page with its install commands and what has been checked.

| Harness | Pipeline | What has been run |
| --- | --- | --- |
| [Claude Code](docs/harness/claude-code.md) | yes | The home harness. Everything is written for it. |
| [Grok](docs/harness/grok.md) | no | The guard denied a forced push and writes to locked files in a live session. |
| [pi](docs/harness/pi.md) | no | The skills load, and the guard blocked a forced push in a live session. |
| [Antigravity](docs/harness/antigravity.md) | yes | Hooks install and run live (`PreToolUse`, `SessionStart`). `workflows/pipeline.py` runs the feature pipeline with stance injection, and `~/.ratchet/versions/<ver>` preserves pinned releases across in-place `agy` upgrades. |
| [Codex](docs/harness/codex.md) | no | Checked against its source. The plugin's hooks have not yet been run from a Codex install. |
| [OpenCode](docs/harness/opencode.md) | no | Written from its documentation. Not yet run against a live OpenCode. |

Outside Claude Code, a ticket is built by the roles [the pipeline page](skills/method/pipeline.md) describes, in any harness with subagents.

## Upgrading

Update the plugin, marketplace first, so the update reads the current entry:

```bash
claude plugin marketplace update ratchet
claude plugin update ratchet@ratchet
```

If the update fails with `Permission denied (publickey)`, your marketplace copy still holds the entry that cloned over SSH, or a harness clones another source the same way. Run it as `CLAUDE_CODE_PLUGIN_PREFER_HTTPS=1 claude plugin update ratchet@ratchet`.

Every tier's first line names the plugin copy it runs: `plugin-pin: using <version> at <commit>, in <dir>`. The local gates run only the release your project pins (ADR 0068). After the plugin updates, they keep running the pinned release while the harness still has it on disk, and `/ratchet:next` offers the upgrade. Once no copy on disk is the pinned release, every local tier is red in one line that names the upgrade command:

```text
the plugin at <dir> is tree <have>, not the <want> that docs/process/binding.md pins, and no copy on disk matches: upgrade this project with `python3 <dir>/scripts/upgrade.py --apply`, or install the plugin release the pin names
```

A pin written before the first tagged release holds no tree id, so the first upgrade to a tagged release starts from a red line of its own that names the same command. In the repository, run that command. CI is not affected: it checks the plugin out at the pin.

If your own recipes use the plugin's folder where the checked folder cannot reach them, such as in a shebang recipe or unquoted, the upgrade's conformance findings list each one by line. An agent fixes them as the finding says.

It moves the repository to the plugin version in use in one change, keeps every line it did not write, and loosens no gate. Anything that needs judgement it writes to `quality/owed.toml` instead of failing: each item is counted, none is red, and between upgrades the list only shrinks. The few findings that cannot be owed, such as a mutation recipe that fails on a change with no code in it, it lists as red until fixed. Without `--apply` it prints the same plan and writes nothing. The upgrade touches guard paths, so merging it is your one step. It measures `quality/owed.toml` for a commit on the branch it runs on, so commit the result there; to commit it on another branch, run the upgrade again there first. When the upgrade left rows an agent can write from the repository alone, `/ratchet:next` then names `/ratchet:fill`, and no feature starts before that is done. [CHANGELOG.md](CHANGELOG.md) says what each version changed.

If the upgrade rewrites a line naming a plugin in `AGENTS.md` or `CLAUDE.md`, it keeps your original text. It moves those lines, word for word, under `## Moved by the Ratchet upgrade` at the end of the same file, and its report lists them. Read that section, move what still applies to where it belongs, then delete the section.

## Limits

Ratchet asks agents to say where their work is weakest. The same applies here.

- **The guard is not a security boundary.** It checks an agent's ordinary writes and commands. A write by an archive tool, a path built at run time, or git moving the work tree goes past it. [ADR 0033](docs/adr/0033-an-agent-changes-a-guard-path-on-a-branch-and-the-owner-decides-at-the-merge.md) lists the ways.
- **Review verdicts can be verified out of band.** By default, `docs/features/<slug>/verdict.json` is recorded in the repository by an agent, so an agent could forge it without out-of-band signing. Enabling out-of-band signed review attestations (`--require-attestation` / `[review_attestation] required = true`, via either the isolated `independent-review-attest` job in `reusable-merge.yml` on GitHub Actions or local out-of-band signing with `ratchet attest review-sign` under `~/.ratchet/attestations/`, write-locked by `[ratchet:attestation-lock]`) closes this coding-agent forgery gap; the merge judge fails closed on any forged signature, untrusted key, or tree/commit mismatch. Every other reason the merge judge gives is read from the diff and holds against a forged record. Tests are not guard paths, so a change that weakens its own tests meets only the count, coverage and mutation gates.
- **Green is not proof.** The checks catch what they were built to catch. A defect no gate asks about merges.
- **Stack-neutral is recent.** The plugin names no language or tool, and each stack fact lives in the repository's binding ([ADR 0042](docs/adr/0042-the-plugin-names-no-stack-tool-and-the-binding-holds-each-stack-fact.md)). It was first tried in two ecosystems. The first-hour evaluation has personas for five more, to show whether it holds outside them.
- **The measured effect is modest.** In the plugin's own evaluation the stance improved how agents reported their work (a pooled score gain of 0.16 over four small cases) and changed no task outcome: both arms fixed the same bugs. Runs with the plugin cost 30% to 90% more. [evals/README.md](evals/README.md) has the numbers and what limits them.
- **It spends agents.** Up to twelve per ticket once people rely on the project. That is the price of criticism from roles that cannot see each other's reasoning.
- **Most harnesses are less tested than Claude Code**, as the table above says.

## Documentation

| Read | For |
| --- | --- |
| [`skills/method/SKILL.md`](skills/method/SKILL.md) | The compact method routing index and behavioral card; links to on-demand topic pages. |
| [`skills/method/`](skills/method/) | One page per subject: the contract and vocabulary, day-to-day working playbooks, the merge rule, tiers, the ratchet, guards and disputes, the pipeline, records, the route, the architecture, verifiable shape. |
| [`docs/gates.md`](docs/gates.md) | Every gate the plugin ships, its tier and the question it answers. |
| [`docs/layout.md`](docs/layout.md) | What each directory of the plugin holds. |
| [`docs/model/`](docs/model/README.md) | The plugin's state machines as explicit models, each with a page and tests that hold the code to it. |
| [`docs/harness/`](docs/harness/) | Install commands and guard wiring for each harness. |
| [`docs/adr/`](docs/adr/) | The plugin's own decisions, each with the observation that would show it wrong. |
| [`docs/research/critical-rationalism.md`](docs/research/critical-rationalism.md) | Intellectual origin and historical background behind the verification rules. |
| [`evals/`](evals/) | The measurements: the stance, and the first hour of a solo builder. |
| [`CHANGELOG.md`](CHANGELOG.md) | What each version changed, and how to upgrade from the one before. |

## Developing the plugin

You need `uv`, `just`, Node 22.13 or later and the `claude` CLI.

```bash
git clone https://github.com/Simon-GitHub-Code/ratchet
cd ratchet
just check
```

`just check` runs lint and strict types (guarding the Python 3.11 runtime floor statically per ADR 0119), the shipped-skill stack-leak check (`leaks`), the test suite on pinned Python 3.14 under 100% line and branch coverage of the gate scripts and the guard, the conformance self-test, every shipped gate against a synthetic violation, the lowered gate on the repository's own thresholds, a parse of the workflow and the adapters, and `claude plugin validate`. The method says gates are themselves gated; this is where that applies to the method. The gates of a tier run at once, after one environment sync, so no two `uv run` race to build it.

CI splits `test` into `test_shards` jobs. `conftest.py` places each test by a hash of its node id, so the slices match on every machine with no timing file or extra dependency; a long parametrised test spreads its cases with `shard_slot(n)`, and `just shard-check` proves the slices partition the suite.

To try a checkout as your installed plugin, add it as a local marketplace (`claude plugin marketplace add /path/to/ratchet`). It is read in place, so an edit applies at the next session or `/reload-plugins`.

The guard locks the installed plugin's own files, so an agent cannot edit a checkout that is also the enabled plugin. Disable it for the session (`claude plugin disable ratchet`, then `/reload-plugins`), or install the plugin from a separate clone.

A change to a commitment is a change to every repository on the method. It is recorded as an ADR under `docs/adr/`, the `version` in `.claude-plugin/plugin.json` rises, and each repository's binding says which version it runs.

## Contributing

Ratchet is not accepting contributions yet. It is pre-1.0 and its commitments still move between versions. Pull requests are likely to be closed, and issues may go unanswered. You are welcome to fork it under the licence below. This section will change when the method settles.

## Credits

Ratchet runs standalone and optionally composes with three companion plugins, drawing on their authors' work: [mattpocock-skills](https://github.com/mattpocock/skills), [pstack](https://github.com/michael-denyer/pstack-claude) in its port for Claude Code of the Cursor original, and [impeccable](https://github.com/pbakaus/impeccable).

For the historical background and engineering literature behind Ratchet's falsification-driven merge rules, see [the research notes](docs/research/critical-rationalism.md).

## License

[MIT](LICENSE)
