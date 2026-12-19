//! Adoption: rebuilds the state of a mailbox (`state.db`, `archive.db`) from what the target already holds, when the
//! state of the pass that copied it is lost. Nothing in the mailbox is written or changed. Without a state a normal pass
//! would copy every item again; with the adopted state the next pass copies only what is new at the source.
//!
//! What the copy leaves in the target that identifies a source item (it stores no source id):
//! - mail: the MIME as the source sent it, so the `Message-ID` header (EWS `InternetMessageId`); the received time
//!   (`DateTimeReceived`, else `DateTimeSent`); the subject;
//! - calendar items: the `uid` property (EWS `UID`, else the hex of the clean global object id, as `parse_calendar` derives it);
//! - contacts, tasks, notes, journal entries, distribution lists: the subject, derived by the same converter as the copy.
//!
//! The item size is not a key: EWS `Size` is the item size, not the length of the MIME the store keeps.

use super::*;
use crate::{
    rules_fai::Templates,
    views::{FolderRef, NAMED_VIEW},
};
use std::path::PathBuf;

/// What the adoption found in one folder.
#[derive(Debug, Clone, Default)]
pub struct AdoptFolder {
    pub path: String,
    /// Items the source lists in the folder.
    pub source_items: u64,
    /// Source items found in the target (recorded as copied).
    pub matched: u64,
    /// Of those: found in another folder of the target (moved there since the copy).
    pub moved: u64,
    /// Source items with no counterpart in the target: the next pass copies them.
    pub to_copy: u64,
    /// Items in the target folder that no source item corresponds to (made on exmail, or removed at the source): left alone.
    pub target_only: u64,
}

#[derive(Debug, Clone, Default)]
pub struct AdoptReport {
    pub source: String,
    pub target: String,
    pub dry_run: bool,
    /// Folders in the order of the walk; In-Place Archive folders are listed as `Online Archive/<path>`.
    pub folders: Vec<AdoptFolder>,
    /// Source folders with no folder of that path in the target: not recorded, the next pass creates them and copies their items.
    pub no_target_folder: Vec<String>,
    pub skipped_folders: Vec<(String, String)>,
    pub archive_found: bool,
    /// Source rules paired with a rule of the target Inbox / rules the next pass imports.
    pub rules_paired: usize,
    pub rules_to_import: usize,
    /// Associated messages (views, configuration messages) paired with the target's.
    pub views_paired: usize,
    pub warnings: Vec<String>,
    pub errors: Vec<String>,
    pub interrupted: bool,
    /// The state files were written (never in a dry run, never after an error).
    pub state_written: bool,
}

impl AdoptReport {
    pub fn ok(&self) -> bool {
        self.errors.is_empty() && !self.interrupted
    }

    pub fn totals(&self) -> AdoptFolder {
        let mut t = AdoptFolder { path: "total".into(), ..Default::default() };
        for f in &self.folders {
            t.source_items += f.source_items;
            t.matched += f.matched;
            t.moved += f.moved;
            t.to_copy += f.to_copy;
            t.target_only += f.target_only;
        }
        t
    }

    pub fn print(&self) {
        println!("== adopting {} -> {}{}", self.source, self.target, if self.dry_run { " (dry run)" } else { "" });
        println!("   {:<48} {:>9} {:>9} {:>9} {:>9}", "folder", "source", "matched", "to copy", "target-only");
        for f in &self.folders {
            let moved = if f.moved > 0 { format!(" ({} moved)", f.moved) } else { String::new() };
            println!("   {:<48} {:>9} {:>9} {:>9} {:>9}{moved}", f.path, f.source_items, f.matched, f.to_copy, f.target_only);
        }
        let t = self.totals();
        println!("   {:<48} {:>9} {:>9} {:>9} {:>9}", "total", t.source_items, t.matched, t.to_copy, t.target_only);
        if !self.no_target_folder.is_empty() {
            println!("   folders with no counterpart in the target (the next pass creates them and copies their items): {}", self.no_target_folder.join(", "));
        }
        if !self.skipped_folders.is_empty() {
            println!("   folders not copied on purpose: {}", describe_skipped(&self.skipped_folders));
        }
        println!("   inbox rules: {} paired with a rule of the target, {} for the next pass to import; associated messages paired: {}", self.rules_paired, self.rules_to_import, self.views_paired);
        for w in &self.warnings {
            println!("   warning: {w}");
        }
        for e in &self.errors {
            println!("   ERROR: {e}");
        }
        if self.interrupted {
            println!("   INTERRUPTED: nothing was recorded; run the adoption again");
        }
        let result = if self.interrupted {
            "interrupted"
        } else if !self.ok() {
            "failed (no state written)"
        } else if self.dry_run {
            "ok (dry run: nothing written)"
        } else if self.state_written {
            "ok (state written; the next `migrate` pass copies only the items listed under \"to copy\")"
        } else {
            "ok"
        };
        println!("   result: {result}");
    }
}

