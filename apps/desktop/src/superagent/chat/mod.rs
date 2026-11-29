//! The orchestrator chat with proposal cards and its composer (phase B3; super-agent-s1.md 4, 5.5).
//!
//! `ConductorChat` is the conversation of the Super Agent home. The person's line starts a conductor turn
//! through the host (`person_turn`); the model can only read digests and store proposals; a proposal becomes an
//! effect only through `ProposalExecutor`, whose one key is the click built in [`ConductorChat::confirm_clicked`]
//! and nowhere else. Cards are drawn from the host's `Proposal` structs ([`cards`]), never from model text, so a
//! forged "card" in a reply is just words in a message.

pub mod asks;
pub mod cards;
pub mod glue;
pub mod model;
#[cfg(feature = "shot")]
pub mod shot;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::StreamExt as _;
use gpui::{
    AnyElement, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, Styled as _, Subscription,
    Window, div, prelude::*, px,
};
use gpui_component::input::{InputEvent, Textarea, TextareaState};
use synthesis_app::conductor::{Payload, PersonClick};
use synthesis_config::Env;
use synthesis_harness::sanitize_for_display;
use synthesis_view::conductor::CardButton;
use synthesis_view::convo::{Convo, Item};
use synthesis_view::status::StatusModel;

use self::cards::Acts;
use self::glue::{Live, NoPort, WindowPort};
use self::model::{Gate, Shown};
use super::chathost;
use super::composer::{self, Place};
use super::kit::{self, ButtonKind, text};
use super::model_picker::{self, Event as PickerEvent, ModelChoice, ModelPicker};
use super::tokens::{self as t, hsla};
use crate::engine::{Choice, UiMsg};
use crate::superagent::outcomes::model::OFF_LINES;
use crate::tui_view::TuiView;

/// How often open cards are checked for expiry.
const TICK: Duration = Duration::from_secs(5);
/// A tool row is cut here (model-written text never takes the width of the chat).
const ROW_MAX: usize = 160;
const COMMANDS_REFUSED: &str = "Commands are not available in this chat.";

/// The person asked to turn Super Agent on (the Off explanation's button): the shell opens its enable guide.
pub struct OpenEnableGuide;

impl EventEmitter<OpenEnableGuide> for ConductorChat {}

/// The person asked for Settings (a start failure that Settings fixes: model, API key).
pub struct OpenSettings;

impl EventEmitter<OpenSettings> for ConductorChat {}

/// An open edit box. `original` is the proposal's own text (the box shows `shown`, which is cleaned for display):
/// a box left untouched is no edit, so the original bytes go on, never the cleaned ones.
struct Edit {
    ent: Entity<TextareaState>,
    original: String,
    shown: String,
}

/// What an edit sends: `None` when the box still holds the text as shown (run the proposal as it is).
fn edit_text(original: &str, shown: &str, value: &str) -> Option<String> {
    (value != shown && value != original).then(|| value.to_string())
}

#[derive(Debug, Clone, PartialEq)]
enum Phase {
    Idle,
    Starting,
    Ready,
    Failed(String),
}

/// Where Run in this chat goes: the terminal of a hosted session (the one the title bar's Terminal icon opens when
/// that session is in front), and the folder it runs in, which the chat names before the click.
#[derive(Clone)]
pub struct RunTarget {
    pub view: Entity<TuiView>,
    pub title: String,
    pub cwd: String,
}

pub struct ConductorChat {
    env: Env,
    workspace: PathBuf,
    port: Arc<dyn WindowPort>,
    gate: Gate,
    phase: Phase,
    live: Option<Live>,
    convo: Convo,
    /// What the person typed, in order: the n-th `Item::User` of the engine is the n-th line (the engine's own
    /// text also carries host notes, which are not the person's words).
    lines: Vec<String>,
    cards: Vec<Shown>,
    /// Open edit boxes ("Edit in form"), by proposal id.
    editors: HashMap<String, Edit>,
    /// Proposals whose click is being run: a second click is ignored.
    busy: HashSet<String>,
    /// Tab stops of each card's Confirm, Edit and Cancel (nothing is focused until the person tabs to one).
    focus: HashMap<String, [FocusHandle; 3]>,
    composer: Entity<TextareaState>,
    /// Why the last send did not go (a turn is running, a command, the engine failed).
    notice: Option<String>,
    notes: Vec<String>,
    /// The permission asks of this chat, in arrival order (the modal, the cards and the Needs-you rows read it).
    asks: asks::Queue,
    run: Option<RunTarget>,
    /// The picker's models and the configured one, once read.
    models: Option<(Vec<ModelChoice>, String)>,
    /// The person's pick for a chat not started yet (this window only).
    pick: Option<String>,
    /// The effort level chosen here (`None`: auto).
    effort: Option<String>,
    picker: Option<(Entity<ModelPicker>, Subscription)>,
    /// An ask closed the picker: the next draw gives the keys back to the box.
    picker_yielded: bool,
    chip_focus: FocusHandle,
    attach_focus: [FocusHandle; 2],
    place: Entity<Place>,
    /// The engine's own context numbers (the ring); nothing until it reports.
    status: StatusModel,
    /// A read of the models is running.
    reading: bool,
}

