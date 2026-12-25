//! `.osu` beatmap parser and slider curve sampling (port of the original Python engine).

use std::fs;
use std::path::Path;

pub const OSU_W: f64 = 512.0;
pub const OSU_H: f64 = 384.0;
const OOB_MARGIN: f64 = 96.0;
const ARCLENGTH_EPSILON: f64 = 1e-3;
const SLIDER_STEP_FACTOR: f64 = 1.6;
const SLIDER_BASE_STEP_ADD: usize = 80;
const SLIDER_MIN_STEPS: usize = 120;
const SLIDER_MAX_STEPS: usize = 6000;

#[derive(Clone, Debug)]
pub struct HitObject {
    pub time_ms: i64,
    pub end_time_ms: Option<i64>,
    pub x: i64,
    pub y: i64,
    pub end_x: i64,
    pub end_y: i64,
    pub is_slider: bool,
    pub is_spinner: bool,
    pub slider_repeats: i64,
    /// Sampled slider path (osu! pixels), already trimmed to the slider length.
    pub curve: Vec<(f64, f64)>,
    pub arc_cum: Vec<f64>,
    pub arc_total: f64,
    /// "c" circle, "s" slider, "p" spinner.
    pub kind: &'static str,
}

impl HitObject {
    /// Plain circle (not a slider and not a spinner).
    pub fn is_circle(&self) -> bool {
        !self.is_slider && !self.is_spinner
    }
}

/// Mods that move hit objects on the playfield. Hard Rock (HR) flips the
/// playfield vertically (y -> 384 - y). Mirror (MR) flips it on the axis
/// chosen in its settings (default horizontal, x -> 512 - x).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PlayfieldMods {
    pub flip_x: bool,
    pub flip_y: bool,
}

impl PlayfieldMods {
    /// `mirror` is Mirror's reflection setting: "Horizontal", "Vertical",
    /// "Both" (or the numeric value 0 / 1 / 2).
    pub fn from_mods(mods: &[String], mirror: &str) -> Self {
        let has = |m: &str| mods.iter().any(|x| x.eq_ignore_ascii_case(m));
        let mut flip_x = false;
        let mut flip_y = has("HR");
        if has("MR") {
            match mirror.trim().to_ascii_lowercase().as_str() {
                "vertical" | "1" => flip_y = !flip_y,
                "both" | "2" => {
                    flip_x = true;
                    flip_y = !flip_y;
                }
                // Horizontal is the default Mirror setting.
                _ => flip_x = true,
            }
        }
        Self { flip_x, flip_y }
    }

    pub fn is_identity(&self) -> bool {
        !self.flip_x && !self.flip_y
    }
}

/// Flip hit object positions and slider paths to match the playfield mods.
/// Spinners sit in the centre and do not move.
pub fn apply_playfield_mods(objects: &mut [HitObject], mods: PlayfieldMods) {
    if mods.is_identity() {
        return;
    }
    for o in objects.iter_mut() {
        if mods.flip_x {
            o.x = OSU_W as i64 - o.x;
            o.end_x = OSU_W as i64 - o.end_x;
            for p in o.curve.iter_mut() {
                p.0 = OSU_W - p.0;
            }
        }
        if mods.flip_y {
            o.y = OSU_H as i64 - o.y;
            o.end_y = OSU_H as i64 - o.end_y;
            for p in o.curve.iter_mut() {
                p.1 = OSU_H - p.1;
            }
        }
    }
}

// ─────────────────────────── Curve sampling ──────────────────────────────────

#[inline]
fn clamp_osu(p: (f64, f64)) -> (f64, f64) {
    (
        p.0.clamp(-OOB_MARGIN, OSU_W + OOB_MARGIN),
        p.1.clamp(-OOB_MARGIN, OSU_H + OOB_MARGIN),
    )
}

#[inline]
fn lerp(a: f64, b: f64, t: f64) -> f64 {
    a + (b - a) * t
}

