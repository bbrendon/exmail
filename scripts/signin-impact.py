"""Who the build of 2026-12-25 (d0a59cfc) locks out, and which phones it forgets at start-up. Read only.

sudo -u exmail python3 -I - < scripts/signin-impact.py
"""
import sqlite3
from datetime import datetime
d=sqlite3.connect('file:/opt/exmail/data/store.db?mode=ro',uri=True)
q=lambda s,*a:d.execute(s,a).fetchall()
print('accounts by source',q("select source,count(*) from account group by source"))
print('ad_missing',q("select a.id,a.source,a.ad_disabled,substr(t.value,1,25) from account_attr t join account a on a.id=t.account_id where t.name='ad_missing'"))
print('ad_disabled, with local password',q("select count(*),sum(password_hash is not null) from account where source='ad' and ad_disabled<>0"))
made=dict(q("select id,created_at from account"))
p=lambda s:datetime.fromisoformat(s.replace(' ','T').replace('Z','+00:00')[:19])
e=sqlite3.connect('file:/opt/exmail/data/eas/eas.db?mode=ro',uri=True)
r=e.execute("select account_id,first_seen from device").fetchall()
print('devices',len(r),'account gone',sum(a not in made for a,_ in r),'older than the account',[(a,f[:19],made[a][:19]) for a,f in r if a in made and p(f)<p(made[a])])
