# Migrating from Exchange 2013/2016/2019 to exmail

`exmail-migrate` copies mailboxes from an existing Exchange server into an exmail data directory over EWS (HTTPS).
It only reads from the source (see "Read-only guarantee") and writes to the target through the same store API the
server itself uses. It can be run as often as you like: later passes copy only what changed (incremental sync),
and an interrupted pass resumes where it stopped. A migration of about ten users is therefore: copy everything
while users keep working on the old server, repeat, and do a short final pass at cutover.

## What is copied

Mail (exact MIME, read/flag/answered/forwarded state, categories, received date, drafts), the folder tree,
calendars (single, recurring, exceptions, deleted occurrences, attendees, reminders, attachments), contacts,
tasks, notes, out-of-office settings, the category list and the Inbox rules (see Limitations for the rules that
cannot be imported). Distribution lists are exported as a JSON file (exmail has no contact groups yet). Details and
gaps: `analysis/50-migration.md`.

A mailbox's In-Place Archive is copied too (see "In-Place Archive" below). Public folders are copied into shared
mailboxes with a separate command (see "Public folders to shared mailboxes" below).

## Prerequisites

1. **A service account on the source** that may open every mailbox. On Exchange run in the Management Shell:

   ```powershell
   New-ManagementRoleAssignment -Name "ApplicationImpersonation-svc-migrate" -Role ApplicationImpersonation -User svc-migrate
   ```

   (Scope it with `-CustomRecipientWriteScope` if it must not reach every mailbox.) The role assignment can take
   a few minutes to become active; restarting the Exchange back-end app pool speeds it up. The account needs no
   mailbox of its own. Without impersonation you can instead pass each user's own credentials (`--per-user`).
