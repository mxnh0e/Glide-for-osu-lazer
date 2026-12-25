//! Target-count normalisation and hit planning for osu!taiko.
//!
//! A taiko play is described by three counts: Great (300), Ok (150) and Miss.
//! Every Hit object contributes one judgement slot; strong (big) notes add a
//! bonus hit but count once. Drum rolls and swells carry bonus ticks only and
//! never change accuracy, so they are always played at full speed.
//!
//! Users enter the Great/Ok/Miss counts they want; every unassigned slot is
//! filled as a Great. `build_plan` spreads the requested Oks and Misses over
//! the Hit objects with a seeded shuffle, so a target run looks natural.

use crate::rng::SplitMix64;
use crate::taiko::osu::{TaikoBeatmap, TaikoObject};
use crate::taiko::pp::Counts;
use serde::{Deserialize, Serialize};

// ─────────────────────────── Hit marks ───────────────────────────────────────

/// What the bot should do with one Hit object.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum HitMark {
    Great,
    Ok,
    Miss,
}

impl HitMark {
    pub fn code(self) -> char {
        match self {
            HitMark::Great => 'G',
            HitMark::Ok => 'O',
            HitMark::Miss => 'X',
        }
    }

    pub fn from_code(c: char) -> Option<Self> {
        match c.to_ascii_uppercase() {
            'G' => Some(HitMark::Great),
            'O' => Some(HitMark::Ok),
            'X' => Some(HitMark::Miss),
            _ => None,
        }
    }
}

// ─────────────────────────── Normalisation ───────────────────────────────────

#[derive(Clone, Debug, Default)]
pub struct NormalizeOutput {
    pub valid: bool,
    pub error: Option<String>,
    pub requested: Counts,
    /// Total judgement slots (one per hit object).
    pub total: i64,
    /// Filled counts: Miss = requested, Ok = requested, Great = the rest.
    pub great: i64,
    pub ok: i64,
    pub miss: i64,
}

impl NormalizeOutput {
    pub fn filled(&self) -> Counts {
        Counts {
            great: self.great,
            ok: self.ok,
            miss: self.miss,
        }
    }
}

/// Validate requested counts against the number of judgement slots and fill
/// the remaining slots with Greats.
pub fn normalize_counts(requested: Counts, total: i64) -> NormalizeOutput {
    let mut out = NormalizeOutput {
        requested,
        total,
        ..Default::default()
    };
    if requested.great < 0 || requested.ok < 0 || requested.miss < 0 {
        out.error = Some("negative count".to_owned());
        return out;
    }
    if total <= 0 {
        out.error = Some("no judgement slots".to_owned());
        return out;
    }
    if requested.total() > total {
        out.error = Some("counts exceed judgement count".to_owned());
        return out;
    }
    out.valid = true;
    out.miss = requested.miss;
    out.ok = requested.ok;
    out.great = total - requested.ok - requested.miss;
    out
}

/// Normalise using the beatmap's own object counts.
pub fn normalize_for_beatmap(requested: Counts, bm: &TaikoBeatmap) -> NormalizeOutput {
    normalize_counts(requested, bm.judgement_slots() as i64)
}

// ─────────────────────────── Planner ─────────────────────────────────────────

#[derive(Clone, Debug, Default)]
pub struct PlanOutput {
    pub ok: bool,
    pub error: Option<String>,
    /// Counts the plan actually produces (aligned with the object slots).
    pub counts: Option<Counts>,
    /// One mark per object (aligned with the input slice). Non-hit objects
    /// always carry Great, which the bot ignores.
    pub marks: Vec<HitMark>,
    pub warnings: Vec<String>,
}

