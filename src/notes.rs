//! The conductor's notes and timed check: tick, summary, recover, decisions, lessons, now.md, main check and the
//! merge freeze. Owner: Gina.
//!
//! Built from the files with no model (D16); the crew picture comes from `report::build`.

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Local, NaiveDate, Utc};
use serde::Serialize;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::cli::DecideArgs;
use crate::core;
use crate::ctx::Ctx;
use crate::gate;
use crate::git;
use crate::model::{Frozen, GateResult, Message, MessageKind, Sessions, TaskState};
use crate::report::{self, Report, TaskView, WaitItem, WorkerView};
use crate::store;

/// A worker idle this long with a running task and no hand-over gets a nudge.
const IDLE_NUDGE_MINUTES: i64 = 20;
const GENERATED: &str = "<!-- crewhall:generated -->";
const GENERATED_END: &str = "<!-- /crewhall:generated -->";

// ---------- tick ----------

/// One thing that needs attention now, with the command that settles it.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct TickItem {
    pub kind: String,
    pub task: Option<String>,
    pub worker: Option<String>,
    pub text: String,
    pub command: String,
}

pub fn tick(ctx: &Ctx, json: bool) -> Result<()> {
    print!("{}", render_tick(&tick_items(ctx)?, json)?);
    Ok(())
}

fn item(kind: &str, task: Option<&str>, worker: Option<&str>, text: String, command: String) -> TickItem {
    TickItem {
        kind: kind.into(),
        task: task.map(String::from),
        worker: worker.map(String::from),
        text,
        command,
    }
}

fn read_cmd(id: &str, reader: &str) -> String {
    format!("crewhall inbox read {id} --as {reader}")
}

/// Tasks the worker should be working on: running, or sent back to it for more.
fn running(w: &WorkerView) -> impl Iterator<Item = &TaskView> {
    w.tasks
        .iter()
        .filter(|t| t.state == "running" || t.state == "sent_back")
}

/// Most urgent first. The report's `waiting` list is the owner's and leaves hand-overs and questions out in auto
/// mode, so those come from the task records and the conductor's unread messages instead.
fn tick_items(ctx: &Ctx) -> Result<Vec<TickItem>> {
    let r = report::build(ctx)?;
    let conductor = core::messages_for(ctx, "conductor", true)?;
    let is_worker = |id: &str| r.workers.iter().any(|w| w.id == id);
    let mut out = vec![];

    // Owner-only requests, then alerts; a message to "all" is listed once. The report's item does not say who the
    // message is for, so the reader is the conductor when it sits in the conductor's unread list, else the owner.
    let mut seen: Vec<&str> = vec![];
    for kind in ["owner_only", "alert"] {
        for w in r.waiting.iter().filter(|w| w.kind == kind) {
            let Some(id) = w.message.as_deref() else { continue };
            if seen.contains(&id) {
                continue;
            }
            seen.push(id);
            let text = if kind == "owner_only" {
                format!("{} asks the owner: {}", w.from, w.text)
            } else {
                w.text.clone()
            };
            let worker = is_worker(&w.from).then_some(w.from.as_str());
            let reader = if conductor.iter().any(|m| m.id == id) {
                "conductor"
            } else {
                "owner"
            };
            out.push(item(kind, w.task.as_deref(), worker, text, read_cmd(id, reader)));
        }
    }

    if let Some(f) = &r.frozen {
        let text = format!(
            "merges are frozen since {}: main is red at {} ({})",
            f.since,
            short(&f.sha, 9),
            f.reason
        );
        out.push(item(
            "frozen",
            None,
            None,
            text,
            "crewhall main-check && crewhall unfreeze".into(),
        ));
    }

    if let Some(g) = r.last_gate.as_ref().filter(|g| !g.green) {
        let text = format!("the last gate {} is red: {}", g.id, red_step(g));
        out.push(item("gate_red", None, None, text, "crewhall gate".into()));
    }

    for t in r.tasks.iter().filter(|t| t.state == "handed_over") {
        let m = conductor.iter().rev().find(|m| {
            m.kind == MessageKind::Handover && m.task.as_deref().is_some_and(|x| x.eq_ignore_ascii_case(&t.id))
        });
        let command = match m {
            Some(m) => read_cmd(&m.id, "conductor"),
            None => format!("crewhall accept {}", t.id),
        };
        let text = format!("{} handed {} over for review: {}", t.worker, t.id, t.title);
        out.push(item("handover", Some(&t.id), Some(&t.worker), text, command));
    }

    for m in &conductor {
        let (kind, verb) = match m.kind {
            MessageKind::Question => ("question", "asks"),
            MessageKind::Proposal => ("proposal", "proposes"),
            _ => continue,
        };
        let text = format!("{} {verb}: {}", m.from, first_line(&m.body));
        let worker = is_worker(&m.from).then_some(m.from.as_str());
        out.push(item(
            kind,
            m.task.as_deref(),
            worker,
            text,
            read_cmd(&m.id, "conductor"),
        ));
    }

    for w in r
        .workers
        .iter()
        .filter(|w| w.state == "stopped" || w.state == "unknown")
    {
        let how = if w.state == "stopped" {
            "stopped"
        } else {
            "has no state"
        };
        for t in running(w) {
            let text = format!("{} {how} while {} is running", w.name, t.id);
            let command = format!("crewhall launch {} --task {}", w.id, t.id);
            out.push(item("stopped", Some(&t.id), Some(&w.id), text, command));
        }
    }

    let now = Utc::now();
    for w in r.workers.iter().filter(|w| w.state == "idle") {
        let Some(mins) = w.since.as_deref().and_then(|s| minutes_since(s, now)) else {
            continue;
        };
        if mins < IDLE_NUDGE_MINUTES {
            continue;
        }
        for t in running(w) {
            let text = format!("{} idle for {mins} min on {} with no hand-over", w.name, t.id);
            let command = format!("crewhall say {} \"{}: hand over, or say what blocks you\"", w.id, t.id);
            out.push(item("idle", Some(&t.id), Some(&w.id), text, command));
        }
    }

    for w in r.workers.iter().filter(|w| w.state == "waiting") {
        let text = format!("{} is waiting for a permission or an answer", w.name);
        let task = w.tasks.first().map(|t| t.id.as_str());
        out.push(item(
            "waiting",
            task,
            Some(&w.id),
            text,
            format!("crewhall peek {}", w.id),
        ));
    }

    for w in r.workers.iter().filter(|w| w.state == "limit") {
        let text = format!("{} hit a usage limit", w.name);
        let task = w.tasks.first().map(|t| t.id.as_str());
        out.push(item("limit", task, Some(&w.id), text, "crewhall budget".into()));
    }

    if let Some(g) = r.last_gate.as_ref().filter(|g| g.green && r.frozen.is_none()) {
        let ready: Vec<&str> = g
            .tips
            .iter()
            .filter(|tip| r.tasks.iter().any(|t| t.id == tip.task && t.state == "accepted"))
            .map(|tip| tip.task.as_str())
            .collect();
        if !ready.is_empty() {
            let text = format!("the gate is green for {}: merge it", ready.join(", "));
            out.push(item(
                "merge",
                ready.first().copied(),
                None,
                text,
                "crewhall merge".into(),
            ));
        }
    }

    let gated = |id: &str| {
        r.last_gate
            .as_ref()
            .is_some_and(|g| g.tips.iter().any(|tip| tip.task == id))
    };
    for t in r.tasks.iter().filter(|t| t.state == "accepted" && !gated(&t.id)) {
        let text = format!("{} is accepted and not gated yet: {}", t.id, t.title);
        out.push(item(
            "accepted",
            Some(&t.id),
            Some(&t.worker),
            text,
            "crewhall gate".into(),
        ));
    }
    Ok(out)
}