2. **EWS reachable from the machine that runs the tool**: `https://<exchange>/EWS/Exchange.asmx` (the on-premises
   server's internal or external name; check it opens in a browser and asks for a login). Outbound TCP 443 is
   enough; nothing needs to reach the migration machine. NTLM (the Exchange default) and Basic are supported;
   Kerberos-only servers are not. Check that the server's certificate is trusted by the migration machine; for an
   internal CA pass `--ca-file ca.pem`. `--insecure` turns verification off and is for labs only.
   **Old servers:** Exchange 2016 on Windows Server 2012 R2 often accepts only TLS 1.2 with CBC cipher suites
   (for example `ECDHE-RSA-AES256-SHA384`) and resets the connection for everything else. The default TLS
   library (rustls) has no such suites, so by default (`--tls-backend auto`) the tool tries rustls first and, if
   the handshake fails that way, repeats it with OpenSSL (built into the binary; the target host needs no
   OpenSSL package) and logs which library, protocol and cipher it ended up with. `--tls-backend openssl` or
   `--tls-backend rustls` force one. The OpenSSL path accepts TLS 1.2 and later only; `--allow-tls10` also allows TLS
   1.0/1.1 for servers that cannot do 1.2. Certificate checks are the same on both (`--ca-file`, `--insecure`).
3. **A target exmail** installed and configured (`exmail.toml` with `hostname` and `domains` including the
   addresses the migrated users will have). The tool opens the data directory directly, so run it on the
   exmail machine with the same `-c /opt/exmail/exmail.toml`, as the user that owns the data directory. The server may
   keep running during passes (SQLite, WAL), but new accounts appear after the next start for caches that load them
   at startup; restart exmail after the first pass to be safe.
4. **Disk space** for the data (see the dry run) plus the small per-mailbox state directory (`--state-dir`, default
   `./migrate-state`). Keep the state directory between passes: it holds the sync states and the id map.
5. The Exchange throttling policy may limit EWS use; the tool paces requests (`--throttle-ms`) and obeys the
   server's back-off requests (ErrorServerBusy). For big mailboxes consider raising the service account's
   throttling policy (`New-ThrottlingPolicy` / `Set-ThrottlingPolicyAssociation`) for the migration window.

Put the service account password in a file readable only by you (`chmod 600`), first line only, and pass it with
`--admin-password-file` (or the environment variable `EXMAIL_MIGRATE_PASSWORD`). Do not put passwords on the
command line.

Environment variables (`EXMAIL_MIGRATE_PASSWORD`, `EXMAIL_MIGRATE_USER`, `EXMAIL_MIGRATE_EWS_URL`) are dropped by
`sudo`. Either run the tool as `sudo runuser -u exmail -- env EXMAIL_MIGRATE_PASSWORD=... /usr/local/bin/exmail-migrate migrate ...`
(note the subcommand `migrate`; the others are `verify` and `list-mailboxes`) or pass the options on the command line,
with the password in `--admin-password-file`. Do not keep the password in a script that others can read; use a
file with mode 600 owned by the user that runs the tool.

## The user list

Either `--mailbox old@example.com=new@example.com` (repeatable) or a CSV file with `--users users.csv`:

```
source,target,display_name,aliases
alice@old.example.com,alice@example.com,Alice Example,a.example@old.example.com; alice.e@example.com
bob@old.example.com,bob@example.com,,
```

`source` is the primary SMTP address on Exchange, `target` the address on exmail (empty = same). `display_name` is
taken from the address book when empty. `aliases` (separated by `;`) are extra addresses: the tool also adds the
old address as an alias so mail to it still arrives, and the proxy addresses the address book returns. Exchange
does not list all proxy addresses over EWS, so list important aliases here. Lines starting with `#` are ignored.
`exmail-migrate list-mailboxes --query smith` searches the address book and prints a CSV to start from (at most 100
matches per query). With `--per-user` the CSV also has `source_user` and `source_password` columns.

Accounts are created without a password unless `--password-file` (lines `address<TAB>password`) is given; set
passwords later with `exmail user passwd`. If the exmail uses LDAP/AD authentication (`docs/active-directory.md`),
create nothing special here and set `exmail user auth <address> ldap` afterwards.

## Step by step

All commands share these options; put them in a shell variable or a wrapper script:

```bash
COMMON="-c /opt/exmail/exmail.toml --ews-url https://mail.old.example.com/EWS/Exchange.asmx \
        --admin-user 'CONTOSO\svc-migrate' --admin-password-file /root/migrate.pw \
        --state-dir /opt/exmail/migrate-state --users users.csv"
```

1. **Dry run.** Lists the folders (and why some are skipped), counts the items and bytes that would be copied,
   whether accounts would be created, and the settings found. Writes nothing (no account, no state file).

   ```bash
   exmail-migrate migrate $COMMON --dry-run
   ```
2. **First pass.** The long one (hours for large mailboxes). Users keep using Exchange meanwhile.

   ```bash
   exmail-migrate migrate $COMMON
   ```

   Output per folder: `+new ~updated -deleted skipped errors`. Folders with nothing new in a later pass get no
   line of their own (one line says how many there were), and each folder is listed once per pass. The exit status
   is 0 only if every mailbox finished without errors. The summary says how many items were copied in this pass
   and how many failed. Failed items are remembered (not recorded as copied) and retried first by the next pass:
   run the same command again. An error line names the item (subject, start date for calendar items or
   received time for mail, and the folder) so you can find it in the old mailbox; if the old server cannot even
   return the subject, the line says so. Re-run after fixing the cause (typical: the throttling policy, a network
   break, a full disk).

   **Characters XML does not allow.** Exchange sometimes returns a property value with a character that XML 1.0
   forbids (a reference such as `&#x0;`, or a raw control character other than tab, line feed and carriage return).
   The tool drops those characters and copies the item; the pass report has a warning naming the item and how many
   characters were removed. Nothing else in the data is changed.

   **Throttling.** When the old server answers `ErrorServerBusy` (or HTTP 503/429) the tool waits as long as the
   server asks (`BackOffMilliseconds` / `Retry-After`, at most 15 minutes, at least a second), prints
   `the old server asked us to wait 5 min (busy); resuming at 14:07` and shows a countdown in the status line.
   After 8 consecutive waits it gives up on the request and the item or folder is reported (and retried by the
   next pass).
   While it runs, progress goes to stderr (the per-folder result lines and the final summary are unchanged):

   - Before the first folder, one line per phase that can take long (signing in, address book, target account,
     reading the folder hierarchy, number of folders to copy).
   - **On a terminal** one status line is updated in place about once a second:
     `Inbox/prospects/Web Related: 1234/5678 items, 120.5 MiB | 12.3 items/s, 1.10 MiB/s | all: 4321 items, 900.1 MiB, folder 7/42 | 12m03s`.
     That is the folder in progress (long paths keep their tail), items done of the folder's item count at the
     source (`N items so far` when the count is not known), MiB copied, the rates over the last second, the totals of
     the run, the folder number and the elapsed time. The line is cut to the terminal width and cleared before a
     result line is printed.
   - **Not on a terminal** (output to a file, cron) the same text is printed as a plain line starting with
     `progress:`, at most every 30 seconds, so logs stay readable.
   - If no byte has arrived from the server for 10 seconds the rates are replaced by
     `waiting for the server (23s)`. `--timeout-secs` (default 300) bounds every request, including the TLS
     handshake and the download of a response; a server that stops sending ends the attempt with "request timed
     out", it is retried twice, and then the item or folder is reported as failed (the next pass retries it).
   - `--progress auto|plain|none` chooses the display (`auto` is the default; `plain` forces plain lines, `none`
     shows nothing). `-q` implies `none` and also hides the phase and folder lines.

   **Import speed and durability.** The target store fsyncs every message by default (`[storage] synchronous =
   "full"`), which is safe but about ten times slower for a bulk import. `--synchronous normal` (or `full`)
   overrides the configuration for this run only; the tool prints which one is in effect. With `normal` a power
   failure (not a crash of the tool) during the import can lose the items copied in the last seconds. The tool
   notices this at the next run: when the previous run used `normal` and ended abnormally or less than ten minutes
   earlier, it checks that every item it recorded as copied still exists in the store, forgets the ones that are
   gone and copies them again. A message file damaged by the same power failure inside an item that still exists
   is not detected by that check; `verify` (sample compare) finds such items. Use `normal` for the first big pass
   and let the final passes run with the configured value.

   **Interrupting.** Ctrl-C (SIGINT) or SIGTERM stops the run at the next item boundary: the item being copied is
   finished (the rest of the current download batch is dropped), the store and the state stay consistent, a partial
   summary says `INTERRUPTED`, and the exit status is 130. A second Ctrl-C leaves at once; that is also safe, only
   the item in flight is lost. Run the same command again to continue: items already copied are recognised and
   skipped, and the folder that was in progress is listed again from its last saved sync state.
3. **Verify.** Compares item counts and unread counts per folder (net of items the tool reported as skipped or
   failed) and fetches a sample (`--sample`, default 5) per folder from the source and compares it with the copy: mail
   byte for byte (MIME), subject, received date and read state; calendar items subject, start/end, recurrence and
   the number of modified and deleted occurrences; other items the subject.

   ```bash
   exmail-migrate verify $COMMON --sample 20
   ```
4. **Incremental passes.** The same `migrate` command again. It asks Exchange for the changes since the last
   pass (new, changed, deleted items and read-state changes, folder renames/moves/deletions) and applies them.
   Run it daily, or whenever you like; each run is idempotent. Items changed on the exmail side are overwritten
   by the source version, so do not let users work on both sides before the cutover.
   **Calendar items.** Exchange sends `Start` and `End` as UTC instants and the item's zone as `StartTimeZone`; an item
   without a stored zone is reported as UTC (`tzone://Microsoft/Utc`) or without a zone at all, and Exchange cannot
   tell the two apart. exmail stores an all-day event the way Outlook on the web, EWS and ActiveSync clients create
   it: start and end are the local midnights of the item's zone (as UTC instants) and the zone is stored with the
   item, because every client takes the day from it. The tool therefore picks, for an all-day item, the first of these
   zones in which start and end are midnights: the item's own zone (when it is not UTC), the mailbox owner's zone
   (the `timezone` option in `OWA.UserOptions` of the source mailbox, or `--time-zone 'Pacific Standard Time'`; this is
   the zone Exchange evaluated `IsAllDayEvent` in), UTC. If none fits, the item is stored as the source sent it and a
   warning names it. Timed items keep their instants; `tzone://Microsoft/Utc` is stored as `UTC`.
   An appointment for which the source returns no `Start`, or a `Start` that is not a date and time, is not copied (a
   start-less appointment cannot be shown by any client): the summary counts it and a warning names its subject and
   folder. It is not an error, and the item is not retried unless it changes at the source.

   **Repairing calendar items imported by an older version.** The state database records, for each calendar item,
   the revision of the conversion that wrote it and the target item's change counter right after the write. A run
   reads the calendar items of an older revision again (their folder sync has nothing to report) and rewrites each
   once, when the target item has not been changed since the import: the recorded counter still matches, or, for
   items an older version wrote without recording it, the item's counter is still the one it was created with. Items
   changed or moved on the new server since are left alone and listed (`left alone (changed on the new server)`), items
   the user deleted on the new server are not created again, and an item the source can no longer provide in a usable
   form is left as it is and listed. The summary line `calendar repair:` gives the counts; later runs repair nothing
   and say nothing. An item that was updated by a later pass of the older version counts as changed. Dry runs repair
   nothing.
5. **Test with real clients** (see the checklist) using a temporary exmail instance, a hosts-file entry or a test
   user before touching DNS.
6. Cutover (below), then a **final pass** and a **last verify**.

Useful options: `--only alice@old...` (one mailbox), `--exclude-folder 'Inbox/Archive 2019'`, `--max-item-mb`,
`--throttle-ms 200`, `--skip-settings`, `--no-archive` (public folders: `exmail-migrate public-folders --map`), `--time-zone`, `--sync-batch`, `--timeout-secs`, `--progress`, `--synchronous`, `-q`. `EXMAIL_MIGRATE_LOG=debug` prints
protocol-level diagnostics (never credentials).

## In-Place Archive

If a source mailbox has an In-Place Archive, `migrate` copies it into the user's main exmail mailbox, as a folder tree
below one new top-level folder "Online Archive" (reused on later passes). The archive's Inbox, Sent Items, Calendar,
Contacts and user folders become subfolders of it with the same names and folder classes; they are never merged into
the main mailbox's own folders. The archive is read through the same impersonation (`archivemsgfolderroot`; Exchange
routes archive folder and item ids to the archive mailbox itself). System folders are skipped as in the main copy.
State is kept in `archive.db` beside `state.db`, so passes are incremental, resumable and duplicate-free in the same
way. A mailbox without an archive is skipped with one log line. `--no-archive` leaves the archive alone;
`--dry-run` lists the archive folders and item counts; `verify` checks the archive tree too (paths `Online Archive/...`);
`--exclude-folder 'Online Archive/Old'` leaves a folder of the archive out. Recoverable Items and settings of the archive
are not copied.

