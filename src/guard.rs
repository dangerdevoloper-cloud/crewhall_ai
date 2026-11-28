//! The owner-only list (D3): commands no conductor or worker may run. Owner: Ava.

use anyhow::Result;
use regex::Regex;
use std::sync::LazyLock;

use crate::cli::GuardCmd;

/// The four kinds of action only the owner may take (D3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnerOnly {
    Delete,
    Restart,
    BranchOrHistory,
    Credentials,
}

impl OwnerOnly {
    pub fn describe(&self) -> &'static str {
        match self {
            OwnerOnly::Delete => "deleting files or data",
            OwnerOnly::Restart => "restarting or stopping servers or services",
            OwnerOnly::BranchOrHistory => "deleting branches or rewriting history",
            OwnerOnly::Credentials => "touching logins or credentials",
        }
    }
}

/// `crewhall guard check "<cmd>"`.
pub fn run(cmd: &GuardCmd) -> Result<()> {
    let GuardCmd::Check { command } = cmd;
    match classify_command(command) {
        Some(k) => println!("owner-only: {}", k.describe()),
        None => println!("allowed"),
    }
    Ok(())
}

/// Judge a shell command line. Every simple command in it is judged by its program and arguments, including
/// the ones inside `$(…)`, backticks, `sh -c`, `eval`, `find -exec` and wrappers like `sudo` or `xargs`.
pub fn classify_command(cmd: &str) -> Option<OwnerOnly> {
    classify_at(cmd, 0)
}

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
        || matches!(name, ".netrc" | ".npmrc" | ".pgpass")
        || (name.starts_with("credentials") && name.ends_with(".json"))
        || p == ".aws/credentials"
        || p.ends_with("/.aws/credentials");
    hit.then_some(OwnerOnly::Credentials)
}

/// Deeper nesting than this is not judged; it is blocked.
const MAX_DEPTH: usize = 24;
/// Stands in for the output of a command substitution inside a word.
const MARK: char = '\u{1}';