/// EWS shape for matching mail: metadata only, no MIME.
const MAIL_KEY_SHAPE: &str = "<m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI=\"item:ItemClass\"/>\
<t:FieldURI FieldURI=\"item:Subject\"/><t:FieldURI FieldURI=\"item:DateTimeReceived\"/><t:FieldURI FieldURI=\"item:DateTimeSent\"/>\
<t:FieldURI FieldURI=\"message:InternetMessageId\"/></t:AdditionalProperties></m:ItemShape>";

/// How an item is looked for in the target: the key, and whether it is only a fallback that must agree in time.
#[derive(Debug, Clone)]
struct Key {
    k: String,
    strict: bool,
}

/// A source item as the adoption sees it.
struct Src {
    id: String,
    change_key: String,
    kind: &'static str,
    keys: Vec<Key>,
    /// Received time (mail) or start (calendar), seconds.
    ts: Option<i64>,
    /// Distribution list export (`distribution-lists.json` entry).
    dl: Option<Value>,
}

/// The target items of a folder (or a set of folders) by key.
struct Pool {
    items: Vec<ex_store::Item>,
    ts: Vec<Option<i64>>,
    idx: HashMap<String, Vec<usize>>,
}

fn norm_mid(s: &str) -> Option<String> {
    let v = s.trim().trim_start_matches('<').trim_end_matches('>').trim();
    (!v.is_empty()).then(|| v.to_owned())
}

fn kind_of(g: Group) -> &'static str {
    match g {
        Group::Mail => "mail",
        Group::Calendar => "calendar",
        Group::Contact => "contact",
        Group::Task => "task",
        Group::Note => "note",
        Group::Journal => "journal",
        Group::DistList => "distlist",
    }
}

fn pim_key(kind: &str, subject: &str) -> String {
    format!("{}|{subject}", &kind[..1])
}

fn mail_keys(mid: Option<&str>, subject: &str) -> Vec<Key> {
    let mut v = Vec::new();
    if let Some(m) = mid {
        v.push(Key { k: format!("m|{m}"), strict: false });
    }
    v.push(Key { k: format!("mn|{subject}"), strict: true });
    v
}

/// The keys and the time of a target item, by what the copy wrote.
fn target_keys(it: &ex_store::Item) -> (Vec<String>, Option<i64>) {
    match group_of("", &it.item_class) {
        Group::Mail => {
            let mut v = Vec::new();
            if let Some(m) = it.message_id.as_deref().and_then(norm_mid) {
                v.push(format!("m|{m}"));
            }
            v.push(format!("mn|{}", it.subject));
            (v, Some(it.received_at.timestamp()))
        }
        Group::Calendar => {
            let mut v = Vec::new();
            if let Some(u) = it.props.get("uid").and_then(|u| u.as_str()).filter(|u| !u.is_empty()) {
                v.push(format!("c|{u}"));
            }
            v.push(format!("cn|{}", it.subject));
            let start = it.props.get("start").and_then(|s| s.as_str()).and_then(|s| DateTime::parse_from_rfc3339(s).ok()).map(|d| d.timestamp());
            (v, start)
        }
        g => (vec![pim_key(kind_of(g), &it.subject)], None),
    }
}

impl Pool {
    fn new(items: Vec<ex_store::Item>) -> Self {
        let mut idx: HashMap<String, Vec<usize>> = HashMap::new();
        let mut ts = Vec::with_capacity(items.len());
        for (i, it) in items.iter().enumerate() {
            let (keys, t) = target_keys(it);
            ts.push(t);
            for k in keys {
                idx.entry(k).or_default().push(i);
            }
        }
        Pool { items, ts, idx }
    }

    /// The item for `s` that nobody claimed yet: the key in order; among several the one agreeing in time, else the oldest.
    fn pick(&self, s: &Src, claimed: &HashSet<i64>) -> Option<usize> {
        let tol = if s.kind == "calendar" { 90_000 } else { 2 };
        for key in &s.keys {
            let Some(c) = self.idx.get(&key.k) else { continue };
            let close = |i: &usize| matches!((s.ts, self.ts[*i]), (Some(a), Some(b)) if (a - b).abs() <= tol);
            let free: Vec<usize> = c.iter().copied().filter(|i| !claimed.contains(&self.items[*i].id)).collect();
            if key.strict {
                if let Some(i) = free.iter().copied().find(close) {
                    return Some(i);
                }
            } else if let Some(i) = free.iter().copied().find(close).or(free.first().copied()) {
                return Some(i);
            }
        }
        None
    }
}

fn target_path(label: &str, path: &str) -> String {
    format!("{label}{path}")
}

/// What an adopted tree needs written after the state is complete.
type DlExport = (&'static str, String, Value);

struct Moved {
    folder: usize,
    src: Src,
    tgt: ex_store::Item,
}

fn stamp() -> String {
    unix_now().to_string()
}

fn sidecar(p: &Path, suffix: &str) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

fn remove_db(p: &Path) {
    for s in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(sidecar(p, s));
    }
}

