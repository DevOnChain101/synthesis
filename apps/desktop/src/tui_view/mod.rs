//! The TUI view: the CLI's dashboard drawn natively (docs/specs/desktop.md), rebuilt 1:1 from
//! `cli.html` in the platinum palette. Top bar; left column Workspace / Running / Session / Tools & Skills /
//! Recent Activity (prompts and agent activity in one list); centre panel (header, tabs chat | diff | terminal | browser | file
//! explorer, conversation, prompt, transcript switch, mode bar); right column Synthesis Topology, Agent
//! Status + Context, Usage & Metrics; key hint footer. It reads a `Snapshot` (see `sample`); no terminal, no
//! PTY. Panels hide with the CLI's `panels.*` keys (`layout::Hidden`).

pub mod activity;
mod browser_view;
pub mod chat;
mod chat_sel;
mod clean;
#[cfg(test)]
mod design_tests;
pub mod dialog;
pub mod driver;
pub(crate) mod embed_chat;
mod explorer_git;
mod explorer_tree;
mod filesel;
pub mod layout;
pub mod panels;
mod quote;
mod rewind;
pub(crate) mod run_block;
pub mod sample;
mod scm_view;
pub mod select;
#[cfg(feature = "shot")]
pub mod shot;
pub mod snapshot;
pub mod tabs;
mod term_pane;
pub mod topo;

use gpui::{
    Context, Div, FontWeight, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, StatefulInteractiveElement as _, Styled as _, Window, div, px,
};
use synthesis_cli_ui_render::theme as t;

use self::layout::{CARD_GAP, FOOTER_H, GAP, HEADER_H, LEFT_GAP, MIN_H, MIN_W, PAD, cols, tiers};
use self::panels::{dim, icon, strong, text};
use self::sample::{Snapshot, sample};
use crate::theme::hsla;
use crate::widgets::chrome::{self, Chip, Head, Pad, panel, panel_scroll};
use gpui::prelude::FluentBuilder as _;

pub use crate::widgets::chrome::tracked;

/// Black at `a` alpha (the tool card's `rgba(9,10,13,.6)`).
pub(crate) fn with_alpha_black(a: f32) -> Hsla {
    chrome::black_a(a)
}

pub(crate) fn with_alpha_white(a: f32) -> Hsla {
    chrome::with_alpha(gpui::white(), a)
}

/// Tools & Skills body: five 21.4px rows (`li` 1+19.4+1) and the 2px top and 6px bottom padding; the rest scrolls.
const TOOLS_MAX_H: f32 = 5. * 21.4 + 8.;

/// Icons the view draws (checked by a test).
pub const ICONS: [&str; 28] = [
    "book-open",
    "search",
    "replace",
    "folder",
    "plus",
    "git-branch",
    "chevron-down",
    "chevrons-right",
    "activity",
    "square-terminal",
    "wrench",
    "clock",
    "network",
    "sparkles",
    "cpu",
    "chart-bar",
    "message-square",
    "globe",
    "send",
    "user",
    "webhook",
    "shield",
    "users",
    "layers",
    "link",
    "database",
    "arrow-up",
    "close",
];

/// The tabs of the centre panel (`STATE.bottomTabs`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ChatTab {
    #[default]
    Chat,
    Diff,
    Terminal,
    Browser,
    Files,
}

fn t_mode_name(m: synthesis_permissions::Mode) -> String {
    synthesis_cli_ui_render::dialogs::mode_name(Some(m.as_str()))
}

impl ChatTab {
    pub const ALL: [ChatTab; 5] = [
        ChatTab::Chat,
        ChatTab::Diff,
        ChatTab::Terminal,
        ChatTab::Browser,
        ChatTab::Files,
    ];

    fn tab(self) -> chrome::Tab {
        match self {
            ChatTab::Chat => chrome::Tab {
                label: "chat",
                icon: "message-square",
                badge: None,
            },
            ChatTab::Diff => chrome::Tab {
                label: "diff",
                icon: "git-branch",
                badge: None,
            },
            ChatTab::Terminal => chrome::Tab {
                label: "terminal",
                icon: "square-terminal",
                badge: None,
            },
            ChatTab::Browser => chrome::Tab {
                label: "browser",
                icon: "globe",
                badge: None,
            },
            ChatTab::Files => chrome::Tab {
                label: "file explorer",
                icon: "folder",
                badge: None,
            },
        }
    }
}

pub struct TuiView {
    snap: Snapshot,
    /// The Topology activity of this frame (set by `render`, read by `right`) and the time it was taken at.
    topo_acts: std::collections::BTreeMap<synthesis_view::pulse::Node, synthesis_view::pulse::Act>,
    topo_now: i64,
    /// `--shot --active tools,mcp`: these nodes are held open at this time (ms) instead of the live clock.
    pub(crate) topo_force: Option<(Vec<synthesis_view::pulse::Node>, i64)>,
    /// The pending repaint of the animation (about 30 per second, only while a node is active).
    topo_tick: Option<gpui::Task<()>>,
    /// The timer of the next frame of a spinner or a blink (see `chrome::next_frame`).
    anim_tick: Option<gpui::Task<()>>,
    /// The engine, the chat and the prompt; `None` draws the sample (layout tests, `--sample`, `--shot`).
    live: Option<driver::LiveUi>,
    hidden: layout::Hidden,
    /// Width taken by chrome beside the view (the shell's rail): breakpoints use the view's own width.
    inset: f32,
    /// Height taken above the view by the window's title bar; the height tiers use the view's own height.
    top: f32,
    /// The tabs of the session shown (the pane under the centre header and what it has open), and those of the
    /// sessions left, kept by session id.
    pub(crate) ts: tabs::TabState,
    tab_sid: String,
    tabs_saved: std::collections::HashMap<String, tabs::TabState>,
    /// The project tree of the file explorer tab.
    tree: explorer_tree::Tree,
    pane_scroll: gpui::ScrollHandle,
    sub_scroll: gpui::ScrollHandle,
    /// Width of the centre column, from the last render (the tab strip wraps when it is narrower).
    centre_w: f32,
    /// False while another view of the shell is shown: the window-wide key hook then leaves the keys alone.
    pub active: bool,
    /// True while the TUI view itself is on screen (not under Settings): the only time a dialog gets keys.
    pub shown: bool,
    /// Height of the window from the last render (the dialog panel's input box takes up to 40% of it).
    win_h: f32,
    /// Scroll handles of the Tools & Skills and Recent Activity bodies (the fade shows when one is cut).
    tools_scroll: gpui::ScrollHandle,
    act_scroll: gpui::ScrollHandle,
    /// Entries Recent Activity had at the last frame (a new one scrolls it to the end when it was at the end).
    act_len: std::cell::Cell<usize>,
    /// Height of the Topology panel from the last frame, and what the Usage month section took from it then:
    /// together they say how much the column can give the section now (`layout::month_mode`).
    topo_h: std::rc::Rc<std::cell::Cell<f32>>,
    month_used: std::cell::Cell<f32>,
    /// The slide-over column that is open (only a collapsed column has one; closed by default).
    pub(crate) drawer: Option<Side>,
    /// Id of the agent request (approval, plan, question) whose first frame was drawn: Enter answers it.
    pub(crate) auto_ready: String,
    /// A popover of an embedding composer is open: it never shares the keyboard with a dialog.
    pub(crate) popover_open: bool,
    /// Side-panel sections folded to their header (by panel id), kept for the session.
    folded: std::collections::HashSet<&'static str>,
    /// `Some` with the header hidden: the drawer buttons it would hold (left, right) move to a strip over the
    /// input, which also carries the "N need you" count the header chip would show.
    input_strip: Option<(bool, bool)>,
    /// `--shot --active-window`: the window counts as active (or not) whatever the platform says.
    pub(crate) window_active: Option<bool>,
    /// The Terminal tab's personal shells (created on the first look; they outlive session switches).
    pub(crate) term: Option<gpui::Entity<term_pane::TermPane>>,
    /// `Some` when the view is one chat frame of the Super Agent surface (see [`Embed`]); `None` is the TUI view.
    pub(crate) embed: Option<Embed>,
    /// The Files pane of an embedded view holds the keys while this has the focus (made when the pane is first drawn).
    pub(crate) files_focus: Option<gpui::FocusHandle>,
    /// Run in terminal of the fenced command blocks: when each was first drawn whole, and the pending approval click.
    gate: std::cell::RefCell<synthesis_view::codeblock::Gate>,
    /// Origin of the gate's clock.
    epoch: std::time::Instant,
}

/// An embedded view asks its owner to show its Terminal pane (a Run click in the chat).
pub(crate) struct WantTerminal;
impl gpui::EventEmitter<WantTerminal> for TuiView {}

/// An embedded view asks its owner to show its Files or Diff pane (`/files`, `/diff`).
pub(crate) struct WantPane(pub ChatTab);
impl gpui::EventEmitter<WantPane> for TuiView {}

/// An embedded view was asked to resume another stored session (`/resume`): a frame is one session in one folder,
/// so its owner opens that session in its own frame (or shows the one that hosts it) and says why when it cannot.
pub(crate) struct WantStored(pub String);
impl gpui::EventEmitter<WantStored> for TuiView {}

/// The TUI view was asked to open a session the Super Agent hosts hidden (a Running row): the frame's id. The shell
/// brings that session into this view; nothing is relaunched.
pub(crate) struct WantHosted(pub String);
impl gpui::EventEmitter<WantHosted> for TuiView {}

/// A `TuiView` embedded as ONE plain-session chat frame: it draws only the chat pane, and its Terminal or
/// Browser pane (`side`) is drawn by the owner in its right sidebar through [`TuiView::embed_pane`].
#[derive(Clone, Debug, Default)]
pub(crate) struct Embed {
    pub side: Option<ChatTab>,
    /// The frame's folder (canonical): every start of this view, a recheck included, is a new session here.
    pub folder: Option<std::path::PathBuf>,
    /// The Super Agent's `ChatHost` draws the chat: this view only drives the engine and owns the Terminal and
    /// Browser panes, and its key hook leaves everything but those panes and the dialogs alone.
    pub headless: bool,
}

/// A side column of the view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
}

/// Whether Recent Activity scrolls to its end: entries were added (`was` -> `now`) and the view was at the end
/// of the old content (`offset` <= 0 px, `max` the scroll range; a few px of slack).
fn follow_activity(was: usize, now: usize, offset: f32, max: f32) -> bool {
    now > was && offset + max <= 3.
}

/// The top bar's chips: live count, workspace, session, model, effort, context on the left; health and the
/// clock on the right (shared with the Super Agent view).
pub fn top_chips(top: &sample::Top) -> (Vec<Chip>, Vec<Chip>) {
    (
        vec![
            Chip::new("", format!("{} live", top.live), hsla(t::SUCCESS)).dotted(),
            Chip::new("workspace:", top.workspace.clone(), hsla(t::INFO)),
            Chip::new("session:", top.session.clone(), hsla(t::ACCENT)),
            Chip::new("model:", top.model.clone(), hsla(t::INFO)),
            Chip::new("effort:", top.effort.clone(), hsla(t::ACCENT_LIGHT)),
            Chip::new("context:", top.ctx.clone(), hsla(t::SUCCESS)),
        ],
        vec![
            Chip::new("", top.health.clone(), hsla(t::SUCCESS)).dotted(),
            Chip::new("", top.clock.clone(), text()),
        ],
    )
}

impl TuiView {
    pub fn new(inset: f32, hidden: layout::Hidden) -> Self {
        Self {
            active: true,
            shown: true,
            win_h: 900.,
            tools_scroll: gpui::ScrollHandle::new(),
            act_scroll: gpui::ScrollHandle::new(),
            act_len: Default::default(),
            topo_h: Default::default(),
            month_used: Default::default(),
            snap: sample(),
            topo_acts: Default::default(),
            topo_now: 0,
            topo_force: None,
            topo_tick: None,
            anim_tick: None,
            live: None,
            hidden,
            inset,
            top: 0.,
            ts: Default::default(),
            tab_sid: String::new(),
            tabs_saved: Default::default(),
            tree: Default::default(),
            pane_scroll: gpui::ScrollHandle::new(),
            sub_scroll: gpui::ScrollHandle::new(),
            centre_w: 600.,
            drawer: None,
            auto_ready: String::new(),
            popover_open: false,
            folded: Default::default(),
            input_strip: None,
            window_active: None,
            term: None,
            embed: None,
            files_focus: None,
            gate: Default::default(),
            epoch: std::time::Instant::now(),
        }
    }

    /// The tab whose pane is on screen and gets the keys: the tab of the view, or the sidebar pane of an embedded
    /// one (its centre always shows the chat).
    pub(crate) fn pane_tab(&self) -> ChatTab {
        match &self.embed {
            Some(e) => e.side.unwrap_or(ChatTab::Chat),
            None => self.ts.tab,
        }
    }

