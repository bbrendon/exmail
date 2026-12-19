import { expect, test, type Page } from '@playwright/test';
import { PASSWORD, USER, startServer, type Server } from './server';

// The calendar commands 365 has (analysis/95-webmail.md §7.16): Split view, Filter, Share calendar, Add calendar, the
// event form's category / Private / response options / optional attendees, the peek's message actions, and the
// Settings > Calendar pages.

let server: Server;

test.use({ viewport: { width: 1465, height: 830 } });

test.beforeAll(async () => {
  test.setTimeout(120_000);
  server = await startServer();
});

test.afterAll(async () => {
  await server?.stop();
});

async function openCalendar(page: Page) {
  await page.goto(`${server.url}/mail/`);
  await page.getByLabel('Email address').fill(USER);
  await page.getByLabel('Password').fill(PASSWORD);
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(page).toHaveURL(/\/mail\/inbox$/);
  await page.getByRole('navigation', { name: 'left-rail-appbar' }).getByRole('button', { name: 'Calendar' }).click();
  await expect(page).toHaveURL(/\/mail\/calendar/);
}

test('calendar: add a calendar, split view, filter, share and the new event options', async ({ page }) => {
  const errors: string[] = [];
  page.on('pageerror', (e) => errors.push(e.message));
  await openCalendar(page);
  const ribbon = page.getByRole('region', { name: 'Ribbon' });
  for (const name of ['Split view', 'Filter', 'Share calendar', 'Print']) await expect(ribbon.getByRole('button', { name })).toBeVisible();

  // Add calendar > Create blank calendar: a second calendar is listed and checked.
  await page.getByRole('button', { name: 'Add calendar' }).click();
  await page.getByRole('menuitem', { name: 'Create blank calendar' }).click();
  const create = page.getByRole('dialog', { name: 'Create blank calendar' });
  await create.getByLabel('Name').fill('Projects');
  await create.getByRole('button', { name: 'Create' }).click();
  await expect(page.getByRole('checkbox', { name: 'Projects' })).toBeChecked();

  // Split view: one column per calendar.
  await ribbon.getByRole('button', { name: 'Split view' }).click();
  await expect(page.getByRole('region', { name: 'Projects' })).toBeVisible();
  await ribbon.getByRole('button', { name: 'Split view' }).click();
  await expect(page.getByRole('region', { name: 'Projects' })).toHaveCount(0);

  // Filter: the button says so while a filter is on; Clear brings everything back.
  await ribbon.getByRole('button', { name: 'Filter', exact: true }).click();
  const filter = page.getByRole('dialog', { name: 'Filter' });
  await filter.getByRole('radio', { name: 'Meetings' }).check();
  await filter.getByRole('button', { name: 'Apply' }).click();
  await expect(ribbon.getByRole('button', { name: 'Filter applied' })).toBeVisible();
  await ribbon.getByRole('button', { name: 'Filter applied' }).click();
  await page.getByRole('dialog', { name: 'Filter' }).getByRole('button', { name: 'Clear filter' }).click();
  await page.getByRole('dialog', { name: 'Filter' }).getByRole('button', { name: 'Apply' }).click();
  await expect(ribbon.getByRole('button', { name: 'Filter', exact: true })).toBeVisible();

  // Share calendar: nobody yet; Show all is there.
  await ribbon.getByRole('button', { name: 'Share calendar' }).click();
  const share = page.getByRole('dialog', { name: 'Share calendar' });
  await expect(share.getByText('This calendar is not shared with anyone.')).toBeVisible();
  await share.getByRole('button', { name: 'Done' }).click();
  await expect(page.getByRole('button', { name: 'Show all' })).toBeVisible();

  // The event form: categories, Private, response options, optional attendees and the rich description.
  await ribbon.getByRole('button', { name: 'New event' }).click();
  const form = page.getByRole('dialog', { name: 'New event' });
  await expect(form.getByRole('button', { name: 'Categorize' })).toBeVisible();
  await form.getByRole('button', { name: 'Private' }).click();
  await expect(form.getByRole('button', { name: 'Private' })).toHaveAttribute('aria-pressed', 'true');
  await form.getByRole('button', { name: 'Optional', exact: true }).click();
  await expect(form.getByLabel('Invite optional attendees')).toBeVisible();
  await expect(form.getByRole('toolbar', { name: 'Format description' })).toBeVisible();
  await form.getByLabel('Title').fill('Private review');
  await form.getByRole('textbox', { name: 'Description' }).fill('Bring the report');
  await form.getByRole('button', { name: 'Save' }).click();
  await expect(form).toHaveCount(0);
  expect(errors).toEqual([]);
});

test('settings: the calendar pages', async ({ page }) => {
  await openCalendar(page);
  await page.getByRole('button', { name: 'Settings' }).first().click();
  const dialog = page.getByRole('dialog', { name: 'Settings' });
  await dialog.getByRole('tab', { name: 'Calendar' }).click();
  for (const name of ['View', 'Events and invitations', 'Shared calendars', 'Work hours and location']) await expect(dialog.getByRole('tab', { name })).toBeVisible();
  await dialog.getByRole('tab', { name: 'Events and invitations' }).click();
  await expect(dialog.getByLabel('Default reminder')).toBeVisible();
  await dialog.getByRole('tab', { name: 'Work hours and location' }).click();
  await expect(dialog.getByText('Meeting hours')).toBeVisible();
  await dialog.getByRole('tab', { name: 'Shared calendars' }).click();
  await expect(dialog.getByText('Share your calendar')).toBeVisible();
});
