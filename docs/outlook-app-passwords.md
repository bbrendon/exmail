# Outlook on PCs outside the domain: app passwords

Domain-joined PCs sign Outlook in with the Windows logon (Kerberos, [kerberos.md](kerberos.md)). A PC that is **not**
joined to the domain (home PC, private laptop) has no Kerberos ticket, so Outlook asks for a password, and the AD
password does not work there:

- Outlook (MAPI, EWS, Autodiscover, OAB) signs in with NTLM. exmail checks AD passwords by an LDAP bind and has no NT
  hash for them, so an AD mailbox cannot use its AD password over NTLM.
- A federated mailbox (`exmail user auth <addr> federated`) refuses its own password everywhere.
- Outlook's modern-auth path (Authentik) is switched off on the Outlook virtual directories (`-OAuthAuthentication
  $false`); Outlook is not offered a Bearer sign-in.

An **app password** fixes this: a server-generated secret with its own NT hash, typed in Outlook's password box.
App passwords are not an Exchange feature (background: [authentik.md](authentik.md#app-passwords-for-phones)).

## Admin: create one per PC

```sh
exmail -c /opt/exmail/exmail.toml user app-password add anna@example.com "Anna home PC" --protocols autodiscover,ews,mapi
#   secret (shown once): dq5pc-bt3nq-r798m-v4rma-ht4j3-k3bx5
```

- `autodiscover,ews,mapi` is all Outlook needs (OAB downloads and RPC over HTTP count as `mapi`). Without `--protocols`
  the secret also works for ActiveSync, IMAP, POP and SMTP.
- One app password per PC, labelled with the PC, so one can be revoked without breaking the others.
- Hand the secret over by a safe channel (in person, phone). It cannot be shown again; a lost one is revoked and replaced.
- The mailbox does not need to be federated. For a federated mailbox an app password is the only way in from such a PC.

## User: add the account in Outlook

1. File → Add Account (or a new profile in Control Panel → Mail), enter the mail address, **Connect**.
2. Windows asks for a password ("Windows Security" / "Connecting to ..."). If it shows a different user name, choose
   **More choices → Use a different account**.
   - User name: the mail address (`anna@example.com`) or `EXAMPLE\anna`.
   - Password: the app password **in lower case**, exactly as shown, with or without the dashes. NTLM is
     case-sensitive here (Basic, IMAP, POP and SMTP are not).
   - Tick **Remember my credentials**, else Outlook asks again at every start.
3. Check: Ctrl + right-click on the Outlook tray icon → Connection Status: the Authn column shows **NTLM**.

The PC must reach `autodiscover.example.com` and `exmail.example.com` (both point at exmail after the switch). An
older profile that signed in through Authentik (Authn = Bearer) should be removed and the account added again;
the Authentik registry keys (`AuthTrustedDomains`, `EnableExchangeOnPremModernAuth`) can stay, they have no effect
while no Bearer sign-in is offered.

## Admin: list, revoke, offboarding

```sh
exmail -c /opt/exmail/exmail.toml user app-password list anna@example.com      # id, label, state, last use and address
exmail -c /opt/exmail/exmail.toml user app-password revoke anna@example.com 4  # takes effect at once
```

- An AD password change does not change app passwords; they keep working.
- **Disabling the AD account stops app passwords at the next AD sync** (`[ldap.sync] interval_secs`, default 15
  minutes; `exmail directory sync` does it at once). The sync reads `userAccountControl`; while ACCOUNTDISABLE is set,
  every app password of the mailbox is refused like a wrong password (Basic, NTLM, IMAP, POP, SMTP, OWA), logged at
  info as "app password refused: the AD account is disabled". Re-enabling the account in AD makes them work again
  after the next sync; nothing is revoked or deleted, and the mailbox keeps receiving mail. Until that sync runs they
  still work, so when someone leaves, revoking their app passwords is still the immediate way.
- `list` shows when and from which address each one was last used; an unused one can be revoked.

## Verified

2026-12-13 on the test server, NTLM with an app password limited to `autodiscover,ews,mapi` (test account testuser2,
federated, AD user): EWS, Autodiscover and MAPI (`/mapi/emsmdb`) signed in with the address and with `EXAMPLE\testuser2`,
the secret with and without dashes; a wrong secret and the same secret after `revoke` got 401. Not yet repeated with
a full Outlook profile on a non-domain PC since OAuth was switched off on the Outlook virtual directories.
