//! The delete and archive tags a client puts on or reads from an item or folder: `item:PolicyTag`, `item:ArchiveTag`, the
//! same of a folder and the conversation action `SetRetentionPolicy`.

use crate::Ctx;
use crate::error::EwsError;
use crate::render::Shape;
use crate::ops::R;
use crate::xml::{Node, Out};
use ex_directory::mrm::{self, AssignError};
use uuid::Uuid;

impl From<AssignError> for EwsError {
    fn from(e: AssignError) -> Self {
        match e {
            AssignError::UnknownTag => EwsError::new("ErrorInvalidRetentionTagNone"),
            AssignError::Invisible => EwsError::new("ErrorInvalidRetentionTagInvisible"),
            AssignError::TypeMismatch => EwsError::new("ErrorInvalidRetentionTagTypeMismatch"),
            AssignError::Store(e) => e.into(),
        }
    }
}

/// The tag of a `PolicyTag` element (`<t:PolicyTag IsExplicit="true">guid</t:PolicyTag>`); `None` for a value that is no
/// GUID or the empty one, which Exchange ignores without an error.
pub fn explicit_tag(n: &Node) -> R<Option<Uuid>> {
    if !n.attr("IsExplicit").is_some_and(|v| matches!(v.trim(), "true" | "1")) {
        return Err(EwsError::new("ErrorInvalidRetentionTagInheritance"));
    }
    Ok(Uuid::parse_str(n.trimmed()).ok().filter(|g| !g.is_nil()))
}

/// Refuses, before anything is written, a tag the mailbox does not offer for deletion.
pub async fn check(store: &ex_store::Store, account_id: i64, tag: Uuid) -> R<()> {
    Ok(mrm::check_delete_tag(store, account_id, tag).await?)
}

/// Refuses, before anything is written, a tag the mailbox does not offer for archiving.
pub async fn check_archive(store: &ex_store::Store, account_id: i64, tag: Uuid) -> R<()> {
    Ok(mrm::check_archive_tag(store, account_id, tag).await?)
}

/// `t:PolicyTag` of an item or folder that carries a tag; explicit is what the user set, not what was inherited.
fn write(o: &mut Out, element: &str, tag: Option<Uuid>, explicit: bool) {
    if let Some(g) = tag {
        o.el_attrs(element, &[("IsExplicit", if explicit { "true" } else { "false" })], &g.to_string());
    }
}

/// `t:PolicyTag`, `t:ArchiveTag` and `t:RetentionDate` of an item, those the shape asks.
pub async fn write_item(ctx: &Ctx, item_id: i64, o: &mut Out, shape: &Shape) -> R<()> {
    let (tag, date) = (shape.has("item:policytag", false), shape.has("item:retentiondate", false));
    let archive = shape.has("item:archivetag", false);
    if !tag && !date && !archive {
        return Ok(());
    }
    let p = ctx.store().item_retention(ctx.aid(), item_id).await?;
    if tag {
        write(o, "t:PolicyTag", p.policy_tag, p.period.is_some());
    }
    if archive {
        write(o, "t:ArchiveTag", p.archive_tag, p.archive_period.is_some());
    }
    if date && let Some(d) = p.retention_date {
        o.el("t:RetentionDate", &ctx.tz.xsd(d));
    }
    Ok(())
}

pub async fn write_folder(store: &ex_store::Store, account_id: i64, folder_id: i64, o: &mut Out) -> R<()> {
    let p = store.folder_retention(account_id, folder_id).await?;
    write(o, "t:PolicyTag", p.policy_tag, p.flags.is_some_and(|f| f & ex_store::mrm::flags::EXPLICIT_TAG != 0));
    Ok(())
}

pub async fn write_folder_archive(store: &ex_store::Store, account_id: i64, folder_id: i64, o: &mut Out) -> R<()> {
    let p = store.folder_retention(account_id, folder_id).await?;
    write(o, "t:ArchiveTag", p.archive_tag, p.flags.is_some_and(|f| f & ex_store::mrm::flags::EXPLICIT_ARCHIVE_TAG != 0));
    Ok(())
}
