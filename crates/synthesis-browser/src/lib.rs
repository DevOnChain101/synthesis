//! Browser runtime (R6): a headless Chrome-family browser driven over a minimal own CDP client.
//! One [`BrowserRuntime`] per Synthesis session: its own process, temp profile and browser context.
//! Everything derived from a page is returned as [`UntrustedText`]. See SPIKE.md for the design.

mod capture;
mod cdp;
mod discover;
mod error;
mod input;
mod mouse;
pub mod payment;
mod policy;
pub mod profile;
mod redact;
mod screencast;
pub mod secret;
mod snapshot;
mod untrusted;

pub use capture::{ConsoleMessage, JsException, NetworkRequest};
pub use discover::{Os, candidates, discover};
pub use error::{BrowserError, Result};
pub use input::{ALT, CTRL, MAX_TEXT, META, PageButton, PageInput, SHIFT};
pub use mouse::{MAX_WHEEL, MouseOp, MouseTarget};
pub use policy::{Origin, Resolver, UrlPolicy, loopback_target};
pub use redact::{MASK_MIN, mask_secret, redact_text, redact_url};
pub use screencast::{Frame, FrameMeta, FrameStream, decode_bgra};
pub use untrusted::UntrustedText;

use base64::Engine;
use capture::Logs;
use cdp::{Cdp, CdpEvent};
use process_wrap::tokio::{ChildWrapper, CommandWrap};
use serde_json::{Value, json};
use snapshot::RefTable;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use synthesis_config::Env;
use tokio::sync::broadcast;
use tokio::task::JoinHandle;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The headless browser's display scale: the sharpest scale the live view can ask for.
const HOST_SCALE: u32 = 2;
/// JPEG quality of the live view (70 left visible ringing around text).
const VIEW_QUALITY: u32 = 90;

#[derive(Clone, Debug)]
pub struct BrowserOptions {
    /// Where screenshots are written (kept after `close`, unlike the profile).
    pub artifact_dir: PathBuf,
    pub policy: UrlPolicy,
    /// Passes `--no-sandbox`. Only for containers where Chrome's sandbox cannot start (for
    /// example running as root in Docker). Off by default; never enable it for untrusted sites
    /// on a normal workstation.
    pub no_sandbox: bool,
    pub viewport: (u32, u32),
    pub transport: Transport,
    pub launch_timeout: Duration,
    pub navigation_timeout: Duration,
    /// Extra Chrome command-line flags (tests: `--host-resolver-rules`). Host-controlled, never
    /// from the agent; flags such as `--disable-web-security` would void the policy.
    pub chrome_args: Vec<String>,
    /// Capacity of the CDP event broadcast. If a page floods events past it, the session is
    /// torn down (fail closed); lowering it is for tests.
    pub event_capacity: usize,
    /// `false` opens a visible window (the login hand-off to a person). Default: headless.
    pub headless: bool,
    /// A persistent user-data-dir from `profile::create`/`existing` instead of a temp profile.
    /// The default browser context is used (cookies survive), the directory is locked while the
    /// browser runs and is never deleted.
    pub profile: Option<PathBuf>,
    /// The browser the person chose (`synt.browser.path`); `SYNT_BROWSER_PATH` wins over it.
    /// Unset: the standard locations.
    pub executable: Option<PathBuf>,
}

/// How the CDP connection is made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transport {
    /// `--remote-debugging-pipe`: no TCP port exists, only the two pipes held by this process.
    /// Unix only (Chrome on Windows wants raw handles, which needs `unsafe` to hand over).
    Pipe,
    /// `--remote-debugging-port=0` on 127.0.0.1: any local process can reach the port.
    Tcp,
}

impl Default for Transport {
    fn default() -> Self {
        if cfg!(unix) { Self::Pipe } else { Self::Tcp }
    }
}

impl BrowserOptions {
    pub fn new(artifact_dir: impl Into<PathBuf>) -> Self {
        Self {
            artifact_dir: artifact_dir.into(),
            policy: UrlPolicy::default(),
            no_sandbox: false,
            viewport: (1280, 800),
            transport: Transport::default(),
            launch_timeout: Duration::from_secs(60), // cold Chrome on a loaded CI runner is slow
            navigation_timeout: Duration::from_secs(30),
            chrome_args: vec![],
            event_capacity: 8192,
            headless: true,
            profile: None,
            executable: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitUntil {
    DomContentLoaded,
    Load,
    NetworkIdle,
}

#[derive(Clone, Debug)]
pub enum WaitFor {
    Text(String),
    Selector(String),
    NetworkIdle,
    Sleep(Duration),
}

#[derive(Clone, Debug)]
pub struct PageInfo {
    pub url: UntrustedText,
    pub title: UntrustedText,
}

#[derive(Clone, Debug)]
pub struct PageSnapshot {
    pub page: PageInfo,
    /// Compact accessibility tree; interactive nodes carry `[ref=eN]`.
    pub tree: UntrustedText,
    pub truncated: bool,
}

#[derive(Clone, Debug)]
pub struct TabInfo {
    pub index: usize,
    /// The browser's own id of the page (not page content): the person's pane sends it back with a tab action, so
    /// an action meant for one tab is refused when the list changed and another tab sits at that index.
    pub id: String,
    pub page: PageInfo,
    pub active: bool,
}

#[derive(Clone, Debug)]
pub struct Screenshot {
    pub png: Vec<u8>,
    pub path: PathBuf,
}

/// Where an action landed: a point in CSS pixels of the viewport, and the viewport size (`w` x `h`) it is
/// measured in. Position only; it never carries text.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Spot {
    pub x: f64,
    pub y: f64,
    pub w: u32,
    pub h: u32,
}

/// Tabs the person's pane may have open at once.
const PERSON_MAX_TABS: usize = 12;

struct Tab {
    session: String,
    refs: Mutex<RefTable>,
    /// The isolated world of `typing_blocked` (execution context id), made once and renewed when it is gone.
    input_world: Mutex<Option<i64>>,
    /// Where the agent's mouse last was (`mouse.rs`).
    mouse: Mutex<Option<(f64, f64)>>,
    /// One mouse action at a time per tab, and the button an unfinished one holds (`mouse.rs`).
    mouse_lock: tokio::sync::Mutex<()>,
    pressed: Mutex<mouse::Held>,
}

#[derive(Default)]
struct Tabs {
    attached: HashMap<String, Arc<Tab>>,
    current: Option<String>,
    /// Page target ids in creation order. `Target.getTargets` order is not stable, so tab
    /// indices are derived from this list (popups are appended when first seen).
    order: Vec<String>,
}

/// The page viewport that follows the person's pane (spec 2.3): `width` x `height` CSS pixels at `scale` device
/// pixels per CSS pixel, so the screencast frame is exactly `pixels()` big and is drawn 1:1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewMetrics {
    pub width: u32,
    pub height: u32,
    pub scale: f64,
}

impl ViewMetrics {
    /// The smallest viewport a pane asks for, and the largest side of a frame (the consumer's decode cap).
    pub const MIN_SIDE: u32 = 100;
    pub const MAX_PIXELS: u32 = 4096;

    /// From the pane's logical size and the window's scale factor. The size is floored, then clamped to
    /// `MIN_SIDE..=MAX_PIXELS`; the scale to `1..=4` and further down so the frame never exceeds `MAX_PIXELS`
    /// (the layout keeps the pane's size, only the sharpness gives). `None` for a size that is not a positive
    /// finite number.
    pub fn fit(w: f64, h: f64, scale: f64) -> Option<Self> {
        if ![w, h, scale].iter().all(|v| v.is_finite() && *v > 0.0) {
            return None;
        }
        let side = |v: f64| (v.floor() as u32).clamp(Self::MIN_SIDE, Self::MAX_PIXELS);
        let (width, height) = (side(w), side(h));
        let cap = f64::from(Self::MAX_PIXELS) / f64::from(width.max(height));
        Some(Self {
            width,
            height,
            scale: scale.clamp(1.0, 4.0).min(cap),
        })
    }

    /// The frame size Chrome is asked for (device pixels).
    pub fn pixels(&self) -> (u32, u32) {
        let px = |v: u32| ((f64::from(v) * self.scale).round() as u32).min(Self::MAX_PIXELS);
        (px(self.width), px(self.height))
    }
}

/// What a window that only SHOWS the browser (the desktop pane) may do with it: the live view, navigation under the
/// policy, tabs. No snapshot, screenshot, click, fill, console or network access: those stay with the agent's tools.
#[derive(Clone)]
pub struct PageView(Arc<BrowserRuntime>);

impl PageView {
    pub fn new(rt: Arc<BrowserRuntime>) -> Self {
        Self(rt)
    }
    pub async fn view(&self, on: bool, max_w: u32, max_h: u32) -> Result<()> {
        self.0.view(on, max_w, max_h).await
    }
    /// The live view with the page viewport following the pane (see [`BrowserRuntime::view_fit`]).
    pub async fn view_fit(&self, on: bool, m: ViewMetrics) -> Result<()> {
        self.0.view_fit(on, m).await
    }
    pub fn frames(&self) -> FrameStream {
        self.0.frames()
    }
    pub fn policy(&self) -> &UrlPolicy {
        self.0.policy()
    }
    pub async fn navigate(&self, url: &str, until: WaitUntil) -> Result<PageInfo> {
        self.0.navigate_as(url, until, true).await
    }
    pub async fn back(&self) -> Result<PageInfo> {
        self.0.history(-1, true).await
    }
    pub async fn forward(&self) -> Result<PageInfo> {
        self.0.history(1, true).await
    }
    pub async fn reload(&self) -> Result<PageInfo> {
        self.0.reload_as(true).await
    }
    /// URLs and titles come redacted (`redact_url`, `redact_text`), as for the agent.
    pub async fn tabs(&self) -> Result<Vec<TabInfo>> {
        self.0.tabs().await
    }
    /// Tabs the person's pane may have open at once (the agent's own `new_tab` has no such cap).
    pub const MAX_TABS: usize = PERSON_MAX_TABS;

