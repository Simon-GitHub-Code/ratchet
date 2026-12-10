---
status: accepted
---
# Plain engineering UX, `/ratchet:spec`, executable ADR tripwires, and competing-hypotheses loop-breaking

Amends ADR 0016, ADR 0023, and ADR 0046.

Ratchet's underlying engineering mechanics — falsifiable bites, incident-to-gate ratchets, zero-open-blocker merge rules, and alternative-elimination debugging — catch real defects reliably. However, surfacing academic philosophy vocabulary (`critical rationalism`, `conjecture`, `refuter`, `counter`) across the product front door, CLI help, PR templates, and ticket workflows creates adoption friction, and leaving ADR refutation criteria as prose alone allows assumptions to drift without live detection.

## Decision

1. **Adopt plain engineering language across the user-facing product surface while preserving intellectual lineage.**
   - Update `README.md`, `.claude-plugin/plugin.json` metadata, `scripts/help_cmd.py`, `skills/adopt/templates/.github/pull_request_template.md`, `skills/adopt/templates/docs/design-brief.md`, `skills/adopt/templates/.agents/playbooks/ratchet.md`, `skills/feature/SKILL.md`, `skills/drain/SKILL.md`, `skills/audit/SKILL.md`, and `scripts/route.py` to use plain engineering vocabulary (`Intent & Invariants`, `falsification check`, `holdout`, `rejected alternatives`, `/ratchet:spec`).
   - Retain `docs/research/critical-rationalism.md` unchanged as the intellectual origin and literature reference.
2. **Evolve `/ratchet:conjecture` to `/ratchet:spec` with full backward compatibility.**
   - Ship `skills/spec/SKILL.md` as the primary spec-drafting skill writing `## Intent & Invariants`, `## Size`, and `## Operability` (with `skills/method/questions.toml` registering `conjecture.fork` and `conjecture.flag` under `spec`).
   - Retain `skills/conjecture/SKILL.md` as a slim backward-compatible alias delegating to `skills/spec/SKILL.md`, and register `conjecture` as an alias for `spec` in `scripts/help_cmd.py`.
   - Accept both `## Intent & Invariants` and legacy `## Conjecture` in `scripts/conformance.py`, `scripts/feature_preflight.py`, `scripts/split.py`, and `scripts/bite.py` so existing adopted repositories and in-flight tickets keep working without breaking changes.
3. **Compile ADR refutation criteria into optional executable tripwires (`scripts/adr_tripwires.py` + `scripts/audit.py`).**
   - Support optional `tripwire:` or `tripwires:` YAML frontmatter metadata on active ADRs (`docs/adr/*.md`, skipping `superseded`, `deprecated`, `rejected`, and `retired` records) with zero runtime dependencies (Python standard library only).
   - Support `kind: telemetry` (evaluated automatically against `.ratchet/timing.jsonl` and `.ratchet/telemetry.jsonl` for `gate_p95_seconds`, `gate_duration_seconds`, `flake_rate`, `guard_denial_rate`, and generic numeric metrics) and opt-in `kind: command` (skipped by default unless `--run-commands` / `audit.py --run-tripwire-commands` is passed).
   - Wire `adr-tripwires` into `scripts/audit.py` (under the `lifecycle` area and full 18-section scorecard), `scripts/ratchet_run.py`, and `scripts/bite.py` so any ADR whose declared tripwire crosses its threshold is flagged `red` automatically.
4. **Enforce competing-hypotheses debugging via a deterministic two-fail loop-breaker.**
   - Add `--check-loop-breaker` to `scripts/adr_tripwires.py` to detect when any gate in `.ratchet/timing.jsonl` fails twice consecutively, and wire the rule into `skills/feature/SKILL.md` and `skills/drain/SKILL.md`: before attempting a third patch after two consecutive failures on the same gate, the agent must write at least two competing hypotheses and run one discriminating check.

## Refutation criterion

This decision is wrong if:

- an existing adopted repository carrying `## Conjecture` in its pull request template or active tickets fails conformance, preflight, or ticket splitting after upgrading,
- an active ADR declaring a `kind: telemetry` tripwire whose live metric crosses its threshold is not flagged `red` by `scripts/audit.py`,
- `kind: command` ADR tripwires execute arbitrary subprocesses during a default read-only `scripts/audit.py` run without explicit opt-in (`--run-tripwire-commands`), or
- two consecutive failures of the same gate in `.ratchet/timing.jsonl` fail to trigger the loop-breaker prompt.

## Considered options

- **Remove `/ratchet:conjecture` and reject `## Conjecture` immediately.** Rejected: breaks every existing adopted repository, open ticket, and muscle memory on upgrade; keeping a slim alias and dual-heading acceptance gives zero-friction migration.
- **Add PyYAML to parse ADR frontmatter.** Rejected: `pyproject.toml` mandates `dependencies = []` across `hooks/` and `scripts/`; a small stdlib YAML frontmatter subset parser handles scalar, list, and mapping tripwires with zero dependencies.
- **Run `kind: command` ADR tripwires by default inside `scripts/audit.py`.** Rejected: `scripts/audit.py` is a read-only scorecard; executing arbitrary shell commands from Markdown frontmatter without opt-in breaks safety and speed guarantees, so command tripwires default to `skipped` unless `--run-tripwire-commands` is passed.
- **Keep competing-hypotheses debugging as prose-only guidance without a script check.** Rejected: prose guidance alone is easy to skip under repeated failures; checking `.ratchet/timing.jsonl` via `scripts/adr_tripwires.py --check-loop-breaker` gives a deterministic stop signal.
