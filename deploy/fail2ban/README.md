# fail2ban: report failed exmail logons and scanners to ipdb

Three jails, all report-only through the same action. They watch what is exposed to the internet: the HTTPS
listener (443; nothing listens on 80). IMAP, POP and SMTP are internal only, so they have no jail of their own. Files, installed under `/etc/fail2ban/` on the exmail server:

| File | What it does |
|---|---|
| `filter.d/exmail.local` | Matches exmail's failed-logon log lines in the journal (`exmail.service`): HTTP Basic (EWS, EAS, MAPI, Autodiscover, ...), NTLM, OWA forms logon, `/mail/` sign-in, IMAP, POP, SMTP AUTH. |
| `filter.d/exmail-probe.local` | Matches scanner and exploit requests in exmail's HTTP access log: bare-IP Host header, ASP.NET `/(X(..))` paths, path traversal, ProxyShell `autodiscover.json?@`, `.php`/`.env`/`.git`/`wp-*` and similar files Exchange never has. |
| `filter.d/exmail-scan.local` | Matches path enumeration in the access log: 404 answers for paths outside Exchange's virtual directories (`/owa`, `/ecp`, `/EWS`, `/mapi`, `/Autodiscover`, `/Microsoft-Server-ActiveSync`, `/OAB`, `/rpc`, `/mail`, ...). Root `/`, `/favicon.ico` and OWA's `/prem/...`, `/sessiondata.ashx`, `/plt1.ashx` requests aren't counted. |
| `jail.d/exmail.local` | Jail `exmail`: 20 failed logons from one IP within 10 minutes. Jail `exmail-probe`: 3 probe requests within a day. Jail `exmail-scan`: 10 such 404s within 10 minutes. All → action `ipdb-edl`; no local firewall rule. |
| `action.d/ipdb-edl.local` | POSTs the IP to the ipdb / EDL Manager push source with the note `exmail@<host>`. The firewalls that read the EDL do the blocking. No unban: the push source's TTL expires entries. |

## Install / update

```sh
sudo install -m 644 filter.d/exmail.local /etc/fail2ban/filter.d/exmail.local
sudo install -m 644 filter.d/exmail-probe.local /etc/fail2ban/filter.d/exmail-probe.local
sudo install -m 644 filter.d/exmail-scan.local /etc/fail2ban/filter.d/exmail-scan.local
sudo install -m 644 jail.d/exmail.local   /etc/fail2ban/jail.d/exmail.local
sudo install -m 600 action.d/ipdb-edl.local /etc/fail2ban/action.d/ipdb-edl.local   # first time only
sudoedit /etc/fail2ban/action.d/ipdb-edl.local    # real url + token (never in git)
sudoedit /etc/fail2ban/jail.d/exmail.local        # add the site's known-good public IPs to ignoreip
sudo fail2ban-client -t && sudo fail2ban-client reload
sudo fail2ban-client status exmail
sudo fail2ban-client status exmail-probe
sudo fail2ban-client status exmail-scan
```

Each jail has its own `ignoreip`. On an update, keep the server's `ignoreip` lines in the jails and the real `url`/`token` in the action: don't
overwrite them with the placeholders from this directory.

## Requirements and cautions

- **exmail build with one-line logging** (`crates/ex-server/src/logline.rs`). Older builds log a user name with
  an embedded newline as two journal lines, so any client could forge an "authentication failed ... client=<any
  IP>" line and have that IP reported. Don't enable the jail with an older binary.
- **ignoreip matters**: Outlook retries a wrong or stale password many times a minute (one real user produced
  80 failures in 10 minutes). A reported IP is blocked at the firewall, so every site or user IP that may hold a
  stale password belongs in `ignoreip`.
- **The probe and scan jails need the HTTP access log** (`[logging] http_access`, on by default; an INFO line per request,
  target `exmail::access`, independent of `RUST_LOG` and `vm.sh debug`). With `http_access = false` it sees nothing.
  `client=` is the first field of that line, so a client can only get its own IP reported.
- Kerberos failures and DEBUG-level lines aren't counted.

## Check

```sh
# dry run over the journal (read only, takes a few minutes on a big journal)
sudo fail2ban-regex "systemd-journal[journalflags=1]" /etc/fail2ban/filter.d/exmail.local
sudo fail2ban-regex "systemd-journal[journalflags=1]" /etc/fail2ban/filter.d/exmail-probe.local
sudo fail2ban-regex "systemd-journal[journalflags=1]" /etc/fail2ban/filter.d/exmail-scan.local
# the access log itself
sudo journalctl -u exmail -o cat | grep 'exmail::access' | grep 'client=203.0.113.7 '
# test the action end to end with a documentation IP, then take it back out of ipdb
sudo fail2ban-client set exmail banip 192.0.2.1
sudo fail2ban-client set exmail unbanip 192.0.2.1
curl -sS -X DELETE -H "Authorization: Bearer <token>" --data-binary "192.0.2.1" "<url>"
```
