//! `crewhall crew add|list|rename|remove`. Owner: Cole. Storage helpers are in `core`.

use anyhow::{Result, bail};

use crate::cli::{CrewAddArgs, CrewCmd};
use crate::core::{find_worker, id_from_name, load_crew, load_tasks, save_crew};
use crate::ctx::Ctx;
use crate::model::{Crew, TaskState, Worker};

/// The coding-agent CLIs a worker can run (D11).
const CLIS: [&str; 4] = ["claude", "codex", "gemini", "aider"];

pub fn run(ctx: &Ctx, cmd: &CrewCmd) -> Result<()> {
    match cmd {
        CrewCmd::Add(a) => {
            let w = add(ctx, a)?;
            println!("added {} (id {})", w.name, w.id);
        }
        CrewCmd::List => {
            let lines = list_lines(&load_crew(ctx)?);
            if lines.is_empty() {
                println!("no workers yet: crewhall crew add <name>");
            }
            for l in lines {
                println!("{l}");
            }
        }
        CrewCmd::Rename { old, new } => {
            let w = rename(ctx, old, new)?;
            println!("renamed {old} to {} (id {})", w.name, w.id);
        }
        CrewCmd::Remove { name } => {
            let w = remove(ctx, name)?;
            println!("removed {} (id {})", w.name, w.id);
        }
    }
    Ok(())
}

/// Every change to the crew list runs under one lock, so parallel sessions never lose each other's edits.
fn locked<R>(ctx: &Ctx, f: impl FnOnce() -> Result<R>) -> Result<R> {
    crate::store::with_lock(&ctx.locks_dir().join("crew.lock"), f)
}

/// Ids the crew uses for its roles and addresses; a worker with one would slip past claims and budgets.
const RESERVED: [&str; 4] = ["conductor", "owner", "all", "crewhall"];

pub fn add(ctx: &Ctx, a: &CrewAddArgs) -> Result<Worker> {
    locked(ctx, || add_unlocked(ctx, a))
}

fn add_unlocked(ctx: &Ctx, a: &CrewAddArgs) -> Result<Worker> {
    let id = id_from_name(&a.name);
    if id.is_empty() {
        bail!("a worker name needs a letter or digit: {:?}", a.name);
    }
    if RESERVED.contains(&id.as_str()) {
        bail!(
            "{:?} is reserved for the crew's own roles; pick another name",
            a.name.trim()
        );
    }
    if !CLIS.contains(&a.cli.as_str()) {
        bail!("--cli must be one of {}: {:?}", CLIS.join(", "), a.cli);
    }
    let mut crew = load_crew(ctx)?;
    if find_worker(&crew, &a.name).is_some() || find_worker(&crew, &id).is_some() {
        bail!("a worker named {} or with id {id} already exists", a.name.trim());
    }
    let w = Worker {
        id,
        name: a.name.trim().to_string(),
        areas: a.areas.clone(),
        cli: a.cli.clone(),
        model: a.model.clone(),
        effort: a.effort.clone(),
    };
    crew.workers.push(w.clone());
    save_crew(ctx, &crew)?;
    Ok(w)
}

/// The name changes; the id, and so every file named after it, stays (D7).
pub fn rename(ctx: &Ctx, old: &str, new: &str) -> Result<Worker> {
    locked(ctx, || rename_unlocked(ctx, old, new))
}

fn rename_unlocked(ctx: &Ctx, old: &str, new: &str) -> Result<Worker> {
    let mut crew = load_crew(ctx)?;
    let Some(id) = find_worker(&crew, old).map(|w| w.id.clone()) else {
        bail!("no worker {old}");
    };
    let new = new.trim();
    if new.is_empty() {
        bail!("the new name is empty");
    }
    if RESERVED.contains(&id_from_name(new).as_str()) {
        bail!("{new:?} is reserved for the crew's own roles; pick another name");
    }
    if find_worker(&crew, new).is_some_and(|w| w.id != id) {
        bail!("another worker is already called {new}");
    }
    let w = crew.workers.iter_mut().find(|w| w.id == id).expect("found above");
    w.name = new.to_string();
    let w = w.clone();
    save_crew(ctx, &crew)?;
    Ok(w)
}

pub fn remove(ctx: &Ctx, name: &str) -> Result<Worker> {
    locked(ctx, || remove_unlocked(ctx, name))
}

fn remove_unlocked(ctx: &Ctx, name: &str) -> Result<Worker> {
    let mut crew = load_crew(ctx)?;
    let Some(w) = find_worker(&crew, name).cloned() else {
        bail!("no worker {name}");
    };
    let open: Vec<String> = load_tasks(ctx)?
        .tasks
        .into_iter()
        .filter(|t| t.worker == w.id && t.state != TaskState::Merged)
        .map(|t| t.id)
        .collect();
    if !open.is_empty() {
        bail!(
            "{} still has open task(s) {}; finish or merge them first",
            w.name,
            open.join(", ")
        );
    }
    crew.workers.retain(|x| x.id != w.id);
    save_crew(ctx, &crew)?;
    Ok(w)
}

