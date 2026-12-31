-- The messages delivered to each mailbox in the last days, so a second copy of one (sent to the user and to a group they
-- are in, or sent again) is not stored. Exchange: the store's `DeliveredTo` table.
CREATE TABLE delivered_to (
    account_id      INTEGER NOT NULL REFERENCES account_all(id) ON DELETE CASCADE,
    submit_time     INTEGER NOT NULL,   -- the message's Date, unix seconds
    message_id_hash INTEGER NOT NULL,   -- of the Message-ID; in a public folder mailbox, of the folder too
    PRIMARY KEY (account_id, submit_time, message_id_hash)
) WITHOUT ROWID;
