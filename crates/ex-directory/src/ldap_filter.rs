//! The LDAP form of a recipient filter (`LdapRecipientFilter` of a dynamic distribution group).
//!
//! Exchange keeps the filter of a dynamic group as a `QueryFilter` and shows it twice: as OPATH (`RecipientFilter`) and as the
//! LDAP search filter the directory is asked (`LdapRecipientFilter`, `LdapFilterBuilder`). The property to attribute table and the
//! clause of every recipient type were read from the lab (Exchange SE 15.2.2562.57, 2026-12-22: one custom filter per property and type,
//! `Get-DynamicDistributionGroup | fl LdapRecipientFilter`). A filter with a property or a type this table does not know has no LDAP
//! form here (`None`: the property shows empty).

use crate::opath::{Cmp, Expr, Match, Val};

enum L {
    Leaf(String),
    And(Vec<L>),
    Or(Vec<L>),
    Not(Box<L>),
}

fn leaf(s: impl Into<String>) -> L {
    L::Leaf(s.into())
}

fn text_attr(prop: &str) -> Option<String> {
    let p = prop.to_ascii_lowercase();
    if let Some(n) = p.strip_prefix("extensioncustomattribute") {
        return Some(format!("msExchExtensionCustomAttribute{}", n.parse::<u8>().ok().filter(|n| (1..=5).contains(n))?));
    }
    if let Some(n) = p.strip_prefix("customattribute") {
        return Some(format!("extensionAttribute{}", n.parse::<u8>().ok().filter(|n| (1..=15).contains(n))?));
    }
    Some(
        match p.as_str() {
            "alias" => "mailNickname",
            "name" => "name",
            "displayname" => "displayName",
            "emailaddresses" => "proxyAddresses",
            "externalemailaddress" => "targetAddress",
            "firstname" => "givenName",
            "lastname" => "sn",
            "initials" => "initials",
            "department" => "department",
            "company" => "company",
            "office" => "physicalDeliveryOfficeName",
            "title" => "title",
            "phone" => "telephoneNumber",
            "mobilephone" => "mobile",
            "fax" => "facsimileTelephoneNumber",
            "homephone" => "homePhone",
            "city" => "l",
            "stateorprovince" => "st",
            "postalcode" => "postalCode",
            "streetaddress" => "streetAddress",
            "notes" => "info",
            "resourcecustom" | "resourcesearchproperties" => "msExchResourceSearchProperties",
            "resourcemetadata" => "msExchResourceMetaData",
            "objectclass" => "objectClass",
            "userprincipalname" => "userPrincipalName",
            "samaccountname" => "SamAccountName",
            "resourcecapacity" => "msExchResourceCapacity",
            _ => return None,
        }
        .to_owned(),
    )
}

/// RFC 4515 value escaping as the lab shows it (`a*b` is `a\2ab`).
fn escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '*' => o.push_str("\\2a"),
            '(' => o.push_str("\\28"),
            ')' => o.push_str("\\29"),
            '\\' => o.push_str("\\5c"),
            '\0' => o.push_str("\\00"),
            c => o.push(c),
        }
    }
    o
}

fn user() -> L {
    L::Not(Box::new(L::Not(Box::new(leaf("objectClass=user")))))
}

/// The clause of one `RecipientType` value.
fn recipient_type(t: &str) -> Option<L> {
    let nick = || leaf("mailNickname=*");
    let no_nick = || L::Not(Box::new(leaf("mailNickname=*")));
    let group = |extra: Vec<L>| {
        let mut v = vec![leaf("objectCategory=group")];
        v.extend(extra);
        v.push(nick());
        L::And(v)
    };
    Some(match t.to_ascii_lowercase().as_str() {
        "user" => L::And(vec![user(), leaf("objectCategory=person"), no_nick()]),
        "usermailbox" => L::And(vec![user(), leaf("objectCategory=person"), nick(), leaf("msExchHomeServerName=*")]),
        "mailuser" => L::And(vec![user(), leaf("objectCategory=person"), nick(), L::Not(Box::new(leaf("msExchHomeServerName=*")))]),
        "contact" => L::And(vec![leaf("objectClass=contact"), no_nick()]),
        "mailcontact" => L::And(vec![leaf("objectClass=contact"), nick()]),
        "group" => L::And(vec![leaf("objectCategory=group"), no_nick()]),
        "mailuniversaldistributiongroup" => group(vec![leaf("groupType:1.2.840.113556.1.4.804:=8"), L::Not(Box::new(leaf("groupType:1.2.840.113556.1.4.804:=2147483648")))]),
        "mailuniversalsecuritygroup" => group(vec![leaf("groupType:1.2.840.113556.1.4.803:=2147483656")]),
        "mailnonuniversalgroup" => group(vec![L::Not(Box::new(leaf("groupType:1.2.840.113556.1.4.804:=8")))]),
        "dynamicdistributiongroup" => L::And(vec![leaf("objectCategory=msExchDynamicDistributionList"), nick()]),
        "publicfolder" => L::And(vec![leaf("objectCategory=publicFolder"), nick()]),
        "publicdatabase" => L::And(vec![leaf("objectCategory=msExchPublicMdb"), nick()]),
        "systemattendantmailbox" => L::And(vec![leaf("objectCategory=exchangeAdminService"), nick()]),
        "systemmailbox" => L::And(vec![
            nick(),
            leaf("msExchHomeServerName=*"),
            L::Or(vec![leaf("objectCategory=msExchSystemMailbox"), L::And(vec![user(), leaf("objectCategory=person"), leaf("name=SystemMailbox{*")])]),
        ]),
        "microsoftexchange" => L::And(vec![leaf("objectCategory=msExchExchangeServerRecipient"), nick()]),
        "computer" => L::And(vec![leaf("objectClass=computer"), leaf("objectCategory=computer")]),
        _ => return None,
    })
}

