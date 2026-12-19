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

test('people: tree, import vCard, name fallback, favorites, email', async ({ page }) => {
  await signIn(page);
  const nav = page.getByRole('navigation', { name: 'People navigation' });
  for (const n of ['Your contacts', 'Favorites', 'Your contact lists', 'Deleted']) await expect(nav.getByRole('treeitem', { name: n })).toBeVisible();

  await page.getByRole('button', { name: 'Import' }).click();
  const vcf = 'BEGIN:VCARD\nVERSION:3.0\nORG:Contoso Ltd\nEND:VCARD\nBEGIN:VCARD\nVERSION:3.0\nEMAIL:only@mail.test\nEND:VCARD\n';
  await page.getByLabel('Contacts file').setInputFiles({ name: 'c.vcf', mimeType: 'text/vcard', buffer: Buffer.from(vcf) });
  await expect(page.getByText('Imported 2 of 2 contacts.')).toBeVisible();
  await page.getByRole('button', { name: 'Close' }).click();

  const list = page.getByRole('listbox', { name: 'Contact list' });
  await expect(list.getByRole('option', { name: /Contoso Ltd/ })).toBeVisible();
  await expect(list.getByRole('option', { name: /only@mail.test/ }).first()).toBeVisible();
  await expect(list.getByText('(No name)')).toHaveCount(0);

  await list.getByRole('option', { name: /only@mail.test/ }).first().click();
  await page.getByRole('button', { name: 'Add to favorites' }).first().click();
  await nav.getByRole('treeitem', { name: 'Favorites' }).click();
  await expect(list.getByRole('option', { name: /only@mail.test/ }).first()).toBeVisible();

  await list.getByRole('option', { name: /only@mail.test/ }).first().click();
  await page.getByRole('button', { name: 'Email', exact: true }).first().click();
  await expect(page).toHaveURL(/\/mail\/inbox/);
  await expect(page.getByText('only@mail.test').first()).toBeVisible();
});
