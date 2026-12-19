//! ActiveSync client: FolderSync once, Sync Inbox, then Ping long-polls and Sync when Ping reports changes.

use crate::Ctx;
use crate::http::Http;
use crate::msg::{now_ms, parse_lt};
use crate::stats::{LErr, Res};
use ex_wbxml::{Element, Tag, decode, encode};
use std::time::Duration;

fn tag(ns: &str, name: &str) -> Tag {
    Tag::lookup(ns, name).unwrap_or_else(|| panic!("unknown tag {ns}{name}"))
}

fn t(ns: &str, name: &str, v: impl ToString) -> Element {
    Element::text(tag(ns, name), v)
}

fn collect<'a>(e: &'a Element, want: Tag, out: &mut Vec<&'a Element>) {
    if e.tag == want {
        out.push(e);
    }
    for c in &e.children {
        collect(c, want, out);
    }
}

struct Eas {
    http: Http,
    q: String,
}

impl Eas {
    async fn cmd(&mut self, cmd: &str, body: Option<&Element>) -> Res<Option<Element>> {
        let path = format!("/Microsoft-Server-ActiveSync?Cmd={cmd}&{}", self.q);
        let bytes = body.map(encode).unwrap_or_default();
        let hdrs = [("MS-ASProtocolVersion", "14.1"), ("Content-Type", "application/vnd.ms-sync.wbxml")];
        let (st, data) = self.http.request("POST", &path, &hdrs, &bytes).await?;
        if st == 401 || st == 403 {
            return Err(LErr::new("auth", format!("HTTP {st}")));
        }
        if st != 200 {
            return Err(LErr::proto(format!("HTTP {st} for {cmd}")));
        }
        if data.is_empty() {
            return Ok(None);
        }
        decode(&data).map(Some).map_err(|e| LErr::proto(format!("wbxml: {e}")))
    }

    async fn folder_sync(&mut self) -> Res<String> {
        let req = Element::new(tag("FolderHierarchy", "FolderSync")).with(t("FolderHierarchy", "SyncKey", 0));
        let r = self.cmd("FolderSync", Some(&req)).await?.ok_or_else(|| LErr::proto("empty FolderSync"))?;
        let mut adds = Vec::new();
        collect(&r, tag("FolderHierarchy", "Add"), &mut adds);
        for a in adds {
            if a.text_of(tag("FolderHierarchy", "Type")) == Some("2") {
                if let Some(id) = a.text_of(tag("FolderHierarchy", "ServerId")) {
                    return Ok(id.to_owned());
                }
            }
        }
        Err(LErr::proto("no Inbox in FolderSync"))
    }

    /// One Sync round. Returns the new key and (subjects' send times, more_available).
    async fn sync(&mut self, id: &str, key: &str) -> Res<(String, Vec<Option<i64>>, bool)> {
        let mut c = Element::new(tag("AirSync", "Collection")).with(t("AirSync", "SyncKey", key)).with(t("AirSync", "CollectionId", id));
        if key != "0" {
            c = c.with(t("AirSync", "GetChanges", 1)).with(t("AirSync", "WindowSize", 100));
        }
        let req = Element::new(tag("AirSync", "Sync")).with(Element::new(tag("AirSync", "Collections")).with(c));
        let Some(r) = self.cmd("Sync", Some(&req)).await? else {
            return Ok((key.to_owned(), vec![], false));
        };
        let mut colls = Vec::new();
        collect(&r, tag("AirSync", "Collection"), &mut colls);
        let Some(c) = colls.first() else {
            return Err(LErr::proto(format!("Sync status {:?}", r.text_of(tag("AirSync", "Status")))));
        };
        let status = c.text_of(tag("AirSync", "Status")).unwrap_or("?");
        if status != "1" {
            return Err(LErr::proto(format!("Sync collection status {status}")));
        }
        let newkey = c.text_of(tag("AirSync", "SyncKey")).unwrap_or(key).to_owned();
        let mut adds = Vec::new();
        collect(c, tag("AirSync", "Add"), &mut adds);
        let subj = tag("Email", "Subject");
        let times = adds
            .iter()
            .map(|a| {
                let mut s = Vec::new();
                collect(a, subj, &mut s);
                s.first().and_then(|e| e.as_str()).and_then(parse_lt)
            })
            .collect();
        Ok((newkey, times, c.has(tag("AirSync", "MoreAvailable"))))
    }

    /// Returns true when the server reported changes.
    async fn ping(&mut self, id: &str, heartbeat: u64) -> Res<bool> {
        let req = Element::new(tag("Ping", "Ping")).with(t("Ping", "HeartbeatInterval", heartbeat)).with(
            Element::new(tag("Ping", "Folders")).with(Element::new(tag("Ping", "Folder")).with(t("Ping", "Id", id)).with(t("Ping", "Class", "Email"))),
        );
        let r = self.cmd("Ping", Some(&req)).await?.ok_or_else(|| LErr::proto("empty Ping"))?;
        match r.text_of(tag("Ping", "Status")) {
            Some("2") => Ok(true),
            Some("1") => Ok(false),
            s => Err(LErr::proto(format!("Ping status {s:?}"))),
        }
    }
}

pub async fn eas_user(ctx: &Ctx, u: usize) {
    let login = ctx.login(u);
    let q = format!("User={}&DeviceId=LD{u}&DeviceType=LoadTest", login.replace('@', "%40"));
    let mut key: Option<(String, String)> = None; // (inbox id, sync key)
    loop {
        if ctx.stopped() {
            return;
        }
        let r: Res<()> = async {
            let mut e = Eas { http: Http::new(ctx.addr(ctx.p_https), &login, &ctx.password(u)), q: q.clone() };
            if key.is_none() {
                let id = ctx.op("eas.foldersync", e.folder_sync()).await?;
                let (mut k, _, _) = ctx.op("eas.sync_init", e.sync(&id, "0")).await?;
                // drain what is already there (seeded mail) without counting it as delivery
                loop {
                    let (nk, _, more) = ctx.op("eas.sync", e.sync(&id, &k)).await?;
                    k = nk;
                    if !more {
                        break;
                    }
                }
                key = Some((id, k));
            }
            loop {
                let id = key.as_ref().unwrap().0.clone();
                // Ping blocks for up to the heartbeat: not a latency sample, only an event count.
                let changed = tokio::time::timeout(Duration::from_secs(ctx.eas_heartbeat + 60), e.ping(&id, ctx.eas_heartbeat))
                    .await
                    .map_err(|_| LErr::new("timeout", "Ping"))??;
                ctx.stats.count("eas.ping");
                if changed {
                    loop {
                        let k = key.as_ref().unwrap().1.clone();
                        let (nk, times, more) = ctx.op("eas.sync", e.sync(&id, &k)).await?;
                        let now = now_ms();
                        for t in times.into_iter().flatten() {
                            ctx.stats.delivery("eas-ping", now - t);
                        }
                        key = Some((id.clone(), nk));
                        if !more {
                            break;
                        }
                    }
                }
            }
        }
        .await;
        if let Err(e) = r {
            ctx.sess_err("eas.session", &e);
            if e.msg.contains("status 3") || e.msg.contains("status 12") {
                key = None;
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}
