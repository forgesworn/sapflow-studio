//! Prepare one sized card image from the application's bundled fonts. All
//! layout, drawing and portable encoding run away from capture and UI.
use super::*;
use eframe::egui::epaint::text::Fonts;
use studio_video::{CARD_SIZE, convert};

impl Draft {
    #[allow(dead_code)]
    pub(super) fn render(&self) -> Result<Rendered, &'static str> {
        self.render_sized(CARD_SIZE[0] as u32, CARD_SIZE[1] as u32)
    }

    pub(super) fn render_sized(&self, width: u32, height: u32) -> Result<Rendered, &'static str> {
        if self.title.trim().is_empty()
            || self.title.chars().count() > 48
            || self.detail.chars().count() > 72
        {
            return Err("Use a title of up to 48 characters and a second line of up to 72.");
        }
        if !(640..=7680).contains(&width)
            || !(360..=4320).contains(&height)
            || !width.is_multiple_of(2)
            || !height.is_multiple_of(2)
        {
            return Err("Unsupported card resolution.");
        }
        let atlas_size = if height > 1080 { 4096 } else { 2048 };
        let mut fonts = Fonts::new(atlas_size, Default::default(), FontDefinitions::default());
        let w = width as usize;
        let h = height as usize;
        let sy = height as f32 / 720.0;
        let mut rgb = vec![0; w * h * 3];
        let accent = background(&mut rgb, width, height, self.theme);
        let detail = self.detail.trim();
        line(
            &mut fonts,
            &mut rgb,
            width,
            height,
            self.title.trim(),
            102. * sy,
            ((if detail.is_empty() { 353. } else { 308. }) * sy).round() as i32,
            [255; 3],
        )?;
        if !detail.is_empty() {
            line(
                &mut fonts,
                &mut rgb,
                width,
                height,
                detail,
                52. * sy,
                (418. * sy).round() as i32,
                accent,
            )?;
        }
        let image = studio_video::SceneCard::from_rgb_sized(&rgb, width, height)?;
        // Keep only a small preview texture and the single prepared surface.
        let small = convert::scale_rgb24(&rgb, width, height, 640, 360);
        Ok(Rendered {
            image,
            preview: ColorImage::from_rgb([640, 360], &small),
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn line(
    fonts: &mut Fonts,
    rgb: &mut [u8],
    width: u32,
    height: u32,
    text: &str,
    size: f32,
    centre: i32,
    ink: [u8; 3],
) -> Result<(), &'static str> {
    let sx = width as f32 / 1280.0;
    let sy = height as f32 / 720.0;
    let w = width as usize;
    let face = FontId::proportional(size);
    if text
        .chars()
        .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
        || !fonts.has_glyphs(&face, text)
    {
        return Err("Use one line of text in a supported font.");
    }
    let mut view = fonts.with_pixels_per_point(1.);
    let mut layout = view.layout_no_wrap(text.into(), face, Color32::WHITE);
    if layout.size().x > 1072. * sx {
        let fit = (1060. * sx * size / layout.size().x).floor();
        if fit < 28. * sy {
            return Err("Shorten the text to keep it readable.");
        }
        layout = view.layout_no_wrap(text.into(), FontId::proportional(fit), Color32::WHITE);
    }
    let row = &layout.rows[0];
    let x = ((width as f32 - layout.size().x) / 2.).round() as i32;
    let y = centre - (layout.size().y / 2.).round() as i32;
    let safe_x0 = (72. * sx).round() as i32;
    let safe_x1 = (1208. * sx).round() as i32;
    let safe_y0 = (132. * sy).round() as i32;
    let safe_y1 = (532. * sy).round() as i32;
    let atlas = view.image();
    for glyph in &row.glyphs {
        let uv = glyph.uv_rect;
        let pos = glyph.pos + uv.offset;
        for v in uv.min[1]..uv.max[1] {
            for u in uv.min[0]..uv.max[0] {
                let px = x + pos.x.round() as i32 + i32::from(u - uv.min[0]);
                let py = y + pos.y.round() as i32 + i32::from(v - uv.min[1]);
                if !(safe_x0..safe_x1).contains(&px) || !(safe_y0..safe_y1).contains(&py) {
                    return Err("Shorten the text to keep it inside the picture.");
                }
                let a = u32::from(atlas[(u as usize, v as usize)].a());
                let offset = 3 * (py as usize * w + px as usize);
                for (channel, colour) in rgb[offset..offset + 3].iter_mut().zip(ink) {
                    *channel = ((u32::from(*channel) * (255 - a) + u32::from(colour) * a + 127)
                        / 255) as u8;
                }
            }
        }
    }
    Ok(())
}

// A quiet centre for the two lines, with the desk's waveform motif below.
fn background(rgb: &mut [u8], width: u32, height: u32, theme: usize) -> [u8; 3] {
    let w = width as usize;
    let h = height as usize;
    let sx = width as f32 / 1280.0;
    let sy = height as f32 / 720.0;
    let step = (7.0 * sx).round().max(2.0) as usize;
    let fill = (step * 3 / 7).max(1);
    let (base, tint, accent): ([u8; 3], [u8; 3], [u8; 3]) = match theme {
        1 => ([28, 12, 43], [136, 51, 36], [255, 204, 144]),
        2 => ([15, 13, 45], [74, 51, 143], [217, 196, 255]),
        _ => ([5, 18, 38], [2, 75, 87], [125, 245, 209]),
    };
    for x in 0..w {
        let t = x as f32 / w as f32;
        let wave = (t * 9. - 1.2).sin() * 22. + (t * 24.).cos() * 7.;
        let bar_h = (wave.abs() + 9. + ((x / step * 131) % 29) as f32) * sy;
        let bar_cy = (614. + wave * 0.5) * sy;
        for y in 0..h {
            let u = y as f32 / h as f32;
            let shade = (0.12 + 0.44 * (t - u).powi(2) + 0.52 * u.powi(2)).min(1.);
            let bar = if x % step < fill && (y as f32 - bar_cy).abs() < bar_h {
                0.23 * (1. - (t - 0.5).abs() * 2.)
            } else {
                0.
            };
            for c in 0..3 {
                let value = base[c] as f32 * (1. - shade) + tint[c] as f32 * shade;
                rgb[(y * w + x) * 3 + c] = (value * (1. - bar) + accent[c] as f32 * bar) as u8;
            }
        }
    }
    let glyph_w = (7.0 * sx).round().max(2.0) as usize;
    for (i, bh) in [16., 34., 52., 32., 18.].into_iter().enumerate() {
        let y0 = ((149. - bh * 0.5) * sy).round().max(0.) as usize;
        let y1 = ((149. + bh * 0.5) * sy).round().min(h as f32) as usize;
        let x0 = ((613. + (i as f32) * 12.) * sx).round().max(0.) as usize;
        let x1 = (x0 + glyph_w).min(w);
        for y in y0..y1 {
            for x in x0..x1 {
                let offset = (y * w + x) * 3;
                rgb[offset..offset + 3].copy_from_slice(&accent);
            }
        }
    }
    accent
}