fn sample_polyline_linear(points: &[(f64, f64)], steps: usize) -> Vec<(f64, f64)> {
    if points.is_empty() {
        return Vec::new();
    }
    if points.len() == 1 {
        return vec![points[0]; steps.max(2)];
    }
    if steps < 2 {
        return vec![points[0], points[points.len() - 1]];
    }
    let total = points.len() - 1;
    let mut out = Vec::with_capacity(steps);
    for i in 0..steps {
        let raw_t = i as f64 / (steps - 1) as f64;
        let scaled = raw_t * total as f64;
        let idx = (scaled as usize).min(total - 1);
        let lt = scaled - idx as f64;
        let (x1, y1) = clamp_osu(points[idx]);
        let (x2, y2) = clamp_osu(points[idx + 1]);
        out.push((lerp(x1, x2, lt), lerp(y1, y2, lt)));
    }
    out
}

fn evaluate_bezier(points: &[(f64, f64)], t: f64) -> (f64, f64) {
    let mut pts: Vec<(f64, f64)> = points.to_vec();
    while pts.len() > 1 {
        let next: Vec<(f64, f64)> = (0..pts.len() - 1)
            .map(|i| {
                (
                    lerp(pts[i].0, pts[i + 1].0, t),
                    lerp(pts[i].1, pts[i + 1].1, t),
                )
            })
            .collect();
        pts = next;
    }
    pts[0]
}

