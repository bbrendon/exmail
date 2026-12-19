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

async function signIn(page: Page) {
  await page.goto(`${server.url}/mail/`);
  await page.getByLabel('Email address').fill(USER);
  await page.getByLabel('Password').fill(PASSWORD);
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(page).toHaveURL(/\/mail\/inbox$/);
  await page.getByRole('navigation', { name: 'left-rail-appbar' }).getByRole('button', { name: 'To Do' }).click();
}

test('to do: lists, add, complete, details, repeat and delete', async ({ page }) => {
  const errors: string[] = [];
  page.on('pageerror', (e) => errors.push(e.message));
  page.on('response', (r) => {
    if (r.status() >= 400 && r.status() !== 401) errors.push(`${r.status()} ${r.url()}`);
  });
  await signIn(page);
  await expect(page).toHaveURL(/\/mail\/todo(\/tasks)?$/);
  const nav = page.getByRole('navigation', { name: 'To Do lists' });
  for (const n of ['Important', 'Planned', 'All tasks', 'Flagged email', 'Tasks']) await expect(nav.getByRole('button', { name: n, exact: true })).toBeVisible();

  // A new list.
  await nav.getByRole('button', { name: 'New list' }).click();
  await page.getByLabel('List name').fill('Groceries');
  await page.getByLabel('List name').press('Enter');
  await expect(nav.getByRole('button', { name: 'Groceries' })).toBeVisible();
  await expect(page.getByRole('heading', { name: 'Groceries' })).toBeVisible();

  // Add two tasks.
  const add = page.getByLabel('Add a task');
  await add.fill('Buy milk');
  await add.press('Enter');
  await add.fill('Buy bread');
  await add.press('Enter');
  const rows = page.getByTestId('todo-row');
  await expect(rows).toHaveCount(2);

  // Details: due date and importance, then the Planned and Important views list it.
  await rows.filter({ hasText: 'Buy milk' }).click();
  const details = page.getByRole('complementary', { name: 'Task details' });
  await details.getByLabel('Due date').fill('2027-03-04');
  await details.getByRole('button', { name: 'Mark as important' }).click();
  await expect(details.getByLabel('Repeat')).toBeEnabled();
  await details.getByLabel('Repeat').selectOption('weekly');
  await details.getByLabel('Notes').fill('2 litres');
  await details.getByLabel('Notes').blur();
  await nav.getByRole('button', { name: 'Planned' }).click();
  await expect(rows).toHaveCount(1);
  await expect(rows.first()).toContainText('Buy milk');
  await nav.getByRole('button', { name: 'Important' }).click();
  await expect(rows).toHaveCount(1);

  // Complete a task: it moves into the Completed section.
  await nav.getByRole('button', { name: 'Groceries' }).click();
  await page.getByRole('button', { name: 'Mark Buy bread as completed' }).click();
  await expect(rows).toHaveCount(1);
  await page.getByRole('button', { name: /Completed/ }).click();
  await expect(rows).toHaveCount(2);
  await page.getByRole('button', { name: 'Mark Buy bread as not completed' }).click();
  await expect(page.getByRole('button', { name: /Completed/ })).toHaveCount(0);

  // Delete the task, then the list.
  await rows.filter({ hasText: 'Buy bread' }).click();
  await page.getByRole('complementary', { name: 'Task details' }).getByRole('button', { name: 'Delete task' }).click();
  await expect(rows).toHaveCount(1);
  await page.getByRole('button', { name: 'Delete list' }).click();
  await page.getByRole('button', { name: 'Delete list' }).last().click();
  await expect(nav.getByRole('button', { name: 'Groceries' })).toHaveCount(0);
  expect(errors).toEqual([]);
});
