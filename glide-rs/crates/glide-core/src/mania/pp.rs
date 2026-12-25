//! Accuracy, grade and osu!lazer PP for osu!mania.
//!
//! Port of osu!lazer's `ManiaPerformanceCalculator` (ppy/osu,
//! `osu.Game.Rulesets.Mania/Difficulty/ManiaPerformanceCalculator.cs`) and the
//! mania accuracy weights from `ManiaScoreProcessor` (Perfect counts as 305 for
//! accuracy, 300 for Great, 200 for Good, 100 for Ok, 50 for Meh, 0 for Miss).
//!
//! Unlike osu!standard, mania PP does not use combo, misses or hit windows: it
//! is a star-rating curve gated by a custom 320-weighted accuracy, with a small
//! length bonus and flat No Fail / Easy multipliers.
//!
//! Hit windows are a port of `ManiaHitWindows` (same file tree). Tosu normally
//! reports the mod-adjusted real-time windows in `beatmap.stats.hitWindow`; the
//! OD formula below is the fallback when those are missing.

use serde::{Deserialize, Serialize};

// ─────────────────────────── Input / output types ────────────────────────────

/// osu!mania judgement counts. `perfect` is the rainbow 300 / MAX (320).
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Counts {
    #[serde(default)]
    pub perfect: i64,
    #[serde(default)]
    pub great: i64,
    #[serde(default)]
    pub good: i64,
    #[serde(default)]
    pub ok: i64,
    #[serde(default)]
    pub meh: i64,
    #[serde(default)]
    pub miss: i64,
}

impl Counts {
    pub fn total(&self) -> i64 {
        self.perfect + self.great + self.good + self.ok + self.meh + self.miss
    }

    /// True when at least one judgement is worse than Great (Good / Ok / Meh /
    /// Miss). Lazer mania only awards SS (X) when every judgement is Perfect or
    /// Great.
    pub fn any_imperfect(&self) -> bool {
        self.good + self.ok + self.meh + self.miss > 0
    }

    pub fn to_array(&self) -> [i64; 6] {
        [self.perfect, self.great, self.good, self.ok, self.meh, self.miss]
    }

    pub fn from_array(a: [i64; 6]) -> Self {
        Self {
            perfect: a[0],
            great: a[1],
            good: a[2],
            ok: a[3],
            meh: a[4],
            miss: a[5],
        }
    }
}

/// One-sided hit windows in real-time milliseconds (max allowed error).
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ManiaWindows {
    #[serde(default)]
    pub perfect: f64,
    #[serde(default)]
    pub great: f64,
    #[serde(default)]
    pub good: f64,
    #[serde(default)]
    pub ok: f64,
    #[serde(default)]
    pub meh: f64,
    #[serde(default)]
    pub miss: f64,
}

impl ManiaWindows {
    /// True when every window is present, finite and ordered.
    pub fn is_valid(&self) -> bool {
        let v = [
            self.perfect,
            self.great,
            self.good,
            self.ok,
            self.meh,
            self.miss,
        ];
        v.iter().all(|x| x.is_finite() && *x > 0.0)
            && self.perfect < self.great
            && self.great < self.good
            && self.good < self.ok
            && self.ok < self.meh
            && self.meh < self.miss
    }

