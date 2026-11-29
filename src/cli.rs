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
    /// One screen: every worker, its state, its task and unread messages. Uses no model. `--json` prints the
    /// console's report.
    Status(JsonFlag),
    /// Write crew/tracker.md from the task records.
    Tracker,

    // ---- second wave ----
    /// Open a worker's session in its own tmux window, in its task's worktree.
    Launch(LaunchArgs),
    /// End a worker's session (its window closes; the worktree and branch stay).
    Stop { worker: String },
    /// Type a message into a worker's session, after waiting for its input line.
    Say { worker: String, text: String },
    /// Answer a worker's permission prompt with yes, once (only when its screen shows one).
    Allow { worker: String },
    /// Answer a worker's permission prompt with no.
    Deny { worker: String },
    /// Print the last lines of a worker's screen.
    Peek {
        worker: String,
        #[arg(long, default_value_t = 40)]
        lines: usize,
    },
    /// Show every worker window side by side in one tmux window.
    Grid {
        /// Then open a new terminal window attached to it (or print the command to attach).
        #[arg(long)]
        open: bool,
        /// Repaint the grid's pane titles and print the crew's status line (tmux runs this).
        #[arg(long, hide = true)]
        refresh: bool,
    },
    /// Run another CLI (codex, gemini, aider) as a worker and report its state (D11).
    Run {
        worker: String,
        #[arg(trailing_var_arg = true, required = true)]
        command: Vec<String>,
    },
    /// The MCP server (stdio) the plugin registers: notes, crew, tasks, inbox, claims, gate results.
    Mcp,
    /// What needs attention now, from the files only; the conductor's timed check.
    Tick(JsonFlag),
    /// What merged, what is open, what waits for the owner.
    Summary(JsonFlag),
    /// After a crash or reboot: check every worker and task and say what to resume (D14.8).
    Recover,
    /// Append a row to crew/decisions.md.
    Decide(DecideArgs),
    /// Mark a decision confirmed.
    Confirm { id: String },
    /// Add a lesson to crew/lessons.md, or the universal one with --universal (D14.5).
    Lesson {
        text: String,
        #[arg(long)]
        universal: bool,
    },
    /// Rewrite the generated part of crew/now.md (open tasks, waiting for the owner).
    Now,
    /// Run the gate steps on main itself; a red main freezes merges (D14.1).
    MainCheck,
    /// Lift the merge freeze once main is green again.
    Unfreeze,
    /// Show or set who decides: ask (the owner) or founder (the conductor acts for the owner) (D2, D28).
    Mode {
        /// ask: the owner decides permissions, reviews, gates and merges. founder (or auto): the conductor acts for
        /// the owner: answers workers, allows, reviews, gates, merges and pushes; never deletes, rewrites history,
        /// touches credentials, deploys or restarts.
        value: Option<String>,
    },
    /// Wait, spending no tokens, until something new needs the conductor: a message, a worker waiting, stopped or
    /// idle with an open task, or a finished gate. One line per event (D28).
    Wait {
        #[arg(long, default_value_t = 9, value_parser = clap::value_parser!(u64).range(1..=9))]
        max_minutes: u64,
    },
    /// The owner allows one deploy or one restart, used up by the next such command (D28).
    Grant {
        /// deploy or restart
        kind: String,
        #[arg(long, default_value_t = 120)]
        minutes: u64,
    },
    /// List the one-time grants not yet used.
    Grants,
    /// Show today's token use against the budget (D14.3).
    Budget,
    /// Run a command under the heavy-job lock, refusing when the disk is too full.
    Heavy {
        #[arg(trailing_var_arg = true, required = true)]
        command: Vec<String>,
    },
    /// Check the tools the project needs and offer to install the missing ones (D13).
    Doctor(DoctorArgs),
    /// Which specialist is due, or mark one done (D8).
    #[command(subcommand)]
    Specialists(SpecialistsCmd),
    /// Entry point for the git pre-push hook: refuses a push to main unless it comes from `crewhall merge`.
    PrePush {
        remote: Option<String>,
        url: Option<String>,
    },
    /// Send a notification to the owner (inbox, and Telegram when configured) (D14.2).
    Notify { text: String },
    /// The Telegram bot (D15).
    #[command(subcommand)]
    Telegram(TelegramCmd),
    /// Serve the notepad and console on localhost.
    Notepad(NotepadArgs),
}

#[derive(Args, Debug)]
pub struct LaunchArgs {
    pub worker: String,
    /// The task whose worktree to open; default: the worker's open task.
    #[arg(long)]
    pub task: Option<String>,
}

#[derive(Args, Debug)]
pub struct JsonFlag {
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug)]
pub struct DecideArgs {
    pub text: String,
    #[arg(long, default_value = "owner")]
    pub by: String,
    /// proposed or confirmed
    #[arg(long, default_value = "proposed")]
    pub status: String,
    #[arg(long, default_value = "")]
    pub links: String,
}

#[derive(Args, Debug)]
pub struct DoctorArgs {
    /// Install this tool after showing the command (asks unless --yes).
    #[arg(long)]
    pub install: Option<String>,
    #[arg(long)]
    pub yes: bool,
}

#[derive(Subcommand, Debug)]
pub enum SpecialistsCmd {
    /// List the specialists that are due by the schedule.
    Due,
    /// Record that a specialist ran now.
    Done { name: String },
}

#[derive(Subcommand, Debug)]
pub enum TelegramCmd {
    /// Run the bot (long polling) until stopped.
    Run,
    /// Send one test message to the owner's chat.
    Test,
}

#[derive(Args, Debug)]
pub struct NotepadArgs {
    #[arg(long, default_value_t = 7420)]
    pub port: u16,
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
