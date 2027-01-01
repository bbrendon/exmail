# Administration: the Exchange Management Shell commands of exmail

`exmail <Cmdlet> [-Parameter value ...]` runs the command of the same name from the Exchange Management Shell of Exchange
Server 2016/2019 on this server's directory. Parameter names, parameter sets, mandatory parameters, defaults, validation,
error texts and the default output (table or list) follow the original; scripts written for the Exchange Management
Shell work with the same parameters. The commands read and write the store directly, also while the server runs (the
server sees changes within a moment).

`exmail user ...` stays for local logins (`user add`, `user passwd`, `user alias`, `user list`, `user auth`,
`user test-login`, `user app-password`); everything about recipients, permissions and calendar processing is a cmdlet. The former
`exmail admin ...` commands and the `exmail-admin` binary are gone.

App passwords and federated mailboxes (not an Exchange feature, see [authentik.md](authentik.md)):

```sh
exmail -c exmail.toml user app-password add <mailbox> <label> [--protocols activesync,ews,imap,pop,smtp,mapi,autodiscover,owa]
exmail -c exmail.toml user app-password list <mailbox>
exmail -c exmail.toml user app-password revoke <mailbox> <id>
exmail -c exmail.toml user auth <mailbox> federated [--allow-main-password smtp,...]   # or: local | ldap
```

Run them as the service user, like the other commands:

```sh
X="runuser -u exmail -- exmail --config /etc/exmail/exmail.toml"
$X New-Mailbox -Shared -Name Help
$X Add-MailboxPermission Help -User alice -AccessRights FullAccess
$X Add-ADPermission Help -User alice -ExtendedRights Send-As
$X Get-Command                       # the commands
```

## Arguments

* `-Parameter value`, `-Switch`, `-Switch:$false`, `-Flag:$true`/`$false`/`1`/`0`, parameter names may be abbreviated
  while unambiguous, the first positional parameter of a command is its `Identity` (or `Name`).
* Lists are comma separated (`-Members alice,bob`); multi-valued properties also take `$null` and
  `@{Add='a','b'; Remove='c'}`. Quote `$` and `@{...}` for your shell: `-AutoMapping:'$false'`.
* `-ResultSize <n>|Unlimited` (default 1000 for the `Get-` commands; a warning says when the list was cut).
* `-WhatIf`, `-Confirm`, `-ErrorAction`, `-Verbose`, `-Debug`, `-DomainController` are accepted. There is no prompting.
* Output is the default view of the cmdlet. Not in Exchange, instead of a pipe to `Format-List`/`Format-Table`: add
  `--fl [Prop,Prop]` or `--ft [Prop,Prop]` (`exmail Get-Mailbox help --fl`).
* Errors go to stderr with the text Exchange shows; the exit status is 1. Warnings (`WARNING: ...`) go to stderr.
* Identities: name, alias, primary or secondary SMTP address, `domain/Users/Name`, `DOMAIN\alias`. A name that several
  recipients match is an error, like in Exchange. Folders: `alias:\Calendar`, public folders `\Company\Sales`.
* New recipients without `-PrimarySmtpAddress` get `alias@<first accepted domain>` (lower case); when taken, a number is
  appended starting with 2 (`alias2@`, `alias3@`), like the e-mail address policy does.

## Commands

