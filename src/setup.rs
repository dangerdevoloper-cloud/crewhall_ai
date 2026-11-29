//! Mode, the tool doctor, the specialists' schedule and the main-branch push lock (D2, D8, D13). Owner: Liam.

use anyhow::{Context, Result, bail};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::io::{BufRead, IsTerminal, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use crate::cli::{DoctorArgs, SpecialistsCmd};
use crate::ctx::{Ctx, now};
use crate::model::Mode;
use crate::{git, report, store};

// ---------- mode (D2, D28) ----------

/// What founder mode does and never does, in every text that names it.
pub const FOUNDER: &str = "The conductor acts for the owner: answers workers, allows, reviews, gates, merges and \
                           pushes; never deletes, rewrites history, touches credentials, deploys or restarts";

pub fn mode(ctx: &Ctx, value: Option<&str>) -> Result<()> {
    let m = match value {
        Some(v) => report::set_mode(ctx, v)?,
        None => report::load_settings(ctx)?.mode,
    };
    println!("{}", mode_line(m));
    Ok(())
}

fn mode_line(m: Mode) -> String {
    match m {
        Mode::Ask => "mode: ask. Permissions, hand-over reviews, gates and merges come to you, the owner.".into(),
        Mode::Founder => format!("mode: founder. {FOUNDER}."),
    }
}

// ---------- doctor (D13) ----------

/// How a missing tool gets installed.
#[derive(Debug, Clone, PartialEq)]
enum Install {
    /// The tool's own installer, no root: `--install` may run it after a yes.
    Run(String),
    /// A system package manager or a piped installer: printed for the owner, never run.
    Print(String),
}

#[derive(Debug)]
struct Row {
    name: &'static str,
    why: &'static str,
    /// Where it was found; None when missing.
    found: Option<String>,
    install: Install,
}

pub fn doctor(ctx: &Ctx, a: &DoctorArgs) -> Result<()> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let home = PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?);
    let plugin_root = std::env::var_os("CLAUDE_PLUGIN_ROOT").map(PathBuf::from);
    let rows = rows(&ctx.root, &path, &home, std::env::consts::OS);
    let Some(name) = &a.install else {
        print!("{}", render(&rows));
        if let Some(line) = version_line(plugin_root.as_deref(), env!("CARGO_PKG_VERSION")) {
            println!("{line}");
        }
        return Ok(());
    };
    let tty = std::io::stdin().is_terminal();
    let cmd = install(
        &rows,
        name,
        a.yes,
        tty,
        &mut std::io::stdin().lock(),
        &mut std::io::stdout(),
    )?;
    if let Some(cmd) = cmd {
        let status = std::process::Command::new("sh").arg("-c").arg(&cmd).status()?;
        if !status.success() {
            bail!("`{cmd}` failed ({status})");
        }
    }
    Ok(())
}

/// One line when the binary's version `bin` differs from the plugin's at `plugin_root`; None without a plugin root
/// or a readable `.claude-plugin/plugin.json` with a version in it.
fn version_line(plugin_root: Option<&Path>, bin: &str) -> Option<String> {
    let text = fs::read_to_string(plugin_root?.join(".claude-plugin/plugin.json")).ok()?;
    let manifest: serde_json::Value = serde_json::from_str(&text).ok()?;
    let plugin = manifest.get("version")?.as_str()?;
    (plugin != bin).then(|| {
        format!(
            "crewhall {bin} does not match the plugin {plugin}: update with /plugin update crewhall@crewhall and the \
             binary with the plugin's setup"
        )
    })
}

