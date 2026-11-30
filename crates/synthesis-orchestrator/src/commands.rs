//! The owner's side of the commands a surface queued (ADR-016 item 11, ADR-019 section 5).
//!
//! A surface only inserts a command row; the one writer of the outcome applies it here, exactly
//! once. Before the commands, the decision driver settles expiry and invalidation, so a resolve
//! that races either one finds the decision already `expired` or `invalidated` and is `stale`:
//! an expired decision is never approved. A person's answer may ask to be held for a few seconds
//! (`hold_ms`): it stays `queued` until then, and `command.revert` (Undo) cancels it. Reverts are
//! applied first in every cycle, and nothing already applied is ever reverted. [`apply_lifecycle`]
//! applies `outcome.start|pause|resume|cancel|ack` the same way; a kind nobody here knows stays
//! `queued`.
//!
//! `outcome.contract.revise` (an `edit_scope` answer, B4) stores a revised contract as the next
//! version, unapproved. Approving it (`outcome.contract.approve`, bound to its hash) is what moves
//! the outcome: the store rebinds and the decision driver, run right after, invalidates every
//! decision and revokes every unused grant of the old version; [`replan_after_revise`] then stores
//! the new plan and the outcome runs again.

use serde_json::{Value, json};
use synthesis_core::outcome::{Contract, DecisionState, OutcomeState, WorkItemId};
use synthesis_events::Record;
use synthesis_session::Error as StoreError;
use synthesis_session::outcome::{
    CommandRecord, CommandState, Effects, NewMessage, OutcomeWriter, REVERT, REVERTIBLE,
    Resolution, Sent, Surface,
};
use time::OffsetDateTime;

use crate::gateway::{Action, Principal, audit, authorize};
use crate::planner::{Planner, make_plan, replan};
use crate::sched::{Control, Decisions, SchedError};
use crate::{DecisionDriver, current_binding_for, plan_binding_for};

/// Applies every queued command this build knows; returns the ones finished now, oldest first.
pub fn apply_queued(
    w: &mut OutcomeWriter,
    now: OffsetDateTime,
) -> Result<Vec<CommandRecord>, SchedError> {
    apply_queued_with(w, now, &mut DecisionDriver::default())
}

/// [`apply_queued`] with the owner's decision driver (it carries the user's `planner.max_items`).
pub fn apply_queued_with(
    w: &mut OutcomeWriter,
    now: OffsetDateTime,
    driver: &mut DecisionDriver,
) -> Result<Vec<CommandRecord>, SchedError> {
    driver.drive(w, now)?;
    let mut done = vec![];
    // every Undo first, so an answer it names is cancelled before it could be applied
    for undo in [true, false] {
        for c in w.queued_commands(w.id())? {
            if undo != (c.kind == REVERT)
                || !matches!(
                    c.kind.as_str(),
                    REVERT
                        | "decision.resolve"
                        | "outcome.contract.approve"
                        | "outcome.contract.revise"
                        | "attempt.message"
                )
                || c.held_until().is_some_and(|until| now < until)
            {
                continue;
            }
            if let Some(rec) = refuse_unless_allowed(w, &c)? {
                done.push(rec);
                continue;
            }
            // an answer that waited its hold never lands on an outcome that ended meanwhile
            if c.held_until().is_some() && w.get_outcome(w.id())?.state.is_terminal() {
                done.push(finish(
                    w,
                    &c,
                    CommandState::Stale,
                    json!({"reason": "the outcome ended while the answer was held"}),
                )?);
                continue;
            }
            let run = match c.kind.as_str() {
                REVERT => revert(w, &c, driver),
                "decision.resolve" => resolve(w, &c, driver),
                "outcome.contract.approve" => approve(w, &c),
                "outcome.contract.revise" => revise(w, &c),
                "attempt.message" => message(w, &c),
                _ => continue,
            };
            let rec = match run {
                Ok(rec) => rec,
                // the database or the disk failed: stop, the commands stay queued
                Err(e @ (StoreError::Sqlite(_) | StoreError::Io(_) | StoreError::Locked(_))) => {
                    return Err(e.into());
                }
                // anything else is about this command: refuse it with a generic reason (no row text
                // or path reaches a surface) and go on with the others
                Err(_) => deny(w, &c, "the command could not be applied")?,
            };
            // an Undo that arrived in this cycle keeps its target queued for the next one
            if rec.state != CommandState::Queued {
                done.push(rec);
            }
        }
    }
    // a contract that was just rebound: decisions and grants of the old version die now, not on a later tick
    if done
        .iter()
        .any(|c| c.kind == "outcome.contract.approve" && c.state == CommandState::Applied)
    {
        driver.drive(w, now)?;
    }
    Ok(done)
}