/// The clause of one `RecipientTypeDetails` value (the type clause plus the details attribute).
fn recipient_type_details(t: &str) -> Option<L> {
    let n = crate::recipient_type::details_value(t)?;
    let base = |kind: &str, extra: L| -> Option<L> {
        let L::And(mut v) = recipient_type(kind)? else { return None };
        v.push(extra);
        Some(L::And(v))
    };
    match t.to_ascii_lowercase().as_str() {
        "usermailbox" | "linkedmailbox" | "sharedmailbox" | "roommailbox" | "equipmentmailbox" => base("UserMailbox", leaf(format!("msExchRecipientTypeDetails={n}"))),
        "mailcontact" => base("MailContact", L::Or(vec![L::Not(Box::new(leaf("msExchRecipientTypeDetails=*"))), leaf("msExchRecipientTypeDetails=64")])),
        "mailuser" => base(
            "MailUser",
            L::Or(vec![leaf("msExchRecipientTypeDetails=128"), leaf("msExchRecipientTypeDetails=16"), L::Not(Box::new(leaf("msExchRecipientTypeDetails=*")))]),
        ),
        "mailuniversaldistributiongroup" => base(
            "MailUniversalDistributionGroup",
            L::Or(vec![L::Not(Box::new(leaf("msExchRecipientTypeDetails=*"))), leaf("msExchRecipientTypeDetails=256")]),
        ),
        _ => None,
    }
}

fn cmp(prop: &str, op: Cmp, v: &Val) -> Option<L> {
    match (prop, v) {
        ("RecipientType", Val::Text(t)) if op == Cmp::Eq => recipient_type(t),
        ("RecipientTypeDetails", Val::Text(t)) if op == Cmp::Eq => recipient_type_details(t),
        ("RecipientTypeDetailsValue", Val::Text(t)) if op == Cmp::Eq => Some(leaf(format!("msExchRecipientTypeDetails={}", crate::recipient_type::details_value(t)?))),
        ("HiddenFromAddressListsEnabled", Val::Bool(b)) if op == Cmp::Eq => {
            let l = leaf("msExchHideFromAddressLists=TRUE");
            Some(if *b { l } else { L::Not(Box::new(l)) })
        }
        ("EmailAddressPolicyEnabled", Val::Bool(true)) if op == Cmp::Eq => {
            let g = "{26491cfc-9e50-4857-861b-0cb8df22b5d7}";
            Some(L::And(vec![L::Not(Box::new(leaf(format!("msExchPoliciesExcluded={g}")))), leaf(format!("msExchPoliciesIncluded=*{g}*"))]))
        }
        ("UMEnabled", Val::Bool(true)) if op == Cmp::Eq => Some(leaf("msExchUMEnabledFlags:1.2.840.113556.1.4.803:=1")),
        ("Guid" | "ExchangeGuid" | "ArchiveGuid", Val::Text(g)) if op == Cmp::Eq => {
            let a = match prop {
                "Guid" => "objectGuid",
                "ExchangeGuid" => "msExchMailboxGuid",
                _ => "msExchArchiveGUID",
            };
            let bytes = uuid::Uuid::parse_str(g).ok()?.to_bytes_le();
            Some(leaf(format!("{a}={}", bytes.iter().map(|b| format!("\\{b:02x}")).collect::<String>())))
        }
        ("MemberOfGroup", Val::Text(dn)) if op == Cmp::Eq => Some(leaf(format!("memberOf={dn}"))),
        (p, Val::Int(n)) => {
            let a = text_attr(p)?;
            let eq = || leaf(format!("{a}={n}"));
            Some(match op {
                Cmp::Eq => eq(),
                Cmp::Ge => leaf(format!("{a}>={n}")),
                Cmp::Le => leaf(format!("{a}<={n}")),
                Cmp::Gt => L::And(vec![leaf(format!("{a}>={n}")), L::Not(Box::new(eq()))]),
                Cmp::Lt => L::And(vec![leaf(format!("{a}<={n}")), L::Not(Box::new(eq()))]),
            })
        }
        (p, Val::Text(t)) if op == Cmp::Eq => Some(leaf(format!("{}={}", text_attr(p)?, escape(t)))),
        _ => None,
    }
}

