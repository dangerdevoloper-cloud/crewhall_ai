//! The task lifecycle: assign, hand-over, accept, send back, and the rendered tracker. Owner: Dana.

use anyhow::{Result, bail};

use crate::cli::{AssignArgs, HandoverArgs, SendBackArgs, TaskRef};
use crate::ctx::Ctx;

pub fn assign(_ctx: &Ctx, _a: &AssignArgs) -> Result<()> {
    bail!("not built yet: assign")
}

pub fn handover(_ctx: &Ctx, _a: &HandoverArgs) -> Result<()> {
    bail!("not built yet: handover")
}

pub fn accept(_ctx: &Ctx, _a: &TaskRef) -> Result<()> {
    bail!("not built yet: accept")
}

pub fn send_back(_ctx: &Ctx, _a: &SendBackArgs) -> Result<()> {
    bail!("not built yet: send-back")
}

pub fn tracker(_ctx: &Ctx) -> Result<()> {
    bail!("not built yet: tracker")
}