    /// Lazer `ManiaHitWindows` for a native mania beatmap.
    ///
    /// Non-classic (and ScoreV2) windows come from the lazer `DifficultyRange`
    /// curves. Classic without ScoreV2 uses stable-style windows
    /// (Perfect 16 ms + OD-scaled 300/200/100/50/Miss).
    ///
    /// The map-time windows are multiplied by the clock rate so the real-time
    /// windows stay independent of track speed; the floor(+0.5) is lazer's
    /// rounding. Returns real-time milliseconds.
    pub fn from_od(od: f64, rate: f64, classic: bool, score_v2: bool) -> Self {
        let rate = if rate > 0.0 { rate } else { 1.0 };
        let dr = |min: f64, mid: f64, max: f64| -> f64 {
            if od > 5.0 {
                mid + (max - mid) * (od - 5.0) / 5.0
            } else {
                mid - (mid - min) * (5.0 - od) / 5.0
            }
        };
        let (perfect, great, good, ok, meh, miss) = if classic && !score_v2 {
            let inv = (10.0 - od).clamp(0.0, 10.0);
            (
                16.0,
                34.0 + 3.0 * inv,
                67.0 + 3.0 * inv,
                97.0 + 3.0 * inv,
                121.0 + 3.0 * inv,
                158.0 + 3.0 * inv,
            )
        } else {
            (
                dr(22.4, 19.4, 13.9),
                dr(64.0, 49.0, 34.0),
                dr(97.0, 82.0, 67.0),
                dr(127.0, 112.0, 97.0),
                dr(151.0, 136.0, 121.0),
                dr(188.0, 173.0, 158.0),
            )
        };
        let real = |w: f64| ((w * rate).floor() + 0.5) / rate;
        Self {
            perfect: real(perfect),
            great: real(great),
            good: real(good),
            ok: real(ok),
            meh: real(meh),
            miss: real(miss),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PredictInput {
    pub counts: Counts,
    /// Mod-adjusted star rating of the map (Tosu `beatmap.stats.stars.total`).
    pub stars: f64,
    #[serde(default)]
    pub mods: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct PredictOutput {
    /// Official in-game accuracy (0..1), Perfect weighted 305.
    pub accuracy: f64,
    /// Accuracy as a percentage rounded half-up to two decimals.
    pub accuracy_percent: f64,
    /// PP custom accuracy (0..1), Perfect weighted 320.
    pub custom_accuracy: f64,
    pub grade: String,
    pub pp: f64,
    /// `8 * max(stars - 0.15, 0.05)^2.2`.
    pub star_value: f64,
    /// `max(0, 5 * custom_accuracy - 4)`.
    pub accuracy_factor: f64,
    /// `1 + 0.1 * min(1, total / 1500)`.
    pub length_bonus: f64,
    /// `star_value * accuracy_factor * length_bonus` (before mod multiplier).
    pub difficulty_value: f64,
    /// No Fail x0.75, Easy x0.5 (both multiply).
    pub multiplier: f64,
    pub total_hits: i64,
}

// ─────────────────────────── Accuracy / grade ────────────────────────────────

/// osu!mania accuracy in 0..=1 (lazer `ManiaScoreProcessor`):
/// `(305*perfect + 300*great + 200*good + 100*ok + 50*meh) / (305 * total)`.
pub fn accuracy(c: &Counts) -> f64 {
    let total = c.total();
    if total <= 0 {
        return 0.0;
    }
    (305.0 * c.perfect as f64
        + 300.0 * c.great as f64
        + 200.0 * c.good as f64
        + 100.0 * c.ok as f64
        + 50.0 * c.meh as f64)
        / (305.0 * total as f64)
}

/// Custom accuracy used by the mania PP formula (Perfect weighted 320):
/// `(320*perfect + 300*great + 200*good + 100*ok + 50*meh) / (320 * total)`.
pub fn custom_accuracy(c: &Counts) -> f64 {
    let total = c.total();
    if total <= 0 {
        return 0.0;
    }
    (320.0 * c.perfect as f64
        + 300.0 * c.great as f64
        + 200.0 * c.good as f64
        + 100.0 * c.ok as f64
        + 50.0 * c.meh as f64)
        / (320.0 * total as f64)
}

/// Accuracy as a percentage rounded half-up to two decimals.
pub fn accuracy_percent(acc: f64) -> f64 {
    (acc * 100.0 * 100.0 + 0.5).floor() / 100.0
}

/// osu!lazer mania grade (`ManiaScoreProcessor.RankFromScore`):
///   * SS (X): every judgement is Perfect or Great (no Good/Ok/Meh/Miss);
///   * S: accuracy >= 95 %;
///   * A: >= 90 %, B: >= 80 %, C: >= 70 %, D otherwise.
/// `silver` adds the H suffix (HD / FL / FI) to X and S.
pub fn grade(counts: &Counts, acc: f64, silver: bool) -> String {
    let base = if !counts.any_imperfect() {
        "X"
    } else if acc >= 0.95 {
        "S"
    } else if acc >= 0.90 {
        "A"
    } else if acc >= 0.80 {
        "B"
    } else if acc >= 0.70 {
        "C"
    } else {
        "D"
    };
    if silver && (base == "X" || base == "S") {
        format!("{base}H")
    } else {
        base.to_string()
    }
}

// ─────────────────────────── PP calculator ───────────────────────────────────

/// Compute accuracy, grade and PP for an exact set of mania judgements.
pub fn compute_pp(inp: &PredictInput) -> PredictOutput {
    let counts = inp.counts;
    let total = counts.total();
    let acc = accuracy(&counts);
    let silver = inp
        .mods
        .iter()
        .any(|m| m.eq_ignore_ascii_case("HD") || m.eq_ignore_ascii_case("FL") || m.eq_ignore_ascii_case("FI"));
    let gr = grade(&counts, acc, silver);
    let custom = custom_accuracy(&counts).clamp(0.0, 1.0);
    let has = |m: &str| inp.mods.iter().any(|x| x.eq_ignore_ascii_case(m));

    let mut multiplier = 1.0;
    if has("NF") {
        multiplier *= 0.75;
    }
    if has("EZ") {
        multiplier *= 0.5;
    }
    if total <= 0 {
        // Empty score: nothing to calculate. The caller's reference table
        // defines zero length bonus and zero PP for this case.
        return PredictOutput {
            accuracy: acc,
            accuracy_percent: accuracy_percent(acc),
            custom_accuracy: custom,
            grade: gr,
            pp: 0.0,
            star_value: 0.0,
            accuracy_factor: 0.0,
            length_bonus: 0.0,
            difficulty_value: 0.0,
            multiplier,
            total_hits: 0,
        };
    }

    let stars = if inp.stars.is_finite() && inp.stars > 0.0 {
        inp.stars
    } else {
        0.0
    };
    let star_value = if stars > 0.0 {
        8.0 * (stars - 0.15).max(0.05).powf(2.2)
    } else {
        0.0
    };
    let accuracy_factor = (5.0 * custom - 4.0).max(0.0);
    let length_bonus = 1.0 + 0.1 * (total as f64 / 1500.0).min(1.0);
    let difficulty_value = star_value * accuracy_factor * length_bonus;

    PredictOutput {
        accuracy: acc,
        accuracy_percent: accuracy_percent(acc),
        custom_accuracy: custom,
        grade: gr,
        pp: difficulty_value * multiplier,
        star_value,
        accuracy_factor,
        length_bonus,
        difficulty_value,
        multiplier,
        total_hits: total,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accuracy_weights_match_lazer() {
        let all_perfect = Counts { perfect: 10, ..Default::default() };
        assert_eq!(accuracy(&all_perfect), 1.0);
        assert_eq!(custom_accuracy(&all_perfect), 1.0);
        // All Greats: 300/305 in-game accuracy, 300/320 custom accuracy.
        let all_great = Counts { great: 10, ..Default::default() };
        assert!((accuracy(&all_great) - 300.0 / 305.0).abs() < 1e-12);
        assert!((custom_accuracy(&all_great) - 300.0 / 320.0).abs() < 1e-12);
        // Official accuracy (305): 9 perfect + 1 miss = 9*305 / (10*305) = 90 %.
        let mixed = Counts { perfect: 9, miss: 1, ..Default::default() };
        assert!((accuracy(&mixed) - 0.9).abs() < 1e-12);
        assert!((custom_accuracy(&mixed) - 9.0 / 10.0).abs() < 1e-12);
        // 8 Perfect + 2 Ok: (8*305 + 2*100) / (10*305) = 2640/3050 = 86.557 %.
        let mixed_ok = Counts { perfect: 8, ok: 2, ..Default::default() };
        assert!((accuracy(&mixed_ok) - 2640.0 / 3050.0).abs() < 1e-12);
        assert_eq!(accuracy_percent(accuracy(&mixed_ok)), 86.56);
    }

    #[test]
    fn grades_follow_lazer_mania_rules() {
        // All Greats is still SS in lazer mania (acc 98.36 %, no bad judgements).
        let all_great = Counts { great: 100, ..Default::default() };
        assert_eq!(grade(&all_great, accuracy(&all_great), false), "X");
        // One Good breaks SS and drops below S if accuracy is under 95 %.
        let one_good = Counts { perfect: 99, good: 1, ..Default::default() };
        assert_eq!(accuracy_percent(accuracy(&one_good)), 99.66);
        assert_eq!(grade(&one_good, accuracy(&one_good), false), "S");
        // 100 % accuracy with a Good is impossible, but a miss at 95 %+ is S.
        let miss = Counts { perfect: 96, miss: 4, ..Default::default() };
        assert_eq!(accuracy_percent(accuracy(&miss)), 96.0);
        assert_eq!(grade(&miss, accuracy(&miss), false), "S");
        assert_eq!(grade(&miss, accuracy(&miss), true), "SH");
        let a = Counts { perfect: 94, meh: 6, ..Default::default() };
        assert_eq!(grade(&a, accuracy(&a), false), "A");
    }

    #[test]
    fn pp_matches_lazer_formula() {
        // Real Tosu /api/calculate/pp case: 4K map, SR 1.281150447841992,
        // 237 Perfect judgements -> 10.657197480093222 pp.
        let out = compute_pp(&PredictInput {
            counts: Counts { perfect: 237, ..Default::default() },
            stars: 1.281_150_447_841_992,
            mods: vec![],
        });
        assert!((out.pp - 10.657_197_480_093_222).abs() < 1e-9, "pp {}", out.pp);
        assert_eq!(out.grade, "X");
        // Low accuracy (custom accuracy below 80 %) gives zero PP.
        let low_counts = Counts { perfect: 100, great: 100, good: 200, ..Default::default() };
        assert!(custom_accuracy(&low_counts) < 0.80);
        let low = compute_pp(&PredictInput {
            counts: low_counts,
            stars: 5.0,
            mods: vec![],
        });
        assert_eq!(low.pp, 0.0);
        assert_eq!(low.accuracy_factor, 0.0);
        // No Fail x0.75, Easy x0.5.
        let counts = Counts { perfect: 237, ..Default::default() };
        let base = compute_pp(&PredictInput { counts, stars: 4.0, mods: vec![] });
        let nf = compute_pp(&PredictInput { counts, stars: 4.0, mods: vec!["NF".into()] });
        let ez = compute_pp(&PredictInput { counts, stars: 4.0, mods: vec!["EZ".into()] });
        let both = compute_pp(&PredictInput { counts, stars: 4.0, mods: vec!["NF".into(), "EZ".into()] });
        assert!((nf.pp - base.pp * 0.75).abs() < 1e-9);
        assert!((ez.pp - base.pp * 0.5).abs() < 1e-9);
        assert!((both.pp - base.pp * 0.375).abs() < 1e-9);
    }

    #[test]
    fn hit_windows_match_lazer_tables() {
        // OD 8, no mods: floor(DR) + 0.5 (one-sided, real-time ms).
        let w = ManiaWindows::from_od(8.0, 1.0, false, false);
        assert!((w.perfect - 16.5).abs() < 1e-9, "{w:?}");
        assert!((w.great - 40.5).abs() < 1e-9);
        assert!((w.good - 73.5).abs() < 1e-9);
        assert!((w.ok - 103.5).abs() < 1e-9);
        assert!((w.meh - 127.5).abs() < 1e-9);
        assert!((w.miss - 164.5).abs() < 1e-9);
        assert!(w.is_valid());

        // Classic (stable) windows: Perfect 16 ms constant, others 3*invOD.
        let c = ManiaWindows::from_od(8.0, 1.0, true, false);
        assert!((c.perfect - 16.5).abs() < 1e-9);
        assert!((c.great - 40.5).abs() < 1e-9);
        // ScoreV2 + Classic uses the lazer curves again.
        let v2 = ManiaWindows::from_od(8.0, 1.0, true, true);
        assert!((v2.perfect - 16.5).abs() < 1e-9);
        assert!((v2.good - 73.5).abs() < 1e-9);

        // DT keeps real-time windows close to no-mod (rate-compensated).
        let dt = ManiaWindows::from_od(8.0, 1.5, false, false);
        assert!((dt.perfect - (24.5 / 1.5)).abs() < 1e-9, "{dt:?}");
        assert!((dt.great - (60.5 / 1.5)).abs() < 1e-9);
    }
}
