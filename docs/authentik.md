# Authentik sign-in (non-Exchange add-on, off by default)

## Signing in to OWA through Authentik (OpenID Connect)

This is an add-on that Exchange does not have. Without an `[oidc]` section exmail behaves exactly as before:
unauthenticated OWA requests are redirected to Exchange's forms logon page.

With `[oidc]`, a browser that opens `/owa/` without a session is redirected to the identity provider (authorization
code flow with PKCE S256). After the sign-in (and the MFA that Authentik asks for) the browser returns to
`https://<host>/owa/oidc/callback`; exmail validates the ID token, finds the mailbox and starts the same OWA session the
forms logon starts. Logoff (`/owa/logoff.owa`) ends the provider's session too, through its `end_session_endpoint`.

Only OWA is covered. Outlook for Windows, ActiveSync and the other clients keep using the authentication they use today.

### In Authentik

1. Applications, Create with Provider: type **OAuth2/OpenID Provider**.
2. Client type **Confidential**. Copy the client ID and the client secret.
   Grant types: at least **authorization_code** (and refresh_token). A provider created through the API gets an empty
   list, and Authentik then refuses every request with `invalid_request` ("The request is otherwise malformed").
3. Redirect URI (strict): `https://mail.example.com/owa/oidc/callback` (the host name is `hostname` of `exmail.toml`).
4. Scopes: `openid`, `email`, `profile` (the default scope mappings). The ID token must carry the `email` claim; Authentik's
   `email` scope mapping does that. Signing key: any RSA (RS256) or EC P-256 (ES256) key; the default self-signed key is fine.
5. The issuer is `https://auth.example.com/application/o/<slug>/` (the "OpenID Configuration Issuer" of the provider).
   Discovery is read from `<issuer>/.well-known/openid-configuration`.
6. Optional: set the post-logout redirect URI of the provider (strict) to the URL you put in `post_logout_redirect`.

The user's e-mail address in Authentik must be the primary or a proxy address of an exmail mailbox.

### In exmail.toml

```toml
[oidc]
issuer = "https://auth.example.com/application/o/exmail/"
client_id = "Hk3...your client id"
client_secret_file = "/opt/exmail/oidc-client.secret"     # one line; omit for a public client (PKCE only)
# scopes = "openid email profile"                         # default; must include openid
# claim = "email"                                         # default; "preferred_username" is tried when it names no mailbox
# owa_only_oidc = false                                   # true: the forms logon of federated mailboxes is refused
# owa_no_passwords = false                                # true: no password opens /owa/, whatever the mailbox
# post_logout_redirect = "https://mail.example.com/owa/auth/logoff.aspx"
# ca_file = "/opt/exmail/tls/authentik-ca.pem"            # extra CA for the provider (system roots are always used)
```

Keep the secret file readable by the `exmail` user only (`chmod 600`).

### Behaviour

- The mailbox is the one whose primary or proxy SMTP address equals the `claim` value (a value without `@` is completed with the first
  accepted domain of `domains`, the default one, as for every logon name). Shared, room and equipment mailboxes cannot sign in. An unknown user, a failed token check, a state
  mismatch or a provider error shows a generic OWA-styled error page; the reason is only in the log (`info` / `warn`).
- The session is a "private computer" session (`[owa] private_timeout_minutes`), with the normal cookies and canary.
  It ends when the account's password changes, as every OWA session does.
- The requested OWA URL is restored after sign-in; only a plain local path is accepted (never another host).
- `state`, `nonce` and the PKCE verifier are in a signed `HttpOnly; Secure; SameSite=Lax` cookie valid 10 minutes.
- The provider's keys (`jwks_uri`) are cached and downloaded again when a token names an unknown `kid` (at most every 30
  seconds). All requests to the provider verify its TLS certificate (system roots plus `ca_file`) and time out after 10 s.
- `/owa/auth/logon.aspx` stays reachable (a way in when the provider is down) unless `owa_only_oidc = true`, which refuses
  the forms post for mailboxes with the federated marker (`exmail user auth <addr> federated`), even where the marker
  allows the own password for OWA; the answer is the one for a wrong password (redirect to the logon page, `reason=2`).
  Other mailboxes keep the Exchange forms logon. Requests that carry an `Authorization` header (Basic, NTLM) are not redirected.
