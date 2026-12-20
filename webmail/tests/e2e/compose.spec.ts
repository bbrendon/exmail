import { expect, test, type Browser, type Page } from '@playwright/test';
import { mkdirSync } from 'node:fs';
import { join } from 'node:path';
import { PASSWORD, PASSWORD_B, USER, USER_B, deliver, startServer, type Server } from './server';

// Writing mail (analysis/95-webmail.md §2.7, §2.9, §4): new mail to a second local user with an attachment, live
// arrival on the other side, Sent Items, the no-recipient check, discard, reply and forward with Outlook's quote
// block, autosaved drafts in Drafts, pop-out.

let server: Server;
// The second user of the test server (Erin Attendee).
const ERIN = USER_B;
const ERIN_PW = PASSWORD_B;
/** A 1x1 PNG. */
const PNG = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=';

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

async function signIn(page: Page, user = USER, password = PASSWORD) {
  await page.goto(`${server.url}/mail/`);
  await page.getByLabel('Email address').fill(user);
  await page.getByLabel('Password').fill(password);
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(folder(page, 'Inbox')).toBeVisible();
}

async function asErin(browser: Browser): Promise<Page> {
  const ctx = await browser.newContext({ ignoreHTTPSErrors: true, viewport: { width: 1465, height: 830 } });
  const page = await ctx.newPage();
  await signIn(page, ERIN, ERIN_PW);
  return page;
}

function folder(page: Page, name: string) {
  return page.getByRole('region', { name: 'Navigation pane' }).locator('[data-section="mailbox"]').getByRole('treeitem', { name: new RegExp(`^${name}`) });
}

async function shot(page: Page, name: string) {
  const dir = process.env.WEBMAIL_SCREENSHOTS;
  if (!dir) return;
  mkdirSync(dir, { recursive: true });
  await page.mouse.move(20, 820);
  await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur?.());
  const dark = (await page.evaluate(() => localStorage.getItem('exmail.webmail.theme'))) === 'dark';
  await page.screenshot({ path: join(dir, `${name}-${dark ? 'dark' : 'light'}.png`) });
  await page.getByRole('button', { name: 'Access additional features' }).click();
  await page.getByTestId('theme-toggle').click();
  await page.mouse.move(20, 820);
  await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur?.());
  await page.screenshot({ path: join(dir, `${name}-${dark ? 'light' : 'dark'}.png`) });
  await page.getByRole('button', { name: 'Access additional features' }).click();
  await page.getByTestId('theme-toggle').click();
}

/** Messages of a folder through the API (the page's own session). */
function subjects(page: Page, folderName: string): Promise<string[]> {
  return page.evaluate(async (f) => {
    const r = await fetch(`/mail/api/v1/me/mailFolders/${f}/messages?$top=50`);
    return ((await r.json()).value as { subject: string }[]).map((m) => m.subject);
  }, folderName);
}

