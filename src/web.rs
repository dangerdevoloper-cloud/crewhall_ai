//! `crewhall notepad`: the local web app (notepad and console) over the crew/ files. Owner: Jack.

use anyhow::{Result, bail};

use crate::cli::NotepadArgs;
use crate::ctx::Ctx;

pub fn serve(_ctx: &Ctx, _a: &NotepadArgs) -> Result<()> {
    bail!("not built yet: notepad")
}
