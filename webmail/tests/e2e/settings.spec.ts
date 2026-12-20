import { expect, test, type Browser, type Page } from '@playwright/test';
import { mkdirSync } from 'node:fs';
import { join } from 'node:path';
import { PASSWORD, PASSWORD_B, USER, USER_B, deliver, startServer, type Server } from './server';

// The Settings dialog (Outlook on the web's): open it from the title bar, switch the theme, automatic replies that
// the server sends, an inbox rule that the server runs on delivery, a signature that goes into a new message.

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

function folder(page: Page, name: string) {
  return page.getByRole('region', { name: 'Navigation pane' }).locator('[data-section="mailbox"]').getByRole('treeitem', { name: new RegExp(`^${name}`) });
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
  await signIn(page, USER_B, PASSWORD_B);
  return page;
}

async function shot(page: Page, name: string) {
  const dir = process.env.WEBMAIL_SCREENSHOTS;
  if (!dir) return;
  mkdirSync(dir, { recursive: true });
  await page.mouse.move(20, 820);
  const dark = await page.evaluate(() => document.documentElement.dataset.theme === 'dark' || localStorage.getItem('exmail.webmail.theme') === 'dark');
  await page.screenshot({ path: join(dir, `${name}-${dark ? 'dark' : 'light'}.png`) });
}

async function openSettings(page: Page, category: string, sub: string) {
  if (!(await page.getByRole('dialog', { name: 'Settings' }).isVisible())) await page.getByRole('button', { name: 'Settings' }).click();
  const dialog = page.getByRole('dialog', { name: 'Settings' });
  await dialog.getByRole('tablist', { name: 'Settings categories' }).getByRole('tab', { name: category }).click();
  await dialog.getByRole('tab', { name: sub, exact: true }).click();
  await expect(dialog.getByRole('heading', { name: sub === 'View' ? 'View' : sub, level: 2 })).toBeVisible();
  return dialog;
}

/** A message of a folder (by subject) with its body, through the page's own session. */
async function findMessage(page: Page, folderName: string, subject: string): Promise<{ subject: string; body: string; from: string } | null> {
  return page.evaluate(
    async ([f, s]) => {
      const r = await fetch(`/mail/api/v1/me/mailFolders/${f}/messages?$top=50`);
      const hit = ((await r.json()).value as { id: string; subject: string }[]).find((m) => m.subject.includes(s));
      if (!hit) return null;
      const m = await (await fetch(`/mail/api/v1/me/messages/${encodeURIComponent(hit.id)}`)).json();
      return { subject: m.subject as string, body: m.body.content as string, from: m.from?.emailAddress?.address as string };
    },
    [folderName, subject] as const,
  );
}