    /// The person's tab actions are refused (never queued) while a tool call of the agent is in flight, and the
    /// check is made again right before each change (see `not_busy`): the agent's current tab must
    /// not change under a call. `id` is the tab's [`TabInfo::id`] from the list the person saw: another tab at that
    /// index (the list changed) is refused.
    pub async fn select_tab(&self, index: usize, id: &str) -> Result<()> {
        self.0.select_tab_as(index, Some(id), true).await
    }
    /// A new tab that becomes current (the caller re-arms the view). A `url` is checked like the person's own
    /// navigation BEFORE the tab exists and loads in that very tab; without one the tab is `about:blank`.
    pub async fn new_tab(&self, url: Option<&str>) -> Result<PageInfo> {
        self.0.new_tab_as(url, true).await
    }
    /// Closes a tab; the last one stays (a browser without a tab has nothing to show).
    pub async fn close_tab(&self, index: usize, id: &str) -> Result<()> {
        self.0.close_tab_as(index, Some(id), true).await
    }
    /// The person's click, wheel, key or paste in the pane. It is input, not navigation: a link it follows meets
    /// the same network policy as any page-made navigation (no person grant).
    pub async fn input(&self, ev: PageInput) -> Result<()> {
        self.0.input(ev).await
    }
}

pub struct BrowserRuntime {
    cdp: Arc<Cdp>,
    opts: BrowserOptions,
    context_id: String,
    logs: Arc<Mutex<Logs>>,
    tabs: Mutex<Tabs>,
    child: tokio::sync::Mutex<Option<Box<dyn ChildWrapper>>>,
    profile: Mutex<Option<tempfile::TempDir>>,
    events: JoinHandle<()>,
    /// Set when events were dropped (`Lagged`): the post-connect IP check can no longer be
    /// trusted, so the context is destroyed and the runtime refuses further use.
    compromised: Arc<AtomicBool>,
    pid: u32,
    shots: AtomicU32,
    /// Held while a persistent profile is in use (released on drop or close).
    profile_lock: Mutex<Option<profile::ProfileLock>>,
    /// Where `fill_secret` last typed: (tab session, document id, value too short to mask).
    /// Armed capture guards: (tab session, document id) -> a value too short to mask was typed.
    /// Armed BEFORE the fill is sent and kept whatever happens to the call.
    filled: Mutex<HashMap<(String, String), bool>>,
    /// A secret was typed with `fill_secret` at some point of this runtime (never cleared).
    secret_typed: AtomicBool,
    /// Serialises `view` so activate + startScreencast of two calls cannot interleave.
    view_lock: tokio::sync::Mutex<()>,
    /// The tab (session) whose viewport follows the person's pane, and how: the agent's own capture puts the
    /// configured viewport back around itself.
    fitted: Mutex<Option<(String, ViewMetrics)>>,
    /// Tool calls of the agent in flight (`agent_busy`).
    agent_busy: AtomicUsize,
}

/// The page URL, or `"!"` when the page has a password field (open shadow roots, same-origin frames).
const CREDENTIALED_JS: &str = r#"(()=>{const q=r=>{if(r.querySelector('input[type=password]'))return true;for(const e of r.querySelectorAll('*'))if(e.shadowRoot&&q(e.shadowRoot))return true;return false};try{if(q(document))return '!';for(const f of document.querySelectorAll('iframe,frame')){let d=null;try{d=f.contentDocument}catch(e){}if(d&&q(d))return '!'}}catch(e){return '!'}return location.href})()"#;

/// Evaluates to `{mask, restore}`, run in an ISOLATED world (the page's scripts see neither it nor the saved
/// values, which live only in this closure, and cannot have replaced the DOM getters it uses). `mask` shows
/// password-like inputs and textareas (`type=password`, `autocomplete` current/new-password/one-time-code, a name
/// or id with pass/pwd/otp: so a show-password toggle is covered) as `***`, without events; it can be called again
/// after a re-render. `restore` puts back what is still masked. Open shadow roots and same-origin frames are walked.
/// The script is a constant: no secret value ever goes into the page.
const MASKER_JS: &str = r#"(()=>{const saved=new Map();
const hit=e=>e.value&&!/^(checkbox|radio|submit|button|reset|file|image|hidden|range|color)$/.test(e.type)&&(e.type==='password'||/(^|\s)(current-password|new-password|one-time-code)(\s|$)/i.test(e.getAttribute('autocomplete')||'')||/pass|pwd|otp/i.test((e.getAttribute('name')||'')+' '+(e.getAttribute('id')||'')));
const walk=r=>{for(const e of r.querySelectorAll('*')){if(/^(INPUT|TEXTAREA)$/i.test(e.tagName)&&hit(e)){const s=saved.get(e);if(!s||e.value!==s[1]){const v=e.value;try{e.value='***';saved.set(e,[v,e.value])}catch(_){}}}if(e.shadowRoot)walk(e.shadowRoot);if(/^I?FRAME$/i.test(e.tagName)){try{if(e.contentDocument)walk(e.contentDocument)}catch(_){}}}};
return {mask(){walk(document)},restore(){for(const [e,[v,m]] of saved){try{if(e.value===m)e.value=v}catch(_){}}saved.clear()}}})()"#;

/// A masker installed in a page. Dropped while still armed (the tool call was cancelled or timed out), it
/// restores the fields on a task of its own.
struct Masker {
    cdp: Arc<Cdp>,
    session: String,
    object: String,
    armed: bool,
}

impl Masker {
    fn call(&self, method: &str) -> impl Future<Output = Result<()>> + Send + 'static {
        let (cdp, session) = (self.cdp.clone(), self.session.clone());
        let params = json!({
            "objectId": self.object,
            "functionDeclaration": format!("function(){{this.{method}()}}"),
        });
        async move {
            let r = cdp
                .send(Some(&session), "Runtime.callFunctionOn", params)
                .await?;
            match r.get("exceptionDetails") {
                Some(_) => Err(BrowserError::Page(
                    "masking the page's fields failed".into(),
                )),
                None => Ok(()),
            }
        }
    }

    async fn restore(mut self) {
        // a document that is gone has nothing left to restore
        let _ = self.call("restore").await;
        self.armed = false;
    }
}

impl Drop for Masker {
    fn drop(&mut self) {
        if self.armed
            && let Ok(rt) = tokio::runtime::Handle::try_current()
        {
            rt.spawn(self.call("restore"));
        }
    }
}

/// `"!"` (a password field) or a URL that carries userinfo or a secret-named query/fragment value.
fn url_credentialed(url: &str) -> bool {
    url == "!" || redact_url(url) != url
}

/// Held for the length of one agent tool call.
pub struct AgentBusy<'a>(&'a AtomicUsize);

impl Drop for AgentBusy<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The focused element (through open shadow roots) is a password, one-time-code, card or PIN-like field (by type,
/// `autocomplete`, name, id, label), a custom element (its shadow root may be closed) or a frame/embed the
/// script cannot look into: `true`. Only a plain `false` lets a key through.
const TYPING_BLOCKED_JS: &str = r#"(()=>{let e=document.activeElement;while(e&&e.shadowRoot&&e.shadowRoot.activeElement)e=e.shadowRoot.activeElement;if(!e)return false;const t=e.tagName||'';if(/^(IFRAME|FRAME|EMBED|OBJECT)$/.test(t)||t.includes('-'))return true;const g=n=>((e.getAttribute&&e.getAttribute(n))||'').toLowerCase();if(t!=='INPUT'&&t!=='TEXTAREA')return false;if(e.type==='password'||/(^|\s)(cc-[a-z-]+|one-time-code|current-password|new-password)(\s|$)/.test(g('autocomplete')))return true;return /pass|pwd|otp|cvv|cvc|card|secret|(^|[^a-z])pin([^a-z]|$)/.test(g('name')+' '+(e.id||'').toLowerCase()+' '+g('inputmode')+' '+g('aria-label'))})()"#;

impl Drop for BrowserRuntime {
    fn drop(&mut self) {
        self.cdp.screencast.close();
        self.events.abort(); // the child itself is killed by KillOnDrop, the profile by TempDir
        // KillOnDrop signals only the leader: Chrome's helpers (renderers, GPU, crashpad) would live on
        // until they notice the dead pipe, which on a loaded machine takes tens of seconds. `close` did
        // not run (it takes the child), so kill the group too.
        #[cfg(unix)]
        if self.child.get_mut().is_some() {
            kill_group(self.pid);
        }
    }
}

fn spawn_events(
    cdp: &Arc<Cdp>,
    logs: Arc<Mutex<Logs>>,
    policy: UrlPolicy,
    context_id: String,
    compromised: Arc<AtomicBool>,
) -> JoinHandle<()> {
    let mut rx = cdp.subscribe();
    let weak = Arc::downgrade(cdp);
    tokio::spawn(async move {
        // Sessions the browser-level auto-attach handed us (popups, iframes, workers, and a second
        // session on every tab's own page target). Their Network events feed the rebinding check
        // only: a tab target has its own logging session, so logging both duplicates every request.
        let mut children = std::collections::HashSet::<String>::new();
        loop {
            let ev = match rx.recv().await {
                Ok(ev) => ev,
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    // A dropped `Network.responseReceived` is a dropped DNS-rebinding check.
                    // Fail closed: destroy every page and worker of the context (that also
                    // stops in-flight loads), and kill the browser if even that fails.
                    compromised.store(true, Ordering::SeqCst);
                    if let Some(cdp) = weak.upgrade() {
                        let ctx = context_id.clone();
                        tokio::spawn(async move {
                            let r = cdp
                                .send(
                                    None,
                                    "Target.disposeBrowserContext",
                                    json!({"browserContextId": ctx}),
                                )
                                .await;
                            if r.is_err() {
                                let _ = cdp.send(None, "Browser.close", json!({})).await;
                            }
                        });
                    }
                    continue;
                }
                Err(broadcast::error::RecvError::Closed) => break,
            };
            if let (true, Some(s)) = (
                ev.method == "Target.detachedFromTarget",
                ev.params["sessionId"].as_str(),
            ) {
                children.remove(s);
            }
            if ev.method == "Target.attachedToTarget" {
                // Every attach except our own `attachToTarget` of a tab (a `page` that is not paused).
                // Iframes and workers are always children (Chrome reports an iframe as not paused).
                let own_tab = ev.params["targetInfo"]["type"] == "page"
                    && ev.params["waitingForDebugger"].as_bool() != Some(true);
                if let (Some(s), false) = (ev.params["sessionId"].as_str(), own_tab) {
                    children.insert(s.to_owned());
                }
                if let (Some(s), Some(t), "page") = (
                    ev.params["sessionId"].as_str(),
                    ev.params["targetInfo"]["targetId"].as_str(),
                    ev.params["targetInfo"]["type"].as_str().unwrap_or(""),
                ) {
                    policy.alias(s, t);
                }
                if let Some(cdp) = weak.upgrade() {
                    tokio::spawn(secure_child(cdp, ev.params));
                }
                continue;
            }
            if ev.method == "Network.responseReceived" {
                let remote = ev.params["response"]["remoteIPAddress"].as_str();
                let url = ev.params["response"]["url"].as_str().unwrap_or("");
                let origin = policy.origin_for(ev.session_id.as_deref(), p_document(&ev.params));
                if remote.is_some_and(|ip| policy.remote_ip_denied(ip, url, &origin)) {
                    // Chrome connected to a private address although our DNS check passed
                    // (rebinding / own resolver). The request was already sent; drop the page.
                    if let (Some(cdp), Some(session)) = (weak.upgrade(), ev.session_id.clone()) {
                        let frame = ev.params["frameId"].clone();
                        let document = ev.params["type"] == "Document";
                        tokio::spawn(async move {
                            let s = Some(session.as_str());
                            let _ = cdp.send(s, "Page.stopLoading", json!({})).await;
                            if document {
                                let _ = cdp
                                    .send(
                                        s,
                                        "Page.navigate",
                                        json!({"url": "about:blank", "frameId": frame}),
                                    )
                                    .await;
                            }
                        });
                    }
                }
            }
            // a top-level commit decides whether this tab shows a page the person opened on loopback
            if ev.method == "Page.frameNavigated"
                && ev.params["frame"].get("parentId").is_none()
                && let (Some(s), Some(u)) = (&ev.session_id, ev.params["frame"]["url"].as_str())
            {
                policy.committed(s, u);
            }
            if ev.method != "Fetch.requestPaused" {
                let child_net = ev.method.starts_with("Network.")
                    && ev.session_id.as_ref().is_some_and(|s| children.contains(s));
                if !child_net {
                    lock(&logs).handle(&ev);
                }
                continue;
            }
            // Every request (redirect hops, iframes, subresources) passes the URL policy.
            let p = &ev.params;
            let (Some(rid), Some(url)) = (p["requestId"].as_str(), p["request"]["url"].as_str())
            else {
                continue;
            };
            let document = p["resourceType"] == "Document";
            if let (Some(cdp), Some(session)) = (weak.upgrade(), ev.session_id.clone()) {
                let origin = policy.origin_for(Some(&session), document);
                let (rid, url, policy) = (rid.to_owned(), url.to_owned(), policy.clone());
                tokio::spawn(async move {
                    let verdict = policy.check_resolved(&url, document, &origin).await;
                    if verdict.is_ok() {
                        policy.note_reach(&url, &origin);
                    }
                    let _ = match verdict {
                        Ok(()) => {
                            cdp.send(
                                Some(&session),
                                "Fetch.continueRequest",
                                json!({"requestId": rid}),
                            )
                            .await
                        }
                        Err(_) => {
                            cdp.send(
                                Some(&session),
                                "Fetch.failRequest",
                                json!({"requestId": rid, "errorReason": "BlockedByClient"}),
                            )
                            .await
                        }
                    };
                });
            }
        }
    })
}

/// `Network.responseReceived` of a document (main frame or iframe).
fn p_document(params: &Value) -> bool {
    params["type"] == "Document"
}

/// Schemes the policy refuses outright, blocked at the network layer in every session.
/// Neither this nor `Fetch` sees WebSocket handshakes in Chrome 156 (verified: the handshake
/// reaches the server with `ws://*` blocked), hence `NO_SOCKETS` as well.
const BLOCKED_URLS: [&str; 4] = ["ws://*", "wss://*", "ftp://*", "blob:*"];

