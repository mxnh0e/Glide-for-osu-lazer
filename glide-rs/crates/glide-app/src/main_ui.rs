//! Main Glide window: sidebar, top bar, quick stats, map + prediction, target
//! counts, map details and mods — laid out like the reference dashboard.

use crate::app::{note_is_fresh, parse_count_field, GlideApp, LiveView, TargetView};
use crate::theme;
use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, CursorIcon, Layout, Margin, Painter, Pos2, Rect,
    Response, RichText, Sense, Shape, Stroke, StrokeKind, TextEdit, TextWrapMode, Ui, UiBuilder,
    Vec2,
};
use std::f32::consts::FRAC_PI_2;
use std::time::Instant;

// ─────────────────────────── Layout constants ────────────────────────────────

const SIDEBAR_W: f32 = 248.0;
const TOPBAR_H: f32 = 56.0;

/// Dark text used on pink fills (same as the primary button text).
const INK: Color32 = Color32::from_rgb(0x24, 0x10, 0x1D);

/// Sidebar game-mode entries: label and icon kind. Clicking osu!mania
/// switches to the mania view.
const GAME_MODES: [(&str, u8); 4] = [
    ("osu!", 0),
    ("osu!taiko", 1),
    ("osu!catch", 2),
    ("osu!mania", 3),
];

// ─────────────────────────── Small helpers ───────────────────────────────────

fn card_inner(width: f32) -> f32 {
    (width - 36.0 - 2.0).max(120.0)
}

fn wrap_label(ui: &mut Ui, text: &str, font: egui::FontId, color: Color32) {
    ui.add(
        egui::Label::new(RichText::new(text).font(font).color(color))
            .wrap_mode(TextWrapMode::Wrap),
    );
}

fn divider(ui: &mut Ui) {
    ui.add_space(7.0);
    let (r, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
    ui.painter()
        .rect_filled(r, 0.0, theme::alpha(theme::BORDER, 160));
    ui.add_space(7.0);
}

/// Section caption in small caps, e.g. "PERFORMANCE BREAKDOWN".
fn caps(ui: &mut Ui, text: &str) -> egui::Response {
    ui.label(RichText::new(text).font(theme::semi(10.0)).color(theme::DIM))
}

/// Section heading shown above a content block (e.g. "Quick Statistics").
fn section_title(ui: &mut Ui, title: &str) {
    ui.label(
        RichText::new(title)
            .font(theme::bold(17.5))
            .color(theme::TEXT),
    );
    ui.add_space(8.0);
}

fn mmss(ms: i64) -> String {
    let total = (ms.max(0) / 1000) as u64;
    format!("{}:{:02}", total / 60, total % 60)
}

/// Paint a vertical gradient mesh inside `rect` through `(t, color)` stops
/// (t in 0..=1 from top to bottom).
fn vertical_gradient(p: &Painter, rect: Rect, stops: &[(f32, Color32)]) {
    if stops.len() < 2 {
        return;
    }
    let mut mesh = egui::Mesh::default();
    for (t, color) in stops {
        let y = rect.top() + rect.height() * t;
        mesh.colored_vertex(Pos2::new(rect.left(), y), *color);
        mesh.colored_vertex(Pos2::new(rect.right(), y), *color);
    }
    for i in 0..(stops.len() as u32 - 1) {
        let a = i * 2;
        let (b, c, d) = (a + 1, a + 2, a + 3);
        mesh.add_triangle(a, b, c);
        mesh.add_triangle(b, c, d);
    }
    p.add(Shape::mesh(mesh));
}

/// Mask the four corners of `rect` with the card colour so a square image
/// ends up with rounded corners.
fn mask_round_corners(p: &Painter, rect: Rect, r: f32, fill: Color32) {
    let corners = [
        (rect.left_top(), 1.0, 1.0),
        (rect.right_top(), -1.0, 1.0),
        (rect.left_bottom(), 1.0, -1.0),
        (rect.right_bottom(), -1.0, -1.0),
    ];
    for (corner, sx, sy) in corners {
        let cx = corner.x + sx * r;
        let cy = corner.y + sy * r;
        let mut pts = Vec::with_capacity(11);
        pts.push(corner);
        for i in 0..=8 {
            let t = (i as f32 / 8.0) * FRAC_PI_2;
            pts.push(Pos2::new(cx - sx * r * t.cos(), cy - sy * r * t.sin()));
        }
        p.add(Shape::convex_polygon(pts, fill, Stroke::NONE));
    }
}

/// Draw a texture cover-cropped (like CSS `object-fit: cover`) into `rect`.
fn paint_cover(p: &Painter, rect: Rect, tex: &egui::TextureHandle) {
    let tsize = tex.resolution_vec2();
    if tsize.x <= 0.0 || tsize.y <= 0.0 {
        return;
    }
    let img_ar = tsize.x / tsize.y;
    let rect_ar = rect.width() / rect.height();
    let (mut u0, mut v0, mut u1, mut v1) = (0.0_f32, 0.0_f32, 1.0_f32, 1.0_f32);
    if img_ar > rect_ar {
        let w = rect_ar / img_ar;
        u0 = (1.0 - w) / 2.0;
        u1 = u0 + w;
    } else {
        let h = img_ar / rect_ar;
        v0 = (1.0 - h) / 2.0;
        v1 = v0 + h;
    }
    let uv = Rect::from_min_max(Pos2::new(u0, v0), Pos2::new(u1, v1));
    p.image(tex.id(), rect, uv, Color32::WHITE);
}

/// Pill chip painted at a left edge; returns its width.
fn chip_at_left(p: &Painter, ui: &Ui, x: f32, center_y: f32, text: &str, color: Color32) -> f32 {
    let font = theme::semi(9.8);
    let tw = ui
        .painter()
        .layout_no_wrap(text.to_owned(), font.clone(), Color32::WHITE)
        .size()
        .x;
    let w = tw + 16.0;
    let rect = Rect::from_min_size(Pos2::new(x, center_y - 10.0), Vec2::new(w, 20.0));
    let radius = CornerRadius::same(10);
    p.rect_filled(rect, radius, Color32::from_rgba_unmultiplied(0x12, 0x10, 0x1E, 170));
    p.rect_stroke(
        rect,
        radius,
        Stroke::new(1.0, theme::alpha(color, 120)),
        StrokeKind::Inside,
    );
    p.text(rect.center(), Align2::CENTER_CENTER, text, font, color);
    w
}

/// Pill chip painted so its right edge is at `right`; returns its width.
fn chip_at_right(p: &Painter, ui: &Ui, right: f32, center_y: f32, text: &str, color: Color32) -> f32 {
    let font = theme::semi(9.8);
    let tw = ui
        .painter()
        .layout_no_wrap(text.to_owned(), font.clone(), Color32::WHITE)
        .size()
        .x;
    let w = tw + 16.0;
    let rect = Rect::from_min_size(Pos2::new(right - w, center_y - 10.0), Vec2::new(w, 20.0));
    let radius = CornerRadius::same(10);
    p.rect_filled(rect, radius, Color32::from_rgba_unmultiplied(0x12, 0x10, 0x1E, 170));
    p.rect_stroke(
        rect,
        radius,
        Stroke::new(1.0, theme::alpha(color, 120)),
        StrokeKind::Inside,
    );
    p.text(rect.center(), Align2::CENTER_CENTER, text, font, color);
    w
}

fn comp_dot(ui: &mut Ui, color: Color32, text: &str) {
    let (r, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
    ui.painter().circle_filled(r.center(), 3.5, color);
    ui.label(
        RichText::new(text)
            .font(theme::semi(12.0))
            .color(theme::MUTED),
    );
}

/// One "label + coloured dot" cell with the count input on the right.
fn count_field(
    ui: &mut Ui,
    width: f32,
    title: &str,
    color: Color32,
    value: &mut String,
    invalid: bool,
) {
    ui.allocate_ui_with_layout(
        Vec2::new(width, 36.0),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing.x = 7.0;
            let (r, _) = ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
            ui.painter().circle_filled(r.center(), 4.0, color);
            ui.label(RichText::new(title).font(theme::semi(13.5)).color(theme::TEXT));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let border = if invalid { theme::MISS } else { theme::BORDER };
                let frame = egui::Frame::new()
                    .fill(theme::INPUT_BG)
                    .corner_radius(CornerRadius::same(9))
                    .inner_margin(Margin::symmetric(10, 5))
                    .stroke(Stroke::new(1.0, border));
                ui.add(
                    TextEdit::singleline(value)
                        .font(theme::semi(15.0))
                        .text_color(color)
                        .hint_text(RichText::new("0").font(theme::semi(15.0)).color(theme::DIM))
                        .align(Align2::RIGHT_CENTER)
                        .desired_width(62.0)
                        .char_limit(9)
                        .frame(frame),
                );
            });
        },
    );
}

