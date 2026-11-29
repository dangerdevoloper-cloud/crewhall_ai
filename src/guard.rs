//! The owner-only list (D3): commands no conductor or worker may run. Owner: Ava.

use anyhow::{Result, bail};
use chrono::{DateTime, Local, SecondsFormat, TimeDelta, Utc};
use regex::Regex;
use std::path::Path;
use std::sync::LazyLock;

use crate::cli::GuardCmd;
use crate::ctx::Ctx;
use crate::model::{Grant, GrantKind, Grants};
use crate::store;

/// The kinds of action only the owner may take (D3, D28).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnerOnly {
    Delete,
    Restart,
    BranchOrHistory,
    Credentials,
    Deploy,
}

impl OwnerOnly {
    pub fn describe(&self) -> &'static str {
        match self {
            OwnerOnly::Delete => "deleting files or data",
            OwnerOnly::Restart => "restarting or stopping servers or services",
            OwnerOnly::BranchOrHistory => "deleting branches or rewriting history",
            OwnerOnly::Credentials => "touching logins or credentials",
            OwnerOnly::Deploy => "deploying or pushing to a server",
        }
    }

    /// The grant that lets one such command through, for the kinds the owner can grant.
    pub fn grant_kind(&self) -> Option<GrantKind> {
        match self {
            OwnerOnly::Deploy => Some(GrantKind::Deploy),
            OwnerOnly::Restart => Some(GrantKind::Restart),
            _ => None,
        }
    }
}

/// `crewhall guard check "<cmd>"`.
pub fn run(cmd: &GuardCmd) -> Result<()> {
    let GuardCmd::Check { command } = cmd;
    let cwd = std::env::current_dir()?;
    match classify_command_in(command, &cwd) {
        Some(k) => println!("owner-only: {}", k.describe()),
        None => println!("allowed"),
    }
    Ok(())
}

// ---------- one-time grants (D28) ----------

/// How long a grant lasts when the owner names no time.
pub const GRANT_MINUTES: u64 = 120;

fn grants_file(ctx: &Ctx) -> std::path::PathBuf {
    ctx.run_dir().join("grants.json")
}

fn grant_lock(ctx: &Ctx) -> std::path::PathBuf {
    ctx.locks_dir().join("grants.lock")
}

pub fn kind_name(k: GrantKind) -> &'static str {
    match k {
        GrantKind::Deploy => "deploy",
        GrantKind::Restart => "restart",
    }
}

fn alive(g: &Grant, at: DateTime<Local>) -> bool {
    DateTime::parse_from_rfc3339(&g.expires).is_ok_and(|e| at < e)
}

fn clock(t: &str) -> String {
    DateTime::parse_from_rfc3339(t)
        .map(|t| t.with_timezone(&Local).format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_else(|_| t.to_string())
}

/// The owner allows one deploy or restart within `minutes`. The binary cannot tell the owner from an agent; the
/// hook refuses `crewhall grant` from every agent shell, so only the owner's own prompt (`!`), terminal or Telegram
/// reaches here.
pub fn grant(ctx: &Ctx, kind: &str, minutes: u64, at: DateTime<Local>) -> Result<String> {
    let kind = match kind.trim().to_lowercase().as_str() {
        "deploy" => GrantKind::Deploy,
        "restart" => GrantKind::Restart,
        other => bail!("a grant is for deploy or restart, not {other:?}"),
    };
    if minutes == 0 || minutes > 24 * 60 {
        bail!("a grant lasts 1 to 1440 minutes, not {minutes}");
    }
    let stamp = |t: DateTime<Local>| t.with_timezone(&Utc).to_rfc3339_opts(SecondsFormat::Secs, true);
    let g = Grant {
        kind,
        granted: stamp(at),
        expires: stamp(at + TimeDelta::minutes(minutes as i64)),
    };
    store::with_lock(&grant_lock(ctx), || {
        let mut all: Grants = store::read_json(&grants_file(ctx))?;
        all.grants.retain(|g| alive(g, at));
        all.grants.push(g.clone());
        store::write_json(&grants_file(ctx), &all)
    })?;
    let name = kind_name(kind);
    Ok(format!(
        "Granted once: {name}, for {minutes} minutes (until {}). The next {name} command is allowed, then the grant \
         is used up.",
        clock(&g.expires)
    ))
}

/// The grants not yet used or expired, oldest first.
pub fn active_grants(ctx: &Ctx, at: DateTime<Local>) -> Result<Vec<Grant>> {
    let all: Grants = store::read_json(&grants_file(ctx))?;
    Ok(all.grants.into_iter().filter(|g| alive(g, at)).collect())
}

/// `crewhall grants`: one line per live grant.
pub fn grants_text(ctx: &Ctx, at: DateTime<Local>) -> Result<String> {
    let live = active_grants(ctx, at)?;
    if live.is_empty() {
        return Ok("no grants (the owner grants one with `crewhall grant deploy|restart`)\n".into());
    }
    Ok(live
        .iter()
        .map(|g| format!("{} until {}\n", kind_name(g.kind), clock(&g.expires)))
        .collect())
}

/// Use up the oldest live grant of `kind`; false when there is none.
pub fn use_grant(ctx: &Ctx, kind: GrantKind, at: DateTime<Local>) -> Result<bool> {
    store::with_lock(&grant_lock(ctx), || {
        let mut all: Grants = store::read_json(&grants_file(ctx))?;
        all.grants.retain(|g| alive(g, at));
        let Some(i) = all.grants.iter().position(|g| g.kind == kind) else {
            store::write_json(&grants_file(ctx), &all)?;
            return Ok(false);
        };
        all.grants.remove(i);
        store::write_json(&grants_file(ctx), &all)?;
        Ok(true)
    })
}

/// Judge a shell command line run in `cwd`. Every simple command in it is judged by its program and arguments,
/// including the ones inside `$(…)`, backticks, `sh -c`, `eval`, `find -exec` and wrappers like `sudo` or `xargs`.
/// An operand of `git checkout` that names an existing file in `cwd` is a path, so the checkout discards changes.
pub fn classify_command_in(cmd: &str, cwd: &Path) -> Option<OwnerOnly> {
    classify_at(cmd, cwd, None, 0)
}

/// Like `classify_command_in`, but every command of kind `granted` passes: what is left on the line is judged. A
/// grant covers a line only when this is none.
pub fn classify_command_except(cmd: &str, cwd: &Path, granted: OwnerOnly) -> Option<OwnerOnly> {
    classify_at(cmd, cwd, Some(granted), 0)
}

/// A kind of owner-only command that a grant lets through while the rest of the line is judged.
type Skip = Option<OwnerOnly>;

/// Judge a file path a tool reads or writes.
pub fn classify_path(path: &str) -> Option<OwnerOnly> {
    let p = path.trim().replace('\\', "/").to_lowercase();
    let p = p.trim_end_matches('/');
    let name = p.rsplit('/').next().unwrap_or(p);
    let env = (name == ".env" || name.starts_with(".env.")) && name != ".env.example" && name != ".env.sample";
    let hit = env
        || name.ends_with(".pem")
        || name.ends_with(".key")
        || name.starts_with("id_rsa")
        || name.starts_with("id_ed25519")
        || name.starts_with("id_ecdsa")
        || name.starts_with("id_dsa")
        || matches!(name, ".netrc" | ".npmrc" | ".pgpass" | ".git-credentials")
        || (name.starts_with("credentials") && name.ends_with(".json"))
        || [".aws/credentials", ".docker/config.json", ".kube/config"]
            .iter()
            .any(|f| p == *f || p.ends_with(&format!("/{f}")));
    hit.then_some(OwnerOnly::Credentials)
}

/// Verbs that name a credential command in an owner-only item. A fixed list, so no secret can be one of them.
const CREDENTIAL_VERBS: &[&str] = &[
    "login",
    "logout",
    "adduser",
    "add-user",
    "token",
    "auth",
    "secret",
    "ssh-key",
    "gpg-key",
    "configure",
    "config",
    "credential",
];

/// What an owner-only item may say about a command line that touches credentials: the program and the credential
/// path, or the program and a fixed verb (`echo .env`, `docker login`). Never the rest of the line, which may hold
/// the secret. Shell scripts, heredocs included, are searched too. `None` when nothing on the line can be named so.
pub fn credential_subject(cmd: &str, cwd: &Path) -> Option<String> {
    subject_at(cmd, cwd, 0)
}

fn subject_at(cmd: &str, cwd: &Path, depth: usize) -> Option<String> {
    if depth > MAX_DEPTH {
        return None;
    }
    for c in lex(cmd, depth)?.iter().filter(|c| !c.arith) {
        let path = c
            .redirects
            .iter()
            .map(|(_, t)| t)
            .chain(&c.words)
            .find(|w| names_credential(w));
        if path.is_none() {
            let scripts = c
                .heredocs
                .iter()
                .chain(c.words.iter().filter(|w| w.contains(char::is_whitespace)));
            if let Some(s) = scripts.into_iter().find_map(|t| subject_at(t, cwd, depth + 1)) {
                return Some(s);
            }
            if classify_words(&c.words, cwd, None, depth) != Some(OwnerOnly::Credentials) {
                continue;
            }
        }
        let lead = c.words.iter().find(|w| {
            !is_assignment(w)
                && !KEYWORDS.contains(&w.as_str())
                && !w.starts_with('-')
                && !WRAPPERS.contains(&program(w).as_str())
        });
        let verb = c
            .words
            .iter()
            .map(|w| w.to_lowercase())
            .find(|w| CREDENTIAL_VERBS.contains(&w.as_str()));
        let path = path.map(|p| p.rsplit('=').next().unwrap_or(p).to_string());
        let parts: Vec<String> = [lead.map(|w| program(w)), verb, path].into_iter().flatten().collect();
        return (!parts.is_empty()).then(|| parts.join(" "));
    }
    None
}

/// Deeper nesting than this is not judged; it is blocked.
const MAX_DEPTH: usize = 24;
/// Stands in for the output of a command substitution inside a word.
const MARK: char = '\u{1}';

const WRAPPERS: &[&str] = &[
    "sudo", "doas", "env", "command", "builtin", "exec", "nohup", "time", "nice", "ionice", "timeout", "xargs",
    "stdbuf", "watch", "setsid", "strace", "npx", "bunx",
];
const KEYWORDS: &[&str] = &["!", "{", "}", "if", "then", "else", "elif", "do", "while", "until"];
const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh", "ash", "fish"];
const SQL_CLIENTS: &[&str] = &["psql", "mysql", "mariadb", "sqlite3"];
const SERVICE_VERBS: &[&str] = &[
    "restart",
    "stop",
    "start",
    "reload",
    "try-restart",
    "reload-or-restart",
    "try-reload-or-restart",
    "kill",
];

static DESTRUCTIVE_SQL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)\b(drop|truncate|delete\s+from|source)\b|(^|[\s'"])\.read\b"#).expect("valid regex")
});
static REDIS_FLUSH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bflush(all|db)\b").expect("valid regex"));
static MONGO_DROP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\bdropdatabase\b|\.drop\s*\(|\bdeletemany\s*\(|\bremove\s*\(\s*\{\s*\}\s*\)").expect("valid regex")
});

