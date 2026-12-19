-- Directory model rechecked against Exchange's recipient classes (analysis/70-fidelity-audit.md, area 3).
--
-- * Send As on a group address (Add-ADPermission -ExtendedRights Send-As on a distribution group): `group_perm`.
-- * Deny entries on mailbox permissions (Add-MailboxPermission -Deny): `mailbox_perm.deny`.
-- * Group properties: type (security), MemberJoinRestriction / MemberDepartRestriction, ReportToOriginator /
--   ReportToManager / SendOofMessageToOriginator, the precanned filter of a dynamic group, ManagedBy and
--   RejectMessagesFrom (through the `list` column of `dir_group_sender`), attributes (CustomAttributeN ...).
-- * Mail contacts and mail users share `dir_contact`; both carry attributes.
-- Triggers that cover the new tables bump `dir_meta.gen` like the ones of 0006.

DROP TRIGGER dir_account_deleted;
DROP TRIGGER dir_group_deleted;
DROP TRIGGER dir_gen_dir_group_sender_i;
DROP TRIGGER dir_gen_dir_group_sender_u;
DROP TRIGGER dir_gen_dir_group_sender_d;

-- dir_group_sender: which senders a group accepts (`accept`, empty = anyone), refuses (`reject`), and who manages
-- it (`owner`, Exchange's ManagedBy). Trustees: accounts, or groups whose members count.
CREATE TABLE dir_group_sender_new (
    group_id     INTEGER NOT NULL REFERENCES dir_group(id) ON DELETE CASCADE,
    list         TEXT    NOT NULL DEFAULT 'accept',     -- accept | reject | owner
    trustee_kind TEXT    NOT NULL,
    trustee_id   INTEGER NOT NULL,
    PRIMARY KEY (group_id, list, trustee_kind, trustee_id)
) WITHOUT ROWID;
INSERT INTO dir_group_sender_new (group_id, list, trustee_kind, trustee_id)
    SELECT group_id, 'accept', trustee_kind, trustee_id FROM dir_group_sender;
DROP TABLE dir_group_sender;
ALTER TABLE dir_group_sender_new RENAME TO dir_group_sender;

ALTER TABLE dir_group ADD COLUMN security             INTEGER NOT NULL DEFAULT 0;        -- mail-enabled security group
ALTER TABLE dir_group ADD COLUMN member_join          TEXT    NOT NULL DEFAULT 'Closed'; -- Closed | Open | ApprovalRequired
ALTER TABLE dir_group ADD COLUMN member_depart        TEXT    NOT NULL DEFAULT 'Open';   -- Closed | Open
ALTER TABLE dir_group ADD COLUMN report_to_originator INTEGER NOT NULL DEFAULT 1;
ALTER TABLE dir_group ADD COLUMN report_to_manager    INTEGER NOT NULL DEFAULT 0;
ALTER TABLE dir_group ADD COLUMN send_oof_to_originator INTEGER NOT NULL DEFAULT 0;
ALTER TABLE dir_group ADD COLUMN precanned            TEXT;                              -- JSON: IncludedRecipients, Conditional*

CREATE TABLE dir_group_attr (
    group_id INTEGER NOT NULL REFERENCES dir_group(id) ON DELETE CASCADE,
    name     TEXT    NOT NULL,
    value    TEXT    NOT NULL,
    source   TEXT    NOT NULL DEFAULT 'local',
    PRIMARY KEY (group_id, name)
) WITHOUT ROWID;

ALTER TABLE dir_contact ADD COLUMN mail_user INTEGER NOT NULL DEFAULT 0;                  -- MailUser instead of MailContact
CREATE TABLE dir_contact_attr (
    contact_id INTEGER NOT NULL REFERENCES dir_contact(id) ON DELETE CASCADE,
    name       TEXT    NOT NULL,
    value      TEXT    NOT NULL,
    source     TEXT    NOT NULL DEFAULT 'local',
    PRIMARY KEY (contact_id, name)
) WITHOUT ROWID;

ALTER TABLE mailbox_perm ADD COLUMN deny INTEGER NOT NULL DEFAULT 0;                      -- denied rights (same bits as `rights`)

-- Rights on a group address; bit 2 (SendAs), bit 4 (SendOnBehalf) as in `mailbox_perm`.
CREATE TABLE group_perm (
    group_id     INTEGER NOT NULL REFERENCES dir_group(id) ON DELETE CASCADE,
    trustee_kind TEXT    NOT NULL,                      -- account | group
    trustee_id   INTEGER NOT NULL,
    rights       INTEGER NOT NULL,
    PRIMARY KEY (group_id, trustee_kind, trustee_id)
) WITHOUT ROWID;

CREATE TRIGGER dir_account_deleted AFTER DELETE ON account
BEGIN
    DELETE FROM dir_group_member WHERE member_kind = 'account' AND member_id = OLD.id;
    DELETE FROM dir_group_sender WHERE trustee_kind = 'account' AND trustee_id = OLD.id;
    DELETE FROM mailbox_perm     WHERE trustee_kind = 'account' AND trustee_id = OLD.id;
    DELETE FROM group_perm       WHERE trustee_kind = 'account' AND trustee_id = OLD.id;
    DELETE FROM folder_perm      WHERE trustee_kind = 'account' AND trustee_id = OLD.id;
    DELETE FROM booking_acl      WHERE trustee_kind = 'account' AND trustee_id = OLD.id;
END;
CREATE TRIGGER dir_group_deleted AFTER DELETE ON dir_group
BEGIN
    DELETE FROM dir_group_member WHERE member_kind = 'group' AND member_id = OLD.id;
    DELETE FROM dir_group_sender WHERE trustee_kind = 'group' AND trustee_id = OLD.id;
    DELETE FROM mailbox_perm     WHERE trustee_kind = 'group' AND trustee_id = OLD.id;
    DELETE FROM group_perm       WHERE trustee_kind = 'group' AND trustee_id = OLD.id;
    DELETE FROM folder_perm      WHERE trustee_kind = 'group' AND trustee_id = OLD.id;
    DELETE FROM booking_acl      WHERE trustee_kind = 'group' AND trustee_id = OLD.id;
END;

CREATE TRIGGER dir_gen_dir_group_sender_i AFTER INSERT ON dir_group_sender
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
CREATE TRIGGER dir_gen_dir_group_sender_u AFTER UPDATE ON dir_group_sender
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
CREATE TRIGGER dir_gen_dir_group_sender_d AFTER DELETE ON dir_group_sender
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
CREATE TRIGGER dir_gen_dir_group_attr_i AFTER INSERT ON dir_group_attr
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
CREATE TRIGGER dir_gen_dir_group_attr_u AFTER UPDATE ON dir_group_attr
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
CREATE TRIGGER dir_gen_dir_group_attr_d AFTER DELETE ON dir_group_attr
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
CREATE TRIGGER dir_gen_dir_contact_attr_i AFTER INSERT ON dir_contact_attr
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
CREATE TRIGGER dir_gen_dir_contact_attr_u AFTER UPDATE ON dir_contact_attr
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
CREATE TRIGGER dir_gen_dir_contact_attr_d AFTER DELETE ON dir_contact_attr
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
CREATE TRIGGER dir_gen_group_perm_i AFTER INSERT ON group_perm
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
CREATE TRIGGER dir_gen_group_perm_u AFTER UPDATE ON group_perm
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
CREATE TRIGGER dir_gen_group_perm_d AFTER DELETE ON group_perm
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
