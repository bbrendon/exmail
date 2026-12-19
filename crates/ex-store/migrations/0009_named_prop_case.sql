-- String names of named properties are case sensitive: "Keywords" and "keywords" are two properties
-- (Exchange: StorePropName compares names ordinally). 0004 declared the name column NOCASE.
CREATE TABLE named_prop_cs (
    account_id INTEGER NOT NULL REFERENCES account(id) ON DELETE CASCADE,
    id         INTEGER NOT NULL,
    guid       TEXT    NOT NULL,
    lid        INTEGER,
    name       TEXT,
    PRIMARY KEY (account_id, id)
);
INSERT INTO named_prop_cs (account_id, id, guid, lid, name) SELECT account_id, id, guid, lid, name FROM named_prop;
DROP TABLE named_prop;
ALTER TABLE named_prop_cs RENAME TO named_prop;
CREATE UNIQUE INDEX named_prop_lid  ON named_prop(account_id, guid, lid)  WHERE lid IS NOT NULL;
CREATE UNIQUE INDEX named_prop_name ON named_prop(account_id, guid, name) WHERE name IS NOT NULL;
