import { expect, test, type Page } from '@playwright/test';
import { PASSWORD, USER, deliver, startServer, type Server } from './server';

// Message commands (analysis/95-webmail.md §7.13): the reading pane's single message card with its "..." menu, the rows'
// context menu (Copy, Rules, Block, Download, Find related, View), the Home ribbon's Ignore / Report / Block / Meeting /
// Print / Undo, the View tab's Zoom, Light Reading Pane and Density, and the File menu.

let server: Server;
test.use({ viewport: { width: 1465, height: 830 } });

test.beforeAll(async () => {
  test.setTimeout(120_000);
  server = await startServer();
});
test.afterAll(async () => {
  await server?.stop();
});

function mail(subject: string, body: string, from: string): string {
  return [`From: ${from}`, `To: Bob Example <${USER}>`, `Subject: ${subject}`, `Date: ${new Date().toUTCString()}`, '', body].join('\r\n');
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

test('the reading pane has one message card; the menus offer 365s message commands', async ({ page }) => {
  test.setTimeout(120_000);
  await deliver(server.smtpPort, USER, 'carol@example.net', mail('Quarterly numbers', 'The figures are attached.', 'Carol Sender <carol@example.net>'));
  await deliver(server.smtpPort, USER, 'dan@example.net', mail('Second note', 'Hello again.', 'Dan Diner <dan@example.net>'));
  await signIn(page);
  await row(page, 'Quarterly numbers').click();
  const pane = page.getByRole('main', { name: 'Reading Pane' });
  // One subject, one card with the sender once, and the actions on the card.
  await expect(pane.getByRole('heading', { name: 'Quarterly numbers' })).toHaveCount(1);
  await expect(pane.getByTestId('reading-sender')).toHaveCount(1);
  await expect(pane.getByTestId('reading-sender')).toHaveText('Carol Sender');
  const tools = pane.getByRole('toolbar', { name: 'Message actions' });
  await expect(tools.getByRole('button')).toHaveCount(4);
  await tools.getByRole('button', { name: 'More actions' }).click();
  const names = await page.getByRole('menuitem').allTextContents();
  expect(names.slice(0, 3)).toEqual(['Reply', 'Reply all', 'Forward']);
  expect(names).toEqual(expect.arrayContaining(['Delete', 'Report junk', 'Report phishing', 'Block sender', 'Print', 'View']));
  await page.getByRole('menuitem', { name: 'View', exact: true }).click();
  await page.getByRole('menuitem', { name: 'View message source' }).click();
  const src = page.getByTestId('message-source');
  await expect(src).toContainText('Subject: Quarterly numbers');
  await src.getByRole('button', { name: 'Close' }).click();

  // The rows' menu: Copy to a folder (the message stays), Download as EML, Find related.
  await row(page, 'Second note').click({ button: 'right' });
  const menu = page.getByTestId('message-menu');
  await menu.getByRole('menuitem', { name: 'Copy' }).click();
  await page.getByRole('menuitem', { name: 'Drafts' }).click();
  await expect(page.getByTestId('message-notice')).toHaveText('Message copied');
  await expect(row(page, 'Second note')).toHaveCount(1);
  await row(page, 'Second note').click({ button: 'right' });
  await menu.getByRole('menuitem', { name: 'Download' }).click();
  const download = page.waitForEvent('download');
  await page.getByRole('menuitem', { name: 'Download as EML' }).click();
  expect((await download).suggestedFilename()).toBe('Second note.eml');
  await row(page, 'Quarterly numbers').click({ button: 'right' });
  await menu.getByRole('menuitem', { name: 'Find related' }).click();
  await page.getByRole('menuitem', { name: 'Messages from this sender' }).click();
  await expect(page).toHaveURL(/search=from%3Acarol%40example\.net/);
  await expect(list(page).getByRole('option')).toHaveCount(1);
});

test('Home ribbon: Block, Undo of a delete; View tab: Density, Zoom; File menu', async ({ page }) => {
  test.setTimeout(120_000);
  await deliver(server.smtpPort, USER, 'erin@example.net', mail('Block me', 'Spam spam.', 'Eve Spammer <eve@example.net>'));
  await deliver(server.smtpPort, USER, 'dan@example.net', mail('Delete me', 'Bye.', 'Dan Diner <dan@example.net>'));
  await signIn(page);
  const r = ribbon(page);
  await expect(r.getByRole('button', { name: 'Undo', exact: true })).toBeDisabled();
  await row(page, 'Delete me').click();
  await r.getByRole('button', { name: 'Delete', exact: true }).click();
  await expect(row(page, 'Delete me')).toHaveCount(0);
  await r.getByRole('button', { name: /^Undo/ }).click();
  await expect(row(page, 'Delete me')).toHaveCount(1);

  await row(page, 'Block me').click();
  await r.getByRole('button', { name: 'Block', exact: true }).click();
  await page.getByRole('menuitem', { name: 'Block sender', exact: true }).click();
  await expect(page.getByTestId('message-notice')).toHaveText('Sender blocked');

  await r.getByRole('tab', { name: 'View' }).click();
  await r.getByRole('button', { name: 'Density' }).click();
  await page.getByRole('menuitemcheckbox', { name: 'Compact' }).click();
  await r.getByRole('button', { name: 'Density' }).click();
  await expect(page.getByRole('menuitemcheckbox', { name: 'Compact' })).toHaveAttribute('aria-checked', 'true');
  await page.keyboard.press('Escape');
  await r.getByRole('button', { name: 'Zoom' }).click();
  await page.getByRole('menuitem', { name: 'Zoom in' }).click();
  await row(page, 'Block me').click();
  await expect(page.getByTitle('Message body').first()).toBeVisible();

  await r.getByRole('button', { name: 'File' }).click();
  await expect(page.getByRole('menuitem')).toHaveText(['New mail', 'Print', 'Save as EML', 'Open in new window', 'Settings']);
  await page.getByRole('menuitem', { name: 'Settings' }).click();
  await expect(page.getByRole('dialog')).toBeVisible();
});
