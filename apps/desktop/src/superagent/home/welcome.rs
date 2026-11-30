//! The welcome page of an empty home (spec `super-agent-s1.md` 5.5.1): a greeting, the usage card (sessions saved
//! on this machine, from `synthesis_view::welcome`, read off the UI thread and kept for [`FRESH`]) and the three
//! ways to start. The composer under it is the conversation slot of the home.
//!
//! Card controls are tab stops: Left and Right change the tab or the range, Up and Down the workspace (Enter opens
//! its list, Esc closes it).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, ClickEvent, Context, Div, ElementId, FocusHandle, InteractiveElement as _,
    IntoElement, KeyDownEvent, ParentElement as _, StatefulInteractiveElement as _, Styled as _,
    Window, deferred, div, prelude::*, px, relative,
};
use synthesis_harness::sanitize_for_display;
use synthesis_view::welcome::{self, Range, Summary, UsageData, compact, grouped};

use super::HomeView;
use crate::superagent::kit;
use crate::superagent::model_picker::backdrop;
use crate::superagent::outcomes::kind_picker::{ROWS, refusal};
use crate::superagent::tokens::{self as t, hsla};

/// A reading of the store is shown this long before it is taken again.
const FRESH: Duration = Duration::from_secs(60);
const TABS: [&str; 2] = ["Overview", "Models"];
const HEAT_CELL: f32 = 14.;
/// Intensity of a day, quiet to busiest: the strong text colour at these alphas (neutral, no hue).
const HEAT: [f32; 5] = [0.05, 0.18, 0.34, 0.56, 0.84];

/// The state of the card; it outlives the page, so coming back keeps the choices and the figures.
pub struct Welcome {
    /// `None` (the sample): there is no store, the card is not shown.
    pub home: Option<PathBuf>,
    /// `Some(None)`: the store could not be read, the card is hidden.
    data: Option<Option<Arc<UsageData>>>,
    read_at: Option<Instant>,
    reading: bool,
    pub(crate) tab: usize,
    pub(crate) range: usize,
    /// The chosen workspace root; `None`: all.
    pub(crate) workspace: Option<String>,
    pub(crate) menu: bool,
    /// Tabs, workspace, range.
    pub(crate) focus: [FocusHandle; 3],
}

impl Welcome {
    pub fn new(cx: &mut Context<HomeView>) -> Self {
        Self {
            home: None,
            data: None,
            read_at: None,
            reading: false,
            tab: 0,
            range: 0,
            workspace: None,
            menu: false,
            focus: std::array::from_fn(|_| cx.focus_handle().tab_stop(true)),
        }
    }

    /// Figures given by the caller (the shot and the tests); `None`: the store could not be read.
    #[cfg(any(test, feature = "shot"))]
    pub fn set_data(&mut self, data: Option<UsageData>) {
        self.data = Some(data.map(Arc::new));
    }

    fn workspace_index(&self, d: &UsageData) -> Option<usize> {
        let w = self.workspace.as_ref()?;
        d.workspaces.iter().position(|r| r == w)
    }
}

/// The folder's name, with its parent when another workspace has the same name.
pub fn workspace_labels(roots: &[String]) -> Vec<String> {
    let parts: Vec<Vec<&str>> = roots
        .iter()
        .map(|r| r.split(['/', '\\']).filter(|p| !p.is_empty()).collect())
        .collect();
    parts
        .iter()
        .zip(roots)
        .map(|(p, root)| {
            let Some(name) = p.last() else {
                return sanitize_for_display(root);
            };
            let twin = parts.iter().filter(|o| o.last() == Some(name)).count() > 1;
            let label = match p.len().checked_sub(2) {
                Some(i) if twin => format!("{}/{name}", p[i]),
                _ => (*name).to_string(),
            };
            sanitize_for_display(&label)
        })
        .collect()
}

