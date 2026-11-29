//! The conductor's conversation for the console (D26): reads a Claude Code session transcript (JSONL) from a byte
//! offset, so each poll reads only the new bytes. Owner: Xena.
//!
//! The owner's words, the conductor's words and one line per tool use are kept; tool results, thinking, subagent
//! (sidechain) lines and the harness's own notes are not. Secrets are masked before anything is cut short.

use anyhow::{Context, Result};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::Path;
use std::sync::LazyLock;

/// The most entries one read holds and returns: the newest ones.
pub const MAX_ENTRIES: usize = 200;
/// How much of a tool's main input its line shows.
const TOOL_INPUT_CHARS: usize = 80;
/// The input field that says what a tool use does, in the order they are looked for.
const MAIN_INPUTS: [&str; 9] = [
    "command",
    "file_path",
    "path",
    "pattern",
    "url",
    "query",
    "description",
    "prompt",
    "skill",
];
pub const MASK: &str = "•••";

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Who {
    Owner,
    Conductor,
    Tool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Entry {
    /// The transcript line's timestamp, as written.
    pub at: String,
    pub who: Who,
    pub text: String,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct Feed {
    pub entries: Vec<Entry>,
    /// The offset to pass next time: just past the last complete line read.
    pub next: u64,
    /// True when the offset asked for was past the end (the file was replaced), so the read started again at 0.
    pub reset: bool,
}

/// The entries in the complete lines from byte `after` on, at most [`MAX_ENTRIES`] (the newest). A last line
/// without its newline is still being written: it is left for the next read. A missing file has no entries yet.
pub fn read_after(path: &Path, after: u64) -> Result<Feed> {
    let file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Feed {
                entries: vec![],
                next: 0,
                reset: after > 0,
            });
        }
        Err(e) => return Err(e).with_context(|| format!("opening {}", path.display())),
    };
    let len = file.metadata()?.len();
    let reset = after > len;
    let start = if reset { 0 } else { after };
    let mut reader = BufReader::new(file);
    reader.seek(SeekFrom::Start(start))?;
    let mut entries = VecDeque::new();
    let mut next = start;
    let mut line = Vec::new();
    loop {
        line.clear();
        let n = reader
            .read_until(b'\n', &mut line)
            .with_context(|| format!("reading {}", path.display()))?;
        if n == 0 || line.last() != Some(&b'\n') {
            break;
        }
        next += n as u64;
        for e in entries_of(&line) {
            if entries.len() == MAX_ENTRIES {
                entries.pop_front();
            }
            entries.push_back(e);
        }
    }
    Ok(Feed {
        entries: entries.into(),
        next,
        reset,
    })
}

/// The fields every line is first read for; the message is read only for the user and assistant lines.
#[derive(Deserialize)]
struct Head {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    timestamp: String,
    #[serde(rename = "isSidechain", default)]
    sidechain: bool,
    #[serde(rename = "isMeta", default)]
    meta: bool,
    /// The summary Claude Code writes after compacting: the harness's words, not the owner's.
    #[serde(rename = "isCompactSummary", default)]
    compact_summary: bool,
}

#[derive(Deserialize)]
struct Line {
    message: Message,
}

#[derive(Deserialize)]
struct Message {
    content: Content,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Content {
    Text(String),
    Blocks(Vec<Block>),
}

#[derive(Deserialize)]
struct Block {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    text: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    input: Value,
}

fn entries_of(raw: &[u8]) -> Vec<Entry> {
    let Ok(head) = serde_json::from_slice::<Head>(raw) else {
        return vec![];
    };
    let who = match head.kind.as_str() {
        "user" => Who::Owner,
        "assistant" => Who::Conductor,
        _ => return vec![],
    };
    if head.sidechain || head.meta || head.compact_summary {
        return vec![];
    }
    let Ok(line) = serde_json::from_slice::<Line>(raw) else {
        return vec![];
    };
    let at = head.timestamp;
    let entry = |who, text: String| Entry {
        at: at.clone(),
        who,
        text,
    };
    let blocks = match line.message.content {
        Content::Text(t) => vec![Block {
            kind: "text".into(),
            text: t,
            name: String::new(),
            input: Value::Null,
        }],
        Content::Blocks(b) => b,
    };
    blocks
        .into_iter()
        .filter_map(|b| match (who, b.kind.as_str()) {
            (Who::Owner, "text") => owner_text(&b.text).map(|t| entry(Who::Owner, mask(&t))),
            (Who::Conductor, "text") => {
                let t = b.text.trim();
                (!t.is_empty()).then(|| entry(Who::Conductor, mask(t)))
            }
            (Who::Conductor, "tool_use") => Some(entry(Who::Tool, tool_line(&b.name, &b.input))),
            _ => None,
        })
        .collect()
}

static COMMAND: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)<command-name>(.*?)</command-name>").expect("a valid regex"));
static ARGS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)<command-args>(.*?)</command-args>").expect("a valid regex"));

