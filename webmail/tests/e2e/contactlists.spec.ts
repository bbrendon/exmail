import { expect, test, type Page } from '@playwright/test';
import { PASSWORD, USER, startServer, type Server } from './server';

let server: Server;

test.use({ viewport: { width: 1465, height: 830 } });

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
  await expect(page).toHaveURL(/\/mail\/inbox$/);
  await page.getByRole('navigation', { name: 'left-rail-appbar' }).getByRole('button', { name: 'People' }).click();
}

test('contact lists: create, members, remove, email, delete', async ({ page }) => {
  await signIn(page);
  await page.getByRole('navigation', { name: 'People navigation' }).getByRole('treeitem', { name: 'Your contact lists' }).click();
  await expect(page.getByText("You haven't created any contact lists yet.")).toBeVisible();
  await page.getByRole('button', { name: 'New contact list' }).click();
  const dlg = page.getByRole('dialog', { name: 'New contact list' });
  await dlg.getByLabel('Contact list name').fill('Project team');
  await dlg.getByRole('button', { name: 'Create' }).click();
  await expect(dlg.getByText('The contact list must have at least one contact/email address')).toBeVisible();
  const picker = dlg.getByRole('combobox', { name: 'Add members' });
  await picker.fill('ann@one.test');
  await picker.press('Enter');
  await picker.fill('bo@two.test');
  await picker.press('Enter');
  await dlg.getByRole('button', { name: 'Create' }).click();
  const rows = page.getByRole('listbox', { name: 'Your contact lists' });
  await expect(rows.getByRole('option', { name: /Project team/ })).toContainText('Contact list \u2022 2 email addresses');
  const card = page.getByRole('region', { name: 'Project team' });
  await expect(card.getByText('ann@one.test')).toBeVisible();
  await card.getByRole('button', { name: /Remove ann@one.test/ }).click();
  await expect(card.getByText('ann@one.test')).toHaveCount(0);
  await expect(rows.getByRole('option', { name: /Project team/ })).toContainText('1 email address');
  await card.getByRole('button', { name: 'Delete' }).click();
  await page.getByRole('dialog').getByRole('button', { name: 'Delete' }).click();
  await expect(rows.getByRole('option', { name: /Project team/ })).toHaveCount(0);
});
