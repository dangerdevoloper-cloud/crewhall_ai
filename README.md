# Crewhall

Crewhall turns the Claude Code session you are already in into the **conductor** of a crew of worker sessions. Each
worker gets its own git worktree, branch and terminal window. The working rules are built in:

- a written brief before any work starts
- a numbered decision register
- a hand-over with proof
- a look at the result before anything merges
- a gate on the merged result before main moves

The memory is plain files in `crew/` inside your repository. Sessions can die, restart or compact, and nothing is
lost. Claude Code itself stays exactly as it is underneath.

```
you ──► conductor session (Claude Code + the Crewhall plugin)
            │ briefs, decisions, review, gate, merge
            ├── Ava   (worker window · worktree · feat/r1-…)
            ├── Ben   (worker window · worktree · feat/r2-…)
            └── …
        crew/  ← the shared memory every session reads and writes through `crewhall`
```

## Ten-minute start

You need git, tmux and Claude Code. Crewhall runs on Linux, macOS and WSL.

```sh
# 1. The plugin, inside Claude Code
/plugin marketplace add dangerdevoloper-cloud/crewhall_ai
/plugin install crewhall@crewhall
/reload-plugins

# 2. The binary, once (one static file; every mechanical job runs here and spends no model tokens)
/crewhall:setup
/reload-plugins

# 3. In the repository you want to work on, in the session you are already using
/crewhall:start build the settings page the way we just discussed
```

`/crewhall:setup` says what it will fetch and asks first. On yes it downloads the binary built for your machine from
the project's GitHub release, checks its sha256 against the release's `SHA256SUMS`, and saves it under
`~/.local/share/crewhall/bin/`, with a link in `~/.local/bin` for your own terminal. Nothing is downloaded without
your yes. If you have a Rust toolchain you can build it
instead with `cargo install --git https://github.com/dangerdevoloper-cloud/crewhall_ai`; the plugin finds a
`crewhall` on your PATH.

`/crewhall:start` keeps everything said earlier in the session. Writing "crewhall, …" in plain words works too. It runs `crewhall init` (with your OK) to create `crew/`,
works out your build, test and lint commands for the gate, and writes down what was already decided. From then on
it works as the conductor.

Check what your project needs with `crewhall doctor`. It lists missing helper tools, such as Playwright browsers, a
code graph, `osv-scanner` or `gitleaks`, and installs one only after you say yes.

## How a task runs

| Step | Command (the conductor runs these; you can too) |
|---|---|
| A professional brief from however you phrased it | `crewhall brief new R12 settings-page`, then `crewhall brief lint …` must say `ready` |
| Give it to a worker in its own window | `crewhall assign R12 --worker Ava --brief crew/briefs/r12-settings-page.md` then `crewhall launch Ava` |
| Watch | `crewhall status`, `crewhall peek Ava`, `crewhall grid`, or the console; arm `/loop 30m /crewhall:tick` |
| The worker hands over with six parts | `crewhall handover R12 --from Ava --sha … --what … --ran … --not-run … --found … --shared … --screens …` |
| Review | `crewhall accept R12` or `crewhall send-back R12 --reason …` |
| Gate on the merged result, then merge | `crewhall gate`, then `crewhall merge` |

The gate merges the accepted tasks onto main in a scratch worktree, each at the exact commit its worker handed over
and you reviewed (later commits on the branch are not taken), and runs every step in `crew/gate.toml`. Each step's
result comes from its exit code; Crewhall never reads the output to decide. `merge` refuses when the gate was red,
when main has moved since, or when a task was sent back or handed over again since. It never force-pushes, and it
releases the merged task's file claims.

## Who decides

`crewhall mode ask` is the default. Permissions, hand-over reviews, gates and merges come to you.

`crewhall mode founder` hands the work to the conductor, so you can leave. In founder mode the conductor acts for
you. It answers workers, allows, reviews, gates, merges and pushes. It never deletes, rewrites history, touches
credentials, deploys or restarts. (`crewhall mode auto`, the old name, still works.)

- **It does not stall.** It never stops to ask you. It answers from `crew/decisions.md` and your past answers, and logs
  each answer as a decision "by conductor (founder mode)". Between steps it runs `crewhall wait`, which blocks for up
  to 9 minutes, spends no tokens, and returns at the next message, waiting worker or finished gate.
- **Turning it on.** Say you are leaving, in any words ("I'm out, you handle it", "ami baire jacchi, tumi koro"). The
  conductor switches to founder mode without asking.
- **Turning it off.** `crewhall mode ask`, or tell it so.
- **When you come back.** Your first message gets you a list of what it decided while you were away.

