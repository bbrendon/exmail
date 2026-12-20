// Ribbon snapshots (tests/snap/README.md). Scenario names match the 365 reference captures.
import { copyFileSync, mkdirSync, mkdtempSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test, type Page } from '@playwright/test';
import { USER, deliver, startServer, type Server } from '../e2e/server';
import { dismiss, signIn, snap } from './lib';

let server: Server;
// The server gets 365's Segoe UI (the reference captures' font; `[webmail] assets_dir`), so text widths are 365's.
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
const tab = (page: Page, name: string) => ribbon(page).getByRole('tab', { name, exact: true }).click();
/** Selects the first message so the commands that need one are enabled (as in the 365 captures). */
async function select(page: Page): Promise<void> {
  await page.getByRole('option').first().click();
  await page.waitForTimeout(300);
}
const rail = (page: Page, name: string) => page.getByRole('navigation', { name: 'left-rail-appbar' }).getByRole('button', { name }).click();

test('mail ribbons, Classic', async ({ page }) => {
  await signIn(page, server, 'classic');
  await select(page);
  await snap(page, 'ribbon-classic-home', 'ribbon');
  await tab(page, 'View');
  await snap(page, 'ribbon-classic-view', 'ribbon');
  await tab(page, 'Help');
  await snap(page, 'ribbon-classic-help', 'ribbon');
  await tab(page, 'Home');
  // Ribbon dropdowns and the File and New menus.
  for (const [name, scenario] of [
    ['Expand to see more New options', 'menu-new'],
    ['Expand to see more block options', 'menu-ribbon-block'],
    ['Expand to see flag options', 'menu-ribbon-flag'],
    ['More quick steps', 'menu-ribbon-quicksteps'],
    ['Move', 'menu-ribbon-move'],
    ['File', 'menu-file'],
  ]) {
    try {
      await ribbon(page).getByRole('button', { name, exact: true }).click({ timeout: 3000 });
      await snap(page, scenario, 'menu');
    } catch (e) {
      console.log(`scenario ${scenario}: ${String(e).split('\n')[0]}`);
    }
    await dismiss(page);
  }
});

test('mail ribbons, Simplified', async ({ page }) => {
  await signIn(page, server, 'simplified');
  await select(page);
  await snap(page, 'ribbon-simplified-home', 'ribbon');
  await tab(page, 'View');
  await snap(page, 'ribbon-simplified-view', 'ribbon');
});

test('calendar and people ribbons', async ({ page }) => {
  await signIn(page, server, 'classic');
  // The 365 capture had a calendar filter on (its button reads "Filter applied").
  await page.evaluate(() => localStorage.setItem('wm.calendar.filter', JSON.stringify({ kind: 'meetings' })));
  await rail(page, 'Calendar');
  await page.waitForTimeout(500);
  await ribbon(page).getByRole('button', { name: 'Work week', exact: true }).click(); // the 365 capture was taken in Work week
  await snap(page, 'calendar-ribbon-home', 'ribbon');
  await tab(page, 'View');
  await snap(page, 'calendar-ribbon-view', 'ribbon');
  await rail(page, 'People');
  await page.waitForTimeout(500);
  await snap(page, 'people-ribbon-home', 'ribbon');
});

test('compose ribbons', async ({ page }) => {
  await signIn(page, server, 'classic');
  await ribbon(page).getByRole('button', { name: 'New', exact: true }).click();
  await page.waitForTimeout(600);
  await snap(page, 'compose-ribbon-message', 'ribbon');
  for (const [t, scenario] of [['Insert', 'compose-ribbon-insert'], ['Format text', 'compose-ribbon-format'], ['Options', 'compose-ribbon-options']]) {
    await tab(page, t);
    await snap(page, scenario, 'ribbon');
  }
});
