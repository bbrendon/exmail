-- The mail recipient of a mail-enabled public folder has a display name of its own (Exchange: ADPublicFolder.DisplayName,
-- set by Enable-MailPublicFolder and Set-MailPublicFolder). No row: the folder's name.
CREATE TABLE public_folder_mail (
    folder_id    INTEGER PRIMARY KEY REFERENCES folder(id) ON DELETE CASCADE,
    display_name TEXT NOT NULL
);