test('settings open from the title bar; the theme switches', async ({ page }) => {
  const errors = watchErrors(page);
  await signIn(page);
  await page.evaluate(() => localStorage.setItem('exmail.webmail.theme', 'light'));
  await page.reload();
  await expect(folder(page, 'Inbox')).toBeVisible();
  const before = await page.evaluate(() => getComputedStyle(document.querySelector('.fui-FluentProvider') ?? document.body).backgroundColor);

  const dialog = await openSettings(page, 'General', 'Appearance');
  await expect(dialog.getByRole('radio', { name: 'Light' })).toBeChecked();
  await shot(page, 'settings-appearance');
  await dialog.getByRole('radio', { name: 'Dark' }).check();
  await dialog.getByRole('button', { name: 'Save' }).click();
  await expect(dialog.getByText('Your changes have been saved.')).toBeVisible();
  expect(await page.evaluate(() => localStorage.getItem('exmail.webmail.theme'))).toBe('dark');
  await expect.poll(() => page.evaluate(() => getComputedStyle(document.querySelector('.fui-FluentProvider') ?? document.body).backgroundColor)).not.toBe(before);
  await shot(page, 'settings-appearance');

  // "Use system setting" follows the browser's colour scheme.
  await page.emulateMedia({ colorScheme: 'light' });
  await dialog.getByRole('radio', { name: 'Use system setting' }).check();
  await dialog.getByRole('button', { name: 'Save' }).click();
  expect(await page.evaluate(() => localStorage.getItem('exmail.webmail.theme'))).toBe('system');
  await expect.poll(() => page.evaluate(() => getComputedStyle(document.querySelector('.fui-FluentProvider') ?? document.body).backgroundColor)).toBe(before);

  // The other pages load (Language and time, Accessibility, Message list, Reading pane, Junk, Message handling, Calendar, People).
  await openSettings(page, 'General', 'Language and time');
  await dialog.getByRole('button', { name: 'Change' }).click();
  await expect(dialog.getByRole('combobox', { name: 'Current time zone' })).toBeVisible();
  await shot(page, 'settings-language');
  await openSettings(page, 'General', 'Accessibility');
  await expect(dialog.getByRole('radio', { name: 'Outlook', exact: true })).toBeChecked();
  await openSettings(page, 'Mail', 'Message List');
  await expect(dialog.getByRole('radio', { name: 'Group into conversations' })).toBeChecked();
  await openSettings(page, 'Mail', 'Reading Pane');
  await expect(dialog.getByRole('radio', { name: 'Show on the right' })).toBeChecked();
  await expect(dialog.getByRole('radio', { name: 'Show newest messages on top' })).toBeChecked();
  await openSettings(page, 'Mail', 'Junk email');
  await dialog.getByRole('button', { name: 'Add blocked sender' }).click();
  await dialog.getByRole('textbox', { name: 'Add to Blocked senders and domains' }).fill('spam.example.net');
  await dialog.getByRole('textbox', { name: 'Add to Blocked senders and domains' }).press('Enter');
  await dialog.getByRole('button', { name: 'Save' }).click();
  await expect(dialog.getByRole('list', { name: 'Blocked senders and domains' }).getByText('spam.example.net')).toBeVisible();
  await openSettings(page, 'Mail', 'Message handling');
  await expect(dialog.getByRole('radio', { name: 'Ask me before sending a response' })).toBeChecked();
  await expect(dialog.getByRole('radio', { name: 'Mark as read when the selection changes' })).toBeChecked();
  await openSettings(page, 'Calendar', 'Work hours and location');
  await expect(dialog.getByRole('checkbox', { name: 'Monday' })).toBeChecked();
  await shot(page, 'settings-calendar');
  await openSettings(page, 'People', 'Display');
  await dialog.getByRole('button', { name: 'Close' }).click();
  await expect(dialog).toBeHidden();
  expect(errors).toEqual([]);
});

test('automatic replies set here are sent to the other user', async ({ page, browser }) => {
  const errors = watchErrors(page);
  await signIn(page);
  const dialog = await openSettings(page, 'Account', 'Automatic replies');
  await dialog.getByRole('switch', { name: 'Turn on automatic replies' }).check();
  const text = dialog.getByRole('textbox', { name: 'Automatic reply inside your organization' });
  await text.click();
  await page.keyboard.type('I am away until Monday.');
  await dialog.getByRole('button', { name: 'Save' }).click();
  await expect(dialog.getByText('Your changes have been saved.')).toBeVisible();
  await shot(page, 'settings-automatic-replies');
  await dialog.getByRole('button', { name: 'Close' }).click();

  // Erin writes to Bob and gets his automatic reply.
  const erin = await asErin(browser);
  const erinErrors = watchErrors(erin);
  const sent = await erin.evaluate(async (to) => {
    const csrf = (await (await fetch('/mail/api/v1/session')).json()).csrfToken as string;
    const r = await fetch('/mail/api/v1/me/sendMail', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', 'X-CSRF-Token': csrf },
      body: JSON.stringify({ message: { subject: 'Are you in on Friday?', body: { contentType: 'html', content: '<p>Lunch?</p>' }, toRecipients: [{ emailAddress: { address: to } }] } }),
    });
    return r.status;
  }, USER);
  expect(sent).toBe(202);
  await expect.poll(async () => (await findMessage(erin, 'inbox', 'Automatic reply: Are you in on Friday?'))?.body ?? '', { timeout: 20_000 }).toContain('I am away until Monday.');
  expect((await findMessage(erin, 'inbox', 'Automatic reply'))?.from).toBe(USER);

  // Turned off again: the next answer is the cmdlet's "disabled".
  await openSettings(page, 'Account', 'Automatic replies');
  await dialog.getByRole('switch', { name: 'Turn on automatic replies' }).uncheck();
  await dialog.getByRole('button', { name: 'Save' }).click();
  await expect(dialog.getByText('Your changes have been saved.')).toBeVisible();
  await dialog.getByRole('button', { name: 'Close' }).click();
  expect(errors).toEqual([]);
  expect(erinErrors).toEqual([]);
  await erin.context().close();
});

