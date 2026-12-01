//! Glyph rasterization.
//!
//! On macOS glyphs come from Core Text, so any installed font works by name
//! (including Nerd Fonts), missing glyphs fall back through the system
//! cascade, and colour emoji render in colour. A font given as a file path,
//! and every font on other platforms, goes through `fontdue` instead.

use anyhow::{anyhow, Result};
use fontdue::{Font, FontSettings};

/// A rasterized glyph as straight-alpha RGBA.
pub struct Raster {
    pub w: u32,
    pub h: u32,
    /// Offset of the bitmap's left edge from the pen position.
    pub left: f32,
    /// Distance from the baseline up to the bitmap's top edge.
    pub top: f32,
    pub rgba: Vec<u8>,
    /// Colour glyph (emoji): drawn as-is instead of tinted.
    pub color: bool,
}

#[derive(Clone, Copy)]
pub struct Metrics {
    pub cell_w: f32,
    pub cell_h: f32,
    pub baseline: f32,
}

/// Rendering choices that change how glyphs are rasterized.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct FontOptions {
    /// Use the bold / italic faces (otherwise the regular face stands in).
    pub bold: bool,
    pub italic: bool,
    pub antialias: bool,
    /// macOS stroke thickening; off gives thinner strokes.
    pub smoothing: bool,
}

/// Installed font families, for the settings window.
pub fn list_families(monospace_only: bool) -> Vec<String> {
    #[cfg(target_os = "macos")]
    {
        core::list_families(monospace_only)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = monospace_only;
        Vec::new()
    }
}

/// Style bit selecting the proportional interface font.
pub const UI: u8 = 4;

pub enum Fonts {
    #[cfg(target_os = "macos")]
    Core(core::CoreFonts),
    Due(DueFonts),
}

impl Fonts {
    /// `name` is a font name (PostScript or family) or a path to a font file.
    /// `px` sizes the terminal font, `ui_px` the interface font (style bit
    /// [`UI`]) used for tab titles.
    pub fn new(name: Option<&str>, px: f32, ui_px: f32, opts: FontOptions) -> Result<Fonts> {
        let is_path = name.is_some_and(|n| n.contains('/') || n.contains('\\'));
        #[cfg(target_os = "macos")]
        if !is_path {
            return Ok(Fonts::Core(core::CoreFonts::new(name, px, ui_px, opts)));
        }
        Ok(Fonts::Due(DueFonts::new(name.filter(|_| is_path), px, ui_px, opts)?))
    }

    /// (ascent, descent) of the interface font, in pixels.
    pub fn ui_metrics(&self) -> (f32, f32) {
        match self {
            #[cfg(target_os = "macos")]
            Fonts::Core(f) => f.ui_metrics(),
            Fonts::Due(f) => f.ui_metrics(),
        }
    }

    /// Horizontal advance of `c` in the interface font.
    pub fn ui_advance(&self, c: char) -> f32 {
        match self {
            #[cfg(target_os = "macos")]
            Fonts::Core(f) => f.ui_advance(c),
            Fonts::Due(f) => f.ui_advance(c),
        }
    }

    pub fn metrics(&self) -> Metrics {
        match self {
            #[cfg(target_os = "macos")]
            Fonts::Core(f) => f.metrics(),
            Fonts::Due(f) => f.metrics(),
        }
    }

    /// Shape a run of text in the given style, applying the font's
    /// ligatures and contextual alternates. Returns the glyph that starts at
    /// each character (`None` where a ligature has swallowed it), or `None`
    /// if shaping changes nothing or is not available.
    pub fn shape(&self, text: &str, style: u8) -> Option<Vec<Option<u16>>> {
        match self {
            #[cfg(target_os = "macos")]
            Fonts::Core(f) => f.shape(text, style),
            Fonts::Due(_) => None,
        }
    }

    /// Size of the ink of `text` set as a badge label at `px`, if this
    /// platform can draw one.
    pub fn label_size(&self, text: &str, px: f32) -> Option<(f32, f32)> {
        match self {
            #[cfg(target_os = "macos")]
            Fonts::Core(f) => f.label_size(text, px),
            Fonts::Due(_) => None,
        }
    }

