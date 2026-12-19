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

async function signIn(page: Page, path: string) {
  await page.goto(`${server.url}/mail/`);
  await page.getByLabel('Email address').fill(USER);
  await page.getByLabel('Password').fill(PASSWORD);
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(page).toHaveURL(/\/mail\/inbox$/);
  await page.getByRole('navigation', { name: 'left-rail-appbar' }).getByRole('button', { name: path }).click();
}

function watchErrors(page: Page): string[] {
  const errors: string[] = [];
  page.on('pageerror', (e) => errors.push(e.message));
  page.on('response', (r) => {
    if (r.status() >= 400 && r.status() !== 401) errors.push(`${r.status()} ${r.url()}`);
  });
  return errors;
}

test('calendar: views, create, peek, move, edit and delete an event', async ({ page }) => {
  const errors = watchErrors(page);
  await signIn(page, 'Calendar');
  await expect(page).toHaveURL(/\/mail\/calendar/);
  const ribbon = page.getByRole('region', { name: 'Ribbon' });
  await expect(page.getByRole('navigation', { name: 'date selection' }).getByRole('grid', { name: 'Date selector' })).toBeVisible();
  // "My calendars" lists the default calendar, checked.
  await expect(page.getByRole('checkbox', { name: 'Calendar' })).toBeChecked();

  // The view buttons switch the view and show which one is on.
  await ribbon.getByRole('button', { name: 'Day', exact: true }).click();
  await expect(ribbon.getByRole('button', { name: 'Day', exact: true })).toHaveAttribute('aria-pressed', 'true');
  await ribbon.getByRole('button', { name: 'Month' }).click();
  await expect(ribbon.getByRole('button', { name: 'Month' })).toHaveAttribute('aria-pressed', 'true');
  await ribbon.getByRole('button', { name: 'Week', exact: true }).click();

  // A new event from the ribbon, tomorrow 10:00-11:00 (tomorrow may be in the next week: go there first).
  const tomorrow = new Date();
  tomorrow.setDate(tomorrow.getDate() + 1);
  if (tomorrow.getDay() === 0) await page.getByRole('button', { name: 'Go to next week' }).click();
  await ribbon.getByRole('button', { name: 'New event' }).click();
  const form = page.getByRole('dialog', { name: 'New event' });
  await expect(form).toBeVisible();
  await form.getByLabel('Title').fill('Planning sync');
  const ymd = `${tomorrow.getFullYear()}-${String(tomorrow.getMonth() + 1).padStart(2, '0')}-${String(tomorrow.getDate()).padStart(2, '0')}`;
  await form.getByLabel('Start date').fill(ymd);
  await form.getByLabel('Start time').selectOption(String(10 * 60));
  await form.getByLabel('End date').fill(ymd);
  await form.getByLabel('End time').selectOption(String(11 * 60));
  await form.getByLabel('Location').fill('Room 4');
  await form.getByRole('button', { name: 'Save' }).click();
  await expect(form).toHaveCount(0);

  const block = page.getByRole('button', { name: /^Planning sync, 10:00 AM to 11:00 AM, Room 4/ });
  await expect(block).toBeVisible();

  // The peek shows the details.
  await block.click();
  const peek = page.getByRole('dialog', { name: 'Planning sync' });
  await expect(peek).toBeVisible();
  await expect(peek.getByText('Room 4')).toBeVisible();
  await expect(peek.getByText(/10:00 AM - 11:00 AM/)).toBeVisible();
  // A click on empty time only dismisses the peek (it does not start a new event).
  const blockBox = await block.boundingBox();
  if (!blockBox) throw new Error('no event block');
  await page.mouse.click(blockBox.x + blockBox.width / 2, blockBox.y + 48 * 4);
  await expect(peek).toHaveCount(0);
  await expect(page.getByRole('dialog', { name: 'New event' })).toHaveCount(0);

  // Drag it down one hour (48px per hour).
  const box = await block.boundingBox();
  if (!box) throw new Error('no event block');
  await page.mouse.move(box.x + box.width / 2, box.y + 10);
  await page.mouse.down();
  await page.mouse.move(box.x + box.width / 2, box.y + 34, { steps: 4 });
  await page.mouse.move(box.x + box.width / 2, box.y + 58, { steps: 4 });
  await page.mouse.up();
  await expect(page.getByRole('button', { name: /^Planning sync, 11:00 AM to 12:00 PM/ })).toBeVisible();

  // Edit: a new title.
  await page.getByRole('button', { name: /^Planning sync, 11:00 AM/ }).click();
  await page.getByRole('dialog', { name: 'Planning sync' }).getByRole('button', { name: 'Edit' }).click();
  const edit = page.getByRole('dialog', { name: 'Edit event' });
  await expect(edit.getByLabel('Title')).toHaveValue('Planning sync');
  await edit.getByLabel('Title').fill('Planning review');
  await edit.getByRole('button', { name: 'Save' }).click();
  await expect(page.getByRole('button', { name: /^Planning review, 11:00 AM to 12:00 PM/ })).toBeVisible();

  // A daily series: deleting one occurrence asks which, and leaves the others.
  await ribbon.getByRole('button', { name: 'New event' }).click();
  const series = page.getByRole('dialog', { name: 'New event' });
  await series.getByLabel('Title').fill('Standup');
  await series.getByLabel('Start date').fill(ymd);
  await series.getByLabel('Start time').selectOption(String(9 * 60));
  await series.getByLabel('End date').fill(ymd);
  await series.getByLabel('End time').selectOption(String(9 * 60 + 30));
  await series.getByLabel('Repeat').selectOption('daily');
  await series.getByRole('button', { name: 'Save' }).click();
  await expect(series).toHaveCount(0);
  const standups = page.getByRole('button', { name: /^Standup, 9:00 AM to 9:30 AM/ });
  await expect(standups.first()).toBeVisible();
  const before = await standups.count();
  expect(before).toBeGreaterThan(0);
  await standups.first().click();
  await page.getByRole('dialog', { name: 'Standup' }).getByRole('button', { name: 'Delete' }).click();
  const ask = page.getByRole('dialog', { name: 'Delete event' });
  await expect(ask.getByRole('radio', { name: 'This event' })).toBeChecked();
  await ask.getByRole('button', { name: 'Delete' }).click();
  await expect(standups).toHaveCount(before - 1);

  // Delete the single event.
  await page.getByRole('button', { name: /^Planning review/ }).click();
  await page.getByRole('dialog', { name: 'Planning review' }).getByRole('button', { name: 'Delete' }).click();
  await page.getByRole('dialog', { name: 'Delete event' }).getByRole('button', { name: 'Delete' }).click();
  await expect(page.getByRole('button', { name: /^Planning review/ })).toHaveCount(0);

  expect(errors).toEqual([]);
});

