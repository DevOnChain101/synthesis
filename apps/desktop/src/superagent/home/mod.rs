//! The Super Agent home, the command centre (spec `super-agent-s1.md` 5.5, mock `super-agent-v3`): one scroll column
//! with no title. Needs you (rows, the decision card in place of a row on Review), Running, Finished, then a slot for
//! the Super-Agent conversation (phase B3 builds it, the lead wires it). Loading is skeleton rows, an error is a
//! banner with Retry (R), nothing at all is the three kinds of "What should we work on?".
//!
//! The data is `OutcomesView`'s (read through `data`), an answer goes through `OutcomesView::send_effect`. A T1 row
//! the server offers one-tap on has a button and the A key (`one_tap` below holds the rules). An answer the owner
//! holds has a toast with Undo and the U key (`undo`, the same rules); batch apply is gated off
//! (`data::Gates::SHIPPED`).

pub mod card;
pub mod data;
pub mod finished;
pub mod needs;
pub mod running;
#[cfg(feature = "shot")]
pub mod shot;
#[cfg(test)]
mod tests;
pub mod welcome;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use gpui::{
    AnyElement, AnyView, App, Bounds, ClickEvent, Context, Div, Entity, EventEmitter, FocusHandle,
    Focusable, InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Pixels,
    Render, ScrollHandle, Stateful, StatefulInteractiveElement as _, Styled as _, Subscription,
    Window, canvas, div, prelude::*, px,
};

use super::kit::{self, ButtonKind, Status};
use super::tokens::{self as t, hsla};
use crate::approvals::Popup;
use crate::live::{ARM_MS, local_offset_min};
use crate::superagent::outcomes::OutcomesView;
use crate::superagent::outcomes::kind_picker::{ROWS, refusal};
use crate::superagent::outcomes::model::{Effect, Screen, Tap};
use crate::widgets::chrome::OnClick;
use data::{Gates, Model, Target};

/// How long "Snooze" puts a row off (never past its expiry).
const SNOOZE_MS: i64 = 3_600_000;

/// A row was opened: the shell shows the frame.
pub enum HomeEvent {
    OpenOutcome(String),
    /// A session waits for a tool permission: it is answered in the session itself.
    OpenSession(String),
}

impl EventEmitter<HomeEvent> for HomeView {}

/// More waiting decisions than this are behind "Show N more" (not while a card is open).
const FIRST: usize = 5;

/// The decision opened in place of its row. The card exists once the outcome's detail has landed.
pub(crate) struct Open {
    pub outcome: String,
    /// The row's own decision; `None` (an older orchestrator): the outcome's first open one.
    pub decision: Option<String>,
    pub popup: Option<Popup>,
    /// When the card got the keys: they act 400 ms later (the engagement guard).
    pub since: i64,
}

pub struct HomeView {
    pub(crate) outcomes: Entity<OutcomesView>,
    focus: FocusHandle,
    scroll: ScrollHandle,
    pub(crate) cursor: Option<usize>,
    pub(crate) open: Option<Open>,
    show_all: bool,
    /// The "Lapsed" and "Answered, recorded" sections are collapsed until asked for.
    show_lapsed: bool,
    show_answered: bool,
    /// The row Alt+A went to last.
    alt_a: Option<String>,
    gates: Gates,
    /// One-tap rows on screen, by `tap_id`: where each is and since when. A click counts only on a row that
    /// has stood there for `ARM_MS`.
    armed: HashMap<String, (usize, i64)>,
    /// The one-tap row under the keyboard cursor and since when (the A key's own delay).
    cursor_on: Option<(String, i64)>,
    /// The held answer the Undo toast offers and since when it has been on screen (a click's delay).
    undo_shown: Option<(String, i64)>,
    /// The same since the home has held the keyboard with it (the U key's own delay).
    undo_keys: Option<(String, i64)>,
    /// Where each row (by its place in `Model::flat`) was painted in this frame.
    placed: Rc<RefCell<HashMap<usize, Bounds<Pixels>>>>,
    /// The row to scroll into view when it is next painted.
    reveal: Rc<Cell<Option<usize>>>,
    /// Set on the first draw (it needs the window).
    activation: Option<Subscription>,
    /// A one-tap was sent from here: its reply is shown under the rows.
    tapped: bool,
    /// Decision id -> snoozed until (ms); `None` until read from `desktop-state.json`.
    snoozed: Option<HashMap<String, i64>>,
    /// The Super-Agent conversation (phase B3); the lead sets it.
    conversation: Option<AnyView>,
    /// Rows of that conversation: with none and nothing else, the home is the welcome page.
    chat_rows: usize,
    pub(crate) welcome: welcome::Welcome,
}

