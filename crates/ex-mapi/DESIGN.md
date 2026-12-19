# ex-mapi design (phase 2, milestones M0, M1 and M3)

MAPI over HTTP for Outlook. M0 delivered the transport and codec stack; M1 adds the ROP layer, the table engine,
the address book and the store support for online-mode Outlook (no ICS, no cached mode). Not advertised by
Autodiscover (`MAPI_HTTP_ENABLED` stays off) until it has been verified against a real Outlook (see TODO(live)).

Sources: MS-OXCMAPIHTTP, MS-OXCRPC, MS-OXCROPS, MS-OXCDATA, MS-OXNSPI, MS-OXCSTOR, MS-OXPROPS and
`analysis/13-mapi.md`; decompiled Exchange only for behaviour/constants (multi-value counts are 32-bit in both
dialects, binary counts 16-bit in ROP buffers and 32-bit in NSPI, HasValue bytes in NSPI). No GPL code was read.

## Modules

| module | role |
|---|---|
| `wire` | bounds-checked LE `Reader`/`Writer`, `WireError`; `check_count` before any count-driven allocation |
| `props` | property types, `PropValue` (all fixed/variable/multi-value types, ErrorCode, ServerId, Restriction/Actions kept raw), rows (standard/flagged), two dialects `Style::{Rop,Nspi}`, tag arrays |
| `ids` | `StoreId` (FID/MID), `LongTermId`, id mapping, `MailboxIdentity`, folder/message/store/address-book EntryIDs |
| `lz`, `ext` | XOR 0xA5, MS-OXCRPC LZ77 (DIRECT2) both directions, RPC_HEADER_EXT chains (32 KB payloads, max 96), `RopBuffer` (RopSize, ROPs, handle table) |
| `aux` | auxiliary buffer (AUX_HEADER blocks) parsing; lenient, nothing in it changes behaviour yet |
| `rop` | `EmsmdbSession` (handle table, `execute`), dispatch by ROP id, Logon and the store-level ROPs, RegisterNotification |
| `rop_folder`, `rop_table`, `rop_prop`, `rop_msg` | the ROP families: folders and hierarchy/contents tables; table operations; properties, named properties and streams; messages, recipients, attachments, submit |
| `objects` | `Obj` (Logon, Folder, Message, Attachment, Stream, Table, Notify) with size limits |
| `view` | maps store items/folders to MAPI property values (`PropSource` for tables and property reads) |
| `table`, `restrict` | the table engine (lazy load, sort, restrict, bookmarks, seek, find) and restriction parsing/evaluation |
| `mimeview`, `pim` | MIME <-> properties (body, recipients, attachments, headers); ex-pim JSON <-> properties for appointments, contacts, tasks, notes |
| `named`, `named_defs`, `ptags` | named-property map (cache over ex-store) and the generated MS-OXPROPS tables |
| `notify` | notification registrations, the pump from `store.subscribe()`, `NotifyShared` (wakes NotificationWait) |
| `nspi`, `gal` | NSPI: STAT, Bind/Unbind/URLs, directory entry properties; the GAL and every other NSPI request type |
| `session`, `http` | session store, cookies, X-headers, PROCESSING/PENDING/DONE framing, routing |

`ex_mapi::handle(state, req)` is the single entry point (`/mapi/emsmdb`, `/mapi/nspi`).

## ID scheme

Wire form of a FID/MID: REPLID (u16 LE) then GLOBCNT as 6 big-endian bytes. We use REPLID 1 for the one
database of a mailbox and derive GLOBCNT from our `i64` row ids, so nothing needs persisting:

    GLOBCNT = (kind << 44) | row_id      kind 0 = virtual folder, 1 = folder row, 2 = item row

Folders and items live in disjoint GLOBCNT ranges (MAPI shares one counter, so a folder 5 and a message 5 must
differ); consecutive rows stay consecutive GLOBCNTs. REPLGUID of replica 1 is `uuid_v5(mailbox_guid, "replguid:1")`.
LongTermId = REPLGUID + GLOBCNT. Mailbox GUID, legacy DN and the personalised server come from `ex_core::ids`, so
Autodiscover, EWS and MAPI agree. The seven special folders ex-store has no row for (Deferred Action, Spooler
Queue, Common Views, Schedule, Search, Views, Shortcuts) are real hidden folders since M1 (`folder.special`, see below);
the virtual `kind 0` FIDs are no longer used.

