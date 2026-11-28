//! `crewhall mcp`: an MCP server over stdio (JSON-RPC 2.0), one JSON object per line. Owner: Finn.
//!
//! Workers and the conductor ask short questions (who owns a file, what is in my inbox, what did the gate say) and get
//! a few lines back instead of reading long files (D6). Only JSON-RPC replies go to stdout.

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::fs::{self, File};
use std::io::{BufRead, Write};
use std::os::fd::AsFd;
use std::path::Path;

use crate::claims::{self, CONDUCTOR};
use crate::cli::{ClaimArgs, HandoverArgs};
use crate::core;
use crate::ctx::Ctx;
use crate::model::{GateResult, Message, MessageKind, StepResult};
use crate::{inbox, report, store, tasks};

/// Serve stdin to stdout until stdin closes. The caller is `CREWHALL_WORKER`, else the conductor.
pub fn run() -> Result<()> {
    let dir = std::env::current_dir()?;
    let caller = std::env::var("CREWHALL_WORKER")
        .ok()
        .filter(|w| !w.trim().is_empty())
        .unwrap_or_else(|| CONDUCTOR.to_string());
    let mut out = File::from(std::io::stdout().as_fd().try_clone_to_owned()?);
    stdout_to_stderr()?;
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        if let Some(reply) = handle_line(&dir, &caller, &line) {
            writeln!(out, "{reply}")?;
            out.flush()?;
        }
    }
    Ok(())
}

/// Point fd 1 at stderr, so a `println!` in shared code (e.g. `tasks::handover`) cannot corrupt the replies, which
/// go to the copy of the real stdout that `run` keeps.
fn stdout_to_stderr() -> Result<()> {
    unsafe extern "C" {
        fn dup2(old: i32, new: i32) -> i32;
    }
    std::io::stdout().flush()?;
    // SAFETY: rebinds fd 1 to fd 2; both stay open for the life of the process and no Rust object owns fd 1.
    if unsafe { dup2(2, 1) } < 0 {
        return Err(std::io::Error::last_os_error()).context("moving stdout to stderr");
    }
    Ok(())
}

/// One request line in, at most one reply line out (none for a notification).
pub fn handle_line(ctx_dir: &Path, caller: &str, line: &str) -> Option<String> {
    let req: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(e) => return Some(error(Value::Null, -32700, &format!("parse error: {e}"))),
    };
    let id = req.get("id")?.clone();
    let params = &req["params"];
    let result = match req["method"].as_str().unwrap_or("") {
        "initialize" => json!({
            "protocolVersion": params["protocolVersion"].as_str().unwrap_or("2025-06-18"),
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "crewhall", "version": env!("CARGO_PKG_VERSION") },
        }),
        "ping" => json!({}),
        "tools/list" => json!({ "tools": tool_list() }),
        "tools/call" => {
            let name = params["name"].as_str().unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
            let answer = Ctx::from_dir(ctx_dir).and_then(|ctx| {
                ctx.require_init()?;
                tool(&ctx, caller, name, &args)
            });
            let (text, is_error) = match answer {
                Ok(t) => (t, false),
                Err(e) => (format!("{e:#}"), true),
            };
            json!({ "content": [{ "type": "text", "text": text.trim_end() }], "isError": is_error })
        }
        other => return Some(error(id, -32601, &format!("method not found: {other}"))),
    };
    Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string())
}

fn error(id: Value, code: i64, message: &str) -> String {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }).to_string()
}

