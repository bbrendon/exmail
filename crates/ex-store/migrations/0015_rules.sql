-- Inbox rules (MS-OXORULE). Exchange's store keeps them in a per-folder rule table that RopModifyRules writes and
-- RopGetRulesTable reads (Microsoft.Mapi.Folder.GetRules / GetRulesForTransport); the condition and the actions are
-- kept as the client sent them (RestrictionData and RuleActions wire forms), so a table read returns them unchanged.
CREATE TABLE rule (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id    INTEGER NOT NULL REFERENCES account(id) ON DELETE CASCADE,
    folder_id     INTEGER NOT NULL REFERENCES folder(id) ON DELETE CASCADE,
    sequence      INTEGER NOT NULL DEFAULT 0,
    state         INTEGER NOT NULL DEFAULT 0,
    user_flags    INTEGER NOT NULL DEFAULT 0,
    level         INTEGER NOT NULL DEFAULT 0,
    provider      TEXT NOT NULL DEFAULT '',
    name          TEXT NOT NULL DEFAULT '',
    provider_data BLOB NOT NULL DEFAULT x'',
    condition     BLOB,
    actions       BLOB
);
CREATE INDEX rule_folder ON rule(account_id, folder_id, sequence, id);