/// The gateway's verdict on a queued command: the principal is the surface the endpoint link
/// attached as when the row was queued, the action comes from the kind (an unknown kind is denied).
fn gate(c: &CommandRecord) -> (Principal, Option<Action>) {
    (Principal::User(c.from_surface), Action::parse(&c.kind))
}

/// Writes the command's `policy.decision` in the transaction that finishes it, so a replay (the
/// row is no longer queued) never audits twice.
fn audit_in(
    tx: &mut synthesis_session::outcome::OutcomeTx<'_, '_>,
    c: &CommandRecord,
) -> Result<(), StoreError> {
    let (p, a) = gate(c);
    tx.emit(synthesis_events::outcome::POLICY_DECISION, audit(p, a))?;
    Ok(())
}

/// The one policy point of the owner's commands: a command the gateway does not allow is finished
/// `denied` (and audited) without being looked at.
fn refuse_unless_allowed(
    w: &mut OutcomeWriter,
    c: &CommandRecord,
) -> Result<Option<CommandRecord>, StoreError> {
    let (p, a) = gate(c);
    if authorize(p, a).allow {
        return Ok(None);
    }
    deny(w, c, "this principal may not do this").map(Some)
}

/// A refusal that changed nothing: any validation error of the store, mapped to `denied`.
fn refused(e: &StoreError) -> bool {
    matches!(e, StoreError::Invalid(_) | StoreError::InvalidTransition(_))
}

fn finish(
    w: &mut OutcomeWriter,
    c: &CommandRecord,
    state: CommandState,
    body: Value,
) -> Result<CommandRecord, StoreError> {
    w.apply_command(&c.idempotency_key, |tx, _| {
        audit_in(tx, c)?;
        Ok((state, body.clone()))
    })
}

fn deny(
    w: &mut OutcomeWriter,
    c: &CommandRecord,
    why: impl ToString,
) -> Result<CommandRecord, StoreError> {
    finish(
        w,
        c,
        CommandState::Denied,
        json!({"reason": why.to_string()}),
    )
}

