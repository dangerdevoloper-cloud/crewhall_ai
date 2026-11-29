//! One structured picture of the crew, built only from the files (no model, D16). The tick, the summary, the
//! Telegram bot and the web console all read this instead of each walking the files their own way.

use anyhow::Result;
use serde::Serialize;

use crate::core;
use crate::ctx::Ctx;
use crate::model::{
    FounderSince, Frozen, GateResult, MessageKind, Mode, RunState, Sessions, Settings, TaskState, Usage, WorkerUsage,
};
use crate::store;

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct WorkerView {
    pub id: String,
    pub name: String,
    pub cli: String,
    /// busy, idle, waiting, limit, stopped or unknown.
    pub state: String,
    pub since: Option<String>,
    pub tasks: Vec<TaskView>,
    pub unread: usize,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub areas: Vec<String>,
    /// How full the context is, from today's usage file; none without a known window.
    pub context_pct: Option<u8>,
    /// The tmux target, or "background"; none when no session is recorded.
    pub session: Option<String>,
    /// When the oldest running or sent-back task was created.
    pub task_started: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct TaskView {
    pub id: String,
    pub title: String,
    pub worker: String,
    pub branch: String,
    /// running, handed_over, sent_back, accepted or merged.
    pub state: String,
    pub sha: Option<String>,
    pub updated: String,
    /// The brief's path, relative to the repository root.
    pub brief: String,
}

/// Something only the owner can settle, or that waits for the owner in "ask me" mode.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct WaitItem {
    /// owner_only, handover, question, proposal, alert, waiting
    pub kind: String,
    pub from: String,
    pub task: Option<String>,
    pub text: String,
    /// The inbox message id, when the item is a message.
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Report {
    pub settings: Settings,
    pub workers: Vec<WorkerView>,
    pub tasks: Vec<TaskView>,
    pub conductor_unread: usize,
    pub owner_unread: usize,
    /// Items for the owner: always the owner-only ones; in ask mode also hand-overs, questions and waiting workers.
    pub waiting: Vec<WaitItem>,
    pub last_gate: Option<GateResult>,
    pub frozen: Option<Frozen>,
    /// How full the conductor's own context is, from today's usage (the hooks count the conductor too).
    pub conductor_context_pct: Option<u8>,
}

fn run_state_name(s: RunState) -> &'static str {
    match s {
        RunState::Busy => "busy",
        RunState::Idle => "idle",
        RunState::Waiting => "waiting",
        RunState::Limit => "limit",
        RunState::Stopped => "stopped",
    }
}

pub fn task_state_name(s: TaskState) -> &'static str {
    match s {
        TaskState::Running => "running",
        TaskState::HandedOver => "handed_over",
        TaskState::SentBack => "sent_back",
        TaskState::Accepted => "accepted",
        TaskState::Merged => "merged",
    }
}

pub fn load_settings(ctx: &Ctx) -> Result<Settings> {
    store::read_toml(&ctx.crew.join("settings.toml"))
}

pub fn save_settings(ctx: &Ctx, s: &Settings) -> Result<()> {
    store::write_toml(&ctx.crew.join("settings.toml"), s)
}

/// Set who decides (D2, D28). Accepts "ask", or "founder" and its old name "auto". Switching founder mode on records
/// when, for the conductor's "the owner is back" line; ask mode clears the record.
pub fn set_mode(ctx: &Ctx, value: &str) -> Result<Mode> {
    let mode = match value.trim().to_lowercase().as_str() {
        "ask" | "ask me" => Mode::Ask,
        "founder" | "founder mode" | "auto" | "conductor" | "conductor decides" => Mode::Founder,
        other => anyhow::bail!("mode must be ask or founder, not {other:?}"),
    };
    store::with_lock(&ctx.locks_dir().join("settings.lock"), || {
        let mut s = load_settings(ctx)?;
        s.mode = mode;
        save_settings(ctx, &s)?;
        let since = (mode == Mode::Founder).then(|| FounderSince {
            since: crate::ctx::now(),
            back_told: false,
        });
        store::write_json(&founder_file(ctx), &since)
    })?;
    Ok(mode)
}

fn founder_file(ctx: &Ctx) -> std::path::PathBuf {
    ctx.state_dir().join("_founder.json")
}

/// When founder mode was last switched on; none in ask mode, or when it was set before R18a.
pub fn founder_since(ctx: &Ctx) -> Result<Option<FounderSince>> {
    store::read_json(&founder_file(ctx))
}

/// The time founder mode began, the first time this is asked since it began; none after that.
pub fn tell_back_once(ctx: &Ctx) -> Result<Option<String>> {
    store::with_lock(&ctx.locks_dir().join("settings.lock"), || {
        let Some(mut f) = founder_since(ctx)?.filter(|f| !f.back_told) else {
            return Ok(None);
        };
        f.back_told = true;
        store::write_json(&founder_file(ctx), &Some(&f))?;
        Ok(Some(f.since))
    })
}

