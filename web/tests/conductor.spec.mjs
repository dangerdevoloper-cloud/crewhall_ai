import { test, expect, calls, live } from './fixtures.mjs';

test.skip(live, 'these specs read the mock server\'s canned data');

const queue = (page) => page.getByRole('region', { name: 'Needs you' });
const gate = (page) => page.getByRole('region', { name: 'Gate' });

test('the conductor tab renders the feed, the queue, the workers and the gate from the API', async ({ page }) => {
  await page.goto('/');
  const feed = page.getByRole('region', { name: 'Conductor activity' });
  await expect(feed).toContainText("Build the console from the founder's design.");
  await expect(feed).toContainText('Should the bot answer in Banglish or English?');
  // Newest last: the alert (05:09) comes after the owner's first note (04:50).
  const lines = await feed.locator('.ln').allTextContents();
  expect(lines.findIndex((l) => l.includes('Build the console'))).toBeLessThan(lines.findIndex((l) => l.includes('usage limit')));

  await expect(page.locator('.brand')).toHaveText('◆CREWHALL');
  await expect(page.getByRole('button', { name: /Conductor/ }).first()).toContainText('needs you');
  await expect(page.locator('.sum')).toContainText('1 working');
  await expect(page.locator('.sum')).toContainText('1 waiting');

  await expect(queue(page).locator('.over').first()).toHaveText('Needs you');
  const cards = page.getByRole('region', { name: 'Workers' }).locator('.wcard');
  await expect(cards).toHaveCount(5);
  await expect(cards.filter({ hasText: 'Ava' })).toContainText('R5');
  await expect(cards.filter({ hasText: 'Ava' })).toContainText('Launch workers in tmux windows');
  await expect(cards.filter({ hasText: 'Ava' })).toContainText('working');
  await expect(cards.filter({ hasText: 'Ben' })).toContainText('needs you');
  await expect(cards.filter({ hasText: 'Jack' })).toContainText('hand-over ready');
  await expect(cards.filter({ hasText: 'Ava' })).toContainText(/since \d\d:\d\d/);

  await expect(page.getByRole('list', { name: 'Never done by the conductor or a worker' })).toContainText('Restart a server or a service');
  await expect(gate(page).locator('.step')).toHaveCount(4);
});

test('an owner-only item has both buttons and Decline posts done false', async ({ page, request }) => {
  await page.goto('/');
  const item = queue(page).locator('.qitem').filter({ hasText: 'rm -rf target/' });
  await expect(item).toContainText('only you can do this');
  await expect(item.getByRole('button', { name: 'Done it myself' })).toBeVisible();
  await item.getByRole('button', { name: 'Decline' }).click();
  await expect(queue(page).locator('.qitem').filter({ hasText: 'rm -rf target/' })).toHaveCount(0);
  expect((await calls(request, '/api/owner-only')).map((c) => c.body)).toEqual([{ id: '20261129T050800-01', done: false }]);
});

test('the hand-over review shows six parts and Accept waits for the checkbox', async ({ page, request }) => {
  await page.goto('/');
  await queue(page).locator('.qitem').filter({ hasText: 'Jack' }).getByRole('button', { name: 'Review hand-over' }).click();
  const review = page.getByRole('region', { name: 'Hand-over review' });
  await expect(review.locator('dt')).toHaveText(['What', 'Ran', 'Not run', 'Found', 'Shared', 'Screens']);
  await expect(review).toContainText('verified at b81f04c2e');
  await expect(review).toContainText('feat/r8-web');
  const accept = review.getByRole('button', { name: 'Accept for the gate' });
  await expect(accept).toBeDisabled();
  await review.getByLabel('I looked at the result myself').check();
  await expect(accept).toBeEnabled();
  await review.getByLabel('I looked at the result myself').uncheck();
  await expect(accept).toBeDisabled();
  await review.getByLabel('I looked at the result myself').check();
  await accept.click();
  await expect(review).toBeHidden();
  expect((await calls(request, '/api/accept')).map((c) => c.body)).toEqual([{ task: 'R8' }]);
});

test('Send back asks for a reason and posts it', async ({ page, request }) => {
  await page.goto('/');
  await queue(page).getByRole('button', { name: 'Review hand-over' }).click();
  const review = page.getByRole('region', { name: 'Hand-over review' });
  await review.getByRole('button', { name: 'Send back' }).click();
  await review.getByLabel('Reason').fill('SCREENS is missing the 390 px shots');
  await review.getByRole('button', { name: 'Send it back' }).click();
  await expect(review).toBeHidden();
  expect((await calls(request, '/api/send-back')).map((c) => c.body)).toEqual([{ task: 'R8', reason: 'SCREENS is missing the 390 px shots' }]);
});

