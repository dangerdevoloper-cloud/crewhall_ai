//! Worker sessions in tmux windows (D20): launch, stop, say, peek, grid, and `run` for other CLIs (D11). Owner: Eve.
//!
//! A worker's session runs in its own tmux window when tmux is there, otherwise as a native background session
//! (`claude --bg`, D21). Every tmux and claude call goes through [`command`], with the program paths read from
//! `CREWHALL_TMUX` / `CREWHALL_CLAUDE` only at the entry points. Text is typed into a window only once its screen
//! shows Claude Code's input line with no dialog over it (phase 0 section 6).

use anyhow::{Context, Result, bail};
use serde_json::json;
use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread::sleep;
use std::time::{Duration, Instant};

use crate::cli::LaunchArgs;
use crate::core;
use crate::ctx::{Ctx, now};
use crate::model::{RunState, SessionRecord, Sessions, Task, TaskState, Worker};
use crate::report;
use crate::store;

/// The hook events a worker session reports through `crewhall hook <Event>`.
const HOOK_EVENTS: [&str; 7] = [
    "PreToolUse",
    "PermissionRequest",
    "UserPromptSubmit",
    "Stop",
    "SessionStart",
    "SessionEnd",
    "PreCompact",
];
/// Events that match on a tool name.
const TOOL_EVENTS: [&str; 2] = ["PreToolUse", "PermissionRequest"];
const SHELLS: [&str; 10] = ["sh", "bash", "zsh", "fish", "dash", "ksh", "mksh", "ash", "csh", "tcsh"];
const WORKER_SKILL: &str = include_str!("../plugin/skills/worker/SKILL.md");

/// The programs and waits every tmux and claude call uses. Read from the environment only at the entry points.
pub(crate) struct Tools {
    tmux: Option<PathBuf>,
    claude: PathBuf,
    /// This crewhall binary, for the hook commands.
    exe: PathBuf,
    /// How long to wait for a session's input line.
    ready: Duration,
    /// Pause between screen checks and after each key.
    poll: Duration,
    /// Where `grid --open` opens its window; none in VS Code or when no terminal program is found.
    terminal: Option<Terminal>,
}

impl Tools {
    pub(crate) fn from_env() -> Result<Tools> {
        let tmux = match std::env::var_os("CREWHALL_TMUX") {
            Some(p) if !p.is_empty() => Some(PathBuf::from(p)),
            _ => on_path("tmux"),
        };
        let claude = match std::env::var_os("CREWHALL_CLAUDE") {
            Some(p) if !p.is_empty() => PathBuf::from(p),
            _ => PathBuf::from("claude"),
        };
        let desktop = Desktop {
            vscode: std::env::var("TERM_PROGRAM").is_ok_and(|v| v == "vscode"),
            wsl_distro: std::env::var("WSL_DISTRO_NAME").ok().filter(|d| !d.is_empty()),
            macos: cfg!(target_os = "macos"),
            path: std::env::var_os("PATH").unwrap_or_default(),
        };
        Ok(Tools {
            tmux,
            claude,
            exe: std::env::current_exe().context("finding the crewhall binary")?,
            ready: Duration::from_secs(60),
            poll: Duration::from_millis(500),
            terminal: choose_terminal(&desktop),
        })
    }

    fn tmux_program(&self) -> Result<&Path> {
        self.tmux
            .as_deref()
            .context("tmux is not on PATH (or set CREWHALL_TMUX)")
    }

    /// Run tmux and return its stdout; fails with tmux's stderr.
    fn tmux<S: AsRef<OsStr>>(&self, args: &[S]) -> Result<String> {
        output(command(self.tmux_program()?, args))
    }

    fn tmux_ok<S: AsRef<OsStr>>(&self, args: &[S]) -> bool {
        self.tmux(args).is_ok()
    }

    fn claude<S: AsRef<OsStr>>(&self, args: &[S], dir: Option<&Path>, worker: Option<&str>) -> Result<String> {
        let mut c = command(&self.claude, args);
        if let Some(d) = dir {
            c.current_dir(d);
        }
        if let Some(w) = worker {
            c.env("CREWHALL_WORKER", w);
        }
        output(c)
    }

    fn keys(&self, target: &str, key: &str) -> Result<()> {
        self.tmux(&["send-keys", "-t", target, key])?;
        sleep(self.poll);
        Ok(())
    }

    /// The visible screen of the pane at `target`.
    fn screen(&self, target: &str) -> Result<String> {
        self.tmux(&["capture-pane", "-p", "-t", target])
    }

    /// True when the exact target (`=session:=window`) names a live window. tmux 3.4 answers `display-message`
    /// for a missing window with the current one and exits 0, so the names it answers with must match.
    fn alive(&self, target: &str) -> bool {
        let want = target
            .split(':')
            .map(|p| p.trim_start_matches('='))
            .collect::<Vec<_>>()
            .join(":");
        self.tmux(&["display-message", "-p", "-t", target, "#{session_name}:#{window_name}"])
            .is_ok_and(|got| got.trim_end_matches('\n') == want)
    }
}

/// The one place a tmux or claude `Command` is built.
fn command<S: AsRef<OsStr>>(program: &Path, args: &[S]) -> Command {
    let mut c = Command::new(program);
    c.args(args);
    c
}

