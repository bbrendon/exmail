//! ResolveNames, ConvertId, OOF settings, GetUserAvailability, GetServerTimeZones and small stubs.

use super::{close, error_message, error_message_class, message, open, require, typed_children};
use crate::{
    Ctx,
    error::{EwsError, R},
    ids::{self, Kind},
    props,
    xml::{NS_M, NS_T, Node, Out},
};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use ex_pim::{Audience, Oof, OofState};

// ------------------------------------------------------------------ ConvertId

fn hex_upper(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) || !s.is_ascii() {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}

pub async fn convert_id(ctx: &Ctx, req: &Node) -> R<String> {
    let dest = req.attr("DestinationFormat").unwrap_or("EwsId").to_owned();
    if !matches!(dest.as_str(), "EwsLegacyId" | "EwsId" | "EntryId" | "HexEntryId" | "StoreId" | "OwaId") {
        return Err(EwsError::new("ErrorInvalidRequest"));
    }
    let sources = typed_children(Some(require(req.m("SourceIds"), "SourceIds")?));
    let mut o = Out::new();
    open(&mut o, "ConvertId");
    for s in sources {
        let r: R<String> = async {
            let id = s.attr("Id").unwrap_or_default();
            let (kind, oid, atts, guid) = match s.attr("Format").unwrap_or("EwsId") {
                "EwsId" | "EwsLegacyId" => {
                    let d = ids::decode(id)?;
                    (d.kind, d.id, d.attachments, d.guid)
                }
                "EntryId" => {
                    let b = B64.decode(id.trim()).map_err(|_| EwsError::new("ErrorInvalidIdMalformed"))?;
                    let (k, i, g) = ids::parse_entry_id(&b)?;
                    (k, i, vec![], g)
                }
                "HexEntryId" => {
                    let b = unhex(id.trim()).ok_or_else(|| EwsError::new("ErrorInvalidIdMalformed"))?;
                    let (k, i, g) = ids::parse_entry_id(&b)?;
                    (k, i, vec![], g)
                }
                "StoreId" => {
                    let b = B64.decode(id.trim()).map_err(|_| EwsError::new("ErrorInvalidIdMalformed"))?;
                    let entry = match b.split_first() {
                        Some((&n, rest)) if n > 0 && rest.len() == usize::from(n) + 1 => &rest[..usize::from(n)],
                        _ => return Err(EwsError::new("ErrorInvalidIdMalformed")),
                    };
                    let (k, i, g) = ids::parse_entry_id(entry)?;
                    (k, i, vec![], g)
                }
                _ => return Err(EwsError::new("ErrorInvalidOperation")),
            };
            // The converted id names the same mailbox as the source (ErrorNonExistentMailbox when it is unknown).
            let ctx = &crate::access::mailbox_by_guid(ctx, &guid).await?;
            let out = match dest.as_str() {
                "EwsId" => {
                    let mut c = ctx.ids.clone();
                    c.smtp_based = false;
                    ids::encode(&c, kind, oid, &atts)
                }
                "EwsLegacyId" => {
                    let mut c = ctx.ids.clone();
                    c.smtp_based = true;
                    ids::encode(&c, kind, oid, &atts)
                }
                "EntryId" => B64.encode(ids::entry_id(&ctx.ids.guid, kind, oid)),
                "HexEntryId" => hex_upper(&ids::entry_id(&ctx.ids.guid, kind, oid)),
                _ => return Err(EwsError::new("ErrorInvalidOperation")),
            };
            let mut x = Out::new();
            x.empty(
                "m:AlternateId",
                &[
                    ("xmlns:xsi", "http://www.w3.org/2001/XMLSchema-instance"),
                    ("xsi:type", "t:AlternateIdType"),
                    ("Format", &dest),
                    ("Id", &out),
                    ("Mailbox", &ctx.acct.primary_address),
                ],
            );
            Ok(x.finish())
        }
        .await;
        message(&mut o, "ConvertIdResponseMessage", r);
    }
    close(&mut o, "ConvertId");
    Ok(o.finish())
}

// ------------------------------------------------------------------ OOF

fn mailbox_address(req: &Node) -> Option<String> {
    req.t("Mailbox").and_then(|m| m.t_text("Address")).map(str::to_owned)
}

/// The error of an OOF request that names another mailbox.
async fn other_mailbox(ctx: &Ctx, address: &str) -> EwsError {
    let exists = match ctx.snapshot().await {
        Ok(snap) => matches!(snap.resolve(address.trim()), Some(ex_directory::Recipient::Mailbox(a)) if a.kind != ex_store::AccountKind::Public),
        Err(_) => true,
    };
    if exists { EwsError::new("ErrorAccessDenied") } else { crate::access::no_mailbox_smtp(address) }
}