fn tool_list() -> Vec<Value> {
    let none = json!({});
    let path = json!({ "type": "string", "description": "file path relative to the repository root" });
    let task = json!({ "type": "string", "description": "task id, e.g. R11" });
    let text = |d: &str| json!({ "type": "string", "description": d });
    let tools = [
        (
            "crew_status",
            "Every worker's state and task, and what waits for the owner.",
            none.clone(),
            vec![],
        ),
        (
            "who_owns",
            "Who holds a claim on a file, and whose home area it is in.",
            json!({ "path": path }),
            vec!["path"],
        ),
        (
            "claim",
            "Claim a file for yourself before editing it.",
            json!({ "path": path, "task": task }),
            vec!["path"],
        ),
        (
            "release",
            "Release your claim on a file.",
            json!({ "path": path, "task": task }),
            vec!["path"],
        ),
        (
            "inbox",
            "Your messages, one line each (* = unread).",
            json!({ "unread_only": { "type": "boolean", "description": "only unread messages" } }),
            vec![],
        ),
        (
            "read_message",
            "Show one message in full and mark it read for you.",
            json!({ "id": text("message id from inbox") }),
            vec!["id"],
        ),
        (
            "send_message",
            "Send a note, question or proposal.",
            json!({
                "to": text("worker name or id, conductor, owner or all"),
                "kind": { "type": "string", "enum": ["note", "question", "proposal"] },
                "task": task,
                "body": text("the message; the first line is the summary"),
            }),
            vec!["to", "kind", "body"],
        ),
        (
            "tasks",
            "One line per task.",
            json!({ "state": {
                "type": "string",
                "enum": ["running", "handed_over", "sent_back", "accepted", "merged"],
            } }),
            vec![],
        ),
        (
            "decisions",
            "Rows of the decision register that match a query (the newest 20).",
            json!({ "query": text("words to look for; leave out for all rows") }),
            vec![],
        ),
        (
            "lessons",
            "The project's lessons and the universal ones.",
            none.clone(),
            vec![],
        ),
        (
            "now",
            "The conductor's one-page current state (crew/now.md).",
            none.clone(),
            vec![],
        ),
        (
            "gate_latest",
            "The last gate's verdict and one line per step.",
            none,
            vec![],
        ),
        (
            "handover",
            "Hand your task over with the six parts and the verified sha.",
            json!({
                "task": task,
                "sha": text("the verified commit on your branch"),
                "what": text("what was built"),
                "ran": text("every check run, with counts"),
                "not_run": text("what was not run; \"nothing\" is an answer"),
                "found": text("what you found"),
                "shared": text("every shared symbol called or changed"),
                "screens": text("screenshots, or \"none\""),
            }),
            vec!["task", "sha", "what", "ran", "not_run", "found", "shared", "screens"],
        ),
    ];
    tools
        .into_iter()
        .map(|(name, description, properties, required)| {
            json!({
                "name": name,
                "description": description,
                "inputSchema": { "type": "object", "properties": properties, "required": required },
            })
        })
        .collect()
}

fn arg<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    args[key].as_str().with_context(|| format!("missing argument {key}"))
}

