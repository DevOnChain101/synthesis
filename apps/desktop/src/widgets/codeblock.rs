//! The TUI view's drawing of a model message: prose and fenced sections. Each fenced block is its own box: a
//! header with the kind (command, code, diff, text) and the language, icon buttons on the right (Copy; Run in
//! terminal for a command, when the owner offers it; a tooltip names each, an armed Run also shows its approval
//! text), then the lines (a diff coloured by line). What a block offers is decided in [`super::codeplan`].

use std::time::Duration;

use gpui::{
    AnyElement, AnyView, Div, ElementId, InteractiveElement as _, IntoElement as _,
    ParentElement as _, RenderOnce, SharedString, Stateful, StatefulInteractiveElement as _,
    Styled as _, div, prelude::*, px,
};
use synthesis_cli_ui_render::theme as t;
use synthesis_view::codeblock::{Block, Kind, Seg};

use super::chrome::{dim, icon, strong, text, with_alpha};
use super::codeplan::{self, Plan, run_look};
pub use super::codeplan::{RunUi, has_blocks};
use super::seltext::SelText;
use super::syntax;
use crate::theme::hsla;
use crate::tui_view::chat::{tone_bg, tone_fg};
use crate::ui::Tip;

/// The message: see [`codeplan::parts`] for `prose` and `run`.
pub fn message(
    id: &str,
    segs: &[Seg],
    tainted: bool,
    prose: &mut dyn FnMut(usize, String) -> AnyElement,
    run: &mut dyn FnMut(usize, &Block, &str) -> Option<RunUi>,
) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .min_w(px(0.))
        .children(codeplan::parts(id, segs, tainted, prose, run, &|p| {
            section(p).into_any_element()
        }))
}

/// Hover time before a button's tooltip (gpui's default is 500 ms).
const TIP_MS: u64 = 350;

