import { expect, test, type Page } from '@playwright/test';
import { PASSWORD, USER, cmdlet, deliver, startServer, type Server } from './server';

// Settings > Mail > Search folders as live 365 (2026-12-19): the list, then "Add search folder" replaces the pane with the inline form
// (Back to list, numbered steps, Save / Discard once a type is chosen); the folder shows below the Search Folders node of the folder pane
// with its messages in the normal list; edit it, delete it (crates/ex-webmail/src/searchfolders.rs).

let server: Server;
test.use({ viewport: { width: 1465, height: 830 } });
test.beforeAll(async () => {
  test.setTimeout(120_000);
  server = await startServer();
});
test.afterAll(async () => {
  await server?.stop();
});

const mail = (subject: string, from: string) => [`From: ${from}`, `To: Bob Example <${USER}>`, `Subject: ${subject}`, `Date: ${new Date().toUTCString()}`, '', 'body'].join('\r\n');
const pane = (page: Page) => page.getByRole('region', { name: 'Navigation pane' }).locator('[data-section="mailbox"]');
const list = (page: Page) => page.getByRole('listbox', { name: 'Message list' });

async function openPage(page: Page) {
  await page.getByRole('button', { name: 'Settings' }).first().click();
  const dialog = page.getByRole('dialog', { name: 'Settings' });
  await dialog.getByRole('tablist', { name: 'Settings categories' }).getByRole('tab', { name: 'Mail' }).click();
  await dialog.getByRole('tab', { name: 'Search folders', exact: true }).click();
  await expect(dialog.getByRole('heading', { name: 'Search folders', level: 2 })).toBeVisible();
  return dialog;
}