## Lost state: adopting an existing copy

A mailbox that was copied once and is now in daily use on exmail needs its `state.db` (and `archive.db`) for further
passes. If the state directory is lost, a normal pass sees an empty state and would copy every item again as a duplicate
and create the folders again. `exmail-migrate adopt` rebuilds the state from what is already in the target, without
copying or changing anything in the mailbox, so the next `migrate` pass copies only what is new at the source:

```sh
exmail-migrate -c exmail.toml --state-dir migrate-state --ews-url ... --admin-user ... --mailbox old@x=new@y adopt --dry-run
exmail-migrate -c exmail.toml --state-dir migrate-state ... --mailbox old@x=new@y adopt
exmail-migrate -c exmail.toml --state-dir migrate-state ... --mailbox old@x=new@y migrate      # the delta
```

Use the same `--exclude-folder`, `--skip-settings` and `--no-archive` as the passes. The target mailbox must exist.

- **`--dry-run`** prints, per folder, the source items, how many were found in the target (`matched`; `moved`: found in
  another folder), how many have no counterpart (`to copy`: the next pass copies them) and how many items of the target
  folder have no source counterpart (`target-only`: made on exmail; left alone). It writes nothing, not even a state directory.
- **Refuses** when a state exists for the mailbox (`state.db` or `archive.db`): adoption rebuilds a lost state, it does not
  merge. `--force` replaces it; the old files are kept as `state.db.bak-<time>`. The state is built under a temporary name
  and put in place only when everything was read; an error or an interrupt leaves no state at all (a half-built state
  would make the next pass copy the rest again).
