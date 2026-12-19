-- Directory: recipient kinds, attributes, groups, permissions, booking policy, public folders (analysis/60-collaboration-plan.md).
--
-- Existing accounts stay `user` accounts. Every table here is read by `ex-directory`, which caches the whole
-- directory and re-reads it when `dir_meta.gen` moves; triggers at the end of this file bump the counter on every
-- change, so writers in other processes (the admin CLI) invalidate the server's cache too.

ALTER TABLE account ADD COLUMN kind    TEXT    NOT NULL DEFAULT 'user';   -- user | shared | room | equipment | public
ALTER TABLE account ADD COLUMN hidden  INTEGER NOT NULL DEFAULT 0;        -- hidden from address lists
ALTER TABLE account ADD COLUMN source  TEXT    NOT NULL DEFAULT 'local';  -- who owns the object: local | ad
ALTER TABLE account ADD COLUMN ad_guid TEXT;
ALTER TABLE account ADD COLUMN ad_dn   TEXT;
CREATE INDEX account_kind ON account(kind);

-- Directory attributes (department, office, company, title, phone, manager, room capacity, ...).
-- `source` says who owns the value: an AD sync may only replace values whose source is 'ad'.
CREATE TABLE account_attr (
    account_id INTEGER NOT NULL REFERENCES account(id) ON DELETE CASCADE,
    name       TEXT    NOT NULL,
    value      TEXT    NOT NULL,
    source     TEXT    NOT NULL DEFAULT 'local',
    PRIMARY KEY (account_id, name)
) WITHOUT ROWID;

