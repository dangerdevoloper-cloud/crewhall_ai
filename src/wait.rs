//! `crewhall wait`: block in the binary, spending no tokens, until something new needs the conductor (D28), and the
//! count that lets the founder-mode Stop hook give way when nothing comes. Owner: Wes.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

use crate::core;
use crate::ctx::Ctx;
use crate::model::{GateResult, MessageKind, RunState, TaskState};
use crate::store;

/// The longest wait: it fits inside the Bash tool's 10-minute limit.
pub const MAX_MINUTES: u64 = 9;
const POLL: Duration = Duration::from_secs(2);
/// Stop blocks in a row with no event in between, after which the Stop hook lets the conductor stop.
const QUIET_BLOCKS: u32 = 3;

/// `.run/state/_wait.json`: what `wait` already reported, and the Stop blocks since the last event.
#[derive(Debug, Default, Serialize, Deserialize)]
struct WaitState {
    #[serde(default)]
    seen: Vec<String>,
    /// Set by the first wait, which counts what was settled before it (gates, owner-only answers) as old.
    #[serde(default)]
    seeded: bool,
    #[serde(default)]
    blocks: u32,
}

fn state_file(ctx: &Ctx) -> std::path::PathBuf {
    ctx.state_dir().join("_wait.json")
}

fn lock(ctx: &Ctx) -> std::path::PathBuf {
    ctx.locks_dir().join("wait.lock")
}

pub fn run(ctx: &Ctx, minutes: u64) -> Result<()> {
    let minutes = minutes.clamp(1, MAX_MINUTES);
    let lines = wait_for(ctx, Duration::from_secs(minutes * 60), POLL)?;
    print!("{}", text(&lines, minutes));
    Ok(())
}

fn text(lines: &[String], minutes: u64) -> String {
    if lines.is_empty() {
        return format!("nothing new in {minutes} minutes\n");
    }
    lines.iter().map(|l| format!("{l}\n")).collect()
}

/// Poll the files every `every` until a new event appears (its lines are returned) or `max` passes (none).
pub fn wait_for(ctx: &Ctx, max: Duration, every: Duration) -> Result<Vec<String>> {
    let deadline = Instant::now() + max;
    loop {
        let lines = news(ctx)?;
        let left = deadline.saturating_duration_since(Instant::now());
        if !lines.is_empty() || left.is_zero() {
            return Ok(lines);
        }
        std::thread::sleep(every.min(left));
    }
}

/// The Stop hook blocked the conductor once more. True to block; false once `QUIET_BLOCKS` blocks came with no
/// event in between, and the count starts again.
pub fn note_stop_block(ctx: &Ctx) -> Result<bool> {
    store::with_lock(&lock(ctx), || {
        let mut s: WaitState = store::read_json(&state_file(ctx))?;
        let block = s.blocks < QUIET_BLOCKS;
        s.blocks = if block { s.blocks + 1 } else { 0 };
        store::write_json(&state_file(ctx), &s)?;
        Ok(block)
    })
}

struct Event {
    key: String,
    line: String,
    /// Settled before the first wait means old news.
    historic: bool,
}

/// The events not reported before. Any new one resets the Stop count.
fn news(ctx: &Ctx) -> Result<Vec<String>> {
    let current = events(ctx)?;
    store::with_lock(&lock(ctx), || {
        let mut s: WaitState = store::read_json(&state_file(ctx))?;
        if !s.seeded {
            s.seen
                .extend(current.iter().filter(|e| e.historic).map(|e| e.key.clone()));
            s.seeded = true;
        }
        let lines: Vec<String> = current
            .iter()
            .filter(|e| !s.seen.contains(&e.key))
            .map(|e| e.line.clone())
            .collect();
        let keys: Vec<String> = current.into_iter().map(|e| e.key).collect();
        let changed = keys != s.seen || !lines.is_empty();
        s.seen = keys;
        if !lines.is_empty() {
            s.blocks = 0;
        }
        if changed || !state_file(ctx).exists() {
            store::write_json(&state_file(ctx), &s)?;
        }
        Ok(lines)
    })
}

fn first_line(body: &str) -> &str {
    body.lines().next().unwrap_or("")
}

