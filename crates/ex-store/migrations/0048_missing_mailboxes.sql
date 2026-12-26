-- A mailbox whose AD user is gone is disconnected by the directory sync and connected again when that user is back
-- (analysis/124). Exchange: MapiDisp MailboxCleanup.SynchronizeDirectoryAndMailboxTable.
-- The archive that was disconnected together with such a mailbox: its mailbox's id, and whether the archive was in
-- use. They come back together.
ALTER TABLE account_all ADD COLUMN disconnected_with   INTEGER;
ALTER TABLE account_all ADD COLUMN disconnected_active INTEGER;
