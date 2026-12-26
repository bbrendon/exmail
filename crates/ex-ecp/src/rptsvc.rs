//! `Organize/RetentionPolicyTags.svc` and the picker of its "add" command: the personal retention tags of the signed-in
//! user's mailbox. Every call runs the cmdlets the original runs, as the caller, on the caller's own mailbox. Trace:
//! `analysis/123-ecp-personal-retention-tags-trace.md`.
//!

use crate::ddi::workflow::Fault;
use crate::dss::{Args, Obj, Results, b, envelope, id_array, ident, null_fault, obj, s, text, word_cmp};
use crate::mobsvc::base_envelope;
use ex_directory::shell::Value;

pub const SERVICES: &[&str] = &["organize/retentionpolicytags.svc", "pickers/optionalrptspicker.svc"];

/// `/ecp/<dir>/<svc>.svc/<method>` of one of the services above: `(service, method)`.
pub fn route(lpath: &str) -> Option<(&'static str, &str)> {
    let rest = lpath.strip_prefix("/ecp/")?;
    let i = rest.find(".svc/")?;
    let svc = &rest[..i + 4];
    SERVICES.iter().find(|s| s.eq_ignore_ascii_case(svc)).map(|s| (*s, &rest[i + 5..]))
}

const LIST: &str = "Get-RetentionPolicyTag?Types&Mailbox&OptionalInMailbox@C:OrganizationConfig";
const GET: &str = "Get-RetentionPolicyTag?Identity@C:OrganizationConfig";
const SET: &str = "Set-RetentionPolicyTag?Mailbox&OptionalInMailbox@C:OrganizationConfig";
const PICK: &str = "Get-RetentionPolicyTag?Types@C:OrganizationConfig";

/// What the services need of the request: the runspace, the string tables and the user's language.
pub struct Ctx<'a> {
    pub c: crate::dss::Ctx<'a>,
    pub table: &'a (dyn Fn(&str, &str) -> Option<String> + Sync),
    pub culture: &'a str,
}

/// Runs one call; `Ok(None)` is a method the service does not have.
pub async fn call(x: &Ctx<'_>, svc: &str, method: &str, body: &[u8]) -> Result<Option<String>, Fault> {
    let args = if body.iter().all(u8::is_ascii_whitespace) {
        serde_json::Value::Object(Default::default())
    } else {
        serde_json::from_slice(body).map_err(|e| Fault::Exception { ty: "System.Runtime.Serialization.SerializationException", message: e.to_string(), cause: None })?
    };
    let serde_json::Value::Object(args) = args else { return Err(Fault::Fault("The request body must be an object.".into())) };
    let a = Args(args);
    let j = match (svc, method.to_ascii_lowercase().as_str()) {
        ("organize/retentionpolicytags.svc", "getlist") => list(x, &a).await?,
        ("organize/retentionpolicytags.svc", "getobject") => get(x, &a).await?,
        ("organize/retentionpolicytags.svc", "newobject") => add(x, &a).await?,
        ("organize/retentionpolicytags.svc", "removeobjects") => remove(x, &a).await?,
        ("pickers/optionalrptspicker.svc", "getlist") => pick(x, &a).await?,
        _ => return Ok(None),
    };
    Ok(Some(j))
}

/// `Personal` (17), and `All` (12) with `IncludeDefaultTags`.
const PERSONAL: &[&str] = &["Personal"];
const WITH_DEFAULT: &[&str] = &["Personal", "All"];

