//! Native osu!taiko and standard-to-taiko converted beatmap parsing.
//!
//! The conversion follows osu!lazer's `TaikoBeatmapConverter`:
//!   * a circle becomes a Hit; its colour comes from the hit sound (whistle or
//!     clap -> rim / kat) and its strength from the finish bit;
//!   * a slider becomes a DrumRoll, or for converted standard maps a run of
//!     Hit circles when it is short enough (`shouldConvertSliderToHits`);
//!   * a spinner becomes a Swell.
//!
//! Hit times are in milliseconds, rounded to the nearest millisecond.

use std::path::Path;

/// Global speed multiplier osu!taiko applies to slider velocity. Lazer and
/// rosu-pp keep it as an `f32`; the tiny rounding difference decides sliders
/// that are exactly two beats long (split into hits vs. drum roll), so the
/// value is stored as `f32` and widened, not written as a double literal.
const VELOCITY_MULTIPLIER_F32: f32 = 1.4;
const OSU_BASE_SCORING_DISTANCE: f32 = 100.0;

/// Kind of a top-level taiko object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaikoKind {
    Hit,
    DrumRoll,
    Swell,
}

/// One top-level taiko object.
#[derive(Clone, Debug, PartialEq)]
pub struct TaikoObject {
    pub time_ms: i64,
    /// Equal to `time_ms` for a Hit; the end time for DrumRoll / Swell.
    pub end_time_ms: i64,
    pub kind: TaikoKind,
    /// Rim hit (kat). Only meaningful for `Hit`.
    pub is_kat: bool,
    /// Strong (big) note. Only meaningful for `Hit`.
    pub is_strong: bool,
}

impl TaikoObject {
    pub fn is_hit(&self) -> bool {
        self.kind == TaikoKind::Hit
    }

    /// Great/Ok/Miss judgement slots this object contributes: 1 for a hit
    /// (strong hits add a bonus hit, not a second combo/accuracy judgement),
    /// 0 for bonus objects (drum rolls and swells carry ticks only).
    pub fn judgement_slots(&self) -> usize {
        match self.kind {
            TaikoKind::Hit => 1,
            _ => 0,
        }
    }
}

/// A parsed taiko beatmap (native or converted).
#[derive(Clone, Debug, Default)]
pub struct TaikoBeatmap {
    /// Mode of the `.osu` file (0 standard / 1 taiko).
    pub mode: i64,
    pub od: f64,
    pub hp: f64,
    pub objects: Vec<TaikoObject>,
    pub hits: usize,
    pub strong_hits: usize,
    pub drumrolls: usize,
    pub swells: usize,
}

impl TaikoBeatmap {
    /// True when the objects come from converting a standard beatmap.
    pub fn is_converted(&self) -> bool {
        self.mode == 0
    }

    /// First object start time in ms (0 when empty).
    pub fn first_time_ms(&self) -> i64 {
        self.objects.first().map(|o| o.time_ms).unwrap_or(0)
    }

    /// Last object end time in ms (0 when empty).
    pub fn last_end_ms(&self) -> i64 {
        self.objects
            .iter()
            .map(|o| o.end_time_ms.max(o.time_ms))
            .max()
            .unwrap_or(0)
    }

    /// Total Great/Ok/Miss judgement slots (one per hit object).
    pub fn judgement_slots(&self) -> usize {
        self.objects.iter().map(|o| o.judgement_slots()).sum()
    }
}

// ─────────────────────────── Timing points ───────────────────────────────────

#[derive(Clone, Debug)]
struct TimingPoint {
    offset: f64,
    /// Positive beat length for an uninherited (red) line.
    beat_len: f64,
    /// Slider velocity multiplier (only used for inherited lines).
    sv: f64,
    inherited: bool,
}