/// Sample a slider path. `curve_type` is one of L, P, C, B.
pub fn sample_curve(curve_type: &str, points: &[(f64, f64)], steps: usize) -> Vec<(f64, f64)> {
    if points.is_empty() {
        return Vec::new();
    }
    if points.len() < 2 {
        return vec![clamp_osu(points[0])];
    }
    if steps < 2 {
        return points.iter().map(|&p| clamp_osu(p)).collect();
    }
    let curve_type = curve_type.to_uppercase();

    match curve_type.as_str() {
        // ── Linear ──
        "L" => sample_polyline_linear(points, steps),

        // ── Perfect circle (3-point arc) ──
        "P" if points.len() == 3 => {
            let p0 = clamp_osu(points[0]);
            let p1 = clamp_osu(points[1]);
            let p2 = clamp_osu(points[2]);
            let (a_x, a_y) = p0;
            let (b_x, b_y) = p1;
            let (c_x, c_y) = p2;

            let det = (b_y - a_y) * (c_x - a_x) - (b_x - a_x) * (c_y - a_y);
            if det.abs() < 1e-6 {
                return sample_curve("L", &[p0, p2], steps);
            }

            let d = 2.0 * (a_x * (b_y - c_y) + b_x * (c_y - a_y) + c_x * (a_y - b_y));
            let a_sq = a_x * a_x + a_y * a_y;
            let b_sq = b_x * b_x + b_y * b_y;
            let c_sq = c_x * c_x + c_y * c_y;
            let cx = (a_sq * (b_y - c_y) + b_sq * (c_y - a_y) + c_sq * (a_y - b_y)) / d;
            let cy = (a_sq * (c_x - b_x) + b_sq * (a_x - c_x) + c_sq * (b_x - a_x)) / d;

            let d_a_x = a_x - cx;
            let d_a_y = a_y - cy;
            let d_c_x = c_x - cx;
            let d_c_y = c_y - cy;
            let r = d_a_x.hypot(d_a_y);
            if r <= 1e-6 {
                return sample_curve("L", &[p0, p2], steps);
            }

            let theta_start = d_a_y.atan2(d_a_x);
            let mut theta_end = d_c_y.atan2(d_c_x);
            while theta_end < theta_start {
                theta_end += 2.0 * std::f64::consts::PI;
            }

            let mut direction = 1.0;
            let mut theta_range = theta_end - theta_start;
            let ortho_x = c_y - a_y;
            let ortho_y = -(c_x - a_x);
            let dot = ortho_x * (b_x - a_x) + ortho_y * (b_y - a_y);
            if dot < 0.0 {
                direction = -1.0;
                theta_range = 2.0 * std::f64::consts::PI - theta_range;
            }

            let mut total_angle = direction * theta_range;
            let max_angle = 2.5 * std::f64::consts::PI;
            if total_angle.abs() > max_angle {
                total_angle = max_angle.copysign(total_angle);
            }

            let curved_steps = steps
                .max((total_angle.abs() * r * 0.6) as usize)
                .min(SLIDER_MAX_STEPS);
            let mut out = Vec::with_capacity(curved_steps);
            for i in 0..curved_steps {
                let t = i as f64 / (curved_steps - 1) as f64;
                let a = theta_start + t * total_angle;
                out.push(clamp_osu((cx + r * a.cos(), cy + r * a.sin())));
            }
            if curved_steps != steps {
                out = sample_polyline_linear(&out, steps);
            }
            out
        }

        // ── Catmull-Rom ──
        "C" => {
            let pts: Vec<(f64, f64)> = points.to_vec();
            if pts.len() < 2 {
                return pts;
            }
            let mut ext = Vec::with_capacity(pts.len() + 2);
            ext.push(pts[0]);
            ext.extend_from_slice(&pts);
            ext.push(pts[pts.len() - 1]);
            let seg_count = pts.len() - 1;

            let catmull_rom = |t: f64, p0: (f64, f64), p1: (f64, f64), p2: (f64, f64), p3: (f64, f64)| {
                let t2 = t * t;
                let t3 = t2 * t;
                let x = 0.5
                    * ((2.0 * p1.0)
                        + (-p0.0 + p2.0) * t
                        + (2.0 * p0.0 - 5.0 * p1.0 + 4.0 * p2.0 - p3.0) * t2
                        + (-p0.0 + 3.0 * p1.0 - 3.0 * p2.0 + p3.0) * t3);
                let y = 0.5
                    * ((2.0 * p1.1)
                        + (-p0.1 + p2.1) * t
                        + (2.0 * p0.1 - 5.0 * p1.1 + 4.0 * p2.1 - p3.1) * t2
                        + (-p0.1 + 3.0 * p1.1 - 3.0 * p2.1 + p3.1) * t3);
                (x, y)
            };

            let mut out = Vec::with_capacity(steps);
            for i in 0..steps {
                let raw_t = i as f64 / (steps - 1) as f64;
                let s = raw_t * seg_count as f64;
                let seg = (s as usize).min(seg_count - 1);
                let lt = if seg < seg_count { s - seg as f64 } else { 1.0 };
                let (x, y) = catmull_rom(lt, ext[seg], ext[seg + 1], ext[seg + 2], ext[seg + 3]);
                out.push(clamp_osu((x, y)));
            }
            out
        }

        // ── Bezier (with red-anchor sub-segments) ──
        _ => {
            let mut segments: Vec<&[(f64, f64)]> = Vec::new();
            let mut seg_start = 0usize;
            for j in 0..points.len() - 1 {
                if points[j] == points[j + 1] {
                    let seg = &points[seg_start..=j];
                    if seg.len() >= 2 {
                        segments.push(seg);
                    }
                    seg_start = j;
                }
            }
            let tail = &points[seg_start..];
            if tail.len() >= 2 {
                segments.push(tail);
            }
            if segments.is_empty() {
                segments.push(points);
            }

            let rough_len = |sp: &[(f64, f64)]| -> f64 {
                let mut acc = 0.0;
                for a in 1..sp.len() {
                    acc += (sp[a].0 - sp[a - 1].0).hypot(sp[a].1 - sp[a - 1].1);
                }
                acc
            };
            let seg_lens: Vec<f64> = segments.iter().map(|s| rough_len(s)).collect();
            let total_len: f64 = seg_lens.iter().sum();

            let mut seg_steps_list: Vec<usize>;
            if total_len <= ARCLENGTH_EPSILON {
                seg_steps_list = vec![4usize.max(steps / segments.len().max(1)); segments.len()];
            } else {
                seg_steps_list = seg_lens
                    .iter()
                    .map(|&l| 4usize.max((steps as f64 * (l / total_len)).round_ties_even() as usize))
                    .collect();
                let mut diff = steps as i64 - seg_steps_list.iter().sum::<usize>() as i64;
                let mut order: Vec<usize> = (0..seg_steps_list.len()).collect();
                order.sort_by(|&a, &b| seg_lens[b].total_cmp(&seg_lens[a]));
                let mut oi = 0usize;
                while diff != 0 && !order.is_empty() {
                    let idx = order[oi % order.len()];
                    if diff > 0 {
                        seg_steps_list[idx] += 1;
                        diff -= 1;
                    } else if seg_steps_list[idx] > 4 {
                        seg_steps_list[idx] -= 1;
                        diff += 1;
                    }
                    oi += 1;
                }
            }

            let mut out: Vec<(f64, f64)> = Vec::new();
            for (seg_idx, seg_pts) in segments.iter().enumerate() {
                let seg_steps = seg_steps_list
                    .get(seg_idx)
                    .copied()
                    .unwrap_or(4usize.max(steps / segments.len().max(1)));
                let mut seg_out = Vec::with_capacity(seg_steps);
                for k in 0..seg_steps {
                    let t = k as f64 / (seg_steps - 1) as f64;
                    let (px, py) = evaluate_bezier(seg_pts, t);
                    seg_out.push(clamp_osu((px, py)));
                }
                if seg_idx == 0 {
                    out.extend_from_slice(&seg_out);
                } else {
                    out.extend_from_slice(&seg_out[1..]);
                }
            }
            if out.len() < 2 {
                return out;
            }
            if out.len() != steps {
                out = sample_polyline_linear(&out, steps);
            }
            out
        }
    }
}

