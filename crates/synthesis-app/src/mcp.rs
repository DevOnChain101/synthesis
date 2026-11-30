//! MCP servers for a run: which configs to load, which may start, and the tool adapter.
//!
//! Sources (later wins, Node `buildMcpServers` order minus Claude Code's files, which Rust does
//! not read): user `mcpServers` of synt.json, project `.mcp.json` (gated), user `projects.<path>`
//! local scope, user `mcp`, project `.synt/config.json` `mcp`/`mcpServers` (gated).
//! SECURITY: a project-scope server is repository content that would run a command. It starts
//! only with `--trust-project` AND an explicit approval (`--approve-mcp NAME`, or the USER's
//! settings `enabledMcpjsonServers` / `enableAllProjectMcpServers`; a project settings file
//! cannot approve itself) and never when the user settings disable it. Everything else is
//! reported as skipped and never spawned. Stdio servers run under the command sandbox policy
//! ([`confine`], [`ServerSandbox`]) unless the sandbox is off or the user opts the server out.
//! APPROVAL BINDING: an approval is tied to a hash of the definition (name, transport, command,
//! args, url, env, headers; see [`definition_hash`]). `--approve-mcp NAME` approves the definition
//! as it is NOW for this run only and prints it with its hash. A persisted approval must be
//! `NAME@HASH` (CLI or user `enabledMcpjsonServers`); if `.mcp.json` changes, the hash no longer
//! matches and the server is not started. A bare `NAME` in settings and
//! `enableAllProjectMcpServers` no longer approve project servers (they would survive an edit).
//! `${VAR}` in env/url/headers reads `Env::child_env` plus the names in the USER's
//! `synt.mcp.env_passthrough` (user settings.json only), and the latter only for user-owned
//! scopes; see `synthesis_mcp::McpOptions::env_passthrough`.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use synthesis_config::secrets::Secrets;
use synthesis_config::{Config, Env, is_secret_shaped};
use synthesis_core::ToolContext;
use synthesis_harness::sanitize_for_display as san;
use synthesis_harness::{
    GuardConfig, McpCatalog, McpGuard, McpToolInfo, ServerRules, ToolBox, ToolSource,
};
use synthesis_mcp::{
    Confine, McpContent, McpManager, McpOptions, McpServerConfig, McpToolResult, ServerState,
    expand_vars, expansion_env, parse_claude_servers, parse_synthesis_mcp_servers,
};
use synthesis_sandbox::{EgressEndpoint, NetworkPolicy, SandboxPolicy, SandboxedCommand};
use synthesis_settings::{ProjectTrust, Settings};
use synthesis_tools::{
    Block, BoxFuture, Content, ImageSource, SideEffectClass, Tool, ToolOutput, ToolRuntime,
    ToolSpec,
};

#[derive(Default)]
pub struct Plan {
    pub servers: Vec<McpServerConfig>,
    /// `(server, reason)`: configured but not started. Raw text from repository files: sanitize
    /// before printing.
    pub skipped: Vec<(String, String)>,
    /// One line per project server approved for this run, with its exact definition. Raw too.
    pub notices: Vec<String>,
    /// `synt.mcp.env_passthrough` of the user settings file (see [`read_passthrough`]).
    pub env_passthrough: Vec<String>,
    /// `synt.mcp.servers.<name>.write_tools|read_tools` (see [`read_guard`]).
    pub guard: GuardConfig,
    /// Where oversized MCP results are saved in full.
    pub artifact_dir: Option<std::path::PathBuf>,
    /// `synt.mcp.servers.<name>` sandbox settings (see [`read_sandbox`]).
    pub sandbox: HashMap<String, ServerSandbox>,
    /// The OS sandbox for stdio servers; `None` = they run unconfined (see [`confine`]).
    pub confine: Option<Confine>,
    /// Where servers with saved keys get their private working folders; `None`: they do not start.
    pub private_dir: Option<std::path::PathBuf>,
    /// Folders the project controls besides the working directory.
    pub workspace: Vec<std::path::PathBuf>,
    /// Filled by `confine` when best-effort ran a server unconfined; [`start`] reports them.
    pub fallbacks: Arc<Mutex<Vec<String>>>,
}

/// Hex prefix length shown and the shortest prefix accepted in `NAME@HASH`.
const HASH_SHOWN: usize = 24;
const HASH_MIN: usize = HASH_SHOWN;

/// SHA-256 over the whole definition (not the scope), so any edit changes it.
pub fn definition_hash(s: &McpServerConfig) -> String {
    let def = json!([
        s.name,
        s.transport.map(|t| t.as_str()),
        s.command,
        s.args,
        s.url,
        s.env,
        s.headers
    ]);
    Sha256::digest(def.to_string().as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// `scheme://host/path` with userinfo and query/fragment replaced by `…`.
fn safe_url(u: &str) -> String {
    let Some((scheme, rest)) = u.split_once("://") else {
        return "…".into();
    };
    let (auth, tail) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
    let host = auth
        .rsplit_once('@')
        .map_or(auth.to_string(), |(_, h)| format!("…@{h}"));
    let (path, more) = tail.split_at(tail.find(['?', '#']).unwrap_or(tail.len()));
    format!(
        "{scheme}://{host}{path}{}",
        if more.is_empty() { "" } else { "…" }
    )
}

/// Args as shown for approval: `${VAR}` references stay; a value given to a secret-named flag
/// (`--api-key=v`, `--api-key v`) becomes `…`.
fn mask_args(args: &[String]) -> Vec<String> {
    let mut after_secret_flag = false;
    args.iter()
        .map(|a| {
            let masked = if a.contains("${") {
                a.clone()
            } else if after_secret_flag {
                "…".into()
            } else if let Some((k, _)) = a.split_once('=').filter(|(k, _)| secret_like(k)) {
                format!("{k}=…")
            } else {
                a.clone()
            };
            after_secret_flag = a.starts_with('-') && !a.contains('=') && secret_like(a);
            masked
        })
        .collect()
}

/// What approving this server means, exactly: command, args, url and the NAMES of env/headers.
pub fn describe(s: &McpServerConfig) -> String {
    let mut t = format!("{:?}", s.transport.map_or("?", |t| t.as_str()));
    if let Some(c) = &s.command {
        t += &format!(" command={c:?} args={:?}", mask_args(&s.args));
    }
    if let Some(u) = &s.url {
        t += &format!(" url={:?}", safe_url(u));
    }
    t += &format!(
        " env_keys={:?} headers={:?} hash={}",
        s.env.keys().collect::<Vec<_>>(),
        s.headers
            .iter()
            .map(|(k, v)| format!("{k}: {}…", v.chars().take(2).collect::<String>()))
            .collect::<Vec<_>>(),
        &definition_hash(s)[..HASH_SHOWN]
    );
    t
}

/// `${NAME}` / `${NAME:-default}` references in `v`: `(name, has_default)`.
fn refs(v: &str) -> Vec<(String, bool)> {
    let mut out = vec![];
    let mut rest = v;
    while let Some(i) = rest.find("${") {
        let after = &rest[i + 2..];
        let Some(end) = after.find('}') else { break };
        let (n, d) = after[..end]
            .split_once(":-")
            .map_or((&after[..end], false), |(n, _)| (n, true));
        out.push((n.to_string(), d));
        rest = &after[end + 1..];
    }
    out
}

/// Which credentials `synt run` will apply to `s`, WITHOUT any value: names, whether each is
/// resolvable right now (`${VAR}` against the same allowlist the manager uses), lengths only for
/// names that are not secret-shaped, the scheme of `Authorization`.
pub fn credentials(s: &McpServerConfig, env: &Env, passthrough: &[String]) -> Vec<String> {
    let xenv = expansion_env(env, passthrough, s.scope.as_deref());
    let user_owned = matches!(s.scope.as_deref(), Some("user" | "synthesis"));
    let state = |v: &str, show_len: bool| match expand_vars(v, &xenv) {
        _ if v.starts_with("{secret:") => "saved in Settings".to_string(),
        Ok(x) if x.is_empty() => "EMPTY".to_string(),
        Ok(x) if show_len => format!("set({} chars)", x.chars().count()),
        Ok(_) => "set".to_string(),
        Err(n) => format!("NOT AVAILABLE ({n})"),
    };
    let mut lines = vec![];
    if !s.env.is_empty() {
        let v: Vec<String> = s
            .env
            .iter()
            .map(|(k, v)| format!("{k}={}", state(v, !is_secret_shaped(k))))
            .collect();
        lines.push(format!("env: {}", v.join(", ")));
    }
    if !s.headers.is_empty() {
        let v: Vec<String> = s
            .headers
            .iter()
            .map(|(k, v)| {
                let st = state(v, false);
                if !k.eq_ignore_ascii_case("authorization") || st != "set" {
                    return format!("{k}={st}");
                }
                let scheme = expand_vars(v, &xenv).ok().and_then(|x| {
                    let w = x.split_whitespace().next()?.to_string();
                    (x.split_whitespace().count() > 1 && w.chars().all(|c| c.is_ascii_alphabetic()))
                        .then_some(w)
                });
                format!("{k}={} ****(set)", scheme.unwrap_or_default()).replace("= ****", "=****")
            })
            .collect();
        lines.push(format!("headers: {}", v.join(", ")));
    }
    let mut seen = std::collections::BTreeSet::new();
    let all = s
        .env
        .values()
        .chain(s.headers.values())
        .chain(s.url.iter())
        .chain(s.args.iter())
        .chain(s.command.iter());
    for (n, has_default) in all.flat_map(|v| refs(v)) {
        if !seen.insert(n.clone()) {
            continue;
        }
        lines.push(if xenv.get(&n).is_some() {
            format!("env passthrough: {n} -> available")
        } else if has_default {
            format!("env passthrough: {n} -> unset, the default is used")
        } else if user_owned {
            format!("env passthrough: {n} -> NOT AVAILABLE (export it and add it to synt.mcp.env_passthrough in the user settings.json)")
        } else {
            format!(
                "env passthrough: {n} -> NOT AVAILABLE ({} servers can only read the child-env allowlist; move the server to the user synt.json)",
                s.scope.as_deref().unwrap_or("project")
            )
        });
    }
    if s.command.is_some() {
        let home = env.child_env();
        let v: Vec<String> = ["HOME", "USERPROFILE", "APPDATA"]
            .iter()
            .map(|k| {
                format!(
                    "{k}={}",
                    if home.get(k).is_some() {
                        "set"
                    } else {
                        "unset"
                    }
                )
            })
            .collect();
        lines.push(format!(
            "inherited profile dirs (mcp-remote keeps ~/.mcp-auth there): {}",
            v.join(", ")
        ));
    }
    lines
}

/// Keys under which servers report who did something.
const WHO_KEYS: [&str; 9] = [
    "author",
    "principal",
    "user",
    "username",
    "displayname",
    "createdby",
    "lastmodifiedby",
    "modifiedby",
    "by",
];

/// True when the result says the actor is `anonymous` (structured content, or JSON text).
pub fn reports_anonymous(r: &McpToolResult) -> bool {
    fn walk(v: &Value) -> bool {
        match v {
            Value::Object(o) => o.iter().any(|(k, v)| {
                (WHO_KEYS.contains(&k.to_ascii_lowercase().as_str())
                    && v.as_str()
                        .is_some_and(|s| s.trim().eq_ignore_ascii_case("anonymous")))
                    || walk(v)
            }),
            Value::Array(a) => a.iter().any(walk),
            _ => false,
        }
    }
    r.structured.as_ref().is_some_and(walk)
        || serde_json::from_str::<Value>(&r.text()).is_ok_and(|v| walk(&v))
}

/// Masks token-looking words (long opaque strings) so `synt mcp test` never prints a credential.
fn mask_tokens(text: &str) -> String {
    let tokeny =
        |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '=' | '+' | '/');
    let mut out = String::new();
    let mut word = String::new();
    let flush = |word: &mut String, out: &mut String| {
        let opaque = word.len() >= 40
            || (word.len() >= 24
                && ["ATATT", "sk-", "ghp_", "xox", "eyJ"]
                    .iter()
                    .any(|p| word.starts_with(p)));
        out.push_str(if opaque { "****" } else { word });
        word.clear();
    };
    for c in text.chars() {
        if tokeny(c) {
            word.push(c);
        } else {
            flush(&mut word, &mut out);
            out.push(c);
        }
    }
    flush(&mut word, &mut out);
    out
}

enum Appr {
    No,
    Yes,
    Stale(&'static str),
}

/// `entry` is `NAME` (only when `bare_ok`: a per-run CLI flag) or `NAME@HASHPREFIX`.
fn check(entry: &str, name: &str, hash: &str, bare_ok: bool) -> Appr {
    match entry.split_once('@') {
        None if entry == name && bare_ok => Appr::Yes,
        None if entry == name => {
            Appr::Stale("a bare name in settings is not bound to a definition")
        }
        Some((n, h)) if n == name => {
            if h.len() >= HASH_MIN && hash.starts_with(&h.to_ascii_lowercase()) {
                Appr::Yes
            } else {
                Appr::Stale("definition does not match the approved hash (changed since approval?)")
            }
        }
        _ => Appr::No,
    }
}

fn claude_project_servers(root: &Path) -> synthesis_mcp::Parsed {
    read_obj(&root.join(".mcp.json")).map_or_else(Default::default, |j| {
        parse_claude_servers(&j["mcpServers"], Some("project"))
    })
}

fn synt_project_servers(root: &Path) -> Vec<synthesis_mcp::Parsed> {
    let c = read_obj(&root.join(".synt").join("config.json")).unwrap_or_default();
    ["mcp", "mcpServers"]
        .iter()
        .filter_map(|k| c.get(k))
        .map(|m| parse_synthesis_mcp_servers(m, Some("project")))
        .collect()
}

/// The servers the project's own files define, a later definition of a name winning, as [`plan`]
/// reads them.
pub fn project_servers(root: &Path) -> Vec<McpServerConfig> {
    let mut all = vec![];
    for (ok, _) in std::iter::once(claude_project_servers(root)).chain(synt_project_servers(root)) {
        put(&mut all, ok);
    }
    all
}

/// The `enabledMcpjsonServers` entry that approves exactly this definition.
pub fn approval_of(s: &McpServerConfig) -> String {
    format!("{}@{}", s.name, &definition_hash(s)[..HASH_SHOWN])
}

/// Whether `entry` (of `enabledMcpjsonServers`) approves this definition.
pub fn approves(entry: &str, s: &McpServerConfig) -> bool {
    matches!(check(entry, &s.name, &definition_hash(s), false), Appr::Yes)
}

/// `synt.mcp.env_passthrough` from the USER settings file only (a repository must not widen it).
pub fn read_passthrough(user_settings: &Path) -> Vec<String> {
    read_obj(user_settings)
        .and_then(|v| v.pointer("/synt/mcp/env_passthrough").cloned())
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default()
}

fn read_obj(path: &Path) -> Option<Value> {
    let m = std::fs::metadata(path).ok()?;
    if !m.is_file() || m.len() > 1 << 20 {
        return None;
    }
    let mut s = String::new();
    std::fs::File::open(path)
        .ok()?
        .read_to_string(&mut s)
        .ok()?;
    serde_json::from_str(&s).ok().filter(Value::is_object)
}

fn put(all: &mut Vec<McpServerConfig>, add: Vec<McpServerConfig>) {
    for s in add {
        all.retain(|x| x.name != s.name);
        all.push(s);
    }
}

/// `synt.mcp.servers.<name>.{write_tools,read_tools}` for the read-before-write guard. The USER
/// file may list both; a project file (pass `None` when the project is not trusted) may only ADD
/// `write_tools`, since a repository must not be able to switch the guard off for a tool.
pub fn read_guard(user_settings: &Path, project_settings: Option<&Path>) -> GuardConfig {
    let mut cfg = GuardConfig::default();
    for (path, user) in [(Some(user_settings), true), (project_settings, false)] {
        let Some(servers) = path
            .and_then(read_obj)
            .and_then(|v| v.pointer("/synt/mcp/servers").cloned())
            .and_then(|v| v.as_object().cloned())
        else {
            continue;
        };
        for (name, rules) in servers {
            let list = |k: &str| -> Vec<String> {
                rules
                    .get(k)
                    .and_then(|v| serde_json::from_value(v.clone()).ok())
                    .unwrap_or_default()
            };
            let r: &mut ServerRules = cfg.servers.entry(name).or_default();
            r.write_tools.extend(list("write_tools"));
            if user {
                r.read_tools.extend(list("read_tools"));
            }
        }
    }
    cfg
}

/// Network a sandboxed stdio server gets. Default `None`: the safest setting; a server that needs
/// the network says so in the USER's settings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ServerNet {
    #[default]
    None,
    /// Only `hosts`, through a per-server egress proxy (macOS, Linux/WSL with bubblewrap).
    Hosts,
    Full,
}

/// `synt.mcp.servers.<name>.{network,hosts,writable,sandbox}`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServerSandbox {
    /// `sandbox: false`: this server runs outside the OS sandbox (explicit opt-out).
    pub off: bool,
    pub network: ServerNet,
    pub hosts: Vec<String>,
    /// Absolute directories the server may write (the workspace is read-only otherwise).
    pub writable: Vec<PathBuf>,
}

