//! Pure-Rust resolution-independent lower-third rasteriser and YUV/RGB compositor.
//! Composites onto local/stream outgoing frames only; preview stays clean.

use crate::{
    convert::{rgb_to_ycbcr8, rgb_to_ycbcr10_msb, yuv_coefficients},
    lower_third::LowerThird,
    profile::{ColourSpace, PixelFormat},
};
use std::sync::{Arc, atomic::AtomicU64};

const GLYPH_W: usize = 8;
const GLYPH_H: usize = 8;

/// Pre-rasterised RGBA lower-third patch with even position and dimensions
/// aligned to 4:2:0 / 4:2:2 chroma subsampling boundaries.
#[derive(Clone)]
pub(crate) struct OverlayPatch {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
    rgba: Vec<u8>,
}

#[cfg_attr(target_os = "macos", allow(dead_code))]
pub(crate) struct ActiveTitle {
    patch: OverlayPatch,
    fade: bool,
    fade_start_us: Option<u64>,
    tally: Arc<AtomicU64>,
}

impl ActiveTitle {
    #[cfg(not(target_os = "macos"))]
    pub fn new(patch: OverlayPatch, fade: bool, tally: Arc<AtomicU64>) -> Self {
        Self {
            patch,
            fade,
            fade_start_us: None,
            tally,
        }
    }

    pub fn opacity_and_state(&mut self, us: u64) -> (f32, u64) {
        if !self.fade {
            return (1.0, 2);
        }
        let start = *self.fade_start_us.get_or_insert(us);
        let elapsed = us.saturating_sub(start);
        if elapsed >= 200_000 {
            (1.0, 2)
        } else {
            let opacity = (elapsed as f32 / 200_000.0).clamp(0.15, 0.99);
            (opacity, 1)
        }
    }

    #[cfg(not(target_os = "macos"))]
    pub fn composite_frame(
        &mut self,
        data: &Arc<[u8]>,
        w: u32,
        h: u32,
        pixel_format: PixelFormat,
        colour: ColourSpace,
        us: u64,
    ) -> Option<Arc<[u8]>> {
        let (opacity, raw_state) = self.opacity_and_state(us);
        let mut owned = data.as_ref().to_vec();
        if self
            .patch
            .composite(&mut owned, w, h, pixel_format, colour, opacity)
        {
            super::TitleTally::update_portable(&self.tally, raw_state);
            Some(Arc::from(owned))
        } else {
            super::TitleTally::update_portable(&self.tally, 3);
            None
        }
    }

    #[cfg(not(target_os = "macos"))]
    pub fn end(&self) {
        super::TitleTally::update_portable(&self.tally, 4);
    }
}

fn round_even_down(v: u32) -> u32 {
    v & !1
}

fn round_even_up(v: u32) -> u32 {
    (v + 1) & !1
}

fn fold_char(ch: char) -> char {
    match ch {
        '\u{0020}'..='\u{007E}' => ch,
        'À' | 'Á' | 'Â' | 'Ã' | 'Ä' | 'Å' => 'A',
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' => 'a',
        'Č' | 'Ç' => 'C',
        'č' | 'ç' => 'c',
        'Ď' => 'D',
        'ď' => 'd',
        'È' | 'É' | 'Ê' | 'Ë' | 'Ě' => 'E',
        'è' | 'é' | 'ê' | 'ë' | 'ě' => 'e',
        'Ì' | 'Í' | 'Î' | 'Ï' => 'I',
        'ì' | 'í' | 'î' | 'ï' => 'i',
        'Ñ' | 'Ň' => 'N',
        'ñ' | 'ň' => 'n',
        'Ò' | 'Ó' | 'Ô' | 'Õ' | 'Ö' | 'Ø' => 'O',
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' => 'o',
        'Ř' => 'R',
        'ř' => 'r',
        'Š' => 'S',
        'š' => 's',
        'Ť' => 'T',
        'ť' => 't',
        'Ù' | 'Ú' | 'Û' | 'Ü' | 'Ů' => 'U',
        'ù' | 'ú' | 'û' | 'ü' | 'ů' => 'u',
        'Ý' | 'Ÿ' => 'Y',
        'ý' | 'ÿ' => 'y',
        'Ž' => 'Z',
        'ž' => 'z',
        '–' | '—' | '−' => '-',
        '·' | '•' => '.',
        '‘' | '’' => '\'',
        '“' | '”' => '"',
        _ => '?',
    }
}

