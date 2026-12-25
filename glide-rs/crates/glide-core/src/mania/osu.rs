//! Native osu!mania `.osu` beatmap parser.
//!
//! Lazer converts legacy mania hit objects with `PassThroughPatternGenerator`:
//! the column is `floor(x / (512 / keys))` clamped to `0..keys-1`, and an object
//! with an end time becomes a hold note (head + tail). The key count is
//! `round(CircleSize)` for native mania beatmaps (lazer allows 1..=10 columns;
//! larger values are split into dual stages, which is not supported here).

use std::path::Path;

pub const MIN_KEYS: usize = 1;
pub const MAX_KEYS: usize = 10;

/// One top-level mania object. A hold note occupies `time_ms..end_time_ms` and
/// produces two judgements (head at `time_ms`, tail at `end_time_ms`).
#[derive(Clone, Debug, PartialEq)]
pub struct ManiaObject {
    pub time_ms: i64,
    pub end_time_ms: i64,
    pub column: usize,
    pub is_hold: bool,
}

#[derive(Clone, Debug, Default)]
pub struct ManiaBeatmap {
    pub mode: i64,
    pub keys: usize,
    pub od: f64,
    pub hp: f64,
    pub objects: Vec<ManiaObject>,
    pub notes: usize,
    pub holds: usize,
}

impl ManiaBeatmap {
    /// Total judgement slots: every note is one, every hold is two (head+tail).
    pub fn slots(&self) -> usize {
        self.notes + 2 * self.holds
    }

    /// Apply the Mirror mod (horizontal flip): column `c` becomes `keys-1-c`.
    pub fn apply_mirror(&mut self) {
        let keys = self.keys;
        if keys < 2 {
            return;
        }
        for o in &mut self.objects {
            o.column = keys - 1 - o.column;
        }
    }

    /// First object start time in ms (0 when empty).
    pub fn first_time_ms(&self) -> i64 {
        self.objects.first().map(|o| o.time_ms).unwrap_or(0)
    }

    /// Last object end time in ms (0 when empty).
    pub fn last_end_ms(&self) -> i64 {
        self.objects
            .iter()
            .map(|o| if o.is_hold { o.end_time_ms } else { o.time_ms })
            .max()
            .unwrap_or(0)
    }
}

/// Column for an x coordinate, matching lazer's `LegacyPatternGenerator.GetColumn`:
/// `clamp(floor(x / (512 / keys)), 0, keys - 1)`.
pub fn column_for_x(x: f64, keys: usize) -> usize {
    let keys = keys.clamp(MIN_KEYS, MAX_KEYS);
    let divisor = 512.0 / keys as f64;
    let c = (x / divisor).floor();
    if !c.is_finite() || c < 0.0 {
        0
    } else if c >= (keys - 1) as f64 {
        keys - 1
    } else {
        c as usize
    }
}

/// Parse a `.osu` file from disk. `keys_override` replaces `round(CircleSize)`
/// (used when a key-mod changed the playfield width).
pub fn parse_osu_file(path: &Path, keys_override: Option<usize>) -> Result<ManiaBeatmap, String> {
    let bytes = std::fs::read(path)
        .map_err(|e| format!("could not read {}: {e}", path.display()))?;
    let text = String::from_utf8_lossy(&bytes);
    parse_osu_text(&text, keys_override)
}

/// Parse a `.osu` file for the osu!mania ruleset: native mania (Mode 3) maps
/// are read directly; standard (Mode 0) maps are converted the same way
/// osu!lazer's `ManiaBeatmapConverter` converts them. Other modes are
/// rejected.
pub fn parse_any_osu_file(path: &Path, keys_override: Option<usize>) -> Result<ManiaBeatmap, String> {
    let bytes = std::fs::read(path)
        .map_err(|e| format!("could not read {}: {e}", path.display()))?;
    let text = String::from_utf8_lossy(&bytes);
    parse_any_osu_text(&text, keys_override)
}

/// Same as [`parse_any_osu_file`] for `.osu` text.
pub fn parse_any_osu_text(text: &str, keys_override: Option<usize>) -> Result<ManiaBeatmap, String> {
    let mode = file_mode(text);
    match mode {
        3 => parse_osu_text(text, keys_override),
        0 => crate::mania::convert::convert_standard_text(text, keys_override),
        other => Err(format!(
            "this beatmap's ruleset (mode {other}) cannot be converted to osu!mania"
        )),
    }
}

/// Mode from the `[General]` section (0 when absent, as lazer defaults to osu!).
fn file_mode(text: &str) -> i64 {
    let mut section = String::new();
    for raw_line in text.lines() {
        let line = raw_line.trim().trim_start_matches('\u{feff}');
        if line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].to_ascii_lowercase();
            continue;
        }
        if section == "general" {
            if let Some((k, v)) = line.split_once(':') {
                if k.trim().eq_ignore_ascii_case("Mode") {
                    return v.trim().parse::<i64>().unwrap_or(0);
                }
            }
        }
    }
    0
}