test('the mode switch posts and the queue becomes "Only you"', async ({ page, request }) => {
  await page.goto('/');
  const auto = page.getByRole('button', { name: 'Conductor decides' });
  await expect(auto).toHaveAttribute('aria-pressed', 'false');
  await auto.click();
  await expect(auto).toHaveAttribute('aria-pressed', 'true');
  await expect(queue(page).locator('.over').first()).toHaveText('Only you');
  await expect(queue(page)).toContainText('The conductor handles permissions');
  await expect(queue(page).locator('.qitem').filter({ hasText: 'rm -rf target/' })).toHaveCount(1);
  await expect(queue(page).getByRole('button', { name: 'Review hand-over' })).toHaveCount(0);
  expect((await calls(request, '/api/mode')).map((c) => c.body)).toEqual([{ mode: 'auto' }]);
});

test('Merge is disabled when the last gate is red', async ({ page }) => {
  await page.goto('/');
  await expect(gate(page)).toContainText('red');
  await expect(gate(page).locator('.step').filter({ hasText: 'tests' })).toContainText('exit 101');
  await expect(gate(page).locator('.step').filter({ hasText: 'e2e' })).toContainText('not run');
  await expect(gate(page).locator('.step').filter({ hasText: 'fmt' })).toContainText('passed');
  await expect(gate(page).getByRole('button', { name: /Merge into main/ })).toBeDisabled();
  await expect(gate(page).getByRole('button', { name: 'Run gate' })).toBeEnabled();
});

test.describe('with a green gate', () => {
  test.use({ scenario: { gate: 'green' } });
  test('Run gate posts the accepted tasks and Merge posts', async ({ page, request }) => {
    await page.goto('/');
    await gate(page).getByRole('button', { name: 'Run gate' }).click();
    await expect(gate(page)).toContainText('green');
    const merge = gate(page).getByRole('button', { name: /Merge into main/ });
    await expect(merge).toBeEnabled();
    await merge.click();
    await expect(page.locator('.toast')).toContainText('Merged into main');
    expect((await calls(request, '/api/gate')).map((c) => c.body)).toEqual([{ tasks: ['R6'] }]);
    expect(await calls(request, '/api/merge')).toHaveLength(1);
  });
});

test.describe('with main frozen', () => {
  test.use({ scenario: { gate: 'green', frozen: true } });
  test('a banner shows and Merge stays disabled', async ({ page }) => {
    await page.goto('/');
    await expect(page.getByRole('alert')).toContainText('cargo test failed on main');
    await expect(gate(page).getByRole('button', { name: /Merge into main/ })).toBeDisabled();
  });
});

test('a message to the conductor goes to its inbox', async ({ page, request }) => {
  await page.goto('/');
  await page.getByLabel('Message the conductor').fill('Start R10 after R8 merges');
  await page.getByLabel('Message the conductor').press('Enter');
  await expect(page.getByRole('region', { name: 'Conductor activity' })).toContainText('Start R10 after R8 merges');
  expect((await calls(request, '/api/inbox/send')).map((c) => c.body)).toEqual([{ from: 'owner', to: 'conductor', kind: 'note', body: 'Start R10 after R8 merges' }]);
});

test('the theme toggle is remembered', async ({ page }) => {
  await page.goto('/');
  await expect(page.locator('html')).not.toHaveClass(/ivory/);
  await page.getByRole('button', { name: 'Ivory' }).click();
  await expect(page.locator('html')).toHaveClass(/ivory/);
  await page.reload();
  await expect(page.locator('html')).toHaveClass(/ivory/);
  await expect(page.getByRole('button', { name: 'Obsidian' })).toBeVisible();
});

test('the page stacks at 390 px with no sideways scroll', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  for (const tab of ['Conductor', 'Workers', 'Notes', 'Decisions', 'Tracker', 'Inbox']) {
    await page.goto('/');
    await page.getByRole('navigation', { name: 'Pages' }).getByRole('button', { name: new RegExp(tab) }).click();
    await page.waitForTimeout(150);
    const wide = await page.evaluate(() => document.documentElement.scrollWidth);
    expect(wide, `${tab} fits 390 px`).toBeLessThanOrEqual(390);
  }
});
