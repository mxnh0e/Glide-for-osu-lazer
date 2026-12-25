//! Clean, compact, always-on-top overlay: live HUD vs. target deltas for
//! osu!mania.
//!
//! The overlay lives in its own transparent, borderless, click-through
//! viewport pinned to the left edge of the screen. It is a slim vertical
//! column so it stays clear of the playfield. Everything is custom painted so
//! it stays crisp at any DPI and needs no interaction.

use crate::mania::app::{LiveView, TargetView};
use crate::mania::theme;
use eframe::egui::{
    Align2, Color32, CornerRadius, Painter, Pos2, Rect, Stroke, StrokeKind, Ui, Vec2,
    ViewportBuilder, ViewportId,
};
use glide_core::mania::pp::Counts;

pub const OVERLAY_TITLE: &str = "Glide Mania Overlay";
/// Wide enough for the six judgement columns (Perfect / Great / Good / Ok /
/// Meh / Miss) without truncating the labels.
pub const OVERLAY_SIZE: Vec2 = Vec2::new(264.0, 424.0);
pub const OVERLAY_POS: [f32; 2] = [12.0, 132.0];

const PAD_X: f32 = 15.0;

pub fn overlay_id() -> ViewportId {
    ViewportId::from_hash_of("glide-overlay")
}

/// Viewport description for the overlay. Passed to `show_viewport_immediate`
/// every frame; egui diffs it, so toggling `visible` hides/shows the window.
pub fn viewport_builder(visible: bool) -> ViewportBuilder {
    ViewportBuilder::default()
        .with_title(OVERLAY_TITLE)
        .with_inner_size(OVERLAY_SIZE)
        .with_position(OVERLAY_POS)
        .with_decorations(false)
        .with_transparent(true)
        .with_always_on_top()
        .with_taskbar(false)
        .with_mouse_passthrough(true)
        .with_resizable(false)
        .with_has_shadow(false)
        .with_active(false)
        .with_visible(visible)
}

/// Data the overlay needs, snapshotted once per frame by the app.
#[derive(Clone, Debug)]
pub struct OverlayModel {
    pub connected: bool,
    pub state: String,
    pub map_title: String,
    pub map_version: String,
    pub mods: Vec<String>,
    pub live: Option<LiveView>,
    pub target: Option<TargetView>,
    pub target_error: Option<String>,
    pub has_map: bool,
    pub running: bool,
    pub armed: bool,
}

// ─────────────────────────── Painting helpers ────────────────────────────────

fn text(
    p: &Painter,
    pos: Pos2,
    anchor: Align2,
    s: impl ToString,
    font: eframe::egui::FontId,
    color: Color32,
) -> Rect {
    p.text(pos, anchor, s, font, color)
}

fn measure(ui: &Ui, s: &str, font: eframe::egui::FontId) -> f32 {
    ui.painter()
        .layout_no_wrap(s.to_owned(), font, Color32::WHITE)
        .size()
        .x
}

fn elide(ui: &Ui, s: &str, font: eframe::egui::FontId, max_w: f32) -> String {
    theme::elide(ui.ctx(), s, font, max_w)
}

/// Right-aligned status pill (dot + label). Returns its width.
fn pill_right(
    p: &Painter,
    ui: &Ui,
    right: f32,
    center_y: f32,
    label: &str,
    color: Color32,
) -> f32 {
    let font = theme::semi(10.0);
    let tw = measure(ui, label, font.clone());
    let w = (tw + 26.0).max(52.0);
    let h = 21.0;
    let rect = Rect::from_min_size(Pos2::new(right - w, center_y - h / 2.0), Vec2::new(w, h));
    let radius = CornerRadius::same(10);
    p.rect_filled(rect, radius, theme::alpha(color, 24));
    p.rect_stroke(
        rect,
        radius,
        Stroke::new(1.0, theme::alpha(color, 80)),
        StrokeKind::Inside,
    );
    p.circle_filled(Pos2::new(rect.left() + 11.0, center_y), 2.8, color);
    p.text(
        Pos2::new(rect.left() + 18.5, center_y),
        Align2::LEFT_CENTER,
        label,
        font,
        color,
    );
    w
}

