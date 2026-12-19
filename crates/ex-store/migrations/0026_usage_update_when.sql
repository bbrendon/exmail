-- The per-row usage trigger fired on every `flags` update (a read-flag change on a whole folder updated
-- account_usage once per row). Only a change of folder, size or the hard-deleted bit (64) moves the totals.
DROP TRIGGER usage_item_update;
CREATE TRIGGER usage_item_update AFTER UPDATE OF folder_id, size, flags ON item
WHEN OLD.folder_id IS NOT NEW.folder_id OR OLD.size IS NOT NEW.size OR (OLD.flags & 64) IS NOT (NEW.flags & 64)
BEGIN
    UPDATE account_usage SET
        size          = size          - CASE WHEN OLD.folder_id IN (SELECT id FROM dumpster_folder) THEN 0 ELSE OLD.size END
                                        + CASE WHEN NEW.folder_id IN (SELECT id FROM dumpster_folder) THEN 0 ELSE NEW.size END,
        items         = items         - CASE WHEN OLD.folder_id IN (SELECT id FROM dumpster_folder) OR (OLD.flags & 64) <> 0 THEN 0 ELSE 1 END
                                        + CASE WHEN NEW.folder_id IN (SELECT id FROM dumpster_folder) OR (NEW.flags & 64) <> 0 THEN 0 ELSE 1 END,
        deleted_size  = deleted_size  - CASE WHEN OLD.folder_id IN (SELECT id FROM dumpster_folder) THEN OLD.size ELSE 0 END
                                        + CASE WHEN NEW.folder_id IN (SELECT id FROM dumpster_folder) THEN NEW.size ELSE 0 END,
        deleted_items = deleted_items - CASE WHEN OLD.folder_id IN (SELECT id FROM dumpster_folder) AND (OLD.flags & 64) = 0 THEN 1 ELSE 0 END
                                        + CASE WHEN NEW.folder_id IN (SELECT id FROM dumpster_folder) AND (NEW.flags & 64) = 0 THEN 1 ELSE 0 END
    WHERE account_id = NEW.account_id;
END;
