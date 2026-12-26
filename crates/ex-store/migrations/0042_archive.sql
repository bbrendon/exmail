-- In-Place Archive: the archive mailbox is an account of kind 'archive' (hidden from every directory listing) linked to its
-- owner. A disabled link keeps the GUID and the data so that a later Enable-Mailbox -Archive reconnects them
-- (Exchange: DisabledArchiveGuid).
CREATE TABLE archive_link (
    primary_id INTEGER PRIMARY KEY REFERENCES account(id) ON DELETE CASCADE,
    archive_id INTEGER NOT NULL UNIQUE REFERENCES account(id) ON DELETE CASCADE,
    guid       TEXT    NOT NULL UNIQUE,
    active     INTEGER NOT NULL DEFAULT 1,
    created_at TEXT    NOT NULL
);
