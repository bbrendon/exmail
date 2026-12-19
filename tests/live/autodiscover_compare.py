#!/usr/bin/env python3
"""Compare Autodiscover (POX Outlook/MobileSync, SOAP, v2 JSON, probes, errors) of the lab Exchange SE and exmail.

Every scenario sends the same request to both servers and diffs a normalised view of the answer: status, the
response headers that matter, and the body (GUIDs and per-mailbox values masked).  Known and intentional
differences (KNOWN) are listed but do not fail the run.  Test accounts only (reatest1/reatest2), no wrong
passwords are ever sent; passwords are read from analysis/raw/lab-credentials.txt and never printed.

    tests/e2e/.venv/bin/python tests/live/autodiscover_compare.py --spawn target/debug/exmail [--show] [--only pox,soap]
    tests/e2e/.venv/bin/python tests/live/autodiscover_compare.py --exmail https://127.0.0.1:18443 --exmail-password Secret-1

--spawn starts a private exmail (temp data dir, host name and domain of the lab, the two test accounts with the
password Secret-1, port 18443) and stops it at the end.  The lab is https://192.0.2.104 unless --lab says otherwise.
"""
import argparse
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
import warnings

import requests

warnings.filterwarnings("ignore")
ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
USERS = ("reatest1@contoso.com", "reatest2@contoso.com")
NS_OL_REQ = "http://schemas.microsoft.com/exchange/autodiscover/outlook/requestschema/2006"
NS_OL = "http://schemas.microsoft.com/exchange/autodiscover/outlook/responseschema/2006a"
NS_MS_REQ = "http://schemas.microsoft.com/exchange/autodiscover/mobilesync/requestschema/2006"
NS_MS = "http://schemas.microsoft.com/exchange/autodiscover/mobilesync/responseschema/2006"
OUTLOOK_UA = "Microsoft Office/16.0 (Windows NT 10.0; Microsoft Outlook 16.0.10000; Pipe)"
# Response headers that vary per request or per front end and say nothing about the protocol.
NOISE = {
    "date", "content-length", "set-cookie", "request-id", "x-calculatedbetarget", "x-owa-version", "x-powered-by",
    "x-aspnet-version", "server", "x-diaginfo", "x-beserver", "x-feserver", "content-encoding", "vary", "connection",
    "keep-alive", "transfer-encoding", "x-ms-diagnostics", "x-ms-exchange-diagnostics", "x-transactionid",
    "strict-transport-security", "x-fefront-end-httpstatus", "x-ms-backoffduration", "x-requestid", "ms-cv",
    "access-control-allow-origin", "x-content-type-options", "accept-ranges", "etag", "last-modified",
}
# Scenario -> reason, for differences that are understood and deliberately kept.
KNOWN = {
    "ms own": "the lab has no external ActiveSync URL (status 1 'No external URL ...'); exmail has one host that is also the external one",
    "ms other user": "same as 'ms own'",
    "ms recipient *": "same as 'ms own' (mailbox kinds only; groups and contacts are always compared)",
    "ol path no file": "lab: WCF/IIS 500 page for POST to the directory itself; exmail answers like autodiscover.xml",
    "ol path no slash": "same as 'ol path no file'",
    "get root authed": "lab: 500 'NegotiateSecurityContext failed' page for GET of the directory; exmail 404",
    "head xml": "lab serves HEAD of the .xml as a static file (200); exmail answers 405",
    "get healthcheck": "health check page is Exchange's own front end page (lab: upper-case FQDN, no content type); see ex-http",
    "gus basic": "ExternalEwsUrl: the lab has no external EWS URL (SettingIsNotAvailable); exmail's one host is the external name",
    "gds basic": "ExternalEwsUrl/ExternalEwsVersion: see 'gus basic'",
    "gds unknown domain": "see 'gus basic'",
    "v2 contact": "the lab redirects an unknown address like 'the next user of the sorted directory' (AutoDiscoverV2.ExecuteOnPremEndFlow, order of AD); exmail does not reproduce the order",
    "v2 long": "HTTP.sys refuses a URL segment of more than 260 characters (400 Invalid URL); see ex-http",
    "gfi no domain": "WCF DeserializationFailed fault with the XML position; exmail answers like an empty domain",
    "gds each setting": "MobileMailboxPolicy and the external server settings: see SETTINGS_NOT_COMPARED",
    "method HEAD dir authed": "lab: the directory itself is a 500 'NegotiateSecurityContext failed' page for every verb (Windows authentication); exmail answers like an unknown file",
    "method PUT dir authed": "same as 'method HEAD dir authed'",
    "method DELETE dir authed": "same as 'method HEAD dir authed'",
    "method PATCH dir authed": "same as 'method HEAD dir authed'",
    "get metadata json": "OAuth metadata is not served (hybrid/partner applications only)",
    "ol recipient shared mailbox": "a just-created lab mailbox has no EcpUrl-sms until the CalendarNotification assistant wrote msExchTextMessagingState (same once it ran)",
    "ol recipient shared as owner": "same as 'ol recipient shared mailbox'",
}
# POX lines of Exchange features exmail does not serve (no Active Directory, no unified messaging, no AD site) are
# dropped from both answers before comparing.  What exmail serves (OWA/ECP links, OAB URL, AuthPackage of the internal
# EXCH/EXHTTP blocks) is compared.
UNSERVED_LINES = re.compile(r"^\s*<(AD|UMUrl|GroupingInformation)>.*\n", re.M)
# exmail's one host name is also the external one, so exmail answers external parts a default Exchange install (no
# external URLs) does not: the whole EXPR block, a second EXHTTP block, the External part of WEB, the external URLs,
# and the `Anonymous` internal AuthPackage that follows an external `Negotiate`
# (UserSettingsProvider.GetInternalMailboxServerAuthenticationMethods).
EXTERNAL_ONLY_AUTH = re.compile(r"^\s*<AuthPackage>Anonymous</AuthPackage>\n", re.M)
EXHTTP_BLOCK = re.compile(r"^\s*<Protocol>\n\s*<Type>EXHTTP</Type>.*?</Protocol>\n", re.M | re.S)
EXPR_BLOCK = re.compile(r"^\s*<Protocol>\n\s*<Type>EXPR</Type>.*?</Protocol>\n", re.M | re.S)
EXTERNAL_BLOCK = re.compile(r"^\s*<External>\n.*?</External>\n", re.M | re.S)
EXTERNAL_URL = re.compile(r"^\s*<ExternalUrl>.*\n", re.M)


