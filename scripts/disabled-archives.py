"""The archives disabled before the update: the new build makes each a disconnected mailbox and destroys it
MailboxRetention (30 days) later, unless Enable-Mailbox -Archive brings it back (analysis/124). Read only.

sudo -u exmail python3 -I - < scripts/disabled-archives.py
"""
import sqlite3
import sys

path = sys.argv[1] if len(sys.argv) > 1 else '/opt/exmail/data/store.db'
d = sqlite3.connect(f'file:{path}?mode=ro', uri=True)
rows = d.execute(
    'select p.primary_address, l.guid, count(i.id), coalesce(sum(i.size), 0) from archive_link l '
    'join account p on p.id = l.primary_id left join item i on i.account_id = l.archive_id '
    'where l.active = 0 group by l.archive_id order by p.primary_address'
).fetchall()
for address, guid, items, size in rows:
    print(f'{address}  archive {guid}  {items} items, {size} bytes')
print(f'{len(rows)} disabled archives')
