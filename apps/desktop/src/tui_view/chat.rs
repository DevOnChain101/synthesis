//! The centre of the TUI view when it is live: the conversation drawn from `Convo` with the CLI's "quiet
//! chat" rules (docs/CLI-APP.md "Events": what a person needs, nothing else), the prompt box with its
//! popups, and the "jump to latest" button.

use gpui::{
    AnyElement, App, Context, Div, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Window, div, list,
    prelude::*, px,
};
use gpui_component::ActiveTheme;
use gpui_component::input::Textarea;
use synthesis_cli_ui_render::theme as t;
use synthesis_view::convo::{ApprovalState, CheckRow, CheckState, Item, StepState};
use synthesis_view::toolview::{self, Glyph, Tone};

use super::panels::{dim, icon, strong, text};
use super::topo::with_alpha;
use super::tracked;
use super::{TuiView, layout};
use crate::live::{clip, label};
use crate::theme::hsla;
use crate::widgets::seltext::SelText;
use crate::widgets::syntax;

/// Lines of a tool's output shown before "ctrl+o" (the CLI's default).
pub const COLLAPSED_LINES: usize = 5;

/// Whether a row of the quiet chat is shown. `verbose` is the CLI's switch for the internal rows
/// (`Item::Internal`: memory, peer and hook bookkeeping) and widens what approvals show.
pub fn visible(it: &Item, show_thinking: bool, verbose: bool, focus: bool) -> bool {
    // `/focus`: prompts, answers, results and notices only (the CLI's focus kinds)
    if focus
        && !matches!(
            it,
            Item::User(_) | Item::Assistant { .. } | Item::TaskEnd { .. } | Item::Notice { .. }
        )
    {
        return false;
    }
    match it {
        Item::Thinking(t) => show_thinking && !t.trim().is_empty(),
        // a granted permission is bookkeeping; waiting and denied ones are what a person needs
        Item::Approval { state, .. } => verbose || *state != ApprovalState::Allowed,
        Item::Internal(_) => verbose,
        // `!cmd`: the Bash card below it already names the command
        Item::User(t) => !t.starts_with('!'),
        Item::Agent { .. } => true,
        Item::Assistant {
            text, streaming, ..
        } => *streaming || !text.trim().is_empty(),
        _ => true,
    }
}

/// `Some` when the chat holds nothing but notices (or nothing): the latest notice as (warning, text).
fn notices_only(rows: &[super::driver::Row], items: &[Item]) -> Option<Option<(bool, String)>> {
    let mut last = None;
    for r in rows {
        match r {
            super::driver::Row::Item(i) => match items.get(*i) {
                Some(Item::Notice { warning, text }) => last = Some((*warning, text.clone())),
                _ => return None,
            },
            _ => return None,
        }
    }
    Some(last)
}

/// Left edge of what sits under a speaker's text: the row's 10px padding, the 34px avatar column, the 10px gap.
pub(super) const INDENT: f32 = 54.;

/// Characters of the code face (7.5 px each at 12.5 px) that fit in `avail` px: the unit a tool card is shaped
/// to (`synthesis_view::toolview`, shared with the CLI).
pub(super) fn cols_for(avail: f32) -> usize {
    ((avail / 7.5) as usize).max(20)
}

/// The narrowest an output row is wrapped to.
const MIN_ROW_W: f32 = 150.;

/// `text` as the rows it takes on screen: split at line ends, each line cut where its text would pass
/// `avail` px in the code face (`mono`) or in the UI face, so one very long line counts as the rows it fills.
fn wrap_rows(text: &str, avail: f32, mono: bool) -> Vec<String> {
    let avail = avail.max(MIN_ROW_W);
    let mut out = vec![];
    for l in text.replace("\r\n", "\n").replace('\r', "\n").lines() {
        let (mut from, mut w) = (0, 0.);
        for (i, c) in l.char_indices() {
            let cw = 12.5
                * if mono && c < '\u{2e80}' {
                    crate::brand::CODE_EM
                } else {
                    crate::brand::char_em(c)
                };
            if w + cw > avail && i > from {
                out.push(l[from..i].to_string());
                (from, w) = (i, 0.);
            }
            w += cw;
        }
        out.push(l[from..].to_string());
    }
    out
}

/// Whether a notice was laid out for a monospace (an indented line or a drawing): it is then set as code, so its
/// columns line up.
fn preformatted(text: &str) -> bool {
    text.lines()
        .any(|l| l.starts_with("  ") || l.chars().any(|c| ('\u{2500}'..='\u{259f}').contains(&c)))
}

/// The toggle under a clipped tool output.
fn toggle_label(cut: bool, more: usize) -> String {
    if cut {
        format!(
            "Show more ({more} more line{})",
            if more == 1 { "" } else { "s" }
        )
    } else {
        "Show less".to_string()
    }
}

/// `.msg`: a 32px avatar (the user's: radius 7; the assistant's is the Dock icon, which carries its own squircle) and, beside it, the tracked who label over the body (`cli.html`).
fn msg(avatar: Div, who: &str, who_colour: gpui::Hsla, time: &str, body: Div) -> Div {
    div()
        .flex()
        .gap(px(10.))
        .px(px(10.))
        .py(px(8.))
        .child(div().size(px(32.)).flex_none().child(avatar))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    div()
                        .flex()
                        .items_baseline()
                        .gap(px(10.))
                        .child(tracked(who, 12.5, 0.06, who_colour).font_weight(FontWeight::MEDIUM))
                        .child(div().text_color(dim()).child(time.to_string())),
                )
                .child(body),
        )
}

/// The title of a tool card (`cli.html`: "Reading file", "Searching", "Running", "Applying patch").
fn tool_title(name: &str) -> String {
    match name {
        "Read" => "Reading file".into(),
        "Grep" | "Glob" | "WebSearch" | "WebFetch" => "Searching".into(),
        "Bash" | "BashOutput" | "KillShell" => "Running".into(),
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => "Applying patch".into(),
        "Task" => "Agent".into(),
        n if n.starts_with("mcp__") => "MCP".into(),
        n if n.starts_with("browser_") => format!("Browser {}", n.trim_start_matches("browser_")),
        n => n.to_string(),
    }
}

/// The icon and title colour of a tool card (`.tool .th`): by what the tool does.
fn tool_look(name: &str) -> (&'static str, gpui::Hsla) {
    match name {
        "Read" => ("book-open", hsla(t::INFO)),
        "Grep" | "Glob" => ("search", hsla(t::ACCENT_LIGHT)),
        "Bash" => ("square-terminal", hsla(t::WARN)),
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => ("replace", hsla(t::DIFF_REMOVE)),
        _ => ("wrench", hsla(t::SUCCESS)),
    }
}

/// Text colour of a [`Tone`] of a tool card.
pub(crate) fn tone_fg(tone: Tone) -> gpui::Hsla {
    match tone {
        Tone::Text => text(),
        Tone::Dim => dim(),
        Tone::Strong => strong(),
        Tone::Accent => hsla(t::ACCENT_LIGHT),
        Tone::Ok | Tone::Add => hsla(t::SUCCESS),
        Tone::Err | Tone::Del => hsla(t::ERROR),
        Tone::Warn => hsla(t::WARN),
        Tone::Hunk => hsla(t::INFO),
    }
}

/// Background of a diff row.
pub(crate) fn tone_bg(tone: Tone) -> Option<gpui::Hsla> {
    match tone {
        Tone::Add => Some(with_alpha(hsla(t::SUCCESS), 0.10)),
        Tone::Del => Some(with_alpha(hsla(t::ERROR), 0.10)),
        _ => None,
    }
}

fn line_box(id: gpui::ElementId, s: &str, c: gpui::Hsla, mono: bool) -> Div {
    let s = if s.is_empty() { " " } else { s }.to_string();
    div()
        .min_w(px(0.))
        .whitespace_normal()
        .text_color(c)
        .child(match mono {
            true => SelText::code(id, s, vec![]),
            false => SelText::new(id, s),
        })
}

