//! The mailbox list: a CSV (source address -> target address, display name, aliases) and password files.

use crate::migrate::MailboxSpec;
use anyhow::{Result, anyhow};

/// Parses the users CSV. Columns (by header name, any order): `source`, `target`, `display_name`, `aliases`
/// (separated by `;`), `source_user`, `source_password`. Without a header line the order is
/// `source,target,display_name,aliases`. Lines starting with `#` and empty lines are ignored.
pub fn parse_users_csv(text: &str) -> Result<Vec<MailboxSpec>> {
    let mut rdr = csv::ReaderBuilder::new().has_headers(false).flexible(true).comment(Some(b'#')).trim(csv::Trim::All).from_reader(text.as_bytes());
    let mut rows: Vec<Vec<String>> = Vec::new();
    for rec in rdr.records() {
        let rec = rec.map_err(|e| anyhow!("users CSV: {e}"))?;
        let row: Vec<String> = rec.iter().map(str::to_owned).collect();
        if row.iter().all(String::is_empty) {
            continue;
        }
        rows.push(row);
    }
    let header: Option<Vec<String>> = match rows.first() {
        Some(first) if !first.iter().any(|c| c.contains('@')) => Some(rows.remove(0).into_iter().map(|c| c.to_ascii_lowercase().replace([' ', '-'], "_")).collect()),
        _ => None,
    };
    let col = |names: &[&str], default: Option<usize>| -> Option<usize> {
        match &header {
            Some(h) => h.iter().position(|c| names.contains(&c.as_str())),
            None => default,
        }
    };
    let c_src = col(&["source", "source_address", "source_smtp", "email", "address", "mailbox"], Some(0)).ok_or_else(|| anyhow!("users CSV: no `source` column"))?;
    let c_tgt = col(&["target", "target_address", "target_smtp"], Some(1));
    let c_name = col(&["display_name", "displayname", "name"], Some(2));
    let c_alias = col(&["aliases", "alias", "proxy_addresses"], Some(3));
    let c_user = col(&["source_user", "source_login"], None);
    let c_pw = col(&["source_password"], None);
    let mut out = Vec::new();
    for row in rows {
        let get = |i: Option<usize>| i.and_then(|i| row.get(i)).map(|s| s.trim()).filter(|s| !s.is_empty()).map(str::to_owned);
        let source = get(Some(c_src)).ok_or_else(|| anyhow!("users CSV: row without a source address: {row:?}"))?;
        if !source.contains('@') {
            return Err(anyhow!("users CSV: `{source}` is not an e-mail address"));
        }
        out.push(MailboxSpec {
            target: get(c_tgt).unwrap_or_else(|| source.clone()),
            source,
            display_name: get(c_name),
            aliases: get(c_alias).map(|a| a.split([';', ' ', ',']).filter(|s| s.contains('@')).map(str::to_owned).collect()).unwrap_or_default(),
            password: None,
            source_user: get(c_user),
            source_password: get(c_pw),
        });
    }
    Ok(out)
}

/// `--mailbox source[=target]`.
pub fn parse_mailbox_arg(s: &str) -> Result<MailboxSpec> {
    let (source, target) = s.split_once('=').map_or((s, s), |(a, b)| (a, b));
    if !source.contains('@') || !target.contains('@') {
        return Err(anyhow!("`{s}`: expected an address like user@example.com or source@old.example=target@new.example"));
    }
    Ok(MailboxSpec { source: source.trim().to_owned(), target: target.trim().to_owned(), ..Default::default() })
}

/// Password file: one `address<TAB>password` (or `address:password`... no: tab only, passwords may contain anything else) per line.
pub fn parse_password_file(text: &str) -> Result<Vec<(String, String)>> {
    let mut out = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.trim_end_matches('\r');
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let (a, p) = line.split_once('\t').ok_or_else(|| anyhow!("password file line {}: expected `address<TAB>password`", n + 1))?;
        out.push((a.trim().to_owned(), p.to_owned()));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_with_header_and_aliases() {
        let u = parse_users_csv("# users\nsource,target,display_name,aliases\nalice@old.test,alice@new.test,Alice A,a@old.test; ali@new.test\nbob@old.test,,,\n").unwrap();
        assert_eq!(u.len(), 2);
        assert_eq!((u[0].source.as_str(), u[0].target.as_str(), u[0].display_name.as_deref()), ("alice@old.test", "alice@new.test", Some("Alice A")));
        assert_eq!(u[0].aliases, vec!["a@old.test", "ali@new.test"]);
        assert_eq!(u[1].target, "bob@old.test");
        assert!(u[1].display_name.is_none());
    }

    #[test]
    fn csv_without_header_and_per_user_credentials() {
        let u = parse_users_csv("alice@x.test,alice@y.test,Alice\n").unwrap();
        assert_eq!(u[0].target, "alice@y.test");
        let u = parse_users_csv("source,source_user,source_password\nalice@x.test,CONTOSO\\alice,pw\n").unwrap();
        assert_eq!((u[0].source_user.as_deref(), u[0].source_password.as_deref()), (Some("CONTOSO\\alice"), Some("pw")));
        assert_eq!(u[0].target, "alice@x.test");
        assert!(parse_users_csv("source\nnot-an-address\n").is_err());
    }

    #[test]
    fn arguments_and_passwords() {
        let m = parse_mailbox_arg("a@x.test=b@y.test").unwrap();
        assert_eq!((m.source.as_str(), m.target.as_str()), ("a@x.test", "b@y.test"));
        assert_eq!(parse_mailbox_arg("a@x.test").unwrap().target, "a@x.test");
        assert!(parse_mailbox_arg("alice").is_err());
        let p = parse_password_file("# c\na@x.test\tp w:d\n\n").unwrap();
        assert_eq!(p, vec![("a@x.test".to_owned(), "p w:d".to_owned())]);
        assert!(parse_password_file("a@x.test p").is_err());
    }
}
