-- Per-device app passwords (not an Exchange feature): a mailbox that signs in through an external identity
-- provider uses them for clients that cannot do OAuth (iOS Mail, IMAP/POP/SMTP clients). The secret is
-- server-generated and shown once; only an Argon2 hash is kept, plus the NT hash(es) of the same secret so
-- NTLM clients (Outlook) can use it. Nothing here exists for a mailbox without app passwords.
CREATE TABLE app_password (
    id          INTEGER PRIMARY KEY,
    account_id  INTEGER NOT NULL REFERENCES account(id) ON DELETE CASCADE,
    label       TEXT NOT NULL,
    hash        TEXT NOT NULL,
    nt_hashes   BLOB NOT NULL,
    protocols   TEXT NOT NULL,
    created     INTEGER NOT NULL,
    last_used   INTEGER,
    last_ip     TEXT,
    revoked     INTEGER
);
CREATE INDEX app_password_account ON app_password(account_id);