- `owa_no_passwords = true` makes the provider the only way into `/owa/` for every mailbox: the logon page leads to the provider, its
  post and the `Authorization` header are not evaluated, and a session a password started must sign in again. There is then no way
  into `/owa/` while the provider is down or for a mailbox the provider does not know. Other protocols are not affected.

### The web mail client (`/mail/`)

The same `[oidc]` provider can sign in to the additional web mail client. Off by default; needs the `[oidc]` section:

```toml
[webmail]
enabled = true
oidc = true                  # offer "Sign in with <oidc_name>" on the sign-in page
# oidc_only = true           # no password sign-in at /mail/: the provider is the only way in (default false)
# oidc_name = "Authentik"    # the name on the button
```

Add a second redirect URI to the provider application (strict): `https://mail.example.com/mail/auth/callback`. The button
leads to `/mail/auth/login`; the callback checks the state, exchanges the code, validates the ID token and maps the claim
to a mailbox exactly as OWA does (shared code, `ex_http::oidc`), then starts the normal `/mail/` session. `state`,
`nonce` and the PKCE verifier are kept in memory, tied to a 10 minute `HttpOnly; Secure; SameSite=Lax` cookie. Signing
out of a session that came from the provider also opens its `end_session_endpoint` (with `post_logout_redirect`).

The password form stays by default; `owa_only_oidc = true` refuses it for federated mailboxes only. With
`oidc_only = true` the sign-in page shows only the provider's button and the server refuses every user name and password
at `/mail/` (403, `PasswordLoginDisabled`), whatever the mailbox. It needs `oidc = true`. There is then no way into
`/mail/` while the provider is down or for a mailbox the provider does not know. It covers `/mail/` only: the forms logon
of `/owa/` has its own settings (`owa_only_oidc`, `owa_no_passwords`).

## App passwords for phones

Not an Exchange feature, and invisible until used: a mailbox without app passwords and without the federated marker
behaves exactly as before. iOS Mail (ActiveSync), IMAP/POP/SMTP clients and similar cannot sign in through an
OAuth identity provider such as Authentik, so a mailbox that signs in through it gets one app password per device.

```sh
exmail -c exmail.toml user auth anna@example.com federated        # her own password stops working
exmail -c exmail.toml user app-password add anna@example.com "Anna's iPhone"
#   secret (shown once): dq5pc-bt3nq-r798m-v4rma-ht4j3-k3bx5
exmail -c exmail.toml user app-password list anna@example.com      # id, state, last use and address, never the secret
exmail -c exmail.toml user app-password revoke anna@example.com 1  # effective at once
exmail -c exmail.toml user auth anna@example.com local             # back to a normal mailbox (or: ldap)
```

- **Secret.** 30 characters (about 148 bits) from letters and digits without `i l o 0 1`, shown in six groups of five.
  It is typed as the password with the normal user name (address, alias, `DOMAIN\user`, UPN); dashes, spaces and case
  do not matter for Basic, IMAP, POP and SMTP. Only an Argon2 hash is stored; a lost secret is replaced, not recovered.
- **Protocols.** `--protocols` limits an app password (default: all but `owa`). A secret used on another protocol is
  refused like a wrong password.
- **Federated.** `user auth <mailbox> federated` makes the mailbox's own password (local or AD) fail everywhere; only
  app passwords work for Basic, IMAP, POP, SMTP and NTLM. `--allow-main-password smtp,...` keeps the own password on
  the named protocols. `user auth <mailbox> local|ldap` ends federation. The AD or local password is not touched.
- **NTLM (Outlook: MAPI, EWS, Autodiscover).** Decision: app passwords work with NTLM. The secret is server-generated
  and known at creation, so the NT hash of it is stored per app password (two spellings: with dashes as displayed, and
  without; NTLM sees the typed text exactly, so lower case is required there). The NT hash of a 148-bit random secret
  is not guessable, and it is only usable for that app password's protocols. The own password of a federated mailbox
  gets no NTLM, as AD-sourced mailboxes never did.
