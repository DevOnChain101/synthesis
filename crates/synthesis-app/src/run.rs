//! `synt run`: one headless task. Exit codes follow docs/specs/events.md §6.

use std::collections::BTreeMap;
use std::io::{IsTerminal, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use clap::{Args, ValueEnum};
use serde_json::Value;
use serde_json::json;
use sha2::{Digest, Sha256};
use synthesis_config::{Config, Env, LoadContext, ProjectTrust, parse_model, resolve_credential};
use synthesis_core::outcome::{HARD_MAX_TOKENS, HARD_MAX_TURNS};
use synthesis_core::{AgentSession, BudgetUsage, SessionStatus, WorkspaceContext};
use synthesis_events::{ArtifactRef, Event, SessionEnd, TaskStatus};
use synthesis_harness::{
    Approval, ApprovalRequest, Approver, BoxFut, EventSink, Harness, HarnessConfig, LongTier,
    Pricing, Scope, TaskOutcome, TaskRequest, ToolBox, budget_from_settings, from_mode,
    sanitize_for_display,
};
use synthesis_hooks::{HookEvent, Hooks};
use synthesis_mcp::McpManager;
use synthesis_permissions::{Mode, PermissionRules, Permissions};
use synthesis_providers::{
    Content, Message, ModelProvider, NetSettings, ProviderSpec, RetryPolicy, Role,
};
use synthesis_sandbox::{NetworkPolicy, SandboxBackend, SandboxPolicy, SandboxedCommand};
use synthesis_session::{NewSession, Retention, Store as SessionStore, StoreOptions};
use synthesis_settings::load_settings_with_file;
use synthesis_terminal::{Guarantee, SandboxMode, TerminalRuntime};
use synthesis_tools::{Registry, standard_policy_git};
use synthesis_verification::{CompletionGate, Criterion, VerifyRunner};
use tokio_util::sync::CancellationToken;

use crate::ctx::{PutArtifact, SynthesisContext};
use crate::events::{Persist, Store};
use crate::taskdb::TaskDb;
use crate::transcript::Transcript;
use crate::wt::Worktree;
use crate::{homes, load_config};

#[derive(Clone, Copy, ValueEnum)]
pub enum ModeArg {
    #[value(alias = "manual")]
    Default,
    #[value(name = "acceptEdits")]
    AcceptEdits,
    Plan,
    #[value(name = "dontAsk")]
    DontAsk,
    /// Edits inside the workspace are allowed (as in acceptEdits); a judge model call reviews the other open calls (Bash, MCP, edits outside the workspace); ask, unclear answer, error or timeout is denied.
    Auto,
    /// Skips approval prompts. Still stops: deny rules, ask rules, critical rm, destructive MCP asks.
    /// Does NOT stop plain writes to protected paths (.git, .synt, .ssh ...), as in Claude Code. CLI only.
    #[value(name = "bypassPermissions")]
    BypassPermissions,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum SandboxArg {
    /// Refuse to run commands that cannot be confined (default).
    Enforce,
    /// Confine when the OS backend can, otherwise run unconfined.
    BestEffort,
    /// No confinement at all.
    Off,
}

impl SandboxArg {
    pub fn mode(self) -> SandboxMode {
        match self {
            Self::Enforce => SandboxMode::Enforce,
            Self::BestEffort => SandboxMode::BestEffort,
            Self::Off => SandboxMode::Off,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
pub enum NetworkArg {
    /// No network (default).
    Deny,
    /// Loopback only (dev server + tests in one sandbox). macOS: reaches the host's loopback
    /// services; Linux bwrap: private loopback; Landlock: unsupported.
    Loopback,
    /// Unrestricted network (loud warning).
    Allow,
    /// Only the hosts of `--allow-host` / `synt.sandbox.network.allowedHosts`, through a per-run
    /// proxy (Linux bubblewrap, macOS Seatbelt; refused elsewhere). Limits destinations, not what
    /// is sent to an allowed host.
    Hosts,
}

impl NetworkArg {
    /// `None` for `Hosts`: its policy needs the running proxy's endpoint.
    pub fn policy(self) -> Option<NetworkPolicy> {
        match self {
            Self::Deny => Some(NetworkPolicy::Deny),
            Self::Loopback => Some(NetworkPolicy::Loopback),
            Self::Allow => Some(NetworkPolicy::Allow),
            Self::Hosts => None,
        }
    }
}

/// `Enforce` needs a backend that confines the filesystem and accepts the policy; `Err` is
/// the message for the exit-2 refusal.
/// The defaults of [`synthesis_sandbox::ResourceLimits`] with `synt.sandbox.limits` applied (`0`
/// switches a limit off; the disk quota never goes below its 1 GiB floor).
pub fn resource_limits(set: &BTreeMap<String, u64>) -> synthesis_sandbox::ResourceLimits {
    let mut l = synthesis_sandbox::ResourceLimits::default();
    let pick = |k: &str, unit: u64, default: Option<u64>| {
        set.get(k)
            .map_or(default, |&v| (v != 0).then(|| v.saturating_mul(unit)))
    };
    l.fsize = pick("fileSizeMiB", 1 << 20, l.fsize);
    l.memory = pick("memoryMiB", 1 << 20, l.memory);
    l.tasks = pick("tasks", 1, l.tasks);
    l.nofile = pick("openFiles", 1, l.nofile);
    l.nproc = pick("processes", 1, l.nproc);
    l.cpu_secs = pick("cpuSeconds", 1, l.cpu_secs);
    l.disk_quota = pick("diskQuotaMiB", 1 << 20, l.disk_quota)
        .map(|q| q.max(synthesis_sandbox::DISK_QUOTA_FLOOR));
    l
}

pub fn sandbox_preflight(
    backend: &dyn SandboxBackend,
    policy: Option<&synthesis_terminal::SandboxPolicy>,
) -> Result<(), String> {
    let hint = if synthesis_sandbox::wsl::is_wsl() {
        "run `synt doctor` to see the sandbox backends, or pass --sandbox off to run unconfined (best-effort is enforce on WSL)"
    } else {
        "run `synt doctor` to see the sandbox backends, or pass --sandbox best-effort|off to run unconfined"
    };
    let skipped = synthesis_sandbox::skipped_backends();
    let skipped = if skipped.is_empty() {
        String::new()
    } else {
        format!(" [{}]", skipped.join("; "))
    };
    if backend.capabilities().filesystem < Guarantee::Weak {
        return Err(format!(
            "no OS sandbox is available on this machine ({}){skipped}; {hint}",
            backend.name()
        ));
    }
    let policy = policy.ok_or_else(|| {
        format!("cannot build the sandbox policy (artifact dir not writable); {hint}")
    })?;
    if backend.network_guarantee(&policy.network) < Guarantee::Weak {
        return Err(format!(
            "the {} sandbox cannot honour --network {}; {hint}",
            backend.name(),
            match policy.network {
                NetworkPolicy::Loopback => "loopback",
                NetworkPolicy::Proxied(_) => "hosts",
                _ => "deny",
            }
        ));
    }
    backend
        .wrap(policy, &SandboxedCommand::default())
        .map(|_| ())
        .map_err(|e| {
            format!(
                "the {} sandbox rejects the standard policy: {e}{skipped}; {hint}",
                backend.name()
            )
        })
}

/// The sandbox mode when `--sandbox` is not given: enforce, except where the only backend is the
/// Windows Job Object (no filesystem or network confinement), where enforce would refuse every
/// command: best-effort then (owner decision D10). An explicit flag always wins.
pub fn default_sandbox_mode(job_object_only: bool) -> SandboxMode {
    if job_object_only {
        SandboxMode::BestEffort
    } else {
        SandboxMode::Enforce
    }
}

/// The loud one-liner for a defaulted best-effort mode (`None` when the mode is not defaulted).
pub fn sandbox_default_notice(c: &Common) -> Option<String> {
    if matches!(c.sandbox, Some(SandboxArg::BestEffort)) && c.sandbox_mode() == SandboxMode::Enforce
    {
        return Some("sandbox: --sandbox best-effort is enforce on WSL (WSL is not isolation: Windows programs and drives stay reachable without the sandbox); only --sandbox off runs commands unconfined".to_string());
    }
    (c.sandbox.is_none() && c.sandbox_mode() == SandboxMode::BestEffort).then(|| {
        "sandbox: this OS has no command confinement (Windows Job Object only), so commands run UNCONFINED with your privileges; pass --sandbox enforce to run them in the experimental AppContainer sandbox (needs synthesis-sandbox-exec.exe next to synt.exe) or to refuse them when it is unavailable".to_string()
    })
}

/// THE effective mode, resolved once (preflight, notices, browser and exposure warnings all
/// read it): WSL is not isolation (Windows interop), so best-effort, explicit or defaulted, is
/// enforce there; only an explicit `off` runs unconfined.
pub fn resolve_sandbox_mode(
    explicit: Option<SandboxArg>,
    job_object_only: bool,
    wsl: bool,
) -> SandboxMode {
    match explicit.map_or_else(|| default_sandbox_mode(job_object_only), SandboxArg::mode) {
        SandboxMode::BestEffort if wsl => SandboxMode::Enforce,
        m => m,
    }
}

/// Unattended (headless / engine) runs: native Windows has no confinement, so unless `off` is
/// explicit the mode is enforce, which refuses to start (and so refuses Bash) rather than run
/// commands unconfined behind a notice nobody reads.
pub fn resolve_governed_sandbox_mode(
    explicit: Option<SandboxArg>,
    windows: bool,
    wsl: bool,
) -> SandboxMode {
    match explicit {
        Some(SandboxArg::Off) => SandboxMode::Off,
        _ if windows => SandboxMode::Enforce,
        e => resolve_sandbox_mode(e, false, wsl),
    }
}

/// A read-only attempt's sandbox: nothing may be written but the private tmp dir (`tmp_dir`); no
/// path is protected inside a writable root that no longer exists.
fn without_writable_roots(p: &mut SandboxPolicy) {
    p.writable_roots.clear();
    p.readonly_paths.clear();
}

/// The tools of a planning run and of a read-only attempt: an allow-list, never a deny-list.
pub const READ_ONLY_TOOLS: [&str; 3] = ["Read", "Grep", "Glob"];

impl Common {
    /// An outcome attempt or planning run: the confinement of ADR-019 applies.
    pub fn confined(&self) -> bool {
        self.attempt_session || self.plan_session
    }

    pub fn sandbox_mode(&self) -> SandboxMode {
        if self.governed {
            return resolve_governed_sandbox_mode(
                self.sandbox,
                cfg!(windows),
                synthesis_sandbox::wsl::is_wsl(),
            );
        }
        resolve_sandbox_mode(
            self.sandbox,
            cfg!(windows),
            synthesis_sandbox::wsl::is_wsl(),
        )
    }
}

/// Flags of `synt run`.
#[derive(Args, Clone)]
pub struct Common {
    /// Command confinement: enforce (default), best-effort, or off (loud warning). On Windows,
    /// where no OS backend can confine, the default is best-effort with a notice at start.
    #[arg(long, value_enum)]
    pub sandbox: Option<SandboxArg>,
    /// Network for tool commands: deny (default), loopback, hosts (only --allow-host, through a
    /// proxy), or allow (loud warning).
    #[arg(long, value_enum, default_value = "deny")]
    pub network: NetworkArg,
    /// Host commands may reach with `--network hosts`: `host` (port 443), `host:port` or
    /// `*.suffix`; a private address only as an exact `ip:port` (repeatable).
    #[arg(long, value_name = "HOST")]
    pub allow_host: Vec<String>,
    /// Extra read-only path for commands, e.g. a toolchain dir. Must exist; $HOME, filesystem
    /// roots and credential-store directories (or their ancestors) are refused (repeatable).
    #[arg(long, value_name = "PATH")]
    pub sandbox_read: Vec<PathBuf>,
    /// Provider id (with --model NAME), or `fake:<script.json>` in test-provider builds.
    #[arg(long)]
    pub provider: Option<String>,
    /// `provider/model`, an alias, or a bare model name.
    #[arg(long)]
    pub model: Option<String>,
    #[arg(long, value_enum)]
    pub permission_mode: Option<ModeArg>,
    /// Trust `<cwd>/.synt/config.json`, `.synt/settings.json`, agents and (with approval) MCP servers.
    #[arg(long)]
    pub trust_project: bool,
    /// With a trusted project: only its DATA applies (agents, skills, memory, instruction files). Its settings and
    /// provider config load with the untrusted filter (no allow rules, env, defaultMode, additionalDirectories,
    /// verification checks, provider connection or credentials, no hooks, no MCP servers). Set by a host for a
    /// REMEMBERED trust; never a flag.
    #[arg(skip)]
    pub project_exec_inert: bool,
    /// Start this project-scope MCP server (needs --trust-project; repeatable).
    #[arg(long, value_name = "NAME")]
    pub approve_mcp: Vec<String>,
    #[arg(long)]
    pub no_session_store: bool,
    /// Run without long-term memory: nothing is retrieved, injected or saved.
    #[arg(long)]
    pub no_memory: bool,
    /// Allow a tool call without asking, e.g. `--allow 'Bash(cargo test:*)'` (settings rule
    /// syntax; repeatable). Typed by you, so trusted; it cannot lift critical-path or
    /// protected-path protections.
    #[arg(long, alias = "allowedTools", value_name = "RULE")]
    pub allow: Vec<String>,
    /// Deny a tool call, e.g. `--deny 'Bash(git push:*)'` (settings rule syntax; repeatable).
    /// Deny wins over every allow.
    #[arg(long, alias = "disallowedTools", value_name = "RULE")]
    pub deny: Vec<String>,
    /// Work in an isolated git worktree on branch `synthesis/<session>`; left in place for review.
    #[arg(long)]
    pub worktree: bool,
    /// Headless runs and the engine work in a git worktree by default when the directory is a git
    /// repository; this turns that off (edits then land in the directory itself).
    #[arg(long, conflicts_with = "worktree")]
    pub no_worktree: bool,
    /// The safe preset for runs nobody watches (docs/UNATTENDED.md): worktree, sandbox enforce,
    /// network deny, wall cap (30 min unless --max-wall-secs), a cost cap (--max-cost-usd required),
    /// inferred-only checks stay unverified, a failing session store ends the task, no peers.
    /// REFUSES to start when one of these cannot be enforced.
    #[arg(long, conflicts_with_all = ["no_worktree", "no_session_store", "peers"])]
    pub unattended: bool,
    /// Set by `synt run` and `synt engine`: the unattended defaults apply (not a flag).
    #[arg(skip)]
    pub governed: bool,
    /// Internal (the outcome orchestrator launches `synt run` with it): `--resume` names the
    /// session of a live outcome attempt, which a plain resume refuses. The attempt runs with no MCP
    /// servers and no browser tools, never in auto or bypass mode, and only unattended.
    #[arg(long, hide = true, requires = "resume", requires = "unattended")]
    pub attempt_session: bool,
    /// Internal (the outcome orchestrator's planning run launches `synt run` with it): `--resume`
    /// names the planner session the owner created, in a plain directory it checked out. Confined
    /// like an attempt (no MCP, no browser, no allow rules from settings, no extra directories,
    /// reads stay in the working directory) and its tools are only Read, Grep, Glob.
    #[arg(long, hide = true, requires = "resume", conflicts_with_all = ["attempt_session", "unattended"])]
    pub plan_session: bool,
    /// Internal (the orchestrator launches the attempt of a read-only goal with it, next to
    /// `--attempt-session`): the session runs in place, in the folder itself, with no worktree.
    /// The tools are only Read, Grep, Glob (an allow-list: no shell, no edit tool, no web,
    /// no sub-agents) and the sandbox policy has no writable folder.
    #[arg(long, hide = true, requires = "attempt_session")]
    pub read_only_session: bool,
    /// With --worktree: remove the worktree at the end when nothing changed.
    #[arg(long, requires = "worktree")]
    pub cleanup_worktree: bool,
    /// Let other live sessions of this user message this one, and this one message them (turns
    /// `synt.peers.enabled` on for this run; the allow list still applies).
    #[arg(long)]
    pub peers: bool,
    /// Session name other sessions can address (`sess:<name>`): `[a-z0-9_-]`, at most 32; unique
    /// among live sessions of the workspace. Only used with peers on.
    #[arg(long, value_name = "NAME")]
    pub name: Option<String>,
    /// What this session is for, shown to peers in `ListSessions` (<= 120 chars). Default: the
    /// first line of AGENTS.md. Only used with peers on.
    #[arg(long, value_name = "TEXT")]
    pub about: Option<String>,
    /// Continue a stored session of this workspace by id (or unique id prefix) with the new prompt.
    #[arg(long, value_name = "ID", conflicts_with = "continue_session")]
    pub resume: Option<String>,
    /// With --resume: also accept a session of another workspace (default: only this one).
    #[arg(long, requires = "resume")]
    pub resume_any_workspace: bool,
    /// Continue the most recent session of this workspace.
    #[arg(long = "continue", short = 'c')]
    pub continue_session: bool,
    /// With --resume/--continue: start a new session seeded with the stored conversation.
    #[arg(long)]
    pub fork_session: bool,
    /// Replace the default system rules (the untrusted-data rule stays).
    #[arg(long, value_name = "TEXT", conflicts_with = "system_prompt_file")]
    pub system_prompt: Option<String>,
    #[arg(long, value_name = "FILE")]
    pub system_prompt_file: Option<PathBuf>,
    /// Add text after the system rules.
    #[arg(
        long,
        value_name = "TEXT",
        conflicts_with = "append_system_prompt_file"
    )]
    pub append_system_prompt: Option<String>,
    #[arg(long, value_name = "FILE")]
    pub append_system_prompt_file: Option<PathBuf>,
    /// Extra working directory the agent may access (repeatable).
    #[arg(long, value_name = "DIR")]
    pub add_dir: Vec<PathBuf>,
    /// Extra settings.json layered above local settings (managed settings still win).
    #[arg(long, value_name = "FILE")]
    pub settings: Option<PathBuf>,
    /// Fail (exit 2) unless this MCP server starts (repeatable).
    #[arg(long, value_name = "NAME")]
    pub require_mcp: Vec<String>,
    /// Minimal run: no hooks, no instruction files, no long-term memory.
    #[arg(long)]
    pub bare: bool,
}

/// `--output-format`: what `synt run` prints on stdout.
#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum OutputFormat {
    /// The final assistant message only.
    Text,
    /// One JSON object (result, session id, usage, status, exit code).
    Json,
    /// The JSONL event stream (default; docs/specs/events.md).
    StreamJson,
}

#[derive(Args)]
pub struct RunArgs {
    /// Workspace directory (default: the current directory).
    #[arg(long)]
    cwd: Option<PathBuf>,
    #[arg(long, short = 'p', conflicts_with = "prompt_file")]
    prompt: Option<String>,
    #[arg(long)]
    prompt_file: Option<PathBuf>,
    /// An MCP prompt to run as the task: `"/mcp__<server>__<prompt> arg1 arg2"` (`synt mcp prompts`
    /// lists them). The same form works as the first token of any prompt.
    #[arg(long, value_name = "COMMAND", conflicts_with_all = ["prompt", "prompt_file"])]
    prompt_command: Option<String>,
    #[arg(long)]
    max_turns: Option<u32>,
    #[arg(long)]
    max_tool_calls: Option<u32>,
    /// Needs a price for the model: `synt.pricing` in the user settings.json (config.md §6).
    #[arg(long)]
    max_cost_usd: Option<f64>,
    /// Wall-clock cap in seconds (default 1800).
    #[arg(long)]
    max_wall_secs: Option<u64>,
    /// Cap on input + output + cache tokens of the task.
    #[arg(long, value_name = "N")]
    max_tokens: Option<u64>,
    /// A headless run needs --max-cost-usd; this accepts spending without a cap.
    #[arg(long, conflicts_with_all = ["max_cost_usd", "unattended"])]
    no_cost_cap: bool,
    /// JSON array of `{id?, text, check?}` (or plain strings).
    #[arg(long, alias = "criteria")]
    criteria_file: Option<PathBuf>,
    /// Also write the event stream to this file.
    #[arg(long)]
    events_out: Option<PathBuf>,
    /// What stdout carries: text (final message), json (one result object) or stream-json (events).
    #[arg(long, value_enum, default_value = "stream-json")]
    output_format: OutputFormat,
    /// JSON Schema (inline JSON or a file) the final answer must satisfy; exit 1 when it does not.
    #[arg(long, value_name = "SCHEMA")]
    json_schema: Option<String>,
    #[command(flatten)]
    common: Common,
}

#[derive(Default, Clone)]
pub struct Limits {
    pub max_turns: Option<u32>,
    pub max_tool_calls: Option<u32>,
    pub max_cost_usd: Option<f64>,
    pub max_wall_secs: Option<u64>,
    pub max_tokens: Option<u64>,
    /// Explicitly no cost cap (`--no-cost-cap`).
    pub no_cost_cap: bool,
}

/// Clears session `sid`'s learned-skill hook unless disarmed.
struct LearnedGuard(Option<String>);

impl Drop for LearnedGuard {
    fn drop(&mut self) {
        if let Some(sid) = self.0.take() {
            synthesis_tools::set_learned_skills(&sid, None);
        }
    }
}

pub enum Front {
    /// Events go to stdout (and `tee`); asks are denied with an audit trail.
    Headless {
        prompt: String,
        tee: Option<std::fs::File>,
        /// False for `--output-format text|json`: events go to the store and `--events-out` only.
        stdout_events: bool,
        /// Set (and the run cancelled) when stdout is closed by the reader.
        closed: Arc<std::sync::atomic::AtomicBool>,
    },
    /// Events go to the interactive app; the person approves.
    Cli,
    /// A native front end (the desktop window): the host supplies the event writer, approver and
    /// input provider instead of the CLI's `UiLink`. Behaves like `Cli` otherwise.
    Native(Native),
}

/// The host side of [`Front::Native`].
pub struct Native {
    pub out: Box<dyn std::io::Write + Send>,
    pub approver: Arc<dyn Approver>,
    pub input: Arc<dyn synthesis_harness::InputProvider>,
    /// Asked (twice) before the project's configuration is read and before any MCP server is started; an
    /// `Err` ends the start with that message, so nothing the project names has run. The desktop uses it to
    /// check that a folder's trusted configuration is still the approved one.
    pub pre_start: Option<PreStart>,
    /// Asked to show that `synt stop` cancelled this in-process session (see
    /// `sessions::StopAction::InProcess`); an engine process leaves it `None`.
    pub on_stop: Option<Arc<dyn Fn() + Send + Sync>>,
    /// The window shows the session's browser (the desktop pane): the browser then runs headless and is
    /// registered here when the main agent launches it.
    pub browser_view: Option<Arc<synthesis_tools::BrowserTap>>,
    /// Set: the conductor role (super-agent-s1.md 4.1). The session's only tools are the host's
    /// read-only `conductor_*` tools; no project instructions, memory, MCP, peers or browser; a cost
    /// cap (`Limits::max_cost_usd`) is optional (legacy).
    pub host_tools: Option<Arc<dyn crate::host_tools::HostTools>>,
}

/// See [`Native::pre_start`].
pub type PreStart = Arc<dyn Fn() -> Result<(), String> + Send + Sync>;

/// Everything a front end needs, built once by [`prepare`].
pub struct Prepared {
    pub harness: Arc<Harness>,
    /// The context the harness uses (interactive sessions refresh its memory block per task).
    pub context: Arc<SynthesisContext>,
    /// Skills the Skill tool serves (project skills only in a trusted project).
    pub skills: Vec<synthesis_tools::SkillInfo>,
    pub session: AgentSession,
    pub sid: String,
    pub cancel: CancellationToken,
    pub sink: EventSink,
    pub rt: Arc<TerminalRuntime>,
    pub store: Option<Store>,
    pub transcript: Option<Arc<Transcript>>,
    pub tokio: tokio::runtime::Runtime,
    pub mcp: Option<Arc<McpManager>>,
    pub notices: Vec<String>,
    pub worktree: Option<Worktree>,
    /// Required checks from `synt.verification.checks`.
    pub criteria: Vec<Criterion>,
    pub artifact_root: PathBuf,
    pub label: String,
    /// Entries of the interactive `/model` picker.
    pub models: Vec<String>,
    /// `effort_tiers` the model declares (enables `/effort`).
    pub effort_tiers: Vec<String>,
    /// The model's window as known now (config, cache, built-in table); `None` = unknown.
    pub context_window: Option<u64>,
    pub sandbox: synthesis_cli_ui::SandboxStatus,
    /// The interactive app's side of the event/approval/input channels (`Front::Cli` only).
    pub link: Option<synthesis_cli_ui::UiLink>,
    pub homes: crate::Homes,
    /// Open long-term memory store (None with --no-memory, a failure, or `synt.memory.enabled: false`).
    pub memory: Option<Arc<crate::memcmd::MemoryRun>>,
    /// `#` notes and `/memory` (interactive app).
    pub notes: crate::memory::Notes,
    /// Stored conversation of `--resume/--continue/--fork-session` (the next task's history).
    pub history: Vec<Message>,
    /// Set when the stored session itself continues: the last event seq it had.
    pub resumed_from_seq: Option<u64>,
    /// Set with `resumed_from_seq` when the session continues on another model than the stored one.
    pub model_changed: Option<String>,
    /// The stored model that could not be used (the session runs on `label`; the stored id is kept).
    pub stale_model: Option<String>,
    /// Set when a governed run has `synt.notify` (user/managed settings).
    pub notifier: Option<Arc<crate::notify::Notifier>>,
    /// Cancelled when the session ends (`Live::close`): stops the `synt stop` watcher.
    pub stop_end: CancellationToken,
    /// The `--network hosts` proxy; the commands' only way out for as long as this lives.
    pub egress: Option<crate::egress::EgressRun>,
}

/// A session of this directory: it ran exactly here, or in the worktree this exact directory
/// (the repository top or the same subfolder of it) got. A sibling or parent directory never matches.
fn is_here(s: &synthesis_session::SessionRecord, here: &Path) -> bool {
    Path::new(&s.cwd) == here
        || s.git_info
            .as_deref()
            .and_then(|j| serde_json::from_str::<synthesis_workspace::GitInfo>(j).ok())
            .is_some_and(|g| {
                matches!(
                    (Path::new(&s.cwd).strip_prefix(&g.worktree), here.strip_prefix(&g.repo_root)),
                    (Ok(a), Ok(b)) if a == b
                )
            })
}

/// The stored session `--resume ID` / `--continue` names and its live (non-compacted) messages.
fn resolve_resume(
    c: &Common,
    h: &crate::Homes,
    cwd: &Path,
) -> Result<Option<(String, Vec<Message>)>, String> {
    if c.resume.is_none() && !c.continue_session {
        if c.fork_session {
            return Err("--fork-session needs --resume ID or --continue".into());
        }
        return Ok(None);
    }
    let r = synthesis_session::Reader::open(&h.synthesis).map_err(|e| e.to_string())?;
    let id = match &c.resume {
        Some(p) if !p.trim().is_empty() => {
            // another workspace's conversation would enter this one's context: opt-in only
            let all = r
                .list_sessions_with_workers(None)
                .map_err(|e| e.to_string())?;
            let hits: Vec<_> = all
                .iter()
                .filter(|s| c.resume_any_workspace || is_here(s, cwd))
                .filter(|s| s.id.starts_with(p.as_str()))
                .collect();
            match hits.as_slice() {
                [one] => one.id.clone(),
                [] => {
                    return Err(format!(
                        "--resume: no saved session of this directory matches \"{p}\" (--resume-any-workspace for another workspace)"
                    ));
                }
                many => many
                    .iter()
                    .find(|s| s.id == *p)
                    .map(|s| s.id.clone())
                    .ok_or(format!(
                        "--resume: \"{p}\" matches {} sessions; use a longer id",
                        many.len()
                    ))?,
            }
        }
        Some(_) => return Err("--resume: empty session id".into()),
        None => r
            .list_sessions(None)
            .map_err(|e| e.to_string())?
            .into_iter()
            .find(|s| s.parent.is_none() && is_here(s, cwd))
            .map(|s| s.id)
            .ok_or("--continue: no saved session for this directory")?,
    };
    let mut history = Vec::new();
    for m in r.read_messages(&id).map_err(|e| e.to_string())? {
        let role = match m.role.as_str() {
            "user" => Role::User,
            "assistant" => Role::Assistant,
            _ => continue,
        };
        if m.compacted {
            continue;
        }
        let content: Content = serde_json::from_value(m.content)
            .map_err(|e| format!("message {} of {id}: {e}", m.idx))?;
        history.push(Message { role, content });
    }
    Ok(Some((id, history)))
}

/// Rows of `{"synt":{"pricing":{"<provider/model>"|"<model>": {input_per_mtok, output_per_mtok,
/// cache_read_per_mtok?, cache_write_per_mtok?, long_above_tokens?, long_input_mult?,
/// long_output_mult?}}}}` from the USER settings file only (a repository
/// must not be able to price a model at zero); a model with no row gets [`builtin_pricing`].
pub(crate) fn pricing(user_settings: &Path, label: &str, model: &str) -> Option<Pricing> {
    std::fs::read(user_settings)
        .ok()
        .filter(|b| b.len() <= 1 << 20)
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
        .and_then(|v| parse_pricing(&v, label, model))
        .or_else(|| builtin_pricing(label, model))
}

/// `-YYYYMMDD` or `-YYYY-MM-DD`: the only suffix a built-in price accepts after a model id.
fn is_date_suffix(rest: &str) -> bool {
    let d = rest.strip_prefix('-').unwrap_or("x");
    let digits = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_digit());
    digits(d, 8)
        || matches!(d.split('-').collect::<Vec<_>>().as_slice(),
            [y, m, dd] if digits(y, 4) && digits(m, 2) && digits(dd, 2))
}

/// USD per million tokens of first-party models (`anthropic/...`, `openai/...`), so a cost cap
/// works without a settings file. EXACT ids (or the id plus a date suffix) only: a variant that is
/// not listed (`gpt-5-pro`, `o3-pro`, `o4-mini-deep-research`, a newer Claude) has no built-in
/// price, so a run under a cap is refused until `synt.pricing` prices it. Approximate; the dearer
/// price of a family. Long-context tiers (a prompt above 200k tokens costs 2x input, 1.5x output)
/// are built in for the models with a context that long, also where the vendor's tier is not
/// certain (conservative); `long_above_tokens`/`long_input_mult`/`long_output_mult` of a
/// `synt.pricing` row override them. A gateway or local provider has no built-in price on purpose
/// (docs/UNATTENDED.md).
pub fn builtin_pricing(label: &str, model: &str) -> Option<Pricing> {
    // (id, input, output, cache read, cache write)
    const ANTHROPIC: [(&str, f64, f64, f64, f64); 9] = [
        ("claude-opus-4-1", 15.0, 75.0, 1.5, 18.75),
        // opus-4-5 is probably cheaper than the 4/4.1 price used here (unverified: nothing in the
        // repo confirms the vendor price); kept at the dearer price so a cap never under-counts
        ("claude-opus-4-5", 15.0, 75.0, 1.5, 18.75),
        ("claude-opus-4", 15.0, 75.0, 1.5, 18.75),
        ("claude-sonnet-4-5", 3.0, 15.0, 0.3, 3.75),
        ("claude-sonnet-4", 3.0, 15.0, 0.3, 3.75),
        ("claude-3-7-sonnet", 3.0, 15.0, 0.3, 3.75),
        ("claude-haiku-4-5", 1.0, 5.0, 0.1, 1.25),
        ("claude-3-5-haiku", 1.0, 5.0, 0.1, 1.25),
        ("claude-3-5-sonnet", 3.0, 15.0, 0.3, 3.75),
    ];
    const OPENAI: [(&str, f64, f64); 9] = [
        ("gpt-5-nano", 0.05, 0.4),
        ("gpt-5-mini", 0.25, 2.0),
        ("gpt-5", 1.25, 10.0),
        ("gpt-4.1-mini", 0.4, 1.6),
        ("gpt-4.1", 2.0, 8.0),
        ("gpt-4o-mini", 0.15, 0.6),
        ("gpt-4o", 2.5, 10.0),
        ("o4-mini", 1.1, 4.4),
        ("o3", 2.0, 8.0),
    ];
    let (provider, _) = label.split_once('/')?;
    let m = model
        .rsplit('/')
        .next()
        .unwrap_or(model)
        .to_ascii_lowercase();
    let exact = |id: &str| m == id || m.strip_prefix(id).is_some_and(is_date_suffix);
    let tier = |long: bool| {
        long.then_some(LongTier {
            above_tokens: 200_000,
            input_mult: 2.0,
            output_mult: 1.5,
        })
    };
    match provider {
        // only Sonnet 4/4.5 have a 1M-token context
        "anthropic" => ANTHROPIC.iter().find(|r| exact(r.0)).map(|r| Pricing {
            input_per_mtok: r.1,
            output_per_mtok: r.2,
            cache_read_per_mtok: Some(r.3),
            cache_write_per_mtok: Some(r.4),
            long: tier(matches!(r.0, "claude-sonnet-4-5" | "claude-sonnet-4")),
        }),
        // cache read: 10% of input for gpt-5, the dearer 50% for the rest
        "openai" => OPENAI.iter().find(|r| exact(r.0)).map(|r| Pricing {
            input_per_mtok: r.1,
            output_per_mtok: r.2,
            cache_read_per_mtok: Some(r.1 * if r.0.starts_with("gpt-5") { 0.1 } else { 0.5 }),
            long: tier(r.0.starts_with("gpt-5") || r.0.starts_with("gpt-4.1")),
            ..Pricing::default()
        }),
        _ => None,
    }
}

fn parse_pricing(v: &Value, label: &str, model: &str) -> Option<Pricing> {
    let table = v.get("synt")?.get("pricing")?;
    let e = table.get(label).or_else(|| table.get(model))?;
    // `None` for an absent key; a present key that is not a number in range makes the whole row
    // unusable (named on stderr, never its value): a wrong price must not count money wrongly
    let bad = |k: &str| {
        eprintln!(
            "synt: warning: synt.pricing row for {label}: {k} is not valid; the row is ignored"
        );
    };
    let num = |k: &str, min: f64| -> Result<Option<f64>, ()> {
        match e.get(k) {
            None => Ok(None),
            Some(x) => match x.as_f64().filter(|n| n.is_finite() && *n >= min) {
                Some(n) => Ok(Some(n)),
                None => {
                    bad(k);
                    Err(())
                }
            },
        }
    };
    let row = || -> Result<Pricing, ()> {
        let (Some(input_per_mtok), Some(output_per_mtok)) =
            (num("input_per_mtok", 0.0)?, num("output_per_mtok", 0.0)?)
        else {
            return Err(());
        };
        let cache_read_per_mtok = num("cache_read_per_mtok", 0.0)?;
        let cache_write_per_mtok = num("cache_write_per_mtok", 0.0)?;
        // a tier can only make a request dearer (multipliers >= 1)
        let (im, om) = (num("long_input_mult", 1.0)?, num("long_output_mult", 1.0)?);
        let long = match e.get("long_above_tokens") {
            None => builtin_pricing(label, model).and_then(|b| b.long),
            Some(t) => match t.as_u64() {
                Some(above_tokens) => Some(LongTier {
                    above_tokens,
                    input_mult: im.unwrap_or(1.0),
                    output_mult: om.unwrap_or(1.0),
                }),
                None => {
                    bad("long_above_tokens");
                    return Err(());
                }
            },
        };
        Ok(Pricing {
            input_per_mtok,
            output_per_mtok,
            cache_read_per_mtok,
            cache_write_per_mtok,
            long,
        })
    };
    row().ok()
}

/// `--allow` / `--deny` values: non-empty, one line, `Tool` or `Tool(content)`.
fn rules_arg(v: &[String], flag: &str) -> Result<Vec<String>, String> {
    v.iter()
        .map(|r| {
            let r = r.trim();
            let well_formed = synthesis_permissions::Permissions::is_well_formed_rule(r);
            if well_formed {
                Ok(r.to_string())
            } else {
                Err(format!(
                    "{flag} {}: expected a rule like Bash(cargo test:*), Edit or mcp__server__tool",
                    sanitize_for_display(r)
                ))
            }
        })
        .collect()
}

/// A name/value that `Command::env` accepts.
fn env_pair_ok(k: &str, v: &str) -> bool {
    !k.is_empty() && !k.contains(['=', '\0']) && !v.contains('\0')
}

/// Headless: nobody can answer, so every ask is refused, and the harness still records the
/// request and the resolution (`reviewer: policy:non-interactive`) in the event stream.
struct AuditDeny;

impl Approver for AuditDeny {
    fn approve<'a>(
        &'a self,
        req: ApprovalRequest,
        cancel: &'a CancellationToken,
    ) -> BoxFut<'a, Approval> {
        Box::pin(async move {
            // A person at the terminal can approve a login hand-off (it needs them anyway).
            // Nothing else is ever approved here, and no terminal means no.
            if req.tool == "browser_login" {
                let q = format!(
                    "Open a visible browser at {} so you can log in?",
                    sanitize_for_display(req.input["origin"].as_str().unwrap_or("?"))
                );
                if crate::login::ask_yes(&q, cancel).await {
                    return Approval::allow();
                }
            }
            Approval {
                reviewer: "policy:non-interactive",
                ..Approval::auto_denied()
            }
        })
    }
}

