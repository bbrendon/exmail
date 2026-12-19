-- Search folders share the special key 'search'; see 0011.
-- Many search folders share the key 'search'; the internal folders keep their unique keys.
DROP INDEX folder_special;
CREATE UNIQUE INDEX folder_special ON folder(account_id, special) WHERE special IS NOT NULL AND special <> 'search';

-- "Reminders" and "To-Do Search" used to be created as plain hidden folders with every mailbox. Exchange creates neither
-- (Outlook makes them itself as search folders), and a plain folder of that name makes Outlook's CreateFolder fail.
DELETE FROM folder WHERE special IN ('reminders', 'todosearch') AND NOT EXISTS (SELECT 1 FROM item WHERE item.folder_id = folder.id);

-- The messages a static search found when it was populated.
ALTER TABLE search_folder ADD COLUMN frozen TEXT;