/// The owner settles an owner-only request (D3): `done` means the owner did it by hand. The request is marked read
/// for the owner and the conductor, and the worker that asked is told.
pub fn resolve_owner_only(ctx: &Ctx, message_id: &str, done: bool) -> Result<()> {
    let already = core::messages_for(ctx, "owner", false)?
        .into_iter()
        .chain(core::messages_for(ctx, "conductor", false)?)
        .find(|m| m.id == message_id)
        .is_some_and(|m| m.read_by.iter().any(|r| r == "owner"));
    if already {
        anyhow::bail!("{message_id} is already settled");
    }
    let m = core::mark_read(ctx, message_id, "owner")?;
    if m.kind != MessageKind::OwnerOnly {
        anyhow::bail!("{message_id} is not an owner-only request");
    }
    core::mark_read(ctx, message_id, "conductor")?;
    let body = if done {
        format!("The owner did it by hand: {}", m.body.lines().next().unwrap_or(""))
    } else {
        format!(
            "The owner declined: {}. Carry on without it.",
            m.body.lines().next().unwrap_or("")
        )
    };
    core::post(
        ctx,
        crate::model::Message {
            id: String::new(),
            from: "owner".into(),
            to: m.from.clone(),
            kind: MessageKind::Note,
            task: m.task.clone(),
            body,
            handover: None,
            created: String::new(),
            read_by: vec![],
        },
    )?;
    Ok(())
}

pub fn load_frozen(ctx: &Ctx) -> Result<Option<Frozen>> {
    store::read_json(&ctx.run_dir().join("frozen.json"))
}

/// `context_tokens` as a share of the window, capped at 100; none for an unknown (zero) window.
fn context_pct(u: &WorkerUsage) -> Option<u8> {
    (u.context_window > 0).then(|| (u.context_tokens * 100 / u.context_window).min(100) as u8)
}

