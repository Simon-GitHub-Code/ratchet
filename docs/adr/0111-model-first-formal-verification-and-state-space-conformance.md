---
status: accepted
---
# Model-first formal verification and exhaustive state-space conformance

Amends ADR 0062 and ADR 0109.

Under ADR 0062, formal verification arrived retroactively: a repository shipped its first state machine, concurrency protocol, or untrusted-input parser first, and `/ratchet:safeguard` wrote a formal model afterward. Subsequent changes to mirrored code then landed without updating the model in the same change, leaving `- Synced:` behind and allowing conformance harnesses to settle for a handful of sampled traces rather than exercising the full reachable state space of the verified model against the real implementation.

## Decision

1. **Model-first flag on `programDesign` (`touchesFormalModel`).** `SPEC_SCHEMA.properties.programDesign` in `workflows/pipeline.js` adds required boolean `touchesFormalModel` (`true` when the ticket introduces or modifies a `state-machine`, `concurrency`, or `untrusted-input` unit, or edits any file matched by `## Formal verification` `- Mirrors:`).
2. **Program Design checkpoint before `Implement`.** Setting `programDesign.touchesFormalModel: true` triggers the Program Design approval pause before `Implement` (`designApprovalRequired: true`), so the owner reviews the state space, transitions, invariants, and code shape before implementation begins.
3. **Model-first implementation sequence.** When `touchesFormalModel` is `true`, `Implement` works in three strict steps:
   - **Model first:** write or update the formal model (states, enabled actions, transitions, and safety/liveness invariants) and run the model checker to zero counterexamples before writing or changing production code.
   - **Code second:** implement or update the production code so every guard, transition, and post-state matches the verified model.
   - **Full bounded state-space conformance third:** build or extend the conformance harness inside `just formal` so it enumerates the model's full bounded reachable state space (every reachable state and every enabled transition from the verified model) and drives the real production implementation through that entire state space, asserting post-state, return outcome, and invariant equivalence on every step. Only when full enumeration exceeds the gate's time budget may the harness fall back to high-budget property or seeded trace conformance, recording the bound and reason.
4. **Guard-path alignment.** Because `- Model:` paths remain protected under the `formal` guard group in `guards/manifest.toml`, any feature branch that updates an existing formal model alongside its code automatically routes to `merge: owner`, letting the owner review model, state-space harness, and code together in one coherent merge instead of letting `- Synced:` lag behind.
5. **Strengthen `/ratchet:safeguard` and `code-departs-from-model`.** `skills/safeguard/SKILL.md` and `skills/method/application-types.toml` specify exhaustive bounded reachable state-space conformance as the default conformance bar, and Review Axis F in `workflows/pipeline.js` audits model-first ordering and state-space conformance coverage on every `touchesFormalModel` change.

## Refutation criterion

This decision is wrong if:
- a ticket setting `programDesign.touchesFormalModel: true` proceeds to `Implement` without Program Design approval or fails to instruct model-first authoring and exhaustive state-space conformance,
- a `just formal` harness passes when a reachable transition or post-state in mirrored production code diverges from the verified model, or
- exhaustive bounded state-space enumeration regularly exceeds Tier 2 time ceilings on small bounded models where high-budget trace sampling would have caught the same divergences faster.

## Considered options

- **Keep retroactive formal modeling after code lands (ADR 0062 as written).** Rejected: writing models after code encourages models that ratify bugs already in the code, lets `- Synced:` lag across multiple merges, and leaves subtle state-space corner cases uncovered until late upkeep rounds.
- **Make `formal_model.behind` a Tier 1 PR-blocking red gate.** Rejected: ADR 0062 deliberately keeps upkeep non-red on unrelated PRs so Tier 2 model checking does not block ordinary commits and so the formal state machine of `route.py` stays consistent; making `touchesFormalModel` model-first inside the feature pipeline closes the drift at authoring time instead.
