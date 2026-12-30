# exmail behind HAProxy

HAProxy terminates TLS for HTTPS (443) and forwards plain HTTP to exmail. The mail ports are either exposed
by exmail directly, or passed through HAProxy in `mode tcp` (TLS and STARTTLS then end at exmail, and HAProxy
tells exmail the real client address with the PROXY protocol).

```
                      HAProxy                                   exmail
Outlook/phones --443-> TLS ends here ---- HTTP + X-Forwarded-* -> [listen] http  127.0.0.1:8080
mail clients ---25/587/465/143/993/110/995 (tcp, send-proxy-v2)-> [listen] smtp .. pop3s on 127.0.0.1:25xx/5xxx
```

The configuration below is what the repository tests run (`tests/e2e/run.py --haproxy` extracts the block
and only moves the ports; a Ping held 60 s passes, and with `timeout server 50s` it fails with 504, as it should). Host names: `mail.example.com` is exmail's `hostname`, `autodiscover.example.com`
is the Autodiscover name; change them and the certificate path.

## What exmail needs to know

```toml
hostname = "mail.example.com"
domains = ["example.com"]

[listen]
# https = ...           # not needed: HAProxy terminates TLS. Keep it if you also want direct access.
http = "127.0.0.1:8080" # plain HTTP for HAProxy; see "Security" below
# Mail ports that pass through HAProxy (PROXY protocol): bind them to loopback or a private address.
smtp        = "127.0.0.1:2525"
submission  = "127.0.0.1:5587"
submissions = "127.0.0.1:5465"
imap        = "127.0.0.1:5143"
imaps       = "127.0.0.1:5993"
pop3        = "127.0.0.1:5110"
pop3s       = "127.0.0.1:5995"

[tls]                   # the same certificate HAProxy uses; exmail needs it for STARTTLS/STLS and 465/993/995
cert = "/etc/exmail/fullchain.pem"
key  = "/etc/exmail/privkey.pem"

[proxy]
trusted = ["127.0.0.1"]   # HAProxy's address as exmail sees it: IPv4/IPv6 addresses or CIDRs ("10.0.1.0/24", "fd00::/8")
proxy_protocol = ["smtp", "submission", "submissions", "imap", "imaps", "pop3", "pop3s"]
```

`[proxy]` rules, all checked when the configuration is loaded (a typo stops exmail from starting):

* **`trusted`** are the proxies. Only a TCP peer in this list can name the real client: through `X-Forwarded-For` /
  `X-Forwarded-Proto` on HTTP, or through a PROXY header on the mail ports. Everybody else's claims are ignored.
* **`proxy_protocol`** lists mail listeners by their `[listen]` name (`smtp`, `submission`, `submissions`, `imap`,
  `imaps`, `pop3`, `pop3s`). Such a listener reads a PROXY protocol **v1 or v2** header before anything else (before
  the TLS handshake on 465/993/995) and uses its source address as the client address everywhere: SMTP
  `Received:` and `X-Originating-IP:` headers, the greeting, and the "authentication failed" log lines of SMTP,
  IMAP and POP (and so any fail2ban-style tooling that reads the log).
  * The peer must be in `trusted`; anyone else is closed at once (logged as a warning).
  * The header is **required**. A trusted peer that sends none, a malformed or oversized one, or one that takes
    longer than 5 seconds is closed. Serving header-less connections from a trusted peer "with its own address" was
    rejected because it cannot be told apart safely: SMTP, IMAP and POP clients wait for the server's banner, so
    the only signal would be a timeout, and TLS clients would be misread. Give the direct listeners their own
    port or address instead (see below).
  * v2 `LOCAL` and v1 `UNKNOWN` (HAProxy health checks with `check-send-proxy`) are accepted and the connection is
    served with the proxy's own address, as the specification says.
* A listener is either proxied or direct. To expose, for example, port 25 directly and everything else through
  HAProxy, leave `smtp` out of `proxy_protocol` and bind it to the public address; HAProxy simply has no `25` frontend.
* The `Received:` line's "by" address is exmail's own address on the proxy-facing interface.

### HTTP client address

On every HTTP listener, when the TCP peer is in `trusted`:

* the client address is the **rightmost `X-Forwarded-For` entry that is not itself trusted**. A client cannot forge
  entries to the left of what HAProxy appended. An unparsable entry ends the search and the address closest to it that
  can be vouched for is used; a header-less request from a trusted proxy is attributed to the proxy;
* the scheme is the rightmost `X-Forwarded-Proto` (`https`/`http`).

For other peers both headers are ignored. The client address is available to every protocol handler as the
`ex_http::proxy::ClientInfo` request extension and is used in logs (run with `RUST_LOG=debug` for a line per request;
failed Basic logins always log it).

