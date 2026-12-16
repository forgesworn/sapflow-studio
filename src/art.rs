//! Offline title cards, drawn locally. These are deliberately distinct from OBS pictures.
use eframe::egui::{self, *};
pub const INK: Color32 = Color32::from_rgb(13, 16, 23);
pub const PANEL: Color32 = Color32::from_rgb(24, 29, 40);
pub const EDGE: Color32 = Color32::from_rgb(52, 60, 77);
pub const TEXT: Color32 = Color32::from_rgb(238, 241, 248);
pub const DIM: Color32 = Color32::from_rgb(164, 175, 195);
pub const TEAL: Color32 = Color32::from_rgb(85, 229, 193);
pub const BLUE: Color32 = Color32::from_rgb(154, 177, 255);
pub const GOLD: Color32 = Color32::from_rgb(255, 192, 111);

pub fn logo(ui: &mut Ui) {
    let (r, _) = ui.allocate_exact_size(vec2(29., 30.), Sense::hover());
    for (i, h) in [8., 18., 28., 16., 9.].iter().enumerate() {
        let c = pos2(r.left() + 3. + i as f32 * 5.5, r.center().y);
        ui.painter()
            .rect_filled(Rect::from_center_size(c, vec2(3.5, *h)), 2, TEAL);
    }
}

pub fn card(p: &Painter, rect: Rect, id: usize, scene: &str, title: &str, opacity: f32) {
    let mut p = p.with_clip_rect(rect.intersect(p.clip_rect()));
    p.set_opacity(opacity);
    let (top, base, sun) = match id % 5 {
        0 => ((54, 42, 103), (230, 111, 96), (255, 202, 119)),
        1 => ((18, 40, 85), (35, 176, 172), (146, 251, 216)),
        2 => ((47, 26, 82), (154, 85, 196), (242, 181, 241)),
        3 => ((39, 59, 113), (101, 136, 222), (219, 228, 255)),
        _ => ((47, 39, 69), (163, 89, 106), (255, 174, 135)),
    };
    let colour = |(r, g, b)| Color32::from_rgb(r, g, b);
    let xy = |x: f32, y: f32| {
        pos2(
            rect.left() + rect.width() * x,
            rect.top() + rect.height() * y,
        )
    };
    let mut sky = Mesh::default();
    for (pt, c) in [
        (rect.left_top(), top),
        (rect.right_top(), top),
        (rect.right_bottom(), base),
        (rect.left_bottom(), base),
    ] {
        sky.colored_vertex(pt, colour(c));
    }
    sky.add_triangle(0, 1, 2);
    sky.add_triangle(2, 3, 0);
    p.add(Shape::mesh(sky));
    for i in 0..62 {
        let x = ((i * 359 + id * 13) % 877) as f32 / 877.;
        let y = ((i * 227 + id * 72) % 613) as f32 / 990.;
        p.circle_filled(
            xy(x, y),
            if i % 8 == 0 { 1.15 } else { 0.62 },
            Color32::from_white_alpha(95),
        );
    }
    let centre = xy(0.765, 0.455);
    let radius = rect.height() * 0.214;
    for n in [1.65, 1.4, 1.18] {
        p.circle_filled(centre, radius * n, Color32::from_white_alpha(11));
    }
    p.circle_filled(centre, radius, colour(sun));
    for layer in 0..4 {
        let mut m = Mesh::default();
        let c = Color32::from_black_alpha([50, 75, 98, 147][layer]);
        for i in 0..=120 {
            let x = i as f32 / 120.;
            let a = (layer * 3 + id) as f32;
            let y = 0.58
                + layer as f32 * 0.098
                + 0.097 * (x * 6. + a).sin()
                + 0.047 * (x * 18. + a * 2.).sin()
                + 0.009 * (x * 69. + a).sin();
            m.colored_vertex(xy(x, y), c);
            m.colored_vertex(xy(x, 1.), c);
            if i > 0 {
                let n = i * 2;
                m.add_triangle(n - 2, n - 1, n);
                m.add_triangle(n - 1, n + 1, n);
            }
        }
        p.add(Shape::mesh(m));
    }
    let unit = rect.height() / 300.;
    let font = |h: f32| FontId::proportional((h * unit).max(10.));
    let label = |text: &str, y: f32, size: f32, colour: Color32| {
        let mut job =
            egui::text::LayoutJob::simple_singleline(text.to_string(), font(size), colour);
        job.wrap.max_width = rect.width() * 0.61;
        job.wrap.max_rows = 1;
        let galley = p.layout_job(job);
        p.galley(xy(0.075, y), galley, colour);
    };
    label(title, 0.274, 16., Color32::from_white_alpha(202));
    label(scene, 0.342, 39., Color32::WHITE);
    p.line_segment(
        [xy(0.075, 0.55), xy(0.165, 0.55)],
        Stroke::new(3. * unit, colour(sun)),
    );
    label(
        "REHEARSAL    /    TITLE CARD",
        0.854,
        11.5,
        Color32::from_white_alpha(195),
    );
}

pub fn picture(ui: &Ui, image: Option<&TextureHandle>, name: &str, colour: Color32, canvas: Rect) {
    ui.painter().rect_filled(canvas, 0, Color32::BLACK);
    if let Some(texture) = image {
        let full = texture.size_vec2();
        let size = full * (canvas.width() / full.x).min(canvas.height() / full.y);
        ui.painter().image(
            texture.id(),
            Rect::from_center_size(canvas.center(), size),
            Rect::from_min_max(Pos2::ZERO, pos2(1., 1.)),
            Color32::WHITE,
        );
    } else {
        ui.painter().text(
            canvas.center(),
            Align2::CENTER_CENTER,
            name,
            FontId::proportional(15.),
            colour,
        );
    }
}
