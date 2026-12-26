//! The code-behind of the mobile device schemas: `MobileMailboxService` (`AddToAllowList`, `AddToBlockList`).
//!

use super::{Engine, Fault};
use crate::ddi::value::V;

impl Engine<'_> {
    /// `MobileMailboxService.AddToAllowList` / `AddToBlockList`: the device id of the `MobileDevice` data object is added to the list
    /// of the mailbox row (`Rows[0][column]`, a `MultiValuedProperty<string>`: adding an id that is there is a no-op). The other list is
    /// not touched, as in Exchange.
    pub(super) fn add_device_to_list(&mut self, column: &str) -> Result<(), Fault> {
        let device = self
            .objects
            .get("MobileDevice")
            .and_then(|d| d.value.as_ref())
            .and_then(|o| o.iter().find(|(k, _)| k.eq_ignore_ascii_case("DeviceId")).map(|(_, v)| v.to_text()))
            .unwrap_or_default();
        let Some(row) = self.rows.first_mut() else { return Err(super::hooks::no_row()) };
        let mut list = match row.get(column) {
            V::List(l) => l,
            _ => Vec::new(),
        };
        if !list.iter().any(|x| x.to_text().eq_ignore_ascii_case(&device)) {
            list.push(V::Str(device));
        }
        row.set(column, V::List(list));
        Ok(())
    }
}

impl Engine<'_> {
    /// Hooks of `MobileDeviceService`.
    pub(super) fn run_mobile_hook(&mut self, name: &str) -> Option<Result<(), Fault>> {
        match (self.svc.class.as_str(), name.to_ascii_lowercase().as_str()) {
            ("MobileDeviceService", "getlistrawresultaction") => Some(self.mobile_get_list_raw_result_action()),
            _ => None,
        }
    }

    /// `MobileDeviceService.GetListRawResultAction`: when `Get-CASMailbox` returned exactly one object, `IsLoggingRunning` of every row
    /// is its `ActiveSyncDebugLogging`.
    fn mobile_get_list_raw_result_action(&mut self) -> Result<(), Fault> {
        let Some(list) = self.objects.get("CASMailbox").and_then(|d| d.list.clone()) else { return Ok(()) };
        if list.len() != 1 {
            return Ok(());
        }
        let v = list[0].iter().find(|(k, _)| k.eq_ignore_ascii_case("ActiveSyncDebugLogging")).map(|(_, v)| v.clone());
        if let Some(v) = v {
            for r in &mut self.rows {
                r.set("IsLoggingRunning", v.clone());
            }
        }
        Ok(())
    }
}