### Security: the plain-HTTP listener

Basic credentials travel through `[listen] http` unencrypted. So that they never arrive in clear text from arbitrary
clients, the plain-HTTP listener answers **403 Forbidden** to any request whose TCP peer is neither loopback nor in
`[proxy] trusted` (the TLS listener `https` has no such rule). This is a second line of defence: still bind `http`
to loopback or a private address and let the firewall (below) decide who may connect. Do not put a proxy's address in
`trusted` unless you control it; it can claim any client address.

If HAProxy runs on another host, bind `http` to the private interface (`http = "10.0.0.2:8080"`) and trust that host
(`trusted = ["10.0.0.5"]`).

### Health checks

Without credentials, exmail answers `GET`/`HEAD` of `/healthcheck` and of Exchange's per-virtual-directory probes
`/owa/`, `/ews/`, `/Microsoft-Server-ActiveSync/`, `/mapi/`, `/autodiscover/`, `/oab/` + `healthcheck.htm`
(case-insensitive) with `200` and the body `200 OK<br/>mail.example.com` (Exchange: `200 OK<br/>` and the server
name; here the configured hostname) when the mailbox database answers a trivial query within one second, and
`503 Service Unavailable` otherwise. Nothing else is revealed. On the plain-HTTP listener the usual 403 rule applies
first.

### Long requests

exmail itself never cuts off a request: there is no response, idle or write timeout in its HTTP stack, so EAS Ping
(up to 59 minutes), EWS streaming notifications (up to 30 minutes) and MAPI notification waits just stay open. The only
limit is a 60 second timeout for a client to send a request head, which also closes idle keep-alive connections
after 60 seconds. HAProxy therefore has to be given long timeouts for those paths (below), and its
`timeout http-keep-alive` must stay under 60 s so HAProxy, not exmail, closes idle connections.

## haproxy.cfg

```haproxy
global
    log stdout format raw local0
    maxconn 20000
    ssl-default-bind-options ssl-min-ver TLSv1.2 no-tls-tickets

defaults
    log global
    option dontlognull
    timeout connect 5s

# ---------------------------------------------------------------- HTTPS (443): TLS ends here

frontend https
    mode http
    option httplog
    bind :443 ssl crt /etc/haproxy/certs/mail.example.com.pem alpn http/1.1
    bind [::]:443 v6only ssl crt /etc/haproxy/certs/mail.example.com.pem alpn http/1.1

    timeout client 60s
    timeout http-request 30s
    timeout http-keep-alive 30s

    # Whatever the client sent in these is not believed; HAProxy sets them (option forwardfor appends the client address).
    http-request del-header X-Forwarded-For
    http-request set-header X-Forwarded-Proto https

    # Long-lived requests (ActiveSync Ping/Sync, EWS streaming/pull notifications, MAPI NotificationWait and PENDING)
    # may be silent for up to an hour: the client and server timeouts for them are 60 minutes.
    acl host_autodiscover hdr(host),field(1,:) -i autodiscover.example.com
    acl path_autodiscover path_beg -i /autodiscover
    acl path_long path_beg -i /microsoft-server-activesync /ews /mapi
    http-request set-timeout client 3600s if path_long !host_autodiscover
    use_backend exmail_autodiscover if host_autodiscover || path_autodiscover
    use_backend exmail_long if path_long
    default_backend exmail_web

# Autodiscover (autodiscover.example.com and /autodiscover): short requests.
backend exmail_autodiscover
    mode http
    http-reuse never
    option forwardfor
    timeout server 60s
    option httpchk
    http-check send meth GET uri /autodiscover/healthcheck.htm ver HTTP/1.1 hdr Host mail.example.com
    http-check expect status 200
    server exmail 127.0.0.1:8080 check inter 5s fall 3 rise 2

# ActiveSync, EWS and MAPI/HTTP: long polls. No compression and no response buffering anywhere (do not add
# `compression` or `filter` lines here: MAPI/HTTP streams its PENDING keep-alives).
backend exmail_long
    mode http
    http-reuse never
    option forwardfor
    timeout server 3600s
    timeout tunnel 3600s
    option httpchk
    http-check send meth GET uri /healthcheck ver HTTP/1.1 hdr Host mail.example.com
    http-check expect status 200
    server exmail 127.0.0.1:8080 check inter 5s fall 3 rise 2

# Everything else (OAB, root, ...).
backend exmail_web
    mode http
    http-reuse never
    option forwardfor
    timeout server 60s
    option httpchk
    http-check send meth GET uri /healthcheck ver HTTP/1.1 hdr Host mail.example.com
    http-check expect status 200
    server exmail 127.0.0.1:8080 check inter 5s fall 3 rise 2

# ---------------------------------------------------------------- mail ports: plain TCP, PROXY protocol v2
# TLS and STARTTLS are exmail's. check-send-proxy lets the TCP health check pass exmail's "header first" rule.

frontend smtp
    mode tcp
    option tcplog
    bind :25
    timeout client 10m
    default_backend exmail_smtp
backend exmail_smtp
    mode tcp
    timeout server 10m
    server exmail 127.0.0.1:2525 send-proxy-v2 check check-send-proxy inter 10s

frontend submission
    mode tcp
    option tcplog
    bind :587
    timeout client 10m
    default_backend exmail_submission
backend exmail_submission
    mode tcp
    timeout server 10m
    server exmail 127.0.0.1:5587 send-proxy-v2 check check-send-proxy inter 10s

frontend submissions
    mode tcp
    option tcplog
    bind :465
    timeout client 10m
    default_backend exmail_submissions
backend exmail_submissions
    mode tcp
    timeout server 10m
    server exmail 127.0.0.1:5465 send-proxy-v2 check check-send-proxy inter 10s

# IMAP IDLE connections are kept for up to 30 minutes by clients (RFC 2177: re-issue before 29 minutes).
frontend imap
    mode tcp
    option tcplog
    bind :143
    timeout client 35m
    default_backend exmail_imap
backend exmail_imap
    mode tcp
    timeout server 35m
    server exmail 127.0.0.1:5143 send-proxy-v2 check check-send-proxy inter 10s

frontend imaps
    mode tcp
    option tcplog
    bind :993
    timeout client 35m
    default_backend exmail_imaps
backend exmail_imaps
    mode tcp
    timeout server 35m
    server exmail 127.0.0.1:5993 send-proxy-v2 check check-send-proxy inter 10s

frontend pop3
    mode tcp
    option tcplog
    bind :110
    timeout client 35m
    default_backend exmail_pop3
backend exmail_pop3
    mode tcp
    timeout server 35m
    server exmail 127.0.0.1:5110 send-proxy-v2 check check-send-proxy inter 10s

frontend pop3s
    mode tcp
    option tcplog
    bind :995
    timeout client 35m
    default_backend exmail_pop3s
backend exmail_pop3s
    mode tcp
    timeout server 35m
    server exmail 127.0.0.1:5995 send-proxy-v2 check check-send-proxy inter 10s
```