test('a rule made here moves mail from a sender on delivery', async ({ page }) => {
  const errors = watchErrors(page);
  await signIn(page);
  const dialog = await openSettings(page, 'Mail', 'Rules');
  await dialog.getByRole('button', { name: 'Add rule', exact: true }).click();
  const editor = page.getByRole('dialog', { name: 'Add new rule' });
  await editor.getByRole('textbox', { name: 'Name your rule' }).fill('Newsletters to Junk');
  await editor.getByRole('combobox', { name: 'Condition' }).click();
  await page.getByRole('option', { name: 'From', exact: true }).click();
  await editor.getByRole('textbox', { name: 'From value' }).fill('news@example.net');
  await editor.getByRole('combobox', { name: 'Action' }).click();
  await page.getByRole('option', { name: 'Move to', exact: true }).click();
  await editor.getByRole('combobox', { name: 'Move to folder' }).click();
  await page.getByRole('option', { name: 'Junk Email' }).click();
  await shot(page, 'settings-rule-editor');
  await editor.getByRole('button', { name: 'Save' }).click();
  await expect(editor).toBeHidden();
  const rules = dialog.getByRole('list', { name: 'Rules' });
  await expect(rules.getByText('Newsletters to Junk')).toBeVisible();
  await expect(rules.getByText('If From news@example.net then Move to Junk Email')).toBeVisible();
  await shot(page, 'settings-rules');
  await dialog.getByRole('button', { name: 'Close' }).click();

  const mail = (subject: string, from: string) => [`From: ${from}`, `To: ${USER}`, `Subject: ${subject}`, 'Message-ID: <' + subject.replace(/\W/g, '') + '@example.net>', '', 'Body.', ''].join('\r\n');
  await deliver(server.smtpPort, USER, 'news@example.net', mail('Weekly digest 42', 'News <news@example.net>'));
  await deliver(server.smtpPort, USER, 'carol@example.net', mail('Not a newsletter', 'Carol <carol@example.net>'));
  await expect.poll(async () => (await findMessage(page, 'junkemail', 'Weekly digest 42'))?.subject ?? null, { timeout: 15_000 }).toBe('Weekly digest 42');
  expect(await findMessage(page, 'inbox', 'Weekly digest 42')).toBeNull();
  expect((await findMessage(page, 'inbox', 'Not a newsletter'))?.subject).toBe('Not a newsletter');

  // Off, then deleted.
  await openSettings(page, 'Mail', 'Rules');
  await dialog.getByRole('switch', { name: 'Turn Newsletters to Junk on or off' }).uncheck();
  await expect(dialog.getByRole('switch', { name: 'Turn Newsletters to Junk on or off' })).not.toBeChecked();
  await dialog.getByRole('button', { name: 'Delete Newsletters to Junk' }).click();
  await expect(rules.getByText('Newsletters to Junk')).toHaveCount(0);
  await dialog.getByRole('button', { name: 'Close' }).click();
  expect(errors).toEqual([]);
});

test('the signature goes into a new message and is sent with it', async ({ page, browser }) => {
  const errors = watchErrors(page);
  await signIn(page);
  const dialog = await openSettings(page, 'Account', 'Signatures');
  const sig = dialog.getByRole('textbox', { name: 'Email signature' });
  await sig.click();
  await page.keyboard.type('Bob Example');
  await page.keyboard.press('Enter');
  await page.keyboard.type('Contoso Sales');
  await dialog.getByRole('checkbox', { name: 'For new messages' }).check();
  await dialog.getByRole('button', { name: 'Save' }).click();
  await expect(dialog.getByText('Your changes have been saved.')).toBeVisible();
  await shot(page, 'settings-signatures');
  await dialog.getByRole('button', { name: 'Close' }).click();

  await page.getByRole('region', { name: 'Ribbon' }).getByRole('button', { name: 'New mail' }).click();
  const form = page.getByTestId('compose');
  const body = form.getByRole('textbox', { name: 'Message body' });
  await expect(body.locator('#Signature')).toContainText('Contoso Sales');
  const to = form.getByRole('combobox', { name: 'To' });
  await to.fill(USER_B);
  await to.press('Enter');
  await form.getByRole('textbox', { name: 'Subject' }).fill('Signed message');
  await body.click();
  await page.keyboard.press('Control+Home');
  await page.keyboard.type('Hello Erin.');
  await form.getByRole('button', { name: 'Send', exact: true }).click();
  await expect(form).toBeHidden();

  const erin = await asErin(browser);
  await expect.poll(async () => (await findMessage(erin, 'inbox', 'Signed message'))?.body ?? '', { timeout: 15_000 }).toContain('Contoso Sales');
  const got = (await findMessage(erin, 'inbox', 'Signed message'))!.body;
  expect(got).toContain('Hello Erin.');
  expect(got.indexOf('Hello Erin.')).toBeLessThan(got.indexOf('Contoso Sales'));
  await erin.context().close();
  expect(errors).toEqual([]);
});

