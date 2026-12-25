//! Target-count normalisation and judgement planning for osu!mania.
//!
//! A mania map has one judgement slot per note and two per hold note (head and
//! tail). The user enters the counts they want for each judgement; the rest is
//! filled with Perfects. `build_plan` spreads the requested non-Perfect
//! judgements evenly over all slots (in time order) with a seeded random
//! jitter, then repairs hold pairs so a missed head never sits in front of a
//! non-Miss tail (lazer caps a broken hold's tail at Meh, so a Miss head can
//! only be followed by Meh or Miss).
//!
//! Codes: P = Perfect, G = Great, D = Good, O = Ok, M = Meh, X = Miss.
//! A note is one character; a hold note is two characters (head, tail).

use crate::mania::pp::Counts;
use crate::rng::SplitMix64;
use serde::{Deserialize, Serialize};

// ─────────────────────────── Judgement ───────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Judgement {
    Perfect,
    Great,
    Good,
    Ok,
    Meh,
    Miss,
}

impl Judgement {
    pub const ALL: [Judgement; 6] = [
        Judgement::Perfect,
        Judgement::Great,
        Judgement::Good,
        Judgement::Ok,
        Judgement::Meh,
        Judgement::Miss,
    ];

    /// Plan code (one character).
    pub fn code(self) -> &'static str {
        match self {
            Judgement::Perfect => "P",
            Judgement::Great => "G",
            Judgement::Good => "D",
            Judgement::Ok => "O",
            Judgement::Meh => "M",
            Judgement::Miss => "X",
        }
    }

    pub fn from_code(s: &str) -> Option<Judgement> {
        match s.trim().to_ascii_uppercase().as_str() {
            "P" => Some(Judgement::Perfect),
            "G" => Some(Judgement::Great),
            "D" => Some(Judgement::Good),
            "O" => Some(Judgement::Ok),
            "M" => Some(Judgement::Meh),
            "X" => Some(Judgement::Miss),
            _ => None,
        }
    }

    pub fn index(self) -> usize {
        match self {
            Judgement::Perfect => 0,
            Judgement::Great => 1,
            Judgement::Good => 2,
            Judgement::Ok => 3,
            Judgement::Meh => 4,
            Judgement::Miss => 5,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Judgement::Perfect => "Perfect",
            Judgement::Great => "Great",
            Judgement::Good => "Good",
            Judgement::Ok => "Ok",
            Judgement::Meh => "Meh",
            Judgement::Miss => "Miss",
        }
    }
}

impl Counts {
    pub fn get(&self, j: Judgement) -> i64 {
        match j {
            Judgement::Perfect => self.perfect,
            Judgement::Great => self.great,
            Judgement::Good => self.good,
            Judgement::Ok => self.ok,
            Judgement::Meh => self.meh,
            Judgement::Miss => self.miss,
        }
    }

    pub fn set(&mut self, j: Judgement, v: i64) {
        match j {
            Judgement::Perfect => self.perfect = v,
            Judgement::Great => self.great = v,
            Judgement::Good => self.good = v,
            Judgement::Ok => self.ok = v,
            Judgement::Meh => self.meh = v,
            Judgement::Miss => self.miss = v,
        }
    }

    /// Count judgements in a flat slot list.
    pub fn from_slots(slots: &[Judgement]) -> Counts {
        let mut c = Counts::default();
        for &j in slots {
            c.set(j, c.get(j) + 1);
        }
        c
    }
}

