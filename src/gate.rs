//! `crewhall gate` and `crewhall merge`. Owner: Ben.
//!
//! The gate merges the given task branches onto main in a detached scratch worktree, runs the steps of
//! `crew/gate.toml` there and records one structured result. Each branch enters at the sha its task was handed
//! over at, never at the branch tip. Green comes only from exit codes. `merge` moves main to that merged result
//! only while main is still where the gate saw it and every gated task is still accepted at the gated sha.

use anyhow::{Context, Result, bail};
use std::fs::{self, File};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::claims;
use crate::cli::GateArgs;
use crate::core;
use crate::ctx::{Ctx, now};
use crate::git;
use crate::model::{BranchTip, GateConfig, GateResult, GateStep, Message, MessageKind, StepResult, Task, TaskState};
use crate::store;
use crate::tasks::state_name;

pub fn gate(ctx: &Ctx, a: &GateArgs) -> Result<()> {
    refuse_if_frozen(ctx)?;
    let tasks = pick_tasks(ctx, &a.tasks)?;
    for line in newer_commits(ctx, &tasks) {
        println!("{line}");
    }
    let r = run_on(ctx, &tasks, "latest.json")?;
    for s in &r.steps {
        println!("{}", step_line(s));
    }
    match red_reason(&r) {
        None => {
            println!("GREEN");
            Ok(())
        }
        Some(why) => {
            println!("RED: {why}");
            bail!("gate {} is red", r.id)
        }
    }
}

pub fn merge(ctx: &Ctx) -> Result<()> {
    refuse_if_frozen(ctx)?;
    let root = &ctx.root;
    let Some(r) = store::read_json::<Option<GateResult>>(&ctx.gates_dir().join("latest.json"))? else {
        bail!("no gate result yet: run `crewhall gate` first");
    };
    if !r.green {
        bail!("the last gate {} is not green: fix it and run the gate again", r.id);
    }
    let Some(merged) = r.merged.as_deref() else {
        bail!("the last gate {} has no merged sha: run the gate again", r.id);
    };
    let main = git::main_branch(root)?;
    if git::sha(root, &format!("refs/heads/{main}"))? != r.base {
        bail!("{main} moved; run the gate again");
    }
    let mut tasks = core::load_tasks(ctx)?;
    for tip in &r.tips {
        let t = core::find_task(&mut tasks, &tip.task)?;
        if t.state != TaskState::Accepted {
            bail!("{} was {} since the gate", t.id, state_name(t.state));
        }
        if t.sha.as_deref() != Some(tip.sha.as_str()) {
            bail!("{} was handed over again since the gate: run the gate again", t.id);
        }
    }

    // Push first: if the remote refuses, nothing local has moved and the gate result stays valid for a retry.
    if git::run(root, &["remote"])?.lines().any(|l| l == "origin") {
        push_main(root, merged, &main)?;
    }
    let head = git::run(root, &["symbolic-ref", "--quiet", "--short", "HEAD"]).ok();
    if head.as_deref() == Some(main.as_str()) {
        git::run(root, &["merge", "--ff-only", merged])?;
    } else {
        git::run(root, &["update-ref", &format!("refs/heads/{main}"), merged, &r.base])?;
    }

    let short = &merged[..merged.len().min(7)];
    let closed: Vec<Task> = core::update_tasks(ctx, |tasks| {
        let mut out = vec![];
        for tip in &r.tips {
            let t = core::find_task(tasks, &tip.task)?;
            t.state = TaskState::Merged;
            t.sha = Some(merged.to_string());
            t.updated = now();
            out.push(t.clone());
        }
        Ok(out)
    })?;
    for t in &closed {
        claims::release_task(ctx, &t.id, &t.worker)?;
        core::post(
            ctx,
            Message {
                id: String::new(),
                from: "conductor".into(),
                to: t.worker.clone(),
                kind: MessageKind::Note,
                task: Some(t.id.clone()),
                body: format!("{} merged into {main} at {short}", t.id),
                handover: None,
                created: String::new(),
                read_by: vec![],
            },
        )?;
        println!("{} closed · {short}", t.id);
    }
    Ok(())
}

