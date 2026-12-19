import { expect, test, type Page } from '@playwright/test';
import { PASSWORD, USER, deliver, startServer, type Server } from './server';

// The list header's Filter and Sort menus (analysis/95-webmail.md §2.4.1).

let server: Server;

test.use({ viewport: { width: 1465, height: 830 } });

test.beforeAll(async () => {
  test.setTimeout(120_000);
  server = await startServer();
});

test.afterAll(async () => {
  await server?.stop();
});

const SHOTS = process.env.SORTFILTER_SHOTS;
async function shot(page: Page, name: string) {
  if (!SHOTS) return;
  // The menus fade in.
  await page.waitForTimeout(500);
  await page.screenshot({ path: `${SHOTS}/${name}.png` });
}

function mail(subject: string, from: string, hour: number, head: string[] = [], body = `Body of ${subject}.`): string {
  return [`From: ${from}`, `To: Bob Example <${USER}>`, `Subject: ${subject}`, `Date: Mon, 14 Dec 2026 0${hour}:00:00 +0000`, ...head, '', body].join('\r\n');
}

const list = (page: Page) => page.getByRole('listbox', { name: 'Message list' });
const row = (page: Page, subject: string) => list(page).getByRole('option', { name: new RegExp(subject) });
const SUBJECTS = ['Apple pie', 'Banana bread', 'Cherry cake'];
/** The subjects shown, in the list's order. */
const order = (page: Page) =>
  list(page)
    .getByRole('option')
    .evaluateAll((els, subjects) => els.map((e) => subjects.find((s) => e.textContent?.includes(s))), SUBJECTS);
const groups = (page: Page) => list(page).getByRole('button', { expanded: true }).allTextContents();
const menuTexts = (page: Page) => page.getByRole('menuitemradio').allTextContents();

async function signIn(page: Page) {
  await page.goto(`${server.url}/mail/`);
  await page.getByLabel('Email address').fill(USER);
  await page.getByLabel('Password').fill(PASSWORD);
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(page.getByRole('button', { name: 'Filter', exact: true })).toBeVisible();
}

