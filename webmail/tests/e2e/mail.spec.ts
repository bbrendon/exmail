import { expect, test, type Locator, type Page } from '@playwright/test';
import { mkdirSync } from 'node:fs';
import { join } from 'node:path';
import { PASSWORD, USER, deliver, startServer, type Server } from './server';

let server: Server;

// Outlook on the web's reference viewport (analysis/95-webmail.md §1.1).
test.use({ viewport: { width: 1465, height: 830 } });

test.beforeAll(async () => {
  test.setTimeout(120_000);
  server = await startServer();
});

test.afterAll(async () => {
  await server?.stop();
});

function mail(subject: string, body: string, from = 'Carol Sender <carol@example.net>', extra: string[] = []): string {
  return [`From: ${from}`, `To: Bob Example <${USER}>`, `Subject: ${subject}`, `Date: ${new Date().toUTCString()}`, ...extra, '', body].join('\r\n');
}

const HTML_WITH_ATTACHMENT = [
  'From: Dana Designer <dana@example.net>',
  `To: ${USER}`,
  'Subject: Quarterly report draft',
  'MIME-Version: 1.0',
  'Content-Type: multipart/mixed; boundary="b1"',
  '',
  '--b1',
  'Content-Type: text/html; charset=utf-8',
  '',
  '<p>Hello Bob,</p><p>Here is the <b>quarterly report</b>. Numbers look good.</p><script>document.title="pwned"</script>',
  '--b1',
  'Content-Type: application/pdf; name="report.pdf"',
  'Content-Disposition: attachment; filename="report.pdf"',
  'Content-Transfer-Encoding: base64',
  '',
  'JVBERi0xLjQK',
  '--b1--',
  '',
].join('\r\n');

async function signIn(page: Page) {
  await page.goto(`${server.url}/mail/`);
  await page.getByLabel('Email address').fill(USER);
  await page.getByLabel('Password').fill(PASSWORD);
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(folder(page, 'Inbox')).toBeVisible();
}

/** A folder of the mailbox tree (not its Favorites copy). */
function folder(page: Page, name: string) {
  return page.getByRole('region', { name: 'Navigation pane' }).locator('[data-section="mailbox"]').getByRole('treeitem', { name: new RegExp(`^${name}`) });
}

/** The bounding box of a locator, rounded. */
async function box(l: Locator) {
  const b = await l.boundingBox();
  expect(b).not.toBeNull();
  return { x: Math.round(b!.x), y: Math.round(b!.y), w: Math.round(b!.width), h: Math.round(b!.height) };
}

/** Somewhere without hover effects (the empty bottom of the app bar). */
async function pointerAway(page: Page) {
  await page.mouse.move(20, (page.viewportSize()?.height ?? 830) - 10);
}

/** A screenshot into `dir` without hover or focus effects. */
async function shot(page: Page, dir: string, name: string) {
  await pointerAway(page);
  await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur?.());
  await page.screenshot({ path: join(dir, name) });
}

async function toggleTheme(page: Page) {
  await page.getByRole('button', { name: 'Access additional features' }).click();
  await page.getByTestId('theme-toggle').click();
}