test('add search folders with the inline form, open them in the folder pane, edit one and delete them', async ({ page }) => {
  await deliver(server.smtpPort, USER, 'carol@example.net', mail('Budget review', 'Carol Sender <carol@example.net>'));
  await deliver(server.smtpPort, USER, 'dan@example.net', mail('Team lunch', 'Dan Diner <dan@example.net>'));
  await page.goto(`${server.url}/mail/`);
  await page.getByLabel('Email address').fill(USER);
  await page.getByLabel('Password').fill(PASSWORD);
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(pane(page).getByRole('treeitem', { name: /^Inbox/ })).toBeVisible();
  await expect(pane(page).getByRole('treeitem', { name: /^Search Folders/ })).toHaveCount(0);

  const dialog = await openPage(page);
  await expect(dialog.getByText('A search folder is a virtual folder that provides a view of all email items that match specific search criteria that you set.')).toBeVisible();
  await expect(dialog.getByRole('searchbox', { name: 'Search folders by name' })).toBeVisible();
  await expect(dialog.getByText('No search folders')).toBeVisible();

  // Adding replaces the pane: no modal, "Back to list" returns.
  const add = dialog.getByRole('button', { name: 'Add search folder' });
  await add.click();
  await expect(dialog.getByRole('heading', { name: 'New search folder', level: 2 })).toBeVisible();
  await expect(page.getByRole('dialog', { name: 'Add search folder' })).toHaveCount(0);
  await dialog.getByRole('button', { name: 'Back to list' }).click();
  await expect(dialog.getByText('No search folders')).toBeVisible();
  await add.click();

  // The Save / Discard bar waits for a type. An empty name and a missing type are told in 365's words.
  const name = dialog.getByPlaceholder('Enter search folder name');
  const type = dialog.getByRole('combobox', { name: 'Select search folder type' });
  await expect(dialog.getByRole('button', { name: 'Save', exact: true })).toHaveCount(0);
  await name.focus();
  await name.blur();
  await expect(dialog.getByText('Please enter a search folder name')).toBeVisible();
  await type.click();
  await page.keyboard.press('Escape');
  await expect(dialog.getByText('Please select a search folder type')).toBeVisible();

  // The types are grouped as 365's list is.
  await type.click();
  for (const g of ['Reading mail', 'Mail from people and lists', 'Organizing mail']) await expect(page.getByText(g, { exact: true })).toBeVisible();
  await expect(page.getByRole('option')).toHaveCount(14);
  await page.getByRole('option', { name: 'Mail from specific people' }).click();
  const save = dialog.getByRole('button', { name: 'Save', exact: true });
  await expect(save).toBeDisabled();
  await expect(dialog.getByRole('button', { name: 'Discard' })).toBeEnabled();
  await name.fill('From Carol');
  await dialog.getByRole('combobox', { name: 'Add people' }).fill('carol@example.net');
  await dialog.getByRole('combobox', { name: 'Add people' }).press('Enter');
  await expect(save).toBeEnabled();
  await expect(dialog.locator('[data-step="1"][data-done="true"]')).toHaveCount(1);
  await save.click();
  await expect(dialog.getByRole('list', { name: 'Search folders' }).getByText('From Carol')).toBeVisible();
  await expect(dialog.getByText('Searches all folders')).toBeVisible();

  // Words: subject or body, with the hint of 365.
  await add.click();
  await name.fill('Lunch');
  await type.click();
  await page.getByRole('option', { name: 'Mail with specific words' }).click();
  await expect(save).toBeDisabled();
  await expect(dialog.getByText('Please enter words to search for in email subject and body.')).toBeVisible();
  await dialog.getByPlaceholder('Add keywords to include.').fill('LUNCH');
  await expect(save).toBeEnabled();
  await save.click();
  await expect(dialog.getByRole('list', { name: 'Search folders' }).getByText('Lunch', { exact: true })).toBeVisible();

  // Large mail: 100 KB by default; Old mail: a date.
  await add.click();
  await name.fill('Big');
  await type.click();
  await page.getByRole('option', { name: 'Large mail' }).click();
  await expect(dialog.getByRole('spinbutton', { name: 'Size larger than' })).toHaveValue('100');
  await expect(dialog.getByText('KB', { exact: true })).toBeVisible();
  await dialog.getByRole('button', { name: 'Discard' }).click();
  await add.click();
  await name.fill('Old');
  await type.click();
  await page.getByRole('option', { name: 'Old mail' }).click();
  await expect(dialog.getByLabel('Show mail older than')).toHaveValue(/^\d{4}-\d{2}-\d{2}$/);
  await dialog.getByRole('button', { name: 'Discard' }).click();

  // A second one with the same name is refused in 365's words, in the form.
  await add.click();
  await name.fill('from carol');
  await type.click();
  await page.getByRole('option', { name: 'Unread mail' }).click();
  await save.click();
  await expect(dialog.getByText('A search folder with that name already exists')).toBeVisible();
  await dialog.getByRole('button', { name: 'Back to list' }).click();
  await dialog.getByRole('button', { name: 'Close settings' }).click();

  // The folder pane has the node; From Carol lists the messages of the sender, Lunch those with the word.
  const node = pane(page).getByRole('treeitem', { name: /^Search Folders/ });
  await expect(node).toBeVisible();
  await node.click();
  await pane(page).getByRole('treeitem', { name: /^From Carol/ }).click();
  await expect(list(page).getByRole('option')).toHaveCount(1);
  await expect(list(page).getByRole('option', { name: /Budget review/ })).toBeVisible();
  await pane(page).getByRole('treeitem', { name: /^Lunch/ }).click();
  await expect(list(page).getByRole('option')).toHaveCount(1);
  await expect(list(page).getByRole('option', { name: /Team lunch/ })).toBeVisible();

  // Edit From Carol in the same form: another sender, and only the Inbox with "Search subfolders".
  const again = await openPage(page);
  await again.getByRole('button', { name: 'Edit From Carol' }).click();
  await expect(again.getByRole('heading', { name: 'Edit search folder', level: 2 })).toBeVisible();
  await expect(again.getByPlaceholder('Enter search folder name')).toHaveValue('From Carol');
  const well = again.getByRole('combobox', { name: 'Add people' });
  await again.getByRole('button', { name: 'Remove carol@example.net' }).click();
  await well.fill('dan@example.net');
  await well.press('Enter');
  await again.getByRole('checkbox', { name: 'Filter to specific folders (Optional)' }).check();
  await expect(again.getByRole('checkbox', { name: 'Search subfolders' })).toBeChecked();
  await again.getByRole('button', { name: 'Select folders' }).click();
  await page.getByRole('textbox', { name: 'Search for a folder' }).fill('Inbox');
  await page.getByRole('menuitemcheckbox', { name: /^Inbox/ }).click();
  await page.keyboard.press('Escape');
  await expect(again.getByRole('button', { name: 'Select folders' })).toContainText('Inbox');
  await again.getByRole('button', { name: 'Save', exact: true }).click();
  await expect(again.getByText('Searches Inbox and their subfolders')).toBeVisible();
  await again.getByRole('button', { name: 'Close settings' }).click();
  await expect(list(page).getByRole('option', { name: /Team lunch/ })).toBeVisible();
  await expect(list(page).getByRole('option', { name: /Budget review/ })).toHaveCount(0);

  // Delete: the messages stay in the Inbox.
  const last = await openPage(page);
  for (const n of ['From Carol', 'Lunch']) {
    await last.getByRole('button', { name: `Delete ${n}` }).click();
    await page.getByRole('dialog', { name: 'Delete search folder' }).getByRole('button', { name: 'Delete' }).click();
  }
  await expect(last.getByText('No search folders')).toBeVisible();
  await last.getByRole('button', { name: 'Close settings' }).click();
  await expect(pane(page).getByRole('treeitem', { name: /^Search Folders/ })).toHaveCount(0);
  await pane(page).getByRole('treeitem', { name: /^Inbox/ }).click();
  await expect(list(page).getByRole('option', { name: /Budget review/ })).toBeVisible();
  await expect(list(page).getByRole('option', { name: /Team lunch/ })).toBeVisible();
});

test('Mail sent to public groups: the people picker offers only distribution groups', async ({ page }) => {
  cmdlet(server, 'New-DistributionGroup', '-Name', 'Team Pickles');
  await page.goto(`${server.url}/mail/`);
  await page.getByLabel('Email address').fill(USER);
  await page.getByLabel('Password').fill(PASSWORD);
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(pane(page).getByRole('treeitem', { name: /^Inbox/ })).toBeVisible();
  const dialog = await openPage(page);
  await dialog.getByRole('button', { name: 'Add search folder' }).click();
  await dialog.getByPlaceholder('Enter search folder name').fill('Groups');
  await dialog.getByRole('combobox', { name: 'Select search folder type' }).click();
  await page.getByRole('option', { name: 'Mail sent to public groups' }).click();
  const picker = dialog.getByRole('combobox', { name: 'Add people' });

  // A person of the directory is not offered (Bob Example is a mailbox), the group is; Enter takes the suggestion.
  await picker.fill('pickles');
  await expect(page.getByRole('option', { name: /Team Pickles/ })).toBeVisible();
  await picker.fill('bob');
  await expect(page.getByRole('listbox', { name: 'Suggested contacts' })).toHaveCount(0);
  await picker.press('Enter');
  await expect(dialog.getByRole('button', { name: /^Remove/ })).toHaveCount(0);
  await picker.fill('pickles');
  await page.getByRole('option', { name: /Team Pickles/ }).click();
  await expect(dialog.getByRole('button', { name: 'Remove Team Pickles' })).toBeVisible();
});
