//! Code behind of the connector pages: `ServerPickerService` (`GetReceiveConnectorServerListPostAction`,
//! `GetSendConnectorSouceServerListPostAction`), and the data contracts the connector DDI files convert to on output
//! (`IPAddressEntry`, `IPBindingEntry`, `AddressSpaceEntry`, `CommonDomainEntry`: `{TargetType ..., ConvertMode=PerItemInEnumerable}`).
//!

use super::super::value::V;
use ex_directory::shell::Value;
use super::{Engine, Fault};

pub(super) const SERVER_PICKER_METHODS: &[&str] = &["GetReceiveConnectorServerListPostAction", "GetSendConnectorSouceServerListPostAction"];

/// `ServerRole` flag names of an `ExchangeServer` (`Mailbox` 2, `ClientAccess` 4, `HubTransport` 32 of the Exchange 2010 flags).
fn has_role(role: &V, name: &str) -> bool {
    role.to_text().split(',').any(|p| p.trim().eq_ignore_ascii_case(name))
}

/// The major number of `ServerVersion.ToString()` (`Version 15.2 (Build 2562.57)`).
fn major(v: &V) -> i64 {
    let t = v.to_text();
    t.trim().trim_start_matches("Version").trim().split(['.', ' ']).next().and_then(|n| n.parse().ok()).unwrap_or(0)
}

fn flag(v: V) -> bool {
    matches!(v, V::Bool(true))
}

impl Engine<'_> {
    /// Members: the base row's `Identity`, `DisplayName`, then the derived ones in the data
    /// contract's alphabetical order; `OperationalState` is always `Strings.No`.
    pub(super) async fn resolve_servers(&self, v: V) -> Result<V, Fault> {
        let (ids, single) = match v {
            V::Null => return Ok(V::Null),
            V::List(l) => (l, false),
            V::Str(s) if s.is_empty() => return Ok(V::Null),
            other => (vec![other], true),
        };
        if ids.len() > 1000 {
            return Err(Fault::Exception { ty: "System.InvalidOperationException", message: "Too many objects to resolve.".into(), cause: None });
        }
        let no = self.host.string("No").unwrap_or_else(|| "No".to_owned());
        let mut rows: Vec<(String, V)> = Vec::new();
        for id in ids {
            let raw = match &id {
                V::Id { raw, .. } => raw.clone(),
                other => other.to_text(),
            };
            if raw.is_empty() {
                continue;
            }
            let Ok(out) = self.host.run("Get-ExchangeServer", vec![("Identity".to_owned(), Value::Str(raw))]).await else { continue };
            let Some(o) = out.objects.first() else { continue };
            let get = |n: &str| o.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, t)| t.to_text()).unwrap_or_default();
            let name = get("Name");
            let guid = get("Guid");
            rows.push((
                name.clone(),
                V::Obj(vec![
                    ("__type".into(), V::Str("ServerResolverRow:ECP".into())),
                    ("Identity".into(), V::Id { raw: if guid.is_empty() { name.clone() } else { guid }, display: name.clone() }),
                    ("DisplayName".into(), V::Str(name.clone())),
                    ("AdminDisplayVersion".into(), V::Str(get("AdminDisplayVersion"))),
                    ("Name".into(), V::Str(name)),
                    ("OperationalState".into(), V::Str(no.clone())),
                    ("ServerRole".into(), V::Str(get("ServerRole"))),
                    ("Site".into(), V::Str(get("Site"))),
                ]),
            ));
        }
        rows.sort_by(|a, b| crate::ddi::expr::culture_cmp(&a.0, &b.0));
        let rows: Vec<V> = rows.into_iter().map(|(_, r)| r).collect();
        if single {
            return Ok(rows.into_iter().next().unwrap_or(V::Null));
        }
        Ok(V::List(rows))
    }

    /// A version 15 server that is neither a Client Access nor a
    /// Mailbox server is left out; the others get `ServerData` `<fqdn>,<Mixed|ClientAccess|Mailbox>`; an older server needs the Hub
    /// Transport role (`HubTransport`).
    /// The servers with the client access or mailbox role from
    /// version 14, without the mailbox servers older than 15.1.
    pub(super) fn cas_and_mbx_servers(&mut self) {
        self.rows.retain(|r| {
            let role = r.get("ServerRole");
            let (ca, mbx) = (has_role(&role, "ClientAccess"), has_role(&role, "Mailbox"));
            let version = r.get("AdminDisplayVersion").to_text();
            let mut numbers = version.trim().trim_start_matches("Version").trim().split(['.', ' ']).map(|n| n.parse::<u32>().unwrap_or(0));
            let (major, minor) = (numbers.next().unwrap_or(0), numbers.next().unwrap_or(0));
            (ca || mbx) && major >= 14 && !(mbx && (major, minor) < (15, 1))
        });
    }

    pub(super) fn server_picker_hook(&mut self, name: &str) -> Option<Result<(), Fault>> {
        match name.to_ascii_lowercase().as_str() {
            "getreceiveconnectorserverlistpostaction" => {
                self.rows.retain_mut(|r| {
                    let role = r.get("ServerRole");
                    let fqdn = r.get("Fqdn").to_text();
                    let ca = has_role(&role, "ClientAccess") || flag(r.get("IsClientAccessServer"));
                    let mbx = has_role(&role, "Mailbox") || flag(r.get("IsMailboxServer"));
                    if major(&r.get("AdminDisplayVersion")) == 15 {
                        let kind = match (ca, mbx) {
                            (false, false) => return false,
                            (true, true) => "Mixed",
                            (true, false) => "ClientAccess",
                            (false, true) => "Mailbox",
                        };
                        r.set("ServerData", V::Str(format!("{fqdn},{kind}")));
                        true
                    } else if has_role(&role, "HubTransport") {
                        r.set("ServerData", V::Str(format!("{fqdn},HubTransport")));
                        true
                    } else {
                        false
                    }
                });
                Some(Ok(()))
            }
            // an Edge or Hub Transport server only
            "getsendconnectorsoucesserverlistpostaction" | "getsendconnectorsoucerserverlistpostaction" | "getsendconnectorsouceserverlistpostaction" => {
                self.rows.retain(|r| flag(r.get("IsEdgeServer")) || flag(r.get("IsHubTransportServer")));
                Some(Ok(()))
            }
            _ => None,
        }
    }
}

