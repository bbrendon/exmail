#!/usr/bin/env bash
# exmail installer for Debian 12/13 (made for an unprivileged Proxmox LXC container). Run as root, inside the container.
#
#   ./install.sh [options] [BINARY...]
#
# BINARY...            exmail and exmail-migrate to install into /usr/local/bin. Without arguments they
#                      are taken from ../bin (a release tarball made by deploy/package.sh) or ../target/release
#                      (a source checkout after `cargo build --release`).
# --hostname NAME      public host name clients use (certificate must match it)        [asked for when missing]
# --domain D[,D...]    accepted mail domains (the first is the default login domain)   [asked for when missing]
# --http-listen A:P    plain-HTTP listener for HAProxy (e.g. 10.0.0.20:8080); needs --trusted-proxy unless on loopback
# --trusted-proxy IP   HAProxy's address or CIDR as exmail sees it (repeatable, or comma separated)
# --upgrade            replace binaries and unit, then restart (the configuration and data are never touched)
# -h, --help           this text
#
# Safe to run again: nothing that exists (configuration, data, users) is overwritten. A second run without --upgrade
# keeps installed binaries and the unit as they are.
set -euo pipefail

SERVICE_USER=exmail
CONF_DIR=/etc/exmail
CONF=$CONF_DIR/exmail.toml
DATA_DIR=/var/lib/exmail
BIN_DIR=/usr/local/bin
UNIT=/etc/systemd/system/exmail.service
DOC_DIR=/usr/local/share/doc/exmail
BINARIES=(exmail exmail-migrate)

HOSTNAME_ARG="" DOMAIN_ARG="" HTTP_LISTEN="" UPGRADE=0
TRUSTED=()
BIN_ARGS=()

say()  { printf '==> %s\n' "$*"; }
warn() { printf 'WARNING: %s\n' "$*" >&2; }
die()  { printf 'ERROR: %s\n' "$*" >&2; exit 1; }
usage() { sed -n '2,/^set -euo/p' "$0" | sed '$d; s/^# \{0,1\}//'; }

while [ $# -gt 0 ]; do
  case $1 in
    --hostname)      [ $# -ge 2 ] || die "$1 needs a value"; HOSTNAME_ARG=$2; shift 2 ;;
    --domain)        [ $# -ge 2 ] || die "$1 needs a value"; DOMAIN_ARG=$2; shift 2 ;;
    --http-listen)   [ $# -ge 2 ] || die "$1 needs a value"; HTTP_LISTEN=$2; shift 2 ;;
    --trusted-proxy) [ $# -ge 2 ] || die "$1 needs a value"; IFS=, read -r -a _t <<<"$2"; TRUSTED+=("${_t[@]}"); shift 2 ;;
    --hostname=*)      HOSTNAME_ARG=${1#*=}; shift ;;
    --domain=*)        DOMAIN_ARG=${1#*=}; shift ;;
    --http-listen=*)   HTTP_LISTEN=${1#*=}; shift ;;
    --trusted-proxy=*) IFS=, read -r -a _t <<<"${1#*=}"; TRUSTED+=("${_t[@]}"); shift ;;
    --upgrade)       UPGRADE=1; shift ;;
    -h|--help)       usage; exit 0 ;;
    --)              shift; BIN_ARGS+=("$@"); break ;;
    -*)              die "unknown option $1 (see --help)" ;;
    *)               BIN_ARGS+=("$1"); shift ;;
  esac
done

[ "$(id -u)" -eq 0 ] || die "run as root (inside the container)"

# ---- validate the flags before anything is changed -------------------------------------------------------------
if [ -n "$HTTP_LISTEN" ] && ! [[ $HTTP_LISTEN =~ ^[]0-9A-Fa-f.:[]+:[0-9]+$ ]]; then
  die "invalid --http-listen '$HTTP_LISTEN' (expected ADDRESS:PORT, e.g. 10.0.0.20:8080)"
fi
for t in "${TRUSTED[@]}"; do
  [[ $t =~ ^[0-9A-Fa-f.:]+(/[0-9]+)?$ ]] || die "invalid --trusted-proxy '$t' (address or CIDR)"
done
if [ -n "$HOSTNAME_ARG" ] && ! [[ $HOSTNAME_ARG =~ ^[A-Za-z0-9]([A-Za-z0-9.-]*[A-Za-z0-9])?$ ]]; then die "invalid --hostname '$HOSTNAME_ARG'"; fi
if [ -n "$DOMAIN_ARG" ] && ! [[ $DOMAIN_ARG =~ ^[A-Za-z0-9.,-]+$ ]]; then die "invalid --domain '$DOMAIN_ARG'"; fi

