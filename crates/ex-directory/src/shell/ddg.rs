//! Dynamic distribution group cmdlets: `-RecipientFilter` in OPATH, or the precanned conditions.

use super::args::Bound;
use super::common::*;
use super::fmt::{Cell, Obj};
use super::groups::{group_obj, set_group_common};
use super::lookup::{self, Many, Miss, Scope};
use super::mailbox::select;
use super::specs::CONDITIONAL;
use super::{Ctx, Error, Out};
use crate::opath::{Cmp, Expr, Match, Val, and_together};
use crate::snapshot::{Snapshot, Target};
use ex_store::{AccountKind, GroupUpdate, NewGroup, Source, attrs};
use std::collections::BTreeMap;

const DDG_VIEW: &[&str] = &["Name", "ManagedBy"];

/// The parts of a precanned filter, as stored.
type Precanned = BTreeMap<String, Vec<String>>;

fn eq(prop: &str, v: &str) -> Expr {
    Expr::Cmp {
        prop: prop.into(),
        op: Cmp::Eq,
        value: Val::text(v),
    }
}

fn ne_null(prop: &str) -> Expr {
    Expr::Exists(prop.into())
}

fn any_of(prop: &str, values: &[String]) -> Expr {
    let mut v: Vec<Expr> = values.iter().map(|x| eq(prop, x)).collect();
    if v.len() == 1 {
        v.remove(0)
    } else {
        Expr::Or(v)
    }
}

/// The filter of one `IncludedRecipients` value.
fn type_filter(kind: &str) -> Option<Expr> {
    Some(match kind {
        "AllRecipients" => ne_null("Alias"),
        "MailboxUsers" => eq("RecipientType", "UserMailbox"),
        "MailContacts" => eq("RecipientType", "MailContact"),
        "MailUsers" => eq("RecipientType", "MailUser"),
        "MailGroups" => Expr::Or(
            [
                "MailUniversalDistributionGroup",
                "MailUniversalSecurityGroup",
                "MailNonUniversalGroup",
                "DynamicDistributionGroup",
            ]
            .iter()
            .map(|t| eq("RecipientType", t))
            .collect(),
        ),
        "Resources" => Expr::And(vec![
            eq("RecipientType", "UserMailbox"),
            Expr::Text {
                prop: "ResourceMetaData".into(),
                mode: Match::Prefix,
                text: "ResourceType:".into(),
            },
            ne_null("ResourceSearchProperties"),
        ]),
        _ => return None,
    })
}

const ORDER: [&str; 5] = [
    "MailboxUsers",
    "MailContacts",
    "MailUsers",
    "MailGroups",
    "Resources",
];

/// The conditions of a precanned group, in the order Exchange builds them.
fn precanned_filter(p: &Precanned) -> Option<Expr> {
    let mut parts = Vec::new();
    let names: Vec<&str> = [
        "ConditionalDepartment",
        "ConditionalCompany",
        "ConditionalStateOrProvince",
    ]
    .into_iter()
    .chain(CONDITIONAL.iter().copied())
    .collect();
    for n in names {
        if let Some(vals) = p.get(n).filter(|v| !v.is_empty()) {
            let prop = match n {
                "ConditionalDepartment" => "Department",
                "ConditionalCompany" => "Company",
                "ConditionalStateOrProvince" => "StateOrProvince",
                other => &other["Conditional".len()..],
            };
            parts.push(any_of(prop, vals));
        }
    }
    let included = p.get("IncludedRecipients").cloned().unwrap_or_default();
    if included.iter().any(|i| i == "AllRecipients") {
        parts.extend(type_filter("AllRecipients"));
    } else {
        let kinds: Vec<Expr> = ORDER
            .iter()
            .filter(|k| included.iter().any(|i| i == *k))
            .filter_map(|k| type_filter(k))
            .collect();
        match kinds.len() {
            0 => {}
            1 => parts.extend(kinds),
            _ => parts.push(Expr::Or(kinds)),
        }
    }
    and_together(parts)
}

/// What Exchange appends to the filter of every dynamic distribution group: system mailboxes are never members.
fn exclusions() -> Vec<Expr> {
    let mut v = vec![
        Expr::Not(Box::new(Expr::Text {
            prop: "Name".into(),
            mode: Match::Prefix,
            text: "SystemMailbox{".into(),
        })),
        Expr::Not(Box::new(Expr::Text {
            prop: "Name".into(),
            mode: Match::Prefix,
            text: "CAS_{".into(),
        })),
    ];
    for d in [
        "MailboxPlan",
        "DiscoveryMailbox",
        "PublicFolderMailbox",
        "ArbitrationMailbox",
        "AuditLogMailbox",
        "AuxAuditLogMailbox",
        "SupervisoryReviewPolicyMailbox",
    ] {
        v.push(Expr::Not(Box::new(eq("RecipientTypeDetailsValue", d))));
    }
    v
}

