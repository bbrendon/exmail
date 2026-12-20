import { expect, test, type Page } from '@playwright/test';
import { mkdirSync } from 'node:fs';
import { join } from 'node:path';
import { PASSWORD, USER, deliver, startServer, type Server } from './server';

// Search, organizing and multi-select (analysis/95-webmail.md §2.4, §2.6, §2.8): the title-bar search with its
// suggestions and "Exit search", the rows' context menu, ticking several rows, drag and drop onto a folder, the folder
// menu (create, rename, delete), and the quote header of an answer in the user's time zone (the browser's zone).

let server: Server;

test.use({ viewport: { width: 1465, height: 830 }, timezoneId: 'America/Los_Angeles' });

test.beforeAll(async () => {
  test.setTimeout(120_000);
  server = await startServer();
});

test.afterAll(async () => {
  await server?.stop();
});

function watchErrors(page: Page): string[] {
  const errors: string[] = [];
  page.on('console', (m) => {
    if (/^Blocked script execution in 'about:srcdoc'/.test(m.text())) return;
    if (m.type() === 'error' && !/status of 401/.test(m.text())) errors.push(m.text());
  });
  page.on('pageerror', (e) => errors.push(e.message));
  page.on('response', (r) => {
    if (r.status() >= 400 && r.status() !== 401) errors.push(`${r.status()} ${r.url()}`);
  });
  return errors;
}

async function shot(page: Page, name: string) {
  const dir = process.env.WEBMAIL_SCREENSHOTS;
  if (!dir) return;
  mkdirSync(dir, { recursive: true });
  await page.screenshot({ path: join(dir, `${name}.png`) });
}

function mail(subject: string, body: string, from: string, date = new Date().toUTCString()): string {
  return [`From: ${from}`, `To: Bob Example <${USER}>`, `Subject: ${subject}`, `Date: ${date}`, '', body].join('\r\n');
}

async function signIn(page: Page) {
  await page.goto(`${server.url}/mail/`);
  await page.getByLabel('Email address').fill(USER);
  await page.getByLabel('Password').fill(PASSWORD);
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(folder(page, 'Inbox')).toBeVisible();
}

/** A folder of the mailbox tree (not its Favorites copy). */
function folder(page: Page, name: string) {
  return page.getByRole('region', { name: 'Navigation pane' }).locator('[data-section="mailbox"]').getByRole('treeitem', { name: new RegExp(`^${name}`) });
}

const list = (page: Page) => page.getByRole('listbox', { name: 'Message list' });
const row = (page: Page, subject: string) => list(page).getByRole('option', { name: new RegExp(subject) });

test('search finds messages by subject and by from:, with suggestions, highlights and Exit search', async ({ page }) => {
  const errors = watchErrors(page);
  await deliver(server.smtpPort, USER, 'carol@example.net', mail('Budget review', 'Numbers for next year.', 'Carol Sender <carol@example.net>'));
  await deliver(server.smtpPort, USER, 'dan@example.net', mail('Team lunch', 'Pizza at noon.', 'Dan Diner <dan@example.net>'));
  await deliver(server.smtpPort, USER, 'carol@example.net', mail('Weekly notes', 'Nothing new.', 'Carol Sender <carol@example.net>'));
  await signIn(page);
  await expect(list(page).getByRole('option')).toHaveCount(3);

  // By subject: the results replace the list, with the words highlighted.
  const box = page.getByRole('combobox', { name: 'Search for email, meetings, files and more.' });
  await box.click();
  await expect(page.getByRole('listbox', { name: 'Search Suggestions' })).toBeVisible();
  await box.fill('budget review');
  await box.press('Enter');
  const column = page.getByRole('complementary', { name: 'Message list' });
  await expect(column.getByRole('heading', { name: 'All results' })).toBeVisible();
  await expect(list(page).getByRole('option')).toHaveCount(1);
  await expect(row(page, 'Budget review').locator('mark').first()).toHaveText('Budget');
  await expect(page).toHaveURL(/\?search=budget\+review/);
  await shot(page, 'search-results');

  // Opening a result keeps the search.
  await row(page, 'Budget review').click();
  await expect(page.getByRole('main', { name: 'Reading Pane' }).getByRole('heading', { name: 'Budget review' })).toBeVisible();
  await expect(list(page).getByRole('option')).toHaveCount(1);

  // Exit search: back to the folder.
  await column.getByRole('button', { name: 'Exit search' }).click();
  await expect(list(page).getByRole('option')).toHaveCount(3);
  await expect(box).toHaveValue('');

  // The suggestions list the recent search; by sender with from:.
  await box.click();
  const suggestions = page.getByRole('listbox', { name: 'Search Suggestions' });
  await expect(suggestions.getByRole('tab', { name: 'All' })).toBeVisible();
  await expect(suggestions.getByRole('option', { name: 'budget review' })).toBeVisible();
  await shot(page, 'search-suggestions');
  await box.fill('from:carol');
  await box.press('Enter');
  await expect(list(page).getByRole('option')).toHaveCount(2);
  await expect(row(page, 'Weekly notes')).toBeVisible();
  await expect(row(page, 'Team lunch')).toHaveCount(0);

  // A history row runs its search again (with nothing typed every recent search shows).
  await box.click();
  await box.fill('');
  await suggestions.getByRole('option', { name: 'budget review' }).click();
  await expect(list(page).getByRole('option')).toHaveCount(1);

  // Nothing found.
  await box.fill('zzzqqq');
  await box.press('Enter');
  await expect(column.getByText('No results found')).toBeVisible();
  await page.getByRole('search').getByRole('button', { name: 'Exit search' }).click();
  await expect(list(page).getByRole('option')).toHaveCount(3);
  expect(errors).toEqual([]);
});

