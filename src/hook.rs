//! `crewhall hook <event>`: Claude Code hooks call this with the event JSON on stdin. Owners: Ava (R1), Hank (R12).

use anyhow::{Context, Result};
use chrono::{DateTime, Local, SecondsFormat, TimeDelta, Utc};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

use crate::claims::{self, CONDUCTOR};
use crate::cli::HookArgs;
use crate::ctx::Ctx;
use crate::guard::OwnerOnly;
use crate::model::{ConductorSession, GrantKind, Message, MessageKind, Mode, RunState, Task, TaskState};
use crate::{core, guard, guards, report, store};

/// What PreCompact prints: the summary keeps the project and drops the rest (D5).
const PRE_COMPACT: &str = "When summarising, keep: task ids and states, decisions and their ids, files changed, open \
                           questions and the next step. Drop talk that is not about this project; it is not in crew/ \
                           and need not be kept.\n";
/// What PermissionRequest prints in founder mode (phase 0, 1.6; D28).
const ALLOW: &str = r#"{"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"allow"}}}"#;
/// How much of the universal lessons a starting conductor reads.
const LESSON_CHARS: usize = 2000;

/// How much of crew/now.md a starting conductor reads.
const NOW_CHARS: usize = 4000;
/// How many unread messages a starting worker sees by their first line.
const UNREAD_LINES: usize = 10;
/// How much of a blocked command an owner-only item carries.
const COMMAND_CHARS: usize = 200;
/// What the first session in a repository without a crew reads (R17b).
const HINT: &str = "Crewhall is installed. Type /crewhall:start <what you want built> to run this project with a crew.";
/// Why the conductor may not stop in founder mode while work is open (D28).
const KEEP_GOING: &str = "Founder mode: work is open. Run crewhall wait and handle what it returns; decide as the owner \
                          would and log it; do not ask the owner.";

/// The fields Crewhall reads from a hook event; unknown fields are ignored.
#[derive(Debug, Default, Deserialize)]
pub struct HookInput {
    #[serde(default)]
    pub hook_event_name: String,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub tool_name: Option<String>,
    #[serde(default)]
    pub tool_input: serde_json::Value,
    #[serde(default)]
    pub transcript_path: Option<String>,
    #[serde(default)]
    pub notification_type: Option<String>,
    /// What the owner typed (UserPromptSubmit).
    #[serde(default)]
    pub prompt: Option<String>,
}

/// What the hook prints and the exit code it returns.
#[derive(Debug, Default, PartialEq)]
pub struct Outcome {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// Returns the process exit code (2 blocks a tool call in Claude Code). Never fails: a hook that errors
/// would break the session, so every problem becomes a warning on stderr and exit 0.
pub fn run(a: &HookArgs) -> Result<i32> {
    let mut text = String::new();
    if let Err(e) = std::io::stdin().read_to_string(&mut text) {
        eprintln!("crewhall hook: cannot read stdin: {e}");
        return Ok(0);
    }
    let mut input = match parse(&text) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("crewhall hook: ignoring malformed input: {e:#}");
            return Ok(0);
        }
    };
    if input.hook_event_name.is_empty() {
        input.hook_event_name = a.event.clone();
    }
    let ctx = resolve(&input);
    // Outside a crew only a session's start may print the hint; the config home is read here, at the entry point,
    // and only then, so other events in a repository without a crew cost no second git call.
    if ctx.is_none() && input.hook_event_name == "SessionStart" {
        let out = match event_dir(&input).map(|d| (Ctx::from_dir(&d), d)) {
            Some((Ok(found), dir)) => outside_crew(&input, &dir, &found.config_home),
            _ => Outcome::default(),
        };
        print!("{}", out.stdout);
        eprint!("{}", out.stderr);
        return Ok(out.code);
    }
    let raw = std::env::var("CREWHALL_WORKER")
        .ok()
        .filter(|w| !w.trim().is_empty())
        .unwrap_or_else(|| CONDUCTOR.to_string());
    let worker = match &ctx {
        Some(c) => claims::worker_id(c, &raw).unwrap_or(raw),
        None => raw,
    };
    let out = decide(&input, &worker, ctx.as_ref());
    print!("{}", out.stdout);
    eprint!("{}", out.stderr);
    Ok(out.code)
}

fn parse(text: &str) -> Result<HookInput> {
    Ok(serde_json::from_str(text)?)
}

/// The crew of the repository at the event's `cwd` (else the process cwd); `None` when it has no crew/.
fn resolve(input: &HookInput) -> Option<Ctx> {
    let ctx = Ctx::from_dir(&event_dir(input)?).ok()?;
    ctx.require_init().ok()?;
    Some(ctx)
}

/// The event's `cwd`, else the process cwd.
fn event_dir(input: &HookInput) -> Option<PathBuf> {
    match input.cwd.as_deref().filter(|d| !d.is_empty()) {
        Some(d) => Some(PathBuf::from(d)),
        None => std::env::current_dir().ok(),
    }
}

/// Outside a crew only a session's start says anything (R17b): in a git work tree with no crew/, the one-line
/// pointer to /crewhall:start, once per repository. Crewhall never sets a project up by itself.
fn outside_crew(input: &HookInput, dir: &Path, config_home: &Path) -> Outcome {
    let mut out = Outcome::default();
    if input.hook_event_name != "SessionStart" {
        return out;
    }
    let Ok(root) = crate::git::main_root(dir) else {
        return out;
    };
    if root.join("crew").exists() {
        return out;
    }
    match first_hint(&root, config_home) {
        Ok(true) => out.stdout = format!("{HINT}\n"),
        Ok(false) => {}
        // Silent rather than a hint repeated at every start while the list cannot be kept.
        Err(e) => warn(&mut out, format!("cannot keep the list of hinted repositories: {e:#}")),
    }
    out
}

/// True the first time `root` is seen: its path is appended, under a lock, to `<config home>/hinted.txt`, one
/// repository per line. Nothing is written inside the repository.
fn first_hint(root: &Path, config_home: &Path) -> Result<bool> {
    let list = config_home.join("hinted.txt");
    let line = root.to_string_lossy().into_owned();
    store::with_lock(&config_home.join("hinted.lock"), || {
        let seen = match std::fs::read_to_string(&list) {
            Ok(text) => text.lines().any(|l| l == line),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(e) => return Err(e).with_context(|| format!("reading {}", list.display())),
        };
        if seen {
            return Ok(false);
        }
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&list)
            .with_context(|| format!("opening {}", list.display()))?;
        writeln!(f, "{line}").with_context(|| format!("writing {}", list.display()))?;
        Ok(true)
    })
}

fn decide(input: &HookInput, worker: &str, ctx: Option<&Ctx>) -> Outcome {
    decide_at(input, worker, ctx, Local::now())
}

/// `decide` at a given time, so the once-only rules and the day of the usage file are testable.
fn decide_at(input: &HookInput, worker: &str, ctx: Option<&Ctx>, at: DateTime<Local>) -> Outcome {
    let Some(ctx) = ctx else {
        return Outcome::default();
    };
    let mut out = Outcome::default();
    if worker == CONDUCTOR {
        record_conductor(ctx, input, &mut out);
    }
    let state = match input.hook_event_name.as_str() {
        "PreToolUse" => {
            let mut tool = pre_tool_use(input, worker, ctx, at);
            tool.stderr.insert_str(0, &out.stderr);
            return tool;
        }
        "UserPromptSubmit" => {
            if over_budget(input, worker, ctx, at, &mut out) {
                return out;
            }
            if worker == CONDUCTOR {
                out.stdout = owner_back(ctx, input, &mut out);
            }
            RunState::Busy
        }
        "Stop" => {
            stop(input, worker, ctx, at, &mut out);
            if worker == CONDUCTOR && keep_going(ctx, &mut out) {
                out.stdout = format!("{}\n", serde_json::json!({"decision": "block", "reason": KEEP_GOING}));
                RunState::Busy
            } else {
                RunState::Idle
            }
        }
        "SessionStart" => {
            // The same memory on startup, resume and after compaction (D5).
            out.stdout = memory(ctx, worker, &mut out);
            RunState::Idle
        }
        // A missing type is R1's case (every notification meant a prompt); an idle reminder is not waiting.
        "Notification" if matches!(input.notification_type.as_deref(), None | Some("permission_prompt")) => {
            RunState::Waiting
        }
        "PermissionRequest" => {
            let mode = report::load_settings(ctx).map(|s| s.mode).unwrap_or_else(|e| {
                warn(&mut out, format!("cannot read the mode, asking: {e:#}"));
                Mode::Ask
            });
            // Owner-only requests never get here: PreToolUse blocked them (D2, D3).
            if mode == Mode::Founder {
                out.stdout = format!("{ALLOW}\n");
                return out;
            }
            RunState::Waiting
        }
        "PreCompact" => {
            out.stdout = PRE_COMPACT.to_string();
            return out;
        }
        "SessionEnd" => RunState::Stopped,
        _ => return Outcome::default(),
    };
    set_state(ctx, worker, state, input, &mut out);
    out
}