impl TuiView {
    /// The conversation, with the picked sub-agent's transcript beside it (`.chatstage.with-subagent`: the
    /// conversation takes 2fr, the sub-agent 1fr, at least 220px).
    pub(super) fn chat_stage(&self, cx: &mut Context<Self>) -> AnyElement {
        let inner = self.centre_w - 2.;
        let sub_w = (inner / 3.).max(220.).min(inner);
        let sub = self
            .ts
            .sub
            .as_deref()
            // the transcript goes with its roster row (viewable for 5 minutes after it finished)
            .filter(|id| self.snap.roster.iter().any(|r| r.id == *id))
            .and_then(|id| self.sub_pane(id, sub_w, cx));
        if sub.is_none() {
            return self.conversation(cx);
        }
        div()
            .flex_1()
            .min_h(px(0.))
            .flex()
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .min_h(px(0.))
                    .flex()
                    .flex_col()
                    .child(self.conversation(cx)),
            )
            .children(sub)
            .into_any_element()
    }

    /// `.subagent-view`: the transcript of one sub-agent, its model and its state.
    fn sub_pane(&self, id: &str, w: f32, cx: &mut Context<Self>) -> Option<Div> {
        let lu = self.live.as_ref()?;
        let a = lu.live.view.panes.sub(id)?;
        let tz = lu.cfg.tz_min;
        let live = a.live();
        Some(
            div()
                .debug_selector(|| "subagent".to_string())
                .w(px(w))
                .flex_none()
                .min_h(px(0.))
                .my(px(10.))
                .flex()
                .flex_col()
                .overflow_hidden()
                .border_1()
                .border_color(hsla(t::ACCENT))
                .rounded(px(7.))
                .bg(super::with_alpha_black(0.72))
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .justify_between()
                        .gap(px(8.))
                        .px(px(10.))
                        .py(px(8.))
                        .border_b_1()
                        .border_color(hsla(t::RULE))
                        .whitespace_nowrap()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .text_color(hsla(t::ACCENT))
                                .font_weight(FontWeight::MEDIUM)
                                .child(super::panels::dot(hsla(t::ACCENT), live))
                                .child(format!("@{}", a.name)),
                        )
                        .child(
                            div().min_w(px(0.)).truncate().text_color(text()).child(
                                div()
                                    .flex()
                                    .gap(px(5.))
                                    .child(div().text_color(hsla(t::INFO)).child(
                                        if a.model.is_empty() {
                                            a.kind.clone()
                                        } else {
                                            a.model.clone()
                                        },
                                    ))
                                    .child("*")
                                    .child(
                                        div().text_color(hsla(t::ACCENT)).child(a.status.clone()),
                                    ),
                            ),
                        ),
                )
                .child(
                    div()
                        .id("subagent-log")
                        .flex_1()
                        .min_h(px(0.))
                        .overflow_y_scroll()
                        .track_scroll(&self.sub_scroll)
                        .px(px(10.))
                        .py(px(8.))
                        .flex()
                        .flex_col()
                        .gap(px(9.))
                        .children(a.entries.iter().enumerate().map(|(i, e)| {
                            let tool = e.kind == synthesis_view::agent::EntryKind::Tool;
                            let c = if e.failed {
                                hsla(t::ERROR)
                            } else if tool {
                                text()
                            } else {
                                strong()
                            };
                            div()
                                .pl(px(8.))
                                .border_l_2()
                                .border_color(hsla(t::ACCENT))
                                .child(div().text_size(px(11.)).text_color(dim()).child(
                                    e.ts.map_or(String::new(), |ms| super::snapshot::clock(ms, tz)),
                                ))
                                .child(
                                    self.clamped(
                                        format!("sub-{id}-{i}"),
                                        wrap_rows(
                                            &if tool {
                                                format!("\u{25B8} {}", e.text)
                                            } else {
                                                e.text.clone()
                                            },
                                            w - 60.,
                                            tool,
                                        )
                                        .into_iter()
                                        .map(|l| (l, c, None))
                                        .collect(),
                                        tool,
                                        cx,
                                    ),
                                )
                        }))
                        .when(a.entries.is_empty(), |d| {
                            d.child(div().text_color(dim()).child("nothing yet"))
                        }),
                ),
        )
    }

    /// The scrolling conversation (or the welcome screen when there is nothing yet). A virtual
    /// list: only the rows near the viewport are built, so a 2000-row session costs what a short
    /// one does.
    pub(super) fn conversation(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(lu) = &self.live else {
            return div().into_any_element();
        };
        // no message yet (notices alone, e.g. after /close-workspace or /clear): the welcome, with the latest notice
        if let Some(n) = notices_only(&lu.rows, &lu.live.view.convo.items) {
            return self
                .welcome()
                .children(n.map(|(warning, text)| {
                    div()
                        .max_w(px(560.))
                        .px(px(16.))
                        .mt(px(12.))
                        .text_color(if warning { hsla(t::WARN) } else { dim() })
                        .child(text)
                }))
                .into_any_element();
        }
        let rows = list(
            lu.list.clone(),
            cx.processor(|this: &mut Self, ix: usize, _window, cx| this.row(ix, cx)),
        )
        .size_full()
        .pb(px(10.));
        // the padding is outside the list: a row scrolled to the top edge stops below it
        let mut wrap = div()
            .relative()
            .flex_1()
            .min_h(px(0.))
            .pt(px(10.))
            .debug_selector(|| "chat-scroll".to_string())
            // a click anywhere on the chat gives the prompt the keys (rows and buttons handle theirs first)
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    (this.ts.chat_all, this.ts.chat_menu) = (false, None);
                    if let Some(lu) = &mut this.live {
                        lu.live.focus = crate::live::Focus::Chat;
                        lu.dirty = true;
                        lu.prompt.update(cx, |s, cx| s.focus(window, cx));
                        cx.notify();
                    }
                }),
            )
            .child(rows);
        if self.ts.chat_all {
            wrap = wrap.child(
                div()
                    .absolute()
                    .top(px(14.))
                    .right(px(24.))
                    .px(px(12.))
                    .py(px(4.))
                    .rounded(px(14.))
                    .border_1()
                    .border_color(hsla(t::ACCENT))
                    .bg(hsla(t::ELEVATED))
                    .text_color(strong())
                    .child(
                        "whole conversation selected \u{b7} Cmd/Ctrl+C copies \u{b7} Esc clears",
                    ),
            );
        }
        // only when the content is taller than the viewport and the person has scrolled up away from the end
        let max = f32::from(lu.list.max_offset_for_scrollbar().y);
        let at = -f32::from(lu.list.scroll_px_offset_for_scrollbar().y);
        self.note_chat_shape(at, max, lu.live.view.convo.items.len());
        if jump_visible(max, at) {
            wrap = wrap.child(
                div()
                    .id("jump-latest")
                    .absolute()
                    .bottom(px(10.))
                    .right(px(24.))
                    .px(px(12.))
                    .py(px(4.))
                    .rounded(px(14.))
                    .border_1()
                    .border_color(hsla(t::ACCENT))
                    .bg(hsla(t::ELEVATED))
                    .text_color(strong())
                    .cursor_pointer()
                    .child("\u{2193} Jump to latest")
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(lu) = &mut this.live {
                            lu.stick();
                        }
                        cx.notify();
                    })),
            );
        }
        wrap.into_any_element()
    }

    /// Row `ix` of the chat list, with the gap below it.
    fn row(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(lu) = &self.live else {
            return div().into_any_element();
        };
        let c = lu.live.convo();
        // everything but the messages sits under the speaker's text (avatar column + gap)
        let under = |d: AnyElement| div().ml(px(INDENT)).child(d).into_any_element();
        let el = match lu.rows.get(ix) {
            Some(super::driver::Row::Item(i)) => match c.items.get(*i) {
                Some(it @ (Item::User(_) | Item::Assistant { .. })) => self.item(*i, it, cx),
                Some(it) => under(self.item(*i, it, cx)),
                None => div().into_any_element(),
            },
            Some(super::driver::Row::Plan) => under(self.plan_card().into_any_element()),
            Some(super::driver::Row::Activity) => under(self.activity_line(lu)),
            None => div().into_any_element(),
        };
        // the row a click in Recent Activity jumped to glows for a moment
        let flash = match (lu.rows.get(ix), lu.flash) {
            (Some(super::driver::Row::Item(i)), Some((f, until))) => {
                *i == f && crate::live::now_ms() < until
            }
            _ => false,
        };
        // Cmd/Ctrl+A: the rows built tint like a selection; the text copied is the whole transcript
        let all = self
            .ts
            .chat_all
            .then(|| gpui_component::Theme::global(cx).selection);
        div()
            .pb(px(10.))
            .on_mouse_down(
                gpui::MouseButton::Right,
                cx.listener(move |this, ev: &gpui::MouseDownEvent, window, cx| {
                    this.open_chat_menu(ix, ev.position, window, cx)
                }),
            )
            .child(
                div()
                    .rounded(px(6.))
                    .when(flash, |d| d.bg(with_alpha(hsla(t::ACCENT), 0.22)))
                    .when_some(all, |d, c| d.bg(c))
                    .child(el),
            )
            .into_any_element()
    }

    /// The working line, as the Claude Code CLI draws it: a spinner glyph, a verb, then (elapsed, tokens, esc
    /// hint). Elapsed is from the task's start event, tokens from the usage of its finished turns (left out
    /// while there are none); a running tool or sub-agent names itself instead of the verb.
    fn activity_line(&self, lu: &super::driver::LiveUi) -> AnyElement {
        let c = &lu.live.view.convo;
        let motion = lu.cfg.tui.motion;
        let now = crate::live::now_ms();
        let secs = c
            .task_started_ms()
            .map_or(0, |t0| ((now - t0) / 1000).max(0) as u64);
        use super::activity::{Activity, activity_of};
        let act = activity_of(&lu.live).unwrap_or(Activity::Thinking);
        let waiting = act == Activity::Approval;
        let what = match &act {
            Activity::Approval => "waiting for your approval".to_string(),
            Activity::Compacting => "Compacting the conversation\u{2026}".to_string(),
            Activity::Agent(kind) => format!("{kind} agent working\u{2026}"),
            Activity::Tool(tool) => format!("Running {tool}\u{2026}"),
            Activity::Verifying => "Verifying the result\u{2026}".to_string(),
            Activity::Starting if lu.live.starting_distro => {
                format!("{}\u{2026}", crate::wsl::STARTING)
            }
            Activity::Starting => "Starting the session\u{2026}".to_string(),
            Activity::Thinking => format!("{}\u{2026}", activity_verb(secs)),
        };
        let tone = if waiting {
            hsla(t::WARN)
        } else {
            hsla(t::ACCENT)
        };
        let mut meta = vec![];
        if c.task_started_ms().is_some() {
            meta.push(elapsed_label(secs));
        }
        if c.task_tokens() > 0 {
            meta.push(format!("\u{2193} {} tokens", token_label(c.task_tokens())));
        }
        meta.push(
            if waiting {
                "answer below"
            } else {
                "esc to interrupt"
            }
            .to_string(),
        );
        let line = div()
            .id("activity-line")
            .flex()
            .items_center()
            .gap(px(8.))
            .child(
                div()
                    .w(px(14.))
                    .flex_none()
                    .text_color(tone)
                    .child(if motion { spinner_glyph(now) } else { "*" }),
            )
            .child(div().text_color(tone).child(what))
            .child(
                div()
                    .text_color(dim())
                    .child(format!("({})", meta.join(" \u{b7} "))),
            );
        if motion {
            // frames while busy: the glyph and the clock are read again on every one
            use gpui::AnimationExt as _;
            line.with_animation(
                "activity-frames",
                gpui::Animation::new(std::time::Duration::from_millis(800))
                    .repeat()
                    .with_max_fps(crate::widgets::chrome::ANIM_FPS),
                |el, _| el,
            )
            .into_any_element()
        } else {
            line.into_any_element()
        }
    }

    fn plan_card(&self) -> Div {
        let Some(lu) = &self.live else { return div() };
        let steps = &lu.live.convo().plan;
        div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .p(px(10.))
            .border_1()
            .border_color(hsla(t::BORDER))
            .rounded(px(layout::PANEL_RADIUS))
            .child(
                div()
                    .text_color(strong())
                    .font_weight(FontWeight::MEDIUM)
                    .child("Plan"),
            )
            .children(steps.iter().enumerate().map(|(n, s)| {
                let (mark, c) = match s.state {
                    StepState::Done => ("\u{2611}", hsla(t::SUCCESS)),
                    StepState::Active => ("\u{25D0}", hsla(t::ACCENT)),
                    StepState::Todo => ("\u{2610}", dim()),
                };
                div()
                    .flex()
                    .gap(px(8.))
                    .child(div().text_color(c).child(mark))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .text_color(if s.state == StepState::Done {
                                dim()
                            } else {
                                text()
                            })
                            .child(SelText::new(("plan-step", n), s.text.clone())),
                    )
            }))
    }

    fn item(&self, idx: usize, it: &Item, cx: &mut Context<Self>) -> AnyElement {
        let Some(lu) = &self.live else {
            return div().into_any_element();
        };
        // `HH:MM` of the event that made the row
        let time = lu.live.convo().time_of(idx).map_or(String::new(), |ms| {
            super::snapshot::clock(ms, lu.cfg.tz_min)[..5].to_string()
        });
        match it {
            Item::User(s) => {
                let (head, quoted) = super::quote::split(s);
                msg(
                    div()
                        .size_full()
                        .rounded(px(7.))
                        .border_1()
                        .border_color(hsla(t::BORDER))
                        .overflow_hidden()
                        .child(
                            div()
                                .size_full()
                                .rounded(px(6.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .bg(hsla(t::INFO))
                                .child(icon("user", 14., hsla(t::BG))),
                        ),
                    "YOU",
                    hsla(t::INFO),
                    &time,
                    div()
                        .text_color(strong())
                        .child(SelText::new(("user-text", idx), head))
                        .children(super::quote::blocks(idx, &quoted)),
                )
                .into_any_element()
            }
            Item::Assistant {
                text: s,
                streaming,
                tainted,
            } => msg(
                div().size_full().child(
                    crate::brand::avatar_img(32.)
                        .size_full()
                        .object_fit(gpui::ObjectFit::Contain),
                ),
                "SYNTHESIS",
                hsla(t::ACCENT),
                &time,
                div().min_w(px(0.)).text_color(strong()).child(
                    match self.assistant_blocks(idx, s, *streaming, *tainted, cx) {
                        Some(blocks) => blocks,
                        None => AssistantMd::new(("assistant", idx), s.clone()).into_any_element(),
                    },
                ),
            )
            .into_any_element(),
            Item::Thinking(s) => div()
                .pl(px(10.))
                .border_l_2()
                .border_color(hsla(t::BORDER))
                .text_color(dim())
                .italic()
                .child(SelText::new(("thinking", idx), s.clone()))
                .into_any_element(),
            Item::Tool { .. } => self.tool_card(idx, it, cx),
            Item::Verification { status, summary } => {
                let ok = status == "passed";
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_color(if ok { hsla(t::SUCCESS) } else { hsla(t::WARN) })
                            .child(SelText::new(
                                ("verif", idx),
                                format!(
                                    "{} verification {status}",
                                    if ok { "\u{2713}" } else { "!" }
                                ),
                            )),
                    )
                    .child(
                        self.clamped(
                            format!("row-{idx}"),
                            wrap_rows(summary, self.centre_w - INDENT - 40., preformatted(summary))
                                .into_iter()
                                .map(|l| (l, dim(), None))
                                .collect(),
                            preformatted(summary),
                            cx,
                        ),
                    )
                    .into_any_element()
            }
            Item::Checks {
                rows,
                total,
                done,
                summary,
            } => self.checks_card(idx, rows, *total, done.as_deref(), summary, cx),
            Item::Approval { prompt, state, .. } => {
                let (word, c) = match state {
                    ApprovalState::Pending => ("waiting for you", hsla(t::WARN)),
                    ApprovalState::Allowed => ("allowed", hsla(t::SUCCESS)),
                    ApprovalState::Denied => ("denied", hsla(t::ERROR)),
                };
                div()
                    .flex()
                    .gap(px(8.))
                    .child(div().text_color(c).child(format!("permission {word}")))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .text_color(dim())
                            .child(SelText::code(("approval", idx), prompt.clone(), vec![])),
                    )
                    .into_any_element()
            }
            Item::Notice { warning, text: s } => {
                let c = if *warning { hsla(t::WARN) } else { dim() };
                let mono = preformatted(s);
                let rows = wrap_rows(s, self.centre_w - INDENT - 40., mono);
                self.clamped(
                    format!("row-{idx}"),
                    rows.into_iter().map(|l| (l, c, None)).collect(),
                    mono,
                    cx,
                )
                .text_color(c)
                .into_any_element()
            }
            Item::Agent { kind, running, .. } => div()
                .flex()
                .items_center()
                .gap(px(8.))
                .text_color(dim())
                .child(super::panels::dot(hsla(t::ACCENT), *running))
                .child(format!(
                    "{kind} agent {}",
                    if *running {
                        "running in the background"
                    } else {
                        "finished"
                    }
                ))
                .into_any_element(),
            Item::Internal(s) => self
                .clamped(
                    format!("row-{idx}"),
                    wrap_rows(s, self.centre_w - INDENT - 40., preformatted(s))
                        .into_iter()
                        .map(|l| (l, dim(), None))
                        .collect(),
                    preformatted(s),
                    cx,
                )
                .into_any_element(),
            Item::TaskEnd {
                ok,
                text: s,
                word,
                checks,
            } => {
                // unverified / blocked / cancelled are a warning, failed is an error, never green
                let (mark, c) = match (*ok, word.as_str()) {
                    (true, _) => ("\u{2713}", hsla(t::SUCCESS)),
                    (_, "unverified" | "blocked" | "cancelled") => ("!", hsla(t::WARN)),
                    _ => ("\u{2717}", hsla(t::ERROR)),
                };
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(div().text_color(c).child(format!("{mark} {s}")))
                    .child(
                        self.clamped(
                            format!("row-{idx}"),
                            wrap_rows(checks, self.centre_w - INDENT - 40., preformatted(checks))
                                .into_iter()
                                .map(|l| (l, dim(), None))
                                .collect(),
                            preformatted(checks),
                            cx,
                        ),
                    )
                    .into_any_element()
            }
        }
    }

    /// Output rows clipped to [`COLLAPSED_LINES`] with a "Show more" / "Show less" toggle (state kept in
    /// `expanded` under `key`). Every block of command or tool output in the chat goes through here.
    fn clamped(
        &self,
        key: String,
        rows: Vec<(String, gpui::Hsla, Option<gpui::Hsla>)>,
        mono: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let open = self
            .live
            .as_ref()
            .is_some_and(|lu| lu.live.expand_all || lu.live.expanded.contains(&key));
        let total = rows.len();
        let cut = !open && total > COLLAPSED_LINES;
        let more = total - COLLAPSED_LINES.min(total);
        div()
            .flex()
            .flex_col()
            .children(
                rows.into_iter()
                    .take(if cut { COLLAPSED_LINES } else { usize::MAX })
                    .enumerate()
                    .map(|(n, (s, fg, bg))| {
                        let d = line_box(
                            gpui::ElementId::NamedInteger(format!("out-{key}").into(), n as u64),
                            &s,
                            fg,
                            mono,
                        );
                        match bg {
                            Some(b) => d.bg(b),
                            None => d,
                        }
                    }),
            )
            .when(cut || (open && total > COLLAPSED_LINES), |d| {
                d.child(
                    div()
                        .id(gpui::SharedString::from(format!("more-{key}")))
                        .debug_selector({
                            let k = format!("more-{key}");
                            move || k.clone()
                        })
                        .cursor_pointer()
                        .text_color(hsla(t::ACCENT))
                        .child(toggle_label(cut, more))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(lu) = &mut this.live {
                                let e = &mut lu.live.expanded;
                                if !e.remove(&key) {
                                    e.insert(key.clone());
                                }
                                lu.dirty = true;
                            }
                            cx.notify();
                        })),
                )
            })
    }

    /// The completion gate's checks: a title, then one row per check (spinner while it runs, the
    /// result mark after it, its duration) and under a check that did not pass the end of its output,
    /// clipped like every output block.
    fn checks_card(
        &self,
        idx: usize,
        rows: &[CheckRow],
        total: usize,
        done: Option<&str>,
        summary: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let motion = self.live.as_ref().is_some_and(|lu| lu.cfg.tui.motion);
        let finished = rows
            .iter()
            .filter(|r| r.state != CheckState::Running)
            .count();
        let (word, c) = match done {
            Some("passed") => ("passed".to_string(), hsla(t::SUCCESS)),
            Some("failed") => ("failed".to_string(), hsla(t::ERROR)),
            Some("ended") => ("interrupted".to_string(), dim()),
            Some(w) => (w.to_string(), hsla(t::WARN)),
            None => (format!("{finished}/{total}"), hsla(t::WARN)),
        };
        div()
            .id(("checks", idx))
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(div().text_color(c).child(SelText::new(
                ("checks-head", idx),
                format!("verification {word}"),
            )))
            .children(rows.iter().enumerate().map(|(i, r)| {
                let (mark, fg) = match r.state {
                    CheckState::Running if motion => {
                        (spinner_glyph(crate::live::now_ms()), hsla(t::WARN))
                    }
                    CheckState::Running => ("*", hsla(t::WARN)),
                    CheckState::Passed => ("\u{2713}", hsla(t::SUCCESS)),
                    CheckState::Failed => ("\u{2717}", hsla(t::ERROR)),
                    CheckState::Unverified | CheckState::Blocked => ("!", hsla(t::WARN)),
                };
                let secs = if r.state == CheckState::Running {
                    String::new()
                } else {
                    format!("  {:.1}s", r.duration_ms as f64 / 1000.)
                };
                div()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex()
                            .gap(px(8.))
                            .child(div().flex_none().text_color(fg).child(mark))
                            .child(div().flex_none().text_color(text()).child(SelText::new(
                                ("check-name", idx * 1000 + i),
                                r.name.clone(),
                            )))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .truncate()
                                    .text_color(dim())
                                    .whitespace_nowrap()
                                    .child(SelText::code(
                                        ("check-cmd", idx * 1000 + i),
                                        format!(
                                            "{}{secs}",
                                            r.command.as_deref().unwrap_or("(nothing to run)")
                                        ),
                                        vec![],
                                    )),
                            ),
                    )
                    .when(
                        !matches!(r.state, CheckState::Running | CheckState::Passed)
                            && !r.tail.trim().is_empty(),
                        |d| {
                            d.child(
                                div().pl(px(20.)).child(
                                    self.clamped(
                                        format!("row-{idx}-{i}"),
                                        wrap_rows(
                                            &r.tail,
                                            self.centre_w - INDENT - 40. - 22.5,
                                            true,
                                        )
                                        .into_iter()
                                        .map(|l| (l, dim(), None))
                                        .collect(),
                                        true,
                                        cx,
                                    ),
                                ),
                            )
                        },
                    )
            }))
            .when(done.is_some() && !summary.is_empty(), |d| {
                d.child(div().text_color(dim()).child(SelText::new(
                    ("checks-sum", idx),
                    synthesis_harness::sanitize_for_display(summary),
                )))
            })
            .into_any_element()
    }

    /// Opens a clipped card whole, or clips it again (the state of its "Show more" too).
    pub(super) fn toggle_card(&mut self, key: &str, cx: &mut Context<Self>) {
        if let Some(lu) = &mut self.live {
            let e = &mut lu.live.expanded;
            if !e.remove(key) {
                e.insert(key.to_string());
            }
            lu.dirty = true;
        }
        cx.notify();
    }

    /// One tool call: the header (icon, title, what it did, badges, state glyph, chevron) and the rows
    /// `toolview::shape` made for its kind. A click on the header opens or clips the body.
    fn tool_card(&self, idx: usize, it: &Item, cx: &mut Context<Self>) -> AnyElement {
        let Item::Tool { id, name, .. } = it else {
            return div().into_any_element();
        };
        let lu = self.live.as_ref();
        let open = lu.is_some_and(|lu| lu.live.expand_all || lu.live.expanded.contains(id));
        // shaped once per change of the call, not on every paint
        thread_local! {
            static CARDS: std::cell::RefCell<toolview::CardCache> = std::cell::RefCell::default();
        }
        let cols = cols_for(self.centre_w - INDENT - 40.);
        let Some(card) = CARDS.with(|c| c.borrow_mut().get(it, open, cols)) else {
            return div().into_any_element();
        };
        let (mark, c) = match card.glyph {
            Glyph::Running => (
                if lu.is_some_and(|lu| lu.cfg.tui.motion) {
                    spinner_glyph(crate::live::now_ms())
                } else {
                    card.glyph.mark()
                },
                hsla(t::WARN),
            ),
            Glyph::Ok => (card.glyph.mark(), hsla(t::SUCCESS)),
            Glyph::Error => (card.glyph.mark(), hsla(t::ERROR)),
            Glyph::Denied | Glyph::Interrupted => (card.glyph.mark(), dim()),
        };
        let (ic, kind_col) = tool_look(name);
        let tid0 = id.clone();
        let chev = if open {
            "chevron-down"
        } else {
            "chevron-right"
        };
        let gutter_w = card.gutter as f32 * crate::brand::CODE_EM * 12.5 + 10.;
        let mut head = div()
            .id(("tool-head", idx))
            .debug_selector({
                let k = format!("tool-head-{id}");
                move || k.clone()
            })
            .flex()
            .items_center()
            .gap(px(10.))
            .px(px(10.))
            .py(px(7.))
            .cursor_pointer()
            .hover(|d| d.bg(super::with_alpha_white(0.03)))
            // one click on the header opens a clipped card, the next clips it again (the chevron is part
            // of the header; the body, where text is selected, is not)
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_card(&tid0, cx)))
            .child(icon(ic, 16., kind_col))
            .child(
                div()
                    .flex_none()
                    .text_color(kind_col)
                    .font_weight(FontWeight::MEDIUM)
                    .child(tool_title(name)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .gap(px(8.))
                    .overflow_hidden()
                    .child(
                        div()
                            .flex_none()
                            .max_w_full()
                            .truncate()
                            .text_color(text())
                            .font_family(crate::brand::CODE_FONT)
                            .child(card.head.clone()),
                    )
                    .when(!card.sub.is_empty(), |d| {
                        d.child(
                            div()
                                .min_w(px(0.))
                                .truncate()
                                .text_color(dim())
                                .child(card.sub.clone()),
                        )
                    }),
            )
            .children(card.badges.iter().map(|b| {
                div()
                    .flex_none()
                    .text_color(tone_fg(b.tone))
                    .child(b.text.clone())
            }))
            .child(div().flex_none().text_color(c).child(mark));
        if card.collapsible {
            let tid1 = id.clone();
            head = head.child(
                div()
                    .id(("tool-chev", idx))
                    .flex_none()
                    .cursor_pointer()
                    .text_color(dim())
                    .child(icon(chev, 14., dim()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.toggle_card(&tid1, cx);
                    })),
            );
        }
        let mut card_el = div()
            .flex()
            .flex_col()
            .border_1()
            .border_color(hsla(t::BORDER))
            .rounded(px(6.))
            .bg(super::with_alpha_black(0.6))
            .overflow_hidden()
            .child(head);
        if !card.rows.is_empty() {
            card_el = card_el.child(div().px(px(10.)).py(px(4.)).flex().flex_col().children(
                card.rows.iter().enumerate().map(|(n, r)| {
                    let (fg, bg) = (tone_fg(r.tone), tone_bg(r.tone));
                    let id = gpui::ElementId::NamedInteger(format!("card-{idx}").into(), n as u64);
                    let line = if r.text.is_empty() {
                        div().child(" ")
                    } else {
                        let colours = if r.code {
                            syntax::highlights(&r.text)
                        } else {
                            vec![]
                        };
                        div().child(SelText::code(id, r.text.clone(), colours))
                    };
                    div()
                        .flex()
                        .font_family(crate::brand::CODE_FONT)
                        .text_color(fg)
                        .when_some(bg, |d, b| d.bg(b))
                        .when(card.gutter > 0, |d| {
                            d.child(
                                div()
                                    .flex_none()
                                    .w(px(gutter_w))
                                    .pr(px(8.))
                                    .text_right()
                                    .text_color(dim())
                                    .child(r.no.map(|n| n.to_string()).unwrap_or_default()),
                            )
                        })
                        .child(line.flex_1().min_w(px(0.)).whitespace_normal())
                }),
            ));
        }
        // the sub-agent this very call started (`subagent.started.tool_call_id`), if its pane exists
        let pane = lu.and_then(|lu| {
            lu.live
                .view
                .panes
                .subs
                .iter()
                .find(|a| a.tool_call_id.as_deref() == Some(id))
                .map(|a| a.id.clone())
        });
        if card.collapsible || pane.is_some() {
            let more = card.hidden;
            card_el = card_el.child(
                div()
                    .px(px(10.))
                    .pb(px(4.))
                    .flex()
                    .gap(px(14.))
                    .when(card.collapsible, |d| {
                        let key = id.clone();
                        d.child(
                            div()
                                .id(gpui::SharedString::from(format!("more-{id}")))
                                .debug_selector({
                                    let k = format!("more-{id}");
                                    move || k.clone()
                                })
                                .cursor_pointer()
                                .text_color(hsla(t::ACCENT))
                                .child(match (open, more) {
                                    (false, n) => {
                                        format!("+{n} line{}", if n == 1 { "" } else { "s" })
                                    }
                                    (true, 0) => "Show less".to_string(),
                                    (true, n) => format!("Show less (+{n} not shown)"),
                                })
                                .on_click(
                                    cx.listener(move |this, _, _, cx| this.toggle_card(&key, cx)),
                                ),
                        )
                    })
                    .when_some(pane, |d, sub| {
                        d.child(
                            div()
                                .id(("tool-pane", idx))
                                .cursor_pointer()
                                .text_color(hsla(t::ACCENT))
                                .child("Open agent pane")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.ts.sub = Some(sub.clone());
                                    this.ts.tab = super::ChatTab::Chat;
                                    cx.notify();
                                })),
                        )
                    }),
            );
        }
        card_el.into_any_element()
    }

    pub(super) fn welcome(&self) -> Div {
        let s = &self.snap;
        div()
            .flex_1()
            .min_h(px(0.))
            .overflow_hidden()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(6.))
            .child(
                div()
                    .size(px(128.))
                    .child(crate::brand::mark_img(128.).size(px(128.))),
            )
            .child(super::tracked("SYNTHESIS", 16., 0.32, strong()))
            .child(div().text_color(dim()).child("Autonomous coding agent"))
            .child(
                div()
                    .mt(px(12.))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .w_full()
                    .max_w(px(560.))
                    .px(px(16.))
                    .children(s.tips.iter().map(|tip| {
                        div()
                            .flex()
                            .gap(px(8.))
                            .child(div().text_color(hsla(t::ACCENT)).child("\u{00B7}"))
                            .child(div().child(tip.clone()))
                    })),
            )
    }

    /// The live prompt: the text box, the queue count, the search line and the completion popup.
    pub(super) fn live_prompt(&self, cx: &mut Context<Self>) -> Div {
        let Some(lu) = &self.live else { return div() };
        let l = &lu.live;
        let mut col = div().flex().flex_col().flex_none();
        if let Some(c) = &lu.comp {
            col = col.child(
                div()
                    .debug_selector(|| "completion".to_string())
                    .mx(px(12.))
                    .mb(px(4.))
                    .p(px(4.))
                    .border_1()
                    .border_color(hsla(t::BORDER))
                    .rounded(px(layout::PANEL_RADIUS))
                    .bg(hsla(t::ELEVATED))
                    .children(c.items.iter().enumerate().map(|(i, (label, detail))| {
                        div()
                            .flex()
                            .gap(px(12.))
                            .px(px(8.))
                            .rounded(px(4.))
                            .when(i == c.sel, |d| d.bg(hsla(t::BORDER)))
                            .child(
                                div()
                                    .flex_none()
                                    .text_color(if i == c.sel { strong() } else { text() })
                                    .child(label.clone()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .truncate()
                                    .text_color(dim())
                                    .child(detail.clone()),
                            )
                    })),
            );
        }
        if let Some((needle, _)) = &lu.search {
            col = col.child(
                div()
                    .mx(px(12.))
                    .mb(px(2.))
                    .text_color(dim())
                    .child(format!(
                        "(history search) `{needle}`  Ctrl+R older, Enter keeps, Esc leaves"
                    )),
            );
        }
        if !l.images.is_empty() {
            col = col.child(
                div()
                    .mx(px(12.))
                    .mb(px(2.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .children(l.images.iter().enumerate().map(|(i, a)| {
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .pl(px(8.))
                            .rounded(px(10.))
                            .border_1()
                            .border_color(hsla(t::ACCENT))
                            .text_color(strong())
                            .child(format!("{} {:.1} MB", a.name, a.bytes as f64 / 1e6))
                            .child(
                                div()
                                    .id(("unattach", i))
                                    .debug_selector(move || format!("unattach-{i}"))
                                    .flex_none()
                                    .px(px(6.))
                                    .rounded_r(px(10.))
                                    .text_color(dim())
                                    .cursor_pointer()
                                    .hover(|d| d.text_color(strong()))
                                    .child("\u{d7}")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(lu) = &mut this.live {
                                            lu.live.remove_image(i);
                                            lu.dirty = true;
                                        }
                                        cx.notify();
                                    })),
                            )
                    }))
                    .child(div().text_color(dim()).child("/images clear drops them")),
            );
        }
        // queued lines: one clipped row each, with "Send now" and remove; accepted sent-now lines wait below them
        let small = |id: String, label: &'static str| {
            div()
                .id(gpui::SharedString::from(id))
                .flex_none()
                .px(px(6.))
                .rounded(px(4.))
                .border_1()
                .border_color(hsla(t::BORDER))
                .text_color(strong())
                .cursor_pointer()
                .child(label)
        };
        col = col
            .children(l.queue.iter().enumerate().map(|(i, q)| {
                let command = q.starts_with('/') || q.starts_with('!');
                div()
                    .debug_selector(move || format!("queued-{i}"))
                    .mx(px(12.))
                    .mb(px(2.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .text_color(dim())
                    .child(div().flex_none().child("queued"))
                    .child(div().flex_1().min_w(px(0.)).truncate().child(clip(q, 200)))
                    .when(!command, |d| {
                        d.child(small(format!("send-now-{i}"), "Send now").on_click(
                            cx.listener(move |this, _, _, cx| this.queue_row(i, true, cx)),
                        ))
                    })
                    .child(
                        small(format!("unqueue-{i}"), "\u{d7}").on_click(
                            cx.listener(move |this, _, _, cx| this.queue_row(i, false, cx)),
                        ),
                    )
            }))
            .children(l.pending.iter().map(|(_, to, q)| {
                div()
                    .mx(px(12.))
                    .mb(px(2.))
                    .flex()
                    .gap(px(8.))
                    .text_color(dim())
                    .child(div().flex_none().child(format!(
                        "sent now to @{}, delivered at the next step",
                        label(to)
                    )))
                    .child(div().flex_1().min_w(px(0.)).truncate().child(clip(q, 200)))
            }));
        if l.busy && l.target != "main" {
            col = col.child(
                div()
                    .mx(px(12.))
                    .mb(px(2.))
                    .text_color(strong())
                    .child(format!(
                        "to @{} (Ctrl+T cycles, Esc cancels the task)",
                        l.target
                    )),
            );
        }
        if let Some(to) = &l.send_to {
            col = col.child(
                div()
                    .mx(px(12.))
                    .mb(px(2.))
                    .text_color(strong())
                    .child(format!(
                        "to {} (Enter sends once, Esc or Ctrl+T clears)",
                        to.label
                    )),
            );
        }
        // header hidden: the drawer handles (a narrow window has no other opener) and the pending count
        if let Some((left, right)) = self.input_strip
            && let Some(strip) = self.input_strip_row(left, right, l.dialogs.len(), cx)
        {
            col = col.child(strip);
        }
        let chat_focused = l.focus == crate::live::Focus::Chat;
        col.child(input_box(
            div()
                .relative()
                .flex_1()
                .min_w(px(0.))
                .child(NativeCaret(false))
                .child(Textarea::new(&lu.prompt).appearance(false).bordered(false))
                .child(NativeCaret(true))
                .child(block_cursor(
                    lu.prompt.clone(),
                    lu.blink.clone(),
                    chat_focused,
                    self.window_active,
                )),
            chat_focused,
            Some(Box::new(cx.listener(|this, _, window, cx| {
                this.submit_prompt(false, window, cx)
            }))),
        ))
    }
}