test('new mail with an attachment reaches the other user live; no recipient; discard', async ({ page, browser }) => {
  const errors = watchErrors(page);
  const erin = await asErin(browser);
  const erinErrors = watchErrors(erin);
  await signIn(page);
  const ribbon = page.getByRole('region', { name: 'Ribbon' });

  // In Sent Items, so the sent copy shows up live.
  await folder(page, 'Sent Items').click();
  await expect(page).toHaveURL(/\/mail\/sentitems$/);
  const newMail = ribbon.getByRole('button', { name: 'New mail' });
  await expect(newMail).toBeEnabled();
  await expect(ribbon.getByRole('button', { name: 'Reply', exact: true })).toBeDisabled();

  // N opens the form in the reading pane; Send waits for something to send; the compose tabs appear.
  await page.keyboard.press('n');
  const form = page.getByTestId('compose');
  await expect(form).toBeVisible();
  await expect(form.getByRole('button', { name: 'Send', exact: true })).toBeDisabled();
  await expect(page.getByRole('tab', { name: 'Message' })).toHaveAttribute('aria-selected', 'true');
  const to = form.getByRole('combobox', { name: 'To' });
  await expect(to).toBeFocused();

  // People suggestions (debounced GET /me/people): Enter takes Erin as a pill.
  await to.fill('erin a');
  const suggestion = page.getByRole('listbox', { name: 'Suggested contacts' }).getByRole('option', { name: /Erin Attendee/ });
  await expect(suggestion).toBeVisible();
  await to.press('Enter');
  await expect(form.getByRole('group', { name: 'To recipients' }).getByText('Erin Attendee')).toBeVisible();
  await expect(to).toHaveValue('');
  // Cc: a typed address with ";" becomes a pill, its X removes it.
  await form.getByRole('button', { name: 'Show Cc' }).click();
  const cc = form.getByRole('combobox', { name: 'Cc' });
  await cc.pressSequentially('carol@example.net;');
  await expect(form.getByRole('group', { name: 'Cc recipients' }).getByText('carol@example.net')).toBeVisible();
  await form.getByRole('button', { name: 'Remove carol@example.net' }).click();
  await expect(form.getByRole('group', { name: 'Cc recipients' }).getByText('carol@example.net')).toHaveCount(0);

  await form.getByRole('textbox', { name: 'Subject' }).fill('Compose check: hello Erin');
  const body = form.getByRole('textbox', { name: 'Message body' });
  await body.click();
  await page.keyboard.type('Hello Erin, the notes are attached.');
  // Format text: select everything and make it bold.
  await page.getByRole('tab', { name: 'Format text' }).click();
  await body.press('Control+A');
  await ribbon.getByRole('button', { name: 'Bold' }).click();
  await expect(ribbon.getByRole('button', { name: 'Bold' })).toHaveAttribute('aria-pressed', 'true');
  expect(await body.innerHTML()).toMatch(/font-weight: bold|<b>/);
  // Importance from the Message tab's "..." menu.
  await page.getByRole('tab', { name: 'Message' }).click();
  await ribbon.getByRole('button', { name: 'More options' }).click();
  await page.getByRole('menuitemcheckbox', { name: 'High importance' }).click();
  await expect(form.getByLabel('High importance')).toBeVisible();

  // Attach file: uploaded to the draft, shown as a chip with its size.
  const chooser = page.waitForEvent('filechooser');
  await ribbon.getByRole('button', { name: 'Attach file' }).click();
  await (await chooser).setFiles({ name: 'notes.txt', mimeType: 'text/plain', buffer: Buffer.from('Agenda: compose, attach, send.\n') });
  const chip = form.getByRole('list', { name: 'Attachments' }).getByRole('listitem').filter({ hasText: 'notes.txt' });
  await expect(chip).toBeVisible();
  await expect(chip).toContainText('B');
  await expect(chip).not.toHaveAttribute('data-uploading', /.*/);
  await expect(form.getByRole('status')).toContainText(/Draft saved at/, { timeout: 10_000 });

  await shot(page, 'compose-inline');

  // Ctrl+Enter sends: the form closes, the copy appears in Sent Items live, Drafts is empty again.
  await body.click();
  await page.keyboard.press('Control+Enter');
  await expect(form).toHaveCount(0, { timeout: 15_000 });
  const list = page.getByRole('listbox', { name: 'Message list' });
  await expect(list.getByRole('option', { name: /Compose check: hello Erin/ })).toBeVisible({ timeout: 15_000 });
  expect(await subjects(page, 'drafts')).toEqual([]);

  // Erin sees it arrive live, with the attachment, bold and high importance.
  const erinList = erin.getByRole('listbox', { name: 'Message list' });
  const got = erinList.getByRole('option', { name: /Compose check: hello Erin/ });
  await expect(got).toBeVisible({ timeout: 15_000 });
  await got.click();
  const pane = erin.getByRole('main', { name: 'Reading Pane' });
  await expect(pane.getByTestId('reading-sender')).toHaveText('Bob Example');
  await expect(pane.getByRole('listitem').filter({ hasText: 'notes.txt' })).toBeVisible();
  const frame = erin.frameLocator('[data-testid="message-body"]');
  await expect(frame.getByText('Hello Erin, the notes are attached.')).toBeVisible();
  expect(await frame.locator('body').innerHTML()).toMatch(/font-weight: ?bold|<b>/);
  const importance = await erin.evaluate(async () => {
    const r = await fetch('/mail/api/v1/me/mailFolders/inbox/messages?$top=5');
    return ((await r.json()).value as { importance: string }[])[0].importance;
  });
  expect(importance).toBe('high');

  // No recipient: Outlook's message, nothing sent.
  await ribbon.getByRole('button', { name: 'New mail' }).click();
  await form.getByRole('textbox', { name: 'Subject' }).fill('Nobody to send to');
  await form.getByRole('button', { name: 'Send', exact: true }).click();
  await expect(form.getByRole('alert')).toContainText('This message must have at least one recipient.');
  // Discard asks first (Fluent dialog); Cancel keeps the form, Discard closes it and Drafts stays empty.
  await form.getByRole('button', { name: 'Discard' }).click();
  const dialog = page.getByRole('dialog', { name: 'Discard message' });
  await expect(dialog).toBeVisible();
  await expect(dialog).toContainText('Are you sure you want to discard this draft?');
  await dialog.getByRole('button', { name: 'Cancel' }).click();
  await expect(form).toBeVisible();
  await form.getByRole('button', { name: 'Discard' }).click();
  await dialog.getByRole('button', { name: 'Discard' }).click();
  await expect(form).toHaveCount(0);
  await expect.poll(() => subjects(page, 'drafts')).toEqual([]);

  expect(errors).toEqual([]);
  expect(erinErrors).toEqual([]);
  await erin.context().close();
});

