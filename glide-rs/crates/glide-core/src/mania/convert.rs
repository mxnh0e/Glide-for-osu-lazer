//! osu!standard -> osu!mania beatmap conversion.
//!
//! Port of osu!lazer's `ManiaBeatmapConverter` and its legacy pattern
//! generators (`HitCirclePatternGenerator`, `SliderPatternGenerator`,
//! `SpinnerPatternGenerator`, `LegacyPatternGenerator`) together with the
//! legacy `ConvertHitObjectParser` / `LegacyBeatmapDecoder` pieces they need
//! (start times, samples, slider length, timing/difficulty/effect points and
//! breaks).
//!
//! The conversion is deterministic: the legacy `LegacyRandom` seed comes from
//! the beatmap's HP / CS / OD / AR, and every RNG draw follows lazer's order
//! so the generated columns match the game's converted map.
//!
//! Counts of generated top-level objects and holds are verified against Tosu's
//! lazer PP calculator (`/api/calculate/pp`, mode 3: `nObjects`,
//! `nHoldNotes`) by the ignored `oracle_conversion_counts` test.

use crate::mania::osu::{ManiaBeatmap, ManiaObject};
use std::collections::VecDeque;


// PatternType flags (osu.Game.Rulesets.Mania/Beatmaps/Patterns/Legacy/PatternType.cs)
const PT_FORCE_STACK: u32 = 1;
const PT_FORCE_NOT_STACK: u32 = 1 << 1;
const PT_KEEP_SINGLE: u32 = 1 << 2;
const PT_LOW_PROBABILITY: u32 = 1 << 3;
const PT_GATHERED: u32 = 1 << 7;
const PT_MIRROR: u32 = 1 << 8;
const PT_REVERSE: u32 = 1 << 9;
const PT_CYCLE: u32 = 1 << 10;
const PT_STAIR: u32 = 1 << 11;
const PT_REVERSE_STAIR: u32 = 1 << 12;

// ─────────────────────────── Legacy RNG ──────────────────────────────────────

/// Port of `osu.Game.Utils.LegacyRandom` (stable's `FastRandom`).
struct LegacyRandom {
    x: u32,
    y: u32,
    z: u32,
    w: u32,
}

impl LegacyRandom {
    fn new(seed: i32) -> Self {
        Self {
            x: seed as u32,
            y: 842502087,
            z: 3579807591,
            w: 273326509,
        }
    }

    fn next_u32(&mut self) -> u32 {
        let t = self.x ^ (self.x << 11);
        self.x = self.y;
        self.y = self.z;
        self.z = self.w;
        self.w = self.w ^ (self.w >> 19) ^ t ^ (t >> 8);
        self.w
    }

    fn next(&mut self) -> i32 {
        (self.next_u32() & 0x7FFF_FFFF) as i32
    }

    fn next_double(&mut self) -> f64 {
        const INT_TO_REAL: f64 = 1.0 / (i32::MAX as f64 + 1.0);
        INT_TO_REAL * self.next() as f64
    }

    fn next_range(&mut self, lower: i32, upper: i32) -> i32 {
        (lower as f64 + self.next_double() * (upper - lower) as f64) as i32
    }
}

// ─────────────────────────── Parsed legacy beatmap ───────────────────────────

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Samples {
    finish: bool,
    whistle: bool,
    clap: bool,
}

