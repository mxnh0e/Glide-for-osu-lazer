//! Glide for osu!lazer — desktop app entry point.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod controller;
mod feed;
mod main_ui;
mod catch;
mod mania;
mod overlay;
mod taiko;
mod theme;
mod tosu_bundle;

use eframe::egui;

const APP_NAME: &str = "Glide for osu!lazer";
/// Window title while the osu!mania tab is active.
const MANIA_TITLE: &str = "Glide for osu!lazer — osu!mania";
const TAIKO_TITLE: &str = "Glide for osu!lazer — osu!taiko";
const CATCH_TITLE: &str = "Glide for osu!lazer — osu!catch";

/// Height of the custom title bar drawn at the top of the window (the window
/// has no native decorations).
const TITLEBAR_H: f32 = 34.0;

/// Simple generated icon: dark rounded square with a pink ring and dot.
fn make_icon() -> egui::IconData {
    const S: usize = 64;
    let mut rgba = vec![0u8; S * S * 4];
    let r = 14.0_f32;
    for y in 0..S {
        for x in 0..S {
            let fx = x as f32 + 0.5;
            let fy = y as f32 + 0.5;
            // Rounded-square coverage (signed distance to rounded rect).
            let qx = ((fx - 32.0).abs() - (32.0 - r)).max(0.0);
            let qy = ((fy - 32.0).abs() - (32.0 - r)).max(0.0);
            let dist = (qx * qx + qy * qy).sqrt() - r;
            let bg_a = (0.5 - dist).clamp(0.0, 1.0);
            if bg_a <= 0.0 {
                continue;
            }
            // Dark background.
            let mut c = [0x1C, 0x19, 0x2B];
            let d = ((fx - 32.0).powi(2) + (fy - 32.0).powi(2)).sqrt();
            // Pink ring.
            let ring = (1.0 - (d - 19.0).abs() / 3.2).clamp(0.0, 1.0);
            // Pink center dot.
            let dot = (1.0 - (d - 5.0) / 2.0).clamp(0.0, 1.0);
            let pink = ring.max(dot);
            c[0] = (c[0] as f32 + (0xFFu8 as f32 - c[0] as f32) * pink) as u8;
            c[1] = (c[1] as f32 + (0x66u8 as f32 - c[1] as f32) * pink) as u8;
            c[2] = (c[2] as f32 + (0xAAu8 as f32 - c[2] as f32) * pink) as u8;
            let i = (y * S + x) * 4;
            rgba[i] = c[0];
            rgba[i + 1] = c[1];
            rgba[i + 2] = c[2];
            rgba[i + 3] = (bg_a * 255.0) as u8;
        }
    }
    egui::IconData {
        rgba,
        width: S as u32,
        height: S as u32,
    }
}

// ─────────────────────────── Title bar ───────────────────────────────────────

/// Title-bar gradient stops (left → right): dark indigo, plum, rose.
fn bar_stops() -> [(f32, egui::Color32); 4] {
    [
        (0.0, egui::Color32::from_rgb(0x22, 0x1C, 0x38)),
        (0.38, egui::Color32::from_rgb(0x2E, 0x23, 0x4A)),
        (0.72, egui::Color32::from_rgb(0x42, 0x27, 0x4D)),
        (1.0, egui::Color32::from_rgb(0x5E, 0x2D, 0x55)),
    ]
}

/// Fill `rect` with a horizontal, multi-stop colour gradient.
fn gradient_rect(p: &egui::Painter, rect: egui::Rect, stops: &[(f32, egui::Color32)]) {
    let mut mesh = egui::Mesh::default();
    for (t, c) in stops {
        let x = rect.left() + rect.width() * *t;
        mesh.colored_vertex(egui::pos2(x, rect.top()), *c);
        mesh.colored_vertex(egui::pos2(x, rect.bottom()), *c);
    }
    for i in 0..stops.len() - 1 {
        let a = (i * 2) as u32;
        mesh.add_triangle(a, a + 1, a + 2);
        mesh.add_triangle(a + 2, a + 1, a + 3);
    }
    p.add(egui::Shape::mesh(mesh));
}