/// Run the gate steps on main itself, with no branch merged (D14.1). The result goes to `main-latest.json`, so
/// it never stands in for a merge gate.
pub fn check_main(ctx: &Ctx) -> Result<GateResult> {
    run_on(ctx, &[], "main-latest.json")
}

/// Merges stop while main is red.
fn refuse_if_frozen(ctx: &Ctx) -> Result<()> {
    if let Some(f) = crate::report::load_frozen(ctx)? {
        bail!(
            "merges are frozen since {}: main is red at {} ({}). Fix main, run `crewhall main-check`, then `crewhall unfreeze`",
            f.since,
            &f.sha[..f.sha.len().min(9)],
            f.reason
        );
    }
    Ok(())
}

/// Take the gate lock, run the gate and write `<id>.json` and `latest`, green or red.
fn run_on(ctx: &Ctx, tasks: &[Task], latest: &str) -> Result<GateResult> {
    let config: GateConfig = store::read_toml(&ctx.gate_file())?;
    if config.steps.is_empty() {
        bail!("no steps in {}: add [[step]] tables", ctx.gate_file().display());
    }
    let held = store::try_with_lock(&ctx.locks_dir().join("gate.lock"), || {
        let root = &ctx.root;
        let main = git::main_branch(root)?;
        let base = git::sha(root, &format!("refs/heads/{main}"))?;
        // The reviewed sha, not the branch tip: a commit after the hand-over is never merged unreviewed.
        let tips: Vec<BranchTip> = tasks
            .iter()
            .map(|t| BranchTip {
                task: t.id.clone(),
                branch: t.branch.clone(),
                sha: t.sha.clone().unwrap_or_default(),
            })
            .collect();
        let id = next_gate_id(ctx);
        let started = now();
        let unrecorded: Vec<&str> = tasks
            .iter()
            .filter(|t| t.sha.is_none())
            .map(|t| t.id.as_str())
            .collect();
        let (outcome, removed) = if unrecorded.is_empty() {
            let scratch = ctx.run_dir().join("scratch").join(&id);
            git::worktree_add_detached(root, &scratch, &base)?;
            let outcome = merge_and_test(ctx, &id, &scratch, &tips, &config.steps);
            (outcome, git::worktree_remove(root, &scratch))
        } else {
            let why = format!("{} has no handed-over sha: hand it over first", unrecorded.join(", "));
            (
                Ok((None, config.steps.iter().map(not_run).collect(), Some(why))),
                Ok(()),
            )
        };
        let (merged, steps, error) = outcome?;
        let green = error.is_none() && steps.iter().all(|s| s.passed);
        let r = GateResult {
            id,
            started,
            finished: now(),
            base,
            tips,
            merged,
            steps,
            green,
            error,
        };
        store::write_json(&ctx.gates_dir().join(format!("{}.json", r.id)), &r)?;
        store::write_json(&ctx.gates_dir().join(latest), &r)?;
        removed?;
        Ok(r)
    })?;
    held.context("another gate is running")
}

/// The ids given (in that order, each Accepted), else every Accepted task.
fn pick_tasks(ctx: &Ctx, ids: &[String]) -> Result<Vec<Task>> {
    let mut all = core::load_tasks(ctx)?;
    let picked: Vec<Task> = if ids.is_empty() {
        all.tasks
            .into_iter()
            .filter(|t| t.state == TaskState::Accepted)
            .collect()
    } else {
        let mut picked = vec![];
        for id in ids {
            let t = core::find_task(&mut all, id)?;
            if t.state != TaskState::Accepted {
                bail!(
                    "{} is {}; only an accepted task can be gated",
                    t.id,
                    state_name(t.state)
                );
            }
            picked.push(t.clone());
        }
        picked
    };
    if picked.is_empty() {
        bail!("no accepted task to gate");
    }
    Ok(picked)
}

