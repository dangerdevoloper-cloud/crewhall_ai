//! File claims (D6): one worker edits a file at a time. Owner: Ava.

use anyhow::{Result, bail};
use std::path::{Component, Path, PathBuf};

use crate::cli::ClaimArgs;
use crate::ctx::{Ctx, now};
use crate::model::{Claim, Claims, TaskState};
use crate::{core, git, store};

/// The conductor's worker id: it needs no claim and may release anyone's.
pub const CONDUCTOR: &str = "conductor";

/// `crewhall claim <path> --worker <w> [--task <t>]`.
pub fn claim(ctx: &Ctx, a: &ClaimArgs) -> Result<()> {
    let who = worker_id(ctx, &a.worker)?;
    match ensure(ctx, &a.path, &who, a.task.as_deref())? {
        Ok(()) => {
            println!("{} claimed by {who}", key(ctx, &a.path)?);
            Ok(())
        }
        Err(held) => bail!("{}", held_by(&held)),
    }
}

/// `crewhall release <path> --worker <w>`: only the holder or the conductor.
pub fn release(ctx: &Ctx, a: &ClaimArgs) -> Result<()> {
    println!("{}", release_quiet(ctx, a)?);
    Ok(())
}

/// The release itself; returns the line to show instead of printing it (the MCP server owns stdout).
pub fn release_quiet(ctx: &Ctx, a: &ClaimArgs) -> Result<String> {
    let who = worker_id(ctx, &a.worker)?;
    let path = key(ctx, &a.path)?;
    update(ctx, |c| {
        let Some(pos) = c.claims.iter().position(|x| x.path == path) else {
            bail!("{path} is not claimed");
        };
        let holder = &c.claims[pos].worker;
        if *holder != who && who != CONDUCTOR {
            bail!("{path} is held by {holder}; only {holder} or the conductor can release it");
        }
        c.claims.remove(pos);
        Ok(())
    })?;
    Ok(format!("{path} released"))
}

/// `crewhall claims`: one line per claim.
pub fn list(ctx: &Ctx) -> Result<()> {
    let c: Claims = store::read_json(&ctx.claims_file())?;
    if c.claims.is_empty() {
        println!("no claims");
    }
    for x in &c.claims {
        println!(
            "{}  {}  {}  since {}",
            x.path,
            x.worker,
            x.task.as_deref().unwrap_or("-"),
            x.since
        );
    }
    Ok(())
}

/// Who holds `path`, if anyone.
pub fn holder(ctx: &Ctx, path: &str) -> Result<Option<Claim>> {
    let path = key(ctx, path)?;
    let c: Claims = store::read_json(&ctx.claims_file())?;
    Ok(c.claims.into_iter().find(|x| x.path == path))
}

/// Claim `path` for `worker` if it is free (or refresh the worker's own claim); `Err(holder)` when another
/// worker holds it. Without `task`, an untagged claim records the one task the worker is working on, if any.
pub fn ensure(ctx: &Ctx, path: &str, worker: &str, task: Option<&str>) -> Result<Result<(), Claim>> {
    let path = key(ctx, path)?;
    let open = match task {
        Some(_) => None,
        None => working_on(ctx, worker)?,
    };
    update(ctx, |c| {
        if let Some(held) = c.claims.iter_mut().find(|x| x.path == path) {
            if held.worker != worker {
                return Ok(Err(held.clone()));
            }
            held.since = now();
            if task.is_some() {
                held.task = task.map(String::from);
            } else if held.task.is_none() {
                held.task = open;
            }
            return Ok(Ok(()));
        }
        c.claims.push(Claim {
            path,
            worker: worker.to_string(),
            task: task.map(String::from).or(open),
            since: now(),
        });
        Ok(Ok(()))
    })
}

/// When a task closes: release every claim recorded for `task_id`, and `worker`'s claims that record no task.
/// Returns how many were released.
pub fn release_task(ctx: &Ctx, task_id: &str, worker: &str) -> Result<usize> {
    update(ctx, |c| {
        let before = c.claims.len();
        c.claims.retain(|x| match &x.task {
            Some(t) => !t.eq_ignore_ascii_case(task_id),
            None => x.worker != worker,
        });
        Ok(before - c.claims.len())
    })
}

/// The id of the one running or sent-back task `worker` has; None for none or several.
fn working_on(ctx: &Ctx, worker: &str) -> Result<Option<String>> {
    let tasks = core::load_tasks(ctx)?;
    let mut open = tasks
        .tasks
        .into_iter()
        .filter(|t| t.worker == worker && matches!(t.state, TaskState::Running | TaskState::SentBack));
    Ok(match (open.next(), open.next()) {
        (Some(t), None) => Some(t.id),
        _ => None,
    })
}

