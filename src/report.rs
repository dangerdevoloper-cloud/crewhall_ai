//! One structured picture of the crew, built only from the files (no model, D16). The tick, the summary, the
//! Telegram bot and the web console all read this instead of each walking the files their own way.

use anyhow::Result;
use serde::Serialize;

use crate::core;
use crate::ctx::Ctx;
use crate::model::{Frozen, GateResult, MessageKind, RunState, Settings, TaskState};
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

pub fn load_frozen(ctx: &Ctx) -> Result<Option<Frozen>> {
    store::read_json(&ctx.run_dir().join("frozen.json"))
}

pub fn build(ctx: &Ctx) -> Result<Report> {
    let settings = load_settings(ctx)?;
    let crew = core::load_crew(ctx)?;
    let tasks: Vec<TaskView> = core::load_tasks(ctx)?
        .tasks
        .into_iter()
        .map(|t| TaskView {
            id: t.id,
            title: t.title,
            worker: t.worker,
            branch: t.branch,
            state: task_state_name(t.state).into(),
            sha: t.sha,
            updated: t.updated,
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
    fn a_waiting_worker_is_an_item_in_ask_mode() {
        let e = env();
        add_worker(&e.ctx, "Ava");
        core::write_state(&e.ctx, "ava", RunState::Waiting, "Notification", None).unwrap();
        let r = build(&e.ctx).unwrap();
        assert_eq!(r.workers[0].state, "waiting");
        assert_eq!(r.waiting.len(), 1);
    }
}
