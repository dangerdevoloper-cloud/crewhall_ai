//! The task lifecycle: assign, hand-over, accept, send back, and the rendered tracker. Owner: Dana.

use anyhow::{Context, Result, bail};
use std::fs;

use crate::brief;
use crate::cli::{AssignArgs, HandoverArgs, SendBackArgs, TaskRef};
use crate::core::{find_task, find_worker, load_crew, load_tasks, post, update_tasks};
use crate::ctx::{Ctx, now};
use crate::git;
use crate::model::{Handover, Message, MessageKind, Task, TaskState};
use crate::store;

/// The words people read for a task state (tracker, status, refusals).
pub fn state_name(s: TaskState) -> &'static str {
    match s {
        TaskState::Running => "running",
        TaskState::HandedOver => "handed over",
        TaskState::SentBack => "sent back",
        TaskState::Accepted => "accepted",
        TaskState::Merged => "merged",
    }
}

pub fn assign(ctx: &Ctx, a: &AssignArgs) -> Result<()> {
    let crew = load_crew(ctx)?;
    let Some(worker) = find_worker(&crew, &a.worker) else {
        bail!("no worker {} in {}", a.worker, ctx.crew_file().display());
    };
    let brief_path = if a.brief.is_absolute() {
        a.brief.clone()
    } else {
        ctx.root.join(&a.brief)
    };
    let text = fs::read_to_string(&brief_path).with_context(|| format!("no brief at {}", brief_path.display()))?;
    let problems = brief::lint_text(&text);
    if !problems.is_empty() {
        bail!("brief {} is not ready:\n- {}", a.brief.display(), problems.join("\n- "));
    }
    let lower = a.task.to_lowercase();
    let stem = brief_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let slug = stem.strip_prefix(&format!("{lower}-")).unwrap_or(&stem);
    let branch = format!("{}/{lower}-{slug}", a.kind);
    let worktree = ctx.worktrees_dir().join(format!("{}-{lower}", worker.id));
    let title = match &a.title {
        Some(t) => t.clone(),
        None => title_from_brief(&text, &a.task)
            .with_context(|| format!("no `# ` heading in {}: pass --title", a.brief.display()))?,
    };
    let brief_rel = brief_path
        .strip_prefix(&ctx.root)
        .unwrap_or(&brief_path)
        .to_string_lossy()
        .into_owned();
    let wt = worktree.to_string_lossy().into_owned();

    update_tasks(ctx, |tasks| {
        if find_task(tasks, &a.task).is_ok() {
            bail!("task {} already exists", a.task);
        }
        git::worktree_add(&ctx.root, &worktree, &branch, &git::main_branch(&ctx.root)?)?;
        tasks.tasks.push(Task {
            id: a.task.clone(),
            title: title.clone(),
            worker: worker.id.clone(),
            branch: branch.clone(),
            worktree: wt.clone(),
            brief: brief_rel.clone(),
            state: TaskState::Running,
            sha: None,
            created: now(),
            updated: now(),
        });
        Ok(())
    })?;
    // The worktree may look for hooks in its own folder (a relative `core.hooksPath`), so the push lock goes there too.
    let hook = crate::setup::install_pre_push_in(&worktree)
        .with_context(|| format!("installing the main-branch push lock in {wt}"))?;
    let body = format!(
        "{}: {title}\nBrief: {brief_rel}\nBranch: {branch}\nWorktree: {wt}\nTests first. Hand over with `crewhall handover`.",
        a.task
    );
    post(ctx, message(&worker.id, MessageKind::Assign, &a.task, body))?;
    println!("{} · running · {}", a.task, worker.name);
    println!("hook: {hook}");
    Ok(())
}

/// The first `# ` line, without a leading `<task>: `.
fn title_from_brief(text: &str, task: &str) -> Option<String> {
    let head = text.lines().find_map(|l| l.strip_prefix("# "))?.trim();
    let prefix = format!("{task}: ");
    let title = match head.get(..prefix.len()) {
        Some(p) if p.eq_ignore_ascii_case(&prefix) => &head[prefix.len()..],
        _ => head,
    };
    Some(title.trim().to_string())
}