- **Failures.** Unknown mailbox, wrong or revoked secret, wrong protocol, a federated mailbox's own password and any
  app password of a mailbox whose AD user is disabled (read by the AD sync from `userAccountControl`, so it applies
  from the next sync, up to `[ldap.sync] interval_secs`; re-enabling clears it the same way) all give the same answer
  as a wrong password. A federated refusal still spends an Argon2 check so timing does not show
  the marker. Verified app passwords are cached for 10 minutes (rechecked against the stored list on every request,
  so a revoke is immediate, also for an Outlook connection that signed in with NTLM earlier); a refused secret is remembered for 60 s, as in [active-directory.md](active-directory.md).
- **Audit.** `list` shows created, last use (at most once a minute per address) and the client address. Secrets and
  hashes are never logged.

## Phones (iOS Mail) and Outlook for Windows through Authentik: Exchange "AD FS modern authentication"

Exchange SE lets iOS Mail (17.6.1+), Outlook for iOS/Android and Outlook for Windows sign in with OAuth against an
on-premises AD FS: the client opens a web page and stores a token instead of a password. exmail implements Exchange's side
unchanged (Auth Server, Bearer challenge, token validation). Authentik plays AD FS, behind a reverse proxy that gives it
AD FS-shaped addresses. Verified with iOS Mail on iOS 27.2 and with Outlook classic (Microsoft 365, 16.0.20527) on a
non-domain Windows 11 PC. Outlook mobile and domain-joined Windows PCs are not tested yet. Background and captures: `analysis/24-adfs-authentik.md`.

### How the client finds the sign-in

1. Autodiscover: `https://autodiscover.<mail domain>/autodiscover/autodiscover.json/v1.0/<address>` must reach exmail.
2. The client calls ActiveSync and gets `401` with
   `WWW-Authenticate: Bearer ... authorization_uri="https://auth.example.com/adfs/oauth2/authorize", issuer_kind="ADFS"`.
3. It signs in at that URI, then fetches the token from the same URI with `authorize` replaced by `token`.
   Outlook for Windows (through the Windows sign-in broker, WAM) instead cuts the URI back to an "authority"
   (`https://auth.example.com/adfs`) and appends `/oauth2/authorize` and `/oauth2/token` itself. Both clients land on
   the same addresses only if they have AD FS's shape, `/adfs/oauth2/...`; the reverse proxy maps them onto Authentik.

### In Authentik

- One **public** OAuth2/OpenID provider per Microsoft or Apple client ID. Each uses:
  - issuer mode "same identifier for all providers";
  - a signing key, the same one in every provider;
  - grant types `authorization_code` and `refresh_token` (an API-created provider has none);
  - access token 1 hour, refresh token as long as you want sign-ins to last (a refresh does not repeat MFA).

  | Client | Client ID | Redirect URIs (regex, case-insensitive) |
  |---|---|---|
  | Apple Mail / iOS Settings | `f8d98a96-0999-43f5-8af3-69971c7bb423` | `(?i)com\.apple\.mobilemail://oauth-redirect/?`, `(?i)com\.apple\.Preferences://oauth-redirect/?`, `(?i)com\.apple\.preferences\.internetaccounts://oauth-redirect/?` |
  | Outlook (Windows, Mac) | `d3590ed6-52b3-4102-aeff-aad2292ab01c` | `(?i)ms-appx-web://microsoft\.aad\.brokerplugin/d3590ed6-52b3-4102-aeff-aad2292ab01c`, `(?i)msauth\.com\.microsoft\.Outlook://auth`, `urn:ietf:wg:oauth:2.0:oob` |

- **Scope mappings** produce the claims Exchange requires.
  - The claims:
    - `ver` = `1.0`;
    - `aud` = `https://<exmail host>/` (trailing slash);
    - `appid` = the client ID;
    - `scp` = one space-separated string;
    - `smtp` = the mailbox address.
  - **Never** add `primarysid` or `onprem_sid`.
  - The same expression is bound under every scope name the clients send (`openid`, `EAS.AccessAsUser.All`, `https://<host>/EAS.AccessAsUser.All`, ...). The full list and the expression are in `analysis/24-adfs-authentik.md` sections 4 and 11.
  - Outlook for Windows (WAM) asks for `https://<host>//openid` (host, then a double slash). **Do not** bind a scope
    mapping under that name. Authentik drops requested scope names the provider has no mapping for, and refuses
    (`invalid_scope`) a refresh that asks for a mapped name the refresh token was not granted. Outlook renews the
    mail-host token with the refresh token it got for the autodiscover host (and the other way round), so a mapped
    `https://<host>//openid` makes every cross-host renewal fail and Outlook shows the sign-in page every few minutes
    (seen in production 2026-12-13). Unmapped, the name is dropped, the renewal succeeds, and the claims expression still
    reads the host from the raw `scope` parameter for `aud`.
  - Take the audience from the request's `resource` parameter, then from its `scope` parameter, then use the mail host. Do not take it from the granted scope set.
