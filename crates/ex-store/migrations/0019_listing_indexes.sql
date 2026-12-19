-- Indexes for the listing calls that read one page of a folder (`Store::items_page`) and its counts, so a protocol
-- handler no longer loads every row of a folder to answer for 50 of them. Partial: hidden (associated) items are never
-- listed, and the statements spell the same condition `(flags & 64) = 0`, which the planner needs to see.
CREATE INDEX item_folder_received ON item(account_id, folder_id, received_at, id) WHERE (flags & 64) = 0;
-- COUNT, unread count and total size of a folder from the index alone.
CREATE INDEX item_folder_counts ON item(account_id, folder_id, flags, size) WHERE (flags & 64) = 0;
