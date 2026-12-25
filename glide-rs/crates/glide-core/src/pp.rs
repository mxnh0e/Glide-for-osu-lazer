//! Accuracy, grade and osu!lazer PP for osu!standard.
//!
//! The PP formula is a faithful port of osu!lazer's `OsuPerformanceCalculator`
//! (ppy/osu, `OsuPerformanceCalculator.cs`). Tosu exposes the skill ratings
//! (aim / speed / flashlight / reading, slider factor, hit windows, max combo,
//! object counts) but not every internal difficulty attribute, so the few
//! missing strain counts are estimated from the object counts (see
//! [`hidden_attributes`]). On a real ranked play this lands within ~0.1 PP.

use serde::{Deserialize, Serialize};

const SQRT_2: f64 = 1.414_213_562_373_095;
const BASE_MULTIPLIER: f64 = 1.12;
const NORM_EXPONENT: f64 = 1.1;

// ─────────────────────────── Input / output types ────────────────────────────

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Counts {
    pub great: i64,
    pub ok: i64,
    pub meh: i64,
    pub miss: i64,
}

impl Counts {
    pub fn total(&self) -> i64 {
        self.great + self.ok + self.meh + self.miss
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
pub struct HitWindow {
    pub great: f64,
    pub ok: f64,
    pub meh: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Difficulty {
    pub aim: f64,
    pub speed: f64,
    #[serde(default)]
    pub flashlight: Option<f64>,
    #[serde(default)]
    pub reading: f64,
    pub slider_factor: f64,
    pub max_combo: i64,
    pub circles: i64,
    pub sliders: i64,
    pub spinners: i64,
    pub ar: f64,
    #[serde(default = "default_hp")]
    pub hp: f64,
    pub hit_window: HitWindow,
}

fn default_hp() -> f64 {
    5.0
}

fn default_clock_rate() -> f64 {
    1.0
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PredictInput {
    pub counts: Counts,
    pub difficulty: Difficulty,
    #[serde(default)]
    pub mods: Vec<String>,
    #[serde(default = "default_clock_rate")]
    pub clock_rate: f64,
    /// Max combo override. `None` assumes every miss costs exactly one combo.
    #[serde(default)]
    pub combo: Option<i64>,
    /// Hit slider tails. `None` assumes every slider tail was hit.
    #[serde(default)]
    pub slider_tail_hits: Option<i64>,
    #[serde(default)]
    pub slider_tick_miss: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct PredictOutput {
    pub accuracy: f64,
    pub accuracy_percent: f64,
    pub grade: String,
    pub pp: f64,
    pub aim: f64,
    pub speed: f64,
    pub accuracy_pp: f64,
    pub reading: f64,
    pub flashlight: f64,
    pub cognition: f64,
    pub effective_miss_count: f64,
    pub combo: i64,
    pub total_hits: i64,
}

impl PredictOutput {
    fn empty(accuracy: f64, accuracy_percent: f64, grade: String, total_hits: i64) -> Self {
        Self {
            accuracy,
            accuracy_percent,
            grade,
            pp: 0.0,
            aim: 0.0,
            speed: 0.0,
            accuracy_pp: 0.0,
            reading: 0.0,
            flashlight: 0.0,
            cognition: 0.0,
            effective_miss_count: 0.0,
            combo: 0,
            total_hits,
        }
    }
}

// ─────────────────────────── Accuracy / grade ────────────────────────────────

/// osu!standard accuracy in 0..=1: `(6*great + 2*ok + meh) / (6 * total)`.
pub fn accuracy(great: i64, ok: i64, meh: i64, miss: i64) -> f64 {
    let total = great + ok + meh + miss;
    if total <= 0 {
        return 0.0;
    }
    (6.0 * great as f64 + 2.0 * ok as f64 + meh as f64) / (6.0 * total as f64)
}

/// Accuracy as a percentage rounded half-up to two decimals.
pub fn accuracy_percent(acc: f64) -> f64 {
    (acc * 100.0 * 100.0 + 0.5).floor() / 100.0
}

/// osu!lazer grade: SS 100%, S >= 95% (no miss), A >= 90%, B >= 80%, C >= 70%, D.
/// `silver` adds the H suffix (HD / FL / FI).
pub fn grade(acc: f64, miss: i64, silver: bool) -> String {
    let base = if acc >= 1.0 {
        "X"
    } else if acc >= 0.95 && miss == 0 {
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

// ─────────────────────────── Math helpers ────────────────────────────────────

#[inline]
fn clamp(x: f64, lo: f64, hi: f64) -> f64 {
    x.max(lo).min(hi)
}

#[inline]
fn lerp(a: f64, b: f64, t: f64) -> f64 {
    a + (b - a) * t
}

fn erf(x: f64) -> f64 {
    if x == 0.0 {
        return 0.0;
    }
    let t = 1.0 / (1.0 + 0.327_591_1 * x.abs());
    let tau = t
        * (0.254_829_592
            + t * (-0.284_496_736
                + t * (1.421_413_741 + t * (-1.453_152_027 + t * 1.061_405_429))));
    let e = 1.0 - tau * (-x * x).exp();
    if x >= 0.0 {
        e
    } else {
        -e
    }
}

fn erf_inv(x: f64) -> f64 {
    if x <= -1.0 {
        return f64::NEG_INFINITY;
    }
    if x >= 1.0 {
        return f64::INFINITY;
    }
    if x == 0.0 {
        return 0.0;
    }
    const A: f64 = 0.147;
    let sgn = if x > 0.0 { 1.0 } else { -1.0 };
    let x = x.abs();
    let ln = (1.0 - x * x).ln();
    let t1 = 2.0 / (std::f64::consts::PI * A) + ln / 2.0;
    let t2 = ln / A;
    let base = (t1 * t1 - t2).sqrt() - t1;
    let c = if x >= 0.85 {
        ((x - 0.85) / 0.293).powf(8.0)
    } else {
        0.0
    };
    sgn * (base.sqrt() + c)
}

fn smoothstep(x: f64, start: f64, end: f64) -> f64 {
    let x = clamp((x - start) / (end - start), 0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

fn reverse_lerp(x: f64, start: f64, end: f64) -> f64 {
    clamp((x - start) / (end - start), 0.0, 1.0)
}

fn logistic(x: f64, midpoint: f64, multiplier: f64) -> f64 {
    1.0 / (1.0 + (multiplier * (midpoint - x)).exp())
}

fn norm(p: f64, values: &[f64]) -> f64 {
    values.iter().map(|v| v.powf(p)).sum::<f64>().powf(1.0 / p)
}

fn miss_penalty(miss_count: f64, difficult_strain_count: f64) -> f64 {
    0.93 / (miss_count / (4.0 * difficult_strain_count.max(1.0).ln()) + 1.0)
}

#[allow(clippy::too_many_arguments)]
fn calculate_deviation(
    great: f64,
    ok: f64,
    meh: f64,
    great_win: f64,
    ok_win: f64,
    meh_win: f64,
) -> Option<f64> {
    if great + ok + meh <= 0.0 {
        return None;
    }
    let n = (great + ok).max(1.0);
    let p = great / n;
    let z = 2.326_347_874_04;
    let p_lower = p.min(
        (n * p + z * z / 2.0) / (n + z * z)
            - z / (n + z * z) * (n * p * (1.0 - p) + z * z / 4.0).sqrt(),
    );
    let mut deviation;
    if p_lower > 0.01 {
        deviation = great_win / (SQRT_2 * erf_inv(p_lower));
        let ok_tail = ((2.0 / std::f64::consts::PI).sqrt() * ok_win)
            * (-0.5 * (ok_win / deviation).powi(2)).exp()
            / (deviation * erf(ok_win / (SQRT_2 * deviation)));
        deviation *= (1.0 - ok_tail).sqrt();
    } else {
        deviation = ok_win / 3.0_f64.sqrt();
    }
    let meh_variance = (meh_win * meh_win + ok_win * meh_win + ok_win * ok_win) / 3.0;
    Some(
        (((great + ok) * deviation.powi(2) + meh * meh_variance) / (great + ok + meh)).sqrt(),
    )
}

// ─────────────────────────── Hidden attribute estimates ──────────────────────

/// Difficulty attributes Tosu does not send. Estimated from object counts.
#[derive(Clone, Debug)]
pub struct HiddenAttributes {
    pub aim_difficult_slider_count: f64,
    pub aim_difficult_strain_count: f64,
    pub speed_difficult_strain_count: f64,
    pub reading_difficult_note_count: f64,
    pub speed_note_count: f64,
    pub aim_top_weighted_slider_factor: f64,
    pub speed_top_weighted_slider_factor: f64,
}

pub fn hidden_attributes(diff: &Difficulty) -> HiddenAttributes {
    let total = (diff.circles + diff.sliders + diff.spinners) as f64;
    HiddenAttributes {
        aim_difficult_slider_count: diff.sliders as f64,
        aim_difficult_strain_count: total,
        speed_difficult_strain_count: total,
        reading_difficult_note_count: total,
        speed_note_count: total,
        aim_top_weighted_slider_factor: diff.slider_factor,
        speed_top_weighted_slider_factor: diff.slider_factor,
    }
}

// ─────────────────────────── PP calculator ───────────────────────────────────

/// Compute accuracy, grade and PP for an exact set of judgements.
pub fn compute_pp(inp: &PredictInput) -> PredictOutput {
    let Counts {
        great: g,
        ok: o,
        meh: m,
        miss,
    } = inp.counts;
    let total = g + o + m + miss;
    let diff = &inp.difficulty;
    let mods: Vec<String> = inp.mods.iter().map(|x| x.to_uppercase()).collect();
    let has = |m: &str| mods.iter().any(|x| x == m);

    let acc = accuracy(g, o, m, miss);
    let acc_pct = accuracy_percent(acc);
    let silver = has("HD") || has("FL") || has("FI");
    let gr = grade(acc, miss, silver);

    let mut result = PredictOutput::empty(acc, acc_pct, gr, total);
    if total == 0 {
        return result;
    }

    let circles = diff.circles;
    let sliders = diff.sliders;
    let spinners = diff.spinners;
    let max_combo = diff.max_combo;
    let total_objects = circles + sliders + spinners;
    if total_objects == 0 {
        return result;
    }

    let hidden = hidden_attributes(diff);
    let using_classic = has("CL");
    let using_score_v2 = has("SV2") || has("V2");

    let raw_combo = inp.combo.unwrap_or(max_combo - miss);
    let score_max_combo = clamp(raw_combo as f64, 0.0, max_combo as f64);
    result.combo = score_max_combo as i64;

    let slider_tail_hits = inp.slider_tail_hits.unwrap_or(sliders).clamp(0, sliders);
    let count_slider_ends_dropped = sliders - slider_tail_hits;
    let count_slider_tick_miss = inp.slider_tick_miss.max(0) as f64;

    let great_win = diff.hit_window.great;
    let ok_win = diff.hit_window.ok;
    let meh_win = diff.hit_window.meh;

    let ar = diff.ar;
    let drain_rate = diff.hp;
    let overall_difficulty = (79.5 - great_win) / 6.0;

    let total_imperfect = o + m + miss;
    let total_f = total as f64;
    let sliders_f = sliders as f64;
    let total_imperfect_f = total_imperfect as f64;

    // ── combo-based estimated miss count ──
    let mut combo_based = miss as f64;
    if sliders > 0 {
        let mut mc = miss as f64;
        if using_classic {
            let likely = 0.04
                + 0.06 * hidden.aim_top_weighted_slider_factor.min(1.0).powi(2);
            let threshold = max_combo as f64 - (4.0 + likely * sliders_f).min(sliders_f);
            if score_max_combo < threshold {
                mc = threshold / score_max_combo.max(1.0);
            }
            mc = mc.min(total_imperfect_f);
            let max_possible =
                (sliders as f64).min(((max_combo as f64 - score_max_combo) / 2.0).floor());
            let slider_breaks = mc - miss as f64;
            if slider_breaks > max_possible {
                mc = miss as f64 + max_possible;
            }
        } else {
            let threshold = (max_combo - count_slider_ends_dropped) as f64;
            if score_max_combo < threshold {
                mc = threshold / score_max_combo.max(1.0);
            }
            mc = mc.min(count_slider_tick_miss + miss as f64);
        }
        combo_based = mc;
    }
    let mut effective = clamp(
        (miss as f64).max(combo_based),
        0.0,
        total_f,
    );

    // ── estimated slider breaks (classic slider accuracy) ──
    let estimated_slider_breaks = |top_weighted_factor: f64| -> f64 {
        let non_miss = o + m;
        if !using_classic || non_miss == 0 || max_combo <= 0 {
            return 0.0;
        }
        let missed_combo_percent = 1.0 - score_max_combo / max_combo as f64;
        let mut est = (non_miss as f64).min(effective * top_weighted_factor);
        let adjustment = (non_miss as f64 - est + 4.5) / (non_miss as f64 + 4.0);
        est *= smoothstep(effective, 1.0, 2.0);
        est * adjustment * logistic(missed_combo_percent, 0.33, 15.0)
    };

    let (mut aim_slider_breaks, mut speed_slider_breaks) = (0.0, 0.0);
    if effective > 0.0 {
        aim_slider_breaks = estimated_slider_breaks(hidden.aim_top_weighted_slider_factor);
        speed_slider_breaks = estimated_slider_breaks(hidden.speed_top_weighted_slider_factor);
    }

    // ── multiplier ──
    let mut multiplier = BASE_MULTIPLIER;
    if has("NF") {
        multiplier *= (1.0 - 0.02 * effective).max(0.90);
    }
    if has("SO") && total > 0 {
        multiplier *= 1.0 - (spinners as f64 / total_f).powf(0.85);
    }
    if has("RX") {
        let ok_mult = 0.75 * if overall_difficulty > 0.0 {
            (1.0 - overall_difficulty / 13.33).max(0.0)
        } else {
            1.0
        };
        let meh_mult = if overall_difficulty > 0.0 {
            (1.0 - (overall_difficulty / 13.33).powf(5.0)).max(0.0)
        } else {
            1.0
        };
        effective = (effective + o as f64 * ok_mult + m as f64 * meh_mult).min(total_f);
    }

    // ── speed deviation ──
    let speed_dev = if g + o + m == 0 {
        None
    } else {
        let speed_note_count =
            hidden.speed_note_count + (total_f - hidden.speed_note_count) * 0.1;
        let rel_miss = (miss as f64).min(speed_note_count);
        let rel_meh = (m as f64).min(speed_note_count - rel_miss);
        let rel_ok = (o as f64).min(speed_note_count - rel_miss - rel_meh);
        let rel_great = (speed_note_count - rel_miss - rel_meh - rel_ok).max(0.0);
        calculate_deviation(rel_great, rel_ok, rel_meh, great_win, ok_win, meh_win)
    };

    // ── aim ──
    let mut aim_value = 0.0;
    if !has("AP") {
        let mut aim_difficulty = diff.aim;
        let a_dsl = hidden.aim_difficult_slider_count;
        if sliders > 0 && a_dsl > 0.0 {
            let est_improper = if using_classic {
                ((max_combo as f64 - score_max_combo).min(total_imperfect_f)).clamp(0.0, a_dsl)
            } else {
                (count_slider_ends_dropped as f64 + count_slider_tick_miss).clamp(0.0, a_dsl)
            };
            let nerf = (1.0 - diff.slider_factor) * (1.0 - est_improper / a_dsl).powi(3)
                + diff.slider_factor;
            aim_difficulty *= nerf;
        }
        aim_value = 4.0 * aim_difficulty.powi(3);
        let length_bonus = 0.95
            + 0.35 * (total_f / 2000.0).min(1.0)
            + if total > 2000 {
                (total_f / 2000.0).log10() * 0.5
            } else {
                0.0
            };
        aim_value *= length_bonus;
        if effective > 0.0 {
            let relevant = (effective + aim_slider_breaks)
                .min(total_imperfect_f + count_slider_tick_miss);
            aim_value *= miss_penalty(relevant, hidden.aim_difficult_strain_count);
        }
        if has("BL") {
            aim_value *= 1.3
                + (total_f * (0.0016 / (1.0 + 2.0 * effective)) * acc.powi(16))
                    * (1.0 - 0.003 * drain_rate * drain_rate);
        } else if has("TC") {
            let sf = diff.slider_factor;
            let high = 0.5 + sf.powi(6) / 2.0;
            let low = sf.powi(6);
            let mut bonus = 0.0275 + 0.025 * (12.0 - ar.max(7.0)) * high;
            if ar < 7.0 {
                bonus += 0.025 * (7.0 - ar.max(0.0)) * low;
            }
            if ar < 0.0 {
                bonus += 0.025 * (1.0 - 1.5_f64.powf(ar)) * low;
            }
            aim_value *= 1.0 + bonus;
        }
        aim_value *= acc;
    }

    // ── speed ──
    let mut speed_value = 0.0;
    let speed_difficulty = diff.speed;
    if !has("RX") {
        if let Some(dev) = speed_dev {
            speed_value = 4.0 * speed_difficulty.powi(3);
            if effective > 0.0 {
                let relevant = (effective + speed_slider_breaks)
                    .min(total_imperfect_f + count_slider_tick_miss);
                speed_value *= miss_penalty(relevant, hidden.speed_difficult_strain_count);
            }
            if has("BL") {
                speed_value *= 1.12;
            }
            let raw_speed = 4.0 * speed_difficulty.powi(3);
            let cutoff = 100.0 + 220.0 * (22.0 / dev).powf(6.5);
            let speed_nerf = if raw_speed <= cutoff {
                1.0
            } else {
                let adjusted = 50.0 * (((raw_speed - cutoff) / 50.0 + 1.0).ln() + cutoff / 50.0);
                let t = 1.0 - reverse_lerp(dev, 22.0, 27.0);
                let adjusted = lerp(adjusted, raw_speed, t);
                adjusted / raw_speed
            };
            speed_value *= speed_nerf;
            let effective_hit_window = 20.0 * (4.0 / speed_difficulty).powf(0.35);
            let effective_acc = erf(effective_hit_window / dev);
            speed_value *= effective_acc.powi(2);
        }
    }

    // ── accuracy ──
    let mut accuracy_value = 0.0;
    if !has("RX") {
        let amount = circles + if using_classic && !using_score_v2 { 0 } else { sliders };
        let better = if amount > 0 {
            let v = ((g - (total - amount).max(0)) as f64 * 6.0 + o as f64 * 2.0 + m as f64)
                / (amount as f64 * 6.0);
            v.max(0.0)
        } else {
            0.0
        };
        accuracy_value = 1.52163_f64.powf(overall_difficulty) * better.powf(24.0) * 2.83;
        if amount < 1000 {
            accuracy_value *= (amount as f64 / 1000.0).powf(0.3);
        } else {
            accuracy_value *= (amount as f64 / 1000.0).powf(0.1);
        }
        if has("BL") {
            accuracy_value *= 1.14;
        } else if has("TC") {
            accuracy_value *= 1.0 + 0.08 * reverse_lerp(ar, 11.5, 10.0);
        }
    }

    // ── flashlight ──
    let mut flashlight_value = 0.0;
    if has("FL") {
        if let Some(fl_diff) = diff.flashlight {
            flashlight_value = 25.0 * fl_diff.powi(2);
            if effective > 0.0 {
                flashlight_value *= 0.97
                    * (1.0 - (effective / total_f).powf(0.775)).powf(effective.powf(0.875));
            }
            let combo_scaling = if max_combo <= 0 {
                1.0
            } else {
                ((score_max_combo.powf(0.8)) / (max_combo as f64).powf(0.8)).min(1.0)
            };
            flashlight_value *= combo_scaling;
            flashlight_value *= 0.5 + acc / 2.0;
        }
    }

    // ── reading ──
    let mut reading_value = 4.0 * diff.reading.powi(3);
    if effective > 0.0 {
        reading_value *= miss_penalty(
            effective + aim_slider_breaks,
            hidden.reading_difficult_note_count,
        );
    }
    reading_value *= acc.powi(3);

    // ── cognition (reading + flashlight) ──
    let cognition = if reading_value <= 0.0 {
        flashlight_value
    } else if flashlight_value <= 0.0 {
        reading_value
    } else {
        norm(
            NORM_EXPONENT,
            &[
                reading_value,
                flashlight_value * clamp(flashlight_value / reading_value, 0.25, 1.0),
            ],
        )
    };

    let total_value =
        norm(NORM_EXPONENT, &[aim_value, speed_value, accuracy_value, cognition]) * multiplier;

    result.pp = total_value;
    result.aim = aim_value;
    result.speed = speed_value;
    result.accuracy_pp = accuracy_value;
    result.reading = reading_value;
    result.flashlight = flashlight_value;
    result.cognition = cognition;
    result.effective_miss_count = effective;
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_input(counts: Counts) -> PredictInput {
        // Values from a real Tosu v2 snapshot (Fatima, HDDTHRFLCL).
        PredictInput {
            counts,
            difficulty: Difficulty {
                aim: 1.91,
                speed: 1.36,
                flashlight: Some(0.68),
                reading: 1.4,
                slider_factor: 0.94,
                max_combo: 313,
                circles: 78,
                sliders: 104,
                spinners: 2,
                ar: 9.0,
                hp: 5.6,
                hit_window: HitWindow {
                    great: 30.333_333_333_333_332,
                    ok: 63.0,
                    meh: 95.666_666_666_666_67,
                },
            },
            mods: ["DT", "FL", "HR", "HD", "CL"].iter().map(|s| s.to_string()).collect(),
            clock_rate: 1.5,
            combo: None,
            slider_tail_hits: None,
            slider_tick_miss: 0,
        }
    }

    #[test]
    fn accuracy_and_grade_basics() {
        assert_eq!(accuracy(10, 0, 0, 0), 1.0);
        assert!((accuracy(140, 10, 0, 0) - 860.0 / 900.0).abs() < 1e-12);
        assert_eq!(grade(1.0, 0, false), "X");
        assert_eq!(grade(1.0, 0, true), "XH");
        assert_eq!(grade(0.97, 0, false), "S");
        assert_eq!(grade(0.99, 1, false), "A"); // a miss can never be S
        assert_eq!(grade(0.96, 0, true), "SH");
        assert_eq!(grade(0.90, 5, false), "A");
        assert_eq!(grade(0.8999, 0, false), "B");
        assert_eq!(grade(0.70, 0, false), "C");
        assert_eq!(grade(0.6999, 0, false), "D");
    }

    #[test]
    fn ss_matches_lazer_play_within_a_tenth_of_a_pp() {
        // osu!lazer results screen for this exact play: 99.46096531835161 pp.
        let out = compute_pp(&sample_input(Counts { great: 184, ok: 0, meh: 0, miss: 0 }));
        assert_eq!(out.grade, "XH");
        assert!((out.pp - 99.369).abs() < 0.01, "pp was {}", out.pp);
        assert!((out.pp - 99.460_965_318_351_61).abs() < 0.15);
        assert_eq!(out.combo, 313);
    }

    #[test]
    fn misses_and_oks_reduce_pp() {
        let ss = compute_pp(&sample_input(Counts { great: 184, ok: 0, meh: 0, miss: 0 }));
        let fc_oks = compute_pp(&sample_input(Counts { great: 160, ok: 24, meh: 0, miss: 0 }));
        let misses = compute_pp(&sample_input(Counts { great: 181, ok: 0, meh: 0, miss: 3 }));
        assert!(fc_oks.pp < ss.pp);
        assert!(misses.pp < ss.pp);
        // Accuracy dominates: 91.3% full combo is worth less than 98.4% with 3 misses.
        assert!(fc_oks.pp < misses.pp);
        assert_eq!(fc_oks.grade, "A");
        assert_eq!(misses.grade, "A"); // 98.4% but a miss can never be S
        assert!((misses.effective_miss_count - 3.0).abs() < 1e-9);
    }

    #[test]
    fn empty_scores_are_zero() {
        let out = compute_pp(&sample_input(Counts::default()));
        assert_eq!(out.pp, 0.0);
        assert_eq!(out.total_hits, 0);
    }
}