- **How items are matched.** The copy stores no source id in the target item, so the match uses what the copy preserved:
  mail by `Message-ID` (EWS `InternetMessageId`), preferring the item with the same received time; a mail without one by
  subject and received time (within 2 s). Calendar items by `UID` (else the clean global object id, as the copy derives it).
  Contacts, tasks, notes, journal entries and distribution lists by subject, as the copy computes it. The item size is
  not used (EWS `Size` is not the length of the MIME). First the target folder of the same path is searched, then
  Deleted Items, Recoverable Items and, for mail, the whole mailbox by `Message-ID`: an item you moved or deleted on exmail
  is recognised and neither copied again nor moved back. Each target item is claimed by at most one source item (several
  items with the same key pair one to one, oldest first).
- **Folders** are matched by their path below the message root (and `Online Archive/...` for the In-Place Archive), by
  name, as the copy created them; the well-known folders by role. A source folder with no target of that path (renamed,
  moved or deleted on exmail) gets no row: the next pass creates it and copies its items (listed in the report).
- **What is recorded:** for each matched item the target item and the source's current change key, so the next pass skips
  it; folders without a sync state, so the next pass lists each folder from a fresh baseline; the inbox rules paired with
  the rules of the target Inbox (same fingerprint, else same name) and the folder views / associated messages paired by
  class and subject, so they are not imported or overwritten again. Items without a counterpart are not recorded.
- **Deletions.** A pass deletes a target item only when the source reports it deleted and the state maps it. Target items
  without a source counterpart are never in the state, so no later pass can delete them. A matched item that the source
  deletes later is deleted on the target, wherever you moved it.
- **Settings** (out-of-office, categories, permissions, junk lists, OWA options, photo) are not touched by adoption. They
  have no state: every normal pass writes them again, so use `--skip-settings` on passes if exmail's values should stay.

Limits: an item you purged for good on exmail (not in Recoverable Items any more) is copied again; a folder you renamed or
moved on exmail is created again with its items (the dry run lists it); a mail delivered to both servers is taken as the
copy. Rules the adoption cannot build (client-side rules read from rule messages) are paired by name and refreshed in
place by the next pass.

## Public folders to public folders

exmail serves modern public folders (EWS `publicfoldersroot`, client permissions) from one public folder mailbox. Use this
for a public folder that must stay a public folder (the CRM accepts only a public folder path, `\CRM_Contacts`).

1. On exmail, once: the public folder mailbox, the folder and its owner (the migration copies the permissions of the old
   folder afterwards; do this first so that EWS clients work before the first pass):

   ```sh
   exmail -c /opt/exmail/exmail.toml New-Mailbox -PublicFolder -Name pub1 -PrimarySmtpAddress pub1@example.com
   exmail -c /opt/exmail/exmail.toml New-PublicFolder -Name CRM_Contacts
   exmail -c /opt/exmail/exmail.toml Add-PublicFolderClientPermission -Identity '\CRM_Contacts' -User cwsync -AccessRights Owner
   ```

