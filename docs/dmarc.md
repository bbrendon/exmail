# SPF, DKIM and DMARC checks of incoming mail

exmail can check whether mail from the internet really comes from the domain in its `From` address, and can put mail that
does not into Junk Email or refuse it. Exchange Server, the product you install yourself, has no such check. Exchange Online has
one, and exmail takes over the two cmdlets that control it:

| Cmdlet | What it does |
|---|---|
| `Get-AntiPhishPolicy` | shows the policy |
| `Set-AntiPhishPolicy` | turns the checks on or off and says what happens to mail that fails |

The checks are **off by default**. Until you run `Set-AntiPhishPolicy`, mail arrives exactly as before: no DNS query is made, and
no header is added or removed. There is nothing to set in `exmail.toml`.

The checks are independent of `[antispam]`: either works without the other. The Sender ID agent described in
`docs/antispam.md` is Exchange's own SPF check. It looks at another address and keeps working as it did.

## Set it up

1. **Turn the checks on and watch.** Run the cmdlets as the user the server runs as. The server can keep running; it sees the
   change within about three seconds and needs no restart.

   ```
   runuser -u exmail -- exmail Set-AntiPhishPolicy 'AntiPhish Default' -Enabled '$true'
   ```

   Every message is now checked and gets a header with the results, and nothing else happens to it. Leave it like this for a few
   weeks and look at the messages with `dmarc=fail` in the log. Legitimate mail does fail:

   * **Forwarded mail.** When a user's old mailbox elsewhere forwards to exmail, the connection comes from the forwarder, so SPF
     fails. DKIM survives only if the sender signs and the forwarder changes nothing.
   * **Mailing lists.** A list that adds a footer or a subject prefix breaks the signature, and SPF passes for the list's
     domain, not the author's. Many lists rewrite `From` for this reason; others do not.
   * **Your own services** that send as your domain without being in its SPF record or signing.

   Put forwarders you trust on the IP Allow List.

2. **Honor the policies, but refuse nothing.** Mail that fails goes to Junk Email, where a user can find it and undo a mistake.

   ```
   runuser -u exmail -- exmail Set-AntiPhishPolicy 'AntiPhish Default' -HonorDmarcPolicy '$true' -DmarcRejectAction MoveToJmf
   ```

3. **Refuse what the domain wants refused**, if you accept that the legitimate mail named above bounces when its domain says
   `p=reject`.

   ```
   runuser -u exmail -- exmail Set-AntiPhishPolicy 'AntiPhish Default' -DmarcRejectAction Reject
   ```

`-Enabled '$false'` turns everything off again. The other settings are kept.

`exmail Get-AntiPhishPolicy` shows the settings in one line, and with `--fl` all properties:

```
Name              Enabled HonorDmarcPolicy DmarcQuarantineAction DmarcRejectAction
----              ------- ---------------- --------------------- -----------------
AntiPhish Default False   False            MoveToJmf             Reject
```

## The settings

There is one policy, `AntiPhish Default`. It is built in, applies to all mailboxes, and cannot be removed or renamed.

| Parameter | Values | Default | Meaning |
|---|---|---|---|
| `-Enabled` | `$true`, `$false` | `$false` | incoming mail is checked and gets the header with the results |
| `-HonorDmarcPolicy` | `$true`, `$false` | `$false` | what the domain in `From` asks for is done to mail that fails, as the next two settings say. It has no effect while `Enabled` is `$false`; the command warns about that |
| `-DmarcQuarantineAction` | `MoveToJmf` | `MoveToJmf` | for mail that fails when the domain says `p=quarantine` |
| `-DmarcRejectAction` | `MoveToJmf`, `Reject` | `Reject` | for mail that fails when the domain says `p=reject` |
| `-AdminDisplayName` | text | empty | a note for administrators |

## Which mail is checked

Mail that arrives on port 25 without authentication. Not checked are:

* mail that users submit (587, 465, or any session that authenticated) and mail that exmail itself generates;
* sessions on a Receive connector with the `ms-Exch-Bypass-Anti-Spam` right, such as an `ExternalAuthoritative` one.

