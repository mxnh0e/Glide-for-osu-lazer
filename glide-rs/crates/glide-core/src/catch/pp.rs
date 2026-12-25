//! Accuracy, grade and Tosu-oracle helpers for osu!catch.
//!
//! Lazer's `CatchScoreProcessor` gives every caught object the same accuracy
//! weight (300 for a fruit, a droplet and a tiny droplet), so accuracy is
//! simply `caught objects / all objects`. PP comes from Tosu's lazer
//! calculator (`glide_core::tosu_api::calculate_pp`, mode 2), which runs the
//! real catch PP formula on the converted beatmap.

use crate::tosu_api::CalcCounts;
use serde::{Deserialize, Serialize};

/// osu!catch target counts:
/// * `great`  - fruits caught (300)
/// * `ok`     - droplets caught (100)
/// * `meh`    - tiny droplets caught (50)
/// * `miss`   - missed fruits and droplets
///
/// Tiny droplets that are not caught are tracked separately as `katu`
/// (`tiny_total - meh`).
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Counts {
    #[serde(default)]
    pub great: i64,
    #[serde(default)]
    pub ok: i64,
    #[serde(default)]
    pub meh: i64,
    #[serde(default)]
    pub miss: i64,
}

impl Counts {
    pub fn total(&self) -> i64 {
        self.great + self.ok + self.meh + self.miss
    }

    pub fn any(&self) -> bool {
        self.great != 0 || self.ok != 0 || self.meh != 0 || self.miss != 0
    }

    pub fn any_negative(&self) -> bool {
        self.great < 0 || self.ok < 0 || self.meh < 0 || self.miss < 0
    }
}

/// All judgeable objects of a catch beatmap.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ObjectTotals {
    pub fruits: i64,
    pub droplets: i64,
    pub tiny: i64,
}

impl ObjectTotals {
    pub fn total(&self) -> i64 {
        self.fruits + self.droplets + self.tiny
    }
}

/// Catch accuracy in 0..=1: caught objects (fruits + droplets + tiny
/// droplets) divided by every judgeable object of the map.
pub fn accuracy(c: &Counts, tiny_total: i64) -> f64 {
    let tiny_total = tiny_total.max(0);
    let katu = (tiny_total - c.meh).max(0);
    let total = c.great + c.ok + c.meh + c.miss + katu;
    if total <= 0 {
        return 0.0;
    }
    (c.great + c.ok + c.meh).max(0) as f64 / total as f64
}

/// Accuracy as a percentage rounded half-up to two decimals.
pub fn accuracy_percent(acc: f64) -> f64 {
    (acc * 100.0 * 100.0 + 0.5).floor() / 100.0
}

/// osu!lazer catch grade (`CatchScoreProcessor.RankFromScore`):
///   * SS (X): accuracy is exactly 100 %;
///   * S: >= 98 %, A: >= 94 %, B: >= 90 %, C: >= 85 %, D otherwise.
/// `silver` adds the H suffix (HD / FL / FI) to X and S.
pub fn grade(acc: f64, silver: bool) -> String {
    let base = if acc >= 1.0 - 1e-9 {
        "X"
    } else if acc >= 0.98 {
        "S"
    } else if acc >= 0.94 {
        "A"
    } else if acc >= 0.90 {
        "B"
    } else if acc >= 0.85 {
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

/// Translate catch target counts into Tosu's calculator slots for mode 2:
/// n300 = fruits caught, n100 = droplets caught, n50 = tiny droplets caught,
/// nKatu = missed tiny droplets, nMisses = missed fruits/droplets.
pub fn oracle_counts(c: &Counts, tiny_total: i64) -> CalcCounts {
    let katu = (tiny_total.max(0) - c.meh).max(0);
    CalcCounts {
        perfect: 0,
        great: c.great.max(0),
        good: katu,
        ok: c.ok.max(0),
        meh: c.meh.max(0),
        miss: c.miss.max(0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accuracy_weights_every_caught_object_equally() {
        // 367 fruits, 3 droplets, 209 tiny droplets: all caught = 100 %.
        let all = Counts {
            great: 367,
            ok: 3,
            meh: 209,
            miss: 0,
        };
        assert!((accuracy(&all, 209) - 1.0).abs() < 1e-12);
        // Miss 17 fruits: 562 of 579 objects caught.
        let miss = Counts {
            great: 350,
            ok: 3,
            meh: 209,
            miss: 17,
        };
        assert!((accuracy(&miss, 209) - 562.0 / 579.0).abs() < 1e-12);
        // 10 tiny droplets dropped (katu) lower accuracy the same way.
        let tiny = Counts {
            great: 367,
            ok: 3,
            meh: 199,
            miss: 0,
        };
        assert!((accuracy(&tiny, 209) - 569.0 / 579.0).abs() < 1e-12);
        assert_eq!(accuracy(&Counts::default(), 0), 0.0);
    }

    #[test]
    fn percent_rounds_half_up_to_two_decimals() {
        assert_eq!(accuracy_percent(1.0), 100.0);
        assert_eq!(accuracy_percent(0.970639), 97.06);
        assert_eq!(accuracy_percent(2.0 / 3.0), 66.67);
    }

    #[test]
    fn grades_follow_lazer_catch_thresholds() {
        assert_eq!(grade(1.0, false), "X");
        assert_eq!(grade(1.0, true), "XH");
        assert_eq!(grade(0.98, false), "S");
        assert_eq!(grade(0.98, true), "SH");
        assert_eq!(grade(0.9799, false), "A");
        assert_eq!(grade(0.94, false), "A");
        assert_eq!(grade(0.9399, false), "B");
        assert_eq!(grade(0.90, false), "B");
        assert_eq!(grade(0.8999, false), "C");
        assert_eq!(grade(0.85, false), "C");
        assert_eq!(grade(0.8499, false), "D");
        assert_eq!(grade(0.97, true), "A"); // silver only affects X and S
        assert_eq!(grade(0.99, true), "SH");
    }

    #[test]
    fn oracle_slots_map_catch_counts() {
        let c = Counts {
            great: 367,
            ok: 3,
            meh: 200,
            miss: 2,
        };
        let o = oracle_counts(&c, 209);
        assert_eq!(o.great, 367);
        assert_eq!(o.ok, 3);
        assert_eq!(o.meh, 200);
        assert_eq!(o.good, 9); // 9 tiny droplets missed -> nKatu
        assert_eq!(o.miss, 2);
        assert_eq!(o.perfect, 0);
    }
}
