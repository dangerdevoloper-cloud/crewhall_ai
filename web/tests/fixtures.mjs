// Shared test setup: a fresh mock state per test, a guard that the page makes no request off its own origin,
// and a check after each test that every POST and PUT carried `X-Crewhall: 1`.
import { test as base, expect } from '@playwright/test';

export const test = base.extend({
  scenario: [{}, { option: true }],
  page: async ({ page, request, scenario, baseURL }, use) => {
    await request.post('/__reset', { data: scenario });
    const foreign = [];
    page.on('request', (r) => { if (!r.url().startsWith(baseURL)) foreign.push(r.url()); });
    await use(page);
    expect(foreign, 'requests off the page origin').toEqual([]);
    const writes = await (await request.get('/__posts')).json();
    for (const w of writes) expect(w.crewhall, `${w.method} ${w.path} carries X-Crewhall: 1`).toBe('1');
  },
});

export { expect };

/** The recorded POST/PUT calls to `path`. */
export async function calls(request, path) {
  const all = await (await request.get('/__posts')).json();
  return all.filter((c) => c.path === path);
}
