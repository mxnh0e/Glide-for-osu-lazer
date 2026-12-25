//! osu!-inspired visual language: palette, fonts, cards, chips, grade badges
//! and custom-drawn buttons.

use eframe::egui::{
    self, Color32, CornerRadius, CursorIcon, FontData, FontDefinitions, FontFamily, FontId, Margin,
    Pos2, Rect, Response, RichText, Sense, Stroke, StrokeKind, TextStyle, Ui, Vec2,
};
use std::sync::Arc;

// ─────────────────────────── Palette ─────────────────────────────────────────

pub const BG: Color32 = Color32::from_rgb(0x12, 0x10, 0x1C);
pub const CARD: Color32 = Color32::from_rgb(0x1C, 0x19, 0x2B);
pub const SUB: Color32 = Color32::from_rgb(0x24, 0x20, 0x36);
pub const INPUT_BG: Color32 = Color32::from_rgb(0x12, 0x10, 0x1E);
pub const BORDER: Color32 = Color32::from_rgb(0x31, 0x2C, 0x47);
pub const TEXT: Color32 = Color32::from_rgb(0xF3, 0xF1, 0xFA);
pub const MUTED: Color32 = Color32::from_rgb(0xA3, 0x9D, 0xBC);
pub const DIM: Color32 = Color32::from_rgb(0x74, 0x6F, 0x8F);

pub const PINK: Color32 = Color32::from_rgb(0xFF, 0x66, 0xAA);
pub const PINK_SOFT: Color32 = Color32::from_rgb(0xFF, 0x9A, 0xC8);
pub const PURPLE: Color32 = Color32::from_rgb(0xA9, 0x8B, 0xFF);

pub const GREAT: Color32 = Color32::from_rgb(0x66, 0xCC, 0xFF);
pub const OK: Color32 = Color32::from_rgb(0x93, 0xD6, 0x4F);
pub const MEH: Color32 = Color32::from_rgb(0xFF, 0xCC, 0x33);
pub const MISS: Color32 = Color32::from_rgb(0xFF, 0x5C, 0x6C);

pub const GOLD: Color32 = Color32::from_rgb(0xFF, 0xD1, 0x66);
pub const SILVER: Color32 = Color32::from_rgb(0xE2, 0xE6, 0xF2);
pub const GOOD: Color32 = Color32::from_rgb(0x8F, 0xE0, 0x7A);
pub const WARN: Color32 = Color32::from_rgb(0xFF, 0xB4, 0x54);
pub const ORANGE: Color32 = Color32::from_rgb(0xFF, 0xA2, 0x4D);
pub const CYAN: Color32 = Color32::from_rgb(0x5F, 0xE0, 0xD0);

/// Straight (non-premultiplied) alpha helper.
pub fn alpha(c: Color32, a: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), a)
}

pub fn grade_color(grade: &str) -> Color32 {
    match grade {
        "XH" | "X" => GOLD,
        "SH" | "S" => SILVER,
        "A" => OK,
        "B" => GREAT,
        "C" => PURPLE,
        "D" => MISS,
        _ => DIM,
    }
}

/// Higher is better; used for grade deltas.
pub fn grade_rank(grade: &str) -> i32 {
    match grade {
        "XH" => 8,
        "X" => 7,
        "SH" => 6,
        "S" => 5,
        "A" => 4,
        "B" => 3,
        "C" => 2,
        "D" => 1,
        _ => 0,
    }
}

pub fn mod_color(acronym: &str) -> Color32 {
    match acronym {
        "DT" | "NC" => PINK,
        "HT" | "DC" => PURPLE,
        "HR" => MISS,
        "HD" => MEH,
        "FL" => ORANGE,
        "CL" | "SV2" => CYAN,
        "EZ" => OK,
        "NF" | "SO" => GREAT,
        _ => PINK_SOFT,
    }
}

// ─────────────────────────── Fonts ───────────────────────────────────────────

fn bold_family() -> FontFamily {
    FontFamily::Name(Arc::from("glide-bold"))
}

fn semi_family() -> FontFamily {
    FontFamily::Name(Arc::from("glide-semi"))
}

pub fn regular(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}

pub fn bold(size: f32) -> FontId {
    FontId::new(size, bold_family())
}

pub fn semi(size: f32) -> FontId {
    FontId::new(size, semi_family())
}

pub fn mono(size: f32) -> FontId {
    FontId::new(size, FontFamily::Monospace)
}