/// The tools this repository needs, each looked up on `path` (and Playwright's browsers under `home`).
fn rows(root: &Path, path: &OsStr, home: &Path, os: &str) -> Vec<Row> {
    let bin = |names: &[&str]| {
        names
            .iter()
            .find_map(|n| which(n, path))
            .map(|p| p.display().to_string())
    };
    let sys = |apt: &str, brew: &str| {
        Install::Print(if os == "macos" {
            format!("brew install {brew}")
        } else {
            format!("sudo apt install {apt}")
        })
    };
    let run = |cmd: &str| Install::Run(cmd.into());
    let row = |name, why, found, install| Row {
        name,
        why,
        found,
        install,
    };

    let mut rows = vec![
        row(
            "git",
            "branches, worktrees and the gate",
            bin(&["git"]),
            sys("git", "git"),
        ),
        row(
            "tmux",
            "one window per worker session",
            bin(&["tmux"]),
            sys("tmux", "tmux"),
        ),
        row("gh", "pull requests and CI checks", bin(&["gh"]), sys("gh", "gh")),
        row(
            "claude",
            "the conductor and worker sessions",
            bin(&["claude"]),
            run("npm install -g @anthropic-ai/claude-code"),
        ),
        row(
            "node",
            "node and npx, for the plugin's tools and Playwright",
            bin(&["node"]).filter(|_| which("npx", path).is_some()),
            sys("nodejs npm", "node"),
        ),
    ];
    if root.join("Cargo.toml").exists() {
        rows.push(row(
            "cargo",
            "build and test this Rust project",
            bin(&["cargo"]),
            Install::Print("curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh".into()),
        ));
        rows.push(row(
            "cargo-audit",
            "known vulnerabilities in Rust packages",
            bin(&["cargo-audit"]),
            run("cargo install cargo-audit --locked"),
        ));
    }
    if root.join("package.json").exists() {
        let npm = bin(&["npm"]);
        let audit = npm.as_ref().map(|_| "built into npm".to_string());
        rows.push(row(
            "npm",
            "build and test this JavaScript project",
            npm,
            sys("npm", "node"),
        ));
        rows.push(row(
            "npm audit",
            "known vulnerabilities in npm packages",
            audit,
            sys("npm", "node"),
        ));
    }
    if root.join("go.mod").exists() {
        rows.push(row(
            "go",
            "build and test this Go project",
            bin(&["go"]),
            sys("golang-go", "go"),
        ));
        rows.push(row(
            "govulncheck",
            "known vulnerabilities in Go modules",
            bin(&["govulncheck"]),
            run("go install golang.org/x/vuln/cmd/govulncheck@latest"),
        ));
    }
    if root.join("pyproject.toml").exists() {
        rows.push(row(
            "python",
            "build and test this Python project",
            bin(&["python3", "python"]),
            sys("python3", "python"),
        ));
        rows.push(row(
            "pip-audit",
            "known vulnerabilities in Python packages",
            bin(&["pip-audit"]),
            run("pipx install pip-audit"),
        ));
    }
    rows.push(row(
        "osv-scanner",
        "the specialists' dependency scan",
        bin(&["osv-scanner"]),
        run("go install github.com/google/osv-scanner/v2/cmd/osv-scanner@latest"),
    ));
    rows.push(row(
        "gitleaks",
        "the specialists' secret scan",
        bin(&["gitleaks"]),
        run("go install github.com/zricethezav/gitleaks/v8@latest"),
    ));
    if root.join("package.json").exists() {
        rows.push(row(
            "playwright",
            "browsers for UI tests and screens",
            chromium(home),
            run("npx playwright install chromium"),
        ));
    }
    rows.push(row(
        "gitnexus",
        "a code graph for fast code reading (Graphify counts too)",
        bin(&["gitnexus", "graphify"]),
        run("npm install -g gitnexus"),
    ));
    rows
}

/// An executable file called `name` in one of the `path` folders.
fn which(name: &str, path: &OsStr) -> Option<PathBuf> {
    std::env::split_paths(path).map(|d| d.join(name)).find(|p| {
        fs::metadata(p)
            .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    })
}

/// Playwright's chromium folder under `~/.cache/ms-playwright`.
/// Playwright's browser cache: `~/.cache/ms-playwright` on Linux, `~/Library/Caches/ms-playwright` on macOS.
fn chromium(home: &Path) -> Option<String> {
    [".cache/ms-playwright", "Library/Caches/ms-playwright"]
        .iter()
        .filter_map(|d| fs::read_dir(home.join(d)).ok())
        .flat_map(|entries| entries.filter_map(|e| e.ok()))
        .find(|e| e.file_name().to_string_lossy().starts_with("chromium") && e.path().is_dir())
        .map(|e| e.path().display().to_string())
}