2. Copy: `exmail-migrate <the usual source/target options> public-folders --pf-map '\CRM_Contacts'`. Repeatable; it may be
   combined with `--map '\Jobs=jobs@example.com'` in one run (those folders go to shared mailboxes as described above).
   The folder keeps its name, class and subfolders; items are incremental (own state per folder below
   `<state-dir>/public-folders`); client permissions are copied by SMTP address (users or groups exmail does not have yet are
   listed and picked up by a later pass; entries exmail has and the source lacks are removed). Mail-enabled folders: the
   address is not copied. `--verify --pf-map ...` compares counts and samples, `--dry-run` writes nothing.

## Public folders to shared mailboxes

exmail has no public folders beyond a single-server tree; at cutover each public folder subtree of the old Exchange is moved
into a **shared mailbox** instead. `exmail-migrate public-folders` copies the mapped subtrees; it is read-only on the source
like `migrate`, incremental and resumable, and it never creates or changes the target mailbox, its permissions or its addresses.
What has to be granted or added by hand is written to a report, as cmdlet lines to review and run.

Mapping (what the production tree becomes):

| Public folder | Target | What lands where |
|---|---|---|
| `\Jobs` (mail-enabled, nested) | shared mailbox `jobs-archive@...` | the items of `\Jobs` in the **Inbox**, each subfolder (`\Jobs\Estimates\2026`) as a top-level folder `Estimates\2026` of the mailbox |
| `\Accounting Archive` (mail-enabled) | its own shared mailbox | same |
| `\CRM_Contacts` (contacts) | its own shared mailbox | its items in **Contacts** |
| `\Receipts` | its own shared mailbox | its items in the **Inbox** |
| `\test1` (left behind) | not mapped | untouched |

The folder's own items go to the well-known folder of its folder class: `IPF.Note` (or no class) -> Inbox, `IPF.Contact` ->
Contacts, `IPF.Appointment` -> Calendar, `IPF.Task` -> Tasks; any other class -> a top-level folder with the public folder's name.
Subfolders keep their names and folder classes and become top-level folders under the mailbox's message root (a subfolder named
like a well-known folder, e.g. `Inbox`, is merged into it). Use one target mailbox per mapped folder: two note folders mapped
into one mailbox would share its Inbox.

### Procedure

1. **Create the shared mailboxes** on exmail first (the tool refuses a target that does not exist), one per mapped folder:
   `exmail -c exmail.toml New-Mailbox -Shared -Name 'Jobs Archive' -PrimarySmtpAddress jobs-archive@example.com`
   (and `Get-Mailbox -RecipientTypeDetails SharedMailbox` to check them).
2. **Give the migration account access to the public folders** on the old server: it reads them as itself (no impersonation;
   public folders are not in a mailbox), so it needs at least Reviewer on every mapped folder, and Owner (or the right to read
   permissions) to read their permission lists:
   `Add-PublicFolderClientPermission -Identity '\Jobs' -User svc-exmail-migrate -AccessRights Owner -Confirm:$false`
   (for the subfolders too: `Get-PublicFolder '\Jobs' -Recurse | Add-PublicFolderClientPermission -User svc-exmail-migrate -AccessRights Owner`).
   Remove it again after the migration.
3. **Which public folder mailbox:** EWS reads the account's default public folder mailbox. If the account has no mailbox or the
   server answers `ErrorNoPublicFolderReplicaAvailable`, name the public folder mailbox: `--pf-mailbox-guid <ExchangeGuid>`
   (`Get-Mailbox -PublicFolder pub1 | fl ExchangeGuid,PrimarySmtpAddress`) sent as `X-PublicFolderMailbox`, and `--pf-mailbox
   pub1@example.com` sent as `X-AnchorMailbox`. Autodiscover's `PublicFolderInformation` setting is that address.
   An admin account **without a mailbox** cannot open the public folder mailbox on Exchange 2016 (`ErrorNoPublicFolderReplicaAvailable`,
   or `ErrorInternalServerTransientError` "Cannot open mailbox ." with the GUID), and public folder permissions cannot be granted to it
   (`Add-PublicFolderClientPermission`: "not valid SMTP address"). Then read the folders as a mailbox user through impersonation:
   `--pf-as user@example.com` (the admin account's ApplicationImpersonation right is enough; the folders are read with that user's
   public folder rights, so pick an owner of the mapped folders). (Exchange:
   `RemotePublicFolderOperations.Execute`, `PublicFolderPrimaryHierarchyDataProvider.OnExchangeServiceCreated`.)
4. **Dry run**, to see the folders and item counts:
   `exmail-migrate public-folders -c exmail.toml --ews-url https://mail.example.com/EWS/Exchange.asmx --admin-user EXAMPLE\svc-exmail-migrate --admin-password-file pw.txt --state-dir migrate-state --map '\Jobs=jobs-archive@example.com' --map '\Accounting Archive=accounting-archive@example.com' --map '\CRM_Contacts=crm-contacts@example.com' --map '\Receipts=receipts@example.com' --dry-run`
