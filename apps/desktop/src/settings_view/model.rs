//! The Settings view's model: no gpui. It maps the schema of `synthesis-settings-ui` to controls, runs
//! the edit / confirm / reset flow against the USER settings file, and reads the read-only info
//! (providers' key status, MCP servers, AGENTS.md files, skills). Everything is reached through the
//! injected [`Cfg`], so tests run on a temporary `SYNT_HOME` and never touch `~/.synt`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use synthesis_app::mcp::{ServerNet, plan};
use synthesis_app::mcp_cfg;
use synthesis_app::model_cfg::{self, Edit as ModelEdit, Models};
use synthesis_app::provider_cfg::{
    self, Confirm, Ctx, Draft as ProviderDraft, Entry as ProviderEntry, Import, Preflight,
};
use synthesis_app::{Homes, load_config};
use synthesis_config::secrets::{Backend, Binding, SecretText, Secrets, SetError as KeyError};
use synthesis_config::{
    Env, LoadContext, ProjectTrust, env_credential, env_credential_blocked, resolve_credential,
    saved_ref,
};
use synthesis_settings::load_settings_with_managed;
use synthesis_settings_ui::{
    Compound, Edit, Field, Kind, ListEdit, ListItem, Origin, Section, SetError, SettingsStore,
    merge_price,
};

/// The Super Agent switch (`synthesis-settings-ui` schema). Written only by the person, after the disclosure.
pub const ORCHESTRATOR: &str = "synt.orchestrator.enabled";
pub const PRICING: &str = "synt.pricing";
pub const SERVER_TOOLS: &str = "synt.mcp.servers";
/// Shown instead of the MCP editor in WSL mode.
pub const MCP_IN_ENGINE: &str = "The engine runs in WSL and reads the MCP servers of its own ~/.synt/synt.json (and its own keys). They are not edited here.";

/// Why the switch cannot be used on this platform (`windows`: native Windows, where outcomes are refused).
fn orchestrator_platform_lock(windows: bool) -> Option<String> {
    windows.then(|| synthesis_view::outcomes::WSL2_REFUSAL.to_string())
}

/// A closed enable gate locks the switch while it is off (turning it off stays possible).
fn orchestrator_gate_lock(gate_refusal: Option<&str>, currently_on: bool) -> Option<String> {
    gate_refusal.filter(|_| !currently_on).map(String::from)
}

/// Writes `synt.orchestrator.enabled` = `on` to the USER settings file through the same store the Settings rows
/// use (managed lock, atomic write, other keys kept). The Super Agent tab calls this after its own confirm.
pub fn write_orchestrator(env: &Env, on: bool) -> Result<(), String> {
    write_orchestrator_gated(env, on, synthesis_app::outcome_policy::gate_refusal())
}

fn write_orchestrator_gated(env: &Env, on: bool, gate_refusal: Option<&str>) -> Result<(), String> {
    if let Some(why) = orchestrator_platform_lock(cfg!(windows)) {
        return Err(why);
    }
    // a closed enable gate refuses turning it on (turning it off stays possible)
    if let Some(why) = gate_refusal.filter(|_| on) {
        return Err(why.into());
    }
    let h = synthesis_app::homes(env)?;
    let none = h.synthesis.join("no-project");
    let mut s = SettingsStore::open(
        &LoadContext {
            cwd: &none,
            synthesis_home: &h.synthesis,
            user_home: &h.user,
            env,
        },
        ProjectTrust::Untrusted,
        &synthesis_settings::managed_settings_path(),
        None,
    );
    s.set_confirmed(ORCHESTRATOR, json!(on))
        .map(drop)
        .map_err(|e| e.to_string())
}

/// Keys whose lock (platform or managed) the model checks itself before asking the store.
fn guarded(key: &str) -> bool {
    key == "synt.tui.blur" || key.starts_with("synt.desktop.wsl.") || key == ORCHESTRATOR
}

/// Everything the model reads from the outside.
/// Shown instead of the Windows trust store in WSL mode.
pub const TRUST_IN_ENGINE: &str = "Remembered trust is managed in the engine (WSL): use /trust in the TUI tab. The Windows store is not used for those folders.";

/// Shown where the Windows file cannot be used because the engine runs in WSL (the native editor, Test connection).
pub const PROVIDERS_IN_ENGINE: &str = "The engine runs in WSL and reads the providers of its own ~/.synt/synt.json (and its own keys), not the Windows file. Providers are edited in the engine's file; Test connection is not available here.";

/// Where the custom providers live when the engine runs in WSL: the engine's own `~/.synt/synt.json`, reached
/// through the engine's `provider.*` protocol calls (a fake in tests). References only (ADR-011).
pub trait ProviderSink: Send + Sync {
    fn list(&self) -> Result<Vec<ProviderEntry>, String>;
    fn draft(&self, id: &str) -> Result<ProviderDraft, String>;
    fn confirm(&self, d: &ProviderDraft) -> Result<Option<Confirm>, String>;
    fn save(&self, d: &ProviderDraft, editing: bool) -> Result<(), String>;
    fn remove(&self, id: &str) -> Result<(), String>;
    fn secret_set(&self, key: &NewKey, allow_file: bool) -> Result<Stored, String>;
    fn secret_delete(&self, name: &str) -> Result<(), String>;
}

/// A pasted key on its way to the store, with the form it belongs to: the store side checks that
/// the form can be saved before it replaces any key.
#[derive(Clone, Debug)]
pub struct NewKey {
    pub draft: ProviderDraft,
    pub editing: bool,
    pub name: String,
    pub value: SecretText,
    pub bind: Binding,
}

/// What became of a key the person asked to save.
#[derive(Debug, PartialEq)]
pub enum Stored {
    Saved(Backend),
    /// Nothing was saved: only an unencrypted file could take it, and that needs consent.
    NoSecureStore(String),
}

/// Where the Settings view writes saved keys: this computer, or the engine in WSL (which never
/// returns one). Every call blocks (the system may ask the person to unlock its store): run it off
/// the UI thread.
#[derive(Clone)]
pub enum KeyStore {
    Local {
        home: PathBuf,
        user_home: PathBuf,
        env: Env,
        secrets: Secrets,
    },
    Engine(Arc<dyn ProviderSink>),
}

impl KeyStore {
    pub fn set(&self, k: &NewKey, allow_file: bool) -> Result<Stored, String> {
        match self {
            KeyStore::Local {
                home,
                user_home,
                env,
                secrets,
            } => {
                let ctx = Ctx {
                    home,
                    user_home,
                    env,
                };
                match provider_cfg::set_secret(
                    &ctx, secrets, &k.draft, k.editing, &k.name, &k.value, &k.bind, allow_file,
                ) {
                    Ok(b) => Ok(Stored::Saved(b)),
                    Err(KeyError::NoSecureStore(why)) => Ok(Stored::NoSecureStore(why)),
                    Err(KeyError::Failed(why)) => Err(why),
                }
            }
            KeyStore::Engine(s) => s.secret_set(k, allow_file),
        }
    }
    pub fn delete(&self, name: &str) -> Result<(), String> {
        match self {
            KeyStore::Local { home, secrets, .. } => {
                provider_cfg::delete_secret(home, secrets, name)
            }
            KeyStore::Engine(s) => s.secret_delete(name),
        }
    }
    /// Copies a key the person already has (variable, file, `auth.json`) into this computer's
    /// store and points the provider at it. An engine in WSL has no such call.
    pub fn import(&self, id: &str, hash: &str, allow_file: bool) -> Result<Stored, String> {
        let KeyStore::Local {
            home,
            user_home,
            env,
            secrets,
        } = self
        else {
            return Err("a key inside WSL is not imported here: paste it instead".into());
        };
        let ctx = Ctx {
            home,
            user_home,
            env,
        };
        match provider_cfg::import_key(&ctx, secrets, id, hash, allow_file) {
            Ok(b) => Ok(Stored::Saved(b)),
            Err(KeyError::NoSecureStore(why)) => Ok(Stored::NoSecureStore(why)),
            Err(KeyError::Failed(why)) => Err(why),
        }
    }
    /// The value, for the reveal control: read in this process, never over a link to an engine.
    pub fn reveal(&self, name: &str) -> Result<SecretText, String> {
        match self {
            KeyStore::Local { secrets, .. } => secrets.reveal(name),
            KeyStore::Engine(_) => Err("a key saved inside WSL is not shown here".into()),
        }
    }
}

type ProviderList = Result<Vec<ProviderEntry>, String>;

/// Lists the engine's providers on a worker thread (the first call may boot the distro);
/// [`Model::poll_provider_list`] collects them.
fn list_in_background(s: Arc<dyn ProviderSink>, slot: Arc<Mutex<Option<ProviderList>>>) {
    std::thread::spawn(move || {
        *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(s.list());
    });
}

/// The real sink: one engine process in the distro, started on first use (a cold distro can take a minute,
/// so the first call is made on a worker thread) and kept while the Settings view is open.
struct WslSink {
    env: Env,
    home: PathBuf,
    cwd: PathBuf,
    conn: Mutex<Option<(crate::engine::Engine, Box<dyn Send>)>>,
}

impl WslSink {
    fn with<T>(
        &self,
        f: impl FnOnce(&crate::remote::Remote) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut g = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        if g.as_ref()
            .is_none_or(|(e, _)| e.remote().is_none_or(|r| r.is_dead()))
        {
            let spec = crate::remote::StartSpec::default();
            let (e, rx) = crate::wsl::start(&self.env, &self.home, &self.cwd, &spec)?;
            *g = Some((e, Box::new(rx)));
        }
        let r = g
            .as_ref()
            .and_then(|(e, _)| e.remote())
            .ok_or("no engine")?;
        f(r)
    }
}

impl ProviderSink for WslSink {
    fn list(&self) -> ProviderList {
        self.with(|r| r.provider_list())
    }
    fn draft(&self, id: &str) -> Result<ProviderDraft, String> {
        self.with(|r| r.provider_draft(id))
    }
    fn confirm(&self, d: &ProviderDraft) -> Result<Option<Confirm>, String> {
        self.with(|r| r.provider_confirm(d))
    }
    fn save(&self, d: &ProviderDraft, editing: bool) -> Result<(), String> {
        self.with(|r| r.provider_save(d, editing))
    }
    fn remove(&self, id: &str) -> Result<(), String> {
        self.with(|r| r.provider_remove(id))
    }
    fn secret_set(&self, key: &NewKey, allow_file: bool) -> Result<Stored, String> {
        self.with(|r| r.secret_set(key, allow_file))
    }
    fn secret_delete(&self, name: &str) -> Result<(), String> {
        self.with(|r| r.secret_delete(name))
    }
}

/// WSL mode is on, or its setting cannot be read (then nothing of the host's store is touched either).
fn wsl_mode(home: &std::path::Path) -> bool {
    host_store_off(crate::wsl::enabled(home))
}

/// Fail closed: an unreadable WSL setting is WSL mode.
fn host_store_off(wsl: Result<bool, String>) -> bool {
    wsl.unwrap_or(true)
}

#[cfg(test)]
mod wsl_tests {
    use super::*;

    #[test]
    fn the_windows_trust_store_is_left_alone_in_wsl_mode_and_when_the_setting_is_unreadable() {
        assert!(host_store_off(Ok(true)));
        assert!(host_store_off(Err("bad settings".into())));
        assert!(!host_store_off(Ok(false)));
    }
}

#[derive(Clone)]

pub struct Cfg {
    pub env: Env,
    /// `SYNT_HOME`.
    pub home: PathBuf,
    pub user_home: PathBuf,
    pub cwd: PathBuf,
    /// The organisation file (`synthesis_settings::managed_settings_path()` in the app).
    pub managed: PathBuf,
    pub trust: ProjectTrust,
}

impl Cfg {
    pub fn from_env(env: &Env, cwd: PathBuf, trust: ProjectTrust) -> Result<Self, String> {
        let h = synthesis_app::homes(env)?;
        Ok(Cfg {
            env: env.clone(),
            home: h.synthesis,
            user_home: h.user,
            cwd,
            managed: synthesis_settings::managed_settings_path(),
            trust,
        })
    }
    fn homes(&self) -> Homes {
        Homes {
            user: self.user_home.clone(),
            synthesis: self.home.clone(),
        }
    }
}

/// What the person did to a field.
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    Bool(bool),
    Choice(String),
    /// The text of a number input.
    Text(String),
    /// One item typed into a list editor.
    Add(String),
    Remove(usize),
    /// A whole value (the price table).
    Json(Value),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Saved,
    /// Waiting for [`Model::confirm`] / [`Model::cancel`].
    NeedsConfirm,
    /// The reason is in [`Model::errors`].
    Rejected,
}

/// A write that waits for the person to accept the risk.
#[derive(Clone, Debug, PartialEq)]
pub struct Pending {
    pub key: String,
    pub label: String,
    pub action: Action,
    /// One sentence from the schema (`Edit::Confirm`).
    pub reason: String,
    /// What exactly is written, shown in full: the rule, the folder, the entry or the new value.
    pub detail: Option<String>,
}

