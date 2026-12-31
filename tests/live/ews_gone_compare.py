#!/usr/bin/env python3
"""What EWS says about items that are gone, on the lab and on a local exmail: DeleteItem again (one, two, by type), the
ChangeKeys of deletions and notification events, the type in ChangeKeys, the text of a missing item.

Usage: tests/e2e/.venv/bin/python tests/live/ews_gone_compare.py target/debug/exmail [other]   (other: lab account reatest2)
Creates "ZZGone" items in the default folders of the test account and deletes them again.
"""
import base64,os,re,sys,time,uuid
sys.path.insert(0,os.path.dirname(os.path.abspath(__file__)))
import ews_compare as E
V13="Exchange2013_SP1"; ids=lambda t: re.findall(r'<t:ItemId Id="([^"]+)" ChangeKey="([^"]+)"',t)
typ=lambda ck:int.from_bytes(base64.b64decode(ck)[:4],"little")
def run(s,out):
    short=lambda t:[(c,re.sub(r".*store\., ","",(re.search(r"<m:MessageText>([^<]*)",b) or ["",""])[1])[:70]) for c,b in re.findall(r"<m:\w+ResponseMessage ResponseClass=\"(\w+)\">(.*?)</m:\w+ResponseMessage>",t,re.S)] or re.sub(r".*<s:Body","",t)[-420:]
    P=lambda b,v=V13:s.post(b,version=v).text
    def make(fold,el,extra=""): return ids(P(f'<m:CreateItem {extra}><m:SavedItemFolderId><t:DistinguishedFolderId Id="{fold}"/></m:SavedItemFolderId><m:Items>{el}</m:Items></m:CreateItem>'))[0]
    msg=lambda x="":make("inbox",f'<t:Message><t:Subject>ZZGone</t:Subject>{x}</t:Message>','MessageDisposition="SaveOnly"')
    K={"msg":msg,"note":lambda:make("inbox",'<t:Message><t:ItemClass>IPM.StickyNote</t:ItemClass><t:Subject>ZZGone</t:Subject></t:Message>','MessageDisposition="SaveOnly"'),
       "post":lambda:make("inbox",'<t:PostItem><t:ItemClass>IPM.Post</t:ItemClass><t:Subject>ZZGone</t:Subject></t:PostItem>','MessageDisposition="SaveOnly"'),
       "custom":lambda:make("inbox",'<t:Message><t:ItemClass>IPM.Note.ZZ</t:ItemClass><t:Subject>ZZGone</t:Subject></t:Message>','MessageDisposition="SaveOnly"'),
       "cal":lambda:make("calendar",'<t:CalendarItem><t:Subject>ZZGone</t:Subject><t:Start>2027-02-01T10:00:00Z</t:Start><t:End>2027-02-01T11:00:00Z</t:End></t:CalendarItem>','SendMeetingInvitations="SendToNone"'),
       "task":lambda:make("tasks",'<t:Task><t:Subject>ZZGone</t:Subject></t:Task>'),"con":lambda:make("contacts",'<t:Contact><t:GivenName>ZZGone</t:GivenName></t:Contact>'),
       "dl":lambda:make("contacts",'<t:DistributionList><t:DisplayName>ZZGone</t:DisplayName></t:DistributionList>')}
    A='SendMeetingCancellations="SendToNone" AffectedTaskOccurrences="AllOccurrences"'
    dele=lambda refs:P(f'<m:DeleteItem DeleteType="HardDelete" {A}><m:ItemIds>{refs}</m:ItemIds></m:DeleteItem>')
    r=lambda i,ck=True:f'<t:ItemId Id="{i[0]}"'+(f' ChangeKey="{i[1] if ck is True else ck}"' if ck else "")+"/>"
    st=lambda t:re.search(r"<m:SyncState>([^<]*)",t)[1]
    def sync(fold,x,v=V13):
        while True:
            t=P(f'<m:SyncFolderItems><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape></m:ItemShape><m:SyncFolderId><t:DistinguishedFolderId Id="{fold}"/></m:SyncFolderId>{"<m:SyncState>"+x+"</m:SyncState>" if x else ""}<m:MaxChangesReturned>512</m:MaxChangesReturned></m:SyncFolderItems>',v)
            if "InRange>false" not in t: return t
            x=st(t)
    dk=lambda t:re.findall(r'<t:Delete><t:ItemId Id="[^"]*"(?: ChangeKey="([^"]*)")?',t) or re.sub(r'.*<s:Body','',t)[-260:] 
    made={}
    for k,f in K.items():
        try: made[k]=[f() for _ in range(2)]
        except IndexError: out['cannot create '+k]=True
    out["types in ChangeKey"]={k:typ(v[0][1]) for k,v in made.items()}
    ys={f:st(sync(f,"")) for f in ("calendar","tasks","contacts")}
    try: y7=st(sync("calendar","","Exchange2007"))
    except Exception: y7=None
    for v in made.values(): dele("".join(map(r,v)))
    for f,y in ys.items(): out["sync deletes "+f]=dk(sync(f,y))
    out["sync deletes, Exchange2007"]=dk(sync("calendar",y7,"Exchange2007")) if y7 else "no state"
    for k,v in made.items(): out["2 gone "+k]=short(dele("".join(map(r,v))))
    m,c=made["msg"],made["cal"]
    out["2 gone no keys"]=short(dele(r(m[0],None)+r(m[1],None))); out["2 gone one key"]=short(dele(r(m[0])+r(m[1],None)))
    out["2 gone, short key 9"]=short(dele(r(m[0],"CQAAAA==")+r(m[1],"CQAAAA=="))); out["2 gone cal, key 9"]=short(dele(r(c[0],"CQAAAA==")+r(c[1],"CQAAAA=="))); out["gone msg+gone cal"]=short(dele(r(m[0])+r(c[0])))
    out["2 gone, Exchange2007"]=short(P(f'<m:DeleteItem DeleteType="HardDelete"><m:ItemIds>{r(m[0])}{r(m[1])}</m:ItemIds></m:DeleteItem>',"Exchange2007"))
    # the text of a missing item: a named property the mailbox knows, does not know; other operations
    n="ZZ"+uuid.uuid4().hex[:8]; ext=f'<t:ExtendedFieldURI PropertySetId="{uuid.uuid4()}" PropertyName="{n}" PropertyType="String"/>'
    get=lambda b,x="":short(P(f'<m:GetItem><m:ItemShape><t:BaseShape>{b}</t:BaseShape>{"<t:AdditionalProperties>"+x+"</t:AdditionalProperties>" if x else ""}</m:ItemShape><m:ItemIds>{r(m[0])}</m:ItemIds></m:GetItem>'))
    out["get, named prop unknown"]=get("IdOnly",ext)
    x=msg(f'<t:ExtendedProperty>{ext}<t:Value>a</t:Value></t:ExtendedProperty>'); out["get, named prop known"]=get("IdOnly",ext); dele(r(x))
    out["get, tagged prop"]=get("IdOnly",'<t:ExtendedFieldURI PropertyTag="0x1035" PropertyType="String"/>')
    out["get, id prop unknown"]=get("IdOnly",f'<t:ExtendedFieldURI PropertySetId="{uuid.uuid4()}" PropertyId="34000" PropertyType="String"/>')
    # notifications
    x=[msg(),msg()]
    sub=P('<m:Subscribe><m:PullSubscriptionRequest><t:FolderIds><t:DistinguishedFolderId Id="inbox"/></t:FolderIds><t:EventTypes><t:EventType>DeletedEvent</t:EventType><t:EventType>MovedEvent</t:EventType></t:EventTypes><t:Timeout>5</t:Timeout></m:PullSubscriptionRequest></m:Subscribe>')
    dele(r(x[0])); mv=ids(P(f'<m:MoveItem><m:ToFolderId><t:DistinguishedFolderId Id="drafts"/></m:ToFolderId><m:ItemIds>{r(x[1])}</m:ItemIds></m:MoveItem>'))
    time.sleep(5); w=re.search(r"<\w:SubscriptionId>([^<]*)</\w:SubscriptionId><\w:Watermark>([^<]*)",sub)
    e=P(f'<m:GetEvents><m:SubscriptionId>{w[1]}</m:SubscriptionId><m:Watermark>{w[2]}</m:Watermark></m:GetEvents>') if w else sub
    out["events"]=[(a,[(g,k or None) for g,k in re.findall(r'<t:(\w+) Id="[^"]*"(?: ChangeKey="([^"]*)")?',b)]) for a,b in re.findall(r"<t:(\w+Event)>(.*?)</t:\1>",e,re.S)] or e[-400:]
    if mv: dele(r(mv[0]))
from concurrent.futures import ThreadPoolExecutor
srv,tmp=E.start_local(sys.argv[1]); a,b={},{}
try:
    with ThreadPoolExecutor(2) as p:
        for f in [p.submit(run,(E.lab_other_side if len(sys.argv)>2 else E.lab_side)(),a),p.submit(run,E.local_side(f"https://127.0.0.1:{E.PORT}/EWS/Exchange.asmx"),b)]:
            try: f.result()
            except Exception as e: print("ERR",repr(e)[:300])
finally: srv.terminate(); srv.wait()
for k in list(a)+[k for k in b if k not in a]: print("same" if a.get(k)==b.get(k) else "DIFF",k,"\n   lab  ",str(a.get(k))[:420],*(() if a.get(k)==b.get(k) else ("\n   local",str(b.get(k))[:420])))