Mail from an address on the IP Allow List (`[[antispam.ip_allow_list.entries]]`, with the agents installed) is checked and
gets the header, but is never put into Junk Email or refused because of the result.

**Application servers and printers** that send anonymously through port 25 with a `From` address of your own domain are
checked like anybody else. If your domain publishes `p=quarantine` or `p=reject` and its SPF record does not list their
addresses, `HonorDmarcPolicy` acts on their mail. Put them on the IP Allow List or give them an `ExternalAuthoritative`
connector first.

## What is checked

| Check | Of what | Standard |
|---|---|---|
| SPF | the connecting address against the domain of `MAIL FROM`; for the null sender `<>`, the HELO name | RFC 7208 |
| DKIM | up to 16 signatures, over the message exactly as it was received | RFC 6376 |
| DMARC | whether SPF or DKIM passed for a domain that belongs to the one in the `From` header, and that domain's policy | RFC 9989, the successor of RFC 7489 |

* The policy is the TXT record `_dmarc.<domain>`, or that of the organizational domain with its subdomain policy (`sp=`,
  `np=`). Strict alignment (`adkim=s`, `aspf=s`) is honoured. RFC 9989 dropped the `pct=` tag, and it is ignored here: a policy
  applies to all mail. With its replacement `t=y` (testing) `reject` counts as `quarantine` and `quarantine` as `none`.
* When the `From` header names several domains, each is evaluated and the worst result counts. More than five are
  treated like a failed `reject` policy.
* So is an address without a valid domain name after the `@` (`ceo@bank!test`, `ceo@[bank.test]`), also next to a valid
  one: it is shown to the reader like any other, but there is nothing to check it against. An IP address in brackets
  (`root@[192.0.2.1]`) is a valid address without a domain. No policy can exist for it, so it is passed over.
* The same goes for a `From` that programs read differently or that shows an address only in a name: something behind the
  domain (`ceo@bank.test x`, `ceo@bank.test .evil.test`), empty or meaningless angle brackets (`ceo@bank.test <>`), a group
  named like an address (`ceo@bank.test:;`), an encoded address, two `@`. This is strict on purpose. Such headers are not
  valid, and which address a mail client shows for them is anybody's guess. Some sloppy but honest senders are hit too, for
  example `bob@example.org (via Shop) <a@example.net>` or `Name [a@example.net]`. An address in the name beside a proper one
  (`"ceo@bank.test" <x@example.net>`) is not affected: `example.net` is checked, and a name is no address.
* When `From` is missing, empty or without any `@` (`undisclosed:;`), the `Sender` header is used, and without that the
  envelope sender (`MAIL FROM`). See "Mail without an author" below.
* A signature that limits the length of the signed body (`l=`) does not count, because anybody can append to such a
  message. Neither does one that leaves a `From` header unsigned.
* No signature counts in a message with a header that some programs take for a `From` and others do not (`From :`, control
  characters around the name). It would not cover that header, and still verify. The same holds for a message with more than
  1000 header fields and for a signature over more than 250, which only serve to keep the server busy.

DNS lookups use the `[dns]` settings. The checks take at most about 31 seconds, and a slow name server costs only the
result it is responsible for.

### When DNS fails

The result is `dmarc=temperror` when a record that is needed for a verdict cannot be read. What follows depends on which:

* **The policy is known, and nothing passed.** An SPF record or a DKIM key of the author's domain cannot be read, or not
  in time. The policy still applies, because the sender can cause such a failure himself: the reverse DNS of his address
  and the local part of `MAIL FROM` can be part of the SPF check of a domain that is not his, and he picks the domain and
  the selector of a signature. With `HonorDmarcPolicy`, a `reject` policy and `DmarcRejectAction Reject` the message is answered
  with `451 4.7.1 The DMARC policy of <domain> cannot be checked now ...`. The sending server tries again later, so real mail hit
  by a passing fault is only late. A domain whose records stay unreadable gets its mail back when the sending server gives
  up, unless something else passes. In all other cases the message goes where a failed one goes.
