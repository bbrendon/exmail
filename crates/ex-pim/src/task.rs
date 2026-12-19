use crate::{Body, Importance, PimAttachment, Recurrence, Sensitivity, props_methods};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Task {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub subject: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<Body>,
    pub start: Option<DateTime<Utc>>,
    pub due: Option<DateTime<Utc>>,
    pub complete: bool,
    pub completed_at: Option<DateTime<Utc>>,
    pub importance: Importance,
    pub sensitivity: Sensitivity,
    pub reminder: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub categories: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recurrence: Option<Recurrence>,
    /// Recurrence regenerates after completion instead of on a fixed schedule.
    pub regenerate: bool,
    /// Minutes of work done and expected.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actual_work: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_work: Option<i64>,
    #[serde(skip_serializing_if = "is_zero")]
    pub change_count: u32,
    /// `ReminderIsSet` was written as false (completing a task does): the reminder time stays, the flag reads false.
    #[serde(skip_serializing_if = "is_false")]
    pub reminder_off: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<PimAttachment>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

props_methods!(Task);

fn is_zero(n: &u32) -> bool {
    *n == 0
}

fn is_false(b: &bool) -> bool {
    !*b
}
