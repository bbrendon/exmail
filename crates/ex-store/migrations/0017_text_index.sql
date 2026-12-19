-- Full-text candidate index (FTS5). It never decides a search result: a protocol layer asks for the items whose text
-- may match, then runs its own matcher over those. So the index only has to be a superset, and an item without an
-- index row ("pending") is always a candidate.
--
-- One row per item, rowid = item.id. `body` holds the distinct words of the text the matcher looks at (subject,
-- sender, recipients, body text, attachment names), already lowercased and split by the protocol layer, separated by
-- blanks; the ascii tokenizer therefore only has to cut at the blanks. Contentless: the text is not stored twice.
CREATE VIRTUAL TABLE item_fts USING fts5(body, content = '', contentless_delete = 1, tokenize = 'ascii', prefix = '2 3');

-- Items whose index row is current. An item missing here is pending: new items copied or imported without text,
-- items whose content changed, and every item that existed before this migration.
CREATE TABLE item_fts_done (item_id INTEGER PRIMARY KEY) WITHOUT ROWID;

-- What the index was built with (tokenizer and text extraction version); a different version empties the index.
CREATE TABLE item_fts_meta (id INTEGER PRIMARY KEY CHECK (id = 1), version INTEGER NOT NULL);

-- Any change of the text drops the row; the writer indexes the new text in the same transaction, or the background
-- indexer does it later. Deleting an item (also by a cascade from its folder or account) drops it too.
CREATE TRIGGER item_fts_insert AFTER INSERT ON item
BEGIN
    DELETE FROM item_fts_done WHERE item_id = NEW.id;
    DELETE FROM item_fts WHERE rowid = NEW.id;
END;

CREATE TRIGGER item_fts_update AFTER UPDATE OF subject, from_addr, to_addrs, blob ON item
WHEN NEW.subject IS NOT OLD.subject OR NEW.from_addr IS NOT OLD.from_addr OR NEW.to_addrs IS NOT OLD.to_addrs OR NEW.blob IS NOT OLD.blob
BEGIN
    DELETE FROM item_fts_done WHERE item_id = OLD.id;
    DELETE FROM item_fts WHERE rowid = OLD.id;
END;

CREATE TRIGGER item_fts_delete AFTER DELETE ON item
BEGIN
    DELETE FROM item_fts_done WHERE item_id = OLD.id;
    DELETE FROM item_fts WHERE rowid = OLD.id;
END;
