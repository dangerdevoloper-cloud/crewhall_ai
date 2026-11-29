//! `crewhall status`: one screen of every worker, built from the files with no model (D16). Owner: Dana.

use anyhow::Result;

use crate::core::{load_crew, load_tasks, messages_for, read_state};
use crate::ctx::Ctx;
use crate::model::{RunState, TaskState};
use crate::tasks::state_name;

pub fn run(ctx: &Ctx, json: bool) -> Result<()> {
    if json {
        print!("{}", render_json(ctx)?);
    } else {
        print!("{}", render(ctx)?);
    }
    Ok(())
}

/// The report the console serves at `/api/report`, as JSON: a contract the Claude Code band reads.
pub fn render_json(ctx: &Ctx) -> Result<String> {
    Ok(format!("{}\n", serde_json::to_string(&crate::report::build(ctx)?)?))
}

/// Plain text: a line per worker, the conductor's unread count, then tasks per state.
pub fn render(ctx: &Ctx) -> Result<String> {
    let crew = load_crew(ctx)?;
    let tasks = load_tasks(ctx)?;
    let width = crew
        .workers
        .iter()
        .map(|w| w.name.len())
        .max()
        .unwrap_or(0)
        .max("conductor".len());
    let mut out = String::new();
    for w in &crew.workers {
        let state = match read_state(ctx, &w.id)? {
            Some(s) => format!("{} since {}", run_state_name(s.state), s.since),
            None => "unknown".to_string(),
        };
        let open: Vec<_> = tasks
            .tasks
            .iter()
            .filter(|t| t.worker == w.id && t.state != TaskState::Merged)
            .map(|t| format!("{} {}: {}", t.id, state_name(t.state), t.title))
            .collect();
        let task = if open.is_empty() {
            "no task".to_string()
        } else {
            open.join("; ")
        };
        let unread = messages_for(ctx, &w.id, true)?.len();
        out.push_str(&format!(
            "{:<width$}  {}  {state}  {task}  {unread} unread\n",
            w.name, w.cli
        ));
    }
    let unread = messages_for(ctx, "conductor", true)?.len();
    out.push_str(&format!("{:<width$}  {unread} unread\n", "conductor"));
    let counts: Vec<_> = [
        TaskState::Running,
        TaskState::HandedOver,
        TaskState::SentBack,
        TaskState::Accepted,
        TaskState::Merged,
    ]
    .into_iter()
    .map(|s| {
        let n = tasks.tasks.iter().filter(|t| t.state == s).count();
        format!("{n} {}", state_name(s))
    })
    .collect();
    out.push_str(&format!("tasks: {}\n", counts.join(", ")));
    Ok(out)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::testing::{add_worker, env};
    use crate::core::{post, update_tasks, write_state};
    use crate::ctx::now;
    use crate::model::{Message, MessageKind, RunState, Task, TaskState};

    fn task(id: &str, worker: &str, state: TaskState) -> Task {
        Task {
            id: id.into(),
            title: format!("title of {id}"),
            worker: worker.into(),
            branch: format!("feat/{}", id.to_lowercase()),
            worktree: "/nowhere".into(),
            brief: "crew/briefs/x.md".into(),
            state,
            sha: None,
            created: now(),
            updated: now(),
        }
    }

    fn note(to: &str) -> Message {
        Message {
            id: String::new(),
            from: "ava".into(),
            to: to.into(),
            kind: MessageKind::Note,
            task: None,
            body: "hi".into(),
            handover: None,
            created: String::new(),
            read_by: vec![],
        }
    }

    #[test]
    fn shows_each_worker_the_conductor_and_task_counts() {
        let e = env();
        add_worker(&e.ctx, "Ava");
        add_worker(&e.ctx, "Dana");
        write_state(&e.ctx, "dana", RunState::Busy, "UserPromptSubmit", None).unwrap();
        update_tasks(&e.ctx, |t| {
            t.tasks.push(task("R3", "dana", TaskState::Merged));
            t.tasks.push(task("R4", "dana", TaskState::Running));
            t.tasks.push(task("R5", "ava", TaskState::HandedOver));
            Ok(())
        })
        .unwrap();
        post(&e.ctx, note("dana")).unwrap();
        post(&e.ctx, note("dana")).unwrap();
        post(&e.ctx, note("conductor")).unwrap();

        let out = render(&e.ctx).unwrap();
        assert!(!out.contains('\u{1b}'), "colour codes in {out:?}");
        let lines: Vec<_> = out.lines().collect();
        let ava = lines.iter().find(|l| l.starts_with("Ava")).unwrap();
        assert!(ava.contains("claude") && ava.contains("unknown"), "{ava}");
        assert!(
            ava.contains("R5 handed over: title of R5") && ava.contains("0 unread"),
            "{ava}"
        );
        let dana = lines.iter().find(|l| l.starts_with("Dana")).unwrap();
        assert!(dana.contains("busy since 20"), "{dana}");
        assert!(
            dana.contains("R4 running: title of R4") && !dana.contains("R3"),
            "{dana}"
        );
        assert!(dana.contains("2 unread"), "{dana}");
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with("conductor") && l.contains("1 unread")),
            "{out}"
        );
        let counts = lines.last().unwrap();
        assert!(
            counts.contains("1 running") && counts.contains("1 handed over"),
            "{counts}"
        );
        assert!(counts.contains("1 merged") && counts.contains("0 accepted"), "{counts}");
    }

    // R18a item 7: `status --json` is the console's /api/report, the shape the band in Claude Code reads.
    #[test]
    fn r18a_status_json_parses_as_the_report() {
        let e = env();
        add_worker(&e.ctx, "Ava");
        write_state(&e.ctx, "ava", RunState::Waiting, "Notification", None).unwrap();
        update_tasks(&e.ctx, |t| {
            t.tasks.push(task("R4", "ava", TaskState::Running));
            Ok(())
        })
        .unwrap();
        post(&e.ctx, note("conductor")).unwrap();
        let text = render_json(&e.ctx).unwrap();
        assert!(text.ends_with('\n'));
        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v, serde_json::to_value(crate::report::build(&e.ctx).unwrap()).unwrap());
        assert_eq!(v["settings"]["mode"], "ask");
        assert_eq!(v["workers"][0]["state"], "waiting");
        assert_eq!(v["workers"][0]["tasks"][0]["id"], "R4");
        assert_eq!(v["conductor_unread"], 1);
        crate::report::set_mode(&e.ctx, "founder").unwrap();
        let v: serde_json::Value = serde_json::from_str(&render_json(&e.ctx).unwrap()).unwrap();
        assert_eq!(v["settings"]["mode"], "founder");
    }

    #[test]
    fn a_worker_without_state_or_task_is_unknown() {
        let e = env();
        add_worker(&e.ctx, "Ava");
        let out = render(&e.ctx).unwrap();
        let ava = out.lines().find(|l| l.starts_with("Ava")).unwrap();
        assert!(ava.contains("unknown") && ava.contains("no task"), "{ava}");
    }
}