/// One Glide window. The sidebar's game-mode tabs switch between the
/// osu!standard view and the osu!mania view; both keep their own state, so
/// switching back restores the previous map, counts and overlay state.
struct RootApp {
    osu: app::GlideApp,
    taiko: taiko::app::GlideApp,
    catch: catch::app::GlideApp,
    mania: mania::app::GlideApp,
    active: usize,
}

impl RootApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let osu = app::GlideApp::new(cc);
        let taiko = taiko::app::GlideApp::new(cc);
        let catch = catch::app::GlideApp::new(cc);
        let mania = mania::app::GlideApp::new(cc);
        // The osu!standard view is shown first, so its style must win.
        theme::apply_style(&cc.egui_ctx);
        Self {
            osu,
            taiko,
            catch,
            mania,
            active: 0,
        }
    }

    /// Self-drawn title bar: gradient strip, ring icon + window title on the
    /// left, minimise / maximise / close buttons on the right. Dragging it
    /// moves the window; double-clicking toggles maximise.
    fn draw_title_bar(&self, ui: &mut egui::Ui, full: egui::Rect, ctx: &egui::Context) {
        let rect = egui::Rect::from_min_max(
            full.min,
            egui::pos2(full.right(), full.top() + TITLEBAR_H),
        );
        let btn_w = 46.0;
        let close_rect =
            egui::Rect::from_min_max(egui::pos2(rect.right() - btn_w, rect.top()), rect.max);
        let max_rect = close_rect.translate(egui::vec2(-btn_w, 0.0));
        let min_rect = close_rect.translate(egui::vec2(-2.0 * btn_w, 0.0));

        // Drag area first, window buttons on top of it so they win clicks.
        let drag = ui.interact(
            rect,
            egui::Id::unique("glide-titlebar-drag"),
            egui::Sense::click_and_drag(),
        );
        let min_btn = ui
            .interact(min_rect, egui::Id::unique("glide-titlebar-min"), egui::Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        let max_btn = ui
            .interact(max_rect, egui::Id::unique("glide-titlebar-max"), egui::Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        let close_btn = ui
            .interact(close_rect, egui::Id::unique("glide-titlebar-close"), egui::Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand);

        let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
        if close_btn.clicked() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        } else if max_btn.clicked() || drag.double_clicked() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
        } else if min_btn.clicked() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
        } else if drag.drag_started_by(egui::PointerButton::Primary) {
            ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }

        let p = ui.painter().with_clip_rect(rect);

        // Background: gradient, a soft pink glow toward the right end, a thin
        // gloss line on top and a purple → pink accent line at the bottom.
        gradient_rect(&p, rect, &bar_stops());
        p.circle_filled(
            egui::pos2(rect.right() - 70.0, rect.center().y),
            150.0,
            theme::alpha(theme::PINK, 26),
        );
        p.circle_filled(
            egui::pos2(rect.right() - 60.0, rect.center().y),
            80.0,
            theme::alpha(theme::PINK, 18),
        );
        p.rect_filled(
            egui::Rect::from_min_max(rect.min, egui::pos2(rect.right(), rect.top() + 1.0)),
            0.0,
            egui::Color32::from_white_alpha(10),
        );
        let edge = egui::Rect::from_min_max(
            egui::pos2(rect.left(), rect.bottom() - 1.0),
            rect.max,
        );
        gradient_rect(
            &p,
            edge,
            &[
                (0.0, theme::alpha(theme::PURPLE, 70)),
                (0.5, theme::alpha(theme::PINK, 80)),
                (1.0, theme::alpha(theme::PINK, 140)),
            ],
        );

        // Ring icon + window title on the left.
        let cy = rect.center().y;
        let icon_c = egui::pos2(rect.left() + 19.0, cy);
        p.circle_stroke(icon_c, 5.6, egui::Stroke::new(1.8, theme::PINK));
        p.circle_filled(icon_c, 2.0, theme::PINK);
        let title = match self.active {
            1 => TAIKO_TITLE,
            2 => CATCH_TITLE,
            3 => MANIA_TITLE,
            _ => APP_NAME,
        };
        let title_col = egui::Color32::from_rgb(0xCB, 0xC5, 0xE4);
        let galley = p.layout_no_wrap(title.to_owned(), theme::semi(12.5), title_col);
        p.galley(
            egui::pos2(rect.left() + 32.0, cy - galley.size().y / 2.0),
            galley,
            title_col,
        );

        // Window buttons.
        let glyph = egui::Color32::from_rgb(0xBD, 0xB7, 0xD6);
        let glyph_hot = egui::Color32::from_rgb(0xFF, 0xFF, 0xFF);
        let draw_bg = |r: egui::Rect, hot: bool, down: bool, close: bool| {
            if !(hot || down) {
                return;
            }
            let area = r.shrink2(egui::vec2(8.0, 5.0));
            let fill = if close {
                if down {
                    egui::Color32::from_rgb(0xB0, 0x32, 0x42)
                } else {
                    egui::Color32::from_rgb(0xD8, 0x3F, 0x50)
                }
            } else if down {
                egui::Color32::from_white_alpha(36)
            } else {
                egui::Color32::from_white_alpha(20)
            };
            p.rect_filled(area, egui::CornerRadius::same(7), fill);
        };

        // Minimise: a short horizontal line.
        let min_hot = min_btn.hovered();
        let min_down = min_btn.is_pointer_button_down_on();
        draw_bg(min_rect, min_hot, min_down, false);
        let c = if min_hot || min_down { glyph_hot } else { glyph };
        let lc = min_rect.center();
        p.line_segment(
            [
                egui::pos2(lc.x - 5.0, lc.y + 0.5),
                egui::pos2(lc.x + 5.0, lc.y + 0.5),
            ],
            egui::Stroke::new(1.4, c),
        );

        // Maximise (single square) / restore (two overlapping squares).
        let max_hot = max_btn.hovered();
        let max_down = max_btn.is_pointer_button_down_on();
        draw_bg(max_rect, max_hot, max_down, false);
        let c = if max_hot || max_down { glyph_hot } else { glyph };
        let mc = max_rect.center();
        if maximized {
            let ox = mc.x - 0.75;
            let oy = mc.y - 0.75;
            let st = egui::Stroke::new(1.3, c);
            let back = [
                egui::pos2(ox - 1.5, oy - 1.5),
                egui::pos2(ox - 1.5, oy - 5.0),
                egui::pos2(ox + 6.5, oy - 5.0),
                egui::pos2(ox + 6.5, oy + 3.0),
                egui::pos2(ox + 3.0, oy + 3.0),
            ];
            for pair in back.windows(2) {
                p.line_segment([pair[0], pair[1]], st);
            }
            p.rect_stroke(
                egui::Rect::from_min_max(
                    egui::pos2(ox - 5.0, oy - 1.5),
                    egui::pos2(ox + 3.0, oy + 6.5),
                ),
                egui::CornerRadius::same(1),
                st,
                egui::StrokeKind::Middle,
            );
        } else {
            p.rect_stroke(
                egui::Rect::from_center_size(mc, egui::vec2(10.0, 10.0)),
                egui::CornerRadius::same(2),
                egui::Stroke::new(1.3, c),
                egui::StrokeKind::Middle,
            );
        }

        // Close: an X.
        let close_hot = close_btn.hovered();
        let close_down = close_btn.is_pointer_button_down_on();
        draw_bg(close_rect, close_hot, close_down, true);
        let c = if close_hot || close_down { glyph_hot } else { glyph };
        let cc = close_rect.center();
        let st = egui::Stroke::new(1.5, c);
        p.line_segment(
            [
                egui::pos2(cc.x - 4.6, cc.y - 4.6),
                egui::pos2(cc.x + 4.6, cc.y + 4.6),
            ],
            st,
        );
        p.line_segment(
            [
                egui::pos2(cc.x + 4.6, cc.y - 4.6),
                egui::pos2(cc.x - 4.6, cc.y + 4.6),
            ],
            st,
        );
    }
}