/// What a plain key does on the home while no card is open (a pure map, so it is tested).
#[derive(Debug, PartialEq, Eq)]
pub enum Act {
    Down,
    Up,
    Open,
    Retry,
    Kind(usize),
    OneTap,
    Undo,
}

pub fn act(key: &str, error: bool, empty: bool) -> Option<Act> {
    match key {
        "j" | "down" => Some(Act::Down),
        "k" | "up" => Some(Act::Up),
        "enter" => Some(Act::Open),
        "a" => Some(Act::OneTap),
        "u" => Some(Act::Undo),
        "r" if error => Some(Act::Retry),
        "1" | "2" | "3" if empty => Some(Act::Kind(key.parse::<usize>().unwrap_or(1) - 1)),
        _ => None,
    }
}

impl HomeView {
    pub fn new(outcomes: Entity<OutcomesView>, cx: &mut Context<Self>) -> Self {
        cx.observe(&outcomes, |_, _, cx| cx.notify()).detach();
        Self {
            outcomes,
            focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            cursor: None,
            open: None,
            show_all: false,
            show_lapsed: false,
            show_answered: false,
            alt_a: None,
            gates: Gates::SHIPPED,
            armed: HashMap::new(),
            cursor_on: None,
            undo_shown: None,
            undo_keys: None,
            placed: Rc::default(),
            reveal: Rc::default(),
            activation: None,
            tapped: false,
            snoozed: None,
            conversation: None,
            chat_rows: 0,
            welcome: welcome::Welcome::new(cx),
        }
    }

    pub fn set_conversation(&mut self, c: Option<AnyView>, cx: &mut Context<Self>) {
        self.conversation = c;
        cx.notify();
    }