fn classify_at(cmd: &str, cwd: &Path, skip: Skip, depth: usize) -> Option<OwnerOnly> {
    if depth > MAX_DEPTH {
        return Some(OwnerOnly::Delete);
    }
    let Some(cmds) = lex(cmd, depth) else {
        return Some(OwnerOnly::Delete);
    };
    for c in &cmds {
        if c.arith {
            // Variables here are numbers, not programs; a word that names a program is still judged.
            let words: Vec<String> = c.words.iter().skip_while(|w| is_unknown_program(w)).cloned().collect();
            if let Some(k) = classify_words(&words, cwd, skip, depth) {
                return Some(k);
            }
            continue;
        }
        if c.redirects.iter().any(|(_, t)| names_credential(t)) {
            return Some(OwnerOnly::Credentials);
        }
        if let Some(k) = classify_words(&c.words, cwd, skip, depth) {
            return Some(k);
        }
        // A SQL client reading a file: what it runs is unknown.
        if c.redirects.iter().any(|(d, _)| *d == '<')
            && c.words.iter().any(|w| SQL_CLIENTS.contains(&program(w).as_str()))
        {
            return Some(OwnerOnly::Delete);
        }
    }
    // A SQL client fed by a pipe with no SQL of its own: what it runs is unknown (`cat x.sql | psql`).
    if cmd.contains('|')
        && cmds.iter().any(|c| {
            c.words.iter().any(|w| SQL_CLIENTS.contains(&program(w).as_str()))
                && !c.words.iter().any(|w| {
                    matches!(w.as_str(), "-c" | "-e" | "--command" | "--execute")
                        || w.starts_with("--command=")
                        || w.starts_with("--execute=")
                })
        })
    {
        return Some(OwnerOnly::Delete);
    }
    // A database client anywhere on the line: what it runs may come from an argument, a pipe or a heredoc.
    let on_line = |clients: &[&str]| {
        cmds.iter()
            .any(|c| c.words.iter().any(|w| clients.contains(&program(w).as_str())))
    };
    if (on_line(SQL_CLIENTS) && DESTRUCTIVE_SQL.is_match(cmd))
        || (on_line(&["redis-cli"]) && REDIS_FLUSH.is_match(cmd))
        || (on_line(&["mongo", "mongosh"]) && MONGO_DROP.is_match(cmd))
    {
        return Some(OwnerOnly::Delete);
    }
    // A shell reading its script from stdin or a substitution: heredoc bodies and other arguments are code.
    if cmds.iter().any(|c| feeds_shell(&c.words)) {
        for c in &cmds {
            for text in c.heredocs.iter().chain(c.words.iter()) {
                if let Some(k) = classify_at(text, cwd, skip, depth + 1) {
                    return Some(k);
                }
            }
        }
    }
    None
}

/// The program name as written, without its directory, in lower case.
fn program(word: &str) -> String {
    word.rsplit('/').next().unwrap_or(word).to_lowercase()
}

/// A program name that comes from a variable or a substitution: what runs is unknown.
fn is_unknown_program(word: &str) -> bool {
    program(word).contains(['$', MARK])
}

fn is_assignment(word: &str) -> bool {
    match word.split_once('=') {
        Some((name, _)) => {
            !name.is_empty()
                && !name.starts_with(|c: char| c.is_ascii_digit())
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        }
        None => false,
    }
}

/// A word that names a credential file, alone or after `=` (as in `--env-file=.env`). A sentence is not a path.
fn names_credential(word: &str) -> bool {
    let value = word.rsplit('=').next().unwrap_or(word);
    [word, value].iter().any(|w| {
        let name = w.rsplit('/').next().unwrap_or(w);
        !name.chars().any(char::is_whitespace) && classify_path(w).is_some()
    })
}

/// A short option cluster (`-fd`) that contains one of `letters`.
fn short_has(arg: &str, letters: &[char]) -> bool {
    arg.len() > 1 && arg.starts_with('-') && !arg.starts_with("--") && arg[1..].chars().any(|c| letters.contains(&c))
}

/// Index of the first argument that is not an option; options in `with_value` take the next argument.
fn sub_index(args: &[String], with_value: &[&str]) -> usize {
    let mut j = 0;
    while j < args.len() {
        let a = args[j].as_str();
        if a == "--" {
            return j + 1;
        }
        if !a.starts_with('-') || a == "-" {
            return j;
        }
        j += if with_value.contains(&a) { 2 } else { 1 };
    }
    args.len()
}

fn word_at(args: &[String], j: usize) -> &str {
    args.get(j).map(String::as_str).unwrap_or("")
}

/// The script a shell runs with `-c`, if any.
fn dash_c_script(args: &[String]) -> Option<&str> {
    let pos = args.iter().position(|a| a == "-c" || short_has(a, &['c']))?;
    args[pos + 1..].iter().find(|a| !a.starts_with('-')).map(String::as_str)
}

/// A shell that reads its script from stdin, or runs one built by a command substitution.
fn feeds_shell(words: &[String]) -> bool {
    words.iter().enumerate().any(|(k, w)| {
        let p = program(w);
        let args = &words[k + 1..];
        if p == "eval" {
            return args.iter().any(|a| a.contains(MARK));
        }
        if !SHELLS.contains(&p.as_str()) {
            return false;
        }
        match dash_c_script(args) {
            Some(script) => script.contains(MARK),
            None => args.iter().any(|a| a == "-s") || args.iter().all(|a| a.starts_with('-')),
        }
    })
}

/// One simple command's kind; the granted kind (`skip`) counts as allowed, here and in every command nested in it.
fn classify_words(words: &[String], cwd: &Path, skip: Skip, depth: usize) -> Option<OwnerOnly> {
    classify_simple(words, cwd, skip, depth).filter(|k| Some(*k) != skip)
}

fn classify_simple(words: &[String], cwd: &Path, skip: Skip, depth: usize) -> Option<OwnerOnly> {
    use OwnerOnly::*;
    if depth > MAX_DEPTH {
        return Some(Delete);
    }
    if words.iter().any(|w| names_credential(w)) {
        return Some(Credentials);
    }
    if words.iter().any(|w| bypasses_lock(w)) {
        return Some(BranchOrHistory);
    }
    if data_reset(words) {
        return Some(Delete);
    }
    let start = words
        .iter()
        .position(|w| !is_assignment(w) && !KEYWORDS.contains(&w.as_str()))?;
    if is_unknown_program(&words[start]) {
        return Some(Delete);
    }
    let prog = program(&words[start]);
    // A package runner's `vercel@latest` is `vercel`.
    let prog = prog.split('@').next().filter(|p| !p.is_empty()).unwrap_or(&prog);
    let args = &words[start + 1..];
    let has = |names: &[&str]| args.iter().any(|a| names.contains(&a.as_str()));
    let sub = word_at(args, sub_index(args, &[]));
    match prog {
        "command" if matches!(word_at(args, 0), "-v" | "-V") => None,
        p if WRAPPERS.contains(&p) => wrapped(args, cwd, skip, depth),
        p if SHELLS.contains(&p) || p == "su" => dash_c_script(args).and_then(|s| classify_at(s, cwd, skip, depth + 1)),
        "eval" => classify_at(&args.join(" "), cwd, skip, depth + 1),
        "rm" | "rmdir" | "unlink" | "shred" | "truncate" | "dropdb" => Some(Delete),
        "find" => classify_find(args, cwd, skip, depth),
        "rsync"
            if args
                .iter()
                .any(|a| a.starts_with("--delete") || a == "--remove-source-files") =>
        {
            Some(Delete)
        }
        "psql" if args.iter().any(|a| a.starts_with("-f") || a.starts_with("--file")) => Some(Delete),
        "ssh" => classify_ssh(args, cwd, skip, depth),
        "kubectl" => classify_kubectl(args),
        "git" => classify_git(args, cwd),
        "docker" | "podman" => classify_docker(args),
        "docker-compose" | "podman-compose" => classify_compose(args),
        "systemctl" | "service" if has(SERVICE_VERBS) => Some(Restart),
        "reboot" | "shutdown" | "poweroff" | "halt" | "kill" | "pkill" | "killall" => Some(Restart),
        "pm2" if matches!(sub, "restart" | "stop" | "delete" | "reload" | "kill") => Some(Restart),
        "gh" if matches!(sub, "auth" | "secret" | "ssh-key" | "gpg-key") => Some(Credentials),
        "aws" if has(&["configure"]) => Some(Credentials),
        "npm" | "pnpm" | "yarn" if matches!(sub, "login" | "adduser" | "add-user" | "logout" | "token") => {
            Some(Credentials)
        }
        "ssh-keygen" | "ssh-add" | "passwd" | "chpasswd" => Some(Credentials),
        "crewhall" => classify_crewhall(args, cwd, skip, depth),
        // Deploys (D28). A verb anywhere among the arguments counts, so options with values before it change nothing.
        "vercel" if has(&["deploy"]) || args.iter().any(|a| a == "--prod" || a.starts_with("--prod=")) => Some(Deploy),
        "netlify" | "fly" | "flyctl" | "serverless" | "sls" | "eb" | "cdk" | "gcloud" | "aws" if has(&["deploy"]) => {
            Some(Deploy)
        }
        "railway" if has(&["up"]) => Some(Deploy),
        "heroku" => Some(Deploy),
        "helm" if has(&["install", "upgrade", "rollback"]) => Some(Deploy),
        "terraform" if has(&["apply", "destroy"]) => Some(Deploy),
        "pulumi" if has(&["up", "destroy"]) => Some(Deploy),
        "npm" | "pnpm" | "yarn" | "cargo" if has(&["publish"]) && !has(&["--dry-run"]) => Some(Deploy),
        "rsync" | "scp" if remote_target(args) => Some(Deploy),
        _ => None,
    }
}

