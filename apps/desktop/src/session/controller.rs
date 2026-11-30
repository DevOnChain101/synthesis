//! One session apart from the surface that shows it: the engine's state, how it is started, handed over and
//! closed, and what the engine's messages and the person's lines do to it. Nothing here draws or holds a window:
//! what a surface has to do next (scroll, redraw, spawn a task, read the store) is returned to it, and the surface
//! does it in the same update. The tasks themselves still belong to the surface (spec 5.9, A2b).

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::channel::{mpsc, oneshot};
use gpui::{App, AppContext as _};
use synthesis_config::Env;
use synthesis_session::trust::TrustRecord;

use crate::engine::{self, Args, Engine, UiMsg};
use crate::live::{Live, Submitted, now_ms};
use crate::tui_view::select;

/// What the live view needs from `main`: the environment snapshot and the flags.
#[derive(Clone)]
pub struct LiveCfg {
    pub env: Env,
    pub args: Args,
    /// Canonical start folder.
    pub project: PathBuf,
    /// The project root `--trust-project` was granted for.
    pub granted: PathBuf,
    pub synthesis_home: PathBuf,
    /// The user's home, for `~` in the panels.
    pub home: Option<String>,
    pub tz_min: i32,
    /// `synt.tui` of the user settings (panels, thinking, verbose, expanded output).
    pub tui: synthesis_settings::UiSettings,
}

/// A strictly increasing stamp (no ties): the order sessions were last given a task or answered in.
fn stamp() -> u64 {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    N.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
}

/// Where a relaunch goes.
pub enum Target {
    /// A stored session, continued in place.
    Resume(String),
    /// The same session on this `provider/model`.
    Model(String),
    /// A fresh session in this folder.
    New(PathBuf),
    /// Hide the session we came from and open a fresh one in its folder.
    Close,
    /// `/close-workspace` in the open folder (the workspace key): close every session of it that no
    /// other process holds, then open a fresh one in the folder.
    CloseWorkspace(String),
    /// The same session, its folder trusted for project config (the Trust dialog). `Some(choice)` in WSL mode:
    /// the person's choice goes to the engine, which decides and stores it; `None`: the local engine's grant.
    Trust(Option<synthesis_app::engine_methods::Mode>),
}

/// What the worker thread hands back.
pub struct Launched {
    pub engine: Engine,
    pub rx: mpsc::UnboundedReceiver<UiMsg>,
    /// The stored conversation of a resumed session.
    pub replay: Option<synthesis_view::state::ViewState>,
    /// The model the session runs on when the person chose one (kept for later relaunches).
    pub model: Option<String>,
}

/// Hands the built engine to the window; when the window is gone (the view was closed mid-start) nobody else
/// owns it, so it is closed here (MCP servers, browser, session lock).
pub(crate) fn deliver(tx: oneshot::Sender<Result<Launched, String>>, r: Result<Launched, String>) {
    if let Err(Ok(l)) = tx.send(r) {
        engine::close_shared(Arc::new(l.engine));
    }
}

/// The receiving end of a build: whatever engine it holds when it is dropped (the view was released, the task
/// replaced by a newer launch, or the update found no entity) is closed, never leaked.
pub(crate) struct EngineRx {
    pub rx: oneshot::Receiver<Result<Launched, String>>,
    pub got: Option<Result<Launched, String>>,
}

impl Drop for EngineRx {
    fn drop(&mut self) {
        // closing first makes a late `send` fail, which `deliver` closes on the worker thread
        self.rx.close();
        let late = self.rx.try_recv().ok().flatten();
        for r in [self.got.take(), late] {
            if let Some(Ok(l)) = r {
                engine::close_shared(Arc::new(l.engine));
            }
        }
    }
}

/// Background closes of closed embedded frames' engines, joined on quit.
static CLOSING: std::sync::Mutex<Vec<std::thread::JoinHandle<()>>> =
    std::sync::Mutex::new(Vec::new());