* **The record of the domain in `From` cannot be read, but that of its organizational domain can.** The policy it inherits
  applies (`sp=`, else `p=`; `np=` and `t=y` count as usual), with the same consequences as above. Otherwise a forged
  `From` in a subdomain whose own zone is broken would go around the policy of the whole organization. Mail that passes is
  still accepted: SPF or DKIM for exactly the domain in `From`, or for one related to it by the alignment rules of the policy
  that was found. An identity at or below another name that does not answer does not count, as its organization is
  unknown. The policy of a public suffix (a record with `psd=y`) is used only when the organization right below it is known
  to have none; if that is not known, a record found below the suffix is used instead. Of a top-level domain only a record
  with `psd=y` counts here. When it cannot be found out whether the domain in `From` exists, `sp=` applies and not `np=`.
* **The record of the domain in `From` was read, but not one above it.** Its policy applies in the same way.
* **No policy that applies can be read.** The message is delivered normally, whatever the settings. The records are on the name
  servers of the organization in `From`, which the sender does not control, and most domains ask for no action: holding up
  every message whose policy is unknown would stop the mail of domains that never made a rule. The price is that an
  organization is not protected while its own `_dmarc` record cannot be reached.

One check that passes is enough, whatever else could not be read.

### Mail without an author

RFC 5322 requires a `From` header. When a message has no sender header at all, exmail writes the envelope sender into
`From`, as Exchange does. Any of `Sender`, `Reply-To`, `Errors-To`, `Return-Receipt-To` or a `Resent-` sender header prevents
that. The mail clients then have no `From` to show (webmail says "(Unknown sender)", Exchange Web Services gives the `Sender`
if there is one); they do not show `Reply-To` or `Errors-To` as the sender. The envelope sender is still whom the junk rule
takes the message to be from, and it is in the stored `Return-Path`. It is therefore the one that is checked.

A message with the null sender `<>` and no author, such as a badly made bounce, names nobody. It is stamped
`dmarc=permerror` and delivered, whatever the settings. Bounces with a `From` address are checked like other mail.

## The header

The result is written into the message in one `Authentication-Results` header (RFC 8601), below the `Received` headers of
this server:

```
Authentication-Results: mail.example.com;
	spf=pass (sender IP is 198.51.100.7) smtp.mailfrom=bounce.example.net;
	dkim=pass header.d=example.net header.s=s1;
	dmarc=pass (p=reject) header.from=example.net
```

`p=` is the policy that applies to this message: subdomain policy and `t=y` are already taken into account.
Transport rules can test the header. It stays in the message when it is forwarded or relayed to another server.

Headers that arrive in this server's name (the `hostname` of `exmail.toml`) are removed first while the policy is enabled, from
all mail that comes in over SMTP, also from users who authenticated, and from what users send with Outlook, `/owa`, web mail,
ActiveSync or EWS. So the one in a received message is always exmail's own. Headers of other servers stay; they prove nothing. Lines in the header block that are no header field, which
could continue the header exmail writes, are removed as well. DKIM signatures from outside are checked before that, over the
message as it came in.

## What happens to mail that fails

With `HonorDmarcPolicy`, the actions apply to messages with `dmarc=fail`, to those with an author that cannot be checked (they are
treated like mail of a domain with `p=reject`), and to those with `dmarc=temperror` and a known policy (`temperror (p=...)` in
the header). A domain that publishes `p=none`, or nothing, asks for no action and gets none.

| Action | What happens |
|---|---|
| `MoveToJmf` | the message goes to Junk Email |
| `Reject` | the message is refused after DATA with `550 5.7.1 Unauthenticated email from <domain> is not accepted due to the domain's DMARC policy`; after a DNS failure it is deferred with `451 4.7.1` |

