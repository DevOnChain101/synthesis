//! The model chip of a Super Agent composer and its popover: the configured models (the current one checked) over
//! the reasoning effort levels the chosen model really takes. It decides nothing: a pick or a level is an event,
//! and the owner applies it through the same calls `/model` and `/effort` use.
//!
//! Keys while open: Up and Down move, Enter or Space chooses, Left and Right step the effort, Esc closes.

use std::rc::Rc;

use gpui::{
    AnyElement, App, Context, Deferred, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Pixels, Render,
    ScrollHandle, SharedString, Size, StatefulInteractiveElement as _, Styled as _, Window,
    anchored, deferred, div, point, prelude::*, px,
};

use super::kit::{self, text};
use super::tokens::{self as t, hsla};
use crate::widgets::chrome::icon;

const WIDTH: f32 = 340.;
const LIST_H: f32 = 264.;

/// A press that opens or closes a popover.
pub(super) type OnPress = Rc<dyn Fn(&mut Window, &mut App)>;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModelChoice {
    /// `provider/model`, already cleaned for display.
    pub value: String,
    /// The effort levels it takes; empty: none.
    pub tiers: Vec<String>,
    /// Its context window in tokens; `None`: unknown.
    pub window: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Data {
    pub choices: Vec<ModelChoice>,
    /// The model in use (empty: not known).
    pub selected: String,
    /// `None`: auto (the provider's default).
    pub effort: Option<String>,
    /// Why the model cannot be changed now (the rows are shown, not chosen).
    pub locked: Option<String>,
}

impl Data {
    fn tiers(&self) -> &[String] {
        self.choices
            .iter()
            .find(|c| c.value == self.selected)
            .map_or(&[], |c| &c.tiers)
    }

    /// The level the next request carries for `c`: the chosen one when `c` takes it, else auto; `None`: `c` has no
    /// levels.
    pub fn effort_of(&self, tiers: &[String]) -> Option<String> {
        (!tiers.is_empty()).then(|| {
            self.effort
                .clone()
                .filter(|e| tiers.contains(e))
                .unwrap_or_else(|| "auto".into())
        })
    }

    /// "provider/model · high": what the chip says.
    pub fn chip(&self) -> String {
        let name = if self.selected.is_empty() {
            "Model"
        } else {
            &self.selected
        };
        match self.effort_of(self.tiers()) {
            Some(e) => format!("{name} \u{b7} {e}"),
            None => name.to_string(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Model(String),
    /// `None`: auto.
    Effort(Option<String>),
    Close,
}

pub struct ModelPicker {
    data: Data,
    cursor: usize,
    focus: FocusHandle,
    scroll: ScrollHandle,
}

impl EventEmitter<Event> for ModelPicker {}

impl Focusable for ModelPicker {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl ModelPicker {
    pub fn new(data: Data, cx: &mut Context<Self>) -> Self {
        let cursor = data
            .choices
            .iter()
            .position(|c| c.value == data.selected)
            .unwrap_or(0);
        let scroll = ScrollHandle::new();
        scroll.scroll_to_item(cursor);
        Self {
            data,
            cursor,
            focus: cx.focus_handle(),
            scroll,
        }
    }

    pub fn data(&self) -> &Data {
        &self.data
    }

    /// The owner's state moved (a level was applied, the models arrived).
    pub fn set(&mut self, data: Data, cx: &mut Context<Self>) {
        if self.data != data {
            self.cursor = self.cursor.min(data.choices.len().saturating_sub(1));
            self.data = data;
            cx.notify();
        }
    }

    fn choose(&mut self, i: usize, cx: &mut Context<Self>) {
        if self.data.locked.is_some() {
            return;
        }
        let Some(c) = self.data.choices.get(i) else {
            return;
        };
        if c.value != self.data.selected {
            cx.emit(Event::Model(c.value.clone()));
        }
        cx.emit(Event::Close);
    }

    /// Level `i` of `[auto, tiers...]`.
    fn level(&mut self, i: usize, cx: &mut Context<Self>) {
        let tiers = self.data.tiers();
        if tiers.is_empty() || i > tiers.len() {
            return;
        }
        let next = (i > 0).then(|| tiers[i - 1].clone());
        self.data.effort.clone_from(&next);
        cx.emit(Event::Effort(next));
        cx.notify();
    }

    fn level_index(&self) -> usize {
        let tiers = self.data.tiers();
        self.data
            .effort
            .as_ref()
            .and_then(|e| tiers.iter().position(|t| t == e))
            .map_or(0, |i| i + 1)
    }

    /// True when the key was the picker's.
    pub fn key(&mut self, key: &str, held: bool, cx: &mut Context<Self>) -> bool {
        let n = self.data.choices.len();
        match key {
            "escape" => cx.emit(Event::Close),
            "up" => self.cursor = self.cursor.saturating_sub(1),
            "down" => self.cursor = (self.cursor + 1).min(n.saturating_sub(1)),
            "enter" | "space" if !held => self.choose(self.cursor, cx),
            "enter" | "space" => {}
            "left" => self.level(self.level_index().saturating_sub(1), cx),
            "right" => self.level(self.level_index() + 1, cx),
            // Tab leaves nothing behind it: the picker closes
            "tab" => cx.emit(Event::Close),
            _ => return false,
        }
        self.scroll.scroll_to_item(self.cursor);
        cx.notify();
        true
    }

    fn row(&self, i: usize, c: &ModelChoice, cx: &mut Context<Self>) -> AnyElement {
        let on = c.value == self.data.selected;
        let locked = self.data.locked.is_some();
        div()
            .id(("sa-model", i))
            .debug_selector(move || format!("sa-model-{i}"))
            .flex()
            .flex_none()
            .items_center()
            .gap(px(t::S2))
            .h(px(32.))
            .px(px(t::S3))
            .rounded(px(t::R_CONTROL))
            .when(i == self.cursor && !locked, |d| d.bg(t::hover()))
            .when(locked && !on, |d| d.opacity(0.45))
            .when(!locked, |d| {
                d.cursor_pointer()
                    .hover(|d| d.bg(t::hover()))
                    .on_click(cx.listener(move |v, _, _, cx| v.choose(i, cx)))
            })
            .child(
                text(
                    t::T2,
                    if on { t::W_MEDIUM } else { t::W_REGULAR },
                    t::TEXT_STRONG,
                )
                .flex_1()
                .min_w(px(0.))
                .truncate()
                .child(c.value.clone()),
            )
            .children(
                self.data
                    .effort_of(&c.tiers)
                    .map(|e| text(t::T1, t::W_REGULAR, t::TEXT).flex_none().child(e)),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(14.))
                    .debug_selector(move || {
                        format!("sa-model-{}-{i}", if on { "check" } else { "blank" })
                    })
                    .children(on.then(|| icon("check", 14., hsla(t::TEXT_STRONG)))),
            )
            .into_any_element()
    }

    fn effort(&self, cx: &mut Context<Self>) -> AnyElement {
        let tiers = self.data.tiers();
        let head = div()
            .flex()
            .justify_between()
            .child(text(t::T2, t::W_MEDIUM, t::TEXT_STRONG).child("Reasoning effort"))
            .children(
                self.data
                    .effort_of(tiers)
                    .map(|e| text(t::T2, t::W_REGULAR, t::TEXT).child(e)),
            );
        let body = if tiers.is_empty() {
            text(t::T2, t::W_REGULAR, t::TEXT)
                .debug_selector(|| "sa-effort-none".to_string())
                .whitespace_normal()
                .opacity(0.7)
                .child("This model declares no effort levels.")
                .into_any_element()
        } else {
            let active = self.level_index();
            // equal segments across the popover: five levels and auto still fit
            let seg = std::iter::once("auto".to_string())
                .chain(tiers.iter().cloned())
                .enumerate()
                .map(|(i, l)| {
                    let on = i == active;
                    text(
                        t::T1,
                        t::W_MEDIUM,
                        if on { t::TEXT_STRONG } else { t::TEXT },
                    )
                    .id(("sa-effort", i))
                    .debug_selector(move || format!("sa-effort-{i}"))
                    .flex_1()
                    .h(px(26.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(t::R_CONTROL))
                    .cursor_pointer()
                    .when(on, |d| d.bg(hsla(t::BORDER)).shadow(kit::raised()))
                    .when(!on, |d| d.hover(|d| d.text_color(hsla(t::TEXT_STRONG))))
                    .on_click(cx.listener(move |v, _, _, cx| v.level(i, cx)))
                    .child(SharedString::from(l))
                });
            div()
                .flex()
                .gap(px(2.))
                .p(px(3.))
                .rounded(px(t::R_PANEL))
                .bg(t::well())
                .border_1()
                .border_color(t::stroke())
                .children(seg)
                .into_any_element()
        };
        div()
            .debug_selector(|| "sa-effort".to_string())
            .flex()
            .flex_col()
            .gap(px(t::S2))
            .px(px(t::S3))
            .pt(px(t::S3))
            .pb(px(t::S2))
            .border_t_1()
            .border_color(t::stroke())
            .child(head)
            .child(body)
            .into_any_element()
    }
}

impl Render for ModelPicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows: Vec<_> = self
            .data
            .choices
            .iter()
            .enumerate()
            .map(|(i, c)| self.row(i, c, cx))
            .collect();
        let empty = rows.is_empty();
        div()
            .id("sa-model-picker")
            .debug_selector(|| "sa-model-picker".to_string())
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|v, ev: &KeyDownEvent, _, cx| {
                let m = &ev.keystroke.modifiers;
                if !m.control
                    && !m.alt
                    && !m.platform
                    && v.key(ev.keystroke.key.as_str(), ev.is_held, cx)
                {
                    cx.stop_propagation();
                }
            }))
            .occlude()
            .w(px(WIDTH))
            .flex()
            .flex_col()
            .gap(px(t::S1))
            .p(px(t::S2))
            .rounded(px(t::R_PANEL))
            .bg(hsla(t::ELEVATED))
            .border_1()
            .border_color(hsla(t::BORDER))
            .shadow_lg()
            .child(
                text(t::T1, t::W_MEDIUM, t::TEXT)
                    .px(px(t::S3))
                    .pt(px(t::S1))
                    .child("Model"),
            )
            .child(
                div()
                    .id("sa-model-list")
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .max_h(px(LIST_H))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .children(rows),
            )
            .children(empty.then(|| {
                text(t::T2, t::W_REGULAR, t::TEXT)
                    .whitespace_normal()
                    .px(px(t::S3))
                    .pb(px(t::S2))
                    .child("No models configured. Add one in Settings.")
            }))
            .children(self.data.locked.clone().map(|why| {
                text(t::T1, t::W_REGULAR, t::SOFT_BEIGE)
                    .debug_selector(|| "sa-model-locked".to_string())
                    .whitespace_normal()
                    .px(px(t::S3))
                    .child(why)
            }))
            .child(self.effort(cx))
    }
}

/// The chip (a tab stop; Enter, Space or a click opens) with the popover over it while `open`.
pub fn chip(
    id: &'static str,
    label: String,
    focus: &FocusHandle,
    open: Option<gpui::Entity<ModelPicker>>,
    window: &Window,
    toggle: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    let toggle: OnPress = Rc::new(toggle);
    let (t1, t2) = (toggle.clone(), toggle.clone());
    let pill = super::chathost::pill(id, "model", &label)
        .max_w(px(300.))
        .child(
            div()
                .flex_none()
                .ml(px(t::S1))
                .child(icon("chevron-down", 12., hsla(t::TEXT))),
        )
        .track_focus(focus)
        .when(focus.is_focused(window), |d| {
            d.border_color(hsla(t::ACCENT))
        })
        .cursor_pointer()
        .on_click(move |_, w, cx| t1(w, cx))
        .on_key_down(move |ev: &KeyDownEvent, w, cx| {
            if !ev.is_held && matches!(ev.keystroke.key.as_str(), "enter" | "space") {
                cx.stop_propagation();
                t2(w, cx);
            }
        });
    let size = window.viewport_size();
    div()
        .relative()
        .min_w(px(0.))
        .child(pill)
        .children(open.map(|p| {
            let backdrop = backdrop(size, toggle);
            div().child(backdrop).child(
                deferred(div().absolute().bottom(px(30.)).left_0().child(p)).with_priority(2),
            )
        }))
        .into_any_element()
}

/// A clear sheet over the window under an open popover: the click outside it (its own button's included) closes it.
pub(super) fn backdrop(size: Size<Pixels>, close: OnPress) -> Deferred {
    deferred(
        anchored().position(point(px(0.), px(0.))).child(
            div()
                .id("sa-popover-backdrop")
                .debug_selector(|| "sa-popover-backdrop".to_string())
                .w(size.width)
                .h(size.height)
                .occlude()
                .on_click(move |_, w, cx| close(w, cx)),
        ),
    )
    .with_priority(1)
}