Notes:

* `option forwardfor` appends the client address to `X-Forwarded-For`; the `del-header` in the frontend removes whatever
  a client sent first (exmail would ignore forged entries anyway, see above).
* **`http-reuse never`** gives every client connection its own connection to exmail. NTLM and Kerberos sign in a
  *connection*, not a request (Outlook relies on it): a proxy that sends another client's request over a connection
  that is already signed in would have it served as the first user. The same holds for any other proxy in front of
  exmail: turn upstream connection pooling off (nginx: no `keepalive` in the `upstream` block, or `ntlm` with NGINX
  Plus). As a second line of defence exmail drops the sign-in of a connection when the client address the proxy
  reports changes, but two clients behind one NAT address look the same to it.
* `http-request set-timeout client` raises the client timeout only for the long-poll paths. The server timeout of the
  backend must be at least as long as the longest hold: ActiveSync's `HeartbeatInterval` is at most 59 minutes (3540 s).
  Autodiscover, OAB and the rest keep the short timeouts. The server timeout does not apply to the health check.
* **Do not add `compression algo ...`** to these backends, and do not enable `option http-buffer-request` or any
  filter that holds the response: the long-polling responses must reach the client as they are produced.
* `option httpchk` marks exmail down (and HAProxy answers 503) when its store stops answering; the health check does
  not need credentials.
* HAProxy answers HTTP/2 only if you add `h2` to `alpn`; exmail speaks HTTP/1.1 behind it and so do Exchange clients
  (EAS, EWS and MAPI/HTTP use HTTP/1.1), so `alpn http/1.1` is deliberate.
* With HAProxy on the same host as exmail, exmail's own `https` listener and the mail ports on their standard numbers
  conflict with HAProxy's `bind`s; that is why the example has exmail on 8080 and 25xx/5xxx.
* If you give HAProxy a stats socket, runtime API or `nbthread`, that is independent of exmail.

## Certificates

Clients validate the certificate HAProxy presents on 443, and the one exmail presents on 465/993/995 and after
STARTTLS/STLS on 25/587/143/110. Use **one certificate for both** with `mail.example.com` and
`autodiscover.example.com` as names (SAN), so Outlook and phones see the same identity everywhere.

