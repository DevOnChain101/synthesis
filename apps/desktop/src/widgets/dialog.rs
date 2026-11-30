//! The modal dialogs shared by the TUI view and the Super Agent view: permission asks (`permission` and
//! `outside_read`), the plan, the questions (with the free-text "Other" answer) and the pickers. The text
//! is what the harness sent, shown the way the CLI shows it: the reason first, then every line of the
//! tool input. What a card says and what a click does is decided here; how it looks is the caller's [`Skin`].

use gpui::{
    AnyElement, FontWeight, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    ScrollHandle, StatefulInteractiveElement as _, Styled as _, div, prelude::*, px,
};

use synthesis_view::toolview::Tone;

use super::chrome::OnClick;
use crate::live::{DialogKind, Live, PickerKind, toned_input_lines};
use crate::rewind::GROUP_LINES;

/// Lines of the tool input a permission dialog lists before the count of the rest (shown prominently).
const INPUT_LINES: usize = 200;

/// A mouse press on the panel.
pub type OnMouseDown =
    Box<dyn Fn(&gpui::MouseDownEvent, &mut gpui::Window, &mut gpui::App) + 'static>;

/// The look of a card: colours, sizes and the markdown of a plan.
pub struct Skin {
    pub card: Hsla,
    pub border: Hsla,
    pub radius: f32,
    pub pad: f32,
    pub gap: f32,
    pub margin: (f32, f32),
    pub title_size: f32,
    pub title_weight: FontWeight,
    pub text: Hsla,
    pub strong: Hsla,
    pub dim: Hsla,
    pub warn: Hsla,
    pub error: Hsla,
    /// Put before a warning or an error line that has no glyph of its own (may be empty).
    pub warn_mark: &'static str,
    pub error_mark: &'static str,
    /// One line of a tool input: its part in a change, whether it is a shell command, the text, the text colour.
    pub input_line: fn(Tone, bool, &str, Hsla) -> AnyElement,
    pub ok: Hsla,
    /// Links, the Trust text, the typing field and the word field.
    pub accent: Hsla,
    /// The text boxes inside the card.
    pub box_bg: Hsla,
    pub box_border: Hsla,
    pub box_radius: f32,
    /// The highlighted (and hovered) option.
    pub sel_bg: Hsla,
    pub sel_border: Hsla,
    pub row_radius: f32,
    /// One text line: the Trust text box is cut at a multiple of it, never inside a line.
    pub line: f32,
    pub plan: fn(String) -> AnyElement,
}

/// Whether a scroll box (as last drawn) has more below its visible part.
fn more_below(h: &ScrollHandle) -> bool {
    f32::from(h.max_offset().y) + f32::from(h.offset().y) > 1.
}

/// The line under a scroll box that has more below, so a cut text is never taken for the whole of it.
fn scroll_cue(h: &ScrollHandle, what: &str, warn: Hsla) -> Option<AnyElement> {
    more_below(h).then(|| {
        div()
            .text_color(warn)
            .child(format!("\u{2193} more {what}: scroll"))
            .into_any_element()
    })
}

/// Height of the front part of a scroll box's children (rows) that fits `budget` whole: the lowest row edge not
/// below it, at least the first row. `budget` itself while the rows are not measured yet (the first frame).
fn whole_rows(h: &ScrollHandle, budget: f32) -> f32 {
    let top = f32::from(h.bounds().origin.y) - f32::from(h.offset().y);
    let edges: Vec<f32> = (0..)
        .map_while(|i| h.bounds_for_item(i))
        .map(|b| f32::from(b.bottom()) - top)
        .collect();
    let first = edges.first().copied().unwrap_or(budget);
    edges
        .into_iter()
        .filter(|e| *e <= budget + 0.5)
        .fold(first, f32::max)
}