fn render_tick(items: &[TickItem], json: bool) -> Result<String> {
    if json {
        return Ok(serde_json::to_string_pretty(items)? + "\n");
    }
    if items.is_empty() {
        return Ok("all quiet\n".into());
    }
    Ok(items
        .iter()
        .map(|i| format!("[{}] {}  → {}\n", i.kind, i.text, i.command))
        .collect())
}

// ---------- summary ----------

#[derive(Debug, Serialize)]
struct Summary {
    merged_today: Vec<MergedTask>,
    /// Open tasks keyed by state.
    open: BTreeMap<String, Vec<TaskView>>,
    waiting: Vec<WaitItem>,
    last_gate: Option<LastGate>,
}

#[derive(Debug, Serialize)]
struct MergedTask {
    task: String,
    title: String,
    sha: String,
}

#[derive(Debug, Serialize)]
struct LastGate {
    id: String,
    finished: String,
    green: bool,
    /// Why it is red: the conflict or the first failed step.
    red: Option<String>,
}

pub fn summary(ctx: &Ctx, json: bool) -> Result<()> {
    print!("{}", summary_text(ctx, json)?);
    Ok(())
}

fn summary_text(ctx: &Ctx, json: bool) -> Result<String> {
    let r = report::build(ctx)?;
    let today = Local::now().date_naive();
    let merged_today = r
        .tasks
        .iter()
        .filter(|t| t.state == "merged" && local_date(&t.updated) == Some(today))
        .map(|t| MergedTask {
            task: t.id.clone(),
            title: t.title.clone(),
            sha: short(t.sha.as_deref().unwrap_or(""), 7).into(),
        })
        .collect();
    let mut open: BTreeMap<String, Vec<TaskView>> = BTreeMap::new();
    for t in r.tasks.iter().filter(|t| t.state != "merged") {
        open.entry(t.state.clone()).or_default().push(t.clone());
    }
    let last_gate = r.last_gate.as_ref().map(|g| LastGate {
        id: g.id.clone(),
        finished: g.finished.clone(),
        green: g.green,
        red: (!g.green).then(|| red_step(g)),
    });
    let s = Summary {
        merged_today,
        open,
        waiting: r.waiting,
        last_gate,
    };
    if json {
        return Ok(serde_json::to_string_pretty(&s)? + "\n");
    }

    let mut out = String::from("merged today:\n");
    if s.merged_today.is_empty() {
        out.push_str("  none\n");
    }
    for m in &s.merged_today {
        out.push_str(&format!("  {} {} {}\n", m.task, m.title, m.sha));
    }
    out.push_str("open:\n");
    if s.open.is_empty() {
        out.push_str("  none\n");
    }
    for (state, tasks) in &s.open {
        let list: Vec<_> = tasks
            .iter()
            .map(|t| format!("{} {} ({})", t.id, t.title, t.worker))
            .collect();
        out.push_str(&format!("  {state}: {}\n", list.join("; ")));
    }
    out.push_str("waiting for the owner:\n");
    if s.waiting.is_empty() {
        out.push_str("  nothing\n");
    }
    for w in &s.waiting {
        out.push_str(&format!("  [{}] {}: {}\n", w.kind, w.from, w.text));
    }
    out.push_str(&match &s.last_gate {
        None => "last gate: none\n".to_string(),
        Some(g) if g.green => format!("last gate: {} green at {}\n", g.id, g.finished),
        Some(g) => format!(
            "last gate: {} red at {}: {}\n",
            g.id,
            g.finished,
            g.red.as_deref().unwrap_or("")
        ),
    });
    Ok(out)
}

