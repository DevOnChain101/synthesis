//! `settings.json` loader (port of Node `claudecfg.js` `mergeSettings`, `loadSynthesisEnv`,
//! `loadAutoModeConfig`, `loadBlockOutsideReads`, `findProjectRoot`; docs/specs/config.md).
//!
//! Layers, lowest to highest: `<synthesis_home>/settings.json` (user), `<project_root>/.synt/settings.json`
//! (project), `<project_root>/.synt/settings.local.json` (local, gitignored, where "allow always"
//! persists; same trust rules as project), then the managed file ([`managed_settings_path`]; the
//! organisation's, always trusted). The CLI flags sit between local and managed: precedence is
//! managed > CLI > local > project > user. Lists are unions (deduped, order kept); scalars: last layer wins. Unknown keys are
//! ignored. A file that exists but is malformed, not an object or unreadable is an ERROR (`Settings::errors`, also in `diagnostics`): its deny rules cannot apply, so the CLI refuses to start (owner decision D5, as Claude Code's Settings Error). Node only warned and went on without it. Node has no local or managed layer. Because lists are unions, a managed `deny`/`ask` rule can never be removed or overridden by a lower layer, the CLI or an allow rule; a managed `defaultMode` ([`Settings::managed_default_mode`]) beats `--permission-mode`.
//!
//! SECURITY (deviation from Node): the project file comes from a possibly hostile repository.
//! Unless the caller passes [`ProjectTrust::Trusted`], it can only TIGHTEN: `deny`/`ask` rules, the
//! modes `default|manual|plan|dontAsk` and `mcp` disables are kept; `allow` rules, hooks,
//! `additionalDirectories`, `disableAllHooks`, `env`, MCP approvals and the `synt` section are
//! dropped with a diagnostic (counts and key names only, never values). `auto` and
//! `bypassPermissions` are refused from the project even when trusted (as Node).
//!
//! Not ported: Claude Code's `~/.claude/settings.json` layer (needs `CLAUDE_CONFIG_DIR`, which Rust
//! does not read; config.md §4), `source` tags on hook entries.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use synthesis_hooks::{HookGroup, HooksConfig};

pub use synthesis_config::{LoadContext, ProjectTrust};

/// Highest `synt.version` this build understands; a newer section is ignored with a diagnostic.
pub const SYNT_SECTION_VERSION: u64 = 1;
const MAX_FILE_BYTES: u64 = 1 << 20;
/// Modes an untrusted project may select: none of them allows more than the default.
const UNTRUSTED_PROJECT_MODES: [&str; 4] = ["default", "manual", "plan", "dontAsk"];
const PROJECT_FORBIDDEN_MODES: [&str; 2] = ["auto", "bypassPermissions"];

/// Plain permission inputs; the harness converts these to its permission engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionRules {
    pub allow: Vec<String>,
    pub ask: Vec<String>,
    pub deny: Vec<String>,
    pub additional_directories: Vec<String>,
    /// Raw `defaultMode` string, `"default"` when unset (mode names are interpreted downstream).
    pub default_mode: String,
    /// A project `defaultMode` that was refused (Node `ignoredDefaultMode`).
    pub ignored_default_mode: Option<String>,
    /// User-only.
    pub block_reads_outside_working_directories: bool,
}

impl Default for PermissionRules {
    fn default() -> Self {
        Self {
            allow: vec![],
            ask: vec![],
            deny: vec![],
            additional_directories: vec![],
            default_mode: "default".into(),
            ignored_default_mode: None,
            block_reads_outside_working_directories: false,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct McpApproval {
    pub enabled_mcpjson_servers: Vec<String>,
    pub disabled_mcpjson_servers: Vec<String>,
    pub enable_all_project_mcp_servers: bool,
}

/// User-only (`autoMode`): steers the classifier that approves without asking.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AutoModeConfig {
    pub environment: Option<Vec<String>>,
    pub allow: Option<Vec<String>>,
    pub soft_deny: Option<Vec<String>>,
    pub hard_deny: Option<Vec<String>>,
    pub classify_all_shell: Option<bool>,
    pub use_auto_mode_during_plan: Option<bool>,
    /// Model that judges auto-mode calls (a model of the session's provider); `None` = the session model.
    pub model: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Budget {
    pub max_turns: Option<u64>,
    pub max_tool_calls: Option<u64>,
    pub max_verify_attempts: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Compat {
    pub write_node_transcripts: Option<bool>,
}

/// `synt.browser.screenshots`. Pixels cannot be redacted, so the person chooses (owner decision
/// 2026-11-25): the default withholds, `allow` is the explicit exception to "secrets never reach a model".
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ScreenshotPolicy {
    /// Withheld while a secret is registered or the page may show credentials.
    #[default]
    WithholdWhenSecrets,
    /// Always sent (when the model takes images); on-screen secrets are not masked.
    Allow,
}

impl ScreenshotPolicy {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "allow" => Some(Self::Allow),
            "withhold_when_secrets" => Some(Self::WithholdWhenSecrets),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::WithholdWhenSecrets => "withhold_when_secrets",
        }
    }
}

/// The Rust-only top-level `"synt"` object (config.md §6). Every field optional.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SynthesisSettings {
    pub budget: Budget,
    /// Verification policy keys, shallow-merged per key; interpreted by `synthesis-verification`.
    pub verification: Map<String, Value>,
    /// `peers` (messaging.md B8.5), user settings only; interpreted by `synthesis-peers`.
    pub peers: Map<String, Value>,
    /// `browser` (docs/BROWSER-LOGIN.md): secrets, login timeout, profile domains. The user's own
    /// settings file only; interpreted by `synthesis-browser` / `synthesis-app`.
    pub browser: Map<String, Value>,
    /// `browser.screenshots` (user and managed settings only, managed wins): whether browser
    /// screenshots may reach the model while a secret is registered or the page is credentialed.
    pub screenshots: ScreenshotPolicy,
    /// `modelInfo.fetch` (user settings only): `Some(false)` turns the startup model-info fetch off.
    pub model_info_fetch: Option<bool>,
    /// `sandbox.wsl.hide_windows_drives` (user and managed settings only): `Some(false)` keeps the
    /// Windows drives visible (read-only) inside the WSL sandbox instead of hiding them.
    pub wsl_hide_windows_drives: Option<bool>,
    /// `sandbox.network.allowedHosts` (user and managed settings only): the hosts `--network hosts`
    /// lets commands reach. Managed replaces the user's list; a project can only tighten, so its
    /// copy is ignored. Entries are validated by `synthesis-egress`.
    pub network_allowed_hosts: Option<Vec<String>>,
    /// The list above came from managed settings (the command line cannot add to it).
    pub network_allowed_hosts_managed: bool,
    /// `sandbox.limits.<key>` (user and managed settings only), whole numbers; the keys are
    /// [`SANDBOX_LIMIT_KEYS`] and `0` switches that limit off. Interpreted by `synthesis-app`.
    pub sandbox_limits: std::collections::BTreeMap<String, u64>,
    /// `orchestrator` (outcome orchestration): user and managed settings only, managed wins.
    pub orchestrator: OrchestratorSettings,
    /// `approvals` (Needs you mechanisms): user and managed settings only, managed wins.
    pub approvals: ApprovalSettings,
    pub compat: Compat,
    /// `secrets.deny` (user, managed AND project settings, any trust): extra path patterns that count as
    /// secret. The union of all scopes; it can only add denials, so a repository's list is honoured even
    /// when the project is not trusted. Syntax and validation: `synthesis_core::secret_policy`.
    pub secrets_deny: Vec<String>,
}

/// Keys of `synt.sandbox.limits`: file size, memory (cgroup), disk quota in MiB; tasks (cgroup),
/// open files, processes (`RLIMIT_NPROC`, counts all the user's processes), CPU seconds.
pub const SANDBOX_LIMIT_KEYS: [&str; 7] = [
    "fileSizeMiB",
    "memoryMiB",
    "diskQuotaMiB",
    "tasks",
    "openFiles",
    "processes",
    "cpuSeconds",
];

/// Ceilings, equal to `synthesis_core::outcome` (`MAX_PARALLEL_WORKERS`, `MAX_ATTEMPTS_PER_WORK_ITEM`);
/// this crate does not depend on core.
const ORCH_MAX_PARALLEL: u64 = 16;
const ORCH_MAX_ATTEMPTS: u64 = 10;
/// Equal to `synthesis_core::outcome::{HARD_MAX_TURNS, HARD_MAX_TOKENS}` (pinned by a test in
/// `synthesis-app`).
pub const ORCH_HARD_MAX_TURNS: u64 = 200;
pub const ORCH_HARD_MAX_TOKENS: u64 = 20_000_000;

/// Every key `synt.orchestrator` accepts (`attempt` is an object with the two `attempt.*` keys).
pub const ORCHESTRATOR_KEYS: [&str; 12] = [
    "enabled",
    "max_parallel_workers",
    "max_attempts_per_work_item",
    "max_cost_usd",
    "max_turns",
    "max_tokens",
    "attempt",
    "worktree_retention_days",
    "decision_expiry_hours",
    "idle_exit_minutes",
    "planner",
    "version",
];

/// Ceilings of `synt.orchestrator.planner.*`: items equal to `synthesis_core::outcome::MAX_PLAN_ITEMS`
/// (this crate does not depend on core); the cost of one planning run never exceeds 10 USD, whatever
/// the file says (the outcome cap and the contract limit it further).
const PLANNER_MAX_ITEMS: u64 = 256;
pub const PLANNER_MAX_COST_CEILING_USD: f64 = 10.0;

/// Who writes the plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PlannerMode {
    /// The deterministic stub plan (the default).
    #[default]
    Stub,
    /// A model proposes a plan and a person approves it.
    Model,
}

