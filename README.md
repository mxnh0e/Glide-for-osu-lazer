# Glide for osu!lazer

Personal cursor + key driver for osu!lazer. Reads the live map and clock from
Tosu, then moves the cursor and taps notes on your behalf.

This is a single-player practice tool. Do not use it in ranked or multiplayer
matches — check osu!'s terms before running it online.

## What it does

- Follows the current beatmap object-by-object using Tosu's WebSocket
- Moves the cursor ahead of each note with a slight humanised arc
- Taps Z/X on circles and slider heads, holds through sliders and spinners
- Syncs when you press Q mid-song; cancels with W

## Folder contents

|File|Purpose|
|----|-------|
|`mainV1.py`|The bot itself — read the settings block at the top before running|
|`launch_set1.bat`|One-click starter: opens osu!, Tosu, then the bot|
|`requirements.txt`|Python deps (websocket-client, keyboard)|
|`.gitignore`|Ignores caches, logs, and IDE folders|

## Getting it running

Tosu is required — it reads the live map and clock from osu!lazer and serves
them over WebSocket on `localhost:24050`.

- Download Tosu: https://github.com/tosuapp/tosu/releases/download/v4.19.2/tosu-windows-v4.19.2.zip
- Tosu project: https://github.com/tosuapp/tosu

Extract the archive and run `tosu.exe` before starting Glide.

1. Open osu!lazer and select a map.
2. Start Tosu so its WebSocket listens on `localhost:24050`.
3. Double-click `launch_set1.bat` (or run `python mainV1.py` directly).
4. When the music starts, press **Q** to arm and sync.
5. Press **W** any time to stop.

## Things you can tune

Edit the constants near the top of `mainV1.py`:

|Constant|What it changes|
|--------|---------------|
|`GAME_OFFSET_MS`|Global timing nudge — negative = earlier|
|`MOVE_TREMOR_PX`|How much the cursor drifts while moving|
|`ARC_AMPLITUDE`|Curve bow on long relaxed jumps|
|`MOVE_FRAME_MS`|Cursor update rate (lower = smoother)|
|`HUMAN_MOVE` / `HUMAN_TAP`|Turn easing / jitter on or off|

## Controls

|Key|Action|
|---|------|
|Q|Arm / sync in **perfect mode** — bot plays as accurately as possible|
|E|Arm / sync in **imperfect mode** — random misses, timing mess-ups, hold screw-ups; different every run|
|W|Cancel or stop the run|

### Two modes

**Perfect mode (Q):** The bot hits every note within its hit window, with tight humanized timing. Use this when you want the bot to play reliably.

**Imperfect mode (E):** The bot intentionally plays like an unreliable human:
- ~8% chance to skip any tap entirely (complete miss)
- ~6% chance to hit way early or late (±120 ms)
- ~10% chance to hold a key way too short or way too long
- Results are random and different every run — one time you might get 104 great / 275 ok / 20 miss, another time you could fail the map entirely

This mode is for testing, practice against inconsistency, or just chaos.

The bot reads hit objects from Tosu, so Tosu must be able to find your selected `.osu` file in your songs folder.

## Notes

- Cursor scale is fixed at 1.0 (1920×1080 playfield mapping).
- Default tap keys are Z and X.
- Sync is approximate per song — adjust `GAME_OFFSET_MS` if notes feel early or late.