pub fn sandbox_status(mode: SandboxMode, unsandboxed: bool) -> synthesis_cli_ui::SandboxStatus {
    let b = synthesis_sandbox::detect();
    let c = b.capabilities();
    let g = |x: Guarantee| format!("{x:?}").to_lowercase();
    synthesis_cli_ui::SandboxStatus {
        mode: match mode {
            SandboxMode::Enforce => "enforce",
            SandboxMode::BestEffort => "best-effort",
            SandboxMode::Off => "off",
        }
        .into(),
        backend: b.name().into(),
        filesystem: g(c.filesystem),
        network: g(c.network),
        unsandboxed_by_request: unsandboxed,
    }
}

/// Warnings for the sandbox/network flags; shown at start and sent as `notice` events.
pub fn sandbox_notices(mode: SandboxMode, network: NetworkArg) -> Vec<String> {
    let mut n = vec![];
    match mode {
        SandboxMode::Off => n.push(if synthesis_sandbox::wsl::is_wsl() {
            "unsandboxed_by_request: --sandbox off on WSL, commands run with the agent's full privileges and can start Windows programs (cmd.exe, powershell.exe) and write your Windows drives".to_string()
        } else {
            "unsandboxed_by_request: --sandbox off, commands run with the agent's full privileges".to_string()
        }),
        SandboxMode::BestEffort => n.push(
            "sandbox best-effort: commands run unconfined (unsandboxed_by_request) when the OS backend cannot confine".to_string(),
        ),
        SandboxMode::Enforce => {}
    }
    if matches!(network, NetworkArg::Allow) {
        n.push("--network allow: commands have unrestricted network access".into());
    }
    n
}

/// Does a `Read(..)` deny rule (or any deny) cover `p`? Bypass mode keeps the answer to the rules
/// alone: no ask for outside reads or protected paths.
fn read_denied(perms: &Permissions, p: &Path) -> bool {
    perms
        .check(
            "Read",
            &serde_json::json!({ "file_path": p }),
            Mode::BypassPermissions,
        )
        .decision
        == synthesis_permissions::Decision::Deny
}

/// `@file` / `@dir/` / `@"name with spaces"` mentions in a prompt become fenced data blocks after
/// it (workspace containment, caps and secret-file rules are `expand_mentions`', read-deny rules
/// are the session's). Returns the request and one notice per mention that named nothing.
pub fn expand_file_mentions(
    harness: &Harness,
    ws: &WorkspaceContext,
    request: String,
) -> (String, Vec<String>) {
    let perms = harness.permissions();
    let deny = |p: &Path| {
        let g = perms.lock().unwrap_or_else(|e| e.into_inner());
        read_denied(&g, p)
    };
    let opts = synthesis_context::MentionOptions {
        deny: Some(&deny),
        ..Default::default()
    };
    let m = synthesis_context::expand_mentions(&request, ws, &opts);
    let notes = m
        .missing
        .iter()
        .map(|x| format!("@{}: no such file", sanitize_for_display(x)))
        .collect();
    // file content is data the model reads: secret-shaped values in it are masked, not dropped
    (request + &harness.redact(&m.text), notes)
}