fn output(mut c: Command) -> Result<String> {
    let out = c
        .output()
        .with_context(|| format!("running {}", c.get_program().to_string_lossy()))?;
    if !out.status.success() {
        bail!(
            "{} {} failed: {}",
            c.get_program().to_string_lossy(),
            c.get_args().next().unwrap_or_default().to_string_lossy(),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn on_path(name: &str) -> Option<PathBuf> {
    find_on(&std::env::var_os("PATH")?, name)
}

/// The first executable `name` in the directories of a PATH-style list.
fn find_on(path: &OsStr, name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    std::env::split_paths(path)
        .map(|d| d.join(name))
        .find(|p| fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0))
}

/// `session:window` as an exact tmux target, so a name never matches by prefix or pattern.
fn exact(target: &str) -> String {
    match target.split_once(':') {
        Some((s, w)) => format!("={s}:={w}"),
        None => format!("={target}"),
    }
}

// ---------- session records ----------

fn sessions_lock(ctx: &Ctx) -> PathBuf {
    ctx.locks_dir().join("sessions.lock")
}

fn sessions(ctx: &Ctx) -> Result<Sessions> {
    store::with_lock(&sessions_lock(ctx), || {
        store::read_json(&ctx.run_dir().join("sessions.json"))
    })
}

fn update_sessions<R>(ctx: &Ctx, f: impl FnOnce(&mut Sessions) -> Result<R>) -> Result<R> {
    store::with_lock(&sessions_lock(ctx), || {
        let path = ctx.run_dir().join("sessions.json");
        let mut s: Sessions = store::read_json(&path)?;
        let out = f(&mut s)?;
        store::write_json(&path, &s)?;
        Ok(out)
    })
}

fn find_session(ctx: &Ctx, worker: &str) -> Result<Option<SessionRecord>> {
    Ok(sessions(ctx)?.sessions.into_iter().find(|r| r.worker == worker))
}

fn session_of(ctx: &Ctx, w: &Worker) -> Result<SessionRecord> {
    find_session(ctx, &w.id)?
        .with_context(|| format!("{} has no session: start one with `crewhall launch {}`", w.name, w.id))
}

fn worker(ctx: &Ctx, who: &str) -> Result<Worker> {
    let crew = core::load_crew(ctx)?;
    core::find_worker(&crew, who)
        .cloned()
        .with_context(|| format!("no worker {who} in {}", ctx.crew_file().display()))
}

/// `--task`, or the worker's one running or sent-back task.
fn open_task(ctx: &Ctx, w: &Worker, task: Option<&str>) -> Result<Task> {
    let mut tasks = core::load_tasks(ctx)?;
    if let Some(id) = task {
        let t = core::find_task(&mut tasks, id)?;
        if t.worker != w.id {
            bail!("{} belongs to {}, not {}", t.id, t.worker, w.id);
        }
        return Ok(t.clone());
    }
    let mut open: Vec<Task> = tasks
        .tasks
        .into_iter()
        .filter(|t| t.worker == w.id && matches!(t.state, TaskState::Running | TaskState::SentBack))
        .collect();
    match open.len() {
        1 => Ok(open.remove(0)),
        0 => bail!("{} has no open task: assign one first", w.name),
        _ => {
            let ids: Vec<_> = open.iter().map(|t| t.id.as_str()).collect();
            bail!("{} has several open tasks ({}): pass --task", w.name, ids.join(", "))
        }
    }
}

// ---------- launch ----------

pub fn launch(ctx: &Ctx, a: &LaunchArgs) -> Result<()> {
    launch_with(ctx, &Tools::from_env()?, a)
}

pub(crate) fn launch_with(ctx: &Ctx, t: &Tools, a: &LaunchArgs) -> Result<()> {
    let w = worker(ctx, &a.worker)?;
    if w.cli != "claude" {
        bail!(
            "{} runs {}: start it with `crewhall run {} -- <command>`",
            w.name,
            w.cli,
            w.id
        );
    }
    let task = open_task(ctx, &w, a.task.as_deref())?;
    // Two launches of one worker at once must not both find no session and open two windows.
    let lock = ctx.locks_dir().join(format!("launch-{}.lock", w.id));
    store::with_lock(&lock, || start_and_record(ctx, t, &w, &task))
}

/// Refuse a worker that has a session or a window, start one, and record it.
fn start_and_record(ctx: &Ctx, t: &Tools, w: &Worker, task: &Task) -> Result<()> {
    if let Some(r) = find_session(ctx, &w.id)? {
        let at = r.tmux_target.or(r.session_id).unwrap_or_default();
        bail!(
            "{} already has a session ({at}): `crewhall stop {}` first",
            w.name,
            w.id
        );
    }
    let session = report::load_settings(ctx)?.tmux_session;
    let target = format!("{session}:{}", w.id);
    if t.tmux.is_some() && t.tmux_ok(&["has-session", "-t", &format!("={session}")]) {
        let names = t.tmux(&["list-windows", "-t", &format!("={session}"), "-F", "#{window_name}"])?;
        if names.lines().any(|n| n == w.id) {
            bail!(
                "tmux window {target} already exists: close it before launching {}",
                w.name
            );
        }
    }

    let settings = write_settings(ctx, t, w)?;
    let mcp = write_mcp_config(ctx, t, w)?;
    let mut args = vec![
        "--mcp-config".to_string(),
        mcp.to_string_lossy().into_owned(),
        "--name".into(),
        w.name.clone(),
        "--permission-mode".into(),
        "default".into(),
        "--settings".into(),
        settings.to_string_lossy().into_owned(),
        "--append-system-prompt".into(),
        system_prompt(w, task),
    ];
    if let Some(m) = &w.model {
        args.extend(["--model".into(), m.clone()]);
    }
    if let Some(e) = &w.effort {
        args.extend(["--effort".into(), e.clone()]);
    }
    let first = format!(
        "Read `crew/protocol.md` and your brief `{}`, then do the task.",
        task.brief
    );

    let in_tmux = match t.tmux {
        None => Err(anyhow::anyhow!("tmux is not on PATH")),
        Some(_) => start_in_tmux(t, &session, &target, w, task, &args, &first),
    };
    let (tmux_target, session_id) = match in_tmux {
        Ok(()) => {
            println!("{} · {} · tmux window {target}", w.name, task.id);
            (Some(target), None)
        }
        Err(why) => {
            let id = start_background(t, w, task, &args, &first)?;
            println!("{} · {} · background session {id} ({why:#})", w.name, task.id);
            (None, Some(id))
        }
    };
    update_sessions(ctx, |s| {
        s.sessions.retain(|r| r.worker != w.id);
        s.sessions.push(SessionRecord {
            worker: w.id.clone(),
            tmux_target,
            cli: w.cli.clone(),
            worktree: task.worktree.clone(),
            task: Some(task.id.clone()),
            session_id,
            transcript: None,
            started: now(),
        });
        Ok(())
    })
}

/// Open the worker's window running claude directly (no shell to type into), wait for its input line and type
/// the first message. On any failure the window is closed by its exact target so no second session is left behind.
fn start_in_tmux(
    t: &Tools,
    session: &str,
    target: &str,
    w: &Worker,
    task: &Task,
    claude_args: &[String],
    first: &str,
) -> Result<()> {
    let new_session = !t.tmux_ok(&["has-session", "-t", &format!("={session}")]);
    let mut args: Vec<String> = if !new_session {
        vec!["new-window".into(), "-d".into(), "-t".into(), format!("={session}:")]
    } else {
        ["new-session", "-d", "-s", session, "-x", "200", "-y", "50"]
            .map(String::from)
            .to_vec()
    };
    args.extend([
        "-n".into(),
        w.id.clone(),
        "-c".into(),
        task.worktree.clone(),
        "-e".into(),
        format!("CREWHALL_WORKER={}", w.id),
        t.claude.to_string_lossy().into_owned(),
    ]);
    args.extend(claude_args.iter().cloned());
    t.tmux(&args)?;
    if new_session {
        // `new-session -e` sets the variable for the whole session; keep it to this worker's window.
        t.tmux(&["set-environment", "-t", &format!("={session}"), "-u", "CREWHALL_WORKER"])?;
    }
    let typed = type_when_ready(t, target, first, true);
    if typed.is_err() && t.alive(&exact(target)) {
        t.tmux(&["kill-window", "-t", &exact(target)])?;
    }
    typed
}

/// The fallback (D21): a native background session in the task's worktree. No `-w`: the task already has its
/// worktree and branch, and `-w` would create another.
fn start_background(t: &Tools, w: &Worker, task: &Task, claude_args: &[String], first: &str) -> Result<String> {
    let mut args = vec!["--bg".to_string()];
    args.extend(claude_args.iter().cloned());
    args.push(first.to_string());
    let out = t.claude(&args, Some(Path::new(&task.worktree)), Some(&w.id))?;
    out.lines()
        .find_map(|l| l.trim().strip_prefix("backgrounded · "))
        .and_then(|rest| rest.split(" · ").next())
        .map(|id| id.trim().to_string())
        .with_context(|| format!("claude --bg printed no session id: {}", out.trim()))
}

/// `.run/settings/<worker>.json`: the hooks that report this worker's state, and its id for every child process.
fn write_settings(ctx: &Ctx, t: &Tools, w: &Worker) -> Result<PathBuf> {
    let exe = sh_quote(&t.exe.to_string_lossy());
    let mut hooks = serde_json::Map::new();
    for ev in HOOK_EVENTS {
        let mut entry = json!({"hooks": [{"type": "command", "command": format!("{exe} hook {ev}")}]});
        if TOOL_EVENTS.contains(&ev) {
            entry["matcher"] = json!("*");
        }
        hooks.insert(ev.to_string(), json!([entry]));
    }
    let path = ctx.run_dir().join("settings").join(format!("{}.json", w.id));
    // The crew's own commands are guarded by the hook and spend no tokens; asking the owner for each would only
    // stall the worker. Everything else follows the mode (D2).
    let bin = t.exe.to_string_lossy();
    let permissions = json!({"allow": ["Bash(crewhall:*)", format!("Bash({bin}:*)"), "mcp__crewhall"]});
    store::write_json(
        &path,
        &json!({"env": {"CREWHALL_WORKER": w.id}, "hooks": hooks, "permissions": permissions}),
    )?;
    Ok(path)
}

/// The crew's MCP server for one worker, so it can ask who owns a file or what was decided without reading long
/// files, whether or not the plugin is installed (D6).
fn write_mcp_config(ctx: &Ctx, t: &Tools, w: &Worker) -> Result<PathBuf> {
    let path = ctx.run_dir().join("settings").join(format!("{}-mcp.json", w.id));
    let server = json!({"command": t.exe.to_string_lossy(), "args": ["mcp"], "env": {"CREWHALL_WORKER": w.id}});
    store::write_json(&path, &json!({"mcpServers": {"crewhall": server}}))?;
    Ok(path)
}

pub(crate) fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// The worker skill without its frontmatter, and who this session is.
fn system_prompt(w: &Worker, task: &Task) -> String {
    let body = WORKER_SKILL
        .strip_prefix("---\n")
        .and_then(|rest| rest.split_once("\n---\n"))
        .map(|(_, body)| body)
        .unwrap_or(WORKER_SKILL);
    format!(
        "{}\n\nYou are {} (worker id {}), on task {} with the brief {}.\n",
        body.trim(),
        w.name,
        w.id,
        task.id,
        task.brief
    )
}

// ---------- the screen ----------

#[derive(Debug, PartialEq)]
enum Screen {
    /// Nothing to act on yet (still drawing, or not Claude Code's screen).
    Starting,
    /// The input line sits between its two rules and no dialog covers it.
    Ready,
    /// The folder trust dialog; `on_yes` when the cursor is on the option that trusts the folder.
    Trust { on_yes: bool },
    /// Any other menu or popup.
    Dialog,
}

/// The text after a `❯` that starts a line: a menu cursor, a past prompt or the input line.
fn cursor(line: &str) -> Option<&str> {
    line.trim_start().strip_prefix('❯').map(str::trim)
}

/// A separator line: the rules above and below the input box, and above a dialog that takes its place.
fn is_rule(line: &str) -> bool {
    line.trim_start().starts_with("──")
}

fn classify(screen: &str) -> Screen {
    let lines: Vec<&str> = screen.lines().collect();
    if screen.contains("Yes, I trust this folder") || screen.contains("Quick safety check") {
        let on_yes = lines.iter().filter_map(|l| cursor(l)).any(|c| c.contains("trust"));
        return Screen::Trust { on_yes };
    }
    let numbered = |c: &str| {
        c.split_once('.')
            .is_some_and(|(n, _)| !n.is_empty() && n.chars().all(|d| d.is_ascii_digit()))
    };
    if screen.contains("Enter to confirm")
        || screen.contains("Esc to cancel")
        || lines.iter().filter_map(|l| cursor(l)).any(numbered)
    {
        return Screen::Dialog;
    }
    let input = (1..lines.len())
        .any(|i| cursor(lines[i]).is_some() && is_rule(lines[i - 1]) && lines[i + 1..].iter().any(|l| is_rule(l)));
    if input { Screen::Ready } else { Screen::Starting }
}

/// Wait for the input line, clear it (End, Ctrl+U: a greyed suggestion is not typed text), check again, then type
/// `text` literally and press Enter. With `answer`, the trust dialog is answered "trust" and other popups are
/// closed with Escape; without it (a running session) a dialog is left for a person.
fn type_when_ready(t: &Tools, target: &str, text: &str, answer: bool) -> Result<()> {
    let ex = exact(target);
    let deadline = Instant::now() + t.ready;
    loop {
        if Instant::now() >= deadline {
            bail!(
                "{target} showed no free input line within {} s (a dialog may be open: `crewhall peek`)",
                t.ready.as_secs()
            );
        }
        let screen = t.screen(&ex).with_context(|| format!("window {target} closed"))?;
        match classify(&screen) {
            Screen::Trust { on_yes } if answer => t.keys(&ex, if on_yes { "Enter" } else { "Down" })?,
            Screen::Dialog if answer => t.keys(&ex, "Escape")?,
            Screen::Ready => {
                t.keys(&ex, "End")?;
                t.keys(&ex, "C-u")?;
                if classify(&t.screen(&ex)?) == Screen::Ready {
                    t.tmux(&["send-keys", "-t", &ex, "-l", "--", text])?;
                    sleep(t.poll);
                    return t.keys(&ex, "Enter");
                }
            }
            _ => sleep(t.poll),
        }
    }
}

fn is_shell(command: &str) -> bool {
    let c = command.trim().trim_start_matches('-');
    let base = c.rsplit('/').next().unwrap_or(c);
    SHELLS.contains(&base)
}

// ---------- say, peek, stop, grid ----------

pub fn stop(ctx: &Ctx, worker: &str) -> Result<()> {
    stop_with(ctx, &Tools::from_env()?, worker)
}

pub(crate) fn stop_with(ctx: &Ctx, t: &Tools, who: &str) -> Result<()> {
    let w = worker(ctx, who)?;
    let r = session_of(ctx, &w)?;
    match (&r.tmux_target, &r.session_id) {
        (Some(target), _) => {
            t.tmux_program()?;
            if t.alive(&exact(target)) {
                t.tmux(&["kill-window", "-t", &exact(target)])?;
                println!("{}: closed {target}; worktree and branch kept", w.name);
            } else {
                println!("{}: {target} was already closed", w.name);
            }
        }
        (None, Some(id)) => {
            t.claude(&["stop", id.as_str()], None, None)?;
            println!("{}: stopped background session {id}; worktree and branch kept", w.name);
        }
        (None, None) => println!("{}: the record named no session", w.name),
    }
    update_sessions(ctx, |s| {
        s.sessions.retain(|x| x.worker != w.id);
        Ok(())
    })
}

pub fn say(ctx: &Ctx, worker: &str, text: &str) -> Result<()> {
    send(ctx, worker, text)?;
    println!("sent to {worker}");
    Ok(())
}

/// Type `text` into a worker's session once its input line is ready.
pub fn send(ctx: &Ctx, worker: &str, text: &str) -> Result<()> {
    send_with(ctx, &Tools::from_env()?, worker, text)
}

pub(crate) fn send_with(ctx: &Ctx, t: &Tools, who: &str, text: &str) -> Result<()> {
    let w = worker(ctx, who)?;
    let r = session_of(ctx, &w)?;
    let Some(target) = r.tmux_target else {
        let id = r.session_id.unwrap_or_default();
        bail!(
            "not sent: {} runs as background session {id}, and Claude Code has no command to message one; \
             open it with `claude attach {id}`",
            w.name
        );
    };
    let cmd = t
        .tmux(&[
            "display-message",
            "-p",
            "-t",
            &exact(&target),
            "#{pane_current_command}",
        ])
        .with_context(|| format!("not sent: window {target} is gone"))?;
    if is_shell(&cmd) {
        bail!(
            "not sent: {target} runs a bare shell ({}), not a session; `crewhall stop {}` and launch again",
            cmd.trim(),
            w.id
        );
    }
    type_when_ready(t, &target, text, false).map_err(|e| e.context("not sent"))
}

pub fn peek(ctx: &Ctx, worker: &str, lines: usize) -> Result<()> {
    println!("{}", capture(ctx, worker, lines)?);
    Ok(())
}

/// The last `lines` lines of a worker's screen (tmux) or log (background session).
pub fn capture(ctx: &Ctx, worker: &str, lines: usize) -> Result<String> {
    capture_with(ctx, &Tools::from_env()?, worker, lines)
}

pub(crate) fn capture_with(ctx: &Ctx, t: &Tools, who: &str, lines: usize) -> Result<String> {
    let w = worker(ctx, who)?;
    let r = session_of(ctx, &w)?;
    let text = match (&r.tmux_target, &r.session_id) {
        (Some(target), _) => t.tmux(&["capture-pane", "-p", "-t", &exact(target), "-S", &format!("-{lines}")])?,
        (None, Some(id)) => strip_ansi(&t.claude(&["logs", id.as_str()], None, None)?),
        (None, None) => bail!("{}: the record names no session", w.name),
    };
    let all: Vec<&str> = text.trim_end().lines().collect();
    Ok(all[all.len().saturating_sub(lines)..].join("\n"))
}

/// Answer the permission dialog on a worker's tmux window: allow sends `1` (Yes), deny sends Escape. Refused, with
/// no key sent, unless the visible screen shows a permission dialog; fails when the dialog is still there after.
pub fn answer_permission(ctx: &Ctx, worker: &str, allow: bool) -> Result<()> {
    answer_permission_with(ctx, &Tools::from_env()?, worker, allow)
}

pub(crate) fn answer_permission_with(ctx: &Ctx, t: &Tools, who: &str, allow: bool) -> Result<()> {
    let w = worker(ctx, who)?;
    let r = session_of(ctx, &w)?;
    let Some(target) = r.tmux_target else {
        let id = r.session_id.unwrap_or_default();
        bail!(
            "not answered: {} runs as background session {id}; answer it with `claude attach {id}`",
            w.name
        );
    };
    let ex = exact(&target);
    let screen = t
        .screen(&ex)
        .with_context(|| format!("not answered: window {target} is gone"))?;
    let Some(question) = permission_question(&screen) else {
        bail!("not answered: {target} shows no permission dialog");
    };
    // Answer only the dialog that was read: another one may have taken its place meanwhile.
    if permission_question(&t.screen(&ex)?).as_ref() != Some(&question) {
        bail!(
            "not answered: the dialog changed; look again with `crewhall peek {}`",
            w.id
        );
    }
    let key = if allow { "1" } else { "Escape" };
    t.keys(&ex, key)?;
    if permission_question(&t.screen(&ex)?).is_some() {
        bail!(
            "{target} still shows a permission dialog after {key}: look with `crewhall peek {}`",
            w.id
        );
    }
    Ok(())
}

/// Claude Code's permission dialog: a dialog that asks to run, edit, create or allow something, in the dialog area
/// only (the lines after the last separator, or the last 15 without one), so a question in the conversation above
/// never counts. A numbered `1. Yes` list alone is not enough: other popups (the auto-mode tip) have one too, and
/// answering them is not answering a permission. Returns what is asked: the area's lines up to the question.
fn permission_question(screen: &str) -> Option<String> {
    static ASK: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"Do you want to (proceed|make this edit|create|allow|delete|overwrite)")
            .expect("valid pattern")
    });
    let mut lines: Vec<&str> = screen.lines().collect();
    // A real dialog sits between two rules: the closing one at the bottom of the screen does not start an area.
    while lines.last().is_some_and(|l| l.trim().is_empty() || is_rule(l)) {
        lines.pop();
    }
    let from = match lines.iter().rposition(|l| is_rule(l)) {
        Some(i) => i + 1,
        None => lines.len().saturating_sub(15),
    };
    let area = &lines[from..];
    if classify(&area.join("\n")) != Screen::Dialog {
        return None;
    }
    let at = area.iter().position(|l| ASK.is_match(l))?;
    let asked: Vec<&str> = area[..=at].iter().map(|l| l.trim()).filter(|l| !l.is_empty()).collect();
    Some(asked.join("\n"))
}

