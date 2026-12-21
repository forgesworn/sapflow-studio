//! Prepare one fixed-size image from the application's bundled fonts. All
//! layout, drawing and portable JPEG encoding run away from capture and UI.
use super::*;
use eframe::egui::epaint::text::Fonts;
use studio_video::CARD_SIZE;
const W: usize = CARD_SIZE[0];
const H: usize = CARD_SIZE[1];

impl Draft {
    pub(super) fn render(&self) -> Result<Rendered, &'static str> {
        if self.title.trim().is_empty()
            || self.title.chars().count() > 48
            || self.detail.chars().count() > 72
        {
            return Err("Use a title of up to 48 characters and a second line of up to 72.");
        }
        let mut fonts = Fonts::new(2048, Default::default(), FontDefinitions::default());
        let mut rgb = vec![0; W * H * 3];
        let accent = background(&mut rgb, self.theme);
        let detail = self.detail.trim();
        line(
            &mut fonts,
            &mut rgb,
            self.title.trim(),
            102.,
            if detail.is_empty() { 353 } else { 308 },
            [255; 3],
        )?;
        if !detail.is_empty() {
            line(&mut fonts, &mut rgb, detail, 52., 418, accent)?;
        }
        let image = studio_video::SceneCard::from_rgb(&rgb)?;
        // Keep only a small preview texture and the single prepared surface.
        let mut small = Vec::with_capacity(640 * 360 * 3);
        for row in rgb.chunks_exact(W * 3).step_by(2) {
            for pixel in row.chunks_exact(6) {
                small.extend_from_slice(&pixel[..3]);
            }
        }
        Ok(Rendered {
            image,
            preview: ColorImage::from_rgb([640, 360], &small),
        })
    }
}

fn line(
    fonts: &mut Fonts,
    rgb: &mut [u8],
    text: &str,
    size: f32,
    centre: i32,
    ink: [u8; 3],
) -> Result<(), &'static str> {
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
    if layout.size().x > 1072. {
        let fit = (1060. * size / layout.size().x).floor();
        if fit < 28. {
            return Err("Shorten the text to keep it readable.");
        }
        layout = view.layout_no_wrap(text.into(), FontId::proportional(fit), Color32::WHITE);
    }
    let row = &layout.rows[0];
    let x = ((W as f32 - layout.size().x) / 2.).round() as i32;
    let y = centre - (layout.size().y / 2.).round() as i32;
    let atlas = view.image();
    for glyph in &row.glyphs {
        let uv = glyph.uv_rect;
        let pos = glyph.pos + uv.offset;
        for v in uv.min[1]..uv.max[1] {
            for u in uv.min[0]..uv.max[0] {
                let px = x + pos.x.round() as i32 + i32::from(u - uv.min[0]);
                let py = y + pos.y.round() as i32 + i32::from(v - uv.min[1]);
                if !(72..1208).contains(&px) || !(132..532).contains(&py) {
                    return Err("Shorten the text to keep it inside the picture.");
                }
                let a = u32::from(atlas[(u as usize, v as usize)].a());
                let offset = 3 * (py as usize * W + px as usize);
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
fn background(rgb: &mut [u8], theme: usize) -> [u8; 3] {
    let (base, tint, accent): ([u8; 3], [u8; 3], [u8; 3]) = match theme {
        1 => ([28, 12, 43], [136, 51, 36], [255, 204, 144]),
        2 => ([15, 13, 45], [74, 51, 143], [217, 196, 255]),
        _ => ([5, 18, 38], [2, 75, 87], [125, 245, 209]),
    };
    for x in 0..W {
        let t = x as f32 / W as f32;
        let wave = (t * 9. - 1.2).sin() * 22. + (t * 24.).cos() * 7.;
        let height = wave.abs() + 9. + ((x / 7 * 131) % 29) as f32;
        for y in 0..H {
            let u = y as f32 / H as f32;
            let shade = (0.12 + 0.44 * (t - u).powi(2) + 0.52 * u.powi(2)).min(1.);
            let bar = if x % 7 < 3 && (y as f32 - 614. - wave * 0.5).abs() < height {
                0.23 * (1. - (t - 0.5).abs() * 2.)
            } else {
                0.
            };
            for c in 0..3 {
                let value = base[c] as f32 * (1. - shade) + tint[c] as f32 * shade;
                rgb[(y * W + x) * 3 + c] = (value * (1. - bar) + accent[c] as f32 * bar) as u8;
            }
        }
    }
    for (i, height) in [16, 34, 52, 32, 18].into_iter().enumerate() {
        for y in (149 - height / 2)..(149 + height / 2) {
            for x in 613 + i * 12..620 + i * 12 {
                let offset = (y * W + x) * 3;
                rgb[offset..offset + 3].copy_from_slice(&accent);
            }
        }
    }
    accent
}