fn move_db_aside(p: &Path, tag: &str) -> std::io::Result<()> {
    for s in ["", "-wal", "-shm"] {
        let from = sidecar(p, s);
        if from.exists() {
            std::fs::rename(&from, sidecar(p, &format!(".bak-{tag}{s}")))?;
        }
    }
    Ok(())
}

impl Migrator {
    /// Rebuilds the state of one mailbox from the target (see the module documentation). Never panics; problems end up in
    /// the report. Writes nothing to the mailbox. The state files are written only when everything was read: a half-built
    /// state would make the next pass copy the rest again.
    pub async fn adopt_mailbox(&self, src: &Source, mb: &MailboxSpec) -> AdoptReport {
        let mut rep = AdoptReport { source: mb.source.clone(), target: mb.target.clone(), dry_run: self.opts.dry_run, ..Default::default() };
        self.opts.progress.begin_mailbox(&mb.source);
        if let Err(e) = self.adopt_run(src, mb, &mut rep).await {
            let hint = e.downcast_ref::<crate::ews::EwsError>().and_then(|e| e.hint()).map(|h| format!(" ({h})")).unwrap_or_default();
            rep.errors.push(format!("{e:#}{hint}"));
        }
        self.opts.progress.end_mailbox();
        rep
    }

    async fn adopt_run(&self, src: &Source, mb: &MailboxSpec, rep: &mut AdoptReport) -> Result<()> {
        let store = self.store.clone().ok_or_else(|| anyhow!("adoption needs the exmail data directory of the target (it has no store.db)"))?;
        let acct = store.account_by_address(&mb.target).await?.ok_or_else(|| anyhow!("the target mailbox {} does not exist: there is nothing to adopt (use `migrate`)", mb.target))?;
        let aid = acct.id;
        let dir = mailbox_dir(&self.opts.state_dir, &mb.source);
        let (main, arch) = (dir.join("state.db"), dir.join(ARCHIVE_STATE_DB));
        let have: Vec<String> = [&main, &arch].iter().filter(|p| p.exists()).map(|p| p.display().to_string()).collect();
        if !have.is_empty() && !self.opts.force {
            return Err(anyhow!(
                "{} already has a state ({}): adoption rebuilds a lost state and does not merge into an existing one. Run `migrate` to continue, or use --force to replace it (the old files are kept as *.bak-<time>)",
                mb.source,
                have.join(", ")
            ));
        }
        let (tmp_main, tmp_arch) = (sidecar(&main, ".adopt"), sidecar(&arch, ".adopt"));
        if !self.opts.dry_run {
            std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
            remove_db(&tmp_main);
            remove_db(&tmp_arch);
        }

        self.opts.progress.phase(&format!("connecting to the source and signing in ({})", mb.source));
        let dist = src.distinguished_folders().await.context("reading the distinguished folders")?;
        let root = dist.iter().find(|(n, _)| n == "msgfolderroot").map(|(_, f)| f.clone()).ok_or_else(|| anyhow!("the mailbox has no msgfolderroot"))?;
        let own_addresses: Vec<String> = std::iter::once(mb.source.to_ascii_lowercase()).chain(mb.aliases.iter().map(|a| a.to_ascii_lowercase())).collect();
        let msg_root = store.folder_by_role(aid, FolderRole::MsgFolderRoot).await?.id;

        let state = State::open(if self.opts.dry_run { None } else { Some(&tmp_main) }).await?;
        state.set_meta("source", &mb.source).await?;
        state.set_meta("target", &mb.target).await?;
        let mut exports: Vec<DlExport> = Vec::new();
        self.opts.progress.phase("adopting the folders and items of the mailbox");
        exports.extend(
            self.adopt_tree(src, mb, &state, &dist, msg_root, &self.opts.exclude_folders.clone(), &store, aid, &own_addresses, "", "distribution-lists.json", rep)
                .await?,
        );
        if rep.interrupted {
            state.close().await;
            remove_db(&tmp_main);
            return Ok(());
        }
        if !self.opts.skip_settings {
            self.opts.progress.phase("pairing inbox rules and associated messages");
            let mut dummy = Report::default();
            let mut run = Run {
                m: self,
                src,
                mb,
                state: state.clone(),
                dir: dir.clone(),
                dist: Vec::new(),
                acct: Some(acct.clone()),
                ctx: ConvertCtx { own_addresses: own_addresses.clone(), ..Default::default() },
                rep: &mut dummy,
                totals: HashMap::new(),
                verify_state: false,
                extra_removed: 0,
                ambiguous: HashSet::new(),
                skipped_folders: BTreeMap::new(),
                mailbox_zone: None,
                own_dns: Vec::new(),
                archive: false,
                archive_root: None,
                exclude: Vec::new(),
                dl_file: "distribution-lists.json",
                public: false,
                path_prefix: String::new(),
            };
            let rules = run.adopt_rules().await;
            let views = run.adopt_views().await;
            drop(run);
            match rules {
                Ok((paired, todo)) => {
                    rep.rules_paired = paired;
                    rep.rules_to_import = todo;
                }
                Err(e) => rep.errors.push(format!("inbox rules: {e:#}")),
            }
            match views {
                Ok(n) => rep.views_paired = n,
                Err(e) => rep.warnings.push(format!("associated messages (folder views): {e:#}; the next pass writes the views the source has over those of the target")),
            }
            rep.warnings.extend(dummy.warnings);
        }
        state.set_meta("run_durability", "full").await?;
        state.set_meta("run_open", "0").await?;
        state.set_meta("run_end", &stamp()).await?;
        state.set_meta("adopted_at", &stamp()).await?;
        state.close().await;

        // The In-Place Archive: the folder `Online Archive` of the target, its own state.
        let mut arch_done = false;
        if self.opts.archive && rep.errors.is_empty() {
            self.opts.progress.phase("looking for the In-Place Archive");
            let asrc = src.archive_view();
            match asrc.archive_root(&root.id).await {
                Ok(Some(aroot)) => {
                    rep.archive_found = true;
                    let all = store.folders_all(aid).await?;
                    match all.iter().find(|f| !f.deleted && f.parent_id == Some(msg_root) && f.display_name.eq_ignore_ascii_case(ARCHIVE_FOLDER)) {
                        None => rep.warnings.push(format!("the source has an In-Place Archive but the target has no folder \"{ARCHIVE_FOLDER}\": nothing to adopt there, the next pass copies it")),
                        Some(af) => {
                            let astate = State::open(if self.opts.dry_run { None } else { Some(&tmp_arch) }).await?;
                            astate.set_meta("source", &mb.source).await?;
                            astate.set_meta("target", &mb.target).await?;
                            let prefix = format!("{}/", ARCHIVE_FOLDER.to_ascii_lowercase());
                            let exclude: Vec<String> = self.opts.exclude_folders.iter().map(|e| e.trim_matches('/')).filter(|e| e.to_ascii_lowercase().starts_with(&prefix)).map(|e| e[prefix.len()..].to_owned()).collect();
                            let adist = vec![("msgfolderroot".to_owned(), aroot)];
                            let label = format!("{ARCHIVE_FOLDER}/");
                            let res = self.adopt_tree(&asrc, mb, &astate, &adist, af.id, &exclude, &store, aid, &own_addresses, &label, "distribution-lists-archive.json", rep).await;
                            astate.set_meta("run_durability", "full").await?;
                            astate.set_meta("run_open", "0").await?;
                            astate.set_meta("run_end", &stamp()).await?;
                            astate.set_meta("adopted_at", &stamp()).await?;
                            astate.close().await;
                            exports.extend(res?);
                            arch_done = !rep.interrupted;
                        }
                    }
                }
                Ok(None) => {}
                Err(e) => rep.errors.push(format!("In-Place Archive: {e}")),
            }
        }

        if !rep.ok() || self.opts.dry_run {
            remove_db(&tmp_main);
            remove_db(&tmp_arch);
            return Ok(());
        }
        // Everything was read: put the state in place (the old one, `--force`, is kept aside).
        let tag = stamp();
        for (tmp, fin, have) in [(&tmp_main, &main, true), (&tmp_arch, &arch, arch_done)] {
            if have {
                move_db_aside(fin, &tag).with_context(|| format!("moving {} aside", fin.display()))?;
                std::fs::rename(tmp, fin).with_context(|| format!("writing {}", fin.display()))?;
            } else {
                remove_db(tmp);
                // The archive was not adopted: an old archive state (`--force`) would not fit what is in the target now.
                move_db_aside(fin, &tag).with_context(|| format!("moving {} aside", fin.display()))?;
            }
        }
        for (file, id, v) in exports {
            let path = dir.join(file);
            let mut all: serde_json::Map<String, Value> = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
            all.insert(id, v);
            std::fs::write(&path, serde_json::to_vec_pretty(&all)?)?;
        }
        rep.state_written = true;
        Ok(())
    }

