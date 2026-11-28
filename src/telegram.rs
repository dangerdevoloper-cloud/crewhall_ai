//! Notifications and the Telegram bot (D14.2, D15). Owner: Ivy.
//!
//! The bot answers only the owner's chat. Every reply is built from `report::build` fields (names, ids, titles,
//! states, first lines), so no code, secrets or customer data pass through Telegram. The token lives only in
//! `<config home>/telegram.toml` and never reaches output, logs or errors.

use anyhow::{Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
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

const HELP: &str = "/status - workers and counts\n/summary - merged today, open, waiting for you\n\
/waiting - each item that waits for you\n/mode - show the mode; /mode ask or /mode auto sets it\n\
/task <text> - a new task for the conductor (plain text works too)\n/help - this list";

/// Send a notification to the owner: always an inbox Alert, and Telegram when it is on and configured. A failed
/// send is reported on stderr and the Alert stays, so a caller such as the tick does not stop on an outage.
pub fn notify(ctx: &Ctx, text: &str) -> Result<()> {
    notify_with(ctx, text, &api_base())
}

pub fn run(ctx: &Ctx, c: &TelegramCmd) -> Result<()> {
    let path = config_path(ctx);
    let cfg = load_config(&path)?;
    let api = Api::new(&api_base(), &cfg.token);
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
        TelegramCmd::Run => match cfg.chat_id {
            Some(chat) => serve(ctx, &api, chat),
            None => {
                println!("No chat_id in {} yet: send /start to the bot.", path.display());
                loop {
                    if let Some(chat) = first_start(ctx, &api)? {
                        println!("Your chat id is {chat}. Add `chat_id = {chat}` to {}.", path.display());
                        return Ok(());
                    }
                }
            }
        },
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
}

#[derive(Deserialize)]
struct RawConfig {
    token: String,
    chat_id: Option<i64>,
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
    })
}

