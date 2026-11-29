//! Shared types and the on-disk layout of `crew/`. Every feature module reads and writes these shapes;
//! changing a field is a conductor decision because it changes the files people and agents read.
//!
//! Layout (paths relative to the main checkout's root):
//! ```text
//! crew/
//!   protocol.md            rules every worker reads at start (from the template)
//!   brief-template.md      the brief template
//!   decisions.md           the decision register
//!   tracker.md             rendered from tasks.json by `crewhall tracker`
//!   now.md                 one-page current state for the conductor (D5)
//!   lessons.md             project lessons (D14.5); universal ones live in the config home
//!   crew.toml              the workers ([[worker]] tables)
//!   gate.toml              the gate steps ([[step]] tables)
//!   tasks.json             one record per task
//!   briefs/<task>-<slug>.md
//!   inbox/<id>.json        one message per file
//!   settings.toml          mode, budget, language, schedules (D2, D14)
//!   .run/                  runtime, git-ignored: state/<worker>.json, claims.json, locks/, gates/,
//!                          usage/<date>.json, frozen.json, sessions.json, grants.json, conductor.json,
//!                          state/_founder.json, state/_wait.json (names with `_` are never a worker id)
//! ```

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Worker {
    /// Stable id for files (lower-case, no spaces). Never changes on rename.
    pub id: String,
    /// The name people say; can be renamed (D7).
    pub name: String,
    /// Home area as glob patterns.
    #[serde(default)]
    pub areas: Vec<String>,
    /// claude, codex, gemini or aider (D11).
    #[serde(default = "default_cli")]
    pub cli: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

fn default_cli() -> String {
    "claude".into()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Crew {
    #[serde(default, rename = "worker")]
    pub workers: Vec<Worker>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    /// The model is working (a prompt was submitted or a tool is running).
    Busy,
    /// At the prompt with nothing queued.
    Idle,
    /// Needs a human: a permission prompt or a question.
    Waiting,
    /// A usage limit was reached.
    Limit,
    /// The session ended.
    Stopped,
}

/// Written by `crewhall hook` from session hooks, never from reading a screen.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WorkerState {
    pub worker: String,
    pub state: RunState,
    /// RFC 3339 time of the last change.
    pub since: String,
    /// The hook event that caused it.
    pub event: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    Running,
    HandedOver,
    SentBack,
    Accepted,
    Merged,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Task {
    /// e.g. "R12".
    pub id: String,
    pub title: String,
    /// Worker id.
    pub worker: String,
    pub branch: String,
    /// Absolute path of the worker's worktree.
    pub worktree: String,
    /// Brief path relative to the repository root.
    pub brief: String,
    pub state: TaskState,
    /// The sha the worker handed over, then the sha it merged at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha: Option<String>,
    pub created: String,
    pub updated: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Tasks {
    #[serde(default)]
    pub tasks: Vec<Task>,
}

/// The six parts every hand-over carries (playbook section 5).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Handover {
    pub sha: String,
    pub what: String,
    pub ran: String,
    pub not_run: String,
    pub found: String,
    pub shared: String,
    pub screens: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MessageKind {
    Note,
    Question,
    /// "My proposal unless you say no" (D12).
    Proposal,
    Assign,
    Handover,
    SendBack,
    /// A request the hook blocked because only the owner may do it (D3).
    OwnerOnly,
    /// Something the owner should know at once: main red, budget reached, a worker died (D14).
    Alert,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Message {
    pub id: String,
    pub from: String,
    pub to: String,
    pub kind: MessageKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handover: Option<Handover>,
    pub created: String,
    /// Readers that have read it.
    #[serde(default)]
    pub read_by: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Claim {
    pub path: String,
    pub worker: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    pub since: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Claims {
    #[serde(default)]
    pub claims: Vec<Claim>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GateStep {
    pub name: String,
    /// Shell command, run with `sh -c` in the scratch worktree.
    pub run: String,
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
}

fn default_timeout() -> u64 {
    1800
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct GateConfig {
    #[serde(default, rename = "step")]
    pub steps: Vec<GateStep>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StepResult {
    pub name: String,
    pub run: String,
    /// None when the step was killed by the timeout or never started.
    pub exit_code: Option<i32>,
    pub passed: bool,
    pub duration_ms: u128,
    /// Path of the full output log.
    pub log: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BranchTip {
    pub task: String,
    pub branch: String,
    pub sha: String,
}

/// One gate run. Green only when every step passed: there is no text to scrape.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GateResult {
    pub id: String,
    pub started: String,
    pub finished: String,
    /// main's sha the branches were merged onto.
    pub base: String,
    /// The handed-over sha of each task, as tested; merge refuses if a task was sent back or handed over again.
    pub tips: Vec<BranchTip>,
    /// The sha of the merged result in the scratch worktree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged: Option<String>,
    pub steps: Vec<StepResult>,
    pub green: bool,
    /// Why it is red when no step ran (e.g. a merge conflict).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Who decides permissions, reviews, gates and merges (D2).
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// The owner decides (the default: safe by default).
    #[default]
    Ask,
    /// Founder mode (D28): the conductor acts for the owner and logs each decision; the owner-only list stays the
    /// owner's. Old settings files say "auto".
    #[serde(alias = "auto")]
    Founder,
}

/// `crew/settings.toml`. Every field has a default, so an empty file is valid.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Settings {
    pub mode: Mode,
    /// The language the conductor uses with the owner, e.g. "en" or "Banglish".
    pub language: String,
    /// Tokens per day for the whole crew; none means no ceiling (D14.3).
    pub daily_token_budget: Option<u64>,
    /// Tokens per day for one worker.
    pub worker_token_budget: Option<u64>,
    /// A worker whose context is at least this full is refreshed (D14.4).
    pub context_refresh_pct: u8,
    /// Days between specialist runs (D8).
    pub specialist_every_days: u32,
    /// Refuse heavy jobs below this much free disk, in GB.
    pub min_free_disk_gb: u64,
    /// tmux session that holds the worker windows.
    pub tmux_session: String,
    /// Send notifications through the Telegram bot when it is configured (D15).
    pub telegram: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            mode: Mode::Ask,
            language: "en".into(),
            daily_token_budget: None,
            worker_token_budget: None,
            context_refresh_pct: 90,
            specialist_every_days: 1,
            min_free_disk_gb: 5,
            tmux_session: "crewhall".into(),
            telegram: false,
        }
    }
}

/// `.run/frozen.json`: merges stop while main is red (D14.1).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Frozen {
    pub since: String,
    pub reason: String,
    /// The main sha that was red.
    pub sha: String,
}

/// `.run/usage/<YYYY-MM-DD>.json`: tokens counted per worker per day.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Usage {
    #[serde(default)]
    pub workers: std::collections::BTreeMap<String, WorkerUsage>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct WorkerUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    /// The last context size seen, in tokens, and the model's window, for D14.4.
    pub context_tokens: u64,
    pub context_window: u64,
}

impl WorkerUsage {
    /// Tokens that count against a budget: everything except cache reads, which are billed at a fraction.
    pub fn billable(&self) -> u64 {
        self.input_tokens + self.output_tokens + self.cache_write_tokens
    }
}

/// `.run/sessions.json`: the live session of each worker as Crewhall launched it.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Sessions {
    #[serde(default)]
    pub sessions: Vec<SessionRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SessionRecord {
    pub worker: String,
    /// `<tmux session>:<window>` when the worker runs in tmux; none for a background agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tmux_target: Option<String>,
    pub cli: String,
    pub worktree: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript: Option<String>,
    pub started: String,
}

/// `.run/conductor.json`: the conductor's live session, written by every conductor hook event that names a
/// transcript. A contract: the console's conductor feed reads it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ConductorSession {
    pub session_id: Option<String>,
    pub transcript: String,
    pub updated: String,
}

/// What a one-time grant covers (D28). Only the owner makes one.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GrantKind {
    Deploy,
    Restart,
}

/// `.run/grants.json`: one-time grants. The next matching command before `expires` uses one up.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Grants {
    #[serde(default)]
    pub grants: Vec<Grant>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Grant {
    pub kind: GrantKind,
    pub granted: String,
    pub expires: String,
}

/// `.run/state/_founder.json`: when founder mode was last switched on, and whether the conductor has been told the
/// owner is back since.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct FounderSince {
    pub since: String,
    #[serde(default)]
    pub back_told: bool,
}