/// The stored filter of a group with this core filter.
pub fn stored_filter(core: Option<Expr>) -> String {
    let mut parts: Vec<Expr> = core.into_iter().collect();
    parts.extend(exclusions());
    and_together(parts).map(|e| e.infix()).unwrap_or_default()
}

/// The stored filter of a precanned group (`IncludedRecipients` and the `Conditional*` values).
pub fn precanned_stored_filter(p: &Precanned) -> String {
    stored_filter(precanned_filter(p))
}

fn read_precanned(g: &ex_store::Group) -> Precanned {
    g.precanned
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_default()
}

/// Reads the precanned parameters that were given into `p`.
fn merge_precanned(p: &mut Precanned, b: &Bound) {
    if b.has("IncludedRecipients") {
        p.insert("IncludedRecipients".into(), b.list("IncludedRecipients"));
    }
    for n in [
        "ConditionalDepartment",
        "ConditionalCompany",
        "ConditionalStateOrProvince",
    ]
    .into_iter()
    .chain(CONDITIONAL.iter().copied())
    {
        if b.has(n) {
            p.insert(n.into(), b.list(n));
        }
    }
    p.retain(|_, v| !v.is_empty());
}

fn ddg_obj(ctx: &Ctx<'_>, snap: &Snapshot, id: i64) -> Option<Obj> {
    let mut o = group_obj(ctx, snap, id)?;
    o.props.retain(|(n, _)| {
        !matches!(
            *n,
            "GroupType" | "MembersName" | "MemberJoinRestriction" | "MemberDepartRestriction"
        )
    });
    let g = snap.group(id)?;
    let p = read_precanned(g);
    let included = ORDER
        .iter()
        .chain(["AllRecipients"].iter())
        .filter(|k| {
            p.get("IncludedRecipients")
                .is_some_and(|v| v.iter().any(|i| i == **k))
        })
        .copied()
        .collect::<Vec<_>>();
    o = o
        .with("RecipientFilter", Cell::opt(g.filter.as_deref()))
        .with("IncludedRecipients", Cell::text(included.join(", ")))
        .with(
            "ConditionalDepartment",
            Cell::multi(p.get("ConditionalDepartment").cloned().unwrap_or_default()),
        )
        .with(
            "ConditionalCompany",
            Cell::multi(p.get("ConditionalCompany").cloned().unwrap_or_default()),
        )
        .with(
            "ConditionalStateOrProvince",
            Cell::multi(
                p.get("ConditionalStateOrProvince")
                    .cloned()
                    .unwrap_or_default(),
            ),
        );
    for n in CONDITIONAL {
        o = o.with(n, Cell::multi(p.get(n).cloned().unwrap_or_default()));
    }
    Some(o)
}

fn one_ddg(ctx: &Ctx<'_>, snap: &Snapshot, ident: &str) -> Result<i64, Error> {
    match lookup::find_one(ctx, snap, ident, Scope::Ddg, Miss::Object, Many::Entries)? {
        Target::Group(id) => Ok(id),
        _ => Err(lookup::miss_error(ctx, ident, Miss::Object)),
    }
}

pub(crate) async fn new_ddg(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let name = b.str("Name").unwrap_or_default().to_owned();
    if lookup::name_taken(&snap, &name, None) {
        return Err(lookup::exists_error(ctx, &name));
    }
    let (filter, precanned) = if b.set == "Custom" {
        let core = parse_filter(
            "RecipientFilter",
            b.str("RecipientFilter").unwrap_or_default(),
        )?;
        (stored_filter(core), None)
    } else {
        let mut p = Precanned::new();
        merge_precanned(&mut p, &b);
        (
            precanned_stored_filter(&p),
            Some(serde_json::to_string(&p).map_err(|e| Error::new(e.to_string()))?),
        )
    };
    let alias = b
        .str("Alias")
        .map(str::to_owned)
        .unwrap_or_else(|| alias_of(&name));
    let address = match b.str("PrimarySmtpAddress") {
        Some(a) => {
            let a = check_smtp(a)?;
            if snap.resolve(&a).is_some() {
                return Err(lookup::address_taken_error(ctx, &snap, &a));
            }
            a
        }
        None => default_address(ctx, &snap, &alias),
    };
    let g = ctx
        .store
        .create_group(NewGroup {
            name: name.clone(),
            address: Some(address),
            display_name: b.str("DisplayName").unwrap_or(&name).to_owned(),
            filter: Some(filter),
            include_kinds: Some(vec![
                AccountKind::User,
                AccountKind::Shared,
                AccountKind::Room,
                AccountKind::Equipment,
            ]),
            precanned,
            internal_only: true,
            source: Source::Local,
            ..NewGroup::default()
        })
        .await?;
    let t = Target::Group(g.id);
    set_attr(ctx, t, attrs::NAME, Some(&name)).await?;
    set_attr(ctx, t, attrs::ALIAS, Some(&alias)).await?;
    let snap = ctx.snapshot().await?;
    Ok(Out::table(
        ddg_obj(ctx, &snap, g.id).into_iter().collect(),
        DDG_VIEW,
    ))
}