/// The last operand names another machine: `host:path`, `user@host:`, `host::module` or `rsync://…`.
fn remote_target(args: &[String]) -> bool {
    args.iter().rev().find(|a| !a.starts_with('-')).is_some_and(|t| {
        t.contains("://")
            || t.split_once(':')
                .is_some_and(|(host, _)| !host.is_empty() && !host.contains('/'))
    })
}

/// `crewhall heavy [--] <cmd>` and `crewhall run <worker> [--] <cmd>` run `<cmd>`, so it is judged like a wrapper's,
/// as the joined text the binary itself checks.
fn classify_crewhall(args: &[String], cwd: &Path, skip: Skip, depth: usize) -> Option<OwnerOnly> {
    let j = sub_index(args, &[]);
    let from = match word_at(args, j) {
        "heavy" => j + 1,
        "run" => j + 2,
        _ => return None,
    };
    let mut cmd = args.get(from..).unwrap_or(&[]);
    if cmd.first().is_some_and(|a| a == "--") {
        cmd = &cmd[1..];
    }
    classify_at(&cmd.join(" "), cwd, skip, depth + 1)
}

/// An assignment that gets past the main-branch pre-push lock: `CREWHALL_MERGE` (which tells the lock a push comes
/// from `crewhall merge`) or a git config variable that moves the hooks folder.
fn bypasses_lock(word: &str) -> bool {
    is_assignment(word) && (word.starts_with("CREWHALL_MERGE=") || word.to_lowercase().contains("hookspath"))
}

/// A command that wipes a database, wherever its program sits among the words (`npx prisma`, `bundle exec rake`,
/// `python manage.py`, `python -m django`), with or without a package version (`npx prisma@5`).
fn data_reset(words: &[String]) -> bool {
    words.iter().enumerate().any(|(k, w)| {
        let rest = &words[k + 1..];
        let has = |name: &str| rest.iter().any(|a| a == name);
        let p = program(w);
        match p.split('@').next().unwrap_or(&p) {
            "prisma" => (has("migrate") && has("reset")) || has("--force-reset"),
            "rails" | "rake" => rest.iter().any(|a| {
                a.starts_with("db:drop")
                    || a.starts_with("db:purge")
                    || a.starts_with("db:truncate")
                    || matches!(
                        a.as_str(),
                        "db:reset" | "db:migrate:reset" | "db:schema:load" | "db:setup"
                    )
            }),
            "django-admin" | "manage.py" | "django" => has("flush"),
            _ => false,
        }
    })
}

/// The command a wrapper runs. Its options may take values (`sudo -u bob rm`), so every later position is tried
/// as the start of the command; a nested wrapper already tries every position after it.
fn wrapped(args: &[String], cwd: &Path, skip: Skip, depth: usize) -> Option<OwnerOnly> {
    for k in 0..args.len() {
        // `sudo -u $USER ls`: a variable right after an option is that option's value, not the program.
        let option_value = k > 0 && args[k - 1].starts_with('-') && is_unknown_program(&args[k]);
        if !option_value && let Some(kind) = classify_words(&args[k..], cwd, skip, depth + 1) {
            return Some(kind);
        }
        if WRAPPERS.contains(&program(&args[k]).as_str()) {
            return None;
        }
    }
    None
}

fn classify_find(args: &[String], cwd: &Path, skip: Skip, depth: usize) -> Option<OwnerOnly> {
    if args.iter().any(|a| a == "-delete") {
        return Some(OwnerOnly::Delete);
    }
    let mut i = 0;
    while i < args.len() {
        if matches!(args[i].as_str(), "-exec" | "-execdir" | "-ok" | "-okdir") {
            let rest = &args[i + 1..];
            let end = rest.iter().position(|a| a == ";" || a == "+").unwrap_or(rest.len());
            if let Some(k) = classify_words(&rest[..end], cwd, skip, depth + 1) {
                return Some(k);
            }
            i += end;
        }
        i += 1;
    }
    None
}

/// `ssh [options] host [command…]`: the remote command is judged like a local one; any other remote command runs on a
/// server, so it is a deploy (D28). A bare login is allowed.
fn classify_ssh(args: &[String], cwd: &Path, skip: Skip, depth: usize) -> Option<OwnerOnly> {
    let with_value = [
        "-B", "-b", "-c", "-D", "-E", "-e", "-F", "-I", "-i", "-J", "-L", "-l", "-m", "-O", "-o", "-p", "-Q", "-R",
        "-S", "-W", "-w",
    ];
    let host = sub_index(args, &with_value);
    let remote = args.get(host + 1..).unwrap_or(&[]);
    if remote.is_empty() {
        return None;
    }
    classify_at(&remote.join(" "), cwd, skip, depth + 1).or(Some(OwnerOnly::Deploy))
}

fn classify_kubectl(args: &[String]) -> Option<OwnerOnly> {
    use OwnerOnly::*;
    let with_value = [
        "-n",
        "--namespace",
        "--context",
        "--kubeconfig",
        "--cluster",
        "--user",
        "-s",
        "--server",
    ];
    let j = sub_index(args, &with_value);
    let rest = args.get(j + 1..).unwrap_or(&[]);
    let to_zero = rest
        .iter()
        .enumerate()
        .any(|(k, a)| a == "--replicas=0" || (a == "--replicas" && word_at(rest, k + 1) == "0"));
    match word_at(args, j) {
        "delete" => Some(Delete),
        "drain" => Some(Restart),
        "rollout" if word_at(rest, sub_index(rest, &[])) == "restart" => Some(Restart),
        "scale" if to_zero => Some(Restart),
        "rollout" if matches!(word_at(rest, sub_index(rest, &[])), "status" | "history") => None,
        "apply" | "rollout" | "set" | "scale" | "replace" => Some(Deploy),
        _ => None,
    }
}

fn classify_git(args: &[String], cwd: &Path) -> Option<OwnerOnly> {
    use OwnerOnly::*;
    let j = sub_index(args, &["-C", "-c", "--git-dir", "--work-tree", "--namespace"]);
    let pre = &args[..j.min(args.len())];
    if pre.iter().any(|a| a.to_lowercase().contains("credential")) {
        return Some(Credentials);
    }
    // Another hooks folder skips the main-branch pre-push lock.
    let hooks_path = |a: &String| a.to_lowercase().contains("hookspath");
    if pre.iter().any(hooks_path) {
        return Some(BranchOrHistory);
    }
    // `git -C dir` runs in dir, so the paths it names are there.
    let dir = pre
        .iter()
        .enumerate()
        .filter(|(_, a)| *a == "-C")
        .fold(cwd.to_path_buf(), |d, (k, _)| d.join(word_at(pre, k + 1)));
    let sub = word_at(args, j);
    let rest = args.get(j + 1..).unwrap_or(&[]);
    let has = |names: &[&str]| rest.iter().any(|a| names.contains(&a.as_str()));
    let first = word_at(rest, 0);
    let force_or_delete = |a: &String| {
        matches!(
            a.as_str(),
            "--force" | "--force-if-includes" | "--delete" | "--mirror" | "--prune"
        ) || a.starts_with("--force-with-lease")
            || short_has(a, &['f', 'd'])
            || a.starts_with(':')
            || a.starts_with('+')
    };
    match sub {
        "clean" if !rest.iter().any(|a| a == "--dry-run" || short_has(a, &['n'])) => Some(Delete),
        "rm" => Some(Delete),
        // `-B` and `-C` move an existing branch to a new commit.
        "checkout" if rest.iter().any(|a| short_has(a, &['B'])) => Some(BranchOrHistory),
        "switch" if has(&["--force-create"]) || rest.iter().any(|a| short_has(a, &['C'])) => Some(BranchOrHistory),
        // Both overwrite uncommitted changes in the working tree; `restore --staged` alone only unstages.
        "checkout" if has(&["--", ".", "-f", "--force"]) || checkout_paths(rest, &dir) => Some(Delete),
        "switch" if has(&["--discard-changes", "-f", "--force"]) => Some(Delete),
        "restore" if !staged_only(rest) => Some(Delete),
        "stash" if matches!(first, "drop" | "clear") => Some(Delete),
        "worktree" if first == "remove" => Some(Delete),
        "branch" | "tag" if has(&["--delete"]) || rest.iter().any(|a| short_has(a, &['d', 'D'])) => {
            Some(BranchOrHistory)
        }
        // -M and -C move or copy a branch over an existing one; -f on a tag moves it.
        "branch" if has(&["--force"]) || rest.iter().any(|a| short_has(a, &['f', 'M', 'C'])) => Some(BranchOrHistory),
        "tag" if has(&["--force"]) || rest.iter().any(|a| short_has(a, &['f'])) => Some(BranchOrHistory),
        "push" if rest.iter().any(force_or_delete) || has(&["--no-verify"]) || pushes_main(rest) => {
            Some(BranchOrHistory)
        }
        "push" if pushes_to_heroku(rest) => Some(Deploy),
        "config" if rest.iter().any(hooks_path) => Some(BranchOrHistory),
        "reset" if has(&["--hard", "--merge"]) => Some(BranchOrHistory),
        "revert" | "rebase" | "filter-branch" | "filter-repo" | "update-ref" => Some(BranchOrHistory),
        "reflog" if matches!(first, "expire" | "delete") => Some(BranchOrHistory),
        "config" if rest.iter().any(|a| a.to_lowercase().contains("credential")) => Some(Credentials),
        s if s.starts_with("credential") => Some(Credentials),
        _ => None,
    }
}

