import { expect, test, type Page } from '@playwright/test';
import { PASSWORD, USER, startServer, type Server } from './server';

// The suggested times (the server's findMeetingTimes) and the working hours shading of the Scheduling assistant.
let server: Server;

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
}

test('new event: the Suggested times menu fills in a time the server found, and the assistant shades non-working hours', async ({ page }) => {
  const errors: string[] = [];
  page.on('pageerror', (e) => errors.push(e.message));
  page.on('response', (r) => {
    if (r.status() >= 400 && r.status() !== 401) errors.push(`${r.status()} ${r.url()}`);
  });
  await signIn(page);
  await page.getByRole('navigation', { name: 'left-rail-appbar' }).getByRole('button', { name: 'Calendar' }).click();
  await expect(page.getByRole('main', { name: /calendar view/ })).toBeVisible();
  await page.getByRole('region', { name: 'Ribbon' }).getByRole('button', { name: 'New event' }).click();
  const form = page.getByRole('dialog', { name: 'New event' });
  await expect(form).toBeVisible();
  await form.getByLabel('Title').fill('Planning');

  // Suggestions come from POST /me/findMeetingTimes; the menu lists them and picking one sets the start and end.
  const suggested = form.getByRole('button', { name: 'Suggested times' });
  await expect(suggested).toBeEnabled();
  await suggested.click();
  const items = page.getByRole('menuitem');
  await expect(items.first()).toBeVisible();
  const text = (await items.first().innerText()).split('\n')[0];
  const m = /(\d{1,2}:\d{2} [AP]M) - (\d{1,2}:\d{2} [AP]M)$/.exec(text);
  expect(m, text).not.toBeNull();
  await items.first().click();
  await expect(form.getByLabel('Start time').locator('option:checked')).toHaveText(m![1]);
  await expect(form.getByLabel('End time').locator('option:checked')).toHaveText(m![2]);

  // The assistant: the suggestions as buttons, and the hours outside the working hours shaded in every row.
  await form.getByRole('tab', { name: 'Scheduling assistant' }).click();
  await expect(form.getByRole('rowheader', { name: /\(you\)/ })).toBeVisible();
  await expect(form.getByRole('button', { name: /^Use suggested time/ }).first()).toBeVisible();
  await expect(form.locator('[data-off]').first()).toBeAttached();
  expect(errors).toEqual([]);
});