test('search filters panel builds the query; Events and Files tabs exist', async ({ page }) => {
  const errors = watchErrors(page);
  await deliver(server.smtpPort, USER, 'zed@example.net', mail('Filter target', 'Numbers.', 'Zed Sender <zed@example.net>'));
  await deliver(server.smtpPort, USER, 'yan@example.net', mail('Filter other', 'Pizza.', 'Yan Diner <yan@example.net>'));
  await signIn(page);
  await expect(row(page, 'Filter other')).toBeVisible();
  await page.getByRole('button', { name: /^Search filters, All folders, 0 other filters applied/ }).click();
  const panel = page.getByRole('group', { name: 'Search filters panel' });
  await panel.getByLabel('From').fill('zed');
  await panel.getByRole('button', { name: 'Search' }).click();
  await expect(page).toHaveURL(/search=from%3Azed/);
  await expect(list(page).getByRole('option')).toHaveCount(1);
  await expect(row(page, 'Filter target')).toBeVisible();
  await expect(page.getByRole('button', { name: /1 other filters applied/ })).toBeVisible();
  const box = page.getByRole('combobox', { name: 'Search for email, meetings, files and more.' });
  await box.click();
  const suggestions = page.getByRole('listbox', { name: 'Search Suggestions' });
  for (const t of ['All', 'Mail', 'Events', 'People', 'Files']) await expect(suggestions.getByRole('tab', { name: t })).toBeVisible();
  expect(errors).toEqual([]);
});

