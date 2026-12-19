-- Flags::PINNED (1 << 15): the message is pinned (PidTagRenewTime = Util.PinnedItemValue, 1 September 4500 UTC).
--
-- Exchange keeps the pin in the message's PidTagRenewTime (tag 0x0F010040 = 251723840); exmail also keeps it as an index bit so
-- that a list puts the pinned messages first. Messages a MAPI client pinned before the bit existed carry the property in
-- their overlay: derive the bit from it.
UPDATE item SET flags = flags | 32768
WHERE id IN (SELECT item_id FROM item_prop WHERE tag = 251723840 AND value = X'00C0776D79E5B20C');

-- The pinned messages of a folder, read first by the list (Store::pinned_item_ids).
CREATE INDEX IF NOT EXISTS item_pinned ON item (folder_id) WHERE (flags & 32768) <> 0;
