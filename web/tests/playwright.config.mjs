import { defineConfig } from '@playwright/test';

// Against a running `crewhall notepad`, set CREWHALL_URL; otherwise the mock server is started on PORT.
const PORT = 7431;
const external = process.env.CREWHALL_URL;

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
  },
  webServer: external
    ? undefined
    : { command: `node mock-server.mjs ${PORT}`, url: `http://127.0.0.1:${PORT}/api/report`, reuseExistingServer: false },
});