/// WebSocket/WebTransport constructors are replaced in every document and worker, and every document gets a
/// `<meta>` CSP `connect-src http: https: data:` (`ws:` is not matched by `http:`), which child documents
/// (srcdoc, about:blank) inherit at creation: that covers the sandboxed srcdoc iframe Chrome attaches
/// unpaused, whose first script runs before the constructor replacement. shortcut: script-level (a meta
/// CSP cannot be added from the network layer in Chrome 156: `Fetch.continueResponse` ignores header
/// overrides on navigations and `fulfillRequest` drops the remote address the rebinding check needs); a
/// Chrome that exposes handshakes to Fetch should replace it. Nothing may call `Page.setBypassCSP`.
const NO_SOCKETS: &str = "(()=>{for(const k of['WebSocket','WebTransport'])if(k in globalThis)Object.defineProperty(globalThis,k,{value:function(){throw new DOMException('blocked by URL policy','SecurityError')},writable:false,configurable:false})})();if(typeof document!=='undefined'){const add=()=>{const m=document.createElementNS('http://www.w3.org/1999/xhtml','meta');m.httpEquiv='Content-Security-Policy';m.content='connect-src http: https: data:';(document.head||document.documentElement).appendChild(m)};if(document.documentElement)add();else new MutationObserver((_,o)=>{if(document.documentElement){o.disconnect();add()}}).observe(document,{childList:true})}";

/// Installs the URL policy hooks on one session and makes it hand out new children paused.
async fn enable_policy(cdp: &Cdp, session: &str, evaluate: bool) -> Result<()> {
    let s = Some(session);
    cdp.send(
        s,
        "Fetch.enable",
        json!({"patterns": [
            {"urlPattern": "*", "requestStage": "Request"},
        ]}),
    )
    .await?;
    let patterns: Vec<Value> = BLOCKED_URLS
        .iter()
        .map(|u| json!({"urlPattern": u, "block": true}))
        .collect();
    cdp.send(
        s,
        "Network.setBlockedURLs",
        json!({"urlPatterns": patterns}),
    )
    .await?;
    cdp.send(
        s,
        "Target.setAutoAttach",
        json!({"autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true}),
    )
    .await?;
    if !evaluate {
        // without Page.enable the new-document script is not applied to a paused frame (a test caught the leak)
        cdp.send(s, "Page.enable", json!({})).await?;
    }
    let script = cdp.send(
        s,
        "Page.addScriptToEvaluateOnNewDocument",
        json!({"source": NO_SOCKETS, "runImmediately": true}),
    );
    // For a paused frame this is the only WebSocket guard, so it must succeed. Workers have no Page
    // domain and the main tab's context may not exist yet: both fall back to `Runtime.evaluate`.
    if evaluate {
        let _ = script.await;
    } else {
        script.await?;
    }
    // Not for a paused frame: its Runtime.evaluate is only answered after resume (the page load then
    // waits on this very call), and the new-document script above already covers it.
    if evaluate {
        let _ = cdp
            .send(s, "Runtime.evaluate", json!({"expression": NO_SOCKETS}))
            .await;
    }
    Ok(())
}

/// A popup, cross-site iframe or worker appeared: it starts paused, gets the policy hooks, and
/// only then resumes. If the hooks cannot be installed the target is closed, never resumed.
async fn secure_child(cdp: Arc<Cdp>, params: Value) {
    let Some(session) = params["sessionId"].as_str() else {
        return;
    };
    let frame = matches!(
        params["targetInfo"]["type"].as_str(),
        Some("page" | "iframe")
    );
    // Network.enable feeds the `responseReceived` rebinding check of this session (spawn_events keeps
    // child Network events out of the logs, so a tab's second session does not duplicate them).
    let hooked = async {
        enable_policy(&cdp, session, !frame).await?;
        cdp.send(Some(session), "Network.enable", json!({})).await
    };
    if hooked.await.is_err() {
        if let Some(t) = params["targetInfo"]["targetId"].as_str() {
            let _ = cdp
                .send(None, "Target.closeTarget", json!({"targetId": t}))
                .await;
        }
        return;
    }
    let _ = cdp
        .send(Some(session), "Runtime.runIfWaitingForDebugger", json!({}))
        .await;
}

/// Creates `dir` (0700, only when missing; an existing directory keeps its mode) and writes
/// `path` as 0600. shortcut: Windows relies on the default per-user ACLs.
fn write_private(
    dir: &std::path::Path,
    path: &std::path::Path,
    data: &[u8],
) -> std::io::Result<()> {
    use std::io::Write;
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b.create(dir)?;
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    let mut f = o.open(path)?;
    #[cfg(unix)]
    f.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?; // file pre-existed
    f.write_all(data)
}

/// (key, code, windows virtual key code, text)
fn key_def(key: &str) -> Option<(String, String, u32, Option<String>)> {
    let named = |k: &str, vk: u32, text: Option<&str>| {
        Some((k.to_owned(), k.to_owned(), vk, text.map(str::to_owned)))
    };
    match key {
        "Enter" => named("Enter", 13, Some("\r")),
        "Tab" => named("Tab", 9, None),
        "Escape" => named("Escape", 27, None),
        "Backspace" => named("Backspace", 8, None),
        "Delete" => named("Delete", 46, None),
        "ArrowLeft" => named("ArrowLeft", 37, None),
        "ArrowUp" => named("ArrowUp", 38, None),
        "ArrowRight" => named("ArrowRight", 39, None),
        "ArrowDown" => named("ArrowDown", 40, None),
        "Home" => named("Home", 36, None),
        "End" => named("End", 35, None),
        "PageUp" => named("PageUp", 33, None),
        "PageDown" => named("PageDown", 34, None),
        _ => {
            let mut chars = key.chars();
            let (c, None) = (chars.next()?, chars.next()) else {
                return None;
            };
            // shortcut: no modifier chords (Ctrl+A ...), add when a tool needs them.
            let code = match c {
                'a'..='z' | 'A'..='Z' => format!("Key{}", c.to_ascii_uppercase()),
                '0'..='9' => format!("Digit{c}"),
                ' ' => "Space".to_owned(),
                _ => String::new(),
            };
            let vk = if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase() as u32
            } else {
                c as u32
            };
            Some((c.to_string(), code, vk, Some(c.to_string())))
        }
    }
}

/// A launch failure that says what happened to the browser: its exit status (or that it is still
/// running) and the last 2 KiB of its stderr, so a CI log alone explains why it did not come up.
async fn launch_failure(
    child: &mut dyn ChildWrapper,
    stderr_path: &Path,
    exe: &Path,
    what: &str,
) -> BrowserError {
    // The pipe/socket closes a moment before the exit is reapable: give a dying browser time to be seen.
    for _ in 0..100 {
        if !matches!(child.try_wait(), Ok(None)) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let status = match child.try_wait() {
        Ok(Some(s)) => format!("exited ({s})"),
        Ok(None) => "still running".to_owned(),
        Err(e) => format!("status unknown ({e})"),
    };
    let bytes = std::fs::read(stderr_path).unwrap_or_default();
    let tail = String::from_utf8_lossy(&bytes[bytes.len().saturating_sub(2048)..]).into_owned();
    BrowserError::Launch(format!(
        "{what}; browser {} {status}; in a container or as root try the explicit no_sandbox option. stderr (last 2 KiB): {tail}",
        exe.display()
    ))
}

/// `ws://...` from the `DevTools listening on` line Chrome logs to stderr.
fn listening_url(stderr_path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(stderr_path).ok()?;
    let rest = text.split("DevTools listening on ").nth(1)?;
    let url = rest.split_whitespace().next()?;
    url.starts_with("ws://127.0.0.1:").then(|| url.to_owned())
}

fn dir_listing(dir: &Path) -> String {
    let names: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .take(40)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    if names.is_empty() {
        "(empty or unreadable)".into()
    } else {
        names.join(", ")
    }
}

/// Windows system variables Chrome and its helpers expect; `child_env` strips them. Non-secret.
/// The agent cursor and field highlight of a VISIBLE window (docs/BROWSER-LOGIN.md, "Headed agent browser"). Page
/// script, but it takes only numbers and an element the agent just acted on, reads nothing from the page, sits in a
/// closed shadow root with `pointer-events:none`, and runs in the top frame only. The page can see or remove it;
/// that only costs the cosmetics.
const OVERLAY_JS: &str = r##"(()=>{if(window.top!==window||window.__syntOverlay)return;
let h=null,c,g,b;const ensure=()=>{if(h&&h.isConnected)return;h=document.createElement('div');
h.style.cssText='all:initial;position:fixed;inset:0;pointer-events:none;z-index:2147483647';
const r=h.attachShadow({mode:'closed'});
r.innerHTML='<style>*{pointer-events:none}.c{position:fixed;left:-50px;top:-50px;transition:left .3s,top .3s}.g{position:fixed;width:34px;height:34px;margin:-17px 0 0 -17px;border:2px solid #c7ae90;border-radius:50%;opacity:0}.g.on{animation:p .6s ease-out}@keyframes p{from{opacity:.9;transform:scale(.4)}to{opacity:0;transform:scale(1.3)}}.b{position:fixed;border:2px solid #82a2c4;border-radius:4px;opacity:0;transition:opacity .3s}</style><svg class=c width=22 height=22 viewBox="0 0 22 22"><path d="M3 2l14 8-6 2-3 6z" fill="#fff" stroke="#111" stroke-width="1.5" stroke-linejoin="round"/></svg><div class=g></div><div class=b></div>';
c=r.querySelector('.c');g=r.querySelector('.g');b=r.querySelector('.b');(document.documentElement||document).appendChild(h)};
Object.defineProperty(window,'__syntOverlay',{value:{move(x,y,click){if(!isFinite(x)||!isFinite(y))return;ensure();c.style.left=x+'px';c.style.top=y+'px';
if(click){g.style.left=x+'px';g.style.top=y+'px';g.classList.remove('on');void g.getBoundingClientRect();g.classList.add('on')}},
hi(el){ensure();const r=el.getBoundingClientRect();Object.assign(b.style,{left:r.left-3+'px',top:r.top-3+'px',width:r.width+'px',height:r.height+'px',opacity:'1'});
setTimeout(()=>{b.style.opacity='0'},1500);this.move(r.left+r.width/2,r.top+r.height/2,false)}}})})()"##;

/// A visible window needs the display the person is on; `child_env` (an allowlist) lacks it.
fn display_env(env: &Env, headless: bool) -> Vec<(String, String)> {
    if headless {
        return vec![];
    }
    ["DISPLAY", "WAYLAND_DISPLAY", "XAUTHORITY"]
        .iter()
        .filter_map(|k| env.get_nonempty(k).map(|v| ((*k).to_owned(), v.to_owned())))
        .collect()
}

fn windows_chrome_env(env: &Env) -> Vec<(String, String)> {
    if !cfg!(windows) {
        return vec![];
    }
    [
        "SystemDrive",
        "windir",
        "ProgramData",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramW6432",
        "ALLUSERSPROFILE",
        "USERNAME",
        "USERDOMAIN",
        "COMPUTERNAME",
        "NUMBER_OF_PROCESSORS",
        "PROCESSOR_ARCHITECTURE",
        "CommonProgramFiles",
    ]
    .iter()
    .filter_map(|k| env.get(k).map(|v| ((*k).to_owned(), v.to_owned())))
    .collect()
}