## Session model

* Connect/Bind create a `Session` in a process-wide store (`session::SESSIONS`), bound to the authenticated
  account and the endpoint. Cookies: `MapiContext` (session id), `MapiSequence` (rotates on every sequenced
  request), `sid`; all `Path=/mapi; HttpOnly; Secure; Expires=now+15 min`.
* One request at a time per session: `begin_sequence` marks the session busy and rotates the cookie; a stale or
  concurrent cookie gives `X-ResponseCode: 15`. NotificationWait needs the session but not the sequence.
* Idle expiry 15 minutes (`X-ExpirationInfo: 900000`), swept on every request; a busy session never expires.
  At most 64 sessions per account (least recently used is evicted). Reconnecting with the old cookies destroys the
  old session first.
* Codes: 13 missing cookie, 10 unknown/expired/other user/other endpoint, 15 sequence, 12 bad body, 9 > 4 MiB,
  7 missing header, 5 bad request type, 3 bad path, 2 bad verb. HTTP stays 200 except 401 (Basic) and 404.
* Execute/NotificationWait answer chunked: `PROCESSING`, `PENDING` every 15 s, then `DONE`, closing headers
  (`X-ResponseCode`, `X-ElapsedTime`, `X-StartTime`), blank line, body. The work runs in a spawned task, so it
  completes (and releases the sequence) even if the client disconnects. Other types send a full `Content-Length` body
  with the same framing. Header-level failures have an empty body.