    /// `text` as one picture in a bold interface font, white on clear.
    pub fn rasterize_label(&self, text: &str, px: f32) -> Option<Raster> {
        match self {
            #[cfg(target_os = "macos")]
            Fonts::Core(f) => f.rasterize_label(text, px),
            Fonts::Due(_) => None,
        }
    }

    /// Rasterize a glyph returned by [`Fonts::shape`].
    pub fn rasterize_glyph(&mut self, glyph: u16, style: u8) -> Option<Raster> {
        match self {
            #[cfg(target_os = "macos")]
            Fonts::Core(f) => f.rasterize_glyph(glyph, style),
            Fonts::Due(_) => None,
        }
    }

    /// Rasterize a whole grapheme cluster (a character with combining
    /// marks, or an emoji made of several code points) as one image.
    pub fn rasterize_cluster(&mut self, text: &str, style: u8) -> Option<Raster> {
        match self {
            #[cfg(target_os = "macos")]
            Fonts::Core(f) => f.rasterize_cluster(text, style),
            // Without a shaping engine, the first code point stands in.
            Fonts::Due(f) => f.rasterize(text.chars().next()?, style),
        }
    }

    /// Rasterize `c` in the given style (bit 0 bold, bit 1 italic).
    pub fn rasterize(&mut self, c: char, style: u8) -> Option<Raster> {
        match self {
            #[cfg(target_os = "macos")]
            Fonts::Core(f) => f.rasterize(c, style),
            Fonts::Due(f) => f.rasterize(c, style),
        }
    }
}

// ---- Core Text ----------------------------------------------------------

#[cfg(target_os = "macos")]
pub mod core {
    use super::{FontOptions, Metrics, Raster};
    use core_foundation::attributed_string::CFMutableAttributedString;
    use core_foundation::base::{CFRange, TCFType};
    use core_foundation::string::{CFString, CFStringRef};
    use core_graphics::base::kCGImageAlphaPremultipliedLast;
    use core_graphics::color_space::CGColorSpace;
    use core_graphics::context::CGContext;
    use core_graphics::geometry::{CGPoint, CGRect, CGSize};
    use core_text::font::{self as ct, CTFont, CTFontRef};
    use core_text::line::CTLine;
    use core_text::string_attributes::kCTFontAttributeName;
    use core_text::font_descriptor::{
        kCTFontBoldTrait, kCTFontColorGlyphsTrait, kCTFontItalicTrait, kCTFontMonoSpaceTrait,
        kCTFontOrientationDefault,
    };

    #[link(name = "CoreText", kind = "framework")]
    extern "C" {
        fn CTFontCreateForString(font: CTFontRef, string: CFStringRef, range: CFRange) -> CTFontRef;
        fn CTFontCreateUIFontForLanguage(ui_type: u32, size: f64, language: CFStringRef) -> CTFontRef;
    }

    const DEFAULT_FONT: &str = "Menlo-Regular";

    pub struct CoreFonts {
        /// Regular, bold, italic, bold-italic.
        faces: [CTFont; 4],
        /// The system interface font (San Francisco).
        ui: CTFont,
        opts: FontOptions,
    }

    fn ui_font(px: f32) -> CTFont {
        const SYSTEM: u32 = 2; // kCTFontUIFontSystem
        unsafe {
            let raw = CTFontCreateUIFontForLanguage(SYSTEM, px as f64, std::ptr::null());
            if raw.is_null() {
                ct::new_from_name("Helvetica", px as f64).expect("system font")
            } else {
                CTFont::wrap_under_create_rule(raw)
            }
        }
    }

    fn load(name: &str, px: f32) -> Option<CTFont> {
        let font = ct::new_from_name(name, px as f64).ok()?;
        // Core Text silently substitutes a default font for unknown names.
        let wanted = name.to_lowercase();
        let matches = font.postscript_name().to_lowercase() == wanted
            || font.family_name().to_lowercase() == wanted
            || font.display_name().to_lowercase() == wanted;
        matches.then_some(font)
    }

    pub fn list_families(monospace_only: bool) -> Vec<String> {
        let mut names: Vec<String> = core_text::font_collection::get_family_names()
            .iter()
            .map(|name| name.to_string())
            .filter(|name| !name.starts_with('.'))
            .filter(|name| {
                !monospace_only
                    || ct::new_from_name(name, 12.0)
                        .is_ok_and(|f| f.symbolic_traits() & kCTFontMonoSpaceTrait != 0)
            })
            .collect();
        names.sort_by_key(|n| n.to_lowercase());
        names.dedup();
        names
    }