test('context menu, multi-select delete, drag to a folder, folder create / rename / delete', async ({ page }) => {
  const errors = watchErrors(page);
  for (const s of ['Alpha one', 'Bravo two', 'Charlie three', 'Delta four']) {
    await deliver(server.smtpPort, USER, 'erin@example.net', mail(s, `Body of ${s}.`, 'Erin Ops <erin@example.net>'));
  }
  await signIn(page);
  await expect(row(page, 'Delta four')).toBeVisible();

  // Folder menu on the mailbox: Create new folder, named inline.
  const nav = page.getByRole('region', { name: 'Navigation pane' });
  await nav.locator('[data-section="mailbox"] .fui-TreeItemLayout').first().click({ button: 'right' });
  await page.getByTestId('folder-menu').getByRole('menuitem', { name: 'Create new folder' }).click();
  await nav.getByRole('textbox', { name: 'New folder name' }).fill('Projects');
  await nav.getByRole('textbox', { name: 'New folder name' }).press('Enter');
  await expect(folder(page, 'Projects')).toBeVisible();

  // Rename it.
  await folder(page, 'Projects').click({ button: 'right' });
  const fmenu = page.getByTestId('folder-menu');
  await expect(fmenu.getByRole('menuitem')).toHaveText(['Create new subfolder', 'Rename', 'Change folder count', 'Move', 'Delete', 'Empty', 'Mark all as read', 'Add to Favorites', 'Move up', 'Move down', 'Sharing and permissions', 'Assign policy', 'Open in new tab']);
  await shot(page, 'folder-menu');
  await fmenu.getByRole('menuitem', { name: 'Rename' }).click();
  const rename = nav.getByRole('textbox', { name: 'Rename folder' });
  await rename.fill('Clients');
  await rename.press('Enter');
  await expect(folder(page, 'Clients')).toBeVisible();
  await expect(folder(page, 'Projects')).toHaveCount(0);
  // A well-known folder shows Rename, Move and Delete disabled (365).
  await folder(page, 'Inbox').click({ button: 'right' });
  await expect(fmenu.getByRole('menuitem', { name: 'Rename' })).toBeDisabled();
  await expect(fmenu.getByRole('menuitem', { name: 'Delete' })).toBeDisabled();
  await page.keyboard.press('Escape');

  // Drag a message onto the folder: it moves there.
  await row(page, 'Alpha one').dragTo(folder(page, 'Clients'));
  await expect(row(page, 'Alpha one')).toHaveCount(0);
  await expect(folder(page, 'Clients')).toContainText('1');

  // The rows' context menu, in Outlook's order; Flag, then Archive (the folder is made on first use).
  await row(page, 'Bravo two').click({ button: 'right' });
  const menu = page.getByTestId('message-menu');
  await expect(menu.getByRole('menuitem')).toHaveText(['Reply', 'Reply all', 'Forward', 'Delete', 'Archive', 'Move', 'Copy', 'Mark as read', 'Pin', 'Categorize', 'Flag', 'Rules', 'Set quick actions', 'Report junk', 'Report phishing', 'Block', 'Ignore', 'Download', 'Find related', 'View', 'Advanced actions']);
  await shot(page, 'context-menu');
  await menu.getByRole('menuitem', { name: 'Advanced actions' }).click();
  await expect(page.getByRole('menuitem', { name: 'Create task' })).toBeVisible();
  await page.getByRole('menuitem', { name: 'Create task' }).click();
  await expect(page.getByText('Task created', { exact: true })).toBeVisible();
  // The task carries the message as an .eml attachment (Outlook's drag of a message onto Tasks).
  const attached = await page.evaluate(async () => {
    const t = (await (await fetch('/mail/api/v1/me/todo/tasks', { credentials: 'same-origin' })).json()).value.find((x: { title: string }) => x.title === 'Bravo two');
    const a = (await (await fetch(`/mail/api/v1/me/todo/lists/${t.listId}/tasks/${t.id}/attachments`, { credentials: 'same-origin' })).json()).value;
    return { has: t.hasAttachments, names: a.map((x: { name: string; contentType: string }) => `${x.name} ${x.contentType}`) };
  });
  expect(attached).toEqual({ has: true, names: ['Bravo two.eml message/rfc822'] });
  await row(page, 'Bravo two').click({ button: 'right' });
  await menu.getByRole('menuitem', { name: 'Flag' }).click();
  await page.getByRole('menuitemradio', { name: 'Today' }).click();
  await page.mouse.move(5, 5); // the icons give way to the hover actions under the pointer
  await expect(row(page, 'Bravo two').getByLabel('Flagged')).toBeVisible();
  await row(page, 'Bravo two').click({ button: 'right' });
  await menu.getByRole('menuitem', { name: 'Mark as read' }).click();
  await expect(row(page, 'Bravo two')).not.toHaveAttribute('data-unread', /.*/);
  await row(page, 'Bravo two').click({ button: 'right' });
  await menu.getByRole('menuitem', { name: 'Archive' }).click();
  await expect(row(page, 'Bravo two')).toHaveCount(0);
  await expect(folder(page, 'Archive')).toBeVisible();

  // Multi-select: the round checks, Ctrl+click, then the ribbon's Delete acts on all of them.
  await row(page, 'Charlie three').hover();
  await row(page, 'Charlie three').getByTestId('row-check').click();
  await row(page, 'Delta four').click({ modifiers: ['Control'] });
  await expect(list(page).locator('[data-checked]')).toHaveCount(2);
  await expect(page.getByRole('status').filter({ hasText: '2 items selected' })).toBeVisible();
  await expect(page.getByRole('checkbox', { name: 'Select all messages' })).toHaveJSProperty('indeterminate', true);
  await shot(page, 'multi-select');
  await page.getByRole('region', { name: 'Ribbon' }).getByRole('button', { name: 'Delete', exact: true }).click();
  await expect(row(page, 'Charlie three')).toHaveCount(0);
  await expect(row(page, 'Delta four')).toHaveCount(0);
  await expect(folder(page, 'Deleted Items')).toBeVisible();
  await expect.poll(async () => page.evaluate(async () => (await (await fetch('/mail/api/v1/me/mailFolders/deleteditems')).json()).totalItemCount as number)).toBe(2);

  // Delete the folder: asked first, then it moves into Deleted Items.
  await folder(page, 'Clients').click({ button: 'right' });
  await fmenu.getByRole('menuitem', { name: 'Delete', exact: true }).click();
  const dialog = page.getByRole('dialog', { name: 'Delete folder' });
  await expect(dialog).toContainText('Do you want to delete folder "Clients" and its contents?');
  await dialog.getByRole('button', { name: 'Delete' }).click();
  await expect(folder(page, 'Clients')).toHaveCount(0);
  await expect.poll(async () => page.evaluate(async () => (await (await fetch('/mail/api/v1/me/mailFolders/deleteditems')).json()).childFolderCount as number)).toBe(1);
  expect(errors).toEqual([]);
});

test('the quote header of a reply is in the local time zone', async ({ page }) => {
  const errors = watchErrors(page);
  // 03:18 UTC on Monday the 14th is 7:18 PM on Sunday the 13th in Los Angeles (the browser's zone here).
  await deliver(server.smtpPort, USER, 'carol@example.net', mail('Evening update', 'All done for today.', 'Carol Sender <carol@example.net>', 'Mon, 14 Dec 2026 03:18:00 +0000'));
  await signIn(page);
  await row(page, 'Evening update').click();
  const pane = page.getByRole('main', { name: 'Reading Pane' });
  await pane.getByRole('toolbar', { name: 'Message actions' }).getByRole('menuitem', { name: 'Reply', exact: true }).click();
  const body = page.getByTestId('compose').getByRole('textbox', { name: 'Message body' });
  await expect(body).toContainText('Sent: Sunday, December 13, 2026 7:18 PM');
  await page.keyboard.press('Escape');
  await page.getByRole('dialog', { name: 'Discard message' }).getByRole('button', { name: 'Discard' }).click();
  expect(errors).toEqual([]);
});