fn glyph(ch: char) -> [u8; GLYPH_H] {
    match fold_char(ch) {
        ' ' => [0x00; 8],
        '!' => [0x18, 0x18, 0x18, 0x18, 0x18, 0x00, 0x18, 0x00],
        '"' => [0x66, 0x66, 0x24, 0x00, 0x00, 0x00, 0x00, 0x00],
        '#' => [0x24, 0x7E, 0x24, 0x24, 0x7E, 0x24, 0x00, 0x00],
        '$' => [0x18, 0x3E, 0x60, 0x3C, 0x06, 0x7C, 0x18, 0x00],
        '%' => [0x62, 0x64, 0x08, 0x10, 0x26, 0x46, 0x00, 0x00],
        '&' => [0x38, 0x44, 0x38, 0x54, 0x48, 0x34, 0x00, 0x00],
        '\'' => [0x18, 0x18, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00],
        '(' => [0x0C, 0x18, 0x30, 0x30, 0x30, 0x18, 0x0C, 0x00],
        ')' => [0x30, 0x18, 0x0C, 0x0C, 0x0C, 0x18, 0x30, 0x00],
        '*' => [0x00, 0x44, 0x28, 0xFE, 0x28, 0x44, 0x00, 0x00],
        '+' => [0x00, 0x18, 0x18, 0x7E, 0x18, 0x18, 0x00, 0x00],
        ',' => [0x00, 0x00, 0x00, 0x00, 0x18, 0x18, 0x30, 0x00],
        '-' => [0x00, 0x00, 0x00, 0x7E, 0x00, 0x00, 0x00, 0x00],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x18, 0x18, 0x00],
        '/' => [0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x00, 0x00],
        '0' => [0x3C, 0x66, 0x6E, 0x76, 0x66, 0x3C, 0x00, 0x00],
        '1' => [0x18, 0x38, 0x18, 0x18, 0x18, 0x7E, 0x00, 0x00],
        '2' => [0x3C, 0x66, 0x0C, 0x18, 0x30, 0x7E, 0x00, 0x00],
        '3' => [0x3C, 0x66, 0x1C, 0x06, 0x66, 0x3C, 0x00, 0x00],
        '4' => [0x0C, 0x1C, 0x3C, 0x6C, 0x7E, 0x0C, 0x00, 0x00],
        '5' => [0x7E, 0x60, 0x7C, 0x06, 0x66, 0x3C, 0x00, 0x00],
        '6' => [0x3C, 0x60, 0x7C, 0x66, 0x66, 0x3C, 0x00, 0x00],
        '7' => [0x7E, 0x06, 0x0C, 0x18, 0x30, 0x30, 0x00, 0x00],
        '8' => [0x3C, 0x66, 0x3C, 0x66, 0x66, 0x3C, 0x00, 0x00],
        '9' => [0x3C, 0x66, 0x66, 0x3E, 0x06, 0x3C, 0x00, 0x00],
        ':' => [0x00, 0x18, 0x18, 0x00, 0x18, 0x18, 0x00, 0x00],
        ';' => [0x00, 0x18, 0x18, 0x00, 0x18, 0x18, 0x30, 0x00],
        '<' => [0x0C, 0x18, 0x30, 0x60, 0x30, 0x18, 0x0C, 0x00],
        '=' => [0x00, 0x00, 0x7E, 0x00, 0x7E, 0x00, 0x00, 0x00],
        '>' => [0x30, 0x18, 0x0C, 0x06, 0x0C, 0x18, 0x30, 0x00],
        '?' => [0x3C, 0x66, 0x0C, 0x18, 0x00, 0x18, 0x00, 0x00],
        '@' => [0x3C, 0x66, 0x6E, 0x6E, 0x60, 0x3E, 0x00, 0x00],
        'A' => [0x18, 0x3C, 0x66, 0x7E, 0x66, 0x66, 0x00, 0x00],
        'B' => [0x7C, 0x66, 0x7C, 0x66, 0x66, 0x7C, 0x00, 0x00],
        'C' => [0x3C, 0x66, 0x60, 0x60, 0x66, 0x3C, 0x00, 0x00],
        'D' => [0x78, 0x6C, 0x66, 0x66, 0x6C, 0x78, 0x00, 0x00],
        'E' => [0x7E, 0x60, 0x7C, 0x60, 0x60, 0x7E, 0x00, 0x00],
        'F' => [0x7E, 0x60, 0x7C, 0x60, 0x60, 0x60, 0x00, 0x00],
        'G' => [0x3C, 0x66, 0x60, 0x6E, 0x66, 0x3E, 0x00, 0x00],
        'H' => [0x66, 0x66, 0x7E, 0x66, 0x66, 0x66, 0x00, 0x00],
        'I' => [0x3C, 0x18, 0x18, 0x18, 0x18, 0x3C, 0x00, 0x00],
        'J' => [0x1E, 0x0C, 0x0C, 0x0C, 0x6C, 0x38, 0x00, 0x00],
        'K' => [0x66, 0x6C, 0x78, 0x78, 0x6C, 0x66, 0x00, 0x00],
        'L' => [0x60, 0x60, 0x60, 0x60, 0x60, 0x7E, 0x00, 0x00],
        'M' => [0x63, 0x77, 0x7F, 0x6B, 0x63, 0x63, 0x00, 0x00],
        'N' => [0x66, 0x76, 0x7E, 0x6E, 0x66, 0x66, 0x00, 0x00],
        'O' => [0x3C, 0x66, 0x66, 0x66, 0x66, 0x3C, 0x00, 0x00],
        'P' => [0x7C, 0x66, 0x66, 0x7C, 0x60, 0x60, 0x00, 0x00],
        'Q' => [0x3C, 0x66, 0x66, 0x6E, 0x6C, 0x36, 0x00, 0x00],
        'R' => [0x7C, 0x66, 0x66, 0x7C, 0x6C, 0x66, 0x00, 0x00],
        'S' => [0x3C, 0x60, 0x3C, 0x06, 0x06, 0x7C, 0x00, 0x00],
        'T' => [0x7E, 0x18, 0x18, 0x18, 0x18, 0x18, 0x00, 0x00],
        'U' => [0x66, 0x66, 0x66, 0x66, 0x66, 0x3C, 0x00, 0x00],
        'V' => [0x66, 0x66, 0x66, 0x66, 0x3C, 0x18, 0x00, 0x00],
        'W' => [0x63, 0x63, 0x6B, 0x7F, 0x77, 0x63, 0x00, 0x00],
        'X' => [0x66, 0x3C, 0x18, 0x18, 0x3C, 0x66, 0x00, 0x00],
        'Y' => [0x66, 0x66, 0x3C, 0x18, 0x18, 0x18, 0x00, 0x00],
        'Z' => [0x7E, 0x0C, 0x18, 0x30, 0x60, 0x7E, 0x00, 0x00],
        '[' => [0x3C, 0x30, 0x30, 0x30, 0x30, 0x3C, 0x00, 0x00],
        '\\' => [0x40, 0x20, 0x10, 0x08, 0x04, 0x02, 0x00, 0x00],
        ']' => [0x3C, 0x0C, 0x0C, 0x0C, 0x0C, 0x3C, 0x00, 0x00],
        '^' => [0x18, 0x3C, 0x66, 0x00, 0x00, 0x00, 0x00, 0x00],
        '_' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x7E, 0x00, 0x00],
        '`' => [0x30, 0x18, 0x0C, 0x00, 0x00, 0x00, 0x00, 0x00],
        'a' => [0x00, 0x00, 0x3C, 0x06, 0x3E, 0x66, 0x3E, 0x00],
        'b' => [0x60, 0x60, 0x7C, 0x66, 0x66, 0x7C, 0x00, 0x00],
        'c' => [0x00, 0x00, 0x3C, 0x60, 0x60, 0x3C, 0x00, 0x00],
        'd' => [0x06, 0x06, 0x3E, 0x66, 0x66, 0x3E, 0x00, 0x00],
        'e' => [0x00, 0x00, 0x3C, 0x66, 0x7E, 0x60, 0x3C, 0x00],
        'f' => [0x1C, 0x30, 0x7C, 0x30, 0x30, 0x30, 0x00, 0x00],
        'g' => [0x00, 0x3E, 0x66, 0x66, 0x3E, 0x06, 0x3C, 0x00],
        'h' => [0x60, 0x60, 0x7C, 0x66, 0x66, 0x66, 0x00, 0x00],
        'i' => [0x18, 0x00, 0x38, 0x18, 0x18, 0x3C, 0x00, 0x00],
        'j' => [0x0C, 0x00, 0x1C, 0x0C, 0x0C, 0x6C, 0x38, 0x00],
        'k' => [0x60, 0x66, 0x6C, 0x78, 0x6C, 0x66, 0x00, 0x00],
        'l' => [0x38, 0x18, 0x18, 0x18, 0x18, 0x3C, 0x00, 0x00],
        'm' => [0x00, 0x00, 0x6C, 0x7E, 0x6A, 0x62, 0x00, 0x00],
        'n' => [0x00, 0x00, 0x7C, 0x66, 0x66, 0x66, 0x00, 0x00],
        'o' => [0x00, 0x00, 0x3C, 0x66, 0x66, 0x3C, 0x00, 0x00],
        'p' => [0x00, 0x7C, 0x66, 0x66, 0x7C, 0x60, 0x60, 0x00],
        'q' => [0x00, 0x3E, 0x66, 0x66, 0x3E, 0x06, 0x06, 0x00],
        'r' => [0x00, 0x00, 0x6C, 0x76, 0x60, 0x60, 0x00, 0x00],
        's' => [0x00, 0x00, 0x3E, 0x60, 0x3C, 0x06, 0x7C, 0x00],
        't' => [0x30, 0x30, 0x7C, 0x30, 0x30, 0x1C, 0x00, 0x00],
        'u' => [0x00, 0x00, 0x66, 0x66, 0x66, 0x3E, 0x00, 0x00],
        'v' => [0x00, 0x00, 0x66, 0x66, 0x3C, 0x18, 0x00, 0x00],
        'w' => [0x00, 0x00, 0x62, 0x6A, 0x7E, 0x34, 0x00, 0x00],
        'x' => [0x00, 0x00, 0x66, 0x3C, 0x3C, 0x66, 0x00, 0x00],
        'y' => [0x00, 0x66, 0x66, 0x66, 0x3E, 0x06, 0x3C, 0x00],
        'z' => [0x00, 0x00, 0x7E, 0x0C, 0x30, 0x7E, 0x00, 0x00],
        '{' => [0x0E, 0x18, 0x18, 0x70, 0x18, 0x18, 0x0E, 0x00],
        '|' => [0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x00],
        '}' => [0x70, 0x18, 0x18, 0x0E, 0x18, 0x18, 0x70, 0x00],
        '~' => [0x32, 0x4C, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
        _ => [0x3C, 0x66, 0x0C, 0x18, 0x00, 0x18, 0x00, 0x00],
    }
}

