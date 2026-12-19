//! The client's roaming settings that are lists the client edits whole: Quick steps, Conditional formatting and
//! Customize actions (`GET|PUT /me/settings/quickSteps|conditionalFormatting|customizeActions`).
//!
//! 365 keeps the quick steps as one JSON document, the roaming setting `Mail_QuickSteps` (`{"version":N,"quickSteps":[
//! {"name","hotkey","actions":[{"type","extraInfo"}]}],"runOnce":true}`; owamail `owa.AppBoot` quick steps loader and
//! `owa.worker.DataWorker` `setMailQuickSteps`); the other two are the same kind of document. Exchange has no such
//! setting, so exmail keeps each document as an account setting (`webmail.<name>`), per mailbox, read by this client only.
//! The documents are bounded here (size, list lengths); their members are the client's.

use crate::api::{error, method_not_allowed, ok_json, store_error};
use crate::calendar::json_body;
use crate::event::bad;
use axum::{body::Body, http::Method, response::Response};
use ex_http::AppState;
use ex_store::Account;
use serde_json::{Map, Value};

const MAX_BODY: usize = 256 << 10;
/// The list of each document, its bound and the longest string inside.
const MAX_QUICK_STEPS: usize = 30;
const MAX_ACTIONS: usize = 12;
const MAX_RULES: usize = 100;
/// 365: "A maximum of four quick actions are supported at this time." (locale `ACAKqb`).
const MAX_QUICK_ACTIONS: usize = 4;
const MAX_NAME: usize = 255;

pub fn claims(segs: &[&str]) -> bool {
    matches!(segs, ["settings", "quickSteps" | "conditionalFormatting" | "customizeActions"])
}

pub async fn route(state: &AppState, account: &Account, name: &str, method: &Method, body: Body) -> Response {
    let key = format!("webmail.{name}");
    match *method {
        Method::GET | Method::HEAD => match state.store.get_config(account.id, &key).await {
            Ok(Some(v @ Value::Object(_))) => ok_json(v),
            Ok(_) => ok_json(Value::Object(Map::new())),
            Err(e) => store_error(e),
        },
        Method::PUT => {
            let o = match json_body(body, MAX_BODY).await {
                Ok(o) => o,
                Err(r) => return r,
            };
            if let Err(r) = validate(name, &o) {
                return r;
            }
            match state.store.set_config(account.id, &key, Some(&Value::Object(o.clone()))).await {
                Ok(()) => ok_json(Value::Object(o)),
                Err(e) => store_error(e),
            }
        }
        _ => method_not_allowed("GET, PUT"),
    }
}

fn list<'a>(o: &'a Map<String, Value>, k: &str, max: usize) -> Result<&'a [Value], Response> {
    match o.get(k) {
        None | Some(Value::Null) => Ok(&[]),
        Some(Value::Array(a)) if a.len() <= max => Ok(a),
        Some(Value::Array(_)) => Err(bad("BadRequest", &format!("{k} has more than {max} entries."))),
        Some(_) => Err(bad("BadRequest", &format!("{k} must be a list."))),
    }
}

fn short(v: &Value, what: &str) -> Result<(), Response> {
    match v.get("name") {
        Some(Value::String(s)) if s.encode_utf16().count() > MAX_NAME => Err(bad("BadRequest", &format!("The {what} name is too long."))),
        _ => Ok(()),
    }
}

fn validate(name: &str, o: &Map<String, Value>) -> Result<(), Response> {
    match name {
        "quickSteps" => {
            for q in list(o, "quickSteps", MAX_QUICK_STEPS)? {
                short(q, "quick step")?;
                let Some(a) = q.get("actions").and_then(Value::as_array) else { return Err(bad("BadRequest", "A quick step needs a list of actions.")) };
                if a.len() > MAX_ACTIONS {
                    return Err(bad("BadRequest", &format!("A quick step has at most {MAX_ACTIONS} actions.")));
                }
            }
        }
        "conditionalFormatting" => {
            for r in list(o, "rules", MAX_RULES)? {
                short(r, "rule")?;
            }
        }
        _ => {
            if list(o, "quickActions", MAX_QUICK_ACTIONS + 100)?.len() > MAX_QUICK_ACTIONS {
                return Err(bad("BadRequest", "A maximum of four quick actions are supported."));
            }
        }
    }
    if o.keys().any(|k| k.len() > 64) {
        return Err(error(axum::http::StatusCode::BAD_REQUEST, "BadRequest", "Unknown member."));
    }
    Ok(())
}
