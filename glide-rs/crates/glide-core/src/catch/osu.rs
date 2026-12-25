//! osu!catch `.osu` beatmap parser and standard-to-catch converter.
//!
//! Every legacy hit object (native catch maps and standard maps converted by
//! lazer) is turned into the same catch objects lazer creates:
//!
//! * circle  -> `Fruit` at the clamped object x;
//! * slider  -> a `JuiceStream`: a `Fruit` at the head, repeat and tail, a
//!   `Droplet` at each slider tick, and `TinyDroplet`s between events
//!   (`osu.Game.Rulesets.Catch/Objects/JuiceStream.cs`,
//!   `osu.Game/Rulesets/Objects/SliderEventGenerator.cs`);
//! * spinner -> a `BananaShower` (bonus bananas; not part of accuracy and not
//!   played by the bot, so it is skipped).
//!
//! Lazer stores the slider path relative to the slider's start position, so
//! the nested droplet x is `clamp(start_x + path_x(progress), 0, 512)`.

use crate::osu::{parse_osu_text, polyline_arclengths, sample_curve_by_arclength, truncate_curve_to_length, HitObject};
use crate::osu::{OSU_H, OSU_W};
use std::path::Path;

/// Width of the catch playfield (the catcher moves between 0 and this x).
pub const CATCH_WIDTH: f64 = OSU_W;
/// Height of the catch playfield (dropped objects fall from top to bottom).
pub const CATCH_HEIGHT: f64 = OSU_H;
/// Slider path ticks generation is capped at this length by lazer.
const MAX_PATH_LENGTH: f64 = 100_000.0;
/// Lazer's `SliderEventGenerator.TAIL_LENIENCY`.
const TAIL_LENIENCY: f64 = -36.0;
/// Old (format v4 and lower) beatmaps shift times by this many ms.
const EARLY_VERSION_TIMING_OFFSET: f64 = 24.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum CatchKind {
    Fruit,
    Droplet,
    TinyDroplet,
}

/// One catch object the player can catch.
#[derive(Clone, Debug, PartialEq)]
pub struct CatchObject {
    pub time_ms: i64,
    pub x: f64,
    pub kind: CatchKind,
}

#[derive(Clone, Debug, Default)]
pub struct CatchBeatmap {
    pub mode: i64,
    pub od: f64,
    pub hp: f64,
    pub objects: Vec<CatchObject>,
    pub fruits: usize,
    pub droplets: usize,
    pub tiny: usize,
}

impl CatchBeatmap {
    /// First object time in ms (0 when empty).
    pub fn first_time_ms(&self) -> i64 {
        self.objects.first().map(|o| o.time_ms).unwrap_or(0)
    }

    /// Last object time in ms (0 when empty).
    pub fn last_end_ms(&self) -> i64 {
        self.objects.iter().map(|o| o.time_ms).max().unwrap_or(0)
    }

    pub fn totals(&self) -> crate::catch::pp::ObjectTotals {
        crate::catch::pp::ObjectTotals {
            fruits: self.fruits as i64,
            droplets: self.droplets as i64,
            tiny: self.tiny as i64,
        }
    }
}

// ─────────────────────────── Timing helpers ──────────────────────────────────

#[derive(Clone, Debug)]
struct DifficultyPoint {
    offset: f64,
    /// `Some(beat_len)` for an uninherited (red) line, `None` for inherited.
    beat_len: Option<f64>,
    sv: f64,
}

/// Beat length (ms per beat) and slider velocity multiplier at time `t`.
/// Mirrors the decoder rules used by osu.rs: beat length comes from the last
/// uninherited line at/before `t` (falling back to the first red line, then
/// 500 ms), slider velocity from the last line at/before `t` (red lines reset
/// it to 1.0; default 1.0 before the first line).
fn timing_at(points: &[DifficultyPoint], t: f64) -> (f64, f64) {
    let mut beat: Option<f64> = None;
    let mut sv = 1.0;
    for p in points {
        if p.offset > t {
            break;
        }
        match p.beat_len {
            Some(b) => {
                beat = Some(b);
                sv = 1.0;
            }
            None => sv = p.sv,
        }
    }
    let beat = beat
        .or_else(|| points.iter().find_map(|p| p.beat_len))
        .unwrap_or(500.0);
    (beat, sv)
}

