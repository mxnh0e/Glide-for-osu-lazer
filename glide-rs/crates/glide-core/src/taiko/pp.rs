//! Accuracy, grade and hit windows for osu!taiko.
//!
//! osu!taiko only has three judgements: Great (300), Ok (150) and Miss. The
//! accuracy weights come from osu!lazer's `TaikoScoreProcessor` (Ok counts as
//! half of Great). Grades follow `ScoreProcessor.RankFromScore` plus the taiko
//! override that drops an S/SS with misses to A.
//!
//! PP for taiko depends on the full taiko difficulty attributes (stamina,
//! rhythm, colour, reading, ...), so it is calculated by Tosu's lazer
//! calculator through `crate::tosu_api` instead of a local formula.

use serde::{Deserialize, Serialize};

// ─────────────────────────── Counts ──────────────────────────────────────────

/// osu!taiko judgement counts.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Counts {
    #[serde(default)]
    pub great: i64,
    #[serde(default)]
    pub ok: i64,
    #[serde(default)]
    pub miss: i64,
}

impl Counts {
    pub fn total(&self) -> i64 {
        self.great + self.ok + self.miss
    }

    /// True when any judgement is worse than Great.
    pub fn any_imperfect(&self) -> bool {
        self.ok + self.miss > 0
    }

    pub fn to_array(&self) -> [i64; 3] {
        [self.great, self.ok, self.miss]
    }

    pub fn from_array(a: [i64; 3]) -> Self {
        Self {
            great: a[0],
            ok: a[1],
            miss: a[2],
        }
    }
}

// ─────────────────────────── Hit windows ─────────────────────────────────────

/// osu!taiko hit windows in real-time milliseconds (one-sided, max error).
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct TaikoWindows {
    #[serde(default)]
    pub great: f64,
    #[serde(default)]
    pub ok: f64,
    #[serde(default)]
    pub miss: f64,
}

impl TaikoWindows {
    pub fn is_valid(&self) -> bool {
        [self.great, self.ok, self.miss]
            .iter()
            .all(|x| x.is_finite() && *x > 0.0)
            && self.great < self.ok
            && self.ok < self.miss
    }

    /// Lazer `TaikoHitWindows` for a beatmap with overall difficulty `od`:
    ///   * Great: DifficultyRange(od, 50, 35, 20)
    ///   * Ok:    DifficultyRange(od, 120, 80, 50)
    ///   * Miss:  DifficultyRange(od, 135, 95, 70)
    /// each `floor(value) - 0.5` in map-time ms, then divided by the clock
    /// rate to get real-time milliseconds.
    pub fn from_od(od: f64, rate: f64) -> Self {
        let rate = if rate > 0.0 && rate.is_finite() { rate } else { 1.0 };
        let dr = |min: f64, mid: f64, max: f64| -> f64 {
            if od > 5.0 {
                mid + (max - mid) * (od - 5.0) / 5.0
            } else {
                mid - (mid - min) * (5.0 - od) / 5.0
            }
        };
        let window = |v: f64| ((v.floor() - 0.5) / rate).max(0.0);
        Self {
            great: window(dr(50.0, 35.0, 20.0)),
            ok: window(dr(120.0, 80.0, 50.0)),
            miss: window(dr(135.0, 95.0, 70.0)),
        }
    }
}

// ─────────────────────────── Accuracy / grade ────────────────────────────────

/// osu!taiko accuracy in 0..=1: `(great + 0.5 * ok) / total`.
pub fn accuracy(c: &Counts) -> f64 {
    let total = c.total();
    if total <= 0 {
        return 0.0;
    }
    (c.great as f64 + 0.5 * c.ok as f64) / total as f64
}

/// Accuracy as a percentage rounded half-up to two decimals.
pub fn accuracy_percent(acc: f64) -> f64 {
    (acc * 100.0 * 100.0 + 0.5).floor() / 100.0
}