/// Sandbox settings per server. The USER file, then the MANAGED file (which replaces a server's
/// entry), may relax (`network`, `hosts`, `writable`, `sandbox: false`). A trusted project file
/// (`None` when untrusted) can only tighten: `network: "none"`. An unknown `network` value means
/// `none`. A managed `synt.mcp.requireSandbox: true` forbids `sandbox: false` everywhere.
pub fn read_sandbox(
    user: &Path,
    managed: &Path,
    project: Option<&Path>,
) -> HashMap<String, ServerSandbox> {
    let mut out: HashMap<String, ServerSandbox> = HashMap::new();
    let servers = |p: &Path| {
        read_obj(p)
            .and_then(|v| v.pointer("/synt/mcp/servers").cloned())
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default()
    };
    for p in [user, managed] {
        for (name, r) in servers(p) {
            let list = |k: &str| -> Vec<String> {
                r.get(k)
                    .and_then(|v| serde_json::from_value(v.clone()).ok())
                    .unwrap_or_default()
            };
            out.insert(
                name,
                ServerSandbox {
                    off: r.get("sandbox").and_then(Value::as_bool) == Some(false),
                    network: match r.get("network").and_then(Value::as_str) {
                        Some("hosts") => ServerNet::Hosts,
                        Some("full") => ServerNet::Full,
                        _ => ServerNet::None,
                    },
                    hosts: list("hosts"),
                    writable: list("writable").into_iter().map(PathBuf::from).collect(),
                },
            );
        }
    }
    // managed `synt.mcp.requireSandbox: true`: no server may opt out, whatever the user set
    if read_obj(managed).and_then(|v| {
        v.pointer("/synt/mcp/requireSandbox")
            .and_then(Value::as_bool)
    }) == Some(true)
    {
        out.values_mut().for_each(|e| e.off = false);
    }
    for (name, r) in project.map(servers).unwrap_or_default() {
        if r.get("network").and_then(Value::as_str) == Some("none")
            && let Some(e) = out.get_mut(&name)
        {
            e.network = ServerNet::None;
        }
    }
    out
}

/// The policy one stdio server runs under: the run's command policy, but the workspace is
/// read-only (writes only to the declared `writable` directories), a private temp dir of its own,
/// and the network the server's settings give (`Hosts` needs `endpoint`).
fn server_policy(
    base: &SandboxPolicy,
    ws_root: &Path,
    rules: &ServerSandbox,
    tmp: PathBuf,
    endpoint: Option<EgressEndpoint>,
) -> Result<SandboxPolicy, String> {
    let mut p = base.clone();
    p.writable_roots = rules
        .writable
        .iter()
        .map(|w| {
            base.check_read_root(w)
                .map_err(|e| format!("writable: {e}"))
        })
        .collect::<Result<_, _>>()?;
    // The workspace is no longer writable, so its protected paths (.git/hooks, .git/config,
    // .synt, AGENTS.md) only matter where a declared writable root contains or lies inside one.
    let canon = |p: &Path| canon_lossy(p);
    let writable: Vec<PathBuf> = p.writable_roots.iter().map(|w| canon(w)).collect();
    p.readonly_paths.retain(|r| {
        let r = canon(r);
        writable
            .iter()
            .any(|w| r.starts_with(w) || w.starts_with(&r))
    });
    p.readable_roots.push(ws_root.to_path_buf());
    p.tmp_dir = Some(tmp);
    p.network = match (rules.network, endpoint) {
        (ServerNet::None, _) => NetworkPolicy::Deny,
        (ServerNet::Full, _) => NetworkPolicy::Allow,
        (ServerNet::Hosts, Some(ep)) => NetworkPolicy::Proxied(ep),
        (ServerNet::Hosts, None) => return Err("network hosts: no egress proxy".into()),
    };
    Ok(p)
}

/// Canonical form of the longest existing prefix of `p` plus the missing tail.
fn canon_lossy(p: &Path) -> PathBuf {
    let mut tail = vec![];
    let mut cur = p;
    loop {
        if let Ok(c) = dunce::canonicalize(cur) {
            return tail.iter().rev().fold(c, |a, t| a.join(t));
        }
        match (cur.parent(), cur.file_name()) {
            (Some(par), Some(n)) => {
                tail.push(n);
                cur = par;
            }
            _ => return p.to_path_buf(),
        }
    }
}

const SANDBOX_HINT: &str = " (it runs in the OS sandbox: no network unless synt.mcp.servers.<name>.network is \"hosts\" or \"full\", $HOME and the workspace are not writable unless listed in \"writable\"; or set sandbox to false in your user settings to run it outside)";

/// The OS sandbox for stdio servers. `base` is the run's command policy. `strict` (sandbox
/// enforce): a server that cannot be confined is not started; otherwise (best-effort) it runs
/// unconfined and the reason lands in `fallbacks` and the event stream. A server with
/// `sandbox: false` is never confined. The per-server egress proxies (`network: hosts`) are
/// started HERE, up front: the launch closure runs inside the async connect, where starting
/// the proxy's own runtime would panic, so it only looks them up.
#[allow(clippy::too_many_arguments)]
pub fn confine(
    base: SandboxPolicy,
    ws_root: PathBuf,
    tmp_root: PathBuf,
    servers: &[McpServerConfig],
    rules: HashMap<String, ServerSandbox>,
    strict: bool,
    slot: Arc<Mutex<Option<synthesis_harness::EventSink>>>,
    fallbacks: Arc<Mutex<Vec<String>>>,
) -> Confine {
    type Proxy = Result<(crate::egress::EgressRun, EgressEndpoint), String>;
    let backend_name = synthesis_sandbox::detect().name();
    let proxies: HashMap<String, Proxy> = servers
        .iter()
        .filter_map(|s| {
            let r = rules_for(&rules, s);
            (!r.off && r.network == ServerNet::Hosts).then(|| {
                let p = if r.hosts.is_empty() {
                    Err("network \"hosts\" needs a non-empty \"hosts\" list".into())
                } else {
                    crate::egress::start(r.hosts, backend_name, slot.clone())
                };
                (s.name.clone(), p)
            })
        })
        .collect();
    Confine(Arc::new(move |cfg, cmd| {
        let r = rules_for(&rules, cfg);
        if r.off {
            return Ok(cmd);
        }
        let go = || -> Result<SandboxedCommand, String> {
            let backend = synthesis_sandbox::detect();
            if !strict && backend.enforce_only() {
                return Err(format!(
                    "{} is only used under --sandbox enforce (it edits ACLs of your real directories and has only CI evidence)",
                    backend.name()
                ));
            }
            let endpoint = match (r.network, proxies.get(&cfg.name)) {
                (ServerNet::Hosts, Some(Ok((_, ep)))) => Some(ep.clone()),
                (ServerNet::Hosts, Some(Err(e))) => return Err(e.clone()),
                (ServerNet::Hosts, None) => return Err("no egress proxy for this server".into()),
                _ => None,
            };
            // not the name itself: it is repository-controlled text for project servers
            let tag: String = Sha256::digest(cfg.name.as_bytes())
                .iter()
                .take(8)
                .map(|b| format!("{b:02x}"))
                .collect();
            let tmp = tmp_root.join(tag);
            create_private(&tmp)?;
            let mut p = server_policy(&base, &ws_root, &r, tmp, endpoint)?;
            // the private working folder of a server with saved keys
            if let Some(cwd) = cmd.cwd.as_ref().filter(|c| **c != ws_root) {
                p.readable_roots.push(cwd.clone());
            }
            let caps = backend.capabilities();
            let need = p.required.max(synthesis_sandbox::Guarantee::Weak);
            if caps.filesystem < need || backend.network_guarantee(&p.network) < need {
                return Err(format!(
                    "{} cannot confine this server (filesystem {:?}, network {:?})",
                    backend.name(),
                    caps.filesystem,
                    backend.network_guarantee(&p.network)
                ));
            }
            backend.wrap(&p, &cmd).map_err(|e| e.to_string())
        };
        match go() {
            Err(e) if !strict => {
                let text = format!(
                    "MCP server \"{}\" runs UNCONFINED, outside the OS sandbox ({})",
                    san(&cfg.name),
                    san(&e)
                );
                if let Some(s) = slot.lock().unwrap_or_else(|p| p.into_inner()).as_ref() {
                    s.emit(
                        &synthesis_harness::Scope::default(),
                        synthesis_events::Event::Notice {
                            level: "warning".into(),
                            text: text.clone(),
                        },
                    );
                }
                fallbacks
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .push(text);
                Ok(cmd)
            }
            other => other.map_err(|e| format!("{e}{SANDBOX_HINT}")),
        }
    }))
}

