-- The receive-folder table of a mailbox (Exchange: `ReceiveFolderTable`, PK MailboxNumber + MessageClass): message class
-- prefix (stored upper-cased, `ReceiveFolder.SetReceiveFolder`) -> folder. WITHOUT ROWID keeps the primary key order, which
-- is the order RopGetReceiveFolderTable lists. `modified` is `LastModificationTime` in Unix milliseconds.
CREATE TABLE receive_folder (
    account_id    INTEGER NOT NULL REFERENCES account(id) ON DELETE CASCADE,
    message_class TEXT    NOT NULL,
    folder_id     INTEGER NOT NULL REFERENCES folder(id) ON DELETE CASCADE,
    modified      INTEGER NOT NULL,
    PRIMARY KEY (account_id, message_class)
) WITHOUT ROWID;
CREATE INDEX receive_folder_folder ON receive_folder(folder_id);