/// `synt.orchestrator.planner.*` (user and managed settings only, like the rest of `orchestrator`).
#[derive(Debug, Clone, PartialEq)]
pub struct PlannerSettings {
    pub mode: PlannerMode,
    /// Same syntax as `--model`; `None` is the user's default model.
    pub model: Option<String>,
    /// Cost of one planning run, at most [`PLANNER_MAX_COST_CEILING_USD`] and never more than the
    /// outcome cap still has.
    pub max_cost_usd: f64,
    pub max_items: u32,
}

impl Default for PlannerSettings {
    fn default() -> Self {
        Self {
            mode: PlannerMode::Stub,
            model: None,
            max_cost_usd: 1.0,
            max_items: 16,
        }
    }
}

/// `synt.orchestrator.*` (plan section 5): shared by every surface, so security- and
/// money-relevant values are never per surface. Defaults are the plan's D10 and D9/D20 answers;
/// `enabled` is false until the explicit enable step (a project file can never set it).
#[derive(Debug, Clone, PartialEq)]
pub struct OrchestratorSettings {
    pub enabled: bool,
    pub max_parallel_workers: u32,
    /// Attempts per work item, the first included (D10: 2 retries, so 3).
    pub max_attempts_per_work_item: u32,
    /// Cap per outcome. No default: the person names it in the contract (D10).
    pub max_cost_usd: Option<f64>,
    pub attempt_max_cost_usd: Option<f64>,
    pub attempt_max_wall_secs: Option<u64>,
    /// Provider calls per attempt (a turn), 1..=200, never unlimited.
    /// `None` (unset): 50 for a write attempt, 80 for a read-only one; set: both, read-only at most 80.
    pub max_turns: Option<u32>,
    /// Raw total tokens per attempt (provider usage counts, no prices), 1..=20_000_000.
    pub max_tokens: u64,
    pub worktree_retention_days: u32,
    pub decision_expiry_hours: u32,
    pub idle_exit_minutes: u32,
    pub planner: PlannerSettings,
    /// The managed file had a value this build could not use: the feature is locked off (the
    /// organisation's intent is unknown, so the safe reading wins, never the user's value).
    pub fail_closed: bool,
}

impl Default for OrchestratorSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            max_parallel_workers: 2,
            max_attempts_per_work_item: 3,
            max_cost_usd: None,
            attempt_max_cost_usd: None,
            attempt_max_wall_secs: None,
            max_turns: None,
            max_tokens: 2_000_000,
            worktree_retention_days: 7,
            decision_expiry_hours: 24,
            idle_exit_minutes: 10,
            planner: PlannerSettings::default(),
            fail_closed: false,
        }
    }
}

/// `synt.approvals.*` (docs/specs/approvals.md section 9): how a person may answer, never what they
/// may allow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ApprovalSettings {
    /// One-tap on a low-risk row whose answer the orchestrator recommends.
    pub one_tap: bool,
    /// Seconds a Super Agent answer is held before it is applied (Undo); 0: no hold.
    pub undo_seconds: u32,
}

impl Default for ApprovalSettings {
    fn default() -> Self {
        Self {
            one_tap: true,
            undo_seconds: DEFAULT_UNDO_SECONDS,
        }
    }
}

const DEFAULT_UNDO_SECONDS: u32 = 10;
const MAX_UNDO_SECONDS: u64 = 30;

impl ApprovalSettings {
    /// A wrong value keeps the previous one. In the managed file a wrong value, or a key this build
    /// does not know, takes the careful one: one-tap off, the default hold.
    fn apply(&mut self, o: &Value, what: &str, diags: &mut Vec<String>) {
        let managed = what == "managed settings";
        let known = ["one_tap", "undo_seconds"];
        let unknown = o
            .as_object()
            .is_some_and(|o| o.keys().any(|k| !known.contains(&k.as_str())));
        if managed && unknown {
            diags.push(format!(
                "{what}: synt.approvals has an unknown key: one-tap is switched off"
            ));
            *self = Self {
                one_tap: false,
                ..Self::default()
            };
            return;
        }
        let Some(o) = o.as_object() else {
            diags.push(format!("{what}: synt.approvals must be an object, kept"));
            if managed {
                *self = Self {
                    one_tap: false,
                    ..Self::default()
                };
            }
            return;
        };
        if let Some(v) = o.get("one_tap") {
            match v.as_bool() {
                Some(b) => self.one_tap = b,
                None => {
                    diags.push(format!(
                        "{what}: synt.approvals.one_tap must be true or false, kept"
                    ));
                    if managed {
                        self.one_tap = false;
                    }
                }
            }
        }
        if let Some(v) = o.get("undo_seconds") {
            match v.as_u64().filter(|n| *n <= MAX_UNDO_SECONDS) {
                Some(n) => self.undo_seconds = n as u32,
                None => {
                    diags.push(format!(
                        "{what}: synt.approvals.undo_seconds must be a whole number from 0 to {MAX_UNDO_SECONDS}, kept"
                    ));
                    if managed {
                        self.undo_seconds = DEFAULT_UNDO_SECONDS;
                    }
                }
            }
        }
    }
}

fn bad(diags: &mut Vec<String>, invalid: &mut bool, what: &str, key: &str, want: &str) {
    *invalid = true;
    diags.push(format!(
        "{what}: synt.orchestrator.{key} must be {want}, kept"
    ));
}

impl OrchestratorSettings {
    /// Reads one `synt.orchestrator` object over `self`. A wrong value is reported (key name only,
    /// never the value) and the previous value stays, so a layer can only change what it states
    /// correctly.
    fn apply(&mut self, o: &Value, what: &str, diags: &mut Vec<String>) {
        let invalid = self.apply_keys(o, what, diags);
        // The managed layer cannot be skipped over: a value, or a key, it states wrongly must not
        // leave the user's looser setting in force, so the feature is switched off and stays off.
        if invalid && what == "managed settings" {
            self.lock_off(what, "has an unusable value or an unknown key", diags);
        }
    }