/// osu!lazer taiko grade:
///   * SS (X) at 100 % accuracy;
///   * S at >= 95 %, A >= 90 %, B >= 80 %, C >= 70 %, D otherwise;
///   * S / SS drop to A when there is at least one miss (TaikoScoreProcessor);
///   * `silver` (HD / FL / FI) adds the H suffix to X and S.
pub fn grade(counts: &Counts, acc: f64, silver: bool) -> String {
    let mut base = if (acc - 1.0).abs() < 1e-12 {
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
    if (base == "X" || base == "S") && counts.miss > 0 {
        base = "A";
    }
    if silver && (base == "X" || base == "S") {
        format!("{base}H")
    } else {
        base.to_string()
    }
}

/// True for mods that turn S/SS into silver grades.
pub fn is_silver(mods: &[String]) -> bool {
    mods.iter().any(|m| {
        m.eq_ignore_ascii_case("HD") || m.eq_ignore_ascii_case("FL") || m.eq_ignore_ascii_case("FI")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accuracy_weights() {
        assert_eq!(accuracy(&Counts { great: 10, ok: 0, miss: 0 }), 1.0);
        assert!((accuracy(&Counts { great: 0, ok: 10, miss: 0 }) - 0.5).abs() < 1e-12);
        assert!((accuracy(&Counts { great: 5, ok: 5, miss: 0 }) - 0.75).abs() < 1e-12);
        assert!((accuracy(&Counts { great: 8, ok: 1, miss: 1 }) - 0.85).abs() < 1e-12);
        assert_eq!(accuracy(&Counts::default()), 0.0);
        assert_eq!(
            accuracy_percent(accuracy(&Counts { great: 8, ok: 1, miss: 1 })),
            85.0
        );
    }

    #[test]
    fn grades_follow_lazer_rules() {
        let any = |great, ok, miss| Counts { great, ok, miss };
        let g = |c: Counts, silver: bool| grade(&c, accuracy(&c), silver);
        assert_eq!(g(any(100, 0, 0), false), "X");
        assert_eq!(g(any(100, 0, 0), true), "XH");
        let s = any(19, 0, 1); // 95 %
        assert_eq!(g(s, false), "A");
        assert_eq!(g(s, true), "A");
        let s2 = any(96, 0, 4); // 96 %
        assert_eq!(g(s2, false), "A"); // S with misses -> A
        // 96 % with no misses is an S, and silver with HD.
        let s3 = any(92, 8, 0); // (92 + 4) / 100 = 96 %
        assert_eq!(g(s3, false), "S");
        assert_eq!(g(s3, true), "SH");
        // 86.36 % is a B.
        assert_eq!(g(any(80, 30, 0), true), "B");
        // 90 % exactly is an A.
        let a = any(18, 2, 0); // (18 + 1) / 20 = 95 %? no: (18+1)/20 = 95 %
        assert_eq!(g(a, false), "S");
        let a2 = any(17, 2, 1); // (17 + 1) / 20 = 90 %
        assert_eq!(g(a2, false), "A");
    }

    #[test]
    fn windows_match_rosu_oracle() {
        // Trial & Error (OD 8): rosu-pp / Tosu gives great 25.5, ok 61.5.
        let w = TaikoWindows::from_od(8.0, 1.0);
        assert!((w.great - 25.5).abs() < 1e-9, "{w:?}");
        assert!((w.ok - 61.5).abs() < 1e-9, "{w:?}");
        assert!((w.miss - 79.5).abs() < 1e-9, "{w:?}");
        assert!(w.is_valid());
        // DT: the real-time windows divide by the clock rate.
        let dt = TaikoWindows::from_od(8.0, 1.5);
        assert!((dt.great - 17.0).abs() < 1e-9, "{dt:?}");
        assert!((dt.ok - 41.0).abs() < 1e-9, "{dt:?}");
        // OD 5 (mid): 35, 80, 95 -> 34.5, 79.5, 94.5.
        let mid = TaikoWindows::from_od(5.0, 1.0);
        assert!((mid.great - 34.5).abs() < 1e-9, "{mid:?}");
        assert!((mid.ok - 79.5).abs() < 1e-9);
        assert!((mid.miss - 94.5).abs() < 1e-9);
        // OD 0 is the lenient end: 50, 120, 135 -> 49.5, 119.5, 134.5.
        let easy = TaikoWindows::from_od(0.0, 1.0);
        assert!((easy.great - 49.5).abs() < 1e-9);
        assert!((easy.ok - 119.5).abs() < 1e-9);
        assert!((easy.miss - 134.5).abs() < 1e-9);
    }
}
