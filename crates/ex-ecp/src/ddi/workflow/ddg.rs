//! Code behind of `DynamicDistributionGroup.xaml` (`Class="{x:Type DistributionGroupHelper}"`): `GetDDGObjectPostAction`
//! (`EmailAddressPolicy.GetObjectPostAction`) and `DynamicDistributionGroupPostAction`. Trace: `analysis/108-ecp-groups-contacts-trace.md`
//! section 8d.

use super::super::value::V;
use super::{Engine, Fault};

impl Engine<'_> {
    /// The description string
    /// (`IncludeRecipientDescription`) is no output column of the workflow and is not computed.
    pub(super) fn ddg_get_object_post_action(&mut self) -> Result<(), Fault> {
        if self.rows.is_empty() {
            return Err(Fault::Exception { ty: "System.IndexOutOfRangeException", message: "There is no row at position 0.".into(), cause: None });
        }
        let r = &mut self.rows[0];
        for c in ["IsOtherRecipientFilterType", "IsCustomRecipientFilterType", "IsPrecannedRecipientFilterType"] {
            r.set(c, V::Bool(false));
        }
        let t = r.get("RecipientFilterType");
        if !matches!(t, V::Null) {
            let flag = match t {
                V::Int(0) => "IsOtherRecipientFilterType",
                V::Int(1) => "IsCustomRecipientFilterType",
                V::Int(2) => "IsPrecannedRecipientFilterType",
                V::Int(3) => "IsOtherRecipientFilterType",
                other => match other.to_text().trim().to_ascii_lowercase().as_str() {
                    "legacy" | "unrecognized" => "IsOtherRecipientFilterType",
                    "custom" => "IsCustomRecipientFilterType",
                    "precanned" => "IsPrecannedRecipientFilterType",
                    v => return Err(Fault::Exception { ty: "System.NotSupportedException", message: format!("Unkown WellKnownRecipientFilterType: {v}"), cause: None }),
                },
            };
            r.set(flag, V::Bool(true));
        }
        Ok(())
    }

    pub(super) fn ddg_new_post_action(&mut self) -> Result<(), Fault> {
        let active = self.host.string("ActiveText").unwrap_or_else(|| "Active".to_owned());
        if let Some(r) = self.rows.first_mut() {
            r.set("Status", V::Str(active));
        }
        Ok(())
    }
}
