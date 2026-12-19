//! The `RequestServerVersion` a request names, as an ordinal of Exchange's `ExchangeVersionType`.
// ExchangeVersion (`Supports` compares the ordinals, `IsPublicVersion` is the `[PublicEWSVersion]` attribute).

/// A requested server version. Ordering is the declaration order of `ExchangeVersionType`, so `ver >= Ver::X` is
/// Exchange's `RequestVersion.Supports(ExchangeVersion.X)`. The field is private: compare against the named constants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Ver(u8);

/// Every member of `ExchangeVersionType` in declaration order, with whether it carries `[PublicEWSVersion]`.
const NAMES: [(&str, bool); 189] = [
    ("Exchange2007", true),
    ("Exchange2007_SP1", true),
    ("Exchange2009", true),
    ("Exchange2010", true),
    ("Exchange2010_SP1", true),
    ("Exchange2010_SP2", true),
    ("Exchange2012", true),
    ("Exchange2013", true),
    ("V2_1", false),
    ("V2_2", false),
    ("V2_3", false),
    ("V2_4", false),
    ("V2_5", false),
    ("V2_6", false),
    ("V2_7", false),
    ("Exchange2013_SP1", true),
    ("Exchange2015", true),
    ("V2_8", false),
    ("V2_9", false),
    ("V2_10", false),
    ("V2_11", false),
    ("V2_12", false),
    ("V2_13", false),
    ("V2_14", false),
    ("V2_15", false),
    ("V2_16", false),
    ("V2_17", false),
    ("V2_18", false),
    ("V2_19", false),
    ("V2_20", false),
    ("V2_21", false),
    ("V2_22", false),
    ("V2_23", false),
    ("V2_24", false),
    ("V2_25", false),
    ("V2_26", false),
    ("V2_27", false),
    ("V2_28", false),
    ("V2_29", false),
    ("V2_30", false),
    ("V2_31", false),
    ("V2_32", false),
    ("V2_33", false),
    ("V2_34", false),
    ("V2_35", false),
    ("V2_36", false),
    ("V2_37", false),
    ("V2_38", false),
    ("V2_39", false),
    ("V2_40", false),
    ("V2_41", false),
    ("V2_42", false),
    ("V2_43", false),
    ("V2_44", false),
    ("V2_45", false),
    ("V2_46", false),
    ("V2_47", false),
    ("Exchange2016", true),
    ("V2_48", false),
    ("V2_49", false),
    ("V2_50", false),
    ("V2_51", false),
    ("V2_52", false),
    ("V2_53", false),
    ("V2_54", false),
    ("V2_55", false),
    ("V2_56", false),
    ("V2_57", false),
    ("V2_58", false),
    ("V2_59", false),
    ("V2_60", false),
    ("V2_61", false),
    ("V2_62", false),
    ("V2_63", false),
    ("V2_64", false),
    ("V2_65", false),
    ("V2_66", false),
    ("V2_67", false),
    ("V2_68", false),
    ("V2_69", false),
    ("V2015_10_05", true),
    ("V2015_10_15", false),
    ("V2_70", false),
    ("V2_71", false),
    ("V2_72", false),
    ("V2015_10_21", false),
    ("V2_73", false),
    ("V2_74", false),
    ("V2015_11_09", false),
    ("V2_75", false),
    ("V2015_11_11", false),
    ("V2015_11_17", false),
    ("V2015_11_20", false),
    ("V2_76", false),
    ("V2015_11_25", false),
    ("V2015_12_01", false),
    ("V2015_12_09", false),
    ("V2015_12_21", false),
    ("V2_77", false),
    ("V2016_01_06", true),
    ("V2016_01_11", false),
    ("V2016_01_12", false),
    ("V2_78", false),
    ("V2016_01_15", false),
    ("V2016_01_22", false),
    ("V2016_01_29", false),
    ("V2016_01_31", false),
    ("V2016_02_02", false),
    ("V2016_02_03", false),
    ("V2_79", false),
    ("V2016_02_10", false),
    ("V2016_02_20", false),
    ("V2016_02_17", false),
    ("V2016_02_22", false),
    ("V2016_02_29", false),
    ("V2016_03_02", false),
    ("V2016_03_04", false),
    ("V2016_03_20", false),
    ("V2016_03_29", false),
    ("V2_80", false),
    ("V2016_04_04", false),
    ("V2016_04_08", false),
    ("V2016_04_13", true),
    ("V2016_04_14", false),
    ("V2016_04_25", false),
    ("V2016_04_26", false),
    ("V2016_05_10", false),
    ("V2016_05_13", false),
    ("V2016_05_23", false),
    ("V2016_05_24", false),
    ("V2016_06_01", false),
    ("V2_81", false),
    ("V2016_06_08", false),
    ("V2016_06_13", false),
    ("V2016_06_14", false),
    ("V2016_06_15", false),
    ("V2016_06_22", false),
    ("V2016_06_24", false),
    ("V2016_06_30", false),
    ("V2016_07_07", false),
    ("V2016_07_13", true),
    ("V2_82", false),
    ("V2016_07_15", false),
    ("V2016_07_24", false),
    ("V2016_07_28", false),
    ("V2016_08_10", false),
    ("V2016_08_15", false),
    ("V2016_09_07", false),
    ("V2016_09_14", false),
    ("V2016_09_16", false),
    ("V2016_09_19", false),
    ("V2016_09_21", false),
    ("V2016_10_04", false),
    ("V2016_10_07", false),
    ("V2016_10_10", true),
    ("V2016_10_12", false),
    ("V2016_10_22", false),
    ("V2016_10_27", false),
    ("V2016_11_03", false),
    ("V2016_11_07", false),
    ("V2016_11_10", false),
    ("V2016_11_20", false),
    ("V2016_11_22", false),
    ("V2016_12_12", false),
    ("V2016_12_27", false),
    ("V2017_01_07", true),
    ("V2017_02_11", false),
    ("V2017_03_09", false),
    ("V2017_03_14", false),
    ("V2017_04_05", false),
    ("V2017_04_11", false),
    ("V2017_04_14", true),
    ("V2017_04_17", false),
    ("V2017_04_20", false),
    ("V2017_04_26", false),
    ("V2017_05_05", false),
    ("V2017_05_10", false),
    ("V2017_05_24", false),
    ("V2017_05_28", false),
    ("V2017_06_12", false),
    ("V2017_06_14", false),
    ("V2017_06_15", false),
    ("V2017_06_20", false),
    ("V2017_07_03", false),
    ("V2017_07_11", true),
    ("V2017_07_12", false),
    ("V2017_07_31", false),
    ("V2017_08_01", false),
    ("V2017_08_18", false),
];

