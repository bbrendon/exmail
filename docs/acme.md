# Certificates from Let's Encrypt (ACME)

exmail can request the server's certificate from Let's Encrypt, or from another certificate authority (CA) that speaks ACME
(RFC 8555), and renew it by itself. Exchange cannot do this. The cmdlets for it are therefore exmail's own, modelled on those of
Exchange:

| Cmdlet | What it does |
|---|---|
| `Set-AcmeConfig` | turns the automatic certificate on or off and changes its settings |
| `Get-AcmeConfig` | shows the settings, the state, the next attempt and the last error |
| `New-ExchangeCertificate -Acme` | has the server request a new certificate now. `-Acme` is ours; the cmdlet is one of Exchange |
| `Get-ExchangeCertificate` | shows the certificates of the server, as in Exchange |

It is off by default: until `Set-AcmeConfig -Enabled $true` nothing described here runs, no port is opened and no CA is contacted. There is
nothing to set in `exmail.toml`. The other way to a certificate (your own files in `[tls]`, renewed by hand or by certbot) works as before;
see `install.md`, "Certificates". The two exclude each other: `[tls]` has precedence.

## Requirements

* **DNS**: every name of the certificate has an A (or AAAA) record that leads to this server. By default the names are the
  `hostname` and `autodiscover.<domain>` for every entry of `domains` in `exmail.toml`. One name that fails means no certificate at all, so
  create the missing records or list the names yourself.
* **Port 80 reachable from the internet**, for every one of these names. The CA proves that you control a name by fetching
  `http://<name>/.well-known/acme-challenge/<token>` (the HTTP-01 challenge). It connects from several addresses that it does not
  publish, so the port cannot be limited to some of them. Port 80 must stay open: the check is repeated at renewals.
* **Outgoing HTTPS** from the server to the CA, and a clock that is right.

What listens on port 80 is a small responder and not exmail's web server. It answers the challenge that is in progress, redirects
other `GET` requests to `https://<hostname>/`, and answers 404 to the rest. No mailbox protocol can be reached over it.

## Set it up

Run the cmdlets as the user the server runs as. The server can keep running: it takes up every change within a few seconds, without a
restart.

```sh
X="runuser -u exmail -- exmail --config /etc/exmail/exmail.toml"
```

1. **Choose the staging directory for a first try, if this server has no good certificate yet.** Let's Encrypt limits how many certificates
   and how many failed attempts it accepts. Its staging service has much higher limits, but clients do not trust its certificates. On a
   server whose clients already rely on a certificate, skip this step: the one from the staging directory would take its place.

   ```sh
   $X Set-AcmeConfig -DirectoryUrl https://acme-staging-v02.api.letsencrypt.org/directory
   ```

   When the default names do not fit, set yours as well: `-DomainName mail.example.com,autodiscover.example.com`.