// ─────────────────────────── Arc-length helpers ──────────────────────────────

pub fn polyline_arclengths(curve: &[(f64, f64)]) -> (Vec<f64>, f64) {
    if curve.is_empty() {
        return (Vec::new(), 0.0);
    }
    let mut cum = Vec::with_capacity(curve.len());
    cum.push(0.0);
    for k in 1..curve.len() {
        let d = (curve[k].0 - curve[k - 1].0).hypot(curve[k].1 - curve[k - 1].1);
        cum.push(cum[k - 1] + d);
    }
    let last = *cum.last().unwrap_or(&0.0);
    (cum, last)
}

pub fn sample_curve_by_arclength(
    curve: &[(f64, f64)],
    cumdists: &[f64],
    total_len: f64,
    u: f64,
) -> (f64, f64) {
    if curve.is_empty() {
        return (0.0, 0.0);
    }
    let u = u.clamp(0.0, 1.0);
    if curve.len() == 1 || total_len <= ARCLENGTH_EPSILON {
        return curve[0];
    }
    let target = u * total_len;
    if target >= total_len - ARCLENGTH_EPSILON {
        return curve[curve.len() - 1];
    }
    // Last index j with cumdists[j] <= target (same as Python's bisect_right - 1).
    let j = cumdists.partition_point(|&c| c <= target).saturating_sub(1);
    let j = j.min(curve.len() - 2);
    let (d0, d1) = (cumdists[j], cumdists[j + 1]);
    let seg_len = d1 - d0;
    if seg_len <= ARCLENGTH_EPSILON {
        return curve[j];
    }
    let lt = (target - d0) / seg_len;
    (
        lerp(curve[j].0, curve[j + 1].0, lt),
        lerp(curve[j].1, curve[j + 1].1, lt),
    )
}

