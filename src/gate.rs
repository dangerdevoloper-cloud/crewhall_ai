//! `crewhall gate` and `crewhall merge`. Owner: Ben.

use anyhow::{Result, bail};

use crate::cli::GateArgs;
use crate::ctx::Ctx;

pub fn gate(_ctx: &Ctx, _a: &GateArgs) -> Result<()> {
    bail!("not built yet: gate")
}

pub fn merge(_ctx: &Ctx) -> Result<()> {
    bail!("not built yet: merge")
}
