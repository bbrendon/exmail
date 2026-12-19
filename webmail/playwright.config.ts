import { defineConfig } from '@playwright/test';
import { existsSync } from 'node:fs';

// End-to-end tests against a locally built exmail (EXMAIL_BIN, default ../target/debug/exmail), which must have been
// built after `npm run build` so that it embeds webmail/dist. The browser: PLAYWRIGHT_CHROMIUM, else the system's
// /usr/bin/chromium when present, else Playwright's own (`npx playwright install chromium`).
const chromium = process.env.PLAYWRIGHT_CHROMIUM || (existsSync('/usr/bin/chromium') ? '/usr/bin/chromium' : undefined);

export default defineConfig({
  testDir: 'tests/e2e',
  timeout: 90_000,
  workers: 1,
  forbidOnly: true,
  reporter: 'list',
  use: {
    browserName: 'chromium',
    ignoreHTTPSErrors: true,
    viewport: { width: 1440, height: 900 },
    launchOptions: {
      executablePath: chromium,
      // Chromium's sandbox refuses to run as root (e.g. inside `unshare -r`).
      args: process.getuid?.() === 0 ? ['--no-sandbox'] : [],
    },
    trace: 'retain-on-failure',
  },
});
