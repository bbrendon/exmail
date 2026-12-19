-- What the web mail client's message list sorts and filters on and the item index does not hold: the sender's and
-- recipients' display names, the importance, whether there are attachments, the To and Cc addresses and the mentions.
-- Derived from the start of the message (`ex_store::listindex`); never the only copy of anything.
--
-- An item without a row of the current version (`v`) is pending: it is read when a list needs it, or by the background
-- task. Only changed content makes a row stale, so flags, moves and categories leave it alone.
CREATE TABLE item_list (
    item_id         INTEGER PRIMARY KEY,
    v               INTEGER NOT NULL,
    from_name       TEXT NOT NULL,
    to_names        TEXT NOT NULL,
    importance      INTEGER NOT NULL,              -- 0 low, 1 normal, 2 high (PidTagImportance)
    has_attachments INTEGER NOT NULL,
    recipients      TEXT NOT NULL,                 -- To and Cc addresses, lowercased, one per line
    mentions        TEXT NOT NULL,                 -- X-Mentions addresses, lowercased, one per line
    at_all          INTEGER NOT NULL               -- X-AtAllMention
);

CREATE TRIGGER item_list_insert AFTER INSERT ON item
BEGIN
    DELETE FROM item_list WHERE item_id = NEW.id;
END;

CREATE TRIGGER item_list_update AFTER UPDATE OF blob ON item
WHEN NEW.blob IS NOT OLD.blob
BEGIN
    DELETE FROM item_list WHERE item_id = OLD.id;
END;

CREATE TRIGGER item_list_delete AFTER DELETE ON item
BEGIN
    DELETE FROM item_list WHERE item_id = OLD.id;
END;