/// Compact score row: grade badge + accuracy on the left, PP on the right.
/// The row is 32 px tall.
fn paint_score_row(
    ui: &Ui,
    p: &Painter,
    left: f32,
    right: f32,
    top: f32,
    accuracy_percent: f64,
    pp: f64,
    grade: &str,
    acc_color: Color32,
) -> f32 {
    let cy = top + 16.0;
    theme::paint_grade_badge(p, Pos2::new(left + 15.0, cy), 15.0, grade, 13.5);
    text(
        p,
        Pos2::new(left + 37.0, cy),
        Align2::LEFT_CENTER,
        format!("{accuracy_percent:.2}%"),
        theme::bold(19.0),
        acc_color,
    );

    // Right-aligned "412.3 pp" with a smaller unit.
    let val = format!("{pp:.1}");
    let vf = theme::bold(15.5);
    let uf = theme::semi(9.5);
    let vw = measure(ui, &val, vf.clone());
    let uw = measure(ui, "pp", uf.clone());
    let x = right - vw - 3.0 - uw;
    let vg = p.layout_no_wrap(val, vf, theme::TEXT);
    p.galley(Pos2::new(x, cy - vg.size().y / 2.0 + 0.5), vg, theme::TEXT);
    p.text(
        Pos2::new(right, cy + 4.5),
        Align2::RIGHT_CENTER,
        "pp",
        uf,
        theme::MUTED,
    );
    32.0
}

/// The six osu!mania judgement counts in centred columns: number on top,
/// label below. The row is 31 px tall.
fn paint_hits_row(p: &Painter, left: f32, inner_w: f32, top: f32, counts: &Counts) -> f32 {
    let cells: [(&str, i64, Color32); 6] = [
        ("PERF", counts.perfect, theme::PERFECT),
        ("GREAT", counts.great, theme::GREAT),
        ("GOOD", counts.good, theme::GOOD),
        ("OK", counts.ok, theme::OK),
        ("MEH", counts.meh, theme::MEH),
        ("MISS", counts.miss, theme::MISS),
    ];
    let col_w = inner_w / 6.0;
    for (i, (label, value, color)) in cells.iter().enumerate() {
        let cx = left + (i as f32 + 0.5) * col_w;
        text(
            p,
            Pos2::new(cx, top),
            Align2::CENTER_TOP,
            value,
            theme::semi(12.5),
            *color,
        );
        text(
            p,
            Pos2::new(cx, top + 17.0),
            Align2::CENTER_TOP,
            *label,
            theme::regular(8.5),
            theme::DIM,
        );
    }
    31.0
}

fn signed_color(delta: f64, good: f64, warn: f64) -> Color32 {
    if delta >= good {
        theme::GOOD
    } else if delta >= warn {
        theme::WARN
    } else {
        theme::MISS
    }
}

fn fmt_delta(value: f64, decimals: usize, unit: &str) -> String {
    let v = if value.abs() < 0.5 * 10f64.powi(-(decimals as i32)) {
        0.0
    } else {
        value
    };
    format!("{:+.*}{}", decimals, v, unit)
}

/// One delta line: small caps label on the left, coloured value on the right.
fn paint_delta_row(
    p: &Painter,
    left: f32,
    right: f32,
    top: f32,
    label: &str,
    value: &str,
    color: Color32,
) {
    text(
        p,
        Pos2::new(left, top + 9.5),
        Align2::LEFT_CENTER,
        label,
        theme::semi(9.5),
        theme::DIM,
    );
    text(
        p,
        Pos2::new(right, top + 9.5),
        Align2::RIGHT_CENTER,
        value,
        theme::semi(12.5),
        color,
    );
}

