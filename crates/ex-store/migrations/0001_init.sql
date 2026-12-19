-- Accounts: one mailbox each.
CREATE TABLE account (
    id              INTEGER PRIMARY KEY,
    primary_address TEXT NOT NULL UNIQUE COLLATE NOCASE,
    display_name    TEXT NOT NULL,
    password_hash   TEXT,
    modseq          INTEGER NOT NULL DEFAULT 0,      -- last change number handed out in this mailbox
    created_at      TEXT NOT NULL
);

-- Extra SMTP addresses (Exchange proxyAddresses) that deliver to the account.
CREATE TABLE account_address (
    address    TEXT PRIMARY KEY COLLATE NOCASE,
    account_id INTEGER NOT NULL REFERENCES account(id) ON DELETE CASCADE
);

CREATE TABLE folder (
    id           INTEGER PRIMARY KEY,
    account_id   INTEGER NOT NULL REFERENCES account(id) ON DELETE CASCADE,
    parent_id    INTEGER REFERENCES folder(id) ON DELETE CASCADE,
    display_name TEXT NOT NULL,
    folder_class TEXT NOT NULL,                     -- IPF.Note, IPF.Appointment, ...
    role         TEXT,                              -- well-known folder name, NULL for user folders
    uid_validity INTEGER NOT NULL,
    uid_next     INTEGER NOT NULL DEFAULT 1,
    modseq       INTEGER NOT NULL,
    deleted      INTEGER NOT NULL DEFAULT 0,        -- tombstone for hierarchy sync
    UNIQUE (account_id, role)
);
CREATE INDEX folder_parent ON folder(account_id, parent_id);

CREATE TABLE item (
    id           INTEGER PRIMARY KEY,
    account_id   INTEGER NOT NULL REFERENCES account(id) ON DELETE CASCADE,
    folder_id    INTEGER NOT NULL REFERENCES folder(id) ON DELETE CASCADE,
    uid          INTEGER NOT NULL,                  -- IMAP UID within folder_id
    item_class   TEXT NOT NULL,                     -- IPM.Note, IPM.Appointment, ...
    subject      TEXT NOT NULL DEFAULT '',
    from_addr    TEXT NOT NULL DEFAULT '',
    to_addrs     TEXT NOT NULL DEFAULT '',
    message_id   TEXT,
    sent_at      TEXT,
    received_at  TEXT NOT NULL,
    size         INTEGER NOT NULL,
    flags        INTEGER NOT NULL DEFAULT 0,        -- bit set, see Flags
    keywords     TEXT NOT NULL DEFAULT '[]',        -- JSON array of IMAP keywords / categories
    blob         TEXT,                              -- sha256 of the raw MIME, NULL for non-MIME items
    props        TEXT NOT NULL DEFAULT '{}',        -- JSON properties for calendar/contact/task items
    modseq       INTEGER NOT NULL,
    UNIQUE (folder_id, uid)
);
CREATE INDEX item_folder_modseq ON item(folder_id, modseq);

-- Deleted or moved-out items, so sync protocols can report removals.
CREATE TABLE tombstone (
    item_id    INTEGER NOT NULL,
    folder_id  INTEGER NOT NULL,
    uid        INTEGER NOT NULL,
    modseq     INTEGER NOT NULL,
    PRIMARY KEY (folder_id, item_id, modseq)
);
CREATE INDEX tombstone_folder_modseq ON tombstone(folder_id, modseq);
