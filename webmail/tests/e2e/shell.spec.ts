import { expect, test } from '@playwright/test';
import { PASSWORD, PRODUCT_NAME, USER, startServer, type Server } from './server';

let server: Server;

test.beforeAll(async () => {
  // A debug build on a loaded machine can take a while to open its store and make its certificate.
  test.setTimeout(120_000);
  server = await startServer();
});

test.afterAll(async () => {
  await server?.stop();
});

test('sign in, see the folder list, sign out', async ({ page }) => {
  // Console errors fail the test (a CSP violation shows up there), except the expected 401s of the API.
  const errors: string[] = [];
  page.on('console', (m) => {
    if (m.type() === 'error' && !/status of 401/.test(m.text())) errors.push(m.text());
  });
  page.on('pageerror', (e) => errors.push(e.message));
  page.on('response', (r) => {
    if (r.status() >= 400 && r.status() !== 401) errors.push(`${r.status()} ${r.url()}`);
  });

  await page.goto(`${server.url}/mail/`);
  await expect(page).toHaveTitle(PRODUCT_NAME);
  // The built client, not the placeholder page of a checkout without webmail/dist.
  await expect(page.getByText('the web client has not been built')).toHaveCount(0);
  const signIn = page.getByRole('heading', { name: 'Sign in' });
  await expect(signIn).toBeVisible();

  // A wrong password stays on the page with an error.
  await page.getByLabel('Email address').fill(USER);
  await page.getByLabel('Password').fill('wrong-password');
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(page.getByText('Your account or password is incorrect.')).toBeVisible();

  await page.getByLabel('Password').fill(PASSWORD);
  await page.getByRole('button', { name: 'Sign in' }).click();

  const pane = page.getByRole('region', { name: 'Navigation pane' });
  const mailbox = pane.locator('[data-section="mailbox"]');
  const inbox = mailbox.getByRole('treeitem', { name: /^Inbox/ });
  await expect(inbox).toBeVisible();
  await expect(page).toHaveURL(/\/mail\/inbox$/);
  // The Inbox has the Focused / Other pivot instead of a heading.
  await expect(page.getByRole('tab', { name: 'Focused', selected: true })).toBeVisible();
  // Well-known folders first, in Outlook's order; Favorites by default: Inbox, Sent Items, Drafts.
  const names = await mailbox.locator('[data-folder]').evaluateAll((els) => els.map((e) => e.getAttribute('data-folder')));
  expect(names.slice(0, 5)).toEqual(['inbox', 'drafts', 'sentitems', 'deleteditems', 'junkemail']);
  const favorites = () => pane.locator('[data-section="favorites"] [data-folder]').evaluateAll((els) => els.map((e) => e.getAttribute('data-folder')));
  expect(await favorites()).toEqual(['inbox', 'sentitems', 'drafts']);

  // Another folder: its heading, and the star adds it to Favorites (kept over a reload), and takes it out again.
  await mailbox.getByRole('treeitem', { name: /^Deleted Items/ }).click();
  await expect(page).toHaveURL(/\/mail\/deleteditems$/);
  await expect(page.getByRole('heading', { name: 'Deleted Items' })).toBeVisible();
  const star = page.getByRole('button', { name: 'Favorite folder' });
  await expect(star).toHaveAttribute('aria-pressed', 'false');
  await star.click();
  await expect.poll(favorites).toEqual(['inbox', 'sentitems', 'drafts', 'deleteditems']);
  await page.reload();
  await expect.poll(favorites).toEqual(['inbox', 'sentitems', 'drafts', 'deleteditems']);
  await expect(star).toHaveAttribute('aria-pressed', 'true');
  await star.click();
  await expect.poll(favorites).toEqual(['inbox', 'sentitems', 'drafts']);
  await pane.locator('[data-section="favorites"]').getByRole('treeitem', { name: /^Sent Items/ }).click();
  await expect(page).toHaveURL(/\/mail\/sentitems$/);

  // The ribbon's hamburger hides and shows the folder pane.
  const ribbon = page.getByRole('region', { name: 'Ribbon' });
  await ribbon.getByRole('button', { name: 'Hide navigation pane' }).click();
  await expect(pane).toBeHidden();
  await ribbon.getByRole('button', { name: 'Show navigation pane' }).click();
  await expect(pane).toBeVisible();

  // The app bar: icon-only toggle buttons.
  const appBar = page.getByRole('navigation', { name: 'left-rail-appbar' });
  await expect(appBar.getByRole('button', { name: 'Mail' })).toHaveAttribute('aria-pressed', 'true');
  await appBar.getByRole('button', { name: 'Calendar' }).click();
  await expect(page).toHaveURL(/\/mail\/calendar$/);
  await expect(appBar.getByRole('button', { name: 'Calendar' })).toHaveAttribute('aria-pressed', 'true');
  await appBar.getByRole('button', { name: 'Mail' }).click();
  await expect(inbox).toBeVisible();

  // The theme choice (in the title bar's "more" menu) is kept.
  await page.getByRole('button', { name: 'Access additional features' }).click();
  await page.getByTestId('theme-toggle').click();
  const saved = await page.evaluate(() => localStorage.getItem('exmail.webmail.theme'));
  expect(['light', 'dark']).toContain(saved);

  // A reload keeps the session (the CSRF token comes from GET /session again).
  await page.reload();
  await expect(inbox).toBeVisible();

  await page.getByRole('button', { name: /Account manager/ }).click();
  await page.getByRole('menuitem', { name: 'Sign out of this account' }).click();
  await expect(signIn).toBeVisible();
  await page.reload();
  await expect(signIn).toBeVisible();

  expect(errors).toEqual([]);
});
