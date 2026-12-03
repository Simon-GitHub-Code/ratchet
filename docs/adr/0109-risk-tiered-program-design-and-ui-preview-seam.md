---
status: accepted
---
# Risk-tiered Program Design checkpoint and stack-neutral UI-preview seam

Extends ADR 0034, ADR 0036, and ADR 0105.

Even with sound product specs and macro architecture layers, jumping straight from a ticket into a multi-agent implementation run leaves internal code shape—new modules, call stacks, and internal type signatures—implicit until code review, when rework is most expensive. Meanwhile, `ADR 0105` visual verification screenshots remain discarded in temp space rather than wired into optional local UI-preview tools.

## Decision

1. **Structured `programDesign` in `SPEC_SCHEMA`.** `workflows/pipeline.js` (`SPEC_SCHEMA` and `specPrompt`) requires the Spec role to return `programDesign`:
   - `fileTreeDiff`: array of concise `+`/`~`/`-` path lines showing files added, modified, or removed;
   - `callStackDiff`: array of concise indented pseudocode lines showing control-flow / call-stack changes;
   - `keySignatures`: array of key internal types and function signatures introduced or changed;
   - `addsNewSeam` (`boolean`), `spansMultipleParts` (`boolean`), `touchesHighConsequenceCore` (`boolean`).
   `docs/features/<slug>/spec.md` records these views under `## Design`, and `Review` Axis F audits the built diff against them.
2. **Risk-tiered Program Design pause before `Implement`.** When a ticket has not already recorded owner design approval (an `args.designApproved` flag set from `## Answers` / `## Design` on the ticket), `workflows/pipeline.js` stops after Ticket Check with `verdict: "blocked"` and `designApprovalRequired: true` whenever any high-leverage condition holds:
   - `programDesign.addsNewSeam` is `true`,
   - `programDesign.spansMultipleParts` is `true` or `layersTouched.length >= 2`,
   - `programDesign.touchesHighConsequenceCore` is `true`, or
   - estimated product lines exceed the autonomous `product_lines` ceiling.
   Small, single-part contained slices auto-proceed without pausing, preserving drain throughput. Because terminal interfaces render plain text natively, the Spec card uses lightweight text diffs (file-tree diff, call-stack diff, signatures) rather than heavy diagrams.
3. **Optional stack-neutral `ui-preview` convenience seam.** `skills/adopt/templates/docs/process/binding.md` (`## Entry points` conveniences table) adds an optional `ui-preview` entry point (default `none: no preview notifier configured`). When bound in a repository, `Implement` / the orchestrator invokes it on `touchesUI: true` changes (and `conjecture` / `Spec` may invoke it for pre-code visual mockups or rendered diagrams), and records the sent preview reference in `visualVerification.preview` and the pull request body so external notification tools can surface it directly.

## Refutation criterion

This decision is wrong if:
- small, single-part slices without new seams are unnecessarily paused for design approval,
- a high-leverage change (new seam, multi-part, or core) bypasses the Program Design checkpoint when `designApproved` is false, or
- the optional `ui-preview` convenience forces any specific local script, messenger, or tool name into the stack-neutral plugin.

## Considered options

- **Always pause for Program Design on every ticket.** Rejected: small contained slices would suffer unnecessary drain stops and ceremony fatigue.
- **Never pause mid-pipeline; only show Program Design during `/ratchet:conjecture`.** Rejected: `/ratchet:conjecture` runs before the Spec role inspects the exact code paths and seams; risk-tiered pausing after Spec catches concrete file/call-stack mismatches right before implementation.
- **Hardcode a specific local preview notifier in the plugin.** Rejected: violates ADR 0042 (stack-neutral plugin); an optional convenience entry point in `binding.md` keeps local tools cleanly outside the plugin.