/// Spread the requested Ok / Miss counts over the Hit objects.
///
/// `counts` should be the *filled* counts (sum == total slots). Each Hit
/// object is one slot; if the requested numbers do not match the playable
/// objects (for example the map file could not be converted), the remainder
/// falls back to Great and is reported in `warnings`.
pub fn build_plan(objects: &[TaikoObject], counts: Counts, seed: u64) -> PlanOutput {
    let mut out = PlanOutput {
        ok: true,
        marks: vec![HitMark::Great; objects.len()],
        ..Default::default()
    };
    let mut hits: Vec<usize> = objects
        .iter()
        .enumerate()
        .filter(|(_, o)| o.is_hit())
        .map(|(i, _)| i)
        .collect();
    let mut rng = SplitMix64::new(seed | 1);
    // Fisher-Yates shuffle so the imperfect notes are spread over the map.
    for i in (1..hits.len()).rev() {
        let j = rng.below(i + 1);
        hits.swap(i, j);
    }
    let objects_ref = objects;
    let slots_of = |idx: usize| objects_ref[idx].judgement_slots() as i64;

    let mut miss_left = counts.miss.max(0);
    for &idx in &hits {
        if miss_left <= 0 {
            break;
        }
        let slots = slots_of(idx);
        if slots <= miss_left {
            out.marks[idx] = HitMark::Miss;
            miss_left -= slots;
        }
    }
    let mut ok_left = counts.ok.max(0);
    for &idx in &hits {
        if ok_left <= 0 {
            break;
        }
        if out.marks[idx] != HitMark::Great {
            continue;
        }
        let slots = slots_of(idx);
        if slots <= ok_left {
            out.marks[idx] = HitMark::Ok;
            ok_left -= slots;
        }
    }

    let total_slots: i64 = objects.iter().map(|o| o.judgement_slots() as i64).sum();
    let mut ok = 0i64;
    let mut miss = 0i64;
    for (i, m) in out.marks.iter().enumerate() {
        match m {
            HitMark::Ok => ok += slots_of(i),
            HitMark::Miss => miss += slots_of(i),
            HitMark::Great => {}
        }
    }
    let great = (total_slots - ok - miss).max(0);
    if miss_left > 0 || ok_left > 0 {
        out.warnings.push(format!(
            "could not place {} Ok and {} Miss judgements; fell back to Great",
            ok_left, miss_left
        ));
    }
    if total_slots != counts.total() {
        out.warnings.push(format!(
            "the map has {} judgement slots but the target counts add up to {}",
            total_slots,
            counts.total()
        ));
    }
    out.counts = Some(Counts { great, ok, miss });
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::taiko::osu::TaikoKind;

    fn hit(t: i64, strong: bool) -> TaikoObject {
        TaikoObject {
            time_ms: t,
            end_time_ms: t,
            kind: TaikoKind::Hit,
            is_kat: false,
            is_strong: strong,
        }
    }

    fn roll(t: i64, e: i64) -> TaikoObject {
        TaikoObject {
            time_ms: t,
            end_time_ms: e,
            kind: TaikoKind::DrumRoll,
            is_kat: false,
            is_strong: false,
        }
    }

    #[test]
    fn normalizes_and_fills_with_greats() {
        let n = normalize_counts(
            Counts {
                great: 0,
                ok: 10,
                miss: 5,
            },
            100,
        );
        assert!(n.valid);
        assert_eq!(n.filled(), Counts { great: 85, ok: 10, miss: 5 });
        let bad = normalize_counts(
            Counts {
                great: 0,
                ok: 60,
                miss: 50,
            },
            100,
        );
        assert!(!bad.valid);
        assert_eq!(bad.error.as_deref(), Some("counts exceed judgement count"));
        let zero = normalize_counts(Counts::default(), 0);
        assert!(!zero.valid);
        assert_eq!(zero.error.as_deref(), Some("no judgement slots"));
    }

    #[test]
    fn perfect_plan_is_all_great() {
        let objs = vec![hit(1000, false), roll(2000, 3000), hit(4000, true)];
        // Two hit objects -> two judgement slots (the drum roll is bonus only).
        let out = build_plan(&objs, Counts { great: 2, ok: 0, miss: 0 }, 7);
        assert!(out.ok);
        assert_eq!(out.marks, vec![HitMark::Great; 3]);
        assert_eq!(out.counts, Some(Counts { great: 2, ok: 0, miss: 0 }));
        assert!(out.warnings.is_empty());
    }

    #[test]
    fn plan_places_ok_and_miss_on_hits_only() {
        let mut objs = vec![roll(500, 900)];
        for i in 0..20 {
            objs.push(hit(1000 + i * 100, false));
        }
        let counts = Counts {
            great: 15,
            ok: 3,
            miss: 2,
        };
        let out = build_plan(&objs, counts, 42);
        assert_eq!(out.counts, Some(counts));
        assert_eq!(out.marks[0], HitMark::Great, "drum roll stays Great");
        let miss = out.marks.iter().filter(|m| **m == HitMark::Miss).count();
        let ok = out.marks.iter().filter(|m| **m == HitMark::Ok).count();
        assert_eq!(miss, 2);
        assert_eq!(ok, 3);
        // Same seed -> same plan; different seed -> likely different positions.
        let again = build_plan(&objs, counts, 42);
        assert_eq!(again.marks, out.marks);
    }

    #[test]
    fn strong_hits_count_as_one_slot() {
        // Strong (big) notes add a bonus hit but are one accuracy judgement.
        let objs = vec![hit(1000, true), hit(2000, false), hit(3000, false)];
        assert!(objs[0].is_strong);
        assert_eq!(objs[0].judgement_slots(), 1);
        let out = build_plan(
            &objs,
            Counts {
                great: 1,
                ok: 0,
                miss: 2,
            },
            1,
        );
        assert_eq!(out.counts, Some(Counts { great: 1, ok: 0, miss: 2 }));
        assert_eq!(out.marks.iter().filter(|m| **m == HitMark::Miss).count(), 2);
        assert!(out.warnings.is_empty(), "{:?}", out.warnings);
        // Asking for more misses than there are hits leaves a warning and
        // falls back to Great for the part that cannot be placed.
        let unplaceable = build_plan(
            &objs,
            Counts {
                great: 0,
                ok: 0,
                miss: 4,
            },
            1,
        );
        assert_eq!(unplaceable.counts, Some(Counts { great: 0, ok: 0, miss: 3 }));
        assert!(!unplaceable.warnings.is_empty());
    }
}
