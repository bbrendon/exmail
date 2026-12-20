# fail2ban: report failed exmail logons to ipdb

Three files, installed under `/etc/fail2ban/` on the exmail server:

| File | What it does |
|---|---|
| `filter.d/exmail.local` | Matches exmail's failed-logon log lines in the journal (`exmail.service`): HTTP Basic (EWS, EAS, MAPI, Autodiscover, ...), NTLM, OWA forms logon, `/mail/` sign-in, IMAP, POP, SMTP AUTH. |
| `jail.d/exmail.local` | Jail `exmail`: 20 failures from one IP within 10 minutes → action `ipdb-edl`. No local firewall rule. |
| `action.d/ipdb-edl.local` | POSTs the IP to the ipdb / EDL Manager push source with the note `exmail@<host>`. The firewalls that read the EDL do the blocking. No unban: the push source's TTL expires entries. |

## Install / update

```sh
sudo install -m 644 filter.d/exmail.local /etc/fail2ban/filter.d/exmail.local
sudo install -m 644 jail.d/exmail.local   /etc/fail2ban/jail.d/exmail.local
sudo install -m 600 action.d/ipdb-edl.local /etc/fail2ban/action.d/ipdb-edl.local   # first time only
sudoedit /etc/fail2ban/action.d/ipdb-edl.local    # real url + token (never in git)
sudoedit /etc/fail2ban/jail.d/exmail.local        # add the site's known-good public IPs to ignoreip
sudo fail2ban-client -t && sudo fail2ban-client reload
sudo fail2ban-client status exmail
```

On an update, keep the server's `ignoreip` line in the jail and the real `url`/`token` in the action: don't
overwrite them with the placeholders from this directory.

## Requirements and cautions

- **exmail build with one-line logging** (`crates/ex-server/src/logline.rs`). Older builds log a user name with
  an embedded newline as two journal lines, so any client could forge an "authentication failed ... client=<any
  IP>" line and have that IP reported. Don't enable the jail with an older binary.
- **ignoreip matters**: Outlook retries a wrong or stale password many times a minute (one real user produced
  80 failures in 10 minutes). A reported IP is blocked at the firewall, so every site or user IP that may hold a
  stale password belongs in `ignoreip`.
- Kerberos failures and DEBUG-level lines aren't counted.

## Check

```sh
# dry run over the journal (read only, takes a few minutes on a big journal)
sudo fail2ban-regex "systemd-journal[journalflags=1]" /etc/fail2ban/filter.d/exmail.local
# test the action end to end with a documentation IP, then take it back out of ipdb
sudo fail2ban-client set exmail banip 192.0.2.1
sudo fail2ban-client set exmail unbanip 192.0.2.1
curl -sS -X DELETE -H "Authorization: Bearer <token>" --data-binary "192.0.2.1" "<url>"
```