fn draw_text(
    rgba: &mut [u8],
    (pitch_w, pitch_h): (u32, u32),
    (x0, y0): (u32, u32),
    text: &str,
    scale: u32,
    color: [u8; 4],
) {
    let advance = GLYPH_W as u32 * scale;
    let mut cursor_x = x0;
    for ch in text.chars() {
        if cursor_x + advance > pitch_w {
            break;
        }
        let bits = glyph(ch);
        for (row_idx, row_mask) in bits.iter().enumerate() {
            for col in 0..GLYPH_W {
                if (row_mask & (0x80 >> col)) == 0 {
                    continue;
                }
                for dy in 0..scale {
                    let py = y0 + (row_idx as u32) * scale + dy;
                    if py >= pitch_h {
                        continue;
                    }
                    for dx in 0..scale {
                        let px = cursor_x + (col as u32) * scale + dx;
                        if px < pitch_w {
                            let idx = ((py * pitch_w + px) * 4) as usize;
                            rgba[idx..idx + 4].copy_from_slice(&color);
                        }
                    }
                }
            }
        }
        cursor_x += advance;
    }
}

impl OverlayPatch {
    pub fn rasterise(title: &LowerThird, frame_w: u32, frame_h: u32) -> Option<Self> {
        if frame_w < 320 || frame_h < 180 {
            return None;
        }
        let scale_f = (frame_w as f64 / 1280.0).min(frame_h as f64 / 720.0);
        let text_scale = (scale_f * 2.0).round().clamp(2.0, 6.0) as u32;
        let detail_scale = (scale_f * 1.5).round().clamp(1.0, 4.0) as u32;

        let margin_x = round_even_down(((136.0 * scale_f).round() as u32).min(frame_w / 4));
        let margin_bottom = round_even_down(((52.0 * scale_f).round() as u32).min(frame_h / 4));
        let accent_pad = ((14.0 * scale_f).round() as u32).max(8);
        let accent_w = ((4.0 * scale_f).round() as u32).max(2);
        let pad_x = accent_pad + accent_w + ((12.0 * scale_f).round() as u32).max(8);
        let pad_y = ((14.0 * scale_f).round() as u32).max(8);
        let max_box_w = round_even_down(
            ((960.0 * scale_f).round() as u32).min(frame_w.saturating_sub(margin_x + 16)),
        );
        if max_box_w < 64 {
            return None;
        }

        let title_chars = title.title().chars().count() as u32;
        let detail_chars = title.detail().map_or(0, |d| d.chars().count() as u32);
        let title_px = title_chars * GLYPH_W as u32 * text_scale;
        let detail_px = detail_chars * GLYPH_W as u32 * detail_scale;
        let content_w = title_px.max(detail_px);
        let min_box_w = ((240.0 * scale_f).round() as u32).min(max_box_w);
        let box_w = round_even_up((pad_x + content_w + pad_y).clamp(min_box_w, max_box_w))
            .min(round_even_down(frame_w.saturating_sub(margin_x)));
        let line_gap = if title.detail().is_some() {
            ((8.0 * scale_f).round() as u32).max(4)
        } else {
            0
        };
        let content_h = GLYPH_H as u32 * text_scale
            + title
                .detail()
                .map_or(0, |_| line_gap + GLYPH_H as u32 * detail_scale);
        let box_h = round_even_up((pad_y * 2 + content_h).max(32))
            .min(round_even_down(frame_h.saturating_sub(margin_bottom)));
        if box_w < 32 || box_h < 24 {
            return None;
        }
        let x = round_even_down(margin_x.min(frame_w - box_w));
        let y = round_even_down(frame_h.saturating_sub(margin_bottom + box_h));

        let mut rgba = vec![0u8; (box_w as usize) * (box_h as usize) * 4];
        for px in rgba.chunks_exact_mut(4) {
            px.copy_from_slice(&[16, 20, 26, 224]);
        }
        for row in 6..box_h.saturating_sub(6) {
            for col in accent_pad..(accent_pad + accent_w).min(box_w) {
                let idx = ((row * box_w + col) * 4) as usize;
                rgba[idx..idx + 4].copy_from_slice(&[45, 212, 191, 255]);
            }
        }
        let text_x = pad_x.min(box_w.saturating_sub(8));
        draw_text(
            &mut rgba,
            (box_w, box_h),
            (text_x, pad_y),
            title.title(),
            text_scale,
            [255, 255, 255, 255],
        );
        if let Some(detail) = title.detail() {
            draw_text(
                &mut rgba,
                (box_w, box_h),
                (text_x, pad_y + GLYPH_H as u32 * text_scale + line_gap),
                detail,
                detail_scale,
                [210, 220, 232, 240],
            );
        }

        Some(Self {
            x,
            y,
            w: box_w,
            h: box_h,
            rgba,
        })
    }