/// The front dialog as a panel for the chat column, docked above the prompt, or `None`. `click(i)` is the
/// handler of option `i`; the scroll handles are (`scroll`, `body_scroll`): `scroll` keeps the option list's position (the pickers scroll to the selected row);
/// `body_scroll` is the one text box above the options (input, plan, memory, trust, rewind, clean);
/// `win_h` sizes the Trust
/// dialog's two boxes, which are cut between lines and rows, never inside one.
pub fn dock(
    live: &Live,
    (scroll, body_scroll): (&ScrollHandle, &ScrollHandle),
    click: &dyn Fn(usize) -> OnClick,
    toggle: &dyn Fn(usize) -> OnClick,
    k: &Skin,
    (max_input_h, win_h): (f32, f32),
    (engage, enter_ready): (OnMouseDown, bool),
) -> Option<AnyElement> {
    let d = live.dialogs.first()?;
    let queued = live.dialogs.len() - 1;
    let mut card = div()
        .debug_selector(|| "dialog".to_string())
        .id("dialog")
        // short window: the text boxes and the option list give way and scroll, and the card itself scrolls as the
        // last resort, so the prompt below stays on screen (a card that cannot shrink pushed it out)
        .min_h(px(0.))
        .overflow_y_scroll()
        .mx(px(k.margin.0))
        .mb(px(k.margin.1))
        .flex()
        .flex_col()
        .gap(px(k.gap))
        .p(px(k.pad))
        .bg(k.card)
        .border_1()
        .border_color(k.border)
        .rounded(px(k.radius))
        .child(
            div()
                .text_size(px(k.title_size))
                .font_weight(k.title_weight)
                .text_color(k.strong)
                .child(d.title()),
        );
    match &d.kind {
        DialogKind::Approval(a) => {
            if !a.reason.is_empty() {
                let reason = format!("{}{}", k.warn_mark, a.reason);
                card = card.child(div().text_color(k.warn).child(reason));
            }
            if let Some(id) = &a.agent_id {
                card = card.child(
                    div()
                        .text_color(k.dim)
                        .child(format!("asked by agent {id}")),
                );
            }
            let all = toned_input_lines(&a.tool, &a.input, usize::MAX);
            let hidden = all.len().saturating_sub(INPUT_LINES);
            let lines: Vec<_> = all.into_iter().take(INPUT_LINES).collect();
            // what the box can show at once: when the input is longer (or wraps), say so
            let scrolls = lines.len() as f32 * 19. > max_input_h
                || lines.iter().any(|(_, l)| l.chars().count() > 100);
            card = card.child(
                div()
                    .id("dialog-input")
                    .max_h(px(max_input_h))
                    .overflow_y_scroll()
                    .track_scroll(body_scroll)
                    .p(px(8.))
                    .rounded(px(k.box_radius))
                    .border_1()
                    .border_color(k.box_border)
                    .bg(k.box_bg)
                    .children(lines.into_iter().map(|(tone, l)| {
                        let l = if l.is_empty() { " " } else { &l };
                        (k.input_line)(tone, a.tool == "Bash", l, k.text)
                    })),
            );
            if scrolls || more_below(body_scroll) {
                card = card.child(div().text_color(k.warn).child(
                    "\u{2195} more than fits: scroll the box to read all of it before answering",
                ));
            }
            if hidden > 0 {
                card = card.child(div().text_color(k.error).child(format!(
                    "{}\u{2026} {hidden} more line{} NOT shown here: this is not the whole input",
                    k.error_mark,
                    if hidden == 1 { "" } else { "s" }
                )));
            }
        }
        DialogKind::Plan { plan, .. } => {
            card = card.child(
                div()
                    .id("dialog-plan")
                    .max_h(px(200.))
                    .overflow_y_scroll()
                    .track_scroll(body_scroll)
                    .text_color(k.text)
                    .child((k.plan)(plan.clone())),
            );
            card = card.children(scroll_cue(body_scroll, "of the plan", k.warn));
        }
        DialogKind::Question { questions, cur, .. } => {
            let q = &questions[*cur];
            card = card
                .child(div().text_color(k.dim).child(format!(
                    "question {} of {}{}",
                    cur + 1,
                    questions.len(),
                    q.header.as_deref().map_or(String::new(), |h| format!(" \u{b7} {h}"))
                )))
                .child(div().text_color(k.strong).child(q.question.clone()));
        }
        // a memory confirmation: the whole text it is about, in a scroll box like the approval's input
        DialogKind::Picker {
            kind: PickerKind::MemConfirm | PickerKind::CloseWorkspace,
            headers,
            ..
        } => {
            let lines: Vec<String> = headers
                .first()
                .map(|(_, h)| h.lines().map(String::from).collect())
                .unwrap_or_default();
            let scrolls = lines.len() as f32 * 19. > max_input_h
                || lines.iter().any(|l| l.chars().count() > 100);
            card = card.child(
                div()
                    .id("dialog-memory")
                    .max_h(px(max_input_h))
                    .overflow_y_scroll()
                    .track_scroll(body_scroll)
                    .p(px(8.))
                    .rounded(px(k.box_radius))
                    .border_1()
                    .border_color(k.box_border)
                    .bg(k.box_bg)
                    .children(lines.into_iter().map(|l| {
                        div()
                            .text_color(k.text)
                            .child(super::syntax::code(if l.is_empty() { " " } else { &l }, []))
                    })),
            );
            if scrolls || more_below(body_scroll) {
                card = card.child(
                    div()
                        .text_color(k.warn)
                        .child("\u{2195} scroll the box to read all of it before answering"),
                );
            }
        }
        DialogKind::Picker { .. } => {}
        DialogKind::Rewind(r) => {
            let warning = format!("{}{}", k.warn_mark, r.preview.warning());
            card = card.child(div().text_color(k.warn).child(warning));
            let groups = r.preview.groups();
            card = card.child(
                div()
                    .id("dialog-rewind")
                    .max_h(px(max_input_h))
                    .overflow_y_scroll()
                    .track_scroll(body_scroll)
                    .p(px(8.))
                    .rounded(px(k.box_radius))
                    .border_1()
                    .border_color(k.box_border)
                    .bg(k.box_bg)
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .children(groups.into_iter().enumerate().map(|(g, grp)| {
                        let open = r.expanded.contains(&g);
                        let total = grp.rows.len();
                        let cut = !open && total > GROUP_LINES;
                        let (col, mark) = if grp.title.starts_with("Will be deleted") {
                            (k.error, k.error_mark)
                        } else if grp.title.starts_with("Left alone") {
                            (k.dim, "")
                        } else {
                            (k.warn, k.warn_mark)
                        };
                        div()
                            .flex()
                            .flex_col()
                            .child(div().text_color(col).child(format!("{mark}{}", grp.title)))
                            .children(
                                grp.rows
                                    .into_iter()
                                    .take(if cut { GROUP_LINES } else { usize::MAX })
                                    .map(|l| div().text_color(k.text).child(l)),
                            )
                            .when(total > GROUP_LINES, |d| {
                                d.child(
                                    div()
                                        .id(("rewind-more", g))
                                        .cursor_pointer()
                                        .text_color(k.accent)
                                        .child(if cut {
                                            format!("Show {} more", total - GROUP_LINES)
                                        } else {
                                            "Show less".to_string()
                                        })
                                        .on_click(toggle(g)),
                                )
                            })
                    })),
            );
            card = card.children(scroll_cue(body_scroll, "lines", k.warn));
        }
        DialogKind::Clean(c) => {
            let lines = c.lines();
            card = card.child(
                div()
                    .id("dialog-clean")
                    .max_h(px(max_input_h))
                    .overflow_y_scroll()
                    .track_scroll(body_scroll)
                    .p(px(8.))
                    .rounded(px(k.box_radius))
                    .border_1()
                    .border_color(k.box_border)
                    .bg(k.box_bg)
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .children(lines.into_iter().enumerate().map(|(i, l)| {
                        let (col, mark) = match i {
                            1 => (k.error, k.error_mark),
                            3 => (k.dim, ""),
                            _ => (k.text, ""),
                        };
                        div().text_color(col).child(format!("{mark}{l}"))
                    })),
            );
            card = card.children(scroll_cue(body_scroll, "lines", k.warn));
            if c.needs_word() {
                let ok = c.word_ok();
                card = card.child(
                    div()
                        .id("clean-word")
                        .flex()
                        .gap(px(8.))
                        .p(px(8.))
                        .rounded(px(k.box_radius))
                        .border_1()
                        .border_color(if ok { k.error } else { k.accent })
                        .bg(k.box_bg)
                        .child(div().text_color(k.dim).child(if d.answerable() {
                            "Type delete (or clean) to enable the delete row:"
                        } else {
                            "Press Tab or click here first, then type delete (or clean):"
                        }))
                        .child(
                            div()
                                .text_color(k.strong)
                                .child(format!("{}\u{258F}", c.typed)),
                        ),
                );
            }
        }
    }
    let typing = match &d.kind {
        DialogKind::Question { typing, .. } => typing.clone(),
        _ => None,
    };
    if let Some(t) = &typing {
        card = card.child(
            div()
                .flex()
                .gap(px(8.))
                .p(px(8.))
                .rounded(px(k.box_radius))
                .border_1()
                .border_color(k.accent)
                .bg(k.box_bg)
                .child(div().text_color(k.dim).child("Other:"))
                .child(div().text_color(k.strong).child(format!("{t}\u{258F}"))),
        );
    }
    let mut list_cap = None;
    let headers: &[(usize, String)] = match &d.kind {
        DialogKind::Picker {
            kind: PickerKind::MemConfirm | PickerKind::CloseWorkspace,
            ..
        } => &[],
        // the Trust paragraphs wrap in a capped scroll box of their own, so the options below stay fully visible
        DialogKind::Picker {
            kind: PickerKind::Trust,
            headers,
            ..
        } => {
            // what the card leaves its two boxes: the chat column keeps about 310px of the window, the card's own
            // padding, title, hint and gaps ~155px; the text gets the larger half, at least three lines
            let room = (win_h - 310. - 155.).max(3. * k.line + 63.);
            let text_cap = ((room * 0.55 / k.line).floor() * k.line).max(3. * k.line);
            let shown = f32::from(body_scroll.bounds().size.height);
            let used = if shown > 0. {
                shown.min(text_cap)
            } else {
                text_cap
            };
            list_cap = Some(whole_rows(scroll, (room - used).max(0.)));
            card = card.child(
                div()
                    .id("dialog-trust")
                    .debug_selector(|| "dialog-trust".to_string())
                    .max_h(px(text_cap))
                    .overflow_y_scroll()
                    .track_scroll(body_scroll)
                    .flex()
                    .flex_col()
                    .gap(px(k.line))
                    .line_height(px(k.line))
                    .text_color(k.accent)
                    .children(headers.iter().map(|(_, h)| div().child(h.clone()))),
            );
            card = card.children(scroll_cue(body_scroll, "text", k.warn));
            &[]
        }
        DialogKind::Picker { headers, .. } => headers,
        _ => &[],
    };
    let trust = matches!(
        d.kind,
        DialogKind::Picker {
            kind: PickerKind::Trust,
            ..
        }
    );
    let mut list: Vec<AnyElement> = vec![];
    let now = crate::live::now_ms();
    for (i, (key, label)) in d.options.iter().enumerate() {
        for (_, h) in headers.iter().filter(|(at, _)| *at == i) {
            list.push(
                div()
                    .px(px(10.))
                    .pt(px(8.))
                    .flex()
                    .gap(px(8.))
                    .text_color(k.accent)
                    .child(match h.split_once('\u{1f}') {
                        // a label and the id after it, painted apart so a name cannot pass for the id
                        Some((name, id)) => div()
                            .flex()
                            .gap(px(8.))
                            .child(name.to_string())
                            .child(div().text_color(k.dim).child(id.to_string()))
                            .into_any_element(),
                        None => div().child(h.clone()).into_any_element(),
                    })
                    .into_any_element(),
            );
        }
        let on = i == d.sel;
        list.push(
            div()
                .id(("dialog-opt", i))
                .flex()
                .gap(px(10.))
                .px(px(10.))
                .py(px(5.))
                .rounded(px(k.row_radius))
                .cursor_pointer()
                .border_1()
                .border_color(if on {
                    k.sel_border
                } else {
                    gpui::transparent_black()
                })
                .when(on, |d| d.bg(k.sel_bg))
                .hover(|d| d.bg(k.sel_bg))
                .child(
                    div()
                        .w(px(18.))
                        .flex_none()
                        .text_color(k.dim)
                        .child(if i < 9 {
                            format!("{}.", i + 1)
                        } else {
                            String::new()
                        }),
                )
                .children(send_dot(live, d, key, now, k))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .text_color(if on { k.strong } else { k.text })
                        .child(label.clone()),
                )
                .on_click(click(i))
                .into_any_element(),
        );
    }
    card = card.child(
        div()
            .id("dialog-list")
            .debug_selector(|| "dialog-list".to_string())
            .flex()
            .flex_col()
            .when_some(list_cap, |d2, h| d2.max_h(px(h)))
            .when(!trust, |d2| {
                d2.max_h(px(
                    if matches!(
                        d.kind,
                        DialogKind::Picker {
                            kind: PickerKind::Clean,
                            ..
                        }
                    ) {
                        300.
                    } else {
                        180.
                    },
                ))
            })
            .overflow_y_scroll()
            .track_scroll(scroll)
            .children(list),
    );
    card = card.children(scroll_cue(scroll, "options", k.warn));
    let verb = match (&d.kind, typing.is_some()) {
        (_, true) => "Enter keeps the text \u{b7} Esc drops it",
        (
            DialogKind::Picker {
                kind: PickerKind::Model,
                ..
            },
            _,
        ) if d.answerable() && live.held_prompt.is_some() => {
            "Enter sends your prompt to the chosen model \u{b7} Esc returns it unsent"
        }
        (DialogKind::Picker { .. }, _) if d.answerable() => "Enter selects \u{b7} Esc closes",
        // a dialog nobody has touched ignores Enter and digits: they were probably meant for the prompt
        _ if !d.answerable() => match d.armed_footer().filter(|_| enter_ready) {
            Some(t) => t,
            None => locked_hint(enter_ready),
        },
        _ => "Enter confirms \u{b7} Esc rejects",
    };
    card = card.child(div().text_color(k.dim).child(format!(
        "{}{verb}{}",
        if d.answerable() && d.digits_pick() {
            "\u{2191}\u{2193} or 1-9 choose \u{b7} "
        } else if d.answerable() {
            "\u{2191}\u{2193} choose \u{b7} type to filter \u{b7} "
        } else {
            ""
        },
        if queued > 0 {
            format!(" \u{b7} {queued} more waiting")
        } else {
            String::new()
        }
    )));
    // any press on the panel engages it: from then on Enter and digits answer
    Some(
        card.on_mouse_down(gpui::MouseButton::Left, engage)
            .into_any_element(),
    )
}