5. **Copy** (the same command without `--dry-run`; repeat as often as you like: a second pass copies nothing, later passes copy
   new, changed and deleted items). Each mapping keeps its own state in `<state-dir>/public-folders/pf-<key>.db`.
   `--exclude-folder 'Jobs/Old'` leaves a subfolder out (paths as listed in the output, beginning with the mapped folder's name).
6. **Review the report** in `<state-dir>/public-folders/` (`--report-dir` to change), per mapping:
   `pf-<name>-<key>.txt` (readable: every copied folder with its permissions at the source, the addresses, notes),
   `pf-<name>-<key>.json` (the same for scripts) and `pf-<name>-<key>-commands.txt` (only the cmdlet lines). **Nothing in it has been
   applied.** Check the lines, then run the ones you want: `exmail -c exmail.toml <line>`.
   - Users with Owner, PublishingEditor or Editor on the mapped folder -> `Add-MailboxPermission -Identity 'jobs-archive@example.com'
     -User 'user@example.com' -AccessRights FullAccess -InheritanceType All` (full access covers the subfolders, so no folder lines
     are written for them; a note says when they had less on a subfolder).
   - Other users with rights on a folder -> `Add-MailboxFolderPermission -Identity 'jobs-archive@example.com:\Estimates\2026' -User ... -AccessRights Reviewer`
     (the role of the entry; `None` entries are skipped; rights that are no standard role become a comment line to decide by hand).
     Each folder has its own lines: exmail does not inherit folder permissions.
   - `Default` and `Anonymous` entries and entries without an SMTP address (groups shown by name) are only listed ("reported only").
     Grant a group access with the group's address by hand.
   - A user who has no mailbox on exmail yet cannot be granted anything: migrate the mailbox first.
   - **Mail-enabled folders** (`\Jobs`, `\Accounting Archive`): the report lists the folder's SMTP addresses (from the address book,
     mailbox type `PublicFolder`) with the line `Set-Mailbox -Identity 'jobs-archive@example.com' -EmailAddresses @{Add='smtp:jobs@example.com'}`.
     If the address book lists none, the report says so: take the addresses from `Get-MailPublicFolder -Identity '\Jobs' | fl PrimarySmtpAddress,EmailAddresses`
     on the old server. Run these lines **at the mail switch** (the address cannot be on both servers): until then mail for the
     folder still goes to the old public folder. Mail-enabled **subfolders** are not read: take them from `Get-MailPublicFolder`
     the same way (a subfolder's address delivers into the subfolder only through a rule or its own mailbox).
7. **Verify**: `exmail-migrate public-folders ... --map ... --verify [--sample 20]` compares counts per folder and spot-checks items.
   The mapped folder's own items share the Inbox (or Contacts, ...) with whatever else the shared mailbox received, so after the
   mail switch its counts differ by design; verify before.
8. **Repoint the CRM**: the contact sync that read `\CRM_Contacts` now reads the **Contacts** folder of `crm-contacts@example.com`
   (EWS/Outlook folder `Contacts` of that mailbox; give its service account FullAccess or Editor on it from the report's lines).
9. **Cutover:** run a final pass after the old public folders stop receiving changes, then apply the address lines, then verify.
   Keep the old public folders read-only for a few weeks.

Not copied: public folder item permissions beyond the folders' own, the folders' quotas and retention settings, the mail-enabled
state itself (only the addresses, by hand), `\test1` and any other unmapped folder, hidden folders and search folders.

## Cutover checklist

1. A few days before: lower the TTL of the mail records (MX, `autodiscover`, `mail`/OWA name) to 5 minutes.
2. Make sure the exmail server has a valid certificate for the names clients use, the firewall is open
   (25, 587/465, 143/993, 110/995, 443), and users can log in with their migrated account (test one).
3. Run a normal incremental pass and verify; fix errors.
4. Announce the window. Stop mail flow into Exchange: change the **MX** record to the exmail host (or switch the
   firewall/NAT rule for port 25). Mail sent from now on arrives in exmail.
5. Switch **Autodiscover and the EWS/ActiveSync/Outlook-Anywhere name** (`autodiscover.example.com`,
   `mail.example.com`) to exmail: DNS A/CNAME records (and, if you publish them, the `_autodiscover._tcp` SRV
   record). Clients pick up the new server at their next Autodiscover run; Outlook may ask for the password once.
6. Put the old server in a state where users cannot write to it (disable the mailboxes' logon or the virtual
   directories, or just leave it unreachable).
7. **Final pass** with the old server still readable (`exmail-migrate migrate $COMMON`), which copies mail that
   arrived there up to the MX switch and the last changes. Then `exmail-migrate verify $COMMON --sample 50`.
8. Set or reset the passwords if you created the accounts without one; tell users to re-add phones that use
   ActiveSync (a fresh sync happens automatically), and Outlook profiles that cannot find their mailbox.
9. Public folders: with the final pass run `exmail-migrate public-folders` (see "Public folders to shared mailboxes"), apply the
   reviewed permission lines and the mail-enabled address lines, repoint the the CRM contact sync.
10. Keep the old server (read-only) and the migration state directory for a few weeks, then archive them.
11. Restore the DNS TTLs.

## Read-only guarantee

The tool can only issue EWS operations from a fixed list (`GetFolder`, `FindFolder`, `SyncFolderHierarchy`,
`SyncFolderItems`, `GetItem`, `FindItem`, `GetAttachment`, `ResolveNames`, `GetUserOofSettings`,
`GetInboxRules`, `GetUserConfiguration`, `GetServerTimeZones`, `ExpandDL`). Mutating operations do not exist in the
code, and a unit test asserts it. Nothing is deleted or marked read on the source. SyncFolderItems itself is a
read-only query. The sync state lives in the tool's state directory, not on the server.

## Limitations

- **Time zones of calendar items.** Series are expanded in the zone the source names (`StartTimeZone`), so a series
  keeps its wall-clock time across DST changes. A custom zone definition that no zone database knows (a
  `StartTimeZone` whose `Id` is not a Windows or IANA name) is not carried over: such an item is read in UTC. See
  "Calendar items" below for all-day events and items without a zone.
- **Distribution lists** are exported to `<state-dir>/<mailbox>/distribution-lists.json`, not imported.
- **Inbox rules** are read with EWS `GetInboxRules`, written to `<state-dir>/<mailbox>/inbox-rules.json` (always, as
  the source sent them) and imported into the target mailbox's Inbox rule table, the same table Outlook's Rules
  dialog (MAPI) and Outlook on the web use; delivery runs them. The mapping is the one Exchange uses for EWS rules
  (conditions and exceptions become restrictions, actions become rule actions). Folders named by a rule are mapped
  to the migrated folders; a disabled rule stays disabled; the order of the source is kept. Later passes add new
  rules, update changed ones in place and remove rules that are gone from the source, tracked by the source
  `RuleId` in `state.db`; rules you created on exmail are never touched, and a rule you removed on exmail comes
  back only if the source changes it. Supported: conditions `ContainsSubjectStrings`, `ContainsBodyStrings`,
  `ContainsHeaderStrings`, `ContainsSubjectOrBodyStrings`, `ContainsSenderStrings`, `FromAddresses`,
  `SentToAddresses`, `SentToMe`, `NotSentToMe`, `SentToOrCcMe`, `SentCcMe`, `SentOnlyToMe`, `HasAttachments`,
  `Importance`, `Sensitivity`, `ItemClasses`, `WithinSizeRange` (also as exceptions); actions `MoveToFolder`,
  `CopyToFolder`, `Delete`, `PermanentDelete`, `MarkAsRead`, `MarkImportance`, `AssignCategories`,
  `ForwardToRecipients`, `ForwardAsAttachmentToRecipients`, `RedirectToRecipients`, `StopProcessingRules`.
  A rule is imported whole or not at all. It is **reported** (rule name and reason, in the pass report as a
  warning) and stays only in `inbox-rules.json` when it uses `WithinDateRange`, `Categories`,
  `ContainsRecipientStrings`, `FlaggedForAction`, `FromConnectedAccounts`, `MessageClassifications`, one of the
  `Is...` message type conditions (meeting request/response, NDR, read receipt, ...), `SendSMSAlertToRecipients`
  or `ServerReplyWithMessage`; when it names a folder that was not migrated; when an address is not an SMTP
  address; or when the source itself marks it `IsNotSupported`. Addresses are copied as they are: a rule that
  forwards to or matches an old-domain address keeps that address. Recipients that EWS gives as legacy Exchange
  addresses (`/o=Org/ou=.../cn=Recipients/cn=name`, routing type EX) are looked up on the source with `ResolveNames`
  (once per pass and address) and the rule is imported with the SMTP address found; one that does not resolve to a
  single SMTP address is reported as such and the rule is not imported. A DN the source's address book does not know as
  such (a group whose legacyExchangeDN was rewritten, e.g. `.../cn=Recipients/cn=Accounting`) is looked up once more by the
  name in its last component; it is taken only when exactly one recipient has that display name or address local part.
  Rules the source marks `IsNotSupported` (a condition or action EWS cannot express) are read from their rule messages
  in the Inbox's associated items (`FindItem` with `Traversal="Associated"`, then `GetItem` of the `IPM.Rule.*` /
  `IPM.ExtendedRule.Message` items). Both classes keep the condition in `PidTagExtendedRuleMessageCondition` (0x0E9A) and
  the actions in 0x0E99 (verified on Exchange SE: a rule made with `New-InboxRule` is an `IPM.Rule.Version2.Message` with
  these two properties and no 0x65EF/0x65F0), in the extended layout. EWS answers the tag without leading zeros
  (`PropertyTag="0xe9a"` to an ask for `0x0E9A`); the tool matches tags by value. Inside these blobs the byte count of a
  binary property value is 32 bits (the ROP form has 16): Outlook's rules (provider `RuleOrganizer`) hold the sender's
  address-book entry as annotation properties and test `PidTagSenderSearchKey` against `SMTP:ADDRESS`. A condition that
  tests an `SMTP:` search key or looks into the recipients (`PidTagMessageRecipients`, named by its property tag) runs in
  exmail's delivery and the rule stays enabled. An address-book `EX:<legacyExchangeDN>` key (internal senders and
  recipients, in `PidTagSenderSearchKey`, `PidTagSentRepresentingSearchKey` or a recipient's `PidTagSearchKey`) is resolved
  through the source address book (by DN, else by the name in its last component) and written as the `SMTP:` key of that
  address, which is what exmail's delivery stamps; one that does not resolve is imported disabled, with the reason. A
  "sender is a member of this distribution list" condition (`RELOP_MEMBER_OF_DL`, 100, on `PidTagSenderEntryId` 0x0C19,
  `PidTagSentRepresentingEntryId` 0x0041 or a recipient's `PidTagEntryId`) names the list by address-book entry id: its DN
  is resolved through the source address book like an `EX:` key, and when the address it gives is the address (or an alias)
  of a distribution list on the target, the rule carries the target list's entry id and stays enabled (a list without an
  address of its own is not matched; a dry run accepts any list the source resolved). A list the target does not have, or
  an entry that is not an address-book entry, imports the rule disabled, with the reason. The delivery resolves the
  sender's entry id (internal senders only), checks membership through nested lists, and treats an unknown list as having
  no members. Rules
  made in Outlook against exmail itself carry exmail's own `EX:` key, which the delivery matches (see
  `analysis/80-gap-inventory.md`). `PidTagFlagStatus` (0x1090) is evaluated like any delivered property (a delivered message is unflagged). The Junk E-mail Rule message feeds the
  junk e-mail lists (safe and blocked senders, safe recipients), copied into the `junk_email` setting. A rule that decodes
  is imported; the rest is reported by name and kept in `inbox-rule-messages.json`. Rules that exist only in Outlook on the
  client (client-only rules, or rules EWS cannot express) are invisible to EWS and cannot be migrated; if the
  source says such a rules blob exists, the report says so. `--skip-settings` skips the rules.
