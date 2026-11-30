//! The typed catalogue of settings a UI may show: sections, fields, kinds, scope, edit policy.
//! Pure data. Every key exists in `synthesis-settings` / the crates that read it
//! (docs/specs/config.md §6.1); nothing here is invented.

use serde_json::{Value, json};
use synthesis_settings::UI_PANELS;

/// Sections of the Settings view. Titles follow the topology cards of `cli.html`; the design has no
/// settings form for them (see docs/specs/desktop.md §6), so each is mapped to real keys below.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    UserPrompt,
    Memory,
    Execution,
    Guards,
    Hooks,
    /// Custom providers of the user `synt.json` (not `settings.json` keys): the desktop draws the editor.
    Providers,
    Mcp,
    Skills,
    SubAgents,
    /// Not a card in the design: the `synt.tui` toggles the CLI already has.
    Interface,
    /// Not a card in the design: how the desktop window looks (`synt.tui.opacity`, `blur`, logo, motion).
    Appearance,
}

impl Section {
    pub const ALL: [Section; 11] = [
        Section::UserPrompt,
        Section::Memory,
        Section::Execution,
        Section::Guards,
        Section::Hooks,
        Section::Providers,
        Section::Mcp,
        Section::Skills,
        Section::SubAgents,
        Section::Interface,
        Section::Appearance,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Section::UserPrompt => "USER & PROMPT",
            Section::Memory => "MEMORY",
            Section::Execution => "EXECUTION",
            Section::Guards => "GUARDS",
            Section::Hooks => "HOOKS",
            Section::Providers => "PROVIDERS",
            Section::Mcp => "MCP",
            Section::Skills => "SKILLS",
            Section::SubAgents => "SUB-AGENTS",
            Section::Interface => "INTERFACE",
            Section::Appearance => "APPEARANCE",
        }
    }

    /// Why a section has no (or few) editable fields.
    pub fn note(self) -> Option<&'static str> {
        match self {
            Section::UserPrompt => Some(
                "no backend key: the user name and the task are session state; the prompt rules are AGENTS.md files; model and effort live in synt.json and state.json (/model, /effort)",
            ),
            Section::Skills => Some(
                "no backend key: skills are files in <home>/skills and <project>/.synt/skills; there is no on/off setting",
            ),
            Section::SubAgents => Some(
                "no backend key for the planner/coder/reviewer toggles: agents are files in <home>/agents (project ones only with --trust-project)",
            ),
            Section::Guards => Some(
                "no backend key for sandbox or network: they are `--sandbox` and `--network` flags of the run, not settings",
            ),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ListItem {
    /// Non-empty text of at most 1024 characters.
    Text,
    /// A valid MCP server name.
    ServerName,
    /// A permission rule `Tool(pattern)`; `allow`: it grants.
    Rule { allow: bool },
    /// An existing folder, by its absolute path.
    Directory,
    /// The name of an environment variable.
    EnvName,
    /// `NAME@HASH`: an approval bound to one definition of a project MCP server.
    Approval,
    /// One visible line (a shell command, a peer rule): nothing invisible, shown as it is.
    Command,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Bool,
    Enum(&'static [&'static str]),
    Int {
        min: u64,
        max: u64,
    },
    Float {
        min: f64,
        max: f64,
    },
    /// A whole percentage shown as a slider.
    Percent {
        min: u64,
        max: u64,
    },
    List(ListItem),
    /// A single-line name of at most 255 characters (no control characters, not starting with `-`).
    Text,
    /// An object or list the UI shows but never writes.
    ReadOnly,
    /// Written by its own editor (see `Compound`), never by `set`.
    Editor,
    /// A program file by its absolute path, outside the workspace.
    Program,
    /// `"all"`, or `{"auto": [some of these]}` (`synt.conductor.confirm`).
    Choices(&'static [&'static str]),
    /// `synt.pricing`: `{"<provider/model>" or "<model>": {input_per_mtok, output_per_mtok, ...}}`.
    Prices,
}

const AUTO_CONFIRM: &str = "this changes what auto mode approves without asking you";

/// Which files the loader reads the key from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// The user settings file only; project, local, `--settings` and managed copies are ignored.
    UserOnly,
    /// The user and the managed settings file (managed wins); project, local and `--settings` copies
    /// are ignored. For keys that decide where the agent runs, which no repository or command line may set.
    UserManaged,
    /// User, `--settings`, managed; project and local only when the project is trusted.
    Layered,
    /// As `Layered`, but an untrusted project may also set it (it can only tighten: deny/ask,
    /// safe modes, MCP disables).
    Tighten,
}