    pub fn composite(
        &self,
        frame_data: &mut Vec<u8>,
        frame_w: u32,
        frame_h: u32,
        pixel_format: PixelFormat,
        colour: ColourSpace,
        opacity: f32,
    ) -> bool {
        let opacity = opacity.clamp(0.0, 1.0);
        if opacity <= 0.0 {
            return true;
        }
        if self.x + self.w > frame_w || self.y + self.h > frame_h {
            return false;
        }
        if pixel_format == PixelFormat::Mjpeg {
            return self.composite_mjpeg(frame_data, frame_w, frame_h, opacity);
        }
        if frame_data.len() != pixel_format.buffer_bytes(frame_w, frame_h) {
            return false;
        }
        let coeffs = yuv_coefficients(colour);
        match pixel_format {
            PixelFormat::Bgra => self.composite_bgra(frame_data, frame_w, opacity),
            PixelFormat::Nv12 => {
                self.composite_nv12(frame_data, (frame_w, frame_h), coeffs, opacity)
            }
            PixelFormat::P010 => {
                self.composite_p010(frame_data, (frame_w, frame_h), coeffs, opacity)
            }
            PixelFormat::Yuyv | PixelFormat::Uyvy => {
                self.composite_packed_422(frame_data, frame_w, pixel_format, coeffs, opacity)
            }
            PixelFormat::Mjpeg => unreachable!(),
        }
        true
    }

