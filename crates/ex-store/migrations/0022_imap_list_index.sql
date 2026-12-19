-- IMAP SELECT and POP login list the messages of a folder: UID, flags, size, delivery time and keywords (and whether
-- the item carries ImapInternalDate). One covering index, partial like `item_imap_mail`, so the list is read from the
-- index alone, without the item rows (subject, addresses, props, ...).
CREATE INDEX item_imap_list ON item(account_id, folder_id, uid, id, flags, size, received_at, keywords, json_extract(props, '$.imapInternalDate')) WHERE (flags & 64) = 0 AND blob IS NOT NULL;