    /// Switches the feature off for good (the organisation's intent cannot be read).
    pub(crate) fn lock_off(&mut self, what: &str, why: &str, diags: &mut Vec<String>) {
        self.enabled = false;
        self.fail_closed = true;
        self.planner.mode = PlannerMode::Stub;
        diags.push(format!(
            "{what}: synt.orchestrator {why}: outcome orchestration is switched off"
        ));
    }

    /// Returns whether anything was unusable (a wrong value, an unknown key, a wrong shape).
    fn apply_keys(&mut self, o: &Value, what: &str, diags: &mut Vec<String>) -> bool {
        let mut invalid = false;
        let Some(o) = o.as_object() else {
            diags.push(format!(
                "{what}: synt.orchestrator is not an object, ignored"
            ));
            return true;
        };
        let int = |v: &Value, lo: u64, hi: u64| v.as_u64().filter(|n| (lo..=hi).contains(n));
        let money = |v: &Value| v.as_f64().filter(|n| n.is_finite() && *n > 0.0);
        for (k, v) in o {
            match k.as_str() {
                "enabled" => match v.as_bool() {
                    Some(b) => self.enabled = b && !self.fail_closed,
                    None => bad(diags, &mut invalid, what, k, "true or false"),
                },
                "max_parallel_workers" => match int(v, 1, ORCH_MAX_PARALLEL) {
                    Some(n) => self.max_parallel_workers = n as u32,
                    None => bad(diags, &mut invalid, what, k, "a whole number from 1 to 16"),
                },
                "max_attempts_per_work_item" => match int(v, 1, ORCH_MAX_ATTEMPTS) {
                    Some(n) => self.max_attempts_per_work_item = n as u32,
                    None => bad(diags, &mut invalid, what, k, "a whole number from 1 to 10"),
                },
                "max_cost_usd" => match money(v) {
                    Some(n) => self.max_cost_usd = Some(n),
                    None => bad(diags, &mut invalid, what, k, "a positive number"),
                },
                "max_turns" => match int(v, 1, ORCH_HARD_MAX_TURNS) {
                    Some(n) => self.max_turns = Some(n as u32),
                    None => bad(diags, &mut invalid, what, k, "a whole number from 1 to 200"),
                },
                "max_tokens" => match int(v, 1, ORCH_HARD_MAX_TOKENS) {
                    Some(n) => self.max_tokens = n,
                    None => bad(
                        diags,
                        &mut invalid,
                        what,
                        k,
                        "a whole number from 1 to 20000000",
                    ),
                },
                "worktree_retention_days" => match int(v, 1, 3650) {
                    Some(n) => self.worktree_retention_days = n as u32,
                    None => bad(
                        diags,
                        &mut invalid,
                        what,
                        k,
                        "a whole number from 1 to 3650",
                    ),
                },
                "decision_expiry_hours" => match int(v, 1, 720) {
                    Some(n) => self.decision_expiry_hours = n as u32,
                    None => bad(diags, &mut invalid, what, k, "a whole number from 1 to 720"),
                },
                "idle_exit_minutes" => match int(v, 1, 1440) {
                    Some(n) => self.idle_exit_minutes = n as u32,
                    None => bad(
                        diags,
                        &mut invalid,
                        what,
                        k,
                        "a whole number from 1 to 1440",
                    ),
                },
                "planner" => match v.as_object() {
                    None => bad(diags, &mut invalid, what, k, "an object"),
                    Some(p) => {
                        for (pk, pv) in p {
                            let key = format!("planner.{pk}");
                            match pk.as_str() {
                                "mode" => match pv.as_str() {
                                    Some("stub") => self.planner.mode = PlannerMode::Stub,
                                    Some("model") => self.planner.mode = PlannerMode::Model,
                                    _ => bad(
                                        diags,
                                        &mut invalid,
                                        what,
                                        &key,
                                        "\"stub\" or \"model\"",
                                    ),
                                },
                                "model" => match pv.as_str().filter(|m| {
                                    (1..=200).contains(&m.len())
                                        && m.chars().all(|c| {
                                            !c.is_whitespace()
                                                && !synthesis_config::is_invisible_or_blank(c)
                                        })
                                }) {
                                    Some(m) => self.planner.model = Some(m.to_owned()),
                                    None => bad(
                                        diags,
                                        &mut invalid,
                                        what,
                                        &key,
                                        "a model name of 1 to 200 visible characters",
                                    ),
                                },
                                "max_cost_usd" => {
                                    match money(pv).filter(|n| *n <= PLANNER_MAX_COST_CEILING_USD) {
                                        Some(n) => self.planner.max_cost_usd = n,
                                        None => bad(
                                            diags,
                                            &mut invalid,
                                            what,
                                            &key,
                                            "a positive number of at most 10",
                                        ),
                                    }
                                }
                                "max_items" => match int(pv, 1, PLANNER_MAX_ITEMS) {
                                    Some(n) => self.planner.max_items = n as u32,
                                    None => bad(
                                        diags,
                                        &mut invalid,
                                        what,
                                        &key,
                                        "a whole number from 1 to 256",
                                    ),
                                },
                                _ => {
                                    invalid = true;
                                    diags.push(format!(
                                        "{what}: synt.orchestrator.planner.{pk} is not a setting, ignored"
                                    ));
                                }
                            }
                        }
                    }
                },
                "attempt" => match v.as_object() {
                    None => bad(diags, &mut invalid, what, k, "an object"),
                    Some(a) => {
                        for (ak, av) in a {
                            match ak.as_str() {
                                "max_cost_usd" => match money(av) {
                                    Some(n) => self.attempt_max_cost_usd = Some(n),
                                    None => bad(
                                        diags,
                                        &mut invalid,
                                        what,
                                        "attempt.max_cost_usd",
                                        "a positive number",
                                    ),
                                },
                                "max_wall_secs" => match int(av, 1, 7 * 24 * 3600) {
                                    Some(n) => self.attempt_max_wall_secs = Some(n),
                                    None => bad(
                                        diags,
                                        &mut invalid,
                                        what,
                                        "attempt.max_wall_secs",
                                        "a whole number of seconds",
                                    ),
                                },
                                _ => {
                                    invalid = true;
                                    diags.push(format!(
                                        "{what}: synt.orchestrator.attempt.{ak} is not a setting, ignored"
                                    ));
                                }
                            }
                        }
                    }
                },
                "version" => {}
                "network" => {
                    invalid = true;
                    diags.push(format!(
                        "{what}: synt.orchestrator.network is not a setting; use synt.sandbox.network.allowedHosts, ignored"
                    ));
                }
                _ => {
                    invalid = true;
                    diags.push(format!(
                        "{what}: synt.orchestrator.{k} is not a setting, ignored"
                    ));
                }
            }
        }
        invalid
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Settings {
    pub project_root: PathBuf,
    pub permissions: PermissionRules,
    /// `permissions.defaultMode` of the managed file: overrides the CLI flag and every other layer.
    pub managed_default_mode: Option<String>,
    pub hooks: HooksConfig,
    pub disable_all_hooks: bool,
    pub mcp_approval: McpApproval,
    /// settings.json `env` block (string/number/bool values), secret-shaped names refused.
    pub env: BTreeMap<String, String>,
    pub env_refused: Vec<String>,
    pub auto_mode: AutoModeConfig,
    pub synthesis: SynthesisSettings,
    /// Non-secret notes: malformed files, ignored/refused items. Never contains setting values.
    pub diagnostics: Vec<String>,
    /// A settings file that exists but cannot be used (malformed JSON, not an object, unreadable,
    /// oversized): its deny/ask rules are NOT in force, so callers must refuse to start (`synt run`
    /// exits 2) instead of running without them. Also in `diagnostics`.
    pub errors: Vec<String>,
}

/// Nearest ancestor of `cwd` (inclusive) holding `.synt` or `.git`, else `cwd`. Lexical walk from
/// the given path; no process cwd, no canonicalisation. The project root decides which settings
/// (hooks, MCP, agents) and which writable sandbox root apply, so a marker only counts when the
/// directory and the marker are owned by the current user (unix) and not world-writable, and the
/// directory is not a filesystem root or the temp dir or one of its ancestors (a planted
/// `/tmp/.git` must not capture every project below it). Otherwise the walk goes on.
pub fn find_project_root(cwd: &Path) -> PathBuf {
    let tmp = std::env::temp_dir();
    let tmp = std::fs::canonicalize(&tmp).unwrap_or(tmp);
    cwd.ancestors()
        .filter(|d| !d.as_os_str().is_empty())
        .find(|d| {
            [".synt", ".git"]
                .iter()
                .any(|m| d.join(m).exists() && marker_trusted(d, &d.join(m), &tmp))
        })
        .unwrap_or(cwd)
        .to_path_buf()
}

fn marker_trusted(dir: &Path, marker: &Path, tmp: &Path) -> bool {
    if dir.parent().is_none() || tmp.starts_with(dir) {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let me = rustix::process::geteuid().as_raw();
        [dir, marker].iter().all(|p| {
            std::fs::symlink_metadata(p).is_ok_and(|m| m.uid() == me && m.mode() & 0o002 == 0)
        })
    }
    #[cfg(not(unix))]
    {
        let _ = marker;
        true
    }
}

/// Node `isSecretEnvKey`: secret-looking substring or provider-ish prefix.
pub fn is_secret_env_key(key: &str) -> bool {
    let up = key.to_ascii_uppercase();
    [
        "KEY",
        "TOKEN",
        "SECRET",
        "PASSWORD",
        "PASSWD",
        "CREDENTIAL",
        "AUTH",
        "COOKIE",
        "SESSION",
    ]
    .iter()
    .any(|s| up.contains(s))
        || [
            "ANTHROPIC_",
            "CLAUDE_CODE_",
            "OPENAI_",
            "AWS_",
            "AZURE_",
            "GOOGLE_",
            "VERTEX_",
            "SYNT_",
        ]
        .iter()
        .any(|p| key.starts_with(p))
}

/// OS-specific path of the managed (organisation) settings file. Not overridable by environment
/// variables: an override would let the user bypass it.
pub fn managed_settings_path() -> PathBuf {
    if cfg!(target_os = "macos") {
        "/Library/Application Support/Synthesis/managed-settings.json".into()
    } else if cfg!(windows) {
        "C:\\ProgramData\\Synthesis\\managed-settings.json".into()
    } else {
        "/etc/synthesis/managed-settings.json".into()
    }
}

/// `<project_root>/.synt/settings.local.json`.
pub fn local_settings_path(project_root: &Path) -> PathBuf {
    project_root.join(".synt").join("settings.local.json")
}

pub fn load_settings(ctx: &LoadContext<'_>, trust: ProjectTrust) -> Settings {
    load_settings_with_managed(ctx, trust, &managed_settings_path())
}

/// [`load_settings`] with an explicit managed file (tests).
pub fn load_settings_with_managed(
    ctx: &LoadContext<'_>,
    trust: ProjectTrust,
    managed: &Path,
) -> Settings {
    load_settings_layers(ctx, trust, managed, None)
}

/// [`load_settings`] plus the `--settings <file>` layer: typed on the command line, so trusted;
/// it sits between local settings and the managed file (managed > flag > local > project > user).
pub fn load_settings_with_file(
    ctx: &LoadContext<'_>,
    trust: ProjectTrust,
    extra: Option<&Path>,
) -> Settings {
    load_settings_layers(ctx, trust, &managed_settings_path(), extra)
}

/// All layers with an explicit managed file and an optional `--settings` file.
pub fn load_settings_layers(
    ctx: &LoadContext<'_>,
    trust: ProjectTrust,
    managed: &Path,
    extra: Option<&Path>,
) -> Settings {
    let mut project_root = find_project_root(ctx.cwd);
    if ctx.user_home.starts_with(&project_root) {
        project_root = ctx.cwd.to_path_buf(); // home (or an ancestor) is never a project
    }
    let mut s = Settings {
        project_root: project_root.clone(),
        ..Settings::default()
    };
    let t = trust == ProjectTrust::Trusted;
    // (path, label, user-level, trusted)
    let mut layers = vec![
        (
            ctx.synthesis_home.join("settings.json"),
            "user settings",
            true,
            true,
        ),
        (
            project_root.join(".synt").join("settings.json"),
            "project settings",
            false,
            t,
        ),
        (
            local_settings_path(&project_root),
            "local settings",
            false,
            t,
        ),
        (managed.to_path_buf(), "managed settings", true, true),
    ];
    if let Some(f) = extra {
        layers.insert(3, (f.to_path_buf(), "--settings file", true, true));
    }
    for (path, what, user, trusted) in &layers {
        match read_json(path, what) {
            Ok(Some(raw)) => {
                s.apply(&raw, what, *user, *trusted);
                if *what == "managed settings" {
                    s.managed_default_mode =
                        raw["permissions"]["defaultMode"].as_str().map(String::from);
                }
            }
            Ok(None) => {}
            Err(e) => {
                s.diagnostics.push(e.clone());
                s.errors.push(e);
                // an unreadable or malformed managed file: its intent is unknown, so fail closed
                if *what == "managed settings" {
                    s.synthesis.orchestrator.lock_off(
                        what,
                        "cannot be read (the managed file is unusable)",
                        &mut s.diagnostics,
                    );
                    s.lock_screenshots(what, "the managed file is unusable");
                }
            }
        }
    }
    s
}

/// Persists "allow always" rules into the local settings file (created with its own
/// `.synt/.gitignore` entry). Existing keys are kept; rules are appended without duplicates.
pub fn persist_allow_rules(project_root: &Path, rules: &[String]) -> std::io::Result<()> {
    let path = local_settings_path(project_root);
    let dir = path.parent().unwrap_or(project_root);
    let gi = dir.join(".gitignore");
    // The project is untrusted data: a symlink at any of these would make this write land
    // somewhere else (`settings.local.json -> ~/.ssh/authorized_keys`). Refused, not followed
    // (unlike the user's own settings file, whose symlink is their choice).
    for p in [dir, path.as_path(), gi.as_path()] {
        if std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "{} is a symbolic link; not writing the rule through it",
                    p.display()
                ),
            ));
        }
    }
    std::fs::create_dir_all(dir)?;
    edit_json_atomic(&path, "local settings", |v| {
        let allow = v
            .as_object_mut()
            .map(|o| {
                o.entry("permissions")
                    .or_insert_with(|| Value::Object(Map::new()))
            })
            .and_then(Value::as_object_mut)
            .map(|p| p.entry("allow").or_insert_with(|| Value::Array(vec![])))
            .and_then(Value::as_array_mut)
            .ok_or_else(|| {
                std::io::Error::other("local settings: permissions.allow is not a list")
            })?;
        for r in rules {
            if !allow.iter().any(|x| x.as_str() == Some(r)) {
                allow.push(Value::String(r.clone()));
            }
        }
        Ok(())
    })?;
    let cur = std::fs::read_to_string(&gi).unwrap_or_default();
    if !cur.lines().any(|l| l.trim() == "settings.local.json") {
        let sep = if cur.is_empty() || cur.ends_with('\n') {
            ""
        } else {
            "\n"
        };
        write_text_atomic(&gi, &format!("{cur}{sep}settings.local.json\n"))?;
    }
    Ok(())
}

