-- Delivery time of a removed item. ActiveSync syncs a folder in delivery-time order (Exchange:
-- MailboxSyncProvider.GetConfigFlags adds ManifestConfigFlags.OrderByDeliveryTime), so a removal has to keep the time
-- the item was delivered to sort with the additions and changes of the same batch.
ALTER TABLE tombstone ADD COLUMN received_at TEXT NOT NULL DEFAULT '1970-01-01T00:00:00Z';
CREATE INDEX IF NOT EXISTS tombstone_folder_received ON tombstone(folder_id, received_at);
