//! Brand assets and font roles (docs/specs/desktop.md section 8). The mark comes from
//! `design/01-brand/logo`, embedded in the binary. Interface and chat prose use the platform's system UI
//! font; code, diffs, tool output and the file explorer use OpenMono Nerd (bundled under the SIL OFL); the
//! Terminal pane uses the system's monospace (`tui_view::term_pane`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

/// The symbol with transparent background (256 px), for the rail.
pub const MARK_PNG: &[u8] =
    include_bytes!("../../../design/01-brand/logo/png/synthesis-symbol-transparent-256.png");

/// The Dock icon body (charcoal squircle with the logo, `scripts/make-macos-icns.swift`) cropped of its
/// transparent margin, 128 px, for the chat avatar.
pub const AVATAR_PNG: &[u8] = include_bytes!("../assets/icons/synthesis-avatar-128.png");

/// The platform's UI face: SF Pro on macOS, Segoe UI on Windows, the platform default on Linux.
pub const UI_FONT: &str = ".SystemUIFont";

/// Inter Regular, kept only for measuring interface text without a window (the system face is not a file).
/// It is not registered: nothing is drawn in it. Its advances are within a couple of percent of the system
/// UI face at the sizes the app uses.
pub const UI_METRICS_FONT_FILE: &[u8] = include_bytes!("../assets/fonts/Inter-Regular.otf");

/// Family name of the monospace of code, commands, diffs, files and tool output.
pub const CODE_FONT: &str = "OpenMono Nerd";

/// OpenMono Nerd regular, bold and italic, SIL OFL.
pub const CODE_FONT_FILES: [&[u8]; 3] = [
    include_bytes!("../assets/fonts/OpenMonoNerd-Regular.ttf"),
    include_bytes!("../assets/fonts/OpenMonoNerd-Bold.ttf"),
    include_bytes!("../assets/fonts/OpenMonoNerd-Italic.ttf"),
];

/// The advance of every OpenMono Nerd glyph, in em.
pub const CODE_EM: f32 = 0.6;

/// The app's text face: the platform's UI font. `tnum`: digits of one width, so counters and line numbers
/// line up. `calt` off: nothing redraws ASCII.
pub fn ui_font() -> gpui::Font {
    gpui::Font {
        features: gpui::FontFeatures(Arc::new(vec![("tnum".into(), 1), ("calt".into(), 0)])),
        ..gpui::font(UI_FONT)
    }
}

/// The code face: OpenMono Nerd, with the UI face's features (no contextual alternates: a command reads as
/// it is; the family override keeps the features of the run's style).
pub fn code_font() -> gpui::Font {
    gpui::Font {
        family: CODE_FONT.into(),
        ..ui_font()
    }
}

/// The width of a tabular digit in the system UI face, in em.
pub const DIGIT_EM: f32 = 0.62;

/// The advance of `c` in the system UI face, in em, from Inter's own table (the estimate [`UI_FONT`] is
/// measured against). A glyph Inter lacks counts as a wide (CJK, 1 em) or a monospace one.
pub fn char_em(c: char) -> f32 {
    // ASCII is read once: layout asks per char, per frame
    static ASCII: OnceLock<[f32; 128]> = OnceLock::new();
    static FACE: OnceLock<ttf_parser::Face<'static>> = OnceLock::new();
    let read = |c: char| {
        if c.is_ascii_digit() {
            return DIGIT_EM;
        }
        let face = FACE.get_or_init(|| {
            ttf_parser::Face::parse(UI_METRICS_FONT_FILE, 0).expect("the bundled Inter parses")
        });
        match face.glyph_index(c).and_then(|g| face.glyph_hor_advance(g)) {
            Some(a) => f32::from(a) / f32::from(face.units_per_em()),
            None if c >= '\u{2e80}' => 1.,
            None => CODE_EM,
        }
    };
    match c.is_ascii() {
        true => ASCII.get_or_init(|| std::array::from_fn(|i| read(i as u8 as char)))[c as usize],
        false => read(c),
    }
}

/// The width of `s` in the system UI face at `size` px, for fitting text where no window is at hand (kerning
/// ignored; a heavier weight is a few percent wider).
pub fn text_w(s: &str, size: f32) -> f32 {
    s.chars().map(char_em).sum::<f32>() * size
}

/// The mark as a texture of exactly `logical * scale` device pixels. gpui samples a texture bilinearly without
/// mipmaps, so drawing the 256 px PNG at 16-96 px skips most source pixels and the edge turns into stairs; this
/// resamples once (Lanczos in premultiplied alpha, no fringe) and caches per size.
fn mark_at(src: &'static [u8], device: u32) -> Arc<gpui::RenderImage> {
    use image::{RgbaImage, imageops};
    type Cache = Mutex<HashMap<(usize, u32), Arc<gpui::RenderImage>>>;
    static CACHE: OnceLock<Cache> = OnceLock::new();
    let mut cache = CACHE.get_or_init(Default::default).lock().unwrap();
    cache
        .entry((src.as_ptr() as usize, device))
        .or_insert_with(|| {
            let mut img = image::load_from_memory(src).unwrap().into_rgba8();
            let premul = |img: &mut RgbaImage, up: bool| {
                for p in img.pixels_mut() {
                    let a = p[3] as f32 / 255.;
                    let max = if up { 255. } else { p[3] as f32 };
                    for c in &mut p.0[..3] {
                        let v = if up {
                            *c as f32 / a.max(1. / 255.)
                        } else {
                            *c as f32 * a
                        };
                        *c = v.round().min(max) as u8;
                    }
                }
            };
            if device < img.width() {
                premul(&mut img, false);
                img = imageops::resize(&img, device, device, imageops::FilterType::Lanczos3);
                premul(&mut img, true);
            }
            for p in img.pixels_mut() {
                p.0.swap(0, 2); // gpui wants BGRA
            }
            Arc::new(gpui::RenderImage::new(vec![image::Frame::new(img)]))
        })
        .clone()
}

