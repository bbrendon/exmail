// Round 6 bug checks and snapshots (tests/snap/README.md). Scenario names match the 365 captures; the asserts guard the fixes.
import { copyFileSync, mkdirSync, mkdtempSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { expect, test, type Page } from '@playwright/test';
import { USER, deliver, startServer, type Server } from '../e2e/server';
import { dismiss, signIn, snap } from './lib';

let server: Server;
const FONTS = join(process.env.WEBMAIL_REF || '/srv/exchange/analysis/raw/webmail-ref', 'fonts');
test.beforeAll(async () => {
  test.setTimeout(120_000);
  const assets = mkdtempSync(join(tmpdir(), 'snap-assets-'));
  mkdirSync(join(assets, 'fonts/segoeui-westeuropean'), { recursive: true });
  for (const w of ['light', 'semilight', 'regular', 'semibold', 'bold']) {
    for (const ext of ['woff2', 'woff']) copyFileSync(join(FONTS, `assets__mail__fonts__v1__fonts__segoeui-westeuropean__segoeui-${w}.${ext}`), join(assets, `fonts/segoeui-westeuropean/segoeui-${w}.${ext}`));
  }
  server = await startServer(`assets_dir = ${JSON.stringify(assets)}`);
  for (const [s, b] of [['Lunch on Friday?', 'Are you free?'], ['Build is green again', 'The nightly build passed.'], ['Quarterly numbers', 'Attached are the numbers.']]) {
    const raw = ['From: Carol Sender <carol@example.net>', `To: Bob Example <${USER}>`, `Subject: ${s}`, `Date: ${new Date().toUTCString()}`, `Message-ID: <${Math.random().toString(36).slice(2)}@example.net>`, 'Content-Type: text/plain; charset=utf-8', '', b, ''].join('\r\n');
    await deliver(server.smtpPort, USER, 'carol@example.net', raw);
  }
});
test.afterAll(async () => server?.stop());

const ribbon = (page: Page) => page.getByRole('region', { name: 'Ribbon' });
const rows = (page: Page) => page.getByRole('option');

test('search filters panel stays inside the window, under the search box', async ({ page }) => {
  await page.setViewportSize({ width: 1702, height: 890 });
  await signIn(page, server, 'classic');
  await page.getByRole('combobox', { name: 'Search' }).first().click();
  await page.getByRole('button', { name: 'Search filters' }).first().click();
  const panel = page.getByRole('group', { name: 'Search filters panel' });
  await expect(panel).toBeVisible();
  const p = (await panel.boundingBox())!;
  const b = (await page.getByTestId('mail-search-box').boundingBox())!;
  expect(p.x).toBeGreaterThanOrEqual(0);
  expect(p.x + p.width).toBeLessThanOrEqual(1702);
  expect(Math.abs(p.x - b.x)).toBeLessThan(2);
  await dismiss(page);
});

test('row menu fits a 890px window without scrolling; Clear flag is enabled on a flagged message', async ({ page }) => {
  await page.setViewportSize({ width: 1702, height: 890 });
  await signIn(page, server, 'classic');
  await rows(page).nth(1).click();
  await ribbon(page).getByRole('button', { name: 'Flag', exact: true }).click();
  await page.waitForTimeout(500);
  await rows(page).nth(1).click({ button: 'right' });
  const menu = page.getByTestId('message-menu');
  await expect(menu).toBeVisible();
  const scroll = await menu.evaluate((e) => e.scrollHeight - e.clientHeight);
  expect(scroll).toBeLessThanOrEqual(0);
  const box = (await menu.boundingBox())!;
  expect(box.y + box.height).toBeLessThanOrEqual(890);
  await menu.getByRole('menuitem', { name: 'Flag', exact: true }).hover();
  await expect(page.getByRole('menuitem', { name: 'Clear flag' })).toBeEnabled();
  await dismiss(page);
  // The ribbon's Flag options and the reading pane's menu agree.
  await ribbon(page).getByRole('button', { name: 'Expand to see flag options' }).click();
  await expect(page.getByRole('menuitem', { name: 'Clear flag' })).toBeEnabled();
  await dismiss(page);
});

test('Help is enabled and opens the keyboard shortcuts; the New menu is 174px wide; File has Account info', async ({ page }) => {
  await signIn(page, server, 'classic');
  await rows(page).first().click();
  await ribbon(page).getByRole('button', { name: 'New', exact: true }).waitFor();
  await ribbon(page).getByRole('button', { name: 'Expand to see more New options' }).click();
  const w = (await page.getByRole('menuitem', { name: 'Mail', exact: true }).boundingBox())!.width;
  expect(w).toBeGreaterThanOrEqual(174);
  await dismiss(page);
  await ribbon(page).getByRole('button', { name: 'File', exact: true }).click();
  await expect(page.getByRole('menu').getByRole('menuitem').first()).toHaveText('Account info');
  await page.getByRole('menuitem', { name: 'Account info' }).click();
  await expect(page.getByRole('dialog', { name: 'Settings' })).toBeVisible();
  await expect(page.getByRole('heading', { name: 'Email account' }).first()).toBeVisible();
  await dismiss(page);
  await ribbon(page).getByRole('tab', { name: 'Help', exact: true }).click();
  const help = ribbon(page).getByRole('button', { name: 'Help', exact: true });
  await expect(help).toBeEnabled();
  await help.click();
  await expect(page.getByRole('dialog', { name: /shortcuts/i })).toBeVisible();
  await dismiss(page);
});

test('calendar View > Time scale sets the slot length', async ({ page }) => {
  await signIn(page, server, 'classic');
  await page.getByRole('navigation', { name: 'left-rail-appbar' }).getByRole('button', { name: 'Calendar' }).click();
  await ribbon(page).getByRole('tab', { name: 'View', exact: true }).click();
  const split = ribbon(page).getByRole('button', { name: 'Split view' });
  await expect(split).toBeDisabled(); // one calendar shown
  await ribbon(page).getByRole('button', { name: 'Time scale' }).click();
  await expect(page.getByRole('menu').locator('[role^=menuitem]')).toHaveText(['1 hour', '30 minutes', '15 minutes', '10 minutes', '6 minutes', '5 minutes']);
  await page.getByRole('menu').locator('[role^=menuitem]', { hasText: '10 minutes' }).click();
  await ribbon(page).getByRole('button', { name: 'Time scale' }).click();
  await expect(page.getByRole('menu').locator('[role^=menuitem][aria-checked=true]')).toHaveText('10 minutes');
  await page.getByRole('menu').locator('[role^=menuitem]', { hasText: '30 minutes' }).click();
});

test('settings headings fit their label; information buttons are 14px', async ({ page }) => {
  await signIn(page, server, 'classic');
  await page.getByRole('button', { name: 'Settings' }).first().click();
  const dialog = page.getByRole('dialog', { name: 'Settings' });
  await dialog.waitFor();
  await dialog.getByRole('tablist', { name: 'Settings categories' }).getByRole('tab', { name: 'Mail' }).click();
  await dialog.getByRole('tab', { name: 'Message List', exact: true }).click();
  await page.waitForTimeout(500);
  const label = page.locator('h3 > span').first();
  await expect(label).toBeVisible();
  const h = (await label.locator('xpath=..').boundingBox())!;
  const l = (await label.boundingBox())!;
  expect(l.width).toBeLessThan(h.width - 100);
  const fs = await page.getByRole('button', { name: 'information' }).first().evaluate((e) => getComputedStyle(e).fontSize);
  expect(fs).toBe('14px');
  await dismiss(page);
});

test('dialog-permissions', async ({ page }) => {
  await signIn(page, server, 'classic');
  const nav = page.getByRole('region', { name: 'Navigation pane' });
  await nav.locator('[data-section="mailbox"] [data-folder="inbox"] .fui-TreeItemLayout').first().click({ button: 'right' });
  await page.getByTestId('folder-menu').getByRole('menuitem', { name: 'Sharing and permissions' }).click();
  const dlg = page.getByRole('dialog', { name: /Permissions for the Inbox folder/ });
  await dlg.waitFor();
  await page.waitForTimeout(500);
  expect((await dlg.boundingBox())!.height).toBeGreaterThanOrEqual(780);
  await snap(page, 'dialog-permissions', 'dialog');
});