/// Lazer's `LegacyRulesetExtensions.GetPrecisionAdjustedBeatLength` for the
/// catch ruleset (`"fruits"`).
fn adjusted_beat_length(beat_len: f64, sv: f64) -> f64 {
    if sv <= 0.0 || !sv.is_finite() {
        return beat_len;
    }
    let sv_as_beat = -100.0 / sv;
    let mult = if sv_as_beat < 0.0 {
        ((-sv_as_beat) as f32).clamp(10.0, 1000.0) as f64 / 100.0
    } else {
        1.0
    };
    beat_len * mult
}

// ─────────────────────────── Slider events ──────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EventKind {
    Tick,
    LegacyLastTick,
    Head,
    Tail,
    Repeat,
}

#[derive(Clone, Copy, Debug)]
struct Event {
    kind: EventKind,
    time: f64,
    progress: f64,
}

/// Port of lazer's `SliderEventGenerator.Generate`.
fn slider_events(
    start_time: f64,
    span_duration: f64,
    velocity: f64,
    tick_distance: f64,
    total_distance: f64,
    span_count: usize,
) -> Vec<Event> {
    let length = total_distance.min(MAX_PATH_LENGTH);
    let tick_distance = tick_distance.clamp(0.0, length);
    let min_distance_from_end = velocity * 10.0;
    let mut events: Vec<Event> = Vec::new();

    events.push(Event {
        kind: EventKind::Head,
        time: start_time,
        progress: 0.0,
    });

    for span in 0..span_count {
        let span_start = start_time + span as f64 * span_duration;
        let reversed = span % 2 == 1;
        if tick_distance > 0.0 && length > 0.0 {
            let mut ticks: Vec<Event> = Vec::new();
            let mut d = tick_distance;
            // Guard against pathological files (tick distance tiny, length
            // large) so the loop always terminates.
            let mut guard = 0usize;
            while d <= length + 1e-9 && guard < 200_000 {
                guard += 1;
                if d >= length - min_distance_from_end {
                    break;
                }
                let path_progress = d / length;
                let time_progress = if reversed { 1.0 - path_progress } else { path_progress };
                ticks.push(Event {
                    kind: EventKind::Tick,
                    time: span_start + time_progress * span_duration,
                    progress: path_progress,
                });
                d += tick_distance;
            }
            if reversed {
                ticks.reverse();
            }
            events.extend(ticks);
        }
        if span + 1 < span_count {
            events.push(Event {
                kind: EventKind::Repeat,
                time: span_start + span_duration,
                progress: ((span + 1) % 2) as f64,
            });
        }
    }

    let total_duration = span_count as f64 * span_duration;
    let final_span_start = start_time + (span_count.saturating_sub(1)) as f64 * span_duration;
    let legacy_time = (start_time + total_duration / 2.0)
        .max((final_span_start + span_duration) + TAIL_LENIENCY);
    let mut legacy_progress = if span_duration.abs() > 1e-9 {
        (legacy_time - final_span_start) / span_duration
    } else {
        0.0
    };
    if span_count % 2 == 0 {
        legacy_progress = 1.0 - legacy_progress;
    }
    events.push(Event {
        kind: EventKind::LegacyLastTick,
        time: legacy_time,
        progress: legacy_progress,
    });
    events.push(Event {
        kind: EventKind::Tail,
        time: start_time + total_duration,
        progress: (span_count % 2) as f64,
    });
    events
}

// ─────────────────────────── Parsing ────────────────────────────────────────

/// Parse a `.osu` file (Mode 0 converted or Mode 2 native) into catch objects.
pub fn parse_osu_file(path: &Path) -> Result<CatchBeatmap, String> {
    let bytes =
        std::fs::read(path).map_err(|e| format!("could not read {}: {e}", path.display()))?;
    let text = String::from_utf8_lossy(&bytes);
    parse_osu_text_catch(&text)
}