# ---- locate the files to install ------------------------------------------------------------------------------
HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
ROOT=$(cd "$HERE/.." && pwd)
UNIT_SRC=$HERE/exmail.service
[ -f "$UNIT_SRC" ] || die "exmail.service not found next to install.sh"
CONF_SRC=$ROOT/config/exmail.example.toml
[ -f "$CONF_SRC" ] || die "config/exmail.example.toml not found in $ROOT"

declare -A SRC=()
if [ ${#BIN_ARGS[@]} -gt 0 ]; then
  for f in "${BIN_ARGS[@]}"; do
    [ -f "$f" ] || die "$f: no such file"
    SRC[$(basename "$f")]=$(readlink -f "$f")
  done
else
  for dir in "$ROOT/bin" "$ROOT/target/release"; do
    if [ -f "$dir/exmail" ]; then
      for b in "${BINARIES[@]}"; do [ -f "$dir/$b" ] && SRC[$b]=$dir/$b; done
      break
    fi
  done
fi
for b in "${!SRC[@]}"; do
  case " ${BINARIES[*]} " in *" $b "*) ;; *) die "unexpected binary name '$b' (expected: ${BINARIES[*]})" ;; esac
done
if [ ! -x "$BIN_DIR/exmail" ] && [ -z "${SRC[exmail]:-}" ]; then
  die "no exmail binary: pass the file names as arguments, or unpack the release tarball (deploy/package.sh), or run cargo build --release first"
fi

# ---- platform check ---------------------------------------------------------------------------------------------
if [ -r /etc/os-release ]; then
  # shellcheck disable=SC1091
  . /etc/os-release
  case "${ID:-}:${VERSION_ID:-}" in
    debian:12|debian:13) ;;
    *) warn "tested on Debian 12/13 only; this is ${PRETTY_NAME:-unknown}" ;;
  esac
fi
HAVE_SYSTEMD=0
[ -d /run/systemd/system ] && HAVE_SYSTEMD=1
[ "$HAVE_SYSTEMD" -eq 1 ] || warn "systemd is not running here: the unit is installed but nothing is enabled or started"

# ---- service user and directories ---------------------------------------------------------------------------------
if id -u "$SERVICE_USER" >/dev/null 2>&1; then
  say "user $SERVICE_USER exists"
else
  say "creating system user $SERVICE_USER"
  useradd --system --user-group --home-dir "$DATA_DIR" --no-create-home --shell /usr/sbin/nologin "$SERVICE_USER"
fi

install -d -m 0750 -o root -g "$SERVICE_USER" "$CONF_DIR"
chown root:"$SERVICE_USER" "$CONF_DIR"; chmod 0750 "$CONF_DIR"

mkdir -p "$DATA_DIR"
# Only the directory itself is changed, never its contents (it may hold a mailbox store).
if ! chown "$SERVICE_USER:$SERVICE_USER" "$DATA_DIR" 2>/dev/null; then
  uid=$(id -u "$SERVICE_USER")
  die "cannot chown $DATA_DIR. In an unprivileged LXC the mount point must be owned by the container's uid $uid: on the Proxmox host run
       chown \$((100000 + $uid)):\$((100000 + $(id -g "$SERVICE_USER"))) <host path of the dataset>   (100000 = the container's uid offset), then run this again"
fi
chmod 0750 "$DATA_DIR"

# The file system the store lives on: ZFS (and btrfs) can compress it; on ext4/xfs exmail compresses itself.
fstype=$(findmnt -no FSTYPE -T "$DATA_DIR" 2>/dev/null || true)
case "$fstype" in
  zfs|btrfs) FS_COMPRESSES=1 ;;
  *)         FS_COMPRESSES=0 ;;
esac
if [ "$fstype" = zfs ]; then
  if mountpoint -q "$DATA_DIR"; then
    say "$DATA_DIR is a separate ZFS mount"
  else
    warn "$DATA_DIR is not a separate mount (recommended in an LXC: a ZFS dataset, see docs/install.md)"
  fi
  echo "   Make sure the dataset has:  zfs set compression=zstd atime=off <pool>/<dataset>   (run on the Proxmox host)"
else
  say "$DATA_DIR is on ${fstype:-an unknown file system}: exmail compresses the mail itself ([storage] compression = \"zstd\")"
fi

