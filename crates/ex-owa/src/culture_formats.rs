//! The patterns `CultureInfo.DateTimeFormat.GetAllDateTimePatterns('d' / 't')` give for a language: the formats
//! `MailboxRegionalConfiguration.ValidateFormat` accepts for `DateFormat` / `TimeFormat` (the cmdlet's error text lists them).
//! The values come from the lab Exchange's own error answers (analysis/live/owa-options-regional-formats.txt), in .NET's order,
//! joined by ", ". Cultures that are not in the table fall back to the pattern of the client's culture file.

pub(crate) const FORMATS: &[(&str, &str, &str)] = &[
    ("en-US", "M/d/yyyy, M/d/yy, MM/dd/yy, MM/dd/yyyy, yy/MM/dd, yyyy-MM-dd, dd-MMM-yy", "h:mm tt, hh:mm tt, H:mm, HH:mm"),
    ("en-GB", "dd/MM/yyyy, dd/MM/yy, d/M/yy, d.M.yy, yyyy-MM-dd", "HH:mm, H:mm, hh:mm tt, h:mm tt"),
    ("en-AU", "d/MM/yyyy, d/MM/yy, d/M/yy, d/M/yyyy, dd/MM/yy, dd/MM/yyyy, dd-MMM-yy, dd-MMMM-yyyy, yyyy-MM-dd, yy/MM/dd, yyyy/MM/dd", "h:mm tt, H:mm, HH:mm"),
    ("en-CA", "yyyy-MM-dd, dd/MM/yyyy, dd/MM/yy, d/M/yy, yy-MM-dd, M/dd/yy, dd-MMM-yy, dd-MMM-yyyy", "h:mm tt, hh:mm tt, HH:mm, H:mm"),
    ("de-DE", "dd.MM.yyyy, dd.MM.yy, yyyy-MM-dd, dd. MMM. yyyy", "HH:mm, HH:mm' Uhr'"),
    ("de-AT", "dd.MM.yyyy, dd.MM.yy", "HH:mm"),
    ("de-CH", "dd.MM.yyyy, dd.MM.yy", "HH:mm"),
    ("fr-FR", "dd/MM/yyyy, dd/MM/yy, dd.MM.yy, dd-MM-yy, yyyy-MM-dd", "HH:mm, H:mm, HH.mm, HH' h 'mm, HH'h'mm"),
    ("fr-CA", "yyyy-MM-dd, yy-MM-dd, dd-MM-yy, yy MM dd, dd/MM/yy, dd/MMM/yyyy", "HH:mm, H:mm, HH.mm, HH' h 'mm, HH'h'mm"),
    ("fr-CH", "dd.MM.yyyy, dd.MM.yy, d MMM yyyy", "HH:mm"),
    ("es-ES", "dd/MM/yyyy, dd/MM/yy, d/MM/yy, d/M/yy, d-M-yy, dd-MM-yy, dd.MM.yy, yyyy-MM-dd", "H:mm, HH:mm, H.mm, HH.mm, HH'H'mm"),
    ("es-MX", "dd/MM/yyyy, dd/MMM/yyyy, dd/MM/yy, d/MM/yy, d/M/yy, dd-MM-yy, yyyy-MM-dd", "hh:mm tt, h:mm tt, H:mm, HH:mm"),
    ("it-IT", "dd/MM/yyyy, dd/MMM/yyyy, dd/MM/yy, dd.M.yy, d/M/yy", "HH:mm"),
    ("nl-NL", "d-M-yyyy, d-M-yy, dd-MM-yy, dd/MM/yy, dd.MM.yy, dd.MMM.yyyy, yyyy-MM-dd", "HH:mm, H:mm, H.mm, HH.mm' uur', HH:mm' uur'"),
    ("nl-BE", "d/MM/yyyy, d/MM/yy, dd-MM-yy, dd.MM.yy, dd.MMM.yyyy, yyyy-MM-dd", "H:mm, HH:mm, H.mm' u.'"),
    ("pt-BR", "dd/MM/yyyy, dd/MM/yy, d/M/yyyy, d/M/yy, dd-MM-yy, dd-MM-yyyy, d-M-yy, d-M-yyyy, dd.MM.yy, dd.MM.yyyy, dd.MMM.yyyy, d.M.yy, d.M.yyyy, yyyy-MM-dd", "HH:mm"),
    ("pt-PT", "dd/MM/yyyy, dd.MM.yyyy, dd-MM-yyyy, dd/MM/yy, dd.MM.yy, dd-MM-yy, yyyy/MM/dd, yyyy.MM.dd, yyyy-MM-dd, yy/MM/dd, yy.MM.dd, yy-MM-dd", "HH:mm"),
    ("ru-RU", "dd.MM.yyyy, dd.MM.yy, d.M.yy, dd-MM-yyyy, dd/MM/yy", "H:mm, HH:mm"),
    ("zh-CN", "yyyy/M/d, yyyy-M-d, yyyy.M.d, yyyy/MM/dd, yyyy-MM-dd, yyyy.MM.dd, yy/M/d, yy-M-d, yy.M.d, yy/MM/dd", "H:mm, HH:mm, tt h:mm, tt hh:mm"),
    ("zh-TW", "yyyy/M/d, yyyy/MM/dd, yyyy-MM-dd", "tt hh:mm, tt h:mm, HH:mm, H:mm"),
    ("ja-JP", "yyyy/MM/dd, yy/MM/dd, yy/M/d, yyyy/M/d, yyyy-MM-dd", "H:mm, HH:mm, tt h:mm, tt hh:mm"),
    ("ko-KR", "yyyy-MM-dd, yy-MM-dd, yy-M-d, yyyy-M-d", "tt h:mm, tt hh:mm, H:mm, HH:mm"),
    ("sv-SE", "yyyy-MM-dd, yy-MM-dd", "HH:mm, H:mm, 'kl 'H:mm"),
    ("da-DK", "dd-MM-yyyy, dd-MM-yy, yyyy-MM-dd, yyyy MM dd", "HH:mm, H:mm"),
    ("nb-NO", "dd.MM.yyyy, d. MMM yyyy", "HH:mm, HH.mm"),
    ("fi-FI", "d.M.yyyy", "H.mm"),
    ("pl-PL", "d.MM.yyyy, d MMM yyyy", "HH:mm"),
    ("cs-CZ", "dd.MM.yyyy, dd.MM.yy, d. M. yyyy", "H:mm"),
    ("hu-HU", "yyyy. MM. dd., yyyy. MMM d.", "H:mm"),
    ("tr-TR", "d.MM.yyyy, d MMM yyyy", "HH:mm"),
    ("el-GR", "d/M/yyyy, dd/MM/yyyy, d/M/yy, dd/MM/yy, dd/MMM/yyyy, yyyy-MM-dd", "h:mm tt, hh:mm tt, H:mm, HH:mm"),
    ("he-IL", "dd/MM/yyyy, dd MMMM yyyy, dd/MM/yy, dd/MMMM/yyyy, dd-MM-yy, dd-MM-yyyy, dd-MMMM-yyyy, yyyy-MM-dd, dd 'ב'MMMM yyyy, dd MMM yy", "HH:mm, hh:mm tt"),
    ("ar-SA", "dd/MM/yyyy, dd/MM/yy, yyyy-MM-dd", "hh:mm tt, HH:mm"),
    ("th-TH", "d/M/yyyy, d/M/yy, dd/MM/yy, dd/MM/yyyy, d MMM yyyy, dd MMM yyyy, yyyy-MM-dd", "H:mm, HH:mm, h:mm tt, hh:mm tt"),
    ("ro-RO", "dd.MM.yyyy, d MMM yyyy", "HH:mm"),
    ("sk-SK", "d. M. yyyy", "H:mm"),
    ("uk-UA", "dd.MM.yyyy, dd.MM.yy, yyyy-MM-dd", "H:mm, HH:mm"),
    ("bg-BG", "d.M.yyyy 'г.', dd.M.yyyy 'г.', d.MM.yyyy 'г.', dd.MM.yyyy 'г.'", "H:mm, HH:mm"),
    ("hr-HR", "d.M.yyyy., d.M.yy., d. M. yyyy., dd.MM.yyyy., d. M. yy., dd.MM.yy., dd. MM. yy., yyyy-MM-dd", "H:mm, HH:mm"),
    ("sl-SI", "d. MM. yyyy, d. MM. yy, d. MMM yyyy", "HH:mm"),
];

/// Date and time patterns of a culture (`name` compared without case), joined by ", ".
pub(crate) fn lookup(name: &str) -> Option<(&'static str, &'static str)> {
    FORMATS.iter().find(|(c, ..)| c.eq_ignore_ascii_case(name)).map(|(_, d, t)| (*d, *t))
}
