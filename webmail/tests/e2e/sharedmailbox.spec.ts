import { expect, test, type Page } from '@playwright/test';
import { PASSWORD, USER, USER_B, cmdlet, deliver, startServer, type Server } from './server';

// A mailbox the user has full access to: listed in the folder pane, opened as `/mail/<address>/` in its own tab.

let server: Server;

test.beforeAll(async () => {
  test.setTimeout(120_000);
  server = await startServer();
});

test.afterAll(async () => {
  await server?.stop();
});

const mail = (subject: string) => [`From: Carol <carol@example.net>`, `To: ${USER_B}`, `Subject: ${subject}`, '', `Body of ${subject}.`].join('\r\n');
const pane = (page: Page) => page.getByRole('region', { name: 'Navigation pane' });
const list = (page: Page) => page.getByRole('listbox', { name: 'Message list' });

async function signIn(page: Page, path = '/mail/') {
  await page.goto(`${server.url}${path}`);
  await page.getByLabel('Email address').fill(USER);
  await page.getByLabel('Password').fill(PASSWORD);
  await page.getByRole('button', { name: 'Sign in', exact: true }).click();
}

test('without access another mailbox is refused and none is listed', async ({ page }) => {
  await signIn(page, `/mail/${USER_B}/`);
  await expect(page.getByRole('alert')).toHaveText("You don't have permission to open this mailbox.");
  await page.getByRole('link', { name: 'Go to your own mailbox' }).click();
  await expect(pane(page).locator('[data-section="mailbox"]')).toBeVisible();
  await expect(pane(page).locator('[data-section="shared"]')).toHaveCount(0);
});

test('a shared mailbox is listed, opens in a new tab and updates live', async ({ page, context }) => {
  cmdlet(server, 'Add-MailboxPermission', '-Identity', USER_B, '-User', USER, '-AccessRights', 'FullAccess');
  await deliver(server.smtpPort, USER_B, 'carol@example.net', mail('First for Erin'));
  await signIn(page);
  const entry = pane(page).locator('[data-section="shared"]').getByRole('treeitem', { name: /Erin Attendee/ });
  await expect(entry).toBeVisible();
  await expect(list(page).getByRole('option')).toHaveCount(0);

  const [shared] = await Promise.all([context.waitForEvent('page'), entry.click()]);
  await expect(shared).toHaveURL(new RegExp(`/mail/${USER_B}/`));
  await expect(pane(shared).locator('[data-section="mailbox"]').first()).toContainText(USER_B);
  await expect(pane(shared).locator('[data-section="shared"]')).toHaveCount(0);
  const row = list(shared).getByRole('option', { name: /First for Erin/ });
  await row.click();
  await expect(shared).toHaveURL(new RegExp(`/mail/${USER_B}/inbox`));
  await expect(shared.getByRole('main', { name: 'Reading Pane' })).toContainText('First for Erin');
  // A folder click and a reload stay in that mailbox.
  await pane(shared).locator('[data-section="mailbox"]').getByRole('treeitem', { name: /^Sent Items/ }).click();
  await expect(shared).toHaveURL(new RegExp(`/mail/${USER_B}/sentitems`));
  await shared.goBack();
  await shared.reload();
  await expect(list(shared).getByRole('option', { name: /First for Erin/ })).toBeVisible();
  // New mail shows by itself: the event stream is that mailbox's.
  await deliver(server.smtpPort, USER_B, 'carol@example.net', mail('Second for Erin'));
  await expect(list(shared).getByRole('option', { name: /Second for Erin/ })).toBeVisible({ timeout: 10_000 });
});
