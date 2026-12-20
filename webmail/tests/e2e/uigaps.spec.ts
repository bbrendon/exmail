import { expect, test, type Page } from '@playwright/test';
import { PASSWORD, USER, deliver, startServer, type Server } from './server';

// The /mail/ front-end gaps of analysis/95-webmail.md §7.10: conversation cards (read receipt bar, pin, flag, complete),
// a draft opened from Drafts gets its tab, the Outlook shortcuts and the "?" help, Ignore on several rows, Move to Other in
// the reading pane's More actions, the Focused tab's "Other: New messages from" bar, and the Classic ribbon of Calendar
// and People.

let server: Server;

test.use({ viewport: { width: 1465, height: 830 } });

test.beforeAll(async () => {
  test.setTimeout(120_000);
  server = await startServer();
});

test.afterAll(async () => {
  await server?.stop();
});

function mail(subject: string, from: string, headers: string[] = [], date = new Date().toUTCString()): string {
  return [`From: ${from}`, `To: Bob Example <${USER}>`, `Subject: ${subject}`, `Date: ${date}`, ...headers, '', `Body of ${subject}.`].join('\r\n');
}

async function signIn(page: Page) {
  await page.goto(`${server.url}/mail/`);
  await page.getByLabel('Email address').fill(USER);
  await page.getByLabel('Password').fill(PASSWORD);
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(page.getByRole('listbox', { name: 'Message list' })).toBeVisible();
}

function folder(page: Page, name: string) {
  return page.getByRole('region', { name: 'Navigation pane' }).locator('[data-section="mailbox"]').getByRole('treeitem', { name: new RegExp(`^${name}`) });
}

const list = (page: Page) => page.getByRole('listbox', { name: 'Message list' });
const row = (page: Page, subject: string) => list(page).getByRole('option', { name: new RegExp(subject) });

test('conversation cards: read receipt bar, pin, flag and mark complete', async ({ page }) => {
  await deliver(server.smtpPort, USER, 'carol@example.net', mail('Card thread', 'Carol <carol@example.net>', ['Message-ID: <card-1@example.net>'], 'Mon, 14 Dec 2026 08:00:00 +0000'));
  await deliver(
    server.smtpPort,
    USER,
    'dan@example.net',
    mail('Re: Card thread', 'Dan <dan@example.net>', ['Message-ID: <card-2@example.net>', 'In-Reply-To: <card-1@example.net>', 'References: <card-1@example.net>', 'Disposition-Notification-To: dan@example.net'], 'Mon, 14 Dec 2026 09:00:00 +0000'),
  );
  await signIn(page);
  await row(page, 'Card thread').click();
  const pane = page.getByTestId('conversation-pane');
  await expect(pane.getByTestId('conversation-card')).toHaveCount(2);
  // Only the message that asks has the bar; answering it removes it.
  const bar = pane.getByTestId('read-receipt-bar');
  await expect(bar).toHaveCount(1);
  await expect(bar).toContainText('The sender has requested a read receipt');
  await bar.getByRole('button', { name: "Don't send" }).click();
  await expect(bar).toHaveCount(0);

  const newest = pane.getByTestId('conversation-card').first();
  // The row menu pins and flags (365's reading pane menu has neither Pin nor Mark complete).
  await row(page, 'Card thread').click({ button: 'right' });
  await page.getByTestId('message-menu').getByRole('menuitem', { name: 'Pin', exact: true }).click();
  await expect(newest.getByLabel('Pinned')).toBeVisible();
  await newest.getByRole('button', { name: 'More message actions' }).click();
  await page.getByRole('menuitem', { name: 'Flag', exact: true }).click();
  await expect(newest.getByLabel('Flagged')).toBeVisible();
  await row(page, 'Card thread').click({ button: 'right' });
  await page.getByTestId('message-menu').getByRole('menuitem', { name: 'Flag', exact: true }).click();
  await page.getByRole('menuitem', { name: 'Mark complete' }).click();
  await expect(newest.getByLabel('Complete')).toBeVisible();
  await expect(newest.getByLabel('Flagged')).toHaveCount(0);
  // Collapsed cards keep the marks.
  await newest.getByRole('button', { expanded: true }).first().click();
  await expect(pane.getByTestId('conversation-card').first()).toHaveAttribute('data-expanded', 'false');
  await expect(pane.getByTestId('conversation-card').first().getByLabel('Pinned')).toBeVisible();
  await expect(pane.getByTestId('conversation-card').first().getByLabel('Complete')).toBeVisible();
});