/// `claude logs` is the raw terminal stream: drop escape sequences and carriage returns.
fn strip_ansi(s: &str) -> String {
    let re = regex::Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b[@-_]")
        .expect("valid pattern");
    re.replace_all(s, "").replace('\r', "")
}

// ---------- grid ----------

/// The Conclave Obsidian colours of `web/app.css`, as tmux takes them.
const HAIRLINE: &str = "#2e2a26";
const HAIR2: &str = "#4a443d";
const SURFACE: &str = "#1a1816";
const MUTED: &str = "#a69d90";
const GOLD: &str = "#c9a96e";
const WAITING: &str = "#e8a066";
/// The worker colours `--a1` to `--a8`, by slot.
const AGENT: [&str; 8] = [
    "#d8bf8a", "#9cc0a6", "#dc9e90", "#8db7bf", "#e0b25c", "#bda6c8", "#d6d0c4", "#cc8f63",
];
/// How often tmux runs `grid --refresh` for the status line and the pane titles, in seconds.
const REFRESH_SECS: &str = "5";

/// How `grid --open` opens a terminal window, chosen from a [`Desktop`].
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Terminal {
    /// WSL: a new Windows Terminal window running tmux in this distro.
    Wt { program: PathBuf, distro: String },
    /// macOS: Terminal, told through AppleScript.
    Osascript(PathBuf),
    /// A Linux terminal and the flag that comes before the command it runs.
    Run { program: PathBuf, flag: &'static str },
}

/// What the terminal is chosen from; read from the environment only in [`Tools::from_env`].
pub(crate) struct Desktop {
    /// `TERM_PROGRAM=vscode`: VS Code's own terminal, where the owner attaches by hand.
    pub(crate) vscode: bool,
    /// `WSL_DISTRO_NAME`.
    pub(crate) wsl_distro: Option<String>,
    pub(crate) macos: bool,
    pub(crate) path: std::ffi::OsString,
}

/// Linux terminals in the order they are tried, each with the flag before the command.
const LINUX_TERMINALS: [(&str, &str); 4] = [
    ("x-terminal-emulator", "-e"),
    ("gnome-terminal", "--"),
    ("konsole", "-e"),
    ("xterm", "-e"),
];

pub(crate) fn choose_terminal(d: &Desktop) -> Option<Terminal> {
    if d.vscode {
        return None;
    }
    if let Some(distro) = &d.wsl_distro
        && let Some(program) = find_on(&d.path, "wt.exe")
    {
        return Some(Terminal::Wt {
            program,
            distro: distro.clone(),
        });
    }
    if d.macos {
        return find_on(&d.path, "osascript").map(Terminal::Osascript);
    }
    LINUX_TERMINALS
        .iter()
        .find_map(|&(name, flag)| find_on(&d.path, name).map(|program| Terminal::Run { program, flag }))
}

pub fn grid(ctx: &Ctx, open: bool, refresh: bool) -> Result<()> {
    let t = Tools::from_env()?;
    if refresh {
        return refresh_to(ctx, &t, &mut std::io::stdout());
    }
    grid_to(ctx, &t, open, &mut std::io::stdout())
}

/// A `grid` window with one tiled pane per worker window. Each pane attaches a view session grouped with the
/// worker's session, showing that window, so the worker windows themselves are never moved or closed. With
/// `open`, a new terminal window is attached to it, or the one command to attach is printed when there is none.
fn grid_to(ctx: &Ctx, t: &Tools, open: bool, out: &mut dyn Write) -> Result<()> {
    let tmux = t.tmux_program()?.to_string_lossy().into_owned();
    let session = report::load_settings(ctx)?.tmux_session;
    let windows: Vec<(String, String)> = sessions(ctx)?
        .sessions
        .into_iter()
        .filter_map(|r| r.tmux_target.map(|target| (r.worker, target)))
        .filter(|(_, target)| t.alive(&exact(target)))
        .collect();
    if windows.is_empty() {
        bail!("no worker windows to show: launch a worker first");
    }
    let grid = exact(&format!("{session}:grid"));
    if t.alive(&grid) {
        t.tmux(&["kill-window", "-t", &grid])?;
    }
    for (i, (worker, target)) in windows.iter().enumerate() {
        let (s, win) = target.split_once(':').context("a tmux target is session:window")?;
        let view = format!("{s}-view-{win}");
        if !t.tmux_ok(&["has-session", "-t", &format!("={view}")]) {
            t.tmux(&["new-session", "-d", "-s", &view, "-t", &format!("={s}")])?;
            // `set-option -t` takes a pane target: tmux 3.4 finds `=name:` but not `=name`.
            t.tmux(&["set-option", "-t", &format!("={view}:"), "status", "off"])?;
        }
        t.tmux(&["select-window", "-t", &exact(&format!("{view}:{win}"))])?;
        let into = format!("={session}:");
        let head = if i == 0 {
            vec!["new-window", "-d", "-t", &into, "-n", "grid"]
        } else {
            vec!["split-window", "-t", &grid]
        };
        let view_target = format!("={view}");
        let attach = ["env", "-u", "TMUX", &tmux, "attach", "-t", &view_target];
        let pane = t.tmux(&[&head[..], &["-P", "-F", "#{pane_id}"], &attach[..]].concat())?;
        if i > 0 {
            t.tmux(&["select-layout", "-t", &grid, "tiled"])?;
        }
        t.tmux(&["set-option", "-p", "-t", pane.trim(), "@crewhall_worker", worker])?;
    }
    style_grid(ctx, t, &session, &grid)?;
    paint(ctx, t, &grid)?;
    if !open {
        writeln!(out, "grid ready: tmux attach -t {session}, window grid")?;
        return Ok(());
    }
    let Some(term) = &t.terminal else {
        // Quoted: zsh would read an unquoted word that starts with `=` as a command's path.
        writeln!(out, "tmux attach -t {}", sh_quote(&format!("={session}:grid")))?;
        return Ok(());
    };
    let mut c = open_command(term, Path::new(&tmux), &session);
    c.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .env_remove("TMUX");
    let program = c.get_program().to_string_lossy().into_owned();
    // Not waited for: xterm and konsole run until their window closes.
    c.spawn().with_context(|| format!("starting {program}"))?;
    writeln!(out, "grid opened in a new {program} window")?;
    Ok(())
}

/// The command that opens a terminal window attached to the grid. No login shell reads the target: `wsl.exe
/// --exec` runs tmux directly, and Terminal's shell gets it quoted.
fn open_command(term: &Terminal, tmux: &Path, session: &str) -> Command {
    let tmux = tmux.to_string_lossy();
    let target = format!("={session}:grid");
    match term {
        Terminal::Wt { program, distro } => command(
            program,
            &[
                "-w", "new", "wsl.exe", "-d", distro, "--exec", &tmux, "attach", "-t", &target,
            ],
        ),
        Terminal::Osascript(program) => {
            let line = format!("{} attach -t {}", sh_quote(&tmux), sh_quote(&target));
            let quoted = line.replace('\\', r"\\").replace('"', "\\\"");
            let run = format!("tell application \"Terminal\" to do script \"{quoted}\"");
            command(
                program,
                &["-e", run.as_str(), "-e", "tell application \"Terminal\" to activate"],
            )
        }
        Terminal::Run { program, flag } => command(program, &[flag, &*tmux, "attach", "-t", &target]),
    }
}

/// Chain tmux commands with `;` so one tmux process runs them all.
fn chain(commands: Vec<Vec<String>>) -> Vec<String> {
    commands.join(&";".to_string())
}

/// Pane titles on the top border in the worker's colour, borders in the hairline colour (a waiting worker's in
/// the waiting colour), and the crew's status line, which tmux refreshes by running `grid --refresh`. The status
/// line belongs to the tmux session, so the worker windows show it too.
fn style_grid(ctx: &Ctx, t: &Tools, session: &str, grid: &str) -> Result<()> {
    let job = format!(
        "cd {} && {} grid --refresh",
        sh_quote(&ctx.root.to_string_lossy()),
        sh_quote(&t.exe.to_string_lossy())
    );
    let status = format!(
        "#[align=left,fg={GOLD}] ◆ Crewhall #({job})#[fg={HAIR2}] │ #[fg={MUTED}]click a pane or Ctrl-b + arrow to move · Ctrl-b z to zoom one"
    );
    let border = "fg=#{@crewhall_border}".to_string();
    let s = format!("={session}:");
    let set = |scope: &[&str], target: &str, name: &str, value: String| {
        let mut c = vec!["set-option".to_string()];
        c.extend(scope.iter().map(|a| a.to_string()));
        c.extend(["-t".into(), target.into(), name.into(), value]);
        c
    };
    t.tmux(&chain(vec![
        set(&["-w"], grid, "pane-border-status", "top".into()),
        set(
            &["-w"],
            grid,
            "pane-border-format",
            "#[fg=#{@crewhall_fg}] #{@crewhall_title} #[default]".into(),
        ),
        set(&["-w"], grid, "pane-border-style", border.clone()),
        set(&["-w"], grid, "pane-active-border-style", border),
        set(&[], &s, "status-style", format!("bg={SURFACE},fg={MUTED}")),
        set(&[], &s, "status-interval", REFRESH_SECS.into()),
        set(&[], &s, "status-format[0]", status),
    ]))?;
    Ok(())
}

/// Each grid pane's title (`<slot> <Name> · <task> · <state>`) and colours, from the crew's files, in one tmux call.
fn paint(ctx: &Ctx, t: &Tools, grid: &str) -> Result<()> {
    let panes = t.tmux(&["list-panes", "-t", grid, "-F", "#{pane_id} #{@crewhall_worker}"])?;
    let crew = core::load_crew(ctx)?;
    let tasks = core::load_tasks(ctx)?;
    let mut sets = vec![];
    for (pane, id) in panes.lines().filter_map(|l| l.trim().split_once(' ')) {
        let Some(slot) = crew.workers.iter().position(|w| w.id == id) else {
            continue;
        };
        let w = &crew.workers[slot];
        let task = tasks
            .tasks
            .iter()
            .find(|t| t.worker == w.id && t.state != TaskState::Merged)
            .map_or("no task", |t| t.id.as_str());
        let state = core::read_state(ctx, &w.id)?.map(|s| s.state);
        let word = match state {
            Some(RunState::Busy) => "working",
            Some(RunState::Waiting) => "waiting",
            Some(RunState::Idle) => "idle",
            Some(RunState::Limit) => "usage limit",
            Some(RunState::Stopped) => "stopped",
            None => "unknown",
        };
        let border = if state == Some(RunState::Waiting) {
            WAITING
        } else {
            HAIRLINE
        };
        let title = format!("{} {} · {task} · {word}", slot + 1, w.name);
        for (name, value) in [
            ("@crewhall_title", title.as_str()),
            ("@crewhall_fg", AGENT[slot % AGENT.len()]),
            ("@crewhall_border", border),
        ] {
            sets.push(["set-option", "-p", "-t", pane, name, value].map(String::from).to_vec());
        }
    }
    if !sets.is_empty() {
        t.tmux(&chain(sets))?;
    }
    Ok(())
}

/// What tmux runs for the status line: repaint the grid's panes and print the crew summary on one line (who
/// decides, waiting workers, and the task counts from `crewhall status`), styled for tmux.
fn refresh_to(ctx: &Ctx, t: &Tools, out: &mut dyn Write) -> Result<()> {
    let settings = report::load_settings(ctx)?;
    let grid = exact(&format!("{}:grid", settings.tmux_session));
    if t.tmux.is_some() && t.alive(&grid) {
        paint(ctx, t, &grid)?;
    }
    let mode = if serde_json::to_value(settings.mode)? == "ask" {
        "ask me"
    } else {
        "founder"
    };
    let mut waiting = 0;
    for w in core::load_crew(ctx)?.workers {
        if core::read_state(ctx, &w.id)?.is_some_and(|s| s.state == RunState::Waiting) {
            waiting += 1;
        }
    }
    let status = crate::status::render(ctx)?;
    let tasks = status
        .lines()
        .find_map(|l| l.strip_prefix("tasks: "))
        .unwrap_or("no tasks");
    let wait_fg = if waiting > 0 { WAITING } else { MUTED };
    writeln!(
        out,
        "#[fg={GOLD}]{mode}#[fg={HAIR2}] │ #[fg={wait_fg}]{waiting} waiting#[fg={HAIR2}] │ #[fg={MUTED}]{tasks}"
    )?;
    Ok(())
}

// ---------- run another CLI ----------

/// Returns the wrapped command's exit code.
pub fn run(ctx: &Ctx, who: &str, command: &[String]) -> Result<i32> {
    run_to(ctx, who, command, &mut std::io::stdout())
}

/// Echo the child's output to `out` while it can be written; a reader that went away (EPIPE) ends only the echo. The
/// child is always read to its end and waited for, and the worker's final state written.
fn run_to(ctx: &Ctx, who: &str, command: &[String], out: &mut dyn Write) -> Result<i32> {
    let w = worker(ctx, who)?;
    let task = open_task(ctx, &w, None)?;
    let (program, args) = command.split_first().context("no command to run")?;
    // The arguments run as they are (never through a shell), so they are judged quoted.
    crate::guards::refuse_owner_only(ctx, &crate::guards::shell_line(command), Path::new(&task.worktree))?;
    let log_path = ctx.run_dir().join("logs").join(format!("{}.log", w.id));
    fs::create_dir_all(log_path.parent().expect("logs dir"))?;
    let mut log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .with_context(|| format!("opening {}", log_path.display()))?;

    let (mut reader, writer) = std::io::pipe()?;
    let mut c = Command::new(program);
    c.args(args)
        .current_dir(&task.worktree)
        .env("CREWHALL_WORKER", &w.id)
        .stdout(writer.try_clone()?)
        .stderr(writer);
    core::write_state(ctx, &w.id, RunState::Busy, "run", None)?;
    let spawned = c.spawn();
    // The parent's copies of the pipe's write end must close, or the read below never ends.
    drop(c);
    let mut child = match spawned {
        Ok(child) => child,
        Err(e) => {
            core::write_state(ctx, &w.id, RunState::Stopped, "run", None)?;
            return Err(e).with_context(|| format!("starting {program}"));
        }
    };
    let mut buf = [0u8; 8192];
    let mut echo = true;
    let mut failed = None;
    loop {
        let n = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                failed = Some(anyhow::Error::from(e).context("reading the command's output"));
                break;
            }
        };
        if echo && out.write_all(&buf[..n]).and_then(|()| out.flush()).is_err() {
            echo = false;
        }
        if failed.is_none()
            && let Err(e) = log.write_all(&buf[..n])
        {
            failed = Some(anyhow::Error::from(e).context(format!("writing {}", log_path.display())));
        }
    }
    // A child still writing gets EPIPE rather than blocking on a pipe nobody reads.
    drop(reader);
    let code = child.wait().map(|s| s.code().unwrap_or(1));
    let state = if matches!(code, Ok(0)) {
        RunState::Idle
    } else {
        RunState::Stopped
    };
    core::write_state(ctx, &w.id, state, "run", None)?;
    if let Some(e) = failed {
        return Err(e);
    }
    Ok(code?)
}

