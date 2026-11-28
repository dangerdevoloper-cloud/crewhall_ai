#!/usr/bin/env bash
# The same loop in "ask me" mode: every permission prompt must show the worker as waiting (from the hook, not the
# screen) and be answered by `crewhall allow`, which only answers a real permission question.
# Spends a little usage. Everything happens in a temp dir and its own tmux session.
set -euo pipefail

here="$(cd "$(dirname "$0")/.." && pwd)"
cargo build --quiet --manifest-path "$here/Cargo.toml"
export PATH="$here/target/debug:$PATH"
unset CLAUDE_CODE_CHILD_SESSION

tmp="$(mktemp -d)"
session="crewhall-ask-$$"
cleanup() { tmux kill-session -t "=$session" 2>/dev/null || true; rm -rf "$tmp"; }
trap cleanup EXIT
export CREWHALL_CONFIG_HOME="$tmp/config-home"
export GIT_CONFIG_GLOBAL="$tmp/gitconfig"
git config --file "$GIT_CONFIG_GLOBAL" user.name "Live"
git config --file "$GIT_CONFIG_GLOBAL" user.email "live@example.invalid"

repo="$tmp/sample"
mkdir -p "$repo" && cd "$repo"
git init -q -b main
echo "# sample" > README.md && git add README.md && git commit -qm start
crewhall init >/dev/null
sed -i "s/^tmux_session = .*/tmux_session = \"$session\"/" crew/settings.toml
cat > crew/gate.toml <<'TOML'
[[step]]
name = "hello"
run = "grep -qx 'hello from Ava' hello.txt"
TOML
crewhall mode ask
crewhall crew add Ava --model haiku
crewhall brief new R1 hello >/dev/null
cat > crew/briefs/r1-hello.md <<'MD'
# R1: a hello file (live check)

Owner: Ava. Branch from current main.

## Why
The live check needs one small change made by a real worker.

## What to build
A file `hello.txt` in the repository root containing exactly one line: `hello from Ava`

## Rules
- Change nothing else.

## Not in scope
- Any other file.

## Tests first
- `grep -qx 'hello from Ava' hello.txt` exits 0.

## Done means
- `hello.txt` committed on your branch.
- Hand over with `crewhall handover R1 --from Ava --sha <your commit> --what … --ran … --not-run … --found … --shared … --screens none`.
MD
git add -A && git commit -qm "crewhall init and brief"
crewhall assign R1 --worker Ava --brief crew/briefs/r1-hello.md
crewhall launch Ava

echo "== answering Ava's permission prompts as the owner (up to 10 minutes)"
deadline=$((SECONDS + 600))
answered=0
until crewhall status | grep -q "R1 handed over"; do
  if (( SECONDS > deadline )); then
    echo "TIMEOUT. Ava's screen:"; crewhall peek Ava --lines 40; crewhall status; exit 1
  fi
  if crewhall status | grep -q "^Ava .* waiting"; then
    crewhall peek Ava --lines 12 | grep -E "Do you want|requires approval" | head -2 || true
    if crewhall allow Ava; then answered=$((answered + 1)); fi
  fi
  sleep 3
done
echo "answered $answered permission prompts"
(( answered > 0 )) || { echo "FAIL: ask mode never showed a waiting worker"; exit 1; }
crewhall status
crewhall inbox list --for conductor --unread
id=$(crewhall inbox list --for conductor --unread | awk '/handover/ {print $1; exit}')
crewhall inbox read "$id" --as conductor

echo "== review, gate, merge"
crewhall accept R1
crewhall gate
crewhall merge
test "$(git show main:hello.txt)" = "hello from Ava" && echo "main has hello.txt from Ava"
crewhall stop Ava
echo
echo "LIVE ASK-MODE CHECK PASSED"
