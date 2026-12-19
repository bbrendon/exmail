-- DiscoveryHolds, AdminAuditLogs and Audits (`DefaultFolderType.RecoverableItemsDiscoveryHolds`, `AdminAuditLogs`, `Audits`) belong to the
-- dumpster tree like Calendar Logging: their items are not mailbox items (no quota, no counts).
DROP VIEW dumpster_folder;
CREATE VIEW dumpster_folder AS
    SELECT id FROM folder WHERE special IN ('recoverableitems', 'rdeletions', 'rpurges', 'rversions', 'rdiscoveryholds', 'rcalendarlogging',
                                            'radminauditlogs', 'raudits');