fn render(rows: &[Row]) -> String {
    let cells: Vec<[String; 4]> = rows
        .iter()
        .map(|r| {
            let (found, install) = match (&r.found, &r.install) {
                (Some(f), _) => (f.clone(), String::new()),
                (None, Install::Run(c)) => ("missing".into(), c.clone()),
                (None, Install::Print(c)) => ("missing".into(), format!("{c}  (run it yourself)")),
            };
            [r.name.to_string(), found, r.why.to_string(), install]
        })
        .collect();
    let width = |i: usize| cells.iter().map(|c| c[i].len()).max().unwrap_or(0);
    let (w0, w1, w2) = (width(0), width(1), width(2));
    let mut out = String::new();
    for c in &cells {
        let line = format!("{:w0$}  {:w1$}  {:w2$}  {}", c[0], c[1], c[2], c[3]);
        out.push_str(line.trim_end());
        out.push('\n');
    }
    let missing = rows.iter().filter(|r| r.found.is_none()).count();
    if missing == 0 {
        out.push_str("every tool is here\n");
    } else {
        out.push_str(&format!(
            "{missing} missing; install one with `crewhall doctor --install <tool>`\n"
        ));
    }
    out
}

/// Decide what `--install <name>` runs: the command once the owner said yes (`--yes`, or `y` typed on a terminal),
/// None when there is nothing crewhall may run, an error when the owner did not say yes.
fn install(
    rows: &[Row],
    name: &str,
    yes: bool,
    tty: bool,
    input: &mut dyn BufRead,
    out: &mut dyn Write,
) -> Result<Option<String>> {
    let Some(r) = rows.iter().find(|r| r.name.eq_ignore_ascii_case(name)) else {
        let names: Vec<_> = rows.iter().map(|r| r.name).collect();
        bail!("no tool {name:?} here; one of: {}", names.join(", "));
    };
    if let Some(f) = &r.found {
        writeln!(out, "{} is already here: {f}", r.name)?;
        return Ok(None);
    }
    let cmd = match &r.install {
        Install::Print(c) => {
            writeln!(
                out,
                "{} needs a system package manager; crewhall never runs it. Run it yourself:\n  {c}",
                r.name
            )?;
            return Ok(None);
        }
        Install::Run(c) => c,
    };
    writeln!(out, "{}: {cmd}", r.name)?;
    if !yes {
        if !tty {
            bail!("not installed: nobody said yes; run it on a terminal and answer y, or pass --yes");
        }
        write!(out, "Run it? [y/N] ")?;
        out.flush()?;
        let mut answer = String::new();
        input.read_line(&mut answer)?;
        if !answer.trim().eq_ignore_ascii_case("y") {
            bail!("not installed: the answer was not y");
        }
    }
    Ok(Some(cmd.clone()))
}

// ---------- specialists (D8) ----------

const SPECIALISTS: [&str; 3] = ["data-specialist", "code-reviewer", "release-checker"];

/// Specialist name to the RFC 3339 time of its last run.
type Runs = BTreeMap<String, String>;

fn runs_file(ctx: &Ctx) -> PathBuf {
    ctx.run_dir().join("specialists.json")
}

pub fn specialists(ctx: &Ctx, c: &SpecialistsCmd) -> Result<()> {
    match c {
        SpecialistsCmd::Due => {
            let due = due(ctx)?;
            if due.is_empty() {
                println!("no specialist is due");
            }
            for name in due {
                println!("{name} is due: call the subagent crewhall:{name}, then `crewhall specialists done {name}`");
            }
        }
        SpecialistsCmd::Done { name } => {
            mark_done(ctx, name)?;
            println!("{name} done");
        }
    }
    Ok(())
}

