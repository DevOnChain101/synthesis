//! The Super Agent's fenced blocks of a model message: a quiet well with a small header (language, Run, Copy). What
//! a block offers is decided in `widgets::codeplan`; Run is the gated Run of the session's view
//! (`TuiView::embed_runner`), this file only draws it.

use std::{ops::Range, time::Duration};

use gpui::{
    AnyElement, AnyView, Div, HighlightStyle, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, RenderOnce, SharedString, Stateful, StatefulInteractiveElement as _,
    Styled as _, div, prelude::*, px,
};
use synthesis_view::codeblock::{Block, Kind, Seg};

use super::tokens::{self as t, hsla, tone_bg, tone_fg};
use crate::ui::Tip;
use crate::widgets::chrome::icon;
use crate::widgets::codeplan::{self, Plan, RunUi};
use crate::widgets::seltext::SelText;
use crate::widgets::syntax;

/// The message: `prose(i, markdown)` draws a stretch of prose, `run(i, block, command)` gives the Run button of a
/// complete command block (or `None`).
pub(crate) fn message(
    id: &str,
    segs: &[Seg],
    tainted: bool,
    prose: &mut dyn FnMut(usize, String) -> AnyElement,
    run: &mut dyn FnMut(usize, &Block, &str) -> Option<RunUi>,
) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(t::S2))
        .min_w(px(0.))
        .children(codeplan::parts(id, segs, tainted, prose, run, &|p| {
            section(p).into_any_element()
        }))
}

/// A 22 px icon button; `armed` gives it the outline of a pending confirm.
fn button(id: SharedString, glyph: &str, tip: SharedString, c: Hsla, armed: bool) -> Stateful<Div> {
    let sel = id.to_string();
    div()
        .id(id)
        .debug_selector(move || sel.clone())
        .flex_none()
        .size(px(22.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(t::R_CONTROL))
        .cursor_pointer()
        .when(armed, |d| {
            d.bg(t::alpha(t::WARN, 0.14))
                .border_1()
                .border_color(t::alpha(t::WARN, 0.5))
        })
        .hover(|d| d.bg(t::hover()))
        .tooltip_show_delay(Duration::from_millis(350))
        .tooltip(move |_, cx| -> AnyView { cx.new(|_| Tip(tip.to_string())).into() })
        .child(icon(glyph, 13., c))
}

#[derive(IntoElement)]
struct Copy {
    id: SharedString,
    text: String,
}

impl RenderOnce for Copy {
    fn render(self, window: &mut gpui::Window, cx: &mut gpui::App) -> impl IntoElement {
        let (copied, click) = codeplan::copy_state(&self.id, self.text, window, cx);
        button(
            self.id,
            if copied { "check" } else { "copy" },
            if copied { "Copied" } else { "Copy" }.into(),
            hsla(if copied { t::ACCENT_LIGHT } else { t::TEXT }),
            false,
        )
        .on_click(click)
    }
}

/// The approval chip (when armed) and the button.
fn run_button(id: SharedString, r: RunUi) -> (Option<Div>, Stateful<Div>) {
    let look = codeplan::run_look(&r.label);
    let c = hsla(if r.warn { t::WARN } else { t::ACCENT_LIGHT });
    let chip = look.chip.map(|l| {
        div()
            .text_size(px(t::T1.0))
            .text_color(c)
            .whitespace_nowrap()
            .child(l)
    });
    let btn = button(
        id,
        "play-triangle",
        r.label,
        if look.armed { c } else { hsla(t::TEXT) },
        look.armed,
    )
    .when(look.off, |d| d.opacity(0.4))
    .on_click(r.on_click)
    .when_some(r.on_hover, |d, f| d.on_hover(f));
    (chip, btn)
}

fn line(
    id: SharedString,
    text: String,
    c: Hsla,
    colours: Vec<(Range<usize>, HighlightStyle)>,
) -> Div {
    let text = if text.is_empty() { " ".into() } else { text };
    div()
        .px(px(t::S3))
        .min_w(px(0.))
        .whitespace_normal()
        .text_color(c)
        .child(SelText::new(id, text).highlights(colours))
}

fn note(s: impl Into<SharedString>) -> Div {
    div()
        .px(px(t::S3))
        .text_size(px(t::T1.0))
        .text_color(hsla(t::TEXT))
        .child(s.into())
}

fn section(p: Plan) -> Div {
    let Plan {
        id,
        kind,
        lang,
        head,
        hidden,
        run,
        copy,
        lines,
        more,
        as_written,
        inline,
    } = p;
    let mut buttons = div().flex().items_center().gap(px(t::S1));
    if hidden {
        buttons = buttons.child(
            div()
                .text_color(hsla(t::WARN))
                .text_size(px(t::T1.0))
                .child(codeplan::HIDDEN_NOTE),
        );
    }
    if let Some(r) = run {
        let (chip, btn) = run_button(format!("{id}-run").into(), r);
        buttons = buttons.children(chip).child(btn);
    }
    if let Some(text) = copy {
        buttons = buttons.child(Copy {
            id: format!("{id}-copy").into(),
            text,
        });
    }
    let mut body = div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w(px(0.))
        .py(px(if inline { t::S2 } else { t::S1 }))
        .text_size(px(t::T2.0))
        .line_height(px(18.));
    for (i, (tone, l)) in lines.into_iter().enumerate() {
        let diff = kind == Kind::Diff;
        let c = if diff {
            tone_fg(tone)
        } else {
            hsla(t::TEXT_STRONG)
        };
        let colours = if matches!(kind, Kind::Code | Kind::Command) && !hidden {
            let command = kind == Kind::Command;
            syntax::block_highlights_with(&t::syntax(), command, &lang, &l)
        } else {
            vec![]
        };
        let row = line(format!("{id}-l{i}").into(), l, c, colours);
        body = body.child(row.when_some(tone_bg(tone).filter(|_| diff), |d, bg| d.bg(bg)));
    }
    if !as_written.is_empty() {
        body = body.child(note("as written:").pt(px(t::S1)));
        for (i, l) in as_written.into_iter().enumerate() {
            let id = format!("{id}-w{i}").into();
            body = body.child(line(id, l, hsla(t::TEXT), vec![]));
        }
    }
    if more > 0 {
        body = body.child(note(format!("{more} more lines (Copy takes them all)")));
    }
    let sel = id.to_string();
    let outer = div()
        .debug_selector(move || sel.clone())
        .flex()
        .min_w(px(0.))
        .rounded(px(t::R_CONTROL))
        .border_1()
        .border_color(t::stroke())
        // solid: code colours must stay readable at any window opacity
        .bg(hsla(t::BG))
        .overflow_hidden();
    if inline {
        return outer
            .items_center()
            .gap(px(t::S3))
            .pr(px(t::S2))
            .child(body)
            .child(buttons);
    }
    outer
        .flex_col()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(t::S3))
                .pl(px(t::S3))
                .pr(px(t::S1))
                .pt(px(t::S1))
                .child(
                    div()
                        .text_size(px(t::T1.0))
                        .text_color(hsla(t::TEXT))
                        .child(head),
                )
                .child(buttons),
        )
        .child(body)
}