#[cfg(test)]
pub(crate) mod testing {
    //! Fake tmux and claude programs for tests here and in `web`, so no test reaches a real session.
    use super::*;
    use crate::core::testing::Env;

    pub(crate) struct Fake {
        pub(crate) dir: PathBuf,
        pub(crate) tmux: PathBuf,
        pub(crate) claude: PathBuf,
    }

    /// Fake tmux: logs each call (NUL-separated args) to calls/NNNN; `has-session` succeeds when `session` exists;
    /// `list-windows` prints `windows`; `display-message` fails without `alive`, and otherwise prints the target's
    /// names when asked for them (every window is live) or else `alive`; `capture-pane` prints
    /// screens/1, screens/2, ... (the last one repeats) or fails when `dead` exists; `new-window -P` and
    /// `split-window -P` print `%<call number>` as the new pane's id; `list-panes` prints `panes`. Fake claude logs
    /// its cwd, args and CREWHALL_WORKER, and prints what `--bg` and `logs` print.
    pub(crate) fn fake(e: &Env, screens: &[&str]) -> Fake {
        let dir = e.ctx.root.parent().unwrap().join("fake");
        fs::create_dir_all(dir.join("calls")).unwrap();
        fs::create_dir_all(dir.join("screens")).unwrap();
        for (i, s) in screens.iter().enumerate() {
            fs::write(dir.join("screens").join((i + 1).to_string()), s).unwrap();
        }
        let d = dir.display();
        let tmux = dir.join("tmux");
        script(
            &tmux,
            &format!(
                r#"#!/bin/sh
d='{d}'
n=$(ls "$d/calls" | wc -l | tr -d " ")
printf '%s\0' "$@" > "$d/calls/$(printf %04d "$n")"
case "$1" in
  has-session) [ -e "$d/session" ] || exit 1 ;;
  list-windows) [ -e "$d/windows" ] && cat "$d/windows" ;;
  display-message)
    [ -e "$d/alive" ] || exit 1
    if [ "$5" = '#{{session_name}}:#{{window_name}}' ]; then printf '%s\n' "$4" | tr -d '='; else cat "$d/alive"; fi ;;
  new-window|split-window) case " $* " in *" -P "*) echo "%$n" ;; esac ;;
  list-panes) [ -e "$d/panes" ] && cat "$d/panes" ;;
  capture-pane)
    [ -e "$d/dead" ] && exit 1
    i=$(cat "$d/cap" 2>/dev/null || echo 0); i=$((i+1)); echo "$i" > "$d/cap"
    [ -e "$d/screens/$i" ] || i=$(ls "$d/screens" | sort -n | tail -1)
    cat "$d/screens/$i" ;;