fn resolve(
    w: &mut OutcomeWriter,
    c: &CommandRecord,
    driver: &DecisionDriver,
) -> Result<CommandRecord, StoreError> {
    let mut r = match Resolution::from_command(c) {
        Ok(r) => r,
        Err(e) => return deny(w, c, e),
    };
    let Some(d) = w
        .list_decisions(w.id())?
        .into_iter()
        .find(|d| d.id == r.decision_id)
    else {
        return deny(w, c, "no such decision in this outcome");
    };
    // fail closed: a row whose state cannot be verified is not resolved by anyone
    let state = match w.decision_state(&d.id) {
        Ok(s) => s,
        Err(e) => return deny(w, c, e),
    };
    let body = json!({"decision_id": d.id, "state": state, "revision": d.revision});
    match state {
        DecisionState::Pending => {}
        DecisionState::Approved | DecisionState::Rejected | DecisionState::NeedsMoreInfo => {
            return finish(w, c, CommandState::AlreadyResolved, body);
        }
        DecisionState::Expired | DecisionState::Invalidated => {
            return finish(w, c, CommandState::Stale, body);
        }
        DecisionState::Preparing => return deny(w, c, "the decision is not open yet"),
    }
    let current = if d.kind == "plan_approval" {
        plan_binding_for(w, &d)?
    } else {
        let Some((_, current)) = current_binding_for(w, &d, None)? else {
            return deny(w, c, "the decision has no work item binding");
        };
        current
    };
    // the record of the answer: what the owner itself rates the decision at the time it applies it
    let ceiling = driver.max_attempts.min(w.max_attempts_ceiling());
    let rated = crate::tier::assess(w, &w.get_outcome(w.id())?, &d, ceiling);
    let one_tap = match c.params.get("mechanism").map(Value::as_str) {
        None | Some(Some("card")) => false,
        Some(Some("one_tap")) => true,
        Some(_) => return deny(w, c, "no such way to answer"),
    };
    // the surface says what it showed; the owner decides again from what is stored now (only a T1
    // decision has a recommendation at all)
    let offered = rated.recommended.as_ref().map(|(id, _)| id.as_str());
    if one_tap && !(driver.one_tap && offered == Some(r.choice.as_str())) {
        return finish(
            w,
            c,
            CommandState::Denied,
            json!({"code": "not_one_tap",
                   "reason": "this is not a one-tap answer now: open Review and answer the card"}),
        );
    }
    r.audit = json!({
        "mechanism": match (one_tap, c.from_surface) {
            (true, _) => "one_tap",
            (false, Surface::Cli) => "cli",
            (false, _) => "card",
        },
        "tier": rated.tier.as_str(),
        "classifier_version": crate::tier::CLASSIFIER_VERSION,
        "recommended": rated.recommended.map(|(id, _)| id),
        "batch_id": null,
        "held_until": c.held_until_text(),
    });
    let run = w.apply_command(&c.idempotency_key, |tx, _| {
        audit_in(tx, c)?;
        let to = tx.resolve_decision(&r, &current)?;
        // a read-only goal's accepted report: its review evidence is written with the answer
        if d.kind == "report_review" && to == DecisionState::Approved && r.choice == "accept_report"
        {
            tx.accept_report(&r.decision_id)?;
        }
        let mut body =
            json!({"decision_id": r.decision_id, "state": to, "revision": r.decision_revision + 1});
        let note = match r.choice.as_str() {
            "request_evidence" => Some(
                "evidence requested: this decision is closed and a new one with the stored evidence replaces it; answer the new one (list the decisions)",
            ),
            "edit_scope" => Some(
                "scope edit requested: nothing changes yet and the outcome stays blocked. Submit a revised contract (synt outcome revise OUTCOME --contract-file FILE), read the diff, and approve that exact version and hash; approving it closes this decision, revokes its unused grants and replans. Until then the approved contract stays in force",
            ),
            _ => None,
        };
        if let Some(n) = note {
            body["note"] = json!(n);
        }
        Ok((CommandState::Applied, body))
    });
    match run {
        // a tampered report_review action is refused (the answer is rolled back), not retried for ever
        Err(e) if refused(&e) || matches!(e, StoreError::Tampered(_)) => deny(w, c, e),
        other => other,
    }
}

/// `command.revert`: cancels an answer that is still queued. One transaction finishes the target
/// (`denied`, code `reverted`), writes `approval.reverted` and finishes the revert. A target that is
/// finished already is not touched: `too_late`, or `already_resolved` when an earlier Undo took it.
fn revert(
    w: &mut OutcomeWriter,
    c: &CommandRecord,
    driver: &DecisionDriver,
) -> Result<CommandRecord, StoreError> {
    let key = c.params.get("target_key").and_then(Value::as_str);
    // keys are scoped to the outcome: another outcome's command is not found here
    let target = match key {
        Some(k) => w.get_command(w.id(), k)?,
        None => None,
    };
    let Some(target) = target.filter(|t| REVERTIBLE.contains(&t.kind.as_str())) else {
        return finish(
            w,
            c,
            CommandState::Denied,
            json!({"code": "not_revertible",
                   "reason": "there is no answer of this outcome with that key to undo"}),
        );
    };
    let record = reverted_record(w, c, &target, driver);
    w.apply_command(&c.idempotency_key, |tx, _| {
        audit_in(tx, c)?;
        let t = tx.command(&target.idempotency_key)?;
        if t.state != CommandState::Queued {
            let undone = t.result.as_ref().is_some_and(|r| r["code"] == "reverted");
            return Ok(if undone {
                (
                    CommandState::AlreadyResolved,
                    json!({"code": "already_resolved"}),
                )
            } else {
                (
                    CommandState::Stale,
                    json!({"code": "too_late", "target_state": t.state,
                           "reason": "too late: the answer was no longer waiting"}),
                )
            });
        }
        tx.finish_command(
            &t,
            CommandState::Denied,
            json!({"code": "reverted", "revert_key": c.idempotency_key,
                   "reason": "undone before it was applied"}),
        )?;
        tx.emit(synthesis_events::outcome::APPROVAL_REVERTED, record.clone())?;
        Ok((
            CommandState::Applied,
            json!({"code": "reverted", "target_key": t.idempotency_key}),
        ))
    })
}