# ---- binaries -------------------------------------------------------------------------------------------------------
for b in "${BINARIES[@]}"; do
  [ -n "${SRC[$b]:-}" ] || { [ -x "$BIN_DIR/$b" ] || warn "$b not given: not installed"; continue; }
  if [ -e "$BIN_DIR/$b" ] && [ "$UPGRADE" -eq 0 ]; then
    if cmp -s "${SRC[$b]}" "$BIN_DIR/$b"; then say "$b: already installed"; else
      warn "$b: $BIN_DIR/$b exists and differs; kept (use --upgrade to replace)"; fi
  else
    say "installing $b to $BIN_DIR"
    install -m 0755 -o root -g root "${SRC[$b]}" "$BIN_DIR/$b.new" && mv -f "$BIN_DIR/$b.new" "$BIN_DIR/$b"
  fi
done

# Documentation and the example configuration, so the paths printed below exist on the machine. Ours to replace.
if [ -d "$ROOT/docs" ]; then
  install -d -m 0755 "$DOC_DIR"
  cp -r "$ROOT/docs/." "$DOC_DIR/"
  install -m 0644 "$CONF_SRC" "$DOC_DIR/exmail.example.toml"
fi

# ---- configuration (written once, never overwritten) -----------------------------------------------------------------
WROTE_CONF=0
if [ -e "$CONF" ]; then
  say "$CONF exists: left alone"
  if [ -n "$HOSTNAME_ARG$DOMAIN_ARG$HTTP_LISTEN" ] || [ ${#TRUSTED[@]} -gt 0 ]; then
    warn "--hostname/--domain/--http-listen/--trusted-proxy ignored: edit $CONF yourself"
  fi
else
  ask() { # ask VAR PROMPT DEFAULT
    local val=${!1}
    if [ -z "$val" ] && [ -t 0 ]; then read -r -p "$2 [$3]: " val || true; fi
    printf -v "$1" '%s' "${val:-$3}"
  }
  ask HOSTNAME_ARG "Public host name of this server" "mail.example.com"
  ask DOMAIN_ARG   "Mail domain(s), comma separated" "example.com"
  [[ $HOSTNAME_ARG =~ ^[A-Za-z0-9]([A-Za-z0-9.-]*[A-Za-z0-9])?$ ]] || die "invalid --hostname '$HOSTNAME_ARG'"
  [[ $DOMAIN_ARG =~ ^[A-Za-z0-9.,-]+$ ]] || die "invalid --domain '$DOMAIN_ARG'"
  if [ -n "$HTTP_LISTEN" ]; then
    [[ $HTTP_LISTEN =~ ^[]0-9A-Fa-f.:[]+:[0-9]+$ ]] || die "invalid --http-listen '$HTTP_LISTEN' (expected ADDRESS:PORT, e.g. 10.0.0.20:8080)"
  fi
  trusted_list=""
  for t in "${TRUSTED[@]}"; do
    [[ $t =~ ^[0-9A-Fa-f.:]+(/[0-9]+)?$ ]] || die "invalid --trusted-proxy '$t' (address or CIDR)"
    trusted_list+="${trusted_list:+, }\"$t\""
  done
  domains_list=""
  IFS=, read -r -a _d <<<"$DOMAIN_ARG"
  for d in "${_d[@]}"; do [ -n "$d" ] && domains_list+="${domains_list:+, }\"$d\""; done

  tmp=$(mktemp "$CONF_DIR/.exmail.toml.XXXXXX")
  sed -e "s|^hostname = .*|hostname = \"$HOSTNAME_ARG\"|" \
      -e "s|^domains = .*|domains = [$domains_list]|" "$CONF_SRC" >"$tmp"
  if [ -n "$HTTP_LISTEN" ]; then
    sed -i "s|^# http = \"[^\"]*\".*|http = \"$HTTP_LISTEN\"   # plain HTTP for HAProxy; only loopback and [proxy] trusted peers are served|" "$tmp"
  fi
  if [ -n "$trusted_list" ]; then
    sed -i -e "s|^# \[proxy\]|[proxy]|" -e "s|^# trusted = \[[^]]*\]|trusted = [$trusted_list]|" "$tmp"
  fi
  chown root:"$SERVICE_USER" "$tmp"; chmod 0640 "$tmp"
  if [ "$FS_COMPRESSES" -eq 0 ]; then
    sed -i 's|^compression = "none"|compression = "zstd"   # the file system does not compress (installer: '"${fstype:-unknown}"')|' "$tmp"
  fi
  mv -n "$tmp" "$CONF"; rm -f "$tmp"
  WROTE_CONF=1
  say "wrote $CONF (hostname $HOSTNAME_ARG, domains $DOMAIN_ARG)"
  if [ -n "$HTTP_LISTEN" ] && [ -z "$trusted_list" ]; then
    case $HTTP_LISTEN in 127.*|\[::1\]*) ;; *)
      warn "http listener on $HTTP_LISTEN without --trusted-proxy: exmail answers 403 to everyone but loopback. Add HAProxy's address to [proxy] trusted in $CONF." ;;
    esac
  fi
