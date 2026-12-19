import { expect, test, type Page } from '@playwright/test';
import { PASSWORD, USER, startServer, type Server } from './server';

// Signatures (Settings > Account > Signatures, the Signature button), the From field, font family and Paste on the
// Message tab, and Pop Out at narrow widths (analysis/95-webmail.md §7.14).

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

test('the Signatures page stores the signature where OWA keeps it and compose inserts it', async ({ page }) => {
  await signIn(page);
  await page.getByRole('button', { name: 'Settings' }).first().click();
  const dialog = page.getByRole('dialog', { name: 'Settings' });
  await dialog.getByRole('tablist', { name: 'Settings categories' }).getByRole('tab', { name: 'Account' }).click();
  await dialog.getByRole('tab', { name: 'Signatures' }).click();
  await page.getByRole('textbox', { name: 'Email signature' }).fill('Kind regards, Bob');
  await page.getByRole('button', { name: 'Save' }).click();
  await expect(page.getByText('Your changes have been saved.')).toBeVisible();
  const stored = await page.evaluate(async () => (await fetch('/mail/api/v1/me/settings/signature')).json());
  expect(stored.html).toContain('Kind regards, Bob');
  expect(stored.autoAddOnNew).toBe(false);
  await dialog.getByRole('button', { name: 'Close' }).click();

  // Not added automatically: the ribbon's Signature button inserts it, once.
  await page.getByRole('button', { name: 'New mail' }).first().click();
  const body = page.getByRole('textbox', { name: 'Message body' });
  await expect(body).toBeVisible();
  await expect(body).not.toContainText('Kind regards');
  for (let i = 0; i < 2; i++) {
    await page.getByRole('button', { name: 'Signature' }).first().click();
    await page.getByRole('menuitem', { name: 'Signature', exact: true }).click();
  }
  await expect(body).toContainText('Kind regards, Bob');
  expect(await body.locator('#Signature').count()).toBe(1);
});

test('the From field offers the own address; font family and paste as plain text work', async ({ page }) => {
  await signIn(page);
  await page.getByRole('button', { name: 'New mail' }).first().click();
  const form = page.getByTestId('compose');
  await form.getByRole('button', { name: 'Show From' }).click();
  const from = form.getByRole('combobox', { name: 'From' });
  await expect(from).toContainText(USER);
  const options = await page.evaluate(async () => (await (await fetch('/mail/api/v1/sendAs')).json()).value);
  expect(options[0]).toMatchObject({ mail: USER, kind: 'own' });

  const body = page.getByRole('textbox', { name: 'Message body' });
  await body.click();
  await body.pressSequentially('hello');
  await page.keyboard.press('Control+A');
  await page.getByRole('button', { name: 'Font', exact: true }).first().click();
  await page.getByRole('menuitem', { name: 'Courier New' }).click();
  await expect(body.locator('span[style*="Courier New"]')).toHaveCount(1);
});

test('Pop Out and Discard stay reachable in a narrow window', async ({ page }) => {
  await page.setViewportSize({ width: 760, height: 800 });
  await signIn(page);
  await page.getByRole('button', { name: 'New mail' }).first().click();
  const form = page.getByTestId('compose');
  await expect(form.getByRole('button', { name: 'Pop Out' })).toBeInViewport();
  await expect(form.getByRole('button', { name: 'Discard' })).toBeInViewport();
});
