//! File claims (D6): one worker edits a file at a time. Owner: Ava.

use anyhow::{Result, bail};

use crate::cli::ClaimArgs;
use crate::ctx::Ctx;

pub fn claim(_ctx: &Ctx, _a: &ClaimArgs) -> Result<()> {
    bail!("not built yet: claim")
}

pub fn release(_ctx: &Ctx, _a: &ClaimArgs) -> Result<()> {
    bail!("not built yet: release")
}

pub fn list(_ctx: &Ctx) -> Result<()> {
    bail!("not built yet: claims")
}
