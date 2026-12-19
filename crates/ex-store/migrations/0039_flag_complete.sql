-- Flags::FLAG_COMPLETE (1 << 14): the follow-up flag is complete (PidTagFlagStatus 1).
--
-- Exchange keeps FlagStatus Complete in the message's MAPI properties; exmail's index carries it as a flag bit so that
-- every list can read it. Messages migrated or saved by a MAPI client before the bit existed hold PidTagFlagStatus (0x1090,
-- PtypInteger32 = tag 0x10900003) = 1 in their property overlay: derive the bit from it.
UPDATE item SET flags = (flags | 16384) & ~4
WHERE id IN (SELECT item_id FROM item_prop WHERE tag = 277872643 AND value = X'01000000');
