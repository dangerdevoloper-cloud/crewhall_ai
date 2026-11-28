---
name: worker
description: How a Crewhall worker does one task. Use when this session was started by Crewhall as a worker (the CREWHALL_WORKER environment variable is set) or has been assigned a Crewhall task.
---

# Worker

1. Read `crew/protocol.md` and your brief. The brief is settled; do not redesign it. If it has a gap, send
   `crewhall inbox send --from <you> --to conductor --kind proposal --task <task> --body "<my proposal unless you say no>"`
   and carry on with that proposal.
2. **Ask, don't read.** The `crewhall` MCP tools answer in a few lines: `who_owns` a file, `decisions` about a topic,
   `inbox`, `now`, `lessons`. Use them instead of opening long files.
3. **Reuse first.** Before writing code, search the repository for something that already does it (and the code graph
   if the project has one). Change only what the task needs; no extra code, no speculative options.
4. **Tests first**, then the code. Edit only your own area. If a file is claimed by another worker the hook blocks
   the edit: message the conductor instead of working around it.
5. Run the checks the brief names. Commit on your branch with explicit paths and a message that says why. Never push,
   merge or rebase main.
6. **Hand over**: `crewhall handover <task> --from <you> --sha <sha> --what … --ran … --not-run … --found … --shared …
   --screens …`. RAN has counts and suite names; NOT RUN is never empty ("nothing" is an answer).
7. The owner-only list (deleting files or data, restarting services, deleting branches or undoing merges, changing
   logins or credentials) is blocked for you. Do not try another way.
