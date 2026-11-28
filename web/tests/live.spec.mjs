// Checks that hold on any server, mock or a real `crewhall notepad` (CREWHALL_URL): they assume no canned data.
import { test, expect } from './fixtures.mjs';

const TABS = ['Conductor', 'Workers', 'Notes', 'Decisions', 'Tracker', 'Inbox'];

test('every tab renders from the API without a script error', async ({ page, request }) => {
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  await page.goto('/');
  const report = await (await request.get('/api/report')).json();
  await expect(page.locator('#tab-workers')).toHaveText(String(report.workers.length));
  await expect(page.getByRole('region', { name: 'Workers' }).locator('.wcard')).toHaveCount(report.workers.length);
  const cpct = report.conductor_context_pct;
  await expect(page.locator('#csline .meter .val')).toHaveText(cpct == null ? '—' : `${cpct}%`);
  await expect(page.getByRole('region', { name: 'Gate' })).toContainText(report.last_gate ? (report.last_gate.green ? 'green' : 'red') : 'not run');
  for (const tab of TABS) {
    await page.getByRole('navigation', { name: 'Pages' }).getByRole('button', { name: new RegExp(tab) }).click();
    await expect(page.locator('#title')).toHaveText(tab);
  }
  await page.getByRole('navigation', { name: 'Pages' }).getByRole('button', { name: /Workers/ }).click();
  await expect(page.locator('.wp')).toHaveCount(report.workers.length);
  for (const w of report.workers) {
    const pane = await request.get(`/api/pane?worker=${w.id}`);
    if (!pane.ok()) await expect(page.getByRole('region', { name: `${w.name} terminal` })).toContainText('not running');
  }
  const decisions = await (await request.get('/api/decisions')).json();
  await page.getByRole('navigation', { name: 'Pages' }).getByRole('button', { name: /Decisions/ }).click();
  await expect(page.locator('.drow')).toHaveCount(decisions.length);
  await page.getByRole('navigation', { name: 'Pages' }).getByRole('button', { name: /Tracker/ }).click();
  await expect(page.locator('.bcol')).toHaveCount(5);
  expect(errors).toEqual([]);
});

test('the report carries the R14 worker fields, and a worker spawned from the page appears with Launch', async ({ page, request }) => {
  const name = `Live${Date.now() % 1000000}`;
  await page.goto('/');
  const spawn = page.getByRole('region', { name: 'Spawn a worker' });
  await spawn.getByLabel('Name').fill(name);
  await spawn.getByRole('group', { name: 'CLI for the new worker' }).getByRole('button', { name: 'claude' }).click();
  await spawn.getByRole('button', { name: new RegExp(`^\\+ Spawn ${name}`) }).click();
  await expect(page.getByRole('region', { name: 'Workers' }).locator('.wcard').filter({ hasText: name })).toContainText('default');
  await expect(spawn.getByRole('button', { name: `Launch ${name}` })).toBeVisible();
  const report = await (await request.get('/api/report')).json();
  const w = report.workers.find((x) => x.name === name);
  for (const k of ['model', 'effort', 'areas', 'context_pct', 'session', 'task_started']) expect(w, `WorkerView.${k}`).toHaveProperty(k);
  expect(w.session).toBeNull();
  expect(report).toHaveProperty('conductor_context_pct');
  for (const t of report.tasks) expect(t, `TaskView ${t.id}.brief`).toHaveProperty('brief');

  // The routes that need a live Claude session refuse this worker with 409 and say why.
  await spawn.getByRole('button', { name: `Launch ${name}` }).click();
  await expect(page.locator('.toast')).toContainText('no open task');
  const write = (path, data) => request.post(path, { headers: { 'X-Crewhall': '1' }, data });
  for (const [path, data] of [['/api/stop', { worker: w.id }], ['/api/permission', { worker: w.id, allow: true }], ['/api/permission', { worker: w.id, allow: false }]]) {
    const r = await write(path, data);
    expect(r.status(), `${path} ${JSON.stringify(data)}`).toBe(409);
    expect((await r.json()).error).toMatch(new RegExp(name));
  }
  const vim = await write('/api/crew/add', { name: `${name}x`, cli: 'vim' });
  expect(vim.status()).toBe(409);
  expect((await vim.json()).error).toContain('--cli');
  expect((await write('/api/crew/add', { cli: 'claude' })).status()).toBe(400);
});

test('the mode switch round-trips through the server', async ({ page, request }) => {
  await page.goto('/');
  await page.getByRole('button', { name: 'Conductor decides' }).click();
  await expect(page.locator('#queue-title')).toHaveText('Only you');
  expect((await (await request.get('/api/report')).json()).settings.mode).toBe('auto');
  await page.getByRole('button', { name: 'Ask me' }).click();
  await expect(page.locator('#queue-title')).toHaveText('Needs you');
  expect((await (await request.get('/api/report')).json()).settings.mode).toBe('ask');
});

test('a note saves, renders, and its wikilink and backlink work', async ({ page, request }) => {
  const put = (path, text) => request.put(`/api/file?path=${encodeURIComponent(path)}`, { headers: { 'X-Crewhall': '1' }, data: { text } });
  expect((await put('r9-live-a.md', '# Live A\n\nGo to [[r9-live-b]].\n')).ok()).toBe(true);
  expect((await put('r9-live-b.md', '# Live B\n')).ok()).toBe(true);
  await page.goto('/#note=r9-live-a.md');
  const preview = page.getByRole('region', { name: 'Preview' });
  await expect(preview.locator('h1')).toHaveText('Live A');
  await preview.getByRole('link', { name: 'r9-live-b' }).click();
  await expect(page.locator('#npath')).toHaveText('r9-live-b.md');
  await expect(page.getByRole('region', { name: 'Backlinks' })).toContainText('r9-live-a.md');
  await page.getByLabel('Note text').fill('# Live B\n\nSaved by the page.\n');
  await page.getByLabel('Note text').press('Control+s');
  await expect(preview).toContainText('Saved by the page.');
  expect((await (await request.get('/api/file?path=r9-live-b.md')).json()).text).toBe('# Live B\n\nSaved by the page.\n');
  await page.getByLabel('Search notes').fill('Saved by the page');
  await page.getByLabel('Search notes').press('Enter');
  await expect(page.getByRole('navigation', { name: 'Files' }).getByRole('button', { name: /r9-live-b\.md:3/ })).toBeVisible();
});
