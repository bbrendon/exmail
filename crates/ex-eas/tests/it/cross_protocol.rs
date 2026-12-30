//! Items created through one protocol must read correctly through the other: EWS calendar items and
//! contacts through ActiveSync Sync, and ActiveSync Adds through EWS GetItem (shared model in `ex-pim`).

use axum::{
    Router,
    body::Body,
    http::{Request, header},
};
use base64::Engine;
use ex_core::Config;
use ex_http::AppState;
use ex_store::Store;
use ex_wbxml::{
    Element, decode, encode,
    tags::{airsync as a, airsyncbase as ab, calendar as cal, contacts as co, contacts2 as co2, folderhierarchy as fh},
};
use std::sync::Arc;
use tower::ServiceExt;

const NS: &str = r#"xmlns:s="http://schemas.xmlsoap.org/soap/envelope/" xmlns:m="http://schemas.microsoft.com/exchange/services/2006/messages" xmlns:t="http://schemas.microsoft.com/exchange/services/2006/types""#;

struct Env {
    _dir: tempfile::TempDir,
    eas: Router,
    ews: Router,
}

async fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let hash = ex_auth::hash_password("secret");
    let bob = store.create_account("bob@example.com", "Bob", Some(&hash)).await.unwrap();
    let config = Config {
        hostname: "mail.example.com".into(),
        domains: vec!["example.com".into()],
        data_dir: dir.path().to_path_buf(),
        listen: Default::default(),
        tls: None,
        storage: Default::default(),
        ldap: None,
        proxy: Default::default(),
        antispam: Default::default(),
        dns: Default::default(),
        owa: Default::default(),
        address_book: Default::default(),
        ecp: Default::default(),
        oidc: None,
        kerberos: None,
        webmail: Default::default(),
        logging: Default::default(),
        activesync: Default::default(),
        eas_client_cert: Default::default(),
    };
    let state = AppState { config: Arc::new(config), store, tls: None };
    let s1 = state.clone();
    let eas = Router::new().fallback(move |req: axum::extract::Request| {
        let state = s1.clone();
        async move { ex_eas::handle(state, req).await }
    });
    let ews = Router::new().fallback(move |req: axum::extract::Request| {
        let state = state.clone();
        async move { ex_ews::handle(state, req).await }
    });
    let _ = bob;
    Env { _dir: dir, eas, ews }
}

fn basic() -> String {
    format!("Basic {}", base64::engine::general_purpose::STANDARD.encode("bob@example.com:secret"))
}

fn t(tag: ex_wbxml::Tag, v: impl ToString) -> Element {
    Element::text(tag, v)
}

impl Env {
    async fn eas_cmd(&self, cmd: &str, body: &Element) -> Element {
        let req = Request::builder()
            .method("POST")
            .uri(format!("/Microsoft-Server-ActiveSync?Cmd={cmd}&User=bob@example.com&DeviceId=DEV1&DeviceType=iPhone"))
            .header(header::AUTHORIZATION, basic())
            .header("MS-ASProtocolVersion", "14.1")
            .header(header::CONTENT_TYPE, "application/vnd.ms-sync.wbxml")
            .body(Body::from(encode(body)))
            .unwrap();
        let r = self.eas.clone().oneshot(req).await.unwrap();
        assert_eq!(r.status(), 200);
        let bytes = axum::body::to_bytes(r.into_body(), 1 << 26).await.unwrap();
        decode(&bytes).unwrap()
    }

    async fn ews_call(&self, body: &str) -> String {
        let xml = format!(
            r#"<?xml version="1.0" encoding="utf-8"?><s:Envelope {NS}><s:Header><t:RequestServerVersion Version="Exchange2013_SP1"/></s:Header><s:Body>{body}</s:Body></s:Envelope>"#
        );
        let req = Request::builder()
            .method("POST")
            .uri("/EWS/Exchange.asmx")
            .header(header::AUTHORIZATION, basic())
            .header(header::CONTENT_TYPE, "text/xml; charset=utf-8")
            .body(Body::from(xml))
            .unwrap();
        let r = self.ews.clone().oneshot(req).await.unwrap();
        assert_eq!(r.status(), 200);
        String::from_utf8(axum::body::to_bytes(r.into_body(), 1 << 26).await.unwrap().to_vec()).unwrap()
    }