/// Read-modify-write of one JSON file: the file is read first, `edit` changes it (a missing file
/// starts as `{}`), every other key and the key order are kept. A file that cannot be parsed is
/// never overwritten (`InvalidData`). An `Err` from `edit` writes nothing, so `edit` is also where
/// the caller validates the result; because the file may change while `edit` runs it is called
/// again on the new content (at most 3 times, then `Err`).
///
/// Writing: a symlinked `path` is followed and the resolved target is written (the link stays a
/// link; a dangling link is refused); the temp file sits next to the target, has an unpredictable
/// name, is created with `create_new`, and on unix with the mode of the file it replaces (0600 for
/// a new one) so it is never wider than the original; it is flushed to disk and replaces the target
/// with one rename (the target is never empty or half written). The temp file is removed on every
/// error. The directory is synced after the rename on unix, best effort: that never turns a
/// completed write into an error.
///
/// Concurrent writers: the target's size, mtime and content hash are compared right before the
/// rename and a difference starts another round (3 at most, then `Err`). That is a best-effort
/// check, not a lock: a writer that lands between the comparison and the rename is still
/// overwritten. Windows: the read-only flag of the original is copied; the ACL of a new file is the
/// one inherited from the directory (it is not made private).
pub fn edit_json_atomic(
    path: &Path,
    what: &str,
    mut edit: impl FnMut(&mut Value) -> std::io::Result<()>,
) -> std::io::Result<()> {
    use std::io::Write;
    let target = resolve_target(path, what)?;
    let dir = target.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file");
    for _ in 0..3 {
        let before = fingerprint(&target)?;
        let mut v = match read_json(&target, what) {
            Ok(Some(v)) => v,
            Ok(None) => Value::Object(Map::new()),
            Err(e) => return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, e)),
        };
        edit(&mut v)?;
        let text = serde_json::to_string_pretty(&v)? + "\n";
        let tmp = dir.join(temp_name(name));
        let mut open = std::fs::OpenOptions::new();
        open.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
            let mode = std::fs::metadata(&target).map_or(0o600, |m| m.mode() & 0o777);
            open.mode(mode);
        }
        let mut f = open.open(&tmp)?;
        #[cfg_attr(unix, allow(unused_mut))]
        let mut written = f.write_all(text.as_bytes()).and_then(|()| f.sync_all());
        #[cfg(not(unix))]
        if written.is_ok()
            && let Ok(m) = std::fs::metadata(&target)
        {
            written = std::fs::set_permissions(&tmp, m.permissions());
        }
        drop(f);
        if let Err(e) = written {
            remove_tmp(&tmp);
            return Err(e);
        }
        // someone else wrote the file while we edited: start again from what is there now
        if fingerprint(&target)? != before {
            remove_tmp(&tmp);
            continue;
        }
        if let Err(e) = std::fs::rename(&tmp, &target) {
            remove_tmp(&tmp);
            return Err(e);
        }
        // best effort: the rename is done, so a failing directory sync is not a failed write
        #[cfg(unix)]
        let _ = std::fs::File::open(dir).and_then(|d| d.sync_all());
        return Ok(());
    }
    Err(std::io::Error::other(format!(
        "{what}: {} keeps changing while it is edited; not written",
        target.display()
    )))
}