/// `new IPAddressEntry(range)`: `{Address}`.
fn ip_address_entry(range: &str) -> V {
    V::Obj(vec![("__type".into(), V::Str("IPAddressEntry:ECP".into())), ("Address".into(), V::Str(range.to_owned()))])
}

/// `new IPBindingEntry(binding)`: the cmdlet shows a binding as `0.0.0.0:25` or `[::]:25`. `(All available IPv4)`/`IPv6` are the
/// `Strings.ConnectorAllAvailableIPv4`/`IPv6` texts.
fn ip_binding_entry(binding: &str, v4: &str, v6: &str) -> Option<V> {
    let (addr, port) = binding.rsplit_once(':')?;
    let port: i64 = port.trim().parse().ok()?;
    let addr = addr.trim().trim_start_matches('[').trim_end_matches(']').to_owned();
    // `IPAddress.ToString()`: an IPv6 address in the compressed form
    let addr = match addr.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V6(a)) => a.to_string(),
        Ok(std::net::IpAddr::V4(a)) => a.to_string(),
        Err(_) => return None,
    };
    let display = if addr == "0.0.0.0" {
        v4.to_owned()
    } else if addr == "::" {
        v6.to_owned()
    } else {
        addr.clone()
    };
    Some(V::Obj(vec![
        ("__type".into(), V::Str("IPBindingEntry:ECP".into())),
        ("Address".into(), V::Str(addr.clone())),
        ("DisplayAddress".into(), V::Str(display)),
        ("IPBindingKey".into(), V::Str(format!("{addr}:{port}"))),
        ("Port".into(), V::Int(port)),
    ]))
}