fn require_chat(cfg: &Config) -> Result<i64> {
    cfg.chat_id
        .ok_or_else(|| anyhow!("no chat_id in telegram.toml: run `crewhall telegram run` and send /start to the bot"))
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
                bail!(
                    "Telegram {method} failed: {code} {}",
                    desc.replace(&self.token, "<token>")
                );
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

/// Plain text on purpose: no parse_mode, so underscores in states and titles never break a message.
fn send(api: &Api, chat: i64, text: &str, buttons: Option<Value>) -> Result<()> {
    let mut body = json!({"chat_id": chat, "text": text});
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

fn serve(ctx: &Ctx, api: &Api, chat: i64) -> Result<()> {
    println!("Telegram bot running for chat {chat}; stop it with Ctrl-C.");
    let mut last_push: Option<Instant> = None;
    loop {
        if last_push.is_none_or(|t| t.elapsed() >= PUSH_EVERY) {
            if let Err(e) = push_new(ctx, api, chat) {
                eprintln!("crewhall: telegram push: {e:#}");
            }
            last_push = Some(Instant::now());
        }
        if let Err(e) = poll_once(ctx, api, chat, POLL_SECS) {
            eprintln!("crewhall: telegram: {e:#}");
            std::thread::sleep(Duration::from_secs(5));
        }
    }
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

/// Before `chat_id` is set: the chat id of the first `/start`; nothing is answered.
fn first_start(ctx: &Ctx, api: &Api) -> Result<Option<i64>> {
    let updates = get_updates(ctx, api, POLL_SECS)?;
    let offset = next_offset(&updates, load_state(ctx)?.offset);
    update_state(ctx, |s| s.offset = offset)?;
    Ok(updates.iter().find_map(|u| {
        let m = &u["message"];
        let start = m["text"].as_str().is_some_and(|t| t.trim().starts_with("/start"));
        if start { m["chat"]["id"].as_i64() } else { None }
    }))
}

/// One `getUpdates` and its answers. Updates from any chat but the owner's are skipped without a reply, and the
/// offset moves past every update, so a bad one is never read again.
fn poll_once(ctx: &Ctx, api: &Api, chat: i64, timeout: u64) -> Result<()> {
    let updates = get_updates(ctx, api, timeout)?;
    let mut state = load_state(ctx)?;
    for u in &updates {
        let result = if let Some(m) = u.get("message") {
            if m["chat"]["id"].as_i64() != Some(chat) {
                continue;
            }
            on_text(ctx, &mut state.send_back, m["text"].as_str().unwrap_or("").trim())
        } else if let Some(q) = u.get("callback_query") {
            if q["message"]["chat"]["id"].as_i64() != Some(chat) {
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
            report_failure(send(api, chat, &text, buttons));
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
            Ok(r.waiting.iter().map(item).collect())
        }
        "/mode" if arg.is_empty() => one(format!("Mode: {}", mode_name(report::load_settings(ctx)?.mode))),
        "/mode" => one(format!("Mode set to {}.", mode_name(report::set_mode(ctx, arg)?))),
        "/task" if arg.is_empty() => one("Write the task after /task, or send it as plain text."),
        "/task" => new_task(ctx, arg),
        "/help" | "/start" => one(HELP),
        _ => one(format!("Unknown command.\n{HELP}")),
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

fn on_button(ctx: &Ctx, send_back: &mut Option<String>, data: &str) -> Result<Vec<Reply>> {
    let Some((action, id)) = data.split_once(':') else {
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

/// Push each Alert and owner-only item not pushed before, with the same buttons as `/waiting`.
fn push_new(ctx: &Ctx, api: &Api, chat: i64) -> Result<()> {
    let pushed = load_state(ctx)?.pushed;
    for w in report::build(ctx)?.waiting {
        let Some(id) = w.message.clone() else { continue };
        if !matches!(w.kind.as_str(), "alert" | "owner_only") || pushed.contains(&id) {
            continue;
        }
        let (text, buttons) = item(&w);
        send(api, chat, &text, buttons)?;
        update_state(ctx, |s| s.pushed.push(id))?;
    }
    Ok(())
}

// ---------- the words ----------

fn mode_name(m: Mode) -> &'static str {
    match m {
        Mode::Ask => "ask (you decide)",
        Mode::Auto => "auto (the conductor decides)",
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

/// One waiting item as a message, with buttons for an owner-only request or (in ask mode) a hand-over.
fn item(w: &WaitItem) -> Reply {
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
    let button = |t: &str, d: String| json!({"text": t, "callback_data": d});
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
                    c.lock().unwrap().push((path, method.clone(), body));
                    let (code, answer) = if fail == Some(method.as_str()) {
                        (
                            401,
                            json!({"ok": false, "error_code": 401, "description": "Unauthorized"}),
                        )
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
        std::fs::create_dir_all(&ctx.config_home).unwrap();
        let p = config_path(ctx);
        std::fs::write(&p, format!("token = \"{TOKEN}\"\nchat_id = {OWNER}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    fn text_from(chat: i64, id: i64, text: &str) -> Value {
        json!({"update_id": id, "message": {"message_id": id, "chat": {"id": chat}, "text": text}})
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
        core::update_tasks(&e.ctx, |t| {
            t.tasks.push(Task {
                id: "R7".into(),
                title: "Telegram bot".into(),
                worker: "ava".into(),
                branch: "feat/r7-telegram".into(),
                worktree: "/tmp/x".into(),
                brief: "crew/briefs/r7-telegram.md".into(),
                state: TaskState::Running,
                sha: None,
                created: crate::ctx::now(),
                updated: crate::ctx::now(),
            });
            Ok(())
        })
        .unwrap();
        let fake = Fake::start(
            json!([text_from(99, 1, "/status"), text_from(OWNER, 2, "/status")]),
            None,
        );
        poll_once(&e.ctx, &fake.api(), OWNER, 0).unwrap();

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
        let fake = Fake::start(
            json!([{"update_id": 5, "callback_query": {
                "id": "cb1", "from": {"id": OWNER}, "data": format!("decline:{id}"),
                "message": {"message_id": 9, "chat": {"id": OWNER}}}}]),
            None,
        );
        poll_once(&e.ctx, &fake.api(), OWNER, 0).unwrap();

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
        poll_once(&e.ctx, &fake.api(), OWNER, 0).unwrap();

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
        poll_once(&e.ctx, &fake.api(), OWNER, 0).unwrap();
        poll_once(&e.ctx, &fake.api(), OWNER, 0).unwrap();

        assert_eq!(messages_for(&e.ctx, "conductor", true).unwrap().len(), 2);
        assert_eq!(load_state(&e.ctx).unwrap().offset, 3);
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
        assert_eq!(row[1]["callback_data"], json!(format!("decline:{id}")));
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
}