impl Drop for ConductorChat {
    /// Fail closed: whatever still waits is denied when the chat goes away.
    fn drop(&mut self) {
        for id in self.asks.drain() {
            if let Some(e) = self.live.as_ref().and_then(Live::engine) {
                e.answer(&id, Choice::Deny);
            }
        }
    }
}

impl ConductorChat {
    pub fn new(
        env: Env,
        workspace: PathBuf,
        port: Option<Arc<dyn WindowPort>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let composer = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("Message Super-Agent")
                .auto_grow(1, 6)
                .submit_on_enter(true)
        });
        cx.subscribe_in(&composer, window, |this, _, ev: &InputEvent, window, cx| {
            if matches!(
                ev,
                InputEvent::PressEnter {
                    secondary: false,
                    shift: false
                }
            ) {
                this.submit(window, cx);
            }
        })
        .detach();
        // cards expire on the host's clock: look again now and then (the entity ends this loop when it goes)
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                if this.update(cx, |c, cx| c.tick(cx)).is_err() {
                    return;
                }
            }
        })
        .detach();
        Self {
            gate: model::gate(&env),
            env,
            workspace,
            port: port.unwrap_or_else(|| Arc::new(NoPort)),
            phase: Phase::Idle,
            live: None,
            convo: Convo::default(),
            lines: vec![],
            cards: vec![],
            editors: HashMap::new(),
            busy: HashSet::new(),
            focus: HashMap::new(),
            composer,
            notice: None,
            notes: vec![],
            asks: asks::Queue::default(),
            run: None,
            models: None,
            pick: None,
            effort: None,
            picker: None,
            picker_yielded: false,
            chip_focus: cx.focus_handle().tab_stop(true),
            attach_focus: std::array::from_fn(|_| cx.focus_handle().tab_stop(true)),
            place: {
                let place = cx.new(|_| Place::default());
                cx.observe(&place, |_, _, cx| cx.notify()).detach();
                place
            },
            status: StatusModel::default(),
            reading: false,
        }
    }

    /// The terminal Run goes to (`None`: no session is hosted, Run is not offered).
    pub fn set_run_target(&mut self, t: Option<RunTarget>) {
        self.run = t;
    }

    /// `(Needs-you key, title)` of the asks waiting in this chat.
    pub fn waiting_asks(&self) -> Vec<(String, String)> {
        self.asks.waiting()
    }

    /// News for the conductor's next turn (a session finished, needs the person, ...): never starts a turn.
    /// `session_text`: it carries text from a session, which taints the next proposal.
    pub fn push_news(&self, text: &str, session_text: bool) {
        if let Some(l) = &self.live {
            l.host.push_news(text, session_text);
        }
    }

    /// The setting changed (the person turned Super Agent on): check again.
    pub fn recheck(&mut self, cx: &mut Context<Self>) {
        self.gate = model::gate(&self.env);
        // the old list stays on screen until the new one is read
        if self.models.is_some() {
            self.read_models(cx);
        }
        cx.notify();
    }

    /// Something was said, proposed or asked here: the home shows the conversation instead of the welcome page.
    pub fn has_transcript(&self) -> bool {
        self.transcript_len() > 0
    }

    pub fn transcript_len(&self) -> usize {
        self.convo.items.len() + self.cards.len() + self.asks.all().len()
    }

    // ------------------------------------------------------------------------------------------ the model chip

    fn read_models(&mut self, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.reading, true) {
            return;
        }
        let (env, ws) = (self.env.clone(), self.workspace.clone());
        let job = cx.background_spawn(async move { model::models(&env, &ws) });
        cx.spawn(async move |this, cx| {
            let m = job.await;
            this.update(cx, |c, cx| {
                c.reading = false;
                c.models = Some(m);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// A started chat shows its engine's model and levels; before that, the pick or the configured model.
    fn picker_data(&self) -> model_picker::Data {
        let engine = self.live.as_ref().and_then(Live::engine);
        let (mut choices, configured) = self.models.clone().unwrap_or_default();
        let selected = match engine {
            Some(e) => sanitize_for_display(&e.label),
            None => self.pick.clone().unwrap_or(configured),
        };
        if let Some(e) = engine {
            let tiers = e
                .effort_tiers
                .iter()
                .map(|t| sanitize_for_display(t))
                .collect();
            match choices.iter_mut().find(|c| c.value == selected) {
                Some(c) => c.tiers = tiers,
                None => choices.insert(
                    0,
                    ModelChoice {
                        value: selected.clone(),
                        tiers,
                        window: None,
                    },
                ),
            }
        }
        let locked = if engine.is_some() {
            Some("The model is fixed once this chat has started.".into())
        } else {
            (self.phase == Phase::Starting).then(|| "The chat is starting.".into())
        };
        model_picker::Data {
            choices,
            selected,
            effort: self.effort.clone(),
            locked,
        }
    }

    /// A permission ask waits (its modal may have been closed with Esc: it is still undecided).
    fn ask_pending(&self) -> bool {
        !self.asks.all().is_empty()
    }

    /// No popover of the composer stays while an ask waits.
    fn yield_to_ask(&mut self) {
        if self.ask_pending() && self.picker.take().is_some() {
            self.picker_yielded = true;
        }
    }

    fn toggle_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.picker.is_some() {
            return self.close_picker(window, cx);
        }
        if self.ask_pending() {
            return;
        }
        let data = self.picker_data();
        let p = cx.new(|cx| ModelPicker::new(data, cx));
        let sub = cx.subscribe_in(&p, window, |this, _, ev: &PickerEvent, window, cx| {
            match ev {
                PickerEvent::Model(m) => {
                    this.pick = Some(m.clone());
                    this.notice = None;
                }
                PickerEvent::Effort(e) => this.set_effort(e.clone()),
                PickerEvent::Close => this.close_picker(window, cx),
            }
            cx.notify();
        });
        window.focus(&p.focus_handle(cx), cx);
        self.picker = Some((p, sub));
        cx.notify();
    }

    fn close_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.picker = None;
        window.focus(&self.composer.focus_handle(cx), cx);
        cx.notify();
    }

    /// `(used, window)` of the context ring: the engine's numbers once it reports them; before that nothing is
    /// used, in the window of the engine or of the model a start would use. A window of 0 is unknown.
    fn context_numbers(&self, data: &model_picker::Data) -> (u64, u64) {
        let (used, window) = self.status.context.numbers();
        if window > 0 {
            return (used, window);
        }
        let engine = self.live.as_ref().and_then(Live::engine);
        let known = engine.and_then(|e| e.context_window).or_else(|| {
            let c = data.choices.iter().find(|c| c.value == data.selected)?;
            c.window
        });
        (used, known.unwrap_or(0))
    }

    // ------------------------------------------------------------------------------------------ attaching

    /// The attach button: the native picker, then [`Self::attach_paths`].
    fn attach(&mut self, folders: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.ask_pending() {
            return;
        }
        let mixed = cx.can_select_mixed_files_and_dirs();
        let rx = cx.prompt_for_paths(composer::prompt_options(mixed, folders));
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                this.update_in(cx, |c, window, cx| c.attach_paths(&paths, window, cx))
                    .ok();
            }
        })
        .detach();
    }

    /// Files and folders become `@` mentions in the box (this chat sends text only: no images). The rules are the
    /// engine's once it runs, else those it would load for this folder; what they refuse is said under the box.
    fn attach_paths(&mut self, paths: &[PathBuf], window: &mut Window, cx: &mut Context<Self>) {
        let (mut mentions, mut refused) = (vec![], vec![]);
        for p in paths {
            let r = if composer::is_image(p) {
                Err("this chat takes no images; attach them in a session".into())
            } else if let Some(e) = self.live.as_ref().and_then(Live::engine) {
                e.mention_path(p)
            } else {
                composer::mention_before_start(&self.env, &self.workspace, p)
            };
            match r {
                Ok(m) => mentions.push(m),
                Err(why) => refused.push(composer::refusal(p, &why)),
            }
        }
        self.notice = (!refused.is_empty()).then(|| refused.join("; "));
        if !mentions.is_empty() {
            let (value, cursor) = {
                let s = self.composer.read(cx);
                (s.value().to_string(), s.cursor())
            };
            let (value, cursor) = composer::insert(&value, cursor, &mentions);
            self.composer.update(cx, |s, cx| {
                s.set_value(value, window, cx);
                s.set_selected_range(cursor..cursor, cx);
            });
        }
        window.focus(&self.composer.focus_handle(cx), cx);
        cx.notify();
    }

    /// The TUI's `/effort`: kept for the next start (`state.json`) and applied to the running engine.
    fn set_effort(&mut self, effort: Option<String>) {
        self.effort = effort;
        let saved = synthesis_app::homes(&self.env).and_then(|h| {
            synthesis_config::save_effort(&h.synthesis, self.effort.as_deref())
                .map_err(|e| e.to_string())
        });
        if let Err(e) = saved {
            self.notice = Some(format!("Effort not saved: {}", sanitize_for_display(&e)));
        }
        if let Some(e) = self.live.as_ref().and_then(Live::engine) {
            e.set_effort(self.effort.clone());
        }
    }

    // ------------------------------------------------------------------------------------------ sending

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.gate != Gate::Ready || self.phase == Phase::Starting {
            return;
        }
        let line = self.composer.read(cx).value().trim().to_string();
        if line.is_empty() {
            return;
        }
        self.notice = None;
        if line.starts_with('/') {
            self.notice = Some(COMMANDS_REFUSED.into());
        } else if self.live.is_none() {
            self.start(window, cx);
        } else {
            self.send(&line, window, cx);
        }
        cx.notify();
    }

    fn send(&mut self, line: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(l) = &self.live else { return };
        if l.running() {
            self.notice = Some("Wait for the reply, or press Stop.".into());
            return;
        }
        // the host builds the turn: its pending notes, fenced, then the person's line
        let turn = l.host.person_turn(line);
        let sent = l
            .engine()
            .map_or(Err("the engine is gone"), |e| e.send(turn));
        match sent {
            Ok(()) => {
                self.lines.push(line.to_string());
                self.composer
                    .update(cx, |s, cx| s.set_value(String::new(), window, cx));
            }
            Err(e) => self.notice = Some(e.to_string()),
        }
    }

    /// First use: the engine starts on a thread of its own; the draft stays in the box until it is up.
    fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.phase = Phase::Starting;
        let (tx, rx) = futures::channel::oneshot::channel();
        let (env, ws, port) = (self.env.clone(), self.workspace.clone(), self.port.clone());
        let pick = self.pick.clone();
        std::thread::spawn(move || {
            // nobody waiting any more: the engine is dropped here, and `Live` closes it
            let _ = tx.send(glue::start(&env, &ws, port, pick));
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(r) = rx.await else { return };
            this.update_in(cx, |c, window, cx| c.started(r, window, cx))
                .ok();
        })
        .detach();
    }

    fn started(
        &mut self,
        r: Result<glue::Started, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match r {
            Err(e) => self.phase = Phase::Failed(model::explain(&sanitize_for_display(&e))),
            Ok(s) => {
                self.notes = s.notes.iter().map(|n| sanitize_for_display(n)).collect();
                self.live = Some(s.live);
                self.phase = Phase::Ready;
                if let (Some(_), Some(e)) =
                    (&self.effort, self.live.as_ref().and_then(Live::engine))
                {
                    e.set_effort(self.effort.clone());
                }
                let mut rx = s.rx;
                cx.spawn(async move |this, cx| {
                    while let Some(m) = rx.next().await {
                        if this.update(cx, |c, cx| c.on_msg(m, cx)).is_err() {
                            return;
                        }
                    }
                })
                .detach();
                let line = self.composer.read(cx).value().trim().to_string();
                if line.starts_with('/') {
                    self.notice = Some(COMMANDS_REFUSED.into());
                } else if !line.is_empty() {
                    self.send(&line, window, cx);
                }
            }
        }
        cx.notify();
    }

    fn on_msg(&mut self, m: UiMsg, cx: &mut Context<Self>) {
        match m {
            UiMsg::Event(e) => {
                self.status.apply(&e, crate::live::now_ms());
                self.convo.apply(&e)
            }
            UiMsg::TaskDone(Err(e)) => self.notice = Some(sanitize_for_display(&e)),
            // queued: the modal, a card and a Needs-you row show it until the person answers (or the chat closes)
            UiMsg::Approval(a) => {
                if !self.asks.push(&a)
                    && let Some(e) = self.live.as_ref().and_then(Live::engine)
                {
                    e.answer(&a.id, Choice::Deny);
                }
                // nothing stays open over the ask's modal
                self.yield_to_ask();
            }
            UiMsg::Withdraw(id) => self.asks.withdraw(&id),
            UiMsg::Input(a) => {
                if let Some(e) = self.live.as_ref().and_then(Live::engine) {
                    e.answer_input(&a.id, None);
                }
            }
            _ => {}
        }
        self.refresh_cards();
        cx.notify();
    }

    /// A button of an ask, on any surface. The queue hands the ask out once; only then is the engine answered.
    /// An Allow needs a real click on the front, armed ask; Deny always goes through.
    fn ask_clicked(&mut self, id: &str, choice: Choice, ev: &ClickEvent, cx: &mut Context<Self>) {
        if choice != Choice::Deny && !asks::real(ev) {
            return;
        }
        if let Some(c) = self.asks.take(id, choice, Instant::now()) {
            if let Some(e) = self.live.as_ref().and_then(Live::engine) {
                e.answer(id, c);
            }
            cx.notify();
        }
    }

    fn ask_on(
        &self,
        id: &str,
        cx: &mut Context<Self>,
    ) -> impl FnMut(Choice) -> crate::widgets::chrome::OnClick + use<> {
        let me = cx.entity();
        let id = id.to_string();
        move |c| {
            let (me, id) = (me.clone(), id.clone());
            Box::new(move |ev, _, cx| me.update(cx, |t, cx| t.ask_clicked(&id, c, ev, cx)))
        }
    }

    /// Esc: closes the modal without deciding (the ask stays in its card and in Needs you).
    pub(crate) fn dismiss_modal(&mut self, cx: &mut Context<Self>) -> bool {
        let closed = self.asks.dismiss();
        cx.notify();
        closed
    }

    /// The modal of the front ask (drawn over the window by the Super Agent view); the next one appears when this
    /// one is answered.
    pub(crate) fn modal(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let now = Instant::now();
        self.asks.front_modal()?;
        self.asks.shown(now);
        let (queued, allow) = (self.asks.all().len().checked_sub(1)?, self.asks.armed(now));
        let on = self.ask_on(&self.asks.front()?.id.clone(), cx);
        if !allow {
            // the buttons wake up once the delay has passed
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(asks::ARM).await;
                this.update(cx, |_, cx| cx.notify()).ok();
            })
            .detach();
        }
        Some(asks::modal(self.asks.front()?, queued, allow, on))
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(e) = self.live.as_ref().and_then(Live::engine) {
            e.cancel();
        }
        cx.notify();
    }

    // ------------------------------------------------------------------------------------------ cards

    /// Reads the host's proposals again; the card on screen is always what this last read said.
    fn refresh_cards(&mut self) {
        let Some(l) = &self.live else { return };
        let ps: Vec<_> = l
            .host
            .proposals()
            .iter()
            .filter_map(|p| serde_json::to_value(p).ok())
            .collect();
        self.cards = model::snapshot(&ps, &self.cards, self.convo.items.len(), Instant::now());
        let open: HashSet<_> = self
            .cards
            .iter()
            .filter(|s| !s.card.buttons.is_empty())
            .map(|s| s.card.id.clone())
            .collect();
        self.editors.retain(|id, _| open.contains(id));
    }

    fn tick(&mut self, cx: &mut Context<Self>) {
        if self.cards.iter().any(|s| !s.card.buttons.is_empty()) {
            self.refresh_cards();
            cx.notify();
        }
    }

    fn card(&mut self, id: &str) -> Option<&mut Shown> {
        self.cards.iter_mut().find(|s| s.card.id == id)
    }

    /// The Confirm button was pressed. THE only place that builds the person's click, and it builds it only for
    /// an open card that has been showing these bytes for [`model::ARM`], whatever input pressed the button.
    /// The hash passed on is the one the card displayed: if the proposal changed since, the host says `stale`.
    fn confirm_clicked(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(exec) = self.live.as_ref().map(|l| l.exec.clone()) else {
            return;
        };
        let edited = self
            .editors
            .get(id)
            .and_then(|e| edit_text(&e.original, &e.shown, &e.ent.read(cx).value()));
        let busy = self.busy.contains(id);
        let Some(s) = self.card(id) else { return };
        if busy || !s.card.buttons.contains(&CardButton::Confirm) || !s.armed(Instant::now()) {
            return;
        }
        s.note = None;
        let sha = s.sha256.clone();
        let id = id.to_string();
        self.busy.insert(id.clone());
        let click = PersonClick::from_card_click();
        cx.spawn(async move |this, cx| {
            let r = match edited {
                Some(t) => exec.execute_edited(&id, &sha, t, click).await,
                None => exec.execute(&id, &sha, click).await,
            };
            this.update(cx, |c, cx| c.decided(&id, r, cx)).ok();
        })
        .detach();
        cx.notify();
    }

    fn decided(
        &mut self,
        id: &str,
        r: Result<synthesis_app::conductor::State, String>,
        cx: &mut Context<Self>,
    ) {
        self.busy.remove(id);
        // a stale or expired proposal is read again: the card on screen shows what is true now
        self.refresh_cards();
        let detail = self
            .live
            .as_ref()
            .and_then(|l| l.host.proposal(id))
            .and_then(|p| p.detail);
        let note = match r {
            Err(e) => Some(sanitize_for_display(&e)),
            Ok(synthesis_app::conductor::State::Failed) => detail.map(|d| sanitize_for_display(&d)),
            Ok(_) => None,
        };
        if let Some(s) = self.card(id) {
            s.note = note;
        }
        cx.notify();
    }

    fn cancel_clicked(&mut self, id: &str, cx: &mut Context<Self>) {
        let r = self.live.as_ref().map(|l| l.host.cancel(id));
        self.refresh_cards();
        if let (Some(Err(e)), Some(s)) = (r, self.card(id)) {
            s.note = Some(sanitize_for_display(&e));
        }
        cx.notify();
    }

    /// "Edit in form": the text field of the card opens as a box holding exactly the text the card showed.
    fn edit_clicked(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.editors.remove(id).is_some() {
            cx.notify();
            return;
        }
        let Some(value) = self.cards.iter().find(|s| s.card.id == id).and_then(|s| {
            s.card
                .fields
                .iter()
                .find(|(k, _)| cards::is_text(k))
                .map(|(_, v)| v.clone())
        }) else {
            return;
        };
        let original = self
            .live
            .as_ref()
            .and_then(|l| l.host.proposal(id))
            .and_then(|p| match p.payload {
                Payload::CreateSession {
                    first_message: t, ..
                }
                | Payload::SendMessage { text: t, .. }
                | Payload::MessageWorker { text: t, .. }
                | Payload::CreateGoal { contract: t, .. } => Some(t),
                _ => None,
            })
            .unwrap_or_else(|| value.clone());
        let shown = value.clone();
        let ent = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 12)
                .default_value(value)
        });
        self.editors.insert(
            id.to_string(),
            Edit {
                ent,
                original,
                shown,
            },
        );
        cx.notify();
    }

    // ------------------------------------------------------------------------------------------ drawing

    fn transcript(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out = vec![];
        let mut people = self.lines.iter();
        let n = self.convo.items.len();
        for idx in 0..=n {
            for s in &self.cards {
                if s.anchor.min(n) == idx {
                    out.push(self.card_el(s, cx));
                }
            }
            let Some(it) = self.convo.items.get(idx) else {
                continue;
            };
            match it {
                Item::User(_) => {
                    if let Some(l) = people.next() {
                        out.push(chathost::user_bubble(idx, l));
                    }
                }
                Item::Assistant {
                    text: s, streaming, ..
                } => out.push(
                    div()
                        .min_w(px(0.))
                        .text_size(px(t::T3.0))
                        .line_height(px(t::T3.1))
                        .text_color(hsla(t::TEXT_STRONG))
                        .child(self.md_blocks(idx, s, *streaming, cx))
                        .into_any_element(),
                ),
                Item::Tool { name, summary, .. } => out.push(tool_row(name, summary)),
                Item::TaskEnd {
                    ok: false, text: s, ..
                } => out.push(note_row(&clip(&sanitize_for_display(s)))),
                _ => {}
            }
        }
        let allow = self.asks.armed(Instant::now());
        for (i, a) in self.asks.all().iter().enumerate() {
            let on = self.ask_on(&a.id, cx);
            out.push(asks::card(a, allow && i == 0, on));
        }
        out
    }

    /// The reply with each fenced block as its own section. Run is the gated Run of the TUI view, bound to the
    /// terminal of [`RunTarget`], and the text is always `tainted` (model output, which may carry web, session or
    /// file text): every command asks twice. Without a target, or while streaming, the blocks are Copy only.
    /// Tool rows never come through here.
    fn md_blocks(
        &self,
        idx: usize,
        text: &str,
        streaming: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let segs = synthesis_view::codeblock::split(text);
        if !crate::widgets::codeblock::has_blocks(&segs) {
            return md(("sa-chat-md", idx), text).into_any_element();
        }
        let mut prose =
            |i: usize, p: String| md(("sa-chat-md", idx * 1024 + i), &p).into_any_element();
        let id = format!("sa-chat-{idx}");
        let Some(r) = &self.run else {
            return crate::widgets::codeblock::message(
                &id,
                &segs,
                true,
                &mut prose,
                &mut |_, _, _| None,
            )
            .into_any_element();
        };
        // a click counts only while nothing moves in this chat either (its turn, a streaming reply)
        let quiet = !self.convo.running
            && !self.convo.items.iter().any(|i| {
                matches!(
                    i,
                    Item::Assistant {
                        streaming: true,
                        ..
                    }
                )
            });
        let blocks = crate::tui_view::run_block::embed_blocks_in(
            quiet,
            &r.view,
            &id,
            text,
            (streaming, true),
            &mut prose,
            cx,
        );
        div()
            .flex()
            .flex_col()
            .gap(px(t::S2))
            .child(
                text_note(format!(
                    "Run types into the terminal of {}, which starts in {} (the shell may have moved since). This text is untrusted: every Run asks twice.",
                    r.title, r.cwd
                )),
            )
            .children(blocks)
            .into_any_element()
    }

    fn card_el(&self, s: &Shown, cx: &mut Context<Self>) -> AnyElement {
        let id = s.card.id.clone();
        let (a, b, c) = (id.clone(), id.clone(), id);
        let acts = Acts {
            confirm: Rc::new(
                cx.listener(move |this, _: &ClickEvent, _, cx| this.confirm_clicked(&a, cx)),
            ),
            edit: Rc::new(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.edit_clicked(&b, window, cx)
            })),
            cancel: Rc::new(
                cx.listener(move |this, _: &ClickEvent, _, cx| this.cancel_clicked(&c, cx)),
            ),
        };
        cards::render(
            s,
            self.editors.get(&s.card.id).map(|e| &e.ent),
            &acts,
            &self.focus[&s.card.id],
        )
    }

    fn composer_el(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let focused = self.composer.focus_handle(cx).contains_focused(window, cx);
        let starting = self.phase == Phase::Starting;
        let running = self.live.as_ref().is_some_and(Live::running);
        let hint = match &self.phase {
            Phase::Starting => Some("Starting the orchestrator chat...".to_string()),
            Phase::Failed(e) => Some(format!("Could not start: {e}")),
            _ => self.notice.clone(),
        };
        let action = if running {
            chathost::stop_button(cx.listener(|this, _, _, cx| this.stop(cx)))
        } else {
            chathost::send_button(
                !self.composer.read(cx).value().trim().is_empty(),
                !starting,
                cx.listener(|this, _, window, cx| this.submit(window, cx)),
            )
        };
        let me = cx.entity().downgrade();
        let data = self.picker_data();
        let (used, window_tokens) = self.context_numbers(&data);
        let action = div()
            .flex()
            .items_center()
            .gap(px(t::S3))
            .children(chathost::ctx::gauge(used, window_tokens).map(|g| chathost::ctx::ring(&g)))
            .child(action)
            .into_any_element();
        let weak = cx.entity().downgrade();
        let attach = composer::attach_buttons(
            &self.attach_focus,
            window,
            cx,
            Rc::new(move |folders, window, cx| {
                weak.update(cx, |c, cx| c.attach(folders, window, cx)).ok();
            }),
        );
        let model_chip = model_picker::chip(
            "sa-chat-model",
            data.chip(),
            &self.chip_focus,
            self.picker.as_ref().map(|p| p.0.clone()),
            window,
            move |window, cx| {
                me.update(cx, |t, cx| t.toggle_picker(window, cx)).ok();
            },
        );
        // where this chat works; it is the window's folder and cannot be changed here
        let folder = self.workspace.display().to_string();
        let place = composer::place_row(
            "This computer".into(),
            &folder,
            self.place.read(cx).branch(),
        );
        let mut left =
            vec![chathost::pill("sa-chat-chip", "super-agent", "Super-Agent").into_any_element()];
        left.extend(attach);
        left.push(model_chip);
        div()
            .flex()
            .flex_col()
            .gap(px(t::S2))
            .child(place)
            .child(chathost::composer_card(
                Textarea::new(&self.composer)
                    .appearance(false)
                    .bordered(false)
                    .into_any_element(),
                left,
                action,
                focused,
            ))
            .children(matches!(self.phase, Phase::Failed(_)).then(|| {
                kit::button(
                    "sa-chat-settings",
                    "Open Settings",
                    ButtonKind::Secondary,
                    false,
                    Some(Box::new(cx.listener(|_, _, _, cx| cx.emit(OpenSettings)))),
                )
                .self_start()
            }))
            .children(hint.map(|h| {
                text(t::T2, t::W_REGULAR, t::TEXT)
                    .debug_selector(|| "sa-chat-hint".to_string())
                    .whitespace_normal()
                    .px(px(t::S2))
                    .child(clip(&h))
            }))
            .into_any_element()
    }

    /// The setting is off, or the chat cannot run here: say so and why, and offer nothing that would start it.
    fn unavailable(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut c = kit::card("sa-chat-off", false);
        match &self.gate {
            Gate::Off => {
                for l in OFF_LINES {
                    c = c.child(
                        text(t::T3, t::W_REGULAR, t::TEXT)
                            .whitespace_normal()
                            .child(l),
                    );
                }
                c = c.child(
                    kit::button(
                        "sa-chat-enable",
                        "Turn on Super Agent...",
                        ButtonKind::Secondary,
                        false,
                        Some(Box::new(
                            cx.listener(|_, _, _, cx| cx.emit(OpenEnableGuide)),
                        )),
                    )
                    .self_start(),
                );
            }
            Gate::Unavailable(why) => {
                c = c.child(
                    text(t::T3, t::W_REGULAR, t::TEXT)
                        .whitespace_normal()
                        .child(clip(&sanitize_for_display(why))),
                );
            }
            Gate::Ready => {}
        }
        c.into_any_element()
    }
}

