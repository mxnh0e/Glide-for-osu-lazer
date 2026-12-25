#!/usr/bin/env python3
"""Differential checks for the osu!mania Glide prediction core.

Compares `glide-cli mania-*` (the osu!mania part of the main Glide app) against:
  * Tosu's lazer mania PP calculator (GET /api/calculate/pp, lazer=true, mode=3),
  * a local copy of the official lazer mania formulas,
  * the mania beatmap scan from `mania_eval.py` (parse / plan / normalize).

Usage:
    python reference/mania_check.py                 # full run (needs glide-rs/target/release/glide-cli)
    python reference/mania_check.py --limit 4       # first 4 maps only
    python reference/mania_check.py --no-tosu       # formula oracle only
    python reference/mania_check.py --skip-cli      # only check the formulas vs Tosu
    python reference/mania_check.py --cli PATH      # explicit CLI executable

Exit status: 0 when every check passes, 1 when a check fails, 2 when the CLI
has not been built yet (or another setup problem stops the run).
"""

from __future__ import annotations

import argparse
import json
import math
import os
import random
import subprocess
import sys
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
PROJECT_ROOT = HERE.parent
sys.path.insert(0, str(HERE))

try:
    from mania_eval import default_files_root, parse_mania_file, scan_mania_maps
except ImportError as exc:  # pragma: no cover
    print(f"could not import mania_eval.py (keep it next to mania_check.py): {exc}")
    raise SystemExit(2)

TYPES = ["perfect", "great", "good", "ok", "meh", "miss"]
TOSU_PARAM = {
    "perfect": "nGeki",
    "great": "n300",
    "good": "nKatu",
    "ok": "n100",
    "meh": "n50",
    "miss": "nMisses",
}
TOSU_STATE = {
    "perfect": "nGeki",
    "great": "n300",
    "good": "nKatu",
    "ok": "n100",
    "meh": "n50",
    "miss": "misses",
}
PLAN_CODES = {"P": "perfect", "G": "great", "D": "good", "O": "ok", "M": "meh", "X": "miss"}


# ─────────────────────────── Reference formulas ──────────────────────────────


def compact(obj) -> str:
    """Compact JSON for the CLI argv (keeps Windows command lines short)."""
    return json.dumps(obj, separators=(",", ":"))


def counts_dict(values: dict[str, int]) -> dict[str, int]:
    return {t: int(values.get(t, 0)) for t in TYPES}


def counts_list(c: dict[str, int]) -> list[int]:
    return [c[t] for t in TYPES]


def to_counts(vals) -> dict[str, int]:
    return {t: int(vals[i]) for i, t in enumerate(TYPES)}


def official_accuracy(c: dict[str, int]) -> float:
    """Lazer mania score accuracy: Perfect weighs 305, Great 300, ..."""
    total = sum(c.values())
    if total <= 0:
        return 0.0
    num = 305 * c["perfect"] + 300 * c["great"] + 200 * c["good"] + 100 * c["ok"] + 50 * c["meh"]
    return num / (305.0 * total)


def custom_accuracy(c: dict[str, int]) -> float:
    """Accuracy used inside the lazer mania PP formula: Perfect weighs 320."""
    total = sum(c.values())
    if total <= 0:
        return 0.0
    num = 320 * c["perfect"] + 300 * c["great"] + 200 * c["good"] + 100 * c["ok"] + 50 * c["meh"]
    return num / (320.0 * total)


def accuracy_percent(acc: float) -> float:
    """Percent rounded half-up to two decimals (matches glide_core::mania::pp)."""
    return math.floor(acc * 100.0 * 100.0 + 0.5) / 100.0


def grade(c: dict[str, int], acc: float, mods: list[str] | None = None) -> str:
    mods = [m.upper() for m in (mods or [])]
    silver = any(m in ("HD", "FL", "FI") for m in mods)
    if c["good"] + c["ok"] + c["meh"] + c["miss"] == 0:
        base = "X"  # every judgement is a Perfect or a Great -> SS
    elif acc >= 0.95:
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


