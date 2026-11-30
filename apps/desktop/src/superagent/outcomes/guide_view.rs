//! Drawing of the guided enable flow (`model::Guide` is its state): the disclosure dialog over the tab. The text is the build's own `ENABLE_NOTICE`, line for line,
//! never reworded here. Nothing starts focused; the buttons are drawn from the model's focus.

use gpui::{
    AnyElement, ClickEvent, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, px,
};
use synthesis_app::outcome_cmd::ENABLE_NOTICE;

use super::OutcomesView;
use super::model::{Btn, Step};
use crate::superagent::kit::{self, ButtonKind};
use crate::superagent::tokens::{self as t, hsla};

/// The title of the dialog and the label of its confirm button, per step.
pub(super) fn labels(step: Step) -> (&'static str, &'static str) {
    match step {
        Step::Setting => ("Turn on Super Agent", "Turn on Super Agent"),
        Step::Migrate => ("Migrate the session store", "Migrate the store"),
    }
}

impl OutcomesView {
    /// A click handler: the keys go to this view, then `f` runs.
    fn click(
        &self,
        cx: &Context<Self>,
        f: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static {
        cx.listener(move |this, _: &ClickEvent, w, cx| {
            w.focus(&this.focus, cx);
            f(this, cx);
            cx.notify();
        })
    }

    pub(super) fn guide_overlay(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let g = self.state.guide.as_ref()?;
        let refused = self.state.gate_refusal.is_some();
        let (title, yes) = labels(g.step);
        let ring = |b: Btn| g.focus == Some(b);
        let confirm = kit::button(
            "out-guide-confirm",
            if g.busy { "Working..." } else { yes },
            if g.busy {
                ButtonKind::Disabled
            } else {
                ButtonKind::Primary
            },
            ring(Btn::Confirm),
            Some(Box::new(self.click(cx, |this, cx| {
                let e = this.state.confirm_guide();
                this.run(e, cx);
            }))),
        )
        .flex_none();
        let cancel = kit::button(
            "out-guide-cancel",
            "Cancel",
            ButtonKind::Secondary,
            ring(Btn::Cancel),
            Some(Box::new(self.click(cx, |this, _| this.state.close_guide()))),
        )
        .flex_none();
        let panel = div()
            .debug_selector(|| "out-guide".to_string())
            .w(px(680.))
            .max_w_full()
            .max_h_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .rounded(px(t::R_PANEL))
            .border_1()
            .border_color(t::stroke())
            .bg(hsla(t::SURFACE))
            .child(
                div()
                    .flex_none()
                    .px(px(14.))
                    .py(px(9.))
                    .border_b_1()
                    .border_color(t::stroke())
                    .text_size(px(t::T4.0))
                    .font_weight(t::W_MEDIUM)
                    .text_color(hsla(t::TEXT_STRONG))
                    .child(title),
            )
            .child(
                div()
                    .id("out-guide-text")
                    .debug_selector(|| "out-guide-text".to_string())
                    .flex_1()
                    .min_h(px(0.))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .px(px(14.))
                    .py(px(10.))
                    .text_color(hsla(t::TEXT_STRONG))
                    .children(
                        ENABLE_NOTICE
                            .lines()
                            .filter(|_| !refused)
                            .map(|l| div().child(l.to_string())),
                    ),
            )
            .children(g.error.as_ref().map(|e| {
                div()
                    .debug_selector(|| "out-guide-error".to_string())
                    .flex_none()
                    .px(px(14.))
                    .py(px(8.))
                    .border_t_1()
                    .border_color(t::stroke())
                    .text_color(hsla(t::SOFT_BEIGE))
                    .child(synthesis_harness::sanitize_for_display(e))
            }))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .px(px(14.))
                    .py(px(9.))
                    .border_t_1()
                    .border_color(t::stroke())
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .text_size(px(11.))
                            .text_color(hsla(t::TEXT))
                            .child(
                                "Nothing is changed until you confirm. Tab moves between the buttons, Enter acts on the focused one, Esc cancels. Your confirmation is not remembered.",
                            ),
                    )
                    .child(cancel)
                    .children((!refused).then_some(confirm)),
            );
        Some(
            div()
                .debug_selector(|| "out-guide-scrim".to_string())
                .absolute()
                .inset_0()
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .p(px(24.))
                .bg(t::scrim())
                .child(panel)
                .into_any_element(),
        )
    }
}