fn pre_tool_use(input: &HookInput, worker: &str, ctx: &Ctx, at: DateTime<Local>) -> Outcome {
    let mut out = Outcome::default();
    if over_budget(input, worker, ctx, at, &mut out) {
        return out;
    }
    let tool = input.tool_name.as_deref().unwrap_or("");
    let field = |k: &str| input.tool_input.get(k).and_then(|v| v.as_str());
    if grants_itself(tool, &field) {
        return block(
            out,
            "Crewhall: only the owner grants a one-time deploy or restart (`! crewhall grant deploy|restart` at the \
             prompt, a terminal or Telegram). Carry on without it."
                .into(),
        );
    }
    // A grant that covers this call is used up only once every other check below has passed.
    let mut covered = None;
    if let Some((kind, what)) = owner_only(input, ctx) {
        match coverable(input, ctx, kind, at, &mut out) {
            Some(g) => covered = Some((kind, g, what)),
            None => return owner_block(ctx, worker, &what, kind, at, out),
        }
    }
    if let Some(what) = writes_git_internals(tool, &field) {
        let kind = OwnerOnly::BranchOrHistory;
        tell_owner(ctx, worker, &what, kind, at, &mut out);
        return block(
            out,
            format!(
                "Crewhall: writing git's own config or hooks ({what}) can bypass the main-branch lock; owner-only (D3)."
            ),
        );
    }
    if worker != CONDUCTOR
        && tool == "Bash"
        && let Some(why) = field("command").and_then(conductor_command)
    {
        return block(
            out,
            format!("Crewhall: {why}. Hand over or message the conductor instead."),
        );
    }
    if worker != CONDUCTOR {
        let targets: Vec<String> = match tool {
            "Edit" | "Write" | "MultiEdit" => field("file_path")
                .filter(|p| inside(ctx, &lexical(&cwd(ctx, input).join(p))))
                .map(String::from)
                .into_iter()
                .collect(),
            "Bash" => field("command").map_or_else(Vec::new, |c| bash_targets(ctx, input, c)),
            _ => vec![],
        };
        for p in targets {
            match claims::ensure(ctx, &p, worker, None) {
                Ok(Ok(())) => {}
                Ok(Err(held)) => {
                    return block(
                        out,
                        format!(
                            "Crewhall: {} (D6). Ask the conductor before editing it.",
                            claims::held_by(&held)
                        ),
                    );
                }
                Err(e) => warn(&mut out, format!("cannot check the claim on {p}: {e:#}")),
            }
        }
    }
    // Through `crewhall heavy|run` the binary judges the command again and uses the grant up itself.
    if let Some((kind, g, what)) = covered
        && !wrapped_by_crewhall(&what)
        && !use_up(ctx, worker, g, &what, at, &mut out)
    {
        return owner_block(ctx, worker, &what, kind, at, out);
    }
    set_state(ctx, worker, RunState::Busy, input, &mut out);
    out
}

/// An owner-only call blocked and queued for the owner (D3), with how to grant it when it is a deploy or restart.
fn owner_block(ctx: &Ctx, worker: &str, what: &str, kind: OwnerOnly, at: DateTime<Local>, mut out: Outcome) -> Outcome {
    tell_owner(ctx, worker, what, kind, at, &mut out);
    let grant = kind
        .grant_kind()
        .map(|g| {
            format!(
                " The owner can allow one with `crewhall grant {}`.",
                guard::kind_name(g)
            )
        })
        .unwrap_or_default();
    block(
        out,
        format!(
            "Crewhall: {} is owner-only (D3). The owner has it as an item; carry on without it.{grant}",
            kind.describe()
        ),
    )
}

/// A write into a `.git` folder (its hooks or config) by a file tool or a shell redirection, `tee`, `cp`, ….
fn writes_git_internals<'a>(tool: &str, field: &impl Fn(&str) -> Option<&'a str>) -> Option<String> {
    let in_git = |p: &str| p.replace('\\', "/").split('/').any(|c| c == ".git");
    match tool {
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => field("file_path")
            .or_else(|| field("notebook_path"))
            .filter(|p| in_git(p))
            .map(String::from),
        "Bash" => guard::write_targets(field("command")?)
            .into_iter()
            .map(|w| w.path)
            .find(|p| in_git(p)),
        _ => None,
    }
}

/// An agent granting itself a deploy or restart (D28): `crewhall grant`, or a write to the grants file. Only the owner
/// grants, with `!` at the prompt, in a terminal or from Telegram, none of which runs this hook.
fn grants_itself<'a>(tool: &str, field: &impl Fn(&str) -> Option<&'a str>) -> bool {
    let grants_file = |p: &str| p.replace('\\', "/").ends_with(".run/grants.json");
    match tool {
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => field("file_path")
            .or_else(|| field("notebook_path"))
            .is_some_and(grants_file),
        "Bash" => field("command").is_some_and(|c| {
            let words = shell_words(c);
            c.contains("grants.json")
                || words.iter().enumerate().any(|(i, w)| {
                    is_crewhall(w) && words[i + 1..].iter().find(|a| !a.starts_with('-')) == Some(&"grant")
                })
        }),
        _ => false,
    }
}

/// The live grant that would let this owner-only call through (D28): a deploy or restart in a shell command whose
/// every other part is allowed. Nothing is used up here.
fn coverable(
    input: &HookInput,
    ctx: &Ctx,
    kind: OwnerOnly,
    at: DateTime<Local>,
    out: &mut Outcome,
) -> Option<GrantKind> {
    let g = kind.grant_kind()?;
    let command = input.tool_input.get("command").and_then(|v| v.as_str());
    let c = command.filter(|_| input.tool_name.as_deref() == Some("Bash"))?;
    if guard::classify_command_except(c, &cwd(ctx, input), kind).is_some() {
        return None;
    }
    match guard::active_grants(ctx, at) {
        Ok(live) => live.iter().any(|l| l.kind == g).then_some(g),
        Err(e) => {
            warn(out, format!("cannot read the grants: {e:#}"));
            None
        }
    }
}

/// Use the grant up and tell the owner; false when another call used it first.
fn use_up(ctx: &Ctx, worker: &str, g: GrantKind, what: &str, at: DateTime<Local>, out: &mut Outcome) -> bool {
    match guard::use_grant(ctx, g, at) {
        Ok(true) => {}
        Ok(false) => return false,
        Err(e) => {
            warn(out, format!("cannot use the grant: {e:#}"));
            return false;
        }
    }
    let task = open_task(ctx, worker, out).map(|t| t.id);
    let body = format!("{worker} used your one-time {} grant: {what}", guard::kind_name(g));
    send(ctx, message(worker, "owner", MessageKind::Note, task, body, at), out);
    true
}

/// A `crewhall heavy …` or `crewhall run …` call, which runs its command after its own owner-only check.
/// Only a line that is that one call and nothing else counts: any separator, pipe, background `&`, substitution or
/// newline (quoted or not) means something else may run beside it, so the hook judges and spends the grant itself.
fn wrapped_by_crewhall(cmd: &str) -> bool {
    if cmd.contains([';', '&', '|', '\n', '`', '>', '<']) || cmd.contains("$(") {
        return false;
    }
    let w = shell_words(cmd);
    matches!(w.first(), Some(x) if *x == "crewhall" || x.ends_with("/crewhall"))
        && matches!(w.get(1), Some(&"heavy" | &"run"))
}

/// A command line cut into words at blanks, separators and quotes; enough to find a crewhall call in it.
fn shell_words(cmd: &str) -> Vec<&str> {
    cmd.split(|c: char| c.is_whitespace() || matches!(c, ';' | '&' | '|' | '(' | ')' | '`' | '\'' | '"'))
        .filter(|w| !w.is_empty())
        .collect()
}

fn is_crewhall(word: &str) -> bool {
    word == "crewhall" || word.ends_with("/crewhall")
}

/// A worker's shell running one of the conductor's crewhall commands, or changing who it is (D2). The binary refuses
/// these too, but a worker could clear `CREWHALL_WORKER` first; the hook knows who it is regardless.
fn conductor_command(cmd: &str) -> Option<String> {
    const CONDUCTOR_ONLY: &[&str] = &[
        "assign",
        "accept",
        "send-back",
        "gate",
        "merge",
        "main-check",
        "unfreeze",
        "allow",
        "deny",
        "say",
        "launch",
        "stop",
        "decide",
        "confirm",
        "telegram",
        "notepad",
        "init",
        "wait",
    ];
    if cmd.contains("CREWHALL_WORKER") {
        return Some("a worker cannot change or clear CREWHALL_WORKER".into());
    }
    // Every write to the console's API carries this header; a worker would use it to accept, merge or answer.
    if cmd.to_ascii_lowercase().contains("x-crewhall") {
        return Some("the console's write API is the owner's and the conductor's".into());
    }
    let words = shell_words(cmd);
    for (i, w) in words.iter().enumerate() {
        if is_crewhall(w) {
            let sub = words[i + 1..].iter().find(|a| !a.starts_with('-'));
            match sub {
                Some(s) if CONDUCTOR_ONLY.contains(s) => return Some(format!("`crewhall {s}` is the conductor's")),
                Some(&"mode") if words.get(i + 2).is_some_and(|v| !v.starts_with('-')) => {
                    return Some("`crewhall mode` changes are the conductor's".into());
                }
                Some(&"crew")
                    if words
                        .get(i + 2)
                        .is_some_and(|v| matches!(*v, "add" | "rename" | "remove")) =>
                {
                    return Some("crew changes are the conductor's".into());
                }
                _ => {}
            }
        }
    }
    None
}

/// The owner-only kind of a tool call and what the owner's item says about it: the path, or the command cut to
/// `COMMAND_CHARS`. A command that touches credentials is named only by its program and the credential path or
/// verb, since the rest of it may hold the secret.
fn owner_only(input: &HookInput, ctx: &Ctx) -> Option<(OwnerOnly, String)> {
    let field = |k: &str| input.tool_input.get(k).and_then(|v| v.as_str());
    let keys: &[&str] = match input.tool_name.as_deref().unwrap_or("") {
        "Bash" => {
            let c = field("command")?;
            let dir = cwd(ctx, input);
            let kind = guard::classify_command_in(c, &dir)?;
            let what = match guard::credential_subject(c, &dir) {
                Some(s) => s,
                None if kind == OwnerOnly::Credentials => "a shell command".to_string(),
                None => c.chars().take(COMMAND_CHARS).collect(),
            };
            return Some((kind, what));
        }
        "Read" | "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => &["file_path", "notebook_path"],
        "Grep" => &["path", "glob"],
        "Glob" => &["path", "pattern"],
        _ => return None,
    };
    keys.iter()
        .filter_map(|k| field(k))
        .find_map(|p| guard::classify_path(p).map(|k| (k, p.to_string())))
}

