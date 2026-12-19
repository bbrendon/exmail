# Exports the address book display templates of an Exchange organization (CN=Display-Templates and CN=Address-Templates
# of the configuration partition) as tab separated lines, for scripts/import-templates.py (which builds templates.json,
# the file exmail reads from `[address_book] template_dir`). The templates are Microsoft data: nothing is shipped.
#
# Run it inside a credentialed Exchange session, e.g.  scripts/lab-exch.sh < scripts/Export-AddressTemplates.ps1 > out.tsv
# ($cred is defined by scripts/lab-exch.sh.)
$nc = $cred.GetNetworkCredential()
$rd = New-Object DirectoryServices.DirectoryEntry("LDAP://RootDSE", $cred.UserName, $nc.Password)
$cfg = $rd.configurationNamingContext[0]
$d = New-Object DirectoryServices.DirectoryEntry("LDAP://CN=Addressing,CN=Microsoft Exchange,CN=Services,$cfg", $cred.UserName, $nc.Password)
$d2 = New-Object DirectoryServices.DirectoryEntry("LDAP://$cfg", $cred.UserName, $nc.Password)
$srch = New-Object DirectoryServices.DirectorySearcher($d2)
$srch.Filter = "(objectClass=displayTemplate)"
$srch.SearchScope = "Subtree"
$srch.PageSize = 500
$b64 = { param($v) if ($v -ne $null -and $v.Count -gt 0) { [Convert]::ToBase64String([byte[]]$v[0]) } else { "" } }
$str = { param($v) if ($v -ne $null -and $v.Count -gt 0) { [string]$v[0] } else { "" } }
foreach ($r in $srch.FindAll()) {
    $p = $r.Properties
    if ($r.Path -notmatch "CN=(Display|Address)-Templates,CN=Addressing") { continue }
    $kind = if ($r.Path -match "CN=Display-Templates") { "display" } else { "address" }
    $dn = & $str $p["legacyexchangedn"]
    $locale = if ($r.Path -match "CN=([0-9A-Fa-f]+),CN=(Display|Address)-Templates") { $Matches[1] } else { "" }
    $line = @($kind, $locale, (& $str $p["name"]), $dn, (& $b64 $p["addressentrydisplaytable"]), (& $b64 $p["addressentrydisplaytablemsdos"]), (& $str $p["addresstype"]), (& $str $p["helpfilename"]), (& $b64 $p["helpdata32"])) -join "`t"
    Write-Output $line
}
