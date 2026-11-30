//! The Super Agent's own chat for a session frame (backlog item B): message turns in the UI font, tool calls as
//! compact collapsible cards, fenced blocks with Copy and the two-click Run, the permission and question cards
//! above the composer, and a composer with model and mode pills.
//!
//! It draws; it does not drive. The engine, the session rules (lazy start, queue, `/commands`), the approvals and
//! the Terminal and Browser panes stay in the embedded `TuiView` that the `SessionHost` still creates per frame
//! (`Embed::headless`: never drawn, its key hook only serves those panes and the dialogs). Everything shown comes
//! from that view's `Live` (the `Convo` of `synthesis-view`, already redacted for display) and is cleaned again
//! with `sanitize_for_display` or the inert markdown of the conductor chat, so no text reaches the screen another way.

pub(crate) mod ctx;
pub mod model;
#[cfg(feature = "shot")]
pub mod shot;
#[cfg(test)]
mod tests;

use std::collections::HashSet;

use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, KeyDownEvent, ParentElement as _, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, div, prelude::*, px,
};
use gpui_component::input::Textarea;
use synthesis_harness::sanitize_for_display;
use synthesis_view::convo::{ApprovalState, Item};
use synthesis_view::toolview::{self, Card, Glyph, Tone};

use super::code;
use super::composer::{self, Place};
use super::kit::text;
use super::md::md;
use super::model_picker::{self, Event as PickerEvent, ModelPicker};
use super::tokens::{self as t, hsla, tone_bg, tone_fg};
use crate::live::Live;
use crate::tui_view::TuiView;
use crate::widgets::codeplan::has_blocks;
use crate::widgets::syntax;

use model::{Block, Turn};

/// Widest the conversation grows: a calm reading column, centred.
const COLUMN_W: f32 = 760.;
/// Rows of a tool body drawn when it is open (the card counts the rest).
const BODY_ROWS: usize = 120;

/// The chat of one session frame.
pub struct ChatHost {
    tui: Entity<TuiView>,
    scroll: ScrollHandle,
    dlg_scroll: ScrollHandle,
    body_scroll: ScrollHandle,
    focus: FocusHandle,
    chip_focus: FocusHandle,
    attach_focus: [FocusHandle; 2],
    place: Entity<Place>,
    /// The model chip's popover, while open.
    picker: Option<(Entity<ModelPicker>, Subscription)>,
    /// Tool cards the person toggled (by tool call id): a failed call starts open, the rest closed.
    toggled: HashSet<String>,
    /// The transcript follows its end until the person scrolls up.
    stick: bool,
    /// What the last draw followed: the items and the length of the last one.
    seen: (usize, usize),
    _subs: Vec<Subscription>,
}

impl ChatHost {
    pub fn new(tui: Entity<TuiView>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        if let Some(p) = tui.read(cx).embed_prompt() {
            p.update(cx, |s, cx| {
                s.set_placeholder("Message Synthesis", window, cx)
            });
        }
        let place = cx.new(|_| Place::default());
        let subs = vec![
            cx.observe(&place, |_, _, cx| cx.notify()),
            // the engine, a dialog or the gate changed: draw again; a line handed back unsent returns to the box
            cx.observe_in(&tui, window, |this, tui, window, cx| {
                this.yield_to_dialog(window, cx);
                tui.update(cx, |t, cx| t.embed_restore_prompt(window, cx));
                let _ = this;
                cx.notify();
            }),
        ];
        Self {
            tui,
            scroll: ScrollHandle::new(),
            dlg_scroll: ScrollHandle::new(),
            body_scroll: ScrollHandle::new(),
            focus: cx.focus_handle(),
            chip_focus: cx.focus_handle().tab_stop(true),
            attach_focus: std::array::from_fn(|_| cx.focus_handle().tab_stop(true)),
            place,
            picker: None,
            toggled: HashSet::new(),
            stick: true,
            seen: (0, 0),
            _subs: subs,
        }
    }

