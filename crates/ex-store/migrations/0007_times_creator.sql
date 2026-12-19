-- Creation time, last modification time and creator of messages, creation and last modification time of folders.
--
-- Exchange stores these per object (`TopMessage`: CreationTime, LastModificationTime, CreatorSid; `Folder`:
-- CreationTime, LastModificationTime) and does not derive them from the delivery time: a read flip does not
-- touch the modification time, a content change sets it to "now" (unless the client supplied one).
-- Times are milliseconds since the Unix epoch; `creator` is the account that created the message (NULL: not known,
-- e.g. delivered mail).
ALTER TABLE item ADD COLUMN created_ms  INTEGER NOT NULL DEFAULT 0;
ALTER TABLE item ADD COLUMN modified_ms INTEGER NOT NULL DEFAULT 0;
ALTER TABLE item ADD COLUMN creator     INTEGER;
ALTER TABLE folder ADD COLUMN created_ms  INTEGER NOT NULL DEFAULT 0;
ALTER TABLE folder ADD COLUMN modified_ms INTEGER NOT NULL DEFAULT 0;

-- Existing messages keep the delivery time they showed so far; existing folders get the migration time.
UPDATE item SET
    created_ms  = COALESCE(CAST((julianday(received_at) - 2440587.5) * 86400000 AS INTEGER), CAST((julianday('now') - 2440587.5) * 86400000 AS INTEGER)),
    modified_ms = COALESCE(CAST((julianday(received_at) - 2440587.5) * 86400000 AS INTEGER), CAST((julianday('now') - 2440587.5) * 86400000 AS INTEGER));
UPDATE folder SET
    created_ms  = CAST((julianday('now') - 2440587.5) * 86400000 AS INTEGER),
    modified_ms = CAST((julianday('now') - 2440587.5) * 86400000 AS INTEGER);

CREATE TRIGGER item_times_insert AFTER INSERT ON item
BEGIN
    UPDATE item SET
        created_ms  = CAST((julianday('now') - 2440587.5) * 86400000 AS INTEGER),
        modified_ms = CAST((julianday('now') - 2440587.5) * 86400000 AS INTEGER)
    WHERE id = NEW.id;
END;

-- `item_cn_update` (0005) moves `change_cn` for content changes only, so following it keeps a read flip from
-- touching the modification time.
CREATE TRIGGER item_times_update AFTER UPDATE OF change_cn ON item WHEN NEW.change_cn <> OLD.change_cn
BEGIN
    UPDATE item SET modified_ms = CAST((julianday('now') - 2440587.5) * 86400000 AS INTEGER) WHERE id = NEW.id;
END;

CREATE TRIGGER folder_times_insert AFTER INSERT ON folder
BEGIN
    UPDATE folder SET
        created_ms  = CAST((julianday('now') - 2440587.5) * 86400000 AS INTEGER),
        modified_ms = CAST((julianday('now') - 2440587.5) * 86400000 AS INTEGER)
    WHERE id = NEW.id;
END;

CREATE TRIGGER folder_times_update AFTER UPDATE OF modseq ON folder WHEN NEW.modseq <> OLD.modseq
BEGIN
    UPDATE folder SET modified_ms = CAST((julianday('now') - 2440587.5) * 86400000 AS INTEGER) WHERE id = NEW.id;
END;