// ---------- recover ----------

pub fn recover(ctx: &Ctx) -> Result<()> {
    print!("{}", recover_text(ctx)?);
    Ok(())
}

/// Read only: nothing here creates or changes a file.
fn recover_text(ctx: &Ctx) -> Result<String> {
    let r = report::build(ctx)?;
    // The report's task view carries no worktree path.
    let tasks = core::load_tasks(ctx)?;
    let sessions: Sessions = store::read_json(&ctx.run_dir().join("sessions.json"))?;
    let mut out = String::new();
    for t in tasks.tasks.iter().filter(|t| t.state != TaskState::Merged) {
        let mut fine: Vec<String> = vec![];
        let mut wrong: Vec<String> = vec![];
        if Path::new(&t.worktree).is_dir() {
            fine.push("worktree ok".into());
        } else {
            wrong.push(format!("worktree missing at {}", t.worktree));
        }
        if git::branch_exists(&ctx.root, &t.branch) {
            fine.push(format!("branch {} ok", t.branch));
        } else {
            wrong.push(format!("branch {} missing", t.branch));
        }
        let recorded = sessions
            .sessions
            .iter()
            .any(|s| s.worker == t.worker && s.task.as_deref().is_none_or(|x| x.eq_ignore_ascii_case(&t.id)));
        if recorded {
            fine.push("session recorded".into());
        } else {
            wrong.push("no session recorded".into());
        }
        match r.workers.iter().find(|w| w.id == t.worker).map(|w| w.state.as_str()) {
            Some("stopped") => wrong.push(format!("{} stopped", t.worker)),
            None | Some("unknown") => wrong.push(format!("{} has no state", t.worker)),
            Some(s) => fine.push(format!("{} {s}", t.worker)),
        }
        let head = format!("{} ({}, {})", t.id, t.worker, report::task_state_name(t.state));
        if wrong.is_empty() {
            out.push_str(&format!("{head}: fine ({})\n", fine.join(", ")));
        } else {
            let ok = if fine.is_empty() {
                "nothing".to_string()
            } else {
                fine.join(", ")
            };
            out.push_str(&format!(
                "{head}: {}; fine: {ok}  → crewhall launch {} --task {}\n",
                wrong.join(", "),
                t.worker,
                t.id
            ));
        }
    }
    if out.is_empty() {
        out.push_str("no open task\n");
    }

    // The lock file stays once a gate ran; only a held lock means a gate process is still at work.
    let lock = ctx.locks_dir().join("gate.lock");
    if lock.exists() && store::try_with_lock(&lock, || Ok(()))?.is_none() {
        out.push_str(&format!("a gate is running: {} is held\n", lock.display()));
    } else {
        let scratch = ctx.run_dir().join("scratch");
        if scratch.is_dir() {
            let mut left = fs::read_dir(&scratch)?
                .map(|e| e.map(|e| e.path()))
                .collect::<Result<Vec<_>, _>>()?;
            left.sort();
            for p in left {
                out.push_str(&format!(
                    "gate scratch folder left behind: {0}  → git worktree remove --force {0}\n",
                    p.display()
                ));
            }
        }
    }
    Ok(out)
}

// ---------- decisions ----------

pub fn decide(ctx: &Ctx, a: &DecideArgs) -> Result<()> {
    println!("{}", add_decision(ctx, a)?);
    Ok(())
}

