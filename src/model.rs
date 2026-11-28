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
//!   .run/                  runtime, git-ignored: state/<worker>.json, claims.json, locks/, gates/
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
    /// Branch tips as tested; merge refuses if any moved.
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
