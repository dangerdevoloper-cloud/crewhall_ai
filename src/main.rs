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
mod guards;
mod hook;
mod inbox;
mod init;
mod launch;
mod mcp;
mod model;
mod notes;
mod report;
mod setup;
mod status;
mod store;
mod tasks;
mod telegram;
mod web;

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
        Cmd::Mcp => return mcp::run().map(|_| 0),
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
        Cmd::Launch(a) => launch::launch(&ctx, &a)?,
        Cmd::Stop { worker } => launch::stop(&ctx, &worker)?,
        Cmd::Say { worker, text } => launch::say(&ctx, &worker, &text)?,
        Cmd::Peek { worker, lines } => launch::peek(&ctx, &worker, lines)?,
        Cmd::Allow { worker } => launch::answer_permission(&ctx, &worker, true)?,
        Cmd::Deny { worker } => launch::answer_permission(&ctx, &worker, false)?,
        Cmd::Grid => launch::grid(&ctx)?,
        Cmd::Run { worker, command } => return launch::run(&ctx, &worker, &command),
        Cmd::Tick(j) => notes::tick(&ctx, j.json)?,
        Cmd::Summary(j) => notes::summary(&ctx, j.json)?,
        Cmd::Recover => notes::recover(&ctx)?,
        Cmd::Decide(a) => notes::decide(&ctx, &a)?,
        Cmd::Confirm { id } => notes::confirm(&ctx, &id)?,
        Cmd::Lesson { text, universal } => notes::lesson(&ctx, &text, universal)?,
        Cmd::Now => notes::now(&ctx)?,
        Cmd::MainCheck => notes::main_check(&ctx)?,
        Cmd::Unfreeze => notes::unfreeze(&ctx)?,
        Cmd::Mode { value } => setup::mode(&ctx, value.as_deref())?,
        Cmd::Budget => guards::budget(&ctx)?,
        Cmd::Heavy { command } => return guards::heavy(&ctx, &command),
        Cmd::Doctor(a) => setup::doctor(&ctx, &a)?,
        Cmd::Specialists(c) => setup::specialists(&ctx, &c)?,
        Cmd::PrePush { remote, .. } => return setup::pre_push(&ctx, remote.as_deref()),
        Cmd::Notify { text } => telegram::notify(&ctx, &text)?,
        Cmd::Telegram(c) => telegram::run(&ctx, &c)?,
        Cmd::Notepad(a) => web::serve(&ctx, &a)?,
        Cmd::Hook(_) | Cmd::Guard(_) | Cmd::Init(_) | Cmd::Mcp => unreachable!(),
    }
    Ok(0)
}