pub(crate) fn icon_btn(
    id: SharedString,
    name: &str,
    tip: SharedString,
    colour: gpui::Hsla,
    armed: Option<gpui::Hsla>,
) -> Stateful<Div> {
    let sel = id.to_string();
    div()
        .id(ElementId::from(id))
        .debug_selector(move || sel.clone())
        .flex_none()
        .size(px(22.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(5.))
        .cursor_pointer()
        .text_color(colour)
        .when_some(armed, |d, a| {
            d.bg(with_alpha(a, 0.22)).border_1().border_color(a)
        })
        .hover(|d| d.bg(hsla(t::ELEVATED)).text_color(strong()))
        .tooltip_show_delay(Duration::from_millis(TIP_MS))
        .tooltip(move |_, cx| -> AnyView { cx.new(|_| Tip(tip.to_string())).into() })
        .child(icon(name, 14., colour))
}

/// The Copy icon button: a check for a moment after a click.
#[derive(IntoElement)]
struct CopyBtn {
    id: SharedString,
    text: String,
}

impl RenderOnce for CopyBtn {
    fn render(self, window: &mut gpui::Window, cx: &mut gpui::App) -> impl IntoElement {
        let (copied, click) = codeplan::copy_state(&self.id, self.text, window, cx);
        icon_btn(
            self.id,
            if copied { "check" } else { "copy" },
            if copied { "Copied" } else { "Copy" }.into(),
            if copied { hsla(t::SUCCESS) } else { dim() },
            None,
        )
        .on_click(click)
    }
}

fn run_button(id: SharedString, r: RunUi) -> (Option<AnyElement>, Stateful<Div>) {
    let look = run_look(&r.label);
    let c = if r.warn {
        hsla(t::WARN)
    } else {
        hsla(t::ACCENT_LIGHT)
    };
    let chip = look.chip.map(|l| {
        div()
            .text_size(px(11.5))
            .text_color(c)
            .whitespace_nowrap()
            .child(l)
            .into_any_element()
    });
    let btn = icon_btn(
        id,
        "play-triangle",
        r.label,
        if look.armed { c } else { dim() },
        look.armed.then_some(c),
    )
    .when(look.off, |d| d.opacity(0.5))
    .on_click(r.on_click)
    .when_some(r.on_hover, |d, f| d.on_hover(f));
    (chip, btn)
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
    let mut buttons = div().flex().items_center().gap(px(6.));
    if hidden {
        buttons = buttons.child(
            div()
                .text_color(hsla(t::WARN))
                .text_size(px(11.5))
                .child(codeplan::HIDDEN_NOTE),
        );
    }
    if let Some(r) = run {
        let (chip, btn) = run_button(format!("{id}-run").into(), r);
        buttons = buttons.children(chip).child(btn);
    }
    if let Some(text) = copy {
        buttons = buttons.child(CopyBtn {
            id: format!("{id}-copy").into(),
            text,
        });
    }
    let mut body = div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w(px(0.))
        .py(px(if inline { 9. } else { 5. }))
        .text_size(px(12.5));
    for (i, (tone, l)) in lines.into_iter().enumerate() {
        let mut row = div()
            .px(px(10.))
            .min_w(px(0.))
            .whitespace_normal()
            .text_color(if kind == Kind::Diff {
                tone_fg(tone)
            } else {
                text()
            });
        if kind == Kind::Diff
            && let Some(bg) = tone_bg(tone)
        {
            row = row.bg(bg);
        }
        let l = if l.is_empty() { " ".to_string() } else { l };
        let colours = (matches!(kind, Kind::Code | Kind::Command) && !hidden)
            .then(|| syntax::block_highlights(kind == Kind::Command, &lang, &l));
        let st = SelText::code(
            SharedString::from(format!("{id}-l{i}")),
            l,
            colours.unwrap_or_default(),
        );
        body = body.child(row.child(st));
    }
    if !as_written.is_empty() {
        body = body.child(
            div()
                .px(px(10.))
                .pt(px(4.))
                .text_color(dim())
                .child("as written:"),
        );
        for (i, l) in as_written.into_iter().enumerate() {
            body = body.child(
                div()
                    .px(px(10.))
                    .min_w(px(0.))
                    .whitespace_normal()
                    .text_color(dim())
                    .child(SelText::code(
                        SharedString::from(format!("{id}-w{i}")),
                        if l.is_empty() { " ".to_string() } else { l },
                        vec![],
                    )),
            );
        }
    }
    if more > 0 {
        body = body.child(
            div()
                .px(px(10.))
                .text_color(dim())
                .child(format!("{more} more lines (Copy takes them all)")),
        );
    }
    let sel = id.to_string();
    let outer = div()
        .debug_selector(move || sel.clone())
        .flex()
        .min_w(px(0.))
        .rounded(px(8.))
        .border_1()
        .border_color(hsla(t::BORDER))
        .bg(hsla(t::SURFACE))
        .overflow_hidden();
    if inline {
        return outer
            .items_center()
            .gap(px(12.))
            .pr(px(8.))
            .child(body)
            .child(buttons);
    }
    // full chat width like the one-row command (a long line wraps)
    outer
        .flex_col()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(12.))
                .pl(px(10.))
                .pr(px(4.))
                .pt(px(3.))
                .child(div().text_color(dim()).text_size(px(11.5)).child(head))
                .child(buttons),
        )
        .child(body)
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use gpui::{Context, IntoElement, Modifiers, Render, TestAppContext, Window};
    use synthesis_view::codeblock as cb;

    use super::*;
    use crate::widgets::codeplan::RunLook;

    struct Probe {
        text: &'static str,
        runs: Rc<Cell<usize>>,
    }

    impl Render for Probe {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let runs = self.runs.clone();
            let segs = cb::split(self.text);
            message(
                "p",
                &segs,
                false,
                &mut |_, s| div().child(s).into_any_element(),
                &mut |_, _, _| {
                    let runs = runs.clone();
                    Some(RunUi {
                        label: "Run in terminal".into(),
                        warn: false,
                        on_click: Box::new(move |_, _, _| runs.set(runs.get() + 1)),
                        on_hover: None,
                    })
                },
            )
        }
    }

    fn open<'a>(
        cx: &'a mut TestAppContext,
        text: &'static str,
    ) -> (&'a mut gpui::VisualTestContext, Rc<Cell<usize>>) {
        cx.update(gpui_component::init);
        let runs = Rc::new(Cell::new(0));
        let r = runs.clone();
        let (_, v) = cx.add_window_view(move |_, _| Probe { text, runs: r });
        v.run_until_parked();
        (v, runs)
    }

    fn click(v: &mut gpui::VisualTestContext, sel: &'static str) -> bool {
        let Some(b) = v.debug_bounds(sel) else {
            return false;
        };
        v.simulate_click(b.center(), Modifiers::none());
        true
    }

    #[test]
    fn the_run_button_is_armed_only_with_an_approval_label() {
        let l = |s: &str| run_look(&SharedString::from(s.to_string()));
        assert_eq!(
            l("Run in terminal"),
            RunLook {
                chip: None,
                armed: false,
                off: false
            }
        );
        let a = l("Approve: risky command, run anyway");
        assert!(a.armed && !a.off);
        assert_eq!(
            a.chip.as_deref(),
            Some("Approve: risky command, run anyway")
        );
        let o = l("Run unavailable: session starting");
        assert!(o.off && !o.armed && o.chip.is_none());
        assert!(l(&cb::Need::Lines(3).label()).armed);
    }

    #[test]
    fn every_icon_the_buttons_draw_resolves() {
        use gpui::AssetSource as _;
        for n in ["copy", "check", "play-triangle"] {
            let design = crate::widgets::icons::for_lucide(n).and_then(crate::widgets::icons::body);
            let asset = crate::brand::Assets
                .load(&format!("icons/{n}.svg"))
                .ok()
                .flatten();
            assert!(
                design.is_some() || asset.is_some(),
                "{n} would draw nothing"
            );
        }
    }

    #[gpui::test]
    fn every_box_is_the_full_chat_width(cx: &mut TestAppContext) {
        let w = |v: &mut gpui::VisualTestContext, sel: &'static str| {
            v.debug_bounds(sel).expect(sel).size.width
        };
        let (v, _) = open(
            cx,
            "```rust\nls\n```\n```bash\na\nb\nc\n```\n```bash\n$ ls\n```",
        );
        let (a, b, c) = (w(v, "p-b0"), w(v, "p-b1"), w(v, "p-b2"));
        assert!(
            a == b && b == c && a > v.update(|w, _| w.viewport_size().width) / 2.,
            "{a:?} {b:?} {c:?}"
        );
    }

    #[gpui::test]
    fn a_command_has_copy_and_run_and_copy_leaves_the_prompt_out(cx: &mut TestAppContext) {
        let (v, runs) = open(
            cx,
            "go:\n```bash\n$ cargo test\n```\n```rust\nfn a() {}\n```\n",
        );
        assert!(click(v, "p-b1-copy"));
        assert_eq!(
            v.read_from_clipboard().and_then(|c| c.text()).as_deref(),
            Some("cargo test")
        );
        assert!(click(v, "p-b1-run"));
        assert_eq!(runs.get(), 1);
        // code: Copy only, with the raw text
        assert!(v.debug_bounds("p-b2-run").is_none());
        assert!(click(v, "p-b2-copy"));
        assert_eq!(
            v.read_from_clipboard().and_then(|c| c.text()).as_deref(),
            Some("fn a() {}")
        );
    }

    #[gpui::test]
    fn hidden_characters_and_a_streaming_block_have_no_buttons(cx: &mut TestAppContext) {
        let (v, _) = open(cx, "```sh\nls \u{202e}x\n```\n```sh\nls");
        for s in ["p-b0-copy", "p-b0-run", "p-b1-copy", "p-b1-run"] {
            assert!(v.debug_bounds(s).is_none(), "{s}");
        }
    }

    #[gpui::test]
    fn a_block_longer_than_what_is_drawn_or_with_a_tab_is_copy_only(cx: &mut TestAppContext) {
        let long: &'static str =
            Box::leak(format!("```sh\n{}\n```", "echo a\n".repeat(401)).into_boxed_str());
        let (v, _) = open(cx, long);
        assert!(v.debug_bounds("p-b0-copy").is_some() && v.debug_bounds("p-b0-run").is_none());
        let (v, _) = open(cx, "```sh\necho\ta\n```");
        assert!(v.debug_bounds("p-b0-copy").is_some() && v.debug_bounds("p-b0-run").is_none());
    }

    #[gpui::test]
    fn a_slash_command_in_a_text_fence_is_copy_only(cx: &mut TestAppContext) {
        let (v, _) = open(cx, "```text\n/add-plugin pstack\n```");
        assert!(v.debug_bounds("p-b0-copy").is_some() && v.debug_bounds("p-b0-run").is_none());
    }
}
