-- A mail-enabled public folder can have several addresses (Set-MailPublicFolder -EmailAddresses); one is the primary.
-- Folders enabled before have one address, which the ordering (is_primary, address) keeps as the primary.
ALTER TABLE public_folder_address ADD COLUMN is_primary INTEGER NOT NULL DEFAULT 0;

-- A public folder store that was created on first use (no New-Mailbox -PublicFolder) has no permissions on the root of
-- the hierarchy. New folders take their parent's permissions, so give the root Exchange's: Default Author (1051),
-- Anonymous none. Entries that exist stay; folders below the root are not touched.
INSERT OR IGNORE INTO folder_perm (folder_id, trustee_kind, trustee_id, rights)
SELECT f.id, t.kind, 0, t.rights
FROM folder f
JOIN account a ON a.id = f.account_id AND a.kind = 'public'
JOIN (SELECT 'default' AS kind, 1051 AS rights UNION ALL SELECT 'anonymous', 0) t
WHERE f.role = 'msgfolderroot';
