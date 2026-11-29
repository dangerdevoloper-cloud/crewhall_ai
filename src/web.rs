//! `crewhall notepad`: the local web app (notepad and console) over the crew/ files. Owner: Jack.
//!
//! `serve` only runs the socket loop; `handle` answers one request as plain data. Every file path in the API is
//! relative to `crew/` (`ctx.crew`), including the `path` that `/api/brief/new` returns and the `brief` that
//! `/api/assign` takes. Successful actions without a natural result answer `{ "ok": true }`. Refusals: 400 bad
//! input, 403 host or header, 404 no such route, file or decision, 409 a command refused (a task in the wrong
//! state, an unbuilt pane), 500 the files could not be read.

use anyhow::{Result, anyhow};
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd, TextMergeStream, html};
use regex::Regex;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use crate::cli::{AssignArgs, CrewAddArgs, GateArgs, LaunchArgs, NotepadArgs, SendBackArgs, TaskRef};
use crate::ctx::Ctx;
use crate::launch::Tools;
use crate::model::{ConductorSession, GateResult, Message, MessageKind};
use crate::{brief, core, crew, gate, launch, report, store, tasks};

#[path = "transcript.rs"]
mod transcript;

const INDEX_HTML: &str = include_str!("../web/index.html");
const APP_CSS: &str = include_str!("../web/app.css");
const APP_JS: &str = include_str!("../web/app.js");
const JSON: &str = "application/json";
/// The files the notepad writes and searches.
const TEXT_EXTS: [&str; 4] = ["md", "toml", "json", "txt"];
const MAX_HITS: usize = 200;

static WIKILINK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[\[([^\[\]\n]+)\]\]").expect("a valid regex"));

/// One HTTP answer as plain data, so tests call `handle` without a socket.
#[derive(Debug, Clone, PartialEq)]
pub struct Response {
    pub status: u16,
    pub content_type: &'static str,
    pub body: Vec<u8>,
}

pub fn serve(ctx: &Ctx, a: &NotepadArgs) -> Result<()> {
    let server = tiny_http::Server::http(("127.0.0.1", a.port))
        .map_err(|e| anyhow!("cannot listen on 127.0.0.1:{}: {e}", a.port))?;
    serve_on(ctx, &server, a.port)
}

/// The socket loop on a server already bound to 127.0.0.1:`port`.
fn serve_on(ctx: &Ctx, server: &tiny_http::Server, port: u16) -> Result<()> {
    let tools = std::sync::Arc::new(Tools::from_env()?);
    println!("http://127.0.0.1:{port}/");
    // One thread per request, so a long gate run never stalls the page's polling.
    for req in server.incoming_requests() {
        let ctx = ctx.clone();
        let tools = tools.clone();
        std::thread::spawn(move || answer(&ctx, &tools, port, req));
    }
    Ok(())
}

fn answer(ctx: &Ctx, tools: &Tools, port: u16, mut req: tiny_http::Request) {
    {
        let a = NotepadArgs { port };
        let mut body = vec![];
        let r = match req.as_reader().read_to_end(&mut body) {
            Ok(_) => {
                let headers: Vec<(String, String)> = req
                    .headers()
                    .iter()
                    .map(|h| (h.field.as_str().as_str().to_string(), h.value.as_str().to_string()))
                    .collect();
                handle(ctx, tools, a.port, req.method().as_str(), req.url(), &headers, &body)
            }
            Err(e) => error(400, format!("reading the request body: {e}")),
        };
        let content_type = tiny_http::Header::from_bytes("Content-Type", r.content_type).expect("a valid header");
        let _ = req.respond(
            tiny_http::Response::from_data(r.body)
                .with_status_code(r.status)
                .with_header(content_type),
        );
    }
}

/// Answer one request. `headers` are (name, value) pairs; names match without case. `tools` are the tmux and
/// claude programs the session routes use, read from the environment once in `serve`.
pub fn handle(
    ctx: &Ctx,
    tools: &Tools,
    port: u16,
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: &[u8],
) -> Response {
    let header = |name: &str| {
        headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.trim())
    };
    let host = header("host").unwrap_or("");
    if host != format!("127.0.0.1:{port}") && host != format!("localhost:{port}") {
        return error(403, format!("refused: Host {host:?} is not this notepad"));
    }
    if method != "GET" && header("x-crewhall") != Some("1") {
        return error(403, "refused: a POST or PUT needs the header X-Crewhall: 1");
    }
    let (path, query) = url.split_once('?').unwrap_or((url, ""));
    let q = Query(parse_query(query));
    match (method, path) {
        ("GET", "/") => page("text/html; charset=utf-8", INDEX_HTML),
        ("GET", "/app.css") => page("text/css; charset=utf-8", APP_CSS),
        ("GET", "/app.js") => page("text/javascript; charset=utf-8", APP_JS),
        _ => match api(ctx, tools, method, path, &q, body) {
            Ok(v) => reply(200, &v),
            Err(Fail(status, msg)) => error(status, msg),
        },
    }
}

/// A refusal with its HTTP status.
struct Fail(u16, String);

/// A command that refused (`bail!`) conflicts with the crew's state.
impl From<anyhow::Error> for Fail {
    fn from(e: anyhow::Error) -> Fail {
        Fail(409, format!("{e:#}"))
    }
}

type Answer = std::result::Result<Value, Fail>;

fn bad(msg: impl Into<String>) -> Fail {
    Fail(400, msg.into())
}

fn internal(e: anyhow::Error) -> Fail {
    Fail(500, format!("{e:#}"))
}

fn done() -> Answer {
    Ok(json!({ "ok": true }))
}

fn to_json<T: Serialize>(v: T) -> Answer {
    serde_json::to_value(v).map_err(|e| Fail(500, e.to_string()))
}

fn parse<T: DeserializeOwned>(body: &[u8]) -> std::result::Result<T, Fail> {
    serde_json::from_slice(body).map_err(|e| bad(format!("bad JSON body: {e}")))
}