def predict_formula(c: dict[str, int], stars: float, mods: list[str] | None = None) -> dict:
    mods_u = [m.upper() for m in (mods or [])]
    total = sum(c.values())
    acc = official_accuracy(c)
    cacc = custom_accuracy(c)
    mult = 1.0
    if "NF" in mods_u:
        mult *= 0.75
    if "EZ" in mods_u:
        mult *= 0.5
    star_value = 8.0 * (max(stars - 0.15, 0.05) ** 2.2) if stars > 0.0 and total > 0 else 0.0
    acc_factor = max(0.0, 5.0 * cacc - 4.0) if total > 0 else 0.0
    length_bonus = 1.0 + 0.1 * min(1.0, total / 1500.0) if total > 0 else 0.0
    difficulty_value = star_value * acc_factor * length_bonus
    pp = difficulty_value * mult if total > 0 else 0.0
    return {
        "accuracy": acc,
        "accuracy_percent": accuracy_percent(acc),
        "custom_accuracy": cacc,
        "grade": grade(c, acc, mods_u),
        "pp": pp,
        "star_value": star_value,
        "accuracy_factor": acc_factor,
        "length_bonus": length_bonus,
        "difficulty_value": difficulty_value,
        "multiplier": mult,
        "total_hits": total,
    }


# ─────────────────────────── Tosu oracle ─────────────────────────────────────


def tosu_calculate_pp(
    base_url: str,
    path: str,
    counts: dict[str, int],
    mods_bits: int | None = None,
    timeout: float = 30.0,
) -> dict:
    params = {"path": path, "lazer": "true", "mode": "3"}
    for t in TYPES:
        params[TOSU_PARAM[t]] = str(int(counts[t]))
    if mods_bits is not None:
        params["mods"] = str(int(mods_bits))
    url = base_url.rstrip("/") + "/api/calculate/pp?" + urllib.parse.urlencode(params)
    with urllib.request.urlopen(url, timeout=timeout) as resp:
        return json.loads(resp.read().decode("utf-8"))


def tosu_echoed_counts(resp: dict) -> dict[str, int]:
    state = resp.get("state", {})
    return {t: int(state.get(TOSU_STATE[t], 0)) for t in TYPES}


# ─────────────────────────── CLI helpers ─────────────────────────────────────


def find_cli(explicit: str | None) -> Path | None:
    if explicit:
        return Path(explicit)
    exe = ".exe" if os.name == "nt" else ""
    for rel in (
        f"glide-rs/target/release/glide-cli{exe}",
        f"glide-rs/target/debug/glide-cli{exe}",
        f"target/release/glide-cli{exe}",
        f"target/debug/glide-cli{exe}",
    ):
        p = PROJECT_ROOT / rel
        if p.is_file():
            return p
    return None


