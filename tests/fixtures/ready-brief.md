# R1: a friendlier greeting on the start page (owner call 2026-11-29)

Owner: Ava. Branch from current main. Files: `src/greeting.rs`.

## Why
New users read the start page first; the current greeting is a bare "Hello".

## What to build
The start page greets the user by first name when it is known, and with "Welcome" otherwise.

## Rules
- Change only `src/greeting.rs`.

## Not in scope
- The rest of the start page.

## Tests first
- `greeting(Some("Ada"))` returns "Welcome, Ada"; `greeting(None)` returns "Welcome".

## Done means
- The gate is green and the hand-over names both tests.