/// The message for a file another worker holds.
pub fn held_by(c: &Claim) -> String {
    match &c.task {
        Some(t) => format!("{} is held by {} ({t}) since {}", c.path, c.worker, c.since),
        None => format!("{} is held by {} since {}", c.path, c.worker, c.since),
    }
}

/// Read-modify-write the claims under the claims lock; nothing is written when `f` fails.
fn update<R>(ctx: &Ctx, f: impl FnOnce(&mut Claims) -> Result<R>) -> Result<R> {
    store::with_lock(&ctx.locks_dir().join("claims.lock"), || {
        let mut c: Claims = store::read_json(&ctx.claims_file())?;
        let out = f(&mut c)?;
        store::write_json(&ctx.claims_file(), &c)?;
        Ok(out)
    })
}

/// A worker's id from its id or name, so `--worker Ava` and `CREWHALL_WORKER=ava` are one claimant.
pub fn worker_id(ctx: &Ctx, who: &str) -> Result<String> {
    if who == CONDUCTOR {
        return Ok(who.to_string());
    }
    let crew = core::load_crew(ctx)?;
    Ok(core::find_worker(&crew, who).map_or_else(|| who.to_string(), |w| w.id.clone()))
}

/// The claim key: the path relative to the root of whichever worktree of this repository holds it (the main
/// checkout included), so the same file in two worktrees is one key. A relative path is taken as already
/// relative to the root. A path outside every worktree stays absolute.
fn key(ctx: &Ctx, path: &str) -> Result<String> {
    let p = Path::new(path);
    if p.is_relative() {
        return Ok(slashes(&lexical(p)));
    }
    let abs = canonical(p);
    let listed = git::run(&ctx.root, &["worktree", "list", "--porcelain"])?;
    let tops = listed
        .lines()
        .filter_map(|l| l.strip_prefix("worktree "))
        .map(|t| canonical(Path::new(t)))
        .chain([canonical(&ctx.root)]);
    let best = tops
        .filter(|t| abs.starts_with(t))
        .max_by_key(|t| t.components().count());
    Ok(match best {
        Some(top) => slashes(abs.strip_prefix(&top)?),
        None => slashes(&abs),
    })
}

/// Remove `.` and `..` without touching the disk.
fn lexical(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// Resolve symlinks in the longest part of `p` that exists; the rest (a file not yet written) is kept as is.
fn canonical(p: &Path) -> PathBuf {
    let p = lexical(p);
    let mut base = p.as_path();
    let mut rest = vec![];
    while !base.exists() {
        match (base.parent(), base.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name);
                base = parent;
            }
            _ => return p.clone(),
        }
    }
    let mut out = base.canonicalize().unwrap_or_else(|_| base.to_path_buf());
    out.extend(rest.iter().rev());
    out
}

