//! Shared storage helpers several feature modules use: the crew list, task records, the inbox and worker
//! state. Feature modules call these instead of touching the files directly.

use anyhow::{Result, bail};
use std::fs;

use crate::ctx::{Ctx, now};
use crate::model::{Crew, Message, RunState, Task, Tasks, Worker, WorkerState};
use crate::store;

// ---------- crew ----------

pub fn load_crew(ctx: &Ctx) -> Result<Crew> {
    store::read_toml(&ctx.crew_file())
}

pub fn save_crew(ctx: &Ctx, crew: &Crew) -> Result<()> {
    store::write_toml(&ctx.crew_file(), crew)
}

/// Find a worker by id or by name, ignoring case.
pub fn find_worker<'a>(crew: &'a Crew, who: &str) -> Option<&'a Worker> {
    let w = who.to_lowercase();
    crew.workers.iter().find(|x| x.id == w || x.name.to_lowercase() == w)
}

/// A file-safe id from a name: lower case, letters and digits, other runs become `-`.
pub fn id_from_name(name: &str) -> String {
    let mut out = String::new();
    for c in name.trim().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    out.trim_end_matches('-').to_string()
}

// ---------- tasks ----------

pub fn load_tasks(ctx: &Ctx) -> Result<Tasks> {
    store::read_json(&ctx.tasks_file())
}

/// Read-modify-write the task records under the tasks lock.
pub fn update_tasks<R>(ctx: &Ctx, f: impl FnOnce(&mut Tasks) -> Result<R>) -> Result<R> {
    store::with_lock(&ctx.locks_dir().join("tasks.lock"), || {
        let mut t = load_tasks(ctx)?;
        let out = f(&mut t)?;
        store::write_json(&ctx.tasks_file(), &t)?;
        Ok(out)
    })
}

pub fn find_task<'a>(tasks: &'a mut Tasks, id: &str) -> Result<&'a mut Task> {
    let want = id.to_uppercase();
    match tasks.tasks.iter_mut().find(|t| t.id.to_uppercase() == want) {
        Some(t) => Ok(t),
        None => bail!("no task {id}"),
    }
}

// ---------- inbox ----------

/// Store a message; fills `id` and `created` when empty. Returns the id.
pub fn post(ctx: &Ctx, mut msg: Message) -> Result<String> {
    if msg.created.is_empty() {
        msg.created = now();
    }
    if msg.id.is_empty() {
        msg.id = next_message_id(ctx)?;
    }
    store::write_json(&ctx.inbox_dir().join(format!("{}.json", msg.id)), &msg)?;
    Ok(msg.id)
}

fn next_message_id(ctx: &Ctx) -> Result<String> {
    store::with_lock(&ctx.locks_dir().join("inbox.lock"), || {
        let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%S").to_string();
        let mut n = 1;
        loop {
            let id = format!("{stamp}-{n:02}");
            if !ctx.inbox_dir().join(format!("{id}.json")).exists() {
                // Reserve the name so a parallel caller picks the next number.
                store::write_atomic(&ctx.inbox_dir().join(format!("{id}.json")), b"")?;
                return Ok(id);
            }
            n += 1;
        }
    })
}

/// Messages addressed to `reader` (or to "all"), oldest first.
pub fn messages_for(ctx: &Ctx, reader: &str, unread_only: bool) -> Result<Vec<Message>> {
    let dir = ctx.inbox_dir();
    if !dir.exists() {
        return Ok(vec![]);
    }
    let mut out = vec![];
    for e in fs::read_dir(&dir)? {
        let p = e?.path();
        if p.extension().map(|x| x == "json").unwrap_or(false) {
            let text = fs::read_to_string(&p)?;
            if text.trim().is_empty() {
                continue;
            }
            let m: Message = serde_json::from_str(&text)?;
            let to_me = m.to == reader || m.to == "all";
            if to_me && (!unread_only || !m.read_by.iter().any(|r| r == reader)) {
                out.push(m);
            }
        }
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(out)
}

pub fn mark_read(ctx: &Ctx, id: &str, reader: &str) -> Result<Message> {
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        bail!("not a message id: {id}");
    }
    let p = ctx.inbox_dir().join(format!("{id}.json"));
    if !p.exists() {
        bail!("no message {id}");
    }
    store::with_lock(&ctx.locks_dir().join("inbox.lock"), || {
        let mut m: Message = serde_json::from_str(&fs::read_to_string(&p)?)?;
        // Only its addressee reads a message; anyone reads one to `all`; the conductor reads the owner's for them.
        let for_reader = m.to == reader || m.to == "all" || (reader == "conductor" && m.to == "owner");
        if !for_reader {
            bail!("message {id} is not for {reader}");
        }
        if !m.read_by.iter().any(|r| r == reader) {
            m.read_by.push(reader.to_string());
            store::write_json(&p, &m)?;
        }
        Ok(m)
    })
}