    /// The conversation moved: while it is all the home holds, its end (the composer) is kept in view.
    pub fn set_chat_rows(&mut self, rows: usize, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.chat_rows, rows) != rows {
            if self.model(cx).is_empty() {
                self.scroll.scroll_to_bottom();
            }
            cx.notify();
        }
    }

    /// The home was shown: the keys come here.
    pub fn shown(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // what was on screen before does not count: one-tap and Undo wait again
        self.disarm();
        window.focus(&self.focus, cx);
    }

    pub(crate) fn now(&self, cx: &App) -> i64 {
        data::now(self.outcomes.read(cx))
    }

    pub(crate) fn model(&self, cx: &App) -> Model {
        let o = self.outcomes.read(cx);
        let mut m = data::model(o);
        if let Some(s) = &self.snoozed {
            data::snooze(&mut m, s, data::now(o), local_offset_min());
        }
        m
    }

    // ------------------------------------------------------------------------------------------ one-tap

    fn disarm(&mut self) {
        self.armed.clear();
        self.cursor_on = None;
        self.undo_shown = None;
        self.undo_keys = None;
    }

    /// Something else is pending (a card, a dialog or popover, a chat's question, an answer in flight): no
    /// one-tap is drawn or taken.
    fn tap_blocked(&self, cx: &App) -> bool {
        let o = self.outcomes.read(cx);
        self.open.is_some()
            || self.welcome.menu
            || o.state.screen != Screen::Ready
            || o.state.picker.is_some()
            || o.state.guide.is_some()
            || o.state.ask.sending
            || o.chat_ask_waiting()
    }

    /// The row is drawn: not folded behind "Show N more".
    fn unfolded(&self, i: usize) -> bool {
        self.show_all || i < FIRST
    }

    /// The whole row is inside the scrolled column: what the keyboard answers can be seen.
    fn in_view(&self, i: usize) -> bool {
        let view = self.scroll.bounds();
        self.placed
            .borrow()
            .get(&i)
            .is_some_and(|b| b.top() >= view.top() && b.bottom() <= view.bottom())
    }

    /// Row `i` with its painted place recorded; the row to reveal is scrolled into view.
    pub(super) fn place(&self, i: usize, row: AnyElement, cx: &Context<Self>) -> AnyElement {
        let (placed, reveal) = (self.placed.clone(), self.reveal.clone());
        let (scroll, home) = (self.scroll.clone(), cx.entity_id());
        let probe = canvas(
            move |b, _, cx: &mut App| {
                placed.borrow_mut().insert(i, b);
                if reveal.get() != Some(i) {
                    return;
                }
                reveal.set(None);
                let view = scroll.bounds();
                // too high, or too tall to fit: its top comes to the top; too low: its end to the end
                let by = if b.top() < view.top() || b.size.height > view.size.height {
                    view.top() - b.top()
                } else if b.bottom() > view.bottom() {
                    view.bottom() - b.bottom()
                } else {
                    return;
                };
                let mut at = scroll.offset();
                at.y += by;
                scroll.set_offset(at);
                // this frame is laid out already: draw the next one
                cx.defer(move |cx| cx.notify(home));
            },
            |_, _, _, _| {},
        );
        div()
            .flex()
            .flex_col()
            .child(row)
            .child(probe.absolute().inset_0())
            .into_any_element()
    }

    /// Per frame: when each one-tap row got where it is, and when the cursor got onto one. `keys`: the home
    /// holds the keyboard.
    fn arm(&mut self, keys: bool, cx: &mut Context<Self>) {
        if self.tap_blocked(cx) {
            self.disarm();
            return;
        }
        let now = self.now(cx);
        let m = self.model(cx);
        let since = |was: Option<(String, i64)>, key: &str| match was {
            Some((k, since)) if k == key => (k, since),
            _ => (key.to_string(), now),
        };
        let toast = m.toast.as_ref().filter(|t| t.undo);
        self.undo_shown = toast.map(|t| since(self.undo_shown.take(), &t.key));
        self.undo_keys = toast
            .filter(|_| keys)
            .map(|t| since(self.undo_keys.take(), &t.key));
        let mut seen = HashMap::new();
        let mut cursor = None;
        for (i, r) in m.needs.iter().enumerate() {
            let Some(t) = r.one_tap(self.gates).filter(|_| self.unfolded(i)) else {
                continue;
            };
            let id = tap_id(t);
            if self.cursor == Some(i) && keys {
                cursor = Some(match self.cursor_on.take() {
                    Some((was, since)) if was == id => (was, since),
                    _ => (id.clone(), now),
                });
            }
            let since = self
                .armed
                .get(&id)
                .filter(|a| a.0 == i)
                .map_or(now, |a| a.1);
            seen.insert(id, (i, since));
        }
        self.armed = seen;
        self.cursor_on = cursor;
    }

    /// Sends the one-tap answer of row `id` (a real click, or A: `key`). Everything is checked against the
    /// rows as they are now; the row must have been in place (the cursor on it, for A) for `ARM_MS`, so an
    /// answer never lands on a row that has just moved under the pointer or the cursor. `false`: not taken.
    pub(crate) fn one_tap(&mut self, id: &str, key: bool, cx: &mut Context<Self>) -> bool {
        if self.tap_blocked(cx) {
            return false;
        }
        let now = self.now(cx);
        let m = self.model(cx);
        let found = m.needs.iter().enumerate().find_map(|(i, r)| {
            let t = r.one_tap(self.gates)?;
            (tap_id(t) == id).then(|| (i, t.clone()))
        });
        let Some((i, tap)) = found.filter(|(i, _)| self.unfolded(*i)) else {
            return false;
        };
        let since = if key {
            self.cursor_on
                .as_ref()
                .filter(|c| c.0 == id && self.cursor == Some(i))
                .map(|c| c.1)
        } else {
            self.armed.get(id).filter(|a| a.0 == i).map(|a| a.1)
        };
        if since.is_none_or(|s| now < s + ARM_MS) || (key && !self.in_view(i)) {
            return false;
        }
        self.armed.clear();
        self.cursor_on = None;
        self.tapped = true;
        self.outcomes
            .update(cx, |o, cx| data::answer(o, Effect::OneTap(tap), cx));
        cx.notify();
        true
    }

    /// Undo of the held answer `key` (a real click, or U: `by_key`). The toast must still offer exactly
    /// that answer, with nothing else pending, and have stood for `ARM_MS`. `false`: not taken. The server
    /// decides whether it was in time.
    pub(crate) fn undo(&mut self, key: &str, by_key: bool, cx: &mut Context<Self>) -> bool {
        if self.tap_blocked(cx) || !self.gates.undo {
            return false;
        }
        let now = self.now(cx);
        let offered = self.model(cx).toast.is_some_and(|t| t.undo && t.key == key);
        let armed = if by_key {
            &self.undo_keys
        } else {
            &self.undo_shown
        };
        if !offered || !matches!(armed, Some((k, since)) if k == key && now >= since + ARM_MS) {
            return false;
        }
        self.disarm();
        self.outcomes.update(cx, |o, _| o.undo(key));
        cx.notify();
        true
    }

    /// "Snooze 1 h" of the open card: the row goes to the end of its tier group, still counted, until then or
    /// its expiry.
    pub(crate) fn snooze(&mut self, cx: &mut Context<Self>) {
        let now = self.now(cx);
        let Some(id) = self.open.as_ref().and_then(|o| o.decision.clone()) else {
            return;
        };
        let m = self.model(cx);
        let expires = m
            .needs
            .iter()
            .find(|r| r.decision.as_ref() == Some(&id))
            .and_then(|r| r.expires_ms);
        let until = expires.map_or(now + SNOOZE_MS, |x| x.min(now + SNOOZE_MS));
        let all = self.snoozed.get_or_insert_default();
        all.insert(id, until);
        all.retain(|d, t| *t > now && m.needs.iter().any(|r| r.decision.as_ref() == Some(d)));
        if let Some(home) = &self.welcome.home {
            // a lost write only shows the row again
            let _ = crate::last_session::save_snoozed(home, all);
        }
        self.open = None;
        cx.notify();
    }

    // ------------------------------------------------------------------------------------------ actions

    /// Review: the decision card opens in place of the row once its brief has been read; it has the keys from now.
    pub fn review(&mut self, key: &str, cx: &mut Context<Self>) {
        self.review_decision(key, None, cx);
    }

    fn review_decision(&mut self, key: &str, decision: Option<String>, cx: &mut Context<Self>) {
        let now = self.now(cx);
        self.tapped = false;
        self.open = Some(Open {
            outcome: key.into(),
            decision,
            popup: None,
            since: now,
        });
        self.outcomes.update(cx, |o, cx| data::review(o, key, cx));
        cx.notify();
    }

    /// Alt+A: the next waiting thing (the oldest first, then around). A decision opens inline, a session is shown.
    pub fn next_decision(&mut self, cx: &mut Context<Self>) {
        let m = self.model(cx);
        let keys: Vec<_> = m.needs.iter().map(|r| r.id().to_string()).collect();
        let i = match self
            .alt_a
            .as_ref()
            .and_then(|c| keys.iter().position(|k| k == c))
        {
            Some(i) => (i + 1) % keys.len(),
            None if keys.is_empty() => return,
            None => 0,
        };
        self.alt_a = Some(keys[i].clone());
        self.cursor = Some(i);
        self.reveal.set(Some(i));
        self.activate(Target::Need(i), cx);
        cx.notify();
    }

    fn activate(&mut self, at: Target, cx: &mut Context<Self>) {
        let m = self.model(cx);
        match at {
            Target::Need(i) => match m.needs.get(i) {
                Some(r) if r.kind == crate::approvals::Kind::Tool => {
                    cx.emit(HomeEvent::OpenSession(r.key.clone()))
                }
                // an answer is on its way: no second card over it
                Some(r) if r.held && r.kind == crate::approvals::Kind::Decision => {}
                // a contract is read and approved in the outcome's own frame
                Some(r) if r.kind == crate::approvals::Kind::Contract => {
                    cx.emit(HomeEvent::OpenOutcome(r.key.clone()))
                }
                Some(r) => self.review_decision(&r.key, r.decision.clone(), cx),
                None => {}
            },
            Target::Run(i) => {
                if let Some(r) = m.running.get(i) {
                    cx.emit(HomeEvent::OpenOutcome(r.id.clone()))
                }
            }
            Target::Fin(i) => {
                if let Some(r) = m.finished.get(i) {
                    cx.emit(HomeEvent::OpenOutcome(r.id.clone()))
                }
            }
        }
    }

    fn retry(&mut self, cx: &mut Context<Self>) {
        self.outcomes.update(cx, data::retry);
    }

    /// An inline kind of the empty state: the kind picker opens with that row chosen (Enter starts it).
    fn kind(&mut self, i: usize, cx: &mut Context<Self>) {
        let st = &self.outcomes.read(cx).state;
        if refusal(ROWS[i], &st.screen, st.read_only_goal).is_some() {
            return;
        }
        self.outcomes.update(cx, |o, _| {
            o.state.open_picker();
            o.state.pick(i);
        });
    }

    fn step(&mut self, down: bool, cx: &mut Context<Self>) {
        let n = self.model(cx).flat().len();
        if n == 0 {
            return;
        }
        self.cursor = Some(match (self.cursor, down) {
            (None, true) => 0,
            (None, false) => n - 1,
            (Some(c), true) => (c + 1).min(n - 1),
            (Some(c), false) => c.saturating_sub(1),
        });
        self.reveal.set(self.cursor);
        cx.notify();
    }

    // ------------------------------------------------------------------------------------------ the open card

    /// Per frame: the card follows the fresh data. It is made when the outcome's detail has landed; it closes when
    /// the outcome is gone, the link is down, or nothing is pending any more (answered).
    fn sync(&mut self, cx: &mut Context<Self>) {
        let now = self.now(cx);
        let Some(open) = self.open.as_mut() else {
            return;
        };
        let st = &self.outcomes.read(cx).state;
        if st.screen != Screen::Ready || !st.items.iter().any(|i| i.row.id == open.outcome) {
            self.open = None;
            return;
        }
        let landed = st.selected.as_deref() == Some(open.outcome.as_str())
            && st
                .detail
                .as_ref()
                .is_some_and(|d| d.outcome == open.outcome);
        if !landed {
            return;
        }
        // a held answer closes its card: the toast (with Undo) takes over
        let held = |id: &str| {
            let mut held = st.held.iter().filter(|h| h.done.is_none());
            held.any(|h| h.decision.as_deref() == Some(id))
        };
        if open.popup.as_ref().is_some_and(|p| held(&p.card.id)) {
            // closed, not moved to the next card: that would cover the toast
            self.open = None;
            return;
        }
        let wanted = |id: &str| !held(id) && open.decision.as_deref().is_none_or(|d| d == id);
        let found = st.cards().iter().find(|c| c.resolvable() && wanted(&c.id));
        let Some(c) = found.cloned() else {
            self.open = None;
            return;
        };
        open.popup = Some(match open.popup.take() {
            None => {
                open.since = now;
                Popup::new(open.outcome.clone(), c, now)
            }
            Some(mut p) => {
                // the reply came back (or the link ended): whatever it said, the choice is gone
                if p.sent_at.is_some_and(|n| st.answers > n || !st.ask.sending) {
                    p.sent_at = None;
                    p.ask.answered(st.ask.notice.clone().unwrap_or_default());
                }
                if p.card.id == c.id {
                    p.update(c, now);
                    p
                } else {
                    open.since = now;
                    Popup::new(open.outcome.clone(), c, now)
                }
            }
        });
    }

    /// Enter and the Send button: the answer, when the popup's rules allow it.
    pub(crate) fn send(&mut self, cx: &mut Context<Self>) {
        let now = self.now(cx);
        let answers = self.outcomes.read(cx).state.answers;
        let Some(p) = self.open.as_mut().and_then(|o| o.popup.as_mut()) else {
            return;
        };
        if let crate::approvals::Out::Send(e) = p.key("enter", now) {
            p.sent_at = Some(answers);
            self.outcomes.update(cx, |o, cx| data::answer(o, e, cx));
        }
        cx.notify();
    }

    // ------------------------------------------------------------------------------------------ keys

    /// Alt+A, J/K, Enter, Esc, R and the digits. Plain keys act on the card while one is open (after its guard).
    pub fn on_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        let (k, m) = (&ev.keystroke, &ev.keystroke.modifiers);
        let key = k.key.as_str();
        if self.outcomes.read(cx).state.picker.is_some() {
            return false;
        }
        if m.alt && !m.control && !m.platform && !m.shift && key == "a" {
            self.next_decision(cx);
            return true;
        }
        if m.control || m.alt || m.platform || m.shift {
            return false;
        }
        if self.open.is_some() {
            return self.card_key(key, ev.is_held, cx);
        }
        let model = self.model(cx);
        match act(key, model.retry, model.is_empty() && self.chat_rows == 0) {
            Some(Act::Down) => self.step(true, cx),
            Some(Act::Up) => self.step(false, cx),
            Some(Act::Open) if !ev.is_held => {
                if let Some(at) = self.cursor.and_then(|c| model.flat().get(c).copied()) {
                    self.activate(at, cx);
                }
            }
            Some(Act::Retry) => self.retry(cx),
            Some(Act::OneTap) => {
                let id = self.cursor_on.as_ref().map(|c| c.0.clone());
                return !ev.is_held && id.is_some_and(|id| self.one_tap(&id, true, cx));
            }
            Some(Act::Undo) => {
                let key = self.undo_keys.as_ref().map(|c| c.0.clone());
                return !ev.is_held && key.is_some_and(|k| self.undo(&k, true, cx));
            }
            Some(Act::Kind(i)) => self.kind(i, cx),
            Some(Act::Open) | None => return false,
        }
        true
    }

    fn card_key(&mut self, key: &str, held: bool, cx: &mut Context<Self>) -> bool {
        let now = self.now(cx);
        let Some(open) = self.open.as_mut() else {
            return false;
        };
        if key == "escape" {
            self.open = None;
            cx.notify();
            return true;
        }
        // the engagement guard: a key typed ahead of the card (or still held) answers nothing
        if now < open.since + ARM_MS || (held && key == "enter") {
            return true;
        }
        let Some(p) = open.popup.as_mut() else {
            return true;
        };
        if key == "enter" {
            self.send(cx);
            return true;
        }
        let handled = !matches!(p.key(key, now), crate::approvals::Out::Pass);
        cx.notify();
        handled
    }

    // ------------------------------------------------------------------------------------------ drawing

    fn banner(&self, m: &Model, cx: &mut Context<Self>) -> Option<AnyElement> {
        let text = m.banner.clone()?;
        Some(
            div()
                .debug_selector(|| "home-banner".to_string())
                .flex()
                .items_center()
                .gap(px(t::S3))
                .px(px(t::S5))
                .py(px(t::S2))
                .bg(hsla(t::ELEVATED))
                .border_b_1()
                .border_color(t::stroke())
                .child(
                    kit::text(t::T4, t::W_REGULAR, Status::Failed.colour())
                        .child(Status::Failed.glyph_and_word().0),
                )
                .child(
                    kit::text(t::T2, t::W_REGULAR, t::TEXT_STRONG)
                        .flex_1()
                        .min_w(px(0.))
                        .truncate()
                        .child(text),
                )
                .children(m.retry.then(|| {
                    kit::button(
                        "home-retry",
                        "Retry R",
                        ButtonKind::Secondary,
                        false,
                        Some(Box::new(cx.listener(|v, _, _, cx| v.retry(cx)))),
                    )
                }))
                .into_any_element(),
        )
    }

    fn skeleton(&self) -> AnyElement {
        let bar = |w: f32, h: f32| {
            div()
                .h(px(h))
                .w(px(w))
                .rounded(px(t::R_PILL))
                .bg(hsla(t::ELEVATED))
        };
        let sec = || {
            div()
                .flex()
                .flex_col()
                .gap(px(t::S1))
                .child(bar(96., 16.).mx(px(t::S4)).mb(px(t::S2)))
                .children((0..2).map(|_| {
                    div()
                        .flex()
                        .items_center()
                        .gap(px(t::S4))
                        .px(px(t::S4))
                        .py(px(t::S2))
                        .min_h(px(52.))
                        .child(bar(16., 16.))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(t::S2))
                                .child(bar(240., 12.))
                                .child(bar(150., 10.)),
                        )
                }))
        };
        div()
            .debug_selector(|| "home-skeleton".to_string())
            .flex()
            .flex_col()
            .gap(px(t::S5))
            .child(sec())
            .child(sec())
            .into_any_element()
    }
}