    fn patch_px(&self, px: u32, py: u32) -> [u8; 4] {
        let idx = ((py * self.w + px) * 4) as usize;
        [
            self.rgba[idx],
            self.rgba[idx + 1],
            self.rgba[idx + 2],
            self.rgba[idx + 3],
        ]
    }

    fn composite_bgra(&self, frame_data: &mut [u8], frame_w: u32, opacity: f32) {
        let stride = (frame_w as usize) * 4;
        for py in 0..self.h {
            let fy = (self.y + py) as usize;
            for px in 0..self.w {
                let fx = (self.x + px) as usize;
                let [r, g, b, a] = self.patch_px(px, py);
                let alpha = (f32::from(a) / 255.0) * opacity;
                let inv = 1.0 - alpha;
                let dst = fy * stride + fx * 4;
                frame_data[dst] = (f32::from(frame_data[dst]) * inv + f32::from(b) * alpha)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                frame_data[dst + 1] = (f32::from(frame_data[dst + 1]) * inv + f32::from(g) * alpha)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                frame_data[dst + 2] = (f32::from(frame_data[dst + 2]) * inv + f32::from(r) * alpha)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                frame_data[dst + 3] = 255;
            }
        }
    }

    fn composite_nv12(
        &self,
        frame_data: &mut [u8],
        (frame_w, frame_h): (u32, u32),
        (kr, kg, kb): (f64, f64, f64),
        opacity: f32,
    ) {
        let w = frame_w as usize;
        let y_plane_len = w * (frame_h as usize);
        let (y_plane, uv_plane) = frame_data.split_at_mut(y_plane_len);
        for py in (0..self.h).step_by(2) {
            let fy = (self.y + py) as usize;
            for px in (0..self.w).step_by(2) {
                let fx = (self.x + px) as usize;
                let mut cb_sum = 0.0f64;
                let mut cr_sum = 0.0f64;
                let mut alpha_sum = 0.0f64;
                for dy in 0..2 {
                    for dx in 0..2 {
                        let [r, g, b, a] = self.patch_px(px + dx, py + dy);
                        let alpha = (f64::from(a) / 255.0) * f64::from(opacity);
                        let [oy, ocb, ocr] = rgb_to_ycbcr8(r, g, b, kr, kg, kb);
                        let y_idx = (fy + dy as usize) * w + fx + dx as usize;
                        y_plane[y_idx] = (f64::from(y_plane[y_idx]) * (1.0 - alpha)
                            + f64::from(oy) * alpha)
                            .round()
                            .clamp(16.0, 235.0) as u8;
                        cb_sum += f64::from(ocb) * alpha;
                        cr_sum += f64::from(ocr) * alpha;
                        alpha_sum += alpha;
                    }
                }
                let uv_alpha = alpha_sum / 4.0;
                if uv_alpha > 0.0 {
                    let uv_idx = (fy / 2) * w + fx;
                    let avg_cb = cb_sum / alpha_sum;
                    let avg_cr = cr_sum / alpha_sum;
                    uv_plane[uv_idx] = (f64::from(uv_plane[uv_idx]) * (1.0 - uv_alpha)
                        + avg_cb * uv_alpha)
                        .round()
                        .clamp(16.0, 240.0) as u8;
                    uv_plane[uv_idx + 1] = (f64::from(uv_plane[uv_idx + 1]) * (1.0 - uv_alpha)
                        + avg_cr * uv_alpha)
                        .round()
                        .clamp(16.0, 240.0) as u8;
                }
            }
        }
    }

