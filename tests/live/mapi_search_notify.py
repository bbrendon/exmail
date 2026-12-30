#!/usr/bin/env python3
"""What a session hears when a search folder has been searched, with and without hits, the results table being open: prints the
notifications of the lab Exchange and of exmail (target/debug/exmail) to compare by eye. The numbers are handles.
Usage: tests/e2e/.venv/bin/python tests/live/mapi_search_notify.py   (two messages and a search folder, deleted again)"""
import sys,os,re,time,uuid,struct,threading,warnings; warnings.filterwarnings('ignore')
W=os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))); sys.path.insert(0,W+'/tests/live')
import ews_compare as ews, mapi_diff as md
from mapi_wire import *
def decode(b):
    out=[];p=0
    while p<len(b):
        rop=b[p]
        if rop!=0x2A: out.append(f'rop {rop:02X} @{p} rest {b[p:p+40].hex()}'); break
        h,l,fl=struct.unpack_from('<IBH',b,p+1); s=p; p+=8
        t=fl&0xfff; d=f'h={h:X} flags={fl:04X}'
        if t==0x100:
            ev,=struct.unpack_from('<H',b,p); p+=2; d+=f' table ev={ev}'
            if ev in (3,4,5):
                p+=16+(4 if fl&0x8000 else 0)
                if ev!=4:
                    p+=16+(4 if fl&0x8000 else 0); n,=struct.unpack_from('<H',b,p); p+=2+n; d+=f' row[{n}]'
        else:
            p+=8
            if fl&0x8000: p+=8
            if t in (4,8,0x20,0x40):   # created deleted moved copied
                p+=8
            if t in (0x20,0x40): p+=8+(8 if fl&0x8000 else 0)
            if t in (4,0x10):
                n,=struct.unpack_from('<H',b,p); p+=2; tags=[] 
                if n!=0xffff:
                    for i in range(n): tags.append('%08X'%struct.unpack_from('<I',b,p)[0]); p+=4
                d+=f' tags={tags}'
            if fl&0x1000: d+=' total=%d'%struct.unpack_from('<I',b,p); p+=4
            if fl&0x2000: d+=' unread=%d'%struct.unpack_from('<I',b,p); p+=4
            if t==2: d+=' newmail?'; out.append(d); break
        out.append(d)
    return out
def run(t,post):
    w='zq'+uuid.uuid4().hex[:6]
    x=''.join(f'<t:Message><t:ItemClass>IPM.Note</t:ItemClass><t:Subject>s{i}</t:Subject><t:Body BodyType="Text">{w}</t:Body></t:Message>' for i in range(2))
    made=re.findall(r'ItemId Id="([^"]+)"',post(f'<m:CreateItem MessageDisposition="SaveOnly"><m:SavedItemFolderId><t:DistinguishedFolderId Id="drafts"/></m:SavedItemFolderId><m:Items>{x}</m:Items></m:CreateItem>').text)
    time.sleep(6 if t.name=='lab' else 1)
    c=t.client(); s=md.Sess(c,t.essdn); root,_=s.open_folder(s.root); print('==',t.name)
    sf=s.slot(); info=s.run(rop_create_search_folder(root,sf,'zz-n-'+w,'',0)).create_folder()[1]; fid=info['fid']
    try:
        def reg(inh,types,whole,f):
            o=s.slot(); r=c.execute(bytes([0x29,0,inh,o])+struct.pack('<H',types)+bytes([whole])+(b'' if whole else p64(f)+p64(0))); print(' register',hex(types),'handle',hex(c.handles[o]),r[:6].hex())
        reg(0,0x80|0x10,0,fid)
        q=w
        r=r_and(b'\x0b'+p32(0xffffffff)+r_content(1|1<<16,0x0EAF001F,q),r_content(2|1<<16,0x001A001F,'IPM.Note'))
        tb=s.slot(); cols=[0x67480014,0x674A0014,0x0037001F]; t0=time.time()
        def show(o,tag):
            i=o.find(b'\x2a') if o[:1]!=b'\x2a' else 0
            print(' ',tag,f'{time.time()-t0:.1f}s',o[:i].hex() if i>0 else ('' if i==0 else o[:12].hex()+f' ({len(o)})'),*(['\n      '+x for x in decode(o[i:])] if i>=0 else []))
        def polls(n=4):
            for i in range(n):
                time.sleep(.5); o=c.execute(b'')
                if o: show(o,'poll')
        none=r_and(b'\x0b'+p32(0xffffffff)+r_content(1|1<<16,0x0EAF001F,'zznonesuch'),r_content(2|1<<16,0x001A001F,'IPM.Note'))
        o=c.execute(rop_get_contents(sf,tb)+rop_set_columns(tb,cols)+rop_query_rows(tb,50)); print(' open',len(o),'table',hex(c.handles[tb]))
        for name,rr in (('hits',r),('none',none),('hits',r)):
            show(c.execute(rop_set_search_criteria(sf,rr,[s.ipm],0x26)),'30 '+name); polls()
            show(c.execute(rop_seek_row(tb,0,0)+rop_query_rows(tb,50)),'18,15')
            polls(2)
        code,row=s.props(sf,[0x36020003,0x36030003,0x67480014]); print('  counts',row)
        code,rows=s.run(rop_query_rows(tb,50)).query_rows(cols); print('  15 again',len(rows['rows']) if rows else ec_name(code))
        code,d=s.run(rop_get_search_criteria(sf,1,1)).get_search_criteria(); print('  state',hex(d['state']))
    finally:
        s.run(rop_delete_folder(root,fid,5)).delete_folder(); c.disconnect()
        post('<m:DeleteItem DeleteType="HardDelete"><m:ItemIds>'+''.join(f'<t:ItemId Id="{i}"/>' for i in made)+'</m:ItemIds></m:DeleteItem>')
L=ews.lab_side(); T=next(x for x in map(md.lab_target,range(9)) if x.user==L.smtp)
run(T,L.post)
with md.LocalServer(W+'/target/debug/exmail') as t:
    t.autodiscover()
    run(t,lambda b: ews.requests.post(t.base+'/EWS/Exchange.asmx',data=ews.envelope(b).encode(),auth=(t.user,t.pw),verify=False,headers={'Content-Type':'text/xml; charset=utf-8'}))