/// May the UI write it (to the USER file)?
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edit {
    Yes,
    /// Writable after the person confirms: the reason is what to tell them.
    Confirm(&'static str),
    /// Never from the UI; the reason is shown next to the value.
    No(&'static str),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Field {
    /// Dotted path in settings.json, e.g. `synt.tui.panels.mcp`.
    pub key: String,
    pub section: Section,
    pub label: String,
    pub kind: Kind,
    /// `None`: no fixed default (the built-in behaviour is described in `help`).
    pub default: Option<Value>,
    pub help: String,
    pub scope: Scope,
    /// A running session keeps the old value until it is restarted.
    pub restart: bool,
    pub edit: Edit,
    /// Lists: why removing an entry needs a confirmation (adding follows `edit`).
    pub confirm_remove: Option<&'static str>,
    /// Heading of the card the field sits in, inside its section's tab (see [`group_of`]).
    pub group: &'static str,
}

impl Field {
    fn new(key: impl Into<String>, section: Section, label: impl Into<String>, kind: Kind) -> Self {
        Field {
            key: key.into(),
            section,
            label: label.into(),
            kind,
            default: None,
            help: String::new(),
            scope: Scope::UserOnly,
            restart: true,
            edit: Edit::Yes,
            confirm_remove: None,
            group: "",
        }
    }
    fn def(mut self, v: Value) -> Self {
        self.default = Some(v);
        self
    }
    fn help(mut self, h: &str) -> Self {
        self.help = h.into();
        self
    }
    fn scope(mut self, s: Scope) -> Self {
        self.scope = s;
        self
    }
    fn live(mut self) -> Self {
        self.restart = false;
        self
    }
    fn edit(mut self, e: Edit) -> Self {
        self.edit = e;
        self
    }
    fn removing(mut self, why: &'static str) -> Self {
        self.confirm_remove = Some(why);
        self
    }
    /// A value the UI shows but never writes.
    fn shown(self, why: &'static str) -> Self {
        self.edit(Edit::No(why))
    }
    /// What to tell the person before an entry of this list is added (`add`) or removed.
    pub fn list_confirm(&self, add: bool) -> Option<&'static str> {
        match self.edit {
            Edit::Confirm(why) if add => Some(why),
            _ if !add => self.confirm_remove,
            _ => None,
        }
    }
    /// A list every layer adds to: the user file edits its own entries, a managed entry does not
    /// lock the others.
    pub fn union(&self) -> bool {
        matches!(
            self.key.as_str(),
            "permissions.allow"
                | "permissions.deny"
                | "permissions.ask"
                | "permissions.additionalDirectories"
                | "synt.secrets.deny"
                | "enabledMcpjsonServers"
                | "disabledMcpjsonServers"
        )
    }
    /// The security-sensitive keys: anything that can widen what the agent may do or send.
    pub fn sensitive(&self) -> bool {
        !matches!(self.edit, Edit::Yes)
    }
    /// Segments of `key`.
    pub fn path(&self) -> impl Iterator<Item = &str> {
        self.key.split('.')
    }
}

pub struct SettingsSchema {
    pub fields: Vec<Field>,
}

impl Default for SettingsSchema {
    fn default() -> Self {
        Self::new()
    }
}

impl SettingsSchema {
    pub fn new() -> Self {
        use Kind::*;
        use Section::*;
        let b = |k: &str, s, l: &str, d: bool| Field::new(k, s, l, Bool).def(json!(d));
        let mut f = vec![
            // ---- MEMORY
            b("synt.memory.enabled", Memory, "Auto-memory", true)
                .help("Retrieve and store memories across sessions. A project file can only turn it off."),
            b("synt.memory.reflection", Memory, "Memory reflection", false)
                .help("Send a digest of each task (request, tool calls, user turns) to the model provider to write memories.")
                .edit(Edit::Confirm("this sends task digests to your model provider")),
            Field::new("synt.memory.daily_budget_usd", Memory, "Reflection daily budget (USD)", Float { min: 0.0, max: 1000.0 })
                .def(json!(0.5))
                .help("Most the reflection model calls may cost per day."),
            Field::new("synt.memory.disabled_workspaces", Memory, "Workspaces without memory", List(ListItem::Text))
                .help("Glob patterns matched against the project root; memory is off there."),
            Field::new("synt.images.retentionDays", Memory, "Keep stored images (days)", Int { min: 0, max: 3650 })
                .def(json!(30))
                .help("Days a pasted or returned image stays in the session store; 0 keeps them forever."),
            // ---- EXECUTION
            Field::new("synt.budget.max_turns", Execution, "Max turns", Int { min: 1, max: 1_000_000 })
                .scope(Scope::Layered).help("Model turns per task. Unset: the built-in limit."),
            Field::new("synt.budget.max_tool_calls", Execution, "Max tool calls", Int { min: 1, max: 1_000_000 })
                .scope(Scope::Layered).help("Tool calls per task. Unset: the built-in limit."),
            Field::new("synt.budget.max_verify_attempts", Execution, "Max verify attempts", Int { min: 1, max: 1_000_000 })
                .scope(Scope::Layered).help("Verification retries per task (synt.verification.max_attempts overrides it)."),
            Field::new("synt.verification.max_attempts", Execution, "Verification attempts", Int { min: 1, max: 100 })
                .scope(Scope::Layered).help("Attempts of the verification gate and the session budget."),
            Field::new("synt.verification.inferred_only", Execution, "Inferred-only checks", Enum(&["cap_unverified", "allow_passed"]))
                .def(json!("cap_unverified")).scope(Scope::Layered)
                .help("cap_unverified: a task with only inferred checks stays unverified. allow_passed: it may pass.")
                .edit(Edit::Confirm("allow_passed lets inferred checks alone mark a task passed")),
            Field::new("synt.verification.checks", Execution, "Required checks", Editor).scope(Scope::Layered)
                .help("Commands that must pass before a task counts as verified. A trusted project's list replaces yours.")
                .edit(Edit::Confirm("each check is a shell command the verifier runs")),
            b("synt.context.auto_compact", Execution, "Auto-compact context", true)
                .help("Compact the conversation before the context window fills."),
            Field::new("synt.context.auto_compact_threshold", Execution, "Compact at", Float { min: 0.5, max: 0.95 })
                .def(json!(0.85)).help("Fraction of the context window that triggers compaction."),
            b("synt.shell.user_commands_model_turn", Execution, "Model turn after !cmd", true)
                .help("The model analyses the result of a `!cmd` (`!!cmd` never does)."),
            b("synt.shell.user_commands_unsandboxed", Execution, "Run !cmd outside the sandbox", false)
                .help("Off: `!cmd` runs in the same sandbox and network mode as the Bash tool.")
                .edit(Edit::Confirm("this runs your `!` commands without the OS sandbox")),
            b("synt.sandbox.wsl.hide_windows_drives", Execution, "WSL: hide Windows drives from commands", true)
                .help("On WSL the sandbox hides /mnt/c and the other Windows drives from commands (the workspace and --sandbox-read folders on a drive stay). Off: drives stay readable (still never writable). Costs when on: sibling projects on a drive and symlinks into /mnt/c are not visible.")
                .edit(Edit::Confirm("this lets sandboxed commands READ your Windows drives")),
            Field::new("synt.secrets.deny", Execution, "Extra secret paths", List(ListItem::Text))
                .scope(Scope::Tighten)
                .removing("removing a pattern lets the agent read the files it hid")
                .help("Patterns of files the agent must never read, show or commit, added to the built-in secret names (a project can only add). `*.pfx`, `.env.local`, `secrets/**`, `~/vault/**`, `/abs/path`; `*` within a name, `**` across folders, no `!`. Detection is by path name, not content. The OS sandbox also hides the patterns that name concrete folders or files (`synt doctor` lists the rest)."),
            Field::new("synt.sandbox.network.allowedHosts", Execution, "Hosts for --network hosts", List(ListItem::Text))
                .scope(Scope::UserManaged)
                .help("Hosts commands may reach with `--network hosts`: `host` (port 443), `host:port`, `*.suffix`. Only through the egress proxy; a name never reaches a private address. It limits destinations, not what is sent to an allowed host. Managed settings replace this list."),
            Field::new("synt.sandbox.limits.fileSizeMiB", Execution, "Sandbox: largest file (MiB)", Int { min: 0, max: 100_000_000 })
                .scope(Scope::UserManaged).def(json!(4096)).help("Largest file one sandboxed process may write (RLIMIT_FSIZE, Linux). 0 = no limit."),
            Field::new("synt.sandbox.limits.memoryMiB", Execution, "Sandbox: memory (MiB)", Int { min: 0, max: 100_000_000 })
                .scope(Scope::UserManaged).def(json!(8192)).help("Memory cap of the sandboxed commands (cgroup v2 memory.max). Linux with a delegated cgroup only; elsewhere it is NOT enforced (synt doctor says so). 0 = no limit."),
            Field::new("synt.sandbox.limits.diskQuotaMiB", Execution, "Sandbox: disk growth (MiB)", Int { min: 0, max: 100_000_000 })
                .scope(Scope::UserManaged).def(json!(20480)).help("How much the workspace and temp dir may grow during one command before it is killed (checked every few seconds, so it can overshoot; minimum 1024). 0 = no limit."),
            Field::new("synt.sandbox.limits.tasks", Execution, "Sandbox: processes and threads", Int { min: 0, max: 100_000_000 })
                .scope(Scope::UserManaged).def(json!(1024)).help("Cap on tasks of the sandboxed commands (cgroup v2 pids.max); same availability as the memory cap. 0 = no limit."),
            Field::new("synt.sandbox.limits.openFiles", Execution, "Sandbox: open files", Int { min: 0, max: 100_000_000 })
                .scope(Scope::UserManaged).def(json!(0)).help("RLIMIT_NOFILE for sandboxed commands (Linux). 0 = not set."),
            Field::new("synt.sandbox.limits.processes", Execution, "Sandbox: RLIMIT_NPROC", Int { min: 0, max: 100_000_000 })
                .scope(Scope::UserManaged).def(json!(0)).help("RLIMIT_NPROC (Linux). It counts ALL your processes, not only the sandbox's, so a low value makes fork fail; prefer tasks. 0 = not set."),
            Field::new("synt.sandbox.limits.cpuSeconds", Execution, "Sandbox: CPU seconds", Int { min: 0, max: 100_000_000 })
                .scope(Scope::UserManaged).def(json!(0)).help("RLIMIT_CPU per process (Linux). 0 = not set."),
            b("synt.modelInfo.fetch", Execution, "Fetch model info at start", true)
                .help("Ask each provider's /v1/models for context windows and limits."),
            Field::new("synt.compat.write_node_transcripts", Execution, "Write Node-format transcripts", Bool)
                .scope(Scope::Layered).help("Also write transcripts the old Node CLI can read."),
            Field::new("synt.browser.login_timeout_sec", Execution, "Browser login timeout (s)", Int { min: 10, max: 3600 })
                .def(json!(600)).help("How long a browser login waits for the person."),
            Field::new("synt.browser.headed", Execution, "Show the agent's browser", Bool).def(json!(true))
                .help("The agent's browser opens a visible window with a cursor and field highlight so you can watch it (needs a display; otherwise it runs headless with a note). Same profile isolation, URL policy and download rules as headless. `synt run` keeps headless unless this is true."),
            Field::new("synt.browser.screenshots", Execution, "Browser screenshots to the model", Enum(&["withhold_when_secrets", "allow"]))
                .scope(Scope::UserManaged).def(json!("withhold_when_secrets"))
                .help("Applies to browser screenshots only. withhold_when_secrets (safe): the model gets no screenshot image, only a text summary of the page. allow: browser screenshots are sent to the model even when a secret is registered or a login page is open. Pixels cannot be redacted: text from the page (DOM, console, network) is still redacted and password-like inputs and textareas are shown as ***, but anything else on screen (a username or one-time code you typed, a visible token, contenteditable or canvas content) can reach the model and the provider. Pasted images, image files and MCP images stay withheld when secrets are registered. A project file cannot set this."),
            b("synt.browser.allow_unsandboxed", Execution, "Saved logins without the sandbox", false)
                .help("Off: browser_fill_secret and saved profiles refuse to run unless the agent's commands are sandboxed, because they could read the logins. On: they run anyway.")
                .edit(Edit::Confirm("commands outside the sandbox will be able to read your saved logins")),
            b("synt.browser.allow_with_mcp", Execution, "Saved logins with local MCP servers", false)
                .help("Off: saved logins and secrets are refused while a local (stdio) MCP server runs, because it is outside the sandbox. On: they are used anyway.")
                .edit(Edit::Confirm("local MCP servers will be able to read your saved logins")),
            Field::new("synt.browser.path", Execution, "Browser program", Program)
                .help("Absolute path of the Chrome, Chromium or Edge the agent starts. It receives your logins and runs outside the sandbox. Unset: the standard locations. SYNT_BROWSER_PATH in the environment wins.")
                .edit(Edit::Confirm("Synthesis will run this program and type your logins into it")),
            Field::new("synt.browser.secrets", Execution, "Browser logins", Editor)
                .help("Values the agent can have typed into the pages they are bound to; the file holds references only.")
                .edit(Edit::Confirm("decides what is typed into which pages")),
            Field::new("synt.browser.profiles", Execution, "Browser profiles", Editor)
                .help("Extra domains a saved login may browse.")
                .edit(Edit::Confirm("decides which domains a login may browse")),
            Field::new("synt.browser.approved", Execution, "Browser pre-approvals", Editor)
                .help("Logins used without a question.")
                .edit(Edit::Confirm("pre-approves logins for unattended runs")),
            Field::new("synt.pricing", Execution, "Model prices", Prices)
                .help("USD per million tokens, keyed by provider/model (or model). A model with no row uses the built-in price, if there is one.")
                .edit(Edit::Confirm("prices decide what the spend limits count")),
            Field::new("env", Execution, "Command environment", Editor).scope(Scope::Layered)
                .help("Variables for Bash, hooks and verification. Secret-shaped names are refused.")
                .edit(Edit::Confirm("these variables reach every command the agent and your hooks run")),
            // ---- GUARDS
            Field::new("permissions.defaultMode", Guards, "Default permission mode", Enum(&["default", "acceptEdits", "plan", "dontAsk"]))
                .def(json!("default")).scope(Scope::Tighten)
                .help("Mode a session starts in. auto and bypassPermissions are never set from settings.")
                .edit(Edit::Confirm("a mode other than default changes what runs without asking")),
            Field::new("permissions.blockReadsOutsideWorkingDirectories", Guards, "Block reads outside the workspace", Bool)
                .scope(Scope::UserManaged)
                .def(json!(false)).help("Refuse file reads outside the working directories.")
                .edit(Edit::Confirm("turning this off lets the agent read outside the workspace")),
            Field::new("permissions.allow", Guards, "Allow rules", List(ListItem::Rule { allow: true })).scope(Scope::Layered)
                .help("Tool calls that run without asking, as Tool(pattern). A deny rule always wins.")
                .edit(Edit::Confirm("calls matching this rule will run without asking you")),
            Field::new("permissions.deny", Guards, "Deny rules", List(ListItem::Rule { allow: false })).scope(Scope::Tighten)
                .help("Tool calls that never run, as Tool(pattern). Managed deny rules cannot be removed or overridden.")
                .removing("calls this rule blocked will be able to run"),
            Field::new("permissions.ask", Guards, "Ask rules", List(ListItem::Rule { allow: false })).scope(Scope::Tighten)
                .help("Tool calls that always ask you first, even when an allow rule or the mode would let them run.")
                .removing("calls this rule asked about may run without asking"),
            Field::new("permissions.additionalDirectories", Guards, "Additional directories", List(ListItem::Directory)).scope(Scope::Layered)
                .help("Folders outside the workspace the agent may work in.")
                .edit(Edit::Confirm("the agent will be able to read, and with permission change, files in this folder")),
            Field::new("autoMode.environment", Guards, "Auto mode: environment", List(ListItem::Text)).scope(Scope::UserManaged)
                .help("What the classifier is told about your environment (trusted repositories, hosts). An entry can make it approve more. With no entry of yours the built-in list is used; $defaults stands for that list, and a list without it replaces it.")
                .edit(Edit::Confirm(AUTO_CONFIRM))
                .removing(AUTO_CONFIRM),
            Field::new("autoMode.allow", Guards, "Auto mode: allow", List(ListItem::Text)).scope(Scope::UserManaged)
                .help("Exceptions the classifier lets through without asking. With no entry of yours the built-in list is used; $defaults stands for that list, and a list without it replaces it.")
                .edit(Edit::Confirm(AUTO_CONFIRM))
                .removing(AUTO_CONFIRM),
            Field::new("autoMode.soft_deny", Guards, "Auto mode: block unless you asked", List(ListItem::Text)).scope(Scope::UserManaged)
                .help("Actions blocked unless your message asks for exactly that action. With no entry of yours the built-in list is used; $defaults stands for that list, and a list without it replaces it.")
                .edit(Edit::Confirm(AUTO_CONFIRM))
                .removing(AUTO_CONFIRM),
            Field::new("autoMode.hard_deny", Guards, "Auto mode: always block", List(ListItem::Text)).scope(Scope::UserManaged)
                .help("Actions blocked whatever you say. With no entry of yours the built-in list is used; $defaults stands for that list, and a list without it replaces it.")
                .edit(Edit::Confirm(AUTO_CONFIRM))
                .removing(AUTO_CONFIRM),
            Field::new("autoMode.classifyAllShell", Guards, "Auto mode: classify every command", Bool).def(json!(false))
                .scope(Scope::UserManaged)
                .help("On: in auto mode every shell allow rule is suspended and the classifier judges the command.")
                .edit(Edit::Confirm(AUTO_CONFIRM)),
            Field::new("autoMode.useAutoModeDuringPlan", Guards, "Auto mode: also in plan mode", Bool).def(json!(true))
                .scope(Scope::UserManaged)
                .help("Plan mode lets the classifier approve commands and outside reads without asking.")
                .edit(Edit::Confirm(AUTO_CONFIRM)),
            Field::new("autoMode.model", Guards, "Auto mode: classifier model", Text).scope(Scope::UserManaged)
                .help("provider/model that judges actions in auto mode. Unset: the small model.")
                .edit(Edit::Confirm(AUTO_CONFIRM)),
            // ---- HOOKS
            Field::new("hooks", Hooks, "Hooks", Editor).scope(Scope::Layered)
                .help("Commands run on agent events, with your rights. Hooks of every file run; a trusted project adds its own.")
                .edit(Edit::Confirm("hooks are commands run with your privileges")),
            Field::new("disableAllHooks", Hooks, "Disable all hooks", Bool).def(json!(false)).scope(Scope::Layered)
                .help("Run no hooks at all.")
                .edit(Edit::Confirm("this also switches off hooks you rely on as safeguards")),
            // ---- MCP
            Field::new("synt.mcp.toolSearch", Mcp, "MCP tool search", Enum(&["auto", "on", "off"]))
                .def(json!("auto")).help("auto: defer MCP tool schemas behind ToolSearch once they take 10% of the context. on: always. off: send all."),
            Field::new("synt.mcp.env_passthrough", Mcp, "Env passthrough to MCP servers", List(ListItem::EnvName))
                .help("Names of your environment variables that `${NAME}` in your own servers may read, secrets included.")
                .edit(Edit::Confirm("your MCP servers will be able to read this variable, secret or not")),
            Field::new("synt.mcp.servers", Mcp, "Per-server settings", ReadOnly)
                .shown("read and write tool lists are edited in each server's editor below"),
            Field::new("enabledMcpjsonServers", Mcp, "Approved project MCP servers", List(ListItem::Approval)).scope(Scope::UserManaged)
                .help("Project servers you approved, each as NAME@HASH of the exact definition: any change of it needs a new approval. Approve from the list of project servers below.")
                .edit(Edit::Confirm("this lets a project start this program or connect to this address")),
            Field::new("enableAllProjectMcpServers", Mcp, "Approve all project MCP servers", Bool).scope(Scope::Layered)
                .shown("Synthesis does not honour it: project servers are approved one by one"),
            Field::new("disabledMcpjsonServers", Mcp, "Disabled MCP servers", List(ListItem::ServerName)).scope(Scope::Tighten)
                .removing("an approved project server of this name may start again")
                .help("Project servers that never start (beats every approval)."),
        ];
        // ---- WSL (Windows desktop only; user file only, a project file can never turn it on)
        f.push(
            b("synt.desktop.wsl.enabled", Execution, "Run the agent in WSL2", false)
                .scope(Scope::UserManaged)
                .help("Windows only. Runs the Linux engine inside WSL2 and works on Linux paths there. Engine settings and API keys live inside WSL (~/.synt there), not on Windows; use {file:} provider keys, because wsl.exe --exec does not load the shell profile. A managed settings file may set it and then wins (on forces WSL, off forbids it). This is NOT isolation: until the sandbox work lands, the agent can run Windows programs (interop) and write /mnt/c."),
        );
        f.push(
            Field::new("synt.desktop.wsl.distro", Execution, "WSL distro", Text)
                .scope(Scope::UserManaged)
                .help("Windows only. The distro to use; unset is WSL's default. WSL1 is refused. A managed settings file may set it and then wins."),
        );
        f.push(
            Field::new("synt.desktop.max_cost_usd", Execution, "WSL cost cap per task (USD)", Float { min: 0.01, max: 1_000_000.0 })
                .def(json!(10.0))
                .scope(Scope::UserManaged)
                .help("Windows only. The spend limit the desktop puts on each task of a WSL session (default 10). Needs a price for the model: built in for Anthropic and OpenAI models, else synt.pricing inside WSL. A managed settings file wins."),
        );
        f.push(
            b("synt.desktop.no_cost_cap", Execution, "WSL: no cost cap", false)
                .scope(Scope::UserManaged)
                .help("Windows only. Explicitly run WSL sessions without a spend limit (the cost cap above is then not passed). A managed settings file wins."),
        );
        // ---- OUTCOMES (opt-in; user and managed files only, a project file can never turn it on)
        f.push(
            b("synt.orchestrator.enabled", Execution, "Super Agent (orchestrator)", false)
                .scope(Scope::UserManaged)
                .help("Experimental. Uses the stub planner; workers run with your configured provider and cost tokens. Turning it on shows the integrity notice first, and the Super Agent tab then asks separately before it migrates the session store. A managed settings file wins.")
                .edit(Edit::Confirm("outcomes are opt-in: read the integrity notice before turning them on")),
        );
        f.push(
            b("synt.approvals.one_tap", Execution, "Super Agent: one-tap on low-risk answers", true)
                .scope(Scope::UserManaged)
                .help("A Needs you row rated low risk (T1) gets a button, and the A key, that sends the answer the orchestrator recommends. Higher tiers always need their card. A managed settings file wins."),
        );
        f.push(
            Field::new("synt.approvals.undo_seconds", Execution, "Super Agent: Undo window (seconds)", Int { min: 0, max: 30 })
                .def(json!(10))
                .scope(Scope::UserManaged)
                .help("An answer sent from Super Agent is held this long before it is applied, and Undo cancels it meanwhile (default 10, 0 = no hold and no Undo). A managed settings file wins."),
        );
        f.push(
            Field::new("synt.orchestrator.max_turns", Execution, "Super Agent: turns per attempt", Int { min: 1, max: 200 })
                .def(json!(50))
                .scope(Scope::UserManaged)
                .help("A turn is one call to the model provider. A Super Agent attempt stops when it uses this many (default 50, at most 200; never unlimited). Read-only attempts are capped at 80. A managed settings file wins."),
        );
        f.push(
            Field::new("synt.orchestrator.max_tokens", Execution, "Super Agent: tokens per attempt", Int { min: 1, max: 20_000_000 })
                .def(json!(2_000_000))
                .scope(Scope::UserManaged)
                .help("Total tokens (input, output and cache) one Super Agent attempt may use, from the provider's own counts (default 2,000,000, at most 20,000,000; never unlimited). A managed settings file wins."),
        );
        // ---- PEERS (user file only; off by default)
        {
            let key = |k: &str| format!("synt.peers.{k}");
            let flag = |k: &str, l: &str, d: bool, help: &str, ask: &'static str| {
                Field::new(key(k), SubAgents, l, Bool)
                    .def(json!(d))
                    .help(help)
                    .edit(Edit::Confirm(ask))
            };
            let int = |k: &str, l: &str, d: u64, max: u64, help: &str| {
                Field::new(key(k), SubAgents, l, Int { min: 0, max })
                    .def(json!(d))
                    .help(help)
                    .edit(Edit::Confirm("this changes how far other sessions can go"))
            };
            let list = |k: &str, l: &str, item: ListItem, help: &str| {
                Field::new(key(k), SubAgents, l, List(item)).help(help)
            };
            f.extend([
                flag("enabled", "Peer sessions", false, "Sessions of yours on this computer may message each other.", "other sessions of yours will be able to ask this one"),
                flag("initiate", "May ask other sessions", true, "Off: contacting a peer asks you first.", "the agent may contact other sessions"),
                flag("answer", "Answers other sessions", true, "A read-only responder answers allowed peers.", "allowed peers will get answers about this session"),
                flag("confirm_replies", "Ask before each reply", false, "You see a reply before it is sent.", "this changes whether you see replies before they are sent"),
                flag("resume_offline", "Answer for closed sessions", false, "A closed session may be resumed to answer.", "closed sessions may be started to answer, which costs tokens"),
                list("allow", "Allowed peers", ListItem::Command, "ws:<label>, sess:<name>, repo:<key> or workspace:<path>*. With no list: this workspace and its repository.")
                    .edit(Edit::Confirm("peers matching this rule will be able to ask your sessions and be asked")),
                list("deny", "Denied peers", ListItem::Command, "Beats the allowed list.")
                    .removing("a peer this rule blocked may be allowed again"),
                int("max_hops", "Longest chain of questions", 2, 16, "Sessions a question may pass through."),
                Field::new(key("max_cost_usd"), SubAgents, "Cost cap of answering (USD)", Float { min: 0.0, max: 1_000_000.0 })
                    .def(json!(1.0))
                    .help("Most one session spends answering peers.")
                    .edit(Edit::Confirm("this changes what peers may cost you")),
                int("max_rounds", "Rounds per thread", 6, 1000, "Messages before a thread closes."),
                int("thread_idle_min", "Close idle threads after (min)", 30, 100_000, "Idle minutes before a thread closes."),
                int("max_threads", "Open threads", 4, 1000, "Threads open at once."),
                int("notify_wait_max_s", "Longest wait for a task result (s)", 3600, 604_800, "How long a subscription to a peer's task end waits."),
                flag("accept_notify", "Share task results", false, "Hands your task result (final text, changed files) to an allowed peer that asked for it.", "allowed peers will receive your task results"),
                flag("accept_delegation", "Accept delegated work", false, "Allowed delegators may ask this session to DO work.", "other sessions will be able to make this one work for them"),
                list("delegation_allow", "Who may delegate", ListItem::Command, "Of the allowed peers, those who may ask for work (empty: nobody). A bare sess: rule is ignored.")
                    .edit(Edit::Confirm("sessions matching this rule will be able to make this one do work")),
                int("delegation_max_hops", "Longest delegation chain", 2, 16, "2: A to B and one further hop."),
                int("delegation_max_tool_calls", "Tool calls per delegated task", 40, 100_000, "Limit of one delegated task."),
                int("delegation_wall_s", "Time per delegated task (s)", 900, 604_800, "Limit of one delegated task."),
                list("share_commands", "Commands whose output peers see", ListItem::Command, "Bash commands responders may show the output of.")
                    .edit(Edit::Confirm("the output of this command will be shown to other sessions")),
            ]);
        }
        // ---- CONDUCTOR (user and managed files only)
        f.extend([
            Field::new("synt.conductor.model", Execution, "Conductor model", Text)
                .help("provider/model that steers your sessions. Unset: your default model.")
                .edit(Edit::Confirm("this model reads your sessions and proposes actions")),
            Field::new("synt.conductor.max_cost_usd", Execution, "Conductor cost cap per task (USD)", Float { min: 0.01, max: 1_000_000.0 })
                .help("Unset: no cap in money (the turn limit still applies)."),
            Field::new("synt.conductor.session_max_cost_usd", Execution, "Conductor cost cap per session (USD)", Float { min: 0.01, max: 1_000_000.0 })
                .help("Unset: no cap in money."),
            Field::new("synt.conductor.max_sessions", Execution, "Conductor: sessions at once", Int { min: 1, max: 20 })
                .def(json!(6))
                .help("Most sessions the conductor works with."),
            Field::new("synt.conductor.confirm", Execution, "Conductor: actions that may skip the card", Choices(&["send_message", "interrupt", "create_session"]))
                .def(json!("all"))
                .help("None chosen: every action waits for your click. Messages to a worker and closing a session always do.")
                .edit(Edit::Confirm("chosen actions are marked as eligible to run without your click")),
        ].map(|x| x.scope(Scope::UserManaged)));
        // ---- ORCHESTRATOR limits (user and managed files only)
        {
            let key = |k: &str| format!("synt.orchestrator.{k}");
            let int = |k: &str, l: &str, d: Option<u64>, max: u64, help: &str| {
                let x = Field::new(key(k), Execution, l, Int { min: 1, max }).help(help);
                match d {
                    Some(d) => x.def(json!(d)),
                    None => x,
                }
            };
            let usd = |k: &str, l: &str, max: f64, help: &str| {
                Field::new(key(k), Execution, l, Float { min: 0.01, max }).help(help)
            };
            f.extend(
                [
                    int(
                        "max_parallel_workers",
                        "Super Agent: parallel workers",
                        Some(2),
                        16,
                        "Workers at once.",
                    ),
                    int(
                        "max_attempts_per_work_item",
                        "Super Agent: attempts per work item",
                        Some(3),
                        10,
                        "The first one included.",
                    ),
                    usd(
                        "max_cost_usd",
                        "Super Agent: cost cap per outcome (USD)",
                        1_000_000.0,
                        "Unset: you name it in each contract.",
                    ),
                    usd(
                        "attempt.max_cost_usd",
                        "Super Agent: cost cap per attempt (USD)",
                        1_000_000.0,
                        "Unset: no cap of its own.",
                    ),
                    int(
                        "attempt.max_wall_secs",
                        "Super Agent: time per attempt (s)",
                        None,
                        604_800,
                        "Unset: no cap of its own.",
                    ),
                    int(
                        "worktree_retention_days",
                        "Super Agent: keep worktrees (days)",
                        Some(7),
                        3650,
                        "Days a finished worktree is kept.",
                    ),
                    int(
                        "decision_expiry_hours",
                        "Super Agent: decisions expire (hours)",
                        Some(24),
                        720,
                        "An unanswered decision expires.",
                    ),
                    int(
                        "idle_exit_minutes",
                        "Super Agent: stop when idle (min)",
                        Some(10),
                        1440,
                        "The owner process exits after this.",
                    ),
                    Field::new(
                        key("planner.mode"),
                        Execution,
                        "Super Agent: planner",
                        Enum(&["stub", "model"]),
                    )
                    .def(json!("stub"))
                    .help("stub: a fixed plan. model: a model proposes a plan and you approve it.")
                    .edit(Edit::Confirm(
                        "a model planner reads your repository and costs tokens",
                    )),
                    Field::new(
                        key("planner.model"),
                        Execution,
                        "Super Agent: planner model",
                        Text,
                    )
                    .help("Unset: your default model.")
                    .edit(Edit::Confirm("this model reads your repository to plan")),
                    usd(
                        "planner.max_cost_usd",
                        "Super Agent: planning cost cap (USD)",
                        10.0,
                        "Most one planning run may cost, at most 10.",
                    )
                    .def(json!(1.0)),
                    int(
                        "planner.max_items",
                        "Super Agent: items per plan",
                        Some(16),
                        256,
                        "Longest plan.",
                    ),
                ]
                .map(|x| x.scope(Scope::UserManaged)),
            );
        }
        // ---- NOTIFICATIONS (user and managed files; a managed block replaces yours as a whole)
        for (k, l) in [
            ("kind", "Notification kind"),
            ("command", "Notification command"),
            ("timeout_secs", "Notification timeout (s)"),
            ("network", "Notification command may use the network"),
            ("include_text", "Send the stop reason text"),
        ] {
            f.push(
                Field::new(format!("synt.notify.{k}"), Execution, l, Editor)
                    .scope(Scope::UserManaged)
                    .help("Notifications of unattended runs.")
                    .edit(Edit::Confirm(
                        "this decides what unattended runs start and tell",
                    )),
            );
        }
        // ---- WORKTREE
        f.push(
            Field::new("synt.worktree.gitPath", Execution, "Git program for worktrees", Program)
                .scope(Scope::UserManaged)
                .help("Absolute path of the git the worktree code runs, outside the sandbox. Unset: the git on PATH. Not a file of the workspace.")
                .edit(Edit::Confirm("Synthesis will run this program with your rights")),
        );
        f.push(
            b("synt.worktree.submodules", Execution, "Check out submodules in worktrees", false)
                .scope(Scope::UserManaged)
                .help("Runs git submodule update in a new worktree (https and ssh URLs only). The URLs come from the repository's .gitmodules.")
                .edit(Edit::Confirm("this fetches from addresses the repository chose")),
        );
        // ---- APPEARANCE
        f.push(
            Field::new(
                "synt.tui.opacity",
                Appearance,
                "Window opacity",
                Percent {
                    min: u64::from(synthesis_settings::UI_OPACITY_MIN),
                    max: 100,
                },
            )
            .def(json!(100))
            .live()
            .help("How solid the window's backgrounds are, the title bar included. Text always stays opaque; below 30 % the window is too faint to read."),
        );
        f.push(
            b("synt.tui.blur", Appearance, "Background blur", false)
                .live()
                .help("Blur what is behind the window. It shows only when opacity is under 100 %."),
        );
        f.push(
            Field::new(
                "synt.desktop.material",
                Appearance,
                "Super Agent material",
                Enum(&["opaque", "glass"]),
            )
            .def(json!("opaque"))
            .help("Opaque is the default. Glass (translucent rail, title bar and sidebar over the blurred desktop) needs macOS 27 or later and is off when the system asks for reduced transparency. Read when the app starts. The TUI and Settings views never change."),
        );
        f.push(
            Field::new("synt.desktop.sessions.warn_at", Interface, "Warn at this many open sessions", Int { min: 1, max: 1000 })
                .def(json!(6))
                .help("Starting a new session when this many are already open shows a notice (each keeps an engine running). Sessions are never limited. Read when a session is started."),
        );
        f.push(
            Field::new(
                "synt.tui.logo",
                Interface,
                "Welcome logo",
                Enum(&["art", "off"]),
            )
            .def(json!("art"))
            .live()
            .help("The braille symbol on the welcome screen."),
        );
        // ---- INTERFACE
        for (k, l, d, h) in [
            (
                "show_thinking",
                "Show thinking",
                true,
                "Draw the model's thinking.",
            ),
            (
                "verbose",
                "Verbose rows",
                false,
                "Also draw internal rows (memory, mode, permission, sub-agent bookkeeping).",
            ),
            (
                "diffs_expanded",
                "Expand diffs",
                false,
                "Long tool output, code and diffs start expanded.",
            ),
            (
                "queue_indicators",
                "Queue indicators",
                true,
                "The `queued:` lines above the prompt.",
            ),
            (
                "motion",
                "Motion",
                true,
                "Spinners and animations; off draws them still.",
            ),
            (
                "mouse_capture",
                "Mouse capture",
                true,
                "Click, drag-select and wheel; off leaves the terminal's own selection.",
            ),
            (
                "copy_on_select",
                "Copy on select",
                true,
                "Drag-select copies when the button is released.",
            ),
        ] {
            f.push(b(&format!("synt.tui.{k}"), Interface, l, d).live().help(h));
        }
        for (k, l) in UI_PANELS {
            f.push(
                b(&format!("synt.tui.panels.{k}"), Interface, l, true)
                    .live()
                    .help("Show this panel of the dash."),
            );
        }
        for (k, l, d, h) in [
            (
                "focus_mode",
                "Focus mode",
                false,
                "Hide every panel except the chat and its sub-agent view. The panel switches above keep their values and apply again when this is off.",
            ),
            (
                "header",
                "Show header",
                true,
                "The title strip with the session, model and health chips. Off: the chat reclaims its height.",
            ),
            (
                "footer",
                "Show footer",
                true,
                "The key-hint bar at the bottom. Off: the chat reclaims its height; the permission mode stays under the input.",
            ),
        ] {
            f.push(b(&format!("synt.tui.{k}"), Interface, l, d).live().help(h));
        }
        for x in &mut f {
            x.group = group_of(&x.key, x.section);
            // every limit of the Super Agent and the conductor decides what runs and is spent
            if x.edit == Edit::Yes
                && ["synt.orchestrator.", "synt.conductor."]
                    .iter()
                    .any(|p| x.key.starts_with(p))
            {
                x.edit = Edit::Confirm("this changes how much the Super Agent may run and spend");
            }
        }
        SettingsSchema { fields: f }
    }

    pub fn field(&self, key: &str) -> Option<&Field> {
        self.fields.iter().find(|f| f.key == key)
    }

    pub fn section(&self, s: Section) -> impl Iterator<Item = &Field> {
        self.fields.iter().filter(move |f| f.section == s)
    }
}