/// Closes `e` on its own thread (the close waits for the engine's last users, up to 5 s: never on the UI
/// thread). Quitting waits for it (`join_closing`), so the engine's orderly stop is never skipped; the
/// receiver fires once the session lock is free.
fn close_off_thread(e: Arc<Engine>) -> oneshot::Receiver<()> {
    let (tx, rx) = oneshot::channel();
    let h = std::thread::spawn(move || {
        if let Some(m) = engine::close_shared(e) {
            eprintln!("synthesis-desktop: {m}");
        }
        let _ = tx.send(());
    });
    if let Ok(mut v) = CLOSING.lock() {
        v.retain(|h| !h.is_finished());
        v.push(h);
    }
    rx
}

/// Waits for every background close (the process is going away).
pub(crate) fn join_closing() {
    let pending: Vec<_> = CLOSING
        .lock()
        .map(|mut v| v.drain(..).collect())
        .unwrap_or_default();
    for h in pending {
        let _ = h.join();
    }
}

/// The store's refusal of a second writer (`synthesis_session::Error::Locked`).
pub(crate) const LOCKED: &str = "open for writing in another process";

/// The refusal made actionable: which mode holds the session and how to move it.
pub(crate) fn locked_hint(embedded: bool) -> String {
    if embedded {
        "this session is open in the TUI (or another synt process): let its turn finish or stop it there, \
         then switch back to Super Agent (an idle session is handed over on the switch) and send again"
    } else {
        "this session is running in a Super Agent tab (or another synt process): let its turn finish or \
         stop it there, then switch to the TUI (an idle session is handed over on the switch)"
    }
    .into()
}

/// Why the engine did not start, for the chat. A missing model gets the setup card of `synt`.
pub fn startup_failure(e: &str) -> String {
    if e.starts_with("no model configured") {
        [
            "Synthesis needs a model and an API key before it can run a task.".to_string(),
            format!("why: {e}"),
            String::new(),
            "1. Keep the key in an environment variable you manage (never in a repository):".into(),
            "    export MY_PROVIDER_KEY=...".into(),
            "2. Point your user config at it, in $SYNT_HOME/synt.json (~/.synt by default):".into(),
            r#"    {"$schema": "config.json/v1", "model": "anthropic/<model>","#.into(),
            r#"     "providers": {"anthropic": {"apiKey": "{env:MY_PROVIDER_KEY}"}}}"#.into(),
            "3. `synt models` lists what is configured, `synt doctor` checks the installation;"
                .into(),
            "   or start the app once with `--model provider/model`.".into(),
        ]
        .join("\n")
    } else {
        format!("cannot start the engine: {e}")
    }
}

/// Undoes the rows an answer wrote (the restart it asked for failed): a row that did not exist before is
/// removed, one that did is put back as it was. What could not be undone is returned, for a note.
pub(crate) fn forget(
    home: &Path,
    user_home: &Option<PathBuf>,
    rows: &mut Vec<(PathBuf, Option<TrustRecord>)>,
) -> Vec<String> {
    use synthesis_session::trust as tr;
    let policy = tr::Policy {
        home: user_home.clone(),
        synt_home: home.to_path_buf(),
    };
    let mut failed = vec![];
    for (root, prev) in rows.drain(..) {
        let r = match prev {
            Some(r) => tr::restore(home, &r, &policy).map(|()| false),
            None => tr::revoke(home, &root.to_string_lossy()),
        };
        if let Err(e) = r {
            failed.push(format!("{}: {e}", engine::display_path(&root)));
        }
    }
    failed
}

/// The note for what [`forget`] could not undo.
pub(crate) fn forget_note(failed: &[String]) -> Option<String> {
    (!failed.is_empty()).then(|| {
        format!(
            "trust store: could not undo the remembered trust of {}; check /trust",
            failed.join("; ")
        )
    })
}

/// What the surface needs to build the engine of a start [`SessionController::prepare_start`] accepted.
pub(crate) struct Start {
    /// The chat on screen is not the new session's: the list starts over.
    pub reset_list: bool,
    pub cfg: Arc<LiveCfg>,
    pub trust: Option<(PathBuf, Option<String>, bool)>,
    pub model: Option<String>,
}