/// A stored model name (a provider's text) as the card shows it: cleaned and cut.
pub fn model_label(name: &str) -> String {
    const MAX: usize = 80;
    let s = sanitize_for_display(name);
    match s.char_indices().nth(MAX) {
        Some((i, _)) => format!("{}\u{2026}", &s[..i]),
        None => s,
    }
}

fn percent(f: f64) -> String {
    format!("{:.1}%", f * 100.)
}

fn plural(n: u64, one: &str, many: &str) -> String {
    format!("{} {}", grouped(n), if n == 1 { one } else { many })
}

fn tip(text: String) -> impl Fn(&mut Window, &mut gpui::App) -> gpui::AnyView {
    move |_, cx| cx.new(|_| crate::ui::Tip(text.clone())).into()
}

/// `full` is the tooltip when `value` is a shortened form.
fn tile(
    id: &'static str,
    label: &'static str,
    value: String,
    sub: Option<String>,
    full: Option<String>,
) -> Div {
    div().flex_1().flex_basis(px(0.)).min_w(px(0.)).child(
        div()
            .debug_selector(move || id.to_string())
            .h(px(76.))
            .flex()
            .flex_col()
            .px(px(t::S3))
            .py(px(t::S2))
            .rounded(px(t::R_CONTROL))
            .bg(t::alpha(t::TEXT_STRONG, 0.035))
            .border_1()
            .border_color(t::stroke())
            .child(kit::text(t::T1, t::W_MEDIUM, t::TEXT).child(label))
            .child(
                div()
                    .id(id)
                    .min_w(px(0.))
                    .tooltip(tip(full.unwrap_or_else(|| value.clone())))
                    .child(
                        kit::text(t::T4, t::W_SEMIBOLD, t::TEXT_STRONG)
                            .truncate()
                            .child(value),
                    ),
            )
            .children(sub.map(|s| kit::text(t::T1, t::W_REGULAR, t::TEXT).truncate().child(s))),
    )
}