    /// The Send button (Enter in the box does the same through the embedded view's own subscription).
    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stick = true;
        self.tui.update(cx, |t, cx| t.embed_submit(window, cx));
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        self.tui.read(cx).embed_interrupt();
        cx.notify();
    }

    /// The attach button: the native picker, then the session takes what was chosen under its own rules.
    fn attach(&mut self, folders: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.tui.read(cx).embed_dialog_pending() {
            return;
        }
        let mixed = cx.can_select_mixed_files_and_dirs();
        let rx = cx.prompt_for_paths(composer::prompt_options(mixed, folders));
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                this.update_in(cx, |c, window, cx| {
                    c.stick = true;
                    c.tui.update(cx, |t, cx| t.embed_attach(&paths, window, cx));
                })
                .ok();
            }
        })
        .detach();
    }

    fn toggle_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.picker.is_some() {
            return self.close_picker(window, cx);
        }
        if self.tui.read(cx).embed_dialog_pending() {
            return;
        }
        let Some(data) = self.tui.read(cx).embed_live().map(picker_data) else {
            return;
        };
        let p = cx.new(|cx| ModelPicker::new(data, cx));
        let sub = cx.subscribe_in(&p, window, |this, _, ev: &PickerEvent, window, cx| {
            match ev {
                PickerEvent::Model(m) => this
                    .tui
                    .update(cx, |t, cx| t.embed_set_model(m.clone(), cx)),
                PickerEvent::Effort(e) => this
                    .tui
                    .update(cx, |t, cx| t.embed_set_effort(e.clone(), cx)),
                PickerEvent::Close => this.close_picker(window, cx),
            }
            cx.notify();
        });
        window.focus(&p.focus_handle(cx), cx);
        self.picker = Some((p, sub));
        self.tui.update(cx, |t, _| t.embed_set_popover(true));
        cx.notify();
    }

    /// A pending dialog owns the keyboard: no popover stays over the composer beside it.
    fn yield_to_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let tui = self.tui.read(cx);
        if !tui.embed_dialog_pending()
            || (self.picker.is_none() && tui.embed_completion().is_none())
        {
            return;
        }
        // the keys leave a closed popover (a hidden frame's popover never holds them: nothing moves then)
        let held = self
            .picker
            .take()
            .is_some_and(|p| p.0.focus_handle(cx).contains_focused(window, cx));
        self.tui.update(cx, |t, _| t.embed_drop_popovers());
        if held && let Some(p) = self.tui.read(cx).embed_prompt() {
            window.focus(&p.focus_handle(cx), cx);
        }
        cx.notify();
    }

    fn close_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.picker = None;
        self.tui.update(cx, |t, _| t.embed_set_popover(false));
        if let Some(p) = self.tui.read(cx).embed_prompt() {
            window.focus(&p.focus_handle(cx), cx);
        }
        cx.notify();
    }

    fn toggle(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.toggled.remove(id) {
            self.toggled.insert(id.to_string());
        }
        cx.notify();
    }

    // ------------------------------------------------------------------------------------------ pieces

    fn assistant_text(
        &self,
        at: usize,
        body: &str,
        (streaming, tainted): (bool, bool),
        cx: &App,
    ) -> AnyElement {
        let id = format!("sa-asst-{at}");
        let mut prose = |i: usize, s: String| {
            md(SharedString::from(format!("{id}-{i}")), &s).into_any_element()
        };
        let segs = synthesis_view::codeblock::split(body);
        let inner = if has_blocks(&segs) {
            let mut run = TuiView::embed_runner(&self.tui, (streaming, tainted, true), cx);
            code::message(&id, &segs, tainted, &mut prose, &mut run).into_any_element()
        } else {
            md(SharedString::from(id.clone()), body).into_any_element()
        };
        div()
            .debug_selector(|| "sa-chat-text".to_string())
            .min_w(px(0.))
            .text_size(px(t::T3.0))
            .line_height(px(t::T3.1))
            .text_color(hsla(t::TEXT_STRONG))
            .child(inner)
            .into_any_element()
    }

    /// A tool call: one header row; a click opens its body (what `toolview::shape` made of the call, diffs coloured).
    fn tool_card(&self, at: usize, it: &Item, cx: &Context<Self>) -> AnyElement {
        let Item::Tool { id, name, .. } = it else {
            return div().into_any_element();
        };
        thread_local! {
            static CARDS: std::cell::RefCell<toolview::CardCache> = std::cell::RefCell::default();
        }
        let shape = |open: bool| CARDS.with(|c| c.borrow_mut().get(it, open, 100));
        let Some(closed) = shape(false) else {
            return div().into_any_element();
        };
        let toggled = self.toggled.contains(id);
        let open = toggled != (closed.glyph == Glyph::Error);
        let card = if open {
            shape(true).unwrap_or(closed)
        } else {
            closed
        };
        let (mark, c) = glyph_look(card.glyph);
        let tid = id.clone();
        let mut head = div()
            .id(("sa-tool-head", at))
            .debug_selector(move || format!("sa-tool-head-{at}"))
            .flex()
            .items_center()
            .gap(px(t::S2))
            .px(px(t::S3))
            .py(px(t::S1 + 2.))
            .cursor_pointer()
            .hover(|d| d.bg(t::hover()))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle(&tid, cx)))
            .child(
                text(t::T2, t::W_MEDIUM, t::TEXT_STRONG)
                    .flex_none()
                    .child(sanitize_for_display(name)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .gap(px(t::S2))
                    .overflow_hidden()
                    .child(
                        text(t::T2, t::W_REGULAR, t::TEXT)
                            .truncate()
                            .child(head_text(&card)),
                    )
                    .when(!card.sub.is_empty(), |d| {
                        d.child(
                            text(t::T2, t::W_REGULAR, t::TEXT)
                                .truncate()
                                .opacity(0.7)
                                .child(card.sub.clone()),
                        )
                    }),
            )
            .children(card.badges.iter().map(|b| {
                div()
                    .flex_none()
                    .text_size(px(t::T2.0))
                    .text_color(tone_fg(b.tone))
                    .child(b.text.clone())
            }))
            .child(
                div()
                    .flex_none()
                    .text_size(px(t::T2.0))
                    .text_color(c)
                    .child(mark),
            );
        if card.collapsible || !card.rows.is_empty() {
            head = head.child(
                text(t::T2, t::W_REGULAR, t::TEXT)
                    .flex_none()
                    .child(if open { "\u{2304}" } else { "\u{203a}" }),
            );
        }
        let body = open.then(|| self.tool_body(at, &card));
        div()
            .debug_selector(move || format!("sa-tool-{at}"))
            .rounded(px(t::R_CONTROL))
            .border_1()
            .border_color(t::stroke())
            .bg(hsla(t::SURFACE))
            .overflow_hidden()
            .child(head)
            .children(body)
            .into_any_element()
    }

    fn tool_body(&self, at: usize, card: &Card) -> AnyElement {
        let gut = card.gutter as f32 * crate::brand::CODE_EM * 12. + 8.;
        div()
            .id(("sa-tool-body", at))
            .debug_selector(move || format!("sa-tool-body-{at}"))
            .border_t_1()
            .border_color(t::stroke())
            .bg(t::well())
            .py(px(t::S1))
            .font_family(crate::brand::CODE_FONT)
            .text_size(px(12.))
            .line_height(px(18.))
            .max_h(px(360.))
            .overflow_y_scroll()
            .children(card.rows.iter().take(BODY_ROWS).map(|r| {
                let row = div()
                    .flex()
                    .px(px(t::S3))
                    .text_color(tone_fg(r.tone))
                    .when_some(tone_bg(r.tone), |d, bg| d.bg(bg));
                let no = r.no.map(|n| n.to_string()).unwrap_or_default();
                row.when(card.gutter > 0, |d| {
                    d.child(
                        div()
                            .flex_none()
                            .w(px(gut))
                            .text_color(tone_fg(Tone::Dim))
                            .child(no),
                    )
                })
                .child({
                    let line = if r.text.is_empty() { " " } else { &r.text };
                    // changed lines stay plain green or red; unchanged source lines are coloured
                    let colours = if r.code && r.tone == Tone::Text {
                        syntax::block_highlights_with(&t::syntax(), false, "", line)
                    } else {
                        vec![]
                    };
                    div()
                        .min_w(px(0.))
                        .whitespace_normal()
                        .child(syntax::code(line, colours))
                })
            }))
            .children((card.hidden > 0 || card.rows.len() > BODY_ROWS).then(|| {
                text(t::T1, t::W_REGULAR, t::TEXT)
                    .px(px(t::S3))
                    .child(format!(
                        "+{} more line{}",
                        card.hidden + card.rows.len().saturating_sub(BODY_ROWS),
                        if card.hidden + card.rows.len().saturating_sub(BODY_ROWS) == 1 {
                            ""
                        } else {
                            "s"
                        }
                    ))
            }))
            .into_any_element()
    }

    fn quiet(&self, s: &str, warn: bool) -> AnyElement {
        text(
            t::T2,
            t::W_REGULAR,
            if warn { t::SOFT_BEIGE } else { t::TEXT },
        )
        .debug_selector(|| "sa-chat-note".to_string())
        .whitespace_normal()
        .child(s.to_string())
        .into_any_element()
    }

    fn blocks(&self, blocks: &[Block], items: &[Item], cx: &Context<Self>) -> AnyElement {
        let mut col = div().flex().flex_col().gap(px(t::S2)).min_w(px(0.));
        for b in blocks {
            col = col.child(match b {
                Block::Text {
                    at,
                    text,
                    streaming,
                    tainted,
                } => self.assistant_text(*at, text, (*streaming, *tainted), cx),
                Block::Tool { at } => self.tool_card(*at, &items[*at], cx),
                Block::Thinking { text, .. } => text_el(text, t::TEXT, true),
                Block::Ask { state, prompt, .. } => {
                    let line = format!("{}: {}", model::ask_word(*state), clip(prompt));
                    self.quiet(&line, *state == ApprovalState::Pending)
                }
                Block::Note { warning, text } => self.quiet(&clip(text), *warning),
                Block::End { ok, text } => self.quiet(&clip(text), !*ok),
            });
        }
        col.into_any_element()
    }

    fn transcript(&self, live: &Live, cx: &Context<Self>) -> Vec<AnyElement> {
        let items = &live.convo().items;
        let skip = items.len().saturating_sub(model::MAX_ITEMS);
        let mut out: Vec<AnyElement> = vec![];
        if skip > 0 {
            out.push(self.quiet(&format!("{skip} earlier items are not shown here"), false));
        }
        for turn in model::turns(items, skip, live.show_thinking, live.verbose) {
            out.push(match turn {
                Turn::User { at, text } => user_bubble(at, &text),
                Turn::Assistant { mut blocks } => {
                    // `/focus`: no tool, thinking or approval rows
                    if live.focus_view {
                        blocks.retain(|b| {
                            !matches!(
                                b,
                                Block::Tool { .. } | Block::Thinking { .. } | Block::Ask { .. }
                            )
                        });
                    }
                    self.blocks(&blocks, items, cx)
                }
            });
        }
        out
    }

    /// The front dialog (permission, plan, question, trust): the shared card, answered through the embedded view.
    fn dialog(&self, window: &Window, cx: &Context<Self>) -> Option<AnyElement> {
        let tui = self.tui.clone();
        let live = self.tui.read(cx).embed_live()?;
        let t1 = tui.clone();
        let t2 = tui.clone();
        let win_h = f32::from(window.viewport_size().height);
        let card = crate::widgets::dialog::dock(
            live,
            (&self.dlg_scroll, &self.body_scroll),
            &move |i| {
                let tui = t1.clone();
                Box::new(move |_, _, cx| tui.update(cx, |t, cx| t.embed_pick(i, cx)))
            },
            &move |g| {
                let tui = t2.clone();
                Box::new(move |_, _, cx| tui.update(cx, |t, cx| t.embed_toggle(g, cx)))
            },
            &crate::superagent::dialog::skin(),
            ((win_h * 0.3).clamp(120., 320.), win_h),
            (
                Box::new(move |_, _, cx| tui.update(cx, |t, cx| t.embed_engage(cx))),
                false,
            ),
        )?;
        Some(
            div()
                .debug_selector(|| "sa-chat-dialog".to_string())
                .text_size(px(12.))
                .child(card)
                .into_any_element(),
        )
    }

    fn composer_el(&self, live: &Live, window: &Window, cx: &Context<Self>) -> AnyElement {
        let running = live.busy || live.convo().running;
        let mode = {
            let m = sanitize_for_display(&live.view.status.mode);
            format!("{} mode", if m.is_empty() { "default" } else { &m })
        };
        let mode_icon = synthesis_permissions::Mode::parse(&live.view.status.mode)
            .map_or("shield", |m| crate::theme::mode_look(m).1);
        let starting = live.starting;
        let prompt = self.tui.read(cx).embed_prompt();
        let focused = prompt
            .as_ref()
            .is_some_and(|p| p.focus_handle(cx).contains_focused(window, cx));
        let input = prompt
            .clone()
            .map(|p| {
                Textarea::new(&p)
                    .appearance(false)
                    .bordered(false)
                    .into_any_element()
            })
            .unwrap_or_else(|| div().into_any_element());
        // the model chip opens the picker (`/model` and `/effort` in one place); the mode pill cycles like Shift+Tab
        // weak: a drawn frame must not keep a closed session (and its engine) alive
        let me = cx.entity().downgrade();
        let weak = cx.entity().downgrade();
        let mut left = composer::attach_buttons(
            &self.attach_focus,
            window,
            cx,
            std::rc::Rc::new(move |folders, window, cx| {
                weak.update(cx, |c, cx| c.attach(folders, window, cx)).ok();
            }),
        );
        left.extend([
            model_picker::chip(
                "sa-chat-model",
                picker_data(live).chip(),
                &self.chip_focus,
                self.picker.as_ref().map(|p| p.0.clone()),
                window,
                move |window, cx| {
                    me.update(cx, |t, cx| t.toggle_picker(window, cx)).ok();
                },
            ),
            pill("sa-chat-mode", mode_icon, &mode)
                .cursor_pointer()
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.tui.update(cx, |t, cx| t.embed_cycle_mode(cx))
                }))
                .into_any_element(),
        ]);
        let has_text = prompt
            .as_ref()
            .is_some_and(|p| !p.read(cx).value().trim().is_empty());
        let action = if running {
            stop_button(cx.listener(|this, _, _, cx| this.stop(cx)))
        } else {
            send_button(
                has_text,
                !starting,
                cx.listener(|this, _, window, cx| this.send(window, cx)),
            )
        };
        // the context ring sits in the footer just before the round button (there is no room above it)
        let (used, window_tokens) = live.view.status.context.numbers();
        let action = div()
            .flex()
            .items_center()
            .gap(px(t::S3))
            .children(ctx::gauge(used, window_tokens).map(|g| ctx::ring(&g)))
            .child(action)
            .into_any_element();
        let card = composer_card(input, left, action, focused);
        // the attached images (the TUI's chips); `/images clear` and the x drop them
        let chips = (!live.images.is_empty()).then(|| {
            div()
                .debug_selector(|| "sa-chat-images".to_string())
                .flex()
                .items_center()
                .gap(px(t::S2))
                .px(px(t::S1))
                .children(live.images.iter().enumerate().map(|(i, a)| {
                    div()
                        .flex()
                        .items_center()
                        .gap(px(t::S1))
                        .px(px(t::S2))
                        .rounded(px(t::R_PILL))
                        .border_1()
                        .border_color(t::stroke())
                        .text_size(px(t::T2.0))
                        .text_color(hsla(t::TEXT_STRONG))
                        .child(format!("{} {:.1} MB", a.name, a.bytes as f64 / 1e6))
                        .child(
                            div()
                                .id(("sa-unattach", i))
                                .debug_selector(move || format!("sa-unattach-{i}"))
                                .cursor_pointer()
                                .text_color(hsla(t::TEXT))
                                .hover(|d| d.text_color(hsla(t::TEXT_STRONG)))
                                .child("\u{d7}")
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.tui.update(cx, |t, cx| t.embed_unattach(i, cx))
                                })),
                        )
                }))
        });
        let (scope, folder) = place_of(live);
        let place = composer::place_row(scope, &folder, self.place.read(cx).branch());
        let card = div()
            .flex()
            .flex_col()
            .gap(px(t::S2))
            .child(place)
            .children(chips)
            .child(card)
            .into_any_element();
        let Some(pop) = self.completion_el(cx) else {
            return card;
        };
        div()
            .flex()
            .flex_col()
            .gap(px(t::S1))
            .child(pop)
            .child(card)
            .into_any_element()
    }

    /// The `/command` and `@file` suggestions of the prompt (the TUI's own list, keys included), above the card.
    fn completion_el(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let tui = self.tui.read(cx);
        let (items, sel) = tui.embed_completion()?;
        let rows = items.iter().enumerate().map(|(i, (label, detail))| {
            div()
                .flex()
                .gap(px(t::S3))
                .px(px(t::S2))
                .rounded(px(t::R_PILL))
                .when(i == sel, |d| d.bg(t::hover()))
                .child(
                    div()
                        .flex_none()
                        .text_color(hsla(if i == sel { t::TEXT_STRONG } else { t::TEXT }))
                        .child(sanitize_for_display(label)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .truncate()
                        .text_color(hsla(t::TEXT))
                        .child(sanitize_for_display(detail)),
                )
        });
        Some(
            div()
                .debug_selector(|| "sa-chat-completion".to_string())
                .p(px(t::S1))
                .rounded(px(t::R_PANEL))
                .bg(hsla(t::ELEVATED))
                .border_1()
                .border_color(t::stroke())
                .text_size(px(t::T2.0))
                .children(rows)
                .into_any_element(),
        )
    }
}