/// Build the relative slider path (start at 0,0) from a parsed standard
/// hit object and trim/extend it to the slider's expected length.
fn path_from_hit_object(o: &HitObject, expected_len: Option<f64>) -> (Vec<(f64, f64)>, Vec<f64>, f64) {
    let sx = o.x as f64;
    let sy = o.y as f64;
    // The shared parser sampled the curve from the absolute control points.
    // Shift it so the slider starts at (0, 0), like lazer's legacy decoder.
    let mut pts: Vec<(f64, f64)> = o.curve.iter().map(|p| (p.0 - sx, p.1 - sy)).collect();
    if pts.is_empty() {
        pts.push((0.0, 0.0));
    }
    if pts.len() == 1 {
        pts.push(pts[0]);
    }
    let (mut cum, mut total) = polyline_arclengths(&pts);
    let expected = match expected_len {
        Some(e) if e > 0.0 => e,
        _ => {
            // No expected length: natural path length (guard against 0).
            return (pts, cum, total);
        }
    };

    if (total - expected).abs() <= 1e-6 {
        return (pts, cum, expected);
    }

    if expected < total {
        let (trimmed, tcum, ttotal) = truncate_curve_to_length(&pts, Some(expected));
        return (trimmed, tcum, ttotal);
    }

    // Lengthen along the last segment direction, like SliderPath does when the
    // expected distance is longer than the sampled control points.
    if total <= 1e-9 {
        // Zero-length path: cannot extend.
        return (pts, cum, total);
    }
    let last = *pts.last().unwrap();
    let prev = pts[pts.len() - 2];
    if (last.0 - prev.0).abs() <= 1e-9 && (last.1 - prev.1).abs() <= 1e-9 {
        // Lazer does not extend when the last two path points are equal.
        return (pts, cum, total);
    }
    let dx = last.0 - prev.0;
    let dy = last.1 - prev.1;
    let seg = (dx * dx + dy * dy).sqrt();
    let add = expected - total;
    let new_last = (last.0 + dx / seg * add, last.1 + dy / seg * add);
    if let Some(last_mut) = pts.last_mut() {
        *last_mut = new_last;
    }
    total = expected;
    if let Some(c) = cum.last_mut() {
        *c = expected;
    }
    (pts, cum, total)
}

fn path_x_at(path: &[(f64, f64)], cum: &[f64], total: f64, progress: f64) -> f64 {
    let p = progress.clamp(0.0, 1.0);
    sample_curve_by_arclength(path, cum, total, p).0
}