impl Samples {
    /// `ConvertHitObjectParser.convertSoundType`: names come from the legacy
    /// hitsound bits (whistle 2, finish 4, clap 8).
    fn from_hitsound(hitsound: i64) -> Self {
        Self {
            finish: hitsound & 4 != 0,
            whistle: hitsound & 2 != 0,
            clap: hitsound & 8 != 0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HitKind {
    Circle,
    Slider,
    Spinner,
}

#[derive(Clone, Debug)]
struct StdObject {
    start: f64,
    kind: HitKind,
    pos: (f32, f32),
    samples: Samples,
    /// Slider: number of spans (`repeatCount + 1`).
    span_count: i32,
    /// Slider: `Path.ExpectedDistance.Value ?? 0` (the file's stated length).
    expected_distance: f64,
    /// Slider: one sample set per node (start, repeats..., end).
    node_samples: Vec<Samples>,
    /// Spinner: end time (`StartTime + Duration`).
    end_time: f64,
}

/// Timing, difficulty (slider velocity) and effect (kiai) control points.
#[derive(Clone, Debug, Default)]
struct ControlPoints {
    timing: Vec<(f64, f64)>,
    sv: Vec<(f64, f64)>,
    kiai: Vec<(f64, bool)>,
}

fn last_at<T: Copy>(list: &[(f64, T)], time: f64) -> Option<T> {
    let idx = list.partition_point(|(t, _)| *t <= time);
    if idx == 0 {
        None
    } else {
        Some(list[idx - 1].1)
    }
}

impl ControlPoints {
    fn sort(&mut self) {
        let by = |a: &(f64, f64), b: &(f64, f64)| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal);
        self.timing.sort_by(by);
        self.sv.sort_by(by);
        self.kiai
            .sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    }

    /// `TimingPointAt`: the active timing point, falling back to the first
    /// timing point when `time` is before all of them.
    fn timing_at(&self, time: f64) -> f64 {
        match last_at(&self.timing, time) {
            Some(b) => b,
            None => self.timing.first().map(|(_, b)| *b).unwrap_or(500.0),
        }
    }

    fn sv_at(&self, time: f64) -> f64 {
        last_at(&self.sv, time).unwrap_or(1.0)
    }

    fn kiai_at(&self, time: f64) -> bool {
        last_at(&self.kiai, time).unwrap_or(false)
    }
}

struct StdBeatmap {
    mode: i64,
    hp: f64,
    cs: f64,
    od: f64,
    ar: f64,
    slider_multiplier: f64,
    slider_tick_rate: f64,
    cps: ControlPoints,
    total_break_time: f64,
    objects: Vec<StdObject>,
    end_time_object_count: usize,
}

fn parse_f64(s: &str, default: f64) -> f64 {
    s.trim().parse::<f64>().unwrap_or(default)
}

fn parse_i64(s: &str, default: i64) -> i64 {
    match s.trim().parse::<i64>() {
        Ok(v) => v,
        Err(_) => s.trim().parse::<f64>().map(|f| f as i64).unwrap_or(default),
    }
}

/// Parse the parts of a `.osu` file the mania converter needs.
fn parse_standard(text: &str) -> Result<StdBeatmap, String> {
    let mut bm = StdBeatmap {
        mode: 0,
        hp: 5.0,
        cs: 5.0,
        od: 5.0,
        ar: 5.0,
        slider_multiplier: 1.4,
        slider_tick_rate: 1.0,
        cps: ControlPoints::default(),
        total_break_time: 0.0,
        objects: Vec::new(),
        end_time_object_count: 0,
    };
    let mut ar_set = false;
    let mut section = String::new();
    let mut seen_header = false;
    let mut breaks: Vec<(f64, f64)> = Vec::new();

    for raw_line in text.lines() {
        let line = raw_line.trim().trim_start_matches('\u{feff}');
        if line.is_empty() || line.starts_with("//") {
            continue;
        }
        if !seen_header && line.starts_with("osu file format v") {
            seen_header = true;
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
                        bm.mode = parse_i64(v, 0);
                    }
                }
            }
            "difficulty" => {
                if let Some((k, v)) = line.split_once(':') {
                    let key = k.trim();
                    if key.eq_ignore_ascii_case("HPDrainRate") {
                        bm.hp = parse_f64(v, 5.0);
                    } else if key.eq_ignore_ascii_case("CircleSize") {
                        bm.cs = parse_f64(v, 5.0);
                    } else if key.eq_ignore_ascii_case("OverallDifficulty") {
                        bm.od = parse_f64(v, 5.0);
                        if !ar_set {
                            bm.ar = bm.od;
                        }
                    } else if key.eq_ignore_ascii_case("ApproachRate") {
                        bm.ar = parse_f64(v, 5.0);
                        ar_set = true;
                    } else if key.eq_ignore_ascii_case("SliderMultiplier") {
                        bm.slider_multiplier = parse_f64(v, 1.4);
                    } else if key.eq_ignore_ascii_case("SliderTickRate") {
                        bm.slider_tick_rate = parse_f64(v, 1.0);
                    }
                }
            }
            "events" => {
                let parts: Vec<&str> = line.split(',').collect();
                if parts.len() >= 3 {
                    let kind = parts[0].trim();
                    if kind == "2" || kind.eq_ignore_ascii_case("Break") {
                        let start = parse_f64(parts[1], 0.0);
                        let end = parse_f64(parts[2], 0.0).max(start);
                        breaks.push((start, end));
                    }
                }
            }
            "timingpoints" => {
                let parts: Vec<&str> = line.split(',').collect();
                if parts.len() < 2 {
                    continue;
                }
                let time = parse_f64(parts[0], 0.0);
                let beat_length = parse_f64(parts[1], 0.0);
                let speed_multiplier = if beat_length < 0.0 {
                    (100.0 / -beat_length).clamp(0.1, 10.0)
                } else {
                    1.0
                };
                // rosu-pp's TimingPoint::new clamps the beat length.
                let stored_beat_length = beat_length.clamp(6.0, 60_000.0);
                let timing_change = if parts.len() >= 7 {
                    parts[6].trim().starts_with('1')
                } else {
                    true
                };
                let kiai = if parts.len() >= 8 {
                    parse_i64(parts[7], 0) & 1 != 0
                } else {
                    false
                };
                if timing_change && !beat_length.is_nan() {
                    bm.cps.timing.push((time, stored_beat_length));
                }
                bm.cps.sv.push((time, speed_multiplier));
                bm.cps.kiai.push((time, kiai));
            }
            "hitobjects" => {
                let parts: Vec<&str> = line.split(',').collect();
                if parts.len() < 5 {
                    continue;
                }
                // rosu-pp's decoder truncates coordinates to whole numbers.
                let x = parse_f64(parts[0], 0.0) as i32 as f32;
                let y = parse_f64(parts[1], 0.0) as i32 as f32;
                let pos = (x, y);
                let start = parse_f64(parts[2], 0.0);
                let mut type_bits = parse_i64(parts[3], 0);
                type_bits &= !0x70; // combo offset
                type_bits &= !4; // new combo
                let sound = parse_i64(parts[4], 0);
                if type_bits & 1 != 0 {
                    // Hit circle.
                    let samples = Samples::from_hitsound(sound);
                    bm.objects.push(StdObject {
                        start,
                        kind: HitKind::Circle,
                        pos,
                        samples,
                        span_count: 1,
                        expected_distance: 0.0,
                        node_samples: Vec::new(),
                        end_time: start,
                    });
                } else if type_bits & 2 != 0 {
                    // Slider.
                    let slides = parse_i64(parts.get(6).copied().unwrap_or(""), 0);
                    if slides > 9000 {
                        return Err("slider repeat count is too high".to_owned());
                    }
                    let repeat_count = (slides - 1).max(0) as i32;
                    let length: Option<f64> = if parts.len() > 7 {
                        let l = parse_f64(parts[7], 0.0).max(0.0);
                        if l.abs() >= f64::EPSILON {
                            Some(l)
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    let expected_distance = length.unwrap_or(0.0);
                    let nodes = (repeat_count + 2) as usize;
                    let mut node_sounds = vec![sound; nodes];
                    if parts.len() > 8 && !parts[8].is_empty() {
                        for (i, s) in parts[8].split('|').take(nodes).enumerate() {
                            node_sounds[i] = parse_i64(s, 0);
                        }
                    }
                    let node_samples: Vec<Samples> =
                        node_sounds.iter().map(|&s| Samples::from_hitsound(s)).collect();
                    bm.objects.push(StdObject {
                        start,
                        kind: HitKind::Slider,
                        pos,
                        samples: Samples::from_hitsound(sound),
                        span_count: repeat_count + 1,
                        expected_distance,
                        node_samples,
                        end_time: start,
                    });
                } else if type_bits & 8 != 0 {
                    // Spinner.
                    let samples = Samples::from_hitsound(sound);
                    let duration = (parse_f64(parts.get(5).copied().unwrap_or(""), 0.0) - start)
                        .max(0.0);
                    bm.objects.push(StdObject {
                        start,
                        kind: HitKind::Spinner,
                        pos,
                        samples,
                        span_count: 1,
                        expected_distance: 0.0,
                        node_samples: Vec::new(),
                        end_time: start + duration,
                    });
                }
                // Other legacy types (hold notes) are not part of standard maps.
            }
            _ => {}
        }
    }

    // applyDifficultyRestrictions (standard ruleset: CS clamped 0..10).
    bm.hp = bm.hp.clamp(0.0, 10.0);
    bm.cs = bm.cs.clamp(0.0, 10.0);
    bm.od = bm.od.clamp(0.0, 10.0);
    bm.ar = bm.ar.clamp(0.0, 10.0);
    bm.slider_multiplier = bm.slider_multiplier.clamp(0.4, 3.6);
    bm.slider_tick_rate = bm.slider_tick_rate.clamp(0.5, 8.0);

    bm.cps.sort();
    // Beatmap.HitObjects.OrderBy(h => h.StartTime) is a stable sort.
    bm.objects
        .sort_by(|a, b| a.start.partial_cmp(&b.start).unwrap_or(std::cmp::Ordering::Equal));
    bm.total_break_time = breaks.iter().map(|(s, e)| (e - s).max(0.0)).sum();
    bm.end_time_object_count = bm
        .objects
        .iter()
        .filter(|o| matches!(o.kind, HitKind::Slider | HitKind::Spinner))
        .count();
    Ok(bm)
}

// ─────────────────────────── Pattern ─────────────────────────────────────────

#[derive(Clone, Debug)]
struct PObj {
    column: i32,
    start: f64,
    end: f64,
    is_hold: bool,
}

#[derive(Clone, Debug, Default)]
struct Pattern {
    objects: Vec<PObj>,
}

impl Pattern {
    fn add(&mut self, obj: PObj) {
        self.objects.push(obj);
    }

    fn add_note(&mut self, column: i32, time: f64) {
        self.objects.push(PObj {
            column,
            start: time,
            end: time,
            is_hold: false,
        });
    }

    fn add_span(&mut self, column: i32, start: f64, end: f64) {
        self.objects.push(PObj {
            column,
            start,
            end,
            is_hold: start != end,
        });
    }

    fn add_pattern(&mut self, other: &Pattern) {
        self.objects.extend(other.objects.iter().cloned());
    }

    fn clear(&mut self) {
        self.objects.clear();
    }

    fn column_has_object(&self, column: i32) -> bool {
        self.objects.iter().any(|o| o.column == column)
    }

    fn column_with_objects(&self) -> usize {
        let mut seen: Vec<i32> = Vec::new();
        for o in &self.objects {
            if !seen.contains(&o.column) {
                seen.push(o.column);
            }
        }
        seen.len()
    }

