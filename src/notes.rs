//! The conductor's notes and timed check: tick, summary, recover, decisions, lessons, now.md, main check and the
//! merge freeze. Owner: Gina.

use anyhow::{Result, bail};

use crate::cli::DecideArgs;
use crate::ctx::Ctx;

pub fn tick(_ctx: &Ctx, _json: bool) -> Result<()> {
    bail!("not built yet: tick")
}
pub fn summary(_ctx: &Ctx, _json: bool) -> Result<()> {
    bail!("not built yet: summary")
}
pub fn recover(_ctx: &Ctx) -> Result<()> {
    bail!("not built yet: recover")
}
pub fn decide(_ctx: &Ctx, _a: &DecideArgs) -> Result<()> {
    bail!("not built yet: decide")
}
pub fn confirm(_ctx: &Ctx, _id: &str) -> Result<()> {
    bail!("not built yet: confirm")
}
pub fn lesson(_ctx: &Ctx, _text: &str, _universal: bool) -> Result<()> {
    bail!("not built yet: lesson")
}
pub fn now(_ctx: &Ctx) -> Result<()> {
    bail!("not built yet: now")
}
pub fn main_check(_ctx: &Ctx) -> Result<()> {
    bail!("not built yet: main-check")
}
pub fn unfreeze(_ctx: &Ctx) -> Result<()> {
    bail!("not built yet: unfreeze")
}
