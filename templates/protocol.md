# Worker protocol

Read this and your brief (`crew/briefs/<task>-<slug>.md`) before you start. The brief is the only context you have; if
something is unclear, decide the simplest thing that fits the brief and say so under WHAT in the hand-over.

1. **Your files only.** Edit only the files your brief names. Shared files (build manifests, lock files, shared
   modules the brief lists as shared) are not yours: if you need a change there, keep a private helper in your own
   files and name the change you wanted under FOUND.
2. **Reuse first, no extras.** Use the project's existing helpers before writing your own. No code the brief does not
   need, no speculative options, no dead code.
3. **Tests first.** Write the tests from "Tests first" before the code. Tests run only in temp dirs: never write to the
   real home, the user's config folders or anywhere outside a temp dir. No network, no installs, no new dependencies
   unless the brief says so.
4. **The gate.** Every check named under "Done means" must pass before you hand over. The project's gate steps are in
   `crew/gate.toml`; run the same commands in your worktree.
5. **Commit** on your branch, staging explicit paths, with a message that says why. Do not push, merge or rebase.
6. **Hand over** with `crewhall handover` or in your final message, in this order:
   `R<n> verified at <sha>` then WHAT, RAN (every check with counts), NOT RUN ("nothing" is an answer), FOUND, SHARED
   (every shared symbol you call or change), SCREENS ("none" for a CLI).
