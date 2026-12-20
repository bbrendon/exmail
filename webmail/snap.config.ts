import { defineConfig } from '@playwright/test';
import base from './playwright.config';

// UI snapshots of /mail/ for the comparison with live 365 (tests/snap/README.md). Not part of the e2e suite: run with
//   EXMAIL_BIN=<exmail> npx playwright test -c snap.config.ts [file]
// The viewport is the one the 365 reference captures were taken at (1457x812).
export default defineConfig({
  ...base,
  testDir: 'tests/snap',
  testMatch: /.*\.snap\.ts$/,
  timeout: 300_000,
  use: { ...base.use, viewport: { width: 1457, height: 812 } },
});
