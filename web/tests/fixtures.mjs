// Shared test setup: a fresh mock state per test, a guard that the page makes no request off its own origin,
// and a check that every POST and PUT the page sends carries `X-Crewhall: 1`.
// With CREWHALL_URL set the specs run against a real `crewhall notepad`: there is no mock state to reset or read.
import { test as base, expect } from '@playwright/test';

export const live = !!process.env.CREWHALL_URL;

export const test = base.extend({
  scenario: [{}, { option: true }],
  page: async ({ page, request, scenario, baseURL }, use) => {
    if (!live) await request.post('/__reset', { data: scenario });
    const foreign = [];
    const unmarked = [];
    page.on('request', (r) => {
      if (!r.url().startsWith(baseURL)) foreign.push(r.url());
      if (r.method() !== 'GET' && r.headers()['x-crewhall'] !== '1') unmarked.push(`${r.method()} ${r.url()}`);
    });
    await use(page);
    expect(foreign, 'requests off the page origin').toEqual([]);
    expect(unmarked, 'writes without X-Crewhall: 1').toEqual([]);
    if (live) return;
    const writes = await (await request.get('/__posts')).json();
    for (const w of writes) expect(w.crewhall, `${w.method} ${w.path} carries X-Crewhall: 1`).toBe('1');
  },
});

export { expect };

/** The recorded POST/PUT calls to `path` (mock only). */
export async function calls(request, path) {
  const all = await (await request.get('/__posts')).json();
  return all.filter((c) => c.path === path);
}