/// A blocked owner-only request becomes an item for the owner (D3), once per identical request per 10 minutes.
fn tell_owner(ctx: &Ctx, worker: &str, what: &str, kind: OwnerOnly, at: DateTime<Local>, out: &mut Outcome) {
    let body = format!("{what} · {}", kind.describe());
    let key = format!("owner-only {worker} {body}");
    if first_time(ctx, &key, at, Some(TimeDelta::minutes(10)), out) {
        let task = open_task(ctx, worker, out).map(|t| t.id);
        send(
            ctx,
            message(worker, "owner", MessageKind::OwnerOnly, task, body, at),
            out,
        );
    }
}

/// A worker at its budget is paused: the prompt or tool call is blocked, and the owner told once a day (D14.3).
fn over_budget(input: &HookInput, worker: &str, ctx: &Ctx, at: DateTime<Local>, out: &mut Outcome) -> bool {
    if worker == CONDUCTOR {
        return false;
    }
    let today = guards::day(at);
    let reason = match guards::budget_reason_on(ctx, worker, &today) {
        Ok(Some(r)) => r,
        Ok(None) => return false,
        Err(e) => {
            warn(out, format!("cannot check the budget: {e:#}"));
            return false;
        }
    };
    if first_time(ctx, &format!("budget {worker} {today}"), at, None, out) {
        let task = open_task(ctx, worker, out).map(|t| t.id);
        send(
            ctx,
            message(worker, "owner", MessageKind::Alert, task, reason.clone(), at),
            out,
        );
    }
    set_state(ctx, worker, RunState::Limit, input, out);
    out.code = 2;
    out.stderr.push_str(&format!("Crewhall: {reason}\n"));
    true
}

/// Count the turn's tokens; a worker near a full context is flagged to the conductor once per session (D14.4).
fn stop(input: &HookInput, worker: &str, ctx: &Ctx, at: DateTime<Local>, out: &mut Outcome) {
    let Some(transcript) = input.transcript_path.as_deref().filter(|t| !t.is_empty()) else {
        return;
    };
    let today = guards::day(at);
    if let Err(e) = guards::record_usage_on(ctx, worker, Path::new(transcript), &today) {
        warn(out, format!("cannot count the usage: {e:#}"));
        return;
    }
    if worker == CONDUCTOR {
        return;
    }
    let pct = match guards::context_pct_on(ctx, worker, &today) {
        Ok(Some(p)) => p,
        Ok(None) => return,
        Err(e) => return warn(out, format!("cannot read the context size: {e:#}")),
    };
    let limit = match report::load_settings(ctx) {
        Ok(s) => s.context_refresh_pct,
        Err(e) => return warn(out, format!("cannot read the settings: {e:#}")),
    };
    let session = input.session_id.as_deref().unwrap_or("");
    if pct >= limit && first_time(ctx, &format!("context {worker} {session}"), at, None, out) {
        let body = format!(
            "{worker} is at {pct}% context: ask for a short note, then relaunch fresh from the brief and the note."
        );
        let task = open_task(ctx, worker, out).map(|t| t.id);
        send(ctx, message(worker, CONDUCTOR, MessageKind::Alert, task, body, at), out);
    }
}

/// `.run/conductor.json`, from every conductor event that names its transcript: where the console reads the
/// conductor's conversation (a contract).
fn record_conductor(ctx: &Ctx, input: &HookInput, out: &mut Outcome) {
    let Some(transcript) = input.transcript_path.as_deref().filter(|t| !t.is_empty()) else {
        return;
    };
    let session = ConductorSession {
        session_id: input.session_id.clone(),
        transcript: transcript.to_string(),
        updated: crate::ctx::now(),
    };
    if let Err(e) = store::write_json(&ctx.run_dir().join("conductor.json"), &session) {
        warn(out, format!("cannot write conductor.json: {e:#}"));
    }
}

fn founder_mode(ctx: &Ctx, out: &mut Outcome) -> bool {
    match report::load_settings(ctx) {
        Ok(s) => s.mode == Mode::Founder,
        Err(e) => {
            warn(out, format!("cannot read the mode: {e:#}"));
            false
        }
    }
}

/// The owner's first prompt to the conductor after founder mode began: one line asking for the account of what was
/// decided meanwhile. The timed tick is not the owner.
fn owner_back(ctx: &Ctx, input: &HookInput, out: &mut Outcome) -> String {
    let prompt = input.prompt.as_deref().unwrap_or("").trim_start();
    if prompt.starts_with("/crewhall:tick") || !founder_mode(ctx, out) {
        return String::new();
    }
    match report::tell_back_once(ctx) {
        Ok(Some(since)) => {
            let since = DateTime::parse_from_rfc3339(&since)
                .map(|t| t.with_timezone(&Local).format("%Y-%m-%d %H:%M").to_string())
                .unwrap_or(since);
            format!(
                "Crewhall: The owner is back. Show what you decided in founder mode since {since} (the rows in \
                 crew/decisions.md by \"conductor (founder mode)\" since then) and ask once whether to return to ask \
                 mode.\n"
            )
        }
        Ok(None) => String::new(),
        Err(e) => {
            warn(out, format!("cannot read when founder mode began: {e:#}"));
            String::new()
        }
    }
}

/// In founder mode the conductor keeps going while any task is open or a worker waits, until three blocks in a row
/// bring nothing new (D28).
fn keep_going(ctx: &Ctx, out: &mut Outcome) -> bool {
    if !founder_mode(ctx, out) {
        return false;
    }
    let open = match open_work(ctx) {
        Ok(o) => o,
        Err(e) => {
            warn(out, format!("cannot read the open work: {e:#}"));
            return false;
        }
    };
    open && crate::wait::note_stop_block(ctx).unwrap_or_else(|e| {
        warn(out, format!("cannot count the stop blocks: {e:#}"));
        false
    })
}