/// The `approval.reverted` payload: ids, codes and hashes only. The tier is what the owner rates the
/// decision now; a rating that cannot be made never stops an Undo.
fn reverted_record(
    w: &OutcomeWriter,
    c: &CommandRecord,
    target: &CommandRecord,
    driver: &DecisionDriver,
) -> Value {
    let text = |k: &str| target.params.get(k).cloned().unwrap_or(Value::Null);
    let mut record = json!({
        "revert_key": c.idempotency_key,
        "target_key": target.idempotency_key,
        "kind": target.kind,
        "by": Principal::User(c.from_surface).label(),
        "batch_id": null,
    });
    if target.kind == "decision.resolve" {
        let tier = Resolution::from_command(target).ok().and_then(|r| {
            let d = w
                .list_decisions(w.id())
                .ok()?
                .into_iter()
                .find(|d| d.id == r.decision_id)?;
            let ceiling = driver.max_attempts.min(w.max_attempts_ceiling());
            let o = w.get_outcome(w.id()).ok()?;
            Some(crate::tier::assess(w, &o, &d, ceiling).tier.as_str())
        });
        record["decision_id"] = text("decision_id");
        record["items"] = json!([{"decision_id": text("decision_id"),
                                  "brief_sha256": text("brief_sha256")}]);
        record["tiers"] = json!(tier.into_iter().collect::<Vec<_>>());
    } else {
        record["version"] = text("version");
        record["hash"] = text("hash");
        record["tiers"] = json!([crate::tier::Tier::T3.as_str()]);
    }
    record
}

fn approve(w: &mut OutcomeWriter, c: &CommandRecord) -> Result<CommandRecord, StoreError> {
    let version = c
        .params
        .get("version")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok());
    let hash = c.params.get("hash").and_then(Value::as_str);
    let (Some(version), Some(hash)) = (version, hash) else {
        return deny(w, c, "approving a contract needs a version and its hash");
    };
    let surface = json!(c.from_surface);
    let approver = format!("user:{}", surface.as_str().unwrap_or("unknown"));
    let run = w.apply_command(&c.idempotency_key, |tx, _| {
        audit_in(tx, c)?;
        tx.approve_contract(version, hash, &approver)?;
        Ok((CommandState::Applied, json!({"version": version})))
    });
    match run {
        Err(e) if refused(&e) => deny(w, c, e),
        other => other,
    }
}

/// `outcome.contract.revise`: the revised contract (same shape as create's) becomes the next
/// version, unapproved. The version number is the store's; the outcome revision the person saw is
/// required, and a lost race is `stale`.
fn revise(w: &mut OutcomeWriter, c: &CommandRecord) -> Result<CommandRecord, StoreError> {
    let Some(contract) = c
        .params
        .get("contract")
        .and_then(|v| serde_json::from_value::<Contract>(v.clone()).ok())
    else {
        return deny(
            w,
            c,
            "revising needs a contract of the same shape as create's",
        );
    };
    let Some(rev) = c.expected_revision else {
        return deny(w, c, "revising needs the outcome revision you saw");
    };
    let run = w.apply_command(&c.idempotency_key, |tx, _| {
        audit_in(tx, c)?;
        let (version, hash) = tx.revise_contract(rev, contract.clone())?;
        Ok((
            CommandState::Applied,
            json!({"version": version, "hash": hash}),
        ))
    });
    match run {
        Err(e) if refused(&e) => deny(w, c, e),
        other => other,
    }
}

