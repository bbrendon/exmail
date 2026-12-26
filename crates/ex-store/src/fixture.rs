//! A large generated mailbox for the performance benches (`#[ignore]` tests in the protocol crates) and the
//! equivalence tests. It goes through the store's import API (`append_message`, `create_item`) the way
//! `exmail-migrate` does. Not used by the server.

use crate::{Flags, FolderRole, NewItem, Result, Store};
use chrono::{DateTime, Duration, TimeZone, Utc};
use std::path::Path;

/// Shape of the generated mailbox.
#[derive(Debug, Clone)]
pub struct FixtureSpec {
    pub inbox: usize,
    pub sent: usize,
    pub calendar: usize,
    /// Messages in other mail folders (Archive, Deleted Items).
    pub other: usize,
    pub seed: u64,
}

impl FixtureSpec {
    /// The first migrated mailbox: about 102,000 items.
    pub fn full() -> Self {
        Self {
            inbox: 46_404,
            sent: 16_600,
            calendar: 13_900,
            other: 25_000,
            seed: 7,
        }
    }
    pub fn small() -> Self {
        Self {
            inbox: 400,
            sent: 150,
            calendar: 60,
            other: 100,
            seed: 3,
        }
    }
}

/// What the generator made.
#[derive(Debug, Clone)]
pub struct Fixture {
    pub address: String,
    pub account_id: i64,
    pub inbox: i64,
    pub sent: i64,
    pub calendar: i64,
    pub archive: i64,
    pub deleted: i64,
    /// The subject of a conversation with many messages.
    pub big_conversation_subject: String,
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
    fn pick<'a>(&mut self, v: &[&'a str]) -> &'a str {
        v[self.below(v.len())]
    }
}

const TOPICS: &[&str] = &[
    "Quarterly budget review",
    "Invoice 40213 overdue",
    "Project Falcon status",
    "Lunch on Friday?",
    "Contract renewal",
    "Server maintenance window",
    "Your order has shipped",
    "Meeting notes",
    "Travel itinerary",
    "Security update required",
    "Weekly report",
    "Customer escalation",
    "New hire onboarding",
    "Holiday schedule",
    "Re-org announcement",
    "Offsite planning",
    "Insurance claim",
    "Support ticket",
    "Training session",
    "Price list update",
];
const FIRST: &[&str] = &[
    "Alice", "Bob", "Carol", "Dave", "Erin", "Frank", "Grace", "Heidi", "Ivan", "Judy", "Mallory",
    "Niaj", "Olivia", "Peggy", "Rupert", "Sybil", "Trent", "Victor",
];
const LAST: &[&str] = &[
    "Anders", "Baker", "Chen", "Dietrich", "Evans", "Fischer", "Garcia", "Hansen", "Ito", "Jones",
    "Keller", "Lopez", "Meyer", "Novak",
];
const DOMAINS: &[&str] = &[
    "example.com",
    "contoso.test",
    "fabrikam.test",
    "northwind.test",
    "partner.test",
];
const WORDS: &[&str] = &[
    "please", "find", "attached", "the", "latest", "numbers", "for", "review", "before", "our",
    "call", "tomorrow", "we", "need", "to", "agree", "on", "scope", "and", "timeline", "thanks",
    "regards", "budget", "forecast", "delivery", "customer", "contract", "schedule", "update",
    "meeting", "follow", "up", "action", "items", "deadline", "approval",
];

fn sentence(r: &mut Rng, n: usize) -> String {
    (0..n).map(|_| r.pick(WORDS)).collect::<Vec<_>>().join(" ")
}

fn person(r: &mut Rng) -> (String, String) {
    let (f, l) = (r.pick(FIRST), r.pick(LAST));
    (
        format!("{f} {l}"),
        format!(
            "{}.{}@{}",
            f.to_lowercase(),
            l.to_lowercase(),
            r.pick(DOMAINS)
        ),
    )
}

struct Planned {
    folder: i64,
    raw: Vec<u8>,
    flags: Flags,
    keywords: Vec<String>,
    received: DateTime<Utc>,
}

/// Builds the mailbox in `dir` and returns the store and its description. A directory that already holds a
/// finished fixture (`fixture.json`) is only opened.
pub async fn build(
    dir: &Path,
    spec: &FixtureSpec,
    password_hash: &str,
) -> Result<(Store, Fixture)> {
    let marker = dir.join("fixture.json");
    let store = Store::open(dir).await?;
    if let Ok(text) = std::fs::read_to_string(&marker) {
        let v: serde_json::Value = serde_json::from_str(&text)?;
        let g = |k: &str| v[k].as_i64().unwrap_or_default();
        return Ok((
            store,
            Fixture {
                address: v["address"].as_str().unwrap_or_default().to_owned(),
                account_id: g("account_id"),
                inbox: g("inbox"),
                sent: g("sent"),
                calendar: g("calendar"),
                archive: g("archive"),
                deleted: g("deleted"),
                big_conversation_subject: v["big"].as_str().unwrap_or_default().to_owned(),
            },
        ));
    }
    let address = "perf@example.test".to_owned();
    let acct = store
        .create_account(&address, "Perf User", Some(password_hash))
        .await?;
    let f = populate(&store, acct.id, &address, spec).await?;
    std::fs::write(
        &marker,
        serde_json::json!({ "address": f.address, "account_id": f.account_id, "inbox": f.inbox, "sent": f.sent, "calendar": f.calendar, "archive": f.archive, "deleted": f.deleted, "big": f.big_conversation_subject }).to_string(),
    )?;
    Ok((store, f))
}