/// Run one tool as `caller`; the text is the answer, an error becomes `isError`.
fn tool(ctx: &Ctx, caller: &str, name: &str, args: &Value) -> Result<String> {
    let me = claims::worker_id(ctx, caller)?;
    let task = args["task"].as_str();
    Ok(match name {
        "crew_status" => crew_status(ctx)?,
        "who_owns" => who_owns(ctx, arg(args, "path")?)?,
        "claim" => {
            let path = arg(args, "path")?;
            match claims::ensure(ctx, path, &me, task)? {
                Ok(()) => format!("{path} claimed by {me}"),
                Err(held) => bail!("{}", claims::held_by(&held)),
            }
        }
        "release" => {
            let path = arg(args, "path")?;
            let a = ClaimArgs {
                path: path.into(),
                worker: me,
                task: task.map(String::from),
            };
            claims::release(ctx, &a)?;
            format!("{path} released")
        }
        "inbox" => inbox::list_text(ctx, &me, args["unread_only"].as_bool().unwrap_or(false))?,
        "read_message" => inbox::read_text(ctx, arg(args, "id")?, &me)?,
        "send_message" => {
            let kind = match arg(args, "kind")?.to_lowercase().as_str() {
                "note" => MessageKind::Note,
                "question" => MessageKind::Question,
                "proposal" => MessageKind::Proposal,
                other => bail!("kind must be note, question or proposal, not {other}"),
            };
            let to = claims::worker_id(ctx, arg(args, "to")?)?;
            let m = Message {
                id: String::new(),
                from: me,
                to: to.clone(),
                kind,
                task: task.map(String::from),
                body: arg(args, "body")?.to_string(),
                handover: None,
                created: String::new(),
                read_by: vec![],
            };
            format!("sent {} to {to}", core::post(ctx, m)?)
        }
        "tasks" => task_lines(ctx, args["state"].as_str())?,
        "decisions" => decisions(ctx, args["query"].as_str().unwrap_or(""))?,
        "lessons" => {
            let mut out = String::new();
            for (label, p) in [
                ("project", ctx.crew.join("lessons.md")),
                ("universal", ctx.config_home.join("lessons.md")),
            ] {
                let body = fs::read_to_string(&p).unwrap_or_else(|_| "(none yet)".into());
                out.push_str(&format!(
                    "== {label} lessons ({}) ==\n{}\n",
                    p.display(),
                    body.trim_end()
                ));
            }
            out
        }
        "now" => fs::read_to_string(ctx.crew.join("now.md")).unwrap_or_else(|_| "no crew/now.md yet".into()),
        "gate_latest" => gate_latest(ctx)?,
        "handover" => {
            let a = HandoverArgs {
                task: arg(args, "task")?.into(),
                from: me,
                sha: arg(args, "sha")?.into(),
                what: arg(args, "what")?.into(),
                ran: arg(args, "ran")?.into(),
                not_run: arg(args, "not_run")?.into(),
                found: arg(args, "found")?.into(),
                shared: arg(args, "shared")?.into(),
                screens: arg(args, "screens")?.into(),
            };
            tasks::handover(ctx, &a)?;
            format!("{} handed over at {}", a.task, a.sha)
        }
        other => bail!("no tool {other}"),
    })
}

fn crew_status(ctx: &Ctx) -> Result<String> {
    let r = report::build(ctx)?;
    let mut out = String::new();
    if r.workers.is_empty() {
        out.push_str("no workers\n");
    }
    for w in &r.workers {
        let since = w.since.as_deref().map(|s| format!(" since {s}")).unwrap_or_default();
        let open: Vec<_> = w.tasks.iter().map(|t| format!("{} {}", t.id, t.state)).collect();
        let open = if open.is_empty() {
            "no task".to_string()
        } else {
            open.join(", ")
        };
        out.push_str(&format!(
            "{} ({}): {}{since}; {open}; {} unread\n",
            w.name, w.id, w.state, w.unread
        ));
    }
    if r.waiting.is_empty() {
        out.push_str("nothing waits for the owner\n");
    }
    for x in &r.waiting {
        let task = x.task.as_deref().map(|t| format!(" {t}")).unwrap_or_default();
        let msg = x.message.as_deref().map(|m| format!(" [{m}]")).unwrap_or_default();
        out.push_str(&format!("waiting: {} from {}{task}: {}{msg}\n", x.kind, x.from, x.text));
    }
    Ok(out)
}

fn who_owns(ctx: &Ctx, path: &str) -> Result<String> {
    let held = match claims::holder(ctx, path)? {
        Some(c) => claims::held_by(&c),
        None => format!("{path} is not claimed"),
    };
    let rel = path.trim_start_matches("./");
    let mut owners = vec![];
    for w in core::load_crew(ctx)?.workers {
        let mut set = globset::GlobSetBuilder::new();
        for a in &w.areas {
            set.add(globset::Glob::new(a)?);
        }
        if set.build()?.is_match(rel) {
            owners.push(w.id);
        }
    }
    let area = if owners.is_empty() {
        "in no worker's area".to_string()
    } else {
        format!("area of: {}", owners.join(", "))
    };
    Ok(format!("{held}\n{area}"))
}