fn oof_failure(code: &'static str, ex_type: &str, ex_code: u32, text: &str, frames: &[&str]) -> EwsError {
    let ns = crate::xml::NS_E;
    let mut x = Out::new();
    x.el_attrs("ExceptionType", &[("xmlns", ns)], ex_type);
    x.el_attrs("ExceptionCode", &[("xmlns", ns)], &ex_code.to_string());
    x.el_attrs("ExceptionMessage", &[("xmlns", ns)], text);
    let mut message = format!("Microsoft.Exchange.InfoWorker.Common.OOF.{ex_type}: {text}");
    for f in frames {
        message.push_str("\r\n   at ");
        message.push_str(f);
    }
    EwsError { code, message, message_xml: Some(x.finish()) }
}

fn simple_response(o: &mut Out, name: &str, e: Option<&EwsError>) {
    match e {
        None => {
            o.start("m:ResponseMessage", &[("ResponseClass", "Success")]);
            o.el("m:ResponseCode", "NoError");
            o.end("m:ResponseMessage");
        }
        Some(e) => {
            error_message(o, "ResponseMessage", e);
            let _ = name;
        }
    }
}

pub async fn get_oof(ctx: &Ctx, req: &Node) -> R<String> {
    let mut o = Out::new();
    o.start("m:GetUserOofSettingsResponse", &[("xmlns:m", NS_M), ("xmlns:t", NS_T)]);
    match mailbox_address(req) {
        Some(a) if !a.eq_ignore_ascii_case(&ctx.acct.primary_address) => {
            let e = other_mailbox(ctx, &a).await;
            simple_response(&mut o, "GetUserOofSettings", Some(&e));
        }
        _ => {
            let s = Oof::load(ctx.store(), ctx.aid()).await?;
            simple_response(&mut o, "GetUserOofSettings", None);
            o.start("t:OofSettings", &[]);
            o.el("t:OofState", s.state.ews_name());
            o.el("t:ExternalAudience", s.external_audience.ews_name());
            // Live capture: Duration is always present; unset it is the current hour and the next 24 hours.
            let (st, en) = match (s.start, s.end) {
                (Some(st), Some(en)) => (st, en),
                _ => {
                    use chrono::{Duration, DurationRound};
                    let now = chrono::Utc::now().duration_trunc(Duration::hours(1)).unwrap_or_else(|_| chrono::Utc::now());
                    (now, now + Duration::hours(24))
                }
            };
            o.start("t:Duration", &[]);
            o.el("t:StartTime", &props::fmt_dt(st));
            o.el("t:EndTime", &props::fmt_dt(en));
            o.end("t:Duration");
            for (el, text) in [("t:InternalReply", &s.internal_reply), ("t:ExternalReply", &s.external_reply)] {
                o.start(el, &[]);
                o.el("t:Message", text);
                o.end(el);
            }
            o.end("t:OofSettings");
            let allow = ctx.snapshot().await?.account(ctx.aid()).is_none_or(|a| a.allow_external_oofs());
            o.el("m:AllowExternalOof", if allow { "All" } else { "None" });
        }
    }
    o.end("m:GetUserOofSettingsResponse");
    Ok(o.finish())
}