    fn composite_p010(
        &self,
        frame_data: &mut [u8],
        (frame_w, frame_h): (u32, u32),
        (kr, kg, kb): (f64, f64, f64),
        opacity: f32,
    ) {
        let w = frame_w as usize;
        let y_plane_bytes = w * (frame_h as usize) * 2;
        let (y_plane, uv_plane) = frame_data.split_at_mut(y_plane_bytes);
        let read_u16 = |buf: &[u8], byte_idx: usize| -> u16 {
            u16::from_le_bytes([buf[byte_idx], buf[byte_idx + 1]])
        };
        let write_u16 = |buf: &mut [u8], byte_idx: usize, val: u16| {
            let le = val.to_le_bytes();
            buf[byte_idx] = le[0];
            buf[byte_idx + 1] = le[1];
        };
        for py in (0..self.h).step_by(2) {
            let fy = (self.y + py) as usize;
            for px in (0..self.w).step_by(2) {
                let fx = (self.x + px) as usize;
                let mut cb_sum = 0.0f64;
                let mut cr_sum = 0.0f64;
                let mut alpha_sum = 0.0f64;
                for dy in 0..2 {
                    for dx in 0..2 {
                        let [r, g, b, a] = self.patch_px(px + dx, py + dy);
                        let alpha = (f64::from(a) / 255.0) * f64::from(opacity);
                        let [oy, ocb, ocr] = rgb_to_ycbcr10_msb(r, g, b, kr, kg, kb);
                        let y_idx = ((fy + dy as usize) * w + fx + dx as usize) * 2;
                        let bg_y10 = f64::from(read_u16(y_plane, y_idx) >> 6);
                        let fg_y10 = f64::from(oy >> 6);
                        let blended = (bg_y10 * (1.0 - alpha) + fg_y10 * alpha)
                            .round()
                            .clamp(64.0, 940.0) as u16;
                        write_u16(y_plane, y_idx, blended << 6);
                        cb_sum += f64::from(ocb >> 6) * alpha;
                        cr_sum += f64::from(ocr >> 6) * alpha;
                        alpha_sum += alpha;
                    }
                }
                let uv_alpha = alpha_sum / 4.0;
                if uv_alpha > 0.0 {
                    let uv_idx = ((fy / 2) * w + fx) * 2;
                    let bg_cb = f64::from(read_u16(uv_plane, uv_idx) >> 6);
                    let bg_cr = f64::from(read_u16(uv_plane, uv_idx + 2) >> 6);
                    let cb10 = (bg_cb * (1.0 - uv_alpha) + (cb_sum / alpha_sum) * uv_alpha)
                        .round()
                        .clamp(64.0, 960.0) as u16;
                    let cr10 = (bg_cr * (1.0 - uv_alpha) + (cr_sum / alpha_sum) * uv_alpha)
                        .round()
                        .clamp(64.0, 960.0) as u16;
                    write_u16(uv_plane, uv_idx, cb10 << 6);
                    write_u16(uv_plane, uv_idx + 2, cr10 << 6);
                }
            }
        }
    }