impl TuiView {
    /// The strip over the input while the header is hidden: a handle per slide-over column that has no other
    /// opener (with its shortcut), and the count of dialogs that wait for the person. `None` when it would be empty.
    fn input_strip_row(
        &self,
        left: bool,
        right: bool,
        needs: usize,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if !left && !right && needs == 0 {
            return None;
        }
        let key = if cfg!(target_os = "macos") {
            "Cmd"
        } else {
            "Ctrl"
        };
        let handle = |side: super::Side,
                      id: &'static str,
                      glyph: &'static str,
                      k: &'static str,
                      cx: &mut Context<Self>| {
            div()
                .id(id)
                .debug_selector(|| id.to_string())
                .flex_none()
                .flex()
                .items_center()
                .gap(px(6.))
                .px(px(8.))
                .h(px(22.))
                .rounded(px(6.))
                .border_1()
                .border_color(hsla(t::BORDER))
                .text_color(dim())
                .cursor_pointer()
                .when(self.drawer == Some(side), |d| {
                    d.bg(with_alpha(hsla(t::ACCENT), 0.18))
                })
                .hover(|d| d.text_color(strong()))
                .on_click(cx.listener(move |this, _, _, cx| this.toggle_drawer(side, cx)))
                .child(icon(glyph, 14., text()))
                .child(format!("{key}+{k}"))
        };
        Some(
            div()
                .debug_selector(|| "input-strip".to_string())
                .mx(px(12.))
                .mb(px(6.))
                .flex()
                .items_center()
                .gap(px(8.))
                .when(left, |d| {
                    d.child(handle(super::Side::Left, "handle-left", "folder", "B", cx))
                })
                .when(right, |d| {
                    d.child(handle(
                        super::Side::Right,
                        "handle-right",
                        "network",
                        "I",
                        cx,
                    ))
                })
                .child(div().flex_1())
                .when(needs > 0, |d| {
                    d.child(
                        div()
                            .debug_selector(|| "need-you".to_string())
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(super::panels::dot(
                                self.attention_colour().unwrap_or(hsla(t::WARN)),
                                false,
                            ))
                            .text_color(strong())
                            .child(super::snapshot::need_label(needs)),
                    )
                }),
        )
    }
}

