"""Generate `reference/cases.jsonl` for rust-anything `app record`.

Each line is one CLI invocation of `glide-cli`: {"name", "args", ...}.
"""

import json
import os

HERE = os.path.dirname(os.path.abspath(__file__))
OUT = os.path.join(HERE, "cases.jsonl")

cases = []


def add(name, args):
    cases.append({"name": name, "args": args})


def predict(name, counts, difficulty, mods=(), **extra):
    inp = {
        "counts": {
            "great": counts[0],
            "ok": counts[1],
            "meh": counts[2],
            "miss": counts[3],
        },
        "difficulty": difficulty,
        "mods": list(mods),
    }
    inp.update(extra)
    add(name, ["predict", json.dumps(inp)])


# Difficulty blocks: (a) real Tosu sample (Fatima, HDDTHRFLCL @ DT), (b) a
# plain OD8 no-mod map.
SAMPLE = {
    "aim": 1.91,
    "speed": 1.36,
    "flashlight": 0.68,
    "reading": 1.4,
    "slider_factor": 0.94,
    "max_combo": 313,
    "circles": 78,
    "sliders": 104,
    "spinners": 2,
    "ar": 9.0,
    "hp": 5.6,
    "hit_window": {"great": 30.333333333333332, "ok": 63.0, "meh": 95.66666666666667},
}
PLAIN = {
    "aim": 2.5,
    "speed": 2.2,
    "flashlight": 0.0,
    "reading": 2.4,
    "slider_factor": 0.9,
    "max_combo": 500,
    "circles": 200,
    "sliders": 150,
    "spinners": 3,
    "ar": 9.3,
    "hp": 6.0,
    "hit_window": {"great": 31.5, "ok": 75.5, "meh": 119.5},
}
NOFL = dict(PLAIN)
NOFL.pop("flashlight")
NOFL.update({"aim": 0.4, "speed": 3.1, "reading": 1.2, "flashlight": None})

SAMPLE_MODS = ["DT", "FL", "HR", "HD", "CL"]

# ── predict: real sample map with its real mods ──
predict("predict sample SS", (184, 0, 0, 0), SAMPLE, SAMPLE_MODS, clock_rate=1.5)
predict("predict sample fc oks", (160, 24, 0, 0), SAMPLE, SAMPLE_MODS, clock_rate=1.5)
predict("predict sample 3 misses", (181, 0, 0, 3), SAMPLE, SAMPLE_MODS, clock_rate=1.5)
predict("predict sample one of each", (170, 10, 2, 2), SAMPLE, SAMPLE_MODS, clock_rate=1.5)
predict("predict sample all misses", (0, 0, 0, 184), SAMPLE, SAMPLE_MODS, clock_rate=1.5)
predict(
    "predict sample acc 95 table row",
    (178, 3, 0, 3),
    SAMPLE,
    SAMPLE_MODS,
    clock_rate=1.5,
)