test('the Filter and Sort menus', async ({ page }) => {
  test.setTimeout(120_000);
  const [apple, banana, cherry] = SUBJECTS;
  await deliver(server.smtpPort, USER, 'zoe@example.net', mail(apple, 'Zoe <zoe@example.net>', 1, ['Importance: High']));
  await deliver(server.smtpPort, USER, 'adam@example.net', mail(banana, 'Adam <adam@example.net>', 2, [], 'x'.repeat(70).concat('\r\n').repeat(400)));
  await deliver(server.smtpPort, USER, 'mia@example.net', mail(cherry, 'Mia <mia@example.net>', 3));
  await signIn(page);
  await expect(list(page).getByRole('option')).toHaveCount(3);
  expect(await order(page)).toEqual([cherry, banana, apple]);

  // Sort by a column: its own direction first, groups by the column.
  const by = page.locator('#mailListSortMenu');
  await expect(by).toHaveText('By Date');
  await by.click();
  expect(await menuTexts(page)).toEqual(['Date', 'From', 'Category', 'Flag status', 'Size', 'Importance', 'Subject', 'Type', 'Oldest on top', 'Newest on top']);
  await shot(page, 'sort-menu');
  await page.getByRole('menuitemradio', { name: 'From' }).click();
  await expect(by).toHaveText('By From');
  await expect.poll(() => order(page)).toEqual([banana, cherry, apple]);
  expect(await groups(page)).toEqual(['Adam', 'Mia', 'Zoe']);
  await shot(page, 'by-from');
  // The button beside it turns the order around.
  await page.getByRole('button', { name: 'Sorted: A to Z' }).click();
  await expect.poll(() => order(page)).toEqual([apple, cherry, banana]);
  await expect(page.getByRole('button', { name: 'Sorted: Z to A' })).toBeVisible();

  // A column of messages only: no conversations, so no flag order in the menu.
  await by.click();
  await page.getByRole('menuitemradio', { name: 'Subject' }).click();
  await expect.poll(() => order(page)).toEqual([apple, banana, cherry]);
  await by.click();
  expect(await menuTexts(page)).not.toContain('Flag status');
  await page.getByRole('menuitemradio', { name: 'Size' }).click();
  await expect.poll(async () => (await order(page))[0]).toBe(banana);
  expect((await groups(page))[0]).toBe('Medium (25 KB - 1 MB)');

  // The order is remembered; the filter is not.
  await page.locator('#mailListFilterMenu').click();
  expect(await menuTexts(page)).toEqual(['All', 'Unread', 'Flagged', 'To me', 'Has files', 'Mentions me', 'Has calendar invites']);
  await shot(page, 'filter-menu');
  await page.getByRole('menuitemradio', { name: 'Has files' }).click();
  await expect(page.getByText('No messages with files')).toBeVisible();
  await page.reload();
  await expect(by).toHaveText('By Size');
  await expect(page.getByRole('button', { name: 'Filter', exact: true })).toBeVisible();
  await expect(list(page).getByRole('option')).toHaveCount(3);

  // Flagged: a row that stops matching leaves, one that starts to comes.
  await row(page, cherry).hover();
  await row(page, cherry).getByRole('button', { name: 'Flag this message' }).click();
  await page.locator('#mailListFilterMenu').click();
  await page.getByRole('menuitemradio', { name: 'Flagged' }).click();
  await expect.poll(() => order(page)).toEqual([cherry]);
  await row(page, cherry).hover();
  await row(page, cherry).getByRole('button', { name: 'Unflag this message' }).click();
  await expect(page.getByText('No flagged messages')).toBeVisible();
  // A click on the active filter takes it off and opens no menu.
  await page.getByRole('button', { name: 'Flagged', exact: true }).click();
  await expect(list(page).getByRole('option')).toHaveCount(3);
  await expect(page.getByRole('menuitemradio')).toHaveCount(0);

  // Unread: a message read there stays until the filter is set again.
  await page.locator('#mailListFilterMenu').click();
  await page.getByRole('menuitemradio', { name: 'Unread' }).click();
  await expect(list(page).getByRole('option')).toHaveCount(3);
  await row(page, cherry).hover();
  await row(page, cherry).getByRole('button', { name: 'Mark as read' }).click();
  await expect(row(page, cherry).getByRole('button', { name: 'Mark as unread' })).toBeAttached();
  // New mail reloads the list: the read message is still there.
  await deliver(server.smtpPort, USER, 'eve@example.net', mail('Date loaf', 'Eve <eve@example.net>', 4));
  await expect(list(page).getByRole('option')).toHaveCount(4);
  await expect(row(page, cherry)).toBeVisible();
  await shot(page, 'unread');
  await page.getByRole('button', { name: 'Unread', exact: true }).click();
  await page.locator('#mailListFilterMenu').click();
  await page.getByRole('menuitemradio', { name: 'Unread' }).click();
  await expect(list(page).getByRole('option')).toHaveCount(3);
  await expect(row(page, cherry)).toHaveCount(0);

  // Another folder starts without the filter and with its own order.
  await page.goto(`${server.url}/mail/sentitems`);
  await expect(by).toHaveText('By Date');
  await expect(page.getByRole('button', { name: 'Filter', exact: true })).toBeVisible();
  await by.click();
  expect((await menuTexts(page))[1]).toBe('To');
});

test('a narrow list has one sort button', async ({ page }) => {
  await page.setViewportSize({ width: 430, height: 800 });
  await signIn(page);
  await page.getByRole('button', { name: 'Sorted: By Date' }).click();
  await expect(page.getByRole('menuitemradio', { name: 'Newest on top' })).toHaveAttribute('aria-checked', 'true');
  await shot(page, 'narrow');
});