/// One line per worker: name, id, cli, model/effort, areas.
pub fn list_lines(crew: &Crew) -> Vec<String> {
    crew.workers
        .iter()
        .map(|w| {
            let areas = if w.areas.is_empty() {
                "-".to_string()
            } else {
                w.areas.join(", ")
            };
            format!(
                "{}  id {}  cli {}  {}/{}  areas {areas}",
                w.name,
                w.id,
                w.cli,
                w.model.as_deref().unwrap_or("default"),
                w.effort.as_deref().unwrap_or("default"),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{load_crew, testing::env, update_tasks};
    use crate::ctx::now;
    use crate::model::{Task, TaskState};

    fn args(name: &str) -> CrewAddArgs {
        CrewAddArgs {
            name: name.into(),
            areas: vec![],
            cli: "claude".into(),
            model: None,
            effort: None,
        }
    }

    fn give_task(ctx: &Ctx, worker: &str, state: TaskState) {
        update_tasks(ctx, |t| {
            t.tasks.push(Task {
                id: "R1".into(),
                title: "x".into(),
                worker: worker.into(),
                branch: "feat/r1-x".into(),
                worktree: "/tmp/x".into(),
                brief: "crew/briefs/r1-x.md".into(),
                state,
                sha: None,
                created: now(),
                updated: now(),
            });
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn role_names_are_reserved() {
        let e = env();
        for n in ["Conductor", "owner", "ALL", "crewhall"] {
            let a = CrewAddArgs {
                name: n.into(),
                areas: vec![],
                cli: "claude".into(),
                model: None,
                effort: None,
            };
            assert!(add(&e.ctx, &a).is_err(), "{n}");
        }
        let a = CrewAddArgs {
            name: "Ava".into(),
            areas: vec![],
            cli: "claude".into(),
            model: None,
            effort: None,
        };
        add(&e.ctx, &a).unwrap();
        assert!(rename(&e.ctx, "Ava", "Owner").is_err());
    }

    #[test]
    fn add_stores_the_worker_with_an_id_from_the_name() {
        let e = env();
        let mut a = args("Ava Stone");
        a.areas = vec!["src/gate/**".into()];
        a.cli = "codex".into();
        a.model = Some("gpt-5".into());
        a.effort = Some("high".into());
        let w = add(&e.ctx, &a).unwrap();
        assert_eq!(w.id, "ava-stone");
        let crew = load_crew(&e.ctx).unwrap();
        assert_eq!(crew.workers, vec![w]);
        assert_eq!(
            list_lines(&crew),
            vec!["Ava Stone  id ava-stone  cli codex  gpt-5/high  areas src/gate/**".to_string()]
        );
    }

    #[test]
    fn list_shows_defaults_for_missing_fields() {
        let e = env();
        add(&e.ctx, &args("Ben")).unwrap();
        let crew = load_crew(&e.ctx).unwrap();
        assert_eq!(
            list_lines(&crew),
            vec!["Ben  id ben  cli claude  default/default  areas -".to_string()]
        );
    }

    #[test]
    fn a_duplicate_name_or_id_is_refused() {
        let e = env();
        add(&e.ctx, &args("Ava Stone")).unwrap();
        assert!(add(&e.ctx, &args("ava stone")).is_err());
        assert!(add(&e.ctx, &args("Ava-Stone")).is_err());
        assert!(add(&e.ctx, &args("!!")).is_err());
        assert_eq!(load_crew(&e.ctx).unwrap().workers.len(), 1);
    }

    #[test]
    fn a_bad_cli_is_refused() {
        let e = env();
        let mut a = args("Ava");
        a.cli = "vim".into();
        assert!(add(&e.ctx, &a).is_err());
        assert!(load_crew(&e.ctx).unwrap().workers.is_empty());
    }

    #[test]
    fn rename_keeps_the_id() {
        let e = env();
        add(&e.ctx, &args("Ava")).unwrap();
        add(&e.ctx, &args("Ben")).unwrap();
        assert!(rename(&e.ctx, "ava", "Ben").is_err());
        assert!(rename(&e.ctx, "nobody", "Cy").is_err());
        let w = rename(&e.ctx, "Ava", "Avery").unwrap();
        assert_eq!((w.id.as_str(), w.name.as_str()), ("ava", "Avery"));
        let crew = load_crew(&e.ctx).unwrap();
        assert_eq!(crew.workers[0].name, "Avery");
        assert_eq!(crew.workers[0].id, "ava");
    }

    #[test]
    fn remove_is_refused_while_a_task_is_open() {
        let e = env();
        add(&e.ctx, &args("Ava Stone")).unwrap();
        give_task(&e.ctx, "ava-stone", TaskState::Accepted);
        assert!(remove(&e.ctx, "Ava Stone").is_err());
        assert_eq!(load_crew(&e.ctx).unwrap().workers.len(), 1);

        update_tasks(&e.ctx, |t| {
            t.tasks[0].state = TaskState::Merged;
            Ok(())
        })
        .unwrap();
        remove(&e.ctx, "ava stone").unwrap();
        assert!(load_crew(&e.ctx).unwrap().workers.is_empty());
        assert!(remove(&e.ctx, "ava stone").is_err());
    }
}
