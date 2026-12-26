//! `AsyncServiceManager`: the workflows ECP runs on a background thread (`AsyncMode="AsynchronousOnly"`, `AsyncRunning="true"`,
//! `BulkEditWorkflow` and `BulkCustomMaximumEventExpectedWorkflow`, `WSDataHandler.Execute`). The request is answered with a
//! `ProgressId`; the client polls `GetProgress` and reads the workflow's own answer there, with its `ProgressRecord`.
//! exmail runs the workflow before it answers, so the first poll always finds it finished.

use std::collections::VecDeque;
use std::sync::Mutex;

use super::service::error_record;
use super::workflow::ErrRec;
use crate::fault::js_string;

/// What the workflow's `ProgressCalculator` counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Calculator {
    /// `SingleOperationProgressCalculator` (the default).
    Single,
    /// `BulkEditProgressCalculator`: one event per piped identity.
    BulkEdit,
    /// `MaximumCountProgressCalculator` (`BulkCustomMaximumEventExpectedWorkflow`).
    MaximumCount,
}

/// `ProgressRecord`. A calculator only counts when a cmdlet writes a PowerShell progress record
/// (`AsyncServiceManager.RegisterPowerShellToActivity`, `Streams.Progress.DataAdded`). The cmdlets of the bulk edit
/// workflows write none (lab: `Set-User`, `Set-Mailbox`, `Set-CASMailbox`, `Set-Contact`, `Enable-Mailbox`,
/// `Disable-Mailbox`), so their counts stay 0 and their errors stay in `ErrorRecords`; `Add-MailboxPermission` and
/// `Remove-MailboxPermission` write one for each piped mailbox.
#[derive(Debug, Clone)]
pub struct Progress {
    pub calculator: Calculator,
    pub max_count: usize,
    events: usize,
    failed: usize,
    errors: Vec<ErrRec>,
}

impl Progress {
    pub fn new(calculator: Calculator) -> Progress {
        Progress { calculator, max_count: 0, events: 0, failed: 0, errors: Vec::new() }
    }

    /// Whether `cmdlet` writes progress records in this workflow (their errors go to the `ProgressRecord`).
    pub fn reports(&self, cmdlet: &str) -> bool {
        self.calculator == Calculator::MaximumCount
            && (cmdlet.eq_ignore_ascii_case("Add-MailboxPermission") || cmdlet.eq_ignore_ascii_case("Remove-MailboxPermission"))
    }

    /// `MaximumCountProgressCalculator.CalculateProgressImpl`.
    pub fn event(&mut self, error: Option<ErrRec>) {
        self.events += 1;
        if let Some(e) = error {
            self.failed = 1;
            self.errors.push(e);
        }
    }

    fn percent(&self) -> usize {
        if self.events > self.max_count { 100 } else { (self.events * 100).checked_div(self.max_count).unwrap_or(0) }
    }

    /// The `ProgressRecord` of a finished work item (`HasCompleted`), members in contract order.
    pub fn json(&self) -> String {
        let mut o = String::from("{\"Errors\":");
        if self.errors.is_empty() {
            o.push_str("null");
        } else {
            o.push('[');
            for (i, e) in self.errors.iter().enumerate() {
                if i > 0 {
                    o.push(',');
                }
                error_record(&mut o, e);
            }
            o.push(']');
        }
        o.push_str(&format!(
            ",\"FailedCount\":{},\"HasCompleted\":true,\"IsCancelled\":false,\"MaxCount\":{},\"Percent\":{},\"Status\":null,\"SucceededCount\":0}}",
            self.failed,
            self.max_count,
            self.percent()
        ));
        o
    }
}

/// Finished work items nobody has read yet: bounded per user and overall, the oldest dropped first.
const MAX_PER_USER: usize = 8;
const MAX_ITEMS: usize = 128;

struct Item {
    user: String,
    id: String,
    result: String,
}

static ITEMS: Mutex<VecDeque<Item>> = Mutex::new(VecDeque::new());

fn new_id() -> String {
    let mut b = [0u8; 16];
    // A failing random source would only make the id guessable by its own user.
    let _ = getrandom::fill(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
}

/// Keeps a finished answer and returns its `ProgressId`.
pub fn register(user: &str, result: String) -> String {
    let id = new_id();
    if let Ok(mut q) = ITEMS.lock() {
        while q.iter().filter(|i| i.user == user).count() >= MAX_PER_USER {
            let Some(p) = q.iter().position(|i| i.user == user) else { break };
            q.remove(p);
        }
        while q.len() >= MAX_ITEMS {
            q.pop_front();
        }
        q.push_back(Item { user: user.to_owned(), id: id.clone(), result });
    }
    id
}

/// `GetProgress` of a finished item: the stored answer, removed.
pub fn take(user: &str, id: &str) -> Option<String> {
    let mut q = ITEMS.lock().ok()?;
    let p = q.iter().position(|i| i.user == user && i.id.eq_ignore_ascii_case(id))?;
    q.remove(p).map(|i| i.result)
}

/// Adds a member after `IsDDIEnabled` (the contract's members are in alphabetical order: it is followed by `ProgressId`,
/// `ProgressRecord` and `Warnings`).
pub fn with_member(envelope: &str, name: &str, json: &str) -> String {
    let mark = "\"IsDDIEnabled\":false";
    match envelope.find(mark) {
        Some(p) => {
            let at = p + mark.len();
            format!("{},{}:{}{}", &envelope[..at], js_string(name), json, &envelope[at..])
        }
        None => envelope.to_owned(),
    }
}
