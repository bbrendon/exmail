import { expect, test, type Page } from '@playwright/test';
import { PASSWORD, USER, deliver, startServer, type Server } from './server';

// Swipe actions of the message list on touch (365: owa.AppBoot module 278846 swipe wrapper, thresholds 3 / 56 / 15px;
// module 13507 colours and icons; defaults right = Mark as read, left = Delete; analysis/95-webmail.md §7.39).

let server: Server;
test.use({ viewport: { width: 1465, height: 830 }, hasTouch: true });

function mail(subject: string, n: number): string {
  return [`From: Carol <carol@example.net>`, `To: Bob Example <${USER}>`, `Subject: ${subject}`, `Date: Mon, 14 Dec 2026 0${n}:00:00 +0000`, `Message-ID: <sw${n}@example.net>`, '', `Body of ${subject}.`].join('\r\n');
}

test.beforeAll(async () => {
  test.setTimeout(120_000);
  server = await startServer();
});
test.afterAll(async () => server?.stop());

const list = (page: Page) => page.getByRole('listbox', { name: 'Message list' });

async function signIn(page: Page) {
  await page.goto(`${server.url}/mail/`);
  await page.getByLabel('Email address').fill(USER);
  await page.getByLabel('Password').fill(PASSWORD);
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(list(page)).toBeVisible();
}

/** A finger drag over the row of `subject`, by `dx` pixels, lifted at the end unless `hold`. */
async function drag(page: Page, subject: string, dx: number, opts: { hold?: boolean; dy?: number } = {}) {
  const box = (await list(page).getByRole('option', { name: new RegExp(subject) }).boundingBox())!;
  const x0 = box.x + box.width / 2;
  const y0 = box.y + box.height / 2;
  const cdp = await page.context().newCDPSession(page);
  const send = (type: 'touchStart' | 'touchMove' | 'touchEnd',  x: number, y: number) => cdp.send('Input.dispatchTouchEvent', { type, touchPoints: type === 'touchEnd' ? [] : [{ x, y }] });
  await send('touchStart', x0, y0);
  const steps = 8;
  for (let i = 1; i <= steps; i++) await send('touchMove', x0 + (dx * i) / steps, y0 + ((opts.dy ?? 0) * i) / steps);
  if (!opts.hold) await send('touchEnd', 0, 0);
  return { cdp, send, x: x0 + dx, y: y0 + (opts.dy ?? 0) };
}

test('swipe right marks as read, left deletes, short and vertical drags do nothing', async ({ page }) => {
  await deliver(server.smtpPort, USER, 'carol@example.net', mail('Swipe alpha', 1));
  await deliver(server.smtpPort, USER, 'carol@example.net', mail('Swipe beta', 2));
  await signIn(page);
  const alpha = list(page).getByRole('option', { name: /Swipe alpha/ });
  const beta = list(page).getByRole('option', { name: /Swipe beta/ });
  await expect(alpha).toHaveAttribute('data-unread', 'true');

  // 40px (< 56) does nothing and shows the neutral reveal while held.
  const held = await drag(page, 'Swipe alpha', 40, { hold: true });
  const reveal = page.getByTestId('swipe-reveal-right');
  await expect(reveal).toHaveAttribute('data-swipe-action', 'read');
  await expect(reveal).not.toHaveAttribute('data-swipe-passed', 'true');
  await held.send('touchEnd', 0, 0);
  await expect(reveal).toHaveCount(0);
  await expect(alpha).toHaveAttribute('data-unread', 'true');

  // A mostly vertical drag is a scroll.
  await drag(page, 'Swipe alpha', 10, { dy: 60 });
  await expect(page.getByTestId('swipe-reveal-right')).toHaveCount(0);
  await expect(alpha).toHaveAttribute('data-unread', 'true');

  // Past 56px the action's colours show; lifting runs it.
  const far = await drag(page, 'Swipe alpha', 100, { hold: true });
  await expect(page.getByTestId('swipe-reveal-right')).toHaveAttribute('data-swipe-passed', 'true');
  await far.send('touchEnd', 0, 0);
  await expect(alpha).not.toHaveAttribute('data-unread', 'true');

  // Swipe left: Delete.
  await drag(page, 'Swipe beta', -100);
  await expect(beta).toHaveCount(0);
  await expect(list(page).getByRole('option', { name: /Swipe alpha/ })).toHaveCount(1);
});

test('the swipe actions follow Settings > Customize actions', async ({ page }) => {
  await deliver(server.smtpPort, USER, 'carol@example.net', mail('Swipe gamma', 3));
  await signIn(page);
  await page.evaluate(() => {
    const k = 'exmail.webmail.prefs';
    localStorage.setItem(k, JSON.stringify({ ...JSON.parse(localStorage.getItem(k) ?? '{}'), swipeRight: 'flag', swipeLeft: 'archive' }));
  });
  await page.reload();
  await expect(list(page)).toBeVisible();
  const gamma = list(page).getByRole('option', { name: /Swipe gamma/ });
  await drag(page, 'Swipe gamma', 100);
  await expect(gamma.getByLabel('Flagged')).toBeVisible();
  await drag(page, 'Swipe gamma', -100);
  await expect(gamma).toHaveCount(0);
});