/// Parse `.osu` text for a native osu!mania beatmap.
pub fn parse_osu_text(text: &str, keys_override: Option<usize>) -> Result<ManiaBeatmap, String> {
    let mut bm = ManiaBeatmap::default();
    let mut cs: Option<f64> = None;
    let mut section = String::new();
    let mut raw_objects: Vec<(f64, i64, i64, bool)> = Vec::new();

    for (lineno, raw_line) in text.lines().enumerate() {
        let line = raw_line.trim().trim_start_matches('\u{feff}');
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
                    if key.eq_ignore_ascii_case("CircleSize") {
                        cs = Some(val);
                    } else if key.eq_ignore_ascii_case("OverallDifficulty") {
                        if val.is_finite() {
                            bm.od = val;
                        }
                    } else if key.eq_ignore_ascii_case("HPDrainRate") {
                        if val.is_finite() {
                            bm.hp = val;
                        }
                    }
                }
            }
            "hitobjects" => {
                let parts: Vec<&str> = line.split(',').collect();
                if parts.len() < 5 {
                    return Err(format!("hit object on line {} is malformed", lineno + 1));
                }
                let x = parts[0].trim().parse::<f64>().unwrap_or(0.0);
                let time = parts[2]
                    .trim()
                    .parse::<f64>()
                    .map_err(|_| format!("hit object on line {} has no start time", lineno + 1))?
                    .round() as i64;
                let kind = parts[3].trim().parse::<i64>().unwrap_or(0);
                // Type bit 7 (128) is the legacy mania hold note. The hold end
                // time is the first colon-separated value of the extra params.
                let mut end_time: Option<i64> = None;
                if kind & 128 != 0 && parts.len() > 5 {
                    if let Some(first) = parts[5].split(':').next() {
                        if let Ok(v) = first.trim().parse::<f64>() {
                            let e = v.round() as i64;
                            if e > time {
                                end_time = Some(e);
                            }
                        }
                    }
                }
                match end_time {
                    Some(e) => raw_objects.push((x, time, e, true)),
                    None => raw_objects.push((x, time, time, false)),
                }
            }
            _ => {}
        }
    }

    let rounded = cs.filter(|c| c.is_finite()).map(|c| c.round() as i64);
    let keys = match keys_override {
        Some(k) => k.clamp(MIN_KEYS, MAX_KEYS),
        None => rounded.unwrap_or(4).clamp(MIN_KEYS as i64, MAX_KEYS as i64) as usize,
    };
    bm.keys = keys;

    let mut objects: Vec<ManiaObject> = raw_objects
        .into_iter()
        .map(|(x, time, end, is_hold)| ManiaObject {
            time_ms: time,
            end_time_ms: if is_hold { end } else { time },
            column: column_for_x(x, keys),
            is_hold,
        })
        .collect();
    // Top-level object order: start time, then column (lazer breaks ties by
    // start time and keeps a stable order; column is a stable deterministic key).
    objects.sort_by(|a, b| {
        a.time_ms
            .cmp(&b.time_ms)
            .then(a.column.cmp(&b.column))
            .then(a.is_hold.cmp(&b.is_hold))
            .then(a.end_time_ms.cmp(&b.end_time_ms))
    });
    bm.notes = objects.iter().filter(|o| !o.is_hold).count();
    bm.holds = objects.iter().filter(|o| o.is_hold).count();
    bm.objects = objects;
    Ok(bm)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_4K: &str = "osu file format v14

[General]
Mode: 3

[Difficulty]
HPDrainRate: 7
CircleSize: 4
OverallDifficulty: 8

[HitObjects]
64,192,1000,1,0,0:0:0:0:
192,192,1500,1,0,0:0:0:0:
320,192,2000,128,0,2600:0:0:0:0:
448,192,2300,1,0,0:0:0:0:
0,192,3000,1,0,0:0:0:0:
511,192,3000,1,0,0:0:0:0:
";

    #[test]
    fn parses_notes_holds_and_columns() {
        let bm = parse_osu_text(SAMPLE_4K, None).unwrap();
        assert_eq!(bm.mode, 3);
        assert_eq!(bm.keys, 4);
        assert_eq!(bm.od, 8.0);
        assert_eq!(bm.hp, 7.0);
        assert_eq!(bm.notes, 5);
        assert_eq!(bm.holds, 1);
        assert_eq!(bm.slots(), 7);
        assert_eq!(bm.objects.len(), 6);
        // Column = floor(x / 128) clamped to 0..3.
        assert_eq!(bm.objects[0].column, 0);
        assert_eq!(bm.objects[1].column, 1);
        let hold = &bm.objects[2];
        assert!(hold.is_hold);
        assert_eq!(hold.column, 2);
        assert_eq!(hold.time_ms, 2000);
        assert_eq!(hold.end_time_ms, 2600);
        // X=511 lands in the last column; same-time objects sort by column.
        let last_two = &bm.objects[4..];
        assert_eq!(last_two[0].column, 0);
        assert_eq!(last_two[1].column, 3);
        assert_eq!(bm.first_time_ms(), 1000);
        assert_eq!(bm.last_end_ms(), 3000);
    }

    #[test]
    fn key_count_rounding_and_override() {
        let text = SAMPLE_4K.replace("CircleSize: 4", "CircleSize: 7");
        let bm = parse_osu_text(&text, None).unwrap();
        assert_eq!(bm.keys, 7);
        // 7K: divisor = 512/7 = 73.14; x=64 -> col 0, x=192 -> col 2.
        assert_eq!(bm.objects[0].column, 0);
        assert_eq!(bm.objects[1].column, 2);
        // A key-mod override wins over the file's CircleSize.
        let bm2 = parse_osu_text(SAMPLE_4K, Some(10)).unwrap();
        assert_eq!(bm2.keys, 10);
        assert_eq!(bm2.objects[0].column, 1); // floor(64 / 51.2) = 1
    }

    #[test]
    fn mirror_reverses_columns() {
        let mut bm = parse_osu_text(SAMPLE_4K, None).unwrap();
        bm.apply_mirror();
        assert_eq!(bm.objects[0].column, 3);
        assert_eq!(bm.objects[1].column, 2);
        assert_eq!(bm.objects[2].column, 1);
    }
}
