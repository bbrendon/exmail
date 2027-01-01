# Anti-spam: the Exchange agents and the Junk E-mail rule

This page is about the anti-spam features of an on-premises Exchange 2016/2019 Mailbox server, which exmail has too: the
transport agents that `Install-AntiSpamAgents.ps1` installs, and the Junk E-mail rule of the mailbox. Exchange signs no
outgoing mail and evaluates no sender policy beyond Sender ID (SPF). exmail can do both, independently of the agents and only
when you turn it on: DKIM signatures with the cmdlets of Exchange Online (`dkim.md`), and SPF, DKIM and DMARC checks of incoming
mail with `Set-AntiPhishPolicy` (`dmarc.md`).

Everything is configured in one `[antispam]` section whose sub-tables mirror the cmdlet objects (property names in
snake_case, the cmdlets' defaults). Like Exchange before the script is run, **the agents are not installed**: set
`enabled = true` to install them. A commented example is in `config/exmail.example.toml`.

## What runs when

The agents look at mail on port 25 from anonymous senders only (`ExternalMailEnabled` on, `InternalMailEnabled` off in
`MessageHygieneAgentConfig`, which is Exchange's default). Mail from an authenticated session (submission, 465, 587)
and everything exmail generates bypasses them; it is stamped `X-MS-Exchange-Organization-SCL: -1`.

On a Mailbox server the agents see the message after the Frontend Transport service forwarded it, so, as in
Exchange, every decision except the Recipient Filter's is taken once the headers (Connection Filtering, Sender ID,
Sender Filter) or the whole message (Content Filter) have arrived, and is answered after `DATA`. The order is:

| Step | Exchange class (`Microsoft.Exchange.Transport.Agent.*`) | When |
|---|---|---|
| Recipient Filter | `ProtocolFilter.RecipientFilterAgent` | `RCPT TO` |
| Connection Filtering | `ConnectionFiltering.ConnectionFilteringAgent` | end of headers |
| Sender ID | `SenderId.SenderIdAgent`, `SenderIdValidator`, `SpfParser` | end of headers |
| Sender Filter | `ProtocolFilter.SenderFilterAgent` | end of headers |
| Content Filter | `ContentFilter.ContentFilterAgent` | end of data |
| Junk E-mail rule | store driver, `JunkEmailRule` | delivery to the mailbox |

Headers an incoming message carries as `X-MS-Exchange-Organization-*`, `X-MS-Exchange-Forest-*` or
`X-MS-Exchange-CrossPremises-*` are removed first (the header firewall), so a sender cannot forge a Sender ID result,
an SCL or `AuthAs`. This holds whether or not the agents are installed.

## Connection Filtering

* IP Allow List (`[[antispam.ip_allow_list.entries]]`, `Add-IPAllowListEntry`): a connecting address on the list skips
  Sender ID, the Sender Filter and the Content Filter (`X-MS-Exchange-Organization-SCL: -1`, Antispam-Report
  `IPOnAllowList`) and beats the block list.
* IP Block List (`[[antispam.ip_block_list.entries]]`, `Add-IPBlockListEntry`): `550 5.7.107` with
  `static_entry_rejection_response` (default `External client with IP address {0} does not have permissions to submit
  to this server.`; `{0}` is the client address). `machine_entry_rejection_response` is the text Exchange uses for
  entries it adds itself (sender reputation); exmail has none, so the setting is kept for the cmdlet's sake but unused.
* An entry is `ip_address` or `ip_range` (CIDR, or `first-last`), optionally with `expiration_time` (RFC 3339, UTC when
  no offset; default never); expired entries are ignored, so they need no clean-up.
* IP Block List Providers (`[[antispam.block_list_providers]]`, `Add-IPBlockListProvider`): the client's IPv4 address
  is looked up as `<reversed address>.<lookup_domain>` in priority order (smaller first, at most 25 providers). A
  provider matches on `any_match`, a `bitmask_match` (compared byte by byte, as the original does, with an answer
  byte sharing at least one set bit) or `ip_addresses_match` (the answer is in the list). Without any of the three it
  matches nothing. The answer is `550 5.7.107 <rejection_response>`, by default `Recipient not on bypass list, your IP
  has been found on a block list`; `{0}` is the address, `{1}` the provider name, `{2}` the lookup domain.
  `[antispam.ip_block_list_providers] bypassed_recipients` lists addresses that are exempt; when only some recipients
  are exempt the others are refused individually.
* DNS lookups use the `[dns]` settings (see `docs/dns.md`). A lookup that fails counts as "not listed".

## Recipient Filter (`[antispam.recipient_filter]`)

At `RCPT TO`: a recipient on `blocked_recipients` (with `block_list_enabled`) and an unknown recipient of an accepted
domain (`recipient_validation_enabled`) are refused with
`550 5.1.10 RESOLVER.ADR.RecipientNotFound; Recipient <address> not found by SMTP address lookup`. With the agent
off, or `recipient_validation_enabled = false` (the recipient is accepted and the NDR follows), the built-in text of
exmail is used (`... Recipient not found by SMTP address lookup`, without the address).

## Sender Filter (`[antispam.sender_filter]`)

`blocked_senders`, `blocked_domains` (exactly that domain) and `blocked_domain_and_subdomains`. The envelope sender and
the header senders (`Sender`, `From`) are both checked. A blank envelope sender is blocked while
`blank_sender_blocking_enabled` and the message names no sender in its headers either. The answer is

    554 5.7.105 SenderFilterAgent; Sender denied as sender's email address is on SenderFilterConfig list

(`action = "StampStatus"` instead accepts the message and records the result). The per-recipient lists of
`Get-MailboxJunkEmailConfiguration` also count: a recipient whose `BlockedSendersAndDomains` contain the sender does not
receive the message, `recipient_blocked_sender_action` (`Reject`, `Delete`) decides how that is answered if no one else
gets it, and a sender on the recipient's `TrustedSendersAndDomains` (or a recipient on `TrustedRecipientsAndDomains`)
is not blocked.

## Sender ID (`[antispam.sender_id]`)

SPF (RFC 4408, with the limits of the original: 10 DNS-querying terms, 10 validations, 10 PTR names) of the Purported
Responsible Address (RFC 4407, from `Resent-Sender`/`Resent-From`, `Sender`, `From`). The header block is

    X-MS-Exchange-Organization-PRD: <domain of the PRA>
    X-MS-Exchange-Organization-SenderIdResult: Pass|Neutral|SoftFail|Fail|None|TempError|PermError
    Received-SPF: <result> (<this host>: <explanation>) receiver=...; client-ip=...; helo=...;

and `SID:SenderIDStatus <result>` goes into `X-MS-Exchange-Organization-Antispam-Report`. `spoofed_domain_action` and
`temp_error_action` are `StampStatus` (default), `Reject` or `Delete`:

| Case | Reject answer |
|---|---|
| Fail | `550 5.7.1 Sender ID (PRA) Not Permitted` (with ` - <explanation>` when the domain published `exp=`) |
| Malformed PRA domain | `550 5.7.1 Sender ID (PRA) Malformed Domain` |
| Domain does not exist | `550 5.7.1 Sender ID (PRA) Domain Does Not Exist` |
| Temporary DNS error | `450 4.4.3 Sender ID check is temporarily unavailable` |
| No PRA in the message | `550 5.7.108 SenderIdAgent; Missing purported responsible address` |

`Delete` answers `250 2.6.0 <message-id> Queued mail for delivery` and drops the message. `bypassed_recipients` and
`bypassed_sender_domains` exempt mail from the check, which then is not stamped either.

## Content Filter (`[antispam.content_filter]`)

The message gets an SCL, stamped as `X-MS-Exchange-Organization-SCL: <n>` and `X-MS-Exchange-Organization-PCL: 2`
with `CW:CustomList` in the Antispam-Report when a custom word decided it. Then, in this order (as
`ContentFilterAgent` does):

* `scl_delete_enabled` and SCL at or above `scl_delete_threshold` (default 9): the message is accepted
  (`250 2.6.0 ... Queued mail for delivery`) and dropped.
* `scl_reject_enabled` (default on) and SCL at or above `scl_reject_threshold` (default 7):
  `550 5.7.1 Message rejected as spam by Content Filtering.` (`rejection_response` changes the text).
* `scl_quarantine_enabled` and SCL at or above `scl_quarantine_threshold` (default 9): the message is delivered to the
  Inbox of the `quarantine_mailbox` (which must exist; if not, the message is delivered normally).

Bypass: `bypassed_senders`, `bypassed_sender_domains` (`contoso.com`, or `*.contoso.com` for the domain and its
subdomains), `bypassed_recipients`, the IP allow list, and the recipients' own safe lists
(`TrustedSendersAndDomains`, `TrustedRecipientsAndDomains`; they are ignored when Sender ID said `Fail`, because the
sender could be forged). A bypassed copy is stamped SCL -1. When only some recipients bypass, the others get the
verdict individually.

Custom words (`[[antispam.content_filter.phrases]]`, `Add-ContentFilterPhrase`): a phrase matches whole words,
case-insensitively, with any amount of white space between its words, in the subject and the body. `BadWord` gives
SCL 9, `GoodWord` SCL 0, and a good word wins over a bad one. This was calibrated against Exchange 2019 on the lab.

## Junk E-mail rule

Delivery to a local mailbox applies the rule of the store driver to every message, whether or not the agents are
installed:

1. mail with SCL -1 (authenticated, internal, bypassed), a quarantine copy, and a mailbox with `Enabled: false` skip
   the rule;
2. a sender address in `TrustedSendersAndDomains`, a contact of the mailbox (with `ContactsTrusted`) or an address in
   `TrustedRecipientsAndDomains` among the To/Cc recipients is never junk;
3. a sender address in `BlockedSendersAndDomains` is junk;
4. a trusted sender or recipient domain is not junk;
5. otherwise junk when the SCL stamped on the message is above `scl_junk_threshold` (default 4; mail without an SCL
   is not junk because of it) or the sender's domain is blocked. With `TrustedListsOnly` the SCL test becomes "the
   sender is an SMTP address": everything not trusted is junk.

The mailbox configuration is the account config `junk_email`, a JSON object with the properties of
`Get-MailboxJunkEmailConfiguration`:

```json
{"Enabled": true, "TrustedListsOnly": false, "ContactsTrusted": false,
 "TrustedSendersAndDomains": ["friend@example.net", "partner.example"],
 "BlockedSendersAndDomains": ["spammer@example.org"],
 "TrustedRecipientsAndDomains": ["list@example.com"]}
```

A missing config is the default above (rule on, nothing listed).

## Not implemented (gaps)

* **SmartScreen.** Exchange scores message text with a proprietary engine and data files that are not available and
  not reproduced; faking a score would be worse than none. The Content Filter therefore only knows the custom word
  list: SCL is 0 for everything else, so `scl_*_threshold` act on 0, 9 (bad word) and -1 only. The Antispam-Report
  carries no `DV:` part, and PCL is stamped as `2` (the value Exchange 2019 stamps on the lab without SmartScreen
  data). Settings that only tune SmartScreen do not exist here.
* **Protocol Analysis** (sender reputation, `ProtocolAnalysisAgent`) needs the Microsoft reputation service and the
  Sender Reputation data; not implemented.
* The Junk E-mail rule matches blocked domains exactly; the original compares by substring.
* Partial refusals (some recipients bypass, some do not) are reported to the sender by a delivery status
  notification, not within the SMTP transaction.

## Follow-ups

* EWS `MarkAsJunk`, `GetMailboxJunkEmailConfiguration` / `SetMailboxJunkEmailConfiguration` (in the junk-mail options
  of OWA and Outlook) should read and write the `junk_email` account config: `crates/ex-ews`.
* Outlook's Junk E-mail Options dialog stores the lists in a hidden rule/FAI message (`IPM.Configuration.JunkEmail`
  and the `ExtendedRule` that implements it); syncing it to and from `junk_email` belongs to `crates/ex-mapi`.
* There is no `exmail` CLI to edit `junk_email` yet (the store API, `Store::set_config(account, "junk_email", ..)`,
  is what the EWS and MAPI paths will use).

## The lab

The behaviour above was checked against the lab Exchange (192.0.2.104). On the lab `Install-AntiSpamAgents.ps1` was
run and the transport service restarted; the agents stay installed. Test settings (custom phrases, a disabled
`SCLRejectEnabled`) were put back to the defaults. Mail was only sent between `reatest1@contoso.com` and
`reatest2@contoso.com` and to the test domains of the probes.