/// Refusals of the governed (headless / engine) runs and of `--unattended`; `Err` is the exit-2 text.
pub fn check_governance(c: &Common, limits: &Limits, governed: bool) -> Result<(), String> {
    // An outcome attempt may run with no money cap (custom providers have no reliable prices) when the
    // orchestrator bounds it by turns and tokens (and `--max-wall-secs`, which a governed run always has).
    let in_range = |v: Option<u64>, max: u64| v.is_some_and(|v| (1..=max).contains(&v));
    let bounded_attempt = c.attempt_session
        && in_range(limits.max_turns.map(u64::from), u64::from(HARD_MAX_TURNS))
        && in_range(limits.max_tokens, HARD_MAX_TOKENS)
        // `--max-wall-secs` is optional here (a governed run has a default); when given it has the settings ceiling
        && limits.max_wall_secs.is_none_or(|w| (1..=7 * 24 * 3600).contains(&w));
    if (governed || c.unattended)
        && limits.max_cost_usd.is_none()
        && !limits.no_cost_cap
        && !bounded_attempt
    {
        return Err("an unattended run needs a cost cap: pass --max-cost-usd N (the model needs a price, see docs/UNATTENDED.md) or --no-cost-cap to accept spending without one".into());
    }
    if c.unattended {
        if limits.no_cost_cap {
            return Err(
                "--unattended needs --max-cost-usd; it cannot run without a cost cap".into(),
            );
        }
        if matches!(c.permission_mode, Some(ModeArg::BypassPermissions)) {
            return Err("--unattended refuses --permission-mode bypassPermissions (nobody could answer what it would skip)".into());
        }
        if c.trust_project || !c.approve_mcp.is_empty() {
            return Err("--unattended refuses --trust-project and --approve-mcp: a repository must not run its own settings, hooks or MCP servers unattended".into());
        }
        if matches!(c.sandbox, Some(SandboxArg::Off | SandboxArg::BestEffort)) {
            return Err("--unattended needs --sandbox enforce (the default); it cannot run commands unconfined".into());
        }
        if !matches!(c.network, NetworkArg::Deny | NetworkArg::Hosts) {
            return Err("--unattended needs --network deny (the default) or hosts".into());
        }
        // The list of an unattended run is set beforehand by the person (user settings) or the
        // organisation (managed settings), never on a command line a script or agent may build.
        if !c.allow_host.is_empty() {
            return Err("--unattended refuses --allow-host: set synt.sandbox.network.allowedHosts in your user or managed settings and pass --network hosts".into());
        }
    }
    Ok(())
}

/// Default `--max-wall-secs` of a headless `synt run` and of `synt engine` (30 minutes). Turns (50)
/// and tool calls (200) are bounded by default already; the cost cap is required instead.
pub const HEADLESS_WALL_SECS: u64 = 1800;

/// The repository root (nearest trusted ancestor with `.git` or `.synt`, see
/// `synthesis_settings::find_project_root`), else the launch dir. The home directory and anything above
/// it never count: `~/.synt` or a stray `/Users/.git` would otherwise make `$HOME` the workspace
/// (and writable).
pub fn workspace_root(cwd: &Path, home: &Path) -> PathBuf {
    let real = synthesis_core::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let root = synthesis_settings::find_project_root(&real);
    let home = synthesis_core::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());
    if home.starts_with(&root) { real } else { root }
}

/// `exact`: a read-only attempt's root is the folder itself, never the enclosing repository (its
/// read scope is the root: a goal on `mono/packages/foo` must not read `mono/`).
fn open_plain(
    cwd: &Path,
    h: &crate::Homes,
    extra_dirs: &[PathBuf],
    sid: &str,
    artifact_root: &Path,
    exact: bool,
) -> Result<WorkspaceContext, String> {
    let root = if exact {
        synthesis_core::canonicalize(cwd).map_err(|e| format!("{}: {e}", cwd.display()))?
    } else {
        workspace_root(cwd, &h.user)
    };
    WorkspaceContext::open(
        format!("ws-{}", &sid[..8]),
        &root,
        cwd,
        extra_dirs,
        artifact_root.to_path_buf(),
        sid.to_string(),
    )
    .map_err(|e| e.to_string())
}

