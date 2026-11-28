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
/// The last `lines` lines of a worker's screen (tmux) or log (background session). Used by the web console.
pub fn capture(_ctx: &Ctx, _worker: &str, _lines: usize) -> Result<String> {
    bail!("not built yet: capture")
}
/// Type `text` into a worker's session once its input line is ready. Used by `say` and the web console.
pub fn send(_ctx: &Ctx, _worker: &str, _text: &str) -> Result<()> {
    bail!("not built yet: send")
}
pub fn grid(_ctx: &Ctx) -> Result<()> {
    bail!("not built yet: grid")
}
/// Returns the wrapped command's exit code.
pub fn run(_ctx: &Ctx, _worker: &str, _command: &[String]) -> Result<i32> {
    bail!("not built yet: run")
}