/// The mark drawn at `size` logical px, sharp at the window's scale factor.
pub fn mark_img(size: f32) -> gpui::Img {
    png_img(MARK_PNG, size)
}

/// The Dock-icon avatar drawn at `size` logical px.
pub fn avatar_img(size: f32) -> gpui::Img {
    png_img(AVATAR_PNG, size)
}

fn png_img(src: &'static [u8], size: f32) -> gpui::Img {
    gpui::img(gpui::ImageSource::Custom(Arc::new(move |window, _| {
        let device = (size * window.scale_factor()).round().max(1.) as u32;
        Some(Ok(mark_at(src, device)))
    })))
}

gpui_kit_assets::icon_assets!(
    Extra,
    [
        GitBranch,
        ChevronsRight,
        Activity,
        Wrench,
        Clock,
        Sparkles,
        ChartBar,
        MessageSquare,
        Send,
        Webhook,
        Shield,
        Users,
        Layers,
        Database,
        GitCompare,
        Link,
    ]
);

/// The app's asset source: the default gpui-kit (Lucide) icon set plus the few icons of the
/// `cli.html` chrome that the default set lacks (embedded one by one, not the whole 7 MB catalogue).
#[derive(Clone, Copy, Debug, Default)]
pub struct Assets;

impl gpui::AssetSource for Assets {
    fn load(&self, path: &str) -> gpui::Result<Option<std::borrow::Cow<'static, [u8]>>> {
        match Extra.load(path)? {
            Some(b) => Ok(Some(b)),
            None => gpui_kit_assets::Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<gpui::SharedString>> {
        let mut v = gpui_kit_assets::Assets.list(path)?;
        v.extend(Extra.list(path)?);
        Ok(v)
    }
}

/// What a piece of text is: decides the family.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Role {
    /// Sidebars, titles, buttons, chat prose, labels.
    Chrome,
    /// Code, diff, files, tool commands, tokens.
    Code,
}

pub fn family(role: Role, code_font: &str) -> &str {
    match role {
        Role::Chrome => UI_FONT,
        Role::Code => code_font,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mark_is_a_png_and_embedded() {
        assert!(MARK_PNG.starts_with(b"\x89PNG"));
        assert!(MARK_PNG.len() > 1000);
    }

    #[test]
    fn mark_is_resampled_to_the_device_size_with_transparent_corners() {
        for d in [28u32, 64, 256] {
            let r = mark_at(MARK_PNG, d);
            let b = r.as_bytes(0).unwrap();
            assert_eq!(r.size(0).width.0 as u32, d);
            assert_eq!(b[3], 0, "corner alpha at {d}");
        }
    }

    #[test]
    fn avatar_icon_decodes_square_with_transparent_corners() {
        let img = image::load_from_memory(AVATAR_PNG).unwrap().into_rgba8();
        assert_eq!(img.dimensions(), (128, 128));
        assert_eq!(img.get_pixel(0, 0)[3], 0);
        assert_eq!(img.get_pixel(64, 64)[3], 255);
    }

    #[test]
    fn the_bundled_code_fonts_parse_and_declare_their_family() {
        let named = |f: &[u8], want: &str| {
            let face = ttf_parser::Face::parse(f, 0).expect("parses");
            face.names()
                .into_iter()
                .any(|n| n.name_id == 1 && n.to_string().as_deref() == Some(want))
        };
        assert!(CODE_FONT_FILES.iter().all(|f| named(f, CODE_FONT)));
        assert!(named(UI_METRICS_FONT_FILE, "Inter"));
    }

    #[test]
    fn the_code_face_advances_every_glyph_by_the_same_amount() {
        let face = ttf_parser::Face::parse(CODE_FONT_FILES[0], 0).expect("parses");
        let em = f32::from(face.units_per_em());
        for c in " ilW0m\u{2500}\u{2588}".chars() {
            let a = face
                .glyph_index(c)
                .and_then(|g| face.glyph_hor_advance(g))
                .unwrap_or_default();
            assert!(
                (f32::from(a) / em - CODE_EM).abs() < 1e-4,
                "{c:?}: {a} of {em}"
            );
        }
    }

    #[test]
    fn every_icon_the_shell_draws_loads() {
        use gpui::AssetSource as _;
        for name in crate::ui::ICONS {
            assert!(
                Assets.load(&format!("icons/{name}.svg")).unwrap().is_some(),
                "{name}"
            );
        }
    }

    #[test]
    fn chrome_is_the_system_face_and_code_is_the_chosen_mono() {
        assert_eq!(family(Role::Chrome, "x"), UI_FONT);
        assert_eq!(family(Role::Code, "x"), "x");
        assert_eq!(UI_FONT, ".SystemUIFont");
        assert_eq!(CODE_FONT, "OpenMono Nerd");
    }

    /// The estimate of [`text_w`] against the real shaper of this platform, at the size the app draws text.
    #[test]
    fn text_widths_match_the_shaped_text() {
        crate::text_test::shaped(|window, _| {
            for s in [
                "Synthesis 0123456789",
                "claude-sonnet working \u{2026}",
                "file explorer",
                "WWWW iiii mmmm",
            ] {
                let got = f32::from(crate::text_test::width(window, s, 12.5));
                let want = text_w(s, 12.5);
                assert!(
                    (got - want).abs() <= got * 0.04,
                    "{s}: shaped {got}, estimated {want}"
                );
            }
        });
    }
}