#[allow(clippy::too_many_lines)]
pub fn prepare(
    c: &Common,
    cwd: &Path,
    env: &Env,
    limits: &Limits,
    front: Front,
) -> Result<Prepared, String> {
    let (mut cli_allow, cli_deny) = (
        rules_arg(&c.allow, "--allow")?,
        rules_arg(&c.deny, "--deny")?,
    );
    let is_cli = matches!(front, Front::Cli | Front::Native(_));
    let governed = c.governed || !is_cli;
    // a stop request made before this process began (an earlier run of the session) is not ours
    let stop_since = synthesis_session::timestamp();
    // a native front end that is not governed lives inside an app: its stop must not exit the process
    let in_process_stop = matches!(front, Front::Native(_)) && !governed;
    let watch_stop = governed || matches!(front, Front::Cli) || in_process_stop;
    let on_stop = match &front {
        Front::Native(n) => n.on_stop.clone(),
        _ => None,
    };
    let browser_view = match &front {
        Front::Native(n) => n.browser_view.clone(),
        _ => None,
    };
    let host_tools = match &front {
        Front::Native(n) => n.host_tools.clone(),
        _ => None,
    };
    let conductor = host_tools.is_some();
    // the host's read tools run without a dialog (the card is the control for an effect, and none of them has
    // one); a deny rule or a user/managed PreToolUse hook still wins
    if let Some(h) = &host_tools {
        cli_allow.extend(h.specs().into_iter().map(|s| s.name));
    }
    // its own budget, never the outcomes': a legacy `synt.conductor.max_cost_usd` still caps it (and then needs a
    // price); without one the engine's per-task turn limit (50 by default) bounds it
    if conductor
        && limits
            .max_cost_usd
            .is_some_and(|v| !v.is_finite() || v <= 0.0)
    {
        return Err(
            "a conductor session's cost cap (max_cost_usd) must be a positive number".into(),
        );
    }
    // The conductor never takes the project's trust: project settings, hooks, provider config and MCP load as for
    // an untrusted folder (user and managed settings only), whatever the host's start flags say.
    let conductor_common;
    let c = if conductor {
        conductor_common = Common {
            trust_project: false,
            project_exec_inert: false,
            ..c.clone()
        };
        &conductor_common
    } else {
        c
    };
    let gate: Option<PreStart> = match &front {
        Front::Native(n) => n.pre_start.clone(),
        _ => None,
    };
    // before any project file is read (settings, config, MCP definitions) and again before any process starts
    if let Some(g) = &gate {
        g()?;
    }
    let h = homes(env)?;
    let mut synthesis_deny = synthesis_sandbox::synthesis_state_paths(&h.synthesis);
    // the saved keys of the default home stay hidden when `SYNT_HOME` points elsewhere
    let default_home = h.user.join(".synt");
    if default_home != h.synthesis {
        synthesis_deny.extend(["secrets", "secrets.json", "keys"].map(|n| default_home.join(n)));
    }
    // Before anything is created (worktree, store): a bad grant is a usage error.
    let reads = {
        let mut probe = SandboxPolicy::standard(cwd, Path::new("/synthesis-probe-tmp"));
        probe.deny_paths.extend(synthesis_deny.clone());
        c.sandbox_read
            .iter()
            .map(|r| {
                probe
                    .check_read_root(r)
                    .map_err(|e| format!("--sandbox-read {e}"))
            })
            .collect::<Result<Vec<_>, _>>()?
    };
    let trust = if c.trust_project {
        ProjectTrust::Trusted
    } else {
        ProjectTrust::Untrusted
    };
    let lc = LoadContext {
        cwd,
        synthesis_home: &h.synthesis,
        user_home: &h.user,
        env,
    };
    // A remembered trust (`project_exec_inert`) is deliberately narrower than a trust of this run: the project's
    // settings and provider config load with the UNTRUSTED filter (only what can narrow; no allow rules, env,
    // defaultMode, additionalDirectories, verification checks, provider connection or credentials, and
    // `disableAllHooks` cannot switch off the user's hooks). Agents, skills, memory and instruction files (data,
    // not execution) still load.
    let inert = c.project_exec_inert && c.trust_project;
    let load_trust = if inert {
        ProjectTrust::Untrusted
    } else {
        trust
    };
    let cfg = load_config(env, &h, Some(cwd), load_trust)?;
    let user_cfg = if c.trust_project {
        load_config(env, &h, Some(cwd), ProjectTrust::Untrusted)?
    } else {
        cfg.clone()
    };
    let settings = load_settings_with_file(&lc, load_trust, c.settings.as_deref());
    // A settings file we cannot read would silently drop its deny rules: stop before anything runs
    // (`synt run` exits 2).
    if !settings.errors.is_empty() {
        return Err(format!(
            "settings error: {}\nsynt: fix or remove the file; nothing was started because its deny/ask rules would not apply",
            sanitize_for_display(&settings.errors.join("; "))
        ));
    }
    let user_settings = if c.trust_project {
        load_settings_with_file(&lc, ProjectTrust::Untrusted, c.settings.as_deref())
    } else {
        settings.clone()
    };
    let mut vs = crate::verify_cfg::parse(&settings.synthesis.verification);
    // inferred checks alone never mark an unattended task passed (a user's own explicit
    // `allow_passed` still holds for a plain headless run, not under --unattended)
    // the USER's file only: a trusted project must not switch it back on
    let explicit_allow = user_settings
        .synthesis
        .verification
        .get("inferred_only")
        .and_then(Value::as_str)
        == Some("allow_passed");
    if (governed && !explicit_allow) || c.unattended {
        vs.inferred_only = synthesis_verification::InferredOnlyPolicy::CapUnverified;
    }
    for w in cfg
        .warnings
        .iter()
        .chain(&settings.diagnostics)
        .chain(&vs.diagnostics)
    {
        eprintln!("synt: warning: {}", sanitize_for_display(w));
    }
    if !settings.env_refused.is_empty() {
        eprintln!(
            "synt: warning: settings env: refused secret-shaped name(s): {}",
            sanitize_for_display(&settings.env_refused.join(", "))
        );
    }
    let resume = resolve_resume(c, &h, cwd)?;
    if resume.is_some() && c.no_session_store {
        return Err("--resume/--continue cannot be combined with --no-session-store".into());
    }
    // the worktree a resumed session ran in (recorded with the session, re-pinned below)
    let stored_wt: Option<(
        synthesis_session::SessionRecord,
        Option<synthesis_workspace::GitInfo>,
    )> = match resume.as_ref().filter(|_| !c.fork_session) {
        Some((id, _)) => {
            let rec = synthesis_session::Reader::open(&h.synthesis)
                .and_then(|r| r.get_session(id))
                .map_err(|e| format!("session store: {e}"))?;
            let info = rec
                .git_info
                .as_deref()
                .map(serde_json::from_str)
                .transpose()
                .map_err(|e| format!("session {id}: unreadable worktree record: {e}"))?;
            Some((rec, info))
        }
        None => None,
    };
    // a resumed session continues on the model it last used (`/model` is stored) unless
    // --model says otherwise or --provider names another provider; a stored model that cannot be
    // built falls back to the default
    let stored = resume
        .as_ref()
        .filter(|_| c.model.is_none())
        .and_then(|(id, _)| {
            synthesis_session::Reader::open(&h.synthesis)
                .ok()?
                .get_session(id)
                .ok()
        })
        .map(|r| r.model_config_id)
        .filter(|m| {
            c.provider
                .as_deref()
                .is_none_or(|p| m.starts_with(&format!("{}/", p.split(':').next().unwrap_or(p))))
        });
    let default = resolve_provider(
        c.provider.as_deref(),
        c.model.as_deref(),
        &cfg,
        &h.synthesis,
        env,
    );
    // a stored model that cannot be used is kept as it is (warned about, not overwritten)
    let mut stored_unbuildable = false;
    let mut model_warning = None;
    let mut stale_model = None;
    let res = match (default, stored) {
        (Ok(r), Some(m)) if r.label != m => {
            // judged on the user's own config only: a repository must not decide that a model is gone
            let user_only = load_config(env, &h, None, ProjectTrust::Untrusted).ok();
            let gone = user_only.as_ref().and_then(|u| {
                stored_model_gone(
                    u,
                    &h.synthesis,
                    &m,
                    synthesis_providers::modelinfo::unix_now(),
                )
            });
            let stored_res = match gone {
                Some(why) => Err(why),
                None => resolve_provider(c.provider.as_deref(), Some(&m), &cfg, &h.synthesis, env),
            };
            match stored_res {
                Ok(s) => s,
                Err(e) => {
                    let w = format!(
                        "stored model {} is not available ({}); using {}",
                        sanitize_for_display(&m),
                        sanitize_for_display(&e),
                        sanitize_for_display(&r.label)
                    )
                    // one line: a label with a newline must not forge a second `synt: warning:`
                    .replace(['\n', '\t'], " ");
                    eprintln!("synt: warning: {w}");
                    model_warning = Some(w);
                    stale_model = Some(m.clone());
                    stored_unbuildable = true;
                    r
                }
            }
        }
        (Ok(r), _) => r,
        // nothing configured by default: the stored model may still be buildable
        (Err(e), Some(m)) => {
            resolve_provider(c.provider.as_deref(), Some(&m), &cfg, &h.synthesis, env)
                .map_err(|_| e)?
        }
        (Err(e), None) => return Err(e),
    };

    // `synt.browser` comes from the user's own settings file only (the loader enforces it); `screenshots` also from managed
    let browser = crate::login::parse_settings(&settings.synthesis.browser);
    // an unattended outcome attempt and the conductor have no browser and never take the person's `allow`
    let screenshots_allowed = !(c.confined() || conductor)
        && settings.synthesis.screenshots == synthesis_settings::ScreenshotPolicy::Allow;
    for w in &browser.warnings {
        eprintln!("synt: warning: {}", sanitize_for_display(w));
    }
    // exact values of the stored browser secrets are masked in events, transcript and database
    let mut res = res;
    let key_store = synthesis_config::secrets::Secrets::open(&h.synthesis);
    res.secrets.extend(browser.values(env, Some(&key_store)));
    for n in browser.unprotectable(env, Some(&key_store)) {
        eprintln!(
            "synt: warning: synt.browser.secrets.{}: the value is under 4 characters and cannot be masked; it is not protected in output, events or the transcript",
            sanitize_for_display(n)
        );
    }
    // files that hold stored secrets are state too: hidden from commands, Read/Grep/Glob and writes
    synthesis_deny.extend(browser.secret_files());
    // every saved API key is masked, also those this session never sends (`synthesis_deny` hides
    // their files; a command may reach the system store another way)
    let (saved_keys, found) = crate::saved_keys::Watch::open(
        synthesis_config::secrets::Secrets::open(&h.synthesis),
        &load_config(env, &h, None, ProjectTrust::Untrusted)?,
    );
    crate::saved_keys::warn(&found.unmasked);
    res.secrets.extend(found.values);

    // `fallback` of the USER config: tried in order when the primary fails before the first byte
    let failover_slot: Arc<Mutex<Option<EventSink>>> = Arc::default();
    let mut fallbacks = vec![];
    let mut fallback_models: Vec<(String, String)> = vec![];
    for spec in user_cfg
        .extra
        .get("fallback")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        match resolve_provider(None, Some(spec), &user_cfg, &h.synthesis, env) {
            Ok(f) => {
                res.secrets.extend(f.secrets.clone());
                fallback_models.push((f.label.clone(), f.model.clone()));
                fallbacks.push(synthesis_providers::Fallback {
                    provider: f.provider,
                    model: f.model,
                    label: f.label,
                });
            }
            Err(e) if governed => return Err(format!("fallback {spec}: {e}")),
            Err(e) => eprintln!(
                "synt: warning: fallback {spec} ignored: {}",
                sanitize_for_display(&e)
            ),
        }
    }
    let main_provider: Arc<dyn ModelProvider> = if fallbacks.is_empty() {
        res.provider.clone()
    } else {
        let slot = failover_slot.clone();
        Arc::new(synthesis_providers::FailoverProvider::new(
            res.provider.clone(),
            res.label.clone(),
            fallbacks,
            std::time::Duration::from_secs(
                60 * user_cfg
                    .extra
                    .get("fallbackReprobeMinutes")
                    .and_then(Value::as_u64)
                    .unwrap_or(5),
            ),
            Arc::new(move |from, to, why| {
                if let Some(sink) = slot.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                    sink.emit(
                        &Scope::default(),
                        Event::ModelFailover {
                            from: from.into(),
                            to: to.into(),
                            reason: why.into(),
                        },
                    );
                }
            }),
        ))
    };
    // after the model is known, so a missing model is still reported as such
    check_governance(c, limits, governed)?;
    let price = pricing(&h.synthesis.join("settings.json"), &res.label, &res.model);
    if limits.max_cost_usd.is_some() && price.is_none() {
        return Err(format!(
            "--max-cost-usd needs a price for {}: add synt.pricing[\"{}\"] = {{\"input_per_mtok\": N, \"output_per_mtok\": N}} to {} (see docs/specs/config.md §6)",
            res.label,
            res.label,
            h.synthesis.join("settings.json").display()
        ));
    }
    // a cap that not even one small call fits under could never run anything
    if let (Some(cap), Some(p)) = (limits.max_cost_usd, &price) {
        let (floor, typical) = (p.min_usable_cap(0), p.min_usable_cap(12_000));
        if cap < floor {
            return Err(format!(
                "--max-cost-usd {cap}: too low for {}; one call needs at least about ${typical:.2} (a 12000 token prompt and 4096 output tokens at its price)",
                res.label
            ));
        }
        if cap < typical {
            eprintln!(
                "synt: WARNING: --max-cost-usd {cap} is below about ${typical:.2}, what one call with a 12000 token prompt and 4096 output tokens costs on {}; the run may stop at its first call",
                res.label
            );
        }
    }

    let mode = match c.permission_mode {
        Some(ModeArg::Default) => Mode::Default,
        Some(ModeArg::AcceptEdits) => Mode::AcceptEdits,
        Some(ModeArg::Plan) => Mode::Plan,
        Some(ModeArg::DontAsk) => Mode::DontAsk,
        Some(ModeArg::Auto) => Mode::Auto,
        Some(ModeArg::BypassPermissions) => {
            // A CLI session switches into bypass with a confirmation dialog instead (Shift+Tab
            // never reaches it); the flag is for `synt run`.
            if is_cli {
                return Err(
                    "--permission-mode bypassPermissions is only for `synt run`; in the CLI press Shift+Tab until the bypass dialog opens"
                        .into(),
                );
            }
            Mode::BypassPermissions
        }
        // Settings (user or project) never select bypassPermissions: only the CLI flag does.
        None => match Mode::parse(&settings.permissions.default_mode) {
            Some(m @ (Mode::Default | Mode::AcceptEdits | Mode::Plan | Mode::DontAsk)) => m,
            _ => Mode::Default,
        },
    };
    // Managed settings beat the CLI flag.
    let mode = match settings
        .managed_default_mode
        .as_deref()
        .and_then(Mode::parse)
    {
        // an attempt takes a managed mode only if it is stricter than `default`: acceptEdits would
        // allow edits outside the contract's allowed paths
        Some(Mode::AcceptEdits) if c.confined() => mode,
        Some(m @ (Mode::Default | Mode::AcceptEdits | Mode::Plan | Mode::DontAsk)) => m,
        _ => mode,
    };
    if conductor && !matches!(mode, Mode::Default | Mode::Plan | Mode::DontAsk) {
        return Err("a conductor session runs in default, plan or dontAsk mode".into());
    }
    if c.confined()
        && matches!(
            mode,
            Mode::Auto | Mode::BypassPermissions | Mode::AcceptEdits
        )
    {
        return Err("an outcome attempt runs in default, plan or dontAsk mode: never auto (no model is the authority), never bypassPermissions and never acceptEdits (it would allow edits outside the contract's allowed paths)".into());
    }
    let mut budget = budget_from_settings(&settings);
    if let Some(v) = limits.max_turns {
        budget.max_turns = v;
    }
    if let Some(v) = limits.max_tool_calls {
        budget.max_tool_calls = v;
    }
    if let Some(v) = vs.max_attempts {
        budget.max_verify_attempts = v;
    }
    budget.max_cost_usd = limits.max_cost_usd;
    budget.max_tokens_total = limits.max_tokens;
    // an unattended run must not run (and spend) forever
    // (the interactive app has a person watching)
    budget.max_wall_ms = limits
        .max_wall_secs
        .or(governed.then_some(HEADLESS_WALL_SECS))
        .map(|s| s.saturating_mul(1000));

    // an attempt works in its worktree only: settings cannot add writable or readable directories
    let mut extra_dirs: Vec<PathBuf> = settings
        .permissions
        .additional_directories
        .iter()
        .filter(|_| !c.confined())
        .filter_map(|d| match std::fs::canonicalize(d) {
            Ok(p) if Path::new(d).is_absolute() && p.is_dir() => Some(p),
            _ => {
                eprintln!("synt: warning: ignored additional directory (not an existing absolute directory)");
                None
            }
        })
        .collect();

    // the folder was checked when the goal was made; check again, a path can be swapped for a symlink since
    if c.read_only_session
        && let Some(why) = crate::orch_owner::read_only_folder_refusal(cwd, &h.user, &h.synthesis)
    {
        return Err(why);
    }
    if c.confined() && !c.add_dir.is_empty() {
        return Err("an outcome attempt works in its worktree only: --add-dir is refused".into());
    }
    for d in &c.add_dir {
        match std::fs::canonicalize(d) {
            Ok(p) if p.is_dir() => extra_dirs.push(p),
            _ => {
                return Err(format!(
                    "--add-dir {}: not an existing directory",
                    d.display()
                ));
            }
        }
    }
    let in_place = resume.is_some() && !c.fork_session;
    let sid = match &resume {
        Some((id, _)) if in_place => id.clone(),
        _ => uuid::Uuid::new_v4().to_string(),
    };
    let artifact_root = h.synthesis.join("sessions").join(&sid);
    // before the worktree (a git call) and anything else a project's files could cause
    if let Some(g) = &gate {
        g()?;
    }
    // a read-only attempt runs in place, in the folder itself
    let must_wt = (c.worktree || c.unattended) && !c.read_only_session;
    let auto_wt = governed && !c.no_worktree;
    let (ws, worktree) = match stored_wt {
        Some((rec, Some(info))) => {
            let (w, ctx) = crate::wt::reattach(
                env,
                &h.synthesis,
                info,
                artifact_root.clone(),
                rec.workspace_id.clone(),
                Path::new(&rec.cwd),
                &sid,
            )?;
            (ctx, Some(w))
        }
        Some((rec, None)) if must_wt => {
            return Err(format!(
                "--worktree/--unattended: session {} was started without a worktree and cannot get one on resume (start a new session or --fork-session)",
                rec.id
            ));
        }
        Some(_) => (
            open_plain(
                cwd,
                &h,
                &extra_dirs,
                &sid,
                &artifact_root,
                c.read_only_session,
            )?,
            None,
        ),
        None if must_wt || auto_wt => {
            if !extra_dirs.is_empty() {
                eprintln!("synt: warning: additionalDirectories are ignored with a worktree");
                extra_dirs.clear();
            }
            // the implicit worktree starts from the state of the tree (uncommitted work included),
            // so the run sees what the directory shows; an explicit --worktree keeps its old meaning
            match crate::wt::create(
                env,
                &h.synthesis,
                cwd,
                &sid,
                artifact_root.clone(),
                !c.worktree,
            ) {
                Ok((w, ctx)) => (ctx, Some(w)),
                // only the implicit worktree of a plain headless run may fall back, and loudly
                Err(e) if !must_wt => {
                    let quiet = e.contains("needs a git repository") || e.contains("no commits");
                    eprintln!(
                        "synt: {}no worktree ({e}); edits land in {} itself (--no-worktree silences this)",
                        if quiet { "notice: " } else { "WARNING: " },
                        cwd.display()
                    );
                    (
                        open_plain(
                            cwd,
                            &h,
                            &extra_dirs,
                            &sid,
                            &artifact_root,
                            c.read_only_session,
                        )?,
                        None,
                    )
                }
                Err(e) => return Err(e),
            }
        }
        None => (
            open_plain(
                cwd,
                &h,
                &extra_dirs,
                &sid,
                &artifact_root,
                c.read_only_session,
            )?,
            None,
        ),
    };
    let (secret_policy, secret_diag) =
        crate::ctx::secret_policy(&settings.synthesis.secrets_deny, &h.user, Some(&ws.root));
    for d in &secret_diag {
        eprintln!("synt: warning: {}", sanitize_for_display(d));
    }
    let ws = ws.with_secrets(secret_policy);
    let mut session = AgentSession {
        id: sid.clone(),
        task_id: None,
        status: SessionStatus::Created,
        workspace: ws.clone(),
        model_config_id: res.label.clone(),
        permission_policy_id: "default".into(),
        permission_mode: from_mode(mode),
        event_cursor: 0,
        budget: budget.clone(),
        usage: BudgetUsage::default(),
        created_at: String::new(),
        updated_at: String::new(),
        parent: None,
    };
    let ws = Arc::new(ws);

    let sandbox_mode = c.sandbox_mode();
    if !c.allow_host.is_empty() && !matches!(c.network, NetworkArg::Hosts) {
        return Err("--allow-host needs --network hosts".into());
    }
    let (net, egress) = match c.network.policy() {
        Some(p) => (p, None),
        None => {
            // entries first: the most specific error wins on every OS
            let hosts = crate::egress::effective_hosts(&c.allow_host, &settings.synthesis, env)?;
            if sandbox_mode != SandboxMode::Enforce {
                return Err("--network hosts needs --sandbox enforce: the proxy is the only way out of the sandbox, so without it nothing limits the hosts".into());
            }
            let (run, ep) = crate::egress::start(
                hosts,
                synthesis_sandbox::detect().name(),
                failover_slot.clone(),
            )?;
            // the proxy URL carries the token: mask it in events, transcript and database
            if let synthesis_sandbox::EgressEndpoint::Tcp { token, .. } = &ep {
                res.secrets.push(token.clone());
            }
            (NetworkPolicy::Proxied(ep), Some(run))
        }
    };
    let hide_drives = settings.synthesis.wsl_hide_windows_drives != Some(false);
    let res_limits = resource_limits(&settings.synthesis.sandbox_limits);
    if sandbox_mode != SandboxMode::Off {
        for l in res_limits
            .status()
            .iter()
            .filter(|l| l.contains("NOT enforced"))
        {
            eprintln!("synt: notice: {l}");
        }
    }
    let git_dir = worktree.as_ref().map(|w| w.info.git_dir.clone());
    let state_paths = synthesis_deny.clone();
    let read_only = c.read_only_session;
    let build = Arc::new(move |ws: &synthesis_core::WorkspaceContext| {
        let mut p = standard_policy_git(ws, net.clone(), git_dir.as_deref())?;
        p.deny_paths.extend(synthesis_deny.clone());
        if read_only {
            without_writable_roots(&mut p);
        }
        p.readable_roots.extend(reads.iter().cloned());
        p.wsl_hide_drives = hide_drives;
        p.limits = res_limits;
        Ok::<_, String>(p)
    });
    // Per call an Err becomes None, which the terminal runtime REFUSES under Enforce (it only
    // runs unconfined in best-effort/off); preflight below reports the Err once.
    let make_policy = {
        let build = build.clone();
        Arc::new(move |ws: &synthesis_core::WorkspaceContext| build(ws).ok())
    };
    let policy = build(&ws);
    match (&policy, sandbox_mode) {
        (Err(e), SandboxMode::Enforce) => {
            return Err(format!("cannot build the sandbox policy: {e}"));
        }
        (Err(e), SandboxMode::BestEffort) => eprintln!(
            "synt: warning: cannot build the sandbox policy ({e}); commands run unconfined"
        ),
        _ => {}
    }
    if sandbox_mode == SandboxMode::Enforce {
        sandbox_preflight(&*synthesis_sandbox::detect(), policy.as_ref().ok()).map_err(|e| {
            if governed {
                // an unattended run never offers best-effort: only an explicit `off` runs commands unconfined
                e.replace(
                    "--sandbox best-effort|off",
                    "--sandbox off (explicit, unconfined)",
                )
            } else {
                e
            }
        })?;
    }
    let mut notices = sandbox_notices(sandbox_mode, c.network);
    if let Some(e) = &egress {
        notices.push(format!(
            "--network hosts: commands reach only {} (through a local proxy); an allowlist limits destinations, it does not stop data sent to an allowed host that accepts uploads",
            sanitize_for_display(&e.hosts.join(", "))
        ));
        if !e.private_ips.is_empty() {
            notices.push(format!(
                "--network hosts: commands can reach the private, loopback or link-local address(es) {} (named exactly in the allowed hosts)",
                sanitize_for_display(&e.private_ips.join(", "))
            ));
        }
    }
    notices.extend(sandbox_default_notice(c));
    if ws.root != ws.cwd {
        notices.push(format!(
            "workspace root is {} (launched in {}); the sandbox may write there",
            sanitize_for_display(&ws.root.display().to_string()),
            sanitize_for_display(&ws.cwd.display().to_string())
        ));
    }
    match mode {
        Mode::BypassPermissions => notices.push(
            "bypassPermissions: tool calls run without approval; only deny rules, ask rules, critical removals and destructive MCP asks still stop them; protected paths are not stopped"
                .to_string(),
        ),
        Mode::Auto => notices.push(format!(
            "auto mode: a model call judges each call the rules leave open (allow / deny / ask); an unclear answer is an ask, which {}",
            if is_cli { "you answer in a dialog" } else { "this run denies" }
        )),
        _ => {}
    }
    if let Some(w) = &worktree {
        let n = format!(
            "working in worktree {} on branch {}; {} is not changed (the result is left there for review)",
            w.info.worktree.display(),
            w.info.branch,
            cwd.display()
        );
        if !is_cli {
            notices.push(n);
        }
        // `git worktree add` leaves submodules empty: check them out only when the user asked
        let on = crate::wt::submodules_enabled(
            &h.synthesis,
            &synthesis_settings::managed_settings_path(),
        );
        notices.extend(w.submodule_notice(on));
    }
    for n in &notices {
        eprintln!("synt: WARNING: {n}");
    }
    notices.extend(model_warning); // already printed above

    let mut resumed_from_seq = None;
    let mut model_changed = None;
    // one redactor for events, the session store and the gate: a value learned by one is masked by all
    let session_redactor = synthesis_events::Redactor::new(res.secrets.clone());
    let store: Option<Store> = if c.no_session_store {
        None
    } else {
        let opts = StoreOptions {
            write_node_transcripts: settings
                .synthesis
                .compat
                .write_node_transcripts
                .unwrap_or(true),
            secrets: res.secrets.clone(),
            ..StoreOptions::default()
        };
        let w = SessionStore::open(&h.synthesis, opts)
            .map(|s| s.with_redactor(session_redactor.clone()))
            .and_then(|s| {
                if in_place {
                    if c.attempt_session {
                        return s.resume_attempt_session(&sid);
                    }
                    return s.resume_session(&sid, true);
                }
                s.create_session(NewSession {
                    id: Some(sid.clone()),
                    workspace: &ws,
                    model_config_id: res.label.clone(),
                    permission_mode: session.permission_mode,
                    permission_policy_id: "default".into(),
                    budget: budget.clone(),
                    parent: None,
                    title: None,
                })
            })
            .map_err(|e| {
                format!("session store: {e} (use --no-session-store to run without it)")
            })?;
        let mut w = w;
        if let (false, Some(wt)) = (in_place, &worktree) {
            let json = serde_json::to_string(&wt.info).map_err(|e| e.to_string())?;
            w.set_git_info(&json)
                .map_err(|e| format!("session store: {e}"))?;
        }
        if in_place {
            // terminal -> idle, interrupted -> recovering: the states the harness continues from
            let to = match w.get_session(&sid).map_err(|e| e.to_string())?.status {
                SessionStatus::Interrupted => Some(SessionStatus::Recovering),
                SessionStatus::Idle => None,
                // opened but never prompted (a /model switch before the first task)
                SessionStatus::Preparing => Some(SessionStatus::Idle),
                s if s.is_task_terminal() => Some(SessionStatus::Idle),
                s => return Err(format!("session {sid} is {s:?} and cannot be resumed")),
            };
            if let Some(to) = to {
                w.update_status(to, Some("resumed"))
                    .map_err(|e| e.to_string())?;
                session.status = to;
            } else {
                session.status = SessionStatus::Idle;
            }
            let rec = w.get_session(&sid).map_err(|e| e.to_string())?;
            resumed_from_seq = Some(rec.event_cursor);
            if rec.model_config_id != res.label && !stored_unbuildable {
                w.set_model(&res.label).map_err(|e| e.to_string())?;
                model_changed = Some(res.label.clone());
            }
        }
        Some(Arc::new(Mutex::new(w)))
    };
    let transcript = store.clone().map(|s| Arc::new(Transcript::new(s)));
    if let Some(t) = &transcript {
        t.set_strict(governed);
    }
    if let (true, Some(t), Some((_, hist))) = (in_place, &transcript, &resume) {
        t.skip(hist.len());
    }
    let mut report_stash = None;
    let derived = match (&store, &transcript) {
        (Some(_), Some(t)) => match TaskDb::open(&h.synthesis, &sid, res.secrets.clone()) {
            Ok(db) => {
                report_stash = Some(db.stash());
                Some((db, t.clone()))
            }
            Err(e) => {
                eprintln!("synt: warning: task rows disabled: {e}");
                None
            }
        },
        _ => None,
    };
    let cancel = CancellationToken::new();
    let mut native_input = None;
    let (out, tee, prompt, link, approver, closed): (
        Box<dyn std::io::Write + Send>,
        _,
        String,
        _,
        Arc<dyn Approver>,
        _,
    ) = match front {
        Front::Native(n) => {
            native_input = Some(n.input);
            (n.out, None, String::new(), None, n.approver, None)
        }
        Front::Headless {
            prompt,
            tee,
            stdout_events,
            closed,
        } => (
            if stdout_events {
                Box::new(std::io::stdout())
            } else {
                Box::new(std::io::sink())
            },
            tee,
            prompt,
            None,
            Arc::new(AuditDeny),
            Some((closed, cancel.clone())),
        ),
        Front::Cli => {
            let l = synthesis_cli_ui::UiLink::new();
            let ap = l.approver();
            (
                Box::new(l.event_writer()),
                None,
                String::new(),
                Some(l),
                ap,
                None,
            )
        }
    };
    let taint = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let sink = EventSink::with_redactor(
        Persist::new(
            out,
            tee,
            store.clone(),
            derived,
            resumed_from_seq.unwrap_or(0),
            closed,
        )
        .with_taint(taint.clone()),
        sid.clone(),
        session_redactor.clone(),
    );
    sink.on_learn(Arc::new(move |r| saved_keys.learn(r)));
    *failover_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(sink.clone());
    if let Some(t) = &transcript {
        let sink = sink.clone();
        t.set_notifier(Arc::new(move |m| {
            sink.emit(
                &Scope::default(),
                Event::Notice {
                    level: "warning".into(),
                    text: m.to_string(),
                },
            );
        }));
    }

    // settings.env: opt-in additions on top of the allowlisted child env (config.md §6). A
    // variable the process env already supplies to children wins, as in Node's agentEnv.
    let mut child_env: BTreeMap<String, String> = env
        .child_env()
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    for (k, v) in &settings.env {
        if env_pair_ok(k, v) && !child_env.contains_key(k) {
            child_env.insert(k.clone(), v.clone());
        }
    }
    // commands and verification checks find the user's own toolchains (`cargo`) even when the app was
    // started with a minimal PATH (a desktop launch)
    if let Some(p) = child_env.get_mut("PATH") {
        *p = synthesis_config::with_user_tool_dirs(p, &h.user);
    }
    let rt = Arc::new(TerminalRuntime::new(sandbox_mode));
    let notify_policy = policy.as_ref().ok().cloned();
    rt.open_session_sandboxed(&sid, ws.clone(), child_env.clone(), policy.clone().ok());
    // Notifier (`synt.notify`, user/managed settings only): governed runs, nobody watching.
    let notifier = if governed {
        match crate::notify::read_config(&h.synthesis, &synthesis_settings::managed_settings_path())
        {
            Ok(Some(cfg)) => match crate::notify::Notifier::start(
                &cfg,
                rt.clone(),
                &sid,
                ws.clone(),
                &child_env,
                notify_policy,
                &sink,
            ) {
                Ok(n) => Some(n),
                Err(e) => {
                    eprintln!(
                        "synt: WARNING: notifications are off: {}",
                        sanitize_for_display(&e)
                    );
                    notices.push(format!("notifications are off: {e}"));
                    None
                }
            },
            Ok(None) => None,
            Err(e) => {
                eprintln!(
                    "synt: WARNING: notifications are off: {}",
                    sanitize_for_display(&e)
                );
                notices.push(format!("notifications are off: {e}"));
                None
            }
        }
    } else {
        None
    };

    // The envelope can only restrict (ADR-019 section 3): in an attempt the allow rules are the
    // compiled ones (the flags) and nothing from user or managed settings, which could otherwise
    // allow edits outside the contract or lift the irreversible table. Deny and ask rules still
    // come from every layer (a managed deny wins).
    let rules = PermissionRules {
        allow: settings
            .permissions
            .allow
            .iter()
            .filter(|_| !c.confined())
            .chain(&cli_allow)
            .cloned()
            .collect(),
        deny: settings
            .permissions
            .deny
            .iter()
            .chain(&cli_deny)
            .cloned()
            .collect(),
        ask: settings.permissions.ask.clone(),
        additional_directories: extra_dirs,
    };
    // `interactive` lets asks reach the approver, so each one leaves approval events.
    let mut perms = Permissions::new(
        rules,
        // the session's workspace (the worktree under --worktree), not the launch dir
        synthesis_permissions::Env::new(&ws.cwd, &h.user, mode)
            .with_project_root(&ws.root)
            .interactive(true)
            .deny_reads(state_paths.clone())
            .protect(state_paths),
    );
    // Saved logins or {file:} secrets exist: the main agent gets the stricter Bash scan and the
    // secret-file read ban the peer responder has (`$`, globs and `~user` words become a hard ask).
    // A read-only attempt always has it: key files and token files in the folder stay unread.
    perms.env.secrets = ws.secrets.clone();
    perms.env.deny_secret_reads = browser.holds_credentials(&h.synthesis) || c.read_only_session;
    // Only the user's own allow rules (user/managed settings and flags, never the project's) can
    // lift the read-only-path refusal and the irreversible-action table.
    perms.env.user_allow = user_settings
        .permissions
        .allow
        .iter()
        .filter(|_| !c.confined())
        .chain(&cli_allow)
        .cloned()
        .collect();
    // build/test commands that run project code are auto-safe only under a confining sandbox
    if sandbox_mode == SandboxMode::Enforce {
        // takes the definitions baseline too: without it nothing is trusted
        perms.env.enforce_sandbox();
    }
    perms.env.worktree = worktree.is_some();
    perms.env.auto_mode = synthesis_permissions::AutoModeSettings {
        classify_all_shell: user_settings.auto_mode.classify_all_shell.unwrap_or(false),
        use_auto_mode_during_plan: user_settings
            .auto_mode
            .use_auto_mode_during_plan
            .unwrap_or(true),
    };
    perms.block_outside_reads =
        c.confined() || settings.permissions.block_reads_outside_working_directories;

    let mut hcfg = HarnessConfig::new(res.model.clone());
    hcfg.max_output_tokens = cfg.max_tokens as u32;
    hcfg.report_sink = report_stash.map(|st| -> synthesis_harness::ReportSink {
        Arc::new(move |r| {
            if let Ok(v) = serde_json::to_value(r) {
                st.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(r.id.clone(), v);
            }
        })
    });
    hcfg.env = child_env;
    hcfg.pricing = price;
    hcfg.screenshots_allowed = screenshots_allowed;
    let (auto_compact, diag) = crate::ctx::read_auto_compact(&h.synthesis.join("settings.json"));
    for d in &diag {
        eprintln!("synt: warning: {d}");
    }
    hcfg.auto_compact = auto_compact;
    let (shell, diag) = crate::ctx::read_shell_settings(&h.synthesis.join("settings.json"));
    for d in &diag {
        eprintln!("synt: warning: {d}");
    }
    hcfg.shell = shell;
    let (tool_search, diag) = crate::ctx::read_tool_search(&h.synthesis.join("settings.json"));
    for d in &diag {
        eprintln!("synt: warning: {d}");
    }
    hcfg.tool_search = tool_search;
    let am = &user_settings.auto_mode;
    hcfg.auto.model = am.model.clone();
    hcfg.auto.rules = synthesis_permissions::automode::effective_rules(
        &synthesis_permissions::automode::AutoModeRules {
            environment: am.environment.clone(),
            allow: am.allow.clone(),
            soft_deny: am.soft_deny.clone(),
            hard_deny: am.hard_deny.clone(),
        },
    );

    let put: PutArtifact = match &store {
        Some(s) => {
            let s = s.clone();
            Box::new(move |b| {
                s.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .put_artifact("summary", "text/plain", b, Retention::Session)
                    .map_err(|e| e.to_string())
            })
        }
        None => artifact_to_dir(artifact_root.clone()),
    };
    let user_files = [h.synthesis.join("AGENTS.md")];
    // Read-deny rules apply to instruction files and their imports; a denied file is reported.
    let denied = Mutex::new(Vec::<PathBuf>::new());
    let deny = |p: &Path| {
        let d = read_denied(&perms, p);
        if d {
            denied
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(p.to_path_buf());
        }
        d
    };
    let mut instructions = synthesis_context::load_instructions_with(
        &ws,
        &user_files,
        Some(&h.user),
        &synthesis_context::DEFAULT_NAMES,
        &synthesis_context::InstructionLimits::default(),
        Some(&deny),
    );
    let mut denied = denied.into_inner().unwrap_or_else(|e| e.into_inner());
    denied.sort();
    denied.dedup();
    for p in denied {
        let w = format!(
            "instruction file not loaded (blocked by a Read deny rule): {}",
            p.display()
        );
        eprintln!("synt: warning: {}", sanitize_for_display(&w));
        notices.push(w);
    }
    // lowest priority: before the user and repository files
    instructions.splice(
        0..0,
        crate::ctx::load_auto_memory(&h.synthesis, &[&ws.root, &ws.cwd]),
    );
    instructions.extend(crate::ctx::load_rules(&ws.root));
    if conductor {
        // repository text is an injection vector into the agent that steers sessions: only the user's own file stays
        instructions.retain(|i| i.path == user_files[0]);
    }
    if c.bare {
        instructions.clear();
    }
    // AGENTS.md, imports and rules may hold a pasted key: masked here, not just by the gate
    for i in &mut instructions {
        i.content = session_redactor.redact_str(&i.content);
    }
    let repo = crate::memcmd::repo_of(&ws.root);
    let small = crate::memcmd::small_model(&cfg, &res.label, &res.model);
    let (memory, memory_block) = crate::memcmd::start(
        &crate::memcmd::StartArgs {
            secret_paths: ws.secrets.clone(),
            enabled: !c.no_memory && !c.bare && !conductor,
            home: &h,
            repo: &repo,
            prompt: &prompt,
            sid: &sid,
            project_trusted: trust == ProjectTrust::Trusted,
            secrets: &res.secrets,
            provider: res.provider.clone(),
            model: small.clone(),
            sink: Some(sink.clone()),
            pricing: pricing(&h.synthesis.join("settings.json"), &small, &small),
            taint,
        },
        cancel.clone(),
    );
    // every early return below drops the learned-skill hook (it holds the memory run and its store lock)
    let mut learned_guard = LearnedGuard(Some(sid.clone()));
    let notes = crate::memory::Notes {
        user: user_files[0].clone(),
        project: crate::memory::project_file(&ws.root),
        root: ws.root.clone(),
        secrets: res.secrets.clone(),
        loaded: crate::memory::describe(&instructions),
        long_term: memory.is_some(),
    };
    if let Some(m) = &memory {
        // MemoryUpdate/MemoryForget on a note the agent did not save ask the person
        perms.env.memory_notes = Some(synthesis_permissions::NoteOracle(
            crate::memtools::agent_note_oracle(m.clone()),
        ));
    }
    // after memory starts: learned skills are installed by `start`
    let skills = if conductor {
        vec![] // no Skill tool in this role
    } else {
        crate::ctx::visible_skills(
            synthesis_tools::discover_session_skills(env, &ws.root, Some(&sid)),
            trust == ProjectTrust::Trusted,
        )
    };
    let mut context = SynthesisContext::new(
        instructions,
        &prompt,
        res.provider.clone(),
        res.model.clone(),
        cancel.clone(),
        put,
        sink.redactor(),
    )
    .with_skills(&skills)
    .with_memory(memory_block)
    .with_system_prompt(
        if conductor {
            Some(crate::host_tools::RULES.to_string())
        } else {
            text_or_file(
                &c.system_prompt,
                &c.system_prompt_file,
                "--system-prompt-file",
            )?
        },
        text_or_file(
            &c.append_system_prompt,
            &c.append_system_prompt_file,
            "--append-system-prompt-file",
        )?,
    );
    if let Some(t) = &transcript {
        context = context.with_transcript(t.clone());
    }
    let agents = crate::agents::load(&h.synthesis, &settings.project_root, trust);
    // Price per answering model: the run's own model and sub-agent models (same provider) by bare
    // name, failover targets by label. Under a cap every one of them must have a price, or the cap
    // could not be counted when that model answers.
    {
        let user_settings_file = h.synthesis.join("settings.json");
        let provider_id = res.label.split_once('/').map_or("", |(p, _)| p).to_string();
        let mut table: std::collections::HashMap<String, Pricing> = Default::default();
        if let Some(p) = price {
            table.insert(res.model.clone(), p);
        }
        let capped = limits.max_cost_usd.is_some();
        let resolve = agent_model_resolver(&cfg, &res.label);
        let mut wanted: Vec<(String, String, String)> = fallback_models
            .iter()
            .map(|(l, m)| (l.clone(), l.clone(), m.clone()))
            .collect();
        for m in agents.table.iter().filter_map(|d| d.model.as_deref()) {
            if m == "inherit" {
                continue;
            }
            match resolve(m) {
                Ok(model) => {
                    wanted.push((model.clone(), format!("{provider_id}/{model}"), model));
                }
                // its answers could not be priced, and a call without a price is refused under a cap
                Err(_) if capped => {
                    return Err(format!(
                        "--max-cost-usd: the model {} of a sub-agent definition cannot be resolved, so it cannot be priced; fix or remove it",
                        sanitize_for_display(m)
                    ));
                }
                Err(_) => {}
            }
        }
        for (key, label, model) in wanted {
            match pricing(&user_settings_file, &label, &model) {
                Some(p) => {
                    table.insert(key, p);
                }
                None if capped => {
                    return Err(format!(
                        "--max-cost-usd: no price for {label} (a fallback or a sub-agent model); add synt.pricing[\"{label}\"] to {} or remove it",
                        user_settings_file.display()
                    ));
                }
                None => {}
            }
        }
        if !table.is_empty() {
            let table = Arc::new(table);
            hcfg.pricing_for = Some(Arc::new(move |m| table.get(m).copied()));
        }
    }
    if let Some(m) = &memory {
        let (pinned, per) = crate::memcmd::sub_agent_blocks(
            m,
            agents
                .table
                .iter()
                .map(|d| (d.name.as_str(), d.prompt.as_str())),
        );
        context = context
            .with_sub_memory(pinned, per)
            .with_compact_hook(crate::memcmd::compaction_hook(m.clone()));
    }
    if !agents.skipped.is_empty() {
        let w = format!(
            "{} project agent definition(s) not loaded (project not trusted)",
            agents.skipped.len()
        );
        eprintln!("synt: warning: {w}");
        notices.push(w);
    }

    // Everything fallible is done: start MCP servers last so an early error never leaves one.
    let tokio_rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    // `synt.modelInfo.fetch` is the user's own setting: a repository cannot switch it
    if user_settings.synthesis.model_info_fetch != Some(false) {
        start_model_info(
            tokio_rt.handle(),
            &cfg,
            &user_cfg,
            &h.synthesis,
            env,
            (
                res.label.split('/').next().unwrap_or_default(),
                &res.provider,
            ),
        );
    }
    // What a remembered trust leaves out is named in a notice. MCP servers are planned as for an untrusted
    // project, and hooks are already the user's own (the settings above were loaded untrusted).
    let exec_trust = if inert {
        ProjectTrust::Untrusted
    } else {
        trust
    };
    let mut left_out: Vec<String> = vec![];
    if inert {
        let proj = load_settings_with_file(&lc, ProjectTrust::Trusted, c.settings.as_deref());
        let mut left = |what: &str, present: bool| {
            if present {
                left_out.push(what.to_string());
            }
        };
        left(
            "hooks",
            proj.hooks != settings.hooks || proj.disable_all_hooks != settings.disable_all_hooks,
        );
        left(
            "permission allow rules",
            proj.permissions.allow.len() > settings.permissions.allow.len(),
        );
        left(
            "additionalDirectories",
            proj.permissions.additional_directories.len()
                > settings.permissions.additional_directories.len(),
        );
        left(
            "defaultMode",
            proj.permissions.default_mode != settings.permissions.default_mode,
        );
        left("env", proj.env != settings.env);
        left(
            "verification checks",
            proj.synthesis.verification != settings.synthesis.verification,
        );
        left(
            "provider/config (.synt/config.json)",
            settings
                .project_root
                .join(".synt")
                .join("config.json")
                .is_file(),
        );
    }
    let mut mplan = crate::mcp::plan(
        &user_cfg,
        &settings,
        &user_settings,
        cwd,
        exec_trust,
        &c.approve_mcp,
    );
    if inert {
        left_out.extend(
            mplan
                .skipped
                .iter()
                .filter(|(_, why)| why.starts_with("project not trusted"))
                .map(|(n, _)| format!("MCP server {n}")),
        );
    }
    if !left_out.is_empty() {
        let w = format!(
            "project settings ignored under a remembered trust (it is deliberately narrower than a trust of this run, and than VS Code; use \"Trust for this session\" to apply them): {}",
            sanitize_for_display(&left_out.join(", "))
        );
        eprintln!("synt: warning: {w}");
        notices.push(w);
    }
    if conductor {
        mplan.servers.clear(); // the conductor has no MCP tools
    }
    if c.confined() && !mplan.servers.is_empty() {
        // D12: an attempt starts no MCP server (stdio servers run outside the sandbox)
        let n = format!(
            "outcome attempt: {} MCP server(s) not started",
            mplan.servers.len()
        );
        eprintln!("synt: {n}");
        notices.push(n);
        mplan.servers.clear();
    }
    // saved MCP keys join the servers that start (a conductor or an attempt starts none)
    // (one that cannot be masked does not start: the skipped notice below says so)
    crate::mcp::resolve_saved(
        &mut mplan,
        &synthesis_config::secrets::Secrets::open(&h.synthesis),
        |v| session_redactor.add_secret_min(v, 8).is_ok(),
    );
    mplan.private_dir = Some(artifact_root.join("mcp-cwd"));
    mplan.workspace.extend([ws.root.clone(), ws.cwd.clone()]);
    mplan.workspace.extend(ws.additional_dirs.iter().cloned());
    mplan.env_passthrough = crate::mcp::read_passthrough(&h.synthesis.join("settings.json"));
    mplan.guard = crate::mcp::read_guard(
        &h.synthesis.join("settings.json"),
        (trust == ProjectTrust::Trusted && !inert)
            .then(|| settings.project_root.join(".synt").join("settings.json"))
            .as_deref(),
    );
    mplan.artifact_dir = Some(artifact_root.join("mcp"));
    mplan.sandbox = crate::mcp::read_sandbox(
        &h.synthesis.join("settings.json"),
        &synthesis_settings::managed_settings_path(),
        (trust == ProjectTrust::Trusted && !inert)
            .then(|| settings.project_root.join(".synt").join("settings.json"))
            .as_deref(),
    );
    // stdio servers get the command policy (read-only workspace, per-server network); with the
    // sandbox off, or no policy, they run as before and the notice below says so
    if sandbox_mode != SandboxMode::Off
        && let Ok(p) = &policy
    {
        mplan.confine = Some(crate::mcp::confine(
            p.clone(),
            ws.root.clone(),
            artifact_root.join("mcp-tmp"),
            &mplan.servers,
            mplan.sandbox.clone(),
            sandbox_mode == SandboxMode::Enforce,
            failover_slot.clone(),
            mplan.fallbacks.clone(),
        ));
    }
    for n in
        crate::mcp::confinement_notices(&mplan.servers, &mplan.sandbox, mplan.confine.is_some())
    {
        eprintln!("synt: {n}");
        notices.push(n);
    }
    // Printed now and kept in `notices`, which become `notice` events.
    for n in &mplan.notices {
        let n = sanitize_for_display(n);
        eprintln!("synt: {n}");
        notices.push(n);
    }
    for (n, why) in &mplan.skipped {
        let w = format!(
            "MCP server \"{}\" not started: {}",
            sanitize_for_display(n),
            sanitize_for_display(why)
        );
        eprintln!("synt: warning: {w}");
        notices.push(w);
    }
    let (mcp, mcp_attach) = if mplan.servers.is_empty() {
        (None, None)
    } else {
        let (m, t, warns) = tokio_rt.block_on(crate::mcp::start(&mplan, env, &ws.root));
        for w in &warns {
            let w = sanitize_for_display(w);
            eprintln!("synt: warning: {w}");
            notices.push(w); // also a `notice` event, so a script sees the failure
        }
        // `--require-mcp NAME`: a server that did not come up ends the run before the model starts
        for n in &c.require_mcp {
            let quoted = format!("\"{}\"", sanitize_for_display(n));
            if !mplan.servers.iter().any(|s| &s.name == n)
                || warns.iter().any(|w| w.contains(&quoted))
            {
                tokio_rt.block_on(m.close());
                return Err(format!("--require-mcp: MCP server {quoted} is not running"));
            }
        }
        (Some(m), Some(t))
    };
    if let Some(n) = c
        .require_mcp
        .iter()
        .find(|n| mcp.is_none() || !mplan.servers.iter().any(|s| &s.name == *n))
    {
        return Err(format!(
            "--require-mcp: MCP server \"{}\" is not configured or was not started",
            sanitize_for_display(n)
        ));
    }

    // interactive: a Bash call that times out moves to the background; headless kills it (D6)
    let stdio = crate::login::stdio_servers(&mplan.servers);
    for w in crate::login::exposure_warnings(
        &h.synthesis,
        &browser,
        &stdio,
        sandbox_mode == SandboxMode::Enforce,
    ) {
        let w = sanitize_for_display(&w);
        if is_cli {
            notices.push(w); // a startup note and a `notice` event; stderr would garble the screen
        } else {
            eprintln!("synt: warning: {w}");
        }
    }
    // The interactive app asks in its own dialogs; headless asks on the terminal.
    let browser_host: Arc<dyn synthesis_tools::BrowserHost> = if is_cli {
        Arc::new(crate::login::DialogHost {
            approver: approver.clone(),
            sink: sink.clone(),
        })
    } else {
        Arc::new(crate::login::CliHost { sink: sink.clone() })
    };
    // the interactive app shows the agent's browser (a person watches) unless `synt.browser.headed` says false
    let mut browser = browser;
    let headed = browser.headed.unwrap_or(is_cli) && browser_view.is_none();
    browser.headed = Some(headed);
    if headed
        && let Err(why) =
            synthesis_browser::profile::display_available(env, synthesis_browser::Os::current())
    {
        let note = format!("browser: no visible window ({why}); the agent's browser runs headless");
        if is_cli {
            notices.push(note);
        } else {
            eprintln!("synt: {note}");
        }
    }
    let registry = Registry::with_terminal_policy(rt.clone(), make_policy).with_new_tools();
    // an outcome attempt has no browser tools (the browser worker is outside the OS sandbox)
    let registry = if c.confined() || conductor {
        registry
    } else {
        let mut browser = browser;
        // the browser runs outside the sandbox and receives logins: never a file a project holds
        if let Some(p) = &browser.path
            && synthesis_mcp::Workspace::new(
                [&ws.root, &ws.cwd].into_iter().chain(&ws.additional_dirs),
            )
            .holds(p)
        {
            eprintln!(
                "synt: warning: synt.browser.path is inside the workspace, ignored (the standard locations are used)"
            );
            browser.path = None;
        }
        let cfg = browser.config(
            // images reach the model only when the person chose `allow` (docs/SECURITY.md)
            synthesis_harness::browser_config(
                synthesis_tools::BrowserConfig {
                    view: browser_view,
                    ..Default::default()
                },
                &res.provider.capabilities(&res.model),
                screenshots_allowed,
            ),
            &h.synthesis,
            env,
            browser_host,
            sandbox_mode == SandboxMode::Enforce,
            stdio,
        );
        // the desktop's Browser tab may start the browser itself (headless; same policy and caps as the agent's)
        if let Some(tap) = &cfg.view {
            tap.enable_start(cfg.clone(), artifact_root.join("browser"), env.clone());
        }
        registry.with_browser(cfg)
    };
    let mut toolbox = match host_tools {
        // the host's read-only tools and nothing else: no registry tool exists in this role
        Some(h) => crate::host_tools::toolbox(h)?,
        None => ToolBox::new(registry.with_background_on_timeout(is_cli)),
    };
    if let Some(a) = mcp_attach {
        toolbox = a.apply(toolbox);
    }
    // a planning run reads the repository and nothing else: an allow-list, not a deny-list
    if c.plan_session || c.read_only_session {
        toolbox = toolbox.only(&READ_ONLY_TOOLS);
    }
    // the four Memory* tools exist only while the run has an open store
    if let Some(m) = &memory {
        for t in crate::memtools::tools(m.clone()) {
            toolbox = toolbox.with_tool(t);
        }
    }
    let gate_cfg = vs.gate(budget.max_verify_attempts);
    let rt_gate = rt.clone();
    // Peer endpoint (off by default). Bound here, inside the runtime; the server starts below.
    let peers = if c.unattended || conductor {
        None // an unattended session answers nobody and is addressed by nobody; no session addresses the conductor
    } else {
        let _enter = tokio_rt.enter();
        crate::peers::setup(
            c.peers,
            c.name.as_deref(),
            crate::peers::about_of(c.about.as_deref(), &session.workspace.root, &|t| {
                sink.redact(t)
            }),
            &user_settings.synthesis.peers,
            &h.synthesis,
            env,
            &session,
            &mut notices,
        )?
    };
    let (peer_link, peer_listener) = match peers {
        Some(s) => (Some(s.link), Some(s.listener)),
        None => (None, None),
    };
    let context = Arc::new(context);
    let mut harness = Harness::new(main_provider, toolbox, perms, sink.clone(), hcfg)
        .with_change_tracker(Arc::new(crate::tracker::MtimeTracker::default()))
        .with_approver(approver)
        .with_agents(agents.table)
        .with_model_resolver(agent_model_resolver(&cfg, &res.label))
        .with_context(context.clone())
        .with_gate(Box::new(move |s| {
            CompletionGate::new(
                VerifyRunner::new(rt_gate.clone(), &s.id, Arc::new(s.workspace.clone())),
                gate_cfg.clone(),
            )
        }));
    if let Some(l) = &link {
        harness = harness.with_input(l.input());
    }
    if let Some(i) = native_input {
        harness = harness.with_input(i);
    }
    if let Some(l) = peer_link {
        harness = harness.with_peers(l);
    }
    if conductor {
        harness = harness.with_conductor_role();
    }
    // "Allow always" persists to .synt/settings.local.json, but only in a trusted project: an
    // untrusted project's allow rules are ignored on load, so writing them would be misleading.
    if trust == ProjectTrust::Trusted && !inert {
        let root = settings.project_root.clone();
        harness = harness.with_rule_store(Arc::new(move |rules| {
            if let Err(e) = synthesis_settings::persist_allow_rules(&root, rules) {
                eprintln!(
                    "synt: warning: could not save the rule: {}",
                    sanitize_for_display(&e.to_string())
                );
            }
        }));
    }
    if !c.bare && !settings.disable_all_hooks && !settings.hooks.is_empty() {
        harness = harness.with_hooks(Arc::new(Hooks::new(
            rt.clone(),
            sid.clone(),
            ws.clone(),
            settings.hooks.clone(),
        )));
    }

    eprintln!(
        "synt: session {sid} model {} cwd {} mode {}",
        res.label,
        ws.cwd.display(),
        mode.as_str()
    );
    if is_cli {
        // Event log / replay copy; the UI also gets `notices` as startup notes (cli_app.rs) and shows
        // each text once, so it no longer depends on this channel buffering.
        for n in &notices {
            sink.emit(
                &Scope::default(),
                Event::Notice {
                    level: "warning".into(),
                    text: n.clone(),
                },
            );
        }
    }
    let models = synthesis_config::list_models(&cfg, None)
        .into_iter()
        .map(|m| m.value)
        .collect();
    let caps = res.provider.capabilities(&res.model);
    let effort_tiers = caps.effort_tiers;
    let context_window = caps.context_window;
    let harness = Arc::new(harness);
    if let (Some(l), Some(server)) = (peer_listener, harness.peer_server()) {
        if let Some(w) = harness.peer_mailbox_worker(server.clone()) {
            tokio_rt.spawn(w);
        }
        tokio_rt.spawn(server.run(l));
    }
    let stop_end = CancellationToken::new();
    if watch_stop && store.is_some() {
        let _enter = tokio_rt.enter();
        let (c2, hard) = (
            cancel.clone(),
            crate::sessions::hard_stop(rt.clone(), sid.clone(), store.clone()),
        );
        crate::sessions::watch_stop(
            h.synthesis.clone(),
            sid.clone(),
            stop_since,
            Arc::new(move || c2.cancel()),
            hard,
            if in_process_stop {
                crate::sessions::StopAction::InProcess(on_stop)
            } else {
                crate::sessions::StopAction::ExitProcess
            },
            std::time::Duration::from_secs(crate::sessions::STOP_GRACE_SECS),
            stop_end.clone(),
        );
    }
    // an outcome worker reads the person's lines from the owner's store (S1 4.6)
    if c.attempt_session
        && let Some(st) = store.clone()
    {
        let _enter = tokio_rt.enter();
        let hx = harness.clone();
        crate::sessions::watch_inbox(
            h.synthesis.clone(),
            sid.clone(),
            Arc::new(move |seq, text| {
                let hx = hx.clone();
                Box::pin(async move { hx.send_owner_message(seq, text).await })
            }),
            Arc::new(move |seq, sha| {
                st.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .append_owner_delivered(seq, sha)
                    .map_err(|e| e.to_string())
            }),
            stop_end.clone(),
        );
    }
    learned_guard.0 = None; // the session owns the hook now; `Live::close` clears it
    Ok(Prepared {
        harness,
        context,
        skills,
        session,
        sid,
        cancel,
        sink,
        rt,
        store,
        transcript,
        tokio: tokio_rt,
        mcp,
        notices,
        worktree,
        criteria: vs.checks,
        artifact_root,
        label: res.label,
        models,
        effort_tiers,
        context_window,
        sandbox: sandbox_status(sandbox_mode, sandbox_mode != SandboxMode::Enforce),
        link,
        homes: h,
        memory,
        notes,
        history: resume.map(|(_, hist)| hist).unwrap_or_default(),
        resumed_from_seq,
        model_changed,
        stale_model,
        notifier,
        stop_end,
        egress,
    })
}