2. **Accept the terms of service and turn it on.** Read the terms first (Let's Encrypt: https://letsencrypt.org/repository/). They are
   those of the CA in `DirectoryUrl`. When you change to another CA later, its terms have to be accepted in the same command; the two
   directories of Let's Encrypt count as one CA.

   ```sh
   $X Set-AcmeConfig -AcceptTermsOfService '$true' -ContactEmail postmaster@example.com -Enabled '$true'
   ```

   The address is optional; the CA may write to it. Nothing can be turned on without the accepted terms, or while `[tls]` names a certificate.

3. **Check.** After a few seconds to a minute

   ```sh
   $X Get-AcmeConfig
   $X Get-ExchangeCertificate
   ```

   show `Status : Valid`, and a certificate whose issuer contains "(STAGING)" (`--fl Issuer,Services`) and that is used by your services. If
   not, `StatusDetails` and `LastError` say why; see "Troubleshooting".

4. **Change to the production directory.** `$null` returns a setting to its default.

   ```sh
   $X Set-AcmeConfig -DirectoryUrl '$null'
   ```

   The certificate comes from another directory than the one that is set now, so the server requests a real one at once. The last certificate
   of every directory is kept: if you return to a directory and its certificate still has the right names and has not expired, it is
   used again at once, without a request. `Set-AcmeConfig` says when a valid certificate of another directory is going to be replaced.

### Settings

| Parameter | Default | Meaning |
|---|---|---|
| `-Enabled` | `$false` | Requests and renews the certificate |
| `-AcceptTermsOfService` | `$false` | You accept the terms of service of the CA |
| `-ContactEmail` | none | Where the CA may write to |
| `-DomainName` | `hostname` and `autodiscover.<domain>` of all `domains` | The names in the certificate, full host names. Also `@{Add='imap.example.com'}` and `@{Remove='...'}`, which start from the default names when none are set |
| `-HttpListen` | `0.0.0.0:80` | Where the responder listens. Use `[::]:80` for IPv4 and IPv6 on Linux; this is needed when a name has an AAAA record |
| `-DirectoryUrl` | `https://acme-v02.api.letsencrypt.org/directory` | The directory URL of the CA (https only) |
| `-RootCertificateFile` | none | PEM file with the root of a private CA (step-ca, for example), trusted in addition to the system's roots for the connection to the CA. The certificate itself is stored, so the file is not needed afterwards |
| `-Force` | | Replaces stored settings that are damaged and cannot be read, starting from the defaults. Give the settings you need in the same command. It changes nothing else |

A wrong value is refused and nothing of the command is stored. The settings are in the database of the server, and in its backups.

**A backup restored on another machine** has the settings of the original: once exmail runs there, it opens port 80 and, when the certificate is
due, requests one for the names of the original. For a test or a copy, turn this off before the first start:

```sh
$X Set-AcmeConfig -Enabled '$false'
```

### Turn it off

`Set-AcmeConfig -Enabled '$false'` closes the port and ends a request in progress. The certificate that was obtained **stays in use** but is no
longer renewed; the command and `Get-AcmeConfig` say when it expires. To use another one, name it in `[tls]` and restart exmail. If you
add `[tls]` without turning this off, `[tls]` is used, nothing is requested, and `Get-AcmeConfig` warns about it.

## What happens

The start of exmail does not wait for the CA. Until the first certificate is there (usually a few seconds), exmail uses its self-signed
certificate. The new certificate is then used for every new connection on all TLS listeners, without a restart. A certificate that
exists is used until it is replaced, even when it has expired.

The certificate is looked at when exmail starts and about twice a day. A new one is requested when

* less than a third of its lifetime is left (30 days of 90, 15 of 45, 2 of 6),
* `-DomainName` or `-DirectoryUrl` was changed (another order of the names is no change),
* an administrator asks for it (`New-ExchangeCertificate -Acme`), or
* the CA asks for it (ACME Renewal Information, RFC 9773), which Let's Encrypt does before it has to revoke certificates. exmail asks for this
  as often as the CA wants it, but at least once a day or at the next look at the certificate, and not earlier because of a restart or changed
  settings. A changed `-ContactEmail` reaches the CA with the next such question or request.

What the CA sends is checked before it replaces the certificate in use: it must belong to the key, have all names and be valid now.

After a failure the certificate in use stays, and exmail tries again after about 1, 2, 4, 8, 16 and then every 24 hours, or later
when the CA says so. Once the CA was told to issue a certificate, the same one is not requested again for 36 hours (or a third of the
lifetime of the certificate in use, if that is shorter), even if it was refused here or never arrived, because the CA counts it. Whatever
the names are, exmail makes at most four attempts at a CA in an hour. A CA is the host and port of the directory URL; all directories there
share these limits. These waits are kept in a file and also apply after a restart and
after the settings were changed and changed back, so neither a server that restarts in a loop nor a script can use up the limits of the CA
quickly.

When the CA itself names a time before which it wants no request (`Retry-After`), that holds for everything exmail would send to this
CA, also for other names, for up to seven days.

When the certificate in use ends within 14 days and is not going to be renewed (turned off, port not available, unusable settings, repeated
failures), exmail writes a warning with the reason to the log every day.

A change of the settings while a certificate is being requested ends the request if the certificate would not fit any more; it is then not
used, and one for the new settings is requested.

**The key** is a new ECDSA P-256 key for every certificate. Clients that can connect to exmail at all (TLS 1.2 or later) support
it: Outlook on Windows 7 and later, phones, and current mail servers. For Windows 7, 8.1 and Server 2012 R2 it is even the better
choice: exmail requires the modern (AES-GCM) cipher suites with elliptic curve key exchange, and these systems offer them
for ECDSA certificates only. A mail server that supports nothing but RSA certificates cannot use STARTTLS with exmail; if you exchange
mail with one, use an RSA certificate in `[tls]`.

## Files

Everything is in `acme/` in the data directory (`/var/lib/exmail/acme`), readable by the service user only:

| File | Content |
|---|---|
| `certificate.pem` | Certificate, intermediates and private key in one file, which is always replaced as a whole. The first line names the directory the certificate is from; programs that read PEM files pass over it |
| `certificate-<directory>.pem` | The last certificate of another directory than the one in use, with its key; ten at most. For a URL with unusual characters a short hash is added to the name |
| `certificate-unknown.pem` | The last certificate that was replaced while it was not known where it was from, for example after `state.json` was damaged. exmail does not use it again by itself and never deletes it |
| `account-<directory>.json` | The account at the CA with its key, one for each directory URL. If it is damaged, a new account is made |
| `state.json` | The last requests, the times before which no others are made, and the last error |

They are part of the data directory and of its backups. Treat the backups accordingly: they contain the private key.

The settings and a request that waits for the server are in the database, not here.

If `state.json` cannot be read, nothing is requested, and exmail tries to read it again after ten minutes. If its content is damaged, what the CA
asked for is lost with it: exmail replaces the file and requests nothing for 24 hours. `New-ExchangeCertificate -Acme -Force` does not wait
for that. Certificates kept from other directories are not used again then, and their files can be deleted. Do not delete `state.json` to
get a new certificate: that removes the protection against the limits of the CA.

## State

`Get-AcmeConfig` shows the settings and, from the files above, the state. It does not ask the CA.

| `Status` | Meaning |
|---|---|
| `Disabled` | `Enabled` is `False` |
| `NotUsed` | `[tls]` in `exmail.toml` names the certificate |
| `Invalid` | The settings do not fit `exmail.toml` any more, for example because of another `hostname`; `StatusDetails` says what is wrong |
| `PortUnavailable` | exmail cannot open the port of `HttpListen`. It tries again every minute |
| `Pending` | A certificate is needed and nothing holds the request back: a running server makes it within seconds |
| `Requesting` | A request is in progress. When it takes longer than 16 minutes, it was interrupted and counts as failed |
| `Waiting` | A certificate is needed, and the request waits until `NextAttempt`. `StatusDetails` has the reason |
| `Valid` | There is nothing to do before `NextAttempt`, the time of the renewal at the latest |
| `Unknown` | The files cannot be read, usually because of the user the command runs as |

`RequestedDomains` are the names the certificate is for, `RequestPending` says whether a request of `New-ExchangeCertificate` waits for the server,
and `LastError` has the text of the CA with control characters written as `\u{1b}`. The command cannot see whether the server runs.

### Request a new certificate now

After you fixed what `LastError` says, for example:

```sh
$X New-ExchangeCertificate -Acme
```

The command only hands the request over. The running server takes it up within seconds; if exmail is not running, it does so at its next
start, within 24 hours. `Get-AcmeConfig` shows the result, and the certificate in use stays until the new one is there. One request is one
attempt, whatever its result.

While the server waits (after a failure, or because it issued a certificate for the same names a short time ago), the command is refused
and says until when. `-Force` makes the request all the same. Do not do this repeatedly: Let's Encrypt accepts 5 failed attempts for a name
in an hour and issues 5 certificates for the same names in a week. `-Force` overrides neither a pause the CA asked for, nor the 15 minutes
between two attempts for the same names, nor the four attempts in an hour.

Without `-Acme` the command is refused: in Exchange it makes self-signed certificates and certificate requests (CSR), which exmail does not.

### The certificates of the server

`Get-ExchangeCertificate` shows the certificate in use and those that are only there, such as the self-signed one beside one from a
CA, or those kept from other directories. `-Identity` (also `<server>\<thumbprint>`), `-Thumbprint` and `-DomainName` choose among them. As in Exchange, an `-Identity` that does not exist
shows all; a `-Thumbprint` that does not exist is an error. The properties are those of Exchange, with these differences:

* `Services` has the services with a TLS listener in `[listen]` that use the certificate, and `None` for one that is not used. It cannot be
  changed with a cmdlet. The command reads the files and does not ask the running server, which reads changed files within a minute.
* `Status` is `Valid` when the chain leads to a root certificate of this system, `Untrusted` when it does not (every self-signed one),
  `DateInvalid` outside its dates, `Invalid` when the key does not belong to it or the chain is wrong, and `Unknown` when the system has no root
  certificates. **Whether a certificate was revoked is not checked**, so `Revoked` and `RevocationCheckFailure` never appear.
* `RootCAType` is `None` for self-signed certificates and otherwise `Unknown`; `AccessRules` is always empty. Both come from the certificate store of
  Windows.
* `HasPrivateKey` is empty, with a warning, when the key file cannot be read.

Administrators need the management role "Exchange Server Certificates" for all four cmdlets. It belongs to "Organization Management" and
"Server Management".

## Port 80 as an unprivileged user

exmail runs as the user `exmail` and needs the capability `CAP_NET_BIND_SERVICE` for every port below 1024. It has it already for port
25: through `AmbientCapabilities` in both service files (`deploy/exmail.service`, `deploy/opt/exmail.service`), and through a
file capability in the Docker image. Nothing has to be changed for port 80. With Docker's bridge network publish the port as well
(`-p 80:80`).

Another program on port 80 (nginx, Apache, HAProxy) is reported as `ACME: cannot listen for the challenges` in the log. Mail service
is not affected, and exmail tries to open the port again every minute. Either stop the other program or let it forward the challenges, as
described next.

## Behind HAProxy

When HAProxy terminates HTTPS on port 443 (`haproxy.md`), **HAProxy needs the certificate itself**: Outlook and the phones see the one of
the proxy, not the one of exmail. In that setup it is usually right to run certbot (or HAProxy's own ACME client) on the proxy host, and to
copy the certificate to exmail for the mail ports, with `[tls]` and `systemctl reload exmail`.

The automatic certificate is useful behind HAProxy when the proxy has a certificate of its own and exmail needs one for the mail ports
(465, 993, 995 and STARTTLS). HAProxy then has port 80 and forwards the challenges to exmail's plain-HTTP listener, which answers them
for any sender; all other requests to it are treated as before:

```haproxy
frontend http
    bind :80
    # Whatever the client sent in these is not believed (haproxy.md).
    http-request del-header X-Forwarded-For
    http-request set-header X-Forwarded-Proto http
    acl acme path_beg /.well-known/acme-challenge/
    use_backend exmail_acme if acme
    http-request redirect scheme https code 301 unless acme

backend exmail_acme
    option forwardfor
    server exmail 10.0.0.20:8080          # [listen] http of exmail
```

If HAProxy runs on the same host, port 80 is taken and exmail logs once that it cannot listen there. To avoid that, set
`-HttpListen` to the address of `[listen] http`; exmail then opens the port only once. Do this only for a listener behind the proxy
(on loopback or a private address): `[listen] http` serves all of exmail without encryption and must not become the public port 80.

## Troubleshooting

`journalctl -u exmail | grep ACME` and `Get-AcmeConfig` show what the CA said. Test from outside your network, not from the server:

```sh
curl -si http://mail.example.com/                    # 302 to https://mail.example.com/: the responder answers
curl -si http://autodiscover.example.com/            # the same for every other name
```

| Message | Cause |
|---|---|
| `Timeout during connect`, `Connection refused` | Port 80 is not forwarded to this server or closed in a firewall. The router, the provider and the host can each block it |
| `Invalid response from http://...: 404` or a page of something else | The name leads to another server, or another web server has the port |
| `NXDOMAIN`, `no valid A records found` | The DNS record of this name is missing. Create it, or set `-DomainName` |
| The address in the message is IPv6 | The name has an AAAA record, but `HttpListen` is only IPv4. Use `[::]:80` or remove the record |
| `rateLimited`, `too many ...` | A limit of the CA. The next attempt is made when the CA allows it, and the certificate in use stays until then. Do not change to the staging directory on a server that has a good certificate |
| `CAA record ... prevents issuance` | A CAA record of the domain does not allow this CA |
| `invalid peer certificate: UnknownIssuer` | The CA's own HTTPS certificate is not trusted: set `-RootCertificateFile` for a private CA, or install `ca-certificates` |
| `cannot listen for the challenges` | Another program has the port, or the service lacks `CAP_NET_BIND_SERVICE` |
| `the new certificate is refused` | The CA sent something that does not fit the request; the certificate in use stays |

## Limits

* Only the HTTP-01 challenge. DNS-01 is not supported, so there are **no wildcard certificates**, and a server that cannot be
  reached on port 80 from the internet cannot use a public CA. Use certbot or another client with `[tls]` in these cases.
* One certificate for the whole server, with at most as many names as the CA accepts (Let's Encrypt: 100).
* CAs that require an account registered beforehand (External Account Binding, as with ZeroSSL) are not supported.
* The CA's limit on identical certificates in a week can still be reached by repeating `-Force`. The CA then says how long to wait, and exmail
  waits.
* Certificates are not revoked, and unused accounts are not removed at the CA.
