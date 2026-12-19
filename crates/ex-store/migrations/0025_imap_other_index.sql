-- IMAP SELECT of a folder of appointments, contacts, tasks or notes lists the items without MIME. The rendered
-- message needs only these fields, so one covering index serves the list without reading the item rows (which hold
-- the meeting/contact JSON and the identity). Notes take their body from `props` and are read whole separately.
CREATE INDEX item_imap_other_list ON item(
    account_id, folder_id, uid, id, flags, size, received_at, keywords,
    item_class, subject, from_addr, sent_at, json_extract(props, '$.imapInternalDate')
) WHERE (flags & 64) = 0 AND blob IS NULL;