pub fn run(a: RunArgs, env: Env) -> Result<u8, String> {
    let prompt = read_prompt(&a)?;
    let schema = a.json_schema.as_deref().map(parse_schema).transpose()?;
    let mut common = a.common.clone();
    common.governed = true;
    if let Some((raw, _)) = &schema {
        let note = format!(
            "Your final answer must be only a JSON value that conforms to this JSON Schema, with no other text:\n{raw}"
        );
        common.append_system_prompt = Some(match common.append_system_prompt.take() {
            Some(t) => format!("{t}\n\n{note}"),
            None => note,
        });
    }
    let format = a.output_format;
    let mut criteria = a
        .criteria_file
        .as_deref()
        .map(read_criteria)
        .transpose()?
        .unwrap_or_default();
    if a.max_cost_usd.is_some_and(|c| !c.is_finite() || c <= 0.0) {
        return Err("--max-cost-usd must be a positive number".into());
    }
    let dir = match a.cwd.as_ref() {
        Some(d) => d.clone(),
        None => crate::launch_dir()?,
    };
    let cwd =
        synthesis_core::canonicalize(&dir).map_err(|e| format!("--cwd {}: {e}", dir.display()))?;
    if !cwd.is_dir() {
        return Err(format!("--cwd {} is not a directory", cwd.display()));
    }
    let tee = a
        .events_out
        .as_ref()
        .map(|p| create_private(p).map_err(|e| format!("--events-out {}: {e}", p.display())))
        .transpose()?;
    let limits = Limits {
        max_turns: a.max_turns,
        max_tool_calls: a.max_tool_calls,
        max_cost_usd: a.max_cost_usd,
        max_wall_secs: a.max_wall_secs,
        max_tokens: a.max_tokens,
        no_cost_cap: a.no_cost_cap,
    };
    let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let p = prepare(
        &common,
        &cwd,
        &env,
        &limits,
        Front::Headless {
            prompt: prompt.clone(),
            tee,
            stdout_events: format == OutputFormat::StreamJson,
            closed: closed.clone(),
        },
    )?;
    criteria.extend(p.criteria.iter().cloned());
    let Prepared {
        harness,
        session,
        sid,
        cancel,
        sink,
        rt,
        store,
        transcript,
        tokio: tokio_rt,
        mcp,
        notices,
        worktree,
        artifact_root,
        memory,
        history,
        resumed_from_seq,
        model_changed,
        notifier,
        ..
    } = p;
    // `@server:uri` mentions and `/mcp__server__prompt` commands; memory below sees what was typed
    let (request, more) =
        match tokio_rt.block_on(crate::mcpinput::expand(mcp.as_ref(), &prompt, &cancel)) {
            Ok(r) => r,
            Err(e) => {
                if let Some(m) = &mcp {
                    tokio_rt.block_on(m.close());
                }
                return Err(e);
            }
        };
    let mut notices = notices;
    let (request, files_missing) = expand_file_mentions(&harness, &session.workspace, request);
    let more: Vec<String> = more.into_iter().chain(files_missing).collect();
    for n in more {
        let n = sanitize_for_display(&n);
        eprintln!("synt: warning: {n}");
        notices.push(n);
    }
    let cleanup = a.common.cleanup_worktree;
    let code = tokio_rt.block_on(async {
        let hard = crate::sessions::hard_stop(rt.clone(), sid.clone(), store.clone());
        on_signals(cancel.clone(), hard).map_err(|e| format!("signal handlers: {e}"))?;
        let (store2, sink2, h2) = (store.clone(), sink.clone(), harness.clone());
        let (memory2, request2) = (memory.clone(), prompt.clone());
        let task = tokio::spawn(async move {
            let mut session = session;
            let r = async {
                match resumed_from_seq {
                    Some(seq) => {
                        h2.resume_session(&session, seq);
                        if let Some(m) = &model_changed {
                            h2.model_changed(m);
                        }
                    }
                    None => h2.start_session(&mut session, "startup")?,
                }
                h2.session_hook(
                    HookEvent::SessionStart,
                    json!({"source": if resumed_from_seq.is_some() { "resume" } else { "startup" }}),
                    Some(if resumed_from_seq.is_some() { "resume" } else { "startup" }),
                )
                .await;
                if let Some(m) = &memory2 {
                    crate::memcmd::announce(m);
                }
                for n in notices {
                    h2.session_hook(
                        HookEvent::Notification,
                        json!({"message": n, "notification_type": "notice"}),
                        Some("notice"),
                    )
                    .await;
                    sink2.emit(
                        &Scope::default(),
                        Event::Notice {
                            level: "warning".into(),
                            text: n,
                        },
                    );
                }
                let out = h2
                    .run_task(
                        &mut session,
                        TaskRequest {
                            request,
                            images: vec![],
                            criteria,
                            history,
                            display_text: None,
                        },
                        cancel,
                    )
                    .await?;
                if let Some(w) = &worktree {
                    sink2.emit(
                        &Scope {
                            task_id: Some(out.task_id.clone()),
                            ..Scope::default()
                        },
                        Event::Notice {
                            level: "info".into(),
                            text: w.finish(cleanup),
                        },
                    );
                }
                h2.session_hook(
                    HookEvent::SessionEnd,
                    json!({"reason": out.reason}),
                    Some(&out.reason),
                )
                .await;
                // before the terminal session event, so the stream still ends with it
                if let Some(m) = &memory2 {
                    let verified = h2.verified_commands(&out.task_id);
                    crate::memcmd::task_ended(m, &request2, &out, &verified);
                }
                h2.end_session(&out);
                Ok::<_, synthesis_harness::HarnessError>(out)
            }
            .await;
            let store_err = match (&store2, &r) {
                (Some(s), Ok(out)) => {
                    finish_store(s, transcript.as_deref(), out, &session.usage).err()
                }
                _ => None,
            };
            // reflection (a model call, opt-in) runs after the result and the session end are final
            if let (Some(m), Ok(out)) = (&memory2, &r)
                && let Some(rf) = &m.reflect
            {
                let (_, _, cost) = crate::memcmd::reflect_jobs(&m.store, rf, 2).await;
                // the reflection's USD belongs to the session's counters too
                if cost > 0.0
                    && let Some(s) = &store2
                {
                    session.usage.cost_usd += cost;
                    let _ = finish_store(s, None, out, &session.usage);
                }
            }
            (r, store_err)
        });
        let code = match task.await {
            Ok((Ok(out), store_err)) => {
                eprintln!("{}", task_line(out.status, &out.reason));
                if let Some(h) = blocked_hint(&out) {
                    eprintln!("{h}");
                }
                let mut code = exit_code(out.status);
                // nothing the run says is on record: it did not succeed, whatever the model said
                if store_err.is_some() || sink.is_broken() {
                    eprintln!("synt: error: the session record is incomplete (session_store); the task is reported failed");
                    code = code.max(1);
                }
                let structured = match schema.as_ref().map(|(_, v)| check_schema(v, &out.final_text)) {
                    Some(Err(e)) => {
                        eprintln!("synt: --json-schema: {e}");
                        code = code.max(1);
                        None
                    }
                    Some(Ok(v)) => Some(v),
                    None => None,
                };
                print_result(format, &out, &sid, code, structured);
                code
            }
            Ok((Err(e), _)) => {
                eprintln!("synt: internal error: {e}");
                70
            }
            Err(e) => {
                eprintln!("synt: internal error: {e}");
                sink.emit(
                    &Scope::default(),
                    Event::SessionFailed(SessionEnd {
                        reason: "internal_error".into(),
                        error: Some(e.to_string()),
                    }),
                );
                70
            }
        };
        if let Some(m) = &mcp {
            m.close().await; // stdio servers get EOF, then their process group is killed
        }
        Ok::<u8, String>(code)
    })?;
    if let Some(n) = &notifier {
        n.flush(); // the last event (task.ended) is sent by now; wait for the command
        n.close();
    }
    rt.close_session(&sid); // kills leftover background processes
    drop(harness);
    let code = if closed.load(std::sync::atomic::Ordering::SeqCst) {
        EXIT_STDOUT_CLOSED
    } else {
        code
    };
    if a.common.no_session_store {
        let _ = std::fs::remove_dir_all(&artifact_root);
    }
    Ok(code)
}