test('people: create, find, edit and delete a contact', async ({ page }) => {
  const errors = watchErrors(page);
  await signIn(page, 'People');
  await expect(page).toHaveURL(/\/mail\/people/);
  await expect(page.getByRole('treeitem', { name: 'Your contacts' })).toHaveAttribute('aria-selected', 'true');

  await page.getByRole('region', { name: 'Ribbon' }).getByRole('button', { name: 'New contact' }).click();
  const form = page.getByRole('dialog', { name: 'New contact' });
  await form.getByLabel('First name').fill('Erin');
  await form.getByLabel('Last name').fill('Walsh');
  await form.getByLabel('Email', { exact: true }).fill('erin@example.org');
  await form.getByLabel('Company').fill('Fabrikam');
  await form.getByRole('button', { name: 'Save' }).click();
  await expect(form).toHaveCount(0);

  const list = page.getByRole('listbox', { name: 'Contact list' });
  await expect(list.getByRole('option', { name: /Erin Walsh/ })).toBeVisible();
  const card = page.getByRole('region', { name: 'Erin Walsh' });
  await expect(card.getByText('erin@example.org')).toBeVisible();

  // The search finds the contact, and the user in the directory.
  await page.getByRole('search').getByLabel('Search contacts and directory').fill('fabrikam');
  await expect(list.getByRole('option')).toHaveCount(1);
  await page.getByRole('search').getByLabel('Search contacts and directory').fill('bob');
  await expect(list.getByRole('option', { name: new RegExp(USER) })).toBeVisible();
  await page.getByRole('search').getByLabel('Search contacts and directory').fill('');

  await card.getByRole('button', { name: 'Edit' }).click();
  const edit = page.getByRole('dialog', { name: 'Edit contact' });
  await edit.getByLabel('Mobile phone').fill('+1 555 0100');
  await edit.getByRole('button', { name: 'Save' }).click();
  await expect(card.getByText('Mobile: +1 555 0100')).toBeVisible();

  await card.getByRole('button', { name: 'Delete' }).click();
  await page.getByRole('dialog', { name: 'Delete contact' }).getByRole('button', { name: 'Delete' }).click();
  await expect(list.getByRole('option', { name: /Erin Walsh/ })).toHaveCount(0);

  expect(errors).toEqual([]);
});
