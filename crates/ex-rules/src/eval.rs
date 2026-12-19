//! Rule evaluation for one folder: which rules fire for a message and what they ask to be done.
//! Pure logic over a [`PropSource`]; the caller (the SMTP delivery path) executes the outcome.
//!

use crate::limits::{self, RuleError, RuleErrorRecord, RuleHistory};
use crate::props::{PropTag, PropValue};
use crate::restrict::{MatchOpts, MatchReport, PropSource, Restriction};
use crate::rule::{self, ActionData, RuleAction, op, state};
use crate::wire::Reader;

/// What happens to the message itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fate {
    /// It stays in the folder it was delivered to.
    Stay,
    /// It is delivered to another folder (a row id).
    Move(i64),
    /// OP_DELETE: it is not delivered anywhere (`TargetFolder = null`).
    Drop,
    /// OP_BOUNCE: it is refused with this code.
    Bounce(u32),
}

/// Facts about the message the action filters need.
#[derive(Debug, Clone, Copy, Default)]
pub struct MessageFacts {
    /// A delivery or read-receipt report (`ObjectClass.IsDsn` / `IsMdn`).
    pub is_report: bool,
    /// Sensitivity Private.
    pub is_private: bool,
    /// X-Auto-Response-Suppress carries AutoReply (or All).
    pub auto_reply_suppressed: bool,
    /// The sender is the mailbox owner.
    pub from_self: bool,
    /// The message already went through too many rule-generated hops (`X-Loop`), see [`is_loop`].
    pub looped: bool,
    /// X-Auto-Response-Suppress carries the OOF bit (`AutoResponseSuppress.OOF`; All counts).
    pub oof_suppressed: bool,
    /// The class is an OOF template or an Outlook recall message (`CreateWorkItemForOofReply`): never answered.
    pub no_oof_class: bool,
    /// The message has no sender address (`context.Message.Sender` is null or of an unsupported routing type).
    pub no_sender: bool,
}

/// One rule that fired and the actions it asked for that the caller must carry out.
#[derive(Debug, Clone, PartialEq)]
pub struct Job {
    pub rule_id: i64,
    pub rule_name: String,
    pub action: RuleAction,
    /// PidTagRuleTriggerHistory the generated message carries: the original's history plus this rule
    /// (`WorkItem.AppendRuleHistory`). Empty when the evaluation was given no mailbox GUID ([`RuleExtras`]).
    pub rule_history: Vec<u8>,
    /// The rule's state flags (`OofReplyWorkItem` reads `KeepOOFHistory`).
    pub rule_state: i32,
}

#[derive(Debug, Clone)]
pub struct Outcome {
    pub fate: Fate,
    /// A move already happened (a later move becomes a copy).
    pub moved: bool,
    /// Copy targets (folder rows), without duplicates.
    pub copies: Vec<i64>,
    pub mark_read: bool,
    /// OP_TAG properties in rule order.
    pub tags: Vec<(PropTag, PropValue)>,
    pub forwards: Vec<Job>,
    pub replies: Vec<Job>,
    /// Rules that failed to parse or ran into an action they cannot do: `(rule id, new state)`.
    pub in_error: Vec<(i64, i32)>,
    /// Rules that fired.
    pub matched: Vec<i64>,
    /// Client-side (OP_DEFER_ACTION and out-of-store) actions that were left to the client.
    pub deferred: usize,
    /// An out-of-store move or copy was asked for (`FolderEvaluationResult.HasDeferredMoveOrCopy`).
    pub deferred_move_or_copy: bool,
    /// OP_DELETE dropped a message that asked for a read receipt: a not-read notification goes to its sender
    /// (`DeleteWorkItem`).
    pub send_nrn: bool,
    /// A delegate action was queued (`FolderEvaluationStatus.IsMessageDelegated`).
    pub delegated: bool,
    /// Every rule that went into error, with the error code and the failing action (`MarkRuleInError` /
    /// `DisableAndMarkRuleInError`); `in_error` carries the same rules with the state to store.
    pub errors: Vec<RuleErrorRecord>,
    /// Rules whose condition matched but that had already fired on the message or an ancestor, or on a message with a
    /// too long rule history (`HasRuleFiredBefore`): they did nothing.
    pub history_loops: Vec<i64>,
    /// `ItemMovedByConversationAction`: moves were skipped because of [`RuleExtras::skip_move_rule`].
    pub moved_by_conversation_action: bool,
}

impl Outcome {
    fn new() -> Self {
        Self { fate: Fate::Stay, moved: false, copies: Vec::new(), mark_read: false, tags: Vec::new(), forwards: Vec::new(), replies: Vec::new(), in_error: Vec::new(), matched: Vec::new(), deferred: 0, deferred_move_or_copy: false, send_nrn: false, delegated: false, errors: Vec::new(), history_loops: Vec::new(), moved_by_conversation_action: false }
    }
}

pub fn is_loop(x_loop: &[String], user: &str) -> bool {
    x_loop.len() >= 3 || x_loop.iter().any(|v| v.len() >= 1000 || v.trim().eq_ignore_ascii_case(user))
}

