// The conductor's conversation column (R18b, D26): GET /api/conductor polled every 2 s on the Conductor tab.
import { test, expect, live } from './fixtures.mjs';

test.skip(live, 'these specs read the mock server\'s canned transcript');

const conv = (page) => page.getByRole('region', { name: 'Conductor conversation' });
const lines = (page) => conv(page).locator('.ln');
const entry = (i, text = `Step ${i} of the plan.`) => ({ at: '2026-11-29T05:03:00Z', who: 'conductor', text });

test('owner, conductor and tool lines show from the transcript, escaped', async ({ page }) => {
  await page.goto('/');
  await expect(lines(page)).toHaveCount(5);
  await expect(conv(page).locator('.ln.k-you').first()).toContainText('/crewhall:start settings page banao, dark mode soho');
  await expect(conv(page).locator('.ln.k-cond').first()).toContainText('Conductor on. crew/ is ready');
  await expect(conv(page).locator('.ln.k-sub')).toHaveText(/tool: Bash crewhall launch ava/);
  await expect(conv(page).locator('.ln.k-cond').first().locator('.ft')).toHaveText(/· \d\d:\d\d/);
  // Markup in the transcript is text, never elements.
  await expect(conv(page)).toContainText('ok, R3 accept koro <b>now</b>');
  await expect(conv(page).locator('b')).toHaveCount(0);
  // The inbox feed stays beside it.
  await expect(page.getByRole('region', { name: 'Conductor activity' })).toContainText("Build the console from the founder's design.");
});

test('a masked secret shows as •••', async ({ page }) => {
  await page.goto('/');
  await expect(conv(page).locator('.ln').filter({ hasText: 'TELEGRAM_TOKEN' })).toHaveText(/TELEGRAM_TOKEN=•••/);
});

test('new entries append once, and a new session starts the column again', async ({ page, request }) => {
  await page.goto('/');
  await expect(lines(page)).toHaveCount(5);
  await request.post('/__conductor', { data: { entries: [entry(1, 'Ava handed over R3 at 4f2a91c.'), { at: '2026-11-29T05:03:05Z', who: 'tool', text: 'tool: Read crew/briefs/r3.md' }] } });
  await expect(lines(page)).toHaveCount(7);
  await expect(lines(page).nth(5)).toContainText('Ava handed over R3 at 4f2a91c.');
  await expect(lines(page).last()).toContainText('tool: Read crew/briefs/r3.md');
  // Two more polls bring nothing new: nothing repeats.
  await page.waitForTimeout(4500);
  await expect(lines(page)).toHaveCount(7);

  await request.post('/__conductor', { data: { session: 's2', entries: [entry(1, 'A fresh conductor session.')] } });
  await expect(lines(page)).toHaveCount(1);
  await expect(lines(page).first()).toContainText('A fresh conductor session.');
});

test('the column follows new lines, and stays put once the owner scrolls up', async ({ page, request }) => {
  await page.goto('/');
  await expect(lines(page)).toHaveCount(5);
  await request.post('/__conductor', { data: { entries: Array.from({ length: 40 }, (_, i) => entry(i)) } });
  await expect(lines(page)).toHaveCount(45);
  const scroll = conv(page).locator('.scroll');
  await expect(lines(page).last()).toBeInViewport();

  // Scroll up a little and note where a visible line sits.
  const seen = await scroll.evaluate((el) => {
    el.scrollTop = -300;
    const box = el.getBoundingClientRect();
    const line = [...el.querySelectorAll('.ln')].find((l) => { const r = l.getBoundingClientRect(); return r.top > box.top && r.bottom < box.bottom; });
    return line.querySelector('.t').firstChild.textContent;
  });
  const marker = lines(page).filter({ hasText: seen });
  await expect(marker).toBeInViewport();
  const y = (await marker.boundingBox()).y;
  await request.post('/__conductor', { data: { entries: [entry(100, 'Arrived while scrolled up.')] } });
  await expect(lines(page)).toHaveCount(46);
  expect(Math.abs((await marker.boundingBox()).y - y)).toBeLessThanOrEqual(2);
  await expect(lines(page).last()).not.toBeInViewport();

  // Back at the bottom, it follows again.
  await scroll.evaluate((el) => { el.scrollTop = 0; });
  await request.post('/__conductor', { data: { entries: [entry(101, 'Followed at the bottom.')] } });
  await expect(lines(page)).toHaveCount(47);
  await expect(lines(page).last()).toBeInViewport();
});

test('at most 200 lines are kept, the newest', async ({ page, request }) => {
  await page.goto('/');
  await expect(lines(page)).toHaveCount(5);
  await request.post('/__conductor', { data: { entries: Array.from({ length: 220 }, (_, i) => entry(i)) } });
  await expect(lines(page).last()).toContainText('Step 219 of the plan.');
  await expect(lines(page)).toHaveCount(200);
});

test.describe('before the conductor starts', () => {
  test.use({ scenario: { conductor: false } });
  test('the column says so', async ({ page }) => {
    await page.goto('/');
    await expect(conv(page)).toContainText('The conductor has not started yet.');
    await expect(lines(page)).toHaveCount(0);
  });
});

test('the mode label reads Ask me for ask, and Founder once the switch sets founder', async ({ page }) => {
  await page.goto('/');
  const sline = page.locator('#csline');
  await expect(sline).toContainText('Ask me');
  const founder = page.getByRole('group', { name: 'Who decides' }).getByRole('button', { name: 'Founder' });
  await founder.click();
  await expect(founder).toHaveAttribute('aria-pressed', 'true');
  await expect(sline).toContainText('Founder');
  await expect(sline).not.toContainText('Ask me');
});

test.describe('in founder mode', () => {
  test.use({ scenario: { mode: 'founder' } });
  test('the label reads Founder and the queue is "Only you"', async ({ page }) => {
    await page.goto('/');
    await expect(page.locator('#csline')).toContainText('Founder');
    await expect(page.getByRole('button', { name: 'Founder' })).toHaveAttribute('aria-pressed', 'true');
    await expect(page.getByRole('button', { name: 'Ask me' })).toHaveAttribute('aria-pressed', 'false');
    await expect(page.getByRole('region', { name: 'Needs you' }).locator('.over').first()).toHaveText('Only you');
  });
});
