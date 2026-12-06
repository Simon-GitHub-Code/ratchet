# Verifiable shape

Read this before you shape code the gates judge. It holds only the rules that exist so the gates can see the code, and each one has a gate in the binding.

Design and testing belong to the other plugins:

- `mattpocock-skills:codebase-design` for modules, seams and adapters;
- `mattpocock-skills:tdd` for the loop and the seams under test.

## The rules

- **Logic where every verifier reaches.** A decorated, wrapped or generated function is one call to a plain function with the same parameters. Logic inside a wrapper escapes the mutation tool while the coverage report still calls it covered. A fitness test enforces the shape.
- **Declared parts are checked.** The parts the binding's `## Architecture` section declares have a tool checking the dependency direction and a fitness test checking it again, so a violation cannot hide behind import-time side effects. Every part is internally acyclic (`intra-part-cycle` bite), and when `## Architecture` declares a `- Composition root:`, only that hub constructs concrete adapters (`adapter-wired-outside-root` bite; ADR 0107). Auxiliary binaries, examples, and scripts that wire adapters or read settings must either call the declared composition root and settings reader or be declared beside them rather than sitting outside scan roots. A path declared pure has no I/O, clock, randomness or environment, and is an absolute path.
- **No unchecked type escapes, panic backdoors, or silent catches.** Under every stakes profile, strict static checking forbids unchecked dynamic types, unchecked casts, unguarded unwraps, and unreachable/abort escape hatches in product code (`type-escape` bite). Empty error-handling blocks are forbidden everywhere, untyped catch-and-swallow is forbidden outside an I/O adapter boundary, and collapsing a failure result into a zero or sentinel default inside pure domain or invariant code is forbidden (never trade fail-closed error propagation for a silent fallback value to dodge an unwrap ban or coverage branch); explicit error-to-domain-result mapping at an I/O adapter boundary is permitted when backed by a dependency-fault test (`silent-catch` bite; ADR 0107).
- **Absolute paths.** The gate tools, and every path the binding declares pure, are held at 100% line and branch coverage by the coverage tool itself, with no exclusion reaching them and `--check-unrecorded` enabled so unmeasured files or dead absolute path globs fail red instead of passing vacuously.
- **Complexity-first limits, runaway line guards, tests exempt from line cliffs.** Hard Tier 0 limits target **function-level cognitive/cyclomatic complexity and nesting depth**, paired with deep-module cohesion rather than tight line cliffs that incentivize line golfing or single-caller spillover helpers (ADR 0108, ADR 0120). Keep product function length (~100–120 lines in formatted typed stacks) and product per-file length (~1,200–1,500 lines) as generous runaway guards, and exempt test functions and test files from function-length and per-file line caps so integration tests remain readable end-to-end. Include repo-owned gate scripts in the limits scan rather than leaving them outside it. Split complex functions rather than raising a complexity limit.
- **A red test stays red.** A test that cannot pass becomes a finding. A test that must change carries, in the pull request, the criticism of the test that justifies the change.
- **Suppressions and policy constants are cited.** A tool directive names its rule and a reason. A constant that enforces a rule in a fitness test names the ADR that holds it, and a fitness test checks that the cited ADR exists.
- **Generated artefacts are committed**, and a gate regenerates them and diffs.
- **A dependency is a decision**, stated in the pull request, or in an ADR when it shapes the architecture. Tool versions come from lockfiles. A binary outside them is pinned by version and checksum.
- **One reviewed change at a time, and the merge judge decides who merges it.** The binding names the branch flow and the commit convention.