/// One line per task whose branch has moved past the sha it was handed over at.
fn newer_commits(ctx: &Ctx, tasks: &[Task]) -> Vec<String> {
    tasks
        .iter()
        .filter(|t| {
            let tip = git::sha(&ctx.root, &format!("refs/heads/{}", t.branch));
            t.sha.is_some() && tip.is_ok_and(|tip| Some(tip) != t.sha)
        })
        .map(|t| {
            format!(
                "{} has newer commits than its hand-over; gating the handed-over sha",
                t.id
            )
        })
        .collect()
}

/// A time stamp, with a counter when an earlier gate already used it.
fn next_gate_id(ctx: &Ctx) -> String {
    let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%S").to_string();
    let mut id = stamp.clone();
    let mut n = 2;
    while ctx.gates_dir().join(format!("{id}.json")).exists() {
        id = format!("{stamp}-{n:02}");
        n += 1;
    }
    id
}

/// The merged sha (None on a conflict), the step results, and the conflict message.
type Outcome = (Option<String>, Vec<StepResult>, Option<String>);

/// Merge every branch into the scratch worktree, then run the steps. A conflict runs no step.
/// Push the merged sha to origin's main without force. `CREWHALL_MERGE=1` tells the main-branch pre-push lock that
/// this push comes from a green gate.
fn push_main(root: &Path, merged: &str, main: &str) -> Result<()> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["push", "origin", &format!("{merged}:refs/heads/{main}")])
        .env("CREWHALL_MERGE", "1")
        .output()?;
    if !out.status.success() {
        bail!(
            "push to origin {main} was refused: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

fn merge_and_test(ctx: &Ctx, id: &str, scratch: &Path, tips: &[BranchTip], steps: &[GateStep]) -> Result<Outcome> {
    for t in tips {
        // The tested sha, not the branch name, so a commit landing mid-gate is never merged untested.
        let msg = format!("Merge {} ({})", t.branch, t.task);
        if let Err(e) = git::run(scratch, &["merge", "--no-ff", "--no-edit", "-m", &msg, &t.sha]) {
            let files = git::run(scratch, &["diff", "--name-only", "--diff-filter=U"])?;
            if files.is_empty() {
                return Err(e);
            }
            git::run(scratch, &["merge", "--abort"])?;
            let files = files.lines().collect::<Vec<_>>().join(", ");
            let why = format!("merge conflict on {} ({}) in: {files}", t.branch, t.task);
            return Ok((None, steps.iter().map(not_run).collect(), Some(why)));
        }
    }
    let merged = git::sha(scratch, "HEAD")?;
    let logs = ctx.gates_dir().join(id);
    fs::create_dir_all(&logs)?;
    let mut out: Vec<StepResult> = vec![];
    for s in steps {
        if out.last().is_some_and(|r| !r.passed) {
            out.push(not_run(s));
        } else {
            out.push(run_step(scratch, &logs.join(format!("{}.log", s.name)), s)?);
        }
    }
    Ok((Some(merged), out, None))
}

fn not_run(s: &GateStep) -> StepResult {
    StepResult {
        name: s.name.clone(),
        run: s.run.clone(),
        exit_code: None,
        passed: false,
        duration_ms: 0,
        log: String::new(),
    }
}

/// `sh -c <run>` in its own process group, output to `log`; the whole group is killed at the timeout.
fn run_step(dir: &Path, log: &Path, s: &GateStep) -> Result<StepResult> {
    let out = File::create(log).with_context(|| format!("creating {}", log.display()))?;
    let start = Instant::now();
    let mut child = Command::new("sh")
        .arg("-c")
        .arg(&s.run)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(out.try_clone()?)
        .stderr(out)
        .process_group(0)
        .spawn()
        .with_context(|| format!("starting step {}", s.name))?;
    let deadline = start + Duration::from_secs(s.timeout_secs);
    let status = loop {
        if let Some(st) = child.try_wait()? {
            break Some(st);
        }
        if Instant::now() >= deadline {
            // The exact process group of this step, never a name pattern.
            let _ = Command::new("kill")
                .args(["-KILL", "--", &format!("-{}", child.id())])
                .stderr(Stdio::null())
                .status();
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let exit_code = status.and_then(|st| st.code());
    Ok(StepResult {
        name: s.name.clone(),
        run: s.run.clone(),
        exit_code,
        passed: exit_code == Some(0),
        duration_ms: start.elapsed().as_millis(),
        log: log.to_string_lossy().into_owned(),
    })
}

/// `✓ build 3.2s`, `✕ test 10.1s  log: <path>` or `· lint not run`.
fn step_line(s: &StepResult) -> String {
    let secs = s.duration_ms as f64 / 1000.0;
    if s.passed {
        format!("✓ {} {secs:.1}s", s.name)
    } else if s.log.is_empty() {
        format!("· {} not run", s.name)
    } else {
        format!("✕ {} {secs:.1}s  log: {}", s.name, s.log)
    }
}

fn red_reason(r: &GateResult) -> Option<String> {
    if r.green {
        return None;
    }
    if let Some(e) = &r.error {
        return Some(e.clone());
    }
    Some(match r.steps.iter().find(|s| !s.passed) {
        Some(StepResult {
            name,
            exit_code: Some(code),
            ..
        }) => format!("{name} exited {code}"),
        Some(s) => format!("{} was killed (timeout or signal)", s.name),
        None => "not green".into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::testing::{Env, env};
    use crate::core::{load_tasks, messages_for, update_tasks};
    use crate::ctx::now;
    use crate::git::{self, testing::commit_file};
    use crate::model::{GateResult, Task, TaskState};
    use std::fs;
    use std::path::PathBuf;

    /// A task in state Accepted on a new branch from main with one commit of `file`, handed over at that commit.
    fn accepted(e: &Env, id: &str, file: &str, body: &str) -> PathBuf {
        let branch = format!("feat/{}", id.to_lowercase());
        let wt = e.ctx.worktrees_dir().join(format!("w-{id}"));
        git::worktree_add(&e.ctx.root, &wt, &branch, "main").unwrap();
        let sha = commit_file(&wt, file, body);
        update_tasks(&e.ctx, |t| {
            t.tasks.push(Task {
                id: id.into(),
                title: format!("task {id}"),
                worker: format!("w-{}", id.to_lowercase()),
                branch: branch.clone(),
                worktree: wt.to_string_lossy().into_owned(),
                brief: format!("crew/briefs/{id}.md"),
                state: TaskState::Accepted,
                sha: Some(sha),
                created: now(),
                updated: now(),
            });
            Ok(())
        })
        .unwrap();
        wt
    }

    fn steps(e: &Env, toml: &str) {
        fs::write(e.ctx.gate_file(), toml).unwrap();
    }

    fn latest(e: &Env) -> GateResult {
        serde_json::from_str(&fs::read_to_string(e.ctx.gates_dir().join("latest.json")).unwrap()).unwrap()
    }

    fn gate_all(e: &Env) -> Result<()> {
        gate(&e.ctx, &GateArgs { tasks: vec![] })
    }

    #[test]
    fn a_frozen_main_refuses_gate_and_merge_and_main_check_writes_its_own_result() {
        let e = env();
        steps(&e, "[[step]]\nname = \"ok\"\nrun = \"true\"\n");
        accepted(&e, "R1", "a.txt", "a\n");
        let main = check_main(&e.ctx).unwrap();
        assert!(main.green && main.tips.is_empty());
        assert!(e.ctx.gates_dir().join("main-latest.json").exists());
        assert!(!e.ctx.gates_dir().join("latest.json").exists());
        store::write_json(
            &e.ctx.run_dir().join("frozen.json"),
            &crate::model::Frozen {
                since: now(),
                reason: "test red".into(),
                sha: "abcdef0123".into(),
            },
        )
        .unwrap();
        assert!(gate_all(&e).unwrap_err().to_string().contains("frozen"));
        assert!(merge(&e.ctx).unwrap_err().to_string().contains("frozen"));
    }

    fn scratch_is_empty(e: &Env) -> bool {
        let d = e.ctx.run_dir().join("scratch");
        !d.exists() || fs::read_dir(d).unwrap().next().is_none()
    }

    const TRUE_STEPS: &str = r#"
[[step]]
name = "build"
run = "test -f a.txt && test -f b.txt"

[[step]]
name = "test"
run = "true"
"#;

    #[test]
    fn two_green_branches_merge_into_main() {
        let e = env();
        accepted(&e, "R1", "a.txt", "a\n");
        accepted(&e, "R2", "b.txt", "b\n");
        steps(&e, TRUE_STEPS);
        let base = git::sha(&e.ctx.root, "main").unwrap();

        gate_all(&e).unwrap();
        let r = latest(&e);
        assert!(r.green);
        assert_eq!(r.base, base);
        assert_eq!(r.tips.len(), 2);
        assert!(r.steps.iter().all(|s| s.passed && s.exit_code == Some(0)));
        assert!(e.ctx.gates_dir().join(format!("{}.json", r.id)).exists());
        assert!(PathBuf::from(&r.steps[0].log).exists());
        assert!(scratch_is_empty(&e));
        let merged = r.merged.clone().unwrap();

        merge(&e.ctx).unwrap();
        assert_eq!(git::sha(&e.ctx.root, "main").unwrap(), merged);
        assert!(e.ctx.root.join("a.txt").exists() && e.ctx.root.join("b.txt").exists());
        let subject = git::run(&e.ctx.root, &["log", "-1", "--format=%s", "main"]).unwrap();
        assert_eq!(subject, "Merge feat/r2 (R2)");
        let tasks = load_tasks(&e.ctx).unwrap();
        for t in &tasks.tasks {
            assert_eq!(t.state, TaskState::Merged);
            assert_eq!(t.sha.as_deref(), Some(merged.as_str()));
            assert_eq!(messages_for(&e.ctx, &t.worker, true).unwrap().len(), 1);
        }
    }

    #[test]
    fn a_failing_step_is_red_and_blocks_the_merge() {
        let e = env();
        accepted(&e, "R1", "a.txt", "a\n");
        steps(
            &e,
            "[[step]]\nname = \"check\"\nrun = \"false\"\n\n[[step]]\nname = \"later\"\nrun = \"true\"\n",
        );
        let base = git::sha(&e.ctx.root, "main").unwrap();

        assert!(gate_all(&e).is_err());
        let r = latest(&e);
        assert!(!r.green);
        assert_eq!(r.steps[0].exit_code, Some(1));
        assert!(!r.steps[0].passed);
        assert_eq!(r.steps[1].exit_code, None);
        assert!(!r.steps[1].passed);
        assert!(scratch_is_empty(&e));

        let err = merge(&e.ctx).unwrap_err().to_string();
        assert!(err.contains("not green"), "{err}");
        assert_eq!(git::sha(&e.ctx.root, "main").unwrap(), base);
    }

    #[test]
    fn a_conflict_is_red_naming_the_branch_and_runs_no_step() {
        let e = env();
        accepted(&e, "R1", "README.md", "one\n");
        accepted(&e, "R2", "README.md", "two\n");
        steps(&e, "[[step]]\nname = \"build\"\nrun = \"true\"\n");

        assert!(gate_all(&e).is_err());
        let r = latest(&e);
        assert!(!r.green);
        assert_eq!(r.merged, None);
        let why = r.error.unwrap();
        assert!(why.contains("feat/r2") && why.contains("README.md"), "{why}");
        assert!(r.steps.iter().all(|s| s.exit_code.is_none() && !s.passed));
        assert!(!e.ctx.gates_dir().join(&r.id).join("build.log").exists());
        assert!(scratch_is_empty(&e));
    }

    /// Send R1 back, hand it over again at `sha` and accept it, through the real lifecycle.
    fn handed_over_again(e: &Env, sha: &str) {
        let back = crate::cli::SendBackArgs {
            task: "R1".into(),
            reason: "again".into(),
        };
        crate::tasks::send_back(&e.ctx, &back).unwrap();
        let h = crate::cli::HandoverArgs {
            task: "R1".into(),
            from: "w-r1".into(),
            sha: sha.into(),
            what: "w".into(),
            ran: "r".into(),
            not_run: "nothing".into(),
            found: "f".into(),
            shared: "s".into(),
            screens: "none".into(),
        };
        crate::tasks::handover_quiet(&e.ctx, &h).unwrap();
        crate::tasks::accept(&e.ctx, &crate::cli::TaskRef { task: "R1".into() }).unwrap();
    }

    #[test]
    fn a_task_handed_over_again_after_the_gate_is_refused() {
        let e = env();
        let wt = accepted(&e, "R1", "a.txt", "a\n");
        steps(&e, "[[step]]\nname = \"build\"\nrun = \"true\"\n");
        gate_all(&e).unwrap();
        let base = git::sha(&e.ctx.root, "main").unwrap();
        let late = commit_file(&wt, "late.txt", "late\n");
        handed_over_again(&e, &late);

        let err = merge(&e.ctx).unwrap_err().to_string();
        assert!(err.contains("R1 was handed over again since the gate"), "{err}");
        assert_eq!(git::sha(&e.ctx.root, "main").unwrap(), base);
    }

    // R15 item 1: the gate tests and merges the handed-over sha, not the branch tip.
    #[test]
    fn the_gate_tests_and_merges_the_handed_over_sha_not_the_branch_tip() {
        let e = env();
        let wt = accepted(&e, "R1", "a.txt", "a\n");
        let reviewed = load_tasks(&e.ctx).unwrap().tasks[0].sha.clone().unwrap();
        commit_file(&wt, "late.txt", "late\n");
        steps(&e, "[[step]]\nname = \"no-late\"\nrun = \"test ! -f late.txt\"\n");

        let tasks = pick_tasks(&e.ctx, &[]).unwrap();
        assert_eq!(
            newer_commits(&e.ctx, &tasks),
            vec!["R1 has newer commits than its hand-over; gating the handed-over sha"]
        );
        gate_all(&e).unwrap();
        let r = latest(&e);
        assert!(r.green);
        assert_eq!(r.tips[0].sha, reviewed);

        merge(&e.ctx).unwrap();
        assert!(e.ctx.root.join("a.txt").exists());
        assert!(!e.ctx.root.join("late.txt").exists());
        let on_main = git::run(&e.ctx.root, &["ls-tree", "--name-only", "main"]).unwrap();
        assert!(!on_main.lines().any(|l| l == "late.txt"), "{on_main}");
    }

    // R15 item 1: a task with no recorded sha is never gated; the refusal is a red result.
    #[test]
    fn a_task_without_a_handed_over_sha_is_refused() {
        let e = env();
        accepted(&e, "R1", "a.txt", "a\n");
        update_tasks(&e.ctx, |t| {
            t.tasks[0].sha = None;
            Ok(())
        })
        .unwrap();
        steps(&e, "[[step]]\nname = \"build\"\nrun = \"true\"\n");

        assert!(gate_all(&e).is_err());
        let r = latest(&e);
        assert!(!r.green);
        assert_eq!(r.merged, None);
        let why = r.error.unwrap();
        assert!(why.contains("R1 has no handed-over sha"), "{why}");
        assert!(r.steps.iter().all(|s| s.exit_code.is_none() && !s.passed));
        assert!(scratch_is_empty(&e));
    }

    // R15 item 2: explicit ids refuse a task that is not Accepted, naming its state.
    #[test]
    fn explicit_ids_refuse_a_task_that_is_not_accepted() {
        let e = env();
        accepted(&e, "R1", "a.txt", "a\n");
        steps(&e, "[[step]]\nname = \"build\"\nrun = \"true\"\n");
        update_tasks(&e.ctx, |t| {
            t.tasks[0].state = TaskState::HandedOver;
            Ok(())
        })
        .unwrap();

        let err = gate(
            &e.ctx,
            &GateArgs {
                tasks: vec!["r1".into()],
            },
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("R1 is handed over"), "{err}");
        assert!(!e.ctx.gates_dir().join("latest.json").exists());
    }

    // R15 item 3: merge re-checks that every gated task is still Accepted at the gated sha.
    #[test]
    fn merge_refuses_a_task_sent_back_since_the_gate() {
        let e = env();
        accepted(&e, "R1", "a.txt", "a\n");
        steps(&e, "[[step]]\nname = \"build\"\nrun = \"true\"\n");
        gate_all(&e).unwrap();
        let base = git::sha(&e.ctx.root, "main").unwrap();
        let back = crate::cli::SendBackArgs {
            task: "R1".into(),
            reason: "not yet".into(),
        };
        crate::tasks::send_back(&e.ctx, &back).unwrap();

        let err = merge(&e.ctx).unwrap_err().to_string();
        assert!(err.contains("R1 was sent back since the gate"), "{err}");
        assert_eq!(git::sha(&e.ctx.root, "main").unwrap(), base);
        assert_eq!(load_tasks(&e.ctx).unwrap().tasks[0].state, TaskState::SentBack);
    }

    // R15 item 4: closing a task releases its claims and its worker's untagged ones, nothing else.
    #[test]
    fn merge_releases_the_claims_of_the_closed_task() {
        use crate::claims::{ensure, holder};
        let e = env();
        accepted(&e, "R1", "a.txt", "a\n");
        steps(&e, "[[step]]\nname = \"build\"\nrun = \"true\"\n");
        ensure(&e.ctx, "a.txt", "w-r1", Some("R1")).unwrap().unwrap();
        ensure(&e.ctx, "src/untagged.rs", "w-r1", None).unwrap().unwrap();
        ensure(&e.ctx, "src/other-task.rs", "w-r1", Some("R7"))
            .unwrap()
            .unwrap();
        ensure(&e.ctx, "src/ben.rs", "ben", None).unwrap().unwrap();
        ensure(&e.ctx, "src/for-r1.rs", "ben", Some("r1")).unwrap().unwrap();
        gate_all(&e).unwrap();

        merge(&e.ctx).unwrap();
        assert_eq!(holder(&e.ctx, "a.txt").unwrap(), None);
        assert_eq!(holder(&e.ctx, "src/untagged.rs").unwrap(), None);
        assert_eq!(holder(&e.ctx, "src/other-task.rs").unwrap().unwrap().worker, "w-r1");
        assert_eq!(holder(&e.ctx, "src/ben.rs").unwrap().unwrap().worker, "ben");
        assert_eq!(holder(&e.ctx, "src/for-r1.rs").unwrap(), None);
    }

    #[test]
    fn main_that_moved_after_the_gate_is_refused() {
        let e = env();
        accepted(&e, "R1", "a.txt", "a\n");
        steps(&e, "[[step]]\nname = \"build\"\nrun = \"true\"\n");
        gate_all(&e).unwrap();
        commit_file(&e.ctx.root, "main.txt", "m\n");

        let err = merge(&e.ctx).unwrap_err().to_string();
        assert!(err.contains("main moved"), "{err}");
    }

    #[test]
    fn a_held_lock_fails_at_once() {
        let e = env();
        accepted(&e, "R1", "a.txt", "a\n");
        steps(&e, "[[step]]\nname = \"build\"\nrun = \"true\"\n");
        fs::create_dir_all(e.ctx.locks_dir()).unwrap();
        let held = fs::File::create(e.ctx.locks_dir().join("gate.lock")).unwrap();
        held.lock().unwrap();

        let err = gate_all(&e).unwrap_err().to_string();
        assert!(err.contains("another gate is running"), "{err}");
        assert!(!e.ctx.gates_dir().join("latest.json").exists());
        held.unlock().unwrap();
    }

    #[test]
    fn a_step_over_its_timeout_is_killed_with_its_children() {
        let e = env();
        accepted(&e, "R1", "a.txt", "a\n");
        let pid_file = e.ctx.root.parent().unwrap().join("child.pid");
        let run = format!("sleep 30 & echo $! > {}; wait", pid_file.display());
        steps(
            &e,
            &format!("[[step]]\nname = \"slow\"\nrun = \"{run}\"\ntimeout_secs = 1\n"),
        );

        assert!(gate_all(&e).is_err());
        let r = latest(&e);
        assert_eq!(r.steps[0].exit_code, None);
        assert!(!r.steps[0].passed);
        assert!(r.steps[0].duration_ms < 10_000);
        let pid = fs::read_to_string(&pid_file).unwrap().trim().to_string();
        assert!(gone(&pid), "the step's child {pid} is still running");
        assert!(scratch_is_empty(&e));
    }

    /// True once the process has exited (no /proc entry, or a zombie awaiting its reaper), within 3 s.
    fn gone(pid: &str) -> bool {
        for _ in 0..60 {
            match fs::read_to_string(format!("/proc/{pid}/stat")) {
                Err(_) => return true,
                Ok(s) if s.split(' ').nth(2) == Some("Z") => return true,
                Ok(_) => std::thread::sleep(std::time::Duration::from_millis(50)),
            }
        }
        false
    }

    #[test]
    fn merge_pushes_main_to_an_origin_remote() {
        let e = env();
        let bare = e.ctx.root.parent().unwrap().join("origin.git");
        git::run(&e.ctx.root, &["clone", "-q", "--bare", ".", &bare.to_string_lossy()]).unwrap();
        git::run(&e.ctx.root, &["remote", "add", "origin", &bare.to_string_lossy()]).unwrap();
        accepted(&e, "R1", "a.txt", "a\n");
        steps(&e, "[[step]]\nname = \"build\"\nrun = \"true\"\n");
        gate_all(&e).unwrap();

        merge(&e.ctx).unwrap();
        let merged = latest(&e).merged.unwrap();
        assert_eq!(git::sha(&bare, "refs/heads/main").unwrap(), merged);
    }

    #[test]
    fn merge_moves_the_ref_when_main_is_not_checked_out() {
        let e = env();
        accepted(&e, "R1", "a.txt", "a\n");
        steps(&e, "[[step]]\nname = \"build\"\nrun = \"true\"\n");
        gate_all(&e).unwrap();
        git::run(&e.ctx.root, &["checkout", "-q", "--detach"]).unwrap();

        merge(&e.ctx).unwrap();
        assert_eq!(git::sha(&e.ctx.root, "main").unwrap(), latest(&e).merged.unwrap());
    }

    #[test]
    fn gate_refuses_without_steps_or_tasks() {
        let e = env();
        accepted(&e, "R1", "a.txt", "a\n");
        let err = gate_all(&e).unwrap_err().to_string();
        assert!(err.contains("no steps"), "{err}");

        steps(&e, "[[step]]\nname = \"build\"\nrun = \"true\"\n");
        update_tasks(&e.ctx, |t| {
            t.tasks[0].state = TaskState::Running;
            Ok(())
        })
        .unwrap();
        let err = gate_all(&e).unwrap_err().to_string();
        assert!(err.contains("no accepted task"), "{err}");
    }
}
