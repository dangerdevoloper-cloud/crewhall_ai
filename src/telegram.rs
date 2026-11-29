//! Notifications and the Telegram bot (D14.2, D15). Owner: Ivy.
//!
//! The bot answers only the owner's chat. Every reply is built from `report::build` fields (names, ids, titles,
//! states, first lines), so no code, secrets or customer data pass through Telegram. The token lives only in
//! `<config home>/telegram.toml` and never reaches output, logs or errors.

use anyhow::{Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::cli::{SendBackArgs, TaskRef, TelegramCmd};
use crate::core;
use crate::ctx::Ctx;
use crate::model::{Message, MessageKind, Mode};
use crate::report::{self, Report, TaskView, WaitItem};
use crate::store;
use crate::tasks;

const DEFAULT_API: &str = "https://api.telegram.org";
const POLL_SECS: u64 = 30;
const PUSH_EVERY: Duration = Duration::from_secs(30);

/// The bot's commands: name, what follows it in `/help`, and the description. `/help` and the list Telegram shows
/// after "/" are both built from this, so they cannot drift.
const COMMANDS: &[(&str, &str, &str)] = &[
    ("status", "", "workers and counts"),
    ("summary", "", "merged today, open, waiting for you"),
    ("waiting", "", "each item that waits for you"),
    ("mode", "", "show the mode; /mode ask or /mode founder sets it"),
    (
        "grant",
        " deploy|restart [minutes]",
        "let the crew deploy or restart once (default 120 minutes)",
    ),
    ("task", " <text>", "a new task for the conductor (plain text works too)"),
    ("help", "", "this list"),
];

fn help() -> String {
    COMMANDS
        .iter()
        .map(|(name, args, desc)| format!("/{name}{args} - {desc}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Register the commands, so typing "/" in the chat lists them.
fn set_commands(api: &Api) -> Result<()> {
    let commands: Vec<Value> = COMMANDS
        .iter()
        .map(|(name, _, desc)| json!({"command": name, "description": desc}))
        .collect();
    api.call("setMyCommands", json!({ "commands": commands })).map(|_| ())
}

/// Send a notification to the owner: always an inbox Alert, and Telegram when it is on and configured. A failed
/// send is reported on stderr and the Alert stays, so a caller such as the tick does not stop on an outage.
pub fn notify(ctx: &Ctx, text: &str) -> Result<()> {
    notify_with(ctx, text, &api_base())
}

pub fn run(ctx: &Ctx, c: &TelegramCmd) -> Result<()> {
    run_with(ctx, c, &api_base())
}

/// `run` with the API base passed in. `Run` with a `chat_id` never returns; without one it saves the owner from the
/// first private `/start` and returns.
fn run_with(ctx: &Ctx, c: &TelegramCmd, base: &str) -> Result<()> {
    let path = config_path(ctx);
    let cfg = load_config(&path)?;
    let api = Api::new(base, &cfg.token);
    match c {
        TelegramCmd::Test => {
            let chat = require_chat(&cfg)?;
            let repo = ctx
                .root
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            send(&api, chat, &format!("Crewhall is connected to {repo}."), None)?;
            println!("sent a test message to chat {chat}");
            Ok(())
        }
        TelegramCmd::Run => bot_lock(ctx, &cfg.token, || match cfg.owner() {
            Some(owner) => serve(ctx, &api, owner),
            None => {
                println!(
                    "No chat_id in {} yet: send /start to the bot in a private chat.",
                    path.display()
                );
                loop {
                    if let Some(owner) = first_start(ctx, &api)? {
                        save_owner(&path, &cfg.token, owner)?;
                        println!(
                            "Saved your chat {} in {}. Run `crewhall telegram run` again to start the bot.",
                            owner.chat,
                            path.display()
                        );
                        return Ok(());
                    }
                }
            }
        }),
    }
}

fn api_base() -> String {
    std::env::var("CREWHALL_TELEGRAM_API").unwrap_or_else(|_| DEFAULT_API.into())
}

// ---------- config ----------

/// The owner's credential. No `Debug`, so the token cannot be printed by accident.
struct Config {
    token: String,
    chat_id: Option<i64>,
    user_id: Option<i64>,
}

#[derive(Deserialize, Serialize)]
struct RawConfig {
    token: String,
    chat_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    user_id: Option<i64>,
}

/// Who the bot answers: the owner's private chat, and the owner as the sender.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Owner {
    chat: i64,
    user: i64,
}

impl Owner {
    /// Whether an update's `chat` and `from` are both the owner's. A missing id never matches.
    fn sent(&self, chat: &Value, from: &Value) -> bool {
        chat["id"].as_i64() == Some(self.chat) && from["id"].as_i64() == Some(self.user)
    }
}

impl Config {
    /// A config with only `chat_id` names a private chat, where the user id is the chat id.
    fn owner(&self) -> Option<Owner> {
        self.chat_id.map(|chat| Owner {
            chat,
            user: self.user_id.unwrap_or(chat),
        })
    }
}

fn config_path(ctx: &Ctx) -> PathBuf {
    ctx.config_home.join("telegram.toml")
}

fn load_config(path: &Path) -> Result<Config> {
    let meta = std::fs::metadata(path).map_err(|_| {
        anyhow!(
            "no {}: create it with token = \"...\" and chat_id = <number>, then chmod 600",
            path.display()
        )
    })?;
    if meta.permissions().mode() & 0o077 != 0 {
        bail!(
            "{} is readable by others: run chmod 600 {}",
            path.display(),
            path.display()
        );
    }
    let text = std::fs::read_to_string(path).map_err(|_| anyhow!("cannot read {}", path.display()))?;
    // A parse error quotes the offending line, which may be the token line, so it is not shown.
    let raw: RawConfig = toml::from_str(&text).map_err(|_| {
        anyhow!(
            "{} is not valid: it needs token = \"...\" and chat_id = <number>",
            path.display()
        )
    })?;
    if raw.token.trim().is_empty() {
        bail!("{} has an empty token", path.display());
    }
    Ok(Config {
        token: raw.token.trim().to_string(),
        chat_id: raw.chat_id,
        user_id: raw.user_id,
    })
}

/// Rewrite the config with the owner's ids. The file is created 0600 before the token is written, then renamed into
/// place, so the token is never readable by others.
fn save_owner(path: &Path, token: &str, owner: Owner) -> Result<()> {
    let raw = RawConfig {
        token: token.to_string(),
        chat_id: Some(owner.chat),
        user_id: Some(owner.user),
    };
    let text = toml::to_string(&raw).map_err(|_| anyhow!("cannot write {}", path.display()))?;
    let tmp = path.with_extension("toml.tmp");
    let _ = std::fs::remove_file(&tmp);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(|_| anyhow!("cannot write {}", tmp.display()))?;
    f.write_all(text.as_bytes())
        .and_then(|_| std::fs::rename(&tmp, path))
        .map_err(|_| anyhow!("cannot write {}", path.display()))
}

fn require_chat(cfg: &Config) -> Result<i64> {
    cfg.chat_id
        .ok_or_else(|| anyhow!("no chat_id in telegram.toml: run `crewhall telegram run` and send /start to the bot"))
}

/// Run `f` as the only bot for this token: Telegram hands each update to one poller, so a second bot would steal
/// the first one's updates. The lock in the config home is named by a hash of the token, never the token, and holds
/// the repository root of the bot that runs.
fn bot_lock(ctx: &Ctx, token: &str, f: impl FnOnce() -> Result<()>) -> Result<()> {
    let lock = ctx.config_home.join(format!(".telegram-{}.lock", short_hash(token)));
    let ran = store::try_with_lock(&lock, || {
        std::fs::write(&lock, ctx.root.display().to_string())?;
        f()
    })?;
    if ran.is_none() {
        let holder = std::fs::read_to_string(&lock).unwrap_or_default();
        bail!("the bot is already running for {}", holder.trim());
    }
    Ok(())
}

/// First 8 hex digits of a 64-bit FNV-1a hash: stable across builds, so a button outlives a rebuild.
fn short_hash(s: &str) -> String {
    let h = s.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("{h:016x}")[..8].to_string()
}

/// The tag every button of this repository carries.
fn repo_tag(ctx: &Ctx) -> String {
    short_hash(&ctx.root.to_string_lossy())
}

// ---------- the API ----------

struct Api {
    base: String,
    token: String,
    agent: ureq::Agent,
}

impl Api {
    fn new(base: &str, token: &str) -> Api {
        Api {
            base: base.trim_end_matches('/').to_string(),
            token: token.to_string(),
            agent: ureq::AgentBuilder::new().timeout(Duration::from_secs(35)).build(),
        }
    }

    /// One Bot API call. Errors are built fresh from the status code or the error kind: ureq's own messages carry
    /// the URL, and the URL carries the token.
    fn call(&self, method: &str, body: Value) -> Result<Value> {
        let url = format!("{}/bot{}/{method}", self.base, self.token);
        let resp = match self.agent.post(&url).send_json(body) {
            Ok(r) => r,
            Err(ureq::Error::Status(code, r)) => {
                let desc = r
                    .into_json::<Value>()
                    .ok()
                    .and_then(|v| v["description"].as_str().map(str::to_string))
                    .unwrap_or_default();
                return Err(ApiError {
                    method: method.to_string(),
                    code,
                    desc: desc.replace(&self.token, "<token>"),
                }
                .into());
            }
            Err(ureq::Error::Transport(t)) => bail!("Telegram {method} failed: {}", t.kind()),
        };
        let v: Value = resp
            .into_json()
            .map_err(|_| anyhow!("Telegram {method} failed: the answer is not JSON"))?;
        if v["ok"] != json!(true) {
            bail!("Telegram {method} failed: not ok");
        }
        Ok(v["result"].clone())
    }
}

/// The Bot API refused a call with this status. The description is already token-free.
#[derive(Debug)]
struct ApiError {
    method: String,
    code: u16,
    desc: String,
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Telegram {} failed: {} {}", self.method, self.code, self.desc)
    }
}

impl std::error::Error for ApiError {}

/// 400 Bad Request: Telegram refuses the message itself, so sending it again cannot help.
fn refused(e: &anyhow::Error) -> bool {
    e.downcast_ref::<ApiError>().is_some_and(|a| a.code == 400)
}

/// Telegram takes at most 4096 characters; a longer text is cut to `MAX_TEXT` with "…".
const MAX_TEXT: usize = 4000;

fn cut(text: &str) -> String {
    if text.chars().count() <= MAX_TEXT {
        return text.to_string();
    }
    let mut out: String = text.chars().take(MAX_TEXT - 1).collect();
    out.push('…');
    out
}

/// Plain text on purpose: no parse_mode, so underscores in states and titles never break a message.
fn send(api: &Api, chat: i64, text: &str, buttons: Option<Value>) -> Result<()> {
    let mut body = json!({"chat_id": chat, "text": cut(text)});
    if let Some(b) = buttons {
        body["reply_markup"] = json!({ "inline_keyboard": [b] });
    }
    api.call("sendMessage", body).map(|_| ())
}

// ---------- bot state ----------

/// `.run/telegram.json`: the update offset, the inbox ids already pushed, and a hand-over waiting for its
/// send-back reason.
#[derive(Debug, Default, Serialize, Deserialize)]
struct BotState {
    #[serde(default)]
    offset: i64,
    #[serde(default)]
    pushed: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    send_back: Option<String>,
}

fn state_file(ctx: &Ctx) -> PathBuf {
    ctx.run_dir().join("telegram.json")
}

fn load_state(ctx: &Ctx) -> Result<BotState> {
    store::read_json(&state_file(ctx))
}

/// `notify` and the bot both write the file, so every change is a read-modify-write under a lock.
fn update_state(ctx: &Ctx, f: impl FnOnce(&mut BotState)) -> Result<()> {
    store::with_lock(&ctx.locks_dir().join("telegram.lock"), || {
        let mut s = load_state(ctx)?;
        f(&mut s);
        store::write_json(&state_file(ctx), &s)
    })
}

// ---------- notify ----------

fn notify_with(ctx: &Ctx, text: &str, base: &str) -> Result<()> {
    let id = core::post(
        ctx,
        Message {
            id: String::new(),
            from: "crewhall".into(),
            to: "owner".into(),
            kind: MessageKind::Alert,
            task: None,
            body: text.to_string(),
            handover: None,
            created: String::new(),
            read_by: vec![],
        },
    )?;
    let path = config_path(ctx);
    if !report::load_settings(ctx)?.telegram || !path.exists() {
        return Ok(());
    }
    // Marked as pushed before the send, so a bot running at the same moment does not send it a second time.
    update_state(ctx, |s| s.pushed.push(id.clone()))?;
    let sent = load_config(&path).and_then(|cfg| send(&Api::new(base, &cfg.token), require_chat(&cfg)?, text, None));
    if let Err(e) = sent {
        eprintln!("crewhall: the alert is in the owner's inbox; Telegram did not get it: {e:#}");
        // Left for the bot to push on its next round.
        update_state(ctx, |s| s.pushed.retain(|p| *p != id))?;
    }
    Ok(())
}

// ---------- the bot ----------

fn serve(ctx: &Ctx, api: &Api, owner: Owner) -> Result<()> {
    println!("Telegram bot running for chat {}; stop it with Ctrl-C.", owner.chat);
    // Without the list the bot still answers every command, so a failure is only reported.
    report_failure(set_commands(api));
    let mut last_push: Option<Instant> = None;
    loop {
        if let Err(e) = round(ctx, api, owner, &mut last_push, POLL_SECS) {
            eprintln!("crewhall: telegram: {e:#}");
            std::thread::sleep(Duration::from_secs(5));
        }
    }
}

/// One round of the loop: push new items when `PUSH_EVERY` has passed since the last push, then one poll.
fn round(ctx: &Ctx, api: &Api, owner: Owner, last_push: &mut Option<Instant>, timeout: u64) -> Result<()> {
    if last_push.is_none_or(|t| t.elapsed() >= PUSH_EVERY) {
        if let Err(e) = push_new(ctx, api, owner.chat) {
            eprintln!("crewhall: telegram push: {e:#}");
        }
        *last_push = Some(Instant::now());
    }
    poll_once(ctx, api, owner, timeout)
}

fn get_updates(ctx: &Ctx, api: &Api, timeout: u64) -> Result<Vec<Value>> {
    let offset = load_state(ctx)?.offset;
    let got = api.call(
        "getUpdates",
        json!({"offset": offset, "timeout": timeout, "allowed_updates": ["message", "callback_query"]}),
    )?;
    Ok(got.as_array().cloned().unwrap_or_default())
}

fn next_offset(updates: &[Value], current: i64) -> i64 {
    updates
        .iter()
        .filter_map(|u| u["update_id"].as_i64())
        .map(|id| id + 1)
        .fold(current, i64::max)
}

/// Before `chat_id` is set: the chat and sender of the first `/start` in a private chat; nothing is answered. A
/// `/start` in a group names no owner, since anyone in the group could have sent it.
fn first_start(ctx: &Ctx, api: &Api) -> Result<Option<Owner>> {
    let updates = get_updates(ctx, api, POLL_SECS)?;
    let offset = next_offset(&updates, load_state(ctx)?.offset);
    update_state(ctx, |s| s.offset = offset)?;
    Ok(updates.iter().find_map(|u| {
        let m = &u["message"];
        let start = m["text"].as_str().is_some_and(|t| t.trim().starts_with("/start"));
        if !start || m["chat"]["type"].as_str() != Some("private") {
            return None;
        }
        Some(Owner {
            chat: m["chat"]["id"].as_i64()?,
            user: m["from"]["id"].as_i64()?,
        })
    }))
}

/// One `getUpdates` and its answers. An update counts only when both its chat and its sender are the owner's; any
/// other is skipped without a reply, and the offset moves past every update, so a bad one is never read again.
fn poll_once(ctx: &Ctx, api: &Api, owner: Owner, timeout: u64) -> Result<()> {
    let updates = get_updates(ctx, api, timeout)?;
    let mut state = load_state(ctx)?;
    for u in &updates {
        let result = if let Some(m) = u.get("message") {
            if !owner.sent(&m["chat"], &m["from"]) {
                continue;
            }
            on_text(ctx, &mut state.send_back, m["text"].as_str().unwrap_or("").trim())
        } else if let Some(q) = u.get("callback_query") {
            if !owner.sent(&q["message"]["chat"], &q["from"]) {
                continue;
            }
            if let Some(id) = q["id"].as_str() {
                // A press from long ago cannot be answered any more; the press itself still counts.
                report_failure(
                    api.call("answerCallbackQuery", json!({ "callback_query_id": id }))
                        .map(|_| ()),
                );
            }
            on_button(ctx, &mut state.send_back, q["data"].as_str().unwrap_or(""))
        } else {
            continue;
        };
        let replies = result.unwrap_or_else(|e| vec![(format!("Could not do that: {e:#}"), None)]);
        for (text, buttons) in replies {
            // A reply that fails is reported, never retried: the action is done and the offset must move on.
            report_failure(send(api, owner.chat, &text, buttons));
        }
    }
    let offset = next_offset(&updates, state.offset);
    let send_back = state.send_back;
    update_state(ctx, |s| {
        s.offset = offset;
        s.send_back = send_back;
    })
}

/// API errors are already token-free (see `Api::call`).
fn report_failure(r: Result<()>) {
    if let Err(e) = r {
        eprintln!("crewhall: telegram: {e:#}");
    }
}

type Reply = (String, Option<Value>);

fn one(text: impl Into<String>) -> Result<Vec<Reply>> {
    Ok(vec![(text.into(), None)])
}

fn on_text(ctx: &Ctx, send_back: &mut Option<String>, text: &str) -> Result<Vec<Reply>> {
    if text.is_empty() {
        return Ok(vec![]);
    }
    if !text.starts_with('/') {
        if let Some(task) = send_back.take() {
            let reason = text.to_string();
            tasks::send_back(
                ctx,
                &SendBackArgs {
                    task: task.clone(),
                    reason,
                },
            )?;
            return one(format!("{task} sent back."));
        }
        return new_task(ctx, text);
    }
    let (cmd, arg) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    let arg = arg.trim();
    // "/status@SomeBot" is the same command.
    match cmd.split('@').next().unwrap_or(cmd) {
        "/status" => one(status_text(&report::build(ctx)?)),
        "/summary" => one(summary_text(&report::build(ctx)?)),
        "/waiting" => {
            let r = report::build(ctx)?;
            if r.waiting.is_empty() {
                return one("Nothing waits for you.");
            }
            let tag = repo_tag(ctx);
            Ok(r.waiting.iter().map(|w| item(w, &tag)).collect())
        }
        "/mode" if arg.is_empty() => one(format!("Mode: {}", mode_name(report::load_settings(ctx)?.mode))),
        "/mode" => one(format!("Mode set to {}.", mode_name(report::set_mode(ctx, arg)?))),
        "/grant" if arg.is_empty() => one("Write /grant deploy or /grant restart, and the minutes if not 120."),
        "/grant" => {
            let (kind, minutes) = arg.split_once(char::is_whitespace).unwrap_or((arg, ""));
            let minutes = match minutes.trim() {
                "" => crate::guard::GRANT_MINUTES,
                m => m
                    .parse()
                    .map_err(|_| anyhow::anyhow!("minutes must be a number, not {m:?}"))?,
            };
            one(crate::guard::grant(ctx, kind, minutes, chrono::Local::now())?)
        }
        "/task" if arg.is_empty() => one("Write the task after /task, or send it as plain text."),
        "/task" => new_task(ctx, arg),
        "/help" | "/start" => one(help()),
        _ => one(format!("Unknown command.\n{}", help())),
    }
}

fn new_task(ctx: &Ctx, text: &str) -> Result<Vec<Reply>> {
    core::post(
        ctx,
        Message {
            id: String::new(),
            from: "owner".into(),
            to: "conductor".into(),
            kind: MessageKind::Note,
            task: None,
            body: format!("New task from the owner: {text}"),
            handover: None,
            created: String::new(),
            read_by: vec![],
        },
    )?;
    one("Sent to the conductor.")
}

/// Button data is `<repo tag>:<action>:<id>`. A button without this repository's tag (another project's, or one
/// sent before buttons carried a tag) does nothing.
fn on_button(ctx: &Ctx, send_back: &mut Option<String>, data: &str) -> Result<Vec<Reply>> {
    let tag = repo_tag(ctx);
    let Some(rest) = data.strip_prefix(&tag).and_then(|r| r.strip_prefix(':')) else {
        return one("This button belongs to another project.");
    };
    let Some((action, id)) = rest.split_once(':') else {
        bail!("unknown button");
    };
    match action {
        "done" => {
            report::resolve_owner_only(ctx, id, true)?;
            one("Recorded: you did it yourself. The worker was told.")
        }
        "decline" => {
            report::resolve_owner_only(ctx, id, false)?;
            one("Declined. The worker was told.")
        }
        "accept" => {
            tasks::accept(ctx, &TaskRef { task: id.into() })?;
            one(format!("{id} accepted."))
        }
        "back" => {
            *send_back = Some(id.to_string());
            one(format!("Why is {id} sent back? Send the reason as your next message."))
        }
        _ => bail!("unknown button"),
    }
}

/// Push each Alert and owner-only item not pushed before, with the same buttons as `/waiting`. A push that fails is
/// reported and skipped, so one item never stops the rest. One Telegram refuses (400) is marked pushed so it does
/// not block the queue; any other failure is tried again next round. The item stays in the owner's inbox either way.
fn push_new(ctx: &Ctx, api: &Api, chat: i64) -> Result<()> {
    let pushed = load_state(ctx)?.pushed;
    let tag = repo_tag(ctx);
    for w in report::build(ctx)?.waiting {
        let Some(id) = w.message.clone() else { continue };
        if !matches!(w.kind.as_str(), "alert" | "owner_only") || pushed.contains(&id) {
            continue;
        }
        let (text, buttons) = item(&w, &tag);
        if let Err(e) = send(api, chat, &text, buttons) {
            eprintln!("crewhall: telegram push of {id}: {e:#}");
            if !refused(&e) {
                continue;
            }
        }
        update_state(ctx, |s| s.pushed.push(id))?;
    }
    Ok(())
}

// ---------- the words ----------

fn mode_name(m: Mode) -> String {
    match m {
        Mode::Ask => "ask (you decide)".into(),
        Mode::Founder => format!("founder mode ({})", crate::setup::FOUNDER),
    }
}

fn status_text(r: &Report) -> String {
    let mut out = String::new();
    for w in &r.workers {
        let task = w
            .tasks
            .first()
            .map(|t| format!("{} {}", t.id, t.title))
            .unwrap_or_else(|| "no task".into());
        out.push_str(&format!("{} · {} · {task}\n", w.name, w.state));
    }
    let open = r.tasks.iter().filter(|t| t.state != "merged").count();
    out.push_str(&format!(
        "{} workers, {open} open tasks, {} waiting for you",
        r.workers.len(),
        r.waiting.len()
    ));
    out
}

fn summary_text(r: &Report) -> String {
    let today = chrono::Utc::now().format("%Y-%m-%d").to_string();
    let list = |pick: &dyn Fn(&TaskView) -> bool| {
        let ids: Vec<String> = r
            .tasks
            .iter()
            .filter(|t| pick(t))
            .map(|t| format!("{} {}", t.id, t.title))
            .collect();
        if ids.is_empty() {
            "none".to_string()
        } else {
            ids.join(", ")
        }
    };
    format!(
        "Merged today: {}\nOpen: {}\nWaiting for you: {}",
        list(&|t| t.state == "merged" && t.updated.starts_with(&today)),
        list(&|t| t.state != "merged"),
        r.waiting.len()
    )
}

/// One waiting item as a message, with buttons for an owner-only request or (in ask mode) a hand-over. Each
/// button's data starts with the repository's `tag`.
fn item(w: &WaitItem, tag: &str) -> Reply {
    let label = match w.kind.as_str() {
        "owner_only" => "Only you",
        "handover" => "Hand-over",
        "question" => "Question",
        "proposal" => "Proposal",
        "alert" => "Alert",
        _ => "Waiting",
    };
    let task = w.task.as_deref().map(|t| format!(" ({t})")).unwrap_or_default();
    let text = format!("{label} · {}{task}: {}", w.from, w.text);
    let button = |t: &str, d: String| json!({"text": t, "callback_data": format!("{tag}:{d}")});
    let buttons = match (w.kind.as_str(), &w.message, &w.task) {
        ("owner_only", Some(id), _) => Some(json!([
            button("Done it myself", format!("done:{id}")),
            button("Decline", format!("decline:{id}"))
        ])),
        ("handover", _, Some(t)) => Some(json!([
            button("Accept", format!("accept:{t}")),
            button("Send back", format!("back:{t}"))
        ])),
        _ => None,
    };
    (text, buttons)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::testing::{add_worker, env};
    use crate::core::{self, messages_for};
    use crate::model::{Message, MessageKind, RunState, Task, TaskState};
    use serde_json::{Value, json};
    use std::os::unix::fs::PermissionsExt;
    use std::sync::{Arc, Mutex};

    const TOKEN: &str = "123456:SECRET-token-value";
    const OWNER: i64 = 42;
    const ME: Owner = Owner {
        chat: OWNER,
        user: OWNER,
    };

    /// A fake Telegram API on 127.0.0.1. It records every call (method and JSON body) before answering, returns
    /// `updates` from the first getUpdates and an empty list after, and answers every other method at once.
    struct Fake {
        base: String,
        calls: Arc<Mutex<Vec<(String, String, Value)>>>,
        server: Arc<tiny_http::Server>,
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            self.server.unblock();
        }
    }

    impl Fake {
        fn start(updates: Value, fail: Option<&'static str>) -> Fake {
            Fake::failing(updates, move |method, _| (fail == Some(method)).then_some(401))
        }

        /// Like `start`, but `fail` picks the status (if any) each call is refused with, from its method and body.
        fn failing(updates: Value, fail: impl Fn(&str, &Value) -> Option<u16> + Send + 'static) -> Fake {
            let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
            let base = format!("http://{}", server.server_addr().to_ip().unwrap());
            let calls = Arc::new(Mutex::new(vec![]));
            let (s, c) = (server.clone(), calls.clone());
            std::thread::spawn(move || {
                let mut pending = Some(updates);
                for mut req in s.incoming_requests() {
                    let path = req.url().to_string();
                    let method = path.rsplit('/').next().unwrap_or("").to_string();
                    let mut body = String::new();
                    req.as_reader().read_to_string(&mut body).unwrap();
                    let body: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                    let refused = fail(&method, &body);
                    c.lock().unwrap().push((path, method.clone(), body));
                    let (code, answer) = if let Some(code) = refused {
                        (code, json!({"ok": false, "error_code": code, "description": "Refused"}))
                    } else if method == "getUpdates" {
                        (200, json!({"ok": true, "result": pending.take().unwrap_or(json!([]))}))
                    } else {
                        (200, json!({"ok": true, "result": true}))
                    };
                    let resp = tiny_http::Response::from_string(answer.to_string()).with_status_code(code);
                    let _ = req.respond(resp);
                }
            });
            Fake { base, calls, server }
        }

        fn sent(&self) -> Vec<Value> {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .filter(|(_, m, _)| m == "sendMessage")
                .map(|(_, _, b)| b.clone())
                .collect()
        }

        fn api(&self) -> Api {
            Api::new(&self.base, TOKEN)
        }
    }

    fn write_config(ctx: &Ctx, mode: u32) {
        write_config_for(ctx, mode, Some(OWNER));
    }

    fn write_config_for(ctx: &Ctx, mode: u32, chat: Option<i64>) {
        std::fs::create_dir_all(&ctx.config_home).unwrap();
        let p = config_path(ctx);
        let chat = chat.map(|c| format!("chat_id = {c}\n")).unwrap_or_default();
        std::fs::write(&p, format!("token = \"{TOKEN}\"\n{chat}")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    /// A text from user `chat` in their private chat (a private chat's id is the user's id).
    fn text_from(chat: i64, id: i64, text: &str) -> Value {
        json!({"update_id": id, "message": {"message_id": id,
            "chat": {"id": chat, "type": "private"}, "from": {"id": chat}, "text": text}})
    }

    /// Button data as this repository's buttons carry it.
    fn tagged(ctx: &Ctx, data: &str) -> String {
        format!("{}:{data}", repo_tag(ctx))
    }

    /// The owner pressing an inline button.
    fn press(id: i64, data: &str) -> Value {
        press_in(OWNER, id, data)
    }

    fn press_in(chat: i64, id: i64, data: &str) -> Value {
        json!({"update_id": id, "callback_query": {
            "id": format!("cb{id}"), "from": {"id": chat}, "data": data,
            "message": {"message_id": id, "chat": {"id": chat, "type": "private"}}}})
    }

    fn add_task(ctx: &Ctx, id: &str, title: &str, state: TaskState) {
        core::update_tasks(ctx, |t| {
            t.tasks.push(Task {
                id: id.into(),
                title: title.into(),
                worker: "ava".into(),
                branch: format!("feat/{}", id.to_lowercase()),
                worktree: "/tmp/x".into(),
                brief: format!("crew/briefs/{}.md", id.to_lowercase()),
                state,
                sha: Some("abc123".into()),
                created: crate::ctx::now(),
                updated: crate::ctx::now(),
            });
            Ok(())
        })
        .unwrap();
    }

    /// A task handed over by Ava, with its hand-over message in the conductor's inbox.
    fn handed_over(ctx: &Ctx, id: &str) {
        add_worker(ctx, "Ava");
        add_task(ctx, id, "Demo", TaskState::HandedOver);
        let mut m = msg(
            "ava",
            "conductor",
            MessageKind::Handover,
            &format!("{id} verified at abc123"),
        );
        m.task = Some(id.into());
        core::post(ctx, m).unwrap();
    }

    fn task_state(ctx: &Ctx, id: &str) -> TaskState {
        let mut t = core::load_tasks(ctx).unwrap();
        core::find_task(&mut t, id).unwrap().state
    }

    fn texts(fake: &Fake) -> Vec<String> {
        fake.sent()
            .iter()
            .map(|b| b["text"].as_str().unwrap().to_string())
            .collect()
    }

    fn msg(from: &str, to: &str, kind: MessageKind, body: &str) -> Message {
        Message {
            id: String::new(),
            from: from.into(),
            to: to.into(),
            kind,
            task: Some("R1".into()),
            body: body.into(),
            handover: None,
            created: String::new(),
            read_by: vec![],
        }
    }

    #[test]
    fn notify_posts_an_owner_alert_and_sends_it_to_the_chat() {
        let e = env();
        std::fs::write(e.ctx.crew.join("settings.toml"), "telegram = true\n").unwrap();
        write_config(&e.ctx, 0o600);
        let fake = Fake::start(json!([]), None);
        notify_with(&e.ctx, "main is red", &fake.base).unwrap();

        let owner = messages_for(&e.ctx, "owner", true).unwrap();
        assert_eq!(owner.len(), 1);
        assert_eq!(owner[0].kind, MessageKind::Alert);
        assert_eq!(owner[0].from, "crewhall");
        assert_eq!(owner[0].body, "main is red");
        let sent = fake.sent();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["chat_id"], json!(OWNER));
        assert!(sent[0]["text"].as_str().unwrap().contains("main is red"));

        // The bot does not push the same alert a second time.
        push_new(&e.ctx, &fake.api(), OWNER).unwrap();
        assert_eq!(fake.sent().len(), 1);
    }

    #[test]
    fn notify_with_telegram_off_only_posts_the_alert() {
        let e = env();
        write_config(&e.ctx, 0o600);
        let fake = Fake::start(json!([]), None);
        notify_with(&e.ctx, "budget reached", &fake.base).unwrap();
        assert_eq!(messages_for(&e.ctx, "owner", true).unwrap().len(), 1);
        assert!(fake.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn another_chat_gets_no_reply_and_the_owner_gets_the_worker_lines() {
        let e = env();
        add_worker(&e.ctx, "Ava");
        core::write_state(&e.ctx, "ava", RunState::Busy, "UserPromptSubmit", None).unwrap();
        add_task(&e.ctx, "R7", "Telegram bot", TaskState::Running);
        let fake = Fake::start(
            json!([text_from(99, 1, "/status"), text_from(OWNER, 2, "/status")]),
            None,
        );
        poll_once(&e.ctx, &fake.api(), ME, 0).unwrap();

        let sent = fake.sent();
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(sent[0]["chat_id"], json!(OWNER));
        let text = sent[0]["text"].as_str().unwrap();
        assert!(text.contains("Ava · busy · R7 Telegram bot"), "{text}");

        // The offset moved past both updates, so neither is read again.
        let state: Value =
            serde_json::from_str(&std::fs::read_to_string(e.ctx.run_dir().join("telegram.json")).unwrap()).unwrap();
        assert_eq!(state["offset"], json!(3));
    }

    #[test]
    fn decline_resolves_the_owner_only_request_and_tells_the_worker() {
        let e = env();
        add_worker(&e.ctx, "Ava");
        let id = core::post(
            &e.ctx,
            msg("ava", "owner", MessageKind::OwnerOnly, "push to main\nmore"),
        )
        .unwrap();
        let fake = Fake::start(json!([press(5, &tagged(&e.ctx, &format!("decline:{id}")))]), None);
        poll_once(&e.ctx, &fake.api(), ME, 0).unwrap();

        let told = messages_for(&e.ctx, "ava", true).unwrap();
        assert_eq!(told.len(), 1);
        assert_eq!(told[0].from, "owner");
        assert!(told[0].body.starts_with("The owner declined: push to main"));
        assert!(crate::report::build(&e.ctx).unwrap().waiting.is_empty());
        assert!(
            fake.calls
                .lock()
                .unwrap()
                .iter()
                .any(|(_, m, _)| m == "answerCallbackQuery")
        );
    }

    #[test]
    fn plain_text_reaches_the_conductor_as_a_note_from_the_owner() {
        let e = env();
        let fake = Fake::start(json!([text_from(OWNER, 1, "add a dark mode")]), None);
        poll_once(&e.ctx, &fake.api(), ME, 0).unwrap();

        let got = messages_for(&e.ctx, "conductor", true).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].kind, MessageKind::Note);
        assert_eq!(got[0].from, "owner");
        assert_eq!(got[0].body, "New task from the owner: add a dark mode");
        assert_eq!(fake.sent()[0]["text"], json!("Sent to the conductor."));
    }

    #[test]
    fn a_failed_reply_still_moves_the_offset_so_nothing_is_done_twice() {
        let e = env();
        let fake = Fake::start(
            json!([text_from(OWNER, 1, "first"), text_from(OWNER, 2, "second")]),
            Some("sendMessage"),
        );
        poll_once(&e.ctx, &fake.api(), ME, 0).unwrap();
        poll_once(&e.ctx, &fake.api(), ME, 0).unwrap();

        assert_eq!(messages_for(&e.ctx, "conductor", true).unwrap().len(), 2);
        assert_eq!(load_state(&e.ctx).unwrap().offset, 3);
    }

    #[test]
    fn a_round_pushes_only_when_the_push_is_due_and_polls_every_time() {
        let e = env();
        add_worker(&e.ctx, "Ava");
        core::post(&e.ctx, msg("ava", "owner", MessageKind::OwnerOnly, "push to main")).unwrap();
        let fake = Fake::start(json!([]), None);
        let api = fake.api();
        let mut last = None;
        round(&e.ctx, &api, ME, &mut last, 0).unwrap();
        assert_eq!(texts(&fake), vec!["Only you · ava (R1): push to main"]);

        let mut alert = msg("crewhall", "owner", MessageKind::Alert, "main is red");
        alert.task = None;
        core::post(&e.ctx, alert).unwrap();
        round(&e.ctx, &api, ME, &mut last, 0).unwrap();
        assert_eq!(fake.sent().len(), 1, "the push is not due yet");

        last = Instant::now().checked_sub(PUSH_EVERY);
        round(&e.ctx, &api, ME, &mut last, 0).unwrap();
        assert_eq!(texts(&fake)[1], "Alert · crewhall: main is red");
        assert_eq!(fake.sent().len(), 2);
        let polls = fake
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, m, _)| m == "getUpdates")
            .count();
        assert_eq!(polls, 3);
    }

    #[test]
    fn without_a_chat_id_the_first_start_gives_the_chat_id_and_nothing_is_answered() {
        let e = env();
        write_config_for(&e.ctx, 0o600, None);
        let fake = Fake::start(json!([text_from(99, 1, "hello"), text_from(77, 2, "/start")]), None);
        assert_eq!(
            first_start(&e.ctx, &fake.api()).unwrap(),
            Some(Owner { chat: 77, user: 77 })
        );
        assert!(fake.sent().is_empty());
        assert_eq!(load_state(&e.ctx).unwrap().offset, 3);

        // The command itself returns after the first /start, reading from the saved offset.
        let fake = Fake::start(json!([text_from(77, 3, "/start")]), None);
        run_with(&e.ctx, &TelegramCmd::Run, &fake.base).unwrap();
        assert!(fake.sent().is_empty());
        let calls = fake.calls.lock().unwrap();
        assert_eq!(calls[0].1, "getUpdates");
        assert_eq!(calls[0].2["offset"], json!(3));
    }

    #[test]
    fn telegram_test_sends_the_connected_line_to_the_owner() {
        let e = env();
        write_config(&e.ctx, 0o600);
        let fake = Fake::start(json!([]), None);
        run_with(&e.ctx, &TelegramCmd::Test, &fake.base).unwrap();
        let sent = fake.sent();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["chat_id"], json!(OWNER));
        assert_eq!(sent[0]["text"], json!("Crewhall is connected to repo."));

        write_config_for(&e.ctx, 0o600, None);
        let err = run_with(&e.ctx, &TelegramCmd::Test, &fake.base).err().unwrap();
        assert!(format!("{err:#}").contains("no chat_id"), "{err:#}");
        assert_eq!(fake.sent().len(), 1);
    }

    #[test]
    fn summary_lists_merged_today_open_and_waiting() {
        let e = env();
        add_worker(&e.ctx, "Ava");
        add_task(&e.ctx, "R1", "Login page", TaskState::Merged);
        add_task(&e.ctx, "R2", "Telegram bot", TaskState::Running);
        core::post(&e.ctx, msg("ava", "owner", MessageKind::OwnerOnly, "push to main")).unwrap();
        let fake = Fake::start(json!([text_from(OWNER, 1, "/summary")]), None);
        poll_once(&e.ctx, &fake.api(), ME, 0).unwrap();
        assert_eq!(
            texts(&fake),
            vec!["Merged today: R1 Login page\nOpen: R2 Telegram bot\nWaiting for you: 1"]
        );
    }

    #[test]
    fn waiting_sends_each_item_with_its_buttons() {
        let e = env();
        handed_over(&e.ctx, "R2");
        let id = core::post(&e.ctx, msg("ava", "owner", MessageKind::OwnerOnly, "push to main")).unwrap();
        let fake = Fake::start(json!([text_from(OWNER, 1, "/waiting")]), None);
        poll_once(&e.ctx, &fake.api(), ME, 0).unwrap();

        let sent = fake.sent();
        assert_eq!(sent.len(), 2, "{sent:?}");
        let find = |start: &str| {
            sent.iter()
                .find(|b| b["text"].as_str().unwrap().starts_with(start))
                .unwrap_or_else(|| panic!("no message starting {start:?} in {sent:?}"))
                .clone()
        };
        let row = |b: &Value, i: usize| {
            let k = &b["reply_markup"]["inline_keyboard"][0][i];
            (
                k["text"].as_str().unwrap().to_string(),
                k["callback_data"].as_str().unwrap().to_string(),
            )
        };
        let handover = find("Hand-over · ava (R2): R2 verified at abc123");
        let tag = |d: &str| tagged(&e.ctx, d);
        assert_eq!(row(&handover, 0), ("Accept".into(), tag("accept:R2")));
        assert_eq!(row(&handover, 1), ("Send back".into(), tag("back:R2")));
        let only = find("Only you · ava (R1): push to main");
        assert_eq!(row(&only, 0), ("Done it myself".into(), tag(&format!("done:{id}"))));
        assert_eq!(row(&only, 1), ("Decline".into(), tag(&format!("decline:{id}"))));
    }

    #[test]
    fn mode_shows_and_sets_who_decides() {
        let e = env();
        let fake = Fake::start(
            json!([
                text_from(OWNER, 1, "/mode"),
                text_from(OWNER, 2, "/mode auto"),
                text_from(OWNER, 3, "/mode maybe"),
                text_from(OWNER, 4, "/mode founder")
            ]),
            None,
        );
        poll_once(&e.ctx, &fake.api(), ME, 0).unwrap();
        let t = texts(&fake);
        assert_eq!(t[0], "Mode: ask (you decide)");
        let founder = format!("founder mode ({})", crate::setup::FOUNDER);
        assert_eq!(t[1], format!("Mode set to {founder}."));
        assert!(
            t[2].starts_with("Could not do that: mode must be ask or founder"),
            "{}",
            t[2]
        );
        assert_eq!(t[3], format!("Mode set to {founder}."));
        assert_eq!(report::load_settings(&e.ctx).unwrap().mode, Mode::Founder);
    }

    // R18a item 3: the owner grants a one-time deploy or restart from the chat.
    #[test]
    fn r18a_the_owner_grants_once_from_telegram() {
        let e = env();
        let fake = Fake::start(
            json!([
                text_from(OWNER, 1, "/grant deploy"),
                text_from(OWNER, 2, "/grant restart 15"),
                text_from(OWNER, 3, "/grant delete"),
                text_from(OWNER, 4, "/grant")
            ]),
            None,
        );
        poll_once(&e.ctx, &fake.api(), ME, 0).unwrap();
        let t = texts(&fake);
        assert!(t[0].starts_with("Granted once: deploy, for 120 minutes"), "{}", t[0]);
        assert!(t[1].starts_with("Granted once: restart, for 15 minutes"), "{}", t[1]);
        assert!(
            t[2].starts_with("Could not do that: a grant is for deploy or restart"),
            "{}",
            t[2]
        );
        assert!(t[3].starts_with("Write /grant deploy or /grant restart"), "{}", t[3]);
        let kinds: Vec<_> = crate::guard::active_grants(&e.ctx, chrono::Local::now())
            .unwrap()
            .into_iter()
            .map(|g| g.kind)
            .collect();
        assert_eq!(
            kinds,
            [crate::model::GrantKind::Deploy, crate::model::GrantKind::Restart]
        );
    }

    #[test]
    fn done_button_settles_once_and_a_press_from_another_chat_does_nothing() {
        let e = env();
        add_worker(&e.ctx, "Ava");
        let id = core::post(&e.ctx, msg("ava", "owner", MessageKind::OwnerOnly, "push to main")).unwrap();
        let done = tagged(&e.ctx, &format!("done:{id}"));
        let fake = Fake::start(json!([press_in(99, 1, &done), press(2, &done), press(3, &done)]), None);
        poll_once(&e.ctx, &fake.api(), ME, 0).unwrap();

        let told = messages_for(&e.ctx, "ava", true).unwrap();
        assert_eq!(told.len(), 1, "one note, from the owner's first press only");
        assert!(told[0].body.starts_with("The owner did it by hand: push to main"));
        let t = texts(&fake);
        assert_eq!(t.len(), 2, "{t:?}");
        assert_eq!(t[0], "Recorded: you did it yourself. The worker was told.");
        assert!(t[1].contains("already settled"), "{}", t[1]);
        let answered = fake
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, m, _)| m == "answerCallbackQuery")
            .count();
        assert_eq!(answered, 2, "the other chat's press is not even answered");
    }

    #[test]
    fn accept_button_accepts_the_task_and_it_stops_waiting() {
        let e = env();
        handed_over(&e.ctx, "R2");
        let fake = Fake::start(
            json!([press(1, &tagged(&e.ctx, "accept:R2")), text_from(OWNER, 2, "/waiting")]),
            None,
        );
        poll_once(&e.ctx, &fake.api(), ME, 0).unwrap();
        assert_eq!(task_state(&e.ctx, "R2"), TaskState::Accepted);
        assert_eq!(texts(&fake), vec!["R2 accepted.", "Nothing waits for you."]);
    }

    #[test]
    fn send_back_button_takes_the_next_text_as_the_reason() {
        let e = env();
        handed_over(&e.ctx, "R2");
        let fake = Fake::start(json!([press(1, &tagged(&e.ctx, "back:R2"))]), None);
        poll_once(&e.ctx, &fake.api(), ME, 0).unwrap();
        assert_eq!(
            texts(&fake),
            vec!["Why is R2 sent back? Send the reason as your next message."]
        );
        assert_eq!(task_state(&e.ctx, "R2"), TaskState::HandedOver);

        // The reason arrives in a later poll: the pending send-back was kept in telegram.json.
        let fake = Fake::start(json!([text_from(OWNER, 2, "the tests are missing")]), None);
        poll_once(&e.ctx, &fake.api(), ME, 0).unwrap();
        assert_eq!(texts(&fake), vec!["R2 sent back."]);
        assert_eq!(task_state(&e.ctx, "R2"), TaskState::SentBack);
        let told = messages_for(&e.ctx, "ava", true).unwrap();
        assert_eq!(told.len(), 1);
        assert_eq!(told[0].kind, MessageKind::SendBack);
        assert_eq!(told[0].body, "R2 sent back: the tests are missing");
        assert!(
            messages_for(&e.ctx, "conductor", true).unwrap().is_empty(),
            "the reason is not a new task"
        );
        assert_eq!(load_state(&e.ctx).unwrap().send_back, None);
    }

    #[test]
    fn new_owner_only_items_are_pushed_once_with_buttons() {
        let e = env();
        add_worker(&e.ctx, "Ava");
        let id = core::post(&e.ctx, msg("ava", "owner", MessageKind::OwnerOnly, "push to main")).unwrap();
        let fake = Fake::start(json!([]), None);
        push_new(&e.ctx, &fake.api(), OWNER).unwrap();
        push_new(&e.ctx, &fake.api(), OWNER).unwrap();

        let sent = fake.sent();
        assert_eq!(sent.len(), 1);
        let row = &sent[0]["reply_markup"]["inline_keyboard"][0];
        assert_eq!(row[0]["text"], json!("Done it myself"));
        assert_eq!(row[1]["callback_data"], json!(tagged(&e.ctx, &format!("decline:{id}"))));
    }

    #[test]
    fn a_config_readable_by_others_is_refused_without_the_token() {
        let e = env();
        write_config(&e.ctx, 0o644);
        let err = load_config(&config_path(&e.ctx)).err().unwrap();
        assert!(format!("{err:#}").contains("chmod 600"), "{err:#}");
        assert!(!format!("{err:#} {err:?}").contains(TOKEN));
    }

    #[test]
    fn api_errors_never_contain_the_token() {
        let fake = Fake::start(json!([]), Some("sendMessage"));
        let err = fake
            .api()
            .call("sendMessage", json!({"chat_id": OWNER, "text": "x"}))
            .err()
            .unwrap();
        let shown = format!("{err:#} {err:?}");
        assert!(shown.contains("401"), "{shown}");
        assert!(!shown.contains(TOKEN), "{shown}");

        // A refused connection names no URL either.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let err = Api::new(&format!("http://127.0.0.1:{port}"), TOKEN)
            .call("getMe", json!({}))
            .err()
            .unwrap();
        assert!(!format!("{err:#} {err:?}").contains(TOKEN));

        // A broken telegram.toml is refused without echoing its lines.
        let e = env();
        std::fs::create_dir_all(&e.ctx.config_home).unwrap();
        let p = config_path(&e.ctx);
        std::fs::write(&p, format!("token = {TOKEN}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
        let err = load_config(&p).err().unwrap();
        assert!(!format!("{err:#} {err:?}").contains("SECRET"));
    }

    // R16 item 11: the owner comes from a private /start only, and every update must match chat and sender.
    #[test]
    fn the_owner_is_learned_from_a_private_start_and_every_update_must_match_chat_and_sender() {
        let e = env();
        write_config_for(&e.ctx, 0o600, None);
        let group_start = json!({"update_id": 1, "message": {"message_id": 1,
            "chat": {"id": -100, "type": "group"}, "from": {"id": 55}, "text": "/start"}});
        let fake = Fake::start(json!([group_start.clone()]), None);
        assert_eq!(
            first_start(&e.ctx, &fake.api()).unwrap(),
            None,
            "a group /start names no owner"
        );

        let fake = Fake::start(json!([group_start, text_from(77, 2, "/start")]), None);
        run_with(&e.ctx, &TelegramCmd::Run, &fake.base).unwrap();
        assert!(fake.sent().is_empty());
        let p = config_path(&e.ctx);
        assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        let cfg = load_config(&p).unwrap();
        assert_eq!(cfg.token, TOKEN);
        assert_eq!(cfg.owner(), Some(Owner { chat: 77, user: 77 }));
        let saved = std::fs::read_to_string(&p).unwrap();
        assert!(
            saved.contains("chat_id = 77") && saved.contains("user_id = 77"),
            "{saved}"
        );

        // An older config with only chat_id answers the owner in that private chat.
        write_config(&e.ctx, 0o600);
        assert_eq!(load_config(&p).unwrap().owner(), Some(ME));

        // The owner's chat id with another sender, or with no sender, is ignored without a reply or an answer.
        let other_sender = json!({"update_id": 3, "message": {"message_id": 3,
            "chat": {"id": OWNER, "type": "group"}, "from": {"id": 99}, "text": "/status"}});
        let no_sender = json!({"update_id": 4, "message": {"message_id": 4,
            "chat": {"id": OWNER, "type": "private"}, "text": "/status"}});
        let other_press = json!({"update_id": 5, "callback_query": {"id": "cb5", "from": {"id": 99},
            "data": tagged(&e.ctx, "accept:R2"), "message": {"message_id": 5, "chat": {"id": OWNER}}}});
        let fake = Fake::start(
            json!([other_sender, no_sender, other_press, text_from(OWNER, 6, "/help")]),
            None,
        );
        poll_once(&e.ctx, &fake.api(), ME, 0).unwrap();
        assert_eq!(texts(&fake), vec![help()]);
        assert!(
            !fake
                .calls
                .lock()
                .unwrap()
                .iter()
                .any(|(_, m, _)| m == "answerCallbackQuery")
        );
        assert_eq!(load_state(&e.ctx).unwrap().offset, 7);
    }

    // R16 item 12: one bot per token, and a button from another repository does nothing.
    #[test]
    fn one_bot_per_token_and_a_button_from_another_project_does_nothing() {
        let a = env();
        let other = env();
        let b = Ctx {
            config_home: a.ctx.config_home.clone(),
            ..other.ctx.clone()
        };
        let err = bot_lock(&a.ctx, TOKEN, || bot_lock(&b, TOKEN, || Ok(())))
            .err()
            .unwrap();
        assert_eq!(
            format!("{err:#}"),
            format!("the bot is already running for {}", a.ctx.root.display())
        );
        // Another token runs beside it, and a lock given back is free again.
        bot_lock(&a.ctx, TOKEN, || bot_lock(&b, "777:another-token", || Ok(()))).unwrap();
        bot_lock(&b, TOKEN, || Ok(())).unwrap();
        for f in std::fs::read_dir(&a.ctx.config_home).unwrap() {
            let f = f.unwrap();
            let name = f.file_name().to_string_lossy().into_owned();
            let body = std::fs::read_to_string(f.path()).unwrap_or_default();
            assert!(!name.contains("SECRET") && !body.contains("SECRET"), "{name}: {body}");
        }

        add_worker(&a.ctx, "Ava");
        let id = core::post(&a.ctx, msg("ava", "owner", MessageKind::OwnerOnly, "push to main")).unwrap();
        let tag = repo_tag(&a.ctx);
        assert_eq!(tag.len(), 8);
        assert!(tag.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(tag, repo_tag(&b));
        let fake = Fake::start(
            json!([
                press(1, &tagged(&b, &format!("done:{id}"))),
                press(2, &format!("done:{id}"))
            ]),
            None,
        );
        poll_once(&a.ctx, &fake.api(), ME, 0).unwrap();
        assert_eq!(texts(&fake), vec!["This button belongs to another project."; 2]);
        assert!(messages_for(&a.ctx, "ava", true).unwrap().is_empty());
        assert_eq!(report::build(&a.ctx).unwrap().waiting.len(), 1);
    }

    // R16 item 13: a failed push is skipped, a refused one is marked sent, and a long body is cut.
    #[test]
    fn a_failed_push_is_skipped_a_refused_one_is_marked_sent_and_a_long_body_is_cut() {
        let e = env();
        add_worker(&e.ctx, "Ava");
        let refused = core::post(&e.ctx, msg("ava", "owner", MessageKind::OwnerOnly, "refused item")).unwrap();
        let flaky = core::post(&e.ctx, msg("ava", "owner", MessageKind::OwnerOnly, "flaky item")).unwrap();
        let long = format!("long {}", "é".repeat(5000));
        let fine = core::post(&e.ctx, msg("ava", "owner", MessageKind::OwnerOnly, &long)).unwrap();
        let fake = Fake::failing(json!([]), |method, body| {
            let text = body["text"].as_str().unwrap_or("");
            match method {
                "sendMessage" if text.contains("refused item") => Some(400),
                "sendMessage" if text.contains("flaky item") => Some(502),
                _ => None,
            }
        });
        push_new(&e.ctx, &fake.api(), OWNER).unwrap();
        assert_eq!(fake.sent().len(), 3, "every item was tried");
        let pushed = load_state(&e.ctx).unwrap().pushed;
        assert!(pushed.contains(&refused) && pushed.contains(&fine), "{pushed:?}");
        assert!(!pushed.contains(&flaky), "{pushed:?}");
        let cut = texts(&fake).pop().unwrap();
        assert_eq!(cut.chars().count(), 4000);
        assert!(
            cut.starts_with("Only you · ava (R1): long éé") && cut.ends_with("é…"),
            "{cut}"
        );

        // Only the item that failed for now is tried again.
        push_new(&e.ctx, &fake.api(), OWNER).unwrap();
        let sent = texts(&fake);
        assert_eq!(sent.len(), 4);
        assert!(sent[3].contains("flaky item"), "{}", sent[3]);
    }

    // R16 item 14: the command list Telegram shows after "/" is built from the same list as /help.
    #[test]
    fn the_commands_are_registered_from_the_same_list_as_help() {
        let fake = Fake::start(json!([]), None);
        set_commands(&fake.api()).unwrap();
        let calls = fake.calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert_eq!(calls[0].1, "setMyCommands");
        let commands = calls[0].2["commands"].as_array().unwrap().clone();
        let names: Vec<&str> = commands.iter().map(|c| c["command"].as_str().unwrap()).collect();
        assert_eq!(names, ["status", "summary", "waiting", "mode", "grant", "task", "help"]);
        let help = help();
        for c in &commands {
            let (name, desc) = (c["command"].as_str().unwrap(), c["description"].as_str().unwrap());
            assert!(
                help.lines()
                    .any(|l| l.starts_with(&format!("/{name}")) && l.ends_with(&format!(" - {desc}"))),
                "/{name} - {desc} is not in /help:\n{help}"
            );
        }
        assert_eq!(
            help,
            "/status - workers and counts\n/summary - merged today, open, waiting for you\n\
             /waiting - each item that waits for you\n/mode - show the mode; /mode ask or /mode founder sets it\n\
             /grant deploy|restart [minutes] - let the crew deploy or restart once (default 120 minutes)\n\
             /task <text> - a new task for the conductor (plain text works too)\n/help - this list"
        );

        // A refusal is an error for the caller to report; it does not panic.
        let fake = Fake::start(json!([]), Some("setMyCommands"));
        let err = set_commands(&fake.api()).err().unwrap();
        assert!(format!("{err:#}").contains("setMyCommands failed: 401"), "{err:#}");
    }
}
