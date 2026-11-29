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
mod transcript;
mod wait;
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

/// Commands only the conductor (or the owner at a terminal) may run. A worker session carries `CREWHALL_WORKER`;
/// from there these are refused, so a worker cannot review, gate or merge its own work, change the mode, or answer
/// another session's prompts (D2).
fn conductor_only(cmd: &Cmd) -> Option<&'static str> {
    Some(match cmd {
        Cmd::Assign(_) => "assign",
        Cmd::Accept(_) => "accept",
        Cmd::SendBack(_) => "send-back",
        Cmd::Gate(_) => "gate",
        Cmd::Merge => "merge",
        Cmd::MainCheck => "main-check",
        Cmd::Unfreeze => "unfreeze",
        Cmd::Mode { value: Some(_) } => "mode",
        Cmd::Wait { .. } => "wait",
        Cmd::Grant { .. } => "grant",
        Cmd::Allow { .. } => "allow",
        Cmd::Deny { .. } => "deny",
        Cmd::Say { .. } => "say",
        Cmd::Launch(_) => "launch",
        Cmd::Stop { .. } => "stop",
        Cmd::Decide(_) => "decide",
        Cmd::Confirm { .. } => "confirm",
        Cmd::Crew(cli::CrewCmd::Add(_) | cli::CrewCmd::Rename { .. } | cli::CrewCmd::Remove { .. }) => "crew",
        Cmd::Doctor(a) if a.install.is_some() => "doctor --install",
        Cmd::Specialists(cli::SpecialistsCmd::Done { .. }) => "specialists done",
        Cmd::Telegram(_) => "telegram",
        Cmd::Notepad(_) => "notepad",
        Cmd::Init(_) => "init",
        _ => return None,
    })
}

fn refuse_for_workers(cmd: &Cmd, worker: Option<&str>) -> anyhow::Result<()> {
    if let (Some(name), Some(w)) = (
        conductor_only(cmd),
        worker.filter(|w| !w.is_empty() && *w != "conductor"),
    ) {
        anyhow::bail!(
            "`crewhall {name}` is the conductor's; {w} is a worker. Hand over or message the conductor instead."
        );
    }
    Ok(())
}

fn dispatch(cmd: Cmd) -> anyhow::Result<i32> {
    let worker = std::env::var("CREWHALL_WORKER").ok();
    refuse_for_workers(&cmd, worker.as_deref())?;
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
        Cmd::Inbox(i) => inbox::run(&ctx, &i, worker.as_deref())?,
        Cmd::Handover(h) => tasks::handover(&ctx, &h)?,
        Cmd::Accept(t) => tasks::accept(&ctx, &t)?,
        Cmd::SendBack(s) => tasks::send_back(&ctx, &s)?,
        Cmd::Gate(g) => gate::gate(&ctx, &g)?,
        Cmd::Merge => gate::merge(&ctx)?,
        Cmd::Claim(c) => claims::claim(&ctx, &c)?,
        Cmd::Release(c) => claims::release(&ctx, &c)?,
        Cmd::Claims => claims::list(&ctx)?,
        Cmd::Status(j) => status::run(&ctx, j.json)?,
        Cmd::Tracker => tasks::tracker(&ctx)?,
        Cmd::Launch(a) => launch::launch(&ctx, &a)?,
        Cmd::Stop { worker } => launch::stop(&ctx, &worker)?,
        Cmd::Say { worker, text } => launch::say(&ctx, &worker, &text)?,
        Cmd::Peek { worker, lines } => launch::peek(&ctx, &worker, lines)?,
        Cmd::Allow { worker } => launch::answer_permission(&ctx, &worker, true)?,
        Cmd::Deny { worker } => launch::answer_permission(&ctx, &worker, false)?,
        Cmd::Grid { open, refresh } => launch::grid(&ctx, open, refresh)?,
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
        Cmd::Wait { max_minutes } => wait::run(&ctx, max_minutes)?,
        Cmd::Grant { kind, minutes } => println!("{}", guard::grant(&ctx, &kind, minutes, chrono::Local::now())?),
        Cmd::Grants => print!("{}", guard::grants_text(&ctx, chrono::Local::now())?),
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

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    fn parse(args: &[&str]) -> Cmd {
        Cli::parse_from(std::iter::once("crewhall").chain(args.iter().copied())).cmd
    }

    #[test]
    fn a_worker_cannot_review_gate_merge_or_steer() {
        for a in [
            &["accept", "R1"][..],
            &["send-back", "R1", "--reason", "x"],
            &["gate"],
            &["merge"],
            &["unfreeze"],
            &["mode", "auto"],
            &["allow", "ben"],
            &["say", "ben", "hi"],
            &["crew", "add", "Zed"],
            &["confirm", "D1"],
            &["init"],
            &["init", "--force"],
        ] {
            assert!(refuse_for_workers(&parse(a), Some("ava")).is_err(), "{a:?}");
            assert!(refuse_for_workers(&parse(a), None).is_ok(), "{a:?}");
            assert!(refuse_for_workers(&parse(a), Some("conductor")).is_ok(), "{a:?}");
        }
        for a in [
            &[
                "handover",
                "R1",
                "--from",
                "ava",
                "--sha",
                "s",
                "--what",
                "w",
                "--ran",
                "r",
                "--not-run",
                "n",
                "--found",
                "f",
                "--shared",
                "s",
                "--screens",
                "s",
            ][..],
            &["inbox", "list", "--for", "ava"],
            &["status"],
            &["status", "--json"],
            &["mode"],
            &["grants"],
            &["claim", "a.txt", "--worker", "ava"],
        ] {
            assert!(refuse_for_workers(&parse(a), Some("ava")).is_ok(), "{a:?}");
        }
    }

    #[test]
    fn r18a_mode_founder_wait_and_grant_parse_and_stay_off_workers() {
        for a in [
            &["mode", "founder"][..],
            &["wait"],
            &["grant", "deploy"],
            &["grant", "restart", "--minutes", "5"],
        ] {
            assert!(refuse_for_workers(&parse(a), Some("ava")).is_err(), "{a:?}");
            assert!(refuse_for_workers(&parse(a), None).is_ok(), "{a:?}");
        }
        assert!(matches!(parse(&["wait"]), Cmd::Wait { max_minutes: 9 }));
        assert!(matches!(
            parse(&["wait", "--max-minutes", "1"]),
            Cmd::Wait { max_minutes: 1 }
        ));
        let from = |a: &[&str]| Cli::try_parse_from(std::iter::once("crewhall").chain(a.iter().copied()));
        assert!(from(&["wait", "--max-minutes", "10"]).is_err(), "at most 9 minutes");
        assert!(from(&["wait", "--max-minutes", "0"]).is_err());
        assert!(matches!(parse(&["grant", "deploy"]), Cmd::Grant { minutes: 120, .. }));
        assert!(matches!(
            parse(&["status", "--json"]),
            Cmd::Status(cli::JsonFlag { json: true })
        ));
    }
}
