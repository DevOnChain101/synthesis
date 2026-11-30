//! The right column: the panes Terminal, Browser, Files, Diff and Details (phase C2, spec 5.3). Each title-bar button
//! opens and closes its own pane; the open ones are stacked, each with a header (title, close), with a splitter
//! between neighbours. One column per window; which panes are open, their share of the height and the width are the
//! window's. The Terminal, Browser, Files and Diff panes are the TUI view's own (`TuiView::embed_pane`), one set per
//! session, kept by `SessionHost`; the person's shell and page never leave those panes: nothing here reads a file,
//! sends an event or touches the conductor (guard test below).

use gpui::{
    AnyElement, App, Context, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Window, canvas, div,
    prelude::*, px,
};

use super::frames::Frame;
use super::kit;
use super::tokens::{self as t, hsla};
use super::{SuperAgentView, TITLE_ROW_H, ib};
use crate::tui_view::ChatTab;

pub const DEFAULT_W: f32 = 340.;
pub const MIN_W: f32 = 280.;
pub const MAX_W: f32 = 640.;
pub const STEP: f32 = 16.;
/// A splitter never makes a pane lower than this; panes that do not fit scroll.
pub const MIN_H: f32 = 160.;
/// Below this window width the column floats over the panel instead of sharing the row.
pub const OVERLAY_BELOW: f32 = 1100.;

/// One pane of the column; the order is the title bar's and the stack's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Segment {
    Terminal,
    Browser,
    Files,
    Diff,
    Details,
}

pub const ALL: [Segment; 5] = [
    Segment::Terminal,
    Segment::Browser,
    Segment::Files,
    Segment::Diff,
    Segment::Details,
];

impl Segment {
    pub fn label(self) -> &'static str {
        match self {
            Self::Details => "Details",
            Self::Terminal => "Terminal",
            Self::Browser => "Browser",
            Self::Files => "Files",
            Self::Diff => "Diff",
        }
    }

    /// The element names of the pane, its close button and the splitter under it.
    fn ids(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Terminal => (
                "sa-pane-terminal",
                "sa-pane-x-terminal",
                "sa-split-terminal",
            ),
            Self::Browser => ("sa-pane-browser", "sa-pane-x-browser", "sa-split-browser"),
            Self::Files => ("sa-pane-files", "sa-pane-x-files", "sa-split-files"),
            Self::Diff => ("sa-pane-diff", "sa-pane-x-diff", "sa-split-diff"),
            Self::Details => ("sa-pane-details", "sa-pane-x-details", "sa-split-details"),
        }
    }

    fn tab(self) -> Option<ChatTab> {
        match self {
            Self::Details => None,
            Self::Terminal => Some(ChatTab::Terminal),
            Self::Browser => Some(ChatTab::Browser),
            Self::Files => Some(ChatTab::Files),
            Self::Diff => Some(ChatTab::Diff),
        }
    }

    /// The segment that shows the TUI view's tab `t` (`None`: the chat has none).
    pub fn of(t: ChatTab) -> Option<Self> {
        ALL.into_iter().find(|s| s.tab() == Some(t))
    }
}

/// Which segments the front frame offers (the availability table of spec 5.3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Avail {
    pub details: bool,
    pub terminal: bool,
    pub browser: bool,
    pub files: bool,
    pub diff: bool,
}

impl Avail {
    pub fn has(self, s: Segment) -> bool {
        match s {
            Segment::Details => self.details,
            Segment::Terminal => self.terminal,
            Segment::Browser => self.browser,
            Segment::Files => self.files,
            Segment::Diff => self.diff,
        }
    }
}

/// `remote`: the session runs in WSL, which has a shell through `wsl.exe` and no browser.
pub fn avail(f: &Frame, remote: bool) -> Avail {
    match f {
        Frame::Session(_) => Avail {
            details: true,
            terminal: true,
            browser: !remote,
            // WSL: the tree and the change badges work, the per-file diff says so itself
            files: true,
            diff: true,
        },
        Frame::Outcome(_) | Frame::Worker(..) => Avail {
            details: true,
            ..Avail::default()
        },
        Frame::Home | Frame::NewGoal(_) | Frame::Picker => Avail::default(),
    }
}