pub(crate) async fn set_ddg(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let id = one_ddg(ctx, &snap, b.str("Identity").unwrap_or_default())?;
    let g = snap
        .group(id)
        .ok_or_else(|| Error::new("group vanished"))?
        .clone();
    let mut update = GroupUpdate::default();
    if b.has("RecipientFilter") {
        let core = parse_filter(
            "RecipientFilter",
            b.str("RecipientFilter").unwrap_or_default(),
        )?;
        update.filter = Some(Some(stored_filter(core)));
        update.precanned = Some(None);
    } else {
        let mut p = read_precanned(&g);
        let before = p.clone();
        merge_precanned(&mut p, &b);
        if p != before {
            update.filter = Some(Some(precanned_stored_filter(&p)));
            update.precanned = Some(Some(
                serde_json::to_string(&p).map_err(|e| Error::new(e.to_string()))?,
            ));
        }
    }
    set_group_common(ctx, &snap, id, &b).await?;
    if update.filter.is_some() {
        ctx.store.update_group(id, update).await?;
    }
    Ok(Out::none())
}

pub(crate) async fn get_ddg(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let ts: Vec<Target> = if let Some(ident) = b.str("Identity") {
        vec![Target::Group(one_ddg(ctx, &snap, ident)?)]
    } else {
        select(ctx, &snap, &b, Scope::Ddg, "Filter")?
    };
    let size = result_size(&b, 1000);
    let ts = limit(ctx, ts, size);
    Ok(Out::table(
        ts.iter()
            .filter_map(|t| {
                if let Target::Group(id) = t {
                    ddg_obj(ctx, &snap, *id)
                } else {
                    None
                }
            })
            .collect(),
        DDG_VIEW,
    ))
}

pub(crate) async fn remove_ddg(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let id = one_ddg(ctx, &snap, b.str("Identity").unwrap_or_default())?;
    ctx.store.delete_group(id).await?;
    Ok(Out::none())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(items: &[(&str, &[&str])]) -> Precanned {
        items
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.iter().map(|s| (*s).to_owned()).collect()))
            .collect()
    }

    const TAIL: &str = " -and (-not(Name -like 'SystemMailbox{*')) -and (-not(Name -like 'CAS_{*')) -and (-not(RecipientTypeDetailsValue -eq 'MailboxPlan')) -and (-not(RecipientTypeDetailsValue -eq 'DiscoveryMailbox')) -and (-not(RecipientTypeDetailsValue -eq 'PublicFolderMailbox')) -and (-not(RecipientTypeDetailsValue -eq 'ArbitrationMailbox')) -and (-not(RecipientTypeDetailsValue -eq 'AuditLogMailbox')) -and (-not(RecipientTypeDetailsValue -eq 'AuxAuditLogMailbox')) -and (-not(RecipientTypeDetailsValue -eq 'SupervisoryReviewPolicyMailbox')))";

    // Strings observed on Exchange SE (`Get-DynamicDistributionGroup | fl RecipientFilter`).
    #[test]
    fn precanned_infix_matches_exchange() {
        let got = precanned_stored_filter(&p(&[
            ("IncludedRecipients", &["MailboxUsers"]),
            ("ConditionalDepartment", &["Sales", "Eng"]),
            ("ConditionalCompany", &["Contoso"]),
            ("ConditionalCustomAttribute1", &["x"]),
        ]));
        let want = format!(
            "((((((Department -eq 'Sales') -or (Department -eq 'Eng'))) -and (Company -eq 'Contoso') -and (CustomAttribute1 -eq 'x') -and (RecipientType -eq 'UserMailbox'))){TAIL}"
        );
        assert_eq!(got, want);
    }

    #[test]
    fn custom_infix_matches_exchange() {
        let core =
            crate::opath::parse("Department -eq 'Sales'", &crate::props::RecipientSchema).unwrap();
        assert_eq!(
            stored_filter(core),
            format!("((Department -eq 'Sales'){TAIL}")
        );
        let core = crate::opath::parse(
            "Department -eq 'Sales' -and -not(Alias -like 'x*')",
            &crate::props::RecipientSchema,
        )
        .unwrap();
        assert_eq!(
            stored_filter(core),
            format!("((((Department -eq 'Sales') -and (-not(Alias -like 'x*')))){TAIL}")
        );
    }
}
