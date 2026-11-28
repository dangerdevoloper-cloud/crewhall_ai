//! `crewhall hook <event>`: Claude Code hooks call this with the event JSON on stdin. Owner: Ava.

use anyhow::Result;
use serde::Deserialize;
use std::io::Read;
use std::path::PathBuf;

use crate::claims::{self, CONDUCTOR};
use crate::cli::HookArgs;
use crate::ctx::Ctx;
use crate::model::RunState;
use crate::{core, guard};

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
    let dir = match input.cwd.as_deref().filter(|d| !d.is_empty()) {
        Some(d) => PathBuf::from(d),
        None => std::env::current_dir().ok()?,
    };
    let ctx = Ctx::from_dir(&dir).ok()?;
    ctx.require_init().ok()?;
    Some(ctx)
}

fn decide(input: &HookInput, worker: &str, ctx: Option<&Ctx>) -> Outcome {
    let Some(ctx) = ctx else {
        return Outcome::default();
    };
    let state = match input.hook_event_name.as_str() {
        "PreToolUse" => return pre_tool_use(input, worker, ctx),
        "UserPromptSubmit" => RunState::Busy,
        "Stop" | "SessionStart" => RunState::Idle,
        "Notification" => RunState::Waiting,
        "SessionEnd" => RunState::Stopped,
        _ => return Outcome::default(),
    };
    let mut out = Outcome::default();
    set_state(ctx, worker, state, input, &mut out);
    if input.hook_event_name == "SessionStart" {
        out.stdout = start_line(ctx, worker, &mut out);
    }
    out
}

fn pre_tool_use(input: &HookInput, worker: &str, ctx: &Ctx) -> Outcome {
    let tool = input.tool_name.as_deref().unwrap_or("");
    let field = |k: &str| input.tool_input.get(k).and_then(|v| v.as_str());
    let path = field("file_path").or_else(|| field("notebook_path"));
    let hit = match tool {
        "Bash" => field("command").and_then(guard::classify_command),
        "Read" | "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => path.and_then(guard::classify_path),
        _ => None,
    };
    if let Some(kind) = hit {
        return block(format!(
            "Crewhall: {} is owner-only (D3). Ask the owner instead.",
            kind.describe()
        ));
    }
    let mut out = Outcome::default();
    if worker != CONDUCTOR
        && matches!(tool, "Edit" | "Write" | "MultiEdit")
        && let Some(p) = path
    {
        match claims::ensure(ctx, p, worker, None) {
            Ok(Ok(())) => {}
            Ok(Err(held)) => {
                return block(format!(
                    "Crewhall: {} (D6). Ask the conductor before editing it.",
                    claims::held_by(&held)
                ));
            }
            Err(e) => warn(&mut out, format!("cannot check the claim on {p}: {e:#}")),
        }
    }
    set_state(ctx, worker, RunState::Busy, input, &mut out);
    out
}

fn block(message: String) -> Outcome {
    Outcome {
        code: 2,
        stdout: String::new(),
        stderr: message + "\n",
    }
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

/// The one line a new session reads first.
fn start_line(ctx: &Ctx, worker: &str, out: &mut Outcome) -> String {
    let unread = core::messages_for(ctx, worker, true)
        .map(|m| m.len())
        .unwrap_or_else(|e| {
            warn(out, format!("cannot read the inbox: {e:#}"));
            0
        });
    let mut line =
        format!("Crewhall: {unread} unread messages for {worker} (crewhall inbox list --for {worker} --unread).");
    if worker == CONDUCTOR {
        line.push_str(" Read crew/now.md first.");
    }
    line + "\n"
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
        let w = decide(&start, "ava", Some(&e.ctx)).stdout;
        assert_eq!(w.lines().count(), 1);
        assert!(w.contains("2 unread"), "{w}");
        assert!(!w.contains("now.md"));
        let c = decide(&start, "conductor", Some(&e.ctx)).stdout;
        assert_eq!(c.lines().count(), 1);
        assert!(c.contains("2 unread") && c.contains("Read crew/now.md first."), "{c}");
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
        let out = decide(
            &input("PreCompact", None, serde_json::Value::Null, &e.ctx),
            "ava",
            Some(&e.ctx),
        );
        assert_eq!(out, Outcome::default());
        let i = input("PreToolUse", Some("Glob"), serde_json::json!({"pattern": "**"}), &e.ctx);
        assert_eq!(decide(&i, "ava", Some(&e.ctx)).code, 0);
        let i = input("PreToolUse", Some("Bash"), serde_json::json!({}), &e.ctx);
        assert_eq!(decide(&i, "ava", Some(&e.ctx)).code, 0);
    }

    #[test]
    fn input_parsing_ignores_unknown_fields_and_reports_garbage() {
        let i = parse(r#"{"hook_event_name":"Stop","session_id":"s","cwd":"/x","transcript_path":"/t","extra":1}"#)
            .unwrap();
        assert_eq!(i.hook_event_name, "Stop");
        assert!(parse("not json").is_err());
        assert!(parse(r#"{"tool_name": 5}"#).is_err());
    }
}