/// Why `s` is dimmed in front frame `f` (the tooltip).
pub fn why_not(f: &Frame, s: Segment) -> &'static str {
    match (f, s) {
        (Frame::Home, _) => "the home has no panes",
        (Frame::Session(_), Segment::Browser) => "no browser when the session runs in WSL",
        (Frame::Outcome(_), _) => "an outcome has Details only",
        (Frame::Worker(..), _) => {
            "a worker has Details only: a shell in a running attempt would change what is verified"
        }
        (_, Segment::Details) => "nothing to show for this tab",
        _ => "open a session of your own for this",
    }
}

/// The window's column state.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Side {
    open: [bool; 5],
    /// Share of the column's height of each pane, relative to the other open ones.
    weight: [f32; 5],
    pub width: f32,
}

impl Default for Side {
    fn default() -> Self {
        Self {
            open: [false; 5],
            weight: [1.; 5],
            width: DEFAULT_W,
        }
    }
}

impl Side {
    /// The widest the column may be in a window `win` px wide: 640 or 60 % of it, the smaller (never below 280).
    pub fn max_width(win: f32) -> f32 {
        MAX_W.min(win * 0.6).max(MIN_W)
    }

    pub fn set_width(&mut self, w: f32, win: f32) {
        self.width = w.clamp(MIN_W, Self::max_width(win));
    }

    pub fn is_open(&self, s: Segment) -> bool {
        self.open[s as usize]
    }

    /// The panes on screen, top to bottom: the open ones the frame offers (the others stay open for later).
    pub fn shown(&self, a: Avail) -> Vec<Segment> {
        ALL.into_iter()
            .filter(|s| self.is_open(*s) && a.has(*s))
            .collect()
    }

    pub fn set_open(&mut self, s: Segment, open: bool) {
        self.open[s as usize] = open;
    }

    /// A title-bar icon or shortcut: opens the pane, or closes it. `false`: `s` is not offered here.
    pub fn toggle(&mut self, s: Segment, a: Avail) -> bool {
        if !a.has(s) {
            return false;
        }
        self.set_open(s, !self.is_open(s));
        true
    }

    /// The splitter between `above` (`ha` px high) and `below` (`hb`) moved so that `above` wants `want` px:
    /// neither goes under [`MIN_H`], and what the two hold together stays the same.
    pub fn split(&mut self, above: Segment, below: Segment, ha: f32, hb: f32, want: f32) {
        let room = ha + hb;
        if room < 2. * MIN_H {
            return;
        }
        let a = want.clamp(MIN_H, room - MIN_H);
        let sum = self.weight[above as usize] + self.weight[below as usize];
        self.weight[above as usize] = sum * a / room;
        self.weight[below as usize] = sum - self.weight[above as usize];
    }
}

impl SuperAgentView {
    /// The id of the front frame when it is a hosted session.
    fn front_session(&self, cx: &App) -> Option<String> {
        match self.frames.active() {
            Frame::Session(id) if self.host.read(cx).ids().contains(id) => Some(id.clone()),
            _ => None,
        }
    }

    pub(crate) fn side_avail(&self, cx: &App) -> Avail {
        let f = self.frames.active();
        let hosted = self.front_session(cx);
        let remote = hosted
            .as_ref()
            .is_some_and(|id| self.host.read(cx).remote(id, cx));
        match (f, hosted) {
            // an ended session has no shell or browser to show, only its facts
            (Frame::Session(_), None) => Avail {
                details: true,
                ..Avail::default()
            },
            _ => avail(f, remote),
        }
    }

    pub(crate) fn side_shown(&self, cx: &App) -> Vec<Segment> {
        self.side.shown(self.side_avail(cx))
    }

    /// Tells the hosted sessions which panes the column shows: only the front session, only while this view is on
    /// screen, gets its Terminal, Browser, Files and Diff panes (and with them the keys, the casting browser); the
    /// others hide theirs.
    pub(crate) fn sync_side(&mut self, cx: &mut Context<Self>) {
        let want: Vec<ChatTab> = if self.visible {
            self.side_shown(cx)
                .into_iter()
                .filter_map(Segment::tab)
                .collect()
        } else {
            Vec::new()
        };
        let front = self.front_session(cx);
        self.host.update(cx, |h, cx| {
            h.set_sides(front.as_deref().map(|id| (id, want.as_slice())), cx)
        });
        cx.notify();
    }

