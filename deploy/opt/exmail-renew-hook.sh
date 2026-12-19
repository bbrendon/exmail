#!/bin/bash
# certbot deploy hook: publish the Let's Encrypt certificate for exmail and reload the service.
# Installed as /opt/exmail/exmail-renew-hook.sh; certbot finds it through the symlink
# /etc/letsencrypt/renewal-hooks/deploy/exmail.sh (made by scripts/vm-migrate-opt.sh).
# The certbot lineage name can be overridden with EXMAIL_CERT_LINEAGE.
set -euo pipefail

LIVE=/etc/letsencrypt/live/${EXMAIL_CERT_LINEAGE:-exmail-wildcard}
DEST=/opt/exmail/tls

if [ ! -f "$LIVE/fullchain.pem" ] || [ ! -f "$LIVE/privkey.pem" ]; then
  echo "exmail hook: $LIVE certificate not found; nothing to publish" >&2
  exit 0
fi

install -d -o root -g exmail -m 0750 "$DEST"
install -o root -g exmail -m 0640 "$LIVE/fullchain.pem" "$DEST/fullchain.pem"
install -o root -g exmail -m 0640 "$LIVE/privkey.pem" "$DEST/privkey.pem"
echo "exmail hook: published $(openssl x509 -in "$DEST/fullchain.pem" -noout -subject -enddate | tr '\n' ' ')"

# Certificates only: SIGHUP re-reads cert and key without dropping connections.
if systemctl is-active --quiet exmail.service 2>/dev/null; then
  systemctl reload exmail.service || systemctl try-restart exmail.service || true
fi