/// The scope and folder the chips name: this computer, or the WSL distro the engine runs in.
fn place_of(live: &Live) -> (String, String) {
    match live.engine.as_ref().filter(|e| e.is_remote()) {
        Some(e) => {
            let distro = e.remote_distro.as_deref().unwrap_or_default();
            (
                format!("WSL {}", sanitize_for_display(distro))
                    .trim_end()
                    .to_string(),
                e.remote_cwd.clone().unwrap_or_default(),
            )
        }
        None => ("This computer".into(), live.cwd.clone()),
    }
}

/// What the model picker of a session shows: the engine's models (the `/model` list), the one in use with the
/// effort levels the engine reports, and the level set in this session.
fn picker_data(live: &Live) -> model_picker::Data {
    let Some(e) = &live.engine else {
        return model_picker::Data {
            selected: sanitize_for_display(&live.view.status.model),
            locked: Some("The session is still starting.".into()),
            ..Default::default()
        };
    };
    let selected = sanitize_for_display(&e.label);
    let mut choices: Vec<model_picker::ModelChoice> = e
        .model_rows
        .iter()
        .map(|r| model_picker::ModelChoice {
            value: r.value.clone(),
            tiers: r.effort_tiers.clone(),
            window: r.context_window,
        })
        .collect();
    for m in e.models.iter().map(|m| sanitize_for_display(m)) {
        if !choices.iter().any(|c| c.value == m) {
            choices.push(model_picker::ModelChoice {
                value: m,
                ..Default::default()
            });
        }
    }
    let tiers: Vec<String> = e
        .effort_tiers
        .iter()
        .map(|t| sanitize_for_display(t))
        .collect();
    match choices.iter_mut().find(|c| c.value == selected) {
        Some(c) => c.tiers = tiers,
        None => choices.insert(
            0,
            model_picker::ModelChoice {
                value: selected.clone(),
                tiers,
                window: None,
            },
        ),
    }
    model_picker::Data {
        choices,
        selected,
        effort: live.view.status.effort.clone(),
        locked: (live.busy || live.convo().running)
            .then(|| "A task is running: stop it to change the model.".into()),
    }
}

