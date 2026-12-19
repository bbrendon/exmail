-- The generation of the removed item (`item.created_modseq` before the delete or move): EWS item ids carry it (Exchange gives a
-- moved item a new entry id), so a SyncFolderItems Delete names the id the client was given. 0 = unknown (rows from before).
ALTER TABLE tombstone ADD COLUMN created_modseq INTEGER NOT NULL DEFAULT 0;
