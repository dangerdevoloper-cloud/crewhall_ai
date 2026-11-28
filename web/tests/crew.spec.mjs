// R14: model, context meter and elapsed time on cards and panes; Allow / Deny; the Spawn panel with Launch and Stop.
import { test, expect, calls, live } from './fixtures.mjs';

test.skip(live, 'these specs read the mock server\'s canned data');

const card = (page, name) => page.getByRole('region', { name: 'Workers' }).locator('.wcard').filter({ hasText: name });
const pane = (page, name) => page.getByRole('region', { name: `${name} terminal` });
const spawn = (page) => page.getByRole('region', { name: 'Spawn a worker' });
const openWorkers = (page) => page.getByRole('navigation', { name: 'Pages' }).getByRole('button', { name: /Workers/ }).click();

/** The meter's fill colour and the token it should resolve to. */
async function fillColour(meter, token) {
  return meter.evaluate((m, t) => {
    const probe = document.createElement('span');
    probe.style.color = `var(${t})`;
    document.body.append(probe);
    const want = getComputedStyle(probe).color;
    probe.remove();
    return { got: getComputedStyle(m.querySelector('.fill')).backgroundColor, want };
  }, token);
}

test('the context meter is plain at 50 %, amber at 80 % and red at 95 %, on cards and panes', async ({ page }) => {
  await page.goto('/');
  const bands = [['Ava', '50%', '', '--gold'], ['Ben', '80%', 'm-warn', '--waiting'], ['Jack', '95%', 'm-crit', '--error']];
  for (const [name, val, cls, token] of bands) {
    const m = card(page, name).locator('.meter');
    await expect(m.locator('.val')).toHaveText(val);
    if (cls) await expect(m).toHaveClass(new RegExp(cls));
    else await expect(m).not.toHaveClass(/m-warn|m-crit/);
    const c = await fillColour(m, token);
    expect(c.got, `${name} fill`).toBe(c.want);
    expect(await m.locator('.fill').evaluate((f) => f.style.width)).toBe(val);
  }
  await expect(card(page, 'Kate').locator('.meter .val')).toHaveText('—');
  await openWorkers(page);
  await expect(pane(page, 'Ben').locator('.sline .meter')).toHaveClass(/m-warn/);
  await expect(pane(page, 'Jack').locator('.sline .meter')).toHaveClass(/m-crit/);
  await expect(pane(page, 'Ava').locator('.sline .meter .val')).toHaveText('50%');
});

test('cards and panes show the model or "default", and the areas', async ({ page }) => {
  await page.goto('/');
  await expect(card(page, 'Ava')).toContainText('opus · high');
  await expect(card(page, 'Ava')).toContainText('src/launch.rs');
  await expect(card(page, 'Ben')).toContainText('default');
  await openWorkers(page);
  await expect(pane(page, 'Ava').locator('.sline')).toContainText('opus · high');
  await expect(pane(page, 'Ben').locator('.sline')).toContainText('default');
  await expect(pane(page, 'Ava').locator('.ttl')).toContainText('(src/launch.rs)');
  await pane(page, 'Ava').getByRole('button', { name: 'Zoom Ava' }).click();
  await expect(pane(page, 'Ava').locator('.sline .since').last()).toBeVisible();
  await expect(pane(page, 'Ava').locator('.sline')).toContainText(/since \d\d:\d\d/);
});

test('the pane\'s second line shows who decides permissions, the brief and the dispatcher', async ({ page }) => {
  await page.goto('/');
  await openWorkers(page);
  const line = pane(page, 'Ava').locator('.sline2');
  await expect(line).toHaveText('permissions: ask·crew/briefs/r5-launch.md· dispatched by ◆ conductor');
  await expect(pane(page, 'Dana').locator('.sline2')).toContainText('crew/briefs/r4-tasks.md');
  await expect(page.locator('.sline2').filter({ hasText: 'shell' })).toHaveCount(0);
  await page.getByRole('button', { name: 'Conductor decides' }).click();
  await expect(line.locator('.bp')).toHaveText('▸▸ conductor decides');
});

test('the conductor status line carries the conductor\'s own context meter', async ({ page }) => {
  await page.goto('/');
  const m = page.locator('#csline .meter');
  await expect(m.locator('.val')).toHaveText('38%');
  await expect(m).not.toHaveClass(/m-warn|m-crit/);
  expect(await m.locator('.fill').evaluate((f) => f.style.width)).toBe('38%');
  await expect(m).toContainText('ctx');
});

test('elapsed time since the task started ticks every second', async ({ page }) => {
  await page.clock.install({ time: new Date('2026-11-29T05:10:00Z') });
  await page.goto('/');
  await expect(card(page, 'Ava').locator('.elapsed')).toHaveText('11m 5s');
  await expect(card(page, 'Jack').locator('.elapsed')).toHaveText('2h 4m');
  await page.clock.runFor(1000);
  await expect(card(page, 'Ava').locator('.elapsed')).toHaveText('11m 6s');
  await openWorkers(page);
  await expect(pane(page, 'Ava').locator('.elapsed')).toHaveText('11m 6s');
  await page.clock.runFor(2000);
  await expect(pane(page, 'Ava').locator('.elapsed')).toHaveText('11m 8s');
});

