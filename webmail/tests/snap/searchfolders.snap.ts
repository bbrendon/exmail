// Settings > Mail > Search folders against live 365 (measured 2026-12-20, CSS px): the list page, the new-search-folder form, its
// errors and the folder picker. Asserts the key sizes; the structure is snapped as `settings-mail-search-folders-form`.
import { expect, test, type Locator, type Page } from '@playwright/test';
import type { Server } from '../e2e/server';
import { signIn, snap, startSeeded } from './lib';

test.use({ viewport: { width: 1457, height: 812 } });
let server: Server;
test.beforeAll(async () => {
  test.setTimeout(120_000);
  server = await startSeeded();
});
test.afterAll(async () => server?.stop());

async function size(l: Locator): Promise<[number, number]> {
  const b = await l.boundingBox();
  if (!b) throw new Error('not visible');
  return [Math.round(b.width), Math.round(b.height)];
}
const near = (a: [number, number], w: number, h: number) => {
  expect(Math.abs(a[0] - w), `width ${a[0]} vs ${w}`).toBeLessThanOrEqual(1);
  expect(Math.abs(a[1] - h), `height ${a[1]} vs ${h}`).toBeLessThanOrEqual(1);
};

test('search folders page sizes', async ({ page }: { page: Page }) => {
  await signIn(page, server, 'classic');
  await page.getByRole('button', { name: 'Settings' }).first().click();
  const dialog = page.getByRole('dialog', { name: 'Settings' });
  await dialog.getByRole('tablist', { name: 'Settings categories' }).getByRole('tab', { name: 'Mail' }).click();
  await dialog.getByRole('tab', { name: 'Search folders', exact: true }).click();
  const heading = dialog.getByRole('heading', { name: 'Search folders', level: 2 });
  await expect(dialog.getByText('No search folders')).toBeVisible();
  await snap(page, 'settings-mail-search-folders-list', '[role="dialog"][aria-label="Settings"] [role="tabpanel"]');
  const hb = (await heading.boundingBox())!;
  expect(Math.round((await dialog.getByText('A search folder is a virtual folder').boundingBox())!.y - hb.y)).toBe(36);
  near(await size(dialog.getByRole('searchbox', { name: 'Search folders by name' }).locator('..')), 589, 32);
  near(await size(dialog.getByRole('button', { name: 'Add search folder' })), 183, 32);
  near(await size(dialog.locator('svg[width="200"]')), 200, 200);

  await dialog.getByRole('button', { name: 'Add search folder' }).click();
  const name = dialog.getByPlaceholder('Enter search folder name');
  await expect(name).toBeFocused();
  const back = dialog.getByRole('button', { name: 'Back to list' });
  const form = dialog.getByRole('heading', { name: 'New search folder', level: 2 });
  const bb = (await back.boundingBox())!;
  const fb = (await form.boundingBox())!;
  expect(Math.round(fb.y - (bb.y + bb.height))).toBe(32);
  expect(Math.round(fb.x - bb.x)).toBe(16);
  const c1 = dialog.locator('[data-step="1"] [role="img"]');
  near(await size(c1), 32, 32);
  const c2 = dialog.locator('[data-step="2"] [role="img"]');
  expect(Math.round((await c2.boundingBox())!.y - (await c1.boundingBox())!.y)).toBe(78);
  near(await size(dialog.getByRole('combobox', { name: 'Select search folder type' })), 720, 30);

  // Errors: red border and the 12px icon.
  await name.blur();
  const err = dialog.getByText('Please enter a search folder name');
  await expect(err).toBeVisible();
  near(await size(err.locator('svg')), 12, 12);
  expect(await name.locator('..').evaluate((e) => getComputedStyle(e).borderTopColor)).toBe('rgb(209, 52, 56)');
  await dialog.getByRole('combobox', { name: 'Select search folder type' }).click();
  await page.keyboard.press('Escape');
  await expect(dialog.getByText('Please select a search folder type')).toBeVisible();

  // Step 3 fields.
  await name.fill('X');
  await dialog.getByRole('combobox', { name: 'Select search folder type' }).click();
  await page.getByRole('option', { name: 'Large mail' }).click();
  near(await size(dialog.getByRole('spinbutton', { name: 'Size larger than' }).locator('..')), 96, 32);
  await expect(dialog.locator('[data-step="1"][data-done="true"]')).toHaveCount(1);
  await snap(page, 'settings-mail-search-folders-form', '[role="dialog"][aria-label="Settings"] [role="tabpanel"]');
  await dialog.getByRole('checkbox', { name: 'Filter to specific folders (Optional)' }).check();
  near(await size(dialog.getByRole('button', { name: 'Select folders' })), 722, 34);
  await dialog.getByRole('button', { name: 'Select folders' }).click();
  near(await size(page.getByRole('dialog', { name: 'Select folders' }).or(page.locator('.fui-PopoverSurface'))), 712, (await page.locator('.fui-PopoverSurface').boundingBox())!.height);
  await page.getByRole('button', { name: 'Select a different folder' }).click();
  const modal = page.getByRole('dialog', { name: 'Select folder' });
  await expect(modal).toBeVisible();
  await page.waitForTimeout(500); // the open animation scales the surface
  expect((await size(modal))[0]).toBe(490);
  await expect(modal.getByRole('button', { name: 'Select', exact: true })).toBeDisabled();
  await modal.getByRole('treeitem', { name: /Inbox/ }).first().click();
  await modal.getByRole('button', { name: 'Select', exact: true }).click();
  await expect(dialog.getByRole('button', { name: 'Select folders' })).toContainText('Inbox');
});