pub fn build(ctx: &Ctx) -> Result<Report> {
    let settings = load_settings(ctx)?;
    let crew = core::load_crew(ctx)?;
    let today = chrono::Local::now().format("%Y-%m-%d");
    let usage: Usage = store::read_json(&ctx.run_dir().join("usage").join(format!("{today}.json")))?;
    // Read without the sessions lock: writes are atomic, and the report stays free of side effects.
    let sessions: Sessions = store::read_json(&ctx.run_dir().join("sessions.json"))?;
    let all_tasks = core::load_tasks(ctx)?.tasks;
    let task_started = |worker: &str| {
        all_tasks
            .iter()
            .filter(|t| t.worker == worker && matches!(t.state, TaskState::Running | TaskState::SentBack))
            .map(|t| t.created.clone())
            .min()
    };
    let tasks: Vec<TaskView> = all_tasks
        .iter()
        .cloned()
        .map(|t| TaskView {
            id: t.id,
            title: t.title,
            worker: t.worker,
            branch: t.branch,
            state: task_state_name(t.state).into(),
            sha: t.sha,
            updated: t.updated,
            brief: t.brief,
        })
        .collect();

    let mut workers = vec![];
    let mut waiting = vec![];
    let ask = settings.mode == crate::model::Mode::Ask;
    for w in &crew.workers {
        let st = core::read_state(ctx, &w.id)?;
        let state = st.as_ref().map(|s| run_state_name(s.state)).unwrap_or("unknown");
        if ask && state == "waiting" {
            waiting.push(WaitItem {
                kind: "waiting".into(),
                from: w.id.clone(),
                task: None,
                text: format!("{} is waiting for a permission or an answer", w.name),
                message: None,
            });
        }
        workers.push(WorkerView {
            id: w.id.clone(),
            name: w.name.clone(),
            cli: w.cli.clone(),
            state: state.into(),
            since: st.map(|s| s.since),
            tasks: tasks
                .iter()
                .filter(|t| t.worker == w.id && t.state != "merged")
                .cloned()
                .collect(),
            unread: core::messages_for(ctx, &w.id, true)?.len(),
            model: w.model.clone(),
            effort: w.effort.clone(),
            areas: w.areas.clone(),
            context_pct: usage.workers.get(&w.id).and_then(context_pct),
            session: sessions
                .sessions
                .iter()
                .find(|r| r.worker == w.id)
                .map(|r| r.tmux_target.clone().unwrap_or_else(|| "background".into())),
            task_started: task_started(&w.id),
        });
    }

    let conductor_msgs = core::messages_for(ctx, "conductor", true)?;
    let owner_msgs = core::messages_for(ctx, "owner", true)?;
    for m in conductor_msgs.iter().chain(owner_msgs.iter()) {
        let kind = match m.kind {
            MessageKind::OwnerOnly => "owner_only",
            MessageKind::Alert => "alert",
            MessageKind::Handover if ask => "handover",
            MessageKind::Question if ask => "question",
            MessageKind::Proposal if ask => "proposal",
            _ => continue,
        };
        waiting.push(WaitItem {
            kind: kind.into(),
            from: m.from.clone(),
            task: m.task.clone(),
            text: m.body.lines().next().unwrap_or("").to_string(),
            message: Some(m.id.clone()),
        });
    }

    Ok(Report {
        settings,
        workers,
        tasks,
        conductor_unread: conductor_msgs.len(),
        owner_unread: owner_msgs.len(),
        waiting,
        last_gate: store::read_json::<Option<GateResult>>(&ctx.gates_dir().join("latest.json"))?,
        frozen: load_frozen(ctx)?,
        conductor_context_pct: usage.workers.get("conductor").and_then(context_pct),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::testing::{add_worker, env};
    use crate::model::Message;

    fn msg(to: &str, kind: MessageKind) -> Message {
        Message {
            id: String::new(),
            from: "ava".into(),
            to: to.into(),
            kind,
            task: Some("R1".into()),
            body: "first line\nmore".into(),
            handover: None,
            created: String::new(),
            read_by: vec![],
        }
    }

    #[test]
    fn owner_only_items_show_in_both_modes_and_handovers_only_in_ask() {
        let e = env();
        add_worker(&e.ctx, "Ava");
        core::post(&e.ctx, msg("owner", MessageKind::OwnerOnly)).unwrap();
        core::post(&e.ctx, msg("conductor", MessageKind::Handover)).unwrap();
        let r = build(&e.ctx).unwrap();
        let kinds: Vec<_> = r.waiting.iter().map(|w| w.kind.as_str()).collect();
        assert_eq!(kinds, vec!["handover", "owner_only"]);
        assert_eq!(r.workers[0].state, "unknown");

        std::fs::write(e.ctx.crew.join("settings.toml"), "mode = \"auto\"\n").unwrap();
        let r = build(&e.ctx).unwrap();
        let kinds: Vec<_> = r.waiting.iter().map(|w| w.kind.as_str()).collect();
        assert_eq!(kinds, vec!["owner_only"]);
        assert_eq!(r.waiting[0].text, "first line");
    }

    #[test]
    fn resolving_an_owner_only_request_tells_the_worker() {
        let e = env();
        add_worker(&e.ctx, "Ava");
        let id = core::post(&e.ctx, msg("owner", MessageKind::OwnerOnly)).unwrap();
        resolve_owner_only(&e.ctx, &id, false).unwrap();
        assert!(build(&e.ctx).unwrap().waiting.is_empty());
        let told = core::messages_for(&e.ctx, "ava", true).unwrap();
        assert_eq!(told.len(), 1);
        assert!(told[0].body.starts_with("The owner declined: first line"));
        assert!(
            resolve_owner_only(&e.ctx, &id, true).is_err(),
            "a second press settles nothing"
        );
        assert_eq!(core::messages_for(&e.ctx, "ava", false).unwrap().len(), 1);
    }

    #[test]
    fn mode_is_saved() {
        let e = env();
        assert_eq!(set_mode(&e.ctx, "founder").unwrap(), crate::model::Mode::Founder);
        assert_eq!(load_settings(&e.ctx).unwrap().mode, crate::model::Mode::Founder);
        assert!(set_mode(&e.ctx, "maybe").is_err());
    }

    // R18a item 1: "auto" is the old name of founder mode, on the command line and in settings.toml.
    #[test]
    fn r18a_auto_is_an_alias_of_founder() {
        let e = env();
        assert_eq!(set_mode(&e.ctx, "auto").unwrap(), crate::model::Mode::Founder);
        let text = std::fs::read_to_string(e.ctx.crew.join("settings.toml")).unwrap();
        assert!(text.contains("mode = \"founder\""), "{text}");
        std::fs::write(e.ctx.crew.join("settings.toml"), "mode = \"auto\"\n").unwrap();
        assert_eq!(load_settings(&e.ctx).unwrap().mode, crate::model::Mode::Founder);
        let err = set_mode(&e.ctx, "maybe").unwrap_err().to_string();
        assert!(err.contains("ask or founder"), "{err}");
    }

    // R18a item 5: switching founder mode on records when; ask mode clears it.
    #[test]
    fn r18a_founder_mode_records_when_it_began() {
        let e = env();
        assert_eq!(founder_since(&e.ctx).unwrap(), None);
        set_mode(&e.ctx, "founder").unwrap();
        let f = founder_since(&e.ctx).unwrap().unwrap();
        assert!(f.since.starts_with("20") && !f.back_told, "{f:?}");
        set_mode(&e.ctx, "ask").unwrap();
        assert_eq!(founder_since(&e.ctx).unwrap(), None);
    }

    fn task(id: &str, worker: &str, state: TaskState, created: &str) -> crate::model::Task {
        crate::model::Task {
            id: id.into(),
            title: "x".into(),
            worker: worker.into(),
            branch: format!("feat/{}-x", id.to_lowercase()),
            worktree: "/tmp/x".into(),
            brief: "crew/briefs/x.md".into(),
            state,
            sha: None,
            created: created.into(),
            updated: created.into(),
        }
    }

    fn session(worker: &str, target: Option<&str>, id: Option<&str>) -> crate::model::SessionRecord {
        crate::model::SessionRecord {
            worker: worker.into(),
            tmux_target: target.map(String::from),
            cli: "claude".into(),
            worktree: "/tmp/x".into(),
            task: None,
            session_id: id.map(String::from),
            transcript: None,
            started: "2026-11-29T08:00:00Z".into(),
        }
    }

    #[test]
    fn workers_show_model_context_session_and_task_start() {
        let e = env();
        for name in ["Ava", "Ben", "Cy", "Dee"] {
            add_worker(&e.ctx, name);
        }
        let mut crew = core::load_crew(&e.ctx).unwrap();
        crew.workers[0].model = Some("opus".into());
        crew.workers[0].effort = Some("high".into());
        crew.workers[0].areas = vec!["src/web.rs".into()];
        core::save_crew(&e.ctx, &crew).unwrap();

        let usage = |tokens: u64, window: u64| WorkerUsage {
            context_tokens: tokens,
            context_window: window,
            ..Default::default()
        };
        let mut u = Usage::default();
        u.workers.insert("ava".into(), usage(150_000, 200_000));
        u.workers.insert("ben".into(), usage(10, 0));
        u.workers.insert("cy".into(), usage(900_000, 200_000));
        let today = chrono::Local::now().format("%Y-%m-%d").to_string();
        store::write_json(&e.ctx.run_dir().join(format!("usage/{today}.json")), &u).unwrap();
        // An older day's file is not today's context.
        let mut old = Usage::default();
        old.workers.insert("dee".into(), usage(1, 2));
        store::write_json(&e.ctx.run_dir().join("usage/2000-01-01.json"), &old).unwrap();

        let s = Sessions {
            sessions: vec![
                session("ava", Some("crewhall:ava"), None),
                session("ben", None, Some("abc12345")),
            ],
        };
        store::write_json(&e.ctx.run_dir().join("sessions.json"), &s).unwrap();

        core::update_tasks(&e.ctx, |t| {
            t.tasks
                .push(task("R1", "ava", TaskState::HandedOver, "2026-11-29T07:00:00Z"));
            t.tasks
                .push(task("R2", "ava", TaskState::Running, "2026-11-29T10:00:00Z"));
            t.tasks
                .push(task("R3", "ava", TaskState::SentBack, "2026-11-29T09:00:00Z"));
            t.tasks
                .push(task("R4", "ben", TaskState::Accepted, "2026-11-29T06:00:00Z"));
            Ok(())
        })
        .unwrap();

        let r = build(&e.ctx).unwrap();
        let [ava, ben, cy, dee] = &r.workers[..] else {
            panic!("{:?}", r.workers)
        };
        assert_eq!(ava.model.as_deref(), Some("opus"));
        assert_eq!(ava.effort.as_deref(), Some("high"));
        assert_eq!(ava.areas, vec!["src/web.rs".to_string()]);
        assert_eq!(ava.context_pct, Some(75));
        assert_eq!(ava.session.as_deref(), Some("crewhall:ava"));
        assert_eq!(ava.task_started.as_deref(), Some("2026-11-29T09:00:00Z"));

        assert_eq!((ben.model.as_deref(), ben.effort.as_deref()), (None, None));
        assert_eq!(ben.context_pct, None, "a zero window gives no percentage");
        assert_eq!(ben.session.as_deref(), Some("background"));
        assert_eq!(ben.task_started, None, "an accepted task is not open");

        assert_eq!(cy.context_pct, Some(100), "an overfull context is capped at 100");
        assert_eq!(cy.session, None);
        assert_eq!(dee.context_pct, None);

        let json = serde_json::to_value(dee).unwrap();
        for key in ["model", "effort", "areas", "context_pct", "session", "task_started"] {
            assert!(json.get(key).is_some(), "{key} is always in the report: {json}");
        }
    }

    #[test]
    fn a_waiting_worker_is_an_item_in_ask_mode() {
        let e = env();
        add_worker(&e.ctx, "Ava");
        core::write_state(&e.ctx, "ava", RunState::Waiting, "Notification", None).unwrap();
        let r = build(&e.ctx).unwrap();
        assert_eq!(r.workers[0].state, "waiting");
        assert_eq!(r.waiting.len(), 1);
    }
}
