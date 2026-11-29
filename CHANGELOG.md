# Changelog

## 0.1.1 (2026-11-29)

- The main command is `/crewhall:start`. Claude Code names plugin commands `plugin:command`, so a bare `/crewhall`
  never existed. Writing "crewhall, …" in plain words also switches the session into the conductor.
- Install without Rust: the plugin finds its binary, and `/crewhall:setup` fetches a checksum-checked release binary
  after you say yes.
- CI on Linux and macOS, a one-time hint in a new project, a version check in `crewhall doctor`.

## 0.1.0 (2026-11-29)

First version. The conductor loop (init, crew, briefs with a lint, assign, the six-part hand-over, review, a gate on
the merged result, a guarded merge), worker sessions in tmux windows with a background fallback, state from session
hooks, the owner-only guard and file claims enforced by hooks, an MCP server, the tick, summary and recovery, usage
budgets, the heavy-job lock and disk guard, the main-branch push lock, the tool doctor, the specialists' schedule,
Telegram notifications and control, and the local console and notepad from the founder's design.

Hardened by two independent reviews before release:
- The gate takes the reviewed commit.
- Workers cannot run the conductor's commands or write through the console's API.
- `heavy` and `run` cannot get around the owner-only list.
- A push to main is refused from every worktree.
- The inbox knows who is writing.
- The Telegram bot answers only its owner.
