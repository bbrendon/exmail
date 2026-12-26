//! `/ecp/RulesEditor/MailboxFolders.svc`: the folder tree of the logged-on user's mailbox (the folder pickers of the Inbox rules
//! and voice mail pages).
//!
//! Trace: `analysis/112-ecp-options-trace.md` section 14.

use super::{Results, parse_args};
use crate::ddi::LiveHost;
use crate::ddi::expr::ExprHost;
use crate::ddi::value::V;
use crate::ddi::workflow::Fault;
use crate::fault::js_string;
use ex_directory::shell::Value;

pub const PATH: &str = "/ecp/ruleseditor/mailboxfolders.svc";
const GET: &str = "Get-MailboxFolder";
const NEW: &str = "New-MailboxFolder";
const GET_LIST_ROLE: &str = "Get-MailboxFolder?Recurse&MailFolderOnly&ResultSize@R:Self";
const NEW_ROLE: &str = "New-MailboxFolder?Name&Parent@W:Self";
/// `MailboxFolderFilter`: `ResultSize = int.MaxValue`.
const RESULT_SIZE: i64 = 2_147_483_647;
/// Bound on the folders one answer links (the cmdlet's own limit is the result size).
const MAX_ROWS: usize = 100_000;

/// `Microsoft.Exchange.Data.Storage.DefaultFolderType` values `LinkFolders` and `CompareTo` test.
fn default_folder_type(name: &str) -> i64 {
    match name {
        "Calendar" => 1,
        "Contacts" => 2,
        "DeletedItems" => 3,
        "Drafts" => 4,
        "Inbox" => 5,
        "JunkEmail" => 6,
        "Journal" => 7,
        "Notes" => 8,
        "Outbox" => 9,
        "SentItems" => 10,
        "Tasks" => 11,
        "Root" => 34,
        _ => 0,
    }
}

/// `MailboxFolder.FoldersToShowFirst`; every other type shows after them.
fn show_first(t: i64) -> u8 {
    match t {
        5 => 1,
        4 => 2,
        10 => 3,
        3 => 4,
        _ => 5,
    }
}

struct Node {
    id: String,
    name: String,
    kind: i64,
    path: Vec<String>,
    children: Vec<usize>,
}

pub async fn call(host: &LiveHost, method: &str, body: &[u8]) -> Result<Option<String>, Fault> {
    let m = if method.eq_ignore_ascii_case("GetList") {
        "GetList"
    } else if method.eq_ignore_ascii_case("NewObject") {
        "NewObject"
    } else {
        return Ok(None);
    };
    let args = parse_args(m, body)?;
    if !host.is_in_role(if m == "GetList" { GET_LIST_ROLE } else { NEW_ROLE }) {
        return Err(Fault::denied());
    }
    Ok(Some(if m == "GetList" { get_list(host, &args).await? } else { new_object(host, &args).await? }))
}

/// `FolderPickerType` of the filter: 0 `RulesFolderPicker`, 1 `VoiceMailFolderPicker` (the JSON number of the enum).
fn picker_type(args: &super::Args) -> Result<i64, Fault> {
    // `filter.FolderPickerType` of a null filter: a `NullReferenceException` (lab)
    let Some(filter) = args.get("filter").filter(|f| f.is_object()) else {
        return Err(Fault::Exception {
            ty: "System.NullReferenceException",
            message: "Object reference not set to an instance of an object.".to_owned(),
            cause: None,
        });
    };
    Ok(filter.get("FolderPickerType").and_then(serde_json::Value::as_i64).unwrap_or(0))
}

fn text(o: &[(String, V)], n: &str) -> String {
    o.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v.to_text()).unwrap_or_default()
}

fn path_of(o: &[(String, V)]) -> Vec<String> {
    match o.iter().find(|(k, _)| k.eq_ignore_ascii_case("FolderPath")).map(|(_, v)| v) {
        Some(V::List(l)) => l.iter().map(V::to_text).collect(),
        _ => Vec::new(),
    }
}

/// `MailboxFolder.CompareTo`: the folders shown first, then the names (culture compare: case-insensitive first).
fn compare(a: &Node, b: &Node) -> std::cmp::Ordering {
    show_first(a.kind)
        .cmp(&show_first(b.kind))
        .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        .then_with(|| b.name.cmp(&a.name))
}

fn write_node(out: &mut String, nodes: &[Node], i: usize, root_name: Option<&str>, depth: usize) {
    let n = &nodes[i];
    // `NodeInfo`/`MailboxFolder` members: `CanNewSubNode`, `ID`, `Name`, `Children`, `IsInboxFolder` (`ExtendedFolderFlags` of these folders are none)
    out.push_str("{\"__type\":\"MailboxFolder:ECP\",\"CanNewSubNode\":true,\"ID\":");
    out.push_str(&js_string(&n.id));
    out.push_str(",\"Name\":");
    out.push_str(&js_string(root_name.unwrap_or(&n.name)));
    out.push_str(",\"Children\":[");
    if depth < 256 {
        for (k, c) in n.children.iter().enumerate() {
            if k > 0 {
                out.push(',');
            }
            write_node(out, nodes, *c, None, depth + 1);
        }
    }
    out.push_str(&format!("],\"IsInboxFolder\":{}}}", n.kind == 5));
}