**Junk Email.** The message gets an SCL just above `[antispam] scl_junk_threshold` (5 with the default threshold of 4),
and the Junk E-mail rule of each mailbox decides as usual: a user's safe senders stay in the Inbox, and a mailbox with
the rule turned off gets everything in the Inbox. An SCL the anti-spam agents set is raised if necessary, never lowered. That
includes the -1 of the Content Filter's own exceptions (`bypassed_senders` and the like); only the IP Allow List exempts
from DMARC. With `scl_junk_threshold = 9` no SCL is high enough for Junk Email.

**No reports to the sender.** The envelope sender (`MAIL FROM`) of a message that goes to Junk Email this way is probably forged,
and a report would reach somebody who never wrote. So exmail sends him none, whatever happens to the message: a full mailbox, a
size limit, a delivery restriction, a transport rule, a refusal by the anti-spam agents, a moderator's decision, a delay, or a
success he asked for (`NOTIFY=SUCCESS`). This also holds for copies that are forwarded or redirected and fail later in the queue;
they are passed on with `NOTIFY=NEVER`. Message tracking names every recipient that did not get the message (`FAIL`), and the log
has a line for every report that was not sent. If SPF passes for the domain of the envelope sender, the address is not forged,
and reports are sent as usual.

Mail that a rule in a user's mailbox redirects or forwards is a new message from that mailbox, and the user gets the reports about
it. Automatic replies are not reports: a mailbox whose Junk E-mail rule is turned off, or whose owner trusts the sender, can still
send one.

Every checked message leaves one line in the log with the peer, the `From` domains, the results and the action.

## When the policy cannot be read

The server keeps the policy in memory. If the store cannot be read later on, or the stored policy is damaged, the last known
policy stays in force. A server that starts with a damaged policy does not know whether you asked for protection. It then accepts
no mail from outside: the answer is `451 4.3.0`, and other servers keep their messages and try again. Once a minute at most, the
log says how many messages were put off. Users can go on sending; headers in this server's name are removed from their mail, as
with an enabled policy. None of this concerns a server on which nobody ever ran `Set-AntiPhishPolicy`; it has no stored policy,
and the defaults apply.

A running server logs the damage once, as an error, and logs again when the policy can be read. `Get-AntiPhishPolicy` shows the
same error and the command that helps:

```
exmail Set-AntiPhishPolicy 'AntiPhish Default' -Enabled '$true' -HonorDmarcPolicy '$true'
```

Give all the settings you want. Settings you do not give get their defaults, and a warning shows the result. `-Enabled` is
required in this case, so that a command about something else does not turn the protection off unnoticed.

## Differences from Exchange Online

* The cloud has `HonorDmarcPolicy $true` from the start. Here the checks and `HonorDmarcPolicy` are off until you turn them on, so
  that an update never starts to refuse mail by itself.
* There is one policy. `New-AntiPhishPolicy`, `Remove-AntiPhishPolicy` and the cmdlets for rules (`*-AntiPhishRule`) do not exist.
  The cloud calls its built-in policy `Office365 AntiPhish Default`.
* Only the parameters above exist. Impersonation protection, spoof intelligence, safety tips, `AuthenticationFailAction` and the
  rest are refused as unknown parameters, because exmail does not do any of this. With `HonorDmarcPolicy $false` nothing but the
  header comes of a failure; in the cloud, `AuthenticationFailAction` decides then.
* The action `Quarantine` is refused: the quarantine of exmail belongs to the Content Filter and is not available for mail that fails
  DMARC. Use `MoveToJmf`, which for `DmarcRejectAction` is an addition of exmail.
* The cmdlets belong to the management role "Transport Hygiene". That is a choice of exmail.

As in the cloud, there is no cmdlet for the DMARC record of your own domain. You publish it in DNS yourself: `docs/dns.md`.

## Limits

* No ARC: the results a forwarder vouches for are not evaluated, which is why forwarded mail needs the exceptions above.
* No aggregate (`rua`) and no failure (`ruf`) reports are sent to domain owners.
* DKIM shows that a domain signed the message, not that the message is wanted. This is no spam filter.