def run_cli(cli: Path, args: list[str], timeout: float = 30.0) -> tuple[dict | None, str]:
    try:
        proc = subprocess.run(
            [str(cli), f"mania-{args[0]}", *args[1:]],
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=timeout,
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        return None, f"could not run CLI: {exc}"
    text = proc.stdout.strip()
    if not text:
        return None, f"CLI printed nothing (stderr: {proc.stderr.strip()[:200]})"
    try:
        return json.loads(text), ""
    except json.JSONDecodeError:
        # Some builds might log lines before the JSON result.
        for line in reversed(text.splitlines()):
            line = line.strip()
            if line.startswith("{"):
                try:
                    return json.loads(line), ""
                except json.JSONDecodeError:
                    pass
        return None, f"CLI output is not JSON: {text[:200]}"


def deep_find(obj, names: tuple[str, ...]):
    """First value found for any of `names` (case-insensitive) in nested dicts."""
    wanted = {n.lower() for n in names}
    if isinstance(obj, dict):
        for k, v in obj.items():
            if k.lower() in wanted:
                return v
        for v in obj.values():
            got = deep_find(v, names)
            if got is not None:
                return got
    elif isinstance(obj, list):
        for v in obj:
            got = deep_find(v, names)
            if got is not None:
                return got
    return None


# ─────────────────────────── Case generation ─────────────────────────────────


def split_counts(total: int, fractions: dict[str, float]) -> dict[str, int]:
    """Turn fractions into whole counts summing exactly to `total`."""
    c = {t: 0 for t in TYPES}
    for t in ("great", "good", "ok", "meh", "miss"):
        c[t] = int(math.floor(total * fractions.get(t, 0.0)))
    for t in ("great", "good", "ok", "meh", "miss"):
        if c[t] < 0:
            c[t] = 0
    s = sum(c[t] for t in ("great", "good", "ok", "meh", "miss"))
    if s > total:
        # Overflow from rounding: take the excess off the largest non-perfect count.
        excess = s - total
        for t in sorted(("great", "good", "ok", "meh", "miss"), key=lambda k: -c[k]):
            take = min(c[t], excess)
            c[t] -= take
            excess -= take
            if excess == 0:
                break
    c["perfect"] = total - sum(c[t] for t in ("great", "good", "ok", "meh", "miss"))
    return counts_dict(c)


def build_cases(slots: int, map_path: str, seed: int) -> list[tuple[str, dict[str, int]]]:
    cases: list[tuple[str, dict[str, int]]] = []
    cases.append(("all_perfect", counts_dict({"perfect": slots})))
    cases.append(("all_great", counts_dict({"great": slots})))
    cases.append(("all_meh", counts_dict({"meh": slots})))
    cases.append(
        (
            "mix_60p",
            split_counts(
                slots,
                {"great": 0.15, "good": 0.08, "ok": 0.05, "meh": 0.05, "miss": 0.07},
            ),
        )
    )
    cases.append(
        (
            "mix_high",
            split_counts(
                slots,
                {"great": 0.085, "good": 0.03, "ok": 0.012, "meh": 0.008, "miss": 0.012},
            ),
        )
    )
    rng = random.Random(f"{seed}:{map_path}:{slots}")
    for i in range(3):
        # Bias towards high accuracy so PP is non-zero and varies.
        p_frac = rng.uniform(0.65, 0.97)
        weights = [rng.random() ** 2 + 0.05 for _ in range(5)]
        wsum = sum(weights)
        rest = 1.0 - p_frac
        fr = {t: rest * w / wsum for t, w in zip(("great", "good", "ok", "meh", "miss"), weights)}
        cases.append((f"random_{i + 1}", split_counts(slots, fr)))
    return cases


# ─────────────────────────── Result bookkeeping ──────────────────────────────


class Report:
    def __init__(self) -> None:
        self.passed = 0
        self.failed = 0
        self.skipped = 0
        self.failures: list[str] = []
        self.notes: list[str] = []
        self.max_pp_diff = 0.0

    def check(self, ok: bool, label: str, detail: str = "") -> bool:
        if ok:
            self.passed += 1
        else:
            self.failed += 1
            msg = f"FAIL {label}" + (f": {detail}" if detail else "")
            self.failures.append(msg)
            print(msg)
        return ok

    def skip(self, label: str, detail: str = "") -> None:
        self.skipped += 1
        print(f"SKIP {label}" + (f": {detail}" if detail else ""))

    def note(self, text: str) -> None:
        self.notes.append(text)
        print(f"NOTE {text}")


def sample_maps(maps: list[dict], limit: int | None) -> list[dict]:
    if limit is None or limit >= len(maps):
        return maps
    if limit <= 0:
        return []
    # Evenly spread the sample over the sorted list (includes small and large maps).
    if limit == 1:
        return [maps[0]]
    idxs = sorted({round(i * (len(maps) - 1) / (limit - 1)) for i in range(limit)})
    return [maps[i] for i in idxs]


# ─────────────────────────── Check sections ──────────────────────────────────


def check_predict_with_tosu(
    rep: Report, maps: list[dict], args, cli: Path | None
) -> None:
    print("\n== predict: Tosu oracle + formula vs glide-cli mania-predict ==")
    seed = args.seed
    for m in maps:
        slots = m["slots"]
        cases = build_cases(slots, m["path"], seed)
        if args.quiet_cases:
            cases = cases[:4] + cases[-1:]
        for name, counts in cases:
            label = f"{m['keys']}K {m['title'][:28]} [{m['version'][:16]}] {name}"
            if not args.no_tosu:
                try:
                    resp = tosu_calculate_pp(args.tosu, m["path"], counts)
                except (urllib.error.URLError, urllib.error.HTTPError, OSError, ValueError) as exc:
                    rep.skip(label, f"Tosu error: {exc}")
                    continue
                echoed = tosu_echoed_counts(resp)
                if echoed != counts:
                    rep.skip(
                        label,
                        f"Tosu echoed different counts {counts_list(echoed)} vs {counts_list(counts)}",
                    )
                    continue
                diff = resp.get("difficulty", {})
                if diff.get("nObjects") != m["total_objects"] or diff.get("nHoldNotes") != m["holds"]:
                    rep.skip(
                        label,
                        "Tosu map counts differ from scan: "
                        f"nObjects={diff.get('nObjects')} nHoldNotes={diff.get('nHoldNotes')} "
                        f"vs {m['total_objects']}/{m['holds']}",
                    )
                    continue
                stars = float(diff.get("stars", 0.0))
                tosu_pp = float(resp.get("pp", 0.0))
                expected = predict_formula(counts, stars, [])
                # Tosu's PP must match the local formula.
                rep.max_pp_diff = max(rep.max_pp_diff, abs(tosu_pp - expected["pp"]))
                rep.check(
                    abs(tosu_pp - expected["pp"]) <= args.pp_tol,
                    f"formula-vs-tosu {label}",
                    f"tosu={tosu_pp:.6f} formula={expected['pp']:.6f} stars={stars:.6f}",
                )
            else:
                # No Tosu: deterministic stand-in star rating so PP is non-trivial.
                stars = 2.0 + (hash(m["path"]) % 9) * 0.45
                tosu_pp = None
                expected = predict_formula(counts, stars, [])
            if cli is None:
                continue
            out, err = run_cli(
                cli,
                [
                    "predict",
                    compact({"counts": counts, "stars": stars, "mods": []}),
                ],
            )
            if out is None:
                rep.check(False, f"cli predict {label}", err)
                continue
            got_pp = float(out.get("pp", float("nan")))
            ref_pp = tosu_pp if tosu_pp is not None else expected["pp"]
            pp_diff = abs(got_pp - ref_pp)
            rep.max_pp_diff = max(rep.max_pp_diff, pp_diff)
            detail = (
                f"cli pp={got_pp:.6f} ref={ref_pp:.6f} (diff {pp_diff:.6f}) "
                f"cli acc%={out.get('accuracy_percent')} ref={expected['accuracy_percent']} "
                f"cli grade={out.get('grade')} ref={expected['grade']} counts={counts_list(counts)} stars={stars:.6f}"
            )
            ok = pp_diff <= args.pp_tol
            ok &= abs(float(out.get("accuracy_percent", "nan")) - expected["accuracy_percent"]) <= 0.011
            ok &= str(out.get("grade", "")) == expected["grade"]
            ok &= abs(float(out.get("accuracy", "nan")) - expected["accuracy"]) <= 1e-9
            ok &= abs(float(out.get("custom_accuracy", "nan")) - expected["custom_accuracy"]) <= 1e-9
            ok &= int(out.get("total_hits", -1)) == expected["total_hits"]
            # Optional breakdown fields, checked when the CLI sends them.
            for key in ("star_value", "accuracy_factor", "difficulty_value"):
                if key in out:
                    ok &= abs(float(out[key]) - expected[key]) <= max(1e-6, abs(expected[key]) * 1e-9)
            if "multiplier" in out:
                ok &= abs(float(out["multiplier"]) - expected["multiplier"]) <= 1e-12
            if "length_bonus" in out:
                ok &= abs(float(out["length_bonus"]) - expected["length_bonus"]) <= 1e-12
            rep.check(ok, f"cli-vs-oracle {label}", detail)


def check_predict_mods(rep: Report, maps: list[dict], args, cli: Path | None) -> None:
    print("\n== predict: NF / EZ multipliers vs Tosu ==")
    mod_sets = [(1, ["NF"]), (2, ["EZ"]), (3, ["NF", "EZ"])]
    targets = maps[: max(1, min(len(maps), 4))]
    for m in targets:
        counts = counts_dict({"perfect": m["slots"]})
        for bits, mods in mod_sets:
            label = f"{m['keys']}K {m['title'][:24]} [{m['version'][:14]}] mods={','.join(mods)}"
            if not args.no_tosu:
                try:
                    resp = tosu_calculate_pp(args.tosu, m["path"], counts, mods_bits=bits)
                except (urllib.error.URLError, urllib.error.HTTPError, OSError, ValueError) as exc:
                    rep.skip(label, f"Tosu error: {exc}")
                    continue
                echod = tosu_echoed_counts(resp)
                if echod != counts:
                    rep.skip(label, "Tosu echoed different counts")
                    continue
                stars = float(resp.get("difficulty", {}).get("stars", 0.0))
                tosu_pp = float(resp.get("pp", 0.0))
                expected = predict_formula(counts, stars, mods)
                rep.check(
                    abs(tosu_pp - expected["pp"]) <= args.pp_tol,
                    f"formula-vs-tosu {label}",
                    f"tosu={tosu_pp:.6f} formula={expected['pp']:.6f}",
                )
            else:
                stars = 3.25
                tosu_pp = None
                expected = predict_formula(counts, stars, mods)
            if cli is None:
                continue
            out, err = run_cli(
                cli,
                ["predict", compact({"counts": counts, "stars": stars, "mods": mods})],
            )
            if out is None:
                rep.check(False, f"cli predict {label}", err)
                continue
            got_pp = float(out.get("pp", float("nan")))
            ref_pp = tosu_pp if tosu_pp is not None else expected["pp"]
            ok = abs(got_pp - ref_pp) <= args.pp_tol
            if "multiplier" in out:
                ok &= abs(float(out["multiplier"]) - expected["multiplier"]) <= 1e-12
            ok &= str(out.get("grade", "")) == expected["grade"]
            rep.check(
                ok,
                f"cli-mod {label}",
                f"cli pp={got_pp:.6f} ref={ref_pp:.6f} expected_mult={expected['multiplier']}",
            )


def check_plan(rep: Report, maps: list[dict], args, cli: Path | None) -> None:
    print("\n== plan / normalize / parse ==")
    if not maps:
        rep.skip("plan", "no maps")
        return
    # Prefer a map with both notes and holds; fall back to the first map.
    m = next((x for x in maps if x["holds"] > 0 and x["notes"] > 0), maps[0])
    slots = m["slots"]
    seed = args.seed
    cases = build_cases(slots, m["path"], seed)[3:6]
    plan_objects = [
        {
            "kind": "hold" if o["is_hold"] else "note",
            "time_ms": o["time_ms"],
            "end_time_ms": o["end_time_ms"],
        }
        for o in m["objects"]
    ]
    for ci, (name, counts) in enumerate(cases):
        if cli is None:
            break
        payload = compact({"objects": plan_objects, "counts": counts, "seed": seed + ci})
        if len(payload) > 30000:
            rep.skip(f"plan {name}", f"payload is {len(payload)} chars (Windows argument limit is 32767)")
            continue
        out, err = run_cli(
            cli,
            [
                "plan",
                compact({"objects": plan_objects, "counts": counts, "seed": seed + ci}),
            ],
        )
        if out is None:
            rep.check(False, f"cli plan {name}", err)
            continue
        label = f"plan {m['keys']}K slots={slots} {name}"
        if not rep.check(bool(out.get("ok")), label, f"ok=false error={out.get('error')}"):
            continue
        judgements = out.get("judgements") or []
        if not rep.check(len(judgements) == len(m["objects"]), label, f"got {len(judgements)} judgements for {len(m['objects'])} objects"):
            continue
        got_counts = {t: 0 for t in TYPES}
        bad_chars = []
        bad_holds = []
        hold_tail_miss = 0
        hold_after_missed_head = 0
        for idx, (obj, code) in enumerate(zip(m["objects"], judgements)):
            code = str(code)
            want_len = 2 if obj["is_hold"] else 1
            if len(code) != want_len:
                bad_chars.append((idx, code, f"len {len(code)} != {want_len}"))
                continue
            for ch in code:
                if ch not in PLAN_CODES:
                    bad_chars.append((idx, code, f"bad code {ch!r}"))
                else:
                    got_counts[PLAN_CODES[ch]] += 1
            if obj["is_hold"] and len(code) == 2:
                head, tail = code[0], code[1]
                if head == "X" and tail not in ("X", "M"):
                    bad_holds.append((idx, code))
                if tail == "X":
                    hold_tail_miss += 1
                if head == "X":
                    hold_after_missed_head += 1
        rep.check(not bad_chars, label, f"malformed codes: {bad_chars[:4]}")
        rep.check(not bad_holds, label, f"hold with Miss head and tail better than Meh: {bad_holds[:4]}")
        rep.check(
            got_counts == counts,
            label,
            f"plan counts {counts_list(got_counts)} != requested {counts_list(counts)}",
        )
        ec = out.get("counts") or {}
        if ec:
            cli_counts = counts_dict({t: int(ec.get(t, 0)) for t in TYPES})
            rep.check(
                cli_counts == counts,
                label,
                f"output counts {counts_list(cli_counts)} != requested {counts_list(counts)}",
            )
        print(
            f"  {label}: P={got_counts['perfect']} G={got_counts['great']} D={got_counts['good']} "
            f"O={got_counts['ok']} M={got_counts['meh']} X={got_counts['miss']} "
            f"(X tails on holds: {hold_tail_miss}, X heads: {hold_after_missed_head})"
        )

    if cli is None:
        return
    # Plan rejects impossible counts.
    over = counts_dict({"perfect": slots + 1})
    out, err = run_cli(
        cli,
        ["plan", compact({"objects": plan_objects, "counts": over, "seed": 1})],
    )
    if out is None:
        rep.check(False, "plan over-total rejected", err)
    else:
        rep.check(out.get("ok") is False and bool(out.get("error")), "plan over-total rejected", f"got {out}")

    # normalize: auto-fill and validation.
    counts = cases[0][1]
    out, err = run_cli(
        cli, ["normalize", compact({"counts": counts, "slots": slots})]
    )
    if out is None:
        rep.check(False, "normalize", err)
    else:
        valid = out.get("valid", deep_find(out, ("valid",)))
        rep.check(valid is True, "normalize valid", f"got {out}")
        requested = sum(counts.values())
        remaining = slots - requested
        total_perfect = deep_find(out, ("total_perfect", "total_great", "perfect_total"))
        if total_perfect is not None:
            rep.check(
                int(total_perfect) == counts["perfect"] + remaining,
                "normalize total_perfect auto-fill",
                f"got {total_perfect}, expected {counts['perfect'] + remaining}",
            )
        rem = deep_find(out, ("remaining",))
        if rem is not None:
            rep.check(int(rem) == remaining, "normalize remaining", f"got {rem}, expected {remaining}")
    over = counts_dict({"perfect": slots + 1})
    out, err = run_cli(
        cli, ["normalize", compact({"counts": over, "slots": slots})]
    )
    if out is None:
        rep.check(False, "normalize over-total rejected", err)
    else:
        valid = out.get("valid", deep_find(out, ("valid",)))
        rep.check(valid is False, "normalize over-total rejected", f"got {out}")

    # parse: compare against the Python scan.
    out, err = run_cli(cli, ["parse", m["path"]])
    if out is None:
        rep.check(False, "parse", err)
    else:
        got_keys = deep_find(out, ("keys", "key_count", "circle_size", "cs"))
        got_od = deep_find(out, ("od", "overall_difficulty"))
        got_notes = deep_find(out, ("notes", "circles"))
        got_holds = deep_find(out, ("holds",))
        got_objects = deep_find(out, ("objects", "hit_objects", "total_objects", "count"))
        checks = []
        if got_keys is not None:
            checks.append((int(got_keys) == m["keys"], f"keys {got_keys} != {m['keys']}"))
        if got_od is not None:
            checks.append((abs(float(got_od) - m["od"]) < 1e-6, f"od {got_od} != {m['od']}"))
        if got_notes is not None:
            checks.append((int(got_notes) == m["notes"], f"notes {got_notes} != {m['notes']}"))
        if got_holds is not None:
            checks.append((int(got_holds) == m["holds"], f"holds {got_holds} != {m['holds']}"))
        if isinstance(got_objects, list):
            checks.append(
                (len(got_objects) == len(m["objects"]), f"object list len {len(got_objects)} != {len(m['objects'])}")
            )
        elif isinstance(got_objects, int):
            checks.append(
                (got_objects == m["total_objects"], f"objects {got_objects} != {m['total_objects']}")
            )
        if not checks:
            rep.check(False, "parse", f"no recognised fields in {out}")
        else:
            rep.check(all(ok for ok, _ in checks), "parse", "; ".join(d for ok, d in checks if not ok))


def check_cli_basics(rep: Report, cli: Path) -> None:
    """Formula edge cases that do not need a map."""
    print("\n== predict: edge cases ==")
    cases = [
        ("all_zero", counts_dict({}), 5.0, []),
        ("ss", counts_dict({"perfect": 500}), 4.0, []),
        ("all_great_is_ss", counts_dict({"great": 500}), 4.0, []),
        ("one_miss_95acc", counts_dict({"perfect": 967, "miss": 33}), 5.0, []),
        ("silver_hd", counts_dict({"perfect": 500}), 4.0, ["HD"]),
        ("silver_miss_not_s", counts_dict({"perfect": 499, "miss": 1}), 4.0, ["HD"]),
        ("ez_nf", counts_dict({"perfect": 500}), 4.0, ["NF", "EZ", "DT"]),
        ("low_stars", counts_dict({"perfect": 500}), 0.1, []),
        ("zero_stars", counts_dict({"perfect": 500}), 0.0, []),
        ("below_80_custom_acc", counts_dict({"perfect": 100, "great": 300, "good": 100}), 3.0, []),
    ]
    for name, counts, stars, mods in cases:
        expected = predict_formula(counts, stars, mods)
        out, err = run_cli(
            cli, ["predict", compact({"counts": counts, "stars": stars, "mods": mods})]
        )
        if out is None:
            rep.check(False, f"edge {name}", err)
            continue
        ok = abs(float(out.get("pp", "nan")) - expected["pp"]) <= 1e-6
        ok &= abs(float(out.get("accuracy", "nan")) - expected["accuracy"]) <= 1e-9
        ok &= abs(float(out.get("accuracy_percent", "nan")) - expected["accuracy_percent"]) <= 1e-9
        ok &= str(out.get("grade", "")) == expected["grade"]
        ok &= int(out.get("total_hits", -1)) == expected["total_hits"]
        rep.check(
            ok,
            f"edge {name}",
            f"got pp={out.get('pp')} acc%={out.get('accuracy_percent')} grade={out.get('grade')} "
            f"expected pp={expected['pp']:.6f} acc%={expected['accuracy_percent']} grade={expected['grade']}",
        )


# ─────────────────────────── Main ────────────────────────────────────────────


def main() -> int:
    try:
        sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    except AttributeError:
        pass
    ap = argparse.ArgumentParser(description="Differential checks for Glide for osu!mania")
    ap.add_argument("--cli", help="path to glide-cli(.exe)")
    ap.add_argument("--limit", type=int, default=None, help="check only N maps (spread over the list)")
    ap.add_argument("--seed", type=int, default=20261225)
    ap.add_argument("--tosu", default="http://127.0.0.1:24050", help="Tosu base URL")
    ap.add_argument("--pp-tol", type=float, default=0.05, help="allowed PP difference (default 0.05)")
    ap.add_argument("--no-tosu", action="store_true", help="skip Tosu; use the built-in formula oracle")
    ap.add_argument("--skip-cli", action="store_true", help="only check the formula against Tosu (no CLI)")
    ap.add_argument("--quiet-cases", action="store_true", help="use 5 of the 8 count cases per map")
    ap.add_argument("--root", help="lazer files directory (default: %%APPDATA%%/osu/files)")
    args = ap.parse_args()

    maps = scan_mania_maps(args.root or default_files_root())
    if not maps:
        print("no osu!mania maps found under", args.root or default_files_root())
        return 2
    maps = sample_maps(maps, args.limit)
    print(f"maps: {len(maps)}  (root: {args.root or default_files_root()})")

    cli: Path | None = None
    if not args.skip_cli:
        cli = find_cli(args.cli)
        if cli is None or not cli.is_file():
            print("CLI not built yet (glide-rs/target/release/glide-cli.exe was not found).")
            print("Build it with:  cd glide-rs && cargo build --release -p glide-cli")
            print("You can still check the Tosu oracle with:  python reference/mania_check.py --skip-cli")
            return 2
        print(f"cli: {cli}")

    rep = Report()
    check_predict_with_tosu(rep, maps, args, cli)
    check_predict_mods(rep, maps, args, cli)
    if cli is not None:
        check_cli_basics(rep, cli)
        check_plan(rep, maps, args, cli)

    print("\n== summary ==")
    print(f"passed: {rep.passed}  failed: {rep.failed}  skipped: {rep.skipped}  max pp diff: {rep.max_pp_diff:.6f}")
    if rep.failures:
        print("failures:")
        for f in rep.failures[:40]:
            print(" ", f)
        if len(rep.failures) > 40:
            print(f"  ... and {len(rep.failures) - 40} more")
    if cli is None and not args.skip_cli:
        return 2
    # In --skip-cli mode only the formula-vs-Tosu checks count.
    return 0 if rep.failed == 0 else 1


if __name__ == "__main__":
    raise SystemExit(main())