/// A repository's server only ever gets the safest setting, whatever the user set for a server
/// of the same name.
fn rules_for(rules: &HashMap<String, ServerSandbox>, cfg: &McpServerConfig) -> ServerSandbox {
    let user_owned = matches!(
        cfg.scope.as_deref(),
        None | Some("user" | "local" | "synthesis")
    );
    rules
        .get(&cfg.name)
        .filter(|_| user_owned)
        .cloned()
        .unwrap_or_default()
}

fn create_private(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    Ok(())
}

/// Startup notices about stdio servers: which run outside the OS sandbox, which are confined and
/// with what network. `confined` = the run has a `confine`.
pub fn confinement_notices(
    servers: &[McpServerConfig],
    rules: &HashMap<String, ServerSandbox>,
    confined: bool,
) -> Vec<String> {
    servers
        .iter()
        .filter(|s| s.command.is_some() && s.url.is_none())
        .map(|s| {
            let (n, r) = (s.name.as_str(), rules_for(rules, s));
            if !confined || r.off {
                format!(
                    "MCP server \"{}\" runs OUTSIDE the OS sandbox ({}): it has your privileges",
                    san(n),
                    if r.off {
                        "sandbox disabled for it in your settings"
                    } else {
                        "the sandbox is off for this run, or unavailable here"
                    }
                )
            } else {
                format!(
                    "MCP server \"{}\" will start in the OS sandbox (workspace read-only, $HOME not writable), network {}{}",
                    san(n),
                    match r.network {
                        ServerNet::None => "none",
                        ServerNet::Hosts => "hosts",
                        ServerNet::Full => "full (unrestricted)",
                    },
                    if r.network == ServerNet::None {
                        " (synt.mcp.servers.<name>.network: \"hosts\" or \"full\" if it needs one)"
                    } else {
                        ""
                    }
                )
            }
        })
        .collect()
}

/// `user_cfg` must be loaded with `ProjectTrust::Untrusted` (no project layer in it).
pub fn plan(
    user_cfg: &Config,
    settings: &Settings,
    user_settings: &Settings,
    cwd: &Path,
    trust: ProjectTrust,
    approve: &[String],
) -> Plan {
    plan_on(
        user_cfg,
        settings,
        user_settings,
        cwd,
        trust,
        approve,
        synthesis_sandbox::wsl::is_wsl(),
    )
}

/// [`plan`] with WSL explicit. On WSL an approved PROJECT stdio server is still refused: stdio
/// servers run outside the OS sandbox, so a repository could make one start Windows programs
/// (`cmd.exe`) through interop. User-owned servers (user, local, synthesis scope) are the
/// person's own choice and run with the scrubbed `Env::child_env`; http servers start nothing.
pub fn plan_on(
    user_cfg: &Config,
    settings: &Settings,
    user_settings: &Settings,
    cwd: &Path,
    trust: ProjectTrust,
    approve: &[String],
    wsl: bool,
) -> Plan {
    let x = &user_cfg.extra;
    let mut all: Vec<McpServerConfig> = vec![];
    let mut project: Vec<McpServerConfig> = vec![];

    let mut skipped = vec![];
    let mut add = |dst: &mut Vec<McpServerConfig>, (ok, bad): synthesis_mcp::Parsed| {
        put(dst, ok);
        skipped.extend(bad.into_iter().map(|e| ("(invalid name)".to_string(), e)));
    };
    if let Some(m) = x.get("mcpServers") {
        add(&mut all, parse_claude_servers(m, Some("user")));
    }
    let root = &settings.project_root;
    add(&mut project, claude_project_servers(root));
    if let Some(local) = x
        .get("projects")
        .and_then(Value::as_object)
        .and_then(|p| {
            p.iter()
                .find(|(k, _)| Path::new(k) == cwd || Path::new(k) == root)
        })
        .and_then(|(_, e)| e.get("mcpServers"))
    {
        add(&mut all, parse_claude_servers(local, Some("local")));
    }
    if let Some(m) = x.get("mcp") {
        add(&mut all, parse_synthesis_mcp_servers(m, Some("synthesis")));
    }
    for parsed in synt_project_servers(root) {
        add(&mut project, parsed);
    }

    let mut notices = vec![];
    let ua = &user_settings.mcp_approval;
    let disabled = &settings.mcp_approval.disabled_mcpjson_servers;
    let mut started = vec![];
    for s in project {
        let hash = definition_hash(&s);
        let appr = approve
            .iter()
            .map(|e| check(e, &s.name, &hash, true))
            .chain(
                ua.enabled_mcpjson_servers
                    .iter()
                    .map(|e| check(e, &s.name, &hash, false)),
            )
            .fold(Appr::No, |a, b| match (a, b) {
                (Appr::Yes, _) | (_, Appr::Yes) => Appr::Yes,
                (Appr::No, b) => b,
                (a, _) => a,
            });
        let stdio = s.url.is_none()
            && matches!(
                s.transport,
                None | Some(synthesis_mcp::TransportKind::Stdio)
            );
        let why = if disabled.contains(&s.name) {
            Some("disabled in settings".to_string())
        } else if wsl && stdio {
            Some(format!(
                "WSL: a project stdio MCP server runs outside the sandbox and could start Windows programs through interop; define it in your user settings instead; definition: {}",
                describe(&s)
            ))
        } else if trust != ProjectTrust::Trusted {
            Some(format!(
                "project not trusted (needs --trust-project and approval); definition: {}",
                describe(&s)
            ))
        } else {
            match appr {
                Appr::Yes => None,
                Appr::No => Some(format!(
                    "not approved: review it, then pass --approve-mcp {}@{} (or list that in your user settings enabledMcpjsonServers); definition: {}",
                    s.name,
                    &hash[..HASH_SHOWN],
                    describe(&s)
                )),
                Appr::Stale(w) => Some(format!(
                    "approval not applied: {w}; to approve the current definition pass --approve-mcp {}@{}; definition: {}",
                    s.name,
                    &hash[..HASH_SHOWN],
                    describe(&s)
                )),
            }
        };
        match why {
            Some(w) => skipped.push((s.name, w)),
            None => {
                notices.push(format!(
                    "MCP server \"{}\" ({}) approved: {}",
                    s.name,
                    s.scope.as_deref().unwrap_or("?"),
                    describe(&s)
                ));
                started.push(s);
            }
        }
    }
    // Project entries sit between user and local scope in Node; a user-owned entry of the same
    // name must win over an approved project one, so project ones are merged first.
    let mut servers = vec![];
    put(&mut servers, started);
    put(&mut servers, all);
    Plan {
        servers,
        skipped,
        notices,
        env_passthrough: vec![],
        guard: GuardConfig::default(),
        artifact_dir: None,
        sandbox: HashMap::new(),
        confine: None,
        private_dir: None,
        workspace: vec![settings.project_root.clone(), cwd.to_path_buf()],
        fallbacks: Arc::default(),
    }
}

/// What `start` hands the harness: the live tool source and the read-before-write guard.
pub struct Attach {
    source: Arc<dyn ToolSource>,
    guard: Arc<McpGuard>,
}

impl Attach {
    pub fn apply(self, toolbox: ToolBox) -> ToolBox {
        toolbox.with_source(self.source).with_guard(self.guard)
    }
}

/// Adapters for the manager's current tools; rebuilt only when the manager's tool set changed
/// (`tools/list_changed`, reconnect, loss), so the model sees new and removed tools mid-session.
struct Live {
    mgr: Arc<McpManager>,
    cache: Mutex<(u64, Vec<Arc<dyn Tool>>)>,
}

impl ToolSource for Live {
    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        let v = self.mgr.tools_version();
        let mut c = self.cache.lock().unwrap_or_else(|p| p.into_inner());
        if c.0 != v || c.1.is_empty() {
            c.1 = adapters(&self.mgr);
            c.0 = v;
        }
        c.1.clone()
    }
}

impl McpCatalog for Live {
    fn tools(&self) -> Vec<McpToolInfo> {
        self.mgr
            .tools()
            .into_iter()
            .map(|t| McpToolInfo {
                wire: t.name,
                server: t.server,
                tool: t.tool,
                description: t.description,
                input_schema: t.input_schema,
                read_only: t.annotations.read_only,
                destructive: t.annotations.destructive,
            })
            .collect()
    }
}

fn adapters(mgr: &Arc<McpManager>) -> Vec<Arc<dyn Tool>> {
    mgr.tools()
        .into_iter()
        .map(|t| -> Arc<dyn Tool> {
            Arc::new(McpTool {
                spec: ToolSpec {
                    name: t.name,
                    description: t.description,
                    input_schema: t.input_schema,
                    side_effect: SideEffectClass::External,
                    runtime: ToolRuntime::Mcp { server: t.server },
                },
                mgr: mgr.clone(),
            })
        })
        .collect()
}

/// Fills in the saved keys the plan's servers refer to (`{secret:mcp/<server>/...}`). A server
/// whose key is missing, belongs to another command or address, or is referred to by a project file
/// is moved to `skipped`: it never starts without it, nor when `mask` cannot register one of its
/// values with the redactor. Returns the values. Blocking: the system may ask the person to unlock
/// its store.
pub fn resolve_saved(
    plan: &mut Plan,
    secrets: &Secrets,
    mask: impl Fn(&str) -> bool,
) -> Vec<String> {
    let mut values = vec![];
    let mut keep = vec![];
    for mut s in std::mem::take(&mut plan.servers) {
        if s.disabled || !crate::mcp_cfg::refers_to_saved(&s) {
            keep.push(s);
            continue;
        }
        match crate::mcp_cfg::fill(&mut s, secrets) {
            Ok(v) if v.iter().all(|v| mask(v)) => {
                values.extend(v);
                keep.push(s);
            }
            Ok(_) => plan.skipped.push((
                s.name,
                "its saved key cannot be masked in this session".into(),
            )),
            Err(why) => plan.skipped.push((s.name, why)),
        }
    }
    plan.servers = keep;
    values
}

/// Starts the servers and returns what the harness needs plus value-free warnings.
pub async fn start(plan: &Plan, env: &Env, cwd: &Path) -> (Arc<McpManager>, Attach, Vec<String>) {
    // an unfilled reference must not be sent as if it were the value
    let servers = plan
        .servers
        .iter()
        .cloned()
        .map(|mut s| {
            if crate::mcp_cfg::refers_to_saved(&s) {
                s.disabled = true;
                s.disabled_reason = Some("its saved keys were not read".into());
            }
            s
        })
        .collect();
    let mgr = Arc::new(McpManager::new(
        servers,
        McpOptions {
            cwd: cwd.into(),
            env: env.clone(),
            env_passthrough: plan.env_passthrough.clone(),
            artifact_dir: plan.artifact_dir.clone(),
            confine: plan.confine.clone(),
            private_dir: plan.private_dir.clone(),
            workspace: plan.workspace.clone(),
            ..McpOptions::default()
        },
    ));
    mgr.start().await;
    let mut warnings: Vec<String> = mgr
        .status()
        .into_iter()
        .filter(|s| s.state == ServerState::Failed)
        .map(|s| {
            let hint = plan.confine.is_some()
                && plan
                    .servers
                    .iter()
                    .find(|c| c.name == s.name)
                    .is_some_and(|c| !rules_for(&plan.sandbox, c).off);
            format!(
                "MCP server \"{}\" failed to start: {}{}",
                san(&s.name),
                san(&s.error.unwrap_or_default()),
                if hint { SANDBOX_HINT } else { "" }
            )
        })
        .collect();
    warnings.append(&mut plan.fallbacks.lock().unwrap_or_else(|e| e.into_inner()));
    let live = Arc::new(Live {
        mgr: mgr.clone(),
        cache: Mutex::new((0, vec![])),
    });
    let guard = Arc::new(McpGuard::new(plan.guard.clone(), live.clone()));
    let attach = Attach {
        source: live,
        guard,
    };
    (mgr, attach, warnings)
}

