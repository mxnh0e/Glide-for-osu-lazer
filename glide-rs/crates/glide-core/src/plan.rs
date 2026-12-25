//! Target counts: normalisation, validation and the per-object judgement plan.

use crate::pp::Counts;
use crate::rng::SplitMix64;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ObjectCounts {
    pub circles: i64,
    pub sliders: i64,
    pub spinners: i64,
}

impl ObjectCounts {
    pub fn total(&self) -> i64 {
        self.circles + self.sliders + self.spinners
    }

    /// Circles and sliders: the objects that can receive an Ok, Meh or Miss.
    pub fn eligible(&self) -> i64 {
        self.circles + self.sliders
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct NormalizeInput {
    pub counts: Counts,
    pub objects: ObjectCounts,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct NormalizeOutput {
    pub great: i64,
    pub ok: i64,
    pub meh: i64,
    pub miss: i64,
    /// Greats actually played: entered greats + the auto-filled remainder.
    pub total_great: i64,
    pub remaining: i64,
    pub total: i64,
    pub eligible: i64,
    pub requested: i64,
    pub valid: bool,
    pub error: Option<String>,
}

/// Fill unassigned objects with Greats and validate that the counts can be
/// produced exactly on this map.
pub fn normalize_counts(inp: &NormalizeInput) -> NormalizeOutput {
    let g = inp.counts.great;
    let o = inp.counts.ok;
    let m = inp.counts.meh;
    let miss = inp.counts.miss;
    let total = inp.objects.total();
    let eligible = inp.objects.eligible();
    let requested = g + o + m + miss;

    let err: Option<&str> = if g < 0 || o < 0 || m < 0 || miss < 0 {
        Some("negative count")
    } else if total <= 0 {
        Some("no objects")
    } else if requested > total {
        Some("counts exceed object count")
    } else if o + m > eligible {
        Some("ok+meh exceed non-spinner objects")
    } else {
        None
    };
    let remaining = if err.is_none() { (total - requested).max(0) } else { 0 };
    NormalizeOutput {
        great: g,
        ok: o,
        meh: m,
        miss,
        total_great: if err.is_none() { g + remaining } else { g },
        remaining,
        total,
        eligible,
        requested,
        valid: err.is_none(),
        error: err.map(str::to_string),
    }
}

// ─────────────────────────── Per-object plan ─────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Judgement {
    Great,
    Ok,
    Meh,
    Miss,
}

impl Judgement {
    pub fn as_code(self) -> &'static str {
        match self {
            Judgement::Great => "g",
            Judgement::Ok => "o",
            Judgement::Meh => "m",
            Judgement::Miss => "x",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PlanInput {
    /// One entry per object in time order: "c" circle, "s" slider, "p" spinner.
    pub objects: Vec<String>,
    pub counts: Counts,
    #[serde(default = "default_seed")]
    pub seed: u64,
}

fn default_seed() -> u64 {
    1
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PlanOutput {
    pub ok: bool,
    pub error: Option<String>,
    pub judgements: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub counts: Option<Counts>,
}

/// Pick `k` entries of `pool` (time order) spread evenly over it: pick `i`
/// sits near the centre of the `i`-th of `k` equal shares of the pool.
/// `jitter` is the largest allowed move as a fraction of the share
/// (0 = exact centres, 0.3 = up to 15 % of the share to either side).
fn spread_picks(rng: &mut SplitMix64, pool: &[usize], k: usize, jitter: f64) -> Vec<usize> {
    let n = pool.len();
    let mut chosen = Vec::with_capacity(k.min(n));
    if k == 0 || n == 0 {
        return chosen;
    }
    let k = k.min(n);
    let step = n as f64 / k as f64;
    let half = step * 0.5 * jitter.clamp(0.0, 0.8);
    let mut prev: Option<usize> = None;
    for i in 0..k {
        let centre = (i as f64 + 0.5) * step;
        let off = if half > 0.0 {
            (rng.unit() * 2.0 - 1.0) * half
        } else {
            0.0
        };
        let mut p = (centre + off - 0.5).round().clamp(0.0, (n - 1) as f64) as usize;
        // Leave room for the remaining picks and keep them in order.
        let last = n - (k - i);
        if p > last {
            p = last;
        }
        if let Some(pr) = prev {
            if p <= pr {
                p = pr + 1;
            }
        }
        prev = Some(p);
        chosen.push(pool[p]);
    }
    chosen
}

/// Build a deterministic per-object judgement list that produces exactly the
/// requested counts, spread evenly across the map: every non-Great slot sits
/// with even spacing over the objects that can take one (non-spinners), and
/// Ok / Meh / Miss are interleaved by their own even beats so each type is
/// spread evenly over the whole map too. A small seeded jitter avoids
/// identical runs. Deterministic for a given seed.
pub fn build_plan(objects: &[String], counts: Counts, seed: u64) -> PlanOutput {
    let total = objects.len();
    let circles = objects.iter().filter(|k| k.as_str() == "c").count() as i64;
    let sliders = objects.iter().filter(|k| k.as_str() == "s").count() as i64;
    let spinners = objects.iter().filter(|k| k.as_str() == "p").count() as i64;
    let object_counts = ObjectCounts {
        circles,
        sliders,
        spinners,
    };
    let norm = normalize_counts(&NormalizeInput {
        counts,
        objects: object_counts,
    });
    if !norm.valid {
        return PlanOutput {
            ok: false,
            error: norm.error,
            judgements: Vec::new(),
            counts: None,
        };
    }
    let _ = total;

    let mut rng = SplitMix64::new(seed);
    let mut labels = vec![Judgement::Great; objects.len()];

    // Non-spinner indices in time order (input order).
    let pool: Vec<usize> = objects
        .iter()
        .enumerate()
        .filter(|(_, k)| k.as_str() != "p")
        .map(|(i, _)| i)
        .collect();
    let ok = counts.ok.max(0) as usize;
    let meh = counts.meh.max(0) as usize;
    let miss = counts.miss.max(0) as usize;

    // Spinners only take misses once every non-spinner slot is needed for Ok/Meh.
    let non_spinner_miss = miss.min(pool.len().saturating_sub(ok + meh));
    let spinner_miss = miss - non_spinner_miss;

    // Every non-Great slot, evenly spread over the eligible objects, and the
    // types interleaved so Ok, Meh and Miss are each spread evenly over the
    // whole map. Every type has its own even beat over the slots (one event
    // every slots / count positions); the type whose next beat comes first
    // takes the slot. When two types fall on the same beat, one of them is
    // moved half a beat on, so they interleave instead of pairing up.
    let non_great = ok + meh + non_spinner_miss;
    let slots = spread_picks(&mut rng, &pool, non_great, 0.30);
    let n_i = non_great as f64;
    let count = [ok, meh, non_spinner_miss];
    let per = count.map(|c| if c > 0 { n_i / c as f64 } else { 0.0 });
    let mut picked = [0usize; 3];
    let mut due = [0.5 * per[0], 0.5 * per[1], 0.5 * per[2]];
    for &idx in &slots {
        let mut kind = 0usize;
        let mut best = f64::INFINITY;
        for k in 0..3 {
            if picked[k] < count[k] && due[k] < best - 1e-9 {
                best = due[k];
                kind = k;
            }
        }
        let chosen_due = due[kind];
        picked[kind] += 1;
        due[kind] += per[kind];
        for k in 0..3 {
            if k != kind && picked[k] < count[k] && (due[k] - chosen_due).abs() < 1e-9 {
                due[k] += 0.5 * per[k];
            }
        }
        labels[idx] = match kind {
            0 => Judgement::Ok,
            1 => Judgement::Meh,
            _ => Judgement::Miss,
        };
    }

    // Misses beyond the non-spinner capacity go on spinners, evenly.
    if spinner_miss > 0 {
        let spinner_indices: Vec<usize> = objects
            .iter()
            .enumerate()
            .filter(|(_, k)| k.as_str() == "p")
            .map(|(i, _)| i)
            .collect();
        for idx in spread_picks(&mut rng, &spinner_indices, spinner_miss, 0.30) {
            labels[idx] = Judgement::Miss;
        }
    }

    let count_of = |t: Judgement| labels.iter().filter(|j| **j == t).count() as i64;
    PlanOutput {
        ok: true,
        error: None,
        judgements: labels.iter().map(|j| j.as_code().to_string()).collect(),
        counts: Some(Counts {
            great: count_of(Judgement::Great),
            ok: count_of(Judgement::Ok),
            meh: count_of(Judgement::Meh),
            miss: count_of(Judgement::Miss),
        }),
    }
}

/// Runtime helper used by the bot: map Judgement enum values to characters.
pub fn judgements_to_codes(plan: &[Judgement]) -> Vec<String> {
    plan.iter().map(|j| j.as_code().to_string()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(n_circles: usize, n_sliders: usize, n_spinners: usize) -> Vec<String> {
        let mut v = vec!["c".to_string(); n_circles];
        v.extend(vec!["s".to_string(); n_sliders]);
        v.extend(vec!["p".to_string(); n_spinners]);
        v
    }

    #[test]
    fn normalize_autofills_greats() {
        let out = normalize_counts(&NormalizeInput {
            counts: Counts { great: 100, ok: 29, meh: 0, miss: 3 },
            objects: ObjectCounts { circles: 78, sliders: 104, spinners: 2 },
        });
        assert!(out.valid);
        assert_eq!(out.ok, 29);
        assert_eq!(out.remaining, 52);
        assert_eq!(out.total_great, 152);
        assert_eq!(out.total, 184);
    }

    #[test]
    fn normalize_rejects_impossible_counts() {
        let objs = ObjectCounts { circles: 2, sliders: 1, spinners: 1 };
        let over = normalize_counts(&NormalizeInput { counts: Counts { great: 4, ok: 1, meh: 0, miss: 0 }, objects: objs });
        assert_eq!(over.error.as_deref(), Some("counts exceed object count"));
        let oks = normalize_counts(&NormalizeInput { counts: Counts { great: 0, ok: 3, meh: 1, miss: 0 }, objects: objs });
        assert_eq!(oks.error.as_deref(), Some("ok+meh exceed non-spinner objects"));
        let neg = normalize_counts(&NormalizeInput { counts: Counts { great: -1, ok: 0, meh: 0, miss: 0 }, objects: objs });
        assert_eq!(neg.error.as_deref(), Some("negative count"));
    }

    #[test]
    fn plan_hits_exact_requested_counts() {
        let objs = kinds(40, 60, 3);
        let counts = Counts { great: 50, ok: 29, meh: 8, miss: 6 };
        let out = build_plan(&objs, counts, 42);
        assert!(out.ok, "{:?}", out.error);
        let js = &out.judgements;
        assert_eq!(js.len(), 103);
        assert_eq!(js.iter().filter(|j| *j == "g").count(), 60);
        assert_eq!(js.iter().filter(|j| *j == "o").count(), 29);
        assert_eq!(js.iter().filter(|j| *j == "m").count(), 8);
        assert_eq!(js.iter().filter(|j| *j == "x").count(), 6);
        // Spinners default to Great when normal objects can host everything.
        for (k, j) in objs.iter().zip(js) {
            if k == "p" {
                assert_eq!(j, "g");
            }
        }
        // Deterministic for the same seed, different for another seed.
        assert_eq!(build_plan(&objs, counts, 42).judgements, out.judgements);
        assert_ne!(build_plan(&objs, counts, 43).judgements, out.judgements);
    }

    #[test]
    fn plan_uses_spinner_misses_only_when_forced() {
        let objs = kinds(2, 1, 1); // 3 non-spinner + 1 spinner
        // 0 ok, 0 meh, 4 miss -> everything misses, including the spinner.
        let out = build_plan(&objs, Counts { great: 0, ok: 0, meh: 0, miss: 4 }, 1);
        assert!(out.ok);
        assert_eq!(out.judgements, vec!["x", "x", "x", "x"]);
        // 3 oks use every non-spinner object; the spinner takes the miss.
        let out = build_plan(&objs, Counts { great: 0, ok: 3, meh: 0, miss: 1 }, 1);
        assert!(out.ok);
        assert_eq!(out.judgements[3], "x");
        assert_eq!(out.judgements[..3].iter().filter(|j| *j == "o").count(), 3);
    }

    /// Largest gap between two events of one type (counting the start and end
    /// of the map as edges), divided by the ideal even gap.
    fn max_gap_ratio(js: &[String], code: &str) -> f64 {
        let n = js.len() as f64;
        let pos: Vec<f64> = js
            .iter()
            .enumerate()
            .filter(|(_, j)| j.as_str() == code)
            .map(|(i, _)| (i as f64 + 0.5) / n)
            .collect();
        if pos.len() < 2 {
            return 1.0;
        }
        let mut gap = pos[0];
        for w in pos.windows(2) {
            gap = gap.max(w[1] - w[0]);
        }
        gap = gap.max(1.0 - pos[pos.len() - 1]);
        gap * pos.len() as f64
    }

    #[test]
    fn plan_is_evenly_spread() {
        let objs = kinds(300, 200, 5);
        let out = build_plan(&objs, Counts { great: 0, ok: 20, meh: 10, miss: 10 }, 5);
        assert!(out.ok);
        let js = &out.judgements;
        assert_eq!(js.iter().filter(|j| *j == "o").count(), 20);
        assert_eq!(js.iter().filter(|j| *j == "m").count(), 10);
        assert_eq!(js.iter().filter(|j| *j == "x").count(), 10);
        // Spinners stay Great while normal objects can host everything.
        for (k, j) in objs.iter().zip(js) {
            if k == "p" {
                assert_eq!(j, "g");
            }
        }
        // Every type is spread over the whole map: no gap much larger than
        // the ideal even spacing.
        for code in ["o", "m", "x"] {
            let r = max_gap_ratio(js, code);
            assert!(r < 1.6, "{code} gap ratio {r:.2}");
        }
        // All non-Great events together are spread evenly as well.
        let merged: Vec<String> = js
            .iter()
            .map(|j| if j == "g" { "g".to_string() } else { "x".to_string() })
            .collect();
        let r = max_gap_ratio(&merged, "x");
        assert!(r < 1.35, "non-great gap ratio {r:.2}");
        // They are interleaved, not stacked in blocks.
        let types: Vec<&str> = js
            .iter()
            .filter(|j| j.as_str() != "g")
            .map(|j| j.as_str())
            .collect();
        let switches = types.windows(2).filter(|w| w[0] != w[1]).count();
        assert!(switches >= 25, "only {switches} type switches in {types:?}");
    }

    #[test]
    fn plan_even_spacing_with_few_events() {
        // 3 misses on 60 objects: one per third of the map.
        let objs = kinds(60, 0, 0);
        let out = build_plan(&objs, Counts { great: 0, ok: 0, meh: 0, miss: 3 }, 11);
        assert!(out.ok);
        let js = &out.judgements;
        let pos: Vec<usize> = js.iter().enumerate().filter(|(_, j)| j.as_str() == "x").map(|(i, _)| i).collect();
        assert_eq!(pos.len(), 3);
        assert!((6..=13).contains(&pos[0]), "first miss at {}", pos[0]);
        assert!((26..=33).contains(&pos[1]), "second miss at {}", pos[1]);
        assert!((46..=53).contains(&pos[2]), "third miss at {}", pos[2]);
        let r = max_gap_ratio(js, "x");
        assert!(r < 1.5, "miss gap ratio {r:.2}");
    }
}
