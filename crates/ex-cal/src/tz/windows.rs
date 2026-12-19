//! Windows <-> IANA time-zone names from the CLDR `windowsZones` mapping (embedded, see `data/`).

mod data {
    include!("windows_data.rs");
}
use data::WINDOWS_ZONES;

/// Old and alternative Windows names that clients still send, mapped to the current name.
const ALIASES: &[(&str, &str)] = &[
    ("Mexico Standard Time 2", "Mountain Standard Time (Mexico)"),
    ("Pacific Standard Time (Mexico)", "Pacific Standard Time (Mexico)"),
    ("Mid-Atlantic Standard Time", "UTC-02"),
    ("Kamchatka Standard Time", "Russia Time Zone 11"),
    ("Central Brazilian Standard Time", "Central Brazilian Standard Time"),
    ("GMT Standard Time", "GMT Standard Time"),
    ("Coordinated Universal Time", "UTC"),
    ("Greenwich Mean Time", "GMT Standard Time"),
    ("Western European Standard Time", "W. Europe Standard Time"),
    ("Central European Time", "Central Europe Standard Time"),
    ("Eastern Standard Time", "Eastern Standard Time"),
];

/// IANA ids that the CLDR table (and old clients) still use for zones that were renamed.
const IANA_RENAMED: &[(&str, &str)] = &[
    ("Africa/Asmera", "Africa/Asmara"),
    ("America/Buenos_Aires", "America/Argentina/Buenos_Aires"),
    ("America/Catamarca", "America/Argentina/Catamarca"),
    ("America/Cordoba", "America/Argentina/Cordoba"),
    ("America/Godthab", "America/Nuuk"),
    ("America/Indianapolis", "America/Indiana/Indianapolis"),
    ("America/Jujuy", "America/Argentina/Jujuy"),
    ("America/Louisville", "America/Kentucky/Louisville"),
    ("America/Mendoza", "America/Argentina/Mendoza"),
    ("Asia/Calcutta", "Asia/Kolkata"),
    ("Asia/Katmandu", "Asia/Kathmandu"),
    ("Asia/Rangoon", "Asia/Yangon"),
    ("Asia/Saigon", "Asia/Ho_Chi_Minh"),
    ("Atlantic/Faeroe", "Atlantic/Faroe"),
    ("Europe/Kiev", "Europe/Kyiv"),
    ("Pacific/Enderbury", "Pacific/Kanton"),
    ("Pacific/Ponape", "Pacific/Pohnpei"),
    ("Pacific/Truk", "Pacific/Chuuk"),
    // Legacy "backward" links that old Linux clients still write.
    ("US/Pacific", "America/Los_Angeles"),
    ("US/Mountain", "America/Denver"),
    ("US/Central", "America/Chicago"),
    ("US/Eastern", "America/New_York"),
    ("US/Arizona", "America/Phoenix"),
    ("US/Alaska", "America/Anchorage"),
    ("US/Hawaii", "Pacific/Honolulu"),
    ("Canada/Pacific", "America/Vancouver"),
    ("Canada/Eastern", "America/Toronto"),
    ("GB", "Europe/London"),
    ("Japan", "Asia/Tokyo"),
    ("PRC", "Asia/Shanghai"),
    ("Australia/NSW", "Australia/Sydney"),
    ("Australia/ACT", "Australia/Sydney"),
    ("Australia/Victoria", "Australia/Melbourne"),
];

/// Current IANA id for a possibly renamed one (identity for everything else).
pub(crate) fn current_iana(name: &str) -> &str {
    IANA_RENAMED.iter().find(|(old, _)| old.eq_ignore_ascii_case(name)).map_or(name, |(_, new)| new)
}

fn canonical_windows(name: &str) -> Option<&'static str> {
    let name = name.trim();
    if let Some((w, _, _)) = WINDOWS_ZONES.iter().find(|(w, ..)| w.eq_ignore_ascii_case(name)) {
        return Some(w);
    }
    let (_, to) = ALIASES.iter().find(|(a, _)| a.eq_ignore_ascii_case(name))?;
    WINDOWS_ZONES.iter().find(|(w, ..)| w.eq_ignore_ascii_case(to)).map(|(w, ..)| *w)
}

