-- The NT hash (MD4 of the UTF-16LE password) of a local mailbox, so NTLM (HTTP NTLM / Negotiate) can be verified
-- locally. A secret like `password_hash`. NULL until the password is next set or the user logs in once with a
-- password (Basic, IMAP, SMTP, POP): ex-auth then backfills it.
ALTER TABLE account ADD COLUMN nt_hash BLOB;
