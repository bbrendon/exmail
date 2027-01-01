# Installing exmail

The path described here: a Proxmox LXC container (Debian 13, unprivileged), the mail store on a ZFS dataset,
HAProxy in front for HTTPS, and the mail ports served by exmail directly. Docker is the alternative
([below](#docker)). About ten mailboxes need 1 to 2 cores, 1 to 2 GB of RAM and a few GB plus the size of the mail.

## 1. Proxmox: dataset and container

On the Proxmox host (`rpool/data` is an example pool path; use yours).

```sh
# The mail store: many small files and one SQLite database. zstd compression is done by ZFS, so exmail's own
# [storage] compression stays "none". atime=off avoids a write for every message read.
zfs create -o compression=zstd -o atime=off rpool/data/exmail
# (an existing dataset: zfs set compression=zstd atime=off rpool/data/exmail)

# The container. nesting=1 lets the container's systemd sandbox services (ProtectSystem and friends).
pct create 120 local:vztmpl/debian-13-standard_13.0-1_amd64.tar.zst \
    --hostname mail --unprivileged 1 --features nesting=1 \
    --cores 2 --memory 2048 --swap 512 --rootfs local-zfs:8 \
    --net0 name=eth0,bridge=vmbr0,ip=10.0.0.20/24,gw=10.0.0.1 --nameserver 10.0.0.53 \
    --onboot 1

# The dataset becomes /var/lib/exmail inside the container. In an unprivileged container, container uid N is
# host uid 100000+N, so hand the directory to the container's root; install.sh then chowns it to the exmail user.
chown 100000:100000 /rpool/data/exmail
pct set 120 -mp0 /rpool/data/exmail,mp=/var/lib/exmail,backup=0
pct start 120
```

(`backup=0`: vzdump leaves the mail store out of container backups; it is backed up by ZFS snapshots, see
[Backups](#backups). Take the container's root disk with vzdump as usual.)

* **Static address:** the container needs a fixed IP (above, `ip=10.0.0.20/24`). Give it a fixed DHCP lease at most.
* **DNS:** the A record for the host name, `MX`, Autodiscover, and the **PTR** of the public address that mail leaves
  with (set at your ISP, it must name the host name). All of it, with the order of changes during a migration: `dns.md`.
* **Firewall / router:** forward from the internet to the container:

  | Port | What | Goes to |
  |---|---|---|
  | 25 | SMTP from other servers | exmail directly |
  | 587, 465 | mail submission (STARTTLS, TLS) | exmail directly |
  | 143, 993 | IMAP (STARTTLS, TLS) | exmail directly |
  | 110, 995 | POP3 (STARTTLS, TLS) | exmail directly |
  | 443 | HTTPS: Outlook, phones, Autodiscover, EWS | **HAProxy**, which forwards to exmail's HTTP port (8080) |

  With the automatic certificate (`acme.md`) also port 80, to exmail directly.

  Only HAProxy should reach the plain-HTTP port (8080); keep it off the internet (`haproxy.md`, "Firewall"). Port 25
  outbound must be open for the container (many ISPs block it).

## 1b. Or a VM (ext4 or another file system)

A Proxmox VM with Debian 13 works the same way: skip the `pct` part above and start at step 2 inside the VM. Three
differences:

* **Compression.** ext4 and xfs do not compress, so exmail compresses the mail itself. The installer sees the file
  system and writes `compression = "zstd"` under `[storage]` in a new `/etc/exmail/exmail.toml`. Check it there if
  the configuration existed already. It can be switched at any time; files are read either way.
* **Files.** One file per message: tens of thousands per mailbox are normal. ext4 has a fixed number of inodes (by
  default one per 16 KB of disk, about 6.5 million on 100 GB). `df -i /var/lib/exmail` shows the use.
* **Backups.** Proxmox VM backups in snapshot mode, with `qemu-guest-agent` installed and enabled in the VM (and the
  QEMU Guest Agent option on), so the file systems are frozen for the snapshot. The SQLite database (WAL) is consistent in
  such a snapshot; exmail does not need to be stopped.

## 2. Install exmail in the container

Build the release tarball on a build machine (`deploy/package.sh`, which also builds the binaries), copy it to the
container and unpack it.

```sh
# build machine, in the source tree
deploy/package.sh                       # -> dist/exmail-0.1.0-linux-x86_64.tar.gz
scp dist/exmail-0.1.0-linux-x86_64.tar.gz root@10.0.0.20:

# in the container (pct enter 120, or ssh)
tar xzf exmail-0.1.0-linux-x86_64.tar.gz && cd exmail-0.1.0-linux-x86_64
./deploy/install.sh --hostname mail.example.com --domain example.com \
    --http-listen 10.0.0.20:8080 --trusted-proxy 10.0.0.5        # 10.0.0.5 = the HAProxy host
```

The installer, run as root, does the following and can be run again at any time:

* creates the `exmail` system user, `/etc/exmail` (root:exmail, 0750) and checks `/var/lib/exmail` (exmail, 0750); it
  warns when that is not a separate mount and prints the ZFS settings to apply on the host;
* installs `exmail` and `exmail-migrate` to `/usr/local/bin` (`./install.sh /path/to/exmail ...` installs
  binaries you name instead of the ones in the tarball);
* writes `/etc/exmail/exmail.toml` from the example **only if it does not exist** (it asks for host name and domains when
  the flags are missing); never overwrites configuration or data;
* installs `deploy/exmail.service`, enables it, and starts it if the configuration loads (exmail has no separate
  check subcommand; the installer loads it with `exmail user list` as the service user, which also creates the store);
* prints the next steps.

Open `/etc/exmail/exmail.toml` and review it against `config/exmail.example.toml`. With HAProxy terminating HTTPS the
important parts are:

```toml
hostname = "mail.example.com"
domains  = ["example.com"]
[listen]
http  = "10.0.0.20:8080"     # for HAProxy only
[proxy]
trusted = ["10.0.0.5"]       # HAProxy's address as exmail sees it; without it the HTTP listener answers 403
```

Port 443 is still bound by exmail itself (direct HTTPS, for tests); remove `https = ...` from `[listen]` if you want it
off. The mail ports stay direct (no `proxy_protocol`), so exmail sees the real client addresses. Everything else:
`haproxy.md`. After editing: `systemctl restart exmail`.

If the service fails with `status=226/NAMESPACE`, the container lacks `nesting=1`
(`pct set 120 --features nesting=1`, restart the container), or reset the failing option with `systemctl edit exmail`
(comments in the unit).

## 3. First mailbox

Run admin commands as the service user so file ownership stays right:

```sh
X="runuser -u exmail -- exmail --config /etc/exmail/exmail.toml"
$X user add alice@example.com --name "Alice Example"      # prompts for a password
$X user list
$X user test-login alice@example.com
```

Everything else (shared, room and equipment mailboxes, groups, contacts, permissions, calendar processing, public
folders) is managed with the Exchange Management Shell commands of `exmail`, for example
`$X New-Mailbox -Shared -Name Help` and `$X Add-MailboxPermission Help -User alice -AccessRights FullAccess`;
see `admin.md`.

Log in over IMAP (`openssl s_client -connect mail.example.com:993`, `a1 LOGIN alice@example.com ...`) or point a mail
client at the host name. Active Directory passwords instead of local ones: `active-directory.md`.

## 4. Certificates

Phones and Outlook need a certificate they trust, issued for the host name (and `autodiscover.<domain>`, as a
subject alternative name). There are two ways:

* **Your own certificate** (`[tls]`, described here). As with Exchange's `Import-ExchangeCertificate`, you bring the certificate
  (from your CA, your internal PKI, or certbot) and tell the server where it is.
* **From Let's Encrypt, automatically** (`Set-AcmeConfig`, `acme.md`). exmail requests the certificate and renews it. Port 80 of every name
  must be reachable from the internet. This suits a server without HAProxy; HAProxy on 443 needs the certificate itself.

Without either of them exmail makes a self-signed certificate, which is for testing only. `exmail Get-ExchangeCertificate` shows the
certificates and which services use them.

One certificate serves both places: exmail (465/993/995, and STARTTLS on the other mail ports) and HAProxy (443).

In the container: put the full chain (server certificate first, then intermediates) and the private key in
`/etc/exmail`, readable by the service user:

```sh
install -m 0644 -o root -g exmail fullchain.pem /etc/exmail/fullchain.pem
install -m 0640 -o root -g exmail privkey.pem   /etc/exmail/privkey.pem
# the certificate must belong to the key: both lines print the same hash
openssl x509 -in /etc/exmail/fullchain.pem -noout -pubkey | sha256sum
openssl pkey -in /etc/exmail/privkey.pem  -pubout        | sha256sum
```

```toml
[tls]
cert = "/etc/exmail/fullchain.pem"
key  = "/etc/exmail/privkey.pem"
```

First time: `systemctl restart exmail`. Renewal later: replace the two files (key first) and
`systemctl reload exmail`, which loads the new certificate without dropping connections (`journalctl -u exmail -n 5`
shows `TLS certificate reloaded`).

For HAProxy, copy the same certificate to the HAProxy host as one PEM (chain, then key), and reload HAProxy:

```sh
cat fullchain.pem privkey.pem > /etc/haproxy/certs/mail.example.com.pem     # mode 0640, group haproxy
haproxy -c -f /etc/haproxy/haproxy.cfg && systemctl reload haproxy
```

Details, and the check with `openssl s_client`: `haproxy.md`, "Certificates".

## 5. HAProxy, DNS, Active Directory, migration

* HAProxy for HTTPS, long timeouts for ActiveSync/EWS, health checks: `haproxy.md` (its `haproxy.cfg` is the one the
  tests use; HTTP backend `10.0.0.20:8080`).
* DNS records (MX, Autodiscover, SPF, DKIM, DMARC, PTR): `dns.md`. Anti-spam agents and the Junk E-mail rule: `antispam.md`.
* DKIM signatures on outgoing mail, set up with cmdlets: `dkim.md`. DMARC checks of incoming mail, with cmdlets too: `dmarc.md`. Both are off by default.
* Passwords checked against Active Directory: `active-directory.md`.
* Copying the mailboxes from Exchange 2016 with `exmail-migrate`: `migration.md`. It needs a state directory and
  writes into the data directory, so run it as the service user:
  `runuser -u exmail -- exmail-migrate migrate ...` (stop `exmail` while it writes into the store, or follow the guide).

## Backups

Everything is under `/var/lib/exmail` (the ZFS dataset): `store.db` (SQLite, WAL), `blobs/` (message files, never modified
once written), `eas/eas.db`, `queue/`. The container's root disk holds only the binaries and `/etc/exmail`
(configuration and certificates): back that up with vzdump, and copy `/etc/exmail` somewhere safe.

The store also contains the private keys of the DKIM signatures (`dkim.md`): who can read a backup can sign mail for your domains.

**Snapshots** (on the Proxmox host), for example hourly for a day, daily for a month. With a tool such as `sanoid`, or
by hand:

```sh
zfs snapshot rpool/data/exmail@$(date +%Y%m%d-%H%M)
# crontab: 5 * * * *  /usr/sbin/zfs snapshot rpool/data/exmail@auto-$(date +\%Y\%m\%d-\%H)
zfs list -t snapshot -r rpool/data/exmail
# prune: zfs destroy rpool/data/exmail@<name>
# off-site copy: zfs send -i @old rpool/data/exmail@new | ssh backuphost zfs receive tank/exmail-backup
```

**Is a snapshot of a running database consistent?** Yes, in the sense that matters. A ZFS snapshot is atomic: it holds
`store.db`, `store.db-wal` and `store.db-shm` exactly as they were at one instant, which is the state SQLite would be in
after a power cut. SQLite is built to recover from that: on first open it replays the committed transactions of the WAL
and ignores a half-written one. So a restored snapshot loses at most the last few seconds of changes and is never
corrupt. Message files are written before the database refers to them, so a snapshot never has a message in the
database without its file; at worst there are files nothing refers to, which the hourly cleanup deletes. The same
holds for `eas/eas.db`. (The one rule: restore the files of one snapshot together, never `store.db` from one time and
its `-wal` from another.)

**Restore**, on the Proxmox host. Whole dataset back to a snapshot (discards everything after it):

```sh
pct exec 120 -- systemctl stop exmail
zfs rollback rpool/data/exmail@20261204-0305          # -r if newer snapshots exist; it destroys them
pct exec 120 -- systemctl start exmail
```

A single mailbox state or file, without losing newer changes: stop exmail, then copy from the snapshot directory
(`/rpool/data/exmail/.zfs/snapshot/<name>/`) into the live directory. To bring back the whole store, copy
`store.db*`, `eas/` and `blobs/` as a set (`rsync -a`), as the container's uid mapping requires with the same owner
(`chown -R 100999:100999` if exmail is uid 999 in the container). To test a restore without touching production:
`zfs clone rpool/data/exmail@<name> rpool/data/exmail-test`, point a second container at it.
If the automatic certificate is enabled, the copy would open port 80 and request certificates for the production names. Run
`exmail Set-AcmeConfig -Enabled '$false'` in the second container before exmail starts there for the first time (`acme.md`).

After a restore check that it starts (`journalctl -u exmail -n 30`) and that `user list` shows the mailboxes. IMAP clients
resynchronise by themselves when the mailbox moved back in time.

## Upgrades

```sh
# build machine
git pull && deploy/package.sh && scp dist/exmail-<version>-linux-x86_64.tar.gz root@10.0.0.20:
# container
tar xzf exmail-<version>-linux-x86_64.tar.gz && cd exmail-<version>-linux-x86_64 && ./deploy/install.sh --upgrade
```

`--upgrade` replaces the binaries and the unit and restarts exmail (a restart ends open connections; clients reconnect).
It does not touch the configuration or the data. `systemctl reload exmail` is only for certificates. Take a snapshot
first: `zfs snapshot rpool/data/exmail@pre-upgrade`. Going back is the old tarball with `--upgrade` (the data format
follows the binary; restore the snapshot too if a newer version changed the database).

## Logs

```sh
journalctl -u exmail -f                  # follow
journalctl -u exmail --since today -p warning
```

`RUST_LOG` is set in the unit (`info`); `systemctl edit exmail` with `Environment=RUST_LOG=debug` for more, then restart.
Journal size in the container: `/etc/systemd/journald.conf` (`SystemMaxUse=`).

## Docker

The `Dockerfile` builds the same binaries into a `debian:trixie-slim` image running as a non-root user (uid 10001).

```sh
docker build -t exmail .
mkdir -p /srv/exmail/etc /srv/exmail/data
cp config/exmail.example.toml /srv/exmail/etc/exmail.toml        # edit; certificates go next to it
chown 10001:10001 /srv/exmail/data
docker run -d --name exmail --restart unless-stopped --network host \
    -v /srv/exmail/etc:/etc/exmail:ro -v /srv/exmail/data:/var/lib/exmail exmail
docker exec -it exmail exmail user add alice@example.com --name "Alice Example"
docker kill -s HUP exmail                                         # reload the certificate
docker logs -f exmail
```

* **Real client addresses:** with Docker's bridge network every client appears as the bridge address (SMTP `Received`
  lines, SPF checks on port 25, failed-login logs). Use `--network host`, or put HAProxy in front with the PROXY protocol
  (`haproxy.md`; `[proxy] trusted` is then the bridge gateway address).
* **Health check:** the image probes `GET /healthcheck` on `127.0.0.1:8080` using bash (the slim image has no curl).
  Configure `[listen] http = "0.0.0.0:8080"` (or set `-e EXMAIL_HEALTH_ADDR=host:port`); without a plain-HTTP listener
  use `--no-healthcheck`. With bridge networking, publish only the ports you need and do not publish 8080.
* **Ports below 1024** work for the non-root user through a file capability on the binary.
* Backups, certificates, DNS and migration are as above; the data directory is the volume.