/// What the evaluator needs to know beyond the message properties (the `IRuleEvaluationContext` members the
/// rule code asks). The default is "nothing special", which is what [`evaluate_folder`] uses.
#[derive(Debug, Clone, Default)]
pub struct EvalContext {
    /// The Deleted Items folder row: an OP_DELETE after an out-of-store move or copy is a soft delete into it
    /// (`CreateWorkItemForDelete` / `GetDeletedItemsFolder`).
    pub deleted_items: Option<i64>,
    /// The message is a delivery status report (`ObjectClass.IsDsn`); only these cannot be bounced. `None`: use
    /// [`MessageFacts::is_report`].
    pub is_dsn: Option<bool>,
    /// `RecipientReassignmentProhibited` is set: forward actions are skipped.
    pub reassignment_prohibited: bool,
    /// The message class is an approval message (`ObjectClass.IsApprovalMessage`): no rule reply.
    pub approval_message: bool,
    /// The number of `X-Loop` headers: a delegate action still runs when one header is the only loop sign
    /// (`DelegateWorkItem.Execute`).
    pub x_loop_count: usize,
    /// Per-message cap of rule forwardees (`LimitChecker.DoesExceedPerMessageForwardeeLimit`); `None` or 0: unlimited.
    pub forwardee_limit: Option<u32>,
    /// A read receipt was requested, the message names a sender or receipt addressee, and MDNs are not disabled on
    /// the mailbox: deleting it by rule sends a not-read notification.
    pub nrn_possible: bool,
    /// Rules whose provider is `JunkEmailRule` (`RuleLoader.IsJunkEmailRule`).
    pub junk_rules: Vec<i64>,
    /// The message is SCL -1 (`RuleLoader.IsSafeMessage`): junk rules are skipped.
    pub safe_message: bool,
    /// The mailbox bypasses its junk rule (`BypassJunkMailRule`).
    pub bypass_junk: bool,
}

/// More of what the evaluator asks the context (kept apart from [`EvalContext`] so that struct stays constructible by
/// literal). [`evaluate_folder_ctx`] runs with the default.
#[derive(Debug, Clone, Default)]
pub struct RuleExtras {
    /// `IRuleEvaluationContext.ShouldSkipMoveRule`: set by delivery agents that chose the delivery folder (meeting
    /// messages, teamspace) and by a conversation move; move actions are then ignored.
    pub skip_move_rule: bool,
    /// Rules that are extended (middle-tier FAI) rules (`Rule.IsExtended`): never disabled by the quota, and an external
    /// move or copy puts them in error.
    pub extended_rules: Vec<i64>,
    /// The mailbox's RulesQuota in bytes; `None`: the default, 256 KB (`RuleLoader.GetRulesQuota`).
    pub rules_quota: Option<u64>,
    /// Compare sender and recipient search keys as addresses, which disables a rule with an invalid address
    /// (`CompareAddresses`
    pub compare_addresses: bool,
    /// What the directory knows about the message's addresses (`RuleUtil.IsSameUser`).
    pub directory: Option<crate::restrict::AddressDirectory>,
    /// The mailbox's replica GUID, for the rule history GIDs; `None` turns the history check off.
    pub mailbox_guid: Option<[u8; 16]>,
    /// PidTagRuleTriggerHistory of the message.
    pub rule_history: Vec<u8>,
    /// The mailbox is out of office (`IRuleEvaluationContext.IsOof`): OOF rules are loaded only then.
    pub is_oof: bool,
}

/// Most rules evaluated per folder and message (a hostile table cannot stall delivery).
const MAX_RULES: usize = 2048;

fn skipped(r: &RuleInput, is_oof: bool) -> bool {
    let s = r.state;
    r.actions.is_none()
        || (!is_oof && limits::is_oof_state(s))
        || s & (state::LEGACY_OOF_RULE | state::TEMP_DISABLED | state::ERROR) != 0
        || (s & state::ENABLED == 0 && s & state::ONLY_WHEN_OOF_EX == 0)
}

/// The fields of a stored rule the evaluator reads (the store's `RuleRow`, without depending on `ex-store`).
#[derive(Debug, Clone)]
pub struct RuleInput {
    pub id: i64,
    pub name: String,
    pub state: i32,
    pub condition: Option<Vec<u8>>,
    pub actions: Option<Vec<u8>>,
}

/// Evaluates the rules of one folder (already in sequence order) for a message that sits in `folder`.
/// `folder_exists` says whether a rule's target folder row is a live folder of the mailbox.
pub fn evaluate_folder(folder: i64, rules: &[RuleInput], src: &dyn PropSource, facts: &MessageFacts, folder_exists: &dyn Fn(i64) -> bool) -> Outcome {
    evaluate_folder_ctx(folder, rules, src, facts, folder_exists, &EvalContext::default())
}