/// Paint a pill toggle switch inside `sw`.
fn paint_switch(p: &Painter, sw: Rect, on: bool, color: Color32) {
    let r = CornerRadius::same((sw.height() / 2.0).round() as u8);
    let (track, edge, knob_x, knob_col) = if on {
        (
            theme::alpha(color, 70),
            theme::alpha(color, 190),
            sw.right() - sw.height() / 2.0,
            theme::TEXT,
        )
    } else {
        (
            theme::alpha(theme::BORDER, 180),
            theme::alpha(theme::BORDER, 230),
            sw.left() + sw.height() / 2.0,
            theme::MUTED,
        )
    };
    p.rect_filled(sw, r, track);
    p.rect_stroke(sw, r, Stroke::new(1.0, edge), StrokeKind::Inside);
    p.circle_filled(
        Pos2::new(knob_x, sw.center().y),
        (sw.height() / 2.0 - 3.0).max(3.0),
        knob_col,
    );
}

/// Sidebar row: label on the left, pill switch on the right.
fn switch_row(ui: &mut Ui, width: f32, title: &str, on: &mut bool, color: Color32) -> bool {
    let (base, resp) = ui.allocate_exact_size(Vec2::new(width, 32.0), Sense::click());
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    let hovered = resp.hovered() || ui.rect_contains_pointer(base.expand(3.0));
    let t = theme::hover_anim(ui, resp.id, hovered);
    let s = 1.0 + 0.025 * t;
    let rect = theme::scale_rect(base, s);
    let p = ui.painter();
    if t > 0.0 {
        p.rect_filled(rect, CornerRadius::same(8), theme::alpha(theme::TEXT, (14.0 * t) as u8));
    }
    p.text(
        Pos2::new(rect.left() + 10.0 * s, rect.center().y),
        Align2::LEFT_CENTER,
        title,
        theme::semi(13.0 * s),
        theme::TEXT,
    );
    let sw = Rect::from_min_size(
        Pos2::new(rect.right() - (8.0 + 36.0) * s, rect.center().y - 10.0 * s),
        Vec2::new(36.0 * s, 20.0 * s),
    );
    paint_switch(p, sw, *on, color);
    if resp.clicked() {
        *on = !*on;
        return true;
    }
    false
}

/// Small painted nav icon (16 px area around `c`).
fn nav_glyph(p: &Painter, c: Pos2, kind: u8, color: Color32) {
    let stroke = Stroke::new(1.6, color);
    match kind {
        0 => {
            // osu! standard: hit circle with a centre dot.
            p.circle_stroke(c, 6.2, stroke);
            p.circle_filled(c, 2.2, color);
        }
        1 => {
            // osu!taiko: drum (two rings).
            p.circle_stroke(c, 6.2, stroke);
            p.circle_stroke(c, 2.6, Stroke::new(1.4, color));
        }
        2 => {
            // osu!catch: fruit above the catcher's bowl.
            p.circle_filled(Pos2::new(c.x, c.y - 2.8), 2.2, color);
            let mut pts = Vec::new();
            for i in 0..=8 {
                let a = std::f32::consts::PI * (0.12 + 0.76 * i as f32 / 8.0);
                pts.push(Pos2::new(c.x + a.cos() * 6.0, c.y - 0.8 + a.sin() * 6.0));
            }
            p.add(Shape::line(pts, stroke));
        }
        3 => {
            // osu!mania: four key lanes.
            for i in 0..4 {
                let x = c.x - 6.4 + i as f32 * 3.4;
                let r = Rect::from_min_size(Pos2::new(x, c.y - 5.5), Vec2::new(2.4, 11.0));
                p.rect_filled(r, CornerRadius::same(1), color);
            }
        }
        _ => {
            // Gear-ish dot for the bot group.
            p.circle_stroke(c, 3.4, stroke);
            for i in 0..6 {
                let a = i as f32 * std::f32::consts::TAU / 6.0;
                p.line_segment(
                    [
                        Pos2::new(c.x + a.cos() * 5.0, c.y + a.sin() * 5.0),
                        Pos2::new(c.x + a.cos() * 7.0, c.y + a.sin() * 7.0),
                    ],
                    Stroke::new(1.6, color),
                );
            }
        }
    }
}

/// Sidebar mode row; the selected mode is filled pink (UI only for now).
fn mode_row(ui: &mut Ui, width: f32, label: &str, glyph: u8, active: bool) -> Response {
    let (base, resp) = ui.allocate_exact_size(Vec2::new(width, 34.0), Sense::click());
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    let hovered = resp.hovered() || ui.rect_contains_pointer(base.expand(3.0));
    // Quick small swell on hover, slow ease back.
    let t = theme::hover_anim(ui, resp.id, hovered);
    let s = 1.0 + 0.03 * t;
    let rect = theme::scale_rect(base, s);
    let p = ui.painter();
    let radius = CornerRadius::same(10);
    let fg = if active { INK } else { theme::TEXT };
    if active {
        p.rect_filled(rect, radius, theme::PINK);
    } else if t > 0.0 {
        p.rect_filled(rect, radius, theme::alpha(theme::TEXT, (14.0 * t) as u8));
    }
    let icon_col = if active {
        INK
    } else {
        theme::mix(theme::MUTED, theme::TEXT, t)
    };
    nav_glyph(
        p,
        Pos2::new(rect.left() + 18.0 * s, rect.center().y),
        glyph,
        icon_col,
    );
    p.text(
        Pos2::new(rect.left() + 34.0 * s, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        theme::semi(14.0 * s),
        fg,
    );
    resp
}

/// Full-width rounded pill (the "home selector" slot in the reference).
fn selector_pill(ui: &mut Ui, width: f32, text: &str, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 34.0), Sense::hover());
    let p = ui.painter();
    let radius = CornerRadius::same(12);
    p.rect_filled(rect, radius, theme::INPUT_BG);
    p.rect_stroke(
        rect,
        radius,
        Stroke::new(1.0, theme::BORDER),
        StrokeKind::Inside,
    );
    let font = theme::semi(12.5);
    let gal = p.layout_no_wrap(text.to_owned(), font.clone(), color);
    let total = 12.0 + gal.size().x;
    let x = rect.center().x - total / 2.0;
    p.circle_filled(Pos2::new(x + 3.5, rect.center().y), 3.5, color);
    p.galley(
        Pos2::new(x + 12.0, rect.center().y - gal.size().y / 2.0),
        gal,
        color,
    );
}

