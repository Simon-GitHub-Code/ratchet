---
name: next
description: Say which command the owner types next, decided from the checkout and the tracker, with a compact state header, multi-path options when blocked, and fleet awareness outside a single repo.
disable-model-invocation: true
---

# What next

`/ratchet:next` names the command the owner types next. It is one Bash call, then relay.

## Steps

1. **Run the route.** Run both commands in one Bash call (add `--fleet` or `--repo <path>` when the owner asks for a multi-repo view or runs `/ratchet:next` outside an adopted repository):

   ```bash
   python3 -E -s -B -X pycache_prefix=/nonexistent/ratchet-no-bytecode "${CLAUDE_PLUGIN_ROOT}/scripts/route.py" --root . --summary
   python3 -E -s -B -X pycache_prefix=/nonexistent/ratchet-no-bytecode "${CLAUDE_PLUGIN_ROOT}/scripts/owed.py" --root .
   ```

   - `route.py --summary` prints a compact `state:` header (branch, PR/CI summary, open disputes, owed/upgrade count, ready tickets), then `next:` the command, `why:` the state of the checkout or tracker that decides it, `then:` the step after, optional `option:` multi-path recommendations when blocked, and `also:` lines.
   - `route.py --fleet` (or `--repo <path>`) summarizes multiple repositories in one table so `/ratchet:next` works from a parent workspace directory too.
   - `owed.py` prints one line when the project owes something since a Ratchet upgrade, and nothing otherwise.

   Done when you hold the route's state header and lines (or the fleet summary).

2. **Run only the two commands that are an agent's.** Every command the route names is the owner's keystroke: leave it for them to type, and do not run it. The agent-callable stage (a dirty tree: run `check`, commit) is still the owner's to start. Two exceptions are yours: run the command, then run step 1 again.
   - **`next:` names the `hooks-install` entry point or `hooks_install.py`:** run it.
   - **`next:` names the `merge` entry point** (`just merge <branch>`, or `just merge --records`): run it. It merges only what the merge judge and `check` pass. Otherwise it prints `merge: owner` with the reasons and the owner's command, or `merge: wait` with no `merge --deep` command: relay those as they are. That line is the merge's answer, not a failure, so the command is not run again.
   - **The merge printed `merge: wait` with a reason naming `merge --deep`, or `next:` names `just merge --deep`:** run `just merge --deep` in the background and wait on its exit, never on a timer, since the deep check can outlast a foreground command. After `merge: wait`, run the merge once more.
   - **The command fails, or the route names it again, and it did not print `merge: owner` or `merge: wait`:** run it once more, then step 1 again. When it fails a second time, or the route still names it, stop there and relay what the command printed, as it is.

   Done when the latest `next:` line names neither exception, the merge printed `merge: owner` or `merge: wait` and you relayed it, or you have run its command twice and relayed what it printed.

3. **Report the route.** The reply runs in this order: the `state:` header, the route's three lines, any `option:` multi-path recommendations when blocked, the one sentence on what the command will produce, each `also:` line with what it needs (step 4), then the owed line (step 5).
   - Print the `state:` header, the three lines, and any `option:` lines as they are.
   - Add one sentence on what the command will produce, taken from the stage's row in [route.md](../method/route.md).
   - **`next:` offers two routes for stage 7:** say which fits. `/ratchet:feature <ticket>` fits a single unattended ticket; `/ratchet:drain` (or `/ratchet:feature` with no ticket) drains every agent-ready ticket autonomously; asking this session to build it fits when they stay at the keyboard.
   - **`next:` names `/ratchet:safeguard` or `/ratchet:architecture`:** the line offers the step it would otherwise name. Say both, and that carrying on is free until another instance of the owed kind is added.

   Done when the owner has the state header, three lines, any blocked options, and the sentence, and, in either case above, the choice spelled out.

4. **Relay each `also:` line.**
   - **It says the plugin in use is newer than the one the binding pins:** relay it as it is, and leave the command it names for the owner to type. Then add one sentence: the upgrade moves what the line names, writes the workflows, files and recipes the newer version supplies and the rows and sections it adds, and may leave owed what the newer version asks that it cannot write, which its report counts when it runs. Take that sentence from the line and from the opening of `${CLAUDE_PLUGIN_ROOT}/scripts/upgrade.py`, and give no count of what is owed: only the upgrade's run knows it.
   - **It offers a standing answer**: relay it as it is. When the owner says yes, add the key and the answer to `## Standing answers` in `AGENTS.md` ([records.md](../method/records.md)) on a branch of its own. Agents follow `AGENTS.md` from the moment it is written, so the write asks the owner once, and the owner merges the change.
   - **It names a sign of a life event:** it is a product question. Ask it in plain words, with the sign it names:
     - **Ask** `event.deployed`: "Is it now running somewhere that people other than you can reach?"
     - **Ask** `event.irreplaceable-data`: "Does it now hold anything that could not be got back if it were lost?"
     - **Ask** `event.depended-on`: "Do people other than you now rely on it?"

     **On yes:** the next command is `/ratchet:safeguard <event>`, which they type. **On not yet:** run `python3 -E -s -B -X pycache_prefix=/nonexistent/ratchet-no-bytecode "${CLAUDE_PLUGIN_ROOT}/scripts/route.py" --root . --decline <event>` in one Bash call.
   - **It names `loop.wait`:** it is a product question. Ask it in plain words with the check times the line gives:
     - **Ask** `loop.wait`: "When you ask for a check on a small change, how long will you wait for the answer?"

     An agent writes the answer as `[ceilings.loop]` `seconds` in `quality/thresholds.toml` on a branch, which the merge judge leaves to the owner.
   - **It names three runs in a row `not judged`:** relay it as it is, for the owner to act on (run `check` on a quieter machine or cap `RATCHET_JOBS` when `the machine` explains it; check the `loop` job's read access when `times unread`).

   Done when each `also:` line is relayed or asked, and the upgrade's, if there is one, has its sentence.

5. **Relay what is owed.** When `owed.py` printed a line, relay it as it is.
   - **The owner asks you to work through what is owed:** do it on one branch and in one change. An agent edits a guard path there with no prompt, and the owner decides once at the merge. Run `upgrade.py --apply` after the fixes, so the ledger drops the entries they settled.

   Done when the owed line, if there is one, is in the reply word for word.
