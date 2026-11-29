// A stand-in for `crewhall notepad` (R8): serves the three page files and canned API JSON shaped exactly as
// src/web.rs, src/report.rs and src/model.rs serialise it (bodies, `{ ok: true }`, 400/404/409 with `{ error }`). Every POST and PUT is recorded for the tests.
// Test-only routes: GET /__posts (the record), POST /__reset { gate: "red"|"green", frozen: bool, mode, conductor: false },
// POST /__conductor { entries, session } (new transcript entries; a new session starts the list again).
import http from 'node:http';
import { readFile } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import path from 'node:path';

const WEB = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const PAGES = { '/': ['index.html', 'text/html; charset=utf-8'], '/app.css': ['app.css', 'text/css; charset=utf-8'], '/app.js': ['app.js', 'text/javascript; charset=utf-8'] };
const BASE = '4289233c07420cdec8927e56a447545147e7786a';

function step(name, run, exit_code, duration_ms) {
  return { name, run, exit_code, passed: exit_code === 0, duration_ms, log: `crew/.run/gates/g1/${name}.log` };
}

function gateResult(green, tasks) {
  const tips = tasks.map((t) => ({ task: t.id, branch: t.branch, sha: t.sha }));
  return {
    id: '20261129T050500', started: '2026-11-29T05:05:00Z', finished: '2026-11-29T05:07:12Z', base: BASE, tips,
    merged: '7f3c2a19be0d44e1a6c5f0b2d9e8a7c6b5d4e3f2',
    steps: [
      step('fmt', 'cargo fmt --check', 0, 1210),
      step('clippy', 'cargo clippy --all-targets -- -D warnings', 0, 21400),
      green ? step('tests', 'cargo test --quiet', 0, 48210) : step('tests', 'cargo test --quiet', 101, 48210),
      green ? step('e2e', './scripts/e2e.sh', 0, 9300) : step('e2e', './scripts/e2e.sh', null, 0),
    ],
    green,
  };
}

const TEXTS = {
  'briefs/r8-web-backend.md': '# R8: the local web server\n\nOwner: Jack. Serves the console over the crew files.\n',
  'briefs/r9-console-ui.md': '# R9: the console\n\nOwner: Kate. The page from the founder\'s design. See [[now]].\n',
  'decisions.md': '# Decision register\n\n- D1 The founder\'s design is the reference.\n- D10 Small jobs go to a subagent.\n',
  'now.md': '# Now\n\nWave two is running. See [[decisions]] and [[r9-console-ui]].\n\n- A [[ghost]] note does not exist yet.\n',
  'protocol.md': '# Worker protocol\n\nRead this and your brief before you start.\n',
  'tracker.md': '# Tracker\n\nRendered from tasks.json.\n',
};