fn divider(p: &Painter, left: f32, right: f32, y: f32) {
    p.line_segment(
        [Pos2::new(left, y), Pos2::new(right, y)],
        Stroke::new(1.0, theme::alpha(theme::BORDER, 150)),
    );
}

// ─────────────────────────── Overlay ─────────────────────────────────────────

pub fn draw(ui: &mut Ui, m: &OverlayModel) {
    let rect = ui.max_rect();
    let p = ui.painter().clone();

    // Backing panel: dark, slightly translucent, rounded, hairline border and a
    // pink accent bar in the top-left corner.
    let radius = CornerRadius::same(16);
    p.rect_filled(
        rect,
        radius,
        Color32::from_rgba_unmultiplied(0x15, 0x12, 0x22, 238),
    );
    p.rect_stroke(
        rect.shrink(0.5),
        radius,
        Stroke::new(1.0, Color32::from_rgba_unmultiplied(0x45, 0x3A, 0x66, 235)),
        StrokeKind::Inside,
    );
    let accent = Rect::from_min_size(rect.min + Vec2::new(PAD_X, 0.0), Vec2::new(32.0, 3.0));
    p.rect_filled(accent, CornerRadius::same(2), theme::PINK);

    let left = rect.left() + PAD_X;
    let right = rect.right() - PAD_X;
    let inner_w = right - left;
    let box_radius = CornerRadius::same(11);
    let sec_font = theme::semi(9.5);

    // ── Header ──
    let mut y = rect.top() + 13.0;
    let header_cy = y + 10.5;
    text(
        &p,
        Pos2::new(left, header_cy),
        Align2::LEFT_CENTER,
        "GLIDE",
        theme::bold(18.0),
        theme::PINK,
    );
    let glide_w = measure(ui, "GLIDE", theme::bold(18.0));
    text(
        &p,
        Pos2::new(left + glide_w + 6.0, header_cy + 2.0),
        Align2::LEFT_CENTER,
        "MANIA",
        theme::semi(9.5),
        theme::PINK_SOFT,
    );
    let (state_label, state_color) = if !m.connected {
        ("TOSU OFFLINE", theme::MISS)
    } else if let Some(live) = &m.live {
        if live.label == "RESULT" {
            ("RESULT", theme::GOLD)
        } else {
            ("LIVE", theme::GREAT)
        }
    } else {
        ("IDLE", theme::DIM)
    };
    pill_right(&p, ui, right, header_cy, state_label, state_color);
    y += 26.0;

    // ── Map title ──
    let title_font = theme::semi(13.0);
    if m.has_map {
        let title = elide(ui, &m.map_title, title_font.clone(), inner_w);
        text(
            &p,
            Pos2::new(left, y),
            Align2::LEFT_TOP,
            title,
            title_font,
            theme::TEXT,
        );
        y += 17.0;
        let mods_font = theme::semi(10.0);
        let mods_text = if m.mods.is_empty() {
            "NM".to_owned()
        } else {
            m.mods.join(" ")
        };
        let mods_w = measure(ui, &mods_text, mods_font.clone());
        text(
            &p,
            Pos2::new(right, y),
            Align2::RIGHT_TOP,
            mods_text,
            mods_font,
            if m.mods.is_empty() {
                theme::DIM
            } else {
                theme::PINK_SOFT
            },
        );
        let version = elide(
            ui,
            &m.map_version,
            theme::regular(10.5),
            (inner_w - mods_w - 8.0).max(20.0),
        );
        text(
            &p,
            Pos2::new(left, y),
            Align2::LEFT_TOP,
            version,
            theme::regular(10.5),
            theme::MUTED,
        );
        y += 15.0;
    } else {
        text(
            &p,
            Pos2::new(left, y),
            Align2::LEFT_TOP,
            "No map loaded",
            title_font,
            theme::MUTED,
        );
        y += 17.0;
        text(
            &p,
            Pos2::new(left, y),
            Align2::LEFT_TOP,
            "Hover a mania beatmap to plan stats.",
            theme::regular(10.5),
            theme::DIM,
        );
        y += 15.0;
    }

    y += 6.0;
    divider(&p, left, right, y);
    y += 10.0;

    // ── Target ──
    text(
        &p,
        Pos2::new(left, y),
        Align2::LEFT_TOP,
        "TARGET",
        sec_font.clone(),
        theme::DIM,
    );
    if let Some(tv) = &m.target {
        let (cap, cap_color) = if tv.perfect {
            ("PERFECT RUN", theme::PERFECT)
        } else {
            ("CUSTOM COUNTS", theme::PINK_SOFT)
        };
        text(
            &p,
            Pos2::new(right, y),
            Align2::RIGHT_TOP,
            cap,
            sec_font.clone(),
            cap_color,
        );
    } else if m.has_map {
        if let Some(err) = &m.target_error {
            let e = elide(ui, err, sec_font.clone(), inner_w - 48.0);
            text(
                &p,
                Pos2::new(right, y),
                Align2::RIGHT_TOP,
                e,
                sec_font.clone(),
                theme::WARN,
            );
        }
    }
    y += 14.0;

    if let Some(tv) = &m.target {
        y += paint_score_row(
            ui,
            &p,
            left,
            right,
            y,
            tv.acc_percent,
            tv.pp,
            &tv.grade,
            theme::TEXT,
        );
        y += paint_hits_row(&p, left, inner_w, y + 1.0, &tv.counts);
        y += 4.0;
    } else {
        let r = Rect::from_min_size(Pos2::new(left, y), Vec2::new(inner_w, 52.0));
        p.rect_filled(r, box_radius, theme::alpha(theme::SUB, 130));
        let msg = if m.has_map {
            "Enter counts in Glide or press Q."
        } else {
            "Waiting for Tosu…"
        };
        p.text(
            r.center(),
            Align2::CENTER_CENTER,
            msg,
            theme::regular(10.5),
            theme::DIM,
        );
        y += 56.0;
    }

    y += 6.0;
    divider(&p, left, right, y);
    y += 10.0;

    // ── Live ──
    let (live_title, live_title_color) = match &m.live {
        Some(l) if l.label == "RESULT" => ("FINAL RESULT", theme::GOLD),
        Some(_) => ("LIVE NOW", theme::GREAT),
        None => ("LIVE NOW", theme::DIM),
    };
    text(
        &p,
        Pos2::new(left, y),
        Align2::LEFT_TOP,
        live_title,
        sec_font.clone(),
        live_title_color,
    );
    if let Some(live) = &m.live {
        let combo = if live.max_combo > 0 {
            format!("{}x / {}x", live.combo, live.max_combo)
        } else {
            format!("{}x", live.combo)
        };
        text(
            &p,
            Pos2::new(right, y),
            Align2::RIGHT_TOP,
            combo,
            sec_font.clone(),
            theme::MUTED,
        );
    }
    y += 14.0;

    if let Some(live) = &m.live {
        y += paint_score_row(
            ui,
            &p,
            left,
            right,
            y,
            live.accuracy,
            live.pp,
            &live.grade,
            theme::TEXT,
        );
        y += paint_hits_row(&p, left, inner_w, y + 1.0, &live.counts);
        y += 3.0;
        if let Some(prog) = live.progress {
            let bar = Rect::from_min_size(Pos2::new(left, y), Vec2::new(inner_w, 3.5));
            theme::paint_bar(&p, bar, prog, theme::alpha(live_title_color, 220));
        }
        y += 7.0;
    } else {
        let r = Rect::from_min_size(Pos2::new(left, y), Vec2::new(inner_w, 52.0));
        p.rect_filled(r, box_radius, theme::alpha(theme::SUB, 130));
        let (msg, sub) = if !m.connected {
            (
                "Tosu is not connected.",
                "Start Tosu and enter osu! — Glide reconnects.",
            )
        } else if m.state == "play" || m.state == "resultScreen" {
            ("Waiting for hits…", "The HUD updates when Tosu reports the play.")
        } else if m.has_map {
            ("No play yet.", "Press Q in osu! or here to start the bot.")
        } else {
            ("Idle.", "Glide follows the mania map you hover in osu!.")
        };
        p.text(
            Pos2::new(r.center().x, r.center().y - 8.0),
            Align2::CENTER_CENTER,
            elide(ui, msg, theme::semi(11.0), inner_w - 12.0),
            theme::semi(11.0),
            theme::MUTED,
        );
        p.text(
            Pos2::new(r.center().x, r.center().y + 8.0),
            Align2::CENTER_CENTER,
            elide(ui, sub, theme::regular(9.5), inner_w - 12.0),
            theme::regular(9.5),
            theme::DIM,
        );
        y += 56.0;
    }

    y += 6.0;
    divider(&p, left, right, y);
    y += 10.0;

    // ── Deltas ──
    text(
        &p,
        Pos2::new(left, y),
        Align2::LEFT_TOP,
        "VS TARGET",
        sec_font.clone(),
        theme::DIM,
    );
    y += 15.0;
    match (&m.live, &m.target) {
        (Some(live), Some(target)) => {
            let dpp = live.pp - target.pp;
            paint_delta_row(
                &p,
                left,
                right,
                y,
                "PP DELTA",
                &fmt_delta(dpp, 1, ""),
                signed_color(dpp, -0.05, -10.0),
            );
            y += 19.0;
            let dacc = live.accuracy - target.acc_percent;
            paint_delta_row(
                &p,
                left,
                right,
                y,
                "ACC DELTA",
                &fmt_delta(dacc, 2, "%"),
                signed_color(dacc, -0.005, -0.5),
            );
            y += 19.0;
            let live_rank = theme::grade_rank(&live.grade);
            let target_rank = theme::grade_rank(&target.grade);
            let transition_color = if live_rank > target_rank {
                theme::GOOD
            } else if live_rank == target_rank {
                theme::MUTED
            } else {
                theme::WARN
            };
            let from = if target.grade.is_empty() { "-" } else { &target.grade };
            let to = if live.grade.is_empty() { "-" } else { &live.grade };
            paint_delta_row(
                &p,
                left,
                right,
                y,
                "GRADE",
                &format!("{from} → {to}"),
                transition_color,
            );
        }
        _ => {
            let r = Rect::from_min_size(Pos2::new(left, y), Vec2::new(inner_w, 48.0));
            p.rect_filled(r, box_radius, theme::alpha(theme::SUB, 110));
            p.rect_stroke(
                r,
                box_radius,
                Stroke::new(1.0, theme::alpha(theme::BORDER, 110)),
                StrokeKind::Inside,
            );
            p.text(
                r.center(),
                Align2::CENTER_CENTER,
                "Deltas appear during a play.",
                theme::regular(10.0),
                theme::DIM,
            );
        }
    }

    // ── Footer (anchored to the bottom) ──
    let foot_y = rect.bottom() - 18.0;
    let (bot_label, bot_color) = if m.running {
        ("PLAYING", theme::PINK)
    } else if m.armed {
        ("ARMED", theme::WARN)
    } else {
        ("IDLE", theme::DIM)
    };
    p.circle_filled(Pos2::new(left + 4.0, foot_y), 3.5, bot_color);
    text(
        &p,
        Pos2::new(left + 13.0, foot_y),
        Align2::LEFT_CENTER,
        bot_label,
        theme::semi(10.0),
        bot_color,
    );
    text(
        &p,
        Pos2::new(right, foot_y),
        Align2::RIGHT_CENTER,
        "Q · W · F8",
        theme::regular(9.5),
        theme::DIM,
    );
}
