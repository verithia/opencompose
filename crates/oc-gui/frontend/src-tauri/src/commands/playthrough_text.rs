//! Unicode text shaping, glyph rasterization, and caching for playthrough video.
//!
//! Uses `cosmic-text` (`harfrust` + `skrifa` + `swash` + `fontdb`) for real
//! system-font shaping across Latin, accented/combining marks, CJK, Japanese,
//! and emoji, paired with a grapheme-safe truncation pass and a distinct
//! Unicode codepoint hex-pill fallback when a headless host lacks a font for
//! a glyph. Static labels are shaped and rasterized once into a cache so
//! scrolling previews do zero text shaping per frame.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use cosmic_text::{
    Attrs, Buffer, Family, FontSystem, Metrics, Shaping, SwashCache, SwashContent, Wrap,
};
use unicode_segmentation::UnicodeSegmentation;

/// Shared system font database loaded once per process so creating renderers
/// does not rescan system font directories on every export or test.
fn shared_font_system() -> &'static Mutex<FontSystem> {
    static FONT_SYSTEM: OnceLock<Mutex<FontSystem>> = OnceLock::new();
    FONT_SYSTEM.get_or_init(|| Mutex::new(FontSystem::new()))
}

#[derive(Debug, Clone)]
pub(super) struct RasterizedLabel {
    pub width: usize,
    pub height: usize,
    /// Premultiplied-ready RGBA pixels (`r, g, b, a`); when `tinted` is true
    /// `a` carries monochrome coverage and RGB is overridden by the draw color.
    /// When `tinted` is false (e.g. color emoji), RGB carries the glyph's own
    /// color blended by `a`.
    pixels: Vec<GlyphPixel>,
}

#[derive(Debug, Clone, Copy)]
struct GlyphPixel {
    r: u8,
    g: u8,
    b: u8,
    a: u8,
    tinted: bool,
}