/// The "Jump to latest" pill shows only when there is something to scroll (`max` px of scroll range) and the view
/// is more than a few px above the end (`at` px from the top); new output below the fold keeps it shown.
fn jump_visible(max: f32, at: f32) -> bool {
    const TOLERANCE: f32 = 4.;
    max > TOLERANCE && at < max - TOLERANCE
}

const SPINNER: [&str; 10] = [
    "\u{280b}", "\u{2819}", "\u{2839}", "\u{2838}", "\u{283c}", "\u{2834}", "\u{2826}", "\u{2827}",
    "\u{2807}", "\u{280f}",
];
const VERBS: [&str; 8] = [
    "Thinking",
    "Reasoning",
    "Pondering",
    "Analyzing",
    "Synthesizing",
    "Working",
    "Considering",
    "Planning",
];

/// Braille spinner frame at `ms` (one frame per 80 ms).
pub(super) fn spinner_glyph(ms: i64) -> &'static str {
    SPINNER[(ms.max(0) / 80) as usize % SPINNER.len()]
}

/// The verb of the working line: a new one every 4 s of the task.
fn activity_verb(elapsed_s: u64) -> &'static str {
    VERBS[(elapsed_s / 4) as usize % VERBS.len()]
}

/// `45s`, `2m 05s`.
fn elapsed_label(s: u64) -> String {
    if s < 60 {
        format!("{s}s")
    } else {
        format!("{}m {:02}s", s / 60, s % 60)
    }
}

