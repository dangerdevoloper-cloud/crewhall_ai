//! `crewhall init`: create crew/ from templates, detect the gate steps, create the config home. Owner: Cole.

use anyhow::{Result, bail};

use crate::cli::InitArgs;
use crate::ctx::Ctx;

pub fn run(_ctx: &Ctx, _args: &InitArgs) -> Result<()> {
    bail!("not built yet: init")
}
