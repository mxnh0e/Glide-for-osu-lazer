"""Reference implementation of Glide's prediction core (Python).

This file is the *original* that rust-anything records and compares the Rust
port against. It is deliberately dependency-free and deterministic.

Commands (JSON on argv[1], result JSON on stdout, sorted keys):
    python glide_ref.py predict '<json>'
    python glide_ref.py normalize '<json>'
    python glide_ref.py plan '<json>'
"""

import json
import math
import sys

# ─────────────────────────── Accuracy / grade ────────────────────────────────


def accuracy(great, ok, meh, miss):
    total = great + ok + meh + miss
    if total <= 0:
        return 0.0
    return (6.0 * great + 2.0 * ok + meh) / (6.0 * total)


def grade(acc, miss, silver):
    """osu!lazer grade: SS 100%, S >=95% (no miss), A >=90%, B >=80%, C >=70%, D."""
    if acc >= 1.0:
        base = "X"
    elif acc >= 0.95 and miss == 0:
        base = "S"
    elif acc >= 0.90:
        base = "A"
    elif acc >= 0.80:
        base = "B"
    elif acc >= 0.70:
        base = "C"
    else:
        base = "D"
    if silver and base in ("X", "S"):
        return base + "H"
    return base


# ─────────────────────────── Math helpers ────────────────────────────────────

SQRT2 = 1.4142135623730950


def clamp(x, lo, hi):
    return max(lo, min(hi, x))


def erf(x):
    if x == 0.0:
        return 0.0
    t = 1.0 / (1.0 + 0.3275911 * abs(x))
    tau = t * (0.254829592 + t * (-0.284496736 + t * (1.421413741 + t * (-1.453152027 + t * 1.061405429))))
    e = 1.0 - tau * math.exp(-x * x)
    return e if x >= 0 else -e


def erf_inv(x):
    if x <= -1.0:
        return float("-inf")
    if x >= 1.0:
        return float("inf")
    if x == 0.0:
        return 0.0
    a = 0.147
    sgn = 1.0 if x > 0 else -1.0
    x = abs(x)
    ln = math.log(1.0 - x * x)
    t1 = 2.0 / (math.pi * a) + ln / 2.0
    t2 = ln / a
    base = math.sqrt(t1 * t1 - t2) - t1
    c = ((x - 0.85) / 0.293) ** 8 if x >= 0.85 else 0.0
    return sgn * (math.sqrt(base) + c)


def smoothstep(x, start, end):
    x = clamp((x - start) / (end - start), 0.0, 1.0)
    return x * x * (3.0 - 2.0 * x)


def reverse_lerp(x, start, end):
    return clamp((x - start) / (end - start), 0.0, 1.0)


def logistic(x, midpoint, multiplier):
    return 1.0 / (1.0 + math.exp(multiplier * (midpoint - x)))


def lerp(a, b, t):
    return a + (b - a) * t


def round_percent(acc):
    """Round a 0..1 accuracy to two decimals of a percentage (half up)."""
    return math.floor(acc * 100.0 * 100.0 + 0.5) / 100.0


def norm(p, values):
    return (sum(v ** p for v in values)) ** (1.0 / p)


# ─────────────────────────── Hidden attribute estimates ──────────────────────


def hidden_attributes(difficulty):
    """Tosu does not expose every lazer difficulty attribute; estimate the rest."""
    circles = difficulty["circles"]
    sliders = difficulty["sliders"]
    spinners = difficulty["spinners"]
    total = circles + sliders + spinners
    slider_factor = difficulty["slider_factor"]
    return {
        "aim_difficult_slider_count": float(sliders),
        "aim_difficult_strain_count": float(total),
        "speed_difficult_strain_count": float(total),
        "reading_difficult_note_count": float(total),
        "speed_note_count": float(total),
        "aim_top_weighted_slider_factor": slider_factor,
        "speed_top_weighted_slider_factor": slider_factor,
    }


# ─────────────────────────── PP calculator ───────────────────────────────────

BASE_MULTIPLIER = 1.12
NORM_EXPONENT = 1.1


def _miss_penalty(miss_count, difficult_strain_count):
    return 0.93 / (miss_count / (4.0 * math.log(max(1.0, difficult_strain_count))) + 1.0)