EX_SETUP = [
    ["New-DistributionGroup", "-Name", "zzad-grp", "-PrimarySmtpAddress", "zzad-grp@contoso.com"],
    ["New-DynamicDistributionGroup", "-Name", "zzad-dyn", "-PrimarySmtpAddress", "zzad-dyn@contoso.com", "-IncludedRecipients", "AllRecipients"],
    ["New-MailContact", "-Name", "zzad-contact", "-ExternalEmailAddress", "zzad-contact@example.org"],
    ["New-MailUser", "-Name", "zzad-mu", "-ExternalEmailAddress", "zzad-mu@example.org"],
    ["New-Mailbox", "-Shared", "-Name", "zzad-shared", "-PrimarySmtpAddress", "zzadshared@contoso.com"],
    ["Set-Mailbox", "reatest2", "-EmailAddresses", "@{add='smtp:zzad-alias@contoso.com'}"],
    ["Add-MailboxPermission", "zzad-shared", "-User", "reatest1", "-AccessRights", "FullAccess", "-AutoMapping", "$true"],
]
# The same objects in the lab (scripts/lab-exch.sh); remove them again with Remove-* when the run is done.
LAB_SETUP = """New-DistributionGroup -Name zzad-grp -Alias zzadgrp -PrimarySmtpAddress zzad-grp@contoso.com
New-DynamicDistributionGroup -Name zzad-dyn -Alias zzaddyn -PrimarySmtpAddress zzad-dyn@contoso.com -IncludedRecipients AllRecipients
New-MailContact -Name zzad-contact -ExternalEmailAddress zzad-contact@example.org -Alias zzadcontact
New-MailUser -Name zzad-mu -Alias zzadmu -ExternalEmailAddress zzad-mu@example.org -UserPrincipalName zzad-mu@contoso.com -Password (ConvertTo-SecureString '<password>' -AsPlainText -Force)
Set-Mailbox reatest2 -EmailAddresses @{add='smtp:zzad-alias@contoso.com'}
New-Mailbox -Shared -Name zzad-shared -Alias zzadshared
Add-MailboxPermission zzad-shared -User reatest1 -AccessRights FullAccess -AutoMapping $true"""


def mask_unserved(text, mine):
    # The first EXHTTP block is the internal one (Ntlm), compared; the external one exists in exmail only.
    seen = []
    text = EXHTTP_BLOCK.sub(lambda m: m.group(0) if not seen and not seen.append(1) else "", text)
    text = EXPR_BLOCK.sub("", text)
    text = UNSERVED_LINES.sub("", text)
    text = EXTERNAL_ONLY_AUTH.sub("", text)
    if mine:
        text = EXTERNAL_BLOCK.sub("", text)
        text = EXTERNAL_URL.sub("", text)
    return text



# GetUserSettings settings that are not compared: the lab has no external URLs or external RPC server (exmail's one host
# is also the external one), and exmail has no Active Directory, unified messaging, photos service, document sharing,
# AD site or MobileMailboxPolicy (served by ex-eas only).  Everything else, OWA/ECP, OAB and the authentication
# packages included, is compared.
SETTINGS_NOT_COMPARED = {
    "ExternalEwsUrl", "ExternalEmwsUrl", "EwsPartnerUrl", "ExternalEwsVersion", "ExternalOABUrl", "ExternalWebClientUrls",
    "ExternalMailboxServer", "ExternalMailboxServerRequiresSSL", "ExternalMailboxServerAuthenticationMethods", "ExchangeRpcUrl",
    "InternalMailboxServerAuthenticationMethods", "ExternalServerExclusiveConnect", "ExternalImap4Connections",
    "ExternalPop3Connections", "ExternalSmtpConnections", "ActiveDirectoryServer", "InternalUMUrl", "ExternalUMUrl",
    "InternalPhotosUrl", "ExternalPhotosUrl", "DocumentSharingLocations", "GroupingInformation", "MobileMailboxPolicy",
}
SETTINGS_NOT_COMPARED_PREFIX = ("ExternalEcp",)
USER_SETTING = re.compile(r"<UserSetting [^>]*>\n<Name>(\w+)</Name>\n.*?</UserSetting>\n?", re.S)


def mask_settings(text):
    def drop(m):
        n = m.group(1)
        return "" if n in SETTINGS_NOT_COMPARED or n.startswith(SETTINGS_NOT_COMPARED_PREFIX) else m.group(0)
    text = USER_SETTING.sub(drop, text)
    return re.sub(r"<UserSettings>\s*</UserSettings>", "<UserSettings/>", text)


def req_ol(email, schema=NS_OL, extra=""):
    return (f'<?xml version="1.0" encoding="utf-8"?><Autodiscover xmlns="{NS_OL_REQ}"><Request>'
            f'<EMailAddress>{email}</EMailAddress>{extra}<AcceptableResponseSchema>{schema}</AcceptableResponseSchema></Request></Autodiscover>')


def req_ms(email, schema=NS_MS):
    return (f'<?xml version="1.0" encoding="utf-8"?><Autodiscover xmlns="{NS_MS_REQ}"><Request>'
            f'<EMailAddress>{email}</EMailAddress><AcceptableResponseSchema>{schema}</AcceptableResponseSchema></Request></Autodiscover>')


def soap(action, body, to="https://texch.contoso.com/autodiscover/autodiscover.svc", version="Exchange2013"):
    return (
        '<?xml version="1.0" encoding="utf-8"?><soap:Envelope xmlns:soap="http://schemas.xmlsoap.org/soap/envelope/" '
        'xmlns:a="http://www.w3.org/2005/08/addressing" xmlns:exm="http://schemas.microsoft.com/exchange/services/2006/messages" '
        'xmlns:ex="http://schemas.microsoft.com/exchange/services/2006/types" '
        'xmlns:auto="http://schemas.microsoft.com/exchange/2010/Autodiscover"><soap:Header>'
        f'<a:Action soap:mustUnderstand="1">http://schemas.microsoft.com/exchange/2010/Autodiscover/Autodiscover/{action}</a:Action>'
        f'<a:To soap:mustUnderstand="1">{to}</a:To><a:ReplyTo><a:Address>http://www.w3.org/2005/08/addressing/anonymous</a:Address></a:ReplyTo>'
        + (f'<auto:RequestedServerVersion>{version}</auto:RequestedServerVersion>' if version else '') +
        f'</soap:Header><soap:Body>{body}</soap:Body></soap:Envelope>')


def gus(users, settings):
    u = "".join(f"<auto:User><auto:Mailbox>{x}</auto:Mailbox></auto:User>" for x in users)
    s = "".join(f"<auto:Setting>{x}</auto:Setting>" for x in settings)
    return (f'<auto:GetUserSettingsRequestMessage><auto:Request><auto:Users>{u}</auto:Users>'
            f'<auto:RequestedSettings>{s}</auto:RequestedSettings></auto:Request></auto:GetUserSettingsRequestMessage>')