| Area | Commands |
| --- | --- |
| Mailboxes | `New-Mailbox` (regular with `-UserPrincipalName`/`-Password`, `-Shared`, `-Room`, `-Equipment`), `Set-Mailbox`, `Get-Mailbox`, `Remove-Mailbox` |
| People | `Get-User`, `Set-User`, `Set-Contact`, `Get-Recipient` (`-Filter`, `-RecipientPreviewFilter`, `-RecipientType`, `-RecipientTypeDetails`, `-Anr`) |
| Contacts | `New/Set/Get/Remove-MailContact`, `New/Set/Get/Remove-MailUser` |
| Groups | `New/Set/Get/Remove-DistributionGroup` (`-Type Security`, `-RoomList`), `Add/Remove-DistributionGroupMember`, `Get-DistributionGroupMember` |
| Dynamic groups | `New/Set/Get/Remove-DynamicDistributionGroup` (`-RecipientFilter` or `-IncludedRecipients` with `-Conditional*`) |
| Permissions | `Add/Remove/Get-MailboxPermission`, `Add/Remove/Get-ADPermission` (`-ExtendedRights Send-As` on mailboxes and groups), `Set-Mailbox -GrantSendOnBehalfTo`, `Add/Set/Remove/Get-MailboxFolderPermission` |
| Quotas | `Set-Mailbox -UseDatabaseQuotaDefaults -IssueWarningQuota -ProhibitSendQuota -ProhibitSendReceiveQuota -RecoverableItemsQuota -RecoverableItemsWarningQuota -UseDatabaseRetentionDefaults -RetainDeletedItemsFor -SingleItemRecoveryEnabled`, `Get-MailboxStatistics`, `Get-MailboxFolderStatistics -FolderScope RecoverableItems`, `Get-MailboxDatabase`, `Set-MailboxDatabase` (database quota and retention defaults) |
| Calendar | `Set/Get-CalendarProcessing` (every parameter of Exchange 2019 except the ones named below), `Set/Get-MailboxJunkEmailConfiguration` |
| Inbox rules | `Get/New/Set/Remove/Enable/Disable-InboxRule` on the server-side rules every client shares (`-Mailbox` or `-Identity <mailbox>\<rule number or name>`). `New-InboxRule -Name`, conditions `-From -SentTo -SubjectContainsWords -BodyContainsWords -SubjectOrBodyContainsWords -FromAddressContainsWords -HeaderContainsWords -MyNameInToBox -MyNameInCcBox -MyNameInToOrCcBox -MyNameNotInToBox -SentOnlyToMe -HasAttachment -WithImportance -WithSensitivity -WithinSizeRangeMinimum/Maximum` (each with an `ExceptIf` twin), actions `-MoveToFolder -CopyToFolder -DeleteMessage -MarkAsRead -MarkImportance -ApplyCategory -ForwardTo -RedirectTo -ForwardAsAttachmentTo -StopProcessingRules`, `-Priority`. Folders as `mailbox:\Folder\Sub`. `Get-InboxRule` shows `Name Enabled Priority RuleIdentity` (`Format-List` has Exchange's `Description` text). A mailbox whose Outlook rule blob (rules Outlook turned off) exists needs `-Force` or `-AlwaysDeleteOutlookRulesBlob`, because saving deletes the blob (a shell has no prompt). Rules in Outlook's form that EWS cannot show (`SupportedByTask` False) can be enabled, disabled and removed, not changed |
| Mail flow rules | `Get/New/Set/Remove/Enable/Disable-TransportRule`. Conditions (and the `ExceptIf` form of each): `-From`, `-SentTo`, `-FromScope`, `-SentToScope`, `-FromMemberOf`, `-SentToMemberOf`, `-SubjectContainsWords`, `-SubjectOrBodyContainsWords`, `-SubjectMatchesPatterns`, `-SubjectOrBodyMatchesPatterns`, `-HeaderContainsMessageHeader/-HeaderContainsWords`, `-HeaderMatchesMessageHeader/-HeaderMatchesPatterns`, `-FromAddress...`, `-RecipientAddress...`, `-AnyOfRecipientAddress...`, `-SenderDomainIs`, `-RecipientDomainIs`, `-AttachmentNameMatchesPatterns`, `-AttachmentExtensionMatchesWords`, `-SCLOver`, `-MessageSizeOver`, `-AttachmentSizeOver`, `-WithImportance`. Actions: `-PrependSubject`, `-ApplyHtmlDisclaimerText/-Location/-FallbackAction`, `-SetSCL`, `-SetHeaderName/-SetHeaderValue`, `-RemoveHeader`, `-AddToRecipients`, `-CopyTo`, `-BlindCopyTo`, `-RedirectMessageTo`, `-RejectMessageReasonText/-RejectMessageEnhancedStatusCode`, `-DeleteMessage`, `-StopRuleProcessing`. `-Priority` is the position (0 first), `-Mode Enforce|Audit|AuditAndNotify` (Audit changes nothing), `-ActivationDate`, `-ExpiryDate`, `-Comments`, `-Enabled`. Delete and Reject must be the only action. The rules run in the categorizer on every message that is not a delivery report, once, in order; a rule with recipient conditions changes the copy of the matching recipients only |
| Outbound mail | `New/Set/Get/Remove-SendConnector` (`-AddressSpaces`, `-SmartHosts`, `-Port`, `-SmartHostAuthMechanism`, `-AuthenticationCredential user:password`, `-RequireTLS`, `-DNSRoutingEnabled`, `-MaxMessageSize`, `-Enabled`). Without a Send connector outbound mail waits in the Unreachable queue. Example: `exmail New-SendConnector -Name Gateway -AddressSpaces '*' -SmartHosts 198.51.100.13 -Port 26` |
| DKIM signatures | `New-DkimSigningConfig <domain> <enabled>` (`-HeaderCanonicalization`, `-BodyCanonicalization Relaxed\|Simple`, `-KeySize 2048`, `-AdminDisplayName`), `Get-DkimSigningConfig`, `Set-DkimSigningConfig` (`-Enabled`, the canonicalizations, `-AdminDisplayName`), `Rotate-DkimSigningConfig` (`-Force`, only here: replaces a waiting or missing key). Cmdlets of Exchange Online; Exchange Server has no DKIM. Setting up, changing keys and the differences: `docs/dkim.md` |
| DMARC checks | `Get-AntiPhishPolicy`, `Set-AntiPhishPolicy 'AntiPhish Default'` (`-Enabled`, `-HonorDmarcPolicy`, `-DmarcQuarantineAction MoveToJmf`, `-DmarcRejectAction MoveToJmf\|Reject`, `-AdminDisplayName`). SPF, DKIM and DMARC of incoming mail, off by default. Cmdlets of Exchange Online; Exchange Server has no DMARC. The advised order and the differences: `docs/dmarc.md` |
| Certificates | `Get-ExchangeCertificate` (`-Identity [<server>\]<thumbprint>`, `-Thumbprint`, `-DomainName`, `-Server`). `New-ExchangeCertificate -Acme [-Force]` has the server request a certificate from Let's Encrypt or another ACME CA now; the self-signed certificates and requests (CSR) of Exchange are not made. `Get-AcmeConfig`, `Set-AcmeConfig` (`-Enabled`, `-AcceptTermsOfService`, `-ContactEmail`, `-DomainName`, `-DirectoryUrl`, `-HttpListen`, `-RootCertificateFile`, `-Force`) have the settings for that; Exchange has no ACME, so these two cmdlets and `-Acme` are exmail's own. See `docs/acme.md` |
| Queues | `Get-Queue`, `Get-Message` (`-Queue`, `-Filter`), `Retry-Queue`, `Suspend/Resume/Remove-Message` (`-WithNDR`); the running server picks up changes within 30 seconds |
| Message tracking | `Get-MessageTrackingLog` (`-Sender`, `-Recipients`, `-MessageSubject`, `-EventId`, `-Source`, `-MessageId`, `-Start`, `-End`, `-ResultSize`); files `MSGTRKyyyymmdd-n.LOG` in `<data_dir>/TransportRoles/Logs/MessageTracking`, 30 days, 10 MB per file, 1000 MB in total |
| ActiveSync devices | `Get-MobileDevice` (`-Mailbox`, `-Identity`, `-Filter`, `-SortBy`, `-ResultSize`, `-ActiveSync`), `Get-MobileDeviceStatistics` (`-Mailbox` or `-Identity`; `-ShowRecoveryPassword`), `Clear-MobileDevice` (remote wipe; `-AccountOnly`, `-Cancel`, `-NotificationEmailAddresses`), `Remove-MobileDevice`. Device identity: `domain/Users/mailbox/ExchangeActiveSyncDevices/<DeviceType>§<DeviceId>` (what `Get-MobileDevice` prints), `mailbox\ExchangeActiveSyncDevices\<DeviceType>§<DeviceId>`, the GUID, or the bare `<DeviceType>§<DeviceId>`. See "Remote wipe" below |
| Retention (MRM) | `New/Set/Get/Remove-RetentionPolicyTag` (`-Type`, `-RetentionEnabled`, `-RetentionAction DeleteAndAllowRecovery\|PermanentlyDelete\|MoveToArchive\|MarkAsPastRetentionLimit`, `-AgeLimitForRetention`, `-MessageClass * \| VoiceMail`, `-Comment`, `-LocalizedComment`, `-LocalizedRetentionPolicyTagName`, `-MustDisplayCommentEnabled`, `-RetentionId`, `-SystemTag`; `Get-` also `-IncludeSystemTags`, `-Types`, `-Mailbox`), `New/Set/Get/Remove-RetentionPolicy` (`-RetentionPolicyTagLinks`, `-IsDefault`, `-IsDefaultArbitrationMailbox`), `Set-Mailbox -RetentionPolicy <name>\|$null`, `Start-ManagedFolderAssistant <mailbox>`. A new organization has Exchange's default tags and the policies `Default MRM Policy` and `ArbitrationMailbox`; mailboxes have no policy until one is assigned. The Managed Folder Assistant (once a day for each mailbox with a policy, and at once on `Start-ManagedFolderAssistant`) writes the `MRM` configuration the clients read (EWS and OWA `GetUserRetentionPolicyTags`), stamps the retention properties on folders and items and applies the Delete actions: `DeleteAndAllowRecovery` moves expired items to Recoverable Items, `PermanentlyDelete` destroys them (a mailbox under `-LitigationHoldEnabled` keeps them in Recoverable Items). With an In-Place Archive (below), the default archive tag (a type All tag with `MoveToArchive`, the `Default 2 year move to archive` of `Default MRM Policy`) moves items older than its age to the archive; personal archive tags are listed but not stamped on items |
| In-Place Archive | `Enable-Mailbox <mailbox> -Archive [-ArchiveName <name>] [-ArchiveGuid <guid>]`, `Disable-Mailbox <mailbox> -Archive`, `Set-Mailbox -ArchiveName\|-ArchiveQuota\|-ArchiveWarningQuota`, `Get-Mailbox` (`ArchiveGuid`, `ArchiveName`, `ArchiveDatabase`, `ArchiveQuota`, `ArchiveWarningQuota`, `ArchiveStatus`, `ArchiveState`), `Get-MailboxStatistics <mailbox> -Archive`. The archive is a second mailbox of the same user in the same database (its own folder tree and GUID). Autodiscover lists it (`AlternativeMailbox` Type Archive), Outlook opens it over MAPI over HTTP (logon DN `<legacyDN>/guid=<ArchiveGuid>`), EWS reaches it with `archivemsgfolderroot`, `archiveinbox` and the other `archive*` distinguished folders, and OWA's folder tree shows it. `Enable-Mailbox -Archive` also assigns `Default MRM Policy` to a mailbox without a retention policy. `Disable-Mailbox -Archive` keeps the archive's data; enabling again reconnects it (same GUID). `Remove-Mailbox` removes the archive. Not done: auto-expanding archives, remote (cloud) archives, `-ArchiveDatabase` (one database) |
| Public folders | `New/Get/Remove-PublicFolder`, `Enable/Disable/Get-MailPublicFolder`, `Add/Remove/Get-PublicFolderClientPermission`, `Get-PublicFolderStatistics`; `New-Mailbox -PublicFolder` / `Get-Mailbox -PublicFolder` for the public folder mailbox |

## Behaviour worth knowing

* **Recipient types.** A shared, room or equipment mailbox has `RecipientType UserMailbox` and the matching
  `RecipientTypeDetails`; a room list is a `MailUniversalDistributionGroup` with details `RoomList`.
* **Groups.** `ManagedBy`, `MemberJoinRestriction` (default `Closed`), `MemberDepartRestriction` (`Open`; `Closed` for a
  security group), `RequireSenderAuthenticationEnabled` (default true), `ReportToOriginatorEnabled`,
  `ReportToManagerEnabled`, `SendOofMessageToOriginatorEnabled`, `HiddenFromAddressListsEnabled`,
  `AcceptMessagesOnlyFrom`/`...DLMembers`/`...SendersOrMembers` and the `RejectMessagesFrom...` ones. A security group
  must be `Closed`/`ApprovalRequired` to join and `Closed` to leave. A room list created with `-ManagedBy` accepts
  messages from its managers only. Delivery checks, in Exchange's order: sender authentication, rejected senders
  (5.7.121), accepted senders, rejected group members (5.7.122), then refuse (5.7.124) when an accept list exists and
  the sender is not on it.
* **Dynamic groups.** The filter is OPATH (`-eq -ne -gt -lt -ge -le -like -notlike`, `-and -or -not`, `$null`, no
  `-match`). It is stored the way Exchange stores it, with the system mailbox exclusions appended, and shown by
  `Get-DynamicDistributionGroup | fl RecipientFilter`. Parse errors have Exchange's texts. Dynamic groups created
  before this version with the old filter language do not parse and expand to nobody: recreate them.
* **Mailbox permissions.** `FullAccess` (with `-AutoMapping`), `-Deny` (a deny wins over every allow, also through a
  group), the other `MailboxRights` are stored and listed. Send As is `Add-ADPermission -ExtendedRights Send-As`
  (user or security group as the trustee, on a mailbox or a group address); `Add-MailboxPermission -AccessRights SendAs`
  is refused as in Exchange. Duplicate and missing entries are warnings.
* **Folder permissions.** Roles (`Owner` ... `LimitedDetails`) and single rights (`ReadItems`, `CreateItems`, ...),
  combined with commas. `Default` and `Anonymous` are always listed; a Calendar without a `Default` entry shows
  `AvailabilityOnly`.
* **Calendar processing.** Stored as the same settings and defaults as `ex_cal::booking::CalendarConfiguration`
  (`AutomateProcessing AutoUpdate`, window 180 days, 1440 minutes, ...). As in Exchange, a new room or equipment
  mailbox also starts with `AutoUpdate`: it does not book itself until you turn on resource booking:

  ```
  exmail Set-CalendarProcessing -Identity room1 -AutomateProcessing AutoAccept
  ```

  With `AutoAccept`, the room accepts or declines invitations by its booking rules and deletes mail that is not a
  meeting message (`DeleteNonCalendarItems`). `-ResourceDelegates` needs a room or equipment mailbox.
* **Public folders.** A new folder gives `Default` the `Author` role and `Anonymous` none, like Exchange.

## Remote wipe of a phone

`exmail Get-MobileDeviceStatistics -Mailbox alice` lists the phones of a mailbox with `Status` (`DeviceOk`,
`DeviceWipePending`, `DeviceWipeSucceeded`, `AccountOnlyDeviceWipePending`, `AccountOnlyDeviceWipeSucceeded`,
`DeviceBlocked`), the sync times, the wipe times (`DeviceWipeRequestTime`, `DeviceWipeSentTime`, `DeviceWipeAckTime`) and
the protocol version. A lost phone: `exmail Clear-MobileDevice 'alice@example.com\ExchangeActiveSyncDevices\iPhone§ABC123'`.

* The phone is refused on every command except Provision from then on (HTTP 403, or 449 when it sends a
  policy key; Status 140 `RemoteWipeRequested` in the body from 14.0). Its next Provision answers with `<RemoteWipe/>`
  (`DeviceWipeSentTime` is set); the phone acknowledges with `RemoteWipe/Status 1` (`DeviceWipeAckTime`, `Status`
  `DeviceWipeSucceeded`). The owner and the `-NotificationEmailAddresses` get the "Remote Device Wipe Confirmation" mail.
* `-Cancel` works until the phone was sent the wipe (`The wipe can't be canceled on the device: ...` after that).
* `-AccountOnly` (removes only the Exchange account, `AccountOnlyRemoteWipe`) needs a phone that last spoke protocol 16.1.
  The two kinds of wipe exclude each other while one is pending.
* A wiped phone stays refused until `Remove-MobileDevice` deletes the partnership; its next request then starts over
  (DeviceNotProvisioned, a fresh Provision). `Remove-MobileDevice` is also how a phone that was not wiped is forgotten.
* A phone that waits in a Ping (or a hanging Sync) is released by `Clear-MobileDevice` and `Remove-MobileDevice` within about
  3 seconds, even when the cmdlet runs from the command line while the server is running: the Ping answers Status 7, the
  phone does a FolderSync, is refused (Status 140) and provisions, and Provision hands out the wipe. `-Cancel` does not
  wake anything. `DeviceBlocked` is a phone that cannot wipe (protocol older than 14.0 that never
  provisioned): it is refused but nothing is wiped.
* `Get-MobileDevice -Filter` knows the text properties (`DeviceId`, `DeviceType`, `DeviceModel`, `DeviceOS`,
  `DeviceUserAgent`, `FriendlyName`, `UserDisplayName`, `ClientVersion`, ...), not `FirstSyncTime`. The device access rules
  (`ActiveSyncAllowedDeviceIDs`, `ActiveSyncBlockedDeviceIDs`) do not exist in this server; every device is `Allowed` / `Global`.

## Accepted domains

The accepted domains (`Get-/New-/Set-/Remove-AcceptedDomain`) are the one list every part of mail flow reads: SMTP (which recipients are taken, which senders are internal), the report and journal addresses, the default domain that completes a bare login, EWS, OWA, MAPI and Autodiscover.

- **`domains` in `exmail.toml` is the seed.** A store that has no list yet is seeded from it when the server (or any `exmail` command) starts: every domain Authoritative, address book enabled, the first the default (Exchange: `Install-DefaultAcceptedDomain` does the same for the first domain only when the list is empty). A domain added to the file later is merged in at the next start, so an existing `exmail.toml` keeps working unchanged. A domain that was removed with `Remove-AcceptedDomain` does not come back from the file. From then on the cmdlets (and ECP) are the place to change the list; deleting a name from the file does not remove it.
- A change made with the cmdlets takes effect at once, without a restart. A change made by another process (`exmail New-AcceptedDomain ...` on the command line while the server runs) is picked up within three seconds.
- **Authoritative**: mail for an address that has no recipient is refused at RCPT TO (`550 5.1.10 RESOLVER.ADR.RecipientNotFound`), or reported to the sender after DATA when `AddressBookEnabled` is off for the domain. **InternalRelay** and **ExternalRelay**: an address without a recipient is accepted and sent on through the send connectors; with `-AddressBookEnabled $true` on a relay domain the recipient is looked up first and refused when unknown. An address that has a mailbox, alias or group is always delivered locally.
- `-MatchSubDomains` and a name `*.contoso.com` accept the domain and all its sub-domains; `*` accepts every domain (not Authoritative, not default). The longest match wins.
- ExternalRelay domains are not "internal": senders in them are external for transport rules, auto-replies, moderation and journaling.
- The Windows realm names (NTLM, Kerberos) and the AD directory sync still read `domains` of the file: they are not mail domains.

## Not supported

Inbox rule conditions and actions the rule table has no form for are refused: `-FlaggedForAction`, `-MessageTypeMatches`, `-HasClassification`, `-FromSubscription`, `-RecipientAddressContainsWords`, `-ReceivedAfterDate`/`-ReceivedBeforeDate`, `-PinMessage`, system categories, `-SendTextMessageNotificationTo`, `-FromMessageId`; `Get-InboxRule -IncludeHidden -SweepRules` list the visible rules only.

Parameters the original has and this server does not model are not accepted (`A parameter cannot be found that matches
parameter name '...'`): moderation (`ModeratedBy`, `ModerationEnabled`, `BypassModerationFromSendersOrMembers`),
`RecipientContainer`/`OrganizationalUnit` (there are no OUs), `LdapRecipientFilter`, `ExtendedRights` other than
`Send-As`, `Remove-MailboxPermission -ClearAutoMapping`, `Get-MailboxPermission -Owner`, archive quotas, mailbox database creation and moves,
mailbox archives, litigation hold, `Get-Contact`/`Get-Group`, the arbitration mailbox that approval workflows
(`ApprovalRequired`) need (the settings are stored, no approval mail is sent). The passwords of `New-Mailbox` and
`Set-Mailbox -Password` are plain text arguments (Exchange asks for a `SecureString`); the login is the primary address.
`New-MailUser` takes the external address only. `Get-MailboxPermission` shows the owner (`NT AUTHORITY\SELF`) and the
grants made here, not the inherited Active Directory entries.

Mail flow rules do not have: moderation, notifications and incident reports (`-NotifySender`, `-GenerateIncidentReport`, `-GenerateNotification`), `-SetAuditSeverity`, routing to an outbound connector, the Active Directory predicates (manager, attributes, `-BetweenMemberOf`), `-MessageTypeMatches`, the content and attachment-content predicates, `-ExceptIf...` of the message classification, and `Get-TransportRule -Filter`; the parameters are not accepted. Message classifications, DLP policies, RMS templates and message encryption do not exist here: `-HasClassification`, `-ApplyClassification`, `-DlpPolicy`, `-ApplyRightsProtectionTemplate` and `-ApplyOME` answer with Exchange's not-found / not-licensed errors, and the Edge-only parameters (`-Quarantine`, `-Disconnect`, `-LogEventText`, `-SmtpRejectMessage...`) with the Hub Transport error. `-ExternalPartner` as a scope matches nothing (no partner domains).

## Follow-ups

* **Certificates page of the admin center** (servers, certificates: `CertMgmt/Certificates.aspx`). The page is among Microsoft's files, but
  exmail does not have the server side it calls, so the admin center shows no tab for it (`build_node` in
  `crates/ex-ecp/src/webforms/shell.rs`). To do: answer the requests of the page and its dialogs, compare them with a real Exchange, and
  then show the tab. Until then certificates are managed with the cmdlets only (`acme.md`).
* **Certificate cmdlets** the page needs and that do not exist yet: `Import-`, `Export-`, `Enable-` and `Remove-ExchangeCertificate`, and
  `New-ExchangeCertificate` without `-Acme` (a self-signed certificate or a request for a CA). `Enable-ExchangeCertificate` assigns a
  certificate to single services; exmail has one certificate for all of them, so that has to change first.

## ExchangeImpersonation for a service account (the CRM `cwsync`)

An EWS client sends `ExchangeImpersonation` to read and write other mailboxes. The caller needs the `ApplicationImpersonation`
role, as in Exchange (nobody has it by default, the `Organization Management` group holds it only as a delegating
assignment). One command grants it, no `FullAccess` on the mailboxes is needed:

```sh
$X New-ManagementRoleAssignment -Name CW_ApplicationImpersonation -Role ApplicationImpersonation -User cwsync
```

- `-SecurityGroup <group>` gives it to the members of a security group (distribution and dynamic groups give nothing).
- `-CustomRecipientWriteScope <scope>` limits it to the mailboxes of a scope made with
  `New-ManagementScope -Name Customers -RecipientRestrictionFilter "Department -eq 'Customers'"`;
  `-ExclusiveRecipientWriteScope` and `New-ManagementScope -Exclusive` work as in Exchange (a mailbox in an exclusive scope is
  reachable only through an assignment of that scope). `-RecipientRelativeWriteScope Self` is the caller only.
- A `-Delegating` assignment lets the assignee pass the role on and gives no impersonation right.
- `Get-ManagementRoleAssignment`, `Remove-ManagementRoleAssignment`, `Get-ManagementScope` and `Remove-ManagementScope` list
  and remove them. A removal or a change of the group membership counts from the next request (the directory view is
  refreshed within about two seconds).

`ConnectingSID` may carry `PrincipalName`, `SID`, `PrimarySmtpAddress` or `SmtpAddress` (the first one present wins).