/// Specialists never run, or last run at least `specialist_every_days` days ago.
fn due(ctx: &Ctx) -> Result<Vec<&'static str>> {
    let every = chrono::Duration::days(report::load_settings(ctx)?.specialist_every_days.into());
    let runs: Runs = store::read_json(&runs_file(ctx))?;
    let mut out = vec![];
    for name in SPECIALISTS {
        let is_due = match runs.get(name) {
            None => true,
            Some(t) => {
                let last = chrono::DateTime::parse_from_rfc3339(t)
                    .with_context(|| format!("{name}'s last run in {}", runs_file(ctx).display()))?;
                chrono::Utc::now().signed_duration_since(last) >= every
            }
        };
        if is_due {
            out.push(name);
        }
    }
    Ok(out)
}

fn mark_done(ctx: &Ctx, name: &str) -> Result<()> {
    if !SPECIALISTS.contains(&name) {
        bail!("no specialist {name:?}; one of: {}", SPECIALISTS.join(", "));
    }
    store::with_lock(&ctx.locks_dir().join("specialists.lock"), || {
        let mut runs: Runs = store::read_json(&runs_file(ctx))?;
        runs.insert(name.to_string(), now());
        store::write_json(&runs_file(ctx), &runs)
    })
}

// ---------- the main-branch push lock (PLAN principle 3) ----------

/// Returns the exit code for git (non-zero refuses the push).
pub fn pre_push(ctx: &Ctx, remote: Option<&str>) -> Result<i32> {
    let mut lines = String::new();
    std::io::stdin().read_to_string(&mut lines)?;
    let main = git::main_branch(&ctx.root)?;
    let merge = std::env::var("CREWHALL_MERGE").ok();
    match push_refusal(&lines, &main, merge.as_deref(), remote) {
        Some(msg) => {
            eprintln!("{msg}");
            Ok(1)
        }
        None => Ok(0),
    }
}

/// Why a push is refused: some line pushes to the main branch and `merge` is not "1". `lines` is git's pre-push
/// stdin, `<local ref> <local sha> <remote ref> <remote sha>` per line.
fn push_refusal(lines: &str, main: &str, merge: Option<&str>, remote: Option<&str>) -> Option<String> {
    let main_ref = format!("refs/heads/{main}");
    let to_main = lines
        .lines()
        .any(|l| l.split_whitespace().nth(2) == Some(main_ref.as_str()));
    if !to_main || merge == Some("1") {
        return None;
    }
    Some(format!(
        "crewhall: refusing to push {main} to {}: only `crewhall merge` pushes {main}, after a green gate. \
         Push your own branch and hand it over.",
        remote.unwrap_or("the remote")
    ))
}

const HOOK_MARK: &str = "# crewhall pre-push hook";

/// Write the pre-push hook into the hooks folder git uses in the main checkout.
pub fn install_pre_push(ctx: &Ctx) -> Result<String> {
    install_pre_push_in(&ctx.root)
}

