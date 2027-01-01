# exmail

An Exchange-compatible mail server for Linux, written in Rust.

exmail speaks the same protocols as Microsoft Exchange Server Subscription Edition (build 15.2.2562.57), so
Outlook, phones and other mail clients set themselves up and work as they would with Exchange: Autodiscover,
MAPI over HTTP (Outlook for Windows), ActiveSync (phones, Windows Mail), EWS (Outlook for Mac, Thunderbird, Evolution),
Outlook on the web, SMTP, IMAP and POP. Administration uses Exchange Management Shell cmdlets (`Get-Mailbox`,
`New-SendConnector`, ...). Everything runs in one process with a SQLite store; no Windows server is needed.

![Web mail: inbox with reading pane](docs/screenshots/mail.png)

## Web interfaces

exmail serves two browser clients and the Exchange admin center.

**`/mail/`: built-in web mail.** A modern client that ships with exmail (React and Fluent UI), with mail,
calendar, people and tasks. Enable it with `[webmail] enabled = true`.

| Calendar | People |
|---|---|
| ![Web mail calendar, week view](docs/screenshots/calendar.png) | ![Web mail contacts](docs/screenshots/people.png) |

**`/owa/`: Outlook on the web.** exmail implements the server side of Exchange's own OWA client (`service.svc`,
forms logon, notifications). The client files are Microsoft's and are not included: copy `V15\ClientAccess\Owa`
and `V15\FrontEnd\HttpProxy\owa\auth` (as `auth/`) from your own Exchange installation and set `[owa] client_dir`.

| Sign-in | Mail |
|---|---|
| ![Outlook on the web sign-in page](docs/screenshots/owa-logon.png) | ![Outlook on the web inbox](docs/screenshots/owa.png) |

**`/ecp/`: the Exchange admin center.** exmail implements the server side of Exchange's admin center and of the options
pages: recipients, permissions, mail flow, mobile devices, public folders and more. Its files are Microsoft's too and
are not included: copy them from your own Exchange installation and set `[ecp] client_dir` (which files:
`deploy/opt/exmail.toml.example`).
Parts of Exchange that exmail does not have, such as eDiscovery, auditing and database availability groups, are
missing there as well.

The screenshots show a local test server with made-up demo mailboxes.

## Features

- **Outlook for Windows** over MAPI over HTTP (EMSMDB and the NSPI address book), with cached mode, shared
  mailboxes, delegates, public folders and the offline address book.
- **ActiveSync** for iOS, Android and Windows Mail: mail, calendar, contacts, tasks, push (Ping), and remote wipe.
- **EWS** for Outlook for Mac, Thunderbird, Evolution and migration tools.
- **Calendar**: meetings, recurrence, time zones, free/busy, room and equipment mailboxes, meeting processing like
  Exchange's calendar assistant.
- **Transport**: SMTP receive and send connectors, the outbound queue, inbox rules, Exchange's anti-spam agents
  (Connection Filtering, Sender ID/SPF, Content Filter) and the Junk E-mail rule.
- **Beyond Exchange Server**, off by default: DKIM signatures on outgoing mail with the cmdlets of Exchange Online
  (`docs/dkim.md`), SPF, DKIM and DMARC checks of incoming mail, also with its cmdlets (`docs/dmarc.md`), and certificates
  from Let's Encrypt (`docs/acme.md`).
- **Directory**: local users (argon2) or Active Directory logon over LDAP, NTLM and Kerberos, groups, permissions,
  and OpenID Connect sign-in for the browser clients (`docs/authentik.md`).
- **Retention**: retention policies and tags, In-Place Archives, litigation hold, and deleted mailboxes kept for 30 days.
- **Migration** from an existing Exchange server over EWS, including public folders (`ex-migrate`, `docs/migration.md`).

## Build and run

Requires a recent stable Rust (edition 2024). The web mail bundle is built with Node.js; without it exmail embeds a
placeholder page at `/mail/`.

```sh
(cd webmail && npm ci && npm run build)        # optional: the /mail/ client
cargo build --release
cp config/exmail.example.toml exmail.toml      # edit hostname, domains, [tls]
./target/release/exmail -c exmail.toml user add bob@example.com --name "Bob Smith"
./target/release/exmail -c exmail.toml         # serve
```

Without a `[tls]` section exmail generates a self-signed certificate (testing only; phones and Outlook need a
trusted certificate for the host name). `Set-AcmeConfig` has it request one from Let's Encrypt (`docs/acme.md`).