* HAProxy wants certificate chain and key in **one PEM file** (`cat fullchain.pem privkey.pem`).
* exmail wants them separately: `[tls] cert` (the full chain) and `key`.
* Both reload without dropping connections. HAProxy: `systemctl reload haproxy`. exmail: `systemctl reload exmail`
  (the unit's `ExecReload` sends `SIGHUP`, or `kill -HUP $(pidof exmail)`): the certificate and key are read again and
  used for **every** TLS listener (HTTPS, and the mail ports' implicit TLS and STARTTLS/STLS) from the next handshake
  on. Connections already open keep the certificate they negotiated and are not touched. If the new files cannot be
  loaded (missing file, bad PEM, key that does not belong to the certificate) exmail logs
  `TLS certificate NOT reloaded; keeping the previous one` at error level and goes on with the old certificate.
  As a safety net exmail also checks the two files once a minute and reloads when their size or modification time
  changed, so a replacement without the reload is picked up within a minute; a half-finished renewal (new certificate, old
  key) is refused until the key arrives. The CA and revocation list files of `[eas_client_cert]` are reloaded in the same
  way (`client certificate CA and revocation lists reloaded`).

Installing a certificate your administrator or CA gave you (`fullchain.pem`: the certificate followed by its
intermediates, `privkey.pem`: its key), as root; run it again for every renewed certificate:

```sh
cert=/path/to/fullchain.pem; key=/path/to/privkey.pem
install -d -m 0750 -g haproxy /etc/haproxy/certs
umask 077
cat "$cert" "$key" > /etc/haproxy/certs/mail.example.com.pem.new
chgrp haproxy /etc/haproxy/certs/mail.example.com.pem.new
chmod 0640 /etc/haproxy/certs/mail.example.com.pem.new
mv /etc/haproxy/certs/mail.example.com.pem.new /etc/haproxy/certs/mail.example.com.pem
install -m 0600 -o exmail "$key" /etc/exmail/privkey.pem      # key first: a certificate never meets the wrong key
install -m 0644 -o exmail "$cert" /etc/exmail/fullchain.pem
haproxy -c -f /etc/haproxy/haproxy.cfg
systemctl reload haproxy
systemctl reload exmail
```

`systemctl reload exmail` needs `ExecReload=/bin/kill -HUP $MAINPID` in the unit (`deploy/exmail.service` has it).
Check the result with `journalctl -u exmail -n 5` (`TLS certificate reloaded`) and
`openssl s_client -connect mail.example.com:993 -servername mail.example.com </dev/null 2>/dev/null | openssl x509 -noout -enddate`.

The certificate must name `mail.example.com` and, as a SAN entry, `autodiscover.example.com`; the administrator gets it
from the organization's certificate authority (on Exchange it is the one assigned to the IIS and SMTP services).

## Firewall

* Open to the world: 443 and the mail ports you serve (25, 587, 465, 143, 993, 110, 995), all on HAProxy.
* exmail's `http` listener (8080 above) and the PROXY-protocol mail listeners must be reachable by HAProxy only. On one
  host, bind them to `127.0.0.1` as shown; on separate hosts, bind to the private address and allow only HAProxy, e.g.
  with nftables on the exmail host:

  ```
  table inet filter {
    chain input {
      type filter hook input priority 0; policy drop;
      iif lo accept
      ct state established,related accept
      ip saddr 10.0.0.5 tcp dport { 8080, 2525, 5587, 5465, 5143, 5993, 5110, 5995 } accept
    }
  }
  ```
* exmail enforces the same by itself (403 on plain HTTP and a closed connection on PROXY ports for peers outside
  `[proxy] trusted`), but a firewall keeps strangers from even reaching those parsers.
* Mail leaves exmail directly, not through HAProxy: the sending address (SPF, PTR) is the exmail host's; see
  `docs/dns.md`. For SPF on incoming mail exmail needs the real client address, which is why port 25 should use the
  PROXY protocol behind HAProxy.
* Do not expose a PROXY-protocol port and also list the internet in `trusted`: whoever is trusted can claim any
  client address.

## Checking it

```sh
curl -si http://127.0.0.1:8080/healthcheck                      # 200, "200 OK<br/>mail.example.com"
curl -s  https://mail.example.com/owa/healthcheck.htm           # same, through HAProxy
journalctl -u exmail | grep 'authentication failed'              # shows client=<real address> (HTTP) or peer=<real address:port> (SMTP, IMAP, POP)
tests/e2e/.venv/bin/python tests/e2e/run.py --haproxy           # whole e2e suite through a private HAProxy, plus 60 s+ long polls
```