pub async fn set_oof(ctx: &Ctx, req: &Node) -> R<String> {
    let mut o = Out::new();
    o.start("m:SetUserOofSettingsResponse", &[("xmlns:m", NS_M), ("xmlns:t", NS_T)]);
    let r: R<()> = async {
        if let Some(a) = mailbox_address(req)
            && !a.eq_ignore_ascii_case(&ctx.acct.primary_address)
        {
            return Err(other_mailbox(ctx, &a).await);
        }
        let s = require(req.t("UserOofSettings"), "UserOofSettings")?;
        let invalid = |what: &str| EwsError::msg("ErrorSchemaValidation", format!("The request failed schema validation: invalid {what}."));
        let mut oof = Oof::load(ctx.store(), ctx.aid()).await?;
        oof.state = OofState::from_ews(s.t_text("OofState").unwrap_or("Disabled")).ok_or_else(|| invalid("OofState"))?;
        oof.external_audience = match s.t_text("ExternalAudience") {
            Some(a) => Audience::from_ews(a).ok_or_else(|| invalid("ExternalAudience"))?,
            None => Audience::All,
        };
        // Both replies must be present (InvalidUserOofSettings), then a scheduled state
        // needs a duration that starts before it ends, ends in the future and is given in UTC (InvalidScheduledOofDuration).
        let (Some(internal), Some(external)) = (s.t("InternalReply"), s.t("ExternalReply")) else {
            return Err(oof_failure(
                "ErrorInvalidUserOofSettings",
                "InvalidUserOofSettings",
                241,
                "The Automatic Reply settings aren't valid.",
                &[
                    "Microsoft.Exchange.InfoWorker.Common.OOF.UserOofSettings.Validate(MailboxSession itemStore, UserOofSettings userOofSettings)",
                    "Microsoft.Exchange.InfoWorker.Common.OOF.UserOofSettings.Save(MailboxSession itemStore, Boolean skipAntispamCheck)",
                    "Microsoft.Exchange.Services.Core.SetUserOofSettings.SetUserOofSettingsExecute()",
                ],
            ));
        };
        if let Some(d) = s.t("Duration") {
            oof.start = d.t_text("StartTime").and_then(props::parse_dt);
            oof.end = d.t_text("EndTime").and_then(props::parse_dt);
        }
        // `DateTime.Kind` must be Utc: only a `Z` suffix gives that.
        let utc_given = s.t("Duration").is_some_and(|d| ["StartTime", "EndTime"].iter().all(|n| d.t_text(n).is_some_and(|t| t.trim_end().ends_with('Z'))));
        if oof.state == OofState::Scheduled
            && !matches!((s.t("Duration").and(oof.start), s.t("Duration").and(oof.end)), (Some(a), Some(b)) if a < b && b > chrono::Utc::now() && utc_given)
        {
            return Err(oof_failure(
                "ErrorInvalidScheduledOofDuration",
                "InvalidScheduledOofDuration",
                225,
                "The scheduled duration for sending automatic replies isn't valid.",
                &[
                    "Microsoft.Exchange.InfoWorker.Common.OOF.UserOofSettings.ValidateDuration(Duration duration)",
                    "Microsoft.Exchange.InfoWorker.Common.OOF.UserOofSettings.Validate(MailboxSession itemStore, UserOofSettings userOofSettings)",
                    "Microsoft.Exchange.InfoWorker.Common.OOF.UserOofSettings.Save(MailboxSession itemStore, Boolean skipAntispamCheck)",
                    "Microsoft.Exchange.Services.Core.SetUserOofSettings.SetUserOofSettingsExecute()",
                ],
            ));
        }
        oof.internal_reply = internal.t_text("Message").unwrap_or_default().to_owned();
        oof.external_reply = external.t_text("Message").unwrap_or_default().to_owned();
        oof.apply_policy(ctx.snapshot().await?.account(ctx.aid()).is_none_or(|a| a.allow_external_oofs()));
        oof.save(ctx.store(), ctx.aid()).await?;
        Ok(())
    }
    .await;
    simple_response(&mut o, "SetUserOofSettings", r.as_ref().err());
    o.end("m:SetUserOofSettingsResponse");
    Ok(o.finish())
}

// ------------------------------------------------------------------ GetUserAvailability

// ------------------------------------------------------------------ time zones and stubs

use crate::tzdef::ZONES;

pub async fn get_server_time_zones(_ctx: &Ctx, req: &Node) -> R<String> {
    let wanted: Vec<String> = req.m("Ids").map(|i| i.all(NS_T, "Id").map(|n| n.trimmed().to_owned()).collect()).unwrap_or_default();
    // The periods and transitions only come with ReturnFullTimeZoneData.
    let full = req.attr_bool("ReturnFullTimeZoneData").unwrap_or(false);
    let mut x = Out::new();
    x.start("m:TimeZoneDefinitions", &[]);
    for (id, name, _) in ZONES.iter().filter(|(id, ..)| wanted.is_empty() || wanted.iter().any(|w| w == id)) {
        if full {
            // Lab: a registry zone names its periods `trule:Microsoft/Registry/<zone>/<n>-Standard|Daylight` (the ids `Std` and
            // `Dlt/1` are those of a definition built from item data). Zones whose rules changed over the years (the US ones
            // since 2007) have one period pair per rule set in the lab; only the current rule set is known here.
            let mut def = Out::new();
            crate::tzdef::write_definition(&mut def, "TimeZoneDefinition", id, None);
            let prefix = format!("trule:Microsoft/Registry/{id}/1-");
            let def = def.finish().replace("\"Std\"", &format!("\"{prefix}Standard\"")).replace("\"Dlt/1\"", &format!("\"{prefix}Daylight\"")).replace(">Std<", &format!(">{prefix}Standard<")).replace(">Dlt/1<", &format!(">{prefix}Daylight<"));
            x.raw(&def);
        } else {
            // Lab: without the full data the definition has empty Periods and TransitionsGroups.
            x.start("t:TimeZoneDefinition", &[("Name", name), ("Id", id)]);
            x.empty("t:Periods", &[]);
            x.empty("t:TransitionsGroups", &[]);
            x.end("t:TimeZoneDefinition");
        }
    }
    x.end("m:TimeZoneDefinitions");
    let mut o = Out::new();
    open(&mut o, "GetServerTimeZones");
    message(&mut o, "GetServerTimeZonesResponseMessage", Ok(x.finish()));
    close(&mut o, "GetServerTimeZones");
    Ok(o.finish())
}