impl Render for ConductorChat {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        for s in &self.cards {
            self.focus
                .entry(s.card.id.clone())
                .or_insert_with(|| std::array::from_fn(|_| cx.focus_handle().tab_stop(true)));
        }
        let folder = self.workspace.clone();
        self.place.update(cx, |p, cx| p.follow(Some(folder), cx));
        if self.gate == Gate::Ready && self.models.is_none() {
            self.read_models(cx);
        }
        self.yield_to_ask();
        if std::mem::take(&mut self.picker_yielded) {
            window.focus(&self.composer.focus_handle(cx), cx);
        }
        if let Some((p, _)) = &self.picker {
            let (p, data) = (p.clone(), self.picker_data());
            p.update(cx, |p, cx| p.set(data, cx));
        }
        let body = if self.gate == Gate::Ready {
            // the Run gate must see this chat move (a new row, a new ask, a resize) and cancel a pending confirm
            if let Some(r) = &self.run {
                let rows = self.convo.items.len() + self.cards.len() + self.asks.all().len();
                r.view.read(cx).embed_note_shape(
                    0.,
                    0.,
                    rows,
                    f32::from(window.viewport_size().width),
                );
            }
            let rows = self.transcript(cx);
            div()
                .flex()
                .flex_col()
                .gap(px(t::S4))
                .px(px(t::S4))
                .children(rows)
                .children(self.notes.iter().map(|n| note_row(&clip(n))))
                .child(self.composer_el(window, cx))
                .into_any_element()
        } else {
            div()
                .px(px(t::S4))
                .child(self.unavailable(cx))
                .into_any_element()
        };
        div()
            .debug_selector(|| "sa-chat".to_string())
            .flex()
            .flex_col()
            .children(
                self.has_transcript()
                    .then(|| kit::section_header("sa-chat-head", "Conversation", None)),
            )
            .child(body)
    }
}