fn slashes(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::testing::{add_worker, env};
    use crate::git;
    use crate::model::{Task, TaskState};

    fn args(path: &str, worker: &str) -> ClaimArgs {
        ClaimArgs {
            path: path.into(),
            worker: worker.into(),
            task: Some("R1".into()),
        }
    }

    #[test]
    fn a_second_worker_is_refused_with_the_holders_name() {
        let e = env();
        claim(&e.ctx, &args("src/a.rs", "ava")).unwrap();
        let err = claim(&e.ctx, &args("src/a.rs", "ben")).unwrap_err().to_string();
        assert!(err.contains("ava"), "{err}");
        let held = ensure(&e.ctx, "src/a.rs", "ben", None).unwrap().unwrap_err();
        assert_eq!(held.worker, "ava");
        assert_eq!(held.task.as_deref(), Some("R1"));
    }

    #[test]
    fn the_holder_refreshes_without_a_second_claim() {
        let e = env();
        assert_eq!(ensure(&e.ctx, "src/a.rs", "ava", None).unwrap(), Ok(()));
        assert_eq!(ensure(&e.ctx, "./src/a.rs", "ava", Some("R1")).unwrap(), Ok(()));
        let c: crate::model::Claims = crate::store::read_json(&e.ctx.claims_file()).unwrap();
        assert_eq!(c.claims.len(), 1);
        assert_eq!(c.claims[0].path, "src/a.rs");
        assert_eq!(c.claims[0].task.as_deref(), Some("R1"));
    }

    #[test]
    fn only_the_holder_or_the_conductor_releases() {
        let e = env();
        claim(&e.ctx, &args("src/a.rs", "ava")).unwrap();
        claim(&e.ctx, &args("src/b.rs", "ava")).unwrap();
        let err = release(&e.ctx, &args("src/a.rs", "ben")).unwrap_err().to_string();
        assert!(err.contains("ava"), "{err}");
        release(&e.ctx, &args("src/a.rs", "ava")).unwrap();
        assert_eq!(holder(&e.ctx, "src/a.rs").unwrap(), None);
        release(&e.ctx, &args("src/b.rs", "conductor")).unwrap();
        assert_eq!(holder(&e.ctx, "src/b.rs").unwrap(), None);
        assert!(release(&e.ctx, &args("src/b.rs", "ava")).is_err());
    }

    #[test]
    fn a_worker_name_and_its_id_are_the_same_claimant() {
        let e = env();
        add_worker(&e.ctx, "Ava Stone");
        claim(&e.ctx, &args("src/a.rs", "Ava Stone")).unwrap();
        assert_eq!(holder(&e.ctx, "src/a.rs").unwrap().unwrap().worker, "ava-stone");
        assert_eq!(ensure(&e.ctx, "src/a.rs", "ava-stone", None).unwrap(), Ok(()));
        release(&e.ctx, &args("src/a.rs", "ava stone")).unwrap();
    }

    #[test]
    fn absolute_paths_in_any_worktree_map_to_one_key() {
        let e = env();
        let root = e.ctx.root.clone();
        let sibling = root.parent().unwrap().join("repo-crew").join("ava-r1");
        git::worktree_add(&root, &sibling, "feat/r1", "main").unwrap();
        let nested = root.join(".claude").join("worktrees").join("ben");
        git::worktree_add(&root, &nested, "feat/r2", "main").unwrap();

        let in_sibling = sibling.join("src/x.rs");
        assert_eq!(
            ensure(&e.ctx, in_sibling.to_str().unwrap(), "ava", None).unwrap(),
            Ok(())
        );
        assert_eq!(holder(&e.ctx, "src/x.rs").unwrap().unwrap().worker, "ava");

        let in_nested = nested.join("src/x.rs");
        let held = ensure(&e.ctx, in_nested.to_str().unwrap(), "ben", None)
            .unwrap()
            .unwrap_err();
        assert_eq!(held.worker, "ava");
        let in_root = root.join("src").join("..").join("src/x.rs");
        assert!(holder(&e.ctx, in_root.to_str().unwrap()).unwrap().is_some());
    }

    // R15 item 4: a claim made without a task records the worker's one open task.
    #[test]
    fn a_claim_records_the_task_its_worker_is_working_on() {
        let e = env();
        core::update_tasks(&e.ctx, |t| {
            for (id, worker, state) in [
                ("R1", "ava", TaskState::Running),
                ("R2", "ava", TaskState::Merged),
                ("R3", "ben", TaskState::Running),
                ("R4", "ben", TaskState::SentBack),
            ] {
                t.tasks.push(Task {
                    id: id.into(),
                    title: id.into(),
                    worker: worker.into(),
                    branch: format!("feat/{id}"),
                    worktree: "/nowhere".into(),
                    brief: "crew/briefs/x.md".into(),
                    state,
                    sha: None,
                    created: now(),
                    updated: now(),
                });
            }
            Ok(())
        })
        .unwrap();
        ensure(&e.ctx, "src/a.rs", "ava", None).unwrap().unwrap();
        assert_eq!(holder(&e.ctx, "src/a.rs").unwrap().unwrap().task.as_deref(), Some("R1"));
        ensure(&e.ctx, "src/b.rs", "ben", None).unwrap().unwrap();
        assert_eq!(
            holder(&e.ctx, "src/b.rs").unwrap().unwrap().task,
            None,
            "two open tasks: no guess"
        );
        ensure(&e.ctx, "src/c.rs", "ben", Some("R4")).unwrap().unwrap();
        assert_eq!(holder(&e.ctx, "src/c.rs").unwrap().unwrap().task.as_deref(), Some("R4"));
        ensure(&e.ctx, "src/d.rs", "ava", Some("R7")).unwrap().unwrap();
        ensure(&e.ctx, "src/d.rs", "ava", None).unwrap().unwrap();
        assert_eq!(
            holder(&e.ctx, "src/d.rs").unwrap().unwrap().task.as_deref(),
            Some("R7"),
            "an explicit tag is never replaced by a guess"
        );
    }

    #[test]
    fn list_works_with_and_without_claims() {
        let e = env();
        list(&e.ctx).unwrap();
        claim(&e.ctx, &args("src/a.rs", "ava")).unwrap();
        list(&e.ctx).unwrap();
    }
}