/// Beat length and slider velocity at `t`, following lazer's legacy decoder:
///   * beat length: last red line at or before `t`, else the first red line,
///     else 500 ms;
///   * slider velocity: last line at or before `t` (a red line resets it to 1),
///     default 1 before the first line.
fn timing_at(pts: &[TimingPoint], t: f64) -> (f64, f64) {
    let mut beat: Option<f64> = None;
    let mut sv = 1.0;
    for p in pts {
        if p.offset > t {
            break;
        }
        if !p.inherited {
            beat = Some(p.beat_len);
            sv = 1.0;
        } else {
            sv = p.sv;
        }
    }
    let beat = beat
        .or_else(|| pts.iter().find(|p| !p.inherited).map(|p| p.beat_len))
        .unwrap_or(500.0);
    (beat, sv)
}

/// `LegacyRulesetExtensions.GetPrecisionAdjustedBeatLength` for taiko.
fn adjusted_beat_length(beat_len: f64, sv: f64) -> f64 {
    // sliderVelocityAsBeatLength = -100 / sv; bpmMultiplier uses the f32 clamp
    // of its negation, then divides by 100 in double precision.
    let raw = 100.0 / sv;
    let mult = (raw as f32).clamp(10.0, 10_000.0) as f64 / 100.0;
    beat_len * mult
}

/// Hit sound bits that make a Hit a rim (kat) or a strong note.
fn kat_and_strong(sound: i64) -> (bool, bool) {
    let kat = sound & 2 != 0 || sound & 8 != 0;
    let strong = sound & 4 != 0;
    (kat, strong)
}

/// Geometric length of a slider path (fallback when the file has no length).
fn geometric_length(ctype: &str, points: &[(f64, f64)]) -> f64 {
    if points.len() < 2 {
        return 0.0;
    }
    let sampled = crate::osu::sample_curve(ctype, points, 2000);
    crate::osu::polyline_arclengths(&sampled).1
}

/// Parse a `.osu` file: mode 1 is played as native taiko, mode 0 is converted
/// from osu!standard. Other modes are rejected.
pub fn parse_osu_file(path: &Path) -> Result<TaikoBeatmap, String> {
    let bytes = std::fs::read(path)
        .map_err(|e| format!("could not read {}: {e}", path.display()))?;
    let text = String::from_utf8_lossy(&bytes);
    parse_osu_text(&text)
}