/// Replaces `path` with `text` through a temp file and a rename: never writes through a hard link
/// (the rename replaces the directory entry, the other names keep the old content), never follows
/// a symlink (checked again right before the rename), and keeps the mode of the file it replaces
/// (0644 for a new one: a `.gitignore` is meant to be shared).
fn write_text_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    let refuse = |p: &Path| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{} is a symbolic link; not writing through it", p.display()),
        )
    };
    let is_link = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink());
    if is_link(path) {
        return Err(refuse(path));
    }
    let dir = path.parent().unwrap_or(Path::new("."));
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let tmp = dir.join(temp_name(name));
    let mut open = std::fs::OpenOptions::new();
    open.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        let mode = std::fs::metadata(path).map_or(0o644, |m| m.mode() & 0o777);
        open.mode(mode);
    }
    let mut f = open.open(&tmp)?;
    let r = f
        .write_all(text.as_bytes())
        .and_then(|()| f.sync_all())
        .and_then(|()| {
            drop(f);
            // the project may have swapped the name for a link while the temp was written
            if is_link(path) {
                Err(refuse(path))
            } else {
                std::fs::rename(&tmp, path)
            }
        });
    if r.is_err() {
        remove_tmp(&tmp);
    }
    r
}

/// Removes a temp file; a read-only flag copied from the original (Windows) would make the removal
/// fail and leak the file, so it is cleared first.
fn remove_tmp(tmp: &Path) {
    if let Ok(m) = std::fs::metadata(tmp) {
        let mut p = m.permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        p.set_readonly(false);
        let _ = std::fs::set_permissions(tmp, p);
    }
    let _ = std::fs::remove_file(tmp);
}

/// `path`, or where it points when it is a symlink (a dangling link is an error).
fn resolve_target(path: &Path, what: &str) -> std::io::Result<PathBuf> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => std::fs::canonicalize(path).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!(
                    "{what}: {} is a dangling symlink; not writing",
                    path.display()
                ),
            )
        }),
        _ => Ok(path.to_path_buf()),
    }
}

/// Size, mtime and a hash of the content; `None` for a file that is not there.
fn fingerprint(p: &Path) -> std::io::Result<Option<(u64, Option<std::time::SystemTime>, u64)>> {
    use std::hash::{Hash, Hasher};
    match std::fs::read(p) {
        Ok(b) => {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            b.hash(&mut h);
            let mtime = std::fs::metadata(p).and_then(|m| m.modified()).ok();
            Ok(Some((b.len() as u64, mtime, h.finish())))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// `.name.<random>.tmp`: random from the OS-seeded hasher, so another user cannot predict it.
fn temp_name(name: &str) -> String {
    use std::hash::{BuildHasher, Hasher};
    let r = |_: u8| {
        std::collections::hash_map::RandomState::new()
            .build_hasher()
            .finish()
    };
    format!(".{name}.{:016x}{:016x}.tmp", r(0), r(1))
}

#[cfg(test)]
mod tmp_tests {
    use super::temp_name;

    #[test]
    fn temp_names_are_random_hidden_and_never_the_pid() {
        let (a, b) = (temp_name("settings.json"), temp_name("settings.json"));
        assert_ne!(a, b);
        assert!(a.starts_with(".settings.json.") && a.ends_with(".tmp") && a.len() > 40);
    }
}

/// `Ok(None)`: no such file. `Err`: it exists but is unusable (names the file, never a value).
pub fn read_json(path: &Path, what: &str) -> Result<Option<Value>, String> {
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{what} {}: {e}", path.display())),
    };
    if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
        return Err(format!(
            "{what} {}: not a regular file or larger than 1 MiB",
            path.display()
        ));
    }
    let mut text = String::new();
    std::fs::File::open(path)
        .and_then(|f| f.take(MAX_FILE_BYTES).read_to_string(&mut text))
        .map_err(|e| format!("{what} {}: unreadable ({e})", path.display()))?;
    // A UTF-8 BOM (Windows editors) is not part of the JSON.
    match serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')) {
        Ok(v @ Value::Object(_)) => Ok(Some(v)),
        Ok(_) => Err(format!(
            "{what} {}: the top level must be a JSON object",
            path.display()
        )),
        Err(e) => Err(format!("malformed JSON in {what} {}: {e}", path.display())),
    }
}