/// Parse `.osu` text into catch objects.
pub fn parse_osu_text_catch(text: &str) -> Result<CatchBeatmap, String> {
    let mut bm = CatchBeatmap::default();
    let mut version: i64 = 14;
    let mut slider_mult = 1.4_f64;
    let mut tick_rate = 1.0_f64;
    let mut points: Vec<DifficultyPoint> = Vec::new();
    let mut section = String::new();
    let mut first_line = true;

    for raw_line in text.lines() {
        let line = raw_line.trim().trim_start_matches('\u{feff}');
        if first_line {
            first_line = false;
            let lower = line.to_ascii_lowercase();
            if let Some(pos) = lower.find("osu file format v") {
                if let Ok(v) = lower[pos + "osu file format v".len()..].trim().parse::<i64>() {
                    version = v;
                }
            }
        }
        if line.is_empty() || line.starts_with("//") {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].to_ascii_lowercase();
            continue;
        }
        match section.as_str() {
            "general" => {
                if let Some((k, v)) = line.split_once(':') {
                    if k.trim().eq_ignore_ascii_case("Mode") {
                        bm.mode = v.trim().parse::<i64>().unwrap_or(0);
                    }
                }
            }
            "difficulty" => {
                if let Some((k, v)) = line.split_once(':') {
                    let key = k.trim();
                    let val = v.trim().parse::<f64>().unwrap_or(f64::NAN);
                    if key.eq_ignore_ascii_case("OverallDifficulty") && val.is_finite() {
                        bm.od = val;
                    } else if key.eq_ignore_ascii_case("HPDrainRate") && val.is_finite() {
                        bm.hp = val;
                    } else if key.eq_ignore_ascii_case("SliderMultiplier") && val.is_finite() {
                        slider_mult = val;
                    } else if key.eq_ignore_ascii_case("SliderTickRate") && val.is_finite() {
                        tick_rate = val;
                    }
                }
            }
            "timingpoints" => {
                let parts: Vec<&str> = line.split(',').collect();
                if parts.len() >= 2 {
                    let (Ok(offset), Ok(beat_len)) = (
                        parts[0].trim().parse::<f64>(),
                        parts[1].trim().parse::<f64>(),
                    ) else {
                        continue;
                    };
                    if !offset.is_finite() || !beat_len.is_finite() || beat_len == 0.0 {
                        continue;
                    }
                    let offset = offset + if version < 5 { EARLY_VERSION_TIMING_OFFSET } else { 0.0 };
                    if beat_len > 0.0 {
                        points.push(DifficultyPoint {
                            offset,
                            beat_len: Some(beat_len),
                            sv: 1.0,
                        });
                    } else {
                        points.push(DifficultyPoint {
                            offset,
                            beat_len: None,
                            sv: -100.0 / beat_len,
                        });
                    }
                }
            }
            _ => {}
        }
    }
    // Stable sort by offset: same-time points keep their file order.
    points.sort_by(|a, b| a.offset.total_cmp(&b.offset));

    // Lazer clamps these difficulty values when decoding legacy maps.
    slider_mult = slider_mult.clamp(0.4, 3.6);
    tick_rate = tick_rate.clamp(0.5, 8.0);

    if bm.mode != 0 && bm.mode != 2 {
        return Err(format!(
            "beatmap mode {} is not osu!standard or osu!catch",
            bm.mode
        ));
    }

    // The shared parser gives every legacy hit object (circles, sliders with
    // sampled absolute curves, spinners) and sorts them by start time.
    let hit_objects = parse_osu_text(text);

    // The shared parser only keeps the trimmed curve length, so read the raw
    // slider length (`parts[7]`) and repeat count from the file as well. The
    // two lists are aligned by the same stable time sort.
    #[derive(Clone, Copy)]
    struct RawObj {
        time: i64,
        slen: Option<f64>,
        repeats: i64,
    }
    let mut raw_objs: Vec<RawObj> = Vec::new();
    let mut in_hit_objects = false;
    for raw_line in text.lines() {
        let s = raw_line.trim();
        if s == "[HitObjects]" {
            in_hit_objects = true;
            continue;
        }
        if !in_hit_objects {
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
        let (Ok(_x), Ok(_y), Ok(t), Ok(otype)) = (
            p[0].trim().parse::<i64>(),
            p[1].trim().parse::<i64>(),
            p[2].trim().parse::<i64>(),
            p[3].trim().parse::<i64>(),
        ) else {
            continue;
        };
        let repeats = p.get(6).and_then(|v| v.trim().parse::<i64>().ok()).unwrap_or(1);
        let slen = p
            .get(7)
            .and_then(|v| v.trim().parse::<f64>().ok())
            .filter(|v| v.is_finite() && *v > 0.0);
        let _ = otype;
        raw_objs.push(RawObj {
            time: t,
            slen,
            repeats,
        });
    }
    raw_objs.sort_by_key(|o| o.time);
    let raw_aligned = raw_objs.len() == hit_objects.len()
        && raw_objs
            .iter()
            .zip(hit_objects.iter())
            .all(|(r, o)| r.time == o.time_ms);
    if !raw_aligned {
        raw_objs.clear();
    }

    let time_offset = if version < 5 { EARLY_VERSION_TIMING_OFFSET } else { 0.0 };
    let mut objects: Vec<CatchObject> = Vec::new();
    let mut fruits = 0usize;
    let mut droplets = 0usize;
    let mut tiny = 0usize;

    let mut push = |objs: &mut Vec<CatchObject>, time: f64, x: f64, kind: CatchKind| {
        let x = x.clamp(0.0, OSU_W);
        let t = time.round() as i64;
        objs.push(CatchObject {
            time_ms: t,
            x,
            kind,
        });
        match kind {
            CatchKind::Fruit => fruits += 1,
            CatchKind::Droplet => droplets += 1,
            CatchKind::TinyDroplet => tiny += 1,
        }
    };

    for (oi, o) in hit_objects.iter().enumerate() {
        if o.is_spinner {
            continue; // BananaShower: bonus bananas only.
        }
        let start = o.time_ms as f64 + time_offset;
        let sx = o.x as f64;
        if o.is_slider {
            let raw = raw_objs.get(oi);
            // Raw slider length when available; otherwise fall back to the
            // shared parser's curve length.
            let slen = match raw {
                Some(r) => r.slen,
                None => {
                    if o.arc_total > 0.0 {
                        Some(o.arc_total)
                    } else {
                        None
                    }
                }
            };
            let repeats = raw.map(|r| r.repeats).unwrap_or(o.slider_repeats);
            let (path, cum, dist) = path_from_hit_object(o, slen);
            let mut spans = repeats.max(1) as usize;
            if dist <= 1e-9 {
                // Lazer resets repeats of zero-length sliders to zero.
                spans = 1;
            }
            let (beat_len, sv) = timing_at(&points, start);
            let adjusted = adjusted_beat_length(beat_len, sv);
            let velocity = if adjusted > 0.0 {
                100.0 * slider_mult / adjusted
            } else {
                0.0
            };
            let tick_dist_mult = if version < 8 { 1.0 / sv } else { 1.0 };
            let tick_distance = velocity * beat_len / tick_rate * tick_dist_mult;
            let span_duration = if velocity > 0.0 { dist / velocity } else { 0.0 };
            let events = slider_events(start, span_duration, velocity, tick_distance, dist, spans);

            let mut last: Option<Event> = None;
            for e in events {
                if let Some(le) = last {
                    let since_last = (e.time as i64) - (le.time as i64);
                    if since_last > 80 {
                        let since_f = since_last as f64;
                        let mut between = since_f;
                        while between > 100.0 {
                            between /= 2.0;
                        }
                        let mut t = between;
                        let mut guard = 0usize;
                        while t < since_f && guard < 10_000 {
                            guard += 1;
                            let prog = le.progress
                                + (t / since_f) * (e.progress - le.progress);
                            let x = sx + path_x_at(&path, &cum, dist, prog);
                            push(&mut objects, t + le.time, x, CatchKind::TinyDroplet);
                            t += between;
                        }
                    }
                }
                last = Some(e);
                let x = sx + path_x_at(&path, &cum, dist, e.progress);
                match e.kind {
                    EventKind::Tick => push(&mut objects, e.time, x, CatchKind::Droplet),
                    EventKind::Head | EventKind::Repeat | EventKind::Tail => {
                        push(&mut objects, e.time, x, CatchKind::Fruit)
                    }
                    EventKind::LegacyLastTick => {}
                }
            }
        } else {
            push(&mut objects, start, sx, CatchKind::Fruit);
        }
    }

    // Sort by time; same-time objects keep a stable order (fruit, droplet, tiny).
    objects.sort_by(|a, b| a.time_ms.cmp(&b.time_ms).then(a.kind.cmp(&b.kind)));
    bm.fruits = fruits;
    bm.droplets = droplets;
    bm.tiny = tiny;
    bm.objects = objects;
    Ok(bm)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_STD: &str = "osu file format v14

[General]
Mode: 0

[Difficulty]
HPDrainRate: 5
CircleSize: 4
OverallDifficulty: 8
SliderMultiplier: 1.4
SliderTickRate: 2

[TimingPoints]
0,500,4,2,1,100,1,0

[HitObjects]
100,192,1000,1,0,0:0:0:0:
256,192,2000,2,0,B|356:192|356:292,2,140,0|0|0:0|0:0|0:0:0:0:
100,192,4000,12,0,6000:0:0:0:
";

    #[test]
    fn converts_circle_slider_and_skips_spinner() {
        let bm = parse_osu_text_catch(SAMPLE_STD).unwrap();
        assert_eq!(bm.mode, 0);
        // Circle -> fruit at x=100.
        let fruit = bm.objects.iter().find(|o| o.time_ms == 1000).unwrap();
        assert_eq!(fruit.kind, CatchKind::Fruit);
        assert!((fruit.x - 100.0).abs() < 1e-9);
        // Spinner (type 12) creates no objects.
        assert!(!bm.objects.iter().any(|o| o.time_ms >= 4000));
        // Slider: fruits at head/repeat/tail and droplets in between.
        assert!(bm.objects.iter().any(|o| o.time_ms == 2000 && o.kind == CatchKind::Fruit));
        assert!(bm.objects.iter().any(|o| o.time_ms > 2000 && o.kind == CatchKind::Droplet));
        assert!(bm.objects.iter().any(|o| o.kind == CatchKind::TinyDroplet));
        assert_eq!(bm.fruits + bm.droplets + bm.tiny, bm.objects.len());
        // All x are inside the playfield.
        assert!(bm.objects.iter().all(|o| (0.0..=512.0).contains(&o.x)));
    }

    #[test]
    fn rejects_other_rulesets() {
        let text = SAMPLE_STD.replace("Mode: 0", "Mode: 3");
        assert!(parse_osu_text_catch(&text).is_err());
    }

    #[test]
    fn straight_slider_ends_at_its_far_end() {
        // Horizontal slider from x=100 to x=300, length 200, 1 span.
        let text = SAMPLE_STD.replace(
            "256,192,2000,2,0,B|356:192|356:292,2,140,0|0|0:0|0:0|0:0:0:0:",
            "100,192,2000,2,0,L|300:192,1,200,0|0,0:0|0:0:0:0:",
        );
        let bm = parse_osu_text_catch(&text).unwrap();
        // Velocity = 100 * 1.4 / 500 = 0.28 px/ms -> 200 px takes ~714 ms.
        let slider: Vec<&CatchObject> = bm
            .objects
            .iter()
            .filter(|o| o.time_ms >= 2000 && o.time_ms <= 2800)
            .collect();
        let last = slider.iter().max_by_key(|o| o.time_ms).unwrap();
        assert_eq!(last.kind, CatchKind::Fruit);
        assert!((last.x - 300.0).abs() < 1.0, "tail x = {}", last.x);
        let head = slider.iter().min_by_key(|o| o.time_ms).unwrap();
        assert!((head.x - 100.0).abs() < 1.0);
        let droplet = slider.iter().find(|o| o.kind == CatchKind::Droplet).unwrap();
        assert!(droplet.time_ms > 2000 && droplet.time_ms < last.time_ms);
        assert!(droplet.x > 150.0 && droplet.x < 250.0, "droplet x = {}", droplet.x);
    }

    #[test]
    fn accuracy_formula() {
        use crate::catch::pp::*;
        let c = Counts {
            great: 1,
            ok: 0,
            meh: 0,
            miss: 0,
        };
        assert!((accuracy(&c, 0) - 1.0).abs() < 1e-12);
    }

    fn walk_osu(root: &Path, out: &mut Vec<std::path::PathBuf>, max_depth: usize) {
        if max_depth == 0 {
            return;
        }
        let Ok(rd) = std::fs::read_dir(root) else {
            return;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                walk_osu(&p, out, max_depth - 1);
            } else if let Ok(bytes) = std::fs::read(&p) {
                if bytes.len() < 2_000_000 && bytes.starts_with(b"osu file format") {
                    out.push(p);
                }
            }
        }
    }

    /// Compare parsed object counts with Tosu's lazer calculator (rosu-pp)
    /// for every native catch map and a sample of standard maps.
    /// Needs osu! + Tosu running; run with `--ignored --nocapture`.
    #[test]
    #[ignore = "needs Tosu running and the osu! song library"]
    fn oracle_object_counts() {
        use crate::tosu_api::{calculate_pp, CalcCounts};
        let root = Path::new(r"C:\Users\apurv\AppData\Roaming\osu\files");
        let mut files = Vec::new();
        walk_osu(root, &mut files, 6);
        files.sort();
        let mut native: Vec<_> = Vec::new();
        let mut std_maps: Vec<_> = Vec::new();
        for f in &files {
            let Ok(text) = std::fs::read_to_string(f) else {
                continue;
            };
            let mode = text
                .lines()
                .find(|l| l.trim().starts_with("Mode:"))
                .and_then(|l| l.split(':').nth(1))
                .and_then(|v| v.trim().parse::<i64>().ok())
                .unwrap_or(0);
            if mode == 2 && native.len() < 40 {
                native.push((f.clone(), text));
            } else if mode == 0 && std_maps.len() < 40 {
                // Spread the sample over the library (every 60th file).
                if files.len() > 0 && (std_maps.len() == 0 || text.len() % 61 == 0) {
                    std_maps.push((f.clone(), text));
                }
            }
        }
        let mut ok = 0usize;
        let mut bad = 0usize;
        for (label, list) in [("native", native), ("standard", std_maps)] {
            for (path, text) in list {
                let bm = match parse_osu_text_catch(&text) {
                    Ok(b) => b,
                    Err(e) => {
                        println!("PARSE-ERR {label} {}: {e}", path.display());
                        bad += 1;
                        continue;
                    }
                };
                let path_s = path.to_string_lossy().to_string();
                let reply = match calculate_pp(&path_s, 2, 0, &CalcCounts::default()) {
                    Ok(r) => r,
                    Err(e) => {
                        println!("API-ERR {label} {}: {e}", path.display());
                        bad += 1;
                        continue;
                    }
                };
                let d = reply.difficulty;
                let got = (bm.fruits as i64, bm.droplets as i64, bm.tiny as i64);
                let want = (d.n_fruits, d.n_droplets, d.n_tiny_droplets);
                if got == want {
                    ok += 1;
                } else {
                    bad += 1;
                    println!(
                        "MISMATCH {label} {}: got fruits/droplets/tiny {:?}, tosu {:?} (mode {} arcs {:?})",
                        path.display(),
                        got,
                        want,
                        bm.mode,
                        text.lines().find(|l| l.contains("Mode:")).map(|s| s.trim().to_string())
                    );
                }
            }
        }
        println!("oracle: {ok} matched, {bad} mismatched");
        assert_eq!(bad, 0, "object counts must match Tosu/rosu-pp");
    }
}
