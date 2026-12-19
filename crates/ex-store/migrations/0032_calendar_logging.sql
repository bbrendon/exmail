-- Calendar Logging (Recoverable Items\Calendar Logging, `DefaultFolderType.CalendarLogging`) belongs to the dumpster tree: its items
-- are not mailbox items (no quota, no counts), like Deletions, Purges and Versions.
DROP VIEW dumpster_folder;
CREATE VIEW dumpster_folder AS
    SELECT id FROM folder WHERE special IN ('recoverableitems', 'rdeletions', 'rpurges', 'rversions', 'rdiscoveryholds', 'rcalendarlogging');
