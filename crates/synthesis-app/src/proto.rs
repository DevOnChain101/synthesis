//! The wire format of `synt engine --stdio` (INTERNAL, docs/specs/desktop.md "Engine over stdio"):
//! one JSON object per line in each direction. The engine speaks first (`hello`); the client sends
//! `{id, method, params}` requests; the engine answers with `{msg:"result", id, ok|error}` and streams
//! the ordinary event [`Envelope`] lines (no `msg` key) plus the asks. Both sides treat every line as
//! untrusted: bounded length, strict parse, a bad line never panics.

use std::io::{self, BufRead, Read};
use synthesis_config::secrets::{Binding, SecretText};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use synthesis_events::Envelope;
use synthesis_harness::UserReply;
use synthesis_orchestrator::Action;
use synthesis_permissions::{Decision, Mode, RuleSpec, Suggestion};
use synthesis_session::outcome::Surface;
use synthesis_tools::NeedsUser;

use crate::asks::{Ask, AskApproval, Choice};

/// Bumped when a message changes shape (5: `start.role` and `host.call`/`host.result`, so an older engine, which
/// would ignore `role` and start a full coding session, fails at hello, before `start`). The version handshake is exact: both numbers must match.
pub const PROTOCOL: u32 = 5;
/// The engine's own version (one workspace version for the app and the engine).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

// ---- S1 P2a/P2b (read-only goals): kept apart from the rest of the file ------------------------
/// What this build's `orchestrator.status` says it can do beyond the base protocol, so a surface
/// shows only the controls that work (PROTOCOL stays 4: an old surface ignores the extra field).
/// `read_only_goal` and `report_review` go together: a goal whose report cannot be reviewed must
/// not be offered. `attempt_message` (S1 4.6, P2c): the owner delivers a person's line to a running
/// worker or queues it; a surface that does not see it must not offer the control.
/// `approvals_queue` (docs/specs/approvals.md P1): `approvals.queue` and `approvals.history`.
/// `approvals_one_tap` (P2): `decision.resolve` takes `mechanism`; an owner without it would ignore the
/// field, so a surface that does not see it must not offer one-tap.
/// `approvals_undo` (P3): `hold_ms` on `decision.resolve` and `outcome.contract.approve`, and
/// `command.revert`. An owner without it would apply at once, so a surface that does not see it sends
/// neither.
pub const FEATURES: [&str; 6] = [
    "read_only_goal",
    "report_review",
    "attempt_message",
    "approvals_queue",
    "approvals_one_tap",
    "approvals_undo",
];
// ---- end S1 P2a/P2b --------------------------------------------------------------------------------
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mechanism {
    Card,
    OneTap,
}

/// Longest accepted line (a tool result can carry a big file).
pub const MAX_LINE: usize = 8 << 20;

/// Starts the error of a restart request that was refused BEFORE anything was ended: the session goes on.
/// Any other error of a restart request means the engine cannot be trusted to have a session: the client drops it.
pub const REFUSED: &str = "refused: ";
/// Starts the error of a restart that ended the session and could not start any: the engine exits.
pub const FATAL: &str = "fatal: ";

