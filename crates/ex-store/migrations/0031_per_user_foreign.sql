-- Foreign per-user entries of a private mailbox (Exchange: `PerUserTable` rows with `IsForeign`, `PerUser.ForeignEntries`,
-- `PerUser.CreateForeign`): the read/unread IDSET a client uploaded with RopWritePerUserInformation for a public folder it
-- keeps in the mailbox (cached public folder state, migration), keyed by the folder's 22-byte long term id (GUID + GLOBCNT,
-- no padding). `replica_guid` is the replica GUID of that folder (what RopGetPerUserGuid and RopGetPerUserLongTermIds
-- answer), `idset` the normalized REPLGUID-based IDSET. WITHOUT ROWID keeps the key order RopGetAllPerUserLongTermIds lists.
CREATE TABLE per_user_foreign (
    account_id   INTEGER NOT NULL REFERENCES account(id) ON DELETE CASCADE,
    folder_ltid  BLOB    NOT NULL,
    replica_guid BLOB    NOT NULL,
    idset        BLOB    NOT NULL,
    PRIMARY KEY (account_id, folder_ltid)
) WITHOUT ROWID;