fn read_font(fonts: &mut FontDefinitions, key: &str, file: &str) -> bool {
    let path = std::path::Path::new(r"C:\Windows\Fonts").join(file);
    match std::fs::read(path) {
        Ok(bytes) => {
            let data = FontData::from_owned(bytes);
            fonts.font_data.insert(key.to_owned(), Arc::new(data));
            true
        }
        Err(_) => false,
    }
}

/// Install Segoe UI (regular / semibold / bold), Consolas and CJK/symbol
/// fallbacks. Falls back to egui's bundled fonts when a file is missing.
pub fn install_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let defaults = fonts.families.clone();
    let default_prop = defaults
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    let default_mono = defaults
        .get(&FontFamily::Monospace)
        .cloned()
        .unwrap_or_default();

    let has_regular = read_font(&mut fonts, "glide-regular", "segoeui.ttf");
    let has_semi = read_font(&mut fonts, "glide-semi", "seguisb.ttf");
    let has_bold = read_font(&mut fonts, "glide-bold", "segoeuib.ttf");
    let has_mono = read_font(&mut fonts, "glide-mono", "consola.ttf");
    let has_mono_bold = read_font(&mut fonts, "glide-mono-bold", "consolab.ttf");

    // Glyphs that Segoe UI lacks: stars, arrows, CJK map titles.
    let mut fallbacks: Vec<String> = Vec::new();
    for (key, file) in [
        ("glide-symbols", "seguisym.ttf"),
        ("glide-cjk-jp", "YuGothR.ttc"),
        ("glide-cjk-sc", "msyh.ttc"),
    ] {
        if read_font(&mut fonts, key, file) {
            fallbacks.push(key.to_owned());
        }
    }

    // Proportional family
    let mut prop = Vec::new();
    if has_regular {
        prop.push("glide-regular".to_owned());
    }
    prop.extend(fallbacks.iter().cloned());
    prop.extend(default_prop.iter().cloned());
    fonts.families.insert(FontFamily::Proportional, prop.clone());

    // Bold / semibold families
    let mut bold_list = Vec::new();
    if has_bold {
        bold_list.push("glide-bold".to_owned());
    } else if has_semi {
        bold_list.push("glide-semi".to_owned());
    }
    bold_list.extend(prop.iter().cloned());
    fonts.families.insert(bold_family(), bold_list.clone());

    let mut semi_list = Vec::new();
    if has_semi {
        semi_list.push("glide-semi".to_owned());
    } else if has_bold {
        semi_list.push("glide-bold".to_owned());
    }
    semi_list.extend(prop.iter().cloned());
    fonts.families.insert(semi_family(), semi_list);

    // Monospace family
    let mut mono_list = Vec::new();
    if has_mono {
        mono_list.push("glide-mono".to_owned());
    }
    if has_mono_bold {
        mono_list.push("glide-mono-bold".to_owned());
    }
    mono_list.extend(fallbacks.iter().cloned());
    mono_list.extend(default_mono);
    fonts.families.insert(FontFamily::Monospace, mono_list);

    ctx.set_fonts(fonts);
}

/// Apply the dark theme, spacing and text styles.
pub fn apply_style(ctx: &egui::Context) {
    ctx.set_theme(egui::ThemePreference::Dark);
    ctx.all_styles_mut(|style| {
        style.text_styles.insert(TextStyle::Heading, bold(26.0));
        style.text_styles.insert(TextStyle::Body, regular(14.5));
        style.text_styles.insert(TextStyle::Button, semi(14.5));
        style.text_styles.insert(TextStyle::Small, regular(11.5));
        style.text_styles.insert(TextStyle::Monospace, mono(13.0));
        style.spacing.item_spacing = Vec2::new(8.0, 8.0);
        style.spacing.button_padding = Vec2::new(12.0, 6.0);
        style.spacing.interact_size = Vec2::new(36.0, 28.0);
        style.animation_time = 0.08;

        let mut v = egui::Visuals::dark();
        v.override_text_color = Some(TEXT);
        v.panel_fill = BG;
        v.window_fill = CARD;
        v.window_stroke = Stroke::new(1.0, BORDER);
        v.window_corner_radius = CornerRadius::same(14);
        v.extreme_bg_color = INPUT_BG;
        v.faint_bg_color = SUB;
        v.hyperlink_color = PINK;
        v.selection.bg_fill = alpha(PINK, 110);
        v.selection.stroke = Stroke::new(1.0, TEXT);

        let w = &mut v.widgets;
        w.noninteractive.bg_fill = CARD;
        w.noninteractive.weak_bg_fill = CARD;
        w.noninteractive.bg_stroke = Stroke::new(1.0, BORDER);
        w.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);

        w.inactive.bg_fill = SUB;
        w.inactive.weak_bg_fill = SUB;
        w.inactive.bg_stroke = Stroke::new(1.0, BORDER);
        w.inactive.fg_stroke = Stroke::new(1.0, TEXT);

        w.hovered.bg_fill = Color32::from_rgb(0x31, 0x2C, 0x4A);
        w.hovered.weak_bg_fill = Color32::from_rgb(0x31, 0x2C, 0x4A);
        w.hovered.bg_stroke = Stroke::new(1.0, alpha(PINK, 160));
        w.hovered.fg_stroke = Stroke::new(1.0, TEXT);

        w.active.bg_fill = Color32::from_rgb(0x3B, 0x35, 0x59);
        w.active.weak_bg_fill = Color32::from_rgb(0x3B, 0x35, 0x59);
        w.active.bg_stroke = Stroke::new(1.0, PINK);
        w.active.fg_stroke = Stroke::new(1.0, TEXT);

        w.open.bg_fill = SUB;
        w.open.weak_bg_fill = SUB;
        w.open.bg_stroke = Stroke::new(1.0, BORDER);

        style.visuals = v;
    });
}

