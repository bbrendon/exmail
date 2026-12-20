// The message-list group header against the numbers measured in live 365 (no capture file exists: asserted directly).
import { expect, test } from '@playwright/test';
import type { Server } from '../e2e/server';
import { signIn, startSeeded } from './lib';

let server: Server;
test.beforeAll(async () => {
  test.setTimeout(120_000);
  server = await startSeeded();
});
test.afterAll(async () => server?.stop());

test('list group header geometry', async ({ page }) => {
  await signIn(page, server, 'classic');
  const list = page.getByRole('listbox', { name: 'Message list' });
  const header = list.getByRole('button', { name: 'Today', exact: true });
  await expect(header).toBeVisible();
  await header.hover();
  const m = await header.evaluate((el) => {
    const r = el.getBoundingClientRect();
    const rel = (e: Element) => {
      const b = e.getBoundingClientRect();
      return [Math.round(b.x - r.x), Math.round(b.y - r.y), Math.round(b.width), Math.round(b.height)];
    };
    const label = [...el.children].find((c) => c.textContent === 'Today')!;
    return {
      w: r.width,
      h: r.height,
      tab: el.getAttribute('tabindex'),
      text: el.textContent,
      chevron: rel(el.querySelector('svg')!),
      label: rel(label),
      labelFs: getComputedStyle(label).fontSize,
      labelFw: getComputedStyle(label).fontWeight,
      btn: rel(el.querySelector('button[aria-label="Header action menu"]')!),
      border: getComputedStyle(el).borderBottomWidth,
    };
  });
  expect(m.h).toBe(29);
  expect(m.tab).toBe('-1');
  expect(m.text).toBe('Today');
  expect(m.chevron).toEqual([40, 8, 12, 12]);
  expect(m.label.slice(0, 2)).toEqual([72, 6]);
  expect(m.labelFs).toBe('12px');
  expect(m.labelFw).toBe('600');
  expect(m.btn).toEqual([m.w - 48, 2, 24, 24]);
  expect(m.border).toBe('1px');
});