    /// The source items of a folder (`SyncFolderItems` from an empty state, which lists every item), with the change key
    /// the next pass compares. `None`: the folder is gone.
    async fn adopt_list(&self, src: &Source, folder: &str) -> Result<Option<Vec<ItemChange>>> {
        let mut out = Vec::new();
        let mut st = String::new();
        loop {
            let s = match src.sync_items(folder, &st, self.opts.sync_batch.clamp(10, 512)).await {
                Ok(s) => s,
                Err(e) if e.is_not_found() => return Ok(None),
                Err(e) => return Err(e.into()),
            };
            out.extend(s.changes.into_iter().filter(|c| matches!(c.kind, ChangeKind::Create | ChangeKind::Update)));
            if s.includes_last {
                return Ok(Some(out));
            }
            st = s.state;
            if self.opts.cancel.load(Ordering::Relaxed) {
                return Ok(Some(out));
            }
        }
    }

    /// `GetItem` for `ids`; when the whole request fails, one id at a time.
    async fn adopt_fetch(&self, src: &Source, group: Group, ids: &[&str]) -> Vec<crate::source::ItemResult> {
        async fn one(src: &Source, group: Group, ids: &[&str]) -> crate::ews::EwsResult<Vec<crate::source::ItemResult>> {
            match group {
                Group::Mail => src.get_items_shape(MAIL_KEY_SHAPE, ids).await,
                g => src.get_items(g, ids).await,
            }
        }
        match one(src, group, ids).await {
            Ok(v) => v,
            Err(_) if ids.len() > 1 => {
                let mut out = Vec::new();
                for id in ids {
                    out.push(match one(src, group, &[id]).await {
                        Ok(mut v) if !v.is_empty() => v.swap_remove(0),
                        Ok(_) => Err(crate::ews::EwsError::Parse("GetItem returned no message".into())),
                        Err(e) => Err(e),
                    });
                }
                out
            }
            Err(e) => vec![Err(e)],
        }
    }

