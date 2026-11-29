# Security

## Reporting a problem

Please report a security problem privately. On
[dangerdevoloper-cloud/crewhall_ai](https://github.com/dangerdevoloper-cloud/crewhall_ai), open the **Security** tab
and choose **Report a vulnerability**. Do not open a public issue for it.

Say what you found, how to reproduce it, and which version or commit you used. We answer there.

## What is in scope

- **The owner-only guard.** The `PreToolUse` hook and `crewhall guard` block the commands and files that belong to
  the owner: deleting files or data, restarting or stopping services, deleting branches or rewriting history, and
  touching logins or credentials. A way for a worker or the conductor to do one of these without the owner is in
  scope.
- **The push lock.** The `pre-push` hook refuses a push to the main branch unless it comes from `crewhall merge` after
  a green gate. A way around it from a crew session is in scope.
- **The console on localhost.** `crewhall notepad` listens on `127.0.0.1` only, refuses any other `Host` header, and
  needs the header `X-Crewhall: 1` on every write. A way for a web page or another machine to read or change the crew through it is
  in scope.
- **The Telegram bot.** It answers only the owner's chat, sends only names, ids, titles, states and first lines, and
  keeps its token in `<config home>/telegram.toml`. A way to make it answer someone else, or to leak the token or
  code through it, is in scope.

## The known limit

Workers run as your user, with your files and your shell. The guard stops mistakes, not a determined attacker: a
process running as you can change what Crewhall checks. Treat a worker as you would treat any program you run
yourself.
