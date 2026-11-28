// Removed once every stubbed module is built (the stubs leave shared helpers unused for now).
#![allow(dead_code)]

mod brief;
mod claims;
mod cli;
mod core;
mod crew;
mod ctx;
mod gate;
mod git;
mod guard;
mod hook;
mod inbox;
mod init;
mod model;
mod status;
mod store;
mod tasks;

use clap::Parser;
use cli::{Cli, Cmd};
use ctx::Ctx;

fn main() {
    let cli = Cli::parse();
    match dispatch(cli.cmd) {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("crewhall: {e:#}");
            std::process::exit(1);
        }
    }
}

fn dispatch(cmd: Cmd) -> anyhow::Result<i32> {
    // Commands that must work before or without crew/.
    match &cmd {
        Cmd::Hook(a) => return hook::run(a),
        Cmd::Guard(g) => return guard::run(g).map(|_| 0),
        Cmd::Init(a) => return init::run(&Ctx::from_cwd()?, a).map(|_| 0),
        _ => {}
    }
    let ctx = Ctx::from_cwd()?;
    ctx.require_init()?;
    match cmd {
        Cmd::Crew(c) => crew::run(&ctx, &c)?,
        Cmd::Brief(b) => brief::run(&ctx, &b)?,
        Cmd::Assign(a) => tasks::assign(&ctx, &a)?,
        Cmd::Inbox(i) => inbox::run(&ctx, &i)?,
        Cmd::Handover(h) => tasks::handover(&ctx, &h)?,
        Cmd::Accept(t) => tasks::accept(&ctx, &t)?,
        Cmd::SendBack(s) => tasks::send_back(&ctx, &s)?,
        Cmd::Gate(g) => gate::gate(&ctx, &g)?,
        Cmd::Merge => gate::merge(&ctx)?,
        Cmd::Claim(c) => claims::claim(&ctx, &c)?,
        Cmd::Release(c) => claims::release(&ctx, &c)?,
        Cmd::Claims => claims::list(&ctx)?,
        Cmd::Status => status::run(&ctx)?,
        Cmd::Tracker => tasks::tracker(&ctx)?,
        Cmd::Hook(_) | Cmd::Guard(_) | Cmd::Init(_) => unreachable!(),
    }
    Ok(0)
}
