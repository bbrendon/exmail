import { expect, test, type Browser, type Page } from '@playwright/test';
import { PASSWORD, PASSWORD_B, USER, USER_B, startServer, type Server } from './server';

// Two mailboxes: Bob (USER) organizes, Erin (USER_B) is invited.
let server: Server;

const VIEWPORT = { width: 1465, height: 830 };
test.use({ viewport: VIEWPORT });

test.beforeAll(async () => {
  test.setTimeout(120_000);
  server = await startServer();
});

test.afterAll(async () => {
  await server?.stop();
});

async function open(browser: Browser, user: string, password: string): Promise<{ page: Page; errors: string[] }> {
  const ctx = await browser.newContext({ ignoreHTTPSErrors: true, viewport: VIEWPORT });
  const page = await ctx.newPage();
  const errors: string[] = [];
  page.on('pageerror', (e) => errors.push(e.message));
  page.on('response', (r) => {
    if (r.status() >= 400 && r.status() !== 401) errors.push(`${r.status()} ${r.url()}`);
  });
  await page.goto(`${server.url}/mail/`);
  await page.getByLabel('Email address').fill(user);
  await page.getByLabel('Password').fill(password);
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(page).toHaveURL(/\/mail\/inbox$/);
  return { page, errors };
}

/** To the calendar, in Day view on tomorrow (Shift+Alt+1, then Ctrl+Alt+Right: the Outlook shortcuts). */
async function calendarTomorrow(page: Page) {
  await page.getByRole('navigation', { name: 'left-rail-appbar' }).getByRole('button', { name: 'Calendar' }).click();
  await expect(page.getByRole('main', { name: /calendar view/ })).toBeVisible();
  await page.locator('body').click({ position: { x: 5, y: 400 } });
  await page.keyboard.press('Shift+Alt+Digit1');
  await expect(page.getByRole('region', { name: 'Ribbon' }).getByRole('button', { name: 'Day', exact: true })).toHaveAttribute('aria-pressed', 'true');
  await page.keyboard.press('Alt+Shift+KeyY');
  await page.keyboard.press('Control+Alt+ArrowRight');
  const t = new Date();
  t.setDate(t.getDate() + 1);
  const label = `${t.toLocaleString('en-US', { month: 'long' })} ${t.getDate()}, ${t.getFullYear()}`;
  await expect(page.getByRole('heading', { name: label })).toBeVisible();
}

function ymdTomorrow(): string {
  const t = new Date();
  t.setDate(t.getDate() + 1);
  return `${t.getFullYear()}-${String(t.getMonth() + 1).padStart(2, '0')}-${String(t.getDate()).padStart(2, '0')}`;
}

async function invite(page: Page, subject: string, startMin: number) {
  await page.keyboard.press('n');
  const form = page.getByRole('dialog', { name: 'New event' });
  await expect(form).toBeVisible();
  await form.getByLabel('Title').fill(subject);
  await form.getByLabel('Invite required attendees').first().fill('erin');
  await form.getByRole('option', { name: /Erin Attendee/ }).click();
  await form.getByLabel('Start date').fill(ymdTomorrow());
  await form.getByLabel('Start time').selectOption(String(startMin));
  await form.getByLabel('End date').fill(ymdTomorrow());
  await form.getByLabel('End time').selectOption(String(startMin + 60));
  return form;
}