/// The card heading a key is shown under inside its tab. Every key has one (a test walks the schema).
pub fn group_of(key: &str, section: Section) -> &'static str {
    use Section::*;
    match section {
        Appearance => "Window",
        Interface
            if key.starts_with("synt.tui.panels.")
                || ["focus_mode", "header", "footer"]
                    .iter()
                    .any(|k| key == format!("synt.tui.{k}")) =>
        {
            "Panels"
        }
        Interface
            if ["motion", "mouse_capture", "copy_on_select"]
                .iter()
                .any(|k| key.ends_with(k)) =>
        {
            "Behaviour"
        }
        Interface => "Chat",
        Memory if key.starts_with("synt.images.") => "Images",
        Memory => "Memory",
        Execution
            if key.starts_with("synt.budget.")
                || key == "synt.desktop.max_cost_usd"
                || key == "synt.desktop.no_cost_cap" =>
        {
            "Limits"
        }
        Execution if key.starts_with("synt.verification.") => "Verification",
        Execution if key.starts_with("synt.notify.") => "Notifications",
        Execution if key.starts_with("synt.conductor.") => "Conductor",
        Execution
            if key.starts_with("synt.orchestrator.") || key.starts_with("synt.approvals.") =>
        {
            "Super Agent"
        }
        Execution if key.starts_with("synt.worktree.") => "Worktree",
        Execution
            if key.starts_with("synt.context.")
                || key.starts_with("synt.modelInfo.")
                || key == "synt.pricing" =>
        {
            "Models and context"
        }
        Execution
            if key.starts_with("synt.shell.")
                || key.starts_with("synt.sandbox.")
                || key.starts_with("synt.secrets.")
                || key == "env" =>
        {
            "Shell and environment"
        }
        Execution if key.starts_with("synt.browser.") => "Browser",
        Execution if key.starts_with("synt.desktop.wsl.") => "WSL",
        Execution => "Compatibility",
        Guards if key.starts_with("autoMode.") => "Auto mode",
        Guards => "Permissions",
        Hooks => "Hooks",
        Mcp if key == "synt.mcp.toolSearch" => "Tool search",
        Mcp => "Servers",
        SubAgents if key.contains("delegation") => "Delegation",
        SubAgents => "Peers",
        UserPrompt | Skills | Providers => "General",
    }
}

