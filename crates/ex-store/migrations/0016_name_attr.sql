-- `Name` (the directory RDN) and `DisplayName` are independent in Exchange. Objects that never had a stored Name used
-- their display name as Name; pin that value so a later DisplayName change does not rename them.
INSERT INTO account_attr (account_id, name, value, source)
    SELECT id, 'name', display_name, 'local' FROM account
    WHERE NOT EXISTS (SELECT 1 FROM account_attr a WHERE a.account_id = account.id AND a.name = 'name');
INSERT INTO dir_contact_attr (contact_id, name, value, source)
    SELECT id, 'name', display_name, 'local' FROM dir_contact
    WHERE NOT EXISTS (SELECT 1 FROM dir_contact_attr a WHERE a.contact_id = dir_contact.id AND a.name = 'name');