/// The answer with its `Output` array replaced by `output` (a JSON array text).
fn with_output(r: &Results, output: &str) -> String {
    let j = r.json();
    match j.rfind("\"Output\":[") {
        Some(p) => format!("{}\"Output\":{output}}}", &j[..p]),
        None => j,
    }
}

/// `MailboxFolders.GetList`: `Get-MailboxFolder -Recurse -MailFolderOnly -ResultSize`, then `LinkFolders`.
async fn get_list(host: &LiveHost, args: &super::Args) -> Result<String, Fault> {
    let picker = picker_type(args)?;
    let mut r = Results::new("MailboxFolder");
    let params = vec![
        ("Recurse".to_owned(), Value::Bool(true)),
        ("MailFolderOnly".to_owned(), Value::Bool(true)),
        ("ResultSize".to_owned(), Value::Int(RESULT_SIZE)),
    ];
    let Some(objs) = r.run(host, GET, params).await else {
        return Ok(r.json());
    };
    let mut nodes: Vec<Node> = objs
        .iter()
        .take(MAX_ROWS)
        .map(|o| Node {
            id: text(o, "FolderStoreObjectId"),
            name: text(o, "Name"),
            kind: default_folder_type(&text(o, "DefaultFolderType")),
            path: path_of(o),
            children: Vec::new(),
        })
        .collect();
    // the parent of a folder is the one whose path is its own without the last name (`ParentFolder.StoreObjectId` of the original)
    let by_path: std::collections::HashMap<Vec<String>, usize> = nodes.iter().enumerate().map(|(i, n)| (n.path.clone(), i)).collect();
    let mut root = None;
    for j in 0..nodes.len() {
        let kind = nodes[j].kind;
        if kind == 21 {
            continue;
        }
        match picker {
            1 if !matches!(kind, 0 | 5 | 34) => continue,
            1 => {}
            0 if kind == 9 => continue,
            0 => {}
            _ => {
                return Err(Fault::Exception { ty: "System.NotSupportedException", message: "Specified method is not supported.".to_owned(), cause: None });
            }
        }
        if let Some((_, parent)) = nodes[j].path.split_last()
            && kind != 34
            && let Some(p) = by_path.get(parent)
        {
            nodes[*p].children.push(j);
        }
    }
    for (i, n) in nodes.iter().enumerate() {
        if n.kind == 34 {
            root = Some(i);
            break;
        }
    }
    let order: Vec<Vec<usize>> = (0..nodes.len())
        .map(|i| {
            let mut c = nodes[i].children.clone();
            c.sort_by(|a, b| compare(&nodes[*a], &nodes[*b]));
            c
        })
        .collect();
    for (n, c) in nodes.iter_mut().zip(order) {
        n.children = c;
    }
    let out = match root {
        Some(i) => {
            // `rows[k].Name = RbacPrincipal.Current.Name`
            let (address, display) = ExprHost::executing_user(host);
            let name = if display.is_empty() { address } else { display };
            let mut s = String::from("[");
            write_node(&mut s, &nodes, i, Some(&name), 0);
            s.push(']');
            s
        }
        None => "null".to_owned(),
    };
    Ok(with_output(&r, &out))
}

/// `NewMailboxFolder` -> `New-MailboxFolder -Name -Parent`; the answer is the new folder as a `MailboxFolder`.
async fn new_object(host: &LiveHost, args: &super::Args) -> Result<String, Fault> {
    let Some(p) = args.get("properties").filter(|p| p.is_object()) else {
        return Err(super::fault_if_null("properties"));
    };
    let mut r = Results::new("MailboxFolder");
    let mut params = Vec::new();
    for k in ["Name", "Parent"] {
        if let Some(s) = p.get(k).and_then(|v| v.as_str()) {
            params.push((k.to_owned(), Value::Str(s.chars().take(4096).collect())));
        }
    }
    let Some(objs) = r.run(host, NEW, params).await else {
        return Ok(r.json());
    };
    let mut out = String::from("[");
    for (i, o) in objs.iter().take(1).enumerate() {
        let n = Node {
            id: text(o, "FolderStoreObjectId"),
            name: text(o, "Name"),
            kind: default_folder_type(&text(o, "DefaultFolderType")),
            path: path_of(o),
            children: Vec::new(),
        };
        if i > 0 {
            out.push(',');
        }
        write_node(&mut out, std::slice::from_ref(&n), 0, None, 0);
    }
    out.push(']');
    Ok(with_output(&r, &out))
}