/// `attempt.message` (S1 4.6): one fenced transaction decides live, queued or denied (the store checks
/// the text, the limits and the item's state) and, with `brief_change`, re-asks the item's open
/// decisions. The result body says which: `{delivery: "live"|"queued", seq, attempt?, rebriefed}`.
/// Hidden characters, a finished item and the limits are `denied` with a fixed sentence. Nothing in a
/// message is read as an instruction here: it is stored text, never a grant.
fn message(w: &mut OutcomeWriter, c: &CommandRecord) -> Result<CommandRecord, StoreError> {
    if cfg!(windows) {
        return deny(
            w,
            c,
            "worker messages are not available on native Windows; open the folder in WSL2",
        );
    }
    let text = c.params.get("text").and_then(Value::as_str);
    let item = c
        .params
        .get("work_item")
        .and_then(Value::as_str)
        .and_then(|s| WorkItemId::parse(s).ok());
    let (Some(text), Some(item)) = (text, item) else {
        return deny(w, c, "a message needs a work_item and its text");
    };
    // a conductor proposal the person clicked names its hash; the person's own line has none
    let proposal = c.params.get("proposal_sha256").and_then(Value::as_str);
    if proposal.is_some_and(|h| h.len() != 64 || !h.bytes().all(|b| b.is_ascii_hexdigit())) {
        return deny(w, c, "the proposal hash is not valid");
    }
    let via = if proposal.is_some() { "card" } else { "person" };
    let brief_change = c.params.get("brief_change").and_then(Value::as_bool) == Some(true);
    let from = Principal::User(c.from_surface).label();
    // decisions of this item that are open now, with the binding and action the re-brief keeps
    let mut open = vec![];
    if brief_change {
        for d in w.list_decisions(w.id())? {
            if d.row_state == DecisionState::Pending
                && let Some((it, current)) = current_binding_for(w, &d, None)?
                && it == item
            {
                let action = w.decision_action(&d.id)?;
                open.push((d, current, action));
            }
        }
    }
    let run = w.apply_command(&c.idempotency_key, |tx, _| {
        audit_in(tx, c)?;
        if let Some(r) = c.expected_revision
            && r != tx.outcome_revision()?
        {
            return Err(StoreError::Stale(
                "the outcome changed since it was shown".into(),
            ));
        }
        let sent = tx.send_worker_message(&NewMessage {
            item: &item,
            text,
            from: &from,
            via,
            proposal_sha256: proposal,
        })?;
        let (seq, sha) = sent.id();
        for (d, current, action) in &open {
            tx.rebrief_for_message(&d.id, d.revision, current, (seq, sha), action.clone())?;
        }
        let mut body = match &sent {
            Sent::Live { attempt, .. } => json!({"delivery": "live", "attempt": attempt}),
            Sent::Queued { .. } => json!({"delivery": "queued"}),
        };
        body["seq"] = json!(seq);
        body["rebriefed"] = json!(open.len());
        Ok((CommandState::Applied, body))
    });
    match run {
        Err(e) if refused(&e) => deny(w, c, e),
        other => other,
    }
}

/// What one lifecycle command came to.
enum Step {
    Done(Value),
    Denied(String),
    /// Not finished: the command stays `queued` and is looked at again (a cancel of a running
    /// outcome ends with the scheduler's tick, so a crash in between cannot lose it).
    Waiting,
}

fn name(s: OutcomeState) -> String {
    serde_json::to_value(s)
        .ok()
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_default()
}

fn go(w: &mut OutcomeWriter, to: OutcomeState) -> Result<(), StoreError> {
    let rev = w.get_outcome(w.id())?.revision;
    w.transition_outcome(rev, to, None, &Effects::default())?;
    Ok(())
}

/// Applies `outcome.start|pause|resume|cancel|ack` that surfaces queued. `control` is the pause
/// flag and cancel flag of the outcome's scheduler. A pause is also written as an event, so an
/// owner that starts later ([`restore_pause`]) does not run what a person paused.
pub fn apply_lifecycle(
    w: &mut OutcomeWriter,
    control: &Control,
    planner: &dyn Planner,
) -> Result<Vec<CommandRecord>, SchedError> {
    let mut done = vec![];
    for c in w.queued_commands(w.id())? {
        let kind = c.kind.as_str();
        if !matches!(
            kind,
            "outcome.start" | "outcome.pause" | "outcome.resume" | "outcome.cancel" | "outcome.ack"
        ) {
            continue;
        }
        if let Some(rec) = refuse_unless_allowed(w, &c)? {
            done.push(rec);
            continue;
        }
        let o = w.get_outcome(w.id())?;
        // a cancel that was waiting for the scheduler is finished by the state it caused
        let cancelled = kind == "outcome.cancel" && o.state == OutcomeState::Cancelled;
        let run = if cancelled {
            Ok(Step::Done(json!({"state": "cancelled"})))
        } else if c.expected_revision.is_some_and(|r| r != o.revision) {
            let body = json!({"expected": c.expected_revision, "actual": o.revision});
            done.push(finish(w, &c, CommandState::Stale, body)?);
            continue;
        } else {
            match kind {
                "outcome.start" => start(w, planner),
                "outcome.pause" => pause(w, control, &c),
                "outcome.resume" => resume(w, control, &c),
                "outcome.cancel" => cancel(w, control),
                _ => ack(w),
            }
        };
        match run {
            Ok(Step::Done(body)) => done.push(finish(w, &c, CommandState::Applied, body)?),
            Ok(Step::Denied(why)) => done.push(deny(w, &c, why)?),
            Ok(Step::Waiting) => {}
            Err(e @ (StoreError::Sqlite(_) | StoreError::Io(_) | StoreError::Locked(_))) => {
                return Err(e.into());
            }
            Err(_) => done.push(deny(w, &c, "the command could not be applied")?),
        }
    }
    Ok(done)
}

