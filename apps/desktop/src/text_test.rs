//! The platform's real text shaper for tests (gpui's own test platform gives every glyph one advance).

use std::sync::Arc;

use gpui::{App, AppContext as _, HeadlessAppContext, Pixels, Window, px, size};

/// Runs `f` in a window whose text system shapes the bundled fonts.
pub(crate) fn shaped(f: impl FnOnce(&mut Window, &mut App)) {
    // AppKit's platform may only be made on the main thread, which a test is not: take its text system alone
    #[cfg(target_os = "macos")]
    let text = Arc::new(gpui_apple::AppleTextSystem::new());
    // Windows' headless platform has no text system (every glyph 0.6 em); its windowed one has DirectWrite,
    // which shapes without a GPU. Linux shapes headless (cosmic-text).
    #[cfg(not(target_os = "macos"))]
    let text = gpui_platform::current_platform(!cfg!(target_os = "windows")).text_system();
    let mut cx =
        HeadlessAppContext::with_platform(text, Arc::new(crate::brand::Assets), || Ok(None));
    cx.update(|cx| crate::ui::register_fonts(cx));
    let w = cx
        .open_window(size(px(100.), px(100.)), |_, cx| cx.new(|_| gpui::Empty))
        .expect("a headless window");
    cx.update_window(w.into(), |_, window, cx| {
        // a stand-in shaper would let alignment tests pass (or fail) without measuring anything
        assert!(
            width(window, "WWWW", 100.) > width(window, "iiii", 100.),
            "no real text shaper"
        );
        f(window, cx)
    })
    .expect("the window");
}

/// The shaped width of `s` in the app's font at `at` px.
pub(crate) fn width(window: &mut Window, s: &str, at: f32) -> Pixels {
    let run = gpui::TextRun {
        len: s.len(),
        font: crate::brand::ui_font(),
        color: gpui::black(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    window
        .text_system()
        .shape_line(s.to_string().into(), px(at), &[run], None)
        .width
}
