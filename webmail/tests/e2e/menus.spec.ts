import { expect, test, type Page } from '@playwright/test';
import { PASSWORD, USER, deliver, startServer, type Server } from './server';

// §7.28: the reading pane's More actions menu fits a short window (scrolls), Escape closes the context menus, the folder menu
// has the item-count header and 365's "Delete" / "Empty", and the folder permissions dialog adds people through "Add people".

let server: Server;

test.use({ viewport: { width: 1465, height: 812 } });

test.beforeAll(async () => {
  test.setTimeout(120_000);
  server = await startServer();
});

test.afterAll(async () => {
  await server?.stop();
});

async function signIn(page: Page) {
  await page.goto(`${server.url}/mail/`);
  await page.getByLabel('Email address').fill(USER);
  await page.getByLabel('Password').fill(PASSWORD);
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(page.getByRole('region', { name: 'Navigation pane' }).locator('[data-section="mailbox"]').getByRole('treeitem', { name: /^Inbox/ })).toBeVisible();
}

const row = (page: Page, subject: string) => page.getByRole('listbox', { name: 'Message list' }).getByRole('option', { name: new RegExp(subject) });

test('menus: More actions fits the window, Escape closes context menus, folder menu header, permissions dialog', async ({ page }) => {
  await deliver(server.smtpPort, USER, 'erin@example.net', ['From: Erin Ops <erin@example.net>', `To: ${USER}`, 'Subject: Menu probe', `Date: ${new Date().toUTCString()}`, '', 'Body.'].join('\r\n'));
  await signIn(page);
  await expect(row(page, 'Menu probe')).toBeVisible();

  // The reading pane's menu stays inside the window and its last item can be reached.
  await row(page, 'Menu probe').click();
  await page.getByRole('main', { name: 'Reading Pane' }).getByRole('button', { name: 'More message actions' }).click();
  const more = page.getByRole('menu').last();
  await expect(more.getByRole('button', { name: 'Advanced actions' })).toBeAttached();
  const box = await more.evaluate((el) => {
    const r = (el.closest('[class*="MenuPopover"]') ?? el).getBoundingClientRect();
    return { top: r.top, bottom: r.bottom, h: window.innerHeight };
  });
  expect(box.top).toBeGreaterThanOrEqual(0);
  expect(box.bottom).toBeLessThanOrEqual(box.h);
  await more.getByRole('button', { name: 'Advanced actions' }).scrollIntoViewIfNeeded();
  await expect(more.getByRole('button', { name: 'Advanced actions' })).toBeInViewport();
  await page.keyboard.press('Escape');
  await expect(page.getByRole('menu')).toHaveCount(0);

  // Escape closes the row menu, with the pointer's focus left on the row.
  await row(page, 'Menu probe').click({ button: 'right' });
  const rowMenu = page.getByTestId('message-menu');
  await expect(rowMenu).toBeVisible();
  await expect(rowMenu.getByRole('menuitem', { name: 'Advanced actions' })).toBeAttached();
  const rb = await rowMenu.boundingBox();
  expect(rb!.y + rb!.height).toBeLessThanOrEqual(812);
  await page.keyboard.press('Escape');
  await expect(rowMenu).toHaveCount(0);

  // The folder menu: item-count header, 365's "Delete" and "Empty", closed by Escape.
  const inbox = page.getByRole('region', { name: 'Navigation pane' }).locator('[data-section="mailbox"]').getByRole('treeitem', { name: /^Inbox/ });
  await inbox.click({ button: 'right' });
  const fmenu = page.getByTestId('folder-menu');
  await expect(page.getByTestId('folder-menu-header')).toHaveText(/^\d+ items?( \(\d+ unread\))?$/);
  await expect(fmenu.getByRole('menuitem', { name: 'Delete', exact: true })).toBeDisabled();
  await expect(fmenu.getByRole('menuitem', { name: 'Empty', exact: true })).toBeEnabled(); // 365: Empty works on every folder with items
  await page.keyboard.press('Escape');
  await expect(fmenu).toHaveCount(0);

  // Sharing and permissions: no inline address box; Default at None has "Folder visible" off; people are added by "Add people".
  await inbox.click({ button: 'right' });
  await fmenu.getByRole('menuitem', { name: 'Sharing and permissions' }).click();
  const dialog = page.getByRole('dialog', { name: /^Permissions for the Inbox folder/ });
  await expect(dialog.getByRole('textbox')).toHaveCount(0);
  await expect(dialog.getByRole('row', { name: /Default/ })).toBeVisible();
  await expect(dialog.getByRole('checkbox', { name: 'Folder visible' })).not.toBeChecked();
  await dialog.getByRole('button', { name: 'Add people' }).click();
  const prompt = page.getByRole('dialog', { name: 'Add people' });
  await prompt.getByRole('textbox', { name: 'Name or email' }).fill(USER_B());
  await prompt.getByRole('button', { name: 'OK' }).click();
  await expect(dialog.getByRole('row', { name: /Erin Attendee|erin@example.com/ })).toBeVisible();
});

function USER_B(): string {
  return 'erin@example.com';
}