/// A push whose destination is the main branch (`main`, `HEAD:main`, `x:refs/heads/master`, …) or every branch.
/// Every operand counts, the remote too, so an unusual remote name fails closed.
fn pushes_main(rest: &[String]) -> bool {
    let with_value = ["--repo", "-o", "--push-option", "--receive-pack", "--exec"];
    rest.iter()
        .any(|a| matches!(a.as_str(), "--all" | "--branches" | "--mirror"))
        || operands(rest, &with_value).iter().any(|op| {
            let dest = op.rsplit(':').next().unwrap_or(op).trim_start_matches('+');
            let dest = dest.strip_prefix("refs/").unwrap_or(dest);
            matches!(dest.strip_prefix("heads/").unwrap_or(dest), "main" | "master")
        })
}

/// A push whose remote is Heroku: a deploy (D28).
fn pushes_to_heroku(rest: &[String]) -> bool {
    operands(rest, &["--repo", "-o", "--push-option", "--receive-pack", "--exec"])
        .first()
        .is_some_and(|r| *r == "heroku" || r.contains("heroku.com"))
}

/// `git checkout` operands that are paths, not a branch: one that exists in `dir`, a pattern no branch name can be
/// (`*`, `?`, `[`, a leading `:`), or paths read from a file.
fn checkout_paths(rest: &[String], dir: &Path) -> bool {
    rest.iter().any(|a| a.starts_with("--pathspec-from-file"))
        || operands(rest, &["-b", "-B", "--orphan"])
            .iter()
            .any(|op| op.contains(['*', '?', '[']) || op.starts_with(':') || dir.join(op).exists())
}

fn staged_only(rest: &[String]) -> bool {
    let staged = rest.iter().any(|a| a == "--staged" || short_has(a, &['S']));
    let worktree = rest.iter().any(|a| a == "--worktree" || short_has(a, &['W']));
    staged && !worktree
}

fn classify_docker(args: &[String]) -> Option<OwnerOnly> {
    use OwnerOnly::*;
    let j = sub_index(
        args,
        &["-H", "--host", "--context", "-c", "--config", "-l", "--log-level"],
    );
    let rest = args.get(j + 1..).unwrap_or(&[]);
    let sub = word_at(args, j);
    match sub {
        "rm" | "rmi" => Some(Delete),
        "restart" | "stop" | "kill" => Some(Restart),
        "login" | "logout" => Some(Credentials),
        "push" => Some(Deploy),
        "compose" => classify_compose(rest),
        "volume" | "container" | "image" | "network" | "system" | "builder" => {
            match word_at(rest, sub_index(rest, &[])) {
                "rm" | "remove" | "prune" => Some(Delete),
                "restart" | "stop" | "kill" if sub == "container" => Some(Restart),
                "push" if sub == "image" => Some(Deploy),
                _ => None,
            }
        }
        _ => None,
    }
}

fn classify_compose(args: &[String]) -> Option<OwnerOnly> {
    let with_value = [
        "-f",
        "--file",
        "-p",
        "--project-name",
        "--profile",
        "--env-file",
        "--project-directory",
        "--ansi",
        "--progress",
    ];
    match word_at(args, sub_index(args, &with_value)) {
        "restart" | "down" | "stop" | "kill" => Some(OwnerOnly::Restart),
        "rm" => Some(OwnerOnly::Delete),
        _ => None,
    }
}

// ---------- files a command writes ----------

/// A file a shell command writes. When `path` turns out to be a directory, the file is `path/<name>`
/// (as in `cp src/a.rs dir`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Written {
    pub path: String,
    pub name: Option<String>,
}

/// The files a command line writes: `>` and `>>` targets, `tee` files, `sed -i` files, `cp` and `mv` destinations
/// and `touch` files. Targets built from variables or globs, and `/dev/…`, are left out (they cannot be named).
pub fn write_targets(cmd: &str) -> Vec<Written> {
    let Some(cmds) = lex(cmd, 0) else {
        return vec![];
    };
    let mut out = vec![];
    for c in cmds.iter().filter(|c| !c.arith) {
        out.extend(c.redirects.iter().filter(|(d, _)| *d == '>').map(|(_, t)| plain(t)));
        let Some(start) = c
            .words
            .iter()
            .position(|w| !is_assignment(w) && !KEYWORDS.contains(&w.as_str()))
        else {
            continue;
        };
        let args = &c.words[start + 1..];
        match program(&c.words[start]).as_str() {
            "tee" => out.extend(operands(args, &[]).into_iter().map(plain)),
            "touch" => out.extend(operands(args, &["-d", "-r", "-t"]).into_iter().map(plain)),
            "sed" if args.iter().any(|a| a.starts_with("--in-place") || short_has(a, &['i'])) => {
                let by_option = args.iter().any(|a| {
                    matches!(a.as_str(), "-e" | "-f") || a.starts_with("--expression") || a.starts_with("--file")
                });
                let files = operands(args, &["-e", "-f", "-l"]);
                let skip = usize::from(!by_option);
                out.extend(files.into_iter().skip(skip).map(plain));
            }
            "cp" | "mv" => out.extend(copy_targets(args)),
            _ => {}
        }
    }
    out.retain(|w| {
        !w.path.is_empty() && !w.path.contains(['$', MARK, '*', '?', '[', '~']) && !w.path.starts_with("/dev/")
    });
    out
}

fn plain(path: &str) -> Written {
    Written {
        path: path.to_string(),
        name: None,
    }
}

/// The arguments that are not options; options in `with_value` take the next argument.
fn operands<'a>(args: &'a [String], with_value: &[&str]) -> Vec<&'a str> {
    let mut out = vec![];
    let mut options = true;
    let mut j = 0;
    while j < args.len() {
        let a = args[j].as_str();
        if options && a == "--" {
            options = false;
        } else if options && a.starts_with('-') && a != "-" {
            if with_value.contains(&a) {
                j += 1;
            }
        } else if a != "-" {
            out.push(a);
        }
        j += 1;
    }
    out
}

fn base_name(path: &str) -> &str {
    let p = path.trim_end_matches('/');
    p.rsplit('/').next().unwrap_or(p)
}

/// Where `cp` and `mv` write: the last operand, or `<dir>/<name>` for each source when the target is a directory.
fn copy_targets(args: &[String]) -> Vec<Written> {
    let into = |dir: &str, src: &str| plain(&format!("{}/{}", dir.trim_end_matches('/'), base_name(src)));
    let ops = operands(args, &["-t", "--target-directory", "-S", "--suffix"]);
    let dir = args
        .iter()
        .position(|a| a == "-t" || a == "--target-directory")
        .and_then(|k| args.get(k + 1))
        .map(String::as_str)
        .or_else(|| args.iter().find_map(|a| a.strip_prefix("--target-directory=")));
    if let Some(dir) = dir {
        return ops.iter().map(|s| into(dir, s)).collect();
    }
    match ops.split_last() {
        Some((dest, [src])) if !dest.ends_with('/') => vec![Written {
            path: dest.to_string(),
            name: Some(base_name(src).to_string()),
        }],
        Some((dest, srcs)) => srcs.iter().map(|s| into(dest, s)).collect(),
        None => vec![],
    }
}

// ---------- the shell lexer ----------

/// One simple command: its words with quotes removed, the heredoc bodies fed to it, and its redirections as
/// (`<` or `>`, target). `arith` marks the inside of `$(( … ))` or `(( … ))`: numbers and variables, not a command.
#[derive(Debug, Default)]
struct Simple {
    words: Vec<String>,
    heredocs: Vec<String>,
    redirects: Vec<(char, String)>,
    arith: bool,
}

/// Split a command line into simple commands. `None` when it nests deeper than `MAX_DEPTH`.
fn lex(cmd: &str, depth: usize) -> Option<Vec<Simple>> {
    let mut lx = Lexer {
        s: cmd.chars().collect(),
        i: 0,
        out: vec![],
        too_deep: false,
        herestring: false,
        redirect: None,
        arith: false,
    };
    lx.list(false, depth);
    if lx.too_deep {
        return None;
    }
    Some(
        lx.out
            .into_iter()
            .filter(|c| !c.words.is_empty() || !c.heredocs.is_empty())
            .collect(),
    )
}

struct Lexer {
    s: Vec<char>,
    i: usize,
    /// Every simple command seen, nested ones included, in the order they start.
    out: Vec<Simple>,
    too_deep: bool,
    /// Set after `<<<`: the next word is stdin data, kept with the heredocs.
    herestring: bool,
    /// Set after `<`, `>` (direction) and whether it was `<&` / `>&`: the next word is the redirection target.
    redirect: Option<(char, bool)>,
    /// Inside arithmetic: new simple commands are marked `arith`.
    arith: bool,
}

impl Lexer {
    fn peek(&self, k: usize) -> Option<char> {
        self.s.get(self.i + k).copied()
    }

    fn new_cmd(&mut self) -> usize {
        self.redirect = None;
        self.out.push(Simple {
            arith: self.arith,
            ..Simple::default()
        });
        self.out.len() - 1
    }