fi
chown root:"$SERVICE_USER" "$CONF"; chmod 0640 "$CONF"

# ---- systemd unit --------------------------------------------------------------------------------------------------
if [ ! -e "$UNIT" ] || [ "$UPGRADE" -eq 1 ]; then
  if ! cmp -s "$UNIT_SRC" "$UNIT" 2>/dev/null; then
    say "installing $UNIT"
    install -m 0644 -o root -g root "$UNIT_SRC" "$UNIT"
  fi
elif ! cmp -s "$UNIT_SRC" "$UNIT"; then
  warn "$UNIT differs from the shipped unit; kept (use --upgrade to replace; local changes belong in 'systemctl edit exmail')"
fi

# ---- validation, enable, start ----------------------------------------------------------------------------------------
# exmail has no check-config subcommand. `user list` loads and validates the configuration (a typo in [proxy], [tls], ...
# fails here), then opens the mail store, which is created if it does not exist yet. Run as the service user so the
# files it creates are the right owner.
CONFIG_OK=0
if runuser -u "$SERVICE_USER" -- "$BIN_DIR/exmail" --config "$CONF" user list >/dev/null 2>"${TMPDIR:-/tmp}/exmail-check.$$"; then
  CONFIG_OK=1
else
  warn "configuration check failed:"; sed 's/^/   /' "${TMPDIR:-/tmp}/exmail-check.$$" >&2
fi
rm -f "${TMPDIR:-/tmp}/exmail-check.$$"

STARTED=0
if [ "$HAVE_SYSTEMD" -eq 1 ]; then
  systemctl daemon-reload
  systemctl enable exmail >/dev/null 2>&1 && say "exmail enabled at boot"
  if [ "$CONFIG_OK" -ne 1 ]; then
    warn "not (re)starting exmail: fix $CONF, check with  runuser -u $SERVICE_USER -- exmail --config $CONF user list  and run 'systemctl restart exmail'"
  elif grep -qE '^hostname = "mail\.example\.com"' "$CONF"; then
    warn "$CONF still has the example host name: edit hostname/domains, then 'systemctl start exmail'"
  elif [ "$UPGRADE" -eq 1 ]; then
    say "restarting exmail"; systemctl restart exmail; STARTED=1
  elif systemctl is-active --quiet exmail; then
    say "exmail is running (a restart is needed for a new binary or configuration: ./install.sh --upgrade or systemctl restart exmail)"
  else
    say "starting exmail"; systemctl start exmail; STARTED=1
  fi
  if [ "$STARTED" -eq 1 ]; then
    sleep 2
    if systemctl is-active --quiet exmail; then say "exmail is running"; else
      warn "exmail did not stay up; last log lines:"; journalctl -u exmail -n 20 --no-pager >&2 || true
    fi
  fi
fi

# ---- next steps -------------------------------------------------------------------------------------------------------
HN=$(sed -n 's/^hostname = "\(.*\)".*/\1/p' "$CONF" | head -n1)
DM=$(sed -n 's/^domains = \["\([^"]*\)".*/\1/p' "$CONF" | head -n1)
X="runuser -u $SERVICE_USER -- exmail --config $CONF"
if [ "$UPGRADE" -eq 1 ]; then
  echo; say "upgraded. Check:  journalctl -u exmail -n 30 --no-pager"
  exit 0
fi
cat <<END_NEXT

Next steps (guides are in $DOC_DIR/, or docs/ of the source tree; start with install.md)

 1. DNS (MX, A/PTR, Autodiscover)              dns.md
 2. TLS certificate for $HN: set [tls] cert/key in $CONF,
    readable by the $SERVICE_USER user; reload with 'systemctl reload exmail'   install.md#certificates
    or Set-AcmeConfig for an automatic one from Let's Encrypt (port 80 open)   acme.md
    (until then a self-signed certificate is used: testing only)
 3. First mailbox:      $X user add user@${DM:-example.com} --name "Full Name"
 4. HAProxy for HTTPS (--http-listen/--trusted-proxy above)  haproxy.md
 5. Active Directory passwords (optional)                    active-directory.md
 6. Move mailboxes from Exchange 2016: exmail-migrate        migration.md
 7. Backups (ZFS snapshots, or VM backups on ext4)           install.md#backups

Config:   $CONF        Data: $DATA_DIR        Logs: journalctl -u exmail -f
END_NEXT
if [ "$WROTE_CONF" -eq 1 ]; then echo "Edit $CONF, then:  systemctl restart exmail"; fi
exit 0