/// What the owner typed. A slash command is shown as typed; the harness's other notes (task notifications,
/// command output, reminders) start with a tag and are not the owner's words.
fn owner_text(text: &str) -> Option<String> {
    let t = text.trim();
    if let Some(c) = COMMAND.captures(t) {
        let args = ARGS.captures(t).map(|a| a[1].trim().to_string()).unwrap_or_default();
        return Some(format!("{} {args}", c[1].trim()).trim_end().to_string());
    }
    (!t.is_empty() && !t.starts_with('<')).then(|| t.to_string())
}

/// `tool: <name> <first 80 characters of its main input>`, on one line, masked before it is cut.
fn tool_line(name: &str, input: &Value) -> String {
    let main = MAIN_INPUTS
        .iter()
        .find_map(|k| input.get(k).and_then(Value::as_str))
        .or_else(|| input.as_object()?.values().find_map(Value::as_str))
        .unwrap_or("");
    let flat = main.split_whitespace().collect::<Vec<_>>().join(" ");
    let short: String = mask(&flat).chars().take(TOOL_INPUT_CHARS).collect();
    format!("tool: {name} {short}").trim_end().to_string()
}

/// The secret forms the console never shows, each with what replaces it. A bearer token goes before the
/// `key: value` form, so `token: Bearer <value>` loses both.
static SECRETS: LazyLock<Vec<(Regex, String)>> = LazyLock::new(|| {
    [
        (r"(?i)\b(Bearer\s+)[A-Za-z0-9+/=._~-]{16,}", format!("${{1}}{MASK}")),
        (r"\bsk-[A-Za-z0-9_-]{16,}", MASK.to_string()),
        (r"\bgh[po]_[A-Za-z0-9]{16,}", MASK.to_string()),
        (r"\bxox[bp]-[A-Za-z0-9-]{8,}", MASK.to_string()),
        (r"\bAKIA[0-9A-Z]{16}\b", MASK.to_string()),
        (
            r#"(?i)(password|token|secret|api_key)(["']?\s*[=:]\s*)("[^"\n]*"|'[^'\n]*'|[^\s"',;]+)"#,
            format!("${{1}}${{2}}{MASK}"),
        ),
    ]
    .into_iter()
    .map(|(re, to)| (Regex::new(re).expect("a valid regex"), to))
    .collect()
});

