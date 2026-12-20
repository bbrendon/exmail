import { expect, test, type Page } from '@playwright/test';
import { PASSWORD, USER, USER_B, deliver, startServer, type Server } from './server';

// Settings > Mail > Compose: Reply or Reply all, Undo send and Recipient separators (live 365 capture settings-mail-compose;
// analysis/95-webmail.md §7.36). The choices are kept in the browser (settings/local.ts) and used by the reading pane's Reply
// button, the Send button and the recipient well.

let server: Server;
test.use({ viewport: { width: 1465, height: 830 } });
test.beforeAll(async () => {
  test.setTimeout(120_000);
  server = await startServer();
});
test.afterAll(async () => server?.stop());

async function signIn(page: Page) {
  await page.goto(`${server.url}/mail/`);
  await page.getByLabel('Email address').fill(USER);
  await page.getByLabel('Password').fill(PASSWORD);
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(page.getByRole('region', { name: 'Navigation pane' })).toBeVisible();
}

// Open a new message once the app is ready (a bare `n` right after load or reload can land before the shortcut is wired).
async function newMessage(page: Page) {
  await expect(page.getByRole('region', { name: 'Navigation pane' })).toBeVisible();
  await page.getByRole('button', { name: /^New( mail)?$/ }).first().click();
  await expect(page.getByTestId('compose')).toBeVisible();
}

async function composePage(page: Page) {
  await page.getByRole('button', { name: 'Settings' }).first().click();
  const dialog = page.getByRole('dialog', { name: 'Settings' });
  await dialog.getByRole('tablist', { name: 'Settings categories' }).getByRole('tab', { name: 'Mail' }).click();
  await dialog.getByRole('tab', { name: 'Compose', exact: true }).click();
  await expect(dialog.getByRole('heading', { name: 'Compose', level: 2 })).toBeVisible();
  return dialog;
}

const prefs = (page: Page) => page.evaluate(() => JSON.parse(localStorage.getItem('exmail.webmail.prefs') ?? '{}') as Record<string, unknown>);

test('the Compose page has Reply or Reply all, Undo send and Recipient separators, and keeps them', async ({ page }) => {
  await signIn(page);
  const dialog = await composePage(page);
  await expect(dialog.getByRole('heading', { name: 'Reply or Reply all' })).toBeVisible();
  await expect(dialog.getByRole('heading', { name: 'Undo send' })).toBeVisible();
  await expect(dialog.getByRole('heading', { name: 'Recipient separators' })).toBeVisible();
  await expect(dialog.getByRole('radio', { name: 'Reply', exact: true })).toBeChecked();
  await dialog.getByRole('radio', { name: 'Reply all', exact: true }).check();
  await dialog.getByRole('checkbox', { name: 'Also use commas as recipient separators' }).check();
  // Undo send is a slider from 0 to 30 in steps of 5, its value in words to the right (365 `kne2Ke`, `nSJtx`).
  const slider = dialog.getByRole('slider', { name: 'Undo send' });
  await expect(slider).toHaveAttribute('min', '0');
  await expect(slider).toHaveAttribute('max', '30');
  await expect(slider).toHaveAttribute('step', '5');
  await expect(dialog.getByTestId('undo-send-value')).toHaveText('0 seconds');
  await slider.fill('10');
  await expect(dialog.getByTestId('undo-send-value')).toHaveText('10 seconds');
  await expect(slider).toHaveAttribute('aria-valuetext', '10 seconds');
  await expect.poll(() => prefs(page)).toMatchObject({ replyAllDefault: true, commaSeparators: true, undoSendSeconds: 10 });
  await page.reload();
  const again = await composePage(page);
  await expect(again.getByRole('radio', { name: 'Reply all', exact: true })).toBeChecked();
  await expect(again.getByRole('slider', { name: 'Undo send' })).toHaveValue('10');
});

test('Always show Bcc and Always show From open a new message with those fields', async ({ page }) => {
  await signIn(page);
  await newMessage(page);
  const form = page.getByTestId('compose');
  await expect(form.getByRole('button', { name: 'Show Bcc' })).toBeVisible();
  await expect(form.getByRole('button', { name: 'Show From' })).toBeVisible();
  await expect(form.getByRole('combobox', { name: 'Bcc' })).toHaveCount(0);
  await page.reload();
  const dialog = await composePage(page);
  await dialog.getByRole('checkbox', { name: 'Always show Bcc' }).check();
  await dialog.getByRole('checkbox', { name: 'Always show From' }).check();
  await expect.poll(() => prefs(page)).toMatchObject({ alwaysShowBcc: true, alwaysShowFrom: true });
  await page.reload();
  await newMessage(page);
  const form2 = page.getByTestId('compose');
  await expect(form2.getByRole('combobox', { name: 'Bcc' })).toBeVisible();
  await expect(form2.getByRole('button', { name: 'Show Bcc' })).toHaveCount(0);
  await expect(form2.getByRole('combobox', { name: 'From' })).toBeVisible();
});