test('a meeting from one user to another: invite, accept and decline with a response, propose a new time', async ({ browser }) => {
  const bob = await open(browser, USER, PASSWORD);
  await calendarTomorrow(bob.page);

  // Bob invites Erin; the Scheduling assistant shows both, and moving the meeting time moves the form's start.
  const form = await invite(bob.page, 'Project kickoff', 10 * 60);
  await form.getByRole('tab', { name: 'Scheduling assistant' }).click();
  await expect(form.getByRole('rowheader', { name: /Bob Example \(you\)/ })).toBeVisible();
  await expect(form.getByRole('rowheader', { name: /Erin Attendee/ })).toBeVisible();
  const band = form.getByRole('slider', { name: 'Meeting time' });
  await expect(band).toHaveAttribute('aria-valuetext', /^10:00 AM to 11:00 AM/);
  await band.focus();
  await bob.page.keyboard.press('ArrowRight');
  await expect(band).toHaveAttribute('aria-valuetext', /^10:15 AM to 11:15 AM/);
  // Dragging the band one hour (64px) to the right and back.
  const bb = await band.boundingBox();
  if (!bb) throw new Error('no band');
  const y = bb.y + bb.height / 2;
  await bob.page.mouse.move(bb.x + 20, y);
  await bob.page.mouse.down();
  await bob.page.mouse.move(bb.x + 52, y, { steps: 4 });
  await bob.page.mouse.move(bb.x + 84, y, { steps: 4 });
  await bob.page.mouse.up();
  await expect(band).toHaveAttribute('aria-valuetext', /^11:15 AM to 12:15 PM/);
  const bb2 = await band.boundingBox();
  if (!bb2) throw new Error('no band');
  await bob.page.mouse.move(bb2.x + 20, y);
  await bob.page.mouse.down();
  await bob.page.mouse.move(bb2.x - 44, y, { steps: 6 });
  await bob.page.mouse.up();
  await expect(band).toHaveAttribute('aria-valuetext', /^10:15 AM to 11:15 AM/);
  // Tomorrow may be a weekend day (no suggestions then).
  await expect(form.getByText(/^(Suggested times:|Not a working day)/)).toBeVisible();
  await form.getByRole('tab', { name: 'Event' }).click();
  await expect(form.getByLabel('Start time')).toHaveValue(String(10 * 60 + 15));
  await form.getByRole('button', { name: 'Save' }).click();
  await expect(form).toHaveCount(0);
  await expect(bob.page.getByRole('button', { name: /^Project kickoff, 10:15 AM to 11:15 AM/ })).toBeVisible();

  // A second meeting, for the decline path, and a third, for a proposed new time.
  for (const [subject, at] of [['Budget sync', 14 * 60], ['Design review', 16 * 60]] as const) {
    const f = await invite(bob.page, subject, at);
    await f.getByRole('button', { name: 'Save' }).click();
    await expect(f).toHaveCount(0);
  }

  // Erin has the invitation in her Inbox and in her calendar.
  const erin = await open(browser, USER_B, PASSWORD_B);
  const list = erin.page.getByRole('listbox', { name: 'Message list' });
  await expect(list.getByRole('option').filter({ hasText: 'Project kickoff' })).toBeVisible();
  await expect(list.getByRole('option').filter({ hasText: 'Budget sync' })).toBeVisible();
  await calendarTomorrow(erin.page);
  const kickoff = erin.page.getByRole('button', { name: /^Project kickoff, 10:15 AM to 11:15 AM/ });
  await expect(kickoff).toBeVisible();

  // She accepts from the peek, sending the response.
  await kickoff.click();
  const peek = erin.page.getByRole('dialog', { name: 'Project kickoff' });
  await expect(peek.getByText('Organizer: Bob Example')).toBeVisible();
  await peek.getByRole('button', { name: 'Accept' }).click();
  await erin.page.getByRole('menuitem', { name: 'Send response' }).click();
  await expect(peek).toHaveCount(0);
  await kickoff.click();
  await expect(erin.page.getByRole('dialog', { name: 'Project kickoff' }).getByText('Accepted', { exact: true })).toBeVisible();
  await erin.page.keyboard.press('Escape');

  // She declines the second one (sending the response) ...
  await erin.page.getByRole('button', { name: /^Budget sync/ }).click();
  await erin.page.getByRole('dialog', { name: 'Budget sync' }).getByRole('button', { name: 'Decline' }).click();
  await erin.page.getByRole('menuitem', { name: 'Send response' }).click();
  await expect(erin.page.getByRole('dialog', { name: 'Budget sync' })).toHaveCount(0);

  // ... and answers the third tentatively, proposing an hour later.
  await erin.page.getByRole('button', { name: /^Design review/ }).click();
  await erin.page.getByRole('dialog', { name: 'Design review' }).getByRole('button', { name: 'Tentative' }).click();
  await erin.page.getByRole('menuitem', { name: 'Propose new time' }).click();
  const propose = erin.page.getByRole('dialog', { name: 'Propose new time' });
  await propose.getByLabel('Start').selectOption(String(17 * 60));
  await propose.getByLabel('End').selectOption(String(18 * 60));
  await propose.getByRole('button', { name: 'Tentative and propose' }).click();
  await expect(propose).toHaveCount(0);

  // Bob sees the answers on his meetings and the responses in his Inbox.
  await bob.page.reload();
  await calendarTomorrow(bob.page);
  await bob.page.getByRole('button', { name: /^Project kickoff/ }).click();
  await expect(bob.page.getByRole('dialog', { name: 'Project kickoff' }).getByRole('list', { name: 'Attendees' })).toContainText('Erin Attendee (Accepted)');
  await bob.page.keyboard.press('Escape');
  await bob.page.getByRole('button', { name: /^Budget sync/ }).click();
  await expect(bob.page.getByRole('dialog', { name: 'Budget sync' }).getByRole('list', { name: 'Attendees' })).toContainText('Erin Attendee (Declined)');
  await bob.page.keyboard.press('Escape');
  // A proposed new time is a response too: Bob's meeting records Erin's tentative answer, and the meeting keeps its time.
  await bob.page.getByRole('button', { name: /^Design review, 4:00 PM/ }).click();
  await expect(bob.page.getByRole('dialog', { name: 'Design review' }).getByRole('list', { name: 'Attendees' })).toContainText('Erin Attendee (Tentative)');
  await bob.page.keyboard.press('Escape');

  // The title-bar search of the calendar finds the meeting.
  const search = bob.page.getByRole('search').getByLabel('Search events');
  await search.fill('kickoff');
  await search.press('Enter');
  const results = bob.page.getByRole('region', { name: 'Search results' });
  await expect(results.getByRole('heading', { name: '1 result for "kickoff"' })).toBeVisible();
  await expect(results.getByRole('button', { name: /^Project kickoff/ })).toBeVisible();
  await results.getByRole('button', { name: 'Exit search' }).click();
  await expect(results).toHaveCount(0);

  await bob.page.getByRole('navigation', { name: 'left-rail-appbar' }).getByRole('button', { name: 'Mail' }).click();
  const inbox = bob.page.getByRole('listbox', { name: 'Message list' });
  await expect(inbox.getByRole('option').filter({ hasText: 'Accepted: Project kickoff' })).toBeVisible();
  await expect(inbox.getByRole('option').filter({ hasText: 'Declined: Budget sync' })).toBeVisible();
  // The proposal reaches the organizer as a message about the meeting.
  await expect(inbox.getByRole('option').filter({ hasText: 'Design review' })).toBeVisible();

  expect(bob.errors).toEqual([]);
  expect(erin.errors).toEqual([]);
});