#[derive(Debug, Serialize, Deserialize)]
pub struct Request {
    pub id: u64,
    #[serde(flatten)]
    pub call: Call,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum Call {
    /// Prepares the session (once). `cwd` is a folder path on the engine's own OS.
    Start {
        cwd: String,
        /// Continue this stored session of the same folder (an id from `workspaces.list`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resume: Option<String>,
        /// Start on this `provider/model`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        /// P3a: `"conductor"` starts the conductor role (super-agent-s1.md 4.1); only such an engine may
        /// send `host.call`. Anything else is refused. The engine's own `--max-cost-usd` is its cap.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        role: Option<String>,
    },
    /// Starts a task; `{msg:"task_done"}` follows when it ended.
    Send {
        text: String,
        /// Ids `image.put` issued (the engine holds the bytes).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<String>,
    },
    Answer {
        id: String,
        choice: Choice,
    },
    AnswerInput {
        id: String,
        reply: Option<Reply>,
    },
    /// Changes the permission mode (never to bypassPermissions); the result carries `{mode}`.
    SetMode {
        mode: String,
    },
    /// The workspaces of the store (and this session's folder) with their sessions; bounded.
    #[serde(rename = "workspaces.list")]
    WorkspacesList,
    #[serde(rename = "sessions.list")]
    SessionsList {
        workspace: String,
    },
    /// The stored conversation of a session, read-only (newest events within the bounds).
    #[serde(rename = "session.preview")]
    SessionPreview {
        id: String,
    },
    /// Ends this session and continues the stored one of the same folder (a new `started` report).
    #[serde(rename = "session.resume")]
    SessionResume {
        id: String,
    },
    /// Ends this session and starts a fresh one in the same folder.
    #[serde(rename = "session.new")]
    SessionNew,
    #[serde(rename = "session.rename")]
    SessionRename {
        id: String,
        title: String,
    },
    /// Hides this session (only the engine's own) and starts a fresh one.
    #[serde(rename = "session.close")]
    SessionClose {
        id: String,
    },
    /// Hides every session of the workspace key that no other process holds; the own workspace also
    /// continues in a fresh session.
    #[serde(rename = "workspace.close")]
    WorkspaceClose {
        workspace: String,
    },
    #[serde(rename = "usage.summary")]
    UsageSummary {
        tz_min: i32,
    },
    #[serde(rename = "trust.state")]
    TrustState,
    /// The person's choice; the engine decides, stores and restarts the session trusted.
    #[serde(rename = "trust.set")]
    TrustSet {
        mode: crate::engine_methods::Mode,
    },
    #[serde(rename = "trust.revoke")]
    TrustRevoke {
        root: String,
    },
    /// Ends this session and continues it on `model`.
    #[serde(rename = "model.set")]
    ModelSet {
        model: String,
    },
    /// The tree of the session folder under `dir` ("" is all of it), `offset` rows in; paged.
    #[serde(rename = "fs.list")]
    FsList {
        #[serde(default)]
        dir: String,
        #[serde(default)]
        offset: u32,
    },
    /// A text preview of a file of the session folder (relative path).
    #[serde(rename = "fs.read")]
    FsRead {
        path: String,
    },
    /// Changed files and the diff, only in a trusted folder and only through the engine's hardened git.
    #[serde(rename = "fs.git_status")]
    FsGitStatus,
    #[serde(rename = "fs.git_diff")]
    FsGitDiff,
    /// One chunk of an image (base64); the first names the type and size, the last finishes it.
    #[serde(rename = "image.put")]
    ImagePut {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        upload: Option<String>,
        seq: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mime: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        size: Option<u64>,
        data: String,
        last: bool,
    },
    #[serde(rename = "image.drop")]
    ImageDrop {
        id: String,
    },
    #[serde(rename = "rewind.list")]
    RewindList,
    #[serde(rename = "rewind.dry_run")]
    RewindDryRun {
        checkpoint: Option<String>,
    },
    /// Applies the dry run the engine issued `token` for (single use).
    #[serde(rename = "rewind.apply")]
    RewindApply {
        token: String,
    },
    #[serde(rename = "clean.plan")]
    CleanPlan,
    #[serde(rename = "clean.apply")]
    CleanApply {
        token: String,
        backup: bool,
    },
    #[serde(rename = "memory.list")]
    MemoryList,
    #[serde(rename = "memory.retrieve")]
    MemoryRetrieve {
        query: String,
    },
    #[serde(rename = "memory.show")]
    MemoryShow {
        id: String,
    },
    #[serde(rename = "memory.add")]
    MemoryAdd {
        text: String,
        user: bool,
    },
    #[serde(rename = "memory.forget")]
    MemoryForget {
        id: String,
    },
    /// A `#` note: appended to an instruction file of the engine's machine.
    #[serde(rename = "memory.note")]
    MemoryNote {
        text: String,
        user: bool,
    },
    #[serde(rename = "config.effort")]
    ConfigEffort {
        effort: Option<String>,
    },
    /// `/context`: a token count (`1m`, `200000`) or `unset`, for the model in use.
    #[serde(rename = "context.set")]
    ContextSet {
        value: String,
    },
    #[serde(rename = "doctor.summary")]
    DoctorSummary,
    #[serde(rename = "mcp.list")]
    McpList,
    /// A URL server into the user file; `command`, `env` and `header` exist only to be refused.
    #[serde(rename = "mcp.add")]
    McpAdd {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url: Option<String>,
        transport: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        env: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        header: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        command: Vec<String>,
    },
    #[serde(rename = "mcp.remove")]
    McpRemove {
        name: String,
    },
    /// Custom providers of the engine's own user `synt.json` (the Settings view with the engine in WSL).
    /// References only (`{env:NAME}` / `{file:path}`, ADR-011): no message carries or returns a key value.
    #[serde(rename = "provider.list")]
    ProviderList,
    #[serde(rename = "provider.draft")]
    ProviderDraft {
        id: String,
    },
    /// The click-through the form needs before it is saved (`null`: every reference is a `SYNT_*` variable).
    #[serde(rename = "provider.confirm")]
    ProviderConfirm {
        form: ProviderForm,
    },
    #[serde(rename = "provider.save")]
    ProviderSave {
        form: ProviderForm,
        editing: bool,
    },
    #[serde(rename = "provider.remove")]
    ProviderRemove {
        id: String,
    },
    /// The owner-channel methods of the saved keys (ADR-011 amendment 1): served only on the stdio
    /// link to the desktop that started this engine, and sent only for a person's click in its
    /// Settings. No method returns a value. `set` stores a provider's key bound to its address,
    /// after the `form` it belongs to was checked; `allow_file` is the person's consent to an
    /// unencrypted file when there is no secure store.
    #[serde(rename = "secret.set")]
    SecretSet {
        name: String,
        value: SecretText,
        bind: Binding,
        #[serde(default)]
        allow_file: bool,
        form: Box<ProviderForm>,
        editing: bool,
    },
    /// Removes the stored key and its reference in the user `synt.json`.
    #[serde(rename = "secret.delete")]
    SecretDelete {
        name: String,
    },
    /// `{enabled, protocol, schema}`: the one outcome method that answers while the feature is off.
    #[serde(rename = "orchestrator.status")]
    OrchestratorStatus,
    #[serde(rename = "outcome.list")]
    OutcomeList {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace: Option<String>,
    },
    #[serde(rename = "outcome.get")]
    OutcomeGet {
        id: String,
    },
    /// The stored contract (`version` default: the outcome's current one) and whether its approval verifies.
    #[serde(rename = "outcome.contract.get")]
    OutcomeContractGet {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        version: Option<u32>,
    },
    /// Creates an outcome (draft, contract v1, waiting for its approval). Only the orchestrator
    /// process serves it: creating takes the control-session lock, which is the owner's (ADR-017).
    #[serde(rename = "outcome.create")]
    OutcomeCreate {
        /// The repository root (an absolute path on the orchestrator's machine).
        workspace: String,
        /// The commit the attempts start from (full lowercase hex id).
        base_commit: String,
        contract: Box<synthesis_core::outcome::Contract>,
        surface: Surface,
        /// A retry with the same key (after a lost reply) returns the draft the first call made;
        /// the same key with another request is refused. Absent: no retry protection.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        idempotency_key: Option<String>,
    },
    /// The explicit migration (backup, schema v5) once `synt.orchestrator.enabled` is true. Only the
    /// orchestrator process serves it.
    #[serde(rename = "orchestrator.enable")]
    OrchestratorEnable {
        surface: Surface,
    },
    #[serde(rename = "outcome.contract.approve")]
    OutcomeContractApprove {
        id: String,
        version: u32,
        hash: String,
        /// As on `decision.resolve`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hold_ms: Option<u64>,
        #[serde(flatten)]
        cmd: CommandArgs,
    },
    /// An `edit_scope` answer's follow-up: a revised contract (same shape as create's; its `version`
    /// is ignored, the owner numbers it) is stored as the next version, unapproved, while the outcome
    /// is blocked. `expected_revision` is the outcome revision the person saw. Approving it is the
    /// separate, hash-bound `outcome.contract.approve`.
    #[serde(rename = "outcome.contract.revise")]
    OutcomeContractRevise {
        id: String,
        expected_revision: i64,
        contract: Box<synthesis_core::outcome::Contract>,
        #[serde(flatten)]
        cmd: CommandArgs,
    },
    /// What a revised contract version changes against the outcome's approved one (read-only, computed
    /// by the server from the two stored contracts).
    #[serde(rename = "outcome.contract.diff")]
    OutcomeContractDiff {
        id: String,
        version: u32,
    },
    #[serde(rename = "outcome.start")]
    OutcomeStart(OutcomeCommand),
    #[serde(rename = "outcome.pause")]
    OutcomePause(OutcomeCommand),
    #[serde(rename = "outcome.resume")]
    OutcomeResume(OutcomeCommand),
    #[serde(rename = "outcome.cancel")]
    OutcomeCancel(OutcomeCommand),
    #[serde(rename = "outcome.ack")]
    OutcomeAck(OutcomeCommand),
    #[serde(rename = "plan.get")]
    PlanGet {
        id: String,
    },
    #[serde(rename = "work_item.get")]
    WorkItemGet {
        outcome: String,
        id: String,
    },
    #[serde(rename = "attempt.inspect")]
    AttemptInspect {
        outcome: String,
        id: String,
    },
    /// What the outcome's attempts used against its contract (read-only; ADR-021 notes).
    #[serde(rename = "outcome.budget")]
    OutcomeBudget {
        id: String,
    },
    /// The candidate commit of an attempt against the outcome's base commit (read-only, capped).
    #[serde(rename = "attempt.diff")]
    AttemptDiff {
        outcome: String,
        id: String,
    },
    #[serde(rename = "decision.list")]
    DecisionList {
        outcome: String,
    },
    #[serde(rename = "decision.get")]
    DecisionGet {
        outcome: String,
        id: String,
    },
    /// A person's answer. `expected_revision` and `brief_sha256` are what the person was shown; the
    /// server never fills either in, and there is no default `choice`.
    #[serde(rename = "decision.resolve")]
    DecisionResolve {
        outcome: String,
        id: String,
        expected_revision: i64,
        choice: String,
        brief_sha256: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
        /// How the person answered (default: the card). The owner checks a `one_tap` again.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mechanism: Option<Mechanism>,
        /// Milliseconds the owner holds the answer before applying it (0 to 30000); `command.revert`
        /// cancels it meanwhile.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hold_ms: Option<u64>,
        #[serde(flatten)]
        cmd: CommandArgs,
    },
    /// A person's line to the worker of a work item (S1 4.6): live to a running attempt, queued for the
    /// next one otherwise, refused when the work is finished. `expected_revision` is the outcome
    /// revision the person saw. `proposal_sha256` is set only by a conductor card the person clicked.
    #[serde(rename = "attempt.message")]
    AttemptMessage {
        outcome: String,
        work_item: String,
        text: String,
        #[serde(default)]
        brief_change: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_revision: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proposal_sha256: Option<String>,
        #[serde(flatten)]
        cmd: CommandArgs,
    },
    /// Everything that waits for a person, rated and ordered by the server (read-only).
    #[serde(rename = "approvals.queue")]
    ApprovalsQueue {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace: Option<String>,
    },
    /// The recorded answers of an outcome after an event cursor (read-only).
    #[serde(rename = "approvals.history")]
    ApprovalsHistory {
        outcome: String,
        #[serde(default)]
        after_event_id: u64,
    },
    /// Undo: cancels the answer queued under `target_key` if it has not been applied.
    #[serde(rename = "command.revert")]
    CommandRevert {
        outcome: String,
        target_key: String,
        #[serde(flatten)]
        cmd: CommandArgs,
    },
    #[serde(rename = "evidence.get")]
    EvidenceGet {
        outcome: String,
    },
    #[serde(rename = "command.status")]
    CommandStatus {
        outcome: String,
        idempotency_key: String,
    },
    /// Events of the outcome's control session after a cursor (a page; reconnect resumes from the last `seq`).
    #[serde(rename = "events.subscribe")]
    EventsSubscribe {
        outcome: String,
        #[serde(default)]
        after_event_id: u64,
    },
    /// `{started}`: false when it ran between tasks (`{msg:"compacted"}` follows).
    Compact {
        instructions: Option<String>,
    },
    Clear,
    Cancel,
    #[serde(alias = "shutdown")]
    Close,
    // ---- P3a: the conductor role's answer to `host.call` (kept apart from the outcome variants) ----
    /// The host's answer to the engine's outstanding `host.call` `id`. No reply is written to it.
    #[serde(rename = "host.result")]
    HostResult {
        id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ok: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
}

/// The only `start.role` there is.
pub const ROLE_CONDUCTOR: &str = "conductor";

/// What every mutating outcome call carries: the retry key (same key, same stored result, one effect)
/// and the surface it comes from (self-asserted until the orchestrator endpoint authenticates clients).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandArgs {
    pub idempotency_key: String,
    pub surface: Surface,
}

/// A mutating call on a whole outcome; `expected_revision` is the outcome revision the person saw.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutcomeCommand {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<i64>,
    #[serde(flatten)]
    pub cmd: CommandArgs,
}

