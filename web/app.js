// Crewhall console: the conductor and notepad page over the `crewhall notepad` API (R8). Plain ES2020, no build.
'use strict';
(() => {
  const $ = (id) => document.getElementById(id);
  const esc = (v) => String(v ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c]);
  const short = (sha) => (sha || '').slice(0, 9);
  const clock = (iso) => {
    const d = new Date(iso);
    return isNaN(d) ? '' : `${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`;
  };

  const TITLES = { conductor: 'Conductor', workers: 'Workers', notes: 'Notes', decisions: 'Decisions', tracker: 'Tracker', inbox: 'Inbox' };
  const MISSING = 'Not stated';
  const S = {
    tab: 'conductor', report: null, feed: [], review: null, looked: false, sendingBack: false, reason: '', gateRunning: false,
    zoom: null, focus: null, drafts: {}, panes: {}, spawnCli: 'claude',
    files: [], note: null, dirty: false, hits: null,
    decisions: [], reader: 'owner', inbox: [],
    conv: { after: 0, session: null, polling: false },
  };
  // The conductor decides: "founder", or "auto" as older settings files still say.
  const founderMode = (mode) => mode === 'founder' || mode === 'auto';
  const founder = () => !!S.report && founderMode(S.report.settings.mode);

  // ---------- API ----------
  async function api(method, path, body) {
    const opt = { method, headers: {} };
    if (method !== 'GET') opt.headers['X-Crewhall'] = '1';
    if (body !== undefined) {
      opt.headers['Content-Type'] = 'application/json';
      opt.body = JSON.stringify(body);
    }
    const r = await fetch(path, opt);
    let data = null;
    try { data = await r.json(); } catch { /* an empty body */ }
    if (!r.ok) throw Object.assign(new Error((data && data.error) || `${r.status} ${r.statusText}`), { status: r.status });
    return data;
  }
  const get = (path) => api('GET', path);
  const post = (path, body) => api('POST', path, body ?? {});

  let toastTimer;
  function toast(text) {
    const t = $('toast');
    t.innerHTML = `<span class="c-gold" aria-hidden="true">◆</span>${esc(text)}`;
    t.hidden = false;
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => { t.hidden = true; }, 2600);
  }
  // Run an action; report its error instead of throwing.
  async function act(fn, done) {
    try {
      await fn();
      if (done) toast(done);
    } catch (e) {
      toast(e.message);
    }
  }

  // Replace a region only when its markup changed, and keep keyboard focus on the same control.
  function setHTML(el, html) {
    if (el._html === html) return false;
    const a = document.activeElement;
    const key = a && el.contains(a) ? a.dataset.key : null;
    el.innerHTML = html;
    el._html = html;
    if (key) { const again = el.querySelector(`[data-key="${CSS.escape(key)}"]`); if (again) again.focus(); }
    return true;
  }

  // ---------- shared views ----------
  const workers = () => (S.report ? S.report.workers : []);
  const tasks = () => (S.report ? S.report.tasks : []);
  const workerIndex = (id) => workers().findIndex((w) => w.id === id);
  function nameOf(id) {
    if (id === 'owner') return 'You';
    if (id === 'conductor') return 'Conductor';
    if (id === 'all') return 'everyone';
    const w = workers()[workerIndex(id)];
    return w ? w.name : id;
  }
  function colorOf(id) {
    if (id === 'conductor') return 'c-gold';
    const i = workerIndex(id);
    return i < 0 ? '' : `c-a${(i % 8) + 1}`;
  }
  const openTask = (w) => w.tasks.find((t) => t.state !== 'merged') || null;
  function stateOf(w) {
    const t = openTask(w);
    if (w.state === 'busy') return { cls: 's-working', label: 'working', badge: '', rank: 2 };
    if (w.state === 'waiting') return { cls: 's-waiting', label: 'needs you', badge: 'b-waiting', rank: 0 };
    if (w.state === 'limit') return { cls: 's-error', label: 'usage limit', badge: 'b-error', rank: 1 };
    if (t && t.state === 'handed_over') return { cls: 's-done', label: 'hand-over ready', badge: 'b-review', rank: 3 };
    return { cls: 's-idle', label: w.state, badge: '', rank: 4 };
  }
  const badge = (st) => `<span class="badge ${st.badge}"><span class="dot ${st.cls}"></span>${esc(st.label)}</span>`;
  const cliTag = (cli) => `<span class="cli ${cli === 'claude' ? 'claude' : ''}">${esc(cli)}</span>`;
  // The model and effort the worker was added with; "default" when its CLI picks the model.
  const modelOf = (w) => [w.model || 'default', w.effort].filter(Boolean).join(' · ');
  const areasOf = (w) => (w.areas || []).join(', ');
  // The design's context meter: amber from 75 %, red from 90 %; a dash when no usage is recorded yet.
  function meter(w, width, suffix = '') {
    const p = w.context_pct;
    const band = p == null ? '' : p >= 90 ? 'm-crit' : p >= 75 ? 'm-warn' : '';
    return `<span class="meter ${band}"><span class="track" style="width: ${width}px"><span class="fill" style="width: ${p == null ? 0 : p}%"></span></span><span class="val">${p == null ? '—' : `${p}%`}</span>${suffix}</span>`;
  }
  // Time since the oldest open task started: "11m 5s", "2h 4m". The markup carries only the start, so it stays
  // stable between polls; tickElapsed() writes the text every second.
  const elapsed = (w) => (w.task_started ? `<span class="elapsed" data-start="${esc(w.task_started)}"></span>` : '');
  function tickElapsed() {
    const now = Date.now();
    document.querySelectorAll('.elapsed[data-start]').forEach((el) => {
      const t = Date.parse(el.dataset.start);
      if (isNaN(t)) return;
      const s = Math.max(0, Math.floor((now - t) / 1000));
      const h = Math.floor(s / 3600), m = Math.floor((s % 3600) / 60);
      el.textContent = h ? `${h}h ${m}m` : `${m}m ${s % 60}s`;
    });
  }

  // Message kinds in the feed, styled like the conductor terminal lines.
  const LINE = { note: ['out', '●'], question: ['warn', '?'], proposal: ['out', '●'], assign: ['hand', '◆'], handover: ['ok', '✓'], send_back: ['warn', '!'], owner_only: ['err', '✕'], alert: ['err', '✕'] };
  function feedLine(m) {
    const [k, g] = m.from === 'owner' ? ['you', '›'] : LINE[m.kind] || ['out', '●'];
    const head = m.from === 'owner' ? (m.to === 'conductor' ? '' : `To ${nameOf(m.to)}: `) : `${nameOf(m.from)}${m.to === 'owner' ? ' to you' : ''}: `;
    const task = m.task ? `<span class="code">${esc(m.task)}</span> ` : '';
    const at = m.handover && !m.body.includes(m.handover.sha) ? ` at <span class="code">${esc(short(m.handover.sha))}</span>` : '';
    return `<div class="ln k-${k}"><span class="g">${g}</span><span class="t">${esc(head)}${task}${esc(m.body.split('\n')[0])}${at}<span class="ft"> · ${esc(clock(m.created))}</span></span></div>`;
  }

  // ---------- the conductor's conversation (D26) ----------
  // Entries from the conductor's transcript, appended as they come; the server has masked secrets already.
  const CONV = { owner: ['k-you', '›'], conductor: ['k-cond', '◆'], tool: ['k-sub', '⎿'] };
  const CONV_MAX = 200;
  function convLine(e) {
    const [k, g] = CONV[e.who] || CONV.conductor;
    const at = clock(e.at);
    return `<div class="ln ${k}"><span class="g" aria-hidden="true">${g}</span><span class="t">${esc(e.text)}${at ? `<span class="ft"> · ${esc(at)}</span>` : ''}</span></div>`;
  }
  function convHint(text) {
    $('conv').innerHTML = `<p class="hint">${esc(text)}</p>`;
  }
  // The scroll box is column-reverse, so scrollTop 0 is the bottom: there it follows new lines by itself. Scrolled
  // up, the owner's place must not move when lines are added below.
  function appendConv(entries) {
    const box = $('conv');
    const sc = $('conv-scroll');
    if (!entries.length) {
      if (!box.querySelector('.ln')) convHint('No conversation yet.');
      return;
    }
    box.querySelectorAll('.hint').forEach((n) => n.remove());
    const top = sc.scrollTop;
    const before = sc.scrollHeight;
    box.insertAdjacentHTML('beforeend', entries.map(convLine).join(''));
    // Chromium and Firefox anchor the view themselves; Safari does not, and leaves scrollTop as it was.
    if (top < -1 && sc.scrollTop === top) sc.scrollTop = top - (sc.scrollHeight - before);
    while (box.children.length > CONV_MAX) box.firstElementChild.remove();
  }
  async function pollConversation() {
    if (S.tab !== 'conductor' || document.hidden || S.conv.polling) return;
    S.conv.polling = true;
    try {
      const r = await get(`/api/conductor?after=${S.conv.after}`);
      if (r.note) {
        Object.assign(S.conv, { after: 0, session: null });
        convHint(r.note.charAt(0).toUpperCase() + r.note.slice(1) + '.');
        $('conv-live').textContent = '';
        return;
      }
      if (r.reset || r.session !== S.conv.session) {
        $('conv').innerHTML = '';
        S.conv.session = r.session;
      }
      S.conv.after = r.next;
      appendConv(r.entries);
      $('conv-live').textContent = '● live';
    } catch {
      $('conv-live').textContent = 'not reachable';
    } finally {
      S.conv.polling = false;
    }
  }

  // ---------- top bar ----------
  function renderTop() {
    const r = S.report;
    const n = { busy: 0, waiting: 0, limit: 0, idle: 0 };
    workers().forEach((w) => { n[w.state in n ? w.state : 'idle']++; });
    setHTML($('sum'), [['s-working', n.busy, 'working'], ['s-waiting', n.waiting, 'waiting'], ['s-error', n.limit, 'limit'], ['s-idle', n.idle, 'idle']]
      // The idle label is muted: the idle colour is below 4.5:1 as text on Ivory, so only its dot carries it.
      .map(([c, v, l]) => `<span class="${c === 's-idle' ? 'lbl-idle' : c}"><span class="dot ${c}"></span>${v} ${l}</span>`).join(''));
    const need = r ? r.waiting.length : 0;
    $('tab-need').hidden = !need;
    $('tab-need').textContent = `● ${need} needs you`;
    $('tab-workers').textContent = workers().length;
    $('tab-inbox').hidden = !(r && r.owner_unread);
    $('tab-inbox').textContent = r ? `● ${r.owner_unread}` : '';
    const mode = !r ? null : founder() ? 'founder' : r.settings.mode;
    document.querySelectorAll('[data-mode]').forEach((b) => {
      b.classList.toggle('on', b.dataset.mode === mode);
      b.setAttribute('aria-pressed', String(b.dataset.mode === mode));
    });
    const f = r && r.frozen;
    $('frozen').hidden = !f;
    if (f) setHTML($('frozen'), `<span class="g" aria-hidden="true">✕</span><span>Main is red since ${esc(clock(f.since))}: ${esc(f.reason)}. Merges are frozen until main is green again.</span><span class="code">${esc(short(f.sha))}</span>`);
  }

  // ---------- conductor ----------
  function queueItem(w) {
    const who = `<span class="${colorOf(w.from)}">${esc(nameOf(w.from))}</span>${w.task ? `<span class="rtag">${esc(w.task)}</span>` : ''}`;
    const btn = (label, a, extra = '', cls = '') => `<button class="btn small ${cls}" data-act="${a}" data-key="${a}-${esc(w.message || w.from)}-${esc(label)}" ${extra}>${esc(label)}</button>`;
    const kinds = {
      owner_only: ['q-hard', '✕', 's-error', 'only you can do this', btn('Done it myself', 'owner-only', `data-id="${esc(w.message)}" data-done="true"`) + btn('Decline', 'owner-only', `data-id="${esc(w.message)}" data-done="false"`)],
      handover: ['', '✓', 's-done', 'handed over', btn('Review hand-over', 'review', `data-id="${esc(w.message)}"`, S.review === w.message ? 'primary' : '')],
      question: ['q-waiting', '?', 's-waiting', 'asks', btn('Answer in Inbox', 'inbox', `data-reader="conductor"`)],
      proposal: ['q-waiting', '●', 's-waiting', 'proposes', btn('Answer in Inbox', 'inbox', `data-reader="conductor"`)],
      alert: ['q-error', '✕', 's-error', 'alert', btn('Open Inbox', 'inbox', `data-reader="owner"`)],
      waiting: ['q-waiting', '!', 's-waiting', 'waits for you', btn('Allow once', 'permission', `data-id="${esc(w.from)}" data-allow="true"`, 'primary') + btn('Deny', 'permission', `data-id="${esc(w.from)}" data-allow="false"`) + btn('Open', 'open-worker', `data-id="${esc(w.from)}"`)],
    };
    const [cls, glyph, gcls, title, actions] = kinds[w.kind] || kinds.alert;
    return `<div class="qitem ${cls}"><span class="qg ${gcls}" aria-hidden="true">${glyph}</span><span class="qt">${who}${esc(title)}</span><span class="qd">${esc(w.text)}</span><span class="qa">${actions}</span></div>`;
  }

  function renderQueue() {
    const r = S.report;
    const auto = founder();
    const items = r.waiting;
    $('queue-title').textContent = auto ? 'Only you' : 'Needs you';
    $('queue-cnt').textContent = items.length || '';
    $('queue-panel').classList.toggle('p-need', items.length > 0);
    $('auton').hidden = !auto;
    setHTML($('queue'), items.map(queueItem).join(''));
    $('queue-empty').hidden = items.length > 0;
    $('queue-empty').textContent = auto ? 'Nothing needs you. The conductor is handling the rest.' : 'Nothing waits for you. Workers are running their briefs.';
  }

  function reviewing() {
    if (!S.review || founder()) return null;
    if (!S.report.waiting.some((w) => w.kind === 'handover' && w.message === S.review)) return null;
    return S.feed.find((m) => m.id === S.review) || null;
  }

  function renderReview() {
    const el = $('review');
    const m = reviewing();
    el.hidden = !m;
    if (!m) return;
    const ho = m.handover || {};
    const t = tasks().find((x) => x.id === m.task);
    const parts = [['What', ho.what], ['Ran', ho.ran], ['Not run', ho.not_run], ['Found', ho.found], ['Shared', ho.shared], ['Screens', ho.screens]]
      .map(([k, v]) => [k, (v || '').trim() || MISSING]);
    const incomplete = parts.some((p) => p[1] === MISSING);
    el.dataset.incomplete = incomplete;
    const changed = setHTML(el, `
      <div class="phead"><span class="over">Hand-over</span><span class="${colorOf(m.from)}" style="font: 600 13px/18px var(--sans)">${esc(nameOf(m.from))}</span>${m.task ? `<span class="rtag">${esc(m.task)}</span>` : ''}<span class="spacer"></span><button class="icon" data-act="close-review" data-key="close-review" aria-label="Close hand-over">✕</button></div>
      <p class="hosha" style="margin: 0 0 6px">verified at ${esc(short(ho.sha) || MISSING)}${t ? ` · ${esc(t.branch)}` : ''}</p>
      <dl class="ho">${parts.map(([k, v]) => `<div class="horow ${v === MISSING ? 'miss' : ''}"><dt>${esc(k)}</dt><dd>${esc(v)}</dd></div>`).join('')}</dl>
      <label class="check"><input type="checkbox" id="looked" data-key="looked">I looked at the result myself (screens or a run)</label>
      ${incomplete ? '<p class="gstale" style="margin: 4px 0 8px">A part of the hand-over is missing. Send it back.</p>' : ''}
      <div class="reason" id="reason-box" hidden><label class="field"><span class="over">Reason</span><input id="reason" data-key="reason" autocomplete="off" placeholder="What is missing or wrong"></label></div>
      <div class="actions">
        <button class="btn small" data-act="send-back" data-key="send-back" id="send-back">Send back</button>
        <button class="btn small" data-act="cancel-back" data-key="cancel-back" id="cancel-back" hidden>Cancel</button>
        <button class="btn small primary end" data-act="accept" data-key="accept" id="accept">Accept for the gate</button>
      </div>`);
    if (changed) { $('looked').checked = S.looked; $('reason').value = S.reason; }
    syncReview();
  }
  // Controls whose state lives in S, updated in place so typing and ticking never re-render the panel.
  function syncReview() {
    if (!$('accept')) return;
    $('accept').disabled = $('review').dataset.incomplete === 'true' || !S.looked;
    $('reason-box').hidden = !S.sendingBack;
    $('cancel-back').hidden = !S.sendingBack;
    $('send-back').textContent = S.sendingBack ? 'Send it back' : 'Send back';
  }
  function openReview(id) {
    if (S.review !== id) Object.assign(S, { review: id, looked: false, sendingBack: false, reason: '' });
    renderConductor();
  }

  function renderWorkerCards() {
    const ws = workers().map((w, i) => ({ w, i, st: stateOf(w) })).sort((a, b) => a.st.rank - b.st.rank);
    setHTML($('wlist'), ws.map(({ w, i, st }) => {
      const t = openTask(w);
      return `<button class="wcard ${w.state === 'waiting' ? 'need' : ''}" data-act="open-worker" data-id="${esc(w.id)}" data-key="card-${esc(w.id)}" aria-label="Open ${esc(w.name)} in Workers">
        <span class="slot c-a${(i % 8) + 1}">${i + 1}</span>
        <span class="nm">${esc(w.name)}${cliTag(w.cli)}</span>
        ${badge(st)}
        <span class="task">${t ? `<span class="rtag">${esc(t.id)}</span><span class="tx">${esc(t.title)}</span>` : '<span class="tx">no open task</span>'}</span>
        <span class="foot">${meter(w, 44)}<span>${esc(modelOf(w))}</span>${areasOf(w) ? `<span class="br">${esc(areasOf(w))}</span>` : ''}<span class="spacer"></span>${elapsed(w)}${w.since ? `<span>since ${esc(clock(w.since))}</span>` : ''}</span>
      </button>`;
    }).join('') || '<p class="hint">No workers yet. Add one with crewhall crew add.</p>');
  }

  function gateView() {
    const r = S.report;
    const g = r.last_gate;
    const accepted = tasks().filter((t) => t.state === 'accepted');
    const stale = !!g && accepted.some((t) => !g.tips.some((x) => x.task === t.id));
    const step = (s) => {
      if (S.gateRunning) return ['st-run', '●', 'running'];
      if (s.passed) return ['st-pass', '✓', `passed · ${(s.duration_ms / 1000).toFixed(1)}s`];
      if (s.exit_code !== null && s.exit_code !== undefined) return ['st-fail', '✕', `exit ${s.exit_code}`];
      if (s.duration_ms > 0) return ['st-fail', '✕', 'timed out'];
      return ['st-pend', '○', 'not run'];
    };
    let label = 'not run', dot = 's-idle', cls = '';
    if (S.gateRunning) [label, dot] = ['running', 's-working'];
    else if (g && g.green) [label, dot] = stale ? ['out of date', 's-waiting'] : ['green', 's-done'];
    else if (g) [label, dot, cls] = ['red', 's-error', 'b-error'];
    const covers = g ? `Covers: ${g.tips.map((x) => `${x.task} ${short(x.sha)}`).join(', ') || 'main only'} on ${short(g.base)}` : accepted.length ? `Ready: ${accepted.map((t) => t.id).join(', ')}` : 'Accept a hand-over to gate it.';
    return { g, accepted, stale, step, label, dot, cls, covers, canMerge: !!(g && g.green) && !stale && !r.frozen && !S.gateRunning };
  }

  function renderGate() {
    const v = gateView();
    setHTML($('gate'), `
      <div class="phead"><span class="over">Gate</span><span class="spacer"></span><span class="badge ${v.cls}" style="height: 20px"><span class="dot ${v.dot}"></span>${esc(v.label)}</span></div>
      <p class="gcov">${esc(v.covers)}</p>
      ${v.g && v.g.steps.length ? `<ol class="steps">${v.g.steps.map((s) => { const [c, gl, res] = v.step(s); return `<li class="step"><span class="sg ${c}" aria-hidden="true">${gl}</span><span class="sn">${esc(s.name)}</span><span class="sr">${esc(res)}</span></li>`; }).join('')}</ol>` : ''}
      ${v.g && v.g.error ? `<p class="gstale err">${esc(v.g.error)}</p>` : ''}
      ${v.stale ? '<p class="gstale">A hand-over was accepted after this run. Run the gate again.</p>' : ''}
      <div class="actions" style="margin-top: 12px">
        <button class="btn" data-act="run-gate" data-key="run-gate" ${!v.accepted.length || S.gateRunning ? 'disabled' : ''}>Run gate</button>
        <button class="btn primary end" data-act="merge" data-key="merge" ${v.canMerge ? '' : 'disabled'}>Merge into main <span class="kbd">${v.canMerge ? v.g.tips.length : 0} ready</span></button>
      </div>`);
  }

  function renderConductor() {
    const r = S.report;
    setHTML($('feed'), S.feed.slice(-80).map(feedLine).join('') || '<p class="hint">No messages yet.</p>');
    $('cmeta').textContent = `tmux ${r.settings.tmux_session}`;
    setHTML($('cbadge'), `<span class="dot ${r.conductor_unread ? 's-working' : 's-idle'}"></span>${r.conductor_unread} unread`);
    const mix = {};
    workers().forEach((w) => { mix[w.cli] = (mix[w.cli] || 0) + 1; });
    setHTML($('csline'), `<span class="c-gold">◆ conductor</span><span class="sep">│</span><span class="ink">${founder() ? 'Founder' : 'Ask me'}</span><span class="sep">│</span>${meter({ context_pct: r.conductor_context_pct }, 48, ' ctx')}<span class="sep">│</span><span>${workers().length} workers${Object.keys(mix).length ? ' · ' + Object.entries(mix).map(([k, n]) => `${n} ${esc(k)}`).join(' · ') : ''}</span><span class="sep">│</span><span>${r.owner_unread} unread for you</span><span class="spacer"></span><span>${clock(new Date().toISOString())}</span>`);
    renderQueue();
    renderReview();
    renderWorkerCards();
    renderGate();
    renderSpawn();
  }

  const CLI_HINT = {
    claude: 'A Claude Code session in its own tmux window, worktree and branch.',
    codex: 'OpenAI Codex CLI, run with crewhall run so its state is reported.',
    gemini: 'Gemini CLI, run with crewhall run so its state is reported.',
    aider: 'Aider, run with crewhall run so its state is reported.',
  };
  function renderSpawn() {
    document.querySelectorAll('#sclis [data-act="cli"]').forEach((b) => {
      b.classList.toggle('on', b.dataset.id === S.spawnCli);
      b.setAttribute('aria-pressed', String(b.dataset.id === S.spawnCli));
    });
    $('shint').textContent = CLI_HINT[S.spawnCli];
    const name = $('sname').value.trim();
    $('sgo').disabled = !name;
    $('sgo').textContent = name ? `+ Spawn ${name} · ${S.spawnCli}` : '+ Spawn';
    setHTML($('sessions'), workers().map((w, i) => {
      const where = !w.session ? 'not running' : w.session === 'background' ? 'background' : `tmux ${w.session}`;
      const [a, label] = w.session ? ['stop', 'Stop'] : ['launch', 'Launch'];
      return `<li class="sess"><span class="slot c-a${(i % 8) + 1}">${i + 1}</span><span class="sn">${esc(w.name)}<span class="sw">${esc(where)}</span></span><button class="btn small" data-act="${a}" data-id="${esc(w.id)}" data-key="${a}-${esc(w.id)}" aria-label="${label} ${esc(w.name)}">${label}</button></li>`;
    }).join(''));
  }
  async function spawnWorker() {
    const name = $('sname').value.trim();
    if (!name) return;
    const body = { name, cli: S.spawnCli };
    const model = $('smodel').value.trim();
    if (model) body.model = model;
    if ($('seffort').value) body.effort = $('seffort').value;
    await act(async () => {
      await post('/api/crew/add', body);
      $('sname').value = '';
      $('smodel').value = '';
      $('seffort').value = '';
      await refresh();
    }, `${name} (${S.spawnCli}) joined the workers`);
  }

  // ---------- workers ----------
  const GLYPH = { '●': 'k-out', '⎿': 'k-sub', '✓': 'k-ok', '✕': 'k-err', '✗': 'k-err', '!': 'k-warn', '›': 'k-you', '>': 'k-you', '◆': 'k-hand' };
  function paneLines(text) {
    return text.replace(/\s+$/, '').split('\n').slice(-200).map((l) => {
      const s = l.trimStart();
      const k = GLYPH[s[0]];
      return k ? `<div class="ln ${k}"><span class="g">${esc(s[0])}</span><span class="t">${esc(s.slice(1).trimStart())}</span></div>` : `<div class="ln"><span class="t">${esc(l) || ' '}</span></div>`;
    }).join('');
  }
  const visiblePanes = () => (S.zoom ? workers().filter((w) => w.id === S.zoom) : workers());

  function renderWorkers() {
    const el = $('page-workers');
    const list = visiblePanes();
    const wide = !S.zoom && list.length % 3 === 1 ? list.length - 1 : -1;
    const waiting = S.report.waiting;
    const auto = founder();
    el.classList.toggle('zoomed', !!S.zoom);
    const changed = setHTML(el, list.map((w, n) => {
      const i = workerIndex(w.id);
      const st = stateOf(w);
      const t = openTask(w);
      const hard = waiting.filter((x) => x.kind === 'owner_only' && x.from === w.id);
      const ho = !auto && waiting.find((x) => x.kind === 'handover' && x.from === w.id);
      return `<section class="wp ${n === wide ? 'wide' : ''} ${S.focus === w.id ? 'focus' : ''}" aria-label="${esc(w.name)} terminal">
        <div class="tline"><span class="lead"></span>
          <button class="ttl" data-act="focus" data-id="${esc(w.id)}" data-key="ttl-${esc(w.id)}"><span class="c-a${(i % 8) + 1}">${i + 1}</span>${esc(w.name)}${areasOf(w) ? ` <span class="ar">(${esc(areasOf(w))})</span>` : ''}</button>
          ${t ? `<span class="rtag">${esc(t.id)}</span>` : ''}${cliTag(w.cli)}
          <span class="badge ${st.badge}" style="height: 20px"><span class="dot ${st.cls}"></span>${esc(st.label)}</span>
          <span class="rule"></span>
          <button class="icon" data-act="zoom" data-id="${esc(w.id)}" data-key="zoom-${esc(w.id)}" aria-label="${S.zoom ? 'Back to all workers' : `Zoom ${esc(w.name)}`}">${S.zoom ? '⤡' : '⤢'}</button>
        </div>
        <div class="scroll"><div class="lines" data-pane="${esc(w.id)}"></div></div>
        ${w.state === 'waiting' && !auto ? `<div class="perm"><button class="btn primary small" data-act="permission" data-id="${esc(w.id)}" data-allow="true" data-key="pa-${esc(w.id)}">Allow once</button><button class="btn small" data-act="permission" data-id="${esc(w.id)}" data-allow="false" data-key="pn-${esc(w.id)}">Deny</button></div>` : ''}
        ${hard.map((x) => `<div class="perm"><p class="hint">Only you: ${esc(x.text)}. The conductor cannot run this.</p><button class="btn small" data-act="owner-only" data-id="${esc(x.message)}" data-done="true" data-key="pd-${esc(x.message)}">Done it myself</button><button class="btn small" data-act="owner-only" data-id="${esc(x.message)}" data-done="false" data-key="px-${esc(x.message)}">Decline</button></div>`).join('')}
        ${ho ? `<div class="perm"><button class="btn small" data-act="review" data-id="${esc(ho.message)}" data-key="pr-${esc(w.id)}">Review hand-over</button></div>` : ''}
        <label class="prompt"><span class="p" aria-hidden="true">›</span><input data-say="${esc(w.id)}" data-key="say-${esc(w.id)}" autocomplete="off" placeholder="Message ${esc(w.name)} directly (${esc(w.cli)})" aria-label="Message ${esc(w.name)}"></label>
        <div class="sline"><span class="ink">${esc(modelOf(w))}</span><span class="sep">│</span>${areasOf(w) ? `<span class="c-a${(i % 8) + 1} shrink">${esc(areasOf(w))}</span><span class="sep">│</span>` : ''}<span class="c-a${(i % 8) + 1} shrink">${esc(t ? t.branch : 'no branch')}</span><span class="sep">│</span>${meter(w, 40, ' ctx')}<span class="spacer"></span>${elapsed(w)}${w.task_started && w.since ? '<span class="sep since">│</span>' : ''}${w.since ? `<span class="since">since ${esc(clock(w.since))}</span>` : ''}</div>
        <div class="sline2"><span class="bp">${auto ? '▸▸ conductor decides' : 'permissions: ask'}</span><span>·</span><span class="shrink">${esc(t && t.brief ? t.brief : 'no brief')}</span><span>· dispatched by <span class="c-gold" aria-hidden="true">◆</span> conductor</span></div>
      </section>`;
    }).join('') || '<p class="hint panel">No workers yet.</p>');
    if (changed) {
      el.querySelectorAll('[data-say]').forEach((inp) => { inp.value = S.drafts[inp.dataset.say] || ''; });
      el.querySelectorAll('[data-pane]').forEach((p) => { const txt = S.panes[p.dataset.pane]; if (txt !== undefined) setHTML(p, txt); });
    }
  }

  async function pollPanes() {
    if (S.tab !== 'workers' || document.hidden || !S.report) return;
    await Promise.all(visiblePanes().map(async (w) => {
      let html;
      try {
        const { text } = await get(`/api/pane?worker=${encodeURIComponent(w.id)}`);
        html = paneLines(text || '');
      } catch {
        html = '<div class="ln k-err"><span class="g">✕</span><span class="t">not running</span></div>';
      }
      S.panes[w.id] = html;
      const el = document.querySelector(`[data-pane="${CSS.escape(w.id)}"]`);
      if (el) setHTML(el, html);
    }));
  }

  // ---------- notes ----------
  // The preview is server markdown; strip anything that could run or fetch from elsewhere.
  function clean(html) {
    const doc = new DOMParser().parseFromString(`<body>${html}</body>`, 'text/html');
    doc.querySelectorAll('script,style,iframe,frame,object,embed,link,meta,base,form,svg,math').forEach((n) => n.remove());
    doc.querySelectorAll('*').forEach((n) => {
      for (const a of [...n.attributes]) {
        const v = a.value.trim();
        if (/^on/i.test(a.name) || a.name === 'style' || a.name === 'srcset') n.removeAttribute(a.name);
        else if (a.name === 'href' && /^(javascript|data|vbscript):/i.test(v)) n.removeAttribute(a.name);
        else if (a.name === 'src' && /^([a-z]+:|\/\/)/i.test(v)) n.removeAttribute(a.name);
      }
    });
    return doc.body.innerHTML;
  }

  function renderTree() {
    const tree = $('tree');
    if (S.hits) {
      setHTML(tree, S.hits.map((h) => `<button class="tfile" data-act="open-note" data-path="${esc(h.path)}" data-key="hit-${esc(h.path)}-${h.line}">${esc(h.path)}:${h.line}<span class="hl">${esc(h.text.trim())}</span></button>`).join('') || '<p class="hint">No line matches.</p>');
      return;
    }
    setHTML(tree, S.files.map((f) => {
      const depth = f.path.split('/').length - 1;
      const name = f.path.split('/').pop();
      const pad = `style="padding-left: ${6 + depth * 14}px"`;
      return f.dir ? `<div class="tdir" ${pad}>${esc(name)}/</div>`
        : `<button class="tfile ${S.note && S.note.path === f.path ? 'on' : ''}" ${pad} data-act="open-note" data-path="${esc(f.path)}" data-key="file-${esc(f.path)}">${esc(name)}</button>`;
    }).join('') || '<p class="hint">crew/ is empty.</p>');
  }

  function renderNote() {
    const n = S.note;
    $('npath').textContent = n ? n.path : 'Pick a note';
    $('ndirty').hidden = !S.dirty;
    $('nsave').disabled = !n;
    $('ntext').disabled = !n;
    setHTML($('npreview'), n ? clean(n.html) || '<p class="hint">Empty note.</p>' : '<p class="hint">The preview shows the saved note.</p>');
    setHTML($('nback'), n && n.backlinks.length ? n.backlinks.map((p) => `<button class="tfile" data-act="open-note" data-path="${esc(p)}" data-key="bl-${esc(p)}">${esc(p)}</button>`).join('') : '<p class="hint">None</p>');
    renderTree();
  }

  async function loadFiles() { S.files = await get('/api/files'); renderTree(); }
  async function openNote(path) {
    if (S.dirty && S.note && S.note.path !== path && !confirm(`Leave ${S.note.path} without saving?`)) return;
    S.note = await get(`/api/file?path=${encodeURIComponent(path)}`);
    S.dirty = false;
    $('ntext').value = S.note.text;
    if (location.hash !== `#note=${path}`) history.replaceState(null, '', `#note=${path}`);
    renderNote();
  }
  async function saveNote() {
    if (!S.note) return;
    const path = S.note.path;
    await api('PUT', `/api/file?path=${encodeURIComponent(path)}`, { text: $('ntext').value });
    S.note = await get(`/api/file?path=${encodeURIComponent(path)}`);
    S.dirty = false;
    renderNote();
  }
  async function search(q) {
    S.hits = q.trim() ? await get(`/api/search?q=${encodeURIComponent(q.trim())}`) : null;
    renderTree();
  }
  function noteFromHash() {
    const m = /^#note=(.+)$/.exec(location.hash);
    if (!m) return;
    let path = m[1];
    try { path = decodeURIComponent(path); } catch { /* keep it raw */ }
    show('notes');
    act(() => openNote(path));
  }

  // ---------- decisions ----------
  function renderDecisions() {
    const f = $('dfilter');
    const statuses = [...new Set(S.decisions.map((d) => d.status))];
    const opts = `<option value="">All</option>${statuses.map((s) => `<option value="${esc(s)}">${esc(s)}</option>`).join('')}`;
    const keep = f.value;
    if (setHTML(f, opts)) f.value = statuses.includes(keep) ? keep : '';
    const rows = S.decisions.filter((d) => !f.value || d.status === f.value);
    setHTML($('dlist'), `<div class="dhead" role="row"><span role="columnheader">#</span><span role="columnheader">Date</span><span role="columnheader">Decision</span><span role="columnheader">Asked by</span><span role="columnheader">Status</span><span role="columnheader">Links</span></div>${rows.map((d) => `
      <div class="drow" role="row"><span class="id" role="cell">${esc(d.id)}</span><span class="mono" role="cell">${esc(d.date)}</span><span role="cell">${esc(d.decision)}</span><span role="cell">${esc(d.by)}</span>
      <span class="st ${d.status === 'confirmed' ? 'ok' : ''}" role="cell">${esc(d.status)}${d.status === 'confirmed' ? '' : `<button class="btn small" data-act="confirm" data-id="${esc(d.id)}" data-key="confirm-${esc(d.id)}" aria-label="Confirm ${esc(d.id)}">Confirm</button>`}</span>
      <span class="lk" role="cell">${esc(d.links)}</span></div>`).join('')}${rows.length ? '' : '<p class="hint" style="padding-top: 10px">No decision has this status.</p>'}`);
  }
  async function loadDecisions() { S.decisions = await get('/api/decisions'); renderDecisions(); }

  // ---------- tracker ----------
  const COLUMNS = [['running', 'Running'], ['handed_over', 'Handed over'], ['sent_back', 'Sent back'], ['accepted', 'Accepted'], ['merged', 'Merged']];
  function renderTracker() {
    setHTML($('page-tracker'), COLUMNS.map(([state, title]) => {
      const ts = tasks().filter((t) => t.state === state);
      return `<section class="panel bcol" aria-label="${title}"><div class="phead"><span class="over">${title}</span><span class="spacer"></span><span class="kbd">${ts.length}</span></div>
        ${ts.map((t) => `<div class="tcard"><span class="tt"><span class="rtag">${esc(t.id)}</span><span>${esc(t.title)}</span></span>
          <span class="tm"><span class="who ${colorOf(t.worker)}">${esc(nameOf(t.worker))}</span> · ${esc(t.branch)}</span>
          <span class="tm">${t.sha ? `${esc(short(t.sha))} · ` : ''}updated ${esc(clock(t.updated))}</span></div>`).join('') || '<p class="hint">None</p>'}</section>`;
    }).join(''));
  }

  // ---------- inbox ----------
  function readers() { return ['owner', 'conductor', ...workers().map((w) => w.id)]; }
  function renderInbox() {
    setHTML($('readers'), readers().map((r) => `<button class="${r === S.reader ? 'on' : ''}" data-act="reader" data-id="${esc(r)}" data-key="reader-${esc(r)}" aria-pressed="${r === S.reader}">${esc(r)}</button>`).join(''));
    const to = $('ito');
    const keep = to.value;
    if (setHTML(to, [...readers().filter((r) => r !== 'owner'), 'all'].map((r) => `<option value="${esc(r)}">${esc(r === 'all' ? 'all' : r)}</option>`).join(''))) to.value = keep || 'conductor';
    setHTML($('mlist'), S.inbox.map((m) => {
      const read = (m.read_by || []).includes(S.reader);
      const [k, g] = LINE[m.kind] || ['out', '●'];
      const gc = { ok: 's-done', err: 's-error', warn: 's-waiting' }[k] || 'c-gold';
      return `<article class="msg ${read ? '' : 'unread'}"><span class="qg ${gc}" aria-hidden="true">${g}</span>
        <span class="mh"><span class="${colorOf(m.from)}">${esc(nameOf(m.from))}</span><span class="mt">to ${esc(nameOf(m.to))}</span><span class="cli">${esc(m.kind.replace('_', ' '))}</span>${m.task ? `<span class="rtag">${esc(m.task)}</span>` : ''}<span class="spacer"></span><span class="mt">${esc(clock(m.created))}</span></span>
        <p class="mb">${esc(m.body)}</p>
        <span class="ma">${read ? '<span class="mt">read</span>' : `<button class="btn small" data-act="mark-read" data-id="${esc(m.id)}" data-key="read-${esc(m.id)}">Mark read</button>`}</span></article>`;
    }).join('') || '<p class="hint">No messages.</p>');
  }
  async function loadInbox() { S.inbox = await get(`/api/inbox?for=${encodeURIComponent(S.reader)}`); renderInbox(); }

  // ---------- tabs and polling ----------
  function render() {
    if (!S.report) return;
    renderTop();
    if (S.tab === 'conductor') renderConductor();
    if (S.tab === 'workers') renderWorkers();
    if (S.tab === 'tracker') renderTracker();
    if (S.tab === 'inbox') renderInbox();
    tickElapsed();
  }

  function show(tab) {
    S.tab = tab;
    document.querySelectorAll('.tab').forEach((b) => {
      b.classList.toggle('on', b.dataset.tab === tab);
      if (b.dataset.tab === tab) b.setAttribute('aria-current', 'page'); else b.removeAttribute('aria-current');
    });
    Object.keys(TITLES).forEach((k) => { $(`page-${k}`).hidden = k !== tab; });
    $('title').textContent = TITLES[tab];
    document.title = `${TITLES[tab]} · Crewhall`;
    render();
    if (tab === 'workers') pollPanes();
    if (tab === 'conductor') pollConversation();
    if (tab === 'notes' && !S.files.length) act(loadFiles);
    if (tab === 'decisions') act(loadDecisions);
    if (tab === 'inbox') act(loadInbox);
  }

  async function refresh() {
    try {
      const [report, cond, owner] = await Promise.all([get('/api/report'), get('/api/inbox?for=conductor'), get('/api/inbox?for=owner')]);
      const byId = new Map();
      [...cond, ...owner].forEach((m) => byId.set(m.id, m));
      S.feed = [...byId.values()].sort((a, b) => (a.id < b.id ? -1 : a.id > b.id ? 1 : 0));
      S.report = report;
      if (S.tab === 'inbox') S.inbox = await get(`/api/inbox?for=${encodeURIComponent(S.reader)}`);
      render();
    } catch (e) {
      toast(`Cannot reach crewhall notepad: ${e.message}`);
    }
  }

  // ---------- events ----------
  const ACTIONS = {
    'owner-only': (b) => act(async () => { await post('/api/owner-only', { id: b.dataset.id, done: b.dataset.done === 'true' }); await refresh(); }, b.dataset.done === 'true' ? 'Marked as done by you' : 'Declined'),
    review: (b) => { show('conductor'); openReview(b.dataset.id); $('review').scrollIntoView({ block: 'nearest' }); },
    'close-review': () => { S.review = null; renderConductor(); },
    'send-back': () => {
      const m = reviewing();
      if (!S.sendingBack) { S.sendingBack = true; syncReview(); $('reason').focus(); return; }
      const reason = $('reason').value.trim();
      if (!reason) { toast('Say why it goes back'); $('reason').focus(); return; }
      act(async () => { await post('/api/send-back', { task: m.task, reason }); S.review = null; await refresh(); }, `Sent ${m.task} back`);
    },
    'cancel-back': () => { S.sendingBack = false; syncReview(); },
    accept: () => {
      const m = reviewing();
      act(async () => { await post('/api/accept', { task: m.task }); S.review = null; await refresh(); }, `${m.task} accepted for the gate`);
    },
    'run-gate': () => act(async () => {
      S.gateRunning = true;
      renderGate();
      try {
        const result = await post('/api/gate', { tasks: tasks().filter((t) => t.state === 'accepted').map((t) => t.id) });
        if (result) S.report.last_gate = result;
      } finally {
        S.gateRunning = false;
      }
      await refresh();
    }),
    merge: () => act(async () => { await post('/api/merge'); await refresh(); }, 'Merged into main'),
    'open-worker': (b) => { S.focus = b.dataset.id; S.zoom = null; show('workers'); },
    focus: (b) => { S.focus = b.dataset.id; renderWorkers(); },
    zoom: (b) => { S.zoom = S.zoom ? null : b.dataset.id; S.focus = b.dataset.id; renderWorkers(); pollPanes(); },
    inbox: (b) => { S.reader = b.dataset.reader; show('inbox'); },
    'open-note': (b) => act(() => openNote(b.dataset.path)),
    confirm: (b) => act(async () => { await post('/api/decisions/confirm', { id: b.dataset.id }); await loadDecisions(); }, `${b.dataset.id} confirmed`),
    reader: (b) => { S.reader = b.dataset.id; act(loadInbox); },
    permission: (b) => {
      const allow = b.dataset.allow === 'true';
      const who = nameOf(b.dataset.id);
      act(async () => { await post('/api/permission', { worker: b.dataset.id, allow }); await refresh(); }, allow ? `Allowed once for ${who}` : `Denied ${who}’s request`);
    },
    cli: (b) => { S.spawnCli = b.dataset.id; renderSpawn(); },
    spawn: () => spawnWorker(),
    launch: (b) => act(async () => { await post('/api/launch', { worker: b.dataset.id }); await refresh(); }, `Launched ${nameOf(b.dataset.id)}`),
    stop: (b) => act(async () => { await post('/api/stop', { worker: b.dataset.id }); await refresh(); }, `Stopped ${nameOf(b.dataset.id)}`),
    'mark-read': (b) => act(async () => { await post('/api/inbox/read', { id: b.dataset.id, reader: S.reader }); await loadInbox(); await refresh(); }),
  };

  document.addEventListener('click', (e) => {
    const link = e.target.closest('#npreview a.wikilink');
    if (link) {
      e.preventDefault();
      if (link.classList.contains('missing')) { toast(`No note named ${link.textContent} yet`); return; }
      let path = (link.getAttribute('href') || '').replace(/^#note=/, '');
      try { path = decodeURIComponent(path); } catch { /* keep it raw */ }
      act(() => openNote(path));
      return;
    }
    const b = e.target.closest('[data-tab],[data-mode],[data-act]');
    if (!b || b.disabled) return;
    if (b.dataset.tab) show(b.dataset.tab);
    else if (b.dataset.mode) {
      if (b.getAttribute('aria-pressed') === 'true') return;
      act(async () => { await post('/api/mode', { mode: b.dataset.mode }); S.report.settings.mode = b.dataset.mode; render(); await refresh(); });
    } else if (ACTIONS[b.dataset.act]) ACTIONS[b.dataset.act](b);
  });

  document.addEventListener('change', (e) => {
    if (e.target.id === 'looked') { S.looked = e.target.checked; syncReview(); }
    if (e.target.id === 'dfilter') renderDecisions();
  });

  document.addEventListener('input', (e) => {
    const t = e.target;
    if (t.id === 'reason') S.reason = t.value;
    if (t.dataset.say) S.drafts[t.dataset.say] = t.value;
    if (t.id === 'ntext') { S.dirty = true; $('ndirty').hidden = false; }
    if (t.id === 'nsearch' && !t.value) search('');
    if (t.id === 'sname') renderSpawn();
  });

  document.addEventListener('keydown', (e) => {
    const t = e.target;
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 's' && S.tab === 'notes') {
      e.preventDefault();
      act(saveNote, 'Saved');
      return;
    }
    if (e.key !== 'Enter' || e.isComposing) return;
    if (t.id === 'cinput' && t.value.trim()) {
      const body = t.value.trim();
      act(async () => { await post('/api/inbox/send', { from: 'owner', to: 'conductor', kind: 'note', body }); t.value = ''; await refresh(); });
    } else if (t.dataset.say && t.value.trim()) {
      const worker = t.dataset.say, text = t.value.trim();
      act(async () => {
        // 409: the worker has no live session.
        try { await post('/api/say', { worker, text }); } catch (e) { throw e.status === 409 ? new Error(`${nameOf(worker)} is not running`) : e; }
        t.value = '';
        S.drafts[worker] = '';
        await pollPanes();
      }, `Sent to ${nameOf(worker)}`);
    } else if (t.id === 'nsearch') {
      e.preventDefault();
      act(() => search(t.value));
    } else if (t.id === 'sname') {
      spawnWorker();
    } else if (t.id === 'reason') {
      ACTIONS['send-back']();
    }
  });

  $('nsave').addEventListener('click', () => act(saveNote, 'Saved'));
  $('isend').addEventListener('submit', (e) => {
    e.preventDefault();
    const msg = { from: 'owner', to: $('ito').value, kind: $('ikind').value, body: $('ibody').value.trim() };
    const task = $('itask').value.trim();
    if (task) msg.task = task;
    if (!msg.body) { toast('Write the message first'); return; }
    act(async () => { await post('/api/inbox/send', msg); $('ibody').value = ''; $('itask').value = ''; await loadInbox(); await refresh(); }, `Sent to ${nameOf(msg.to)}`);
  });
  window.addEventListener('hashchange', noteFromHash);

  // ---------- theme ----------
  function setTheme(t) {
    document.documentElement.classList.toggle('ivory', t === 'ivory');
    $('theme').textContent = t === 'ivory' ? 'Obsidian' : 'Ivory';
  }
  let theme = 'obsidian';
  try { theme = localStorage.getItem('crewhall-theme') === 'ivory' ? 'ivory' : 'obsidian'; } catch { /* storage blocked */ }
  setTheme(theme);
  $('theme').addEventListener('click', () => {
    theme = theme === 'ivory' ? 'obsidian' : 'ivory';
    setTheme(theme);
    try { localStorage.setItem('crewhall-theme', theme); } catch { /* storage blocked */ }
  });

  // ---------- start ----------
  refresh().then(noteFromHash);
  pollConversation();
  setInterval(refresh, 3000);
  setInterval(pollPanes, 2000);
  setInterval(pollConversation, 2000);
  document.addEventListener('visibilitychange', () => { if (!document.hidden) pollConversation(); });
  setInterval(tickElapsed, 1000);
})();
