# Active Directory login (admin guide)

exmail can check mailbox passwords against Active Directory instead of storing them. Every mailbox has an
authentication source, `ldap` (AD) or `local` (Argon2 hash in the mailbox database), and you can switch any mailbox
between them at any time. This is meant for migrating off Exchange 2016: users keep their AD passwords now, and
get local passwords later when AD is retired.

How a login is checked (source `ldap`): exmail connects to a domain controller over TLS and performs an LDAP simple
bind as that user with the password the client sent. AD answers success or failure; exmail never stores the
password. Because AD does the checking, AD password changes, lockouts, disabled and expired accounts, and logon
hours apply to IMAP, POP, SMTP, EWS, ActiveSync and Autodiscover alike.

## Configuration

`[ldap]` in `exmail.toml`. Without it every mailbox is local and nothing changes.

| Option | Meaning |
|---|---|
| `urls` | Domain controllers, tried in order (failover). `ldaps://dc1.contoso.com` is TLS from the first byte (port 636). `ldap://dc1.contoso.com` uses **StartTLS, required**. Use DNS names: the certificate must match them. |
| `gc_urls` | Global catalog servers for `[ldap.sync]` (users moved to another domain of the forest). Default: the hosts of `urls` on port 3268 (`ldap://`) or 3269 (`ldaps://`). |
| `ca_file` | PEM file with the CA that issued the DCs' certificates (the enterprise CA's root). When set, only these CAs are trusted. Default: the operating system's trust store. |
| `login_template` | Direct bind: the name to bind as. `{user}` is the local part of the mailbox's primary address, `{address}` the whole address. `{user}@contoso.com` (UPN), `CONTOSO\\{user}`, or `{address}` (when mail = UPN). |
| `bind_dn`, `bind_password_file`, `base_dn`, `filter` | Search then bind (instead of `login_template`): see below. |
| `default_auth` | `local` (default) or `ldap`: the source for mailboxes without their own setting. |
| `cache_ttl_secs` | How long a verified AD login is remembered (default 600, `0` = ask AD every time). |
| `connect_timeout_secs`, `timeout_secs` | Per connection / per LDAP operation (default 5 / 10). |
| `search_pool_size` | Idle service-account connections kept for searches (default 2). |
| `insecure_skip_verify`, `allow_plaintext` | Labs only, see "Security notes". |

The identity to bind as always comes from the mailbox (its primary address or the explicit `--login`), never from
what the client typed, so the alias or `DOMAIN\name` a user logs in with cannot be used to reach someone else's
mailbox with a different AD password.

### Example 1: LDAPS, direct bind (simplest)

Works when users' UPNs are `<local part of the mailbox address>@<domain>`:

```toml
[ldap]
urls = ["ldaps://dc1.contoso.com", "ldaps://dc2.contoso.com"]
ca_file = "/etc/exmail/contoso-ca.pem"
login_template = "{user}@contoso.com"      # or "CONTOSO\\{user}", or "{address}"
default_auth = "ldap"                      # new and migrated mailboxes use AD unless set otherwise
```

### Example 2: search then bind

For when the mailbox address does not follow the login name. A read-only service account looks the user up, then
exmail binds as the DN it found with the user's password:

```toml
[ldap]
urls = ["ldaps://dc1.contoso.com"]
ca_file = "/etc/exmail/contoso-ca.pem"
bind_dn = "CN=svc-exmail,OU=Service Accounts,DC=contoso,DC=com"
bind_password_file = "/etc/exmail/ldap-bind.pw"        # first line = password; chmod 600, owned by the exmail user
base_dn = "DC=contoso,DC=com"
# Default filter ({address} = primary address, {user} = its local part; both are LDAP-escaped):
# filter = "(&(objectClass=user)(objectCategory=person)(|(mail={address})(userPrincipalName={address})(proxyAddresses=smtp:{address})(sAMAccountName={user})))"
```

The filter must match exactly one user; none or several refuse the login (and are logged). The service account
needs no rights beyond reading user objects; do not use a privileged account. Search connections are pooled.
If the service account cannot bind (expired password, locked), users get a temporary failure, not "wrong password".

## Per mailbox

```sh
exmail user list                                   # address, name, aliases, source ("ldap", "local (default)", ...)
exmail user auth bob@example.com ldap              # passwords checked in AD
exmail user auth bob@example.com ldap --login 'CN=Bob Smith,OU=Staff,DC=contoso,DC=com'   # explicit AD name (DN or UPN)
exmail user auth bob@example.com local             # local password (refused if the mailbox has none: run `user passwd` first)
exmail user test-login bob@example.com             # prompts for a password; reports the source and, if refused, the reason
```