fn start(w: &mut OutcomeWriter, planner: &dyn Planner) -> Result<Step, StoreError> {
    let o = w.get_outcome(w.id())?;
    match o.state {
        OutcomeState::Running => return Ok(Step::Done(json!({"state": "running"}))),
        OutcomeState::ContractPending | OutcomeState::Ready => {}
        s => {
            return Ok(Step::Denied(format!(
                "the outcome is {}, it cannot be started",
                name(s)
            )));
        }
    }
    if !w.contract_is_approved(w.id(), o.contract_version)? {
        return Ok(Step::Denied("approve the contract first".into()));
    }
    // each step below is skipped when it already happened, so a crash between them is finished
    // by the next try (the command stays queued until the outcome runs)
    if o.plan_version.is_none() {
        if planner.awaits_model() {
            // the planning run and the person's approval install the plan; this command waits
            return Ok(match crate::planrun::plan_wait(w)? {
                crate::planrun::PlanWait::Over => Step::Denied(
                    "no plan was installed: the planning decision was not approved or could not be made; revise the contract to plan again".into(),
                ),
                _ => Step::Waiting,
            });
        }
        let (contract, _, _) = w.get_contract(w.id(), o.contract_version)?;
        let (plan, _) = make_plan(planner, &contract, 1)
            .map_err(|e| StoreError::Invalid(format!("no plan: {e}")))?;
        w.insert_plan(&plan)?;
    }
    if w.get_outcome(w.id())?.state == OutcomeState::ContractPending {
        go(w, OutcomeState::Ready)?;
    }
    go(w, OutcomeState::Running)?;
    Ok(Step::Done(json!({"state": "running"})))
}

fn marker(
    w: &mut OutcomeWriter,
    c: &CommandRecord,
    kind: &'static str,
    body: Value,
) -> Result<Step, StoreError> {
    // the command and the marker event are one transaction
    w.apply_command(&c.idempotency_key, |tx, _| {
        audit_in(tx, c)?;
        tx.emit(kind, json!({}))?;
        Ok((CommandState::Applied, body.clone()))
    })?;
    // already finished here: nothing more for the caller to write
    Ok(Step::Waiting)
}

fn pause(w: &mut OutcomeWriter, control: &Control, c: &CommandRecord) -> Result<Step, StoreError> {
    let s = w.get_outcome(w.id())?.state;
    if s.is_terminal() {
        return Ok(Step::Denied(format!("the outcome is {}", name(s))));
    }
    control.pause();
    marker(w, c, "outcome.paused", json!({"paused": true}))
}

fn resume(w: &mut OutcomeWriter, control: &Control, c: &CommandRecord) -> Result<Step, StoreError> {
    let s = w.get_outcome(w.id())?.state;
    if s.is_terminal() {
        return Ok(Step::Denied(format!("the outcome is {}", name(s))));
    }
    control.resume();
    if s == OutcomeState::Blocked {
        go(w, OutcomeState::Running)?;
    }
    marker(w, c, "outcome.resumed", json!({"paused": false}))
}

fn cancel(w: &mut OutcomeWriter, control: &Control) -> Result<Step, StoreError> {
    match w.get_outcome(w.id())?.state {
        OutcomeState::Cancelled => Ok(Step::Done(json!({"state": "cancelled"}))),
        s if s.is_terminal() => Ok(Step::Denied(format!("the outcome is {}", name(s)))),
        OutcomeState::Running => {
            control.cancel.cancel();
            Ok(Step::Waiting)
        }
        _ => {
            go(w, OutcomeState::Cancelled)?;
            Ok(Step::Done(json!({"state": "cancelled"})))
        }
    }
}