impl eframe::App for RootApp {
    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        match self.active {
            1 => self.taiko.clear_color(visuals),
            2 => self.catch.clear_color(visuals),
            3 => self.mania.clear_color(visuals),
            _ => self.osu.clear_color(visuals),
        }
    }

    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        match self.active {
            1 => self.taiko.logic(ctx, frame),
            2 => self.catch.logic(ctx, frame),
            3 => self.mania.logic(ctx, frame),
            _ => self.osu.logic(ctx, frame),
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let full = ui.max_rect();
        let body = egui::Rect::from_min_max(
            egui::pos2(full.left(), full.top() + TITLEBAR_H),
            full.max,
        );
        ui.scope_builder(
            egui::UiBuilder::new()
                .max_rect(body)
                .layout(egui::Layout::top_down(egui::Align::Min)),
            |ui| {
                // osu!standard view.
                if self.active == 0 {
                    self.osu.ui(ui, frame);
                    // Switch requests from the standard sidebar.
                    let mut req: Option<usize> = None;
                    if self.osu.taiko_request {
                        req = Some(1);
                    } else if self.osu.catch_request {
                        req = Some(2);
                    } else if self.osu.mania_request {
                        req = Some(3);
                    }
                    if let Some(new_mode) = req {
                        self.osu.leave_mode();
                        self.active = new_mode;
                        match new_mode {
                            1 => {
                                self.taiko.ui_mode = new_mode;
                                self.taiko.switch_to = None;
                                theme::apply_style(&ctx);
                            }
                            2 => {
                                self.catch.ui_mode = new_mode;
                                self.catch.switch_to = None;
                                theme::apply_style(&ctx);
                            }
                            3 => {
                                self.mania.ui_mode = new_mode;
                                self.mania.switch_to = None;
                                mania::theme::apply_style(&ctx);
                            }
                            _ => {}
                        }
                        let title = match new_mode {
                            1 => TAIKO_TITLE,
                            2 => CATCH_TITLE,
                            3 => MANIA_TITLE,
                            _ => APP_NAME,
                        };
                        ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.to_owned()));
                        ctx.request_repaint();
                    }
                } else {
                    // Non-standard view: dispatch to the active app.
                    match self.active {
                        1 => self.taiko.ui(ui, frame),
                        2 => self.catch.ui(ui, frame),
                        _ => self.mania.ui(ui, frame),
                    }
                    // Switch request from the non-standard sidebar.
                    let sw = match self.active {
                        1 => self.taiko.switch_to.take(),
                        2 => self.catch.switch_to.take(),
                        _ => self.mania.switch_to.take(),
                    };
                    if let Some(row) = sw {
                        if row != self.active {
                            // leave current mode
                            match self.active {
                                1 => self.taiko.leave_mode(),
                                2 => self.catch.leave_mode(),
                                _ => self.mania.leave_mode(),
                            }
                            let new_mode = row; // 0..=3
                            self.active = new_mode;
                            // incoming setup
                            match new_mode {
                                0 => {
                                    self.osu.ui_mode = row.min(2);
                                    self.osu.mania_request = false;
                                    self.osu.taiko_request = false;
                                    self.osu.catch_request = false;
                                    theme::apply_style(&ctx);
                                }
                                1 => {
                                    self.taiko.ui_mode = new_mode;
                                    self.taiko.switch_to = None;
                                    theme::apply_style(&ctx);
                                }
                                2 => {
                                    self.catch.ui_mode = new_mode;
                                    self.catch.switch_to = None;
                                    theme::apply_style(&ctx);
                                }
                                3 => {
                                    self.mania.ui_mode = new_mode;
                                    self.mania.switch_to = None;
                                    mania::theme::apply_style(&ctx);
                                }
                                _ => {}
                            }
                            let title = match new_mode {
                                1 => TAIKO_TITLE,
                                2 => CATCH_TITLE,
                                3 => MANIA_TITLE,
                                _ => APP_NAME,
                            };
                            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.to_owned()));
                            ctx.request_repaint();
                        }
                    }
                }
            },
        );
        self.draw_title_bar(ui, full, &ctx);
    }
}

fn main() -> eframe::Result<()> {
    // No native title bar: the window is undecorated and Glide draws its own
    // gradient title bar (see `RootApp::draw_title_bar`).
    let viewport = egui::ViewportBuilder::default()
        .with_title(APP_NAME)
        .with_app_id("glide-for-osu")
        .with_decorations(false)
        .with_inner_size([1140.0, 842.0])
        .with_min_inner_size([980.0, 754.0])
        .with_icon(make_icon());

    let options = eframe::NativeOptions {
        viewport,
        centered: true,
        ..Default::default()
    };

    eframe::run_native(
        APP_NAME,
        options,
        Box::new(|cc| Ok(Box::new(RootApp::new(cc)))),
    )
}
