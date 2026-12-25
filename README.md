# Glide for osu!lazer

A stats planner, live overlay and cursor + key driver for osu!lazer, written in
Rust. It reads the hovered map and the live game clock from Tosu, predicts the
accuracy / PP / grade of a run before you play it, shows your live progress
against the target in a click-through overlay, and can play the map on your
behalf. One window covers **osu!standard**, **osu!taiko**, **osu!catch** and
**osu!mania** — the game-mode tabs on the left side switch between them (see
[osu!mania mode](#osumania-mode)).

This is a single-player practice tool. Do not use it in ranked or multiplayer
matches — check osu!'s terms before running it online.

## What it does

- **Predicts** accuracy, PP and grade for the map currently hovered in osu!,
  using a built-in port of the official osu!lazer PP formula and the star
  ratings Tosu reads from the game (mods included)
- **Target counts** — type the Great / Ok / Meh / Miss counts you want; every
  unassigned object is filled in as a Great, and over-total counts are
  rejected. The target resets automatically when the map changes
- **Click-through overlay** — transparent, always-on-top panel on the left
  side: target vs. live accuracy, PP, grade, counts and deltas during play.
  Toggle with **F8** or the Overlay button
- **Bot** — follows the beatmap object-by-object using Tosu's WebSocket, taps
  Z/X on circles and slider heads, holds through sliders and spinners.
  **Q** starts it (perfect run by default, or exactly the custom counts you
  entered), **W** stops it

## Folder contents

|File|Purpose|
|----|-------|
|`glide-rs/`|The Rust workspace: `glide-core` (PP, plan, Tosu, input, bot), `glide-cli`, `glide-app` (GUI + overlay)|
|`glide-rs/target/release/glide.exe`|The built app|
|`tosu-src/`|Tosu v4.27.0 source (the memory reader built into Glide)|
|`glide-rs/crates/glide-app/assets/tosu.exe`|The compiled Tosu v4.27.0 engine embedded in `glide.exe` (stored with Git LFS)|
|`launch_glide.bat`|One-click starter: opens osu!, then Glide|
|`reference/glide_ref.py`|Original Python reference used to verify the Rust port|
|`mainV1.py`|Legacy original Python bot (kept for reference, no longer used)|
|`requirements.txt`|Python deps of the legacy bot|
|`.gitignore`|Ignores caches, logs, and IDE folders|

## Getting it running

Glide has Tosu built in. The Tosu engine (v4.27.0, source in `tosu-src/`,
built into `glide.exe`) reads the live map and clock from osu!lazer and
serves them on `localhost:24050`.

1. Double-click `launch_glide.bat` (it starts osu! and Glide, skipping
   whichever are already running).
   To launch by hand, run `glide-rs\target\release\glide.exe`.
   When nothing answers on port 24050 yet, `glide.exe` unpacks its built-in
   Tosu to `%LOCALAPPDATA%\Glide\tosu` and starts it. If a Tosu is already
   running (for example your own `tosu.exe`), Glide uses that one instead.
2. Pick the game mode with the tabs on the left of the Glide window: **osu!**
   for osu!standard, **osu!mania** for osu!mania.
3. Hover a map in osu! — Glide loads the map, cover and stats from Tosu.
4. Optionally type the Great / Ok / Meh / Miss counts you want in **Target
   counts** to preview that run's accuracy, PP and grade.
5. In osu!, when the music starts press **Q** to start the bot (or arm it
   from Glide first — it starts by itself when the play begins).
6. Press **W** any time to stop. Press **F8** to show / hide the overlay.

## Controls

|Key|Action|
|---|------|
|Q|Start the bot — a perfect run, or exactly the counts entered in Target counts|
|W|Stop the bot|
|F8|Show / hide the click-through overlay|

Q, W and F8 work while osu! or Glide is the foreground window (they are
ignored while you are typing in a count field in Glide).

### Bot modes

- **Perfect run (no custom counts):** the bot hits every object as a Great.
- **Target run (custom counts entered):** the bot plays so the result matches
  the Great / Ok / Meh / Miss counts entered in Glide. Changing the map clears
  the counts and returns to perfect run.

The bot reads hit objects from Tosu, so Tosu must be able to find your selected
`.osu` file.

## Rebuilding

Requires Rust (stable) with a linker (this machine uses the portable WinLibs
MinGW-w64 toolchain in `Downloads\winlibs-mingw`):

```
cd glide-rs
cargo build --release -p glide-app
cargo test --workspace
```

`glide-cli` exposes the core prediction as a JSON-in / JSON-out tool and is
diff-tested against `reference/glide_ref.py`.

## Notes

- Cursor scale is fixed at 1.0 (1920×1080 playfield mapping).
- Default tap keys are Z and X.
- PP predictions use Tosu's star data and the mods currently active in osu!.
- The embedded Tosu engine is GPL-3.0 (see `tosu-src/LICENSE`).

## osu!mania mode

Click the **osu!mania** tab on the left side of the Glide window to switch the
same window to osu!mania. Click **osu!** to go back to osu!standard. Each tab
keeps its own map, target counts and overlay state; a running or armed bot is
stopped when you switch.

- **Predicts** accuracy, PP and grade for the hovered osu!mania map, using the
  star rating and hit windows Tosu reads from the game (mods included) and a
  port of osu!lazer's mania PP formula (`ManiaPerformanceCalculator`):
  - accuracy counts a Perfect as 305 and a Great as 300; the PP formula uses
    its own accuracy where a Perfect counts as 320
  - grade: SS when every judgement is a Perfect or Great, then S ≥ 95 %,
    A ≥ 90 %, B ≥ 80 %, C ≥ 70 %, D below that
- **Target counts** — type the Perfect / Great / Good / Ok / Meh / Miss counts
  you want. In osu!lazer every hold note gives two judgements (head press and
  tail release), so a map has `notes + 2 × holds` judgement slots. Blank fields
  count as 0 and every unfilled slot is filled as a Perfect. Over-total counts
  are rejected. The target resets automatically when the map changes.
- **Bot** — plays the map by pressing the column keys: taps normal notes,
  holds hold notes from head to tail. With no counts entered it plays a
  **perfect run** (every judgement a Perfect); with counts entered it follows
  the **target run** (each judgement is timed into its own hit window, Misses
  are skipped).
- **Overlay** — target vs. live accuracy, PP, grade, counts and deltas, plus
  perfect-run / target prediction before the play.
- Maps in other modes are ignored; open an osu!mania map. The Random mod
  shuffles columns every play, so the bot refuses to start with it (prediction
  still works). The Mirror mod is handled.

### osu!mania keys

The bot uses osu!lazer's default mania key bindings for the map's key count:

| Keys | Columns |
|------|---------|
| 1K | Space |
| 2K | F J |
| 3K | F Space J |
| 4K | D F J K |
| 5K | D F Space J K |
| 6K | S D F J K L |
| 7K | S D F Space J K L |
| 8K | A S D F J K L ; |
| 9K | A S D F Space J K L ; |
| 10K | A S D F V N J K L ; |

If your osu!mania keys are different, create `%APPDATA%\glide\keys.txt` with
one line of up to 10 key names in column order, separated by spaces (letters
such as `A`–`Z`, digits, `Space` and `Semicolon`). Examples: `D F J K` for 4K,
`S D F Space J K L` for 7K. The file applies to all maps; the first keys on the
line are used for the map's columns.

### osu!mania verification

`glide-cli` has osu!mania commands (`mania-predict`, `mania-normalize`,
`mania-plan`, `mania-parse`, `mania-snapshot`) next to the osu!standard ones.
`reference/mania_eval.py` lists the osu!mania maps in lazer's file store, and
`reference/mania_check.py` checks the CLI against Tosu's lazer mania PP
calculator and the formulas above:

```
cd glide-rs
cargo build --release -p glide-cli
cd ..
python reference/mania_check.py
```

The mania core has its own unit tests in `glide-rs/crates/glide-core/src/mania/`;
`cargo test -p glide-core --release` runs them together with the osu!standard
tests.