    /// Opens the drawer of `side`, or closes it when it is the open one.
    pub fn toggle_drawer(&mut self, side: Side, cx: &mut Context<Self>) {
        // not while a dialog is pending: the panel above the prompt must stay in reach
        if self
            .live
            .as_ref()
            .is_some_and(|l| !l.live.dialogs.is_empty())
        {
            return;
        }
        self.drawer = if self.drawer == Some(side) {
            None
        } else {
            Some(side)
        };
        cx.notify();
    }

    /// The title bar above the view (see `ui::TITLEBAR_H`).
    pub fn set_top_inset(&mut self, h: f32) {
        self.top = h;
    }

    /// Before drawing: rebuild the snapshot from the live state when it changed, and keep the chat
    /// stuck to the newest row unless the person scrolled up.
    fn refresh(&mut self, window: &mut Window, cx: &gpui::App) {
        let Some(lu) = &mut self.live else { return };
        let _ = window;
        // The agent's own requests (approval, plan, question) are ready for Enter once their first frame is drawn
        // with nothing typed in the prompt: while the dialog is up the keys do not reach the prompt, so an empty
        // prompt means no Enter in flight was meant for it. With a draft in the prompt they stay locked until the
        // person engages the dialog (arrow, Tab or click), so a stray Enter or digit meant for the draft can never
        // approve a tool call. Digits stay locked for the broadening options ("always allow", auto mode) until the
        // person touches the dialog (`engaged`).
        if lu.prompt.read(cx).value().is_empty()
            && let Some(d) = lu.live.dialogs.first()
            && (matches!(
                d.kind,
                crate::live::DialogKind::Approval(_)
                    | crate::live::DialogKind::Plan { .. }
                    | crate::live::DialogKind::Question { .. }
            ) || d.safe_default())
        {
            // a confirmation whose default only keeps things as they are is armed the same way: Enter then only cancels
            self.auto_ready = d.ready_id();
        } else if lu.live.dialogs.is_empty() {
            // the next confirmation (same title) needs its own first frame
            self.auto_ready.clear();
        }
        // the tabs belong to the session: leaving one keeps them, coming back finds them
        if lu.live.sid != self.tab_sid && !lu.live.sid.is_empty() {
            let prev = std::mem::replace(&mut self.tab_sid, lu.live.sid.clone());
            // the first session keeps what was set before it existed (a shot's tab); a later one swaps
            if !prev.is_empty() {
                let mut old = std::mem::take(&mut self.ts);
                old.bv.sync(false); // the session left stops casting its browser
                self.tabs_saved.insert(prev, old);
                self.ts = self.tabs_saved.remove(&self.tab_sid).unwrap_or_default();
                self.tree.reset();
            }
        }
        if lu.dirty {
            lu.dirty = false;
            let _t = crate::trace::span(&lu.cfg.env, "frame: snapshot + rows (UI thread)");
            let _perf = crate::perf::timed(false);
            self.snap = snapshot::build(
                &lu.live,
                crate::live::now_ms(),
                lu.cfg.tz_min,
                lu.cfg.home.as_deref(),
            );
            lu.sync_rows();
        }
        lu.follow = lu.list.is_following_tail();
    }

    /// The top bar; a collapsed side column gets a button at the right end that opens its drawer.
    fn top_bar(&self, w: f32, left_btn: bool, right_btn: bool, cx: &mut Context<Self>) -> Div {
        let (left, right) = top_chips(&self.snap.top);
        // what the row holds besides the left chips: padding, brand mark and name, the gap after them, the right
        // chips, the drawer buttons and a little slack
        let fixed = chrome::top_fixed(usize::from(left_btn) + usize::from(right_btn));
        let left = chrome::fit_chips(
            left,
            w - fixed - right.iter().map(chrome::chip_w).sum::<f32>(),
        );
        let btn = |side: Side, id: &'static str, glyph: &'static str, cx: &mut Context<Self>| {
            div()
                .id(id)
                .debug_selector(|| id.to_string())
                .w(px(26.))
                .h(px(22.))
                .ml(px(6.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .cursor_pointer()
                .when(self.drawer == Some(side), |d| d.bg(chrome::black_a(0.25)))
                .hover(|d| d.bg(chrome::black_a(0.25)))
                .on_click(cx.listener(move |this, _, _, cx| this.toggle_drawer(side, cx)))
                .child(icon(glyph, 14., text()))
        };
        chrome::top_bar(&left, &right)
            .when(left_btn, |d| {
                d.child(btn(Side::Left, "drawer-left", "folder", cx))
            })
            .when(right_btn, |d| {
                d.child(btn(Side::Right, "drawer-right", "network", cx))
            })
    }

    fn footer(&self) -> Div {
        let chips: Vec<Chip> = self
            .snap
            .status
            .iter()
            .map(|c| {
                if c.dot {
                    Chip::new("", c.text.clone(), strong()).dot_colour(hsla(t::WARN))
                } else {
                    Chip::new("", c.text.clone(), text())
                }
            })
            .collect();
        chrome::footer(&self.snap.hints, &chips)
    }

    fn is_folded(&self, id: &str) -> bool {
        self.folded.contains(id)
    }

    /// The click on a section's title: folds it, or opens it again.
    fn fold_cb(&self, id: &'static str, cx: &Context<Self>) -> panels::OnClick {
        Box::new(cx.listener(move |this, _, _, cx| {
            if !this.folded.remove(id) {
                this.folded.insert(id);
            }
            cx.notify();
        }))
    }

    /// A folded section is just its header; an open one gets its usual flex.
    fn fit(&self, p: Div, id: &str, open: impl FnOnce(Div) -> Div) -> Div {
        if self.is_folded(id) {
            p.flex_none().min_h(px(0.))
        } else {
            open(p)
        }
    }

    fn left(&self, tier: layout::Tiers, w: f32, cx: &mut Context<Self>) -> Div {
        let (s, h) = (&self.snap, &self.hidden);
        let split = h.left_is_split();
        let min = px(tier.left_min);
        let live = self.live.as_ref();
        let focus = live.map(|l| l.live.focus);
        let ws_click = |i: usize| -> panels::OnClick {
            Box::new(cx.listener(move |this, _, _, cx| this.click_workspace(i, cx)))
        };
        let ws_close = |i: usize| -> panels::OnClick {
            Box::new(cx.listener(move |this, _, _, cx| {
                // the button sits inside the row: the row's own click must not follow
                cx.stop_propagation();
                this.click_close_workspace(i, cx)
            }))
        };
        let run_click = |i: usize| -> panels::OnClick {
            Box::new(cx.listener(move |this, _, window, cx| this.click_running(i, window, cx)))
        };
        let new_ws: Option<panels::OnClick> = live.map(|_| -> panels::OnClick {
            Box::new(cx.listener(|this, _, _, cx| this.new_workspace(cx)))
        });
        let new_run: Option<panels::OnClick> = live.map(|_| -> panels::OnClick {
            Box::new(cx.listener(|this, _, window, cx| {
                this.new_session(window, cx);
            }))
        });
        let meta = |c: Hsla, v: String| div().text_color(c).child(v).into_any_element();
        // the session that waits for approval is marked red in both lists
        let attn = self.attention_colour();
        let pick = |p: Div, focused: bool| p.when(focused, |d| d.border_color(hsla(t::ACCENT)));
        let ws = pick(
            panel_scroll(
                Head::new("p-workspace", "Workspace", "folder", Pad::LEFT).fold(
                    self.is_folded("p-workspace"),
                    self.fold_cb("p-workspace", cx),
                ),
                Some(meta(text(), s.workspaces.len().to_string())),
                panels::workspace_body(
                    &s.workspaces,
                    attn,
                    live.map(|_| &ws_click as &dyn Fn(usize) -> panels::OnClick),
                    live.map(|_| &ws_close as &dyn Fn(usize) -> panels::OnClick),
                    new_ws,
                    focus == Some(crate::live::Focus::Workspace)
                        && live.is_some_and(|l| l.live.ws_new),
                ),
                live.map(|l| &l.ws_scroll),
            ),
            focus == Some(crate::live::Focus::Workspace),
        );
        let running_n = s.running.iter().filter(|r| r.live).count();
        let run = pick(
            panel_scroll(
                Head::new("p-running", "Running", "activity", Pad::LEFT)
                    .fold(self.is_folded("p-running"), self.fold_cb("p-running", cx)),
                Some(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .text_color(hsla(t::SUCCESS))
                        .child(panels::dot(hsla(t::SUCCESS), true))
                        .child(running_n.to_string())
                        .into_any_element(),
                ),
                panels::running_body(
                    &s.running,
                    attn,
                    self.live.as_ref().is_none_or(|l| l.cfg.tui.motion),
                    crate::live::now_ms(),
                    live.map(|_| &run_click as &dyn Fn(usize) -> panels::OnClick),
                    new_run,
                    focus == Some(crate::live::Focus::Running)
                        && live.is_some_and(|l| l.live.run_sel >= s.running.len()),
                ),
                live.map(|l| &l.run_scroll),
            ),
            focus == Some(crate::live::Focus::Running),
        );
        let mut col = div()
            .debug_selector(|| "col-left".to_string())
            .w(px(cols(w).left))
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(LEFT_GAP))
            .min_h(px(0.))
            .overflow_hidden();
        // `#view1 .col.l>.panel{flex:0 1 auto;min-height:84px}`; Workspace and Running split the column
        // in halves when everything below them is hidden
        col = col.child(self.fit(ws, "p-workspace", |p| {
            if split {
                p.flex_1().min_h(px(0.))
            } else {
                p.flex_initial().min_h(min)
            }
        }));
        col = col.child(self.fit(run, "p-running", |p| {
            if split {
                p.flex_1().min_h(px(0.))
            } else {
                p.flex_initial().min_h(min)
            }
        }));
        if !h.session {
            // Session always shows all its rows (`:has(#h-sess){flex:0 0 auto;min-height:0}`)
            col = col.child(
                panel(
                    Head::new("p-session", "Session", "square-terminal", Pad::LEFT)
                        .fold(self.is_folded("p-session"), self.fold_cb("p-session", cx)),
                    Some(panels::session_meta(&s.session)),
                    panels::session_body(&s.session),
                )
                .flex_none(),
            );
        }
        if !h.tools {
            let p = panel_scroll(
                Head::new("p-tools", "Tools & Skills", "wrench", Pad::LEFT)
                    .max_body(TOOLS_MAX_H)
                    .fold(self.is_folded("p-tools"), self.fold_cb("p-tools", cx)),
                Some(meta(text(), s.tools.count.clone())),
                panels::tools_body(&s.tools),
                Some(&self.tools_scroll),
            );
            col = col.child(self.fit(p, "p-tools", |p| p.flex_initial().min_h(min)));
        }
        if !h.activity {
            // oldest first: a new entry lands at the bottom; keep it in view unless the person scrolled up
            let (o, m) = (self.act_scroll.offset().y, self.act_scroll.max_offset().y);
            if follow_activity(
                self.act_len.replace(s.activity.len()),
                s.activity.len(),
                f32::from(o),
                f32::from(m),
            ) {
                self.act_scroll.scroll_to_bottom();
            }
            // one `.grow` panel (flex 1 1 0) for the prompts and the agent's activity together
            let act_click = |i: usize| -> panels::OnClick {
                Box::new(cx.listener(move |this, _, _, cx| this.click_activity(i, cx)))
            };
            let p = panel_scroll(
                Head::new("p-activity", "Recent Activity", "activity", Pad::LEFT)
                    .fold(self.is_folded("p-activity"), self.fold_cb("p-activity", cx)),
                Some(meta(text(), s.activity.len().to_string())),
                panels::activity_body(
                    &s.activity,
                    live.map(|_| &act_click as &dyn Fn(usize) -> panels::OnClick),
                ),
                Some(&self.act_scroll),
            );
            // as tall at least as the design's two panels it replaces (Recent Activity and User Prompt)
            col = col.child(self.fit(p, "p-activity", |p| {
                p.flex_1()
                    .min_h(px(tier.left_min + LEFT_GAP + tier.activity_min))
            }));
        }
        col
    }

    fn centre(&self, cx: &mut Context<Self>) -> Div {
        div()
            .debug_selector(|| "col-centre".to_string())
            .flex_1()
            .flex()
            .flex_col()
            .min_w(px(0.))
            .min_h(px(0.))
            .child(self.chat(cx))
    }

    fn chat_head(&self) -> Div {
        let h = &self.snap.head;
        chrome::chat_head(
            &h.status,
            hsla(t::SUCCESS),
            &h.prompt,
            h.ctx_pct,
            &chrome::header_tail(&h.path, &h.stats, &h.status, self.centre_w),
            self.centre_w,
            self.live.as_ref().is_some_and(|l| l.cfg.tui.motion),
        )
    }

    /// `.agent-switch`: shown only while the session has sub-agents. `* main`, then a row per sub-agent, CLI style:
    /// `name - state` at the left, `online - tokens` at the far right; the chosen one is marked with `*`, and
    /// picking one opens its transcript beside the chat. Rows come and go with `synthesis_view::lifecycle`.
    fn agent_switch(&self, cx: &mut Context<Self>) -> Div {
        use synthesis_view::lifecycle::online;
        if self.snap.roster.is_empty() {
            return div();
        }
        // (id, label, state, stats)
        let mut rows: Vec<(Option<String>, String, String, String)> =
            vec![(None, "main".into(), String::new(), String::new())];
        rows.extend(self.snap.roster.iter().map(|r| {
            (
                Some(r.id.clone()),
                r.name.clone(),
                format!(" - {}", r.state),
                format!(
                    "{} - {} tokens",
                    online(r.online_ms),
                    snapshot::tok(r.tokens)
                ),
            )
        }));
        div()
            .debug_selector(|| "agent-switch".to_string())
            .flex_none()
            .mx(px(14.))
            .mt(px(-4.))
            .mb(px(8.))
            .p(px(4.))
            .flex()
            .flex_col()
            .gap(px(1.))
            .children(
                rows.into_iter()
                    .enumerate()
                    .map(|(i, (id, name, state, stats))| {
                        let on = self.ts.sub == id;
                        let pick = id.clone();
                        div()
                            .id(("agent-opt", i))
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .h(px(20.))
                            .rounded(px(3.))
                            .cursor_pointer()
                            .whitespace_nowrap()
                            .text_color(if on { strong() } else { text() })
                            .hover(|d| d.text_color(strong()))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.ts.sub = pick.clone();
                                this.ts.tab = ChatTab::Chat;
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .w(px(8.))
                                    .flex_none()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(hsla(t::ACCENT))
                                    .child(if on { "*" } else { "" }),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .truncate()
                                    .child(format!("{name}{state}")),
                            )
                            .child(div().flex_none().text_color(dim()).child(stats))
                    }),
            )
    }

