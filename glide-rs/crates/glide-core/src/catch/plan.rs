//! Target-count normalisation and catch play plan.
//!
//! Catch judgement model (all objects are judged, unfilled fields auto-fill to
//! their natural best):
//!
//! * every fruit caught is a `Great` (300);
//! * every droplet caught is an `Ok` (100);
//! * every tiny droplet caught is a `Meh` (50);
//! * a missed fruit or droplet is a `Miss` (breaks combo); tiny droplets that
//!   are not caught are tracked separately as `katu` (they lower accuracy but
//!   are not shown as "Miss").
//!
//! Requested counts are the final result counts. Missing fruits/droplets that
//! are not caught become misses, so `great + miss_fruits = fruits` and
//! `ok + miss_droplets = droplets` always hold. Misses stated by the user are
//! taken from fruits first, then from droplets.

use crate::catch::osu::{CatchKind, CatchObject};
use crate::catch::pp::{Counts, ObjectTotals};
use crate::rng::SplitMix64;
use serde::{Deserialize, Serialize};

// ─────────────────────────── Normalisation ───────────────────────────────────

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct NormalizeInput {
    pub counts: Counts,
    /// Which fields were typed in the UI (index 0 great, 1 ok, 2 meh, 3 miss).
    /// Fields that were left blank auto-fill to their natural maximum.
    pub specified: [bool; 4],
    pub totals: ObjectTotals,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct NormalizeOutput {
    pub valid: bool,
    pub error: Option<String>,
    /// Counts exactly as requested.
    pub requested: Counts,
    /// Counts actually played (after auto-fill).
    pub counts: Counts,
    /// Tiny droplets that are skipped (not caught).
    pub katu: i64,
    /// All judgeable objects.
    pub total: i64,
    pub fruits: i64,
    pub droplets: i64,
    pub tiny: i64,
}

/// Validate the requested counts against the map's objects and auto-fill the
/// blank fields.
pub fn normalize_counts(inp: &NormalizeInput) -> NormalizeOutput {
    let nf = inp.totals.fruits.max(0);
    let nd = inp.totals.droplets.max(0);
    let nt = inp.totals.tiny.max(0);
    let total = nf + nd + nt;
    let req = inp.counts;
    let mut out = NormalizeOutput {
        requested: req,
        fruits: nf,
        droplets: nd,
        tiny: nt,
        total,
        ..Default::default()
    };
    if req.any_negative() {
        out.error = Some("negative count".to_owned());
        return out;
    }
    if total <= 0 {
        out.error = Some("no objects".to_owned());
        return out;
    }
    let [sg, so, sm, _sx] = inp.specified;

    if req.miss > nf + nd {
        out.error = Some("miss exceeds fruits and droplets".to_owned());
        return out;
    }
    if req.great > nf {
        out.error = Some("great exceeds fruits".to_owned());
        return out;
    }
    if req.ok > nd {
        out.error = Some("ok exceeds droplets".to_owned());
        return out;
    }
    if req.meh > nt {
        out.error = Some("meh exceeds tiny droplets".to_owned());
        return out;
    }

    // Misses come from fruits first, then from droplets.
    let xf = req.miss.min(nf);
    let xd = (req.miss - xf).min(nd);

    if sg && req.great > nf - xf {
        out.error = Some("great and miss exceed fruits".to_owned());
        return out;
    }
    if so && req.ok > nd - xd {
        out.error = Some("ok and miss exceed droplets".to_owned());
        return out;
    }

    let great_eff = if sg { req.great } else { nf - xf };
    let ok_eff = if so { req.ok } else { nd - xd };
    let meh_eff = if sm { req.meh } else { nt };
    // Any fruit/droplet that is neither caught nor already counted as a
    // requested miss is a miss too.
    let extra_f = (nf - xf - great_eff).max(0);
    let extra_d = (nd - xd - ok_eff).max(0);
    let miss_eff = xf + xd + extra_f + extra_d;

    out.counts = Counts {
        great: great_eff,
        ok: ok_eff,
        meh: meh_eff,
        miss: miss_eff,
    };
    out.katu = (nt - meh_eff).max(0);
    out.valid = true;
    out
}

/// The counts actually played after auto-fill.
pub fn filled_counts(norm: &NormalizeOutput) -> Counts {
    norm.counts
}

// ─────────────────────────── Planner ─────────────────────────────────────────

/// What the bot does with one catch object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CatchMark {
    /// Move to the object and catch it.
    Play,
    /// Stay away: the fruit / droplet is missed.
    SkipMiss,
    /// Stay away: the tiny droplet is not caught (katu).
    SkipTiny,
}

