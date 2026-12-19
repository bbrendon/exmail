use crate::{Body, PimAttachment, props_methods};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PostalAddress {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub street: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub city: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub state: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub postal_code: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub country: String,
}

impl PostalAddress {
    pub fn is_empty(&self) -> bool {
        self.street.is_empty() && self.city.is_empty() && self.state.is_empty() && self.postal_code.is_empty() && self.country.is_empty()
    }
}

/// A contact. Map keys use the Exchange (EWS) names so both protocols agree on them:
///
/// * `emails`: `EmailAddress1` .. `EmailAddress3`
/// * `phones`: `BusinessPhone`, `BusinessPhone2`, `BusinessFax`, `HomePhone`, `HomePhone2`, `HomeFax`,
///   `MobilePhone`, `CarPhone`, `Pager`, `RadioPhone`, `AssistantPhone`, `CompanyMainPhone`, `OtherTelephone`, ...
/// * `addresses`: `Home`, `Business`, `Other`
/// * `im`: `ImAddress1` .. `ImAddress3`
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Contact {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub file_as: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub display_name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub given_name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub middle_name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub surname: String,
    /// Name prefix ("Dr.").
    #[serde(skip_serializing_if = "String::is_empty")]
    pub prefix: String,
    /// Name suffix ("Jr.").
    #[serde(skip_serializing_if = "String::is_empty")]
    pub suffix: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub nickname: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub initials: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub company_name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub department: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub job_title: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub office_location: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub profession: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub manager: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub assistant_name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub spouse_name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub web_page: String,
    pub birthday: Option<DateTime<Utc>>,
    pub anniversary: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub emails: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub phones: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub addresses: BTreeMap<String, PostalAddress>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub im: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub categories: Vec<String>,
    /// Base64 photo.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub picture: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<Body>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<PimAttachment>,
    /// Fields this model does not know (protocol specific elements kept as they came).
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

props_methods!(Contact);

impl Contact {
    /// A short display name: FileAs, DisplayName, or "Given Surname".
    pub fn display(&self) -> String {
        for s in [&self.file_as, &self.display_name] {
            if !s.trim().is_empty() {
                return s.trim().to_owned();
            }
        }
        format!("{} {}", self.given_name, self.surname).trim().to_owned()
    }

    /// All e-mail addresses, in key order.
    pub fn email_addresses(&self) -> Vec<String> {
        self.emails.values().filter(|e| !e.is_empty()).cloned().collect()
    }
}