- **The mailbox address must come from something users cannot edit.** Authentik's default user-settings flow lets users change their own e-mail and username. The working setup derives the address from the AD `userPrincipalName` synced by the LDAP source (attribute `upn`): `<local part>@<mail domain>`. That works because every user's UPN local part is their mailbox address or one of its aliases.

### In Authentik: a sign-in flow the old Windows browser can show

The Windows broker's sign-in window is an old embedded browser (EdgeHTML 18). Authentik gives such browsers its
"simplified flow executor", which can only show identification, password, MFA validation, redirect and autosubmit
steps. A login stage with "Stay signed in?" (`remember_me_offset` > 0) is a step of its own (`ak-stage-user-login`)
and ends in "Unsupported stage". Give the two providers their own authentication flow: the same identification and
MFA stages, and a user-login stage with `remember_me_offset` 0. Other applications keep the default flow.

### In front of Authentik (reverse proxy)

What the clients do that AD FS tolerates and Authentik does not, and the nginx that bridges it:

| Client behaviour | Authentik without help | Fix in nginx |
|---|---|---|
| Both derive `/adfs/oauth2/authorize` and `/adfs/oauth2/token` from the challenge | 404 | `/adfs/...` locations |
| iOS posts the token request to `/application/o/token` (no slash) | 404 | slashless location |
| iOS and WAM send a PKCE `code_verifier` without having sent a `code_challenge` | `invalid_grant` | strip it, for those two client IDs only |
| WAM sends `prompt=login` | after the sign-in, demands a second one in a flow for signed-out users: "Non-applicable authentication flow", 404 | drop `prompt=login` |
| WAM asks for `response_mode=form_post` | posts the code in a form body, which the broker cannot read: "Unexpected response from the server" (0xCAA90019) | ask for `response_mode=query` |

```nginx
# conf.d (http level)
map $request_body $token_body_no_verifier {
    "~^(?=.*client_id=(f8d98a96-0999-43f5-8af3-69971c7bb423|d3590ed6-52b3-4102-aeff-aad2292ab01c))(?<pre>.*?)&?code_verifier=[^&]*(?<post>.*)$" "$pre$post";
    default $request_body;
}
map $args $adfs_authorize_args {
    "~^(?<a>.*?)&?prompt=login(?<b>.*)$" "$a$b";
    default $args;
}
map $adfs_authorize_args $adfs_authorize_args2 {
    "~^(?<a>.*)response_mode=form_post(?<b>.*)$" "${a}response_mode=query${b}";
    default $adfs_authorize_args;
}
```

```nginx
# server block of the Authentik host
location = /adfs/oauth2/authorize { return 302 /application/o/authorize/?$adfs_authorize_args2; }
location = /adfs/oauth2/token {
    client_body_buffer_size 64k;
    proxy_set_body $token_body_no_verifier;
    proxy_pass http://<authentik>:9000/application/o/token/;
    proxy_set_header X-Forwarded-Proto $scheme;
    proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
    proxy_set_header Host $http_host;
}
location = /adfs/userinfo {
    proxy_pass http://<authentik>:9000/application/o/userinfo/;
    proxy_set_header X-Forwarded-Proto $scheme;
    proxy_set_header Host $http_host;
}
location = /adfs/discovery/keys {
    proxy_pass http://<authentik>:9000/application/o/<one of the providers>/jwks/;
    proxy_set_header X-Forwarded-Proto $scheme;
    proxy_set_header Host $http_host;
}
location = /adfs/.well-known/openid-configuration {
    default_type application/json;
    return 200 '{"issuer":"https://auth.example.com/","authorization_endpoint":"https://auth.example.com/adfs/oauth2/authorize","token_endpoint":"https://auth.example.com/adfs/oauth2/token","userinfo_endpoint":"https://auth.example.com/adfs/userinfo","jwks_uri":"https://auth.example.com/adfs/discovery/keys","response_types_supported":["code"],"subject_types_supported":["public"],"id_token_signing_alg_values_supported":["RS256"],"grant_types_supported":["authorization_code","refresh_token"],"token_endpoint_auth_methods_supported":["none"],"code_challenge_methods_supported":["S256"]}';
}
# older iPhone accounts still renew at the slashless URL
location = /application/o/token {
    client_body_buffer_size 64k;
    proxy_set_body $token_body_no_verifier;
    proxy_pass http://<authentik>:9000/application/o/token/;
    proxy_set_header X-Forwarded-Proto $scheme;
    proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
    proxy_set_header Host $http_host;
}
```

