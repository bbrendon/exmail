import { expect, test, type Page } from '@playwright/test';
import { PASSWORD, USER, USER_B, deliver, startServer, type Server } from './server';

// Classic ribbon and its layout switch, the draft-tab strip, send options (sensitivity, receipts, Schedule send) and
// the read receipt bar (analysis/95-webmail.md §2.3, §2.7, §7.7).

let server: Server;

test.use({ viewport: { width: 1465, height: 830 } });

test.beforeAll(async () => {
  test.setTimeout(120_000);
  server = await startServer();
});

test.afterAll(async () => {
  await server?.stop();
});

async function signIn(page: Page, user = USER, password = PASSWORD) {
  await page.goto(`${server.url}/mail/`);
  await page.getByLabel('Email address').fill(user);
  await page.getByLabel('Password').fill(password);
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(folder(page, 'Inbox')).toBeVisible();
}

function folder(page: Page, name: string) {
  return page.getByRole('region', { name: 'Navigation pane' }).locator('[data-section="mailbox"]').getByRole('treeitem', { name: new RegExp(`^${name}`) });
}

function api<T>(page: Page, path: string): Promise<T> {
  return page.evaluate(async (p) => (await fetch(`/mail/api/v1${p}`)).json(), path) as Promise<T>;
}

test('the ribbon chevron toggles the layout in place, and large menu chevrons are 12px', async ({ page }) => {
  await signIn(page);
  const ribbon = page.getByRole('region', { name: 'Ribbon' });
  const toggle = ribbon.getByRole('button', { name: 'Switch layouts' });
  await toggle.click();
  await expect(page.getByRole('menu')).toHaveCount(0);
  await expect.poll(async () => (await ribbon.boundingBox())?.height).toBe(136);
  await expect(toggle).toHaveAttribute('aria-expanded', 'true');
  const chev = ribbon.getByRole('button', { name: 'Quick steps' }).locator('svg').last();
  await expect(chev).toBeVisible();
  expect((await chev.boundingBox())?.width).toBeLessThanOrEqual(12);
  await toggle.click();
  await expect(page.getByRole('menu')).toHaveCount(0);
  await expect.poll(async () => (await ribbon.boundingBox())?.height).toBe(76);
});

test('the Classic ribbon groups the commands and the layout is remembered', async ({ page }) => {
  await signIn(page);
  const ribbon = page.getByRole('region', { name: 'Ribbon' });
  expect((await ribbon.boundingBox())?.height).toBe(76);
  await ribbon.getByRole('button', { name: 'Switch layouts' }).click();
  await expect.poll(async () => (await ribbon.boundingBox())?.height).toBe(136);
  // Home: groups with their names; Reply is a large button; New is a group of its own.
  for (const g of ['New', 'Delete', 'Respond', 'Move', 'Tags']) await expect(ribbon.getByRole('group', { name: g, exact: true })).toBeVisible();
  const reply = ribbon.getByRole('group', { name: 'Respond' }).getByRole('button', { name: 'Reply', exact: true });
  expect((await reply.boundingBox())?.height).toBeGreaterThan(60);
  await expect(ribbon.getByText('Respond', { exact: true })).toBeVisible();
  // View: the layout commands, including the Ribbon menu.
  await page.getByRole('tab', { name: 'View' }).click();
  await ribbon.getByRole('button', { name: 'Ribbon', exact: true }).click();
  await expect(page.getByRole('menuitemcheckbox', { name: 'Classic ribbon' })).toHaveAttribute('aria-checked', 'true');
  await page.keyboard.press('Escape');
  // Kept across a reload.
  await page.reload();
  await expect.poll(async () => (await ribbon.boundingBox())?.height).toBe(136);
  // Compose tabs in the Classic layout: Message, Insert, Format text, Options.
  await ribbon.getByRole('button', { name: /^New( mail)?$/ }).click();
  for (const t of ['Message', 'Insert', 'Format text', 'Options']) await expect(page.getByRole('tab', { name: t })).toBeVisible();
  await page.getByRole('tab', { name: 'Options' }).click();
  // The receipts and Show From are in "More options" (as in 365); the group holds Save draft, Download...
  await expect(ribbon.getByRole('button', { name: 'Save draft' })).toBeVisible();
  await expect(ribbon.getByRole('button', { name: 'Request a delivery receipt' })).toHaveCount(0);
  // Back to Simplified.
  await ribbon.getByRole('button', { name: 'Switch layouts' }).click();
  await expect.poll(async () => (await ribbon.boundingBox())?.height).toBe(76);
});