fn message(to: &str, kind: MessageKind, task: &str, body: String) -> Message {
    Message {
        id: String::new(),
        from: "conductor".into(),
        to: to.into(),
        kind,
        task: Some(task.into()),
        body,
        handover: None,
        created: String::new(),
        read_by: vec![],
    }
}

pub fn handover(ctx: &Ctx, a: &HandoverArgs) -> Result<()> {
    println!("{}", handover_quiet(ctx, a)?);
    Ok(())
}

/// The hand-over itself; returns the line to show instead of printing it (the MCP server owns stdout).
pub fn handover_quiet(ctx: &Ctx, a: &HandoverArgs) -> Result<String> {
    let crew = load_crew(ctx)?;
    let from = find_worker(&crew, &a.from)
        .map(|w| w.id.clone())
        .unwrap_or_else(|| a.from.clone());
    let parts = [
        ("WHAT", &a.what),
        ("RAN", &a.ran),
        ("NOT RUN", &a.not_run),
        ("FOUND", &a.found),
        ("SHARED", &a.shared),
        ("SCREENS", &a.screens),
    ];
    let (id, branch, sha) = update_tasks(ctx, |tasks| {
        let t = find_task(tasks, &a.task)?;
        if t.worker != from {
            bail!("{} belongs to {}, not {}", t.id, t.worker, a.from);
        }
        if !matches!(t.state, TaskState::Running | TaskState::SentBack) {
            bail!(
                "{} is {}; only a running or sent-back task can be handed over",
                t.id,
                state_name(t.state)
            );
        }
        let empty: Vec<_> = parts
            .iter()
            .filter(|(_, v)| v.trim().is_empty())
            .map(|(k, _)| *k)
            .collect();
        if !empty.is_empty() {
            bail!("empty hand-over parts: {}", empty.join(", "));
        }
        let sha = git::sha(&ctx.root, &a.sha).with_context(|| format!("no commit {}", a.sha))?;
        if !git::ok(&ctx.root, &["merge-base", "--is-ancestor", &sha, &t.branch]) {
            bail!("{} is not on {}", a.sha, t.branch);
        }
        t.state = TaskState::HandedOver;
        t.sha = Some(sha.clone());
        t.updated = now();
        Ok((t.id.clone(), t.branch.clone(), sha))
    })?;
    let mut m = message(
        "conductor",
        MessageKind::Handover,
        &id,
        format!("{id} verified at {sha} on {branch}"),
    );
    m.from = from;
    m.handover = Some(Handover {
        sha: sha.clone(),
        what: a.what.trim().into(),
        ran: a.ran.trim().into(),
        not_run: a.not_run.trim().into(),
        found: a.found.trim().into(),
        shared: a.shared.trim().into(),
        screens: a.screens.trim().into(),
    });
    post(ctx, m)?;
    Ok(format!("{id} · handed over · {}", short(&sha)))
}

/// A reviewed hand-over is no longer waiting: mark its messages read for the conductor and the owner, so the
/// needs-you queue, the tick and Telegram stop showing it.
fn settle_handovers(ctx: &Ctx, task: &str) -> Result<()> {
    for reader in ["conductor", "owner"] {
        for m in crate::core::messages_for(ctx, reader, true)? {
            if m.kind == MessageKind::Handover && m.task.as_deref().is_some_and(|t| t.eq_ignore_ascii_case(task)) {
                crate::core::mark_read(ctx, &m.id, reader)?;
            }
        }
    }
    Ok(())
}

pub fn accept(ctx: &Ctx, a: &TaskRef) -> Result<()> {
    let id = update_tasks(ctx, |tasks| {
        let t = find_task(tasks, &a.task)?;
        if t.state != TaskState::HandedOver {
            bail!(
                "{} is {}; only a handed-over task can be accepted",
                t.id,
                state_name(t.state)
            );
        }
        t.state = TaskState::Accepted;
        t.updated = now();
        Ok(t.id.clone())
    })?;
    settle_handovers(ctx, &id)?;
    println!("{id} · accepted");
    Ok(())
}

