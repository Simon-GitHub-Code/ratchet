# Binding

This repository's binding of the Ratchet method (`ratchet:method`; `skills/method/tiers.md` in the `ratchet` plugin lists the questions each tier answers). The binding names the runner, the forge, the tool behind each gate and the paths held absolute. CI runs the same entry points.

## Runner

<The task runner the entry points below are targets of. The `justfile` shipped with the templates is for `just`; delete it when the runner is something else.>

- Ratchet plugin: <X.Y.Z> at <ratchet-sha> tree <ratchet-tree-id>

The plugin version has this one home. Every workflow checks the plugin out at this commit. The tree id is the pinned commit's tree without harness-managed files; CI holds it to the commit it checks out. Only the pinned release runs a local gate: a local tier runs the copy of the plugin whose tree id is this one, wherever it is on disk, beside the recorded folder too, and is red when no copy matches (`plugin-pin`). To upgrade, run `ratchet upgrade --apply`: it changes this line, every workflow `ref` and the permission rules together, adds what the new version's templates hold, and lists the rest for an agent or the owner. The upgrade is one change.

## Forge

- Default branch: `main`
- Pull request template: `.github/pull_request_template.md`
- Change flow: <one reviewed change at a time; the commit convention, if any, and its hook>
- Commit hooks: `.pre-commit-config.yaml` (the `pre-commit` framework, the template's example. Another mechanism names its own file or directory here, then `, installed by` and its install command in backticks. `hooks-installed` proves either by running the hooks.)
- Merge: the merge judge decides (`merge-ready`). The `merge` workflow merges a pull request the judge passes once `ci` is green, and comments why on one it leaves to the owner. With no forge, `merge <branch>` judges the branch, runs `check` on the merge result and merges it. The one-way doors are the `[[door]]` tables of `guards/manifest.toml`.

## Architecture

The shape of the system, chosen with the owner at adoption (ADR 0049 in the `ratchet` plugin; the method's `architecture.md` says what the record holds). Every agent reads this before it places code, a review judges a change against it, and the `dependency direction` gate holds the table. The `conformance` gate is red while the decision record is missing, records fewer than two alternatives, or lacks who chose it, a reversal cost or a refutation criterion, and while the table declares no part or lets a part depend on one it does not declare.

The published interface is chosen with the architecture, since which surfaces are promises is the question `depended-on` reopens. Only a file it matches may carry a doc comment, and only while `- Application types:` declares `library` (ADR 0063).

- Decision: <`docs/adr/NNNN-<slug>.md`, the decision record of the architecture>
- Composition root: <globs of the sole wiring hub allowed to construct concrete adapters, each in backticks, or `none: <reason>`>
- Published interface: <globs of the files whose doc comments are this library's promise to its users, each in backticks, or `none: not a library`>

One row per part, inner to outer. `Path` is the globs of the files that belong to the part, each in backticks. `May depend on` names other parts of this table, comma-separated, or `nothing`.

| Part | Path | May depend on |
| --- | --- | --- |
| <part> | <`glob` of its files> | <parts, or `nothing`> |

## Entry points

Every entry point is one command that exits non-zero on any failure. `check` is tier 0 plus tier 1; `check-deep` adds tier 2; `check-fast` is `check` stopped at the first red, the inner loop; all three run tier 0 first (`--first {{tier0_gates}}`) so a tier 0 red stops before heavy tier 1 or tier 2 gates start. `tier0-tree` is tier 0 less the history gate, which the pre-commit hook runs; `hooks-installed` is red while a commit would not run tier 0, and `hooks-install` installs the repository's own hooks and asks it again; `settings` writes the permission rules from the manifest; `bite-one <gate>` shows one gate's bites while its recipe is written. The method's skills and hooks call every entry point of the first table below by name, and the conformance gate requires each. Each tier runs its gates at once, and the `justfile`'s lists are the only list of a tier's gates: CI builds its matrices from them.

| Entry point | Command |
| --- | --- |
| tier0 | `just tier0` |
| tier0-tree | `just tier0-tree` |
| pre-commit | `just pre-commit` |
| commit-msg | `just commit-msg .git/COMMIT_EDITMSG` |
| hooks-installed | `just hooks-installed` |
| hooks-install | `just hooks-install` |
| tier1 | `just tier1` |
| tier2 | `just tier2` |
| ci-job | `just ci-job` |
| check | `just check` |
| check-fast | `just check-fast` |
| check-deep | `just check-deep` |
| ratchet | `just ratchet` |
| ratchet-lowered | `just ratchet-lowered` |
| snapshots | `just snapshots` |
| snapshots-check | `just snapshots-check` |
| commits | `just commits` |
| suppressions | `just suppressions` |
| comments | `just comments` |
| comments-list | `just comments-list` |
| guard-diff | `just guard-diff` |
| settings | `just settings` |
| settings-check | `just settings-check` |
| conformance | `just conformance` |
| merge-ready | `just merge-ready` |
| merge | `just merge` |
| weekly | `just weekly` |
| budget | `just budget tier1` |
| reports | `just reports` |
| bite-one | `just bite-one` |
| triggers | `just triggers` |

The second table's entry points are conveniences for the roles and the owner, which no gate requires or runs: `check-push` (ADR 0113) runs tier 0 first followed by the fast affected-only and structural tier 1 gates (`push_gates`) for iterative pre-push checks on a forge-backed repository whose sharded CI runs full tier 1 before merge (never a substitute for `check` on a no-forge repository); `fmt` runs the formatter in write mode to auto-format the tree before committing; `test-files <file>...` runs the tests named, or every test, with the runner the Tests section names, bound or not; `start` runs the deliverable for a person and prints where to open it; `ui-preview` (optional; ADR 0109) captures and delivers a visual preview (walkthrough recording or rendered mockup/diagram image) to the owner's configured preview channel, or prints a no-op notice when no notifier is configured.

| Convenience | Command |
| --- | --- |
| check-push | `just check-push` |
| fmt | `just fmt` |
| test-files | `just test-files` |
| start | `just start` |
| ui-preview | `just ui-preview` |

## Gates

- Application types: <one or more of `service`, `web-ui`, `app`, `cli`, `job`, `library`>
- Life events: none
- Stakes: standard

One row per question the method asks. The application types decide which rows apply (`skills/method/application-types.toml` in the `ratchet` plugin); they never decide the tool. A row that applies names the tool for this stack, or `none` with the reason and the ADR that accepts the gap: green, and a standing criticism of the binding. A row that does not apply says `none: not a <type>`, naming a type the question is asked of, and needs no ADR. A row is never dropped, and an empty Tool cell is an unfinished binding: the conformance gate is red on both.

Every question also has a trigger in the same file (ADR 0028): `always`, `code:<kind>`, `life:<event>`, or those two joined by ` and `. Until the trigger has fired, the Tool cell says `later: <trigger>`, copied from the catalogue exactly (`later: code:outbound-call`, `later: life:deployed`, or a compound such as `later: life:deployed and code:stored-format`, which fires when every part has), and the row judges nothing, needs no bite and has a recipe that prints the same words and exits 0. Adoption writes `later:` for every row whose trigger has not fired in this repository, and binds only the rest. The change that brings a kind of code is free, however many files it touches (ADR 0030): the `triggers` gate notes it and the route makes binding the owed rows the next step (`/ratchet:safeguard`); another instance added while a row is still `later:` is red. A row that is bound stays bound: nothing here unbinds a gate.

`Life events` lists the events the owner has declared, from `deployed`, `irreplaceable-data` and `depended-on` (`none` until then). A declared event owes its rows in the same way and is never red. The route proposes an event when it sees a sign of it; only the owner declares one.

`Stakes` is `standard` (default when absent) or `high-consequence` (ADR 0101, ADR 0102, ADR 0121, ADR 0126). Under `high-consequence`, full mutation, storage-faults, query-plan, resource-exhaustion and log-redaction triggers promote to code arrival (`code:source`, `code:stored-format`, `code:untrusted-input` and `code:entry-point`, while `rolls back safely` stays gated on `life:deployed` or `life:irreplaceable-data` alongside `code:stored-format` during pre-launch `draft`), the six `high-consequence` catalogue questions apply (under `standard` stakes they may be written `none: standard stakes` without an ADR, or omitted), the pipeline's `critic` and its fix loop promote ON even before `depended-on` is declared, one-way doors and altered recorded outputs are never waived before life events are declared, and changes touching `## Absolute paths` (or `absolute = true` coverage groups) route to the owner for human review.

For `static security analysis`, state in the row or beside it whether the gate reads product code or every file with its reason; when narrowed to product code, record what is given up and which gates still read test files (such as secrets scan, typed lint, and import rules), and keep exclusions visible in the gate's command rather than a hidden ignore file.

| Question | Tool | Tier | Threshold source | Entry point |
| --- | --- | --- | --- | --- |
| format | | 0 | | `just fmt-check` |
| lint, near-all rules | | 0 | | `just lint` |
| strict types | | 0 | | `just types` |
| dependency direction | | 0 | | `just imports` |
| dead code and dependency hygiene | | 0 | unused code, undeclared/unused dependencies, and single-caller cross-file pass-through wrappers | `just deadcode` |
| scripts and CI lint | | 0 | | `just lint-workflows` |
| secrets | | 0 | | `just secrets` |
| feature flags declared | `ratchet` plugin `ratchet gate flags` | 0 | `flags.toml`, and the merge base's copy | `just flags` |
| pins and least privilege | `ratchet` plugin `ratchet gate pins` plus the lockfile check | 0 | | `just pins` |
| size and complexity limits | | 0 | the Limits section below (complexity, nesting, LCOM4 cohesion, efferent coupling, parameter count) | `just limits` |
| marker comments did not rise | `ratchet` plugin `ratchet gate markers` | 0 | the merge base's own counts | `just markers` |
| prose vocabulary | `ratchet` plugin `ratchet gate prose` | 0 | `GLOSSARY.md` | `just prose` |
| effective-config snapshots | `ratchet` plugin `ratchet gate snapshots` | 0 | `quality/snapshots/` | `just snapshots-check` |
| no threshold lowered | `ratchet` plugin `ratchet gate ratchet-lowered` | 0 | `quality/thresholds.toml` at the merge base | `just ratchet-lowered` |
| no suppression kind rose, no focus marker | `ratchet` plugin `ratchet gate suppressions` | 0 | the Suppressions section below, as the merge base holds it | `just suppressions` |
| no prose comments | `ratchet` plugin `ratchet gate comments`, over this binding's lister | 0 | the Comments and Suppressions sections and the Architecture section's published interface, as the merge base holds them | `just comments` |
| commit subjects follow the convention | `ratchet` plugin `ratchet gate commits` | 0 | | `just commits` |
| unit, property and fitness tests | | 1 | | `just test` |
| coverage, absolute and ratcheted | `ratchet` plugin `ratchet quality coverage-groups` over the suite's Cobertura or LCOV report | 1 | 100% for absolute paths; `quality/thresholds.toml` for the rest | `just coverage` |
| diff coverage | | 1 | every changed line and branch | `just diff-coverage` |
| test count did not fall | | 1 | the merge base's count | `just test-counts` |
| no skipped or assertion-free tests | | 1 | zero unexpected skipped tests (`ratchet quality junit-slice --check-skipped`) and zero assertion-free tests | `just test-hygiene` |
| changed tests run | the suites' own runners, through `ratchet` plugin `ratchet quality changed-tests` | 1 | the suites table of the Tests section | `just tests-changed` |
| changed tests order-independent | | 1 | | `just test-stability-changed` |
| changed-code mutation | the mutation tool, judged by `ratchet` plugin `ratchet quality mutation-survivors` | 1 | `quality/mutation-register.toml` | `just mutation-changed` |
| contract drift | | 1 | | `just contracts-check` |
| shipped-dependency audit | | 1 | any advisory fails | `just audit` |
| supply-chain install and integrity hygiene | | 1 | install-script allowlist, lockfile integrity digests, and new-package cooldown or transitive fan-out escalation | `just supply-chain` |
| duplication | | 1 | whole-repo ceiling and diff-scoped zero new product clones (35-50+ tokens), exempting Test paths | `just duplication` |
| hotspot complexity did not rise | | 1 | merge base peak and total cognitive complexity on high-churn hotspot files | `just hotspot-complexity` |
| build | | 1 | | `just build` |
| starts and answers | `ratchet` plugin `ratchet ci with-service` on the runner's `boot` and `ready` | 1 | | `just smoke` |
| telemetry emitted | | 1 | the Telemetry section below | `just telemetry` |
| changed flags off and on | | 1 | `flags.toml` against the merge base | `just flag-states` |
| load smoke | `ratchet` plugin `ratchet quality load-smoke` inside `ratchet ci with-service` | 1 | zero errors; the Limits section below | `just load-smoke` |
| bounded query and call amplification | | 1 | bounded storage and outbound call count per list or batch path | `just amplification-bounds` |
| survives failing dependencies | | 1 | every outbound call has a timeout | `just dependency-faults` |
| test doubles match real adapters | | 1 | shared contract suite passing against both test double and real adapter | `just double-parity` |
| refuses bad configuration | | 1 | | `just config-refusal` |
| documented flags and env vars match code | | 1 | every documented CLI flag, environment variable, and default matches code | `just config-doc-parity` |
| shuts down gracefully | | 1 | the seconds it may take to exit | `just graceful-stop` |
| client bundle within budget | | 1 | built client bundle byte ceilings in the Limits section below (`ratchet quality high-assurance check-bundle-budget`) | `just bundle-budget` |
| zero console, hydration, and keyboard-trap faults | | 1 | zero console, page, hydration, or 4xx/5xx errors, keyboard-only focus reachability, and Unicode/DST boundary checks | `just ui-faults` |
| every changed gate still bites | `ratchet` plugin `ratchet bite --changed` | 1 | `quality/bites.toml` | `just bite` |
| public surface changed on purpose | | 1 | `quality/snapshots/` | `just api-check` |
| semantic and forward wire compatibility | | 1 | breaking changes require a major bump and N-1 readers ignore additive unknown fields (`ratchet quality high-assurance check-wire-compat`) | `just wire-compat` |
| old data still loads | | 1 | | `just data-compat` |
| rolls back safely | | 1 | | `just rollback` |
| documentation examples run | | 1 | | `just doctests` |
| static security analysis | | 1 | | `just sast` |
| authorization and tenant isolation | | 1 | | `just authz-check` |
| sensitive data kept out of logs | | 1 | | `just log-redaction` |
| outbound SSRF refusal | | 1 | private, loopback, link-local, and cloud-metadata targets refused (`ratchet quality high-assurance check-ssrf-target`) | `just ssrf-refusal` |
| error envelopes hide internals | | 1 | sanitized error envelopes with cryptographic hygiene and zero leaked stack traces, internal paths, or secrets (`ratchet quality high-assurance check-error-envelope`) | `just error-envelopes` |
| execution determinism and replay | | 1 | | `just determinism` |
| exact-value and unit safety | | 1 | | `just exact-values` |
| differential oracle agreement | | 1 | | `just oracle` |
| idempotency and concurrent write safety | | 1 | | `just idempotency` |
| fail-closed on stale or out-of-bounds input | | 1 | | `just fail-closed` |
| schema and ledger integrity | | 1 | | `just schema-integrity` |
| configuration hardening | | 1 | | `just iac` |
| artefact and image scan | | 1 | | `just artefact-scan` |
| type coverage, ratcheted | | 1 | `quality/thresholds.toml` | `just type-coverage` |
| documentation coverage, ratcheted | | 1 | `quality/thresholds.toml` | `just doc-coverage` |
| change size | `ratchet` plugin `ratchet gate change-size` | 1 | `quality/thresholds.toml` `[ceilings.change]`, and the Test paths section below | `just change-size` |
| guard paths changed | `ratchet` plugin `ratchet gate guard-diff` | 1 | `guards/manifest.toml` | `just guard-diff` |
| permission rules mirror the manifest | `ratchet` plugin `ratchet gate settings` | 1 | `guards/manifest.toml` | `just settings-check` |
| method conformance | `ratchet` plugin `ratchet conformance` | 1 | | `just conformance` |
| incidents tighten a gate | `ratchet` plugin `ratchet conformance --incidents` | 1 | `docs/incidents/` against `quality/bites.toml` | `just incidents` |
| safeguards bound before more instances | `ratchet` plugin `ratchet triggers` | 1 | the Triggers section below, as the merge base holds it | `just triggers` |
| architecture reviewed when its shape changes | `ratchet` plugin `ratchet triggers` | 1 | the Triggers section below and `docs/adr/`, as the merge base holds them | `just triggers` |
| full mutation | the mutation tool, judged by `ratchet` plugin `ratchet quality mutation-survivors` | 2 | `quality/mutation-register.toml` | `just mutation` |
| deep interface conformance | | 2 | | `just api-deep` |
| symbolic checking | | 2 | the recipe's `each` (seconds a target) and `cap` (seconds in total) | `just symbolic` |
| fuzzing | | 2 | the recipe's `each` (seconds a target) and `cap` (seconds in total) | `just fuzz` |
| end to end | | 2 | | `just e2e` |
| suite order-independent and repeatable | | 2 | | `just test-stability` |
| reproducible build | | 2 | | `just reproducible` |
| race and memory detectors | | 2 | | `just sanitizers` |
| performance budget | | off-ci | the Limits section below | `just perf` |
| dynamic security scan | | 2 | | `just dast` |
| active security scan | | 2 | | `just pentest` |
| load | | off-ci | the Limits section below | `just load` |
| telemetry arrives | `ratchet` plugin `ratchet telemetry-sink` around `ratchet ci with-service` | 2 | the Telemetry section below | `just telemetry-e2e` |
| no flag past its removal date | `ratchet` plugin `ratchet gate flags --expired` | 2 | `flags.toml` | `just flags-expired` |
| accessibility | | 2 | | `just a11y` |
| survives storage faults and aborted requests | | 2 | | `just storage-faults` |
| crash-consistent local persistence | | 2 | `ENOSPC`, torn-write, and truncated-prefix crash recovery | `just crash-persistence` |
| resists adversarial resource exhaustion | | 2 | | `just resource-bounds` |
| query plan holds at scale | | 2 | | `just query-plans` |
| formal verification | | 2 | the project-local verification skill | `just formal` |
| formal verification of concurrency | | 2 | the project-local verification skill | `just formal` |
| formal verification of untrusted input | | 2 | the project-local verification skill | `just formal` |
| formal verification of state | | 2 | the project-local verification skill | `just formal` |
| deterministic simulation | | 2 | seeded virtual clock and fault schedule (`SEED=` replay; `clock-skew-bug`, `simulated-partition-split`) | `just dst` |
| every gate bites | `ratchet` plugin `ratchet bite --self` and `ratchet bite` | 2 | `quality/bites.toml` | `just bite-all` |
| backup restores | | weekly | | `just restore-drill` |
| production answers | | weekly | | `just prod-probe` |

## What each gate reads

One bullet per tier 0 or tier 1 gate, keyed by the last word of its entry point: `- <gate>: <path>, <path>`. Each entry is a repository-relative file, directory or glob (`*`, `**`) that the gate's tool reads besides the code it judges. A change to a path in `tool-config` and in no other gate group proves the gates whose bullet matches it and every gate with no bullet. A path that no bullet matches proves every gate (ADR 0069). The conformance gate is red on an entry that matches no file, a bullet that names no gate, and an empty bullet.

## Triggers

Where each `code:<kind>` trigger of the Gates table finds its instances in this stack (ADR 0028). One row per kind that a question asked of this repository's application types names, and one per kind whose arrival reopens the architecture, whatever the types (ADR 0052); `skills/method/application-types.toml` in the `ratchet` plugin lists the kinds and what each means. `Paths` are comma-separated globs over tracked files. Without a `Pattern` each matching file is one instance; with one, each matching line is, and a literal `|` in it is written `\|`. For `untrusted-input`, write a content `Pattern` matching deserialization, schema/pattern validation, or external-byte decoding over the product paths rather than a speculative empty folder glob. A repository that never has the kind writes `none: <reason>`. The `triggers` gate counts instances at the merge base and at head, reads this table as the merge base holds it, and holds the rule that the change that brings a kind is free, in any number of files, and a later one that adds another instance while a row it owes is still `later:`, or while the architecture review its arrival reopened has not landed as a decision record, is red.

| Kind | Paths | Pattern |
| --- | --- | --- |
| <kind> | <globs of the tracked files that hold one, or `none: <reason>`> | <optional regex> |

## Life event signs

Which files of this project show that a life event has happened or is about to (ADR 0050), so the route can propose the event to its owner. The method knows no stack, so name this one's from what you know of the tools it chose: what a place that runs the project, or a store that keeps its records, leaves in a tree. `Paths` are comma-separated globs over tracked files, each in backticks, or `none: <reason>` when no file of this project marks the event. A sign only proposes; the owner declares the event on the `- Life events:` line. The `depended-on` event has signs of the method's own, which any project may hold. Its row adds the forge's: the files a maintainer writes there for strangers, such as issue templates or a funding file. Revisit the rows when the architecture or its tools change (`/ratchet:architecture`).

| Event | Paths |
| --- | --- |
| deployed | <globs of the tracked files that show where it runs, or `none: <reason>`> |
| irreplaceable-data | <globs of the tracked files that show where its records are kept, or `none: <reason>`> |
| depended-on | <globs of the forge's files a maintainer writes for strangers, or `none: <reason>`> |

## Install

Whether a fresh checkout must install the tools before a recipe runs one (ADR 0043). `merge` runs the gates in a new work tree and CI runs each in a new checkout, so a tool that is on disk only after an install is missing there unless a recipe installs it first. Say which case this stack is, from what you know of the tools you bound; the method names no package manager. Write ``- Install: `just install` ``, with the lockfile it is frozen to and the recipes that run a tool it provides, or `- Install: none: <reason>` and delete the two lines below when the tools arrive on demand. The `install` recipe names the lockfile, installs exactly what it says, and does nothing once that is installed. Each recipe listed depends on `install`, and each tier runs it before its gates start.

- Install: <`just install`, or `none: <reason>`>
- Lockfile: <the path of the file the install is frozen to>
- Needed by: <the recipes that run a tool the install provides, each in backticks>

## Dependencies

What `guard-diff` and the merge judge read to tell a change that only adds or raises dependencies from one that changes a gate (ADR 0044, ADR 0011). A manifest or a lockfile is a guard path. The method knows no manifest or lockfile format: name the files of this stack, from what you know of its tools, and write the entry point. What this section cannot read is not dependency-only, and goes to the owner.

- Manifests: <globs of the files that declare dependencies, each in backticks, or `none: <reason>`>
- Lockfiles: <globs of the files that record what they resolved to, each in backticks, or `none: <reason>`>
- Entry point: <`just dependencies`, or `none: <reason>`>
- Registries: <the `source` of each registry this project accepts that its lockfiles do not use yet, each in backticks, or `none`>

`just dependencies <dir>` reads the files under `<dir>`, each at its own path, as data. It does not run the project, install anything or reach the network, and it exits non-zero when it cannot read a file. It prints one record per line, fields separated by tabs, in the format below. The merge base's copy of the recipe reads the files at the merge base and at the head, so a change cannot rewrite what judges it.

| Record | Fields after the record name |
| --- | --- |
| `declared` | file, table, name, spec, origin |
| `locked` | file, scope, name, version, order, origin, source, integrity, sides |
| `rest` | file, digest |

- `declared`: one dependency a manifest asks for. `table` names the list it sits in, `spec` is its version requirement as the file writes it, and `origin` is `registry` when the spec fetches it from a registry by name and version range and `other` for any other means of fetching.
- `locked`: one resolved version of a package in a lockfile. `scope` names the inventory it belongs to (one name when the file has only one), `version` is as the file writes it, `order` is dot-separated non-negative integers that make the versions of one name sort the way its registry sorts them (a pre-release below its release), `origin` is `registry`, `direct` for a version fetched by other means, or `local` for a path inside the project, `source` is where it comes from and `integrity` the value that identifies its contents (a lockfile that holds none for a `registry` or `direct` version cannot be judged, and goes to the owner), empty only for `local`. `sides` is `many` when several versions of the name can be installed beside each other in the scope, and `one` when only one runs.
- `rest`: one line for each file given, with a digest of everything in it that can change what installs, less the dependency tables, the resolved packages and the package's own version: its settings, overrides, patches and the like. Two files with the same digest differ only in what the other records show.
- Print every record of every file under `<dir>`. Write names as the registry compares them, so two spellings of one name are one name.

## Image pins

Which files of this project name a container image to build from or run, and how a line of one writes it, so the `pins` gate can hold each image to a digest (ADR 0050). The method knows no container tool: name this stack's files and write the pattern from what you know of the format. `Files` are comma-separated globs over tracked files, each in backticks. `Reference` is one regular expression in backticks (a regular expression; a literal `|` in it is written `\|`) that each line of those files is searched with: group 1 is the image reference, which must carry a digest (`@<algorithm>:<hex>`), and an optional group 2 is a name the line gives to a stage that later lines may build from. Write the pattern so a line that names no external image does not match. A project that names no image in a file of its own writes one row, `none: <reason>`, in `Files`. The gate reads this section at the merge base, so a change cannot narrow what it checks; until it is filled no such file is read. Workflow files are always read.

| Files | Reference |
| --- | --- |
| <`globs` of the files that name an image, or `none: <reason>`> | <`regex`> |

## Suppressions

How the tools bound in the Gates table are told, in the code, to skip a finding, and which markers narrow a suite to the part somebody was looking at (ADR 0042). The method names none: list each directive of the tools this stack binds, from what you know of them, as one row per kind. `Pattern` is an extended regular expression in backticks (a literal `|` in it is written `\|`); the `suppressions` gate counts the lines it matches at the merge base and at head. `Rule` is `rises` (red when the count rose), `never` (red when a line matches at all) or `kept` (a directive that silences no gate, such as a script's interpreter line, a build constraint or a one-line licence identifier; it is not counted). A comment is allowed only on a line some kind of this table matches, whatever its rule, so list every directive this stack's files carry, not only those that silence a gate (ADR 0063). A licence whose header runs to several lines lists those lines as a `kept` kind. An optional `- Exclude:` bullet lists backticked relative globs of machine-generated files (for example codegen output that emits its own suppression headers) that `suppressions` skips; like the tables, the merge base's `- Exclude:` line governs a change, so a change cannot exclude its own suppressions. The merge base's table judges a change, so a change cannot loosen its own judge.

| Kind | Pattern | Rule |
| --- | --- | --- |
| <suppression kind> | <`pattern`> | rises |

Every Gates row whose question a directive can silence (the catalogue marks them `directives`; `skills/method/application-types.toml` in the `ratchet` plugin) and that is bound to a tool says here which kinds silence it, or `none: <reason>` when the tool has no such directive. The `conformance` gate is red while a bound row has no line, or names a kind the table above lacks.

| Question | Kinds |
| --- | --- |
| <question> | <`kind`, ... or `none: <reason>`> |

## Comments

A comment is allowed only where a tool reads it: a line a kind of the Suppressions table matches, with its reason on the same line. A doc comment is allowed only in a file of the Architecture section's published interface, while the binding declares `library`. Every other comment is a finding of the `comments` gate, and one that existed at adoption is owed in `quality/owed.toml` until it is gone (ADR 0063). A reason worth keeping goes into a test named for it, a type, a lint rule or a decision record, where a gate or a reviewer reads it.

The method knows no language, so the lister is yours to write, from what you know of this stack's file kinds. `just comments-list <file>...` reads the files as data and runs nothing. It prints one record per line a comment occupies, fields separated by tabs: path, line, kind (`comment` or `doc`) and the comment's text without its delimiters. It exits non-zero on a file it cannot read. The gate refuses a record whose text is not on the line it names. The lister is a guard path, so changing it is the owner's merge.

One row per kind of file. `Files` are globs over tracked files, each in backticks. `Comments` is `listed` where the lister reads them, or `none: <reason>` for code nobody writes by hand, such as generated code, vendored code or a fixture that reproduces outside input. Every tracked text file other than a Markdown document or a method-written `docs/features/<slug>/verdict.json` record matches a row, and the `conformance` gate is red on one that matches none.

| Files | Comments |
| --- | --- |
| <`globs` of one kind of file> | <`listed`, or `none: <reason>`> |

## Formal verification

The formal models, bounded-verifier harnesses, and theorem-prover proofs of this project's concurrent code, parsers, state machines, or unbounded mathematical cores, and the code they describe (ADR 0062, ADR 0111, ADR 0122 in the `ratchet` plugin). `/ratchet:safeguard` writes these lines when it binds the first model, and each round of its upkeep moves `- Synced:`. Until a `formal verification` row is bound they keep the placeholders. Route each invariant class to the right verifier family: bounded concurrency, state-machine, and protocol lifecycles to a temporal state-machine model checker; fixed-width bit, parser, and delegation properties to a bounded code verifier or symbolic harness; and unbounded algebraic, graph, or numerical invariants to an interactive theorem prover. Always verify the real code against the unmodified model or theorem — never only the abstract design or a couple of hand-picked happy paths: either run a bounded verifier directly over the mirrored code (with explicit postcondition assertions in every proof harness), drive every modeled action through exhaustive state-space or anti-fabrication trace conformance (dual-seed `SEED` vs `SEED_ALT` sensitivity, `required_actions` and `negative_actions` coverage, and rejected `negative_mutation` trace corruption), or execute a theorem-prover differential bridge against real production code with Tier 0 static bans on proof-escape/custom-axiom/unchecked-evaluation directives and a runtime axiom allowlist restricted to the prover's foundational axioms. Keep `formal/manifest.toml` as the authoritative registry audited in Tier 0 `just lint` (`formal/audit.py`) for zero orphan model, configuration, or proof files, exact bidirectional parity with `- Mirrors:`, ratchetable `min_states`/`min_depth` floors, static plantability of `formal/model-bites.toml` (which kills tautological specs in `just formal`), and `>= 1` `code-departs-from-model` bite per target in `quality/bites.toml`. The route reads the model as behind when a commit on the default branch that `- Synced:` cannot reach touches a `- Mirrors:` path. Every `- Model:` path — including `formal/manifest.toml`, `formal/model-bites.toml`, and the `formal/SKILL.md` honest-contract rubric — belongs in the `formal` group of `guards/manifest.toml`, so a change to the model is the owner's merge.

- Model: <globs of the models, their harness and the project-local skill, each in backticks>
- Mirrors: <globs of the code the models describe, each in backticks>
- Synced: <the default-branch commit the last round checked the model against>

## Documents

Every tracked Markdown file has a kind, which says how long it lives and whether the prune pass may cut it (ADR 0064, ADR 0065). The method's kinds come first, in the `ratchet` plugin's `skills/method/application-types.toml`. This table adds this project's own, written at adoption from the harness and the forge chosen there: the harness's instruction files, the forge's templates, and the project's own pages. Each lives as long as the project. `Prune` is `never`, or `pass` with the headings the pass keeps. The first kind that matches a file wins, the method's before these. The `conformance` gate is red on a tracked Markdown file that no kind matches.

| Kind | Paths | Prune |
| --- | --- | --- |
| <kind> | <`globs` of its files> | <`never`, or `pass` keeping <`## heading`, ...>> |

- Prune after: 10

`- Prune after:` is the number of merges to the default branch after which a pages pass is due, if a prunable page also cites a path that changed after it (ADR 0065).

## Absolute paths

<The paths held at 100% line and branch coverage with no exclusion: the gate tools always, plus whatever the owner declares pure.>

## Tests

<The test frameworks and directories every role writes tests with, chosen and installed at adoption so the first feature has nothing to install: the test runner and its configuration file; the property-testing library, or `built in` where the runner has one; the recorded-output facility for expect tests, or `built in` where the runner has one; where unit, property and expect tests live and how their files and recorded outputs are named. The `unit, property and fitness tests` row stays `later: code:source` until the first module of logic arrives: no gate runs these tests until then, each role runs its own with `just test-files <file>...`, and `/ratchet:safeguard` binds the row to what this section names.>

- Recorded-output facility: <the expect or snapshot-testing library, or `built in` where the test runner includes one>

### Suites

One row per suite (ADR 0073, ADR 0121): its name, the gate of the Gates table that runs it whole, the globs of its test files, and how to run given files of it. Register executable acceptance and qualification specs (such as `.feature` files and BDD step definitions) as a suite row so `just tests-changed` executes modified scenarios live rather than relying on static regex or parity checks alone. `just tests-changed` runs the test files a change adds or edits in each suite whose gate sits in a later tier, or in every suite where none does, and `just tests-changed all` runs them in every suite, for the inner loop. `Run files` is the entry point of the suite taking paths as arguments, in the environment and with the build the gate itself has (`just <recipe>`), or `none: <reason>` for a suite that cannot run by file. A test file belongs to one suite: a file that two rows match is a conformance finding. A project with no tests yet writes one row, `none: <reason>`, in `Suite`.

| Suite | Gate | Files | Run files |
| --- | --- | --- | --- |
| <suite name> | <`just <gate>`, the entry point that runs the whole suite> | <`globs` of its test files> | <`just <recipe>` taking the files as arguments, or `none: <reason>`> |

### Impact triggers

Optional (ADR 0096): when a change edits shared files (such as shell, layout, router, or middleware) without editing test files, `just tests-changed` runs every tracked test file matching `Tests` for that declared `Suite` (or reports with `none: <reason>` when the suite cannot run by file). Leave the placeholder row or write `none: <reason>` when no shared source needs impact selection.

| Sources | Suite | Tests |
| --- | --- | --- |
| <`globs` of shared sources, or `none: <reason>`> | <suite name> | <`globs` of tests> |

## Test paths

What the change-size gate reads to exempt tests from product complexity metrics and exclude declared generated artefacts (ADR 0045, ADR 0104, ADR 0124): `[ceilings.change]` holds soft autonomous escalation ceilings (`decision_points` added branching decision points without penalizing error-propagation `?`, optional `cognitive_delta` nesting-weighted control-flow delta, optional `halstead_bugs_delta` `Volume / 3000.0` delivered-bug delta, and `architecture_parts` distinct declared `## Architecture` parts touched). `change-size` never gates or splits on raw line or file counts; once `- Life events:` declares `deployed`, changes past an escalation ceiling warn and route to `merge: owner` (`size`), while net-negative refactors and pre-`deployed` builds are exempt. Whole-file `## Recorded outputs` rows, method records, lockfiles, snapshots, and the owed ledger are excluded automatically. The method knows no stack, so name the files of this one from what you know of its tools. The gate reads this section at the merge base, so a change cannot widen what it exempts; until `- Tests:` is filled every added line counts as product.

- Tests: <globs of every file that is a test, a fixture or test support, the critique directory included, each in backticks, or `none: <reason>`>
- Generated: <globs of machine-generated product files such as schemas or generated clients, each in backticks, or `none: <reason>`; leave this placeholder while none is>

## Critique tests

<The one flat directory the pipeline's critic keeps its tests in, apart from the unit tests, with the file name pattern: `tests/critique/<slug>.<layer>.critique.test.<ext>`, one file per layer a feature touches. A critique file is organised by feature, not by module, and often reaches past one unit, so it never sits beside the code. The test runner's configuration must include this directory.>

## Recorded outputs

Where expect tests keep recorded outputs (files or inline snapshots) beside the tests, never under `quality/**` (ADR 0092). `Paths` are comma-separated globs over tracked files, each in backticks, or `none: <reason>` where no separate recorded-output files or inline patterns exist. `Pattern` is an optional regular expression (a regular expression; a literal `|` is written `\|`) matching an inline recorded-output line inside a test file; leave it empty when every matching file is a recorded output on its own. Once `- Life events:` declares `depended-on`, altering a recorded output that existed at the merge base sends the merge to the owner (`expect-output`), read from this table at the merge base.

| Paths | Pattern |
| --- | --- |
| <`globs` of recorded outputs, or `none: <reason>`> | <optional regex> |

## Limits

<The ceilings the gates hold, per path group where they differ: strict Tier 0 structural limits on cognitive and cyclomatic complexity, nesting depth, module cohesion (`LCOM4 <= 1` or bounded connected components), efferent coupling (`Ce` / fan-out), and parameter count replacing hard raw function-length and file-length cliffs, single-caller cross-file pass-through wrapper checks in `deadcode`, diff-scoped zero-new-clones (35-50+ tokens) over product code with `## Test paths` exempt from duplication checks, and the Tier 1 hotspot complexity ratchet blocking complexity increases on existing high-churn/high-complexity files (ADR 0108, ADR 0120, ADR 0124, ADR 0126); soft complexity-weighted and architectural-breadth `change-size` escalation (`merge: owner`) once `deployed`; performance (latency, allocation, bundle size); load (the arrival rate the `load` gate drives, the percentile latency and the error rate it must hold, the concurrency and seconds of the `load-smoke`). Split complex functions and mixed-responsibility modules rather than raising structural limits, and prefer cohesive deep modules over shallow spillover files.>

## Telemetry

<The signals every entry point emits and where they go: the telemetry library this stack uses and the one module that starts it (initializing providers lazily on first use rather than spawning background threads at module import time); the seam through which every route, job and command is registered, so none can be added uninstrumented; the attributes a span must carry (the route template, the outcome, never a secret or a personal identifier); the metrics and the log fields; the exporter and the collector the end-to-end environment runs. A feature's spec names the signal that shows each criterion working in production.>

## Feature flags

<The registry is `flags.toml`. Name the one module through which a flag is read (a feature-flag library behind it, if the stack has one), the override it honours so the `flag-states` gate can force a flag off and on and the gates that request routes can boot with every flag due for removal on (an environment variable that lists the flags to force), and who may turn a flag on in production. Once the project is `deployed`, new behaviour ships behind a flag that defaults to off; before then, follow what the owner answered for each behaviour on its ticket or spec. A spec that ships no flag says why.>

## Speed

How this repository stays fast, from the first commit (the Speed section of `skills/method/tiers.md` in the `ratchet` plugin). One line per concept, each saying how this stack meets it; the conformance gate is red while a line is missing or unfilled. The `Shards` line holds a whole number and nothing else: the CI workflows read it and run each long gate as that many jobs, so adding runners is this one number (optional `- Bite shards: N`, `- Mutation shards: N`, `- Mutation sharding: file|mutant`, and `- Stability shards: N` lines cap individual gates or file-sharded mutation runs).

The `justfile`'s `serial` and `alone` variables say which gates never run at once and which run with nothing beside them, and the bite proof reads them from the recipes as `ratchet check` does (ADR 0086). The `Apart`, `Alone` and `Wide` lines add to them, for a gate a recipe cannot pass as plain text: each code span of `Apart` is a group of gates that never run at once, such as two that write one file or bind one port; `Alone` names the gates that run with nothing beside them, such as one that judges elapsed time; `Wide` names the gates that are themselves parallel, which a tier run tells their share of its jobs in `RATCHET_JOBS`. Every runner keeps everything the recipes and these lines say. Each proof lane is told its share of the cores in `RATCHET_JOBS`, and an `Alone` gate the whole of it. CI runs tier 1 as the jobs the `justfile`'s `tier1_jobs` names: the proof `bite` alone, alone each gate with a reason the conformance check can read (its own seconds ceiling, a place in `tier1_sharded`, a step the workflow sets up for it alone, or a code span of the `Own jobs` line), and `rest`, every other gate. Each gate of a group job is held to its own ceiling and the tier's by its own seconds.

- Parallel: <how the suite uses every core on a developer's machine and in CI, what keeps the tests isolated enough for that, and how the suite takes its worker count from `RATCHET_JOBS` when a runner sets it>
- Apart: <each group of gates that never run at once and that no recipe passes as `--serial`, as a code span; leave this placeholder while none is>
- Alone: <each gate that runs with nothing beside it and that no recipe passes as `--alone`, as a code span; leave this placeholder while none is>
- Wide: <each gate that is itself parallel, such as the suite, as a code span; leave this placeholder while none is>
- Own jobs: <each tier 1 gate that runs in a CI job of its own for a reason no ceiling, shard count or workflow step shows, as a code span, with the reason; leave this placeholder while none is>
- One pipeline: <CI calls the entry points above and nothing else, so a red job is reproduced by its one command; or the pipeline engine that runs the same definition in both places>
- Shards: 1
- Cache: <the lockfiles and tool configs each CI cache is keyed on, the tool caches it restores, and the caches the tools keep locally>
- Local caches: <each path a tool keeps its local cache in, as a code span; leave this placeholder while no tool keeps one>
- Build: <gate `build`; caches `path`, ...; cold Ns; warm Ns; reuse moved | shared `ENV=dir` | none: reason; consumers `smoke`, ...; env `KEY=value`, ...; leave this placeholder while no gate builds>
- Profile: <each slow gate's profiling command as `gate: command` in backticks, using the tool's own timing flag; leave this placeholder while none is>
- Incremental: <the mutation tool's incremental mode: the option that has a local run reuse the last run's results and test only the mutants whose code or tests changed, which the `justfile`'s `mutation_incremental` holds and CI leaves out; or `none: <reason>` where the tool has none>
- Affected only: <what a pull request does not run: the changed-code gates, the later-tier suites past the test files the change adds or edits (`tests-changed` runs those, and `test-stability-changed` shuffles changed test files), the path filters, the affected-only tool of a monorepo; the default branch runs everything; optional `- Pages lane: none: <reason>` or `- Pages exclude: <globs>` bullets control the fail-closed pages lane (ADR 0103)>
- Ceilings: <`quality/thresholds.toml` `[ceilings.seconds]`, per-gate ceilings set by `just budget <gate> --set` from five or more green runs (up to the last ten) at 1.25 times the slowest run rounded up and only lowered since, reporting before tier 2 and blocking only in tier 2; the seconds one gate may take before it is sharded>
- Benchmark runner: <dedicated hardware runner if `perf` or `load` runs in tier 2, or `none: <reason>`; leave this placeholder while `perf` and `load` stay in `## Off-CI suites`>

## Shared reports

A report that more than one gate reads is produced once for each run (ADR 0071). One row per report: the recipe that produces it, the paths it writes, the recipes that read it, and the reader that judges a failed run. When the run that produced the report failed, every reader is red, and each reader but the judge says in one line that the judge's gate names the failure. A reader never opens a path itself: it runs `ratchet ci report <report>`, which prints the paths. Take out of Readers any gate this stack's tools cannot answer from the files the producer writes, and bind that gate to run its own command: conformance holds every reader to `ratchet ci report`, so a reader is only a gate that can be one. The judge stays a reader. A report left with fewer than two readers is not shared, and its Report cell says `none: <reason>`. With no report shared, the Report cell says `none: <reason>`.

| Report | Producer | Paths | Readers | Judged by |
| --- | --- | --- | --- | --- |
| `suite` | `just suite-report` | <`path` of the coverage report, Cobertura or LCOV>, <`path` of the test results, JUnit XML> | `just test`, `just coverage`, `just diff-coverage`, `just test-counts` | `just test` |

## Off-CI suites

Automated suites served through the task runner that must never run inside shared CI workflows (`ci.yml` or `deep.yml`, ADR 0123): production-volume and scale benchmarks, wall-clock latency or throughput SLAs (`just perf`, `just load`), soak, stress, or chaos tests, and dedicated-hardware or live external suites. Every row names a recipe defined in the `justfile` (so it stays one-command runnable locally or on dedicated hardware), why shared CI runners cannot judge it, and how the CI test runner excludes it (such as `#[ignore]`, a separate directory, or a runner marker). `conformance` fails if any listed recipe appears in a CI tier list or workflow. A repository with no off-CI suites yet writes one row, `none: <reason>`, in `Suite`.

| Suite | Entry point | Why off-CI | Excluded from CI by |
| --- | --- | --- | --- |
| <suite name> | <`just <recipe>`> | <why shared CI runners cannot judge it> | <how CI test discovery excludes it> |

## Weekly and advisory

`just audit-all`, `just licenses`, `just drift`, `just load-soak`, `just restore-drill` and `just prod-probe` run weekly as `just weekly`, from the `weekly` workflow or, with no forge, from the machine's scheduler, and block nothing; a red run opens or updates one issue, and a finding gets its own pull request. `just reports` prints hotspots, coupling, cohesion and complexity. They inform and never gate.

## Tool versions

<Where versions are pinned: lockfiles, and the checksum-pinned binaries outside them.>