impl Call {
    /// The outcome methods (protocol v4), served by [`crate::outcome_service`] and never by a session.
    pub fn is_outcome(&self) -> bool {
        matches!(
            self,
            Call::OrchestratorStatus
                | Call::OutcomeCreate { .. }
                | Call::OrchestratorEnable { .. }
                | Call::OutcomeList { .. }
                | Call::OutcomeGet { .. }
                | Call::OutcomeContractGet { .. }
                | Call::OutcomeContractDiff { .. }
                | Call::OutcomeContractApprove { .. }
                | Call::OutcomeContractRevise { .. }
                | Call::OutcomeStart(_)
                | Call::OutcomePause(_)
                | Call::OutcomeResume(_)
                | Call::OutcomeCancel(_)
                | Call::OutcomeAck(_)
                | Call::PlanGet { .. }
                | Call::WorkItemGet { .. }
                | Call::AttemptInspect { .. }
                | Call::OutcomeBudget { .. }
                | Call::AttemptDiff { .. }
                | Call::DecisionList { .. }
                | Call::DecisionGet { .. }
                | Call::DecisionResolve { .. }
                | Call::AttemptMessage { .. }
                | Call::ApprovalsQueue { .. }
                | Call::ApprovalsHistory { .. }
                | Call::CommandRevert { .. }
                | Call::EvidenceGet { .. }
                | Call::CommandStatus { .. }
                | Call::EventsSubscribe { .. }
        )
    }