/// The default browser context and its first page (a persistent profile's cookie jar).
async fn default_context(cdp: &Cdp) -> Result<(String, Option<String>)> {
    for _ in 0..100 {
        let r = cdp.send(None, "Target.getTargets", json!({})).await?;
        let first = r["targetInfos"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|t| t["type"] == "page");
        if let Some(t) = first {
            let ctx = t["browserContextId"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            return Ok((ctx, t["targetId"].as_str().map(str::to_owned)));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Err(BrowserError::Launch("the browser opened no page".into()))
}

/// Turns the view off when `view` is cancelled or fails before it completed.
struct ViewOff<'a>(Option<&'a Arc<screencast::Slot>>);
impl Drop for ViewOff<'_> {
    fn drop(&mut self) {
        if let Some(s) = self.0 {
            drop(s.activate(None));
        }
    }
}

impl BrowserRuntime {
    /// Discovers a browser (`SYNT_BROWSER_PATH` first), launches it headless with an isolated
    /// temp profile and opens one tab in a fresh browser context.
    pub async fn launch(mut opts: BrowserOptions, env: &Env) -> Result<Self> {
        opts.policy.reset_grants();
        if (opts.profile.is_some() || !opts.headless) && opts.transport == Transport::Tcp {
            return Err(BrowserError::Launch(
                "persistent profiles and the visible login window are unsupported with the TCP DevTools transport (Windows) until the pipe transport exists".into(),
            ));
        }
        let exe = match &opts.executable {
            Some(p) if env.get_nonempty("SYNT_BROWSER_PATH").is_none() => {
                if !p.is_file() {
                    return Err(BrowserError::NotFound(format!(
                        "synt.browser.path={} does not exist",
                        p.display()
                    )));
                }
                p.clone()
            }
            _ => discover(env, Os::current(), &|p| p.is_file())?,
        };
        let profile_lock = opts.profile.as_deref().map(profile::lock).transpose()?;
        let profile = tempfile::Builder::new()
            .prefix("synthesis-browser-")
            .tempdir()?;
        let data_dir = opts
            .profile
            .clone()
            .unwrap_or_else(|| profile.path().join("data"));
        let _ = std::fs::remove_file(data_dir.join("DevToolsActivePort")); // a stale port of an earlier run
        if opts.profile.is_some() {
            profile::harden_preferences(&data_dir)?; // no password manager, no autofill, no save prompt
        }
        let stderr_path = profile.path().join("stderr.log");
        let stderr = std::fs::File::create(&stderr_path)?;
        let (w, h) = opts.viewport;
        std::fs::create_dir_all(&data_dir)?;
        // Chrome wants a plain `C:\...` path, never the `\\?\` verbatim form.
        let data_arg = data_dir.display().to_string();
        let data_arg = data_arg
            .strip_prefix(r"\\?\")
            .unwrap_or(&data_arg)
            .to_owned();

        let pipe = opts.transport == Transport::Pipe;
        let mut chrome_args = vec![if pipe {
            "--remote-debugging-pipe".to_owned()
        } else {
            "--remote-debugging-port=0".to_owned()
        }];
        if opts.headless {
            chrome_args.push("--headless=new".to_owned());
        }
        chrome_args.extend(
            [
                "--no-first-run",
                "--no-default-browser-check",
                "--disable-extensions",
                "--disable-sync",
                "--disable-background-networking",
                // bfcache would make back/forward skip the load event we wait for
                // Not a WebTransport block (verified: WebTransport still sends QUIC datagrams with it and
                // `--disable-blink-features=WebTransport` does not remove the interface); it only keeps
                // ordinary requests off HTTP/3. See docs/SECURITY.md, WebTransport.
                "--disable-quic",
                "--disable-features=BackForwardCache,Translate",
                "--disable-save-password-bubble",
                "--password-store=basic",
                "--use-mock-keychain",
            ]
            .map(str::to_owned),
        );
        chrome_args.push(format!("--user-data-dir={data_arg}"));
        if !pipe {
            // second discovery path: "DevTools listening on ws://..." on stderr
            chrome_args.push("--enable-logging=stderr".into());
        }
        chrome_args.push(format!("--window-size={w},{h}"));
        if opts.no_sandbox {
            chrome_args.push("--no-sandbox".into());
        }
        if opts.headless {
            // Chrome's screencast frames are never sharper than the browser's own display scale (verified: an
            // emulated scale of 2 on a scale-1 headless browser still casts at 1x). So the display scale is the ceiling
            // (a Retina pane); every tab pins its own emulated scale (1 for the agent, the window's for the view).
            chrome_args.push(format!("--force-device-scale-factor={HOST_SCALE}"));
        }
        chrome_args.extend(opts.chrome_args.iter().cloned());
        chrome_args.push("about:blank".into());

        let mut wrap = if pipe {
            // Chrome reads CDP from fd 3 and writes to fd 4. Safe Rust cannot place a pipe on
            // fd 3/4, but the shell can: our child stdin/stdout become 3/4, then 0/1 go to null.
            CommandWrap::with_new("/bin/sh", |c| {
                c.args(["-c", r#"exec "$0" "$@" 3<&0 4>&1 </dev/null >/dev/null"#])
                    .arg(&exe)
                    .args(&chrome_args)
                    .env_clear()
                    .envs(env.child_env().iter())
                    .envs(display_env(env, opts.headless))
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(stderr);
            })
        } else {
            CommandWrap::with_new(&exe, |c| {
                c.args(&chrome_args)
                    .env_clear()
                    .envs(env.child_env().iter())
                    .envs(display_env(env, opts.headless))
                    .envs(windows_chrome_env(env))
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(stderr);
            })
        };
        #[cfg(unix)]
        wrap.wrap(process_wrap::tokio::ProcessGroup::leader());
        #[cfg(windows)]
        wrap.wrap(process_wrap::tokio::JobObject);
        wrap.wrap(process_wrap::tokio::KillOnDrop);
        let mut child = wrap
            .spawn()
            .map_err(|e| BrowserError::Launch(format!("{}: {e}", exe.display())))?;
        let pid = child.id().unwrap_or(0);

        let cdp = if pipe {
            let (Some(w), Some(r)) = (child.stdin().take(), child.stdout().take()) else {
                return Err(BrowserError::Launch("no DevTools pipes".into()));
            };
            Arc::new(Cdp::from_pipe(r, w, opts.event_capacity))
        } else {
            let deadline = Instant::now() + opts.launch_timeout;
            let ws_url = loop {
                if let Ok(s) = std::fs::read_to_string(data_dir.join("DevToolsActivePort")) {
                    let mut l = s.lines();
                    if let (Some(port), Some(path)) = (l.next(), l.next()) {
                        break format!("ws://127.0.0.1:{}{}", port.trim(), path.trim());
                    }
                }
                if let Some(u) = listening_url(&stderr_path) {
                    break u;
                }
                if child.try_wait()?.is_some() {
                    return Err(launch_failure(
                        &mut *child,
                        &stderr_path,
                        &exe,
                        "browser exited before DevTools was ready",
                    )
                    .await);
                }
                if Instant::now() > deadline {
                    return Err(launch_failure(
                        &mut *child,
                        &stderr_path,
                        &exe,
                        &format!(
                            "browser did not publish its DevTools port in {} s; DevToolsActivePort {}; user-data-dir {} contains: {}",
                            opts.launch_timeout.as_secs(),
                            if data_dir.join("DevToolsActivePort").exists() { "exists" } else { "does not exist" },
                            data_arg,
                            dir_listing(&data_dir),
                        ),
                    )
                    .await);
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            };
            match Cdp::connect(&ws_url, opts.event_capacity).await {
                Ok(c) => Arc::new(c),
                Err(e) => {
                    return Err(
                        launch_failure(&mut *child, &stderr_path, &exe, &e.to_string()).await,
                    );
                }
            }
        };
        // A persistent profile keeps its cookies in the DEFAULT context; temp profiles get a
        // fresh isolated one.
        let ctx = if opts.profile.is_some() {
            default_context(&cdp).await
        } else {
            cdp.send(
                None,
                "Target.createBrowserContext",
                json!({"disposeOnDetach": true}),
            )
            .await
            .map(|c| {
                (
                    c["browserContextId"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
                    None,
                )
            })
        };
        let (context_id, first_tab) = match ctx {
            Ok(c) => c,
            Err(e) => {
                return Err(launch_failure(&mut *child, &stderr_path, &exe, &e.to_string()).await);
            }
        };
        // Downloads are denied outright; there is no download size limit to enforce.
        cdp.send(
            None,
            "Browser.setDownloadBehavior",
            json!({"behavior": "deny", "browserContextId": context_id}),
        )
        .await?;
        let mut l = Logs::default();
        l.deny_private =
            !opts.policy.allow_private_network && opts.policy.loopback_ports.is_empty();
        let logs = Arc::new(Mutex::new(l));
        let compromised = Arc::new(AtomicBool::new(false));
        let events = spawn_events(
            &cdp,
            logs.clone(),
            opts.policy.clone(),
            context_id.clone(),
            compromised.clone(),
        );
        // Popups, workers and cross-site iframes are separate targets: pause each one until
        // `secure_child` has installed the policy hooks.
        cdp.send(
            None,
            "Target.setAutoAttach",
            json!({"autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true}),
        )
        .await?;
        let rt = Self {
            cdp,
            opts,
            context_id,
            logs,
            tabs: Mutex::default(),
            child: tokio::sync::Mutex::new(Some(child)),
            profile: Mutex::new(Some(profile)),
            events,
            compromised,
            pid,
            shots: AtomicU32::new(0),
            profile_lock: Mutex::new(profile_lock),
            filled: Mutex::default(),
            secret_typed: AtomicBool::new(false),
            view_lock: tokio::sync::Mutex::new(()),
            fitted: Mutex::default(),
            agent_busy: AtomicUsize::new(0),
        };
        let first = match first_tab {
            Some(id) => rt.adopt(&id).await,
            None => rt.new_tab(None).await.map(|_| ()),
        };
        if let Err(e) = first {
            if let Some(c) = rt.child.lock().await.as_mut() {
                return Err(launch_failure(&mut **c, &stderr_path, &exe, &e.to_string()).await);
            }
            return Err(e);
        }
        Ok(rt)
    }

    /// Makes an existing page target (the default context's first tab) the current tab.
    async fn adopt(&self, id: &str) -> Result<()> {
        self.attach(id).await?;
        let mut t = lock(&self.tabs);
        t.order.push(id.to_owned());
        t.current = Some(id.to_owned());
        Ok(())
    }

    /// The temp profile directory; `None` after `close`.
    pub fn profile_dir(&self) -> Option<PathBuf> {
        lock(&self.profile).as_ref().map(|p| p.path().to_owned())
    }

    /// Pid of the browser process (group leader).
    pub fn pid(&self) -> u32 {
        self.pid
    }

    async fn call(&self, tab: &Tab, method: &str, params: Value) -> Result<Value> {
        self.cdp.send(Some(&tab.session), method, params).await
    }

    async fn set_metrics(&self, session: &str, (w, h): (u32, u32), scale: f64) -> Result<()> {
        let m = json!({"width": w, "height": h, "deviceScaleFactor": scale, "mobile": false});
        let r = self
            .cdp
            .send(Some(session), "Emulation.setDeviceMetricsOverride", m)
            .await;
        r.map(drop)
    }

    fn live(&self) -> Result<()> {
        if self.compromised.load(Ordering::SeqCst) {
            return Err(BrowserError::Compromised);
        }
        Ok(())
    }

    fn current(&self) -> Result<Arc<Tab>> {
        self.live()?;
        let t = lock(&self.tabs);
        t.current
            .as_ref()
            .and_then(|id| t.attached.get(id).cloned())
            .ok_or_else(|| BrowserError::Page("no open tab; open one with new_tab".into()))
    }

    async fn attach(&self, target_id: &str) -> Result<Arc<Tab>> {
        if let Some(t) = lock(&self.tabs).attached.get(target_id) {
            return Ok(t.clone());
        }
        let r = self
            .cdp
            .send(
                None,
                "Target.attachToTarget",
                json!({"targetId": target_id, "flatten": true}),
            )
            .await?;
        let session = r["sessionId"]
            .as_str()
            .ok_or(BrowserError::Closed)?
            .to_owned();
        self.opts.policy.alias(&session, target_id);
        let tab = Arc::new(Tab {
            session,
            refs: Mutex::default(),
            input_world: Mutex::default(),
            mouse: Mutex::default(),
            mouse_lock: tokio::sync::Mutex::default(),
            pressed: Mutex::default(),
        });
        for m in [
            "Page.enable",
            "Runtime.enable",
            "Network.enable",
            "Log.enable",
            "Accessibility.enable",
        ] {
            self.call(&tab, m, json!({})).await?;
        }
        enable_policy(&self.cdp, &tab.session, true).await?;
        if self.opts.headless {
            let (w, h) = self.opts.viewport;
            let m = json!({"width": w, "height": h, "deviceScaleFactor": 1, "mobile": false});
            self.call(&tab, "Emulation.setDeviceMetricsOverride", m)
                .await?;
        } else {
            // a person watches: the agent's cursor and field highlight (cosmetic, so a failure is ignored)
            let _ = self
                .call(
                    &tab,
                    "Page.addScriptToEvaluateOnNewDocument",
                    json!({"source": OVERLAY_JS}),
                )
                .await;
            let _ = self
                .call(&tab, "Runtime.evaluate", json!({"expression": OVERLAY_JS}))
                .await;
        }
        lock(&self.tabs)
            .attached
            .insert(target_id.to_owned(), tab.clone());
        Ok(tab)
    }

    async fn eval(&self, tab: &Tab, expr: &str) -> Result<Value> {
        let r = self
            .call(
                tab,
                "Runtime.evaluate",
                json!({"expression": expr, "returnByValue": true}),
            )
            .await?;
        if let Some(d) = r.get("exceptionDetails") {
            return Err(BrowserError::Page(
                d["exception"]["description"]
                    .as_str()
                    .unwrap_or("evaluation failed")
                    .to_owned(),
            ));
        }
        Ok(r["result"]["value"].clone())
    }

    async fn info(&self, tab: &Tab) -> Result<PageInfo> {
        let v = self.eval(tab, "[location.href, document.title]").await?;
        Ok(PageInfo {
            url: UntrustedText::new(redact_url(v[0].as_str().unwrap_or(""))),
            title: UntrustedText::new(redact_text(v[1].as_str().unwrap_or(""))),
        })
    }

    async fn wait_event(
        &self,
        rx: &mut broadcast::Receiver<CdpEvent>,
        tab: &Tab,
        methods: &[&str],
    ) -> Result<()> {
        let deadline = tokio::time::Instant::now() + self.opts.navigation_timeout;
        loop {
            match tokio::time::timeout_at(deadline, rx.recv()).await {
                Err(_) => return Err(BrowserError::Timeout("page did not finish loading".into())),
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => self.live()?,
                Ok(Err(_)) => return Err(BrowserError::Closed),
                Ok(Ok(ev)) => {
                    if ev.session_id.as_deref() == Some(&tab.session)
                        && methods.contains(&ev.method.as_str())
                    {
                        return Ok(());
                    }
                }
            }
        }
    }

    async fn wait_idle(&self, timeout: Duration) -> Result<()> {
        let deadline = Instant::now() + timeout;
        loop {
            {
                let l = lock(&self.logs);
                if l.in_flight == 0 && l.last_activity.elapsed() >= Duration::from_millis(500) {
                    return Ok(());
                }
            }
            if Instant::now() > deadline {
                return Err(BrowserError::Timeout("network did not become idle".into()));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn finish_load(
        &self,
        rx: &mut broadcast::Receiver<CdpEvent>,
        tab: &Tab,
        until: WaitUntil,
    ) -> Result<PageInfo> {
        let ev: &[&str] = match until {
            WaitUntil::DomContentLoaded => {
                &["Page.domContentEventFired", "Page.navigatedWithinDocument"]
            }
            _ => &["Page.loadEventFired", "Page.navigatedWithinDocument"],
        };
        self.wait_event(rx, tab, ev).await?;
        if until == WaitUntil::NetworkIdle {
            self.wait_idle(self.opts.navigation_timeout).await?;
        }
        self.info(tab).await
    }

    /// A navigation by the agent: the strict policy.
    pub async fn navigate(&self, url: &str, until: WaitUntil) -> Result<PageInfo> {
        self.navigate_as(url, until, false).await
    }

    /// `person`: the navigation was typed by the person (only `PageView`, the desktop's handle, says so).
    async fn navigate_as(&self, url: &str, until: WaitUntil, person: bool) -> Result<PageInfo> {
        self.nav_allowed(url, person)?;
        let tab = self.current()?;
        self.navigate_tab(&tab, url, until, person).await
    }

    /// Navigates `tab` itself, never whichever tab is current when the call gets here.
    async fn navigate_tab(
        &self,
        tab: &Arc<Tab>,
        url: &str,
        until: WaitUntil,
        person: bool,
    ) -> Result<PageInfo> {
        self.nav_allowed(url, person)?;
        let _nav = self.mark_navigation(tab, url, person);
        let mut rx = self.cdp.subscribe();
        let r = self.call(tab, "Page.navigate", json!({"url": url})).await?;
        if let Some(e) = r["errorText"].as_str() {
            return Err(BrowserError::Page(e.to_owned()));
        }
        if r.get("loaderId").is_none() {
            return self.info(tab).await; // same-document navigation: no load event
        }
        self.finish_load(&mut rx, tab, until).await
    }

    /// The person's navigation may reach its loopback target until the guard drops; the agent's navigation takes the
    /// tab away from the person's page first.
    fn mark_navigation(&self, tab: &Tab, url: &str, person: bool) -> Option<policy::PersonNav> {
        if person {
            self.opts.policy.begin_person(&tab.session, url)
        } else {
            self.opts.policy.leave_person_page(&tab.session);
            None
        }
    }

    fn nav_allowed(&self, url: &str, person: bool) -> Result<()> {
        if person {
            self.opts.policy.check_navigation_person(url)
        } else {
            self.opts.policy.check_navigation(url)
        }
        .map_err(BrowserError::Policy)
    }

    async fn history(&self, delta: i64, person: bool) -> Result<PageInfo> {
        let tab = self.current()?;
        let h = self
            .call(&tab, "Page.getNavigationHistory", json!({}))
            .await?;
        let i = h["currentIndex"].as_i64().unwrap_or(0) + delta;
        let entry = usize::try_from(i)
            .ok()
            .and_then(|i| h["entries"].get(i))
            .ok_or_else(|| BrowserError::Page("no history entry in that direction".into()))?;
        let url = entry["url"].as_str().unwrap_or("");
        self.nav_allowed(url, person)?;
        let _nav = self.mark_navigation(&tab, url, person);
        let mut rx = self.cdp.subscribe();
        self.call(
            &tab,
            "Page.navigateToHistoryEntry",
            json!({"entryId": entry["id"]}),
        )
        .await?;
        self.finish_load(&mut rx, &tab, WaitUntil::Load).await
    }

    pub async fn back(&self) -> Result<PageInfo> {
        self.history(-1, false).await
    }

    pub async fn forward(&self) -> Result<PageInfo> {
        self.history(1, false).await
    }

    /// Reloads the current page; the current entry's URL passes the navigation policy first, like `history`.
    pub async fn reload(&self) -> Result<PageInfo> {
        self.reload_as(false).await
    }

    async fn reload_as(&self, person: bool) -> Result<PageInfo> {
        let tab = self.current()?;
        let h = self
            .call(&tab, "Page.getNavigationHistory", json!({}))
            .await?;
        let url = usize::try_from(h["currentIndex"].as_i64().unwrap_or(-1))
            .ok()
            .and_then(|i| h["entries"].get(i))
            .and_then(|e| e["url"].as_str())
            .unwrap_or("");
        self.nav_allowed(url, person)?;
        let _nav = self.mark_navigation(&tab, url, person);
        let mut rx = self.cdp.subscribe();
        self.call(&tab, "Page.reload", json!({})).await?;
        self.finish_load(&mut rx, &tab, WaitUntil::Load).await
    }

    /// The policy every navigation of this browser passes (the desktop URL bar checks it first).
    pub fn policy(&self) -> &UrlPolicy {
        &self.opts.policy
    }

    /// This context's page targets, oldest first.
    async fn page_targets(&self) -> Result<Vec<Value>> {
        self.live()?;
        let r = self.cdp.send(None, "Target.getTargets", json!({})).await?;
        let mut pages: Vec<Value> = r["targetInfos"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|t| t["type"] == "page" && t["browserContextId"] == self.context_id.as_str())
            .cloned()
            .collect();
        let mut t = lock(&self.tabs);
        let live = |id: &String| pages.iter().any(|p| p["targetId"] == id.as_str());
        let mut order = std::mem::take(&mut t.order);
        order.retain(live);
        for p in &pages {
            let id = p["targetId"].as_str().unwrap_or_default();
            if !order.iter().any(|o| o == id) {
                order.push(id.to_owned());
            }
        }
        pages.sort_by_key(|p| order.iter().position(|o| p["targetId"] == o.as_str()));
        t.order = order;
        Ok(pages)
    }

    pub async fn tabs(&self) -> Result<Vec<TabInfo>> {
        let pages = self.page_targets().await?;
        let cur = lock(&self.tabs).current.clone();
        Ok(pages
            .iter()
            .enumerate()
            .map(|(index, t)| TabInfo {
                index,
                id: t["targetId"].as_str().unwrap_or_default().to_owned(),
                active: cur.as_deref() == t["targetId"].as_str(),
                page: PageInfo {
                    url: UntrustedText::new(redact_url(t["url"].as_str().unwrap_or(""))),
                    title: UntrustedText::new(redact_text(t["title"].as_str().unwrap_or(""))),
                },
            })
            .collect())
    }

    async fn target_at(&self, index: usize) -> Result<String> {
        self.page_targets()
            .await?
            .get(index)
            .and_then(|t| t["targetId"].as_str().map(str::to_owned))
            .ok_or_else(|| BrowserError::Page(format!("no tab at index {index}")))
    }

    /// The person's tab actions (`person`) refuse while a tool call of the agent is in flight. Called again right
    /// before every change (and under the `tabs` lock before `current` is written), so an agent call that starts
    /// between the first check and the change is seen: the agent's call targets `current` as it starts.
    fn not_busy(&self, person: bool) -> Result<()> {
        if person && self.agent_busy.load(Ordering::SeqCst) > 0 {
            return Err(BrowserError::Busy);
        }
        Ok(())
    }

    /// Opens a tab in this session's context and makes it current; navigates when `url` is given.
    pub async fn new_tab(&self, url: Option<&str>) -> Result<PageInfo> {
        self.new_tab_as(url, false).await
    }

    /// `person`: the person's "+" (only `PageView` says so): refused while the agent acts, capped, and `url` is
    /// checked as the person's navigation before the tab exists. The URL loads in the NEW tab, never in whichever
    /// tab is current by then.
    async fn new_tab_as(&self, url: Option<&str>, person: bool) -> Result<PageInfo> {
        self.live()?;
        self.not_busy(person)?;
        if person {
            if let Some(u) = url {
                self.nav_allowed(u, true)?;
            }
            if self.page_targets().await?.len() >= PERSON_MAX_TABS {
                return Err(BrowserError::Refused(format!(
                    "at most {PERSON_MAX_TABS} tabs"
                )));
            }
            self.not_busy(person)?;
        }
        let r = self
            .cdp
            .send(
                None,
                "Target.createTarget",
                json!({"url": "about:blank", "browserContextId": self.context_id}),
            )
            .await?;
        let id = r["targetId"]
            .as_str()
            .ok_or(BrowserError::Closed)?
            .to_owned();
        let tab = self.attach(&id).await?;
        {
            let mut t = lock(&self.tabs);
            if self.not_busy(person).is_err() {
                drop(t);
                // the agent began meanwhile: its tab stays current; the unused new tab goes
                let _ = self
                    .cdp
                    .send(None, "Target.closeTarget", json!({"targetId": id}))
                    .await;
                // closeTarget returns before the target leaves getTargets: wait, so the tab list is settled
                for _ in 0..40 {
                    let gone = self
                        .page_targets()
                        .await
                        .is_ok_and(|p| p.iter().all(|t| t["targetId"] != id.as_str()));
                    if gone {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                return Err(BrowserError::Busy);
            }
            if !t.order.contains(&id) {
                t.order.push(id.clone());
            }
            t.current = Some(id);
        }
        match url {
            Some(u) => {
                let until = if person {
                    WaitUntil::DomContentLoaded
                } else {
                    WaitUntil::Load
                };
                self.navigate_tab(&tab, u, until, person).await
            }
            None => self.info(&tab).await,
        }
    }

    pub async fn select_tab(&self, index: usize) -> Result<()> {
        self.select_tab_as(index, None, false).await
    }

    /// `expect`: the target id the caller saw at `index`; another tab there is refused.
    async fn select_tab_as(&self, index: usize, expect: Option<&str>, person: bool) -> Result<()> {
        self.not_busy(person)?;
        let id = self.target_at(index).await?;
        if expect.is_some_and(|e| e != id) {
            return Err(BrowserError::Refused(
                "the tabs changed: nothing was switched".into(),
            ));
        }
        self.attach(&id).await?;
        self.not_busy(person)?;
        self.cdp
            .send(None, "Target.activateTarget", json!({"targetId": id}))
            .await?;
        let mut t = lock(&self.tabs);
        self.not_busy(person)?;
        t.current = Some(id);
        Ok(())
    }

    pub async fn close_tab(&self, index: usize) -> Result<()> {
        self.close_tab_as(index, None, false).await
    }

    async fn close_tab_as(&self, index: usize, expect: Option<&str>, person: bool) -> Result<()> {
        self.not_busy(person)?;
        let id = self.target_at(index).await?;
        if expect.is_some_and(|e| e != id) {
            return Err(BrowserError::Refused(
                "the tabs changed: nothing was closed".into(),
            ));
        }
        if person && self.page_targets().await?.len() <= 1 {
            return Err(BrowserError::Refused("the last tab stays open".into()));
        }
        self.not_busy(person)?;
        match self
            .cdp
            .send(None, "Target.closeTarget", json!({"targetId": id}))
            .await
        {
            // closed meanwhile (a popup, the page itself, an earlier close still settling): not a failure of the person
            Err(BrowserError::Cdp { message, .. }) if person && message.contains("No target") => {
                return Err(BrowserError::Refused("the tab is already closed".into()));
            }
            r => r.map(drop)?,
        }
        // closeTarget returns before the target is gone from getTargets.
        for _ in 0..40 {
            if self.target_at(index).await.ok().as_deref() != Some(id.as_str()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let mut t = lock(&self.tabs);
        t.attached.remove(&id);
        if t.current.as_deref() == Some(&id) {
            t.current = t
                .order
                .iter()
                .find(|o| t.attached.contains_key(*o))
                .cloned();
        }
        Ok(())
    }

    /// Accessibility snapshot of the current tab. Refs persist per element across snapshots.
    pub async fn snapshot(&self, max_nodes: usize) -> Result<PageSnapshot> {
        let tab = self.current()?;
        self.guard_capture(&tab, true).await?;
        let r = self
            .call(&tab, "Accessibility.getFullAXTree", json!({}))
            .await?;
        let nodes = r["nodes"].as_array().cloned().unwrap_or_default();
        let rendered = snapshot::render(&nodes, &mut lock(&tab.refs), max_nodes);
        Ok(PageSnapshot {
            page: self.info(&tab).await?,
            tree: UntrustedText::new(redact_text(&rendered.text)),
            truncated: rendered.truncated,
        })
    }

    /// Resolves a ref to a remote object id.
    async fn object_for(&self, tab: &Tab, r: &str) -> Result<String> {
        let backend = lock(&tab.refs)
            .resolve(r)
            .ok_or_else(|| BrowserError::StaleRef(r.to_owned()))?;
        let o = self
            .call(tab, "DOM.resolveNode", json!({"backendNodeId": backend}))
            .await;
        o.ok()
            .and_then(|o| o["object"]["objectId"].as_str().map(str::to_owned))
            .ok_or_else(|| BrowserError::StaleRef(r.to_owned()))
    }

    /// The viewport size in CSS pixels (the configured one when the browser does not say).
    async fn viewport(&self, tab: &Tab) -> (u32, u32) {
        let m = self
            .call(tab, "Page.getLayoutMetrics", json!({}))
            .await
            .ok();
        let n = |k: &str| {
            m.as_ref()
                .and_then(|m| m["cssVisualViewport"][k].as_f64())
                .map(|v| v.round() as u32)
        };
        match (n("clientWidth"), n("clientHeight")) {
            (Some(w), Some(h)) if w > 0 && h > 0 => (w, h),
            _ => self.opts.viewport,
        }
    }

    /// The centre of the element behind `r`, from the DOM box model (no script runs in the page), for the
    /// cursor of a viewer. Best effort: `None` when the element is gone or has no box.
    pub async fn spot_of(&self, r: &str) -> Option<Spot> {
        let tab = self.current().ok()?;
        let backend = lock(&tab.refs).resolve(r)?;
        let m = self
            .call(&tab, "DOM.getBoxModel", json!({"backendNodeId": backend}))
            .await
            .ok()?;
        let q: Vec<f64> = m["model"]["content"]
            .as_array()?
            .iter()
            .filter_map(Value::as_f64)
            .collect();
        if q.len() != 8 {
            return None;
        }
        let (x, y) = (
            (q[0] + q[2] + q[4] + q[6]) / 4.0,
            (q[1] + q[3] + q[5] + q[7]) / 4.0,
        );
        let (w, h) = self.viewport(&tab).await;
        Some(Spot { x, y, w, h })
    }

    /// Clicks the element behind `r` and returns where the pointer went.
    pub async fn click(&self, r: &str) -> Result<Spot> {
        let tab = self.current()?;
        let oid = self.object_for(&tab, r).await?;
        let f = "function(){this.scrollIntoView({block:'center',inline:'center'});const r=this.getBoundingClientRect();return [r.x+r.width/2,r.y+r.height/2,r.width*r.height]}";
        let v = self
            .call(
                &tab,
                "Runtime.callFunctionOn",
                json!({"objectId": oid, "functionDeclaration": f, "returnByValue": true}),
            )
            .await?;
        let p = &v["result"]["value"];
        let (x, y) = (p[0].as_f64().unwrap_or(0.0), p[1].as_f64().unwrap_or(0.0));
        if p[2].as_f64().unwrap_or(0.0) <= 0.0 {
            return Err(BrowserError::Page(format!("element {r} is not visible")));
        }
        for (t, extra) in [("mouseMoved", 0), ("mousePressed", 1), ("mouseReleased", 1)] {
            let mut ev = json!({"type": t, "x": x, "y": y, "button": "left", "clickCount": extra});
            if t == "mouseMoved" {
                ev["button"] = json!("none");
            }
            self.call(&tab, "Input.dispatchMouseEvent", ev).await?;
        }
        if !self.opts.headless && x.is_finite() && y.is_finite() {
            let js = format!("window.__syntOverlay&&window.__syntOverlay.move({x:.1},{y:.1},true)");
            let _ = self
                .call(&tab, "Runtime.evaluate", json!({"expression": js}))
                .await;
        }
        let (w, h) = self.viewport(&tab).await;
        Ok(Spot { x, y, w, h })
    }

    /// Focuses the element, replaces its content with `text` and fires input events.
    pub async fn fill(&self, r: &str, text: &str) -> Result<()> {
        let tab = self.current()?;
        let oid = self.object_for(&tab, r).await?;
        let f = "function(){this.focus();if(typeof this.select==='function')this.select();else if(this.isContentEditable)document.getSelection().selectAllChildren(this)}";
        self.call(
            &tab,
            "Runtime.callFunctionOn",
            json!({"objectId": oid, "functionDeclaration": f}),
        )
        .await?;
        if !self.opts.headless {
            // the highlight of the field being typed into (no text goes to the overlay)
            let hi = "function(){window.__syntOverlay&&window.__syntOverlay.hi(this)}";
            let _ = self
                .call(
                    &tab,
                    "Runtime.callFunctionOn",
                    json!({"objectId": oid, "functionDeclaration": hi}),
                )
                .await;
        }
        self.call(&tab, "Input.insertText", json!({"text": text}))
            .await?;
        Ok(())
    }

    /// The element behind `r` as an object of an ISOLATED world of its frame: the page's own
    /// scripts cannot have replaced the prototypes or DOM getters the fill code relies on.
    async fn isolated_object(&self, tab: &Tab, r: &str) -> Result<String> {
        let backend = lock(&tab.refs)
            .resolve(r)
            .ok_or_else(|| BrowserError::StaleRef(r.to_owned()))?;
        let stale = || BrowserError::StaleRef(r.to_owned());
        // Refs come from the main frame's accessibility tree. An element of a child frame cannot be
        // resolved in the main frame's world: that fails below, which is the safe outcome.
        let tree = self.call(tab, "Page.getFrameTree", json!({})).await?;
        let frame = tree["frameTree"]["frame"]["id"]
            .as_str()
            .ok_or_else(stale)?
            .to_owned();
        let world = self
            .call(
                tab,
                "Page.createIsolatedWorld",
                json!({"frameId": frame, "worldName": "synthesis-secret"}),
            )
            .await?;
        let ctx = world["executionContextId"].as_i64().ok_or_else(stale)?;
        let o = self
            .call(
                tab,
                "DOM.resolveNode",
                json!({"backendNodeId": backend, "executionContextId": ctx}),
            )
            .await
            .map_err(|_| stale())?;
        o["object"]["objectId"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(stale)
    }

    /// Types a secret into the element behind `r` and nothing else. One in-page call, in an
    /// isolated world, verifies (page and frame origin, form targets, field type, visibility,
    /// not covered, not clipped) and writes, so nothing can change in between
    /// (`secret::FILL_JS`). The value is registered for masking first and never returned. The
    /// capture guard is armed BEFORE the call is sent, so a failed follow-up or a cancelled call
    /// cannot leave a typed value unguarded. `Ok(true)` = typed, but the page broke the
    /// `input`/`change` events ("maybe typed").
    pub async fn fill_secret(
        &self,
        r: &str,
        spec: &secret::SecretSpec,
        value: &str,
    ) -> Result<bool> {
        let short = !mask_secret(value);
        self.secret_typed.store(true, Ordering::SeqCst);
        let tab = self.current()?;
        let oid = self.isolated_object(&tab, r).await?;
        let kind = match spec.field_kind {
            Some(secret::FieldKind::Password) => "password",
            Some(secret::FieldKind::Username) => "username",
            Some(secret::FieldKind::Totp) => "totp",
            None => "",
        };
        let doc = self.eval(&tab, "String(performance.timeOrigin)").await?;
        let key = (
            tab.session.clone(),
            doc.as_str().unwrap_or_default().to_owned(),
        );
        let fresh = {
            let mut f = lock(&self.filled);
            let was = f.get(&key).copied();
            f.insert(key.clone(), short || was == Some(true));
            was.is_none()
        };
        let v = self
            .call(
                &tab,
                "Runtime.callFunctionOn",
                json!({
                    "objectId": oid,
                    "functionDeclaration": secret::FILL_JS,
                    "arguments": [{"value": spec.origins}, {"value": kind}, {"value": value}],
                    "returnByValue": true,
                }),
            )
            .await?;
        let out = &v["result"]["value"];
        if out["ok"] == false {
            if fresh {
                lock(&self.filled).remove(&key); // the page refused before touching the field
            }
            let why = out["error"]
                .as_str()
                .unwrap_or("the page did not accept the fill");
            let why: String = redact_text(why).chars().take(200).collect();
            return Err(BrowserError::Refused(format!("{why}; nothing was typed")));
        }
        if out["ok"] != true {
            return Err(BrowserError::Page(
                "the fill raised an error in the page; the value may have been typed".into(),
            ));
        }
        Ok(out["maybe"] == true)
    }

    /// Screenshots, and snapshots/console/network/tab text after a value too short to mask, are
    /// refused while a document that received a secret is still the current one of its tab.
    /// `text_only`: only short values matter (longer ones are masked in text, not in pixels).
    async fn guard_capture(&self, tab: &Tab, text_only: bool) -> Result<()> {
        if !lock(&self.filled).keys().any(|(s, _)| *s == tab.session) {
            return Ok(());
        }
        let now = self.eval(tab, "String(performance.timeOrigin)").await?;
        let now = now.as_str().unwrap_or_default();
        let mut f = lock(&self.filled);
        f.retain(|(s, d), _| *s != tab.session || d == now); // a new document releases its tab
        if f.iter()
            .any(|((s, _), short)| *s == tab.session && (!text_only || *short))
        {
            return Err(BrowserError::Refused(
                "a secret was typed into this page: screenshots (and text from the page after a short secret) are refused until the page navigates".into(),
            ));
        }
        Ok(())
    }

    /// Whether a screenshot of the current page could show credentials (pixels cannot be masked,
    /// so the caller keeps the image out of the model request). Fail-closed: any doubt is `true`.
    /// A persistent login profile, a secret typed earlier, a password field (open shadow roots and
    /// same-origin frames included) or credentials in the page URL.
    pub async fn page_credentialed(&self) -> bool {
        if self.opts.profile.is_some() || self.secret_typed.load(Ordering::SeqCst) {
            return true;
        }
        let Ok(tab) = self.current() else { return true };
        let v = self.eval(&tab, CREDENTIALED_JS).await;
        match v.as_ref().ok().and_then(Value::as_str) {
            Some(url) => url_credentialed(url),
            None => true,
        }
    }

    /// Fails while the current tab holds a short secret in its document: its console, network
    /// and tab listings, and page text, could echo a value the masking cannot recognise.
    pub async fn guard_text(&self) -> Result<()> {
        let tab = self.current()?;
        self.guard_capture(&tab, true).await
    }

    /// `scheme://host[:port]` of the current page, as the page itself reports it.
    pub async fn page_origin(&self) -> Result<String> {
        let tab = self.current()?;
        let o = self.eval(&tab, "location.origin").await?;
        Ok(o.as_str().unwrap_or_default().to_owned())
    }

    /// How many cookies the browser holds for `origin`. Only the count leaves this function.
    pub async fn cookie_count(&self, origin: &str) -> Result<usize> {
        let tab = self.current()?;
        let r = self
            .call(&tab, "Network.getCookies", json!({"urls": [origin]}))
            .await?;
        Ok(r["cookies"].as_array().map_or(0, Vec::len))
    }

    pub async fn press_key(&self, key: &str) -> Result<()> {
        let events = input::key_events(key, 0)
            .ok_or_else(|| BrowserError::Page(format!("unsupported key `{key}`")))?;
        let tab = self.current()?;
        for e in events {
            self.call(&tab, "Input.dispatchKeyEvent", e).await?;
        }
        Ok(())
    }

    /// Marks a tool call of the agent in flight: while any is, the person's input to the page is refused (never
    /// interleaved with the agent's clicks and keys).
    pub fn agent_busy(&self) -> AgentBusy<'_> {
        self.agent_busy.fetch_add(1, Ordering::SeqCst);
        AgentBusy(&self.agent_busy)
    }

    /// The person's input (`PageView::input` only). Refused while the agent acts; keys and text never reach a
    /// password, one-time-code or card field (B4 masks person-typed values; until it lands they are dropped).
    pub(crate) async fn input(&self, ev: PageInput) -> Result<()> {
        let busy = || {
            if self.agent_busy.load(Ordering::SeqCst) > 0 {
                return Err(BrowserError::Busy);
            }
            Ok(())
        };
        busy()?;
        let tab = self.current()?;
        if let PageInput::Text(t) = &ev {
            PageInput::check_text(t)?;
        }
        if ev.types() && self.typing_blocked(&tab).await? {
            return Err(BrowserError::Refused(
                "the view does not type into a password, one-time-code or card field, or into an embedded frame".into(),
            ));
        }
        busy()?; // again right before the dispatch: the gate above awaited the page
        match &ev {
            PageInput::Key { key, mods } => {
                let events = input::key_events(key, *mods)
                    .ok_or_else(|| BrowserError::Page(format!("unsupported key `{key}`")))?;
                for e in events {
                    self.call(&tab, "Input.dispatchKeyEvent", e).await?;
                }
            }
            PageInput::Text(t) => {
                self.call(&tab, "Input.insertText", json!({"text": t}))
                    .await?;
            }
            _ => {
                if let Some(p) = ev.mouse_params()? {
                    self.call(&tab, "Input.dispatchMouseEvent", p).await?;
                }
            }
        }
        Ok(())
    }

    /// True unless the focused element is clearly harmless to type into. Asked in an isolated world (the page's own
    /// scripts cannot answer for it); any failure to ask counts as blocked.
    async fn typing_blocked(&self, tab: &Tab) -> Result<bool> {
        // a cached world is gone after a navigation: the evaluate then fails and one fresh world is made
        for fresh in [false, true] {
            let cached = if fresh { None } else { *lock(&tab.input_world) };
            let ctx = match cached {
                Some(c) => c,
                None => {
                    let tree = self.call(tab, "Page.getFrameTree", json!({})).await?;
                    let frame = tree["frameTree"]["frame"]["id"]
                        .as_str()
                        .ok_or(BrowserError::Closed)?;
                    let world = self
                        .call(
                            tab,
                            "Page.createIsolatedWorld",
                            json!({"frameId": frame, "worldName": "synthesis-input"}),
                        )
                        .await?;
                    let Some(c) = world["executionContextId"].as_i64() else {
                        return Ok(true);
                    };
                    *lock(&tab.input_world) = Some(c);
                    c
                }
            };
            let r = self
                .call(
                    tab,
                    "Runtime.evaluate",
                    json!({"expression": TYPING_BLOCKED_JS, "contextId": ctx, "returnByValue": true}),
                )
                .await;
            match r {
                Ok(v) if v.get("exceptionDetails").is_none() => {
                    return Ok(v["result"]["value"] != json!(false));
                }
                _ => *lock(&tab.input_world) = None,
            }
        }
        Ok(true)
    }

    pub async fn wait_for(&self, what: WaitFor, timeout: Duration) -> Result<()> {
        let expr = match &what {
            WaitFor::Text(t) => format!(
                "!!document.body && document.body.innerText.includes({})",
                json!(t)
            ),
            WaitFor::Selector(s) => format!("!!document.querySelector({})", json!(s)),
            WaitFor::NetworkIdle => return self.wait_idle(timeout).await,
            WaitFor::Sleep(d) => {
                tokio::time::sleep((*d).min(timeout)).await;
                return Ok(());
            }
        };
        let deadline = Instant::now() + timeout;
        loop {
            let tab = self.current()?;
            // An error here is usually a navigation tearing down the context: keep polling.
            if self.eval(&tab, &expr).await.is_ok_and(|v| v == true) {
                return Ok(());
            }
            if Instant::now() > deadline {
                return Err(BrowserError::Timeout(format!("wait_for {what:?}")));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// `browser.view`: starts (`on`) or stops the live view of the current tab. Frames are read from
    /// [`Self::frames`]; none is produced while the view is off. Calling it with `on` again re-targets the
    /// view to the tab that is current now (cancelling or failing the call leaves the view off; the caller must call it again after `select_tab`, `new_tab`, `close_tab`
    /// or a popup: the view never follows a tab by itself). It deliberately skips `guard_capture`: the
    /// frames go to the person's own window, never to the model. `max_w`/`max_h` are in 1..=4096 (the decode cap of spec 2.3).
    pub async fn view(&self, on: bool, max_w: u32, max_h: u32) -> Result<()> {
        self.view_with(on, max_w, max_h, None).await
    }

    /// Like [`Self::view`], but the current tab's viewport becomes `m` (the pane's size at the window's scale
    /// factor, headless only) and the cast is as large as `m.pixels()`, at high quality: a frame the pane draws
    /// 1:1. Calling it again with another `m` resizes. Turning the view off or re-targeting it puts the old tab's
    /// configured viewport back. The agent's screenshots do not see it (`screenshot` restores the configured
    /// viewport around the capture).
    pub async fn view_fit(&self, on: bool, m: ViewMetrics) -> Result<()> {
        let (w, h) = m.pixels();
        self.view_with(on, w, h, Some(m)).await
    }

    async fn view_with(
        &self,
        on: bool,
        max_w: u32,
        max_h: u32,
        fit: Option<ViewMetrics>,
    ) -> Result<()> {
        let _one_at_a_time = self.view_lock.lock().await;
        self.view_locked(on, max_w, max_h, fit).await
    }

    /// `view_with` while the caller holds `view_lock`.
    async fn view_locked(
        &self,
        on: bool,
        max_w: u32,
        max_h: u32,
        fit: Option<ViewMetrics>,
    ) -> Result<()> {
        let ok = (1..=4096).contains(&max_w) && (1..=4096).contains(&max_h);
        if on && !ok {
            return Err(BrowserError::Refused(
                "view size must be 1..=4096 pixels".into(),
            ));
        }
        let tab = if on { Some(self.current()?) } else { None };
        // If this future is cancelled (timeout, select) the view ends up off, never half-open.
        let mut off_on_drop = ViewOff(Some(&self.cdp.screencast));
        // Slot first: a frame already in flight for the old view must not be shown (or acked) as new.
        let (old, generation) = self
            .cdp
            .screencast
            .activate(tab.as_ref().map(|t| t.session.clone()));
        // Also stops a cast a cancelled call may have left running (Chrome refuses a second start).
        for s in old.iter().chain(tab.as_ref().map(|t| &t.session)) {
            let _ = self
                .cdp
                .send(Some(s), "Page.stopScreencast", json!({}))
                .await;
        }
        // the tab that followed the pane goes back to the configured viewport, unless it is re-fitted below
        let prev = lock(&self.fitted).take();
        if let Some((s, _)) = prev
            && !(fit.is_some() && tab.as_ref().is_some_and(|t| t.session == s))
        {
            let _ = self.set_metrics(&s, self.opts.viewport, 1.0).await;
        }
        let Some(tab) = tab else {
            off_on_drop.0 = None;
            return Ok(());
        };
        if let Some(m) = fit.filter(|_| self.opts.headless) {
            self.set_metrics(&tab.session, (m.width, m.height), m.scale)
                .await?;
            *lock(&self.fitted) = Some((tab.session.clone(), m));
        }
        // The pipe is ordered: every frame of the old cast was dispatched before the stop answer came
        // back, so from here on frames are the new cast's. Opening before `startScreencast` (not after
        // its answer) keeps a first frame that arrives right behind that answer.
        self.cdp.screencast.open(generation);
        let params = json!({"format": "jpeg", "quality": VIEW_QUALITY, "maxWidth": max_w, "maxHeight": max_h});
        let r = self.call(&tab, "Page.startScreencast", params).await;
        if r.is_ok() {
            off_on_drop.0 = None; // keep the view on
        }
        r.map(drop)
    }

    /// The consumer end of the live view (one shared slot; see [`FrameStream::next`]).
    pub fn frames(&self) -> FrameStream {
        FrameStream {
            slot: self.cdp.screencast.clone(),
            cdp: Arc::downgrade(&self.cdp),
        }
    }

    pub async fn screenshot(&self, full_page: bool) -> Result<Screenshot> {
        self.capture(full_page, false).await
    }

    /// The person set `synt.browser.screenshots` to `allow`: no secret guard (a typed secret does not refuse
    /// the capture), but password-like fields are shown as `***` during it (see `MASKER_JS`) and
    /// put back right after. Everything else drawn on the page is in the image as the page shows it.
    pub async fn screenshot_allowed(&self, full_page: bool) -> Result<Screenshot> {
        self.capture(full_page, true).await
    }

    async fn capture(&self, full_page: bool, allow: bool) -> Result<Screenshot> {
        let tab = self.current()?;
        if !allow {
            self.guard_capture(&tab, false).await?;
        }
        // The person's pane resizes the viewport of the viewed tab; the agent's screenshots keep the configured
        // size (and the page its layout), so the viewport goes back for the capture and is fitted again after.
        let _no_resize = self.view_lock.lock().await;
        let fitted = lock(&self.fitted)
            .clone()
            .filter(|(s, _)| *s == tab.session);
        if fitted.is_some() {
            self.set_metrics(&tab.session, self.opts.viewport, 1.0)
                .await?;
        }
        let mut params = json!({"format": "png"});
        if full_page {
            let m = self.call(&tab, "Page.getLayoutMetrics", json!({})).await?;
            let (w, h) = (
                m["cssContentSize"]["width"].as_f64().unwrap_or(0.0),
                m["cssContentSize"]["height"].as_f64().unwrap_or(0.0),
            );
            params["captureBeyondViewport"] = json!(true);
            // Chrome fails on huge captures, so cap the height.
            params["clip"] =
                json!({"x": 0, "y": 0, "width": w, "height": h.min(16384.0), "scale": 1});
        }
        // Right after a navigation Chrome can answer "Unable to capture screenshot" until the new page has
        // produced its first frame (seen on loaded macOS runners). It is not a refusal: retry briefly,
        // re-checking the secret guard before every attempt.
        let mut retries = 0;
        let mut masker = None;
        let r = async {
            loop {
                if allow {
                    // again before every attempt: a re-render may have put a value back
                    self.mask_fields(&tab, &mut masker).await?;
                }
                match self
                    .call(&tab, "Page.captureScreenshot", params.clone())
                    .await
                {
                    Err(BrowserError::Cdp { message, .. })
                        if retries < 10 && message.contains("Unable to capture screenshot") =>
                    {
                        retries += 1;
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        if !allow {
                            self.guard_capture(&tab, false).await?;
                        }
                    }
                    r => break r,
                }
            }
        }
        .await;
        if let Some(m) = masker {
            m.restore().await;
        }
        if let Some((_, m)) = fitted {
            // Fits again and restarts the cast: on a page that does not repaint, Chrome would otherwise keep
            // the frame of the configured viewport as the last one.
            let (w, h) = m.pixels();
            let _ = self.view_locked(true, w, h, Some(m)).await;
        }
        let r = r?;
        let png = base64::engine::general_purpose::STANDARD
            .decode(r["data"].as_str().unwrap_or(""))
            .map_err(|e| BrowserError::Page(format!("bad screenshot data: {e}")))?;
        let n = self.shots.fetch_add(1, Ordering::Relaxed) + 1;
        let path = self.opts.artifact_dir.join(format!("screenshot-{n}.png"));
        write_private(&self.opts.artifact_dir, &path, &png)?;
        Ok(Screenshot { png, path })
    }

    /// Masks the password-like fields of `tab`, installing the masker first (or anew when its document is
    /// gone). An error means nothing was proven masked: no capture.
    async fn mask_fields(&self, tab: &Tab, masker: &mut Option<Masker>) -> Result<()> {
        if let Some(m) = masker
            && m.call("mask").await.is_ok()
        {
            return Ok(());
        }
        // restored here, in order: its drop-spawned restore could run after the new mask and unmask the capture
        if let Some(old) = masker.take() {
            old.restore().await;
        }
        let failed = || BrowserError::Page("masking the page's fields failed".into());
        let tree = self.call(tab, "Page.getFrameTree", json!({})).await?;
        let frame = tree["frameTree"]["frame"]["id"]
            .as_str()
            .ok_or_else(failed)?;
        let world = self
            .call(
                tab,
                "Page.createIsolatedWorld",
                json!({"frameId": frame, "worldName": "synthesis-mask"}),
            )
            .await?;
        let o = self
            .call(
                tab,
                "Runtime.evaluate",
                json!({"expression": MASKER_JS, "contextId": world["executionContextId"].as_i64().ok_or_else(failed)?}),
            )
            .await?;
        let object = o["result"]["objectId"].as_str().ok_or_else(failed)?;
        // armed before the first `mask` is sent, so a cancelled call cannot leave fields masked
        let m = masker.insert(Masker {
            cdp: self.cdp.clone(),
            session: tab.session.clone(),
            object: object.to_owned(),
            armed: true,
        });
        m.call("mask").await
    }

    /// Console messages from `cursor`, optionally one level. Returns the next cursor.
    pub fn console_messages(
        &self,
        cursor: usize,
        level: Option<&str>,
    ) -> (Vec<ConsoleMessage>, usize) {
        let l = lock(&self.logs);
        let out = l
            .console
            .iter()
            .skip(cursor)
            .filter(|m| level.is_none_or(|v| m.level == v))
            .cloned()
            .collect();
        (out, l.console.len())
    }

    pub fn exceptions(&self) -> Vec<JsException> {
        lock(&self.logs).exceptions.clone()
    }

    pub fn network_requests(
        &self,
        cursor: usize,
        failed_only: bool,
    ) -> (Vec<NetworkRequest>, usize) {
        let l = lock(&self.logs);
        let out = l
            .network
            .iter()
            .skip(cursor)
            .filter(|r| !failed_only || r.is_failure())
            .cloned()
            .collect();
        (out, l.network.len())
    }

    /// Kills the whole browser process tree and removes the profile. Idempotent.
    /// `Browser.close` first, so Chrome flushes the profile's cookies to disk; then `close`.
    pub async fn close_graceful(&self) -> Result<()> {
        let _ = tokio::time::timeout(
            Duration::from_secs(3),
            self.cdp.send(None, "Browser.close", json!({})),
        )
        .await;
        if let Some(child) = self.child.lock().await.as_mut() {
            let _ = tokio::time::timeout(Duration::from_secs(8), child.wait()).await;
        }
        self.close().await
    }

    pub async fn close(&self) -> Result<()> {
        self.cdp.screencast.close();
        self.events.abort();
        if let Some(mut child) = self.child.lock().await.take() {
            let _ = child.start_kill(); // errors mean "already gone"
            // Bounded: a Windows job-object wait must never hang a caller (CI sat 15 min).
            let _ = tokio::time::timeout(Duration::from_secs(10), child.wait()).await;
            // SIGKILL is asynchronous and the leader may already be reaped (graceful exit), so its
            // helpers (crashpad, zygote) can outlive `wait`: hold until the group is gone.
            #[cfg(unix)]
            {
                let mut left = 50;
                while group_alive(self.pid) {
                    left -= 1;
                    if left == 0 {
                        eprintln!(
                            "synthesis-browser: process group {} still has members 5 s after kill",
                            self.pid
                        );
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        }
        lock(&self.profile_lock).take(); // the profile is free only once the browser is gone
        let profile = lock(&self.profile).take();
        if let Some(p) = profile {
            // Windows keeps files locked until every process of the job has exited: retry with a
            // bounded backoff, then leave the directory (it is under the OS temp dir) instead of failing.
            let path = p.keep();
            for attempt in 0..20 {
                match std::fs::remove_dir_all(&path) {
                    Ok(()) => return Ok(()),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                    Err(e) if attempt == 19 => {
                        eprintln!(
                            "synthesis-browser: could not remove profile {}: {e}",
                            path.display()
                        );
                    }
                    Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
                }
            }
        }
        Ok(())
    }
}

/// SIGKILL to the whole group `pgid` (the browser is its leader). pid 0 is never a group.
#[cfg(unix)]
fn kill_group(pgid: u32) {
    if let Some(p) = i32::try_from(pgid)
        .ok()
        .and_then(rustix::process::Pid::from_raw)
    {
        let _ = rustix::process::kill_process_group(p, rustix::process::Signal::KILL);
    }
}

/// kill(-pgid, 0): does the group still have a member (a zombie counts)? pid 0 is never a group.
#[cfg(unix)]
fn group_alive(pgid: u32) -> bool {
    i32::try_from(pgid)
        .ok()
        .and_then(rustix::process::Pid::from_raw)
        .is_some_and(|p| rustix::process::test_kill_process_group(p).is_ok())
}

#[cfg(test)]
mod tests {
    #[test]
    fn credentialed_page_urls() {
        use super::url_credentialed as c;
        assert!(c("!"));
        assert!(c("https://bob:pw@example.com/"));
        assert!(c("https://example.com/cb?access_token=abc"));
        assert!(!c("https://example.com/docs?page=2"));
    }

    /// The connect-src CSP is only a guard while nothing turns CSP off for a page.
    #[test]
    fn nothing_bypasses_csp() {
        let src = include_str!("lib.rs");
        let needle = ["setBypass", "CSP"].concat();
        assert_eq!(
            src.matches(needle.as_str()).count(),
            1,
            "only this test names it"
        );
    }

    use super::*;

    /// A child session whose `Network.enable` fails (so its rebinding check could never run) is
    /// closed and never resumed. Fake CDP peer over a duplex pipe.
    #[tokio::test]
    async fn child_session_without_network_enable_is_closed_not_resumed() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
        let (client_r, mut peer_w) = tokio::io::duplex(8192);
        let (client_w, peer_r) = tokio::io::duplex(8192);
        let cdp = Arc::new(Cdp::from_pipe(client_r, client_w, 16));
        let params = json!({"sessionId": "C1", "waitingForDebugger": true,
            "targetInfo": {"type": "iframe", "targetId": "T1"}});
        let task = tokio::spawn(secure_child(cdp, params));
        let mut peer_r = tokio::io::BufReader::new(peer_r);
        let mut methods = Vec::new();
        while methods.last().map(String::as_str) != Some("Target.closeTarget") {
            let mut buf = Vec::new();
            tokio::time::timeout(Duration::from_secs(5), peer_r.read_until(0, &mut buf))
                .await
                .unwrap()
                .unwrap();
            buf.pop();
            let req: Value = serde_json::from_slice(&buf).unwrap();
            let method = req["method"].as_str().unwrap().to_owned();
            let reply = if method == "Network.enable" {
                json!({"id": req["id"], "error": {"code": -32000, "message": "denied"}})
            } else {
                json!({"id": req["id"], "result": {}})
            };
            peer_w
                .write_all(format!("{reply}\0").as_bytes())
                .await
                .unwrap();
            methods.push(method);
        }
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap();
        assert!(methods.iter().any(|m| m == "Network.enable"), "{methods:?}");
        assert!(
            !methods
                .iter()
                .any(|m| m == "Runtime.runIfWaitingForDebugger"),
            "{methods:?}"
        );
    }

    #[test]
    fn the_view_follows_the_pane_size_and_scale() {
        let m =
            |w, h, s| ViewMetrics::fit(w, h, s).map(|m| (m.width, m.height, m.scale, m.pixels()));
        // pane x scale; the size is floored, the frame rounded
        assert_eq!(m(900., 600., 2.), Some((900, 600, 2., (1800, 1200))));
        assert_eq!(m(900.9, 600.5, 1.25), Some((900, 600, 1.25, (1125, 750))));
        // too small: the minimum side; scale under 1 or over 4 is clamped
        assert_eq!(m(10., 20., 0.5), Some((100, 100, 1., (100, 100))));
        assert_eq!(m(400., 300., 9.), Some((400, 300, 4., (1600, 1200))));
        // too big: the frame stays within the decode cap, so the sharpness gives, not the layout size
        assert_eq!(
            m(3000., 1000., 2.),
            Some((3000, 1000, 4096. / 3000., (4096, 1365)))
        );
        assert_eq!(m(9000., 5000., 2.), Some((4096, 4096, 1., (4096, 4096))));
        // not a size
        for bad in [
            (0., 600., 2.),
            (900., -1., 2.),
            (f64::NAN, 600., 2.),
            (900., 600., 0.),
            (900., 600., f64::INFINITY),
        ] {
            assert_eq!(ViewMetrics::fit(bad.0, bad.1, bad.2), None, "{bad:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn group_alive_follows_a_real_group_and_never_pid_zero() {
        use std::os::unix::process::CommandExt;
        let mut c = std::process::Command::new("sleep");
        let mut child = c.arg("30").process_group(0).spawn().unwrap();
        assert!(group_alive(child.id()));
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(!group_alive(child.id()));
        assert!(!group_alive(0));
    }

    #[tokio::test]
    async fn tcp_transport_refuses_persistent_profiles_and_the_login_window() {
        let env = Env::default();
        for (headless, profile) in [(true, Some(PathBuf::from("/p"))), (false, None)] {
            let mut o = BrowserOptions::new("/a");
            o.transport = Transport::Tcp;
            o.headless = headless;
            o.profile = profile;
            let e = BrowserRuntime::launch(o, &env)
                .await
                .err()
                .unwrap()
                .to_string();
            assert!(
                e.contains("unsupported") && e.contains("pipe transport"),
                "{e}"
            );
        }
    }

    #[test]
    fn stderr_listening_line_gives_the_ws_url() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("stderr.log");
        std::fs::write(
            &f,
            "[1:2:INFO] x\nDevTools listening on ws://127.0.0.1:5555/devtools/browser/abc\n",
        )
        .unwrap();
        assert_eq!(
            listening_url(&f).as_deref(),
            Some("ws://127.0.0.1:5555/devtools/browser/abc")
        );
        std::fs::write(&f, "DevTools listening on ws://evil.example:1/x\n").unwrap();
        assert_eq!(listening_url(&f), None);
    }

    #[test]
    fn key_table() {
        assert_eq!(key_def("Enter").unwrap().3.as_deref(), Some("\r"));
        assert_eq!(key_def("Tab").unwrap().2, 9);
        let (k, code, vk, text) = key_def("a").unwrap();
        assert_eq!(
            (k.as_str(), code.as_str(), vk, text.as_deref()),
            ("a", "KeyA", 65, Some("a"))
        );
        assert!(key_def("Ctrl+A").is_none());
        assert!(key_def("").is_none());
    }
}