/// Checks `v` against the kind (the loaders' own validators run on top, see `store`). The message
/// does not name the key; the caller does.
pub fn validate_kind(kind: Kind, v: &Value) -> Result<(), String> {
    match kind {
        Kind::Bool if v.is_boolean() => Ok(()),
        Kind::Bool => Err("must be true or false".into()),
        Kind::Enum(opts) => match v.as_str() {
            Some(s) if opts.contains(&s) => Ok(()),
            _ => Err(format!("must be one of {}", opts.join(", "))),
        },
        Kind::Int { min, max } => match v.as_u64() {
            Some(n) if (min..=max).contains(&n) => Ok(()),
            _ => Err(format!("must be a whole number from {min} to {max}")),
        },
        Kind::Percent { min, max } => match v.as_u64() {
            Some(n) if (min..=max).contains(&n) => Ok(()),
            _ => Err(format!("must be a whole number from {min} to {max}")),
        },
        Kind::Float { min, max } => match v.as_f64() {
            Some(n) if n.is_finite() && n >= min && n <= max => Ok(()),
            _ => Err(format!("must be a number from {min} to {max}")),
        },
        Kind::List(item) => {
            let ok = v.as_array().is_some_and(|a| {
                a.iter().all(|x| {
                    x.as_str().is_some_and(|s| match item {
                        ListItem::Text => {
                            !s.is_empty() && s.chars().count() <= 1024 && !s.contains('\0')
                        }
                        ListItem::ServerName => synthesis_mcp::valid_server_name(s),
                        // the two below say why in `validate_item`
                        ListItem::Rule { .. }
                        | ListItem::Directory
                        | ListItem::EnvName
                        | ListItem::Command
                        | ListItem::Approval => validate_item(item, s).is_ok(),
                    })
                })
            });
            if ok {
                Ok(())
            } else {
                Err("must be a list of valid strings".into())
            }
        }
        Kind::Text => match v.as_str() {
            Some(s)
                if !s.is_empty()
                    && s.chars().count() <= 255
                    && !s.starts_with('-')
                    && !s.chars().any(char::is_control) =>
            {
                Ok(())
            }
            _ => Err("must be a name of up to 255 characters, not starting with `-`".into()),
        },
        Kind::ReadOnly => Err("is read-only".into()),
        Kind::Editor => Err("is changed in its own editor".into()),
        Kind::Choices(opts) => {
            let auto = || {
                let o = v.as_object().filter(|o| o.len() == 1)?;
                let a = o.get("auto")?.as_array()?;
                a.iter()
                    .all(|x| x.as_str().is_some_and(|x| opts.contains(&x)))
                    .then_some(!a.is_empty())
            };
            if v == "all" || auto() == Some(true) {
                Ok(())
            } else {
                Err(format!(
                    "must be \"all\" or {{\"auto\": [some of {}]}}",
                    opts.join(", ")
                ))
            }
        }
        Kind::Program => match v.as_str() {
            Some(s)
                if std::path::Path::new(s).is_absolute() && std::path::Path::new(s).is_file() =>
            {
                Ok(())
            }
            _ => Err("not an existing program file given by its absolute path".into()),
        },
        Kind::Prices => validate_prices(v),
    }
}

