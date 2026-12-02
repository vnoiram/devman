//! egui's bundled fonts have no Japanese glyphs; borrow a system CJK font.

use eframe::egui::{self, FontData, FontDefinitions, FontFamily};

const CANDIDATES: &[&str] = &[
    // Windows (Meiryo UI renders more cleanly than Yu Gothic at small sizes)
    r"C:\Windows\Fonts\meiryo.ttc",
    r"C:\Windows\Fonts\YuGothM.ttc",
    r"C:\Windows\Fonts\msgothic.ttc",
    // Linux
    "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/TTF/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/ipa-gothic/ipag.ttf",
    // macOS
    "/System/Library/Fonts/ヒラギノ角ゴシック W3.ttc",
];

/// Add the first available system CJK font as a fallback for all families.
/// Returns the path used, if any.
pub fn install_cjk_font(ctx: &egui::Context) -> Option<String> {
    // `DEVMAN_FONT=<path>` overrides the search.
    let custom = std::env::var("DEVMAN_FONT").ok();
    let candidates = custom.iter().map(|s| s.as_str()).chain(CANDIDATES.iter().copied());
    for path in candidates {
        let Ok(bytes) = std::fs::read(path) else { continue };
        let mut fonts = FontDefinitions::default();
        fonts.font_data.insert("cjk".into(), std::sync::Arc::new(FontData::from_owned(bytes)));
        for family in [FontFamily::Proportional, FontFamily::Monospace] {
            // Put it first so Latin text uses the same face (egui's default Latin font is thin
            // and looks mismatched next to Japanese glyphs).
            fonts.families.entry(family).or_default().insert(0, "cjk".into());
        }
        ctx.set_fonts(fonts);
        return Some(path.to_string());
    }
    None
}