/// Insert a row after the table's last row; every other line stays byte for byte.
fn add_decision(ctx: &Ctx, a: &DecideArgs) -> Result<String> {
    if a.text.trim().is_empty() {
        bail!("a decision needs text");
    }
    if a.status != "proposed" && a.status != "confirmed" {
        bail!("status must be proposed or confirmed, not {:?}", a.status);
    }
    let path = ctx.crew.join("decisions.md");
    store::with_lock(&ctx.locks_dir().join("decisions.lock"), || {
        let text = read_decisions(&path)?;
        let lines: Vec<&str> = text.split_inclusive('\n').collect();
        let Some(last) = lines.iter().rposition(|l| l.trim_start().starts_with('|')) else {
            bail!("no table in {}", path.display());
        };
        let n = lines
            .iter()
            .filter_map(|l| first_cell(l))
            .filter_map(|c| c.strip_prefix('D')?.parse::<u32>().ok())
            .max()
            .unwrap_or(0)
            + 1;
        let id = format!("D{n}");
        let row = format!(
            "| {id} | {} | {} | {} | {} | {} |\n",
            today(),
            cell(&a.text),
            cell(&a.by),
            a.status,
            cell(&a.links)
        );
        let mut out = String::with_capacity(text.len() + row.len() + 1);
        for (i, l) in lines.iter().enumerate() {
            out.push_str(l);
            if i == last {
                if !l.ends_with('\n') {
                    out.push('\n');
                }
                out.push_str(&row);
            }
        }
        store::write_atomic(&path, out.as_bytes())?;
        Ok(id)
    })
}

/// Set the status cell of one row to `confirmed`; refuse an id that is not in the table.
pub fn confirm(ctx: &Ctx, id: &str) -> Result<()> {
    let path = ctx.crew.join("decisions.md");
    let want = id.trim();
    store::with_lock(&ctx.locks_dir().join("decisions.lock"), || {
        let text = read_decisions(&path)?;
        let mut out = String::with_capacity(text.len());
        let mut found = false;
        for l in text.split_inclusive('\n') {
            if !found && first_cell(l).is_some_and(|c| c.eq_ignore_ascii_case(want)) {
                // | # | Date | Decision | Asked by | Status | Links |: the status sits between the 5th and 6th pipe.
                let p = pipes(l);
                if p.len() < 6 {
                    bail!("{want}'s row in {} has no status cell", path.display());
                }
                out.push_str(&l[..=p[4]]);
                out.push_str(" confirmed ");
                out.push_str(&l[p[5]..]);
                found = true;
            } else {
                out.push_str(l);
            }
        }
        if !found {
            bail!("no decision {want} in {}", path.display());
        }
        store::write_atomic(&path, out.as_bytes())
    })?;
    println!("{want} confirmed");
    Ok(())
}

fn read_decisions(path: &Path) -> Result<String> {
    fs::read_to_string(path).with_context(|| format!("reading {}: run `crewhall init`", path.display()))
}

/// Byte offsets of the unescaped `|` in a table line.
fn pipes(line: &str) -> Vec<usize> {
    let b = line.as_bytes();
    (0..b.len())
        .filter(|&i| b[i] == b'|' && (i == 0 || b[i - 1] != b'\\'))
        .collect()
}

fn first_cell(line: &str) -> Option<&str> {
    if !line.trim_start().starts_with('|') {
        return None;
    }
    let p = pipes(line);
    (p.len() >= 2).then(|| line[p[0] + 1..p[1]].trim())
}

/// One line, with `|` escaped so it stays one cell.
fn cell(s: &str) -> String {
    one_line(s).replace('|', "\\|")
}

// ---------- lessons ----------

pub fn lesson(ctx: &Ctx, text: &str, universal: bool) -> Result<()> {
    let path = add_lesson(ctx, text, universal)?;
    println!("lesson added to {}", path.display());
    Ok(())
}

fn add_lesson(ctx: &Ctx, text: &str, universal: bool) -> Result<PathBuf> {
    if text.trim().is_empty() {
        bail!("a lesson needs text");
    }
    // The universal file is shared by every project, so its lock sits beside it, not in one project's locks.
    let (path, lock) = if universal {
        (
            ctx.config_home.join("lessons.md"),
            ctx.config_home.join(".lessons.lock"),
        )
    } else {
        (ctx.crew.join("lessons.md"), ctx.locks_dir().join("lessons.lock"))
    };
    store::with_lock(&lock, || {
        let mut s = if path.exists() {
            fs::read_to_string(&path)?
        } else {
            String::new()
        };
        if !s.is_empty() && !s.ends_with('\n') {
            s.push('\n');
        }
        s.push_str(&format!("- {}: {}\n", today(), one_line(text)));
        store::write_atomic(&path, s.as_bytes())
    })?;
    Ok(path)
}

// ---------- now.md ----------

/// Rewrite only the generated block of `crew/now.md`; the rest is the conductor's.
pub fn now(ctx: &Ctx) -> Result<()> {
    let block = generated_block(&report::build(ctx)?);
    let path = ctx.crew.join("now.md");
    store::with_lock(&ctx.locks_dir().join("now.lock"), || {
        let text = if path.exists() {
            fs::read_to_string(&path)?
        } else {
            String::new()
        };
        store::write_atomic(&path, replace_generated(&text, &block)?.as_bytes())
    })?;
    println!("{} updated", path.display());
    Ok(())
}