/// "Bot" group header with a small chevron (always expanded).
fn group_header(ui: &mut Ui, width: f32, label: &str) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 26.0), Sense::hover());
    let p = ui.painter();
    nav_glyph(
        p,
        Pos2::new(rect.left() + 16.0, rect.center().y),
        4,
        theme::MUTED,
    );
    p.text(
        Pos2::new(rect.left() + 30.0, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        theme::semi(13.0),
        theme::MUTED,
    );
    let ch = Pos2::new(rect.right() - 12.0, rect.center().y);
    p.add(Shape::line(
        vec![
            Pos2::new(ch.x - 4.0, ch.y - 2.0),
            Pos2::new(ch.x, ch.y + 2.5),
            Pos2::new(ch.x + 4.0, ch.y - 2.0),
        ],
        Stroke::new(1.6, theme::DIM),
    ));
}

/// Top-bar hamburger circle; returns true on click.
fn menu_button(ui: &mut Ui) -> bool {
    let (base, resp) = ui.allocate_exact_size(Vec2::splat(30.0), Sense::click());
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    let hovered = resp.hovered() || ui.rect_contains_pointer(base.expand(3.0));
    let t = theme::hover_anim(ui, resp.id, hovered);
    let s = 1.0 + 0.09 * t;
    let rect = theme::scale_rect(base, s);
    let p = ui.painter();
    let fill = theme::mix(theme::PINK, Color32::from_rgb(0xFF, 0x82, 0xBB), t);
    p.circle_filled(rect.center(), 15.0 * s, fill);
    for i in -1..=1 {
        let y = rect.center().y + i as f32 * 4.5 * s;
        p.line_segment(
            [
                Pos2::new(rect.center().x - 6.0 * s, y),
                Pos2::new(rect.center().x + 6.0 * s, y),
            ],
            Stroke::new(2.0 * s, INK),
        );
    }
    resp.clicked()
}

/// Read-only map field in the top bar (styled like the reference search box).
fn map_field(ui: &mut Ui, width: f32, text: &str, has_map: bool) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 34.0), Sense::hover());
    let p = ui.painter();
    let radius = CornerRadius::same(17);
    p.rect_filled(rect, radius, theme::INPUT_BG);
    p.rect_stroke(
        rect,
        radius,
        Stroke::new(1.0, theme::BORDER),
        StrokeKind::Inside,
    );
    // Small magnifier glyph.
    let c = Pos2::new(rect.left() + 17.0, rect.center().y - 1.0);
    p.circle_stroke(c, 4.0, Stroke::new(1.5, theme::DIM));
    p.line_segment(
        [Pos2::new(c.x + 3.0, c.y + 3.0), Pos2::new(c.x + 6.5, c.y + 6.5)],
        Stroke::new(1.5, theme::DIM),
    );
    let max_w = (rect.width() - 44.0).max(20.0);
    let shown = theme::elide(ui.ctx(), text, theme::regular(13.0), max_w);
    p.text(
        Pos2::new(rect.left() + 30.0, rect.center().y),
        Align2::LEFT_CENTER,
        shown,
        theme::regular(13.0),
        if has_map { theme::TEXT } else { theme::DIM },
    );
}

/// Dark stat card with a centred label over a big value.
fn quick_stat_card(ui: &mut Ui, w: f32, label: &str, value: &str, color: Color32) {
    let (r, _) = ui.allocate_exact_size(Vec2::new(w, 72.0), Sense::hover());
    let p = ui.painter();
    let rad = CornerRadius::same(14);
    p.rect_filled(r, rad, theme::CARD);
    p.rect_stroke(r, rad, Stroke::new(1.0, theme::BORDER), StrokeKind::Inside);
    p.text(
        Pos2::new(r.center().x, r.center().y - 13.0),
        Align2::CENTER_CENTER,
        label,
        theme::semi(12.0),
        theme::MUTED,
    );
    let v = theme::elide(ui.ctx(), value, theme::bold(22.0), (w - 20.0).max(20.0));
    p.text(
        Pos2::new(r.center().x, r.center().y + 13.0),
        Align2::CENTER_CENTER,
        v,
        theme::bold(22.0),
        color,
    );
}

/// Grid card: coloured dot, label, and a value (plain text or a pink badge).
fn detail_card(ui: &mut Ui, w: f32, label: &str, value: &str, dot: Color32, badge: bool) {
    let (r, _) = ui.allocate_exact_size(Vec2::new(w, 44.0), Sense::hover());
    let p = ui.painter();
    let rad = CornerRadius::same(12);
    p.rect_filled(r, rad, theme::CARD);
    p.rect_stroke(r, rad, Stroke::new(1.0, theme::BORDER), StrokeKind::Inside);
    let cy = r.center().y;
    p.circle_filled(Pos2::new(r.left() + 16.0, cy), 4.0, dot);
    p.text(
        Pos2::new(r.left() + 28.0, cy),
        Align2::LEFT_CENTER,
        label,
        theme::semi(13.5),
        theme::TEXT,
    );
    if badge {
        let font = theme::semi(12.5);
        let gal = p.layout_no_wrap(value.to_owned(), font.clone(), INK);
        let bw = (gal.size().x + 18.0).max(28.0);
        let pill = Rect::from_min_size(
            Pos2::new(r.right() - 12.0 - bw, cy - 11.0),
            Vec2::new(bw, 22.0),
        );
        p.rect_filled(pill, CornerRadius::same(11), theme::PINK);
        p.galley(pill.center() - gal.size() / 2.0, gal, INK);
    } else {
        p.text(
            Pos2::new(r.right() - 14.0, cy),
            Align2::RIGHT_CENTER,
            value,
            theme::semi(15.5),
            theme::TEXT,
        );
    }
}

/// Rounded tag pill with a leading dot (mods row).
fn tag_pill(ui: &mut Ui, text: &str, color: Color32) -> Response {
    let font = theme::semi(12.0);
    let gal = ui.painter().layout_no_wrap(text.to_owned(), font.clone(), color);
    let w = gal.size().x + 38.0;
    let (r, resp) = ui.allocate_exact_size(Vec2::new(w, 28.0), Sense::hover());
    let p = ui.painter();
    let rad = CornerRadius::same(14);
    p.rect_filled(r, rad, theme::alpha(color, 36));
    p.rect_stroke(
        r,
        rad,
        Stroke::new(1.0, theme::alpha(color, 100)),
        StrokeKind::Inside,
    );
    p.circle_filled(Pos2::new(r.left() + 14.0, r.center().y), 3.5, color);
    p.galley(
        Pos2::new(r.left() + 24.0, r.center().y - gal.size().y / 2.0),
        gal,
        color,
    );
    resp
}