    /// The surface a mutating outcome call says it comes from (`None`: a read).
    pub fn surface(&self) -> Option<Surface> {
        match self {
            Call::OutcomeCreate { surface, .. } | Call::OrchestratorEnable { surface } => {
                Some(*surface)
            }
            Call::OutcomeContractApprove { cmd, .. }
            | Call::OutcomeContractRevise { cmd, .. }
            | Call::AttemptMessage { cmd, .. }
            | Call::CommandRevert { cmd, .. }
            | Call::DecisionResolve { cmd, .. } => Some(cmd.surface),
            Call::OutcomeStart(c)
            | Call::OutcomePause(c)
            | Call::OutcomeResume(c)
            | Call::OutcomeCancel(c)
            | Call::OutcomeAck(c) => Some(c.cmd.surface),
            _ => None,
        }
    }

    /// The gateway action of a call that changes owner state (`None`: a read, or not an outcome
    /// call). Exhaustive on purpose: a new `Call` variant does not compile until it is classified,
    /// so a new mutating call cannot skip the gateway table.
    pub fn action(&self) -> Option<Action> {
        match self {
            Call::OutcomeCreate { .. } => Some(Action::CreateOutcome),
            Call::OrchestratorEnable { .. } => Some(Action::Enable),
            Call::OutcomeContractApprove { .. } => Some(Action::ApproveContract),
            Call::OutcomeContractRevise { .. } => Some(Action::ReviseContract),
            Call::OutcomeStart(_) => Some(Action::Start),
            Call::OutcomePause(_) => Some(Action::Pause),
            Call::OutcomeResume(_) => Some(Action::Resume),
            Call::OutcomeCancel(_) => Some(Action::Cancel),
            Call::OutcomeAck(_) => Some(Action::Ack),
            Call::DecisionResolve { .. } => Some(Action::ResolveDecision),
            Call::CommandRevert { .. } => Some(Action::Revert),
            Call::AttemptMessage { .. } => Some(Action::MessageWorker),
            Call::OrchestratorStatus
            | Call::OutcomeList { .. }
            | Call::OutcomeGet { .. }
            | Call::OutcomeContractGet { .. }
            | Call::OutcomeContractDiff { .. }
            | Call::PlanGet { .. }
            | Call::WorkItemGet { .. }
            | Call::AttemptInspect { .. }
            | Call::OutcomeBudget { .. }
            | Call::AttemptDiff { .. }
            | Call::DecisionList { .. }
            | Call::DecisionGet { .. }
            | Call::ApprovalsQueue { .. }
            | Call::ApprovalsHistory { .. }
            | Call::EvidenceGet { .. }
            | Call::CommandStatus { .. }
            | Call::EventsSubscribe { .. } => None,
            // not outcome calls: sessions, files, memory, settings (never an owner effect)
            Call::Start { .. }
            | Call::Send { .. }
            | Call::Answer { .. }
            | Call::AnswerInput { .. }
            | Call::SetMode { .. }
            | Call::WorkspacesList
            | Call::SessionsList { .. }
            | Call::SessionPreview { .. }
            | Call::SessionResume { .. }
            | Call::SessionNew
            | Call::SessionRename { .. }
            | Call::SessionClose { .. }
            | Call::WorkspaceClose { .. }
            | Call::UsageSummary { .. }
            | Call::TrustState
            | Call::TrustSet { .. }
            | Call::TrustRevoke { .. }
            | Call::ModelSet { .. }
            | Call::FsList { .. }
            | Call::FsRead { .. }
            | Call::FsGitStatus
            | Call::FsGitDiff
            | Call::ImagePut { .. }
            | Call::ImageDrop { .. }
            | Call::RewindList
            | Call::RewindDryRun { .. }
            | Call::RewindApply { .. }
            | Call::CleanPlan
            | Call::CleanApply { .. }
            | Call::MemoryList
            | Call::MemoryRetrieve { .. }
            | Call::MemoryShow { .. }
            | Call::MemoryAdd { .. }
            | Call::MemoryForget { .. }
            | Call::MemoryNote { .. }
            | Call::ConfigEffort { .. }
            | Call::ContextSet { .. }
            | Call::DoctorSummary
            | Call::McpList
            | Call::McpAdd { .. }
            | Call::McpRemove { .. }
            | Call::ProviderList
            | Call::ProviderDraft { .. }
            | Call::ProviderConfirm { .. }
            | Call::ProviderSave { .. }
            | Call::ProviderRemove { .. }
            | Call::SecretSet { .. }
            | Call::SecretDelete { .. }
            | Call::Compact { .. }
            | Call::Clear
            | Call::Cancel
            | Call::HostResult { .. }
            | Call::Close => None,
        }
    }

    /// The calls that end the session and start another in this process.
    pub fn is_restart(&self) -> bool {
        matches!(
            self,
            Call::TrustSet { .. }
                | Call::ModelSet { .. }
                | Call::SessionNew
                | Call::SessionResume { .. }
                | Call::SessionClose { .. }
                | Call::WorkspaceClose { .. }
        )
    }
}

/// The provider form as typed: the fields of `provider_cfg::Draft` (`protocol`: `anthropic` or `openai`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProviderForm {
    pub id: String,
    pub protocol: String,
    pub base_url: String,
    pub api_key: String,
    pub headers: String,
    pub models: String,
    pub confirmed: String,
    /// `bearer`, `x-api-key`, `auto` or empty (unchanged).
    #[serde(default)]
    pub auth_header: String,
}

/// The answer to a plan or question dialog.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reply {
    Answers(Value),
    Plan {
        approved: bool,
        message: Option<String>,
        mode: Option<String>,
    },
}

