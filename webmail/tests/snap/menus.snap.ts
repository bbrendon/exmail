// Context-menu and reading-pane-header snapshots (tests/snap/README.md). Scenario names and scopes match the 365 captures.
import { expect, test, type Page } from '@playwright/test';
import { USER, deliver, type Server } from '../e2e/server';
import { dismiss, signIn, snap, startSeeded } from './lib';

let server: Server;
test.beforeAll(async () => {
  test.setTimeout(120_000);
  server = await startSeeded();
  await deliver(server.smtpPort, USER, 'carol@example.net', ['From: Dan <dan@example.net>', `To: ${USER}`, 'Subject: Archive me', `Date: ${new Date().toUTCString()}`, '', 'x'].join('\r\n'));
});
test.afterAll(async () => server?.stop());

const nav = (page: Page) => page.getByRole('region', { name: 'Navigation pane' });
const rows = (page: Page) => page.getByRole('option');

/** Reads the 2nd row (so it is read, "Mark as unread" as in the 365 capture), then right-clicks it. */
async function rowMenu(page: Page): Promise<void> {
  await rows(page).nth(1).click();
  await page.waitForTimeout(500);
  await rows(page).nth(1).click({ button: 'right' });
  await expect(page.getByTestId('message-menu')).toBeVisible();
}

/** Opens the submenu `name` of the open row menu and snaps the last open menu. */
async function sub(page: Page, scenario: string, name: string): Promise<void> {
  await page.getByTestId('message-menu').getByRole('menuitem', { name, exact: true }).hover();
  await page.waitForTimeout(500);
  await snap(page, scenario, await lastMenuSelector(page));
}

/** A selector for the last open menu (a fresh attribute marks it, the snap script takes selectors). */
async function lastMenuSelector(page: Page): Promise<string> {
  await page.evaluate(() => {
    const m = [...document.querySelectorAll('[role=menu]')];
    document.querySelectorAll('[data-snap-last]').forEach((e) => e.removeAttribute('data-snap-last'));
    m[m.length - 1]?.setAttribute('data-snap-last', '1');
  });
  return '[data-snap-last]';
}

let archived = false;
test.beforeEach(async ({ page }) => {
  test.setTimeout(60_000);
  await signIn(page, server, 'classic');
  await expect(rows(page).nth(2)).toBeVisible();
  if (!archived) {
    // 365 lists Archive among the recent folders: make the folder once (Exchange makes it on first use).
    await page.getByRole('option', { name: /Archive me/ }).click({ button: 'right' });
    await page.getByTestId('message-menu').getByRole('menuitem', { name: 'Archive', exact: true }).click();
    await expect(rows(page)).toHaveCount(3);
    archived = true;
  }
  await expect(rows(page).nth(2)).toBeVisible();
});

test('menu-row', async ({ page }) => {
  await rowMenu(page);
  await snap(page, 'menu-row', '[data-testid=message-menu] [role=menu]');
});

for (const [scenario, item] of [
  ['menu-row-move', 'Move'],
  ['menu-row-copy', 'Copy'],
  ['menu-row-categorize', 'Categorize'],
  ['menu-row-flag', 'Flag'],
  ['menu-row-rules', 'Rules'],
  ['menu-row-block', 'Block'],
  ['menu-row-download', 'Download'],
  ['menu-row-findrelated', 'Find related'],
  ['menu-row-view', 'View'],
  ['menu-row-advanced', 'Advanced actions'],
] as const) {
  test(scenario, async ({ page }) => {
    await rowMenu(page);
    await sub(page, scenario, item);
  });
}

async function folderMenu(page: Page, name: string, section: 'mailbox' | 'favorites'): Promise<void> {
  await nav(page).locator(`[data-section="${section}"] [data-folder="${name}"] .fui-TreeItemLayout`).first().click({ button: 'right' });
  await expect(page.getByTestId('folder-menu')).toBeVisible();
}

test('menu-folder-inbox', async ({ page }) => {
  await folderMenu(page, 'inbox', 'mailbox');
  await snap(page, 'menu-folder-inbox', '[data-testid=folder-menu] [role=menu]');
});

test('menu-folder-user', async ({ page }) => {
  await nav(page).locator('[data-section="mailbox"] .fui-TreeItemLayout').first().click({ button: 'right' });
  await page.getByTestId('folder-menu').getByRole('menuitem', { name: 'Create new folder' }).click();
  await nav(page).getByRole('textbox', { name: 'New folder name' }).fill('Projects');
  await nav(page).getByRole('textbox', { name: 'New folder name' }).press('Enter');
  const f = nav(page).getByRole('treeitem', { name: /Projects/ }).first();
  await expect(f).toBeVisible();
  await f.locator('.fui-TreeItemLayout').first().click({ button: 'right' });
  await expect(page.getByTestId('folder-menu')).toBeVisible();
  await snap(page, 'menu-folder-user', '[data-testid=folder-menu] [role=menu]');
});

test('menu-folder-favorites', async ({ page }) => {
  await folderMenu(page, 'inbox', 'favorites');
  await snap(page, 'menu-folder-favorites', '[data-testid=folder-menu] [role=menu]');
});

test('menu-readingpane-more', async ({ page }) => {
  await rows(page).nth(1).click();
  const bar = page.getByRole('toolbar', { name: 'Message actions' });
  await expect(bar).toBeVisible();
  await bar.getByRole('button', { name: 'More message actions' }).click();
  await snap(page, 'menu-readingpane-more', await lastMenuSelector(page));
});

test('readingpane-actions', async ({ page }) => {
  await rows(page).nth(1).click();
  await expect(page.getByRole('toolbar', { name: 'Message actions' })).toBeVisible();
  await snap(page, 'readingpane-actions', '[role=toolbar][aria-label="Message actions"]');
  await dismiss(page);
});
