-- The AD user of an AD-synchronised mailbox is disabled (`userAccountControl` ACCOUNTDISABLE, 0x2), as last read by the
-- AD directory sync. Such a user cannot sign in to Exchange; exmail refuses its app passwords while this is set.
ALTER TABLE account ADD COLUMN ad_disabled INTEGER NOT NULL DEFAULT 0;
