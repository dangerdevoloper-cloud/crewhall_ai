//! Usage and the budget, the heavy-job lock, the disk guard and the context-refresh check (D14.3, D14.4). Owner: Hank.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::claims::CONDUCTOR;
use crate::ctx::{Ctx, now};
use crate::model::{Usage, WorkerUsage};
use crate::{report, store};

/// The local date as the usage files name it.
pub fn day(at: chrono::DateTime<chrono::Local>) -> String {
    at.format("%Y-%m-%d").to_string()
}

fn today() -> String {
    day(chrono::Local::now())
}

fn usage_dir(ctx: &Ctx) -> PathBuf {
    ctx.run_dir().join("usage")
}

fn load_usage(ctx: &Ctx, date: &str) -> Result<Usage> {
    store::read_json(&usage_dir(ctx).join(format!("{date}.json")))
}

/// How far a transcript has been counted.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct Offset {
    bytes: u64,
    /// One message is written on several lines with the same usage; it is counted once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_message: Option<String>,
}

/// The parts of a transcript line that are read; anything else is ignored.
#[derive(Deserialize)]
struct Entry {
    #[serde(default, rename = "type")]
    kind: String,
    #[serde(default)]
    message: Option<EntryMessage>,
}

#[derive(Deserialize)]
struct EntryMessage {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    model: String,
    #[serde(default)]
    usage: Option<EntryUsage>,
}

#[derive(Deserialize)]
struct EntryUsage {
    #[serde(default)]
    input_tokens: u64,
    #[serde(default)]
    output_tokens: u64,
    #[serde(default)]
    cache_read_input_tokens: u64,
    #[serde(default)]
    cache_creation_input_tokens: u64,
}

/// Add the usage a worker's transcript gained since the last call to today's file, and return the worker's day.
pub fn record_usage(ctx: &Ctx, worker: &str, transcript: &Path) -> Result<WorkerUsage> {
    record_usage_on(ctx, worker, transcript, &today())
}

pub fn record_usage_on(ctx: &Ctx, worker: &str, transcript: &Path, date: &str) -> Result<WorkerUsage> {
    // The crew list may declare the large window (`--model 'opus[1m]'`); transcripts rarely name it.
    let declared_1m = crate::core::load_crew(ctx)
        .ok()
        .and_then(|c| crate::core::find_worker(&c, worker).and_then(|w| w.model.clone()))
        .is_some_and(|m| m.contains("[1m]"));
    store::with_lock(&ctx.locks_dir().join("usage.lock"), || {
        let offsets_file = usage_dir(ctx).join("offsets.json");
        let mut offsets: BTreeMap<String, Offset> = store::read_json(&offsets_file)?;
        let key = transcript.to_string_lossy().into_owned();
        let mut at = offsets.get(&key).cloned().unwrap_or_default();

        let mut f = File::open(transcript).with_context(|| format!("opening {}", transcript.display()))?;
        f.seek(SeekFrom::Start(at.bytes))?;
        let mut buf = vec![];
        f.read_to_end(&mut buf)?;
        // A last line without its newline is still being written: leave it for the next call.
        let complete = buf.iter().rposition(|&b| b == b'\n').map_or(0, |p| p + 1);

        let mut usage = load_usage(ctx, date)?;
        let w = usage.workers.entry(worker.to_string()).or_default();
        for line in buf[..complete].split(|&b| b == b'\n') {
            let Ok(Entry { kind, message: Some(m) }) = serde_json::from_slice::<Entry>(line) else {
                continue;
            };
            let Some(u) = m.usage.filter(|_| kind == "assistant") else {
                continue;
            };
            if m.id.is_some() {
                if m.id == at.last_message {
                    continue;
                }
                at.last_message = m.id;
            }
            w.input_tokens += u.input_tokens;
            w.output_tokens += u.output_tokens;
            w.cache_read_tokens += u.cache_read_input_tokens;
            w.cache_write_tokens += u.cache_creation_input_tokens;
            let context = u.input_tokens + u.cache_read_input_tokens + u.cache_creation_input_tokens;
            // A synthetic entry (all zeros) says nothing about the context.
            if context > 0 {
                w.context_tokens = context;
                // The transcript's model name rarely carries `[1m]`; a context past 200k proves the large window.
                w.context_window = if declared_1m || m.model.contains("[1m]") || context > 200_000 {
                    1_000_000
                } else {
                    200_000
                };
            }
        }
        let mine = w.clone();
        at.bytes += complete as u64;
        offsets.insert(key, at);
        store::write_json(&usage_dir(ctx).join(format!("{date}.json")), &usage)?;
        store::write_json(&offsets_file, &offsets)?;
        Ok(mine)
    })
}

