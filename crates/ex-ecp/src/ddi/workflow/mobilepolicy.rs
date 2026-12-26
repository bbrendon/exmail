//! The code-behind of `MobileDeviceMailboxPolicyService` (`PreAction`/`PostAction` of `MobileDeviceMailboxPolicyService.xaml`).
//!
//! The service's `Class` selects it, because the
//! method names are also the names of the mailbox helper's.

use super::{Engine, Fault};
use crate::ddi::value::V;

const DEFAULT_MAX_PASSWORD_FAILED_ATTEMPTS: &str = "8";
const DEFAULT_PASSWORD_EXPIRATION: &str = "90";
const DEFAULT_MAX_INACTIVITY_TIME_LOCK: &str = "15";
const DEFAULT_MIN_PASSWORD_COMPLEX_CHARACTERS: &str = "3";
const DEFAULT_MIN_PASSWORD_LENGTH: i64 = 4;

/// `[d.]hh:mm:ss[.fff]` (what an `EnhancedTimeSpan` prints) as seconds, `None` for text that is not a time span.
fn span_seconds(t: &str) -> Option<f64> {
    let t = t.trim();
    let (neg, t) = t.strip_prefix('-').map_or((false, t), |r| (true, r));
    let (days, rest) = match t.split_once('.') {
        Some((d, r)) if r.contains(':') && d.chars().all(|c| c.is_ascii_digit()) && !d.is_empty() => (d.parse::<f64>().ok()?, r),
        _ => (0.0, t),
    };
    let mut parts = rest.split(':');
    let h: f64 = parts.next()?.parse().ok()?;
    let m: f64 = parts.next()?.parse().ok()?;
    let s: f64 = parts.next().unwrap_or("0").parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    let v = days * 86_400.0 + h * 3600.0 + m * 60.0 + s;
    Some(if neg { -v } else { v })
}

/// `EnhancedTimeSpan.ToString()` of `secs` seconds (`d.hh:mm:ss`, the day part only when not zero; fractions are kept to 7 digits).
fn span_text(secs: f64) -> String {
    let neg = secs < 0.0;
    let total = secs.abs();
    let whole = total.floor() as u64;
    let frac = total - whole as f64;
    let (d, h, m, s) = (whole / 86_400, whole % 86_400 / 3600, whole % 3600 / 60, whole % 60);
    let mut out = String::new();
    if neg {
        out.push('-');
    }
    if d > 0 {
        out.push_str(&format!("{d}."));
    }
    out.push_str(&format!("{h:02}:{m:02}:{s:02}"));
    if frac > 0.0 {
        let f = format!("{frac:.7}");
        out.push_str(f.trim_start_matches('0').trim_end_matches('0'));
    }
    out
}

fn is_unlimited(v: &V) -> bool {
    matches!(v, V::Str(s) if s.eq_ignore_ascii_case("unlimited"))
}

fn field(o: &super::Obj, name: &str) -> V {
    o.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map_or(V::Null, |(_, v)| v.clone())
}

/// `CheckAndParseParams`: `Some(result)` when the column counts as modified. `unlimited` is the `Unlimited<T>` form
/// (`Unlimited<T>.UnlimitedString` when the flag is off); `convert` raises on text that does not parse.
fn check_and_parse(unlimited: bool, is_value_set: bool, value: &str, convert: impl Fn(&str) -> Option<V>) -> Option<V> {
    if !is_value_set {
        return Some(if unlimited { V::Str("Unlimited".to_owned()) } else { V::Null });
    }
    convert(value)
}