// ---------- worker state ----------

pub fn write_state(ctx: &Ctx, worker: &str, state: RunState, event: &str, session_id: Option<String>) -> Result<()> {
    let s = WorkerState {
        worker: worker.to_string(),
        state,
        since: now(),
        event: event.to_string(),
        session_id,
    };
    store::write_json(&ctx.state_dir().join(format!("{worker}.json")), &s)
}

pub fn read_state(ctx: &Ctx, worker: &str) -> Result<Option<WorkerState>> {
    let p = ctx.state_dir().join(format!("{worker}.json"));
    if !p.exists() {
        return Ok(None);
    }
    Ok(Some(serde_json::from_str(&fs::read_to_string(p)?)?))
}

#[cfg(test)]
pub mod testing {
    //! A git repository with an initialised-looking crew/ (crew.toml present) and a private config home.
    use super::*;
    use std::path::PathBuf;

    pub struct Env {
        pub repo: crate::git::testing::TestRepo,
        pub ctx: Ctx,
    }

    /// The config home sits beside the repository inside the same temp dir, never in the real home.
    pub fn env() -> Env {
        let repo = crate::git::testing::repo();
        let root = repo.path().to_path_buf();
        let ctx = Ctx {
            crew: root.join("crew"),
            config_home: root.parent().unwrap().join("config-home"),
            root: root.clone(),
        };
        fs::create_dir_all(&ctx.crew).unwrap();
        fs::write(ctx.crew_file(), "").unwrap();
        Env { repo, ctx }
    }

    pub fn add_worker(ctx: &Ctx, name: &str) -> PathBuf {
        let mut crew = load_crew(ctx).unwrap();
        crew.workers.push(Worker {
            id: id_from_name(name),
            name: name.into(),
            areas: vec![],
            cli: "claude".into(),
            model: None,
            effort: None,
        });
        save_crew(ctx, &crew).unwrap();
        ctx.crew_file()
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;
    use crate::model::MessageKind;

    fn msg(to: &str, body: &str) -> Message {
        Message {
            id: String::new(),
            from: "conductor".into(),
            to: to.into(),
            kind: MessageKind::Note,
            task: None,
            body: body.into(),
            handover: None,
            created: String::new(),
            read_by: vec![],
        }
    }

    #[test]
    fn a_message_id_cannot_leave_the_inbox() {
        let e = env();
        assert!(mark_read(&e.ctx, "../crew", "ava").is_err());
    }

    #[test]
    fn ids_come_from_names() {
        assert_eq!(id_from_name("Ava Stone"), "ava-stone");
        assert_eq!(id_from_name("  Ben!! "), "ben");
    }

    #[test]
    fn workers_are_found_by_id_or_name() {
        let e = env();
        add_worker(&e.ctx, "Ava");
        let crew = load_crew(&e.ctx).unwrap();
        assert!(find_worker(&crew, "AVA").is_some());
        assert!(find_worker(&crew, "ava").is_some());
        assert!(find_worker(&crew, "ben").is_none());
    }

    #[test]
    fn unread_is_per_reader() {
        let e = env();
        let a = post(&e.ctx, msg("ava", "one")).unwrap();
        post(&e.ctx, msg("all", "two")).unwrap();
        post(&e.ctx, msg("ben", "three")).unwrap();
        assert_eq!(messages_for(&e.ctx, "ava", true).unwrap().len(), 2);
        mark_read(&e.ctx, &a, "ava").unwrap();
        let left = messages_for(&e.ctx, "ava", true).unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].body, "two");
        assert_eq!(messages_for(&e.ctx, "ben", true).unwrap().len(), 2);
    }

    #[test]
    fn task_updates_persist() {
        let e = env();
        update_tasks(&e.ctx, |t| {
            t.tasks.push(Task {
                id: "R1".into(),
                title: "x".into(),
                worker: "ava".into(),
                branch: "feat/r1-x".into(),
                worktree: "/tmp/x".into(),
                brief: "crew/briefs/r1-x.md".into(),
                state: crate::model::TaskState::Running,
                sha: None,
                created: now(),
                updated: now(),
            });
            Ok(())
        })
        .unwrap();
        let mut t = load_tasks(&e.ctx).unwrap();
        assert_eq!(find_task(&mut t, "r1").unwrap().worker, "ava");
    }
}