test('a draft opened from Drafts gets its tab', async ({ page }) => {
  await signIn(page);
  await page.getByRole('tab', { name: 'Home' }).click();
  await page.getByRole('region', { name: 'Ribbon' }).getByRole('button', { name: /^New( mail)?$/ }).click();
  const form = page.getByTestId('compose');
  await form.getByRole('textbox', { name: 'Subject' }).fill('Listed draft');
  await expect(form.getByRole('status')).toContainText(/Draft saved at/, { timeout: 10_000 });
  const strip = page.getByTestId('draft-tabs');
  await strip.getByRole('button', { name: 'Close Draft: Listed draft' }).click();
  await expect(strip).toHaveCount(0);
  await folder(page, 'Drafts').click();
  await row(page, 'Listed draft').click();
  await expect(page.getByTestId('compose').getByRole('textbox', { name: 'Subject' })).toHaveValue('Listed draft');
  await expect(strip.getByRole('tab', { name: 'Draft: Listed draft' })).toHaveAttribute('aria-selected', 'true');
  // Leaving it keeps the tab; the tab brings the draft back.
  await folder(page, 'Sent Items').click();
  await expect(page.getByTestId('compose')).toHaveCount(0);
  await expect(strip.getByRole('tab', { name: 'Draft: Listed draft' })).toHaveAttribute('aria-selected', 'false');
  await strip.getByRole('tab', { name: 'Draft: Listed draft' }).click();
  await expect(page.getByTestId('compose').getByRole('textbox', { name: 'Subject' })).toHaveValue('Listed draft');
});

test('shortcuts: flag, complete, pin, ignore and the ? help', async ({ page }) => {
  await deliver(server.smtpPort, USER, 'carol@example.net', mail('Keys one', 'Carol <carol@example.net>'));
  await deliver(server.smtpPort, USER, 'dan@example.net', mail('Keys two', 'Dan <dan@example.net>'));
  await signIn(page);
  await row(page, 'Keys one').click();
  const one = row(page, 'Keys one');
  await page.mouse.move(700, 10);
  await page.keyboard.press('Insert');
  await expect(one.getByLabel('Flagged')).toBeVisible();
  await page.keyboard.press('Shift+Insert');
  await expect(one.getByLabel('Complete')).toBeVisible();
  await page.keyboard.press('Control+Shift+Y');
  await expect(one.getByLabel('Pinned')).toBeVisible();
  await page.keyboard.press('Control+Shift+Y');
  await expect(one.getByLabel('Pinned')).toHaveCount(0);
  // Ctrl+Delete ignores the conversation after asking.
  await page.keyboard.press('Control+Delete');
  const dialog = page.getByTestId('ignore-dialog');
  await expect(dialog).toBeVisible();
  await dialog.getByRole('button', { name: 'Cancel' }).click();
  await expect(one).toBeVisible();
  // ? lists the shortcuts.
  await page.keyboard.press('Shift+Slash');
  const help = page.getByTestId('shortcuts-dialog');
  await expect(help).toBeVisible();
  for (const keys of ['Shift+Insert', 'Ctrl+Shift+Y', 'Ctrl+Delete', 'Ctrl+Q']) await expect(help).toContainText(keys);
  await help.getByRole('button', { name: 'Close' }).click();
  await expect(help).toHaveCount(0);
  // The Help tab opens it too.
  await page.getByRole('region', { name: 'Ribbon' }).getByRole('tab', { name: 'Help' }).click();
  await page.getByRole('region', { name: 'Ribbon' }).getByRole('button', { name: 'Keyboard shortcuts' }).click();
  await expect(page.getByTestId('shortcuts-dialog')).toBeVisible();
});

test('Ignore acts on every selected row', async ({ page }) => {
  await deliver(server.smtpPort, USER, 'carol@example.net', mail('Multi alpha', 'Carol <carol@example.net>'));
  await deliver(server.smtpPort, USER, 'dan@example.net', mail('Multi beta', 'Dan <dan@example.net>'));
  await signIn(page);
  await row(page, 'Multi alpha').hover();
  await row(page, 'Multi alpha').getByTestId('row-check').click();
  await row(page, 'Multi beta').click({ modifiers: ['Control'] });
  await expect(list(page).locator('[data-checked]')).toHaveCount(2);
  await row(page, 'Multi beta').click({ button: 'right' });
  await page.getByRole('menuitem', { name: 'Ignore', exact: true }).click();
  const dialog = page.getByTestId('ignore-dialog');
  await expect(dialog).toContainText('Ignoring these conversations');
  await dialog.getByRole('button', { name: 'Ignore conversations' }).click();
  await expect(row(page, 'Multi alpha')).toHaveCount(0);
  await expect(row(page, 'Multi beta')).toHaveCount(0);
  await folder(page, 'Deleted Items').click();
  await expect(row(page, 'Multi alpha')).toBeVisible();
  await expect(row(page, 'Multi beta')).toBeVisible();
});

