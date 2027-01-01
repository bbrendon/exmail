# DNS records for exmail

Everything a mail domain needs in DNS so that mail arrives, clients configure themselves, and mail you send is
accepted by Gmail, Microsoft 365 and the rest. The examples use:

| What | Value |
|---|---|
| mail domain | `example.com` |
| exmail host name (`hostname` in `exmail.toml`) | `mail.example.com` |
| public IPv4 / IPv6 of the server (or of HAProxy in front of it) | `203.0.113.10` / `2001:db8:10::10` |
| address that **sends** mail to the internet (see "SPF") | `203.0.113.10` |

Change the names and addresses; keep the structure. Each section ends with the `dig` command that shows whether it
is in place. Run the checks against your own resolver and, once records are live, against a public one
(`dig @1.1.1.1 ...`) to see what the rest of the world sees.

| Record | Needed for | Required |
|---|---|---|
| [MX](#mx-incoming-mail) | other servers delivering to you | yes |
| [A / AAAA](#a-aaaa-the-hosts) `mail`, `autodiscover` | everything below | yes |
| [Autodiscover](#autodiscover-outlook-phones-thunderbird) CNAME / SRV | clients finding the server | yes for Outlook and phones |
| [SPF](#spf-who-may-send-for-the-domain) | being believed when you send | effectively yes |
| [DKIM](#dkim-the-signature-of-your-domain) | proving that mail comes from your domain | recommended |
| [DMARC](#dmarc-what-receivers-do-with-forged-mail) | telling receivers what to do with forged mail | recommended |
| [PTR](#reverse-dns-ptr-and-the-helo-name) | receivers accepting your connections | yes |

"Effectively yes": nothing breaks without them, but many receivers reject or junk mail from domains without SPF and
from addresses without a matching PTR. These are the records an on-premises Exchange 2016/2019 server needs too.

DKIM and DMARC go beyond Exchange Server, which has neither. Large mail providers expect both, above all from domains that send
many messages. exmail signs outgoing mail and checks incoming mail when you turn it on (`docs/dkim.md`, `docs/dmarc.md`).

---

## MX: incoming mail

```
example.com.        3600  IN  MX  10  mail.example.com.
```

The target must be a **host name with an A/AAAA record**, never a CNAME and never an IP address. One MX is enough for
one server; a second, lower-priority MX that points at a server which cannot deliver to your mailboxes causes
trouble (mail piles up there and spammers like backup MXes). Without MX, senders fall back to the A record of the
domain, which is not what you want.

```sh
dig +short MX example.com
dig +short A mail.example.com; dig +short AAAA mail.example.com
nc -v mail.example.com 25            # 220 mail.example.com Microsoft ESMTP MAIL Service ready at ...
```

## A, AAAA: the hosts

```
mail.example.com.          300  IN  A     203.0.113.10
mail.example.com.          300  IN  AAAA  2001:db8:10::10
autodiscover.example.com.  300  IN  CNAME mail.example.com.
```

* `mail.example.com` is the name clients connect to (IMAP, SMTP submission, EWS, ActiveSync, MAPI) and the name in
  the `Received:` lines. It must be the `hostname` of `exmail.toml`.
* If you publish an AAAA record, the server must actually listen on and send from that IPv6 address, and the PTR and
  SPF must cover it (below). If you are not sure, publish IPv4 only.
* One certificate for `mail.example.com` **and** `autodiscover.example.com` (two SAN entries) serves everything
  (see `docs/haproxy.md`, "Certificates").

```sh
dig +short A mail.example.com
dig +short CNAME autodiscover.example.com
openssl s_client -connect mail.example.com:465 -servername mail.example.com </dev/null 2>/dev/null | openssl x509 -noout -subject -ext subjectAltName
```

## Autodiscover: Outlook, phones, Thunderbird

Clients look for `https://example.com/autodiscover/autodiscover.xml`, then
`https://autodiscover.example.com/autodiscover/autodiscover.xml`, and finally an SRV record. exmail answers on the
second. Publish the CNAME (above) **and** the SRV record, which also works when a client cannot reach the first two:

```
_autodiscover._tcp.example.com.  3600  IN  SRV  0 0 443 mail.example.com.
```

The certificate must cover the name the client ends up at (`autodiscover.example.com`, or `mail.example.com` for
the SRV case; Outlook asks the user to confirm a redirect to a different host name). Add the same records for each
additional mail domain; the CNAME can point at the same `mail.example.com`.

```sh
dig +short CNAME autodiscover.example.com
dig +short SRV _autodiscover._tcp.example.com
curl -si -u user@example.com https://autodiscover.example.com/autodiscover/autodiscover.xml -d '' | head -3   # 401 or XML, not a TLS error
```

## SPF: who may send for the domain

SPF lists the IP addresses allowed to send mail whose envelope sender (`MAIL FROM`) is in your domain. The address
that counts is the one **the receiving server sees connecting**: the machine exmail's queue connects from (or its NAT
address), **not** HAProxy's. HAProxy in front of exmail only handles *incoming* connections; exmail delivers outgoing
mail itself, straight to the recipients' MX, from the host's default route.

```
example.com.   3600  IN  TXT  "v=spf1 mx ip4:203.0.113.10 ip6:2001:db8:10::10 -all"
```

* `mx` authorizes the addresses of your MX hosts; add `ip4:` / `ip6:` entries for every other address mail can
  leave from (a different egress NAT address, a second server, a smarthost: `include:_spf.smarthost.example`).
* **Start with `~all`** (soft fail) while you check that nothing legitimate is missing, switch to `-all` afterwards.
* Bounces and some automatic mails have an empty envelope sender, for which receivers check the **HELO name**. Give
  the host name its own record: `mail.example.com. 3600 IN TXT "v=spf1 a -all"`.
* One SPF record per name (two `v=spf1` TXT records are an error) and at most 10 DNS-querying terms (`include`, `a`,
  `mx`, `exists`, `redirect`).

```sh
dig +short TXT example.com | grep spf1
dig +short TXT mail.example.com | grep spf1
```

### Incoming SPF checks

Mail received on port 25 is checked against the sender's SPF record in two places, both off by default:

* The **Sender ID agent** (`[antispam] enabled = true`, see `docs/antispam.md`) works like Exchange's: it checks the
  Purported Responsible Address and stamps `X-MS-Exchange-Organization-SenderIdResult` and `Received-SPF`; by default it
  never refuses.
* The **DMARC checks** (`Set-AntiPhishPolicy -Enabled '$true'`, see `docs/dmarc.md`) check the envelope sender, together with DKIM and
  the DMARC policy of the sender's domain, and write the results into an `Authentication-Results` header.

Behind HAProxy the client address is the one in the PROXY protocol header (`docs/haproxy.md`); without PROXY
on port 25 behind a proxy every message would look like it came from the proxy.

## DKIM: the signature of your domain

`exmail New-DkimSigningConfig example.com '$true'` makes a key and shows the record to publish:

```
selector1._domainkey.example.com.   3600  IN  TXT  "v=DKIM1; k=rsa; p=MIIBIjANBgkqh..."
```

Publish the record first and turn signing on afterwards (`docs/dkim.md`). A signature whose key cannot be found is worth nothing
to the receiver, so `Set-DkimSigningConfig` refuses to enable signing until the record is there. A later change of the key uses a
second record, `selector2._domainkey.example.com`.

```sh
dig +short TXT selector1._domainkey.example.com
exmail Get-DkimSigningConfig                                    # compares the published records with the keys
exmail Set-DkimSigningConfig example.com -Enabled '$true'
```

## DMARC: what receivers do with forged mail

DMARC tells receivers what to do with mail that carries your domain in From but passes neither SPF nor DKIM for it:

```
_dmarc.example.com.   3600  IN  TXT  "v=DMARC1; p=none; rua=mailto:dmarc@example.com"
```

* Start with **`p=none`**: nothing changes for your mail, and receivers send daily reports to the `rua` address that show who
  sends in the name of your domain.
* When everything legitimate passes, go on to `p=quarantine` (junk) and then `p=reject`. Newsletter services and
  applications that send for your domain need their own SPF entry or DKIM key before that.
* This record is about mail that **claims to be from you**. What exmail does with the policies of other domains is set
  with `Set-AntiPhishPolicy` (`docs/dmarc.md`). Neither exmail nor Exchange Online has a cmdlet for the record itself.

```sh
dig +short TXT _dmarc.example.com
```

## The resolver

Exchange's transport service resolves MX and A records with the DNS servers of the network adapter, or with the
servers of `Set-TransportService -ExternalDNSServers` when `ExternalDNSAdapterEnabled` is false. `[dns]` carries the
same three settings, and the queue's MX lookups, the DNS block list providers and the Sender ID checks use them:

```toml
[dns]
# external_dns_adapter_enabled = true             # true: the system's resolver (/etc/resolv.conf)
# external_dns_servers = ["10.0.0.53", "[2001:db8::53]:53"]   # used when the adapter setting is false
# external_dns_protocol_option = "Any"            # Any | UseUdpOnly | UseTcpOnly
```

## Reverse DNS (PTR) and the HELO name

Receiving servers look up the PTR record of the connecting address and expect it to match the name the sender
announces in `EHLO`. exmail announces `hostname` from `exmail.toml`, so:

```
10.113.0.203.in-addr.arpa.   IN PTR  mail.example.com.          ; for 203.0.113.10
mail.example.com.            IN A    203.0.113.10               ; and back: forward-confirmed
```

* The PTR is **not in your zone**: ask whoever owns the address block (your hosting or ISP; most have a control panel
  field "reverse DNS").
* It belongs to the address **mail leaves from** (the egress IP of the exmail host, see "SPF"), and the same name must
  be `hostname`. For IPv6 set the `ip6.arpa` PTR as well, or do not publish AAAA.
* Port 25 outbound must be open from that host (many clouds and home ISPs block it by default).

```sh
dig +short -x 203.0.113.10                  # mail.example.com.
dig +short A $(dig +short -x 203.0.113.10)  # 203.0.113.10
```

---

## Migrating from Exchange 2016: order of changes

DNS changes spread as slowly as the TTLs of the records they replace. Plan around those, and switch MX **last**.

1. **Days ahead:** lower the TTL of `MX`, `autodiscover` (CNAME/SRV), the `mail` A/AAAA and the SPF TXT to 300 s, then
   wait for the *old* TTL to pass (24-48 h if it was a day). Nothing else changes yet.
2. **Prepare, nothing visible:** set the PTR of the new outbound IP; add the new server's address to SPF **next to**
   the old (`v=spf1 mx ip4:<old> ip4:<new> ~all`).
3. **Migrate mailboxes** (`ex-migrate`, `docs/migration.md`). Test the new server by pointing a test client's hosts
   file at it; lower TTLs make mistakes cheap.
4. **Clients:** switch `autodiscover` and `mail` (A/AAAA, CNAME, SRV) to the new server once its mailboxes are
   complete. Outlook and phones follow Autodiscover and reconnect.
5. **MX last:** change `MX` to the new host only when the mailboxes on it are the ones that receive. Until the old
   TTL runs out some senders still deliver to Exchange; keep it running (and forwarding or draining its queues) for at
   least two days. Check `dig +short MX example.com @1.1.1.1` and watch the new server's log for inbound connections.
6. **Afterwards:** remove the old IP from SPF and switch `~all` to `-all`; raise TTLs back (3600 or more); shut Exchange down.

Roll back by changing MX back (old TTL 300 s makes that quick); mail that arrived on exmail meanwhile stays in its
mailboxes.
