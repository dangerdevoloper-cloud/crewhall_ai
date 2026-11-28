//! Mode, the tool doctor, the specialists' schedule and the main-branch push lock (D2, D8, D13). Owner: Liam.

use anyhow::{Result, bail};

use crate::cli::{DoctorArgs, SpecialistsCmd};
use crate::ctx::Ctx;

pub fn mode(_ctx: &Ctx, _value: Option<&str>) -> Result<()> {
    bail!("not built yet: mode")
}
pub fn doctor(_ctx: &Ctx, _a: &DoctorArgs) -> Result<()> {
    bail!("not built yet: doctor")
}
pub fn specialists(_ctx: &Ctx, _c: &SpecialistsCmd) -> Result<()> {
    bail!("not built yet: specialists")
}
/// Returns the exit code for git (non-zero refuses the push).
pub fn pre_push(_ctx: &Ctx, _remote: Option<&str>) -> Result<i32> {
    bail!("not built yet: pre-push")
}