function fresh(opts = {}) {
  const tasks = [
    { id: 'R3', title: 'Init, crew list, brief template and lint', worker: 'cole', branch: 'feat/r3-init', brief: 'crew/briefs/r3-init.md', state: 'merged', sha: '0a1b2c3d4e5f60718293a4b5c6d7e8f901234567', updated: '2026-11-29T03:40:00Z' },
    { id: 'R4', title: 'Assign, hand-over, review, inbox, status', worker: 'dana', branch: 'feat/r4-tasks', brief: 'crew/briefs/r4-tasks.md', state: 'sent_back', sha: null, updated: '2026-11-29T04:30:00Z' },
    { id: 'R5', title: 'Launch workers in tmux windows', worker: 'ava', branch: 'feat/r5-launch', brief: 'crew/briefs/r5-launch.md', state: 'running', sha: null, updated: '2026-11-29T04:58:00Z' },
    { id: 'R6', title: 'Notes and the tick', worker: 'kate', branch: 'feat/r6-notes', brief: 'crew/briefs/r6-notes.md', state: 'accepted', sha: '5e21a90cd4b3a2f1e0d9c8b7a6f5e4d3c2b1a098', updated: '2026-11-29T04:50:00Z' },
    { id: 'R7', title: 'Telegram bot', worker: 'ben', branch: 'feat/r7-telegram', brief: 'crew/briefs/r7-telegram.md', state: 'running', sha: null, updated: '2026-11-29T05:00:00Z' },
    { id: 'R8', title: 'Local web server', worker: 'jack', branch: 'feat/r8-web', brief: 'crew/briefs/r8-web.md', state: 'handed_over', sha: 'b81f04c2e7a1d3f5b9c0e2a4f6d8b1c3e5a7f9d0', updated: '2026-11-29T05:02:00Z' },
  ];
  // context_pct 50 / 80 / 95 cover the meter's plain, amber and red bands (R14).
  const crew = [
    { id: 'ava', name: 'Ava', cli: 'claude', model: 'opus', effort: 'high', areas: ['src/launch.rs'], context_pct: 50, session: 'crewhall:ava', task_started: '2026-11-29T04:58:55Z', state: 'busy', since: '2026-11-29T04:58:00Z' },
    { id: 'ben', name: 'Ben', cli: 'codex', model: null, effort: null, areas: ['src/telegram.rs'], context_pct: 80, session: 'crewhall:ben', task_started: '2026-11-29T05:00:00Z', state: 'waiting', since: '2026-11-29T05:06:00Z' },
    { id: 'jack', name: 'Jack', cli: 'claude', model: 'sonnet', effort: null, areas: ['src/web.rs'], context_pct: 95, session: 'background', task_started: '2026-11-29T03:06:00Z', state: 'idle', since: '2026-11-29T05:02:00Z' },
    { id: 'kate', name: 'Kate', cli: 'gemini', model: null, effort: null, areas: ['web/**'], context_pct: null, session: null, task_started: '2026-11-29T04:20:00Z', state: 'limit', since: '2026-11-29T04:40:00Z' },
    { id: 'dana', name: 'Dana', cli: 'aider', model: null, effort: null, areas: [], context_pct: null, session: null, task_started: '2026-11-29T04:00:00Z', state: 'stopped', since: '2026-11-29T04:31:00Z' },
  ];
  const msg = (id, from, to, kind, task, body, extra = {}) => ({ id, from, to, kind, ...(task ? { task } : {}), body, created: `2026-11-29T${id.slice(9, 11)}:${id.slice(11, 13)}:00Z`, read_by: [], ...extra });
  const messages = [
    msg('20261129T045000-01', 'owner', 'conductor', 'note', null, 'Build the console from the founder\'s design.', { read_by: ['conductor'] }),
    msg('20261129T045500-01', 'conductor', 'jack', 'assign', 'R8', 'Brief: crew/briefs/r8-web-backend.md'),
    msg('20261129T045600-01', 'conductor', 'owner', 'note', null, 'Wave two started: R5 to R8 assigned.', { read_by: ['owner'] }),
    msg('20261129T050200-01', 'jack', 'conductor', 'handover', 'R8', 'R8 verified at b81f04c2e7a1d3f5b9c0e2a4f6d8b1c3e5a7f9d0', {
      handover: {
        sha: 'b81f04c2e7a1d3f5b9c0e2a4f6d8b1c3e5a7f9d0',
        what: 'notepad serves the page and the JSON API on 127.0.0.1 only; handle() is plain data.',
        ran: 'cargo test web:: 14 passed, 0 failed · gate.sh exit 0',
        not_run: 'A real browser against the server (R9 owns the page)',
        found: 'launch::capture is not built yet; /api/pane returns 409 until R5 lands',
        shared: 'report::build, report::set_mode, store::write_atomic',
        screens: 'None: server only',
      },
    }),
    msg('20261129T050600-01', 'ben', 'conductor', 'question', 'R7', 'Should the bot answer in Banglish or English?'),
    msg('20261129T050800-01', 'ava', 'owner', 'owner_only', 'R5', 'Asked to run rm -rf target/: deleting files or data\nBlocked by the hook.'),
    msg('20261129T050900-01', 'conductor', 'owner', 'alert', null, 'Kate reached the usage limit for today.'),
  ];
  // The conductor's transcript as GET /api/conductor serves it, secrets already masked by the server.
  const conversation = [
    { at: '2026-11-29T05:00:00Z', who: 'owner', text: '/crewhall:start settings page banao, dark mode soho' },
    { at: '2026-11-29T05:00:20Z', who: 'conductor', text: 'Conductor on. crew/ is ready; the gate runs build, test and lint.' },
    { at: '2026-11-29T05:01:00Z', who: 'tool', text: 'tool: Bash crewhall launch ava' },
    { at: '2026-11-29T05:01:30Z', who: 'conductor', text: 'The bot is set up with TELEGRAM_TOKEN=•••' },
    { at: '2026-11-29T05:02:00Z', who: 'owner', text: 'ok, R3 accept koro <b>now</b>' },
  ];
  return {
    mode: opts.mode || 'ask', tasks, crew, messages, texts: { ...TEXTS }, posts: [],
    conductor: opts.conductor === false ? null : { session: 's1', entries: conversation },
    gate: gateResult(opts.gate === 'green', tasks.filter((t) => t.state === 'accepted')),
    frozen: opts.frozen ? { since: '2026-11-29T05:07:30Z', reason: 'cargo test failed on main', sha: BASE } : null,
    decisions: [
      { id: 'D1', date: '2026-11-29', decision: 'The founder\'s Conclave Console design is the UI reference.', by: 'founder', status: 'confirmed', links: '[design](https://claude.ai/artifact/7ameW7vDz5SKa4JMiNX2gi)' },
      { id: 'D2', date: '2026-11-29', decision: 'Two modes, chosen by the owner: Ask me and Conductor decides.', by: 'founder', status: 'confirmed (the default is proposed)', links: 'D3' },
      { id: 'D10', date: '2026-11-29', decision: 'Small jobs go to a subagent on a cheaper model; bigger ones to a worker with a brief.', by: 'conductor', status: 'proposed', links: 'D5' },
    ],
  };
}