# ── predict: plain map, every mod family ──
predict("predict plain SS", (353, 0, 0, 0), PLAIN)
predict("predict plain 96ish", (330, 15, 4, 4), PLAIN)
predict("predict plain many misses late", (300, 10, 10, 33), PLAIN)
predict("predict plain meh heavy", (250, 20, 60, 23), PLAIN)
predict("predict plain no misses all ok", (100, 253, 0, 0), PLAIN)
predict("predict plain DT", (330, 15, 4, 4), PLAIN, ["DT"], clock_rate=1.5)
predict("predict plain HT HD", (330, 15, 4, 4), PLAIN, ["HT", "HD"], clock_rate=0.75)
predict("predict plain HR DT", (330, 15, 4, 4), PLAIN, ["HR", "DT"], clock_rate=1.5)
predict("predict plain FL", (330, 15, 4, 4), PLAIN, ["FL"], clock_rate=1.0)
predict("predict plain HD FL", (330, 15, 4, 4), PLAIN, ["HD", "FL"])
predict("predict plain FL zero stars", (330, 15, 4, 4), NOFL, ["FL"])
predict("predict plain NF", (330, 15, 4, 4), PLAIN, ["NF"])
predict("predict plain NF 20 misses", (300, 12, 8, 33), PLAIN, ["NF"])
predict("predict plain SO", (330, 15, 4, 4), PLAIN, ["SO"])
predict("predict plain RX", (330, 15, 4, 4), PLAIN, ["RX"])
predict("predict plain RX oks mehs", (250, 40, 30, 33), PLAIN, ["RX"])
predict("predict plain AP", (330, 15, 4, 4), PLAIN, ["AP"])
predict("predict plain BL", (330, 15, 4, 4), PLAIN, ["BL"])
predict("predict plain BL misses", (300, 15, 5, 33), PLAIN, ["BL"])
predict("predict plain TC ar 9.3", (330, 15, 4, 4), PLAIN, ["TC"])
tc_low = dict(PLAIN, ar=6.0)
predict("predict TC low ar", (330, 15, 4, 4), tc_low, ["TC"])
tc_neg = dict(PLAIN, ar=-2.0)
predict("predict TC negative ar", (330, 15, 4, 4), tc_neg, ["TC"])
predict("predict plain CL", (330, 15, 4, 4), PLAIN, ["CL"])
predict("predict plain CL SV2", (330, 15, 4, 4), PLAIN, ["CL", "SV2"])
predict("predict plain CL misses", (300, 15, 5, 33), PLAIN, ["CL"])
predict("predict plain CL oks only", (200, 153, 0, 0), PLAIN, ["CL"])
predict("predict plain V2", (330, 15, 4, 4), PLAIN, ["V2"])
predict("predict plain lower case mods", (330, 15, 4, 4), PLAIN, ["dt", "hd", "fl"])
predict("predict plain empty mods", (353, 0, 0, 0), PLAIN, [])

# ── predict: overrides & edge cases ──
predict("predict combo override below", (330, 15, 4, 4), PLAIN, combo=300)
predict("predict combo override zero", (330, 15, 4, 4), PLAIN, combo=0)
predict("predict combo override above", (330, 15, 4, 4), PLAIN, combo=9999)
predict("predict slider tails dropped", (330, 15, 4, 4), PLAIN, slider_tail_hits=100)
predict("predict slider tails none", (330, 15, 4, 4), PLAIN, slider_tail_hits=0)
predict("predict slider ticks missed", (330, 15, 4, 4), PLAIN, slider_tick_miss=40)
predict("predict slider ticks missed CL", (330, 15, 4, 4), PLAIN, ["CL"], slider_tick_miss=40)
predict("predict combo override CL", (300, 15, 5, 33), PLAIN, ["CL"], combo=420)
predict("predict zero counts", (0, 0, 0, 0), PLAIN)
predict("predict hp omitted", (330, 15, 4, 4), {k: v for k, v in PLAIN.items() if k != "hp"})
predict("predict clock rate unused", (330, 15, 4, 4), PLAIN, ["DT"], clock_rate=1.25)
predict("predict SO all spinners", (1, 0, 0, 0), dict(PLAIN, circles=0, sliders=0, spinners=3, max_combo=3), ["SO"])
predict("predict only one ok", (0, 1, 0, 0), dict(PLAIN, circles=1, sliders=0, spinners=0, max_combo=1))
predict("predict no circles class", (0, 0, 0, 0), dict(PLAIN, circles=0, sliders=0, spinners=0, max_combo=0))

# ── normalize ──
def normalize(name, counts, circles, sliders, spinners):
    inp = {
        "counts": {
            "great": counts[0],
            "ok": counts[1],
            "meh": counts[2],
            "miss": counts[3],
        },
        "objects": {"circles": circles, "sliders": sliders, "spinners": spinners},
    }
    add(name, ["normalize", json.dumps(inp)])


