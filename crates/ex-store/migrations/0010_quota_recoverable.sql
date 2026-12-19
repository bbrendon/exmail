-- Mailbox quotas, Recoverable Items (soft delete) and per-user read state in public folders.

-- Mailbox usage, kept by triggers so the quota check on every delivery is a single row read.
-- `size`/`items` count what a user sees (everything outside the Recoverable Items tree); `deleted_*` count the
-- Recoverable Items tree ("dumpster"). Exchange: Mailbox.GetMessageSize / GetDeletedMessageSize (Quota.CheckForOverQuota).
-- Folder-associated items (flags & 64) count towards the size but not towards the item count.
CREATE TABLE account_usage (
    account_id    INTEGER PRIMARY KEY REFERENCES account(id) ON DELETE CASCADE,
    size          INTEGER NOT NULL DEFAULT 0,
    items         INTEGER NOT NULL DEFAULT 0,
    deleted_size  INTEGER NOT NULL DEFAULT 0,
    deleted_items INTEGER NOT NULL DEFAULT 0
);
INSERT INTO account_usage (account_id) SELECT id FROM account;
UPDATE account_usage SET
    size  = COALESCE((SELECT SUM(size) FROM item WHERE item.account_id = account_usage.account_id), 0),
    items = COALESCE((SELECT COUNT(*) FROM item WHERE item.account_id = account_usage.account_id AND (flags & 64) = 0), 0);

-- Which folders belong to the Recoverable Items tree: the `special` keys the store creates for it.
-- (A view keeps the trigger bodies short.)
CREATE VIEW dumpster_folder AS
    SELECT id FROM folder WHERE special IN ('recoverableitems', 'rdeletions', 'rpurges', 'rversions', 'rdiscoveryholds');

CREATE TRIGGER usage_account_insert AFTER INSERT ON account
BEGIN
    INSERT INTO account_usage (account_id) VALUES (NEW.id);
END;

CREATE TRIGGER usage_item_insert AFTER INSERT ON item
BEGIN
    UPDATE account_usage SET
        size          = size          + CASE WHEN NEW.folder_id IN (SELECT id FROM dumpster_folder) THEN 0 ELSE NEW.size END,
        items         = items         + CASE WHEN NEW.folder_id IN (SELECT id FROM dumpster_folder) OR (NEW.flags & 64) <> 0 THEN 0 ELSE 1 END,
        deleted_size  = deleted_size  + CASE WHEN NEW.folder_id IN (SELECT id FROM dumpster_folder) THEN NEW.size ELSE 0 END,
        deleted_items = deleted_items + CASE WHEN NEW.folder_id IN (SELECT id FROM dumpster_folder) AND (NEW.flags & 64) = 0 THEN 1 ELSE 0 END
    WHERE account_id = NEW.account_id;
END;

CREATE TRIGGER usage_item_delete AFTER DELETE ON item
BEGIN
    UPDATE account_usage SET
        size          = size          - CASE WHEN OLD.folder_id IN (SELECT id FROM dumpster_folder) THEN 0 ELSE OLD.size END,
        items         = items         - CASE WHEN OLD.folder_id IN (SELECT id FROM dumpster_folder) OR (OLD.flags & 64) <> 0 THEN 0 ELSE 1 END,
        deleted_size  = deleted_size  - CASE WHEN OLD.folder_id IN (SELECT id FROM dumpster_folder) THEN OLD.size ELSE 0 END,
        deleted_items = deleted_items - CASE WHEN OLD.folder_id IN (SELECT id FROM dumpster_folder) AND (OLD.flags & 64) = 0 THEN 1 ELSE 0 END
    WHERE account_id = OLD.account_id;
END;

-- A moved item changes folder (and maybe side of the dumpster boundary); a replaced message changes size.
CREATE TRIGGER usage_item_update AFTER UPDATE OF folder_id, size, flags ON item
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

-- Soft-deleted items: where an item in the Recoverable Items tree came from and when it was deleted
-- (PidTagDeletedOn). The purge removes rows older than the retention (RetainDeletedItemsFor).
CREATE TABLE item_dumpster (
    item_id        INTEGER PRIMARY KEY REFERENCES item(id) ON DELETE CASCADE,
    account_id     INTEGER NOT NULL,
    orig_folder_id INTEGER,
    deleted_at     INTEGER NOT NULL      -- unix seconds
);
CREATE INDEX item_dumpster_at ON item_dumpster(deleted_at);

-- Public folders keep read and unread per user (Exchange: Folder.UpdatePerUserReadUnreadTrackingEnabled,
-- PerUser tables). A row means "read by this user"; the item's own SEEN flag is not used in public folders.
CREATE TABLE item_read (
    item_id    INTEGER NOT NULL REFERENCES item(id) ON DELETE CASCADE,
    account_id INTEGER NOT NULL REFERENCES account(id) ON DELETE CASCADE,
    read_at    INTEGER NOT NULL,
    PRIMARY KEY (item_id, account_id)
) WITHOUT ROWID;
CREATE INDEX item_read_user ON item_read(account_id);
