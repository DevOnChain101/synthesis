//! The look of the permission, plan and question cards of a session frame. What a card says, its keys, its arming
//! delay and its answers are `widgets::dialog` and `Live`; this is the Super Agent's [`Skin`] for them.

use super::tokens::{self as t, hsla};
use crate::widgets::dialog::Skin;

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
        warn: hsla(t::SOFT_BEIGE),
        error: hsla(t::SOFT_BEIGE),
        ok: hsla(t::ACCENT),
        accent: hsla(t::ACCENT),
        box_bg: t::well(),
        box_border: t::stroke(),
        box_radius: t::R_CONTROL,
        sel_bg: t::hover(),
        sel_border: t::alpha(t::TEXT_STRONG, 0.16),
        row_radius: t::R_CONTROL,
        line: 18.,
        plan: super::md::plan,
    }
}
