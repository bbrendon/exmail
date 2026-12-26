//! Code behind of `MailUserService.xaml` (`Class="{x:Type MailUser}"`, `Microsoft.Exchange.Management.DDIService.MailUser`).

use super::super::value::V;
use super::{Engine, Fault};

/// The methods of `MailUser` that exmail runs.
pub(super) const METHODS: &[&str] = &["GetObjectPostAction", "GetSuggestionPostAction", "SetRecipientFilterPreAction", "SetObjectPreAction", "NewObjectPreAction", "GetMailUserUpnSuffixPostAction"];

impl Engine<'_> {
    /// The address list, the country name, the send/receive sizes in KB and the empty
    /// sender lists as null. (The UPN suffix it remembers in a static field is for `GetMailUserUpnSuffixPostAction`.)
    pub(super) fn mail_user_get_object_post_action(&mut self) -> Result<(), Fault> {
        if self.rows.is_empty() {
            return Err(Fault::Exception { ty: "System.IndexOutOfRangeException", message: "There is no row at position 0.".into(), cause: None });
        }
        if !self.rows[0].get("SimpleEmailAddresses").is_empty_value() {
            self.email_addresses();
        }
        let c = self.rows[0].get("ObjectCountryOrRegion");
        if !c.is_empty_value() {
            let name = c.to_text();
            self.rows[0].set("CountryOrRegion", V::Str(name));
        }
        self.get_max_send_receive_size();
        self.get_accept_reject_senders_or_members();
        super::hooks::set_upn_suffix(super::hooks::UpnClass::MailUser, super::hooks::upn_suffix_of(&self.rows[0]));
        Ok(())
    }

    pub(super) fn mail_user_new_object_pre_action(&mut self) -> Result<(), Fault> {
        if self.rows.is_empty() {
            return Err(Fault::Exception { ty: "System.IndexOutOfRangeException", message: "There is no row at position 0.".into(), cause: None });
        }
        let not_smtp = matches!(self.rows[0].get("IsNotSmtpAddress"), V::Bool(true));
        let mut text = self.rows[0].get("ExternalEmailAddress");
        let mut t = if text.is_empty_value() { String::new() } else { text.to_text() };
        if t.is_empty() {
            t = self.rows[0].get("MicrosoftOnlineServicesID").to_text();
        }
        text = if not_smtp { V::Str(format!("{}:{t}", self.rows[0].get("AddressPrefix").to_text())) } else { V::Str(format!("SMTP:{t}")) };
        self.rows[0].set("ExternalEmailAddress", text.clone());
        self.input.set("ExternalEmailAddress", text);
        if !self.modified.iter().any(|m| m == "ExternalEmailAddress") {
            self.modified.push("ExternalEmailAddress".to_owned());
        }
        Ok(())
    }
}