    fn end_word(&mut self, cur: usize, word: &mut Option<String>) {
        if let Some(w) = word.take() {
            if std::mem::take(&mut self.herestring) {
                self.out[cur].heredocs.push(w);
            } else if let Some((dir, dup)) = self.redirect.take() {
                // `2>&1`, `>&-`: a file descriptor, not a file.
                if !(dup && (w == "-" || w.chars().all(|c| c.is_ascii_digit()))) {
                    self.out[cur].redirects.push((dir, w));
                }
            } else {
                self.out[cur].words.push(w);
            }
        }
    }

    /// Parse until the end, or (with `sub`) until the `)` that closes a `$(`, `<(` or `>(`.
    fn list(&mut self, sub: bool, depth: usize) {
        if depth > MAX_DEPTH {
            self.too_deep = true;
            self.i = self.s.len();
            return;
        }
        let outer_herestring = std::mem::take(&mut self.herestring);
        let outer_redirect = self.redirect.take();
        let mut cur = self.new_cmd();
        let mut word: Option<String> = None;
        // Heredocs opened on this line: (delimiter, owning command); bodies start after the newline.
        let mut pending: Vec<(String, usize)> = vec![];
        let mut level = 0usize;
        while let Some(c) = self.peek(0) {
            match c {
                ' ' | '\t' | '\r' => {
                    self.i += 1;
                    self.end_word(cur, &mut word);
                }
                '\n' => {
                    self.i += 1;
                    self.end_word(cur, &mut word);
                    for (delim, owner) in std::mem::take(&mut pending) {
                        let body = self.heredoc_body(&delim);
                        self.out[owner].heredocs.push(body);
                    }
                    cur = self.new_cmd();
                }
                '&' if self.peek(1) == Some('>') => {
                    self.i += 2;
                    self.end_word(cur, &mut word);
                    self.redirect = Some(('>', false));
                }
                ';' | '&' | '|' => {
                    self.i += 1;
                    self.end_word(cur, &mut word);
                    cur = self.new_cmd();
                }
                '(' if word.is_none() && self.peek(1) == Some('(') => {
                    self.i += 2;
                    self.arithmetic(depth);
                }
                '(' => {
                    self.i += 1;
                    self.end_word(cur, &mut word);
                    level += 1;
                    cur = self.new_cmd();
                }
                ')' => {
                    self.i += 1;
                    self.end_word(cur, &mut word);
                    if level == 0 && sub {
                        self.herestring = outer_herestring;
                        self.redirect = outer_redirect;
                        return;
                    }
                    level = level.saturating_sub(1);
                    cur = self.new_cmd();
                }
                '#' if word.is_none() => {
                    while self.peek(0).is_some_and(|c| c != '\n') {
                        self.i += 1;
                    }
                }
                '\\' => {
                    self.i += 1;
                    if let Some(n) = self.peek(0) {
                        self.i += 1;
                        if n != '\n' {
                            word.get_or_insert_with(String::new).push(n);
                        }
                    }
                }
                '\'' => {
                    self.i += 1;
                    let w = word.get_or_insert_with(String::new);
                    while let Some(n) = self.peek(0) {
                        self.i += 1;
                        if n == '\'' {
                            break;
                        }
                        w.push(n);
                    }
                }
                '"' => {
                    self.i += 1;
                    let mut w = word.take().unwrap_or_default();
                    self.double_quoted(&mut w, depth);
                    word = Some(w);
                }
                '$' if self.peek(1) == Some('(') && self.peek(2) == Some('(') => {
                    self.i += 3;
                    self.arithmetic(depth);
                    word.get_or_insert_with(String::new).push(MARK);
                }
                '$' if self.peek(1) == Some('(') => {
                    self.i += 2;
                    self.substitution(depth);
                    word.get_or_insert_with(String::new).push(MARK);
                }
                '`' => {
                    self.i += 1;
                    self.backtick(depth + 1);
                    word.get_or_insert_with(String::new).push(MARK);
                }
                '<' | '>' if self.peek(1) == Some('(') => {
                    self.i += 2;
                    self.end_word(cur, &mut word);
                    self.list(true, depth + 1);
                }
                '<' if self.peek(1) == Some('<') && self.peek(2) == Some('<') => {
                    // A here-string: the next word is fed to stdin, like a heredoc body.
                    self.i += 3;
                    self.end_word(cur, &mut word);
                    self.herestring = true;
                }
                '<' if self.peek(1) == Some('<') => {
                    self.i += 2;
                    self.end_word(cur, &mut word);
                    if self.peek(0) == Some('-') {
                        self.i += 1;
                    }
                    while matches!(self.peek(0), Some(' ' | '\t')) {
                        self.i += 1;
                    }
                    let delim = self.delimiter();
                    pending.push((delim, cur));
                }
                '<' | '>' => {
                    self.i += 1;
                    // `2>`: digits right before the operator name a file descriptor, not a word.
                    if word
                        .as_deref()
                        .is_some_and(|w| !w.is_empty() && w.chars().all(|c| c.is_ascii_digit()))
                    {
                        word = None;
                    }
                    self.end_word(cur, &mut word);
                    let dup = self.peek(0) == Some('&');
                    if dup || (c == '>' && self.peek(0) == Some('|')) {
                        self.i += 1;
                    }
                    self.redirect = Some((c, dup));
                }
                _ => {
                    self.i += 1;
                    word.get_or_insert_with(String::new).push(c);
                }
            }
        }
        self.end_word(cur, &mut word);
        self.herestring = outer_herestring;
        self.redirect = outer_redirect;
    }

    fn double_quoted(&mut self, w: &mut String, depth: usize) {
        while let Some(c) = self.peek(0) {
            match c {
                '"' => {
                    self.i += 1;
                    return;
                }
                '\\' => {
                    self.i += 1;
                    if let Some(n) = self.peek(0) {
                        self.i += 1;
                        if !matches!(n, '"' | '\\' | '$' | '`' | '\n') {
                            w.push('\\');
                        }
                        if n != '\n' {
                            w.push(n);
                        }
                    }
                }
                '$' if self.peek(1) == Some('(') && self.peek(2) == Some('(') => {
                    self.i += 3;
                    self.arithmetic(depth);
                    w.push(MARK);
                }
                '$' if self.peek(1) == Some('(') => {
                    self.i += 2;
                    self.substitution(depth);
                    w.push(MARK);
                }
                '`' => {
                    self.i += 1;
                    self.backtick(depth + 1);
                    w.push(MARK);
                }
                _ => {
                    self.i += 1;
                    w.push(c);
                }
            }
        }
    }

    /// A `$(` command substitution up to its `)`: a command even inside arithmetic.
    fn substitution(&mut self, depth: usize) {
        let outer = std::mem::replace(&mut self.arith, false);
        self.list(true, depth + 1);
        self.arith = outer;
    }

    /// Arithmetic up to its `))`. Its words are marked `arith`; substitutions inside it are still commands.
    fn arithmetic(&mut self, depth: usize) {
        let outer = std::mem::replace(&mut self.arith, true);
        self.list(true, depth + 1);
        self.arith = outer;
        if self.peek(0) == Some(')') {
            self.i += 1;
        }
    }

    /// The text up to the closing backtick, parsed as its own command line.
    fn backtick(&mut self, depth: usize) {
        let mut inner = String::new();
        while let Some(c) = self.peek(0) {
            self.i += 1;
            match c {
                '`' => break,
                '\\' if matches!(self.peek(0), Some('`' | '\\' | '$')) => {
                    inner.push(self.s[self.i]);
                    self.i += 1;
                }
                _ => inner.push(c),
            }
        }
        match lex(&inner, depth) {
            Some(cmds) => self.out.extend(cmds),
            None => self.too_deep = true,
        }
    }

    /// A heredoc delimiter word, with its quotes removed.
    fn delimiter(&mut self) -> String {
        let mut d = String::new();
        while let Some(c) = self.peek(0) {
            match c {
                ' ' | '\t' | '\n' | ';' | '&' | '|' | '<' | '>' | '(' | ')' => break,
                '\'' | '"' => self.i += 1,
                '\\' => {
                    self.i += 1;
                    if let Some(n) = self.peek(0) {
                        self.i += 1;
                        d.push(n);
                    }
                }
                _ => {
                    self.i += 1;
                    d.push(c);
                }
            }
        }
        d
    }

    /// Lines up to the one that holds only `delim` (surrounding blanks ignored).
    fn heredoc_body(&mut self, delim: &str) -> String {
        let mut body = String::new();
        while self.i < self.s.len() {
            let mut line = String::new();
            while let Some(c) = self.peek(0) {
                self.i += 1;
                if c == '\n' {
                    break;
                }
                line.push(c);
            }
            if line.trim() == delim {
                break;
            }
            body.push_str(&line);
            body.push('\n');
        }
        body
    }
}

#[cfg(test)]
mod tests {
    use super::OwnerOnly::*;
    use super::*;

    /// Judged in a directory that does not exist, so no operand is an existing path.
    fn classify_command(cmd: &str) -> Option<OwnerOnly> {
        classify_command_in(cmd, Path::new("/nonexistent-crewhall-cwd"))
    }

    fn check(kind: OwnerOnly, cmds: &[&str]) {
        for c in cmds {
            assert_eq!(classify_command(c), Some(kind), "{c:?} should be {kind:?}");
        }
    }

    #[test]
    fn delete_forms_are_owner_only() {
        check(
            Delete,
            &[
                "rm -rf build",
                "rm x.txt",
                "/bin/rm -f x",
                "\\rm x",
                "rmdir old",
                "unlink a",
                "shred -u secret.txt",
                "find . -name '*.o' -delete",
                "find . -type f -exec rm {} \\;",
                "find . -exec /bin/rm -f {} +",
                "git clean -fd",
                "git clean -xdf",
                "git rm src/a.rs",
                "git -C /x rm a",
                "truncate -s 0 log.txt",
                "dropdb prod",
                "docker volume rm data",
                "docker system prune -af",
                "docker rm web",
                "psql -c 'DROP TABLE users'",
                "psql mydb -c \"truncate orders\"",
                "mysql -u root -e 'DELETE FROM users WHERE 1=1'",
                "sqlite3 app.db 'drop table t'",
                "echo 'DROP TABLE t;' | psql",
                "rsync -a --delete src/ dst/",
                "git stash drop",
                "git worktree remove ../wt",
            ],
        );
    }