/// Compact footer stat box (Combo / Total hits / Effective misses).
fn footer_stat(ui: &mut Ui, w: f32, label: &str, value: &str, color: Color32) {
    let (r, _) = ui.allocate_exact_size(Vec2::new(w, 46.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(r, CornerRadius::same(10), theme::alpha(theme::SUB, 150));
    p.text(
        Pos2::new(r.left() + 10.0, r.top() + 14.0),
        Align2::LEFT_CENTER,
        label,
        theme::semi(9.5),
        theme::DIM,
    );
    let vfont = if w < 125.0 {
        theme::semi(13.0)
    } else {
        theme::semi(14.5)
    };
    let v = theme::elide(ui.ctx(), value, vfont.clone(), (w - 20.0).max(20.0));
    p.text(
        Pos2::new(r.left() + 10.0, r.top() + 31.0),
        Align2::LEFT_CENTER,
        v,
        vfont,
        color,
    );
}

/// Performance breakdown table: dark header row, one tinted row per skill.
fn breakdown_table(ui: &mut Ui, w: f32, comps: &[(&str, f64, f64); 4], accent: Color32) {
    let header_h = 26.0;
    let row_h = 27.0;
    let gap = 3.0;
    let (hr, _) = ui.allocate_exact_size(Vec2::new(w, header_h), Sense::hover());
    let p = ui.painter();
    p.rect_filled(hr, CornerRadius::same(8), theme::SUB);
    let hf = theme::semi(10.5);
    let cy = hr.center().y;
    p.text(
        Pos2::new(hr.left() + 12.0, cy),
        Align2::LEFT_CENTER,
        "Skill",
        hf.clone(),
        theme::MUTED,
    );
    p.text(
        Pos2::new(hr.left() + 0.40 * w, cy),
        Align2::RIGHT_CENTER,
        "Achieved PP",
        hf.clone(),
        theme::MUTED,
    );
    p.text(
        Pos2::new(hr.left() + 0.62 * w, cy),
        Align2::RIGHT_CENTER,
        "Maximum PP",
        hf.clone(),
        theme::MUTED,
    );
    p.text(
        Pos2::new(hr.left() + 0.66 * w, cy),
        Align2::LEFT_CENTER,
        "Share",
        hf,
        theme::MUTED,
    );
    ui.add_space(gap);

    for (name, val, best) in comps {
        let (rr, _) = ui.allocate_exact_size(Vec2::new(w, row_h), Sense::hover());
        let p = ui.painter();
        p.rect_filled(rr, CornerRadius::same(8), theme::alpha(theme::SUB, 130));
        let cy = rr.center().y;
        p.text(
            Pos2::new(rr.left() + 12.0, cy),
            Align2::LEFT_CENTER,
            *name,
            theme::semi(12.5),
            theme::TEXT,
        );
        p.text(
            Pos2::new(rr.left() + 0.40 * w, cy),
            Align2::RIGHT_CENTER,
            format!("{val:.1}"),
            theme::semi(12.5),
            theme::TEXT,
        );
        p.text(
            Pos2::new(rr.left() + 0.62 * w, cy),
            Align2::RIGHT_CENTER,
            format!("{best:.1}"),
            theme::semi(12.5),
            theme::MUTED,
        );
        let fraction = if *best > 0.0 {
            (*val / *best).clamp(0.0, 1.0) as f32
        } else {
            0.0
        };
        let pct_w = 34.0;
        let bar = Rect::from_min_size(
            Pos2::new(rr.left() + 0.66 * w, cy - 2.5),
            Vec2::new(
                (w - 0.66 * w - 12.0 - pct_w - 6.0).max(20.0),
                5.0,
            ),
        );
        let rad = CornerRadius::same(3);
        p.rect_filled(bar, rad, theme::alpha(theme::TEXT, 52));
        if fraction > 0.0 {
            let mut fill = bar;
            let fw = (bar.width() * fraction)
                .max(bar.height())
                .min(bar.width());
            fill.set_width(fw);
            p.rect_filled(fill, rad, accent);
        }
        p.text(
            Pos2::new(rr.right() - 12.0, cy),
            Align2::RIGHT_CENTER,
            format!("{:.0}%", fraction * 100.0),
            theme::semi(12.5),
            if fraction > 0.0 {
                theme::TEXT
            } else {
                theme::DIM
            },
        );
        ui.add_space(gap);
    }
}

/// Live-vs-target delta strip (same numbers as the overlay).
fn paint_delta_strip(
    ui: &Ui,
    p: &Painter,
    left: f32,
    inner_w: f32,
    top: f32,
    live: &LiveView,
    target: &TargetView,
) {
    let h = 54.0;
    let rect = Rect::from_min_size(Pos2::new(left, top), Vec2::new(inner_w, h));
    let radius = CornerRadius::same(12);
    p.rect_filled(rect, radius, theme::alpha(theme::SUB, 170));
    p.rect_stroke(
        rect,
        radius,
        Stroke::new(1.0, theme::alpha(theme::BORDER, 160)),
        StrokeKind::Inside,
    );

    let cell_w = inner_w / 3.0;
    let label_font = theme::semi(9.6);
    let value_font = theme::semi(15.5);
    let signed = |delta: f64, good: f64, warn: f64| -> Color32 {
        if delta >= good {
            theme::GOOD
        } else if delta >= warn {
            theme::WARN
        } else {
            theme::MISS
        }
    };
    let fmt = |value: f64, decimals: usize, unit: &str| -> String {
        let v = if value.abs() < 0.5 * 10f64.powi(-(decimals as i32)) {
            0.0
        } else {
            value
        };
        format!("{v:+.*}{unit}", decimals)
    };
    let _ = ui;

    let dpp = live.pp - target.pp;
    let cx = left + 14.0;
    p.text(
        Pos2::new(cx, top + 9.0),
        Align2::LEFT_TOP,
        "LIVE PP DELTA",
        label_font.clone(),
        theme::DIM,
    );
    p.text(
        Pos2::new(cx, top + 24.0),
        Align2::LEFT_TOP,
        fmt(dpp, 1, ""),
        value_font.clone(),
        signed(dpp, -0.05, -10.0),
    );

    let dacc = live.accuracy - target.acc_percent;
    let cx = left + cell_w + 12.0;
    p.text(
        Pos2::new(cx, top + 9.0),
        Align2::LEFT_TOP,
        "LIVE ACC DELTA",
        label_font.clone(),
        theme::DIM,
    );
    p.text(
        Pos2::new(cx, top + 24.0),
        Align2::LEFT_TOP,
        fmt(dacc, 2, "%"),
        value_font.clone(),
        signed(dacc, -0.005, -0.5),
    );

    let cx = left + 2.0 * cell_w + 12.0;
    p.text(
        Pos2::new(cx, top + 9.0),
        Align2::LEFT_TOP,
        "GRADE TARGET → LIVE",
        label_font.clone(),
        theme::DIM,
    );
    let live_rank = theme::grade_rank(&live.grade);
    let target_rank = theme::grade_rank(&target.grade);
    let color = if live_rank > target_rank {
        theme::GOOD
    } else if live_rank == target_rank {
        theme::MUTED
    } else {
        theme::WARN
    };
    let from = if target.grade.is_empty() {
        "-"
    } else {
        &target.grade
    };
    let to = if live.grade.is_empty() { "-" } else { &live.grade };
    p.text(
        Pos2::new(cx, top + 24.0),
        Align2::LEFT_TOP,
        format!("{from} → {to}"),
        value_font,
        color,
    );

    for i in 1..3 {
        let x = left + i as f32 * cell_w;
        p.line_segment(
            [Pos2::new(x, top + 12.0), Pos2::new(x, top + h - 12.0)],
            Stroke::new(1.0, theme::alpha(theme::BORDER, 140)),
        );
    }
}

// ─────────────────────────── GlideApp UI ─────────────────────────────────────

impl GlideApp {
    /// Subtle pink / purple glow on the dark background.
    pub fn paint_backdrop(&self, painter: &Painter, rect: Rect) {
        painter.rect_filled(rect, 0.0, theme::BG);
        let glow = |center: Pos2, base_r: f32, color: Color32, max_a: u8| {
            for (i, scale) in [1.0_f32, 0.72, 0.46, 0.24].iter().enumerate() {
                let a = (max_a as f32 * (0.34 + 0.22 * i as f32)) as u8;
                painter.circle_filled(center, base_r * scale, theme::alpha(color, a));
            }
        };
        glow(
            Pos2::new(rect.right() - 40.0, rect.top() - 60.0),
            430.0,
            theme::PINK,
            9,
        );
        glow(
            Pos2::new(rect.left() + 10.0, rect.bottom() + 90.0),
            470.0,
            theme::PURPLE,
            8,
        );
    }

    pub fn draw_main(&mut self, ui: &mut Ui) {
        let full = ui.max_rect();
        self.draw_sidebar(ui, full);
        let scroll_to_top = self.draw_topbar(ui, full);

        let content = Rect::from_min_max(
            egui::pos2(full.left() + SIDEBAR_W, full.top() + TOPBAR_H),
            full.max,
        );
        // Glow behind the scrolling content area.
        self.paint_backdrop(ui.painter(), content);

        let inner = content.shrink2(Vec2::new(22.0, 16.0));
        ui.scope_builder(
            UiBuilder::new()
                .max_rect(inner)
                .layout(Layout::top_down(Align::Min)),
            |ui| {
                let mut scroll = egui::ScrollArea::vertical()
                    .id_salt("glide-main-scroll")
                    .auto_shrink([false, false]);
                if scroll_to_top {
                    scroll = scroll.vertical_scroll_offset(0.0);
                }
                scroll.show(ui, |ui| {
                    let w = ui.available_width();
                    ui.add_space(2.0);

                    // Overview: note banner + quick statistics.
                    ui.allocate_ui_with_layout(
                        Vec2::new(w, 0.0),
                        Layout::top_down(Align::Min),
                        |ui| {
                            ui.set_width(w);
                            self.draw_overview_section(ui, w);
                        },
                    );
                    ui.add_space(16.0);

                    // Map card + target counts (left) and prediction (right).
                    ui.allocate_ui_with_layout(
                        Vec2::new(w, 0.0),
                        Layout::top_down(Align::Min),
                        |ui| {
                            ui.set_width(w);
                            self.draw_map_prediction_row(ui, w);
                        },
                    );
                    ui.add_space(16.0);

                    // Map details grid.
                    ui.allocate_ui_with_layout(
                        Vec2::new(w, 0.0),
                        Layout::top_down(Align::Min),
                        |ui| {
                            ui.set_width(w);
                            self.draw_details_section(ui, w);
                        },
                    );
                    ui.add_space(16.0);

                    // Mods pills.
                    ui.allocate_ui_with_layout(
                        Vec2::new(w, 0.0),
                        Layout::top_down(Align::Min),
                        |ui| {
                            ui.set_width(w);
                            self.draw_mods_section(ui, w);
                        },
                    );
                    ui.add_space(10.0);
                });
            },
        );
    }

    // ── Sidebar ──

    fn draw_sidebar(&mut self, ui: &mut Ui, full: Rect) {
        let rect = Rect::from_min_max(
            full.left_top(),
            egui::pos2(full.left() + SIDEBAR_W, full.bottom()),
        );
        ui.painter().rect_filled(rect, 0.0, theme::CARD);
        ui.painter().line_segment(
            [rect.right_top(), rect.right_bottom()],
            Stroke::new(1.0, theme::BORDER),
        );

        let inner = rect.shrink2(Vec2::new(16.0, 14.0));
        let w = inner.width();
        let running = self.controller.is_running();
        let armed = self.controller.armed;
        let mut start = false;
        let mut stop = false;

        ui.scope_builder(
            UiBuilder::new()
                .max_rect(inner)
                .layout(Layout::top_down(Align::Min)),
            |ui| {
                ui.set_width(w);

                // Avatar: the Glide ring icon in a round badge.
                let (ar, _) = ui.allocate_exact_size(Vec2::new(w, 56.0), Sense::hover());
                let ac = ar.center();
                let p = ui.painter();
                p.circle_filled(ac, 27.0, theme::SUB);
                p.circle_stroke(ac, 27.0, Stroke::new(1.0, theme::BORDER));
                p.circle_stroke(ac, 16.0, Stroke::new(3.0, theme::PINK));
                p.circle_filled(ac, 4.2, theme::PINK);
                ui.add_space(8.0);

                // Bot state in the selector slot.
                let (state_txt, state_col) = if running {
                    ("PLAYING", theme::PINK)
                } else if armed {
                    ("ARMED", theme::WARN)
                } else {
                    ("IDLE", theme::DIM)
                };
                selector_pill(ui, w, state_txt, state_col);
                ui.add_space(8.0);

                // Primary action (pink button slot).
                let can_start = self.derived.target.is_some();
                let start_title = if armed { "Start now" } else { "Start" };
                if theme::action_button(
                    ui,
                    Vec2::new(w, 40.0),
                    start_title,
                    Some("Q"),
                    &theme::btn_primary(),
                    can_start,
                )
                .clicked()
                {
                    start = true;
                }
                ui.add_space(10.0);

                // Game modes: the osu!mania row switches to the mania view.
                for (i, (label, glyph)) in GAME_MODES.iter().enumerate() {
                    if mode_row(ui, w, label, *glyph, self.ui_mode == i).clicked() {
                        self.ui_mode = i;
                        match i {
                            1 => self.taiko_request = true,
                            2 => self.catch_request = true,
                            3 => self.mania_request = true,
                            _ => {}
                        }
                    }
                }
                ui.add_space(10.0);

                // Bot group: stop + human-like movement.
                group_header(ui, w, "Bot");
                ui.add_space(2.0);
                if theme::action_button(
                    ui,
                    Vec2::new(w, 32.0),
                    "Stop",
                    Some("W"),
                    &theme::btn_stop(),
                    running || armed,
                )
                .clicked()
                {
                    stop = true;
                }
                ui.add_space(4.0);
                let mut human_like = self.controller.timing.human_like;
                if switch_row(
                    ui,
                    w,
                    "Human-like movement",
                    &mut human_like,
                    theme::PINK,
                ) {
                    self.controller.timing.human_like = human_like;
                }

                // Bottom block: mode, hotkeys and the live bot status.
                ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
                    ui.set_width(w);
                    let status_color = if self.controller.is_error {
                        theme::MISS
                    } else if running {
                        theme::PINK_SOFT
                    } else if armed {
                        theme::WARN
                    } else {
                        theme::MUTED
                    };
                    wrap_label(
                        ui,
                        &format!("● {}", self.controller.status),
                        theme::regular(12.0),
                        status_color,
                    );
                    ui.add_space(4.0);
                    wrap_label(
                        ui,
                        "Q starts now mid-play, or arms for the next play · W stops · F8 toggles the overlay",
                        theme::regular(10.5),
                        theme::DIM,
                    );
                    ui.add_space(4.0);
                    let mode_text = match (&self.derived.target, self.derived.target_mode) {
                        (Some(_), false) => {
                            "Mode: Perfect run — every object is hit Great.".to_owned()
                        }
                        (Some(tv), true) => format!(
                            "Mode: Target run — {} Great · {} Ok · {} Meh · {} Miss.",
                            tv.counts.great, tv.counts.ok, tv.counts.meh, tv.counts.miss
                        ),
                        (None, _) => {
                            "Mode: unavailable — fix the target counts to enable the bot."
                                .to_owned()
                        }
                    };
                    wrap_label(ui, &mode_text, theme::regular(11.0), theme::DIM);
                    ui.add_space(8.0);
                    let (lr, _) = ui.allocate_exact_size(Vec2::new(w, 1.0), Sense::hover());
                    ui.painter()
                        .rect_filled(lr, 0.0, theme::alpha(theme::BORDER, 170));
                });
            },
        );

        if start {
            self.on_q(Instant::now());
        }
        if stop {
            self.on_w();
        }
    }

    // ── Top bar ──

    fn draw_topbar(&mut self, ui: &mut Ui, full: Rect) -> bool {
        let rect = Rect::from_min_max(
            egui::pos2(full.left() + SIDEBAR_W, full.top()),
            egui::pos2(full.right(), full.top() + TOPBAR_H),
        );
        let p = ui.painter();
        p.rect_filled(rect, 0.0, theme::CARD);
        p.line_segment(
            [rect.left_bottom(), rect.right_bottom()],
            Stroke::new(1.0, theme::BORDER),
        );

        let inner = Rect::from_min_max(
            egui::pos2(rect.left() + 16.0, rect.top()),
            egui::pos2(rect.right() - 16.0, rect.bottom()),
        );
        let bm = self.snap.as_ref().and_then(|s| s.beatmap.as_ref());
        let map_text = match bm {
            Some(b) => format!("{} — {}", b.title, b.artist),
            None => "No beatmap selected".to_owned(),
        };

        let mut scroll_to_top = false;
        ui.scope_builder(
            UiBuilder::new()
                .max_rect(inner)
                .layout(Layout::left_to_right(Align::Center)),
            |ui| {
                if menu_button(ui) {
                    scroll_to_top = true;
                }
                ui.add_space(8.0);
                ui.label(
                    RichText::new("GLIDE")
                        .font(theme::bold(24.0))
                        .color(theme::PINK),
                );
                ui.add_space(5.0);
                ui.label(
                    RichText::new("for osu!lazer")
                        .font(theme::regular(12.0))
                        .color(theme::MUTED),
                );

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let (txt, col) = if self.tosu_connected {
                        ("Tosu connected", theme::GOOD)
                    } else {
                        ("Tosu offline", theme::MISS)
                    };
                    theme::status_pill(ui, txt, col);

                    let overlay_btn = theme::action_button(
                        ui,
                        Vec2::new(124.0, 34.0),
                        "Overlay",
                        Some("F8"),
                        &theme::btn_toggle(self.overlay_visible),
                        true,
                    );
                    if overlay_btn.clicked() {
                        self.overlay_visible = !self.overlay_visible;
                    }

                    let field_w = ui.available_width().max(80.0);
                    map_field(ui, field_w, &map_text, bm.is_some());
                });
            },
        );
        scroll_to_top
    }

    // ── Overview section: quick statistics ──

    fn draw_overview_section(&self, ui: &mut Ui, w: f32) {
        if note_is_fresh(&self.note) {
            if let Some((text, _)) = &self.note {
                egui::Frame::new()
                    .fill(theme::alpha(theme::WARN, 22))
                    .corner_radius(CornerRadius::same(12))
                    .inner_margin(Margin::symmetric(14, 9))
                    .stroke(Stroke::new(1.0, theme::alpha(theme::WARN, 80)))
                    .show(ui, |ui| {
                        ui.set_min_width((w - 30.0).max(100.0));
                        ui.label(
                            RichText::new(text)
                                .font(theme::semi(12.5))
                                .color(theme::WARN),
                        );
                    });
                ui.add_space(12.0);
            }
        }

        section_title(ui, "Quick Statistics");

        let bm = self.snap.as_ref().and_then(|s| s.beatmap.as_ref());
        let (stars, stars_col) = if let Some(b) = bm {
            if b.stars.total > 0.0 {
                let col = if b.stars.total >= 6.5 {
                    theme::PURPLE
                } else if b.stars.total >= 5.3 {
                    theme::PINK
                } else if b.stars.total >= 4.0 {
                    theme::GOLD
                } else {
                    theme::GOOD
                };
                (format!("★ {:.2}", b.stars.total), col)
            } else {
                ("–".to_owned(), theme::DIM)
            }
        } else {
            ("–".to_owned(), theme::DIM)
        };
        let mut bpm_s = "–".to_owned();
        let mut len_s = "–".to_owned();
        let mut combo_s = "–".to_owned();
        if let Some(b) = bm {
            let bpm = if b.bpm_realtime > 0.0 {
                b.bpm_realtime
            } else {
                b.bpm_common
            };
            if bpm > 0.0 {
                bpm_s = format!("{bpm:.0}");
            }
            let length_ms = if b.mp3_length > 0 {
                b.mp3_length
            } else {
                b.last_object_ms
            };
            if length_ms > 0 {
                len_s = mmss(length_ms);
            }
            if b.max_combo > 0 {
                combo_s = format!("{}x", b.max_combo);
            }
        }
        let dim_or = |c: Color32| if bm.is_some() { c } else { theme::DIM };

        let gap = 14.0;
        let cw = ((w - 3.0 * gap) / 4.0).max(80.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            quick_stat_card(ui, cw, "Stars", &stars, stars_col);
            quick_stat_card(ui, cw, "BPM", &bpm_s, dim_or(theme::PINK_SOFT));
            quick_stat_card(ui, cw, "Length", &len_s, dim_or(theme::TEXT));
            quick_stat_card(ui, cw, "Max Combo", &combo_s, dim_or(theme::TEXT));
        });
    }

    // ── Map + prediction row ──

    fn draw_map_prediction_row(&mut self, ui: &mut Ui, w: f32) {
        let gap = 16.0;
        let left_w = ((w - gap) * 0.44).max(260.0);
        let right_w = (w - gap - left_w).max(280.0);
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            ui.allocate_ui_with_layout(
                Vec2::new(left_w, 0.0),
                Layout::top_down(Align::Min),
                |ui| {
                    ui.set_width(left_w);
                    self.draw_map_card(ui, left_w);
                    ui.add_space(14.0);
                    self.draw_target_card(ui, left_w);
                },
            );
            ui.allocate_ui_with_layout(
                Vec2::new(right_w, 0.0),
                Layout::top_down(Align::Min),
                |ui| {
                    ui.set_width(right_w);
                    self.draw_prediction_card(ui, right_w);
                },
            );
        });
    }

    // ── Map card ──

    fn draw_map_card(&self, ui: &mut Ui, width: f32) {
        let inner = card_inner(width);
        let bm = self.snap.as_ref().and_then(|s| s.beatmap.as_ref());
        theme::card().show(ui, |ui| {
            ui.set_min_width(inner);
            ui.set_max_width(inner);

            let (rect, _) = ui.allocate_exact_size(Vec2::new(inner, 146.0), Sense::hover());
            let p = ui.painter().clone();
            let radius = 12.0;

            if let Some(b) = bm {
                // Banner background: map image (if any) + readability gradient.
                match &self.bg {
                    Some(bg) => {
                        paint_cover(&p, rect, &bg.tex);
                        vertical_gradient(
                            &p,
                            rect,
                            &[
                                (0.0, Color32::from_rgba_unmultiplied(0x0D, 0x0B, 0x18, 96)),
                                (0.45, Color32::from_rgba_unmultiplied(0x15, 0x12, 0x24, 200)),
                                (1.0, theme::CARD),
                            ],
                        );
                        mask_round_corners(&p, rect, radius, theme::CARD);
                    }
                    None => {
                        p.rect_filled(rect, CornerRadius::same(12), theme::SUB);
                        vertical_gradient(
                            &p,
                            rect,
                            &[
                                (0.0, theme::alpha(theme::PURPLE, 34)),
                                (0.5, theme::alpha(theme::SUB, 0)),
                                (1.0, theme::CARD),
                            ],
                        );
                        mask_round_corners(&p, rect, radius, theme::CARD);
                    }
                }

                // Top-left: ranked status chip.
                if !b.status.trim().is_empty() {
                    let status = b.status.trim().to_uppercase();
                    chip_at_left(
                        &p,
                        ui,
                        rect.left() + 14.0,
                        rect.top() + 22.0,
                        &status,
                        theme::PINK_SOFT,
                    );
                }

                // Top-right: active mods (or NM).
                let mods = &self.derived.mods;
                let mut rx = rect.right() - 14.0;
                if mods.is_empty() {
                    chip_at_right(&p, ui, rx, rect.top() + 22.0, "NM", theme::MUTED);
                } else {
                    for m in mods.iter().rev() {
                        let w = chip_at_right(
                            &p,
                            ui,
                            rx,
                            rect.top() + 22.0,
                            m,
                            theme::mod_color(m),
                        );
                        rx -= w + 5.0;
                    }
                }

                // Bottom text block (bottom-up): version/mapper, title, artist.
                let text_w = rect.width() - 28.0;
                let base = rect.bottom() - 12.0;
                let mut meta = format!("[{}]", b.version);
                if !b.mapper.is_empty() {
                    meta.push_str(&format!(" · mapped by {}", b.mapper));
                }
                let meta = theme::elide(ui.ctx(), &meta, theme::regular(11.0), text_w);
                p.text(
                    Pos2::new(rect.left() + 14.0, base),
                    Align2::LEFT_BOTTOM,
                    meta,
                    theme::regular(11.0),
                    theme::MUTED,
                );
                let title = theme::elide(ui.ctx(), &b.title, theme::bold(19.0), text_w);
                p.text(
                    Pos2::new(rect.left() + 14.0, base - 17.0),
                    Align2::LEFT_BOTTOM,
                    title,
                    theme::bold(19.0),
                    theme::TEXT,
                );
                let artist = theme::elide(ui.ctx(), &b.artist, theme::semi(12.0), text_w);
                p.text(
                    Pos2::new(rect.left() + 14.0, base - 46.0),
                    Align2::LEFT_BOTTOM,
                    artist,
                    theme::semi(12.0),
                    theme::TEXT,
                );

                ui.add_space(12.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(10.0, 4.0);
                    comp_dot(ui, theme::GREAT, &format!("{} circles", b.circles));
                    comp_dot(ui, theme::PINK, &format!("{} sliders", b.sliders));
                    comp_dot(ui, theme::GOLD, &format!("{} spinners", b.spinners));
                    if b.holds > 0 {
                        comp_dot(ui, theme::PURPLE, &format!("{} holds", b.holds));
                    }
                });
                if let Some(err) = &self.map_error {
                    ui.add_space(6.0);
                    wrap_label(
                        ui,
                        &format!("Bot unavailable — {err}."),
                        theme::regular(11.5),
                        theme::WARN,
                    );
                }
            } else {
                p.rect_filled(rect, CornerRadius::same(12), theme::SUB);
                p.text(
                    rect.center() - Vec2::new(0.0, 9.0),
                    Align2::CENTER_CENTER,
                    "No beatmap selected",
                    theme::bold(17.0),
                    theme::MUTED,
                );
                let hint = theme::elide(
                    ui.ctx(),
                    "Hover a map in osu! and it will appear here.",
                    theme::regular(12.0),
                    rect.width() - 24.0,
                );
                p.text(
                    rect.center() + Vec2::new(0.0, 13.0),
                    Align2::CENTER_CENTER,
                    hint,
                    theme::regular(12.0),
                    theme::DIM,
                );
            }
        });
    }

    // ── Prediction card ──

    fn draw_prediction_card(&self, ui: &mut Ui, width: f32) {
        let inner = card_inner(width);
        theme::card().show(ui, |ui| {
            ui.set_min_width(inner);
            ui.set_max_width(inner);

            theme::section_header(ui, "Prediction", |ui| {
                if let Some(tv) = &self.derived.target {
                    if tv.perfect {
                        theme::chip(ui, "PERFECT RUN", theme::GREAT);
                    } else {
                        theme::chip(ui, "CUSTOM TARGET", theme::PINK_SOFT);
                    }
                }
            });
            ui.add_space(6.0);

            let (target, pred) = match (&self.derived.target, &self.derived.prediction) {
                (Some(t), Some(p)) => (t, p),
                _ => {
                    let msg = if self.snap.is_none()
                        || self
                            .snap
                            .as_ref()
                            .map(|s| s.beatmap.is_none())
                            .unwrap_or(true)
                    {
                        "No map yet — hover a beatmap in osu!."
                    } else {
                        self.derived
                            .error_text
                            .as_deref()
                            .unwrap_or("Waiting for Tosu…")
                    };
                    let (rect, _) =
                        ui.allocate_exact_size(Vec2::new(inner, 150.0), Sense::hover());
                    let p = ui.painter();
                    p.rect_filled(rect, CornerRadius::same(12), theme::alpha(theme::SUB, 130));
                    let text = theme::elide(
                        ui.ctx(),
                        msg,
                        theme::semi(13.0),
                        rect.width() - 36.0,
                    );
                    p.text(
                        rect.center(),
                        Align2::CENTER_CENTER,
                        text,
                        theme::semi(13.0),
                        theme::MUTED,
                    );
                    return;
                }
            };

            // Main score row: grade badge, accuracy, PP.
            let (rect, _) = ui.allocate_exact_size(Vec2::new(inner, 82.0), Sense::hover());
            let p = ui.painter();
            let cy = rect.center().y;
            theme::paint_grade_badge(
                p,
                Pos2::new(rect.left() + 36.0, cy),
                32.0,
                &target.grade,
                27.0,
            );
            let x = rect.left() + 84.0;
            p.text(
                Pos2::new(x, rect.top() + 5.0),
                Align2::LEFT_TOP,
                format!("{:.2}%", target.acc_percent),
                theme::bold(33.0),
                theme::TEXT,
            );
            p.text(
                Pos2::new(x + 2.0, rect.bottom() - 9.0),
                Align2::LEFT_BOTTOM,
                "ACCURACY",
                theme::semi(9.8),
                theme::DIM,
            );
            p.text(
                Pos2::new(rect.right(), rect.top() + 5.0),
                Align2::RIGHT_TOP,
                format!("{:.1}", target.pp),
                theme::bold(33.0),
                theme::TEXT,
            );
            p.text(
                Pos2::new(rect.right(), rect.bottom() - 9.0),
                Align2::RIGHT_BOTTOM,
                "PERFORMANCE (PP)",
                theme::semi(9.8),
                theme::DIM,
            );

            // Live-vs-target strip when a play is on screen.
            if let Some(live) = &self.derived.live {
                ui.add_space(4.0);
                let (strip, _) =
                    ui.allocate_exact_size(Vec2::new(inner, 54.0), Sense::hover());
                let p = ui.painter().clone();
                paint_delta_strip(ui, &p, strip.left(), inner, strip.top(), live, target);
            }

            divider(ui);
            caps(ui, "PERFORMANCE BREAKDOWN");
            ui.add_space(5.0);

            // Achieved vs. maximum PP, then one table row per skill showing
            // how much of its perfect-play value the target keeps.
            let accent = theme::CYAN;
            let perfect = self.derived.perfect_prediction.as_ref();
            let (head, _) = ui.allocate_exact_size(Vec2::new(inner, 22.0), Sense::hover());
            {
                let p = ui.painter();
                let cy = head.center().y;
                let lf = theme::regular(11.5);
                let lw = p
                    .layout_no_wrap("Achieved PP".to_owned(), lf.clone(), Color32::WHITE)
                    .size()
                    .x;
                p.text(
                    Pos2::new(head.left(), cy),
                    Align2::LEFT_CENTER,
                    "Achieved PP",
                    lf,
                    accent,
                );
                p.text(
                    Pos2::new(head.left() + lw + 6.0, cy),
                    Align2::LEFT_CENTER,
                    format!("{:.1}", target.pp),
                    theme::bold(15.0),
                    accent,
                );
                if let Some(max) = perfect {
                    let mv = format!("{:.1}", max.pp);
                    let mf = theme::semi(12.0);
                    let mw = p
                        .layout_no_wrap(mv.clone(), mf.clone(), Color32::WHITE)
                        .size()
                        .x;
                    p.text(
                        Pos2::new(head.right(), cy),
                        Align2::RIGHT_CENTER,
                        mv,
                        mf,
                        theme::MUTED,
                    );
                    p.text(
                        Pos2::new(head.right() - mw - 5.0, cy),
                        Align2::RIGHT_CENTER,
                        "Maximum",
                        theme::regular(11.0),
                        theme::DIM,
                    );
                }
            }
            ui.add_space(6.0);
            let max_pred = perfect.unwrap_or(pred);
            let comps: [(&str, f64, f64); 4] = [
                ("Aim", pred.aim, max_pred.aim),
                ("Speed", pred.speed, max_pred.speed),
                ("Accuracy", pred.accuracy_pp, max_pred.accuracy_pp),
                ("Cognition", pred.cognition, max_pred.cognition),
            ];
            breakdown_table(ui, inner, &comps, accent);

            if pred.flashlight > 0.0 {
                ui.add_space(2.0);
                ui.label(
                    RichText::new(format!(
                        "Flashlight {:.1} pp · Reading {:.1} pp (both feed Cognition)",
                        pred.flashlight, pred.reading
                    ))
                    .font(theme::regular(10.5))
                    .color(theme::DIM),
                );
            }

            divider(ui);
            let max_combo = self
                .derived
                .difficulty
                .as_ref()
                .map(|d| d.max_combo)
                .unwrap_or(0);
            let eff = pred.effective_miss_count;
            let gap = 8.0;
            let cw = ((inner - 2.0 * gap) / 3.0).max(60.0);
            let combo_text = if max_combo > 0 {
                format!("{}x / {}x", pred.combo, max_combo)
            } else {
                format!("{}x", pred.combo)
            };
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                footer_stat(ui, cw, "COMBO", &combo_text, theme::TEXT);
                footer_stat(
                    ui,
                    cw,
                    "TOTAL HITS",
                    &format!("{}", pred.total_hits),
                    theme::TEXT,
                );
                footer_stat(
                    ui,
                    cw,
                    "EFFECTIVE MISSES",
                    &format!("{eff:.1}"),
                    if eff > 0.5 { theme::WARN } else { theme::TEXT },
                );
            });
        });
    }

    // ── Target counts card ──

    fn draw_target_card(&mut self, ui: &mut Ui, width: f32) {
        let inner = card_inner(width);
        let mut reset = false;
        theme::card().show(ui, |ui| {
            ui.set_min_width(inner);
            ui.set_max_width(inner);

            let any_text = self.inputs.any_text();
            theme::section_header(ui, "Target counts", |ui| {
                if theme::link_button(ui, "Reset", theme::PINK_SOFT, any_text).clicked() {
                    reset = true;
                }
            });
            ui.add_space(1.0);
            wrap_label(
                ui,
                "Enter the judgements you want. Blank fields count as 0, and every unassigned object is filled as a Great.",
                theme::regular(12.0),
                theme::MUTED,
            );
            ui.add_space(10.0);

            let raw_bad = |s: &str| parse_count_field(s).is_err();
            let bad_g = raw_bad(&self.inputs.great);
            let bad_o = raw_bad(&self.inputs.ok);
            let bad_m = raw_bad(&self.inputs.meh);
            let bad_x = raw_bad(&self.inputs.miss);

            count_field(ui, inner, "Great", theme::GREAT, &mut self.inputs.great, bad_g);
            ui.add_space(6.0);
            count_field(ui, inner, "Ok", theme::OK, &mut self.inputs.ok, bad_o);
            ui.add_space(6.0);
            count_field(ui, inner, "Meh", theme::MEH, &mut self.inputs.meh, bad_m);
            ui.add_space(6.0);
            count_field(ui, inner, "Miss", theme::MISS, &mut self.inputs.miss, bad_x);

            ui.add_space(9.0);
            if let Some(err) = &self.derived.error_text {
                wrap_label(ui, err, theme::regular(12.0), theme::MISS);
            } else if let (Some(tv), Some(norm)) = (&self.derived.target, &self.derived.normalize) {
                if tv.perfect {
                    wrap_label(
                        ui,
                        &format!(
                            "Perfect run — all {} objects are planned as Greats.",
                            tv.counts.total()
                        ),
                        theme::regular(12.0),
                        theme::GOOD,
                    );
                } else if norm.remaining > 0 {
                    wrap_label(
                        ui,
                        &format!(
                            "Auto-fill: +{} Unfilled → {} Greats in total ({} of {} objects assigned).",
                            norm.remaining,
                            tv.counts.great,
                            norm.requested,
                            norm.total
                        ),
                        theme::regular(12.0),
                        theme::GOOD,
                    );
                } else {
                    wrap_label(
                        ui,
                        &format!(
                            "All {} objects assigned — {} Greats / {} Ok / {} Meh / {} Miss.",
                            norm.total,
                            tv.counts.great,
                            tv.counts.ok,
                            tv.counts.meh,
                            tv.counts.miss
                        ),
                        theme::regular(12.0),
                        theme::GOOD,
                    );
                }
            } else if tv_hint_needed(self) {
                wrap_label(
                    ui,
                    "Waiting for Tosu to report a beatmap…",
                    theme::regular(12.0),
                    theme::DIM,
                );
            }
        });
        if reset {
            self.on_reset_counts();
        }
    }

    // ── Map details section ──

    fn draw_details_section(&self, ui: &mut Ui, w: f32) {
        section_title(ui, "Map details");

        let bm = self.snap.as_ref().and_then(|s| s.beatmap.as_ref());
        let mut items: Vec<(&str, String, Color32, bool)> = Vec::new();
        if let Some(b) = bm {
            items.push(("AR", format!("{:.1}", b.ar_converted), theme::MUTED, false));
            items.push(("OD", format!("{:.1}", b.od_converted), theme::MUTED, false));
            items.push(("CS", format!("{:.1}", b.cs_converted), theme::MUTED, false));
            items.push(("HP", format!("{:.1}", b.hp_converted), theme::MUTED, false));
            items.push(("Circles", b.circles.to_string(), theme::GREAT, true));
            items.push(("Sliders", b.sliders.to_string(), theme::PINK, true));
            items.push(("Spinners", b.spinners.to_string(), theme::GOLD, true));
            if b.holds > 0 {
                items.push(("Holds", b.holds.to_string(), theme::PURPLE, true));
            }
        } else {
            for l in ["AR", "OD", "CS", "HP"] {
                items.push((l, "–".to_owned(), theme::MUTED, false));
            }
        }

        let gap = 12.0;
        let cw = ((w - 2.0 * gap) / 3.0).max(80.0);
        let rows = (items.len() + 2) / 3;
        for (ri, chunk) in items.chunks(3).enumerate() {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for (label, value, color, badge) in chunk {
                    detail_card(ui, cw, label, value, *color, *badge);
                }
            });
            if ri + 1 < rows {
                ui.add_space(10.0);
            }
        }
    }

    // ── Mods section ──

    fn draw_mods_section(&self, ui: &mut Ui, _w: f32) {
        section_title(ui, "Mods");
        let mods = &self.derived.mods;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);
            if mods.is_empty() {
                tag_pill(ui, "NM", theme::MUTED);
            } else {
                for m in mods {
                    tag_pill(ui, m, theme::mod_color(m));
                }
            }
        });
    }
}

/// True when there is no map yet (so the target card shows its waiting hint
/// instead of an error).
fn tv_hint_needed(app: &GlideApp) -> bool {
    app.snap
        .as_ref()
        .map(|s| s.beatmap.is_none())
        .unwrap_or(true)
}