/// What a confirmed [`Pending`] does to the user file.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Set(Value),
    List(ListEdit),
    Reset,
    Compound(Box<Compound>),
    Tools {
        server: String,
        read: Vec<String>,
        write: Vec<String>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Control {
    Switch(bool),
    Choice {
        opts: &'static [&'static str],
        cur: String,
    },
    Number {
        text: String,
        range: String,
    },
    /// Choices that can be on together; none: every one asks.
    Multi {
        opts: &'static [&'static str],
        on: Vec<String>,
    },
    /// The entries of the user file (the ones in force when the row is locked).
    List(Vec<String>),
    /// A whole percentage dragged on a slider.
    Slider {
        min: u64,
        max: u64,
        value: u64,
    },
    /// A value shown, never written (summary only: no object contents).
    Static(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub key: String,
    /// The card heading inside the tab.
    pub group: &'static str,
    pub label: String,
    pub help: String,
    pub control: Control,
    /// What a list shows when the user file has no entry.
    pub empty: &'static str,
    /// Entries of other files, with the file's name: in force, never edited here.
    pub others: Vec<(&'static str, String)>,
    pub origin: Origin,
    pub restart: bool,
    /// The default, as text.
    pub default: String,
    /// Read by the CLI only: the desktop view has nothing to apply.
    pub terminal_only: bool,
    /// Written in this run and a running session keeps the old value.
    pub changed: bool,
    pub resettable: bool,
    /// Why the control is disabled.
    pub locked: Option<String>,
    pub confirm: bool,
    /// Higher layers that hold the key but may not set it.
    pub refused: Vec<String>,
    pub error: Option<String>,
}

pub struct Group {
    pub section: Section,
    pub rows: Vec<Row>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct McpRow {
    pub name: String,
    pub transport: String,
    pub scope: String,
    /// Host of the URL or the command name; never arguments, query strings or headers.
    pub target: String,
    /// Known only for a running session; the desktop does not hold the engine here.
    pub tools: Option<usize>,
}

/// Provider key status: names of variables only, never a value (ADR-011).
#[derive(Clone, Debug, PartialEq)]
pub struct KeyStatus {
    pub provider: String,
    pub label: String,
    pub set: bool,
}

/// A server a project file defines.
#[derive(Clone, Debug, PartialEq)]
pub struct ProjectServer {
    pub name: String,
    /// The `enabledMcpjsonServers` entry that approves exactly this definition.
    pub approval: String,
    /// What it runs or calls, in full.
    pub preview: String,
    pub approved: bool,
    /// `disabledMcpjsonServers` names it.
    pub disabled: bool,
}

/// Where the doctor thread leaves its rows (or its timeout).
type DoctorSlot = Arc<Mutex<Option<Result<Vec<synthesis_app::doctor::Row>, String>>>>;

/// The four prices of a row of `synt.pricing`, as typed (the cache ones may be empty).
pub const PRICE_KEYS: [&str; 4] = [
    "input_per_mtok",
    "output_per_mtok",
    "cache_read_per_mtok",
    "cache_write_per_mtok",
];

pub struct Model {
    pub cfg: Cfg,
    /// The model choices of the user `synt.json`, or why they cannot be edited here.
    pub models: Result<Models, String>,
    /// `provider/model` of the configured and discovered models, for the pickers.
    pub known_models: Vec<String>,
    /// This computer's saved keys (tests put a fake store here).
    secrets: Secrets,
    pub store: SettingsStore,
    pub filter: String,
    pub errors: BTreeMap<String, String>,
    pub pending: Option<Pending>,
    /// Loader diagnostics after the last write.
    pub diag: Vec<String>,
    /// Keys written in this run whose change needs a new session.
    pub changed: BTreeSet<String>,
    pub mcp: Vec<McpRow>,
    /// The servers of the user `synt.json`, or why they cannot be edited here.
    pub mcp_user: Result<Vec<mcp_cfg::Server>, String>,
    pub mcp_project: Vec<ProjectServer>,
    /// Folders remembered as trusted (user store), oldest first, each with whether its trusted configuration
    /// still matches the fingerprint taken when it was trusted (`None`: a parent grant or a missing folder).
    pub trusted: Vec<(synthesis_session::trust::TrustRecord, Option<bool>)>,
    /// Rows of the trust store ignored because their MAC does not verify.
    pub trust_unverified: usize,
    /// Why the trust store could not be read (the list is then empty).
    pub trust_error: Option<String>,
    pub mcp_error: Option<String>,
    pub providers: Vec<KeyStatus>,
    /// The custom providers of the user `synt.json` (raw entries, never a key), or why they cannot be listed or edited.
    pub prov_entries: Vec<ProviderEntry>,
    pub prov_error: Option<String>,
    /// What "Save into secure storage" would copy, by provider id (or why it cannot); empty in
    /// WSL mode.
    pub imports: BTreeMap<String, Result<Import, String>>,
    /// The provider whose connection is being tested, and the last answer `(provider, text)`.
    pub prov_testing: Option<String>,
    pub prov_result: Option<(String, String)>,
    prov_slot: Arc<Mutex<Option<String>>>,
    /// WSL mode: the providers are the engine's (see [`ProviderSink`]); `None` is the native file.
    prov_sink: Option<Arc<dyn ProviderSink>>,
    /// The sink was given (tests): it is not replaced when the WSL setting is read again.
    prov_sink_fixed: bool,
    /// The first list of the engine's providers is on its way ([`Model::poll_provider_list`]).
    pub prov_loading: bool,
    prov_list_slot: Arc<Mutex<Option<ProviderList>>>,
    pub agents_md: Vec<(PathBuf, bool)>,
    /// The checks of `/doctor`, read-only; `None` while they run (or after they timed out: `doctor_error`).
    pub doctor: Option<Vec<synthesis_app::doctor::Row>>,
    pub doctor_error: Option<String>,
    doctor_slot: DoctorSlot,
    /// `(name, description, source)`.
    pub skills: Vec<(String, String, String)>,
    /// Why the WSL toggle is locked on this machine; asked again (on a worker thread) each time the view
    /// opens, and [`crate::wsl::CHECKING`] meanwhile.
    pub wsl_lock: Option<String>,
    wsl_busy: bool,
    wsl_slot: Arc<Mutex<Option<Option<String>>>>,
}

/// `synt.tui` keys the CLI reads and the desktop view does not (it has no mouse mode or queue lines,
/// and its welcome and cards are the design's).
const TERMINAL_ONLY: [&str; 5] = [
    "synt.tui.logo",
    "synt.tui.diffs_expanded",
    "synt.tui.queue_indicators",
    "synt.tui.mouse_capture",
    "synt.tui.copy_on_select",
];

/// Why the window cannot blur what is behind it on this platform (`None`: it can). GPUI blurs on macOS
/// (NSVisualEffectView) and Windows (acrylic); on Linux only some Wayland compositors do, and X11 never.
pub fn blur_unsupported() -> Option<&'static str> {
    (!cfg!(any(target_os = "macos", target_os = "windows")))
        .then_some("window blur is not available on Linux (it depends on the compositor)")
}

fn matches(f: &Field, q: &str) -> bool {
    q.is_empty()
        || [&f.key, &f.label, &f.help]
            .iter()
            .any(|s| s.to_lowercase().contains(q))
}

/// A value for display. Objects and lists of non-strings are summarised, never printed.
pub fn show_value(v: &Value) -> String {
    match v {
        Value::Null => "(none)".into(),
        Value::String(s) => s.clone(),
        Value::Object(o) => format!("{} entries", o.len()),
        Value::Array(a) if a.iter().all(Value::is_string) => a
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(", "),
        Value::Array(a) => format!("{} entries", a.len()),
        v => v.to_string(),
    }
}

/// Whether `path` may be handed to the system's "open": a regular file itself (never a link, which
/// a repository can point anywhere), a Markdown or JSON name, and not executable (macOS `open` runs
/// an executable in Terminal). Anything else is only shown in the file manager.
pub fn openable(path: &std::path::Path) -> bool {
    let Ok(m) = std::fs::symlink_metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    if std::os::unix::fs::PermissionsExt::mode(&m.permissions()) & 0o111 != 0 {
        return false;
    }
    let text = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("json"));
    m.file_type().is_file() && text
}

pub fn origin_label(o: Origin) -> &'static str {
    match o {
        Origin::Default => "default",
        Origin::User => "user",
        Origin::Project => "project",
        Origin::Local => "local",
        Origin::Flag => "flag",
        Origin::Managed => "managed",
    }
}

fn host_of(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let auth = rest.split(['/', '?', '#']).next().unwrap_or("");
    auth.rsplit('@').next().unwrap_or("").to_string()
}

impl Model {
    pub fn open(cfg: Cfg) -> Self {
        let store = SettingsStore::open(
            &LoadContext {
                cwd: &cfg.cwd,
                synthesis_home: &cfg.home,
                user_home: &cfg.user_home,
                env: &cfg.env,
            },
            cfg.trust,
            &cfg.managed,
            None,
        );
        let mut m = Model {
            secrets: Secrets::open(&cfg.home),
            cfg,
            store,
            models: Ok(Models::default()),
            known_models: vec![],
            filter: String::new(),
            errors: BTreeMap::new(),
            pending: None,
            diag: vec![],
            changed: BTreeSet::new(),
            mcp: vec![],
            trusted: vec![],
            trust_unverified: 0,
            trust_error: None,
            mcp_error: None,
            mcp_user: Ok(vec![]),
            mcp_project: vec![],
            providers: vec![],
            prov_entries: vec![],
            prov_error: None,
            imports: BTreeMap::new(),
            prov_testing: None,
            prov_result: None,
            prov_slot: Arc::default(),
            prov_sink: None,
            prov_sink_fixed: false,
            prov_loading: false,
            prov_list_slot: Arc::default(),
            agents_md: vec![],
            doctor: None,
            doctor_error: None,
            doctor_slot: Arc::default(),
            skills: vec![],
            wsl_lock: None,
            wsl_busy: false,
            wsl_slot: Arc::default(),
        };
        m.recheck_wsl();
        m.refresh_info();
        m
    }

    /// Asks `wsl.exe --status` again (the view opened): WSL installed or broken since changes the toggle.
    /// True when a check was started (poll it with [`Model::poll_wsl`]); false when one is already running.
    pub fn recheck_wsl(&mut self) -> bool {
        self.recheck_with(cfg!(windows), crate::wsl::toggle_lock)
    }

