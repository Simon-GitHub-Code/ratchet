---
status: accepted
---
# High-consequence critic promotion, live acceptance-spec execution, and Cross-Boundary Interaction Rubric

Amends ADR 0101 and ADR 0102.

Production audits of `high-consequence` changes exposed six real defects that passed 100% line and branch coverage and 100% mutation testing. Coverage and mutation testing only judge code that exists: they cannot flag a missing predicate, a missing ownership check on a nested reference, an omitted transaction boundary, a combined-fault interaction that unit tests only exercised separately, or an acceptance scenario whose static linter passed without executing the scenario live:

1. **Combined fault modes in one payload or request.** Sending a parse/format error alongside a semantic or reference error in the same payload caused early-exit or partial-validation behaviour that dropped errors or failed to reject atomically, while unit tests covered parse faults and semantic faults only in isolation.
2. **Temporal and bitemporal monotonicity and omitted predicates.** Queries omitted intra-day `asOf` cutoffs or compared request-level timestamps instead of row-level timestamps; fixtures spaced across whole days achieved 100% coverage and killed every mutant on the predicates that existed without revealing the omitted predicate.
3. **Multi-transaction and cross-boundary atomicity.** Orchestration spanning sequential transactions (Tx 1, Tx 2, Tx 3) left Tx 1 committed as an orphan when Tx 2 or Tx 3 failed, even though every written error branch in each individual transaction was covered and mutated.
4. **Object-level and sub-tenant scope on writes and nested references.** Top-level tenant row-level security passed every cross-tenant test while writes or nested foreign-key references crossed sub-tenant or object ownership boundaries because no object-level scope predicate was written.
5. **Static regex or parity linters accepted in place of live acceptance execution.** A static linter checked that `.feature` or BDD steps matched registered step definitions without executing the modified scenarios live, letting broken or unexercised qualification specs pass Tier 1 green.
6. **High-consequence repositories building core code without the adversarial critic.** Because `scripts/feature_preflight.py` enabled `critic` only when `- Life events:` declared `depended-on`, greenfield `high-consequence` repositories skipped the critic and its fix loop while authoring the core domain, storage, and boundary code where these five defect classes arise.

## Decision

1. **Promote `critic` ON for `high-consequence` repositories before `depended-on`.** Update `scripts/feature_preflight.py` (and `scripts/drain.py`'s agent budget) so `report.critic` is `True` whenever `- Life events:` declares `depended-on` **or** `- Stakes:` declares `high-consequence`. `report.critic_reason` states explicitly whether `depended-on`, `- Stakes: high-consequence`, or neither (standard stakes with no `depended-on` life event) decided the flag.
2. **Require live execution of executable acceptance and qualification specs.** Update `skills/method/tiers.md` and `skills/adopt/templates/docs/process/binding.md` (`### Suites` and `## Gates`) so executable acceptance and qualification specs (`.feature` files and BDD step definitions) are registered in `## Tests` -> `### Suites`. `just tests-changed` then executes modified scenarios live instead of accepting static regex or parity checks alone.
3. **Adopt the 5-class Cross-Boundary Interaction Rubric for `critic` and `review`.** Document the rubric in `skills/method/pipeline.md`, reference it in `skills/feature/SKILL.md`, and embed it in the `critic` and `review` prompts of `workflows/pipeline.js`:
   1. **Combined fault modes in one payload or request** (parse errors paired with semantic or reference errors together).
   2. **Temporal and bitemporal monotonicity and omitted predicates** (intra-day `asOf` cutoffs, row-level versus request-level timestamps, omitted filter predicates).
   3. **Multi-transaction and cross-boundary atomicity** (failure in Tx 2 or Tx 3 must not leave Tx 1 committed orphans).
   4. **Object-level and sub-tenant scope on every write AND nested references** (not just top-level tenant RLS).
   5. **Live execution of every touched acceptance or qualification spec** (never accept static regex or parity linters as proof a new or modified scenario passes).

## Refutation criterion

This decision is wrong if:

- running the critic on `high-consequence` repositories before `depended-on` produces only low-value noise rather than catching cross-boundary, temporal, atomicity, or scope defects before merge, or
- registering executable acceptance and qualification specs in `### Suites` breaks Tier 1 latency budgets instead of catching broken scenarios that static parity checks missed.

## Considered options

- **Keep `critic` gated solely on `life:depended-on` and rely on higher coverage or mutation scores.** Rejected: 100% line/branch coverage and 100% mutation kill rates already passed on all six defects because coverage and mutants cannot detect code that was never written or interactions tested only in isolation.
- **Add separate stack-specific static linters for each of the five defect classes.** Rejected: Ratchet stays stack-agnostic, and missing predicates, multi-transaction orphan writes, and nested object-scope omissions depend on domain semantics that require an adversarial critic and live scenario execution alongside deterministic gates.