impl Focusable for HomeView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// A one-tap row as the person saw it: another revision or brief is another row.
pub(super) fn tap_id(t: &Tap) -> String {
    format!("{}@{}:{}", t.decision, t.revision, t.brief_sha256)
}

/// A section: the header (title, count) over its rows.
pub(in crate::superagent) fn section(
    id: &'static str,
    title: &'static str,
    count: usize,
    rows: Vec<AnyElement>,
) -> Div {
    div()
        .debug_selector(move || format!("{id}-sec"))
        .flex()
        .flex_col()
        .gap(px(t::S1))
        .child(kit::section_header(id, title, Some(count)))
        .children(rows)
}

/// What one list row shows: the glyph, the title, plain meta parts then beige notes, trailing controls.
pub(in crate::superagent) struct RowSpec {
    pub status: Status,
    pub title: String,
    pub meta: Vec<String>,
    pub notes: Vec<String>,
    pub trailing: Vec<AnyElement>,
    pub current: bool,
}

/// min h 52, p 8 x 16, r 8: glyph, title 13/500 over meta 12, trailing. `on_click` is the title area's (the buttons
/// have their own), so a click never fires two handlers.
pub(in crate::superagent) fn row(
    id: (&'static str, usize),
    s: RowSpec,
    on_click: Option<OnClick>,
) -> Stateful<Div> {
    let (name, i) = id;
    let mut main = div()
        .id((name, i + 1000))
        .flex_1()
        .min_w(px(0.))
        .flex()
        .flex_col()
        .child(
            kit::text(t::T3, t::W_MEDIUM, t::TEXT_STRONG)
                .truncate()
                .child(s.title),
        )
        .child(
            div()
                .flex()
                .gap_x(px(t::S4))
                // a note that does not fit goes to the next line, never cut
                .flex_wrap()
                .overflow_hidden()
                .children(
                    s.meta
                        .into_iter()
                        .map(|m| kit::text(t::T2, t::W_REGULAR, t::TEXT).child(m)),
                )
                .children(
                    s.notes
                        .into_iter()
                        .map(|m| kit::text(t::T2, t::W_REGULAR, t::SOFT_BEIGE).child(m)),
                ),
        );
    if let Some(f) = on_click {
        main = main
            .cursor_pointer()
            .on_click(move |e: &ClickEvent, w, cx| f(e, w, cx));
    }
    div()
        .id(id)
        .debug_selector(move || format!("{name}-{i}"))
        .flex()
        .items_center()
        .gap(px(t::S4))
        .min_h(px(52.))
        .px(px(t::S4))
        .py(px(t::S2))
        .rounded(px(t::R_CONTROL))
        .when(s.current, |d| d.bg(hsla(t::SURFACE)))
        .hover(|d| d.bg(hsla(t::SURFACE)))
        .child(
            kit::text(t::T4, t::W_REGULAR, s.status.colour())
                .size(px(16.))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .child(s.status.glyph_and_word().0),
        )
        .child(main)
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(t::S2))
                .children(s.trailing),
        )
}