    /// Reads what identifies the items of a folder. Items the source no longer has are left out; items that cannot be read
    /// are returned without keys (they match nothing and are copied by the next pass).
    async fn adopt_describe(&self, src: &Source, ctx: &ConvertCtx, changes: &[ItemChange]) -> Result<Vec<Src>> {
        let mut out: Vec<Src> = Vec::new();
        let mut by_group: BTreeMap<u8, (Group, Vec<&ItemChange>)> = BTreeMap::new();
        for c in changes {
            let g = group_of(&c.element, &c.class);
            by_group.entry(g as u8).or_insert((g, Vec::new())).1.push(c);
        }
        for (_, (group, list)) in by_group {
            let batches: Vec<Vec<&ItemChange>> = if group == Group::Mail { list.chunks(100).map(|c| c.to_vec()).collect() } else { chunk(&list, self.opts.fetch_items, self.opts.fetch_bytes) };
            for b in batches {
                if self.opts.cancel.load(Ordering::Relaxed) {
                    return Err(anyhow!("interrupted"));
                }
                let ids: Vec<&str> = b.iter().map(|c| c.id.as_str()).collect();
                let results = self.adopt_fetch(src, group, &ids).await;
                for (c, res) in b.iter().zip(results) {
                    let mk = |keys: Vec<Key>, ts: Option<i64>, dl: Option<Value>| Src { id: c.id.clone(), change_key: c.change_key.clone(), kind: kind_of(group), keys, ts, dl };
                    let n = match res {
                        Ok(n) => n,
                        Err(e) if e.is_not_found() => continue,
                        Err(_) => {
                            out.push(mk(Vec::new(), None, None));
                            continue;
                        }
                    };
                    out.push(match group {
                        Group::Mail => {
                            let mid = n.text_of("InternetMessageId").and_then(norm_mid);
                            let ts = n.text_of("DateTimeReceived").and_then(crate::source::parse_dt).or_else(|| n.text_of("DateTimeSent").and_then(crate::source::parse_dt)).map(|d| d.timestamp());
                            mk(mail_keys(mid.as_deref(), n.text_of("Subject").unwrap_or_default()), ts, None)
                        }
                        Group::Calendar => {
                            let p = convert::parse_calendar(&n, ctx);
                            let mut keys = Vec::new();
                            if !p.item.uid.is_empty() {
                                keys.push(Key { k: format!("c|{}", p.item.uid), strict: false });
                            }
                            keys.push(Key { k: format!("cn|{}", p.item.subject), strict: true });
                            mk(keys, p.item.start.map(|s| s.timestamp()), None)
                        }
                        Group::Contact => {
                            let (contact, _) = convert::parse_contact(&n);
                            let subject = convert::contact_subject(&contact, n.text_of("Subject").unwrap_or_default());
                            mk(vec![Key { k: pim_key("contact", &subject), strict: false }], None, None)
                        }
                        Group::Task => {
                            let (task, _) = convert::parse_task(&n);
                            mk(vec![Key { k: pim_key("task", &task.subject), strict: false }], None, None)
                        }
                        Group::Note => mk(vec![Key { k: pim_key("note", &convert::parse_note(&n).subject), strict: false }], None, None),
                        Group::Journal => mk(vec![Key { k: pim_key("journal", &convert::parse_journal(&n).note.subject), strict: false }], None, None),
                        Group::DistList => {
                            let d = convert::parse_distlist(&n, ctx);
                            let subject = if d.name.is_empty() { n.text_of("Subject").unwrap_or_default().to_owned() } else { d.name.clone() };
                            let export = json!({"name": d.name, "members": d.members.iter().map(|m| json!({"name": m.name, "email": m.email, "routing_type": m.routing_type, "mailbox_type": m.mailbox_type})).collect::<Vec<_>>()});
                            mk(vec![Key { k: pim_key("distlist", &subject), strict: false }], None, Some(export))
                        }
                    });
                }
            }
        }
        Ok(out)
    }

