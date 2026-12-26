//! The code behind of `PasswordService.xaml` (the "change password" options page).

use super::super::value::V;
use super::{Engine, Fault};

impl Engine<'_> {
    /// A linked mailbox shows its master account; exmail has none.
    pub(super) fn password_get_object_post_action(&mut self) -> Result<(), Fault> {
        let netbios = self.host.netbios_domain();
        let mailbox = self.objects.get("Mailbox").and_then(|d| d.value.as_ref());
        let prop = |name: &str| mailbox.and_then(|o| o.iter().find(|(k, _)| k.eq_ignore_ascii_case(name))).map(|(_, v)| v.to_text()).filter(|v| !v.is_empty());
        // the sam account name of an exmail account is its alias
        let sam = prop("SamAccountName").or_else(|| prop("Alias")).unwrap_or_default();
        let Some(row) = self.rows.first_mut() else { return Err(super::hooks::no_row()) };
        row.set("DomainUserName", V::Str(format!("{netbios}\\{sam}")));
        Ok(())
    }
}
