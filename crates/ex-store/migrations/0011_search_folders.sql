-- Search folders (MS-OXCFOLD 2.2.1.? / RopSetSearchCriteria). A search folder is a `folder` row whose `special` key is
-- 'search' (so IMAP, EAS and EWS' ordinary folder lists skip it and only MAPI shows it) plus a row here with its
-- criteria. Exchange keeps the same three things in the folder table: QueryCriteria (the restriction as the client sent
-- it), ScopeFolders and SearchState/SetSearchCriteriaFlags. The contents are not stored: they are evaluated over the
-- scope when a table or a count asks for them, so they follow every change of the scope.
CREATE TABLE search_folder (
    folder_id   INTEGER PRIMARY KEY REFERENCES folder(id) ON DELETE CASCADE,
    account_id  INTEGER NOT NULL REFERENCES account(id) ON DELETE CASCADE,
    -- The restriction exactly as RopSetSearchCriteria carried it (MS-OXCDATA RestrictionData); NULL: the default
    -- "always true" restriction a new search folder starts with.
    restriction BLOB,
    -- The scope folder ids, ascending, comma separated; empty until the first RopSetSearchCriteria.
    scope       TEXT NOT NULL DEFAULT '',
    -- SearchState bits (running, recursive, static, ...) a RopGetSearchCriteria reports, and the flags of the last set.
    state       INTEGER NOT NULL DEFAULT 0,
    set_flags   INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX search_folder_account ON search_folder(account_id);
