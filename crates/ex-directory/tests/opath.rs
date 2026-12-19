//! The OPATH filter language of Exchange (`-Filter`, `-RecipientFilter`, `-RecipientPreviewFilter`): syntax, operators,
//! errors and the stored infix form. Error texts and infix strings were captured from Exchange Server 2019.

use ex_directory::opath::{Expr, Subject, Val, parse};
use ex_directory::props::RecipientSchema;
use std::collections::BTreeMap;

struct Obj(BTreeMap<&'static str, Vec<&'static str>>);

impl Subject for Obj {
    fn values(&self, prop: &str) -> Vec<Val> {
        self.0
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(prop))
            .map(|(_, v)| v.iter().map(|s| Val::text(*s)).collect())
            .unwrap_or_default()
    }
}

fn obj() -> Obj {
    Obj(BTreeMap::from([
        ("Department", vec!["Sales"]),
        ("Office", vec!["Oslo Central"]),
        ("Title", vec![]),
        ("EmailAddresses", vec!["a@x.com", "b@y.org"]),
        ("RecipientType", vec!["UserMailbox"]),
    ]))
}

fn m(q: &str) -> bool {
    parse(q, &RecipientSchema).unwrap().unwrap().matches(&obj())
}

fn err(q: &str) -> String {
    parse(q, &RecipientSchema).unwrap_err().message
}

#[test]
fn operators_are_case_insensitive_and_missing_values_follow_ldap() {
    assert!(m("Department -eq 'sales'"));
    assert!(m("DEPARTMENT -EQ 'SALES'"));
    assert!(!m("Department -eq 'Sale'"));
    assert!(m("Department -ne 'Support'"));
    assert!(!m("Department -ne 'Sales'"));
    assert!(m("Office -like 'oslo*'"));
    assert!(m("Office -like '*central'"));
    assert!(m("Office -notlike 'Bergen*'"));
    // -ne is the negation of -eq, so a missing value matches (LDAP semantics of Exchange's filters).
    assert!(m("Company -ne 'X'"));
    assert!(!m("Company -eq 'X'"));
    assert!(m("Company -eq $null"));
    assert!(m("Department -ne $null"));
    assert!(!m("Title -ne $null"));
    // Multi-valued properties match on any value.
    assert!(m("EmailAddresses -like '*@y.org'"));
    assert!(m("RecipientType -eq 'UserMailbox'"));
}

#[test]
fn not_binds_tighter_than_and_which_binds_tighter_than_or() {
    assert!(m(
        "Department -eq 'Support' -and Office -like 'Oslo*' -or Department -eq 'Sales'"
    ));
    assert!(!m(
        "Department -eq 'Support' -and (Office -like 'Oslo*' -or Department -eq 'Sales')"
    ));
    assert!(m("-not(Department -eq 'Support')"));
    assert!(m("-not Department -eq 'Support' -and Office -like 'Oslo*'"));
}

#[test]
fn stored_infix_form() {
    let infix = |q: &str| parse(q, &RecipientSchema).unwrap().unwrap().infix();
    assert_eq!(infix("Department -eq 'Sales'"), "Department -eq 'Sales'");
    assert_eq!(
        infix("Department -eq 'Sales' -and Office -eq 'Oslo'"),
        "((Department -eq 'Sales') -and (Office -eq 'Oslo'))"
    );
    assert_eq!(infix("Alias -like 'x*'"), "Alias -like 'x*'");
    assert_eq!(infix("Alias -ne $null"), "Alias -ne $null");
    assert_eq!(infix("Alias -eq $null"), "-not(Alias -ne $null)");
    assert_eq!(infix("-not(Name -like 'S*')"), "-not(Name -like 'S*')");
    let e = parse("Department -eq 'Sales'", &RecipientSchema)
        .unwrap()
        .unwrap();
    assert!(matches!(e, Expr::Cmp { .. }));
}

#[test]
fn errors_have_the_text_of_exchange() {
    assert_eq!(
        err("Department -match 'x'"),
        "\"-match\" is not a valid operator. For a list of supported operators see the command help.\n\"Department -match 'x'\" at position 22."
    );
    assert_eq!(
        err("Foo -eq 'x'"),
        "\"Foo\" is not a recognized filterable property. For a complete list of filterable properties see the command help.\n\"Foo -eq 'x'\" at position 1."
    );
    assert!(err("Department -eq").starts_with("Invalid filter syntax. For a description of the filter parameter syntax see the command help.\n"));
    assert!(err("(Department -eq 'x'").starts_with("Invalid filter syntax."));
    assert!(err("RecipientType -eq 'Bogus'").contains("The value \"Bogus\" could not be converted to type Microsoft.Exchange.Data.Directory.Recipient.RecipientType."));
    assert!(parse("", &RecipientSchema).unwrap().is_none());
}