    fn faces(regular: CTFont, opts: FontOptions) -> [CTFont; 4] {
        let variant = |bold: bool, italic: bool| {
            let mut traits = 0;
            if bold && opts.bold {
                traits |= kCTFontBoldTrait;
            }
            if italic && opts.italic {
                traits |= kCTFontItalicTrait;
            }
            if traits == 0 {
                return regular.clone();
            }
            regular.clone_with_symbolic_traits(traits, traits).unwrap_or_else(|| regular.clone())
        };
        let bold = variant(true, false);
        let italic = variant(false, true);
        let bold_italic = variant(true, true);
        [regular, bold, italic, bold_italic]
    }

    impl CoreFonts {
        pub fn new(name: Option<&str>, px: f32, ui_px: f32, opts: FontOptions) -> CoreFonts {
            let regular = name
                .and_then(|n| {
                    let font = load(n, px);
                    if font.is_none() {
                        eprintln!("zero: font {n:?} not found, using {DEFAULT_FONT}");
                    }
                    font
                })
                .or_else(|| load(DEFAULT_FONT, px))
                .unwrap_or_else(|| ct::new_from_name(DEFAULT_FONT, px as f64).expect("system font"));
            CoreFonts { faces: faces(regular, opts), ui: ui_font(ui_px), opts }
        }

        pub fn ui_metrics(&self) -> (f32, f32) {
            (self.ui.ascent() as f32, self.ui.descent() as f32)
        }

        pub fn ui_advance(&self, c: char) -> f32 {
            let Some((font, glyph)) = self.resolve(c, super::UI) else {
                return self.ui.pt_size() as f32 * 0.5;
            };
            let mut size = CGSize::new(0.0, 0.0);
            unsafe {
                font.get_advances_for_glyphs(kCTFontOrientationDefault, &glyph, &mut size, 1) as f32
            }
        }

        /// The font and glyph that draw `c`: the styled face if it has the
        /// character, otherwise whichever installed font the system suggests.
        fn resolve(&self, c: char, style: u8) -> Option<(CTFont, u16)> {
            let base = if style & super::UI != 0 { &self.ui } else { &self.faces[style as usize & 3] };
            if let Some(glyph) = glyph_for(base, c) {
                return Some((base.clone(), glyph));
            }
            let text = CFString::new(c.encode_utf8(&mut [0; 4]));
            let range = CFRange::init(0, c.len_utf16() as isize);
            let font = unsafe {
                let raw = CTFontCreateForString(
                    base.as_concrete_TypeRef(),
                    text.as_concrete_TypeRef(),
                    range,
                );
                if raw.is_null() {
                    return None;
                }
                CTFont::wrap_under_create_rule(raw)
            };
            if font.postscript_name() == "LastResort" {
                return None;
            }
            let glyph = glyph_for(&font, c)?;
            Some((font, glyph))
        }

        pub fn metrics(&self) -> Metrics {
            let font = &self.faces[0];
            let (ascent, descent, leading) = (font.ascent(), font.descent(), font.leading());
            let advance = glyph_for(font, 'M')
                .map(|g| unsafe {
                    let mut size = CGSize::new(0.0, 0.0);
                    font.get_advances_for_glyphs(kCTFontOrientationDefault, &g, &mut size, 1)
                })
                .unwrap_or(font.pt_size() * 0.6);
            Metrics {
                cell_w: (advance.round() as f32).max(1.0),
                cell_h: ((ascent + descent + leading).ceil() as f32).max(1.0),
                baseline: (ascent + leading / 2.0).round() as f32,
            }
        }