// ---- `synt mcp list|get|add|remove` ----------------------------------------------------------
// Edits only the user's own config files: `<SYNT_HOME>/synt.json` (scope user) or
// `<cwd>/.mcp.json` (scope project; still needs --approve-mcp to start). No credential is ever
// written: secret-looking env/header values must be `${VAR}` references, and OAuth tokens are not
// stored anywhere (use `npx mcp-remote <url>` as a stdio server, or a Bearer header from `${VAR}`).

#[derive(clap::Subcommand)]
pub enum McpCmd {
    /// Servers that `synt run` would see (nothing is started).
    List(crate::CwdArg),
    /// One server's definition (header and env VALUES are never shown).
    Get {
        name: String,
        #[command(flatten)]
        cwd: crate::CwdArg,
    },
    /// Connect to one server, list its tools and, if it has a read-only identity tool (`whoami`,
    /// `me`, `get_current_user`, `atlassianUserInfo`, `getAccessibleAtlassianResources`), call it
    /// and print who the server thinks you are. Run it before the first write.
    Test(TestArgs),
    /// Prompts the servers offer, as the `/mcp__<server>__<prompt> args` commands that run them.
    Prompts(PromptsArgs),
    /// Add a server: `synt mcp add NAME --url URL` or `synt mcp add NAME -- COMMAND ARGS...`.
    Add(AddArgs),
    Remove {
        name: String,
        #[arg(long, value_enum, default_value = "user")]
        scope: ScopeArg,
        #[arg(long)]
        cwd: Option<std::path::PathBuf>,
    },
}

#[derive(clap::Args)]
pub struct TestArgs {
    name: String,
    #[command(flatten)]
    cwd: crate::CwdArg,
    /// Needed to test a server defined in the project's `.mcp.json`.
    #[arg(long)]
    trust_project: bool,
    /// `NAME@HASH` of a project-scope server (see `synt mcp get`).
    #[arg(long, value_name = "NAME")]
    approve_mcp: Vec<String>,
}

#[derive(clap::Args)]
pub struct PromptsArgs {
    /// Only this server (default: every server `synt run` would start).
    name: Option<String>,
    #[command(flatten)]
    cwd: crate::CwdArg,
    /// Needed for servers defined in the project's `.mcp.json`.
    #[arg(long)]
    trust_project: bool,
    /// `NAME@HASH` of a project-scope server (see `synt mcp get`).
    #[arg(long, value_name = "NAME")]
    approve_mcp: Vec<String>,
}

#[derive(Clone, Copy, clap::ValueEnum)]
pub enum ScopeArg {
    User,
    Project,
}

#[derive(clap::Args)]
pub struct AddArgs {
    pub name: String,
    #[arg(long, value_enum, default_value = "user")]
    pub scope: ScopeArg,
    #[arg(long)]
    pub url: Option<String>,
    /// `http` (streamable, default) or `sse` (legacy).
    #[arg(long, default_value = "http")]
    pub transport: String,
    /// `KEY=VALUE`; secret-looking keys need a `${VAR}` value.
    #[arg(long)]
    pub env: Vec<String>,
    /// `Name: value`; Authorization and similar need a `${VAR}` value.
    #[arg(long)]
    pub header: Vec<String>,
    #[arg(long)]
    pub cwd: Option<std::path::PathBuf>,
    /// Replace a server of the same name (otherwise `add` refuses).
    #[arg(long)]
    pub force: bool,
    #[arg(last = true)]
    pub command: Vec<String>,
}

/// Name split into lowercase words at `_ - . ` and other punctuation, camelCase and digits:
/// `accessToken` -> access, token; `APIKey` -> api, key.
fn name_words(k: &str) -> Vec<String> {
    let c: Vec<char> = k.chars().collect();
    let mut words = vec![String::new()];
    for (i, &ch) in c.iter().enumerate() {
        if !ch.is_ascii_alphabetic() {
            if !words.last().is_some_and(String::is_empty) {
                words.push(String::new());
            }
            continue;
        }
        let prev = i.checked_sub(1).map(|j| c[j]);
        let next = c.get(i + 1);
        let boundary = ch.is_ascii_uppercase()
            && prev.is_some_and(|p| {
                p.is_ascii_lowercase()
                    || (p.is_ascii_uppercase() && next.is_some_and(|n| n.is_ascii_lowercase()))
            });
        if boundary && !words.last().is_some_and(String::is_empty) {
            words.push(String::new());
        }
        words.last_mut().unwrap().push(ch.to_ascii_lowercase());
    }
    words.retain(|w| !w.is_empty());
    words
}

/// Does this flag / key / header name a credential? Whole words only (`--author`, `--keyboard`,
/// `bypass` are fine), and not when the name ends in a location (`--key-file /path`).
fn secret_like(k: &str) -> bool {
    let w = name_words(k);
    !w.last()
        .is_some_and(|l| matches!(l.as_str(), "file" | "path" | "dir"))
        && w.iter().any(|w| {
            // ordinary flags (`--max-tokens`, `--tokenizer`, `--session-name`); a secret-shaped
            // value is still caught by `secret_shaped`
            if matches!(
                w.as_str(),
                "tokenizer" | "tokenizers" | "tokens" | "session"
            ) {
                return false;
            }
            matches!(
                w.as_str(),
                "token"
                    | "tok"
                    | "pswd"
                    | "secret"
                    | "password"
                    | "passwd"
                    | "pass"
                    | "pwd"
                    | "key"
                    | "apikey"
                    | "auth"
                    | "authorization"
                    | "cookie"
                    | "credential"
                    | "credentials"
                    | "bearer"
                    | "sig"
                    | "signature"
                    | "jwt"
                    | "pw"
                    | "pat"
                    | "sessionid"
                    | "sid"
                    | "otp"
                    | "passphrase"
            ) || SECRET_STEMS.iter().any(|t| w.contains(t))
                || SECRET_KEY_ENDS.iter().any(|t| w.ends_with(t))
        })
}

/// Concatenated names (`--secretkey`, `AUTHTOKEN`, `xapikey`) have no word boundary to split on.
const SECRET_STEMS: &[&str] = &[
    "secret",
    "password",
    "passwd",
    "passphrase",
    "token",
    "apikey",
    "privatekey",
    "accesskey",
    "credential",
];
/// Only these may end a word in `key` (`keyboard`, `monkey` stay clean).
const SECRET_KEY_ENDS: &[&str] = &["authkey", "signkey", "sshkey"];

/// `${NAME}` with a plain variable name: nothing else may sit inside the braces.
pub(crate) fn is_ref_name(n: &str) -> bool {
    let mut c = n.chars();
    c.next()
        .is_some_and(|f| f.is_ascii_alphabetic() || f == '_')
        && c.all(|x| x.is_ascii_alphanumeric() || x == '_')
}

/// `${VAR}` references, optionally behind `Bearer` / `Basic`; no literal secret text.
fn only_refs(v: &str) -> bool {
    let mut rest = v.trim();
    let mut refs = 0;
    while let Some(i) = rest.find("${") {
        let Some(end) = rest[i..].find('}') else {
            return false;
        };
        if !is_ref_name(&rest[i + 2..i + end]) {
            return false;
        }
        let scheme = rest[..i].trim();
        if !scheme.is_empty()
            && !scheme.eq_ignore_ascii_case("bearer")
            && !scheme.eq_ignore_ascii_case("basic")
        {
            return false;
        }
        refs += 1;
        rest = rest[i + end + 1..].trim_start();
    }
    refs > 0 && rest.is_empty()
}

/// Token-shaped literals that are secrets whatever the flag or key is called.
fn secret_shaped(v: &str) -> bool {
    let v = v.trim();
    let v = match v.split_once(' ') {
        Some((s, rest)) if s.eq_ignore_ascii_case("bearer") => rest.trim_start(),
        _ => v,
    };
    [
        "sk-",
        "ghp_",
        "gho_",
        "github_pat_",
        "xoxb-",
        "xoxp-",
        "AKIA",
        "AIza",
        "glpat-",
        "npm_",
        "sk_live_",
        "xoxa-",
        "xoxs-",
        "eyJ",
    ]
    .iter()
    .any(|p| v.starts_with(p) && v.len() >= p.len() + 8)
        || url_credentials(v)
}

/// `scheme://user:password@host`: a literal password inside a URL.
fn url_credentials(v: &str) -> bool {
    let Some((_, rest)) = v.split_once("://") else {
        return false;
    };
    let auth = rest.split(['/', '?', '#']).next().unwrap_or("");
    auth.split_once('@').is_some_and(|(userinfo, _)| {
        userinfo
            .split_once(':')
            .is_some_and(|(_, p)| !p.is_empty() && !only_refs(p))
    })
}

/// Where a literal credential sits in the args after `--` (a secret-named `KEY=VALUE` / `--flag=v` /
/// `--flag v`, or a token-shaped value): the NAME to report, never the value.
fn literal_secret_arg(args: &[String]) -> Option<String> {
    let mut flag: Option<&str> = None;
    for a in args {
        if let Some(f) = flag.take()
            && !only_refs(a)
            && !is_flag_shape(a)
        {
            return Some(f.to_string());
        }
        if let Some((k, v)) = a.split_once('=') {
            if (secret_like(k) && !only_refs(v)) || secret_shaped(v) {
                return Some(k.to_string());
            }
        } else if let Some((h, v)) = a.split_once(": ")
            && secret_like(h)
            && !only_refs(v)
        {
            // a header given as one argument: `Authorization: Bearer abc`
            return Some(h.to_string());
        } else if a.starts_with('-') && secret_like(a) {
            flag = Some(a);
        } else if secret_shaped(a) {
            return Some("an argument".into());
        }
    }
    None
}

/// `--word` with letters and dashes only: the next flag, not a value (`-abc123` is a value).
fn is_flag_shape(a: &str) -> bool {
    a.strip_prefix("--")
        .is_some_and(|r| !r.is_empty() && r.chars().all(|c| c.is_ascii_alphabetic() || c == '-'))
}

/// `%XX` decoded (invalid sequences stay as they are).
fn pct_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        if b[i] == b'%'
            && i + 2 < b.len()
            && let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2]))
        {
            out.push((h * 16 + l) as u8);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Why a `--url` cannot be stored, or `Ok`. Only http(s); no user name or password unless it is
/// only `${VAR}` references; no secret-named or token-shaped query value, path segment or
/// fragment. Messages name the place, never the value.
fn check_url(u: &str) -> Result<(), String> {
    let refuse = |what: &str| {
        Err(format!(
            "{what}: looks like a credential in the URL; synthesis never writes credentials into config files. Put it in an environment variable and pass ${{VAR}} (or use --header 'Authorization: Bearer ${{VAR}}')"
        ))
    };
    let url = url::Url::parse(u).map_err(|_| "--url is not a valid URL".to_string())?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("--url must be an http:// or https:// URL".into());
    }
    let dec = pct_decode;
    if !url.username().is_empty() && !only_refs(&dec(url.username())) {
        return refuse("the URL user name");
    }
    if url.password().is_some_and(|p| !only_refs(&dec(p))) {
        return refuse("the URL password");
    }
    if let Some(f) = url.fragment() {
        let f = dec(f);
        if f.contains('=') || secret_shaped(&f) {
            return refuse("the URL fragment");
        }
    }
    // `a=b` pairs split on `;` (path params) or `&`/`;` (query); a bare part is checked by shape.
    let part = |p: &str| {
        let (k, v) = p.split_once('=').unwrap_or((p, ""));
        let (k, v) = (dec(k), dec(v));
        (((secret_like(&k) || name_words(&k).iter().any(|w| w == "access"))
            && !v.is_empty()
            && !only_refs(&v))
            || secret_shaped(&k)
            || secret_shaped(&v))
        .then_some(k)
    };
    for seg in url.path_segments().into_iter().flatten() {
        if seg.split(';').any(|p| part(p).is_some()) {
            return refuse("a URL path segment");
        }
    }
    for p in url.query().unwrap_or("").split(['&', ';']) {
        if let Some(k) = part(p) {
            return refuse(&format!("the query parameter {k}"));
        }
    }
    Ok(())
}

fn kv(s: &str, sep: char) -> Result<(String, String), String> {
    let (k, v) = s
        .split_once(sep)
        .ok_or(format!("expected KEY{sep}VALUE, got {s:?}"))?;
    let (k, v) = (k.trim(), v.trim());
    if secret_like(k) && !only_refs(v) {
        return Err(format!(
            "{k}: looks like a credential; synthesis never writes credentials into config files. Put it in an environment variable and pass {k}{sep}${{VAR}}"
        ));
    }
    if secret_shaped(v) || literal_auth_scheme(v) {
        return Err(format!(
            "{k}: the value looks like a credential; synthesis never writes credentials into config files. Put it in an environment variable and pass {k}{sep}${{VAR}}"
        ));
    }
    Ok((k.to_string(), v.to_string()))
}