/// What [`SessionController::hold`] did with a line that has to wait for the engine.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Hold {
    /// One line already waits: this one stays in the box.
    Full,
    /// No start is under way: the surface starts this stored session (empty: a new one), then asks
    /// [`SessionController::start_refused`].
    Open(String),
    /// A start is under way: the line (if any) waits for it.
    Held,
}

/// What a batch of engine messages asks the surface to do.
pub(crate) struct Applied {
    /// `synt stop` ended the session: this engine is closed off the UI thread.
    pub stopped: Option<Arc<Engine>>,
    /// A turn ended.
    pub ended: bool,
}

pub struct SessionController {
    pub live: Live,
    pub cfg: Arc<LiveCfg>,
    /// The model chosen with `/model`, applied to every relaunch until a resume.
    pub model_override: Option<String>,
    /// The project root the person trusted for THIS session (Trust dialog): kept over the restarts that
    /// continue the session (`/model`), dropped by any other launch. Never stored.
    pub session_trust: Option<(PathBuf, Option<String>, bool)>,
    /// Roots written to the trust store by the answer that restarts the session: removed again when the
    /// trusted restart fails.
    pub pending_remember: Vec<(PathBuf, Option<TrustRecord>)>,
    /// A line typed while the engine was not there yet (a previewed session starts, or a relaunch runs): it is
    /// handled as soon as the engine is attached.
    pub(crate) after_start: Option<String>,
    /// When the person last gave this session a task, or the orchestrator did or answered (`stamp`): the mode
    /// switch focuses the session with the highest. 0: never.
    pub(crate) activity: Cell<u64>,
    /// `set_live` fed the conversation: no engine is launched.
    pub(crate) fixture: bool,
    /// The last active sessions changed and are not written yet.
    pub(crate) active_dirty: bool,
    /// The `desktop-state.json` scope `live.active` belongs to (`None`: a remote engine that is not a WSL
    /// distro, nothing is kept).
    pub(crate) active_scope: Option<String>,
}

impl SessionController {
    /// A session with no engine yet.
    pub(crate) fn new(cfg: LiveCfg) -> Self {
        let mut live = Live::new();
        live.active = select::LastActive(crate::last_session::load_active(
            &cfg.synthesis_home,
            crate::last_session::LOCAL,
        ));
        live.show_thinking = cfg.tui.show_thinking;
        live.verbose = cfg.tui.verbose;
        Self {
            live,
            cfg: Arc::new(cfg),
            model_override: None,
            session_trust: None,
            pending_remember: vec![],
            after_start: None,
            activity: Default::default(),
            fixture: false,
            active_dirty: false,
            active_scope: Some(crate::last_session::LOCAL.into()),
        }
    }

    /// Accepts a start or relaunch to `target`: the old engine is let go and the state says "starting".
    /// `None`: refused (the reason is a note) or a fixture; nothing is to be built.
    pub(crate) fn prepare_start(&mut self, target: &Option<Target>) -> Option<Start> {
        if let Some(why) = self.live.engine_switch_blocker() {
            self.live.note(why, true);
            return None;
        }
        if self.fixture {
            return None;
        }
        // the old conversation stays on screen until the new engine replaces it: no blank frame; a preview
        // of the session about to resume stays too, any other preview is not the new session
        let reset_list = !matches!(target, Some(Target::Resume(id)) if self.live.preview.as_ref().is_some_and(|p| p.sid == *id));
        if reset_list {
            self.live.preview = None;
        }
        self.live.starting = true;
        // an unreadable setting shows no "starting distro": the build reports it
        self.live.starting_distro = crate::wsl::enabled(&self.cfg.synthesis_home).unwrap_or(false);
        self.live.engine = None;
        // `session_trust` names its root and `launch_common` applies it only to that root, so a session-only
        // trust with a manifest stays across sessions of the same folder. A remembered one lives in the store
        // (which honours /trust revoke), and one without a manifest would skip the change check: neither carries
        if !matches!(target, Some(Target::Trust(_)))
            && self
                .session_trust
                .as_ref()
                .is_some_and(|(_, manifest, exec)| manifest.is_none() || !exec)
        {
            self.session_trust = None;
        }
        Some(Start {
            reset_list,
            cfg: self.cfg.clone(),
            trust: self.session_trust.clone(),
            model: self.model_override.clone(),
        })
    }

