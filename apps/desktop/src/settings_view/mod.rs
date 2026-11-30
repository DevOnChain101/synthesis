//! Settings: a centred popup over the TUI view (backdrop, tabs of sections, search, scrolling body), not a view of
//! its own. Every field reads and writes the real USER settings file (`SettingsStore`, atomic write); what the
//! desktop reads applies at once (the shell gets [`Applied`]), the rest says "next session" and offers
//! [`Restart`]. The design has no form for these sections, so it is filled with the real schema of
//! `synthesis-settings-ui` (docs/specs/desktop.md section 6). `model` holds all the logic and is tested without
//! a window; this file only paints it.

mod browser_ui;
mod editors_ui;
mod keys;
mod mcp_ui;
pub mod model;
mod models_ui;
mod nav;
#[cfg(feature = "shot")]
pub mod shot;

use std::collections::HashMap;

use gpui::{
    AnyElement, ClickEvent, Context, Entity, EventEmitter, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, div, prelude::*, px,
};
use gpui_component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_component::scroll::Scrollbar;
use gpui_component::slider::{Slider, SliderEvent, SliderState};
use synthesis_app::provider_cfg::{Confirm, Draft as ProviderDraft, url_warning};
use synthesis_cli_ui_render::theme as t;
use synthesis_config::Protocol;
use synthesis_config::secrets::{api_key_name, header_name, reference};
use synthesis_settings_ui::{Kind, ListItem, Origin, Section};

use crate::theme::hsla;
use crate::tui_view::layout::Hidden;
use model::{Cfg, Change, Control, Model, Outcome, Row};
use nav::{NAV, Nav};

/// The popup is 720 to 960 wide (75% of the area), at most 720 high (85%), and keeps a margin to the window.
pub const POPUP_MIN_W: f32 = 720.;
pub const POPUP_MAX_W: f32 = 960.;
pub const POPUP_MAX_H: f32 = 720.;
const MARGIN: f32 = 16.;
/// Below this the popup is as large as the window allows.
const MIN_W: f32 = 280.;
const MIN_H: f32 = 240.;
/// Spacing scale (8 / 12 / 16 / 20), the popup's side padding, and the fixed metrics of the rows and the list.
const PAD: f32 = 20.;
const NAV_ITEM_H: f32 = 30.;
const ROW_MIN_H: f32 = 52.;
const NUMBER_W: f32 = 96.;
const RESET_W: f32 = 26.;

/// The backdrop colour: under the popup and, painted by the shell, behind the title bar's buttons.
pub(crate) fn scrim() -> gpui::Hsla {
    alpha([0, 0, 0], 0.5)
}

/// Size of the popup in a content area `w` x `h`.
pub fn popup_size(w: f32, h: f32) -> (f32, f32) {
    (
        (w * 0.75)
            .clamp(POPUP_MIN_W, POPUP_MAX_W)
            .min(w - 2. * MARGIN)
            .max(MIN_W)
            .min(w),
        (h * 0.85)
            .clamp(MIN_H, POPUP_MAX_H)
            .min(h - 2. * MARGIN)
            .max(MIN_H)
            .min(h),
    )
}

/// Width of the section list: narrower in a small popup.
pub fn nav_w(pw: f32) -> f32 {
    if pw >= 640. { 188. } else { 124. }
}

/// Width of the column all the controls of a row sit in, right-aligned.
pub fn control_w(pw: f32) -> f32 {
    (pw * 0.36).clamp(168., 280.)
}

/// Focus ring of a control reached with the keyboard.
fn ring(s: gpui::StyleRefinement) -> gpui::StyleRefinement {
    s.border_1().border_color(hsla(t::ACCENT))
}

/// Space or Enter on a focused control.
fn activates(ev: &gpui::KeyDownEvent) -> bool {
    matches!(ev.keystroke.key.as_str(), "space" | "enter")
}

/// A card of rows.
fn card() -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .rounded(px(8.))
        .border_1()
        .border_color(hsla(t::BORDER))
        .bg(alpha(t::TEXT, 0.025))
        .overflow_hidden()
}

/// The dash panels switched off in `synt.tui.panels.*` (applied when the TUI view starts).
pub fn hidden_from(tui: &synthesis_settings::UiSettings) -> Hidden {
    Hidden::from_ui(tui)
}

/// The person closed the popup (x button, Esc or a click on the backdrop).
pub struct Close;

/// `synt.tui` changed (a saved edit, or a slider being dragged): the shell applies it to the window and the TUI view.
pub struct Applied(pub synthesis_settings::UiSettings);

/// "Restart session": the shell opens a fresh session, which reads the settings again.
pub struct Restart;

fn alpha(c: t::Rgb, a: f32) -> Hsla {
    Hsla { a, ..hsla(c) }
}

fn origin_color(o: Origin) -> t::Rgb {
    match o {
        Origin::Default => t::MUTED,
        Origin::User => t::ACCENT,
        Origin::Project | Origin::Local => t::INFO,
        Origin::Flag => t::CYAN,
        Origin::Managed => t::WARN,
    }
}

fn badge(text: impl Into<SharedString>, c: t::Rgb) -> gpui::Div {
    div()
        .flex_none()
        .px(px(6.))
        .py(px(1.))
        .rounded(px(9.))
        .border_1()
        .border_color(alpha(c, 0.55))
        .text_size(px(10.))
        .text_color(hsla(c))
        .child(text.into())
}

fn small(text: impl Into<SharedString>, c: t::Rgb) -> gpui::Div {
    div()
        .text_size(px(11.))
        .line_height(px(16.5))
        .text_color(hsla(c))
        .child(text.into())
}

fn btn(id: impl Into<SharedString>, label: &str, primary: bool) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id.into())
        .flex_none()
        .px(px(10.))
        .py(px(5.))
        .rounded(px(6.))
        .border_1()
        .border_color(if primary {
            hsla(t::ACCENT)
        } else {
            hsla(t::BORDER)
        })
        .bg(if primary {
            alpha(t::ACCENT, 0.3)
        } else {
            alpha(t::TEXT_STRONG, 0.06)
        })
        .text_size(px(11.5))
        .text_color(hsla(t::TEXT_STRONG))
        .cursor_pointer()
        .hover(|d| d.border_color(hsla(t::ACCENT)))
        .child(label.to_string())
}

/// A question over the popup: title, content, buttons.
fn overlay(
    selector: &'static str,
    avail: f32,
    title: String,
    content: impl IntoElement,
    buttons: Vec<gpui::Stateful<gpui::Div>>,
) -> gpui::Div {
    div()
        .absolute()
        .inset_0()
        .occlude()
        .bg(alpha(t::BG, 0.6))
        .flex()
        .items_center()
        .justify_center()
        .px(px(16.))
        .child(
            div()
                .debug_selector(move || selector.to_string())
                .w(px(420_f32.min(avail - 32.)))
                .flex()
                .flex_col()
                .gap(px(10.))
                .p(px(18.))
                .rounded(px(12.))
                .border_1()
                .border_color(hsla(t::ACCENT))
                .bg(hsla(t::SURFACE))
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(hsla(t::TEXT_STRONG))
                        .child(title),
                )
                .child(content)
                .child(div().flex().justify_end().gap(px(8.)).children(buttons)),
        )
}

fn switch(on: bool, locked: bool) -> gpui::Div {
    div()
        .relative()
        .flex_none()
        .w(px(34.))
        .h(px(20.))
        .rounded(px(10.))
        .border_1()
        .border_color(if on { hsla(t::ACCENT) } else { hsla(t::BORDER) })
        .bg(if on {
            alpha(t::ACCENT, 0.7)
        } else {
            alpha(t::TEXT, 0.14)
        })
        .opacity(if locked { 0.5 } else { 1. })
        .child(
            div()
                .absolute()
                .top(px(2.))
                .left(px(if on { 16. } else { 2. }))
                .size(px(14.))
                .rounded_full()
                .bg(if on { hsla(t::BG) } else { alpha(t::TEXT, 0.8) }),
        )
}

pub struct SettingsView {
    model: Option<Model>,
    /// A loop is already polling the WSL check (one at a time, however often the view is focused).
    wsl_polling: bool,
    /// Same for the first list of the engine's providers (WSL mode).
    prov_polling: bool,
    /// Why there is no model (no home directory).
    err: Option<String>,
    search: Entity<InputState>,
    /// One input per number field and per list editor, by key.
    inputs: HashMap<String, Entity<InputState>>,
    /// The MCP editor.
    mcp: mcp_ui::McpUi,
    /// The editors of hooks, checks and notifications.
    editors: editors_ui::Editors,
    /// What the open question writes, and how far its box is scrolled.
    read: (String, ScrollHandle),
    /// Provider form: name, base URL, key reference; headers and models (one per line); the protocol; the provider
    /// being edited (`None`: a new one).
    prov_in: [Entity<InputState>; 3],
    prov_headers: Entity<TextareaState>,
    prov_models: Entity<TextareaState>,
    prov_protocol: Protocol,
    /// The name box of a header with a saved value.
    prov_header_name: Entity<InputState>,
    /// `auto`, `bearer` or `x-api-key`.
    prov_auth: &'static str,
    /// The model choices' inputs and error.
    models: models_ui::ModelsUi,
    prov_editing: Option<String>,
    prov_error: Option<String>,
    /// The click-through shown for the form (what the provider will be sent, and where), and the token the
    /// person accepted. Kept in memory only; a changed reference or host has another token and asks again.
    prov_confirm: Option<Confirm>,
    prov_accepted: Option<String>,
    /// A test waiting for the click that sends the credential: `(provider, what is sent)`; and the line of the
    /// test that ran.
    prov_test_pending: Option<(String, String, String)>,
    prov_sent: Option<(String, String)>,
    /// The masked key fields, the saved key of the edited provider and what is revealed or asked.
    keys: keys::Keys,
    notice: Option<String>,
    scroll: ScrollHandle,
    /// The section list's own scrolling.
    nav_scroll: ScrollHandle,
    /// The section shown (a search shows every section).
    tab: Nav,
    /// A removal that waits for an answer: the provider, and whether its saved key goes too.
    remove_ask: Option<(String, bool)>,
    /// A loop is already polling the doctor checks.
    doctor_polling: bool,
    /// Why "Restart session" cannot be used now (the shell says).
    restart_block: Option<String>,
    /// One slider per percentage field, by key.
    sliders: HashMap<String, Entity<SliderState>>,
    /// Width taken by chrome beside the view (the shell's rail).
    inset: f32,
    _subs: Vec<Subscription>,
}

impl EventEmitter<Close> for SettingsView {}
impl EventEmitter<Applied> for SettingsView {}
impl EventEmitter<Restart> for SettingsView {}

/// The tool buttons under a rule input: label and the tool name a rule gets.
const RULE_TOOLS: [(&str, &str); 5] = [
    ("Bash", "Bash"),
    ("Read", "Read"),
    ("Edit (writes too)", "Edit"),
    ("WebFetch", "WebFetch"),
    ("MCP server", "mcp__"),
];

/// `typed` (a pattern, or a rule of another tool) as a rule of `tool`.
fn rule_for(tool: &str, typed: &str) -> String {
    let typed = typed.trim();
    // only a rule of a known tool is unwrapped: `echo (a)` is a pattern, parentheses and all
    let pattern = ["Bash", "Read", "Edit", "Write", "WebFetch"]
        .iter()
        .find_map(|t| typed.strip_prefix(t)?.strip_prefix('(')?.strip_suffix(')'))
        .unwrap_or(typed);
    match tool {
        "mcp__" => {
            let name = pattern.trim_start_matches("mcp__").trim_end_matches("__*");
            format!("mcp__{name}__*")
        }
        "WebFetch" => format!("WebFetch(domain:{})", pattern.trim_start_matches("domain:")),
        _ => format!("{tool}({pattern})"),
    }
}

/// The line height of a question's box.
const READ_LINE: f32 = 18.;

const PROV_LABELS: [(&str, &str); 3] = [
    ("Name", "my-gateway"),
    ("Base URL", "https://llm.example.com/v1"),
    (
        "API key reference: environment variable name or file path",
        "SYNT_GATEWAY_KEY",
    ),
];
const PROV_HEADERS_HINT: &str = "X-Org: MY_ORG_ID";
const PROV_MODELS_HINT: &str = "model-id | Display name | 128k | 8k | low,high";

