//! The code-behind of `Servers.xaml` (`ServersService`) and `Databases.xaml` (`DatabasePropertiesHelper`), and the
//! `GetDatabaseDetailInfoCmdlet` activity of the database list.
//!

use super::{Engine, Fault, Obj, Outcome};
use crate::ddi::value::V;
use ex_directory::shell::Value;

pub(super) const SERVERS_METHODS: &[&str] = &["OnPrePop3Setting", "OnPreImap4Setting", "OnPostPop3Setting", "OnPostImap4Setting"];
pub(super) const DATABASE_METHODS: &[&str] = &["GetObjectPostAction", "GetMailboxDatabasePostAction", "GetForSDODBStatusPostAction", "SetObjectPreAction", "GetMailboxCopyPostAction"];

pub(super) const VDIR_METHODS: &[&str] = &["SetMapiVirtualDirectoryPreAction", "GetMapiVirtualDirectoryPostAction"];

/// The check boxes of the MAPI dialog and their methods.
const MAPI_FLAGS: [(&str, &str); 5] = [
    ("WindowsAuthenticationNtlm", "Ntlm"),
    ("WindowsAuthenticationKerberos", "Kerberos"),
    ("WindowsAuthenticationNegotiate", "Negotiate"),
    ("BasicAuthentication", "Basic"),
    ("OAuthAuthentication", "OAuth"),
];

/// `ScheduleBuilder.GetEntireState`: one flag per quarter hour of the week (Sunday first) from the intervals as the cmdlet
/// shows them (`Sun.1:00 AM-Sun.5:00 AM`). A text that is not an interval is skipped.
fn entire_state(intervals: &[V]) -> V {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    let quarter = |t: &str| -> Option<usize> {
        let (day, clock) = t.split_once('.')?;
        let day = DAYS.iter().position(|d| *d == day)?;
        let (time, half) = clock.split_once(' ')?;
        let (h, m) = time.split_once(':')?;
        let (h, m) = (h.parse::<usize>().ok()?, m.parse::<usize>().ok()?);
        if !(1..=12).contains(&h) || m > 59 {
            return None;
        }
        let h = h % 12 + if half == "PM" { 12 } else { 0 };
        Some(day * 96 + (h * 60 + m) / 15)
    };
    let mut state = [false; 672];
    for i in intervals {
        let text = i.to_text();
        let Some((from, to)) = text.split_once('-').and_then(|(a, b)| Some((quarter(a)?, quarter(b)?))) else { continue };
        let mut at = from;
        // an interval that ends before it starts wraps over the end of the week
        while at != to {
            state[at] = true;
            at = (at + 1) % state.len();
        }
    }
    V::List(state.iter().map(|b| V::Bool(*b)).collect())
}

/// `IPBinding` (`[::]:110`, `0.0.0.0:110`) as the identity `ServersService.ConvertIpBinding` builds (`:::110`).
fn ip_binding(v: &V) -> V {
    let t = v.to_text().replace(['[', ']'], "");
    V::Id { raw: t.clone(), display: t }
}