// ─────────────────────────── Layout helpers ──────────────────────────────────

pub fn card() -> egui::Frame {
    egui::Frame::new()
        .fill(CARD)
        .corner_radius(CornerRadius::same(16))
        .inner_margin(Margin::same(18))
        .stroke(Stroke::new(1.0, BORDER))
}

/// Section title + right-hand accessory laid out on one row.
pub fn section_header(ui: &mut Ui, title: &str, right: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(title).font(bold(17.0)).color(TEXT));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            right(ui);
        });
    });
}

pub fn chip(ui: &mut Ui, text: &str, color: Color32) -> Response {
    let font = semi(10.5);
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), font, color);
    let size = Vec2::new(galley.size().x + 16.0, 20.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(9), alpha(color, 28));
    p.rect_stroke(
        rect,
        CornerRadius::same(9),
        Stroke::new(1.0, alpha(color, 85)),
        StrokeKind::Inside,
    );
    let pos = rect.center() - galley.size() / 2.0;
    p.galley(pos, galley, color);
    resp
}

/// Rounded status pill with a leading dot: "Tosu connected", "LIVE", ...
pub fn status_pill(ui: &mut Ui, text: &str, color: Color32) -> Response {
    let font = semi(11.5);
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), font, color);
    let size = Vec2::new(galley.size().x + 36.0, 28.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(14), alpha(color, 22));
    p.rect_stroke(
        rect,
        CornerRadius::same(14),
        Stroke::new(1.0, alpha(color, 75)),
        StrokeKind::Inside,
    );
    p.circle_filled(Pos2::new(rect.left() + 14.0, rect.center().y), 3.5, color);
    let pos = Pos2::new(
        rect.left() + 24.0,
        rect.center().y - galley.size().y / 2.0,
    );
    p.galley(pos, galley, color);
    resp
}

/// Tiny label-over-value stat used in the map card.
#[allow(dead_code)]
pub fn mini_stat(ui: &mut Ui, label: &str, value: &str, value_color: Color32) {
    ui.vertical(|ui| {
        ui.label(RichText::new(label).font(semi(9.8)).color(DIM));
        ui.add_space(-3.0);
        ui.label(RichText::new(value).font(semi(15.0)).color(value_color));
    });
}

/// Draw a circular grade badge (osu!-style SS/S/A letter in a tinted ring).
pub fn paint_grade_badge(painter: &egui::Painter, center: Pos2, radius: f32, grade: &str, font_size: f32) {
    let color = grade_color(grade);
    painter.circle_filled(center, radius, alpha(color, 24));
    painter.circle_stroke(center, radius, Stroke::new(2.5, alpha(color, 230)));
    painter.circle_stroke(center, radius + 4.0, Stroke::new(1.0, alpha(color, 42)));
    let galley = painter.layout_no_wrap(grade.to_owned(), bold(font_size), color);
    painter.galley(center - galley.size() / 2.0, galley, color);
}