    fn composite_packed_422(
        &self,
        frame_data: &mut [u8],
        frame_w: u32,
        pixel_format: PixelFormat,
        (kr, kg, kb): (f64, f64, f64),
        opacity: f32,
    ) {
        let stride = (frame_w as usize) * 2;
        let y0_off = usize::from(pixel_format == PixelFormat::Uyvy);
        let u_off = usize::from(pixel_format == PixelFormat::Yuyv);
        let y1_off = 2 + y0_off;
        let v_off = 2 + u_off;
        for py in 0..self.h {
            let fy = (self.y + py) as usize;
            for px in (0..self.w).step_by(2) {
                let fx = (self.x + px) as usize;
                let idx = fy * stride + fx * 2;
                let [r0, g0, b0, a0] = self.patch_px(px, py);
                let [r1, g1, b1, a1] = self.patch_px(px + 1, py);
                let al0 = (f64::from(a0) / 255.0) * f64::from(opacity);
                let al1 = (f64::from(a1) / 255.0) * f64::from(opacity);
                let [oy0, ocb0, ocr0] = rgb_to_ycbcr8(r0, g0, b0, kr, kg, kb);
                let [oy1, ocb1, ocr1] = rgb_to_ycbcr8(r1, g1, b1, kr, kg, kb);
                frame_data[idx + y0_off] = (f64::from(frame_data[idx + y0_off]) * (1.0 - al0)
                    + f64::from(oy0) * al0)
                    .round()
                    .clamp(16.0, 235.0) as u8;
                frame_data[idx + y1_off] = (f64::from(frame_data[idx + y1_off]) * (1.0 - al1)
                    + f64::from(oy1) * al1)
                    .round()
                    .clamp(16.0, 235.0) as u8;
                let uv_alpha = (al0 + al1) * 0.5;
                if uv_alpha > 0.0 {
                    let avg_cb = f64::midpoint(f64::from(ocb0), f64::from(ocb1));
                    let avg_cr = f64::midpoint(f64::from(ocr0), f64::from(ocr1));
                    frame_data[idx + u_off] =
                        (f64::from(frame_data[idx + u_off]) * (1.0 - uv_alpha) + avg_cb * uv_alpha)
                            .round()
                            .clamp(16.0, 240.0) as u8;
                    frame_data[idx + v_off] =
                        (f64::from(frame_data[idx + v_off]) * (1.0 - uv_alpha) + avg_cr * uv_alpha)
                            .round()
                            .clamp(16.0, 240.0) as u8;
                }
            }
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn composite_mjpeg(
        &self,
        frame_data: &mut Vec<u8>,
        frame_w: u32,
        frame_h: u32,
        opacity: f32,
    ) -> bool {
        use image::{
            ExtendedColorType, ImageDecoder,
            codecs::jpeg::{JpegDecoder, JpegEncoder},
        };
        let Ok(decoder) = JpegDecoder::new(std::io::Cursor::new(frame_data.as_slice())) else {
            return false;
        };
        if decoder.dimensions() != (frame_w, frame_h)
            || decoder.color_type() != image::ColorType::Rgb8
        {
            return false;
        }
        let mut rgb = vec![0u8; (frame_w as usize) * (frame_h as usize) * 3];
        if decoder.read_image(&mut rgb).is_err() {
            return false;
        }
        let stride = (frame_w as usize) * 3;
        for py in 0..self.h {
            let fy = (self.y + py) as usize;
            for px in 0..self.w {
                let fx = (self.x + px) as usize;
                let [r, g, b, a] = self.patch_px(px, py);
                let alpha = (f32::from(a) / 255.0) * opacity;
                let inv = 1.0 - alpha;
                let dst = fy * stride + fx * 3;
                rgb[dst] = (f32::from(rgb[dst]) * inv + f32::from(r) * alpha)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                rgb[dst + 1] = (f32::from(rgb[dst + 1]) * inv + f32::from(g) * alpha)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                rgb[dst + 2] = (f32::from(rgb[dst + 2]) * inv + f32::from(b) * alpha)
                    .round()
                    .clamp(0.0, 255.0) as u8;
            }
        }
        let mut out = Vec::new();
        if JpegEncoder::new_with_quality(&mut out, 88)
            .encode(&rgb, frame_w, frame_h, ExtendedColorType::Rgb8)
            .is_err()
        {
            return false;
        }
        *frame_data = out;
        true
    }

    #[cfg(target_os = "macos")]
    fn composite_mjpeg(
        &self,
        _frame_data: &mut Vec<u8>,
        _frame_w: u32,
        _frame_h: u32,
        _opacity: f32,
    ) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{VideoProfile, convert};

    #[test]
    fn resolution_independent_patch_composites_cleanly_across_formats_with_fade() {
        let lt = LowerThird::new("Dvořák — Symphony No. 9", Some("Encore · Hall A")).unwrap();
        for profile in [
            VideoProfile::HD720P30,
            VideoProfile::FHD1080P60,
            VideoProfile::UHD4K60,
            VideoProfile::UHD4K60_HDR_HLG,
        ] {
            let patch = OverlayPatch::rasterise(&lt, profile.width, profile.height).unwrap();
            assert_eq!(patch.x % 2, 0);
            assert_eq!(patch.y % 2, 0);
            assert_eq!(patch.w % 2, 0);
            assert_eq!(patch.h % 2, 0);
            assert!(patch.x >= 128);
            assert!(patch.x + patch.w <= profile.width);
            assert!(patch.y + patch.h <= profile.height);

            for fmt in [
                PixelFormat::Nv12,
                PixelFormat::P010,
                PixelFormat::Yuyv,
                PixelFormat::Uyvy,
                PixelFormat::Bgra,
            ] {
                let dark_rgb = vec![12u8; (profile.width as usize) * (profile.height as usize) * 3];
                let make_buf = || match fmt {
                    PixelFormat::Bgra => convert::rgb24_to_bgra(&dark_rgb),
                    PixelFormat::Nv12 => convert::rgb24_to_nv12(
                        &dark_rgb,
                        profile.width,
                        profile.height,
                        profile.colour,
                    ),
                    PixelFormat::P010 => convert::rgb24_to_p010(
                        &dark_rgb,
                        profile.width,
                        profile.height,
                        profile.colour,
                    ),
                    PixelFormat::Yuyv => convert::rgb24_to_yuyv(
                        &dark_rgb,
                        profile.width,
                        profile.height,
                        profile.colour,
                    ),
                    PixelFormat::Uyvy => convert::rgb24_to_uyvy(
                        &dark_rgb,
                        profile.width,
                        profile.height,
                        profile.colour,
                    ),
                    PixelFormat::Mjpeg => unreachable!(),
                };
                let baseline = make_buf();
                let mut f1 = baseline.clone();
                let mut f2 = baseline.clone();
                assert!(patch.composite(
                    &mut f1,
                    profile.width,
                    profile.height,
                    fmt,
                    profile.colour,
                    0.3
                ));
                assert!(patch.composite(
                    &mut f2,
                    profile.width,
                    profile.height,
                    fmt,
                    profile.colour,
                    1.0
                ));
                assert_ne!(f1, baseline);
                assert_ne!(f2, f1);
                // Top-left sync-flash pixel (0, 0) must remain completely untouched.
                assert_eq!(&f2[..4], &baseline[..4]);
            }
        }
    }

    #[test]
    fn active_title_tracks_200ms_fade_ramp_monotonically() {
        let lt = LowerThird::new("Encore", None).unwrap();
        let patch = OverlayPatch::rasterise(&lt, 1280, 720).unwrap();
        let mut active = ActiveTitle {
            patch,
            fade: true,
            fade_start_us: None,
            tally: Arc::new(AtomicU64::new(0)),
        };
        let (a0, s0) = active.opacity_and_state(100_000);
        let (a1, s1) = active.opacity_and_state(200_000);
        let (a2, s2) = active.opacity_and_state(300_000);
        assert_eq!((s0, s1, s2), (1, 1, 2));
        assert!(a0 < a1 && a1 < a2 && (a2 - 1.0).abs() < f32::EPSILON);
    }
}