* Execute: request chain -> concatenated payloads -> `RopBuffer` -> `EmsmdbSession::execute` -> chain again
  (XOR/compression per the client's flags; responses over 32 KB are split only when the client set Chain).
  `RopBufferTooSmall` is produced when the response would exceed `MaxRopOut`.
* ROP handles: the client's handle table holds server handles; `EmsmdbSession.objects` maps handle -> `Obj`
  (at most `MAX_OBJECTS`). Every response echoes the output/input handle index the way the ROP defines it.
  Tables are removed from the map while an operation awaits and put back afterwards.
* Every ROP has a request-length parser; an id nobody implements is skipped by its real length (`rop_not_supported`)
  and answered with `ecNotSupported`, so the rest of the buffer stays walkable. A request that cannot be parsed ends
  the walk and the response so far is returned.

## M1: what is covered

* ROPs (MS-OXCROPS): Logon (private), GetReceiveFolder(+Table), GetStoreState, long-term id conversions,
  GetAddressTypes, Release; OpenFolder, CreateFolder (generic folders), DeleteFolder, EmptyFolder,
  HardDeleteMessagesAndSubfolders, MoveFolder, CopyFolder; Get{Hierarchy,Contents}Table (also the associated
  contents table for FAI), Get{Rules,Permissions}Table (empty); SetColumns, SortTable (no categories), Restrict,
  QueryRows (both directions, origin, response size budget), Get/Abort status, QueryPosition, SeekRow(+Bookmark,
  +Fractional), Create/FreeBookmark, FindRow, ResetTable, QueryColumnsAll; OpenMessage, CreateMessage,
  SaveChangesMessage, ReloadCachedInformation, Set/GetMessageStatus, SetMessageReadFlag, SetReadFlags,
  DeleteMessages, HardDeleteMessages, MoveCopyMessages; recipients (Modify, Remove, Read), attachments
  (table, Open, Create, Delete, SaveChanges); GetProperties{Specific,All,List}, SetProperties,
  DeleteProperties (+NoReplicate), CopyTo, GetPropertyIdsFromNames, GetNamesFromPropertyIds, QueryNamedProperties;
  streams (Open, Read, Write, WriteAndCommit, Seek, SetSize, GetSize, Commit, Clone, Lock/Unlock);
  SubmitMessage/TransportSend through `ex_smtp::submit`; RegisterNotification and RopNotify.
* NSPI: one container "Global Address List" over every account of the server (`Gal::load` reads
  `store.accounts()` per request, sorted by display name, MId = 0x10 + account id). GetSpecialTable, UpdateStat,
  QueryRows (STAT paging or explicit table), SeekEntries, GetMatches (And/Or/Not, Content, Property, Exist, and
  PidTagAnr with the resolution rules below), ResolveNames, DnToMinId, GetPropList, GetProps, QueryColumns,
  ResortRestriction, CompareMinIds; GetTemplateInfo answers an error and ModProps/ModLinkAtt `MAPI_E_NO_ACCESS`.
  Name resolution: exact display name, address, alias or legacy DN wins; otherwise prefixes of any of those or of a
  word of the display name; one hit resolves, several are ambiguous, none unresolved.

## Store design behind it (ex-store `mapi.rs`, migration 0004)

* Named properties: `named_prop` is a per-mailbox map (GUID + LID or name <-> id 0x8000..0xFFFE). It is seeded from
  the MS-OXPROPS set at account creation so ids are stable; `named::NamedMap` caches it per session and
  `GetPropertyIdsFromNames` with the create flag allocates new ids (and marks the folder snapshot dirty).
* Overlay: `item_prop`/`folder_prop` hold one value per property id (tag = id<<16|type, value in the NSPI dialect
  of `pv::to_blob`). A value is "managed" and not stored in the overlay when something else owns it: MIME-derived
  properties (subject, body, headers, recipients, attachments), flag-derived ones (read, flagged, importance, ...),
  PIM JSON fields for appointments/contacts/tasks/notes (`pim::apply` reports which ids it consumed), and computed
  ones (sizes, ids, change numbers: `rop_prop::is_computed`). Everything else goes to the overlay, so Outlook's
  private properties survive a round trip without schema work.
* Save paths (`save_inner`): MIME messages are rebuilt (`MimeDoc::build` over the previous raw message) only when
  content changed, a property-only save keeps the MIME byte for byte; PIM classes write ex-pim JSON and no MIME;
  FAI and unknown classes keep everything in the overlay. FAI items carry `Flags::ASSOCIATED` and are invisible to
  IMAP/EWS/ActiveSync, including in tombstones. Special folders are hidden rows with `folder.special`.
* Change numbers: the mailbox modseq is the CN, allocated once per committed change and stamped on the row
  (`modseq`, plus `created_modseq`). PidTagChangeKey is a 22-byte XID (replica GUID + CN), PCL a SizedXid,
  SourceKey an XID of the entry id's GLOBCNT. Nothing extra is persisted.
* Notifications: a pump task per session reads `store.subscribe()` and marks dirty folders; Execute appends
  RopNotify built from `store.changes`/`folder_changes` since the session's last position; NotificationWait waits on
  `NotifyShared` outside the EMSMDB lock and answers EventPending.

## M3: ICS and FastTransfer (cached mode)

Modules: `ics` (IDSET/GLOBSET codec, state sets, XID/PCL helpers), `fx` (FastTransfer lexical encoder `FxWriter`,
chunking queue `AtomQueue`, incremental tokenizer `FxParser`), `ics_sync` (download planner and stream generators),
`rop_ics` (Synchronization* download ROPs, state upload, GetBuffer, GetLocalReplicaIds, per-user stubs) and
`rop_ics_up` (collector/import ROPs, FastTransfer destinations). Store side: `ex-store` `ics.rs` plus migration 0005.

**IDSET.** `Idset` is a sorted range set of GLOBCNTs. REPLID form (`parse_replid`, id sets in the stream) and REPLGUID
form (`parse_replguid`, CnsetSeen etc.) both go through one GLOBSET codec: push 0x01-0x06 (a push that reaches six
bytes is a singleton and pops itself), bitmask 0x42, pop 0x50, range 0x52, end 0x00. The encoder groups by common
prefix and uses bitmasks only for sparse groups at depth 5 spanning at most 8 ids; the MS-OXCFXICS 4.4 REPLID example
and the bitmask sample round-trip bit-exact (unit tests). Malformed input is an error, never a panic.

**Change numbers.** CN = the account `modseq`. ICS needs to tell "content changed" from "only the read flag
changed", so `item` carries `change_cn` and `read_cn` (migration 0005). SQL triggers maintain them for every
single-statement write (insert, flag update, move, content update: a flip of only the SEEN bit sets `read_cn`,
anything else sets `change_cn`); `update_message` writes several statements in one transaction and sets them
explicitly. Folders use `folder.modseq` as their CN. Deletions need no tombstones: the server computes
`IdsetGiven - ids currently in the folder`, which is exactly the set the client still holds and we no longer have.

**Persisted client identity.** `src_key`/`chg_key`/`pcl`/`ics_cn` on items and folders hold the SourceKey, ChangeKey
and PCL a client imported. They are "fresh" only while `ics_cn == change_cn`; after any later change the ChangeKey is
`XID(repl_guid, change_cn)` and the PCL is the old PCL merged with that XID (merge keeps the highest number per
GUID). The SourceKey of an imported object never changes. Objects the server created use `XID(repl_guid, globcnt)`.
`RopGetLocalReplicaIds` draws counters from the account's change number sequence (`allocate_replica_ids`), so ids a
client allocated sort below every later server change and are never handed out twice (persisted via the modseq).

**Download.** `RopSynchronizationConfigure` stores a `SyncCfg` (flags, extra flags, restriction, property list) on a
`FxSource`; nothing is computed until the first GetBuffer (the client may upload state first). `plan` takes one
store snapshot (`ics_items`/`ics_folders`, one transaction, with the account modseq M) and decides per item:
send in full, send as read change (ReadState set, content unchanged, `read_cn` not in CnsetRead), skip, or
deletion / no-longer-in-scope (restriction no longer matches, or flags excluded). Final state: CnsetSeen(FAI) =
[1..M] minus the CNs of in-scope items skipped by the restriction, CnsetRead likewise (only with ReadState),
IdsetGiven = (given + sent) - deleted - no-longer-in-scope. Hierarchy sync sends visible descendants of the root in
depth order (parents first); the root's own children have an empty ParentSourceKey. Message bodies are produced
lazily, one message per generator step, so a large mailbox never sits in memory; the progress totals come from the
planned list. Stream grammar follows MS-OXCFXICS 2.2.4.3: progressTotal, per message progressPerMessage +
IncrSyncChg header (SourceKey, LastModificationTime, ChangeKey, PCL, Associated, then Mid/MessageSize/CN by extra
flags) + IncrSyncMessage + properties + FXDelProp-delimited recipients and attachments (embedded messages as
StartEmbed...EndEmbed), IncrSyncDel, IncrSyncRead, state (IncrSyncStateBegin..End), IncrSyncEnd. Named properties are
sent by GUID plus name or dispid; unmapped ids >= 0x8000 are dropped. OrderByDeliveryTime sorts newest first.

**GetBuffer / chunking.** The generator emits `Atom`s (an atom is a marker, a propDef or a fixed value; a var-size
payload may be split anywhere). `AtomQueue::take(max)` cuts only at allowed points, so the concatenation of the
buffers is byte-identical for any buffer size (tested with 0x180, 0x1000, 0xBABE with a ceiling). Status: 1 partial,
3 done; an atom head larger than the room gives status 2 (NoRoom) with no bytes. InProgress/Total count generator
steps (one per message plus the state step), so progress is monotone and reaches Total at Done.
`RopSynchronizationGetTransferState` returns the state stream of the download in progress (the one uploaded, before
data; the final one after) or, on a collector, the change numbers the uploads produced.

**Upload.** `OpenCollector` makes a `Collector` with an uploaded state. `ImportMessageChange` creates (or opens, if the
SourceKey is known) a message object carrying the imported identity; properties arrive through a FastTransfer
destination (`FxDest`, PutBuffer and PutBufferExtended 0x9D) which tokenizes with `FxParser` across arbitrary cuts and
applies properties through the normal `write_props`, recipients (StartRecip..EndToRecip) and attachments (NewAttach..
EndAttach, embedded messages are converted to an RFC 822 attachment). `SaveChangesMessage` then stores the identity
(`after_import_save`) and records the new CN in the collector's CnsetSeen/CnsetSeenFAI/CnsetRead; that is how the next
download avoids echoing the client's own changes. `ImportHierarchyChange` creates, renames or reparents folders (by
SourceKey, parent by SourceKey, empty = sync root; special folders keep their name); `ImportDeletes` (hierarchy or
contents; the soft/hard flag is ignored, every delete is a hard delete);
`ImportMessageMove` moves and keeps the client's new SourceKey; `ImportReadStateChanges` flips SEEN.
**Conflicts are not detected: the last writer wins** (the PCL is stored but never compared; NewerClientChange
0x00040821 is never returned). Source keys of server-created objects resolve through their GLOBCNT.
FastTransfer sources exist for CopyTo, CopyProperties, CopyMessages and CopyFolder; destinations accept message
properties/recipients/attachments (CopyTo/CopyProperties onto a message or folder) and message lists into a folder.