The setting is stored as the account setting `auth` = `{"source":"ldap","ldap_login":"..."}` and takes effect
immediately in a running server (except for logins already cached, see below). A local password set earlier is kept
while the mailbox is on `ldap`, so you can switch back and forth.

`test-login` bypasses the cache and shows the specific reason AD gave: invalid credentials, account disabled (533),
locked out (775), password expired (532), must change password (773), account expired (701), logon hours (530),
workstation restriction (531), unknown user (525), no/several search matches. Clients only ever see "wrong password"
for these; the reason is logged at INFO (`LDAP authentication refused`) without the password.

## What clients see when AD is down

If no domain controller can be reached, the TLS handshake fails, the service account cannot bind, or the DC
demands something exmail did not offer, the login is a temporary failure, not "wrong password":

| Protocol | Answer |
|---|---|
| SMTP AUTH | `454 4.7.0 Temporary authentication failure` |
| IMAP | `NO [UNAVAILABLE] ... temporary authentication failure` |
| POP3 | `-ERR [SYS/TEMP] Temporary authentication failure.` |
| HTTP (EWS, ActiveSync, Autodiscover, MAPI) | `503` with `Retry-After: 30` |

Failed DCs are tried last for 30 seconds. There is no fallback to a local password while AD is unreachable.
Mailboxes set to `local` are unaffected.

## Caching, password changes and lockouts

- A verified AD login is remembered for `cache_ttl_secs` (default 10 minutes), keyed by mailbox **and** source, so
  mail clients that log in on every request do not hit the domain controller each time. Only a hash of the password
  under a random per-process key is kept in memory.
- **An AD password change, lockout or disabling can take up to `cache_ttl_secs` to take effect for a client that
  keeps presenting the old password it already had accepted.** The new password works at once. Set
  `cache_ttl_secs = 0` to ask AD every time (more load, and clients that poll every minute generate a bind per poll).
- Switching a mailbox's source takes effect at once: cached AD logins are not used for a local mailbox and vice versa.
- A password that AD just refused as wrong is remembered for 60 seconds, so a phone retrying a stale password in a loop
  does not drive the account into AD lockout. A different password is always sent. Lockouts themselves are not
  remembered. (Only with `cache_ttl_secs > 0`.)
- Empty passwords, passwords with control characters and passwords over 512 characters are refused without contacting
  AD. This matters: an LDAP simple bind with a name and an empty password is an "unauthenticated bind" that many
  servers, including AD, answer with success.

## Retiring AD

1. For each mailbox: `exmail user passwd <address>` (user or admin chooses a password), then `exmail user auth <address> local`.
   Users who must keep their current password cannot be migrated: AD does not release password hashes to exmail.
2. Check with `exmail user list` that nothing is left on `ldap` (and that `default_auth` is not `ldap`).
3. Remove the `[ldap]` section. Mailboxes still set to `ldap` then get temporary failures, which is the visible
   sign that one was missed.

To go back to AD later: add `[ldap]` again and `exmail user auth <address> ldap`.

## Security notes

- **TLS is required.** `ldaps://` verifies the DC's certificate (name and chain) against `ca_file`/system roots;
  `ldap://` runs StartTLS and refuses to continue without it. Modern domain controllers also require signing or TLS
  for simple binds: a plain `ldap://` bind is answered with `strongerAuthRequired` (LDAP result 8) and exmail reports
  that as a temporary failure.
- `allow_plaintext = true` sends AD passwords in clear text and `insecure_skip_verify = true` accepts any certificate
  (a man in the middle captures every password). Both log a loud warning at startup. Never use them in production.
- A DC needs a server certificate for LDAPS/StartTLS: issue one from AD Certificate Services (enterprise CA, template
  *Domain Controller Authentication* or *Kerberos Authentication*), with the DC's FQDN as a DNS SAN and the Server
  Authentication EKU. DCs pick it up automatically from the Local Computer personal store. Put the CA's root
  certificate (PEM) in `ca_file`. Without an enterprise CA, a DC can use any certificate that meets those requirements.
  Once every client works over TLS you may enforce "LDAP server signing requirements: Require signing" on the DCs.
- The service account password lives in `bind_password_file`: mode 0600, owned by the exmail user; exmail reads it at
  startup and refuses to start if it is missing or empty. It is never logged.
- Passwords are sent to AD with an LDAP bind from the exmail host. Treat exmail as part of the AD trust boundary:
  anyone who can run code on it can read passwords of users logging in.