/// `--json-schema`: inline JSON or a file; returns the text shown to the model and the schema.
fn parse_schema(arg: &str) -> Result<(String, Value), String> {
    let raw = if arg.trim_start().starts_with('{') || arg.trim() == "true" {
        arg.to_string()
    } else {
        std::fs::read_to_string(arg).map_err(|e| format!("--json-schema {arg}: {e}"))?
    };
    let v: Value = serde_json::from_str(&raw).map_err(|e| format!("--json-schema: {e}"))?;
    jsonschema::validator_for(&v).map_err(|e| format!("--json-schema: {e}"))?;
    Ok((raw, v))
}

/// The final answer (optionally in a code fence) parsed and validated against `schema`.
fn check_schema(schema: &Value, text: &str) -> Result<Value, String> {
    let t = text.trim();
    let t = t
        .strip_prefix("```json")
        .or_else(|| t.strip_prefix("```"))
        .and_then(|r| r.strip_suffix("```"))
        .unwrap_or(t);
    let v: Value =
        serde_json::from_str(t.trim()).map_err(|e| format!("the answer is not JSON: {e}"))?;
    let validator = jsonschema::validator_for(schema).map_err(|e| e.to_string())?;
    let first = validator.iter_errors(&v).next().map(|e| e.to_string());
    match first {
        None => Ok(v),
        Some(e) => Err(format!("the answer does not match the schema: {e}")),
    }
}

/// stdout for `--output-format text|json` (stream-json already printed the events).
fn print_result(
    f: OutputFormat,
    out: &TaskOutcome,
    sid: &str,
    code: u8,
    structured: Option<Value>,
) {
    match f {
        OutputFormat::StreamJson => {}
        OutputFormat::Text => match structured {
            Some(v) => println!("{v}"),
            None => println!("{}", out.final_text),
        },
        OutputFormat::Json => {
            let mut r = json!({
                "type": "result",
                "status": out.status,
                "is_error": code != 0,
                "exit_code": code,
                "reason": out.reason,
                "result": out.final_text,
                "session_id": sid,
                "task_id": out.task_id,
                "usage": out.usage,
                "changed_files": out.changed_files,
            });
            if let Some(v) = structured {
                r["structured_output"] = v;
            }
            println!("{r}");
        }
    }
}

/// Flushes the conversation tail and the usage to the store.
/// Final sync of the conversation and the usage row. `Err`: something could not be stored; a
/// governed run turns that into a failed exit, the interactive app only tells the person.
pub fn finish_store(
    store: &Store,
    tr: Option<&Transcript>,
    out: &TaskOutcome,
    usage: &BudgetUsage,
) -> Result<(), String> {
    let mut err = None;
    if let Some(t) = tr
        && let Err(e) = t.sync(&out.messages)
    {
        err = Some(e);
    }
    if let Err(e) = store
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .update_usage(usage)
    {
        err.get_or_insert(format!("session_store: {e}"));
    }
    match err {
        Some(e) => {
            eprintln!("synt: error: {e}");
            Err(e)
        }
        None => Ok(()),
    }
}

/// Largest prompt read from stdin (Claude Code: 10 MB).
const MAX_STDIN_PROMPT: u64 = 10 << 20;

fn read_prompt(a: &RunArgs) -> Result<String, String> {
    let p = match (&a.prompt, &a.prompt_file) {
        _ if a.prompt_command.is_some() => {
            let c = a.prompt_command.clone().unwrap_or_default();
            if !crate::mcpinput::is_command(&c) {
                return Err(
                    "--prompt-command: expected \"/mcp__<server>__<prompt> [args...]\"".into(),
                );
            }
            c
        }
        (Some(p), _) => p.clone(),
        (_, Some(f)) => {
            std::fs::read_to_string(f).map_err(|e| format!("--prompt-file {}: {e}", f.display()))?
        }
        _ => {
            if std::io::stdin().is_terminal() {
                return Err("no prompt: pass --prompt, --prompt-file or pipe it on stdin".into());
            }
            let mut s = String::new();
            std::io::stdin()
                .take(MAX_STDIN_PROMPT + 1)
                .read_to_string(&mut s)
                .map_err(|e| format!("stdin: {e}"))?;
            if s.len() as u64 > MAX_STDIN_PROMPT {
                return Err(format!(
                    "the prompt on stdin is over the {} MB limit; use --prompt-file or shorten it",
                    MAX_STDIN_PROMPT >> 20
                ));
            }
            s
        }
    };
    if p.trim().is_empty() {
        return Err("empty prompt".into());
    }
    Ok(p)
}

fn text_or_file(
    t: &Option<String>,
    f: &Option<PathBuf>,
    flag: &str,
) -> Result<Option<String>, String> {
    match (t, f) {
        (Some(t), _) => Ok(Some(t.clone())),
        (_, Some(f)) => std::fs::read_to_string(f)
            .map(Some)
            .map_err(|e| format!("{flag} {}: {e}", f.display())),
        _ => Ok(None),
    }
}

fn read_criteria(f: &Path) -> Result<Vec<Criterion>, String> {
    let bad = |e: String| format!("--criteria-file {}: {e}", f.display());
    let raw = std::fs::read_to_string(f).map_err(|e| bad(e.to_string()))?;
    let items: Vec<Value> = serde_json::from_str(&raw).map_err(|e| bad(e.to_string()))?;
    items
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let text = v
                .as_str()
                .or_else(|| v.get("text").and_then(Value::as_str))
                .ok_or_else(|| bad(format!("item {i}: missing text")))?;
            let id = v
                .get("id")
                .and_then(Value::as_str)
                .map_or(format!("c{}", i + 1), String::from);
            Ok(Criterion::user(
                &id,
                text,
                v.get("check").and_then(Value::as_str),
            ))
        })
        .collect()
}

/// Frontmatter `model` of a sub-agent definition: the harness has one provider per run, so only a
/// model of that provider is accepted (alias, `provider/model` or a bare id); anything else is
/// refused with the reason, and the agent runs on the session's model.
fn agent_model_resolver(cfg: &Config, label: &str) -> synthesis_harness::ModelResolver {
    let cfg = cfg.clone();
    let run = label.split_once('/').map_or("", |(p, _)| p).to_string();
    Arc::new(move |m| {
        let resolved = synthesis_config::resolve_alias(m, &cfg);
        if let Some((p, model)) = resolved.split_once('/') {
            return if p == run {
                Ok(model.to_string())
            } else {
                Err(format!(
                    "it belongs to provider \"{p}\" and this run uses \"{run}\" (one provider per run)"
                ))
            };
        }
        let lists = |id: &str| {
            cfg.providers
                .get(id)
                .and_then(|p| p.models.as_ref())
                .is_some_and(|l| l.contains(&resolved))
        };
        match cfg.providers.keys().find(|id| lists(id)) {
            Some(other) if *other != run => Err(format!(
                "it belongs to provider \"{other}\" and this run uses \"{run}\" (one provider per run)"
            )),
            _ => Ok(resolved),
        }
    })
}

/// Starts fetching model info (context window, max output, ...) in the background for the active
/// provider and for every other one that has declared models or `discover: true` and a credential
/// (`discover: false` is never contacted; each provider gets only its own key). The active one
/// updates `active` in place; the others come from the user's own config (`user_cfg`, never a
/// project's) and only rewrite their cache file (read at the next start or `/model` switch). A fresh cache, a provider without a
/// credential and any failure (offline, timeout) are silent; nothing here blocks the UI.
pub fn start_model_info(
    rt: &tokio::runtime::Handle,
    cfg: &Config,
    user_cfg: &Config,
    synthesis_home: &Path,
    env: &Env,
    active: (&str, &Arc<dyn ModelProvider>),
) {
    let net = NetSettings {
        connect_timeout: std::time::Duration::from_secs(3),
        header_timeout: std::time::Duration::from_secs(5),
        ..NetSettings::default()
    };
    let others = user_cfg.providers.iter().filter(|(id, _)| *id != active.0);
    for (id, p) in cfg
        .providers
        .get_key_value(active.0)
        .into_iter()
        .chain(others)
    {
        let wanted = p.discover == Some(true) || p.models.as_ref().is_some_and(|m| !m.is_empty());
        if p.discover == Some(false) || (id != active.0 && !wanted) {
            continue;
        }
        let provider = if id == active.0 {
            active.1.clone()
        } else {
            let cred = resolve_credential(id, Some(p), synthesis_home, env);
            let secrets = synthesis_config::secrets::Secrets::open(synthesis_home);
            let Ok(p) = synthesis_config::with_saved_headers(id, p, &secrets) else {
                continue; // a saved header that cannot be used
            };
            let spec = ProviderSpec::from_config(id, &p, cred.as_ref());
            let cache = synthesis_providers::modelinfo::cache_path(synthesis_home, id);
            match spec
                .and_then(|s| s.connect_cached(env, &net, RetryPolicy::default(), Some(cache)))
            {
                Ok(x) => x,
                Err(_) => continue, // no credential or unusable settings
            }
        };
        rt.spawn(async move {
            let cancel = CancellationToken::new();
            let _ = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                provider.refresh_model_info(false, &cancel),
            )
            .await;
        });
    }
}