- Shared/delegate calendars, mailbox permissions, delegates, send-on-behalf
  settings, retention tags, journal items, tasks assigned to others, conversation view data and Outlook "views"
  are not migrated.
- **Folders that are left out on purpose** (one line, `folders not copied on purpose: path (reason), ...`, at the
  start of the item copy and in the report; a later pass names them again):
  system folders (Sync Issues, Conflicts, Local Failures, Server Failures, Conversation History, Conversation Action
  Settings, Quick Step Settings, Recipient Cache, GAL Contacts, ExternalContacts, Yammer folders, ...), hidden
  folders, folders of a system class (`IPF.Configuration*`, `IPF.StoreItem*`, shortcut folders, ...), anything
  inside such a folder, and folders named with `--exclude-folder` (with their subfolders; names compare without
  regard to case, give the path from the mailbox root, e.g. `Inbox/Old`).
  **Deleted Items is copied**, with its subfolders and the other default folders: Exchange's own mailbox moves
  carry it too and users keep things there. If you do not want it, add `--exclude-folder 'Deleted Items'`
  (skipping the subfolders along with it). Changing the `--exclude-folder` list between passes works: the next pass
  reads the folder hierarchy again, copies folders that are no longer excluded and stops copying new items to
  newly excluded ones (what was copied stays on the target).