/// One line per task, optionally only those in `state` (snake_case, as in the files).
fn task_lines(ctx: &Ctx, state: Option<&str>) -> Result<String> {
    let mut out = String::new();
    for t in core::load_tasks(ctx)?.tasks {
        if state.is_some_and(|s| s != report::task_state_name(t.state)) {
            continue;
        }
        out.push_str(&format!(
            "{} {} {} {}: {}\n",
            t.id,
            tasks::state_name(t.state),
            t.worker,
            t.branch,
            t.title
        ));
    }
    if out.is_empty() {
        out = format!("no {}tasks", state.map(|s| format!("{s} ")).unwrap_or_default());
    }
    Ok(out)
}

/// Rows of the register (`| D<n> | ...`) that contain `query`, ignoring case; the newest 20.
fn decisions(ctx: &Ctx, query: &str) -> Result<String> {
    let text = fs::read_to_string(ctx.crew.join("decisions.md")).unwrap_or_default();
    let q = query.to_lowercase();
    let rows: Vec<_> = text
        .lines()
        .filter(|l| {
            let first = l.strip_prefix('|').map(str::trim_start).unwrap_or("");
            let mut c = first.chars();
            c.next() == Some('D') && c.next().is_some_and(|d| d.is_ascii_digit())
        })
        .filter(|l| l.to_lowercase().contains(&q))
        .collect();
    if rows.is_empty() {
        return Ok("no decisions match".into());
    }
    Ok(rows[rows.len().saturating_sub(20)..].join("\n"))
}