/// [`evaluate_folder`] with the extra context (`EvaluateRulesOnCurrentFolder`).
pub fn evaluate_folder_ctx(folder: i64, rules: &[RuleInput], src: &dyn PropSource, facts: &MessageFacts, folder_exists: &dyn Fn(i64) -> bool, ctx: &EvalContext) -> Outcome {
    evaluate_folder_full(folder, rules, src, facts, folder_exists, ctx, &RuleExtras::default())
}

/// Records that a rule went into error. `disable` also clears the enabled bit. The state builds on what an earlier error
/// of the same rule in this evaluation left.
fn mark(out: &mut Outcome, r: &RuleInput, action_type: u8, action_index: usize, error: RuleError, disable: bool) {
    let cur = out.in_error.iter().rev().find(|(id, _)| *id == r.id).map_or(r.state, |(_, s)| *s);
    let state = if disable { limits::disabled_in_error(cur) } else { cur | state::ERROR };
    out.in_error.push((r.id, state));
    out.errors.push(RuleErrorRecord { rule_id: r.id, state, disabled: disable, action_type, action_index: action_index as i32, error });
}

/// [`evaluate_folder_ctx`] with the rest of the context ([`RuleExtras`]).
pub fn evaluate_folder_full(folder: i64, rules: &[RuleInput], src: &dyn PropSource, facts: &MessageFacts, folder_exists: &dyn Fn(i64) -> bool, ctx: &EvalContext, extras: &RuleExtras) -> Outcome {
    let mut out = Outcome::new();
    let mut forwardees: u32 = 0;
    let quota = extras.rules_quota.unwrap_or(limits::DEFAULT_RULES_QUOTA);
    let owned;
    let rules = if limits::rules_size(rules, &extras.extended_rules) >= quota {
        let mut copy = rules.to_vec();
        for rec in limits::enforce_rules_quota(&mut copy, &extras.extended_rules, quota) {
            out.in_error.push((rec.rule_id, rec.state));
            out.errors.push(rec);
        }
        owned = copy;
        &owned[..]
    } else {
        rules
    };
    let history = RuleHistory::parse(&extras.rule_history);
    for r in rules.iter().take(MAX_RULES) {
        let junk = ctx.junk_rules.contains(&r.id);
        // A junk rule is skipped for a safe (SCL -1) message or a mailbox that bypasses it.
        if skipped(r, extras.is_oof) || junk && (ctx.safe_message || ctx.bypass_junk) {
            continue;
        }
        // An unparsable condition or action marks the rule in error and disables it (`DisableAndMarkRuleInError`).
        let cond = match r.condition.as_deref() {
            None => None,
            Some(b) => match Restriction::read(&mut Reader::new(b)) {
                Ok(c) => Some(c),
                Err(_) => {
                    mark(&mut out, r, 0, 0, RuleError::Parsing, true);
                    continue;
                }
            },
        };
        let Ok(actions) = rule::parse_actions(r.actions.as_deref().unwrap_or_default()) else {
            mark(&mut out, r, 0, 0, RuleError::Parsing, true);
            continue;
        };
        if let Some(c) = &cond {
            let mut report = MatchReport::default();
            let hit = c.matches_with(src, &MatchOpts { compare_addresses: extras.compare_addresses, directory: extras.directory.as_ref(), rules: true }, &mut report);
            if report.invalid_address.is_some() {
                mark(&mut out, r, 0, 0, RuleError::Parsing, true);
            }
            if !hit {
                continue;
            }
        }
        // The rule is not run again for a message it generated, or on a long history.
        if let Some(g) = &extras.mailbox_guid
            && history.has_fired(g, r.id)
        {
            out.history_loops.push(r.id);
            continue;
        }
        out.matched.push(r.id);
        out.moved_by_conversation_action = extras.skip_move_rule;
        let rule_history = extras.mailbox_guid.map(|g| history.with_rule(&g, r.id)).unwrap_or_default();
        let mut exit = false;
        for (idx, a) in actions.iter().enumerate() {
            apply_action(&mut out, a, idx, r, folder, facts, ctx, extras, &rule_history, &mut forwardees, folder_exists, &mut exit);
            if exit || matches!(out.fate, Fate::Bounce(_)) {
                break;
            }
        }
        // A processed junk email rule ends the folder's evaluation (`EvaluateRulesOnCurrentFolder`).
        if junk {
            break;
        }
        // The exit-level flag is honoured once the rule's actions are done (`EvaluateRulesOnCurrentFolder`).
        if exit || r.state & state::EXIT_AFTER_EXECUTION != 0 || matches!(out.fate, Fate::Bounce(_)) {
            break;
        }
    }
    out
}