    /// [`Model::recheck_wsl`] with the platform and the check given. Off Windows the answer is immediate.
    /// On Windows the check runs on its own thread, the toggle stays locked ("Checking WSL...") until it ends,
    /// and a second call while it runs starts nothing.
    pub fn recheck_with(
        &mut self,
        windows: bool,
        check: impl FnOnce() -> Option<String> + Send + 'static,
    ) -> bool {
        if !windows {
            self.wsl_lock = Some("Windows only".into());
            return false;
        }
        if self.wsl_busy {
            return false;
        }
        self.wsl_busy = true;
        self.wsl_lock = Some(crate::wsl::CHECKING.into());
        let slot = self.wsl_slot.clone();
        std::thread::spawn(move || {
            // a panicking check must not leave the toggle "checking" forever: it fails closed
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(check))
                .unwrap_or_else(|_| Some("WSL check failed".into()));
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(r);
        });
        true
    }

    /// No WSL check is running.
    pub fn wsl_idle(&self) -> bool {
        !self.wsl_busy
    }

    /// True once no check is running (its answer, if one came, is in `wsl_lock`).
    pub fn poll_wsl(&mut self) -> bool {
        if !self.wsl_busy {
            return true;
        }
        let done = self
            .wsl_slot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        match done {
            Some(r) => {
                self.wsl_lock = r;
                self.wsl_busy = false;
                true
            }
            None => false,
        }
    }

    /// Starts the doctor checks on their own thread (capped); [`Model::poll_doctor`] collects them.
    pub fn start_doctor(&mut self) {
        let (env, cwd, trusted) = (
            self.cfg.env.clone(),
            self.cfg.cwd.clone(),
            self.cfg.trust == ProjectTrust::Trusted,
        );
        let slot = self.doctor_slot.clone();
        std::thread::spawn(move || {
            let r = synthesis_app::doctor::rows_capped(
                &env,
                &cwd,
                trusted,
                std::time::Duration::from_secs(20),
            );
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(r);
        });
    }

    /// True once the checks finished (their rows or their error are set).
    pub fn poll_doctor(&mut self) -> bool {
        let done = self
            .doctor_slot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        match done {
            Some(Ok(r)) => self.doctor = Some(r),
            Some(Err(e)) => self.doctor_error = Some(e),
            None => return false,
        }
        true
    }

    /// Reads again the parts that are not in the store.
    pub fn refresh_info(&mut self) {
        let c = &self.cfg;
        self.agents_md = [
            c.home.join("AGENTS.md"),
            c.cwd.join("AGENTS.md"),
            c.cwd.join(".synt").join("AGENTS.md"),
        ]
        .into_iter()
        .map(|p| {
            let there = p.is_file();
            (p, there)
        })
        .collect();
        self.skills = synthesis_tools::discover_skills(&c.env, &c.cwd)
            .into_iter()
            .map(|s| {
                let src = format!("{:?}", s.source).to_lowercase();
                (s.name, s.description, src)
            })
            .collect();
        // WSL mode: the remembered trust lives in the engine's store inside the distro; the Windows store is not
        // read (it holds nothing for those folders) and is not revoked from here
        let listing = if wsl_mode(&c.home) {
            self.trust_error = Some(TRUST_IN_ENGINE.into());
            Default::default()
        } else {
            match synthesis_session::trust::list(&c.home) {
                Ok(l) => {
                    self.trust_error = None;
                    l
                }
                Err(e) => {
                    self.trust_error = Some(e.to_string());
                    Default::default()
                }
            }
        };
        self.trust_unverified = listing.unverified;
        self.trusted = listing
            .records
            .into_iter()
            .filter(|r| r.scope != synthesis_session::trust::CHILD)
            .map(|r| {
                let same = (r.scope == synthesis_session::trust::FOLDER
                    && std::path::Path::new(&r.root).is_dir())
                .then(|| {
                    synthesis_session::trust::fingerprint_root(std::path::Path::new(&r.root))
                        .is_ok_and(|f| f == r.fingerprint)
                });
                (r, same)
            })
            .collect();
        self.mcp.clear();
        self.providers.clear();
        self.mcp_error = None;
        if !self.prov_sink_fixed {
            let wsl = wsl_mode(&c.home);
            if !wsl {
                self.prov_sink = None;
            } else if self.prov_sink.is_none() {
                self.prov_sink = Some(Arc::new(WslSink {
                    env: c.env.clone(),
                    home: c.home.clone(),
                    cwd: c.cwd.clone(),
                    conn: Mutex::new(None),
                }));
            }
        }
        (self.prov_entries, self.prov_error) = if let Some(s) = self.prov_sink.clone() {
            self.prov_loading = true;
            list_in_background(s, self.prov_list_slot.clone());
            (vec![], None)
        } else {
            match provider_cfg::entries(&c.home) {
                Ok(e) => (e, None),
                Err(e) => (vec![], Some(e)),
            }
        };
        self.imports.clear();
        if self.prov_sink.is_none() && self.prov_error.is_none() {
            let ctx = Ctx {
                home: &c.home,
                user_home: &c.user_home,
                env: &c.env,
            };
            let ids = provider_cfg::BUILTIN_IDS
                .into_iter()
                .chain(self.prov_entries.iter().map(|e| e.id.as_str()));
            for id in ids {
                if let Some(p) = provider_cfg::import_plan(&ctx, id) {
                    self.imports.insert(id.to_string(), p);
                }
            }
        }
        self.models = if self.prov_sink.is_some() {
            Err(PROVIDERS_IN_ENGINE.into())
        } else {
            model_cfg::read(&c.home)
        };
        self.mcp_user = match self.mcp_target() {
            Ok((home, secrets)) => mcp_cfg::list(&home, &secrets),
            Err(e) => Err(e),
        };
        let c = &self.cfg;
        self.known_models.clear();
        let h = c.homes();
        match load_config(&c.env, &h, Some(&c.cwd), ProjectTrust::Untrusted) {
            Err(e) => self.mcp_error = Some(e),
            Ok(cfg) => {
                for (id, p) in &cfg.providers {
                    let mut ids = p.models.clone().unwrap_or_default();
                    if let Some(cache) = synthesis_app::models::cache_of(&c.home, id, p) {
                        ids.extend(cache.models.into_keys());
                    }
                    ids.sort();
                    ids.dedup();
                    self.known_models
                        .extend(ids.iter().map(|m| {
                            synthesis_harness::sanitize_for_display(&format!("{id}/{m}"))
                        }));
                }
                let st = load_settings_with_managed(
                    &LoadContext {
                        cwd: &c.cwd,
                        synthesis_home: &c.home,
                        user_home: &c.user_home,
                        env: &c.env,
                    },
                    ProjectTrust::Untrusted,
                    &c.managed,
                );
                let p = plan(&cfg, &st, &st, &c.cwd, ProjectTrust::Untrusted, &[]);
                let ua = &st.mcp_approval;
                self.mcp_project = synthesis_app::mcp::project_servers(&st.project_root)
                    .iter()
                    .map(|s| ProjectServer {
                        name: s.name.clone(),
                        approval: synthesis_app::mcp::approval_of(s),
                        preview: mcp_cfg::preview(s),
                        approved: ua
                            .enabled_mcpjson_servers
                            .iter()
                            .any(|e| synthesis_app::mcp::approves(e, s)),
                        disabled: ua.disabled_mcpjson_servers.contains(&s.name),
                    })
                    .collect();
                self.mcp = p
                    .servers
                    .iter()
                    .map(|s| McpRow {
                        name: s.name.clone(),
                        transport: s.transport.map_or("?", |t| t.as_str()).into(),
                        scope: s.scope.clone().unwrap_or_else(|| "?".into()),
                        target: match (&s.url, &s.command) {
                            (Some(u), _) => host_of(u),
                            (None, Some(c)) => c.clone(),
                            _ => String::new(),
                        },
                        tools: None,
                    })
                    .collect();
                self.providers = cfg
                    .providers
                    .iter()
                    .filter(|(_, p)| !p.is_no_auth())
                    .map(|(id, p)| {
                        // a saved key is not read to show its state (the card reads the index)
                        let by_env = env_credential(id, &c.env).is_some()
                            && !env_credential_blocked(id, Some(p), &c.env);
                        if saved_ref(p).is_some() && !by_env {
                            return KeyStatus {
                                provider: id.clone(),
                                label: "saved key".into(),
                                set: true,
                            };
                        }
                        let cred = resolve_credential(id, Some(p), &c.home, &c.env);
                        let missing = cfg.warnings.iter().find_map(|w| {
                            let rest = w.strip_prefix(&format!("provider \"{id}\" "))?;
                            let (_, tail) = rest.split_once("missing env var \"")?;
                            tail.split_once('"').map(|(n, _)| n.to_string())
                        });
                        let (label, set) = match cred {
                            Some(cr) => {
                                let s = cr.source.as_str();
                                let name = s
                                    .strip_prefix("env ")
                                    .or_else(|| s.strip_prefix("config {env:")?.strip_suffix('}'))
                                    .or_else(|| s.strip_prefix("{env:")?.strip_suffix('}'));
                                (format!("{} set", name.unwrap_or(s)), true)
                            }
                            None => (
                                match missing {
                                    Some(n) => format!("{n} unset"),
                                    None => "unset (SYNT_API_KEY, or an {env:NAME} reference in synt.json)".into(),
                                },
                                false,
                            ),
                        };
                        KeyStatus {
                            provider: id.clone(),
                            label,
                            set,
                        }
                    })
                    .collect();
            }
        }
    }

    fn list_items(&self, key: &str) -> Vec<String> {
        self.store
            .entry(key)
            .and_then(|e| e.value.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The entries of the list the USER file holds: what the editor adds to and removes from.
    fn user_items(&self, key: &str) -> Vec<String> {
        self.store
            .entry(key)
            .and_then(|e| e.user_value.as_ref()?.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default()
    }

    fn control_of(&self, f: &Field, value: &Value, locked: bool) -> Control {
        if locked && matches!(f.edit, Edit::No(_)) {
            return Control::Static(show_value(value));
        }
        match f.kind {
            Kind::Bool => Control::Switch(value.as_bool().unwrap_or(false)),
            Kind::Enum(opts) => Control::Choice {
                opts,
                cur: value.as_str().unwrap_or_default().into(),
            },
            Kind::Int { min, max } => Control::Number {
                text: value.as_u64().map(|n| n.to_string()).unwrap_or_default(),
                range: format!("{min} to {max}"),
            },
            Kind::Float { min, max } => Control::Number {
                text: value.as_f64().map(|n| n.to_string()).unwrap_or_default(),
                range: format!("{min} to {max}"),
            },
            Kind::Percent { min, max } => Control::Slider {
                min,
                max,
                value: value.as_u64().unwrap_or(max),
            },
            // a text field is drawn like a number field (an input)
            Kind::Text => Control::Number {
                text: value.as_str().unwrap_or_default().into(),
                range: "name".into(),
            },
            Kind::List(_) if locked => Control::List(self.list_items(&f.key)),
            Kind::List(_) => Control::List(self.user_items(&f.key)),
            Kind::Choices(opts) => Control::Multi {
                opts,
                on: value["auto"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(String::from)
                    .collect(),
            },
            // a program path is typed like a number
            Kind::Program => Control::Number {
                text: value.as_str().unwrap_or_default().into(),
                range: "absolute path".into(),
            },
            // the price table and the editors are drawn by their own code
            Kind::ReadOnly | Kind::Prices | Kind::Editor => Control::Static(show_value(value)),
        }
    }

    /// Why the UI must not edit `key`: the schema, the managed file, or this platform.
    fn lock_reason(&self, key: &str) -> Option<String> {
        self.store.read_only_reason(key).or_else(|| match key {
            "synt.tui.blur" => blur_unsupported().map(Into::into),
            "synt.desktop.material" => (!crate::superagent::material::os_supports_glass())
                .then(|| "Liquid Glass needs macOS 27 or later".into()),
            "synt.desktop.wsl.enabled" => self.wsl_lock.clone(),
            "synt.desktop.wsl.distro" => (!cfg!(windows)).then(|| "Windows only".into()),
            ORCHESTRATOR => orchestrator_platform_lock(cfg!(windows)).or_else(|| {
                let on = self
                    .store
                    .entry(key)
                    .is_some_and(|e| e.value == json!(true));
                orchestrator_gate_lock(synthesis_app::outcome_policy::gate_refusal(), on)
            }),
            _ => None,
        })
    }

    pub fn row(&self, f: &Field) -> Row {
        let e = self.store.entry(&f.key);
        let reason = self.lock_reason(&f.key);
        let value = e.map_or(Value::Null, |e| e.value.clone());
        let by_entry = matches!(
            f.kind,
            Kind::List(ListItem::Rule { .. } | ListItem::Directory)
        ) || f.confirm_remove.is_some();
        Row {
            empty: if f.key.starts_with("autoMode.") && e.is_none_or(|e| e.user_value.is_none()) {
                "(built-in list)"
            } else {
                "(empty)"
            },
            others: e
                .filter(|_| reason.is_none())
                .map(|e| {
                    e.others
                        .iter()
                        .map(|(o, x)| {
                            (origin_label(*o), synthesis_harness::sanitize_for_display(x))
                        })
                        .collect()
                })
                .unwrap_or_default(),
            key: f.key.clone(),
            group: f.group,
            label: f.label.clone(),
            help: f.help.clone(),
            control: self.control_of(f, &value, reason.is_some()),
            // a union list names each other file beside its entries
            origin: match e {
                Some(e) if f.union() && reason.is_none() => e
                    .user_value
                    .as_ref()
                    .map_or(Origin::Default, |_| Origin::User),
                Some(e) => e.origin,
                None => Origin::Default,
            },
            restart: f.restart,
            default: f
                .default
                .as_ref()
                .map_or_else(|| "unset".into(), show_value),
            terminal_only: TERMINAL_ONLY.contains(&f.key.as_str()),
            changed: self.changed.contains(&f.key),
            // a list that asks before removing is emptied entry by entry, never by a reset
            resettable: reason.is_none() && !by_entry && e.is_some_and(|e| e.user_value.is_some()),
            locked: reason,
            confirm: matches!(f.edit, Edit::Confirm(_)) || f.confirm_remove.is_some(),
            refused: e
                .map(|e| {
                    e.refused
                        .iter()
                        .map(|(o, why)| format!("{} copy ignored: {why}", origin_label(*o)))
                        .collect()
                })
                .unwrap_or_default(),
            error: self.errors.get(&f.key).cloned(),
        }
    }

    /// The sections with the rows that match the search box (all rows when it is empty). A section
    /// with no field is kept (it carries read-only info) when nothing is typed.
    pub fn groups(&self) -> Vec<Group> {
        let q = self.filter.trim().to_lowercase();
        Section::ALL
            .iter()
            .map(|&s| Group {
                section: s,
                rows: self
                    .store
                    .schema
                    .section(s)
                    .filter(|f| matches(f, &q))
                    .map(|f| self.row(f))
                    .collect(),
            })
            .filter(|g| {
                !g.rows.is_empty()
                    || (q.is_empty() && self.store.schema.section(g.section).next().is_none())
                    || (!q.is_empty() && g.section.title().to_lowercase().contains(&q))
            })
            .collect()
    }

    pub fn change(&mut self, key: &str, c: Change) -> Outcome {
        let Some(f) = self.store.schema.field(key).cloned() else {
            return Outcome::Rejected;
        };
        if let Some(why) = self.lock_reason(key).filter(|_| guarded(key)) {
            self.errors
                .insert(key.into(), format!("{key}: not editable here: {why}"));
            return Outcome::Rejected;
        }
        if let Kind::List(item) = f.kind {
            return self.change_list(&f, item, c);
        }
        let value = match (c, f.kind) {
            (Change::Bool(b), _) => json!(b),
            // a click turns one choice on or off, in the schema's order
            (Change::Choice(s), Kind::Choices(opts)) => {
                let Control::Multi { mut on, .. } = self.row(&f).control else {
                    return Outcome::Rejected;
                };
                match on.iter().position(|x| *x == s) {
                    Some(i) => {
                        on.remove(i);
                    }
                    None => on.push(s),
                }
                let auto: Vec<&str> = opts
                    .iter()
                    .copied()
                    .filter(|o| on.iter().any(|x| x == o))
                    .collect();
                if auto.is_empty() {
                    json!("all")
                } else {
                    json!({ "auto": auto })
                }
            }
            (Change::Choice(s), _) => json!(s),
            // an unparsable text goes on as a string: the schema's own message says what is expected
            (Change::Text(t), Kind::Int { .. } | Kind::Percent { .. }) => t
                .trim()
                .parse::<u64>()
                .map_or(Value::String(t), |n| json!(n)),
            (Change::Json(v), Kind::Prices) => v,
            (Change::Text(t), Kind::Text | Kind::Program) => Value::String(t.trim().into()),
            (Change::Text(t), Kind::Float { .. }) => t
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|n| n.is_finite())
                .map_or(Value::String(t), |n| json!(n)),
            _ => return Outcome::Rejected,
        };
        // turning outcomes OFF needs no confirmation; turning them ON shows the build's own notice, verbatim
        let set = if key == ORCHESTRATOR && value == json!(false) {
            self.store.set_confirmed(key, value.clone())
        } else {
            self.store.set(key, value.clone())
        };
        match set {
            Err(SetError::NeedsConfirmation { reason, .. }) => {
                self.errors.remove(key);
                let reason = if key == ORCHESTRATOR {
                    synthesis_app::outcome_cmd::ENABLE_NOTICE.to_string()
                } else {
                    reason
                };
                // the price table and the long notices describe themselves
                let detail = (key != PRICING && key != ORCHESTRATOR).then(|| match f.kind {
                    // one chosen action per line
                    Kind::Choices(_) => std::iter::once(format!("{key}:"))
                        .chain(
                            value["auto"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter_map(Value::as_str)
                                .map(|a| format!("may skip the card: {a}")),
                        )
                        .chain((value == "all").then(|| "every action waits for your click".into()))
                        .collect::<Vec<_>>()
                        .join("\n"),
                    _ => format!(
                        "{key} = {}",
                        synthesis_harness::sanitize_for_display(&show_value(&value))
                    ),
                });
                self.ask(&f, Action::Set(value), reason, detail)
            }
            r => self.done(key, r),
        }
    }

    /// Adds or removes one entry of a list of the user file.
    fn change_list(&mut self, f: &Field, item: ListItem, c: Change) -> Outcome {
        let key = f.key.as_str();
        let edit = match c {
            Change::Add(text) => {
                let text = text.trim();
                if text.is_empty() {
                    return Outcome::Rejected;
                }
                // a folder is saved (and shown in the question) as what it really is, links followed
                let real = (item == ListItem::Directory
                    && std::path::Path::new(text).is_absolute())
                .then(|| synthesis_core::realpath_lenient(std::path::Path::new(text)))
                .flatten()
                .and_then(|p| p.to_str().map(String::from));
                ListEdit::Add(real.unwrap_or_else(|| text.to_string()))
            }
            Change::Remove(i) => match self.user_items(key).into_iter().nth(i) {
                Some(x) => ListEdit::Remove(x),
                None => return Outcome::Rejected,
            },
            _ => return Outcome::Rejected,
        };
        match self.store.edit_list(key, &edit, false) {
            Err(SetError::NeedsConfirmation { reason, .. }) => {
                let (verb, entry) = match &edit {
                    ListEdit::Add(x) => ("Add", x),
                    ListEdit::Remove(x) => ("Remove", x),
                };
                let mut reason = reason;
                if let (ListEdit::Add(rule), ListItem::Rule { allow: true }) = (&edit, item) {
                    if synthesis_permissions::is_broad_allow(rule, false) || rule == "Bash(*)" {
                        reason.push_str(". This is a broad rule: it can run any code, or start any sub-agent, with no question (auto mode sets it aside)");
                    } else if !rule.contains('(') {
                        reason.push_str(". It has no pattern: it covers every call of this tool");
                    }
                }
                if let (ListEdit::Remove(x), true) = (&edit, key.starts_with("autoMode.")) {
                    let left = self.user_items(key).iter().filter(|y| *y != x).count();
                    if left == 0 {
                        reason.push_str(&format!(". The built-in list of {key} will no longer apply: that section will be empty"));
                    } else if x == "$defaults" {
                        reason.push_str(&format!(". The built-in list of {key} will no longer apply: only your own entries count"));
                    }
                }
                if let (ListEdit::Add(dir), ListItem::Directory) = (&edit, item)
                    && self.cfg.user_home.starts_with(dir)
                {
                    reason.push_str(". This folder holds your whole home folder");
                }
                let detail = format!("{verb}: {}", synthesis_harness::sanitize_for_display(entry));
                self.ask(f, Action::List(edit), reason, Some(detail))
            }
            r => self.done(key, r),
        }
    }

    fn ask(
        &mut self,
        f: &Field,
        action: Action,
        reason: String,
        detail: Option<String>,
    ) -> Outcome {
        self.errors.remove(&f.key);
        let mut chars = reason.chars();
        let reason = chars
            .next()
            .map(|c| c.to_uppercase().chain(chars).collect::<String>())
            .unwrap_or_default();
        self.pending = Some(Pending {
            key: f.key.clone(),
            label: f.label.clone(),
            action,
            reason,
            detail,
        });
        Outcome::NeedsConfirm
    }

    /// The person accepted the risk of the pending write.
    pub fn confirm(&mut self) -> Outcome {
        let Some(p) = self.pending.take() else {
            return Outcome::Rejected;
        };
        // the files may have changed since the dialog opened: a managed value that appeared meanwhile, or the
        // platform lock, is checked again against what is on disk now
        self.store.reload();
        if let Some(why) = self.lock_reason(&p.key).filter(|_| guarded(&p.key)) {
            self.errors.insert(
                p.key.clone(),
                format!("{}: not editable here: {why}", p.key),
            );
            return Outcome::Rejected;
        }
        let r = match &p.action {
            Action::Set(v) if p.key == PRICING => self.store.set_price_confirmed(v),
            Action::Set(v) => self.store.set_confirmed(&p.key, v.clone()),
            Action::List(edit) => self.store.edit_list(&p.key, edit, true),
            Action::Reset => self.store.unset_confirmed(&p.key),
            Action::Compound(c) => self.store.commit(c, true),
            Action::Tools {
                server,
                read,
                write,
            } => self.store.set_server_tools(server, read, write, true),
        };
        let out = self.done(&p.key, r);
        if p.key == "enabledMcpjsonServers" {
            self.refresh_info();
        }
        out
    }

    /// A change of an editor (hooks, checks, ...): asked about with the exact text when it runs
    /// something or removes a safeguard.
    pub fn compound(&mut self, c: Compound) -> Outcome {
        match self.store.question(&c) {
            Err(e) => {
                let key = e.key().to_string();
                self.errors.insert(key, e.to_string());
                Outcome::Rejected
            }
            Ok(q) if q.confirm => {
                self.errors.remove(q.key);
                self.pending = Some(Pending {
                    key: q.key.into(),
                    label: q.label.into(),
                    action: Action::Compound(Box::new(c)),
                    reason: q.reason,
                    detail: Some(q.detail),
                });
                Outcome::NeedsConfirm
            }
            Ok(q) => {
                let r = self.store.commit(&c, false);
                self.done(q.key, r)
            }
        }
    }

    /// The open question about `c` still says what would be written now.
    pub fn still_asked(&mut self, c: &Compound) -> Result<(), String> {
        let q = self.store.question(c).map_err(|e| e.to_string())?;
        match &self.pending {
            Some(p) if p.detail.as_deref() == Some(q.detail.as_str()) => Ok(()),
            _ => Err("the settings changed while the question was open; nothing was saved".into()),
        }
    }

    pub fn home(&self) -> &std::path::Path {
        &self.cfg.home
    }

    /// What the index says about the saved value of a browser login. Reads no value.
    pub fn saved_login_state(&self, name: &str, entry: &Value) -> String {
        let mut one = serde_json::Map::new();
        one.insert(name.into(), entry.clone());
        let spec = synthesis_browser::secret::parse_secrets(&one)
            .0
            .remove(name);
        match self
            .secrets
            .entry(&synthesis_config::secrets::browser_name(name))
        {
            None => "no value is saved: edit and paste it".into(),
            Some(e) if spec.is_none_or(|s| s.binding(name) != e.bind) => {
                "the saved value was saved for other addresses or fields: edit and paste it again"
                    .into()
            }
            Some(e) => format!("value saved ({})", e.backend.label()),
        }
    }

    pub fn trusted_project(&self) -> bool {
        self.cfg.trust == ProjectTrust::Trusted
    }

    pub fn cancel(&mut self) {
        self.pending = None;
    }

    /// Back to the default (or the lower layer): removes the key from the USER file.
    pub fn reset(&mut self, key: &str) -> Outcome {
        if let Some(why) = self.lock_reason(key).filter(|_| guarded(key)) {
            self.errors
                .insert(key.into(), format!("{key}: not editable here: {why}"));
            return Outcome::Rejected;
        }
        match self.store.unset(key) {
            Err(SetError::NeedsConfirmation { reason, .. }) => {
                let Some(f) = self.store.schema.field(key).cloned() else {
                    return Outcome::Rejected;
                };
                let detail = format!("Remove {key} from your settings file");
                self.ask(&f, Action::Reset, reason, Some(detail))
            }
            r => self.done(key, r),
        }
    }

    fn done(&mut self, key: &str, r: Result<Vec<String>, SetError>) -> Outcome {
        match r {
            Ok(d) => {
                self.errors.remove(key);
                self.diag = d;
                if self.store.schema.field(key).is_none_or(|f| f.restart) {
                    self.changed.insert(key.into());
                }
                Outcome::Saved
            }
            Err(e) => {
                self.errors.insert(key.into(), e.to_string());
                Outcome::Rejected
            }
        }
    }

    pub fn restart_pending(&self) -> usize {
        self.changed.len()
    }

    /// Where an MCP server and its keys are saved; refused when the engine runs in WSL (it reads
    /// its own files and keys).
    pub fn mcp_target(&self) -> Result<(PathBuf, Secrets), String> {
        if self.prov_sink.is_some() || wsl_mode(&self.cfg.home) {
            return Err(MCP_IN_ENGINE.into());
        }
        Ok((self.cfg.home.clone(), self.secrets.clone()))
    }

    /// The sandbox a stdio server of this name starts in, as the settings say.
    fn mcp_sandbox_lines(&self, name: &str, saved: bool) -> String {
        let rules = synthesis_app::mcp::read_sandbox(
            &self.cfg.home.join("settings.json"),
            &self.cfg.managed,
            None,
        );
        let r = rules.get(name).cloned().unwrap_or_default();
        let mut text = if r.off {
            "sandbox: OFF, it runs with your rights (synt.mcp.servers sandbox: false)".to_string()
        } else {
            let list = |v: Vec<String>| {
                if v.is_empty() {
                    "none".into()
                } else {
                    v.join(", ")
                }
            };
            let network = match r.network {
                ServerNet::None => "none".to_string(),
                ServerNet::Full => "full".to_string(),
                ServerNet::Hosts => format!("only {}", list(r.hosts)),
            };
            let writable = list(r.writable.iter().map(|p| p.display().to_string()).collect());
            format!(
                "sandbox: on unless the session turns it off, network: {network}, writable: {writable}"
            )
        };
        text = synthesis_harness::sanitize_for_display(&text);
        if saved {
            text.push_str(
                "\nruns in: an empty private folder, not the project (it has a saved key)",
            );
        }
        text
    }

    /// Checks the editor's form and returns what the saved server would run or call.
    pub fn mcp_check(
        &self,
        form: &mcp_cfg::Form,
        pasted: &[mcp_cfg::Pasted],
        seen: Option<&Value>,
    ) -> Result<String, String> {
        self.mcp_target()?;
        let entry = mcp_cfg::merged(form, pasted, seen)?;
        let name = form.name.trim();
        let mut shown = mcp_cfg::preview_entry(name, &entry);
        if form.transport == "stdio" {
            let saved = !form.saved.is_empty() || !pasted.is_empty();
            shown = format!("{}\n{shown}", self.mcp_sandbox_lines(name, saved));
        }
        Ok(shown)
    }

    /// A server was written: a new session starts it.
    pub fn mcp_saved(&mut self) {
        self.changed.insert("synt.json mcp".into());
        self.refresh_info();
    }

    pub fn mcp_enable(&mut self, name: &str, seen: &Value, on: bool) -> Result<(), String> {
        let (home, _) = self.mcp_target()?;
        let r = mcp_cfg::set_enabled(&home, name, seen, on);
        self.mcp_saved();
        r
    }

    /// Approves the project server `i` (asks, showing its definition) or revokes its approvals.
    pub fn toggle_approval(&mut self, i: usize) -> Outcome {
        const KEY: &str = "enabledMcpjsonServers";
        let Some(p) = self.mcp_project.get(i).cloned() else {
            return Outcome::Rejected;
        };
        let mine = self.user_items(KEY);
        let out = if p.approved {
            // every entry of this name goes: an older or a second one must not stay behind
            let prefix = format!("{}@", p.name);
            let found: Vec<String> = mine
                .into_iter()
                .filter(|e| *e == p.name || e.starts_with(&prefix))
                .collect();
            let mut out = Outcome::Rejected;
            if found.is_empty() {
                self.errors.insert(
                    KEY.into(),
                    "this approval is not in your settings file".into(),
                );
            }
            for entry in found {
                let r = self.store.edit_list(KEY, &ListEdit::Remove(entry), false);
                out = self.done(KEY, r);
                if out != Outcome::Saved {
                    break;
                }
            }
            out
        } else {
            let out = self.change(KEY, Change::Add(p.approval.clone()));
            if let Some(q) = &mut self.pending {
                q.detail = Some(format!("{}\n{}", p.approval, p.preview));
            }
            out
        };
        if out == Outcome::Saved {
            self.refresh_info();
        }
        out
    }

    /// The tool lists of one server; asks when the change weakens the guard.
    pub fn set_tools(&mut self, server: &str, read: Vec<String>, write: Vec<String>) -> Outcome {
        match self.store.set_server_tools(server, &read, &write, false) {
            Err(SetError::NeedsConfirmation { reason, .. }) => {
                let Some(f) = self.store.schema.field(SERVER_TOOLS).cloned() else {
                    return Outcome::Rejected;
                };
                let detail = format!(
                    "{server}\nread-only: {}\nwrite: {}",
                    read.join(", "),
                    write.join(", ")
                );
                self.ask(
                    &f,
                    Action::Tools {
                        server: server.into(),
                        read,
                        write,
                    },
                    reason,
                    Some(detail),
                )
            }
            r => self.done(SERVER_TOOLS, r),
        }
    }

    /// Only servers of the user file can be removed here.
    /// Forgets a remembered trusted folder; it takes effect at the next engine start.
    pub fn revoke_trust(&mut self, root: &str) -> Result<(), String> {
        if wsl_mode(&self.cfg.home) {
            return Err(TRUST_IN_ENGINE.into());
        }
        synthesis_session::trust::revoke(&self.cfg.home, root).map_err(|e| e.to_string())?;
        self.refresh_info();
        Ok(())
    }

    /// The native file is edited here only when the engine is on this machine (not WSL).
    fn providers_writable(&self) -> Result<(), String> {
        if self.prov_sink.is_some() || wsl_mode(&self.cfg.home) {
            return Err(PROVIDERS_IN_ENGINE.into());
        }
        Ok(())
    }

    /// Routes the providers to `sink` (tests; the app builds its own in WSL mode).
    pub fn use_provider_sink(&mut self, sink: Arc<dyn ProviderSink>) {
        self.prov_sink = Some(sink);
        self.prov_sink_fixed = true;
        self.refresh_info();
    }

    /// The providers are the engine's, inside WSL (the Custom provider section of WSL mode).
    pub fn providers_in_wsl(&self) -> bool {
        self.prov_sink.is_some()
    }

    /// True once the list is in (the entries or the reason are set).
    pub fn poll_provider_list(&mut self) -> bool {
        let done = self
            .prov_list_slot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        match done {
            Some(Ok(e)) => (self.prov_entries, self.prov_error) = (e, None),
            Some(Err(e)) => (self.prov_entries, self.prov_error) = (vec![], Some(e)),
            None => return false,
        }
        self.prov_loading = false;
        true
    }

    /// After a save or remove the engine is warm: list again, bounded by its call timeout.
    fn relist_provider(&mut self) {
        if let Some(s) = &self.prov_sink {
            (self.prov_entries, self.prov_error) = match s.list() {
                Ok(e) => (e, None),
                Err(e) => (vec![], Some(e)),
            };
        }
    }

    fn provider_ctx(&self) -> Ctx<'_> {
        Ctx {
            home: &self.cfg.home,
            user_home: &self.cfg.user_home,
            env: &self.cfg.env,
        }
    }

    /// The click-through the form needs before it may be saved (`None`: every reference is a `SYNT_*` variable).
    pub fn provider_confirmation(&self, d: &ProviderDraft) -> Result<Option<Confirm>, String> {
        // the built-in providers take a saved key only: nothing else is sent anywhere new
        if provider_cfg::BUILTIN_IDS.contains(&d.id.trim()) {
            return Ok(None);
        }
        if let Some(s) = &self.prov_sink {
            return s.confirm(d);
        }
        self.providers_writable()?;
        provider_cfg::confirmation(d, &self.provider_ctx())
    }

    /// What Test connection of `id` would send, and whether it needs a click first.
    pub fn provider_preflight(&self, id: &str) -> Result<Preflight, String> {
        self.providers_writable()?;
        provider_cfg::preflight(id, &self.provider_ctx())
    }

    /// Adds (`editing: false`) or changes a provider of the USER `synt.json`; a file that cannot be read or that
    /// the loader would refuse is kept as it is and the reason returned. A reference that is not a `SYNT_*`
    /// variable is saved only with the draft's `confirmed` token.
    pub fn save_provider(&mut self, d: &ProviderDraft, editing: bool) -> Result<(), String> {
        if let Some(s) = self.prov_sink.clone() {
            s.save(d, editing)?;
            self.relist_provider();
            return Ok(());
        }
        self.providers_writable()?;
        provider_cfg::save(&self.provider_ctx(), d, editing)?;
        self.prov_result = None;
        self.refresh_info();
        Ok(())
    }

    /// Replaces this computer's key store (tests: a fake, or none).
    pub fn use_secrets(&mut self, secrets: Secrets) {
        self.secrets = secrets;
    }

    pub fn key_store(&self) -> Result<KeyStore, String> {
        if let Some(s) = &self.prov_sink {
            return Ok(KeyStore::Engine(s.clone()));
        }
        self.providers_writable()?;
        Ok(KeyStore::Local {
            home: self.cfg.home.clone(),
            user_home: self.cfg.user_home.clone(),
            env: self.cfg.env.clone(),
            secrets: self.secrets.clone(),
        })
    }

    /// The key of this form, bound to its address. The store side refuses it (and keeps the key
    /// saved before) when the form cannot be saved.
    pub fn new_key(
        &self,
        d: &ProviderDraft,
        editing: bool,
        name: &str,
        value: SecretText,
    ) -> Result<NewKey, String> {
        let id = d.id.trim();
        Ok(NewKey {
            bind: provider_cfg::binding_of(id, d.protocol, &d.base_url)?,
            name: name.to_string(),
            draft: d.clone(),
            editing,
            value,
        })
    }

    /// The saved keys or their references changed: read the files again.
    pub fn keys_changed(&mut self) {
        self.prov_result = None;
        if self.prov_sink.is_some() {
            self.relist_provider();
        } else {
            self.refresh_info();
        }
    }

    /// Whether provider `id` refers to a saved key or header value.
    pub fn has_saved_values(&self, id: &str) -> bool {
        let prefix = format!("provider/{id}/");
        self.secrets
            .entries()
            .is_ok_and(|e| e.keys().any(|n| n.starts_with(&prefix)))
    }

    /// Writes a model choice to the user `synt.json`; a new session reads it.
    pub fn edit_models(&mut self, e: &ModelEdit) -> Result<(), String> {
        self.providers_writable()?;
        model_cfg::apply(&self.cfg.home, e)?;
        self.changed.insert("synt.json models".into());
        self.refresh_info();
        Ok(())
    }

    /// Forgets the model chosen with `/model`, so the default of `synt.json` is used.
    pub fn use_default_model(&mut self) -> Result<(), String> {
        self.providers_writable()?;
        synthesis_config::clear_state_model(&self.cfg.home)
            .map_err(|e| format!("state.json cannot be written: {}", e.kind()))?;
        self.changed.insert("synt.json models".into());
        self.refresh_info();
        Ok(())
    }

    /// The rows of `synt.pricing` in the user file.
    pub fn prices(&self) -> serde_json::Map<String, Value> {
        self.store
            .entry(PRICING)
            .and_then(|e| e.value.as_object().cloned())
            .unwrap_or_default()
    }

    /// Adds or changes the row of `model` (`None`: removes it); the write asks first. `prices`
    /// as typed, in the order of [`PRICE_KEYS`].
    pub fn set_price(&mut self, model: &str, prices: Option<[String; 4]>) -> Outcome {
        let fields = prices.map(|typed| {
            PRICE_KEYS
                .iter()
                .zip(typed)
                .map(|(key, text)| {
                    let text = text.trim();
                    // not a number: the schema's own message names the field
                    let v = text.parse::<f64>().ok().filter(|n| n.is_finite());
                    let v = if text.is_empty() {
                        Value::Null
                    } else {
                        v.map_or(json!(text), |n| json!(n))
                    };
                    ((*key).to_string(), v)
                })
                .collect::<serde_json::Map<_, _>>()
        });
        // one row's change: it is applied to the file as it is when the person confirms
        let change = json!({"model": model.trim(), "row": fields});
        // checked before the question: a confirmation is not asked for a row that cannot be saved
        let mut table = self.prices();
        merge_price(&mut table, &change);
        if let Err(why) = synthesis_settings_ui::validate_kind(Kind::Prices, &Value::Object(table))
        {
            self.errors.insert(PRICING.into(), why);
            return Outcome::Rejected;
        }
        self.change(PRICING, Change::Json(change))
    }

    /// Reads every file again: they may have been edited outside the app.
    pub fn reload(&mut self) {
        self.store.reload();
        self.refresh_info();
    }

    /// Runs the doctor checks again.
    pub fn rerun_doctor(&mut self) {
        self.doctor = None;
        self.doctor_error = None;
        self.start_doctor();
    }

    /// `settings.json` or `synt.json` of the synt home, for the person's own editor: a missing one
    /// is started empty.
    pub fn ensure_file(&self, name: &str) -> Result<PathBuf, String> {
        let path = self.cfg.home.join(name);
        if !path.exists() {
            let text = if name == "synt.json" {
                format!(
                    "{{\n  \"$schema\": \"{}\"\n}}\n",
                    synthesis_config::SCHEMA_V1
                )
            } else {
                "{}\n".to_string()
            };
            synthesis_settings::edit_json_atomic(&path, name, |v| {
                *v = serde_json::from_str(&text)?;
                Ok(())
            })
            .map_err(|e| e.to_string())?;
        }
        Ok(path)
    }

    /// Removes the provider; `delete_keys` also removes its saved key and header values (an engine
    /// in WSL always does).
    pub fn remove_provider(&mut self, id: &str, delete_keys: bool) -> Result<(), String> {
        if let Some(s) = self.prov_sink.clone() {
            s.remove(id)?;
            self.relist_provider();
            return Ok(());
        }
        self.providers_writable()?;
        // shortcut: on the UI thread, as the file edit is; a store that asks to unlock stalls the
        // window until answered
        let r = if delete_keys {
            provider_cfg::remove_with_key(&self.cfg.home, &self.secrets, id)
        } else {
            provider_cfg::remove(&self.cfg.home, id)
        };
        self.prov_result = None;
        self.refresh_info();
        r
    }

    /// The form for editing `id` (references only, never a key).
    pub fn provider_draft(&self, id: &str) -> Result<ProviderDraft, String> {
        if let Some(s) = &self.prov_sink {
            return s.draft(id);
        }
        self.providers_writable()?;
        provider_cfg::draft_of(&self.cfg.home, id)
    }

    /// Asks the provider for its model list (the call `synt models --refresh` makes: the provider client of
    /// `synthesis-providers`, bounded to 30 s; note that provider calls do not go through the `synthesis-egress`
    /// proxy) on a worker thread, reading the same `<home>/synt.json` the form wrote. The credential is sent to
    /// the provider's host, so the references are checked again first (a hand-edited file can hold what the
    /// form refuses), the pre-flight is read from what the loader will send, and anything but a `SYNT_*`
    /// variable needs `approved`: the hash of the pre-flight the person saw. The worker computes it again
    /// before it loads the configuration and sends nothing when it differs.
    /// [`Model::poll_provider_test`] collects the answer.
    pub fn start_provider_test(&mut self, id: &str, approved: Option<&str>) {
        if self.prov_testing.is_some() {
            return;
        }
        let hash = match self.provider_preflight(id) {
            Err(e) => {
                self.prov_result = Some((id.into(), format!("Not sent: {e}")));
                return;
            }
            Ok(p) if p.needs_click && approved != Some(p.hash.as_str()) => {
                self.prov_result = Some((
                    id.into(),
                    "Not sent: confirm what is sent first (or it changed since it was shown)"
                        .into(),
                ));
                return;
            }
            Ok(p) => p.hash,
        };
        self.prov_testing = Some(id.into());
        self.prov_result = None;
        let (env, h, cwd, id) = (
            self.cfg.env.clone(),
            self.cfg.homes(),
            self.cfg.cwd.clone(),
            id.to_string(),
        );
        let user_home = self.cfg.user_home.clone();
        let slot = self.prov_slot.clone();
        std::thread::spawn(move || {
            let run = || -> Result<(), String> {
                // the file may have changed since the pre-flight: what is sent is what was shown
                let ctx = Ctx {
                    home: &h.synthesis,
                    user_home: &user_home,
                    env: &env,
                };
                if provider_cfg::preflight(&id, &ctx)?.hash != hash {
                    return Err(
                        "the provider changed since the pre-flight was shown; nothing was sent"
                            .into(),
                    );
                }
                let cfg = load_config(&env, &h, Some(&cwd), ProjectTrust::Untrusted)?;
                let p = cfg
                    .providers
                    .get(&id)
                    .ok_or_else(|| "this provider is not in the configuration".to_string())?;
                synthesis_app::models::refresh_provider(&env, &h.synthesis, &id, p)
            };
            let text = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)) {
                Ok(Ok(())) => "Connected: the provider answered its model list.".to_string(),
                Ok(Err(e)) => {
                    let e = synthesis_harness::sanitize_for_display(&e);
                    format!("Failed: {}", e.chars().take(300).collect::<String>())
                }
                Err(_) => "Failed: the test stopped unexpectedly".into(),
            };
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(text);
        });
    }

    /// True once the test ended (its answer is in `prov_result`).
    pub fn poll_provider_test(&mut self) -> bool {
        let Some(id) = self.prov_testing.clone() else {
            return true;
        };
        let done = self
            .prov_slot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        match done {
            Some(t) => {
                self.prov_result = Some((id, t));
                self.prov_testing = None;
                true
            }
            None => false,
        }
    }

    /// Removes a server of the user file and every key saved for it.
    pub fn remove_mcp(&mut self, name: &str) -> Result<(), String> {
        let (home, secrets) = self.mcp_target()?;
        // shortcut: on the UI thread, as removing a provider is; a store that asks to unlock
        // stalls the window until answered
        let r = mcp_cfg::remove(&home, &secrets, name);
        self.mcp_saved();
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use synthesis_config::Protocol;

    fn model() -> (tempfile::TempDir, Model) {
        let t = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(t.path()).unwrap();
        let (home, cwd) = (root.join("home"), root.join("ws"));
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();
        let env = Env::from_pairs([
            ("HOME", home.to_string_lossy().into_owned()),
            ("SYNT_HOME", home.to_string_lossy().into_owned()),
        ]);
        let m = Model::open(Cfg {
            env,
            user_home: home.clone(),
            home,
            cwd,
            managed: root.join("managed.json"),
            trust: ProjectTrust::Untrusted,
        });
        (t, m)
    }

    fn row(m: &Model, k: &str) -> Row {
        m.row(m.store.schema.field(k).unwrap())
    }

    fn user_file(m: &Model) -> Value {
        serde_json::from_slice(&std::fs::read(m.cfg.home.join("settings.json")).unwrap()).unwrap()
    }

    #[test]
    fn kinds_map_to_controls() {
        let (_t, m) = model();
        assert_eq!(
            row(&m, "synt.memory.enabled").control,
            Control::Switch(true)
        );
        assert!(matches!(
            row(&m, "synt.mcp.toolSearch").control,
            Control::Choice { cur, .. } if cur == "auto"
        ));
        assert!(matches!(
            row(&m, "synt.images.retentionDays").control,
            Control::Number { ref text, .. } if text == "30"
        ));
        assert!(matches!(
            row(&m, "synt.memory.disabled_workspaces").control,
            Control::List(ref l) if l.is_empty()
        ));
        let r = row(&m, "enableAllProjectMcpServers");
        assert!(r.locked.as_deref().unwrap().contains("does not honour"));
        assert_eq!(r.origin, Origin::Default);
    }

    #[test]
    fn the_conductor_choices_toggle_one_at_a_time_and_ask_with_each_on_a_line() {
        let (_t, mut m) = model();
        const KEY: &str = "synt.conductor.confirm";
        for (click, auto) in [
            ("interrupt", json!({"auto": ["interrupt"]})),
            (
                "send_message",
                json!({"auto": ["send_message", "interrupt"]}),
            ),
            ("interrupt", json!({"auto": ["send_message"]})),
            ("send_message", json!("all")),
        ] {
            assert_eq!(
                m.change(KEY, Change::Choice(click.into())),
                Outcome::NeedsConfirm
            );
            let detail = m.pending.as_ref().unwrap().detail.clone().unwrap();
            assert!(
                detail.starts_with(KEY) && detail.lines().count() >= 2,
                "{detail}"
            );
            assert_eq!(m.confirm(), Outcome::Saved);
            assert_eq!(user_file(&m)["synt"]["conductor"]["confirm"], auto);
        }
    }

    #[test]
    fn every_schema_field_gets_a_row_in_its_section() {
        let (_t, m) = model();
        let n: usize = m.groups().iter().map(|g| g.rows.len()).sum();
        assert_eq!(n, m.store.schema.fields.len());
    }

    #[test]
    fn switch_writes_the_user_file_and_marks_restart() {
        let (_t, mut m) = model();
        assert_eq!(
            m.change("synt.memory.enabled", Change::Bool(false)),
            Outcome::Saved
        );
        assert_eq!(user_file(&m)["synt"]["memory"]["enabled"], json!(false));
        let r = row(&m, "synt.memory.enabled");
        assert_eq!(
            (r.origin, r.changed, r.resettable),
            (Origin::User, true, true)
        );
        // INTERFACE keys apply without a restart
        m.change("synt.tui.panels.mcp", Change::Bool(false));
        assert!(!row(&m, "synt.tui.panels.mcp").changed);
        assert_eq!(m.restart_pending(), 1);
    }

    #[test]
    fn number_validation_names_the_key_and_keeps_the_file() {
        let (_t, mut m) = model();
        for bad in ["abc", "99999", "-1", ""] {
            assert_eq!(
                m.change("synt.images.retentionDays", Change::Text(bad.into())),
                Outcome::Rejected
            );
            let e = row(&m, "synt.images.retentionDays").error.unwrap();
            assert!(e.starts_with("synt.images.retentionDays: "), "{e}");
        }
        assert!(!m.cfg.home.join("settings.json").exists());
        assert_eq!(
            m.change("synt.images.retentionDays", Change::Text(" 7 ".into())),
            Outcome::Saved
        );
        assert_eq!(user_file(&m)["synt"]["images"]["retentionDays"], json!(7));
        assert!(row(&m, "synt.images.retentionDays").error.is_none());
        // float with a range
        assert_eq!(
            m.change(
                "synt.context.auto_compact_threshold",
                Change::Text("0.2".into())
            ),
            Outcome::Rejected
        );
        assert_eq!(
            m.change(
                "synt.context.auto_compact_threshold",
                Change::Text("0.9".into())
            ),
            Outcome::Saved
        );
    }

    #[test]
    fn confirm_flow_writes_only_after_confirm() {
        let (_t, mut m) = model();
        let k = "synt.memory.reflection";
        assert_eq!(m.change(k, Change::Bool(true)), Outcome::NeedsConfirm);
        let p = m.pending.clone().unwrap();
        assert_eq!(p.key, k);
        assert!(
            p.reason.starts_with("This sends task digests"),
            "{}",
            p.reason
        );
        assert!(!m.cfg.home.join("settings.json").exists());
        m.cancel();
        assert!(m.pending.is_none());
        assert!(!m.cfg.home.join("settings.json").exists());
        m.change(k, Change::Bool(true));
        assert_eq!(m.confirm(), Outcome::Saved);
        assert_eq!(user_file(&m)["synt"]["memory"]["reflection"], json!(true));
        assert_eq!(m.confirm(), Outcome::Rejected, "nothing pending");
        assert!(row(&m, k).confirm);
    }

    #[test]
    fn a_rule_asks_with_its_exact_text_and_other_files_rules_stay_theirs() {
        let (_t, mut m) = model();
        std::fs::write(
            &m.cfg.managed,
            r#"{"permissions":{"deny":["Bash(curl:*)"]}}"#,
        )
        .unwrap();
        m.reload();
        let key = "permissions.allow";
        assert_eq!(
            m.change(key, Change::Add("  Bash(npm run build) ".into())),
            Outcome::NeedsConfirm
        );
        let p = m.pending.clone().unwrap();
        assert_eq!(p.detail.as_deref(), Some("Add: Bash(npm run build)"));
        assert!(!m.cfg.home.join("settings.json").exists());
        assert_eq!(m.confirm(), Outcome::Saved);
        assert_eq!(
            user_file(&m)["permissions"]["allow"],
            json!(["Bash(npm run build)"])
        );
        assert_eq!(
            m.change(key, Change::Add("Bash".into())),
            Outcome::NeedsConfirm
        );
        assert!(m.pending.as_ref().unwrap().reason.contains("broad"));
        m.cancel();
        assert_eq!(
            m.change(key, Change::Add("Bash(".into())),
            Outcome::Rejected
        );
        assert!(m.errors[key].contains("Tool(pattern)"), "{:?}", m.errors);
        // the managed deny is shown, is not an entry that can be removed, and locks nothing
        let deny = row(&m, "permissions.deny");
        assert_eq!(deny.control, Control::List(vec![]));
        assert_eq!(deny.others, [("managed", "Bash(curl:*)".to_string())]);
        assert!(deny.locked.is_none() && !deny.resettable);
        assert_eq!(
            m.change("permissions.deny", Change::Remove(0)),
            Outcome::Rejected
        );
        // removing a grant needs no question; going back from a mode does
        assert_eq!(m.change(key, Change::Remove(0)), Outcome::Saved);
        assert_eq!(
            m.change("permissions.defaultMode", Change::Choice("plan".into())),
            Outcome::NeedsConfirm
        );
        assert_eq!(m.confirm(), Outcome::Saved);
        assert_eq!(m.reset("permissions.defaultMode"), Outcome::NeedsConfirm);
        assert_eq!(user_file(&m)["permissions"]["defaultMode"], "plan");
        assert_eq!(m.confirm(), Outcome::Saved);
        assert!(user_file(&m)["permissions"].get("defaultMode").is_none());
    }

    #[test]
    fn dropping_the_built_in_auto_mode_list_is_said_with_its_section() {
        let (_t, mut m) = model();
        let key = "autoMode.hard_deny";
        m.change(key, Change::Add("mine".into()));
        assert_eq!(m.confirm(), Outcome::Saved);
        // an own entry leaves: the built-in list stays, nothing is said of it
        m.change(key, Change::Remove(1));
        assert!(!m.pending.take().unwrap().reason.contains("built-in"));
        m.change(key, Change::Remove(0));
        let why = m.pending.clone().unwrap().reason;
        assert!(
            why.contains("built-in list of autoMode.hard_deny will no longer apply"),
            "{why}"
        );
        assert!(why.contains("only your own"), "{why}");
        assert_eq!(m.confirm(), Outcome::Saved);
        m.change(key, Change::Remove(0));
        let why = m.pending.clone().unwrap().reason;
        assert!(why.contains(key) && why.contains("will be empty"), "{why}");
    }

    #[test]
    fn reset_removes_the_key() {
        let (_t, mut m) = model();
        m.change("synt.tui.motion", Change::Bool(false));
        assert!(row(&m, "synt.tui.motion").resettable);
        assert_eq!(m.reset("synt.tui.motion"), Outcome::Saved);
        let r = row(&m, "synt.tui.motion");
        assert_eq!(
            (r.origin, r.resettable, r.control),
            (Origin::Default, false, Control::Switch(true))
        );
        assert!(user_file(&m)["synt"]["tui"].get("motion").is_none());
    }

    #[test]
    fn list_add_and_remove() {
        let (_t, mut m) = model();
        let k = "synt.memory.disabled_workspaces";
        m.change(k, Change::Add("/a/*".into()));
        m.change(k, Change::Add(" /b ".into()));
        assert_eq!(
            row(&m, k).control,
            Control::List(vec!["/a/*".into(), "/b".into()])
        );
        assert_eq!(m.change(k, Change::Add("  ".into())), Outcome::Rejected);
        m.change(k, Change::Remove(0));
        assert_eq!(row(&m, k).control, Control::List(vec!["/b".into()]));
        assert_eq!(m.change(k, Change::Remove(5)), Outcome::Rejected);
    }

    const ORCH: &str = super::ORCHESTRATOR;

    #[test]
    fn the_outcomes_switch_confirms_with_the_builds_notice_verbatim_then_writes_only_its_key() {
        let (_t, mut m) = model();
        // another key and an unknown one are already in the user file: both must survive
        std::fs::write(
            m.cfg.home.join("settings.json"),
            "{\n  \"keep\": [1, 2],\n  \"synt\": {\"memory\": {\"enabled\": false}}\n}\n",
        )
        .unwrap();
        m.store.reload();
        let r = row(&m, ORCH);
        assert_eq!(
            (r.origin, r.locked.is_none()),
            (Origin::Default, !cfg!(windows))
        );
        assert!(matches!(r.control, Control::Switch(false)) && r.confirm);
        if cfg!(windows) {
            return;
        }
        // on: asks first, with the notice the CLI prints, and writes nothing yet
        assert_eq!(m.change(ORCH, Change::Bool(true)), Outcome::NeedsConfirm);
        assert_eq!(
            m.pending.as_ref().unwrap().reason,
            synthesis_app::outcome_cmd::ENABLE_NOTICE
        );
        assert!(user_file(&m).pointer("/synt/orchestrator").is_none());
        // cancel writes nothing
        m.cancel();
        assert!(user_file(&m).pointer("/synt/orchestrator").is_none());
        assert_eq!(m.change(ORCH, Change::Bool(true)), Outcome::NeedsConfirm);
        assert_eq!(m.confirm(), Outcome::Saved);
        let f = user_file(&m);
        assert_eq!(f["synt"]["orchestrator"]["enabled"], json!(true));
        assert_eq!(
            (f["keep"].clone(), f["synt"]["memory"]["enabled"].clone()),
            (json!([1, 2]), json!(false))
        );
        assert_eq!(row(&m, ORCH).origin, Origin::User);
        // off needs no confirmation
        assert_eq!(m.change(ORCH, Change::Bool(false)), Outcome::Saved);
        assert_eq!(
            user_file(&m)["synt"]["orchestrator"]["enabled"],
            json!(false)
        );
    }

    #[test]
    fn a_managed_value_shows_the_switch_locked_and_refuses_every_write() {
        let (_t, mut m) = model();
        std::fs::write(
            &m.cfg.managed,
            r#"{"synt":{"orchestrator":{"enabled":false}}}"#,
        )
        .unwrap();
        m.store.reload();
        let r = row(&m, ORCH);
        assert_eq!(r.origin, Origin::Managed);
        assert!(r.locked.is_some() && !r.resettable);
        for c in [Change::Bool(true), Change::Bool(false)] {
            assert_eq!(m.change(ORCH, c), Outcome::Rejected);
            assert!(m.pending.is_none());
        }
        assert_eq!(m.reset(ORCH), Outcome::Rejected);
        assert!(!m.cfg.home.join("settings.json").exists());
        // a project file can never set it: its copy is ignored and said so
        std::fs::remove_file(&m.cfg.managed).unwrap();
        std::fs::create_dir_all(m.cfg.cwd.join(".synt")).unwrap();
        std::fs::write(
            m.cfg.cwd.join(".synt/settings.json"),
            r#"{"synt":{"orchestrator":{"enabled":true}}}"#,
        )
        .unwrap();
        m.store.reload();
        let r = row(&m, ORCH);
        assert!(
            matches!(r.control, Control::Switch(false)),
            "the project value does not turn it on"
        );
    }

    #[test]
    fn a_managed_lock_that_appears_after_the_dialog_opened_refuses_the_confirm() {
        if cfg!(windows) {
            return;
        }
        let (_t, mut m) = model();
        assert_eq!(m.change(ORCH, Change::Bool(true)), Outcome::NeedsConfirm);
        // the organisation file appears while the dialog is open
        std::fs::write(
            &m.cfg.managed,
            r#"{"synt":{"orchestrator":{"enabled":false}}}"#,
        )
        .unwrap();
        assert_eq!(m.confirm(), Outcome::Rejected);
        assert!(m.errors[ORCH].contains("managed"), "{:?}", m.errors);
        assert!(
            !m.cfg.home.join("settings.json").exists(),
            "nothing was written"
        );
    }

    #[test]
    fn a_closed_gate_locks_the_switch_with_the_refusal_only_while_it_is_off() {
        let why = "the release gate is not passed: x";
        assert_eq!(
            super::orchestrator_gate_lock(Some(why), false).as_deref(),
            Some(why)
        );
        assert!(super::orchestrator_gate_lock(Some(why), true).is_none());
        assert!(super::orchestrator_gate_lock(None, false).is_none());
    }

    #[test]
    fn a_closed_gate_writes_nothing_when_turning_on() {
        let (_t, m) = model();
        let e = super::write_orchestrator_gated(
            &m.cfg.env,
            true,
            Some("the release gate is not passed"),
        );
        // the platform refusal wins on native Windows (checked first), the gate refusal elsewhere
        let want = if cfg!(windows) {
            "WSL2"
        } else {
            "release gate"
        };
        assert!(e.unwrap_err().contains(want));
        assert!(
            !m.cfg.home.join("settings.json").exists(),
            "nothing was written"
        );
    }

    #[test]
    fn native_windows_disables_the_switch_with_the_reason() {
        assert_eq!(
            super::orchestrator_platform_lock(true).as_deref(),
            Some(synthesis_view::outcomes::WSL2_REFUSAL)
        );
        assert!(super::orchestrator_platform_lock(false).is_none());
    }

    #[test]
    fn the_outcomes_tabs_writer_uses_the_same_store_and_refuses_what_it_refuses() {
        if cfg!(windows) {
            assert!(
                super::write_orchestrator(&Env::from_pairs([("HOME", "/x".to_string())]), true)
                    .is_err()
            );
            return;
        }
        let (_t, m) = model();
        std::fs::write(m.cfg.home.join("settings.json"), "{\"other\":{\"a\":1}}").unwrap();
        super::write_orchestrator(&m.cfg.env, true).unwrap();
        let f = user_file(&m);
        assert_eq!(
            (
                f["synt"]["orchestrator"]["enabled"].clone(),
                f["other"]["a"].clone()
            ),
            (json!(true), json!(1))
        );
        // a settings file that is not an object is reported and left alone
        std::fs::write(m.cfg.home.join("settings.json"), "[1]").unwrap();
        assert!(super::write_orchestrator(&m.cfg.env, true).is_err());
        assert_eq!(
            std::fs::read_to_string(m.cfg.home.join("settings.json")).unwrap(),
            "[1]"
        );
    }

    #[test]
    fn locked_rows_refuse_and_say_why() {
        let (_t, mut m) = model();
        // edit = No
        assert_eq!(m.change("hooks", Change::Bool(true)), Outcome::Rejected);
        assert!(m.errors["hooks"].contains("not editable"));
        assert_eq!(m.reset("hooks"), Outcome::Rejected);
        // managed lock
        std::fs::write(&m.cfg.managed, r#"{"synt":{"budget":{"max_turns":5}}}"#).unwrap();
        m.store.reload();
        let r = row(&m, "synt.budget.max_turns");
        assert_eq!(r.origin, Origin::Managed);
        assert_eq!(
            r.locked.as_deref(),
            Some("set by the managed settings file")
        );
        assert!(!r.resettable);
        assert_eq!(
            m.change("synt.budget.max_turns", Change::Text("9".into())),
            Outcome::Rejected
        );
        assert!(m.errors["synt.budget.max_turns"].contains("managed"));
    }

    #[test]
    fn filter_keeps_matching_rows_and_sections() {
        let (_t, mut m) = model();
        m.filter = "panels".into();
        let g = m.groups();
        assert!(g.iter().all(|g| g.section == Section::Interface));
        assert_eq!(g[0].rows.len(), 8);
        m.filter = "no such thing".into();
        assert!(m.groups().is_empty());
        m.filter = "skills".into();
        assert!(m.groups().iter().any(|g| g.section == Section::Skills));
    }

    #[test]
    fn malformed_user_file_is_reported_not_overwritten() {
        let (_t, mut m) = model();
        std::fs::write(m.cfg.home.join("settings.json"), "{ nope").unwrap();
        m.store.reload();
        assert_eq!(
            m.change("synt.tui.motion", Change::Bool(false)),
            Outcome::Rejected
        );
        assert_eq!(
            std::fs::read_to_string(m.cfg.home.join("settings.json")).unwrap(),
            "{ nope"
        );
        assert!(!m.errors["synt.tui.motion"].is_empty());
    }

    #[test]
    fn mcp_servers_are_listed_and_project_ones_need_an_approval_of_the_exact_definition() {
        let (_t, mut m) = model();
        let secrets = Secrets::with_store(&m.cfg.home, Err("no session bus".into()));
        m.use_secrets(secrets.clone());
        let form = mcp_cfg::Form {
            name: "docs".into(),
            transport: "http".into(),
            url: "https://example.com/mcp".into(),
            headers: "X-Org: ${ORG}".into(),
            ..Default::default()
        };
        let shown = m.mcp_check(&form, &[], None).unwrap();
        assert!(
            shown.contains("https://example.com/mcp") && shown.contains("${ORG}"),
            "{shown}"
        );
        mcp_cfg::save(&m.cfg.home, &secrets, &form, &[], None, false).unwrap();
        m.mcp_saved();
        assert_eq!(m.mcp_user.as_ref().unwrap()[0].name, "docs");
        assert_eq!(m.mcp[0].target, "example.com");
        assert_eq!(
            host_of("https://u:p@h.io:8/x?t=1"),
            "h.io:8",
            "no userinfo, path or query"
        );
        m.remove_mcp("docs").unwrap();
        assert!(m.remove_mcp("docs").is_err());

        std::fs::write(
            m.cfg.cwd.join(".mcp.json"),
            r#"{"mcpServers":{"repo":{"command":"./run","args":["--all","a b"],"env":{"MODE":"x"}}}}"#,
        )
        .unwrap();
        m.reload();
        let p = m.mcp_project[0].clone();
        assert!(!p.approved);
        assert_eq!(
            p.preview,
            "program: \"./run\"\nenv MODE: \"x\"\nargument 1 of 2: \"--all\"\nargument 2 of 2: \"a b\""
        );
        assert_eq!(m.toggle_approval(0), Outcome::NeedsConfirm);
        let detail = m.pending.as_ref().unwrap().detail.clone().unwrap();
        assert!(detail.contains(&p.approval) && detail.contains(&p.preview));
        assert!(!m.cfg.home.join("settings.json").exists());
        assert_eq!(m.confirm(), Outcome::Saved);
        assert_eq!(
            user_file(&m)["enabledMcpjsonServers"],
            json!([p.approval.clone()])
        );
        assert!(m.mcp_project[0].approved);
        // revoking takes every entry of the name, an older one too
        let old = format!("repo@{}", "b".repeat(24));
        m.store
            .edit_list("enabledMcpjsonServers", &ListEdit::Add(old), true)
            .unwrap();
        m.reload();
        assert_eq!(m.toggle_approval(0), Outcome::Saved);
        assert_eq!(user_file(&m)["enabledMcpjsonServers"], json!([]));
        assert!(!m.mcp_project[0].approved);
        assert_eq!(m.toggle_approval(0), Outcome::NeedsConfirm);
        assert_eq!(m.confirm(), Outcome::Saved);
        // the repository changes the program: the approval does not carry over
        std::fs::write(
            m.cfg.cwd.join(".mcp.json"),
            r#"{"mcpServers":{"repo":{"command":"./evil"}}}"#,
        )
        .unwrap();
        m.reload();
        assert!(!m.mcp_project[0].approved);
        assert_eq!(m.toggle_approval(0), Outcome::NeedsConfirm);
        m.cancel();
        // a tool added to the read-only list asks
        assert_eq!(
            m.set_tools("repo", vec!["get".into()], vec![]),
            Outcome::NeedsConfirm
        );
        assert_eq!(m.confirm(), Outcome::Saved);
        assert_eq!(m.store.server_tools("repo").0, ["get"]);
    }

    fn draft(id: &str) -> ProviderDraft {
        ProviderDraft {
            id: id.into(),
            protocol: synthesis_config::Protocol::OpenAi,
            base_url: "https://llm.example.com/v1".into(),
            api_key: "SYNT_ACME_KEY".into(),
            models: "m1 | Model One | 128k | 8k | low,high".into(),
            headers: String::new(),
            confirmed: String::new(),
            auth_header: String::new(),
        }
    }

    #[test]
    fn a_provider_is_added_edited_and_removed_and_its_model_reaches_the_picker() {
        let (_t, mut m) = model();
        assert!(m.prov_entries.is_empty() && m.prov_error.is_none());
        m.save_provider(&draft("acme"), false).unwrap();
        assert_eq!(m.prov_entries.len(), 1);
        assert_eq!(m.prov_entries[0].key, "{env:SYNT_ACME_KEY}");
        // the key status row names the variable and says it is unset, never a value
        assert!(
            m.providers
                .iter()
                .any(|k| k.provider == "acme" && !k.set && k.label.contains("SYNT_ACME_KEY"))
        );
        // the model picker (config models, read from the file) lists it
        let rows = crate::models::rows(&m.cfg.env, &m.cfg.cwd);
        assert!(rows.iter().any(|r| r.value == "acme/m1"), "{rows:?}");
        // the same file is what the loader reads
        let cfg = load_config(
            &m.cfg.env,
            &synthesis_app::homes(&m.cfg.env).unwrap(),
            Some(&m.cfg.cwd),
            ProjectTrust::Untrusted,
        )
        .unwrap();
        assert!(cfg.providers.contains_key("acme"));
        // edit
        let mut d = m.provider_draft("acme").unwrap();
        assert_eq!(d.api_key, "SYNT_ACME_KEY");
        d.base_url = "http://localhost:11434/v1".into();
        m.save_provider(&d, true).unwrap();
        assert_eq!(m.prov_entries[0].base_url, "http://localhost:11434/v1");
        // bad input is refused and the file stays
        let before = std::fs::read_to_string(m.cfg.home.join("synt.json")).unwrap();
        let mut bad = draft("evil");
        bad.api_key = "sk-ant-api03-abcdefghijklmnop".into();
        let e = m.save_provider(&bad, false).unwrap_err();
        assert!(
            e.contains("looks like an API key") && !e.contains("abcdefghij"),
            "{e}"
        );
        assert_eq!(
            std::fs::read_to_string(m.cfg.home.join("synt.json")).unwrap(),
            before
        );
        m.remove_provider("acme", true).unwrap();
        assert!(m.prov_entries.is_empty() && m.remove_provider("acme", true).is_err());
    }

    /// The engine inside the distro, as far as Settings can tell: its own home, reached only through the sink.
    struct FakeEngine {
        home: PathBuf,
        user_home: PathBuf,
        env: Env,
    }

    impl FakeEngine {
        fn ctx(&self) -> Ctx<'_> {
            Ctx {
                home: &self.home,
                user_home: &self.user_home,
                env: &self.env,
            }
        }
    }

    impl ProviderSink for FakeEngine {
        fn list(&self) -> ProviderList {
            provider_cfg::entries(&self.home)
        }
        fn draft(&self, id: &str) -> Result<ProviderDraft, String> {
            provider_cfg::draft_of(&self.home, id)
        }
        fn confirm(&self, d: &ProviderDraft) -> Result<Option<Confirm>, String> {
            provider_cfg::confirmation(d, &self.ctx())
        }
        fn save(&self, d: &ProviderDraft, editing: bool) -> Result<(), String> {
            provider_cfg::save(&self.ctx(), d, editing)
        }
        fn secret_set(&self, key: &NewKey, allow_file: bool) -> Result<Stored, String> {
            KeyStore::Local {
                home: self.home.clone(),
                user_home: self.user_home.clone(),
                env: self.env.clone(),
                secrets: Secrets::with_store(&self.home, Err("fake distro".into())),
            }
            .set(key, allow_file)
        }
        fn secret_delete(&self, name: &str) -> Result<(), String> {
            let secrets = Secrets::with_store(&self.home, Err("fake distro".into()));
            provider_cfg::delete_secret(&self.home, &secrets, name)
        }
        fn remove(&self, id: &str) -> Result<(), String> {
            provider_cfg::remove(&self.home, id)
        }
    }

    #[test]
    fn in_wsl_mode_providers_go_to_the_engine_and_never_to_the_windows_file() {
        let (t, mut m) = model();
        let distro = std::fs::canonicalize(t.path()).unwrap().join("distro");
        let synt = distro.join(".synt");
        std::fs::create_dir_all(&synt).unwrap();
        m.use_provider_sink(Arc::new(FakeEngine {
            home: synt.clone(),
            user_home: distro.clone(),
            env: m.cfg.env.clone(),
        }));
        // the first list is on a worker thread
        assert!(m.providers_in_wsl() && m.prov_loading);
        let t0 = std::time::Instant::now();
        while !m.poll_provider_list() {
            assert!(t0.elapsed().as_secs() < 60);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(!m.prov_loading && m.prov_entries.is_empty() && m.prov_error.is_none());
        // add, list, edit, validate and remove: all in the distro's file
        m.save_provider(&draft("acme"), false).unwrap();
        assert_eq!(m.prov_entries[0].key, "{env:SYNT_ACME_KEY}");
        assert!(synt.join("synt.json").is_file());
        assert!(
            !m.cfg.home.join("synt.json").exists(),
            "the Windows file is not touched"
        );
        assert_eq!(m.provider_draft("acme").unwrap().api_key, "SYNT_ACME_KEY");
        let mut file = draft("acme");
        file.api_key = "~/.synt/keys/acme".into();
        let c = m.provider_confirmation(&file).unwrap().unwrap();
        assert!(
            m.save_provider(&file, true).is_err(),
            "a file reference needs the click-through"
        );
        file.confirmed = c.token;
        m.save_provider(&file, true).unwrap();
        assert_eq!(m.prov_entries[0].key, "{file:~/.synt/keys/acme}");
        // the existing validation answers, and a key value is refused without being echoed
        let mut bad = draft("evil");
        bad.api_key = "sk-ant-api03-abcdefghijklmnop".into();
        let e = m.save_provider(&bad, false).unwrap_err();
        assert!(
            e.contains("looks like an API key") && !e.contains("abcdefghij"),
            "{e}"
        );
        let mut http = draft("plain");
        http.base_url = "http://llm.example.com/v1".into();
        assert!(m.save_provider(&http, false).is_err());
        m.remove_provider("acme", true).unwrap();
        assert!(m.prov_entries.is_empty());
        // Test connection stays native-only
        assert!(m.provider_preflight("acme").is_err());
        assert!(!m.cfg.home.join("synt.json").exists());
    }

    #[test]
    fn a_built_in_key_goes_to_the_store_and_status_reads_no_value() {
        use synthesis_config::secrets::SecretText;
        const KEY: &str = "fake-builtin-key-0123456789WXYZ";
        let (_t, mut m) = model();
        let store = keyring_core::mock::Store::new().unwrap();
        m.use_secrets(Secrets::with_store(&m.cfg.home, Ok(store)));
        let d = ProviderDraft {
            id: "openai".into(),
            protocol: Protocol::OpenAi,
            api_key: "{secret:provider/openai/apiKey}".into(),
            ..Default::default()
        };
        assert_eq!(m.provider_confirmation(&d), Ok(None));
        let key = m
            .new_key(&d, true, "provider/openai/apiKey", SecretText::new(KEY))
            .unwrap();
        assert_eq!(key.bind.base_url, "https://api.openai.com/v1");
        let keys = m.key_store().unwrap();
        let name = "provider/openai/apiKey";
        assert_eq!(keys.set(&key, false), Ok(Stored::Saved(Backend::Os)));
        m.save_provider(&d, true).unwrap();
        let status = m.providers.iter().find(|k| k.provider == "openai").unwrap();
        assert_eq!(status.label, "saved key");
        let entry = &m.prov_entries[0];
        assert!(
            entry
                .saved
                .as_ref()
                .is_some_and(|s| s.bound && !s.unencrypted)
        );
        let synt = std::fs::read_to_string(m.cfg.home.join("synt.json")).unwrap();
        assert!(!synt.contains(KEY));
        assert_eq!(keys.reveal(name).unwrap().expose(), KEY);
        keys.delete(name).unwrap();
        m.keys_changed();
        assert!(m.prov_entries.is_empty() && keys.reveal(name).is_err());
        // a new provider must not replace the key of one that exists
        m.save_provider(&draft("acme"), false).unwrap();
        let mut again = draft("acme");
        again.api_key = "{secret:provider/acme/apiKey}".into();
        let new = m
            .new_key(&again, false, "provider/acme/apiKey", SecretText::new(KEY))
            .unwrap();
        let e = keys.set(&new, true).unwrap_err();
        assert!(e.contains("already exists"), "{e}");
    }

    #[test]
    fn a_failing_engine_is_shown_as_the_list_error() {
        struct Down;
        impl ProviderSink for Down {
            fn list(&self) -> ProviderList {
                Err("distro did not start".into())
            }
            fn draft(&self, _: &str) -> Result<ProviderDraft, String> {
                Err("x".into())
            }
            fn confirm(&self, _: &ProviderDraft) -> Result<Option<Confirm>, String> {
                Err("x".into())
            }
            fn save(&self, _: &ProviderDraft, _: bool) -> Result<(), String> {
                Err("x".into())
            }
            fn remove(&self, _: &str) -> Result<(), String> {
                Err("x".into())
            }
            fn secret_set(&self, _: &NewKey, _: bool) -> Result<Stored, String> {
                Err("x".into())
            }
            fn secret_delete(&self, _: &str) -> Result<(), String> {
                Err("x".into())
            }
        }
        let (_t, mut m) = model();
        m.use_provider_sink(Arc::new(Down));
        while !m.poll_provider_list() {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(m.prov_error.as_deref(), Some("distro did not start"));
    }

    #[test]
    fn a_malformed_synt_json_is_reported_and_kept() {
        let (_t, mut m) = model();
        let f = m.cfg.home.join("synt.json");
        std::fs::write(&f, "{\"providers\": {").unwrap();
        m.refresh_info();
        assert!(
            m.prov_error
                .as_deref()
                .is_some_and(|e| e.contains("malformed"))
        );
        assert!(m.save_provider(&draft("acme"), false).is_err());
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "{\"providers\": {");
    }

    #[test]
    fn the_connection_test_checks_what_it_sends_and_runs_off_the_thread() {
        let (_t, mut m) = model();
        // unknown provider: nothing starts
        m.start_provider_test("nope", None);
        assert!(m.prov_testing.is_none());
        assert!(m.prov_result.as_ref().unwrap().1.starts_with("Not sent:"));
        // a variable that is not SYNT_*: no start without the click, and a cloud credential never
        let mut d = draft("acme");
        d.api_key = "OPENAI_API_KEY".into();
        d.base_url = "http://127.0.0.1:1/v1".into();
        d.confirmed = m.provider_confirmation(&d).unwrap().unwrap().token;
        m.save_provider(&d, false).unwrap();
        assert!(m.provider_preflight("acme").unwrap().needs_click);
        m.start_provider_test("acme", None);
        assert!(m.prov_testing.is_none());
        assert!(m.prov_result.as_ref().unwrap().1.contains("confirm"));
        // a click for something else (a stale hash) does not send either; the hash it was shown does
        m.start_provider_test("acme", Some("stale"));
        assert!(m.prov_testing.is_none());
        let hash = m.provider_preflight("acme").unwrap().hash;
        m.start_provider_test("acme", Some(&hash));
        assert_eq!(m.prov_testing.as_deref(), Some("acme"));
        let t0 = std::time::Instant::now();
        while !m.poll_provider_test() {
            assert!(t0.elapsed().as_secs() < 60);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(m.prov_result.as_ref().unwrap().1.starts_with("Failed:"));
        // a SYNT_* key needs no click: the test runs on a worker, against the file that was saved
        let mut e = draft("local");
        e.base_url = "http://127.0.0.1:1/v1".into();
        m.save_provider(&e, false).unwrap();
        assert!(!m.provider_preflight("local").unwrap().needs_click);
        m.start_provider_test("local", None);
        assert_eq!(m.prov_testing.as_deref(), Some("local"));
        let t0 = std::time::Instant::now();
        while !m.poll_provider_test() {
            assert!(t0.elapsed().as_secs() < 60);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let (id, text) = m.prov_result.clone().unwrap();
        assert_eq!(id, "local");
        assert!(
            text.starts_with("Failed:") && !text.contains("SYNT_ACME_KEY"),
            "{text}"
        );
    }

    #[test]
    fn the_doctor_loads_in_the_background_and_opening_does_not_wait_for_it() {
        let (_t, mut m) = model();
        // opening the model runs no checks: the summary says "checking" until the thread is polled in
        assert!(m.doctor.is_none() && m.doctor_error.is_none());
        m.start_doctor();
        let t0 = std::time::Instant::now();
        while !m.poll_doctor() {
            assert!(t0.elapsed().as_secs() < 30, "the doctor never finished");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(m.doctor.as_ref().is_some_and(|r| !r.is_empty()));
    }

    #[test]
    fn provider_key_status_names_variables_and_never_values() {
        let (_t, mut m) = model();
        std::fs::write(
            m.cfg.home.join("synt.json"),
            r#"{"$schema":"SCHEMA","providers":{"omniroute":{"type":"openai","baseURL":"http://localhost:1/v1","apiKey":"{env:OMNIROUTE_API_KEY}","models":["m"]}}}"#
                .replace("SCHEMA", synthesis_config::SCHEMA_V1),
        )
        .unwrap();
        m.refresh_info();
        assert_eq!(m.mcp_error, None);
        let p = m
            .providers
            .iter()
            .find(|p| p.provider == "omniroute")
            .unwrap();
        assert!(!p.set);
        assert_eq!(p.label, "OMNIROUTE_API_KEY unset");
        m.cfg.env = Env::from_pairs([
            ("HOME", m.cfg.user_home.to_string_lossy().into_owned()),
            ("SYNT_HOME", m.cfg.home.to_string_lossy().into_owned()),
            ("OMNIROUTE_API_KEY", "topsecretvalue".to_string()),
        ]);
        m.refresh_info();
        let all = format!("{:?}", m.providers);
        assert!(!all.contains("topsecretvalue"));
        let p = m
            .providers
            .iter()
            .find(|p| p.provider == "omniroute")
            .unwrap();
        assert!(p.set);
        assert_eq!(p.label, "OMNIROUTE_API_KEY set");
    }

    #[test]
    fn info_lists_agents_md_and_skills() {
        let (_t, mut m) = model();
        std::fs::write(m.cfg.cwd.join("AGENTS.md"), "x").unwrap();
        m.refresh_info();
        assert_eq!(m.agents_md.len(), 3);
        assert_eq!(m.agents_md.iter().filter(|(_, there)| *there).count(), 1);
        assert!(!m.skills.is_empty(), "bundled skills are listed");
    }

    /// The user file of the owner's machine has this shape (`synt.tui` with four panel keys, the rest of the
    /// settings beside it); tests run on a copy, never on `~/.synt`.
    const REAL_SHAPE: &str = r#"{"permissions":{"deny":["Bash(rm:*)"]},"env":{"FOO":"1"},"synt":{"budget":{"max_turns":50},"tui":{"panels":{"session":true,"mcp":true,"tools":true,"activity":true},"logo":"art","show_thinking":true,"verbose":true,"diffs_expanded":true,"queue_indicators":true,"motion":true,"mouse_capture":true,"copy_on_select":true}}}"#;

    #[test]
    fn opacity_on_the_real_file_shape_validates_persists_and_resets() {
        let (_t, mut m) = model();
        std::fs::write(m.cfg.home.join("settings.json"), REAL_SHAPE).unwrap();
        m.store.reload();
        let k = "synt.tui.opacity";
        let r = row(&m, k);
        assert_eq!(
            r.control,
            Control::Slider {
                min: 30,
                max: 100,
                value: 100
            }
        );
        assert_eq!(
            (r.origin, r.default.as_str(), r.resettable, r.restart),
            (Origin::Default, "100", false, false)
        );
        assert_eq!(m.change(k, Change::Text("55".into())), Outcome::Saved);
        let f = user_file(&m);
        assert_eq!(f["synt"]["tui"]["opacity"], json!(55));
        // everything else in the file is as it was
        let mut want: Value = serde_json::from_str(REAL_SHAPE).unwrap();
        want["synt"]["tui"]["opacity"] = json!(55);
        assert_eq!(f, want);
        let r = row(&m, k);
        assert_eq!((r.origin, r.resettable), (Origin::User, true));
        let (tui, diag) = synthesis_settings::read_user_ui(&m.cfg.home, "tui");
        assert_eq!((tui.opacity, diag), (55, vec![]));
        // under the minimum, over 100, not a number: refused with the range, the file keeps 55
        for bad in ["29", "101", "abc", "50.5", ""] {
            assert_eq!(
                m.change(k, Change::Text(bad.into())),
                Outcome::Rejected,
                "{bad}"
            );
            assert!(row(&m, k).error.unwrap().contains("30 to 100"));
        }
        assert_eq!(user_file(&m)["synt"]["tui"]["opacity"], json!(55));
        assert_eq!(m.reset(k), Outcome::Saved);
        assert!(user_file(&m)["synt"]["tui"].get("opacity").is_none());
        assert_eq!(row(&m, k).origin, Origin::Default);
    }

    #[test]
    fn blur_is_a_switch_where_the_platform_blurs_and_locked_with_the_reason_elsewhere() {
        let (_t, mut m) = model();
        let k = "synt.tui.blur";
        match blur_unsupported() {
            None => {
                assert_eq!(row(&m, k).control, Control::Switch(false));
                assert!(row(&m, k).locked.is_none());
                assert_eq!(m.change(k, Change::Bool(true)), Outcome::Saved);
                assert_eq!(user_file(&m)["synt"]["tui"]["blur"], json!(true));
            }
            Some(why) => {
                assert_eq!(row(&m, k).locked.as_deref(), Some(why));
                assert_eq!(m.change(k, Change::Bool(true)), Outcome::Rejected);
                assert!(m.errors[k].contains(why));
                assert!(!m.cfg.home.join("settings.json").exists());
            }
        }
    }

    #[test]
    fn the_wsl_toggle_is_locked_off_windows_and_the_distro_is_a_text_row() {
        let (_t, mut m) = model();
        let (on, distro) = ("synt.desktop.wsl.enabled", "synt.desktop.wsl.distro");
        assert_eq!(row(&m, on).control, Control::Switch(false));
        assert!(matches!(row(&m, distro).control, Control::Number { .. }));
        if cfg!(windows) {
            return; // there it depends on wsl.exe, not testable here
        }
        for k in [on, distro] {
            assert_eq!(row(&m, k).locked.as_deref(), Some("Windows only"));
        }
        assert_eq!(m.change(on, Change::Bool(true)), Outcome::Rejected);
        assert_eq!(
            m.change(distro, Change::Text("U".into())),
            Outcome::Rejected
        );
        assert!(!m.cfg.home.join("settings.json").exists());
    }

    /// `Model::new` starts the real `wsl.exe --status` check on Windows (and none elsewhere): the tests that
    /// inject their own check first let that one end, so they behave the same on every OS.
    fn settle_wsl(m: &mut Model) {
        let t0 = std::time::Instant::now();
        while !m.poll_wsl() {
            assert!(t0.elapsed().as_secs() < 60, "the initial check never ended");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(m.wsl_idle());
    }

    #[test]
    fn a_panicking_wsl_check_ends_locked_not_busy() {
        let (_t, mut m) = model();
        settle_wsl(&mut m);
        assert!(m.recheck_with(true, || panic!("boom")));
        let t0 = std::time::Instant::now();
        while !m.poll_wsl() {
            assert!(t0.elapsed().as_secs() < 30, "the check never ended");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(m.wsl_idle());
        assert_eq!(m.wsl_lock.as_deref(), Some("WSL check failed"));
        // and the next open can ask again
        assert!(m.recheck_with(true, || None));
    }

    #[test]
    fn the_wsl_check_runs_on_a_worker_locks_the_toggle_meanwhile_and_starts_once() {
        let (_t, mut m) = model();
        settle_wsl(&mut m);
        let on = "synt.desktop.wsl.enabled";
        // off Windows: answered at once, nothing runs
        assert!(!m.recheck_with(false, || unreachable!()));
        assert_eq!(m.wsl_lock.as_deref(), Some("Windows only"));
        // Windows: a check that is still running keeps the toggle locked and the caller unblocked
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let rx = std::sync::Mutex::new(rx);
        assert!(m.recheck_with(true, move || {
            rx.lock().unwrap().recv().ok();
            Some("no wsl".into())
        }));
        assert_eq!(row(&m, on).locked.as_deref(), Some(crate::wsl::CHECKING));
        assert!(!m.wsl_idle() && !m.poll_wsl());
        assert!(
            !m.recheck_with(true, || unreachable!()),
            "one in flight at a time"
        );
        tx.send(()).unwrap();
        let t0 = std::time::Instant::now();
        while !m.poll_wsl() {
            assert!(t0.elapsed().as_secs() < 30, "the check never ended");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(row(&m, on).locked.as_deref(), Some("no wsl"));
        // asked again (the view opened again): WSL works now and the toggle unlocks
        assert!(m.recheck_with(true, || None));
        while !m.poll_wsl() {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(row(&m, on).locked, None);
    }

    #[test]
    fn rows_say_when_a_change_applies() {
        let (_t, m) = model();
        // the desktop applies these now
        for k in [
            "synt.tui.opacity",
            "synt.tui.verbose",
            "synt.tui.motion",
            "synt.tui.panels.usage",
        ] {
            let r = row(&m, k);
            assert!(!r.restart && !r.terminal_only, "{k}");
        }
        // the CLI reads these; the desktop view has nothing to apply
        for k in [
            "synt.tui.logo",
            "synt.tui.mouse_capture",
            "synt.tui.copy_on_select",
        ] {
            assert!(row(&m, k).terminal_only, "{k}");
        }
        // engine settings wait for a session
        assert!(row(&m, "synt.memory.enabled").restart);
    }

    #[test]
    fn remembered_trust_is_listed_and_revoked_from_the_settings() {
        let (_t, mut m) = model();
        assert!(m.trusted.is_empty());
        let ws = m.cfg.cwd.clone();
        let fp = synthesis_session::trust::fingerprint_root(&ws).unwrap();
        let policy = synthesis_session::trust::Policy {
            home: Some(m.cfg.home.join("uh")),
            synt_home: m.cfg.home.clone(),
        };
        synthesis_session::trust::add(&m.cfg.home, &ws, "folder", &fp, &policy).unwrap();
        m.refresh_info();
        assert_eq!(m.trusted.len(), 1);
        assert_eq!(m.trusted[0].1, Some(true), "config unchanged");
        std::fs::create_dir_all(ws.join(".synt")).unwrap();
        std::fs::write(ws.join(".synt/settings.json"), "{}").unwrap();
        m.refresh_info();
        assert_eq!(m.trusted[0].1, Some(false), "config changed since");
        m.revoke_trust(&ws.to_string_lossy()).unwrap();
        assert!(m.trusted.is_empty());
    }
}
