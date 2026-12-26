/// The client-facing protocols, identified by the IIS virtual directory Exchange serves them from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Protocol {
    Autodiscover,
    ActiveSync,
    Ews,
    MapiEmsmdb,
    MapiNspi,
    Oab,
    RpcHttp,
    Owa,
    Ecp,
}

impl Protocol {
    /// Maps a request path to a protocol. IIS matches virtual directories case-insensitively,
    /// and clients rely on that (`/autodiscover/...` vs `/Autodiscover/...`).
    pub fn from_path(path: &str) -> Option<Self> {
        let p = path.to_ascii_lowercase();
        let first = p.trim_start_matches('/').split('/').next().unwrap_or("");
        Some(match first {
            "autodiscover" => Self::Autodiscover,
            "microsoft-server-activesync" => Self::ActiveSync,
            "ews" => Self::Ews,
            "mapi" if p.starts_with("/mapi/emsmdb") => Self::MapiEmsmdb,
            "mapi" if p.starts_with("/mapi/nspi") => Self::MapiNspi,
            "oab" => Self::Oab,
            "rpc" => Self::RpcHttp,
            "owa" => Self::Owa,
            "ecp" => Self::Ecp,
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::Protocol;

    #[test]
    fn paths_are_case_insensitive() {
        assert_eq!(Protocol::from_path("/Autodiscover/Autodiscover.xml"), Some(Protocol::Autodiscover));
        assert_eq!(Protocol::from_path("/autodiscover/autodiscover.json/v1.0/a@b"), Some(Protocol::Autodiscover));
        assert_eq!(Protocol::from_path("/Microsoft-Server-ActiveSync"), Some(Protocol::ActiveSync));
        assert_eq!(Protocol::from_path("/EWS/Exchange.asmx"), Some(Protocol::Ews));
        assert_eq!(Protocol::from_path("/mapi/emsmdb/?MailboxId=x"), Some(Protocol::MapiEmsmdb));
        assert_eq!(Protocol::from_path("/mapi/nspi/"), Some(Protocol::MapiNspi));
        assert_eq!(Protocol::from_path("/ECP/default.aspx"), Some(Protocol::Ecp));
        assert_eq!(Protocol::from_path("/ecpx"), None);
        assert_eq!(Protocol::from_path("/favicon.ico"), None);
    }
}