/// The person's line: a bubble on the right of the reading column (the session chat and the orchestrator chat).
pub(crate) fn user_bubble(at: usize, line: &str) -> AnyElement {
    div()
        .id(("sa-user", at))
        .debug_selector(|| "sa-chat-user".to_string())
        .self_end()
        .max_w(gpui::relative(0.8))
        .px(px(t::S3))
        .py(px(t::S2))
        .rounded(px(t::R_PANEL))
        .bg(hsla(t::SURFACE))
        .border_1()
        .border_color(t::stroke())
        .text_size(px(t::T3.0))
        .line_height(px(t::T3.1))
        .text_color(hsla(t::TEXT_STRONG))
        .whitespace_normal()
        .child(line.to_string())
        .into_any_element()
}

/// A quiet chip of the composer footer (the model and the mode, the orchestrator's target): a leading icon, the
/// card's hairline, no fill; a faint ground on hover.
pub(crate) fn pill(id: &'static str, glyph: &str, label: &str) -> gpui::Stateful<gpui::Div> {
    text(t::T2, t::W_REGULAR, t::TEXT)
        .id(id)
        .debug_selector(move || id.to_string())
        .flex()
        .items_center()
        .gap(px(t::S1))
        .min_w(px(0.))
        .h(px(24.))
        .px(px(t::S2))
        .rounded(px(t::R_PILL))
        .border_1()
        .border_color(t::alpha(t::TEXT_STRONG, 0.09))
        .hover(|d| d.bg(t::hover()))
        .max_w(px(260.))
        .child(crate::widgets::chrome::icon(glyph, 12., hsla(t::TEXT)))
        .child(div().min_w(px(0.)).truncate().child(label.to_string()))
}

