//! "Lightning": the one-time tips and promotions of the OWA client. `GetUnseenLightningIds` lists the tips the user has not
//! dealt with, `UpdateLightning` records that the client showed some.
//!
//! Exchange keeps an `OwaLightningState` (JSON, in the mailbox configuration `OWA.Lightning`) and asks each of the 62 items of
//! `OwaLightningConfigurableItemFactory` what to do on a read and on an update; this module keeps the same state under the
//! account setting [`KEY`]. The list of tips offered is the lab's (`clientcalls.rs`: [`OFFERED`]); an update removes a tip from
//! it or throttles it the way the item's `OnUpdate` decides.
//!

use crate::{Req, actions::Answer};
use chrono::{DateTime, Duration, Utc};
use ex_http::AppState;
use ex_store::Account;
use serde_json::{Map, Value, json};

const KEY: &str = "owa.lightning";
/// The most identities one `UpdateLightning` call is read for (the factory has 62 items).
const MAX_IDENTITIES: usize = 4096;

/// `OwaLightningConfigurableItemFactory.Items`: (`LightningId`, `LightningCategory`, derives `RollingDaysConfigurableItem`,
/// `OnUpdate` removes the id from the user's list). Decoded from the 62 `*ConfigurableItem` classes.
const ITEMS: &[(i64, &str, bool, bool)] = &[
    (0, "UITeachingMoment", false, true),
    (1, "UITeachingMoment", false, true),
    (2, "UITeachingMoment", false, true),
    (3, "UpSell", true, true),
    (4, "JITNewUser", false, true),
    (5, "SatCoreMetric", true, true),
    (6, "SatCoreMetric", true, false),
    (7, "Compliance", false, false),
    (8, "FeatureDiscovery", true, true),
    (11, "FeatureDiscovery", false, true),
    (12, "FeatureDiscovery", false, true),
    (13, "FeatureDiscovery", false, true),
    (15, "FeatureDiscovery", true, false),
    (16, "FeatureDiscovery", true, false),
    (17, "FeatureDiscovery", true, true),
    (18, "UIFeatureDiscovery", false, false),
    (19, "FeatureDiscovery", false, true),
    (20, "UIFeatureDiscovery", false, false),
    (21, "UIFeatureDiscovery", false, false),
    (22, "FeatureDiscovery", true, false),
    (23, "None", false, true),
    (24, "None", false, true),
    (25, "None", false, true),
    (26, "None", false, true),
    (27, "None", false, true),
    (28, "None", false, true),
    (29, "None", false, true),
    (30, "None", false, true),
    (31, "UITeachingMoment", false, true),
    (32, "UITeachingMoment", false, true),
    (34, "FeatureDiscovery", false, true),
    (35, "UpSell", true, true),
    (36, "FeatureDiscovery", true, false),
    (37, "FeatureDiscovery", true, false),
    (38, "FeatureDiscovery", true, true),
    (39, "UIFeatureDiscovery", false, false),
    (40, "UIFeatureDiscovery", true, false),
    (41, "FeatureDiscovery", true, true),
    (42, "UpSell", true, false),
    (43, "TeachingMoment", false, false),
    (44, "TeachingMoment", false, false),
    (45, "TeachingMoment", false, false),
    (46, "FeatureDiscovery", false, true),
    (47, "UpSell", true, false),
    (48, "UpSellExperiment", true, false),
    (49, "UITeachingMoment", false, true),
    (50, "TeachingMoment", false, true),
    (51, "UITeachingMoment", false, true),
    (52, "FeatureDiscovery", false, true),
    (53, "FeatureDiscovery", true, false),
    (54, "FeatureDiscovery", true, false),
    (55, "FeatureDiscovery", false, true),
    (56, "FeatureDiscovery", true, false),
    (57, "UIFeatureDiscovery", false, false),
    (58, "UITeachingMoment", false, true),
    (59, "FeatureDiscovery", false, true),
    (60, "UIFeatureDiscovery", false, false),
    (61, "UIFeatureDiscovery", false, true),
    (62, "UIFeatureDiscovery", false, true),
    (63, "UIFeatureDiscovery", false, true),
    (64, "UIFeatureDiscovery", false, true),
    (70, "UITeachingMoment", false, true),
];