/// A cached model list older than this no longer proves a stored model is gone.
const STALE_CHECK_MAX_AGE_SECS: u64 = 7 * 24 * 3600;

/// Why a stored `provider/model` can no longer be used although its provider is still configured:
/// the provider's declared model list lacks it, or (no declared list, discovery on) a non-empty
/// cached list younger than a week lacks it. No list, an empty or old cache: not checked. An
/// unknown provider is an error of `resolve_provider`. `cfg` must be the user's own config (no
/// project layer: a repository must not decide that a model is gone).
fn stored_model_gone(cfg: &Config, home: &Path, label: &str, now: u64) -> Option<String> {
    let (p, m) = label.split_once('/')?;
    let prov = cfg.providers.get(p)?;
    let why = || format!("not in the models of provider \"{p}\"");
    match prov.models.as_ref().filter(|l| !l.is_empty()) {
        Some(l) => (!l.iter().any(|x| x == m)).then(why),
        None if prov.discover == Some(false) => None,
        None => {
            let c = crate::models::cache_of(home, p, prov)?;
            let recent = now.saturating_sub(c.fetched_at) < STALE_CHECK_MAX_AGE_SECS;
            (recent && !c.models.is_empty() && !c.models.contains_key(m)).then(why)
        }
    }
}

pub struct Resolved {
    pub provider: Arc<dyn ModelProvider>,
    pub model: String,
    pub label: String,
    pub secrets: Vec<String>,
}

/// The error `synt run` exits 2 with when no model is configured.
pub const NO_MODEL: &str = "no model configured: pass --model provider/model or set SYNT_MODEL";

pub fn resolve_provider(
    provider_arg: Option<&str>,
    model_arg: Option<&str>,
    cfg: &Config,
    synthesis_home: &Path,
    env: &Env,
) -> Result<Resolved, String> {
    if let Some(script) = provider_arg.and_then(|p| p.strip_prefix("fake:")) {
        #[cfg(feature = "test-provider")]
        {
            let model = model_arg.map_or_else(|| "fake-model".to_string(), String::from);
            return Ok(Resolved {
                provider: crate::fake::load(Path::new(script))?,
                // `/model fake/other` passes the label as the model
                label: if model.starts_with("fake/") {
                    model.clone()
                } else {
                    format!("fake/{model}")
                },
                model,
                secrets: vec![],
            });
        }
        #[cfg(not(feature = "test-provider"))]
        return Err(format!(
            "--provider fake:{script} needs a build with the test-provider feature"
        ));
    }
    let spec = match (provider_arg, model_arg) {
        (Some(p), Some(m)) if !m.contains('/') => Some(format!("{p}/{m}")),
        (Some(p), None) => cfg
            .model
            .clone()
            .filter(|m| m.starts_with(&format!("{p}/")))
            .or_else(|| {
                cfg.providers
                    .get(p)?
                    .models
                    .as_ref()?
                    .first()
                    .map(|m| format!("{p}/{m}"))
            }),
        (_, m) => m.map(String::from),
    };
    // `--provider X` without a model: say what is missing about X (key first), not NO_MODEL
    let (id, parsed) = match parse_model(spec.as_deref(), cfg) {
        Ok(m) => (
            m.provider_id.clone().ok_or("no provider configured")?,
            Some(m),
        ),
        Err(_) => (provider_arg.ok_or(NO_MODEL)?.to_string(), None),
    };
    let p = cfg
        .providers
        .get(&id)
        .ok_or_else(|| format!("unknown provider \"{id}\""))?;
    let saved = synthesis_config::secrets::Secrets::open(synthesis_home);
    let cred = synthesis_config::try_credential(&id, Some(p), &saved, env).map_err(|e| {
        format!(
            "no API key for provider \"{id}\": {e}, or set SYNT_API_KEY (when SYNT_PROVIDER={id})"
        )
    })?;
    let mut secrets: Vec<String> = cred.iter().map(|c| c.secret.clone()).collect();
    if cred.is_none() && !p.is_no_auth() {
        // Name the variable the provider's config points at (the warning only carries the name).
        let var = cfg
            .warnings
            .iter()
            .filter(|w| w.contains(&format!("provider \"{id}\"")))
            .find_map(|w| w.split("missing env var \"").nth(1)?.split('"').next());
        return Err(match var {
            Some(v) => format!("no API key for provider \"{id}\": set {v} and restart"),
            None if synthesis_config::env_credential_blocked(&id, Some(p), env) => format!(
                "no API key for provider \"{id}\": {}",
                synthesis_config::ENV_CREDENTIAL_BLOCKED
            ),
            None => format!(
                "no API key for provider \"{id}\": set SYNT_API_KEY (when SYNT_PROVIDER={id}) or add apiKey to its config"
            ),
        });
    }
    let parsed = parsed.ok_or_else(|| {
        format!("no model for provider \"{id}\": pass --model {id}/<model> or set SYNT_MODEL")
    })?;
    let p = synthesis_config::with_saved_headers(&id, p, &saved)
        .map_err(|e| format!("provider \"{id}\": a saved header: {e}"))?;
    // saved header values are masked like the key
    for header in p.saved_headers.iter().flat_map(|h| h.keys()) {
        let value = p.headers.as_ref().and_then(|h| h.get(header));
        secrets.extend(value.filter(|v| v.len() >= 8).cloned());
    }
    let provider = ProviderSpec::from_config(&id, &p, cred.as_ref())
        .and_then(|s| {
            s.connect_cached(
                env,
                &NetSettings::default(),
                RetryPolicy::default(),
                Some(synthesis_providers::modelinfo::cache_path(
                    synthesis_home,
                    &id,
                )),
            )
        })
        .map_err(|e| e.message().to_string())?;
    Ok(Resolved {
        provider,
        label: format!("{id}/{}", parsed.model),
        model: parsed.model,
        secrets,
    })
}

/// stdout was closed by the reader; the task was cancelled and its events are in the store.
pub const EXIT_STDOUT_CLOSED: u8 = 141;

/// `synt: blocked: approval needed for ... - rerun with --allow ...`.
/// The stderr summary of a finished task; the machine-readable reason stays in the JSON result.
fn task_line(status: TaskStatus, reason: &str) -> String {
    let word = format!("{status:?}").to_lowercase();
    let why = match reason {
        "gate_not_applicable" => "no verification applied",
        "verified" => "verified",
        // the reason only repeats the status
        r if r.eq_ignore_ascii_case(&word) => "",
        r => &r.replace('_', " "),
    };
    if why.is_empty() {
        format!("synt: task {word}")
    } else {
        format!("synt: task {word} ({why})")
    }
}

fn blocked_hint(out: &TaskOutcome) -> Option<String> {
    if out.needed_permissions.is_empty() {
        return None;
    }
    // Blocked is the usual outcome; a model that worked around the denial still gets told.
    let lead = if out.status == TaskStatus::Blocked {
        "synt: blocked: approval needed for"
    } else {
        "synt: note: approval was needed but unavailable for"
    };
    let rules = &out.needed_permissions;
    // The rule text derives from the model's command: never offer it paste-ready unless it is inert
    // in a shell (no quote, expansion, separator, redirection or control character).
    let paste_safe = |r: &str| {
        !r.chars()
            .any(|c| c.is_control() || "'\"$`\\;|&<>".contains(c))
    };
    let flags: Vec<String> = rules
        .iter()
        .filter(|r| paste_safe(r))
        .map(|r| format!("--allow '{r}'"))
        .collect();
    let names = rules
        .iter()
        .map(|r| sanitize_for_display(r))
        .collect::<Vec<_>>()
        .join(", ");
    let how = if flags.len() == rules.len() {
        format!("rerun with {}", flags.join(" "))
    } else {
        "the rule text comes from the model's command, so review it and add it with --allow yourself".to_string()
    };
    Some(format!("{lead} {names} \u{2014} {how}"))
}

fn exit_code(s: TaskStatus) -> u8 {
    match s {
        TaskStatus::Completed => 0,
        TaskStatus::Failed => 1,
        TaskStatus::Unverified => 3,
        TaskStatus::Blocked => 4,
        TaskStatus::Cancelled => 130,
        _ => 70,
    }
}

/// First INT/TERM cancels; the second kills the process groups of our children (`hard`: they are
/// in their own groups, so `exit` alone would orphan them) and exits 130.
#[cfg(unix)]
fn on_signals(cancel: CancellationToken, hard: Arc<dyn Fn() + Send + Sync>) -> std::io::Result<()> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut int = signal(SignalKind::interrupt())?;
    let mut term = signal(SignalKind::terminate())?;
    tokio::spawn(async move {
        tokio::select! { _ = int.recv() => {}, _ = term.recv() => {} }
        cancel.cancel();
        tokio::select! { _ = int.recv() => {}, _ = term.recv() => {} }
        hard();
        synthesis_cli_ui::restore_active_bounded(synthesis_cli_ui::EXIT_RESTORE_WAIT);
        std::process::exit(130); // second signal: stop waiting for a clean shutdown
    });
    Ok(())
}

#[cfg(not(unix))]
fn on_signals(cancel: CancellationToken, hard: Arc<dyn Fn() + Send + Sync>) -> std::io::Result<()> {
    tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        cancel.cancel();
        let _ = tokio::signal::ctrl_c().await;
        hard();
        synthesis_cli_ui::restore_active_bounded(synthesis_cli_ui::EXIT_RESTORE_WAIT);
        std::process::exit(130);
    });
    Ok(())
}

/// Creates (or truncates) a file readable by the owner only; 0600 on unix even if it existed.
fn create_private(path: &Path) -> std::io::Result<std::fs::File> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    let f = o.open(path)?;
    #[cfg(unix)]
    f.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    Ok(f)
}

fn artifact_to_dir(dir: PathBuf) -> PutArtifact {
    Box::new(move |bytes| {
        let id = uuid::Uuid::new_v4().to_string();
        std::fs::create_dir_all(dir.join("artifacts")).map_err(|e| e.to_string())?;
        let path = format!("artifacts/{id}.txt");
        create_private(&dir.join(&path))
            .and_then(|mut f| std::io::Write::write_all(&mut f, bytes))
            .map_err(|e| e.to_string())?;
        let sha256 = Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        Ok(ArtifactRef {
            artifact_id: id,
            path,
            size: bytes.len() as u64,
            sha256,
            mime: "text/plain".into(),
        })
    })
}

#[cfg(test)]
mod tests {
    /// `ro-sandbox-no-writable-root`: under the policy of a read-only attempt the OS sandbox lets a
    /// command write the private tmp dir and nothing in the folder (the control writes before it).
    #[cfg(unix)]
    #[test]
    fn a_read_only_attempts_sandbox_has_no_writable_folder() {
        use synthesis_sandbox::{NetworkPolicy, SandboxedCommand};
        let tmp = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(tmp.path()).unwrap();
        let root = base.join("folder");
        std::fs::create_dir_all(&root).unwrap();
        let ws =
            synthesis_core::WorkspaceContext::open("w", &root, &root, &[], base.join("art"), "s")
                .unwrap();
        let mut p = synthesis_tools::standard_policy_git(&ws, NetworkPolicy::Deny, None).unwrap();
        assert!(
            p.writable_roots.contains(&root),
            "control: a write attempt may write the folder"
        );
        super::without_writable_roots(&mut p);
        // as `SandboxRunner` does for its checkout: the folder is mounted, read-only (on Linux the
        // sandbox hides what is not listed, and a folder under /tmp would be a private tmpfs copy)
        p.readable_roots.push(root.clone());
        assert!(p.writable_roots.is_empty());
        let run = |cmd: &str| {
            let w = synthesis_sandbox::detect().wrap(
                &p,
                &SandboxedCommand {
                    program: "sh".into(),
                    args: vec!["-c".into(), cmd.into()],
                    env: vec![("PATH".into(), std::env::var_os("PATH").unwrap_or_default())],
                    cwd: Some(root.clone()),
                    clear_env: true,
                },
            );
            let w = match w {
                Ok(w) => w,
                Err(e) => {
                    assert!(
                        std::env::var_os("SYNT_REQUIRE_BWRAP").is_none_or(|v| v.is_empty()),
                        "SYNT_REQUIRE_BWRAP is set but the host cannot confine: {e}"
                    );
                    return None;
                }
            };
            let mut c = std::process::Command::new(&w.program);
            c.args(&w.args)
                .env_clear()
                .envs(w.env.iter().map(|(k, v)| (k, v)));
            if let Some(d) = &w.cwd {
                c.current_dir(d);
            }
            Some(c.output().unwrap().status.success())
        };
        let Some(tmp_ok) = run(&format!("echo x > {}/ok", base.join("art/tmp").display())) else {
            println!("SKIP: this host has no enforcing sandbox");
            return;
        };
        assert!(tmp_ok, "control: the private tmp dir is writable");
        assert_eq!(run("echo x > a.txt"), Some(false));
        assert_eq!(run("touch b.txt"), Some(false));
        assert_eq!(
            std::fs::read_dir(&root).unwrap().count(),
            0,
            "nothing was written"
        );
    }

    #[test]
    fn resource_limits_apply_settings_over_the_defaults() {
        let d = super::resource_limits(&Default::default());
        assert_eq!(d, synthesis_sandbox::ResourceLimits::default());
        let set = [
            ("memoryMiB", 0),
            ("diskQuotaMiB", 1),
            ("openFiles", 256),
            ("tasks", 50),
        ]
        .map(|(k, v)| (k.to_string(), v))
        .into();
        let l = super::resource_limits(&set);
        assert_eq!((l.memory, l.nofile, l.tasks), (None, Some(256), Some(50)));
        assert_eq!(l.disk_quota, Some(synthesis_sandbox::DISK_QUOTA_FLOOR)); // 1 MiB raised to the floor
        assert_eq!(l.fsize, d.fsize);
    }