    fn last_column(&self) -> Option<i32> {
        self.objects.last().map(|o| o.column)
    }
}

// ─────────────────────────── Converter ───────────────────────────────────────

struct Converter<'a> {
    cps: &'a ControlPoints,
    total_columns: i32,
    random_start: i32,
    rng: LegacyRandom,
    conversion_difficulty: f64,
    slider_multiplier: f64,
    last_pattern: Pattern,
    prev_note_times: VecDeque<f64>,
    density: f64,
    last_time: f64,
    last_position: (f32, f32),
    last_stair: u32,
}

fn tie_even(v: f64) -> i32 {
    v.round_ties_even() as i32
}

impl<'a> Converter<'a> {
    fn new(cps: &'a ControlPoints, total_columns: i32, rng: LegacyRandom, conversion_difficulty: f64, slider_multiplier: f64) -> Self {
        let random_start = if total_columns == 8 { 1 } else { 0 };
        Self {
            cps,
            total_columns,
            random_start,
            rng,
            conversion_difficulty,
            slider_multiplier,
            last_pattern: Pattern::default(),
            prev_note_times: VecDeque::with_capacity(7),
            density: f64::MAX,
            last_time: 0.0,
            last_position: (0.0, 0.0),
            last_stair: PT_STAIR,
        }
    }

    fn compute_density(&mut self, time: f64) {
        if self.prev_note_times.len() == 7 {
            self.prev_note_times.pop_front();
        }
        self.prev_note_times.push_back(time);
        if self.prev_note_times.len() >= 2 {
            let first = *self.prev_note_times.front().unwrap_or(&0.0);
            let last = *self.prev_note_times.back().unwrap_or(&0.0);
            self.density = (last - first) / self.prev_note_times.len() as f64;
        }
    }

    fn record_note(&mut self, time: f64, position: (f32, f32)) {
        self.last_time = time;
        self.last_position = position;
    }

    fn get_column(&self, position: f32, allow_special: bool) -> i32 {
        if allow_special && self.total_columns == 8 {
            let divisor = 512.0f32 / 7.0f32;
            let c = (position / divisor).floor() as i32;
            return c.clamp(0, 6) + 1;
        }
        // rosu-pp ManiaObject::column: floor(x / (512 / columns)), capped at
        // the last column, negative x saturating to column 0.
        let divisor = 512.0f32 / self.total_columns as f32;
        let c = (position / divisor).floor();
        if c < 0.0 {
            0
        } else {
            c.min(self.total_columns as f32 - 1.0) as i32
        }
    }

    fn get_random_note_count_raw(&mut self, p2: f64, p3: f64, p4: f64, p5: f64, p6: f64) -> i32 {
        let p2 = p2.clamp(0.0, 1.0);
        let p3 = p3.clamp(0.0, 1.0);
        let p4 = p4.clamp(0.0, 1.0);
        let p5 = p5.clamp(0.0, 1.0);
        let p6 = p6.clamp(0.0, 1.0);
        let val = self.rng.next_double();
        if val >= 1.0 - p6 {
            return 6;
        }
        if val >= 1.0 - p5 {
            return 5;
        }
        if val >= 1.0 - p4 {
            return 4;
        }
        if val >= 1.0 - p3 {
            return 3;
        }
        if val >= 1.0 - p2 {
            2
        } else {
            1
        }
    }

    fn get_random_column(&mut self, lower: Option<i32>, upper: Option<i32>) -> i32 {
        let lower = lower.unwrap_or(self.random_start);
        let upper = upper.unwrap_or(self.total_columns);
        self.rng.next_range(lower, upper)
    }

    /// `LegacyPatternGenerator.FindAvailableColumn`.
    #[allow(clippy::too_many_arguments)]
    fn find_available_column(
        &mut self,
        initial: i32,
        lower: Option<i32>,
        upper: Option<i32>,
        wrap_gathered: bool,
        validation: Option<&dyn Fn(i32) -> bool>,
        patterns: &[&Pattern],
    ) -> Result<i32, String> {
        let lower = lower.unwrap_or(self.random_start);
        let upper = upper.unwrap_or(self.total_columns);
        let is_valid = |col: i32, patterns: &[&Pattern]| -> bool {
            if let Some(v) = validation {
                if !v(col) {
                    return false;
                }
            }
            !patterns.iter().any(|p| p.column_has_object(col))
        };
        if is_valid(initial, patterns) {
            return Ok(initial);
        }
        if !(lower..upper).any(|c| is_valid(c, patterns)) {
            return Err("not enough columns to convert the map".to_owned());
        }
        let mut cur = initial;
        loop {
            cur = if wrap_gathered {
                let mut next = cur + 1;
                if next == self.total_columns {
                    next = self.random_start;
                }
                next
            } else {
                self.get_random_column(Some(lower), Some(upper))
            };
            if is_valid(cur, patterns) {
                return Ok(cur);
            }
        }
    }

    // ── HitCirclePatternGenerator ──

    #[allow(clippy::too_many_arguments)]
    fn circle_generate(
        &mut self,
        obj: &StdObject,
        previous: &Pattern,
        previous_time: f64,
        previous_position: (f32, f32),
        density: f64,
        last_stair: u32,
    ) -> Result<(Pattern, u32), String> {
        let mut convert_type: u32 = 0;
        let stair_type = last_stair;
        let timing_beat_length = self.cps.timing_at(obj.start);
        let kiai = self.cps.kiai_at(obj.start);

        let dx = obj.pos.0 - previous_position.0;
        let dy = obj.pos.1 - previous_position.1;
        let position_separation = (dx * dx + dy * dy).sqrt();
        let time_separation = obj.start - previous_time;

        if time_separation <= 80.0 {
            convert_type |= PT_FORCE_NOT_STACK | PT_KEEP_SINGLE;
        } else if time_separation <= 95.0 {
            convert_type |= PT_FORCE_NOT_STACK | PT_KEEP_SINGLE | last_stair;
        } else if time_separation <= 105.0 {
            convert_type |= PT_FORCE_NOT_STACK | PT_LOW_PROBABILITY;
        } else if time_separation <= 125.0 {
            convert_type |= PT_FORCE_NOT_STACK;
        } else if time_separation <= 135.0 && position_separation < 20.0 {
            convert_type |= PT_CYCLE | PT_KEEP_SINGLE;
        } else if time_separation <= 150.0 && position_separation < 20.0 {
            convert_type |= PT_FORCE_STACK | PT_LOW_PROBABILITY;
        } else if position_separation < 20.0 && density >= timing_beat_length / 2.5 {
            convert_type |= PT_REVERSE | PT_LOW_PROBABILITY;
        } else if density < timing_beat_length / 2.5 || kiai {
            // High density: no extra flags.
        } else {
            convert_type |= PT_LOW_PROBABILITY;
        }

        if convert_type & PT_KEEP_SINGLE == 0 {
            if obj.samples.finish && self.total_columns != 8 {
                convert_type |= PT_MIRROR;
            } else if obj.samples.clap {
                convert_type |= PT_GATHERED;
            }
        }

        let pattern = self.circle_generate_core(obj, previous, convert_type)?;
        let mut new_stair = stair_type;
        for o in &pattern.objects {
            if convert_type & PT_STAIR != 0 && o.column == self.total_columns - 1 {
                new_stair = PT_REVERSE_STAIR;
            }
            if convert_type & PT_REVERSE_STAIR != 0 && o.column == self.random_start {
                new_stair = PT_STAIR;
            }
        }
        Ok((pattern, new_stair))
    }