    /// The trusted restart did not happen: the rows its answer wrote are undone.
    fn undo_remembered(&mut self, why: &str) {
        if self.pending_remember.is_empty() {
            return;
        }
        let failed = forget(
            &self.cfg.synthesis_home,
            &self.cfg.home.as_deref().map(PathBuf::from),
            &mut self.pending_remember,
        );
        if let Some(n) = forget_note(&failed) {
            self.live.note(n, true);
        }
        self.live
            .note(format!("trust was not remembered: {why}"), true);
    }

    /// The build of a start came back. `Some`: the engine is attached and the surface pumps these messages;
    /// `None`: it failed (said in the chat, a held line goes back to the box).
    pub(crate) fn attach(
        &mut self,
        r: Result<Launched, String>,
        embedded: bool,
    ) -> Option<mpsc::UnboundedReceiver<UiMsg>> {
        self.live.starting = false;
        let l = match r {
            Err(e) => {
                let hint = e.contains(LOCKED).then(|| locked_hint(embedded));
                self.live.returned_prompt =
                    self.after_start.take().or(self.live.returned_prompt.take());
                self.session_trust = None;
                self.undo_remembered("the trusted restart failed");
                self.live
                    .note(hint.unwrap_or_else(|| startup_failure(&e)), true);
                if e.starts_with("no model configured") {
                    self.live.open_setup(&e, now_ms());
                }
                return None;
            }
            Ok(l) => l,
        };
        // a restart that fell back to untrusted keeps no trust to carry
        if !l.engine.trusted {
            self.session_trust = None;
            self.undo_remembered("the session could not restart trusted");
        }
        self.pending_remember.clear();
        self.model_override = l.model;
        // the next launch starts here (best effort: a state file that cannot be written loses only that)
        if !l.engine.is_remote() && !self.fixture && !embedded {
            let _ = crate::last_session::save(
                &self.cfg.synthesis_home,
                crate::last_session::LOCAL,
                &crate::last_session::Last {
                    sid: l.engine.sid.clone(),
                    root: l.engine.cwd.clone(),
                },
            );
        }
        // each scope (local, one WSL distro) keeps its own last active sessions
        let scope =
            crate::last_session::scope(l.engine.is_remote(), l.engine.remote_distro.as_deref());
        if scope != self.active_scope {
            self.live.active = select::LastActive(
                scope
                    .as_deref()
                    .map(|s| crate::last_session::load_active(&self.cfg.synthesis_home, s))
                    .unwrap_or_default(),
            );
            (self.active_scope, self.active_dirty) = (scope, false);
        }
        self.live.attach(Arc::new(l.engine), l.replay);
        self.live.session_grant = self
            .session_trust
            .as_ref()
            .filter(|t| t.2)
            .map(|t| t.0.to_string_lossy().into_owned());
        Some(l.rx)
    }

    /// Applies the engine's messages, in order.
    pub(crate) fn apply(&mut self, batch: Vec<UiMsg>) -> Applied {
        let now = now_ms();
        let mut ended = false;
        let mut stopped = false;
        for m in batch {
            stopped |= matches!(m, UiMsg::Stopped);
            ended |= self.live.on_msg(m, now);
        }
        let stopped = if stopped {
            self.live.engine.take()
        } else {
            None
        };
        if ended {
            // a turn that ends is the session's answer: it counts as activity
            self.activity.set(stamp());
        }
        Applied { stopped, ended }
    }

    /// The model reads a `!cmd`'s output before anything queued starts. True: that turn is the next one.
    pub(crate) fn follow_up(&mut self) -> bool {
        let Some(e) = self.live.engine.clone() else {
            return false;
        };
        if !e.take_followup() {
            return false;
        }
        self.live.busy = true;
        if let Err(why) = e.send_followup() {
            self.live.busy = false;
            self.live.note(why, true);
        }
        true
    }