const fn same(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

impl Ver {
    pub const EXCHANGE2007: Ver = Ver::named("Exchange2007");
    pub const EXCHANGE2007_SP1: Ver = Ver::named("Exchange2007_SP1");
    pub const EXCHANGE2010: Ver = Ver::named("Exchange2010");
    pub const EXCHANGE2010_SP2: Ver = Ver::named("Exchange2010_SP2");
    pub const EXCHANGE2012: Ver = Ver::named("Exchange2012");
    pub const EXCHANGE2013: Ver = Ver::named("Exchange2013");
    pub const V2_6: Ver = Ver::named("V2_6");
    pub const EXCHANGE2013_SP1: Ver = Ver::named("Exchange2013_SP1");
    pub const EXCHANGE2016: Ver = Ver::named("Exchange2016");
    pub const V2_58: Ver = Ver::named("V2_58");
    pub const V2_68: Ver = Ver::named("V2_68");
    pub const V2015_10_05: Ver = Ver::named("V2015_10_05");
    pub const V2_80: Ver = Ver::named("V2_80");
    pub const V2_81: Ver = Ver::named("V2_81");
    pub const V2016_11_07: Ver = Ver::named("V2016_11_07");
    pub const V2016_11_20: Ver = Ver::named("V2016_11_20");
    pub const V2016_12_27: Ver = Ver::named("V2016_12_27");
    pub const V2017_05_24: Ver = Ver::named("V2017_05_24");
    pub const V2017_07_11: Ver = Ver::named("V2017_07_11");
    /// `ExchangeVersion.Latest`: the last member of the enum (`MaxSupportedVersion`).
    pub const LATEST: Ver = Ver(NAMES.len() as u8 - 1);

    const fn named(name: &str) -> Ver {
        let mut i = 0;
        while i < NAMES.len() {
            if same(NAMES[i].0, name) {
                return Ver(i as u8);
            }
            i += 1;
        }
        panic!("not an ExchangeVersionType member")
    }

    /// A member name of `ExchangeVersionType`, exactly (case-sensitive), as `ExchangeVersion.MapRequestVersionToServerVersion`
    /// reads it (the JSON service's header). Anything else is `None`.
    pub(crate) fn parse(s: &str) -> Option<Ver> {
        NAMES.iter().position(|(n, _)| *n == s).map(|i| Ver(i as u8))
    }

    /// The `Version` attribute of a SOAP `RequestServerVersion` header: any member name (schema validation refuses
    /// everything else, an `ErrorInvalidRequest` fault on the lab), with the codenames mapped to their release.
    pub(crate) fn from_soap_header(s: &str) -> Option<Ver> {
        Some(match Ver::parse(s)? {
            v if v == Ver::named("Exchange2009") => Ver::EXCHANGE2010,
            v if v == Ver::EXCHANGE2012 => Ver::EXCHANGE2013,
            v if v == Ver::named("Exchange2015") => Ver::EXCHANGE2016,
            v => v,
        })
    }

    /// `ExchangeVersion.IsPublicVersion`: the member carries `[PublicEWSVersion]`.
    pub fn is_public(self) -> bool {
        NAMES[self.0 as usize].1
    }

    /// The member name (`ExchangeVersion.ToString`).
    pub fn name(self) -> &'static str {
        NAMES[self.0 as usize].0
    }

    /// `ServerVersionInfo.Version` of a response: the newest public version (`MaxPublicVersion`) for a request that
    /// named a public one, else `Latest`.
    pub fn server_version_info(self) -> &'static str {
        if self.is_public() { Ver::V2017_07_11.name() } else { Ver::LATEST.name() }
    }
}