impl RasterizedLabel {
    fn empty(height: usize) -> Self {
        Self {
            width: 0,
            height,
            pixels: Vec::new(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn blit_onto(
        &self,
        dst: &mut [u8],
        dst_w: usize,
        dst_h: usize,
        dst_x: usize,
        dst_y: usize,
        max_blit_w: usize,
        color: [u8; 3],
    ) {
        if self.width == 0 || self.height == 0 || max_blit_w == 0 {
            return;
        }
        let max_y = self.height.min(dst_h.saturating_sub(dst_y));
        let max_x = self.width.min(max_blit_w).min(dst_w.saturating_sub(dst_x));
        for py in 0..max_y {
            let src_row = py * self.width;
            let dst_row = (dst_y + py) * dst_w * 3;
            for px in 0..max_x {
                let p = self.pixels[src_row + px];
                if p.a == 0 {
                    continue;
                }
                let idx = dst_row + (dst_x + px) * 3;
                let (sr, sg, sb) = if p.tinted {
                    (color[0], color[1], color[2])
                } else {
                    (p.r, p.g, p.b)
                };
                if p.a == 255 {
                    dst[idx] = sr;
                    dst[idx + 1] = sg;
                    dst[idx + 2] = sb;
                } else {
                    let alpha = u16::from(p.a);
                    let inv = 255 - alpha;
                    dst[idx] = ((u16::from(sr) * alpha + u16::from(dst[idx]) * inv) / 255) as u8;
                    dst[idx + 1] =
                        ((u16::from(sg) * alpha + u16::from(dst[idx + 1]) * inv) / 255) as u8;
                    dst[idx + 2] =
                        ((u16::from(sb) * alpha + u16::from(dst[idx + 2]) * inv) / 255) as u8;
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CacheKey {
    text: String,
    font_size_px: u16,
    max_width: u16,
}

pub(super) struct TextRenderer {
    swash: SwashCache,
    labels: HashMap<CacheKey, RasterizedLabel>,
    ascii_glyphs: HashMap<(char, u16), RasterizedLabel>,
    shape_calls: usize,
}

impl TextRenderer {
    pub(super) fn new() -> Self {
        Self {
            swash: SwashCache::new(),
            labels: HashMap::new(),
            ascii_glyphs: HashMap::new(),
            shape_calls: 0,
        }
    }

    /// Number of full text-shaping operations performed (excludes cache hits).
    #[cfg(test)]
    pub(super) fn shape_calls(&self) -> usize {
        self.shape_calls
    }

    /// Rasterize (or retrieve from cache) a single-line Unicode label truncated
    /// cleanly on grapheme-cluster boundaries to fit within `max_width` pixels.
    pub(super) fn rasterize_label(
        &mut self,
        text: &str,
        font_size_px: u16,
        max_width: usize,
    ) -> &RasterizedLabel {
        let clamped_w = max_width.min(u16::MAX as usize) as u16;
        let key = CacheKey {
            text: text.to_string(),
            font_size_px,
            max_width: clamped_w,
        };
        if !self.labels.contains_key(&key) {
            self.shape_calls += 1;
            let label = self.shape_and_rasterize(text, font_size_px, max_width);
            self.labels.insert(key.clone(), label);
        }
        &self.labels[&key]
    }

    /// Draw a cached Unicode label onto an RGB24 buffer.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_label(
        &mut self,
        dst: &mut [u8],
        dst_w: usize,
        dst_h: usize,
        x: usize,
        y: usize,
        text: &str,
        font_size_px: u16,
        max_width: usize,
        color: [u8; 3],
    ) {
        self.draw_label_clipped(
            dst,
            dst_w,
            dst_h,
            x,
            y,
            text,
            font_size_px,
            max_width,
            max_width,
            color,
        );
    }

    /// Draw a Unicode label shaped once at `fit_width` and clipped at blit time
    /// to `clip_width`, avoiding cache misses when clips scroll past edges.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_label_clipped(
        &mut self,
        dst: &mut [u8],
        dst_w: usize,
        dst_h: usize,
        x: usize,
        y: usize,
        text: &str,
        font_size_px: u16,
        fit_width: usize,
        clip_width: usize,
        color: [u8; 3],
    ) {
        if fit_width == 0 || clip_width == 0 || text.is_empty() || x >= dst_w || y >= dst_h {
            return;
        }
        let label = self.rasterize_label(text, font_size_px, fit_width);
        label.blit_onto(dst, dst_w, dst_h, x, y, clip_width, color);
    }

    /// Draw dynamic ASCII readout text (timecode, bar:beat) using pre-cached
    /// individual ASCII glyph bitmaps so per-frame updates perform zero shaping.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_dynamic_ascii(
        &mut self,
        dst: &mut [u8],
        dst_w: usize,
        dst_h: usize,
        mut x: usize,
        y: usize,
        text: &str,
        font_size_px: u16,
        color: [u8; 3],
    ) {
        for ch in text.chars() {
            if x >= dst_w {
                break;
            }
            if ch == ' ' {
                x += usize::from(font_size_px).div_ceil(3).max(4);
                continue;
            }
            let key = (ch, font_size_px);
            if !self.ascii_glyphs.contains_key(&key) {
                let mut single = [0u8; 4];
                let s = ch.encode_utf8(&mut single);
                let glyph =
                    self.shape_and_rasterize(s, font_size_px, usize::from(font_size_px) * 2);
                self.ascii_glyphs.insert(key, glyph);
            }
            let glyph = &self.ascii_glyphs[&key];
            glyph.blit_onto(dst, dst_w, dst_h, x, y, glyph.width, color);
            x += glyph.width.max(usize::from(font_size_px) / 2) + 1;
        }
    }

    /// Approximate rendered width of a dynamic ASCII readout string.
    pub(super) fn measure_dynamic_ascii(&mut self, text: &str, font_size_px: u16) -> usize {
        let mut total = 0usize;
        for ch in text.chars() {
            if ch == ' ' {
                total += usize::from(font_size_px).div_ceil(3).max(4);
                continue;
            }
            let key = (ch, font_size_px);
            if !self.ascii_glyphs.contains_key(&key) {
                let mut single = [0u8; 4];
                let s = ch.encode_utf8(&mut single);
                let glyph =
                    self.shape_and_rasterize(s, font_size_px, usize::from(font_size_px) * 2);
                self.ascii_glyphs.insert(key, glyph);
            }
            let glyph = &self.ascii_glyphs[&key];
            total += glyph.width.max(usize::from(font_size_px) / 2) + 1;
        }
        total
    }

    fn shape_and_rasterize(
        &mut self,
        raw_text: &str,
        font_size_px: u16,
        max_width: usize,
    ) -> RasterizedLabel {
        let font_size = f32::from(font_size_px.max(8));
        let line_height = (font_size * 1.25).ceil();
        let height = line_height as usize;
        if raw_text.is_empty() || max_width == 0 {
            return RasterizedLabel::empty(height);
        }

        // Collapse control characters / newlines to single spaces so labels
        // stay strictly single-line.
        let sanitized: String = raw_text
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();

        let mut font_system = shared_font_system()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let has_system_fonts = !font_system.db().is_empty();
        if !has_system_fonts {
            return rasterize_fallback_line(&sanitized, font_size_px, max_width, height);
        }

        let metrics = Metrics::new(font_size, line_height);
        let attrs = Attrs::new().family(Family::SansSerif);

        // Fit within `max_width` cleanly at grapheme-cluster boundaries so
        // combining marks (e.g. `Cafe\u{0301}`) and multi-byte UTF-8 are never split.
        let fitted = fit_graphemes(
            &mut font_system,
            &sanitized,
            metrics,
            &attrs,
            max_width as f32,
        );
        if fitted.is_empty() {
            return RasterizedLabel::empty(height);
        }

        let mut buffer = Buffer::new(&mut font_system, metrics);
        buffer.set_wrap(Wrap::None);
        buffer.set_size(None, Some(line_height * 2.0));
        buffer.set_text(&fitted, &attrs, Shaping::Advanced, None);
        buffer.shape_until_scroll(&mut font_system, false);

        let mut line_w = 0usize;
        for run in buffer.layout_runs() {
            let run_w = run.line_w.ceil().max(0.0) as usize;
            line_w = line_w.max(run_w);
            for glyph in run.glyphs {
                let end = (glyph.x + glyph.w).ceil().max(0.0) as usize;
                line_w = line_w.max(end);
            }
        }
        let width = line_w.min(max_width).max(1);
        let mut pixels = vec![
            GlyphPixel {
                r: 0,
                g: 0,
                b: 0,
                a: 0,
                tinted: true,
            };
            width * height
        ];

        for run in buffer.layout_runs() {
            let baseline = run.line_y;
            for glyph in run.glyphs {
                let physical = glyph.physical((0.0, baseline), 1.0);
                let cluster = run.text.get(glyph.start..glyph.end).unwrap_or("");
                let is_whitespace = cluster.chars().all(char::is_whitespace);
                let missing = glyph.glyph_id == 0 && !is_whitespace;
                let image = if missing {
                    None
                } else {
                    self.swash
                        .get_image(&mut font_system, physical.cache_key)
                        .as_ref()
                };

                if let Some(img) = image
                    && img.placement.width > 0
                    && img.placement.height > 0
                {
                    let gx0 = physical.x + img.placement.left;
                    let gy0 = physical.y - img.placement.top;
                    let gw = img.placement.width as usize;
                    let gh = img.placement.height as usize;
                    for row in 0..gh {
                        let py = gy0 + row as i32;
                        if py < 0 || py >= height as i32 {
                            continue;
                        }
                        for col in 0..gw {
                            let px = gx0 + col as i32;
                            if px < 0 || px >= width as i32 {
                                continue;
                            }
                            let dst_idx = py as usize * width + px as usize;
                            match img.content {
                                SwashContent::Mask => {
                                    let alpha = img.data[row * gw + col];
                                    if alpha > pixels[dst_idx].a {
                                        pixels[dst_idx] = GlyphPixel {
                                            r: 255,
                                            g: 255,
                                            b: 255,
                                            a: alpha,
                                            tinted: true,
                                        };
                                    }
                                }
                                SwashContent::SubpixelMask => {
                                    let s = (row * gw + col) * 4;
                                    let alpha = ((u16::from(img.data[s])
                                        + u16::from(img.data[s + 1])
                                        + u16::from(img.data[s + 2]))
                                        / 3) as u8;
                                    if alpha > pixels[dst_idx].a {
                                        pixels[dst_idx] = GlyphPixel {
                                            r: 255,
                                            g: 255,
                                            b: 255,
                                            a: alpha,
                                            tinted: true,
                                        };
                                    }
                                }
                                SwashContent::Color => {
                                    let s = (row * gw + col) * 4;
                                    let alpha = img.data[s + 3];
                                    if alpha > pixels[dst_idx].a {
                                        pixels[dst_idx] = GlyphPixel {
                                            r: img.data[s],
                                            g: img.data[s + 1],
                                            b: img.data[s + 2],
                                            a: alpha,
                                            tinted: false,
                                        };
                                    }
                                }
                            }
                        }
                    }
                } else if !is_whitespace && let Some(first_ch) = cluster.chars().next() {
                    // System fonts lacked an outline for this codepoint (for
                    // instance, CJK or emoji on a headless container without
                    // CJK/emoji fonts). Draw a distinct codepoint hex pill so
                    // different characters never collapse into identical boxes.
                    let x0 = glyph.x.round().max(0.0) as usize;
                    let y0 = height.saturating_sub(11) / 2;
                    draw_codepoint_fallback(&mut pixels, width, height, x0, y0, first_ch);
                }
            }
        }

        RasterizedLabel {
            width,
            height,
            pixels,
        }
    }
}

fn measure_width(
    font_system: &mut FontSystem,
    text: &str,
    metrics: Metrics,
    attrs: &Attrs<'_>,
) -> f32 {
    if text.is_empty() {
        return 0.0;
    }
    let mut buffer = Buffer::new(font_system, metrics);
    buffer.set_wrap(Wrap::None);
    buffer.set_size(None, Some(metrics.line_height * 2.0));
    buffer.set_text(text, attrs, Shaping::Advanced, None);
    buffer.shape_until_scroll(font_system, false);
    buffer
        .layout_runs()
        .map(|run| run.line_w)
        .fold(0.0f32, f32::max)
}

fn fit_graphemes(
    font_system: &mut FontSystem,
    text: &str,
    metrics: Metrics,
    attrs: &Attrs<'_>,
    max_width: f32,
) -> String {
    if measure_width(font_system, text, metrics, attrs) <= max_width {
        return text.to_string();
    }
    let graphemes: Vec<&str> = text.graphemes(true).collect();
    if graphemes.is_empty() {
        return String::new();
    }
    let ellipsis = "…";
    let ellipsis_w = measure_width(font_system, ellipsis, metrics, attrs);
    if ellipsis_w > max_width {
        return String::new();
    }
    let mut lo = 0usize;
    let mut hi = graphemes.len();
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        let mut candidate: String = graphemes[..mid].concat();
        candidate.push_str(ellipsis);
        if measure_width(font_system, &candidate, metrics, attrs) <= max_width {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    if lo == 0 {
        return ellipsis.to_string();
    }
    let mut out: String = graphemes[..lo].concat();
    out.push_str(ellipsis);
    out
}

pub(super) fn rasterize_fallback_line(
    text: &str,
    font_size_px: u16,
    max_width: usize,
    height: usize,
) -> RasterizedLabel {
    let scale = if font_size_px >= 14 { 2 } else { 1 };
    let ascii_adv = 6 * scale;
    let hex_adv = 10usize;
    let mut cursor = 0usize;
    let mut items: Vec<(usize, char)> = Vec::new();
    for g in text.graphemes(true) {
        let Some(ch) = g.chars().next() else {
            continue;
        };
        let adv = if ch.is_ascii() { ascii_adv } else { hex_adv };
        if cursor + adv > max_width {
            break;
        }
        items.push((cursor, ch));
        cursor += adv;
    }
    let width = cursor.min(max_width).max(1);
    let mut pixels = vec![
        GlyphPixel {
            r: 0,
            g: 0,
            b: 0,
            a: 0,
            tinted: true,
        };
        width * height
    ];
    for (x0, ch) in items {
        if ch.is_ascii() {
            let y0 = height.saturating_sub(7 * scale) / 2;
            draw_ascii_5x7(&mut pixels, width, height, x0, y0, ch, scale);
        } else {
            let y0 = height.saturating_sub(11) / 2;
            draw_codepoint_fallback(&mut pixels, width, height, x0, y0, ch);
        }
    }
    RasterizedLabel {
        width,
        height,
        pixels,
    }
}

fn set_pixel(pixels: &mut [GlyphPixel], width: usize, height: usize, x: usize, y: usize, a: u8) {
    if x < width && y < height {
        pixels[y * width + x] = GlyphPixel {
            r: 255,
            g: 255,
            b: 255,
            a,
            tinted: true,
        };
    }
}

/// Distinct 9×11 mini-hex codepoint pill (two rows of two 3×4 hex nibbles
/// inside a light frame) used only when system fonts lack a glyph.
fn draw_codepoint_fallback(
    pixels: &mut [GlyphPixel],
    width: usize,
    height: usize,
    x0: usize,
    y0: usize,
    ch: char,
) {
    if ch.is_ascii() {
        draw_ascii_5x7(pixels, width, height, x0, y0, ch, 1);
        return;
    }
    let cp = ch as u32;
    let nibbles = [
        ((cp >> 12) & 0xF) as u8,
        ((cp >> 8) & 0xF) as u8,
        ((cp >> 4) & 0xF) as u8,
        (cp & 0xF) as u8,
    ];
    for dx in 0..9 {
        set_pixel(pixels, width, height, x0 + dx, y0, 140);
        set_pixel(pixels, width, height, x0 + dx, y0 + 10, 140);
    }
    for dy in 0..=10 {
        set_pixel(pixels, width, height, x0, y0 + dy, 140);
        set_pixel(pixels, width, height, x0 + 8, y0 + dy, 140);
    }
    let positions = [(1, 1), (5, 1), (1, 6), (5, 6)];
    for (&nib, (ox, oy)) in nibbles.iter().zip(positions) {
        let bits = hex_3x4(nib);
        for (row, &mask) in bits.iter().enumerate() {
            for col in 0..3 {
                if (mask & (1 << (2 - col))) != 0 {
                    set_pixel(pixels, width, height, x0 + ox + col, y0 + oy + row, 255);
                }
            }
        }
    }
}

fn hex_3x4(nibble: u8) -> [u8; 4] {
    match nibble & 0xF {
        0x0 => [0b111, 0b101, 0b101, 0b111],
        0x1 => [0b010, 0b110, 0b010, 0b111],
        0x2 => [0b111, 0b001, 0b110, 0b111],
        0x3 => [0b111, 0b011, 0b001, 0b111],
        0x4 => [0b101, 0b101, 0b111, 0b001],
        0x5 => [0b111, 0b110, 0b001, 0b111],
        0x6 => [0b111, 0b100, 0b111, 0b111],
        0x7 => [0b111, 0b001, 0b010, 0b010],
        0x8 => [0b111, 0b111, 0b101, 0b111],
        0x9 => [0b111, 0b111, 0b001, 0b111],
        0xA => [0b010, 0b101, 0b111, 0b101],
        0xB => [0b110, 0b111, 0b101, 0b110],
        0xC => [0b111, 0b100, 0b100, 0b111],
        0xD => [0b110, 0b101, 0b101, 0b110],
        0xE => [0b111, 0b110, 0b100, 0b111],
        _ => [0b111, 0b110, 0b100, 0b100],
    }
}

fn draw_ascii_5x7(
    pixels: &mut [GlyphPixel],
    width: usize,
    height: usize,
    x0: usize,
    y0: usize,
    ch: char,
    scale: usize,
) {
    let glyph = glyph_5x7(ch.to_ascii_uppercase());
    for (row_idx, bits) in glyph.iter().enumerate() {
        for col_idx in 0..5 {
            if (bits & (1 << (4 - col_idx))) != 0 {
                for sy in 0..scale {
                    for sx in 0..scale {
                        set_pixel(
                            pixels,
                            width,
                            height,
                            x0 + col_idx * scale + sx,
                            y0 + row_idx * scale + sy,
                            255,
                        );
                    }
                }
            }
        }
    }
}

fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch {
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x06, 0x08, 0x10, 0x1F],
        '3' => [0x1F, 0x02, 0x04, 0x06, 0x01, 0x11, 0x0E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'J' => [0x07, 0x02, 0x02, 0x02, 0x02, 0x12, 0x0C],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        ':' => [0x00, 0x04, 0x04, 0x00, 0x04, 0x04, 0x00],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x04],
        '/' => [0x01, 0x01, 0x02, 0x04, 0x08, 0x10, 0x10],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        '_' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1F],
        '(' => [0x02, 0x04, 0x08, 0x08, 0x08, 0x04, 0x02],
        ')' => [0x08, 0x04, 0x02, 0x02, 0x02, 0x04, 0x08],
        ' ' => [0x00; 7],
        _ => [0x0E, 0x11, 0x01, 0x06, 0x04, 0x00, 0x04],
    }
}