normalize("normalize autofill", (100, 29, 0, 3), 78, 104, 2)
normalize("normalize exact total", (100, 29, 5, 50), 78, 104, 2)
normalize("normalize nothing requested", (0, 0, 0, 0), 78, 104, 2)
normalize("normalize all great", (184, 0, 0, 0), 78, 104, 2)
normalize("normalize over total", (100, 29, 5, 51), 78, 104, 2)
normalize("normalize oks exceed eligible", (0, 180, 3, 0), 78, 104, 2)
normalize("normalize mehs exceed eligible", (0, 0, 183, 0), 78, 104, 2)
normalize("normalize negative", (-1, 0, 0, 0), 78, 104, 2)
normalize("normalize no objects", (0, 0, 0, 0), 0, 0, 0)
normalize("normalize spinner misses allowed", (0, 78, 104, 2), 78, 104, 2)

# ── plan ──
def kinds(c, s, p):
    """Interleave circles, sliders and spinners like a real map would."""
    out = []
    ci = li = pi = 0
    while ci < c or li < s or pi < p:
        if ci < c:
            out.append("c")
            ci += 1
        if li < s:
            out.append("s")
            li += 1
        if ci < c:
            out.append("c")
            ci += 1
        if pi < p:
            out.append("p")
            pi += 1
        if li < s:
            out.append("s")
            li += 1
    return out


def plan(name, objects, counts, seed=1):
    inp = {
        "objects": objects,
        "counts": {
            "great": counts[0],
            "ok": counts[1],
            "meh": counts[2],
            "miss": counts[3],
        },
        "seed": seed,
    }
    add(name, ["plan", json.dumps(inp)])


small = ["c", "s", "c", "s", "p", "c"]
plan("plan tiny mixed", small, (1, 1, 1, 1), 7)
plan("plan tiny perfect", small, (6, 0, 0, 0), 7)
plan("plan tiny autofill", small, (0, 1, 1, 1), 3)
plan("plan tiny all miss", small, (0, 0, 0, 6), 1)
plan("plan tiny spinner forced miss", small, (0, 5, 0, 1), 1)
plan("plan tiny misses spill to sliders", ["c", "c", "s", "s", "p"], (0, 0, 0, 3), 5)
plan("plan tiny ok meh on sliders", ["c", "s", "s", "s"], (1, 1, 1, 0), 9)
plan("plan tiny no seed", small, (1, 1, 1, 1))
plan("plan invalid over total", small, (3, 1, 1, 2), 7)
plan("plan invalid ok meh on spinner", ["c", "p"], (0, 2, 0, 0), 7)
plan("plan invalid negative", small, (-1, 1, 1, 1), 7)
plan("plan empty map", [], (0, 0, 0, 0), 7)

for i, (c, s, p, counts, seed) in enumerate(
    [
        (78, 104, 2, (100, 29, 0, 3), 11),
        (78, 104, 2, (0, 40, 20, 10), 12),
        (78, 104, 2, (0, 0, 0, 30), 13),
        (50, 20, 4, (20, 10, 5, 5), 14),
        (10, 90, 6, (50, 20, 20, 16), 15),
        (120, 0, 3, (60, 30, 20, 13), 16),
        (0, 40, 2, (10, 10, 10, 12), 17),
        (30, 30, 10, (5, 5, 5, 55), 18),
        (7, 3, 1, (1, 2, 1, 7), 19),
        (3, 2, 0, (0, 2, 1, 2), 20),
    ]
):
    objs = kinds(c, s, p)
    cc = sum(1 for k in objs if k == "c")
    ss = sum(1 for k in objs if k == "s")
    pp = sum(1 for k in objs if k == "p")
    assert (cc, ss, pp) == (c, s, p), (cc, ss, pp)
    plan(f"plan random {i:02d} seed {seed}", objs, counts, seed)
    plan(f"plan random {i:02d} seed {seed + 100}", objs, counts, seed + 100)

# ── CLI error handling ──
add("cli usage no args", [])
add("cli unknown command", ["explode", "{}"])
add("cli invalid json", ["predict", "{not json"])

with open(OUT, "w", encoding="utf-8", newline="\n") as f:
    for c in cases:
        f.write(json.dumps(c) + "\n")

print(f"wrote {len(cases)} cases to {OUT}")
