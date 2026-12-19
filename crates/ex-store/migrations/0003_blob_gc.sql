-- Message files that may have lost their last reference (item deleted or content replaced).
-- Store::collect_garbage deletes the file once nothing references it and it has not been touched for a while.
CREATE TABLE blob_orphan (
    hash TEXT PRIMARY KEY,
    at   INTEGER NOT NULL   -- unix seconds when it became a candidate
);
CREATE INDEX item_blob ON item(blob);