/// Shorten text with an ellipsis so it fits `max_width`.
pub fn elide(ctx: &egui::Context, text: &str, font: FontId, max_width: f32) -> String {
    let width = |s: &str| -> f32 {
        ctx.fonts_mut(|f| {
            f.layout(s.to_owned(), font.clone(), Color32::WHITE, f32::INFINITY)
                .size()
                .x
        })
    };
    if width(text) <= max_width {
        return text.to_owned();
    }
    let mut chars: Vec<char> = text.chars().collect();
    while !chars.is_empty() {
        chars.pop();
        let candidate = format!("{}…", chars.iter().collect::<String>());
        if width(&candidate) <= max_width {
            return candidate;
        }
    }
    "…".to_owned()
}

// ─────────────────────────── Hover animation ─────────────────────────────────

/// Apple-style hover feel: a quick, small swell on hover-in, then a slow
/// ease-out back to rest on hover-out. Returns 0..=1.
pub fn hover_anim(ui: &Ui, id: egui::Id, hovered: bool) -> f32 {
    let dt = ui.ctx().input(|i| i.stable_dt).clamp(0.0, 0.05);
    let key = id.with("glide-hover");
    let mut t: f32 = ui.ctx().data(|d| d.get_temp::<f32>(key)).unwrap_or(0.0);
    let target = if hovered { 1.0 } else { 0.0 };
    // Fast attack (~28 ms), slow release (~150 ms time constant).
    let tau = if hovered { 0.028 } else { 0.15 };
    let k = 1.0 - (-dt / tau).exp();
    t += (target - t) * k;
    if (target - t).abs() < 0.004 {
        t = target;
    }
    ui.ctx().data_mut(|d| d.insert_temp(key, t));
    if t != target {
        ui.ctx().request_repaint();
    }
    t
}

/// Scale a rectangle about its centre.
pub fn scale_rect(rect: Rect, s: f32) -> Rect {
    Rect::from_center_size(rect.center(), rect.size() * s)
}

/// Blend two colours: `t` = 0 gives `a`, `t` = 1 gives `b`.
pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let f = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t.clamp(0.0, 1.0)).round() as u8;
    Color32::from_rgba_unmultiplied(
        f(a.r(), b.r()),
        f(a.g(), b.g()),
        f(a.b(), b.b()),
        f(a.a(), b.a()),
    )
}

// ─────────────────────────── Custom buttons ──────────────────────────────────

#[derive(Clone, Copy)]
pub struct ButtonStyle {
    pub fill: Color32,
    pub hover: Color32,
    pub fg: Color32,
    pub border: Option<Color32>,
}

pub fn btn_primary() -> ButtonStyle {
    ButtonStyle {
        fill: PINK,
        hover: Color32::from_rgb(0xFF, 0x82, 0xBB),
        fg: Color32::from_rgb(0x24, 0x10, 0x1D),
        border: None,
    }
}

pub fn btn_stop() -> ButtonStyle {
    ButtonStyle {
        fill: SUB,
        hover: Color32::from_rgb(0x3A, 0x25, 0x38),
        fg: Color32::from_rgb(0xFF, 0xB3, 0xBE),
        border: Some(alpha(MISS, 110)),
    }
}

pub fn btn_toggle(on: bool) -> ButtonStyle {
    if on {
        ButtonStyle {
            fill: alpha(PINK, 34),
            hover: alpha(PINK, 52),
            fg: PINK_SOFT,
            border: Some(alpha(PINK, 120)),
        }
    } else {
        ButtonStyle {
            fill: SUB,
            hover: Color32::from_rgb(0x31, 0x2C, 0x4A),
            fg: MUTED,
            border: Some(BORDER),
        }
    }
}