impl Ctx<'_> {
    fn me(&self) -> Value {
        Value::Str(self.c.host.executing_user().0)
    }

    /// `Get-RetentionPolicyTag -Types`, for the caller's mailbox when `mailbox`, only what he opted in to when `opted`.
    async fn tags(&self, r: &mut Results, types: &[&str], mailbox: bool, opted: bool) -> Vec<Obj> {
        let mut p = vec![("Types", Value::List(types.iter().map(|t| (*t).to_owned()).collect()))];
        if mailbox {
            p.push(("Mailbox", self.me()));
        }
        if opted {
            p.push(("OptionalInMailbox", Value::Bool(true)));
        }
        self.c.run(r, "Get-RetentionPolicyTag", p).await.unwrap_or_default()
    }

    /// A mailbox without an archive is shown no archive tags.
    async fn drop_archive_tags(&self, rows: &mut Vec<Obj>) {
        let mut r = Results::default();
        let mailbox = self.c.run(&mut r, "Get-Mailbox", vec![("Identity", self.me())]).await.unwrap_or_default();
        if !mailbox.first().is_some_and(|m| text(m, "ArchiveState") == "Local") {
            rows.retain(|t| !text(t, "RetentionAction").eq_ignore_ascii_case("MoveToArchive"));
        }
    }

    fn string(&self, table: &str, key: &str) -> String {
        (self.table)(table, key).unwrap_or_default()
    }

    fn option(&self, key: &str) -> String {
        self.string("OwaOptionStrings", key)
    }

    /// The entry of a localized list (`de-DE:text`) in the user's language.
    fn localized(&self, o: &Obj, list: &str) -> Option<String> {
        crate::dss::list(o, list).iter().find_map(|e| {
            let (culture, v) = e.split_once(':')?;
            culture.trim().eq_ignore_ascii_case(self.culture).then(|| v.to_owned())
        })
    }

    /// `RetentionPolicyTagBaseRow.RetentionDays`: `int.MaxValue` without an enabled age.
    fn days(t: &Obj) -> i64 {
        let age = text(t, "AgeLimitForRetention");
        if !text(t, "RetentionEnabled").eq_ignore_ascii_case("True") || age.is_empty() {
            return i64::from(i32::MAX);
        }
        age.split_once('.').and_then(|(d, _)| d.parse().ok()).unwrap_or(0)
    }

    /// `RetentionPolicyTagBaseRow.RetentionDuration`.
    fn period(&self, days: i64) -> String {
        if days == i64::from(i32::MAX) {
            return self.option("Unlimited");
        }
        let n = |key: &str, v: i64| self.option(key).replace("{0}", &v.to_string());
        if days == 0 {
            return self.option("RPTExpireNever");
        }
        if days <= 90 {
            return n(if days > 1 { "RPTDays" } else { "RPTDay" }, days);
        }
        let (years, months) = (days / 365, days % 365 / 30);
        let m = n(if months > 1 { "RPTMonths" } else { "RPTMonth" }, months);
        let y = n(if years > 1 { "RPTYears" } else { "RPTYear" }, years);
        match (years, months) {
            (0, 0) => String::new(),
            (0, _) => m,
            (_, 0) => y,
            _ => self.option("RPTYearsMonths").replace("{0}", &y).replace("{1}", &m),
        }
    }

    /// `GetLocalizedRetentionAction`.
    fn action(&self, t: &Obj) -> String {
        let action = text(t, "RetentionAction");
        let archive = action.eq_ignore_ascii_case("MoveToArchive");
        if !text(t, "RetentionEnabled").eq_ignore_ascii_case("True") {
            return self.option(if archive { "RetentionActionNeverMove" } else { "RetentionActionNeverDelete" });
        }
        match action.to_ascii_lowercase().as_str() {
            "deleteandallowrecovery" => self.option("RetentionActionDeleteAndAllowRecovery"),
            "permanentlydelete" => self.string("Directory", "PermanentlyDelete"),
            "movetoarchive" => self.string("Directory", "MoveToArchive"),
            "movetodeleteditems" => self.string("Directory", "MoveToDeletedItems"),
            "markaspastretentionlimit" => self.string("Directory", "Tag"),
            _ => action,
        }
    }

    fn display_name(&self, t: &Obj) -> String {
        self.localized(t, "LocalizedRetentionPolicyTagName").unwrap_or_else(|| text(t, "Name"))
    }

    fn description(&self, t: &Obj) -> String {
        self.localized(t, "LocalizedComment").unwrap_or_else(|| text(t, "Comment"))
    }

    /// The members every row has. `listed`: `RetentionPolicyTagRow` marks the default tag in its action type.
    fn row(&self, t: &Obj, optional: bool, listed: bool) -> Vec<(&'static str, String)> {
        let name = self.display_name(t);
        let days = Self::days(t);
        let archive = text(t, "RetentionAction").eq_ignore_ascii_case("MoveToArchive");
        let kind = match (listed && text(t, "Type").eq_ignore_ascii_case("All"), archive) {
            (true, true) => "RetentionActionTypeDefaultArchive",
            (true, false) => "RetentionActionTypeDefaultDelete",
            (false, true) => "RetentionActionTypeArchive",
            (false, false) => "RetentionActionTypeDelete",
        };
        vec![
            ("Identity", ident(&text(t, "Guid"), &name)),
            ("DisplayName", s(&name)),
            ("OptionalTag", b(optional)),
            ("RetentionAction", s(&self.action(t))),
            ("RetentionDays", days.to_string()),
            ("RetentionPeriod", s(&self.period(days))),
            ("RetentionPolicyActionType", s(&self.option(kind))),
        ]
    }

    /// The order of the list's `sort`; `RetentionPeriod` sorts by the days.
    fn sort(&self, rows: &mut [Obj], a: &Args) {
        let sort = a.get("sort");
        let by = sort.and_then(|s| s.get("PropertyName")).and_then(serde_json::Value::as_str).unwrap_or("DisplayName").to_owned();
        let desc = sort.and_then(|s| s.get("Direction")).and_then(serde_json::Value::as_i64) == Some(1);
        rows.sort_by(|x, y| {
            let o = match by.as_str() {
                "RetentionPeriod" | "RetentionDays" => Self::days(x).cmp(&Self::days(y)),
                "RetentionPolicyActionType" => text(x, "RetentionAction").cmp(&text(y, "RetentionAction")),
                _ => word_cmp(&self.display_name(x), &self.display_name(y)),
            };
            if desc { o.reverse() } else { o }
        });
    }
}

