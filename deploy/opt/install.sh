#!/usr/bin/env bash
# First-time and repeat installation of exmail under /opt/exmail. Run as root on the server (scripts/vm.sh install does).
#
#   install.sh [--hostname H] [--domain D[,D...]] [--bin FILE] [--skip-config] [--dry-run]
#
#   /opt/exmail/bin/exmail          binary (root:root 0755)
#   /opt/exmail/docs/               user and admin guides (scripts/vm.sh docs, also part of deploy)
#   /opt/exmail/exmail.toml         configuration (root:exmail 0640), written only when missing
#   /opt/exmail/data/               store, blobs, eas.db (exmail:exmail 0750)
#   /opt/exmail/tls/                fullchain.pem + privkey.pem (root:exmail, key 0640)
#   /opt/exmail/owa/                Microsoft's OWA client files ([owa] client_dir)
#   /opt/exmail/mapi-dump/          raw MAPI dumps of `vm.sh debug on` (exmail:exmail 0750)
#   /etc/systemd/system/exmail.service
#
# Never overwrites or deletes an existing configuration or data. Safe to run again.
set -euo pipefail

HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
P=/opt/exmail
SVC=exmail
HOSTNAME_ARG="" DOMAIN_ARG="" BIN="" SKIPCONF=0 DRY=${DRY_RUN:-0}
while [ $# -gt 0 ]; do
  case $1 in
    --hostname) HOSTNAME_ARG=$2; shift 2 ;;
    --domain)   DOMAIN_ARG=$2; shift 2 ;;
    --bin)      BIN=$2; shift 2 ;;
    --skip-config) SKIPCONF=1; shift ;;
    --dry-run)  DRY=1; shift ;;
    -h|--help)  sed -n '2,/^set -/p' "$0" | sed '$d; s/^# \{0,1\}//'; exit 0 ;;
    *) echo "unknown option $1" >&2; exit 2 ;;
  esac
done
say() { printf '==> %s\n' "$*"; }
run() { if [ "$DRY" = 1 ]; then printf '   [dry-run] %s\n' "$*"; else "$@"; fi; }
[ "$(id -u)" -eq 0 ] || { echo "run as root" >&2; exit 1; }
if [ ! -f "$HERE/exmail.service" ] || [ ! -f "$HERE/exmail.toml.example" ]; then
  echo "exmail.service/exmail.toml.example not next to install.sh" >&2; exit 1
fi

if id -u "$SVC" >/dev/null 2>&1; then say "user $SVC exists"; else
  say "creating system user $SVC"
  run useradd --system --user-group --home-dir "$P/data" --no-create-home --shell /usr/sbin/nologin "$SVC"
fi

say "directories under $P"
run install -d -m 0755 -o root -g root "$P" "$P/bin"
# Only the directories themselves are changed, never their contents.
run install -d -m 0750 -o "$SVC" -g "$SVC" "$P/data" "$P/mapi-dump"
run install -d -m 0750 -o root -g "$SVC" "$P/tls"
run install -d -m 0755 -o root -g root "$P/owa"
if [ -e "$P/tls/privkey.pem" ]; then
  run chown root:"$SVC" "$P/tls/privkey.pem"; run chmod 0640 "$P/tls/privkey.pem"
fi

if [ -n "$BIN" ]; then
  say "installing binary $BIN"
  run install -m 0755 -o root -g root "$BIN" "$P/bin/exmail.new"
  run mv -f "$P/bin/exmail.new" "$P/bin/exmail"
elif [ ! -x "$P/bin/exmail" ]; then
  echo "   note: $P/bin/exmail is not there yet; run scripts/vm.sh deploy" >&2
fi

CONF=$P/exmail.toml
if [ "$SKIPCONF" = 1 ]; then
  say "configuration skipped (--skip-config)"
elif [ -e "$CONF" ]; then
  say "$CONF exists: left alone"
  run chown root:"$SVC" "$CONF"; run chmod 0640 "$CONF"
else
  say "writing $CONF from the example"
  tmp=$(mktemp)
  cp "$HERE/exmail.toml.example" "$tmp"
  if [ -n "$HOSTNAME_ARG" ]; then sed -i "s|^hostname = .*|hostname = \"${HOSTNAME_ARG//[^A-Za-z0-9.-]/}\"|" "$tmp"; fi
  if [ -n "$DOMAIN_ARG" ]; then
    list=$(printf '%s' "$DOMAIN_ARG" | sed 's/[^A-Za-z0-9.,-]//g; s/,/", "/g')
    sed -i "s|^domains = .*|domains = [\"$list\"]|" "$tmp"
  fi
  if [ -f "$P/tls/fullchain.pem" ] && [ -f "$P/tls/privkey.pem" ]; then
    say "TLS certificate found: enabling [tls]"
    sed -i -e 's|^# \[tls\]|[tls]|' -e 's|^# cert = "/opt/exmail|cert = "/opt/exmail|' -e 's|^# key  = "/opt/exmail|key  = "/opt/exmail|' "$tmp"
  fi
  if [ -f "$P/owa/default.aspx" ]; then
    say "OWA client found: enabling [owa]"
    sed -i -e 's|^# \[owa\]|[owa]|' -e 's|^# client_dir = |client_dir = |' "$tmp"
  fi
  # ext4/xfs: exmail compresses the mail itself.
  sed -i 's|^compression = "none"|compression = "zstd"|' "$tmp"
  run install -m 0640 -o root -g "$SVC" "$tmp" "$CONF"
  rm -f "$tmp"
fi

say "installing /etc/systemd/system/exmail.service"
run install -m 0644 -o root -g root "$HERE/exmail.service" /etc/systemd/system/exmail.service
if [ -f "$HERE/exmail-renew-hook.sh" ]; then
  run install -m 0755 -o root -g root "$HERE/exmail-renew-hook.sh" "$P/exmail-renew-hook.sh"
fi
run systemctl daemon-reload
run systemctl enable exmail
say "done. Edit $CONF if needed, then: systemctl restart exmail"