test('Focused: the Other bar on new mail and Move to Other in the reading pane', async ({ page }) => {
  await deliver(server.smtpPort, USER, 'carol@example.net', mail('Focus candidate', 'Carol <carol@example.net>'));
  await signIn(page);
  // Move to Other from the row menu (Move > Move to Other inbox).
  await row(page, 'Focus candidate').click(); // opening it reads it
  await row(page, 'Focus candidate').click({ button: 'right' });
  await page.getByTestId('message-menu').getByRole('menuitem', { name: 'Move', exact: true }).click();
  await page.getByRole('menuitem', { name: 'Move to Other inbox', exact: true }).click();
  await expect(row(page, 'Focus candidate')).toHaveCount(0);
  await page.getByRole('tab', { name: /^Other/ }).click();
  await expect(row(page, 'Focus candidate')).toBeVisible();
  await row(page, 'Focus candidate').click(); // opening it reads it
  await row(page, 'Focus candidate').click({ button: 'right' });
  await page.getByTestId('message-menu').getByRole('menuitem', { name: 'Move', exact: true }).click();
  await page.getByRole('menuitem', { name: 'Move to Focused inbox', exact: true }).click();
  await expect(row(page, 'Focus candidate')).toHaveCount(0);
  await page.getByRole('tab', { name: 'Focused' }).click();
  await expect(row(page, 'Focus candidate')).toBeVisible();

  // Bulk mail arriving in Other while Focused is shown: the bar names the sender; a click switches to Other.
  await expect(page.getByTestId('other-bar')).toHaveCount(0);
  await deliver(server.smtpPort, USER, 'deals@shop.example', mail('Bar deals', 'Weekly Deals <deals@shop.example>', ['List-Unsubscribe: <mailto:unsubscribe@shop.example>']));
  const bar = page.getByTestId('other-bar');
  await expect(bar).toContainText('Other Emails (1)', { timeout: 20_000 });
  await expect(bar).toContainText('Weekly Deals');
  await bar.click();
  await expect(page.getByRole('tab', { name: /^Other/ })).toHaveAttribute('aria-selected', 'true');
  await expect(row(page, 'Bar deals')).toBeVisible();
  await expect(page.getByTestId('other-bar')).toHaveCount(0);
});

test('the Classic ribbon of Calendar and People', async ({ page }) => {
  await signIn(page);
  const ribbon = page.getByRole('region', { name: 'Ribbon' });
  const rail = page.getByRole('navigation', { name: 'left-rail-appbar' });
  await rail.getByRole('button', { name: 'Calendar' }).click();
  await expect.poll(async () => (await ribbon.boundingBox())?.height).toBe(76);
  await ribbon.getByRole('button', { name: 'Switch layouts' }).click();
  await expect.poll(async () => (await ribbon.boundingBox())?.height).toBe(136);
  for (const g of ['New', 'Arrange', 'Filter', 'Share']) await expect(ribbon.getByRole('group', { name: g, exact: true })).toBeVisible();
  await expect(ribbon.getByRole('group', { name: 'New' }).getByRole('button', { name: 'New event', exact: true })).toBeVisible();
  await ribbon.getByRole('group', { name: 'Arrange' }).getByRole('button', { name: 'Month', exact: true }).click();
  await expect(ribbon.getByRole('button', { name: 'Month', exact: true })).toHaveAttribute('aria-pressed', 'true');
  // The layout is the same setting as Mail's.
  await rail.getByRole('button', { name: 'People' }).click();
  await expect.poll(async () => (await ribbon.boundingBox())?.height).toBe(136);
  await expect(ribbon.getByRole('group', { name: 'New' }).getByRole('button', { name: 'New contact', exact: true })).toBeVisible();
  await expect(ribbon.getByRole('group', { name: 'Delete' })).toBeVisible();
  await rail.getByRole('button', { name: 'Mail' }).click();
  await expect.poll(async () => (await ribbon.boundingBox())?.height).toBe(136);
  // Back to Simplified from People's switch.
  await rail.getByRole('button', { name: 'People' }).click();
  await ribbon.getByRole('button', { name: 'Switch layouts' }).click();
  await expect.poll(async () => (await ribbon.boundingBox())?.height).toBe(76);
});