In both modes, some things stay **yours only**. No conductor or worker can do them. A hook blocks each one and sends
it to you as an "only you" item:

- deleting files, data or databases
- restarting servers or services
- deploying or pushing to a server (`vercel --prod`, `fly deploy`, `kubectl apply`, `terraform apply`,
  `npm publish`, `docker push`, `rsync`/`scp` to a host, a remote command over `ssh`, …)
- deleting branches or undoing merges (force-push, `reset --hard`, revert, rebase, history rewrite)
- changing logins or credentials (`.env`, passwords, tokens, keys)

To let one deploy or one restart through, grant it yourself: `! crewhall grant deploy` at the Claude Code prompt, in
a terminal, or `/grant deploy` in Telegram. The next deploy within 120 minutes (`--minutes N`) is allowed, then the
grant is used up; `crewhall grants` lists them. A deploy grant never covers a restart. No agent can grant itself.

Workers also cannot push main. A git pre-push hook refuses any push to main that does not come from `crewhall merge`.

## Memory and tokens

- **Per project:** `crew/` holds `now.md` (one page: goal, open tasks, what waits for you, next), `decisions.md`,
  `topics.md` (the map of the project), `lessons.md`, `briefs/`, `inbox/` and `tasks.json`.
- **Universal:** `~/.config/crewhall/` holds your preferences and the lessons that apply in every project.
- **At start and after compaction:** a hook gives the conductor `now.md` and its unread count. Off-topic talk is
  never written to `crew/`.
- **Without the model:** status, inbox, claims, the gate, budgets, summaries, notifications and the Telegram bot are
  all done by the binary. No model tokens are spent on them.
- **With the model:** only judgment work, such as briefs, reviews and decisions. Small jobs go to a cheaper subagent.
- **Budgets:** `crewhall budget` shows today's use per worker. Set ceilings in `crew/settings.toml`; at a ceiling,
  work pauses and you are told.

## The console

`crewhall notepad` serves a local web app at `http://127.0.0.1:7420`. It is bound to localhost only. The tabs:

- **Conductor:** the activity feed, "Needs you" / "Only you", the hand-over review, the gate panel and the mode switch.
- **Workers:** a live pane for each worker, with an input box.
- **Notes:** an editor with preview, `[[wikilinks]]`, backlinks and search over `crew/`.
- **Decisions**, **Tracker** and **Inbox**.

The files stay plain markdown, so Obsidian opens them too.

## Telegram

1. Make a bot with `@BotFather`, put `token = "…"` in `~/.config/crewhall/telegram.toml` and `chmod 600` it.
2. Run `crewhall telegram run` and send the bot `/start` in a private chat. It saves your chat and user id in that
   file and stops.
3. Set `telegram = true` in `crew/settings.toml`, check with `crewhall telegram test`, then run
   `crewhall telegram run` again and keep it running.

The bot answers only your private chat, and only you as the sender. Typing "/" lists its commands: `/status`,
`/summary`, `/waiting` (with buttons), `/mode`, and `/task …`. Any plain text you send also goes to the conductor
as a new task. Messages carry names, task ids and states, never code or secrets. One bot runs per token; a second
`telegram run` says where the first one is running.

## Specialists

The plugin includes three reviewers: `data-specialist`, `code-reviewer` (bugs, vulnerabilities, packages that do not
exist or are typo-squats) and `release-checker` (secrets, hard-coded keys, demo accounts). They only find and report.
A fix becomes a normal brief through the gate. `crewhall specialists due` tells the conductor which reviewer's turn
it is; the schedule is `specialist_every_days` in `crew/settings.toml`.

## All commands

`crewhall --help` lists them. Each command name below is followed by what it is for.

- Setup: `init`, `doctor`, `mode`
- Crew: `crew add|list|rename|remove`, `launch`, `stop`, `say`, `peek`, `allow`, `deny`, `grid`, `run`
- Tasks: `brief new|lint`, `assign`, `handover`, `accept`, `send-back`, `tracker`
- Gate: `gate`, `merge`, `main-check`, `unfreeze`
- Messages: `inbox list|send|read`, `notify`, `telegram run|test`
- Notes: `status`, `tick`, `summary`, `recover`, `decide`, `confirm`, `lesson`, `now`
- Guards: `claim`, `release`, `claims`, `guard check`, `budget`, `heavy`, `specialists due|done`
- Integration: `hook`, `mcp`, `pre-push`, `notepad`

## Status

This is version 0.1, the first release. Changes are listed in `CHANGELOG.md`. Report a bug through the issue
template on GitHub.

## Licence

Apache License 2.0; see `LICENSE`. The name Crewhall is not covered by the licence.