fn node(e: &Expr) -> Option<L> {
    Some(match e {
        Expr::And(v) => L::And(v.iter().map(node).collect::<Option<_>>()?),
        Expr::Or(v) => L::Or(v.iter().map(node).collect::<Option<_>>()?),
        Expr::Not(x) => L::Not(Box::new(node(x)?)),
        Expr::Exists(p) => leaf(format!("{}=*", text_attr(p)?)),
        Expr::Cmp { prop, op, value } => cmp(prop, *op, value)?,
        Expr::Text { prop, mode, text } => {
            let t = escape(text);
            let v = match mode {
                Match::Full => t,
                Match::Prefix => format!("{t}*"),
                Match::Suffix => format!("*{t}"),
                Match::Sub => format!("*{t}*"),
            };
            leaf(format!("{}={v}", text_attr(prop)?))
        }
    })
}

fn render(l: &L, out: &mut String) {
    match l {
        L::Leaf(s) => {
            out.push('(');
            out.push_str(s);
            out.push(')');
        }
        L::Not(x) => {
            out.push_str("(!");
            render(x, out);
            out.push(')');
        }
        L::And(v) | L::Or(v) => {
            let and = matches!(l, L::And(_));
            // `LdapFilterBuilder` flattens a composite of the same kind into its parent.
            let mut flat: Vec<&L> = Vec::new();
            fn walk<'a>(l: &'a L, and: bool, flat: &mut Vec<&'a L>) {
                match l {
                    L::And(v) if and => v.iter().for_each(|c| walk(c, and, flat)),
                    L::Or(v) if !and => v.iter().for_each(|c| walk(c, and, flat)),
                    other => flat.push(other),
                }
            }
            v.iter().for_each(|c| walk(c, and, &mut flat));
            if flat.len() == 1 {
                render(flat[0], out);
                return;
            }
            out.push_str(if and { "(&" } else { "(|" });
            flat.iter().for_each(|c| render(c, out));
            out.push(')');
        }
    }
}

/// The LDAP filter of `e`; `None` when it uses a property or a recipient type without a known LDAP form.
pub fn ldap_filter(e: &Expr) -> Option<String> {
    let l = node(e)?;
    let mut s = String::new();
    render(&l, &mut s);
    Some(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::props::RecipientSchema;

    fn f(q: &str) -> String {
        ldap_filter(&crate::opath::parse(q, &RecipientSchema).unwrap().unwrap()).unwrap()
    }

    // Lab (Exchange SE 15.2.2562.57, 2026-12-22).
    #[test]
    fn lab_forms() {
        assert_eq!(f("Alias -eq 'x'"), "(mailNickname=x)");
        assert_eq!(f("Alias -ne $null"), "(mailNickname=*)");
        assert_eq!(f("Alias -eq $null"), "(!(mailNickname=*))");
        assert_eq!(f("Alias -like 'a*'"), "(mailNickname=a*)");
        assert_eq!(f("Alias -eq 'a*b'"), "(mailNickname=a\\2ab)");
        assert_eq!(f("Alias -eq 'x' -or Alias -eq 'y'"), "(|(mailNickname=x)(mailNickname=y))");
        assert_eq!(f("(Alias -eq 'x' -and Name -eq 'y') -or Department -eq 'z'"), "(|(&(mailNickname=x)(name=y))(department=z))");
        assert_eq!(f("ResourceCapacity -gt 3"), "(&(msExchResourceCapacity>=3)(!(msExchResourceCapacity=3)))");
        assert_eq!(f("RecipientType -eq 'MailContact'"), "(&(objectClass=contact)(mailNickname=*))");
        assert_eq!(f("RecipientType -ne 'UserMailbox'"), "(!(&(!(!(objectClass=user)))(objectCategory=person)(mailNickname=*)(msExchHomeServerName=*)))");
        assert_eq!(
            f("RecipientTypeDetails -eq 'MailContact'"),
            "(&(objectClass=contact)(mailNickname=*)(|(!(msExchRecipientTypeDetails=*))(msExchRecipientTypeDetails=64)))"
        );
        assert_eq!(f("CustomAttribute15 -eq 'x'"), "(extensionAttribute15=x)");
        assert!(ldap_filter(&crate::opath::parse("PrimarySmtpAddress -eq 'x@y.z'", &RecipientSchema).unwrap().unwrap()).is_none());
    }
}
