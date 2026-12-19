-- MAPI incremental change synchronisation (ICS, MS-OXCFXICS).
--
-- ICS tracks two change numbers per message: `change_cn` for content changes and `read_cn` for read-state
-- changes only (a read flip must not make the client download the message again). Both are account modseqs.
-- Triggers maintain them so every existing write path (and every other protocol) stays correct unchanged.
ALTER TABLE item ADD COLUMN change_cn INTEGER NOT NULL DEFAULT 0;
ALTER TABLE item ADD COLUMN read_cn   INTEGER NOT NULL DEFAULT 0;
-- Identity a MAPI client imported (SourceKey, ChangeKey, PredecessorChangeList). `ics_cn` is the `change_cn`
-- the identity was stored at; it is current only while `change_cn` still equals it.
ALTER TABLE item ADD COLUMN src_key BLOB;
ALTER TABLE item ADD COLUMN chg_key BLOB;
ALTER TABLE item ADD COLUMN pcl     BLOB;
ALTER TABLE item ADD COLUMN ics_cn  INTEGER NOT NULL DEFAULT 0;
UPDATE item SET change_cn = modseq;
CREATE INDEX item_src_key ON item(account_id, src_key) WHERE src_key IS NOT NULL;

ALTER TABLE folder ADD COLUMN src_key BLOB;
ALTER TABLE folder ADD COLUMN chg_key BLOB;
ALTER TABLE folder ADD COLUMN pcl     BLOB;
ALTER TABLE folder ADD COLUMN ics_cn  INTEGER NOT NULL DEFAULT 0;
CREATE INDEX folder_src_key ON folder(account_id, src_key) WHERE src_key IS NOT NULL;

-- Next GLOBCNT counter handed to clients by RopGetLocalReplicaIds.
ALTER TABLE account ADD COLUMN replica_next INTEGER NOT NULL DEFAULT 1;

CREATE TRIGGER item_cn_insert AFTER INSERT ON item
BEGIN
    UPDATE item SET change_cn = NEW.modseq WHERE id = NEW.id;
END;

-- A change that only flips the read flag moves `read_cn`; anything else (including a change that touches
-- nothing in the row itself, such as a property overlay edit) is a content change.
CREATE TRIGGER item_cn_update AFTER UPDATE OF modseq ON item WHEN NEW.modseq <> OLD.modseq
BEGIN
    UPDATE item SET
        read_cn = CASE WHEN ((OLD.flags | NEW.flags) - (OLD.flags & NEW.flags)) & 1 <> 0 THEN NEW.modseq ELSE read_cn END,
        change_cn = CASE
            WHEN (((OLD.flags | NEW.flags) - (OLD.flags & NEW.flags)) & ~1) <> 0
              OR ((OLD.flags | NEW.flags) - (OLD.flags & NEW.flags)) = 0
              OR NEW.folder_id <> OLD.folder_id
              OR NEW.subject IS NOT OLD.subject
              OR NEW.keywords IS NOT OLD.keywords
              OR NEW.blob IS NOT OLD.blob
              OR NEW.props IS NOT OLD.props
              OR NEW.item_class IS NOT OLD.item_class
              OR NEW.size IS NOT OLD.size
            THEN NEW.modseq ELSE change_cn END
    WHERE id = NEW.id;
END;
