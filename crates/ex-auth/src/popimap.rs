//! Login names of the POP3 and IMAP4 front ends: the forms Exchange accepts and the delegate mailbox they can select.

use crate::{AuthError, Credentials, normalize_login};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use ex_directory::Directory;
use ex_store::{Account, Store};

/// A POP3/IMAP4 login name split into the account that authenticates and the mailbox to open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PopImapLogin {
    /// The authenticating account in a form [`normalize_login`] accepts (`user@domain`, `DOMAIN\user`, `user`).
    pub user: String,
    /// The mailbox to open instead of the user's own: a UPN when it contains `@`, otherwise an alias.
    pub mailbox: Option<String>,
}

/// Splits a login name the way the Exchange POP3/IMAP4 front end does: backslashes become slashes, then
/// `user`, `user@domain`, `domain/user`, `user@domain/mailbox` and `domain/user/mailbox` are the valid forms.
/// `None` for every other shape, which fails the logon.
pub fn parse_pop_imap_login(name: &str) -> Option<PopImapLogin> {
    let name = name.replace('\\', "/");
    let len = name.len();
    let at = name.find('@');
    let mut slash = name.find('/');
    let mut slash2 = match slash {
        Some(n) if n + 1 < len => name[n + 1..].find('/').map(|p| p + n + 1),
        _ => None,
    };
    if let Some(a) = at.filter(|&a| a > 0) {
        // domain/user@domain/mailbox is not supported.
        if slash.is_none_or(|n| n < a) && slash2.is_some_and(|n2| a < n2) {
            return None;
        }
        // user@domain/mailbox: the first slash ends the user.
        if slash.is_some_and(|n| n > a) {
            slash2 = slash;
            slash = Some(0);
        }
    }
    let end = slash2.unwrap_or(len);
    let (domain, user) = match slash {
        Some(n) if n > 0 => (Some(&name[..n]), &name[n + 1..end]),
        _ => (None, &name[..end]),
    };
    let mailbox = if end < len {
        let m = &name[end + 1..];
        if m.is_empty() {
            return None;
        }
        Some(m.to_owned())
    } else {
        None
    };
    if user.is_empty() {
        return None;
    }
    let user = match domain {
        Some(d) if !user.contains('@') => format!("{d}\\{user}"),
        _ => user.to_owned(),
    };
    Some(PopImapLogin { user, mailbox })
}

impl Credentials {
    /// Parses a SASL PLAIN message of the POP3/IMAP4 front end: the authorization identity, when it differs from
    /// the authentication identity, names the mailbox to open (it needs FullAccess, see [`open_delegate`]).
    pub fn from_sasl_plain_delegate(b64: &str) -> Result<(Self, Option<String>), AuthError> {
        let raw = B64.decode(b64.trim()).map_err(|_| AuthError::Malformed)?;
        let mut parts = raw.split(|&b| b == 0);
        let (Some(authz), Some(user), Some(pass), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(AuthError::Malformed);
        };
        let s = |b: &[u8]| String::from_utf8(b.to_vec()).map_err(|_| AuthError::Malformed);
        let (authz, user) = (s(authz)?, s(user)?);
        let mailbox = (!authz.is_empty() && !authz.eq_ignore_ascii_case(&user)).then_some(authz);
        Ok((
            Self {
                username: user,
                password: s(pass)?,
            },
            mailbox,
        ))
    }
}

/// Finds the mailbox a logged-in user asked for (`mailbox` is a UPN when it contains `@`, otherwise an alias) and
/// checks that the user may open it: the owner, or someone with FullAccess. Any failure is a failed logon.
pub async fn open_delegate(
    dir: &Directory,
    store: &Store,
    user: &Account,
    mailbox: &str,
    default_domain: Option<&str>,
) -> Result<Account, AuthError> {
    let address = if mailbox.contains('@') {
        mailbox.to_owned()
    } else {
        normalize_login(mailbox, default_domain).ok_or(AuthError::BadCredentials)?
    };
    let target = store
        .account_by_address(&address)
        .await?
        .ok_or(AuthError::BadCredentials)?;
    let access = dir
        .mailbox_access(user.id, target.id)
        .await
        .map_err(|e| match e {
            ex_directory::Error::Store(e) => AuthError::Store(e),
        })?;
    if access.owner || access.full_access {
        Ok(target)
    } else {
        tracing::info!(user = %user.primary_address, mailbox = %target.primary_address, "mailbox not opened: no FullAccess");
        Err(AuthError::BadCredentials)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> Option<(String, Option<String>)> {
        parse_pop_imap_login(s).map(|l| (l.user, l.mailbox))
    }
    fn some(u: &str, m: Option<&str>) -> Option<(String, Option<String>)> {
        Some((u.to_owned(), m.map(str::to_owned)))
    }

    #[test]
    fn login_name_forms() {
        assert_eq!(p("bob"), some("bob", None));
        assert_eq!(p("bob@example.com"), some("bob@example.com", None));
        assert_eq!(p("EXAMPLE\\bob"), some("EXAMPLE\\bob", None));
        assert_eq!(p("EXAMPLE/bob"), some("EXAMPLE\\bob", None));
        assert_eq!(
            p("bob@example.com/help"),
            some("bob@example.com", Some("help"))
        );
        assert_eq!(
            p("bob@example.com/help@example.com"),
            some("bob@example.com", Some("help@example.com"))
        );
        assert_eq!(p("EXAMPLE/bob/help"), some("EXAMPLE\\bob", Some("help")));
        assert_eq!(p("EXAMPLE\\bob\\help"), some("EXAMPLE\\bob", Some("help")));
        // Not supported: a domain, a UPN and a mailbox together; an empty mailbox; an empty user.
        assert_eq!(p("EXAMPLE/bob@example.com/help"), None);
        assert_eq!(p("EXAMPLE/bob/"), None);
        assert_eq!(p("bob@example.com/"), None);
        assert_eq!(p("EXAMPLE/"), None);
        assert_eq!(p(""), None);
    }

    #[test]
    fn sasl_plain_authzid_selects_the_mailbox() {
        let (c, m) = Credentials::from_sasl_plain_delegate(
            &B64.encode("help@example.com\0bob@example.com\0pw"),
        )
        .unwrap();
        assert_eq!(
            (c.username.as_str(), m.as_deref()),
            ("bob@example.com", Some("help@example.com"))
        );
        let (_, m) = Credentials::from_sasl_plain_delegate(
            &B64.encode("BOB@example.com\0bob@example.com\0pw"),
        )
        .unwrap();
        assert_eq!(m, None, "the same identity twice is no delegation");
        let (_, m) =
            Credentials::from_sasl_plain_delegate(&B64.encode("\0bob@example.com\0pw")).unwrap();
        assert_eq!(m, None);
    }
}