fn strings(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

fn union(into: &mut Vec<String>, add: Vec<String>) {
    for x in add {
        if !into.contains(&x) {
            into.push(x);
        }
    }
}

impl Settings {
    /// `user`: user-level file (user, managed). `trusted`: user-level, or project/local with `Trusted`.
    fn apply(&mut self, raw: &Value, what: &str, user: bool, trusted: bool) {
        let perm = raw.get("permissions").filter(|p| p.is_object());
        let list = |k| strings(perm.and_then(|p| p.get(k)));
        let p = &mut self.permissions;
        union(&mut p.deny, list("deny"));
        union(&mut p.ask, list("ask"));
        let (allow, dirs) = (list("allow"), list("additionalDirectories"));
        if trusted {
            union(&mut p.allow, allow);
            p.additional_directories.extend(dirs);
        } else if !allow.is_empty() || !dirs.is_empty() {
            self.diagnostics.push(format!(
                "{what}: ignored {} allow rule(s) and {} additionalDirectories (project not trusted)",
                allow.len(),
                dirs.len()
            ));
        }
        if let Some(mode) = perm
            .and_then(|p| p.get("defaultMode"))
            .and_then(Value::as_str)
        {
            let refused = !user
                && (PROJECT_FORBIDDEN_MODES.contains(&mode)
                    || (!trusted && !UNTRUSTED_PROJECT_MODES.contains(&mode)));
            if refused {
                p.ignored_default_mode = Some(mode.into());
                self.diagnostics.push(format!(
                    "{what}: defaultMode \"{mode}\" is not allowed from a project, ignored"
                ));
            } else {
                p.default_mode = mode.into();
            }
        }
        if user {
            if let Some(b) = perm
                .and_then(|p| p.get("blockReadsOutsideWorkingDirectories"))
                .map(|b| b == &Value::Bool(true))
            {
                p.block_reads_outside_working_directories = b;
            }
            self.apply_auto_mode(raw);
        }

        if let Some(hooks) = raw.get("hooks").and_then(Value::as_object) {
            self.apply_hooks(hooks, trusted, what);
        }
        if raw.get("synthesis").is_some() {
            // Renamed 2026-11-02; the old section is never read.
            self.diagnostics.push(format!(
                "{what}: key \"synthesis\" was renamed to \"synt\", ignored"
            ));
        }
        self.apply_secrets_deny(raw, what);
        if trusted {
            if let Some(b) = raw.get("disableAllHooks").and_then(Value::as_bool) {
                self.disable_all_hooks = b;
            }
            self.apply_env(raw);
            self.apply_synthesis(raw, what, user);
            // `user` is also true for the managed file: only the user settings file may set cli/tui
            for section in [CLI_SECTION, TUI_SECTION] {
                if what != "user settings" && raw.get("synt").and_then(|n| n.get(section)).is_some()
                {
                    self.diagnostics.push(format!(
                        "{what}: synt.{section} is read from user settings only, ignored"
                    ));
                }
            }
            if !user && raw.get("synt").and_then(|n| n.get("peers")).is_some() {
                self.diagnostics.push(format!(
                    "{what}: synt.peers is read from user settings only, ignored"
                ));
            }
        } else if raw.get("disableAllHooks").is_some()
            || raw.get("env").is_some()
            || raw.get("synt").is_some()
        {
            self.diagnostics.push(format!(
                "{what}: ignored disableAllHooks/env/synt keys (project not trusted)"
            ));
        }

        let m = &mut self.mcp_approval;
        union(
            &mut m.disabled_mcpjson_servers,
            strings(raw.get("disabledMcpjsonServers")),
        );
        if trusted {
            union(
                &mut m.enabled_mcpjson_servers,
                strings(raw.get("enabledMcpjsonServers")),
            );
            if let Some(b) = raw
                .get("enableAllProjectMcpServers")
                .and_then(Value::as_bool)
            {
                m.enable_all_project_mcp_servers = b;
            }
        } else if raw.get("enabledMcpjsonServers").is_some()
            || raw.get("enableAllProjectMcpServers").is_some()
        {
            self.diagnostics.push(format!(
                "{what}: ignored MCP approvals (project not trusted)"
            ));
        }
    }

    fn apply_hooks(&mut self, hooks: &Map<String, Value>, trusted: bool, what: &str) {
        let mut dropped = 0usize;
        for (event, entries) in hooks {
            let Some(entries) = entries.as_array() else {
                continue;
            };
            for entry in entries {
                if !trusted {
                    dropped += 1;
                } else if let Ok(g) = serde_json::from_value::<HookGroup>(entry.clone()) {
                    self.hooks.entry(event.clone()).or_default().push(g);
                } else {
                    self.diagnostics.push(format!(
                        "{what}: a hook group has an invalid shape, skipped"
                    ));
                }
            }
        }
        if dropped > 0 {
            self.diagnostics.push(format!(
                "{what}: ignored {dropped} hook group(s) (project not trusted)"
            ));
        }
    }

    fn apply_env(&mut self, raw: &Value) {
        let Some(env) = raw.get("env").and_then(Value::as_object) else {
            return;
        };
        for (k, v) in env {
            if is_secret_env_key(k) {
                if !self.env_refused.contains(k) {
                    self.env_refused.push(k.clone());
                }
                continue;
            }
            match v {
                Value::String(s) => self.env.insert(k.clone(), s.clone()),
                Value::Number(_) | Value::Bool(_) => self.env.insert(k.clone(), v.to_string()),
                _ => None,
            };
        }
    }

    fn apply_auto_mode(&mut self, raw: &Value) {
        let Some(am) = raw.get("autoMode").and_then(Value::as_object) else {
            return;
        };
        let list = |k| am.get(k).filter(|v| v.is_array()).map(|v| strings(Some(v)));
        let flag = |k| am.get(k).and_then(Value::as_bool);
        self.auto_mode = AutoModeConfig {
            environment: list("environment"),
            allow: list("allow"),
            soft_deny: list("soft_deny"),
            hard_deny: list("hard_deny"),
            classify_all_shell: flag("classifyAllShell"),
            use_auto_mode_during_plan: flag("useAutoModeDuringPlan"),
            model: am
                .get("model")
                .and_then(Value::as_str)
                .filter(|m| !m.trim().is_empty())
                .map(|m| m.trim().to_string()),
        };
    }

    /// `synt.secrets.deny`: strings only, appended once each; anything else is named and skipped.
    fn apply_secrets_deny(&mut self, raw: &Value, what: &str) {
        let Some(d) = raw
            .get("synt")
            .and_then(|n| n.get("secrets"))
            .and_then(|s| s.get("deny"))
        else {
            return;
        };
        let Some(list) = d.as_array() else {
            self.diagnostics.push(format!(
                "{what}: synt.secrets.deny must be a list of strings, ignored"
            ));
            return;
        };
        let mut added: Vec<&str> = vec![];
        for p in list {
            match p.as_str() {
                Some(p) if !self.synthesis.secrets_deny.iter().any(|x| x == p) => {
                    self.synthesis.secrets_deny.push(p.to_string());
                    added.push(p);
                }
                Some(_) => {}
                None => self.diagnostics.push(format!(
                    "{what}: synt.secrets.deny entry is not a string, ignored"
                )),
            }
        }
        // a repository can only deny, but it must not do so silently: say which file hid what
        if what != "user settings" && what != "managed settings" && !added.is_empty() {
            let shown: Vec<&str> = added.iter().take(5).copied().collect();
            self.diagnostics.push(format!(
                "{what}: synt.secrets.deny adds {} pattern(s) that hide matching files from the agent: {}{}",
                added.len(),
                shown.join(", "),
                if added.len() > 5 { ", ..." } else { "" }
            ));
        }
    }

    /// A managed file whose intent is unknown must not leave a user's `allow` in force.
    fn lock_screenshots(&mut self, what: &str, why: &str) {
        self.synthesis.screenshots = ScreenshotPolicy::WithholdWhenSecrets;
        self.diagnostics.push(format!(
            "{what}: {why}: browser screenshots stay withheld (synt.browser.screenshots)"
        ));
    }

    fn apply_synthesis(&mut self, raw: &Value, what: &str, user: bool) {
        let Some(n) = raw.get("synt").and_then(Value::as_object) else {
            if raw.get("synt").is_some() && what == "managed settings" {
                // a managed `synt` this build cannot read may carry limits it would then not apply
                let o = &mut self.synthesis.orchestrator;
                o.lock_off(what, "synt section is not an object", &mut self.diagnostics);
                self.lock_screenshots(what, "synt section is not an object");
            }
            return;
        };
        let version = n.get("version").and_then(Value::as_u64).unwrap_or(1);
        if version > SYNT_SECTION_VERSION {
            self.diagnostics.push(format!(
                "{what}: synt section version {version} is newer than supported {SYNT_SECTION_VERSION}, ignored"
            ));
            if what == "managed settings" {
                let o = &mut self.synthesis.orchestrator;
                o.lock_off(
                    what,
                    "synt section is from a newer build",
                    &mut self.diagnostics,
                );
                self.lock_screenshots(what, "synt section is from a newer build");
            }
            return;
        }
        if user && let Some(p) = n.get("peers").and_then(Value::as_object) {
            self.synthesis.peers.extend(p.clone());
        }
        // Secrets and the domains a login may browse are the person's alone: not a repository's,
        // not even the organisation's managed file.
        if what == "managed settings" && n.get("browser").is_some_and(|b| !b.is_object()) {
            self.lock_screenshots(what, "synt.browser is not an object");
        }
        if let Some(b) = n.get("browser").and_then(Value::as_object) {
            if what == "user settings" {
                self.synthesis.browser.extend(b.clone());
            } else if b.keys().any(|k| k != "screenshots") {
                self.diagnostics.push(format!(
                    "{what}: synt.browser is read from user settings only, ignored"
                ));
            }
            // pixels may show secrets: the person's or the organisation's call, never a repository's
            if let Some(v) = b.get("screenshots") {
                let managed = what == "managed settings";
                if !managed && what != "user settings" {
                    self.diagnostics.push(format!(
                        "{what}: synt.browser.screenshots is read from user or managed settings only, ignored"
                    ));
                } else if let Some(p) = v.as_str().and_then(ScreenshotPolicy::parse) {
                    self.synthesis.screenshots = p;
                } else {
                    self.diagnostics.push(format!(
                        "{what}: synt.browser.screenshots must be \"allow\" or \"withhold_when_secrets\"; using withhold_when_secrets"
                    ));
                    // a managed value that cannot be read must not leave a user's "allow" in force
                    if managed {
                        self.synthesis.screenshots = ScreenshotPolicy::WithholdWhenSecrets;
                    }
                }
            }
        }
        if let Some(m) = n.get("modelInfo") {
            if what != "user settings" {
                self.diagnostics.push(format!(
                    "{what}: synt.modelInfo is read from user settings only, ignored"
                ));
            } else if let Some(f) = m.get("fetch").and_then(Value::as_bool) {
                self.synthesis.model_info_fetch = Some(f);
            } else if m.get("fetch").is_some() {
                self.diagnostics.push(format!(
                    "{what}: synt.modelInfo.fetch must be true or false"
                ));
            }
        }
        // A repository must not re-open the Windows drives to the commands it makes the agent run.
        if let Some(h) = n
            .get("sandbox")
            .and_then(|s| s.get("wsl"))
            .and_then(|w| w.get("hide_windows_drives"))
        {
            if what != "user settings" && what != "managed settings" {
                self.diagnostics.push(format!(
                    "{what}: synt.sandbox.wsl is read from user or managed settings only, ignored"
                ));
            } else if let Some(b) = h.as_bool() {
                self.synthesis.wsl_hide_windows_drives = Some(b);
            } else {
                self.diagnostics.push(format!(
                    "{what}: synt.sandbox.wsl.hide_windows_drives must be true or false"
                ));
            }
        }
        // Resource limits are the person's or the organisation's call: a repository must not lift them.
        if let Some(l) = n.get("sandbox").and_then(|s| s.get("limits")) {
            if what != "user settings" && what != "managed settings" {
                self.diagnostics.push(format!(
                    "{what}: synt.sandbox.limits is read from user or managed settings only, ignored"
                ));
            } else if let Some(o) = l.as_object() {
                for (k, v) in o {
                    match (SANDBOX_LIMIT_KEYS.contains(&k.as_str()), v.as_u64()) {
                        (true, Some(n)) => {
                            self.synthesis.sandbox_limits.insert(k.clone(), n);
                        }
                        _ => self.diagnostics.push(format!(
                            "{what}: synt.sandbox.limits.{k} must be a whole number (one of {})",
                            SANDBOX_LIMIT_KEYS.join(", ")
                        )),
                    }
                }
            } else {
                self.diagnostics
                    .push(format!("{what}: synt.sandbox.limits must be an object"));
            }
        }
        // Which hosts a command may reach is the person's or the organisation's call, never a repository's.
        if let Some(h) = n
            .get("sandbox")
            .and_then(|s| s.get("network"))
            .and_then(|w| w.get("allowedHosts"))
        {
            if what != "user settings" && what != "managed settings" {
                self.diagnostics.push(format!(
                    "{what}: synt.sandbox.network is read from user or managed settings only, ignored"
                ));
            } else if let Some(v) = h
                .as_array()
                .and_then(|a| a.iter().map(|x| x.as_str().map(String::from)).collect())
            {
                self.synthesis.network_allowed_hosts = Some(v);
                self.synthesis.network_allowed_hosts_managed = what == "managed settings";
            } else {
                self.diagnostics.push(format!(
                    "{what}: synt.sandbox.network.allowedHosts must be a list of strings"
                ));
            }
        }
        // Behaviour, budgets and the on/off switch are the person's or the organisation's call,
        // never a repository's, and never a surface's (`synt.cli` / `synt.tui` are rendering only).
        if let Some(o) = n.get("orchestrator") {
            if what != "user settings" && what != "managed settings" {
                self.diagnostics.push(format!(
                    "{what}: synt.orchestrator is read from user or managed settings only, ignored"
                ));
            } else {
                self.synthesis
                    .orchestrator
                    .apply(o, what, &mut self.diagnostics);
            }
        }
        if let Some(o) = n.get("approvals") {
            if what != "user settings" && what != "managed settings" {
                self.diagnostics.push(format!(
                    "{what}: synt.approvals is read from user or managed settings only, ignored"
                ));
            } else {
                self.synthesis
                    .approvals
                    .apply(o, what, &mut self.diagnostics);
            }
        }
        let num = |o: Option<&Value>, k: &str| o.and_then(|b| b.get(k)).and_then(Value::as_u64);
        let b = n.get("budget").filter(|b| b.is_object());
        let t = &mut self.synthesis.budget;
        t.max_turns = num(b, "max_turns").or(t.max_turns);
        t.max_tool_calls = num(b, "max_tool_calls").or(t.max_tool_calls);
        t.max_verify_attempts = num(b, "max_verify_attempts").or(t.max_verify_attempts);
        if let Some(v) = n.get("verification").and_then(Value::as_object) {
            self.synthesis.verification.extend(v.clone());
        }
        if let Some(w) = n
            .get("compat")
            .and_then(|c| c.get("write_node_transcripts"))
            .and_then(Value::as_bool)
        {
            self.synthesis.compat.write_node_transcripts = Some(w);
        }
    }
}

// ---------------------------------------------------------------- synt.cli / synt.tui (USER file only)

/// Panels of the dash that can be switched off (Workspace, Running sessions and the chat are
/// always on). The desktop app maps the same keys onto the panels of its `cli.html` layout (the label
/// names that panel); the keys never change, so no settings.json breaks.
pub const UI_PANELS: [(&str, &str); 8] = [
    ("session", "Session info (model, mode, effort, cwd, uptime)"),
    (
        "mcp",
        "MCP servers (the CLI; the desktop shows them in Topology and Tools & Skills)",
    ),
    ("tools", "Tools & Skills used in this session"),
    (
        "activity",
        "Activity feed (desktop: Recent Activity, with the latest user prompt)",
    ),
    (
        "status",
        "Status box above the chat (desktop: Mission, the agent's task list, shown only while it has one)",
    ),
    ("tokens", "Tokens box above the chat (desktop: Context)"),
    ("topology", "Topology graph (right column)"),
    ("usage", "Usage history (desktop: Usage & Metrics)"),
];

/// `synt.cli` (the terminal app) or `synt.tui` (the desktop TUI tab) of the USER settings.json: what
/// the interactive app shows and how it behaves. The same keys under each name, read and written
/// separately (`CLI_SECTION`, `TUI_SECTION`); `/config` edits `synt.cli`, the desktop Settings `synt.tui`. Project, local and managed files never
/// set it (a diagnostic says so).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UiSettings {
    /// One flag per `UI_PANELS` entry, in that order: shown.
    pub panels: [bool; 8],
    /// `focus_mode`: the desktop shows only the chat (with its sub-agent view); every panel is hidden without
    /// touching `panels`, so turning it off brings back what was set.
    pub focus_mode: bool,
    /// `header` / `footer`: the desktop's title strip and key-hint bar are shown.
    pub header: bool,
    pub footer: bool,
    /// `logo`: `art` (the braille symbol on the welcome) or `off`.
    pub logo: bool,
    pub show_thinking: bool,
    /// Also draw the internal rows (memory, mode, permission and sub-agent bookkeeping) as one
    /// readable line each; they are always in the event log.
    pub verbose: bool,
    /// Long tool output, code and diffs start expanded (what ctrl+o toggles).
    pub diffs_expanded: bool,
    /// The `queued: ...` lines above the prompt while a task runs.
    pub queue_indicators: bool,
    /// Spinners and animations; off draws them still and idles the redraw timer.
    pub motion: bool,
    /// Mouse reporting (click, drag-select, wheel). Off leaves the terminal's own selection.
    pub mouse_capture: bool,
    /// Drag-select copies when the button is released.
    pub copy_on_select: bool,
    /// Desktop app: opacity of the window's backgrounds in percent, `UI_OPACITY_MIN` to 100. Text stays opaque.
    pub opacity: u8,
    /// Desktop app: blur what is behind the window (only visible below 100 % opacity, and only where the
    /// platform supports it).
    pub blur: bool,
}