/// Why a worker must pause: today's crew total or its own use reached the budget in crew/settings.toml.
pub fn budget_reason(ctx: &Ctx, worker: &str) -> Result<Option<String>> {
    budget_reason_on(ctx, worker, &today())
}

pub fn budget_reason_on(ctx: &Ctx, worker: &str, date: &str) -> Result<Option<String>> {
    let s = report::load_settings(ctx)?;
    let usage = load_usage(ctx, date)?;
    let total: u64 = usage.workers.values().map(WorkerUsage::billable).sum();
    if let Some(b) = s.daily_token_budget
        && total >= b
    {
        return Ok(Some(format!(
            "Token budget reached for the crew: {total} of {b} tokens used today. Work is paused until tomorrow \
             or until the owner raises daily_token_budget in crew/settings.toml."
        )));
    }
    let mine = usage.workers.get(worker).map_or(0, WorkerUsage::billable);
    if let Some(b) = s.worker_token_budget
        && mine >= b
    {
        return Ok(Some(format!(
            "Token budget reached for {worker}: {mine} of {b} tokens used today. Work is paused until tomorrow \
             or until the owner raises worker_token_budget in crew/settings.toml."
        )));
    }
    Ok(None)
}

/// How full the worker's context was at its last turn today, in percent.
pub fn context_pct(ctx: &Ctx, worker: &str) -> Result<Option<u8>> {
    context_pct_on(ctx, worker, &today())
}

pub fn context_pct_on(ctx: &Ctx, worker: &str, date: &str) -> Result<Option<u8>> {
    Ok(load_usage(ctx, date)?.workers.get(worker).and_then(pct))
}

fn pct(w: &WorkerUsage) -> Option<u8> {
    (w.context_window > 0).then(|| (w.context_tokens * 100 / w.context_window).min(100) as u8)
}

/// `crewhall budget`.
pub fn budget(ctx: &Ctx) -> Result<()> {
    print!("{}", budget_text(ctx, &today())?);
    Ok(())
}

fn budget_text(ctx: &Ctx, date: &str) -> Result<String> {
    let s = report::load_settings(ctx)?;
    let usage = load_usage(ctx, date)?;
    let mut out = format!("Token use on {date}\n");
    out += &format!(
        "{:<16} {:>12} {:>12} {:>8}\n",
        "worker", "billable", "cache reads", "context"
    );
    for (id, w) in &usage.workers {
        let context = pct(w).map_or_else(|| "-".to_string(), |p| format!("{p}%"));
        out += &format!(
            "{id:<16} {:>12} {:>12} {context:>8}\n",
            w.billable(),
            w.cache_read_tokens
        );
    }
    let total: u64 = usage.workers.values().map(WorkerUsage::billable).sum();
    let reads: u64 = usage.workers.values().map(|w| w.cache_read_tokens).sum();
    out += &format!("{:<16} {total:>12} {reads:>12}\n", "total");
    out += &match s.daily_token_budget {
        Some(b) => format!("crew budget: {total} of {b} ({}%)\n", total * 100 / b.max(1)),
        None => "crew budget: none\n".to_string(),
    };
    out += &match s.worker_token_budget {
        Some(b) => {
            let reached: Vec<&str> = usage
                .workers
                .iter()
                .filter(|(_, w)| w.billable() >= b)
                .map(|(id, _)| id.as_str())
                .collect();
            let reached = if reached.is_empty() {
                String::new()
            } else {
                format!("; reached: {}", reached.join(", "))
            };
            format!("worker budget: {b} each{reached}\n")
        }
        None => "worker budget: none\n".to_string(),
    };
    Ok(out)
}

