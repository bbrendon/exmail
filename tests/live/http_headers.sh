#!/usr/bin/env bash
# Captures the HTTP response headers of one server for a fixed matrix of requests (virtual directory x method x
# authenticated or not), raw: header names in their case and order, over HTTP/1.1. Volatile values (dates,
# request ids, cookies, budgets) are masked so two servers diff cleanly:
#
#   tests/live/http_headers.sh https://texch.contoso.com analysis/raw/probe-lab.netrc > analysis/live/http-headers/lab.txt
#   tests/live/http_headers.sh https://exmail.example.com analysis/raw/probe-exmail.netrc > scratch/exmail-headers.txt
#   diff analysis/live/http-headers/lab.txt scratch/exmail-headers.txt
#
# The netrc file (git-ignored, under analysis/raw/) holds the test account; AUTH picks the scheme (default
# --anyauth; the lab needs AUTH=--ntlm for EWS, Autodiscover and MAPI).
set -uo pipefail
BASE=${1:?base url}; NETRC=${2:?netrc file}
FS0=$(mktemp); trap 'rm -f "$FS0"' EXIT
printf '\x03\x01\x6a\x00\x00\x07\x56\x52\x03\x30\x00\x01\x01' > "$FS0"   # WBXML <FolderSync><SyncKey>0</SyncKey>
AD='<?xml version="1.0" encoding="utf-8"?><Autodiscover xmlns="http://schemas.microsoft.com/exchange/autodiscover/outlook/requestschema/2006"><Request><EMailAddress>nobody@invalid</EMailAddress><AcceptableResponseSchema>http://schemas.microsoft.com/exchange/autodiscover/outlook/responseschema/2006a</AcceptableResponseSchema></Request></Autodiscover>'
EWS='<?xml version="1.0" encoding="utf-8"?><soap:Envelope xmlns:soap="http://schemas.xmlsoap.org/soap/envelope/" xmlns:t="http://schemas.microsoft.com/exchange/services/2006/types" xmlns:m="http://schemas.microsoft.com/exchange/services/2006/messages"><soap:Header><t:RequestServerVersion Version="Exchange2016"/></soap:Header><soap:Body><m:GetFolder><m:FolderShape><t:BaseShape>IdOnly</t:BaseShape></m:FolderShape><m:FolderIds><t:DistinguishedFolderId Id="inbox"/></m:FolderIds></m:GetFolder></soap:Body></soap:Envelope>'

probe() { # name auth(yes|no) curl-args...
  local name=$1 auth=$2; shift 2
  local a=(); [ "$auth" = yes ] && a=(${AUTH:---anyauth} --netrc-file "$NETRC")
  echo "=== $name (auth=$auth)"
  local out rc
  out=$(curl -sk --http1.1 -m 60 -o /dev/null -D - "${a[@]}" "$@"); rc=$?
  [ $rc -eq 0 ] || echo "(curl exit $rc: no complete response within 60 s)"
  printf '%s\n' "$out" | tr -d '\r' | awk '
    /^HTTP\// { if (seen) print "--- (after auth challenge)"; seen=1 }
    { print }' | sed -E \
      -e 's/^(Date|date): .*/\1: */' \
      -e 's/^(request-id|X-RequestId|X-ClientId|X-MS-BackOffDuration|X-MS-Diagnostics|X-OWA-CorrelationId|X-OWA-Version|Set-Cookie|WWW-Authenticate|Persistent-Auth|Content-Length|ETag|Last-Modified|Location): .*/\1: */I'
}
U="$BASE/Microsoft-Server-ActiveSync"
Q="?Cmd=FolderSync&User=x&DeviceId=HDRPROBE7&DeviceType=iPhone"
probe "AS OPTIONS"          yes -X OPTIONS "$U"
probe "AS OPTIONS"          no  -X OPTIONS "$U"
probe "AS POST FolderSync"  yes -X POST "$U$Q" -H 'MS-ASProtocolVersion: 14.1' -H 'X-MS-PolicyKey: 0' -H 'Content-Type: application/vnd.ms-sync.wbxml' --data-binary @"$FS0"
probe "AS POST FolderSync"  no  -X POST "$U$Q" -H 'MS-ASProtocolVersion: 14.1' -H 'Content-Type: application/vnd.ms-sync.wbxml' --data-binary @"$FS0"
probe "AS GET"              yes "$U"
probe "EWS POST GetFolder"  yes -X POST "$BASE/EWS/Exchange.asmx" -H 'Content-Type: text/xml; charset=utf-8' --data-binary "$EWS"
probe "EWS POST"            no  -X POST "$BASE/EWS/Exchange.asmx" -H 'Content-Type: text/xml; charset=utf-8' --data-binary "$EWS"
probe "EWS GET"             yes "$BASE/EWS/Exchange.asmx"
probe "Autodiscover POST"   yes -X POST "$BASE/autodiscover/autodiscover.xml" -H 'Content-Type: text/xml' --data-binary "$AD"
probe "Autodiscover POST"   no  -X POST "$BASE/autodiscover/autodiscover.xml" -H 'Content-Type: text/xml' --data-binary "$AD"
probe "OWA GET /owa/"       no  "$BASE/owa/"
probe "OWA GET logon.aspx"  no  "$BASE/owa/auth/logon.aspx?url=$BASE/owa/&reason=0"
probe "MAPI POST emsmdb"    no  -X POST "$BASE/mapi/emsmdb/" -H 'Content-Type: application/mapi-http' -H 'X-RequestType: Connect' --data-binary ''
probe "MAPI GET emsmdb"     yes "$BASE/mapi/emsmdb/"
probe "404 /nonexistent/"   no  "$BASE/nonexistent/"
probe "404 /owa/x.y"        no  "$BASE/owa/nonexistent.zzz"