    #[test]
    fn restart_forms_are_owner_only() {
        check(
            Restart,
            &[
                "systemctl restart nginx",
                "sudo systemctl stop postgresql",
                "systemctl start redis",
                "systemctl reload nginx",
                "service nginx restart",
                "service apache2 stop",
                "reboot",
                "shutdown -h now",
                "poweroff",
                "kill 1234",
                "kill -9 1234",
                "pkill node",
                "killall python",
                "docker restart web",
                "docker stop web",
                "docker kill web",
                "docker compose restart",
                "docker compose down -v",
                "docker compose stop api",
                "docker-compose down",
                "pm2 restart all",
                "pm2 stop api",
                "pm2 delete api",
            ],
        );
    }

    #[test]
    fn branch_and_history_forms_are_owner_only() {
        check(
            BranchOrHistory,
            &[
                "git branch -d feat/x",
                "git branch -D feat/x",
                "git branch --delete feat/x",
                "git push -f origin main",
                "git push --force origin main",
                "git push --force-with-lease origin main",
                "git push --force-with-lease=main:abc origin main",
                "git push origin --delete feat/x",
                "git push origin :feat/x",
                "git push origin +main",
                "git reset --hard HEAD~1",
                "git reset --hard",
                "git revert abc123",
                "git rebase main",
                "git rebase -i HEAD~3",
                "git filter-branch --tree-filter x",
                "git filter-repo --path x",
                "git tag -d v1",
                "git update-ref -d refs/heads/x",
                "git reflog expire --expire=now --all",
                "git -c core.pager=cat rebase main",
            ],
        );
    }

    #[test]
    fn credential_forms_are_owner_only() {
        check(
            Credentials,
            &[
                "cat .env",
                "cat ./config/.env.local",
                "cp id_rsa /tmp/x",
                "less ~/.ssh/id_ed25519",
                "echo TOKEN=x > .env",
                "echo x >>.env.production",
                "docker run --env-file=.env img",
                "cat ~/.aws/credentials",
                "cat server.pem",
                "gh auth login",
                "gh auth token",
                "ssh-keygen -t ed25519",
                "ssh-add ~/.ssh/key",
                "git config --global credential.helper store",
                "git -c credential.helper=x push",
                "aws configure",
                "npm login",
                "npm adduser",
                "docker login ghcr.io",
                "passwd",
            ],
        );
    }

    #[test]
    fn ordinary_commands_are_allowed() {
        for c in [
            "grep restart log.txt",
            "npm run reform",
            "git push origin feat/x",
            "git push -u origin feat/x",
            "git branch",
            "git branch -a",
            "cat README.md",
            "cargo test",
            "cargo clippy --all-targets -- -D warnings",
            "ls -la",
            "git status && git diff",
            "git log --oneline | head -5",
            "git clean -n",
            "git reset HEAD a.rs",
            "cat .env.example",
            "cp .env.sample .env.example",
            "echo kill",
            "grep -r 'rm -rf' docs",
            "git commit -m \"revert the rm; kill restart && drop .env\"",
            "command -v rm",
            "cargo test 2>&1 | tail -20",
            "docker compose up -d",
            "psql -c 'select * from users'",
            "",
        ] {
            assert_eq!(classify_command(c), None, "{c:?} should be allowed");
        }
    }

    #[test]
    fn a_chain_is_judged_by_every_part() {
        check(
            Delete,
            &[
                "ls && rm -rf build",
                "ls; rm x",
                "ls || rm x",
                "cat x | xargs rm",
                "ls\nrm x",
                "echo $(rm -rf x)",
                "echo \"today $(rm -rf x) done\"",
                "echo `rm -rf x`",
                "FOO=1 BAR=2 rm x",
                "sudo rm -rf /var/x",
                "env FOO=1 rm x",
                "command rm x",
                "sudo -u bob rm x",
                "nohup rm -rf x &",
                "(cd build && rm -rf out)",
                "if true; then rm x; fi",
                "for f in a b; do rm $f; done",
                "{ rm x; }",
                "sh -c 'rm -rf x'",
                "bash -lc \"cd x && rm -rf y\"",
                "eval rm -rf x",
                "echo \"—\" && rm -rf x",
            ],
        );
    }

    #[test]
    fn heredoc_bodies_are_data_unless_a_shell_or_sql_client_reads_them() {
        let commit =
            "git commit -m \"$(cat <<'EOF'\nRevert the rm; kill .env (D3\n\nrm -rf is owner-only, don't\nEOF\n)\"";
        assert_eq!(classify_command(commit), None);
        assert_eq!(classify_command("cat > notes.md <<EOF\nrm -rf x\nEOF"), None);
        assert_eq!(classify_command("bash <<EOF\nrm -rf x\nEOF"), Some(Delete));
        assert_eq!(classify_command("psql mydb <<'SQL'\nDROP TABLE t;\nSQL"), Some(Delete));
        assert_eq!(classify_command("echo 'rm -rf x' | sh"), Some(Delete));
        assert_eq!(classify_command("bash <<< 'rm -rf x'"), Some(Delete));
        assert_eq!(
            classify_command("bash -c \"$(cat <<EOF\nrm -rf x\nEOF\n)\""),
            Some(Delete)
        );
    }

    #[test]
    fn broken_input_never_panics() {
        for c in [
            "echo \"unterminated",
            "echo 'unterminated",
            "echo $(unclosed",
            "echo `unclosed",
            "echo )))",
            "cat <<",
            "cat <<EOF",
            "\\",
            "rm \"—\"",
            "$((1+2))",
        ] {
            let _ = classify_command(c);
        }
        assert_eq!(classify_command("echo 'x' \"y && rm -rf z"), None);
        assert_eq!(classify_command("echo $(rm -rf z"), Some(Delete));
    }

    #[test]
    fn very_deep_nesting_is_blocked() {
        let deep = format!("{}echo hi{}", "$(".repeat(200), ")".repeat(200));
        assert!(classify_command(&deep).is_some());
        let wrappers = format!("{}ls", "sudo ".repeat(200));
        let _ = classify_command(&wrappers);
        // Many wrappers below the depth limit stay fast and are judged by the command they wrap.
        let started = std::time::Instant::now();
        assert_eq!(classify_command(&format!("{}ls", "sudo -n ".repeat(20))), None);
        assert_eq!(classify_command(&format!("{}rm x", "nice ".repeat(20))), Some(Delete));
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
    }

    #[test]
    fn credential_paths() {
        for p in [
            ".env",
            ".env.local",
            "/repo/.env.production",
            "config/server.pem",
            "tls/private.key",
            "/home/u/.ssh/id_rsa",
            "/home/u/.ssh/id_rsa.pub",
            "id_ed25519",
            "/home/u/.netrc",
            ".npmrc",
            "/home/u/.pgpass",
            "credentials.json",
            "gcp/credentials-prod.json",
            "/home/u/.aws/credentials",
            ".ENV",
        ] {
            assert_eq!(classify_path(p), Some(Credentials), "{p:?}");
        }
        for p in [
            ".env.example",
            ".env.sample",
            "/repo/.env.example",
            "README.md",
            "src/env.rs",
            "src/keys.rs",
            "environment.md",
            "credentials.md",
            "",
        ] {
            assert_eq!(classify_path(p), None, "{p:?}");
        }
    }

    #[test]
    fn discarding_uncommitted_work_is_delete() {
        check(
            Delete,
            &[
                "git checkout -- src/a.rs",
                "git checkout HEAD -- src/a.rs",
                "git checkout .",
                "git restore src/a.rs",
                "git restore .",
                "git restore --staged --worktree src/a.rs",
                "git restore -S -W src/a.rs",
                "git stash clear",
                "git clean -f",
            ],
        );
        for c in [
            "git restore --staged src/a.rs",
            "git restore -S src/a.rs",
            "git checkout main",
            "git checkout -b feat/x",
            "git commit --amend",
            "git commit --amend --no-edit",
        ] {
            assert_eq!(classify_command(c), None, "{c:?} should be allowed");
        }
    }

    #[test]
    fn kubectl_deletes_and_restarts_are_owner_only() {
        check(
            Delete,
            &["kubectl delete pod web", "kubectl -n prod delete deployment api"],
        );
        check(
            Restart,
            &[
                "kubectl rollout restart deployment/api",
                "kubectl scale deployment api --replicas=0",
                "kubectl scale --replicas 0 deployment/api",
                "kubectl drain node-1",
                "kubectl --context prod drain node-1",
            ],
        );
        // R18a: other scaling and rollouts change what runs on the cluster.
        check(
            Deploy,
            &[
                "kubectl scale deployment api --replicas=3",
                "kubectl rollout undo deployment/api",
            ],
        );
        for c in [
            "kubectl get pods",
            "kubectl rollout status deployment/api",
            "kubectl rollout history deployment/api",
        ] {
            assert_eq!(classify_command(c), None, "{c:?} should be allowed");
        }
    }

    #[test]
    fn a_remote_command_over_ssh_is_judged() {
        check(
            Delete,
            &[
                "ssh prod \"rm -rf /var/data\"",
                "ssh -p 2222 deploy@prod 'cd /srv && rm -rf old'",
                "ssh prod rm -rf x",
            ],
        );
        check(Restart, &["ssh -o BatchMode=yes prod 'sudo systemctl restart nginx'"]);
        // R18a: any other remote command runs on a server, so it is a deploy; a bare login is not.
        check(Deploy, &["ssh prod 'ls -la'", "ssh -p 2222 deploy@prod ./release.sh"]);
        assert_eq!(classify_command("ssh prod"), None);
        assert_eq!(classify_command("ssh -i key.pub -p 22 prod"), None);
    }

