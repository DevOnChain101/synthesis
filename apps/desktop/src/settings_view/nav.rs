//! The sections of the left list (docs/specs/settings-ui.md 4.1) and which keys and editors each
//! one holds. Sections whose editors are not built yet (notifications) are not listed.

use synthesis_settings_ui::Section;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Nav {
    Models,
    Permissions,
    Sandbox,
    Hooks,
    Mcp,
    Memory,
    Execution,
    Browser,
    SuperAgent,
    Sessions,
    Interface,
    Appearance,
    Instructions,
    Advanced,
}

/// The list, in order.
pub(super) const NAV: [Nav; 14] = [
    Nav::Models,
    Nav::Permissions,
    Nav::Sandbox,
    Nav::Hooks,
    Nav::Mcp,
    Nav::Memory,
    Nav::Execution,
    Nav::Browser,
    Nav::SuperAgent,
    Nav::Sessions,
    Nav::Interface,
    Nav::Appearance,
    Nav::Instructions,
    Nav::Advanced,
];

impl Nav {
    pub fn label(self) -> &'static str {
        match self {
            Nav::Models => "Models & providers",
            Nav::Permissions => "Permissions",
            Nav::Sandbox => "Sandbox & network",
            Nav::Hooks => "Hooks",
            Nav::Mcp => "MCP",
            Nav::Memory => "Memory",
            Nav::Execution => "Execution",
            Nav::Browser => "Browser",
            Nav::SuperAgent => "Super Agent",
            Nav::Sessions => "Sessions & peers",
            Nav::Interface => "Interface",
            Nav::Appearance => "Appearance",
            Nav::Instructions => "Instructions & skills",
            Nav::Advanced => "Advanced",
        }
    }

    /// Where the row of a schema key is shown.
    pub fn of(key: &str, section: Section) -> Nav {
        let is = |p: &str| key.starts_with(p);
        if is("synt.modelInfo.") || key == "synt.pricing" {
            Nav::Models
        } else if is("synt.sandbox.") || key == "synt.secrets.deny" || key == "env" {
            Nav::Sandbox
        } else if is("synt.browser.") {
            Nav::Browser
        } else if is("synt.orchestrator.") {
            Nav::SuperAgent
        } else if is("synt.desktop.sessions.") || key == "synt.peers" {
            Nav::Sessions
        } else if is("synt.desktop.wsl.")
            || key == "synt.desktop.max_cost_usd"
            || key == "synt.desktop.no_cost_cap"
        {
            Nav::Advanced
        } else {
            match section {
                Section::Guards => Nav::Permissions,
                Section::Hooks => Nav::Hooks,
                Section::Mcp => Nav::Mcp,
                Section::Memory => Nav::Memory,
                Section::Interface => Nav::Interface,
                Section::Appearance => Nav::Appearance,
                Section::Providers => Nav::Models,
                Section::UserPrompt | Section::Skills | Section::SubAgents => Nav::Instructions,
                Section::Execution => Nav::Execution,
            }
        }
    }

    /// What a search finds the section's editors by (the rows of the schema are searched by their
    /// own key, label and help).
    fn keywords(self) -> &'static [&'static str] {
        match self {
            Nav::Models => &[
                "providers",
                "apikey api key",
                "authtoken",
                "baseurl base url",
                "headers",
                "authheader auth header",
                "anthropic openai",
                "import into secure storage",
                "default model",
                "smallmodel small model",
                "maxtokens max output tokens",
                "aliases alias",
                "profiles",
                "fallbackreprobeminutes fallback",
                "synt.pricing model prices",
            ],
            Nav::Permissions => &["trusted folders trust"],
            Nav::Mcp => &["mcpservers mcp servers"],
            Nav::Interface => &["panels"],
            Nav::Instructions => &["agents.md instructions", "skills", "sub-agents commands"],
            Nav::Advanced => &[
                "settings.json synt.json",
                "open file",
                "reveal folder",
                "doctor",
                "provider keys",
            ],
            _ => &[],
        }
    }

    /// Whether the search `q` (lower case) asks for the section's editors.
    pub fn finds(self, q: &str) -> bool {
        q.chars().count() >= 2 && self.keywords().iter().any(|k| k.contains(q))
    }
}