test('send options: sensitivity, receipts and Schedule send put the message in the Outbox', async ({ page }) => {
  await signIn(page);
  const ribbon = page.getByRole('region', { name: 'Ribbon' });
  await page.keyboard.press('n');
  const form = page.getByTestId('compose');
  await form.getByRole('combobox', { name: 'To' }).fill(USER_B);
  await form.getByRole('combobox', { name: 'To' }).press('Enter');
  await form.getByRole('textbox', { name: 'Subject' }).fill('Options check');
  await form.getByRole('textbox', { name: 'Message body' }).click();
  await page.keyboard.type('Scheduled body.');
  await page.getByRole('tab', { name: 'Options' }).click();
  await ribbon.getByRole('button', { name: 'Sensitivity' }).click();
  await page.getByRole('menuitemcheckbox', { name: 'Private' }).click();
  await ribbon.getByRole('button', { name: 'Request a delivery receipt' }).click();
  await ribbon.getByRole('button', { name: 'Request a read receipt' }).click();
  await expect(ribbon.getByRole('button', { name: 'Request a read receipt' })).toHaveAttribute('aria-pressed', 'true');
  await expect(form.getByTestId('send-options')).toContainText('Sensitivity: Private');
  // The header's sensitivity menu shows the same choice.
  await form.getByRole('button', { name: 'Set your sensitivity' }).click();
  await expect(page.getByRole('menuitemradio', { name: 'Private' })).toBeChecked();
  await page.keyboard.press('Escape');
  // Schedule send: the dialog's "Tomorrow morning" queues it.
  await form.getByRole('button', { name: 'More send options' }).click();
  await page.getByRole('menuitem', { name: 'Schedule send' }).click();
  const dialog = page.getByRole('dialog', { name: 'Schedule send' });
  await dialog.getByRole('button', { name: /Tomorrow morning/ }).click();
  await expect(form).toHaveCount(0, { timeout: 15_000 });
  // Waiting in the Outbox with its options; nothing went to the recipient yet, nothing is in Drafts.
  const out = await api<{ value: { subject: string; sensitivity: string }[] }>(page, '/me/mailFolders/outbox/messages?$top=10');
  expect(out.value.map((m) => m.subject)).toEqual(['Options check']);
  const drafts = await api<{ value: { subject: string }[] }>(page, '/me/mailFolders/drafts/messages?$top=10');
  expect(drafts.value).toEqual([]);
});

test('drafts stay as tabs: switch, close keeps the draft, pop out', async ({ page }) => {
  await signIn(page);
  const ribbon = page.getByRole('region', { name: 'Ribbon' });
  const write = async (subject: string) => {
    await page.getByRole('tab', { name: 'Home' }).click();
    await ribbon.getByRole('button', { name: /^New( mail)?$/ }).click();
    const form = page.getByTestId('compose');
    await form.getByRole('textbox', { name: 'Subject' }).fill(subject);
    await expect(form.getByRole('status')).toContainText(/Draft saved at/, { timeout: 10_000 });
  };
  await write('Tab one');
  await write('Tab two');
  const strip = page.getByTestId('draft-tabs');
  await expect(strip.getByRole('tab')).toHaveCount(2);
  await expect(strip.getByRole('tab', { name: 'Draft: Tab one' })).toHaveAttribute('aria-selected', 'false');
  await expect(strip.getByRole('tab', { name: 'Draft: Tab two' })).toHaveAttribute('aria-selected', 'true');
  // Back to the first one.
  await strip.getByRole('tab', { name: 'Draft: Tab one' }).click();
  await expect(page.getByTestId('compose').getByRole('textbox', { name: 'Subject' })).toHaveValue('Tab one');
  await expect(strip.getByRole('tab', { name: 'Draft: Tab one' })).toHaveAttribute('aria-selected', 'true');
  // Browsing a folder keeps the tabs.
  await folder(page, 'Sent Items').click();
  await expect(page.getByTestId('compose')).toHaveCount(0);
  await expect(strip.getByRole('tab')).toHaveCount(2);
  // Closing a tab keeps the draft in Drafts.
  await strip.getByRole('button', { name: 'Close Draft: Tab two' }).click();
  await expect(strip.getByRole('tab')).toHaveCount(1);
  const drafts = await api<{ value: { subject: string }[] }>(page, '/me/mailFolders/drafts/messages?$top=10');
  expect(drafts.value.map((m) => m.subject).sort()).toEqual(['Tab one', 'Tab two']);
  // Pop out the remaining one: its own window at the deeplink, the tab goes.
  await strip.getByRole('tab', { name: 'Draft: Tab one' }).click();
  const popupP = page.waitForEvent('popup');
  await page.getByTestId('compose').getByRole('button', { name: 'Pop Out' }).click();
  const popup = await popupP;
  await expect(popup).toHaveURL(/\/mail\/deeplink\/compose\/\d+$/);
  await expect(popup.getByRole('textbox', { name: 'Subject' })).toHaveValue('Tab one');
  await expect(page.getByTestId('draft-tabs')).toHaveCount(0);
  await popup.close();
});

test('a message that asks for a read receipt shows the bar; Send sends the receipt', async ({ page, browser }) => {
  const raw = [
    `From: Erin Attendee <${USER_B}>`,
    `To: ${USER}`,
    'Subject: Receipt please',
    `Disposition-Notification-To: ${USER_B}`,
    'Message-ID: <receipt-e2e@example.net>',
    'Date: Mon, 14 Dec 2026 10:00:00 +0000',
    'MIME-Version: 1.0',
    'Content-Type: text/plain; charset=utf-8',
    '',
    'Please confirm you read this.',
  ].join('\r\n');
  await deliver(server.smtpPort, USER, USER_B, raw);
  await signIn(page);
  const list = page.getByRole('listbox', { name: 'Message list' });
  await list.getByRole('option', { name: /Receipt please/ }).click();
  const bar = page.getByTestId('read-receipt-bar');
  await expect(bar).toContainText('The sender has requested a read receipt');
  // Reading it did not send anything.
  const erin = await browser.newContext({ ignoreHTTPSErrors: true, viewport: { width: 1465, height: 830 } });
  const erinPage = await erin.newPage();
  await signIn(erinPage, USER_B, 'Webmail-Test-2');
  const before = await api<{ value: { subject: string }[] }>(erinPage, '/me/mailFolders/inbox/messages?$top=50');
  expect(before.value.some((m) => /Read:/.test(m.subject))).toBe(false);
  await bar.getByRole('button', { name: 'Send', exact: true }).click();
  await expect(bar).toHaveCount(0);
  await expect
    .poll(async () => (await api<{ value: { subject: string }[] }>(erinPage, '/me/mailFolders/inbox/messages?$top=50')).value.some((m) => /Read:/.test(m.subject)), { timeout: 15_000 })
    .toBe(true);
  await erin.close();
});
