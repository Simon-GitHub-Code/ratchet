---
status: accepted
---
# A survivor nothing needs is answered by deleting the code it changed

The method gave a surviving mutant two answers: write the test that kills it, or register it as equivalent. A survivor that changes behaviour nobody needs fits neither. It is not equivalent, because the output differs. And a test that kills it asserts something no spec criterion, ticket promise or caller asks for. That test passes every gate and then fails the next refactor that changes the detail. Since the mutation gate requires an answer, agents chose the cheaper of the two, and the gate's own message steered them, because it said only "to register:". The method had no step that recognises a check is too tight, so tests like these accumulated, and the ratchet kept them.

A hard-to-vary audit of `scripts/mutation_survivors.py` measured the case. 222 mutants were judged against the repository's suite and against probes written from the gate's documented laws. 17 survived both: no law needed the detail they changed. Some were truly equivalent, such as `split(":", 1)` against `split(":", 2)` where only the first field is read. Others were details nothing needs, such as collapsing whitespace in the replacement text before it enters the identity. Under the two-answer rule, an agent would either have registered those as equivalent, which they are not, or written tests pinning them. Separately, 15 mutants were killed only by checks no law needs. Three were type or lint rules rejecting mutants that changed nothing. The rest were tests asserting exact message wording, the number of files in a profile line, a field that always equals another, and a number printed twice.

We decided to give a survivor a third answer. First ask whether anything needs the behaviour the mutant changed: a criterion in the spec, a promise in the ticket, or a caller.
- If something does, write the test that kills it.
- If nothing does, delete the code the mutant changed, or simplify it until the mutant can no longer be made.
- If the mutant is equivalent, register it as before.

The deletion is an ordinary change: every gate and the review judge it, and the review's spec axis is where removing required behaviour is caught. The gate's message for an unregistered survivor now names all three answers, because that message is what an agent reads when the gate goes red. Decided 2026-12-02.

This changes no gate's verdict, adds no field to the register and asks the owner nothing new. A mutant that disappears because its code was deleted is gone, which the gate already handles.

## Refutation criterion

This is wrong if deletions made under this answer have to be restored: code an agent deleted because nothing needed it, which a later change or an incident shows was needed. Count, over the repositories on the method, the deletions whose commits cite a surviving mutant, and the restorations of that code within the next few releases. If restorations are more than rare, agents cannot judge "nothing needs it" reliably, and the third answer must require evidence: a run against tests written from the spec alone, which is the second oracle of a hard-to-vary audit.

## Considered options

- Keep two answers: rejected. It leaves agents a choice between a false equivalence claim and a test that pins a choice nobody made.
- Join two mutation runs, one against the spec role's tests and one against the full suite, to label each survivor as untested or as decoration, and each kill as needed or as pinned: deferred. It doubles the cost of the most expensive gate. Its decoration verdicts are only as good as the spec tests, which are example-based. In the audit, even property-based probes needed two rounds of widening before their verdicts held. It is the next step if the refutation criterion above is met.
- Gate on tests that pin choices nobody made: rejected. Telling one apart needs an oracle independent of the suite, and an agent writes that oracle, so its verdicts are criticism for the review, not a gate.