/// `crewhall heavy -- <cmd>`: one heavy job at a time, and none on a nearly full disk. Returns the command's exit code.
pub fn heavy(ctx: &Ctx, command: &[String]) -> Result<i32> {
    let who = std::env::var("CREWHALL_WORKER")
        .ok()
        .filter(|w| !w.trim().is_empty())
        .unwrap_or_else(|| CONDUCTOR.to_string());
    run_heavy(ctx, command, free_kb(&ctx.root)?, &who, &std::env::current_dir()?)
}

fn free_kb(dir: &Path) -> Result<u64> {
    let out = Command::new("df")
        .arg("-Pk")
        .arg(dir)
        .output()
        .context("running df -Pk")?;
    if !out.status.success() {
        bail!(
            "df -Pk {} failed: {}",
            dir.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    parse_df(&String::from_utf8_lossy(&out.stdout)).context("cannot read the free space from df -Pk")
}

/// The "Available" column (KB) of `df -Pk` for one filesystem.
fn parse_df(text: &str) -> Option<u64> {
    text.lines().nth(1)?.split_whitespace().nth(3)?.parse().ok()
}

/// Refuse a command line the owner-only list (D3) names, whoever asks: `heavy` and `run` must not be a way around
/// the hook. `cwd` is where the command would run.
/// A deploy or restart passes when the owner granted one (`crewhall grant`) and nothing else on the line is
/// owner-only; the grant is used up here, since the hook leaves it for the binary.
pub(crate) fn refuse_owner_only(ctx: &Ctx, cmd: &str, cwd: &Path) -> Result<()> {
    let Some(k) = crate::guard::classify_command_in(cmd, cwd) else {
        return Ok(());
    };
    if let Some(g) = k.grant_kind()
        && crate::guard::classify_command_except(cmd, cwd, k).is_none()
        && crate::guard::use_grant(ctx, g, chrono::Local::now())?
    {
        return Ok(());
    }
    bail!("refused: {} is the owner's", k.describe())
}

/// Arguments that run as they are, as one shell line: each one quoted, so a stray quote in one cannot hide the
/// next from the classifier.
pub(crate) fn shell_line(args: &[String]) -> String {
    let quoted: Vec<String> = args.iter().map(|a| crate::launch::sh_quote(a)).collect();
    quoted.join(" ")
}

/// One argument is a shell line and runs through `sh -c` as given; several run as they are, quoting kept.
fn run_heavy(ctx: &Ctx, command: &[String], free_kb: u64, who: &str, cwd: &Path) -> Result<i32> {
    let script = command.join(" ");
    let judged = match command {
        [line] => line.clone(),
        _ => shell_line(command),
    };
    refuse_owner_only(ctx, &judged, cwd)?;
    let (program, args) = match command {
        [line] => ("sh", vec!["-c", line.as_str()]),
        [program, args @ ..] => (program.as_str(), args.iter().map(String::as_str).collect()),
        [] => bail!("no command to run"),
    };
    let s = report::load_settings(ctx)?;
    if free_kb < s.min_free_disk_gb * 1024 * 1024 {
        bail!(
            "only {:.1} GB free on the disk of {}, below min_free_disk_gb = {} in crew/settings.toml: free some \
             space before a heavy job",
            free_kb as f64 / (1024.0 * 1024.0),
            ctx.root.display(),
            s.min_free_disk_gb
        );
    }
    let lock = ctx.locks_dir().join("heavy.lock");
    let holder = ctx.locks_dir().join("heavy.holder");
    let job = || -> Result<i32> {
        store::write_atomic(&holder, format!("{who} since {}: {script}\n", now()).as_bytes())?;
        let status = Command::new(program).args(&args).status();
        let _ = fs::remove_file(&holder);
        Ok(status.with_context(|| format!("running {script}"))?.code().unwrap_or(1))
    };
    if let Some(code) = store::try_with_lock(&lock, job)? {
        return Ok(code);
    }
    let held = fs::read_to_string(&holder).unwrap_or_default();
    let held = if held.trim().is_empty() {
        "another job"
    } else {
        held.trim()
    };
    eprintln!("crewhall heavy: waiting for the heavy-job lock, held by {held}");
    store::with_lock(&lock, job)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::testing::env;
    use crate::model::{Usage, WorkerUsage};
    use crate::store;
    use std::fs::{self, OpenOptions};
    use std::io::Write;
    use std::path::Path;

    const DAY: &str = "2026-11-29";

    fn assistant(id: Option<&str>, model: &str, input: u64, output: u64, read: u64, write: u64) -> String {
        let mut m = serde_json::json!({
            "model": model,
            "usage": {
                "input_tokens": input,
                "output_tokens": output,
                "cache_read_input_tokens": read,
                "cache_creation_input_tokens": write,
            }
        });
        if let Some(id) = id {
            m["id"] = id.into();
        }
        serde_json::json!({"type": "assistant", "message": m}).to_string()
    }

    fn append(path: &Path, text: &str) {
        let mut f = OpenOptions::new().create(true).append(true).open(path).unwrap();
        f.write_all(text.as_bytes()).unwrap();
    }

    fn set_usage(ctx: &Ctx, date: &str, worker: &str, u: WorkerUsage) {
        let p = ctx.run_dir().join("usage").join(format!("{date}.json"));
        let mut all: Usage = store::read_json(&p).unwrap();
        all.workers.insert(worker.into(), u);
        store::write_json(&p, &all).unwrap();
    }

    #[test]
    fn usage_is_added_from_the_transcript_once() {
        let e = env();
        let t = e.ctx.root.join("t.jsonl");
        let user = serde_json::json!({"type": "user", "message": {"role": "user", "content": "hi"}}).to_string();
        append(
            &t,
            &format!(
                "{user}\n{}\n{}\n",
                assistant(None, "claude-opus-5-5", 10, 20, 100, 5),
                assistant(None, "claude-opus-5-5", 1, 2, 300, 7)
            ),
        );
        let u = record_usage_on(&e.ctx, "ava", &t, DAY).unwrap();
        assert_eq!(
            (
                u.input_tokens,
                u.output_tokens,
                u.cache_read_tokens,
                u.cache_write_tokens
            ),
            (11, 22, 400, 12)
        );
        assert_eq!((u.context_tokens, u.context_window), (308, 200_000));

        append(&t, &format!("{}\n", assistant(None, "claude-opus-5-5", 3, 4, 500, 0)));
        let u = record_usage_on(&e.ctx, "ava", &t, DAY).unwrap();
        assert_eq!((u.input_tokens, u.output_tokens, u.cache_read_tokens), (14, 26, 900));
        assert_eq!(u.context_tokens, 503);

        // A line still being written is not counted until it is complete.
        let line = assistant(None, "claude-opus-5-5[1m]", 1000, 0, 0, 0);
        let (head, tail) = line.split_at(line.len() / 2);
        append(&t, head);
        let u = record_usage_on(&e.ctx, "ava", &t, DAY).unwrap();
        assert_eq!(u.input_tokens, 14);
        append(&t, &format!("{tail}\n"));
        let u = record_usage_on(&e.ctx, "ava", &t, DAY).unwrap();
        assert_eq!(u.input_tokens, 1014);
        assert_eq!((u.context_tokens, u.context_window), (1000, 1_000_000));

        let saved: Usage = store::read_json(&e.ctx.run_dir().join("usage").join(format!("{DAY}.json"))).unwrap();
        assert_eq!(saved.workers["ava"], u);
    }

    #[test]
    fn one_message_written_on_several_lines_counts_once() {
        let e = env();
        let t = e.ctx.root.join("t.jsonl");
        let a = assistant(Some("msg_1"), "m", 10, 20, 0, 0);
        append(&t, &format!("{a}\n{a}\n"));
        assert_eq!(record_usage_on(&e.ctx, "ava", &t, DAY).unwrap().output_tokens, 20);
        // The same message continuing in the next read is still the same message.
        append(&t, &format!("{a}\n{}\n", assistant(Some("msg_2"), "m", 1, 2, 0, 0)));
        assert_eq!(record_usage_on(&e.ctx, "ava", &t, DAY).unwrap().output_tokens, 22);
    }

    #[test]
    fn a_synthetic_entry_keeps_the_context_and_a_large_context_means_a_large_window() {
        let e = env();
        let t = e.ctx.root.join("t.jsonl");
        append(
            &t,
            &format!("{}\n", assistant(None, "claude-opus-5-5", 2, 10, 250_000, 1000)),
        );
        let u = record_usage_on(&e.ctx, "ava", &t, DAY).unwrap();
        assert_eq!((u.context_tokens, u.context_window), (251_002, 1_000_000));
        append(&t, &format!("{}\n", assistant(None, "<synthetic>", 0, 0, 0, 0)));
        let u = record_usage_on(&e.ctx, "ava", &t, DAY).unwrap();
        assert_eq!((u.context_tokens, u.context_window), (251_002, 1_000_000));
        assert_eq!(context_pct_on(&e.ctx, "ava", DAY).unwrap(), Some(25));
        assert_eq!(context_pct_on(&e.ctx, "ben", DAY).unwrap(), None);
    }

    #[test]
    fn the_budget_is_reached_per_worker_and_for_the_crew() {
        let e = env();
        let billable = |n| WorkerUsage {
            input_tokens: n,
            cache_read_tokens: 10_000,
            ..Default::default()
        };
        set_usage(&e.ctx, DAY, "ava", billable(150));
        set_usage(&e.ctx, DAY, "ben", billable(40));
        assert_eq!(budget_reason_on(&e.ctx, "ava", DAY).unwrap(), None);

        fs::write(e.ctx.crew.join("settings.toml"), "worker_token_budget = 100\n").unwrap();
        let r = budget_reason_on(&e.ctx, "ava", DAY).unwrap().unwrap();
        assert!(r.contains("150") && r.contains("100"), "{r}");
        assert_eq!(budget_reason_on(&e.ctx, "ben", DAY).unwrap(), None);
        assert_eq!(budget_reason_on(&e.ctx, "ava", "2026-11-30").unwrap(), None);

        fs::write(e.ctx.crew.join("settings.toml"), "daily_token_budget = 190\n").unwrap();
        let r = budget_reason_on(&e.ctx, "ben", DAY).unwrap().unwrap();
        assert!(r.contains("190") && r.contains("crew"), "{r}");
    }

    #[test]
    fn the_budget_table_shows_each_worker_and_the_totals() {
        let e = env();
        set_usage(
            &e.ctx,
            DAY,
            "ava",
            WorkerUsage {
                input_tokens: 100,
                output_tokens: 50,
                cache_read_tokens: 9000,
                context_tokens: 50_000,
                context_window: 200_000,
                ..Default::default()
            },
        );
        fs::write(
            e.ctx.crew.join("settings.toml"),
            "daily_token_budget = 1000\nworker_token_budget = 100\n",
        )
        .unwrap();
        let text = budget_text(&e.ctx, DAY).unwrap();
        let ava = text.lines().find(|l| l.starts_with("ava")).unwrap();
        assert!(
            ava.contains("150") && ava.contains("9000") && ava.contains("25%"),
            "{text}"
        );
        assert!(text.contains("150 of 1000"), "{text}");
        assert!(text.contains("100 each") && text.contains("reached: ava"), "{text}");
    }

    #[test]
    fn df_output_gives_the_free_space() {
        let out = "Filesystem     1024-blocks      Used Available Capacity Mounted on\n\
                   /dev/sdc        1055762868 123456789 878654321      13% /\n";
        assert_eq!(parse_df(out), Some(878_654_321));
        assert_eq!(parse_df("garbage"), None);
    }

    #[test]
    fn heavy_refuses_below_the_disk_floor_and_runs_under_the_lock() {
        let e = env();
        let gb = 1024 * 1024;
        let cmd = |s: &str| vec![s.to_string()];
        let err = run_heavy(&e.ctx, &cmd("exit 0"), 4 * gb, "ava", &e.ctx.root)
            .unwrap_err()
            .to_string();
        assert!(err.contains("min_free_disk_gb"), "{err}");

        let holder = e.ctx.locks_dir().join("heavy.holder");
        let check = format!("grep -q ava '{}' && exit 3", holder.display());
        assert_eq!(run_heavy(&e.ctx, &cmd(&check), 6 * gb, "ava", &e.ctx.root).unwrap(), 3);
        assert!(!holder.exists());
        assert!(e.ctx.locks_dir().join("heavy.lock").exists());
        assert_eq!(
            run_heavy(&e.ctx, &parts(&["test", "1", "-eq", "1"]), 6 * gb, "ava", &e.ctx.root).unwrap(),
            0
        );
    }

    fn parts(words: &[&str]) -> Vec<String> {
        words.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn heavy_runs_a_deploy_once_on_the_owners_grant() {
        let e = env();
        let gb = 1024 * 1024;
        // A stand-in deploy: `npm publish` classifies as Deploy; `true` makes it harmless here.
        let deploy = parts(&["sh", "-c", "true || npm publish"]);
        let err = run_heavy(&e.ctx, &deploy, 6 * gb, "ava", &e.ctx.root)
            .unwrap_err()
            .to_string();
        assert!(err.contains("deploying or pushing to a server"), "{err}");
        crate::guard::grant(&e.ctx, "deploy", 10, chrono::Local::now()).unwrap();
        assert_eq!(run_heavy(&e.ctx, &deploy, 6 * gb, "ava", &e.ctx.root).unwrap(), 0);
        let again = run_heavy(&e.ctx, &deploy, 6 * gb, "ava", &e.ctx.root)
            .unwrap_err()
            .to_string();
        assert!(again.contains("refused"), "the grant is used up: {again}");
    }

    #[test]
    fn heavy_refuses_an_owner_only_command_from_any_caller_before_running_it() {
        let e = env();
        let gb = 1024 * 1024;
        let victim = e.ctx.root.join("victim");
        fs::create_dir_all(&victim).unwrap();
        let v = victim.display().to_string();
        for who in ["ava", CONDUCTOR] {
            // Stray quotes in the arguments must not hide the command from the classifier when joined.
            let hidden = parts(&["env", "X='", "sh", "-c", &format!("rm -rf '{v}'"), "'"]);
            for cmd in [vec![format!("rm -rf '{v}'")], parts(&["rm", "-rf", &v]), hidden] {
                let err = run_heavy(&e.ctx, &cmd, 6 * gb, who, &e.ctx.root)
                    .unwrap_err()
                    .to_string();
                assert!(err.contains("refused: deleting files or data is the owner's"), "{err}");
                assert!(victim.exists(), "{cmd:?} ran");
            }
        }
        assert!(!e.ctx.locks_dir().join("heavy.holder").exists());
    }

    #[test]
    fn heavy_keeps_the_quoting_of_several_arguments() {
        let e = env();
        let gb = 1024 * 1024;
        // Joined into one line these would run `sh -c exit` (0) and `test a b = a b` (2).
        assert_eq!(
            run_heavy(&e.ctx, &parts(&["sh", "-c", "exit 7"]), 6 * gb, "ava", &e.ctx.root).unwrap(),
            7
        );
        let same = parts(&["test", "a b", "=", "a b"]);
        assert_eq!(run_heavy(&e.ctx, &same, 6 * gb, "ava", &e.ctx.root).unwrap(), 0);
        // One argument is a shell line, run as given.
        assert_eq!(
            run_heavy(&e.ctx, &parts(&["test 'a b' = 'a b'"]), 6 * gb, "ava", &e.ctx.root).unwrap(),
            0
        );
    }
}