/// The footer of a request nobody has touched: Enter answers it once armed (empty prompt, first frame drawn,
/// arming delay over), else it waits for an arrow, Tab or a click.
pub(crate) fn locked_hint(enter_ready: bool) -> &'static str {
    if enter_ready {
        "Enter to confirm \u{b7} \u{2191}/\u{2193} to change \u{b7} Esc rejects"
    } else {
        "\u{2191}/\u{2193} or click to choose, then Enter \u{b7} Esc rejects"
    }
}

/// The activity dot of a `/send` picker row (the Running panel's rule), `None` in any other dialog.
fn send_dot(
    live: &Live,
    d: &crate::live::Dialog,
    key: &str,
    now: i64,
    k: &Skin,
) -> Option<gpui::Div> {
    use crate::tui_view::activity::Presence;
    if !matches!(
        d.kind,
        DialogKind::Picker {
            kind: PickerKind::Send,
            ..
        }
    ) {
        return None;
    }
    let r = live
        .send_pick
        .as_ref()?
        .rows
        .iter()
        .find(|r| r.address == key)?;
    Some(
        match r.presence(now) {
            Presence::Active => crate::widgets::chrome::dot(k.ok, true),
            Presence::Recent => crate::widgets::chrome::dot(k.ok, false),
            Presence::Inactive => crate::widgets::chrome::dot(k.dim, true),
        }
        .mt(px(6.)),
    )
}

#[cfg(test)]
mod hint_tests {
    use super::locked_hint;

    #[test]
    fn the_footer_says_whether_enter_is_armed() {
        assert!(
            locked_hint(true).starts_with("Enter to confirm \u{b7} \u{2191}/\u{2193} to change")
        );
        assert!(locked_hint(false).starts_with("\u{2191}/\u{2193} or click to choose, then Enter"));
    }
}