/// Everything that can need the conductor now: unread messages to it, owner-only requests the owner settled, a
/// worker waiting, stopped or idle with an open task, and the last gate.
fn events(ctx: &Ctx) -> Result<Vec<Event>> {
    let mut out = vec![];
    for m in core::messages_for(ctx, "conductor", true)? {
        let kind = serde_json::to_value(m.kind)?
            .as_str()
            .unwrap_or("message")
            .replace('_', "-");
        let task = m.task.as_deref().map(|t| format!(" ({t})")).unwrap_or_default();
        out.push(Event {
            key: format!("message:{}", m.id),
            line: format!("{kind} from {}{task}: {} [{}]", m.from, first_line(&m.body), m.id),
            historic: false,
        });
    }
    for m in core::messages_for(ctx, "owner", false)? {
        if m.kind == MessageKind::OwnerOnly && m.read_by.iter().any(|r| r == "owner") {
            out.push(Event {
                key: format!("settled:{}", m.id),
                line: format!("owner-only settled by the owner: {} [{}]", first_line(&m.body), m.id),
                historic: true,
            });
        }
    }
    let tasks = core::load_tasks(ctx)?.tasks;
    for w in core::load_crew(ctx)?.workers {
        let Some(st) = core::read_state(ctx, &w.id)? else {
            continue;
        };
        let name = match st.state {
            RunState::Waiting => "waiting",
            RunState::Stopped => "stopped",
            RunState::Idle => "idle",
            RunState::Busy | RunState::Limit => continue,
        };
        let open: Vec<&str> = tasks
            .iter()
            .filter(|t| t.worker == w.id && matches!(t.state, TaskState::Running | TaskState::SentBack))
            .map(|t| t.id.as_str())
            .collect();
        if open.is_empty() {
            continue;
        }
        out.push(Event {
            key: format!("worker:{}:{name}:{}", w.id, st.since),
            line: format!("{} is {name} with {} open", w.name, open.join(", ")),
            historic: false,
        });
    }
    if let Some(g) = store::read_json::<Option<GateResult>>(&ctx.gates_dir().join("latest.json"))? {
        let verdict = if g.green { "green" } else { "red" };
        out.push(Event {
            key: format!("gate:{}", g.id),
            line: format!("gate {} finished: {verdict}", g.id),
            historic: true,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::testing::{add_worker, env};
    use crate::model::{Message, Task, WorkerState};

    const POLL: Duration = Duration::from_millis(20);
    const QUICK: Duration = Duration::from_millis(60);

    fn msg(from: &str, to: &str, kind: MessageKind, body: &str) -> Message {
        Message {
            id: String::new(),
            from: from.into(),
            to: to.into(),
            kind,
            task: Some("R1".into()),
            body: body.into(),
            handover: None,
            created: String::new(),
            read_by: vec![],
        }
    }

    fn state(ctx: &Ctx, worker: &str, state: RunState, since: &str) {
        let s = WorkerState {
            worker: worker.into(),
            state,
            since: since.into(),
            event: "Stop".into(),
            session_id: None,
        };
        store::write_json(&ctx.state_dir().join(format!("{worker}.json")), &s).unwrap();
    }

    fn gate(ctx: &Ctx, id: &str, green: bool) {
        let g = GateResult {
            id: id.into(),
            started: crate::ctx::now(),
            finished: crate::ctx::now(),
            base: "b".into(),
            tips: vec![],
            merged: None,
            steps: vec![],
            green,
            error: None,
        };
        store::write_json(&ctx.gates_dir().join("latest.json"), &Some(g)).unwrap();
    }

    #[test]
    fn r18a_wait_returns_when_a_message_arrives() {
        let e = env();
        let ctx = e.ctx.clone();
        let poster = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            core::post(
                &ctx,
                msg("ava", "conductor", MessageKind::Handover, "R1 verified at abc\nmore"),
            )
            .unwrap();
        });
        let t = Instant::now();
        let lines = wait_for(&e.ctx, Duration::from_secs(20), POLL).unwrap();
        poster.join().unwrap();
        assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(
            lines[0].starts_with("handover from ava (R1): R1 verified at abc ["),
            "{}",
            lines[0]
        );
        // Reported once: the same unread message is not news again.
        assert!(wait_for(&e.ctx, QUICK, POLL).unwrap().is_empty());
    }

    #[test]
    fn r18a_wait_times_out_with_nothing_new() {
        let e = env();
        let t = Instant::now();
        let lines = wait_for(&e.ctx, Duration::from_millis(120), POLL).unwrap();
        assert!(lines.is_empty());
        assert!(t.elapsed() >= Duration::from_millis(120));
        assert_eq!(text(&lines, 9), "nothing new in 9 minutes\n");
        assert_eq!(text(&["a".into(), "b".into()], 9), "a\nb\n");
    }

    #[test]
    fn r18a_unread_messages_at_start_are_news_but_read_ones_and_the_owners_queue_are_not() {
        let e = env();
        let read = core::post(&e.ctx, msg("ava", "conductor", MessageKind::Question, "old")).unwrap();
        core::mark_read(&e.ctx, &read, "conductor").unwrap();
        core::post(&e.ctx, msg("ava", "owner", MessageKind::Question, "for the owner")).unwrap();
        core::post(
            &e.ctx,
            msg("owner", "conductor", MessageKind::Note, "New task from the owner: x"),
        )
        .unwrap();
        let lines = wait_for(&e.ctx, QUICK, POLL).unwrap();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].starts_with("note from owner (R1): New task from the owner: x"));
    }

    #[test]
    fn r18a_a_worker_idle_waiting_or_stopped_with_an_open_task_is_news_each_time_it_turns() {
        let e = env();
        add_worker(&e.ctx, "Ava");
        add_worker(&e.ctx, "Ben");
        core::update_tasks(&e.ctx, |t| {
            t.tasks.push(Task {
                id: "R1".into(),
                title: "x".into(),
                worker: "ava".into(),
                branch: "feat/r1-x".into(),
                worktree: "/tmp/x".into(),
                brief: "crew/briefs/x.md".into(),
                state: TaskState::Running,
                sha: None,
                created: crate::ctx::now(),
                updated: crate::ctx::now(),
            });
            Ok(())
        })
        .unwrap();
        state(&e.ctx, "ava", RunState::Busy, "2026-11-29T10:00:00Z");
        state(&e.ctx, "ben", RunState::Idle, "2026-11-29T10:00:00Z");
        assert!(
            wait_for(&e.ctx, QUICK, POLL).unwrap().is_empty(),
            "busy, or idle with no task"
        );
        state(&e.ctx, "ava", RunState::Idle, "2026-11-29T10:01:00Z");
        assert_eq!(wait_for(&e.ctx, QUICK, POLL).unwrap(), ["Ava is idle with R1 open"]);
        state(&e.ctx, "ava", RunState::Waiting, "2026-11-29T10:02:00Z");
        assert_eq!(wait_for(&e.ctx, QUICK, POLL).unwrap(), ["Ava is waiting with R1 open"]);
        state(&e.ctx, "ava", RunState::Stopped, "2026-11-29T10:03:00Z");
        assert_eq!(wait_for(&e.ctx, QUICK, POLL).unwrap(), ["Ava is stopped with R1 open"]);
    }

    #[test]
    fn r18a_a_gate_or_an_owner_answer_is_news_only_when_it_comes_after_the_first_wait() {
        let e = env();
        gate(&e.ctx, "g1", true);
        let old = core::post(
            &e.ctx,
            msg("ava", "owner", MessageKind::OwnerOnly, "rm -rf x · deleting"),
        )
        .unwrap();
        crate::report::resolve_owner_only(&e.ctx, &old, false).unwrap();
        assert!(
            wait_for(&e.ctx, QUICK, POLL).unwrap().is_empty(),
            "settled before the first wait"
        );
        gate(&e.ctx, "g2", false);
        assert_eq!(wait_for(&e.ctx, QUICK, POLL).unwrap(), ["gate g2 finished: red"]);
        let new = core::post(
            &e.ctx,
            msg("ava", "owner", MessageKind::OwnerOnly, "vercel --prod · deploying"),
        )
        .unwrap();
        assert!(
            wait_for(&e.ctx, QUICK, POLL).unwrap().is_empty(),
            "an open owner-only item is the owner's"
        );
        crate::report::resolve_owner_only(&e.ctx, &new, true).unwrap();
        let lines = wait_for(&e.ctx, QUICK, POLL).unwrap();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].starts_with("owner-only settled by the owner: vercel --prod · deploying"));
    }

    #[test]
    fn r18a_the_stop_count_gives_way_after_three_and_an_event_resets_it() {
        let e = env();
        assert!(note_stop_block(&e.ctx).unwrap());
        assert!(note_stop_block(&e.ctx).unwrap());
        core::post(&e.ctx, msg("ava", "conductor", MessageKind::Question, "q")).unwrap();
        assert_eq!(wait_for(&e.ctx, QUICK, POLL).unwrap().len(), 1);
        for _ in 0..3 {
            assert!(note_stop_block(&e.ctx).unwrap());
        }
        assert!(!note_stop_block(&e.ctx).unwrap());
        assert!(note_stop_block(&e.ctx).unwrap(), "the count starts again");
    }
}