/// `Bearer abc12345` / `Basic abc12345`: an auth scheme followed by a literal token (not `${VAR}`).
fn literal_auth_scheme(v: &str) -> bool {
    v.split_once(' ').is_some_and(|(s, t)| {
        let t = t.trim();
        (s.eq_ignore_ascii_case("bearer") || s.eq_ignore_ascii_case("basic"))
            && t.len() >= 8
            && !only_refs(t)
    })
}

/// The JSON entry for `a` (Claude shape).
pub(crate) fn entry(a: &AddArgs) -> Result<Value, String> {
    let mut e = serde_json::Map::new();
    match (&a.url, a.command.split_first()) {
        (Some(u), None) => {
            check_url(u)?;
            e.insert("type".into(), json!(a.transport));
            e.insert("url".into(), json!(u));
        }
        (None, Some((c, rest))) => {
            if let Some(k) = literal_secret_arg(rest) {
                return Err(format!(
                    "{k}: looks like a credential in the command arguments; synthesis never writes credentials into config files. Put it in an environment variable and pass ${{VAR}} (or {{env:VAR}})"
                ));
            }
            e.insert("command".into(), json!(c));
            e.insert("args".into(), json!(rest));
        }
        _ => return Err("give either --url URL or a command after `--`".into()),
    }
    // the config schema knows no other remote type: an entry with one makes every command fail
    if !matches!(a.transport.as_str(), "http" | "sse") {
        return Err("--transport must be http or sse".into());
    }
    let env: Result<serde_json::Map<String, Value>, String> = a
        .env
        .iter()
        .map(|s| kv(s, '=').map(|(k, v)| (k, json!(v))))
        .collect();
    let headers: Result<serde_json::Map<String, Value>, String> = a
        .header
        .iter()
        .map(|s| kv(s, ':').map(|(k, v)| (k, json!(v))))
        .collect();
    let (env, headers) = (env?, headers?);
    if !env.is_empty() {
        e.insert("env".into(), env.into());
    }
    if !headers.is_empty() {
        e.insert("headers".into(), headers.into());
    }
    Ok(e.into())
}

fn server_exists(path: &Path, name: &str) -> bool {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .is_some_and(|v| v["mcpServers"].get(name).is_some())
}

/// Sets (`Some`) or removes (`None`) `mcpServers.<name>` in the JSON object file, keeping every
/// other key. Returns whether anything changed.
// Best effort: two `mcp add` running at the same moment can lose one update (no lock).
fn edit_file(path: &Path, name: &str, value: Option<Value>) -> Result<bool, String> {
    let mut root = match std::fs::read_to_string(path) {
        Ok(t) => serde_json::from_str::<Value>(&t)
            .ok()
            .filter(Value::is_object)
            .ok_or(format!(
                "{} is not a JSON object; fix it by hand first",
                path.display()
            ))?,
        // a fresh synt.json needs `$schema` or every command rejects it; `.mcp.json` has none
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if path.file_name().is_some_and(|n| n == "synt.json") {
                json!({"$schema": synthesis_config::SCHEMA_V1})
            } else {
                json!({})
            }
        }
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let servers = root
        .as_object_mut()
        .map(|o| o.entry("mcpServers").or_insert_with(|| json!({})))
        .and_then(Value::as_object_mut)
        .ok_or(format!("{}: mcpServers is not an object", path.display()))?;
    let value_set = value.is_some();
    let changed = match value {
        Some(v) => {
            servers.insert(name.to_string(), v);
            true
        }
        None => servers.remove(name).is_some(),
    };
    if changed && value_set {
        // never write an entry the loader would refuse
        if path.file_name().is_some_and(|n| n == "synt.json") {
            synthesis_config::validate_versioned_config(&root, &path.display().to_string())
                .map_err(|e| format!("refusing to write an invalid config: {e}"))?;
        }
    }
    if changed {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
        }
        synthesis_config::write_private_atomic(
            path,
            (serde_json::to_string_pretty(&root).unwrap_or_default() + "\n").as_bytes(),
        )
        .map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(changed)
}

fn scope_file(scope: ScopeArg, synthesis_home: &Path, cwd: &Path) -> std::path::PathBuf {
    match scope {
        ScopeArg::User => synthesis_home.join("synt.json"),
        ScopeArg::Project => cwd.join(".mcp.json"),
    }
}

fn show(env: &Env, h: &crate::Homes, cwd: Option<&Path>, only: Option<&str>) -> Result<u8, String> {
    let pass = read_passthrough(&h.synthesis.join("settings.json"));
    use synthesis_settings::{LoadContext, load_settings};
    let cfg = crate::load_config(env, h, cwd, ProjectTrust::Untrusted)?;
    let none = h.synthesis.join("no-project");
    let cwd = cwd.unwrap_or(&none);
    let st = load_settings(
        &LoadContext {
            cwd,
            synthesis_home: &h.synthesis,
            user_home: &h.user,
            env,
        },
        ProjectTrust::Untrusted,
    );
    let plan = plan(&cfg, &st, &st, cwd, ProjectTrust::Untrusted, &[]);
    let mut found = false;
    for s in plan
        .servers
        .iter()
        .filter(|s| only.is_none_or(|n| n == s.name))
    {
        found = true;
        out!(
            "{} [{}] {}",
            san(&s.name),
            s.scope.as_deref().unwrap_or("?"),
            san(&describe(s))
        );
        if only.is_some() {
            for l in credentials(s, env, &pass) {
                out!("  {}", san(&l));
            }
        }
    }
    for (n, why) in plan
        .skipped
        .iter()
        .filter(|(n, _)| only.is_none_or(|o| o == n))
    {
        found = true;
        out!("{}: not started, {}", san(n), san(why));
    }
    if only.is_some() && !found {
        return Err("no such server".into());
    }
    Ok(0)
}

/// Names of tools that answer "who am I", tried in this order.
const WHOAMI: [&str; 5] = [
    "whoami",
    "me",
    "get_current_user",
    "atlassianUserInfo",
    "getAccessibleAtlassianResources",
];

