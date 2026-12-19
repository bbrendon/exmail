#!/usr/bin/env bash
# Throwaway exmail + load run. Usage:
#   run-scenario.sh <name> <users> <seed-per-mailbox> [exmail-load run args...]
# Env: WORK (default <repo>/target/loadtest/<name>, a real disk: /tmp may be tmpfs), EXMAIL (release binary), LOAD (exmail-load binary).
# Everything binds to 127.0.0.1. The data dir is deleted at the end unless KEEP=1.
set -euo pipefail
name=$1; users=$2; seed=$3; shift 3
ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
T=${CARGO_TARGET_DIR:-$ROOT/target/agent-load}/release
EXMAIL=${EXMAIL:-$T/exmail}; LOAD=${LOAD:-$T/exmail-load}
WORK=${WORK:-$ROOT/target/loadtest/$name}
rm -rf "$WORK"; mkdir -p "$WORK"
ulimit -n 200000 2>/dev/null || ulimit -n "$(ulimit -Hn)"
cat > "$WORK/exmail.toml" <<TOML
hostname = "mail.load.test"
domains = ["load.test"]
data_dir = "$WORK/data"
[listen]
https = "127.0.0.1:18443"
smtp = "127.0.0.1:18025"
submission = "127.0.0.1:18587"
imaps = "127.0.0.1:18993"
imap = "127.0.0.1:18143"
pop3 = "127.0.0.1:18110"
pop3s = "127.0.0.1:18995"
TOML
"$LOAD" setup --exmail "$EXMAIL" --config "$WORK/exmail.toml" --total-users "$users" | tee "$WORK/setup-users.log"
"$EXMAIL" -c "$WORK/exmail.toml" > "$WORK/exmail.log" 2>&1 &
SRV=$!
trap 'kill $SRV 2>/dev/null; wait $SRV 2>/dev/null; [ "${KEEP:-0}" = 1 ] || rm -rf "$WORK/data"' EXIT
for p in 18443 18025 18587 18993; do
  for _ in $(seq 100); do (echo > /dev/tcp/127.0.0.1/$p) 2>/dev/null && break; sleep 0.1; done
done
if [ "$seed" -gt 0 ]; then "$LOAD" setup --total-users "$users" --seed "$seed" | tee "$WORK/setup-seed.log"; fi
du -sh "$WORK/data" | sed 's/^/data dir after seeding: /'
"$LOAD" run --total-users "$users" --server-pid "$SRV" "$@" | tee "$WORK/run.log"
du -sh "$WORK/data" | sed 's/^/data dir at end: /'
