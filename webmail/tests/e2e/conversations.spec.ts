import { expect, test, type Page } from '@playwright/test';
import { mkdirSync } from 'node:fs';
import { join } from 'node:path';
import { PASSWORD, USER, deliver, startServer, type Server } from './server';

// Conversation view and the Mail settings applied to the view (analysis/95-webmail.md §7.5): a thread with a reply is
// one row with its count; the chevron lists its messages of every folder (Sent Items too); the reading pane stacks them
// as cards. Then Categorize with a colour, the reading pane at the bottom and hidden, individual messages, Report junk
// / Not junk (the blocked and safe senders lists), and Print. "Mark complete" has no test: exmail's store keeps only
// flagged / not flagged, so the command is not offered (§7.5).

let server: Server;

test.use({ viewport: { width: 1465, height: 830 } });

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

function mail(subject: string, body: string, from: string, headers: string[] = []): string {
  return [`From: ${from}`, `To: Bob Example <${USER}>`, `Subject: ${subject}`, `Date: ${new Date().toUTCString()}`, ...headers, '', body].join('\r\n');
}

async function signIn(page: Page) {
  await page.goto(`${server.url}/mail/`);
  await page.getByLabel('Email address').fill(USER);
  await page.getByLabel('Password').fill(PASSWORD);
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(folder(page, 'Inbox')).toBeVisible();
}

function folder(page: Page, name: string) {
  return page.getByRole('region', { name: 'Navigation pane' }).locator('[data-section="mailbox"]').getByRole('treeitem', { name: new RegExp(`^${name}`) });
}

const list = (page: Page) => page.getByRole('listbox', { name: 'Message list' });
const rows = (page: Page, subject: string) => list(page).locator('[data-message-id]').filter({ hasText: subject });
const ribbon = (page: Page) => page.getByRole('region', { name: 'Ribbon' });

async function ribbonMenu(page: Page, tab: 'Home' | 'View', command: string, entry: string) {
  await ribbon(page).getByRole('tab', { name: tab }).click();
  await ribbon(page).getByRole('button', { name: command, exact: true }).click();
  await page.getByRole('menuitemcheckbox', { name: entry }).or(page.getByRole('menuitem', { name: entry })).first().click();
}