/// The conversation slot: B3 builds the chat, the lead hands it in. The home body ends with it.
pub fn render(
    home: &mut HomeView,
    conversation: Option<AnyElement>,
    window: &mut Window,
    cx: &mut Context<HomeView>,
) -> AnyElement {
    if home.activation.is_none() {
        // the window came or went: what was on screen before does not count, one-tap and Undo wait again
        home.activation = Some(cx.observe_window_activation(window, |v, _, cx| {
            v.disarm();
            cx.notify();
        }));
    }
    home.placed.borrow_mut().clear();
    home.sync(cx);
    if home.snoozed.is_none() {
        let dir = home.welcome.home.as_deref();
        home.snoozed = dir.map(crate::last_session::load_snoozed);
    }
    home.arm(home.focus.is_focused(window), cx);
    let m = home.model(cx);
    let welcome = m.is_empty() && home.chat_rows == 0;
    let (conversation_below, conversation) = if welcome {
        (conversation, None)
    } else {
        (None, conversation)
    };
    if !welcome {
        // the workspace menu never outlives its page (it would come back over what waits for the person)
        home.welcome.menu = false;
    }
    let page = welcome.then(|| home.welcome_page(window, cx));
    let toast = home.undo_toast(&m, cx);
    let body: Vec<AnyElement> = if m.loading {
        vec![home.skeleton()]
    } else if m.is_empty() {
        // only the conversation: no empty sections over it
        vec![]
    } else {
        vec![home.needs(&m, cx)]
            .into_iter()
            .chain(home.logs(&m, cx))
            .chain([home.running(&m, cx), home.finished(&m, cx)])
            .collect()
    };
    div()
        .id("sa-home")
        .debug_selector(|| "sa-home".to_string())
        .track_focus(&home.focus)
        .on_key_down(cx.listener(|v, ev: &KeyDownEvent, window, cx| {
            // plain keys are the home's only while it holds them itself: typed into the composer (or a control
            // of the page) they are text
            let mine = v.focus.is_focused(window) || ev.keystroke.modifiers.alt;
            if mine && v.on_key(ev, cx) {
                cx.stop_propagation();
            }
        }))
        .size_full()
        .flex()
        .flex_col()
        .children(home.banner(&m, cx))
        // nothing at all: the welcome page in the middle of the room, the composer at the bottom
        .children(page.map(|page| {
            div()
                .id("home-welcome")
                .flex_1()
                .min_h(px(0.))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .child(
                    div()
                        .flex_none()
                        .my_auto()
                        .w_full()
                        .max_w(px(728.))
                        .mx_auto()
                        .px(px(t::S5 + t::S4))
                        .py(px(t::S4))
                        .child(page),
                )
        }))
        .children(welcome.then(|| {
            div()
                .debug_selector(|| "home-conversation".to_string())
                .flex_none()
                .w_full()
                .max_w(px(728.))
                .mx_auto()
                .px(px(t::S5))
                .pt(px(t::S2))
                .pb(px(t::S4))
                .children(conversation_below)
        }))
        .children((!welcome).then(|| {
            div()
                .id("home-scroll")
                .flex_1()
                .min_h(px(0.))
                .overflow_y_scroll()
                .track_scroll(&home.scroll)
                .child(
                    div()
                        .w_full()
                        .max_w(px(728.))
                        .mx_auto()
                        .px(px(t::S5))
                        .py(px(t::S6))
                        .flex()
                        .flex_col()
                        .gap(px(t::S5))
                        .children(body)
                        // the conversation slot (phase B3): the orchestrator chat with its proposal cards
                        .child(
                            div()
                                .debug_selector(|| "home-conversation".to_string())
                                .children(conversation),
                        ),
                )
        }))
        .children(toast)
        .into_any_element()
}

impl Render for HomeView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = self.conversation.clone().map(IntoElement::into_any_element);
        render(self, c, window, cx)
    }
}