fn ack(w: &mut OutcomeWriter) -> Result<Step, StoreError> {
    match w.get_outcome(w.id())?.state {
        OutcomeState::Completed => Ok(Step::Done(json!({"state": "completed"}))),
        OutcomeState::Verified => {
            go(w, OutcomeState::Completed)?;
            Ok(Step::Done(json!({"state": "completed"})))
        }
        s => Ok(Step::Denied(format!(
            "the outcome is {}, only a verified one is acknowledged",
            name(s)
        ))),
    }
}

/// Is a `blocked` outcome waiting for a plan made for its (revised, approved) contract? The owner
/// keeps it until [`replan_after_revise`] has stored one.
pub fn awaiting_replan(
    w: &synthesis_session::Reader,
    id: &synthesis_core::outcome::OutcomeId,
) -> Result<bool, StoreError> {
    let o = w.get_outcome(id)?;
    let Some(pv) = o.plan_version else {
        return Ok(false);
    };
    Ok(o.state == OutcomeState::Blocked
        && w.get_plan(id, pv)?.contract_version != o.contract_version)
}

/// After a revised contract was approved and rebound: stores the next plan for it (`replan`: its
/// diff names what runs again, and with another contract nothing of the old plan is carried over)
/// and puts the outcome back to `running`, so the scheduler walks the new plan. A plan from the stub
/// planner is a function of the approved contract, so it needs no approval of its own; a model plan
/// goes through a planning run and a `plan_approval` decision (B6, B7): with a model planner this
/// does nothing. Evidence of the old plan never counts for the new
/// contract (the store filters it). Returns whether it replanned; each step is skipped when it
/// already happened, so a crash in between is finished by the next try.
pub fn replan_after_revise(
    w: &mut OutcomeWriter,
    planner: &dyn Planner,
) -> Result<bool, StoreError> {
    // a model plan is made by the planning run and installed from its approved decision
    if planner.awaits_model() || !awaiting_replan(w, w.id())? {
        return Ok(false);
    }
    let o = w.get_outcome(w.id())?;
    let (contract, _, approved) = w.get_contract(w.id(), o.contract_version)?;
    if !approved {
        return Ok(false);
    }
    let old = w.get_plan(w.id(), o.plan_version.unwrap_or(0))?;
    let r = replan(planner, &contract, &old)
        .map_err(|e| StoreError::Invalid(format!("no plan for the revised contract: {e}")))?;
    let d = &r.diff;
    w.atomically(|tx| {
        tx.insert_plan(&r.plan)?;
        tx.emit(
            "outcome.replanned",
            json!({"plan_version": r.plan.version, "contract_version": o.contract_version,
                   "added": d.added, "removed": d.removed, "changed": d.changed,
                   "unchanged": d.unchanged, "rerun": d.rerun}),
        )?;
        Ok(())
    })?;
    go(w, OutcomeState::Running)?;
    Ok(true)
}

/// Sets the pause flag when the last `outcome.paused` / `outcome.resumed` event of the control
/// session says paused. Called when an owner adopts an outcome.
pub fn restore_pause(w: &OutcomeWriter, control: &Control) -> Result<(), StoreError> {
    let (mut after, mut paused) = (0, false);
    loop {
        let page = w.read_events(w.control_session_id(), after, 500)?;
        if page.is_empty() {
            break;
        }
        for rec in page {
            match rec {
                Record::Known(e) => after = e.seq,
                Record::Unknown(e) => {
                    after = e.seq;
                    match e.kind.as_str() {
                        "outcome.paused" => paused = true,
                        "outcome.resumed" => paused = false,
                        _ => {}
                    }
                }
            }
        }
    }
    if paused {
        control.pause();
    }
    Ok(())
}

/// Every work item succeeded: `running` -> `verifying` -> `verified`, or `rework_required` when the
/// store's own verdict says the evidence does not support it (nothing here decides that).
/// Safe to call again after a crash between the steps.
pub fn conclude(w: &mut OutcomeWriter) -> Result<OutcomeState, StoreError> {
    if w.get_outcome(w.id())?.state == OutcomeState::Running {
        go(w, OutcomeState::Verifying)?;
    }
    if w.get_outcome(w.id())?.state == OutcomeState::Verifying {
        match go(w, OutcomeState::Verified) {
            Ok(()) => {}
            Err(e) if refused(&e) => go(w, OutcomeState::ReworkRequired)?,
            Err(e) => return Err(e),
        }
    }
    Ok(w.get_outcome(w.id())?.state)
}