const WRAPPERS: &[&str] = &[
    "sudo", "doas", "env", "command", "builtin", "exec", "nohup", "time", "nice", "ionice", "timeout", "xargs",
    "stdbuf", "watch", "setsid", "strace",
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

static DESTRUCTIVE_SQL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(drop|truncate|delete\s+from)\b").expect("valid regex"));

fn classify_at(cmd: &str, depth: usize) -> Option<OwnerOnly> {
    if depth > MAX_DEPTH {
        return Some(OwnerOnly::Delete);
    }
    let Some(cmds) = lex(cmd, depth) else {
        return Some(OwnerOnly::Delete);
    };
    for c in &cmds {
        if let Some(k) = classify_words(&c.words, depth) {
            return Some(k);
        }
    }
    // A SQL client anywhere on the line: its SQL may come from an argument, a pipe or a heredoc.
    if cmds
        .iter()
        .any(|c| c.words.iter().any(|w| SQL_CLIENTS.contains(&program(w).as_str())))
        && DESTRUCTIVE_SQL.is_match(cmd)
    {
        return Some(OwnerOnly::Delete);
    }
    // A shell reading its script from stdin or a substitution: heredoc bodies and other arguments are code.
    if cmds.iter().any(|c| feeds_shell(&c.words)) {
        for c in &cmds {
            for text in c.heredocs.iter().chain(c.words.iter()) {
                if let Some(k) = classify_at(text, depth + 1) {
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

fn classify_words(words: &[String], depth: usize) -> Option<OwnerOnly> {
    use OwnerOnly::*;
    if depth > MAX_DEPTH {
        return Some(Delete);
    }
    if words.iter().any(|w| names_credential(w)) {
        return Some(Credentials);
    }
    let start = words
        .iter()
        .position(|w| !is_assignment(w) && !KEYWORDS.contains(&w.as_str()))?;
    let prog = program(&words[start]);
    let args = &words[start + 1..];
    let has = |names: &[&str]| args.iter().any(|a| names.contains(&a.as_str()));
    let sub = word_at(args, sub_index(args, &[]));
    match prog.as_str() {
        "command" if matches!(word_at(args, 0), "-v" | "-V") => None,
        p if WRAPPERS.contains(&p) => wrapped(args, depth),
        p if SHELLS.contains(&p) || p == "su" => dash_c_script(args).and_then(|s| classify_at(s, depth + 1)),
        "eval" => classify_at(&args.join(" "), depth + 1),
        "rm" | "rmdir" | "unlink" | "shred" | "truncate" | "dropdb" => Some(Delete),
        "find" => classify_find(args, depth),
        "rsync"
            if args
                .iter()
                .any(|a| a.starts_with("--delete") || a == "--remove-source-files") =>
        {
            Some(Delete)
        }
        "git" => classify_git(args),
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
        _ => None,
    }
}

/// The command a wrapper runs. Its options may take values (`sudo -u bob rm`), so every later position is tried
/// as the start of the command; a nested wrapper already tries every position after it.
fn wrapped(args: &[String], depth: usize) -> Option<OwnerOnly> {
    for k in 0..args.len() {
        if let Some(kind) = classify_words(&args[k..], depth + 1) {
            return Some(kind);
        }
        if WRAPPERS.contains(&program(&args[k]).as_str()) {
            return None;
        }
    }
    None
}

fn classify_find(args: &[String], depth: usize) -> Option<OwnerOnly> {
    if args.iter().any(|a| a == "-delete") {
        return Some(OwnerOnly::Delete);
    }
    let mut i = 0;
    while i < args.len() {
        if matches!(args[i].as_str(), "-exec" | "-execdir" | "-ok" | "-okdir") {
            let rest = &args[i + 1..];
            let end = rest.iter().position(|a| a == ";" || a == "+").unwrap_or(rest.len());
            if let Some(k) = classify_words(&rest[..end], depth + 1) {
                return Some(k);
            }
            i += end;
        }
        i += 1;
    }
    None
}

fn classify_git(args: &[String]) -> Option<OwnerOnly> {
    use OwnerOnly::*;
    let j = sub_index(args, &["-C", "-c", "--git-dir", "--work-tree", "--namespace"]);
    if args[..j.min(args.len())]
        .iter()
        .any(|a| a.to_lowercase().contains("credential"))
    {
        return Some(Credentials);
    }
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
        "stash" if matches!(first, "drop" | "clear") => Some(Delete),
        "worktree" if first == "remove" => Some(Delete),
        "branch" | "tag" if has(&["--delete"]) || rest.iter().any(|a| short_has(a, &['d', 'D'])) => {
            Some(BranchOrHistory)
        }
        "push" if rest.iter().any(force_or_delete) => Some(BranchOrHistory),
        "reset" if has(&["--hard", "--merge"]) => Some(BranchOrHistory),
        "revert" | "rebase" | "filter-branch" | "filter-repo" | "update-ref" => Some(BranchOrHistory),
        "reflog" if matches!(first, "expire" | "delete") => Some(BranchOrHistory),
        "config" if rest.iter().any(|a| a.to_lowercase().contains("credential")) => Some(Credentials),
        s if s.starts_with("credential") => Some(Credentials),
        _ => None,
    }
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
        "compose" => classify_compose(rest),
        "volume" | "container" | "image" | "network" | "system" | "builder" => {
            match word_at(rest, sub_index(rest, &[])) {
                "rm" | "remove" | "prune" => Some(Delete),
                "restart" | "stop" | "kill" if sub == "container" => Some(Restart),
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

// ---------- the shell lexer ----------

/// One simple command: its words with quotes removed, and the heredoc bodies fed to it.
#[derive(Debug, Default)]
struct Simple {
    words: Vec<String>,
    heredocs: Vec<String>,
}

/// Split a command line into simple commands. `None` when it nests deeper than `MAX_DEPTH`.
fn lex(cmd: &str, depth: usize) -> Option<Vec<Simple>> {
    let mut lx = Lexer {
        s: cmd.chars().collect(),
        i: 0,
        out: vec![],
        too_deep: false,
        herestring: false,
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
}

impl Lexer {
    fn peek(&self, k: usize) -> Option<char> {
        self.s.get(self.i + k).copied()
    }

    fn new_cmd(&mut self) -> usize {
        self.out.push(Simple::default());
        self.out.len() - 1
    }

    fn end_word(&mut self, cur: usize, word: &mut Option<String>) {
        if let Some(w) = word.take() {
            if std::mem::take(&mut self.herestring) {
                self.out[cur].heredocs.push(w);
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
                }
                ';' | '&' | '|' => {
                    self.i += 1;
                    self.end_word(cur, &mut word);
                    cur = self.new_cmd();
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
                '$' if self.peek(1) == Some('(') => {
                    self.i += 2;
                    self.list(true, depth + 1);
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
                    if self.peek(0) == Some('&') {
                        self.i += 1;
                    }
                    self.end_word(cur, &mut word);
                }
                _ => {
                    self.i += 1;
                    word.get_or_insert_with(String::new).push(c);
                }
            }
        }
        self.end_word(cur, &mut word);
        self.herestring = outer_herestring;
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
                '$' if self.peek(1) == Some('(') => {
                    self.i += 2;
                    self.list(true, depth + 1);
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
    fn every_kind_has_a_description() {
        for k in [Delete, Restart, BranchOrHistory, Credentials] {
            assert!(!k.describe().is_empty());
        }
    }
}
