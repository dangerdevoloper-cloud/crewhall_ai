//! The owner-only list (D3): commands no conductor or worker may run. Owner: Ava.

use anyhow::{Result, bail};

use crate::cli::GuardCmd;

pub fn run(_cmd: &GuardCmd) -> Result<()> {
    bail!("not built yet: guard")
}
