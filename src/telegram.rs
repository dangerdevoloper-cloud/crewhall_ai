//! Notifications and the Telegram bot (D14.2, D15). Owner: Ivy.

use anyhow::{Result, bail};

use crate::cli::TelegramCmd;
use crate::ctx::Ctx;

pub fn notify(_ctx: &Ctx, _text: &str) -> Result<()> {
    bail!("not built yet: notify")
}
pub fn run(_ctx: &Ctx, _c: &TelegramCmd) -> Result<()> {
    bail!("not built yet: telegram")
}