/// `new AddressSpaceEntry(space)`: `SMTP:contoso.com;5`.
fn address_space_entry(space: &str) -> Option<V> {
    let (t, rest) = space.split_once(':')?;
    let (address, cost) = rest.rsplit_once(';')?;
    let cost: i64 = cost.trim().parse().ok()?;
    Some(V::Obj(vec![
        ("__type".into(), V::Str("AddressSpaceEntry:ECP".into())),
        ("Address".into(), V::Str(address.to_owned())),
        ("AddressSpaceKey".into(), V::Str(format!("{t}:{address};{cost}"))),
        ("Cost".into(), V::Int(cost)),
        ("Type".into(), V::Str(t.to_owned())),
    ]))
}

/// `new CommonDomainEntry(smartHost)`: an IP address without the brackets the cmdlet shows, a host name as it is.
fn common_domain_entry(host: &str) -> V {
    let a = host.trim().trim_start_matches('[').trim_end_matches(']');
    V::Obj(vec![("__type".into(), V::Str("CommonDomainEntry:ECP".into())), ("Address".into(), V::Str(a.to_owned()))])
}

/// The cmdlet parameter text of an entry the page sends (`IPAddressEntry`, `IPBindingEntry`, `AddressSpaceEntry`, `CommonDomainEntry`):
/// the entry's value in the form the cmdlets parse. `None` for any other object.
// The entries' own `ToString`/conversion back to `IPRange`, `IPBinding`, `AddressSpace`, `SmtpDomainWithSubdomains`.
pub fn entry_text(o: &[(String, V)]) -> Option<String> {
    let get = |n: &str| o.iter().find(|(k, _)| k == n).map(|(_, v)| v.to_text());
    // a `PSCredential` (`ToPSCredential`): the shell form of `-AuthenticationCredential`
    if let (Some(u), Some(p)) = (get("UserName"), get("Password")) {
        return Some(format!("{u}:{p}"));
    }
    if let (Some(a), Some(p)) = (get("Address"), get("Port")) {
        // `IPBindingEntry`: an IPv6 address is bracketed
        return Some(if a.contains(':') { format!("[{a}]:{p}") } else { format!("{a}:{p}") });
    }
    if let (Some(a), Some(t), Some(c)) = (get("Address"), get("Type"), get("Cost")) {
        return Some(format!("{t}:{a};{c}"));
    }
    get("Address")
}

/// The `TargetType` converters of the connector files; `None` for a converter this module does not own.
pub(super) fn convert_entries(conv: &str, v: V, string: &dyn Fn(&str) -> Option<String>) -> Option<V> {
    let items = |v: V| -> Vec<V> {
        match v {
            V::Null => Vec::new(),
            V::List(l) => l,
            other => vec![other],
        }
    };
    let each = |v: V, f: &dyn Fn(&str) -> Option<V>| -> V {
        // `PerItemInEnumerable`: a null value stays null; an item the data contract cannot be built from is dropped
        if matches!(v, V::Null) {
            return V::Null;
        }
        V::List(items(v).iter().filter_map(|i| f(&i.to_text())).collect())
    };
    Some(match conv.trim() {
        "TargetType ecp:IPAddressEntry,ConvertMode=PerItemInEnumerable" => each(v, &|t| Some(ip_address_entry(t))),
        "TargetType ecp:IPBindingEntry,ConvertMode=PerItemInEnumerable" => {
            let v4 = string("ConnectorAllAvailableIPv4").unwrap_or_else(|| "(All available IPv4)".into());
            let v6 = string("ConnectorAllAvailableIPv6").unwrap_or_else(|| "(All available IPv6)".into());
            each(v, &|t| ip_binding_entry(t, &v4, &v6))
        }
        "TargetType ecp:AddressSpaceEntry,ConvertMode=PerItemInEnumerable" => each(v, &address_space_entry),
        "TargetType ecp:CommonDomainEntry,ConvertMode=PerItemInEnumerable" => each(v, &|t| Some(common_domain_entry(t))),
        _ => return None,
    })
}


