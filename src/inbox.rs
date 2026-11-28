//! `crewhall inbox list|send|read`. Owner: Dana. Storage helpers are in `core`.

use anyhow::{Result, bail};

use crate::cli::InboxCmd;
use crate::ctx::Ctx;

pub fn run(_ctx: &Ctx, _cmd: &InboxCmd) -> Result<()> {
    bail!("not built yet: inbox")
}