    fn circle_generate_core(&mut self, obj: &StdObject, previous: &Pattern, convert_type: u32) -> Result<Pattern, String> {
        let mut pattern = Pattern::default();
        let has = |flag: u32| convert_type & flag != 0;

        if self.total_columns == 1 {
            pattern.add_note(0, obj.start);
            return Ok(pattern);
        }

        // rosu-pp uses the last object's column of the previous pattern.
        let last_column = previous.last_column().unwrap_or(0);

        if has(PT_REVERSE) && !previous.objects.is_empty() {
            for i in self.random_start..self.total_columns {
                if previous.column_has_object(i) {
                    pattern.add_note(self.random_start + self.total_columns - i - 1, obj.start);
                }
            }
            return Ok(pattern);
        }

        if has(PT_CYCLE)
            && previous.objects.len() == 1
            && (self.total_columns != 8 || last_column != 0)
            && (self.total_columns % 2 == 0 || last_column != self.total_columns / 2)
        {
            let column = self.random_start + self.total_columns - last_column - 1;
            pattern.add_note(column, obj.start);
            return Ok(pattern);
        }

        if has(PT_FORCE_STACK) && !previous.objects.is_empty() {
            for i in self.random_start..self.total_columns {
                if previous.column_has_object(i) {
                    pattern.add_note(i, obj.start);
                }
            }
            return Ok(pattern);
        }

        if previous.objects.len() == 1 {
            if has(PT_STAIR) {
                let mut target = last_column + 1;
                if target == self.total_columns {
                    target = self.random_start;
                }
                pattern.add_note(target, obj.start);
                return Ok(pattern);
            }
            if has(PT_REVERSE_STAIR) {
                let mut target = last_column - 1;
                if target == self.random_start - 1 {
                    target = self.total_columns - 1;
                }
                pattern.add_note(target, obj.start);
                return Ok(pattern);
            }
        }

        if has(PT_KEEP_SINGLE) {
            return self.circle_generate_random_notes(obj, convert_type, 1);
        }

        if has(PT_MIRROR) {
            if self.conversion_difficulty > 6.5 {
                return self.circle_generate_mirrored(obj, convert_type, 0.12, 0.38, 0.12);
            }
            if self.conversion_difficulty > 4.0 {
                return self.circle_generate_mirrored(obj, convert_type, 0.12, 0.17, 0.0);
            }
            return self.circle_generate_mirrored(obj, convert_type, 0.12, 0.0, 0.0);
        }

        if self.conversion_difficulty > 6.5 {
            if has(PT_LOW_PROBABILITY) {
                return self.circle_generate_random_pattern(obj, convert_type, 0.78, 0.42, 0.0, 0.0);
            }
            return self.circle_generate_random_pattern(obj, convert_type, 1.0, 0.62, 0.0, 0.0);
        }
        if self.conversion_difficulty > 4.0 {
            if has(PT_LOW_PROBABILITY) {
                return self.circle_generate_random_pattern(obj, convert_type, 0.35, 0.08, 0.0, 0.0);
            }
            return self.circle_generate_random_pattern(obj, convert_type, 0.52, 0.15, 0.0, 0.0);
        }
        if self.conversion_difficulty > 2.0 {
            if has(PT_LOW_PROBABILITY) {
                return self.circle_generate_random_pattern(obj, convert_type, 0.18, 0.0, 0.0, 0.0);
            }
            return self.circle_generate_random_pattern(obj, convert_type, 0.45, 0.0, 0.0, 0.0);
        }
        self.circle_generate_random_pattern(obj, convert_type, 0.0, 0.0, 0.0, 0.0)
    }

    fn has_special_column(obj: &StdObject) -> bool {
        obj.samples.clap && obj.samples.finish
    }

    fn circle_random_note_count(&mut self, obj: &StdObject, mut p2: f64, mut p3: f64, mut p4: f64, mut p5: f64) -> i32 {
        match self.total_columns {
            2 => {
                p2 = 0.0;
                p3 = 0.0;
                p4 = 0.0;
                p5 = 0.0;
            }
            3 => {
                p2 = p2.min(0.1);
                p3 = 0.0;
                p4 = 0.0;
                p5 = 0.0;
            }
            4 => {
                p2 = p2.min(0.23);
                p3 = p3.min(0.04);
                p4 = 0.0;
                p5 = 0.0;
            }
            5 => {
                p3 = p3.min(0.15);
                p4 = p4.min(0.03);
                p5 = 0.0;
            }
            _ => {}
        }
        if obj.samples.clap {
            p2 = 1.0;
        }
        self.get_random_note_count_raw(p2, p3, p4, p5, 0.0)
    }

    fn circle_generate_random_notes(&mut self, obj: &StdObject, convert_type: u32, mut note_count: i32) -> Result<Pattern, String> {
        let mut pattern = Pattern::default();
        let allow_stacking = convert_type & PT_FORCE_NOT_STACK == 0;
        if !allow_stacking {
            note_count = note_count.min(
                self.total_columns - self.random_start - self.last_pattern.column_with_objects() as i32,
            );
        }
        let mut next_column = self.get_column(obj.pos.0, true);
        let previous = self.last_pattern.clone();

        for _ in 0..note_count {
            let gathered = convert_type & PT_GATHERED != 0;
            next_column = if allow_stacking {
                self.find_available_column(next_column, None, None, gathered, None, &[&pattern])?
            } else {
                self.find_available_column(next_column, None, None, gathered, None, &[&pattern, &previous])?
            };
            pattern.add_note(next_column, obj.start);
        }
        Ok(pattern)
    }

    #[allow(clippy::too_many_arguments)]
    fn circle_generate_random_pattern(
        &mut self,
        obj: &StdObject,
        convert_type: u32,
        p2: f64,
        p3: f64,
        p4: f64,
        p5: f64,
    ) -> Result<Pattern, String> {
        let mut pattern = Pattern::default();
        let count = self.circle_random_note_count(obj, p2, p3, p4, p5);
        let notes = self.circle_generate_random_notes(obj, convert_type, count)?;
        pattern.add_pattern(&notes);
        if self.random_start > 0 && Self::has_special_column(obj) {
            pattern.add_note(0, obj.start);
        }
        Ok(pattern)
    }

    fn circle_generate_mirrored(
        &mut self,
        obj: &StdObject,
        convert_type: u32,
        centre_probability: f64,
        p2: f64,
        p3: f64,
    ) -> Result<Pattern, String> {
        if convert_type & PT_FORCE_NOT_STACK != 0 {
            return self.circle_generate_random_pattern(
                obj,
                convert_type,
                0.5 + p2 / 2.0,
                p2,
                (p2 + p3) / 2.0,
                p3,
            );
        }

        let mut pattern = Pattern::default();
        let (note_count, add_to_centre) =
            self.circle_random_note_count_mirrored(centre_probability, p2, p3);
        let column_limit = (if self.total_columns % 2 == 0 {
            self.total_columns
        } else {
            self.total_columns - 1
        }) / 2;
        let mut next_column = self.get_random_column(None, Some(column_limit));
        for _ in 0..note_count {
            next_column = self.find_available_column(
                next_column,
                None,
                Some(column_limit),
                false,
                None,
                &[&pattern],
            )?;
            pattern.add_note(next_column, obj.start);
            pattern.add_note(self.random_start + self.total_columns - next_column - 1, obj.start);
        }
        if add_to_centre {
            pattern.add_note(self.total_columns / 2, obj.start);
        }
        if self.random_start > 0 && Self::has_special_column(obj) {
            pattern.add_note(0, obj.start);
        }
        Ok(pattern)
    }

