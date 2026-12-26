-- LastLogonTime / LastLogoffTime of a mailbox (Get-MailboxStatistics). Exchange keeps them as PidTagLastLogonTime /
-- PidTagLastLogoffTime on the mailbox row (MapiLogon.UpdateLastLogonTime / UpdateLastLogoffTime). Unix milliseconds.
CREATE TABLE mailbox_activity (
    account_id  INTEGER PRIMARY KEY REFERENCES account(id) ON DELETE CASCADE,
    last_logon  INTEGER,
    last_logoff INTEGER
);