impl Engine<'_> {
    /// Hooks of `MobileDeviceMailboxPolicyService`; `None` for a method this class does not have.
    pub(super) fn run_mobile_policy_hook(&mut self, name: &str) -> Option<Result<(), Fault>> {
        match name.to_ascii_lowercase().as_str() {
            "getlistpostaction" => Some(self.policy_get_list_post_action()),
            "getobjectpostaction" => Some(self.policy_get_object_post_action()),
            "newobjectpreaction" => Some(self.policy_new_object_pre_action()),
            "setobjectpreaction" => Some(self.policy_update_modified_columns(Vec::new())),
            "getdefaultpolicypostaction" => Some(self.policy_get_default_post_action()),
            _ => None,
        }
    }

    /// `GetListPostAction`: `Modified` is `WhenChangedUTC` in the user's time (`UtcToUserDateTimeString`) for each row that has one.
    fn policy_get_list_post_action(&mut self) -> Result<(), Fault> {
        for r in &mut self.rows {
            let w = r.get("WhenChangedUTC");
            if w != V::Null {
                r.set("Modified", V::Str(w.to_text()));
            }
        }
        Ok(())
    }

    fn policy_text(&self, name: &str) -> Result<String, Fault> {
        self.host.string(name).ok_or_else(|| Fault::Exception { ty: "System.Resources.MissingManifestResourceException", message: format!("the string 'Strings.{name}' is not in the string table"), cause: None })
    }

    /// `GetObjectPostAction`.
    fn policy_get_object_post_action(&mut self) -> Result<(), Fault> {
        let Some(p) = self.objects.get("MobileMailboxPolicy").and_then(|d| d.value.clone()) else { return Ok(()) };
        if self.rows.len() != 1 {
            return Ok(());
        }
        let enabled = field(&p, "PasswordEnabled").as_bool().unwrap_or(false);
        let min_len = field(&p, "MinPasswordLength");
        let attempts = field(&p, "MaxPasswordFailedAttempts");
        let lock = field(&p, "MaxInactivityTimeLock");
        let expiry = field(&p, "PasswordExpiration");
        let has_len = !matches!(min_len, V::Null) && !min_len.to_text().is_empty();
        let row = &mut self.rows[0];
        row.set("IsMinPasswordLengthSet", V::Bool(enabled && has_len));
        let len = if has_len { row.get("MinPasswordLength") } else { V::Int(DEFAULT_MIN_PASSWORD_LENGTH) };
        row.set("MinPasswordLength", len);
        let attempts_unlimited = is_unlimited(&attempts) || attempts == V::Null;
        row.set("IsMaxPasswordFailedAttemptsSet", V::Bool(enabled && !attempts_unlimited));
        row.set("MaxPasswordFailedAttempts", V::Str(if attempts_unlimited { DEFAULT_MAX_PASSWORD_FAILED_ATTEMPTS.to_owned() } else { attempts.to_text() }));
        let lock_unlimited = is_unlimited(&lock) || lock == V::Null;
        row.set("IsMaxInactivityTimeLockSet", V::Bool(enabled && !lock_unlimited));
        let lock_text = match (lock_unlimited, span_seconds(&lock.to_text())) {
            (false, Some(s)) => format!("{}", s / 60.0),
            _ => DEFAULT_MAX_INACTIVITY_TIME_LOCK.to_owned(),
        };
        row.set("MaxInactivityTimeLock", V::Str(lock_text));
        let expiry_unlimited = is_unlimited(&expiry) || expiry == V::Null;
        row.set("IsPasswordExpirationSet", V::Bool(enabled && !expiry_unlimited));
        let expiry_text = match (expiry_unlimited, span_seconds(&expiry.to_text())) {
            // `EnhancedTimeSpan.Days`: the day component
            (false, Some(s)) => format!("{}", (s / 86_400.0).trunc() as i64),
            _ => DEFAULT_PASSWORD_EXPIRATION.to_owned(),
        };
        row.set("PasswordExpiration", V::Str(expiry_text));
        let text = self.password_requirements_string()?;
        let row = &mut self.rows[0];
        row.set("PasswordRequirementsString", V::Str(text));
        // `HasAdditionalCustomSettings` compares the 40 additional properties with the schema defaults; the enum typed ones
        // (`MaxCalendarAgeFilter`, `MaxEmailAgeFilter`, ...) fall to the last branch, a reference comparison of boxed values that
        // is never equal, so the answer is true for every policy (the lab: the default policy and a fresh one both give true).
        row.set("HasAdditionalCustomSettings", V::Bool(true));
        Ok(())
    }

    /// `PasswordRequirementsString`.
    fn password_requirements_string(&self) -> Result<String, Fault> {
        let row = &self.rows[0];
        let flag = |c: &str| row.get(c).as_bool().unwrap_or(false);
        if !flag("PasswordEnabled") {
            return self.policy_text("PasswordNotRequired");
        }
        let len = row.get("MinPasswordLength").to_text();
        let lock = row.get("MaxInactivityTimeLock").to_text();
        let fmt = |name: &str, args: &[&str]| -> Result<String, Fault> {
            let mut t = self.policy_text(name)?;
            for (i, a) in args.iter().enumerate() {
                t = t.replace(&format!("{{{i}}}"), a);
            }
            Ok(t)
        };
        if flag("IsMaxInactivityTimeLockSet") {
            if flag("AlphanumericPasswordRequired") {
                return fmt("RequiredAlphaLockingPassword", &[&len, &lock]);
            }
            if flag("IsMinPasswordLengthSet") {
                return fmt("RequiredPinLockingPassword", &[&len, &lock]);
            }
            return fmt("RequiredLockingPassword", &[&lock]);
        }
        if flag("AlphanumericPasswordRequired") {
            return fmt("RequiredAlphaPassword", &[&len]);
        }
        if flag("IsMinPasswordLengthSet") {
            return fmt("RequiredPinPassword", &[&len]);
        }
        self.policy_text("PasswordRequired")
    }

    /// `NewObjectPreAction`: a policy made without a complexity gets 3 characters.
    fn policy_new_object_pre_action(&mut self) -> Result<(), Fault> {
        let mut modified = Vec::new();
        if self.input.get("MinPasswordComplexCharacters") == V::Null {
            self.input.set("MinPasswordComplexCharacters", V::Str(DEFAULT_MIN_PASSWORD_COMPLEX_CHARACTERS.to_owned()));
            modified.push("MinPasswordComplexCharacters".to_owned());
        }
        self.policy_update_modified_columns(modified)
    }

    /// `UpdateModifiedColumnsForPreAction` (the input row; a value the client sends as text becomes the typed parameter).
    fn policy_update_modified_columns(&mut self, mut modified: Vec<String>) -> Result<(), Fault> {
        // (column, flag column, unlimited form, text when the client sent nothing, converter)
        type Conv = fn(&str) -> Option<V>;
        let int: Conv = |x| x.trim().parse::<i64>().ok().map(V::Int);
        let days: Conv = |x| x.trim().parse::<f64>().ok().filter(|d| d.is_finite() && d.abs() < 1e6).map(|d| V::Str(span_text(d * 86_400.0)));
        let minutes: Conv = |x| x.trim().parse::<f64>().ok().filter(|d| d.is_finite() && d.abs() < 1e8).map(|d| V::Str(span_text(d * 60.0)));
        let min_len_default = DEFAULT_MIN_PASSWORD_LENGTH.to_string();
        let table: [(&str, &str, bool, &str, Conv); 4] = [
            ("MaxPasswordFailedAttempts", "IsMaxPasswordFailedAttemptsSet", true, DEFAULT_MAX_PASSWORD_FAILED_ATTEMPTS, int),
            ("PasswordExpiration", "IsPasswordExpirationSet", true, DEFAULT_PASSWORD_EXPIRATION, days),
            ("MaxInactivityTimeLock", "IsMaxInactivityTimeLockSet", true, DEFAULT_MAX_INACTIVITY_TIME_LOCK, minutes),
            ("MinPasswordLength", "IsMinPasswordLengthSet", false, &min_len_default, int),
        ];
        for (col, flag, unlimited, default, conv) in table {
            let (v, f) = (self.input.get(col), self.input.get(flag));
            if v == V::Null && f == V::Null {
                continue;
            }
            // `DBNull.Equals(flag) || (bool)flag`
            let is_set = f == V::Null || f.as_bool().unwrap_or(false);
            let text = if v != V::Null { v.to_text() } else { default.to_owned() };
            if let Some(r) = check_and_parse(unlimited, is_set, &text, conv) {
                // `inputRow[col] = null` (a limit that is off and has no `Unlimited` form) leaves the text the client sent:
                // the lab's `MinPasswordLength` stays 4 after `IsMinPasswordLengthSet=false, MinPasswordLength="4"`.
                if r != V::Null {
                    self.input.set(col, r.clone());
                    if let Some(row) = self.rows.first_mut() {
                        row.set(col, r);
                    }
                }
                modified.push(col.to_owned());
                modified.push(flag.to_owned());
            }
        }
        for m in modified {
            if !self.modified.iter().any(|x| x.eq_ignore_ascii_case(&m)) {
                self.modified.push(m);
            }
        }
        Ok(())
    }

    /// `GetDefaultPolicyPostAction` / `UpdateDefaultPolicy`: only the default policy stays, with the password limits as the
    /// page shows them.
    fn policy_get_default_post_action(&mut self) -> Result<(), Fault> {
        self.rows.retain(|r| r.get("IsDefault") != V::Bool(false));
        for r in &mut self.rows {
            let enabled = r.get("PasswordEnabled").as_bool().unwrap_or(false);
            let len = r.get("MinPasswordLength");
            r.set("IsMinPasswordLengthSet", V::Bool(enabled && len != V::Null && !len.to_text().is_empty()));
            if len == V::Null || len.to_text().is_empty() {
                r.set("MinPasswordLength", V::Int(DEFAULT_MIN_PASSWORD_LENGTH));
            }
            let a = r.get("MaxPasswordFailedAttempts");
            if a != V::Null {
                let unl = is_unlimited(&a);
                r.set("IsMaxPasswordFailedAttemptsSet", V::Bool(enabled && !unl));
                r.set("MaxPasswordFailedAttempts", V::Str(if unl { DEFAULT_MAX_PASSWORD_FAILED_ATTEMPTS.to_owned() } else { a.to_text() }));
            } else {
                r.set("MaxPasswordFailedAttempts", V::Str(DEFAULT_MAX_PASSWORD_FAILED_ATTEMPTS.to_owned()));
                r.set("IsMaxPasswordFailedAttemptsSet", V::Bool(false));
            }
            let l = r.get("MaxInactivityTimeLock");
            if l != V::Null {
                let unl = is_unlimited(&l);
                r.set("IsMaxInactivityTimeLockSet", V::Bool(enabled && !unl));
                let t = match (unl, span_seconds(&l.to_text())) {
                    (false, Some(s)) => format!("{}", s / 60.0),
                    _ => DEFAULT_MAX_INACTIVITY_TIME_LOCK.to_owned(),
                };
                r.set("MaxInactivityTimeLock", V::Str(t));
            } else {
                r.set("MaxInactivityTimeLock", V::Str(DEFAULT_MAX_INACTIVITY_TIME_LOCK.to_owned()));
                r.set("IsMaxInactivityTimeLockSet", V::Bool(false));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_spans_round_trip() {
        assert_eq!(span_seconds("00:20:00"), Some(1200.0));
        assert_eq!(span_seconds("30.00:00:00"), Some(2_592_000.0));
        assert_eq!(span_text(1200.0), "00:20:00");
        assert_eq!(span_text(30.0 * 86_400.0), "30.00:00:00");
        assert_eq!(span_text(1.5 * 86_400.0), "1.12:00:00");
        assert_eq!(span_seconds("x"), None);
    }
}