    /// A Run click in the chat of session `id`: its Terminal pane opens (only for the front session).
    pub(crate) fn show_terminal(&mut self, id: &str, cx: &mut Context<Self>) {
        // the orchestrator chat's Run comes from the home: the session whose terminal it is comes forward first
        if self.host.read(cx).ids().iter().any(|i| i == id)
            && self.front_session(cx).as_deref() != Some(id)
        {
            self.open(Frame::Session(id.to_string()), cx);
        }
        self.show_segment(id, Segment::Terminal, cx);
    }

    /// `/files` or `/diff` in session `id`: its pane opens (only for the front session).
    pub(crate) fn show_pane(&mut self, id: &str, tab: ChatTab, cx: &mut Context<Self>) {
        if let Some(s) = Segment::of(tab) {
            self.show_segment(id, s, cx);
        }
    }

    fn show_segment(&mut self, id: &str, s: Segment, cx: &mut Context<Self>) {
        if self.side_avail(cx).has(s) && self.front_session(cx).as_deref() == Some(id) {
            self.side.set_open(s, true);
            self.sync_side(cx);
        }
    }

    /// A title-bar icon, a shortcut or a pane's close button.
    pub(crate) fn toggle_side(&mut self, s: Segment, cx: &mut Context<Self>) {
        let a = self.side_avail(cx);
        let offered = self.side.toggle(s, a);
        self.notice = (!offered).then(|| {
            format!(
                "{} is not available here: {}.",
                s.label(),
                why_not(self.frames.active(), s)
            )
        });
        self.sync_side(cx);
        // one click to a shell or a browser that is ready to use; only the person's own opening starts one
        if offered
            && self.side.is_open(s)
            && let Some(id) = self.front_session(cx)
        {
            self.host.update(cx, |h, cx| match s {
                Segment::Terminal => h.open_terminal(&id, cx),
                Segment::Browser => h.open_browser(&id, cx),
                _ => {}
            });
        }
    }

    /// Closing the last shell of the Terminal pane closes the pane.
    pub(crate) fn close_side_if_empty(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.front_session(cx) else {
            return;
        };
        let empty = self.side_shown(cx).into_iter().find(|s| {
            s.tab()
                .is_some_and(|k| self.host.read(cx).pane_closed(&id, k, cx))
        });
        if let Some(s) = empty {
            self.side.set_open(s, false);
            self.sync_side(cx);
        }
    }

    /// Left widens, Right narrows (the grip is the column's left edge), in steps of 16.
    pub(crate) fn resize_side(&mut self, by: f32, window: &Window, cx: &mut Context<Self>) {
        let w = self.side.width + by;
        self.side
            .set_width(w, f32::from(window.viewport_size().width));
        cx.notify();
    }

    /// `x`: the pointer while the grip is dragged (window px); the column's right edge is 8 px inside the window.
    pub(crate) fn drag_side(&mut self, x: f32, window: &Window, cx: &mut Context<Self>) {
        let win = f32::from(window.viewport_size().width);
        self.side.set_width(win - t::S2 - x, win);
        cx.notify();
    }

    /// The splitter under pane `above` moves: `to` gives the height `above` wants from its top and height now.
    fn split_side(
        &mut self,
        above: Segment,
        to: impl FnOnce(f32, f32) -> f32,
        cx: &mut Context<Self>,
    ) {
        let shown = self.side_shown(cx);
        let Some(below) = shown
            .iter()
            .position(|s| *s == above)
            .and_then(|i| shown.get(i + 1))
        else {
            return;
        };
        let (a, b) = {
            let h = self.pane_bounds.borrow();
            (h[above as usize], h[*below as usize])
        };
        let (top, ha) = (f32::from(a.origin.y), f32::from(a.size.height));
        let want = to(top, ha);
        self.side
            .split(above, *below, ha, f32::from(b.size.height), want);
        cx.notify();
    }

    /// `y`: the pointer while the splitter under `above` is dragged (window px).
    pub(crate) fn drag_split(&mut self, above: Segment, y: f32, cx: &mut Context<Self>) {
        self.split_side(above, |top, _| y - top, cx);
    }