fn generated_block(r: &Report) -> String {
    let mut out = String::from("Open tasks:\n");
    let open: Vec<_> = r.tasks.iter().filter(|t| t.state != "merged").collect();
    if open.is_empty() {
        out.push_str("- none\n");
    }
    for t in open {
        out.push_str(&format!("- {} {} ({}, {})\n", t.id, t.title, t.worker, t.state));
    }
    out.push_str("\nWaiting for the owner:\n");
    if r.waiting.is_empty() {
        out.push_str("- nothing\n");
    }
    for w in &r.waiting {
        out.push_str(&format!("- [{}] {}: {}\n", w.kind, w.from, w.text));
    }
    out
}

/// Replace the text between the markers, or append the pair at the end when the file has none.
fn replace_generated(text: &str, block: &str) -> Result<String> {
    let Some(start) = text.find(GENERATED) else {
        let mut out = text.to_string();
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&format!("{GENERATED}\n{block}{GENERATED_END}\n"));
        return Ok(out);
    };
    let inner = start + GENERATED.len();
    let Some(end) = text[inner..].find(GENERATED_END) else {
        bail!("now.md has {GENERATED} without {GENERATED_END}: add the closing marker");
    };
    Ok(format!("{}\n{block}{}", &text[..inner], &text[inner + end..]))
}

// ---------- main check and the freeze ----------

/// Red freezes merges and alerts the owner once; a red check while already frozen keeps the first record.
pub fn main_check(ctx: &Ctx) -> Result<()> {
    let r = gate::check_main(ctx)?;
    let sha = short(&r.base, 9);
    if r.green {
        println!("main is green at {sha}");
        return Ok(());
    }
    let step = red_step(&r);
    if let Some(f) = report::load_frozen(ctx)? {
        bail!("main is red at {sha}: {step}; merges stay frozen since {}", f.since);
    }
    let frozen = Frozen {
        since: crate::ctx::now(),
        reason: step.clone(),
        sha: r.base.clone(),
    };
    store::write_json(&ctx.run_dir().join("frozen.json"), &frozen)?;
    let text = format!("main is red at {sha}: {step}; merges are frozen");
    core::post(
        ctx,
        Message {
            id: String::new(),
            from: "crewhall".into(),
            to: "owner".into(),
            kind: MessageKind::Alert,
            task: None,
            body: text.clone(),
            handover: None,
            created: String::new(),
            read_by: vec![],
        },
    )?;
    bail!("{text}")
}

pub fn unfreeze(ctx: &Ctx) -> Result<()> {
    let (f, kept) = lift_freeze(ctx)?;
    println!(
        "merges unfrozen; main was red at {} since {} ({}); kept at {}",
        short(&f.sha, 9),
        f.since,
        f.reason,
        kept.display()
    );
    Ok(())
}

/// Only after a green main check at main's current sha; the record moves to `frozen-history/`, never deleted.
fn lift_freeze(ctx: &Ctx) -> Result<(Frozen, PathBuf)> {
    let Some(f) = report::load_frozen(ctx)? else {
        bail!("merges are not frozen");
    };
    let main = git::main_branch(&ctx.root)?;
    let head = git::sha(&ctx.root, &format!("refs/heads/{main}"))?;
    match store::read_json::<Option<GateResult>>(&ctx.gates_dir().join("main-latest.json"))? {
        Some(g) if g.green && g.base == head => {}
        Some(g) if g.green => bail!(
            "{main} moved since the last green main check at {}: run `crewhall main-check` again",
            short(&g.base, 9)
        ),
        _ => bail!("{main} is not green yet: fix it and run `crewhall main-check`"),
    }
    let history = ctx.run_dir().join("frozen-history");
    let kept = history.join(format!("{}.json", f.since));
    if kept.exists() {
        bail!("{} already exists", kept.display());
    }
    fs::create_dir_all(&history).with_context(|| format!("creating {}", history.display()))?;
    fs::rename(ctx.run_dir().join("frozen.json"), &kept)
        .with_context(|| format!("moving frozen.json to {}", kept.display()))?;
    Ok((f, kept))
}

// ---------- small helpers ----------

/// The conflict, else the first failed step's name.
fn red_step(g: &GateResult) -> String {
    if let Some(e) = &g.error {
        return e.clone();
    }
    g.steps
        .iter()
        .find(|s| !s.passed)
        .map(|s| s.name.clone())
        .unwrap_or_else(|| "not green".into())
}

fn short(sha: &str, n: usize) -> &str {
    &sha[..sha.len().min(n)]
}