/// `850`, `1.2k`, `12k`, `1.5M`.
fn token_label(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1_000..=9_999 => format!("{:.1}k", n as f64 / 1e3),
        10_000..=999_999 => format!("{}k", n / 1000),
        _ => format!("{:.1}M", n as f64 / 1e6),
    }
}

/// Blink state of the prompt's block caret: where the caret was when it last moved (or the text last
/// changed) and whether a repaint timer is already waiting.
#[derive(Clone, Default)]
pub struct Blink {
    seen: std::rc::Rc<std::cell::Cell<Option<(usize, usize, std::time::Instant)>>>,
    armed: std::rc::Rc<std::cell::Cell<bool>>,
}

const BLINK_MS: u128 = 530;

/// Whether the caret shows `elapsed_ms` after it last moved: on for 530 ms, off for 530 ms, ...
fn blink_on(elapsed_ms: u128) -> bool {
    (elapsed_ms / BLINK_MS).is_multiple_of(2)
}

/// Sets the theme's caret colour when the tree is built: the elements after it (in tree order) get that
/// colour, since the input reads it when its own `render` runs. Used as a pair around the prompt so only the
/// prompt loses the library's thin bar; every other input keeps it.
#[derive(IntoElement)]
struct NativeCaret(bool);

impl RenderOnce for NativeCaret {
    fn render(self, _: &mut gpui::Window, cx: &mut gpui::App) -> impl IntoElement {
        cx.global_mut::<gpui_component::Theme>().caret = if self.0 {
            hsla(t::PEARL)
        } else {
            // not fully transparent: the input's own view re-resolves an alpha-0 caret to its text colour
            // whenever it re-renders (blink, focus), which brought the thin bar back
            gpui::hsla(0., 0., 0., 0.001)
        };
        div().size_0()
    }
}