pub fn truncate_curve_to_length(
    curve: &[(f64, f64)],
    length_osu_px: Option<f64>,
) -> (Vec<(f64, f64)>, Vec<f64>, f64) {
    if curve.is_empty() {
        return (Vec::new(), Vec::new(), 0.0);
    }
    let (cum_dist, total_len) = polyline_arclengths(curve);
    let Some(length_osu_px) = length_osu_px else {
        return (curve.to_vec(), cum_dist, total_len);
    };
    if length_osu_px <= 0.0 || total_len <= ARCLENGTH_EPSILON {
        return (curve.to_vec(), cum_dist, total_len);
    }
    let target = length_osu_px.min(total_len);
    if target >= total_len - ARCLENGTH_EPSILON {
        return (curve.to_vec(), cum_dist, total_len);
    }
    // Last index j with cum_dist[j] <= target.
    let j = cum_dist.partition_point(|&c| c <= target).saturating_sub(1);
    let j = j.min(curve.len() - 2);
    let (d0, d1) = (cum_dist[j], cum_dist[j + 1]);
    let seg_len = d1 - d0;
    if seg_len <= ARCLENGTH_EPSILON {
        let trimmed = curve[..=j + 1].to_vec();
        let (nc, nt) = polyline_arclengths(&trimmed);
        return (trimmed, nc, nt);
    }
    let lt = (target - d0) / seg_len;
    let end_pt = (
        lerp(curve[j].0, curve[j + 1].0, lt),
        lerp(curve[j].1, curve[j + 1].1, lt),
    );
    let mut trimmed = curve[..=j].to_vec();
    trimmed.push(end_pt);
    let mut new_cum = cum_dist[..=j].to_vec();
    new_cum.push(target);
    (trimmed, new_cum, target)
}

// ─────────────────────────── .osu parsing ────────────────────────────────────

#[derive(Clone, Debug)]
struct TimingPoint {
    offset: f64,
    ms_per_beat: f64,
    sv_mult: f64,
    inherited: bool,
}

fn parse_timing_points(lines: &[String]) -> Vec<TimingPoint> {
    let mut pts = Vec::new();
    let mut in_sec = false;
    for line in lines {
        let s = line.trim();
        if s == "[TimingPoints]" {
            in_sec = true;
            continue;
        }
        if in_sec {
            if s.starts_with('[') {
                break;
            }
            if s.is_empty() {
                continue;
            }
            let p: Vec<&str> = s.split(',').collect();
            if p.len() < 2 {
                continue;
            }
            let (Ok(offset), Ok(beat_len)) = (p[0].trim().parse::<f64>(), p[1].trim().parse::<f64>())
            else {
                continue;
            };
            if beat_len > 0.0 {
                pts.push(TimingPoint {
                    offset,
                    ms_per_beat: beat_len,
                    sv_mult: 1.0,
                    inherited: false,
                });
            } else if beat_len != 0.0 {
                pts.push(TimingPoint {
                    offset,
                    ms_per_beat: 0.0,
                    sv_mult: -100.0 / beat_len,
                    inherited: true,
                });
            }
        }
    }
    pts.sort_by(|a, b| a.offset.total_cmp(&b.offset));
    pts
}

fn get_timing_at(pts: &[TimingPoint], t: f64) -> (f64, f64) {
    // Same rules as osu!lazer's beatmap decoder:
    //   * beat length: the last uninherited (red) line at or before `t`; when
    //     `t` is before the first line, lazer falls back to the FIRST red
    //     line (maps whose first timing point sits 1 ms after the first
    //     slider are common; the 500 ms default made those sliders much too
    //     long);
    //   * slider velocity: the last line at or before `t` (a red line resets
    //     it to 1.0). Before the first line it is the default 1.0.
    let mut mpb: Option<f64> = None;
    let mut sv = 1.0;
    for p in pts {
        if p.offset > t {
            break;
        }
        if !p.inherited {
            mpb = Some(p.ms_per_beat);
            sv = 1.0;
        } else {
            sv = p.sv_mult;
        }
    }
    let mpb = mpb
        .or_else(|| pts.iter().find(|p| !p.inherited).map(|p| p.ms_per_beat))
        .unwrap_or(500.0);
    (mpb, sv)
}

fn slider_duration(t: f64, length: f64, smult: f64, pts: &[TimingPoint]) -> f64 {
    let (mpb, sv) = get_timing_at(pts, t);
    (length / (smult * 100.0 * sv)) * mpb
}

