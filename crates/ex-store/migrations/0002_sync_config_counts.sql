-- When the item entered its current folder: lets sync protocols tell "added" from "changed".
ALTER TABLE item ADD COLUMN created_modseq INTEGER NOT NULL DEFAULT 0;
UPDATE item SET created_modseq = modseq;

CREATE INDEX item_message_id ON item(account_id, message_id);
CREATE INDEX item_folder_flags ON item(folder_id, flags);

-- Folders hidden from clients (Exchange's PR_ATTR_HIDDEN), e.g. internal sync folders.
ALTER TABLE folder ADD COLUMN hidden INTEGER NOT NULL DEFAULT 0;

-- Per-account settings shared by all protocols (out-of-office, IMAP subscriptions, ...).
-- Values are JSON. Keys are namespaced by owner: "oof", "imap.subscriptions", ...
CREATE TABLE account_config (
    account_id INTEGER NOT NULL REFERENCES account(id) ON DELETE CASCADE,
    key        TEXT NOT NULL,
    value      TEXT NOT NULL,
    modseq     INTEGER NOT NULL,
    PRIMARY KEY (account_id, key)
);
