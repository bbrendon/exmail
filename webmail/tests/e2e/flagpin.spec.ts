import { expect, test, type Page } from '@playwright/test';
import { PASSWORD, USER, deliver, startServer, type Server } from './server';

// Pin, Mark complete / Clear flag and Ignore (Stop ignoring) in the message list: Exchange keeps the pin as PidTagRenewTime,
// the complete flag as PidTagFlagStatus 1 and the ignored conversation as an IPM.ConversationAction message.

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
const order = (page: Page) => list(page).getByRole('option').evaluateAll((els) => els.map((e) => e.textContent ?? ''));

test('pin puts a message first with a pin icon, mark complete shows a check, ignore moves the conversation to Deleted Items', async ({ page }) => {
  await deliver(server.smtpPort, USER, 'carol@example.net', mail('Oldest note', 'Carol <carol@example.net>', 'Mon, 14 Dec 2026 08:00:00 +0000'));
  await deliver(server.smtpPort, USER, 'dan@example.net', mail('Middle note', 'Dan <dan@example.net>', 'Mon, 14 Dec 2026 09:00:00 +0000'));
  await deliver(server.smtpPort, USER, 'erin@example.net', mail('Newest note', 'Erin <erin@example.net>', 'Mon, 14 Dec 2026 10:00:00 +0000'));
  await signIn(page);
  await expect(list(page).getByRole('option')).toHaveCount(3);
  expect((await order(page))[0]).toContain('Newest note');

  // Pin from the context menu: the message moves to the top and shows the pin.
  await row(page, 'Oldest note').click({ button: 'right' });
  await page.getByTestId('message-menu').getByRole('menuitem', { name: 'Pin', exact: true }).click();
  await expect(row(page, 'Oldest note').getByLabel('Pinned')).toBeVisible();
  await expect.poll(async () => (await order(page))[0]).toContain('Oldest note');

  // Unpin from the hover actions: back in date order.
  await row(page, 'Oldest note').hover();
  await row(page, 'Oldest note').getByRole('button', { name: 'Unpin' }).click();
  await expect(row(page, 'Oldest note').getByLabel('Pinned')).toHaveCount(0);
  await expect.poll(async () => (await order(page))[0]).toContain('Newest note');

  // Mark complete: the check shows in the row; Clear flag takes it away.
  await row(page, 'Middle note').click({ button: 'right' });
  await page.getByRole('menuitem', { name: 'Flag', exact: true }).click();
  await page.getByRole('menuitem', { name: 'Mark complete' }).click();
  await expect(row(page, 'Middle note').getByLabel('Complete')).toBeVisible();
  await row(page, 'Middle note').click({ button: 'right' });
  await page.getByRole('menuitem', { name: 'Flag', exact: true }).click();
  await page.getByRole('menuitem', { name: 'Clear flag' }).click();
  await expect(row(page, 'Middle note').getByLabel('Complete')).toHaveCount(0);

  // Ignore asks first; Cancel changes nothing, the confirmation moves the conversation to Deleted Items.
  await row(page, 'Newest note').click({ button: 'right' });
  await page.getByTestId('message-menu').getByRole('menuitem', { name: 'Advanced actions' }).click();
  await page.getByRole('menuitem', { name: 'Ignore', exact: true }).click();
  const dialog = page.getByTestId('ignore-dialog');
  await expect(dialog).toBeVisible();
  await dialog.getByRole('button', { name: 'Cancel' }).click();
  await expect(row(page, 'Newest note')).toBeVisible();
  await row(page, 'Newest note').click({ button: 'right' });
  await page.getByTestId('message-menu').getByRole('menuitem', { name: 'Advanced actions' }).click();
  await page.getByRole('menuitem', { name: 'Ignore', exact: true }).click();
  await page.getByTestId('ignore-dialog').getByRole('button', { name: 'Ignore conversation' }).click();
  await expect(row(page, 'Newest note')).toHaveCount(0);

  // New mail of the ignored conversation goes to Deleted Items too; Stop ignoring brings the messages back to the Inbox.
  await deliver(server.smtpPort, USER, 'erin@example.net', mail('Re: Newest note', 'Erin <erin@example.net>', 'Mon, 14 Dec 2026 11:00:00 +0000'));
  const nav = page.getByRole('region', { name: 'Navigation pane' });
  await nav.locator('[data-section="mailbox"]').getByRole('treeitem', { name: /^Deleted Items/ }).click();
  await expect(row(page, 'Newest note').first()).toBeVisible();
  await row(page, 'Newest note').first().click({ button: 'right' });
  await page.getByTestId('message-menu').getByRole('menuitem', { name: 'Advanced actions' }).click();
  await page.getByRole('menuitem', { name: 'Stop ignoring' }).click();
  await nav.locator('[data-section="mailbox"]').getByRole('treeitem', { name: /^Inbox/ }).click();
  await expect(row(page, 'Newest note').first()).toBeVisible();
});
