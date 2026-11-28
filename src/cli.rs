//! Command-line definitions. Every subcommand's arguments live here so feature modules never edit this file
//! in parallel; a module that needs a new flag asks the conductor.

use clap::{Args, Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(
    name = "crewhall",
    version,
    about = "Run a crew of coding-agent workers under one conductor session"
)]
pub struct Cli {
    #[command(subcommand)]
    pub cmd: Cmd,
}

#[derive(Subcommand, Debug)]
pub enum Cmd {
    /// Create the crew/ folder in this repository and the universal config home.
    Init(InitArgs),
    /// Add, list, rename or remove workers.
    #[command(subcommand)]
    Crew(CrewCmd),
    /// Create or lint a brief.
    #[command(subcommand)]
    Brief(BriefCmd),
    /// Give a task to a worker: lint the brief, create the worktree and branch, record the task, message the worker.
    Assign(AssignArgs),
    /// Messages between sessions, with read / unread per reader.
    #[command(subcommand)]
    Inbox(InboxCmd),
    /// A worker hands a task over with the six parts.
    Handover(HandoverArgs),
    /// The conductor accepts a hand-over for the gate.
    Accept(TaskRef),
    /// The conductor sends a hand-over back with a reason.
    SendBack(SendBackArgs),
    /// Merge accepted branches into a scratch worktree of main and run the gate steps there.
    Gate(GateArgs),
    /// Fast-forward main to the last green gate result, if no branch tip moved since.
    Merge,
    /// Claim a file for a worker before editing it.
    Claim(ClaimArgs),
    /// Release a claimed file.
    Release(ClaimArgs),
    /// List current claims.
    Claims,
    /// Entry point for Claude Code hooks: reads the hook JSON on stdin.
    Hook(HookArgs),
    /// Check a shell command against the owner-only list (D3).
    #[command(subcommand)]
    Guard(GuardCmd),
    /// One screen: every worker, its state, its task and unread messages. Uses no model.
    Status,
    /// Write crew/tracker.md from the task records.
    Tracker,
}

#[derive(Args, Debug)]
pub struct InitArgs {
    /// Overwrite template files that already exist.
    #[arg(long)]
    pub force: bool,
}

#[derive(Subcommand, Debug)]
pub enum CrewCmd {
    Add(CrewAddArgs),
    List,
    Rename { old: String, new: String },
    Remove { name: String },
}

#[derive(Args, Debug)]
pub struct CrewAddArgs {
    pub name: String,
    /// Home area as glob patterns, e.g. --area 'src/gate/**'. Repeatable.
    #[arg(long = "area")]
    pub areas: Vec<String>,
    /// claude, codex, gemini or aider.
    #[arg(long, default_value = "claude")]
    pub cli: String,
    #[arg(long)]
    pub model: Option<String>,
    #[arg(long)]
    pub effort: Option<String>,
}

#[derive(Subcommand, Debug)]
pub enum BriefCmd {
    /// Create crew/briefs/<task>-<slug>.md from the template.
    New { task: String, slug: String },
    /// Refuse a brief without Why, What to build, Rules, Not in scope, Tests first and Done means.
    Lint { path: PathBuf },
}

#[derive(Args, Debug)]
pub struct AssignArgs {
    /// Task id, e.g. R12.
    pub task: String,
    #[arg(long)]
    pub worker: String,
    #[arg(long)]
    pub brief: PathBuf,
    /// Branch type prefix.
    #[arg(long = "type", default_value = "feat")]
    pub kind: String,
    /// One-line title; defaults to the brief's first heading.
    #[arg(long)]
    pub title: Option<String>,
}

#[derive(Subcommand, Debug)]
pub enum InboxCmd {
    /// List messages for a reader.
    List {
        #[arg(long = "for")]
        reader: String,
        #[arg(long)]
        unread: bool,
    },
    /// Send a message.
    Send {
        #[arg(long)]
        from: String,
        #[arg(long)]
        to: String,
        /// note, question, proposal
        #[arg(long, default_value = "note")]
        kind: String,
        #[arg(long)]
        task: Option<String>,
        #[arg(long)]
        body: String,
    },
    /// Show one message and mark it read for this reader.
    Read {
        id: String,
        #[arg(long = "as")]
        reader: String,
    },
}

#[derive(Args, Debug)]
pub struct TaskRef {
    pub task: String,
}

#[derive(Args, Debug)]
pub struct HandoverArgs {
    pub task: String,
    #[arg(long)]
    pub from: String,
    /// The verified commit on the worker's branch.
    #[arg(long)]
    pub sha: String,
    #[arg(long)]
    pub what: String,
    #[arg(long)]
    pub ran: String,
    #[arg(long = "not-run")]
    pub not_run: String,
    #[arg(long)]
    pub found: String,
    #[arg(long)]
    pub shared: String,
    #[arg(long)]
    pub screens: String,
}

#[derive(Args, Debug)]
pub struct SendBackArgs {
    pub task: String,
    #[arg(long)]
    pub reason: String,
}

#[derive(Args, Debug)]
pub struct GateArgs {
    /// Task ids to include; default: every accepted task not yet merged.
    pub tasks: Vec<String>,
}

#[derive(Args, Debug)]
pub struct ClaimArgs {
    /// Path relative to the repository root.
    pub path: String,
    #[arg(long)]
    pub worker: String,
    #[arg(long)]
    pub task: Option<String>,
}

#[derive(Args, Debug)]
pub struct HookArgs {
    /// The hook event name, e.g. PreToolUse, SessionStart, Stop.
    pub event: String,
}

#[derive(Subcommand, Debug)]
pub enum GuardCmd {
    /// Print the owner-only kind of a command, or "allowed".
    Check { command: String },
}