/// The block caret shows only while the chat pane has the focus, the input holds the keys and the window is active.
fn show_caret(chat_focused: bool, input_focused: bool, window_active: bool) -> bool {
    chat_focused && input_focused && window_active
}

/// How far the text must move (positive: down) for a caret at `top` with `height` to lie inside `view`.
fn caret_shift(
    top: gpui::Pixels,
    height: gpui::Pixels,
    view: gpui::Bounds<gpui::Pixels>,
) -> Option<gpui::Pixels> {
    let (up, down) = (view.top() - top, view.bottom() - (top + height));
    if up > px(0.5) {
        Some(up)
    } else if down < px(-0.5) {
        Some(down)
    } else {
        None
    }
}

/// The prompt's caret: a block as high as the text's line box, one cell wide, blinking while the
/// prompt has the keys. The input's own thin bar is hidden by [`NativeCaret`].
fn block_cursor(
    prompt: gpui::Entity<gpui_component::input::TextareaState>,
    blink: Blink,
    chat_focused: bool,
    window_active: Option<bool>,
) -> impl IntoElement {
    gpui::canvas(
        |_, _, _| (),
        move |_, (), window, cx| {
            // `cursor_layout` is the caret before the vertical scroll (the text rect carries it): add it. A paste
            // scrolls to its caret against the viewport of the frame before the box grew (about one row), so the
            // caret can still sit below the box: scroll it in, the next frame converges
            let fix = {
                let st = prompt.read(cx);
                st.cursor_layout()
                    .zip(st.text_bounds())
                    .and_then(|((cb, lh), tb)| {
                        let dy = tb.top() - st.input_bounds().top();
                        // the whole line box, not the 17px caret in it
                        let top = cb.top() + dy - (lh - cb.size.height) / 2.;
                        caret_shift(top, lh, st.input_bounds())
                            .map(|d| (st.scroll_offset().x, dy + d))
                    })
            };
            if let Some((x, y)) = fix {
                prompt.update(cx, |s, cx| s.set_scroll_offset(gpui::point(x, y), cx));
            }
            let st = prompt.read(cx);
            let Some((mut cb, _)) = st.cursor_layout() else {
                return;
            };
            if let Some(tb) = st.text_bounds() {
                cb.origin.y += tb.top() - st.input_bounds().top();
            }
            // no block while the chat pane is not the focused one or the window is in the background
            if !show_caret(
                chat_focused,
                gpui::Focusable::focus_handle(st, cx).is_focused(window),
                window_active.unwrap_or_else(|| window.is_window_active()),
            ) {
                blink.seen.set(None);
                return;
            }
            let (cur, len) = (st.cursor(), st.value().len());
            let now = std::time::Instant::now();
            let since = match blink.seen.get() {
                Some((c, l, t0)) if (c, l) == (cur, len) => t0,
                _ => {
                    blink.seen.set(Some((cur, len, now)));
                    now
                }
            };
            let ms = now.duration_since(since).as_millis();
            if !blink.armed.replace(true) {
                let wait = (BLINK_MS - ms % BLINK_MS) as u64;
                let armed = blink.armed.clone();
                window
                    .spawn(cx, async move |cx| {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(wait))
                            .await;
                        armed.set(false);
                        cx.update(|window, _| window.refresh()).ok();
                    })
                    .detach();
            }
            if !blink_on(ms) {
                return;
            }
            // a terminal block: as wide as the char under it (half an em at least) and as high as the line box
            let under = st.value()[cur.min(len)..].chars().next();
            let em = under
                .filter(|c| !c.is_control())
                .map_or(0.5, |c| crate::brand::char_em(c).max(0.5));
            let ts = window.text_style();
            let w = ts.font_size.to_pixels(window.rem_size()) * em;
            window.paint_quad(gpui::fill(
                gpui::Bounds::new(cb.origin, gpui::size(w, cb.size.height)),
                hsla(t::PEARL),
            ));
        },
    )
    .absolute()
    .size_full()
}