fn guids(rows: &[Obj]) -> Vec<String> {
    rows.iter().map(|t| text(t, "Guid")).collect()
}

/// `RetentionPolicyTags.GetList`: the mailbox's tags, the ones the user opted in to marked.
async fn list(x: &Ctx<'_>, a: &Args) -> Result<String, Fault> {
    x.c.allowed(LIST)?;
    let mut r = Results::default();
    let mut rows = x.tags(&mut r, WITH_DEFAULT, true, false).await;
    let opted = guids(&x.tags(&mut r, WITH_DEFAULT, true, true).await);
    x.drop_archive_tags(&mut rows).await;
    x.sort(&mut rows, a);
    let out: Vec<String> = rows
        .iter()
        .map(|t| {
            let optional = opted.contains(&text(t, "Guid"));
            let mut m = x.row(t, optional, true);
            m.push(("RetentionPolicyTagType", s(&x.option(if optional { "RetentionTypeOptional" } else { "RetentionTypeRequired" }))));
            obj("RetentionPolicyTagRow:ECP", m)
        })
        .collect();
    Ok(envelope("RetentionPolicyTagRowResults:ECP", &r, &out))
}

/// `RetentionPolicyTags.GetObject`: the details pane.
async fn get(x: &Ctx<'_>, a: &Args) -> Result<String, Fault> {
    x.c.allowed(GET)?;
    let (raw, _) = a.identity()?;
    let mut r = Results::default();
    let found = x.c.run(&mut r, "Get-RetentionPolicyTag", vec![("Identity", Value::Str(raw))]).await.unwrap_or_default();
    let opted = guids(&x.tags(&mut r, WITH_DEFAULT, true, true).await);
    let out: Vec<String> = found
        .first()
        .map(|t| {
            let optional = opted.contains(&text(t, "Guid"));
            let mut m = x.row(t, optional, false);
            let description = x.description(t);
            let default = text(t, "Type").eq_ignore_ascii_case("All");
            let timed = Ctx::days(t) != i64::from(i32::MAX);
            m.push(("Description", s(&description)));
            m.push(("AppliesTo", s(&text(t, "MessageClassDisplayName"))));
            m.push(("DescriptionLabel", s(&if description.is_empty() { String::new() } else { x.option("ViewRPTDescriptionLabel") })));
            m.push(("RetentionPeriodDetail", s(&if timed { x.period(Ctx::days(t)) } else { x.option("RPTNone") })));
            let type_description = match (optional, default) {
                (true, _) => String::new(),
                (false, true) => x.option("DefaultRetentionTagDescription"),
                (false, false) => x.option("RetentionTypeRequiredDescription"),
            };
            m.push(("RetentionPolicyTagTypeDescription", s(&type_description)));
            obj("ViewRetentionPolicyTagRow:ECP", m)
        })
        .into_iter()
        .collect();
    Ok(envelope("ViewRetentionPolicyTagRowResults:ECP", &r, &out))
}