/// Fills an existing mailbox (`address` is its primary address) with the generated items.
pub async fn populate(
    store: &Store,
    aid: i64,
    address: &str,
    spec: &FixtureSpec,
) -> Result<Fixture> {
    let address = address.to_owned();
    let inbox = store.folder_by_role(aid, FolderRole::Inbox).await?.id;
    let sent = store.folder_by_role(aid, FolderRole::SentItems).await?.id;
    let calendar = store.folder_by_role(aid, FolderRole::Calendar).await?.id;
    let deleted = store
        .folder_by_role(aid, FolderRole::DeletedItems)
        .await?
        .id;
    let root = store.folder_by_role(aid, FolderRole::Root).await?.id;
    let archive = store
        .create_folder(aid, root, "Archive", "IPF.Note")
        .await?
        .id;

    let mut r = Rng(spec.seed | 1);
    let now = Utc.with_ymd_and_hms(2026, 12, 1, 12, 0, 0).unwrap();
    let mut plan: Vec<Planned> = Vec::new();
    let (mut n_in, mut n_sent, mut n_other) = (0usize, 0usize, 0usize);
    let mut big = String::new();
    let mut conv_no = 0usize;
    let total_mail = spec.inbox + spec.sent + spec.other;
    while n_in + n_sent + n_other < total_mail {
        conv_no += 1;
        // Conversation sizes 1..=30, mostly small.
        let len = match r.below(10) {
            0..=4 => 1 + r.below(2),
            5..=7 => 2 + r.below(5),
            8 => 5 + r.below(10),
            _ => 10 + r.below(21),
        };
        let topic = format!("{} #{conv_no}", r.pick(TOPICS));
        let (name, addr) = person(&mut r);
        let start =
            now - Duration::days(r.below(1800) as i64) - Duration::seconds(r.below(86_400) as i64);
        let mut prev_id: Option<String> = None;
        let mut t = start;
        for k in 0..len {
            // Replies from the mailbox owner go to Sent Items, the others to the Inbox (some archived or deleted).
            let mine = k > 0 && r.below(3) == 0;
            let want = if mine {
                1
            } else {
                [0, 0, 0, 0, 2, 3][r.below(6)]
            };
            let (n, cap, id) = match want {
                0 => (&mut n_in, spec.inbox, inbox),
                1 => (&mut n_sent, spec.sent, sent),
                2 => (&mut n_other, spec.other, archive),
                _ => (&mut n_other, spec.other, deleted),
            };
            let folder = if *n < cap {
                *n += 1;
                id
            } else if n_in < spec.inbox {
                // The wanted folder is full: fall back to any folder with room.
                n_in += 1;
                inbox
            } else if n_sent < spec.sent {
                n_sent += 1;
                sent
            } else {
                n_other += 1;
                archive
            };
            t += Duration::minutes(1 + r.below(60 * 24) as i64);
            if t > now {
                t = now - Duration::seconds(r.below(3600) as i64);
            }
            let subject = if k == 0 {
                topic.clone()
            } else {
                format!("{} {topic}", if r.below(5) == 0 { "FW:" } else { "RE:" })
            };
            let mid = format!(
                "<c{conv_no}.m{k}.{:x}@{}>",
                r.next() & 0xffff_ffff,
                if mine {
                    "example.test"
                } else {
                    "mail.partner.test"
                }
            );
            let (from, to) = if mine {
                (format!("Perf User <{address}>"), format!("{name} <{addr}>"))
            } else {
                (format!("{name} <{addr}>"), format!("Perf User <{address}>"))
            };
            let words = 40 + r.below(250);
            let mut body = String::new();
            for _ in 0..words / 12 {
                body.push_str(&sentence(&mut r, 12));
                body.push_str(".\r\n");
            }
            let mut raw = format!(
                "From: {from}\r\nTo: {to}\r\nSubject: {subject}\r\nMessage-ID: {mid}\r\nDate: {}\r\nMIME-Version: 1.0\r\n",
                t.format("%a, %d %b %Y %H:%M:%S +0000")
            );
            if let Some(p) = &prev_id {
                raw.push_str(&format!("In-Reply-To: {p}\r\nReferences: {p}\r\n"));
            }
            if r.below(10) == 0 {
                let n = 8_000 + r.below(40_000);
                let chars: Vec<char> = (0..n)
                    .map(|_| (b'A' + (r.next() % 26) as u8) as char)
                    .collect();
                let blob = chars
                    .chunks(76)
                    .map(|c| c.iter().collect::<String>())
                    .collect::<Vec<_>>()
                    .join("\r\n");
                raw.push_str(&format!(
                    "Content-Type: multipart/mixed; boundary=\"BB\"\r\n\r\n--BB\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{body}\r\n--BB\r\nContent-Type: application/pdf; name=\"doc{k}.pdf\"\r\nContent-Disposition: attachment; filename=\"doc{k}.pdf\"\r\nContent-Transfer-Encoding: base64\r\n\r\n{blob}\r\n--BB--\r\n"
                ));
            } else {
                raw.push_str(&format!(
                    "Content-Type: text/plain; charset=utf-8\r\n\r\n{body}\r\n"
                ));
            }
            let mut flags = 0;
            if mine || r.below(10) < 7 {
                flags |= Flags::SEEN.0;
            }
            if r.below(40) == 0 {
                flags |= Flags::FLAGGED.0;
            }
            if k > 0 && r.below(8) == 0 {
                flags |= Flags::ANSWERED.0;
            }
            let keywords = if r.below(30) == 0 {
                vec!["Blue category".to_owned()]
            } else {
                Vec::new()
            };
            if len >= 28 && big.is_empty() {
                big = topic.clone();
            }
            plan.push(Planned {
                folder,
                raw: raw.into_bytes(),
                flags: Flags(flags),
                keywords,
                received: t,
            });
            prev_id = Some(mid);
        }
    }
    if big.is_empty() {
        big = TOPICS[0].to_owned();
    }
    // Several workers: the blob writes run in parallel, the database commits serialise.
    let plan = std::sync::Arc::new(plan);
    let mut tasks = Vec::new();
    for w in 0..4usize {
        let (store, plan) = (store.clone(), plan.clone());
        tasks.push(tokio::spawn(async move {
            for p in plan.iter().skip(w).step_by(4) {
                // A busy database (other work on the machine) is retried: nothing was written.
                let mut tries = 0;
                loop {
                    match store
                        .append_message(
                            aid,
                            p.folder,
                            &p.raw,
                            p.flags,
                            &p.keywords,
                            Some(p.received),
                        )
                        .await
                    {
                        Ok(_) => break,
                        Err(crate::Error::Db(_)) if tries < 100 => {
                            tries += 1;
                            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                        }
                        Err(e) => return Err(e),
                    }
                }
            }
            Ok::<(), crate::Error>(())
        }));
    }
    for t in tasks {
        t.await
            .map_err(|e| crate::Error::Invalid(e.to_string()))??;
    }
    // Calendar items with the JSON properties of a meeting.
    for i in 0..spec.calendar {
        let start =
            now - Duration::days(r.below(1500) as i64 - 200) + Duration::hours(r.below(10) as i64);
        let attendees: Vec<serde_json::Value> = (0..2 + r.below(6))
            .map(|_| {
                let (n, a) = person(&mut r);
                serde_json::json!({ "name": n, "address": a, "response": "Accepted", "type": "Required" })
            })
            .collect();
        let subject = format!("{} {i}", r.pick(TOPICS));
        let props = serde_json::json!({
            "start": start.to_rfc3339(), "end": (start + Duration::hours(1)).to_rfc3339(), "location": format!("Room {}", r.below(80)),
            "body": sentence(&mut r, 150), "organizer": { "name": "Perf User", "address": address }, "attendees": attendees,
            "busy_status": "Busy", "reminder_minutes": 15, "time_zone": "W. Europe Standard Time", "uid": format!("{:032x}", r.next()),
            "recurrence": if r.below(8) == 0 { serde_json::json!({ "type": "weekly", "interval": 1, "days": ["Mon"] }) } else { serde_json::Value::Null },
        });
        store
            .create_item(
                aid,
                calendar,
                NewItem {
                    item_class: "IPM.Appointment".into(),
                    subject,
                    props,
                    flags: Flags(Flags::SEEN.0),
                    keywords: Vec::new(),
                },
            )
            .await?;
    }
    Ok(Fixture {
        address,
        account_id: aid,
        inbox,
        sent,
        calendar,
        archive,
        deleted,
        big_conversation_subject: big,
    })
}

/// Test helper: forgets every stored conversation id, as a store migrated from before the column has them.
pub async fn clear_conversation_ids(store: &Store) -> Result<()> {
    sqlx::query("UPDATE item SET conv_id = NULL")
        .execute(store.writer())
        .await?;
    Ok(())
}