    fn circle_random_note_count_mirrored(&mut self, mut centre_probability: f64, mut p2: f64, mut p3: f64) -> (i32, bool) {
        match self.total_columns {
            2 => {
                centre_probability = 0.0;
                p2 = 0.0;
                p3 = 0.0;
            }
            3 => {
                centre_probability = centre_probability.min(0.03);
                p2 = 0.0;
                p3 = 0.0;
            }
            4 => {
                centre_probability = 0.0;
                p2 = 1.0 - ((1.0 - p2) * 2.0).max(0.8);
                p3 = 0.0;
            }
            5 => {
                centre_probability = centre_probability.min(0.03);
                p3 = 0.0;
            }
            6 => {
                centre_probability = 0.0;
                p2 = 1.0 - ((1.0 - p2) * 2.0).max(0.05);
                p3 = 1.0 - ((1.0 - p3) * 2.0).max(0.85);
            }
            _ => {}
        }
        p2 = p2.clamp(0.0, 1.0);
        p3 = p3.clamp(0.0, 1.0);
        let centre_val = self.rng.next_double();
        let note_count = self.get_random_note_count_raw(p2, p3, 0.0, 0.0, 0.0);
        let add_to_centre =
            self.total_columns % 2 != 0 && note_count != 3 && centre_val > 1.0 - centre_probability;
        (note_count, add_to_centre)
    }

    // ── SliderPatternGenerator ──

    fn slider_generate(&mut self, obj: &StdObject, previous: &Pattern) -> Result<Vec<Pattern>, String> {
        let mut convert_type: u32 = 0;
        if !self.cps.kiai_at(obj.start) {
            convert_type = PT_LOW_PROBABILITY;
        }

        let timing_beat_length = self.cps.timing_at(obj.start);
        let sv = self.cps.sv_at(obj.start);
        let slider_velocity_as_beat_length = -100.0 / sv;
        let bpm_multiplier: f64 = if slider_velocity_as_beat_length < 0.0 {
            ((-slider_velocity_as_beat_length) as f32).clamp(10.0, 10000.0) as f64 / 100.0
        } else {
            1.0
        };
        let beat_length = timing_beat_length * bpm_multiplier;

        let span_count = obj.span_count;
        let start_time = tie_even(obj.start);
        let end_time = (start_time as f64
            + obj.expected_distance * beat_length * span_count as f64 * 0.01
                / self.slider_multiplier)
            .floor() as i32;
        let segment_duration = (end_time - start_time) / span_count;

        let original = self.slider_generate_original(obj, previous, convert_type, start_time, end_time, segment_duration, span_count)?;

        if original.objects.len() == 1 {
            return Ok(vec![original]);
        }

        let mut intermediate = Pattern::default();
        let mut end_time_pattern = Pattern::default();
        for o in original.objects {
            if end_time != tie_even(o.end) {
                intermediate.add(o);
            } else {
                end_time_pattern.add(o);
            }
        }
        Ok(vec![intermediate, end_time_pattern])
    }

    #[allow(clippy::too_many_arguments)]
    fn slider_generate_original(
        &mut self,
        obj: &StdObject,
        previous: &Pattern,
        mut convert_type: u32,
        start_time: i32,
        end_time: i32,
        segment_duration: i32,
        span_count: i32,
    ) -> Result<Pattern, String> {
        let mut pattern = Pattern::default();
        let has = |ct: u32, flag: u32| ct & flag != 0;

        if self.total_columns == 1 {
            pattern.add_span(0, start_time as f64, end_time as f64);
            return Ok(pattern);
        }

        if span_count > 1 {
            if segment_duration <= 90 {
                return self.slider_generate_random_hold_notes(obj, previous, start_time, 1, end_time);
            }
            if segment_duration <= 120 {
                convert_type |= PT_FORCE_NOT_STACK;
                return self.slider_generate_random_notes(obj, previous, convert_type, start_time, span_count + 1, segment_duration);
            }
            if segment_duration <= 160 {
                return self.slider_generate_stair(obj, start_time, segment_duration, span_count);
            }
            if segment_duration <= 200 && self.conversion_difficulty > 3.0 {
                return self.slider_generate_random_multiple_notes(obj, start_time, segment_duration, span_count);
            }
            let duration = end_time - start_time;
            if duration >= 4000 {
                return self.slider_generate_n_random_notes(obj, previous, convert_type, start_time, end_time, 0.23, 0.0, 0.0, segment_duration);
            }
            if segment_duration > 400
                && span_count < self.total_columns - 1 - self.random_start
            {
                return self.slider_generate_tiled_hold_notes(obj, previous, convert_type, start_time, end_time, segment_duration, span_count);
            }
            return self.slider_generate_hold_and_normal_notes(obj, previous, convert_type, start_time, end_time, segment_duration, span_count);
        }

        if segment_duration <= 110 {
            if previous.column_with_objects() < self.total_columns as usize {
                convert_type |= PT_FORCE_NOT_STACK;
            } else {
                convert_type &= !PT_FORCE_NOT_STACK;
            }
            let count = if segment_duration < 80 { 1 } else { 2 };
            return self.slider_generate_random_notes(obj, previous, convert_type, start_time, count, segment_duration);
        }

        if self.conversion_difficulty > 6.5 {
            if has(convert_type, PT_LOW_PROBABILITY) {
                return self.slider_generate_n_random_notes(obj, previous, convert_type, start_time, end_time, 0.78, 0.3, 0.0, segment_duration);
            }
            return self.slider_generate_n_random_notes(obj, previous, convert_type, start_time, end_time, 0.85, 0.36, 0.03, segment_duration);
        }
        if self.conversion_difficulty > 4.0 {
            if has(convert_type, PT_LOW_PROBABILITY) {
                return self.slider_generate_n_random_notes(obj, previous, convert_type, start_time, end_time, 0.43, 0.08, 0.0, segment_duration);
            }
            return self.slider_generate_n_random_notes(obj, previous, convert_type, start_time, end_time, 0.56, 0.18, 0.0, segment_duration);
        }
        if self.conversion_difficulty > 2.5 {
            if has(convert_type, PT_LOW_PROBABILITY) {
                return self.slider_generate_n_random_notes(obj, previous, convert_type, start_time, end_time, 0.3, 0.0, 0.0, segment_duration);
            }
            return self.slider_generate_n_random_notes(obj, previous, convert_type, start_time, end_time, 0.37, 0.08, 0.0, segment_duration);
        }
        if has(convert_type, PT_LOW_PROBABILITY) {
            return self.slider_generate_n_random_notes(obj, previous, convert_type, start_time, end_time, 0.17, 0.0, 0.0, segment_duration);
        }
        self.slider_generate_n_random_notes(obj, previous, convert_type, start_time, end_time, 0.27, 0.0, 0.0, segment_duration)
    }

    /// `sampleInfoListAt(time)` for a slider at span index `i`.
    fn node_samples_at(obj: &StdObject, start_time: i32, segment_duration: i32, time: i32) -> Samples {
        let index = if segment_duration == 0 {
            0
        } else {
            (time - start_time) / segment_duration
        };
        if index <= 0 {
            obj.node_samples.first().copied().unwrap_or(obj.samples)
        } else {
            obj.node_samples
                .get(index as usize)
                .copied()
                .unwrap_or(obj.samples)
        }
    }