Every other client keeps full PKCE and the normal addresses.

### In exmail

```
exmail -c exmail.toml New-AuthServer -Name Authentik -Type ADFS -AuthMetadataUrl https://auth.example.com/adfs/.well-known/openid-configuration
exmail -c exmail.toml Set-AuthServer -Identity Authentik -IsDefaultAuthorizationEndpoint $true
exmail -c exmail.toml Set-OrganizationConfig -OAuth2ClientProfileEnabled $true
```

Basic, NTLM and app passwords keep working beside it. To turn it off: `Remove-AuthServer Authentik` and
`Set-OrganizationConfig -OAuth2ClientProfileEnabled $false`.

### On the phone

Settings → Mail → Accounts → Add Account → Microsoft Exchange → the address → **Sign In**, not "Configure Manually".
A manual setup always asks for a password; use an app password there.

### On Windows PCs (Outlook classic)

Outlook only uses the sign-in when the PC trusts the sign-in host and has on-premises modern auth turned on (Windows 11
22H2+, Microsoft 365 Apps 2304+). Set by Group Policy or registry:

```
HKLM\SOFTWARE\Policies\Microsoft\AAD\AuthTrustedDomains\https://auth.example.com/      (empty key)
HKLM\SOFTWARE\Policies\Microsoft\AAD\AuthTrustedDomains\https://auth.example.com       (empty key)
HKCU\Software\Microsoft\Office\16.0\Common\Identity  EnableExchangeOnPremModernAuth = 1 (DWORD)
```

Then add the account (File → Add Account, or a new profile): the address, **Exchange** if Outlook asks for the account
type, and the Authentik sign-in in the window that opens. Check with Ctrl + right-click on the Outlook tray icon →
Connection Status: the Authn column shows **Bearer**.

**While `OAuth2ClientProfileEnabled` is on, a PC without these keys could not add an exmail account in our tests**: Outlook sees the
Bearer offer, tries Windows' Microsoft sign-in, fails, and does not fall back to a password. Roll the keys out before
turning it on, or keep it off until then.

### On domain PCs: silent sign-in with the Windows logon (Kerberos)

Real AD FS signs domain users in with their Windows logon (Windows Integrated Authentication). The same works with an
Authentik **Kerberos source** (open source, no Enterprise licence): the sign-in window that Outlook opens is sent to the
source's SPNEGO address, Windows hands over a Kerberos ticket for `HTTP/auth.example.com`, and Authentik signs the user in
without a page. Tested in production on a domain PC (2026-12-12): Outlook added the account with no sign-in page; Authentik
logged `login` through the source, then `authorize_application`.

**In AD** (once):
- A service account (e.g. `svc-authentik-krb`) with the SPN `HTTP/auth.example.com`, **AES enabled**
  (`Set-ADUser svc-authentik-krb -KerberosEncryptionType AES128,AES256`). Without it the DC issues RC4 tickets that an
  AES-only keytab cannot open (seen: `klist` showed `RSADSI RC4-HMAC(NT)`, the sign-in silently fell back).