/// The conversation of the home: mount the returned element in the slot of `home::render`.
pub fn conversation(chat: &Entity<ConductorChat>) -> AnyElement {
    chat.clone().into_any_element()
}

// ------------------------------------------------------------------------------------------ small pieces

/// Model text as markdown, inert: a link is shown but never opened (the model's text is untrusted, and a link
/// could pose as a card button), and no image is loaded from a path or a URL. Hidden characters are made visible.
pub(crate) fn md(id: impl Into<gpui::ElementId>, text: &str) -> crate::tui_view::chat::AssistantMd {
    crate::tui_view::chat::AssistantMd::new(id, clean_md(text)).inert()
}

/// Bidi, zero-width and control characters (but not newline or tab) become visible `\u{..}` escapes.
fn clean_md(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\n' | '\t' => c.to_string(),
            c if c.is_control()
                || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{2069}' | '\u{feff}') =>
            {
                format!("\\u{{{:04x}}}", c as u32)
            }
            c => c.to_string(),
        })
        .collect()
}

fn clip(s: &str) -> String {
    if s.chars().count() <= ROW_MAX {
        s.to_string()
    } else {
        format!("{}...", s.chars().take(ROW_MAX).collect::<String>())
    }
}

/// Tool activity as a quiet row: plain, no button, and nothing that looks like a card. The model wrote part of
/// the text, so it is cleaned and cut.
fn tool_row(name: &str, summary: &str) -> AnyElement {
    let what = name.trim_start_matches("conductor_").replace('_', " ");
    let line = clip(&sanitize_for_display(&format!("{what} {summary}")));
    text(t::T2, t::W_REGULAR, t::TEXT)
        .debug_selector(|| "sa-chat-tool".to_string())
        .whitespace_normal()
        .child(line)
        .into_any_element()
}

fn text_note(s: String) -> AnyElement {
    text(t::T1, t::W_REGULAR, t::TEXT)
        .whitespace_normal()
        .child(s)
        .into_any_element()
}

fn note_row(s: &str) -> AnyElement {
    text(t::T2, t::W_REGULAR, t::TEXT)
        .self_start()
        .px(px(t::S4))
        .py(px(t::S2))
        .rounded(px(t::R_CONTROL))
        .bg(hsla(t::SURFACE))
        .whitespace_normal()
        .child(s.to_string())
        .into_any_element()
}
