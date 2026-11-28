// Screens of every tab at 1280, 1440 and 390 px in both themes, plus an index page that shows them.
import { writeFileSync, mkdirSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import path from 'node:path';
import { test, expect, live } from './fixtures.mjs';

const DIR = path.join(path.dirname(fileURLToPath(import.meta.url)), 'screens');
const WIDTHS = [1280, 1440, 390];
const THEMES = ['obsidian', 'ivory'];
const TABS = ['Conductor', 'Workers', 'Notes', 'Decisions', 'Tracker', 'Inbox'];
const shots = [];

async function prepare(page, tab) {
  const nav = page.getByRole('navigation', { name: 'Pages' });
  await nav.getByRole('button', { name: new RegExp(tab) }).click();
  if (tab === 'Conductor') {
    await page.getByRole('region', { name: 'Needs you' }).getByRole('button', { name: 'Review hand-over' }).click();
    await expect(page.getByRole('region', { name: 'Hand-over review' })).toBeVisible();
  }
  if (tab === 'Workers') await expect(page.getByRole('region', { name: 'Ava terminal' })).toContainText('9 passed');
  if (tab === 'Notes') {
    await page.getByRole('navigation', { name: 'Files' }).getByRole('button', { name: 'now.md' }).click();
    await expect(page.getByRole('region', { name: 'Preview' }).locator('h1')).toHaveText('Now');
  }
  if (tab === 'Decisions') await expect(page.locator('.drow')).toHaveCount(3);
  if (tab === 'Inbox') await expect(page.locator('.msg').first()).toBeVisible();
}

test.skip(live, 'the screens show the mock server\'s canned data');
test.describe.configure({ mode: 'serial' });

for (const theme of THEMES) {
  for (const width of WIDTHS) {
    test(`screens ${width} px ${theme}`, async ({ page }) => {
      mkdirSync(DIR, { recursive: true });
      await page.setViewportSize({ width, height: width === 390 ? 844 : 900 });
      await page.addInitScript((t) => { try { localStorage.setItem('crewhall-theme', t); } catch {} }, theme);
      // A fixed clock, so the elapsed times in the shots match the mock's task start times.
      await page.clock.install({ time: new Date('2026-11-29T05:10:00Z') });
      for (const tab of TABS) {
        await page.goto('/');
        await prepare(page, tab);
        const file = `${tab.toLowerCase()}-${width}-${theme}.png`;
        await page.screenshot({ path: path.join(DIR, file), fullPage: true, animations: 'disabled' });
        shots.push({ file, tab, width, theme });
      }
    });
  }
}

test.afterAll(() => {
  if (shots.length !== WIDTHS.length * THEMES.length * TABS.length) return;
  const rows = TABS.map((tab) => {
    const cells = THEMES.flatMap((theme) => WIDTHS.map((width) => {
      const f = `${tab.toLowerCase()}-${width}-${theme}.png`;
      return `<figure><a href="${f}"><img src="${f}" alt="${tab}, ${width} px, ${theme}" loading="lazy"></a><figcaption>${width} px · ${theme}</figcaption></figure>`;
    }));
    return `<section><h2>${tab}</h2><div class="row">${cells.join('')}</div></section>`;
  });
  writeFileSync(path.join(DIR, 'index.html'), `<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<title>Crewhall console screens</title>
<style>
body{margin:0;padding:24px 16px;background:#0b0a09;color:#f2ece2;font:14px/20px system-ui,sans-serif}
h1{font:400 26px/32px Georgia,serif;margin:0 0 4px}p{color:#a69d90;margin:0 0 24px}
h2{font:600 11px/14px system-ui,sans-serif;letter-spacing:.12em;text-transform:uppercase;color:#8a8175;margin:24px 0 8px}
.row{display:grid;grid-template-columns:repeat(auto-fill,minmax(220px,1fr));gap:12px}
figure{margin:0;background:#121110;border:1px solid #2e2a26;border-radius:8px;padding:8px}
img{display:block;width:100%;height:220px;object-fit:cover;object-position:top;border-radius:4px}
figcaption{font:500 11px/16px ui-monospace,Menlo,monospace;color:#a69d90;margin-top:6px}
a:focus-visible{outline:2px solid #c9a96e;outline-offset:2px}
</style></head><body>
<h1>Crewhall console (R9)</h1>
<p>Every tab at 1280, 1440 and 390 px in Obsidian and Ivory, from the mock server. Click a shot for the full page.</p>
${rows.join('\n')}
</body></html>
`);
});