test('reply and forward quote the original; drafts autosave, reopen, pop out', async ({ page }) => {
  const errors = watchErrors(page);
  await deliver(
    server.smtpPort,
    USER,
    'carol@example.net',
    ['From: Carol Sender <carol@example.net>', `To: Bob Example <${USER}>`, 'Subject: Project kickoff', `Date: ${new Date().toUTCString()}`, 'Message-ID: <kickoff-1@example.net>', '', 'Kickoff is on Monday at nine.'].join('\r\n'),
  );
  await signIn(page);
  const list = page.getByRole('listbox', { name: 'Message list' });
  const original = list.getByRole('option', { name: /Project kickoff/ });
  await original.click();
  const pane = page.getByRole('main', { name: 'Reading Pane' });
  await expect(pane.getByRole('heading', { name: 'Project kickoff' })).toBeVisible();

  // Reply from the reading pane: to the sender, RE:, the cursor above Outlook's quote block.
  await pane.getByRole('toolbar', { name: 'Message actions' }).getByRole('menuitem', { name: 'Reply', exact: true }).click();
  const form = page.getByTestId('compose');
  await expect(form.getByRole('textbox', { name: 'Subject' })).toHaveValue('RE: Project kickoff');
  await expect(form.getByRole('group', { name: 'To recipients' }).getByText('Carol Sender')).toBeVisible();
  const body = form.getByRole('textbox', { name: 'Message body' });
  await expect(body).toContainText('From: Carol Sender <carol@example.net>');
  await expect(body).toContainText('Subject: Project kickoff');
  await expect(body).toContainText('Kickoff is on Monday at nine.');
  await expect(body).toBeFocused();
  await page.keyboard.type('Sounds good, see you there.');
  await expect(form.getByRole('button', { name: 'Send', exact: true })).toBeEnabled();
  const html = await body.innerHTML();
  expect(html.indexOf('Sounds good')).toBeLessThan(html.indexOf('From:'));
  await shot(page, 'reply');
  await form.getByRole('button', { name: 'Send', exact: true }).click();
  await expect(form).toHaveCount(0, { timeout: 15_000 });
  await expect.poll(() => subjects(page, 'sentitems')).toContain('RE: Project kickoff');

  // Ctrl+R opens a reply too; Esc asks to discard it.
  await original.click();
  await list.focus();
  await page.keyboard.press('Control+R');
  await expect(form.getByRole('textbox', { name: 'Subject' })).toHaveValue('RE: Project kickoff');
  await page.keyboard.press('Escape');
  await page.getByRole('dialog', { name: 'Discard message' }).getByRole('button', { name: 'Discard' }).click();
  await expect(form).toHaveCount(0);

  // Ctrl+Shift+F forwards: FW:, nobody yet, the cursor in To.
  await original.click();
  await list.focus();
  await page.keyboard.press('Control+Shift+F');
  await expect(form.getByRole('textbox', { name: 'Subject' })).toHaveValue('FW: Project kickoff');
  await expect(form.getByRole('combobox', { name: 'To' })).toBeFocused();
  await expect(body).toContainText('Kickoff is on Monday at nine.');
  await page.keyboard.type(`${ERIN};`);
  await expect(form.getByRole('group', { name: 'To recipients' }).getByText(ERIN)).toBeVisible();
  // The top of the body (above the quoted original).
  await body.click({ position: { x: 20, y: 12 } });
  await page.keyboard.type('Forwarding this for you. ');
  // Insert > Pictures: uploaded as an inline attachment of the draft and shown in the body.
  await page.getByRole('tab', { name: 'Insert' }).click();
  const pictures = page.waitForEvent('filechooser');
  await page.getByRole('region', { name: 'Ribbon' }).getByRole('button', { name: 'Pictures' }).click();
  await (await pictures).setFiles({ name: 'dot.png', mimeType: 'image/png', buffer: Buffer.from(PNG, 'base64') });
  await expect(body.locator('img[src^="data:image/png;base64,"]')).toHaveCount(1);
  // Autosave writes it.
  await expect(form.getByRole('status')).toContainText(/Draft saved at/, { timeout: 10_000 });

  // Away to Drafts: the draft is there and opens in the form with what was written.
  await folder(page, 'Drafts').click();
  await expect(form).toHaveCount(0);
  const draft = list.getByRole('option', { name: /FW: Project kickoff/ });
  await expect(draft).toBeVisible();
  await draft.click();
  await expect(form.getByRole('textbox', { name: 'Subject' })).toHaveValue('FW: Project kickoff');
  await expect(form.getByRole('group', { name: 'To recipients' }).getByText(ERIN)).toBeVisible();
  await expect(body).toContainText('Forwarding this for you.');
  // The picture was saved as a cid: part of the draft and comes back inline (not as a listed attachment).
  await expect(body.locator('img[src^="data:image/png;base64,"]')).toHaveCount(1);
  await expect(form.getByRole('list', { name: 'Attachments' })).toHaveCount(0);
  const saved = await body.innerHTML();
  expect(saved.indexOf('Forwarding this')).toBeLessThan(saved.indexOf('From:'));

  // Pop Out: the same draft in its own window (/mail/deeplink/compose/{id}), the inline form closes.
  const popupP = page.waitForEvent('popup');
  await form.getByRole('button', { name: 'Pop Out' }).click();
  const popup = await popupP;
  const popupErrors = watchErrors(popup);
  await expect(popup).toHaveURL(/\/mail\/deeplink\/compose\/\d+$/);
  await expect(popup.getByRole('textbox', { name: 'Subject' })).toHaveValue('FW: Project kickoff');
  await expect(popup.getByRole('tab', { name: 'Format text' })).toBeVisible();
  await expect(popup.getByRole('navigation', { name: 'left-rail-appbar' })).toHaveCount(0);
  // Discarding it there closes the window and takes the draft out of Drafts.
  await popup.getByRole('button', { name: 'Discard' }).click();
  const closed = popup.waitForEvent('close');
  await popup.getByRole('dialog', { name: 'Discard message' }).getByRole('button', { name: 'Discard' }).click();
  await closed;
  await expect(draft).toHaveCount(0, { timeout: 15_000 });

  expect(errors).toEqual([]);
  expect(popupErrors).toEqual([]);
});