esac
exit 0
"#
            ),
        );
        let claude = dir.join("claude");
        script(
            &claude,
            &format!(
                r#"#!/bin/sh
d='{d}'
pwd > "$d/claude.pwd"
printf '%s\0' "$@" > "$d/claude.args"
printf '%s' "$CREWHALL_WORKER" > "$d/claude.env"
case "$1" in
  --bg) echo 'Starting background service…'; echo 'backgrounded · abc12345 · Eve' ;;
  logs) printf '\033[1mold\033[0m\nfirst\r\nsecond\n' ;;
esac
exit 0
"#
            ),
        );
        Fake { dir, tmux, claude }
    }

    /// Written by a child `sh`, never through a file this process holds open: a test thread forking meanwhile
    /// would carry the open file into its child, and running the script would then fail with "Text file busy".
    fn script(path: &Path, body: &str) {
        let mut sh = Command::new("sh")
            .arg("-c")
            .arg(r#"cat > "$0" && chmod 755 "$0""#)
            .arg(path)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        sh.stdin.take().unwrap().write_all(body.as_bytes()).unwrap();
        assert!(sh.wait().unwrap().success(), "writing {}", path.display());
    }

    /// Tools whose programs do not exist: every tmux or claude call fails, and nothing real is ever started.
    pub(crate) fn no_tools() -> Tools {
        Tools {
            tmux: Some(PathBuf::from("/nonexistent/tmux")),
            claude: PathBuf::from("/nonexistent/claude"),
            exe: PathBuf::from("/nonexistent/crewhall"),
            ready: Duration::from_millis(50),
            poll: Duration::from_millis(5),
            terminal: None,
        }
    }

    impl Fake {
        pub(crate) fn tools(&self, with_tmux: bool) -> Tools {
            Tools {
                tmux: with_tmux.then(|| self.tmux.clone()),
                claude: self.claude.clone(),
                exe: PathBuf::from("/opt/crew hall/crewhall"),
                ready: Duration::from_secs(2),
                poll: Duration::from_millis(5),
                terminal: None,
            }
        }
        pub(crate) fn touch(&self, name: &str, body: &str) {
            fs::write(self.dir.join(name), body).unwrap();
        }
        /// A fake terminal program that records its arguments in `term.args` and exits.
        pub(crate) fn terminal(&self) -> PathBuf {
            let path = self.dir.join("term");
            let d = self.dir.display();
            let body =
                format!("#!/bin/sh\nprintf '%s\\0' \"$@\" > '{d}/term.tmp' && mv '{d}/term.tmp' '{d}/term.args'\n");
            script(&path, &body);
            path
        }
        /// The fake terminal's arguments once it has run (it is not waited for), cleared for the next run.
        pub(crate) fn terminal_args(&self) -> Vec<String> {
            let p = self.dir.join("term.args");
            let start = Instant::now();
            while !p.exists() && start.elapsed() < Duration::from_secs(5) {
                sleep(Duration::from_millis(10));
            }
            let args = nul_split(&fs::read_to_string(&p).unwrap());
            fs::remove_file(&p).unwrap();
            args
        }
        pub(crate) fn calls(&self) -> Vec<Vec<String>> {
            let mut names: Vec<_> = fs::read_dir(self.dir.join("calls"))
                .unwrap()
                .map(|e| e.unwrap().path())
                .collect();
            names.sort();
            names
                .iter()
                .map(|p| nul_split(&fs::read_to_string(p).unwrap()))
                .collect()
        }
        /// The keys sent, in order: a key name, or `text:<typed text>` for `send-keys -l`.
        pub(crate) fn keys(&self) -> Vec<String> {
            self.calls()
                .into_iter()
                .filter(|c| c[0] == "send-keys")
                .map(|c| {
                    let last = c.last().unwrap().clone();
                    if c.iter().any(|a| a == "-l") {
                        format!("text:{last}")
                    } else {
                        last
                    }
                })
                .collect()
        }
        pub(crate) fn claude_args(&self) -> Vec<String> {
            nul_split(&fs::read_to_string(self.dir.join("claude.args")).unwrap())
        }
        pub(crate) fn read(&self, name: &str) -> String {
            fs::read_to_string(self.dir.join(name)).unwrap()
        }
    }

    fn nul_split(s: &str) -> Vec<String> {
        s.split('\0').filter(|a| !a.is_empty()).map(String::from).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{Fake, fake};
    use super::*;
    use crate::core::testing::{Env, add_worker, env};
    use crate::core::{self, load_crew, save_crew, update_tasks};
    use crate::ctx::now;
    use crate::model::{RunState, SessionRecord, Task, TaskState};
    use std::fs;
    use std::path::Path;

    // Screens based on what Claude Code 2.1.332 drew in phase 0 run 12 (rules shortened; the `? for shortcuts`
    // footer of SUGGESTION and the bare shell prompt were not observed there).
    const TRUST_NO: &str = "────────────────────────────────────────
 Accessing workspace:
 /tmp/x
 Quick safety check: Is this a project you created or one you trust?
 Claude Code'll be able to read, edit, and execute files here.
 ❯ No, exit
   Yes, I trust this folder
 Enter to confirm · Esc to cancel
";
    const TRUST_YES: &str = "────────────────────────────────────────
 Quick safety check: Is this a project you created or one you trust?
   No, exit
 ❯ Yes, I trust this folder
 Enter to confirm · Esc to cancel
";
    const POPUP: &str = "✻ Crunched for 1s · done 3:41 AM
────────────────────────────────────────
  Teach auto mode about your environment?
  ❯ 1. Yes
    2. Not now
    3. Don't show again
  Enter to confirm · Esc to cancel
──────────────────────────────── p0tmux ─
❯
────────────────────────────────────────
  ⏵⏵ auto mode on (shift+tab to cycle)
";
    const SUGGESTION: &str = " ▐▛███▛█   Claude Code v2.1.332
▝▜██████▀  Haiku 5.5 · Claude Ultra

──────────────────────────────── p0tmux ─
❯ Try \"refactor <filepath>\"
────────────────────────────────────────
  ? for shortcuts
";
    const HISTORY: &str = "❯ Reply with exactly the word TMUXOK and nothing else.
● TMUXOK
──────────────────────────────── p0tmux ─
❯
────────────────────────────────────────
";
    const PERMISSION: &str = " Bash command
 Do you want to proceed?
 ❯ 1. Yes
   4. No
 Esc to cancel · Tab to amend
";
    const STARTING: &str = " ▐▛███▛█   Claude Code v2.1.332\n";
    const SHELL_PROMPT: &str = "~/projects/x ❯ \n";

    fn after<'a>(args: &'a [String], flag: &str) -> &'a str {
        let i = args
            .iter()
            .position(|a| a == flag)
            .unwrap_or_else(|| panic!("no {flag} in {args:?}"));
        &args[i + 1]
    }

    /// Worker Eve (model opus, effort high) with task R5 running in its own worktree folder.
    fn eve(e: &Env) -> Task {
        add_worker(&e.ctx, "Eve");
        let mut crew = load_crew(&e.ctx).unwrap();
        crew.workers[0].model = Some("opus".into());
        crew.workers[0].effort = Some("high".into());
        save_crew(&e.ctx, &crew).unwrap();
        add_task(e, "R5")
    }

    fn add_task(e: &Env, id: &str) -> Task {
        let wt = e.ctx.worktrees_dir().join(format!("eve-{}", id.to_lowercase()));
        fs::create_dir_all(&wt).unwrap();
        let t = Task {
            id: id.into(),
            title: "launch".into(),
            worker: "eve".into(),
            branch: format!("feat/{}-launch", id.to_lowercase()),
            worktree: wt.canonicalize().unwrap().to_string_lossy().into_owned(),
            brief: format!("crew/briefs/{}-launch.md", id.to_lowercase()),
            state: TaskState::Running,
            sha: None,
            created: now(),
            updated: now(),
        };
        update_tasks(&e.ctx, |ts| {
            ts.tasks.push(t.clone());
            Ok(())
        })
        .unwrap();
        t
    }

    fn record(e: &Env, target: Option<&str>, session_id: Option<&str>) {
        update_sessions(&e.ctx, |s| {
            s.sessions.push(SessionRecord {
                worker: "eve".into(),
                tmux_target: target.map(String::from),
                cli: "claude".into(),
                worktree: "/tmp/wt".into(),
                task: Some("R5".into()),
                session_id: session_id.map(String::from),
                transcript: None,
                started: now(),
            });
            Ok(())
        })
        .unwrap();
    }

    fn args(worker: &str) -> LaunchArgs {
        LaunchArgs {
            worker: worker.into(),
            task: None,
        }
    }

    const FIRST: &str = "Read `crew/protocol.md` and your brief `crew/briefs/r5-launch.md`, then do the task.";

    #[test]
    fn screens_are_told_apart() {
        assert_eq!(classify(TRUST_NO), Screen::Trust { on_yes: false });
        assert_eq!(classify(TRUST_YES), Screen::Trust { on_yes: true });
        assert_eq!(classify(POPUP), Screen::Dialog);
        assert_eq!(classify(PERMISSION), Screen::Dialog);
        assert_eq!(classify(SUGGESTION), Screen::Ready);
        assert_eq!(classify(HISTORY), Screen::Ready);
        assert_eq!(classify(STARTING), Screen::Starting);
        assert_eq!(classify(SHELL_PROMPT), Screen::Starting);
    }

    #[test]
    fn launch_in_tmux_passes_the_flags_answers_the_dialogs_and_records_the_window() {
        let e = env();
        let task = eve(&e);
        let f = fake(&e, &[STARTING, TRUST_NO, TRUST_YES, POPUP, SUGGESTION]);
        launch_with(&e.ctx, &f.tools(true), &args("Eve")).unwrap();

        let calls = f.calls();
        let new = calls.iter().find(|c| c[0] == "new-session").expect("a new session");
        assert_eq!(after(new, "-s"), "crewhall");
        assert!(new.iter().any(|a| a == "-d"));
        assert_eq!(after(new, "-n"), "eve");
        assert_eq!(after(new, "-c"), task.worktree);
        assert_eq!(after(new, "-e"), "CREWHALL_WORKER=eve");
        assert!(
            calls.contains(
                &["set-environment", "-t", "=crewhall", "-u", "CREWHALL_WORKER"]
                    .map(String::from)
                    .to_vec()
            )
        );
        let claude = new.iter().position(|a| *a == f.claude.to_string_lossy()).unwrap();
        let cl = &new[claude..];
        assert_eq!(after(cl, "--name"), "Eve");
        assert_eq!(after(cl, "--permission-mode"), "default");
        assert_eq!(after(cl, "--model"), "opus");
        assert_eq!(after(cl, "--effort"), "high");
        let prompt = after(cl, "--append-system-prompt");
        assert!(
            prompt.contains("# Worker") && !prompt.contains("description:"),
            "{prompt}"
        );
        assert!(prompt.contains("Eve") && prompt.contains("R5") && prompt.contains("crew/briefs/r5-launch.md"));

        let settings = after(cl, "--settings");
        assert_eq!(Path::new(settings), e.ctx.run_dir().join("settings/eve.json"));
        let mcp: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(after(cl, "--mcp-config")).unwrap()).unwrap();
        assert_eq!(mcp["mcpServers"]["crewhall"]["args"][0], "mcp");
        assert_eq!(mcp["mcpServers"]["crewhall"]["env"]["CREWHALL_WORKER"], "eve");
        let json: serde_json::Value = serde_json::from_str(&fs::read_to_string(settings).unwrap()).unwrap();
        for ev in [
            "PreToolUse",
            "PermissionRequest",
            "UserPromptSubmit",
            "Stop",
            "SessionStart",
            "SessionEnd",
            "PreCompact",
        ] {
            let cmd = json["hooks"][ev][0]["hooks"][0]["command"].as_str().unwrap();
            assert_eq!(cmd, format!("'/opt/crew hall/crewhall' hook {ev}"));
        }
        assert_eq!(json["hooks"]["PreToolUse"][0]["matcher"], "*");
        assert_eq!(json["permissions"]["allow"][0], "Bash(crewhall:*)");

        // Trust (Down onto "Yes", Enter), Escape the popup, clear the suggestion, then type.
        assert_eq!(
            f.keys(),
            vec![
                "Down",
                "Enter",
                "Escape",
                "End",
                "C-u",
                &format!("text:{FIRST}"),
                "Enter"
            ]
        );
        let s = sessions(&e.ctx).unwrap();
        assert_eq!(s.sessions.len(), 1);
        let r = &s.sessions[0];
        assert_eq!(r.tmux_target.as_deref(), Some("crewhall:eve"));
        assert_eq!(r.worktree, task.worktree);
        assert_eq!(r.task.as_deref(), Some("R5"));
        assert_eq!(r.session_id, None);

        // A second launch is refused while the record exists.
        assert!(launch_with(&e.ctx, &f.tools(true), &args("eve")).is_err());
    }

    #[test]
    fn an_existing_tmux_session_gets_a_new_window() {
        let e = env();
        eve(&e);
        let f = fake(&e, &[SUGGESTION]);
        f.touch("session", "");
        launch_with(&e.ctx, &f.tools(true), &args("eve")).unwrap();
        let calls = f.calls();
        assert!(!calls.iter().any(|c| c[0] == "new-session" || c[0] == "set-environment"));
        let new = calls.iter().find(|c| c[0] == "new-window").unwrap();
        assert_eq!(after(new, "-t"), "=crewhall:");
        assert_eq!(after(new, "-n"), "eve");
    }

    #[test]
    fn a_taken_window_name_is_refused() {
        let e = env();
        eve(&e);
        let f = fake(&e, &[SUGGESTION]);
        f.touch("session", "");
        f.touch("windows", "zsh\neve\n");
        let err = launch_with(&e.ctx, &f.tools(true), &args("eve")).unwrap_err();
        assert!(format!("{err:#}").contains("already"), "{err:#}");
        assert!(sessions(&e.ctx).unwrap().sessions.is_empty());
    }

    fn assert_background(e: &Env, f: &Fake, task: &Task) {
        let a = f.claude_args();
        assert_eq!(a[0], "--bg");
        assert!(!a.iter().any(|x| x == "-w" || x == "--worktree"), "{a:?}");
        assert_eq!(after(&a, "--name"), "Eve");
        assert_eq!(after(&a, "--permission-mode"), "default");
        assert_eq!(
            Path::new(after(&a, "--settings")),
            e.ctx.run_dir().join("settings/eve.json")
        );
        assert!(after(&a, "--append-system-prompt").contains("# Worker"));
        assert_eq!(after(&a, "--model"), "opus");
        assert_eq!(a.last().unwrap(), FIRST);
        assert_eq!(f.read("claude.pwd").trim(), task.worktree);
        assert_eq!(f.read("claude.env"), "eve");
        let s = sessions(&e.ctx).unwrap();
        assert_eq!(s.sessions.len(), 1);
        assert_eq!(s.sessions[0].tmux_target, None);
        assert_eq!(s.sessions[0].session_id.as_deref(), Some("abc12345"));
        assert_eq!(s.sessions[0].worktree, task.worktree);
    }

    #[test]
    fn without_tmux_the_worker_starts_in_the_background_with_the_same_settings() {
        let e = env();
        let task = eve(&e);
        let f = fake(&e, &[]);
        launch_with(&e.ctx, &f.tools(false), &args("eve")).unwrap();
        assert_background(&e, &f, &task);
        assert!(f.calls().is_empty());
    }

    #[test]
    fn a_window_that_dies_falls_back_to_the_background() {
        let e = env();
        let task = eve(&e);
        let f = fake(&e, &[STARTING]);
        f.touch("dead", "");
        launch_with(&e.ctx, &f.tools(true), &args("eve")).unwrap();
        assert_background(&e, &f, &task);
        assert!(f.keys().is_empty());
    }

    #[test]
    fn a_window_that_never_gets_ready_is_closed_by_its_exact_target_before_the_fallback() {
        let e = env();
        let task = eve(&e);
        let f = fake(&e, &[STARTING]);
        f.touch("alive", "claude\n");
        let mut t = f.tools(true);
        t.ready = Duration::from_millis(50);
        launch_with(&e.ctx, &t, &args("eve")).unwrap();
        let kills: Vec<_> = f.calls().into_iter().filter(|c| c[0] == "kill-window").collect();
        assert_eq!(kills, vec![vec!["kill-window", "-t", "=crewhall:=eve"]]);
        assert!(f.keys().is_empty());
        assert_background(&e, &f, &task);
    }

    #[test]
    fn launch_needs_exactly_one_open_task() {
        let e = env();
        add_worker(&e.ctx, "Eve");
        let f = fake(&e, &[SUGGESTION]);
        assert!(
            format!("{:#}", launch_with(&e.ctx, &f.tools(true), &args("eve")).unwrap_err()).contains("no open task")
        );
        add_task(&e, "R5");
        add_task(&e, "R6");
        let err = launch_with(&e.ctx, &f.tools(true), &args("eve")).unwrap_err();
        assert!(format!("{err:#}").contains("--task"), "{err:#}");
        let a = LaunchArgs {
            worker: "eve".into(),
            task: Some("r6".into()),
        };
        launch_with(&e.ctx, &f.tools(true), &a).unwrap();
        assert!(sessions(&e.ctx).unwrap().sessions[0].worktree.ends_with("eve-r6"));
    }

    #[test]
    fn say_clears_a_suggestion_before_typing() {
        let e = env();
        eve(&e);
        let f = fake(&e, &[SUGGESTION]);
        f.touch("alive", "claude\n");
        record(&e, Some("crewhall:eve"), None);
        send_with(&e.ctx, &f.tools(true), "Eve", "-n hello").unwrap();
        assert_eq!(f.keys(), vec!["End", "C-u", "text:-n hello", "Enter"]);
        let typed = f.calls().into_iter().find(|c| c.iter().any(|a| a == "-l")).unwrap();
        assert_eq!(typed, vec!["send-keys", "-t", "=crewhall:=eve", "-l", "--", "-n hello"]);
    }

    #[test]
    fn say_refuses_a_bare_shell_pane_and_a_missing_session() {
        let e = env();
        eve(&e);
        let f = fake(&e, &[SUGGESTION]);
        assert!(format!("{:#}", send_with(&e.ctx, &f.tools(true), "eve", "hi").unwrap_err()).contains("no session"));
        record(&e, Some("crewhall:eve"), None);
        for shell in ["zsh", "-bash", "dash"] {
            f.touch("alive", &format!("{shell}\n"));
            let err = send_with(&e.ctx, &f.tools(true), "eve", "hi").unwrap_err();
            assert!(format!("{err:#}").contains("bare shell"), "{err:#}");
        }
        assert!(f.keys().is_empty());
    }

    #[test]
    fn say_refuses_a_background_session() {
        let e = env();
        eve(&e);
        let f = fake(&e, &[]);
        record(&e, None, Some("abc12345"));
        let err = send_with(&e.ctx, &f.tools(true), "eve", "hi").unwrap_err();
        assert!(format!("{err:#}").contains("claude attach abc12345"), "{err:#}");
    }

    // What Claude Code draws for an edit (no "proceed" line, only the numbered list).
    const EDIT_PERMISSION: &str = " Edit file src/x.rs
 Do you want to make this edit to x.rs?
 ❯ 1. Yes
   2. Yes, allow all edits during this session
   3. No, and tell Claude what to do differently