test('read mail: live delivery, reading pane, unread, flag, delete', async ({ page }) => {
  const errors: string[] = [];
  page.on('console', (m) => {
    // Playwright's own locators inside the script-less sandboxed body frame log this (the frame holds no <script>:
    // asserted below).
    if (/^Blocked script execution in 'about:srcdoc'/.test(m.text())) return;
    if (m.type() === 'error' && !/status of 401/.test(m.text())) errors.push(m.text());
  });
  page.on('pageerror', (e) => errors.push(e.message));
  page.on('response', (r) => {
    if (r.status() >= 400 && r.status() !== 401) errors.push(`${r.status()} ${r.url()}`);
  });

  // A few messages before sign-in.
  await deliver(server.smtpPort, USER, 'carol@example.net', mail('Lunch on Friday?', 'Are you free for lunch on Friday at noon?'));
  await deliver(server.smtpPort, USER, 'erin@example.net', mail('Build is green again', 'The nightly build passed after the fix.', 'Erin Ops <erin@example.net>', ['Importance: high']));
  await deliver(server.smtpPort, USER, 'dana@example.net', HTML_WITH_ATTACHMENT);

  await signIn(page);
  const list = page.getByRole('listbox', { name: 'Message list' });
  await expect(list.getByRole('option')).toHaveCount(3);
  // Date groups collapse and expand.
  const today = list.getByRole('button', { name: /^Today/ });
  await expect(today).toHaveAttribute('aria-expanded', 'true');
  await today.click();
  await expect(list.getByRole('option')).toHaveCount(0);
  await today.click();
  await expect(list.getByRole('option')).toHaveCount(3);
  // Newest first; unread items are marked.
  await expect(list.getByRole('option').first()).toContainText('Quarterly report draft');
  await expect(list.locator('[data-unread]')).toHaveCount(3);
  const inbox = folder(page, 'Inbox');
  await expect(inbox).toContainText('3');
  // Opened from Favorites (the default): that copy is the selected one.
  await expect(inbox).toHaveAttribute('aria-label', 'Inbox 3 unread');
  const favInbox = page.getByRole('region', { name: 'Navigation pane' }).locator('[data-section="favorites"]').getByRole('treeitem', { name: /^Inbox/ });
  await expect(favInbox).toHaveAttribute('aria-label', 'Inbox selected 3 unread');

  // The layout of Outlook on the web at 1465x830 (§2.1, §2.2, §2.4): 48px title bar and app bar, 40x40 app buttons,
  // the 76px ribbon, the 214px folder pane, the 557px list with its 55px header and 72px rows, the reading pane to
  // the right edge (8px margin).
  const appBar = page.getByRole('navigation', { name: 'left-rail-appbar' });
  expect(await box(appBar.getByRole('button', { name: 'Mail' }))).toEqual({ x: 4, y: 51, w: 40, h: 40 });
  expect(await box(appBar.getByRole('button', { name: 'Calendar' }))).toEqual({ x: 4, y: 97, w: 40, h: 40 });
  expect(await box(page.getByRole('region', { name: 'Ribbon' }))).toEqual({ x: 49, y: 48, w: 1408, h: 76 });
  expect(await box(page.getByRole('region', { name: 'Navigation pane' }))).toEqual({ x: 50, y: 124, w: 214, h: 706 });
  const column = await box(page.getByRole('complementary', { name: 'Message list' }));
  expect(column).toMatchObject({ x: 269, y: 133, w: 557 });
  expect(await box(list)).toMatchObject({ x: 269, y: 188, w: 557 });
  // A row with attachment chips is 108px tall (§2.4), the others 72px.
  expect((await box(list.getByRole('option').first())).h).toBe(108);
  await expect(list.getByRole('option').first().getByTestId('attachment-chips')).toContainText('report.pdf');
  expect((await box(list.getByRole('option', { name: /Lunch on Friday/ }))).h).toBe(72);
  const search = await box(page.getByRole('search').getByTestId('mail-search-box'));
  expect(search).toMatchObject({ x: 264, w: 557, h: 32 });
  const reading = await box(page.getByRole('main', { name: 'Reading Pane' }));
  expect(reading.x + reading.w).toBe(1457);
  expect(reading.y).toBe(132);
  expect(reading.y + reading.h).toBe(830);
  await expect(page.getByRole('button', { name: 'New mail' })).toBeEnabled();
  await expect(page.getByRole('region', { name: 'Ribbon' }).getByRole('button', { name: 'Reply', exact: true })).toBeDisabled();

  // New mail shows up live, and the folder's unread count follows.
  await deliver(server.smtpPort, USER, 'frank@example.net', mail('Live delivery check', 'This one arrived while the page was open.', 'Frank Field <frank@example.net>'));
  const live = list.getByRole('option', { name: /Live delivery check/ });
  await expect(live).toBeVisible({ timeout: 15_000 });
  await expect(inbox).toContainText('4');

  // The HTML message opens in the reading pane: filtered body in the sandboxed frame, the attachment listed.
  await list.getByRole('option', { name: /Quarterly report draft/ }).click();
  const pane = page.getByRole('main', { name: 'Reading Pane' });
  await expect(pane.getByRole('heading', { name: 'Quarterly report draft' })).toBeVisible();
  await expect(pane.getByTestId('reading-sender')).toHaveText('Dana Designer');
  const frame = page.frameLocator('[data-testid="message-body"]');
  await expect(frame.getByText('Numbers look good.')).toBeVisible();
  await expect(frame.locator('script')).toHaveCount(0);
  await expect(page.getByTestId('message-body')).toHaveAttribute('sandbox', 'allow-popups allow-popups-to-escape-sandbox');
  const chip = pane.getByRole('listitem').filter({ hasText: 'report.pdf' });
  await expect(chip).toBeVisible();
  await expect(chip).toHaveAttribute('href', /\/attachments\/\d+\/\$value$/);
  expect(await page.title()).not.toBe('pwned');

  // Open the live message: it is marked read.
  await live.click();
  await expect(pane.getByRole('heading', { name: 'Live delivery check' })).toBeVisible();
  await expect(frame.getByText('This one arrived while the page was open.')).toBeVisible();
  await expect(live).not.toHaveAttribute('data-unread', /.*/);
  const id = await live.getAttribute('data-message-id');
  expect(id).toBeTruthy();
  const isRead = () => page.evaluate(async (mid) => (await (await fetch(`/mail/api/v1/me/messages/${mid}`)).json()).isRead as boolean, id);
  await expect.poll(isRead).toBe(true);

  // Ctrl+U marks it unread again (on the server too), Ctrl+Q read.
  await page.keyboard.press('Control+U');
  await expect(live).toHaveAttribute('data-unread', 'true');
  await expect.poll(isRead).toBe(false);
  await page.keyboard.press('Control+Q');
  await expect(live).not.toHaveAttribute('data-unread', /.*/);
  await expect.poll(isRead).toBe(true);

  // The hover action flags it.
  await live.hover();
  await live.getByRole('button', { name: 'Flag this message' }).click();
  await expect(live.getByRole('button', { name: 'Unflag this message' })).toBeVisible();
  // Away from the pointer the item shows its flag icon.
  await pointerAway(page);
  await expect(live.getByLabel('Flagged')).toBeVisible();

  // Arrow keys move the selection.
  await page.keyboard.press('ArrowDown');
  await expect(list.getByRole('option', { selected: true })).toContainText('Quarterly report draft');
  await page.keyboard.press('ArrowUp');
  await expect(list.getByRole('option', { selected: true })).toContainText('Live delivery check');

  // The ribbon's commands act on the open message: read state, flag, move.
  const ribbon = page.getByRole('region', { name: 'Ribbon' });
  const build = list.getByRole('option', { name: /Build is green again/ });
  await build.click();
  await expect(pane.getByRole('heading', { name: 'Build is green again' })).toBeVisible();
  await expect(build).not.toHaveAttribute('data-unread', /.*/);
  await ribbon.getByRole('button', { name: 'Read / Unread' }).click();
  await expect(build).toHaveAttribute('data-unread', 'true');
  await ribbon.getByRole('button', { name: 'Read / Unread' }).click();
  await expect(build).not.toHaveAttribute('data-unread', /.*/);
  await ribbon.getByRole('button', { name: 'Flag / Unflag' }).click();
  await pointerAway(page);
  await expect(build.getByLabel('Flagged')).toBeVisible();
  await ribbon.getByRole('button', { name: 'Flag / Unflag' }).click();
  await expect(build.getByLabel('Flagged')).toHaveCount(0);
  await ribbon.getByRole('button', { name: 'Move to' }).click();
  await page.getByRole('searchbox', { name: 'Search for a folder' }).fill('Junk');
  await page.getByRole('menuitem', { name: 'Junk Email' }).click();
  await expect(build).toHaveCount(0);
  await expect(list.getByRole('option')).toHaveCount(3);
  await folder(page, 'Junk Email').click();
  await expect(list.getByRole('option', { name: /Build is green again/ })).toBeVisible();
  await folder(page, 'Inbox').click();
  await expect(list.getByRole('option')).toHaveCount(3);

  // Focused / Other: delivery sorts bulk mail (List-Unsubscribe) into Other; its unread count is on the tab.
  await page.getByRole('tab', { name: 'Other' }).click();
  await expect(page.getByText('Nothing in Other')).toBeVisible();
  await page.getByRole('tab', { name: 'Focused' }).click();
  await deliver(server.smtpPort, USER, 'deals@shop.example', mail('Weekly deals', 'Everything must go.', 'Deals <deals@shop.example>', ['List-Unsubscribe: <mailto:unsubscribe@shop.example>']));
  const otherTab = page.getByRole('tab', { name: /^Other/ });
  await expect(otherTab).toHaveAccessibleName('Other, 1 unread', { timeout: 15_000 });
  await expect(list.getByRole('option')).toHaveCount(3);
  await expect(list.getByRole('option', { name: /Weekly deals/ })).toHaveCount(0);
  await otherTab.click();
  const deals = list.getByRole('option', { name: /Weekly deals/ });
  await expect(deals).toBeVisible();
  await expect(list.getByRole('option')).toHaveCount(1);
  // The context menu moves it to Focused.
  await deals.click({ button: 'right' });
  await page.getByTestId('message-menu').getByRole('menuitem', { name: 'Move', exact: true }).click();
  await page.getByRole('menuitem', { name: 'Move to Focused inbox', exact: true }).click();
  await expect(deals).toHaveCount(0);
  await expect(page.getByText('Nothing in Other')).toBeVisible();
  await page.getByRole('tab', { name: 'Focused' }).click();
  await expect(list.getByRole('option')).toHaveCount(4);
  await expect(list.getByRole('option', { name: /Weekly deals/ })).toBeVisible();
  // And back to Other (the rest of the test counts three Focused messages).
  await list.getByRole('option', { name: /Weekly deals/ }).click({ button: 'right' });
  await page.getByTestId('message-menu').getByRole('menuitem', { name: 'Move', exact: true }).click();
  await page.getByRole('menuitem', { name: 'Move to Other inbox', exact: true }).click();
  await expect(list.getByRole('option')).toHaveCount(3);

  // Screenshots (1465x830 light and dark, 1024x830, 600x830) when asked for.
  const shots = process.env.WEBMAIL_SCREENSHOTS;
  if (shots) {
    mkdirSync(shots, { recursive: true });
    await list.getByRole('option', { name: /Quarterly report draft/ }).click();
    await expect(frame.getByText('Numbers look good.')).toBeVisible();
    const dark = (await page.evaluate(() => localStorage.getItem('exmail.webmail.theme'))) === 'dark';
    await shot(page, shots, dark ? 'mail-1465-dark.png' : 'mail-1465-light.png');
    await toggleTheme(page);
    await expect(frame.getByText('Numbers look good.')).toBeVisible();
    await shot(page, shots, dark ? 'mail-1465-light.png' : 'mail-1465-dark.png');
    await toggleTheme(page);
    await page.setViewportSize({ width: 1024, height: 830 });
    await shot(page, shots, 'mail-1024.png');
  }

  // 1024: the list narrows to 380px, the reading pane keeps the rest.
  await page.setViewportSize({ width: 1024, height: 830 });
  await expect.poll(async () => (await box(page.getByRole('complementary', { name: 'Message list' }))).w).toBe(380);
  const reading1024 = await box(page.getByRole('main', { name: 'Reading Pane' }));
  expect(reading1024.x + reading1024.w).toBe(1016);

  // 600: the folder pane folds away, the list fills the column; an open message replaces it, with previous / next /
  // close.
  await folder(page, 'Inbox').click();
  await expect(page).toHaveURL(/\/mail\/inbox$/);
  await page.setViewportSize({ width: 600, height: 830 });
  await expect(page.getByRole('region', { name: 'Navigation pane' })).toBeHidden();
  await expect(ribbon.getByRole('button', { name: 'Show navigation pane' })).toBeVisible();
  expect(await box(page.getByRole('complementary', { name: 'Message list' }))).toMatchObject({ x: 57, w: 534 });
  if (shots) {
    await shot(page, shots, 'mail-600.png');
  }
  // The newest message: no previous one.
  await list.getByRole('option', { name: /Live delivery check/ }).click();
  await expect(page.getByRole('complementary', { name: 'Message list' })).toHaveCount(0);
  await expect(pane.getByRole('heading', { name: 'Live delivery check' })).toBeVisible();
  await expect(pane.getByRole('button', { name: 'Open the previous item' })).toBeDisabled();
  await pane.getByRole('button', { name: 'Open the next item' }).click();
  await expect(pane.getByRole('heading', { name: 'Quarterly report draft' })).toBeVisible();
  await expect(frame.getByText('Numbers look good.')).toBeVisible();
  if (shots) {
    await shot(page, shots, 'mail-600-message.png');
  }
  await pane.getByRole('button', { name: 'Close' }).click();
  await expect(list.getByRole('option')).toHaveCount(3);
  // The hamburger opens the folder pane over the list; a folder choice closes it.
  await ribbon.getByRole('button', { name: 'Show navigation pane' }).click();
  await folder(page, 'Inbox').click();
  await expect(page.getByRole('region', { name: 'Navigation pane' })).toBeHidden();
  await page.setViewportSize({ width: 1465, height: 830 });

  // Delete moves it to Deleted Items and selects the next message.
  await live.click();
  await expect(live).toHaveAttribute('aria-selected', 'true');
  await expect(page.getByRole('listbox', { name: 'Message list' })).toBeFocused();
  await page.keyboard.press('Delete');
  await expect(list.getByRole('option', { name: /Live delivery check/ })).toHaveCount(0);
  await expect(list.getByRole('option')).toHaveCount(2);
  await folder(page, 'Deleted Items').click();
  await expect(page).toHaveURL(/\/mail\/deleteditems/);
  await expect(list.getByRole('option', { name: /Live delivery check/ })).toBeVisible();

  expect(errors).toEqual([]);
});