/// The tips the lab offers a new user: (id, `LightningCategory` number) in the factory's order.
const OFFERED: &[(i64, i64)] = &[(56, 1), (42, 0), (55, 1), (17, 1), (35, 0), (47, 0), (48, 9), (57, 4), (60, 4)];

const CLIENT_OPT_IN_FRE: i64 = 57;
const EDGE_PROMOTION: i64 = 60;
/// `LightningClientOptInFRESettings.IntervalInDays`.
const FRE_INTERVAL_DAYS: [i64; 6] = [0, 7, 15, 30, 60, 90];
/// `EdgePromotionSettings`: MaxSessionCount, MinDays (the user's rejected-last view state is not kept: never rejected).
const EDGE_MAX_SESSIONS: i64 = 25;
const EDGE_MIN_DAYS: i64 = 8;

/// `OwaLightning` settings: the days a category stays quiet after one of its rolling items was updated.
fn rolling_days(category: &str) -> Option<i64> {
    match category {
        "UpSell" | "FeatureDiscovery" | "TeachingMoment" | "UIUpSell" => Some(30),
        "SatCoreMetric" => Some(180),
        "UpSellExperiment" => Some(15),
        _ => None,
    }
}

fn now_text() -> String {
    Utc::now().to_rfc3339()
}

fn date_of(v: &Value) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(v.as_str()?).ok().map(|d| d.with_timezone(&Utc))
}

fn object_of(v: Option<Value>) -> Map<String, Value> {
    match v {
        Some(Value::Object(m)) => m,
        _ => Map::new(),
    }
}

fn count(m: &Map<String, Value>, k: &str) -> i64 {
    m.get(k).and_then(Value::as_i64).unwrap_or(0)
}

/// `GetUnseenLightningIds`: the tips still to show; the state is created by the first read.
pub async fn unseen(state: &AppState, acct: &Account) -> Value {
    let stored = state.store.get_config(acct.id, KEY).await.ok().flatten();
    let created = stored.is_none();
    let mut st = object_of(stored);
    let read = st.clone();
    let removed: Vec<i64> = st.get("Removed").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_i64).collect()).unwrap_or_default();
    let begins = st.get("BeginRollingDate").cloned().unwrap_or_else(|| json!({}));
    let now = Utc::now();
    let mut shown = Vec::new();
    let mut changed = created;
    for &(id, category) in OFFERED {
        let Some(&(_, name, rolling, _)) = ITEMS.iter().find(|i| i.0 == id) else { continue };
        if removed.contains(&id) {
            continue;
        }
        // `RollingDaysConfigurableItem.IsThrottled`.
        if rolling && let (Some(days), Some(begin)) = (rolling_days(name), date_of(&begins[name])) && now - begin < Duration::days(days) {
            continue;
        }
        let visible = match id {
            // `ClientOptInFREConfigurableItem.InternalOnRead`: the n-th showing comes `IntervalInDays[n]` days after the first read.
            CLIENT_OPT_IN_FRE => {
                let n = count(&st, "ClientOptInFREShownCount");
                match FRE_INTERVAL_DAYS.get(usize::try_from(n).unwrap_or(usize::MAX)) {
                    None => false,
                    Some(days) => {
                        let first = match st.get("ClientOptInFREFirstSeen").and_then(date_of) {
                            Some(d) => d,
                            None => {
                                st.insert("ClientOptInFREFirstSeen".into(), json!(now_text()));
                                changed = true;
                                now
                            }
                        };
                        now - first >= Duration::days(*days)
                    }
                }
            }
            // `EdgePromotionConfigurableItem.InternalOnRead`.
            EDGE_PROMOTION => {
                count(&st, "EdgePromotionTotalShownCount") < EDGE_MAX_SESSIONS && st.get("EdgePromotionLastShownDate").and_then(date_of).is_none_or(|d| d + Duration::days(EDGE_MIN_DAYS) < now)
            }
            _ => true,
        };
        if visible {
            shown.push((id, category));
        }
    }
    if changed {
        let _ = state.store.save_config_object(acct.id, KEY, read, st, ex_store::Shape::Record(&[]), &[]).await;
    }
    if shown.is_empty() {
        return json!({"Identities": null, "UnseenItems": null});
    }
    json!({"Identities": shown.iter().map(|s| s.0).collect::<Vec<_>>(), "UnseenItems": shown.iter().map(|&(id, c)| json!({"Category": c, "Id": id})).collect::<Vec<_>>()})
}

