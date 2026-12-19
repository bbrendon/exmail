-- The stored message size (PidTagMessageSize, 0x0E08), see `ex_store::msgsize`: what EWS `Size`, IMAP RFC822.SIZE, POP
-- LIST/STAT and the ActiveSync quota check report. `size` stays the length of the MIME blob. `msg_size` is the base
-- (the flag- and category-dependent terms are added at read time); rows written before this column keep NULL, readers
-- see `size` for them and `Store::backfill_message_sizes` fills them in the background.
ALTER TABLE item ADD COLUMN msg_size INTEGER;
-- The IMAP/POP listing reads the size from this covering index alone; it now also carries msg_size.
DROP INDEX item_imap_list;
CREATE INDEX item_imap_list ON item(account_id, folder_id, uid, id, flags, size, received_at, keywords, json_extract(props, '$.imapInternalDate'), msg_size) WHERE (flags & 64) = 0 AND blob IS NOT NULL;