/// Parse `.osu` text for taiko (native mode 1 or converted mode 0).
pub fn parse_osu_text(text: &str) -> Result<TaikoBeatmap, String> {
    let mut bm = TaikoBeatmap::default();
    let mut version = 14_i64;
    let mut first_line = true;
    let mut section = String::new();
    let mut slider_multiplier = 1.4_f64;
    let mut slider_tick_rate = 1.0_f64;
    let mut timing: Vec<TimingPoint> = Vec::new();
    let mut hit_lines: Vec<String> = Vec::new();
    let mut obj_index: usize = 0;

    for raw in text.lines() {
        let line = raw.trim().trim_start_matches('\u{feff}');
        if first_line {
            first_line = false;
            if let Some(rest) = line.strip_prefix("osu file format v") {
                if let Ok(v) = rest.trim().parse::<i64>() {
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
                    if !val.is_finite() {
                        continue;
                    }
                    if key.eq_ignore_ascii_case("OverallDifficulty") {
                        bm.od = val;
                    } else if key.eq_ignore_ascii_case("HPDrainRate") {
                        bm.hp = val;
                    } else if key.eq_ignore_ascii_case("SliderMultiplier") {
                        slider_multiplier = val;
                    } else if key.eq_ignore_ascii_case("SliderTickRate") {
                        slider_tick_rate = val;
                    }
                }
            }
            "timingpoints" => {
                let p: Vec<&str> = line.split(',').collect();
                if p.len() < 2 {
                    continue;
                }
                let (Ok(offset), Ok(beat_len)) =
                    (p[0].trim().parse::<f64>(), p[1].trim().parse::<f64>())
                else {
                    continue;
                };
                let uninherited = p
                    .get(6)
                    .map(|v| v.trim() != "0")
                    .unwrap_or(beat_len > 0.0);
                if beat_len > 0.0 {
                    timing.push(TimingPoint {
                        offset,
                        beat_len,
                        sv: 1.0,
                        inherited: !uninherited,
                    });
                } else if beat_len < 0.0 {
                    timing.push(TimingPoint {
                        offset,
                        beat_len: 0.0,
                        sv: (100.0 / -beat_len).clamp(0.1, 10.0),
                        inherited: true,
                    });
                }
            }
            "hitobjects" => hit_lines.push(line.to_string()),
            _ => {}
        }
    }

    if bm.mode != 0 && bm.mode != 1 {
        return Err(format!(
            "this beatmap file is mode {} — osu!taiko needs a taiko map or a converted standard map",
            bm.mode
        ));
    }
    if slider_tick_rate <= 0.0 {
        slider_tick_rate = 1.0;
    }
    timing.sort_by(|a, b| a.offset.total_cmp(&b.offset));

    let native = bm.mode == 1;

    for line in &hit_lines {
        let p: Vec<&str> = line.split(',').collect();
        if p.len() < 5 {
            continue;
        }
        let (Ok(ox), Ok(oy), Ok(start), Ok(kind), Ok(hitsound)) = (
            p[0].trim().parse::<f64>(),
            p[1].trim().parse::<f64>(),
            p[2].trim().parse::<f64>(),
            p[3].trim().parse::<i64>(),
            p[4].trim().parse::<i64>(),
        ) else {
            continue;
        };
        let _ = (ox, oy);
        let is_slider = kind & 2 != 0;
        let is_spinner = kind & 8 != 0;
        if is_spinner {
            // Spinner -> Swell. The end time is the first extra parameter.
            let end = p
                .get(5)
                .and_then(|s| s.split(':').next())
                .and_then(|s| s.trim().parse::<f64>().ok())
                .unwrap_or(start);
            bm.objects.push(TaikoObject {
                time_ms: start.round() as i64,
                end_time_ms: end.round() as i64,
                kind: TaikoKind::Swell,
                is_kat: false,
                is_strong: false,
            });
            obj_index += 1;
            continue;
        }
        if is_slider {
            // Slider syntax: curve, slides, length, edgeSounds, edgeSets, ...
            let slides = p
                .get(6)
                .and_then(|s| s.trim().parse::<i64>().ok())
                .unwrap_or(1)
                .max(1);
            let spans = slides;
            let declared_len = p
                .get(7)
                .and_then(|s| s.trim().parse::<f64>().ok())
                .unwrap_or(0.0);
            let path_len = if declared_len > 0.0 {
                declared_len
            } else {
                // No declared length: use the sampled curve length.
                let mut pts: Vec<(f64, f64)> = vec![(ox, oy)];
                let mut ctype = String::from("B");
                if let Some(curve) = p.get(5) {
                    let tokens: Vec<&str> = curve.split('|').collect();
                    if !tokens.is_empty() {
                        ctype = tokens[0].trim().to_uppercase();
                        for tok in &tokens[1..] {
                            let mut it = tok.split(':');
                            if let (Some(a), Some(b)) = (it.next(), it.next()) {
                                if let (Ok(px), Ok(py)) =
                                    (a.trim().parse::<f64>(), b.trim().parse::<f64>())
                                {
                                    pts.push((px, py));
                                }
                            }
                        }
                    }
                }
                geometric_length(&ctype, &pts)
            };

            let vm = f64::from(VELOCITY_MULTIPLIER_F32);
            let mut distance = path_len;
            distance *= vm;
            distance *= spans as f64;
            let (beat_len, sv) = timing_at(&timing, start);
            let adj_beat = adjusted_beat_length(beat_len, sv);
            let scoring_point_distance = f64::from(OSU_BASE_SCORING_DISTANCE)
                * (slider_multiplier * vm)
                / slider_tick_rate;
            let taiko_velocity = scoring_point_distance * slider_tick_rate;
            let taiko_duration = if taiko_velocity > 0.0 && adj_beat > 0.0 {
                (distance / taiko_velocity * adj_beat) as i64
            } else {
                0
            };

            if native {
                // Native taiko: every "slider" is a drum roll.
                let (_, strong) = kat_and_strong(hitsound);
                bm.objects.push(TaikoObject {
                    time_ms: start.round() as i64,
                    end_time_ms: start.round() as i64 + taiko_duration,
                    kind: TaikoKind::DrumRoll,
                    is_kat: false,
                    is_strong: strong,
                });
                obj_index += 1;
                continue;
            }

            // Converted standard slider: drum roll or a run of hits.
            let osu_velocity = taiko_velocity * (1000.0 / adj_beat);
            let beat_for_ticks = if version >= 8 { beat_len } else { adj_beat };
            let tick_spacing = (beat_for_ticks / slider_tick_rate)
                .min(taiko_duration as f64 / spans as f64);
            let split_to_hits = tick_spacing > 0.0
                && distance / osu_velocity * 1000.0 < 2.0 * beat_for_ticks;
            if !split_to_hits {
                let (_, strong) = kat_and_strong(hitsound);
                bm.objects.push(TaikoObject {
                    time_ms: start.round() as i64,
                    end_time_ms: start.round() as i64 + taiko_duration,
                    kind: TaikoKind::DrumRoll,
                    is_kat: false,
                    is_strong: strong,
                });
                obj_index += 1;
                continue;
            }
            let node_count = spans as usize + 1;
            let mut node_sounds: Vec<i64> = vec![hitsound; node_count];
            if let Some(edges) = p.get(8) {
                if !edges.is_empty() {
                    for (i, tok) in edges.split('|').enumerate() {
                        if i >= node_count {
                            break;
                        }
                        node_sounds[i] = tok.trim().parse::<i64>().unwrap_or(0);
                    }
                }
            }
            if tick_spacing <= 0.0 {
                continue;
            }
            let end_limit = start + taiko_duration as f64 + tick_spacing / 8.0;
            let mut i = 0usize;
            let mut t = start;
            while t <= end_limit {
                let sound = node_sounds[i % node_count];
                let (kat, strong) = kat_and_strong(sound);
                bm.objects.push(TaikoObject {
                    time_ms: t.round() as i64,
                    end_time_ms: t.round() as i64,
                    kind: TaikoKind::Hit,
                    is_kat: kat,
                    is_strong: strong,
                });
                i += 1;
                t += tick_spacing;
            }
            obj_index += 1;
            continue;
        }
        // Hit circle.
        let (kat, strong) = kat_and_strong(hitsound);
        bm.objects.push(TaikoObject {
            time_ms: start.round() as i64,
            end_time_ms: start.round() as i64,
            kind: TaikoKind::Hit,
            is_kat: kat,
            is_strong: strong,
        });
        obj_index += 1;
    }
    let _ = obj_index;

    // Stable sort by start time keeps the file order for equal times.
    bm.objects.sort_by_key(|o| o.time_ms);
    for o in &bm.objects {
        match o.kind {
            TaikoKind::Hit => {
                bm.hits += 1;
                if o.is_strong {
                    bm.strong_hits += 1;
                }
            }
            TaikoKind::DrumRoll => bm.drumrolls += 1,
            TaikoKind::Swell => bm.swells += 1,
        }
    }
    Ok(bm)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_map(mode: i64, objects: &str) -> String {
        format!(
            "osu file format v14\n\n[General]\nMode: {mode}\n\n[Difficulty]\nHPDrainRate: 5\nCircleSize: 4\nOverallDifficulty: 8\nSliderMultiplier: 1.4\nSliderTickRate: 1\n\n[TimingPoints]\n0,500,4,2,0,100,1,0\n\n[HitObjects]\n{objects}"
        )
    }

    #[test]
    fn converts_standard_circles_colours_and_strength() {
        let text = base_map(
            0,
            "256,192,1000,1,0,0:0:0:0:\n256,192,1500,1,2,0:0:0:0:\n256,192,2000,1,8,0:0:0:0:\n256,192,2500,1,4,0:0:0:0:\n",
        );
        let bm = parse_osu_text(&text).unwrap();
        assert_eq!(bm.mode, 0);
        assert_eq!(bm.objects.len(), 4);
        assert!(bm.objects.iter().all(|o| o.kind == TaikoKind::Hit));
        assert!(!bm.objects[0].is_kat && !bm.objects[0].is_strong);
        assert!(bm.objects[1].is_kat && !bm.objects[1].is_strong);
        assert!(bm.objects[2].is_kat && !bm.objects[2].is_strong);
        assert!(!bm.objects[3].is_kat && bm.objects[3].is_strong);
        assert_eq!(bm.hits, 4);
        assert_eq!(bm.strong_hits, 1);
        // Strong notes add a bonus hit, not a second accuracy judgement.
        assert_eq!(bm.judgement_slots(), 4);
    }

    #[test]
    fn native_sliders_become_drumrolls() {
        // SliderMultiplier 1.4: taiko velocity = 100 * 1.4 * 1.4 = 196 px/beat.
        // length 140, spans 1 -> distance 140*1.4 = 196 -> duration 500 ms.
        let text = base_map(
            1,
            "256,192,1000,2,0,B|300:200|350:200,1,140,0|0,0|0,0:0:0:0:\n256,192,3000,1,0,0:0:0:0:\n",
        );
        let bm = parse_osu_text(&text).unwrap();
        assert_eq!(bm.mode, 1);
        assert_eq!(bm.objects.len(), 2);
        assert_eq!(bm.objects[0].kind, TaikoKind::DrumRoll);
        assert_eq!(bm.objects[0].time_ms, 1000);
        assert_eq!(bm.objects[0].end_time_ms, 1500);
        assert_eq!(bm.objects[1].kind, TaikoKind::Hit);
    }

    #[test]
    fn converted_short_slider_splits_into_hits() {
        // beat 500, tick rate 1, length 70, spans 1 -> distance 98,
        // taiko velocity 196 -> duration int(98/196*500) = 250 ms.
        // tick spacing = min(500, 250) = 250; 98/392*1000 = 250 < 1000 -> split.
        // end limit = 1000 + 250 + 31.25 = 1281.25 -> hits at 1000 and 1250.
        let text = base_map(
            0,
            "256,192,1000,2,0,B|300:200|350:200,1,70,0|2,0|0,0:0:0:0:\n",
        );
        let bm = parse_osu_text(&text).unwrap();
        assert_eq!(bm.mode, 0);
        assert_eq!(bm.objects.len(), 2, "{:?}", bm.objects);
        assert!(bm.objects.iter().all(|o| o.kind == TaikoKind::Hit));
        assert_eq!(bm.objects[0].time_ms, 1000);
        assert_eq!(bm.objects[1].time_ms, 1250);
        assert!(!bm.objects[0].is_kat);
        assert!(bm.objects[1].is_kat);
    }

    #[test]
    fn converted_long_slider_becomes_drumroll() {
        // length 700, spans 1 -> distance 980 -> duration 980/196*500 = 2500 ms,
        // tick spacing = min(500, 2500) = 500, 980/392*1000 = 2500 >= 1000 -> roll.
        let text = base_map(
            0,
            "256,192,1000,2,0,B|300:200|350:200,1,700,0|0,0|0,0:0:0:0:\n",
        );
        let bm = parse_osu_text(&text).unwrap();
        assert_eq!(bm.objects.len(), 1);
        assert_eq!(bm.objects[0].kind, TaikoKind::DrumRoll);
        assert_eq!(bm.objects[0].time_ms, 1000);
        assert_eq!(bm.objects[0].end_time_ms, 3500);
    }

    #[test]
    fn spinner_becomes_swell_with_end_time() {
        let text = base_map(0, "256,192,1000,12,0,3000,0:0:0:0:\n");
        let bm = parse_osu_text(&text).unwrap();
        assert_eq!(bm.objects.len(), 1);
        assert_eq!(bm.objects[0].kind, TaikoKind::Swell);
        assert_eq!(bm.objects[0].time_ms, 1000);
        assert_eq!(bm.objects[0].end_time_ms, 3000);
    }

    #[test]
    fn rejects_other_modes() {
        let text = base_map(3, "64,192,1000,1,0,0:0:0:0:\n");
        assert!(parse_osu_text(&text).is_err());
    }

    #[test]
    fn windows_are_ordered() {
        let w = crate::taiko::pp::TaikoWindows::from_od(8.0, 1.0);
        assert!(w.is_valid());
    }

    /// Live check against Tosu's lazer calculator (needs Tosu running).
    /// Compares our converted/native judgement slot count with rosu-pp's
    /// `maxCombo` for taiko (mode 1) on real maps.
    /// Run with: `GLIDE_ORACLE_PROBE=30 cargo test -p glide-core --release
    /// taiko_oracle_probe -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn taiko_oracle_probe() {
        use crate::tosu_api::{calculate_pp, CalcCounts};
        use std::path::PathBuf;
        fn walk(dir: &Path, out: &mut Vec<PathBuf>, depth: usize) {
            if depth > 6 || out.len() > 4000 {
                return;
            }
            let Ok(rd) = std::fs::read_dir(dir) else { return };
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, out, depth + 1);
                } else if let Ok(md) = e.metadata() {
                    if md.len() < 4_000_000 {
                        out.push(p);
                    }
                }
            }
        }
        let root = std::env::var("GLIDE_SONGS")
            .unwrap_or_else(|_| "C:/Users/apurv/AppData/Roaming/osu/files".to_string());
        let per_mode: usize = std::env::var("GLIDE_ORACLE_PROBE")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(12);
        let mut files = Vec::new();
        walk(Path::new(&root), &mut files, 0);
        let mut checked = [0usize; 2];
        let mut matched = [0usize; 2];
        let mut mismatches: Vec<String> = Vec::new();
        for f in &files {
            if checked[0] >= per_mode && checked[1] >= per_mode {
                break;
            }
            let Ok(bytes) = std::fs::read(f) else { continue };
            let text = String::from_utf8_lossy(&bytes);
            if !text.starts_with("osu file format") {
                continue;
            }
            let Ok(bm) = parse_osu_text(&text) else { continue };
            let idx = if bm.mode == 1 { 1 } else { 0 };
            if checked[idx] >= per_mode {
                continue;
            }
            checked[idx] += 1;
            let path = f.to_string_lossy().to_string();
            match calculate_pp(&path, 1, 0, &CalcCounts::default()) {
                Ok(r) => {
                    let ours = bm.judgement_slots() as i64;
                    let theirs = r.difficulty.max_combo;
                    if ours == theirs {
                        matched[idx] += 1;
                    } else {
                        mismatches.push(format!(
                            "mode{} {}: ours slots={} (hits={} strong={} rolls={} swells={}) oracle maxCombo={} stars={:.2}",
                            bm.mode,
                            f.file_name().unwrap_or_default().to_string_lossy(),
                            ours, bm.hits, bm.strong_hits, bm.drumrolls, bm.swells, theirs, r.difficulty.stars
                        ));
                    }
                }
                Err(e) => mismatches.push(format!("oracle error for {}: {e}", f.display())),
            }
        }
        println!(
            "taiko oracle probe: converted(0) {}/{} matched, native(1) {}/{} matched",
            matched[0], checked[0], matched[1], checked[1]
        );
        for m in mismatches.iter().take(25) {
            println!("  MISMATCH {m}");
        }
        assert!(checked[0] > 0 && checked[1] > 0, "no maps found under {root}");
    }
}