/// Parse a `.osu` file into hit objects sorted by start time.
pub fn parse_osu_file(path: &Path) -> std::io::Result<Vec<HitObject>> {
    let text = fs::read_to_string(path)?;
    Ok(parse_osu_text(&text))
}

pub fn parse_osu_text(text: &str) -> Vec<HitObject> {
    let lines: Vec<String> = text.lines().map(|l| l.to_string()).collect();

    let mut smult = 1.4_f64;
    for line in &lines {
        if line.trim().starts_with("SliderMultiplier") {
            if let Some(v) = line.split(':').nth(1).and_then(|v| v.trim().parse::<f64>().ok()) {
                smult = v;
            }
            break;
        }
    }

    let pts = parse_timing_points(&lines);
    let mut objs: Vec<HitObject> = Vec::new();
    let mut in_h = false;

    for line in &lines {
        let s = line.trim();
        if s == "[HitObjects]" {
            in_h = true;
            continue;
        }
        if !in_h {
            continue;
        }
        if s.starts_with('[') {
            break;
        }
        if s.is_empty() {
            continue;
        }
        let p: Vec<&str> = s.split(',').collect();
        if p.len() < 5 {
            continue;
        }
        let (Ok(ox), Ok(oy), Ok(t), Ok(otype)) = (
            p[0].trim().parse::<i64>(),
            p[1].trim().parse::<i64>(),
            p[2].trim().parse::<i64>(),
            p[3].trim().parse::<i64>(),
        ) else {
            continue;
        };
        let is_sl = (otype & 2) != 0;
        let is_sp = (otype & 8) != 0;
        let mut end_t: Option<i64> = None;
        let mut end_xy = (ox, oy);
        let mut slider_repeats = 1_i64;
        let mut curve: Vec<(f64, f64)> = Vec::new();
        let mut arc_cum: Vec<f64> = Vec::new();
        let mut arc_total = 0.0_f64;

        if is_sp {
            if p.len() >= 6 {
                if let Some(first) = p[5].split(':').next() {
                    if let Ok(v) = first.trim().parse::<i64>() {
                        end_t = Some(v);
                    }
                }
            }
            end_xy = (OSU_W as i64 / 2, OSU_H as i64 / 2);
        } else if is_sl {
            let slen = if p.len() >= 8 {
                p[7].trim().parse::<f64>().unwrap_or(0.0)
            } else {
                0.0
            };
            if p.len() >= 7 {
                slider_repeats = p[6].trim().parse::<i64>().unwrap_or(1);
            }
            end_t = Some(t + (slider_duration(t as f64, slen, smult, &pts) * slider_repeats as f64) as i64);
            end_xy = (ox, oy);

            if p.len() >= 6 {
                let tokens: Vec<&str> = p[5].split('|').collect();
                if !tokens.is_empty() {
                    let ctype = tokens[0].trim().to_uppercase();
                    let mut pts_list: Vec<(f64, f64)> = vec![(ox as f64, oy as f64)];
                    for token in &tokens[1..] {
                        let mut it = token.split(':');
                        if let (Some(a), Some(b)) = (it.next(), it.next()) {
                            if let (Ok(px), Ok(py)) = (a.trim().parse::<i64>(), b.trim().parse::<i64>()) {
                                pts_list.push((px as f64, py as f64));
                            }
                        }
                    }
                    if pts_list.len() > 1 && slen > 0.0 {
                        let steps = SLIDER_MIN_STEPS.max(
                            SLIDER_MAX_STEPS.min(
                                (slen * SLIDER_STEP_FACTOR) as usize + SLIDER_BASE_STEP_ADD,
                            ),
                        );
                        let sampled = sample_curve(&ctype, &pts_list, steps);
                        let (trimmed, cum, total) = truncate_curve_to_length(&sampled, Some(slen));
                        if let Some(&(ex, ey)) = trimmed.last() {
                            end_xy = if slider_repeats % 2 == 0 {
                                (ox, oy)
                            } else {
                                (ex.round_ties_even() as i64, ey.round_ties_even() as i64)
                            };
                        }
                        curve = trimmed;
                        arc_cum = cum;
                        arc_total = total;
                    }
                }
            }
        }

        let kind = if is_sp {
            "p"
        } else if is_sl {
            "s"
        } else {
            "c"
        };
        objs.push(HitObject {
            time_ms: t,
            end_time_ms: end_t,
            x: ox,
            y: oy,
            end_x: end_xy.0,
            end_y: end_xy.1,
            is_slider: is_sl,
            is_spinner: is_sp,
            slider_repeats,
            curve,
            arc_cum,
            arc_total,
            kind,
        });
    }

    objs.sort_by_key(|o| o.time_ms);
    objs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_minimal_map() {
        let text = "\
osu file format v14

[General]
SliderMultiplier:1.4

[TimingPoints]
0,500,4,2,1,100,1,0

[HitObjects]
100,100,1000,1,0,0:0:0:0:
200,150,1500,2,0,B|300:150|300:250,1,140
256,192,3000,12,0,5000,0:0:0:0:
";
        let objs = parse_osu_text(text);
        assert_eq!(objs.len(), 3);
        assert_eq!(objs[0].kind, "c");
        assert!(objs[0].end_time_ms.is_none());
        assert_eq!(objs[1].kind, "s");
        // 140 px at 1.4 slider multiplier, 500 ms per beat -> 500 ms
        assert_eq!(objs[1].end_time_ms, Some(2000));
        assert!(!objs[1].curve.is_empty());
        assert_eq!(objs[2].kind, "p");
        assert_eq!(objs[2].end_time_ms, Some(5000));
        assert_eq!(objs[2].end_x, 256);
        assert_eq!(objs[2].end_y, 192);
    }

    #[test]
    fn timing_before_first_red_line_uses_first_red_line() {
        // Green (inherited) 3498, red 3499, green 4000. The first slider
        // starts at 3497, before every line: lazer uses the first red line's
        // beat length (not the 500 ms default) and the default SV 1.0.
        let text = "\
osu file format v14

[General]
SliderMultiplier:1.4

[TimingPoints]
3498,-133.333333333333,4,2,1,100,0,0
3499,254.237288135593,4,2,1,100,1,0
4000,-50,4,2,1,100,0,0

[HitObjects]
100,100,3497,2,0,B|200:100,1,140
100,100,4500,2,0,B|200:100,1,140
";
        let objs = parse_osu_text(text);
        assert_eq!(objs.len(), 2);
        // 140 / (1.4 * 100 * 1.0) * 254.2373 = 254.2373 ms
        let d0 = objs[0].end_time_ms.unwrap() - objs[0].time_ms;
        assert!((d0 as f64 - 254.2373).abs() < 0.5, "first duration {d0} ms");
        // SV 2.0 after the green line at 4000: half the duration.
        let d1 = objs[1].end_time_ms.unwrap() - objs[1].time_ms;
        assert!((d1 as f64 - 127.1186).abs() < 0.5, "second duration {d1} ms");
    }

    #[test]
    fn timing_follows_lazer_fallbacks() {
        let tp = |offset, mpb, sv, inherited| TimingPoint {
            offset,
            ms_per_beat: mpb,
            sv_mult: sv,
            inherited,
        };
        let pts = vec![tp(0.0, 500.0, 1.0, false), tp(1000.0, 0.0, 2.0, true)];
        // Before the first line: first red beat length, default SV 1.0.
        assert_eq!(get_timing_at(&pts, -10.0), (500.0, 1.0));
        // After the green line: doubled SV.
        assert_eq!(get_timing_at(&pts, 1500.0), (500.0, 2.0));
        // A later red line sets a new beat length and resets the SV to 1.0.
        let mut pts2 = pts.clone();
        pts2.push(tp(2000.0, 400.0, 1.0, false));
        assert_eq!(get_timing_at(&pts2, 2500.0), (400.0, 1.0));
    }

    #[test]
    fn playfield_mods_flip_objects_and_slider_paths() {
        let text = "\
osu file format v14

[General]
SliderMultiplier:1.4

[TimingPoints]
0,500,4,2,1,100,1,0

[HitObjects]
40,60,1000,1,0,0:0:0:0:
100,100,1500,2,0,B|200:150|200:250,1,140
256,192,3000,12,0,5000,0:0:0:0:
";
        let base = parse_osu_text(text);
        assert_eq!(base.len(), 3);

        // Hard Rock: vertical flip of circles, slider heads, paths and ends.
        let mut hr = base.clone();
        apply_playfield_mods(&mut hr, PlayfieldMods::from_mods(&["HR".into()], ""));
        assert_eq!((hr[0].x, hr[0].y), (40, 384 - 60));
        assert_eq!((hr[1].x, hr[1].y), (100, 384 - 100));
        assert_eq!((hr[1].end_x, hr[1].end_y), (base[1].end_x, 384 - base[1].end_y));
        assert_eq!(hr[1].curve.len(), base[1].curve.len());
        for (a, b) in hr[1].curve.iter().zip(&base[1].curve) {
            assert!((a.0 - b.0).abs() < 1e-9);
            assert!((a.1 - (384.0 - b.1)).abs() < 1e-9);
        }
        // The spinner stays in the centre.
        assert_eq!((hr[2].x, hr[2].y), (base[2].x, base[2].y));

        // Mirror (default horizontal): x flips, y stays.
        let mut mr = base.clone();
        apply_playfield_mods(&mut mr, PlayfieldMods::from_mods(&["MR".into()], "Horizontal"));
        assert_eq!((mr[0].x, mr[0].y), (512 - 40, 60));
        for (a, b) in mr[1].curve.iter().zip(&base[1].curve) {
            assert!((a.0 - (512.0 - b.0)).abs() < 1e-9);
            assert!((a.1 - b.1).abs() < 1e-9);
        }
        // Mirror "Both" flips both axes; Mirror "Vertical" or "1" flips y.
        let mut both = base.clone();
        apply_playfield_mods(&mut both, PlayfieldMods::from_mods(&["MR".into()], "2"));
        assert_eq!((both[0].x, both[0].y), (512 - 40, 384 - 60));
        let vm = PlayfieldMods::from_mods(&["MR".into()], "1");
        assert!(!vm.flip_x && vm.flip_y);

        // No mods: nothing moves.
        let mut plain = base.clone();
        apply_playfield_mods(&mut plain, PlayfieldMods::from_mods(&[], ""));
        assert_eq!((plain[1].x, plain[1].y), (base[1].x, base[1].y));
        assert_eq!(plain[1].curve, base[1].curve);
    }

    #[test]
    fn arclength_lookup_is_monotonic() {
        let curve = vec![(0.0, 0.0), (10.0, 0.0), (10.0, 10.0)];
        let (cum, total) = polyline_arclengths(&curve);
        assert_eq!(cum, vec![0.0, 10.0, 20.0]);
        assert_eq!(total, 20.0);
        assert_eq!(sample_curve_by_arclength(&curve, &cum, total, 0.0), (0.0, 0.0));
        assert_eq!(sample_curve_by_arclength(&curve, &cum, total, 0.75), (10.0, 5.0));
        assert_eq!(sample_curve_by_arclength(&curve, &cum, total, 1.0), (10.0, 10.0));
    }

    #[test]
    fn linear_curve_samples_to_length() {
        let pts = vec![(0.0, 0.0), (100.0, 0.0)];
        let s = sample_curve("L", &pts, 11);
        assert_eq!(s.len(), 11);
        assert_eq!(s[0], (0.0, 0.0));
        assert!((s[5].0 - 50.0).abs() < 1e-9);
        let (trimmed, _, total) = truncate_curve_to_length(&s, Some(37.0));
        assert!((total - 37.0).abs() < 1e-9);
        assert!((trimmed.last().unwrap().0 - 37.0).abs() < 1e-9);
    }
}