/// Checks one entry a person adds to a list, with the reason a rule or folder is refused.
pub(crate) fn validate_item(item: ListItem, s: &str) -> Result<(), String> {
    // what is saved is what the confirmation showed: nothing invisible or reordering
    if matches!(
        item,
        ListItem::Rule { .. } | ListItem::Directory | ListItem::Command
    ) && (s.chars().any(char::is_control) || synthesis_harness::sanitize_for_display(s) != s)
    {
        return Err("it has invisible or control characters".into());
    }
    match item {
        ListItem::Command => {
            let ok = !s.trim().is_empty() && s.len() <= 4096;
            ok.then_some(())
                .ok_or_else(|| "a line of up to 4096 bytes".into())
        }
        ListItem::EnvName => {
            let mut c = s.chars();
            let ok = s.len() <= 200
                && c.next()
                    .is_some_and(|f| f.is_ascii_alphabetic() || f == '_')
                && c.all(|x| x.is_ascii_alphanumeric() || x == '_');
            ok.then_some(())
                .ok_or_else(|| "not the name of an environment variable".into())
        }
        ListItem::Approval => s
            .split_once('@')
            .filter(|(n, h)| {
                synthesis_mcp::valid_server_name(n)
                    && (24..=64).contains(&h.len())
                    && h.bytes().all(|b| b.is_ascii_hexdigit())
            })
            .map(drop)
            .ok_or_else(|| "an approval is NAME@HASH of one exact definition".into()),
        ListItem::Rule { allow } => {
            synthesis_permissions::Permissions::check_rule(s, allow).map_err(String::from)
        }
        ListItem::Directory => {
            let p = std::path::Path::new(s);
            if p.is_absolute() && p.is_dir() {
                Ok(())
            } else {
                Err("not an existing folder given by its absolute path".into())
            }
        }
        _ => validate_kind(Kind::List(item), &json!([s])),
    }
}