impl Reply {
    /// A plan reply continues in default or acceptEdits only: never bypassPermissions, and no other
    /// mode a reply could use to widen what runs unasked.
    pub fn into_user_reply(self) -> UserReply {
        match self {
            Reply::Answers(v) => UserReply::Answers(v),
            Reply::Plan {
                approved,
                message,
                mode,
            } => UserReply::Plan {
                approved,
                message,
                mode: mode
                    .as_deref()
                    .and_then(Mode::parse)
                    .filter(|m| matches!(m, Mode::Default | Mode::AcceptEdits)),
            },
        }
    }
}

/// The opt-in push of an orchestrator link (`attach {push: ["decision"]}`, ADR-021 section 3): a
/// hint that decision `id` of `outcome` changed. Ids and codes only, never brief text: the client
/// refetches with `decision.get` and renders what the server answers, never the line. It is not an
/// [`Out`] variant on purpose: the stdio engine never sends it, so there it stays a protocol error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionHint {
    pub outcome: String,
    pub id: String,
    pub revision: i64,
    pub state: String,
}

/// The `DecisionState` words a hint may carry.
const HINT_STATES: [&str; 7] = [
    "preparing",
    "pending",
    "needs_more_info",
    "approved",
    "rejected",
    "expired",
    "invalidated",
];

impl DecisionHint {
    pub fn to_line(&self) -> Value {
        json!({"msg": "decision", "outcome": self.outcome, "id": self.id,
               "revision": self.revision, "state": self.state})
    }

    /// Strict: exactly these five keys, id shapes and a known state; anything else is not a hint.
    pub fn parse(v: &Value) -> Option<Self> {
        let o = v.as_object().filter(|o| o.len() == 5)?;
        let word = |k: &str| o.get(k)?.as_str().map(str::to_string);
        let (outcome, id, state) = (word("outcome")?, word("id")?, word("state")?);
        let ids = [&outcome, &id]
            .iter()
            .all(|i| synthesis_view::outcomes::valid_alt_id(i));
        (o.get("msg")? == "decision" && ids && HINT_STATES.contains(&state.as_str())).then_some(
            Self {
                outcome,
                id,
                revision: o.get("revision")?.as_i64().filter(|r| *r >= 0)?,
                state,
            },
        )
    }
}

/// What the engine writes besides event envelopes.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "msg")]
pub enum Out {
    #[serde(rename = "hello")]
    Hello { version: String, protocol: u32 },
    #[serde(rename = "result")]
    Result {
        id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ok: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    #[serde(rename = "ask.approval")]
    Approval {
        id: String,
        agent_id: Option<String>,
        tool: String,
        input: Value,
        dialog: String,
        prompt: String,
        reason: String,
        origin: Option<String>,
        suggestions: Vec<Value>,
    },
    #[serde(rename = "ask.input")]
    Input { id: String, req: NeedsUser },
    /// The ask with this id is gone.
    #[serde(rename = "withdraw")]
    Withdraw { id: String },
    #[serde(rename = "task_done")]
    TaskDone { error: Option<String> },
    /// The session was ended for a restart (`trust.set`, `model.set`, `session.*`): what follows is the new one.
    #[serde(rename = "restarted")]
    Restarted,
    /// `compact` between tasks ended.
    #[serde(rename = "compacted")]
    Compacted { error: Option<String> },
    /// Something the engine wants shown (a dropped oversized event, ...).
    #[serde(rename = "notice")]
    Notice { text: String },
    // ---- P3a: only an engine started with `role: "conductor"` may send this (hostile otherwise) ----
    /// The conductor engine calls one of the host's tools; the client answers with `host.result`. At most one
    /// is outstanding, the tool must be one of the role's, and `input` is at most `host_tools::MAX_INPUT`.
    #[serde(rename = "host.call")]
    HostCall { id: u64, tool: String, input: Value },
}

impl Out {
    pub fn hello() -> Self {
        Out::Hello {
            version: VERSION.into(),
            protocol: PROTOCOL,
        }
    }

    pub fn from_ask(a: Ask) -> Self {
        match a {
            Ask::Approval(a) => Out::Approval {
                id: a.id,
                agent_id: a.agent_id,
                tool: a.tool,
                input: a.input,
                dialog: a.dialog.into(),
                prompt: a.prompt,
                reason: a.reason,
                origin: a.origin,
                suggestions: a.suggestions.iter().map(suggestion_json).collect(),
            },
            Ask::Input(a) => Out::Input {
                id: a.id,
                req: a.req,
            },
            Ask::Withdraw(id) => Out::Withdraw { id },
        }
    }

    /// The client's view of an approval ask. Text is made printable: the engine is not trusted.
    pub fn into_approval(self) -> Option<AskApproval> {
        let Out::Approval {
            id,
            agent_id,
            tool,
            input,
            dialog,
            prompt,
            reason,
            origin,
            suggestions,
        } = self
        else {
            return None;
        };
        let clean = synthesis_harness::sanitize_for_display;
        Some(AskApproval {
            id,
            agent_id,
            tool: clean(&tool),
            input,
            dialog: if dialog == "outside_read" {
                "outside_read"
            } else {
                "permission"
            },
            prompt: clean(&prompt),
            reason: clean(&reason),
            origin: origin.map(|o| clean(&o)),
            // an offer the client cannot read is not shown (and so never accepted)
            suggestions: suggestions
                .iter()
                .filter_map(suggestion_from_json)
                .collect(),
        })
    }
}

fn decision_str(d: Decision) -> &'static str {
    match d {
        Decision::Ask => "ask",
        Decision::Deny => "deny",
        Decision::Allow | Decision::Classify => "allow",
    }
}

fn suggestion_json(s: &Suggestion) -> Value {
    match s {
        Suggestion::AddRules { rules, behavior } => json!({
            "kind": "rules",
            "behavior": decision_str(*behavior),
            "rules": rules.iter().map(|r| json!({"tool": r.tool_name, "content": r.rule_content})).collect::<Vec<_>>(),
        }),
        Suggestion::SetMode(m) => json!({"kind": "mode", "mode": m.as_str()}),
    }
}