    /// One tree (the mailbox, or the In-Place Archive below `Online Archive`): the folders found in the target get a folder
    /// row, the items found in the target an item row. Returns the distribution list exports to write.
    #[allow(clippy::too_many_arguments)]
    async fn adopt_tree(
        &self,
        src: &Source,
        mb: &MailboxSpec,
        state: &State,
        dist: &[(String, SrcFolder)],
        base_parent: i64,
        exclude: &[String],
        store: &Store,
        aid: i64,
        own_addresses: &[String],
        label: &str,
        dl_file: &'static str,
        rep: &mut AdoptReport,
    ) -> Result<Vec<DlExport>> {
        let _ = mb;
        let root_id = dist.iter().find(|(n, _)| n == "msgfolderroot").map(|(_, f)| f.id.clone()).ok_or_else(|| anyhow!("the mailbox has no msgfolderroot"))?;
        let mut roles: HashMap<String, FolderRole> = HashMap::new();
        let mut system: HashSet<String> = HashSet::new();
        for (name, f) in dist {
            if let Some(r) = role_of_distinguished(name) {
                roles.insert(f.id.clone(), r);
            } else if matches!(name.as_str(), "syncissues" | "conflicts" | "localfailures" | "serverfailures" | "conversationhistory") {
                system.insert(f.id.clone());
            }
        }
        // The whole hierarchy of the source.
        let mut pending: Vec<SrcFolder> = Vec::new();
        let mut hstate = String::new();
        loop {
            let s = src.sync_hierarchy(&hstate).await.context("SyncFolderHierarchy")?;
            pending.extend(s.created.iter().chain(s.updated.iter()).cloned());
            hstate = s.state.clone();
            if s.includes_last {
                break;
            }
        }
        // Parents before children, each matched to the target folder of the same path (what the copy created, by name).
        let all_target = store.folders_all(aid).await?;
        let mut paths: HashMap<String, String> = HashMap::new();
        let mut tgt: HashMap<String, Option<i64>> = HashMap::new();
        let mut taken: HashSet<i64> = HashSet::new();
        let mut mapped: Vec<FolderRow> = Vec::new();
        loop {
            let mut progress = false;
            let mut rest = Vec::new();
            for f in pending {
                let parent_path = match &f.parent_id {
                    Some(p) if *p == root_id => Some(String::new()),
                    Some(p) => paths.get(p).cloned(),
                    None => None,
                };
                let Some(parent_path) = parent_path else {
                    rest.push(f);
                    continue;
                };
                progress = true;
                let path = if parent_path.is_empty() { f.name.clone() } else { format!("{parent_path}/{}", f.name) };
                if let Some(why) = skip_reason(&f, &path, &system, exclude) {
                    rep.skipped_folders.push((target_path(label, &path), why));
                    continue;
                }
                paths.insert(f.id.clone(), path.clone());
                let parent_tgt = match &f.parent_id {
                    Some(p) if *p == root_id => Some(base_parent),
                    Some(p) => tgt.get(p).copied().flatten(),
                    None => None,
                };
                let role = roles.get(&f.id).copied();
                let found = match role {
                    Some(r) => store.folder_by_role(aid, r).await.ok().map(|t| t.id),
                    None => parent_tgt.and_then(|pt| {
                        all_target.iter().find(|t| !t.deleted && t.parent_id == Some(pt) && t.display_name.eq_ignore_ascii_case(&f.name) && !taken.contains(&t.id)).map(|t| t.id)
                    }),
                };
                match found.filter(|id| !taken.contains(id)) {
                    Some(id) => {
                        taken.insert(id);
                        tgt.insert(f.id.clone(), Some(id));
                        mapped.push(FolderRow {
                            src_id: f.id.clone(),
                            tgt_id: id,
                            path: path.clone(),
                            class: if f.class.is_empty() { "IPF.Note".to_owned() } else { f.class.clone() },
                            parent_src: f.parent_id.clone().filter(|p| *p != root_id),
                            sync_state: String::new(),
                            role: role.map(|r| r.as_str().to_owned()),
                        });
                    }
                    None => {
                        tgt.insert(f.id.clone(), None);
                        rep.no_target_folder.push(target_path(label, &path));
                    }
                }
            }
            pending = rest;
            if !progress || pending.is_empty() {
                break;
            }
        }
        for f in pending {
            rep.skipped_folders.push((target_path(label, &f.name), "inside a folder that is not copied".into()));
        }

        // The items of every folder, matched inside the folder first.
        let ctx = ConvertCtx { own_addresses: own_addresses.to_vec(), ..Default::default() };
        let mut claimed: HashSet<i64> = HashSet::new();
        let mut reports: Vec<AdoptFolder> = Vec::new();
        let mut folder_items: Vec<Vec<i64>> = Vec::new();
        let mut kept: Vec<FolderRow> = Vec::new();
        let mut matches: Vec<Moved> = Vec::new();
        let mut left: Vec<(usize, Src)> = Vec::new();
        mapped.sort_by_key(|f| (!f.class.to_ascii_lowercase().starts_with("ipf.note"), f.path.to_ascii_lowercase()));
        for f in mapped {
            if self.opts.cancel.load(Ordering::Relaxed) {
                rep.interrupted = true;
                return Ok(Vec::new());
            }
            let Some(changes) = self.adopt_list(src, &f.src_id).await? else {
                rep.warnings.push(format!("folder {}: no longer at the source, not adopted", target_path(label, &f.path)));
                continue;
            };
            let described = match self.adopt_describe(src, &ctx, &changes).await {
                Ok(d) => d,
                Err(e) if e.to_string() == "interrupted" => {
                    rep.interrupted = true;
                    return Ok(Vec::new());
                }
                Err(e) => return Err(e.context(format!("folder {}", f.path))),
            };
            let items = store.items(aid, f.tgt_id).await?;
            let idx = reports.len();
            folder_items.push(items.iter().map(|i| i.id).collect());
            reports.push(AdoptFolder { path: target_path(label, &f.path), source_items: described.len() as u64, ..Default::default() });
            let pool = Pool::new(items);
            for s in described {
                match pool.pick(&s, &claimed) {
                    Some(i) => {
                        let t = pool.items[i].clone();
                        claimed.insert(t.id);
                        matches.push(Moved { folder: idx, src: s, tgt: t });
                    }
                    None => left.push((idx, s)),
                }
            }
            self.say(format!("  {}: {} source item(s)", target_path(label, &f.path), reports[idx].source_items));
            kept.push(f);
        }

        // What the user moved since the copy: Deleted Items, Recoverable Items (deleted), or any folder for mail by Message-ID.
        if !left.is_empty() {
            let mut extra: Vec<ex_store::Item> = Vec::new();
            if let Ok(d) = store.folder_by_role(aid, FolderRole::DeletedItems).await {
                extra.extend(store.items(aid, d.id).await?);
            }
            for which in [ex_store::DumpsterFolder::Root, ex_store::DumpsterFolder::Deletions, ex_store::DumpsterFolder::Purges, ex_store::DumpsterFolder::Versions] {
                if let Ok(d) = store.dumpster_folder(aid, which).await {
                    extra.extend(store.items(aid, d.id).await?);
                }
            }
            let extra = Pool::new(extra);
            for (idx, s) in std::mem::take(&mut left) {
                let mut hit: Option<ex_store::Item> = extra.pick(&s, &claimed).map(|i| extra.items[i].clone());
                if hit.is_none()
                    && s.kind == "mail"
                    && let Some(mid) = s.keys.first().and_then(|k| k.k.strip_prefix("m|"))
                {
                    let cands = Pool::new(store.items_by_message_id(aid, mid).await?);
                    hit = cands.pick(&s, &claimed).map(|i| cands.items[i].clone());
                }
                match hit {
                    Some(t) => {
                        claimed.insert(t.id);
                        reports[idx].moved += 1;
                        matches.push(Moved { folder: idx, src: s, tgt: t });
                    }
                    None => {
                        reports[idx].to_copy += 1;
                    }
                }
            }
        }

        // Record: folders, then the matched items (the change key the next pass compares).
        for f in &kept {
            state.put_folder(f).await?;
        }
        let mut exports: Vec<DlExport> = Vec::new();
        for m in matches {
            let (conv_rev, tgt_modseq) = match m.src.kind {
                "mail" => (convert::MAIL_REV, 0),
                "calendar" => (convert::CALENDAR_REV, m.tgt.modseq),
                _ => (0, 0),
            };
            state
                .put_item(&ItemRow { src_id: m.src.id.clone(), folder_src: kept[m.folder].src_id.clone(), tgt_id: m.tgt.id, change_key: m.src.change_key.clone(), kind: m.src.kind.to_owned(), conv_rev, tgt_modseq })
                .await?;
            reports[m.folder].matched += 1;
            if let Some(v) = m.src.dl {
                exports.push((dl_file, m.src.id, v));
            }
        }
        for (r, ids) in reports.iter_mut().zip(&folder_items) {
            r.target_only = ids.iter().filter(|i| !claimed.contains(i)).count() as u64;
        }
        rep.folders.extend(reports);
        Ok(exports)
    }
}