    /// Short ids of the EAS folders by display name.
    async fn eas_folders(&self) -> std::collections::HashMap<String, String> {
        let r = self.eas_cmd("FolderSync", &Element::new(fh::FOLDER_SYNC).with(t(fh::SYNC_KEY, "0"))).await;
        r.find(fh::CHANGES)
            .unwrap()
            .find_all(fh::ADD)
            .map(|f| (f.text_of(fh::DISPLAY_NAME).unwrap().to_owned(), f.text_of(fh::SERVER_ID).unwrap().to_owned()))
            .collect()
    }

    /// Full initial sync of a collection: the Add commands' (ServerId, ApplicationData).
    async fn eas_sync_all(&self, id: &str) -> (String, Vec<(String, Element)>) {
        let coll = |key: &str| {
            Element::new(a::COLLECTION)
                .with(t(a::SYNC_KEY, key))
                .with(t(a::COLLECTION_ID, id))
                .with(t(a::GET_CHANGES, 1))
                .with(Element::new(a::OPTIONS).with(Element::new(ab::BODY_PREFERENCE).with(t(ab::TYPE, 2)).with(t(ab::TRUNCATION_SIZE, 5000))))
        };
        let sync = |c: Element| Element::new(a::SYNC).with(Element::new(a::COLLECTIONS).with(c));
        let r = self.eas_cmd("Sync", &sync(coll("0"))).await;
        let key = r.find(a::COLLECTIONS).unwrap().find(a::COLLECTION).unwrap().text_of(a::SYNC_KEY).unwrap().to_owned();
        let r = self.eas_cmd("Sync", &sync(coll(&key))).await;
        let c = r.find(a::COLLECTIONS).unwrap().find(a::COLLECTION).unwrap();
        let key = c.text_of(a::SYNC_KEY).unwrap().to_owned();
        let items = c
            .find(a::COMMANDS)
            .map(|cmds| {
                cmds.find_all(a::ADD).map(|add| (add.text_of(a::SERVER_ID).unwrap().to_owned(), add.find(a::APPLICATION_DATA).unwrap().clone())).collect()
            })
            .unwrap_or_default();
        (key, items)
    }

    /// EWS ItemIds in a distinguished folder, newest last.
    async fn ews_item_ids(&self, folder: &str) -> Vec<String> {
        let x = self
            .ews_call(&format!(
                r#"<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape></m:ItemShape><m:ParentFolderIds><t:DistinguishedFolderId Id="{folder}"/></m:ParentFolderIds></m:FindItem>"#
            ))
            .await;
        x.split("<t:ItemId Id=\"").skip(1).map(|s| s.split('"').next().unwrap().to_owned()).collect()
    }

    async fn ews_get(&self, id: &str) -> String {
        self.ews_call(&format!(
            r#"<m:GetItem><m:ItemShape><t:BaseShape>AllProperties</t:BaseShape></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#
        ))
        .await
    }
}