/// Turns one action into outcome entries; a rule that fails is recorded with `mark`.
#[allow(clippy::too_many_arguments)]
fn apply_action(out: &mut Outcome, a: &RuleAction, idx: usize, r: &RuleInput, folder: i64, facts: &MessageFacts, ctx: &EvalContext, extras: &RuleExtras, rule_history: &[u8], forwardees: &mut u32, exists: &dyn Fn(i64) -> bool, exit: &mut bool) {
    let job = |a: &RuleAction| Job { rule_id: r.id, rule_name: r.name.clone(), action: a.clone(), rule_history: rule_history.to_vec(), rule_state: r.state };
    match a.kind {
        op::MOVE | op::COPY => {
            let ActionData::Folder { in_store, .. } = &a.data else { return };
            if !in_store {
                // An extended rule cannot go out of the mailbox;
                // it is marked in error (the Error flag only) and the action is still queued.
                let ext = extras.extended_rules.contains(&r.id);
                if ext {
                    mark(out, r, a.kind, idx, RuleError::Execution, false);
                }
                if a.kind == op::MOVE {
                    if extras.skip_move_rule {
                        return;
                    }
                    // A move after a move is an external copy, which checks the extended rule again.
                    if out.moved && ext {
                        mark(out, r, a.kind, idx, RuleError::Execution, false);
                    }
                }
                // Out-of-mailbox folders are the client's business: a deferred action message (Exchange creates a DAM).
                out.deferred += 1;
                out.deferred_move_or_copy = true;
                if a.kind == op::MOVE {
                    out.moved = true;
                }
                return;
            }
            if a.kind == op::MOVE && extras.skip_move_rule {
                return;
            }
            let Some(target) = a.folder_row().filter(|f| exists(*f)) else {
                mark(out, r, a.kind, idx, RuleError::NoFolder, false);
                return;
            };
            let as_copy = a.kind == op::COPY || out.moved;
            if as_copy {
                if !out.copies.contains(&target) {
                    out.copies.push(target);
                }
            } else if target == folder {
                out.moved = true;
            } else {
                out.fate = Fate::Move(target);
                out.moved = true;
            }
        }
        op::DELETE => {
            *exit = true;
            if out.deferred_move_or_copy {
                // The message went to an out-of-store folder, so it is only softly deleted.
                out.deferred += 1;
                if let Some(d) = ctx.deleted_items {
                    out.fate = Fate::Move(d);
                }
            } else {
                out.fate = Fate::Drop;
                if !out.delegated && ctx.nrn_possible {
                    out.send_nrn = true;
                }
            }
        }
        op::MARK_AS_READ => out.mark_read = true,
        op::TAG => {
            if let ActionData::Tag(t, v) = &a.data {
                out.tags.push((*t, v.clone()));
            }
        }
        op::BOUNCE => {
            if !ctx.is_dsn.unwrap_or(facts.is_report)
                && let ActionData::Bounce(code) = a.data
            {
                // Every queued work item of the folder goes.
                out.fate = Fate::Bounce(code);
                out.copies.clear();
                out.forwards.clear();
                out.replies.clear();
                out.tags.clear();
                out.mark_read = false;
                out.send_nrn = false;
                out.delegated = false;
                out.deferred = 0;
                out.deferred_move_or_copy = false;
                *exit = true;
            }
        }
        op::FORWARD => {
            let n = match &a.data {
                ActionData::Recipients(l) => l.len(),
                _ => 0,
            };
            if facts.is_report || facts.is_private || ctx.reassignment_prohibited || n == 0 {
                return;
            }
            // The count grows even when the limit is hit.
            *forwardees = forwardees.saturating_add(n as u32);
            if ctx.forwardee_limit.is_some_and(|l| l > 0 && *forwardees > l) {
                return;
            }
            if !facts.looped {
                out.forwards.push(job(a));
            }
        }
        op::DELEGATE => {
            if matches!(&a.data, ActionData::Recipients(l) if !l.is_empty()) {
                out.delegated = true;
                if !facts.looped || ctx.x_loop_count == 1 {
                    out.forwards.push(job(a));
                }
            }
        }
        op::REPLY => {
            if !(facts.from_self || facts.is_report || facts.auto_reply_suppressed || ctx.approval_message || facts.looped) {
                out.replies.push(job(a));
            }
        }
        // Deferred actions are the client's.
        op::OOF_REPLY => {
            if !(facts.is_report || facts.oof_suppressed || facts.no_oof_class || facts.no_sender) {
                out.replies.push(job(a));
            }
        }
        op::DEFER => out.deferred += 1,
        _ => mark(out, r, a.kind, idx, RuleError::Unknown, false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::props::pt;
    use crate::restrict::MapSource;

    fn cond_subject_contains(s: &str) -> Vec<u8> {
        // Content restriction: type 3, fuzzy (substring | ignore case), tag, tagged value.
        let mut w = crate::wire::Writer::new();
        w.u8(3).u32(0x0001_0001).u32(PropTag::new(0x0037, pt::UNICODE).0).u32(PropTag::new(0x0037, pt::UNICODE).0);
        PropValue::Unicode(s.into()).write(&mut w, crate::props::Style::Rop);
        w.into_vec()
    }

    fn rule_row(id: i64, cond: Option<Vec<u8>>, state: i32, actions: &[RuleAction]) -> RuleInput {
        RuleInput { id, name: format!("r{id}"), state, condition: cond, actions: Some(rule::encode_actions(actions)) }
    }

    fn none(kind: u8) -> RuleAction {
        RuleAction { kind, flavor: 0, flags: 0, data: ActionData::None }
    }

    fn src() -> Vec<(PropTag, PropValue)> {
        vec![(PropTag::new(0x0037, pt::UNICODE), PropValue::Unicode("Weekly Report".into()))]
    }

    fn eval(rules: &[RuleInput]) -> Outcome {
        let s = src();
        evaluate_folder(1, rules, &MapSource(&s), &MessageFacts::default(), &|f| f != 99)
    }

    #[test]
    fn condition_decides_and_actions_accumulate() {
        let rules = [
            rule_row(1, Some(cond_subject_contains("report")), 1, &[RuleAction::to_folder(op::MOVE, 5), none(op::MARK_AS_READ)]),
            rule_row(2, Some(cond_subject_contains("nomatch")), 1, &[none(op::DELETE)]),
        ];
        let o = eval(&rules);
        assert_eq!((o.fate, o.mark_read, o.matched.clone()), (Fate::Move(5), true, vec![1]));
    }

    #[test]
    fn stop_processing_and_delete_end_evaluation() {
        let rules = [
            rule_row(1, None, 1 | state::EXIT_AFTER_EXECUTION, &[none(op::MARK_AS_READ)]),
            rule_row(2, None, 1, &[RuleAction::to_folder(op::MOVE, 5)]),
        ];
        let o = eval(&rules);
        assert_eq!((o.fate, o.matched.clone()), (Fate::Stay, vec![1]));
        let o = eval(&[rule_row(1, None, 1, &[none(op::DELETE)]), rule_row(2, None, 1, &[none(op::MARK_AS_READ)])]);
        assert_eq!((o.fate, o.mark_read), (Fate::Drop, false));
    }

    #[test]
    fn second_move_is_a_copy_and_disabled_or_error_rules_are_skipped() {
        let rules = [
            rule_row(1, None, 1, &[RuleAction::to_folder(op::MOVE, 5)]),
            rule_row(2, None, 1, &[RuleAction::to_folder(op::MOVE, 6), RuleAction::to_folder(op::COPY, 6)]),
            rule_row(3, None, 0, &[RuleAction::to_folder(op::MOVE, 7)]),
            rule_row(4, None, 1 | state::ERROR, &[RuleAction::to_folder(op::MOVE, 8)]),
        ];
        let o = eval(&rules);
        assert_eq!((o.fate, o.copies), (Fate::Move(5), vec![6]));
    }

    #[test]
    fn broken_rules_are_marked_in_error_and_missing_folders_flag_the_rule() {
        let bad = RuleInput { id: 1, name: "bad".into(), state: 1, condition: Some(vec![0xEE]), actions: Some(rule::encode_actions(&[none(op::DELETE)])) };
        let o = eval(&[bad, rule_row(2, None, 1, &[RuleAction::to_folder(op::MOVE, 99)])]);
        assert_eq!(o.fate, Fate::Stay);
        assert_eq!(o.in_error, vec![(1, state::ERROR), (2, 1 | state::ERROR)]);
    }

    fn ext_move(row_kind: u8) -> RuleAction {
        RuleAction { kind: row_kind, flavor: 0, flags: 0, data: ActionData::Folder { in_store: false, store_eid: vec![1], folder: vec![2] } }
    }

    fn fwd(kind: u8, n: usize) -> RuleAction {
        let row = vec![(PropTag::new(0x39FE, pt::UNICODE), PropValue::Unicode("a@b.c".into()))];
        RuleAction { kind, flavor: 0, flags: 0, data: ActionData::Recipients(vec![row; n]) }
    }

    fn eval_ctx(rules: &[RuleInput], facts: &MessageFacts, ctx: &EvalContext) -> Outcome {
        let s = src();
        evaluate_folder_ctx(1, rules, &MapSource(&s), facts, &|f| f != 99, ctx)
    }

    #[test]
    fn external_move_counts_as_the_move_and_delete_then_soft_deletes() {
        // ExternalMove sets IsMessageMoved: the next in-store move is a copy.
        let o = eval(&[rule_row(1, None, 1, &[ext_move(op::MOVE), RuleAction::to_folder(op::MOVE, 5)])]);
        assert_eq!((o.fate, o.copies.clone(), o.moved), (Fate::Stay, vec![5], true));
        // Delete after the external copy: Deleted Items, not a drop, no NRN.
        let ctx = EvalContext { deleted_items: Some(9), nrn_possible: true, ..Default::default() };
        let o = eval_ctx(&[rule_row(1, None, 1, &[ext_move(op::COPY), none(op::DELETE)])], &MessageFacts::default(), &ctx);
        assert_eq!((o.fate, o.send_nrn), (Fate::Move(9), false));
    }

    #[test]
    fn delete_sends_a_not_read_notification_unless_delegated() {
        let ctx = EvalContext { nrn_possible: true, ..Default::default() };
        let o = eval_ctx(&[rule_row(1, None, 1, &[none(op::DELETE)])], &MessageFacts::default(), &ctx);
        assert_eq!((o.fate, o.send_nrn), (Fate::Drop, true));
        let o = eval_ctx(&[rule_row(1, None, 1, &[fwd(op::DELEGATE, 1), none(op::DELETE)])], &MessageFacts::default(), &ctx);
        assert_eq!((o.fate, o.send_nrn, o.delegated), (Fate::Drop, false, true));
        let o = eval(&[rule_row(1, None, 1, &[none(op::DELETE)])]);
        assert!(!o.send_nrn);
    }

    #[test]
    fn bounce_discards_every_queued_work_item_and_only_dsn_is_exempt() {
        let bounce = RuleAction { kind: op::BOUNCE, flavor: 0, flags: 0, data: ActionData::Bounce(5) };
        let rules = [rule_row(1, None, 1, &[none(op::MARK_AS_READ), RuleAction::to_folder(op::COPY, 6), fwd(op::FORWARD, 1), bounce.clone()])];
        let o = eval(&rules);
        assert_eq!((o.fate, o.mark_read, o.copies.len(), o.forwards.len()), (Fate::Bounce(5), false, 0, 0));
        // A read-receipt report (MDN) can still be bounced; a DSN cannot.
        let facts = MessageFacts { is_report: true, ..Default::default() };
        let mdn = EvalContext { is_dsn: Some(false), ..Default::default() };
        assert_eq!(eval_ctx(&rules, &facts, &mdn).fate, Fate::Bounce(5));
        assert_eq!(eval_ctx(&rules, &facts, &EvalContext::default()).fate, Fate::Stay);
    }

    #[test]
    fn forward_and_delegate_preconditions_differ() {
        let one = |k| [rule_row(1, None, 1, &[fwd(k, 1)])];
        let private = MessageFacts { is_private: true, ..Default::default() };
        assert!(eval_ctx(&one(op::FORWARD), &private, &EvalContext::default()).forwards.is_empty());
        assert_eq!(eval_ctx(&one(op::DELEGATE), &private, &EvalContext::default()).forwards.len(), 1);
        let report = MessageFacts { is_report: true, ..Default::default() };
        assert_eq!(eval_ctx(&one(op::DELEGATE), &report, &EvalContext::default()).forwards.len(), 1);
        let prohibited = EvalContext { reassignment_prohibited: true, ..Default::default() };
        assert!(eval_ctx(&one(op::FORWARD), &MessageFacts::default(), &prohibited).forwards.is_empty());
        // Loop: forward stops; delegate goes on when there is a single X-Loop header.
        let looped = MessageFacts { looped: true, ..Default::default() };
        assert!(eval_ctx(&one(op::FORWARD), &looped, &EvalContext { x_loop_count: 1, ..Default::default() }).forwards.is_empty());
        assert_eq!(eval_ctx(&one(op::DELEGATE), &looped, &EvalContext { x_loop_count: 1, ..Default::default() }).forwards.len(), 1);
        assert!(eval_ctx(&one(op::DELEGATE), &looped, &EvalContext { x_loop_count: 3, ..Default::default() }).forwards.is_empty());
    }

    #[test]
    fn forwardee_limit_is_per_message_and_accumulates() {
        let rules = [rule_row(1, None, 1, &[fwd(op::FORWARD, 2)]), rule_row(2, None, 1, &[fwd(op::FORWARD, 2)])];
        let ctx = EvalContext { forwardee_limit: Some(3), ..Default::default() };
        let o = eval_ctx(&rules, &MessageFacts::default(), &ctx);
        assert_eq!(o.forwards.iter().map(|j| j.rule_id).collect::<Vec<_>>(), vec![1]);
        assert_eq!(eval_ctx(&rules, &MessageFacts::default(), &EvalContext::default()).forwards.len(), 2);
    }

    #[test]
    fn reply_to_approval_messages_is_skipped() {
        let reply = RuleAction { kind: op::REPLY, flavor: 0, flags: 0, data: ActionData::Reply { folder: crate::ids::StoreId::new(1, 0), message: crate::ids::StoreId::new(1, 0), guid: uuid::Uuid::nil() } };
        let rules = [rule_row(1, None, 1, &[reply])];
        assert_eq!(eval(&rules).replies.len(), 1);
        assert!(eval_ctx(&rules, &MessageFacts::default(), &EvalContext { approval_message: true, ..Default::default() }).replies.is_empty());
    }

    #[test]
    fn oof_reply_rules_run_only_while_oof_and_skip_reports_suppressed_and_templates() {
        let oof = RuleAction { kind: op::OOF_REPLY, flavor: 0, flags: 0, data: ActionData::Reply { folder: crate::ids::StoreId::new(1, 0), message: crate::ids::StoreId::new(1, 0), guid: uuid::Uuid::nil() } };
        let run = |state: i32, is_oof: bool, facts: MessageFacts| {
            let rules = [rule_row(1, None, state, std::slice::from_ref(&oof))];
            let extras = RuleExtras { is_oof, ..Default::default() };
            evaluate_folder_full(1, &rules, &MapSource(&src()), &facts, &|_| true, &EvalContext::default(), &extras)
        };
        let f = MessageFacts::default();
        assert!(run(1 | state::ONLY_WHEN_OOF, false, f).replies.is_empty());
        let o = run(1 | state::ONLY_WHEN_OOF | state::KEEP_OOF_HISTORY, true, f);
        assert_eq!((o.replies.len(), o.replies[0].rule_state & state::KEEP_OOF_HISTORY), (1, state::KEEP_OOF_HISTORY));
        // OnlyWhenOOFEx rules need no Enabled bit; the legacy OOF rule never runs; an ordinary rule runs in both modes.
        assert_eq!(run(state::ONLY_WHEN_OOF_EX, true, f).replies.len(), 1);
        assert!(run(state::ONLY_WHEN_OOF_EX, false, f).replies.is_empty());
        assert!(run(1 | state::ONLY_WHEN_OOF | state::LEGACY_OOF_RULE, true, f).replies.is_empty());
        assert_eq!(run(1, true, f).replies.len(), 1);
        assert_eq!(run(1, false, f).replies.len(), 1);
        for facts in [MessageFacts { is_report: true, ..f }, MessageFacts { oof_suppressed: true, ..f }, MessageFacts { no_oof_class: true, ..f }, MessageFacts { no_sender: true, ..f }] {
            assert!(run(1, true, facts).replies.is_empty());
        }
        // A plain auto-reply suppression is not an OOF suppression, and the loop is the work item's check.
        assert_eq!(run(1, true, MessageFacts { auto_reply_suppressed: true, looped: true, ..f }).replies.len(), 1);
    }

    #[test]
    fn junk_rule_is_skipped_for_safe_mail_and_ends_the_folder() {
        let rules = [rule_row(1, None, 1, &[RuleAction::to_folder(op::MOVE, 5)]), rule_row(2, None, 1, &[none(op::MARK_AS_READ)])];
        let mut ctx = EvalContext { junk_rules: vec![1], ..Default::default() };
        let o = eval_ctx(&rules, &MessageFacts::default(), &ctx);
        assert_eq!((o.fate, o.mark_read, o.matched.clone()), (Fate::Move(5), false, vec![1]));
        ctx.safe_message = true;
        let o = eval_ctx(&rules, &MessageFacts::default(), &ctx);
        assert_eq!((o.fate, o.mark_read), (Fate::Stay, true));
    }

    fn eval_full(rules: &[RuleInput], src: &[(PropTag, PropValue)], extras: &RuleExtras) -> Outcome {
        evaluate_folder_full(1, rules, &MapSource(src), &MessageFacts::default(), &|f| f != 99, &EvalContext::default(), extras)
    }

    fn sender_key_eq(key: &[u8]) -> Vec<u8> {
        let mut w = crate::wire::Writer::new();
        let tag = PropTag::new(0x0C1D, pt::BINARY);
        w.u8(4).u8(crate::restrict::RELOP_EQ).u32(tag.0).u32(tag.0);
        PropValue::Binary(key.to_vec()).write(&mut w, crate::props::Style::Rop);
        w.into_vec()
    }

    #[test]
    fn invalid_rule_address_disables_the_rule_and_marks_it_in_error() {
        let msg = vec![(PropTag::new(0x0C1D, pt::BINARY), PropValue::Binary(b"SMTP:a@b.c\0".to_vec()))];
        let on = RuleExtras { compare_addresses: true, ..Default::default() };
        // Valid key, case-insensitive address match.
        let rules = [rule_row(1, Some(sender_key_eq(b"SMTP:A@B.C\0")), 1, &[none(op::MARK_AS_READ)])];
        let o = eval_full(&rules, &msg, &on);
        assert_eq!((o.matched.clone(), o.in_error.len()), (vec![1], 0));
        // Not an address (no prefix): disabled, error flag, Parsing; the rule does not match.
        for bad in [&b"nonsense"[..], b"SMTP:", b"SMTP:not an address\0"] {
            let rules = [rule_row(1, Some(sender_key_eq(bad)), 1 | state::EXIT_AFTER_EXECUTION, &[none(op::MARK_AS_READ)])];
            let o = eval_full(&rules, &msg, &on);
            assert!(o.matched.is_empty(), "{bad:?}");
            assert_eq!(o.in_error, vec![(1, state::EXIT_AFTER_EXECUTION | state::ERROR)]);
            assert_eq!((o.errors[0].error, o.errors[0].disabled, o.errors[0].action_type), (RuleError::Parsing, true, 0));
        }
        // The plain byte comparison is all mailbox delivery does.
        let rules = [rule_row(1, Some(sender_key_eq(b"nonsense")), 1, &[none(op::MARK_AS_READ)])];
        let o = eval_full(&rules, &msg, &RuleExtras::default());
        assert!(o.in_error.is_empty() && o.matched.is_empty());
    }

    #[test]
    fn a_rule_that_fired_before_or_a_long_history_is_a_loop() {
        let g = [3u8; 16];
        let rules = [rule_row(1, None, 1, &[none(op::MARK_AS_READ)]), rule_row(2, None, 1, &[fwd(op::FORWARD, 1)])];
        let mut extras = RuleExtras { mailbox_guid: Some(g), ..Default::default() };
        let o = eval_full(&rules, &src(), &extras);
        assert_eq!((o.matched.clone(), o.history_loops.len()), (vec![1, 2], 0));
        // A forwarded copy carries the history with this rule added.
        assert_eq!(RuleHistory::parse(&o.forwards[0].rule_history).len(), 1);
        extras.rule_history = o.forwards[0].rule_history.clone();
        // Rule 2 fired for the ancestor: it is skipped, rule 1 still runs.
        extras.rule_history = RuleHistory::parse(&extras.rule_history).to_bytes();
        let o = eval_full(&rules, &src(), &extras);
        assert_eq!((o.matched.clone(), o.history_loops.clone()), (vec![1], vec![2]));
        // More than 11 entries stop every rule.
        extras.rule_history = vec![0u8; limits::GID_SIZE * 12];
        let o = eval_full(&rules, &src(), &extras);
        assert_eq!((o.matched.len(), o.history_loops.len()), (0, 2));
        // Without a mailbox GUID the check is off (evaluate_folder_ctx).
        assert_eq!(eval(&rules).matched.len(), 2);
    }

    #[test]
    fn rules_quota_is_enforced_before_evaluation_and_reported_with_the_error_code() {
        let big = vec![0u8; 150_000];
        let rules = [
            rule_row(1, None, 1, &[none(op::MARK_AS_READ)]),
            RuleInput { condition: Some(big.clone()), ..rule_row(2, None, 1, &[none(op::MARK_AS_READ)]) },
            RuleInput { condition: Some(big), ..rule_row(3, None, 1, &[none(op::MARK_AS_READ)]) },
        ];
        // The condition blobs are junk, but the quota check happens first: the last rule is disabled, the others are
        // parsed (rule 2 does not parse and is disabled too).
        let o = eval_full(&rules, &src(), &RuleExtras::default());
        assert_eq!(o.errors[0].rule_id, 3);
        assert_eq!((o.errors[0].error, o.errors[0].state), (RuleError::FolderOverQuota, state::ERROR));
        assert_eq!(o.in_error[0], (3, state::ERROR));
        assert!(o.errors.iter().all(|e| e.rule_id != 1));
        // A bigger quota leaves the rules alone (apart from the parse failures).
        let o = eval_full(&rules, &src(), &RuleExtras { rules_quota: Some(10_000_000), ..Default::default() });
        assert!(o.errors.iter().all(|e| e.error == RuleError::Parsing));
    }

    #[test]
    fn skip_move_rule_ignores_moves_and_is_shared() {
        let rules = [rule_row(1, None, 1, &[RuleAction::to_folder(op::MOVE, 5), RuleAction::to_folder(op::COPY, 6), ext_move(op::MOVE)])];
        let o = eval_full(&rules, &src(), &RuleExtras { skip_move_rule: true, ..Default::default() });
        assert_eq!((o.fate, o.copies.clone(), o.deferred, o.moved, o.moved_by_conversation_action), (Fate::Stay, vec![6], 0, false, true));
        let o = eval_full(&rules, &src(), &RuleExtras::default());
        assert_eq!((o.fate, o.moved_by_conversation_action), (Fate::Move(5), false));
    }

    #[test]
    fn extended_rule_moving_out_of_the_mailbox_is_marked_in_error() {
        let rules = [rule_row(1, None, 1, &[ext_move(op::MOVE)]), rule_row(2, None, 1, &[ext_move(op::COPY)]), rule_row(3, None, 1, &[ext_move(op::COPY)])];
        let extras = RuleExtras { extended_rules: vec![1, 2], ..Default::default() };
        let o = eval_full(&rules, &src(), &extras);
        // Error flag only (the rule stays enabled), Execution, and the deferred action is still queued.
        assert_eq!(o.in_error, vec![(1, 1 | state::ERROR), (2, 1 | state::ERROR)]);
        assert!(o.errors.iter().all(|e| e.error == RuleError::Execution && !e.disabled));
        assert_eq!((o.errors[0].action_type, o.errors[0].action_index, o.deferred), (op::MOVE, 0, 3));
    }

    #[test]
    fn errors_carry_the_failing_action() {
        let o = eval(&[rule_row(2, None, 1, &[none(op::MARK_AS_READ), RuleAction::to_folder(op::MOVE, 99)])]);
        assert_eq!((o.errors[0].error, o.errors[0].action_type, o.errors[0].action_index), (RuleError::NoFolder, op::MOVE, 1));
    }

    #[test]
    fn loop_detection_follows_exchange() {
        assert!(is_loop(&["a".into(), "b".into(), "c".into()], "me@x"));
        assert!(is_loop(&["ME@x".into()], "me@x"));
        assert!(!is_loop(&["other@x".into()], "me@x"));
    }
}