#[derive(Deserialize)]
struct IdBody {
    id: String,
}
#[derive(Deserialize)]
struct TextBody {
    text: String,
}
#[derive(Deserialize)]
struct ReadBody {
    id: String,
    reader: String,
}
#[derive(Deserialize)]
struct SendBody {
    from: String,
    to: String,
    kind: String,
    #[serde(default)]
    task: Option<String>,
    body: String,
}
#[derive(Deserialize)]
struct OwnerOnlyBody {
    id: String,
    done: bool,
}
#[derive(Deserialize)]
struct BriefBody {
    task: String,
    slug: String,
}
#[derive(Deserialize)]
struct AssignBody {
    task: String,
    worker: String,
    brief: String,
}
#[derive(Deserialize)]
struct TaskBody {
    task: String,
}
#[derive(Deserialize)]
struct SendBackBody {
    task: String,
    reason: String,
}
#[derive(Deserialize)]
struct GateBody {
    #[serde(default)]
    tasks: Vec<String>,
}
#[derive(Deserialize)]
struct ModeBody {
    mode: String,
}
#[derive(Deserialize)]
struct SayBody {
    worker: String,
    text: String,
}
#[derive(Deserialize)]
struct PermissionBody {
    worker: String,
    allow: bool,
}
#[derive(Deserialize)]
struct CrewAddBody {
    name: String,
    cli: String,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    effort: Option<String>,
    #[serde(default)]
    areas: Vec<String>,
}
#[derive(Deserialize)]
struct LaunchBody {
    worker: String,
    #[serde(default)]
    task: Option<String>,
}
#[derive(Deserialize)]
struct WorkerBody {
    worker: String,
}

/// An optional form field: a blank one counts as left out.
fn given(v: Option<String>) -> Option<String> {
    v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn api(ctx: &Ctx, tools: &Tools, method: &str, path: &str, q: &Query, body: &[u8]) -> Answer {
    match (method, path) {
        ("GET", "/api/report") => to_json(report::build(ctx).map_err(internal)?),
        ("GET", "/api/files") => to_json(list_files(ctx).map_err(internal)?),
        ("GET", "/api/file") => get_file(ctx, q.need("path")?),
        ("PUT", "/api/file") => put_file(ctx, q.need("path")?, parse::<TextBody>(body)?.text),
        ("GET", "/api/search") => to_json(search(ctx, q.need("q")?)?),
        ("GET", "/api/decisions") => to_json(decisions(&read_decisions(ctx)?)),
        ("GET", "/api/conductor") => conductor_feed(ctx, q.get("after")),
        ("POST", "/api/decisions/confirm") => {
            confirm(ctx, &parse::<IdBody>(body)?.id)?;
            done()
        }
        ("GET", "/api/inbox") => {
            let mut m = core::messages_for(ctx, q.need("for")?, false).map_err(internal)?;
            m.reverse();
            to_json(m)
        }
        ("POST", "/api/inbox/read") => {
            let b: ReadBody = parse(body)?;
            to_json(core::mark_read(ctx, &b.id, &b.reader)?)
        }
        ("POST", "/api/inbox/send") => send(ctx, parse(body)?),
        ("POST", "/api/owner-only") => {
            let b: OwnerOnlyBody = parse(body)?;
            report::resolve_owner_only(ctx, &b.id, b.done)?;
            done()
        }
        ("POST", "/api/brief/new") => {
            let b: BriefBody = parse(body)?;
            let p = brief::new_brief(ctx, &b.task, &b.slug)?;
            Ok(json!({ "path": crew_rel(ctx, &p) }))
        }
        ("POST", "/api/assign") => {
            let b: AssignBody = parse(body)?;
            let a = AssignArgs {
                task: b.task,
                worker: b.worker,
                brief: resolve(ctx, &b.brief)?.1,
                kind: "feat".into(),
                title: None,
            };
            tasks::assign(ctx, &a)?;
            done()
        }
        ("POST", "/api/accept") => {
            let task = parse::<TaskBody>(body)?.task;
            tasks::accept(ctx, &TaskRef { task })?;
            done()
        }
        ("POST", "/api/send-back") => {
            let b: SendBackBody = parse(body)?;
            let a = SendBackArgs {
                task: b.task,
                reason: b.reason,
            };
            tasks::send_back(ctx, &a)?;
            done()
        }
        ("POST", "/api/gate") => run_gate(ctx, parse::<GateBody>(body)?.tasks),
        ("POST", "/api/merge") => {
            gate::merge(ctx)?;
            done()
        }
        ("POST", "/api/mode") => {
            let mode = report::set_mode(ctx, &parse::<ModeBody>(body)?.mode)?;
            Ok(json!({ "mode": mode }))
        }
        ("GET", "/api/pane") => {
            let lines = match q.get("lines") {
                Some(n) => n
                    .parse()
                    .map_err(|_| bad(format!("lines must be a number, not {n:?}")))?,
                None => 40,
            };
            Ok(json!({ "text": launch::capture_with(ctx, tools, q.need("worker")?, lines)? }))
        }
        ("POST", "/api/say") => {
            let b: SayBody = parse(body)?;
            launch::send_with(ctx, tools, &b.worker, &b.text)?;
            done()
        }
        ("POST", "/api/permission") => {
            let b: PermissionBody = parse(body)?;
            launch::answer_permission_with(ctx, tools, &b.worker, b.allow)?;
            done()
        }
        ("POST", "/api/crew/add") => {
            let b: CrewAddBody = parse(body)?;
            let a = CrewAddArgs {
                name: b.name,
                areas: b.areas,
                cli: b.cli,
                model: given(b.model),
                effort: given(b.effort),
            };
            crew::add(ctx, &a)?;
            done()
        }
        ("POST", "/api/launch") => {
            let b: LaunchBody = parse(body)?;
            let a = LaunchArgs {
                worker: b.worker,
                task: given(b.task),
            };
            launch::launch_with(ctx, tools, &a)?;
            done()
        }
        ("POST", "/api/stop") => {
            launch::stop_with(ctx, tools, &parse::<WorkerBody>(body)?.worker)?;
            done()
        }
        _ => Err(Fail(404, format!("no route {method} {path}"))),
    }
}

// ---------- the conductor's conversation ----------

/// The conductor's transcript entries after byte `after` (D26). The page starts again when `session` changes or
/// `reset` is true.
fn conductor_feed(ctx: &Ctx, after: Option<&str>) -> Answer {
    let after: u64 = match after {
        Some(n) => n
            .parse()
            .map_err(|_| bad(format!("after must be a byte offset, not {n:?}")))?,
        None => 0,
    };
    let path = ctx.run_dir().join("conductor.json");
    if !path.exists() {
        return Ok(json!({ "entries": [], "note": "the conductor has not started yet" }));
    }
    let text = fs::read_to_string(&path).map_err(|e| internal(anyhow!("reading {}: {e}", path.display())))?;
    let c: ConductorSession =
        serde_json::from_str(&text).map_err(|e| internal(anyhow!("parsing {}: {e}", path.display())))?;
    let feed = transcript::read_after(Path::new(&c.transcript), after).map_err(internal)?;
    Ok(json!({ "entries": feed.entries, "next": feed.next, "reset": feed.reset, "session": c.session_id }))
}

// ---------- query strings ----------

struct Query(Vec<(String, String)>);

impl Query {
    fn get(&self, key: &str) -> Option<&str> {
        self.0.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }
    fn need(&self, key: &str) -> std::result::Result<&str, Fail> {
        self.get(key)
            .ok_or_else(|| bad(format!("missing query parameter {key}")))
    }
}

fn parse_query(q: &str) -> Vec<(String, String)> {
    q.split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (decode(k), decode(v))
        })
        .collect()
}