test('conversation view, categories, layout, junk and print', async ({ page }) => {
  test.setTimeout(120_000);
  const errors = watchErrors(page);
  await deliver(server.smtpPort, USER, 'carol@example.net', mail('Project kickoff', 'Kickoff is on Monday at nine.', 'Carol Sender <carol@example.net>', ['Message-ID: <kickoff-1@example.net>']));
  await signIn(page);

  // Bob answers; the answer goes to Sent Items.
  await rows(page, 'Project kickoff').click();
  const pane = page.getByRole('main', { name: 'Reading Pane' });
  await pane.getByRole('toolbar', { name: 'Message actions' }).getByRole('menuitem', { name: 'Reply', exact: true }).click();
  const form = page.getByTestId('compose');
  await expect(form.getByRole('textbox', { name: 'Subject' })).toHaveValue('RE: Project kickoff');
  await page.keyboard.type('Sounds good, see you there.');
  await form.getByRole('button', { name: 'Send', exact: true }).click();
  await expect(form).toHaveCount(0, { timeout: 15_000 });

  // Carol answers back: the Inbox shows one row for the three messages.
  await deliver(
    server.smtpPort,
    USER,
    'carol@example.net',
    mail(
      'RE: Project kickoff',
      '<html><body><p>Great, I will bring the slides.</p><script>parent.document.title="pwned"</script><a href="javascript:parent.document.title=1">agenda</a></body></html>',
      'Carol Sender <carol@example.net>',
      ['Message-ID: <kickoff-3@example.net>', 'In-Reply-To: <kickoff-1@example.net>', 'References: <kickoff-1@example.net>', 'MIME-Version: 1.0', 'Content-Type: text/html; charset=utf-8'],
    ),
  );
  const thread = rows(page, 'Project kickoff');
  await expect(thread).toHaveCount(1);
  await expect(thread).toHaveAttribute('data-count', '3', { timeout: 15_000 });
  await expect(thread.getByLabel('3 messages')).toBeVisible();

  // The chevron lists the conversation's messages, the answer from Sent Items included.
  await thread.getByRole('button', { name: 'Expand conversation' }).click();
  const children = list(page).getByTestId('conversation-child');
  await expect(children).toHaveCount(3);
  await expect(children.filter({ hasText: 'Sent Items' })).toHaveCount(1);
  await shot(page, 'conversation-expanded');
  await thread.getByRole('button', { name: 'Collapse conversation' }).click();
  await expect(children).toHaveCount(0);

  // The reading pane stacks the messages newest first; the older read ones are collapsed and open on a click.
  await thread.click();
  const convPane = page.getByTestId('conversation-pane');
  await expect(convPane.getByRole('heading', { name: 'Project kickoff' })).toBeVisible();
  const cards = convPane.getByTestId('conversation-card');
  await expect(cards).toHaveCount(3);
  await expect(cards.first()).toHaveAttribute('data-expanded', 'true');
  const top = cards.first().frameLocator('iframe');
  await expect(top.getByText('I will bring the slides')).toBeVisible();
  // Card bodies are same-origin (to size them) but run no script: no allow-scripts, CSP script-src 'none', and the
  // body comes without scripts or javascript: links.
  await expect(cards.first().locator('iframe')).toHaveAttribute('sandbox', 'allow-popups allow-popups-to-escape-sandbox allow-same-origin');
  await expect(top.locator('script')).toHaveCount(0);
  expect((await top.getByText('agenda').getAttribute('href')) ?? '').not.toMatch(/^javascript:/i);
  expect(await page.title()).not.toBe('pwned');
  await expect(cards.last()).toHaveAttribute('data-expanded', 'false');
  await expect(cards.last()).toContainText('Kickoff is on Monday');
  await cards.last().getByRole('button').first().click();
  await expect(cards.last()).toHaveAttribute('data-expanded', 'true');
  await expect(cards.last().frameLocator('iframe').getByText('Kickoff is on Monday at nine.')).toBeVisible();
  await shot(page, 'conversation-cards');

  // Categorize from the ribbon: a colour pill on the row and in the cards.
  await ribbonMenu(page, 'Home', 'Categorize', 'Green category');
  const pill = thread.getByTestId('category-pills').locator('[data-category="Green category"]');
  await expect(pill).toHaveAttribute('data-color', 'preset4');
  await expect(cards.first().locator('[data-category="Green category"]')).toBeVisible();
  // A new category with a colour, from the context menu.
  await thread.click({ button: 'right' });
  await page.getByTestId('message-menu').getByRole('menuitem', { name: 'Categorize' }).click();
  await page.getByRole('menuitem', { name: 'New category' }).click();
  const dialog = page.getByRole('dialog', { name: 'New category' });
  await dialog.getByRole('textbox', { name: 'Name' }).fill('Launch');
  await dialog.getByRole('combobox', { name: 'Color' }).click();
  await page.getByRole('option', { name: 'Teal', exact: true }).click();
  await dialog.getByRole('button', { name: 'Save' }).click();
  await expect(thread.locator('[data-category="Launch"]')).toHaveAttribute('data-color', 'preset5');
  const master = await page.request.get(`${server.url}/mail/api/v1/me/outlook/masterCategories`);
  expect((await master.json()).value).toContainEqual(expect.objectContaining({ displayName: 'Launch', color: 'preset5' }));
  await shot(page, 'categories');

  // The reading pane at the bottom (saved in Settings > Layout), then hidden: a message replaces the list.
  await ribbonMenu(page, 'View', 'Layout', 'Show reading pane on the bottom');
  const listPane = page.getByRole('complementary', { name: 'Message list' });
  await expect(listPane).toHaveAttribute('data-reading-pane', 'bottom');
  const lb = await listPane.boundingBox();
  const rb = await convPane.boundingBox();
  expect(rb!.y).toBeGreaterThan(lb!.y + lb!.height - 1);
  await expect.poll(async () => (await (await page.request.get(`${server.url}/mail/api/v1/me/settings/layout`)).json()).readingPanePosition).toBe('bottom');
  await shot(page, 'reading-pane-bottom');
  await ribbonMenu(page, 'View', 'Layout', 'Hide reading pane');
  // The open conversation now fills the view; closing it shows the list alone.
  await expect(listPane).toHaveCount(0);
  await convPane.getByRole('button', { name: 'Close' }).click();
  await expect(convPane).toHaveCount(0);
  await expect(listPane).toHaveAttribute('data-reading-pane', 'off');
  await shot(page, 'reading-pane-hidden');
  await thread.click();
  await expect(convPane).toBeVisible();
  await expect(listPane).toHaveCount(0);
  await convPane.getByRole('button', { name: 'Close' }).click();
  await ribbonMenu(page, 'View', 'Layout', 'Show reading pane on the right');
  await expect(listPane).toHaveAttribute('data-reading-pane', 'right');

  // Individual messages: the two Inbox messages are rows of their own.
  await ribbonMenu(page, 'View', 'Messages', 'Show email as individual messages');
  await expect(rows(page, 'Project kickoff')).toHaveCount(2);
  await ribbonMenu(page, 'View', 'Messages', 'Show email grouped by conversation');
  await expect(rows(page, 'Project kickoff')).toHaveCount(1);

  // Report junk moves the message to Junk Email and blocks the sender; Not junk moves it back and trusts the sender.
  await deliver(server.smtpPort, USER, 'offers@bad.example', mail('Cheap watches', 'Buy now.', 'Offers <offers@bad.example>'));
  const spam = rows(page, 'Cheap watches');
  await expect(spam).toHaveCount(1);
  await spam.click({ button: 'right' });
  await page.getByTestId('message-menu').getByRole('menuitem', { name: 'Report junk' }).click();
  await expect(spam).toHaveCount(0);
  const junkSettings = async () => (await (await page.request.get(`${server.url}/mail/api/v1/me/settings/junkEmail`)).json()) as { blockedSendersAndDomains: string[]; trustedSendersAndDomains: string[] };
  await expect.poll(async () => (await junkSettings()).blockedSendersAndDomains).toContain('offers@bad.example');
  await folder(page, 'Junk Email').click();
  await expect(spam).toHaveCount(1);
  await shot(page, 'junk');
  await spam.click();
  await ribbon(page).getByRole('tab', { name: 'Home' }).click();
  await ribbon(page).getByRole('button', { name: 'Not junk', exact: true }).click();
  await expect(spam).toHaveCount(0);
  await expect.poll(async () => (await junkSettings()).trustedSendersAndDomains).toContain('offers@bad.example');
  expect((await junkSettings()).blockedSendersAndDomains).not.toContain('offers@bad.example');
  await folder(page, 'Inbox').click();
  await expect(spam).toHaveCount(1);

  // Print: a print-friendly copy of the message, printed from a hidden frame.
  await spam.click();
  await page.getByRole('main', { name: 'Reading Pane' }).getByRole('button', { name: 'More message actions' }).click();
  await page.getByRole('menuitem', { name: 'Print', exact: true }).click();
  const frame = page.getByTestId('print-frame');
  await expect(frame).toHaveAttribute('data-printed', 'true');
  await expect(page.frameLocator('[data-testid="print-frame"]').locator('h1', { hasText: 'Cheap watches' })).toHaveCount(1);

  // More actions > Delete of the open card: the conversation stays open with the other cards.
  await rows(page, 'Project kickoff').click();
  await expect(cards).toHaveCount(3);
  await cards.first().getByRole('button', { name: 'More message actions' }).click();
  await page.getByRole('menuitem', { name: 'Delete' }).click();
  await expect(cards).toHaveCount(2);
  await expect(rows(page, 'Project kickoff')).toHaveCount(1);
  await expect(rows(page, 'Project kickoff')).toHaveAttribute('aria-selected', 'true');

  // A message chosen under the expanded row: the ribbon acts on it alone (Bob's answer in Sent Items), not on the
  // conversation's Inbox message.
  await rows(page, 'Project kickoff').getByRole('button', { name: 'Expand conversation' }).click();
  await list(page).getByTestId('conversation-child').filter({ hasText: 'Sent Items' }).click();
  await ribbon(page).getByRole('tab', { name: 'Home' }).click();
  await ribbon(page).getByRole('button', { name: 'Delete', exact: true }).click();
  await expect(rows(page, 'Project kickoff')).toHaveCount(1);
  await expect(list(page).getByTestId('conversation-child')).toHaveCount(1);
  await expect(list(page).getByTestId('conversation-child').filter({ hasText: 'Kickoff is on Monday' })).toHaveCount(1);
  await expect(rows(page, 'Project kickoff')).toHaveAttribute('data-count', '1');

  // A conversation of one message: More actions > Delete takes its row out and closes it.
  await spam.click();
  await expect(pane.getByRole('heading', { name: 'Cheap watches' })).toBeVisible();
  await pane.getByRole('button', { name: 'More message actions' }).click();
  await page.getByRole('menuitem', { name: 'Delete' }).click();
  await expect(spam).toHaveCount(0);
  await expect(pane.getByRole('heading', { name: 'Cheap watches' })).toHaveCount(0);

  // Mark as read "never" (Settings > Mail > Message handling): an opened message stays unread.
  const session = (await (await page.request.get(`${server.url}/mail/api/v1/session`)).json()) as { csrfToken: string };
  const patched = await page.request.patch(`${server.url}/mail/api/v1/me/settings/messageHandling`, {
    headers: { 'X-CSRF-Token': session.csrfToken, 'Content-Type': 'application/json' },
    data: { markAsRead: 'never' },
  });
  expect(patched.ok()).toBe(true);
  await page.reload();
  await deliver(server.smtpPort, USER, 'dave@example.net', mail('Quarterly numbers', 'See attached.', 'Dave <dave@example.net>'));
  const numbers = rows(page, 'Quarterly numbers');
  await numbers.click();
  await expect(pane.getByRole('heading', { name: 'Quarterly numbers' })).toBeVisible();
  await page.waitForTimeout(1500);
  await expect(numbers).toHaveAttribute('data-unread', 'true');

  expect(errors).toEqual([]);
});

test('density: compact rows have no preview', async ({ page }) => {
  await signIn(page);
  await page.evaluate(() => localStorage.setItem('exmail.webmail.prefs', JSON.stringify({ density: 'compact' })));
  await page.reload();
  const row = rows(page, 'Project kickoff');
  await expect(row).toHaveCount(1);
  expect((await row.boundingBox())!.height).toBe(48);
  await shot(page, 'density-compact');
  await page.evaluate(() => localStorage.setItem('exmail.webmail.prefs', JSON.stringify({ density: 'cozy' })));
  await page.reload();
  expect((await rows(page, 'Project kickoff').boundingBox())!.height).toBe(62);
  await shot(page, 'density-cozy');
});