/// The input box's border and the send button's border: the chat panel's own focused border (accent) while the
/// chat has the keys, the normal border otherwise.
fn input_border(focused: bool) -> gpui::Hsla {
    hsla(if focused { t::ACCENT } else { t::BORDER })
}

/// `.inputbar`: 46px box (border + 44px form), margin 0 12px 12px, the `>` prompt mark, `content`, and the
/// 28px send button. The border takes the accent while the prompt has the keys.
pub fn input_box(
    content: impl IntoElement,
    focused: bool,
    send: Option<super::panels::OnClick>,
) -> Div {
    div()
        .debug_selector(|| "prompt".to_string())
        .flex_none()
        .mx(px(12.))
        .mb(px(12.))
        .min_h(px(46.))
        .flex()
        .items_center()
        .gap(px(10.))
        .px(px(12.))
        .border_1()
        .border_color(input_border(focused))
        .rounded(px(layout::PANEL_RADIUS))
        .bg(hsla(t::SURFACE))
        .child(div().text_color(strong()).child(">"))
        .child(content)
        .child(
            div()
                .id("send")
                .debug_selector(|| "send".to_string())
                .size(px(28.))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .border_1()
                .border_color(input_border(focused))
                .when(focused, |d| d.bg(with_alpha(hsla(t::ACCENT), 0.18)))
                .cursor_pointer()
                .when_some(send, |d, f| d.on_click(f))
                .child(icon("send", 14., hsla(t::ACCENT))),
        )
}

/// The assistant's markdown, quiet (owner decision 2026-11-29, "bold is overused"): `**bold**` is Medium in the
/// strong text colour (so a line that is bold from end to end is no wall), headings are SemiBold in that colour,
/// a table's header row is centred, Medium on the elevated ground, inline `code` is amber on the elevated ground.
/// The one place of the style: a view that wants another chains on the result. (gpui-component 0.8.1 has no hook
/// for the colour of headings, so this renders through `gpui_base::TextView` with the style the component would
/// have derived.)
pub(crate) fn assistant_style(theme: &gpui_component::Theme) -> gpui_base::TextViewStyle {
    // the component's own base style (gpui-component `base_text_view_style` is crate-private)
    let radius = theme.semantic_tokens().radius.md;
    let mut table = gpui::StyleRefinement::default();
    table.corner_radii.top_left = Some(radius.into());
    table.corner_radii.top_right = Some(radius.into());
    table.corner_radii.bottom_left = Some(radius.into());
    table.corner_radii.bottom_right = Some(radius.into());
    let code_block = gpui::StyleRefinement {
        corner_radii: table.corner_radii.clone(),
        ..Default::default()
    };
    gpui_base::TextViewStyle::default()
        .with_foreground(theme.foreground)
        .with_muted_foreground(theme.muted_foreground)
        .with_link(theme.link)
        .with_selection(theme.selection)
        .with_code_background(theme.muted)
        .with_border(theme.border)
        .with_code_block(code_block)
        .with_table(table)
        .with_table_head(
            gpui::StyleRefinement::default()
                .font_weight(FontWeight::MEDIUM)
                .text_color(strong())
                .bg(hsla(t::ELEVATED)),
        )
        .with_inline_code(gpui::HighlightStyle {
            color: Some(hsla(t::WARN)),
            background_color: Some(hsla(t::ELEVATED)),
            ..Default::default()
        })
        .with_heading(|_| {
            gpui::StyleRefinement::default()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(strong())
        })
        .with_strong(strong())
        .with_strong_weight(FontWeight::MEDIUM)
        .with_centered_table_head()
        .with_dark(theme.is_dark())
}

/// Assistant prose as selectable markdown in [`assistant_style`].
#[derive(IntoElement)]
pub(crate) struct AssistantMd {
    id: gpui::ElementId,
    text: gpui::SharedString,
}

impl AssistantMd {
    pub(crate) fn new(id: impl Into<gpui::ElementId>, text: impl Into<gpui::SharedString>) -> Self {
        Self {
            id: id.into(),
            text: text.into(),
        }
    }
}