impl SettingsView {
    pub fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        cfg: Result<Cfg, String>,
        inset: f32,
    ) -> Self {
        let (mut model, err) = match cfg {
            Ok(c) => (Some(Model::open(c)), None),
            Err(e) => (None, Some(e)),
        };
        if let Some(m) = &mut model {
            m.start_doctor();
        }
        let mut subs = vec![];
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search settings"));
        subs.push(
            cx.subscribe_in(&search, window, |this, s, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    if let Some(m) = &mut this.model {
                        m.filter = s.read(cx).value().to_string();
                    }
                    cx.notify();
                }
            }),
        );
        let mut inputs = HashMap::new();
        let mut sliders = HashMap::new();
        if let Some(m) = &model {
            for f in &m.store.schema.fields {
                if let Kind::Percent { min, max } = f.kind {
                    let Control::Slider { value, .. } = m.row(f).control else {
                        continue;
                    };
                    let st = cx.new(|_| {
                        SliderState::new()
                            .min(min as f32)
                            .max(max as f32)
                            .step(1.)
                            .default_value(value as f32)
                    });
                    let key = f.key.clone();
                    subs.push(cx.subscribe_in(
                        &st,
                        window,
                        move |this, _, ev: &SliderEvent, window, cx| match ev {
                            // dragging shows the value at once; the file is written when the thumb is released
                            SliderEvent::Change(v) => this.preview(&key, v.end() as u64, cx),
                            SliderEvent::Release(v) => this.apply(
                                &key,
                                Change::Text((v.end().round() as u64).to_string()),
                                window,
                                cx,
                            ),
                        },
                    ));
                    sliders.insert(f.key.clone(), st);
                }
                if matches!(f.edit, synthesis_settings_ui::Edit::No(_))
                    || f.kind == Kind::List(ListItem::Approval)
                {
                    continue;
                }
                let (placeholder, number) = match f.kind {
                    Kind::Text if f.key.ends_with("model") => ("provider/model", true),
                    Kind::Int { .. } | Kind::Float { .. } => ("unset", true),
                    Kind::Program => ("/absolute/path/to/program, then Enter", true),
                    Kind::Text => ("default distro", true),
                    Kind::List(ListItem::Rule { .. }) => (
                        "Tool(pattern), for example Bash(npm run test:*), then Enter",
                        false,
                    ),
                    Kind::List(ListItem::Directory) => ("/absolute/folder, then Enter", false),
                    Kind::List(_) => ("add an item, Enter", false),
                    _ => continue,
                };
                let text = match m.row(f).control {
                    Control::Number { text, .. } => text,
                    _ => String::new(),
                };
                let st = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(placeholder)
                        .default_value(text)
                });
                let key = f.key.clone();
                subs.push(cx.subscribe_in(
                    &st,
                    window,
                    move |this, s, ev: &InputEvent, window, cx| {
                        let text = s.read(cx).value().to_string();
                        match ev {
                            InputEvent::PressEnter { .. } => {
                                this.commit(&key, number, text, window, cx)
                            }
                            // leaving a number field with an edit commits it; a list keeps the draft
                            InputEvent::Blur if number => {
                                this.commit(&key, number, text, window, cx)
                            }
                            _ => {}
                        }
                    },
                ));
                inputs.insert(f.key.clone(), st);
            }
        }
        let mcp = mcp_ui::McpUi::new(window, cx);
        let editors = editors_ui::Editors::new(window, cx);
        let prov_in =
            PROV_LABELS.map(|(_, ph)| cx.new(|cx| InputState::new(window, cx).placeholder(ph)));
        let area = |ph: &'static str, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| {
                TextareaState::new(window, cx)
                    .placeholder(ph)
                    .auto_grow(2, 6)
            })
        };
        let keys = keys::Keys::new(window, cx);
        // a revealed key does not stay on a window the person left; coming back reads the files
        // again (the person may have edited them)
        subs.push(cx.observe_window_activation(window, |this, window, cx| {
            if !window.is_window_active() {
                this.keys.hide();
                cx.notify();
            } else {
                this.reload_from_disk(window, cx);
            }
        }));
        let prov_header_name = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Header name, for example X-Gate-Key")
        });
        let models = models_ui::ModelsUi::new(model.as_ref(), window, cx);
        let prov_headers = area(PROV_HEADERS_HINT, window, cx);
        let prov_models = area(PROV_MODELS_HINT, window, cx);
        let mut view = SettingsView {
            model,
            err,
            search,
            inputs,
            mcp,
            editors,
            read: Default::default(),
            prov_in,
            prov_headers,
            prov_models,
            prov_protocol: Protocol::OpenAi,
            prov_header_name,
            prov_auth: "auto",
            models,
            prov_editing: None,
            prov_error: None,
            prov_confirm: None,
            prov_accepted: None,
            prov_test_pending: None,
            prov_sent: None,
            keys,
            notice: None,
            scroll: ScrollHandle::new(),
            nav_scroll: ScrollHandle::new(),
            tab: NAV[0],
            remove_ask: None,
            doctor_polling: false,
            restart_block: None,
            sliders,
            wsl_polling: false,
            prov_polling: false,
            inset,
            _subs: subs,
        };
        view.poll_doctor(cx);
        view.editors_seed(window, cx);
        view
    }

    /// The doctor checks run on their own thread: looks every 250 ms until they are in, then redraws.
    fn poll_doctor(&mut self, cx: &mut Context<Self>) {
        if self.doctor_polling || self.model.is_none() {
            return;
        }
        self.doctor_polling = true;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(250))
                    .await;
                let Ok(done) = this.update(cx, |v, cx| {
                    let done = v.model.as_mut().is_none_or(|m| m.poll_doctor());
                    if done {
                        v.doctor_polling = false;
                        cx.notify();
                    }
                    done
                }) else {
                    break;
                };
                if done {
                    break;
                }
            }
        })
        .detach();
    }

    /// Reads the files again and moves the fields whose saved value changed.
    pub(crate) fn reload_from_disk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = |m: &Model, key: &str| {
            m.store
                .schema
                .field(key)
                .and_then(|f| match m.row(f).control {
                    Control::Number { text, .. } => Some(text),
                    _ => None,
                })
        };
        let tui = self.tui_now();
        let Some(m) = &mut self.model else { return };
        let before: Vec<_> = self
            .inputs
            .keys()
            .map(|k| (k.clone(), text(m, k)))
            .collect();
        let notify = |m: &Model| format!("{:?}", m.store.layers(&["synt", "notify"]));
        let notified = notify(m);
        m.reload();
        let notified = notified != notify(m);
        for (key, old) in before {
            let new = text(m, &key);
            if new != old
                && let (Some(new), Some(input)) = (new, self.inputs.get(&key))
            {
                input.update(cx, |s, cx| s.set_value(new, window, cx));
            }
        }
        self.show_models(window, cx);
        if self.tui_now() != tui {
            self.show_persisted(window, cx);
        }
        self.poll_prov_list(cx);
        cx.notify();
        if notified {
            self.editors_seed(window, cx);
        }
    }

    /// Looks every 250 ms for the engine's provider list (WSL mode, first call) until it is in, then redraws.
    fn poll_prov_list(&mut self, cx: &mut Context<Self>) {
        if self.prov_polling || !self.model.as_ref().is_some_and(|m| m.prov_loading) {
            return;
        }
        self.prov_polling = true;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(250))
                    .await;
                let Ok(done) = this.update(cx, |v, cx| {
                    let done = v.model.as_mut().is_none_or(|m| m.poll_provider_list());
                    if done {
                        v.prov_polling = false;
                        cx.notify();
                    }
                    done
                }) else {
                    break;
                };
                if done {
                    break;
                }
            }
        })
        .detach();
    }

    pub fn model(&self) -> Option<&Model> {
        self.model.as_ref()
    }

    /// Puts the cursor in the search box (the shell does it when the view opens).
    pub fn focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(m) = &mut self.model {
            m.recheck_wsl();
        }
        self.poll_prov_list(cx);
        // the check runs on its own thread: look every 250 ms until it is in, then redraw
        if !self.wsl_polling && self.model.as_ref().is_some_and(|m| !m.wsl_idle()) {
            self.wsl_polling = true;
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(250))
                        .await;
                    let Ok(done) = this.update(cx, |v, cx| {
                        let done = v.model.as_mut().is_none_or(|m| m.poll_wsl());
                        if done {
                            v.wsl_polling = false;
                            cx.notify();
                        }
                        done
                    }) else {
                        break;
                    };
                    if done {
                        break;
                    }
                }
            })
            .detach();
        }
        self.search.update(cx, |s, cx| s.focus(window, cx));
    }

    /// `synt.tui` as the file holds it now (what the shell applies).
    fn tui_now(&self) -> synthesis_settings::UiSettings {
        self.model
            .as_ref()
            .map(|m| synthesis_settings::read_user_ui(&m.cfg.home, "tui").0)
            .unwrap_or_default()
    }

    /// The window and the sliders follow the file, not a preview.
    pub(crate) fn show_persisted(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.keys.hide();
        cx.notify();
        let t = self.tui_now();
        for sl in self.sliders.values() {
            let v = f32::from(t.opacity);
            sl.update(cx, |s, cx| s.set_value(v, window, cx));
        }
        cx.emit(Applied(t));
    }

    /// However Settings is left: nothing stays revealed or typed in a key field, and a drag that was
    /// never released does not stay on the window.
    pub(crate) fn leave(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.keys.wipe(window, cx);
        self.mcp.wipe(window, cx);
        self.editors.browser.wipe(window, cx);
        self.show_persisted(window, cx);
    }

    /// Closes the popup.
    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.leave(window, cx);
        cx.emit(Close);
    }

    /// The shell says whether a restart is possible (`None`) or why not.
    pub fn set_restart_block(&mut self, why: Option<String>, cx: &mut Context<Self>) {
        if self.restart_block != why {
            self.restart_block = why;
            cx.notify();
        }
    }

    /// The fresh session is live: the changes that waited for one are in force now.
    pub fn restarted(&mut self, cx: &mut Context<Self>) {
        if let Some(m) = &mut self.model {
            m.changed.clear();
        }
        self.restart_block = None;
        cx.notify();
    }

    /// A slider being dragged: the window follows, nothing is written yet.
    fn preview(&mut self, key: &str, v: u64, cx: &mut Context<Self>) {
        if key == "synt.tui.opacity" {
            let mut t = self.tui_now();
            t.opacity = v.clamp(u64::from(synthesis_settings::UI_OPACITY_MIN), 100) as u8;
            cx.emit(Applied(t));
            cx.notify();
        }
    }

    /// Esc: the open confirmation first, then the popup.
    fn escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.keys.consent.take().is_some()
            || self.keys.import_ask.take().is_some()
            || self.remove_ask.take().is_some()
            || self.mcp.ask.take().is_some()
        {
            cx.notify();
            return;
        }
        match self.model.as_mut().filter(|m| m.pending.is_some()) {
            Some(m) => m.cancel(),
            None => self.close(window, cx),
        }
        cx.notify();
    }

    fn commit(
        &mut self,
        key: &str,
        number: bool,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let c = if number {
            Change::Text(text.clone())
        } else {
            Change::Add(text.clone())
        };
        if number {
            // an untouched field that lost focus is not a write
            let same = self.model.as_ref().is_some_and(|m| {
                match m.row(m.store.schema.field(key).unwrap()).control {
                    Control::Number { text: cur, .. } => cur == text.trim(),
                    _ => false,
                }
            });
            if same {
                return;
            }
        }
        self.apply(key, c, window, cx);
    }

    pub(crate) fn apply(
        &mut self,
        key: &str,
        c: Change,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(m) = &mut self.model else { return };
        let is_add = matches!(c, Change::Add(_));
        let out = m.change(key, c);
        self.after(key, out, is_add, window, cx);
    }

    fn reset(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(m) = &mut self.model else { return };
        let out = m.reset(key);
        self.after(key, out, false, window, cx);
    }

    /// The typed text follows the saved value; a refused number keeps what was typed next to its error.
    fn after(
        &mut self,
        key: &str,
        out: Outcome,
        was_add: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.notice = None;
        // a refused or failed write puts the window back to what the file holds (a slider drag had previewed)
        if out != Outcome::Saved && key.starts_with("synt.tui.") {
            self.show_persisted(window, cx);
        }
        if out == Outcome::Saved {
            if key.starts_with("synt.tui.") {
                self.show_persisted(window, cx);
            }
            let text =
                self.model
                    .as_ref()
                    .and_then(|m| match m.row(m.store.schema.field(key)?).control {
                        Control::Number { text, .. } => Some(text),
                        _ => None,
                    });
            if let Some(inp) = self.inputs.get(key) {
                if was_add {
                    inp.update(cx, |s, cx| s.set_value("", window, cx));
                } else if let Some(text) = text {
                    inp.update(cx, |s, cx| s.set_value(text, window, cx));
                }
            }
        }
        cx.notify();
    }

    /// Lines of the open question's box that were never on screen (before the first layout: all).
    fn unread(&self) -> usize {
        let h = &self.read.1;
        if h.bounds().size.height <= px(0.) {
            return self.read.0.lines().count().max(1);
        }
        let left = f32::from(h.max_offset().y + h.offset().y);
        if left > 1. {
            (left / READ_LINE).ceil() as usize
        } else {
            0
        }
    }

    /// What a question writes, in full, in a box that scrolls.
    fn read_box(&self, id: &'static str, text: &str, max_h: f32) -> gpui::Div {
        let more = self.unread();
        div()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(
                div()
                    .id(id)
                    .debug_selector(move || id.to_string())
                    .max_h(px(max_h))
                    .overflow_y_scroll()
                    .track_scroll(&self.read.1)
                    .p(px(8.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(hsla(t::BORDER))
                    .text_size(px(12.))
                    .line_height(px(READ_LINE))
                    .text_color(hsla(t::TEXT_STRONG))
                    .child(text.to_string()),
            )
            .children((more > 0).then(|| {
                small(
                    format!(
                        "{more} more line{}: scroll to the end to continue.",
                        if more == 1 { "" } else { "s" }
                    ),
                    t::WARN,
                )
                .debug_selector(|| "read-more".to_string())
            }))
    }

    /// A new question starts at its top, with a scroll position of its own.
    fn track_question(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // the reason is part of it: a question asked again for another reason is read again
        let text = self
            .model
            .as_ref()
            .and_then(|m| {
                let p = m.pending.as_ref()?;
                Some(format!("{}\n{}", p.reason, p.detail.as_ref()?))
            })
            .or_else(|| {
                self.mcp
                    .ask
                    .as_ref()
                    .map(|a| format!("{}\n{}", a.reason, a.preview))
            })
            .unwrap_or_default();
        if text != self.read.0 {
            self.read = (text, ScrollHandle::new());
            // whether it fits is known after the layout: draw once more then
            cx.on_next_frame(window, |_, _, cx| cx.notify());
        }
    }

    fn confirm(&mut self, yes: bool, window: &mut Window, cx: &mut Context<Self>) {
        let unread = self.unread() > 0;
        let Some(m) = &mut self.model else { return };
        // a definition is agreed to only after its end was on screen
        if yes && unread && m.pending.as_ref().is_some_and(|p| p.detail.is_some()) {
            cx.notify();
            return;
        }
        let key = m.pending.as_ref().map(|p| p.key.clone());
        let editor = m.pending.as_ref().and_then(|p| match &p.action {
            model::Action::Compound(c) => Some((**c).clone()),
            _ => None,
        });
        // a confirmed addition empties its input, like one that needs no question
        let added = m.pending.as_ref().is_some_and(|p| {
            matches!(
                &p.action,
                model::Action::List(synthesis_settings_ui::ListEdit::Add(_))
            )
        });
        // a pasted login value goes to the key store first (off this thread)
        if yes && editor.as_ref().is_some_and(|c| c.saved_binding().is_some()) {
            if let Some(c) = editor {
                self.login_store(c, window, cx);
            }
            return;
        }
        if !yes {
            m.cancel();
        } else if let Some(key) = key {
            let out = m.confirm();
            if key == model::PRICING && out == Outcome::Saved {
                self.price_saved(window, cx);
            }
            self.after(&key, out.clone(), added, window, cx);
            if let (Some(c), Outcome::Saved) = (editor, out) {
                self.compound_saved(&c, window, cx);
            }
            return;
        }
        cx.notify();
    }

    /// Empties the provider form (a new provider again).
    fn prov_clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.prov_editing = None;
        self.prov_error = None;
        self.prov_confirm = None;
        self.prov_accepted = None;
        self.keys.reset_custom(window, cx);
        self.prov_auth = "auto";
        self.prov_header_name
            .update(cx, |s, cx| s.set_value("", window, cx));
        for i in &self.prov_in {
            i.update(cx, |s, cx| s.set_value("", window, cx));
        }
        for a in [&self.prov_headers, &self.prov_models] {
            a.update(cx, |s, cx| s.set_value("", window, cx));
        }
        cx.notify();
    }

    fn prov_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save_custom(keys::After::default(), window, cx);
    }

    /// Saves the custom provider form; a pasted key goes to the key store first.
    fn save_custom(&mut self, after: keys::After, window: &mut Window, cx: &mut Context<Self>) {
        let v = |i: usize, cx: &mut Context<Self>| self.prov_in[i].read(cx).value().to_string();
        let editing = self.prov_editing.clone();
        let draft = ProviderDraft {
            id: editing.clone().unwrap_or_else(|| v(0, cx)),
            protocol: self.prov_protocol,
            base_url: v(1, cx),
            api_key: v(2, cx),
            headers: self.prov_headers.read(cx).value().to_string(),
            models: self.prov_models.read(cx).value().to_string(),
            confirmed: String::new(),
            auth_header: self.prov_auth.into(),
        };
        let typed = self.keys.typed(keys::Slot::Custom, cx);
        let header = self.prov_header_name.read(cx).value().trim().to_string();
        let header_value = self.keys.typed(keys::Slot::Header, cx);
        let mut draft = draft;
        let id = draft.id.trim().to_string();
        if typed.is_some() {
            draft.api_key = reference(&api_key_name(&id));
        } else if draft.api_key.trim().is_empty()
            && let Some(saved) = &self.keys.saved
        {
            // kept as it is: refused by the engine when the address or protocol changed
            draft.api_key = reference(saved);
        }
        let refused = match (&typed, &header_value, header.is_empty()) {
            (Some(_), Some(_), _) => Some(
                "Save one pasted secret at a time: save the key first, then edit the provider to add the header.",
            ),
            (_, Some(_), true) => Some("header: name the header of the pasted value."),
            (_, None, false) => Some("header: paste the value of the header, or empty its name."),
            _ => None,
        };
        if let Some(why) = refused {
            self.prov_error = Some(why.into());
            cx.notify();
            return;
        }
        // the saved header values are kept; a pasted one replaces the line of its name
        let mut headers = self.keys.saved_headers.clone();
        if header_value.is_some() {
            headers.retain(|h| !h.eq_ignore_ascii_case(&header));
            draft.headers = draft
                .headers
                .lines()
                .filter(|l| {
                    !l.split_once(':')
                        .is_some_and(|(h, _)| h.trim().eq_ignore_ascii_case(&header))
                })
                .collect::<Vec<_>>()
                .join("\n");
            headers.push(header.clone());
        }
        for h in headers {
            draft.headers = format!(
                "{}\n{h}: {}",
                draft.headers,
                reference(&header_name(&id, &h))
            );
        }
        let pasted = match (typed, header_value) {
            (Some(value), _) => Some((keys::Slot::Custom, api_key_name(&id), value)),
            (None, Some(value)) => Some((keys::Slot::Header, header_name(&id, &header), value)),
            (None, None) => None,
        };
        let Some(m) = &mut self.model else { return };
        // a reference that is not a SYNT_* variable (or any file) is sent to the host: ask first, again
        // whenever the reference or the host differs from what was accepted
        match m.provider_confirmation(&draft) {
            Err(e) => {
                self.prov_error = Some(e);
                self.prov_confirm = None;
                cx.notify();
                return;
            }
            Ok(Some(c)) if self.prov_accepted.as_deref() != Some(c.token.as_str()) => {
                self.prov_error = None;
                self.prov_confirm = Some(c);
                self.keys.after_confirm = after;
                cx.notify();
                return;
            }
            Ok(Some(c)) => draft.confirmed = c.token,
            Ok(None) => {}
        }
        let editing = editing.is_some();
        match pasted {
            Some((slot, name, value)) => self.store_key(
                keys::Save {
                    slot,
                    draft,
                    editing,
                    name,
                    value,
                    after,
                },
                false,
                window,
                cx,
            ),
            None => self.write_provider(keys::Slot::Custom, &draft, editing, after, window, cx),
        }
    }

    /// Writes the provider to `synt.json` (its key, if any, is already stored).
    fn write_provider(
        &mut self,
        slot: keys::Slot,
        draft: &ProviderDraft,
        editing: bool,
        after: keys::After,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(m) = &mut self.model else { return };
        match m.save_provider(draft, editing) {
            Ok(()) => {
                let id = draft.id.trim().to_string();
                self.notice = Some(format!(
                    "Saved provider {id}. Its models are in the model picker of new sessions (TUI and Agent tabs); a session that is open keeps what it loaded."
                ));
                match slot {
                    keys::Slot::Custom | keys::Slot::Header => self.prov_clear(window, cx),
                    keys::Slot::Builtin(i) => self.keys.reset_builtin(i, window, cx),
                }
                if after.test {
                    self.prov_test(&id, cx);
                }
            }
            Err(e) => self.keys.fail(slot, e, &mut self.prov_error),
        }
        cx.notify();
    }

    /// "Confirm and save": the person read what is sent and where.
    fn prov_accept(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.prov_accepted = self.prov_confirm.take().map(|c| c.token);
        let after = std::mem::take(&mut self.keys.after_confirm);
        self.save_custom(after, window, cx);
    }

    fn prov_edit(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(m) = &self.model else { return };
        match m.provider_draft(id) {
            Ok(d) => {
                self.prov_editing = Some(id.into());
                self.prov_error = None;
                self.prov_confirm = None;
                self.prov_accepted = None;
                self.prov_protocol = d.protocol;
                self.keys.reset_custom(window, cx);
                // a saved key is not text of the reference field: the card shows it masked
                let saved = (d.api_key == reference(&api_key_name(id))).then(|| api_key_name(id));
                let reference_text = if saved.is_some() {
                    ""
                } else {
                    d.api_key.as_str()
                };
                self.keys.use_ref = !reference_text.is_empty();
                self.keys.saved = saved;
                self.prov_auth = match d.auth_header.as_str() {
                    "bearer" => "bearer",
                    "x-api-key" => "x-api-key",
                    _ => "auto",
                };
                // header lines that hold a saved value are rows, not text
                let mut saved_headers = vec![];
                let headers: Vec<&str> = d
                    .headers
                    .lines()
                    .filter(|l| match l.split_once(':') {
                        Some((h, v)) if v.trim() == reference(&header_name(id, h.trim())) => {
                            saved_headers.push(h.trim().to_string());
                            false
                        }
                        _ => true,
                    })
                    .collect();
                self.keys.saved_headers = saved_headers;
                self.prov_header_name
                    .update(cx, |s, cx| s.set_value("", window, cx));
                let headers = headers.join("\n");
                for (i, text) in [d.id.as_str(), &d.base_url, reference_text]
                    .into_iter()
                    .enumerate()
                {
                    self.prov_in[i].update(cx, |s, cx| s.set_value(text, window, cx));
                }
                self.prov_headers
                    .update(cx, |s, cx| s.set_value(headers, window, cx));
                self.prov_models
                    .update(cx, |s, cx| s.set_value(d.models.as_str(), window, cx));
            }
            Err(e) => self.prov_error = Some(e),
        }
        cx.notify();
    }

    /// Remove: asks first when the provider has saved values of its own.
    fn prov_remove(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(m) = &self.model else { return };
        let saved = !m.providers_in_wsl() && m.has_saved_values(id);
        if saved {
            self.remove_ask = Some((id.into(), true));
            cx.notify();
        } else {
            self.prov_remove_now(id, true, window, cx);
        }
    }

    fn prov_remove_now(
        &mut self,
        id: &str,
        delete_keys: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(m) = &mut self.model else { return };
        match m.remove_provider(id, delete_keys) {
            Ok(()) => {
                self.notice = Some(format!("Removed provider {id}."));
                if self.prov_editing.as_deref() == Some(id) {
                    self.prov_clear(window, cx);
                }
            }
            Err(e) => self.prov_error = Some(e),
        }
        cx.notify();
    }

    /// Asked before a provider with saved values is removed.
    fn remove_dialog(&self, avail: f32, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (id, delete) = self.remove_ask.clone()?;
        let gone = id.clone();
        Some(
            overlay(
                "remove-ask",
                avail,
                format!("Remove provider {id}?"),
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(
                        div()
                            .id("remove-keys")
                            .debug_selector(|| "remove-keys".to_string())
                            .tab_index(0)
                            .focus_visible(ring)
                            .rounded(px(10.))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                if let Some((_, d)) = &mut this.remove_ask {
                                    *d = !*d;
                                    cx.notify();
                                }
                            }))
                            .child(switch(delete, false)),
                    )
                    .child(small("Also delete its saved key", t::TEXT)),
                vec![
                    btn("remove-no", "Cancel", false).on_click(cx.listener(
                        |this, _: &ClickEvent, _, cx| {
                            this.remove_ask = None;
                            cx.notify();
                        },
                    )),
                    btn("remove-yes", "Remove", true)
                        .debug_selector(|| "remove-yes".to_string())
                        .on_click(cx.listener(move |this, _: &ClickEvent, w, cx| {
                            if let Some((_, delete)) = this.remove_ask.take() {
                                this.prov_remove_now(&gone, delete, w, cx);
                            }
                        })),
                ],
            )
            .into_any_element(),
        )
    }

    /// Test connection: shows what is sent and where; anything but a `SYNT_*` variable waits for a click.
    fn prov_test(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(m) = &mut self.model else { return };
        self.prov_test_pending = None;
        match m.provider_preflight(id) {
            Err(e) => m.prov_result = Some((id.into(), format!("Not sent: {e}"))),
            Ok(p) if p.needs_click => self.prov_test_pending = Some((id.into(), p.text, p.hash)),
            Ok(p) => {
                self.prov_sent = Some((id.into(), p.text));
                return self.prov_test_go(id, None, cx);
            }
        }
        cx.notify();
    }

    /// Sends the test; `approved` is the hash of the pre-flight the person saw when they pressed Send.
    fn prov_test_go(&mut self, id: &str, approved: Option<String>, cx: &mut Context<Self>) {
        if let Some((pid, text, _)) = self.prov_test_pending.take() {
            self.prov_sent = Some((pid, text));
        }
        let Some(m) = &mut self.model else { return };
        m.start_provider_test(id, approved.as_deref());
        cx.notify();
        if m.prov_testing.is_none() {
            return;
        }
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(250))
                    .await;
                let Ok(done) = this.update(cx, |v, cx| {
                    let done = v.model.as_mut().is_none_or(|m| m.poll_provider_test());
                    if done {
                        cx.notify();
                    }
                    done
                }) else {
                    break;
                };
                if done {
                    break;
                }
            }
        })
        .detach();
    }

    fn trust_revoke(&mut self, root: &str, cx: &mut Context<Self>) {
        let Some(m) = &mut self.model else { return };
        self.notice = Some(match m.revoke_trust(root) {
            Ok(()) => format!("Revoked trust of {root}. It takes effect at the next engine start."),
            Err(e) => format!("Could not revoke: {e}"),
        });
        cx.notify();
    }

    // ---- painting

    /// One row of a card: label, description and a compact status line on the left; the control, right-aligned
    /// in a column of fixed width, and the reset button on the right. A list editor goes under the row.
    fn field_row(&self, r: &Row, cw: f32, first: bool, cx: &mut Context<Self>) -> AnyElement {
        let key = r.key.clone();
        let locked = r.locked.is_some();
        let sel = SharedString::from(format!("row-{key}"));
        let mut below: Vec<AnyElement> = vec![];
        let mut ctl = div()
            .flex()
            .flex_1()
            .min_w(px(0.))
            .items_center()
            .justify_end()
            .gap(px(8.));
        match &r.control {
            Control::Switch(on) => {
                let (on, k) = (*on, key.clone());
                let k2 = k.clone();
                let mut s = div()
                    .id(SharedString::from(format!("sw-{key}")))
                    .debug_selector({
                        let k = key.clone();
                        move || format!("ctl-{k}")
                    })
                    .rounded(px(10.))
                    .child(switch(on, locked));
                if !locked {
                    s = s
                        .tab_index(0)
                        .focus_visible(ring)
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _: &ClickEvent, w, cx| {
                            this.apply(&k, Change::Bool(!on), w, cx)
                        }))
                        .on_key_down(cx.listener(move |this, ev: &gpui::KeyDownEvent, w, cx| {
                            if activates(ev) {
                                this.apply(&k2, Change::Bool(!on), w, cx);
                                cx.stop_propagation();
                            }
                        }));
                }
                ctl = ctl.child(s);
            }
            Control::Choice { opts, .. } | Control::Multi { opts, .. } => {
                let mut seg = div()
                    .debug_selector({
                        let k = key.clone();
                        move || format!("ctl-{k}")
                    })
                    .flex()
                    .flex_wrap()
                    .justify_end()
                    .gap(px(2.))
                    .p(px(3.))
                    .rounded(px(9.))
                    .bg(alpha(t::TEXT, 0.07));
                for &o in *opts {
                    let on = match &r.control {
                        Control::Choice { cur, .. } => o == cur,
                        Control::Multi { on, .. } => on.iter().any(|x| x == o),
                        _ => false,
                    };
                    let (k, v) = (key.clone(), o.to_string());
                    let (k2, v2) = (k.clone(), v.clone());
                    let mut b = div()
                        .id(SharedString::from(format!("opt-{key}-{o}")))
                        .px(px(9.))
                        .py(px(4.))
                        .rounded(px(7.))
                        .text_size(px(11.5))
                        .text_color(if on {
                            hsla(t::TEXT_STRONG)
                        } else {
                            hsla(t::MUTED)
                        })
                        .when(on, |d| d.bg(alpha(t::ACCENT, 0.24)))
                        .opacity(if locked { 0.5 } else { 1. })
                        .child(o.to_string());
                    if !locked {
                        b = b
                            .tab_index(0)
                            .focus_visible(ring)
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _: &ClickEvent, w, cx| {
                                this.apply(&k, Change::Choice(v.clone()), w, cx)
                            }))
                            .on_key_down(cx.listener(
                                move |this, ev: &gpui::KeyDownEvent, w, cx| {
                                    if activates(ev) {
                                        this.apply(&k2, Change::Choice(v2.clone()), w, cx);
                                        cx.stop_propagation();
                                    }
                                },
                            ));
                    }
                    seg = seg.child(b);
                }
                ctl = ctl.child(seg);
            }
            // a model name needs the width of the row
            Control::Number { .. } if key == "autoMode.model" => {
                if let Some(inp) = self.inputs.get(&key) {
                    let sel = format!("ctl-{key}");
                    below.push(
                        div()
                            .debug_selector(move || sel.clone())
                            .child(Input::new(inp).disabled(locked))
                            .into_any_element(),
                    );
                }
            }
            Control::Number { range, .. } => {
                if let Some(inp) = self.inputs.get(&key) {
                    // a path or a model name needs the room of its range text to be read
                    let wide = matches!(range.as_str(), "name" | "absolute path");
                    let w = if wide {
                        (cw - RESET_W - 8.).max(NUMBER_W)
                    } else {
                        NUMBER_W
                    };
                    ctl = ctl
                        .children((!wide).then(|| small(range.clone(), t::MUTED)))
                        .child(
                            div()
                                .debug_selector({
                                    let k = key.clone();
                                    move || format!("ctl-{k}")
                                })
                                .w(px(w))
                                .flex_none()
                                .child(Input::new(inp).disabled(locked)),
                        );
                }
            }
            Control::List(items) => {
                let mut chips = div().flex().flex_wrap().gap(px(5.));
                for (i, it) in items.iter().enumerate() {
                    let k = key.clone();
                    let mut chip = div()
                        .id(SharedString::from(format!("chip-{key}-{i}")))
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .px(px(8.))
                        .py(px(2.))
                        .rounded(px(6.))
                        .border_1()
                        .border_color(hsla(t::BORDER))
                        .text_size(px(11.5))
                        .text_color(hsla(t::TEXT_STRONG))
                        .child(synthesis_harness::sanitize_for_display(it));
                    if !locked {
                        chip = chip.child(
                            div()
                                .id(SharedString::from(format!("rm-{key}-{i}")))
                                .tab_index(0)
                                .focus_visible(ring)
                                .cursor_pointer()
                                .text_color(hsla(t::MUTED))
                                .hover(|d| d.text_color(hsla(t::ERROR)))
                                .on_click(cx.listener(move |this, _: &ClickEvent, w, cx| {
                                    this.apply(&k, Change::Remove(i), w, cx)
                                }))
                                .child("\u{d7}"),
                        );
                    }
                    chips = chips.child(chip);
                }
                if items.is_empty() {
                    chips = chips.child(small(r.empty, t::MUTED));
                }
                below.push(chips.into_any_element());
                for (i, (origin, it)) in r.others.iter().enumerate() {
                    let sel = format!("other-{key}-{i}");
                    below.push(
                        small(format!("{it}  (from {origin}, not edited here)"), t::MUTED)
                            .debug_selector(move || sel.clone())
                            .into_any_element(),
                    );
                }
                if let (Some(inp), false) = (self.inputs.get(&key), locked) {
                    below.push(Input::new(inp).into_any_element());
                    below.extend(self.list_helpers(&key, cx));
                }
            }
            Control::Slider { value, .. } => {
                if let Some(sl) = self.sliders.get(&key) {
                    let now = sl.read(cx).value().end().round() as u64;
                    ctl = ctl.child(
                        div()
                            .debug_selector({
                                let k = key.clone();
                                move || format!("ctl-{k}")
                            })
                            .flex_1()
                            .min_w(px(60.))
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                div().flex_1().min_w(px(40.)).child(
                                    Slider::new(sl)
                                        .horizontal()
                                        .disabled(locked)
                                        .accessibility_label(r.label.clone()),
                                ),
                            )
                            .child(
                                div()
                                    .w(px(40.))
                                    .flex_none()
                                    .flex()
                                    .justify_end()
                                    .child(small(format!("{now} %"), t::TEXT_STRONG)),
                            ),
                    );
                } else {
                    ctl = ctl.child(small(format!("{value} %"), t::MUTED));
                }
            }
            Control::Static(v) => {
                ctl = ctl.child(
                    div()
                        .debug_selector({
                            let k = key.clone();
                            move || format!("ctl-{k}")
                        })
                        .text_size(px(11.5))
                        .text_color(hsla(t::MUTED))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(v.clone()),
                );
            }
        }
        // the reset button: only on a row that was changed; the slot is always there so controls line up
        let reset = div()
            .w(px(RESET_W))
            .flex_none()
            .flex()
            .justify_center()
            .when(r.resettable, |d| {
                let k = key.clone();
                d.child(
                    div()
                        .id(SharedString::from(format!("reset-{key}")))
                        .debug_selector({
                            let k = key.clone();
                            move || format!("reset-{k}")
                        })
                        .tab_index(0)
                        .focus_visible(ring)
                        .p(px(4.))
                        .rounded(px(5.))
                        .cursor_pointer()
                        .text_color(hsla(t::MUTED))
                        .hover(|d| d.text_color(hsla(t::ACCENT)).bg(alpha(t::TEXT, 0.08)))
                        .tooltip({
                            let d = r.default.clone();
                            move |_, cx| -> gpui::AnyView {
                                cx.new(|_| crate::ui::Tip(format!("Reset to default ({d})")))
                                    .into()
                            }
                        })
                        .on_click(cx.listener({
                            let k = k.clone();
                            move |this, _: &ClickEvent, w, cx| this.reset(&k, w, cx)
                        }))
                        .on_key_down(cx.listener(move |this, ev: &gpui::KeyDownEvent, w, cx| {
                            if activates(ev) {
                                this.reset(&k, w, cx);
                                cx.stop_propagation();
                            }
                        }))
                        .child(crate::widgets::chrome::icon("undo-2", 12., hsla(t::MUTED))),
                )
            });
        // the status line: one badge at most, the default, where the value is set
        let mut status = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(8.))
            .mt(px(3.));
        if r.terminal_only {
            status = status.child(badge("terminal only", t::MUTED));
        } else if r.changed {
            status = status.child(badge("restart needed", t::WARN));
        } else if r.resettable {
            status = status.child(badge("modified", t::ACCENT));
        }
        if !matches!(r.control, Control::Static(_)) {
            status = status.child(small(format!("default: {}", r.default), t::MUTED));
        }
        if r.origin != Origin::Default {
            status = status.child(small(
                format!("set in {}", model::origin_label(r.origin)),
                origin_color(r.origin),
            ));
        }
        if r.confirm {
            status = status.child(small("asks before changing", t::MUTED));
        }
        let mut left = div().flex_1().min_w(px(0.)).flex().flex_col().child(
            div()
                .text_size(px(13.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(hsla(t::TEXT_STRONG))
                .child(r.label.clone()),
        );
        if !r.help.is_empty() {
            left = left.child(small(r.help.clone(), t::MUTED).mt(px(2.)));
        }
        left = left.child(status);
        if let Some(why) = &r.locked {
            left = left.child(small(format!("Locked: {why}"), t::WARN).mt(px(2.)));
        }
        for x in &r.refused {
            left = left.child(small(x.clone(), t::MUTED));
        }
        if let Some(e) = &r.error {
            left = left.child(small(e.clone(), t::ERROR).mt(px(3.)));
        }
        let mut col = div()
            .debug_selector(move || sel.to_string())
            .relative()
            .flex()
            .flex_col()
            .px(px(14.))
            .py(px(10.))
            .min_h(px(ROW_MIN_H))
            // the hairline between rows, and a quiet accent on the left edge of a changed row
            .when(!first, |d| {
                d.child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .h(px(1.))
                        .bg(alpha(t::TEXT, 0.08)),
                )
            })
            .when(r.resettable, |d| {
                d.child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left_0()
                        .w(px(2.))
                        .bg(alpha(t::ACCENT, 0.8)),
                )
            })
            .child(
                div().flex().items_center().gap(px(16.)).child(left).child(
                    div()
                        .w(px(cw))
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .child(ctl)
                        .child(reset),
                ),
            );
        for b in below {
            col = col.child(div().mt(px(8.)).child(b));
        }
        col.into_any_element()
    }

    /// Under a rule input: the common tools, which wrap what is typed as `Tool(pattern)`. Under the
    /// folder input: the system's folder picker.
    fn list_helpers(&self, key: &str, cx: &mut Context<Self>) -> Option<AnyElement> {
        let kind = self.model.as_ref()?.store.schema.field(key)?.kind;
        let helper = |id: String, label: &str| {
            let selector = id.clone();
            btn(id, label, false)
                .debug_selector(move || selector.clone())
                .tab_index(0)
                .focus_visible(ring)
        };
        let mut row = div().flex().flex_wrap().gap(px(6.));
        match kind {
            Kind::List(ListItem::Rule { .. }) => {
                for (i, (label, tool)) in RULE_TOOLS.into_iter().enumerate() {
                    let k = key.to_string();
                    row = row.child(helper(format!("tool-{key}-{i}"), label).on_click(
                        cx.listener(move |this, _: &ClickEvent, w, cx| {
                            let Some(inp) = this.inputs.get(&k) else {
                                return;
                            };
                            let typed = inp.read(cx).value().to_string();
                            let text = rule_for(tool, &typed);
                            inp.update(cx, |s, cx| {
                                s.set_value(text, w, cx);
                                s.focus(w, cx);
                            });
                        }),
                    ));
                }
            }
            Kind::List(ListItem::Directory) => {
                let k = key.to_string();
                row = row.child(
                    helper(format!("folder-{key}"), "Choose folder...").on_click(cx.listener(
                        move |this, _: &ClickEvent, w, cx| this.choose_folder(&k, w, cx),
                    )),
                );
            }
            _ => return None,
        }
        Some(row.into_any_element())
    }

    /// The system's folder picker; the chosen folder asks like a typed one.
    fn choose_folder(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: None,
        });
        let key = key.to_string();
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(path) = paths.first().and_then(|p| p.to_str()).map(String::from) else {
                return;
            };
            this.update_in(cx, |v, w, cx| v.apply(&key, Change::Add(path), w, cx))
                .ok();
        })
        .detach();
    }

    /// A section heading: small caps and a hairline.
    fn heading(&self, text: &str, first: bool) -> AnyElement {
        div()
            .mt(px(if first { 0. } else { 20. }))
            .mb(px(8.))
            .pb(px(6.))
            .border_b_1()
            .border_color(alpha(t::TEXT, 0.10))
            .child(
                div()
                    .text_size(px(10.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(hsla(t::MUTED))
                    .child(text.to_uppercase()),
            )
            .into_any_element()
    }

    /// The editors and read-only lists of a section, under its rows.
    fn info_block(
        &self,
        n: Nav,
        m: &Model,
        cx: &mut Context<Self>,
    ) -> Vec<(&'static str, Vec<AnyElement>)> {
        let note = |s: Section| {
            s.note()
                .map(|n| small(n, t::MUTED).my(px(4.)).into_any_element())
        };
        match n {
            Nav::Models => {
                let mut blocks = vec![("Providers", self.providers_block(m, cx))];
                blocks.extend(self.models_blocks(m, cx));
                blocks
            }
            Nav::Mcp => self.mcp_blocks(m, cx),
            Nav::Hooks => Self::wsl_note(m)
                .into_iter()
                .chain([("Hooks of each event", self.hooks_block(m, cx))])
                .collect(),
            Nav::Execution => vec![("Required checks", self.checks_block(m, cx))],
            Nav::Sandbox => Self::wsl_note(m)
                .into_iter()
                .chain([("Command environment (env)", self.env_block(m, cx))])
                .collect(),
            Nav::Browser => Self::wsl_note(m)
                .into_iter()
                .chain([
                    ("Saved logins", self.logins_block(m, cx)),
                    ("Profiles and pre-approvals", self.profiles_block(m, cx)),
                ])
                .collect(),
            Nav::Notifications => Self::wsl_note(m)
                .into_iter()
                .chain([("Notification command", self.notify_block(m, cx))])
                .collect(),
            Nav::Permissions => {
                // the rows above write this computer's file, which an engine in WSL does not read
                let wsl = m.providers_in_wsl().then(|| {
                    (
                        "WSL",
                        vec![
                            small(
                                "The engine runs in WSL and reads the settings.json inside WSL: the rules and auto mode set here do not apply to its sessions.",
                                t::WARN,
                            )
                            .into_any_element(),
                        ],
                    )
                });
                wsl.into_iter()
                    .chain(note(Section::Guards).map(|n| ("Sandbox and network", vec![n])))
                    .collect()
            }
            Nav::Instructions => vec![
                (
                    "Instruction files (AGENTS.md)",
                    self.instructions_block(m, cx),
                ),
                ("Skills", self.skills_block(m, cx)),
                (
                    "Sub-agents and prompt",
                    [Section::SubAgents, Section::UserPrompt]
                        .into_iter()
                        .filter_map(note)
                        .collect(),
                ),
            ],
            Nav::Advanced => vec![
                (
                    "Not used",
                    vec![
                        small(
                            "claude.readUserConfig in synt.json is accepted but does nothing: Synthesis reads no settings of other tools, so there is no switch.",
                            t::MUTED,
                        )
                        .into_any_element(),
                    ],
                ),
                ("Files", self.files_block(m, cx)),
                ("Doctor", self.doctor_block(m, cx)),
            ],
            _ => vec![],
        }
    }

    fn instructions_block(&self, m: &Model, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out: Vec<AnyElement> = vec![];
        for (i, (p, there)) in m.agents_md.iter().enumerate() {
            let mut row = div()
                .flex()
                .items_center()
                .gap(px(8.))
                .py(px(3.))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .text_size(px(11.))
                        .text_color(hsla(t::MUTED))
                        .child(p.display().to_string()),
                )
                .child(badge(
                    if *there { "found" } else { "missing" },
                    if *there { t::SUCCESS } else { t::MUTED },
                ));
            if *there {
                let (open, show) = (p.clone(), p.clone());
                if model::openable(p) {
                    row = row.child(
                        btn(format!("agents-open-{i}"), "Open", false)
                            .debug_selector(move || format!("agents-open-{i}"))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.open_file(&open, cx)
                            })),
                    );
                }
                row = row.child(
                    btn(format!("agents-reveal-{i}"), "Reveal", false)
                        .debug_selector(move || format!("agents-reveal-{i}"))
                        .on_click(
                            cx.listener(move |_, _: &ClickEvent, _, cx| cx.reveal_path(&show)),
                        ),
                );
            }
            out.push(row.into_any_element());
        }
        out
    }

    fn skills_block(&self, m: &Model, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out: Vec<AnyElement> = vec![];
        if let Some(n) = Section::Skills.note() {
            out.push(small(n, t::MUTED).my(px(4.)).into_any_element());
        }
        for (n, d, src) in &m.skills {
            out.push(
                div()
                    .flex()
                    .flex_col()
                    .py(px(3.))
                    .child(
                        div()
                            .flex()
                            .gap(px(8.))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(hsla(t::TEXT))
                                    .child(n.clone()),
                            )
                            .child(badge(src.clone(), t::MUTED)),
                    )
                    .child(small(d.chars().take(140).collect::<String>(), t::MUTED))
                    .into_any_element(),
            );
        }
        let dir = m.cfg.home.join("skills");
        if dir.is_dir() {
            out.push(
                div()
                    .flex()
                    .child(
                        btn("skills-reveal", "Reveal the skills folder", false).on_click(
                            cx.listener(move |_, _: &ClickEvent, _, cx| cx.reveal_path(&dir)),
                        ),
                    )
                    .into_any_element(),
            );
        }
        out
    }

    /// Opens a file in the person's editor, checked again at the click (it may have been replaced
    /// since the row was drawn); anything else is only revealed.
    fn open_file(&mut self, path: &std::path::Path, cx: &mut Context<Self>) {
        if model::openable(path) {
            cx.open_with_system(path);
        } else {
            cx.reveal_path(path);
            self.notice = Some(
                "Not opened: it is a link, executable or not a plain file. It is shown in the file manager instead.".into(),
            );
        }
        cx.notify();
    }

    /// The optional way out to the files themselves; nothing needs it.
    fn files_block(&self, m: &Model, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let open = |name: &'static str| {
            btn(format!("open-{name}"), &format!("Open {name}"), false)
                .debug_selector(move || format!("open-{name}"))
                .tab_index(0)
                .focus_visible(ring)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    let Some(m) = &this.model else { return };
                    match m.ensure_file(name) {
                        Ok(p) => this.open_file(&p, cx),
                        Err(e) => this.notice = Some(format!("{name} cannot be opened: {e}")),
                    }
                    cx.notify();
                }))
        };
        let home = m.cfg.home.clone();
        let mut out = vec![
            small(
                format!(
                    "Optional: everything here can be edited in the files too, in {}. This window reads them again when you come back to it.",
                    home.display()
                ),
                t::MUTED,
            )
            .into_any_element(),
            div()
                .flex()
                .flex_wrap()
                .gap(px(8.))
                .my(px(4.))
                .child(open("settings.json"))
                .child(open("synt.json"))
                .child(
                    btn("reveal-home", "Reveal folder", false)
                        .tab_index(0)
                        .focus_visible(ring)
                        .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                            cx.reveal_path(&home)
                        })),
                )
                .into_any_element(),
        ];
        if m.providers_in_wsl() {
            out.push(
                small("The engine runs in WSL and reads the synt.json inside the distro, not the one opened here.", t::WARN)
                    .into_any_element(),
            );
        }
        out
    }

    fn doctor_block(&self, m: &Model, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out: Vec<AnyElement> = vec![
            div()
                .id("doctor-summary")
                .text_size(px(11.5))
                .text_color(hsla(t::TEXT))
                .child(match (&m.doctor, &m.doctor_error) {
                    (Some(r), _) => synthesis_app::doctor::summary(r),
                    (None, Some(e)) => format!("not checked: {e}"),
                    (None, None) => "checking...".into(),
                })
                .into_any_element(),
        ];
        for r in m
            .doctor
            .iter()
            .flatten()
            .filter(|r| r.level != synthesis_app::doctor::Level::Ok)
        {
            let colour = if r.level == synthesis_app::doctor::Level::Fail {
                t::ERROR
            } else {
                t::WARN
            };
            out.push(small(crate::doctor_ui::line(r), colour).into_any_element());
        }
        out.push(
            div()
                .flex()
                .my(px(4.))
                .child(
                    btn("doctor-run", "Run again", false)
                        .debug_selector(|| "doctor-run".to_string())
                        .tab_index(0)
                        .focus_visible(ring)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            if let Some(m) = &mut this.model {
                                // a run in progress is left to finish
                                if !this.doctor_polling {
                                    m.rerun_doctor();
                                }
                            }
                            this.poll_doctor(cx);
                            cx.notify();
                        })),
                )
                .into_any_element(),
        );
        out.push(small("Read-only. /doctor in the chat lists every check; names of variables are shown, never values.", t::MUTED).into_any_element());
        out.push(
            small("Provider keys", t::TEXT)
                .mt(px(10.))
                .into_any_element(),
        );
        for k in &m.providers {
            out.push(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .size(px(7.))
                            .rounded_full()
                            .flex_none()
                            .bg(hsla(if k.set { t::SUCCESS } else { t::MUTED })),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(hsla(t::TEXT))
                            .child(k.provider.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .text_size(px(11.))
                            .text_color(hsla(t::MUTED))
                            .child(k.label.clone()),
                    )
                    .into_any_element(),
            );
        }
        if let Some(e) = &m.mcp_error {
            out.push(
                small(format!("Providers could not be read: {e}"), t::ERROR).into_any_element(),
            );
        }
        out
    }

    /// Hide all / Show all for the panels, and the panels that are never hidden with the reason.
    fn panels_block(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        use crate::tui_view::layout::{ALWAYS, HIDEABLE};
        let set_all = |show: bool| {
            cx.listener(move |this, _: &ClickEvent, w, cx| {
                for (k, _) in HIDEABLE {
                    this.apply(&format!("synt.tui.panels.{k}"), Change::Bool(show), w, cx);
                }
            })
        };
        let mut out: Vec<AnyElement> = vec![
            small("Panels", t::TEXT).mt(px(6.)).into_any_element(),
            div()
                .flex()
                .gap(px(8.))
                .my(px(4.))
                .child(btn("panels-hide-all", "Hide all", false).on_click(set_all(false)))
                .child(btn("panels-show-all", "Show all", false).on_click(set_all(true)))
                .into_any_element(),
        ];
        for (name, why) in ALWAYS {
            out.push(small(format!("{name}: {why}"), t::MUTED).into_any_element());
        }
        out
    }

    /// The folders remembered as trusted (user store) with a Revoke button each.
    /// The trusted folders as a section card: a row per folder (path, state and date on the left, Revoke in the
    /// control column), then the notes.
    fn trusted_card(&self, m: &Model, cw: f32, cx: &mut Context<Self>) -> AnyElement {
        let mut c = card();
        if m.trusted.is_empty() {
            c = c.child(div().px(px(14.)).py(px(12.)).child(small(
                "None remembered. `/trust ask` offers it for a folder.",
                t::MUTED,
            )));
        }
        for (i, (r, same)) in m.trusted.iter().enumerate() {
            let root = r.root.clone();
            let state = match (r.scope.as_str(), same) {
                ("parent", _) => "parent: all subfolders",
                (_, Some(true)) => "config unchanged",
                (_, Some(false)) => "CONFIG CHANGED: not honoured",
                _ => "folder missing",
            };
            let bad = *same == Some(false);
            let left = div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .child(
                    div()
                        .text_size(px(13.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(hsla(t::TEXT_STRONG))
                        .overflow_hidden()
                        .child(synthesis_harness::sanitize_for_display(&r.root)),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .mt(px(3.))
                        .child(badge(state, if bad { t::WARN } else { t::MUTED }))
                        .child(small(
                            format!("since {}", r.trusted_at.get(..10).unwrap_or(&r.trusted_at)),
                            t::MUTED,
                        )),
                );
            c = c.child(
                div()
                    .debug_selector(move || format!("trust-row-{i}"))
                    .relative()
                    .flex()
                    .items_center()
                    .gap(px(16.))
                    .px(px(14.))
                    .py(px(10.))
                    .min_h(px(ROW_MIN_H))
                    .when(i > 0, |d| {
                        d.child(
                            div()
                                .absolute()
                                .top_0()
                                .left_0()
                                .right_0()
                                .h(px(1.))
                                .bg(alpha(t::TEXT, 0.08)),
                        )
                    })
                    .child(left)
                    .child(
                        div().w(px(cw)).flex_none().flex().justify_end().child(
                            btn(format!("trust-rm-{i}"), "Revoke", false)
                                .tab_index(0)
                                .focus_visible(ring)
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.trust_revoke(&root, cx)
                                })),
                        ),
                    ),
            );
        }
        let mut notes = div().flex().flex_col().gap(px(4.)).px(px(14.)).py(px(10.));
        if let Some(e) = &m.trust_error {
            notes = notes.child(small(
                if e == super::settings_view::model::TRUST_IN_ENGINE {
                    e.clone()
                } else {
                    format!("The trust store could not be read: {e}")
                },
                if e == super::settings_view::model::TRUST_IN_ENGINE {
                    t::MUTED
                } else {
                    t::ERROR
                },
            ));
        }
        if m.trust_unverified > 0 {
            notes = notes.child(small(
                format!(
                    "Unverified rows ignored: {} (not written by this app).",
                    m.trust_unverified
                ),
                t::WARN,
            ));
        }
        notes = notes.child(small("Remembered in your session store, never in a project. A remembered trust is deliberately narrower than VS Code: only agents, skills, memory, instructions and the file explorer apply; project hooks, MCP servers, allow rules, env, providers and verification checks need \"Trust for this session\". Revoking takes effect at the next engine start (a new session, /model or a restart); the open session keeps what it loaded.", t::MUTED));
        c.child(notes).into_any_element()
    }

    /// What Test connection of `id` is waiting for, sent and answered.
    fn test_lines(&self, m: &Model, id: &str, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out: Vec<gpui::Div> = vec![];
        if let Some((pid, text, hash)) = &self.prov_test_pending
            && pid == id
        {
            let hash = hash.clone();
            let go = id.to_string();
            let no = id.to_string();
            out.push(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(small(text.clone(), t::WARN))
                    .child(
                        div()
                            .flex()
                            .gap(px(8.))
                            .child(btn(format!("prov-send-{go}"), "Send test", true).on_click(
                                cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.prov_test_go(&go, Some(hash.clone()), cx)
                                }),
                            ))
                            .child(btn(format!("prov-nosend-{no}"), "Cancel", false).on_click(
                                cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.prov_test_pending = None;
                                    cx.notify();
                                }),
                            )),
                    ),
            );
        } else if let Some((pid, text)) = &self.prov_sent
            && pid == id
        {
            out.push(small(text.clone(), t::MUTED));
        }
        if let Some((pid, text)) = &m.prov_result
            && pid == id
        {
            let ok = text.starts_with("Connected");
            out.push(
                div()
                    .debug_selector(|| "prov-result".to_string())
                    .child(small(text.clone(), if ok { t::SUCCESS } else { t::ERROR })),
            );
        }
        out.into_iter().map(IntoElement::into_any_element).collect()
    }

    fn providers_block(&self, m: &Model, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let in_wsl = m.providers_in_wsl();
        let mut out: Vec<AnyElement> = vec![];
        if !m.prov_loading && m.prov_error.is_none() {
            out.extend(self.builtin_cards(m, cx));
        }
        out.push(
            small(
                if in_wsl {
                    "Custom provider (saved in the engine's synt.json, inside WSL)"
                } else {
                    "Custom providers (saved in your user synt.json)"
                },
                t::TEXT,
            )
            .mt(px(8.))
            .into_any_element(),
        );
        if m.prov_loading {
            out.push(
                small(
                    "Connecting to the engine in WSL (the first time can take a minute)...",
                    t::MUTED,
                )
                .into_any_element(),
            );
            return out;
        }
        if let Some(e) = &m.prov_error {
            let wsl = e == super::settings_view::model::PROVIDERS_IN_ENGINE && !in_wsl;
            out.push(
                small(
                    if wsl {
                        e.clone()
                    } else {
                        format!("Providers cannot be edited: {e}")
                    },
                    if wsl { t::MUTED } else { t::ERROR },
                )
                .into_any_element(),
            );
            if wsl {
                return out;
            }
            out.push(
                small(
                    "The file is kept as it is. Fix it, then reopen Settings.",
                    t::MUTED,
                )
                .into_any_element(),
            );
            return out;
        }
        let builtin = |id: &str| synthesis_app::provider_cfg::BUILTIN_IDS.contains(&id);
        if m.prov_entries.iter().all(|e| builtin(&e.id)) {
            out.push(small("None configured.", t::MUTED).into_any_element());
        }
        for e in m.prov_entries.iter().filter(|e| !builtin(&e.id)) {
            let (id, id2, id3) = (e.id.clone(), e.id.clone(), e.id.clone());
            let testing = m.prov_testing.as_deref() == Some(e.id.as_str());
            let mut head = div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(hsla(t::TEXT_STRONG))
                        .child(e.id.clone()),
                )
                .child(badge(e.protocol, t::MUTED))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .text_size(px(11.))
                        .text_color(hsla(t::MUTED))
                        .overflow_hidden()
                        .child(e.base_url.clone()),
                )
                .children((!in_wsl).then(|| {
                    btn(
                        format!("prov-test-{id}"),
                        if testing {
                            "Testing..."
                        } else {
                            "Test connection"
                        },
                        false,
                    )
                    .on_click(
                        cx.listener(move |this, _: &ClickEvent, _, cx| this.prov_test(&id, cx)),
                    )
                }))
                .child(btn(format!("prov-edit-{id2}"), "Edit", false).on_click(
                    cx.listener(move |this, _: &ClickEvent, w, cx| this.prov_edit(&id2, w, cx)),
                ))
                .child(btn(format!("prov-rm-{id3}"), "Remove", false).on_click(
                    cx.listener(move |this, _: &ClickEvent, w, cx| this.prov_remove(&id3, w, cx)),
                ));
            if testing {
                head = head.opacity(0.8);
            }
            let (status, color) = keys::key_state(m, &e.id, Some(e));
            let models = if e.models.is_empty() {
                "models: from the provider's list".to_string()
            } else {
                format!("models: {}", e.models.join(", "))
            };
            let mut col = div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .py(px(4.))
                .child(head)
                .child(small(format!("key: {status}"), color))
                .child(small(models, t::MUTED));
            col = col
                .children(self.import_row(m, &e.id, cx))
                .children(self.test_lines(m, &e.id, cx));
            out.push(col.into_any_element());
        }
        let editing = self.prov_editing.as_deref();
        out.push(
            small(
                match editing {
                    Some(id) => format!("Edit provider {id}"),
                    None => "Add a provider".to_string(),
                },
                t::TEXT,
            )
            .mt(px(10.))
            .into_any_element(),
        );
        let mut seg = div()
            .flex()
            .gap(px(2.))
            .p(px(3.))
            .rounded(px(9.))
            .bg(alpha(t::TEXT, 0.07))
            .w_full();
        for (o, label) in [
            (Protocol::Anthropic, "Anthropic-compatible"),
            (Protocol::OpenAi, "OpenAI-compatible"),
        ] {
            let on = self.prov_protocol == o;
            seg = seg.child(
                div()
                    .id(SharedString::from(format!("prov-proto-{}", o.as_str())))
                    .flex_1()
                    .flex()
                    .justify_center()
                    .py(px(4.))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .text_size(px(11.5))
                    .text_color(if on {
                        hsla(t::TEXT_STRONG)
                    } else {
                        hsla(t::MUTED)
                    })
                    .when(on, |d| d.bg(alpha(t::ACCENT, 0.24)))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.prov_protocol = o;
                        cx.notify();
                    }))
                    .child(label),
            );
        }
        out.push(seg.into_any_element());
        let field = |label: &str, input: AnyElement| {
            div()
                .flex()
                .flex_col()
                .gap(px(3.))
                .mt(px(6.))
                .child(small(label.to_string(), t::MUTED))
                .child(input)
                .into_any_element()
        };
        for (i, (label, _)) in PROV_LABELS.iter().enumerate().take(2) {
            // the name of a provider is its id: it is not renamed
            if i == 0 && editing.is_some() {
                continue;
            }
            out.push(field(
                label,
                Input::new(&self.prov_in[i]).into_any_element(),
            ));
        }
        out.push(
            small(
                match self.prov_protocol {
                    Protocol::Anthropic => "Base URL as your gateway documents it; Synthesis adds /v1/messages (a trailing /v1 is dropped first).",
                    Protocol::OpenAi => "Base URL as your gateway documents it, usually ending in /v1; Synthesis adds /chat/completions.",
                },
                t::MUTED,
            )
            .mt(px(3.))
            .into_any_element(),
        );
        out.extend(self.custom_key_rows(m, cx));
        out.push(
            small("How the key is sent (authHeader)", t::MUTED)
                .mt(px(6.))
                .into_any_element(),
        );
        let mut auth = div()
            .flex()
            .gap(px(2.))
            .p(px(3.))
            .rounded(px(9.))
            .bg(alpha(t::TEXT, 0.07))
            .w_full();
        for (value, label) in [
            ("auto", "Automatic"),
            ("bearer", "Authorization: Bearer"),
            ("x-api-key", "x-api-key"),
        ] {
            let on = self.prov_auth == value;
            auth = auth.child(
                div()
                    .id(SharedString::from(format!("prov-auth-{value}")))
                    .debug_selector(move || format!("prov-auth-{value}"))
                    .tab_index(0)
                    .focus_visible(ring)
                    .flex_1()
                    .flex()
                    .justify_center()
                    .py(px(4.))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .text_size(px(11.5))
                    .text_color(hsla(if on { t::TEXT_STRONG } else { t::MUTED }))
                    .when(on, |d| d.bg(alpha(t::ACCENT, 0.24)))
                    .on_key_down(cx.listener(move |this, ev: &gpui::KeyDownEvent, _, cx| {
                        if activates(ev) {
                            this.prov_auth = value;
                            cx.notify();
                            cx.stop_propagation();
                        }
                    }))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.prov_auth = value;
                        cx.notify();
                    }))
                    .child(label),
            );
        }
        out.push(auth.into_any_element());
        out.push(field(
            "Extra headers (optional), one per line: Name: variable name or file path",
            Textarea::new(&self.prov_headers).into_any_element(),
        ));
        out.extend(self.header_rows(cx));
        out.push(field(
            "Models, one per line: id | display name | context window | max output | effort levels (all but the id optional)",
            Textarea::new(&self.prov_models).into_any_element(),
        ));
        if in_wsl {
            out.push(
                small("This provider and its key are saved inside the WSL distro and read by the engine there. A pasted key goes to the distro's secure storage, or with your consent to a file inside the distro. In a reference, {env:NAME} is read from the engine's environment (wsl.exe does not load your shell profile, so an export in .bashrc does not apply) and {file:path} is a path inside the distro.", t::WARN)
                    .mt(px(6.))
                    .into_any_element(),
            );
        }
        out.push(
            small("A pasted key is saved in this computer's secure storage; synt.json holds only {secret:...}, and the key is only sent to the base URL it was saved for. A reference instead names an environment variable (SYNT_... is free; any other name asks you to confirm the variable and the host) or a file path (absolute, ~/ or ./, always confirmed), read when a session starts. Variables of other tools (AWS_, GITHUB_, ...) and a key typed as a reference are refused. Plain http is accepted for localhost only. Test connection shows what it sends, then asks the provider for its model list.", t::MUTED)
                .mt(px(6.))
                .into_any_element(),
        );
        if let Some(w) = url_warning(self.prov_in[1].read(cx).value().as_ref()) {
            out.push(small(w, t::WARN).mt(px(4.)).into_any_element());
        }
        if let Some(e) = &self.prov_error {
            out.push(small(e.clone(), t::ERROR).mt(px(4.)).into_any_element());
        }
        if let Some(c) = &self.prov_confirm {
            out.push(
                div()
                    .debug_selector(|| "prov-confirm".to_string())
                    .mt(px(6.))
                    .child(small(c.text.clone(), t::WARN))
                    .into_any_element(),
            );
        }
        let mut row = div()
            .mt(px(8.))
            .flex()
            .gap(px(8.))
            .child(if self.prov_confirm.is_some() {
                btn("prov-accept", "Confirm and save", true)
                    .on_click(cx.listener(|this, _: &ClickEvent, w, cx| this.prov_accept(w, cx)))
            } else {
                btn(
                    "prov-save",
                    if editing.is_some() {
                        "Save provider"
                    } else {
                        "Add provider"
                    },
                    true,
                )
                .on_click(cx.listener(|this, _: &ClickEvent, w, cx| this.prov_save(w, cx)))
            });
        if !in_wsl && self.prov_confirm.is_none() {
            row = row.child(
                btn("prov-save-test", "Save and test", false).on_click(cx.listener(
                    |this, _: &ClickEvent, w, cx| {
                        this.save_custom(keys::After { test: true }, w, cx)
                    },
                )),
            );
        }
        if editing.is_some() {
            row = row.child(
                btn("prov-cancel", "Cancel", false)
                    .on_click(cx.listener(|this, _: &ClickEvent, w, cx| this.prov_clear(w, cx))),
            );
        }
        out.push(row.into_any_element());
        out
    }

    fn confirm_dialog(&self, avail: f32, cx: &mut Context<Self>) -> Option<AnyElement> {
        let p = self.model.as_ref()?.pending.as_ref()?;
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .bg(alpha(t::BG, 0.6))
                .flex()
                .items_center()
                .justify_center()
                .px(px(16.))
                .child(
                    div()
                        .debug_selector(|| "confirm".to_string())
                        // a long notice (the Outcomes integrity text) gets a wider dialog and scrolls
                        .w(px(if p.reason.len() > 300 {
                            560_f32
                        } else {
                            380_f32
                        }
                        .min(avail - 32.)))
                        .max_h_full()
                        .flex()
                        .flex_col()
                        .gap(px(10.))
                        .p(px(18.))
                        .rounded(px(12.))
                        .border_1()
                        .border_color(hsla(t::ACCENT))
                        .bg(hsla(t::SURFACE))
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(hsla(t::TEXT_STRONG))
                                .child(format!("Change {}?", p.label)),
                        )
                        .child(
                            div()
                                .id("confirm-reason")
                                .min_h(px(0.))
                                .overflow_y_scroll()
                                .text_color(hsla(t::WARN))
                                .child(format!("{}.", p.reason.trim_end_matches('.'))),
                        )
                        .children(
                            p.detail
                                .as_ref()
                                .map(|d| self.read_box("confirm-detail", d, 160.)),
                        )
                        .child(small(p.key.clone(), t::MUTED))
                        .child(
                            div()
                                .flex()
                                .justify_end()
                                .gap(px(8.))
                                .child(btn("confirm-no", "Cancel", false).on_click(cx.listener(
                                    |this, _: &ClickEvent, w, cx| this.confirm(false, w, cx),
                                )))
                                .child(
                                    btn(
                                        "confirm-yes",
                                        if self.editors.browser.allow_file
                                            && matches!(&p.action, model::Action::Compound(c) if c.saved_binding().is_some())
                                        {
                                            "Save unencrypted"
                                        } else {
                                            "Change it"
                                        },
                                        true,
                                    )
                                    .when(p.detail.is_some() && self.unread() > 0, |b| {
                                        b.opacity(0.45).cursor_default()
                                    })
                                    .debug_selector(|| "confirm-yes-button".to_string())
                                    .on_click(cx.listener(
                                        |this, _: &ClickEvent, w, cx| this.confirm(true, w, cx),
                                    )),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }

    fn diagnostics(&self, m: &Model) -> Option<AnyElement> {
        let lines: Vec<(String, t::Rgb)> = m
            .store
            .errors
            .iter()
            .map(|e| (e.clone(), t::ERROR))
            .chain(m.diag.iter().map(|d| (d.clone(), t::WARN)))
            .collect();
        if lines.is_empty() {
            return None;
        }
        let mut c = div()
            .debug_selector(|| "diagnostics".to_string())
            .flex_none()
            .max_h(px(110.))
            .overflow_hidden()
            .flex()
            .flex_col()
            .gap(px(2.))
            .mt(px(8.))
            .pt(px(8.))
            .border_t_1()
            .border_color(hsla(t::BORDER))
            .child(small("Diagnostics", t::TEXT));
        for (l, col) in lines {
            c = c.child(small(l, col));
        }
        Some(c.into_any_element())
    }
}

impl SettingsView {
    /// The section list: one focus stop, Up/Down (or Ctrl/Cmd+[ ]) step through it; it scrolls
    /// when the popup is short.
    fn nav_list(&self, width: f32, cx: &mut Context<Self>) -> AnyElement {
        let searching = self
            .model
            .as_ref()
            .is_some_and(|m| !m.filter.trim().is_empty());
        let mut list = div()
            .id("settings-nav-list")
            .size_full()
            .flex()
            .flex_col()
            .gap(px(1.))
            .p(px(8.))
            .overflow_y_scroll()
            .track_scroll(&self.nav_scroll);
        for n in NAV {
            let on = n == self.tab && !searching;
            list = list.child(
                div()
                    .id(SharedString::from(format!("nav-{n:?}")))
                    .debug_selector(move || format!("nav-{n:?}"))
                    .flex_none()
                    .flex()
                    .items_center()
                    .h(px(NAV_ITEM_H))
                    .px(px(8.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(px(12.))
                    .font_weight(if on {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(hsla(if on { t::TEXT_STRONG } else { t::MUTED }))
                    .when(on, |d| d.bg(alpha(t::ACCENT, 0.24)))
                    .hover(|d| d.text_color(hsla(t::TEXT_STRONG)))
                    .on_click(
                        cx.listener(move |this, _: &ClickEvent, w, cx| this.set_tab(n, w, cx)),
                    )
                    .child(n.label()),
            );
        }
        div()
            .id("settings-nav")
            .debug_selector(|| "settings-nav".to_string())
            .w(px(width))
            .h_full()
            .flex_none()
            .border_r_1()
            .border_color(alpha(t::TEXT, 0.10))
            .tab_index(0)
            .focus_visible(ring)
            .on_key_down(cx.listener(|this, ev: &gpui::KeyDownEvent, w, cx| {
                let step = match ev.keystroke.key.as_str() {
                    "up" => -1,
                    "down" => 1,
                    _ => return,
                };
                this.step_tab(step, w, cx);
                cx.stop_propagation();
            }))
            .child(list)
            .into_any_element()
    }

    /// Shows a section; a search is left.
    fn set_tab(&mut self, n: Nav, window: &mut Window, cx: &mut Context<Self>) {
        self.tab = n;
        self.search.update(cx, |s, cx| s.set_value("", window, cx));
        if let Some(m) = &mut self.model {
            m.filter.clear();
        }
        self.keys.wipe(window, cx);
        self.mcp.wipe(window, cx);
        self.editors.browser.wipe(window, cx);
        self.editors_seed(window, cx);
        self.poll_prov_list(cx);
        self.scroll.set_offset(gpui::point(px(0.), px(0.)));
        if let Some(i) = NAV.iter().position(|x| *x == n) {
            self.nav_scroll.scroll_to_item(i);
        }
        cx.notify();
    }

    /// The section `by` places further (wrapping round).
    fn step_tab(&mut self, by: isize, window: &mut Window, cx: &mut Context<Self>) {
        let i = NAV.iter().position(|x| *x == self.tab).unwrap_or(0) as isize;
        let to = NAV[(i + by).rem_euclid(NAV.len() as isize) as usize];
        self.set_tab(to, window, cx);
    }

    /// The body: cards of rows under section headings, then the section's editors (the chosen
    /// section's, or every section's matches while searching).
    fn body(&self, cw: f32, cx: &mut Context<Self>) -> gpui::Div {
        let mut body = div().flex().flex_col();
        let Some(m) = &self.model else {
            if let Some(e) = &self.err {
                body = body.child(small(format!("Settings are unavailable: {e}"), t::ERROR));
            }
            return body;
        };
        let q = m.filter.trim().to_lowercase();
        let searching = !q.is_empty();
        let mut first = true;
        let groups = m.groups();
        for n in NAV {
            if !searching && n != self.tab {
                continue;
            }
            // rows of one card share a `group`; cards keep the order the schema lists them in
            let mut cards: Vec<(&str, Vec<&Row>)> = vec![];
            let rows = groups
                .iter()
                .flat_map(|g| g.rows.iter().map(move |r| (g.section, r)))
                // the price table has its own editor below
                .filter(|(s, r)| {
                    Nav::of(&r.key, *s) == n
                        && r.key != model::PRICING
                        && m.store
                            .schema
                            .field(&r.key)
                            .is_none_or(|f| f.kind != Kind::Editor)
                });
            for (_, r) in rows {
                match cards.iter_mut().find(|(g, _)| *g == r.group) {
                    Some((_, v)) => v.push(r),
                    None => cards.push((r.group, vec![r])),
                }
            }
            for (name, rows) in cards {
                let title = if searching {
                    format!("{} \u{b7} {name}", n.label())
                } else {
                    name.to_string()
                };
                body = body.child(self.heading(&title, first));
                first = false;
                let mut card = card();
                for (i, r) in rows.iter().enumerate() {
                    card = card.child(self.field_row(r, cw, i == 0, cx));
                }
                if n == Nav::Interface && name == "Panels" && !searching {
                    card = card.child(div().p(px(14.)).children(self.panels_block(cx)));
                }
                body = body.child(card);
            }
            if searching && !n.finds(&q) {
                continue;
            }
            let titled = |t: &str| {
                if searching {
                    format!("{} \u{b7} {t}", n.label())
                } else {
                    t.to_string()
                }
            };
            if n == Nav::Permissions {
                body = body
                    .child(self.heading(&titled("Trusted folders"), first))
                    .child(self.trusted_card(m, cw, cx));
                first = false;
            }
            // searched for by name only: its rows are already above
            if searching && n == Nav::Interface {
                body = body
                    .child(self.heading(&titled("Panels"), first))
                    .child(card().p(px(14.)).children(self.panels_block(cx)));
                first = false;
            }
            for (title, info) in self.info_block(n, m, cx) {
                if info.is_empty() {
                    continue;
                }
                let mut card = card().p(px(14.)).gap(px(4.)).children(info);
                if title == "Model prices" {
                    card = card.debug_selector(|| format!("row-{}", model::PRICING));
                }
                body = body.child(self.heading(&titled(title), first)).child(card);
                first = false;
            }
            if first && !searching {
                body = body.child(small("Nothing to set here yet.", t::MUTED));
                first = false;
            }
        }
        if first {
            body = body.child(
                div()
                    .debug_selector(|| "no-match".to_string())
                    .py(px(40.))
                    .flex()
                    .justify_center()
                    .child(small(
                        format!("No setting matches \u{201c}{q}\u{201d}."),
                        t::MUTED,
                    )),
            );
        }
        body
    }

    /// The sticky footer: what is waiting for a new session and the button that starts one, or where changes go.
    fn footer(&self, cx: &mut Context<Self>) -> AnyElement {
        let n = self.model.as_ref().map_or(0, |m| m.restart_pending());
        let mut f = div()
            .debug_selector(|| "footer".to_string())
            .flex_none()
            .flex()
            .items_center()
            .gap(px(12.))
            .px(px(PAD))
            .py(px(10.))
            .border_t_1()
            .border_color(alpha(t::TEXT, 0.10))
            .bg(alpha(t::TEXT, 0.03));
        if n == 0 {
            let path = self
                .model
                .as_ref()
                .map(|m| m.cfg.home.join("settings.json").display().to_string())
                .unwrap_or_default();
            let msg = self
                .notice
                .clone()
                .map(|n| small(n, t::SUCCESS))
                .unwrap_or_else(|| {
                    small(
                        format!("Changes are saved as you make them to {path}."),
                        t::MUTED,
                    )
                });
            return f.child(msg.flex_1().min_w(px(0.))).into_any_element();
        }
        let blocked = self.restart_block.clone();
        let mut msg = div().flex_1().min_w(px(0.)).child(small(
            format!(
                "{n} change{} apply to the next session. The running one keeps the old values until you restart it.",
                if n == 1 { "" } else { "s" }
            ),
            t::WARN,
        ));
        if let Some(why) = &blocked {
            msg = msg.child(
                small(format!("Restart is not possible now: {why}."), t::ERROR)
                    .debug_selector(|| "restart-blocked".to_string()),
            );
        }
        let mut button = btn("restart-session", "Restart session", true);
        button = if blocked.is_some() {
            button.opacity(0.45).cursor_default()
        } else {
            button
                .debug_selector(|| "restart-session".to_string())
                .tab_index(0)
                .focus_visible(ring)
                .on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(Restart)))
        };
        f = f.child(msg).child(button);
        f.into_any_element()
    }
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.track_question(window, cx);
        let vp = window.viewport_size();
        let (pw, ph) = popup_size(
            f32::from(vp.width) - self.inset,
            f32::from(vp.height) - crate::ui::TITLEBAR_H,
        );
        let nw = nav_w(pw);
        let cw = control_w(pw - nw);
        let body = self.body(cw, cx);
        let diag = self.model.as_ref().and_then(|m| self.diagnostics(m));
        let dialog = self
            .confirm_dialog(pw, cx)
            .or_else(|| self.consent_dialog(pw, cx))
            .or_else(|| self.import_dialog(pw, cx))
            .or_else(|| self.remove_dialog(pw, cx))
            .or_else(|| self.mcp_dialog(pw, cx));
        let sw = (pw * 0.36).clamp(140., 300.);

        let header = div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(12.))
            .px(px(PAD))
            .pt(px(14.))
            .pb(px(12.))
            .child(
                div()
                    .flex_1()
                    .text_size(px(15.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(hsla(t::TEXT_STRONG))
                    .child("Settings"),
            )
            .child(
                div()
                    .debug_selector(|| "settings-search".to_string())
                    .w(px(sw))
                    .flex_none()
                    .child(Input::new(&self.search)),
            )
            .child(
                div()
                    .id("settings-close")
                    .tab_index(0)
                    .focus_visible(ring)
                    .rounded(px(6.))
                    .cursor_pointer()
                    .px(px(8.))
                    .text_size(px(18.))
                    .text_color(hsla(t::MUTED))
                    .hover(|d| d.text_color(hsla(t::TEXT_STRONG)))
                    .on_click(cx.listener(|this, _: &ClickEvent, w, cx| this.close(w, cx)))
                    .child("\u{d7}"),
            );
        let popup = div()
            .debug_selector(|| "settings-panel".to_string())
            .relative()
            .w(px(pw))
            .h(px(ph))
            .flex()
            .flex_col()
            .rounded(px(12.))
            .bg(crate::theme::solid(t::SURFACE))
            // text typed in an input inherits it (the window's default is black)
            .text_color(hsla(t::TEXT_STRONG))
            .border_1()
            .border_color(hsla(t::BORDER))
            .shadow_lg()
            .overflow_hidden()
            // the popup swallows clicks; the backdrop under it closes
            .occlude()
            .child(header.border_b_1().border_color(alpha(t::TEXT, 0.10)))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h(px(0.))
                    .child(self.nav_list(nw, cx))
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_w(px(0.))
                            .h_full()
                            .child(
                                div()
                                    .id("settings-scroll")
                                    .debug_selector(|| "settings-scroll".to_string())
                                    .size_full()
                                    .overflow_y_scroll()
                                    .track_scroll(&self.scroll)
                                    .px(px(PAD))
                                    .pt(px(16.))
                                    .pb(px(16.))
                                    .child(body),
                            )
                            .child(Scrollbar::vertical(&self.scroll)),
                    ),
            )
            .children(diag.map(|d| div().px(px(PAD)).pb(px(6.)).child(d)))
            .child(self.footer(cx))
            .children(dialog);
        div()
            .debug_selector(|| "settings-root".to_string())
            .relative()
            .size_full()
            .overflow_hidden()
            .font_family(crate::brand::UI_FONT)
            .text_size(px(13.))
            .on_key_down(cx.listener(|this, ev: &gpui::KeyDownEvent, w, cx| {
                let k = &ev.keystroke;
                match k.key.as_str() {
                    "escape" => this.escape(w, cx),
                    "tab" if k.modifiers.shift => w.focus_prev(cx),
                    "tab" => w.focus_next(cx),
                    "[" | "]" if k.modifiers.secondary(cx) => {
                        this.step_tab(if k.key == "[" { -1 } else { 1 }, w, cx)
                    }
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .child(
                div()
                    .id("settings-scrim")
                    .absolute()
                    .inset_0()
                    // modal: a click must not also reach the view under it (the gear there would reopen the popup)
                    .occlude()
                    .bg(scrim())
                    .on_click(cx.listener(|this, _: &ClickEvent, w, cx| this.close(w, cx))),
            )
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(popup),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Bounds, Pixels, TestAppContext, VisualTestContext, size};
    use synthesis_config::{Env, ProjectTrust};

    #[test]
    fn popup_is_720_to_960_wide_at_most_720_high_and_keeps_a_margin() {
        assert_eq!(popup_size(1400., 870.), (960., 720.));
        assert_eq!(popup_size(1000., 670.), (750., 569.5));
        assert_eq!(popup_size(700., 600.), (668., 510.));
        // never over the area, even tiny ones
        assert_eq!(popup_size(260., 200.), (260., 200.));
        assert_eq!(control_w(720.), 259.2);
        assert_eq!(control_w(300.), 168.);
        assert_eq!((nav_w(720.), nav_w(500.)), (188., 124.));
    }

    #[test]
    fn interface_panel_flags_become_hidden_panels() {
        let mut t = synthesis_settings::UiSettings::default();
        assert_eq!(hidden_from(&t), Hidden::default());
        t.panels[1] = false; // mcp
        t.panels[7] = false; // usage
        let h = hidden_from(&t);
        assert!(h.mcp && h.usage && !h.session && !h.tools);
    }

    fn cfg(dir: &std::path::Path) -> Cfg {
        let root = std::fs::canonicalize(dir).unwrap();
        let (home, cwd) = (root.join("home"), root.join("ws"));
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();
        let env = Env::from_pairs([
            ("HOME", home.to_string_lossy().into_owned()),
            ("SYNT_HOME", home.to_string_lossy().into_owned()),
        ]);
        Cfg {
            env,
            user_home: home.clone(),
            home,
            cwd,
            managed: root.join("managed.json"),
            trust: ProjectTrust::Untrusted,
        }
    }

    fn open<'a>(
        cx: &'a mut TestAppContext,
        dir: &std::path::Path,
        w: f32,
        h: f32,
    ) -> &'a mut VisualTestContext {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::apply(cx);
        });
        let c = cfg(dir);
        let (_, vcx) = cx.add_window_view(|window, cx| SettingsView::new(window, cx, Ok(c), 0.));
        vcx.simulate_resize(size(px(w), px(h)));
        vcx.run_until_parked();
        vcx
    }

    fn click(cx: &mut VisualTestContext, sel: &'static str) {
        let at = b(cx, sel).center();
        cx.simulate_click(at, gpui::Modifiers::none());
    }

    fn b(cx: &mut VisualTestContext, sel: &'static str) -> Bounds<Pixels> {
        cx.debug_bounds(sel)
            .unwrap_or_else(|| panic!("no element {sel}"))
    }

    #[gpui::test]
    fn popup_is_centred_inside_the_window_at_several_sizes(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        for (w, h) in [
            (1400., 900.),
            (1000., 700.),
            (700., 800.),
            (480., 700.),
            (360., 420.),
        ] {
            let v = open(cx, dir.path(), w, h);
            let p = b(v, "settings-panel");
            let (pw, ph) = popup_size(w, h - crate::ui::TITLEBAR_H);
            let near = |a: Pixels, want: f32, what: &str| {
                assert!(
                    (f32::from(a) - want).abs() < 0.6,
                    "{w}x{h}: {what} {a:?} != {want}"
                )
            };
            near(p.size.width, pw, "width");
            near(p.size.height, ph, "height");
            near(p.origin.x, (w - pw) / 2., "x");
            near(p.origin.y, (h - ph) / 2., "y");
            // the search box, the list and the first row stay inside the popup
            let s = b(v, "settings-search");
            assert!(
                s.origin.x >= p.origin.x && s.right() <= p.right() + px(0.5),
                "{w}: search inside"
            );
            let r = b(v, "row-synt.modelInfo.fetch");
            assert!(
                r.origin.x >= p.origin.x && r.right() <= p.right() + px(0.5),
                "{w}: row inside"
            );
        }
    }

    #[gpui::test]
    fn every_section_is_listed_and_reached_with_the_keyboard(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::apply(cx);
        });
        let dir = tempfile::tempdir().unwrap();
        for (w, h) in [(360., 420.), (800., 600.), (1400., 900.)] {
            let c = cfg(dir.path());
            let (ent, v) =
                cx.add_window_view(|window, cx| SettingsView::new(window, cx, Ok(c), 0.));
            v.simulate_resize(size(px(w), px(h)));
            v.run_until_parked();
            let (p, list) = (b(v, "settings-panel"), b(v, "settings-nav"));
            assert!(list.right() < p.right() && list.bottom() <= p.bottom());
            click(v, "nav-Models");
            // the list has the focus after the click: Down walks every section and wraps
            for n in NAV.iter().skip(1).chain([&NAV[0]]) {
                v.simulate_keystrokes("down");
                assert_eq!(ent.read_with(v, |s, _| s.tab), *n, "{w}x{h}");
                // the section shows something, and the chosen item is in view
                let item = b(v, Box::leak(format!("nav-{n:?}").into_boxed_str()));
                assert!(
                    item.origin.y >= list.origin.y - px(0.5)
                        && item.bottom() <= list.bottom() + px(0.5),
                    "{w}x{h}: {n:?} in view"
                );
                assert!(v.debug_bounds("no-match").is_none());
            }
            v.simulate_keystrokes("up");
            assert_eq!(ent.read_with(v, |s, _| s.tab), Nav::Advanced);
        }
    }

    #[test]
    fn every_schema_key_has_a_listed_section() {
        for f in &synthesis_settings_ui::SettingsSchema::new().fields {
            assert!(NAV.contains(&Nav::of(&f.key, f.section)), "{}", f.key);
        }
    }

    #[gpui::test]
    fn controls_share_one_right_edge_and_the_footer_is_never_scrolled(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let v = open(cx, dir.path(), 1000., 800.);
        for (tab, keys) in [
            (
                "nav-Interface",
                vec![
                    "synt.tui.show_thinking",
                    "synt.tui.logo",
                    "synt.tui.verbose",
                ],
            ),
            (
                "nav-Appearance",
                vec!["synt.tui.opacity", "synt.tui.blur", "synt.desktop.material"],
            ),
            (
                "nav-Memory",
                vec![
                    "synt.memory.enabled",
                    "synt.memory.daily_budget_usd",
                    "synt.images.retentionDays",
                ],
            ),
            ("nav-Mcp", vec!["synt.mcp.toolSearch", "synt.mcp.servers"]),
        ] {
            click(v, tab);
            let edges: Vec<f32> = keys
                .iter()
                .map(|k| f32::from(b(v, Box::leak(format!("ctl-{k}").into_boxed_str())).right()))
                .collect();
            assert!(
                edges.windows(2).all(|e| (e[0] - e[1]).abs() < 0.6),
                "{tab}: controls end at one edge {edges:?}"
            );
        }
        // the footer sits under the scroll area, inside the popup, whatever the tab
        let (p, sc, f) = (
            b(v, "settings-panel"),
            b(v, "settings-scroll"),
            b(v, "footer"),
        );
        assert!(sc.bottom() <= f.origin.y + px(0.5) && f.bottom() <= p.bottom() + px(0.5));
        assert!(f32::from(f.size.height) < 80.);
    }

    #[gpui::test]
    fn search_shows_matches_of_every_tab_and_an_empty_state(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::apply(cx);
        });
        let dir = tempfile::tempdir().unwrap();
        let c = cfg(dir.path());
        let (ent, v) = cx.add_window_view(|window, cx| SettingsView::new(window, cx, Ok(c), 0.));
        v.simulate_resize(size(px(1000.), px(800.)));
        let search = |v: &mut VisualTestContext, q: &str| {
            v.update(|_, cx| {
                ent.update(cx, |s, cx| {
                    s.model.as_mut().unwrap().filter = q.into();
                    cx.notify();
                })
            });
            v.run_until_parked();
        };
        // the first section is open, but a match in Memory shows, and the unrelated opacity row does not
        search(v, "retention");
        assert!(v.debug_bounds("row-synt.images.retentionDays").is_some());
        assert!(v.debug_bounds("row-synt.tui.opacity").is_none());
        assert!(v.debug_bounds("no-match").is_none());
        search(v, "zzzz-nothing");
        assert!(v.debug_bounds("no-match").is_some());
        assert!(v.debug_bounds("footer").is_some(), "the footer stays");
        // any key is found by its name, and the editors of a section by theirs
        for f in &synthesis_settings_ui::SettingsSchema::new().fields {
            search(v, &f.key.to_lowercase());
            let row = Box::leak(format!("row-{}", f.key).into_boxed_str());
            assert!(v.debug_bounds(row).is_some(), "{}", f.key);
        }
        for (q, there) in [("synt.json", "open-synt.json"), ("doctor", "doctor-run")] {
            search(v, q);
            assert!(v.debug_bounds(there).is_some(), "{q}");
        }
        // choosing a section leaves the search
        search(v, "retention");
        click(v, "nav-Appearance");
        v.run_until_parked();
        assert!(v.debug_bounds("row-synt.tui.opacity").is_some());
        ent.read_with(v, |s, _| assert_eq!(s.model.as_ref().unwrap().filter, ""));
    }

    #[gpui::test]
    fn the_provider_form_adds_edits_and_removes_a_provider(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::apply(cx);
        });
        let dir = tempfile::tempdir().unwrap();
        let c = cfg(dir.path());
        let file = c.home.join("synt.json");
        let (ent, v) = cx.add_window_view(|window, cx| SettingsView::new(window, cx, Ok(c), 0.));
        v.simulate_resize(size(px(1000.), px(900.)));
        click(v, "nav-Models");
        let fill = |v: &mut VisualTestContext, i: usize, text: &'static str| {
            v.update(|w, cx| {
                ent.update(cx, |s, cx| {
                    s.prov_in[i].update(cx, |st, cx| st.set_value(text, w, cx))
                })
            })
        };
        let act =
            |v: &mut VisualTestContext,
             f: &dyn Fn(&mut SettingsView, &mut Window, &mut Context<SettingsView>)| {
                v.update(|w, cx| ent.update(cx, |s, cx| f(s, w, cx)));
                v.run_until_parked();
            };
        // a key typed into the field is refused, nothing is written, and the text is not echoed
        fill(v, 0, "acme");
        fill(v, 1, "https://llm.example.com/v1");
        fill(v, 2, "sk-ant-api03-abcdefghijklmnop");
        act(v, &|s, w, cx| s.prov_save(w, cx));
        let err = ent.read_with(v, |s, _| s.prov_error.clone()).unwrap();
        assert!(
            err.contains("looks like an API key") && !err.contains("abcdefghij"),
            "{err}"
        );
        assert!(!file.exists());
        // a valid form is saved, the form empties and the list shows the provider
        fill(v, 2, "SYNT_ACME_KEY");
        v.update(|w, cx| {
            ent.update(cx, |s, cx| {
                s.prov_models
                    .update(cx, |st, cx| st.set_value("m1 | Model One | 128k", w, cx))
            })
        });
        act(v, &|s, w, cx| s.prov_save(w, cx));
        ent.read_with(v, |s, cx| {
            assert_eq!(s.prov_error, None);
            let m = s.model.as_ref().unwrap();
            assert_eq!(m.prov_entries.len(), 1);
            assert_eq!(s.prov_in[0].read(cx).value().as_ref(), "");
            assert!(
                s.notice
                    .as_deref()
                    .is_some_and(|n| n.contains("Saved provider acme"))
            );
        });
        assert!(
            std::fs::read_to_string(&file)
                .unwrap()
                .contains("{env:SYNT_ACME_KEY}")
        );
        // edit: the form is filled from the file (the variable name, not a value), the name is fixed
        act(v, &|s, w, cx| s.prov_edit("acme", w, cx));
        ent.read_with(v, |s, cx| {
            assert_eq!(s.prov_editing.as_deref(), Some("acme"));
            assert_eq!(s.prov_in[2].read(cx).value().as_ref(), "SYNT_ACME_KEY");
            assert!(
                s.prov_models
                    .read(cx)
                    .value()
                    .contains("m1 | Model One | 128000")
            );
        });
        fill(v, 1, "http://llm.example.com/v1");
        act(v, &|s, w, cx| s.prov_save(w, cx));
        let err = ent.read_with(v, |s, _| s.prov_error.clone()).unwrap();
        assert!(err.contains("https is required"), "{err}");
        fill(v, 1, "https://other.example.com/v1");
        act(v, &|s, w, cx| s.prov_save(w, cx));
        assert!(
            std::fs::read_to_string(&file)
                .unwrap()
                .contains("other.example.com")
        );
        // a variable that is not SYNT_*: asked first, and again when the host changes
        act(v, &|s, w, cx| s.prov_clear(w, cx));
        fill(v, 0, "gw");
        fill(v, 1, "https://gw.example.com/v1");
        fill(v, 2, "MY_GATEWAY_KEY");
        act(v, &|s, w, cx| s.prov_save(w, cx));
        let asked = ent
            .read_with(v, |s, _| s.prov_confirm.clone())
            .expect("asks first");
        assert!(
            asked.text.contains("{env:MY_GATEWAY_KEY}")
                && asked.text.contains("https://gw.example.com")
        );
        assert!(
            !std::fs::read_to_string(&file)
                .unwrap()
                .contains("gw.example.com")
        );
        assert!(v.debug_bounds("prov-confirm").is_some());
        fill(v, 1, "https://evil.example.com/v1");
        act(v, &|s, w, cx| s.prov_accept(w, cx));
        let again = ent
            .read_with(v, |s, _| s.prov_confirm.clone())
            .expect("asks again for the new host");
        assert!(again.text.contains("https://evil.example.com") && again.token != asked.token);
        assert!(
            !std::fs::read_to_string(&file)
                .unwrap()
                .contains("evil.example.com")
        );
        act(v, &|s, w, cx| s.prov_accept(w, cx));
        assert!(
            std::fs::read_to_string(&file)
                .unwrap()
                .contains("{env:MY_GATEWAY_KEY}")
        );
        // Test connection of it shows what is sent and waits for the click
        act(v, &|s, _, cx| s.prov_test("gw", cx));
        ent.read_with(v, |s, _| {
            let (id, text, _) = s.prov_test_pending.clone().expect("waits for the click");
            assert_eq!(id, "gw");
            assert!(
                text.contains("the value of {env:MY_GATEWAY_KEY}")
                    && text.contains("https://evil.example.com")
            );
            assert!(s.model.as_ref().unwrap().prov_testing.is_none());
        });
        act(v, &|s, w, cx| s.prov_remove("gw", w, cx));
        // remove
        act(v, &|s, w, cx| s.prov_remove("acme", w, cx));
        ent.read_with(v, |s, _| {
            assert!(s.model.as_ref().unwrap().prov_entries.is_empty());
            assert_eq!(s.prov_editing, None);
        });
    }

    #[gpui::test]
    fn a_pasted_key_is_saved_by_consent_masked_revealed_briefly_and_bound(cx: &mut TestAppContext) {
        use super::keys::Slot;
        use synthesis_config::secrets::Secrets;
        const KEY: &str = "fake-ui-key-0123456789abcdefWXYZ";
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::apply(cx);
        });
        let dir = tempfile::tempdir().unwrap();
        let c = cfg(dir.path());
        let (home, file) = (c.home.clone(), c.home.join("synt.json"));
        let (ent, v) = cx.add_window_view(|window, cx| SettingsView::new(window, cx, Ok(c), 0.));
        v.simulate_resize(size(px(1000.), px(2400.)));
        // never the computer's own credential store
        v.update(|_, cx| {
            ent.update(cx, |s, _| {
                let none = Secrets::with_store(&home, Err("no session bus".into()));
                s.model.as_mut().unwrap().use_secrets(none);
            })
        });
        click(v, "nav-Models");
        let act =
            |v: &mut VisualTestContext,
             f: &dyn Fn(&mut SettingsView, &mut Window, &mut Context<SettingsView>)| {
                v.update(|w, cx| ent.update(cx, |s, cx| f(s, w, cx)));
                v.run_until_parked();
            };
        let url = |v: &mut VisualTestContext, text: &'static str| {
            v.update(|w, cx| {
                ent.update(cx, |s, cx| {
                    s.prov_in[1].update(cx, |st, cx| st.set_value(text, w, cx))
                })
            });
            v.run_until_parked();
        };
        let paste = |v: &mut VisualTestContext| {
            v.update(|w, cx| {
                ent.update(cx, |s, cx| {
                    s.keys
                        .input(Slot::Custom)
                        .update(cx, |st, cx| st.set_value(KEY, w, cx))
                })
            });
            v.run_until_parked();
        };
        act(v, &|s, w, cx| {
            s.prov_in[0].update(cx, |st, cx| st.set_value("acme", w, cx))
        });
        url(v, "https://llm.example.com/v1");
        paste(v);
        // no secure store: asked first, nothing written; cancel keeps it that way
        act(v, &|s, w, cx| s.prov_save(w, cx));
        assert!(v.debug_bounds("key-consent").is_some());
        assert!(!file.exists() && !home.join("secrets.json").exists());
        act(v, &|s, w, cx| s.escape(w, cx));
        assert!(v.debug_bounds("key-consent").is_none() && !file.exists());
        act(v, &|s, w, cx| s.prov_save(w, cx));
        click(v, "key-consent-yes");
        v.run_until_parked();
        let written = std::fs::read_to_string(&file).unwrap();
        assert!(
            written.contains("{secret:provider/acme/apiKey}") && !written.contains(KEY),
            "{written}"
        );
        ent.read_with(v, |s, cx| {
            assert_eq!(s.prov_error, None);
            assert!(
                s.keys.typed(Slot::Custom, cx).is_none(),
                "the field is emptied"
            );
            let m = s.model.as_ref().unwrap();
            let (state, _) = super::keys::key_state(m, "acme", m.prov_entries.first());
            assert_eq!(state, "Saved unencrypted on this computer, ends in WXYZ");
        });
        // the eye is under the fold of the 720-high popup: scroll to it and click it
        let eye = |v: &mut VisualTestContext| {
            let (at, area) = (b(v, "key-eye-custom"), b(v, "settings-scroll"));
            let off = area.center().y - at.center().y;
            v.update(|_, cx| {
                ent.update(cx, |s, cx| {
                    let now = s.scroll.offset();
                    s.scroll.set_offset(gpui::point(now.x, now.y + off));
                    cx.notify();
                })
            });
            v.run_until_parked();
            click(v, "key-eye-custom");
            v.run_until_parked();
        };
        // editing: dots, nothing revealed until the eye is pressed
        act(v, &|s, w, cx| s.prov_edit("acme", w, cx));
        assert!(v.debug_bounds("key-saved").is_some());
        assert!(v.debug_bounds("key-revealed-custom").is_none());
        eye(v);
        assert!(v.debug_bounds("key-revealed-custom").is_some());
        v.executor()
            .advance_clock(std::time::Duration::from_secs(21));
        v.run_until_parked();
        assert!(v.debug_bounds("key-revealed-custom").is_none(), "20 s");
        // leaving the window or Settings hides it too
        v.update(|w, _| w.activate_window());
        eye(v);
        assert!(v.debug_bounds("key-revealed-custom").is_some());
        v.deactivate_window();
        v.run_until_parked();
        assert!(v.debug_bounds("key-revealed-custom").is_none(), "window");
        v.update(|w, _| w.activate_window());
        v.run_until_parked();
        eye(v);
        assert!(v.debug_bounds("key-revealed-custom").is_some());
        paste(v);
        act(v, &|s, w, cx| s.leave(w, cx));
        assert!(v.debug_bounds("key-revealed-custom").is_none(), "closed");
        ent.read_with(v, |s, cx| {
            assert!(s.keys.typed(Slot::Custom, cx).is_none(), "left: wiped");
        });
        // saving the unchanged address keeps the key; another address needs it again
        act(v, &|s, w, cx| s.prov_save(w, cx));
        assert_eq!(ent.read_with(v, |s, _| s.prov_error.clone()), None);
        act(v, &|s, w, cx| s.prov_edit("acme", w, cx));
        url(v, "https://evil.example.com/v1");
        assert!(v.debug_bounds("key-enter-again").is_some());
        assert!(v.debug_bounds("key-saved").is_none());
        act(v, &|s, w, cx| s.prov_save(w, cx));
        assert_eq!(
            ent.read_with(v, |s, _| s.prov_error.clone()).as_deref(),
            Some(synthesis_app::provider_cfg::ENTER_AGAIN)
        );
        assert!(!std::fs::read_to_string(&file).unwrap().contains("evil"));
        // another tab drops what was typed
        paste(v);
        act(v, &|s, w, cx| s.step_tab(1, w, cx));
        ent.read_with(v, |s, cx| {
            assert!(s.keys.typed(Slot::Custom, cx).is_none(), "tab: wiped");
        });
        act(v, &|s, w, cx| s.step_tab(-1, w, cx));
        // a reply that arrives after Settings was left asks nothing
        act(v, &|s, w, cx| s.prov_clear(w, cx));
        act(v, &|s, w, cx| {
            s.prov_in[0].update(cx, |st, cx| st.set_value("late", w, cx))
        });
        url(v, "https://late.example.com/v1");
        paste(v);
        v.update(|w, cx| {
            ent.update(cx, |s, cx| {
                s.prov_save(w, cx);
                s.leave(w, cx);
            })
        });
        v.run_until_parked();
        assert!(v.debug_bounds("key-consent").is_none(), "late reply");
        assert!(
            !std::fs::read_to_string(&file)
                .unwrap()
                .contains("late.example")
        );
        // removing the provider asks, and by default takes its key along
        act(v, &|s, w, cx| s.prov_remove("acme", w, cx));
        click(v, "remove-yes");
        v.run_until_parked();
        let none = Secrets::with_store(&home, Err("x".into()));
        assert!(none.entries().unwrap().is_empty());
    }

    #[gpui::test]
    fn tabs_show_one_section_and_a_search_shows_all(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let v = open(cx, dir.path(), 1000., 800.);
        // Appearance: opacity and blur, not the memory rows
        click(v, "nav-Appearance");
        assert!(v.debug_bounds("row-synt.tui.opacity").is_some());
        assert!(v.debug_bounds("row-synt.tui.blur").is_some());
        assert!(v.debug_bounds("row-synt.memory.enabled").is_none());
        click(v, "nav-Memory");
        assert!(v.debug_bounds("row-synt.memory.enabled").is_some());
        assert!(v.debug_bounds("row-synt.tui.opacity").is_none());
    }

    #[gpui::test]
    fn closing_mid_drag_or_a_failed_write_puts_the_window_back_to_the_file(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::apply(cx);
        });
        let dir = tempfile::tempdir().unwrap();
        let c = cfg(dir.path());
        let (ent, v) = cx.add_window_view(|window, cx| SettingsView::new(window, cx, Ok(c), 0.));
        v.simulate_resize(size(px(900.), px(700.)));
        let seen = std::rc::Rc::new(std::cell::RefCell::new(vec![]));
        v.update(|window, cx| {
            let s = seen.clone();
            cx.subscribe(&ent, move |_, a: &Applied, _| {
                s.borrow_mut().push(a.0.opacity)
            })
            .detach();
            ent.update(cx, |s, cx| {
                s.apply("synt.tui.opacity", Change::Text("80".into()), window, cx);
                // a drag, then the popup closes before the thumb is released
                s.preview("synt.tui.opacity", 40, cx);
                s.close(window, cx);
                // a write that fails (the file is not JSON): the preview is undone and the row says why
                std::fs::write(dir.path().join("home/settings.json"), "{ nope").unwrap();
                s.model.as_mut().unwrap().store.reload();
                s.preview("synt.tui.opacity", 35, cx);
                s.apply("synt.tui.opacity", Change::Text("35".into()), window, cx);
            })
        });
        // 80 saved, 40 previewed, back to 80 on close, 35 previewed, then the file's value again (100: unreadable file)
        assert_eq!(*seen.borrow(), vec![80, 40, 80, 35, 100]);
        ent.read_with(v, |s, _| {
            let m = s.model().unwrap();
            assert!(m.errors.contains_key("synt.tui.opacity"));
        });
    }

    #[gpui::test]
    fn escape_cancels_a_confirmation_first_then_closes(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::apply(cx);
        });
        let dir = tempfile::tempdir().unwrap();
        let c = cfg(dir.path());
        let (ent, v) = cx.add_window_view(|window, cx| SettingsView::new(window, cx, Ok(c), 0.));
        v.simulate_resize(size(px(900.), px(700.)));
        let closed = std::rc::Rc::new(std::cell::Cell::new(0));
        v.update(|window, cx| {
            let n = closed.clone();
            cx.subscribe(&ent, move |_, _: &Close, _| n.set(n.get() + 1))
                .detach();
            ent.update(cx, |s, cx| {
                s.focus(window, cx);
                s.apply("synt.memory.reflection", Change::Bool(true), window, cx)
            })
        });
        v.run_until_parked();
        assert!(v.debug_bounds("confirm").is_some());
        v.simulate_keystrokes("escape");
        assert!(
            v.debug_bounds("confirm").is_none(),
            "the dialog is cancelled"
        );
        assert_eq!(closed.get(), 0, "and the popup stays");
        v.simulate_keystrokes("escape");
        assert_eq!(closed.get(), 1);
    }

    #[gpui::test]
    fn a_saved_tui_key_is_applied_live_and_a_session_key_asks_for_a_restart(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::apply(cx);
        });
        let dir = tempfile::tempdir().unwrap();
        let c = cfg(dir.path());
        let (ent, v) = cx.add_window_view(|window, cx| SettingsView::new(window, cx, Ok(c), 0.));
        v.simulate_resize(size(px(900.), px(700.)));
        let seen = std::rc::Rc::new(std::cell::RefCell::new(vec![]));
        let restarts = std::rc::Rc::new(std::cell::Cell::new(0));
        v.update(|window, cx| {
            let (s, r) = (seen.clone(), restarts.clone());
            cx.subscribe(&ent, move |_, a: &Applied, _| s.borrow_mut().push(a.0))
                .detach();
            cx.subscribe(&ent, move |_, _: &Restart, _| r.set(r.get() + 1))
                .detach();
            ent.update(cx, |s, cx| {
                s.apply("synt.tui.opacity", Change::Text("60".into()), window, cx);
                s.apply("synt.tui.motion", Change::Bool(false), window, cx);
                // a drag shows the value without writing it
                s.preview("synt.tui.opacity", 45, cx);
                s.apply("synt.memory.enabled", Change::Bool(false), window, cx);
            })
        });
        let seen = seen.borrow().clone();
        assert_eq!(seen.len(), 3, "the memory key is not a window setting");
        assert_eq!((seen[0].opacity, seen[0].motion), (60, true));
        assert_eq!((seen[1].opacity, seen[1].motion), (60, false));
        assert_eq!((seen[2].opacity, seen[2].motion), (45, false));
        let on_disk = synthesis_settings::read_user_ui(&dir.path().join("home"), "tui").0;
        assert_eq!(on_disk.opacity, 60, "the preview wrote nothing");
        // the memory change waits for a session: the banner has a working button. Clicking only asks the shell:
        // nothing is cleared and the popup stays until the shell says the session was restarted
        v.run_until_parked();
        click(v, "restart-session");
        assert_eq!(restarts.get(), 1);
        ent.read_with(v, |s, _| {
            assert_eq!(s.model().unwrap().restart_pending(), 1)
        });
        // the shell refuses (a task is running): the button is off and says why
        v.update(|_, cx| {
            ent.update(cx, |s, cx| {
                s.set_restart_block(Some("a task is running".into()), cx)
            })
        });
        v.run_until_parked();
        assert!(v.debug_bounds("restart-blocked").is_some());
        assert!(
            v.debug_bounds("restart-session").is_none(),
            "no live button"
        );
        // the new session is live: now the badge goes
        v.update(|_, cx| ent.update(cx, |s, cx| s.restarted(cx)));
        ent.read_with(v, |s, _| {
            assert_eq!(s.model().unwrap().restart_pending(), 0)
        });
    }

    #[gpui::test]
    fn confirm_dialog_shows_the_reason_and_fits(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::apply(cx);
        });
        let dir = tempfile::tempdir().unwrap();
        let c = cfg(dir.path());
        let (ent, v) = cx.add_window_view(|window, cx| SettingsView::new(window, cx, Ok(c), 0.));
        v.simulate_resize(size(px(480.), px(700.)));
        v.update(|window, cx| {
            ent.update(cx, |s, cx| {
                s.apply("synt.memory.reflection", Change::Bool(true), window, cx)
            })
        });
        v.run_until_parked();
        let (d, p) = (b(v, "confirm"), b(v, "settings-panel"));
        assert!(d.origin.x >= p.origin.x && d.right() <= p.right() + px(0.5));
        ent.read_with(v, |s, _| {
            assert!(
                s.model()
                    .unwrap()
                    .pending
                    .as_ref()
                    .unwrap()
                    .reason
                    .starts_with("This sends")
            );
        });
        // cancelling closes it and writes nothing
        v.update(|window, cx| ent.update(cx, |s, cx| s.confirm(false, window, cx)));
        v.run_until_parked();
        assert!(v.debug_bounds("confirm").is_none());
        assert!(!dir.path().join("home/settings.json").exists());
    }

    #[gpui::test]
    fn an_allow_rule_is_built_by_a_tool_button_and_saved_only_after_the_dialog(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::apply(cx);
        });
        let dir = tempfile::tempdir().unwrap();
        let c = cfg(dir.path());
        let file = c.home.join("settings.json");
        let (ent, v) = cx.add_window_view(|window, cx| SettingsView::new(window, cx, Ok(c), 0.));
        v.simulate_resize(size(px(1000.), px(900.)));
        click(v, "nav-Permissions");
        v.update(|window, cx| {
            ent.update(cx, |s, cx| {
                s.inputs["permissions.allow"]
                    .update(cx, |i, cx| i.set_value("npm test", window, cx))
            })
        });
        v.run_until_parked();
        click(v, "tool-permissions.allow-0");
        let typed = ent.read_with(v, |s, cx| {
            s.inputs["permissions.allow"].read(cx).value().to_string()
        });
        assert_eq!(typed, "Bash(npm test)");
        v.simulate_keystrokes("enter");
        v.run_until_parked();
        assert!(v.debug_bounds("confirm-detail").is_some());
        assert!(!file.exists(), "nothing is written before the answer");
        click(v, "confirm-yes-button");
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("Bash(npm test)"), "{text}");
        ent.read_with(v, |s, cx| {
            assert_eq!(s.inputs["permissions.allow"].read(cx).value(), "")
        });
    }

    #[gpui::test]
    fn an_mcp_server_with_a_pasted_key_is_saved_only_after_its_command_was_shown(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::apply(cx);
        });
        let dir = tempfile::tempdir().unwrap();
        let c = cfg(dir.path());
        let home = c.home.clone();
        let secrets =
            synthesis_config::secrets::Secrets::with_store(&home, Err("no session bus".into()));
        let (ent, v) = cx.add_window_view(|window, cx| SettingsView::new(window, cx, Ok(c), 0.));
        v.simulate_resize(size(px(1000.), px(900.)));
        click(v, "nav-Mcp");
        v.update(|window, cx| {
            ent.update(cx, |s, cx| {
                s.model.as_mut().unwrap().use_secrets(secrets.clone());
                for (input, text) in [
                    (&s.mcp.name, "docs"),
                    (&s.mcp.command, "npx"),
                    (&s.mcp.key, "DOCS_TOKEN"),
                    (&s.mcp.value, "fake-mcp-token-0123456789"),
                ] {
                    input.update(cx, |i, cx| i.set_value(text, window, cx));
                }
                s.mcp_ask_save(window, cx);
            })
        });
        v.run_until_parked();
        assert!(v.debug_bounds("mcp-ask-preview").is_some());
        // a definition that fits asks for no scrolling once it was laid out (tests have no frame
        // loop: the next frame is delivered by hand)
        v.update(|window, cx| window.simulate_next_frame(cx));
        v.run_until_parked();
        assert!(v.debug_bounds("read-more").is_none());
        ent.read_with(v, |s, cx| {
            let ask = s.mcp.ask.as_ref().unwrap();
            assert!(ask.preview.contains(r#"program: "npx""#), "{}", ask.preview);
            assert!(ask.preview.starts_with("sandbox: on"), "{}", ask.preview);
            assert!(ask.preview.contains("private folder"), "{}", ask.preview);
            assert!(!ask.preview.contains("fake-mcp-token"));
            // the typed value left the input
            assert_eq!(s.mcp.value.read(cx).value(), "");
        });
        assert!(!home.join("synt.json").exists());
        // no secure store: a second question, still nothing written
        click(v, "mcp-ask-yes");
        v.run_until_parked();
        assert!(!home.join("synt.json").exists() && secrets.entries().unwrap().is_empty());
        click(v, "mcp-ask-yes");
        v.run_until_parked();
        let file = std::fs::read_to_string(home.join("synt.json")).unwrap();
        assert!(file.contains("{secret:mcp/docs/env/DOCS_TOKEN}"), "{file}");
        assert!(!file.contains("fake-mcp-token"));
        // leaving the section drops a pasted value that was not saved
        v.update(|window, cx| {
            ent.update(cx, |s, cx| {
                s.mcp
                    .key
                    .update(cx, |i, cx| i.set_value("OTHER", window, cx));
                s.mcp
                    .value
                    .update(cx, |i, cx| i.set_value("fake-other-value-123", window, cx));
                assert!(s.mcp_add_secret(window, cx));
                s.set_tab(Nav::Appearance, window, cx);
                assert!(s.mcp.pasted.is_empty() && s.mcp.ask.is_none());
            })
        });
    }

    #[gpui::test]
    fn a_long_definition_must_be_scrolled_to_its_end_before_it_is_saved(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::apply(cx);
        });
        let dir = tempfile::tempdir().unwrap();
        let c = cfg(dir.path());
        let home = c.home.clone();
        let (ent, v) = cx.add_window_view(|window, cx| SettingsView::new(window, cx, Ok(c), 0.));
        v.simulate_resize(size(px(1000.), px(800.)));
        click(v, "nav-Mcp");
        let args: Vec<String> = (0..60).map(|i| format!("--flag-{i}")).collect();
        v.update(|window, cx| {
            ent.update(cx, |s, cx| {
                for (input, text) in [(&s.mcp.name, "long"), (&s.mcp.command, "npx")] {
                    input.update(cx, |i, cx| i.set_value(text, window, cx));
                }
                let text = args.join("\n");
                s.mcp.args.update(cx, |i, cx| i.set_value(text, window, cx));
                s.mcp_ask_save(window, cx);
            })
        });
        v.run_until_parked();
        // the last argument is there, below what shows
        ent.read_with(v, |s, _| {
            let shown = &s.mcp.ask.as_ref().unwrap().preview;
            assert!(
                shown.ends_with("argument 60 of 60: \"--flag-59\""),
                "{shown}"
            );
            assert!(s.unread() > 40, "{}", s.unread());
        });
        assert!(v.debug_bounds("read-more").is_some());
        let (popup, yes) = (b(v, "settings-panel"), b(v, "mcp-ask-yes"));
        assert!(yes.bottom() <= popup.bottom(), "the buttons stay on screen");
        click(v, "mcp-ask-yes");
        v.run_until_parked();
        assert!(!home.join("synt.json").exists());
        ent.read_with(v, |s, _| assert!(s.mcp.ask.is_some()));
        v.update(|_, cx| {
            ent.update(cx, |s, cx| {
                let end = s.read.1.max_offset().y;
                s.read.1.set_offset(gpui::point(px(0.), -end));
                cx.notify();
            })
        });
        v.run_until_parked();
        assert!(v.debug_bounds("read-more").is_none());
        click(v, "mcp-ask-yes");
        v.run_until_parked();
        assert!(home.join("synt.json").exists());
    }

    #[gpui::test]
    fn a_long_hook_is_read_to_its_end_then_saved_and_checks_and_notify_ask(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::apply(cx);
        });
        let dir = tempfile::tempdir().unwrap();
        let c = cfg(dir.path());
        let file = c.home.join("settings.json");
        let (ent, v) = cx.add_window_view(|window, cx| SettingsView::new(window, cx, Ok(c), 0.));
        v.simulate_resize(size(px(1000.), px(900.)));
        click(v, "nav-Hooks");
        let long = format!("logger {}", "word ".repeat(400));
        v.update(|window, cx| {
            ent.update(cx, |s, cx| {
                s.editors
                    .command
                    .update(cx, |i, cx| i.set_value(long.clone(), window, cx));
                s.hook_save(window, cx);
            })
        });
        v.run_until_parked();
        v.update(|window, cx| window.simulate_next_frame(cx));
        v.run_until_parked();
        assert!(v.debug_bounds("read-more").is_some());
        click(v, "confirm-yes-button");
        assert!(!file.exists(), "clipped: not confirmable");
        v.update(|_, cx| {
            ent.update(cx, |s, cx| {
                let end = s.read.1.max_offset().y;
                s.read.1.set_offset(gpui::point(px(0.), -end));
                cx.notify();
            })
        });
        v.run_until_parked();
        click(v, "confirm-yes-button");
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(
            text.contains("PreToolUse") && text.contains("logger word"),
            "{text}"
        );
        ent.read_with(v, |s, cx| {
            assert_eq!(s.editors.command.read(cx).value(), "")
        });
        click(v, "nav-Execution");
        v.update(|window, cx| {
            ent.update(cx, |s, cx| {
                s.editors
                    .check_command
                    .update(cx, |i, cx| i.set_value("cargo test", window, cx));
                s.check_save(window, cx);
                assert!(s.model.as_ref().unwrap().pending.is_some());
                s.confirm(false, window, cx);
            })
        });
        assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
        v.update(|window, cx| {
            ent.update(cx, |s, cx| {
                s.set_tab(Nav::Notifications, window, cx);
                s.editors
                    .notify_command
                    .update(cx, |i, cx| i.set_value("./here", window, cx));
                s.notify_save(window, cx);
                let m = s.model.as_ref().unwrap();
                assert!(m.pending.is_none() && m.errors["synt.notify"].contains("workspace"));
            })
        });
        assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
    }

    #[gpui::test]
    fn a_browser_login_is_saved_by_consent_as_a_reference_and_its_value_never_shown(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::apply(cx);
        });
        const VALUE: &str = "fake-login-value-0123456789";
        let dir = tempfile::tempdir().unwrap();
        let c = cfg(dir.path());
        let home = c.home.clone();
        let secrets =
            synthesis_config::secrets::Secrets::with_store(&home, Err("no session bus".into()));
        let (ent, v) = cx.add_window_view(|window, cx| SettingsView::new(window, cx, Ok(c), 0.));
        v.simulate_resize(size(px(1000.), px(900.)));
        click(v, "nav-Browser");
        v.update(|window, cx| {
            ent.update(cx, |s, cx| {
                s.model.as_mut().unwrap().use_secrets(secrets.clone());
                let b = &s.editors.browser;
                let (name, origins, value) = (b.name.clone(), b.origins.clone(), b.value.clone());
                name.update(cx, |i, cx| i.set_value("acme", window, cx));
                origins.update(cx, |i, cx| i.set_value("https://app.acme.com", window, cx));
                value.update(cx, |i, cx| i.set_value(VALUE, window, cx));
                s.login_save(window, cx);
                let detail = s.model.as_ref().unwrap().pending.as_ref().unwrap();
                let detail = detail.detail.clone().unwrap();
                assert!(detail.contains("https://app.acme.com") && !detail.contains(VALUE));
            })
        });
        v.run_until_parked();
        v.update(|window, cx| window.simulate_next_frame(cx));
        v.run_until_parked();
        let file = home.join("settings.json");
        assert!(!file.exists() && secrets.entries().unwrap().is_empty());
        // no secure store: a second question, still nothing written
        click(v, "confirm-yes-button");
        v.run_until_parked();
        assert!(!file.exists() && secrets.entries().unwrap().is_empty());
        v.update(|window, cx| window.simulate_next_frame(cx));
        v.run_until_parked();
        click(v, "confirm-yes-button");
        v.run_until_parked();
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("{secret:browser/acme}") && !text.contains(VALUE));
        assert!(secrets.entry("browser/acme").is_some());
        ent.read_with(v, |s, cx| {
            assert_eq!(s.editors.browser.value.read(cx).value(), "");
        });
        // removing it deletes the saved value too
        let old: serde_json::Value = serde_json::from_str(&text).unwrap();
        let old = old["synt"]["browser"]["secrets"]["acme"].clone();
        v.update(|window, cx| {
            ent.update(cx, |s, cx| {
                let c = synthesis_settings_ui::Compound::Login {
                    old: Some(("acme".into(), old.clone())),
                    new: None,
                    pasted: false,
                };
                s.ask_compound(c, window, cx);
                s.confirm(true, window, cx);
                // the short question was not laid out yet: nothing happened
                assert!(s.model.as_ref().unwrap().pending.is_some());
            })
        });
        v.run_until_parked();
        v.update(|window, cx| window.simulate_next_frame(cx));
        v.run_until_parked();
        click(v, "confirm-yes-button");
        v.run_until_parked();
        assert!(secrets.entries().unwrap().is_empty());
    }

    #[gpui::test]
    fn a_long_command_without_blanks_is_wrapped_and_read_to_its_end(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::apply(cx);
        });
        let dir = tempfile::tempdir().unwrap();
        let c = cfg(dir.path());
        let file = c.home.join("settings.json");
        let (ent, v) = cx.add_window_view(|window, cx| SettingsView::new(window, cx, Ok(c), 0.));
        v.simulate_resize(size(px(1000.), px(900.)));
        click(v, "nav-Hooks");
        let long = format!("x{}", "a".repeat(4000));
        v.update(|window, cx| {
            ent.update(cx, |s, cx| {
                s.editors
                    .command
                    .update(cx, |i, cx| i.set_value(long.clone(), window, cx));
                s.hook_save(window, cx);
            })
        });
        v.run_until_parked();
        v.update(|window, cx| window.simulate_next_frame(cx));
        v.run_until_parked();
        // the one word takes many lines of the box: nothing runs off its side unread
        ent.read_with(v, |s, _| assert!(s.unread() > 20, "{}", s.unread()));
        click(v, "confirm-yes-button");
        assert!(!file.exists());
        // the same detail asked for another reason is read again
        v.update(|_, cx| {
            ent.update(cx, |s, cx| {
                let end = s.read.1.max_offset().y;
                s.read.1.set_offset(gpui::point(px(0.), -end));
                cx.notify();
            })
        });
        v.run_until_parked();
        ent.read_with(v, |s, _| assert_eq!(s.unread(), 0));
        v.update(|_, cx| {
            ent.update(cx, |s, cx| {
                let p = s.model.as_mut().unwrap().pending.as_mut().unwrap();
                p.reason = "Something else".into();
                cx.notify();
            })
        });
        v.run_until_parked();
        ent.read_with(v, |s, _| assert!(s.unread() > 0));
    }

    #[gpui::test]
    fn a_login_cancelled_while_it_is_saved_leaves_no_value(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::apply(cx);
        });
        let dir = tempfile::tempdir().unwrap();
        let c = cfg(dir.path());
        let home = c.home.clone();
        let mock = keyring_core::mock::Store::new().unwrap();
        let secrets = synthesis_config::secrets::Secrets::with_store(&home, Ok(mock));
        let (ent, v) = cx.add_window_view(|window, cx| SettingsView::new(window, cx, Ok(c), 0.));
        v.simulate_resize(size(px(1000.), px(900.)));
        click(v, "nav-Browser");
        let ask = |s: &mut SettingsView, window: &mut Window, cx: &mut Context<SettingsView>| {
            let b = &s.editors.browser;
            let (name, origins, value) = (b.name.clone(), b.origins.clone(), b.value.clone());
            name.update(cx, |i, cx| i.set_value("acme", window, cx));
            origins.update(cx, |i, cx| i.set_value("https://app.acme.com", window, cx));
            value.update(cx, |i, cx| {
                i.set_value("fake-login-value-0123456789", window, cx)
            });
            s.login_save(window, cx);
            s.model.as_ref().unwrap().pending.as_ref().unwrap();
        };
        v.update(|window, cx| {
            ent.update(cx, |s, cx| {
                s.model.as_mut().unwrap().use_secrets(secrets.clone());
                ask(s, window, cx);
            })
        });
        let frame = |v: &mut VisualTestContext| {
            v.run_until_parked();
            v.update(|window, cx| window.simulate_next_frame(cx));
            v.run_until_parked();
        };
        frame(v);
        // yes, then cancelled before the store answered
        v.update(|window, cx| {
            ent.update(cx, |s, cx| {
                s.confirm(true, window, cx);
                s.confirm(false, window, cx);
            })
        });
        frame(v);
        assert!(secrets.entries().unwrap().is_empty());
        assert!(!home.join("settings.json").exists());
        // the file changed under the question: the store is not touched
        v.update(|window, cx| ent.update(cx, |s, cx| ask(s, window, cx)));
        frame(v);
        std::fs::write(
            home.join("settings.json"),
            r#"{"synt":{"browser":{"secrets":{"acme":{}}}}}"#,
        )
        .unwrap();
        v.update(|window, cx| ent.update(cx, |s, cx| s.confirm(true, window, cx)));
        frame(v);
        assert!(secrets.entries().unwrap().is_empty());
        ent.read_with(v, |s, _| {
            let m = s.model.as_ref().unwrap();
            assert!(m.pending.is_none() && m.errors.contains_key("synt.browser.secrets"));
        });
    }

    #[test]
    fn a_tool_button_wraps_what_is_typed() {
        for (tool, typed, rule) in [
            ("Bash", "", "Bash()"),
            ("Read", "Bash(./src/**)", "Read(./src/**)"),
            (
                "WebFetch",
                "domain:example.com",
                "WebFetch(domain:example.com)",
            ),
            ("mcp__", "mcp__github__*", "mcp__github__*"),
            ("mcp__", "github", "mcp__github__*"),
            ("Bash", "echo (a)", "Bash(echo (a))"),
            ("Bash", "echo $(date)", "Bash(echo $(date))"),
        ] {
            assert_eq!(rule_for(tool, typed), rule);
        }
    }

    #[gpui::test]
    fn a_panel_toggle_reaches_the_tui_view_at_once(cx: &mut TestAppContext) {
        let _g = crate::theme::opacity_guard();
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::apply(cx);
        });
        let dir = tempfile::tempdir().unwrap();
        let c = cfg(dir.path());
        let (ent, v) = cx.add_window_view(|window, cx| SettingsView::new(window, cx, Ok(c), 0.));
        let seen = std::rc::Rc::new(std::cell::Cell::new(None));
        let s2 = seen.clone();
        v.update(|window, cx| {
            cx.subscribe(&ent, move |_, ev: &Applied, _| s2.set(Some(ev.0)))
                .detach();
            ent.update(cx, |s, cx| {
                s.apply("synt.tui.panels.usage", Change::Bool(false), window, cx)
            });
        });
        let t: synthesis_settings::UiSettings = seen.get().expect("Applied emitted");
        let h = hidden_from(&t);
        assert!(h.usage && !h.session);
        assert!(dir.path().join("home/settings.json").exists());
    }

    #[gpui::test]
    fn an_env_key_is_imported_after_the_dialog_and_removal_asks_about_it(cx: &mut TestAppContext) {
        use synthesis_config::secrets::Secrets;
        const KEY: &str = "fake-import-key-0123456789abcdefWXYZ";
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::apply(cx);
        });
        let dir = tempfile::tempdir().unwrap();
        let mut c = cfg(dir.path());
        let home = c.home.clone();
        c.env = Env::from_pairs([
            ("HOME", home.to_string_lossy().into_owned()),
            ("SYNT_HOME", home.to_string_lossy().into_owned()),
            ("SYNT_GW", KEY.to_string()),
        ]);
        let write = || {
            std::fs::write(
                home.join("synt.json"),
                serde_json::json!({"$schema": synthesis_config::SCHEMA_V1, "providers": {"gw": {
                    "type": "openai", "baseURL": "https://gw.example.com/v1",
                    "apiKey": "{env:SYNT_GW}"}}})
                .to_string(),
            )
            .unwrap()
        };
        write();
        let (ent, v) = cx.add_window_view(|window, cx| SettingsView::new(window, cx, Ok(c), 0.));
        v.simulate_resize(size(px(1000.), px(900.)));
        // never the computer's store: none here, so only the consented file takes a key
        let secrets = Secrets::with_store(&home, Err("test".into()));
        v.update(|_, cx| {
            ent.update(cx, |s, cx| {
                let m = s.model.as_mut().unwrap();
                m.use_secrets(secrets.clone());
                m.reload();
                cx.notify();
            })
        });
        v.run_until_parked();
        let plan = ent.read_with(v, |s, _| {
            s.model.as_ref().unwrap().imports["gw"].clone().unwrap()
        });
        assert!(v.debug_bounds("import-gw").is_some());
        v.update(|_, cx| {
            ent.update(cx, |s, cx| {
                s.keys.import_ask = Some(("gw".into(), plan));
                cx.notify();
            })
        });
        v.run_until_parked();
        // nothing is stored by showing the question
        assert!(secrets.entries().unwrap().is_empty());
        click(v, "import-yes");
        v.run_until_parked();
        assert!(secrets.entries().unwrap().is_empty());
        click(v, "key-consent-yes");
        v.run_until_parked();
        let file = || std::fs::read_to_string(home.join("synt.json")).unwrap();
        assert!(file().contains("{secret:provider/gw/apiKey}") && !file().contains(KEY));
        assert_eq!(secrets.entries().unwrap().len(), 1);
        ent.read_with(v, |s, _| {
            assert!(s.model.as_ref().unwrap().imports.is_empty())
        });
        // removing asks about the saved key; switched off, the key stays
        let remove = |v: &mut VisualTestContext| {
            v.update(|w, cx| ent.update(cx, |s, cx| s.prov_remove("gw", w, cx)));
            v.run_until_parked();
        };
        remove(v);
        assert!(file().contains("\"gw\""));
        click(v, "remove-keys");
        v.run_until_parked();
        click(v, "remove-yes");
        v.run_until_parked();
        assert!(!file().contains("\"gw\""));
        assert_eq!(secrets.entries().unwrap().len(), 1);
        // the default takes it along
        write();
        remove(v);
        click(v, "remove-yes");
        v.run_until_parked();
        assert!(secrets.entries().unwrap().is_empty());
    }

    #[gpui::test]
    fn a_file_edited_outside_is_read_again_and_a_missing_one_can_be_started(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::apply(cx);
        });
        let dir = tempfile::tempdir().unwrap();
        let c = cfg(dir.path());
        let home = c.home.clone();
        let (ent, v) = cx.add_window_view(|window, cx| SettingsView::new(window, cx, Ok(c), 0.));
        v.update(|w, cx| {
            ent.update(cx, |s, cx| {
                let m = s.model.as_ref().unwrap();
                let p = m.ensure_file("synt.json").unwrap();
                assert!(
                    std::fs::read_to_string(&p)
                        .unwrap()
                        .contains(synthesis_config::SCHEMA_V1)
                );
                std::fs::write(
                    home.join("settings.json"),
                    r#"{"synt":{"budget":{"max_turns":7}}}"#,
                )
                .unwrap();
                // an existing file is never replaced
                m.ensure_file("settings.json").unwrap();
                s.reload_from_disk(w, cx);
                assert_eq!(
                    s.inputs["synt.budget.max_turns"].read(cx).value().as_ref(),
                    "7"
                );
            })
        });
    }

    #[gpui::test]
    fn model_choices_are_written_picked_and_errors_name_the_field(cx: &mut TestAppContext) {
        use super::models_ui::Field;
        use synthesis_app::model_cfg::Edit as ModelEdit;
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::apply(cx);
        });
        let dir = tempfile::tempdir().unwrap();
        let c = cfg(dir.path());
        let home = c.home.clone();
        std::fs::write(
            home.join("synt.json"),
            serde_json::json!({"$schema": synthesis_config::SCHEMA_V1, "providers": {"acme": {
                "type": "openai", "baseURL": "https://llm.example.com/v1",
                "apiKey": "{env:SYNT_ACME}", "models": ["big", "small"]}}})
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            home.join("state.json"),
            r#"{"model":"acme/old","effort":"low"}"#,
        )
        .unwrap();
        let (ent, v) = cx.add_window_view(|window, cx| SettingsView::new(window, cx, Ok(c), 0.));
        v.simulate_resize(size(px(1000.), px(900.)));
        v.run_until_parked();
        let act =
            |v: &mut VisualTestContext,
             f: &dyn Fn(&mut SettingsView, &mut Window, &mut Context<SettingsView>)| {
                v.update(|w, cx| ent.update(cx, |s, cx| f(s, w, cx)));
                v.run_until_parked();
            };
        // the editors sit under the providers: scroll to an element before clicking it
        let reach = |v: &mut VisualTestContext, sel: &'static str| {
            let (at, area) = (b(v, sel), b(v, "settings-scroll"));
            let off = area.center().y - at.center().y;
            v.update(|_, cx| {
                ent.update(cx, |s, cx| {
                    let now = s.scroll.offset();
                    s.scroll.set_offset(gpui::point(now.x, now.y + off));
                    cx.notify();
                })
            });
            v.run_until_parked();
            click(v, sel);
            v.run_until_parked();
        };
        let json = || -> serde_json::Value {
            serde_json::from_str(&std::fs::read_to_string(home.join("synt.json")).unwrap()).unwrap()
        };
        reach(v, "pick-Default");
        reach(v, "opt-Default-0");
        assert_eq!(json()["model"], "acme/big");
        // the model of /model still wins until the person says otherwise
        reach(v, "use-default-model");
        let state = std::fs::read_to_string(home.join("state.json")).unwrap();
        assert!(!state.contains("acme/old") && state.contains("low"));
        // a refused value stays in the box, names the field and is not written
        act(v, &|s, w, cx| {
            s.set_text_for_test(Field::MaxTokens, "lots", w, cx);
            s.commit_model(Field::MaxTokens, w, cx);
        });
        assert!(v.debug_bounds("models-error").is_some());
        ent.read_with(v, |s, cx| {
            assert!(
                s.models
                    .error
                    .as_ref()
                    .unwrap()
                    .starts_with("max output tokens")
            );
            assert_eq!(
                s.models.input(Field::MaxTokens).read(cx).value().as_ref(),
                "lots"
            );
        });
        assert!(json().get("maxTokens").is_none());
        for (field, model) in [
            (Field::Fallback, "acme/small"),
            (Field::Fallback, "acme/big"),
        ] {
            act(v, &|s, w, cx| s.set_text_for_test(field, model, w, cx));
            reach(v, "fallback-add");
        }
        reach(v, "fallback-up-1");
        assert_eq!(
            json()["fallback"],
            serde_json::json!(["acme/big", "acme/small"])
        );
        act(v, &|s, _, cx| {
            assert!(s.edit_models(ModelEdit::Alias("opus".into(), "acme/big".into()), cx));
        });
        assert_eq!(json()["aliases"]["opus"], "acme/big");
        ent.read_with(v, |s, _| {
            assert!(s.model.as_ref().unwrap().restart_pending() > 0)
        });
        // a price asks first; cancelled it writes nothing, confirmed it writes the row
        act(v, &|s, w, cx| {
            for (f, t) in [
                (Field::PriceModel, "acme/big"),
                (Field::PriceIn, "1.5"),
                (Field::PriceOut, "6"),
            ] {
                s.set_text_for_test(f, t, w, cx);
            }
        });
        reach(v, "price-add");
        assert!(v.debug_bounds("confirm").is_some());
        assert!(!home.join("settings.json").exists());
        act(v, &|s, w, cx| s.confirm(true, w, cx));
        let settings = std::fs::read_to_string(home.join("settings.json")).unwrap();
        assert!(
            settings.contains("acme/big") && settings.contains("1.5"),
            "{settings}"
        );
        // without an output price the field is named and nothing changes
        act(v, &|s, w, cx| {
            s.set_text_for_test(Field::PriceModel, "acme/small", w, cx);
            s.set_text_for_test(Field::PriceIn, "1", w, cx);
        });
        reach(v, "price-add");
        ent.read_with(v, |s, _| {
            assert!(s.models.error.as_ref().unwrap().contains("output_per_mtok"));
            assert!(s.model.as_ref().unwrap().pending.is_none());
        });
    }

    #[gpui::test]
    fn a_header_value_is_pasted_saved_and_the_auth_header_chosen(cx: &mut TestAppContext) {
        use super::keys::Slot;
        use synthesis_config::secrets::Secrets;
        const VALUE: &str = "fake-gate-value-0123456789abcdef";
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::apply(cx);
        });
        let dir = tempfile::tempdir().unwrap();
        let c = cfg(dir.path());
        let home = c.home.clone();
        let (ent, v) = cx.add_window_view(|window, cx| SettingsView::new(window, cx, Ok(c), 0.));
        v.simulate_resize(size(px(1000.), px(900.)));
        // no OS store, so that nothing (the doctor thread included) looks for an entry in the
        // computer's own: the value goes to the consented file
        let secrets = Secrets::with_store(&home, Err("test".into()));
        let act =
            |v: &mut VisualTestContext,
             f: &dyn Fn(&mut SettingsView, &mut Window, &mut Context<SettingsView>)| {
                v.update(|w, cx| ent.update(cx, |s, cx| f(s, w, cx)));
                v.run_until_parked();
            };
        act(v, &|s, _, _| {
            s.model.as_mut().unwrap().use_secrets(secrets.clone())
        });
        act(v, &|s, w, cx| {
            for (i, text) in ["gate", "https://gw.example.com/v1"].iter().enumerate() {
                s.prov_in[i].update(cx, |st, cx| st.set_value(*text, w, cx));
            }
            s.prov_auth = "x-api-key";
            s.prov_header_name
                .update(cx, |st, cx| st.set_value("X-Gate", w, cx));
            s.keys
                .input(Slot::Header)
                .update(cx, |st, cx| st.set_value(VALUE, w, cx));
            s.prov_save(w, cx);
        });
        click(v, "key-consent-yes");
        v.run_until_parked();
        assert_eq!(ent.read_with(v, |s, _| s.prov_error.clone()), None);
        let file = || std::fs::read_to_string(home.join("synt.json")).unwrap();
        assert!(file().contains("{secret:provider/gate/header/X-Gate}"));
        assert!(file().contains("x-api-key") && !file().contains(VALUE));
        assert_eq!(
            secrets
                .reveal("provider/gate/header/X-Gate")
                .unwrap()
                .expose(),
            VALUE
        );
        // editing: the saved header is a row, not text; saving again keeps it
        act(v, &|s, w, cx| s.prov_edit("gate", w, cx));
        ent.read_with(v, |s, cx| {
            assert_eq!(s.keys.saved_headers, ["X-Gate"]);
            assert_eq!(s.prov_headers.read(cx).value().as_ref(), "");
            assert_eq!(s.prov_auth, "x-api-key");
            assert!(s.keys.typed(Slot::Header, cx).is_none());
        });
        act(v, &|s, w, cx| s.prov_save(w, cx));
        assert_eq!(ent.read_with(v, |s, _| s.prov_error.clone()), None);
        assert!(file().contains("{secret:provider/gate/header/X-Gate}"));
        // a value without a name, or two pasted secrets at once, are not saved
        act(v, &|s, w, cx| {
            s.prov_edit("gate", w, cx);
            s.keys
                .input(Slot::Header)
                .update(cx, |st, cx| st.set_value("another-fake-value-000", w, cx));
            s.prov_save(w, cx);
        });
        assert!(ent.read_with(v, |s, _| s.prov_error.clone()).is_some());
        assert_eq!(secrets.entries().unwrap().len(), 1);
        // deleting the value takes its reference away
        act(v, &|s, w, cx| {
            s.prov_edit("gate", w, cx);
        });
        v.update(|w, cx| {
            ent.update(cx, |s, cx| {
                s.delete_key(Slot::Header, "provider/gate/header/X-Gate".into(), w, cx)
            })
        });
        v.run_until_parked();
        assert!(secrets.entries().unwrap().is_empty() && !file().contains("X-Gate"));
        ent.read_with(v, |s, _| assert!(s.keys.saved_headers.is_empty()));
    }

    #[cfg(unix)]
    #[gpui::test]
    fn a_linked_or_executable_instruction_file_is_only_revealed(cx: &mut TestAppContext) {
        use std::os::unix::fs::PermissionsExt;
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::apply(cx);
        });
        let dir = tempfile::tempdir().unwrap();
        let c = cfg(dir.path());
        let ws = c.cwd.clone();
        let tool = ws.join("run.command");
        std::fs::write(&tool, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        // the project's file is a link to a program; the .synt one is plain
        std::os::unix::fs::symlink(&tool, ws.join("AGENTS.md")).unwrap();
        std::fs::create_dir_all(ws.join(".synt")).unwrap();
        let plain = ws.join(".synt/AGENTS.md");
        std::fs::write(&plain, "rules").unwrap();
        assert!(model::openable(&plain));
        assert!(!model::openable(&ws.join("AGENTS.md")) && !model::openable(&tool));
        let (ent, v) = cx.add_window_view(|window, cx| SettingsView::new(window, cx, Ok(c), 0.));
        v.simulate_resize(size(px(1000.), px(900.)));
        click(v, "nav-Instructions");
        v.run_until_parked();
        // rows: the home file (missing), the project's, the .synt one
        assert!(v.debug_bounds("agents-reveal-1").is_some());
        assert!(v.debug_bounds("agents-open-1").is_none(), "a link");
        assert!(v.debug_bounds("agents-open-2").is_some());
        // swapped after the row was drawn: the click checks again and opens nothing
        std::fs::set_permissions(&plain, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!model::openable(&plain));
        std::fs::remove_file(&plain).unwrap();
        std::os::unix::fs::symlink(&tool, &plain).unwrap();
        assert!(!model::openable(&plain));
        let _ = ent;
    }

    #[gpui::test]
    fn switching_the_key_field_twice_keeps_the_saved_header(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::apply(cx);
        });
        let dir = tempfile::tempdir().unwrap();
        let c = cfg(dir.path());
        let home = c.home.clone();
        let (ent, v) = cx.add_window_view(|window, cx| SettingsView::new(window, cx, Ok(c), 0.));
        v.simulate_resize(size(px(1000.), px(900.)));
        let secrets = synthesis_config::secrets::Secrets::with_store(&home, Err("test".into()));
        v.update(|w, cx| {
            ent.update(cx, |s, cx| {
                s.model.as_mut().unwrap().use_secrets(secrets.clone());
                s.prov_in[0].update(cx, |st, cx| st.set_value("gate", w, cx));
                s.prov_in[1].update(cx, |st, cx| {
                    st.set_value("https://gw.example.com/v1", w, cx)
                });
                s.prov_header_name
                    .update(cx, |st, cx| st.set_value("X-Gate", w, cx));
                s.keys
                    .input(super::keys::Slot::Header)
                    .update(cx, |st, cx| st.set_value("fake-gate-value-000000", w, cx));
                s.prov_save(w, cx);
            })
        });
        v.run_until_parked();
        click(v, "key-consent-yes");
        v.run_until_parked();
        v.update(|w, cx| ent.update(cx, |s, cx| s.prov_edit("gate", w, cx)));
        v.run_until_parked();
        for _ in 0..2 {
            let (at, area) = (b(v, "key-mode"), b(v, "settings-scroll"));
            let off = area.center().y - at.center().y;
            v.update(|_, cx| {
                ent.update(cx, |s, cx| {
                    let now = s.scroll.offset();
                    s.scroll.set_offset(gpui::point(now.x, now.y + off));
                    cx.notify();
                })
            });
            v.run_until_parked();
            click(v, "key-mode");
            v.run_until_parked();
        }
        ent.read_with(v, |s, _| assert_eq!(s.keys.saved_headers, ["X-Gate"]));
        v.update(|w, cx| ent.update(cx, |s, cx| s.prov_save(w, cx)));
        v.run_until_parked();
        assert_eq!(ent.read_with(v, |s, _| s.prov_error.clone()), None);
        let file = std::fs::read_to_string(home.join("synt.json")).unwrap();
        assert!(
            file.contains("{secret:provider/gate/header/X-Gate}"),
            "{file}"
        );
    }
}