/// True when `name` is a Windows time-zone id this table knows.
pub fn is_windows_zone(name: &str) -> bool {
    canonical_windows(name).is_some()
}

/// IANA zone for a Windows name (the CLDR primary mapping, territory `001`).
pub fn windows_to_iana(name: &str) -> Option<&'static str> {
    let w = canonical_windows(name)?;
    WINDOWS_ZONES
        .iter()
        .find(|(n, t, _)| *n == w && *t == "001")
        .and_then(|(_, _, i)| i.split_whitespace().next())
}

/// IANA zone for a Windows name and a territory (ISO 3166 code such as `DE`); falls back to the primary zone.
pub fn windows_to_iana_for_territory(name: &str, territory: &str) -> Option<&'static str> {
    let w = canonical_windows(name)?;
    WINDOWS_ZONES
        .iter()
        .find(|(n, t, _)| *n == w && t.eq_ignore_ascii_case(territory))
        .and_then(|(_, _, i)| i.split_whitespace().next())
        .or_else(|| windows_to_iana(w))
}

/// Windows name for an IANA zone.
pub fn iana_to_windows(iana: &str) -> Option<&'static str> {
    let iana = current_iana(iana.trim());
    // Primary mappings first, then every territory variant.
    for primary_only in [true, false] {
        for (w, t, list) in WINDOWS_ZONES {
            if primary_only && *t != "001" {
                continue;
            }
            if list.split_whitespace().any(|z| current_iana(z).eq_ignore_ascii_case(iana)) {
                return Some(w);
            }
        }
    }
    None
}

/// All IANA zones mapped from a Windows name (every territory), deduplicated.
pub fn iana_candidates(name: &str) -> Vec<&'static str> {
    let Some(w) = canonical_windows(name) else { return vec![] };
    let mut out: Vec<&'static str> = vec![];
    for (n, _, list) in WINDOWS_ZONES {
        if *n == w {
            for z in list.split_whitespace() {
                if !out.contains(&z) {
                    out.push(z);
                }
            }
        }
    }
    out
}

/// Every IANA zone that occurs in the mapping.
pub fn all_iana() -> Vec<&'static str> {
    let mut out: Vec<&'static str> = WINDOWS_ZONES.iter().flat_map(|(_, _, l)| l.split_whitespace()).collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// All Windows zone names, sorted.
pub fn windows_names() -> Vec<&'static str> {
    let mut out: Vec<&'static str> = WINDOWS_ZONES.iter().map(|(w, ..)| *w).collect();
    out.sort_unstable();
    out.dedup();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_both_ways() {
        assert_eq!(windows_to_iana("W. Europe Standard Time"), Some("Europe/Berlin"));
        assert_eq!(windows_to_iana("w. europe standard time"), Some("Europe/Berlin"));
        assert_eq!(windows_to_iana("Eastern Standard Time"), Some("America/New_York"));
        assert_eq!(windows_to_iana("AUS Eastern Standard Time"), Some("Australia/Sydney"));
        assert_eq!(windows_to_iana("Romance Standard Time"), Some("Europe/Paris"));
        assert_eq!(windows_to_iana("UTC"), Some("Etc/UTC"));
        assert_eq!(windows_to_iana("Bogus"), None);
        assert_eq!(windows_to_iana_for_territory("W. Europe Standard Time", "CH"), Some("Europe/Zurich"));
        assert_eq!(windows_to_iana_for_territory("W. Europe Standard Time", "XX"), Some("Europe/Berlin"));
        assert_eq!(iana_to_windows("Europe/Berlin"), Some("W. Europe Standard Time"));
        assert_eq!(iana_to_windows("Europe/Zurich"), Some("W. Europe Standard Time"));
        assert_eq!(iana_to_windows("America/Los_Angeles"), Some("Pacific Standard Time"));
        assert_eq!(windows_to_iana("Greenwich Mean Time"), Some("Europe/London"));
        assert!(iana_candidates("W. Europe Standard Time").contains(&"Europe/Vienna"));
    }

    #[test]
    fn every_mapped_iana_zone_exists_in_the_database() {
        let missing: Vec<_> = all_iana().into_iter().filter(|z| crate::Zone::iana(z).is_none()).collect();
        assert!(missing.is_empty(), "unknown IANA ids in the mapping: {missing:?}");
        assert!(windows_names().len() > 100);
    }
}