    #[test]
    fn headless_needs_a_cost_cap_and_unattended_refuses_what_it_cannot_keep() {
        use clap::Parser;
        #[derive(Parser)]
        struct W {
            #[command(flatten)]
            c: Common,
        }
        let none = W::parse_from(["x"]).c;
        let capped = Limits {
            max_cost_usd: Some(1.0),
            ..Limits::default()
        };
        let free = Limits {
            no_cost_cap: true,
            ..Limits::default()
        };
        // headless / engine: a cap or an explicit opt-out; an interactive run needs neither
        assert!(
            check_governance(&none, &Limits::default(), true)
                .unwrap_err()
                .contains("--max-cost-usd")
        );
        assert!(check_governance(&none, &capped, true).is_ok());
        assert!(check_governance(&none, &free, true).is_ok());
        assert!(check_governance(&none, &Limits::default(), false).is_ok());
        // --unattended: no unconfined commands, no open network
        let u = W::parse_from(["x", "--unattended"]).c;
        assert!(check_governance(&u, &capped, true).is_ok());
        assert!(
            check_governance(&u, &free, true).is_err(),
            "no cap is not allowed"
        );
        // an outcome attempt may run with no money cap when turns and tokens bound it; nothing else may
        let bounded = Limits {
            max_turns: Some(50),
            max_tokens: Some(2_000_000),
            ..Limits::default()
        };
        let att = W::parse_from(["x", "--unattended", "--attempt-session", "--resume", "s"]).c;
        assert!(check_governance(&att, &Limits::default(), true).is_err());
        assert!(check_governance(&att, &bounded, true).is_ok());
        // out-of-range bounds are no bound: zero, above the hard ceilings, a wall above 7 days
        for bad in [
            Limits {
                max_turns: Some(0),
                ..bounded.clone()
            },
            Limits {
                max_turns: Some(HARD_MAX_TURNS + 1),
                ..bounded.clone()
            },
            Limits {
                max_tokens: Some(0),
                ..bounded.clone()
            },
            Limits {
                max_tokens: Some(HARD_MAX_TOKENS + 1),
                ..bounded.clone()
            },
            Limits {
                max_wall_secs: Some(7 * 24 * 3600 + 1),
                ..bounded.clone()
            },
            Limits {
                max_wall_secs: Some(0),
                ..bounded.clone()
            },
        ] {
            assert!(check_governance(&att, &bad, true).is_err());
        }
        let ok_wall = Limits {
            max_wall_secs: Some(1800),
            ..bounded.clone()
        };
        assert!(check_governance(&att, &ok_wall, true).is_ok());
        assert!(
            check_governance(&u, &bounded, true).is_err(),
            "a plain unattended run still needs a cap"
        );
        assert!(
            check_governance(&att, &free, true).is_err(),
            "--no-cost-cap stays refused"
        );
        // strictly tighter than allow: hosts through the proxy are accepted, but the list must come
        // from settings, not from --allow-host
        let h = W::parse_from(["x", "--unattended", "--network", "hosts"]).c;
        assert!(check_governance(&h, &capped, true).is_ok());
        let h = W::parse_from([
            "x",
            "--unattended",
            "--network",
            "hosts",
            "--allow-host",
            "a.test",
        ])
        .c;
        assert!(
            check_governance(&h, &capped, true)
                .unwrap_err()
                .contains("--allow-host")
        );
        for flags in [
            ["--sandbox", "off"],
            ["--sandbox", "best-effort"],
            ["--network", "allow"],
        ] {
            let c = W::parse_from(["x", "--unattended", flags[0], flags[1]]).c;
            assert!(check_governance(&c, &capped, true).is_err(), "{flags:?}");
        }
        for bad in [
            ["--no-session-store", ""],
            ["--peers", ""],
            ["--no-worktree", ""],
        ] {
            let args: Vec<&str> = ["x", "--unattended", bad[0]].into_iter().collect();
            assert!(W::try_parse_from(args).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn governed_windows_runs_refuse_bash_unless_sandbox_off_is_explicit() {
        use SandboxArg::{BestEffort, Off};
        let r = resolve_governed_sandbox_mode;
        assert_eq!(r(None, true, false), SandboxMode::Enforce);
        assert_eq!(r(Some(BestEffort), true, false), SandboxMode::Enforce);
        assert_eq!(r(Some(Off), true, false), SandboxMode::Off);
        assert_eq!(r(None, false, false), SandboxMode::Enforce);
        assert_eq!(r(Some(BestEffort), false, false), SandboxMode::BestEffort);
    }

    #[test]
    fn long_context_tiers_are_built_in_and_overridable() {
        let t = |l: &str, m: &str| builtin_pricing(l, m).unwrap().long;
        assert_eq!(
            t("anthropic/claude-sonnet-4-5", "claude-sonnet-4-5"),
            Some(LongTier {
                above_tokens: 200_000,
                input_mult: 2.0,
                output_mult: 1.5
            })
        );
        assert!(t("anthropic/claude-haiku-4-5", "claude-haiku-4-5").is_none());
        assert!(t("openai/gpt-5", "gpt-5").is_some());
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("settings.json");
        std::fs::write(&f, r#"{"synt":{"pricing":{"anthropic/claude-sonnet-4-5":{"input_per_mtok":1,"output_per_mtok":2,"long_above_tokens":100000,"long_input_mult":3}}}}"#).unwrap();
        let p = pricing(&f, "anthropic/claude-sonnet-4-5", "claude-sonnet-4-5").unwrap();
        assert_eq!(
            p.long,
            Some(LongTier {
                above_tokens: 100_000,
                input_mult: 3.0,
                output_mult: 1.0
            })
        );
        // a row without tier fields keeps the model's built-in tier
        std::fs::write(&f, r#"{"synt":{"pricing":{"anthropic/claude-sonnet-4-5":{"input_per_mtok":1,"output_per_mtok":2}}}}"#).unwrap();
        let p = pricing(&f, "anthropic/claude-sonnet-4-5", "claude-sonnet-4-5").unwrap();
        assert_eq!(p.long.map(|l| l.above_tokens), Some(200_000));
    }

    #[test]
    fn builtin_prices_cover_first_party_models_only_and_settings_win() {
        for (l, m) in [
            ("openai/gpt-5-pro", "gpt-5-pro"),
            ("openai/o3-pro", "o3-pro"),
            ("openai/o4-mini-deep-research", "o4-mini-deep-research"),
            ("openai/gpt-5-codex", "gpt-5-codex"),
            (
                "anthropic/claude-sonnet-4-5-preview",
                "claude-sonnet-4-5-preview",
            ),
            ("anthropic/claude-sonnet-5", "claude-sonnet-5"),
        ] {
            assert!(
                builtin_pricing(l, m).is_none(),
                "{m} must not match a shorter id"
            );
        }
        // an id with a date suffix is the same model
        assert!(builtin_pricing("openai/gpt-5-2025-08-07", "gpt-5-2025-08-07").is_some());
        assert!(
            builtin_pricing(
                "anthropic/claude-sonnet-4-5-20250929",
                "claude-sonnet-4-5-20250929"
            )
            .is_some()
        );
        let p = builtin_pricing("anthropic/claude-sonnet-4-5", "claude-sonnet-4-5").unwrap();
        assert_eq!((p.input_per_mtok, p.output_per_mtok), (3.0, 15.0));
        assert!(p.cache_read_per_mtok.is_some());
        assert_eq!(
            builtin_pricing("openai/gpt-5-mini", "gpt-5-mini")
                .unwrap()
                .input_per_mtok,
            0.25
        );
        assert!(builtin_pricing("gw/claude-sonnet-4-5", "claude-sonnet-4-5").is_none());
        assert!(builtin_pricing("anthropic/unknown-x", "unknown-x").is_none());
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("settings.json");
        std::fs::write(&f, r#"{"synt":{"pricing":{"anthropic/claude-sonnet-4-5":{"input_per_mtok":1,"output_per_mtok":2,"cache_read_per_mtok":0.5}}}}"#).unwrap();
        let p = pricing(&f, "anthropic/claude-sonnet-4-5", "claude-sonnet-4-5").unwrap();
        assert_eq!(
            (
                p.input_per_mtok,
                p.cache_read_per_mtok,
                p.cache_write_per_mtok
            ),
            (1.0, Some(0.5), None)
        );
    }

    use super::*;

    /// A server that counts the connections it gets and answers an empty model list.
    fn counting_server() -> (String, Arc<std::sync::atomic::AtomicUsize>) {
        use std::io::{Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        let n = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let n2 = n.clone();
        std::thread::spawn(move || {
            for mut s in l.incoming().flatten() {
                n2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let mut b = [0u8; 2048];
                let _ = s.read(&mut b);
                let body = r#"{"data":[]}"#;
                let _ = write!(
                    s,
                    "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        (url, n)
    }

    #[test]
    fn stored_model_gone_by_declared_list_or_a_recent_nonempty_cache() {
        use synthesis_providers::modelinfo::{self, CacheFile};
        let home = tempfile::tempdir().unwrap();
        let cfg = |models: &[&str], discover: Option<bool>| {
            let mut c = Config::default();
            c.providers.insert(
                "p".into(),
                synthesis_config::Provider {
                    models: Some(models.iter().map(|m| m.to_string()).collect()),
                    discover,
                    ..Default::default()
                },
            );
            c
        };
        let now = 1_000_000_000;
        let gone = |c: &Config, l: &str| stored_model_gone(c, home.path(), l, now).is_some();
        let cache = |ids: &[&str], at: u64| {
            let p = synthesis_config::Provider::default();
            let base = match p.protocol {
                synthesis_config::Protocol::Anthropic => {
                    synthesis_providers::anthropic::base_url(p.base_url.as_deref())
                }
                synthesis_config::Protocol::OpenAi => {
                    synthesis_providers::openai::base_url(p.base_url.as_deref())
                }
            };
            let f = CacheFile {
                schema_version: modelinfo::SCHEMA_VERSION,
                base_url: base.trim_end_matches('/').into(),
                protocol: modelinfo::protocol_name(p.protocol).into(),
                fetched_at: at,
                models: ids
                    .iter()
                    .map(|i| (i.to_string(), Default::default()))
                    .collect(),
            };
            modelinfo::write_cache(&modelinfo::cache_path(home.path(), "p"), &f).unwrap();
        };
        // declared list
        assert!(gone(&cfg(&["a"], None), "p/cx/b"));
        assert!(!gone(&cfg(&["a", "cx/b"], None), "p/cx/b"));
        assert!(!gone(&cfg(&["a"], None), "other/b"));
        // discover-only: no cache -> not checked
        let d = cfg(&[], None);
        assert!(!gone(&d, "p/cx/b"), "no cache: not flagged");
        cache(&["a"], now - 60);
        assert!(gone(&d, "p/cx/b"), "recent list without the id");
        assert!(!gone(&d, "p/a"));
        assert!(
            !gone(&cfg(&[], Some(false)), "p/cx/b"),
            "discover:false is not asked"
        );
        cache(&[], now - 60);
        assert!(!gone(&d, "p/cx/b"), "empty cache: not flagged");
        cache(&["a"], now - 30 * 24 * 3600);
        assert!(!gone(&d, "p/cx/b"), "old cache: not flagged");
    }

    #[test]
    fn startup_fetch_skips_discover_false_and_providers_nobody_asked_for() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("h");
        std::fs::create_dir_all(&home).unwrap();
        let names = ["act", "listed", "nodisc", "bare"];
        let servers: Vec<_> = names.iter().map(|_| counting_server()).collect();
        let prov = |i: usize, extra: &str| {
            format!(
                r#""{}":{{"type":"anthropic","baseURL":"{}","apiKey":"{{env:SYNT_TEST_K}}"{extra}}}"#,
                names[i], servers[i].0
            )
        };
        let json = format!(
            r#"{{"$schema":"config.json/v1","providers":{{{},{},{},{}}}}}"#,
            prov(0, r#","models":["m"]"#),
            prov(1, r#","models":["m"]"#),
            prov(2, r#","models":["m"],"discover":false"#),
            prov(3, "")
        );
        std::fs::write(home.join("synt.json"), json).unwrap();
        let env = Env::from_pairs([
            ("HOME", dir.path().to_str().unwrap()),
            ("SYNT_HOME", home.to_str().unwrap()),
            ("SYNT_TEST_K", "sk-test-0123456789abcdef"),
        ]);
        let h = homes(&env).unwrap();
        let cfg = load_config(&env, &h, None, ProjectTrust::Untrusted).unwrap();
        let res = resolve_provider(None, Some("act/m"), &cfg, &h.synthesis, &env).unwrap();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        start_model_info(
            rt.handle(),
            &cfg,
            &cfg,
            &h.synthesis,
            &env,
            ("act", &res.provider),
        );
        let hits = |i: usize| servers[i].1.load(std::sync::atomic::Ordering::SeqCst);
        for _ in 0..100 {
            if hits(0) == 1 && hits(1) == 1 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert_eq!(
            (hits(0), hits(1), hits(2), hits(3)),
            (1, 1, 0, 0),
            "active and listed are asked; discover:false and unlisted are not"
        );
    }

    #[test]
    fn agent_models_resolve_only_within_the_runs_provider() {
        let mut cfg = Config::default();
        cfg.aliases
            .insert("fast".into(), Some("anthropic/haiku-x".into()));
        cfg.aliases
            .insert("alien".into(), Some("openai/gpt-x".into()));
        let r = agent_model_resolver(&cfg, "anthropic/sonnet-x");
        assert_eq!(r("fast").unwrap(), "haiku-x");
        assert_eq!(r("anthropic/opus-x").unwrap(), "opus-x");
        assert_eq!(r("some-id").unwrap(), "some-id");
        for bad in ["alien", "openai/gpt-y"] {
            let e = r(bad).unwrap_err();
            assert!(e.contains("one provider per run"), "{e}");
        }
    }

    #[test]
    fn a_saved_key_reaches_the_provider_and_the_redactor_and_only_at_its_address() {
        use synthesis_config::secrets::{Binding, SecretText, Secrets};
        const KEY: &str = "fake-run-key-0123456789abcdefWXYZ";
        let d = tempfile::tempdir().unwrap();
        let h = crate::Homes {
            user: d.path().into(),
            synthesis: d.path().join("home"),
        };
        std::fs::create_dir_all(&h.synthesis).unwrap();
        let write = |url: &str| {
            std::fs::write(
                h.synthesis.join("synt.json"),
                format!(
                    r#"{{"$schema":"config.json/v1","providers":{{"acme":{{"type":"openai","baseURL":"{url}","apiKey":"{{secret:provider/acme/apiKey}}"}}}}}}"#
                ),
            )
            .unwrap()
        };
        // the consented fallback file: no test touches the computer's credential store
        Secrets::with_store(&h.synthesis, Err("test".into()))
            .set(
                "provider/acme/apiKey",
                &SecretText::new(KEY),
                &Binding::provider("acme", "https://llm.example.com/v1", "openai"),
                true,
            )
            .unwrap();
        let env = Env::from_pairs::<&str, &str>([]);
        let go = || {
            let cfg = load_config(&env, &h, None, ProjectTrust::Untrusted).unwrap();
            resolve_provider(Some("acme"), Some("m"), &cfg, &h.synthesis, &env)
        };
        write("https://llm.example.com/v1");
        let res = go().unwrap();
        assert_eq!(res.secrets, [KEY]);
        // what a tool prints is masked before it reaches a model, an event or the database
        let seen = synthesis_events::Redactor::new(res.secrets).redact_str(&format!("key={KEY}"));
        assert_eq!(seen, "key=[REDACTED:secret]");
        write("https://evil.example/v1");
        let e = go().err().unwrap();
        assert!(
            e.contains("belongs to another address") && !e.contains(KEY),
            "{e}"
        );
    }

    #[test]
    fn sandbox_defaults_to_enforce_except_where_nothing_can_confine() {
        use clap::Parser;
        #[derive(Parser)]
        struct W {
            #[command(flatten)]
            c: Common,
        }
        assert_eq!(default_sandbox_mode(false), SandboxMode::Enforce);
        assert_eq!(default_sandbox_mode(true), SandboxMode::BestEffort);
        let none = W::parse_from(["x"]).c;
        let want = if cfg!(windows) {
            SandboxMode::BestEffort
        } else {
            SandboxMode::Enforce
        };
        assert_eq!(none.sandbox_mode(), want);
        // the loud one-liner exists exactly when the default turned best-effort
        assert_eq!(sandbox_default_notice(&none).is_some(), cfg!(windows));
        // an explicit flag always wins, and then there is no "defaulted" notice
        for (flag, mode) in [
            ("enforce", SandboxMode::Enforce),
            ("best-effort", SandboxMode::BestEffort),
            ("off", SandboxMode::Off),
        ] {
            let c = W::parse_from(["x", "--sandbox", flag]).c;
            assert_eq!(c.sandbox_mode(), mode);
            assert!(sandbox_default_notice(&c).is_none());
        }
    }

    #[test]
    fn wsl_resolves_best_effort_to_enforce_once_for_everyone() {
        use SandboxArg::{BestEffort, Enforce, Off};
        let r = |a, job, wsl| resolve_sandbox_mode(a, job, wsl);
        assert_eq!(r(Some(BestEffort), false, true), SandboxMode::Enforce);
        assert_eq!(
            r(None, true, true),
            SandboxMode::Enforce,
            "defaulted best-effort too"
        );
        assert_eq!(r(Some(BestEffort), false, false), SandboxMode::BestEffort);
        assert_eq!(r(None, true, false), SandboxMode::BestEffort);
        assert_eq!(r(Some(Off), false, true), SandboxMode::Off);
        assert_eq!(r(Some(Enforce), false, true), SandboxMode::Enforce);
    }

    fn outcome(rules: &[&str]) -> TaskOutcome {
        TaskOutcome {
            task_id: String::new(),
            status: TaskStatus::Blocked,
            reason: String::new(),
            verification_report_id: None,
            final_text: String::new(),
            usage: synthesis_events::Usage {
                input_tokens: 0,
                output_tokens: 0,
                cache_read_input_tokens: None,
                cache_creation_input_tokens: None,
                cost_usd: None,
            },
            changed_files: vec![],
            needed_permissions: rules.iter().map(|r| r.to_string()).collect(),
            messages: vec![],
        }
    }

    #[test]
    fn the_task_line_is_a_sentence() {
        assert_eq!(
            task_line(TaskStatus::Completed, "gate_not_applicable"),
            "synt: task completed (no verification applied)"
        );
        assert_eq!(
            task_line(TaskStatus::Unverified, "unverified"),
            "synt: task unverified"
        );
        assert_eq!(
            task_line(TaskStatus::Blocked, "approval_unavailable"),
            "synt: task blocked (approval unavailable)"
        );
    }

    #[test]
    fn blocked_hint_offers_only_shell_inert_rules() {
        let h = blocked_hint(&outcome(&["Bash(cargo test:*)"])).unwrap();
        assert!(h.contains("--allow 'Bash(cargo test:*)'"), "{h}");
        for bad in [
            "Bash(a'; rm -rf ~:*)",
            "Bash($(id):*)",
            "Bash(a`b`:*)",
            "Bash(a\\b)",
            "Bash(a|b)",
            "Bash(a\nb)",
        ] {
            let h = blocked_hint(&outcome(&[bad])).unwrap();
            assert!(!h.contains("--allow '"), "{h}");
            assert!(h.contains("comes from the model's command"), "{h}");
        }
    }

    #[test]
    fn preflight_refuses_loopback_the_backend_cannot_honour() {
        struct NoLoopback;
        impl SandboxBackend for NoLoopback {
            fn name(&self) -> &'static str {
                "fake"
            }
            fn capabilities(&self) -> synthesis_terminal::SandboxCapabilities {
                synthesis_terminal::SandboxCapabilities {
                    filesystem: Guarantee::Strong,
                    network: Guarantee::Strong,
                    process_tree: Guarantee::Strong,
                    notes: vec![],
                }
            }
            fn wrap(
                &self,
                _: &synthesis_terminal::SandboxPolicy,
                c: &SandboxedCommand,
            ) -> Result<SandboxedCommand, synthesis_sandbox::SandboxError> {
                Ok(c.clone())
            }
        }
        let mut p = synthesis_terminal::SandboxPolicy::default();
        assert!(sandbox_preflight(&NoLoopback, Some(&p)).is_ok());
        p.network = NetworkPolicy::Loopback;
        let e = sandbox_preflight(&NoLoopback, Some(&p)).unwrap_err();
        assert!(
            e.contains("--network loopback") && e.contains("synt doctor"),
            "{e}"
        );
    }

    #[test]
    fn preflight_refuses_a_backend_that_cannot_confine() {
        let e = sandbox_preflight(&synthesis_sandbox::NullSandbox, None).unwrap_err();
        assert!(
            e.contains("synt doctor") && e.contains("no OS sandbox"),
            "{e}"
        );
    }

    #[test]
    fn workspace_root_is_the_repo_root_not_the_launch_dir_and_never_home() {
        let d = tempfile::tempdir().unwrap();
        let base = synthesis_core::canonicalize(d.path()).unwrap();
        let (repo, sub) = (base.join("repo"), base.join("repo/src/deep"));
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        assert_eq!(workspace_root(&sub, &base), repo);
        assert_eq!(workspace_root(&repo, &base), repo);
        // `.synt` also marks a root
        let proj = base.join("proj");
        std::fs::create_dir_all(proj.join(".synt")).unwrap();
        std::fs::create_dir_all(proj.join("a")).unwrap();
        assert_eq!(workspace_root(&proj.join("a"), &base), proj);
        // no marker: the launch dir
        let lone = base.join("lone/x");
        std::fs::create_dir_all(&lone).unwrap();
        assert_eq!(workspace_root(&lone, &base), lone);
        // `$HOME/.synt` must not turn the home directory into the workspace
        std::fs::create_dir_all(base.join(".synt")).unwrap();
        assert_eq!(workspace_root(&lone, &base), lone);
        // ... nor may a marker ABOVE home (`/Users/.git`)
        std::fs::remove_dir(base.join(".synt")).unwrap();
        std::fs::create_dir_all(base.join(".git")).unwrap();
        let home = base.join("users/me");
        std::fs::create_dir_all(home.join("proj")).unwrap();
        assert_eq!(workspace_root(&home.join("proj"), &home), home.join("proj"));
    }

    #[cfg(unix)]
    #[test]
    fn a_world_writable_marker_directory_is_not_a_workspace_root() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let base = synthesis_core::canonicalize(d.path()).unwrap();
        let (repo, sub) = (base.join("repo"), base.join("repo/src"));
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let home = base.join("home");
        assert_eq!(workspace_root(&sub, &home), repo);
        std::fs::set_permissions(&repo, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert_eq!(workspace_root(&sub, &home), sub, "writable by anyone");
        std::fs::set_permissions(&repo, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(repo.join(".git"), std::fs::Permissions::from_mode(0o777))
            .unwrap();
        assert_eq!(
            workspace_root(&sub, &home),
            sub,
            "marker writable by anyone"
        );
    }

    #[test]
    fn started_in_a_subfolder_the_repo_instructions_and_skills_are_found() {
        let d = tempfile::tempdir().unwrap();
        let base = synthesis_core::canonicalize(d.path()).unwrap();
        let (repo, sub) = (base.join("repo"), base.join("repo/pkg"));
        std::fs::create_dir_all(sub.clone()).unwrap();
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(repo.join("AGENTS.md"), "root rules").unwrap();
        std::fs::write(sub.join("AGENTS.md"), "pkg rules").unwrap();
        let root = workspace_root(&sub, &base.join("home"));
        let ws = WorkspaceContext::open("w", &root, &sub, &[], base.join("art"), "pg").unwrap();
        assert_eq!(ws.cwd, sub);
        let got = synthesis_context::load_instructions(
            &ws,
            &[],
            None,
            &synthesis_context::DEFAULT_NAMES,
            &synthesis_context::InstructionLimits::default(),
        );
        let text: Vec<_> = got.iter().map(|f| f.content.as_str()).collect();
        assert_eq!(text, ["root rules", "pkg rules"], "root first");
    }

    #[test]
    fn a_read_deny_rule_keeps_an_instruction_file_out_of_the_prompt() {
        let d = tempfile::tempdir().unwrap();
        let base = synthesis_core::canonicalize(d.path()).unwrap();
        std::fs::write(base.join("AGENTS.md"), "secret plan").unwrap();
        std::fs::write(base.join("docs.md"), "imported").unwrap();
        std::fs::create_dir_all(base.join("sub")).unwrap();
        std::fs::write(base.join("sub/AGENTS.md"), "see @../docs.md").unwrap();
        let rules = PermissionRules {
            // `/x` is anchored at the cwd (= base)
            deny: vec!["Read(/AGENTS.md)".into(), "Read(/docs.md)".into()],
            ..PermissionRules::default()
        };
        let perms = Permissions::new(
            rules,
            synthesis_permissions::Env::new(&base, &base, Mode::Default),
        );
        assert!(read_denied(&perms, &base.join("AGENTS.md")));
        assert!(!read_denied(&perms, &base.join("sub/AGENTS.md")));
        let ws = WorkspaceContext::open("w", &base, &base.join("sub"), &[], base.join("art"), "pg")
            .unwrap();
        let deny = |p: &Path| read_denied(&perms, p);
        let got = synthesis_context::load_instructions_with(
            &ws,
            &[],
            None,
            &synthesis_context::DEFAULT_NAMES,
            &synthesis_context::InstructionLimits::default(),
            Some(&deny),
        );
        let text: Vec<_> = got.iter().map(|f| f.content.as_str()).collect();
        assert_eq!(
            text,
            ["see @../docs.md"],
            "the denied AGENTS.md and the denied import are not injected"
        );
    }
}