        /// Lay `text` out with the styled face and report the glyph that
        /// starts at each character. Only fonts with ligatures or contextual
        /// alternates give anything different from one plain glyph per
        /// character, in which case this is `None`.
        pub fn shape(&self, text: &str, style: u8) -> Option<Vec<Option<u16>>> {
            let font = &self.faces[style as usize & 3];
            // Shaping must stay inside this font: no fallback fonts.
            let plain: Vec<u16> = text.chars().map(|c| glyph_for(font, c)).collect::<Option<_>>()?;
            if text.chars().any(|c| c.len_utf16() != 1) {
                return None;
            }
            let mut string = CFMutableAttributedString::new();
            string.replace_str(&CFString::new(text), CFRange::init(0, 0));
            let range = CFRange::init(0, plain.len() as isize);
            unsafe { string.set_attribute(range, kCTFontAttributeName, font) };
            let line = CTLine::new_with_attributed_string(string.as_concrete_TypeRef());

            let mut shaped: Vec<Option<u16>> = vec![None; plain.len()];
            for run in line.glyph_runs().iter() {
                let (glyphs, indices) = (run.glyphs(), run.string_indices());
                for (glyph, index) in glyphs.iter().zip(indices.iter()) {
                    *shaped.get_mut(*index as usize)? = Some(*glyph);
                }
            }
            let unchanged = shaped.iter().zip(&plain).all(|(s, p)| *s == Some(*p));
            (!unchanged).then_some(shaped)
        }

        pub fn rasterize_glyph(&mut self, glyph: u16, style: u8) -> Option<Raster> {
            let font = self.faces[style as usize & 3].clone();
            self.draw(&font, glyph)
        }

        pub fn rasterize(&mut self, c: char, style: u8) -> Option<Raster> {
            let (font, glyph) = self.resolve(c, style)?;
            self.draw(&font, glyph)
        }

        /// Lay the cluster out as a line of text, letting Core Text place
        /// the marks and pick fonts (the emoji font for emoji), and draw
        /// the result into one bitmap.
        pub fn rasterize_cluster(&mut self, text: &str, style: u8) -> Option<Raster> {
            let font = &self.faces[style as usize & 3];
            let mut string = CFMutableAttributedString::new();
            string.replace_str(&CFString::new(text), CFRange::init(0, 0));
            let range = CFRange::init(0, text.encode_utf16().count() as isize);
            unsafe { string.set_attribute(range, kCTFontAttributeName, font) };
            let line = CTLine::new_with_attributed_string(string.as_concrete_TypeRef());

            let measure = CGContext::create_bitmap_context(
                None,
                1,
                1,
                8,
                4,
                &CGColorSpace::create_device_rgb(),
                kCGImageAlphaPremultipliedLast,
            );
            measure.set_text_position(0.0, 0.0);
            let bounds = line.get_image_bounds(&measure);
            // Colour if any part of it comes from a colour font.
            let color = line.glyph_runs().iter().any(|run| {
                run.attributes()
                    .and_then(|attrs| attrs.find(unsafe { CFString::wrap_under_get_rule(kCTFontAttributeName) }).map(|f| f.clone()))
                    .and_then(|f| f.downcast::<CTFont>())
                    .is_some_and(|f| f.symbolic_traits() & kCTFontColorGlyphsTrait != 0)
            });
            self.render(bounds, color, |ctx, x, y| {
                ctx.set_text_position(x, y);
                line.draw(ctx);
            })
        }

        fn draw(&self, font: &CTFont, glyph: u16) -> Option<Raster> {
            let color = font.symbolic_traits() & kCTFontColorGlyphsTrait != 0;
            let bounds = font.get_bounding_rects_for_glyphs(kCTFontOrientationDefault, &[glyph]);
            self.render(bounds, color, |ctx, x, y| {
                font.draw_glyphs(&[glyph], &[CGPoint::new(x, y)], ctx.clone());
            })
        }

        /// Draw something with the given bounds (relative to the pen) into a
        /// bitmap. `paint` receives the context and where the pen goes.
        fn render(&self, bounds: CGRect, color: bool, paint: impl FnOnce(&CGContext, f64, f64)) -> Option<Raster> {
            self.render_within(1024, bounds, color, paint)
        }

        /// A line of `text` in the bold interface font at `px`, for a badge.
        fn label_line(text: &str, px: f32) -> CTLine {
            const EMPHASIZED: u32 = 3; // kCTFontUIFontEmphasizedSystem
            let font = unsafe {
                let raw = CTFontCreateUIFontForLanguage(EMPHASIZED, px as f64, std::ptr::null());
                if raw.is_null() {
                    ui_font(px)
                } else {
                    CTFont::wrap_under_create_rule(raw)
                }
            };
            let mut string = CFMutableAttributedString::new();
            string.replace_str(&CFString::new(text), CFRange::init(0, 0));
            let range = CFRange::init(0, text.encode_utf16().count() as isize);
            unsafe { string.set_attribute(range, kCTFontAttributeName, &font) };
            CTLine::new_with_attributed_string(string.as_concrete_TypeRef())
        }

