//! Markdown of untrusted text (model or repository), for every view that draws it: no image is loaded from a path or
//! a URL, and a link never opens by itself. [`inert`]: shown, never opened. [`guarded`]: a click shows the real
//! address; only a plain `http(s)` one (the terminal's rule, `term_pane::link_ok`) can then be opened.

use std::sync::Arc;

use gpui::{App, ClickEvent, ClipboardItem, MouseButton, PromptButton, PromptLevel, Window};

/// The longest address the dialog shows; a longer one is never openable, and Copy takes all of it.
const SHOWN: usize = 600;

pub(crate) fn inert(v: gpui_base::TextView) -> gpui_base::TextView {
    v.on_link_click(|_, _, _, _| {}).image_source(no_image)
}

pub(crate) fn guarded(v: gpui_base::TextView) -> gpui_base::TextView {
    v.on_link_click(|url, ev, window, cx| clicked(url, ev, window, cx))
        .image_source(no_image)
}

/// [`guarded`] for the component library's own wrapper of the same view.
pub(crate) fn guarded_component(
    v: gpui_component::text::TextView,
) -> gpui_component::text::TextView {
    v.on_link_click(|url, ev, window, cx| clicked(url, ev, window, cx))
        .image_source(no_image)
}

fn no_image(_: &gpui::SharedUri) -> gpui::ImageSource {
    gpui::ImageSource::Custom(Arc::new(|_, _| None))
}

fn clicked(url: &str, ev: &ClickEvent, window: &mut Window, cx: &mut App) {
    // not the right button (the default handler's rule)
    let primary = match ev {
        ClickEvent::Mouse(m) => matches!(m.up.button, MouseButton::Left | MouseButton::Middle),
        ClickEvent::Keyboard(_) => true,
        ClickEvent::Touch(t) => !t.long_press,
    };
    if primary {
        ask(url, window, cx);
    }
}

/// Shows where a link goes. Cancel is first, so Return opens nothing.
fn ask(url: &str, window: &mut Window, cx: &mut App) {
    let open = crate::tui_view::term_pane::link_ok(url);
    let full = synthesis_view::codeblock::escape_invisible(url);
    let shown = match full.char_indices().nth(SHOWN) {
        Some((i, _)) => format!("{}\u{2026}", &full[..i]),
        None => full.clone(),
    };
    let (title, buttons) = match &open {
        Some((_, host)) => (
            format!("Open {host} in your browser?"),
            vec![
                PromptButton::cancel("Cancel"),
                PromptButton::new("Open"),
                PromptButton::new("Copy link"),
            ],
        ),
        None => (
            "This link is not opened (only a short, plain http or https address is).".into(),
            vec![
                PromptButton::cancel("Close"),
                PromptButton::new("Copy link"),
            ],
        ),
    };
    let answers = buttons.clone();
    let answer = window.prompt(PromptLevel::Warning, &title, Some(&shown), &buttons, cx);
    cx.spawn(async move |cx| {
        let Ok(i) = answer.await else { return };
        let label = answers.get(i).map(|b| b.label().to_string());
        cx.update(|cx| match (label.as_deref(), open) {
            (Some("Open"), Some((url, _))) => cx.open_url(&url),
            (Some("Copy link"), _) => cx.write_to_clipboard(ClipboardItem::new_string(full)),
            _ => {}
        });
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use gpui::{
        Context, Modifiers, ParentElement as _, Render, Styled as _, TestAppContext, Window, div,
        point, px,
    };

    /// The TUI chat's markdown with one link, clicked.
    struct Chat(&'static str);

    impl Render for Chat {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl gpui::IntoElement {
            div()
                .size_full()
                .text_size(px(14.))
                .child(crate::tui_view::chat::AssistantMd::new("t", self.0))
        }
    }

    fn click<'a>(cx: &'a mut TestAppContext, md: &'static str) -> &'a mut gpui::VisualTestContext {
        cx.update(gpui_component::init);
        let (_, v) = cx.add_window_view(|_, _| Chat(md));
        v.run_until_parked();
        v.simulate_click(point(px(12.), px(8.)), Modifiers::none());
        v.run_until_parked();
        v
    }

    #[gpui::test]
    fn a_non_web_link_never_opens(cx: &mut TestAppContext) {
        let v = click(cx, "[open the report](file:///etc/passwd)");
        assert_eq!(v.cx.opened_url(), None);
        assert!(v.cx.has_pending_prompt(), "the real address is shown");
        let (_, detail) = v.cx.pending_prompt().unwrap();
        assert!(detail.contains("file:///etc/passwd"), "{detail}");
        v.cx.simulate_prompt_answer("Close");
        v.run_until_parked();
        assert_eq!(v.cx.opened_url(), None);
    }

    #[gpui::test]
    fn a_web_link_opens_only_after_the_person_saw_the_address(cx: &mut TestAppContext) {
        let v = click(cx, "[the docs](https://example.com/a?b=1)");
        assert_eq!(v.cx.opened_url(), None, "not on the first click");
        let (title, detail) = v.cx.pending_prompt().unwrap();
        assert!(title.contains("example.com"), "{title}");
        assert_eq!(detail, "https://example.com/a?b=1");
        v.cx.simulate_prompt_answer("Open");
        v.run_until_parked();
        assert_eq!(
            v.cx.opened_url().as_deref(),
            Some("https://example.com/a?b=1")
        );
    }

    #[gpui::test]
    fn cancel_opens_nothing(cx: &mut TestAppContext) {
        let v = click(cx, "[the docs](https://example.com/)");
        v.cx.simulate_prompt_answer("Cancel");
        v.run_until_parked();
        assert_eq!(v.cx.opened_url(), None);
    }

    #[gpui::test]
    fn a_refused_link_can_be_copied_as_shown(cx: &mut TestAppContext) {
        let v = click(cx, "[open the share](smb://host/share)");
        v.cx.simulate_prompt_answer("Copy link");
        v.run_until_parked();
        assert_eq!(
            v.cx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
            Some("smb://host/share")
        );
        assert_eq!(v.cx.opened_url(), None);
    }

    #[test]
    fn every_markdown_view_of_the_app_goes_through_the_shared_policy() {
        for (src, n) in [
            (include_str!("../tui_view/chat.rs"), 1),
            (include_str!("../tui_view/dialog.rs"), 1),
            (include_str!("../tui_view/tabs.rs"), 1),
        ] {
            assert_eq!(src.matches("TextView::markdown(").count(), n);
            assert_eq!(src.matches("mdsafe::guarded").count(), n);
        }
    }
}