/// `Set-RetentionPolicyTag -Mailbox <caller> -OptionalInMailbox`.
async fn set(x: &Ctx<'_>, r: &mut Results, tags: Vec<String>) {
    x.c.run(r, "Set-RetentionPolicyTag", vec![("Mailbox", x.me()), ("OptionalInMailbox", Value::List(tags))]).await;
}

/// `RetentionPolicyTags.NewObject`: the tags of the list and the picked ones.
async fn add(x: &Ctx<'_>, a: &Args) -> Result<String, Fault> {
    x.c.allowed(SET)?;
    let Some(p) = a.get("properties") else { return Err(null_fault("properties")) };
    let picked = id_array(p.get("OptionalInMailbox")).unwrap_or_default();
    let mut r = Results::default();
    let mut tags = guids(&x.tags(&mut r, PERSONAL, true, false).await);
    // The list could not be read: writing without it would opt the user out of what he has.
    if r.errors.is_empty() {
        for t in picked {
            if !tags.iter().any(|x| x.eq_ignore_ascii_case(&t)) {
                tags.push(t);
            }
        }
        set(x, &mut r, tags).await;
    }
    Ok(envelope("RetentionPolicyTagRowResults:ECP", &r, &[]))
}

/// `RetentionPolicyTags.RemoveObjects`: the tags of the list without the removed ones.
async fn remove(x: &Ctx<'_>, a: &Args) -> Result<String, Fault> {
    x.c.allowed(SET)?;
    let Some(gone) = id_array(a.get("identities")) else { return Err(null_fault("identities")) };
    let mut r = Results::default();
    let mut tags = guids(&x.tags(&mut r, PERSONAL, true, false).await);
    if r.errors.is_empty() {
        tags.retain(|t| !gone.iter().any(|g| g.eq_ignore_ascii_case(t)));
        set(x, &mut r, tags).await;
    }
    Ok(base_envelope(&r))
}

/// `OptionalRPTsPicker.GetList`: the personal tags the mailbox does not have.
async fn pick(x: &Ctx<'_>, a: &Args) -> Result<String, Fault> {
    x.c.allowed(PICK)?;
    let mut r = Results::default();
    let mut rows = x.tags(&mut r, PERSONAL, false, false).await;
    let have = guids(&x.tags(&mut r, PERSONAL, true, false).await);
    rows.retain(|t| !have.contains(&text(t, "Guid")));
    x.drop_archive_tags(&mut rows).await;
    x.sort(&mut rows, a);
    let out: Vec<String> = rows
        .iter()
        .map(|t| {
            let mut m = x.row(t, false, false);
            m.push(("Description", s(&x.description(t))));
            obj("OptionalRetentionPolicyTagRow:ECP", m)
        })
        .collect();
    // lab: the picker's answer lists no cmdlet
    r.cmdlets.clear();
    Ok(envelope("OptionalRetentionPolicyTagRowResults:ECP", &r, &out))
}

/// One request as the signed-in user: the runspace and the string tables of the client directory.
pub async fn serve(state: &ex_http::AppState, account: &ex_store::Account, dir: Option<&std::path::Path>, culture: &str, svc: &str, method: &str, body: &[u8]) -> Option<Result<String, Fault>> {
    let host = match crate::ddi::LiveHost::new(state, account).await {
        Ok(h) => h,
        Err(e) => {
            tracing::warn!(error = %e, "ECP service: runspace could not be built");
            return Some(Err(Fault::denied()));
        }
    };
    let res = dir.map(crate::resources::Resources::for_dir);
    let table = move |t: &str, n: &str| res.as_ref().and_then(|r| r.strings(culture, t, n));
    let strings = |n: &str| table("Strings", n);
    let x = Ctx { c: crate::dss::Ctx { host: &host, string: &strings }, table: &table, culture };
    call(&x, svc, method, body).await.transpose()
}
