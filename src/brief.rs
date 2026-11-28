//! `crewhall brief new|lint`. Owner: Cole.

use anyhow::{Result, bail};

use crate::cli::BriefCmd;
use crate::ctx::Ctx;

pub fn run(_ctx: &Ctx, _cmd: &BriefCmd) -> Result<()> {
    bail!("not built yet: brief")
}

/// Problems that stop a brief from being assigned; empty means ready.
/// Stub: accepts everything until the real lint lands.
pub fn lint_text(_text: &str) -> Vec<String> {
    vec![]
}
