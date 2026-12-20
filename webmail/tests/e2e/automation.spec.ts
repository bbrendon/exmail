import { expect, test, type Page } from '@playwright/test';
import { PASSWORD, USER, deliver, startServer, type Server } from './server';

// Sweep, Quick steps, Conditional formatting and the Flag submenu (analysis/95-webmail.md §7.20). The dialogs' texts are 365's.

let server: Server;

test.use({ viewport: { width: 1465, height: 830 } });

test.beforeAll(async () => {
  test.setTimeout(120_000);
  server = await startServer();
});

test.afterAll(async () => {
  await server?.stop();
});

function mail(subject: string, from: string, date: string): string {
  return [`From: ${from}`, `To: Bob Example <${USER}>`, `Subject: ${subject}`, `Date: ${date}`, '', `Body of ${subject}.`].join('\r\n');
}

async function signIn(page: Page) {
  await page.goto(`${server.url}/mail/`);
  await page.getByLabel('Email address').fill(USER);
  await page.getByLabel('Password').fill(PASSWORD);
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(page.getByRole('listbox', { name: 'Message list' })).toBeVisible();
}

const list = (page: Page) => page.getByRole('listbox', { name: 'Message list' });
const row = (page: Page, subject: string) => list(page).getByRole('option', { name: new RegExp(subject) });
const ribbon = (page: Page) => page.getByRole('region', { name: 'Ribbon' });

test('Flag submenu sets the follow-up flag; Sweep deletes all messages of a sender', async ({ page }) => {
  await deliver(server.smtpPort, USER, 'spam@example.net', mail('Spam one', 'Spam <spam@example.net>', 'Mon, 14 Dec 2026 08:00:00 +0000'));
  await deliver(server.smtpPort, USER, 'spam@example.net', mail('Spam two', 'Spam <spam@example.net>', 'Mon, 14 Dec 2026 09:00:00 +0000'));
  await deliver(server.smtpPort, USER, 'pal@example.net', mail('Keep me', 'Pal <pal@example.net>', 'Mon, 14 Dec 2026 10:00:00 +0000'));
  await signIn(page);
  await expect(list(page).getByRole('option')).toHaveCount(3);

  // Flag > Tomorrow.
  await row(page, 'Keep me').click({ button: 'right' });
  await page.getByRole('menuitem', { name: 'Flag', exact: true }).click();
  await expect(page.getByRole('menuitemradio')).toHaveText(['Today', 'Tomorrow', 'This week', 'Next week', 'No date', 'Custom']);
  await expect(page.getByRole('menuitem', { name: 'Add reminder' })).toBeVisible();
  await page.getByRole('menuitemradio', { name: 'Tomorrow' }).click();
  await expect(row(page, 'Keep me').getByLabel('Flagged')).toBeVisible();

  // Sweep: delete all messages from the sender.
  await row(page, 'Spam one').click();
  await ribbon(page).getByRole('button', { name: 'Sweep', exact: true }).click();
  const dialog = page.getByTestId('sweep-dialog');
  await expect(dialog.getByText('Use Sweep to quickly delete, archive, or move unwanted email in your Inbox from a particular sender.')).toBeVisible();
  await dialog.getByRole('button', { name: 'OK' }).click();
  await expect(row(page, 'Spam one')).toHaveCount(0);
  await expect(row(page, 'Spam two')).toHaveCount(0);
  await expect(row(page, 'Keep me')).toHaveCount(1);
});

test('a quick step made in Settings runs from the ribbon; conditional formatting colours the row', async ({ page }) => {
  await deliver(server.smtpPort, USER, 'boss@example.net', mail('Quarterly plan', 'Boss <boss@example.net>', 'Mon, 14 Dec 2026 11:00:00 +0000'));
  await signIn(page);
  await ribbon(page).getByRole('button', { name: 'More quick steps', exact: true }).click();
  await page.getByRole('menuitem', { name: 'Create new quick step' }).click();
  const dialog = page.getByRole('dialog', { name: 'Settings' });
  const editor = page.getByTestId('quickstep-editor');
  await expect(editor).toBeVisible();
  await editor.getByLabel('Name your quick step').fill('Read it');
  await editor.getByRole('button', { name: 'Save' }).click();
  await expect(dialog.getByRole('list', { name: 'Quick steps list' })).toContainText('Read it');

  // Conditional formatting: rows from the boss turn red.
  await dialog.getByRole('tablist', { name: 'Settings categories' }).getByRole('tab', { name: 'Mail' }).click();
  await dialog.getByRole('tab', { name: 'Conditional formatting', exact: true }).click();
  await dialog.getByRole('button', { name: 'Add rule', exact: true }).click();
  const fmt = page.getByTestId('format-editor');
  await fmt.getByLabel('Name your rule').fill('Boss');
  await fmt.getByLabel('From contains').fill('boss@example.net');
  await fmt.getByRole('button', { name: 'Save' }).click();
  await expect(dialog.getByRole('list', { name: 'Conditional formatting rules' })).toContainText('Boss');
  await dialog.getByRole('button', { name: /Close|Dismiss/ }).first().click();
  await expect(row(page, 'Quarterly plan')).toHaveCSS('color', 'rgb(197, 15, 31)');

  // The quick step marks the message read.
  await expect(row(page, 'Quarterly plan')).toHaveAttribute('data-unread', /.*/);
  await row(page, 'Quarterly plan').click({ modifiers: ['Control'] });
  await ribbon(page).getByRole('radio', { name: 'Read it' }).click();
  await expect(row(page, 'Quarterly plan')).not.toHaveAttribute('data-unread', /.*/);
});
