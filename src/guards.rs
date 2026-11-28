//! Usage and the budget, the heavy-job lock, the disk guard and the context-refresh check (D14.3, D14.4). Owner: Hank.

use anyhow::{Result, bail};

use crate::ctx::Ctx;

pub fn budget(_ctx: &Ctx) -> Result<()> {
    bail!("not built yet: budget")
}
/// Returns the command's exit code.
pub fn heavy(_ctx: &Ctx, _command: &[String]) -> Result<i32> {
    bail!("not built yet: heavy")
}
