# Kerberos sign-in for domain-joined PCs (HTTP Negotiate)

exmail answers `Authorization: Negotiate` with Kerberos the way IIS Windows authentication does for Exchange: a domain PC
presents a service ticket for `HTTP/<host>`, exmail opens it with the service account's key, finds the mailbox and answers
with the mutual-authentication token (`WWW-Authenticate: Negotiate <accept-completed + AP-REP>`). Nobody types a password. The
connection stays authenticated afterwards, as it does with NTLM. Outlook, EWS, Autodiscover and OWA's Windows-authenticated
paths use it. **Domain PCs need none of the Outlook modern-auth registry keys of `authentik.md` for this**; leave
`OAuth2ClientProfileEnabled` off for these PCs (or the Bearer offer wins, see `authentik.md`).

Off unless `[kerberos]` is configured: `Negotiate` then carries NTLM only. NTLM inside Negotiate keeps working with it on
(a PC without a ticket falls back to NTLM as before). PCs outside the domain: [outlook-app-passwords.md](outlook-app-passwords.md).

## In AD (once)

1. A service account, e.g. `svc-exmail`, with both SPNs (the names clients use; add `autodiscover` too):
   ```
   setspn -S HTTP/exmail.example.com    DOMAIN\svc-exmail
   setspn -S HTTP/autodiscover.example.com DOMAIN\svc-exmail
   ```
2. Enable AES on it. exmail opens AES128/AES256-CTS-HMAC-SHA1-96 tickets only; without this the DC issues RC4 tickets
   (`klist` shows `RSADSI RC4-HMAC(NT)`) and the sign-in falls back to NTLM:
   ```
   Set-ADUser svc-exmail -KerberosEncryptionType AES128,AES256
   ```
3. The keytab: run `ktpass` **once**, for the mail host. All SPNs of the account share the account's key, and exmail picks
   the key by key version and encryption type, not by service name, so the same keytab opens tickets for
   `HTTP/autodiscover...` too. Do not run `ktpass` a second time for another SPN: each run resets the password, raises the
   key version and changes the account's UPN, which the AES key salt is derived from, so the first entries stop working.
   ```
   ktpass /princ HTTP/exmail.example.com@AD.EXAMPLE.COM /mapuser DOMAIN\svc-exmail /pass * /crypto All /ptype KRB5_NT_PRINCIPAL /out exmail.keytab
   ```
   `ktpass` (default `/mapop set`) replaces the account's SPN list with the one principal, so add the autodiscover SPN
   **after** it and check both are there:
   ```
   setspn -S HTTP/autodiscover.example.com DOMAIN\svc-exmail
   setspn -L DOMAIN\svc-exmail
   ```
   Copy it to the server, readable by the `exmail` user only (it holds the service key).

## In exmail.toml

```toml
[kerberos]
keytab = "/opt/exmail/exmail.keytab"
realm = "AD.EXAMPLE.COM"
# service_principals = ["HTTP/exmail.example.com", "HTTP/autodiscover.example.com"]
```

`service_principals` defaults to `HTTP/<hostname>` and `HTTP/autodiscover.<domain>` for each accepted domain. A ticket for
any other service name is refused. The keytab is read when first needed and again when the file changes (the replay cache
starts over then). The server clock must be within 5 minutes of the domain's.

## Which mailbox

The ticket names `user@AD.EXAMPLE.COM`. `user` is the AD logon name (`sAMAccountName`), and the mailbox is the one of the AD user
who has it, as the AD sync last read it (`[ldap.sync]`). For a mailbox whose logon name the sync has not read, `user` must be
the primary address: `user@ad.example.com` when that domain is an accepted domain, else `user@<first accepted domain>`. An
alias never matches, nor does the address of a mailbox that belongs to another AD user: `jsmith` can be one person's logon name
and another's address. So **a user whose logon name is not the local part of the primary address needs the AD sync**. After an
upgrade from a version that did not store the logon name, such a user can sign in with Kerberos again after the next sync
(`exmail directory sync` does it at once). A logon name that several synchronised users have (more than one domain) is refused.
A name with no mailbox, a service or machine principal (`HTTP/...`, `PC1$`) and a
kind of mailbox that cannot log on (shared, room, equipment) get the normal 401. A disabled AD account cannot obtain a
ticket from the DC, so there is nothing to check here.

## Policy

- Kerberos counts as Windows authentication: the authentication policy's BlockLegacyAuth check treats it like NTLM and Basic.
- **Federated mailboxes (Authentik) may use Kerberos.** It proves an AD logon and no password crosses the wire; their own
  password and app-password rules are unchanged.
- Cross-realm tickets are refused; the client's realm must be the configured one.

## What is checked, what is not

Checked, as RFC 4120 `krb_rd_req`: ticket version, realm, service name, the service key by key version and encryption type,
INVALID flag, ticket start/end (5 minutes of skew), authenticator decrypted with the session key, client name equal in ticket
and authenticator, authenticator time within 5 minutes, replay cache (in memory, 100000 entries, cleared on restart).

Not done: the PAC is not read or verified (Exchange finds the user by the SID in it; exmail by name, so a logon name moved to another user in AD counts from the next sync); RC4-HMAC and DES keys;
channel bindings; per-message GSS protection (HTTP Negotiate does not use it). Key material and tickets are never logged;
refusals are logged at info level with the reason.