fn suggestion_from_json(v: &Value) -> Option<Suggestion> {
    match v["kind"].as_str()? {
        "mode" => Mode::parse(v["mode"].as_str()?)
            .filter(|m| *m != Mode::BypassPermissions)
            .map(Suggestion::SetMode),
        "rules" => Some(Suggestion::AddRules {
            behavior: match v["behavior"].as_str()? {
                "ask" => Decision::Ask,
                "deny" => Decision::Deny,
                _ => Decision::Allow,
            },
            rules: v["rules"]
                .as_array()?
                .iter()
                .map(|r| {
                    Some(RuleSpec {
                        tool_name: r["tool"].as_str()?.to_string(),
                        rule_content: r["content"].as_str().map(str::to_string),
                    })
                })
                .collect::<Option<_>>()?,
        }),
        _ => None,
    }
}

/// One line the engine wrote.
#[derive(Debug)]
pub enum Incoming {
    Msg(Box<Out>),
    Event(Box<Envelope>),
}

pub fn parse_incoming(line: &[u8]) -> Result<Incoming, String> {
    let v: Value = serde_json::from_slice(line).map_err(|e| format!("not JSON: {e}"))?;
    if v.get("msg").is_some() {
        serde_json::from_value(v).map(|m| Incoming::Msg(Box::new(m)))
    } else {
        serde_json::from_value(v).map(|e| Incoming::Event(Box::new(e)))
    }
    .map_err(|e| format!("unreadable message: {e}"))
}

/// The client refuses an engine of another version or protocol (exact match, no negotiation).
pub fn check_hello(line: &[u8]) -> Result<(), String> {
    let Incoming::Msg(m) = parse_incoming(line)? else {
        return Err("the engine did not start with hello".into());
    };
    match *m {
        Out::Hello { version, protocol } if version == VERSION && protocol == PROTOCOL => Ok(()),
        Out::Hello { version, protocol } => Err(format!(
            "engine version mismatch: the engine is {} (protocol {protocol}), this app is {VERSION} (protocol {PROTOCOL}); install the matching version",
            synthesis_harness::sanitize_for_display(&version)
        )),
        _ => Err("the engine did not start with hello".into()),
    }
}