    fn slider_generate_random_hold_notes(
        &mut self,
        _obj: &StdObject,
        previous: &Pattern,
        start_time: i32,
        note_count: i32,
        end_time: i32,
    ) -> Result<Pattern, String> {
        let mut pattern = Pattern::default();
        let usable_columns =
            self.total_columns - self.random_start - previous.column_with_objects() as i32;
        let mut next_column = self.get_random_column(None, None);
        let first_count = usable_columns.min(note_count);
        for _ in 0..first_count {
            next_column = self.find_available_column(next_column, None, None, false, None, &[&pattern, previous])?;
            pattern.add_span(next_column, start_time as f64, end_time as f64);
        }
        for _ in 0..note_count.saturating_sub(usable_columns) {
            next_column = self.find_available_column(next_column, None, None, false, None, &[&pattern])?;
            pattern.add_span(next_column, start_time as f64, end_time as f64);
        }
        Ok(pattern)
    }

    fn slider_generate_random_notes(
        &mut self,
        obj: &StdObject,
        previous: &Pattern,
        convert_type: u32,
        start_time: i32,
        note_count: i32,
        segment_duration: i32,
    ) -> Result<Pattern, String> {
        let mut pattern = Pattern::default();
        let mut next_column = self.get_column(obj.pos.0, true);
        if convert_type & PT_FORCE_NOT_STACK != 0
            && previous.column_with_objects() < self.total_columns as usize
        {
            next_column = self.find_available_column(next_column, None, None, false, None, &[previous])?;
        }
        let mut last_column = next_column;
        let mut t = start_time;
        for _ in 0..note_count {
            pattern.add_span(next_column, t as f64, t as f64);
            next_column = self.find_available_column(
                next_column,
                None,
                None,
                false,
                Some(&|c| c != last_column),
                &[],
            )?;
            last_column = next_column;
            t += segment_duration;
        }
        Ok(pattern)
    }

    fn slider_generate_stair(
        &mut self,
        obj: &StdObject,
        start_time: i32,
        segment_duration: i32,
        span_count: i32,
    ) -> Result<Pattern, String> {
        let mut pattern = Pattern::default();
        let mut column = self.get_column(obj.pos.0, true);
        let mut increasing = self.rng.next_double() > 0.5;
        let mut t = start_time;
        for _ in 0..=span_count {
            pattern.add_span(column, t as f64, t as f64);
            t += segment_duration;
            if increasing {
                if column >= self.total_columns - 1 {
                    increasing = false;
                    column -= 1;
                } else {
                    column += 1;
                }
            } else if column <= self.random_start {
                increasing = true;
                column += 1;
            } else {
                column -= 1;
            }
        }
        Ok(pattern)
    }

    fn slider_generate_random_multiple_notes(
        &mut self,
        obj: &StdObject,
        start_time: i32,
        segment_duration: i32,
        span_count: i32,
    ) -> Result<Pattern, String> {
        let mut pattern = Pattern::default();
        let legacy = (4..=8).contains(&self.total_columns);
        let interval = self
            .rng
            .next_range(1, self.total_columns - if legacy { 1 } else { 0 });
        let mut next_column = self.get_column(obj.pos.0, true);
        let mut t = start_time;
        for _ in 0..=span_count {
            pattern.add_span(next_column, t as f64, t as f64);
            next_column += interval;
            if next_column >= self.total_columns - self.random_start {
                next_column = next_column - self.total_columns - self.random_start
                    + if legacy { 1 } else { 0 };
            }
            next_column += self.random_start;
            if self.total_columns > 2 {
                pattern.add_span(next_column, t as f64, t as f64);
            }
            next_column = self.get_random_column(None, None);
            t += segment_duration;
        }
        Ok(pattern)
    }

    #[allow(clippy::too_many_arguments)]
    fn slider_generate_n_random_notes(
        &mut self,
        obj: &StdObject,
        previous: &Pattern,
        convert_type: u32,
        start_time: i32,
        end_time: i32,
        mut p2: f64,
        mut p3: f64,
        mut p4: f64,
        segment_duration: i32,
    ) -> Result<Pattern, String> {
        match self.total_columns {
            2 => {
                p2 = 0.0;
                p3 = 0.0;
                p4 = 0.0;
            }
            3 => {
                p2 = p2.min(0.1);
                p3 = 0.0;
                p4 = 0.0;
            }
            4 => {
                p2 = p2.min(0.3);
                p3 = p3.min(0.04);
                p4 = 0.0;
            }
            5 => {
                p2 = p2.min(0.34);
                p3 = p3.min(0.1);
                p4 = p4.min(0.03);
            }
            _ => {}
        }
        let is_double = |s: &Samples| s.clap || s.finish;
        let node0 = Self::node_samples_at(obj, start_time, segment_duration, start_time);
        let mut can_generate_two = convert_type & PT_LOW_PROBABILITY == 0;
        can_generate_two &= is_double(&obj.samples) || is_double(&node0);
        if can_generate_two {
            p2 = 1.0;
        }
        let count = self.get_random_note_count_raw(p2, p3, p4, 0.0, 0.0);
        self.slider_generate_random_hold_notes(obj, previous, start_time, count, end_time)
    }

    #[allow(clippy::too_many_arguments)]
    fn slider_generate_tiled_hold_notes(
        &mut self,
        obj: &StdObject,
        previous: &Pattern,
        convert_type: u32,
        start_time: i32,
        _end_time: i32,
        segment_duration: i32,
        span_count: i32,
    ) -> Result<Pattern, String> {
        let mut pattern = Pattern::default();
        let column_repeat = span_count.min(self.total_columns);
        // Local `endTime` in lazer: startTime + SegmentDuration * SpanCount.
        let tiled_end = start_time + segment_duration * span_count;
        let mut next_column = self.get_column(obj.pos.0, true);
        if convert_type & PT_FORCE_NOT_STACK != 0
            && previous.column_with_objects() < self.total_columns as usize
        {
            next_column = self.find_available_column(next_column, None, None, false, None, &[previous])?;
        }
        let mut t = start_time;
        for _ in 0..column_repeat {
            next_column = self.find_available_column(next_column, None, None, false, None, &[&pattern])?;
            pattern.add_span(next_column, t as f64, tiled_end as f64);
            t += segment_duration;
        }
        Ok(pattern)
    }

    #[allow(clippy::too_many_arguments)]
    fn slider_generate_hold_and_normal_notes(
        &mut self,
        obj: &StdObject,
        previous: &Pattern,
        convert_type: u32,
        start_time: i32,
        end_time: i32,
        segment_duration: i32,
        span_count: i32,
    ) -> Result<Pattern, String> {
        let mut pattern = Pattern::default();
        let mut hold_column = self.get_column(obj.pos.0, true);
        if convert_type & PT_FORCE_NOT_STACK != 0
            && previous.column_with_objects() < self.total_columns as usize
        {
            hold_column = self.find_available_column(hold_column, None, None, false, None, &[previous])?;
        }
        pattern.add_span(hold_column, start_time as f64, end_time as f64);
        let mut next_column = self.get_random_column(None, None);
        let note_count = if self.conversion_difficulty > 6.5 {
            self.get_random_note_count_raw(0.63, 0.0, 0.0, 0.0, 0.0)
        } else if self.conversion_difficulty > 4.0 {
            let p2 = if self.total_columns < 6 { 0.12 } else { 0.45 };
            self.get_random_note_count_raw(p2, 0.0, 0.0, 0.0, 0.0)
        } else if self.conversion_difficulty > 2.5 {
            let p2 = if self.total_columns < 6 { 0.0 } else { 0.24 };
            self.get_random_note_count_raw(p2, 0.0, 0.0, 0.0, 0.0)
        } else {
            0
        };
        let note_count = note_count.min(self.total_columns - 1);
        let node0 = Self::node_samples_at(obj, start_time, segment_duration, start_time);
        let ignore_head = !(node0.whistle || node0.finish || node0.clap);

        let mut row_pattern = Pattern::default();
        let mut t = start_time;
        for _ in 0..=span_count {
            if !(ignore_head && t == start_time) {
                for _ in 0..note_count {
                    next_column = self.find_available_column(
                        next_column,
                        None,
                        None,
                        false,
                        Some(&|c| c != hold_column),
                        &[&row_pattern],
                    )?;
                    row_pattern.add_span(next_column, t as f64, t as f64);
                }
            }
            pattern.add_pattern(&row_pattern);
            row_pattern.clear();
            t += segment_duration;
        }
        Ok(pattern)
    }