def gds(domains, settings):
    d = "".join(f"<auto:Domain>{x}</auto:Domain>" for x in domains)
    s = "".join(f"<auto:Setting>{x}</auto:Setting>" for x in settings)
    return (f'<auto:GetDomainSettingsRequestMessage><auto:Request><auto:Domains>{d}</auto:Domains>'
            f'<auto:RequestedSettings>{s}</auto:RequestedSettings></auto:Request></auto:GetDomainSettingsRequestMessage>')


U1, U2 = USERS
ALL_USER_SETTINGS = [
    "UserDisplayName", "UserDN", "UserDeploymentId", "InternalMailboxServer", "InternalMailboxServerDN", "MailboxDN",
    "ActiveDirectoryServer", "CasVersion", "EwsSupportedSchemas", "InternalEwsUrl", "ExternalEwsUrl", "InternalEcpUrl",
    "ExternalEcpUrl", "InternalOABUrl", "ExternalOABUrl", "InternalUMUrl", "ExternalUMUrl", "InternalWebClientUrls",
    "ExternalWebClientUrls", "ExternalMailboxServer", "ExternalMailboxServerAuthenticationMethods", "EcpVoicemailUrlFragment",
    "EcpEmailSubscriptionsUrlFragment", "EcpTextMessagingUrlFragment", "EcpDeliveryReportUrlFragment", "EcpRetentionPolicyTagsUrlFragment",
    "EcpPublishingUrlFragment", "EcpPhotoUrlFragment", "EcpConnectUrlFragment", "EcpTeamMailboxUrlFragment", "EcpInstallExtensionUrlFragment",
    "PublicFolderInformation", "MobileMailboxPolicyInterface", "SocialNetworksOAuthInfoInternal", "SocialNetworksOAuthInfoExternal",
    "ExternalMailboxServerRequiresSSL", "ExternalImap4Connections", "ExternalPop3Connections", "ExternalSmtpConnections",
    "InternalRpcHttpServer", "InternalRpcHttpConnectivityRequiresSsl", "InternalRpcHttpAuthenticationMethod",
    "InternalMailboxServerAuthenticationMethods", "PublicFolderServer", "ExchangeRpcUrl",
    "InternalRpcClientServer", "AlternateMailboxes", "InternalServerExclusiveConnect", "ExternalServerExclusiveConnect",
    "MobileMailboxPolicy", "AutoDiscoverSMTPAddress", "MapiHttpEnabled", "MapiHttpServerUrl", "InternalMailboxServer",
]


