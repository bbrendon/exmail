-- DiscoveryHolds, AdminAuditLogs and Audits were provisioned with every mailbox (0034). Exchange creates them only when a feature
-- first writes to them (`DefaultFoldersCatalog`: `CanCreate | AlwaysDeferInitialization`; `COWSession.CheckAndCreateDiscoveryHoldsFolder`,
-- `CheckAndCreateAuditsFolder`), so a fresh mailbox has none. The empty ones go; the `dumpster_folder` view keeps their keys.
DELETE FROM folder WHERE special IN ('rdiscoveryholds', 'radminauditlogs', 'raudits')
    AND NOT EXISTS (SELECT 1 FROM item WHERE item.folder_id = folder.id)
    AND NOT EXISTS (SELECT 1 FROM folder c WHERE c.parent_id = folder.id);
