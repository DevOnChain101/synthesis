//! The Super Agent's markdown (session chats and the orchestrator chat): its own quiet style in the `tokens`
//! colours. All of it is model text: hidden characters are made visible, a link is shown but never opened and no
//! image is loaded (`widgets::mdsafe`).

use gpui::{
    AnyElement, App, ElementId, HighlightStyle, IntoElement, RenderOnce, SharedString,
    StyleRefinement, Styled as _, Window, px,
};
use gpui_component::ActiveTheme as _;
use synthesis_view::codeblock::{self as cb, Seg};

use super::tokens::{self as t, hsla};
use crate::widgets::codeplan::has_blocks;

/// Bold and headings are Medium in the strong text colour (no heavy weight), headings step down gently in size,
/// the table head sits on a faint ground, inline `code` is the accent on a faint ground.
fn style(theme: &gpui_component::Theme) -> gpui_base::TextViewStyle {
    let corners = || {
        let r = Some(px(t::R_CONTROL).into());
        let mut s = StyleRefinement::default();
        s.corner_radii.top_left = r;
        s.corner_radii.top_right = r;
        s.corner_radii.bottom_left = r;
        s.corner_radii.bottom_right = r;
        s
    };
    gpui_base::TextViewStyle::default()
        .with_foreground(hsla(t::TEXT_STRONG))
        .with_muted_foreground(hsla(t::TEXT))
        .with_link(hsla(t::ACCENT_LIGHT))
        .with_selection(t::alpha(t::ACCENT, 0.22))
        .with_code_background(t::alpha(t::TEXT_STRONG, 0.05))
        .with_border(t::stroke())
        .with_code_block(corners())
        .with_table(corners())
        .with_table_head(
            StyleRefinement::default()
                .font_weight(t::W_MEDIUM)
                .text_color(hsla(t::TEXT))
                .bg(t::alpha(t::TEXT_STRONG, 0.035)),
        )
        .with_inline_code(HighlightStyle {
            color: Some(hsla(t::ACCENT_LIGHT)),
            background_color: Some(t::alpha(t::TEXT_STRONG, 0.08)),
            ..Default::default()
        })
        .with_heading(|level| {
            let size = match level {
                1 => t::T4.0 + 1.,
                2 => t::T4.0,
                _ => t::T3.0,
            };
            StyleRefinement::default()
                .font_weight(t::W_MEDIUM)
                .text_size(px(size))
                .text_color(hsla(t::ACCENT_LIGHT))
        })
        .with_strong(hsla(t::ACCENT_LIGHT))
        .with_strong_weight(t::W_MEDIUM)
        .with_dark(theme.is_dark())
}

/// Model text as selectable, inert markdown.
#[derive(IntoElement)]
pub(crate) struct Md {
    id: ElementId,
    text: SharedString,
}

pub(crate) fn md(id: impl Into<ElementId>, text: &str) -> Md {
    Md {
        id: id.into(),
        text: clean(text).into(),
    }
}

impl RenderOnce for Md {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        crate::widgets::mdsafe::inert(
            gpui_base::TextView::markdown(self.id, self.text)
                .style(style(cx.theme()))
                .selectable(true),
        )
    }
}

/// The plan of a plan card (model text too).
/// Its fenced blocks are drawn coloured (no Run), unless one is longer than a block shows: an approver reads it all.
pub(crate) fn plan(plan: String) -> AnyElement {
    let segs = cb::split(&plan);
    let whole = segs
        .iter()
        .all(|s| !matches!(s, Seg::Block(b) if b.body.lines().count() > cb::MAX_LINES));
    if !whole || !has_blocks(&segs) {
        return md("sa-plan", &plan).into_any_element();
    }
    let mut prose = |i: usize, s: String| md(("sa-plan-md", i), &s).into_any_element();
    super::code::message("sa-plan", &segs, false, &mut prose, &mut |_, _, _| None)
        .into_any_element()
}

/// Bidi, zero-width and control characters (but not newline or tab) become visible `\u{..}` escapes.
pub(crate) fn clean(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\n' | '\t' => c.to_string(),
            c if c.is_control()
                || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{2069}' | '\u{feff}') =>
            {
                format!("\\u{{{:04x}}}", c as u32)
            }
            c => c.to_string(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bold_and_headings_are_medium_never_heavy_and_nothing_is_amber() {
        let st = style(&gpui_component::Theme::default());
        assert_eq!(st.strong_weight(), Some(t::W_MEDIUM));
        for lvl in 1..=6 {
            let h = st.heading(lvl);
            assert_eq!(h.text.font_weight, Some(t::W_MEDIUM), "h{lvl}");
            assert_eq!(h.text.color, Some(hsla(t::ACCENT_LIGHT)), "h{lvl}");
        }
        assert_eq!(st.inline_code().color, Some(hsla(t::ACCENT_LIGHT)));
    }
}