    /// Gives the engine a line (`!cmd` / `!!cmd`, or a prompt with the attached images). False: there is no
    /// engine and nothing happened.
    pub(crate) fn send(&mut self, text: String, embedded: bool, cx: &App) -> bool {
        let Some(e) = self.live.engine.clone() else {
            return false;
        };
        self.activity.set(stamp());
        let (ws, sid) = (self.live.live_ws_key(), self.live.sid.clone());
        self.remember_active(&ws, &sid);
        self.save_active(embedded, cx);
        let started = match text.strip_prefix('!') {
            // `!cmd` / `!!cmd` (record only), as in the CLI
            Some(rest) => {
                let (record_only, cmd) = match rest.strip_prefix('!') {
                    Some(c) => (true, c),
                    None => (false, rest),
                };
                e.user_command(cmd.trim().to_string(), record_only)
            }
            None => e.send_images(text, self.live.take_images()),
        };
        if let Err(why) = started {
            self.live.busy = false;
            self.live.note(why, true);
        }
        true
    }

    /// Send now: the harness takes the line at the next safe point (`UiMsg::SendFailed` if not).
    pub(crate) fn inject(&mut self, to: String, text: String) {
        // refused before it was sent (engine closed): the line goes back to the queue, never lost
        if let Some(Err(why)) = self
            .live
            .engine
            .clone()
            .map(|e| e.send_now(to.clone(), text.clone()))
        {
            let why = why.to_string();
            self.live
                .on_msg(UiMsg::SendFailed { to, text, why }, now_ms());
        }
    }

    /// The queued row's "Send now" and remove controls. `Some((to, text))`: a line to [`Self::inject`].
    pub(crate) fn queue_row(&mut self, i: usize, send_now: bool) -> Option<(String, String)> {
        if !send_now {
            self.live.queue.remove(i);
            return None;
        }
        match self.live.send_queued_now(i) {
            Submitted::Inject { to, text } => Some((to, text)),
            _ => None,
        }
    }

    /// `text` (maybe empty: Enter on a previewed session) has to wait for the engine.
    pub(crate) fn hold(&mut self, text: &str) -> Hold {
        let line = (!text.trim().is_empty()).then(|| text.to_string());
        if line.is_some() && self.after_start.is_some() {
            self.live.note(
                "one line is already waiting for the session to start",
                false,
            );
            return Hold::Full;
        }
        if !self.live.starting {
            let id = self
                .live
                .preview
                .as_ref()
                .map(|p| p.sid.clone())
                .unwrap_or_default();
            self.after_start = line;
            return Hold::Open(id);
        }
        if line.is_some() {
            self.after_start = line;
        }
        Hold::Held
    }

    /// After [`Hold::Open`]: true when no start came of it (a task runs, a /rewind is open): the engine stays,
    /// nothing is held and the box keeps the text.
    pub(crate) fn start_refused(&mut self) -> bool {
        if !self.live.starting {
            self.after_start = None;
        }
        !self.live.starting
    }

    /// `sid` is now the last active session of workspace `ws` (focused, started or sent to).
    pub(crate) fn remember_active(&mut self, ws: &str, sid: &str) {
        if self.live.active.set(ws, sid) {
            self.active_dirty = true;
        }
    }

    /// Writes the last active sessions when they changed (best effort, off the UI thread, local store only;
    /// never for an embedded frame).
    pub(crate) fn save_active(&mut self, embedded: bool, cx: &App) {
        let Some(scope) = self.active_scope.clone() else {
            return;
        };
        if !self.active_dirty || self.fixture || embedded {
            return;
        }
        self.active_dirty = false;
        let (home, map) = (self.cfg.synthesis_home.clone(), self.live.active.0.clone());
        cx.background_spawn(async move {
            let _ = crate::last_session::save_active(&home, &scope, &map);
        })
        .detach();
    }

    /// The conductor's approved line goes to this session's running task (fenced, never the person's own line).
    pub(crate) fn send_via_conductor(
        &self,
        text: String,
        approval: synthesis_harness::PersonApproved,
    ) -> Result<(), String> {
        let e = self.live.engine.clone();
        let e = e.ok_or("the session has no engine yet")?;
        self.activity.set(stamp());
        e.send_via_conductor(text, Some(approval))
            .map_err(str::to_string)
    }

    /// Stops the running task.
    pub(crate) fn interrupt(&self) {
        if let Some(e) = &self.live.engine {
            e.cancel();
        }
    }