/// The round send button (28 px): a light disc with a dark arrow when there is text to send, a faint disc and a
/// dim arrow when not. `clickable` is false while the chat starts.
pub(crate) fn send_button(
    ready: bool,
    clickable: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let (bg, fg) = if ready && clickable {
        (hsla(t::ACCENT), hsla(t::BG))
    } else {
        (t::alpha(t::TEXT_STRONG, 0.06), hsla(t::TEXT).opacity(0.6))
    };
    round_button(
        "sa-chat-send",
        "Send",
        bg,
        crate::widgets::chrome::icon("arrow-up", 16., fg),
    )
    .when(clickable, |d| d.cursor_pointer().on_click(on_click))
    .into_any_element()
}

/// The round stop button, in the place of send while a turn runs.
pub(crate) fn stop_button(
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let glyph = div().size(px(10.)).rounded(px(2.)).bg(hsla(t::TEXT_STRONG));
    round_button(
        "sa-chat-stop",
        "Stop",
        t::alpha(t::TEXT_STRONG, 0.10),
        glyph.into_any_element(),
    )
    .cursor_pointer()
    .hover(|d| d.bg(t::alpha(t::TEXT_STRONG, 0.16)))
    .on_click(on_click)
    .into_any_element()
}

fn round_button(
    id: &'static str,
    tip: &'static str,
    bg: gpui::Hsla,
    glyph: AnyElement,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_string())
        .flex_none()
        .size(px(28.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(t::R_PILL))
        .bg(bg)
        .tooltip(move |_, cx| -> gpui::AnyView { cx.new(|_| crate::ui::Tip(tip.into())).into() })
        .child(glyph)
}

