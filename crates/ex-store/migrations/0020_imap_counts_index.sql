-- IMAP STATUS counts a folder's messages (those with MIME) from the index alone, and finds the few items without MIME
-- (appointments, contacts, tasks, notes that IMAP shows as rendered messages) without reading the others.
CREATE INDEX item_imap_mail ON item(account_id, folder_id, uid, flags) WHERE (flags & 64) = 0 AND blob IS NOT NULL;
CREATE INDEX item_imap_other ON item(account_id, folder_id) WHERE (flags & 64) = 0 AND blob IS NULL;