def scenarios():
    """(name, group, method, path, headers, body, user)  user: None (anonymous), 1 or 2."""
    S = []
    add = lambda *a, **k: S.append((a[0], a[1], a[2], a[3], a[4] if len(a) > 4 else {}, a[5] if len(a) > 5 else None, k.get("user", 1)))
    ad = "/autodiscover/autodiscover.xml"
    xml = {"Content-Type": "text/xml; charset=utf-8"}
    ol = dict(xml, **{"User-Agent": OUTLOOK_UA})
    # ---- POX, Outlook
    add("ol own mapi1", "pox", "POST", ad, dict(ol, **{"X-MapiHttpCapability": "1"}), req_ol(U1))
    add("ol own no mapi header", "pox", "POST", ad, ol, req_ol(U1))
    add("ol own mapi 0", "pox", "POST", ad, dict(ol, **{"X-MapiHttpCapability": "0"}), req_ol(U1))
    add("ol own mapi 2", "pox", "POST", ad, dict(ol, **{"X-MapiHttpCapability": "2"}), req_ol(U1))
    add("ol own mapi junk", "pox", "POST", ad, dict(ol, **{"X-MapiHttpCapability": "x"}), req_ol(U1))
    add("ol own clientcanhandle", "pox", "POST", ad, dict(ol, **{"X-MapiHttpCapability": "1", "X-ClientCanHandle": "ExHttpInfo,Negotiate"}), req_ol(U1))
    add("ol own other ua", "pox", "POST", ad, dict(xml, **{"User-Agent": "Mozilla/5.0"}), req_ol(U1))
    add("ol own no ua", "pox", "POST", ad, xml, req_ol(U1))
    add("ol own outlook 2010 ua", "pox", "POST", ad, dict(xml, **{"User-Agent": "Microsoft Office/14.0 (Windows NT 6.1; Microsoft Outlook 14.0.7000; Pipe)"}), req_ol(U1))
    add("ol own mac ua", "pox", "POST", ad, dict(xml, **{"User-Agent": "Microsoft Office/16.0 (Mac OS X; Microsoft Outlook 16.50)"}), req_ol(U1))
    add("ol own uppercase address", "pox", "POST", ad, ol, req_ol(U1.upper()))
    add("ol other user", "pox", "POST", ad, dict(ol, **{"X-MapiHttpCapability": "1"}), req_ol(U2))
    add("ol unknown user", "pox", "POST", ad, ol, req_ol("nobody-zz@contoso.com"))
    add("ol unknown domain", "pox", "POST", ad, ol, req_ol("nobody@example.org"))
    add("ol not an address", "pox", "POST", ad, ol, req_ol("not-an-address"))
    add("ol legacydn", "pox", "POST", ad, ol, f'<?xml version="1.0" encoding="utf-8"?><Autodiscover xmlns="{NS_OL_REQ}"><Request><LegacyDN>/o=nothing/cn=x</LegacyDN><AcceptableResponseSchema>{NS_OL}</AcceptableResponseSchema></Request></Autodiscover>')
    add("ol both email and legacydn", "pox", "POST", ad, ol, req_ol(U1, extra="<LegacyDN>/o=nothing/cn=x</LegacyDN>"))
    add("ol wrong response schema", "pox", "POST", ad, ol, req_ol(U1, schema="http://example.org/x"))
    add("ol ms response schema", "pox", "POST", ad, ol, req_ol(U1, schema=NS_MS))
    add("ol no response schema", "pox", "POST", ad, ol, f'<?xml version="1.0" encoding="utf-8"?><Autodiscover xmlns="{NS_OL_REQ}"><Request><EMailAddress>{U1}</EMailAddress></Request></Autodiscover>')
    add("ol no address", "pox", "POST", ad, ol, f'<?xml version="1.0" encoding="utf-8"?><Autodiscover xmlns="{NS_OL_REQ}"><Request><AcceptableResponseSchema>{NS_OL}</AcceptableResponseSchema></Request></Autodiscover>')
    add("ol unknown namespace", "pox", "POST", ad, ol, f'<?xml version="1.0" encoding="utf-8"?><Autodiscover xmlns="http://example.org/ns"><Request><EMailAddress>{U1}</EMailAddress></Request></Autodiscover>')
    add("ol not xml", "pox", "POST", ad, ol, "this is not xml")
    add("ol empty body", "pox", "POST", ad, ol, "")
    add("ol wrong order", "pox", "POST", ad, ol, f'<?xml version="1.0" encoding="utf-8"?><Autodiscover xmlns="{NS_OL_REQ}"><Request><AcceptableResponseSchema>{NS_OL}</AcceptableResponseSchema><EMailAddress>{U1}</EMailAddress></Request></Autodiscover>')
    add("ol extra element", "pox", "POST", ad, ol, req_ol(U1, extra="<Foo>1</Foo>"))
    add("ol wrong content type", "pox", "POST", ad, {"Content-Type": "application/json", "User-Agent": OUTLOOK_UA}, req_ol(U1))
    add("ol no content type", "pox", "POST", ad, {"User-Agent": OUTLOOK_UA}, req_ol(U1))
    add("ol anonymous", "pox", "POST", ad, ol, req_ol(U1), user=None)
    add("ol path case", "pox", "POST", "/AutoDiscover/AutoDiscover.xml", ol, req_ol(U1))
    add("ol path no file", "pox", "POST", "/autodiscover/", ol, req_ol(U1))
    add("ol path no slash", "pox", "POST", "/autodiscover", ol, req_ol(U1))
    # ---- recipient kinds (LAB_SETUP / EX_SETUP)
    mh = dict(ol, **{"X-MapiHttpCapability": "1"})
    for nm, who in [("group", "zzad-grp@contoso.com"), ("dynamic group", "zzad-dyn@contoso.com"), ("contact", "zzad-contact@example.org"), ("mail user", "zzad-mu@example.org"),
                    ("alias", "zzad-alias@contoso.com"), ("shared mailbox", "zzadshared@contoso.com"), ("smtp: prefix", "SMTP:reatest2@contoso.com"),
                    ("mixed case", "ReaTest2@Contoso.COM"), ("padded", "  reatest2@contoso.com  ")]:
        add("ol recipient " + nm, "pox", "POST", ad, mh, req_ol(who))
        add("ms recipient " + nm, "mobilesync", "POST", ad, xml, req_ms(who))
    add("ol recipient shared as owner", "pox", "POST", ad, mh, req_ol("zzadshared@contoso.com"), user=2)
    add("ol anchor mailbox", "pox", "POST", ad, dict(mh, **{"X-AnchorMailbox": U2}), req_ol(U1))
    add("ol blank address", "pox", "POST", ad, mh, req_ol("   "))
    add("ms blank address", "mobilesync", "POST", ad, xml, req_ms("   "))
    add("ol padded schema", "pox", "POST", ad, mh, req_ol(U1, schema=f"  {NS_OL}\n"))
    add("ms padded schema", "mobilesync", "POST", ad, xml, req_ms(U1, schema=f" {NS_MS} "))
    add("ol padded legacydn", "pox", "POST", ad, mh, f'<?xml version="1.0" encoding="utf-8"?><Autodiscover xmlns="{NS_OL_REQ}"><Request><LegacyDN> /o=nothing/cn=x </LegacyDN><AcceptableResponseSchema>{NS_OL}</AcceptableResponseSchema></Request></Autodiscover>')
    add("ol legacydn own", "pox", "POST", ad, mh, "LEGACYDN-OWN")
    add("ol legacydn other", "pox", "POST", ad, mh, "LEGACYDN-OTHER")
    # ---- POX, MobileSync
    add("ms own", "mobilesync", "POST", ad, dict(xml, **{"User-Agent": "Apple-iPhone/1"}), req_ms(U1))
    add("ms other user", "mobilesync", "POST", ad, xml, req_ms(U2))
    add("ms unknown user", "mobilesync", "POST", ad, xml, req_ms("nobody-zz@contoso.com"))
    add("ms unknown domain", "mobilesync", "POST", ad, xml, req_ms("nobody@example.org"))
    add("ms wrong response schema", "mobilesync", "POST", ad, xml, req_ms(U1, schema=NS_OL))
    add("ms not an address", "mobilesync", "POST", ad, xml, req_ms("bad"))
    add("ms anonymous", "mobilesync", "POST", ad, xml, req_ms(U1), user=None)
    add("ms with outlook response ns", "mobilesync", "POST", ad, xml, req_ms(U1, schema=NS_OL))
    # ---- probes and statics
    add("get xml authed", "probe", "GET", ad)
    add("get xml anonymous", "probe", "GET", ad, user=None)
    add("get root authed", "probe", "GET", "/autodiscover/")
    add("get svc authed", "probe", "GET", "/autodiscover/autodiscover.svc")
    add("get svc anonymous", "probe", "GET", "/autodiscover/autodiscover.svc", user=None)
    add("get wsdl", "probe", "GET", "/autodiscover/autodiscover.svc?wsdl")
    add("get Services.wsdl", "probe", "GET", "/autodiscover/Services.wsdl")
    add("get messages.xsd", "probe", "GET", "/autodiscover/messages.xsd")
    add("get unknown file", "probe", "GET", "/autodiscover/nothing.txt")
    add("put xml", "probe", "PUT", ad, xml, "x")
    add("delete xml", "probe", "DELETE", ad)
    add("options xml", "probe", "OPTIONS", ad)
    add("head xml", "probe", "HEAD", ad)
    add("get healthcheck", "probe", "GET", "/autodiscover/healthcheck.htm", user=None)
    add("get metadata json", "probe", "GET", "/autodiscover/metadata/json/1", user=None)
    # ---- SOAP
    sv = "/autodiscover/autodiscover.svc"
    sx = {"Content-Type": "text/xml; charset=utf-8", "SOAPAction": '"http://schemas.microsoft.com/exchange/2010/Autodiscover/Autodiscover/GetUserSettings"'}
    sd = {"Content-Type": "text/xml; charset=utf-8", "SOAPAction": '"http://schemas.microsoft.com/exchange/2010/Autodiscover/Autodiscover/GetDomainSettings"'}
    add("gus basic", "soap", "POST", sv, sx, soap("GetUserSettings", gus([U1], ["UserDisplayName", "InternalEwsUrl", "ExternalEwsUrl", "CasVersion"])))
    add("gus all settings", "soap", "POST", sv, sx, soap("GetUserSettings", gus([U1], ALL_USER_SETTINGS)))
    add("gus two users", "soap", "POST", sv, sx, soap("GetUserSettings", gus([U1, U2], ["UserDisplayName", "UserDN"])))
    add("gus unknown user", "soap", "POST", sv, sx, soap("GetUserSettings", gus(["nobody-zz@contoso.com"], ["UserDisplayName"])))
    add("gus unknown domain", "soap", "POST", sv, sx, soap("GetUserSettings", gus(["nobody@example.org"], ["UserDisplayName"])))
    add("gus invalid setting", "soap", "POST", sv, sx, soap("GetUserSettings", gus([U1], ["UserDisplayName", "NoSuchSetting"])))
    add("gus no settings", "soap", "POST", sv, sx, soap("GetUserSettings", gus([U1], [])))
    add("gus no users", "soap", "POST", sv, sx, soap("GetUserSettings", gus([], ["UserDisplayName"])))
    add("gus bad address", "soap", "POST", sv, sx, soap("GetUserSettings", gus(["bad"], ["UserDisplayName"])))
    add("gus empty address", "soap", "POST", sv, sx, soap("GetUserSettings", gus([""], ["UserDisplayName"])))
    add("gus alternate mailboxes", "soap", "POST", sv, sx, soap("GetUserSettings", gus([U1], ["AlternateMailboxes", "PublicFolderInformation"])))
    add("gus no version header", "soap", "POST", sv, sx, soap("GetUserSettings", gus([U1], ["UserDisplayName"]), version=None))
    add("gus version 2007", "soap", "POST", sv, sx, soap("GetUserSettings", gus([U1], ["UserDisplayName"]), version="Exchange2007"))
    add("gus version 2010", "soap", "POST", sv, sx, soap("GetUserSettings", gus([U1], ["UserDisplayName", "CasVersion"]), version="Exchange2010"))
    add("gus version 2016", "soap", "POST", sv, sx, soap("GetUserSettings", gus([U1], ["UserDisplayName", "CasVersion"]), version="Exchange2016"))
    add("gus no soapaction", "soap", "POST", sv, {"Content-Type": "text/xml; charset=utf-8"}, soap("GetUserSettings", gus([U1], ["UserDisplayName"])))
    add("gus soap content type", "soap", "POST", sv, dict(sx, **{"Content-Type": "application/soap+xml; charset=utf-8"}), soap("GetUserSettings", gus([U1], ["UserDisplayName"])))
    add("gus anonymous", "soap", "POST", sv, sx, soap("GetUserSettings", gus([U1], ["UserDisplayName"])), user=None)
    add("gus wrong action", "soap", "POST", sv, {"Content-Type": "text/xml; charset=utf-8", "SOAPAction": '"http://example.org/x"'}, soap("GetUserSettings", gus([U1], ["UserDisplayName"])))
    add("gus not soap", "soap", "POST", sv, sx, "nonsense")
    add("gds basic", "soap", "POST", sv, sd, soap("GetDomainSettings", gds(["contoso.com"], ["ExternalEwsUrl", "InternalEwsUrl", "ExternalEwsVersion"])))
    add("gds unknown domain", "soap", "POST", sv, sd, soap("GetDomainSettings", gds(["example.org"], ["ExternalEwsUrl"])))
    add("gds invalid setting", "soap", "POST", sv, sd, soap("GetDomainSettings", gds(["contoso.com"], ["Nothing"])))
    add("gds no domain", "soap", "POST", sv, sd, soap("GetDomainSettings", gds([], ["ExternalEwsUrl"])))
    add("gds anonymous", "soap", "POST", sv, sd, soap("GetDomainSettings", gds(["contoso.com"], ["ExternalEwsUrl"])), user=None)
    add("gfi anonymous", "soap", "POST", sv, {"Content-Type": "text/xml; charset=utf-8", "SOAPAction": '"http://schemas.microsoft.com/exchange/2010/Autodiscover/Autodiscover/GetFederationInformation"'},
        soap("GetFederationInformation", '<auto:GetFederationInformationRequestMessage><auto:Request><auto:Domain>contoso.com</auto:Domain></auto:Request></auto:GetFederationInformationRequestMessage>'), user=None)
    add("gfi authed", "soap", "POST", sv, {"Content-Type": "text/xml; charset=utf-8", "SOAPAction": '"http://schemas.microsoft.com/exchange/2010/Autodiscover/Autodiscover/GetFederationInformation"'},
        soap("GetFederationInformation", '<auto:GetFederationInformationRequestMessage><auto:Request><auto:Domain>contoso.com</auto:Domain></auto:Request></auto:GetFederationInformationRequestMessage>'))
    # ---- v2 JSON
    j = "/autodiscover/autodiscover.json"
    for proto in ["ActiveSync", "Ews", "Rest", "Autodiscoverv1", "AutodiscoverV1", "Imap", "Nothing", "ews", ""]:
        q = f"?Protocol={proto}" if proto != "" else ""
        add(f"v2 {proto or 'no protocol'}", "v2", "GET", f"{j}/v1.0/{U1}{q}", user=None)
    add("v2 no version path", "v2", "GET", f"{j}?Email={U1}&Protocol=ActiveSync", user=None)
    add("v2 no version path ews", "v2", "GET", f"{j}/{U1}?Protocol=Ews", user=None)
    add("v2 authed activesync", "v2", "GET", f"{j}/v1.0/{U1}?Protocol=ActiveSync")
    add("v2 unknown user", "v2", "GET", f"{j}/v1.0/nobody-zz@contoso.com?Protocol=ActiveSync", user=None)
    add("v2 unknown domain", "v2", "GET", f"{j}/v1.0/nobody@example.org?Protocol=ActiveSync", user=None)
    add("v2 bad address", "v2", "GET", f"{j}/v1.0/bad?Protocol=ActiveSync", user=None)
    add("v2 empty address", "v2", "GET", f"{j}/v1.0/?Protocol=ActiveSync", user=None)
    add("v2 no email", "v2", "GET", f"{j}?Protocol=ActiveSync", user=None)
    add("v2 version 2", "v2", "GET", f"{j}/v2.0/{U1}?Protocol=ActiveSync", user=None)
    add("v2 post", "v2", "POST", f"{j}/v1.0/{U1}?Protocol=ActiveSync", {}, "", user=None)
    add("v2 other user", "v2", "GET", f"{j}/v1.0/{U2}?Protocol=Ews", user=None)
    add("v2 upper", "v2", "GET", f"{j}/v1.0/{U1.upper()}?Protocol=Ews", user=None)
    add("v2 redirect hint", "v2", "GET", f"{j}/v1.0/{U1}?Protocol=Autodiscoverv1&RedirectCount=1", user=None)
    for nm, qs in [("redirect 0", "&RedirectCount=0"), ("redirect 10", "&RedirectCount=10"), ("redirect junk", "&RedirectCount=x"), ("redirect negative", "&RedirectCount=-1"),
                   ("extra param", "&Foo=1"), ("lowercase param", "")]:
        add("v2 " + nm, "v2", "GET", f"{j}/v1.0/{U1}?Protocol=ActiveSync{qs}", user=None)
    add("v2 protocol lowercase name", "v2", "GET", f"{j}/v1.0/{U1}?protocol=activesync", user=None)
    add("v2 protocol twice", "v2", "GET", f"{j}/v1.0/{U1}?Protocol=ActiveSync&Protocol=Ews", user=None)
    add("v2 protocol empty", "v2", "GET", f"{j}/v1.0/{U1}?Protocol=", user=None)
    for proto in ["Mapi", "MapiHttp", "Oab", "Owa", "Eas", "Autodiscover", "Activesync", "EWS", "Rest", "REST", "Imap4", "Smtp", "Pop3", "Exchange", "Outlook"]:
        add(f"v2 protocol {proto}", "v2", "GET", f"{j}/v1.0/{U1}?Protocol={proto}", user=None)
    add("v2 alias", "v2", "GET", f"{j}/v1.0/zzad-alias@contoso.com?Protocol=ActiveSync", user=None)
    add("v2 mail user", "v2", "GET", f"{j}/v1.0/zzad-mu@example.org?Protocol=Ews&RedirectCount=3", user=None)
    add("v2 group", "v2", "GET", f"{j}/v1.0/zzad-grp@contoso.com?Protocol=ActiveSync", user=None)
    add("v2 contact", "v2", "GET", f"{j}/v1.0/zzad-contact@example.org?Protocol=ActiveSync", user=None)
    add("v2 shared", "v2", "GET", f"{j}/v1.0/zzadshared@contoso.com?Protocol=Ews", user=None)
    add("v2 path case", "v2", "GET", f"/Autodiscover/Autodiscover.JSON/v1.0/{U1}?Protocol=Ews", user=None)
    add("v2 trailing slash", "v2", "GET", f"{j}/v1.0/{U1}/?Protocol=Ews", user=None)
    add("v2 v1.0 slash only", "v2", "GET", f"{j}/v1.0/", user=None)
    add("v2 v1.0 no slash", "v2", "GET", f"{j}/v1.0?Protocol=Ews", user=None)
    add("v2 email in query and path", "v2", "GET", f"{j}/v1.0/{U1}?Protocol=Ews&Email={U2}", user=None)
    add("v2 accept json", "v2", "GET", f"{j}/v1.0/{U1}?Protocol=Ews", {"Accept": "application/json"}, user=None)
    add("v2 accept xml", "v2", "GET", f"{j}/v1.0/{U1}?Protocol=Ews", {"Accept": "text/xml"}, user=None)
    add("v2 head", "v2", "HEAD", f"{j}/v1.0/{U1}?Protocol=Ews", user=None)
    add("v2 options", "v2", "OPTIONS", f"{j}/v1.0/{U1}?Protocol=Ews", user=None)
    add("v2 put", "v2", "PUT", f"{j}/v1.0/{U1}?Protocol=Ews", user=None)
    add("v2 delete", "v2", "DELETE", f"{j}/v1.0/{U1}?Protocol=Ews", user=None)
    add("v2 outlook ua", "v2", "GET", f"{j}/v1.0/{U1}?Protocol=Ews", {"User-Agent": OUTLOOK_UA}, user=None)
    add("v2 unicode", "v2", "GET", f"{j}/v1.0/%C3%A4@contoso.com?Protocol=Ews", user=None)
    add("v2 long", "v2", "GET", f"{j}/v1.0/{'a' * 300}@contoso.com?Protocol=Ews", user=None)
    add("v2 plus tag", "v2", "GET", f"{j}/v1.0/reatest1+tag@contoso.com?Protocol=Ews", user=None)
    # ---- more SOAP shapes
    for nm, users in [("alias", ["zzad-alias@contoso.com"]), ("group", ["zzad-grp@contoso.com"]), ("contact", ["zzad-contact@example.org"]),
                      ("shared", ["zzadshared@contoso.com"]), ("mixed case", ["ReaTest1@Contoso.com"]), ("padded", [" reatest1@contoso.com "]),
                      ("dup users", [U1, U1]), ("many users", [U1, U2, "nobody-zz@contoso.com", "zzad-grp@contoso.com"])]:
        add("gus user " + nm, "soap", "POST", sv, sx, soap("GetUserSettings", gus(users, ["UserDisplayName", "UserDN", "InternalEwsUrl", "CasVersion", "AutoDiscoverSMTPAddress"])))
    for st in ALL_USER_SETTINGS:
        add("gus setting " + st, "soap", "POST", sv, sx, soap("GetUserSettings", gus([U1], [st])))
    add("gus setting dup", "soap", "POST", sv, sx, soap("GetUserSettings", gus([U1], ["UserDisplayName", "UserDisplayName"])))
    add("gus setting lowercase", "soap", "POST", sv, sx, soap("GetUserSettings", gus([U1], ["userdisplayname"])))
    add("gus setting padded", "soap", "POST", sv, sx, soap("GetUserSettings", gus([U1], [" UserDisplayName "])))
    for v in ["Exchange2007_SP1", "Exchange2010_SP1", "Exchange2010_SP2", "Exchange2013", "Exchange2013_SP1", "Exchange2016", "Exchange2019", "Foo", ""]:
        add("gus version " + (v or "empty"), "soap", "POST", sv, sx, soap("GetUserSettings", gus([U1], ["UserDisplayName", "CasVersion"]), version=v if v else None) if v else
            soap("GetUserSettings", gus([U1], ["UserDisplayName"]), version=" "))
    add("gus soap12", "soap", "POST", sv, {"Content-Type": "application/soap+xml; charset=utf-8; action=\"http://schemas.microsoft.com/exchange/2010/Autodiscover/Autodiscover/GetUserSettings\""},
        soap("GetUserSettings", gus([U1], ["UserDisplayName"])).replace("http://schemas.xmlsoap.org/soap/envelope/", "http://www.w3.org/2003/05/soap-envelope"))
    add("gus message id", "soap", "POST", sv, sx, soap("GetUserSettings", gus([U1], ["UserDisplayName"])).replace("<a:ReplyTo>", "<a:MessageID>urn:uuid:11111111-2222-3333-4444-555555555555</a:MessageID><a:ReplyTo>"))
    add("gus no replyto", "soap", "POST", sv, sx, re.sub(r"<a:ReplyTo>.*?</a:ReplyTo>", "", soap("GetUserSettings", gus([U1], ["UserDisplayName"]))))
    add("gus no to", "soap", "POST", sv, sx, re.sub(r"<a:To .*?</a:To>", "", soap("GetUserSettings", gus([U1], ["UserDisplayName"]))))
    add("gus no action header", "soap", "POST", sv, sx, re.sub(r"<a:Action .*?</a:Action>", "", soap("GetUserSettings", gus([U1], ["UserDisplayName"]))))
    add("gus action mismatch", "soap", "POST", sv, sx, soap("GetDomainSettings", gus([U1], ["UserDisplayName"])))
    add("gus empty body", "soap", "POST", sv, sx, "")
    add("gus empty soap body", "soap", "POST", sv, sx, soap("GetUserSettings", ""))
    add("gus with culture header", "soap", "POST", sv, sx, soap("GetUserSettings", gus([U1], ["UserDisplayName"])).replace("</soap:Header>", "<ex:RequestedServerVersion xmlns:ex=\"x\"/></soap:Header>"))
    add("gus with option", "soap", "POST", sv, sx, soap("GetUserSettings", gus([U1], ["UserDisplayName"]).replace("</auto:Request>", "<auto:Options><auto:Culture>en-US</auto:Culture></auto:Options></auto:Request>")))
    add("gus domain in settings", "soap", "POST", sv, sx, soap("GetUserSettings", gus([U1], ["UserDisplayName"]).replace("</auto:Request>", "<auto:RequestedSettings/></auto:Request>")))
    add("gds user setting", "soap", "POST", sv, sd, soap("GetDomainSettings", gds(["contoso.com"], ["UserDisplayName"])))
    add("gds mixed case domain", "soap", "POST", sv, sd, soap("GetDomainSettings", gds(["CONTOSO.com"], ["InternalEwsUrl"])))
    add("gds two domains", "soap", "POST", sv, sd, soap("GetDomainSettings", gds(["contoso.com", "example.org"], ["InternalEwsUrl"])))
    add("gds no settings", "soap", "POST", sv, sd, soap("GetDomainSettings", gds(["contoso.com"], [])))
    add("gds each setting", "soap", "POST", sv, sd, soap("GetDomainSettings", gds(["contoso.com"], ["ExternalEwsUrl", "InternalEwsUrl", "ExternalEwsVersion", "ExternalMailboxServer", "CasVersion", "MobileMailboxPolicy"])))
    add("gds subdomain", "soap", "POST", sv, sd, soap("GetDomainSettings", gds(["sub.contoso.com"], ["InternalEwsUrl"])))
    sg = {"Content-Type": "text/xml; charset=utf-8", "SOAPAction": '"http://schemas.microsoft.com/exchange/2010/Autodiscover/Autodiscover/GetFederationInformation"'}
    sr = {"Content-Type": "text/xml; charset=utf-8", "SOAPAction": '"http://schemas.microsoft.com/exchange/2010/Autodiscover/Autodiscover/GetOrganizationRelationshipSettings"'}
    for nm, d in [("contoso", "contoso.com"), ("unknown", "example.org"), ("empty", "")]:
        add("gfi domain " + nm, "soap", "POST", sv, sg, soap("GetFederationInformation", f'<auto:GetFederationInformationRequestMessage><auto:Request><auto:Domain>{d}</auto:Domain></auto:Request></auto:GetFederationInformationRequestMessage>'))
    add("gfi no domain", "soap", "POST", sv, sg, soap("GetFederationInformation", '<auto:GetFederationInformationRequestMessage><auto:Request/></auto:GetFederationInformationRequestMessage>'))
    add("gors authed", "soap", "POST", sv, sr, soap("GetOrganizationRelationshipSettings", '<auto:GetOrganizationRelationshipSettingsRequestMessage><auto:Request><auto:Domains><auto:Domain>contoso.com</auto:Domain></auto:Domains></auto:Request></auto:GetOrganizationRelationshipSettingsRequestMessage>'))
    add("gors anonymous", "soap", "POST", sv, sr, soap("GetOrganizationRelationshipSettings", '<auto:GetOrganizationRelationshipSettingsRequestMessage><auto:Request><auto:Domains><auto:Domain>contoso.com</auto:Domain></auto:Domains></auto:Request></auto:GetOrganizationRelationshipSettingsRequestMessage>'), user=None)
    # ---- methods and statics
    for m in ["OPTIONS", "HEAD", "PUT", "DELETE", "TRACE", "PATCH"]:
        for nm, pth in [("xml", ad), ("svc", sv), ("json", j), ("wsdl", "/autodiscover/Services.wsdl"), ("dir", "/autodiscover/"), ("v2path", f"{j}/v1.0/{U1}?Protocol=Ews")]:
            for who, u in [("authed", 1), ("anon", None)]:
                add(f"method {m} {nm} {who}", "probe", m, pth, {}, None, user=u)
    for pth in ["/autodiscover/Services.wsdl", "/autodiscover/messages.xsd", "/autodiscover/autodiscover.svc?wsdl", "/autodiscover/autodiscover.svc?singleWsdl", "/autodiscover/autodiscover.svc/mex",
                "/autodiscover/autodiscover.svc/wsdl", "/autodiscover/autodiscover.svc?xsd=xsd0", "/autodiscover/web.config", "/autodiscover/bin/x.dll", "/autodiscover/autodiscover.xml/x",
                "/autodiscover/autodiscover.svc/x", "/autodiscover/Autodiscover.xml?x=1", "/autodiscover/autodiscover.json/"]:
        add("get " + pth, "probe", "GET", pth, user=1)
        add("get anon " + pth, "probe", "GET", pth, user=None)
    return S