/// Reads one line of at most [`MAX_LINE`] bytes (without the line end); `None` at end of input. A longer
/// line is an error: the stream cannot be trusted after it.
pub fn read_line(r: &mut impl BufRead) -> io::Result<Option<Vec<u8>>> {
    let mut buf = vec![];
    let n = r
        .by_ref()
        .take(MAX_LINE as u64 + 1)
        .read_until(b'\n', &mut buf)?;
    if n == 0 {
        return Ok(None);
    }
    if buf.last() == Some(&b'\n') {
        buf.pop();
        if buf.last() == Some(&b'\r') {
            buf.pop();
        }
    } else if buf.len() > MAX_LINE {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "line too long"));
    }
    Ok(Some(buf))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_mutating_call_maps_to_a_gateway_action_named_like_its_method() {
        let p = r#""params":{"id":"o","version":1,"hash":"h","expected_revision":1,"outcome":"o","choice":"c","brief_sha256":"h","idempotency_key":"kkkkkkkk","surface":"cli"}"#;
        for m in [
            "orchestrator.enable",
            "outcome.contract.approve",
            "outcome.start",
            "outcome.pause",
            "outcome.resume",
            "outcome.cancel",
            "outcome.ack",
            "decision.resolve",
        ] {
            let r: Request =
                serde_json::from_str(&format!(r#"{{"id":1,"method":"{m}",{p}}}"#)).unwrap();
            assert!(r.call.surface().is_some(), "{m}");
            assert_eq!(r.call.action().map(Action::name), Some(m), "{m}");
        }
        for m in [
            "orchestrator.status",
            "outcome.list",
            "outcome.get",
            "outcome.contract.get",
            "plan.get",
            "decision.list",
            "evidence.get",
            "events.subscribe",
            "command.status",
            "send",
        ] {
            let r: Result<Request, _> =
                serde_json::from_str(&format!(r#"{{"id":1,"method":"{m}",{p}}}"#));
            if let Ok(r) = r {
                assert!(
                    r.call.surface().is_none() && r.call.action().is_none(),
                    "{m}"
                );
            }
        }
    }

    #[test]
    fn requests_round_trip() {
        let r: Request =
            serde_json::from_str(r#"{"id":3,"method":"send","params":{"text":"hi"}}"#).unwrap();
        assert!(
            r.id == 3
                && matches!(r.call, Call::Send { ref text, ref images } if text == "hi" && images.is_empty())
        );
        let r: Request = serde_json::from_str(r#"{"id":4,"method":"cancel"}"#).unwrap();
        assert!(matches!(r.call, Call::Cancel));
        let r: Request = serde_json::from_str(r#"{"id":5,"method":"shutdown"}"#).unwrap();
        assert!(matches!(r.call, Call::Close));
        let r: Request = serde_json::from_str(
            r#"{"id":6,"method":"answer","params":{"id":"a","choice":"always"}}"#,
        )
        .unwrap();
        assert!(matches!(
            r.call,
            Call::Answer {
                choice: Choice::Always,
                ..
            }
        ));
        let s = serde_json::to_string(&Request {
            id: 1,
            call: Call::Start {
                cwd: "/w".into(),
                resume: None,
                model: None,
                role: None,
            },
        })
        .unwrap();
        assert_eq!(s, r#"{"id":1,"method":"start","params":{"cwd":"/w"}}"#);
    }

    /// Golden lines of the v4 outcome methods: what a surface writes is what the engine reads.
    #[test]
    fn outcome_requests_are_golden_lines() {
        let resolve = r#"{"id":9,"method":"decision.resolve","params":{"outcome":"o","id":"d","expected_revision":2,"choice":"REST","brief_sha256":"h","idempotency_key":"k","surface":"cli"}}"#;
        let r: Request = serde_json::from_str(resolve).unwrap();
        assert!(r.call.is_outcome() && !r.call.is_restart());
        assert!(matches!(
            r.call,
            Call::DecisionResolve { expected_revision: 2, ref choice, note: None, .. } if choice == "REST"
        ));
        assert_eq!(serde_json::to_string(&r).unwrap(), resolve);
        // a revision carries the outcome revision the person saw and a whole contract, and the surface
        let revise = r#"{"id":4,"method":"outcome.contract.revise","params":{"id":"o","expected_revision":5,"contract":{"version":1,"goal":"g","criteria":[],"envelope":{"allowed_paths":[],"denied_paths":[],"capabilities":{},"budgets":{"max_cost_usd":1.0,"max_parallel_workers":2,"max_attempts_per_work_item":3,"attempt_max_cost_usd":null,"attempt_max_wall_secs":null},"quality_gates":[]}},"idempotency_key":"k","surface":"cli"}}"#;
        let r: Request = serde_json::from_str(revise).unwrap();
        assert!(r.call.is_outcome() && r.call.surface() == Some(Surface::Cli));
        assert!(matches!(
            r.call,
            Call::OutcomeContractRevise {
                expected_revision: 5,
                ..
            }
        ));
        assert_eq!(r.call.action(), Some(Action::ReviseContract));
        assert_eq!(serde_json::to_string(&r).unwrap(), revise);
        for drop in [r#""expected_revision":5,"#, r#","idempotency_key":"k""#] {
            assert!(
                serde_json::from_str::<Request>(&revise.replace(drop, "")).is_err(),
                "{drop}"
            );
        }
        // `max_turns` is optional in the contract: an old payload is unchanged, a new one round-trips
        let with = revise.replace(
            r#""attempt_max_wall_secs":null}"#,
            r#""attempt_max_wall_secs":null,"max_turns":30}"#,
        );
        let r: Request = serde_json::from_str(&with).unwrap();
        assert_eq!(serde_json::to_string(&r).unwrap(), with);
        assert!(
            serde_json::from_str::<Request>(
                &with.replace(r#""max_turns":30"#, r#""max_turns":"x""#)
            )
            .is_err()
        );
        let start = r#"{"id":1,"method":"outcome.start","params":{"id":"o","expected_revision":3,"idempotency_key":"k","surface":"tui"}}"#;
        let r: Request = serde_json::from_str(start).unwrap();
        assert!(matches!(r.call, Call::OutcomeStart(ref c) if c.expected_revision == Some(3)));
        assert_eq!(serde_json::to_string(&r).unwrap(), start);
        for line in [
            r#"{"id":1,"method":"orchestrator.status"}"#,
            r#"{"id":1,"method":"outcome.list","params":{}}"#,
            r#"{"id":1,"method":"outcome.get","params":{"id":"o"}}"#,
            r#"{"id":1,"method":"outcome.contract.get","params":{"id":"o"}}"#,
            r#"{"id":1,"method":"outcome.contract.approve","params":{"id":"o","version":1,"hash":"h","idempotency_key":"k","surface":"superagent"}}"#,
            r#"{"id":1,"method":"outcome.contract.diff","params":{"id":"o","version":2}}"#,
            r#"{"id":1,"method":"plan.get","params":{"id":"o"}}"#,
            r#"{"id":1,"method":"work_item.get","params":{"outcome":"o","id":"w"}}"#,
            r#"{"id":1,"method":"attempt.inspect","params":{"outcome":"o","id":"a"}}"#,
            r#"{"id":1,"method":"decision.list","params":{"outcome":"o"}}"#,
            r#"{"id":1,"method":"decision.get","params":{"outcome":"o","id":"d"}}"#,
            r#"{"id":1,"method":"evidence.get","params":{"outcome":"o"}}"#,
            r#"{"id":1,"method":"outcome.budget","params":{"id":"o"}}"#,
            r#"{"id":1,"method":"attempt.diff","params":{"outcome":"o","id":"a"}}"#,
            r#"{"id":1,"method":"command.status","params":{"outcome":"o","idempotency_key":"k"}}"#,
            r#"{"id":1,"method":"events.subscribe","params":{"outcome":"o","after_event_id":7}}"#,
            r#"{"id":1,"method":"outcome.pause","params":{"id":"o","idempotency_key":"k","surface":"cli"}}"#,
            r#"{"id":1,"method":"outcome.resume","params":{"id":"o","idempotency_key":"k","surface":"cli"}}"#,
            r#"{"id":1,"method":"outcome.cancel","params":{"id":"o","idempotency_key":"k","surface":"cli"}}"#,
            r#"{"id":1,"method":"outcome.ack","params":{"id":"o","idempotency_key":"k","surface":"cli"}}"#,
        ] {
            let r: Request = serde_json::from_str(line).unwrap_or_else(|e| panic!("{line}: {e}"));
            assert!(r.call.is_outcome(), "{line}");
        }
        assert!(!Call::Cancel.is_outcome());
    }

    #[test]
    fn a_resolve_without_what_the_person_was_shown_does_not_parse() {
        let ok = |p: &str| format!(r#"{{"id":1,"method":"decision.resolve","params":{{{p}}}}}"#);
        let all = r#""outcome":"o","id":"d","expected_revision":2,"choice":"A","brief_sha256":"h","idempotency_key":"k","surface":"cli""#;
        assert!(serde_json::from_str::<Request>(&ok(all)).is_ok());
        // no default choice, no revision, no brief hash, no key, an unknown surface
        for drop in [
            "\"choice\":\"A\",",
            "\"expected_revision\":2,",
            "\"brief_sha256\":\"h\",",
            ",\"idempotency_key\":\"k\"",
        ] {
            assert!(
                serde_json::from_str::<Request>(&ok(&all.replace(drop, ""))).is_err(),
                "{drop}"
            );
        }
        assert!(serde_json::from_str::<Request>(&ok(&all.replace("cli", "root"))).is_err());
    }

    #[test]
    fn malformed_requests_are_errors() {
        for bad in [
            "",
            "nope",
            r#"{"id":1}"#,
            r#"{"id":1,"method":"rm_rf"}"#,
            r#"{"id":"x","method":"cancel"}"#,
            r#"{"id":1,"method":"answer","params":{"id":"a","choice":"maybe"}}"#,
        ] {
            assert!(serde_json::from_str::<Request>(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_handshake_is_exact() {
        let ok = serde_json::to_vec(&Out::hello()).unwrap();
        assert!(check_hello(&ok).is_ok());
        let old = format!(r#"{{"msg":"hello","version":"0.0.0-old","protocol":{PROTOCOL}}}"#);
        assert!(
            check_hello(old.as_bytes())
                .unwrap_err()
                .contains("mismatch")
        );
        let next = format!(
            r#"{{"msg":"hello","version":"{VERSION}","protocol":{}}}"#,
            PROTOCOL + 1
        );
        assert!(
            check_hello(next.as_bytes())
                .unwrap_err()
                .contains("mismatch")
        );
        // a protocol 2 engine is refused cleanly by this client (and the other way round)
        let v2 = format!(r#"{{"msg":"hello","version":"{VERSION}","protocol":2}}"#);
        assert!(
            check_hello(v2.as_bytes())
                .unwrap_err()
                .contains("protocol 2")
        );
        // a protocol 3 engine (before outcomes) is refused too: the lock-step rule of ADR-016
        let v3 = format!(r#"{{"msg":"hello","version":"{VERSION}","protocol":3}}"#);
        assert!(
            check_hello(v3.as_bytes())
                .unwrap_err()
                .contains("protocol 3")
        );
        let v4 = format!(r#"{{"msg":"hello","version":"{VERSION}","protocol":4}}"#);
        assert!(
            check_hello(v4.as_bytes())
                .unwrap_err()
                .contains("protocol 4")
        );
        assert_eq!(PROTOCOL, 5);
        assert!(check_hello(br#"{"msg":"task_done","error":null}"#).is_err());
        assert!(check_hello(b"garbage").is_err());
    }

    #[test]
    fn incoming_lines_split_into_messages_and_events() {
        let ev = r#"{"v":1,"seq":1,"ts":"2026-01-01T00:00:00Z","session_id":"s","task_id":null,"turn_id":null,"agent_id":null,"type":"notice","payload":{"level":"info","text":"hi"}}"#;
        assert!(matches!(parse_incoming(ev.as_bytes()), Ok(Incoming::Event(e)) if e.seq == 1));
        let r = br#"{"msg":"result","id":2,"error":"no"}"#;
        assert!(matches!(
            parse_incoming(r),
            Ok(Incoming::Msg(m)) if matches!(*m, Out::Result { id: 2, .. })
        ));
        assert!(parse_incoming(br#"{"msg":"mystery"}"#).is_err());
        assert!(parse_incoming(b"{").is_err());
    }

    #[test]
    fn an_approval_ask_survives_the_wire_and_never_offers_bypass() {
        let rule = Suggestion::AddRules {
            rules: vec![RuleSpec {
                tool_name: "Bash".into(),
                rule_content: Some("ls".into()),
            }],
            behavior: Decision::Allow,
        };
        let ask = AskApproval {
            id: "a".into(),
            agent_id: None,
            tool: "Bash".into(),
            input: json!({"command": "ls"}),
            dialog: "permission",
            prompt: "p".into(),
            reason: "r".into(),
            origin: None,
            suggestions: vec![rule.clone(), Suggestion::SetMode(Mode::AcceptEdits)],
        };
        let line = serde_json::to_vec(&Out::from_ask(Ask::Approval(Box::new(ask)))).unwrap();
        let Ok(Incoming::Msg(m)) = parse_incoming(&line) else {
            panic!()
        };
        let back = (*m).into_approval().unwrap();
        assert_eq!(
            back.suggestions,
            vec![rule, Suggestion::SetMode(Mode::AcceptEdits)]
        );
        assert!(suggestion_from_json(&json!({"kind":"mode","mode":"bypassPermissions"})).is_none());
        for m in ["bypassPermissions", "auto", "dontAsk", "plan", "nonsense"] {
            let plan = Reply::Plan {
                approved: true,
                message: None,
                mode: Some(m.into()),
            };
            assert!(matches!(
                plan.into_user_reply(),
                UserReply::Plan { mode: None, .. }
            ));
        }
        let ok = Reply::Plan {
            approved: true,
            message: None,
            mode: Some("acceptEdits".into()),
        };
        assert!(matches!(
            ok.into_user_reply(),
            UserReply::Plan {
                mode: Some(Mode::AcceptEdits),
                ..
            }
        ));
    }

    #[test]
    fn lines_are_bounded() {
        let mut r = io::Cursor::new(b"a\r\nb\nlast".to_vec());
        assert_eq!(read_line(&mut r).unwrap().unwrap(), b"a");
        assert_eq!(read_line(&mut r).unwrap().unwrap(), b"b");
        assert_eq!(read_line(&mut r).unwrap().unwrap(), b"last");
        assert!(read_line(&mut r).unwrap().is_none());
        let mut long = io::Cursor::new(vec![b'x'; MAX_LINE + 1]);
        assert!(read_line(&mut long).is_err());
        let mut edge = vec![b'x'; MAX_LINE];
        edge.push(b'\n');
        assert_eq!(
            read_line(&mut io::Cursor::new(edge))
                .unwrap()
                .unwrap()
                .len(),
            MAX_LINE
        );
    }
}

#[cfg(test)]
mod hint_tests {
    use super::*;

    #[test]
    fn a_hint_round_trips_and_anything_looser_is_not_one() {
        let h = DecisionHint {
            outcome: "o1".into(),
            id: "d-1".into(),
            revision: 3,
            state: "pending".into(),
        };
        assert_eq!(DecisionHint::parse(&h.to_line()), Some(h.clone()));
        let mut extra = h.to_line();
        extra["brief"] = json!("approve me");
        let mut bad_state = h.to_line();
        bad_state["state"] = json!("approved; rm -rf");
        let mut bad_id = h.to_line();
        bad_id["id"] = json!("a b");
        let mut neg = h.to_line();
        neg["revision"] = json!(-1);
        for bad in [extra, bad_state, bad_id, neg, json!({"msg": "decision"})] {
            assert_eq!(DecisionHint::parse(&bad), None, "{bad}");
        }
    }
}
