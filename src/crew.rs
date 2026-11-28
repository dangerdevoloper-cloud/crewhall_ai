//! `crewhall crew add|list|rename|remove`. Owner: Cole. Storage helpers are in `core`.

use anyhow::{Result, bail};

use crate::cli::CrewCmd;
use crate::ctx::Ctx;

pub fn run(_ctx: &Ctx, _cmd: &CrewCmd) -> Result<()> {
    bail!("not built yet: crew")
}