pub fn send_back(ctx: &Ctx, a: &SendBackArgs) -> Result<()> {
    let (id, worker) = update_tasks(ctx, |tasks| {
        let t = find_task(tasks, &a.task)?;
        if !matches!(t.state, TaskState::HandedOver | TaskState::Accepted) {
            bail!(
                "{} is {}; only a handed-over or accepted task can be sent back",
                t.id,
                state_name(t.state)
            );
        }
        t.state = TaskState::SentBack;
        t.updated = now();
        Ok((t.id.clone(), t.worker.clone()))
    })?;
    let body = format!("{id} sent back: {}", a.reason.trim());
    post(ctx, message(&worker, MessageKind::SendBack, &id, body))?;
    let crew = load_crew(ctx)?;
    let name = find_worker(&crew, &worker).map(|w| w.name.as_str()).unwrap_or(&worker);
    settle_handovers(ctx, &id)?;
    println!("{id} · sent back · {name}");
    Ok(())
}

pub fn tracker(ctx: &Ctx) -> Result<()> {
    let crew = load_crew(ctx)?;
    let tasks = load_tasks(ctx)?;
    let mut out = format!(
        "# Tracker\n\nGenerated by `crewhall tracker` at {} from crew/tasks.json; do not edit by hand.\n\n\
         | Task | Title | Worker | Branch | State | Sha |\n|---|---|---|---|---|---|\n",
        now()
    );
    for t in &tasks.tasks {
        let worker = find_worker(&crew, &t.worker)
            .map(|w| w.name.as_str())
            .unwrap_or(&t.worker);
        let sha = t.sha.as_deref().map(short).unwrap_or_default();
        out.push_str(&format!(
            "| {} | {} | {worker} | {} | {} | {sha} |\n",
            t.id,
            t.title.replace('|', "\\|"),
            t.branch,
            state_name(t.state)
        ));
    }
    let path = ctx.crew.join("tracker.md");
    store::write_atomic(&path, out.as_bytes())?;
    let shown = path.strip_prefix(&ctx.root).unwrap_or(&path).display();
    println!("wrote {shown} ({} tasks)", tasks.tasks.len());
    Ok(())
}