#[cfg(test)]
mod tests {
    use super::Ver;

    #[test]
    fn ordinals_follow_exchange_version_type() {
        assert_eq!(Ver::parse("Exchange2007"), Some(Ver::EXCHANGE2007));
        assert_eq!(Ver::LATEST.name(), "V2017_08_18");
        // The public members, in order: what `MaxPublicVersion` scans.
        let public: Vec<_> = super::NAMES.iter().filter(|n| n.1).map(|n| n.0).collect();
        assert_eq!(public.len(), 19);
        assert_eq!(public.last(), Some(&"V2017_07_11"));
        assert!(Ver::V2_6 < Ver::EXCHANGE2013_SP1 && Ver::EXCHANGE2013 < Ver::V2_6);
        assert!(Ver::V2016_11_07 > Ver::parse("V2016_10_10").unwrap() && Ver::V2016_11_07 < Ver::parse("V2017_01_07").unwrap());
        assert_eq!(Ver::parse("v2016_11_07"), None);
        assert_eq!(Ver::parse("V2_83"), None);
        assert_eq!(Ver::from_soap_header("Exchange2015"), Some(Ver::EXCHANGE2016));
        assert_eq!(Ver::parse("Exchange2015").map(Ver::name), Some("Exchange2015"));
    }

    #[test]
    fn server_version_info_names_latest_for_internal_versions() {
        assert_eq!(Ver::V2016_11_07.server_version_info(), "V2017_08_18");
        assert_eq!(Ver::parse("V2016_10_10").unwrap().server_version_info(), "V2017_07_11");
        assert_eq!(Ver::LATEST.server_version_info(), "V2017_08_18");
    }
}