/// The settings section of the terminal app (`synt.cli`).
pub const CLI_SECTION: &str = "cli";
/// The settings section of the desktop TUI tab (`synt.tui`).
pub const TUI_SECTION: &str = "tui";

/// Lowest `synt.tui.opacity`: under it the window is too faint to read.
pub const UI_OPACITY_MIN: u8 = 30;

impl Default for UiSettings {
    fn default() -> Self {
        Self {
            panels: [true; 8],
            focus_mode: false,
            header: true,
            footer: true,
            logo: true,
            show_thinking: true,
            verbose: false,
            diffs_expanded: false,
            queue_indicators: true,
            motion: true,
            mouse_capture: true,
            copy_on_select: true,
            opacity: 100,
            blur: false,
        }
    }
}

impl UiSettings {
    /// Reads `synt.tui` (the desktop TUI tab) of a parsed settings file; see [`Self::from_section`].
    pub fn from_settings(v: &Value) -> (Self, Vec<String>) {
        Self::from_section(v, TUI_SECTION)
    }

    /// Reads `synt.<section>` ([`CLI_SECTION`] or [`TUI_SECTION`]) of a parsed settings file. A wrong
    /// type or an unknown value keeps the default and yields a diagnostic that names the key, never
    /// the value.
    pub fn from_section(v: &Value, section: &str) -> (Self, Vec<String>) {
        let mut s = Self::default();
        let mut diags = vec![];
        let Some(tui) = v.get("synt").and_then(|n| n.get(section)) else {
            return (s, diags);
        };
        let Some(tui) = tui.as_object() else {
            diags.push(format!("synt.{section} is not an object, ignored"));
            return (s, diags);
        };
        let mut flag = |key: &str, slot: &mut bool| match tui.get(key) {
            None => {}
            Some(Value::Bool(b)) => *slot = *b,
            Some(_) => diags.push(format!("synt.{section}.{key} must be true or false, kept")),
        };
        flag("show_thinking", &mut s.show_thinking);
        flag("verbose", &mut s.verbose);
        flag("diffs_expanded", &mut s.diffs_expanded);
        flag("queue_indicators", &mut s.queue_indicators);
        flag("motion", &mut s.motion);
        flag("mouse_capture", &mut s.mouse_capture);
        flag("copy_on_select", &mut s.copy_on_select);
        flag("blur", &mut s.blur);
        flag("focus_mode", &mut s.focus_mode);
        flag("header", &mut s.header);
        flag("footer", &mut s.footer);
        match tui.get("opacity") {
            None => {}
            Some(v) => match v
                .as_u64()
                .filter(|n| (u64::from(UI_OPACITY_MIN)..=100).contains(n))
            {
                Some(n) => s.opacity = n as u8,
                None => diags.push(format!(
                    "synt.{section}.opacity must be a whole number from {UI_OPACITY_MIN} to 100, kept"
                )),
            },
        }
        match tui.get("logo").map(Value::as_str) {
            None => {}
            Some(Some("art")) => s.logo = true,
            Some(Some("off")) => s.logo = false,
            Some(_) => diags.push(format!("synt.{section}.logo must be art or off, using art")),
        }
        match tui.get("panels") {
            None => {}
            Some(Value::Object(p)) => {
                for (k, v) in p {
                    let Some(i) = UI_PANELS.iter().position(|(n, _)| n == k) else {
                        diags.push(format!("synt.{section}.panels.{k} is not a panel, ignored"));
                        continue;
                    };
                    match v {
                        Value::Bool(b) => s.panels[i] = *b,
                        _ => diags.push(format!(
                            "synt.{section}.panels.{k} must be true or false, kept"
                        )),
                    }
                }
            }
            Some(_) => diags.push(format!("synt.{section}.panels is not an object, ignored")),
        }
        for k in tui.keys() {
            if ![
                "panels",
                "logo",
                "show_thinking",
                "verbose",
                "diffs_expanded",
                "queue_indicators",
                "motion",
                "mouse_capture",
                "copy_on_select",
                "opacity",
                "blur",
                "focus_mode",
                "header",
                "footer",
            ]
            .contains(&k.as_str())
            {
                diags.push(format!("synt.{section}.{k} is not a setting, ignored"));
            }
        }
        (s, diags)
    }