- Lockout policy: every wrong password sent to AD counts toward the lockout threshold. exmail limits failed logins
  per connection and does not resend a just-refused password for 60 seconds, but a user whose phone keeps a stale
  password will still be locked out as with Exchange. `test-login` attempts count too.

## Directory sync

Besides checking passwords, exmail can read distribution groups, their members and user attributes from AD
(`[ldap.sync]`). Exchange reads all of this straight from AD; exmail keeps its own copy and refreshes it from a
domain controller. It needs the **search then bind** settings of `[ldap]` (a read-only service account); it does
not combine with `login_template`.

```toml
[ldap]
urls = ["ldaps://dc1.contoso.com", "ldaps://dc2.contoso.com"]
ca_file = "/opt/exmail/tls/contoso-ca.pem"
bind_dn = "CN=svc-exmail,OU=Service,DC=contoso,DC=com"
bind_password_file = "/opt/exmail/ldap.pw"
base_dn = "DC=contoso,DC=com"

[ldap.sync]
enabled = true                 # the background job in the server; `exmail directory sync` works regardless
interval_secs = 900            # at least 60
# base_dn = "OU=Staff,DC=contoso,DC=com"     # default: [ldap] base_dn
# user_filter  = "(&(objectCategory=person)(objectClass=user))"
# group_filter = "(&(objectClass=group)(mail=*))"   # with sync_security_groups: "(objectClass=group)"
create_mailboxes = "off"       # "off" (default), "all", or "group:CN=Mailbox users,OU=Groups,DC=contoso,DC=com"
sync_security_groups = false   # also groups without a mail address
adopt_existing = true          # take over existing mailboxes with the same address as an AD user
page_size = 500                # entries per page of the paged search (10..1000; AD allows 1000)

[ldap.sync.attribute_map]      # exmail attribute = LDAP attribute; "" drops a built-in entry
employee_number = "employeeNumber"
city = ""
```

Run it by hand, any time, also while the server runs:

```sh
exmail -c /opt/exmail/exmail.toml directory sync --dry-run    # prints what would change, writes nothing
exmail -c /opt/exmail/exmail.toml directory sync
```

The dry run also lists every mailbox AD gives forwarding, for a review before cutover (production Exchange keeps
mailbox forwarding in AD):

```text
mailboxes with forwarding in AD: 2
  alice@contoso.com: ForwardingAddress carol@contoso.com, DeliverToMailboxAndForward
  bob@contoso.com: ForwardingSmtpAddress smtp:bob@fabrikam.com [new mailbox] [local value kept: ForwardingSmtpAddress]
```

`(no exmail recipient yet, not set)` after a target means the `altRecipient` DN is not a synchronised recipient: the
forwarding is not set until it is.

### User photos (`thumbnailPhoto`)

The sync reads each synchronised user's `thumbnailPhoto` (a picture of at most 100 KB; anything else is ignored) and keeps
it as the directory photo of the mailbox, which Exchange serves after the mailbox's own photo (`ADPhotoHandler`; EWS
`GetUserPhoto`, OWA `GetPersonaPhoto` and `Get-UserPhoto` answer it, at every size, without an ETag). The rules are the
sync's own: a photo uploaded in exmail (`Set-UserPhoto`, OWA's photo upload; Exchange writes the 64x64 size to
`thumbnailPhoto` itself, exmail never writes to AD) is never replaced, a photo removed in AD removes the synced one, and a run
that fails or reads a value it cannot use changes nothing. `Remove-UserPhoto` removes the stored directory photo as well; the
next sync brings AD's back. The summary line `photos:` counts the photos added, changed, removed and left alone (pinned);
`--dry-run` reports the same numbers.

What is read and where it goes:

