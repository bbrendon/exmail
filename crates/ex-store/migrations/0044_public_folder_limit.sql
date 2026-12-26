-- The limits of a public folder that exmail enforces. Only Set-PublicFolder and inheritance from a parent write rows
-- (Exchange refuses a client's write of these properties: PublicFolderSession.IsValidOperation). Values clients stored
-- in folder_prop before have no row here and therefore no effect.
CREATE TABLE public_folder_limit (
    folder_id INTEGER NOT NULL REFERENCES folder(id) ON DELETE CASCADE,
    tag INTEGER NOT NULL,
    value INTEGER NOT NULL,
    PRIMARY KEY (folder_id, tag)
);
