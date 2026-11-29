# Contributing

## Build and check

You need stable Rust (1.89 or later) and git. The end-to-end check also needs npm, because the gate of its sample
project runs `npm test`.

```sh
cargo build
./scripts/gate.sh     # cargo fmt --check, clippy with warnings as errors, every test
./scripts/e2e.sh      # the whole loop on a throwaway sample repository in a temp dir
```

The web tests need Node:

```sh
cd web/tests
npm ci
npx playwright install chromium
npx playwright test
```

CI runs the gate on Linux and macOS, and the end-to-end check and the web tests on Linux.

## The live checks spend usage

`scripts/live-worker-check.sh`, `scripts/live-ask-mode-check.sh` and `scripts/real-session-check.sh` start real
Claude Code sessions with the cheapest model, so each run spends a little of your usage. CI does not run them. Run
one when you change how sessions are launched, answered or hooked.

## Where things are

One line per file in `src/`:

- `main.rs`: the entry point; dispatches each command and refuses the conductor's commands from a worker.
- `cli.rs`: every command and its arguments.
- `model.rs`: the shared types and the layout of `crew/`.
- `ctx.rs`: where things are: the main checkout, `crew/` and the config home.
- `store.rs`: atomic writes and file locks for the structured files.
- `core.rs`: shared helpers for the crew list, tasks, the inbox and worker state.
- `git.rs`: thin wrappers over the git command line.
- `init.rs`: `crewhall init`: creates `crew/` from the templates and detects the gate steps.
- `crew.rs`: `crewhall crew add|list|rename|remove`.
- `brief.rs`: `crewhall brief new|lint`.
- `tasks.rs`: the task lifecycle: assign, hand-over, accept, send back, and the tracker.
- `inbox.rs`: `crewhall inbox list|send|read`.
- `claims.rs`: file claims: one worker edits a file at a time.
- `guard.rs`: the owner-only list of commands and paths.
- `guards.rs`: usage and the budget, the heavy-job lock, the disk guard and the context-refresh check.
- `hook.rs`: `crewhall hook <event>`, called by Claude Code's hooks.
- `gate.rs`: `crewhall gate` and `crewhall merge`.
- `launch.rs`: worker sessions in tmux windows or in the background: launch, stop, say, peek, grid, run.
- `setup.rs`: the mode, the tool doctor, the specialists' schedule and the main-branch push lock.
- `status.rs`: `crewhall status`, one screen of every worker.
- `report.rs`: one structured picture of the crew, built from the files.
- `notes.rs`: the conductor's notes: tick, summary, recover, decisions, lessons, `now.md`, the main check.
- `mcp.rs`: `crewhall mcp`, an MCP server over stdio.
- `telegram.rs`: notifications and the Telegram bot.
- `web.rs`: `crewhall notepad`, the local web console.

## Rules

- **Tests first.** Write the test, see it fail, then write the code.
- **Tests run in temp dirs only.** Use `crate::core::testing::env()` or `crate::git::testing::repo()`. A test never
  writes to the real home, `~/.config` or `~/.claude`, and never uses the network.
- **No environment variables set in tests.** Tests run in parallel threads. Read the environment only at a command's
  entry point and pass paths, URLs and program names into the functions the tests call.
- **No new dependency without a reason.** Say in the pull request why the standard library and the crates already in
  `Cargo.toml` are not enough.
- Commit messages say why the change was made.

## Licence

Crewhall is licensed under Apache-2.0. By sending a contribution you agree that it is licensed under Apache-2.0 too,
as section 5 of the licence says.