/// The composer: the text box over a bar with the pills on the left and the send or stop button on the right.
pub(crate) fn composer_card(
    input: AnyElement,
    left: Vec<AnyElement>,
    action: AnyElement,
    focused: bool,
) -> AnyElement {
    div()
        .debug_selector(|| "sa-chat-composer".to_string())
        .flex()
        .flex_col()
        .gap(px(t::S3))
        .p(px(t::S4))
        .rounded(px(t::R_FLOAT))
        // barely lifted over the canvas (translucent, so it follows the window), a hairline, no shadow; the
        // hairline is a notch brighter while the box has focus (never the TUI's accent, no ring)
        .bg(t::alpha(t::TEXT_STRONG, 0.035))
        .border_1()
        .border_color(t::alpha(t::TEXT_STRONG, if focused { 0.16 } else { 0.09 }))
        .child(
            div()
                .px(px(t::S1))
                .text_size(px(t::T3.0))
                .line_height(px(t::T3.1))
                .child(input),
        )
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(t::S2))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(t::S2))
                        .ml(px(14.))
                        .min_w(px(0.))
                        .children(left),
                )
                .child(action),
        )
        .into_any_element()
}

impl Focusable for ChatHost {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for ChatHost {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.yield_to_dialog(window, cx);
        let tui = self.tui.clone();
        // the follow rule reads the last draw's scroll position
        let (max, off) = (
            f32::from(self.scroll.max_offset().y),
            f32::from(self.scroll.offset().y),
        );
        self.stick = max + off <= 8.;
        tui.read(cx).embed_note_shape(
            -off,
            max,
            self.seen.0,
            f32::from(window.viewport_size().width),
        );
        // a WSL session's folder is in the distro: its branch is not read from here
        let local = tui
            .read(cx)
            .embed_live()
            .filter(|l| l.engine.as_ref().is_none_or(|e| !e.is_remote()))
            .map(|l| place_of(l).1)
            .filter(|p| !p.is_empty())
            .map(std::path::PathBuf::from);
        self.place.update(cx, |p, cx| p.follow(local, cx));
        let Some(live) = tui.read(cx).embed_live() else {
            return div().size_full().into_any_element();
        };
        let rows = self.transcript(live, cx);
        let status = model::status_line(
            live.starting,
            live.busy || live.convo().running,
            live.dialogs.len(),
            live.queue.len(),
            &live.convo().session_status,
        );
        let sig = (
            live.convo().items.len(),
            live.convo().items.last().map_or(0, |i| match i {
                Item::Assistant { text, .. } => text.len(),
                Item::Tool { output, .. } => output.len(),
                _ => 0,
            }),
        );
        if self.stick && (sig != self.seen || self.seen == (0, 0)) {
            self.scroll.scroll_to_bottom();
        }
        self.seen = sig;
        let fresh = self
            .picker
            .as_ref()
            .map(|p| (p.0.clone(), picker_data(live)));
        let composer = self.composer_el(live, window, cx);
        let dialog = self.dialog(window, cx);
        let empty = rows.is_empty();
        // an open picker follows the session (the level applied, a task that started)
        if let Some((p, data)) = fresh {
            p.update(cx, |p, cx| p.set(data, cx));
        }
        div()
            .id("sa-chat-host")
            .debug_selector(|| "sa-chat-host".to_string())
            .track_focus(&self.focus)
            // an image file dropped on the chat is attached by the embedded view (the TUI's own rules)
            .on_drop(cx.listener(|this, p: &gpui::ExternalPaths, _, cx| {
                this.tui.update(cx, |t, cx| t.drop_files(p.paths(), cx))
            }))
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                // Esc stops the running turn (a dialog's Esc is taken by the embedded view first)
                if ev.keystroke.key == "escape" {
                    this.stop(cx);
                }
            }))
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .child(
                div()
                    .id("sa-chat-scroll")
                    .flex_1()
                    .min_h(px(0.))
                    .w_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(
                        div()
                            .mx_auto()
                            .max_w(px(COLUMN_W))
                            .flex()
                            .flex_col()
                            .gap(px(t::S5))
                            .px(px(t::S4))
                            .pt(px(t::S5))
                            .pb(px(t::S3))
                            .when(empty, |d| {
                                d.child(
                                    text(t::T3, t::W_REGULAR, t::TEXT)
                                        .debug_selector(|| "sa-chat-empty".to_string())
                                        .child("Ask for something to start. Enter sends, Shift+Enter adds a line."),
                                )
                            })
                            .children(rows),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .max_w(px(COLUMN_W))
                    .px(px(t::S4))
                    .pb(px(t::S4))
                    .flex()
                    .flex_col()
                    .gap(px(t::S2))
                    .children(status.map(|s| {
                        text(t::T2, t::W_REGULAR, t::TEXT)
                            .debug_selector(|| "sa-chat-status".to_string())
                            .px(px(t::S1))
                            .child(s)
                    }))
                    .children(dialog)
                    .child(composer),
            )
            .into_any_element()
    }
}

