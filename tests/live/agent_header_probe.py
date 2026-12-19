#!/usr/bin/env python3
"""Prints the whole InternetMessageHeaders of the messages the lab's Mailbox Rules Agent generates: an out-of-office reply,
a rule forward, a rule redirect and a rule reply (Exchange: AgentGeneratedMessageLoopChecker.StampDiagnosticHeaders).

Lab only (reatest1 and reatest2). Everything is named "ZZagent ..." and removed at the end; the OOF setting is restored.
Usage: tests/e2e/.venv/bin/python tests/live/agent_header_probe.py
"""
import html
import os
import re
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import ews_compare as E  # noqa: E402

GET = ('<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="item:ItemClass"/>'
       '<t:FieldURI FieldURI="item:InternetMessageHeaders"/></t:AdditionalProperties></m:ItemShape><m:ItemIds><t:ItemId Id="{}"/></m:ItemIds></m:GetItem>')


def find(side, folder, text):
    r = side.post('<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="item:Subject"/></t:AdditionalProperties></m:ItemShape>'
                  '<m:IndexedPageItemView MaxEntriesReturned="200" Offset="0" BasePoint="Beginning"/><m:Restriction><t:Contains ContainmentMode="Substring" ContainmentComparison="IgnoreCase">'
                  f'<t:FieldURI FieldURI="item:Subject"/><t:Constant Value="{text}"/></t:Contains></m:Restriction><m:ParentFolderIds><t:DistinguishedFolderId Id="{folder}"/></m:ParentFolderIds></m:FindItem>')
    return re.findall(r'<t:ItemId Id="([^"]+)"[^>]*/><t:Subject>([^<]*)<', r.text)


def send(side, to, subject):
    r = side.post(f'<m:CreateItem MessageDisposition="SendOnly"><m:Items><t:Message><t:Subject>{subject}</t:Subject><t:Body BodyType="Text">hi</t:Body><t:ToRecipients><t:Mailbox>'
                  f'<t:EmailAddress>{to}</t:EmailAddress></t:Mailbox></t:ToRecipients></t:Message></m:Items></m:CreateItem>')
    print("sent", subject, re.findall(r"ResponseCode>([^<]*)", r.text))


def rule(side, name, word, action):
    r = side.post('<m:UpdateInboxRules><m:RemoveOutlookRuleBlob>false</m:RemoveOutlookRuleBlob><m:Operations><t:CreateRuleOperation><t:Rule>'
                  f'<t:DisplayName>{name}</t:DisplayName><t:Priority>1</t:Priority><t:IsEnabled>true</t:IsEnabled><t:Conditions><t:ContainsSubjectStrings><t:String>{word}</t:String>'
                  f'</t:ContainsSubjectStrings></t:Conditions><t:Actions>{action}</t:Actions></t:Rule></t:CreateRuleOperation></m:Operations></m:UpdateInboxRules>')
    print("rule", name, re.findall(r"ResponseCode>([^<]*)", r.text), re.findall(r"ErrorMessage>([^<]*)", r.text))


def show(side, label, text):
    for _ in range(25):
        hit = [i for i, s in find(side, "inbox", text)]
        if hit:
            break
        time.sleep(2)
    print(f"## {label}")
    if not hit:
        print("   (did not arrive)")
        return
    g = side.post(GET.format(hit[0])).text
    print("   class:", re.findall(r"<t:ItemClass>([^<]*)", g))
    for m in re.finditer(r'<t:InternetMessageHeader HeaderName="([^"]*)">([^<]*)<', g):
        print(f"   {m.group(1)}: {html.unescape(m.group(2))[:160]!r}")


def clean(side):
    E.sweep(side)  # the rules (named ZZ...) and the items whose subject starts with ZZ
    for f in ("inbox", "drafts", "sentitems", "deleteditems"):
        for i, _ in find(side, f, "ZZagent"):
            side.post(f'<m:DeleteItem DeleteType="HardDelete"><m:ItemIds><t:ItemId Id="{i}"/></m:ItemIds></m:DeleteItem>')


def main():
    a, b = E.lab_side(), E.lab_other_side()
    saved = b.post(E.OOF_REQ.format(b.smtp)).text
    clean(a)
    clean(b)
    try:
        box = f"<t:Address><t:EmailAddress>{a.smtp}</t:EmailAddress></t:Address>"
        rule(b, "ZZagent fwd", "ZZagent one", f"<t:ForwardToRecipients>{box}</t:ForwardToRecipients>")
        rule(b, "ZZagent red", "ZZagent two", f"<t:RedirectToRecipients>{box}</t:RedirectToRecipients>")
        r = b.post('<m:CreateItem MessageDisposition="SaveOnly"><m:Items><t:Message><t:ItemClass>IPM.Note.Rules.ReplyTemplate.Microsoft</t:ItemClass><t:Subject>ZZagent answer</t:Subject>'
                   '<t:Body BodyType="Text">got it</t:Body></t:Message></m:Items></m:CreateItem>')
        tid = re.search(r'<t:ItemId Id="([^"]+)"', r.text)
        if tid:
            rule(b, "ZZagent rep", "ZZagent three", f'<t:ServerReplyWithMessage Id="{tid.group(1)}"/>')
        # A forward skips the sender of the message, so the mailbox writes to itself.
        send(b, b.smtp, "ZZagent one")
        send(b, b.smtp, "ZZagent two")
        send(a, b.smtp, "ZZagent three")
        show(a, "rule forward", "ZZagent one")
        show(a, "rule redirect", "ZZagent two")
        show(a, "rule reply", "ZZagent answer")
        b.post(f'<m:SetUserOofSettingsRequest><t:Mailbox><t:Address>{b.smtp}</t:Address></t:Mailbox><t:UserOofSettings><t:OofState>Enabled</t:OofState><t:ExternalAudience>None</t:ExternalAudience>'
               '<t:InternalReply><t:Message>ZZ oof internal</t:Message></t:InternalReply><t:ExternalReply><t:Message/></t:ExternalReply></t:UserOofSettings></m:SetUserOofSettingsRequest>')
        time.sleep(3)
        send(a, b.smtp, "ZZagent four")
        show(a, "out-of-office reply", "ZZagent four")
    finally:
        E.restore_oof(b, saved)
        clean(a)
        clean(b)
        left = [s for x in (a, b) for f in ("inbox", "drafts", "sentitems", "deleteditems") for _, s in find(x, f, "ZZagent")]
        print("left behind:", left, "rules:", re.findall(r"DisplayName>(ZZ[^<]*)", a.post("<m:GetInboxRules/>").text + b.post("<m:GetInboxRules/>").text))
        now = b.post(E.OOF_REQ.format(b.smtp)).text
        print("OOF restored:", E.oof_summary(now) == E.oof_summary(saved))


if __name__ == "__main__":
    main()