pub fn mask(text: &str) -> String {
    SECRETS.iter().fold(text.to_string(), |t, (re, to)| {
        re.replace_all(&t, to.as_str()).into_owned()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::Write;

    /// One line of each kind, shaped like Claude Code's transcripts (keys trimmed); every secret is made up.
    const FIXTURE: &str = concat!(
        r#"{"type":"permission-mode","permissionMode":"default","sessionId":"s1"}"#,
        "\n",
        r#"{"type":"user","message":{"role":"user","content":"Build the settings page, dark mode too"},"timestamp":"2026-11-29T05:00:00.000Z","isSidechain":false,"sessionId":"s1"}"#,
        "\n",
        r#"{"type":"user","message":{"role":"user","content":"<command-message>crewhall:start</command-message>\n<command-name>/crewhall:start</command-name>\n<command-args>settings page banao</command-args>"},"timestamp":"2026-11-29T05:00:01.000Z"}"#,
        "\n",
        r#"{"type":"user","isMeta":true,"message":{"role":"user","content":"<local-command-caveat>Caveat: not the owner</local-command-caveat>"},"timestamp":"2026-11-29T05:00:02.000Z"}"#,
        "\n",
        r#"{"type":"user","message":{"role":"user","content":"<task-notification><status>completed</status></task-notification>"},"timestamp":"2026-11-29T05:00:03.000Z"}"#,
        "\n",
        r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"thinking","thinking":"private reasoning","signature":"x"}]},"timestamp":"2026-11-29T05:00:04.000Z"}"#,
        "\n",
        r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Conductor on. Keys seen: sk-ant-api03-FAKEfake0123456789 and ghp_FAKEfake0123456789abcd."}]},"timestamp":"2026-11-29T05:00:05.000Z"}"#,
        "\n",
        r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"PGPASSWORD=x password=hunter2fake psql -h db.example.test -c 'select 1'\n  && cargo test --quiet --workspace --all-features","description":"Run the tests"}}]},"timestamp":"2026-11-29T05:00:06.000Z"}"#,
        "\n",
        r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"ok: 14 passed"}]},"toolUseResult":{"stdout":"ok"},"timestamp":"2026-11-29T05:00:07.000Z"}"#,
        "\n",
        r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Reading the brief."},{"type":"tool_use","id":"t2","name":"Read","input":{"file_path":"/repo/crew/briefs/r3-settings.md"}}]},"timestamp":"2026-11-29T05:00:08.000Z"}"#,
        "\n",
        r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"Use gho_FAKEfake0123456789abcd, xoxb-1234-FAKEfake, AKIAIOSFODNN7EXAMPLE, Authorization: Bearer RkFLRWZha2UwMTIzNDU2Nzg5YWJjZGVm and api_key: abc123 then secret=xyz"}]},"timestamp":"2026-11-29T05:00:09.000Z"}"#,
        "\n",
        r#"{"type":"assistant","isSidechain":true,"message":{"role":"assistant","content":[{"type":"text","text":"a subagent's words"}]},"timestamp":"2026-11-29T05:00:10.000Z"}"#,
        "\n",
        r#"{"type":"user","isCompactSummary":true,"isVisibleInTranscriptOnly":true,"message":{"role":"user","content":"This session is being continued from a previous conversation."},"timestamp":"2026-11-29T05:00:11.000Z"}"#,
        "\n",
        r#"{"type":"api-request-blob","message":{"role":"assistant","content":[{"type":"text","text":"a request copy"}]}}"#,
        "\n",
        "{not json\n",
    );

    fn file_with(text: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("s1.jsonl");
        fs::write(&p, text).unwrap();
        (dir, p)
    }

    fn texts(f: &Feed) -> Vec<(Who, &str)> {
        f.entries.iter().map(|e| (e.who, e.text.as_str())).collect()
    }

    #[test]
    fn each_line_kind_becomes_owner_conductor_or_tool_and_the_rest_is_skipped() {
        let (_d, p) = file_with(FIXTURE);
        let f = read_after(&p, 0).unwrap();
        assert_eq!(
            texts(&f),
            vec![
                (Who::Owner, "Build the settings page, dark mode too"),
                (Who::Owner, "/crewhall:start settings page banao"),
                (Who::Conductor, "Conductor on. Keys seen: ••• and •••."),
                (
                    Who::Tool,
                    "tool: Bash PGPASSWORD=••• password=••• psql -h db.example.test -c 'select 1' && cargo test"
                ),
                (Who::Conductor, "Reading the brief."),
                (Who::Tool, "tool: Read /repo/crew/briefs/r3-settings.md"),
                (
                    Who::Owner,
                    "Use •••, •••, •••, Authorization: Bearer ••• and api_key: ••• then secret=•••"
                ),
            ]
        );
        assert_eq!(f.entries[0].at, "2026-11-29T05:00:00.000Z");
        assert_eq!(f.next, FIXTURE.len() as u64);
        assert!(!f.reset);
        let raw = serde_json::to_value(&f.entries[3]).unwrap();
        assert_eq!(raw["who"], "tool");
    }

    #[test]
    fn a_tool_line_keeps_80_characters_of_its_input_even_with_multibyte_text() {
        let input = serde_json::json!({ "command": "é".repeat(100) });
        let line = tool_line("Bash", &input);
        assert_eq!(line, format!("tool: Bash {}", "é".repeat(80)));
        // No known key: the first text value; no text at all: just the name.
        assert_eq!(
            tool_line("Mystery", &serde_json::json!({ "n": 3, "what": "x" })),
            "tool: Mystery x"
        );
        assert_eq!(
            tool_line("TodoWrite", &serde_json::json!({ "todos": [] })),
            "tool: TodoWrite"
        );
    }

    #[test]
    fn every_secret_form_is_masked() {
        for (raw, shown) in [
            ("key sk-ant-api03-FAKEfake0123456789 end", "key ••• end"),
            ("ghp_FAKEfake0123456789abcd", "•••"),
            ("gho_FAKEfake0123456789abcd", "•••"),
            ("xoxb-1234-FAKEfake and xoxp-5678-FAKEfake", "••• and •••"),
            ("AKIAIOSFODNN7EXAMPLE", "•••"),
            ("password=hunter2", "password=•••"),
            ("PASSWORD: hunter2", "PASSWORD: •••"),
            ("access_token=abc.def", "access_token=•••"),
            (r#"{"secret": "s3cr3t", "n": 1}"#, r#"{"secret": •••, "n": 1}"#),
            (r#"password="two words" next"#, "password=••• next"),
            ("PGPASSWORD='a b c' psql", "PGPASSWORD=••• psql"),
            ("api_key:abc123", "api_key:•••"),
            (
                "Authorization: Bearer RkFLRWZha2UwMTIzNDU2Nzg5",
                "Authorization: Bearer •••",
            ),
            ("token: Bearer RkFLRWZha2UwMTIzNDU2Nzg5", "token: ••• •••"),
        ] {
            assert_eq!(mask(raw), shown, "{raw}");
        }
        // Ordinary words that only look alike stay.
        for plain in ["the task-runner", "12 tokens: fine", "Bearer of news", "risk-free"] {
            assert_eq!(mask(plain), plain);
        }
    }

    #[test]
    fn a_poll_reads_only_new_complete_lines() {
        let (_d, p) = file_with(FIXTURE);
        let first = read_after(&p, 0).unwrap();
        assert!(read_after(&p, first.next).unwrap().entries.is_empty());

        let more = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"R3 accepted."}]},"timestamp":"2026-11-29T05:01:00.000Z"}"#;
        let (done, half) = more.split_at(40);
        let mut f = fs::OpenOptions::new().append(true).open(&p).unwrap();
        f.write_all(done.as_bytes()).unwrap();
        let waiting = read_after(&p, first.next).unwrap();
        assert!(waiting.entries.is_empty());
        assert_eq!(
            waiting.next, first.next,
            "a half-written line is left for the next poll"
        );
        writeln!(f, "{half}").unwrap();
        let second = read_after(&p, waiting.next).unwrap();
        assert_eq!(texts(&second), vec![(Who::Conductor, "R3 accepted.")]);
        assert_eq!(second.next, fs::metadata(&p).unwrap().len());
    }

    #[test]
    fn an_offset_past_the_end_starts_again_and_a_missing_file_is_empty() {
        let (_d, p) = file_with(FIXTURE);
        let f = read_after(&p, 1 << 40).unwrap();
        assert!(f.reset);
        assert_eq!(f.entries.len(), 7);
        let none = read_after(&p.with_file_name("none.jsonl"), 0).unwrap();
        assert_eq!(
            none,
            Feed {
                entries: vec![],
                next: 0,
                reset: false
            }
        );
    }

    #[test]
    fn at_most_200_entries_are_held_the_newest() {
        let line = |i: usize| {
            format!(
                r#"{{"type":"assistant","message":{{"content":[{{"type":"text","text":"line {i}"}}]}},"timestamp":"t"}}"#
            )
        };
        let text: String = (0..250).map(|i| line(i) + "\n").collect();
        let (_d, p) = file_with(&text);
        let f = read_after(&p, 0).unwrap();
        assert_eq!(f.entries.len(), MAX_ENTRIES);
        assert_eq!(f.entries[0].text, "line 50");
        assert_eq!(f.entries[199].text, "line 249");
    }
}