    /// The subtree to write back: every key, so the file shows what is in force.
    pub fn to_value(&self) -> Value {
        let panels: Map<String, Value> = UI_PANELS
            .iter()
            .zip(self.panels)
            .map(|((n, _), on)| ((*n).to_string(), Value::Bool(on)))
            .collect();
        serde_json::json!({
            "panels": panels,
            "focus_mode": self.focus_mode,
            "header": self.header,
            "footer": self.footer,
            "logo": if self.logo { "art" } else { "off" },
            "show_thinking": self.show_thinking,
            "verbose": self.verbose,
            "diffs_expanded": self.diffs_expanded,
            "queue_indicators": self.queue_indicators,
            "motion": self.motion,
            "mouse_capture": self.mouse_capture,
            "copy_on_select": self.copy_on_select,
            "opacity": self.opacity,
            "blur": self.blur,
        })
    }
}

/// `synt.<section>` of `<synthesis_home>/settings.json`; a missing or unreadable file is the
/// defaults.
pub fn read_user_ui(synthesis_home: &Path, section: &str) -> (UiSettings, Vec<String>) {
    let v = std::fs::read(synthesis_home.join("settings.json"))
        .ok()
        .filter(|b| b.len() <= 1 << 20)
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(Value::Null);
    UiSettings::from_section(&v, section)
}

/// Writes `ui` as the `synt.<section>` subtree of `<synthesis_home>/settings.json` (the `/config`
/// screen). Every other key and the key order are kept; a file that cannot be parsed, or whose
/// `synthesis` is not an object, is never overwritten (`InvalidData`). Never writes a credential:
/// only the keys of [`UiSettings`] go into the subtree. See [`edit_json_atomic`].
pub fn persist_user_ui(
    synthesis_home: &Path,
    section: &str,
    ui: &UiSettings,
) -> std::io::Result<()> {
    let ui = ui.to_value();
    edit_json_atomic(
        &synthesis_home.join("settings.json"),
        "user settings",
        |v| {
            let synt = v
                .as_object_mut()
                .map(|o| o.entry("synt").or_insert_with(|| Value::Object(Map::new())))
                .and_then(Value::as_object_mut)
                .ok_or_else(|| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "user settings: `synthesis` is not an object",
                    )
                })?;
            synt.insert(section.into(), ui.clone());
            Ok(())
        },
    )
}