/// Percent-decoding with `+` as a space, as `URLSearchParams` writes it.
fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let hex = |c: u8| (c as char).to_digit(16);
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => match (hex(b[i + 1]), hex(b[i + 2])) {
                (Some(h), Some(l)) => {
                    out.push((h * 16 + l) as u8);
                    i += 2;
                }
                _ => out.push(b'%'),
            },
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

// ---------- paths and files ----------

#[derive(Debug, Serialize, PartialEq)]
struct Entry {
    path: String,
    dir: bool,
}

/// A path relative to `crew/`, normalised; refused when it leaves `crew/` or enters `.run/`.
fn clean(raw: &str) -> std::result::Result<String, Fail> {
    if raw.starts_with('/') || raw.contains('\\') || raw.contains('\0') {
        return Err(bad(format!("{raw:?} must be a plain path relative to crew/")));
    }
    let mut parts: Vec<&str> = vec![];
    for p in raw.split('/') {
        match p {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() {
                    return Err(bad(format!("{raw:?} leaves crew/")));
                }
            }
            other => parts.push(other),
        }
    }
    match parts.first() {
        None => Err(bad("a path inside crew/ is needed")),
        Some(&".run") => Err(bad(format!(
            "{raw:?} is in crew/.run/, which the notepad does not open"
        ))),
        Some(_) => Ok(parts.join("/")),
    }
}

/// The cleaned relative path and the full path; refused when a symlink on the way leads outside `crew/` or into
/// `.run/`.
fn resolve(ctx: &Ctx, raw: &str) -> std::result::Result<(String, PathBuf), Fail> {
    let rel = clean(raw)?;
    let full = ctx.crew.join(&rel);
    let crew = ctx.crew.canonicalize().map_err(|e| Fail(500, format!("crew/: {e}")))?;
    let mut probe = full.clone();
    while fs::symlink_metadata(&probe).is_err() && probe.pop() {}
    let real = probe
        .canonicalize()
        .map_err(|_| bad(format!("{raw:?} cannot be opened")))?;
    if !real.starts_with(&crew) || real.starts_with(crew.join(".run")) {
        return Err(bad(format!("{raw:?} leads outside crew/")));
    }
    Ok((rel, full))
}

fn crew_rel(ctx: &Ctx, p: &Path) -> String {
    p.strip_prefix(&ctx.crew).unwrap_or(p).to_string_lossy().into_owned()
}

fn is_text(path: &str) -> bool {
    Path::new(path)
        .extension()
        .and_then(|x| x.to_str())
        .is_some_and(|x| TEXT_EXTS.contains(&x))
}

