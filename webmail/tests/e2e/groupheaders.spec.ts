import { expect, test, type Page } from '@playwright/test';
import { PASSWORD, USER, deliver, startServer, type Server } from './server';

// Message list group headers as 365 (owa.AppBoot MailListGroupHeader: onContextMenu opens the Header action menu at the
// pointer; the mail list selection navigator makes the headers stops of the arrow keys; Enter / Right / Left toggle;
// analysis/95-webmail.md §7.39). Grouped by sender so the groups do not depend on the clock.

let server: Server;
test.use({ viewport: { width: 1465, height: 830 } });

function mail(subject: string, from: string, hour: number): string {
  return [`From: ${from}`, `To: Bob Example <${USER}>`, `Subject: ${subject}`, `Date: Mon, 14 Dec 2026 0${hour}:00:00 +0000`, '', `Body of ${subject}.`].join('\r\n');
}

test.beforeAll(async () => {
  test.setTimeout(120_000);
  server = await startServer();
  await deliver(server.smtpPort, USER, 'adam@example.net', mail('Adam one', 'Adam <adam@example.net>', 1));
  await deliver(server.smtpPort, USER, 'adam@example.net', mail('Adam two', 'Adam <adam@example.net>', 2));
  await deliver(server.smtpPort, USER, 'mia@example.net', mail('Mia one', 'Mia <mia@example.net>', 3));
});
test.afterAll(async () => server?.stop());

const list = (page: Page) => page.getByRole('listbox', { name: 'Message list' });

async function signInGrouped(page: Page) {
  await page.goto(`${server.url}/mail/`);
  await page.getByLabel('Email address').fill(USER);
  await page.getByLabel('Password').fill(PASSWORD);
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(list(page).getByRole('option')).toHaveCount(3);
  await page.locator('#mailListSortMenu').click();
  await page.getByRole('menuitemradio', { name: 'From' }).click();
  await expect(list(page).getByRole('button', { name: 'Adam', exact: true })).toBeVisible();
}

test('right-click on a group header opens its Header action menu at the pointer', async ({ page }) => {
  await signInGrouped(page);
  const adam = list(page).getByRole('button', { name: 'Adam', exact: true });
  const box = (await adam.boundingBox())!;
  await adam.click({ button: 'right', position: { x: 300, y: 10 } });
  const menu = page.getByTestId('group-header-menu');
  await expect(menu.getByRole('menuitem')).toHaveText(['Move', 'Copy', 'Delete', 'Mark as unread', 'Mark as read', 'Categorize']);
  // At the pointer, not under the "..." button at the right edge.
  const m = (await menu.boundingBox())!;
  expect(Math.abs(m.x - (box.x + 300))).toBeLessThan(6);
  await expect(adam).toHaveAttribute('aria-expanded', 'true');
  await page.keyboard.press('Escape');
  await expect(menu).toHaveCount(0);
});

test('group headers are stops of the keyboard: arrows, Enter, Left/Right, Shift+F10', async ({ page }) => {
  await signInGrouped(page);
  const l = list(page);
  const adam = l.getByRole('button', { name: 'Adam', exact: true });
  const mia = l.getByRole('button', { name: 'Mia', exact: true });
  await l.getByRole('option', { name: /Adam two|Adam one/ }).first().click();
  await expect(l.getByRole('option', { selected: true })).toHaveCount(1);
  // Down through the Adam group onto the next header, which takes the focus; no message is selected then.
  const firstSelected = await l.getByRole('option', { selected: true }).textContent();
  await page.keyboard.press('ArrowDown');
  await expect(l.getByRole('option', { selected: true })).not.toHaveText(firstSelected ?? '');
  await page.keyboard.press('ArrowDown');
  await expect(mia).toBeFocused();
  await expect(l.getByRole('option', { selected: true })).toHaveCount(0);
  // Left collapses, Right expands, Enter toggles.
  await page.keyboard.press('ArrowLeft');
  await expect(mia).toHaveAttribute('aria-expanded', 'false');
  await page.keyboard.press('ArrowRight');
  await expect(mia).toHaveAttribute('aria-expanded', 'true');
  await page.keyboard.press('Enter');
  await expect(mia).toHaveAttribute('aria-expanded', 'false');
  await page.keyboard.press('Enter');
  await expect(mia).toHaveAttribute('aria-expanded', 'true');
  // Down onto the group's first message, Up back onto the header, Up again onto the last message of Adam.
  await page.keyboard.press('ArrowDown');
  await expect(l.getByRole('option', { selected: true })).toContainText('Mia one');
  await page.keyboard.press('ArrowUp');
  await expect(mia).toBeFocused();
  await page.keyboard.press('ArrowUp');
  await expect(l.getByRole('option', { selected: true })).toHaveCount(1);
  await expect(mia).not.toBeFocused();
  await page.keyboard.press('ArrowUp');
  await page.keyboard.press('ArrowUp');
  await expect(adam).toBeFocused();
  // Shift+F10 opens the header's menu.
  await page.keyboard.press('Shift+F10');
  await expect(page.getByTestId('group-header-menu').getByRole('menuitem', { name: 'Mark as read' })).toBeVisible();
  await page.keyboard.press('Escape');
  await expect(page.getByTestId('group-header-menu')).toHaveCount(0);
  // Up from the first header stays on it.
  await adam.focus();
  await page.keyboard.press('ArrowUp');
  await expect(adam).toBeFocused();
});