/// Without the variant that reads the token, the date comes from
/// `DirectoryHelper.GetPasswordExpirationDate`: `DateTime.MaxValue` when the password does not expire. A local exmail account
/// has no password age, so its password never expires. A named address without mailbox is ErrorNonExistentMailbox (the
/// response then carries the default date, `0001-01-01T00:00:00`).
pub async fn get_password_expiration_date(ctx: &Ctx, req: &Node) -> R<String> {
    let r: R<()> = async {
        if let Some(a) = req.m("MailboxSmtpAddress").map(|n| n.trimmed().to_owned()).filter(|a| !a.is_empty())
            && !a.eq_ignore_ascii_case(&ctx.acct.primary_address)
        {
            let exists = match ctx.snapshot().await {
                Ok(snap) => matches!(snap.resolve(&a), Some(ex_directory::Recipient::Mailbox(m)) if m.kind != ex_store::AccountKind::Public),
                Err(_) => false,
            };
            if !exists {
                return Err(crate::access::no_mailbox_smtp(&a));
            }
        }
        Ok(())
    }
    .await;
    let mut o = Out::new();
    let n = "m:GetPasswordExpirationDateResponse";
    match r {
        Ok(()) => {
            o.start(n, &[("xmlns:m", NS_M), ("xmlns:t", NS_T), ("ResponseClass", "Success")]);
            o.el("m:ResponseCode", "NoError");
            o.el("m:PasswordExpirationDate", "9999-12-31T23:59:59.9999999Z");
        }
        Err(e) => {
            o.start(n, &[("xmlns:m", NS_M), ("xmlns:t", NS_T), ("ResponseClass", "Error")]);
            o.el("m:MessageText", &e.message);
            o.el("m:ResponseCode", e.code);
            o.el("m:DescriptiveLinkKey", "0");
            if let Some(x) = &e.message_xml {
                o.start("m:MessageXml", &[]);
                o.raw(x);
                o.end("m:MessageXml");
            }
            o.el("m:PasswordExpirationDate", "0001-01-01T00:00:00");
        }
    }
    o.end(n);
    Ok(o.finish())
}

/// The response of a single-step command (`GetRoomLists`, `GetRooms`, `FindPeople`): the message is the response
/// element itself.
pub(super) fn single(name: &str, r: R<String>) -> String {
    let mut o = Out::new();
    let n = format!("m:{name}Response");
    match r {
        Ok(x) => {
            o.start(&n, &[("xmlns:m", NS_M), ("xmlns:t", NS_T), ("ResponseClass", "Success")]);
            o.el("m:ResponseCode", "NoError");
            o.raw(&x);
        }
        Err(e) => {
            o.start(&n, &[("xmlns:m", NS_M), ("xmlns:t", NS_T), ("ResponseClass", "Error")]);
            o.el("m:MessageText", &e.message);
            o.el("m:ResponseCode", e.code);
            o.el("m:DescriptiveLinkKey", "0");
        }
    }
    o.end(&n);
    o.finish()
}

fn email_address(o: &mut Out, el: &str, name: &str, address: &str, mailbox_type: &str) {
    o.start(el, &[]);
    o.el("t:Name", name);
    o.el("t:EmailAddress", address);
    o.el("t:RoutingType", "SMTP");
    o.el("t:MailboxType", mailbox_type);
    o.end(el);
}