/// Write the pre-push hook into the hooks folder git uses in `checkout` (`core.hooksPath`, else the common git dir's
/// `hooks/`); a relative `core.hooksPath` is a different folder in each worktree. A pre-push hook that is not
/// Crewhall's is left alone; the message says how to chain it.
pub fn install_pre_push_in(checkout: &Path) -> Result<String> {
    let exe = std::env::current_exe().context("finding the crewhall binary")?;
    let dir = git::run(
        checkout,
        &["rev-parse", "--path-format=absolute", "--git-path", "hooks"],
    )?;
    let hook = PathBuf::from(dir).join("pre-push");
    let line = format!("\"{}\" pre-push \"$@\"", exe.display());
    if let Ok(old) = fs::read(&hook)
        && !String::from_utf8_lossy(&old).contains(HOOK_MARK)
    {
        return Ok(format!(
            "left {} alone: it is not Crewhall's. To chain it, have it pass its stdin to {line} and stop when that \
             fails, so pushes to main stay locked",
            hook.display()
        ));
    }
    let body = format!(
        "#!/bin/sh\n{HOOK_MARK}: refuses a push to the main branch unless it comes from `crewhall merge`.\nexec {line}\n"
    );
    store::write_atomic(&hook, body.as_bytes())?;
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755))
        .with_context(|| format!("making {} executable", hook.display()))?;
    Ok(format!(
        "installed {} (a push to main is refused outside `crewhall merge`)",
        hook.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::testing::env;
    use crate::model::Mode;
    use crate::report;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    fn executable(path: &Path) {
        fs::write(path, "#!/bin/sh\n").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn row<'a>(rows: &'a [Row], name: &str) -> &'a Row {
        rows.iter()
            .find(|r| r.name == name)
            .unwrap_or_else(|| panic!("no row {name}"))
    }

    // ---------- mode ----------

    #[test]
    fn mode_prints_and_sets() {
        let e = env();
        assert!(mode_line(report::load_settings(&e.ctx).unwrap().mode).starts_with("mode: ask"));
        mode(&e.ctx, Some("founder")).unwrap();
        assert_eq!(report::load_settings(&e.ctx).unwrap().mode, Mode::Founder);
        mode(&e.ctx, Some("ask")).unwrap();
        mode(&e.ctx, Some("auto")).unwrap();
        assert_eq!(report::load_settings(&e.ctx).unwrap().mode, Mode::Founder);
        assert_eq!(
            mode_line(Mode::Founder),
            "mode: founder. The conductor acts for the owner: answers workers, allows, reviews, gates, merges and \
             pushes; never deletes, rewrites history, touches credentials, deploys or restarts."
        );
        mode(&e.ctx, None).unwrap();
        assert!(mode(&e.ctx, Some("maybe")).is_err());
    }

    // ---------- doctor ----------

    #[test]
    fn a_package_json_repo_gets_npm_and_playwright_rows() {
        let e = env();
        fs::write(e.ctx.root.join("package.json"), "{}").unwrap();
        let bin = e.ctx.root.parent().unwrap().join("bin");
        let home = e.ctx.root.parent().unwrap().join("home");
        fs::create_dir_all(&bin).unwrap();
        let rows = rows(&e.ctx.root, bin.as_os_str(), &home, "linux");
        let names: Vec<_> = rows.iter().map(|r| r.name).collect();
        for n in [
            "git",
            "tmux",
            "gh",
            "claude",
            "node",
            "npm",
            "npm audit",
            "playwright",
            "osv-scanner",
        ] {
            assert!(names.contains(&n), "{n} in {names:?}");
        }
        assert!(!names.contains(&"cargo") && !names.contains(&"govulncheck"));
        assert!(row(&rows, "playwright").found.is_none());

        fs::create_dir_all(home.join(".cache/ms-playwright/chromium-1200")).unwrap();
        executable(&bin.join("npm"));
        let rows = super::rows(&e.ctx.root, bin.as_os_str(), &home, "linux");
        assert!(
            row(&rows, "playwright")
                .found
                .as_deref()
                .unwrap()
                .contains("chromium-1200")
        );
        assert_eq!(row(&rows, "npm audit").found.as_deref(), Some("built into npm"));
    }

    #[test]
    fn a_tool_missing_from_path_shows_missing_with_its_install_command() {
        let e = env();
        let bin = e.ctx.root.parent().unwrap().join("bin");
        fs::create_dir_all(&bin).unwrap();
        executable(&bin.join("git"));
        fs::write(bin.join("tmux"), "not executable").unwrap();
        let home = e.ctx.root.parent().unwrap().join("home");

        let rows = rows(&e.ctx.root, bin.as_os_str(), &home, "linux");
        assert_eq!(row(&rows, "git").found, Some(bin.join("git").display().to_string()));
        let tmux = row(&rows, "tmux");
        assert!(tmux.found.is_none());
        assert_eq!(tmux.install, Install::Print("sudo apt install tmux".into()));
        let table = render(&rows);
        let line = table.lines().find(|l| l.starts_with("tmux")).unwrap();
        assert!(
            line.contains("missing") && line.contains("sudo apt install tmux"),
            "{line}"
        );

        let mac = super::rows(&e.ctx.root, bin.as_os_str(), &home, "macos");
        assert_eq!(row(&mac, "tmux").install, Install::Print("brew install tmux".into()));
    }

    #[test]
    fn the_code_graph_counts_either_tool() {
        let e = env();
        let bin = e.ctx.root.parent().unwrap().join("bin");
        fs::create_dir_all(&bin).unwrap();
        let home = e.ctx.root.parent().unwrap().join("home");
        assert!(
            row(&rows(&e.ctx.root, bin.as_os_str(), &home, "linux"), "gitnexus")
                .found
                .is_none()
        );
        executable(&bin.join("graphify"));
        let rows = rows(&e.ctx.root, bin.as_os_str(), &home, "linux");
        assert!(row(&rows, "gitnexus").found.as_deref().unwrap().ends_with("graphify"));
    }

    #[test]
    fn install_needs_a_yes_and_never_runs_a_root_package_manager() {
        let e = env();
        let bin = e.ctx.root.parent().unwrap().join("bin");
        fs::create_dir_all(&bin).unwrap();
        let home = e.ctx.root.parent().unwrap().join("home");
        let rows = rows(&e.ctx.root, bin.as_os_str(), &home, "linux");
        let mut out = vec![];

        let refused = install(&rows, "gitleaks", false, false, &mut "".as_bytes(), &mut out);
        assert!(refused.unwrap_err().to_string().contains("--yes"));
        let no = install(&rows, "gitleaks", false, true, &mut "n\n".as_bytes(), &mut out);
        assert!(no.is_err());

        let cmd = install(&rows, "gitleaks", false, true, &mut "y\n".as_bytes(), &mut out).unwrap();
        assert!(cmd.unwrap().starts_with("go install "));
        let cmd = install(&rows, "GitLeaks", true, false, &mut "".as_bytes(), &mut out).unwrap();
        assert!(cmd.is_some());

        assert_eq!(
            install(&rows, "tmux", true, false, &mut "".as_bytes(), &mut out).unwrap(),
            None
        );
        assert!(String::from_utf8_lossy(&out).contains("sudo apt install tmux"));
        assert!(install(&rows, "nope", true, false, &mut "".as_bytes(), &mut out).is_err());
    }

    #[test]
    fn no_command_crewhall_runs_needs_root() {
        let e = env();
        for f in ["Cargo.toml", "package.json", "go.mod", "pyproject.toml"] {
            fs::write(e.ctx.root.join(f), "").unwrap();
        }
        let bin = e.ctx.root.parent().unwrap().join("bin");
        let home = e.ctx.root.parent().unwrap().join("home");
        let rows = rows(&e.ctx.root, bin.as_os_str(), &home, "linux");
        for n in ["cargo", "cargo-audit", "go", "govulncheck", "python", "pip-audit"] {
            row(&rows, n);
        }
        for r in &rows {
            if let Install::Run(cmd) = &r.install {
                for bad in ["sudo", "apt", "brew"] {
                    assert!(!cmd.contains(bad), "{}: {cmd}", r.name);
                }
            }
        }
    }

    #[test]
    fn r17b_a_binary_that_does_not_match_its_plugin_says_so() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("plugin");
        fs::create_dir_all(root.join(".claude-plugin")).unwrap();
        fs::write(
            root.join(".claude-plugin/plugin.json"),
            r#"{"name":"crewhall","version":"9.9.9"}"#,
        )
        .unwrap();
        assert_eq!(
            version_line(Some(&root), "0.1.0").as_deref(),
            Some(
                "crewhall 0.1.0 does not match the plugin 9.9.9: update with /plugin update crewhall@crewhall and the \
                 binary with the plugin's setup"
            )
        );
        assert_eq!(version_line(Some(&root), "9.9.9"), None);
        assert_eq!(version_line(None, "0.1.0"), None);
        assert_eq!(version_line(Some(&d.path().join("none")), "0.1.0"), None);
    }

    // ---------- specialists ----------

    #[test]
    fn specialists_are_due_until_done_and_again_after_the_interval() {
        let e = env();
        assert_eq!(due(&e.ctx).unwrap(), SPECIALISTS.to_vec());
        mark_done(&e.ctx, "code-reviewer").unwrap();
        assert_eq!(due(&e.ctx).unwrap(), vec!["data-specialist", "release-checker"]);
        assert!(mark_done(&e.ctx, "designer").is_err());

        let mut runs: Runs = crate::store::read_json(&runs_file(&e.ctx)).unwrap();
        runs.insert("code-reviewer".into(), "2020-01-01T00:00:00Z".into());
        crate::store::write_json(&runs_file(&e.ctx), &runs).unwrap();
        assert_eq!(due(&e.ctx).unwrap(), SPECIALISTS.to_vec());
    }

    // ---------- pre-push ----------

    #[test]
    fn a_push_to_main_needs_the_merge_flag() {
        let z = "0000000000000000000000000000000000000000";
        let main = format!("refs/heads/main 1111 refs/heads/main {z}\n");
        assert!(push_refusal(&main, "main", None, Some("origin")).is_some());
        assert!(push_refusal(&main, "main", Some("0"), Some("origin")).is_some());
        assert!(push_refusal(&main, "main", Some("1"), Some("origin")).is_none());
        let feature = format!("refs/heads/feat/x 1111 refs/heads/feat/x {z}\n");
        assert!(push_refusal(&feature, "main", None, Some("origin")).is_none());
        let both = format!("{feature}HEAD 2222 refs/heads/main {z}\n");
        assert!(push_refusal(&both, "main", None, None).is_some());
        assert!(push_refusal("", "main", None, None).is_none());
    }

    #[test]
    fn the_hook_is_executable_and_a_foreign_hook_is_left_alone() {
        let e = env();
        let msg = install_pre_push(&e.ctx).unwrap();
        let hook = e.ctx.root.join(".git/hooks/pre-push");
        assert!(msg.contains("installed"), "{msg}");
        let text = fs::read_to_string(&hook).unwrap();
        let exe = std::env::current_exe().unwrap();
        assert!(
            text.contains(&format!("exec \"{}\" pre-push \"$@\"", exe.display())),
            "{text}"
        );
        assert_eq!(fs::metadata(&hook).unwrap().permissions().mode() & 0o777, 0o755);
        assert!(install_pre_push(&e.ctx).unwrap().contains("installed"));

        fs::write(&hook, "#!/bin/sh\necho mine\n").unwrap();
        let msg = install_pre_push(&e.ctx).unwrap();
        assert!(msg.contains("not Crewhall's"), "{msg}");
        assert_eq!(fs::read_to_string(&hook).unwrap(), "#!/bin/sh\necho mine\n");
    }

    #[test]
    fn the_hook_goes_where_core_hooks_path_says() {
        let e = env();
        crate::git::run(&e.ctx.root, &["config", "core.hooksPath", ".githooks"]).unwrap();
        install_pre_push(&e.ctx).unwrap();
        assert!(e.ctx.root.join(".githooks/pre-push").is_file());
        assert!(!e.ctx.root.join(".git/hooks/pre-push").exists());
    }

    #[test]
    fn init_installs_the_hook_and_reports_it() {
        let e = env();
        let r = crate::init::init(&e.ctx, false).unwrap();
        assert!(r.hook.contains("installed"), "{}", r.hook);
        assert!(e.ctx.root.join(".git/hooks/pre-push").is_file());
    }

    #[test]
    fn chromium_is_found_in_the_macos_cache_too() {
        let e = env();
        let home = e.ctx.root.join("home");
        assert_eq!(chromium(&home), None);
        let mac = home.join("Library/Caches/ms-playwright/chromium-1243");
        fs::create_dir_all(&mac).unwrap();
        assert_eq!(chromium(&home), Some(mac.display().to_string()));
    }
}
