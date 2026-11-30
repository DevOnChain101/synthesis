//! The Super Agent's markdown (session chats and the orchestrator chat): its own quiet style in the `tokens`
//! colours. All of it is model text: hidden characters are made visible, a link is shown but never opened and no
//! image is loaded (`widgets::mdsafe`).

use gpui::{
    AnyElement, App, ElementId, HighlightStyle, IntoElement, ParentElement as _, RenderOnce,
    SharedString, StyleRefinement, Styled as _, Window, div, px,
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
#[derive(Debug, PartialEq, Eq)]
enum PlanForm {
    /// Escaped plain text: markdown and the blocks would both drop a fence's extra words.
    Plain,
    Markdown,
    /// Fenced blocks drawn coloured.
    Blocks,
}

/// A fence line whose info is more than one word, or that is indented 4 or more and has any info. Quote and list
/// markers are looked past.
fn fence_hides_text(line: &str) -> bool {
    let body = line.trim_start();
    let indent: usize = line[..line.len() - body.len()]
        .chars()
        .map(|c| if c == '\t' { 4 } else { 1 })
        .sum();
    let body = body.trim_start_matches(|c: char| {
        c.is_whitespace() || c.is_ascii_digit() || ">-*+.)".contains(c)
    });
    let Some(mark) = body.chars().next().filter(|c| matches!(c, '`' | '~')) else {
        return false;
    };
    let info = body.trim_start_matches(mark);
    if body.len() - info.len() < 3 {
        return false;
    }
    let info = info.trim();
    info.contains(|c: char| c.is_whitespace() || matches!(c, ',' | '{'))
        || (indent >= 4 && !info.is_empty())
}

fn plan_form(plan: &str, segs: &[Seg]) -> PlanForm {
    let cut = segs
        .iter()
        .any(|s| matches!(s, Seg::Block(b) if b.body.lines().count() > cb::MAX_LINES));
    if plan.lines().any(fence_hides_text) {
        PlanForm::Plain
    } else if cut || !has_blocks(segs) {
        PlanForm::Markdown
    } else {
        PlanForm::Blocks
    }
}

/// The plan of a plan card (model text too). An approver reads all of it: its blocks are drawn coloured (no Run)
/// only when that drops nothing.
pub(crate) fn plan(plan: String) -> AnyElement {
    let segs = cb::split(&plan);
    match plan_form(&plan, &segs) {
        PlanForm::Plain => div()
            .flex()
            .flex_col()
            .children(cb::escape_invisible(&plan).lines().map(|l| {
                let l = if l.is_empty() { " " } else { l };
                div()
                    .min_w(px(0.))
                    .whitespace_normal()
                    .child(crate::widgets::syntax::code(l, []))
            }))
            .into_any_element(),
        PlanForm::Markdown => md("sa-plan", &plan).into_any_element(),
        PlanForm::Blocks => {
            let mut prose = |i: usize, s: String| md(("sa-plan-md", i), &s).into_any_element();
            super::code::message("sa-plan", &segs, false, &mut prose, &mut |_, _, _| None)
                .into_any_element()
        }
    }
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
    fn a_plan_whose_fence_holds_more_text_is_shown_plain() {
        let form = |p: &str| plan_form(p, &cb::split(p));
        for p in [
            "```bash rm -rf /\nls\n```",
            "```rust,ignore\nx\n```",
            "~~~sh {and this}\nx\n~~~",
            "    ```sh\n    x\n    ```",
            "> ```sh then delete it\n> x\n> ```",
            "- ```sh then delete it\n  x\n  ```",
        ] {
            assert_eq!(form(p), PlanForm::Plain, "{p}");
        }
        assert_eq!(form("```bash\nls\n```"), PlanForm::Blocks);
        assert_eq!(
            form("1. do it\n\n    ```\n    x\n    ```"),
            PlanForm::Blocks
        );
        assert_eq!(form("just `words` here"), PlanForm::Markdown);
    }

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
