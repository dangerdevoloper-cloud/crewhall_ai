//! `crewhall hook <event>`: Claude Code hooks call this with the event JSON on stdin. Owner: Ava.

use anyhow::{Result, bail};

use crate::cli::HookArgs;

/// Returns the process exit code (2 blocks a tool call in Claude Code).
pub fn run(_a: &HookArgs) -> Result<i32> {
    bail!("not built yet: hook")
}