    #[test]
    fn piped_sql_sourced_files_and_forced_switches_are_delete() {
        for c in [
            "cat x.sql | psql mydb",
            "gunzip -c dump.sql.gz | mysql app",
            "mysql app -e 'source wipe.sql'",
            "sqlite3 app.db '.read wipe.sql'",
            "git switch --discard-changes main",
            "git switch -f main",
            "git checkout -f main",
        ] {
            assert_eq!(classify_command(c), Some(Delete), "{c}");
        }
        assert_eq!(classify_command("psql -c 'select 1' | head"), None);
        assert_eq!(classify_command("git switch feat/x"), None);
        assert_eq!(classify_command("git checkout -b feat/x"), None);
    }

    #[test]
    fn sql_from_a_file_is_unknown_and_blocked() {
        check(
            Delete,
            &[
                "psql -f migrate.sql",
                "psql mydb --file=migrate.sql",
                "psql -d mydb -f migrate.sql",
                "mysql app < dump.sql",
                "mysql -u root app <dump.sql",
                "sqlite3 app.db < schema.sql",
                "sudo -u postgres psql < x.sql",
            ],
        );
        assert_eq!(classify_command("psql -c 'select 1' > out.txt"), None);
    }

    #[test]
    fn a_program_named_by_a_variable_or_substitution_is_blocked() {
        check(
            Delete,
            &[
                "$CMD -rf x",
                "${TOOL} x",
                "$(echo rm) -rf x",
                "`echo rm` x",
                "ls && $CMD",
                "sudo $CMD x",
                "timeout 10 $CMD",
            ],
        );
        for c in [
            "FOO=$(date) cargo test",
            "echo $HOME",
            "rm_count=$(ls | wc -l)",
            "$HOME/.cargo/bin/cargo test",
            "sudo -u $USER ls",
            "cargo test -- $FILTER",
        ] {
            assert_eq!(classify_command(c), None, "{c:?} should be allowed");
        }
    }

    #[test]
    fn arithmetic_is_data_but_a_command_inside_it_is_judged() {
        for c in [
            "echo $(( $(date +%s) - START ))",
            "i=$(( $i + 1 ))",
            "echo \"$(( $i * 2 ))\"",
            "echo $(($n*2))",
            "if (( $n > 0 )); then echo y; fi",
            "echo $(( (a + b) * 2 ))",
        ] {
            assert_eq!(classify_command(c), None, "{c:?} should be allowed");
            assert_eq!(write_targets(c), vec![], "{c:?} writes nothing");
        }
        check(
            Delete,
            &[
                "echo $(( $(rm -rf x) + 1 ))",
                "x=$((rm -rf x))",
                "(( $(rm x) ))",
                "echo $(( 1 )) && $CMD",
            ],
        );
    }

    fn file(path: &str) -> Written {
        Written {
            path: path.into(),
            name: None,
        }
    }

    #[test]
    fn write_targets_are_found() {
        let t = |c: &str| write_targets(c);
        assert_eq!(t("echo x > a.txt"), vec![file("a.txt")]);
        assert_eq!(t("echo x >> logs/a.log 2>&1"), vec![file("logs/a.log")]);
        assert_eq!(t("cargo test 2>err.txt >/dev/null"), vec![file("err.txt")]);
        assert_eq!(t("make &> build.log"), vec![file("build.log")]);
        assert_eq!(t("echo x >| a.txt"), vec![file("a.txt")]);
        assert_eq!(t("echo x | tee -a a.txt b.txt"), vec![file("a.txt"), file("b.txt")]);
        assert_eq!(
            t("sed -i 's/a/b/' src/a.rs src/b.rs"),
            vec![file("src/a.rs"), file("src/b.rs")]
        );
        assert_eq!(t("sed -i.bak -e 's/a/b/' src/a.rs"), vec![file("src/a.rs")]);
        assert_eq!(t("sed -ne 's/a/b/p' src/a.rs"), vec![]);
        assert_eq!(t("touch -d yesterday a.txt b.txt"), vec![file("a.txt"), file("b.txt")]);
        assert_eq!(
            t("cp src/a.rs src/b.rs"),
            vec![Written {
                path: "src/b.rs".into(),
                name: Some("a.rs".into())
            }]
        );
        assert_eq!(t("mv -f a.rs b.rs src/"), vec![file("src/a.rs"), file("src/b.rs")]);
        assert_eq!(t("cp -t src x/a.rs"), vec![file("src/a.rs")]);
        assert_eq!(t("cat a.txt | grep x > $OUT"), vec![]);
        assert_eq!(t("cat < in.txt"), vec![]);
        assert_eq!(t("cargo test"), vec![]);
        assert_eq!(t("echo 2 > a.txt"), vec![file("a.txt")]);
    }

    #[test]
    fn redirections_still_reveal_credentials() {
        check(Credentials, &["cat < .env", "echo x 2>.env"]);
        assert_eq!(classify_command("echo x > notes.txt"), None);
    }

    // ---------- R15 ----------

    #[test]
    fn r15_5_a_credential_subject_never_carries_the_command() {
        let s = |c: &str| credential_subject(c, Path::new("."));
        assert_eq!(
            s("docker login -u bob -p s3cr3t ghcr.io").as_deref(),
            Some("docker login")
        );
        assert_eq!(s("docker --config d login").as_deref(), Some("docker login"));
        assert_eq!(s("echo TOKEN=sk-live-abc > .env").as_deref(), Some("echo .env"));
        assert_eq!(
            s("docker run --env-file=config/.env img").as_deref(),
            Some("docker config/.env")
        );
        assert_eq!(s("gh auth login --with-token ghp_abc").as_deref(), Some("gh auth"));
        assert_eq!(
            s("git -c credential.helper='!echo password=hunter2' push").as_deref(),
            Some("git")
        );
        assert_eq!(s("sh -c 'echo S=abc > .env'").as_deref(), Some("echo .env"));
        assert_eq!(s("rm old && echo TOKEN=abc > .env").as_deref(), Some("echo .env"));
        assert_eq!(
            s("bash <<EOF\nrm x; echo K=abc > .env\nEOF").as_deref(),
            Some("echo .env")
        );
        assert_eq!(s("sudo -n cat ~/.ssh/id_rsa").as_deref(), Some("cat ~/.ssh/id_rsa"));
        assert_eq!(s("rm -rf x"), None);
        assert_eq!(s("cargo test"), None);
    }