impl HomeView {
    /// Reads the store again when the figures are old. Nothing runs until the page is drawn.
    fn read_usage(&mut self, cx: &mut Context<Self>) {
        let w = &mut self.welcome;
        if w.reading || w.read_at.is_some_and(|at| at.elapsed() < FRESH) {
            return;
        }
        let Some(home) = w.home.clone() else { return };
        w.reading = true;
        let job = cx.background_spawn(async move {
            // in WSL mode the sessions live in the distro: this machine's store is not opened, no card
            if crate::wsl::enabled(&home).unwrap_or(true) {
                return None;
            }
            welcome::load(&home, crate::live::local_offset_min()).ok()
        });
        cx.spawn(async move |this, cx| {
            let data = job.await;
            this.update(cx, |v, cx| {
                v.welcome.reading = false;
                v.welcome.read_at = Some(Instant::now());
                v.welcome.data = Some(data.map(Arc::new));
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// A key on card control `which` (0 tabs, 1 workspace, 2 range).
    pub(crate) fn card_control_key(
        &mut self,
        which: usize,
        key: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let step = |at: usize, n: usize, down: bool| {
            if down {
                (at + 1).min(n - 1)
            } else {
                at.saturating_sub(1)
            }
        };
        let w = &mut self.welcome;
        match (which, key) {
            (0, "left" | "right") => w.tab = step(w.tab, TABS.len(), key == "right"),
            (2, "left" | "right") => {
                w.range = step(w.range, Range::EVERY.len(), key == "right");
            }
            (1, "enter" | "space") => w.menu = !w.menu,
            (1, "escape") if w.menu => w.menu = false,
            (1, "up" | "down") => {
                let Some(Some(d)) = &w.data else { return false };
                // 0 is "All workspaces"
                let at = w.workspace_index(d).map_or(0, |i| i + 1);
                let to = step(at, d.workspaces.len() + 1, key == "down");
                w.workspace = to.checked_sub(1).map(|i| d.workspaces[i].clone());
            }
            _ => return false,
        }
        cx.notify();
        true
    }

    /// A tab stop around a card control, with the ring while it holds the keys.
    fn control(
        &self,
        which: usize,
        child: impl IntoElement,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let focus = &self.welcome.focus[which];
        div().child(
            div()
                .id(("sa-usage-control", which))
                .debug_selector(move || format!("sa-usage-control-{which}"))
                .track_focus(focus)
                .rounded(px(t::R_PANEL))
                .border_1()
                .border_color(if focus.is_focused(window) {
                    hsla(t::ACCENT)
                } else {
                    gpui::Hsla::transparent_black()
                })
                .on_key_down(cx.listener(move |v, ev: &KeyDownEvent, _, cx| {
                    if v.card_control_key(which, ev.keystroke.key.as_str(), cx) {
                        cx.stop_propagation();
                    }
                }))
                .child(child),
        )
    }

    fn workspace_filter(
        &self,
        d: &UsageData,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let labels = workspace_labels(&d.workspaces);
        let at = self.welcome.workspace_index(d);
        let name = at.map_or_else(|| "All workspaces".to_string(), |i| labels[i].clone());
        let button = kit::text(t::T2, t::W_MEDIUM, t::TEXT_STRONG)
            .id("sa-usage-workspace")
            .debug_selector(|| "sa-usage-workspace".to_string())
            .flex()
            .items_center()
            .gap(px(t::S2))
            .h(px(36.))
            .px(px(t::S3))
            .rounded(px(t::R_PANEL))
            .border_1()
            .border_color(t::stroke())
            .cursor_pointer()
            .hover(|d| d.bg(t::hover()))
            .on_click(cx.listener(|v, _, _, cx| {
                v.welcome.menu = !v.welcome.menu;
                cx.notify();
            }))
            .child(div().max_w(px(180.)).truncate().child(name))
            .child(crate::widgets::chrome::icon(
                "chevron-down",
                12.,
                hsla(t::TEXT),
            ));
        let menu = self.welcome.menu.then(|| {
            let rows = std::iter::once("All workspaces".to_string())
                .chain(labels)
                .enumerate()
                .map(|(i, label)| {
                    let on = at.map_or(0, |a| a + 1) == i;
                    let root = i.checked_sub(1).map(|i| d.workspaces[i].clone());
                    let path = root.as_deref().map(sanitize_for_display);
                    kit::text(t::T2, t::W_REGULAR, t::TEXT_STRONG)
                        .id(("sa-usage-ws", i))
                        .debug_selector(move || format!("sa-usage-ws-{i}"))
                        .flex_none()
                        .px(px(t::S3))
                        .py(px(t::S1 + 2.))
                        .rounded(px(t::R_CONTROL))
                        .cursor_pointer()
                        .when(on, |d| d.bg(t::hover()))
                        .hover(|d| d.bg(t::hover()))
                        .when_some(path, |d, p| d.tooltip(tip(p)))
                        .on_click(cx.listener(move |v, _: &ClickEvent, _, cx| {
                            v.welcome.workspace = root.clone();
                            v.welcome.menu = false;
                            cx.notify();
                        }))
                        .child(div().truncate().child(label))
                });
            deferred(
                div()
                    .id("sa-usage-ws-menu")
                    .absolute()
                    .top(px(40.))
                    .left_0()
                    .w(px(240.))
                    .max_h(px(280.))
                    .overflow_y_scroll()
                    .occlude()
                    .flex()
                    .flex_col()
                    .p(px(t::S1))
                    .rounded(px(t::R_PANEL))
                    .bg(hsla(t::ELEVATED))
                    .border_1()
                    .border_color(hsla(t::BORDER))
                    .shadow_lg()
                    .children(rows),
            )
            .with_priority(2)
        });
        let me = cx.entity().downgrade();
        let backdrop = self.welcome.menu.then(|| {
            backdrop(
                window.viewport_size(),
                std::rc::Rc::new(move |_: &mut Window, cx: &mut gpui::App| {
                    me.update(cx, |v, cx| {
                        v.welcome.menu = false;
                        cx.notify();
                    })
                    .ok();
                }),
            )
        });
        div()
            .relative()
            .child(button)
            .children(backdrop)
            .children(menu)
            .into_any_element()
    }

    fn overview(&self, d: &UsageData, s: &Summary, today: i64) -> AnyElement {
        let tokens = s.total.tokens();
        let share = (tokens > 0).then(|| {
            let sub = (s.total.sub_tokens as f64 / tokens as f64 * 100.).round();
            // a small share is never rounded away to nothing
            let sub = if s.total.sub_tokens > 0 {
                sub.max(1.)
            } else {
                0.
            };
            format!("main {:.0}% \u{b7} sub-agents {sub:.0}%", 100. - sub)
        });
        let mut all = vec![
            tile(
                "sa-usage-sessions",
                "Sessions",
                grouped(s.sessions),
                None,
                None,
            ),
            tile(
                "sa-usage-messages",
                "Messages",
                grouped(s.total.messages()),
                None,
                None,
            ),
            tile(
                "sa-usage-tokens",
                "Total tokens",
                compact(tokens),
                share.clone(),
                // the exact count, and the shares when the tile is too narrow for them
                Some(format!(
                    "{} tokens{}",
                    grouped(tokens),
                    share.map_or(String::new(), |s| format!(": {s}"))
                )),
            ),
            tile(
                "sa-usage-days",
                "Active days",
                grouped(s.active_days),
                None,
                None,
            ),
        ];
        // no tile when no provider ever reported cache use: 0% would be a claim
        all.extend(s.total.cache_hit().map(|h| {
            tile(
                "sa-usage-cache",
                "Cache hit rate",
                percent(h),
                Some("of prompt tokens".into()),
                None,
            )
        }));
        all.extend(s.favourite.as_deref().map(|m| {
            // the tile shows the model's own name, the tooltip adds the provider
            let full = model_label(m);
            let name = full.split_once('/').map_or(full.as_str(), |(_, n)| n);
            tile(
                "sa-usage-favourite",
                "Favourite model",
                name.to_string(),
                Some("most replies".into()),
                Some(full.clone()),
            )
        }));
        // rows of three (a row with an omitted tile shares its width among the others)
        let mut tiles = div().flex().flex_col().gap(px(t::S2));
        let mut all = all.into_iter().peekable();
        while all.peek().is_some() {
            tiles = tiles.child(div().flex().gap(px(t::S2)).children(all.by_ref().take(3)));
        }
        let days = d.heatmap(self.welcome.workspace_index(d), today);
        let columns = days.chunks(7).enumerate().map(|(w, week)| {
            div()
                .flex_1()
                .flex()
                .flex_col()
                .gap(px(3.))
                .children(week.iter().enumerate().map(|(i, c)| {
                    let label = format!(
                        "{}: {}",
                        welcome::date_label(c.day),
                        plural(c.messages, "message", "messages")
                    );
                    div()
                        .id(ElementId::from(("sa-heat", w * 7 + i)))
                        .debug_selector(move || format!("sa-heat-{}", w * 7 + i))
                        .h(px(HEAT_CELL))
                        .rounded(px(3.))
                        .bg(t::alpha(t::TEXT_STRONG, HEAT[usize::from(c.level.min(4))]))
                        .tooltip(tip(label))
                }))
        });
        div()
            .flex()
            .flex_col()
            .gap(px(t::S4))
            .child(tiles)
            .child(
                div()
                    .debug_selector(|| "sa-usage-heatmap".to_string())
                    .flex()
                    .items_start()
                    .gap(px(3.))
                    .children(columns),
            )
            .into_any_element()
    }

    fn models(&self, s: &Summary) -> AnyElement {
        if s.models.is_empty() {
            return kit::text(t::T2, t::W_REGULAR, t::TEXT)
                .debug_selector(|| "sa-usage-no-models".to_string())
                .py(px(t::S4))
                .child("No model replies in this range.")
                .into_any_element();
        }
        let rows = s.models.iter().enumerate().map(|(i, m)| {
            let name = model_label(&m.name);
            let mut facts = vec![
                plural(m.c.replies, "reply", "replies"),
                format!("{} tokens", compact(m.c.tokens())),
            ];
            facts.extend(m.c.cache_hit().map(|h| format!("cache hit {}", percent(h))));
            div()
                .debug_selector(move || format!("sa-usage-model-{i}"))
                .flex_none()
                .flex()
                .flex_col()
                .gap(px(t::S1))
                .child(
                    div()
                        .flex()
                        .justify_between()
                        .gap(px(t::S3))
                        .child(
                            kit::text(t::T2, t::W_MEDIUM, t::TEXT_STRONG)
                                .min_w(px(0.))
                                .truncate()
                                .child(name),
                        )
                        .child(
                            kit::text(t::T2, t::W_REGULAR, t::TEXT_STRONG)
                                .flex_none()
                                .child(percent(m.share)),
                        ),
                )
                .child(
                    div()
                        .h(px(4.))
                        .rounded(px(t::R_PILL))
                        .bg(t::alpha(t::TEXT_STRONG, HEAT[0]))
                        .child(
                            div()
                                .h_full()
                                .w(relative((m.share as f32).clamp(0., 1.)))
                                .rounded(px(t::R_PILL))
                                .bg(t::alpha(t::TEXT_STRONG, HEAT[3])),
                        ),
                )
                .child(kit::text(t::T1, t::W_REGULAR, t::TEXT).child(facts.join(" \u{b7} ")))
        });
        div()
            .id("sa-usage-models")
            .debug_selector(|| "sa-usage-models".to_string())
            .flex()
            .flex_col()
            .gap(px(t::S4))
            // as tall as the Overview, so switching tabs does not move the page
            .h(px(283.))
            .overflow_y_scroll()
            .children(rows)
            .into_any_element()
    }

    /// `None`: no store here, or it cannot be read.
    fn usage_card(&self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let w = &self.welcome;
        let shell = || {
            div()
                .debug_selector(|| "sa-usage".to_string())
                .flex()
                .flex_col()
                .gap(px(t::S4))
                .p(px(t::S4))
                .rounded(px(t::R_FLOAT))
                .bg(hsla(t::SURFACE))
                .border_1()
                .border_color(t::stroke())
        };
        let d = match &w.data {
            None if w.home.is_none() => return None,
            None => {
                return Some(
                    shell()
                        .h(px(420.))
                        .justify_center()
                        .items_center()
                        .child(
                            kit::text(t::T2, t::W_REGULAR, t::TEXT)
                                .debug_selector(|| "sa-usage-loading".to_string())
                                .child("Reading your usage..."),
                        )
                        .into_any_element(),
                );
            }
            Some(None) => return None,
            Some(Some(d)) => d.clone(),
        };
        if d.is_empty() {
            return Some(
                shell()
                    .gap(px(t::S1))
                    .py(px(t::S5))
                    .items_center()
                    .child(
                        kit::text(t::T3, t::W_MEDIUM, t::TEXT_STRONG)
                            .debug_selector(|| "sa-usage-empty".to_string())
                            .child("No usage yet"),
                    )
                    .child(
                        kit::text(t::T2, t::W_REGULAR, t::TEXT)
                            .whitespace_normal()
                            .child("Figures appear here after your first session on this machine."),
                    )
                    .into_any_element(),
            );
        }
        let today = d.today(self.now(cx));
        let s = d.summary(w.workspace_index(&d), Range::EVERY[w.range], today);
        let me = cx.entity().downgrade();
        let tabs = kit::segmented(
            "sa-usage-tabs",
            &TABS,
            w.tab,
            Some(std::rc::Rc::new(move |i, _, cx| {
                me.update(cx, |v, cx| {
                    v.welcome.tab = i;
                    cx.notify();
                })
                .ok();
            })),
        );
        let me = cx.entity().downgrade();
        let labels = Range::EVERY.map(Range::label);
        let range = kit::segmented(
            "sa-usage-range",
            &labels,
            w.range,
            Some(std::rc::Rc::new(move |i, _, cx| {
                me.update(cx, |v, cx| {
                    v.welcome.range = i;
                    cx.notify();
                })
                .ok();
            })),
        );
        let filter = self.workspace_filter(&d, window, cx);
        let bar = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(t::S2))
            .child(self.control(0, tabs, window, cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(t::S2))
                    .child(self.control(1, filter, window, cx))
                    .child(self.control(2, range, window, cx)),
            );
        let body = if w.tab == 0 {
            self.overview(&d, &s, today)
        } else {
            self.models(&s)
        };
        let foot = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(t::S2))
            .child(
                kit::text(t::T1, t::W_REGULAR, t::TEXT)
                    .debug_selector(|| "sa-usage-foot".to_string())
                    .child("Counts sessions saved on this machine"),
            )
            .children((w.tab == 0).then(|| {
                div()
                    .flex()
                    .items_center()
                    .gap(px(3.))
                    .child(
                        kit::text(t::T1, t::W_REGULAR, t::TEXT)
                            .pr(px(t::S1))
                            .child(format!("Messages per day, {} weeks", welcome::HEAT_WEEKS)),
                    )
                    .children(HEAT.map(|a| {
                        div()
                            .size(px(10.))
                            .rounded(px(2.))
                            .bg(t::alpha(t::TEXT_STRONG, a))
                    }))
            }));
        Some(
            shell()
                .child(bar)
                .child(body)
                .child(foot)
                .into_any_element(),
        )
    }

    /// The three ways to start, side by side: 1, 2, 3 or a click.
    fn kinds(&self, cx: &mut Context<Self>) -> Div {
        let st = &self.outcomes.read(cx).state;
        let rows: Vec<_> = ROWS
            .iter()
            .enumerate()
            .map(|(i, k)| {
                let off = refusal(*k, &st.screen, st.read_only_goal);
                let mut r = div()
                    .id(("home-kind", i))
                    .debug_selector(move || format!("home-kind-{i}"))
                    .flex_1()
                    .flex_basis(px(0.))
                    .min_w(px(160.))
                    .flex()
                    .flex_col()
                    .gap(px(t::S1))
                    .p(px(t::S3))
                    .rounded(px(t::R_PANEL))
                    .border_1()
                    .border_color(t::stroke())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(t::S2))
                            .child(
                                kit::text(
                                    t::T2,
                                    t::W_MEDIUM,
                                    if off.is_some() {
                                        t::TEXT
                                    } else {
                                        t::TEXT_STRONG
                                    },
                                )
                                .min_w(px(0.))
                                .truncate()
                                .child(k.label()),
                            )
                            .child(kit::keycap("home-kind-key", (i + 1).to_string())),
                    )
                    .child(
                        kit::text(t::T1, t::W_REGULAR, t::TEXT)
                            .whitespace_normal()
                            .child(off.unwrap_or(k.blurb())),
                    );
                if off.is_none() {
                    r = r
                        .cursor_pointer()
                        .hover(|d| d.bg(t::hover()))
                        .on_click(cx.listener(move |v, _, _, cx| v.kind(i, cx)));
                }
                r
            })
            .collect();
        div().flex().flex_wrap().gap(px(t::S2)).children(rows)
    }

    pub(super) fn welcome_page(&mut self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        self.read_usage(cx);
        div()
            .debug_selector(|| "home-empty".to_string())
            .w_full()
            .flex()
            .flex_col()
            .gap(px(t::S4))
            .child(
                kit::text(t::T5, t::W_SEMIBOLD, t::TEXT_STRONG)
                    .debug_selector(|| "home-greeting".to_string())
                    .child("What next?"),
            )
            .children(self.usage_card(window, cx))
            .child(self.kinds(cx))
            .into_any_element()
    }
}
