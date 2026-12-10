---
name: method
description: The Ratchet method says what must be true before a merge. Load when AGENTS.md names it, a gate goes red, an edit or command is denied, a threshold, guard path or dispute is in play, a binding or tier is being written, or a feature ticket is agent-ready.
---

# The Ratchet method

Every change is a **conjecture** that **stands** only while no **criticism** of it is **open**. Deterministic **gates** run in **tiers**, only **ratchet** tighter, and record every exception in writing.

Ratchet works **standalone** with zero required dependencies and optionally composes with installed companions (`mattpocock-skills`, `pstack`, `impeccable`) via `scripts/companions.py`; Ratchet wins on merge safety. Read [contract.md](contract.md) for composition precedence, vocabulary, and all eleven commitments.

## The stance

Work as a critical rationalist: every claim is a conjecture, and green means unrefuted so far.

- Gates, thresholds, and ceilings never loosen; guard paths belong to the owner.
- Treat a denied edit or wrong gate as a written dispute, never a workaround.
- Name an alternative before fixing; prove every fix with real runs and report what ran.
- Ask the owner only an unsettled product question, all in one message; list reversible choices under **Assumed**.
- Watch non-draft PR CI to completion. Details: `skills/method/SKILL.md`.

## Topic references

Load only the page your current step needs:

| When you need | Read |
| --- | --- |
| Method vocabulary, eleven commitments, companion precedence and `tdd` tie-breaker | [contract.md](contract.md) |
| Session startup, making a change, `check-push`, features, ADRs, and branch playbooks (red gates, `change-size`, loop budget, flags, mutants) | [working.md](working.md) |
| Merge rule six words, full critical-rationalist stance, and product-question / **Assumed** rules | [epistemology.md](epistemology.md) |
| Tiers, gate questions, application types, triggers, speed budgets, and `quality/bites.toml` proofs | [tiers.md](tiers.md) |
| Thresholds, tool-config snapshots, ceilings, and mutation survivor register | [ratchet.md](ratchet.md) |
| Guard manifest, PreToolUse hook, `guard-diff`, merge judge verdicts, and dispute format | [guards.md](guards.md) |
| Design brief, glossary, ADRs, feature briefs, incident records, typed preferences, and overturning assumptions | [records.md](records.md) |
| Isolated-role feature pipeline (Spec, Ticket check, Implement, Critic, Review), fork test, and drain | [pipeline.md](pipeline.md) |
| Route stages, owner-only commands, and `/ratchet:next` | [route.md](route.md) |
| Architecture options, decision record shape, and architecture reviews | [architecture.md](architecture.md) |
| Verifiable code shape, absolute paths, complexity-first limits, and error-handling rules | [code.md](code.md) |