test('calendar shortcuts: views, periods, new event and delete', async ({ browser }) => {
  const { page, errors } = await open(browser, USER, PASSWORD);
  await page.getByRole('navigation', { name: 'left-rail-appbar' }).getByRole('button', { name: 'Calendar' }).click();
  const ribbon = page.getByRole('region', { name: 'Ribbon' });
  await page.locator('body').click({ position: { x: 5, y: 400 } });
  await page.keyboard.press('Shift+Alt+Digit4');
  await expect(ribbon.getByRole('button', { name: 'Month' })).toHaveAttribute('aria-pressed', 'true');
  const now = new Date();
  const monthLabel = (d: Date) => `${d.toLocaleString('en-US', { month: 'long' })} ${d.getFullYear()}`;
  await expect(page.getByRole('heading', { name: monthLabel(now) })).toBeVisible();
  await page.keyboard.press('Shift+ArrowRight');
  await expect(page.getByRole('heading', { name: monthLabel(new Date(now.getFullYear(), now.getMonth() + 1, 1)) })).toBeVisible();
  await page.keyboard.press('Alt+PageUp');
  await page.keyboard.press('Alt+PageUp');
  await expect(page.getByRole('heading', { name: monthLabel(new Date(now.getFullYear(), now.getMonth() - 1, 1)) })).toBeVisible();
  await page.keyboard.press('Alt+Shift+KeyY');
  await expect(page.getByRole('heading', { name: monthLabel(now) })).toBeVisible();
  await page.keyboard.press('Shift+Alt+Digit2');
  await expect(ribbon.getByRole('button', { name: 'Work week' })).toHaveAttribute('aria-pressed', 'true');
  await page.keyboard.press('Shift+Alt+Digit3');
  await expect(ribbon.getByRole('button', { name: 'Week', exact: true })).toHaveAttribute('aria-pressed', 'true');

  // N opens a new event; typing in it does not trigger shortcuts.
  await page.keyboard.press('n');
  const form = page.getByRole('dialog', { name: 'New event' });
  await form.getByLabel('Title').fill('Shortcut test n');
  await form.getByLabel('Start time').selectOption(String(8 * 60));
  await form.getByLabel('End time').selectOption(String(9 * 60));
  await form.getByRole('button', { name: 'Save' }).click();
  await expect(form).toHaveCount(0);
  const block = page.getByRole('button', { name: /^Shortcut test n, 8:00 AM/ });
  await expect(block).toBeVisible();
  // Delete on the focused event asks, then deletes.
  await block.focus();
  await page.keyboard.press('Delete');
  await page.getByRole('dialog', { name: 'Delete event' }).getByRole('button', { name: 'Delete' }).click();
  await expect(block).toHaveCount(0);
  expect(errors).toEqual([]);
});