/// Applies a change of one price row, `{"model": name, "row": null | {field: value | null}}`, to
/// `table`: a `null` row removes it, a `null` field removes that field, and the fields not named
/// (the long-context ones written by hand) stay.
pub fn merge_price(table: &mut serde_json::Map<String, Value>, change: &Value) {
    let model = change["model"].as_str().unwrap_or_default();
    let Some(fields) = change["row"].as_object() else {
        table.shift_remove(model);
        return;
    };
    let mut row = table
        .get(model)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    for (k, v) in fields {
        if v.is_null() {
            row.shift_remove(k);
        } else {
            row.insert(k.clone(), v.clone());
        }
    }
    table.insert(model.into(), Value::Object(row));
}

/// The rows the engine can use: it ignores a row with a wrong number, so none is written.
fn validate_prices(v: &Value) -> Result<(), String> {
    let rows = v.as_object().ok_or("must be a table of prices by model")?;
    for (model, row) in rows {
        let named = !model.is_empty() && model.len() <= 200 && !model.chars().any(char::is_control);
        let row = row
            .as_object()
            .filter(|_| named)
            .ok_or("every row needs a model name and its prices")?;
        let number = |k: &str, min: f64| match row.get(k) {
            None => Ok(false),
            Some(x) => match x.as_f64().filter(|n| n.is_finite() && *n >= min) {
                Some(_) => Ok(true),
                None => Err(format!("{model}: {k} must be a number of at least {min}")),
            },
        };
        for k in ["input_per_mtok", "output_per_mtok"] {
            if !number(k, 0.0)? {
                return Err(format!("{model}: {k} is required"));
            }
        }
        for k in ["cache_read_per_mtok", "cache_write_per_mtok"] {
            number(k, 0.0)?;
        }
        for k in ["long_input_mult", "long_output_mult"] {
            number(k, 1.0)?;
        }
        if row
            .get("long_above_tokens")
            .is_some_and(|t| t.as_u64().is_none())
        {
            return Err(format!("{model}: long_above_tokens must be a whole number"));
        }
    }
    Ok(())
}
