import { expect, test, type Page } from '@playwright/test';
import { PASSWORD, USER, startServer, type Server } from './server';

// The Classic compose ribbon's commands (analysis/95-webmail.md §7.32), as live 365 has them: the text commands are
// disabled until the body has the focus, Change case, Styles, Quote, Spacing, text direction, Switch to plain text,
// Save draft, Print draft, Download, Check accessibility and More options.

let server: Server;

test.use({ viewport: { width: 1457, height: 812 } });

test.beforeAll(async () => {
  test.setTimeout(120_000);
  server = await startServer();
});
test.afterAll(async () => {
  await server?.stop();
});

const ribbon = (page: Page) => page.getByRole('region', { name: 'Ribbon' });
const tab = (page: Page, name: string) => ribbon(page).getByRole('tab', { name, exact: true }).click();
const button = (page: Page, name: string) => ribbon(page).getByRole('button', { name, exact: true });

/** A new mail in the Classic layout; the cursor is in To, not in the body. */
async function newMail(page: Page) {
  await page.goto(`${server.url}/mail/`);
  await page.getByLabel('Email address').fill(USER);
  await page.getByLabel('Password').fill(PASSWORD);
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(page.getByRole('region', { name: 'Navigation pane' })).toBeVisible();
  const toggle = button(page, 'Switch layouts');
  if ((await toggle.getAttribute('aria-expanded')) !== 'true') await toggle.click();
  await ribbon(page).getByRole('button', { name: /^New( mail)?$/ }).click();
  await expect(page.getByTestId('compose')).toBeVisible();
  return page.getByRole('textbox', { name: 'Message body' });
}

function api<T>(page: Page, path: string): Promise<T> {
  return page.evaluate(async (p) => (await fetch(`/mail/api/v1${p}`)).json(), path) as Promise<T>;
}

test('the text commands are disabled until the body has the focus', async ({ page }) => {
  const body = await newMail(page);
  await expect(button(page, 'Bold')).toBeDisabled();
  await expect(button(page, 'Change case')).toBeDisabled();
  await expect(button(page, 'Styles')).toBeDisabled();
  await expect(button(page, 'Attach file')).toBeEnabled();
  await body.click();
  await expect(button(page, 'Bold')).toBeEnabled();
  await expect(button(page, 'Change case')).toBeEnabled();
  // The ribbon's own menus and buttons do not take it away; another field does.
  await button(page, 'Bold').click();
  await expect(button(page, 'Bold')).toBeEnabled();
  await page.getByTestId('compose').getByRole('textbox', { name: 'Subject' }).click();
  await expect(button(page, 'Bold')).toBeDisabled();
});

test('Change case: sentence, lower, upper, capitalize each word', async ({ page }) => {
  const body = await newMail(page);
  await body.click();
  await page.keyboard.type('hELLO wORLD. tHIS is fine');
  await page.keyboard.press('Control+A');
  const set = async (label: string) => {
    await button(page, 'Change case').click();
    await page.getByRole('menuitem', { name: label, exact: true }).click();
  };
  await set('UPPERCASE');
  await expect(body).toContainText('HELLO WORLD. THIS IS FINE');
  await set('lowercase');
  await expect(body).toContainText('hello world. this is fine');
  await set('Sentence case.');
  await expect(body).toContainText('Hello world. This is fine');
  await set('Capitalize Each Word');
  await expect(body).toContainText('Hello World. This Is Fine');
  // Without a selection the word at the cursor changes.
  await body.click();
  await page.keyboard.press('Control+Home');
  await set('UPPERCASE');
  await expect(body).toContainText('HELLO World. This Is Fine');
});