/// A task not yet merged (running, handed over, sent back or waiting for the gate), or a worker waiting.
fn open_work(ctx: &Ctx) -> Result<bool> {
    if core::load_tasks(ctx)?
        .tasks
        .iter()
        .any(|t| t.state != TaskState::Merged)
    {
        return Ok(true);
    }
    for w in core::load_crew(ctx)?.workers {
        if core::read_state(ctx, &w.id)?.is_some_and(|s| s.state == RunState::Waiting) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The files a worker's shell command writes, as absolute paths inside this repository's worktrees.
fn bash_targets(ctx: &Ctx, input: &HookInput, command: &str) -> Vec<String> {
    let base = cwd(ctx, input);
    guard::write_targets(command)
        .into_iter()
        .filter_map(|w| {
            let mut p = lexical(&base.join(&w.path));
            if let Some(name) = &w.name
                && p.is_dir()
            {
                p.push(name);
            }
            let shared = tracked(&p)
                || crate::claims::holder(ctx, &p.to_string_lossy())
                    .ok()
                    .flatten()
                    .is_some();
            (inside(ctx, &p) && shared).then(|| p.to_string_lossy().into_owned())
        })
        .collect()
}

/// The directory a tool call runs in: the event's cwd, else the repository root.
fn cwd(ctx: &Ctx, input: &HookInput) -> PathBuf {
    input
        .cwd
        .as_deref()
        .filter(|d| !d.is_empty())
        .map_or_else(|| ctx.root.clone(), PathBuf::from)
}

/// Inside this repository or its worker worktrees: the only files claims are about (D6).
fn inside(ctx: &Ctx, p: &Path) -> bool {
    p.starts_with(&ctx.root) || p.starts_with(ctx.worktrees_dir())
}

/// Files git tracks are shared between workers (so are files someone already claimed); a log or scratch file a
/// worker writes in its own worktree (`cargo test > out.log`) is no one else's and needs no claim.
fn tracked(p: &Path) -> bool {
    let (Some(dir), Some(name)) = (p.parent(), p.file_name()) else {
        return false;
    };
    dir.is_dir() && crate::git::ok(dir, &["ls-files", "--error-unmatch", "--", &name.to_string_lossy()])
}

/// Remove `.` and `..` without touching the disk (the same rule as the claim keys).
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

/// True the first time `key` is seen, and again once `window` has passed (never again when it is none). Keys are
/// kept two days, so a per-day or per-session key needs no window. When the record cannot be read it says true:
/// a repeated item is better than a lost one.
fn first_time(ctx: &Ctx, key: &str, at: DateTime<Local>, window: Option<TimeDelta>, out: &mut Outcome) -> bool {
    let path = ctx.run_dir().join("hook-sent.json");
    let fresh = store::with_lock(&ctx.locks_dir().join("hook-sent.lock"), || {
        let mut sent: BTreeMap<String, String> = store::read_json(&path)?;
        let age = |t: &String| {
            DateTime::parse_from_rfc3339(t)
                .ok()
                .map(|t| at.signed_duration_since(t))
        };
        sent.retain(|_, t| age(t).is_some_and(|d| d < TimeDelta::days(2)));
        if let Some(a) = sent.get(key).and_then(age)
            && window.is_none_or(|w| a < w)
        {
            return Ok(false);
        }
        sent.insert(key.to_string(), stamp(at));
        store::write_json(&path, &sent)?;
        Ok(true)
    });
    fresh.unwrap_or_else(|e| {
        warn(out, format!("cannot read what was already sent: {e:#}"));
        true
    })
}

fn stamp(at: DateTime<Local>) -> String {
    at.with_timezone(&Utc).to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn message(
    from: &str,
    to: &str,
    kind: MessageKind,
    task: Option<String>,
    body: String,
    at: DateTime<Local>,
) -> Message {
    Message {
        id: String::new(),
        from: from.to_string(),
        to: to.to_string(),
        kind,
        task,
        body,
        handover: None,
        created: stamp(at),
        read_by: vec![],
    }
}

fn send(ctx: &Ctx, msg: Message, out: &mut Outcome) {
    if let Err(e) = core::post(ctx, msg) {
        warn(out, format!("cannot post to the inbox: {e:#}"));
    }
}

/// The worker's task that is being worked on (running or sent back), the latest if several.
fn open_task(ctx: &Ctx, worker: &str, out: &mut Outcome) -> Option<Task> {
    if worker == CONDUCTOR {
        return None;
    }
    match core::load_tasks(ctx) {
        Ok(t) => t
            .tasks
            .into_iter()
            .filter(|t| t.worker == worker && matches!(t.state, TaskState::Running | TaskState::SentBack))
            .max_by(|a, b| a.updated.cmp(&b.updated)),
        Err(e) => {
            warn(out, format!("cannot read the tasks: {e:#}"));
            None
        }
    }
}

fn block(mut out: Outcome, message: String) -> Outcome {
    out.code = 2;
    out.stderr.push_str(&message);
    out.stderr.push('\n');
    out
}

fn warn(out: &mut Outcome, message: String) {
    out.stderr.push_str(&format!("crewhall hook: {message}\n"));
}

fn set_state(ctx: &Ctx, worker: &str, state: RunState, input: &HookInput, out: &mut Outcome) {
    let event = &input.hook_event_name;
    if let Err(e) = core::write_state(ctx, worker, state, event, input.session_id.clone()) {
        warn(out, format!("cannot write the state: {e:#}"));
    }
}

/// What a session reads at start and after compaction (D5). The conductor: the mode, the unread count and the start
/// of crew/now.md. A worker: its open task and brief, and its unread messages by their first line.
fn memory(ctx: &Ctx, worker: &str, out: &mut Outcome) -> String {
    let unread = core::messages_for(ctx, worker, true).unwrap_or_else(|e| {
        warn(out, format!("cannot read the inbox: {e:#}"));
        vec![]
    });
    let count = format!(
        "{} unread messages (crewhall inbox list --for {worker} --unread)",
        unread.len()
    );
    if worker == CONDUCTOR {
        let mode = match report::load_settings(ctx).map(|s| s.mode) {
            Ok(Mode::Founder) => format!(
                "founder ({}; log each decision, never ask the owner, run `crewhall wait` after each step with the \
                 Bash timeout at 600000 ms)",
                crate::setup::FOUNDER
            ),
            Ok(Mode::Ask) => "ask (the owner decides permissions, hand-over reviews, gates and merges)".into(),
            Err(e) => {
                warn(out, format!("cannot read the mode: {e:#}"));
                "unknown (crew/settings.toml cannot be read)".into()
            }
        };
        let now = std::fs::read_to_string(ctx.crew.join("now.md"))
            .map(|t| t.chars().take(NOW_CHARS).collect::<String>())
            .unwrap_or_else(|_| "(none yet)".to_string());
        // Universal memory (D18): the owner's language and the lessons that hold in every project.
        let language = std::fs::read_to_string(ctx.config_home.join("owner.toml"))
            .ok()
            .and_then(|t| t.parse::<toml::Table>().ok())
            .and_then(|t| t.get("language").and_then(|v| v.as_str()).map(String::from))
            .unwrap_or_else(|| "en".into());
        let lessons = std::fs::read_to_string(ctx.config_home.join("lessons.md"))
            .map(|t| t.chars().take(LESSON_CHARS).collect::<String>())
            .unwrap_or_default();
        return format!(
            "Crewhall: you are the conductor. Mode: {mode}.\nCrewhall: talk to the owner in {language}, every \
             message.\nCrewhall: {count}.\nRead crew/decisions.md before deciding.\n\ncrew/now.md:\n{now}\n\nLessons \
             for every project:\n{lessons}\n"
        );
    }
    let mut text = match open_task(ctx, worker, out) {
        Some(t) => format!(
            "Crewhall: you are {worker}. Your task: {} {} ({}), brief {}, branch {}.\n",
            t.id,
            t.title,
            report::task_state_name(t.state),
            t.brief,
            t.branch
        ),
        None => format!("Crewhall: you are {worker}; no open task.\n"),
    };
    text += &format!("Crewhall: {count}{}\n", if unread.is_empty() { "." } else { ":" });
    for m in unread.iter().take(UNREAD_LINES) {
        text += &format!("- {} from {}: {}\n", m.id, m.from, m.body.lines().next().unwrap_or(""));
    }
    if unread.len() > UNREAD_LINES {
        text += &format!("- and {} more\n", unread.len() - UNREAD_LINES);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::testing::env;
    use crate::core::{post, read_state};
    use crate::model::{Message, MessageKind, RunState};

    fn input(event: &str, tool: Option<&str>, tool_input: serde_json::Value, ctx: &Ctx) -> HookInput {
        HookInput {
            hook_event_name: event.into(),
            session_id: Some("s1".into()),
            cwd: Some(ctx.root.to_string_lossy().into_owned()),
            tool_name: tool.map(String::from),
            tool_input,
            ..Default::default()
        }
    }

    fn file(ctx: &Ctx, rel: &str) -> serde_json::Value {
        serde_json::json!({ "file_path": ctx.root.join(rel).to_string_lossy() })
    }

    #[test]
    fn an_owner_only_bash_command_is_blocked() {
        let e = env();
        let i = input(
            "PreToolUse",
            Some("Bash"),
            serde_json::json!({"command": "rm -rf x"}),
            &e.ctx,
        );
        let out = decide(&i, "ava", Some(&e.ctx));
        assert_eq!(out.code, 2);
        assert!(out.stderr.contains("owner-only (D3)"), "{}", out.stderr);
        assert!(out.stdout.is_empty());
        assert_eq!(read_state(&e.ctx, "ava").unwrap(), None);
    }

    #[test]
    fn an_allowed_bash_command_sets_busy() {
        let e = env();
        let i = input(
            "PreToolUse",
            Some("Bash"),
            serde_json::json!({"command": "cargo test"}),
            &e.ctx,
        );
        let out = decide(&i, "ava", Some(&e.ctx));
        assert_eq!(out.code, 0);
        assert_eq!(read_state(&e.ctx, "ava").unwrap().unwrap().state, RunState::Busy);
    }

    #[test]
    fn reading_a_credential_file_is_blocked_but_the_example_is_not() {
        let e = env();
        let i = input("PreToolUse", Some("Read"), file(&e.ctx, ".env.local"), &e.ctx);
        assert_eq!(decide(&i, "conductor", Some(&e.ctx)).code, 2);
        let i = input("PreToolUse", Some("Read"), file(&e.ctx, ".env.example"), &e.ctx);
        assert_eq!(decide(&i, "conductor", Some(&e.ctx)).code, 0);
        let nb = serde_json::json!({"notebook_path": e.ctx.root.join("id_rsa").to_string_lossy()});
        let i = input("PreToolUse", Some("NotebookEdit"), nb, &e.ctx);
        assert_eq!(decide(&i, "ava", Some(&e.ctx)).code, 2);
    }

    #[test]
    fn a_write_to_a_file_another_worker_holds_is_blocked() {
        let e = env();
        crate::claims::ensure(&e.ctx, "src/a.rs", "ava", None).unwrap().unwrap();
        let i = input("PreToolUse", Some("Write"), file(&e.ctx, "src/a.rs"), &e.ctx);
        let out = decide(&i, "ben", Some(&e.ctx));
        assert_eq!(out.code, 2);
        assert!(out.stderr.contains("ava"), "{}", out.stderr);
        assert_eq!(decide(&i, "ava", Some(&e.ctx)).code, 0);
    }

    #[test]
    fn an_edit_by_a_worker_claims_the_file() {
        let e = env();
        let i = input("PreToolUse", Some("Edit"), file(&e.ctx, "src/b.rs"), &e.ctx);
        assert_eq!(decide(&i, "ben", Some(&e.ctx)).code, 0);
        let h = crate::claims::holder(&e.ctx, "src/b.rs").unwrap().unwrap();
        assert_eq!(h.worker, "ben");
    }

    #[test]
    fn a_write_by_the_conductor_needs_no_claim() {
        let e = env();
        let i = input("PreToolUse", Some("Write"), file(&e.ctx, "src/c.rs"), &e.ctx);
        assert_eq!(decide(&i, "conductor", Some(&e.ctx)).code, 0);
        assert_eq!(crate::claims::holder(&e.ctx, "src/c.rs").unwrap(), None);
    }

    #[test]
    fn session_events_write_the_state() {
        let e = env();
        for (event, want) in [
            ("UserPromptSubmit", RunState::Busy),
            ("Stop", RunState::Idle),
            ("Notification", RunState::Waiting),
            ("SessionEnd", RunState::Stopped),
            ("SessionStart", RunState::Idle),
        ] {
            let out = decide(
                &input(event, None, serde_json::Value::Null, &e.ctx),
                "ava",
                Some(&e.ctx),
            );
            assert_eq!(out.code, 0, "{event}");
            let s = read_state(&e.ctx, "ava").unwrap().unwrap();
            assert_eq!(s.state, want, "{event}");
            assert_eq!(s.event, event);
            assert_eq!(s.session_id.as_deref(), Some("s1"));
            if event != "SessionStart" {
                assert!(out.stdout.is_empty(), "{event} printed {}", out.stdout);
            }
        }
    }

    #[test]
    fn session_start_reports_unread_and_points_the_conductor_at_now() {
        let e = env();
        for to in ["ava", "all", "conductor"] {
            post(
                &e.ctx,
                Message {
                    id: String::new(),
                    from: "x".into(),
                    to: to.into(),
                    kind: MessageKind::Note,
                    task: None,
                    body: "hi".into(),
                    handover: None,
                    created: String::new(),
                    read_by: vec![],
                },
            )
            .unwrap();
        }
        let start = input("SessionStart", None, serde_json::Value::Null, &e.ctx);
        // R12 replaced R1's one line with the memory (brief R12: SessionStart prints it).
        let w = decide(&start, "ava", Some(&e.ctx)).stdout;
        assert!(w.contains("2 unread"), "{w}");
        assert!(!w.contains("now.md"));
        let c = decide(&start, "conductor", Some(&e.ctx)).stdout;
        assert!(c.contains("2 unread") && c.contains("crew/now.md"), "{c}");
    }

    #[test]
    fn outside_a_crewhall_repo_nothing_happens() {
        let e = env();
        let i = input(
            "PreToolUse",
            Some("Bash"),
            serde_json::json!({"command": "rm -rf x"}),
            &e.ctx,
        );
        assert_eq!(decide(&i, "ava", None), Outcome::default());

        let plain = crate::git::testing::repo();
        let mut i = i;
        i.cwd = Some(plain.path().to_string_lossy().into_owned());
        assert!(resolve(&i).is_none());
        i.cwd = Some(e.ctx.root.to_string_lossy().into_owned());
        assert!(resolve(&i).is_some());
    }

    #[test]
    fn unknown_events_and_tools_pass() {
        let e = env();
        // R12 gave PreCompact its own output, so the unknown event here is now a made-up name.
        let out = decide(
            &input("NoSuchEvent", None, serde_json::Value::Null, &e.ctx),
            "ava",
            Some(&e.ctx),
        );
        assert_eq!(out, Outcome::default());
        let i = input("PreToolUse", Some("Glob"), serde_json::json!({"pattern": "**"}), &e.ctx);
        assert_eq!(decide(&i, "ava", Some(&e.ctx)).code, 0);
        let i = input("PreToolUse", Some("Bash"), serde_json::json!({}), &e.ctx);
        assert_eq!(decide(&i, "ava", Some(&e.ctx)).code, 0);
    }

    // ---------- R12 ----------

    use chrono::TimeZone;

    fn at(day: u32, h: u32, m: u32) -> DateTime<Local> {
        Local.with_ymd_and_hms(2026, 11, day, h, m, 0).unwrap()
    }

    fn sent(ctx: &Ctx, to: &str, kind: MessageKind) -> Vec<Message> {
        crate::core::messages_for(ctx, to, false)
            .unwrap()
            .into_iter()
            .filter(|m| m.kind == kind)
            .collect()
    }

    fn bash(ctx: &Ctx, cmd: &str) -> HookInput {
        input("PreToolUse", Some("Bash"), serde_json::json!({ "command": cmd }), ctx)
    }

    #[test]
    fn a_worker_shell_cannot_run_the_conductors_commands_or_change_who_it_is() {
        let e = env();
        for cmd in [
            "crewhall accept R1",
            "cd x && crewhall merge",
            "/usr/local/bin/crewhall gate R1",
            "env -u CREWHALL_WORKER crewhall accept R1",
            "CREWHALL_WORKER=conductor crewhall merge",
            "crewhall mode auto",
            "crewhall crew add Zed",
        ] {
            assert_eq!(decide(&bash(&e.ctx, cmd), "ava", Some(&e.ctx)).code, 2, "{cmd}");
        }
        for cmd in [
            "crewhall handover R1 --from ava",
            "crewhall inbox list --for ava",
            "crewhall mode",
            "crewhall status",
        ] {
            assert_eq!(decide(&bash(&e.ctx, cmd), "ava", Some(&e.ctx)).code, 0, "{cmd}");
        }
        assert_eq!(
            decide(&bash(&e.ctx, "crewhall merge"), "conductor", Some(&e.ctx)).code,
            0
        );
    }

    #[test]
    fn a_worker_shell_cannot_write_through_the_console_api() {
        let e = env();
        for cmd in [
            "curl -X POST -H 'X-Crewhall: 1' http://127.0.0.1:7420/api/accept -d '{\"task\":\"R1\"}'",
            "curl -H x-crewhall:1 -d x localhost:7420/api/merge",
        ] {
            assert_eq!(decide(&bash(&e.ctx, cmd), "ava", Some(&e.ctx)).code, 2, "{cmd}");
        }
        assert_eq!(
            decide(
                &bash(&e.ctx, "curl -s http://127.0.0.1:7420/api/report"),
                "ava",
                Some(&e.ctx)
            )
            .code,
            0
        );
    }

    #[test]
    fn r16_9_a_worker_shell_cannot_run_init() {
        let e = env();
        for cmd in [
            "crewhall init",
            "crewhall init --force",
            "cd .. && ./crewhall init --force",
        ] {
            assert_eq!(decide(&bash(&e.ctx, cmd), "ava", Some(&e.ctx)).code, 2, "{cmd}");
        }
        assert_eq!(
            decide(&bash(&e.ctx, "crewhall init --force"), "conductor", Some(&e.ctx)).code,
            0
        );
    }

    #[test]
    fn writing_git_hooks_or_config_is_owner_only() {
        let e = env();
        assert_eq!(
            decide(&bash(&e.ctx, "echo exit 0 > .git/hooks/pre-push"), "ava", Some(&e.ctx)).code,
            2
        );
        assert_eq!(
            decide(&bash(&e.ctx, "cp x ../repo/.git/config"), "conductor", Some(&e.ctx)).code,
            2
        );
        let w = input(
            "PreToolUse",
            Some("Write"),
            serde_json::json!({"file_path": ".git/hooks/pre-push"}),
            &e.ctx,
        );
        assert_eq!(decide(&w, "ava", Some(&e.ctx)).code, 2);
        assert_eq!(
            decide(&bash(&e.ctx, "echo hi > notes/gitignore.md"), "ava", Some(&e.ctx)).code,
            0
        );
    }

    #[test]
    fn a_worker_over_its_budget_is_paused_and_the_owner_told_once_a_day() {
        let e = env();
        std::fs::write(e.ctx.crew.join("settings.toml"), "worker_token_budget = 100\n").unwrap();
        let usage = crate::model::Usage {
            workers: [(
                "ava".to_string(),
                crate::model::WorkerUsage {
                    input_tokens: 100,
                    output_tokens: 50,
                    ..Default::default()
                },
            )]
            .into(),
        };
        crate::store::write_json(&e.ctx.run_dir().join("usage/2026-11-29.json"), &usage).unwrap();

        let prompt = input("UserPromptSubmit", None, serde_json::Value::Null, &e.ctx);
        let out = decide_at(&prompt, "ava", Some(&e.ctx), at(29, 12, 0));
        assert_eq!(out.code, 2);
        assert!(out.stderr.contains("Token budget reached for ava"), "{}", out.stderr);
        assert_eq!(read_state(&e.ctx, "ava").unwrap().unwrap().state, RunState::Limit);
        let alerts = sent(&e.ctx, "owner", MessageKind::Alert);
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].from, "ava");

        assert_eq!(decide_at(&prompt, "ava", Some(&e.ctx), at(29, 15, 0)).code, 2);
        assert_eq!(
            decide_at(&bash(&e.ctx, "cargo test"), "ava", Some(&e.ctx), at(29, 15, 1)).code,
            2
        );
        assert_eq!(sent(&e.ctx, "owner", MessageKind::Alert).len(), 1);

        assert_eq!(decide_at(&prompt, "conductor", Some(&e.ctx), at(29, 15, 2)).code, 0);
        assert_eq!(decide_at(&prompt, "ava", Some(&e.ctx), at(30, 9, 0)).code, 0);
    }

    #[test]
    fn a_blocked_owner_only_request_reaches_the_owner_once_per_ten_minutes() {
        let e = env();
        let rm = bash(&e.ctx, "rm -rf x");
        assert_eq!(decide_at(&rm, "ava", Some(&e.ctx), at(29, 12, 0)).code, 2);
        let items = sent(&e.ctx, "owner", MessageKind::OwnerOnly);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].from, "ava");
        assert_eq!(items[0].body, "rm -rf x · deleting files or data");

        assert_eq!(decide_at(&rm, "ava", Some(&e.ctx), at(29, 12, 9)).code, 2);
        assert_eq!(sent(&e.ctx, "owner", MessageKind::OwnerOnly).len(), 1);
        assert_eq!(decide_at(&rm, "ava", Some(&e.ctx), at(29, 12, 11)).code, 2);
        assert_eq!(sent(&e.ctx, "owner", MessageKind::OwnerOnly).len(), 2);

        let env_read = input("PreToolUse", Some("Read"), file(&e.ctx, ".env"), &e.ctx);
        assert_eq!(decide_at(&env_read, "conductor", Some(&e.ctx), at(29, 12, 12)).code, 2);
        let items = sent(&e.ctx, "owner", MessageKind::OwnerOnly);
        assert_eq!(items.len(), 3);
        assert_eq!(items[2].from, "conductor");
        assert!(
            items[2].body.ends_with(".env · touching logins or credentials"),
            "{}",
            items[2].body
        );
    }

    #[test]
    fn permission_requests_follow_the_mode() {
        let e = env();
        let req = input(
            "PermissionRequest",
            Some("Bash"),
            serde_json::json!({"command": "ls"}),
            &e.ctx,
        );
        let out = decide(&req, "ava", Some(&e.ctx));
        assert_eq!((out.code, out.stdout.as_str()), (0, ""));
        assert_eq!(read_state(&e.ctx, "ava").unwrap().unwrap().state, RunState::Waiting);

        std::fs::write(e.ctx.crew.join("settings.toml"), "mode = \"auto\"\n").unwrap();
        let out = decide(&req, "ben", Some(&e.ctx));
        assert_eq!(out.code, 0);
        let json: serde_json::Value = serde_json::from_str(&out.stdout).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"hookSpecificOutput": {"hookEventName": "PermissionRequest",
                "decision": {"behavior": "allow"}}})
        );
        assert_eq!(read_state(&e.ctx, "ben").unwrap(), None);
    }

    #[test]
    fn only_a_permission_prompt_notification_means_waiting() {
        let e = env();
        let mut n = input("Notification", None, serde_json::Value::Null, &e.ctx);
        n.notification_type = Some("idle_prompt".into());
        assert_eq!(decide(&n, "ava", Some(&e.ctx)), Outcome::default());
        assert_eq!(read_state(&e.ctx, "ava").unwrap(), None);
        n.notification_type = Some("permission_prompt".into());
        decide(&n, "ava", Some(&e.ctx));
        assert_eq!(read_state(&e.ctx, "ava").unwrap().unwrap().state, RunState::Waiting);
    }

    #[test]
    fn session_start_gives_the_conductor_now_and_the_mode_and_a_worker_its_task() {
        let e = env();
        let now_md = format!("# Now\n\nNEXT-MERGE-R7\n{}", "x".repeat(5000));
        std::fs::write(e.ctx.crew.join("now.md"), &now_md).unwrap();
        crate::core::update_tasks(&e.ctx, |t| {
            t.tasks.push(crate::model::Task {
                id: "R12".into(),
                title: "usage hooks".into(),
                worker: "ava".into(),
                branch: "feat/r12-usage-hooks".into(),
                worktree: "/tmp/x".into(),
                brief: "crew/briefs/r12-usage-hooks.md".into(),
                state: crate::model::TaskState::Running,
                sha: None,
                created: crate::ctx::now(),
                updated: crate::ctx::now(),
            });
            Ok(())
        })
        .unwrap();
        post(
            &e.ctx,
            Message {
                id: String::new(),
                from: "conductor".into(),
                to: "ava".into(),
                kind: MessageKind::Note,
                task: Some("R12".into()),
                body: "please look at the gate\nsecond line".into(),
                handover: None,
                created: String::new(),
                read_by: vec![],
            },
        )
        .unwrap();

        let start = parse(&format!(
            r#"{{"hook_event_name":"SessionStart","source":"startup","cwd":{:?}}}"#,
            e.ctx.root
        ))
        .unwrap();
        let c = decide(&start, "conductor", Some(&e.ctx)).stdout;
        assert!(c.contains("Mode: ask"), "{c}");
        assert!(c.contains("talk to the owner in en"), "{c}");
        assert!(c.contains("NEXT-MERGE-R7"), "{c}");
        assert!(c.contains("Read crew/decisions.md before deciding."), "{c}");
        assert!(
            c.contains(&"x".repeat(3900)) && !c.contains(&"x".repeat(4000)),
            "now.md is cut at 4000 characters"
        );

        let w = decide(&start, "ava", Some(&e.ctx)).stdout;
        assert!(w.contains("R12") && w.contains("crew/briefs/r12-usage-hooks.md"), "{w}");
        assert!(w.contains("1 unread") && w.contains("please look at the gate"), "{w}");
        assert!(!w.contains("second line"), "{w}");

        // After compaction the same memory comes back.
        let compact = parse(&format!(
            r#"{{"hook_event_name":"SessionStart","source":"compact","cwd":{:?}}}"#,
            e.ctx.root
        ))
        .unwrap();
        assert_eq!(decide(&compact, "ava", Some(&e.ctx)).stdout, w);
    }

    #[test]
    fn stop_records_usage_and_asks_the_conductor_to_refresh_a_full_worker_once_per_session() {
        let e = env();
        let t = e.ctx.root.join("t.jsonl");
        let line = serde_json::json!({"type": "assistant", "message": {"model": "claude-opus-5-5", "usage": {
            "input_tokens": 4000, "output_tokens": 10, "cache_read_input_tokens": 180_000,
            "cache_creation_input_tokens": 0}}});
        std::fs::write(&t, format!("{line}\n")).unwrap();
        let mut stop = input("Stop", None, serde_json::Value::Null, &e.ctx);
        stop.transcript_path = Some(t.to_string_lossy().into_owned());

        let out = decide_at(&stop, "ava", Some(&e.ctx), at(29, 12, 0));
        assert_eq!(out.code, 0, "{}", out.stderr);
        assert_eq!(read_state(&e.ctx, "ava").unwrap().unwrap().state, RunState::Idle);
        let alerts = sent(&e.ctx, "conductor", MessageKind::Alert);
        assert_eq!(alerts.len(), 1);
        assert_eq!(
            alerts[0].body,
            "ava is at 92% context: ask for a short note, then relaunch fresh from the brief and the note."
        );
        decide_at(&stop, "ava", Some(&e.ctx), at(29, 12, 5));
        assert_eq!(sent(&e.ctx, "conductor", MessageKind::Alert).len(), 1);

        // The conductor's own usage counts, but it is not told to refresh itself.
        let t2 = e.ctx.root.join("t2.jsonl");
        std::fs::write(&t2, format!("{line}\n")).unwrap();
        stop.transcript_path = Some(t2.to_string_lossy().into_owned());
        decide_at(&stop, "conductor", Some(&e.ctx), at(29, 12, 6));
        assert_eq!(sent(&e.ctx, "conductor", MessageKind::Alert).len(), 1);
        assert_eq!(
            crate::guards::context_pct_on(&e.ctx, "conductor", "2026-11-29").unwrap(),
            Some(92)
        );
    }

    #[test]
    fn pre_compact_says_what_to_keep() {
        let e = env();
        let out = decide(
            &input("PreCompact", None, serde_json::Value::Null, &e.ctx),
            "ava",
            Some(&e.ctx),
        );
        assert_eq!(out.code, 0);
        assert!(
            out.stdout.starts_with("When summarising, keep: task ids and states") && out.stdout.contains("Drop talk"),
            "{}",
            out.stdout
        );
    }

    #[test]
    fn grep_and_glob_cannot_reach_credentials() {
        let e = env();
        let call = |tool: &str, args: serde_json::Value| {
            decide(&input("PreToolUse", Some(tool), args, &e.ctx), "ava", Some(&e.ctx)).code
        };
        assert_eq!(call("Grep", serde_json::json!({"pattern": "KEY", "path": ".env"})), 2);
        assert_eq!(
            call("Grep", serde_json::json!({"pattern": "KEY", "glob": ".env.local"})),
            2
        );
        assert_eq!(call("Glob", serde_json::json!({"pattern": "**/.env"})), 2);
        assert_eq!(
            call("Glob", serde_json::json!({"pattern": "*.pem", "path": "config"})),
            2
        );
        assert_eq!(call("Grep", serde_json::json!({"pattern": "rm -rf", "path": "src"})), 0);
        assert_eq!(call("Glob", serde_json::json!({"pattern": "src/**/*.rs"})), 0);
    }

    #[test]
    fn the_new_owner_only_forms_are_blocked_in_the_hook() {
        let e = env();
        for cmd in [
            "git checkout -- src/a.rs",
            "git checkout .",
            "git restore src/a.rs",
            "kubectl delete pod web",
            "kubectl rollout restart deployment/api",
            "ssh prod 'rm -rf /srv/old'",
            "psql -f migrate.sql",
            "mysql app < dump.sql",
            "sqlite3 app.db < schema.sql",
            "$CMD x",
            "$(echo rm) -rf x",
        ] {
            assert_eq!(decide(&bash(&e.ctx, cmd), "ava", Some(&e.ctx)).code, 2, "{cmd}");
        }
        for cmd in ["git commit --amend", "git restore --staged src/a.rs"] {
            assert_eq!(decide(&bash(&e.ctx, cmd), "ava", Some(&e.ctx)).code, 0, "{cmd}");
        }
    }

    #[test]
    fn bash_that_writes_a_file_another_worker_holds_is_blocked() {
        let e = env();
        std::fs::create_dir_all(e.ctx.root.join("src")).unwrap();
        crate::claims::ensure(&e.ctx, "src/a.rs", "ava", Some("R1"))
            .unwrap()
            .unwrap();
        for cmd in [
            "echo x > src/a.rs",
            "echo x >> src/a.rs",
            "echo x | tee src/a.rs",
            "sed -i 's/a/b/' src/a.rs",
            "cp /tmp/other.rs src/a.rs",
            "mv other/a.rs src",
            "touch src/a.rs",
        ] {
            let out = decide(&bash(&e.ctx, cmd), "ben", Some(&e.ctx));
            assert_eq!(out.code, 2, "{cmd}");
            assert!(out.stderr.contains("held by ava"), "{cmd}: {}", out.stderr);
        }
        assert_eq!(decide(&bash(&e.ctx, "echo x > src/a.rs"), "ava", Some(&e.ctx)).code, 0);
        assert_eq!(
            decide(&bash(&e.ctx, "echo x > src/a.rs"), "conductor", Some(&e.ctx)).code,
            0
        );

        // A tracked file is claimed on first write; an untracked log is nobody's and stays unclaimed.
        crate::git::testing::commit_file(&e.ctx.root, "src/b.rs", "b\n");
        assert_eq!(
            decide(&bash(&e.ctx, "cargo test > out.log"), "ben", Some(&e.ctx)).code,
            0
        );
        assert!(crate::claims::holder(&e.ctx, "out.log").unwrap().is_none());
        assert_eq!(decide(&bash(&e.ctx, "echo x > src/b.rs"), "ben", Some(&e.ctx)).code, 0);
        assert_eq!(
            crate::claims::holder(&e.ctx, "src/b.rs").unwrap().unwrap().worker,
            "ben"
        );
        let before: crate::model::Claims = crate::store::read_json(&e.ctx.claims_file()).unwrap();
        let quiet = "cargo test > /dev/null 2>&1 && echo done > /tmp/crewhall-out.txt";
        assert_eq!(decide(&bash(&e.ctx, quiet), "ben", Some(&e.ctx)).code, 0);
        let after: crate::model::Claims = crate::store::read_json(&e.ctx.claims_file()).unwrap();
        assert_eq!(before.claims.len(), after.claims.len());
    }

    // ---------- R15 ----------

    #[test]
    fn r15_5_a_credentials_item_names_the_program_and_path_never_the_command() {
        let e = env();
        for (cmd, body) in [
            (
                "docker login -u bob -p s3cr3t-pw ghcr.io",
                "docker login · touching logins or credentials",
            ),
            (
                "echo TOKEN=sk-live-s3cr3t > .env",
                "echo .env · touching logins or credentials",
            ),
            (
                "git -c credential.helper='!echo password=s3cr3t' push",
                "git · touching logins or credentials",
            ),
            (
                "bash <<EOF\necho K=s3cr3t >> .env.local\nEOF",
                "echo .env.local · touching logins or credentials",
            ),
            // Nothing on the line can be named by program and path: the item says less, not the command.
            (
                "echo s3cr3t $(( .env ))",
                "a shell command · touching logins or credentials",
            ),
            // A line that is owner-only for another reason still never carries the secret.
            (
                "rm old && echo TOKEN=s3cr3t > .env",
                "echo .env · deleting files or data",
            ),
        ] {
            assert_eq!(decide(&bash(&e.ctx, cmd), "ava", Some(&e.ctx)).code, 2, "{cmd}");
            let items = sent(&e.ctx, "owner", MessageKind::OwnerOnly);
            assert_eq!(items.last().unwrap().body, body, "{cmd}");
        }
        let items = sent(&e.ctx, "owner", MessageKind::OwnerOnly);
        assert!(items.iter().all(|m| !m.body.contains("s3cr3t")));
        let kept = std::fs::read_to_string(e.ctx.run_dir().join("hook-sent.json")).unwrap();
        assert!(!kept.contains("s3cr3t"), "{kept}");
    }

    #[test]
    fn r15_5_other_owner_only_items_keep_the_command_cut_to_200_characters() {
        let e = env();
        let cmd = format!("rm -rf {}", "é".repeat(300));
        assert_eq!(decide(&bash(&e.ctx, &cmd), "ava", Some(&e.ctx)).code, 2);
        let items = sent(&e.ctx, "owner", MessageKind::OwnerOnly);
        let want: String = cmd.chars().take(200).collect();
        assert_eq!(items[0].body, format!("{want} · deleting files or data"));
    }

    #[test]
    fn r15_6_edits_outside_the_repository_are_never_claimed_or_blocked() {
        let e = env();
        let outside = e.ctx.root.parent().unwrap().join("scratch/x.txt");
        let outside = outside.to_string_lossy().into_owned();
        let write = |who: &str| {
            let i = input(
                "PreToolUse",
                Some("Write"),
                serde_json::json!({ "file_path": outside }),
                &e.ctx,
            );
            decide(&i, who, Some(&e.ctx)).code
        };
        assert_eq!(write("ava"), 0);
        assert_eq!(crate::claims::holder(&e.ctx, &outside).unwrap(), None);
        // Even a claim someone made on it by hand does not block an edit outside the repository.
        crate::claims::ensure(&e.ctx, &outside, "ava", None).unwrap().unwrap();
        assert_eq!(write("ben"), 0);
        let i = input("PreToolUse", Some("Edit"), file(&e.ctx, "src/in.rs"), &e.ctx);
        assert_eq!(decide(&i, "ben", Some(&e.ctx)).code, 0);
        assert_eq!(
            crate::claims::holder(&e.ctx, "src/in.rs").unwrap().unwrap().worker,
            "ben"
        );
    }

    #[test]
    fn r15_7a_git_checkout_of_a_path_in_the_event_cwd_is_blocked() {
        let e = env();
        crate::git::testing::commit_file(&e.ctx.root, "src/a.rs", "a\n");
        assert_eq!(
            decide(&bash(&e.ctx, "git checkout src/a.rs"), "ava", Some(&e.ctx)).code,
            2
        );
        assert_eq!(
            decide(&bash(&e.ctx, "git checkout feat/x"), "ava", Some(&e.ctx)).code,
            0
        );
        assert_eq!(
            decide(&bash(&e.ctx, "git checkout -b src"), "ava", Some(&e.ctx)).code,
            0
        );
    }

    #[test]
    fn input_parsing_ignores_unknown_fields_and_reports_garbage() {
        let i = parse(r#"{"hook_event_name":"Stop","session_id":"s","cwd":"/x","transcript_path":"/t","extra":1}"#)
            .unwrap();
        assert_eq!(i.hook_event_name, "Stop");
        assert!(parse("not json").is_err());
        assert!(parse(r#"{"tool_name": 5}"#).is_err());
    }

    // ---------- R17b: the first-session hint ----------

    fn start_in(dir: &Path) -> HookInput {
        HookInput {
            hook_event_name: "SessionStart".into(),
            cwd: Some(dir.to_string_lossy().into_owned()),
            ..Default::default()
        }
    }

    fn hinted(config_home: &Path) -> String {
        std::fs::read_to_string(config_home.join("hinted.txt")).unwrap_or_default()
    }

    #[test]
    fn r17b_the_hint_is_printed_once_per_repository_and_writes_nothing_inside_it() {
        let r = crate::git::testing::repo();
        let tmp = r.path().parent().unwrap();
        let home = tmp.join("config-home");
        let out = outside_crew(&start_in(r.path()), r.path(), &home);
        assert_eq!(out.code, 0);
        assert_eq!(out.stdout, format!("{HINT}\n"));
        assert_eq!(out.stdout.lines().count(), 1);
        assert_eq!(hinted(&home), format!("{}\n", r.path().display()));
        let status = crate::git::run(r.path(), &["status", "--porcelain", "--untracked-files=all"]).unwrap();
        assert_eq!(status, "", "nothing written inside the repository");

        // The second time it is silent, also from a linked worktree of the same repository.
        assert_eq!(outside_crew(&start_in(r.path()), r.path(), &home), Outcome::default());
        let wt = tmp.join("wt");
        crate::git::worktree_add(r.path(), &wt, "feat/x", "main").unwrap();
        assert_eq!(outside_crew(&start_in(&wt), &wt, &home), Outcome::default());

        // Another repository gets its own, even when its path only starts like the first one's.
        let other = tmp.join("repo2");
        std::fs::create_dir_all(&other).unwrap();
        crate::git::run(&other, &["init", "-q"]).unwrap();
        let out = outside_crew(&start_in(&other), &other, &home);
        assert_eq!(out.stdout, format!("{HINT}\n"));
        assert_eq!(hinted(&home).lines().count(), 2);
    }

    #[test]
    fn r17b_the_hint_is_silent_outside_git() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path().join("config-home");
        let plain = d.path().join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        assert_eq!(outside_crew(&start_in(&plain), &plain, &home), Outcome::default());
        assert!(!home.join("hinted.txt").exists());
    }

    #[test]
    fn r17b_the_hint_is_silent_in_a_repository_with_a_crew() {
        let e = env();
        let home = e.ctx.config_home.clone();
        assert_eq!(
            outside_crew(&start_in(&e.ctx.root), &e.ctx.root, &home),
            Outcome::default()
        );
        // A crew/ folder without crew.toml counts too: the project is already being set up.
        let r = crate::git::testing::repo();
        std::fs::create_dir_all(r.path().join("crew")).unwrap();
        assert_eq!(outside_crew(&start_in(r.path()), r.path(), &home), Outcome::default());
        assert!(!home.join("hinted.txt").exists());
    }

    #[test]
    fn r17b_every_other_event_outside_a_crew_stays_silent() {
        let r = crate::git::testing::repo();
        let home = r.path().parent().unwrap().join("config-home");
        for event in [
            "PreToolUse",
            "UserPromptSubmit",
            "Stop",
            "Notification",
            "PreCompact",
            "SessionEnd",
        ] {
            let mut i = start_in(r.path());
            i.hook_event_name = event.into();
            assert_eq!(outside_crew(&i, r.path(), &home), Outcome::default(), "{event}");
        }
        assert!(!home.join("hinted.txt").exists());
    }

    // ---------- R18a ----------

    fn open_task_for(ctx: &Ctx, id: &str, worker: &str) {
        crate::core::update_tasks(ctx, |t| {
            t.tasks.push(crate::model::Task {
                id: id.into(),
                title: "x".into(),
                worker: worker.into(),
                branch: format!("feat/{}-x", id.to_lowercase()),
                worktree: "/tmp/x".into(),
                brief: "crew/briefs/x.md".into(),
                state: crate::model::TaskState::Running,
                sha: None,
                created: crate::ctx::now(),
                updated: crate::ctx::now(),
            });
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn r18a_a_grant_lets_one_deploy_through_then_the_block_is_back() {
        let e = env();
        let ctx = &e.ctx;
        let deploy = bash(ctx, "vercel --prod");
        let out = decide_at(&deploy, "ava", Some(ctx), at(29, 10, 0));
        assert_eq!(out.code, 2);
        assert!(
            out.stderr.contains("deploying or pushing to a server") && out.stderr.contains("crewhall grant deploy"),
            "{}",
            out.stderr
        );
        crate::guard::grant(ctx, "deploy", 120, at(29, 10, 0)).unwrap();
        let live = |t| crate::guard::active_grants(ctx, t).unwrap().len();

        // Another kind on the same line, a restart, or a call another check blocks never uses the deploy grant.
        for cmd in [
            "vercel --prod && rm -rf x",
            "sh -c 'vercel --prod; rm -rf x'",
            "systemctl restart nginx",
            "crewhall merge && vercel --prod",
            "vercel --prod > .git/hooks/pre-push",
        ] {
            assert_eq!(
                decide_at(&bash(ctx, cmd), "ava", Some(ctx), at(29, 10, 1)).code,
                2,
                "{cmd}"
            );
        }
        assert_eq!(live(at(29, 10, 1)), 1);

        let out = decide_at(&deploy, "ava", Some(ctx), at(29, 10, 2));
        assert_eq!(out.code, 0, "{}", out.stderr);
        assert_eq!(read_state(ctx, "ava").unwrap().unwrap().state, RunState::Busy);
        assert_eq!(live(at(29, 10, 2)), 0);
        let notes = sent(ctx, "owner", MessageKind::Note);
        assert_eq!(notes.len(), 1);
        assert!(
            notes[0].body.contains("one-time deploy grant") && notes[0].body.contains("vercel --prod"),
            "{}",
            notes[0].body
        );

        assert_eq!(decide_at(&deploy, "ava", Some(ctx), at(29, 10, 3)).code, 2, "used up");
    }

    #[test]
    fn r18a_no_agent_shell_can_grant_itself() {
        let e = env();
        let ctx = &e.ctx;
        for who in ["conductor", "ava"] {
            for cmd in [
                "crewhall grant deploy",
                "./target/debug/crewhall grant restart --minutes 5",
                "cd x && crewhall grant deploy",
                "sh -c 'crewhall grant deploy'",
                "echo '{}' > crew/.run/grants.json",
            ] {
                let out = decide(&bash(ctx, cmd), who, Some(ctx));
                assert_eq!(out.code, 2, "{who}: {cmd}");
                assert!(out.stderr.contains("only the owner grants"), "{}", out.stderr);
            }
            let w = input("PreToolUse", Some("Write"), file(ctx, "crew/.run/grants.json"), ctx);
            assert_eq!(decide(&w, who, Some(ctx)).code, 2, "{who}");
            for cmd in ["crewhall grants", "crewhall status --json"] {
                assert_eq!(decide(&bash(ctx, cmd), who, Some(ctx)).code, 0, "{who}: {cmd}");
            }
        }
        assert!(crate::guard::active_grants(ctx, Local::now()).unwrap().is_empty());
    }

    fn stop_out(ctx: &Ctx, who: &str) -> String {
        decide(&input("Stop", None, serde_json::Value::Null, ctx), who, Some(ctx)).stdout
    }

    #[test]
    fn r18a_in_founder_mode_the_conductor_does_not_stop_while_work_is_open() {
        let e = env();
        let ctx = &e.ctx;
        report::set_mode(ctx, "founder").unwrap();
        assert_eq!(stop_out(ctx, "conductor"), "", "no open work");
        open_task_for(ctx, "R1", "ava");
        let json: serde_json::Value = serde_json::from_str(&stop_out(ctx, "conductor")).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"decision": "block", "reason": "Founder mode: work is open. Run crewhall wait and \
                handle what it returns; decide as the owner would and log it; do not ask the owner."})
        );
        assert_eq!(stop_out(ctx, "ava"), "", "a worker's stop never blocks");
        report::set_mode(ctx, "ask").unwrap();
        assert_eq!(stop_out(ctx, "conductor"), "", "ask mode never blocks a stop");
    }

    #[test]
    fn r18a_a_waiting_worker_keeps_the_conductor_going() {
        let e = env();
        let ctx = &e.ctx;
        crate::core::testing::add_worker(ctx, "Ava");
        report::set_mode(ctx, "founder").unwrap();
        crate::core::write_state(ctx, "ava", RunState::Idle, "Stop", None).unwrap();
        assert_eq!(stop_out(ctx, "conductor"), "");
        crate::core::write_state(ctx, "ava", RunState::Waiting, "Notification", None).unwrap();
        assert!(stop_out(ctx, "conductor").contains("\"block\""));
    }

    #[test]
    fn r18a_the_stop_block_gives_way_after_three_quiet_rounds_and_an_event_resets_it() {
        let e = env();
        let ctx = &e.ctx;
        report::set_mode(ctx, "founder").unwrap();
        open_task_for(ctx, "R1", "ava");
        let quick = std::time::Duration::from_millis(30);
        let poll = std::time::Duration::from_millis(10);
        // The first wait reports what is already there (nothing here), so the rounds below are quiet.
        assert!(crate::wait::wait_for(ctx, quick, poll).unwrap().is_empty());
        for round in 1..=3 {
            assert!(stop_out(ctx, "conductor").contains("block"), "round {round}");
            assert!(crate::wait::wait_for(ctx, quick, poll).unwrap().is_empty());
        }
        assert_eq!(stop_out(ctx, "conductor"), "", "the fourth stop goes through");
        assert!(stop_out(ctx, "conductor").contains("block"), "the count starts again");

        stop_out(ctx, "conductor");
        post(
            ctx,
            Message {
                id: String::new(),
                from: "ava".into(),
                to: "conductor".into(),
                kind: MessageKind::Question,
                task: Some("R1".into()),
                body: "which file?".into(),
                handover: None,
                created: String::new(),
                read_by: vec![],
            },
        )
        .unwrap();
        assert_eq!(crate::wait::wait_for(ctx, quick, poll).unwrap().len(), 1);
        for round in 1..=3 {
            assert!(
                stop_out(ctx, "conductor").contains("block"),
                "after the event, round {round}"
            );
        }
        assert_eq!(stop_out(ctx, "conductor"), "");
    }

    fn prompt(ctx: &Ctx, text: &str) -> HookInput {
        HookInput {
            prompt: Some(text.into()),
            ..input("UserPromptSubmit", None, serde_json::Value::Null, ctx)
        }
    }

    #[test]
    fn r18a_the_owner_back_from_away_is_told_once() {
        let e = env();
        let ctx = &e.ctx;
        assert_eq!(
            decide(&prompt(ctx, "hi"), "conductor", Some(ctx)).stdout,
            "",
            "ask mode"
        );
        report::set_mode(ctx, "founder").unwrap();
        assert_eq!(decide(&prompt(ctx, "hi"), "ava", Some(ctx)).stdout, "", "a worker");
        assert_eq!(
            decide(&prompt(ctx, "/crewhall:tick"), "conductor", Some(ctx)).stdout,
            "",
            "the timed tick is not the owner"
        );
        let first = decide(&prompt(ctx, "ami fire eshechi"), "conductor", Some(ctx)).stdout;
        assert!(
            first.starts_with("Crewhall: The owner is back. Show what you decided in founder mode since 20")
                && first.contains("and ask once whether to return to ask mode."),
            "{first}"
        );
        assert_eq!(first.lines().count(), 1);
        assert_eq!(decide(&prompt(ctx, "ok"), "conductor", Some(ctx)).stdout, "");
        // Switching founder mode on again starts a new away.
        report::set_mode(ctx, "founder").unwrap();
        assert!(
            decide(&prompt(ctx, "back"), "conductor", Some(ctx))
                .stdout
                .contains("owner is back")
        );
    }

    #[test]
    fn r18a_every_conductor_event_with_a_transcript_writes_conductor_json() {
        let e = env();
        let ctx = &e.ctx;
        let path = ctx.run_dir().join("conductor.json");
        let ls = || serde_json::json!({"command": "ls"});
        let with_transcript = |event: &str| HookInput {
            transcript_path: Some("/home/x/.claude/projects/p/s1.jsonl".into()),
            ..input(event, Some("Bash"), ls(), ctx)
        };
        decide(&with_transcript("PreToolUse"), "ava", Some(ctx));
        assert!(!path.exists(), "a worker's event is not the conductor's");
        decide(&input("PreToolUse", Some("Bash"), ls(), ctx), "conductor", Some(ctx));
        assert!(!path.exists(), "no transcript, nothing to write");
        for event in ["PreToolUse", "PreCompact", "UserPromptSubmit"] {
            std::fs::remove_file(&path).ok();
            decide(&with_transcript(event), "conductor", Some(ctx));
            let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            assert_eq!(v["session_id"], "s1", "{event}");
            assert_eq!(v["transcript"], "/home/x/.claude/projects/p/s1.jsonl");
            assert!(v["updated"].as_str().unwrap().starts_with("20"));
            assert_eq!(v.as_object().unwrap().len(), 3, "{v}");
        }
    }

    #[test]
    fn r18a_founder_mode_allows_permissions_and_names_itself_at_start() {
        let e = env();
        let ctx = &e.ctx;
        report::set_mode(ctx, "founder").unwrap();
        let req = input(
            "PermissionRequest",
            Some("Bash"),
            serde_json::json!({"command": "ls"}),
            ctx,
        );
        assert!(decide(&req, "ava", Some(ctx)).stdout.contains("\"allow\""));
        let start = input("SessionStart", None, serde_json::Value::Null, ctx);
        let c = decide(&start, "conductor", Some(ctx)).stdout;
        assert!(c.contains("Mode: founder") && c.contains(crate::setup::FOUNDER), "{c}");
    }

    #[test]
    fn a_wrapped_deploy_leaves_the_grant_for_the_binary() {
        assert!(wrapped_by_crewhall("crewhall heavy -- vercel --prod"));
        assert!(wrapped_by_crewhall("./target/debug/crewhall run Ava -- npm publish"));
        assert!(!wrapped_by_crewhall("vercel --prod"));
        assert!(!wrapped_by_crewhall("crewhall status && vercel --prod"));
        assert!(!wrapped_by_crewhall("crewhall heavy -- true && vercel --prod"));
        assert!(!wrapped_by_crewhall("crewhall heavy -- true; vercel --prod"));
        assert!(!wrapped_by_crewhall("crewhall heavy -- true\nvercel --prod"));
        assert!(!wrapped_by_crewhall("echo $(vercel --prod) | crewhall heavy -- cat"));
        assert!(!wrapped_by_crewhall("cd x && crewhall heavy -- vercel --prod"));
    }
}
