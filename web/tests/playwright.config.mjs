import { defineConfig } from '@playwright/test';
import { existsSync } from 'node:fs';
import { homedir } from 'node:os';
import path from 'node:path';

// Against a running `crewhall notepad`, set CREWHALL_URL; otherwise the mock server is started on PORT.
const PORT = 7431;
const external = process.env.CREWHALL_URL;

// Where Chromium's system libraries were unpacked into the Playwright cache instead of installed with sudo,
// point the browser at them; elsewhere this does nothing.
const syslibs = path.join(homedir(), '.cache/ms-playwright/syslibs/root/usr/lib/x86_64-linux-gnu');
const launchOptions = existsSync(syslibs)
  ? { env: { ...process.env, LD_LIBRARY_PATH: [syslibs, process.env.LD_LIBRARY_PATH].filter(Boolean).join(':') } }
  : {};

export default defineConfig({
  testDir: '.',
  testMatch: /.*\.spec\.mjs$/,
  // The mock keeps one shared state, so the specs run one at a time.
  workers: 1,
  fullyParallel: false,
  reporter: 'list',
  use: {
    baseURL: external || `http://127.0.0.1:${PORT}`,
    browserName: 'chromium',
    viewport: { width: 1440, height: 900 },
    launchOptions,
  },
  webServer: external
    ? undefined
    : { command: `node mock-server.mjs ${PORT}`, url: `http://127.0.0.1:${PORT}/api/report`, reuseExistingServer: false },
});
