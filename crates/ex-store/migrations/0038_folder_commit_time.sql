-- PidTagLocalCommitTimeMax and PidTagDeletedCountTotal of folders.
--
-- Exchange (`LogicalDataModel.Folder`): `Save` sets the LocalCommitTimeMax column to "now" on every save of the
-- folder, also when only its aggregate columns changed (message count, unread count, size, folder count: they are
-- the columns `NeedBumpChangeNumber` exempts, so the folder takes no new change number). A message created in,
-- changed in, moved into or out of, or deleted from the folder, and a subfolder created, changed or removed below
-- it, update those aggregates, so the folder's LocalCommitTimeMax follows every change of its top level objects
-- (MS-OXCFOLD 2.2.2.2.1.14). `Folder.MessageDeleted` adds one to TotalDeletedCount (PidTagDeletedCountTotal,
-- 0x670B0003) for every message that leaves the folder. Cached-mode Outlook watches both in the hierarchy table to
-- decide which folders to synchronize.
--
-- `commit_ms` is that time in milliseconds since the Unix epoch (0: never changed since this migration; readers
-- fall back to the folder's modification time); `deleted_total` the count. Triggers keep both for every writer.
ALTER TABLE folder ADD COLUMN commit_ms INTEGER NOT NULL DEFAULT 0;
ALTER TABLE folder ADD COLUMN deleted_total INTEGER NOT NULL DEFAULT 0;

CREATE TRIGGER folder_commit_item_insert AFTER INSERT ON item
BEGIN
    UPDATE folder SET commit_ms = CAST((julianday('now') - 2440587.5) * 86400000 AS INTEGER) WHERE id = NEW.folder_id;
END;

CREATE TRIGGER folder_commit_item_update AFTER UPDATE OF modseq, folder_id ON item
BEGIN
    UPDATE folder SET commit_ms = CAST((julianday('now') - 2440587.5) * 86400000 AS INTEGER)
    WHERE id IN (NEW.folder_id, OLD.folder_id);
    UPDATE folder SET deleted_total = deleted_total + 1 WHERE id = OLD.folder_id AND NEW.folder_id <> OLD.folder_id;
END;

CREATE TRIGGER folder_commit_item_delete AFTER DELETE ON item
BEGIN
    UPDATE folder SET commit_ms = CAST((julianday('now') - 2440587.5) * 86400000 AS INTEGER),
        deleted_total = deleted_total + 1
    WHERE id = OLD.folder_id;
END;

CREATE TRIGGER folder_commit_folder_insert AFTER INSERT ON folder WHEN NEW.parent_id IS NOT NULL
BEGIN
    UPDATE folder SET commit_ms = CAST((julianday('now') - 2440587.5) * 86400000 AS INTEGER) WHERE id = NEW.parent_id;
END;

CREATE TRIGGER folder_commit_folder_update AFTER UPDATE OF modseq, parent_id ON folder
BEGIN
    UPDATE folder SET commit_ms = CAST((julianday('now') - 2440587.5) * 86400000 AS INTEGER)
    WHERE id IN (NEW.parent_id, OLD.parent_id) AND id <> NEW.id;
END;