fn first_line(s: &str) -> &str {
    s.lines().next().unwrap_or("")
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn today() -> String {
    Local::now().format("%Y-%m-%d").to_string()
}

fn local_date(rfc3339: &str) -> Option<NaiveDate> {
    DateTime::parse_from_rfc3339(rfc3339)
        .ok()
        .map(|d| d.with_timezone(&Local).date_naive())
}

fn minutes_since(rfc3339: &str, now: DateTime<Utc>) -> Option<i64> {
    DateTime::parse_from_rfc3339(rfc3339)
        .ok()
        .map(|d| (now - d.with_timezone(&Utc)).num_minutes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::testing::{Env, add_worker, env};
    use crate::core::{self, messages_for, update_tasks};
    use crate::ctx::now as stamp;
    use crate::model::{Message, MessageKind, RunState, Task, TaskState, WorkerState};
    use crate::store;
    use std::fs;

    fn task(e: &Env, id: &str, worker: &str, state: TaskState, worktree: &str) {
        update_tasks(&e.ctx, |t| {
            t.tasks.push(Task {
                id: id.into(),
                title: format!("title {id}"),
                worker: worker.into(),
                branch: format!("feat/{}", id.to_lowercase()),
                worktree: worktree.into(),
                brief: format!("crew/briefs/{id}.md"),
                state,
                sha: Some("0123456789abcdef".into()),
                created: stamp(),
                updated: stamp(),
            });
            Ok(())
        })
        .unwrap();
    }

    fn post(e: &Env, from: &str, to: &str, kind: MessageKind, task: Option<&str>, body: &str) -> String {
        core::post(
            &e.ctx,
            Message {
                id: String::new(),
                from: from.into(),
                to: to.into(),
                kind,
                task: task.map(String::from),
                body: body.into(),
                handover: None,
                created: String::new(),
                read_by: vec![],
            },
        )
        .unwrap()
    }

    fn idle_since(e: &Env, worker: &str, minutes: i64) {
        let since = (chrono::Utc::now() - chrono::Duration::minutes(minutes))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let s = WorkerState {
            worker: worker.into(),
            state: RunState::Idle,
            since,
            event: "Stop".into(),
            session_id: None,
        };
        store::write_json(&e.ctx.state_dir().join(format!("{worker}.json")), &s).unwrap();
    }

    #[test]
    fn tick_names_a_green_gate_to_merge_a_limit_and_an_idle_sent_back_task() {
        let e = env();
        add_worker(&e.ctx, "Ava");
        add_worker(&e.ctx, "Ben");
        task(&e, "R1", "ava", TaskState::Accepted, "/nowhere/r1");
        task(&e, "R2", "ben", TaskState::SentBack, "/nowhere/r2");
        idle_since(&e, "ben", 30);
        core::write_state(&e.ctx, "ava", RunState::Limit, "Stop", None).unwrap();
        let g = crate::model::GateResult {
            id: "g1".into(),
            started: stamp(),
            finished: stamp(),
            base: "b".into(),
            tips: vec![crate::model::BranchTip {
                task: "R1".into(),
                branch: "feat/r1".into(),
                sha: "s".into(),
            }],
            merged: Some("m".into()),
            steps: vec![],
            green: true,
            error: None,
        };
        store::write_json(&e.ctx.gates_dir().join("latest.json"), &g).unwrap();
        let kinds: Vec<String> = tick_items(&e.ctx).unwrap().into_iter().map(|i| i.kind).collect();
        assert!(kinds.contains(&"merge".to_string()), "{kinds:?}");
        assert!(kinds.contains(&"limit".to_string()), "{kinds:?}");
        assert!(kinds.contains(&"idle".to_string()), "{kinds:?}");
    }

    /// Ava handed R1 over; Ben has been idle for 25 minutes on R2; Ava asked the owner for something only they may do.
    fn busy_crew(e: &Env) -> (String, String) {
        add_worker(&e.ctx, "Ava");
        add_worker(&e.ctx, "Ben");
        task(e, "R1", "ava", TaskState::HandedOver, "/nowhere/r1");
        task(e, "R2", "ben", TaskState::Running, "/nowhere/r2");
        let h = post(
            e,
            "ava",
            "conductor",
            MessageKind::Handover,
            Some("R1"),
            "R1 verified at 0123",
        );
        idle_since(e, "ben", 25);
        let o = post(
            e,
            "ava",
            "owner",
            MessageKind::OwnerOnly,
            Some("R1"),
            "push to main\nwhy",
        );
        (h, o)
    }

    #[test]
    fn tick_lists_owner_only_first_then_the_handover_then_the_idle_worker() {
        let e = env();
        let (h, o) = busy_crew(&e);
        let items = tick_items(&e.ctx).unwrap();
        let kinds: Vec<_> = items.iter().map(|i| i.kind.as_str()).collect();
        assert_eq!(kinds, vec!["owner_only", "handover", "idle"]);
        assert_eq!(items[0].command, format!("crewhall inbox read {o} --as owner"));
        assert_eq!(items[1].command, format!("crewhall inbox read {h} --as conductor"));
        assert_eq!(items[2].worker.as_deref(), Some("ben"));
        assert!(
            items[2].command.starts_with("crewhall say ben "),
            "{}",
            items[2].command
        );

        let text = render_tick(&items, false).unwrap();
        assert_eq!(text.lines().count(), 3);
        let json: serde_json::Value = serde_json::from_str(&render_tick(&items, true).unwrap()).unwrap();
        let arr = json.as_array().unwrap();
        assert_eq!(arr.len(), 3);
        let mut keys: Vec<_> = arr[0].as_object().unwrap().keys().cloned().collect();
        keys.sort();
        assert_eq!(keys, vec!["command", "kind", "task", "text", "worker"]);
    }

    #[test]
    fn tick_keeps_handovers_in_auto_mode() {
        let e = env();
        busy_crew(&e);
        fs::write(e.ctx.crew.join("settings.toml"), "mode = \"auto\"\n").unwrap();
        let kinds: Vec<_> = tick_items(&e.ctx).unwrap().into_iter().map(|i| i.kind).collect();
        assert_eq!(kinds, vec!["owner_only", "handover", "idle"]);
    }

    #[test]
    fn a_worker_idle_for_a_short_while_is_not_nudged() {
        let e = env();
        add_worker(&e.ctx, "Ben");
        task(&e, "R2", "ben", TaskState::Running, "/nowhere/r2");
        idle_since(&e, "ben", 5);
        assert!(tick_items(&e.ctx).unwrap().is_empty());
    }

    #[test]
    fn an_empty_crew_is_all_quiet() {
        let e = env();
        let items = tick_items(&e.ctx).unwrap();
        assert_eq!(render_tick(&items, false).unwrap(), "all quiet\n");
        assert_eq!(render_tick(&items, true).unwrap().trim(), "[]");
    }

    #[test]
    fn summary_shows_a_task_merged_today_and_an_open_one() {
        let e = env();
        add_worker(&e.ctx, "Ava");
        task(&e, "R1", "ava", TaskState::Merged, "/nowhere/r1");
        task(&e, "R2", "ava", TaskState::Running, "/nowhere/r2");
        let text = summary_text(&e.ctx, false).unwrap();
        assert!(text.contains("R1 title R1 0123456"), "{text}");
        assert!(text.contains("running: R2 title R2"), "{text}");
        let json: serde_json::Value = serde_json::from_str(&summary_text(&e.ctx, true).unwrap()).unwrap();
        assert_eq!(json["merged_today"][0]["task"], "R1");
        assert_eq!(json["open"]["running"][0]["id"], "R2");
    }

    #[test]
    fn recover_names_a_missing_worktree_and_the_launch_command() {
        let e = env();
        add_worker(&e.ctx, "Ava");
        task(&e, "R1", "ava", TaskState::Running, "/nowhere/r1");
        let before = files(&e.ctx.crew);
        let text = recover_text(&e.ctx).unwrap();
        assert!(text.contains("worktree missing"), "{text}");
        assert!(text.contains("crewhall launch ava --task R1"), "{text}");
        assert_eq!(files(&e.ctx.crew), before, "recover wrote something");
    }

    #[test]
    fn recover_reports_a_scratch_folder_and_a_held_gate_lock() {
        let e = env();
        let left = e.ctx.run_dir().join("scratch").join("20261129T100000");
        fs::create_dir_all(&left).unwrap();
        let text = recover_text(&e.ctx).unwrap();
        assert!(text.contains("no open task"), "{text}");
        assert!(
            text.contains(&format!("git worktree remove --force {}", left.display())),
            "{text}"
        );

        fs::create_dir_all(e.ctx.locks_dir()).unwrap();
        let held = fs::File::create(e.ctx.locks_dir().join("gate.lock")).unwrap();
        held.lock().unwrap();
        let text = recover_text(&e.ctx).unwrap();
        assert!(text.contains("a gate is running"), "{text}");
        assert!(!text.contains("scratch folder left behind"), "{text}");
        held.unlock().unwrap();
    }

    #[test]
    fn an_alert_for_the_conductor_is_read_as_the_conductor() {
        let e = env();
        let id = post(&e, "crewhall", "conductor", MessageKind::Alert, None, "disk is full");
        let items = tick_items(&e.ctx).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].command, format!("crewhall inbox read {id} --as conductor"));
    }

    /// Every path under `dir`, sorted.
    fn files(dir: &std::path::Path) -> Vec<PathBuf> {
        let mut out = vec![];
        for entry in fs::read_dir(dir).unwrap() {
            let p = entry.unwrap().path();
            if p.is_dir() {
                out.extend(files(&p));
            }
            out.push(p);
        }
        out.sort();
        out
    }

    fn decision(text: &str) -> DecideArgs {
        DecideArgs {
            text: text.into(),
            by: "owner".into(),
            status: "proposed".into(),
            links: String::new(),
        }
    }

    #[test]
    fn decide_appends_d1_then_d2_and_confirm_changes_only_that_row() {
        let e = env();
        let path = e.ctx.crew.join("decisions.md");
        let head = include_str!("../templates/decisions.md");
        let tail = "\nNotes below the table stay.\n";
        fs::write(&path, format!("{head}{tail}")).unwrap();

        assert_eq!(
            add_decision(&e.ctx, &decision("Use Rust | for the core")).unwrap(),
            "D1"
        );
        assert_eq!(add_decision(&e.ctx, &decision("MIT licence")).unwrap(), "D2");
        let before = fs::read_to_string(&path).unwrap();
        assert!(before.starts_with(head), "{before}");
        assert!(before.ends_with(tail), "{before}");
        let rows: Vec<_> = before.lines().filter(|l| l.starts_with("| D")).collect();
        assert_eq!(rows.len(), 2);
        assert!(rows[0].contains("Use Rust \\| for the core") && rows[0].contains("| proposed |"));
        assert!(rows[1].starts_with("| D2 |"));

        confirm(&e.ctx, "D1").unwrap();
        let after = fs::read_to_string(&path).unwrap();
        let changed: Vec<_> = before.lines().zip(after.lines()).filter(|(a, b)| a != b).collect();
        assert_eq!(changed.len(), 1);
        assert!(changed[0].1.starts_with("| D1 |") && changed[0].1.contains("| confirmed |"));
        assert_eq!(before.lines().count(), after.lines().count());

        assert!(confirm(&e.ctx, "D9").is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), after);
    }

    #[test]
    fn r16_10_the_universal_lessons_lock_lives_in_the_config_home() {
        let e = env();
        add_lesson(&e.ctx, "one question per message", true).unwrap();
        assert!(e.ctx.config_home.join(".lessons.lock").is_file());
        assert!(!e.ctx.locks_dir().join("lessons.lock").exists());
        add_lesson(&e.ctx, "check the gate first", false).unwrap();
        assert!(e.ctx.locks_dir().join("lessons.lock").is_file());
    }

    #[test]
    fn a_lesson_goes_to_the_project_or_the_config_home() {
        let e = env();
        fs::write(e.ctx.crew.join("lessons.md"), "# Lessons\n").unwrap();
        let p = add_lesson(&e.ctx, "check the gate first", false).unwrap();
        assert_eq!(p, e.ctx.crew.join("lessons.md"));
        let text = fs::read_to_string(&p).unwrap();
        assert!(text.starts_with("# Lessons\n- "), "{text}");
        assert!(text.ends_with(": check the gate first\n"), "{text}");

        let u = add_lesson(&e.ctx, "one question per message", true).unwrap();
        assert_eq!(u, e.ctx.config_home.join("lessons.md"));
        assert!(
            fs::read_to_string(&u)
                .unwrap()
                .ends_with(": one question per message\n")
        );
    }

    #[test]
    fn now_replaces_only_the_generated_block() {
        let e = env();
        add_worker(&e.ctx, "Ava");
        task(&e, "R2", "ava", TaskState::Running, "/nowhere/r2");
        let path = e.ctx.crew.join("now.md");
        let above = "# Now\n\n## Goal\nShip it.\n\n";
        let below = "\n## Next\nMy own notes.\n";
        fs::write(
            &path,
            format!("{above}<!-- crewhall:generated -->\nold\n<!-- /crewhall:generated -->{below}"),
        )
        .unwrap();
        now(&e.ctx).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.starts_with(above) && text.ends_with(below), "{text}");
        assert!(!text.contains("old\n"), "{text}");
        assert!(
            text.contains("R2") && text.contains("ava") && text.contains("running"),
            "{text}"
        );

        fs::write(&path, "# Now\nmine\n").unwrap();
        now(&e.ctx).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("# Now\nmine\n"), "{text}");
        assert!(text.trim_end().ends_with("<!-- /crewhall:generated -->"), "{text}");
    }

    #[test]
    fn a_red_main_freezes_and_unfreeze_waits_for_a_green_check() {
        let e = env();
        fs::write(e.ctx.gate_file(), "[[step]]\nname = \"check\"\nrun = \"false\"\n").unwrap();
        assert!(main_check(&e.ctx).is_err());
        let frozen: Frozen = store::read_json::<Option<Frozen>>(&e.ctx.run_dir().join("frozen.json"))
            .unwrap()
            .unwrap();
        assert_eq!(frozen.reason, "check");
        let main = crate::git::sha(&e.ctx.root, "main").unwrap();
        assert_eq!(frozen.sha, main);
        let alerts = messages_for(&e.ctx, "owner", true).unwrap();
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].kind, MessageKind::Alert);
        assert!(alerts[0].body.contains("merges are frozen"), "{}", alerts[0].body);

        assert!(lift_freeze(&e.ctx).is_err());
        assert!(e.ctx.run_dir().join("frozen.json").exists());

        fs::write(e.ctx.gate_file(), "[[step]]\nname = \"check\"\nrun = \"true\"\n").unwrap();
        main_check(&e.ctx).unwrap();
        assert!(
            e.ctx.run_dir().join("frozen.json").exists(),
            "a green check must not unfreeze by itself"
        );
        let (f, kept) = lift_freeze(&e.ctx).unwrap();
        assert_eq!(f, frozen);
        assert!(!e.ctx.run_dir().join("frozen.json").exists());
        assert_eq!(
            kept,
            e.ctx.run_dir().join("frozen-history").join(format!("{}.json", f.since))
        );
        assert_eq!(store::read_json::<Option<Frozen>>(&kept).unwrap(), Some(frozen));
    }
}
