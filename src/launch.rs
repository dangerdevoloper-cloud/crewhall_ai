//! Worker sessions in tmux windows (D20): launch, stop, say, peek, grid, and `run` for other CLIs (D11). Owner: Eve.

use anyhow::{Result, bail};

use crate::cli::LaunchArgs;
use crate::ctx::Ctx;

pub fn launch(_ctx: &Ctx, _a: &LaunchArgs) -> Result<()> {
    bail!("not built yet: launch")
}
pub fn stop(_ctx: &Ctx, _worker: &str) -> Result<()> {
    bail!("not built yet: stop")
}
pub fn say(_ctx: &Ctx, _worker: &str, _text: &str) -> Result<()> {
    bail!("not built yet: say")
}
pub fn peek(_ctx: &Ctx, _worker: &str, _lines: usize) -> Result<()> {
    bail!("not built yet: peek")
}
pub fn grid(_ctx: &Ctx) -> Result<()> {
    bail!("not built yet: grid")
}
/// Returns the wrapped command's exit code.
pub fn run(_ctx: &Ctx, _worker: &str, _command: &[String]) -> Result<i32> {
    bail!("not built yet: run")
}