    /// Ends the session's engine off the UI thread.
    pub(crate) fn close(&mut self) {
        if let Some(e) = self.live.engine.take() {
            drop(close_off_thread(e));
        }
    }

    /// Ends the session's engine now (blocking: the process is going away).
    pub(crate) fn shutdown(&mut self) {
        if let Some(e) = self.live.engine.take() {
            // nothing of the window is left to show it in
            if let Some(m) = engine::close_shared(e) {
                eprintln!("synthesis-desktop: {m}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser as _;

    fn ctl() -> (tempfile::TempDir, SessionController) {
        let t = tempfile::tempdir().unwrap();
        let c = SessionController::new(LiveCfg {
            env: Env::from_pairs([("HOME", t.path().to_string_lossy().into_owned())]),
            args: Args::parse_from(["synthesis-desktop"]),
            project: t.path().into(),
            granted: t.path().into(),
            synthesis_home: t.path().into(),
            home: None,
            tz_min: 0,
            tui: Default::default(),
        });
        (t, c)
    }

    #[test]
    fn one_line_waits_for_the_engine_and_a_refused_start_holds_none() {
        let (_t, mut c) = ctl();
        c.live.starting = false;
        assert_eq!(c.hold("first"), Hold::Open(String::new()));
        // the surface could not start anything: the line is not kept
        assert!(c.start_refused() && c.after_start.is_none());
        c.live.starting = true;
        assert_eq!(c.hold("  "), Hold::Held);
        assert_eq!(c.hold("first"), Hold::Held);
        assert_eq!(c.hold("second"), Hold::Full);
        assert!(!c.start_refused());
        assert_eq!(c.after_start.as_deref(), Some("first"));
    }

    #[test]
    fn a_failed_start_returns_the_held_line_and_drops_the_session_trust() {
        let (_t, mut c) = ctl();
        c.live.starting = true;
        c.after_start = Some("held".into());
        c.session_trust = Some((PathBuf::from("/x"), None, true));
        assert!(c.attach(Err("boom".into()), false).is_none());
        assert_eq!(c.live.returned_prompt.as_deref(), Some("held"));
        assert!(!c.live.starting && c.session_trust.is_none() && c.after_start.is_none());
    }

    #[test]
    fn only_a_session_only_trust_with_a_manifest_is_carried_to_another_start() {
        let (_t, mut c) = ctl();
        for (manifest, session_only, kept) in [
            (Some("m".to_string()), true, true),
            (None, true, false),
            (Some("m".to_string()), false, false),
        ] {
            c.live.starting = false;
            c.session_trust = Some((PathBuf::from("/x"), manifest.clone(), session_only));
            let s = c.prepare_start(&None).unwrap();
            assert_eq!((s.trust.is_some(), c.session_trust.is_some()), (kept, kept));
            // the restart the Trust answer asked for carries whatever it set
            c.live.starting = false;
            c.session_trust = Some((PathBuf::from("/x"), manifest, session_only));
            assert!(
                c.prepare_start(&Some(Target::Trust(None)))
                    .unwrap()
                    .trust
                    .is_some()
            );
        }
        c.fixture = true;
        assert!(c.prepare_start(&None).is_none());
    }

    #[test]
    fn without_an_engine_nothing_is_closed_or_followed_up_and_an_ended_turn_counts_as_activity() {
        let (_t, mut c) = ctl();
        c.interrupt();
        c.inject("main".into(), "x".into());
        let a = c.apply(vec![]);
        assert!(!a.ended && c.activity.get() == 0 && !c.follow_up());
        let a = c.apply(vec![UiMsg::Stopped]);
        assert!(a.stopped.is_none() && a.ended && c.activity.get() > 0);
    }

    /// The store's refusal text is the one `locked_hint` matches.
    #[test]
    fn the_store_lock_refusal_is_matched_by_locked_hint() {
        let held = synthesis_session::Error::Locked("s".into()).to_string();
        assert!(held.contains(LOCKED));
        assert!(locked_hint(false).contains("Super Agent") && locked_hint(true).contains("TUI"));
    }
}