#[tokio::test]
async fn ews_calendar_item_and_contact_appear_in_activesync() {
    let e = env().await;
    let r = e
        .ews_call(
            r#"<m:CreateItem SendMeetingInvitations="SendToNone"><m:SavedItemFolderId><t:DistinguishedFolderId Id="calendar"/></m:SavedItemFolderId><m:Items>
<t:CalendarItem><t:Subject>Team sync</t:Subject><t:Sensitivity>Private</t:Sensitivity><t:Body BodyType="HTML">&lt;b&gt;agenda&lt;/b&gt;</t:Body>
<t:Categories><t:String>Work</t:String></t:Categories><t:ReminderIsSet>true</t:ReminderIsSet><t:ReminderMinutesBeforeStart>15</t:ReminderMinutesBeforeStart>
<t:Start>2026-12-07T09:00:00Z</t:Start><t:End>2026-12-07T10:00:00Z</t:End><t:IsAllDayEvent>false</t:IsAllDayEvent><t:LegacyFreeBusyStatus>OOF</t:LegacyFreeBusyStatus>
<t:Location>Room 4</t:Location>
<t:RequiredAttendees><t:Attendee><t:Mailbox><t:Name>Ann</t:Name><t:EmailAddress>ann@example.com</t:EmailAddress></t:Mailbox></t:Attendee></t:RequiredAttendees>
<t:OptionalAttendees><t:Attendee><t:Mailbox><t:Name>Cy</t:Name><t:EmailAddress>cy@example.org</t:EmailAddress></t:Mailbox></t:Attendee></t:OptionalAttendees>
<t:Recurrence><t:WeeklyRecurrence><t:Interval>2</t:Interval><t:DaysOfWeek>Monday Wednesday</t:DaysOfWeek></t:WeeklyRecurrence><t:NumberedRecurrence><t:StartDate>2026-12-07Z</t:StartDate><t:NumberOfOccurrences>8</t:NumberOfOccurrences></t:NumberedRecurrence></t:Recurrence>
<t:StartTimeZone Id="W. Europe Standard Time"/></t:CalendarItem></m:Items></m:CreateItem>"#,
        )
        .await;
    assert!(r.contains("NoError"), "{r}");
    let r = e
        .ews_call(
            r#"<m:CreateItem><m:SavedItemFolderId><t:DistinguishedFolderId Id="contacts"/></m:SavedItemFolderId><m:Items>
<t:Contact><t:FileAs>Lee, Ann</t:FileAs><t:GivenName>Ann</t:GivenName><t:Surname>Lee</t:Surname><t:CompanyName>Acme</t:CompanyName><t:JobTitle>CTO</t:JobTitle>
<t:EmailAddresses><t:Entry Key="EmailAddress1">ann@acme.test</t:Entry><t:Entry Key="EmailAddress2">ann@home.test</t:Entry></t:EmailAddresses>
<t:PhoneNumbers><t:Entry Key="MobilePhone">+47 555 0100</t:Entry><t:Entry Key="BusinessPhone">+47 555 0101</t:Entry></t:PhoneNumbers>
<t:PhysicalAddresses><t:Entry Key="Home"><t:Street>Main St 1</t:Street><t:City>Oslo</t:City><t:CountryOrRegion>Norway</t:CountryOrRegion><t:PostalCode>0150</t:PostalCode></t:Entry></t:PhysicalAddresses>
<t:Categories><t:String>VIP</t:String></t:Categories></t:Contact></m:Items></m:CreateItem>"#,
        )
        .await;
    assert!(r.contains("NoError"), "{r}");

    let folders = e.eas_folders().await;
    let (_, items) = e.eas_sync_all(&folders["Calendar"]).await;
    assert_eq!(items.len(), 1);
    let c = &items[0].1;
    assert_eq!(c.text_of(cal::SUBJECT), Some("Team sync"));
    assert_eq!(c.text_of(cal::START_TIME), Some("20261207T090000Z"));
    assert_eq!(c.text_of(cal::END_TIME), Some("20261207T100000Z"));
    assert_eq!(c.text_of(cal::ALL_DAY_EVENT), Some("0"));
    assert_eq!(c.text_of(cal::LOCATION), Some("Room 4"));
    assert_eq!(c.text_of(cal::BUSY_STATUS), Some("3"));
    assert_eq!(c.text_of(cal::SENSITIVITY), Some("2"));
    assert_eq!(c.text_of(cal::REMINDER), Some("15"));
    assert!(!c.text_of(cal::UID).unwrap().is_empty());
    assert_eq!(c.find(cal::CATEGORIES).unwrap().find(cal::CATEGORY).and_then(|x| x.as_str()), Some("Work"));
    let body = c.find(ab::BODY).unwrap();
    // Exchange (lab): an HTML body is served as a regenerated document around the fragment.
    assert_eq!(body.text_of(ab::TYPE), Some("2"));
    assert!(body.text_of(ab::DATA).unwrap().contains("<body>\r\n<b>agenda</b>\r\n</body>"));
    let attendees: Vec<(&str, &str)> =
        c.find(cal::ATTENDEES).unwrap().find_all(cal::ATTENDEE).map(|a| (a.text_of(cal::EMAIL).unwrap(), a.text_of(cal::ATTENDEE_TYPE).unwrap())).collect();
    assert_eq!(attendees, vec![("ann@example.com", "1"), ("cy@example.org", "2")]);
    let rec = c.find(cal::RECURRENCE).unwrap();
    assert_eq!(rec.text_of(cal::TYPE), Some("1"));
    assert_eq!(rec.text_of(cal::INTERVAL), Some("2"));
    assert_eq!(rec.text_of(cal::DAY_OF_WEEK), Some("10")); // Monday (2) + Wednesday (8)
    assert_eq!(rec.text_of(cal::OCCURRENCES), Some("8"));
    assert!(c.text_of(cal::TIME_ZONE).unwrap().len() > 200);

    let (_, items) = e.eas_sync_all(&folders["Contacts"]).await;
    assert_eq!(items.len(), 1);
    let c = &items[0].1;
    assert_eq!(c.text_of(co::FIRST_NAME), Some("Ann"));
    assert_eq!(c.text_of(co::LAST_NAME), Some("Lee"));
    assert_eq!(c.text_of(co::FILE_AS), Some("Lee, Ann"));
    assert_eq!(c.text_of(co::COMPANY_NAME), Some("Acme"));
    assert_eq!(c.text_of(co::JOB_TITLE), Some("CTO"));
    assert_eq!(c.text_of(co::EMAIL1_ADDRESS), Some("\"ann@acme.test\" <ann@acme.test>"));
    assert_eq!(c.text_of(co::EMAIL2_ADDRESS), Some("\"ann@home.test\" <ann@home.test>"));
    assert_eq!(c.text_of(co::MOBILE_PHONE_NUMBER), Some("+47 555 0100"));
    assert_eq!(c.text_of(co::BUSINESS_PHONE_NUMBER), Some("+47 555 0101"));
    assert_eq!(c.text_of(co::HOME_ADDRESS_STREET), Some("Main St 1"));
    assert_eq!(c.text_of(co::HOME_ADDRESS_CITY), Some("Oslo"));
    assert_eq!(c.text_of(co::HOME_ADDRESS_COUNTRY), Some("Norway"));
    assert_eq!(c.text_of(co::HOME_ADDRESS_POSTAL_CODE), Some("0150"));
    assert_eq!(c.find(co::CATEGORIES).unwrap().find(co::CATEGORY).and_then(|x| x.as_str()), Some("VIP"));
}