GUID = re.compile(r"[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}")


def normalise(text):
    text = GUID.sub("<guid>", text)
    text = re.sub(r"/cn=[0-9a-f]{32}-[^<\"]*", "/cn=<mailbox>", text)
    text = re.sub(r"\d{2}:\d{2}:\d{2}\.\d+Z?", "<time>", text)
    text = re.sub(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}[.\d]*Z?", "<time>", text)
    text = re.sub(r"(RequestId|request-id|ActivityId)[^<\n]*", r"\1 <id>", text)
    text = re.sub(r"<(?:a:)?MessageID>[^<]*<", "<MessageID><", text)
    text = re.sub(r"<(?:\w+:)?(?:Id|MessageId|RelatesTo)>[^<]*</", "<Id></", text)
    text = text.replace("\r\n", "\n").strip()
    if text.startswith("<s:Envelope"):
        text = re.sub(r"><", ">\n<", text)  # one element per line makes the diff readable
    return text


def view(r):
    h = {k.lower(): v for k, v in r.headers.items() if k.lower() not in NOISE}
    for k in ("www-authenticate",):
        if k in h:
            # The lab also offers Negotiate and NTLM (Windows authentication); exmail has Basic only.
            h[k] = re.sub(r'realm="[^"]*"', 'realm="<realm>"', h[k]).replace(", Negotiate, NTLM", "").replace("Negotiate, NTLM, ", "")
    body = r.content.decode("utf-8", "replace") if r.content else ""
    if body[:1] == "﻿":
        body = "<BOM>" + body[1:]
    head = f"{r.status_code}\n" + "\n".join(f"{k}: {normalise(v)}" for k, v in sorted(h.items()))
    return head + "\n--\n" + normalise(body)


