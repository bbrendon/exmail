-- MAPI support (ex-mapi).

-- Internal folders MAPI clients expect (Common Views, Finder, Sync Issues, ...). They are created hidden, so
-- IMAP, ActiveSync and EWS never list them; MAPI lists them by `special`.
ALTER TABLE folder ADD COLUMN special TEXT;
CREATE UNIQUE INDEX folder_special ON folder(account_id, special) WHERE special IS NOT NULL;

-- Removals of folder-associated items (FAI) must not show up in the tombstone feed of the other protocols.
ALTER TABLE tombstone ADD COLUMN associated INTEGER NOT NULL DEFAULT 0;

-- Per-mailbox named property map (MS-OXCPRPT 2.2.11): (GUID, LID or name) <-> property id 0x8000..0xFFFE.
CREATE TABLE named_prop (
    account_id INTEGER NOT NULL REFERENCES account(id) ON DELETE CASCADE,
    id         INTEGER NOT NULL,
    guid       TEXT    NOT NULL,                  -- lower-case hyphenated
    lid        INTEGER,                           -- set for numeric names
    name       TEXT COLLATE NOCASE,               -- set for string names
    PRIMARY KEY (account_id, id)
);
CREATE UNIQUE INDEX named_prop_lid  ON named_prop(account_id, guid, lid)  WHERE lid IS NOT NULL;
CREATE UNIQUE INDEX named_prop_name ON named_prop(account_id, guid, name) WHERE name IS NOT NULL;

-- Typed property values (MAPI, later EWS extended properties) that neither the MIME message nor the summary
-- columns can hold. `tag` is the 32-bit property tag (id << 16 | type); `value` is the MS-OXCDATA serialisation
-- of the value for that type. At most one value per property id.
CREATE TABLE item_prop (
    item_id INTEGER NOT NULL REFERENCES item(id) ON DELETE CASCADE,
    tag     INTEGER NOT NULL,
    value   BLOB    NOT NULL,
    PRIMARY KEY (item_id, tag)
) WITHOUT ROWID;

CREATE TABLE folder_prop (
    folder_id INTEGER NOT NULL REFERENCES folder(id) ON DELETE CASCADE,
    tag       INTEGER NOT NULL,
    value     BLOB    NOT NULL,
    PRIMARY KEY (folder_id, tag)
) WITHOUT ROWID;
