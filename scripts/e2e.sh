#!/usr/bin/env bash
# End-to-end proof of the phase 1 loop on a throwaway sample repository:
# init → crew add (two workers) → brief → assign → work → hand-over → accept → gate → merge,
# plus the refusals that matter (incomplete brief, incomplete hand-over, red gate, moved branch, owner-only guard).
# Everything happens under a temp dir; the real home and config are never touched.
set -euo pipefail

here="$(cd "$(dirname "$0")/.." && pwd)"
cargo build --quiet --manifest-path "$here/Cargo.toml"
bin="$here/target/debug/crewhall"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
export CREWHALL_CONFIG_HOME="$tmp/config-home"
export GIT_CONFIG_GLOBAL="$tmp/gitconfig"
git config --file "$GIT_CONFIG_GLOBAL" user.name "E2E"
git config --file "$GIT_CONFIG_GLOBAL" user.email "e2e@example.invalid"
git config --file "$GIT_CONFIG_GLOBAL" init.defaultBranch main

step() { printf '\n== %s\n' "$*"; }
expect_fail() { if "$@" >"$tmp/out" 2>&1; then echo "UNEXPECTED SUCCESS: $*"; cat "$tmp/out"; exit 1; else echo "refused as expected: $(tail -1 "$tmp/out")"; fi; }

repo="$tmp/sample"
mkdir -p "$repo" && cd "$repo"
git init -q
git init -q --bare "$tmp/origin.git"
git remote add origin "$tmp/origin.git"
cat > package.json <<'JSON'
{ "name": "sample", "version": "1.0.0", "scripts": { "test": "sh test.sh", "lint": "true" } }
JSON
cat > test.sh <<'SH'
#!/bin/sh
# The sample's tests: every *.txt file must not contain the word BROKEN.
! grep -l BROKEN ./*.txt 2>/dev/null
SH
echo "hello" > a.txt
git add . && git commit -q -m "sample start" && git push -q origin main

step "init"
"$bin" init
test -f crew/gate.toml && cat crew/gate.toml
git add crew && git commit -q -m "crewhall init"

step "crew"
"$bin" crew add Ava --area 'a.txt'
"$bin" crew add Ben --area 'b.txt' --cli codex
"$bin" crew list

step "an incomplete brief is refused"
"$bin" brief new R1 greeting
expect_fail "$bin" assign R1 --worker Ava --brief crew/briefs/r1-greeting.md

fill_brief() { # path task what
cat > "$1" <<MD
# $2: $3 (e2e $(date +%F))

Owner: worker. Branch from current main.

## Why
The sample needs $3.

## What to build
$3, exactly.

## Rules
- Nothing else changes.

## Not in scope
- Other files.

## Tests first
- sh test.sh passes.

## Done means
- npm test exits 0.
MD
}
fill_brief crew/briefs/r1-greeting.md R1 "a friendlier greeting in a.txt"
"$bin" brief lint crew/briefs/r1-greeting.md
"$bin" brief new R2 second-file >/dev/null
fill_brief crew/briefs/r2-second-file.md R2 "a second file b.txt"
git add crew && git commit -q -m "briefs"

step "assign two tasks"
"$bin" assign R1 --worker Ava --brief crew/briefs/r1-greeting.md
"$bin" assign R2 --worker Ben --brief crew/briefs/r2-second-file.md
wt_root="$tmp/sample-crew"
ls "$wt_root"
"$bin" inbox list --for ava --unread

step "workers commit on their branches"
cd "$wt_root/ava-r1" && echo "hello, friend" > a.txt && git commit -qam "friendlier greeting" && sha1=$(git rev-parse HEAD)
cd "$wt_root/ben-r2" && echo "second" > b.txt && git add b.txt && git commit -qm "second file" && sha2=$(git rev-parse HEAD)
cd "$repo"

step "the owner-only guard"
"$bin" guard check "rm -rf build"
"$bin" guard check "git push --force origin main"
"$bin" guard check "cat .env"
"$bin" guard check "npm test"

step "an incomplete hand-over is refused"
expect_fail "$bin" handover R1 --from Ava --sha "$sha1" --what "greeting" --ran "npm test 1 passed" --not-run "" --found none --shared none --screens none

step "hand-overs, review"
"$bin" handover R1 --from Ava --sha "$sha1" --what "a.txt greets a friend" --ran "npm test: 1 suite passed, 0 failed" --not-run "nothing" --found "nothing" --shared "nothing" --screens "none: no UI"
"$bin" handover R2 --from Ben --sha "$sha2" --what "b.txt added" --ran "npm test: 1 suite passed, 0 failed" --not-run "nothing" --found "nothing" --shared "nothing" --screens "none: no UI"
"$bin" inbox list --for conductor --unread
expect_fail env CREWHALL_WORKER=ava "$bin" accept R1
"$bin" accept R1
"$bin" accept R2
"$bin" status

step "gate and merge"
"$bin" gate
"$bin" merge
git log --oneline -3
test "$(git rev-parse main)" = "$(git --git-dir="$tmp/origin.git" rev-parse main)" && echo "origin main matches local main"
"$bin" tracker && cat crew/tracker.md

step "a worker cannot push main, even as a fast-forward"
cd "$wt_root/ava-r1"
git checkout -q --detach main && echo "sneaky" > sneaky.txt && git add sneaky.txt && git commit -qm "straight to main"
if git push origin HEAD:main >"$tmp/out" 2>&1; then echo "UNEXPECTED: push to main went through"; cat "$tmp/out"; exit 1; fi
grep -qi crewhall "$tmp/out" && echo "refused by the crewhall pre-push lock: $(grep -i crewhall "$tmp/out" | head -1)" || { echo "refused, but not by crewhall:"; cat "$tmp/out"; exit 1; }
cd "$repo"

step "mode and specialists"
"$bin" mode
"$bin" mode auto
"$bin" specialists due
"$bin" specialists done code-reviewer
"$bin" mode ask

step "a red gate cannot merge"
"$bin" brief new R3 breakage >/dev/null
fill_brief crew/briefs/r3-breakage.md R3 "a change that breaks the tests"
git add crew && git commit -q -m "brief r3"
"$bin" assign R3 --worker Ava --brief crew/briefs/r3-breakage.md
cd "$wt_root/ava-r3" && echo "BROKEN" > c.txt && git add c.txt && git commit -qm "break" && sha3=$(git rev-parse HEAD) && cd "$repo"
"$bin" handover R3 --from Ava --sha "$sha3" --what "c.txt" --ran "none" --not-run "npm test" --found "nothing" --shared "nothing" --screens "none"
"$bin" accept R3
expect_fail "$bin" gate R3
expect_fail "$bin" merge

echo
echo "E2E PASSED"
