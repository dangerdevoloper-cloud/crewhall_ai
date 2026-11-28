---
description: The conductor's timed check. Arm it with /loop 30m /crewhall:tick (or a cron routine); re-arm after a restart.
---

Run the Crewhall tick. Keep it short when nothing changed.

1. `crewhall tick`. For each item, most urgent first, settle it the way its kind says:
   - `owner_only`, `alert`: these are the owner's. In "ask me" mode leave them; send `crewhall notify "<one line>"` once
     per new item so the owner's phone hears about it.
   - `handover`: read it (`crewhall inbox read <id> --as conductor`), look at the result yourself, then
     `crewhall accept` or `crewhall send-back --reason …`. In "ask me" mode, prepare the review and leave the decision
     to the owner.
   - `question`, `proposal`: answer within this tick (`crewhall inbox send --from conductor --to <worker> …`).
   - `idle`: nudge with the command the tick printed. `stopped`: `crewhall launch <worker> --task <id>`.
   - `waiting`: `crewhall peek <worker>`; in "conductor decides" mode answer it, else it waits for the owner.
   - `accepted` → `crewhall gate`; `merge` → `crewhall merge`; `gate_red` → read the failed step's log and brief a fix.
   - `limit`: `crewhall budget`, and tell the owner.
   - Context alerts: ask the worker for a short note in its inbox, then `crewhall stop <w>` and `crewhall launch <w>`.
2. `crewhall specialists due`: run each due specialist as a subagent on the changes since its last run, turn real
   findings into briefs, then `crewhall specialists done <name>`.
3. Once a day: `crewhall main-check`, and `crewhall notify "$(crewhall summary)"`.
4. `crewhall now`, and update the hand-written part of `crew/now.md` if the goal or the next step changed.
5. Tell the owner only what changed: "R<n> running · <worker>", "R<n> closed · <sha>", and what waits for them.
