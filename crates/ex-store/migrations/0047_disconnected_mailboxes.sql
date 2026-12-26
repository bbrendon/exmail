-- Removed and disabled mailboxes are kept (analysis/124). Exchange: the store marks the mailbox Disabled with the
-- date and hard deletes it when the database's MailboxRetention has passed (MapiDisp MailboxCleanup).
--
-- `account` becomes a view of the connected mailboxes, so that every read leaves disconnected ones out unless it names
-- `account_all`; writes name `account_all`. A later migration that adds a column must recreate the view.
ALTER TABLE account RENAME TO account_all;
ALTER TABLE account_all ADD COLUMN disconnected_at      INTEGER;            -- unix seconds; NULL: connected
ALTER TABLE account_all ADD COLUMN disconnect_reason    TEXT;               -- disabled | removed (moving, purging: under way)
ALTER TABLE account_all ADD COLUMN disconnected_address TEXT COLLATE NOCASE; -- the primary address it had
ALTER TABLE account_all ADD COLUMN disconnected_guid    TEXT;               -- the mailbox GUID it had
ALTER TABLE account_all ADD COLUMN disconnected_ad_guid TEXT;
ALTER TABLE account_all ADD COLUMN disconnected_ad_dn   TEXT;
ALTER TABLE account_all ADD COLUMN disconnected_source  TEXT;               -- where the password was checked
ALTER TABLE account_all ADD COLUMN disconnected_held    INTEGER NOT NULL DEFAULT 0; -- was on litigation hold
-- While the items of a disconnected mailbox move to its new row: the row they come from. Such a mailbox is not
-- listed yet.
ALTER TABLE account_all ADD COLUMN disconnect_from      INTEGER;

CREATE VIEW account AS
SELECT id, primary_address, display_name, password_hash, modseq, created_at, replica_next, kind, hidden, source,
       ad_guid, ad_dn, nt_hash, ad_disabled
FROM account_all WHERE disconnected_at IS NULL;

-- What a disabled mailbox's user held elsewhere (group memberships, permissions, forwarding to it): Exchange keeps
-- these on the AD user; they are out of every live table while the mailbox is disconnected.
CREATE TABLE disconnected_ref (
    account_id INTEGER NOT NULL REFERENCES account_all(id) ON DELETE CASCADE,
    tbl        TEXT    NOT NULL,
    data       TEXT    NOT NULL                                             -- the row as JSON
);
CREATE INDEX disconnected_ref_account ON disconnected_ref(account_id);

-- AD users whose mailbox was disabled or removed: the sync gives them no new one (in Exchange the user no longer has
-- mailbox attributes; this server does not write AD).
CREATE TABLE ad_no_mailbox (
    ad_guid TEXT PRIMARY KEY COLLATE NOCASE
) WITHOUT ROWID;