def creds(path):
    out = {}
    with open(path, encoding="utf-8") as f:
        for line in f:
            u, _, p = line.rstrip("\r\n").partition("\t")
            out[u.lower()] = p
    return out


def spawn(binary, port, tmp):
    cfg = os.path.join(tmp, "exmail.toml")
    os.makedirs(os.path.join(tmp, "owa"), exist_ok=True)
    with open(cfg, "w") as f:
        f.write(f'hostname = "texch.contoso.com"\ndomains = ["contoso.com"]\ndata_dir = "{tmp}/data"\n[listen]\nhttps = "127.0.0.1:{port}"\n[owa]\nclient_dir = "{tmp}/owa"\n')
    for u in USERS:
        subprocess.run([binary, "-c", cfg, "user", "add", u, "--name", "REA Test " + u.split("@")[0]], input=b"Secret-1\n", check=True, stdout=subprocess.DEVNULL)
    # Recipients of the kinds Autodiscover tells apart (the lab has the same ones, see LAB_SETUP).
    for cmdlet in EX_SETUP:
        r = subprocess.run([binary, "-c", cfg, *cmdlet], capture_output=True, text=True)
        if r.returncode != 0:
            print("setup failed:", cmdlet[0], (r.stderr or r.stdout).strip()[:200], file=sys.stderr)
    p = subprocess.Popen([binary, "-c", cfg, "serve"], stdout=open(os.path.join(tmp, "log"), "w"), stderr=subprocess.STDOUT)
    for _ in range(100):
        try:
            requests.get(f"https://127.0.0.1:{port}/healthcheck", verify=False, timeout=1)
            return p
        except requests.RequestException:
            time.sleep(0.1)
    p.kill()
    sys.exit("exmail did not start; see " + tmp)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--lab", default="https://192.0.2.104")
    ap.add_argument("--lab-cred-file", default=next((p for p in (os.path.join(ROOT, "analysis/raw/lab-credentials.txt"), "/srv/exchange/analysis/raw/lab-credentials.txt") if os.path.exists(p)), None))
    ap.add_argument("--exmail")
    ap.add_argument("--exmail-password", default=os.environ.get("EXMAIL_AD_PASSWORD", "Secret-1"))
    ap.add_argument("--spawn", help="path of the exmail binary to start privately")
    ap.add_argument("--port", type=int, default=int(os.environ.get("ADCMP_PORT", "18443")), help="port of the private exmail of --spawn")
    ap.add_argument("--only", help="comma separated groups: pox,mobilesync,probe,soap,v2")
    ap.add_argument("--show", action="store_true", help="print both answers of every scenario")
    ap.add_argument("--dump", choices=["lab", "exmail", "both"], help="print the normalised answers of the selected scenarios")
    ap.add_argument("--name", help="only scenarios whose name contains this text")
    a = ap.parse_args()
    lab_pw = creds(a.lab_cred_file)
    proc = tmp = None
    ex = a.exmail
    if a.spawn:
        tmp = tempfile.mkdtemp(prefix="exmail-adcmp-")
        port = a.port
        proc = spawn(os.path.abspath(a.spawn), port, tmp)
        ex = f"https://127.0.0.1:{port}"
    if not ex:
        sys.exit("give --exmail or --spawn")
    only = set(a.only.split(",")) if a.only else None
    fails = known = same = 0
    try:
        for name, group, method, path, headers, body, user in scenarios():
            if (only and group not in only) or (a.name and a.name not in name):
                continue
            outs = []
            for base, pw in ((a.lab, lab_pw), (ex, {u: a.exmail_password for u in USERS})):
                auth = (USERS[user - 1], pw[USERS[user - 1]]) if user else None
                rbody = body
                if isinstance(body, str) and body.startswith("LEGACYDN-"):
                    # The DN differs per server: ask for the user's own first, then use it as the request.
                    who = USERS[0] if body == "LEGACYDN-OWN" else USERS[1]
                    r0 = requests.post(base + "/autodiscover/autodiscover.xml", data=req_ol(who).encode(), headers=dict(headers, **{"X-MapiHttpCapability": "1"}),
                                       auth=(USERS[0], pw[USERS[0]]), verify=False, timeout=60)
                    m = re.search(r"<LegacyDN>([^<]*)</LegacyDN>", r0.text)
                    dn = m.group(1) if m else "/o=missing"
                    rbody = (f'<?xml version="1.0" encoding="utf-8"?><Autodiscover xmlns="{NS_OL_REQ}"><Request><LegacyDN>{dn}</LegacyDN>'
                             f'<AcceptableResponseSchema>{NS_OL}</AcceptableResponseSchema></Request></Autodiscover>')
                for attempt in range(3):  # the lab drops a connection now and then
                    try:
                        r = requests.request(method, base + path, headers=headers, data=rbody.encode() if isinstance(rbody, str) else rbody,
                                             auth=auth, verify=False, timeout=60, allow_redirects=False)
                        outs.append(view(r))
                        break
                    except requests.RequestException as e:
                        if attempt == 2:
                            outs.append(f"ERROR {type(e).__name__}")
            lab, mine = outs
            if group in ("pox", "mobilesync"):
                lab, mine = mask_unserved(lab, False), mask_unserved(mine, True)
            if group == "soap":
                lab, mine = mask_settings(lab), mask_settings(mine)
            if a.dump:
                for label, text in (("lab", lab), ("exmail", mine)):
                    if a.dump in (label, "both"):
                        print(f"=== {name} [{label}]\n{text}\n")
                continue
            if lab == mine:
                same += 1
                if a.show:
                    print(f"SAME  [{group}] {name}\n{lab}\n")
                else:
                    print(f"SAME  [{group}] {name}")
                continue
            kn = KNOWN.get(name) or next((v for k, v in KNOWN.items() if k.endswith("*") and name.startswith(k[:-1])), None)
            if kn and not (name.startswith("ms recipient") and any(k in name for k in ("contact", "group", "mail user"))):
                known += 1
                print(f"KNOWN [{group}] {name}: {kn}")
                continue
            fails += 1
            print(f"DIFF  [{group}] {name}")
            import difflib
            for line in difflib.unified_diff(lab.split("\n"), mine.split("\n"), "lab", "exmail", lineterm="", n=1):
                print("      " + line)
    finally:
        if proc:
            proc.terminate()
            proc.wait()
            shutil.rmtree(tmp, ignore_errors=True)
    print(f"\n{same} same, {known} known, {fails} different")
    sys.exit(1 if fails else 0)


if __name__ == "__main__":
    main()
