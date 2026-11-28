import { test, expect, calls, live } from './fixtures.mjs';

test.skip(live, 'these specs read the mock server\'s canned data');

const open = async (page, tab) => {
  await page.goto('/');
  await page.getByRole('navigation', { name: 'Pages' }).getByRole('button', { name: new RegExp(tab) }).click();
};

test('Workers: one pane per worker, live text, "not running" on an error, say and zoom', async ({ page, request }) => {
  await open(page, 'Workers');
  const panes = page.locator('.wp');
  await expect(panes).toHaveCount(5);
  const ava = page.getByRole('region', { name: 'Ava terminal' });
  await expect(ava).toContainText('cargo test launch:: 9 passed');
  await expect(ava).toContainText('R5');
  await expect(page.getByRole('region', { name: 'Kate terminal' })).toContainText('not running');

  await ava.getByLabel('Message Ava').fill('Hand over when the gate is green');
  await ava.getByLabel('Message Ava').press('Enter');
  await expect.poll(async () => (await calls(request, '/api/say')).map((c) => c.body)).toEqual([{ worker: 'ava', text: 'Hand over when the gate is green' }]);
  await expect(ava.getByLabel('Message Ava')).toHaveValue('');

  const kate = page.getByRole('region', { name: 'Kate terminal' });
  await kate.getByLabel('Message Kate').fill('Are you there?');
  await kate.getByLabel('Message Kate').press('Enter');
  await expect(page.locator('.toast')).toContainText('Kate is not running');
  await expect(kate.getByLabel('Message Kate')).toHaveValue('Are you there?');

  await ava.getByRole('button', { name: 'Zoom Ava' }).click();
  await expect(panes).toHaveCount(1);
  await page.getByRole('button', { name: 'Back to all workers' }).click();
  await expect(panes).toHaveCount(5);
});

test('Workers: panes poll every 2 s while visible', async ({ page }) => {
  let n = 0;
  page.on('request', (r) => { if (r.url().includes('/api/pane?worker=ava')) n++; });
  await open(page, 'Workers');
  await page.waitForTimeout(4500);
  expect(n).toBeGreaterThanOrEqual(2);
  await page.getByRole('navigation', { name: 'Pages' }).getByRole('button', { name: /Tracker/ }).click();
  const before = n;
  await page.waitForTimeout(2500);
  expect(n).toBe(before);
});

test('Notes: tree, editor, Ctrl+S puts the text, preview, wikilinks, backlinks and search', async ({ page, request }) => {
  await open(page, 'Notes');
  const tree = page.getByRole('navigation', { name: 'Files' });
  await expect(tree.getByRole('button', { name: 'r9-console-ui.md' })).toBeVisible();
  await tree.getByRole('button', { name: 'now.md' }).click();
  const editor = page.getByLabel('Note text');
  await expect(editor).toHaveValue(/Wave two is running/);
  const preview = page.getByRole('region', { name: 'Preview' });
  await expect(preview.locator('h1')).toHaveText('Now');
  await expect(preview.locator('a.wikilink.missing')).toHaveText('ghost');
  await expect(page.getByRole('region', { name: 'Backlinks' })).toContainText('briefs/r9-console-ui.md');

  await editor.fill('# Now\n\nSaved from the console. See [[decisions]].\n');
  await expect(page.locator('.dirty')).toBeVisible();
  await editor.press('Control+s');
  await expect(preview).toContainText('Saved from the console.');
  const puts = await calls(request, '/api/file');
  expect(puts.map((c) => [c.method, c.query, c.body])).toEqual([['PUT', '?path=now.md', { text: '# Now\n\nSaved from the console. See [[decisions]].\n' }]]);

  await preview.getByRole('link', { name: 'decisions' }).click();
  await expect(editor).toHaveValue(/# Decision register/);
  await expect(page.locator('.npath')).toHaveText('decisions.md');

  await page.getByLabel('Search notes').fill('founder');
  await page.getByLabel('Search notes').press('Enter');
  const hit = tree.getByRole('button', { name: /briefs\/r9-console-ui\.md:3/ });
  await expect(hit).toBeVisible();
  await hit.click();
  await expect(page.locator('.npath')).toHaveText('briefs/r9-console-ui.md');
});

test('Notes: a #note= link opens the note on load', async ({ page }) => {
  await page.goto('/#note=protocol.md');
  await expect(page.getByLabel('Note text')).toHaveValue(/# Worker protocol/);
});

test('Decisions: rows, the status filter and Confirm', async ({ page, request }) => {
  await open(page, 'Decisions');
  const rows = page.locator('.drow');
  await expect(rows).toHaveCount(3);
  await page.getByLabel('Status').selectOption('proposed');
  await expect(rows).toHaveCount(1);
  await expect(rows.first()).toContainText('D10');
  await rows.first().getByRole('button', { name: 'Confirm D10' }).click();
  await expect.poll(async () => (await calls(request, '/api/decisions/confirm')).map((c) => c.body)).toEqual([{ id: 'D10' }]);
  await page.getByLabel('Status').selectOption('');
  await expect(rows).toHaveCount(3);
  await expect(page.getByRole('button', { name: 'Confirm D10' })).toHaveCount(0);
  // A partly confirmed status can still be confirmed in full.
  await expect(page.getByRole('button', { name: 'Confirm D2' })).toHaveCount(1);
});

test('Tracker: five columns from report.tasks', async ({ page }) => {
  await open(page, 'Tracker');
  const cols = page.locator('.bcol');
  await expect(cols.locator('.over')).toHaveText(['Running', 'Handed over', 'Sent back', 'Accepted', 'Merged']);
  await expect(cols.nth(0).locator('.tcard')).toHaveCount(2);
  await expect(cols.nth(1)).toContainText('R8');
  await expect(cols.nth(2)).toContainText('R4');
  await expect(cols.nth(3)).toContainText('R6');
  await expect(cols.nth(4)).toContainText('R3');
});

test('Inbox: reader picker, mark read and send', async ({ page, request }) => {
  await open(page, 'Inbox');
  const list = page.getByRole('region', { name: 'Messages' });
  await expect(list).toContainText('Asked to run rm -rf target/');
  await page.getByRole('group', { name: 'Reader' }).getByRole('button', { name: 'conductor' }).click();
  await expect(list).toContainText('Should the bot answer in Banglish or English?');
  await expect(list).not.toContainText('Asked to run rm -rf target/');
  const q = list.locator('.msg').filter({ hasText: 'Banglish' });
  await q.getByRole('button', { name: 'Mark read' }).click();
  await expect(q.getByRole('button', { name: 'Mark read' })).toHaveCount(0);
  await expect(q.locator('.ma')).toHaveText('read');
  expect((await calls(request, '/api/inbox/read')).map((c) => c.body)).toEqual([{ id: '20261129T050600-01', reader: 'conductor' }]);

  const form = page.getByRole('form', { name: 'Send a message' });
  await form.getByLabel('To').selectOption('ben');
  await form.getByLabel('Kind').selectOption('question');
  await form.getByLabel('Task').fill('R7');
  await form.getByLabel('Text').fill('Which chat id is the owner?');
  await form.getByRole('button', { name: 'Send' }).click();
  await expect.poll(async () => (await calls(request, '/api/inbox/send')).map((c) => c.body)).toEqual([{ from: 'owner', to: 'ben', kind: 'question', task: 'R7', body: 'Which chat id is the owner?' }]);
});
