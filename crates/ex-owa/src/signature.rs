//! `GetOwaUserEmailSignature` / `SetOwaUserEmailSignature`: the signature of OWA's mobile-style compose options.
//!
//! Exchange keeps them in the `OWA.UserOptions` user configuration (`autoaddsignatureonmobile`, `signaturetextonmobile`,
//! `usedesktopsignature`, `signaturetext`), where the options pages write them too (`owa_user_options.rs`).
//! `UseDefaultSignatureOnMobile` of `Set-MailboxMessageConfiguration` is the same `usedesktopsignature` option.

use crate::{Req, actions::Answer};
use ex_store::Account;
use serde_json::{Value, json};

/// `UserConfigurationPropertyValidationUtility.ValidateSignatureTextOnMobileCallback`: 512 characters at most.
const MOBILE_SIGNATURE_MAX: usize = 512;

pub(crate) async fn get(r: &Req, acct: &Account) -> Answer {
    Answer::Json(crate::owa_user_options::email_signature(&r.state, acct).await)
}

/// `SetEmailSignature`: stores the three mobile properties (`DesktopSignatureText` of the request is ignored). The text
/// is cut to 512 UTF-16 units as `ValidateSignatureTextCallbackCommon` does.
pub(crate) async fn set(r: &Req, acct: &Account, req: &Value) -> Answer {
    let Some(s) = req.get("userEmailSignature").filter(|v| v.is_object()) else {
        return Answer::Fault("OwaSerializationException", "Cannot deserialize object of type EmailSignatureConfiguration");
    };
    let text = s["SignatureText"].as_str().unwrap_or("");
    let mut units = 0;
    let cut: String = text
        .chars()
        .take_while(|c| {
            units += c.len_utf16();
            units <= MOBILE_SIGNATURE_MAX
        })
        .collect();
    let values = [
        ("AutoAddSignatureOnMobile".to_owned(), json!(s["AutoAddSignature"].as_bool().unwrap_or(false))),
        ("UseDefaultSignatureOnMobile".to_owned(), json!(s["UseDesktopSignature"].as_bool().unwrap_or(false))),
        ("SignatureTextOnMobile".to_owned(), json!(cut)),
    ];
    match crate::owa_user_options::set_message_options(&r.state, acct, &values).await {
        Ok(()) => Answer::Json(json!(true)),
        Err(_) => Answer::Fault("OwaException", "Unexpected error."),
    }
}
