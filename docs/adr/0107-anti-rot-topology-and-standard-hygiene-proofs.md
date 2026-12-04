---
status: accepted
---
# Anti-rot topology gates and standard-stakes hygiene proofs

Amends ADR 0037, ADR 0049, and ADR 0101.

Empirical audits of six Ratchet-adopted repositories showed that layer-direction checks alone (`Part A may depend on Part B`) prevent cross-layer violations while still permitting rapid intra-layer structural decay within weeks:

1. **Intra-part cycles and sibling coupling:** repositories with coarse parts accumulated circular imports and cross-adapter bleed while `dependency direction` stayed green, forcing multi-PR architectural overhauls.
2. **Duplicated adapter wiring:** without a declared composition root, multiple entrypoints independently constructed concrete adapters and port bundles—legal under `entrypoints -> adapters`, yet creating widespread wiring duplication.
3. **Horizontal folder shredding:** defaulting `/ratchet:adopt` to four flat horizontal layers (`core`, `app`, `adapters`, `entrypoints`) split every feature across four folders and drove central protocol files into high-churn bottlenecks.
4. **Standard-stakes type-escape and silent-catch leaks:** repositories under `high-consequence` stakes eliminated unchecked type escapes and bare catch blocks, while `standard`-stakes repositories still leaked untyped dynamic escapes and silent `catch`/`except` blocks.

## Decision

1. **Require `- Composition root:` in `## Architecture`.** `scripts/architecture.py` and `conformance.py` (`check_topology`) require every `## Architecture` section to declare `- Composition root: <backticked globs of the sole wiring hub>` or `- Composition root: none: <reason>` (for example, a pure library with no concrete adapter wiring).
2. **Require topology bite proofs on `dependency direction`.**
   - `intra-part-cycle` (always required when `dependency direction` is bound): a `[[bite]]` proving the gate catches a circular import between two modules inside the same declared part.
   - `adapter-wired-outside-root` (required when `dependency direction` is bound and `- Composition root:` declares a path rather than `none:`): a `[[bite]]` proving the gate or fitness suite catches a concrete adapter constructed outside the declared composition root.
3. **Require standard-stakes floor hygiene proofs.** Promote two proofs to the `standard`-stakes Tier 0 floor (`skills/method/application-types.toml` and `check_floor_proofs`):
   - `type-escape` on `strict types`: a `[[bite]]` proving an unchecked dynamic type, unchecked cast, unguarded unwrap, or unreachable/abort escape hatch in product code fails the gate.
   - `silent-catch` on `lint, near-all rules`: a `[[bite]]` proving an empty error-handling block anywhere, an untyped catch-and-swallow inside core/domain logic, or collapsing a failure result into a zero or sentinel default inside pure domain or invariant code fails the gate. Explicit error-to-domain-result mapping at I/O adapter boundaries remains permitted when backed by a dependency-fault test.
   - **No vacuous absolute coverage:** `check_floor_proofs` requires `--check-unrecorded` whenever a `justfile`'s `coverage` recipe invokes `scripts/coverage_groups.py` on a project with `absolute = true` coverage groups, and `coverage_groups.py --check-unrecorded` rejects stale `absolute = true` groups matching no tracked files on disk.
   - **No speculative empty-folder `untrusted-input` triggers:** `check_triggers` rejects an `untrusted-input` row with no `Pattern` whose `Paths` match no tracked file while `entry-point` is already active, requiring a content `Pattern` matching deserialization, schema/pattern validation, or external-byte decoding across product paths.
4. **Default `/ratchet:adopt` architecture proposals to vertical feature packages.** `skills/method/architecture.md` and `skills/adopt/SKILL.md` recommend a thin pure shared `kernel`, a shared `platform` layer, vertical domain packages (`domains/*`) with acyclic boundaries, and one declared composition root (`runtime`), rather than flat horizontal layer folders, whenever a project has more than one feature area.
5. **Non-oweable on upgrade (amends ADR 0037).** Add `topology` and `floor_proofs` to `owed.NEVER` in `scripts/owed.py` so existing repositories upgrading to this release see these findings red immediately instead of parking them in `quality/owed.toml`.

## Refutation criterion

This decision is wrong if:
- a bound `dependency direction` gate passes with an intra-part cycle or with adapter construction outside a declared composition root,
- a `standard`-stakes repository with bound `strict types` and `lint, near-all rules` passes conformance without proving `type-escape` and `silent-catch`,
- `upgrade.py` writes `topology` or `floor_proofs` findings into `quality/owed.toml` instead of keeping them red, or
- legitimate I/O adapter boundary mappers backed by dependency-fault tests are blocked without a clean way to express the boundary rule.

## Considered options

- **Excuse the new topology and hygiene findings in `quality/owed.toml` on upgrade (ADR 0037 default).** Rejected: the owner explicitly wants all existing repositories to adopt intra-part acyclicity, composition-root enforcement, and standard-stakes hygiene immediately on upgrade rather than accumulating silent debt.
- **Keep type-escape and silent-catch bans restricted to `high-consequence` stakes.** Rejected: real `standard`-stakes repositories accumulated dozens of unchecked type escapes and broad catch blocks while `high-consequence` repositories stayed at zero.
- **Add a new separate gate row in `## Gates` for composition-root wiring.** Rejected: composition-root enforcement belongs directly under `dependency direction` / `## Architecture` rather than inflating the gate matrix with a redundant row.