        fn label_bounds(line: &CTLine) -> CGRect {
            let measure = CGContext::create_bitmap_context(
                None,
                1,
                1,
                8,
                4,
                &CGColorSpace::create_device_rgb(),
                kCGImageAlphaPremultipliedLast,
            );
            measure.set_text_position(0.0, 0.0);
            line.get_image_bounds(&measure)
        }

        /// Width and height of the ink of `text` set as a label at `px`.
        pub fn label_size(&self, text: &str, px: f32) -> Option<(f32, f32)> {
            let bounds = Self::label_bounds(&Self::label_line(text, px));
            (bounds.size.width > 0.0 && bounds.size.height > 0.0)
                .then_some((bounds.size.width as f32, bounds.size.height as f32))
        }

        /// `text` as one white-on-clear picture, in the bold interface font.
        pub fn rasterize_label(&self, text: &str, px: f32) -> Option<Raster> {
            let line = Self::label_line(text, px);
            let bounds = Self::label_bounds(&line);
            self.render_within(4096, bounds, false, |ctx, x, y| {
                ctx.set_text_position(x, y);
                line.draw(ctx);
            })
        }

        fn render_within(
            &self,
            limit: usize,
            bounds: CGRect,
            color: bool,
            paint: impl FnOnce(&CGContext, f64, f64),
        ) -> Option<Raster> {
            if bounds.size.width <= 0.0 || bounds.size.height <= 0.0 {
                return None;
            }
            // One pixel of margin so anti-aliased edges are never clipped.
            let x0 = bounds.origin.x.floor() - 1.0;
            let y0 = bounds.origin.y.floor() - 1.0;
            let w = ((bounds.origin.x + bounds.size.width).ceil() + 1.0 - x0) as usize;
            let h = ((bounds.origin.y + bounds.size.height).ceil() + 1.0 - y0) as usize;
            if w == 0 || h == 0 || w > limit || h > limit {
                return None;
            }

            let mut ctx = CGContext::create_bitmap_context(
                None,
                w,
                h,
                8,
                w * 4,
                &CGColorSpace::create_device_rgb(),
                kCGImageAlphaPremultipliedLast,
            );
            ctx.clear_rect(CGRect::new(&CGPoint::new(0.0, 0.0), &CGSize::new(w as f64, h as f64)));
            ctx.set_should_antialias(self.opts.antialias);
            ctx.set_allows_font_smoothing(self.opts.smoothing);
            ctx.set_should_smooth_fonts(self.opts.smoothing);
            ctx.set_rgb_fill_color(1.0, 1.0, 1.0, 1.0);
            paint(&ctx, -x0, -y0);

            let stride = ctx.bytes_per_row();
            let data = ctx.data();
            let mut rgba = Vec::with_capacity(w * h * 4);
            for row in 0..h {
                for px in data[row * stride..row * stride + w * 4].chunks_exact(4) {
                    let a = px[3];
                    if !color {
                        rgba.extend_from_slice(&[255, 255, 255, a]);
                    } else if a == 0 {
                        rgba.extend_from_slice(&[0, 0, 0, 0]);
                    } else {
                        // Core Graphics premultiplies; the atlas is straight alpha.
                        let un = |v: u8| ((v as u32 * 255 + a as u32 / 2) / a as u32).min(255) as u8;
                        rgba.extend_from_slice(&[un(px[0]), un(px[1]), un(px[2]), a]);
                    }
                }
            }
            Some(Raster {
                w: w as u32,
                h: h as u32,
                left: x0 as f32,
                top: (y0 + h as f64) as f32,
                rgba,
                color,
            })
        }
    }

    fn glyph_for(font: &CTFont, c: char) -> Option<u16> {
        let mut units = [0u16; 2];
        let units = c.encode_utf16(&mut units);
        let mut glyphs = [0u16; 2];
        let ok = unsafe {
            font.get_glyphs_for_characters(
                units.as_ptr(),
                glyphs.as_mut_ptr(),
                units.len() as isize,
            )
        };
        (ok && glyphs[0] != 0).then_some(glyphs[0])
    }
}

// ---- fontdue ------------------------------------------------------------