impl Run<'_> {
    /// Pairs the source's inbox rules with the rules of the target Inbox and records them as imported, so the next pass does
    /// not add them again. A rule is paired with the target rule that has the fingerprint the pass would write, else with the
    /// target rule of the same name; the fingerprint recorded is that of the rule built from the source, so the next pass
    /// leaves the target rule as the user has it. Rules the target has no counterpart for are imported by the next pass.
    /// Returns (paired, left for the next pass).
    async fn adopt_rules(&mut self) -> Result<(usize, usize)> {
        use crate::rules::{Env, fingerprint, map_rule, named_keys, needs_keywords, needs_named, source_rules};
        let addr = self.mb.source.clone();
        let n = self.src.inbox_rules(&addr).await.map_err(|e| anyhow!("the rules of the source could not be read: {e}"))?;
        let rules = source_rules(&n);
        let (store, aid) = {
            let (s, a) = self.store()?;
            (s.clone(), a)
        };
        let folders: HashMap<String, i64> = self.state.folders().await?.into_iter().map(|f| (f.src_id, f.tgt_id)).collect();
        let mut distinguished: HashMap<String, i64> = HashMap::new();
        for name in ["inbox", "drafts", "sentitems", "deleteditems", "junkemail", "outbox", "calendar", "contacts", "tasks", "notes", "journal"] {
            if let Some(role) = role_of_distinguished(name)
                && let Ok(f) = store.folder_by_role(aid, role).await
            {
                distinguished.insert(name.to_owned(), f.id);
            }
        }
        // The named properties are only looked up: a rule that needs one the target does not have is not paired by its fingerprint.
        let mut keywords = None;
        let mut named_ids = [None; 3];
        if needs_keywords(&rules) {
            let key = NamedPropKey::Name { guid: uuid::Uuid::from_u128(0x0002_0329_0000_0000_c000_0000_0000_0046), name: "Keywords".into() };
            keywords = store.named_property_ids(aid, &[key], false).await.ok().and_then(|v| v.into_iter().next().flatten());
        }
        if needs_named(&rules)
            && let Ok(ids) = store.named_property_ids(aid, &named_keys(), false).await
        {
            for (slot, id) in named_ids.iter_mut().zip(ids) {
                *slot = id;
            }
        }
        for dn in crate::rules::legacy_addresses(&rules).into_iter().take(500) {
            self.resolve_dn(&dn).await;
        }
        let resolved: HashMap<String, String> = self.ctx.resolved.iter().filter(|(k, v)| v.contains('@') && !self.ambiguous.contains(*k)).map(|(k, v)| (k.clone(), v.clone())).collect();
        let templates = Templates::default();
        let env = Env { folders: &folders, distinguished: &distinguished, keywords, flag_request: named_ids[0], read_receipt: named_ids[1], signed: named_ids[2], dry: false, resolved: &resolved, templates: &templates };
        let inbox = store.folder_by_role(aid, FolderRole::Inbox).await?.id;
        let stored = store.rules(aid, inbox).await?;
        let mut claimed: HashSet<i64> = HashSet::new();
        let (mut paired, mut todo) = (0usize, 0usize);
        for r in &rules {
            let built = map_rule(r, &env);
            let fp = built.as_ref().ok().map(fingerprint);
            let by_fp = fp.as_ref().and_then(|fp| stored.iter().find(|s| !claimed.contains(&s.id) && fingerprint(s) == *fp));
            let by_name = || stored.iter().find(|s| !claimed.contains(&s.id) && s.name.eq_ignore_ascii_case(&r.name));
            // A rule that cannot be built here and is not one EWS cannot express was never imported: nothing to pair.
            let hit = match (by_fp, &built) {
                (Some(s), _) => Some(s),
                (None, Ok(_)) => by_name(),
                (None, Err(_)) if r.not_supported => by_name(),
                _ => None,
            };
            match hit {
                Some(s) => {
                    claimed.insert(s.id);
                    // `""` (a rule that is built from its rule message): the next pass builds it and refreshes the target rule in place.
                    self.state.put_rule_map(&crate::state::RuleMap { src_id: r.id.clone(), tgt_id: s.id, fingerprint: fp.unwrap_or_default() }).await?;
                    paired += 1;
                }
                None => todo += 1,
            }
        }
        Ok((paired, todo))
    }

    /// Pairs the associated messages (folder views, configuration messages) of the source with those of the target by class
    /// and subject and records them with the fingerprint of the source's, so the next pass leaves them as they are.
    async fn adopt_views(&mut self) -> Result<usize> {
        let (store, aid) = {
            let (s, a) = self.store()?;
            (s.clone(), a)
        };
        let folders = self.state.folders().await?;
        let mut work: Vec<(String, String, i64)> = folders.iter().map(|f| (f.path.clone(), f.src_id.clone(), f.tgt_id)).collect();
        if let Some(id) = self.src.common_views_folder().await.map_err(|e| anyhow!("Common Views: {e}"))?
            && let Ok(f) = store.special_folder(aid, "commonviews").await
        {
            work.push(("Common Views".into(), id, f.id));
        }
        if let Ok(f) = store.folder_by_role(aid, FolderRole::Root).await {
            work.push(("mailbox root".into(), "root".into(), f.id));
        }
        let _ = NAMED_VIEW;
        let mut paired = 0;
        for (path, key, target) in work {
            let fa = match self.src.folder_assoc(if key == "root" { FolderRef::Distinguished("root") } else { FolderRef::Id(&key) }).await {
                Ok(fa) => fa,
                Err(e) => {
                    self.rep.warnings.push(format!("{path}: associated messages not read ({e})"));
                    continue;
                }
            };
            let existing = store.items_filtered(aid, target, Some(true)).await?;
            let mut claimed: HashSet<i64> = HashSet::new();
            for m in &fa.messages {
                if let Some(i) = existing.iter().find(|i| !claimed.contains(&i.id) && i.item_class.eq_ignore_ascii_case(&m.class) && i.subject == m.subject) {
                    claimed.insert(i.id);
                    self.state.put_fai_map(&crate::state::FaiMap { src_id: m.src_id.clone(), folder_src: key.clone(), tgt_id: i.id, fingerprint: m.fingerprint() }).await?;
                    paired += 1;
                }
            }
        }
        Ok(paired)
    }
}