| AD | exmail |
|---|---|
| group with `mail` (distribution group, or mail-enabled security group); without `mail` only with `sync_security_groups` | static distribution group, source `ad` (`dir_group.ad_dn` = the group's DN) |
| `mail`, `proxyAddresses` (`SMTP:` primary, `smtp:` aliases; `x500:` values are kept as `x500_addresses`, not as SMTP addresses; so is the AD `legacyExchangeDN` of a user or group when it differs from the DN exmail derives, as a move does: `UpdateMovedMailbox` adds `X500:<old LegacyExchangeDN>`, once) | group address and aliases (an AD group's aliases are owned by AD); for users: aliases are added, never removed, the primary address does not move |
| `displayName`, `msExchHideFromAddressLists`, `msExchRequireAuthToSendTo`, `groupType` (bit 0x80000000 = security) | display name, hidden, "require sender authentication", distribution or security group |
| `objectClass=msExchDynamicDistributionList` with `msExchQueryFilter` (OPATH), `msExchDynamicDLBaseDN`; the same address, display name, hidden, `managedBy` / accept / reject lists and x500 values as a group | a dynamic group (source `ad`, filter = the OPATH text, container in the group attribute `recipient_container`). Mail to it goes to the recipients the filter selects below the container (subtree of `msExchDynamicDLBaseDN`; a recipient without an AD object is outside any container). Exchange expands with the LDAP form (`msExchDynamicDLFilter`); exmail has no LDAP evaluator and uses the OPATH form that Exchange stores next to it. A group without `msExchQueryFilter`, or with one exmail cannot parse, still syncs and expands to nothing (logged), as Exchange expands an empty or invalid filter to nothing (`ADDynamicGroup.CheckEmptyLdapRecipientFilter`, `ADDynamicGroupPagedReader`). Removed in AD: removed here. |
| `member` (DNs; large groups are read with `member;range=` slices) | group members with source `ad`; members that are groups stay nested groups |
| `managedBy`, `msExchCoManagedByLink` / `authOrig`, `dLMemSubmitPerms` / `unauthOrig`, `dLMemRejectPerms` (users and synchronised groups) | `ManagedBy` / accepted senders / rejected senders of an AD group. AD owns these lists as a whole (an edit made locally on an AD group is overwritten); an accept list of which no entry resolves is left as it is |
| `primaryGroupID` with the `objectSid` of the group | the user is a member of the group (AD does not list it in `member`) |
| `msExchRecipientTypeDetails` (4 shared, 16 room, 32 equipment; 1, 2, 8 regular mailbox) | mailbox kind of AD mailboxes; other values leave the kind alone |
| user attributes | `account_attr` with source `ad`: department, office (`physicalDeliveryOfficeName`), company, title, phone (`telephoneNumber`), mobile, manager (DN turned into the manager's address), city (`l`), country (`co`), state (`st`), postal code, street, fax, home phone, notes (`info`), first/last name (`givenName`/`sn`), initials, `CustomAttribute1..15` (`extensionAttribute1..15`), `ExtensionCustomAttribute1..5` (`msExchExtensionCustomAttribute1..5`). Dynamic distribution group filters (OPATH) work on them. |
| `objectGUID`, DN of a user | `account.ad_guid`, `account.ad_dn`, `source` = `ad` (the mailbox now follows AD: display name, hidden) |
| `altRecipient` (DN), `msExchGenericForwardingAddress` (`smtp:x@y`), `deliverAndRedirect` (`TRUE`) of a user whose mailbox follows AD | `ForwardingAddress`, `ForwardingSmtpAddress`, `DeliverToMailboxAndForward` of the mailbox (`Get-Mailbox`; mail delivery forwards on them). `altRecipient` is resolved like a group member to the synchronised user, contact or group it names; when it names nothing exmail has (yet), the stored ForwardingAddress stays as it is and the next run tries again (counted as "unresolved forwarding targets"). A `msExchGenericForwardingAddress` that is not an SMTP address is ignored (logged), as only an SMTP address can be a ForwardingSmtpAddress. Cleared in AD: cleared here. A value set locally (`Set-Mailbox -ForwardingAddress` ...) stays |
| `userAccountControl` of a user (bit 0x2 ACCOUNTDISABLE) | `account.ad_disabled`: while set, the mailbox's app passwords are refused like a wrong password (AD already refuses the user's own password and Kerberos). Re-enabled in AD: cleared at the next sync. A missing value leaves it as it was. The mailbox is not touched otherwise and keeps receiving mail. |
| `sAMAccountName` of a user | `sam_account_name`: the mailbox a Kerberos ticket opens (docs/kerberos.md) |
| `pwdLastSet` of a user | `pwd_last_set`: a new value ends the user's `/owa/`, `/ecp/` and `/mail/` sessions, at the first sync after the password change. Someone who signed in with the new password before that sync signs in once more |

Rules:

- **Only AD-owned objects change.** A group created by the sync (source `ad`) follows AD and is removed when it
  disappears from AD (a rename or move in AD is recognised by the group's address or name). Local groups, local
  members of an AD group (`Add-DistributionGroupMember` on it) and local group settings are never touched. A group
  whose name or address is already used by a local object is skipped and counted as a conflict.
- **Members are resolved by DN** (users, mail users and contacts of the search base) to the exmail mailbox or
  contact with the same primary address. A member without an exmail recipient is skipped (logged at debug) and
  counted as "unresolved"; the next run picks it up once the mailbox exists. Accounts, contacts and groups are never
  created for members.
- **Attributes: per value.** AD overwrites or clears only values with source `ad`. A value set by an administrator
  (`Set-User -Department ...`, source `local`) is pinned and counted as such.
- **Mailboxes.** `create_mailboxes = "off"` (default) never creates one. `all` creates a mailbox for each user whose
  primary address is in `domains` (kind user, password checked against AD, no local password); `group:<DN>` only
  for direct members of that group (`memberOf`).
- **A user deleted in AD** (no object with its `objectGUID` anywhere in the forest): the mailbox is disconnected, as
  `Disable-Mailbox` does, with a warning in the log. It is connected again by itself, with everything it had, if the
  same object comes back (AD recycle bin) within the database's `MailboxRetention` (30 days); after that it is
  destroyed, **held mailboxes included**. A user deleted and made again is a new user. Disabled, moved, renamed and
  filtered-out users keep their mailbox. Nothing is disconnected or destroyed when AD cannot be asked, or when most
  mailboxes look deleted at once. `exmail directory sync --dry-run` lists what a run would disconnect.
- **The global catalog** is asked about users their own domain no longer has: the hosts of `urls` on port 3268/3269,
  or `[ldap] gc_urls`. A forest of one domain does not need it. In a forest of several domains, open that port: without
  it no mailbox of such a user is disconnected or destroyed, and the log says so.
- **Not taken from AD:** permissions, booking policy, room attributes, folder ACLs, group owners (`ManagedBy`) and
  delivery restrictions (the directory does not record which entries came from AD). `primaryGroupID` membership
  ("Domain Users") is not expanded.
- **AD down, or a partial answer:** everything is read first and nothing is written unless the whole read succeeded
  (every search must end with LDAP success, entry and member counts are bounded). A failed run logs a warning,
  stores the error (`dir_meta` key `ad.sync.error`) and keeps the last synchronised state. If AD answers a group
  search with no groups at all while synchronised groups exist, they are kept (check `group_filter`).
- Writes go through the directory (`ex-store`), which publishes directory events so the caches of the running server
  refresh by themselves.

## Lab notes (contoso.com)

The lab domain controller is `DC1` (192.0.2.116; the Exchange server is 192.0.2.104). Findings when this was built:
ports 389, 636, 3268 and 3269 accept connections, but DC1 has **no LDAPS certificate** (no AD CS in the domain):
the TLS handshake on 636 is reset and StartTLS on 389 is answered with result 52 (unavailable). A plain
`ldap://` simple bind (`allow_plaintext`) is refused with result 8 (strongerAuthRequired, signing is required).
So a live bind needs a certificate on the DC first. To test the lab, create a self-signed one on DC1 (lab only,
not done by us):

```powershell
$c = New-SelfSignedCertificate -DnsName dc1.contoso.com -CertStoreLocation Cert:\LocalMachine\My `
     -KeyAlgorithm RSA -KeyLength 2048 -HashAlgorithm SHA256 -KeyUsage DigitalSignature,KeyEncipherment `
     -TextExtension @('2.5.29.37={text}1.3.6.1.5.5.7.3.1') -NotAfter (Get-Date).AddYears(2)
Export-Certificate -Cert $c -FilePath C:\dc1.cer      # then: openssl x509 -inform der -in dc1.cer -out dc1.pem
```

and configure `urls = ["ldaps://dc1.contoso.com"]` (the name must resolve and match) with `ca_file = "dc1.pem"`, or
use `insecure_skip_verify = true`. Remove the certificate afterwards. `tests/e2e/ad_login.py` runs the full flow
(IMAP/POP/SMTP/HTTP, switching local and ldap, AD down) against a built-in fake directory over verified LDAPS.

## Testing

- `cargo test -p ex-auth`: unit tests (config, name templates, AD error codes, empty-password guard, cache keys) and
  `tests/ldap_fake.rs`, which runs `authenticate` against an in-process fake LDAP server over plain TCP, LDAPS and StartTLS.
- `tests/ldap_sync.rs` (`cargo test -p ex-auth --test ldap_sync`): the directory sync against a fake LDAP server with
  filter evaluation, the paged results control and `member;range=` slices.
- `tests/e2e/.venv/bin/python tests/e2e/ad_login.py target/debug/exmail`: a real exmail process against a fake DC.