- Item-level: meeting responses/requests are mail items and are copied as mail; the calendar item of a meeting is
  copied with its own attendee state. Read receipts, voting buttons and IRM-protected mail are copied as stored
  (IRM content stays encrypted). Items over `--max-item-mb` (default 150) are skipped and reported.
- The category list (names and colours) is stored raw and is shown to clients that read it; categories on items
  always migrate.
- Passwords cannot be migrated (Exchange does not expose them): set them, or use AD/LDAP authentication.
- A message re-delivered to both servers during the MX switch can appear twice if its Message-ID differs.
- Exchange 2007 and older are not supported (no impersonation by address or no `SyncFolderItems` shape used here).
- Mailboxes with several hundred thousand items work, but the first pass is bounded by the server's EWS throttling:
  expect roughly 20-60 items/s on a lab-sized server. The tool never holds a whole mailbox in memory.

## Migrated In-Place Archives and exmail's own archive

`exmail-migrate` copies a 2016 In-Place Archive into the folder "Online Archive" of the main mailbox. exmail also has real
archive mailboxes (`Enable-Mailbox <mailbox> -Archive`, see docs/admin.md). The two do not interact: enabling an archive does
not move the "Online Archive" folder, and exmail never moves migrated data by itself. To use the real archive for that data,
enable the archive and drag the "Online Archive" folder into "Online Archive - <name>" in Outlook (or OWA), then delete the
empty folder. Note that the Managed Folder Assistant moves items older than the default archive tag's age (2 years in
`Default MRM Policy`) out of the primary mailbox, including out of the "Online Archive" folder.