let S = fresh();

const unread = (reader) => S.messages.filter((m) => (m.to === reader || m.to === 'all') && !m.read_by.includes(reader));

function report() {
  const ask = S.mode === 'ask';
  const waiting = [];
  const workers = S.crew.map((w) => {
    if (ask && w.state === 'waiting') waiting.push({ kind: 'waiting', from: w.id, task: null, text: `${w.name} is waiting for a permission or an answer`, message: null });
    const tasks = S.tasks.filter((t) => t.worker === w.id && t.state !== 'merged');
    return {
      id: w.id, name: w.name, cli: w.cli, model: w.model, effort: w.effort, areas: w.areas, state: w.state, since: w.since,
      context_pct: w.context_pct, session: w.session, task_started: tasks.length ? w.task_started : null, tasks, unread: unread(w.id).length,
    };
  });
  const cond = unread('conductor');
  const owner = unread('owner');
  const KIND = { owner_only: 'owner_only', alert: 'alert', handover: ask && 'handover', question: ask && 'question', proposal: ask && 'proposal' };
  for (const m of [...cond, ...owner]) {
    const kind = KIND[m.kind];
    if (kind) waiting.push({ kind, from: m.from, task: m.task ?? null, text: m.body.split('\n')[0], message: m.id });
  }
  return {
    settings: { mode: S.mode, language: 'en', daily_token_budget: null, worker_token_budget: null, context_refresh_pct: 90, specialist_every_days: 1, min_free_disk_gb: 5, tmux_session: 'crewhall', telegram: false },
    workers, tasks: S.tasks, conductor_context_pct: 38, conductor_unread: cond.length, owner_unread: owner.length, waiting, last_gate: S.gate, frozen: S.frozen,
  };
}

function stem(p) { return path.basename(p).replace(/\.[^.]+$/, '').toLowerCase(); }
function byStem(name) { return Object.keys(S.texts).sort().find((p) => stem(p) === name.toLowerCase()); }
function escHtml(s) { return s.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;'); }
function toHtml(text) {
  const inline = (s) => escHtml(s).replace(/\[\[([^\]]+)\]\]/g, (_, n) => {
    const hit = byStem(n);
    return hit ? `<a href="#note=${hit}" class="wikilink">${n}</a>` : `<a href="#note=${n}.md" class="wikilink missing">${n}</a>`;
  });
  return text.split('\n').filter((l) => l.trim()).map((l) => {
    if (l.startsWith('# ')) return `<h1>${inline(l.slice(2))}</h1>`;
    if (l.startsWith('## ')) return `<h2>${inline(l.slice(3))}</h2>`;
    if (l.startsWith('- ')) return `<ul><li>${inline(l.slice(2))}</li></ul>`;
    return `<p>${inline(l)}</p>`;
  }).join('\n');
}
function fileView(p) {
  const s = stem(p);
  const backlinks = Object.keys(S.texts).sort().filter((o) => o !== p && new RegExp(`\\[\\[${s}\\]\\]`, 'i').test(S.texts[o]));
  return { path: p, text: S.texts[p], html: toHtml(S.texts[p]), backlinks };
}
function files() {
  const out = new Map();
  for (const p of Object.keys(S.texts)) {
    const parts = p.split('/');
    for (let i = 1; i < parts.length; i++) out.set(parts.slice(0, i).join('/'), true);
    out.set(p, false);
  }
  return [...out].sort((a, b) => a[0].localeCompare(b[0])).map(([p, dir]) => ({ path: p, dir }));
}

const PANES = {
  ava: '● Building the launch command for tmux windows.\n  ⎿ Ran 2 shell commands\n✓ cargo test launch:: 9 passed\n● Writing the hand-over.',
  ben: '● The bot answers the owner only.\n! Bash(cargo add teloxide)\nDo you want to proceed?\n❯ 1. Yes\n  2. No',
  jack: '✓ R8 verified at b81f04c2e. Hand-over sent to the conductor.',
};