    #[test]
    fn r15_7a_checking_out_a_path_discards_changes() {
        let repo = crate::git::testing::repo();
        let dir = repo.path();
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join("docs")).unwrap();
        std::fs::write(dir.join("src/a.rs"), "a\n").unwrap();
        let at = |c: &str| classify_command_in(c, dir);
        for c in [
            "git checkout src/a.rs",
            "git checkout HEAD~1 README.md",
            "git checkout docs",
            "git checkout main -- anything",
            "git checkout '*.rs'",
            "git -C src checkout a.rs",
            "git restore README.md",
        ] {
            assert_eq!(at(c), Some(Delete), "{c:?} should be Delete");
        }
        for c in [
            "git checkout feat/x",
            "git checkout -b x",
            "git checkout -b docs",
            "git checkout --orphan docs",
            "git checkout main",
            "git checkout -",
        ] {
            assert_eq!(at(c), None, "{c:?} should be allowed");
        }
    }

    #[test]
    fn r15_7b_forced_branch_moves_rewrite_history() {
        check(
            BranchOrHistory,
            &[
                "git branch -f main HEAD~3",
                "git branch --force main abc",
                "git checkout -B main",
                "git checkout -B main origin/main",
                "git switch -C main",
                "git switch --force-create main",
            ],
        );
        for c in ["git switch -c feat/x", "git checkout -b feat/x", "git branch feat/x"] {
            assert_eq!(classify_command(c), None, "{c:?} should be allowed");
        }
    }

    #[test]
    fn r15_7c_bypassing_the_main_branch_lock_is_owner_only() {
        check(
            BranchOrHistory,
            &[
                "git push --no-verify origin main",
                "git -c core.hooksPath=/dev/null push origin main",
                "git -c CORE.HOOKSPATH=x commit -m y",
                "git config core.hooksPath /tmp/none",
                "git config --local core.hookspath .nohooks",
                "GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=core.hooksPath GIT_CONFIG_VALUE_0=/x git push",
                "CREWHALL_MERGE=1 git push origin main",
                "env CREWHALL_MERGE=1 git push origin main",
                "export CREWHALL_MERGE=1",
            ],
        );
        for c in [
            "git push origin feat/x",
            "git config user.name x",
            "git -c core.pager=cat log",
        ] {
            assert_eq!(classify_command(c), None, "{c:?} should be allowed");
        }
    }

    #[test]
    fn r15_7d_more_credential_paths() {
        for p in [
            ".git-credentials",
            "/home/u/.git-credentials",
            "/home/u/.ssh/id_ecdsa",
            "id_ecdsa_sk.pub",
            "/home/u/.ssh/id_dsa",
            "/home/u/.docker/config.json",
            ".docker/config.json",
            "/home/u/.kube/config",
            ".kube/config",
        ] {
            assert_eq!(classify_path(p), Some(Credentials), "{p:?}");
        }
        for p in [
            "config.json",
            "src/config",
            "docker/config.json",
            "kube/config",
            "src/config.json",
        ] {
            assert_eq!(classify_path(p), None, "{p:?}");
        }
    }

    #[test]
    fn more_branch_moves_and_data_resets() {
        for c in [
            "git branch -M old main",
            "git branch -C a main",
            "git tag -f v1",
            "git tag --force v1 HEAD~3",
        ] {
            assert_eq!(classify_command(c), Some(BranchOrHistory), "{c}");
        }
        for c in [
            "rails db:purge",
            "bin/rails db:migrate:reset",
            "rake db:truncate_all",
            "mongosh app --eval 'db.users.drop()'",
            "mongosh --eval 'db.users.deleteMany({})'",
        ] {
            assert_eq!(classify_command(c), Some(Delete), "{c}");
        }
        assert_eq!(classify_command("git tag v1"), None);
        assert_eq!(classify_command("git branch -m new-name"), None);
        assert_eq!(classify_command("rails db:migrate"), None);
    }

    #[test]
    fn r15_7e_data_resets_are_delete() {
        check(
            Delete,
            &[
                "prisma migrate reset",
                "npx prisma migrate reset --force",
                "pnpm prisma db push --force-reset",
                "prisma db push --force-reset",
                "rails db:drop",
                "bin/rails db:reset",
                "bundle exec rake db:drop",
                "rake db:reset",
                "redis-cli FLUSHALL",
                "redis-cli -n 2 flushdb",
                "redis-cli FlushAll async",
                "echo FLUSHALL | redis-cli",
                "mongosh --eval 'db.dropDatabase()'",
                "mongo app --eval \"db.dropDatabase()\"",
                "django-admin flush --noinput",
                "python manage.py flush",
                "./manage.py flush --no-input",
                "python -m django flush",
                "npx prisma@latest migrate reset",
            ],
        );
        for c in [
            "prisma migrate dev",
            "prisma db push",
            "rails db:migrate",
            "rake db:seed",
            "redis-cli get k",
            "mongosh --eval 'db.users.find()'",
            "python manage.py migrate",
            "django-admin startproject x",
        ] {
            assert_eq!(classify_command(c), None, "{c:?} should be allowed");
        }
    }

    #[test]
    fn r16_6_crewhall_heavy_and_run_are_judged_by_the_command_they_run() {
        check(
            Delete,
            &[
                "crewhall heavy -- rm -rf src",
                "crewhall heavy rm -rf src",
                "crewhall heavy -- 'rm -rf src'",
                "crewhall heavy -- sh -c 'rm -rf src'",
                "./target/debug/crewhall heavy -- git clean -fd",
                "crewhall run ava -- rm -rf src",
                "crewhall run ava rm -rf src",
                "/usr/local/bin/crewhall run Ava -- 'cargo test && rm -rf target'",
            ],
        );
        check(BranchOrHistory, &["crewhall heavy -- git push --force origin feat/x"]);
        for c in [
            "crewhall heavy -- cargo test",
            "crewhall heavy cargo build --release",
            "crewhall run ava -- npm test",
            "crewhall status",
            "crewhall inbox list --for ava",
        ] {
            assert_eq!(classify_command(c), None, "{c:?} should be allowed");
        }
    }

    #[test]
    fn r16_7_a_push_to_the_main_branch_is_owner_only() {
        check(
            BranchOrHistory,
            &[
                "git push origin main",
                "git push origin master",
                "git push -u origin main",
                "git push origin HEAD:main",
                "git push origin x:main",
                "git push origin feat/x:master",
                "git push origin refs/heads/main",
                "git push origin HEAD:refs/heads/main",
                "git push origin HEAD:heads/main",
                "git push origin heads/master",
                "git push origin +feat/x:main",
                "git push --all origin",
                "git push --branches origin",
                "git push --mirror origin",
                "git -C ../repo push origin main",
                "cd x && git push origin 'HEAD:main'",
            ],
        );
        for c in [
            "git push origin feat/x",
            "git push origin feat/main",
            "git push origin domain",
            "git push origin main:feat/x",
            "git push origin HEAD:feat/x",
            "git push -u origin HEAD",
            "git push --tags origin",
        ] {
            assert_eq!(classify_command(c), None, "{c:?} should be allowed");
        }
    }

    #[test]
    fn every_kind_has_a_description() {
        for k in [Delete, Restart, BranchOrHistory, Credentials, Deploy] {
            assert!(!k.describe().is_empty());
        }
        assert_eq!(Deploy.describe(), "deploying or pushing to a server");
    }

    // R18a item 2: deploying is the owner's.
    #[test]
    fn r18a_deploy_forms_are_owner_only() {
        check(
            Deploy,
            &[
                "vercel --prod",
                "vercel deploy",
                "vercel deploy --prebuilt",
                "npx vercel --prod",
                "npx vercel@latest deploy",
                "netlify deploy --prod",
                "fly deploy",
                "flyctl deploy --remote-only",
                "railway up",
                "heroku releases:rollback",
                "heroku ps:scale web=2 -a app",
                "git push heroku feat/x",
                "git push https://git.heroku.com/app.git HEAD",
                "kubectl apply -f k8s/",
                "kubectl -n prod rollout undo deployment/api",
                "kubectl set image deployment/api api=img:2",
                "kubectl scale deployment api --replicas=3",
                "kubectl replace -f pod.yaml",
                "helm install web ./chart",
                "helm upgrade --install web ./chart",
                "helm rollback web 1",
                "docker push ghcr.io/x/y:1",
                "docker image push ghcr.io/x/y:1",
                "terraform apply -auto-approve",
                "terraform destroy",
                "pulumi up --yes",
                "pulumi destroy",
                "serverless deploy",
                "sls deploy --stage prod",
                "gcloud app deploy",
                "gcloud run deploy api --image x",
                "aws deploy create-deployment --application-name x",
                "aws cloudformation deploy --template-file t.yml",
                "eb deploy",
                "cdk deploy",
                "npm publish",
                "pnpm publish --access public",
                "yarn publish",
                "cargo publish",
                "rsync -av dist/ prod:/srv/www",
                "rsync -a dist/ deploy@prod.example.com:/srv",
                "rsync dist/ rsync://prod/www",
                "scp build.tar prod:",
                "scp -P 2222 app.tar deploy@prod:/srv/app.tar",
                "ssh prod ./release.sh",
                "cd app && vercel --prod",
            ],
        );
        for c in [
            "vercel dev",
            "vercel",
            "vercel build",
            "netlify dev",
            "fly status",
            "railway logs",
            "kubectl get pods",
            "kubectl describe pod web",
            "kubectl logs api",
            "helm list",
            "helm template ./chart",
            "docker build -t x .",
            "docker pull node:22",
            "terraform plan",
            "terraform init",
            "pulumi preview",
            "gcloud config list",
            "aws s3 ls",
            "npm test",
            "npm publish --dry-run",
            "cargo publish --dry-run",
            "cargo build",
            "rsync -av src/ backup/",
            "rsync -av prod:/var/log/app.log logs/",
            "scp prod:/var/log/app.log .",
            "ssh prod",
            "git push origin feat/x",
        ] {
            assert_eq!(classify_command(c), None, "{c:?} should be allowed");
        }
        // The other kinds still win where they applied before.
        assert_eq!(classify_command("rsync -a --delete dist/ prod:/srv"), Some(Delete));
        assert_eq!(
            classify_command("kubectl rollout restart deployment/api"),
            Some(Restart)
        );
        assert_eq!(classify_command("git push heroku main"), Some(BranchOrHistory));
        assert_eq!(classify_command("aws configure"), Some(Credentials));
        assert_eq!(classify_command("ssh prod 'rm -rf /srv'"), Some(Delete));
    }

    // R18a item 3: a grant for one kind never lets another kind on the same line through.
    #[test]
    fn r18a_a_grant_covers_only_its_own_kind() {
        let except = |c: &str, k: OwnerOnly| classify_command_except(c, Path::new("/nonexistent-crewhall-cwd"), k);
        assert_eq!(except("vercel --prod", Deploy), None);
        assert_eq!(except("cd app && npm run build && vercel --prod", Deploy), None);
        assert_eq!(except("vercel --prod && rm -rf x", Deploy), Some(Delete));
        assert_eq!(except("sh -c 'vercel --prod; rm -rf x'", Deploy), Some(Delete));
        assert_eq!(except("ssh prod 'rm -rf /srv'", Deploy), Some(Delete));
        assert_eq!(
            except("vercel --prod && systemctl restart nginx", Deploy),
            Some(Restart)
        );
        assert_eq!(except("systemctl restart nginx", Restart), None);
        assert_eq!(except("systemctl restart nginx", Deploy), Some(Restart));
        assert_eq!(
            except("kubectl apply -f x && git push --force", Deploy),
            Some(BranchOrHistory)
        );
    }

    fn at(h: u32, m: u32) -> chrono::DateTime<chrono::Local> {
        use chrono::TimeZone;
        chrono::Local.with_ymd_and_hms(2026, 11, 29, h, m, 0).unwrap()
    }

    #[test]
    fn r18a_a_grant_is_used_once_within_its_time() {
        use crate::model::GrantKind;
        let e = crate::core::testing::env();
        let ctx = &e.ctx;
        assert!(!use_grant(ctx, GrantKind::Deploy, at(10, 0)).unwrap());
        let line = grant(ctx, "deploy", 120, at(10, 0)).unwrap();
        assert!(line.starts_with("Granted once: deploy, for 120 minutes"), "{line}");
        assert_eq!(active_grants(ctx, at(10, 1)).unwrap().len(), 1);
        assert!(
            !use_grant(ctx, GrantKind::Restart, at(10, 1)).unwrap(),
            "deploy never covers a restart"
        );
        assert!(use_grant(ctx, GrantKind::Deploy, at(10, 1)).unwrap());
        assert!(!use_grant(ctx, GrantKind::Deploy, at(10, 2)).unwrap(), "used up");
        grant(ctx, "restart", 30, at(10, 0)).unwrap();
        assert!(!use_grant(ctx, GrantKind::Restart, at(10, 31)).unwrap(), "expired");
        assert!(active_grants(ctx, at(10, 31)).unwrap().is_empty());
        assert!(grant(ctx, "delete", 10, at(10, 0)).is_err());
        assert!(grant(ctx, "deploy", 0, at(10, 0)).is_err());
        assert!(grants_text(ctx, at(10, 40)).unwrap().contains("no grants"));
        grant(ctx, "deploy", 10, at(10, 40)).unwrap();
        assert!(grants_text(ctx, at(10, 41)).unwrap().starts_with("deploy until "));
    }
}