/// A tool card's head; a command (`$ ...`) is coloured as shell.
fn head_text(card: &Card) -> gpui::StyledText {
    let cmd = (card.kind == toolview::Kind::Command)
        .then(|| card.head.strip_prefix("$ "))
        .flatten();
    let colours = cmd.map_or_else(Vec::new, |c| {
        syntax::block_highlights_with(&t::syntax(), true, "sh", c)
            .into_iter()
            .map(|(r, s)| (r.start + 2..r.end + 2, s))
            .collect()
    });
    syntax::code(&card.head, colours)
}

fn glyph_look(g: Glyph) -> (&'static str, gpui::Hsla) {
    match g {
        Glyph::Running => (g.mark(), hsla(t::SOFT_BEIGE)),
        Glyph::Ok => (g.mark(), tone_fg(Tone::Ok)),
        Glyph::Error => (g.mark(), tone_fg(Tone::Err)),
        Glyph::Denied | Glyph::Interrupted => (g.mark(), hsla(t::TEXT)),
    }
}

fn text_el(s: &str, c: u32, dim: bool) -> AnyElement {
    text(t::T2, t::W_REGULAR, c)
        .whitespace_normal()
        .when(dim, |d| d.opacity(0.75))
        .child(clip(s))
        .into_any_element()
}

fn clip(s: &str) -> String {
    const MAX: usize = 400;
    if s.chars().count() <= MAX {
        s.to_string()
    } else {
        format!("{}...", s.chars().take(MAX).collect::<String>())
    }
}