function send(res, code, data) {
  res.writeHead(code, { 'Content-Type': 'application/json' });
  res.end(JSON.stringify(data));
}

async function body(req) {
  let raw = '';
  for await (const chunk of req) raw += chunk;
  try { return raw ? JSON.parse(raw) : null; } catch { return raw; }
}

const server = http.createServer(async (req, res) => {
  const url = new URL(req.url, 'http://x');
  const p = url.pathname;
  const q = (k) => url.searchParams.get(k) ?? '';
  if (req.method === 'GET' && PAGES[p]) {
    const [file, type] = PAGES[p];
    res.writeHead(200, { 'Content-Type': type });
    return res.end(await readFile(path.join(WEB, file)));
  }
  if (p === '/__posts') return send(res, 200, S.posts);
  if (p === '/__reset') { S = fresh((await body(req)) || {}); return send(res, 200, { ok: true }); }
  if (p === '/__conductor') {
    const b = (await body(req)) || {};
    if (!S.conductor || (b.session && b.session !== S.conductor.session)) S.conductor = { session: b.session || 's1', entries: [] };
    S.conductor.entries.push(...(b.entries || []));
    return send(res, 200, { ok: true });
  }

  const b = req.method === 'GET' ? null : await body(req);
  if (req.method !== 'GET') {
    S.posts.push({ method: req.method, path: p, query: url.search, crewhall: req.headers['x-crewhall'] ?? null, body: b });
    if (req.headers['x-crewhall'] !== '1') return send(res, 403, { error: 'missing X-Crewhall header' });
  }
  const route = `${req.method} ${p}`;
  switch (route) {
    case 'GET /api/report': return send(res, 200, report());
    case 'GET /api/files': return send(res, 200, files());
    case 'GET /api/file': return S.texts[q('path')] === undefined ? send(res, 404, { error: `no file ${q('path')}` }) : send(res, 200, fileView(q('path')));
    case 'PUT /api/file': S.texts[q('path')] = b.text; return send(res, 200, { path: q('path') });
    case 'GET /api/search': {
      const needle = q('q').toLowerCase();
      if (!needle) return send(res, 400, { error: 'missing query parameter q' });
      const hits = [];
      for (const f of Object.keys(S.texts).sort()) S.texts[f].split('\n').forEach((t, i) => { if (needle && t.toLowerCase().includes(needle)) hits.push({ path: f, line: i + 1, text: t }); });
      return send(res, 200, hits.slice(0, 200));
    }
    case 'GET /api/decisions': return send(res, 200, S.decisions);
    case 'POST /api/decisions/confirm': {
      const d = S.decisions.find((x) => x.id === b.id);
      if (!d) return send(res, 404, { error: `no decision ${b.id}` });
      d.status = 'confirmed';
      return send(res, 200, { ok: true });
    }
    case 'GET /api/inbox': {
      const r = q('for');
      return send(res, 200, S.messages.filter((m) => m.to === r || m.to === 'all').slice().reverse());
    }
    case 'POST /api/inbox/read': {
      const m = S.messages.find((x) => x.id === b.id);
      if (m && !m.read_by.includes(b.reader)) m.read_by.push(b.reader);
      return send(res, 200, m);
    }
    case 'POST /api/inbox/send': {
      const id = `20261129T0510${String(S.messages.length).padStart(2, '0')}-01`;
      S.messages.push({ id, from: b.from, to: b.to, kind: b.kind, ...(b.task ? { task: b.task } : {}), body: b.body, created: '2026-11-29T05:10:00Z', read_by: [] });
      return send(res, 200, { id });
    }
    case 'POST /api/owner-only': {
      const m = S.messages.find((x) => x.id === b.id);
      if (!m) return send(res, 404, { error: `no message ${b.id}` });
      m.read_by.push('owner', 'conductor');
      return send(res, 200, { ok: true });
    }
    case 'POST /api/accept':
    case 'POST /api/send-back': {
      const t = S.tasks.find((x) => x.id === b.task);
      if (!t) return send(res, 404, { error: `no task ${b.task}` });
      t.state = p === '/api/accept' ? 'accepted' : 'sent_back';
      S.messages.filter((m) => m.kind === 'handover' && m.task === t.id).forEach((m) => m.read_by.push('conductor'));
      return send(res, 200, { ok: true });
    }
    case 'POST /api/gate':
      if (!(b.tasks || []).length) return send(res, 409, { error: 'no accepted task to gate' });
      S.gate = gateResult(true, S.tasks.filter((t) => (b.tasks || []).includes(t.id)));
      return send(res, 200, S.gate);
    case 'POST /api/merge':
      if (!S.gate || !S.gate.green || S.frozen) return send(res, 409, { error: 'the gate is not green' });
      S.tasks.forEach((t) => { if (S.gate.tips.some((x) => x.task === t.id)) t.state = 'merged'; });
      return send(res, 200, { ok: true });
    case 'POST /api/mode':
      if (!['ask', 'founder', 'auto'].includes(b.mode)) return send(res, 400, { error: 'mode must be ask or founder' });
      S.mode = b.mode;
      return send(res, 200, { mode: S.mode });
    case 'GET /api/conductor': {
      // An entry's index stands in for the transcript's byte offset.
      if (!S.conductor) return send(res, 200, { entries: [], note: 'the conductor has not started yet' });
      const after = Number(q('after') || 0);
      if (!Number.isInteger(after) || after < 0) return send(res, 400, { error: `after must be a byte offset, not ${JSON.stringify(q('after'))}` });
      const { entries, session } = S.conductor;
      const reset = after > entries.length;
      return send(res, 200, { entries: entries.slice(reset ? 0 : after), next: entries.length, reset, session });
    }
    case 'GET /api/pane':
      return PANES[q('worker')] ? send(res, 200, { text: PANES[q('worker')] }) : send(res, 409, { error: `${q('worker')} has no live session` });
    case 'POST /api/say': return PANES[b.worker] ? send(res, 200, { ok: true }) : send(res, 409, { error: `${b.worker} has no live session` });
    case 'POST /api/permission': {
      const w = S.crew.find((x) => x.id === b.worker);
      if (!w || typeof b.allow !== 'boolean') return send(res, 400, { error: 'permission needs { worker, allow }' });
      if (w.session === 'background') return send(res, 409, { error: `${w.name} runs in the background: answer it with claude attach` });
      if (w.state !== 'waiting' || !w.session) return send(res, 409, { error: `${w.name} shows no permission dialog` });
      w.state = b.allow ? 'busy' : 'idle';
      return send(res, 200, { ok: true });
    }
    case 'POST /api/crew/add': {
      // As main answers: a missing field is bad input (400); crew::add refusing the CLI is a refusal (409).
      if (typeof b.name !== 'string' || typeof b.cli !== 'string') return send(res, 400, { error: 'crew add needs { name, cli }' });
      const id = b.name.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-+|-+$/g, '');
      if (!id) return send(res, 409, { error: `a worker name needs a letter or digit: ${JSON.stringify(b.name)}` });
      if (!['claude', 'codex', 'gemini', 'aider'].includes(b.cli)) return send(res, 409, { error: `--cli must be one of claude, codex, gemini, aider: ${JSON.stringify(b.cli)}` });
      if (S.crew.some((x) => x.id === id)) return send(res, 409, { error: `a worker ${id} already exists` });
      S.crew.push({ id, name: b.name, cli: b.cli, model: b.model ?? null, effort: b.effort ?? null, areas: b.areas || [], context_pct: null, session: null, task_started: null, state: 'unknown', since: null });
      return send(res, 200, { ok: true });
    }
    case 'POST /api/launch':
    case 'POST /api/stop': {
      const w = S.crew.find((x) => x.id === b.worker);
      if (!w) return send(res, 400, { error: `no worker ${b.worker}` });
      const launch = p === '/api/launch';
      // The refusals in launch::launch_with's order: the CLI, the open task, a session already running.
      if (launch && w.cli !== 'claude') return send(res, 409, { error: `${w.name} runs ${w.cli}: start it with \`crewhall run ${w.id} -- <command>\`` });
      const open = S.tasks.filter((t) => t.worker === w.id && (t.state === 'running' || t.state === 'sent_back'));
      if (launch && open.length !== 1) return send(res, 409, { error: open.length ? `${w.name} has several open tasks (${open.map((t) => t.id).join(', ')}): pass --task` : `${w.name} has no open task: assign one first` });
      if (launch === !!w.session) return send(res, 409, { error: `${w.name} ${launch ? 'already has a' : 'has no'} session` });
      Object.assign(w, launch ? { session: `crewhall:${w.id}`, state: 'idle' } : { session: null, state: 'stopped' });
      return send(res, 200, { ok: true });
    }
    default: return send(res, 404, { error: `no route ${route}` });
  }
});

server.listen(Number(process.argv[2] || 7431), '127.0.0.1');