def _calculate_deviation(great, ok, meh, great_win, ok_win, meh_win):
    if great + ok + meh <= 0:
        return None
    n = max(1.0, great + ok)
    p = great / n
    z = 2.32634787404
    p_lower = min(p, (n * p + z * z / 2.0) / (n + z * z) - z / (n + z * z) * math.sqrt(n * p * (1.0 - p) + z * z / 4.0))
    if p_lower > 0.01:
        deviation = great_win / (SQRT2 * erf_inv(p_lower))
        ok_tail = (math.sqrt(2.0 / math.pi) * ok_win * math.exp(-0.5 * (ok_win / deviation) ** 2)
                   / (deviation * erf(ok_win / (SQRT2 * deviation))))
        deviation *= math.sqrt(1.0 - ok_tail)
    else:
        deviation = ok_win / math.sqrt(3.0)
    meh_variance = (meh_win * meh_win + ok_win * meh_win + ok_win * ok_win) / 3.0
    return math.sqrt(((great + ok) * deviation ** 2 + meh * meh_variance) / (great + ok + meh))


def compute_pp(inp):
    counts = inp["counts"]
    g = int(counts["great"])
    o = int(counts["ok"])
    m = int(counts["meh"])
    miss = int(counts["miss"])
    total = g + o + m + miss

    diff = inp["difficulty"]
    mods = {str(x).upper() for x in inp.get("mods", [])}
    clock_rate = float(inp.get("clock_rate", 1.0))

    acc = accuracy(g, o, m, miss)
    silver = bool(mods & {"HD", "FL", "FI"})
    gr = grade(acc, miss, silver)

    result = {
        "accuracy": acc,
        "accuracy_percent": round_percent(acc),
        "grade": gr,
        "pp": 0.0,
        "aim": 0.0,
        "speed": 0.0,
        "accuracy_pp": 0.0,
        "reading": 0.0,
        "flashlight": 0.0,
        "cognition": 0.0,
        "effective_miss_count": 0.0,
        "combo": 0,
        "total_hits": total,
    }
    if total == 0:
        return result

    circles = int(diff["circles"])
    sliders = int(diff["sliders"])
    spinners = int(diff["spinners"])
    max_combo = int(diff["max_combo"])
    total_objects = circles + sliders + spinners
    if total_objects == 0:
        return result

    hidden = hidden_attributes(diff)

    using_classic = "CL" in mods
    using_score_v2 = "SV2" in mods or "V2" in mods

    combo_override = inp.get("combo")
    raw_combo = int(combo_override) if combo_override is not None else max_combo - miss
    score_max_combo = max(0, min(max_combo, raw_combo))
    result["combo"] = score_max_combo

    tail_override = inp.get("slider_tail_hits")
    slider_tail_hits = int(tail_override) if tail_override is not None else sliders
    slider_tail_hits = max(0, min(sliders, slider_tail_hits))
    count_slider_ends_dropped = sliders - slider_tail_hits
    count_slider_tick_miss = max(0, int(inp.get("slider_tick_miss", 0)))

    hw = diff["hit_window"]
    great_win = float(hw["great"])
    ok_win = float(hw["ok"])
    meh_win = float(hw["meh"])

    ar = float(diff["ar"])
    drain_rate = float(diff.get("hp", 5.0))
    overall_difficulty = (79.5 - great_win) / 6.0

    total_imperfect = o + m + miss

    # ── combo-based estimated miss count ──
    combo_based = miss
    if sliders > 0:
        mc = float(miss)
        if using_classic:
            likely = 0.04 + 0.06 * (min(hidden["aim_top_weighted_slider_factor"], 1.0) ** 2)
            threshold = max_combo - min(4.0 + likely * sliders, float(sliders))
            if score_max_combo < threshold:
                mc = threshold / max(1.0, float(score_max_combo))
            mc = min(mc, float(total_imperfect))
            max_possible = min(sliders, (max_combo - score_max_combo) // 2)
            slider_breaks = mc - miss
            if slider_breaks > max_possible:
                mc = miss + max_possible
        else:
            threshold = max_combo - count_slider_ends_dropped
            if score_max_combo < threshold:
                mc = threshold / max(1.0, float(score_max_combo))
            mc = min(mc, float(count_slider_tick_miss + miss))
        combo_based = mc
    effective = clamp(max(float(miss), float(combo_based)), 0.0, float(total))

    # ── estimated slider breaks (classic slider accuracy) ──
    def estimated_slider_breaks(top_weighted_factor):
        non_miss = o + m
        if (not using_classic) or non_miss == 0:
            return 0.0
        if max_combo <= 0:
            return 0.0
        missed_combo_percent = 1.0 - score_max_combo / max_combo
        est = min(float(non_miss), effective * top_weighted_factor)
        adjustment = (non_miss - est + 4.5) / (non_miss + 4.0)
        est *= smoothstep(effective, 1.0, 2.0)
        return est * adjustment * logistic(missed_combo_percent, 0.33, 15.0)

    if effective > 0:
        aim_slider_breaks = estimated_slider_breaks(hidden["aim_top_weighted_slider_factor"])
        speed_slider_breaks = estimated_slider_breaks(hidden["speed_top_weighted_slider_factor"])
    else:
        aim_slider_breaks = 0.0
        speed_slider_breaks = 0.0

    # ── multiplier ──
    multiplier = BASE_MULTIPLIER
    if "NF" in mods:
        multiplier *= max(0.90, 1.0 - 0.02 * effective)
    if "SO" in mods and total > 0:
        multiplier *= 1.0 - (spinners / total) ** 0.85
    if "RX" in mods:
        ok_mult = 0.75 * (max(0.0, 1.0 - overall_difficulty / 13.33) if overall_difficulty > 0 else 1.0)
        meh_mult = max(0.0, 1.0 - (overall_difficulty / 13.33) ** 5 if overall_difficulty > 0 else 1.0)
        effective = min(effective + o * ok_mult + m * meh_mult, float(total))

    # ── speed deviation ──
    def speed_deviation():
        if g + o + m == 0:
            return None
        speed_note_count = hidden["speed_note_count"] + (total - hidden["speed_note_count"]) * 0.1
        rel_miss = min(float(miss), speed_note_count)
        rel_meh = min(float(m), speed_note_count - rel_miss)
        rel_ok = min(float(o), speed_note_count - rel_miss - rel_meh)
        rel_great = max(0.0, speed_note_count - rel_miss - rel_meh - rel_ok)
        return _calculate_deviation(rel_great, rel_ok, rel_meh, great_win, ok_win, meh_win)

    speed_dev = speed_deviation()

    # ── aim ──
    aim_value = 0.0
    aim_difficulty = float(diff["aim"])
    if "AP" not in mods:
        a_dsl = hidden["aim_difficult_slider_count"]
        if sliders > 0 and a_dsl > 0:
            if using_classic:
                est_improper = clamp(min(float(total_imperfect), float(max_combo - score_max_combo)), 0.0, a_dsl)
            else:
                est_improper = clamp(float(count_slider_ends_dropped + count_slider_tick_miss), 0.0, a_dsl)
            nerf = (1.0 - diff["slider_factor"]) * (1.0 - est_improper / a_dsl) ** 3 + diff["slider_factor"]
            aim_difficulty *= nerf
        aim_value = 4.0 * (aim_difficulty ** 3)
        length_bonus = 0.95 + 0.35 * min(1.0, total / 2000.0) + ((math.log10(total / 2000.0) * 0.5) if total > 2000 else 0.0)
        aim_value *= length_bonus
        if effective > 0:
            relevant = min(effective + aim_slider_breaks, float(total_imperfect + count_slider_tick_miss))
            aim_value *= _miss_penalty(relevant, hidden["aim_difficult_strain_count"])
        if "BL" in mods:
            aim_value *= 1.3 + (total * (0.0016 / (1.0 + 2.0 * effective)) * (acc ** 16)) * (1.0 - 0.003 * drain_rate * drain_rate)
        elif "TC" in mods:
            sf = diff["slider_factor"]
            high = 0.5 + (sf ** 6) / 2.0
            low = sf ** 6
            bonus = 0.0275 + 0.025 * (12.0 - max(ar, 7.0)) * high
            if ar < 7.0:
                bonus += 0.025 * (7.0 - max(ar, 0.0)) * low
            if ar < 0.0:
                bonus += 0.025 * (1.0 - 1.5 ** ar) * low
            aim_value *= 1.0 + bonus
        aim_value *= acc

    # ── speed ──
    speed_value = 0.0
    speed_difficulty = float(diff["speed"])
    if "RX" not in mods and speed_dev is not None:
        speed_value = 4.0 * (speed_difficulty ** 3)
        if effective > 0:
            relevant = min(effective + speed_slider_breaks, float(total_imperfect + count_slider_tick_miss))
            speed_value *= _miss_penalty(relevant, hidden["speed_difficult_strain_count"])
        if "BL" in mods:
            speed_value *= 1.12
        raw_speed = 4.0 * (speed_difficulty ** 3)
        cutoff = 100.0 + 220.0 * ((22.0 / speed_dev) ** 6.5)
        if raw_speed <= cutoff:
            speed_nerf = 1.0
        else:
            adjusted = 50.0 * (math.log((raw_speed - cutoff) / 50.0 + 1.0) + cutoff / 50.0)
            t = 1.0 - reverse_lerp(speed_dev, 22.0, 27.0)
            adjusted = lerp(adjusted, raw_speed, t)
            speed_nerf = adjusted / raw_speed
        speed_value *= speed_nerf
        effective_hit_window = 20.0 * ((4.0 / speed_difficulty) ** 0.35)
        effective_acc = erf(effective_hit_window / speed_dev)
        speed_value *= effective_acc ** 2

    # ── accuracy ──
    accuracy_value = 0.0
    if "RX" not in mods:
        amount = circles + (0 if (using_classic and not using_score_v2) else sliders)
        if amount > 0:
            better = ((g - max(total - amount, 0)) * 6.0 + o * 2.0 + m) / (amount * 6.0)
        else:
            better = 0.0
        if better < 0.0:
            better = 0.0
        accuracy_value = (1.52163 ** overall_difficulty) * (better ** 24) * 2.83
        if amount < 1000:
            accuracy_value *= (amount / 1000.0) ** 0.3
        else:
            accuracy_value *= (amount / 1000.0) ** 0.1
        if "BL" in mods:
            accuracy_value *= 1.14
        elif "TC" in mods:
            accuracy_value *= 1.0 + 0.08 * reverse_lerp(ar, 11.5, 10.0)

    # ── flashlight ──
    flashlight_value = 0.0
    if "FL" in mods and diff.get("flashlight") is not None:
        fl_diff = float(diff["flashlight"])
        flashlight_value = 25.0 * (fl_diff ** 2)
        if effective > 0:
            flashlight_value *= 0.97 * ((1.0 - (effective / total) ** 0.775) ** (effective ** 0.875))
        combo_scaling = 1.0 if max_combo <= 0 else min((score_max_combo ** 0.8) / (max_combo ** 0.8), 1.0)
        flashlight_value *= combo_scaling
        flashlight_value *= 0.5 + acc / 2.0

    # ── reading ──
    reading_value = 4.0 * (float(diff["reading"]) ** 3)
    if effective > 0:
        reading_value *= _miss_penalty(effective + aim_slider_breaks, hidden["reading_difficult_note_count"])
    reading_value *= acc ** 3

    # ── cognition (reading + flashlight) ──
    if reading_value <= 0.0:
        cognition = flashlight_value
    elif flashlight_value <= 0.0:
        cognition = reading_value
    else:
        cognition = norm(NORM_EXPONENT, [reading_value, flashlight_value * clamp(flashlight_value / reading_value, 0.25, 1.0)])

    total_value = norm(NORM_EXPONENT, [aim_value, speed_value, accuracy_value, cognition]) * multiplier

    result.update({
        "pp": total_value,
        "aim": aim_value,
        "speed": speed_value,
        "accuracy_pp": accuracy_value,
        "reading": reading_value,
        "flashlight": flashlight_value,
        "cognition": cognition,
        "effective_miss_count": effective,
    })
    return result


# ─────────────────────────── Target counts / plan ─────────────────────────────

J_GREAT, J_OK, J_MEH, J_MISS = "g", "o", "m", "x"


class SplitMix64:
    """Tiny deterministic PRNG shared with the Rust port."""

    def __init__(self, seed):
        self.state = seed & 0xFFFFFFFFFFFFFFFF

    def next_u64(self):
        self.state = (self.state + 0x9E3779B97F4A7C15) & 0xFFFFFFFFFFFFFFFF
        z = self.state
        z = ((z ^ (z >> 30)) * 0xBF58476D1CE4E5B9) & 0xFFFFFFFFFFFFFFFF
        z = ((z ^ (z >> 27)) * 0x94D049BB133111EB) & 0xFFFFFFFFFFFFFFFF
        return (z ^ (z >> 31)) & 0xFFFFFFFFFFFFFFFF

    def below(self, n):
        if n <= 1:
            return 0
        return self.next_u64() % n


def normalize_counts(inp):
    c = inp["counts"]
    g = int(c["great"])
    o = int(c["ok"])
    m = int(c["meh"])
    miss = int(c["miss"])
    objs = inp["objects"]
    circles = int(objs["circles"])
    sliders = int(objs["sliders"])
    spinners = int(objs["spinners"])
    total = circles + sliders + spinners
    eligible = circles + sliders
    requested = g + o + m + miss

    err = None
    if g < 0 or o < 0 or m < 0 or miss < 0:
        err = "negative count"
    elif total <= 0:
        err = "no objects"
    elif requested > total:
        err = "counts exceed object count"
    elif o + m > eligible:
        err = "ok+meh exceed non-spinner objects"
    remaining = max(0, total - requested) if err is None else 0
    return {
        "great": g, "ok": o, "meh": m, "miss": miss,
        "total_great": g + remaining, "remaining": remaining,
        "total": total, "eligible": eligible, "requested": requested,
        "valid": err is None, "error": err,
    }


def _pick_evenly(rng, pool, k):
    """Pick k indices spread across the pool, removing them as we go."""
    chosen = []
    for i in range(k):
        n = len(pool)
        start = (i * n) // k
        end = max(start + 1, ((i + 1) * n) // k)
        idx = start + rng.below(min(end, n) - start)
        chosen.append(pool.pop(idx))
    return chosen


def build_plan(inp):
    kinds = inp["objects"]  # list of "c" (circle), "s" (slider), "p" (spinner)
    c = inp["counts"]
    total = len(kinds)
    counts = {"great": int(c["great"]), "ok": int(c["ok"]), "meh": int(c["meh"]), "miss": int(c["miss"])}
    circles = sum(1 for k in kinds if k == "c")
    sliders = sum(1 for k in kinds if k == "s")
    spinners = sum(1 for k in kinds if k == "p")
    norm = normalize_counts({"counts": counts, "objects": {"circles": circles, "sliders": sliders, "spinners": spinners}})
    if not norm["valid"]:
        return {"ok": False, "error": norm["error"], "judgements": []}

    rng = SplitMix64(int(inp.get("seed", 1)))
    labels = [J_GREAT] * total
    # Pool of non-spinner indices, in time order (input order).
    pool = [i for i, k in enumerate(kinds) if k != "p"]
    ok, meh, miss = counts["ok"], counts["meh"], counts["miss"]
    # Spinners can only take extra misses once every non-spinner slot is needed.
    non_spinner_miss = min(miss, max(0, len(pool) - ok - meh))
    spinner_miss = miss - non_spinner_miss
    # Prefer misses on circles (never costs slider combo), otherwise anywhere.
    circle_pool = [i for i in pool if kinds[i] == "c"]
    slider_pool = [i for i in pool if kinds[i] == "s"]
    if non_spinner_miss <= len(circle_pool):
        for idx in _pick_evenly(rng, circle_pool, non_spinner_miss):
            labels[idx] = J_MISS
            pool.remove(idx)
    else:
        for idx in circle_pool:
            labels[idx] = J_MISS
            pool.remove(idx)
        rest = non_spinner_miss - len(circle_pool)
        for idx in _pick_evenly(rng, pool, rest):
            labels[idx] = J_MISS
    spinner_indices = [i for i, k in enumerate(kinds) if k == "p"]
    for idx in _pick_evenly(rng, spinner_indices, spinner_miss):
        labels[idx] = J_MISS
    for idx in _pick_evenly(rng, pool, meh):
        labels[idx] = J_MEH
    for idx in _pick_evenly(rng, pool, ok):
        labels[idx] = J_OK

    eff = norm
    return {
        "ok": True,
        "error": None,
        "judgements": labels,
        "counts": {
            "great": eff["total_great"], "ok": ok, "meh": meh, "miss": miss,
        },
    }


# ─────────────────────────── CLI ─────────────────────────────────────────────


def main(argv):
    if len(argv) < 3:
        sys.stderr.write("usage: glide_ref.py <predict|normalize|plan> <json>\n")
        return 2
    cmd = argv[1]
    try:
        inp = json.loads(argv[2])
    except json.JSONDecodeError as e:
        sys.stderr.write(f"invalid json: {e}\n")
        return 2
    try:
        if cmd == "predict":
            out = compute_pp(inp)
        elif cmd == "normalize":
            out = normalize_counts(inp)
        elif cmd == "plan":
            out = build_plan(inp)
        else:
            sys.stderr.write(f"unknown command: {cmd}\n")
            return 2
    except (KeyError, TypeError, ValueError, ZeroDivisionError, OverflowError) as e:
        out = {"error": f"{type(e).__name__}: {e}"}
    sys.stdout.write(json.dumps(out, sort_keys=True) + "\n")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