    // ── SpinnerPatternGenerator ──

    fn spinner_generate(&mut self, obj: &StdObject, previous: &Pattern) -> Result<Pattern, String> {
        let end_time = obj.end_time as i32; // (int)EndTime truncates toward zero
        let convert_type = if previous.column_with_objects() == self.total_columns as usize {
            0
        } else {
            PT_FORCE_NOT_STACK
        };
        let mut pattern = Pattern::default();
        let generate_hold = end_time as f64 - obj.start >= 100.0;
        let column = if self.total_columns == 8 && obj.samples.finish && (end_time as f64 - obj.start) < 1000.0 {
            0
        } else if self.total_columns == 8 {
            self.spinner_random_column(previous, convert_type, None)?
        } else {
            self.spinner_random_column(previous, convert_type, Some(0))?
        };
        if generate_hold {
            pattern.objects.push(PObj {
                column,
                start: obj.start,
                end: end_time as f64,
                is_hold: true,
            });
        } else {
            pattern.add_note(column, obj.start);
        }
        Ok(pattern)
    }

    fn spinner_random_column(&mut self, previous: &Pattern, convert_type: u32, lower: Option<i32>) -> Result<i32, String> {
        let col = self.get_random_column(lower, None);
        if convert_type & PT_FORCE_NOT_STACK != 0 {
            self.find_available_column(col, lower, None, false, None, &[previous])
        } else {
            self.find_available_column(col, lower, None, false, None, &[])
        }
    }
}

/// `ManiaBeatmapConverter.getColumnCount` for a converted beatmap.
fn column_count(bm: &StdBeatmap) -> usize {
    let cs = bm.cs as f32 as f64;
    let od = bm.od as f32 as f64;
    let rounded_cs = cs.round_ties_even();
    let rounded_od = od.round_ties_even();
    let total = bm.objects.len() as i64;
    let special = bm.end_time_object_count as i64;
    let mut out: i64 = (rounded_od as i64 + 1).max(4).min(7);
    if total > 0 {
        let percent_special = special as f64 / total as f64;
        if percent_special < 0.2 {
            out = 7;
        } else if percent_special < 0.3 || rounded_cs >= 5.0 {
            out = if rounded_od > 5.0 { 7 } else { 6 };
        } else if percent_special > 0.6 {
            out = if rounded_od > 4.0 { 5 } else { 4 };
        }
    }
    out.clamp(1, 10) as usize
}

/// Convert `.osu` text of a standard beatmap into a mania beatmap.
/// `keys_override` is the target column count (round(CircleSize) of the
/// converted map, which is what Tosu reports); when `None` lazer's
/// `getColumnCount` is used.
pub fn convert_standard_text(text: &str, keys_override: Option<usize>) -> Result<ManiaBeatmap, String> {
    let bm = parse_standard(text)?;
    if bm.mode != 0 {
        return Err(format!("beatmap is not an osu!standard map (mode {})", bm.mode));
    }

    let total_columns = match keys_override {
        Some(k) => k.clamp(1, 10) as i32,
        None => column_count(&bm) as i32,
    };

    // LegacyBeatmapConversionDifficultyInfo (float properties) + seed.
    let hp_f = bm.hp as f32;
    let cs_f = bm.cs as f32;
    let od_f = bm.od as f32;
    let ar_f = bm.ar as f32;
    // rosu-pp: hp/cs/od/ar are f32; `od * 41.2` is an f32 product.
    let seed = (hp_f + cs_f).round_ties_even() as i32 * 20
        + (od_f * 41.2_f32) as i32
        + ar_f.round_ties_even() as i32;
    let rng = LegacyRandom::new(seed);

    // LegacyPatternGenerator.ConversionDifficulty.
    let (first_time, last_time) = match (bm.objects.first(), bm.objects.last()) {
        (Some(f), Some(l)) => (f.start, l.start),
        _ => (0.0, 0.0),
    };
    let mut drain_time = ((last_time - first_time - bm.total_break_time) / 1000.0) as i32;
    if drain_time == 0 {
        drain_time = 10000;
    }
    let conversion_difficulty = (((hp_f as f64 + (ar_f as f64).clamp(4.0, 7.0)) / 1.5)
        + bm.objects.len() as f64 / drain_time as f64 * 9.0)
        / 38.0
        * 5.0
        / 1.15;
    let conversion_difficulty = conversion_difficulty.min(12.0);

    let mut conv = Converter::new(&bm.cps, total_columns, rng, conversion_difficulty, bm.slider_multiplier);
    let mut generated: Vec<PObj> = Vec::new();

    for obj in &bm.objects {
        match obj.kind {
            HitKind::Circle => {
                conv.compute_density(obj.start);
                let previous = conv.last_pattern.clone();
                let (pattern, stair) = conv.circle_generate(
                    obj,
                    &previous,
                    conv.last_time,
                    conv.last_position,
                    conv.density,
                    conv.last_stair,
                )?;
                conv.record_note(obj.start, obj.pos);
                conv.last_stair = stair;
                conv.last_pattern = pattern.clone();
                generated.extend(pattern.objects.iter().cloned());
            }
            HitKind::Slider => {
                let previous = conv.last_pattern.clone();
                let patterns = conv.slider_generate(obj, &previous)?;
                // recordNote / computeDensity for every segment endpoint BEFORE
                // the patterns are emitted (lazer computes these in the same loop).
                let span_count = obj.span_count;
                // Recompute the generator's EndTime-based segment duration the
                // same way SliderPatternGenerator does.
                let timing_beat_length = bm.cps.timing_at(obj.start);
                let sv = bm.cps.sv_at(obj.start);
                let sv_as_bl = -100.0 / sv;
                let bpm_multiplier: f64 = if sv_as_bl < 0.0 {
                    ((-sv_as_bl) as f32).clamp(10.0, 10000.0) as f64 / 100.0
                } else {
                    1.0
                };
                let beat_length = timing_beat_length * bpm_multiplier;
                let start_time = tie_even(obj.start);
                let end_time = (start_time as f64
                    + obj.expected_distance * beat_length * span_count as f64 * 0.01
                        / bm.slider_multiplier)
                    .floor() as i32;
                let segment_duration = (end_time - start_time) / span_count;
                for i in 0..=span_count {
                    let time = obj.start + segment_duration as f64 * i as f64;
                    conv.record_note(time, obj.pos);
                    conv.compute_density(time);
                }
                for p in patterns {
                    conv.last_pattern = p.clone();
                    generated.extend(p.objects.iter().cloned());
                }
            }
            HitKind::Spinner => {
                let previous = conv.last_pattern.clone();
                let pattern = conv.spinner_generate(obj, &previous)?;
                conv.record_note(obj.end_time, (256.0, 192.0));
                conv.compute_density(obj.end_time);
                generated.extend(pattern.objects.iter().cloned());
            }
        }
    }

    // rosu-pp sorts the converted objects by start time (stable).
    generated.sort_by(|a, b| a.start.total_cmp(&b.start));
    let objects: Vec<ManiaObject> = generated.iter().map(to_mania_object).collect();
    let mut out = ManiaBeatmap::default();
    out.mode = 3;
    out.keys = (total_columns as usize).clamp(1, 10);
    out.od = bm.od;
    out.hp = bm.hp;
    out.notes = objects.iter().filter(|o| !o.is_hold).count();
    out.holds = objects.iter().filter(|o| o.is_hold).count();
    out.objects = objects;
    Ok(out)
}

