import { expect, test, type Page } from '@playwright/test';
import { PASSWORD, USER, deliver, startServer, type Server } from './server';

// The message list's group header: no count, and the "Header action menu" acting on every message of the group
// (365: owa.AppBoot MailListGroupHeader; analysis/95-webmail.md §7.35).

let server: Server;
test.use({ viewport: { width: 1465, height: 830 } });

const TOTAL = 112; // more than one page (100) of the list: the menu must still reach the messages of the second one.

test.beforeAll(async () => {
  test.setTimeout(240_000);
  server = await startServer();
  for (let i = 0; i < TOTAL; i++) {
    const raw = [`From: Carol Sender <carol@example.net>`, `To: Bob Example <${USER}>`, `Subject: Group message ${i}`, `Date: ${new Date().toUTCString()}`, `Message-ID: <g${i}@example.net>`, '', `Body ${i}`, ''].join('\r\n');
    await deliver(server.smtpPort, USER, 'carol@example.net', raw);
  }
});
test.afterAll(async () => server?.stop());

async function signIn(page: Page) {
  await page.goto(`${server.url}/mail/`);
  await page.getByLabel('Email address').fill(USER);
  await page.getByLabel('Password').fill(PASSWORD);
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(page.getByRole('listbox', { name: 'Message list' })).toBeVisible();
}

test('group header: collapse, menu items, actions on the whole group', async ({ page }) => {
  await signIn(page);
  const list = page.getByRole('listbox', { name: 'Message list' });
  const today = list.getByRole('button', { name: 'Today', exact: true });
  await expect(today).toHaveAttribute('aria-expanded', 'true');
  // No item count; the geometry of 365's header.
  await expect(today).toHaveText('Today');
  expect((await today.boundingBox())?.height).toBe(29);
  await today.click();
  await expect(today).toHaveAttribute('aria-expanded', 'false');
  await expect(list.getByRole('option')).toHaveCount(0);
  await today.click();
  await expect(today).toHaveAttribute('aria-expanded', 'true');
  await expect(list.getByRole('option').first()).toBeVisible();

  // The button shows only on the hovered or focused header (365): with the pointer elsewhere only the header just
  // clicked (focused) shows it, not every header.
  await page.mouse.move(5, 5);
  await expect(list.getByRole('button', { name: 'Header action menu' })).toHaveCount(1);

  // The menu: Move, Copy, Delete, separator, Mark as unread, Mark as read, Categorize.
  await today.hover();
  const open = async () => {
    await today.hover();
    await list.getByRole('button', { name: 'Header action menu' }).first().click();
  };
  await open();
  const menu = page.getByTestId('group-header-menu');
  await expect(menu.getByRole('menuitem')).toHaveText(['Move', 'Copy', 'Delete', 'Mark as unread', 'Mark as read', 'Categorize']);
  await expect(menu.getByRole('menuitem', { name: 'Delete' })).toBeEnabled();
  // Opening the menu does not collapse the group.
  await expect(today).toHaveAttribute('aria-expanded', 'true');

  // Mark as read reaches every message of the group, also the ones beyond the first page.
  const unread = page.getByRole('treeitem', { name: /^Inbox/ }).first();
  await expect(unread).toHaveAttribute('aria-label', new RegExp(`${TOTAL} unread`));
  await menu.getByRole('menuitem', { name: 'Mark as read' }).click();
  await expect(unread).not.toHaveAttribute('aria-label', /unread/);

  // Mark as unread again.
  await open();
  await page.getByTestId('group-header-menu').getByRole('menuitem', { name: 'Mark as unread' }).click();
  await expect(unread).toHaveAttribute('aria-label', new RegExp(`${TOTAL} unread`));

  // Move to Deleted Items through the Move submenu: the whole group leaves the Inbox.
  await open();
  await page.getByTestId('group-header-menu').getByRole('menuitem', { name: 'Move' }).click();
  await page.getByRole('menuitem', { name: 'Deleted Items' }).click();
  await expect(unread).not.toHaveAttribute('aria-label', /unread/, { timeout: 30_000 });
  await page.getByRole('treeitem', { name: /^Deleted Items/ }).first().click();
  await expect(list.getByRole('button', { name: 'Today', exact: true })).toBeVisible();
  // Everything arrived (more than one page: scroll to load, count through the folder's own counter).
  await expect(page.getByRole('treeitem', { name: /^Deleted Items/ }).first()).toHaveAttribute('aria-label', new RegExp(`${TOTAL} unread`));
});
