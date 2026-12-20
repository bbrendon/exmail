import { expect, test, type Page } from '@playwright/test';
import { PASSWORD, USER, startServer, type Server } from './server';

// Compose round 2 (analysis/95-webmail.md §7.25): Insert > Table and Table options, Emoji, Paste options, sticky format painter.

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



async function newMail(page: Page) {
  await signIn(page);
  await page.getByRole('region', { name: 'Ribbon' }).getByRole('button', { name: 'New mail' }).click();
  const body = page.getByRole('textbox', { name: 'Message body' });
  await body.click();
  return body;
}

test('Insert: table, table options and emoji', async ({ page }) => {
  const body = await newMail(page);
  const ribbon = page.getByRole('region', { name: 'Ribbon' });
  await ribbon.getByRole('button', { name: 'Switch layouts' }).click();
  await page.getByRole('tab', { name: 'Insert' }).click();
  await expect(ribbon.getByRole('group', { name: 'Include', exact: true })).toBeVisible();
  await ribbon.getByRole('button', { name: 'Table', exact: true }).click();
  await page.getByRole('menuitem', { name: 'Insert table' }).click();
  await page.getByRole('button', { name: '3 columns, 2 rows' }).click();
  await expect(body.locator('table tr')).toHaveCount(2);
  await expect(body.locator('table td')).toHaveCount(6);
  // The cursor in a cell enables Table options.
  // 365 has no Table options button on the Classic Insert tab: its commands are in the Table menu.
  await body.locator('td').first().click();
  await ribbon.getByRole('button', { name: 'Table', exact: true }).click();
  await page.getByRole('menuitem', { name: 'Insert below' }).click();
  await expect(body.locator('table tr')).toHaveCount(3);
  await body.locator('td').first().click();
  await ribbon.getByRole('button', { name: 'Table', exact: true }).click();
  await page.getByRole('menuitem', { name: 'Delete table' }).click();
  await expect(body.locator('table')).toHaveCount(0);
  // Emoji (365: on the Message tab, not on Insert).
  await page.getByRole('tab', { name: 'Message' }).click();
  await ribbon.getByRole('button', { name: 'Emoji' }).click();
  await page.getByRole('button', { name: '😀' }).click();
  await expect(body).toContainText('😀');
});

test('Paste options: keep source, merge, keep text only', async ({ page }) => {
  const body = await newMail(page);
  await body.evaluate((el) => {
    const dt = new DataTransfer();
    dt.setData('text/html', '<p style="color:red"><b>Bold</b> source</p>');
    dt.setData('text/plain', 'Bold source');
    el.dispatchEvent(new ClipboardEvent('paste', { clipboardData: dt, bubbles: true, cancelable: true }));
  });
  await expect(body.locator('b')).toHaveCount(1);
  expect(await body.innerHTML()).toContain('color:red');
  await page.getByRole('button', { name: 'Paste options' }).click();
  await page.getByRole('menuitemradio', { name: 'Merge formatting' }).click();
  expect(await body.innerHTML()).not.toContain('color:red');
  await expect(body.locator('b')).toHaveCount(1);
  await page.getByRole('button', { name: 'Paste options' }).click();
  await page.getByRole('menuitemradio', { name: 'Keep text only' }).click();
  await expect(body.locator('b')).toHaveCount(0);
  await expect(body).toContainText('Bold source');
  // Typing dismisses the button.
  await body.click();
  await page.keyboard.type('x');
  await expect(page.getByRole('button', { name: 'Paste options' })).toHaveCount(0);
});

test('Format painter: double-click keeps it on until Esc', async ({ page }) => {
  const body = await newMail(page);
  await page.keyboard.type('alpha beta gamma');
  const painter = page.getByRole('region', { name: 'Ribbon' }).getByRole('button', { name: 'Format painter' });
  await painter.dblclick();
  await expect(painter).toHaveAttribute('aria-pressed', 'true');
  await body.press('Escape');
  await expect(painter).toHaveAttribute('aria-pressed', 'false');
});