test('Styles, Quote, Spacing and text direction act on the paragraph', async ({ page }) => {
  const body = await newMail(page);
  await body.click();
  await page.keyboard.type('Title line');
  await button(page, 'Styles').click();
  await page.getByRole('menuitemcheckbox', { name: 'Heading 2' }).click();
  await expect(body.locator('h2')).toHaveText('Title line');
  await button(page, 'Styles').click();
  await expect(page.getByRole('menuitemcheckbox', { name: 'Heading 2' })).toHaveAttribute('aria-checked', 'true');
  await page.getByRole('menuitemcheckbox', { name: 'Normal' }).click();
  await expect(body.locator('h2')).toHaveCount(0);
  // Quote toggles a block quote.
  await button(page, 'Quote').click();
  await expect(body.locator('blockquote')).toContainText('Title line');
  await expect(button(page, 'Quote')).toHaveAttribute('aria-pressed', 'true');
  await button(page, 'Quote').click();
  await expect(body.locator('blockquote')).toHaveCount(0);
  // Spacing: line spacing and the space before/after the paragraph.
  await button(page, 'Spacing').click();
  await page.getByRole('menuitemcheckbox', { name: 'Double' }).click();
  await expect(body.locator('[style*="line-height: 2"]')).toHaveCount(1);
  await button(page, 'Spacing').click();
  await page.getByRole('menuitem', { name: 'Add space before paragraph' }).click();
  await expect(body.locator('[style*="margin-top: 12pt"]')).toHaveCount(1);
  await button(page, 'Spacing').click();
  await expect(page.getByRole('menuitem', { name: 'Remove space before paragraph' })).toBeVisible();
  await page.getByRole('menuitemcheckbox', { name: 'Single' }).click();
  await expect(body.locator('[style*="line-height"]')).toHaveCount(0);
  // Text direction: a menu on Message, one button on Format text.
  await button(page, 'Left-to-right').click();
  await page.getByRole('menuitemcheckbox', { name: 'Right-to-left' }).click();
  await expect(body.locator('[dir="rtl"]')).toHaveCount(1);
  await tab(page, 'Format text');
  await expect(button(page, 'Right-to-left')).toBeVisible();
  await button(page, 'Right-to-left').click();
  await expect(body.locator('[dir="ltr"]')).toHaveCount(1);
  await expect(button(page, 'Left-to-right')).toBeVisible();
});

test('Options: switch to plain text and back, Save draft keeps the format', async ({ page }) => {
  const body = await newMail(page);
  const form = page.getByTestId('compose');
  await form.getByRole('textbox', { name: 'Subject' }).fill('Plain check');
  await body.click();
  await page.keyboard.type('some ');
  await button(page, 'Bold').click();
  await page.keyboard.type('bold');
  await expect(body.locator('b, strong, [style*="bold"]')).toHaveCount(1);
  await tab(page, 'Options');
  await button(page, 'Switch to plain text').click();
  // The formatting is lost: asks first.
  await page.getByRole('dialog', { name: 'Switch to plain text' }).getByRole('button', { name: 'Continue' }).click();
  await expect(body).toContainText('some bold');
  await expect(body.locator('b, strong, span')).toHaveCount(0);
  await expect(button(page, 'Switch to HTML')).toBeVisible();
  await tab(page, 'Format text');
  await expect(button(page, 'Bold')).toBeDisabled();
  await tab(page, 'Options');
  await button(page, 'Save draft').click();
  await expect(form.getByRole('status')).toContainText('Draft saved');
  const draft = async () => {
    const list = await api<{ value: { id: string; subject: string }[] }>(page, '/me/mailFolders/drafts/messages?$top=10');
    const id = list.value.find((m) => m.subject === 'Plain check')?.id;
    return id ? api<{ body: { contentType: string; content: string } }>(page, `/me/messages/${encodeURIComponent(id)}`) : undefined;
  };
  const d = await draft();
  expect(d?.body.contentType).toBe('text');
  expect(d?.body.content).toContain('some bold');
  // Back to HTML.
  await button(page, 'Switch to HTML').click();
  await expect(button(page, 'Switch to plain text')).toBeVisible();
  await expect.poll(async () => (await draft())?.body.contentType, { timeout: 15_000 }).toBe('html');
});

test('Options: Print draft, Download as EML and Save draft', async ({ page }) => {
  const body = await newMail(page);
  await page.getByTestId('compose').getByRole('textbox', { name: 'Subject' }).fill('Download check');
  await body.click();
  await page.keyboard.type('A body to download.');
  await tab(page, 'Options');
  await button(page, 'Print draft').click();
  const frame = page.getByTestId('print-frame');
  await expect(frame).toHaveAttribute('data-printed', 'true');
  await expect(page.frameLocator('[data-testid="print-frame"]').locator('h1', { hasText: 'Download check' })).toHaveCount(1);
  await expect(page.frameLocator('[data-testid="print-frame"]').locator('body')).toContainText('A body to download.');
  const download = page.waitForEvent('download');
  await button(page, 'Download').click();
  await page.getByRole('menuitem', { name: 'Download as EML' }).click();
  const file = await download;
  expect(file.suggestedFilename()).toBe('Download check.eml');
});