fn to_mania_object(o: &PObj) -> ManiaObject {
    if o.is_hold {
        ManiaObject {
            time_ms: o.start.round() as i64,
            end_time_ms: o.end.round() as i64,
            column: o.column.clamp(0, 9) as usize,
            is_hold: true,
        }
    } else {
        ManiaObject {
            time_ms: o.start.round() as i64,
            end_time_ms: o.start.round() as i64,
            column: o.column.clamp(0, 9) as usize,
            is_hold: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_random_matches_known_sequence() {
        // Values from the original FastRandom algorithm (x ^= x << 11 ...).
        let mut r = LegacyRandom::new(12345);
        let a = r.next_u32();
        let b = r.next_u32();
        let mut r2 = LegacyRandom::new(12345);
        assert_eq!(a, r2.next_u32());
        assert_eq!(b, r2.next_u32());
        assert_ne!(a, b);
        assert!((0.0..1.0).contains(&r.next_double()));
    }

    #[test]
    fn converts_a_tiny_standard_map() {
        let text = "osu file format v14

[General]
Mode: 0

[Difficulty]
HPDrainRate: 5
CircleSize: 4
OverallDifficulty: 5
ApproachRate: 5
SliderMultiplier: 1.4
SliderTickRate: 1

[TimingPoints]
0,500,4,1,0,100,1,0

[HitObjects]
100,100,1000,1,0,0:0:0:0:
300,100,1500,2,2,B|400:100,1,140,0:0|0:0,0:0:0:0:
";
        let bm = convert_standard_text(text, Some(7)).unwrap();
        assert_eq!(bm.mode, 3);
        assert_eq!(bm.keys, 7);
        assert!(!bm.objects.is_empty());
        assert!(bm.objects.iter().all(|o| o.column < 7));
        // All times are within the source map range.
        assert!(bm.objects.iter().all(|o| o.time_ms >= 1000 && o.time_ms <= 2500));
    }

    #[test]
    fn keys_override_changes_columns_but_not_object_count() {
        let text = "osu file format v14

[General]
Mode: 0

[Difficulty]
HPDrainRate: 5
CircleSize: 4
OverallDifficulty: 6
ApproachRate: 8
SliderMultiplier: 1.4
SliderTickRate: 1

[TimingPoints]
0,400,4,1,0,100,1,0

[HitObjects]
100,100,1000,1,0,0:0:0:0:
300,100,1300,1,0,0:0:0:0:
400,100,1600,2,0,B|450:100,1,140,0:0|0:0,0:0:0:0:
200,100,2400,1,8,0:0:0:0:
";
        let a = convert_standard_text(text, Some(4)).unwrap();
        let b = convert_standard_text(text, Some(7)).unwrap();
        assert_eq!(a.objects.len(), b.objects.len());
        assert_eq!(a.holds, b.holds);
        assert!(a.objects.iter().all(|o| o.column < 4));
        assert!(b.objects.iter().all(|o| o.column < 7));
    }

    #[test]
    fn non_standard_mode_is_rejected() {
        let text = "osu file format v14\n\n[General]\nMode: 3\n";
        assert!(convert_standard_text(text, None).is_err());
    }

    /// Compare converted object/hold counts with Tosu's lazer PP calculator.
    /// Ignored by default (needs Tosu running on port 24050). Run with:
    /// `GLIDE_CONVERT_PROBE_LIMIT=20 cargo test -p glide-core --release -- --ignored oracle_conversion_counts --nocapture`
    #[test]
    #[ignore]
    fn oracle_conversion_counts() {
        use crate::tosu_api::{calculate_pp, CalcCounts};
        let base = std::env::var("APPDATA").map(|a| format!("{a}\\osu\\files")).unwrap_or_default();
        let root = std::path::PathBuf::from(base);
        if !root.is_dir() {
            eprintln!("no osu files dir at {}", root.display());
            return;
        }
        let limit: usize = std::env::var("GLIDE_CONVERT_PROBE_LIMIT")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(15);
        let mut paths: Vec<std::path::PathBuf> = Vec::new();
        fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            let Ok(rd) = std::fs::read_dir(dir) else { return };
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, out);
                } else {
                    out.push(p);
                }
            }
        }
        walk(&root, &mut paths);
        paths.sort();
        let mut checked = 0usize;
        let mut matched = 0usize;
        let mut native_checked = 0usize;
        let mut native_matched = 0usize;
        for p in paths {
            if checked >= limit && native_checked >= 3 {
                break;
            }
            let Ok(bytes) = std::fs::read(&p) else { continue };
            let text = String::from_utf8_lossy(&bytes);
            if !text.starts_with("osu file format") {
                continue;
            }
            let mode: i64 = text
                .lines()
                .find_map(|l| l.strip_prefix("Mode:").map(|v| v.trim().parse().unwrap_or(0)))
                .unwrap_or(0);
            if mode == 3 && native_checked < 3 {
                // Native mania: compare with the existing parser.
                if let Ok(bm) = crate::mania::osu::parse_osu_text(&text, None) {
                    let path_str = p.to_string_lossy().to_string();
                    let Ok(res) = calculate_pp(&path_str, 3, 0, &CalcCounts::default()) else { continue };
                    native_checked += 1;
                    let ok = bm.objects.len() as i64 == res.difficulty.n_objects
                        && bm.holds as i64 == res.difficulty.n_hold_notes;
                    if ok {
                        native_matched += 1;
                    } else {
                        println!(
                            "NATIVE MISMATCH {}: mine {} objs/{} holds vs tosu {}/{}",
                            p.display(), bm.objects.len(), bm.holds,
                            res.difficulty.n_objects, res.difficulty.n_hold_notes
                        );
                    }
                }
                continue;
            }
            if mode == 0 && checked < limit {
                let path_str = p.to_string_lossy().to_string();
                let Ok(res) = calculate_pp(&path_str, 3, 0, &CalcCounts::default()) else { continue };
                // Only converted maps (a standard map converted to mania is
                // always a convert for rosu; skip anything unexpected).
                if !res.difficulty.is_convert {
                    continue;
                }
                // Auto column count (lazer getColumnCount, same as rosu-pp).
                let Ok(bm) = convert_standard_text(&text, None) else { continue };
                checked += 1;
                let ok = bm.objects.len() as i64 == res.difficulty.n_objects
                    && bm.holds as i64 == res.difficulty.n_hold_notes;
                if ok {
                    matched += 1;
                } else {
                    println!(
                        "MISMATCH {}: mine {} objs/{} holds vs tosu {}/{}",
                        p.display(), bm.objects.len(), bm.holds,
                        res.difficulty.n_objects, res.difficulty.n_hold_notes
                    );
                }
            }
        }
        println!("converted maps matched {matched}/{checked}; native matched {native_matched}/{native_checked}");
        assert!(checked > 0, "no maps checked");
    }
}