const FONT_CANDIDATES: &[&str] = &[
    "/System/Library/Fonts/Menlo.ttc",
    "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
    "/usr/share/fonts/TTF/DejaVuSansMono.ttf",
    "/usr/share/fonts/truetype/liberation/LiberationMono-Regular.ttf",
    "C:\\Windows\\Fonts\\consola.ttf",
];

const FALLBACK_CANDIDATES: &[&str] = &[
    "/System/Library/Fonts/Apple Symbols.ttf",
    "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
    "/usr/share/fonts/truetype/noto/NotoSansMono-Regular.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
];

pub struct DueFonts {
    faces: Vec<Font>,
    /// Face index for each style.
    style_face: [usize; 4],
    fallbacks: Option<Vec<Font>>,
    px: f32,
    ui_px: f32,
}

impl DueFonts {
    fn new(path: Option<&str>, px: f32, ui_px: f32, opts: FontOptions) -> Result<DueFonts> {
        for path in path.into_iter().chain(FONT_CANDIDATES.iter().copied()) {
            let Ok(data) = std::fs::read(path) else { continue };
            let mut faces = Vec::new();
            for index in 0..8 {
                let settings =
                    FontSettings { collection_index: index, scale: px, ..Default::default() };
                let Ok(font) = Font::from_bytes(data.as_slice(), settings) else { break };
                faces.push(font);
                if !path.ends_with(".ttc") {
                    break;
                }
            }
            if !faces.is_empty() {
                // Collections conventionally order faces Regular, Bold,
                // Italic, Bold Italic (true for Menlo).
                let mut style_face = [0; 4];
                if faces.len() >= 4 {
                    for (style, slot) in style_face.iter_mut().enumerate() {
                        let bold = style & 1 != 0 && opts.bold;
                        let italic = style & 2 != 0 && opts.italic;
                        *slot = bold as usize | (italic as usize) << 1;
                    }
                }
                return Ok(DueFonts { faces, style_face, fallbacks: None, px, ui_px });
            }
        }
        Err(anyhow!("no usable monospace font found; set `font` to a .ttf/.ttc path"))
    }

    fn metrics(&self) -> Metrics {
        let face = &self.faces[0];
        let (ascent, descent, gap) = match face.horizontal_line_metrics(self.px) {
            Some(m) => (m.ascent, m.descent, m.line_gap),
            None => (self.px * 0.8, -self.px * 0.2, 0.0),
        };
        Metrics {
            cell_w: face.metrics('M', self.px).advance_width.round().max(1.0),
            cell_h: (ascent - descent + gap).ceil().max(1.0),
            baseline: (ascent + gap / 2.0).round(),
        }
    }

    // There is no separate interface font here: the regular face stands in.
    fn ui_metrics(&self) -> (f32, f32) {
        match self.faces[0].horizontal_line_metrics(self.ui_px) {
            Some(m) => (m.ascent, -m.descent),
            None => (self.ui_px * 0.8, self.ui_px * 0.2),
        }
    }

    fn ui_advance(&self, c: char) -> f32 {
        self.faces[0].metrics(c, self.ui_px).advance_width
    }

    fn rasterize(&mut self, c: char, style: u8) -> Option<Raster> {
        let ui = style & UI != 0;
        let px = if ui { self.ui_px } else { self.px };
        let face = &self.faces[if ui { 0 } else { self.style_face[style as usize & 3] }];
        let (m, bitmap) = if face.lookup_glyph_index(c) != 0 {
            face.rasterize(c, px)
        } else {
            let fallbacks = self.fallbacks.get_or_insert_with(|| {
                FALLBACK_CANDIDATES
                    .iter()
                    .filter_map(|path| {
                        let data = std::fs::read(path).ok()?;
                        let settings = FontSettings { scale: px, ..Default::default() };
                        Font::from_bytes(data.as_slice(), settings).ok()
                    })
                    .collect()
            });
            fallbacks.iter().find(|f| f.lookup_glyph_index(c) != 0)?.rasterize(c, px)
        };
        if m.width == 0 || m.height == 0 {
            return None;
        }
        Some(Raster {
            w: m.width as u32,
            h: m.height as u32,
            left: m.xmin as f32,
            top: (m.ymin + m.height as i32) as f32,
            rgba: bitmap.iter().flat_map(|&a| [255, 255, 255, a]).collect(),
            color: false,
        })
    }
}