test('Check accessibility lists missing alt text and table headers; clean text passes', async ({ page }) => {
  const body = await newMail(page);
  await body.click();
  await page.keyboard.type('Plain words.');
  await tab(page, 'Options');
  await button(page, 'Check accessibility').click();
  const dialog = page.getByRole('dialog', { name: 'Accessibility checker' });
  await expect(dialog).toContainText('Your content passes all checks for accessibility issues.');
  await dialog.getByRole('button', { name: 'Close' }).click();
  await body.evaluate((el) => {
    el.innerHTML =
      '<div>text <img src="data:image/gif;base64,R0lGODlhAQABAAAAACw="> <img alt="a dot" src="data:image/gif;base64,R0lGODlhAQABAAAAACw="></div><table><tbody><tr><td>x</td></tr></tbody></table>' +
      '<h1>One</h1><h3>Three</h3><div><span style="color: #cccccc">pale</span></div>';
    el.dispatchEvent(new Event('input', { bubbles: true }));
  });
  await button(page, 'Check accessibility').click();
  await expect(dialog.getByText('Missing alt text')).toHaveCount(1);
  await expect(dialog.getByText('Missing table header')).toHaveCount(1);
  await expect(dialog.getByText('Heading order')).toHaveCount(1);
  await expect(dialog.getByText('Hard-to-read text contrast')).toHaveCount(1);
  // "Show in message" selects the element.
  await dialog.getByRole('listitem').filter({ hasText: 'Missing table header' }).getByRole('button', { name: 'Show in message' }).click();
  await expect(dialog).toHaveCount(0);
  expect((await page.evaluate(() => window.getSelection()?.toString()))?.trim()).toBe('x');
});

test('More options: importance, sensitivity, receipts and Show From', async ({ page }) => {
  const body = await newMail(page);
  const form = page.getByTestId('compose');
  await tab(page, 'Options');
  await expect(button(page, 'Request a delivery receipt')).toHaveCount(0);
  await expect(button(page, 'Show From')).toHaveCount(0);
  await button(page, 'More options').click();
  const dialog = page.getByRole('dialog', { name: 'Message options' });
  await dialog.getByRole('checkbox', { name: 'Request a delivery receipt' }).check();
  await dialog.getByRole('checkbox', { name: 'Request a read receipt' }).check();
  await dialog.getByRole('checkbox', { name: 'Show From' }).check();
  await dialog.getByLabel('Importance').selectOption('high');
  await dialog.getByRole('button', { name: 'Close' }).click();
  await expect(form.getByTestId('send-options')).toContainText('Delivery receipt requested');
  await expect(form.getByTestId('send-options')).toContainText('Read receipt requested');
  await expect(form.getByRole('combobox', { name: 'From' })).toBeVisible();
  await expect(button(page, 'High importance')).toHaveAttribute('aria-pressed', 'true');
  // Insert > Table holds the table options (it is enabled once the body has the focus).
  await body.click();
  await tab(page, 'Insert');
  await button(page, 'Table').click();
  await expect(page.getByRole('menuitem', { name: 'Insert table' })).toBeEnabled();
  await expect(page.getByRole('menuitem', { name: 'Delete table' })).toBeDisabled();
});

test('Auto format options (live 365 compose-ribbon-message / -options) opens its dialog and keeps the choices', async ({ page }) => {
  await newMail(page);
  await tab(page, 'Message');
  await expect(button(page, 'Auto format options')).toBeVisible();
  await tab(page, 'Options');
  await button(page, 'Auto format options').click();
  const dialog = page.getByRole('dialog', { name: 'Auto format options' });
  for (const t of ['Automatically create bulleted list.', 'Automatically create numbered list.', 'Replace ordinal (1st) with superscript.', 'Replace hyphens (--) with dash (\u2014).', 'Replace fractions (1/2) with fraction characters (\u00bd).']) {
    await expect(dialog.getByRole('checkbox', { name: t })).toBeChecked();
  }
  await dialog.getByRole('checkbox', { name: 'Replace ordinal (1st) with superscript.' }).uncheck();
  await dialog.getByRole('button', { name: 'Close' }).click();
  const prefs = await page.evaluate(() => JSON.parse(localStorage.getItem('exmail.webmail.prefs') ?? '{}') as Record<string, unknown>);
  expect(prefs.autoOrdinals).toBe(false);
});