test('recipient separators: a comma makes a pill only when the setting is on', async ({ page }) => {
  await signIn(page);
  await newMessage(page);
  const form = page.getByTestId('compose');
  const to = form.getByRole('combobox', { name: 'To' });
  await to.pressSequentially('one@example.net,');
  await expect(form.getByRole('group', { name: 'To recipients' }).getByText('one@example.net')).toHaveCount(0);
  await to.fill('');
  await to.pressSequentially('two@example.net;');
  await expect(form.getByRole('group', { name: 'To recipients' }).getByText('two@example.net')).toBeVisible();
  await page.evaluate(() => localStorage.setItem('exmail.webmail.prefs', JSON.stringify({ commaSeparators: true })));
  await page.reload();
  await newMessage(page);
  const to2 = page.getByTestId('compose').getByRole('combobox', { name: 'To' });
  await to2.pressSequentially('one@example.net,');
  await expect(page.getByTestId('compose').getByRole('group', { name: 'To recipients' }).getByText('one@example.net')).toBeVisible();
});

test('undo send: Undo cancels, and otherwise the message goes after the delay', async ({ page }) => {
  await page.addInitScript(() => localStorage.setItem('exmail.webmail.prefs', JSON.stringify({ undoSendSeconds: 3 })));
  await signIn(page);
  await newMessage(page);
  const form = page.getByTestId('compose');
  await form.getByRole('combobox', { name: 'To' }).pressSequentially(`${USER_B};`);
  await form.getByRole('textbox', { name: 'Subject' }).fill('Undo send check');
  await form.getByRole('textbox', { name: 'Message body' }).click();
  await page.keyboard.type('Hello.');
  const inFolder = (f: string) =>
    page.evaluate(async (name) => {
      const r = await fetch(`/mail/api/v1/me/mailFolders/${name}/messages?$top=50`);
      return ((await r.json()).value as { subject: string }[]).map((m) => m.subject);
    }, f);
  await form.getByRole('button', { name: 'Send', exact: true }).click();
  await expect(page.getByTestId('undo-send')).toContainText('Sending in');
  await page.getByTestId('undo-send').getByRole('button', { name: 'Undo' }).click();
  await expect(page.getByTestId('undo-send')).toHaveCount(0);
  await page.waitForTimeout(3500);
  expect(await inFolder('sentitems')).not.toContain('Undo send check');
  expect(await inFolder('drafts')).toContain('Undo send check');
  await expect(form).toBeVisible();
  // Send again and let the delay run out.
  await form.getByRole('button', { name: 'Send', exact: true }).click();
  await expect(page.getByTestId('undo-send')).toBeVisible();
  await expect(form).toHaveCount(0, { timeout: 10_000 });
  await expect.poll(() => inFolder('sentitems')).toContain('Undo send check');
});

test('reply default: Reply all comes first in the reading pane when chosen', async ({ page }) => {
  await deliver(server.smtpPort, USER, 'carol@example.net', ['From: Carol <carol@example.net>', `To: Bob <${USER}>`, 'Subject: Reply default check', `Date: ${new Date().toUTCString()}`, 'Message-ID: <rd@example.net>', 'Content-Type: text/plain', '', 'Hi', ''].join('\r\n'));
  await page.addInitScript(() => localStorage.setItem('exmail.webmail.prefs', JSON.stringify({ replyAllDefault: true })));
  await signIn(page);
  await page.getByRole('option', { name: /Reply default check/ }).first().click();
  const bar = page.getByRole('toolbar', { name: 'Message actions' });
  await expect(bar.getByRole('menuitem').first()).toHaveAccessibleName('Reply all');
});

test('auto format as you type: a list marker, an ordinal, a fraction and hyphens, and a switched-off rule does nothing', async ({ page }) => {
  await signIn(page);
  await newMessage(page);
  const form = page.getByTestId('compose');
  const body = form.getByRole('textbox', { name: 'Message body' });
  await body.click();
  await page.keyboard.type('* first');
  await expect(body.locator('ul li')).toHaveText('first');
  await page.keyboard.press('Enter');
  await page.keyboard.press('Enter');
  await page.keyboard.type('On the 1st add 1/2 now--ok ');
  await expect(body.locator('sup')).toHaveText('st');
  await expect(body).toContainText('\u00bd');
  await expect(body).toContainText('now\u2014ok');
  // Switched off in the options (Compose ribbon > Auto format options): no superscript any more.
  await page.evaluate(() => localStorage.setItem('exmail.webmail.prefs', JSON.stringify({ autoOrdinals: false })));
  await page.reload();
  await newMessage(page);
  const again = page.getByTestId('compose').getByRole('textbox', { name: 'Message body' });
  await again.click();
  await page.keyboard.type('the 2nd ');
  await expect(again.locator('sup')).toHaveCount(0);
});