impl Engine<'_> {
    pub(super) fn run_server_hook(&mut self, name: &str) -> Option<Result<(), Fault>> {
        let prefix = if name.to_ascii_lowercase().contains("pop3") { "Pop3" } else { "Imap4" };
        match name.to_ascii_lowercase().as_str() {
            "onprepop3setting" | "onpreimap4setting" => Some(self.pre_pop_imap_setting(prefix)),
            "onpostpop3setting" | "onpostimap4setting" => Some(self.post_pop_imap_setting(prefix)),
            _ => None,
        }
    }

    pub(super) fn run_vdir_hook(&mut self, name: &str) -> Option<Result<(), Fault>> {
        match name.to_ascii_lowercase().as_str() {
            "setmapivirtualdirectorypreaction" => {
                if MAPI_FLAGS.iter().any(|(flag, _)| !self.input.get(flag).to_text().is_empty()) {
                    let methods = MAPI_FLAGS.iter().filter(|(flag, _)| self.input.get(flag).to_text().eq_ignore_ascii_case("true")).map(|(_, m)| V::Str((*m).to_owned())).collect();
                    self.input.set("IISAuthenticationMethods", V::List(methods));
                    if !self.modified.iter().any(|m| m.eq_ignore_ascii_case("IISAuthenticationMethods")) {
                        self.modified.push("IISAuthenticationMethods".to_owned());
                    }
                }
                Some(Ok(()))
            }
            "getmapivirtualdirectorypostaction" => {
                if let Some(row) = self.rows.first_mut() {
                    let methods: Vec<String> = match row.get("IISAuthenticationMethods") {
                        V::List(l) => l.iter().map(V::to_text).collect(),
                        V::Null => Vec::new(),
                        other => other.to_text().split(',').map(|m| m.trim().to_owned()).collect(),
                    };
                    for (flag, method) in MAPI_FLAGS {
                        row.set(flag, V::Bool(methods.iter().any(|m| m == method)));
                    }
                }
                Some(Ok(()))
            }
            _ => None,
        }
    }

    // The timeouts come from the page in seconds.
    fn pre_pop_imap_setting(&mut self, prefix: &str) -> Result<(), Fault> {
        for field in ["PreAuthenticatedConnectionTimeout", "AuthenticatedConnectionTimeout"] {
            let col = format!("{prefix}{field}");
            if !self.modified.iter().any(|m| m.eq_ignore_ascii_case(&col)) {
                continue;
            }
            let text = self.input.get(&col).to_text();
            let seconds: f64 = text.trim().parse().map_err(|_| Fault::Exception { ty: "System.FormatException", message: "Input string was not in a correct format.".into(), cause: None })?;
            if !(seconds.is_finite() && (0.0..=1e9).contains(&seconds)) {
                return Err(Fault::Exception { ty: "System.OverflowException", message: "Value was either too large or too small for a TimeSpan.".into(), cause: None });
            }
            let s = seconds.round() as u64;
            let (days, rest) = (s / 86_400, s % 86_400);
            let clock = format!("{:02}:{:02}:{:02}", rest / 3600, rest / 60 % 60, rest % 60);
            self.input.set(&col, V::Str(if days > 0 { format!("{days}.{clock}") } else { clock }));
        }
        Ok(())
    }

    fn post_pop_imap_setting(&mut self, prefix: &str) -> Result<(), Fault> {
        if self.rows.is_empty() {
            return Err(super::hooks::no_row());
        }
        for field in ["UnencryptedOrTLSBindings", "SSLBindings"] {
            let col = format!("{prefix}{field}");
            if let V::List(l) = self.rows[0].get(&col) {
                self.rows[0].set(&col, V::List(l.iter().map(ip_binding).collect()));
            }
        }
        Ok(())
    }

    pub(super) fn run_database_hook(&mut self, name: &str) -> Option<Result<(), Fault>> {
        match name.to_ascii_lowercase().as_str() {
            "getobjectpostaction" => Some(self.database_get_object_post_action()),
            "getmailboxdatabasepostaction" => {
                self.database_list_post_action();
                Some(Ok(()))
            }
            // `GetForSDODBStatusPostAction` orders the copies by activation preference; there is one copy.
            // `SetObjectPreAction` turns the texts of the quota, retention and schedule boxes into their types; the cmdlet
            // reads the texts, and `Set-MailboxDatabase` here takes no schedule (it refuses one by name).
            "getforsdodbstatuspostaction" | "setobjectpreaction" => Some(Ok(())),
            // The values of the copy on the status entry's server,
            // `ReplayLagTime` in days. There is one copy, on this server, with no lag (lab: `1`, `1`, `"0"`).
            "getmailboxcopypostaction" => {
                if let Some(row) = self.rows.first_mut() {
                    row.set("ActivationPreference", V::Int(1));
                    row.set("DatabaseCopiesLength", V::Int(1));
                    row.set("ReplayLagTime", V::Str("0".to_owned()));
                }
                Some(Ok(()))
            }
            _ => None,
        }
    }

    fn database_get_object_post_action(&mut self) -> Result<(), Fault> {
        if self.rows.is_empty() {
            return Err(super::hooks::no_row());
        }
        for col in ["IssueWarningQuota", "ProhibitSendQuota", "ProhibitSendReceiveQuota"] {
            let v = self.rows[0].get(col);
            if v != V::Null {
                self.rows[0].set(col, V::Str(crate::ddi::helpers::unlimited_size_to_bytes_string(&v)));
            }
        }
        let mounted = self.rows[0].get("Mounted").as_bool() == Some(true);
        let key = if mounted { "StatusMounted" } else { "StatusDismounted" };
        let text = self.host_string(key)?;
        self.rows[0].set("MountStatus", V::Str(text));
        for col in ["DeletedItemRetention", "MailboxRetention"] {
            let v = self.rows[0].get(col);
            if v != V::Null {
                let span = crate::ddi::server_fns::time_span(&v).map_err(Fault::expr)?;
                if let V::Obj(o) = span
                    && let Some((_, days)) = o.into_iter().find(|(n, _)| n == "Days")
                {
                    self.rows[0].set(col, V::Str(days.to_text()));
                }
            }
        }
        for col in ["MaintenanceSchedule", "QuotaNotificationSchedule"] {
            if let V::List(l) = self.rows[0].get(col) {
                self.rows[0].set(col, entire_state(&l));
            }
        }
        Ok(())
    }

    // Recovery databases and versions before 14 go.
    fn database_list_post_action(&mut self) {
        self.rows.retain(|r| {
            let major = crate::ddi::server_fns::server_version(&r.get("AdminDisplayVersion")).ok();
            let old = matches!(&major, Some(V::Obj(o)) if o.iter().any(|(n, v)| n == "Major" && matches!(v, V::Int(m) if *m < 14)));
            r.get("Recovery").as_bool() != Some(true) && !old
        });
    }

    // Recovery databases go
    // (`DatabasePropertiesHelper.FilterRecoveryDatabase`), then, unless `Version` is `*`, the databases of another major version
    // than `Version` or than this server's (`FilterRowsByAdminDisplayVersion`, `Server.CurrentExchangeMajorVersion`).
    pub(super) fn database_picker_post_action(&mut self) -> Result<(), Fault> {
        let version = self.input.get("Version").to_text();
        let major = version.trim().parse::<i64>().unwrap_or(15);
        self.rows.retain(|r| {
            let found = crate::ddi::server_fns::server_version(&r.get("AdminDisplayVersion")).ok();
            let other = version != "*" && major != 0 && matches!(&found, Some(V::Obj(o)) if o.iter().any(|(n, v)| n == "Major" && matches!(v, V::Int(m) if *m != major)));
            r.get("Recovery").as_bool() != Some(true) && !other
        });
        Ok(())
    }

    fn host_string(&self, key: &str) -> Result<String, Fault> {
        self.host.string(key).ok_or_else(|| Fault::unsupported(&format!("the string 'Strings.{key}' is not in the string table")))
    }

    /// `GetDatabaseDetailInfoCmdlet.Run`: the status of each database of the list the page loaded without it
    /// (`DeferLoadIdentities`/`DeferLoadNames`): `Get-MailboxDatabaseCopyStatus -Identity "<name>\*"`.
    pub(super) async fn run_database_details(&mut self, command: &str) -> Result<Option<Outcome>, Fault> {
        let (V::List(ids), V::List(names)) = (self.input.get("DeferLoadIdentities"), self.input.get("DeferLoadNames")) else {
            return Err(Fault::Exception { ty: "System.InvalidCastException", message: "Specified cast is not valid.".into(), cause: None });
        };
        if names.len() < ids.len() || ids.len() > 1000 {
            return Err(Fault::Exception { ty: "System.IndexOutOfRangeException", message: "Index was outside the bounds of the array.".into(), cause: None });
        }
        if !self.host.is_in_role(&format!("{command}?Identity")) {
            return Err(Fault::denied());
        }
        let mounted = self.host_string("StatusMounted")?;
        let dismounted = self.host_string("StatusDismounted")?;
        let unknown = self.host_string("StatusUnknown")?;
        self.rows.clear();
        for (id, name) in ids.into_iter().zip(names) {
            let identity = Value::Str(format!("{}\\*", name.to_text()));
            let copies: Vec<Obj> = match self.host.run(command, vec![("Identity".to_owned(), identity)]).await {
                Ok(out) => out.objects,
                // a database whose command fails is left out
                Err(_) => continue,
            };
            let (mut status, mut up, mut bad) = (unknown.clone(), false, 0i64);
            let mut row = None;
            for c in &copies {
                let text = |k: &str| c.iter().find(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.to_text()).unwrap_or_default();
                let state = text("Status");
                if matches!(state.as_str(), "Failed" | "ServiceDown" | "DisconnectedAndHealthy" | "FailedAndSuspended" | "DisconnectedAndResynchronizing" | "Misconfigured") {
                    bad += 1;
                }
                if c.iter().any(|(n, v)| n.eq_ignore_ascii_case("ActiveCopy") && v.as_bool() == Some(true)) {
                    match state.as_str() {
                        "Mounted" | "Mounting" => (status, up) = (mounted.clone(), true),
                        "Dismounted" | "Dismounting" => (status, up) = (dismounted.clone(), false),
                        _ => {}
                    }
                }
                row = Some((status.clone(), up, bad));
            }
            if let Some((status, up, bad)) = row {
                let mut r = self.new_row();
                r.set("Identity", id);
                r.set("CalcualtedMountStatus", V::Str(status));
                r.set("CalcualtedMounted", V::Bool(up));
                r.set("CalcualtedBadCopies", V::Int(bad));
                self.rows.push(r);
            }
        }
        let report = super::Report { cmdlets: vec![command.to_owned()], ..Default::default() };
        Ok(Some(Outcome { error: false, reports: vec![report] }))
    }
}