impl RenderOnce for AssistantMd {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        gpui_base::TextView::markdown(self.id, self.text)
            .style(assistant_style(cx.theme()))
            .selectable(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_code_is_amber_on_the_elevated_ground() {
        let c = assistant_style(&gpui_component::Theme::default()).inline_code();
        assert_eq!(c.color, Some(hsla(t::WARN)));
        assert_eq!(c.background_color, Some(hsla(t::ELEVATED)));
    }

    #[test]
    fn bold_is_medium_in_the_strong_colour() {
        let st = assistant_style(&gpui_component::Theme::default());
        assert_eq!(st.strong(), Some(strong()));
        assert_eq!(st.strong_weight(), Some(FontWeight::MEDIUM));
        assert_eq!(gpui_base::TextViewStyle::default().strong(), None);
        assert!(st.centers_table_head());
        assert!(!gpui_base::TextViewStyle::default().centers_table_head());
    }

    #[test]
    fn headings_are_semibold_and_neutral_at_every_level_and_keep_their_size() {
        let st = assistant_style(&gpui_component::Theme::default());
        for lvl in 1..=6 {
            let h = st.heading(lvl);
            assert_eq!(h.text.color, Some(strong()), "h{lvl}");
            assert_eq!(h.text.font_weight, Some(FontWeight::SEMIBOLD), "h{lvl}");
            assert_eq!(
                h.text.font_size, None,
                "h{lvl}: the size stays the Base default"
            );
        }
    }

    #[test]
    fn the_caret_and_the_focus_border_follow_the_chat_focus() {
        assert!(show_caret(true, true, true));
        assert!(!show_caret(false, true, true), "focus in another panel");
        assert!(!show_caret(true, false, true), "input not holding the keys");
        assert!(!show_caret(true, true, false), "window in the background");
        assert_eq!(input_border(true), hsla(t::ACCENT));
        assert_eq!(input_border(false), hsla(t::BORDER));
    }

    #[test]
    fn a_caret_outside_the_text_area_is_moved_in() {
        let view = gpui::Bounds::new(gpui::point(px(0.), px(100.)), gpui::size(px(50.), px(160.)));
        let at = |y: f32| caret_shift(px(y), px(20.), view).map(f32::from);
        assert_eq!(at(100.), None);
        assert_eq!(at(240.), None, "the last row");
        assert_eq!(at(260.), Some(-20.), "a trailing empty line under the box");
        assert_eq!(at(1200.), Some(-960.));
        assert_eq!(at(80.), Some(20.));
    }

    #[test]
    fn the_caret_blinks_530_ms_on_530_ms_off() {
        assert!(blink_on(0) && blink_on(529));
        assert!(!blink_on(530) && !blink_on(1059));
        assert!(blink_on(1060));
    }

    #[test]
    fn notices_alone_leave_the_welcome_up() {
        use super::super::driver::Row;
        let n = |t: &str| Item::Notice {
            warning: false,
            text: t.into(),
        };
        assert_eq!(notices_only(&[], &[]), Some(None));
        let items = [n("a"), n("b"), Item::User("hi".into())];
        let rows = [Row::Item(0), Row::Item(1)];
        assert_eq!(notices_only(&rows, &items), Some(Some((false, "b".into()))));
        assert_eq!(notices_only(&[Row::Item(0), Row::Item(2)], &items), None);
        assert_eq!(notices_only(&[Row::Activity], &items), None);
    }

    #[test]
    fn wrap_rows_counts_what_a_line_takes_on_screen() {
        assert_eq!(wrap_rows("a\r\nb\n\nc", 200., false), ["a", "b", "", "c"]);
        // prose is proportional: the same width takes more narrow chars than wide ones, and every row fits it
        let (i, w) = (
            wrap_rows(&"i".repeat(200), 200., false),
            wrap_rows(&"W".repeat(200), 200., false),
        );
        assert!(i.len() < w.len() && i.concat().len() == 200, "{i:?} {w:?}");
        assert!(w.iter().all(|r| crate::brand::text_w(r, 12.5) <= 200.));
        // code is 7.5 px a char, whatever the char
        for c in ["i", "W", "\u{2500}"] {
            assert_eq!(wrap_rows(&c.repeat(40), 151., true).len(), 2);
        }
        assert_eq!(wrap_rows("a\rb", 200., true), ["a", "b"]);
        assert!(wrap_rows("", 200., false).is_empty());
        assert!(preformatted("a\n  b") && preformatted("\u{2502} x"));
        assert!(!preformatted("not delivered: queued  instead\nnext"));
    }

    #[test]
    fn a_users_bang_line_is_not_repeated_above_its_card() {
        assert!(!visible(&Item::User("!ls -la".into()), false, false, false));
        assert!(visible(&Item::User("ls -la".into()), false, false, false));
    }

    #[test]
    fn the_toggle_names_what_it_does() {
        assert_eq!(toggle_label(true, 1), "Show more (1 more line)");
        assert_eq!(toggle_label(true, 7), "Show more (7 more lines)");
        assert_eq!(toggle_label(false, 7), "Show less");
    }

    #[test]
    fn the_jump_pill_shows_only_when_scrolled_up_from_a_longer_content() {
        // everything fits: nothing to scroll, no pill
        assert!(!jump_visible(0., 0.));
        // at the bottom (or within a few px of it)
        assert!(!jump_visible(500., 500.));
        assert!(!jump_visible(500., 497.));
        // scrolled up
        assert!(jump_visible(500., 200.));
        // new output arrived below the fold while scrolled up: the range grew, still scrolled up
        assert!(jump_visible(900., 200.));
    }

    #[test]
    fn the_working_line_reads_real_numbers() {
        assert_eq!(elapsed_label(45), "45s");
        assert_eq!(elapsed_label(125), "2m 05s");
        assert_eq!(token_label(850), "850");
        assert_eq!(token_label(1234), "1.2k");
        assert_eq!(token_label(12_345), "12k");
        assert_eq!(activity_verb(0), "Thinking");
        assert_eq!(activity_verb(4), "Reasoning");
        assert_ne!(spinner_glyph(0), spinner_glyph(80));
        assert_eq!(spinner_glyph(0), spinner_glyph(800));
    }

    #[test]
    fn the_quiet_chat_hides_what_a_person_does_not_need() {
        let thinking = Item::Thinking("hm".into());
        assert!(!visible(&thinking, false, false, false));
        assert!(visible(&thinking, true, false, false));
        let ap = |state| Item::Approval {
            id: "a".into(),
            tool_call_id: "t".into(),
            prompt: "p".into(),
            state,
        };
        assert!(!visible(&ap(ApprovalState::Allowed), false, false, false));
        assert!(visible(&ap(ApprovalState::Allowed), false, true, false));
        assert!(visible(&ap(ApprovalState::Pending), false, false, false));
        assert!(visible(&ap(ApprovalState::Denied), false, false, false));
        assert!(!visible(
            &Item::Assistant {
                text: " ".into(),
                streaming: false,
                tainted: false
            },
            false,
            false,
            false
        ));
        // /focus keeps the conversation and drops the work
        assert!(visible(&Item::User("x".into()), false, false, true));
        assert!(!visible(&Item::Thinking("hm".into()), true, false, true));
        // internal rows: verbose only, and never in /focus
        let internal = Item::Internal("memory: 1 note(s) retrieved (12 tokens)".into());
        assert!(!visible(&internal, false, false, false));
        assert!(visible(&internal, false, true, false));
        assert!(!visible(&internal, false, true, true));
        // what needs the person stays in the quiet chat and in /focus
        let warn = Item::Notice {
            warning: true,
            text: "budget exceeded: turns 5 / 5".into(),
        };
        assert!(visible(&warn, false, false, false) && visible(&warn, false, false, true));
    }

    /// The row list of one conversation under the quiet-chat and /focus switches.
    #[test]
    fn the_row_list_of_a_conversation_with_every_new_row_kind() {
        use synthesis_view::convo::Convo;
        let ev = |t: &str, p: serde_json::Value| -> synthesis_events::Envelope {
            serde_json::from_value(
                serde_json::json!({"v":1,"seq":1,"ts":"2026-01-01T00:00:00Z",
                "session_id":"s","task_id":null,"turn_id":null,"type":t,"payload":p}),
            )
            .unwrap()
        };
        let addr = serde_json::json!({"workspace_key":"k","workspace_label":"api","session_id":"s2","session_name":"backend","instance":"i"});
        let mut c = Convo::default();
        for e in [
            ev(
                "user.message",
                serde_json::json!({"text":"ship it","images":[]}),
            ),
            ev(
                "memory.retrieved",
                serde_json::json!({"ids":["m"],"tokens":9,"candidates":1}),
            ),
            ev(
                "hook.ran",
                serde_json::json!({"event":"Stop","hook_name":"lint","exit_code":0,"outcome":"success","duration_ms":1}),
            ),
            ev(
                "hook.ran",
                serde_json::json!({"event":"Stop","hook_name":"lint","exit_code":1,"outcome":"error","duration_ms":1}),
            ),
            ev(
                "browser.login_required",
                serde_json::json!({"origin":"https://x.test","profile":"p"}),
            ),
            ev(
                "peer.delegation.accepted",
                serde_json::json!({"delegation_id":"d","request_id":"r","from":addr,"mode":"plan","cap":"plan"}),
            ),
            ev(
                "peer.reply",
                serde_json::json!({"request_id":"r","status":"answered","text":"42","bytes":2,"duration_ms":1}),
            ),
            ev(
                "budget.exceeded",
                serde_json::json!({"budget":"turns","limit":5.0,"used":5.0}),
            ),
            ev(
                "verification.completed",
                serde_json::json!({"report_id":"r","status":"unverified","attempt":1,"summary":"cargo test: not run"}),
            ),
            ev(
                "task.ended",
                serde_json::json!({"status":"unverified","reason":"no_check_ran","usage":{"input_tokens":0,"output_tokens":0},"changed_files":[],"artifacts_root":"/x"}),
            ),
        ] {
            c.apply(&e);
        }
        let rows = |verbose, focus| -> Vec<String> {
            c.items
                .iter()
                .filter(|i| visible(i, false, verbose, focus))
                .map(|i| match i {
                    Item::User(s) => format!("user: {s}"),
                    Item::Notice { warning, text } => {
                        format!("{}: {text}", if *warning { "warn" } else { "note" })
                    }
                    Item::Internal(t) => format!("internal: {t}"),
                    Item::TaskEnd { text, checks, .. } => format!("end: {text} [{checks}]"),
                    o => format!("{o:?}"),
                })
                .collect()
        };
        let quiet = [
            "user: ship it",
            "warn: hook lint (Stop): error",
            "warn: log in to https://x.test in the browser window, then confirm",
            "note: working for peer backend (plan mode)",
            "note: peer reply: answered  42",
            "warn: budget exceeded: turns 5 / 5",
            "end: task unverified: no_check_ran [cargo test: not run]",
        ];
        assert_eq!(rows(false, false), quiet);
        let verbose = rows(true, false);
        assert_eq!(verbose.len(), quiet.len() + 2);
        assert_eq!(
            verbose[1],
            "internal: memory: 1 note(s) retrieved (9 tokens)"
        );
        assert_eq!(verbose[2], "internal: hook lint (Stop): success");
        // /focus: the conversation and what needs the person; the same with verbose
        assert_eq!(rows(false, true), quiet);
        assert_eq!(rows(true, true), quiet);
    }
}