fn stem(path: &str) -> String {
    Path::new(path)
        .file_stem()
        .map(|s| s.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

/// Every file and folder under `crew/` except `.run/`, sorted by path. Symlinks are left out.
fn list_files(ctx: &Ctx) -> Result<Vec<Entry>> {
    fn walk(dir: &Path, prefix: &str, out: &mut Vec<Entry>) -> Result<()> {
        for e in fs::read_dir(dir)? {
            let e = e?;
            let name = e.file_name().to_string_lossy().into_owned();
            let path = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            let ft = e.file_type()?;
            if ft.is_dir() && path != ".run" {
                walk(&e.path(), &path, out)?;
                out.push(Entry { path, dir: true });
            } else if ft.is_file() {
                out.push(Entry { path, dir: false });
            }
        }
        Ok(())
    }
    let mut out = vec![];
    walk(&ctx.crew, "", &mut out)?;
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

fn text_files(files: &[Entry]) -> impl Iterator<Item = &str> {
    files
        .iter()
        .filter(|f| !f.dir && is_text(&f.path))
        .map(|f| f.path.as_str())
}

fn get_file(ctx: &Ctx, raw: &str) -> Answer {
    let (rel, full) = resolve(ctx, raw)?;
    if !full.is_file() {
        return Err(Fail(404, format!("no file {rel} in crew/")));
    }
    let text = fs::read_to_string(&full).map_err(|_| bad(format!("{rel} is not a text file")))?;
    let files = list_files(ctx).map_err(internal)?;
    let links_here = |p: &&str| {
        fs::read_to_string(ctx.crew.join(p)).is_ok_and(|t| {
            WIKILINK
                .captures_iter(&t)
                .any(|c| target(&files, &c[1]) == Some(rel.as_str()))
        })
    };
    let backlinks: Vec<&str> = text_files(&files).filter(|p| *p != rel).filter(links_here).collect();
    Ok(json!({ "path": rel, "html": render(&text, &files), "text": text, "backlinks": backlinks }))
}

fn put_file(ctx: &Ctx, raw: &str, text: String) -> Answer {
    let (rel, full) = resolve(ctx, raw)?;
    if !is_text(&rel) {
        return Err(bad(format!(
            "{rel}: only .md, .toml, .json and .txt files can be written"
        )));
    }
    if full.is_dir() {
        return Err(bad(format!("{rel} is a folder")));
    }
    store::write_atomic(&full, text.as_bytes())?;
    Ok(json!({ "path": rel }))
}

/// The first file whose stem matches `name`, ignoring case.
fn target<'a>(files: &'a [Entry], name: &str) -> Option<&'a str> {
    let want = name.trim().to_lowercase();
    files
        .iter()
        .find(|f| !f.dir && stem(&f.path) == want)
        .map(|f| f.path.as_str())
}

/// Markdown with tables to HTML; `[[name]]` outside code becomes a wikilink.
fn render(text: &str, files: &[Entry]) -> String {
    let mut events = vec![];
    let mut in_code = false;
    for ev in TextMergeStream::new(Parser::new_ext(text, Options::ENABLE_TABLES)) {
        match ev {
            Event::Start(Tag::CodeBlock(_)) => {
                in_code = true;
                events.push(ev);
            }
            Event::End(TagEnd::CodeBlock) => {
                in_code = false;
                events.push(ev);
            }
            Event::Text(t) if !in_code => {
                let mut last = 0;
                for c in WIKILINK.captures_iter(&t) {
                    let m = c.get(0).expect("the whole match");
                    events.push(Event::Text(t[last..m.start()].to_string().into()));
                    events.push(Event::InlineHtml(wikilink(files, c[1].trim()).into()));
                    last = m.end();
                }
                events.push(Event::Text(t[last..].to_string().into()));
            }
            // Raw HTML in a note is shown as text, never run: a note must not be able to script the console.
            Event::Html(h) | Event::InlineHtml(h) => events.push(Event::Text(h)),
            other => events.push(other),
        }
    }
    let mut out = String::new();
    html::push_html(&mut out, events.into_iter());
    out
}

fn wikilink(files: &[Entry], name: &str) -> String {
    match target(files, name) {
        Some(p) => format!(r##"<a href="#note={}" class="wikilink">{}</a>"##, esc(p), esc(name)),
        None => format!(
            r##"<a href="#note={}.md" class="wikilink missing">{}</a>"##,
            esc(name),
            esc(name)
        ),
    }
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

#[derive(Serialize)]
struct Hit {
    path: String,
    line: usize,
    text: String,
}

fn search(ctx: &Ctx, q: &str) -> std::result::Result<Vec<Hit>, Fail> {
    if q.trim().is_empty() {
        return Err(bad("q is empty: search for something"));
    }
    let needle = q.to_lowercase();
    let files = list_files(ctx).map_err(internal)?;
    let mut hits = vec![];
    for p in text_files(&files) {
        let Ok(text) = fs::read_to_string(ctx.crew.join(p)) else {
            continue;
        };
        for (i, line) in text.lines().enumerate() {
            if line.to_lowercase().contains(&needle) {
                hits.push(Hit {
                    path: p.to_string(),
                    line: i + 1,
                    text: line.to_string(),
                });
                if hits.len() == MAX_HITS {
                    return Ok(hits);
                }
            }
        }
    }
    Ok(hits)
}

// ---------- decisions ----------

#[derive(Serialize)]
struct Decision {
    id: String,
    date: String,
    decision: String,
    by: String,
    status: String,
    links: String,
}

fn decisions_file(ctx: &Ctx) -> PathBuf {
    ctx.crew.join("decisions.md")
}

fn read_decisions(ctx: &Ctx) -> std::result::Result<String, Fail> {
    let p = decisions_file(ctx);
    if !p.exists() {
        return Ok(String::new());
    }
    fs::read_to_string(&p).map_err(|e| Fail(500, format!("reading crew/decisions.md: {e}")))
}

/// Byte ranges of a table row's cells, between unescaped pipes; None when the line is not a table row.
fn cells(line: &str) -> Option<Vec<(usize, usize)>> {
    let body = line.trim_end_matches(['\n', '\r']);
    let start = body.len() - body.trim_start().len();
    if !body[start..].starts_with('|') {
        return None;
    }
    let b = body.as_bytes();
    let mut pipes = vec![];
    let mut i = start;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 1,
            b'|' => pipes.push(i),
            _ => {}
        }
        i += 1;
    }
    let mut out: Vec<(usize, usize)> = pipes.windows(2).map(|w| (w[0] + 1, w[1])).collect();
    let last = pipes[pipes.len() - 1];
    if !body[last + 1..].trim().is_empty() {
        out.push((last + 1, body.len()));
    }
    Some(out)
}

fn is_separator(line: &str) -> bool {
    cells(line).is_some_and(|c| {
        !c.is_empty()
            && c.iter().all(|&(a, b)| {
                let s = line[a..b].trim().trim_start_matches(':').trim_end_matches(':');
                !s.is_empty() && s.chars().all(|ch| ch == '-')
            })
    })
}

/// The data rows of every table as (line index, cell ranges); a row followed by a separator is a header.
fn rows(lines: &[&str]) -> Vec<(usize, Vec<(usize, usize)>)> {
    let mut out = vec![];
    for (i, line) in lines.iter().enumerate() {
        let header = lines.get(i + 1).is_some_and(|n| is_separator(n));
        if header || is_separator(line) {
            continue;
        }
        if let Some(c) = cells(line) {
            out.push((i, c));
        }
    }
    out
}

fn decisions(text: &str) -> Vec<Decision> {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    rows(&lines)
        .into_iter()
        .filter_map(|(i, c)| {
            let cell = |n: usize| {
                c.get(n)
                    .map(|&(a, b)| lines[i][a..b].trim().replace("\\|", "|"))
                    .unwrap_or_default()
            };
            let id = cell(0);
            (!id.is_empty()).then(|| Decision {
                id,
                date: cell(1),
                decision: cell(2),
                by: cell(3),
                status: cell(4),
                links: cell(5),
            })
        })
        .collect()
}

/// Set one row's status cell to `confirmed` through the same code as `crewhall confirm`.
fn confirm(ctx: &Ctx, id: &str) -> std::result::Result<(), Fail> {
    crate::notes::confirm(ctx, id).map_err(|e| {
        let m = e.to_string();
        if m.starts_with("no decision") || m.starts_with("reading") {
            Fail(404, m)
        } else {
            Fail::from(e)
        }
    })
}

// ---------- inbox and gate ----------

fn send(ctx: &Ctx, b: SendBody) -> Answer {
    let kind = match b.kind.to_lowercase().as_str() {
        "note" => MessageKind::Note,
        "question" => MessageKind::Question,
        "proposal" => MessageKind::Proposal,
        _ => {
            return Err(bad(format!(
                "kind must be note, question or proposal, not {:?}",
                b.kind
            )));
        }
    };
    let crew = core::load_crew(ctx).map_err(internal)?;
    let id_of = |who: &str| {
        core::find_worker(&crew, who)
            .map(|w| w.id.clone())
            .unwrap_or_else(|| who.to_string())
    };
    let id = core::post(
        ctx,
        Message {
            id: String::new(),
            from: id_of(&b.from),
            to: id_of(&b.to),
            kind,
            task: b.task,
            body: b.body,
            handover: None,
            created: String::new(),
            read_by: vec![],
        },
    )?;
    Ok(json!({ "id": id }))
}

/// Run the gate and return the result it wrote; a red gate is a result, not an error.
fn run_gate(ctx: &Ctx, tasks: Vec<String>) -> Answer {
    let latest = ctx.gates_dir().join("latest.json");
    let read = || store::read_json::<Option<GateResult>>(&latest).map_err(internal);
    let before = read()?.map(|r| r.id);
    let outcome = gate::gate(ctx, &GateArgs { tasks });
    if let Some(r) = read()?.filter(|r| Some(&r.id) != before.as_ref()) {
        return to_json(r);
    }
    outcome?;
    Err(Fail(500, "the gate wrote no result".into()))
}

// ---------- responses ----------

fn page(content_type: &'static str, body: &str) -> Response {
    Response {
        status: 200,
        content_type,
        body: body.as_bytes().to_vec(),
    }
}

fn reply(status: u16, v: &Value) -> Response {
    Response {
        status,
        content_type: JSON,
        body: serde_json::to_vec(v).unwrap_or_default(),
    }
}

fn error(status: u16, msg: impl Into<String>) -> Response {
    reply(status, &json!({ "error": msg.into() }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::testing::{add_worker, env};
    use crate::core::{self, messages_for};
    use crate::launch::testing::{fake, no_tools};
    use crate::model::{Message, MessageKind, Mode, SessionRecord, Sessions, Task, TaskState, Worker};
    use serde_json::{Value, json};
    use std::fs;
    use std::io::Write;

    const PORT: u16 = 7420;
    /// Claude Code's free input line between its two rules.
    const READY: &str = "────────────────\n❯ \n────────────────\n";
    const DIALOG: &str = " Bash command\n Do you want to proceed?\n ❯ 1. Yes\n   2. No\n Esc to cancel\n";

    fn headers(host: &str, crewhall: bool) -> Vec<(String, String)> {
        let mut h = vec![("Host".to_string(), host.to_string())];
        if crewhall {
            h.push(("X-Crewhall".to_string(), "1".to_string()));
        }
        h
    }

    /// Every test answers with tools whose tmux and claude do not exist, unless it passes a fake.
    fn call(ctx: &Ctx, method: &str, url: &str, body: Value) -> Response {
        call_with(ctx, &no_tools(), method, url, body)
    }

    fn call_with(ctx: &Ctx, tools: &Tools, method: &str, url: &str, body: Value) -> Response {
        let bytes = if body.is_null() {
            vec![]
        } else {
            body.to_string().into_bytes()
        };
        handle(ctx, tools, PORT, method, url, &headers("127.0.0.1:7420", true), &bytes)
    }

    fn json_of(r: &Response) -> Value {
        assert_eq!(r.content_type, "application/json", "{r:?}");
        serde_json::from_slice(&r.body).unwrap()
    }

    fn ok(ctx: &Ctx, method: &str, url: &str, body: Value) -> Value {
        ok_with(ctx, &no_tools(), method, url, body)
    }

    fn ok_with(ctx: &Ctx, tools: &Tools, method: &str, url: &str, body: Value) -> Value {
        let r = call_with(ctx, tools, method, url, body);
        assert_eq!(r.status, 200, "{method} {url}: {}", String::from_utf8_lossy(&r.body));
        json_of(&r)
    }

    /// A 4xx answer with a JSON error message.
    fn refused(r: &Response, status: u16) -> String {
        assert_eq!(r.status, status, "{}", String::from_utf8_lossy(&r.body));
        json_of(r)["error"].as_str().unwrap().to_string()
    }

    fn owner_only(ctx: &Ctx) -> String {
        core::post(
            ctx,
            Message {
                id: String::new(),
                from: "ava".into(),
                to: "owner".into(),
                kind: MessageKind::OwnerOnly,
                task: Some("R1".into()),
                body: "git push origin main\nblocked by the hook".into(),
                handover: None,
                created: String::new(),
                read_by: vec![],
            },
        )
        .unwrap()
    }

    #[test]
    fn foreign_hosts_bare_posts_and_escaping_paths_are_refused() {
        let e = env();
        let ctx = &e.ctx;
        let t = &no_tools();
        for host in ["evil.example:7420", "127.0.0.1:9999", "localhost", ""] {
            let r = handle(ctx, t, PORT, "GET", "/api/files", &headers(host, true), b"");
            assert_eq!(r.status, 403, "{host}");
            assert!(json_of(&r)["error"].is_string());
        }
        let r = handle(ctx, t, PORT, "GET", "/", &[], b"");
        assert_eq!(r.status, 403);
        let lh = handle(
            ctx,
            t,
            PORT,
            "GET",
            "/api/files",
            &headers("localhost:7420", false),
            b"",
        );
        assert_eq!(lh.status, 200);

        let body = json!({ "mode": "auto" }).to_string();
        let r = handle(
            ctx,
            t,
            PORT,
            "POST",
            "/api/mode",
            &headers("127.0.0.1:7420", false),
            body.as_bytes(),
        );
        assert_eq!(r.status, 403);
        let put = json!({ "text": "x" }).to_string();
        let r = handle(
            ctx,
            t,
            PORT,
            "PUT",
            "/api/file?path=a.md",
            &headers("127.0.0.1:7420", false),
            put.as_bytes(),
        );
        assert_eq!(r.status, 403);
        assert!(!ctx.crew.join("a.md").exists());
        assert_eq!(crate::report::load_settings(ctx).unwrap().mode, Mode::Ask);

        fs::create_dir_all(ctx.run_dir()).unwrap();
        fs::write(ctx.run_dir().join("x"), "secret").unwrap();
        for p in [
            "../README.md",
            "..%2FREADME.md",
            ".run/x",
            "a/../.run/x",
            "./.run/x",
            "/etc/passwd",
            "",
        ] {
            let r = call(ctx, "GET", &format!("/api/file?path={p}"), Value::Null);
            assert_eq!(r.status, 400, "GET {p}");
            let r = call(ctx, "PUT", &format!("/api/file?path={p}"), json!({ "text": "x" }));
            assert_eq!(r.status, 400, "PUT {p}");
        }
        assert_eq!(fs::read_to_string(ctx.run_dir().join("x")).unwrap(), "secret");
        let r = call(ctx, "PUT", "/api/file?path=notes/run.sh", json!({ "text": "x" }));
        assert_eq!(r.status, 400);
        assert!(!ctx.crew.join("notes/run.sh").exists());
    }

    #[test]
    fn raw_html_in_a_note_is_shown_as_text() {
        let html = render("hi <script>alert(1)</script>\n\n<img src=x onerror=alert(2)>\n", &[]);
        assert!(!html.contains("<script"), "{html}");
        assert!(!html.contains("<img"), "{html}");
        assert!(html.contains("&lt;script&gt;"), "{html}");
    }

    #[test]
    fn files_round_trip_with_wikilinks_and_backlinks() {
        let e = env();
        let ctx = &e.ctx;
        fs::write(ctx.crew.join("now.md"), "# Now\n").unwrap();
        fs::create_dir_all(ctx.run_dir()).unwrap();
        fs::write(ctx.run_dir().join("claims.json"), "{}").unwrap();

        let text = "# Plan\n\nSee [[NOW]] and [[nowhere]].\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n`[[now]]`\n";
        let put = ok(ctx, "PUT", "/api/file?path=notes%2Fplan.md", json!({ "text": text }));
        assert_eq!(put["path"], "notes/plan.md");
        assert_eq!(fs::read_to_string(ctx.crew.join("notes/plan.md")).unwrap(), text);

        let got = ok(ctx, "GET", "/api/file?path=notes/plan.md", Value::Null);
        assert_eq!(got["path"], "notes/plan.md");
        assert_eq!(got["text"], text);
        let html = got["html"].as_str().unwrap();
        assert!(
            html.contains(r##"<a href="#note=now.md" class="wikilink">NOW</a>"##),
            "{html}"
        );
        assert!(html.contains(r#"class="wikilink missing">nowhere</a>"#), "{html}");
        assert!(html.contains("<table>"), "{html}");
        assert!(html.contains("<code>[[now]]</code>"), "{html}");
        assert_eq!(got["backlinks"], json!([]));

        let now = ok(ctx, "GET", "/api/file?path=now.md", Value::Null);
        assert_eq!(now["backlinks"], json!(["notes/plan.md"]));

        let files = ok(ctx, "GET", "/api/files", Value::Null);
        assert_eq!(
            files,
            json!([
                { "path": "crew.toml", "dir": false },
                { "path": "notes", "dir": true },
                { "path": "notes/plan.md", "dir": false },
                { "path": "now.md", "dir": false },
            ])
        );
        assert_eq!(call(ctx, "GET", "/api/file?path=none.md", Value::Null).status, 404);
    }

    #[test]
    fn search_finds_lines_case_insensitively() {
        let e = env();
        let ctx = &e.ctx;
        fs::write(ctx.crew.join("now.md"), "# Now\nThe Gate is red\nall good\n").unwrap();
        fs::create_dir_all(ctx.run_dir()).unwrap();
        fs::write(ctx.run_dir().join("log.txt"), "gate gate gate\n").unwrap();
        let hits = ok(ctx, "GET", "/api/search?q=the+gate", Value::Null);
        assert_eq!(
            hits,
            json!([{ "path": "now.md", "line": 2, "text": "The Gate is red" }])
        );
        assert_eq!(call(ctx, "GET", "/api/search?q=", Value::Null).status, 400);
    }

    const DECISIONS: &str = "# Decision register\n\nIntro | with a pipe.\n\n\
        | # | Date | Decision | Asked by | Status | Links |\n\
        |---|---|---|---|---|---|\n\
        | D1 | 2026-11-28 | Use Rust \\| for the core | owner | proposed | PLAN.md |\n\
        | D2 | 2026-11-29 | Name it Crewhall |  owner  |  proposed  |  |\r\n\
        \nTrailing prose.\n";

    #[test]
    fn decisions_parse_and_confirm_changes_only_that_status() {
        let e = env();
        let ctx = &e.ctx;
        fs::write(ctx.crew.join("decisions.md"), DECISIONS).unwrap();
        let rows = ok(ctx, "GET", "/api/decisions", Value::Null);
        assert_eq!(
            rows,
            json!([
                { "id": "D1", "date": "2026-11-28", "decision": "Use Rust | for the core", "by": "owner",
                  "status": "proposed", "links": "PLAN.md" },
                { "id": "D2", "date": "2026-11-29", "decision": "Name it Crewhall", "by": "owner",
                  "status": "proposed", "links": "" },
            ])
        );
        ok(ctx, "POST", "/api/decisions/confirm", json!({ "id": "d2" }));
        let after = fs::read_to_string(ctx.crew.join("decisions.md")).unwrap();
        assert_eq!(
            after,
            DECISIONS.replace("|  owner  |  proposed  |", "|  owner  | confirmed |")
        );
        let r = call(ctx, "POST", "/api/decisions/confirm", json!({ "id": "D9" }));
        assert_eq!(r.status, 404);
        assert_eq!(fs::read_to_string(ctx.crew.join("decisions.md")).unwrap(), after);
    }

    #[test]
    fn report_owner_only_and_mode() {
        let e = env();
        let ctx = &e.ctx;
        add_worker(ctx, "Ava");
        let id = owner_only(ctx);
        let r = ok(ctx, "GET", "/api/report", Value::Null);
        assert_eq!(r, serde_json::to_value(crate::report::build(ctx).unwrap()).unwrap());
        assert_eq!(r["workers"][0]["id"], "ava");
        assert_eq!(r["waiting"][0]["kind"], "owner_only");

        ok(ctx, "POST", "/api/owner-only", json!({ "id": id, "done": true }));
        assert!(crate::report::build(ctx).unwrap().waiting.is_empty());
        let told = messages_for(ctx, "ava", true).unwrap();
        assert!(
            told[0].body.starts_with("The owner did it by hand"),
            "{:?}",
            told[0].body
        );

        let m = ok(ctx, "POST", "/api/mode", json!({ "mode": "auto" }));
        assert_eq!(m["mode"], "founder");
        assert_eq!(crate::report::load_settings(ctx).unwrap().mode, Mode::Founder);
        assert_eq!(call(ctx, "POST", "/api/mode", json!({ "mode": "maybe" })).status, 409);
        assert_eq!(call(ctx, "POST", "/api/mode", json!({})).status, 400);
    }

    #[test]
    fn inbox_lists_newest_first_and_sends_only_plain_kinds() {
        let e = env();
        let ctx = &e.ctx;
        add_worker(ctx, "Ava");
        for body in ["one", "two"] {
            let sent = ok(
                ctx,
                "POST",
                "/api/inbox/send",
                json!({ "from": "owner", "to": "Ava", "kind": "question", "body": body }),
            );
            assert!(sent["id"].is_string());
        }
        let list = ok(ctx, "GET", "/api/inbox?for=ava", Value::Null);
        let bodies: Vec<_> = list.as_array().unwrap().iter().map(|m| m["body"].clone()).collect();
        assert_eq!(bodies, vec![json!("two"), json!("one")]);
        let id = list[0]["id"].as_str().unwrap().to_string();
        ok(ctx, "POST", "/api/inbox/read", json!({ "id": id, "reader": "ava" }));
        assert_eq!(messages_for(ctx, "ava", true).unwrap().len(), 1);

        let forged = json!({ "from": "ava", "to": "owner", "kind": "owner_only", "body": "x" });
        assert_eq!(call(ctx, "POST", "/api/inbox/send", forged).status, 400);
        assert_eq!(call(ctx, "GET", "/api/inbox", Value::Null).status, 400);
    }

    #[test]
    fn brief_assign_and_unbuilt_panes() {
        let e = env();
        let ctx = &e.ctx;
        add_worker(ctx, "Dana");
        let b = ok(ctx, "POST", "/api/brief/new", json!({ "task": "R9", "slug": "demo" }));
        assert_eq!(b["path"], "briefs/r9-demo.md");
        let brief = "# R9: Demo\n\n## Why\nx\n\n## What to build (settled; do not redesign)\nx\n\n\
                     ## Rules\nx\n\n## Not in scope\nx\n\n## Tests first\nx\n\n## Done means\nx\n";
        ok(ctx, "PUT", "/api/file?path=briefs/r9-demo.md", json!({ "text": brief }));
        ok(
            ctx,
            "POST",
            "/api/assign",
            json!({ "task": "R9", "worker": "dana", "brief": "briefs/r9-demo.md" }),
        );
        let t = &core::load_tasks(ctx).unwrap().tasks[0];
        assert_eq!(t.brief, "crew/briefs/r9-demo.md");
        let r = call(ctx, "POST", "/api/accept", json!({ "task": "R9" }));
        assert_eq!(r.status, 409);
        assert!(json_of(&r)["error"].as_str().unwrap().contains("running"));
        let r = call(
            ctx,
            "POST",
            "/api/assign",
            json!({ "task": "R10", "worker": "dana", "brief": "../x.md" }),
        );
        assert_eq!(r.status, 400);

        assert_eq!(
            call(ctx, "GET", "/api/pane?worker=dana&lines=5", Value::Null).status,
            409
        );
        assert_eq!(
            call(ctx, "POST", "/api/say", json!({ "worker": "dana", "text": "hi" })).status,
            409
        );
        assert_eq!(call(ctx, "GET", "/api/nothing", Value::Null).status, 404);
    }

    #[test]
    fn crew_add_stores_the_worker_and_refuses_bad_input() {
        let e = env();
        let ctx = &e.ctx;
        let added = ok(
            ctx,
            "POST",
            "/api/crew/add",
            json!({ "name": "Ivy Lee", "cli": "codex", "model": "gpt-5", "effort": " ", "areas": ["src/x/**"] }),
        );
        assert_eq!(added, json!({ "ok": true }));
        ok(ctx, "POST", "/api/crew/add", json!({ "name": "Jo", "cli": "claude" }));
        let crew = core::load_crew(ctx).unwrap();
        assert_eq!(
            crew.workers[0],
            Worker {
                id: "ivy-lee".into(),
                name: "Ivy Lee".into(),
                areas: vec!["src/x/**".into()],
                cli: "codex".into(),
                model: Some("gpt-5".into()),
                effort: None,
            }
        );
        let r = ok(ctx, "GET", "/api/report", Value::Null);
        assert_eq!(r["workers"][0]["model"], "gpt-5");
        assert_eq!(r["workers"][1]["model"], Value::Null);
        assert_eq!(r["workers"][1]["areas"], json!([]));

        let dup = call(
            ctx,
            "POST",
            "/api/crew/add",
            json!({ "name": "ivy lee", "cli": "claude" }),
        );
        assert!(refused(&dup, 409).contains("already exists"));
        let vim = call(ctx, "POST", "/api/crew/add", json!({ "name": "Kay", "cli": "vim" }));
        assert!(refused(&vim, 409).contains("--cli"));
        refused(&call(ctx, "POST", "/api/crew/add", json!({ "name": "Kay" })), 400);
        refused(&call(ctx, "POST", "/api/crew/add", json!({ "cli": "claude" })), 400);
        assert_eq!(core::load_crew(ctx).unwrap().workers.len(), 2);
    }

    /// Worker Eve with task R5 running in a worktree folder.
    fn eve(e: &crate::core::testing::Env) {
        add_worker(&e.ctx, "Eve");
        let wt = e.ctx.worktrees_dir().join("eve-r5");
        fs::create_dir_all(&wt).unwrap();
        core::update_tasks(&e.ctx, |t| {
            t.tasks.push(Task {
                id: "R5".into(),
                title: "x".into(),
                worker: "eve".into(),
                branch: "feat/r5-x".into(),
                worktree: wt.to_string_lossy().into_owned(),
                brief: "crew/briefs/r5-x.md".into(),
                state: TaskState::Running,
                sha: None,
                created: crate::ctx::now(),
                updated: crate::ctx::now(),
            });
            Ok(())
        })
        .unwrap();
    }

    fn eve_in_tmux(ctx: &Ctx) {
        let s = Sessions {
            sessions: vec![SessionRecord {
                worker: "eve".into(),
                tmux_target: Some("crewhall:eve".into()),
                cli: "claude".into(),
                worktree: "/tmp/wt".into(),
                task: Some("R5".into()),
                session_id: None,
                transcript: None,
                started: crate::ctx::now(),
            }],
        };
        store::write_json(&ctx.run_dir().join("sessions.json"), &s).unwrap();
    }

    #[test]
    fn launch_starts_a_session_and_refuses_bad_input() {
        let e = env();
        let ctx = &e.ctx;
        eve(&e);
        let f = fake(&e, &[READY]);
        let t = &f.tools(true);
        refused(&call_with(ctx, t, "POST", "/api/launch", json!({})), 400);
        let nobody = call_with(ctx, t, "POST", "/api/launch", json!({ "worker": "nobody" }));
        assert!(refused(&nobody, 409).contains("no worker nobody"));
        let r9 = call_with(ctx, t, "POST", "/api/launch", json!({ "worker": "eve", "task": "R9" }));
        assert!(refused(&r9, 409).contains("no task R9"));
        assert!(f.calls().is_empty(), "refused before any tmux call");

        let r = ok_with(ctx, t, "POST", "/api/launch", json!({ "worker": "eve", "task": "r5" }));
        assert_eq!(r, json!({ "ok": true }));
        assert!(f.calls().iter().any(|c| c[0] == "new-session"));
        assert_eq!(f.keys().last().map(String::as_str), Some("Enter"));
        let report = ok(ctx, "GET", "/api/report", Value::Null);
        assert_eq!(report["workers"][0]["session"], "crewhall:eve");

        let again = call_with(ctx, t, "POST", "/api/launch", json!({ "worker": "eve" }));
        assert!(refused(&again, 409).contains("already has a session"));
    }

    #[test]
    fn permission_is_answered_only_on_a_dialog() {
        let e = env();
        let ctx = &e.ctx;
        eve(&e);
        eve_in_tmux(ctx);
        let f = fake(&e, &[DIALOG, DIALOG, READY]);
        let t = &f.tools(true);
        refused(
            &call_with(ctx, t, "POST", "/api/permission", json!({ "worker": "eve" })),
            400,
        );
        let yes = json!({ "worker": "eve", "allow": "yes" });
        refused(&call_with(ctx, t, "POST", "/api/permission", yes), 400);
        assert!(f.calls().is_empty());

        let r = ok_with(
            ctx,
            t,
            "POST",
            "/api/permission",
            json!({ "worker": "Eve", "allow": true }),
        );
        assert_eq!(r, json!({ "ok": true }));
        assert_eq!(f.keys(), vec!["1"]);

        // The screen now shows the input line: nothing to answer, no key sent.
        let deny = call_with(
            ctx,
            t,
            "POST",
            "/api/permission",
            json!({ "worker": "eve", "allow": false }),
        );
        assert!(refused(&deny, 409).contains("no permission dialog"));
        assert_eq!(f.keys(), vec!["1"]);
    }

    #[test]
    fn stop_closes_the_window_and_refuses_without_a_session() {
        let e = env();
        let ctx = &e.ctx;
        eve(&e);
        eve_in_tmux(ctx);
        let f = fake(&e, &[]);
        f.touch("alive", "claude\n");
        let t = &f.tools(true);
        refused(&call_with(ctx, t, "POST", "/api/stop", json!({})), 400);

        let r = ok_with(ctx, t, "POST", "/api/stop", json!({ "worker": "eve" }));
        assert_eq!(r, json!({ "ok": true }));
        let kills: Vec<_> = f.calls().into_iter().filter(|c| c[0] == "kill-window").collect();
        assert_eq!(kills, vec![vec!["kill-window", "-t", "=crewhall:=eve"]]);
        let report = ok(ctx, "GET", "/api/report", Value::Null);
        assert_eq!(report["workers"][0]["session"], Value::Null);

        let again = call_with(ctx, t, "POST", "/api/stop", json!({ "worker": "eve" }));
        assert!(refused(&again, 409).contains("no session"));
    }

    #[test]
    fn a_red_gate_is_a_result_and_no_gate_is_an_error() {
        let e = env();
        let ctx = &e.ctx;
        let r = call(ctx, "POST", "/api/gate", json!({ "tasks": [] }));
        assert_eq!(r.status, 409, "{}", String::from_utf8_lossy(&r.body));
        assert_eq!(call(ctx, "POST", "/api/merge", Value::Null).status, 409);

        fs::write(ctx.gate_file(), "[[step]]\nname = \"fails\"\nrun = \"false\"\n").unwrap();
        crate::git::run(&ctx.root, &["branch", "feat/r1-x"]).unwrap();
        core::update_tasks(ctx, |t| {
            t.tasks.push(crate::model::Task {
                id: "R1".into(),
                title: "x".into(),
                worker: "ava".into(),
                branch: "feat/r1-x".into(),
                worktree: "/nowhere".into(),
                brief: "crew/briefs/r1-x.md".into(),
                state: crate::model::TaskState::Accepted,
                sha: None,
                created: crate::ctx::now(),
                updated: crate::ctx::now(),
            });
            Ok(())
        })
        .unwrap();
        let g = ok(ctx, "POST", "/api/gate", json!({ "tasks": ["R1"] }));
        assert_eq!(g["green"], false);
        assert_eq!(g["steps"][0]["name"], "fails");
        assert_eq!(g["tips"][0]["task"], "R1");
        let r = call(ctx, "POST", "/api/merge", Value::Null);
        assert_eq!(r.status, 409);
        assert!(json_of(&r)["error"].as_str().unwrap().contains("not green"));
    }

    #[test]
    fn serve_answers_on_a_socket() {
        use std::io::{Read, Write};
        use std::net::TcpStream;
        let e = env();
        // Bound here and handed over, so no other test can take the port between choosing and binding it.
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let port = server.server_addr().to_ip().unwrap().port();
        let ctx = e.ctx.clone();
        std::thread::spawn(move || serve_on(&ctx, &server, port));
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        // HTTP/1.0 keeps the body unchunked whatever the page's size, so it compares byte for byte.
        let request = format!("GET / HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\n\r\n");
        s.write_all(request.as_bytes()).unwrap();
        let mut got = String::new();
        s.read_to_string(&mut got).unwrap();
        assert!(got.starts_with("HTTP/1.0 200"), "{got}");
        assert!(got.to_lowercase().contains("content-type: text/html"), "{got}");
        assert!(got.ends_with(INDEX_HTML), "{got}");
    }

    #[test]
    fn the_page_files_have_their_types() {
        let e = env();
        for (url, ct, body) in [
            ("/", "text/html; charset=utf-8", INDEX_HTML),
            ("/app.css", "text/css; charset=utf-8", APP_CSS),
            ("/app.js", "text/javascript; charset=utf-8", APP_JS),
        ] {
            let r = call(&e.ctx, "GET", url, Value::Null);
            assert_eq!((r.status, r.content_type), (200, ct), "{url}");
            assert_eq!(r.body, body.as_bytes(), "{url}");
        }
    }

    #[test]
    fn the_conductor_feed_waits_for_conductor_json_then_reads_only_new_entries() {
        let e = env();
        let ctx = &e.ctx;
        let none = ok(ctx, "GET", "/api/conductor?after=0", Value::Null);
        assert_eq!(
            none,
            json!({ "entries": [], "note": "the conductor has not started yet" })
        );

        let line = |kind: &str, text: &str, at: &str| {
            format!(
                "{}\n",
                json!({ "type": kind, "message": { "content": [{ "type": "text", "text": text }] }, "timestamp": at })
            )
        };
        let path = ctx.root.parent().unwrap().join("s1.jsonl");
        fs::write(&path, line("user", "Build the settings page", "2026-11-29T05:00:00Z")).unwrap();
        let conductor = json!({ "session_id": "s1", "transcript": path, "updated": "2026-11-29T05:00:00Z" });
        store::write_json(&ctx.run_dir().join("conductor.json"), &conductor).unwrap();

        let first = ok(ctx, "GET", "/api/conductor", Value::Null);
        assert_eq!(
            first["entries"],
            json!([{ "at": "2026-11-29T05:00:00Z", "who": "owner", "text": "Build the settings page" }])
        );
        assert_eq!(first["session"], "s1");
        assert_eq!(first["reset"], false);
        let next = first["next"].as_u64().unwrap();
        assert_eq!(next, fs::metadata(&path).unwrap().len());

        let more = line("assistant", "Set token=abc123 for the bot", "2026-11-29T05:00:05Z");
        fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(more.as_bytes())
            .unwrap();
        let second = ok(ctx, "GET", &format!("/api/conductor?after={next}"), Value::Null);
        assert_eq!(
            second["entries"],
            json!([{ "at": "2026-11-29T05:00:05Z", "who": "conductor", "text": "Set token=••• for the bot" }])
        );
        let at_end = ok(
            ctx,
            "GET",
            &format!("/api/conductor?after={}", second["next"]),
            Value::Null,
        );
        assert_eq!(at_end["entries"], json!([]));

        refused(&call(ctx, "GET", "/api/conductor?after=soon", Value::Null), 400);

        // A hook event without a session id still names the transcript.
        let no_id = json!({ "session_id": null, "transcript": path, "updated": "2026-11-29T05:01:00Z" });
        store::write_json(&ctx.run_dir().join("conductor.json"), &no_id).unwrap();
        let r = ok(ctx, "GET", "/api/conductor", Value::Null);
        assert_eq!(r["entries"].as_array().unwrap().len(), 2);
        assert_eq!(r["session"], Value::Null);
    }
}