/// Fully custom-painted button with optional key hint chip (e.g. "Q").
pub fn action_button(
    ui: &mut Ui,
    size: Vec2,
    title: &str,
    key: Option<&str>,
    style: &ButtonStyle,
    enabled: bool,
) -> Response {
    let (base_rect, resp) = ui.allocate_exact_size(size, if enabled { Sense::click() } else { Sense::hover() });
    let resp = if enabled {
        resp.on_hover_cursor(CursorIcon::PointingHand)
    } else {
        resp
    };
    let hovered = enabled && (resp.hovered() || ui.rect_contains_pointer(base_rect.expand(4.0)));
    let down = enabled && resp.is_pointer_button_down_on();
    // Quick small swell on hover, slow ease back; slight press-in while held.
    let t = if enabled { hover_anim(ui, resp.id, hovered) } else { 0.0 };
    let s = 1.0 + 0.035 * t - if down { 0.02 } else { 0.0 };
    let rect = scale_rect(base_rect, s);
    let size = rect.size();
    let radius = CornerRadius::same((size.y * 0.28).min(14.0) as u8);
    let p = ui.painter();

    if !enabled {
        p.rect_filled(rect, radius, Color32::from_rgb(0x25, 0x22, 0x35));
        p.rect_stroke(
            rect,
            radius,
            Stroke::new(1.0, alpha(BORDER, 130)),
            StrokeKind::Inside,
        );
    } else {
        let fill = if hovered || down { style.hover } else { style.fill };
        p.rect_filled(rect, radius, fill);
        match style.border {
            Some(b) => {
                p.rect_stroke(rect, radius, Stroke::new(1.0, b), StrokeKind::Inside);
            }
            None => {
                if hovered {
                    p.rect_stroke(
                        rect.expand(1.5),
                        radius,
                        Stroke::new(1.5, alpha(style.fill, 70)),
                        StrokeKind::Outside,
                    );
                }
            }
        }
    }
    let fg = if enabled { style.fg } else { Color32::from_rgb(0x5A, 0x55, 0x73) };

    let title_font = bold((size.y * 0.34).clamp(13.0, 16.5));
    let title_galley = p.layout_no_wrap(title.to_owned(), title_font, fg);
    let title_w = title_galley.size().x;
    let key_galley = key.map(|k| p.layout_no_wrap(k.to_owned(), semi(11.0 * s), fg));
    let key_w = key_galley
        .as_ref()
        .map(|g| (g.size().x + 13.0).max(22.0))
        .unwrap_or(0.0);
    let gap = if key.is_some() { 9.0 } else { 0.0 };
    let total_w = title_w + gap + key_w;
    let start_x = rect.center().x - total_w / 2.0;
    let title_pos = Pos2::new(start_x, rect.center().y - title_galley.size().y / 2.0);
    p.galley(title_pos, title_galley, fg);
    if let (Some(g), Some(_)) = (key_galley, key) {
        let chip_h = (size.y * 0.44).clamp(18.0, 22.0);
        let chip_rect = Rect::from_min_size(
            Pos2::new(start_x + title_w + gap, rect.center().y - chip_h / 2.0),
            Vec2::new(key_w, chip_h),
        );
        let chip_fill = if enabled {
            match style.border {
                Some(_) => alpha(fg, 26),
                None => alpha(fg, 34),
            }
        } else {
            alpha(fg, 24)
        };
        p.rect_filled(chip_rect, CornerRadius::same(6), chip_fill);
        let pos = chip_rect.center() - g.size() / 2.0;
        p.galley(pos, g, fg);
    }
    resp
}

/// Small flat text button (used for "Reset").
pub fn link_button(ui: &mut Ui, text: &str, color: Color32, enabled: bool) -> Response {
    let font = semi(12.0);
    let galley = ui.painter().layout_no_wrap(text.to_owned(), font.clone(), color);
    let size = Vec2::new(galley.size().x + 14.0, 24.0);
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (base_rect, resp) = ui.allocate_exact_size(size, sense);
    let resp = if enabled {
        resp.on_hover_cursor(CursorIcon::PointingHand)
    } else {
        resp
    };
    let hovered = enabled && (resp.hovered() || ui.rect_contains_pointer(base_rect.expand(3.0)));
    let t = if enabled { hover_anim(ui, resp.id, hovered) } else { 0.0 };
    let s = 1.0 + 0.07 * t;
    let rect = scale_rect(base_rect, s);
    let c = if !enabled {
        DIM
    } else if hovered {
        TEXT
    } else {
        color
    };
    if enabled && t > 0.0 {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(8), alpha(c, (20.0 * t) as u8));
    }
    let g = ui
        .painter()
        .layout_no_wrap(text.to_owned(), semi(12.0 * s), c);
    let pos = rect.center() - g.size() / 2.0;
    ui.painter().galley(pos, g, c);
    resp
}

/// Paint a small rounded progress bar and return nothing.
pub fn paint_bar(painter: &egui::Painter, rect: Rect, fraction: f32, color: Color32) {
    let radius = CornerRadius::same((rect.height() / 2.0).round() as u8);
    painter.rect_filled(rect, radius, Color32::from_rgb(0x2A, 0x26, 0x40));
    let f = fraction.clamp(0.0, 1.0);
    if f > 0.0 {
        let mut fill = rect;
        fill.set_width((rect.width() * f).max(rect.height()));
        fill.set_right(fill.left() + (rect.width() * f).max(rect.height()).min(rect.width()));
        painter.rect_filled(fill, radius, color);
    }
}
