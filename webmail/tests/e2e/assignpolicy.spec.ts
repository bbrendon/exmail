import { expect, test, type Page } from '@playwright/test';
import { PASSWORD, USER, cmdlet, deliver, startServer, type Server } from './server';

// "Assign policy" (365 Advanced actions of a message, folder menu): the personal tags of the mailbox's retention policy
// (provisioned by the Managed Folder Assistant), the one in effect checked, "Use parent folder policy" clears it.

let server: Server;

test.use({ viewport: { width: 1465, height: 830 } });

test.beforeAll(async () => {
  test.setTimeout(120_000);
  server = await startServer();
  cmdlet(server, 'New-RetentionPolicyTag', 'Keep one year', '-Type', 'Personal', '-AgeLimitForRetention', '365', '-RetentionAction', 'DeleteAndAllowRecovery', '-RetentionEnabled', '$true');
  cmdlet(server, 'New-RetentionPolicy', 'Staff', '-RetentionPolicyTagLinks', 'Keep one year');
  cmdlet(server, 'Set-Mailbox', USER, '-RetentionPolicy', 'Staff');
  cmdlet(server, 'Start-ManagedFolderAssistant', USER);
  await deliver(server.smtpPort, USER, 'carol@example.net', ['From: Carol <carol@example.net>', `To: ${USER}`, 'Subject: Policy me', `Date: ${new Date().toUTCString()}`, '', 'x'].join('\r\n'));
});

test.afterAll(async () => {
  await server?.stop();
});

async function signIn(page: Page) {
  await page.goto(`${server.url}/mail/`);
  await page.getByLabel('Email address').fill(USER);
  await page.getByLabel('Password').fill(PASSWORD);
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(page.getByRole('listbox').first()).toBeVisible();
}

test('Assign policy on a message and on a folder', async ({ page }) => {
  await signIn(page);
  const row = page.getByRole('option', { name: /Policy me/ });
  await row.click({ button: 'right' });
  await page.getByRole('menuitem', { name: 'Advanced actions' }).hover();
  await page.getByRole('menuitem', { name: 'Assign policy' }).click();
  const tag = page.getByRole('menuitemradio', { name: 'Keep one year' });
  await expect(tag).toBeVisible();
  await expect(page.getByRole('menuitemradio', { name: 'Use parent folder policy' })).toHaveAttribute('aria-checked', 'true');
  const set = page.waitForResponse((r) => r.url().includes('/retentionPolicy') && r.request().method() === 'POST');
  await tag.click();
  expect((await set).status()).toBe(200);

  // Reopened: the tag is the checked one.
  await row.click({ button: 'right' });
  await page.getByRole('menuitem', { name: 'Advanced actions' }).hover();
  await page.getByRole('menuitem', { name: 'Assign policy' }).click();
  await expect(page.getByRole('menuitemradio', { name: 'Keep one year' })).toHaveAttribute('aria-checked', 'true');
  const clear = page.waitForResponse((r) => r.url().includes('/retentionPolicy') && r.request().method() === 'POST');
  await page.getByRole('menuitemradio', { name: 'Use parent folder policy' }).click();
  expect((await clear).status()).toBe(200);

  // The folder menu of the Inbox.
  await page.getByRole('region', { name: 'Navigation pane' }).locator('[data-section="mailbox"]').getByRole('treeitem', { name: /^Inbox/ }).click({ button: 'right' });
  await page.getByTestId('folder-menu').getByRole('menuitem', { name: 'Assign policy' }).click();
  const fset = page.waitForResponse((r) => /mailFolders\/.+\/retentionPolicy/.test(r.url()) && r.request().method() === 'POST');
  await page.getByRole('menuitemradio', { name: 'Keep one year' }).click();
  expect((await fset).status()).toBe(200);
});