/// The property values of `new ReceiveConnector()` / `new SmtpSendConnectorConfig()` that `NewDefaultObject` shows (lab `GetObjectForNew`
/// of `ReceiveConnectors` and `SendConnectors`, 2026-12-22). Values are as the typed cmdlet objects carry them (`MaxMessageSize` as the
/// size text, flags as their names, lists of the entries' texts).
pub fn default_object(type_name: &str) -> Option<Vec<(String, V)>> {
    let s = |t: &str| V::Str(t.to_owned());
    let l = |t: &[&str]| V::List(t.iter().map(|x| V::Str((*x).to_owned())).collect());
    let o: Vec<(&str, V)> = match type_name {
        "ReceiveConnector" => vec![
            ("Enabled", V::Bool(true)),
            ("TransportRole", s("HubTransport")),
            ("Comment", s("")),
            ("ProtocolLoggingLevel", s("None")),
            ("MaxLocalHopCount", V::Int(12)),
            ("MaxHopCount", V::Int(60)),
            ("MaxMessageSize", s("36 MB (37,748,736 bytes)")),
            ("PermissionGroups", s("None")),
            ("AuthMechanism", s("Tls, BasicAuth, BasicAuthRequireTLS, ExchangeServer")),
            ("DomainSecureEnabled", V::Bool(false)),
            ("Fqdn", s("")),
            ("WhenChanged", s("")),
            ("RemoteIPRanges", l(&["0.0.0.0-255.255.255.255"])),
            ("Bindings", l(&["0.0.0.0:25"])),
        ],
        "SmtpSendConnectorConfig" => vec![
            ("Enabled", V::Bool(true)),
            ("FrontendProxyEnabled", V::Bool(false)),
            ("Comment", s("")),
            ("ProtocolLoggingLevel", s("None")),
            ("MaxMessageSize", s("unlimited")),
            ("DNSRoutingEnabled", V::Bool(true)),
            ("SmartHostAuthMechanism", s("None")),
            ("UseExternalDNSServersEnabled", V::Bool(false)),
            ("IsScopedConnector", V::Bool(false)),
            ("Fqdn", s("")),
            ("WhenChanged", s("")),
            ("CloudServicesMailEnabled", V::Bool(false)),
        ],
        // The server columns of the pickers: `ExchangeServer` with no server (`ServerRole.None`, empty `Fqdn`).
        "ExchangeServer" => vec![("ServerRole", s("None"))],
        _ => return None,
    };
    Some(o.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}

/// The connector settings the page offers that exmail's SMTP does not carry out. A setting that only changes what is stored would
/// make the page lie, so a request for one fails as a missing role does (`CmdletAccessDeniedException`); a request for the value
/// exmail does behave as (false, empty, the default count) is dropped, as it changes nothing.
/// Per cmdlet: `(parameter, no-op value test)`.
pub fn refuse_unsupported(cmd: &str, params: &mut Vec<(String, Value)>) -> Result<(), ()> {
    let c = cmd.to_ascii_lowercase();
    let falsy = |v: &Value| match v {
        Value::Null => true,
        Value::Bool(b) => !b,
        Value::Str(s) => s.is_empty() || s.eq_ignore_ascii_case("false") || s.eq_ignore_ascii_case("$false"),
        Value::List(l) => l.is_empty(),
        Value::Int(_) | Value::Table { .. } => false,
    };
    let names: &[&str] = match c.as_str() {
        "new-sendconnector" | "set-sendconnector" => &["FrontendProxyEnabled", "UseExternalDNSServersEnabled", "IsScopedConnector", "SourceTransportServers", "CloudServicesMailEnabled", "DomainSecureEnabled"],
        "new-receiveconnector" | "set-receiveconnector" => &["MaxHopCount", "MaxLocalHopCount", "DomainSecureEnabled"],
        _ => return Ok(()),
    };
    let mut keep = Vec::with_capacity(params.len());
    for (n, v) in params.drain(..) {
        if !names.iter().any(|x| x.eq_ignore_ascii_case(&n)) {
            keep.push((n, v));
            continue;
        }
        let noop = match n.to_ascii_lowercase().as_str() {
            "maxhopcount" => matches!(&v, Value::Int(60)) || matches!(&v, Value::Str(s) if s.trim() == "60"),
            "maxlocalhopcount" => matches!(&v, Value::Int(12)) || matches!(&v, Value::Str(s) if s.trim() == "12"),
            // the receive connectors of exmail may carry the flag (the Default Frontend connector does): changing it would only change the
            // stored value, so every request for it is refused; a send connector never has it, `false` says what is so
            "domainsecureenabled" if c.contains("receive") => false,
            _ => falsy(&v),
        };
        if !noop {
            return Err(());
        }
    }
    *params = keep;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bindings_entries() {
        let s = |_: &str| None;
        let r = convert_entries("TargetType ecp:IPBindingEntry,ConvertMode=PerItemInEnumerable", V::List(vec![V::Str("0.0.0.0:25".into()), V::Str("[::]:587".into()), V::Str("10.0.0.1:2525".into())]), &s).unwrap();
        let V::List(l) = r else { panic!() };
        assert_eq!(l.len(), 3);
        let V::Obj(o) = &l[1] else { panic!() };
        assert_eq!(o[1], ("Address".into(), V::Str("::".into())));
        assert_eq!(o[3], ("IPBindingKey".into(), V::Str(":::587".into())));
    }

    #[test]
    fn unsupported_settings_are_dropped_at_their_default_and_refused_otherwise() {
        let mut p = vec![("Name".to_owned(), Value::Str("x".into())), ("UseExternalDNSServersEnabled".to_owned(), Value::Bool(false)), ("SourceTransportServers".to_owned(), Value::Null)];
        assert!(refuse_unsupported("New-SendConnector", &mut p).is_ok());
        assert_eq!(p.len(), 1);
        let mut p = vec![("IsScopedConnector".to_owned(), Value::Bool(true))];
        assert!(refuse_unsupported("Set-SendConnector", &mut p).is_err());
        let mut p = vec![("DomainSecureEnabled".to_owned(), Value::Bool(false))];
        assert!(refuse_unsupported("Set-SendConnector", &mut p).is_ok() && p.is_empty());
        assert!(refuse_unsupported("Set-ReceiveConnector", &mut vec![("DomainSecureEnabled".to_owned(), Value::Bool(false))]).is_err());
        assert!(refuse_unsupported("Set-ReceiveConnector", &mut vec![("MaxHopCount".to_owned(), Value::Int(61))]).is_err());
        let mut p = vec![("MaxHopCount".to_owned(), Value::Int(60))];
        assert!(refuse_unsupported("New-ReceiveConnector", &mut p).is_ok() && p.is_empty());
        assert!(refuse_unsupported("Get-ReceiveConnector", &mut vec![("MaxHopCount".to_owned(), Value::Int(1))]).is_ok());
    }

    #[test]
    fn address_spaces_and_hosts() {
        let s = |_: &str| None;
        let V::List(l) = convert_entries("TargetType ecp:AddressSpaceEntry,ConvertMode=PerItemInEnumerable", V::List(vec![V::Str("SMTP:*;1".into())]), &s).unwrap() else { panic!() };
        let V::Obj(o) = &l[0] else { panic!() };
        assert_eq!(o[2], ("AddressSpaceKey".into(), V::Str("SMTP:*;1".into())));
        let V::List(l) = convert_entries("TargetType ecp:CommonDomainEntry,ConvertMode=PerItemInEnumerable", V::List(vec![V::Str("[192.0.2.1]".into())]), &s).unwrap() else { panic!() };
        assert!(matches!(&l[0], V::Obj(o) if o[1].1 == V::Str("192.0.2.1".into())));
        assert_eq!(convert_entries("TargetType ecp:IPAddressEntry,ConvertMode=PerItemInEnumerable", V::Null, &s), Some(V::Null));
    }
}
