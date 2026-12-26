//! `New-MailMessage`: an empty or pre-filled draft in the Drafts folder of the mailbox of the user who runs it. It has no
//! parameter that names a mailbox, so it never writes to another one.

use super::args::{Bound, EnumDef};
use super::fmt::{Cell, Obj};
use super::{Ctx, Error, Out};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use ex_store::{Flags, FolderRole};
use mail_builder::MessageBuilder;
use uuid::Uuid;

pub(super) static BODY_FORMAT: EnumDef = EnumDef { ty: "Microsoft.Exchange.Data.Providers.MailBodyFormat", names: &["PlainText", "Html", "Rtf"] };

/// `MailMessageSchema.Subject`: `StringLengthConstraint(0, 255)`, counted in UTF-16 units.
const MAX_SUBJECT: usize = 255;
/// `MAPI_MESSAGE` in a store entry id.
const MAPI_MESSAGE: u16 = 7;
/// `StoreObjectType.Message`.
const OBJECT_TYPE_MESSAGE: u8 = 9;

/// `StoreObjectId.ToBase64String` of an item of the mailbox: the length of the entry id, the entry id, the object type.
fn store_object_id(address: &str, item: i64) -> String {
    let guid: Uuid = ex_core::ids::mailbox_guid(address);
    let mut entry = Vec::with_capacity(46);
    entry.extend_from_slice(&[0, 0, 0, 0]);
    entry.extend_from_slice(guid.as_bytes());
    entry.extend_from_slice(&MAPI_MESSAGE.to_le_bytes());
    entry.extend_from_slice(guid.as_bytes());
    entry.extend_from_slice(&(item as u64).to_be_bytes()[2..]);
    entry.extend_from_slice(&[0, 0]);
    let mut id = vec![entry.len() as u8];
    id.extend_from_slice(&entry);
    id.push(OBJECT_TYPE_MESSAGE);
    B64.encode(id)
}

pub(crate) async fn new_mail_message(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    // (`[ValidateNotNullOrEmpty]`: an empty `Subject` or `Body` is refused by the binder)
    let subject = b.str("Subject").unwrap_or_default();
    let n = subject.encode_utf16().count();
    if n > MAX_SUBJECT {
        return Err(Error::new(format!(
            "Cannot bind parameter 'Subject' to the target. Exception setting \"Subject\": \"The length of the property is too long. The maximum length is {MAX_SUBJECT} and the length of the value provided is {n}.\""
        ))
        .with_param("Subject"));
    }
    let body = b.str("Body").unwrap_or_default();
    let format = b.str("BodyFormat").unwrap_or("PlainText");
    let Some(me) = ctx.caller.map(|c| c.account) else {
        // `ExecutingUserPropertyNotFoundException("executingUserid")`: the local operator has no mailbox of his own
        return Err(Error::new("An undefined executing user property is being used. Property Name :'executingUserid'."));
    };
    let snap = ctx.snapshot().await?;
    let Some(account) = snap.account(me) else {
        return Err(Error::new("An undefined executing user property is being used. Property Name :'executingUserid'."));
    };
    if account.kind == ex_store::AccountKind::Public {
        return Err(Error::new(format!(
            "The operation couldn't be performed because '{}' is a public folder mailbox. Public folder mailboxes can't receive email messages.",
            account.name()
        )));
    }
    if subject.is_empty() && body.is_empty() {
        ctx.warn("An empty message will be created in the Drafts folder as no subject or message body was specified.");
    }
    if format == "Rtf" && !body.is_empty() {
        // (no RTF body is written by this server)
        return Err(Error::new("A message body in RTF format isn't supported.").with_param("BodyFormat"));
    }
    ctx.store.check_storage_shutoff(me).await?;
    let drafts = ctx.store.folder_by_role(me, FolderRole::Drafts).await?;
    // a header holds no line breaks or other control characters
    let subject_header: String = subject.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let mut message = MessageBuilder::new().from((account.name(), account.address.as_str())).subject(subject_header);
    // `TextWriter.WriteLine`
    let line = if body.is_empty() { String::new() } else { format!("{body}\r\n") };
    message = if format == "Html" && !body.is_empty() { message.html_body(line) } else { message.text_body(line) };
    let raw = message.write_to_vec().map_err(|e| Error::new(e.to_string()))?;
    let item = ctx.store.append_message(me, drafts.id, &raw, Flags(0).with(Flags::DRAFT).with(Flags::SEEN), &[], None).await?;
    let mut o = Obj::new();
    for (name, value) in [("Identity", store_object_id(&account.address, item.id)), ("Subject", subject.to_owned()), ("Body", body.to_owned()), ("BodyFormat", format.to_owned())] {
        o = o.with(name, Cell::text(value));
    }
    Ok(Out::table(vec![o], &["Subject"]))
}