fn short(sha: &str) -> String {
    sha.chars().take(9).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::testing::{add_worker, env};
    use crate::core::{load_tasks, messages_for};
    use crate::git;
    use crate::git::testing::commit_file;
    use crate::model::{MessageKind, TaskState};
    use std::path::{Path, PathBuf};

    const BRIEF: &str = "# R9: Demo task for tests\n\n## Why\nx\n\n## What to build (settled; do not redesign)\nx\n\n\
                         ## Rules\nx\n\n## Not in scope\nx\n\n## Tests first\nx\n\n## Done means\nx\n";

    fn write_brief(ctx: &Ctx) -> PathBuf {
        let p = ctx.briefs_dir().join("r9-demo-task.md");
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, BRIEF).unwrap();
        PathBuf::from("crew/briefs/r9-demo-task.md")
    }

    fn assign_args(task: &str, worker: &str, brief: PathBuf) -> AssignArgs {
        AssignArgs {
            task: task.into(),
            worker: worker.into(),
            brief,
            kind: "feat".into(),
            title: None,
        }
    }

    fn handover_args(sha: &str) -> HandoverArgs {
        HandoverArgs {
            task: "R9".into(),
            from: "Dana".into(),
            sha: sha.into(),
            what: "w".into(),
            ran: "r".into(),
            not_run: "nothing".into(),
            found: "f".into(),
            shared: "s".into(),
            screens: "none".into(),
        }
    }

    fn state(ctx: &Ctx) -> TaskState {
        load_tasks(ctx).unwrap().tasks[0].state
    }

    /// Assign R9 to Dana and commit once on her branch; returns that commit's sha.
    fn assigned(ctx: &Ctx) -> String {
        add_worker(ctx, "Dana");
        let brief = write_brief(ctx);
        assign(ctx, &assign_args("R9", "dana", brief)).unwrap();
        let wt = load_tasks(ctx).unwrap().tasks[0].worktree.clone();
        commit_file(Path::new(&wt), "work.txt", "done\n")
    }

    #[test]
    fn assign_creates_branch_worktree_task_and_message() {
        let e = env();
        add_worker(&e.ctx, "Dana");
        let brief = write_brief(&e.ctx);
        assign(&e.ctx, &assign_args("R9", "Dana", brief.clone())).unwrap();

        let t = &load_tasks(&e.ctx).unwrap().tasks[0];
        assert_eq!(t.id, "R9");
        assert_eq!(t.title, "Demo task for tests");
        assert_eq!(t.worker, "dana");
        assert_eq!(t.branch, "feat/r9-demo-task");
        assert_eq!(t.brief, "crew/briefs/r9-demo-task.md");
        assert_eq!(t.state, TaskState::Running);
        assert_eq!(Path::new(&t.worktree), e.ctx.worktrees_dir().join("dana-r9"));
        assert!(Path::new(&t.worktree).join("README.md").exists());
        assert!(git::branch_exists(&e.ctx.root, "feat/r9-demo-task"));

        let inbox = messages_for(&e.ctx, "dana", true).unwrap();
        assert_eq!(inbox.len(), 1);
        assert_eq!(inbox[0].kind, MessageKind::Assign);
        assert_eq!(inbox[0].task.as_deref(), Some("R9"));
        for part in [
            "crew/briefs/r9-demo-task.md",
            "feat/r9-demo-task",
            &t.worktree,
            "Tests first.",
        ] {
            assert!(inbox[0].body.contains(part), "body lacks {part}: {}", inbox[0].body);
        }

        let again = assign(&e.ctx, &assign_args("r9", "Dana", brief.clone())).unwrap_err();
        assert!(again.to_string().contains("already"), "{again}");
        let nobody = assign(&e.ctx, &assign_args("R10", "Zed", brief)).unwrap_err();
        assert!(nobody.to_string().contains("Zed"), "{nobody}");
        assert_eq!(load_tasks(&e.ctx).unwrap().tasks.len(), 1);
        assert_eq!(messages_for(&e.ctx, "dana", false).unwrap().len(), 1);
    }

    #[test]
    fn r16_7_assign_installs_the_push_lock_where_the_worktree_looks_for_hooks() {
        let e = env();
        git::run(&e.ctx.root, &["config", "core.hooksPath", ".githooks"]).unwrap();
        add_worker(&e.ctx, "Dana");
        let brief = write_brief(&e.ctx);
        assign(&e.ctx, &assign_args("R9", "Dana", brief)).unwrap();
        let wt = PathBuf::from(&load_tasks(&e.ctx).unwrap().tasks[0].worktree);
        let hook = wt.join(".githooks/pre-push");
        assert!(hook.is_file(), "no hook at {}", hook.display());
        assert!(
            std::fs::read_to_string(&hook)
                .unwrap()
                .contains("crewhall pre-push hook")
        );
    }

    #[test]
    fn assign_takes_an_explicit_title_and_refuses_a_missing_brief() {
        let e = env();
        add_worker(&e.ctx, "Dana");
        let brief = write_brief(&e.ctx);
        let missing = assign(&e.ctx, &assign_args("R9", "Dana", "crew/briefs/none.md".into())).unwrap_err();
        assert!(missing.to_string().contains("none.md"), "{missing}");
        let mut a = assign_args("R9", "Dana", e.ctx.root.join(brief));
        a.title = Some("Own title".into());
        assign(&e.ctx, &a).unwrap();
        let t = &load_tasks(&e.ctx).unwrap().tasks[0];
        assert_eq!(t.title, "Own title");
        assert_eq!(t.brief, "crew/briefs/r9-demo-task.md");
    }

    #[test]
    fn handover_checks_parts_and_sha_then_messages_the_conductor() {
        let e = env();
        let sha = assigned(&e.ctx);

        let mut empty = handover_args(&sha);
        empty.not_run = "  ".into();
        let err = handover(&e.ctx, &empty).unwrap_err();
        assert!(err.to_string().contains("NOT RUN"), "{err}");

        let off = commit_file(&e.ctx.root, "main.txt", "main\n");
        let err = handover(&e.ctx, &handover_args(&off)).unwrap_err();
        assert!(err.to_string().contains("not on"), "{err}");

        let mut stranger = handover_args(&sha);
        stranger.from = "ava".into();
        assert!(handover(&e.ctx, &stranger).is_err());

        assert_eq!(state(&e.ctx), TaskState::Running);
        assert!(messages_for(&e.ctx, "conductor", false).unwrap().is_empty());

        handover(&e.ctx, &handover_args(&sha[..9])).unwrap();
        let t = &load_tasks(&e.ctx).unwrap().tasks[0];
        assert_eq!(t.state, TaskState::HandedOver);
        assert_eq!(t.sha.as_deref(), Some(sha.as_str()));
        let inbox = messages_for(&e.ctx, "conductor", true).unwrap();
        assert_eq!(inbox.len(), 1);
        assert_eq!(inbox[0].kind, MessageKind::Handover);
        let h = inbox[0].handover.as_ref().unwrap();
        assert_eq!(
            (h.sha.as_str(), h.what.as_str(), h.ran.as_str(), h.not_run.as_str()),
            (sha.as_str(), "w", "r", "nothing")
        );
        assert_eq!(
            (h.found.as_str(), h.shared.as_str(), h.screens.as_str()),
            ("f", "s", "none")
        );

        let twice = handover(&e.ctx, &handover_args(&sha)).unwrap_err();
        assert!(twice.to_string().contains("handed over"), "{twice}");
    }

    #[test]
    fn accept_and_send_back_move_states_and_message_the_worker() {
        let e = env();
        let sha = assigned(&e.ctx);
        let r9 = TaskRef { task: "R9".into() };
        let back = SendBackArgs {
            task: "R9".into(),
            reason: "screens missing".into(),
        };

        let err = accept(&e.ctx, &r9).unwrap_err();
        assert!(err.to_string().contains("running"), "{err}");
        let err = send_back(&e.ctx, &back).unwrap_err();
        assert!(err.to_string().contains("running"), "{err}");

        handover(&e.ctx, &handover_args(&sha)).unwrap();
        assert_eq!(messages_for(&e.ctx, "conductor", true).unwrap().len(), 1);
        accept(&e.ctx, &r9).unwrap();
        assert_eq!(state(&e.ctx), TaskState::Accepted);
        assert!(
            messages_for(&e.ctx, "conductor", true).unwrap().is_empty(),
            "an accepted hand-over no longer waits"
        );
        send_back(&e.ctx, &back).unwrap();
        assert_eq!(state(&e.ctx), TaskState::SentBack);

        let to_worker = messages_for(&e.ctx, "dana", true).unwrap();
        let sent: Vec<_> = to_worker.iter().filter(|m| m.kind == MessageKind::SendBack).collect();
        assert_eq!(sent.len(), 1);
        assert!(sent[0].body.contains("screens missing"));
        assert_eq!(sent[0].task.as_deref(), Some("R9"));

        // A sent-back task can be handed over again.
        handover(&e.ctx, &handover_args(&sha)).unwrap();
        assert_eq!(state(&e.ctx), TaskState::HandedOver);
    }

    #[test]
    fn tracker_writes_one_row_per_task() {
        let e = env();
        let sha = assigned(&e.ctx);
        handover(&e.ctx, &handover_args(&sha)).unwrap();
        let brief = e.ctx.briefs_dir().join("r10-second.md");
        std::fs::write(&brief, BRIEF.replace("R9", "R10")).unwrap();
        assign(&e.ctx, &assign_args("R10", "Dana", brief)).unwrap();

        tracker(&e.ctx).unwrap();
        let text = std::fs::read_to_string(e.ctx.crew.join("tracker.md")).unwrap();
        assert!(text.lines().any(|l| l.starts_with("Generated by")), "{text}");
        assert!(text.contains("| Task | Title | Worker | Branch | State | Sha |"));
        let rows: Vec<_> = text.lines().filter(|l| l.starts_with("| R")).collect();
        assert_eq!(rows.len(), 2, "{text}");
        assert_eq!(
            rows[0],
            format!(
                "| R9 | Demo task for tests | Dana | feat/r9-demo-task | handed over | {} |",
                &sha[..9]
            )
        );
        assert_eq!(
            rows[1],
            "| R10 | Demo task for tests | Dana | feat/r10-second | running |  |"
        );
    }
}