fn gate_latest(ctx: &Ctx) -> Result<String> {
    let Some(r) = store::read_json::<Option<GateResult>>(&ctx.gates_dir().join("latest.json"))? else {
        return Ok("no gate result yet".into());
    };
    let mut out = if r.green {
        format!("GREEN gate {} finished {}\n", r.id, r.finished)
    } else {
        let why = r
            .error
            .clone()
            .unwrap_or_else(|| match r.steps.iter().find(|s| !s.passed) {
                Some(StepResult {
                    name,
                    exit_code: Some(code),
                    ..
                }) => format!("{name} exited {code}"),
                Some(s) => format!("{} did not finish", s.name),
                None => "no step passed".into(),
            });
        format!("RED gate {} finished {}: {why}\n", r.id, r.finished)
    };
    for s in &r.steps {
        let secs = s.duration_ms as f64 / 1000.0;
        out.push_str(&if s.passed {
            format!("ok   {} {secs:.1}s\n", s.name)
        } else if s.log.is_empty() {
            format!("--   {} not run\n", s.name)
        } else {
            format!("FAIL {} {secs:.1}s  log: {}\n", s.name, s.log)
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::testing::{add_worker, env};
    use crate::core::{load_crew, load_tasks, messages_for, save_crew, update_tasks};
    use crate::ctx::now;
    use crate::model::{GateResult, StepResult, Task, TaskState};
    use crate::{claims, git, store};
    use serde_json::json;

    fn rpc(dir: &Path, caller: &str, req: Value) -> Value {
        let reply = handle_line(dir, caller, &req.to_string()).expect("a reply");
        assert!(!reply.contains('\n'), "one line: {reply}");
        serde_json::from_str(&reply).unwrap()
    }

    /// `tools/call` as `caller`; returns the text and `isError`.
    fn call(dir: &Path, caller: &str, name: &str, args: Value) -> (String, bool) {
        let v = rpc(
            dir,
            caller,
            json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {"name": name, "arguments": args}}),
        );
        assert_eq!(v["id"], 7, "{v}");
        let r = &v["result"];
        assert_eq!(r["content"][0]["type"], "text", "{v}");
        (
            r["content"][0]["text"].as_str().unwrap().to_string(),
            r["isError"].as_bool().unwrap(),
        )
    }

    fn ok(dir: &Path, caller: &str, name: &str, args: Value) -> String {
        let (text, err) = call(dir, caller, name, args);
        assert!(!err, "{name} failed: {text}");
        text
    }

    fn failed(dir: &Path, caller: &str, name: &str, args: Value) -> String {
        let (text, err) = call(dir, caller, name, args);
        assert!(err, "{name} should fail: {text}");
        text
    }

    #[test]
    fn initialize_lists_tools_and_answers_protocol_errors() {
        // No repository at all: the protocol methods need no crew/.
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let v = rpc(
            d,
            "conductor",
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
                   "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t"}}}),
        );
        assert_eq!(v["jsonrpc"], "2.0");
        assert_eq!(v["id"], 1);
        assert_eq!(v["result"]["protocolVersion"], "2025-06-18");
        assert!(v["result"]["capabilities"]["tools"].is_object(), "{v}");
        assert_eq!(v["result"]["serverInfo"]["name"], "crewhall");
        assert_eq!(v["result"]["serverInfo"]["version"], env!("CARGO_PKG_VERSION"));

        let note = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
        assert_eq!(handle_line(d, "conductor", &note.to_string()), None);

        let v = rpc(d, "conductor", json!({"jsonrpc": "2.0", "id": "p", "method": "ping"}));
        assert_eq!((v["id"].clone(), v["result"].clone()), (json!("p"), json!({})));

        let v = rpc(
            d,
            "conductor",
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        );
        let tools = v["result"]["tools"].as_array().unwrap();
        let mut names: Vec<_> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        names.sort();
        assert_eq!(
            names,
            vec![
                "claim",
                "crew_status",
                "decisions",
                "gate_latest",
                "handover",
                "inbox",
                "lessons",
                "now",
                "read_message",
                "release",
                "send_message",
                "tasks",
                "who_owns"
            ]
        );
        for t in tools {
            assert_eq!(t["inputSchema"]["type"], "object", "{t}");
            assert!(t["inputSchema"]["properties"].is_object(), "{t}");
            assert!(!t["description"].as_str().unwrap().is_empty(), "{t}");
        }

        let v = rpc(
            d,
            "conductor",
            json!({"jsonrpc": "2.0", "id": 3, "method": "resources/list"}),
        );
        assert_eq!((v["id"].clone(), v["error"]["code"].clone()), (json!(3), json!(-32601)));

        let v: Value = serde_json::from_str(&handle_line(d, "conductor", "{not json").unwrap()).unwrap();
        assert_eq!(v["error"]["code"], -32700);
        assert_eq!(v["id"], Value::Null);

        // A tool outside a repository is a tool error, not a protocol error.
        failed(d, "conductor", "crew_status", json!({}));
    }

    #[test]
    fn who_owns_names_the_holder_and_the_area_and_a_second_claim_is_refused() {
        let e = env();
        let root = &e.ctx.root;
        add_worker(&e.ctx, "Ava");
        add_worker(&e.ctx, "Ben");
        let mut crew = load_crew(&e.ctx).unwrap();
        crew.workers[1].areas = vec!["src/mcp.rs".into(), "plugin/**".into()];
        save_crew(&e.ctx, &crew).unwrap();

        let text = ok(root, "Ava", "claim", json!({"path": "src/mcp.rs", "task": "R11"}));
        assert!(text.contains("ava"), "{text}");
        let text = ok(root, "conductor", "who_owns", json!({"path": "./src/mcp.rs"}));
        assert!(text.contains("held by ava (R11)"), "{text}");
        assert!(text.contains("ben"), "{text}");
        let text = ok(root, "conductor", "who_owns", json!({"path": "src/other.rs"}));
        assert!(text.contains("not claimed") && !text.contains("ben"), "{text}");

        let text = failed(root, "ben", "claim", json!({"path": "src/mcp.rs"}));
        assert!(text.contains("ava"), "{text}");
        let text = failed(root, "ben", "release", json!({"path": "src/mcp.rs"}));
        assert!(text.contains("ava"), "{text}");
        ok(root, "ava", "release", json!({"path": "src/mcp.rs", "task": "R11"}));
        assert_eq!(claims::holder(&e.ctx, "src/mcp.rs").unwrap(), None);
        failed(root, "ava", "claim", json!({}));
    }

    #[test]
    fn a_sent_message_is_unread_for_the_recipient_until_read() {
        let e = env();
        let root = &e.ctx.root;
        add_worker(&e.ctx, "Ava");
        add_worker(&e.ctx, "Dana");
        ok(
            root,
            "ava",
            "send_message",
            json!({"to": "Dana", "kind": "question", "task": "R11", "body": "Can I touch core?\nDetails."}),
        );
        let got = messages_for(&e.ctx, "dana", true).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].from, "ava");
        let id = got[0].id.clone();

        let list = ok(root, "dana", "inbox", json!({"unread_only": true}));
        assert_eq!(list.lines().count(), 1, "{list}");
        assert!(
            list.contains(&id) && list.contains('*') && list.contains("Can I touch core?"),
            "{list}"
        );
        assert!(!list.contains("Details."), "{list}");
        assert!(ok(root, "ava", "inbox", json!({})).contains("no messages"));

        let shown = ok(root, "dana", "read_message", json!({"id": id}));
        assert!(shown.contains("Details."), "{shown}");
        assert!(!ok(root, "dana", "inbox", json!({"unread_only": true})).contains(&id));
        assert!(!ok(root, "dana", "inbox", json!({})).contains('*'));

        let text = failed(
            root,
            "ava",
            "send_message",
            json!({"to": "dana", "kind": "handover", "body": "x"}),
        );
        assert!(text.contains("note, question or proposal"), "{text}");
        assert_eq!(messages_for(&e.ctx, "dana", false).unwrap().len(), 1);
    }

    #[test]
    fn decisions_returns_only_matching_rows_newest_twenty() {
        let e = env();
        let root = &e.ctx.root;
        let mut text = String::from(
            "# Decision register\n\n| # | Date | Decision | Asked by | Status | Links |\n|---|---|---|---|---|---|\n",
        );
        text.push_str("| D1 | 2026-11-29 | Rust for the core | owner | confirmed | |\n");
        text.push_str("| D2 | 2026-11-29 | MIT licence | owner | proposed | |\n");
        for n in 3..=25 {
            text.push_str(&format!("| D{n} | 2026-11-29 | filler {n} | owner | proposed | |\n"));
        }
        std::fs::write(e.ctx.crew.join("decisions.md"), text).unwrap();

        let got = ok(root, "conductor", "decisions", json!({"query": "RUST"}));
        assert_eq!(
            got.lines().collect::<Vec<_>>(),
            vec!["| D1 | 2026-11-29 | Rust for the core | owner | confirmed | |"]
        );
        let all = ok(root, "conductor", "decisions", json!({}));
        let rows: Vec<_> = all.lines().collect();
        assert_eq!(rows.len(), 20, "{all}");
        assert!(
            rows[0].starts_with("| D6 |") && rows[19].starts_with("| D25 |"),
            "{all}"
        );
        assert!(!all.contains("| # |") && !all.contains("|---"), "{all}");
        assert!(ok(root, "conductor", "decisions", json!({"query": "nothing like it"})).contains("no decisions"));
    }

    fn running_task(ctx: &Ctx, id: &str, worker: &str) {
        update_tasks(ctx, |t| {
            t.tasks.push(Task {
                id: id.into(),
                title: format!("title of {id}"),
                worker: worker.into(),
                branch: "main".into(),
                worktree: ctx.root.to_string_lossy().into_owned(),
                brief: format!("crew/briefs/{id}.md"),
                state: TaskState::Running,
                sha: None,
                created: now(),
                updated: now(),
            });
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn handover_refuses_an_empty_part_and_records_a_full_one() {
        let e = env();
        let root = &e.ctx.root;
        add_worker(&e.ctx, "Finn");
        running_task(&e.ctx, "R11", "finn");
        let sha = git::sha(root, "HEAD").unwrap();
        let mut args = json!({"task": "R11", "sha": sha, "what": "w", "ran": "r", "not_run": " ",
                              "found": "f", "shared": "s", "screens": "none"});
        let text = failed(root, "Finn", "handover", args.clone());
        assert!(text.contains("NOT RUN"), "{text}");
        assert_eq!(load_tasks(&e.ctx).unwrap().tasks[0].state, TaskState::Running);

        args["not_run"] = json!("nothing");
        let text = failed(root, "ava", "handover", args.clone());
        assert!(text.contains("finn"), "{text}");
        let text = ok(root, "Finn", "handover", args);
        assert!(text.contains("R11"), "{text}");
        let t = &load_tasks(&e.ctx).unwrap().tasks[0];
        assert_eq!((t.state, t.sha.as_deref()), (TaskState::HandedOver, Some(sha.as_str())));
        assert_eq!(messages_for(&e.ctx, "conductor", true).unwrap()[0].from, "finn");
    }

    #[test]
    fn status_tasks_notes_and_gate_answer_in_a_few_lines() {
        let e = env();
        let root = &e.ctx.root;
        add_worker(&e.ctx, "Finn");
        running_task(&e.ctx, "R11", "finn");
        running_task(&e.ctx, "R12", "finn");
        update_tasks(&e.ctx, |t| {
            t.tasks[1].state = TaskState::Merged;
            Ok(())
        })
        .unwrap();

        let status = ok(root, "conductor", "crew_status", json!({}));
        assert!(
            status.lines().any(|l| l.contains("Finn") && l.contains("R11")),
            "{status}"
        );
        let all = ok(root, "conductor", "tasks", json!({}));
        assert_eq!(all.lines().count(), 2, "{all}");
        let merged = ok(root, "conductor", "tasks", json!({"state": "merged"}));
        assert!(merged.contains("R12") && !merged.contains("R11"), "{merged}");

        assert!(ok(root, "conductor", "now", json!({})).contains("no crew/now.md"));
        std::fs::write(e.ctx.crew.join("now.md"), "# Now\n\nShip R11.\n").unwrap();
        assert!(ok(root, "conductor", "now", json!({})).contains("Ship R11."));

        assert!(ok(root, "conductor", "gate_latest", json!({})).contains("no gate"));
        let step = |name: &str, passed: bool, code: Option<i32>, log: &str| StepResult {
            name: name.into(),
            run: "x".into(),
            exit_code: code,
            passed,
            duration_ms: 1500,
            log: log.into(),
        };
        let r = GateResult {
            id: "g1".into(),
            started: now(),
            finished: now(),
            base: "abc".into(),
            tips: vec![],
            merged: None,
            steps: vec![
                step("fmt", true, Some(0), "/l/fmt.log"),
                step("test", false, Some(101), "/l/test.log"),
                step("deploy", false, None, ""),
            ],
            green: false,
            error: None,
        };
        store::write_json(&e.ctx.gates_dir().join("latest.json"), &Some(r)).unwrap();
        let gate = ok(root, "conductor", "gate_latest", json!({}));
        let lines: Vec<_> = gate.lines().collect();
        assert_eq!(lines.len(), 4, "{gate}");
        assert!(
            lines[0].contains("RED") && lines[0].contains("test exited 101"),
            "{gate}"
        );
        assert!(lines[2].contains("test") && lines[2].contains("/l/test.log"), "{gate}");
        assert!(lines[3].contains("deploy") && lines[3].contains("not run"), "{gate}");

        failed(root, "conductor", "no_such_tool", json!({}));
    }

    #[test]
    fn lessons_show_the_project_and_the_universal_file() {
        let e = env();
        std::fs::write(e.ctx.crew.join("lessons.md"), "project lesson\n").unwrap();
        std::fs::create_dir_all(&e.ctx.config_home).unwrap();
        std::fs::write(e.ctx.config_home.join("lessons.md"), "universal lesson\n").unwrap();
        let text = tool(&e.ctx, "conductor", "lessons", &json!({})).unwrap();
        assert!(
            text.contains("project lesson") && text.contains("universal lesson"),
            "{text}"
        );
    }
}
