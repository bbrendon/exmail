//! `-MailTip` and `-MailTipTranslations` of the `Set-*` cmdlets of mail-enabled recipients, and the same two properties of the `Get-*` output.
//!

use super::args::Bound;
use super::common::{set_attr, set_attr_list};
use super::fmt::{Cell, Obj};
use super::{Ctx, Error};
use crate::mailtip::{self, Input};
use crate::snapshot::{Snapshot, Target};

/// The parameters of the cmdlet as the rules take them.
fn input_of(b: &Bound) -> Input {
    let mut i = Input::default();
    if b.has("MailTip") {
        i.tip = Some(b.str("MailTip").unwrap_or_default().to_owned());
    }
    if b.has("MailTipTranslations") {
        i.translations_given = true;
        if let Some(m) = b.multi("MailTipTranslations") {
            i.replace = m.replace.clone();
            i.add = m.add.clone();
            i.remove = m.remove.clone();
        }
    }
    i
}

/// Applies `-MailTip` / `-MailTipTranslations` to a recipient (nothing when neither was given).
pub(crate) async fn apply(ctx: &Ctx<'_>, snap: &Snapshot, t: Target, b: &Bound) -> Result<(), Error> {
    let input = input_of(b);
    if input.tip.is_none() && !input.translations_given {
        return Ok(());
    }
    let existing = snap.facts(t).map(|f| mailtip::entries(&f.attrs)).unwrap_or_default();
    match mailtip::plan(&existing, &input) {
        Ok(Some(list)) => {
            // `-MailTipTranslations a,b` replaces the list; `@{..}` and `-MailTip` change entries of it.
            let replaced = input.replace.is_some() || (input.translations_given && b.is_null("MailTipTranslations"));
            set_attr_list(ctx, t, mailtip::ATTR, mailtip::encode(&existing).as_deref(), mailtip::encode(&list).as_deref(), None, replaced, None).await?;
            // The attribute older builds used for the tip of a dynamic distribution group is replaced by the list.
            set_attr(ctx, t, "mail_tip", None).await
        }
        Ok(None) => Ok(()),
        Err(e) if e.bind => Err(Error::new(format!("Cannot bind parameter 'MailTipTranslations' to the target. Exception setting \"MailTipTranslations\": \"{}\"", e.text)).with_param("MailTipTranslations")),
        Err(e) => Err(Error::new(e.text)),
    }
}

/// `MailTip` and `MailTipTranslations` of the `Get-*` output.
pub(crate) fn with_cells(snap: &Snapshot, t: Target, o: Obj) -> Obj {
    let list = snap.facts(t).map(|f| mailtip::entries(&f.attrs)).unwrap_or_default();
    let tip = mailtip::default_tip(&list).unwrap_or_default().to_owned();
    o.with("MailTip", Cell::text(tip)).with("MailTipTranslations", Cell::multi(mailtip::display(&list)))
}
