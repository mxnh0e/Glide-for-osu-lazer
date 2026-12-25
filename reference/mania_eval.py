#!/usr/bin/env python3
"""Scan the osu!lazer file store for osu!mania beatmaps.

osu!lazer keeps beatmaps in `%APPDATA%/osu/files/<x>/<xy>/<sha256>` with no
file extension. This helper finds the mania ones (`.osu` files whose `[General]`
section says `Mode: 3`), parses their key count, OD and hit objects and either
prints a table or writes the whole lot as JSON for `mania_check.py`.

Usage:
    python reference/mania_eval.py                 # table of all mania maps
    python reference/mania_eval.py --json out.json # write JSON to out.json
    python reference/mania_eval.py --root DIR      # use another lazer files dir
"""

from __future__ import annotations

import argparse
import json
import os
import re
import sys
from pathlib import Path

# osu!mania hit object type bit for hold (long) notes.
HOLD_TYPE_BIT = 128
OSU_WIDTH = 512.0


def default_files_root() -> Path:
    appdata = os.environ.get("APPDATA")
    if appdata:
        return Path(appdata) / "osu" / "files"
    return Path.home() / "AppData" / "Roaming" / "osu" / "files"


def _grab(text: str, key: str) -> str:
    m = re.search(r"^" + re.escape(key) + r"\s*:\s*(.+?)\s*$", text, re.M)
    return m.group(1) if m else ""


def _to_float(value: str, default: float = 0.0) -> float:
    try:
        return float(value)
    except (TypeError, ValueError):
        return default


def _to_int(value: str, default: int = 0) -> int:
    try:
        return int(float(value))
    except (TypeError, ValueError):
        return default


def column_for(x: int, keys: int) -> int:
    """osu!lazer's ManiaBeatmapConverter column formula."""
    col = int(x * keys / OSU_WIDTH)
    return max(0, min(keys - 1, col))


def parse_mania_text(text: str) -> dict:
    """Parse an osu!mania `.osu` text into keys/OD/counts/objects."""
    keys = _to_int(_grab(text, "CircleSize"), 4)
    keys = max(1, min(10, keys))
    od = _to_float(_grab(text, "OverallDifficulty"), 5.0)
    hp = _to_float(_grab(text, "HPDrainRate"), 5.0)

    objects = []
    if "[HitObjects]" in text:
        section = text.split("[HitObjects]", 1)[1]
        for raw in section.splitlines():
            line = raw.strip()
            if not line or line.startswith("//"):
                continue
            if line.startswith("["):
                break
            parts = line.split(",")
            if len(parts) < 5:
                continue
            try:
                x = int(float(parts[0]))
                time_ms = int(float(parts[2]))
                otype = int(parts[3])
            except ValueError:
                continue
            is_hold = (otype & HOLD_TYPE_BIT) != 0
            end_time_ms = None
            if is_hold and len(parts) >= 6:
                end_raw = parts[5].split(":", 1)[0]
                try:
                    end_time_ms = int(float(end_raw))
                except ValueError:
                    is_hold = False
            if is_hold and (end_time_ms is None or end_time_ms <= time_ms):
                # A hold with no/invalid end time cannot be played as a hold.
                is_hold = False
                end_time_ms = None
            objects.append(
                {
                    "time_ms": time_ms,
                    "end_time_ms": end_time_ms,
                    "column": column_for(x, keys),
                    "is_hold": is_hold,
                    "kind": "hold" if is_hold else "note",
                }
            )

    # Same order as a beatmap decoder: by start time (stable).
    objects.sort(key=lambda o: o["time_ms"])
    notes = sum(1 for o in objects if not o["is_hold"])
    holds = sum(1 for o in objects if o["is_hold"])
    return {
        "keys": keys,
        "od": od,
        "hp": hp,
        "title": _grab(text, "Title"),
        "artist": _grab(text, "Artist"),
        "version": _grab(text, "Version"),
        "creator": _grab(text, "Creator"),
        "notes": notes,
        "holds": holds,
        "total_objects": notes + holds,
        # Lazer judges every hold note twice: head press and tail release.
        "slots": notes + 2 * holds,
        "objects": objects,
    }


def parse_mania_file(path: str | Path) -> dict | None:
    """Parse one file; returns None when it is not an osu!mania beatmap."""
    path = Path(path)
    try:
        if path.stat().st_size > 8_000_000 or path.stat().st_size < 64:
            return None
        with open(path, "rb") as f:
            head = f.read(8192)
        if b"osu file format" not in head:
            return None
        if not re.search(rb"^Mode\s*:\s*3\s*$", head, re.M):
            # Mode line normally sits near the top, but fall back to a full
            # read for unusual files whose header is longer than 8 KB.
            with open(path, "r", encoding="utf-8", errors="ignore") as f:
                full_head = f.read(65536)
            if not re.search(r"^Mode\s*:\s*3\s*$", full_head, re.M):
                return None
        text = path.read_text(encoding="utf-8", errors="ignore")
        if not re.search(r"^Mode\s*:\s*3\s*$", text, re.M):
            return None
        info = parse_mania_text(text)
        info["path"] = str(path)
        info["size"] = path.stat().st_size
        return info
    except OSError:
        return None


def scan_mania_maps(root: str | Path | None = None) -> list[dict]:
    """Find and parse every osu!mania map in a lazer file store."""
    root = Path(root) if root is not None else default_files_root()
    maps: list[dict] = []
    if not root.is_dir():
        return maps
    for dirpath, _dirnames, filenames in os.walk(root):
        for name in filenames:
            p = Path(dirpath) / name
            try:
                size = p.stat().st_size
            except OSError:
                continue
            if size > 8_000_000 or size < 64:
                continue
            info = parse_mania_file(p)
            if info is not None and info["total_objects"] > 0:
                maps.append(info)
    maps.sort(key=lambda m: (m["keys"], m["slots"], m["path"]))
    return maps


def main() -> int:
    try:
        sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    except AttributeError:
        pass
    ap = argparse.ArgumentParser(description="Scan lazer's file store for osu!mania maps")
    ap.add_argument("--root", help="lazer files directory (default: %%APPDATA%%/osu/files)")
    ap.add_argument("--json", metavar="OUT", help="write the full map list as JSON")
    ap.add_argument("--quiet", action="store_true", help="do not print the table")
    args = ap.parse_args()

    maps = scan_mania_maps(args.root)
    if args.json:
        out = Path(args.json)
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text(json.dumps(maps, indent=1), encoding="utf-8")
    if not args.quiet:
        if not maps:
            print("no osu!mania maps found under", args.root or default_files_root())
        else:
            print(f"{len(maps)} osu!mania maps")
            print(f"{'keys':>4} {'OD':>4} {'notes':>6} {'holds':>5} {'slots':>6}  title")
            for m in maps:
                label = f"{m['artist']} - {m['title']} [{m['version']}]"
                print(
                    f"{m['keys']:>4} {m['od']:>4.1f} {m['notes']:>6} {m['holds']:>5} "
                    f"{m['slots']:>6}  {label[:80]}"
                )
            print("\npaths:")
            for m in maps:
                print(" ", m["path"])
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
