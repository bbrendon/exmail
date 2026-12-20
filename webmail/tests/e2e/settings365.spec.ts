import { expect, test } from '@playwright/test';
import { PASSWORD, USER, startServer, type Server } from './server';

// Round 5 (live 365 captures settings-*, search-filters): the new Settings pages, and the search filters panel closing on Escape.

let server: Server;
test.use({ viewport: { width: 1465, height: 830 } });
test.beforeAll(async () => {
  test.setTimeout(120_000);
  server = await startServer();
});
test.afterAll(async () => {
  await server?.stop();
});

test('Search, Privacy and data, Sync email and Search folders pages; the filters panel closes on Escape', async ({ page }) => {
  await page.goto(`${server.url}/mail/`);
  await page.getByLabel('Email address').fill(USER);
  await page.getByLabel('Password').fill(PASSWORD);
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(page.getByRole('region', { name: 'Navigation pane' })).toBeVisible();

  await page.getByRole('button', { name: 'Settings' }).first().click();
  const dialog = page.getByRole('dialog', { name: 'Settings' });
  await dialog.getByRole('tablist', { name: 'Settings categories' }).getByRole('tab', { name: 'General' }).click();
  await expect(dialog.getByRole('tab')).toContainText(['Account', 'General', 'Mail', 'Calendar', 'People', 'Language and time', 'Appearance', 'Notifications', 'Accessibility', 'Distribution groups', 'Privacy and data', 'Search']);
  await dialog.getByRole('tab', { name: 'Search', exact: true }).click();
  await dialog.getByRole('radio', { name: 'Current folder' }).check();
  await expect.poll(() => page.evaluate(() => localStorage.getItem('exmail.webmail.prefs'))).toContain('"searchScope":"folder"');
  await dialog.getByRole('button', { name: 'Privacy and data settings' }).click();
  await expect(dialog.getByRole('heading', { name: 'Privacy and data', level: 2 })).toBeVisible();
  await dialog.getByRole('button', { name: 'Delete history' }).click();
  await page.getByRole('dialog', { name: 'Delete search history?' }).getByRole('button', { name: 'Delete' }).click();

  await dialog.getByRole('tablist', { name: 'Settings categories' }).getByRole('tab', { name: 'Mail' }).click();
  await dialog.getByRole('tab', { name: 'Sync email', exact: true }).click();
  await dialog.getByRole('button', { name: 'View POP, IMAP, and SMTP settings' }).click();
  await expect(dialog.getByRole('heading', { name: 'POP and IMAP settings' })).toBeVisible();
  await dialog.getByRole('tab', { name: 'Search folders', exact: true }).click();
  await expect(dialog.getByRole('heading', { name: 'Search folders', level: 2 })).toBeVisible();
  await expect(dialog.getByText('No search folders')).toBeVisible();
  await dialog.getByRole('button', { name: 'Close settings' }).click();

  // The default scope is the one chosen above; the panel closes on Escape.
  await page.getByRole('button', { name: /^Search filters, Current folder/ }).click();
  const panel = page.getByRole('group', { name: 'Search filters panel' });
  await expect(panel).toBeVisible();
  await expect(panel.getByRole('button', { name: 'Search', exact: true })).toBeDisabled();
  await panel.getByLabel('From').fill('zed');
  await expect(panel.getByRole('button', { name: 'Search', exact: true })).toBeEnabled();
  await page.keyboard.press('Escape');
  await expect(panel).toBeHidden();
});
