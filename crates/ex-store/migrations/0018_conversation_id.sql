-- The conversation of a message (`ex_store::conversation::id`: the first 16 bytes of the SHA-256 of the lowercased
-- conversation topic), stored so a conversation is found by index instead of by hashing every subject of the mailbox.
--
-- Adding a NULL column and the indexes is quick; no row is rewritten here. Existing rows stay NULL ("pending") and
-- the store fills them in small batches in the background. A reader never relies on the column being complete: it
-- also looks at the pending rows (conv_id IS NULL) and hashes their subject itself.
ALTER TABLE item ADD COLUMN conv_id BLOB;

CREATE INDEX item_conv ON item(account_id, conv_id);
-- Rows still to be filled in; empty (and free) once the backfill is done.
CREATE INDEX item_conv_pending ON item(id) WHERE conv_id IS NULL;
-- What listing the conversations of a folder reads, without touching the rows themselves.
CREATE INDEX item_folder_conv ON item(account_id, folder_id, conv_id, received_at, id, item_class, flags) WHERE (flags & 64) = 0;

-- A changed subject invalidates the conversation (unless the same statement set it); the next backfill pass sets it.
CREATE TRIGGER item_conv_subject AFTER UPDATE OF subject ON item WHEN NEW.subject IS NOT OLD.subject AND NEW.conv_id IS OLD.conv_id
BEGIN
    UPDATE item SET conv_id = NULL WHERE id = NEW.id;
END;
