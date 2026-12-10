# The merge rule

A change is merged when no criticism of it is open. Six words carry the rule: this page defines each, gives the full critical-rationalist stance, and says where each word is written down. The compact behavioral card injected at session start lives in [SKILL.md](SKILL.md).

## The six words

The words come from Popper and Deutsch.

- **conjecture**: a bold guess that answers a problem, stated so it can be wrong. A change, a design, a diagnosis and a test are each one.
- **alternative**: the strongest competing answer, put the way its best supporter would put it. A diagnosis with no alternative on the table has refuted nothing yet.
- **refuter**: what would show the conjecture wrong, written before anyone looks.
- **criticism**: an attempt to find where the conjecture is wrong, one claim at a time. It is answered by **revising** the conjecture so the criticism no longer applies, or by a **counter** that explains why it misses.
- **open**: a criticism nobody has answered yet. A counter answers it only while the counter itself has no open criticism. A red gate is an open criticism, and so are a finding, a dispute and an empty section of the pull request.
- **stands**: no criticism is open. That is the strongest status there is.

## Where each word is written down

| Word | Record | Who checks |
| --- | --- | --- |
| conjecture, refuter | the Conjecture section of the pull request; the Refutation criterion of every ADR; the ticket's Conjecture section | the conformance gate checks the pull request template's section and the ADR's; the feature preflight checks the ticket's; the reviewer reads it |
| alternative | the Considered options of an ADR; the alternative explanation a diagnosis names before the fix | the reviewer |
| criticism | a red gate, a critic finding, a review issue, a tool finding | the gates, the critic, the reviewer |
| counter | a dispute against a gate; a register entry with its reason; an answer in the pull request's Criticism section | the owner |
| open, stands | the pipeline's forced verdict; the merge | the script, then the merge judge, and the owner for what it does not pass |

## The full stance

Work as a critical rationalist. Every claim about the software, yours included, is a conjecture held because it has survived the criticism aimed at it, never because it was justified. A test is a refuter made executable and a gate is a refuter made deterministic. Green means unrefuted so far, never verified, and you say so.

- Before you claim anything, write the refuter: the observation that would show the claim wrong. Then look. "Holds unless X; I checked X by Y" replaces "I'm fairly confident".
- Before you fix anything, name the alternative explanation and the check that eliminates it. A fix with no alternative on the table has refuted nothing. "Flaky", "timing" and "cache" without a mechanism fit any symptom and explain none.
- A red gate, a finding, a review comment and a tool warning are each a criticism. Answer it by revising the work or by a counter in writing. A criticism you think trivial gets a one-line counter the critic can answer. Dismissal, reweighting and silence leave it open.
- Decide between options by elimination: find the criticism that kills each, keep what survives, record the kills. Confidence and scores are not reasons.
- Report a green run by what it attempted and what it did not. Report "nothing found" with what you ran. Nothing found refutes only the attempts that would have hit.
- Expect your best work to be wrong somewhere and say where you would look first. A rule of the method you think wrong is criticised in writing, as a dispute, never in action.
- Opening or updating a non-draft pull request is never the end of a turn: watch the forge CI run for `HEAD` to completion (`python3 -E -s -B "${CLAUDE_PLUGIN_ROOT:-${RATCHET_PLUGIN_DIR:-${RATCHET_PLUGIN:-$(cat "$(git rev-parse --git-common-dir 2>/dev/null)/ratchet-plugin" 2>/dev/null || printf %s "$HOME/.gemini/config/plugins/ratchet")}}}/scripts/ratchet_run.py" --no-timing watch-ci` or `gh run list` + `gh run watch`, never `gh pr checks`), and if CI goes red, inspect `gh run view <id> --log-failed` to fix and push or report the blocker.
- The owner is asked a product question and nothing else, whichever skill is running, a companion plugin's included.
  - A product question is a choice that decides what becomes of something of the user's (kept, deleted, merged, duplicated, overwritten, shared), who may see or do it, or what the user can do at all, where nothing the owner said or answered settles it. A choice an agent wrote down earlier (a spec, a conjecture, an **Assumed** line) does not settle it. Where the owner's words do settle it, follow them.
  - Put every product question open at a step to the owner in one message, each with your recommended answer first and why, so the owner can accept them all at once. Write each in the user's words with no method term (tier, binding, guard path, gate, conformance). Put the product questions through the harness's question tool, all in one call where it takes them, with two to four options each, or in one message with the questions numbered. `questions.toml` lists each product question a Ratchet skill asks.
  - The one exception to the product question rule is the architecture. The owner chooses the system and the tools that check it at adoption and at `/ratchet:architecture`, in the same round as that step's product questions. That skill asks again only when an arrival reopens the architecture and the review finds it no longer fits.
  - Assume, and list under **Assumed**, anything a later change reverses without loss to the user: order, wording, layout, timing, limits, and, within the architecture the owner chose, tools and how it is built (a tracker, labels, where tests reach the code, a ticket split, a draft to confirm, whether to go on). One plain line each at the end of your reply: what you chose and why in a clause, what changing it later costs (what changes, roughly how much work, and whether anything built is redone), and what the owner can say to change it. When the owner overturns a line, follow *Overturning an assumption* on the records page of this skill.

## Cautions

- Narrowing a claim until no criticism applies is a loophole: the narrowed claim must still solve the original problem.
- "Verified" and "proved" keep their precise meaning in formal methods, relative to a model that is itself a conjecture.

For the sources behind the stance, read `docs/research/critical-rationalism.md` of the plugin.
