//! `Get-ActiveSyncDeviceClass`: the device families and models that have synchronized with the organization
//! (analysis/122-ecp-device-classes-trace.md).
//!
//! Exchange keeps one `msExchActiveSyncDevice` object per (type, model) in the configuration partition, written by the
//! protocol front ends (`Command` / `DeviceClassCache.Add`). exmail derives them from the partnerships it holds, so a class
//! goes away with its last partnership; Exchange removes it later, in its own cleanup.

use super::args::Bound;
use super::fmt::{Cell, Obj};
use super::{Ctx, Error, Out, lookup, mobile};
use crate::opath::{self, Kind, Schema, Subject, Val};
use chrono::{DateTime, Local, Utc};

struct Class {
    device_type: String,
    device_model: String,
    last_update: Option<DateTime<Utc>>,
}

impl Class {
    fn name(&self) -> String {
        format!("{}\u{a7}{}", self.device_type, self.device_model)
    }

    fn guid(&self) -> String {
        uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_OID, format!("msExchActiveSyncDevice:{}", self.name().to_lowercase()).as_bytes()).to_string()
    }
}

/// The classes in the order their first partnership was made (the directory lists them as they were created).
async fn classes(ctx: &Ctx<'_>) -> Result<Vec<Class>, Error> {
    let mut out: Vec<Class> = Vec::new();
    let mut index = std::collections::HashMap::new();
    for (_, d) in mobile::all_devices(ctx).await? {
        let model = d.model.clone().unwrap_or_default();
        if d.device_type.is_empty() || d.device_type.chars().count() > 32 || model.is_empty() {
            continue;
        }
        let seen = [d.first_sync, d.last_sync_attempt, d.last_sync_success].into_iter().flatten().max();
        let at = *index.entry((d.device_type.to_lowercase(), model.to_lowercase())).or_insert_with(|| {
            out.push(Class { device_type: d.device_type.clone(), device_model: model.clone(), last_update: None });
            out.len() - 1
        });
        out[at].last_update = out[at].last_update.max(seen);
    }
    Ok(out)
}

const PROPS: &[&str] = &["DeviceType", "DeviceModel", "LastUpdateTime", "Name"];

struct ClassSchema;
impl Schema for ClassSchema {
    fn lookup(&self, name: &str) -> Option<(&'static str, Kind)> {
        let name = name.trim();
        PROPS.iter().find(|p| p.eq_ignore_ascii_case(name)).map(|p| (*p, Kind::Text))
    }
}

struct ClassSubject<'a>(&'a Obj);
impl Subject for ClassSubject<'_> {
    fn values(&self, prop: &str) -> Vec<Val> {
        match self.0.get(prop) {
            Some(Cell::Empty) | None => Vec::new(),
            Some(c) => vec![Val::text(c.render())],
        }
    }
}

fn when(d: Option<DateTime<Utc>>) -> Cell {
    d.map_or(Cell::Empty, |d| Cell::text(d.with_timezone(&Local).format("%-m/%-d/%Y %-I:%M:%S %p").to_string()))
}

pub(crate) async fn get_class(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let filter = match b.str("Filter") {
        Some(q) => opath::parse(q, &ClassSchema).map_err(|e| {
            Error::new(format!("Cannot bind parameter 'Filter' to the target. Exception setting \"Filter\": \"{}\"", e.message)).with_param("Filter")
        })?,
        None => None,
    };
    let sort = match b.str("SortBy") {
        Some(spec) => {
            let (prop, desc) = match spec.rsplit_once(':') {
                Some((p, d)) if d.eq_ignore_ascii_case("descending") => (p, true),
                Some((p, d)) if d.eq_ignore_ascii_case("ascending") => (p, false),
                _ => (spec, false),
            };
            let Some(canon) = PROPS[..3].iter().find(|p| p.eq_ignore_ascii_case(prop.trim())) else {
                return Err(Error::new(format!("The property \"{prop}\" can't be used to sort the results.")).with_param("SortBy"));
            };
            Some((*canon, desc))
        }
        None => None,
    };
    let mut found = classes(ctx).await?;
    if let Some(ident) = b.str("Identity") {
        found.retain(|c| c.name().eq_ignore_ascii_case(ident) || c.guid().eq_ignore_ascii_case(ident));
        if found.is_empty() {
            return Err(lookup::miss_error(ctx, ident, lookup::Miss::Object));
        }
    }
    if let Some((prop, desc)) = sort {
        // the time sorts by its value, the texts without case
        match prop {
            "LastUpdateTime" => found.sort_by_key(|c| c.last_update),
            "DeviceType" => found.sort_by_key(|c| c.device_type.to_lowercase()),
            _ => found.sort_by_key(|c| c.device_model.to_lowercase()),
        }
        if desc {
            found.reverse();
        }
    }
    let mut objs: Vec<Obj> = found
        .iter()
        .map(|c| {
            Obj::new()
                .with("DeviceType", Cell::text(c.device_type.clone()))
                .with("DeviceModel", Cell::text(c.device_model.clone()))
                .with("LastUpdateTime", when(c.last_update))
                .with("Name", Cell::text(c.name()))
                .with("Identity", Cell::text(c.name()))
                .with("Guid", Cell::text(c.guid()))
                .with("IsValid", Cell::Bool(true))
        })
        .collect();
    if let Some(f) = &filter {
        objs.retain(|o| f.matches(&ClassSubject(o)));
    }
    Ok(Out::list(objs))
}
