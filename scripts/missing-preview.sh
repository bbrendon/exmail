#!/bin/sh
# What the first directory sync of a new build would disconnect (analysis/124, "A user missing in AD"). The live
# installation is only read: the store is copied and the new binary does `directory sync --dry-run` on the copy.
#
#   sudo -u exmail sh -s /path/to/new/exmail < scripts/missing-preview.sh
#
# Second argument: the installation (default /opt/exmail). Lines "would disconnect" are the mailboxes; a user listed
# there who still has an account in AD is a fault: do not update. A "not decided" line says that AD could not be asked
# about the whole forest; those mailboxes stay as they are.
set -eu
new=$1
live=${2:-/opt/exmail}
umask 077
tmp=$(mktemp -d /var/tmp/exmail-preview.XXXXXX)
trap 'rm -rf "$tmp"' EXIT
python3 -I -c '
import sqlite3, sys
src = sqlite3.connect("file:" + sys.argv[1] + "?mode=ro", uri=True)
dst = sqlite3.connect(sys.argv[2])
src.backup(dst)
dst.close()
' "$live/data/store.db" "$tmp/store.db"
# The same configuration with the copy as its data directory. (A second data_dir key would be an error, not a choice.)
{
    printf 'data_dir = "%s"\n' "$tmp"
    sed '/^[[:space:]]*data_dir[[:space:]]*=/d' "$live/exmail.toml"
} > "$tmp/exmail.toml"
"$new" -c "$tmp/exmail.toml" directory sync --dry-run