/// `UpdateLightning(request)`: the client showed these tips. The answer is `true`.
pub async fn update_lightning(r: &Req, acct: &Account, req: &Value) -> Answer {
    let o = req.get("request").filter(|v| v.is_object()).unwrap_or(req);
    let Some(list) = o["Identities"].as_array() else {
        return Answer::Fault("ArgumentNullException", "Value cannot be null.\r\nParameter name: source");
    };
    let mut ids: Vec<i64> = Vec::new();
    for v in list.iter().take(MAX_IDENTITIES) {
        match v {
            Value::Number(n) => ids.extend(n.as_i64()),
            // An enum name, as a client of the data contract could send it.
            Value::String(s) => match s.parse::<i64>() {
                Ok(n) => ids.push(n),
                Err(_) => return Answer::Fault("SerializationException", "The request could not be read."),
            },
            _ => return Answer::Fault("SerializationException", "The request could not be read."),
        }
    }
    let Ok(Some(stored)) = r.state.store.get_config(acct.id, KEY).await else { return Answer::Json(json!(true)) };
    let mut st = object_of(Some(stored));
    let read = st.clone();
    let mut removed: Vec<i64> = st.get("Removed").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_i64).collect()).unwrap_or_default();
    let mut last_shown = object_of(st.remove("LastShownDate"));
    let mut begins = object_of(st.remove("BeginRollingDate"));
    let now = now_text();
    for &(id, category, rolling, removes) in ITEMS {
        if !ids.contains(&id) {
            continue;
        }
        // `OwaLightningConfigurableItem.OnUpdate`.
        last_shown.insert(category.to_owned(), json!(now));
        if rolling {
            // `RollingDaysConfigurableItem.InternalOnUpdate`.
            begins.insert(category.to_owned(), json!(now));
        }
        match id {
            CLIENT_OPT_IN_FRE => {
                let n = count(&st, "ClientOptInFREShownCount") + 1;
                st.insert("ClientOptInFREShownCount".into(), json!(n));
            }
            EDGE_PROMOTION => {
                let n = count(&st, "EdgePromotionTotalShownCount") + 1;
                st.insert("EdgePromotionTotalShownCount".into(), json!(n));
                st.insert("EdgePromotionLastShownDate".into(), json!(now));
            }
            _ => {}
        }
        if removes && !removed.contains(&id) {
            removed.push(id);
        }
    }
    st.insert("LastShownDate".into(), Value::Object(last_shown));
    st.insert("BeginRollingDate".into(), Value::Object(begins));
    st.insert("Removed".into(), json!(removed));
    let shape = ex_store::Shape::Record(&[("LastShownDate", ex_store::Shape::Record(&[])), ("BeginRollingDate", ex_store::Shape::Record(&[]))]);
    if r.state.store.save_config_object(acct.id, KEY, read, st, shape, &[]).await.is_err() {
        return Answer::Fault("StorageTransientException", "An internal server error occurred. The operation failed.");
    }
    Answer::Json(json!(true))
}