    fn mode_bar(&self) -> Div {
        let s = &self.snap;
        // the mode the engine runs (read back, not the snapshot's copy); no engine: the sample's
        let engine_mode = self
            .live
            .as_ref()
            .and_then(|l| l.live.engine.as_ref())
            .map(|e| e.mode());
        let (mode_col, mode_icon, mode_label) = match engine_mode {
            Some(m) => {
                let (c, i) = crate::theme::mode_look(m);
                (hsla(c), i, t_mode_name(m))
            }
            None => (hsla(t::WARN), "chevrons-right", s.mode.clone()),
        };
        div()
            .debug_selector(|| "modebar".to_string())
            .flex_none()
            .mx(px(14.))
            .mt(px(-6.))
            .mb(px(10.))
            .px(px(12.))
            .h(px(22.))
            .flex()
            .items_center()
            .gap(px(6.))
            .overflow_hidden()
            .whitespace_nowrap()
            .text_size(px(11.5))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .min_w(px(0.))
                    .text_color(mode_col)
                    .child(icon(mode_icon, 14., mode_col))
                    .child(div().flex_none().child(format!("{mode_label} mode on")))
                    .child(
                        div()
                            .min_w(px(0.))
                            .truncate()
                            .text_color(dim())
                            .child("(shift+tab to cycle)"),
                    ),
            )
            .child(div().flex_1().min_w(px(6.)))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .gap(px(4.))
                    .child(div().text_color(dim()).child("model"))
                    .child(div().text_color(hsla(t::INFO)).child(s.top.model.clone())),
            )
            .child(div().text_color(dim()).child("\u{00B7}"))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .gap(px(4.))
                    .child(div().text_color(dim()).child("effort"))
                    .child(
                        div()
                            .text_color(hsla(t::ACCENT_LIGHT))
                            .child(s.effort.clone()),
                    ),
            )
    }

    fn chat(&self, cx: &mut Context<Self>) -> Div {
        let s = &self.snap;
        let tabs: Vec<chrome::Tab> = ChatTab::ALL
            .iter()
            .map(|t| chrome::Tab {
                badge: self.badge(*t),
                ..t.tab()
            })
            .collect();
        let tab_click = |i: usize| -> panels::OnClick {
            Box::new(cx.listener(move |this, _, _, cx| {
                this.select_tab(ChatTab::ALL[i], cx);
            }))
        };
        let strip = chrome::tabs(
            &tabs,
            ChatTab::ALL
                .iter()
                .position(|t| *t == self.ts.tab)
                .unwrap_or(0),
            true,
            self.centre_w - 2.,
            &tab_click,
        );
        let embedded = self.embed.is_some();
        let body = if !embedded && self.ts.tab != ChatTab::Chat {
            self.pane(cx)
        } else if self.live.is_some() {
            self.chat_stage(cx)
        } else {
            self.welcome().into_any_element()
        };
        let body = div()
            .debug_selector(|| "tab-body".to_string())
            .flex_1()
            .min_h(px(0.))
            .min_w(px(0.))
            .flex()
            .flex_col()
            .px(px(layout::TAB_PAD_X))
            .child(body);
        let dock = self.dialog_dock(cx);
        let prompt = if self.live.is_some() {
            self.live_prompt(cx)
        } else {
            self.input_bar(cx)
        };
        let _ = s;
        div()
            .debug_selector(|| "p-chat".to_string())
            .flex_1()
            .min_h(px(0.))
            .min_w(px(0.))
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(crate::theme::fill(t::SURFACE))
            .border_1()
            // one focus frame around the whole chat panel (the border is always there, only its colour
            // changes); a waiting approval's red wins over it
            .border_color(self.attention_colour().unwrap_or_else(|| {
                hsla(
                    if self.live.as_ref().is_some_and(|l| {
                        let f = l.live.focus;
                        select::chat_highlight(
                            f == crate::live::Focus::Chat,
                            f != crate::live::Focus::Chat,
                            l.live.engine.is_some()
                                || l.live.preview.is_some()
                                || l.live.awaiting.is_some(),
                        )
                    }) {
                        t::ACCENT
                    } else {
                        t::BORDER
                    },
                )
            }))
            .rounded(px(layout::PANEL_RADIUS))
            // a click inside the chat pane gives it the keys (from a sidebar list)
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _, window, cx| this.click_chat_pane(window, cx)),
            )
            .child(self.chat_head())
            .when(!embedded, |d| d.child(strip))
            .child(body)
            .children(dock)
            .child(prompt)
            .children(self.quote_chips(cx))
            .child(self.agent_switch(cx))
            .child(self.mode_bar())
    }

    /// The input bar of a view without an engine (sample, `--shot`) or under another tab: placeholder,
    /// send button. The live one is `live_prompt`.
    fn input_bar(&self, _cx: &mut Context<Self>) -> Div {
        chat::input_box(
            div()
                .flex_1()
                .min_w(px(0.))
                .truncate()
                .text_color(dim())
                .child("Ask Synthesis anything... (Ctrl+R for history)"),
            false,
            None,
        )
    }

    fn right(&self, tier: layout::Tiers, w: f32, h: f32, cx: &mut Context<Self>) -> Div {
        let (s, hid) = (&self.snap, &self.hidden);
        // the column's own height decides what gives way (`fitRight`): Usage goes under 500, the cards
        // are compacted under 400
        let col_h = h - HEADER_H - FOOTER_H - 2. * PAD;
        let (nousage, tight) = (col_h < 500., col_h < 400.);
        let mut col = div()
            .debug_selector(|| "col-right".to_string())
            .w(px(cols(w).right))
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(GAP))
            .min_h(px(0.))
            .overflow_hidden();
        if !hid.topology {
            let pad = if tier.compact_head {
                Pad::COMPACT
            } else {
                Pad::NORMAL
            };
            let online = div()
                .flex()
                .items_center()
                .gap(px(6.))
                .text_color(hsla(t::SUCCESS))
                .child(panels::dot(hsla(t::SUCCESS), true))
                .child("online")
                .into_any_element();
            // the canvas fills the body; its own size picks the mode (A, B or T)
            let body = div().relative().size_full().child(topo::graph(
                s,
                &self.topo_acts,
                self.topo_now,
                self.live.as_ref().is_none_or(|l| l.cfg.tui.motion),
            ));
            let p = panel(
                Head::new("p-topology", "Synthesis Topology", "network", pad)
                    .fold(self.is_folded("p-topology"), self.fold_cb("p-topology", cx)),
                Some(online),
                body,
            );
            // the last frame's height, for the Usage month section's slack
            let cell = self.topo_h.clone();
            let p = p.relative().child(
                gpui::canvas(
                    move |b, _, _| cell.set(f32::from(b.size.height)),
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            );
            // `.grow` (flex 1 1 0)
            col = col.child(self.fit(p, "p-topology", |p| p.flex_1().min_h(px(tier.topo_min))));
        } else if let Some(n) = s.topology.iter().find(|n| n.pos == sample::Pos::Sub) {
            // Topology is hidden: the sub-agents stay visible as a compact block (never hideable)
            let body = div().flex().flex_col().children(n.lines.iter().map(|l| {
                div()
                    .py(px(1.))
                    .truncate()
                    .text_color(text())
                    .child(l.clone())
            }));
            col = col.child(
                panel(
                    Head::new("p-subagents", "Subagents", "users", Pad::CARD),
                    None,
                    body,
                )
                .flex_none(),
            );
        }
        // Mission shows only while the agent has a task list (and `status` is not switched off)
        let mission = !hid.status && !s.agent.steps.is_empty();
        if mission || !hid.tokens {
            // a row whose cards are all folded is just their header, not the cards' minimum height
            let all_folded = (!mission || self.is_folded("p-agent"))
                && (hid.tokens || self.is_folded("p-context"));
            let card_min = if all_folded {
                0.
            } else if tight {
                84.
            } else {
                110.
            };
            let mut row = div()
                .debug_selector(|| "status-context".to_string())
                .flex()
                .gap(px(CARD_GAP))
                .flex_initial()
                .min_h(px(card_min));
            if mission {
                row = row.child(
                    panel(
                        Head::new("p-agent", "Mission", "sparkles", Pad::CARD)
                            .fold(self.is_folded("p-agent"), self.fold_cb("p-agent", cx)),
                        None,
                        div()
                            .line_height(px(layout::LINE_TIGHT))
                            .child(panels::agent_body(&s.agent, if tight { 3 } else { 8 })),
                    )
                    .flex_1()
                    .min_w(px(0.))
                    .min_h(px(0.))
                    // folded: just the header, not as tall as its neighbour
                    .when(self.is_folded("p-agent"), |p| p.self_start()),
                );
            }
            if !hid.tokens {
                row = row.child(
                    panel(
                        Head::new("p-context", "Context", "cpu", Pad::CARD)
                            .fold(self.is_folded("p-context"), self.fold_cb("p-context", cx)),
                        None,
                        div()
                            .line_height(px(layout::LINE_TIGHT))
                            .child(panels::context_body(&s.context, if tight { 4 } else { 6 })),
                    )
                    .flex_1()
                    .min_w(px(0.))
                    .min_h(px(0.))
                    .when(self.is_folded("p-context"), |p| p.self_start()),
                );
            }
            col = col.child(row);
        }
        if !hid.usage && !nousage {
            let mut head = Head::new("p-usage", "Usage & Metrics", "chart-bar", Pad::NORMAL)
                .fold(self.is_folded("p-usage"), self.fold_cb("p-usage", cx));
            head.meta_h = 22.6;
            let p = panel(
                head,
                Some(panels::usage_meta(
                    &s.usage,
                    self.live.as_ref().map(|_| -> panels::OnClick {
                        Box::new(cx.listener(|this, _, _, cx| {
                            if let Some(lu) = &mut this.live {
                                lu.live.usage_days = if lu.live.usage_days == 7 { 30 } else { 7 };
                                lu.dirty = true;
                            }
                            cx.notify();
                        }))
                    }),
                )),
                {
                    // the CLI's month section goes under the bars only into space the topology panel can spare
                    let slack = if hid.topology || self.is_folded("p-topology") {
                        0.
                    } else {
                        self.topo_h.get() + self.month_used.get() - tier.topo_min
                    };
                    let body_w = cols(w).right - 2. * 12. - 2.;
                    let mode = if self.is_folded("p-usage") {
                        layout::MonthMode::Hidden
                    } else {
                        layout::month_mode(slack, &s.usage.month, body_w)
                    };
                    self.month_used.set(match mode {
                        layout::MonthMode::Hidden => 0.,
                        m => layout::month_h(m, &s.usage.month, body_w) + layout::MONTH_GAP,
                    });
                    panels::usage_body(&s.usage).when(mode != layout::MonthMode::Hidden, |d| {
                        d.child(panels::month_section(&s.usage.month, mode, body_w))
                    })
                },
            );
            col = col.child(self.fit(p, "p-usage", |p| p.flex_initial().min_h(px(tier.usage_min))));
        }
        col
    }
}