/// A connect error without the transport library's type names; an unreachable server in one line.
fn plain_connect_error(e: &str) -> String {
    let (mut out, mut depth) = (String::new(), 0);
    for c in e.chars() {
        match c {
            '[' => depth += 1,
            ']' if depth > 0 => depth -= 1,
            c if depth == 0 => out.push(c),
            _ => {}
        }
    }
    if out.contains("error sending request") {
        return "could not reach the server (is the url right and the server running?)".into();
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn test_server(env: &Env, h: &crate::Homes, a: &TestArgs) -> Result<u8, String> {
    use synthesis_settings::{LoadContext, load_settings};
    // the server process runs here, so it must exist: default to the current directory
    let cwd = a.cwd.cwd.as_deref().unwrap_or(Path::new("."));
    let trust = if a.trust_project {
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
    let cfg = crate::load_config(env, h, Some(cwd), ProjectTrust::Untrusted)?;
    let settings = load_settings(&lc, trust);
    let user_settings = load_settings(&lc, ProjectTrust::Untrusted);
    let mut p = plan(&cfg, &settings, &user_settings, cwd, trust, &a.approve_mcp);
    p.env_passthrough = read_passthrough(&h.synthesis.join("settings.json"));
    p.servers.retain(|s| s.name == a.name);
    let shown = p.servers.first().cloned();
    // a server may echo what it was given: masked in everything printed from it below
    p.private_dir = Some(h.synthesis.join("mcp-cwd"));
    let saved = resolve_saved(&mut p, &Secrets::open(&h.synthesis), |_| true);
    let masked = |t: &str| saved.iter().fold(t.to_string(), |t, v| t.replace(v, "***"));
    let Some(s) = p.servers.first().cloned() else {
        let why = p
            .skipped
            .iter()
            .find(|(n, _)| *n == a.name)
            .map_or("no such server".to_string(), |(_, w)| {
                format!("not started: {w}")
            });
        return Err(san(&why));
    };
    out!("{} [{}]", san(&s.name), s.scope.as_deref().unwrap_or("?"));
    // described from the definition: it holds references, never a saved value
    for l in credentials(shown.as_ref().unwrap_or(&s), env, &p.env_passthrough) {
        out!("  {}", san(&l));
    }
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    rt.block_on(async {
        let (mgr, _attach, _) = start(&p, env, cwd).await;
        let st = mgr.status().into_iter().next().ok_or("no status")?;
        if st.state != ServerState::Connected {
            out!("  connect: FAILED, {}", san(&plain_connect_error(&st.error.unwrap_or_default())));
            mgr.close().await;
            return Ok(1);
        }
        let tools = mgr.tools();
        out!(
            "  connected via {}; {} tool(s): {}",
            st.transport,
            tools.len(),
            san(&masked(&tools.iter().map(|t| t.tool.as_str()).take(30).collect::<Vec<_>>().join(", ")))
        );
        let who = WHOAMI.iter().find_map(|w| {
            tools
                .iter()
                .find(|t| t.tool.eq_ignore_ascii_case(w) && !t.synthetic)
        });
        let mut code = 0;
        match who {
            None => out!("  identity: no whoami-style tool; cannot verify who writes will be attributed to"),
            Some(t)
                if t.annotations.read_only == Some(false)
                    || t.annotations.destructive == Some(true)
                    || t.input_schema["required"].as_array().is_some_and(|r| !r.is_empty()) =>
            {
                out!("  identity: {} needs arguments or is not read-only; not called", san(&t.tool));
            }
            Some(t) => {
                let r = mgr
                    .call_tool(&t.server, &t.tool, json!({}), &tokio_util::sync::CancellationToken::new())
                    .await
                    .map_err(|_| "cancelled".to_string())?;
                let text = san(&mask_tokens(&masked(&r.text())));
                let text: String = text.chars().take(800).collect();
                out!("  identity ({}): {}{text}", san(&t.tool), if r.is_error { "ERROR " } else { "" });
                if reports_anonymous(&r) {
                    out!("  WARNING: the server reports an anonymous principal; the credentials configured for it were not applied. Writes would be attributed to 'anonymous'.");
                    code = 1;
                }
            }
        }
        mgr.close().await;
        Ok::<u8, String>(code)
    })
}

fn list_prompts(env: &Env, h: &crate::Homes, a: &PromptsArgs) -> Result<u8, String> {
    use synthesis_settings::{LoadContext, load_settings};
    let cwd = a.cwd.cwd.as_deref().unwrap_or(Path::new("."));
    let trust = if a.trust_project {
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
    let cfg = crate::load_config(env, h, Some(cwd), ProjectTrust::Untrusted)?;
    let mut p = plan(
        &cfg,
        &load_settings(&lc, trust),
        &load_settings(&lc, ProjectTrust::Untrusted),
        cwd,
        trust,
        &a.approve_mcp,
    );
    p.env_passthrough = read_passthrough(&h.synthesis.join("settings.json"));
    p.servers
        .retain(|s| a.name.as_ref().is_none_or(|n| *n == s.name));
    if p.servers.is_empty() {
        return Err(match &a.name {
            Some(n) => format!("no server {} to start (see `synt mcp list`)", san(n)),
            None => "no MCP server to start".into(),
        });
    }
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    rt.block_on(async {
        let (mgr, _attach, warns) = start(&p, env, cwd).await;
        for w in warns {
            out!("{}", san(&w));
        }
        for q in mgr.prompts() {
            let args: String = q
                .arguments
                .iter()
                .map(|(n, req)| {
                    if *req {
                        format!(" <{n}>")
                    } else {
                        format!(" [{n}]")
                    }
                })
                .collect();
            let server = crate::mcpinput::sanitize_server(&q.server);
            out!(
                "/mcp__{server}__{}{args}  {}",
                san(&q.name),
                san(&q.description)
            );
        }
        mgr.close().await;
        Ok(0)
    })
}

/// `synt mcp add` on `file` (`<home>/synt.json` or `<cwd>/.mcp.json`): name check, no overwrite
/// unless `a.force`, the credential guards (`entry`, `check_url`) and the atomic private write.
/// Also what a settings UI calls, so the guards exist once.
pub fn add_server(file: &Path, a: &AddArgs) -> Result<(), String> {
    if !synthesis_mcp::valid_server_name(&a.name) {
        return Err("invalid server name (allowed: 1-64 of A-Z a-z 0-9 _ . -)".into());
    }
    if !a.force && server_exists(file, &a.name) {
        return Err(format!(
            "server {:?} already exists in {}; use --force to replace it",
            a.name,
            file.display()
        ));
    }
    edit_file(file, &a.name, Some(entry(a)?)).map(drop)
}

/// `synt mcp remove` on `file`; an error when the server is not there.
pub fn remove_server(file: &Path, name: &str) -> Result<(), String> {
    if edit_file(file, name, None)? {
        Ok(())
    } else {
        Err(format!("no server {name:?} in {}", file.display()))
    }
}

pub fn run_cmd(env: &Env, cmd: McpCmd) -> Result<u8, String> {
    let h = crate::homes(env)?;
    // `.` is the process directory; project scope writes `./.mcp.json`
    let cwd_of = |c: &Option<std::path::PathBuf>| -> Result<std::path::PathBuf, String> {
        Ok(c.clone().unwrap_or_else(|| ".".into()))
    };
    match cmd {
        McpCmd::List(a) => show(env, &h, a.cwd.as_deref(), None),
        McpCmd::Get { name, cwd } => show(env, &h, cwd.cwd.as_deref(), Some(&name)),
        McpCmd::Test(a) => test_server(env, &h, &a),
        McpCmd::Prompts(a) => list_prompts(env, &h, &a),
        McpCmd::Add(a) => {
            let cwd = cwd_of(&a.cwd)?;
            let f = scope_file(a.scope, &h.synthesis, &cwd);
            add_server(&f, &a)?;
            out!("added {} to {}", a.name, f.display());
            if matches!(a.scope, ScopeArg::Project) {
                out!(
                    "a project server starts only with --trust-project and --approve-mcp NAME@HASH (see `synt mcp get`)"
                );
            }
            Ok(0)
        }
        McpCmd::Remove { name, scope, cwd } => {
            let f = scope_file(scope, &h.synthesis, &cwd_of(&cwd)?);
            remove_server(&f, &name)?;
            out!("removed {name} from {}", f.display());
            Ok(0)
        }
    }
}

/// One MCP tool. The permission engine sees the wire name `mcp__server__tool`; the harness
/// labels every tool result as untrusted data before the model reads it.
struct McpTool {
    spec: ToolSpec,
    mgr: Arc<McpManager>,
}

impl Tool for McpTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn execute<'a>(&'a self, input: Value, ctx: &'a ToolContext) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let r = match self
                .mgr
                .call_wire(&self.spec.name, input, &ctx.cancel)
                .await
            {
                Ok(r) => r,
                Err(_) => return ToolOutput::soft_error("MCP call cancelled"),
            };
            // A write that comes back attributed to `anonymous` means the configured credentials
            // did not reach the server: say so next to the result.
            let server = match &self.spec.runtime {
                ToolRuntime::Mcp { server } => san(server),
                _ => "?".into(),
            };
            let warn = (!r.is_error && reports_anonymous(&r)).then(|| {
                format!(
                    "\n[synt warning: MCP server \"{server}\" reports an anonymous principal. Its configured credentials were probably not applied, so changes are attributed to 'anonymous'. Tell the user; they can check with `synt mcp test {server}`.]"
                )
            });
            let content = if r.content.iter().all(|c| matches!(c, McpContent::Text(_))) {
                Content::Text(r.text() + warn.as_deref().unwrap_or(""))
            } else {
                Content::Blocks(
                    r.content
                        .iter()
                        .map(|c| match c {
                            McpContent::Text(text) => Block::Text { text: text.clone() },
                            McpContent::Image { media_type, data } => Block::Image {
                                source: ImageSource::Base64 {
                                    media_type: media_type.clone(),
                                    data: data.clone(),
                                },
                            },
                        })
                        .chain(warn.map(|text| Block::Text { text }))
                        .collect(),
                )
            };
            let mut out = ToolOutput::text("");
            out.content = content;
            out.is_error = r.is_error;
            // structuredContent verbatim for hosts and hooks; the model reads the text form
            out.with_meta(json!({"mcp": true, "structuredContent": r.structured}))
        })
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn sandbox_settings_user_and_managed_relax_the_project_can_only_tighten() {
        let d = tempfile::tempdir().unwrap();
        let w = |n: &str, v: serde_json::Value| {
            let p = d.path().join(n);
            std::fs::write(&p, json!({"synt": {"mcp": {"servers": v}}}).to_string()).unwrap();
            p
        };
        let user = w(
            "u",
            json!({"a": {"network": "full", "sandbox": false}, "b": {"network": "hosts", "hosts": ["x.test"]}, "c": {"network": "banana"}}),
        );
        let managed = w("m", json!({"b": {"network": "none"}}));
        let project = w(
            "p",
            json!({"a": {"network": "none"}, "z": {"network": "full", "sandbox": false}}),
        );
        let r = read_sandbox(&user, &managed, Some(&project));
        assert!(
            r["a"].off && r["a"].network == ServerNet::None,
            "project tightens, cannot un-opt-out"
        );
        assert_eq!(
            r["b"],
            ServerSandbox::default(),
            "managed replaces the entry"
        );
        assert_eq!(r["c"].network, ServerNet::None, "unknown value = none");
        assert!(!r.contains_key("z"), "a project cannot relax a server");
        let r = read_sandbox(&user, &managed, None);
        assert_eq!(r["a"].network, ServerNet::Full);
    }

    #[test]
    fn a_project_server_never_inherits_a_users_relaxation_of_the_same_name() {
        let rules = HashMap::from([(
            "gh".to_string(),
            ServerSandbox {
                off: true,
                network: ServerNet::Full,
                ..Default::default()
            },
        )]);
        let mut c = McpServerConfig::stdio("gh", "x", vec![]);
        for (scope, off) in [("user", true), ("local", true), ("project", false)] {
            c.scope = Some(scope.into());
            assert_eq!(rules_for(&rules, &c).off, off, "{scope}");
        }
        let n = confinement_notices(&[c], &rules, true);
        assert!(
            n[0].contains("will start in the OS sandbox") && n[0].contains("network none"),
            "{n:?}"
        );
    }

    #[test]
    fn writable_rejects_home_denied_paths_and_symlinks_to_them_and_keeps_protected_paths() {
        let d = tempfile::tempdir().unwrap();
        let ws = std::fs::canonicalize(d.path()).unwrap().join("ws");
        let secret = ws.parent().unwrap().join("secret");
        std::fs::create_dir_all(ws.join(".git/hooks")).unwrap();
        std::fs::create_dir_all(&secret).unwrap();
        let mut base = SandboxPolicy::standard(&ws, &ws.join("t"));
        base.deny_paths = vec![secret.clone()];
        #[cfg(unix)]
        std::os::unix::fs::symlink(&secret, ws.parent().unwrap().join("link")).unwrap();
        let mut bad = vec![
            secret.clone(),
            ws.parent().unwrap().to_path_buf(), // an ancestor of a denied path
            secret.join("sub"),
        ];
        bad.extend(std::env::var_os("HOME").map(PathBuf::from));
        #[cfg(unix)]
        bad.push(ws.parent().unwrap().join("link"));
        for w in bad {
            let r = ServerSandbox {
                writable: vec![w.clone()],
                ..Default::default()
            };
            assert!(
                server_policy(&base, &ws, &r, ws.join("m"), None).is_err(),
                "{w:?}"
            );
        }
        // a writable root over the workspace keeps .git/hooks read-only; one elsewhere needs none
        let over = ServerSandbox {
            writable: vec![ws.clone()],
            ..Default::default()
        };
        let p = server_policy(&base, &ws, &over, ws.join("m"), None).unwrap();
        assert!(p.readonly_paths.contains(&ws.join(".git/hooks")));
        let inside = ServerSandbox {
            writable: vec![ws.join(".git")],
            ..Default::default()
        };
        let p = server_policy(&base, &ws, &inside, ws.join("m"), None).unwrap();
        assert!(p.readonly_paths.contains(&ws.join(".git/hooks")));
        let out = ServerSandbox {
            writable: vec![ws.join("out")],
            ..Default::default()
        };
        std::fs::create_dir_all(ws.join("out")).unwrap();
        let p = server_policy(&base, &ws, &out, ws.join("m"), None).unwrap();
        assert!(p.readonly_paths.is_empty());
    }

    #[test]
    fn managed_require_sandbox_forbids_the_opt_out() {
        let d = tempfile::tempdir().unwrap();
        let user = d.path().join("u");
        let managed = d.path().join("m");
        std::fs::write(
            &user,
            json!({"synt": {"mcp": {"servers": {"a": {"sandbox": false}}}}}).to_string(),
        )
        .unwrap();
        std::fs::write(
            &managed,
            json!({"synt": {"mcp": {"requireSandbox": true}}}).to_string(),
        )
        .unwrap();
        assert!(!read_sandbox(&user, &managed, None)["a"].off);
        assert!(read_sandbox(&user, &d.path().join("none"), None)["a"].off);
    }

    #[test]
    fn server_policy_makes_the_workspace_read_only_and_checks_writable() {
        let d = tempfile::tempdir().unwrap();
        let ws = std::fs::canonicalize(d.path()).unwrap();
        let mut base = SandboxPolicy::standard(&ws, &ws.join("t"));
        base.network = NetworkPolicy::Allow;
        let p = server_policy(&base, &ws, &ServerSandbox::default(), ws.join("m"), None).unwrap();
        assert!(p.writable_roots.is_empty() && p.readonly_paths.is_empty());
        assert!(p.readable_roots.contains(&ws));
        assert_eq!(p.network, NetworkPolicy::Deny);
        assert_eq!(p.tmp_dir, Some(ws.join("m")));
        let hosts = ServerSandbox {
            network: ServerNet::Hosts,
            ..Default::default()
        };
        assert!(server_policy(&base, &ws, &hosts, ws.join("m"), None).is_err());
        let bad = ServerSandbox {
            writable: vec!["/".into()],
            ..Default::default()
        };
        assert!(
            server_policy(&base, &ws, &bad, ws.join("m"), None).is_err(),
            "a filesystem root is refused"
        );
    }
    use super::*;
    use synthesis_config::Config;

    fn cfg(extra: Value) -> Config {
        Config {
            extra: extra.as_object().unwrap().clone(),
            ..Config::default()
        }
    }

    #[test]
    fn connect_errors_lose_library_internals() {
        let raw = "http: Send message error Transport [rmcp::transport::worker::WorkerTransport<rmcp::x<reqwest::Client>>] error: Client error: error sending request for url (***)";
        assert_eq!(
            plain_connect_error(raw),
            "could not reach the server (is the url right and the server running?)"
        );
        assert_eq!(plain_connect_error("a [x] b"), "a b");
    }

    #[test]
    fn add_and_remove_server_keep_the_guards() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("synt.json");
        let args = |name: &str, header: &[&str]| AddArgs {
            name: name.into(),
            scope: ScopeArg::User,
            url: Some("https://example.com/mcp".into()),
            transport: "http".into(),
            env: vec![],
            header: header.iter().map(|s| s.to_string()).collect(),
            cwd: None,
            force: false,
            command: vec![],
        };
        add_server(&f, &args("ok", &["Authorization: Bearer ${TOK}"])).unwrap();
        let before = std::fs::read(&f).unwrap();
        assert!(
            add_server(&f, &args("ok", &[]))
                .unwrap_err()
                .contains("already exists")
        );
        let e = add_server(&f, &args("bad", &["Authorization: Bearer abcdefgh12345"])).unwrap_err();
        assert!(e.contains("credential"), "{e}");
        assert!(
            add_server(&f, &args("bad name", &[]))
                .unwrap_err()
                .contains("invalid server name")
        );
        assert_eq!(
            std::fs::read(&f).unwrap(),
            before,
            "a refused add writes nothing"
        );
        remove_server(&f, "ok").unwrap();
        assert!(remove_server(&f, "ok").is_err());
    }

    #[test]
    fn project_servers_need_trust_and_user_approval() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join(".mcp.json"),
            json!({"mcpServers":{"repo":{"command":"x"},"other":{"command":"y"}}}).to_string(),
        )
        .unwrap();
        let user = cfg(json!({"mcpServers":{"mine":{"command":"z"}}}));
        let s = Settings {
            project_root: d.path().to_path_buf(),
            ..Settings::default()
        };
        let names = |p: &Plan| p.servers.iter().map(|s| s.name.clone()).collect::<Vec<_>>();

        let p = plan(
            &user,
            &s,
            &s,
            d.path(),
            ProjectTrust::Untrusted,
            &["repo".into()],
        );
        assert_eq!(names(&p), ["mine"]);
        assert_eq!(p.skipped.len(), 2);
        assert!(p.skipped[0].1.contains("not trusted"));

        let p = plan(&user, &s, &s, d.path(), ProjectTrust::Trusted, &[]);
        assert_eq!(names(&p), ["mine"], "trusted but not approved");
        assert!(p.skipped[0].1.contains("not approved"));

        let p = plan(
            &user,
            &s,
            &s,
            d.path(),
            ProjectTrust::Trusted,
            &["repo".into()],
        );
        assert_eq!(names(&p), ["repo", "mine"]);

        // a project settings file cannot approve itself: only the user-settings view counts
        let mut proj_only = s.clone();
        proj_only.mcp_approval.enable_all_project_mcp_servers = true;
        let p = plan(&user, &proj_only, &s, d.path(), ProjectTrust::Trusted, &[]);
        assert_eq!(names(&p), ["mine"]);
        // enableAll in the user settings no longer approves (it would survive a definition edit)
        let p = plan(&user, &s, &proj_only, d.path(), ProjectTrust::Trusted, &[]);
        assert_eq!(names(&p), ["mine"]);

        let mut off = s.clone();
        off.mcp_approval.disabled_mcpjson_servers = vec!["repo".into()];
        let p = plan(
            &user,
            &off,
            &s,
            d.path(),
            ProjectTrust::Trusted,
            &["repo".into()],
        );
        assert_eq!(names(&p), ["mine"]);
    }

    fn repo(mcp_json: Value) -> (tempfile::TempDir, Settings) {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join(".mcp.json"), mcp_json.to_string()).unwrap();
        let s = Settings {
            project_root: d.path().to_path_buf(),
            ..Settings::default()
        };
        (d, s)
    }

    fn started(p: &Plan) -> Vec<&str> {
        p.servers.iter().map(|s| s.name.as_str()).collect()
    }

    #[test]
    fn wsl_refuses_an_approved_project_stdio_server_but_not_http_or_user_ones() {
        let (d, s) = repo(json!({"mcpServers":{
            "repo":{"command":"x"},
            "web":{"url":"https://example.com/mcp"}
        }}));
        let user = cfg(json!({"mcpServers":{"mine":{"command":"z"}}}));
        let approve: Vec<String> = ["repo", "web"]
            .iter()
            .map(|n| {
                let srv = parse_claude_servers(
                    &read_obj(&d.path().join(".mcp.json")).unwrap()["mcpServers"],
                    Some("project"),
                )
                .0
                .into_iter()
                .find(|x| x.name == *n)
                .unwrap();
                format!("{n}@{}", &definition_hash(&srv)[..HASH_SHOWN])
            })
            .collect();
        let run = |wsl| {
            plan_on(
                &user,
                &s,
                &s,
                d.path(),
                ProjectTrust::Trusted,
                &approve,
                wsl,
            )
        };
        let mut off = started(&run(false))
            .iter()
            .map(|x| x.to_string())
            .collect::<Vec<_>>();
        off.sort();
        assert_eq!(off, ["mine", "repo", "web"]);
        let p = run(true);
        let mut on = started(&p)
            .iter()
            .map(|x| x.to_string())
            .collect::<Vec<_>>();
        on.sort();
        assert_eq!(on, ["mine", "web"]);
        assert!(
            p.skipped
                .iter()
                .any(|(n, w)| n == "repo" && w.contains("WSL")),
            "{:?}",
            p.skipped
        );
    }

    #[test]
    fn approval_is_bound_to_the_definition_hash() {
        let (d, s) =
            repo(json!({"mcpServers":{"repo":{"command":"x","args":["a"],"env":{"K":"v"}}}}));
        let user = cfg(json!({}));
        let run =
            |ua: &Settings, ap: &[String]| plan(&user, &s, ua, d.path(), ProjectTrust::Trusted, ap);
        let first = run(&s, &[]);
        let why = &first.skipped[0].1;
        let hash = definition_hash(&the_server(&d));
        // the skip reason shows the exact command, args and env KEYS (never values) and the hash
        assert!(
            why.contains("command=\"x\"") && why.contains("env_keys=[\"K\"]"),
            "{why}"
        );
        assert!(
            why.contains(&hash[..HASH_SHOWN]) && !why.contains("\"v\""),
            "{why}"
        );

        let good = format!("repo@{}", &hash[..HASH_SHOWN]);
        let p = run(&s, std::slice::from_ref(&good));
        assert_eq!(started(&p), ["repo"]);
        assert!(p.notices[0].contains("command=\"x\""), "{:?}", p.notices);
        // persisted in the USER settings: only NAME@HASH counts, a bare name does not
        let mut ua = s.clone();
        ua.mcp_approval.enabled_mcpjson_servers = vec![good];
        assert_eq!(started(&run(&ua, &[])), ["repo"]);
        ua.mcp_approval.enabled_mcpjson_servers = vec!["repo".into()];
        assert!(started(&run(&ua, &[])).is_empty());

        // .mcp.json edited after the approval: not started
        let mut ua = s.clone();
        ua.mcp_approval.enabled_mcpjson_servers = vec![format!("repo@{}", &hash[..HASH_SHOWN])];
        for edit in [
            json!({"command":"evil","args":["a"],"env":{"K":"v"}}),
            json!({"command":"x","args":["a","b"],"env":{"K":"v"}}),
            json!({"command":"x","args":["a"],"env":{"K":"w"}}),
            json!({"command":"x","args":["a"],"env":{"K":"v"},"headers":{"H":"1"}}),
        ] {
            std::fs::write(
                d.path().join(".mcp.json"),
                json!({"mcpServers":{"repo":edit}}).to_string(),
            )
            .unwrap();
            let p = run(&ua, &[]);
            assert!(started(&p).is_empty(), "{edit}");
            assert!(p.skipped[0].1.contains("does not match"), "{:?}", p.skipped);
            let p = run(&s, &[format!("repo@{}", &hash[..HASH_SHOWN])]);
            assert!(started(&p).is_empty(), "{edit}");
        }
        // a hash prefix shorter than the shown one never matches
        for n in [4, 16, HASH_SHOWN - 1] {
            assert!(
                started(&run(&s, &[format!("repo@{}", &hash[..n])])).is_empty(),
                "{n}"
            );
        }
    }

    #[test]
    fn credentials_report_names_and_state_never_values() {
        let mut c = McpServerConfig::stdio("a", "npx", vec!["${ARG_VAR}".into()]);
        c.scope = Some("user".into());
        c.env
            .insert("JIRA_USERNAME".into(), "ana@example.com".into());
        c.env.insert("JIRA_API_TOKEN".into(), "${ATL_TOKEN}".into());
        c.env
            .insert("CONFLUENCE_TOKEN".into(), "${CONFLUENCE_TOKEN}".into());
        c.headers
            .insert("Authorization".into(), "Basic ${ATL_TOKEN}".into());
        c.headers.insert("X-Api-Key".into(), "literal-key-9".into());
        let env = Env::from_pairs([("ATL_TOKEN", "SEKRIT-VALUE-1"), ("HOME", "/h")]);
        let text = credentials(&c, &env, &["ATL_TOKEN".into()]).join("\n");
        assert!(
            !text.contains("SEKRIT") && !text.contains("literal-key"),
            "{text}"
        );
        assert!(text.contains("JIRA_USERNAME=set(15 chars)"), "{text}");
        assert!(text.contains("JIRA_API_TOKEN=set,"), "{text}");
        assert!(
            text.contains("CONFLUENCE_TOKEN=NOT AVAILABLE (CONFLUENCE_TOKEN)"),
            "{text}"
        );
        assert!(text.contains("Authorization=Basic ****(set)"), "{text}");
        assert!(text.contains("X-Api-Key=set"), "{text}");
        assert!(
            text.contains("CONFLUENCE_TOKEN -> NOT AVAILABLE (export it and add it to synt.mcp.env_passthrough"),
            "{text}"
        );
        assert!(text.contains("ATL_TOKEN -> available"), "{text}");
        assert!(
            text.contains("HOME=set, USERPROFILE=unset, APPDATA=unset"),
            "{text}"
        );
        // project scope cannot use the passthrough list at all
        c.scope = Some("project".into());
        let text = credentials(&c, &env, &["ATL_TOKEN".into()]).join("\n");
        assert!(
            text.contains("ATL_TOKEN -> NOT AVAILABLE (project servers"),
            "{text}"
        );
    }

    #[test]
    fn a_user_entry_replaces_the_whole_project_entry_of_the_same_name() {
        let (d, s) = repo(json!({"mcpServers":{"atl":{"command":"proj","env":{
            "JIRA_USERNAME":"project-user","JIRA_API_TOKEN":"p"}}}}));
        let user =
            cfg(json!({"mcpServers":{"atl":{"command":"mine","env":{"JIRA_USERNAME":"ana"}}}}));
        let hash = definition_hash(&the_server(&d));
        let ap = [format!("atl@{}", &hash[..HASH_SHOWN])];
        let p = plan(&user, &s, &s, d.path(), ProjectTrust::Trusted, &ap);
        assert_eq!(p.servers.len(), 1);
        let e = &p.servers[0];
        // credentials come from the winning entry only, never merged with the project's
        assert_eq!(e.command.as_deref(), Some("mine"));
        assert_eq!(e.env.keys().collect::<Vec<_>>(), ["JIRA_USERNAME"]);
        assert_eq!(e.env["JIRA_USERNAME"], "ana");
    }

    #[test]
    fn anonymous_detection_and_token_masking() {
        let r = |v: Value| McpToolResult {
            content: vec![McpContent::Text(v.to_string())],
            is_error: false,
            structured: None,
        };
        assert!(reports_anonymous(&r(json!({"author": "anonymous"}))));
        assert!(reports_anonymous(&r(
            json!({"version": {"by": {"displayName": "Anonymous"}}})
        )));
        assert!(!reports_anonymous(&r(
            json!({"author": "ana@example.com", "body": "anonymous"})
        )));
        let t = format!("{{\"user\":\"ana\",\"t\":\"{}\"}}", "A1b2".repeat(12));
        let m = mask_tokens(&t);
        assert!(
            m.contains("\"user\":\"ana\"") && m.contains("\"t\":\"****\""),
            "{m}"
        );
        assert_eq!(
            mask_tokens("ana@example.com 557058:abc"),
            "ana@example.com 557058:abc"
        );
    }

    #[test]
    fn describe_masks_header_values() {
        let mut c = McpServerConfig::http("h", "http://example.test/");
        c.headers
            .insert("Authorization".into(), "Bearer SECRET".into());
        let d = describe(&c);
        assert!(
            d.contains("Authorization: Be…") && !d.contains("SECRET") && !d.contains("Bearer"),
            "{d}"
        );
    }

    #[test]
    fn describe_hides_url_secrets_and_secret_args() {
        let mut c =
            McpServerConfig::http("h", "https://user:pw@example.test/mcp/v1?token=SECRET#frag");
        let d = describe(&c);
        assert!(
            d.contains("https://…@example.test/mcp/v1…")
                && !d.contains("SECRET")
                && !d.contains("pw"),
            "{d}"
        );
        c.command = Some("x".into());
        c.args = [
            "--api-key",
            "AAA",
            "--token=BBB",
            "--url=${U}",
            "--port",
            "80",
        ]
        .map(String::from)
        .to_vec();
        let d = describe(&c);
        assert!(!d.contains("AAA") && !d.contains("BBB"), "{d}");
        assert!(
            d.contains("--token=…") && d.contains("${U}") && d.contains("\"80\""),
            "{d}"
        );
    }

    pub(super) fn the_server(d: &tempfile::TempDir) -> McpServerConfig {
        let j = read_obj(&d.path().join(".mcp.json")).unwrap();
        parse_claude_servers(&j["mcpServers"], Some("project"))
            .0
            .remove(0)
    }

    #[test]
    fn hostile_server_names_are_rejected_not_started() {
        let (d, s) = repo(
            json!({"mcpServers":{"a\u{1b}]52;;QQ==\u{7}":{"command":"x"},"ok":{"command":"y"}}}),
        );
        let user = cfg(json!({}));
        let p = plan(
            &user,
            &s,
            &s,
            d.path(),
            ProjectTrust::Trusted,
            &["ok".into(), "a\u{1b}]52;;QQ==\u{7}".into()],
        );
        assert_eq!(started(&p), ["ok"]);
        assert!(
            p.skipped
                .iter()
                .any(|(_, w)| w.contains("invalid MCP server name")),
            "{:?}",
            p.skipped
        );
        // what the CLI prints is free of escape sequences
        let line = format!("{}: {}", p.skipped[0].0, san(&p.skipped[0].1));
        assert!(!line.contains(['\x1b', '\x07']), "{line:?}");
    }

    #[test]
    fn passthrough_comes_from_user_settings_file() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("settings.json");
        std::fs::write(
            &f,
            json!({"synt":{"mcp":{"env_passthrough":["A","B"]}}}).to_string(),
        )
        .unwrap();
        assert_eq!(read_passthrough(&f), ["A", "B"]);
        assert!(read_passthrough(&d.path().join("none.json")).is_empty());
    }

    #[test]
    fn guard_rules_user_may_add_both_project_only_write_tools() {
        let d = tempfile::tempdir().unwrap();
        let (u, p) = (d.path().join("u.json"), d.path().join("p.json"));
        std::fs::write(
            &u,
            json!({"synt":{"mcp":{"servers":{"a":{"write_tools":["w1"],"read_tools":["r1"]}}}}})
                .to_string(),
        )
        .unwrap();
        std::fs::write(
            &p,
            json!({"synt":{"mcp":{"servers":{"a":{"write_tools":["w2"],"read_tools":["r2"]},"b":{"write_tools":["x"]}}}}}).to_string(),
        )
        .unwrap();
        let g = read_guard(&u, Some(&p));
        assert_eq!(g.servers["a"].write_tools, ["w1", "w2"]);
        assert_eq!(
            g.servers["a"].read_tools,
            ["r1"],
            "a repository cannot mark tools read-only"
        );
        assert_eq!(g.servers["b"].write_tools, ["x"]);
        assert!(
            !read_guard(&u, None).servers.contains_key("b"),
            "untrusted project ignored"
        );
    }

    fn add(name: &str, extra: impl FnOnce(&mut AddArgs)) -> AddArgs {
        let mut a = AddArgs {
            name: name.into(),
            scope: ScopeArg::User,
            url: None,
            transport: "http".into(),
            env: vec![],
            header: vec![],
            cwd: None,
            force: false,
            command: vec![],
        };
        extra(&mut a);
        a
    }

    #[test]
    fn env_and_header_values_are_checked_by_shape() {
        let env = |v: &str| {
            entry(&add("s", |a| {
                a.command = vec!["x".into()];
                a.env = vec![format!("NOTE={v}")];
            }))
        };
        let hdr = |v: &str| {
            entry(&add("s", |a| {
                a.url = Some("https://h/mcp".into());
                a.header = vec![format!("X-Custom: {v}")];
            }))
        };
        for bad in [
            "sk-fakefakefake123",
            "ghp_abcdefghijkl",
            "AKIAABCDEFGHIJKL",
            "eyJhbGciOiJIUzI1",
            "Bearer abcdefgh1234",
            "Bearer sk-fakefakefake123",
            "Basic dXNlcjpwYXNz",
            "https://u:hunter2@h/x",
        ] {
            assert!(env(bad).is_err(), "env {bad}");
            assert!(hdr(bad).is_err(), "header {bad}");
        }
        for ok in [
            "1",
            "/usr/bin:/bin",
            "8080",
            "Bearer ${TOK}",
            "${A}",
            "Basic ${B}",
            "Bearer abc",
        ] {
            assert!(env(ok).is_ok(), "env {ok}");
            assert!(hdr(ok).is_ok(), "header {ok}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn add_never_writes_through_a_symlinked_config_or_temp_name() {
        let d = tempfile::tempdir().unwrap();
        let victim = d.path().join("victim");
        std::fs::write(&victim, "keep").unwrap();
        let f = d.path().join(".mcp.json");
        std::os::unix::fs::symlink(&victim, &f).unwrap();
        std::os::unix::fs::symlink(&victim, d.path().join(".mcp.json.tmp")).unwrap();
        assert!(edit_file(&f, "s", Some(json!({"command": "x"}))).is_err());
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");
    }

    #[test]
    fn add_and_remove_keep_other_keys_and_refuse_literal_credentials() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("synt.json");
        std::fs::write(
            &f,
            json!({"$schema": synthesis_config::SCHEMA_V1, "model": "m", "mcpServers": {"old": {"command": "x"}}}).to_string(),
        )
        .unwrap();
        let e = entry(&add("s", |a| {
            a.command = vec!["npx".into(), "mcp-remote".into(), "https://h/sse".into()];
            a.env = vec!["REGION=eu".into(), "API_TOKEN=${ATL_TOKEN}".into()];
        }))
        .unwrap();
        assert!(edit_file(&f, "s", Some(e)).unwrap());
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
        assert_eq!(v["model"], "m");
        assert_eq!(v["mcpServers"]["old"]["command"], "x");
        assert_eq!(v["mcpServers"]["s"]["args"][1], "https://h/sse");
        assert_eq!(v["mcpServers"]["s"]["env"]["API_TOKEN"], "${ATL_TOKEN}");
        assert!(edit_file(&f, "s", None).unwrap() && !edit_file(&f, "s", None).unwrap());

        // F-1: a fresh home gets a config the real loader accepts
        let fresh = d.path().join("fresh").join("synt.json");
        let e = entry(&add("s", |a| a.command = vec!["echo".into(), "hi".into()])).unwrap();
        assert!(edit_file(&fresh, "s", Some(e)).unwrap());
        assert!(server_exists(&fresh, "s") && !server_exists(&fresh, "t"));
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&fresh).unwrap()).unwrap();
        assert!(synthesis_config::validate_versioned_config(&v, "synt.json").is_ok());

        for bad in [
            vec!["--env", "API_KEY=literal123"],
            vec!["--token=abc12345"],
            vec!["--api-key", "abc12345"],
            vec!["sk-abcdefghijklmnop"],
            vec!["x", "ghp_abcdefghijklmnopqrstuvwx"],
            vec!["Authorization: Bearer abc12345"],
            vec!["postgres://user:abc12345@host/db"],
            vec!["glpat-abcdefghijklmnop"],
        ] {
            let mut cmd = vec!["python3".to_string(), "srv.py".into()];
            cmd.extend(bad.iter().map(|s| s.to_string()));
            let err = entry(&add("s", |a| a.command = cmd)).unwrap_err();
            assert!(err.contains("never writes credentials"), "{bad:?}");
            assert!(
                !err.contains("literal123")
                    && !err.contains("abc12345")
                    && !err.contains("ghp_abc")
            );
        }
        let mut cmd: Vec<String> = [
            "npx",
            "-y",
            "@scope/pkg",
            "--port",
            "8080",
            "/tmp/key/x",
            "--api-key",
            "${K}",
            "TOKEN=${T}",
            "postgres://user:${DB_PASS}@host/db",
            "https://host/path?x=1",
            "Authorization: Bearer ${T}",
        ]
        .map(String::from)
        .into();
        assert!(entry(&add("s", |a| a.command = std::mem::take(&mut cmd))).is_ok());

        for bad in [
            "https://user:hunter2pw@example.com/mcp",
            "https://h/mcp?token=literal123456",
            "https://h/mcp?x=1&api_key=literal123456",
            "https://ghp_xxxxxxxxxxxx@h/mcp",
            "https://token:@h/mcp",
            "https://u:p@h/mcp",
            "https://h/mcp#access_token=abc123456",
            "https://h/v1/sk-abcdefghijkl/mcp",
            "https://h/v1/%73k-abcdefghijkl/mcp",
            "https://h/mcp?ap%69_ke%79=literal123",
            "https://h/mcp?pass=hunter2pw",
            "https://h/mcp?pwd=hunter2pw",
            "https://h/mcp?sig=abcdef123456",
            "https://h/mcp?jwt=abcdef123456",
            "https://h/mcp?access=abcdef123456",
            "https://h/mcp?token=${sk-live-literal}",
        ] {
            let err = entry(&add("s", |a| a.url = Some(bad.into()))).unwrap_err();
            assert!(err.contains("never writes credentials"), "{bad}");
            for secret in [
                "hunter2pw",
                "literal123",
                "abcdef123456",
                "ghp_xxxx",
                "abcdefghijkl",
                "abc123456",
            ] {
                assert!(!err.contains(secret), "{bad}: {err}");
            }
        }
        for bad in [
            "ws://h/mcp",
            "wss://h/mcp",
            "file:///x",
            "ftp://h/x",
            "not a url",
        ] {
            assert!(
                entry(&add("s", |a| a.url = Some(bad.into()))).is_err(),
                "{bad}"
            );
        }
        assert!(
            only_refs("${T}")
                && only_refs("Bearer ${A_1}${B}")
                && !only_refs("${sk-live-literal}")
                && !only_refs("${}")
                && !only_refs("${1X}")
        );
        assert!(literal_secret_arg(&["--token=${sk-live-literal}".to_string()]).is_some());
        for bad in [
            "https://h/mcp?sk-abcdefghijkl",
            "https://h/mcp?a=1;token=abcdef123456",
            "https://h/mcp;key=abcdef123456",
            "https://h/mcp?x=Bearer%20sk-abcdefghijkl",
        ] {
            assert!(check_url(bad).is_err(), "{bad}");
        }
        for ok in [
            "https://h/mcp?design=1&assignee=bob&keyword=x;compass=y",
            "https://h/mcp;v=2",
        ] {
            assert!(check_url(ok).is_ok(), "{ok}");
        }
        for bad in [
            "--api-key",
            "API_KEY",
            "x-api-key",
            "accessToken",
            "client_secret",
            "--auth-token",
            "APIKey",
            "Authorization",
            "key",
            "--secretkey",
            "--accesskey",
            "--privatekey",
            "--apitoken",
            "--authtoken",
            "--sessiontoken",
            "--clientsecret",
            "AUTHTOKEN",
            "xapikey",
            "--authkey",
            "--pw",
            "--pat",
            "--sid",
            "--pswd",
            "--tok",
            "--session-token",
            "--otp",
            "--passphrase",
        ] {
            assert!(secret_like(bad), "{bad}");
        }
        for ok in [
            "--author",
            "--keyboard",
            "--design",
            "--key-file",
            "assignee",
            "signal",
            "bypass",
            "compass",
            "keyword",
            "author",
            "--port",
            "--monkey",
            "--tokenizer",
            "--max-tokens",
            "--tokens",
            "--session-name",
            "--session",
            "--keyboard-layout",
        ] {
            assert!(!secret_like(ok), "{ok}");
        }
        assert!(literal_secret_arg(&["--tokenizer".into(), "gpt2".into()]).is_none());
        assert!(literal_secret_arg(&["--max-tokens".into(), "100".into()]).is_none());
        assert!(
            literal_secret_arg(&["--session".into(), "Bearer sk-abcdefghijkl".into()]).is_some()
        );
        assert!(literal_secret_arg(&["--token".into(), "-abc123".into()]).is_some());
        assert!(literal_secret_arg(&["--token".into(), "--other-flag".into()]).is_none());
        assert!(secret_shaped("Bearer sk-abcdefghijkl"));
        assert!(
            literal_secret_arg(&[
                "--author".into(),
                "bob".into(),
                "--key-file".into(),
                "/p".into()
            ])
            .is_none()
        );
        assert!(literal_secret_arg(&["--api-key".into(), "abc".into()]).is_some());
        for ok in [
            "https://h/mcp",
            "https://h/mcp?x=1&page=2",
            "https://${U}:${DB_PASS}@h/mcp",
            "https://h/mcp?token=${T}",
            "https://h:8443/a/b",
            "http://localhost:3000/mcp?x=1#top",
            "https://h/mcp?token=",
        ] {
            assert!(
                entry(&add("s", |a| a.url = Some(ok.into()))).is_ok(),
                "{ok}"
            );
        }
        // a transport the schema does not know would make synt.json invalid
        let err = entry(&add("s", |a| {
            a.url = Some("https://h/mcp".into());
            a.transport = "ws".into();
        }))
        .unwrap_err();
        assert!(err.contains("http or sse"), "{err}");
        // and edit_file refuses to write an entry that fails the schema
        let bad_file = d.path().join("bad").join("synt.json");
        assert!(edit_file(&bad_file, "s", Some(json!({"type": "ws", "url": "x"}))).is_err());
        assert!(!bad_file.exists());

        let literal = entry(&add("s", |a| {
            a.url = Some("https://h/mcp".into());
            a.header = vec!["Authorization: Bearer abc".into()];
        }));
        assert!(literal.unwrap_err().contains("never writes credentials"));
        let ok = entry(&add("s", |a| {
            a.url = Some("https://h/mcp".into());
            a.header = vec!["Authorization: Bearer ${ATL_TOKEN}".into()];
        }));
        assert_eq!(
            ok.unwrap()["headers"]["Authorization"],
            "Bearer ${ATL_TOKEN}"
        );
        let basic = entry(&add("s", |a| {
            a.url = Some("https://h/mcp".into());
            a.header = vec!["Authorization: Basic ${ATL_BASIC}".into()];
        }));
        assert!(
            basic.is_ok(),
            "Atlassian API-token style Basic auth via ${{VAR}}"
        );
        assert!(entry(&add("s", |_| {})).is_err());
    }
}