test('account pages: storage, categories, shared with me, groups; forwarding is stored; notifications and the folder pane', async ({ page }) => {
  const errors = watchErrors(page);
  await signIn(page);
  await page.evaluate(() => localStorage.setItem('exmail.webmail.theme', 'light'));
  await page.reload();
  await expect(folder(page, 'Inbox')).toBeVisible();

  // Email account and Storage (sizes from the store).
  let dialog = await openSettings(page, 'Account', 'Email account');
  await expect(dialog.getByText(USER, { exact: true }).first()).toBeVisible();
  await openSettings(page, 'Account', 'Storage');
  await expect(dialog.getByText(/used/).first()).toBeVisible();
  await expect(dialog.getByRole('list', { name: 'Folder sizes' }).getByText('Inbox')).toBeVisible();
  await shot(page, 'settings-storage');

  // Categories: create one, it is in the master list the server keeps.
  await openSettings(page, 'Account', 'Categories');
  await dialog.getByRole('textbox', { name: 'Name' }).fill('Quarterly');
  await dialog.getByRole('button', { name: 'Add category' }).click();
  await expect(dialog.getByRole('list', { name: 'Categories' }).getByText('Quarterly')).toBeVisible();
  const cats = (await (await page.request.get(`${server.url}/mail/api/v1/me/outlook/masterCategories`)).json()) as { value: { displayName: string }[] };
  expect(cats.value.map((c) => c.displayName)).toContain('Quarterly');
  await dialog.getByRole('button', { name: 'Delete Quarterly' }).click();
  await expect(dialog.getByText('Quarterly')).toHaveCount(0);

  await openSettings(page, 'Account', 'Shared with me');
  await expect(dialog.getByText('No one has shared a mailbox with you.')).toBeVisible();
  await openSettings(page, 'General', 'Distribution groups');
  await expect(dialog.getByRole('heading', { name: 'Groups I belong to', level: 3 })).toBeVisible();

  // Forwarding: needs an address, then it is the mailbox's ForwardingSmtpAddress.
  await openSettings(page, 'Mail', 'Forwarding');
  // (365's Forwarding page has no Save button: a change is stored as it is made.)
  await dialog.getByRole('switch', { name: 'Enable forwarding' }).check();
  await expect(dialog.getByText('Enter the address to forward to.').first()).toBeVisible();
  await dialog.getByRole('textbox', { name: 'Forward my email to:' }).fill('carol@elsewhere.example');
  await dialog.getByRole('checkbox', { name: 'Keep a copy of forwarded messages' }).check();
  const stored = async () => (await (await page.request.get(`${server.url}/mail/api/v1/me/settings/forwarding`)).json()) as { enabled: boolean; address: string | null; keepCopy: boolean };
  await expect.poll(stored).toEqual({ enabled: true, address: 'carol@elsewhere.example', keepCopy: true });
  await shot(page, 'settings-forwarding');
  await dialog.getByRole('switch', { name: 'Enable forwarding' }).uncheck();
  await expect.poll(async () => (await stored()).enabled).toBe(false);

  // Notifications are kept with the mailbox.
  await openSettings(page, 'General', 'Notifications');
  await dialog.getByRole('checkbox', { name: 'Play a sound when new mail arrives' }).uncheck();
  await dialog.getByRole('button', { name: 'Save' }).click();
  await expect(dialog.getByText('Your changes have been saved.')).toBeVisible();
  const n = await (await page.request.get(`${server.url}/mail/api/v1/me/settings/notifications`)).json();
  expect(n.sound).toBe(false);

  // Folder pane: closed by default after a reload.
  await openSettings(page, 'Mail', 'Folder pane');
  await dialog.getByRole('checkbox', { name: 'Keep the folder pane open by default' }).uncheck();
  // (No Save button on 365's Folder pane page: the choice is stored as it is made.)
  await expect.poll(() => page.evaluate(() => localStorage.getItem('exmail.webmail.prefs'))).toContain('"folderPaneOpen":false');
  await page.reload();
  await expect(page.getByRole('region', { name: 'Navigation pane' })).toBeHidden();
  expect(errors).toEqual([]);
});