**Remaining gaps and TODO(live).**
* messageChangePartial / property-level diffs (whole-message changes only), IdsetExpired, CnsetRead for FAI,
  `RopSynchronizationImportMessageChange` flags (FAI bit honoured, others ignored), `RopSynchronizationUpdateDeferredActionMessages`.
* No conflict detection or NewerClientChange; no soft-delete semantics for ImportDeletes (always hard).
* CopyFolder destination (StartTopFld/StartSubFld) returns ecNoSupport; nested embedded messages inside embedded
  messages are skipped on upload; embedded messages are rebuilt from a handful of properties (subject, body,
  sender, recipients, attachments).
* Per-user information is stubbed (ReadPerUserInformation: finished, empty; GetPerUserLongTermIds: none;
  GetPerUserGuid: ecNotFound; WritePerUserInformation not implemented): read state of public folders is out of scope.
* ImportHierarchyChange returns FolderId 0 as the spec says; client folder PCLs are stored but not compared.
* Not verified against a real Outlook: TODO(live) - the exact header property order Outlook expects for messages
  with `OnlySpecifiedProperties`, BestBody handling, the ProgressMode totals (sizes are the stored item sizes), and
  how Outlook reacts to the replica id scheme (REPLID 1 only, GetLocalReplicaIds numbers drawn from the CN sequence).