#[tokio::test]
async fn activesync_add_is_readable_through_ews() {
    let e = env().await;
    let folders = e.eas_folders().await;
    let sync_add = |id: &str, key: &str, add: Element| {
        Element::new(a::SYNC).with(
            Element::new(a::COLLECTIONS).with(
                Element::new(a::COLLECTION)
                    .with(t(a::SYNC_KEY, key))
                    .with(t(a::COLLECTION_ID, id))
                    .with(Element::new(a::COMMANDS).with(Element::new(a::ADD).with(t(a::CLIENT_ID, "c1")).with(add))),
            ),
        )
    };
    let prime = |id: String| {
        let e = &e;
        async move {
            let r = e.eas_cmd("Sync", &Element::new(a::SYNC).with(Element::new(a::COLLECTIONS).with(Element::new(a::COLLECTION).with(t(a::SYNC_KEY, "0")).with(t(a::COLLECTION_ID, &id))))).await;
            r.find(a::COLLECTIONS).unwrap().find(a::COLLECTION).unwrap().text_of(a::SYNC_KEY).unwrap().to_owned()
        }
    };
    let cal_id = folders["Calendar"].clone();
    let key = prime(cal_id.clone()).await;
    let appt = Element::new(a::APPLICATION_DATA)
        .with(t(cal::TIME_ZONE, "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=="))
        .with(t(cal::SUBJECT, "Dentist"))
        .with(t(cal::START_TIME, "20261208T143000Z"))
        .with(t(cal::END_TIME, "20261208T153000Z"))
        .with(t(cal::LOCATION, "Clinic"))
        .with(t(cal::ALL_DAY_EVENT, 0))
        .with(t(cal::BUSY_STATUS, 1))
        .with(t(cal::SENSITIVITY, 1))
        .with(t(cal::REMINDER, 30))
        .with(t(cal::ORGANIZER_NAME, "Bob"))
        .with(t(cal::ORGANIZER_EMAIL, "bob@example.com"))
        .with(Element::new(cal::ATTENDEES).with(
            Element::new(cal::ATTENDEE).with(t(cal::EMAIL, "ann@example.com")).with(t(cal::NAME, "Ann")).with(t(cal::ATTENDEE_TYPE, 1)).with(t(cal::ATTENDEE_STATUS, 3)),
        ))
        .with(Element::new(cal::CATEGORIES).with(t(cal::CATEGORY, "Health")))
        .with(
            Element::new(cal::RECURRENCE)
                .with(t(cal::TYPE, 3))
                .with(t(cal::INTERVAL, 1))
                .with(t(cal::DAY_OF_WEEK, 4))
                .with(t(cal::WEEK_OF_MONTH, 2))
                .with(t(cal::UNTIL, "20270101T000000Z")),
        )
        .with(Element::new(ab::BODY).with(t(ab::TYPE, 1)).with(t(ab::DATA, "bring card")));
    let r = e.eas_cmd("Sync", &sync_add(&cal_id, &key, appt)).await;
    let resp = r.find(a::COLLECTIONS).unwrap().find(a::COLLECTION).unwrap().find(a::RESPONSES).unwrap().find(a::ADD).unwrap();
    assert_eq!(resp.text_of(a::STATUS), Some("1"));

    let ids = e.ews_item_ids("calendar").await;
    assert_eq!(ids.len(), 1, "one calendar item");
    let x = e.ews_get(&ids[0]).await;
    assert!(x.contains("<t:Subject>Dentist</t:Subject>"), "{x}");
    assert!(x.contains("<t:Start>2026-12-08T14:30:00Z</t:Start>") && x.contains("<t:End>2026-12-08T15:30:00Z</t:End>"), "{x}");
    assert!(x.contains("<t:Location>Clinic</t:Location>"), "{x}");
    assert!(x.contains("<t:LegacyFreeBusyStatus>Tentative</t:LegacyFreeBusyStatus>"), "{x}");
    assert!(x.contains("<t:Sensitivity>Personal</t:Sensitivity>"), "{x}");
    assert!(x.contains("<t:IsAllDayEvent>false</t:IsAllDayEvent>"), "{x}");
    assert!(x.contains("<t:ReminderMinutesBeforeStart>30</t:ReminderMinutesBeforeStart>") || x.contains("<t:ReminderIsSet>true</t:ReminderIsSet>"), "{x}");
    assert!(x.contains("<t:Organizer><t:Mailbox><t:Name>Bob</t:Name><t:EmailAddress>bob@example.com</t:EmailAddress>"), "{x}");
    assert!(x.contains("<t:RequiredAttendees>") && x.contains("ann@example.com") && x.contains("<t:ResponseType>Accept</t:ResponseType>"), "{x}");
    assert!(x.contains("<t:RelativeMonthlyRecurrence><t:Interval>1</t:Interval><t:DaysOfWeek>Tuesday</t:DaysOfWeek><t:DayOfWeekIndex>Second</t:DayOfWeekIndex></t:RelativeMonthlyRecurrence>"), "{x}");
    assert!(x.contains("<t:EndDateRecurrence><t:StartDate>2026-12-08Z</t:StartDate><t:EndDate>2027-01-01Z</t:EndDate></t:EndDateRecurrence>"), "{x}");
    assert!(x.contains("<t:Body BodyType=\"Text\" IsTruncated=\"false\">bring card</t:Body>"), "{x}");
    assert!(x.contains("<t:String>Health</t:String>"), "{x}");
    assert!(x.contains("<t:UID>"), "{x}");

    // Contact.
    let contacts_id = folders["Contacts"].clone();
    let key = prime(contacts_id.clone()).await;
    let contact = Element::new(a::APPLICATION_DATA)
        .with(t(co::FIRST_NAME, "Bo"))
        .with(t(co::LAST_NAME, "Chan"))
        .with(t(co::FILE_AS, "Chan, Bo"))
        .with(t(co::COMPANY_NAME, "Initech"))
        .with(t(co::EMAIL1_ADDRESS, "bo@initech.test"))
        .with(t(co::MOBILE_PHONE_NUMBER, "555-0100"))
        .with(t(co::HOME_FAX_NUMBER, "555-0199"))
        .with(t(co::BUSINESS_ADDRESS_CITY, "Bergen"))
        .with(t(co::BUSINESS_ADDRESS_POSTAL_CODE, "5003"))
        .with(t(co2::IM_ADDRESS, "bo@im.test"))
        .with(t(co::YOMI_FIRST_NAME, "Boh"))
        .with(Element::new(co::CATEGORIES).with(t(co::CATEGORY, "Friends")));
    let r = e.eas_cmd("Sync", &sync_add(&contacts_id, &key, contact)).await;
    assert_eq!(r.find(a::COLLECTIONS).unwrap().find(a::COLLECTION).unwrap().find(a::RESPONSES).unwrap().find(a::ADD).unwrap().text_of(a::STATUS), Some("1"));
    let ids = e.ews_item_ids("contacts").await;
    assert_eq!(ids.len(), 1);
    let x = e.ews_get(&ids[0]).await;
    assert!(x.contains("<t:FileAs>Chan, Bo</t:FileAs>") && x.contains("<t:GivenName>Bo</t:GivenName>") && x.contains("<t:Surname>Chan</t:Surname>"), "{x}");
    assert!(x.contains("<t:CompanyName>Initech</t:CompanyName>"), "{x}");
    assert!(x.contains(r#"<t:Entry Key="EmailAddress1" Name="bo@initech.test" RoutingType="SMTP" MailboxType="Contact">bo@initech.test</t:Entry>"#), "{x}");
    assert!(x.contains(r#"<t:Entry Key="MobilePhone">555-0100</t:Entry>"#) && x.contains(r#"<t:Entry Key="HomeFax">555-0199</t:Entry>"#), "{x}");
    assert!(x.contains(r#"<t:Entry Key="Business"><t:City>Bergen</t:City><t:PostalCode>5003</t:PostalCode></t:Entry>"#) || (x.contains("<t:City>Bergen</t:City>") && x.contains("<t:PostalCode>5003</t:PostalCode>")), "{x}");
    assert!(x.contains(r#"<t:Entry Key="ImAddress1">bo@im.test</t:Entry>"#), "{x}");
    assert!(x.contains("<t:String>Friends</t:String>"), "{x}");

    // An EWS update keeps what EWS does not know (the ActiveSync-only Yomi name survives).
    let x = e
        .ews_call(&format!(
            r#"<m:UpdateItem ConflictResolution="AlwaysOverwrite"><m:ItemChanges><t:ItemChange><t:ItemId Id="{}"/><t:Updates><t:SetItemField><t:FieldURI FieldURI="contacts:JobTitle"/><t:Contact><t:JobTitle>Lead</t:JobTitle></t:Contact></t:SetItemField></t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>"#,
            ids[0]
        ))
        .await;
    assert!(x.contains("NoError"), "{x}");
    let folders2 = e.eas_folders().await;
    let (_, items) = e.eas_sync_all(&folders2["Contacts"]).await;
    let c = &items[0].1;
    assert_eq!(c.text_of(co::JOB_TITLE), Some("Lead"));
    assert_eq!(c.text_of(co::YOMI_FIRST_NAME), Some("Boh"));
    assert_eq!(c.text_of(co::MOBILE_PHONE_NUMBER), Some("555-0100"));
}
