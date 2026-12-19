//! The IMAP view of the mailbox folder tree: folders below `MsgFolderRoot`, `/`-separated paths.

use ex_store::{Folder, FolderRole};
use std::collections::{HashMap, HashSet};

pub const DELIM: char = '/';
const MAX_NAME: usize = 250;

#[derive(Debug, Clone)]
pub struct Entry {
    pub id: i64,
    /// Unicode path, e.g. `INBOX`, `Sent Items`, `Projects/2026`.
    pub path: String,
    pub role: Option<FolderRole>,
    pub has_children: bool,
    /// The folder's next article id (UidNext), for `\Marked`.
    pub uid_next: i64,
}

impl Entry {
    /// RFC 6154 style attribute Exchange reports on exactly four folders.
    pub fn special_use(&self) -> Option<&'static str> {
        match self.role? {
            FolderRole::DeletedItems => Some("\\Trash"),
            FolderRole::SentItems => Some("\\Sent"),
            FolderRole::Drafts => Some("\\Drafts"),
            FolderRole::JunkEmail => Some("\\Junk"),
            _ => None,
        }
    }
}

#[derive(Debug, Default)]
pub struct Tree {
    pub entries: Vec<Entry>,
    /// Id of `MsgFolderRoot`, the parent of top-level IMAP folders.
    pub top: i64,
}

impl Tree {
    /// Builds the tree from the visible (not hidden) live folders of an account. Non-mail folders (Calendar, Contacts, Tasks,
    /// Notes, Journal) are listed like the report says on-premises Exchange does; their items have no MIME
    /// content and are never shown as messages. Live capture: a vanilla mailbox lists Calendar, Contacts, Journal,
    /// Notes, Outbox and Tasks next to the mail folders, and no Archive or Conversation History.
    pub fn build(folders: &[Folder]) -> Tree {
        let Some(top) = folders.iter().find(|f| f.role() == Some(FolderRole::MsgFolderRoot)) else {
            return Tree::default();
        };
        let by_parent: HashMap<Option<i64>, Vec<&Folder>> = folders.iter().fold(HashMap::new(), |mut m, f| {
            m.entry(f.parent_id).or_default().push(f);
            m
        });
        let mut entries = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        // Breadth-first from the top so parents precede children.
        let mut queue: Vec<(i64, String)> = vec![(top.id, String::new())];
        let mut qi = 0;
        while qi < queue.len() {
            let (pid, prefix) = queue[qi].clone();
            qi += 1;
            let mut kids: Vec<&Folder> = by_parent.get(&Some(pid)).cloned().unwrap_or_default();
            kids.sort_by_key(|f| f.id);
            for f in kids {
                let name = if f.role() == Some(FolderRole::Inbox) { "INBOX" } else { f.display_name.as_str() };
                if name.is_empty() || name.contains(DELIM) || name.chars().count() > MAX_NAME {
                    continue;
                }
                let path = if prefix.is_empty() { name.to_owned() } else { format!("{prefix}{DELIM}{name}") };
                if !seen.insert(path.to_lowercase()) {
                    continue;
                }
                let has_children = by_parent.get(&Some(f.id)).is_some_and(|v| !v.is_empty());
                queue.push((f.id, path.clone()));
                entries.push(Entry {
                    id: f.id,
                    path,
                    role: f.role(),
                    has_children,
                    uid_next: f.uid_next,
                });
            }
        }
        // Exchange lists alphabetically, case-insensitively, INBOX among the others (live capture of LIST "" "*").
        // Comparing path components keeps every parent ahead of its children.
        let key = |e: &Entry| e.path.split(DELIM).map(str::to_lowercase).collect::<Vec<_>>();
        entries.sort_by_cached_key(key);
        Tree { entries, top: top.id }
    }

    pub fn find(&self, path: &str) -> Option<&Entry> {
        let want = path.trim_end_matches(DELIM);
        self.entries.iter().find(|e| e.path.eq_ignore_ascii_case(want) || e.path.to_lowercase() == want.to_lowercase())
    }

}

/// LIST wildcard match: `*` matches anything, `%` anything except the delimiter. Case-insensitive.
/// Dynamic programming so hostile patterns cannot blow up.
pub fn wildcard_match(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let n: Vec<char> = name.to_lowercase().chars().collect();
    let mut cur = vec![false; n.len() + 1];
    cur[0] = true;
    for pc in &p {
        let mut next = vec![false; n.len() + 1];
        match pc {
            '*' => {
                let mut any = false;
                for i in 0..=n.len() {
                    any |= cur[i];
                    next[i] = any;
                }
            }
            '%' => {
                let mut any = false;
                for i in 0..=n.len() {
                    any |= cur[i];
                    next[i] = any;
                    if i < n.len() && n[i] == DELIM {
                        any = false;
                    }
                }
            }
            c => {
                for i in 0..n.len() {
                    if cur[i] && n[i] == *c {
                        next[i + 1] = true;
                    }
                }
            }
        }
        cur = next;
    }
    cur[n.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcards() {
        assert!(wildcard_match("*", "A/B"));
        assert!(wildcard_match("%", "A"));
        assert!(!wildcard_match("%", "A/B"));
        assert!(wildcard_match("a/%", "A/B"));
        assert!(wildcard_match("in*", "INBOX"));
        assert!(!wildcard_match("in", "INBOX"));
        assert!(wildcard_match("*b*", "abc"));
        assert!(!wildcard_match("*b*", "acd"));
    }
}