- The keytab with keys of every type:
  `ktpass /princ HTTP/auth.example.com@AD.EXAMPLE.COM /mapuser DOMAIN\svc-authentik-krb /pass * /crypto All /ptype KRB5_NT_PRINCIPAL /out authentik.keytab`
  (it resets the account's password; an older keytab stops working).

**In Authentik:**
- Source *Kerberos* `ad-kerberos`: realm `AD.EXAMPLE.COM`, krb5.conf with the realm's KDC, **sync off**,
  SPNEGO server name `HTTP@auth.example.com`, SPNEGO keytab = the keytab base64-encoded, user matching
  `username_link` (the principal's name before `@` is the Authentik username; with LDAP sync that is the
  sAMAccountName), authentication flow = a flow with only the user-login stage (`exmail-kerberos-login`).
- Flow `exmail-outlook-kerberos` (authentication, compatibility mode) used by the **Outlook** provider only:
  1. order 5: Redirect stage (static, `/source/kerberos/ad-kerberos/`, keep context), *evaluate when the stage is
     run*, with an expression policy that skips it when the fallback cookie is set or the client is outside the
     internal network:
     ```python
     if "exmail_krb_failed" in request.http_request.COOKIES:
         return False
     return ip_address(ak_client_ip) in ip_network("10.0.0.0/8")
     ```
  2. the usual identification, MFA and user-login stages (the fallback).
  The source returns to the pending authorize request after the login, so Outlook gets its code as before. The
  phone provider keeps the plain password + MFA flow.

**In front of Authentik (nginx):** Authentik answers a browser that sends no ticket with a 401 error page and no way
on. Replace that page's body with one that sets the fallback cookie and goes back to the flow, which then shows the
password page. The 401 and its `WWW-Authenticate: Negotiate` stay, so Windows can still answer:

```nginx
location ^~ /source/kerberos/ {
    proxy_pass http://authentik:9000;
    proxy_set_header X-Forwarded-Proto $scheme;
    proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
    proxy_set_header Host $http_host;
    proxy_intercept_errors on;
    error_page 401 /exmail-krb-fallback.html;
}
location = /exmail-krb-fallback.html {
    internal;
    default_type text/html;
    add_header WWW-Authenticate Negotiate always;
    add_header Cache-Control no-store always;
    return 401 '<!DOCTYPE html><html><head><meta charset="utf-8"><title>Signing in</title></head><body><p>Continuing with password sign-in...</p><script>document.cookie="exmail_krb_failed=1; path=/; max-age=600; secure";var r=document.referrer;if(r&&r.indexOf("https://auth.example.com/if/flow/")===0){location.replace(r);}else{history.back();}</script></body></html>';
}
```

**On the PCs** (Group Policy), besides the keys above:
- `https://auth.example.com` in the **Local intranet** zone (zone 1). If the domain already has a *Site to Zone
  Assignment List* policy, add it **there**: while that policy applies, Windows ignores zone entries a user or a
  per-user registry key adds (seen in production: the HKCU entry had no effect, the sign-in window asked for credentials).
  Check: `[System.Security.Policy.Zone]::CreateFromUrl("https://auth.example.com/").SecurityZone` → `Intranet`.
- `HKCU\Software\Microsoft\Exchange  AlwaysUseMSOAuthForAutoDiscover = 1`: without it a domain PC first offers the
  Windows logon (Negotiate/NTLM) to Autodiscover, which exmail refuses for AD-federated users, and Outlook shows a
  password box before it tries modern auth.
- `ExcludeScpLookup = 1` (HKCU\Software\Microsoft\Office\16.0\Outlook\AutoDiscover) while the old Exchange's SCP is
  in AD, or point the SCP at exmail.

If the sign-in does not stay silent: `klist get HTTP/auth.example.com` must succeed and show an AES ticket; the
reverse proxy log must show a second `GET /source/kerberos/...` carrying the ticket after the 401 (one request only
means the browser did not answer: zone). Seen once without the zone fix: the "Windows Security" box for
auth.example.com; cancelling it led to the password page (the fallback).

### Kerberos against exmail itself (no Authentik, no registry keys)

Domain-joined PCs can also sign in to exmail's own endpoints with their Windows logon, the way they sign in to Exchange
through IIS Windows authentication (HTTP `Negotiate`). That needs no Authentik and **no Outlook modern-auth registry keys**:
Outlook uses its normal Negotiate sign-in. See [kerberos.md](kerberos.md).
