#!/usr/bin/env bash
# Builds the release binaries and makes dist/exmail-<version>-linux-x86_64.tar.gz:
#   exmail-<version>-linux-x86_64/{bin/, deploy/install.sh, deploy/exmail.service, config/exmail.example.toml, docs/}
# Unpack it on the target (Debian 12/13, x86_64) and run  ./deploy/install.sh  as root.
# Honors CARGO_TARGET_DIR. Set SKIP_BUILD=1 to package binaries that are already built.
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
cd "$ROOT"

VERSION=$(sed -n '/^\[workspace.package\]/,/^\[/{s/^version *= *"\(.*\)"/\1/p}' Cargo.toml | head -n1)
[ -n "$VERSION" ] || { echo "cannot read the version from Cargo.toml" >&2; exit 1; }
[ "$(uname -m)" = x86_64 ] || { echo "this script packages linux-x86_64 only" >&2; exit 1; }

if [ "${SKIP_BUILD:-0}" != 1 ]; then
  cargo build --release --locked -p exmail -p ex-migrate -p ex-directory
fi
OUT=${CARGO_TARGET_DIR:-$ROOT/target}/release

NAME=exmail-$VERSION-linux-x86_64
STAGE=$(mktemp -d)
trap 'rm -rf "$STAGE"' EXIT
D=$STAGE/$NAME
mkdir -p "$D/bin" "$D/deploy" "$D/config"
for b in exmail exmail-migrate; do
  [ -x "$OUT/$b" ] || { echo "missing $OUT/$b" >&2; exit 1; }
  install -m 0755 "$OUT/$b" "$D/bin/$b"
done
install -m 0755 deploy/install.sh "$D/deploy/install.sh"
install -m 0644 deploy/exmail.service "$D/deploy/exmail.service"
install -m 0644 config/exmail.example.toml "$D/config/exmail.example.toml"
cp -r docs "$D/docs"

mkdir -p "$ROOT/dist"
# Reproducible-ish: sorted names, root ownership, fixed mtime from the last commit when available.
MTIME=$(git -C "$ROOT" log -1 --format=%cI 2>/dev/null || date -Iseconds)
tar --sort=name --owner=0 --group=0 --numeric-owner --mtime="$MTIME" -C "$STAGE" -czf "$ROOT/dist/$NAME.tar.gz" "$NAME"
(cd "$ROOT/dist" && sha256sum "$NAME.tar.gz" >"$NAME.tar.gz.sha256")
echo "$ROOT/dist/$NAME.tar.gz"
