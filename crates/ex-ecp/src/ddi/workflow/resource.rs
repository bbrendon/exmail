//! The write side of the code-behind of `ResourceMailboxService.xaml` (`Class="{x:Type ResourceMailbox}"`).
//!

use super::{Engine, Fault};
use crate::ddi::value::V;

impl Engine<'_> {
    /// The booking mode of the dialog (`AutomateProcessingAuto`,
    /// `AutomateProcessingManual`) becomes `AutomateProcessing` AutoAccept with `AllBookInPolicy` / `AllRequestInPolicy`; a given
    /// `AdditionalResponse` switches `AddAdditionalResponse` on when it has text. The columns count as modified.
    pub(super) fn resource_set_object_pre_action(&mut self) -> Result<(), Fault> {
        if self.rows.is_empty() {
            return Err(super::hooks::no_row());
        }
        let flag = |v: V| match v {
            V::Bool(b) => Ok(b),
            V::Null => Ok(false),
            V::Str(s) if s.is_empty() => Ok(false),
            _ => Err(Fault::Exception { ty: "System.InvalidCastException", message: "Specified cast is not valid.".into(), cause: None }),
        };
        let auto = flag(self.rows[0].get("AutomateProcessingAuto"))?;
        let manual = flag(self.rows[0].get("AutomateProcessingManual"))?;
        if auto && manual {
            return Err(Fault::Exception { ty: "System.ArgumentException", message: "automateProcessingAuto and automateProcessingManual cannot be true at the same time.".into(), cause: None });
        }
        let mut modified: Vec<&str> = Vec::new();
        if auto || manual {
            for (k, v) in [("AutomateProcessing", V::Str("AutoAccept".into())), ("AllBookInPolicy", V::Bool(auto)), ("AllRequestInPolicy", V::Bool(!auto))] {
                self.rows[0].set(k, v.clone());
                self.input.set(k, v);
                modified.push(k);
            }
        }
        let resp = self.rows[0].get("AdditionalResponse");
        if !matches!(resp, V::Null) {
            let on = V::Bool(!resp.to_text().is_empty());
            self.rows[0].set("AddAdditionalResponse", on.clone());
            self.input.set("AddAdditionalResponse", on);
            modified.push("AddAdditionalResponse");
        }
        for m in modified {
            if !self.modified.iter().any(|x| x == m) {
                self.modified.push(m.to_owned());
            }
        }
        Ok(())
    }

    pub(super) fn resource_target_all_mdbs_post_action(&mut self) -> Result<(), Fault> {
        if !self.modified.iter().any(|x| x == "TargetAllMDBs") {
            self.modified.push("TargetAllMDBs".to_owned());
        }
        Ok(())
    }

    pub(super) fn resource_set_object_post_action(&self, report: &mut super::Report) {
        if report.errors.is_empty() {
            return;
        }
        let text = self.host.string("NewRoomCreationWarningText").unwrap_or_else(|| "The resource mailbox was created, but its booking options weren't set.".to_owned());
        let mut warnings = vec![text];
        warnings.extend(report.errors.drain(..).map(|e| e.message));
        warnings.append(&mut report.warnings);
        report.warnings = warnings;
    }

    pub(super) async fn resource_get_sdo_post_action(&mut self) -> Result<(), Fault> {
        if self.rows.is_empty() {
            return Err(super::hooks::no_row());
        }
        if let Some(o) = self.objects.get("CalendarConfiguration").and_then(|d| d.value.clone()) {
            let get = |n: &str| o.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v.clone()).unwrap_or(V::Null);
            let ids = match get("ResourceDelegates") {
                V::List(l) => l,
                _ => Vec::new(),
            };
            let more = ids.len() > 3;
            let rows = self.resolve_recipients_public(V::List(ids.into_iter().take(3).collect())).await?;
            let fmt = self.host.string("DisplayedResourceDelegates").unwrap_or_else(|| "{0} ({1})".to_owned());
            let mut shown: Vec<V> = match rows {
                V::List(l) => l
                    .into_iter()
                    .map(|r| {
                        let f = |n: &str| if let V::Obj(o) = &r { o.iter().find(|(k, _)| k == n).map(|(_, v)| v.to_text()).unwrap_or_default() } else { String::new() };
                        V::Str(fmt.replace("{0}", &f("DisplayName")).replace("{1}", &f("PrimarySmtpAddress")))
                    })
                    .collect(),
                _ => Vec::new(),
            };
            if more {
                shown.push(V::Str(self.host.string("EllipsisText").unwrap_or_else(|| "...".to_owned())));
            }
            self.rows[0].set("ResourceDelegates", V::List(shown));
            let flag = |n: &str| matches!(get(n), V::Bool(true)) || get(n).to_text().eq_ignore_ascii_case("true");
            let auto = get("AutomateProcessing").to_text().eq_ignore_ascii_case("AutoAccept") && flag("AllBookInPolicy") && !flag("AllRequestInPolicy");
            self.rows[0].set("AutomateProcessingAuto", V::Bool(auto));
        }
        let n = super::hooks::rtd_number(&self.rows[0].get("RecipientTypeDetails"));
        self.rows[0].set("IsRoom", V::Bool(n == 16 || n == 2_199_023_255_552));
        Ok(())
    }
}
