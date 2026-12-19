-- Mail contacts and mail users can follow an AD object (AD directory sync), like groups (`dir_group.source`, `ad_dn`).
ALTER TABLE dir_contact ADD COLUMN source  TEXT NOT NULL DEFAULT 'local';   -- local | ad
ALTER TABLE dir_contact ADD COLUMN ad_guid TEXT;
ALTER TABLE dir_contact ADD COLUMN ad_dn   TEXT;
