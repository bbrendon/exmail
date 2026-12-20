// Shared helpers of the /mail/ UI snapshots (tests/snap/README.md).
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, type Page } from '@playwright/test';
import { PASSWORD, USER, deliver, startServer, type Server } from '../e2e/server';

const SNAP_JS = readFileSync(fileURLToPath(new URL('./snap.js', import.meta.url)), 'utf8');

/** Where the snapshots go: SNAP_OUT, else the git-ignored mail-local/ next to the 365 captures. */
export const OUT = resolve(
  process.env.SNAP_OUT || fileURLToPath(new URL('../../../analysis/raw/webmail-ref/live-2026-12-19/mail-local', import.meta.url)),
);

/** Snapshots `scope` ('ribbon', 'menu', 'dialog' or a CSS selector) of the page as `<OUT>/<name>.json`. */
export async function snap(page: Page, name: string, scope: string): Promise<void> {
  await page.waitForTimeout(300); // menus and dialogs finish their open animation
  const has = await page.evaluate(() => typeof (window as unknown as { snap?: unknown }).snap === 'function');
  if (!has) await page.evaluate(SNAP_JS);
  const json = await page.evaluate(([n, s]) => (window as unknown as { snap: (a: string, b: string) => string }).snap(n, s), [name, scope]);
  mkdirSync(OUT, { recursive: true });
  writeFileSync(join(OUT, `${name}.json`), json);
}

function mail(subject: string, body: string, from = 'Carol Sender <carol@example.net>'): string {
  return [`From: ${from}`, `To: Bob Example <${USER}>`, `Subject: ${subject}`, `Date: ${new Date().toUTCString()}`, 'Message-ID: <' + Math.random().toString(36).slice(2) + '@example.net>', 'Content-Type: text/plain; charset=utf-8', '', body, ''].join('\r\n');
}

/**
 * A `[webmail] assets_dir` holding 365's Segoe UI (the reference captures' font; Microsoft's files, git-ignored, never
 * committed), so text widths match the owner's Chrome. SNAP_ASSETS_DIR overrides; without the font files: undefined
 * (the server then falls back to the system font, silently).
 */
export function fontAssets(): string | undefined {
  if (process.env.SNAP_ASSETS_DIR) return process.env.SNAP_ASSETS_DIR;
  const src = join(process.env.WEBMAIL_REF || '/srv/exchange/analysis/raw/webmail-ref', 'fonts');
  const file = (w: string, ext: string) => join(src, `assets__mail__fonts__v1__fonts__segoeui-westeuropean__segoeui-${w}.${ext}`);
  const weights = ['light', 'semilight', 'regular', 'semibold', 'bold'];
  if (!weights.every((w) => existsSync(file(w, 'woff2')))) return undefined;
  const dir = mkdtempSync(join(tmpdir(), 'snap-assets-'));
  mkdirSync(join(dir, 'fonts/segoeui-westeuropean'), { recursive: true });
  for (const w of weights) for (const ext of ['woff2', 'woff']) if (existsSync(file(w, ext))) copyFileSync(file(w, ext), join(dir, `fonts/segoeui-westeuropean/segoeui-${w}.${ext}`));
  return dir;
}

/** Starts exmail with a few messages in Bob's Inbox and a user folder. */
export async function startSeeded(): Promise<Server> {
  const assets = fontAssets();
  const server = await startServer(assets ? `assets_dir = ${JSON.stringify(assets)}` : undefined);
  for (const [s, b] of [['Lunch on Friday?', 'Are you free?'], ['Build is green again', 'The nightly build passed.'], ['Quarterly numbers', 'Attached are the numbers.']]) {
    await deliver(server.smtpPort, USER, 'carol@example.net', mail(s, b));
  }
  return server;
}

/** Signs Bob in and waits for the Inbox. The ribbon is put in `layout` (Classic by default, as the 365 captures). */
export async function signIn(page: Page, server: Server, layout: 'classic' | 'simplified' = 'classic'): Promise<void> {
  await page.goto(`${server.url}/mail/`);
  await page.getByLabel('Email address').fill(USER);
  await page.getByLabel('Password').fill(PASSWORD);
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(page.getByRole('region', { name: 'Navigation pane' })).toBeVisible();
  const toggle = page.getByRole('button', { name: 'Switch layouts' });
  const classic = (await toggle.getAttribute('aria-expanded')) === 'true';
  if ((layout === 'classic') !== classic) await toggle.click();
}

/** Closes open menus/dialogs. */
export async function dismiss(page: Page): Promise<void> {
  for (let i = 0; i < 3; i++) await page.keyboard.press('Escape');
}
