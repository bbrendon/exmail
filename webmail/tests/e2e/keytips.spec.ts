import { expect, test, type Page } from '@playwright/test';
import { PASSWORD, USER, deliver, startServer, type Server } from './server';

// Keytips (Settings > General > Accessibility): Alt shows the ribbon's key tips, typing them runs the command
// (365: owa.AppBoot RibbonKeytipLayer and ribbonIdKeytipStringMap; analysis/95-webmail.md §7.39).

let server: Server;
test.use({ viewport: { width: 1465, height: 830 } });

test.beforeAll(async () => {
  test.setTimeout(120_000);
  server = await startServer();
});
test.afterAll(async () => server?.stop());

const list = (page: Page) => page.getByRole('listbox', { name: 'Message list' });
const tips = (page: Page) => page.getByTestId('keytip');

async function signIn(page: Page, keytips: boolean) {
  await page.goto(`${server.url}/mail/`);
  await page.evaluate((on) => localStorage.setItem('exmail.webmail.prefs', JSON.stringify({ keytips: on, ribbon: 'classic' })), keytips);
  await page.reload();
  await page.getByLabel('Email address').fill(USER);
  await page.getByLabel('Password').fill(PASSWORD);
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(page.getByRole('tab', { name: 'Home' })).toBeVisible();
}

test('Alt shows the tab keytips, the letters run commands, Escape and Alt leave', async ({ page }) => {
  await deliver(server.smtpPort, USER, 'carol@example.net', ['From: Carol <carol@example.net>', `To: ${USER}`, 'Subject: Keytip one', 'Message-ID: <kt1@example.net>', '', 'Body.'].join('\r\n'));
  await signIn(page, true);
  await expect(list(page).getByRole('option', { name: /Keytip one/ })).toBeVisible();
  await list(page).getByRole('option', { name: /Keytip one/ }).click();
  await expect(tips(page)).toHaveCount(0);

  // Alt alone: the tabs' keytips (Home H, View V, Help E).
  await page.keyboard.press('Alt');
  await expect(tips(page)).toHaveText(['H', 'V', 'E']);
  // Escape leaves; Alt again shows them; Alt once more leaves.
  await page.keyboard.press('Escape');
  await expect(tips(page)).toHaveCount(0);
  await page.keyboard.press('Alt');
  await expect(tips(page)).toHaveCount(3);
  await page.keyboard.press('Alt');
  await expect(tips(page)).toHaveCount(0);

  // V: the View tab opens and shows its commands' keytips; Z opens the Zoom menu.
  await page.keyboard.press('Alt');
  await page.keyboard.press('v');
  await expect(page.getByRole('tab', { name: 'View' })).toHaveAttribute('aria-selected', 'true');
  await expect(tips(page).first()).toBeVisible();
  expect(await tips(page).evaluateAll((els) => els.map((e) => e.getAttribute('data-keytip')))).toEqual(expect.arrayContaining(['V', 'Z', 'D']));
  await page.keyboard.press('z');
  await expect(tips(page)).toHaveCount(0);
  await expect(page.getByRole('menuitem', { name: 'Zoom in' })).toBeVisible();
  await page.keyboard.press('Escape');

  // H, D: Home > Delete deletes the selected message.
  await page.getByRole('tab', { name: 'Home' }).click();
  await list(page).getByRole('option', { name: /Keytip one/ }).click();
  await page.keyboard.press('Alt');
  await page.keyboard.press('h');
  await expect(tips(page).filter({ hasText: /^D$/ })).toHaveCount(1);
  await page.keyboard.press('d');
  await expect(list(page).getByRole('option', { name: /Keytip one/ })).toHaveCount(0);
});

test('with Keytips off Alt shows nothing', async ({ page }) => {
  await signIn(page, false);
  await page.keyboard.press('Alt');
  await expect(tips(page)).toHaveCount(0);
});