Other admin commands: `user passwd <addr>`, `user alias <addr> <alias>`, `user list`, `user auth <addr> ldap|local`,
`user test-login <addr>`. Shared and resource mailboxes, groups, permissions, connectors and the rest are managed
with Exchange Management Shell cmdlets: `exmail -c exmail.toml New-Mailbox -Shared -Name Help`,
`exmail -c exmail.toml Get-Recipient` (`docs/admin.md`).

## Active Directory login

Mailboxes can keep their AD passwords. With an `[ldap]` section, passwords of mailboxes set to `ldap` are checked by
binding to a domain controller (LDAPS or StartTLS), so AD password changes, lockouts and disabled accounts apply.

```toml
[ldap]
urls = ["ldaps://dc1.contoso.com", "ldaps://dc2.contoso.com"]   # failover, in order
ca_file = "/etc/exmail/contoso-ca.pem"
login_template = "{user}@contoso.com"        # or search then bind with bind_dn / bind_password_file / base_dn
```

```sh
exmail user auth bob@example.com ldap            # check bob's password in AD
exmail user test-login bob@example.com           # says which source accepted the password, or why it refused
```

An unreachable domain controller gives clients a retryable error (SMTP 454, IMAP `NO [UNAVAILABLE]`, HTTP 503), never
"wrong password". Full guide: `docs/active-directory.md`; Kerberos for domain PCs: `docs/kerberos.md`.

## Install

On Debian 12/13 (also as an unprivileged Proxmox LXC container):

```sh
deploy/package.sh                                   # writes dist/exmail-<version>-linux-x86_64.tar.gz
# on the server, as root, in the unpacked tarball:
./deploy/install.sh --hostname mail.example.com --domain example.com
./deploy/install.sh --upgrade                       # later: new binaries + restart (config and data untouched)
```

Step by step (certificates, backups, upgrades, logs) and the Docker image: `docs/install.md`. Behind HAProxy:
`docs/haproxy.md`. DNS records for mail flow and automatic client setup: `docs/dns.md`. Anti-spam settings:
`docs/antispam.md`. DKIM and DMARC: `docs/dkim.md`, `docs/dmarc.md`. Certificates from Let's Encrypt: `docs/acme.md`.

## Storage

Everything lives under `data_dir` (default `/var/lib/exmail`):

| Path | Contents |
|---|---|
| `store.db` | SQLite (WAL): accounts, folders, item index, change tracking, MAPI properties |
| `blobs/ab/cd/…` | raw messages, one file per distinct message, named by SHA-256 (optionally zstd-compressed) |
| `eas/eas.db` | ActiveSync per-device sync state |
| `queue/` | outbound mail waiting for delivery |
| `acme/` | the certificate from Let's Encrypt and its private key, when `Set-AcmeConfig` turned it on |

Back up with `sqlite3 store.db ".backup store.bak"` (and the same for `eas/eas.db`), then copy `blobs/`; files there
never change after they are written. One SQLite store is meant for small and medium installs (up to low thousands
of users on one server).

## Layout

| Path | What |
|---|---|
| `crates/ex-server` | the `exmail` binary: listeners and HTTPS routing |
| `crates/ex-store` | the mailbox store (the only crate that touches mailbox data) |
| `crates/ex-autodiscover`, `ex-mapi`, `ex-eas`, `ex-ews`, `ex-owa`, `ex-ecp`, `ex-imap`, `ex-pop`, `ex-smtp` | one crate per protocol |
| `crates/ex-pim`, `ex-cal`, `ex-assist` | calendar, contacts and tasks model; time zones, recurrence, iCalendar; meeting processing |
| `crates/ex-directory`, `ex-auth` | recipients, permissions, cmdlets; passwords, LDAP, NTLM, Kerberos, OAuth |
| `crates/ex-webmail`, `webmail/` | the `/mail/` client: API and front end |
| `crates/ex-migrate` | migration from Exchange over EWS |
| `config/`, `deploy/`, `docs/` | example configuration, packaging and systemd unit, admin guides |
| `tests/e2e` | end-to-end checks against a built binary (`tests/e2e/run.py target/debug/exmail`) |

## Testing

```sh
cargo test --workspace
cargo clippy --workspace --all-targets
tests/e2e/run.py target/debug/exmail
```

About 55 tests of `ex-ecp` (names such as `..._equal_the_lab`) compare exmail with answers recorded from a real Exchange
server. The recordings are not included, so these tests fail in this repository; tests that need Microsoft's own files
skip themselves.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT), at your option.

exmail is an independent project. It is not affiliated with or endorsed by Microsoft. Microsoft, Exchange, Outlook
and Windows are trademarks of the Microsoft group of companies.
