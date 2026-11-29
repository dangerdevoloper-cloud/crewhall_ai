---
description: Fetch Crewhall's binary for this machine from the project's GitHub release, after you say yes.
---

Install the `crewhall` binary this plugin needs. Nothing is downloaded before the owner says yes.

1. Run `crewhall --version`. If it prints a version, say the binary is already installed and stop.
2. Tell the owner, in plain words, before anything is fetched:
   - One file will be downloaded: `crewhall-<version>-<target>.tar.gz` from the `v<version>` release at
     `https://github.com/dangerdevoloper-cloud/crewhall_ai/releases`, where `<version>` is this plugin's version and
     `<target>` matches this machine (Linux x86_64 or aarch64, macOS Intel or Apple silicon). Its size is shown on
     that release page; it is not looked up before the owner agrees, so that nothing touches the network first.
   - The release's `SHA256SUMS` file is fetched too, and the download is checked against it. On a mismatch nothing
     is installed.
   - The binary is saved as `${XDG_DATA_HOME:-~/.local/share}/crewhall/bin/crewhall-<version>`, with a link
     `~/.local/bin/crewhall` so the owner's own terminal finds it too (an existing `crewhall` there that is not
     Crewhall's is left alone). Nothing else is written outside a temporary folder, and sudo is never used.
3. Ask once: "Fetch and install it now?" Then wait for the answer.
4. On yes: run `crewhall-install`, then `crewhall --version`, and show both outputs. Then tell the owner to run
   `/reload-plugins` once, so the crew's MCP server and hooks start with the new binary. If the install fails, show
   its message and offer the cargo route below.
5. On no: install nothing. Say that people with a Rust toolchain can build it instead with
   `cargo install --git https://github.com/dangerdevoloper-cloud/crewhall_ai`, and that `/crewhall:setup` can be run
   again at any time.
