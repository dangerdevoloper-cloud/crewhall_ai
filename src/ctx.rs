//! Where things are. A worker runs inside its own worktree, but every crewhall command reads and writes the
//! one `crew/` folder of the main checkout, so all sessions share one memory.

use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};

use crate::git;

#[derive(Debug, Clone)]
pub struct Ctx {
    /// Root of the main checkout (not a worker's worktree).
    pub root: PathBuf,
    /// `<root>/crew`, or `CREWHALL_CREW_DIR` when set (tests).
    pub crew: PathBuf,
    /// Universal memory (D18): `CREWHALL_CONFIG_HOME`, else `$XDG_CONFIG_HOME/crewhall`, else `~/.config/crewhall`.
    pub config_home: PathBuf,
}

impl Ctx {
    /// Resolve from a directory inside any checkout or worktree of the repository.
    pub fn from_dir(dir: &Path) -> Result<Ctx> {
        let root = git::main_root(dir).context("not inside a git repository")?;
        let crew = match std::env::var_os("CREWHALL_CREW_DIR") {
            Some(p) => PathBuf::from(p),
            None => root.join("crew"),
        };
        Ok(Ctx {
            root,
            crew,
            config_home: config_home()?,
        })
    }

    pub fn from_cwd() -> Result<Ctx> {
        Ctx::from_dir(&std::env::current_dir()?)
    }

    /// Fails with a clear message when `crewhall init` has not run.
    pub fn require_init(&self) -> Result<()> {
        if !self.crew.join("crew.toml").exists() {
            bail!("no crew/ here yet: run `crewhall init` in {}", self.root.display());
        }
        Ok(())
    }

    pub fn run_dir(&self) -> PathBuf {
        self.crew.join(".run")
    }
    pub fn state_dir(&self) -> PathBuf {
        self.run_dir().join("state")
    }
    pub fn locks_dir(&self) -> PathBuf {
        self.run_dir().join("locks")
    }
    pub fn gates_dir(&self) -> PathBuf {
        self.run_dir().join("gates")
    }
    pub fn claims_file(&self) -> PathBuf {
        self.run_dir().join("claims.json")
    }
    pub fn inbox_dir(&self) -> PathBuf {
        self.crew.join("inbox")
    }
    pub fn briefs_dir(&self) -> PathBuf {
        self.crew.join("briefs")
    }
    pub fn crew_file(&self) -> PathBuf {
        self.crew.join("crew.toml")
    }
    pub fn gate_file(&self) -> PathBuf {
        self.crew.join("gate.toml")
    }
    pub fn tasks_file(&self) -> PathBuf {
        self.crew.join("tasks.json")
    }
    /// Where worker worktrees live: `<root>/../<repo-name>-crew/<worker>-<task>`.
    pub fn worktrees_dir(&self) -> PathBuf {
        let name = self
            .root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "repo".into());
        self.root.parent().unwrap_or(&self.root).join(format!("{name}-crew"))
    }
}

fn config_home() -> Result<PathBuf> {
    if let Some(p) = std::env::var_os("CREWHALL_CONFIG_HOME") {
        return Ok(PathBuf::from(p));
    }
    if let Some(p) = std::env::var_os("XDG_CONFIG_HOME") {
        return Ok(PathBuf::from(p).join("crewhall"));
    }
    let home = std::env::var_os("HOME").context("HOME is not set")?;
    Ok(PathBuf::from(home).join(".config").join("crewhall"))
}

/// Current time as RFC 3339, second precision, UTC.
pub fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}
