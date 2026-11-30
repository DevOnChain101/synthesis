//! The look of the permission, plan and question cards of a session frame. What a card says, its keys, its arming
//! delay and its answers are `widgets::dialog` and `Live`; this is the Super Agent's [`Skin`] for them.

use gpui::{AnyElement, Hsla, IntoElement as _, ParentElement as _, Styled as _, div, prelude::*};
use synthesis_view::toolview::Tone;

use super::tokens::{self as t, hsla, tone_bg, tone_fg};
use crate::widgets::dialog::Skin;
use crate::widgets::syntax;

pub(crate) fn skin() -> Skin {
    Skin {
        // solid: an ask must stay readable at any window opacity
        card: hsla(t::SURFACE),
        // the "needs you" warmth, as the rail and the home use it
        border: t::alpha(t::SOFT_BEIGE, 0.34),
        radius: t::R_PANEL,
        pad: t::S4,
        gap: t::S3,
        margin: (0., 0.),
        title_size: t::T3.0,
        title_weight: t::W_MEDIUM,
        text: hsla(t::TEXT_STRONG),
        strong: hsla(t::ACCENT_LIGHT),
        dim: hsla(t::TEXT),
        warn: hsla(t::WARN),
        error: hsla(t::ERROR),
        warn_mark: "\u{25b2} ",
        error_mark: "\u{2715} ",
        input_line,
        ok: hsla(t::ACCENT),
        accent: hsla(t::ACCENT),
        box_bg: t::well(),
        box_border: t::stroke(),
        box_radius: t::R_CONTROL,
        sel_bg: t::alpha(t::ACCENT, 0.14),
        sel_border: t::alpha(t::ACCENT, 0.7),
        row_radius: t::R_CONTROL,
        line: 18.,
        plan: super::md::plan,
    }
}

/// The sign a changed line is shown with, so it never rests on colour alone.
fn sign(tone: Tone) -> &'static str {
    match tone {
        Tone::Add => "+ ",
        Tone::Del => "- ",
        _ => "",
    }
}

/// The code colours of an ask: nothing greyed, not even what reads as a comment or an operator.
fn ask_palette() -> syntax::Palette {
    syntax::Palette {
        comment: hsla(t::TEXT_STRONG),
        operator: hsla(t::TEXT_STRONG),
        ..t::syntax()
    }
}

/// A line of the tool input: removed and added lines signed, red and green on their row; a command coloured.
fn input_line(tone: Tone, shell: bool, l: &str, text: Hsla) -> AnyElement {
    let l = format!("{}{l}", sign(tone));
    let colours = if shell && tone == Tone::Text {
        syntax::block_highlights_with(&ask_palette(), true, "sh", &l)
    } else {
        vec![]
    };
    let changed = matches!(tone, Tone::Add | Tone::Del);
    div()
        .text_color(if changed { tone_fg(tone) } else { text })
        .when_some(tone_bg(tone), |d, bg| d.bg(bg))
        .child(syntax::code(&l, colours))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live::toned_input_lines;

    #[test]
    fn an_edit_ask_carries_sign_and_colour_on_its_removed_and_added_lines() {
        let input =
            serde_json::json!({"file_path": "a.rs", "old_string": "x\ny", "new_string": "z"});
        let got: Vec<_> = toned_input_lines("Edit", &input, 99)
            .into_iter()
            .map(|(tone, l)| (sign(tone), tone_bg(tone).is_some(), l))
            .collect();
        let want = [
            ("", false, "file: a.rs"),
            ("- ", true, "old_string: x"),
            ("- ", true, "y"),
            ("+ ", true, "new_string: z"),
        ];
        assert_eq!(got.len(), want.len());
        for (g, w) in got.iter().zip(want) {
            assert_eq!((g.0, g.1, g.2.as_str()), w);
        }
    }

    #[test]
    fn nothing_in_an_asked_command_is_greyed() {
        let line = "a | b > c # d && rm x";
        let colours = syntax::block_highlights_with(&ask_palette(), true, "sh", line);
        assert!(!colours.is_empty());
        assert!(colours.iter().all(|(_, s)| s.color != Some(hsla(t::TEXT))));
    }

    #[test]
    fn warnings_errors_and_the_selected_row_are_told_apart() {
        let k = skin();
        assert!(k.warn != k.text && k.error != k.text && k.warn != k.error);
        assert!(!k.warn_mark.is_empty() && !k.error_mark.is_empty());
        assert!(k.sel_border.a >= 0.5 && k.sel_bg.a > t::hover().a);
    }
}