    /// Up and Down on the focused splitter, in steps of 16; true when one had the focus.
    pub(crate) fn split_key(&mut self, key: &str, window: &Window, cx: &mut Context<Self>) -> bool {
        let by = match key {
            "up" => -STEP,
            "down" => STEP,
            _ => return false,
        };
        let Some(above) = ALL
            .into_iter()
            .find(|s| self.split_focus[*s as usize].is_focused(window))
        else {
            return false;
        };
        self.split_side(above, |_, h| h + by, cx);
        true
    }

    fn splitter(&self, above: Segment, cx: &mut Context<Self>) -> AnyElement {
        let (_, _, id) = above.ids();
        let focus = self.split_focus[above as usize].clone();
        div()
            .id(id)
            .debug_selector(move || id.to_string())
            .track_focus(&focus)
            .flex_none()
            .h(px(t::S2))
            .w_full()
            .rounded(px(t::R_PILL))
            .cursor_row_resize()
            .hover(|d| d.bg(hsla(t::ACCENT).opacity(0.35)))
            .focus(|d| d.bg(hsla(t::ACCENT).opacity(0.6)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |v, _, window, cx| {
                    v.split_drag = Some(above);
                    window.focus(&focus, cx);
                }),
            )
            .into_any_element()
    }

    /// One pane: its header (title, close) over its body, `share` of the column's height.
    fn side_pane(
        &mut self,
        seg: Segment,
        share: f32,
        overlay: bool,
        modal: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let body = match (seg.tab(), self.front_session(cx)) {
            (Some(k), Some(id)) => self
                .host
                .update(cx, |h, cx| h.pane(&id, k, modal, window, cx))
                .unwrap_or_else(|| div().into_any_element()),
            _ => div()
                .id("sa-details-scroll")
                .size_full()
                .overflow_y_scroll()
                .child(self.details(cx))
                .into_any_element(),
        };
        let (id, close, _) = seg.ids();
        let header = div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(t::S2))
            .child(
                kit::text(t::T2, t::W_MEDIUM, t::TEXT_STRONG)
                    .flex_1()
                    .child(seg.label()),
            )
            .child(ib(
                close,
                "close",
                format!("Close {}", seg.label()),
                (24., 24.),
                (true, false),
                cx.listener(move |v, _, _, cx| v.toggle_side(seg, cx)),
            ));
        let bounds = self.pane_bounds.clone();
        let card = div()
            .flex_1()
            .min_h(px(0.))
            .flex()
            .flex_col()
            .gap(px(t::S2))
            .p(px(t::S3))
            .pt(px(t::S2))
            .overflow_hidden()
            .rounded(px(t::R_PANEL))
            .bg(if overlay {
                hsla(t::ELEVATED)
            } else {
                t::surface_fill()
            })
            .border_1()
            .border_color(t::stroke())
            .child(header)
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .child(body),
            );
        // the flex item has no padding or border, so the panes' heights are exactly in the ratio of their shares
        let mut pane = div()
            .debug_selector(move || id.to_string())
            .relative()
            .flex_basis(px(0.))
            .min_h(px(MIN_H))
            .flex()
            .flex_col()
            .child(
                canvas(
                    move |b, _, _| bounds.borrow_mut()[seg as usize] = b,
                    |_, _, _, _| {},
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            )
            .child(card);
        pane.style().flex_grow = Some(share);
        pane.into_any_element()
    }

    /// The column (grip, stacked panes) when it has a pane to show; `modal`: a modal of this view is open (a pane
    /// then takes no focus).
    pub(super) fn sidebar(
        &mut self,
        modal: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let shown = self.side_shown(cx);
        // not on screen: drawing a pane would hand it the keys again (`embed_pane` marks it open)
        if shown.is_empty() || !self.visible {
            return None;
        }
        let win = f32::from(window.viewport_size().width);
        let overlay = win < OVERLAY_BELOW;
        let grip = div()
            .id("sa-side-grip")
            .debug_selector(|| "sa-side-grip".to_string())
            .track_focus(&self.grip_focus)
            .flex_none()
            .w(px(t::S2))
            .h_full()
            .cursor_col_resize()
            .hover(|d| d.bg(hsla(t::ACCENT).opacity(0.35)))
            .focus(|d| d.bg(hsla(t::ACCENT).opacity(0.6)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|v, _, window, cx| {
                    v.grip_drag = true;
                    window.focus(&v.grip_focus, cx);
                }),
            );
        let total: f32 = shown.iter().map(|s| self.side.weight[*s as usize]).sum();
        let mut stack = Vec::new();
        for (i, seg) in shown.iter().enumerate() {
            if i > 0 {
                stack.push(self.splitter(shown[i - 1], cx));
            }
            let share = self.side.weight[*seg as usize] / total;
            stack.push(self.side_pane(*seg, share, overlay, modal, window, cx));
        }
        let column = div()
            .id("sa-side")
            .debug_selector(|| "sa-side".to_string())
            .w(px(self.side.width))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .when(overlay, |d| {
                d.rounded(px(t::R_PANEL))
                    .bg(hsla(t::BG))
                    .shadow(kit::raised())
            })
            .children(stack);
        let row = div().h_full().flex().flex_none().child(grip).child(column);
        Some(if overlay {
            div()
                .absolute()
                // under the title row: its buttons open and close the panes
                .top(px(TITLE_ROW_H))
                .right_0()
                .bottom(px(t::S2))
                .pr(px(t::S2))
                .child(row)
                .into_any_element()
        } else {
            row.pb(px(t::S2)).pr(px(t::S2)).into_any_element()
        })
    }

    /// Read-only facts of the front frame that are really known; no model, cost or mode (the window does not report
    /// them for a session), so none is shown.
    fn details(&self, cx: &App) -> AnyElement {
        let row = |k: &'static str, v: String| {
            div()
                .flex()
                .flex_col()
                .gap(px(t::S1))
                .child(kit::text(t::T1, t::W_MEDIUM, t::TEXT).child(k))
                .child(kit::text(t::T3, t::W_REGULAR, t::TEXT_STRONG).child(v))
        };
        let clean = |s: &str| synthesis_harness::sanitize_for_display(s);
        let mut rows = Vec::new();
        match self.frames.active() {
            Frame::Session(id) => {
                if let Some((_, f)) = self.folders.iter().find(|(i, _)| i == id) {
                    rows.push(row("Folder", clean(&f.to_string_lossy())));
                }
                if let Some(i) = self.host.read(cx).info(id, cx) {
                    let status = if i.needs > 0 {
                        "Waiting for you"
                    } else if i.busy {
                        "Running"
                    } else {
                        "Idle"
                    };
                    rows.push(row("Status", status.into()));
                }
            }
            Frame::Outcome(id) => {
                let o = self.outcomes.read(cx);
                if let Some(i) = o.state.items.iter().find(|i| i.row.id == *id) {
                    rows.push(row("Goal", clean(&i.row.goal)));
                    rows.push(row("State", clean(&i.row.state)));
                }
            }
            _ => {}
        }
        let empty = rows.is_empty();
        div()
            .debug_selector(|| "sa-details".to_string())
            .flex()
            .flex_col()
            .gap(px(t::S4))
            .children(rows)
            .children(empty.then(|| {
                kit::text(t::T2, t::W_REGULAR, t::TEXT)
                    .child("No details are available for this yet.")
            }))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s() -> Frame {
        Frame::Session("s1".into())
    }

    #[test]
    fn the_availability_table() {
        let all = |a: Avail| (a.details, a.terminal, a.browser);
        // Files and Diff follow the session frame, WSL included
        assert!(avail(&s(), true).has(Segment::Files) && avail(&s(), true).has(Segment::Diff));
        assert!(!avail(&Frame::Outcome("o".into()), false).has(Segment::Files));
        assert!(!avail(&Frame::Home, false).has(Segment::Diff));
        assert_eq!(Segment::of(ChatTab::Files), Some(Segment::Files));
        assert_eq!(Segment::of(ChatTab::Diff), Some(Segment::Diff));
        assert_eq!(Segment::of(ChatTab::Chat), None);
        assert_eq!(all(avail(&Frame::Home, false)), (false, false, false));
        assert_eq!(all(avail(&s(), false)), (true, true, true));
        // WSL: a shell through wsl.exe, no browser
        assert_eq!(all(avail(&s(), true)), (true, true, false));
        assert_eq!(
            all(avail(&Frame::Outcome("o".into()), false)),
            (true, false, false)
        );
        assert_eq!(
            all(avail(&Frame::Worker("o".into(), "w".into()), false)),
            (true, false, false)
        );
        assert_eq!(all(avail(&Frame::Picker, false)), (false, false, false));
        let g = crate::superagent::frames::GoalKind::Writes;
        assert_eq!(avail(&Frame::NewGoal(g), false), Avail::default());
    }

    #[test]
    fn width_is_clamped_between_280_and_640_or_60_percent() {
        let mut d = Side::default();
        assert_eq!(d.width, 340.);
        assert!(ALL.iter().all(|s| !d.is_open(*s)));
        d.set_width(100., 1600.);
        assert_eq!(d.width, MIN_W);
        d.set_width(900., 1600.);
        assert_eq!(d.width, MAX_W);
        // 60 % of a 1000 px window is 600
        d.set_width(900., 1000.);
        assert_eq!(d.width, 600.);
        // a tiny window never pushes the maximum under the minimum
        d.set_width(900., 300.);
        assert_eq!(d.width, MIN_W);
    }

    #[test]
    fn each_icon_toggles_its_own_pane_and_an_unavailable_one_does_nothing() {
        let a = avail(&s(), false);
        let mut d = Side::default();
        assert!(d.toggle(Segment::Browser, a));
        assert!(d.toggle(Segment::Terminal, a));
        // both open, stacked in the title bar's order whatever the click order was
        assert_eq!(d.shown(a), [Segment::Terminal, Segment::Browser]);
        // the same icon again closes that pane only
        assert!(d.toggle(Segment::Browser, a));
        assert_eq!(d.shown(a), [Segment::Terminal]);
        // not offered: no change
        let out = avail(&Frame::Outcome("o".into()), false);
        let before = d;
        assert!(!d.toggle(Segment::Terminal, out));
        assert_eq!(d, before);
    }

    #[test]
    fn an_unavailable_pane_hides_and_stays_open_for_the_next_frame_that_offers_it() {
        let a = avail(&s(), false);
        let mut d = Side::default();
        for p in [Segment::Terminal, Segment::Browser, Segment::Details] {
            d.toggle(p, a);
        }
        assert_eq!(
            d.shown(avail(&Frame::Outcome("o".into()), false)),
            [Segment::Details]
        );
        assert!(d.shown(avail(&Frame::Home, false)).is_empty());
        // WSL: the browser pane is not offered, the shell stays
        assert_eq!(
            d.shown(avail(&s(), true)),
            [Segment::Terminal, Segment::Details]
        );
        assert_eq!(d.shown(a).len(), 3);
    }

    #[test]
    fn a_splitter_moves_height_between_its_two_panes_down_to_the_minimum() {
        let mut d = Side::default();
        let (a, b) = (Segment::Terminal, Segment::Diff);
        let weights = |d: &Side| (d.weight[a as usize], d.weight[b as usize]);
        d.split(a, b, 300., 300., 400.);
        let (x, y) = weights(&d);
        assert!((x / y - 2.).abs() < 1e-4 && (x + y - 2.).abs() < 1e-4);
        d.split(a, b, 400., 200., 0.);
        let (x, y) = weights(&d);
        assert!((x * 600. / 2. - MIN_H).abs() < 1e-3, "{x} {y}");
        d.split(a, b, 400., 200., 10_000.);
        let (_, y) = weights(&d);
        assert!((y * 600. / 2. - MIN_H).abs() < 1e-3);
        // no room for both minimums: nothing moves
        let before = d;
        d.split(a, b, 150., 150., 200.);
        assert_eq!(d, before);
    }

    /// T15 / spec 5.3 (4): the sidebar module sends nothing to a model, an event, a log, the conductor or the
    /// store, and reads no file. The panes it hosts are the TUI view's; this file only places them.
    #[test]
    fn the_sidebar_source_reads_no_file_and_reaches_no_model_path() {
        let src = include_str!("sidebar.rs");
        let code = src[..src.find("#[cfg(test)]").unwrap()]
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<String>();
        for bad in [
            "std::fs",
            "fs::",
            "File::",
            "read_to_string",
            "Command",
            "Env::",
            "from_process",
            "Redactor",
            "PersonApproved",
            "conductor",
            "Conductor",
            "port::",
            "events",
            "emit(",
            "send(",
            "snapshot(",
            "write_to_clipboard",
            "read_from_clipboard",
        ] {
            assert!(!code.contains(bad), "sidebar.rs must not use `{bad}`");
        }
    }
}