#[derive(Clone, Debug, Default)]
pub struct PlanOutput {
    pub ok: bool,
    pub error: Option<String>,
    /// One mark per object (same order as the input objects).
    pub marks: Vec<CatchMark>,
    /// Counts the plan produces (miss derived from the objects themselves).
    pub counts: Option<Counts>,
    pub katu: i64,
}

/// Pick which objects to skip for the given (already filled) counts.
/// Skipped objects are spread evenly with a seeded shuffle.
pub fn build_plan(objects: &[CatchObject], counts: Counts, seed: u64) -> PlanOutput {
    let nf = objects.iter().filter(|o| o.kind == CatchKind::Fruit).count() as i64;
    let nd = objects.iter().filter(|o| o.kind == CatchKind::Droplet).count() as i64;
    let nt = objects.iter().filter(|o| o.kind == CatchKind::TinyDroplet).count() as i64;
    if objects.is_empty() {
        return PlanOutput {
            ok: false,
            error: Some("no objects".to_owned()),
            ..Default::default()
        };
    }
    if counts.any_negative() || counts.great > nf || counts.ok > nd || counts.meh > nt {
        return PlanOutput {
            ok: false,
            error: Some("counts do not match the beatmap objects".to_owned()),
            ..Default::default()
        };
    }
    let skip_f = (nf - counts.great) as usize;
    let skip_d = (nd - counts.ok) as usize;
    let skip_t = (nt - counts.meh) as usize;

    let mut rng = SplitMix64::new(seed ^ 0x4341_5443_482D_504C);
    let mut marks: Vec<CatchMark> = vec![CatchMark::Play; objects.len()];

    let mut pick_skips = |kind: CatchKind, count: usize, mark: CatchMark| {
        if count == 0 {
            return;
        }
        let mut idx: Vec<usize> = objects
            .iter()
            .enumerate()
            .filter(|(_, o)| o.kind == kind)
            .map(|(i, _)| i)
            .collect();
        // Fisher-Yates with the shared deterministic RNG.
        for i in (1..idx.len()).rev() {
            let j = rng.below(i + 1);
            idx.swap(i, j);
        }
        for &i in idx.iter().take(count) {
            marks[i] = mark;
        }
    };
    pick_skips(CatchKind::Fruit, skip_f, CatchMark::SkipMiss);
    pick_skips(CatchKind::Droplet, skip_d, CatchMark::SkipMiss);
    pick_skips(CatchKind::TinyDroplet, skip_t, CatchMark::SkipTiny);

    let mut katu = 0i64;
    for (o, m) in objects.iter().zip(marks.iter()) {
        if o.kind == CatchKind::TinyDroplet && *m != CatchMark::Play {
            katu += 1;
        }
    }
    let miss = (nf - counts.great) + (nd - counts.ok);
    PlanOutput {
        ok: true,
        error: None,
        marks,
        counts: Some(Counts {
            great: counts.great,
            ok: counts.ok,
            meh: counts.meh,
            miss,
        }),
        katu,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn totals(fruits: i64, droplets: i64, tiny: i64) -> ObjectTotals {
        ObjectTotals {
            fruits,
            droplets,
            tiny,
        }
    }

    fn norm(great: i64, ok: i64, meh: i64, miss: i64, specified: [bool; 4]) -> NormalizeOutput {
        normalize_counts(&NormalizeInput {
            counts: Counts {
                great,
                ok,
                meh,
                miss,
            },
            specified,
            totals: totals(367, 3, 209),
        })
    }

    #[test]
    fn blank_input_is_the_perfect_run() {
        let out = norm(0, 0, 0, 0, [false; 4]);
        assert!(out.valid);
        assert_eq!(
            out.counts,
            Counts {
                great: 367,
                ok: 3,
                meh: 209,
                miss: 0
            }
        );
        assert_eq!(out.katu, 0);
    }

    #[test]
    fn miss_only_takes_fruits_first() {
        let out = norm(0, 0, 0, 10, [false, false, false, true]);
        assert!(out.valid);
        assert_eq!(
            out.counts,
            Counts {
                great: 357,
                ok: 3,
                meh: 209,
                miss: 10
            }
        );
        assert_eq!(out.katu, 0);
    }

    #[test]
    fn great_only_means_the_rest_of_the_fruits_are_missed() {
        let out = norm(100, 0, 0, 0, [true, false, false, false]);
        assert!(out.valid);
        assert_eq!(out.counts.great, 100);
        assert_eq!(out.counts.ok, 3);
        assert_eq!(out.counts.meh, 209);
        assert_eq!(out.counts.miss, 267);
    }

    #[test]
    fn great_plus_miss_must_fit_the_fruits() {
        let ok = norm(357, 0, 0, 10, [true, false, false, true]);
        assert!(ok.valid);
        assert_eq!(ok.counts.great, 357);
        assert_eq!(ok.counts.miss, 10);
        let bad = norm(360, 0, 0, 10, [true, false, false, true]);
        assert!(!bad.valid);
        assert_eq!(bad.error.as_deref(), Some("great and miss exceed fruits"));
    }

    #[test]
    fn caps_are_enforced() {
        assert!(!norm(368, 0, 0, 0, [true, false, false, false]).valid);
        assert!(!norm(0, 4, 0, 0, [false, true, false, false]).valid);
        assert!(!norm(0, 0, 210, 0, [false, false, true, false]).valid);
        assert!(!norm(0, 0, 0, 371, [false, false, false, true]).valid);
        let all_missed = norm(0, 0, 0, 370, [false, false, false, true]);
        assert!(all_missed.valid);
        assert_eq!(all_missed.counts.great, 0);
        assert_eq!(all_missed.counts.ok, 0);
        assert_eq!(all_missed.counts.miss, 370);
        assert_eq!(all_missed.katu, 0);
    }

    #[test]
    fn ok_zero_means_all_droplets_missed() {
        let out = norm(0, 0, 0, 0, [false, true, false, false]);
        assert!(out.valid);
        assert_eq!(out.counts.great, 367);
        assert_eq!(out.counts.ok, 0);
        assert_eq!(out.counts.miss, 3);
    }

    #[test]
    fn meh_below_max_skips_tiny_droplets_without_misses() {
        let out = norm(0, 0, 200, 0, [false, false, true, false]);
        assert!(out.valid);
        assert_eq!(out.counts.meh, 200);
        assert_eq!(out.katu, 9);
        assert_eq!(out.counts.miss, 0);
        assert_eq!(out.counts.great, 367);
    }

    #[test]
    fn plan_marks_match_counts_and_are_deterministic() {
        let mut objs = Vec::new();
        for i in 0..10 {
            objs.push(CatchObject {
                time_ms: 1000 + i * 100,
                x: 100.0 + i as f64 * 10.0,
                kind: CatchKind::Fruit,
            });
        }
        for i in 0..4 {
            objs.push(CatchObject {
                time_ms: 1050 + i * 200,
                x: 200.0,
                kind: CatchKind::Droplet,
            });
        }
        for i in 0..8 {
            objs.push(CatchObject {
                time_ms: 1060 + i * 90,
                x: 220.0,
                kind: CatchKind::TinyDroplet,
            });
        }
        let counts = Counts {
            great: 7,
            ok: 3,
            meh: 6,
            miss: 3,
        };
        let a = build_plan(&objs, counts, 42);
        let b = build_plan(&objs, counts, 42);
        assert!(a.ok, "{:?}", a.error);
        assert_eq!(a.marks, b.marks);
        assert_eq!(a.marks.len(), objs.len());
        let fruit_skips = objs
            .iter()
            .zip(&a.marks)
            .filter(|(o, m)| o.kind == CatchKind::Fruit && **m == CatchMark::SkipMiss)
            .count();
        let drop_skips = objs
            .iter()
            .zip(&a.marks)
            .filter(|(o, m)| o.kind == CatchKind::Droplet && **m == CatchMark::SkipMiss)
            .count();
        let tiny_skips = objs
            .iter()
            .zip(&a.marks)
            .filter(|(o, m)| o.kind == CatchKind::TinyDroplet && **m == CatchMark::SkipTiny)
            .count();
        assert_eq!(fruit_skips, 3);
        assert_eq!(drop_skips, 1);
        assert_eq!(tiny_skips, 2);
        assert_eq!(a.katu, 2);
        assert_eq!(
            a.counts,
            Some(Counts {
                great: 7,
                ok: 3,
                meh: 6,
                miss: 4
            })
        );
    }

    #[test]
    fn plan_rejects_impossible_counts() {
        let objs = vec![CatchObject {
            time_ms: 1000,
            x: 100.0,
            kind: CatchKind::Fruit,
        }];
        let out = build_plan(
            &objs,
            Counts {
                great: 2,
                ..Default::default()
            },
            1,
        );
        assert!(!out.ok);
    }
}