-- Distribution groups. `address` is optional: a group without one (an AD security group) only grants permissions.
CREATE TABLE dir_group (
    id            INTEGER PRIMARY KEY,
    name          TEXT NOT NULL UNIQUE COLLATE NOCASE,
    address       TEXT UNIQUE COLLATE NOCASE,
    display_name  TEXT NOT NULL,
    filter        TEXT,                                -- dynamic group: filter expression over account attributes
    include_kinds TEXT NOT NULL DEFAULT 'user',        -- dynamic group: account kinds considered, comma separated
    room_list     INTEGER NOT NULL DEFAULT 0,
    hidden        INTEGER NOT NULL DEFAULT 0,
    internal_only INTEGER NOT NULL DEFAULT 0,          -- refuse mail from outside the organisation
    source        TEXT NOT NULL DEFAULT 'local',
    ad_dn         TEXT,
    created_at    TEXT NOT NULL
);
CREATE TABLE dir_group_alias (
    address  TEXT PRIMARY KEY COLLATE NOCASE,
    group_id INTEGER NOT NULL REFERENCES dir_group(id) ON DELETE CASCADE
);
CREATE TABLE dir_contact (
    id           INTEGER PRIMARY KEY,
    address      TEXT NOT NULL UNIQUE COLLATE NOCASE,   -- external SMTP address
    display_name TEXT NOT NULL,
    hidden       INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE dir_group_member (
    group_id    INTEGER NOT NULL REFERENCES dir_group(id) ON DELETE CASCADE,
    member_kind TEXT    NOT NULL,                       -- account | group | contact
    member_id   INTEGER NOT NULL,
    source      TEXT    NOT NULL DEFAULT 'local',
    PRIMARY KEY (group_id, member_kind, member_id)
) WITHOUT ROWID;
CREATE INDEX dir_group_member_of ON dir_group_member(member_kind, member_id);
-- Who may send to the group; no rows = anyone (subject to internal_only).
CREATE TABLE dir_group_sender (
    group_id     INTEGER NOT NULL REFERENCES dir_group(id) ON DELETE CASCADE,
    trustee_kind TEXT    NOT NULL,                      -- account | group
    trustee_id   INTEGER NOT NULL,
    PRIMARY KEY (group_id, trustee_kind, trustee_id)
) WITHOUT ROWID;

-- Mailbox-level permissions: bit 1 FullAccess, 2 SendAs, 4 SendOnBehalf. Trustees are users or groups.
CREATE TABLE mailbox_perm (
    account_id   INTEGER NOT NULL REFERENCES account(id) ON DELETE CASCADE,
    trustee_kind TEXT    NOT NULL,                      -- account | group
    trustee_id   INTEGER NOT NULL,
    rights       INTEGER NOT NULL,
    automap      INTEGER NOT NULL DEFAULT 1,
    PRIMARY KEY (account_id, trustee_kind, trustee_id)
) WITHOUT ROWID;

-- Folder ACL entries; `rights` are MS-OXCPERM folder rights bits.
CREATE TABLE folder_perm (
    folder_id    INTEGER NOT NULL REFERENCES folder(id) ON DELETE CASCADE,
    trustee_kind TEXT    NOT NULL,                      -- account | group | default | anonymous
    trustee_id   INTEGER NOT NULL DEFAULT 0,
    rights       INTEGER NOT NULL,
    PRIMARY KEY (folder_id, trustee_kind, trustee_id)
) WITHOUT ROWID;

-- Resource booking policy (JSON, see ex_store::BookingPolicy) and its trustee lists.
CREATE TABLE booking_policy (
    account_id INTEGER PRIMARY KEY REFERENCES account(id) ON DELETE CASCADE,
    policy     TEXT NOT NULL
);
CREATE TABLE booking_acl (
    account_id   INTEGER NOT NULL REFERENCES account(id) ON DELETE CASCADE,
    list         TEXT    NOT NULL,                      -- book | request | outofpolicy | delegate
    trustee_kind TEXT    NOT NULL,
    trustee_id   INTEGER NOT NULL,
    PRIMARY KEY (account_id, list, trustee_kind, trustee_id)
) WITHOUT ROWID;

-- Mail-enabled public folders: addresses that deliver into a folder of the public pseudo-account.
CREATE TABLE public_folder_address (
    address   TEXT PRIMARY KEY COLLATE NOCASE,
    folder_id INTEGER NOT NULL REFERENCES folder(id) ON DELETE CASCADE
);
CREATE INDEX public_folder_address_folder ON public_folder_address(folder_id);

-- Directory bookkeeping: `gen` (change counter), AD sync state.
CREATE TABLE dir_meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
INSERT INTO dir_meta (key, value) VALUES ('gen', '1');

-- References by (kind, id) have no foreign key: clean them up when the referenced object goes away.
CREATE TRIGGER dir_account_deleted AFTER DELETE ON account
BEGIN
    DELETE FROM dir_group_member WHERE member_kind = 'account' AND member_id = OLD.id;
    DELETE FROM dir_group_sender WHERE trustee_kind = 'account' AND trustee_id = OLD.id;
    DELETE FROM mailbox_perm     WHERE trustee_kind = 'account' AND trustee_id = OLD.id;
    DELETE FROM folder_perm      WHERE trustee_kind = 'account' AND trustee_id = OLD.id;
    DELETE FROM booking_acl      WHERE trustee_kind = 'account' AND trustee_id = OLD.id;
END;
CREATE TRIGGER dir_group_deleted AFTER DELETE ON dir_group
BEGIN
    DELETE FROM dir_group_member WHERE member_kind = 'group' AND member_id = OLD.id;
    DELETE FROM dir_group_sender WHERE trustee_kind = 'group' AND trustee_id = OLD.id;
    DELETE FROM mailbox_perm     WHERE trustee_kind = 'group' AND trustee_id = OLD.id;
    DELETE FROM folder_perm      WHERE trustee_kind = 'group' AND trustee_id = OLD.id;
    DELETE FROM booking_acl      WHERE trustee_kind = 'group' AND trustee_id = OLD.id;
END;
CREATE TRIGGER dir_contact_deleted AFTER DELETE ON dir_contact
BEGIN
    DELETE FROM dir_group_member WHERE member_kind = 'contact' AND member_id = OLD.id;
END;
-- Folders are tombstoned (deleted = 1), not removed.
CREATE TRIGGER dir_folder_deleted AFTER UPDATE OF deleted ON folder WHEN NEW.deleted = 1
BEGIN
    DELETE FROM folder_perm WHERE folder_id = NEW.id;
    DELETE FROM public_folder_address WHERE folder_id = NEW.id;
END;

-- Change counter: bumped by every change to a directory table (account columns that matter included;
-- the per-message `account.modseq` updates are deliberately not watched).
CREATE TRIGGER dir_gen_account_i AFTER INSERT ON account
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
CREATE TRIGGER dir_gen_account_d AFTER DELETE ON account
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
CREATE TRIGGER dir_gen_account_u AFTER UPDATE OF primary_address, display_name, kind, hidden, source, ad_guid, ad_dn ON account
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
CREATE TRIGGER dir_gen_account_address_i AFTER INSERT ON account_address
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
CREATE TRIGGER dir_gen_account_address_u AFTER UPDATE ON account_address
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
CREATE TRIGGER dir_gen_account_address_d AFTER DELETE ON account_address
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
CREATE TRIGGER dir_gen_account_attr_i AFTER INSERT ON account_attr
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
CREATE TRIGGER dir_gen_account_attr_u AFTER UPDATE ON account_attr
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
CREATE TRIGGER dir_gen_account_attr_d AFTER DELETE ON account_attr
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
CREATE TRIGGER dir_gen_dir_group_i AFTER INSERT ON dir_group
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
CREATE TRIGGER dir_gen_dir_group_u AFTER UPDATE ON dir_group
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
CREATE TRIGGER dir_gen_dir_group_d AFTER DELETE ON dir_group
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
CREATE TRIGGER dir_gen_dir_group_alias_i AFTER INSERT ON dir_group_alias
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
CREATE TRIGGER dir_gen_dir_group_alias_u AFTER UPDATE ON dir_group_alias
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
CREATE TRIGGER dir_gen_dir_group_alias_d AFTER DELETE ON dir_group_alias
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
CREATE TRIGGER dir_gen_dir_contact_i AFTER INSERT ON dir_contact
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
CREATE TRIGGER dir_gen_dir_contact_u AFTER UPDATE ON dir_contact
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
CREATE TRIGGER dir_gen_dir_contact_d AFTER DELETE ON dir_contact
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
CREATE TRIGGER dir_gen_dir_group_member_i AFTER INSERT ON dir_group_member
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
CREATE TRIGGER dir_gen_dir_group_member_u AFTER UPDATE ON dir_group_member
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
CREATE TRIGGER dir_gen_dir_group_member_d AFTER DELETE ON dir_group_member
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
CREATE TRIGGER dir_gen_dir_group_sender_i AFTER INSERT ON dir_group_sender
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
CREATE TRIGGER dir_gen_dir_group_sender_u AFTER UPDATE ON dir_group_sender
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
CREATE TRIGGER dir_gen_dir_group_sender_d AFTER DELETE ON dir_group_sender
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
CREATE TRIGGER dir_gen_mailbox_perm_i AFTER INSERT ON mailbox_perm
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
CREATE TRIGGER dir_gen_mailbox_perm_u AFTER UPDATE ON mailbox_perm
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
CREATE TRIGGER dir_gen_mailbox_perm_d AFTER DELETE ON mailbox_perm
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
CREATE TRIGGER dir_gen_folder_perm_i AFTER INSERT ON folder_perm
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
CREATE TRIGGER dir_gen_folder_perm_u AFTER UPDATE ON folder_perm
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
CREATE TRIGGER dir_gen_folder_perm_d AFTER DELETE ON folder_perm
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
CREATE TRIGGER dir_gen_booking_policy_i AFTER INSERT ON booking_policy
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
CREATE TRIGGER dir_gen_booking_policy_u AFTER UPDATE ON booking_policy
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
CREATE TRIGGER dir_gen_booking_policy_d AFTER DELETE ON booking_policy
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
CREATE TRIGGER dir_gen_booking_acl_i AFTER INSERT ON booking_acl
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
CREATE TRIGGER dir_gen_booking_acl_u AFTER UPDATE ON booking_acl
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
CREATE TRIGGER dir_gen_booking_acl_d AFTER DELETE ON booking_acl
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
CREATE TRIGGER dir_gen_public_folder_address_i AFTER INSERT ON public_folder_address
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
CREATE TRIGGER dir_gen_public_folder_address_u AFTER UPDATE ON public_folder_address
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
CREATE TRIGGER dir_gen_public_folder_address_d AFTER DELETE ON public_folder_address
BEGIN UPDATE dir_meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'gen'; END;
