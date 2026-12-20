import { expect, test, type Page } from '@playwright/test';
import { PASSWORD, USER, startServer, type Server } from './server';

// Settings of round 6 (analysis/95-webmail.md §7.32): the default font and format of Mail > Compose reach the compose form,
// and the choices of Message handling, Junk email and Accessibility are stored where OWA keeps them.

let server: Server;

test.use({ viewport: { width: 1465, height: 830 } });

test.beforeAll(async () => {
  test.setTimeout(120_000);
  server = await startServer();
});

test.afterAll(async () => {
  await server?.stop();
});

async function signIn(page: Page) {
  await page.goto(`${server.url}/mail/`);
  await page.getByLabel('Email address').fill(USER);
  await page.getByLabel('Password').fill(PASSWORD);
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(page.getByRole('button', { name: 'New mail' }).first()).toBeVisible();
}

async function openPage(page: Page, category: string, label: string) {
  await page.getByRole('button', { name: 'Settings' }).first().click();
  const dialog = page.getByRole('dialog', { name: 'Settings' });
  await dialog.getByRole('tablist', { name: 'Settings categories' }).getByRole('tab', { name: category }).click();
  await dialog.getByRole('tab', { name: label, exact: true }).click();
  return dialog;
}

const page_ = (page: Page, name: string) => page.evaluate(async (n) => (await fetch(`/mail/api/v1/me/settings/${n}`)).json(), name);

test('the default font and format of Compose are used by a new message', async ({ page }) => {
  await signIn(page);
  let dialog = await openPage(page, 'Mail', 'Compose');
  await dialog.getByRole('button', { name: 'Bold' }).click();
  await dialog.getByRole('button', { name: 'Underline' }).click();
  await expect.poll(async () => (await page_(page, 'compose')).fontFlags).toBe(5);
  await dialog.getByRole('button', { name: 'Close' }).click();

  // HTML (the default format): the first line carries the default font.
  await page.getByRole('button', { name: 'New mail' }).first().click();
  let body = page.getByRole('textbox', { name: 'Message body' });
  await expect(body).toBeVisible();
  const style = await body.locator('div').first().getAttribute('style');
  expect(style).toContain('font-weight: bold');
  expect(style).toContain('text-decoration: underline');
  await page.reload();
  await expect(page.getByRole('region', { name: 'Navigation pane' })).toBeVisible();

  // Plain text: a new message starts in plain text, without formatting (the ribbon's Switch to plain text mode).
  dialog = await openPage(page, 'Mail', 'Compose');
  await dialog.getByRole('combobox', { name: 'Compose message format' }).click();
  await page.getByRole('option', { name: 'Plain text' }).click();
  await expect.poll(async () => (await page_(page, 'compose')).format).toBe('plainText');
  await dialog.getByRole('button', { name: 'Close' }).click();
  await page.getByRole('button', { name: 'New mail' }).first().click();
  body = page.getByRole('textbox', { name: 'Message body' }).last();
  await expect(body).toBeVisible();
  await expect(body.locator('[style*="font-weight"]')).toHaveCount(0);
});

test('message handling, junk email and accessibility are OWA options', async ({ page }) => {
  await signIn(page);
  let dialog = await openPage(page, 'Mail', 'Message handling');
  await dialog.getByRole('radio', { name: 'Open the previous item' }).check();
  await expect.poll(async () => (await page_(page, 'messageHandling')).afterMoveOrDelete).toBe('previous');
  await dialog.getByRole('tab', { name: 'Junk email', exact: true }).click();
  await dialog.getByRole('radio', { name: 'Always show pictures from the web in messages' }).check();
  await dialog.getByRole('button', { name: 'Save' }).click();
  await expect.poll(async () => (await page_(page, 'junkEmail')).blockExternalContent).toBe(false);
  await dialog.getByRole('tablist', { name: 'Settings categories' }).getByRole('tab', { name: 'General' }).click();
  await dialog.getByRole('tab', { name: 'Accessibility', exact: true }).click();
  await dialog.getByRole('checkbox', { name: 'Ask senders to write accessible content' }).check();
  await expect.poll(async () => (await page_(page, 'accessibility')).preferAccessibleContent).toBe(true);
  dialog = page.getByRole('dialog', { name: 'Settings' });
  await expect(dialog.getByRole('checkbox', { name: 'Show keytips when you press the Alt key' })).not.toBeChecked();
});
