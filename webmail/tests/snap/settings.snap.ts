// Settings dialog, search filters and folder permissions snapshots (tests/snap/README.md). Scenario names and scopes
// match the 365 reference captures: settings pages are snapped without the nav tabs, heading "Settings", search box
// and close button (the content pane), settings-nav as the whole dialog.
import { test, type Page } from '@playwright/test';
import type { Server } from '../e2e/server';
import { dismiss, signIn, snap, startSeeded } from './lib';

let server: Server;
test.beforeAll(async () => {
  test.setTimeout(120_000);
  server = await startSeeded();
});
test.afterAll(async () => server?.stop());

const PANE = '[role="dialog"][aria-label="Settings"] [role="tabpanel"]';

async function openSettings(page: Page): Promise<void> {
  await page.getByRole('button', { name: 'Settings' }).first().click();
  await page.getByRole('dialog', { name: 'Settings' }).waitFor();
}

async function gotoPage(page: Page, category: string, label: string): Promise<void> {
  const dialog = page.getByRole('dialog', { name: 'Settings' });
  await dialog.getByRole('tablist', { name: 'Settings categories' }).getByRole('tab', { name: category }).click();
  await dialog.getByRole('tab', { name: label, exact: true }).click({ timeout: 2000 });
  await page.waitForTimeout(500);
}

const GENERAL: [string, string][] = [
  ['settings-general-language-and-time', 'Language and time'],
  ['settings-general-accessibility', 'Accessibility'],
  ['settings-general-distribution-groups', 'Distribution groups'],
  ['settings-general-privacy-and-data', 'Privacy and data'],
  ['settings-general-search', 'Search'],
];
const MAIL: [string, string][] = [
  ['settings-mail-message-list', 'Message List'],
  ['settings-mail-reading-pane', 'Reading Pane'],
  ['settings-mail-folder-pane', 'Folder pane'],
  ['settings-mail-compose', 'Compose'],
  ['settings-mail-rules', 'Rules'],
  ['settings-mail-conditional-formatting', 'Conditional formatting'],
  ['settings-mail-sweep', 'Sweep'],
  ['settings-mail-junk-email', 'Junk email'],
  ['settings-mail-quick-steps', 'Quick steps'],
  ['settings-mail-customize-actions', 'Customize actions'],
  ['settings-mail-message-handling', 'Message handling'],
  ['settings-mail-forwarding', 'Forwarding'],
  ['settings-mail-retention-policies', 'Retention policies'],
  ['settings-mail-attachments', 'Attachments'],
  ['settings-mail-quick-parts', 'Quick Parts'],
  ['settings-mail-templates', 'Templates'],
  ['settings-mail-smart-suggestions', 'Smart suggestions'],
  ['settings-mail-search-folders', 'Search folders'],
  ['settings-mail-sync-email', 'Sync email'],
  ['settings-mail-groups', 'Groups'],
];

test('settings pages', async ({ page }) => {
  await signIn(page, server, 'classic');
  await openSettings(page);
  await page.getByRole('dialog', { name: 'Settings' }).getByRole('tablist', { name: 'Settings categories' }).getByRole('tab', { name: 'General' }).click();
  await snap(page, 'settings-nav', 'dialog');
  for (const [scenario, label] of GENERAL) {
    try {
      await gotoPage(page, 'General', label);
      await snap(page, scenario, PANE);
    } catch (e) {
      console.log('missing page', scenario);
    }
  }
  for (const [scenario, label] of MAIL) {
    try {
      await gotoPage(page, 'Mail', label);
      await snap(page, scenario, PANE);
    } catch (e) {
      console.log('missing page', scenario);
    }
  }
});

test('search filters', async ({ page }) => {
  await signIn(page, server, 'classic');
  const box = page.getByRole('combobox', { name: 'Search' }).first();
  await box.click();
  await page.waitForTimeout(300);
  await page.getByRole('button', { name: 'Search filters' }).first().click().catch(() => {});
  await snap(page, 'search-filters', '[role="dialog"][aria-label="Search filters panel"], [aria-label="Search filters panel"]');
  await dismiss(page);
});
// dialog-permissions moved to bugs.snap.ts (the Inbox folder menu is the folder-menu popover).