// ─────────────────────────── Normalisation ───────────────────────────────────

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NormalizeInput {
    pub counts: Counts,
    /// Number of judgement slots (notes + 2 * holds).
    pub slots: i64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct NormalizeOutput {
    /// Counts exactly as requested (before Perfect auto-fill).
    pub perfect: i64,
    pub great: i64,
    pub good: i64,
    pub ok: i64,
    pub meh: i64,
    pub miss: i64,
    /// Perfects after auto-filling every unassigned slot.
    pub total_perfect: i64,
    /// Slots left unassigned by the request (become Perfects).
    pub remaining: i64,
    /// Total judgement slots of the map.
    pub total: i64,
    /// Sum of the requested counts.
    pub requested: i64,
    pub valid: bool,
    pub error: Option<String>,
}

/// Validate the requested counts against the map's judgement slots and fill
/// every unassigned slot with Perfect.
pub fn normalize_counts(inp: &NormalizeInput) -> NormalizeOutput {
    let c = inp.counts;
    let total = inp.slots.max(0);
    let requested = c.total();
    let mut out = NormalizeOutput {
        perfect: c.perfect,
        great: c.great,
        good: c.good,
        ok: c.ok,
        meh: c.meh,
        miss: c.miss,
        total_perfect: 0,
        remaining: 0,
        total,
        requested,
        valid: false,
        error: None,
    };
    if c.to_array().iter().any(|&v| v < 0) {
        out.error = Some("negative count".to_owned());
        return out;
    }
    if total <= 0 {
        out.error = Some("no judgement slots".to_owned());
        return out;
    }
    if requested > total {
        out.error = Some("counts exceed judgement count".to_owned());
        return out;
    }
    out.remaining = total - requested;
    out.total_perfect = c.perfect + out.remaining;
    out.valid = true;
    out
}

/// The counts actually played after Perfect auto-fill.
pub fn filled_counts(norm: &NormalizeOutput) -> Counts {
    Counts {
        perfect: norm.total_perfect,
        great: norm.great,
        good: norm.good,
        ok: norm.ok,
        meh: norm.meh,
        miss: norm.miss,
    }
}

// ─────────────────────────── Planner ─────────────────────────────────────────

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PlanObject {
    /// "note" or "hold".
    pub kind: String,
    pub time_ms: i64,
    /// Hold end time (`None` for notes).
    #[serde(default)]
    pub end_time_ms: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PlanOutput {
    pub ok: bool,
    pub error: Option<String>,
    /// One code per object: a note is one character, a hold is two (head, tail).
    pub judgements: Vec<String>,
    pub counts: Option<Counts>,
}

/// Payload of the `plan` CLI command.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PlanInput {
    pub objects: Vec<PlanObject>,
    pub counts: Counts,
    #[serde(default = "default_seed")]
    pub seed: u64,
}

fn default_seed() -> u64 {
    1
}

/// A judgement slot: one per note, two per hold.
#[derive(Clone, Copy, Debug)]
struct Slot {
    time: i64,
    object: usize,
    is_tail: bool,
}

fn hold_end(o: &PlanObject) -> i64 {
    o.end_time_ms.unwrap_or(o.time_ms).max(o.time_ms)
}

/// Build the per-object judgement codes for a target run.
///
/// Non-Perfect judgements are spread evenly over all slots in chronological
/// order with a seeded jitter, then hold pairs are repaired (a Miss head with
/// a non-Miss tail swaps them, so the head is hit and the tail is a Miss).
/// The returned counts always equal the normalized target counts.
pub fn build_plan(objects: &[PlanObject], counts: Counts, seed: u64) -> PlanOutput {
    if objects.is_empty() {
        return PlanOutput {
            ok: false,
            error: Some("no objects".to_owned()),
            judgements: Vec::new(),
            counts: None,
        };
    }

    // ── slots ──
    let mut slots: Vec<Slot> = Vec::with_capacity(objects.len() * 2);
    let mut head_slot: Vec<usize> = Vec::with_capacity(objects.len());
    let mut tail_slot: Vec<Option<usize>> = Vec::with_capacity(objects.len());
    for (i, o) in objects.iter().enumerate() {
        let kind = o.kind.trim().to_ascii_lowercase();
        let is_hold = match kind.as_str() {
            "note" => false,
            "hold" => true,
            other => {
                return PlanOutput {
                    ok: false,
                    error: Some(format!("unknown object kind '{other}'")),
                    judgements: Vec::new(),
                    counts: None,
                }
            }
        };
        head_slot.push(slots.len());
        slots.push(Slot {
            time: o.time_ms,
            object: i,
            is_tail: false,
        });
        if is_hold {
            tail_slot.push(Some(slots.len()));
            slots.push(Slot {
                time: hold_end(o),
                object: i,
                is_tail: true,
            });
        } else {
            tail_slot.push(None);
        }
    }

    let norm = normalize_counts(&NormalizeInput {
        counts,
        slots: slots.len() as i64,
    });
    if !norm.valid {
        return PlanOutput {
            ok: false,
            error: norm.error.clone(),
            judgements: Vec::new(),
            counts: None,
        };
    }

    // ── spread the non-Perfect judgements over the slots ──
    let m = slots.len();
    let mut order: Vec<usize> = (0..m).collect();
    order.sort_by(|&a, &b| {
        slots[a]
            .time
            .cmp(&slots[b].time)
            .then(slots[a].object.cmp(&slots[b].object))
            .then(slots[a].is_tail.cmp(&slots[b].is_tail))
    });

    const PICK_KINDS: [Judgement; 5] = [
        Judgement::Great,
        Judgement::Good,
        Judgement::Ok,
        Judgement::Meh,
        Judgement::Miss,
    ];
    let pick_counts: [i64; 5] = [norm.great, norm.good, norm.ok, norm.meh, norm.miss];
    let total_picks: i64 = pick_counts.iter().sum();
    debug_assert_eq!(total_picks, (m as i64) - norm.total_perfect);

    // Streams of beats: each type wants `count` beats spread evenly over m.
    struct Stream {
        kind: Judgement,
        per: f64,
        due: f64,
        remaining: i64,
    }
    let mut rng = SplitMix64::new(seed ^ 0x504C_414E_2D4D_414E);
    let mut streams: Vec<Stream> = Vec::new();
    for (k, kind) in PICK_KINDS.iter().enumerate() {
        let c = pick_counts[k];
        if c <= 0 {
            continue;
        }
        let per = m as f64 / c as f64;
        let jitter = (rng.unit() * 2.0 - 1.0) * 0.30 * per;
        streams.push(Stream {
            kind: *kind,
            per,
            due: 0.5 * per + jitter,
            remaining: c,
        });
    }
    // picks[i] = judgement of the i-th pick in chronological order.
    let mut picks: Vec<Judgement> = Vec::with_capacity(total_picks.max(0) as usize);
    for _ in 0..total_picks.max(0) {
        let mut best: Option<usize> = None;
        for (i, s) in streams.iter().enumerate() {
            if s.remaining <= 0 {
                continue;
            }
            if best.map(|b| s.due < streams[b].due).unwrap_or(true) {
                best = Some(i);
            }
        }
        let Some(b) = best else { break };
        picks.push(streams[b].kind);
        streams[b].due += streams[b].per;
        streams[b].remaining -= 1;
    }
    // A shuffled order per pick avoids a fixed Great/O... gap pattern; the
    // stream merge already interleaves the types evenly.

    let mut judgements = vec![Judgement::Perfect; m];
    let np = picks.len();
    let mut next_free = 0usize;
    let spacing = m as f64 / np.max(1) as f64;
    for (i, &kind) in picks.iter().enumerate() {
        // Centre of the slot range this pick owns, plus up to +-30 % of one
        // spacing of seeded jitter, nudged forward if the slot is taken.
        let jit = rng.range(-0.30, 0.30) * spacing;
        let raw = ((i as f64 + 0.5) * spacing + jit).floor();
        let mut pos = raw.clamp(0.0, (m - 1) as f64) as usize;
        if pos < next_free {
            pos = next_free;
        }
        if pos >= m {
            pos = m - 1;
        }
        judgements[order[pos]] = kind;
        next_free = pos + 1;
    }

    // ── repair hold pairs: Miss head may only have a Meh or Miss tail ──
    for (i, tail) in tail_slot.iter().enumerate() {
        let Some(t) = *tail else { continue };
        let h = head_slot[i];
        let (head_j, tail_j) = (judgements[h], judgements[t]);
        if head_j == Judgement::Miss && tail_j != Judgement::Miss && tail_j != Judgement::Meh {
            // Swap: the tail's judgement moves to the head and the head becomes
            // a Miss (head hit + early release).
            judgements[h] = tail_j;
            judgements[t] = Judgement::Miss;
        }
    }

    // ── assemble per-object codes ──
    let mut codes: Vec<String> = Vec::with_capacity(objects.len());
    for i in 0..objects.len() {
        let head = judgements[head_slot[i]];
        match tail_slot[i] {
            Some(t) => codes.push(format!("{}{}", head.code(), judgements[t].code())),
            None => codes.push(head.code().to_owned()),
        }
    }
    let actual = Counts::from_slots(&judgements);
    let expected = filled_counts(&norm);
    debug_assert_eq!(actual, expected, "plan counts must match the target");

    PlanOutput {
        ok: true,
        error: None,
        judgements: codes,
        counts: Some(actual),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(t: i64) -> PlanObject {
        PlanObject {
            kind: "note".to_owned(),
            time_ms: t,
            end_time_ms: None,
        }
    }

    fn hold(t: i64, e: i64) -> PlanObject {
        PlanObject {
            kind: "hold".to_owned(),
            time_ms: t,
            end_time_ms: Some(e),
        }
    }

    fn count_codes(codes: &[String]) -> Counts {
        let mut c = Counts::default();
        for code in codes {
            for ch in code.chars() {
                let j = Judgement::from_code(&ch.to_string()).unwrap();
                c.set(j, c.get(j) + 1);
            }
        }
        c
    }

    #[test]
    fn normalize_autofills_perfects() {
        let out = normalize_counts(&NormalizeInput {
            counts: Counts {
                perfect: 2,
                great: 10,
                miss: 3,
                ..Default::default()
            },
            slots: 100,
        });
        assert!(out.valid);
        assert_eq!(out.remaining, 85);
        assert_eq!(out.total_perfect, 87);
        assert_eq!(out.total, 100);
        assert_eq!(out.requested, 15);
        assert_eq!(filled_counts(&out).total(), 100);
    }

    #[test]
    fn normalize_rejects_bad_input() {
        let too_many = normalize_counts(&NormalizeInput {
            counts: Counts {
                miss: 5,
                ..Default::default()
            },
            slots: 4,
        });
        assert!(!too_many.valid);
        assert_eq!(too_many.error.as_deref(), Some("counts exceed judgement count"));
        let neg = normalize_counts(&NormalizeInput {
            counts: Counts {
                ok: -1,
                ..Default::default()
            },
            slots: 4,
        });
        assert!(!neg.valid);
        assert_eq!(neg.error.as_deref(), Some("negative count"));
        let empty = normalize_counts(&NormalizeInput {
            counts: Counts::default(),
            slots: 0,
        });
        assert!(!empty.valid);
    }

    #[test]
    fn plan_hits_exact_counts_on_notes_and_holds() {
        // 6 notes + 3 holds = 6 + 6 = 12 slots.
        let objs = vec![
            note(0),
            hold(200, 400),
            note(600),
            hold(800, 1000),
            note(1200),
            note(1400),
            hold(1600, 1800),
            note(2000),
            note(2200),
        ];
        let target = Counts {
            great: 3,
            good: 2,
            ok: 1,
            meh: 1,
            miss: 2,
            ..Default::default()
        };
        let out = build_plan(&objs, target, 42);
        assert!(out.ok, "{out:?}");
        let counts = count_codes(&out.judgements);
        assert_eq!(counts.great, 3);
        assert_eq!(counts.good, 2);
        assert_eq!(counts.ok, 1);
        assert_eq!(counts.meh, 1);
        assert_eq!(counts.miss, 2);
        assert_eq!(counts.perfect, 12 - 9);
        assert_eq!(out.counts, Some(counts));
        // Length: notes 1 char, holds 2 chars.
        for (o, code) in objs.iter().zip(&out.judgements) {
            assert_eq!(code.len(), if o.kind == "hold" { 2 } else { 1 });
            assert!(code.chars().all(|c| "PGDOMX".contains(c)), "{code}");
        }
    }

    #[test]
    fn plan_repairs_missed_hold_heads() {
        // 6 holds = 12 slots; request 6 Misses so most heads/tails get one.
        let objs: Vec<PlanObject> = (0..6).map(|i| hold(1000 + i * 1000, 1500 + i * 1000)).collect();
        let target = Counts {
            miss: 6,
            ..Default::default()
        };
        for seed in 1..=60u64 {
            let out = build_plan(&objs, target, seed);
            assert!(out.ok);
            for code in &out.judgements {
                let b: Vec<char> = code.chars().collect();
                assert_eq!(b.len(), 2);
                if b[0] == 'X' {
                    assert!(b[1] == 'X' || b[1] == 'M', "seed {seed}: bad pair {code}");
                }
            }
            let c = count_codes(&out.judgements);
            assert_eq!(c.miss, 6, "seed {seed}");
            assert_eq!(c.total(), 12);
        }
        // Mixed Misses and Mehs on holds: a Meh tail after a Miss head is
        // allowed and must never be repaired away into an invalid pair.
        let mixed = Counts { meh: 4, miss: 4, ..Default::default() };
        for seed in 1..=60u64 {
            let out = build_plan(&objs, mixed, seed);
            assert!(out.ok);
            for code in &out.judgements {
                let b: Vec<char> = code.chars().collect();
                if b[0] == 'X' {
                    assert!(b[1] == 'X' || b[1] == 'M', "seed {seed}: bad pair {code}");
                }
            }
            let c = count_codes(&out.judgements);
            assert_eq!((c.meh, c.miss), (4, 4), "seed {seed}");
        }
    }

    #[test]
    fn plan_is_deterministic_and_spreads_evenly() {
        let objs: Vec<PlanObject> = (0..100).map(|i| note(i * 100)).collect();
        let target = Counts {
            great: 25,
            miss: 25,
            ..Default::default()
        };
        let a = build_plan(&objs, target, 7);
        let b = build_plan(&objs, target, 7);
        assert_eq!(a.judgements, b.judgements);
        // Every 4-slot window should contain ~2 non-Perfects; check the first
        // and last quarter both receive picks (no bunching at one end).
        let first_q = a.judgements[..25].iter().filter(|c| *c != "P").count();
        let last_q = a.judgements[75..].iter().filter(|c| *c != "P").count();
        assert!((8..=17).contains(&first_q), "first quarter {first_q}");
        assert!((8..=17).contains(&last_q), "last quarter {last_q}");
        // Different seeds give different placements.
        let c = build_plan(&objs, target, 8);
        assert_ne!(a.judgements, c.judgements);
    }

    #[test]
    fn plan_rejects_invalid_targets() {
        let objs = vec![note(0), hold(100, 200)];
        let out = build_plan(
            &objs,
            Counts {
                miss: 4,
                ..Default::default()
            },
            1,
        );
        assert!(!out.ok);
        assert!(out.judgements.is_empty());
        let out = build_plan(&objs, Counts::default(), 1);
        assert!(out.ok);
        assert_eq!(out.judgements, vec!["P".to_owned(), "PP".to_owned()]);
        assert!(!build_plan(&[], Counts::default(), 1).ok);
    }
}
