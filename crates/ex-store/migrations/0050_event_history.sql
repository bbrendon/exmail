-- The event history of the mailboxes: one row for each change a client can be told of, written with the change.
-- Exchange: the store's Events table (`EventHistory`), one counter for the whole mailbox database.
CREATE TABLE event_history (
    seq                INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id         INTEGER NOT NULL REFERENCES account_all(id) ON DELETE CASCADE,
    at_ms              INTEGER NOT NULL,
    kind               INTEGER NOT NULL,   -- Exchange's EventType bit: 1 new mail, 2 created, 4 deleted, 8 modified, 16 moved, 32 copied
    is_folder          INTEGER NOT NULL,
    object_id          INTEGER NOT NULL,
    created_modseq     INTEGER NOT NULL,   -- of an item: the generation of its id at the time of the event
    parent_id          INTEGER NOT NULL,
    old_object_id      INTEGER,            -- moved and copied: where it came from
    old_created_modseq INTEGER,
    old_parent_id      INTEGER,
    ipm                INTEGER NOT NULL    -- in an ordinary folder (of a move: the old or the new one)
);
CREATE INDEX event_history_account ON event_history (account_id, seq);
CREATE INDEX event_history_age ON event_history (at_ms);

-- The identity of this database's event counter, carried in every watermark (Exchange: the database's GUID).
INSERT INTO dir_meta (key, value) VALUES ('events.guid', lower(hex(randomblob(16))));