## Known gaps in M1

No search folders (CreateFolder of a search folder returns ecNoSupport; SetSearchCriteria not implemented), no
categorized views (Expand/Collapse/collapse state: ecNotSupported), no embedded messages (OpenEmbeddedMessage),
no RTF (PidTagRtfCompressed is not produced or consumed), no rules (the rules table is empty, ModifyRules not
implemented), no soft delete or
recoverable items, no PidTagMessageDeliveryTime-based conversation views, no AbortSubmit/GetValidAttachments, no
free/busy or OOF settings (RopGetStoreState and OOF state are fixed), one-off recipient entry ids only (no
address-book entry ids on recipient rows), `HasMessageId` is 0 in CreateMessage (the id is assigned at save),
and the NSPI session is not shared between requests (STAT carries all state). Multiple mailboxes, folder ACLs, the
permissions table and public folders are described in analysis/62-mapi-multimailbox.md.

## What is approximated (TODO(live) in code)

* Real Outlook has not been run against this. Candidates for divergence: ESSDN forms accepted by Logon,
  StoreSupportMask, code page handling beyond UTF-8/Latin-1 (`encode_string8`), HTML body code page
  (UTF-8 assumed), Execute response compression (set `Encoding::compress_min` to `None` if Outlook rejects it),
  `X-PendingPeriod`, recipient row flags, FindRow/SeekRowBookmark edge cases on changed tables, the exact error
  code of an empty recipient list at submit, NSPI `GetSpecialTable` container properties, the address-book MId
  of the container (0x10, shared numbering with accounts), and the ANR rules.
* Quotas, mailbox size and OOF state on the logon object are placeholders.
* NotificationWait holds 30 s (max 5 min); notification coverage is object created/modified/deleted/moved for
  folders and messages plus table modified events, not every flag combination.
* Cookies carry `Secure`; assumes the endpoint is served over HTTPS.
* Only Basic authentication (via `AppState::authenticate`); Outlook normally uses Negotiate/NTLM or OAuth.

## Next steps

1. Negotiate (NTLM/Kerberos) and OAuth in `ex-http`, then flip `MAPI_HTTP_ENABLED` in Autodiscover (not done here).
2. Live verification against Outlook (all TODO(live) items), then M2 (search folders, categories, rules, RTF,
   embedded messages, delegates), M3 is done on the server side (above) and needs the same live verification.