";

    #[test]
    fn a_permission_dialog_is_told_apart_from_other_screens() {
        assert!(permission_question(PERMISSION).is_some());
        assert!(permission_question(EDIT_PERMISSION).is_some());
        // The question quoted in the conversation above a free input line is not a dialog.
        let quoted = format!("● The page asks \"Do you want to proceed?\"\n{HISTORY}");
        for plain in [HISTORY, SUGGESTION, STARTING, SHELL_PROMPT, TRUST_NO, &quoted] {
            assert!(permission_question(plain).is_none(), "{plain}");
        }
    }

    /// Captured from a real Claude Code worker in ask mode (2026-11-29): the dialog has a rule above and below it,
    /// and the command box is drawn with dashed `╌` lines.
    const REAL_PERMISSION: &str = include_str!("../tests/fixtures/real-permission-dialog.txt");

    #[test]
    fn a_real_permission_dialog_between_two_rules_is_found() {
        assert_eq!(
            permission_question(REAL_PERMISSION)
                .as_deref()
                .map(|q| q.lines().last()),
            Some(Some("Do you want to proceed?"))
        );
    }

    #[test]
    fn only_the_dialog_area_counts_for_the_question() {
        // A question in the conversation above another popup and the input box is not the dialog's.
        let above_popup = format!("● Do you want to proceed?\n{POPUP}");
        assert_eq!(classify(&above_popup), Screen::Dialog);
        assert_eq!(permission_question(&above_popup), None);
        // A real dialog below the last separator counts.
        let below = format!("● Do you want to proceed?\n────────\n{PERMISSION}");
        assert_eq!(
            permission_question(&below).as_deref(),
            Some("Bash command\nDo you want to proceed?")
        );
        // Without a separator only the last 15 lines count; older lines of the conversation never do.
        let old = format!("{PERMISSION}{}", "● more output\n".repeat(15));
        assert_eq!(permission_question(&old), None);
    }

    #[test]
    fn a_dialog_that_changed_before_the_key_gets_no_key() {
        for later in [EDIT_PERMISSION, HISTORY] {
            let e = env();
            eve(&e);
            let f = fake(&e, &[PERMISSION, later]);
            record(&e, Some("crewhall:eve"), None);
            let err = answer_permission_with(&e.ctx, &f.tools(true), "eve", true).unwrap_err();
            assert!(format!("{err:#}").contains("the dialog changed; look again"), "{err:#}");
            assert!(f.keys().is_empty());
        }
    }

    #[test]
    fn allow_sends_1_and_deny_sends_escape_to_a_permission_dialog() {
        for (allow, key, dialog) in [(true, "1", PERMISSION), (false, "Escape", EDIT_PERMISSION)] {
            let e = env();
            eve(&e);
            let f = fake(&e, &[dialog, dialog, HISTORY]);
            record(&e, Some("crewhall:eve"), None);
            answer_permission_with(&e.ctx, &f.tools(true), "Eve", allow).unwrap();
            assert_eq!(f.keys(), vec![key]);
            let sent = f.calls().into_iter().find(|c| c[0] == "send-keys").unwrap();
            assert_eq!(sent, vec!["send-keys", "-t", "=crewhall:=eve", key]);
            let caps: Vec<_> = f.calls().into_iter().filter(|c| c[0] == "capture-pane").collect();
            assert_eq!(
                caps.len(),
                3,
                "captured, checked again right before the key, and after it"
            );
        }
    }

    #[test]
    fn a_screen_without_a_permission_dialog_gets_no_keys() {
        let e = env();
        eve(&e);
        let f = fake(&e, &[HISTORY]);
        record(&e, Some("crewhall:eve"), None);
        for allow in [true, false] {
            let err = answer_permission_with(&e.ctx, &f.tools(true), "eve", allow).unwrap_err();
            assert!(format!("{err:#}").contains("no permission dialog"), "{err:#}");
        }
        assert!(f.keys().is_empty());
    }

    #[test]
    fn a_dialog_that_stays_open_is_an_error() {
        let e = env();
        eve(&e);
        let f = fake(&e, &[PERMISSION, PERMISSION]);
        record(&e, Some("crewhall:eve"), None);
        let err = answer_permission_with(&e.ctx, &f.tools(true), "eve", true).unwrap_err();
        assert!(format!("{err:#}").contains("still"), "{err:#}");
        assert_eq!(f.keys(), vec!["1"]);
    }

    #[test]
    fn a_background_session_or_no_session_is_refused_without_touching_tmux() {
        let e = env();
        eve(&e);
        let f = fake(&e, &[PERMISSION]);
        let err = answer_permission_with(&e.ctx, &f.tools(true), "eve", true).unwrap_err();
        assert!(format!("{err:#}").contains("no session"), "{err:#}");
        record(&e, None, Some("abc12345"));
        let err = answer_permission_with(&e.ctx, &f.tools(true), "eve", true).unwrap_err();
        assert!(format!("{err:#}").contains("claude attach abc12345"), "{err:#}");
        assert!(f.calls().is_empty());
    }

    #[test]
    fn capture_reads_the_pane_or_the_background_log() {
        let e = env();
        eve(&e);
        let f = fake(&e, &[HISTORY]);
        record(&e, Some("crewhall:eve"), None);
        let got = capture_with(&e.ctx, &f.tools(true), "eve", 2).unwrap();
        let want: Vec<&str> = HISTORY.trim_end().lines().collect();
        assert_eq!(got, want[want.len() - 2..].join("\n"));
        let cap = f.calls().into_iter().find(|c| c[0] == "capture-pane").unwrap();
        assert_eq!(after(&cap, "-t"), "=crewhall:=eve");

        update_sessions(&e.ctx, |s| {
            s.sessions.clear();
            Ok(())
        })
        .unwrap();
        record(&e, None, Some("abc12345"));
        assert_eq!(capture_with(&e.ctx, &f.tools(true), "eve", 2).unwrap(), "first\nsecond");
        assert_eq!(f.claude_args(), vec!["logs", "abc12345"]);
    }

    #[test]
    fn stop_kills_the_exact_window_and_forgets_the_session() {
        let e = env();
        eve(&e);
        let f = fake(&e, &[]);
        f.touch("alive", "claude\n");
        record(&e, Some("crewhall:eve"), None);
        stop_with(&e.ctx, &f.tools(true), "eve").unwrap();
        let kills: Vec<_> = f.calls().into_iter().filter(|c| c[0].starts_with("kill")).collect();
        assert_eq!(kills, vec![vec!["kill-window", "-t", "=crewhall:=eve"]]);
        assert!(sessions(&e.ctx).unwrap().sessions.is_empty());

        record(&e, None, Some("abc12345"));
        stop_with(&e.ctx, &f.tools(true), "eve").unwrap();
        assert_eq!(f.claude_args(), vec!["stop", "abc12345"]);
        assert!(sessions(&e.ctx).unwrap().sessions.is_empty());
        assert!(Path::new(&load_task_worktree(&e)).exists());
    }

    fn load_task_worktree(e: &Env) -> String {
        core::load_tasks(&e.ctx).unwrap().tasks[0].worktree.clone()
    }

    #[test]
    fn grid_shows_worker_windows_without_moving_or_killing_them() {
        let e = env();
        eve(&e);
        let f = fake(&e, &[]);
        f.touch("alive", "claude\n");
        record(&e, Some("crewhall:eve"), None);
        grid_to(&e.ctx, &f.tools(true), false, &mut Vec::new()).unwrap();
        let calls = f.calls();
        for c in &calls {
            assert!(!["join-pane", "move-pane", "swap-pane", "move-window", "break-pane"].contains(&c[0].as_str()));
            if c[0].starts_with("kill") {
                assert_eq!(after(c, "-t"), "=crewhall:=grid", "{c:?}");
            }
        }
        let new = calls.iter().find(|c| c[0] == "new-window").unwrap();
        assert_eq!(after(new, "-n"), "grid");
        assert!(new.iter().any(|a| a == "attach"));
    }

    /// The tmux calls chained with `;` in one invocation, each as its own argument list.
    fn chained(calls: &[Vec<String>]) -> Vec<Vec<String>> {
        calls
            .iter()
            .flat_map(|c| c.split(|a| a == ";").map(|p| p.to_vec()).collect::<Vec<_>>())
            .collect()
    }

    fn option<'a>(calls: &'a [Vec<String>], target: &str, name: &str) -> Option<&'a str> {
        calls
            .iter()
            .find(|c| c[0] == "set-option" && after(c, "-t") == target && c[c.len() - 2] == name)
            .map(|c| c[c.len() - 1].as_str())
    }

    #[test]
    fn the_grid_has_titled_panes_a_waiting_border_and_the_crew_status_line() {
        let e = env();
        eve(&e);
        core::write_state(&e.ctx, "eve", RunState::Waiting, "PermissionRequest", None).unwrap();
        let f = fake(&e, &[]);
        f.touch("alive", "claude\n");
        record(&e, Some("crewhall:eve"), None);
        let mut out = Vec::new();
        grid_to(&e.ctx, &f.tools(true), false, &mut out).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "grid ready: tmux attach -t crewhall, window grid\n"
        );
        // The new pane (the fake prints its id) is marked with its worker, so a refresh finds it again.
        let at = f.calls().iter().position(|c| c[0] == "new-window").unwrap();
        let pane = format!("%{at}");
        let calls = chained(&f.calls());
        assert_eq!(option(&calls, &pane, "@crewhall_worker"), Some("eve"));
        let grid = "=crewhall:=grid";
        assert_eq!(option(&calls, grid, "pane-border-status"), Some("top"));
        assert!(
            option(&calls, grid, "pane-border-format")
                .unwrap()
                .contains("#{@crewhall_title}")
        );
        assert_eq!(
            option(&calls, grid, "pane-border-style"),
            Some("fg=#{@crewhall_border}")
        );
        assert_eq!(
            option(&calls, grid, "pane-active-border-style"),
            Some("fg=#{@crewhall_border}")
        );
        let status = option(&calls, "=crewhall:", "status-format[0]").unwrap();
        let root = sh_quote(&e.ctx.root.to_string_lossy());
        assert!(
            status.contains(&format!("#(cd {root} && '/opt/crew hall/crewhall' grid --refresh)")),
            "{status}"
        );
        assert_eq!(
            option(&calls, "=crewhall:", "status-style"),
            Some("bg=#1a1816,fg=#a69d90")
        );

        // The fake listed no panes while the grid was built; once it lists the marked pane, a refresh paints it.
        f.touch("panes", &format!("{pane} eve\n"));
        let mut out = Vec::new();
        refresh_to(&e.ctx, &f.tools(true), &mut out).unwrap();
        let calls = chained(&f.calls());
        assert_eq!(option(&calls, &pane, "@crewhall_title"), Some("1 Eve · R5 · waiting"));
        assert_eq!(option(&calls, &pane, "@crewhall_border"), Some(WAITING));
        assert_eq!(option(&calls, &pane, "@crewhall_fg"), Some(AGENT[0]));
    }

    #[test]
    fn refresh_repaints_the_panes_without_rebuilding_and_prints_the_crew_summary() {
        let e = env();
        eve(&e);
        core::write_state(&e.ctx, "eve", RunState::Busy, "PreToolUse", None).unwrap();
        let f = fake(&e, &[]);
        f.touch("alive", "grid\n");
        f.touch("panes", "%7 eve\n%8 gone\n");
        let mut out = Vec::new();
        refresh_to(&e.ctx, &f.tools(true), &mut out).unwrap();
        let calls = chained(&f.calls());
        for c in &calls {
            assert!(
                ["display-message", "list-panes", "set-option"].contains(&c[0].as_str()),
                "{c:?}"
            );
        }
        assert_eq!(option(&calls, "%7", "@crewhall_title"), Some("1 Eve · R5 · working"));
        assert_eq!(option(&calls, "%7", "@crewhall_border"), Some(HAIRLINE));
        assert_eq!(
            option(&calls, "%8", "@crewhall_title"),
            None,
            "a pane of no worker is left alone"
        );
        let line = String::from_utf8(out).unwrap();
        assert!(line.contains("ask me"), "{line}");
        assert!(line.contains("0 waiting"), "{line}");
        assert!(line.contains("1 running"), "{line}");
        assert_eq!(line.lines().count(), 1, "{line}");

        // With no grid window there is nothing to paint, and the line is still printed.
        fs::remove_file(f.dir.join("alive")).unwrap();
        let before = f.calls().len();
        let mut out = Vec::new();
        refresh_to(&e.ctx, &f.tools(true), &mut out).unwrap();
        assert!(f.calls()[before..].iter().all(|c| c[0] == "display-message"));
        assert!(!out.is_empty());
    }

    fn bin(dir: &Path, names: &[&str]) -> std::ffi::OsString {
        use std::os::unix::fs::PermissionsExt;
        fs::create_dir_all(dir).unwrap();
        for n in names {
            let p = dir.join(n);
            fs::write(&p, "").unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        }
        dir.as_os_str().to_owned()
    }

    #[test]
    fn grid_open_chooses_the_terminal_for_each_environment() {
        let e = env();
        let base = e.ctx.root.parent().unwrap().join("bins");
        let desk = |vscode, distro: Option<&str>, macos, names: &[&str], dir: &str| Desktop {
            vscode,
            wsl_distro: distro.map(String::from),
            macos,
            path: bin(&base.join(dir), names),
        };
        let all = [
            "wt.exe",
            "osascript",
            "x-terminal-emulator",
            "gnome-terminal",
            "konsole",
            "xterm",
        ];
        let at = |dir: &str, n: &str| base.join(dir).join(n);

        assert_eq!(choose_terminal(&desk(true, Some("Ubuntu"), false, &all, "a")), None);
        assert_eq!(
            choose_terminal(&desk(false, Some("Ubuntu"), false, &all, "a")),
            Some(Terminal::Wt {
                program: at("a", "wt.exe"),
                distro: "Ubuntu".into()
            })
        );
        assert_eq!(
            choose_terminal(&desk(false, None, true, &all, "a")),
            Some(Terminal::Osascript(at("a", "osascript")))
        );
        assert_eq!(
            choose_terminal(&desk(false, None, false, &all, "a")),
            Some(Terminal::Run {
                program: at("a", "x-terminal-emulator"),
                flag: "-e"
            })
        );
        assert_eq!(
            choose_terminal(&desk(false, None, false, &["xterm", "gnome-terminal"], "b")),
            Some(Terminal::Run {
                program: at("b", "gnome-terminal"),
                flag: "--"
            })
        );
        assert_eq!(
            choose_terminal(&desk(false, None, false, &["xterm", "konsole"], "c")),
            Some(Terminal::Run {
                program: at("c", "konsole"),
                flag: "-e"
            })
        );
        // WSL without Windows Terminal falls back to a Linux terminal (WSLg).
        assert_eq!(
            choose_terminal(&desk(false, Some("Ubuntu"), false, &["xterm"], "d")),
            Some(Terminal::Run {
                program: at("d", "xterm"),
                flag: "-e"
            })
        );
        assert_eq!(choose_terminal(&desk(false, None, false, &[], "e")), None);
    }

    /// `grid --open` with a fake terminal program; returns what the terminal was started with.
    fn open_with(e: &Env, f: &Fake, term: impl Fn(PathBuf) -> Terminal) -> (Vec<String>, String) {
        let program = f.terminal();
        let mut t = f.tools(true);
        t.terminal = Some(term(program));
        let mut out = Vec::new();
        grid_to(&e.ctx, &t, true, &mut out).unwrap();
        (f.terminal_args(), String::from_utf8(out).unwrap())
    }

    #[test]
    fn grid_open_starts_the_chosen_terminal_attached_to_the_grid() {
        let e = env();
        eve(&e);
        let f = fake(&e, &[]);
        f.touch("alive", "claude\n");
        record(&e, Some("crewhall:eve"), None);
        let tmux = f.tmux.to_string_lossy().into_owned();
        let attach = |pre: &[&str]| -> Vec<String> {
            pre.iter()
                .map(|s| s.to_string())
                .chain([tmux.clone(), "attach".into(), "-t".into(), "=crewhall:grid".into()])
                .collect()
        };

        let (args, out) = open_with(&e, &f, |program| Terminal::Wt {
            program,
            distro: "Ubuntu".into(),
        });
        // `--exec`, not `--`: no login shell, so zsh never reads `=crewhall` as a command path.
        assert_eq!(args, attach(&["-w", "new", "wsl.exe", "-d", "Ubuntu", "--exec"]));
        assert!(out.contains("opened"), "{out}");

        let (args, _) = open_with(&e, &f, |program| Terminal::Run { program, flag: "--" });
        assert_eq!(args, attach(&["--"]));

        let (args, _) = open_with(&e, &f, Terminal::Osascript);
        let line = format!("{} attach -t '=crewhall:grid'", sh_quote(&tmux));
        assert_eq!(
            args,
            vec![
                "-e".to_string(),
                format!(
                    "tell application \"Terminal\" to do script \"{}\"",
                    line.replace('"', "\\\"")
                ),
                "-e".into(),
                "tell application \"Terminal\" to activate".into(),
            ]
        );
    }

    #[test]
    fn grid_open_in_vs_code_or_without_a_terminal_prints_the_attach_command() {
        let e = env();
        eve(&e);
        let f = fake(&e, &[]);
        f.touch("alive", "claude\n");
        record(&e, Some("crewhall:eve"), None);
        let t = f.tools(true);
        assert!(t.terminal.is_none());
        let mut out = Vec::new();
        grid_to(&e.ctx, &t, true, &mut out).unwrap();
        // Quoted, because zsh expands a word that starts with `=`.
        assert_eq!(String::from_utf8(out).unwrap(), "tmux attach -t '=crewhall:grid'\n");
        assert!(f.calls().iter().any(|c| c[0] == "new-window"), "the grid is made first");
    }

    #[test]
    fn run_reports_busy_then_idle_or_stopped_and_logs_the_output() {
        let e = env();
        let task = eve(&e);
        let state = e.ctx.state_dir().join("eve.json");
        let cmd = |code: i32| {
            vec![
                "sh".to_string(),
                "-c".into(),
                format!(
                    "cat '{}'; pwd; echo \"w=$CREWHALL_WORKER\"; echo oops >&2; exit {code}",
                    state.display()
                ),
            ]
        };
        assert_eq!(run(&e.ctx, "eve", &cmd(0)).unwrap(), 0);
        assert_eq!(core::read_state(&e.ctx, "eve").unwrap().unwrap().state, RunState::Idle);
        let log = fs::read_to_string(e.ctx.run_dir().join("logs/eve.log")).unwrap();
        assert!(log.contains("\"busy\""), "{log}");
        assert!(
            log.contains(&task.worktree) && log.contains("w=eve") && log.contains("oops"),
            "{log}"
        );

        assert_eq!(run(&e.ctx, "eve", &cmd(3)).unwrap(), 3);
        assert_eq!(
            core::read_state(&e.ctx, "eve").unwrap().unwrap().state,
            RunState::Stopped
        );
    }

    #[test]
    fn run_refuses_an_owner_only_command_before_starting_it() {
        let e = env();
        let task = eve(&e);
        let keep = Path::new(&task.worktree).join("src");
        fs::create_dir_all(&keep).unwrap();
        let hidden = vec!["env", "X='", "sh", "-c", "rm -rf src", "'"];
        for cmd in [vec!["rm", "-rf", "src"], vec!["sh", "-c", "rm -rf src"], hidden] {
            let cmd: Vec<String> = cmd.into_iter().map(String::from).collect();
            let err = run(&e.ctx, "eve", &cmd).unwrap_err();
            assert!(
                format!("{err:#}").contains("refused: deleting files or data is the owner's"),
                "{err:#}"
            );
        }
        assert!(keep.exists());
        assert!(core::read_state(&e.ctx, "eve").unwrap().is_none(), "no state written");
    }

    /// Stdout of a reader that went away (`crewhall run … | head -1`).
    struct ClosedPipe;
    impl Write for ClosedPipe {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_closed_stdout_stops_the_echo_but_not_the_run() {
        let e = env();
        eve(&e);
        let cmd: Vec<String> = ["sh", "-c", "seq 1 20000; exit 5"].map(String::from).to_vec();
        assert_eq!(run_to(&e.ctx, "eve", &cmd, &mut ClosedPipe).unwrap(), 5);
        assert_eq!(
            core::read_state(&e.ctx, "eve").unwrap().unwrap().state,
            RunState::Stopped
        );
        let log = fs::read_to_string(e.ctx.run_dir().join("logs/eve.log")).unwrap();
        assert!(log.ends_with("19999\n20000\n"), "the child was read to the end");
    }

    #[test]
    fn two_parallel_launches_of_one_worker_open_one_window() {
        let e = env();
        eve(&e);
        let f = fake(&e, &[SUGGESTION]);
        let t = f.tools(true);
        let go = std::sync::Barrier::new(2);
        // Two spellings of one worker take the same lock.
        let results: Vec<Result<()>> = std::thread::scope(|s| {
            let runs: Vec<_> = ["Eve", "eve"]
                .map(|who| {
                    let (e, t, go) = (&e, &t, &go);
                    s.spawn(move || {
                        go.wait();
                        launch_with(&e.ctx, t, &args(who))
                    })
                })
                .into_iter()
                .collect();
            runs.into_iter().map(|r| r.join().unwrap()).collect()
        });
        let errs: Vec<String> = results
            .iter()
            .filter_map(|r| r.as_ref().err())
            .map(|e| format!("{e:#}"))
            .collect();
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(errs[0].contains("already has a session"), "{errs:?}");
        assert_eq!(sessions(&e.ctx).unwrap().sessions.len(), 1);
        let opened = f
            .calls()
            .into_iter()
            .filter(|c| c[0] == "new-session" || c[0] == "new-window")
            .count();
        assert_eq!(opened, 1);
        assert!(e.ctx.locks_dir().join("launch-eve.lock").exists());
    }

    /// Uses the real tmux: one session with a unique name, killed by its exact name when the test ends.
    #[test]
    fn real_tmux_capture_works_and_a_bare_shell_is_refused() {
        let Some(tmux) = on_path("tmux") else {
            eprintln!("skipped: tmux is not on PATH");
            return;
        };
        struct Kill<'a>(&'a Path, String);
        impl Drop for Kill<'_> {
            fn drop(&mut self) {
                let _ = std::process::Command::new(self.0)
                    .args(["kill-session", "-t", &format!("={}", self.1)])
                    .status();
            }
        }
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let name = format!("crewhall-r5-test-{}-{nanos}", std::process::id());
        let ok = std::process::Command::new(&tmux)
            .args(["new-session", "-d", "-s", &name, "-n", "w", "-x", "80", "-y", "20"])
            .args(["sh", "-c", "echo REAL-TMUX-MARK; exec sh"])
            .status()
            .unwrap()
            .success();
        let _kill = Kill(&tmux, name.clone());
        assert!(ok, "tmux new-session failed");

        let e = env();
        eve(&e);
        record(&e, Some(&format!("{name}:w")), None);
        let t = Tools {
            tmux: Some(tmux.clone()),
            claude: PathBuf::from("/nonexistent/claude"),
            exe: PathBuf::from("/nonexistent/crewhall"),
            ready: Duration::from_secs(2),
            poll: Duration::from_millis(50),
            terminal: None,
        };
        let mut seen = String::new();
        for _ in 0..100 {
            seen = capture_with(&e.ctx, &t, "eve", 10).unwrap();
            if seen.contains("REAL-TMUX-MARK") {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(seen.contains("REAL-TMUX-MARK"), "{seen}");
        assert!(t.alive(&exact(&format!("{name}:w"))));
        assert!(
            !t.alive(&exact(&format!("{name}:grid"))),
            "a missing window in a live session"
        );
        assert!(!t.alive(&exact(&format!("{name}-none:w"))), "a missing session");
        let err = send_with(&e.ctx, &t, "eve", "never typed").unwrap_err();
        assert!(format!("{err:#}").contains("bare shell"), "{err:#}");
    }
}