test('a waiting worker gets Allow once and Deny in the queue and in its pane', async ({ page, request }) => {
  await page.goto('/');
  const item = page.getByRole('region', { name: 'Needs you' }).locator('.qitem').filter({ hasText: 'Ben' }).filter({ hasText: 'waits for you' });
  await expect(item.getByRole('button', { name: 'Deny' })).toBeVisible();
  await item.getByRole('button', { name: 'Allow once' }).click();
  await expect(item).toHaveCount(0);
  expect((await calls(request, '/api/permission')).map((c) => c.body)).toEqual([{ worker: 'ben', allow: true }]);
});

test('Deny in the pane posts allow false, and a refusal shows the server\'s message', async ({ page, request }) => {
  await page.goto('/');
  await openWorkers(page);
  const ben = pane(page, 'Ben');
  await expect(ben).toContainText('Do you want to proceed?');
  await page.route('**/api/permission', (r) => r.fulfill({ status: 409, contentType: 'application/json', body: JSON.stringify({ error: 'Ben shows no permission dialog' }) }), { times: 1 });
  await ben.getByRole('button', { name: 'Allow once' }).click();
  await expect(page.locator('.toast')).toContainText('Ben shows no permission dialog');
  await ben.getByRole('button', { name: 'Deny' }).click();
  await expect(ben.getByRole('button', { name: 'Deny' })).toHaveCount(0);
  expect((await calls(request, '/api/permission')).map((c) => c.body)).toEqual([{ worker: 'ben', allow: false }]);
});

test('Allow and Deny are hidden when the conductor decides', async ({ page }) => {
  await page.goto('/');
  await page.getByRole('button', { name: 'Conductor decides' }).click();
  await openWorkers(page);
  await expect(pane(page, 'Ben').getByRole('button', { name: 'Allow once' })).toHaveCount(0);
});

test('Spawn posts the form and the new worker appears', async ({ page, request }) => {
  await page.goto('/');
  const p = spawn(page);
  const go = p.getByRole('button', { name: /^\+ Spawn/ });
  await expect(go).toBeDisabled();
  await p.getByLabel('Name').fill('Finn');
  const clis = p.getByRole('group', { name: 'CLI for the new worker' });
  await clis.getByRole('button', { name: 'gemini' }).click();
  await expect(clis.getByRole('button', { name: 'gemini' })).toHaveAttribute('aria-pressed', 'true');
  await p.getByLabel('Model').fill('gemini-2.5-pro');
  await expect(go).toHaveText(/\+ Spawn Finn · gemini/);
  await go.click();
  await expect(card(page, 'Finn')).toBeVisible();
  await expect(p.getByLabel('Name')).toHaveValue('');

  await p.getByLabel('Name').fill('Gus');
  await clis.getByRole('button', { name: 'claude' }).click();
  await p.getByLabel('Effort').selectOption('xhigh');
  await go.click();
  await expect(card(page, 'Gus')).toBeVisible();
  expect((await calls(request, '/api/crew/add')).map((c) => c.body)).toEqual([
    { name: 'Finn', cli: 'gemini', model: 'gemini-2.5-pro' },
    { name: 'Gus', cli: 'claude', effort: 'xhigh' },
  ]);
});

test('Launch for a worker without a session, Stop for one with, and a refusal is shown', async ({ page, request }) => {
  await page.goto('/');
  const p = spawn(page);
  await expect(p.getByRole('button', { name: 'Launch Ava' })).toHaveCount(0);
  await expect(p.getByRole('button', { name: 'Stop Jack' })).toBeVisible();
  await p.getByRole('button', { name: 'Stop Ava' }).click();
  await p.getByRole('button', { name: 'Launch Ava' }).click();
  await expect(p.getByRole('button', { name: 'Stop Ava' })).toBeVisible();
  await expect(p.locator('.sess').filter({ hasText: 'Ava' })).toContainText('tmux crewhall:ava');
  // launch::launch starts Claude Code sessions only; another CLI is refused with the server's message.
  await p.getByRole('button', { name: 'Launch Kate' }).click();
  await expect(page.locator('.toast')).toContainText('Kate runs gemini: start it with `crewhall run kate -- <command>`');
  await expect(p.getByRole('button', { name: 'Launch Kate' })).toBeVisible();
  expect((await calls(request, '/api/stop')).map((c) => c.body)).toEqual([{ worker: 'ava' }]);
  expect((await calls(request, '/api/launch')).map((c) => c.body)).toEqual([{ worker: 'ava' }, { worker: 'kate' }]);
});