pub async fn get_room_lists(ctx: &Ctx, _req: &Node) -> R<String> {
    let r: R<String> = async {
        let snap = ctx.snapshot().await?;
        let mut x = Out::new();
        x.start("m:RoomLists", &[]);
        let mut lists: Vec<_> = snap.room_lists().into_iter().filter(|g| g.address.is_some()).collect();
        lists.sort_by_key(|g| g.display_name.to_lowercase());
        for g in lists {
            email_address(&mut x, "t:Address", &g.display_name, g.address.as_deref().unwrap_or_default(), "PublicDL");
        }
        x.end("m:RoomLists");
        Ok(x.finish())
    }
    .await;
    Ok(single("GetRoomLists", r))
}

pub async fn get_rooms(ctx: &Ctx, req: &Node) -> R<String> {
    let r: R<String> = async {
        let list = require(req.m("RoomList"), "RoomList")?;
        let addr = list.t_text("EmailAddress").map(str::trim).unwrap_or_default();
        let snap = ctx.snapshot().await?;
        let Some(ex_directory::Recipient::Group(g)) = snap.resolve(addr) else { return Err(EwsError::new("ErrorNameResolutionNoResults")) };
        if !g.room_list {
            return Err(EwsError::new("ErrorNameResolutionNoResults"));
        }
        let max = req.m("MaxItems").and_then(|n| n.trimmed().parse::<usize>().ok());
        let mut x = Out::new();
        x.start("m:Rooms", &[]);
        for (n, a) in snap.rooms_of(g.id).into_iter().filter(|a| !a.hidden).enumerate() {
            if let Some(m) = max
                && m != 0
                && n >= m
            {
                break;
            }
            x.start("t:Room", &[]);
            email_address(&mut x, "t:Id", &a.display_name, &a.address, "Mailbox");
            x.end("t:Room");
        }
        x.end("m:Rooms");
        Ok(x.finish())
    }
    .await;
    Ok(single("GetRooms", r))
}

#[allow(dead_code)]
fn _unused(_: Kind, _: &str) {
    let _ = error_message_class;
}

/// One `Services.Core.Types.RetentionPolicyTag` of the mailbox.
pub struct PolicyTagRow {
    pub name: String,
    pub id: uuid::Uuid,
    /// `TimeSpanForRetention.Days`.
    pub days: i64,
    /// `ElcFolderType` name.
    pub kind: String,
    /// `RetentionActionType` name, `None` without a content setting.
    pub action: String,
    pub description: String,
    pub visible: bool,
    pub opted_into: bool,
    pub archive: bool,
}

/// The tags `GetUserRetentionPolicyTags` and the `RetentionPolicyTags` of Outlook on the web's configuration answer.
// `RetentionPolicyTag(PolicyTag)`: the days and action of the tag's content setting.
pub async fn retention_policy_tags(store: &ex_store::Store, account_id: i64) -> ex_store::Result<Vec<PolicyTagRow>> {
    let tags = store.mrm_config(account_id).await?.map(|c| c.tags).unwrap_or_default();
    Ok(tags
        .into_iter()
        .map(|t| {
            let (days, action) = t.content.first().map_or((0, "None".to_owned()), |c| (c.age_days as i64, c.action.clone()));
            PolicyTagRow {
                name: t.name,
                id: t.retention_id,
                days,
                kind: t.kind,
                action,
                description: t.comment,
                visible: t.is_visible,
                opted_into: t.opted_into,
                archive: t.is_archive,
            }
        })
        .collect())
}

/// `GetUserRetentionPolicyTags`: the retention policy tags of the mailbox's retention policy.
pub async fn get_user_retention_policy_tags(ctx: &Ctx, _req: &Node) -> R<String> {
    let r: R<String> = async {
        let tags = retention_policy_tags(ctx.store(), ctx.aid()).await?;
        let mut x = Out::new();
        if tags.is_empty() {
            return Ok("<m:RetentionPolicyTags/>".to_owned());
        }
        x.start("m:RetentionPolicyTags", &[]);
        for t in tags {
            x.start("t:RetentionPolicyTag", &[]);
            x.el("t:DisplayName", &t.name);
            x.el("t:RetentionId", &t.id.to_string());
            x.el("t:RetentionPeriod", &t.days.to_string());
            x.el("t:Type", &t.kind);
            x.el("t:RetentionAction", &t.action);
            if !t.description.is_empty() {
                x.el("t:Description", &t.description);
            }
            x.el("t:IsVisible", if t.visible { "true" } else { "false" });
            x.el("t:OptedInto", if t.opted_into { "true" } else { "false" });
            x.el("t:IsArchive", if t.archive { "true" } else { "false" });
            x.end("t:RetentionPolicyTag");
        }
        x.end("m:RetentionPolicyTags");
        Ok(x.finish())
    }
    .await;
    Ok(single("GetUserRetentionPolicyTags", r))
}