impl TuiView {
    /// Takes the Topology activity of this frame, and while a node is active schedules the next repaint:
    /// about 30 frames a second with motion, 4 a second without (only to catch the end of the hold).
    /// Idle means no timer and no repaint.
    fn topo_frame(&mut self, cx: &mut Context<Self>) {
        use synthesis_view::pulse::Pulses;
        let (pulses, now) = match &self.topo_force {
            Some((nodes, at)) => (Pulses::forced(nodes), *at),
            None => (self.snap.pulses.clone(), crate::live::now_ms()),
        };
        self.topo_now = now;
        self.topo_acts = pulses.acts(now);
        if self.topo_acts.is_empty() || self.topo_force.is_some() {
            self.topo_tick = None;
            return;
        }
        if self.topo_tick.is_some() {
            return;
        }
        let motion = self.live.as_ref().is_none_or(|l| l.cfg.tui.motion);
        let wait = std::time::Duration::from_millis(if motion { 33 } else { 250 });
        self.topo_tick = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            this.update(cx, |t, cx| {
                t.topo_tick = None;
                cx.notify();
            })
            .ok();
        }));
    }
}

impl Render for TuiView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _perf = crate::perf::timed(true);
        // a prompt handed back unsent (Esc in the model picker) returns to the input box
        if let Some(t) = self
            .live
            .as_mut()
            .and_then(|lu| lu.live.returned_prompt.take())
        {
            cx.defer_in(window, move |this, window, cx| {
                this.set_prompt(&t, window, cx)
            });
        }
        // a new workspace's session is live and no dialog (the trust decision) waits: the composer gets the keys;
        // a start that failed shows its note and leaves the focus alone
        if let Some(lu) = &mut self.live
            && lu.focus_new
            && !lu.live.starting
        {
            if lu.live.engine.is_none() {
                lu.focus_new = false;
            } else if lu.live.dialogs.is_empty() {
                lu.focus_new = false;
                lu.live.focus = crate::live::Focus::Chat;
                lu.prompt.update(cx, |s, cx| s.focus(window, cx));
            }
        }
        if let Some(lu) = &mut self.live
            && std::mem::take(&mut lu.focus_next)
        {
            lu.prompt.update(cx, |s, cx| s.focus(window, cx));
        }
        // the refresh spinner of the model picker turns every frame
        if let Some(lu) = &mut self.live
            && lu.cfg.tui.motion
            && lu.live.spin_refresh(crate::live::now_ms())
        {
            lu.dirty = true;
            chrome::next_frame(|t| &mut t.anim_tick, self, cx);
        }
        // a blinking red is repainted every frame while an approval waits
        let motion = self.live.as_ref().is_some_and(|l| l.cfg.tui.motion);
        // a spinner or a blink in the Running list is repainted every frame too
        if self.attention() == Some(true)
            || self.pointer_animating()
            || self
                .live
                .as_ref()
                .and_then(|l| l.flash)
                .is_some_and(|(_, until)| crate::live::now_ms() < until)
            || (motion
                && self.snap.running.iter().any(|r| {
                    matches!(
                        r.state,
                        activity::RunState::Running | activity::RunState::Approval
                    )
                }))
        {
            chrome::next_frame(|t| &mut t.anim_tick, self, cx);
        }
        self.refresh(window, cx);
        self.topo_frame(cx);
        self.sync_placeholder(window, cx);
        self.tabs_tick(cx);
        self.browser_tick(window, cx);
        if self.embed.is_some() {
            // one chat frame: no columns, header or footer (the owner draws the rest)
            self.centre_w = f32::from(window.viewport_size().width) - self.inset - 2. * PAD;
            return div()
                .debug_selector(|| "view".to_string())
                .relative()
                .size_full()
                .flex()
                .flex_col()
                .overflow_hidden()
                .bg(crate::theme::ground())
                .font(crate::brand::ui_font())
                .font_weight(FontWeight::NORMAL)
                .text_size(px(12.5))
                .line_height(gpui::relative(1.55))
                .text_color(text())
                .child(gpui_base::TextSelectionLayer)
                .child(self.chat(cx))
                .children(self.quote_menu(cx))
                .children(self.chat_menu_view(cx))
                .into_any_element();
        }
        let vp = window.viewport_size();
        let w = f32::from(vp.width) - self.inset;
        let h = f32::from(vp.height) - self.top;
        self.win_h = f32::from(vp.height);
        // a dialog waits: no slide-over column covering or dimming it
        if self
            .live
            .as_ref()
            .is_some_and(|l| !l.live.dialogs.is_empty())
        {
            self.drawer = None;
        }
        let tier = tiers(h);
        let c = cols(w);
        let fr = layout::frame(w, &self.hidden);
        let (right_in, right_btn) = (fr.right_inline, fr.right_button);
        let left_in = fr.left_inline;
        let (top_h, bottom_h) = fr.bars();
        self.input_strip = (!fr.show_header).then_some((fr.left_button, fr.right_button));
        // the right column takes the height of the bars that are left out (it subtracts both of them)
        let h = h + (HEADER_H - top_h) + (FOOTER_H - bottom_h);
        let side = |on: bool, x: f32| if on { x + GAP } else { 0. };
        self.centre_w = w - 2. * PAD - side(left_in, c.left) - side(right_in, c.right);
        // a collapsed column that was open when the window grew has no drawer any more
        let drawer = self.drawer.filter(|s| match s {
            Side::Left => fr.left_button,
            Side::Right => right_btn,
        });
        let mut body = div()
            .debug_selector(|| "grid".to_string())
            .flex_1()
            .min_h(px(0.))
            .flex()
            .gap(px(GAP))
            .p(px(PAD))
            .when(left_in, |d| d.child(self.left(tier, w, cx)))
            .child(self.centre(cx));
        if right_in {
            body = body.child(self.right(tier, w, h, cx));
        }
        let drawer = drawer.map(|side| {
            let col = match side {
                Side::Left => self.left(tier, w, cx),
                Side::Right => self.right(tier, w, h, cx),
            };
            // between the header and the footer; a click on the dimmed rest closes it
            div()
                .debug_selector(|| "drawer".to_string())
                .absolute()
                .top(px(top_h))
                .bottom(px(bottom_h))
                .left_0()
                .right_0()
                .flex()
                .when(side == Side::Right, |d| d.justify_end())
                .bg(chrome::black_a(0.5))
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.drawer = None;
                        cx.notify();
                    }),
                )
                .child(div().occlude().flex().p(px(PAD)).bg(hsla(t::BG)).child(col))
        });
        div()
            .debug_selector(|| "view".to_string())
            // an image file dropped anywhere on the window is attached
            .on_drop(
                cx.listener(|this, p: &gpui::ExternalPaths, _, cx| this.drop_files(p.paths(), cx)),
            )
            .relative()
            .size_full()
            .min_w(px(MIN_W))
            .min_h(px(MIN_H))
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(crate::theme::ground())
            .font(crate::brand::ui_font())
            .font_weight(FontWeight::NORMAL)
            .text_size(px(12.5))
            .line_height(gpui::relative(1.55))
            .text_color(text())
            // enables the window's text selection (chat text is selectable and copyable)
            .child(gpui_base::TextSelectionLayer)
            .when(fr.show_header, |d| {
                d.child(self.top_bar(w, fr.left_button, right_btn, cx))
            })
            .child(body)
            .when(fr.show_footer, |d| d.child(self.footer()))
            .children(drawer)
            .children(self.quote_menu(cx))
            .children(self.chat_menu_view(cx))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::layout::*;
    use super::*;
    use crate::brand;
    use gpui::{TestAppContext, px, size};

    #[test]
    fn every_icon_the_view_draws_loads() {
        use gpui::AssetSource as _;
        for name in ICONS {
            assert!(
                brand::Assets
                    .load(&format!("icons/{name}.svg"))
                    .unwrap()
                    .is_some(),
                "{name}"
            );
        }
    }

    /// A throwaway live view (no engine): the conversation is whatever the test pushes.
    fn live_cfg() -> driver::LiveCfg {
        use clap::Parser as _;
        let dir = std::env::temp_dir();
        driver::LiveCfg {
            env: synthesis_config::Env::from_pairs([("HOME", "/nonexistent")]),
            args: crate::engine::Args::try_parse_from(["synthesis-desktop"]).unwrap(),
            project: dir.clone(),
            granted: dir.clone(),
            synthesis_home: dir,
            home: None,
            tz_min: 0,
            tui: Default::default(),
        }
    }

    /// The composer after a paste: the box grows around the text and the caret, which never leaves it.
    #[gpui::test]
    fn the_composer_holds_pasted_text_and_the_caret(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let (view, vcx) = cx.add_window_view(|window, cx| {
            TuiView::live(window, cx, live_cfg(), Hidden::default(), 0.)
        });
        view.update(vcx, |t, _| {
            let mut l = crate::live::Live::new();
            l.starting = false;
            t.set_live(l);
        });
        // (name, pasted text, rows the box shows)
        let cases = [
            ("one", "a".to_string(), 1),
            ("eight+nl", "line\n".repeat(8), 8),
            ("eight", ["x"; 8].join("\n"), 8),
            ("three", ["x"; 3].join("\n"), 3),
            ("thirty", ["x"; 30].join("\n"), 8),
            ("twohundred", ["x"; 200].join("\n"), 8),
            ("crlf", "a\r\nb\r\n".to_string(), 3),
            ("wrap", "word ".repeat(300), 8),
        ];
        for (name, text, rows) in cases {
            vcx.simulate_resize(size(px(1400.), px(900.)));
            vcx.run_until_parked();
            vcx.update(|window, app| {
                app.write_to_clipboard(gpui::ClipboardItem::new_string(text.clone()));
                let p = view.read(app).live.as_ref().unwrap().prompt.clone();
                p.update(app, |s, cx| s.set_value("", window, cx));
                p.update(app, |s, cx| s.focus(window, cx));
            });
            vcx.run_until_parked();
            vcx.simulate_resize(size(px(1400.), px(900.)));
            vcx.dispatch_action(gpui_component::input::Paste);
            for _ in 0..4 {
                vcx.simulate_resize(size(px(1400.), px(900.)));
                vcx.run_until_parked();
            }
            let bx = vcx.debug_bounds("prompt").unwrap();
            let (cb, tb, vp) = view.read_with(vcx, |t, cx| {
                let s = t.live.as_ref().unwrap().prompt.read(cx);
                (
                    s.cursor_layout().unwrap().0,
                    s.text_bounds().unwrap(),
                    s.input_bounds(),
                )
            });
            // the caret's line box, with the scroll the layout leaves out
            let top = f32::from(cb.top() + tb.top() - vp.top()) - 1.5;
            let (bt, bb) = (f32::from(bx.top()), f32::from(bx.bottom()));
            let h = (rows as f32 * 20. + 18.).max(46.);
            assert_eq!(f32::from(bx.size.height), h, "{name}: box height");
            assert!(
                top >= bt + 9. - 0.5,
                "{name}: caret above the padding {top} < {}",
                bt + 9.
            );
            assert!(
                top + 20. <= bb - 9. + 0.5,
                "{name}: caret under the padding {} > {}",
                top + 20.,
                bb - 9.
            );
        }
    }

    #[gpui::test]
    fn the_tabs_belong_to_the_session(cx: &mut TestAppContext) {
        use crate::live::Live;
        cx.update(gpui_component::init);
        let (view, vcx) = cx.add_window_view(|window, cx| {
            TuiView::live(window, cx, live_cfg(), Hidden::default(), 0.)
        });
        let live = |sid: &str| {
            let mut l = Live::new();
            l.starting = false;
            l.sid = sid.into();
            l
        };
        let draw = |vcx: &mut gpui::VisualTestContext| {
            vcx.simulate_resize(size(px(1400.), px(900.)));
            vcx.run_until_parked();
        };
        view.update(vcx, |t, _| t.set_live(live("a")));
        draw(vcx);
        view.update(vcx, |t, cx| t.show_tab(ChatTab::Diff, None, cx));
        assert_eq!(view.read_with(vcx, |t, _| t.ts.tab), ChatTab::Diff);
        // another session starts on the chat, the first one keeps its diff tab
        view.update(vcx, |t, _| t.set_live(live("b")));
        draw(vcx);
        assert_eq!(view.read_with(vcx, |t, _| t.ts.tab), ChatTab::Chat);
        view.update(vcx, |t, _| t.set_live(live("a")));
        draw(vcx);
        assert_eq!(view.read_with(vcx, |t, _| t.ts.tab), ChatTab::Diff);
    }

    /// The Files tab needs no trust: an untrusted folder is listed at once by a plain walk (no git), no dialog.
    #[gpui::test]
    fn the_files_tab_lists_an_untrusted_folder_without_a_dialog(cx: &mut TestAppContext) {
        use crate::live::Live;
        cx.update(gpui_component::init);
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.txt"), "x").unwrap();
        let (view, vcx) = cx.add_window_view(|window, cx| {
            TuiView::live(window, cx, live_cfg(), Hidden::default(), 0.)
        });
        let mut l = Live::new();
        l.starting = false;
        l.cwd = d.path().to_string_lossy().into_owned();
        assert!(!l.trusted);
        view.update(vcx, |t, _| t.set_live(l));
        view.update(vcx, |t, cx| {
            t.select_tab(ChatTab::Files, cx);
            t.tabs_tick(cx);
        });
        vcx.run_until_parked();
        view.read_with(vcx, |t, _| {
            assert!(
                t.live.as_ref().unwrap().live.dialogs.is_empty(),
                "no Trust dialog"
            );
            let g = t.tree.git.as_ref().unwrap();
            assert!(g.refused.is_none() && t.tree.entry("a.txt").is_some());
        });
    }

    /// The names of the first level of the explorer's tree.
    fn top_names(t: &TuiView) -> Vec<String> {
        t.tree
            .dirs
            .get("")
            .and_then(|s| s.list.as_ref())
            .map_or(vec![], |l| {
                l.entries.iter().map(|e| e.name.to_string()).collect()
            })
    }

    /// Sessions A -> B -> A: the explorer follows the open session's folder, a scan of the folder left cannot
    /// land in the new one, and a previewed (not open) session shows an explicit state, not the open one's files.
    #[gpui::test]
    fn the_file_explorer_follows_the_active_session(cx: &mut TestAppContext) {
        use crate::live::Live;
        cx.update(gpui_component::init);
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        std::fs::write(a.path().join("only_in_a.txt"), "a").unwrap();
        std::fs::write(b.path().join("only_in_b.txt"), "b").unwrap();
        let live = |sid: &str, dir: &tempfile::TempDir| {
            let mut l = Live::new();
            l.starting = false;
            l.sid = sid.into();
            l.cwd = dir.path().to_string_lossy().into_owned();
            l
        };
        let (view, vcx) = cx.add_window_view(|window, cx| {
            TuiView::live(window, cx, live_cfg(), Hidden::default(), 0.)
        });
        let draw = |vcx: &mut gpui::VisualTestContext| {
            vcx.simulate_resize(size(px(1400.), px(900.)));
            vcx.run_until_parked();
        };
        let names = |view: &gpui::Entity<TuiView>, vcx: &mut gpui::VisualTestContext| {
            view.read_with(vcx, |t, _| (t.tree.for_cwd.clone(), top_names(t)))
        };
        view.update(vcx, |t, _| t.set_live(live("a", &a)));
        draw(vcx);
        view.update(vcx, |t, cx| {
            t.select_tab(ChatTab::Files, cx);
            t.tabs_tick(cx);
        });
        vcx.run_until_parked();
        let (cwd, rows) = names(&view, vcx);
        assert!(cwd.ends_with(a.path().file_name().unwrap().to_str().unwrap()));
        assert_eq!(rows, ["only_in_a.txt"]);
        // select a file of A: B must not inherit the selection
        view.update(vcx, |t, cx| t.select_file("only_in_a.txt", cx));
        vcx.run_until_parked();
        assert!(view.read_with(vcx, |t, _| t.ts.preview.is_some()));
        // switch to B with a scan of A still in flight
        view.update(vcx, |t, cx| {
            t.tree.for_cwd.clear();
            t.tree.git = None;
            t.request_scan(cx);
            t.set_live(live("b", &b));
        });
        draw(vcx);
        view.update(vcx, |t, cx| {
            assert!(t.tree.git.is_none(), "A's tree is gone");
            assert!(t.ts.tree_sel.is_none() && t.ts.preview.is_none());
            t.select_tab(ChatTab::Files, cx);
            t.tabs_tick(cx);
        });
        vcx.run_until_parked();
        let (_, rows) = names(&view, vcx);
        assert_eq!(rows, ["only_in_b.txt"], "A's late scan did not land");
        // back to A: its selection and preview are as left, its tree is read again
        view.update(vcx, |t, _| t.set_live(live("a", &a)));
        draw(vcx);
        view.update(vcx, |t, cx| {
            assert!(t.ts.tree_sel.as_deref() == Some("only_in_a.txt") && t.ts.preview.is_some());
            t.select_tab(ChatTab::Files, cx);
            t.tabs_tick(cx);
        });
        vcx.run_until_parked();
        assert_eq!(names(&view, vcx).1, ["only_in_a.txt"]);
        // a previewed session: no scan, no badge, the explicit state
        view.update(vcx, |t, cx| {
            t.live.as_mut().unwrap().live.preview = Some(crate::live::Preview {
                sid: "b".into(),
                convo: Default::default(),
            });
            assert!(t.previewing() && t.badge(ChatTab::Diff).is_none());
            t.tree.reset();
            t.tabs_tick(cx);
            assert!(
                !t.tree.loading && t.tree.git.is_none(),
                "no scan while previewing"
            );
        });
    }

    /// Every entry of the workspace is listed (dot directories included, none of them crowding out the rest),
    /// Refresh reads the folder again, and a Markdown file has a Rendered/Raw toggle.
    #[gpui::test]
    fn the_file_explorer_lists_everything_refreshes_and_toggles_markdown(cx: &mut TestAppContext) {
        use crate::live::Live;
        cx.update(gpui_component::init);
        let a = tempfile::tempdir().unwrap();
        let w = a.path();
        std::fs::create_dir_all(w.join(".claude/worktrees")).unwrap();
        std::fs::create_dir_all(w.join("src")).unwrap();
        std::fs::write(w.join(".claude/worktrees/x"), "x").unwrap();
        std::fs::write(w.join("src/main.rs"), "fn main() {}").unwrap();
        std::fs::write(w.join("README.md"), "# Title\n\n**bold**").unwrap();
        let mut l = Live::new();
        l.starting = false;
        l.sid = "a".into();
        l.cwd = w.to_string_lossy().into_owned();
        let (view, vcx) = cx.add_window_view(|window, cx| {
            TuiView::live(window, cx, live_cfg(), Hidden::default(), 0.)
        });
        view.update(vcx, |t, _| t.set_live(l));
        let draw = |vcx: &mut gpui::VisualTestContext| {
            vcx.simulate_resize(size(px(1400.), px(900.)));
            vcx.run_until_parked();
        };
        draw(vcx);
        view.update(vcx, |t, cx| {
            t.select_tab(ChatTab::Files, cx);
            t.tabs_tick(cx);
        });
        draw(vcx);
        let top = |view: &gpui::Entity<TuiView>, vcx: &mut gpui::VisualTestContext| {
            view.read_with(vcx, |t, _| top_names(t))
        };
        assert_eq!(top(&view, vcx), [".claude", "src", "README.md"]);
        // a file made after the scan shows up with Refresh, not before
        std::fs::write(w.join("new.txt"), "n").unwrap();
        assert!(!top(&view, vcx).contains(&"new.txt".to_string()));
        view.update(vcx, |t, cx| t.refresh_tree(cx));
        draw(vcx);
        assert!(top(&view, vcx).contains(&"new.txt".to_string()));
        // no file open: Refresh is still there (same selector), no Copy
        assert!(
            vcx.debug_bounds("fx-refresh").is_some() && vcx.debug_bounds("copy-file").is_none()
        );
        // Markdown: formatted by default, the toggle shows the source
        view.update(vcx, |t, cx| t.select_file("README.md", cx));
        draw(vcx);
        view.read_with(vcx, |t, _| {
            assert!(tabs::is_markdown("a/README.MD") && !tabs::is_markdown("a.rs") && !t.ts.md_raw);
            assert!(t.ts.preview.as_ref().is_some_and(|p| p.path == "README.md"));
        });
        // the viewer header has the Refresh and Copy icon buttons, side by side (Refresh left of Copy); no text buttons
        view.update(vcx, |t, cx| t.select_file("new.txt", cx));
        draw(vcx);
        let (r, c) = (
            vcx.debug_bounds("fx-refresh"),
            vcx.debug_bounds("copy-file"),
        );
        let (r, c) = (r.expect("refresh icon"), c.expect("copy icon"));
        assert!(r.right() <= c.left() && (r.origin.y - c.origin.y).abs() < gpui::px(1.));
    }

    /// A trusted folder that is not a git repository (and one with a huge dot directory) lists its files on the
    /// first look at the Files tab, and again after /new (another session id, same folder).
    #[gpui::test]
    fn the_file_explorer_lists_a_trusted_folder_without_git_first_time_and_after_new(
        cx: &mut TestAppContext,
    ) {
        use crate::live::Live;
        cx.update(gpui_component::init);
        let a = tempfile::tempdir().unwrap();
        let w = a.path();
        std::fs::create_dir_all(w.join(".cache")).unwrap();
        for i in 0..6000 {
            std::fs::write(w.join(format!(".cache/f{i}")), "x").unwrap();
        }
        std::fs::write(w.join("main.rs"), "fn main() {}").unwrap();
        let live = |sid: &str| {
            let mut l = Live::new();
            l.starting = false;
            l.trusted = true;
            l.sid = sid.into();
            l.cwd = w.to_string_lossy().into_owned();
            l
        };
        let (view, vcx) = cx.add_window_view(|window, cx| {
            TuiView::live(window, cx, live_cfg(), Hidden::default(), 0.)
        });
        let top = |view: &gpui::Entity<TuiView>, vcx: &mut gpui::VisualTestContext| {
            view.read_with(vcx, |t, _| top_names(t))
        };
        let draw = |vcx: &mut gpui::VisualTestContext| {
            vcx.simulate_resize(size(px(1400.), px(900.)));
            vcx.run_until_parked();
        };
        view.update(vcx, |t, _| t.set_live(live("a")));
        draw(vcx);
        view.update(vcx, |t, cx| {
            t.select_tab(ChatTab::Files, cx);
            t.tabs_tick(cx);
        });
        draw(vcx);
        assert_eq!(top(&view, vcx), [".cache", "main.rs"]);
        view.update(vcx, |t, _| t.set_live(live("b")));
        draw(vcx);
        view.update(vcx, |t, cx| {
            t.select_tab(ChatTab::Files, cx);
            t.tabs_tick(cx);
        });
        draw(vcx);
        assert_eq!(top(&view, vcx), [".cache", "main.rs"], "after /new");
    }

    /// A huge folder: every entry is a row, only the rows on screen are built, closing cancels the read,
    /// Refresh keeps what is open and selected, and the search finds a name and opens the way to it.
    #[gpui::test]
    fn the_file_explorer_handles_a_huge_folder(cx: &mut TestAppContext) {
        use crate::live::Live;
        cx.update(gpui_component::init);
        let a = tempfile::tempdir().unwrap();
        let w = a.path();
        std::fs::create_dir_all(w.join("big/deep")).unwrap();
        for i in 0..5000 {
            std::fs::write(w.join(format!("big/f{i}")), "x").unwrap();
        }
        std::fs::write(w.join("big/deep/needle.txt"), "n").unwrap();
        let mut l = Live::new();
        l.starting = false;
        l.sid = "a".into();
        l.cwd = w.to_string_lossy().into_owned();
        let (view, vcx) = cx.add_window_view(|window, cx| {
            TuiView::live(window, cx, live_cfg(), Hidden::default(), 0.)
        });
        view.update(vcx, |t, _| t.set_live(l));
        let draw = |vcx: &mut gpui::VisualTestContext| {
            vcx.simulate_resize(size(px(1400.), px(900.)));
            vcx.run_until_parked();
        };
        draw(vcx);
        view.update(vcx, |t, cx| {
            t.select_tab(ChatTab::Files, cx);
            t.tabs_tick(cx);
        });
        draw(vcx);
        // closed before its read ran: the read is dropped, nothing of it is kept
        view.update(vcx, |t, cx| {
            t.toggle_dir("big", cx);
            assert!(t.tree.reads.contains_key("big"));
            let flag = t.tree.reads["big"].0.clone();
            t.toggle_dir("big", cx);
            assert!(flag.load(std::sync::atomic::Ordering::Relaxed));
            assert!(t.tree.reads.is_empty());
        });
        draw(vcx);
        view.read_with(vcx, |t, _| assert!(!t.tree.dirs.contains_key("big")));
        view.update(vcx, |t, cx| t.toggle_dir("big", cx));
        draw(vcx);
        let rows = |t: &TuiView| t.tree.visible(&t.ts.tree_open);
        view.read_with(vcx, |t, _| {
            let v = rows(t);
            // big, its folder, its 5000 files
            assert_eq!(v.len(), 5002);
            assert_eq!(v.path(1).as_deref(), Some("big/deep"));
            assert_eq!(v.path(5001).as_deref(), Some("big/f4999"));
        });
        assert!(
            vcx.debug_bounds("tree-row-0").is_some() && vcx.debug_bounds("tree-row-4000").is_none(),
            "only the rows on screen are built"
        );
        // the keys walk it and the list follows
        view.update(vcx, |t, cx| {
            t.ts.tree_sel = Some("big/f4998".into());
            t.step_tree(true, cx);
        });
        draw(vcx);
        assert!(vcx.debug_bounds("tree-row-5001").is_some());
        // Refresh keeps what is open and selected
        std::fs::write(w.join("big/f5000"), "x").unwrap();
        view.update(vcx, |t, cx| t.refresh_tree(cx));
        draw(vcx);
        view.read_with(vcx, |t, _| {
            assert_eq!(rows(t).len(), 5003);
            assert_eq!(t.ts.tree_sel.as_deref(), Some("big/f4999"));
            assert!(t.ts.tree_open.contains("big"));
        });
        vcx.update(|window, cx| {
            view.update(cx, |t, cx| {
                t.toggle_find(window, cx);
                t.type_find("needle", window, cx);
            })
        });
        draw(vcx);
        view.read_with(vcx, |t, _| {
            let f = t.tree.find.as_ref().unwrap();
            assert!(t.find_done());
            assert_eq!(f.hits.len(), 1);
            assert_eq!(f.hits[0].path, "big/deep/needle.txt");
        });
        assert!(vcx.debug_bounds("fx-find").is_some());
        // Enter in the box opens the result and the folders above it; Esc closes the search
        let key = |vcx: &mut gpui::VisualTestContext, k: &'static str| {
            let ks = gpui::Keystroke::parse(k).unwrap();
            vcx.update(|window, cx| view.update(cx, |t, cx| t.on_key(&ks, window, cx)))
        };
        assert!(key(vcx, "enter"));
        draw(vcx);
        assert!(!key(vcx, "x"), "typing is the box's");
        assert!(key(vcx, "escape"));
        draw(vcx);
        view.read_with(vcx, |t, _| {
            assert!(t.tree.find.is_none() && t.ts.tree_open.contains("big/deep"));
            assert_eq!(t.ts.tree_sel.as_deref(), Some("big/deep/needle.txt"));
            assert!(rows(t).index_of("big/deep/needle.txt").is_some());
        });
    }

    /// Text of an ignored file that looks like a secret is neither copied nor quoted, even a harmless part of
    /// it; the same text in a file git does not ignore is.
    #[gpui::test]
    fn an_ignored_file_with_a_secret_shaped_line_is_not_copied_or_quoted(cx: &mut TestAppContext) {
        use crate::live::Live;
        cx.update(gpui_component::init);
        let a = tempfile::tempdir().unwrap();
        let w = a.path();
        let git = |args: &[&str]| {
            assert!(
                std::process::Command::new("git")
                    .args(args)
                    .current_dir(w)
                    .output()
                    .unwrap()
                    .status
                    .success()
            );
        };
        git(&["init", "-q"]);
        std::fs::write(w.join(".gitignore"), "local.conf\n").unwrap();
        let body = "name = demo\nAPI_KEY=abcdef123456\n";
        std::fs::write(w.join("local.conf"), body).unwrap();
        std::fs::write(w.join("shared.conf"), body).unwrap();
        let mut l = Live::new();
        l.starting = false;
        l.sid = "a".into();
        l.trusted = true;
        l.cwd = w.to_string_lossy().into_owned();
        let path = synthesis_config::Env::from_process()
            .get("PATH")
            .unwrap_or_default()
            .to_string();
        let (view, vcx) = cx.add_window_view(|window, cx| {
            let mut c = live_cfg();
            c.env = synthesis_config::Env::from_pairs([("PATH", path)]);
            TuiView::live(window, cx, c, Hidden::default(), 0.)
        });
        view.update(vcx, |t, _| t.set_live(l));
        view.update(vcx, |t, cx| {
            t.select_tab(ChatTab::Files, cx);
            t.tabs_tick(cx);
        });
        vcx.run_until_parked();
        for (file, withheld) in [("local.conf", true), ("shared.conf", false)] {
            view.update(vcx, |t, cx| t.select_file(file, cx));
            vcx.run_until_parked();
            vcx.write_to_clipboard(gpui::ClipboardItem::new_string("before".into()));
            view.update(vcx, |t, cx| {
                // the harmless first line alone
                t.ts.sel = t.shown_lines().map(|l| filesel::Sel::lines(l, 0, 0));
                t.ts.quotes.clear();
                t.quote_selection(cx);
                t.copy_selection(cx);
            });
            let copied = vcx.read_from_clipboard().and_then(|c| c.text());
            assert_eq!(copied.as_deref() == Some("before"), withheld, "{file}");
            view.read_with(vcx, |t, _| {
                assert_eq!(t.ts.quotes.is_empty(), withheld, "{file}");
            });
        }
    }

    /// Frame and key timings of the explorer on the tree `synthesis-view`'s `explorer_bench` makes. Run with
    /// `SYNT_BENCH_TREE=<dir> cargo test -p synthesis-desktop --features shot explorer_frames -- --ignored --nocapture`.
    #[gpui::test]
    #[ignore = "a benchmark; needs SYNT_BENCH_TREE"]
    fn explorer_frames(cx: &mut TestAppContext) {
        use crate::live::Live;
        use std::time::Instant;
        cx.update(gpui_component::init);
        let env = synthesis_config::Env::from_process();
        let Some(w) = env.get("SYNT_BENCH_TREE").map(std::path::PathBuf::from) else {
            return;
        };
        let mut l = Live::new();
        l.starting = false;
        l.sid = "a".into();
        l.trusted = true;
        l.cwd = w.to_string_lossy().into_owned();
        let (view, vcx) = cx.add_window_view(|window, cx| {
            let mut c = live_cfg();
            c.env = env.clone();
            TuiView::live(window, cx, c, Hidden::default(), 0.)
        });
        view.update(vcx, |t, _| t.set_live(l));
        vcx.simulate_resize(size(px(1400.), px(900.)));
        vcx.run_until_parked();
        let t0 = Instant::now();
        view.update(vcx, |t, cx| {
            t.select_tab(ChatTab::Files, cx);
            t.tabs_tick(cx);
        });
        vcx.run_until_parked();
        println!("open tab until drawn: {:?}", t0.elapsed());
        let frames = |label: &str, vcx: &mut gpui::VisualTestContext| {
            let t = Instant::now();
            for _ in 0..20 {
                vcx.update(|window, cx| {
                    window.refresh();
                    window.draw(cx).clear(cx);
                });
            }
            println!("frame ({label}): {:?}", t.elapsed() / 20);
        };
        frames("changed folders open", vcx);
        let t = Instant::now();
        view.update(vcx, |t, cx| t.toggle_dir("big", cx));
        vcx.run_until_parked();
        println!("expand big until drawn: {:?}", t.elapsed());
        frames("big open, all rows", vcx);
        view.read_with(vcx, |t, _| {
            println!("rows: {}", t.tree.visible(&t.ts.tree_open).len())
        });
        let t = Instant::now();
        for _ in 0..20 {
            view.update(vcx, |t, cx| t.step_tree(true, cx));
        }
        println!("key down: {:?}", t.elapsed() / 20);
        for _ in 0..3 {
            let t = Instant::now();
            view.update(vcx, |t, cx| t.refresh_tree(cx));
            vcx.run_until_parked();
            println!("refresh until drawn: {:?}", t.elapsed());
        }
    }

    #[gpui::test]
    fn a_long_chat_builds_only_the_rows_near_the_viewport(cx: &mut TestAppContext) {
        use crate::live::Live;
        use synthesis_view::convo::Item;
        cx.update(gpui_component::init);
        let (view, vcx) = cx.add_window_view(|window, cx| {
            TuiView::live(window, cx, live_cfg(), Hidden::default(), 0.)
        });
        let mut l = Live::new();
        l.starting = false;
        l.view.convo.items = (0..2000).map(|i| Item::User(format!("row {i}"))).collect();
        view.update(vcx, |t, _| t.set_live(l));
        vcx.simulate_resize(size(px(1400.), px(900.)));
        vcx.run_until_parked();
        let list = view.read_with(vcx, |t, _| t.live.as_ref().unwrap().list.clone());
        assert_eq!(list.item_count(), 2000);
        // stuck to the newest row: the tail is built, the head is not
        assert!(
            list.bounds_for_item(1999).is_some(),
            "the newest row is drawn"
        );
        assert!(
            list.bounds_for_item(0).is_none(),
            "the oldest row is not built"
        );
        assert!(list.bounds_for_item(1000).is_none());
    }

    /// Every kind of long output goes through the real row builder and ends clipped, with a "Show more".
    #[gpui::test]
    fn long_tool_output_is_clipped_to_five_lines(cx: &mut TestAppContext) {
        use crate::live::Live;
        use synthesis_view::convo::{Item, ToolState};
        cx.update(gpui_component::init);
        let (view, vcx) = cx.add_window_view(|window, cx| {
            TuiView::live(window, cx, live_cfg(), Hidden::default(), 0.)
        });
        let numbered = |n: usize| {
            (1..=n)
                .map(|i| format!("{i:>4}  line {i}\n"))
                .collect::<String>()
        };
        let tool = |id: &str, name: &str, output: String| Item::Tool {
            id: id.into(),
            name: name.into(),
            summary: "x".into(),
            state: ToolState::Ok,
            preview: String::new(),
            output,
            duration_ms: 1,
            file: None,
            diff: None,
            input: Box::new(serde_json::Value::Null),
            status: None,
            exit_code: None,
        };
        let mut l = Live::new();
        l.starting = false;
        l.view.convo.items = vec![
            tool("read", "Read", numbered(72)),
            tool("bash", "Bash", numbered(40)),
            // one very long line is the rows it fills on screen
            tool("long", "Bash", "x".repeat(6000)),
            tool("short", "Bash", numbered(3)),
            // last, and short enough that its header stays on screen once opened
            tool("grep", "Grep", numbered(30)),
        ];
        view.update(vcx, |t, _| t.set_live(l));
        vcx.simulate_resize(size(px(1400.), px(1400.)));
        vcx.run_until_parked();
        for id in ["more-read", "more-grep", "more-bash", "more-long"] {
            assert!(vcx.debug_bounds(id).is_some(), "{id}: no Show more");
        }
        assert!(vcx.debug_bounds("more-short").is_none());
        // one click on a header opens the card whole, the next clips it again
        let head = vcx.debug_bounds("tool-head-grep").expect("header drawn");
        let at = gpui::point(head.left() + px(60.), head.center().y);
        let open = |view: &gpui::Entity<TuiView>, vcx: &mut gpui::VisualTestContext| {
            view.read_with(vcx, |t, _| {
                t.live.as_ref().unwrap().live.expanded.contains("grep")
            })
        };
        vcx.simulate_click(at, gpui::Modifiers::default());
        vcx.run_until_parked();
        assert!(open(&view, vcx), "first click expands");
        // the list measures the taller card, then the header is looked up where it now is
        vcx.simulate_resize(size(px(1400.), px(1401.)));
        vcx.run_until_parked();
        let head = vcx.debug_bounds("tool-head-grep").unwrap();
        let at = gpui::point(head.left() + px(60.), head.center().y);
        vcx.simulate_click(at, gpui::Modifiers::default());
        vcx.run_until_parked();
        assert!(!open(&view, vcx), "second click collapses");
    }

    /// A click on a section's title folds it to its header, a second click opens it again.
    #[gpui::test]
    fn a_click_on_a_panel_title_folds_it(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let (_view, vcx) = cx.add_window_view(|_, _| TuiView::new(0., Hidden::default()));
        vcx.simulate_resize(size(px(1400.), px(900.)));
        vcx.run_until_parked();
        for id in ["p-session", "p-tools", "p-topology", "p-usage"] {
            let head_id = match id {
                "p-session" => "p-session-head",
                "p-tools" => "p-tools-head",
                "p-topology" => "p-topology-head",
                _ => "p-usage-head",
            };
            let head = vcx.debug_bounds(head_id);
            let body = match id {
                "p-session" => "p-session-body",
                "p-tools" => "p-tools-body",
                "p-topology" => "p-topology-body",
                _ => "p-usage-body",
            };
            let head = head.unwrap_or_else(|| panic!("{id}: no header"));
            assert!(vcx.debug_bounds(body).is_some(), "{id}: body before");
            let at = gpui::point(head.left() + px(40.), head.center().y);
            vcx.simulate_click(at, gpui::Modifiers::default());
            vcx.run_until_parked();
            assert!(vcx.debug_bounds(body).is_none(), "{id}: still open");
            // the column re-flows: look the header up again
            let head = vcx.debug_bounds(head_id).unwrap();
            let at = gpui::point(head.left() + px(40.), head.center().y);
            vcx.simulate_click(at, gpui::Modifiers::default());
            vcx.run_until_parked();
            assert!(vcx.debug_bounds(body).is_some(), "{id}: not reopened");
        }
    }

    /// A folded Context card (alone in its row, Mission hidden) is only as tall as its header: the row does not
    /// keep the minimum height of the open card.
    #[gpui::test]
    fn a_folded_context_row_is_only_its_header_tall(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let mut hidden = Hidden::default();
        hidden.hide("status");
        let (_view, vcx) = cx.add_window_view(|_, _| TuiView::new(0., hidden));
        vcx.simulate_resize(size(px(1400.), px(900.)));
        vcx.run_until_parked();
        let head = vcx.debug_bounds("p-context-head").expect("context header");
        vcx.simulate_click(
            gpui::point(head.left() + px(40.), head.center().y),
            gpui::Modifiers::default(),
        );
        vcx.run_until_parked();
        let row = vcx.debug_bounds("status-context").expect("row");
        let card = vcx.debug_bounds("p-context").expect("card");
        assert!(vcx.debug_bounds("p-context-body").is_none(), "folded");
        assert_eq!(
            row.size.height, card.size.height,
            "row hugs the folded card"
        );
        assert!(card.size.height < px(60.), "{:?}", card.size.height);
    }

    #[test]
    fn recent_activity_follows_the_end_unless_scrolled_up() {
        assert!(follow_activity(0, 3, 0., 0.), "first entries");
        assert!(follow_activity(3, 4, -120., 120.), "at the end: follows");
        assert!(!follow_activity(3, 4, -40., 120.), "scrolled up: stays");
        assert!(!follow_activity(4, 4, -120., 120.), "nothing new");
    }

    /// A dialog is a panel in the chat column right above the prompt (not a window-wide modal), and while it
    /// waits the view reports the red "needs you" signal.
    #[gpui::test]
    fn a_dialog_docks_above_the_prompt(cx: &mut TestAppContext) {
        use crate::live::{Dialog, DialogKind, Live};
        cx.update(gpui_component::init);
        let (view, vcx) = cx.add_window_view(|window, cx| {
            TuiView::live(window, cx, live_cfg(), Hidden::default(), 0.)
        });
        let mut l = Live::new();
        l.starting = false;
        l.dialogs.push(Dialog {
            kind: DialogKind::Plan {
                id: "p".into(),
                plan: "do it".into(),
            },
            options: vec![("yes".into(), "Yes".into()), ("no".into(), "No".into())],
            sel: 1,
            armed_until: 0,
            engaged: false,
        });
        view.update(vcx, |t, _| t.set_live(l));
        vcx.simulate_resize(size(px(1400.), px(900.)));
        vcx.run_until_parked();
        let (dlg, prompt, chat) = (
            vcx.debug_bounds("dialog").expect("dialog drawn"),
            vcx.debug_bounds("prompt").expect("prompt drawn"),
            vcx.debug_bounds("p-chat").expect("chat drawn"),
        );
        assert!(dlg.bottom() <= prompt.top(), "above the prompt");
        assert!(
            dlg.left() >= chat.left() && dlg.right() <= chat.right(),
            "inside the chat column"
        );
        assert!(
            dlg.size.width < px(1400.) - px(400.),
            "not a window-wide modal"
        );
        assert!(view.read_with(vcx, |t, _| t.attention()).is_some());
    }

    /// Frames that arrive while the window renders must not stay in the atlas (each is megabytes of GPU memory).
    #[gpui::test]
    fn frames_arriving_during_a_render_leave_nothing_in_the_atlas(cx: &mut TestAppContext) {
        use crate::live::Live;
        use browser_view::{FakeSource, PageState, sample_jpeg};
        use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
        cx.update(gpui_component::init);
        let (view, vcx) = cx.add_window_view(|window, cx| {
            TuiView::live(window, cx, live_cfg(), Hidden::default(), 0.)
        });
        let mut l = Live::new();
        l.starting = false;
        view.update(vcx, |t, _| t.set_live(l));
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let fake = FakeSource::new(sample_jpeg(8, 8), PageState::default());
        let put = view.update(vcx, |t, cx| {
            (t.shown, t.active, t.ts.tab) = (true, true, ChatTab::Browser);
            t.ts.bv.attach(fake, rt.handle().clone());
            cx.notify();
            t.ts.bv.test_slot()
        });
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let pump = std::thread::spawn({
            let stop = stop.clone();
            move || {
                let mut sent = vec![];
                while !stop.load(SeqCst) {
                    sent.extend(put(true));
                    std::thread::sleep(std::time::Duration::from_micros(200));
                }
                (sent, put)
            }
        });
        for _ in 0..200 {
            view.update(vcx, |_, cx| cx.notify());
            vcx.run_until_parked();
        }
        stop.store(true, SeqCst);
        let (sent, put) = pump.join().unwrap();
        // images of the frames still uploaded: with the last one on screen, then after it left
        let [shown, left] = [true, false].map(|on_screen| {
            if !on_screen {
                put(false);
            }
            view.update(vcx, |_, cx| cx.notify());
            vcx.run_until_parked();
            vcx.update(|window, _| {
                sent.iter()
                    .filter(|i| window.has_image_atlas_entry(i))
                    .count()
            })
        });
        eprintln!(
            "atlas: {} frames arrived, {shown} held with the last on screen, {left} after it left",
            sent.len()
        );
        assert_eq!((shown, left), (1, 0));
    }

    /// The page takes keys only while it holds the focus; Esc gives them back; a pending dialog and app chords keep
    /// theirs; while the agent is using the tab the keys are dropped with a status and nothing queues.
    #[gpui::test]
    fn the_page_gets_keys_only_while_it_holds_the_focus(cx: &mut TestAppContext) {
        use crate::live::Live;
        use browser_view::{FakeSource, PageState, sample_jpeg};
        cx.update(gpui_component::init);
        let (view, vcx) = cx.add_window_view(|window, cx| {
            TuiView::live(window, cx, live_cfg(), Hidden::default(), 0.)
        });
        let mut l = Live::new();
        l.starting = false;
        view.update(vcx, |t, _| t.set_live(l));
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let fake = FakeSource::new(sample_jpeg(8, 8), PageState::default());
        view.update_in(vcx, |t, window, cx| {
            t.ts.tab = ChatTab::Browser;
            t.ts.bv.attach(fake.clone(), rt.handle().clone());
            let f = cx.focus_handle();
            window.focus(&f, cx);
            t.ts.bv.focus = Some(f);
        });
        let key = |vcx: &mut gpui::VisualTestContext, k: &'static str| {
            let mut ks = gpui::Keystroke::parse(k).unwrap();
            ks.key_char = (k.chars().count() == 1).then(|| k.to_string());
            view.update_in(vcx, |t, window, cx| t.on_key(&ks, window, cx))
        };
        let inputs = || {
            fake.calls()
                .into_iter()
                .filter(|c| c.starts_with("input"))
                .count()
        };
        let settle = |n: usize| {
            for _ in 0..200 {
                if inputs() >= n {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            panic!("input {n} never arrived: {:?}", fake.calls());
        };
        // focused: consumed and sent
        assert!(key(vcx, "a"));
        settle(1);
        // (app chords are not the page's: `page_key` is tested for both chord sets; on Windows and Linux Ctrl+1 is
        // also an app chord of `on_key` itself that leaves the tab, so it cannot be pressed here)
        assert_eq!(inputs(), 1);
        // the agent is using the tab: the status shows, the key is dropped
        *fake.input_err.lock().unwrap() = Some("the agent is using this tab".into());
        assert!(key(vcx, "b"));
        settle(2);
        for _ in 0..200 {
            if view.read_with(vcx, |t, _| t.ts.bv.snapshot().3.is_some()) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(
            view.read_with(vcx, |t, _| t.ts.bv.snapshot().3).as_deref(),
            Some("the agent is using this tab")
        );
        // Esc gives the keys back; the next key is not the page's
        assert!(key(vcx, "escape"));
        assert!(!view.update_in(vcx, |t, window, _| {
            t.ts.bv.focus.as_ref().unwrap().is_focused(window)
        }));
        let _ = key(vcx, "c");
        std::thread::sleep(std::time::Duration::from_millis(60));
        assert_eq!(inputs(), 2, "{:?}", fake.calls());
        drop(rt);
    }

    /// The keys of a pending approval: ignored under Settings; on screen they answer it (the guard for text
    /// typed ahead is the test below); Esc rejects at once.
    #[gpui::test]
    fn dialog_keys_need_the_tui_view_and_an_engaged_dialog(cx: &mut TestAppContext) {
        use crate::live::{Dialog, DialogKind, Live};
        cx.update(gpui_component::init);
        let (view, vcx) = cx.add_window_view(|window, cx| {
            TuiView::live(window, cx, live_cfg(), Hidden::default(), 0.)
        });
        let mut l = Live::new();
        l.starting = false;
        l.dialogs.push(Dialog {
            kind: DialogKind::Plan {
                id: "p".into(),
                plan: "do it".into(),
            },
            options: vec![("yes".into(), "Yes".into()), ("no".into(), "No".into())],
            sel: 0,
            armed_until: 0,
            engaged: false,
        });
        view.update(vcx, |t, _| t.set_live(l));
        let pending = |view: &gpui::Entity<TuiView>, vcx: &mut gpui::VisualTestContext| {
            view.read_with(vcx, |t, _| t.live.as_ref().unwrap().live.dialogs.len())
        };
        let press =
            |view: &gpui::Entity<TuiView>, vcx: &mut gpui::VisualTestContext, k: &'static str| {
                let ks = gpui::Keystroke::parse(k).unwrap();
                view.update_in(vcx, |t, window, cx| t.on_key(&ks, window, cx))
            };
        // under Settings: not consumed, nothing answered
        view.update(vcx, |t, _| t.shown = false);
        assert!(!press(&view, vcx, "enter"));
        assert!(!press(&view, vcx, "1"));
        assert_eq!(pending(&view, vcx), 1);
        view.update(vcx, |t, _| t.shown = true);
        // no slide-over column while a dialog waits
        view.update(vcx, |t, cx| t.toggle_drawer(Side::Left, cx));
        assert!(view.read_with(vcx, |t, _| t.drawer.is_none()));
        // engaged by an arrow key: Enter answers
        press(&view, vcx, "down");
        press(&view, vcx, "enter");
        assert_eq!(pending(&view, vcx), 0);
    }

    /// An approval is ready for Enter once its first frame is drawn (no arrow key first) when nothing is typed in the
    /// prompt; a key before that frame, or with a draft in the prompt, is swallowed; a digit never picks a broadening
    /// option ("always allow") before the person touched the dialog.
    #[gpui::test]
    fn an_approval_answers_enter_after_its_first_frame_and_digits_never_widen_untouched(
        cx: &mut TestAppContext,
    ) {
        use crate::live::{Dialog, DialogKind, Live};
        cx.update(gpui_component::init);
        let dialog = || Dialog {
            kind: DialogKind::Plan {
                id: "p".into(),
                plan: "do it".into(),
            },
            options: vec![
                ("yes".into(), "Yes".into()),
                ("always".into(), "Always".into()),
                ("no".into(), "No".into()),
            ],
            sel: 0,
            armed_until: 0,
            engaged: false,
        };
        // (typed ahead, draw first, key, dialogs left)
        for (typed, drawn, key, left) in [
            (false, true, "enter", 0),
            (false, false, "enter", 1),
            (true, true, "enter", 1),
            (true, true, "1", 1),
            (false, true, "2", 1),
            (false, true, "1", 0),
            (false, true, "3", 0),
        ] {
            let (view, vcx) = cx.add_window_view(|window, cx| {
                TuiView::live(window, cx, live_cfg(), Hidden::default(), 0.)
            });
            let mut l = Live::new();
            l.starting = false;
            view.update(vcx, |t, _| t.set_live(l));
            if typed {
                view.update_in(vcx, |t, window, cx| {
                    let p = t.live.as_ref().unwrap().prompt.clone();
                    p.update(cx, |s, cx| s.set_value("half a sentence", window, cx));
                });
            }
            view.update(vcx, |t, _| {
                t.live.as_mut().unwrap().live.dialogs.push(dialog())
            });
            if drawn {
                vcx.simulate_resize(size(px(1400.), px(900.)));
                vcx.run_until_parked();
            }
            let ks = gpui::Keystroke::parse(key).unwrap();
            view.update_in(vcx, |t, window, cx| t.on_key(&ks, window, cx));
            let n = view.read_with(vcx, |t, _| t.live.as_ref().unwrap().live.dialogs.len());
            assert_eq!(n, left, "typed={typed} drawn={drawn} key={key}");
        }
    }

    /// A confirmation whose default only keeps things as they are (Bypass, Trust, Revoke, Close workspace, Clean,
    /// memory confirm) answers a bare Enter after its first frame, with an empty prompt and once armed; digits
    /// stay locked for every other option; before the first frame or with a draft nothing is answered; the footer
    /// says what Enter does.
    #[gpui::test]
    fn a_safe_default_confirmation_answers_enter_but_never_the_dangerous_option(
        cx: &mut TestAppContext,
    ) {
        use crate::live::{Dialog, DialogKind, Live, PickerKind};
        cx.update(gpui_component::init);
        let kinds = [
            (
                PickerKind::Bypass,
                "cancel",
                "enable",
                "Enter keeps the current mode",
            ),
            (
                PickerKind::Trust,
                "no",
                "session",
                "Enter keeps the folder untrusted",
            ),
            (
                PickerKind::Revoke,
                "keep",
                "revoke",
                "Enter keeps it trusted",
            ),
            (
                PickerKind::CloseWorkspace,
                "cancel",
                "close:k",
                "Enter closes nothing",
            ),
            (PickerKind::Clean, "cancel", "User", "Enter deletes nothing"),
            (PickerKind::MemConfirm, "no", "yes", "Enter says no"),
        ];
        for (kind, safe, risky, footer) in kinds {
            let dialog = || Dialog {
                kind: DialogKind::Picker {
                    kind,
                    title: format!("{kind:?}?"),
                    headers: vec![],
                },
                options: vec![(safe.into(), "Safe".into()), (risky.into(), "Risky".into())],
                sel: 0,
                armed_until: 0,
                engaged: false,
            };
            let d = dialog();
            assert!(d.safe_default() && !d.answerable(), "{kind:?}");
            assert!(
                d.armed_footer().is_some_and(|f| f.starts_with(footer)),
                "{kind:?}"
            );
            // a dangerous option first is never armed
            let mut bad = dialog();
            bad.options.swap(0, 1);
            assert!(
                !bad.safe_default() && bad.armed_footer().is_none(),
                "{kind:?}"
            );
            // (typed ahead, draw first, key, dialogs left)
            for (typed, drawn, key, left) in [
                (false, true, "enter", 0),
                (false, false, "enter", 1),
                (true, true, "enter", 1),
                (false, true, "2", 1),
                (false, true, "1", 0),
            ] {
                let (view, vcx) = cx.add_window_view(|window, cx| {
                    TuiView::live(window, cx, live_cfg(), Hidden::default(), 0.)
                });
                let mut l = Live::new();
                l.starting = false;
                view.update(vcx, |t, _| t.set_live(l));
                if typed {
                    view.update_in(vcx, |t, window, cx| {
                        let p = t.live.as_ref().unwrap().prompt.clone();
                        p.update(cx, |s, cx| s.set_value("half a sentence", window, cx));
                    });
                }
                view.update(vcx, |t, _| {
                    t.live.as_mut().unwrap().live.dialogs.push(dialog())
                });
                if drawn {
                    vcx.simulate_resize(size(px(1400.), px(900.)));
                    vcx.run_until_parked();
                }
                let ks = gpui::Keystroke::parse(key).unwrap();
                view.update_in(vcx, |t, window, cx| t.on_key(&ks, window, cx));
                let n = view.read_with(vcx, |t, _| t.live.as_ref().unwrap().live.dialogs.len());
                assert_eq!(n, left, "{kind:?} typed={typed} drawn={drawn} key={key}");
            }
        }
    }

    /// The real approval path (`UiMsg::Approval`, armed on arrival, drawn, then a bare Enter through `on_key`, the
    /// function the keystroke interceptor calls) with an empty prompt: answered once the arming delay is over, no arrow.
    #[gpui::test]
    fn a_real_approval_with_an_empty_prompt_answers_a_bare_enter_after_arming(
        cx: &mut TestAppContext,
    ) {
        use crate::live::Live;
        cx.update(gpui_component::init);
        let (view, vcx) = cx.add_window_view(|window, cx| {
            TuiView::live(window, cx, live_cfg(), Hidden::default(), 0.)
        });
        let mut l = Live::new();
        l.starting = false;
        view.update(vcx, |t, _| t.set_live(l));
        let ask = crate::engine::AskApproval {
            id: "ap1".into(),
            agent_id: None,
            tool: "Bash".into(),
            input: serde_json::json!({"command": "ls"}),
            dialog: "permission",
            prompt: String::new(),
            reason: "needs approval".into(),
            origin: None,
            suggestions: vec![],
        };
        view.update(vcx, |t, _| {
            let lu = t.live.as_mut().unwrap();
            lu.live.on_msg(
                crate::engine::UiMsg::Approval(Box::new(ask)),
                crate::live::now_ms(),
            );
            lu.dirty = true;
        });
        vcx.simulate_resize(size(px(1400.), px(900.)));
        vcx.run_until_parked();
        let enter = gpui::Keystroke::parse("enter").unwrap();
        let left = |view: &gpui::Entity<TuiView>, vcx: &mut gpui::VisualTestContext| {
            view.read_with(vcx, |t, _| t.live.as_ref().unwrap().live.dialogs.len())
        };
        view.update_in(vcx, |t, window, cx| t.on_key(&enter, window, cx));
        assert_eq!(left(&view, vcx), 1, "inside the arming delay");
        std::thread::sleep(std::time::Duration::from_millis(
            crate::live::ARM_MS as u64 + 50,
        ));
        view.update_in(vcx, |t, window, cx| t.on_key(&enter, window, cx));
        assert_eq!(left(&view, vcx), 0, "bare Enter after arming");
    }

    /// A folder chosen from the Workspace panel of the slide-over column closes the column (it used to stay
    /// open, as if the picker had never been answered).
    #[gpui::test]
    fn choosing_a_folder_closes_the_drawer_it_was_picked_from(cx: &mut TestAppContext) {
        use crate::live::Live;
        cx.update(gpui_component::init);
        let (view, vcx) = cx.add_window_view(|window, cx| {
            TuiView::live(window, cx, live_cfg(), Hidden::default(), 0.)
        });
        let mut l = Live::new();
        l.starting = false;
        view.update(vcx, |t, _| t.set_live(l));
        view.update(vcx, |t, cx| {
            t.drawer = Some(Side::Left);
            t.open_folder(std::path::Path::new("/no/such/folder/for/the/test"), cx);
            assert!(t.drawer.is_none());
        });
    }

    /// The send picker is a dialog like the others: under Settings no key reaches it (no typing into its
    /// filter, no Enter), on screen Enter picks at once (the person opened it), and Esc sends nothing.
    #[gpui::test]
    fn the_send_picker_ignores_keys_while_hidden(cx: &mut TestAppContext) {
        use crate::live::Live;
        cx.update(gpui_component::init);
        let (view, vcx) = cx.add_window_view(|window, cx| {
            TuiView::live(window, cx, live_cfg(), Hidden::default(), 0.)
        });
        let mut l = Live::new();
        l.starting = false;
        l.commands.push(crate::live::send_command());
        l.set_peer_rows(
            vec![serde_json::json!({"address": "ws:aaaa/sess:11111111-x/agent:main",
                "workspace": {"label": "api"}, "session": {"short_id": "11111111", "name": "backend"},
                "agent": {"instance": "main", "status": "idle"}})],
            0,
        );
        l.submit("/send");
        l.dialogs[0].armed_until = 0;
        view.update(vcx, |t, _| t.set_live(l));
        let state = |view: &gpui::Entity<TuiView>, vcx: &mut gpui::VisualTestContext| {
            view.read_with(vcx, |t, _| {
                let l = &t.live.as_ref().unwrap().live;
                (
                    l.dialogs.len(),
                    l.send_to.is_some(),
                    l.send_pick.as_ref().map(|p| p.filter.clone()),
                )
            })
        };
        let press =
            |view: &gpui::Entity<TuiView>, vcx: &mut gpui::VisualTestContext, k: &'static str| {
                let ks = gpui::Keystroke::parse(k).unwrap();
                view.update_in(vcx, |t, window, cx| t.on_key(&ks, window, cx))
            };
        view.update(vcx, |t, _| t.shown = false);
        for k in ["enter", "a", "escape"] {
            assert!(!press(&view, vcx, k));
        }
        assert_eq!(state(&view, vcx), (1, false, Some(String::new())));
        view.update(vcx, |t, _| t.shown = true);
        // untouched: an Enter typed ahead picks nothing
        press(&view, vcx, "enter");
        assert_eq!(state(&view, vcx), (1, false, Some(String::new())));
        press(&view, vcx, "down");
        press(&view, vcx, "enter");
        assert_eq!(
            state(&view, vcx),
            (0, true, None),
            "picked: the chip is set"
        );
    }

    /// The close-workspace confirmation is a dialog like the others: under Settings no key reaches it
    /// (Enter, Down, Esc change nothing), and on screen an Enter typed ahead picks nothing.
    #[gpui::test]
    fn the_close_workspace_dialog_ignores_keys_while_hidden(cx: &mut TestAppContext) {
        use crate::live::Live;
        cx.update(gpui_component::init);
        let (view, vcx) = cx.add_window_view(|window, cx| {
            TuiView::live(window, cx, live_cfg(), Hidden::default(), 0.)
        });
        let mut l = Live::new();
        l.starting = false;
        l.view.workspaces.workspaces = vec![synthesis_view::workspaces::WorkspaceRow {
            root: "/w/other".into(),
            key: "other".into(),
            label: "other".into(),
            sessions: vec![synthesis_view::workspaces::SessionRow {
                id: "a".into(),
                title: "t".into(),
                status: synthesis_core::SessionStatus::Idle,
                updated_at: String::new(),
                mtime: 0,
                is_live: false,
            }],
            available: true,
            changes: None,
        }];
        l.ask_close_workspace(Some("other"), 0);
        l.dialogs[0].armed_until = 0;
        view.update(vcx, |t, _| t.set_live(l));
        let state = |view: &gpui::Entity<TuiView>, vcx: &mut gpui::VisualTestContext| {
            view.read_with(vcx, |t, _| {
                let d = &t.live.as_ref().unwrap().live.dialogs;
                (d.len(), d.first().map(|d| (d.sel, d.engaged)))
            })
        };
        let press =
            |view: &gpui::Entity<TuiView>, vcx: &mut gpui::VisualTestContext, k: &'static str| {
                let ks = gpui::Keystroke::parse(k).unwrap();
                view.update_in(vcx, |t, window, cx| t.on_key(&ks, window, cx))
            };
        view.update(vcx, |t, _| t.shown = false);
        for k in ["enter", "down", "1", "2", "escape"] {
            assert!(!press(&view, vcx, k));
        }
        assert_eq!(state(&view, vcx), (1, Some((0, false))), "untouched");
        view.update(vcx, |t, _| t.shown = true);
        press(&view, vcx, "enter");
        assert_eq!(
            state(&view, vcx),
            (1, Some((0, false))),
            "typed ahead picks nothing"
        );
        press(&view, vcx, "escape");
        assert_eq!(state(&view, vcx).0, 0, "Esc cancels");
    }

    /// A click on a Running row selects and loads it and the list keeps the keys; a second click on the
    /// highlighted row hands the keys to the chat (the prompt holds the focus); the rows never reorder.
    #[gpui::test]
    fn a_row_click_only_selects_and_a_click_on_the_highlighted_row_enters_it(
        cx: &mut TestAppContext,
    ) {
        use crate::live::{Focus, Live};
        use gpui::Focusable as _;
        use synthesis_view::workspaces::{SessionRow, WorkspaceRow, fold_dir};
        cx.update(gpui_component::init);
        let (view, vcx) = cx.add_window_view(|window, cx| {
            TuiView::live(window, cx, live_cfg(), Hidden::default(), 0.)
        });
        let mut l = Live::new();
        l.starting = false;
        l.cwd = "/w/proj".into();
        l.sid = "a".into();
        l.ws_key = fold_dir("/w/proj");
        let row = |id: &str| SessionRow {
            id: id.into(),
            title: id.into(),
            status: synthesis_core::SessionStatus::Idle,
            updated_at: String::new(),
            mtime: 0,
            is_live: false,
        };
        l.view.workspaces.workspaces = vec![WorkspaceRow {
            root: "/w/proj".into(),
            key: l.ws_key.clone(),
            label: "proj".into(),
            sessions: vec![row("a"), row("b"), row("c")],
            available: true,
            changes: None,
        }];
        l.focus = Focus::Running;
        view.update(vcx, |t, _| t.set_live(l));
        vcx.simulate_resize(size(px(1400.), px(900.)));
        vcx.run_until_parked();
        let ids = |view: &gpui::Entity<TuiView>, vcx: &mut gpui::VisualTestContext| {
            view.read_with(vcx, |t, _| {
                t.snap
                    .running
                    .iter()
                    .map(|r| r.id.clone())
                    .collect::<Vec<_>>()
            })
        };
        let before = ids(&view, vcx);
        assert_eq!(before, ["a", "b", "c"]);
        view.update_in(vcx, |t, window, cx| t.click_running(1, window, cx));
        vcx.run_until_parked();
        let (focus, sel, focused) = view.update_in(vcx, |t, window, cx| {
            let lu = t.live.as_ref().unwrap();
            (
                lu.live.focus,
                lu.live.run_sel,
                lu.prompt.focus_handle(cx).is_focused(window),
            )
        });
        assert_eq!((focus, sel, focused), (Focus::Running, 1, false));
        assert_eq!(ids(&view, vcx), before, "the click moves no row");
        view.update_in(vcx, |t, window, cx| t.click_running(1, window, cx));
        vcx.run_until_parked();
        let (focus, focused) = view.update_in(vcx, |t, window, cx| {
            let lu = t.live.as_ref().unwrap();
            (lu.live.focus, lu.prompt.focus_handle(cx).is_focused(window))
        });
        assert_eq!((focus, focused), (Focus::Chat, true));
    }
}
