//! The `DDIUtil`, `StringExtension` and `ServerPickerService` functions of the connector DDI files (`ReceiveConnectors.xaml`,
//! `SendConnectors.xaml`).
//!
//! A `PSCredential` is the dictionary `{UserName, Password}` here (exmail has no .NET objects); a `SecureString` is its text.

use super::expr::ExprError;
use super::value::V;

fn arg_err<T>(m: &str) -> Result<T, ExprError> {
    Err(ExprError::Eval(m.to_owned()))
}

/// `Math.Round(bytes / 1048576.0)` (banker's rounding) of a size; the cmdlets give `36 MB (37,748,736 bytes)`, `unlimited` or bytes.
pub fn byte_quantified_size_to_mb_string(v: &V) -> V {
    let t = v.to_text();
    let t = t.trim();
    if t.eq_ignore_ascii_case("unlimited") {
        return V::Str("unlimited".into());
    }
    let bytes = super::helpers::unlimited_size_to_bytes_string(v);
    match bytes.parse::<u64>() {
        Ok(n) => V::Str(format!("{}", (n as f64 / 1_048_576.0).round_ties_even() as u64)),
        Err(_) => V::Null,
    }
}

/// `ulong.Parse(text) * 1024 * 1024` (`MBStringToByteQuantifiedSize`); a value that is no string is an `ArgumentException`.
pub fn mb_string_to_bytes(v: &V, unlimited_allowed: bool) -> Result<V, ExprError> {
    let V::Str(text) = v else { return arg_err("The argument should be string.") };
    if unlimited_allowed && text.trim().eq_ignore_ascii_case("unlimited") {
        return Ok(V::Str("Unlimited".into()));
    }
    // `ulong.Parse`: optional white space and sign `+`, digits
    let t = text.trim();
    let digits = t.strip_prefix('+').unwrap_or(t);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return arg_err("Input string was not in a correct format.");
    }
    let n: u64 = digits.parse().map_err(|_| ExprError::Eval("Value was either too large or too small for a UInt64.".into()))?;
    match n.checked_mul(1024 * 1024) {
        Some(b) => Ok(V::Str(b.to_string())),
        None => arg_err("Arithmetic operation resulted in an overflow."),
    }
}

/// `ServerPickerService.ExtractServerId`: the text before the first comma.
pub fn extract_server_id(v: &V) -> Result<V, ExprError> {
    match v {
        V::Null => arg_err("Object reference not set to an instance of an object."),
        v => Ok(V::Str(v.to_text().split(',').next().unwrap_or("").to_owned())),
    }
}

fn credential_part(v: &V, key: &str) -> V {
    match v {
        V::Obj(o) => V::Str(o.iter().find(|(k, _)| k == key).map(|(_, v)| v.to_text()).unwrap_or_default()),
        _ => V::Str(String::new()),
    }
}

/// `DDIUtil.RetractUsernameFromPSCredential`: the user name, empty for anything but a credential.
pub fn credential_user(v: &V) -> V {
    credential_part(v, "UserName")
}

/// `DDIUtil.RetractPlainPasswordFromPSCredential`.
pub fn credential_password(v: &V) -> V {
    credential_part(v, "Password")
}

/// `StringExtension.ToSecureString`: an empty password is a `FaultException` (`Strings.PasswordNotSetError`).
pub fn to_secure_string(v: &V, password_not_set: &str) -> Result<V, ExprError> {
    match v {
        V::Null => Err(ExprError::Fault(password_not_set.to_owned())),
        v if v.to_text().is_empty() => Err(ExprError::Fault(password_not_set.to_owned())),
        v => Ok(V::Str(v.to_text())),
    }
}

/// `StringExtension.ToPSCredential`: an empty user name is a `FaultException` (`Strings.UserNameNotSetError`).
pub fn to_ps_credential(user: &V, password: &V, user_not_set: &str) -> Result<V, ExprError> {
    if user.to_text().is_empty() {
        return Err(ExprError::Fault(user_not_set.to_owned()));
    }
    Ok(V::Obj(vec![("UserName".to_owned(), V::Str(user.to_text())), ("Password".to_owned(), V::Str(password.to_text()))]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(byte_quantified_size_to_mb_string(&V::Str("36 MB (37,748,736 bytes)".into())), V::Str("36".into()));
        assert_eq!(byte_quantified_size_to_mb_string(&V::Str("unlimited".into())), V::Str("unlimited".into()));
        // 1.5 MB rounds to even: 2; 2.5 MB: 2
        assert_eq!(byte_quantified_size_to_mb_string(&V::Str("1572864".into())), V::Str("2".into()));
        assert_eq!(byte_quantified_size_to_mb_string(&V::Str("2621440".into())), V::Str("2".into()));
        assert_eq!(byte_quantified_size_to_mb_string(&V::Null), V::Null);
        assert_eq!(mb_string_to_bytes(&V::Str("36".into()), false).unwrap(), V::Str("37748736".into()));
        assert_eq!(mb_string_to_bytes(&V::Str(" Unlimited ".into()), true).unwrap(), V::Str("Unlimited".into()));
        assert!(mb_string_to_bytes(&V::Str("Unlimited".into()), false).is_err());
        assert!(mb_string_to_bytes(&V::Int(3), false).is_err());
        assert!(mb_string_to_bytes(&V::Str("18446744073709551615".into()), false).is_err());
    }

    #[test]
    fn server_ids_and_credentials() {
        assert_eq!(extract_server_id(&V::Str("a.b,Mixed".into())).unwrap(), V::Str("a.b".into()));
        assert!(extract_server_id(&V::Null).is_err());
        let c = to_ps_credential(&V::Str("u".into()), &to_secure_string(&V::Str("p".into()), "x").unwrap(), "y").unwrap();
        assert_eq!(credential_user(&c), V::Str("u".into()));
        assert_eq!(credential_password(&c), V::Str("p".into()));
        assert_eq!(credential_user(&V::Str("System.Management.Automation.PSCredential".into())), V::Str(String::new()));
        assert!(matches!(to_secure_string(&V::Str(String::new()), "no password"), Err(ExprError::Fault(m)) if m == "no password"));
    }
}
