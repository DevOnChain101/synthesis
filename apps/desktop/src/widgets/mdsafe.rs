//! Markdown of untrusted model text, for every view that draws it: a link is shown but never opened (it could pose
//! as a button) and no image is loaded from a path or a URL.

use std::sync::Arc;

pub(crate) fn inert(v: gpui_base::TextView) -> gpui_base::TextView {
    v.on_link_click(|_, _, _, _| {})
        .image_source(|_| gpui::ImageSource::Custom(Arc::new(|_, _| None)))
}
