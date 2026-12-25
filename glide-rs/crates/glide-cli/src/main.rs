//! `glide-cli` — JSON command-line interface to the Glide prediction core.
//!
//! Contract (mirrors `reference/glide_ref.py`, used for differential testing):
//!     glide-cli predict '<json>'
//!     glide-cli normalize '<json>'
//!     glide-cli plan '<json>'
//!     glide-cli snapshot <tosu.json>     (debug helper: beatmap summary)
//!     glide-cli parse <file.osu>         (debug helper: hit object summary)
//!
//! osu!mania commands (same contract, run against `glide_core::mania`; used by
//! `reference/mania_check.py`):
//!     glide-cli mania-predict '<json>'
//!     glide-cli mania-normalize '<json>'
//!     glide-cli mania-plan '<json>'
//!     glide-cli mania-parse <file.osu | json>   (debug helper)
//!     glide-cli mania-snapshot <tosu.json>      (debug helper)
//!
//! Result is a single line of JSON on stdout with sorted keys.

use glide_core::bot::Playfield;
use glide_core::osu::parse_osu_file;
use glide_core::plan::{build_plan, normalize_counts, NormalizeInput, PlanInput};
use glide_core::pp::{compute_pp, PredictInput};
use glide_core::tosu::parse_message;
use serde::Deserialize;
use serde_json::{json, Value};
use std::io::Write;
use std::process::ExitCode;

fn usage() -> ExitCode {
    let _ = writeln!(
        std::io::stderr(),
        "usage: glide-cli <predict|normalize|plan> <json>"
    );
    ExitCode::from(2)
}

fn emit(v: &Value) -> ExitCode {
    let text = serde_json::to_string(v).unwrap_or_else(|e| format!("{{\"error\":\"{e}\"}}"));
    println!("{text}");
    ExitCode::SUCCESS
}

fn decode<T: for<'de> Deserialize<'de>>(json: &str) -> Result<T, Value> {
    serde_json::from_str::<T>(json).map_err(|e| json!({ "error": format!("ValueError: {e}") }))
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 {
        return usage();
    }
    let cmd = args[1].as_str();
    let payload = &args[2];

    if let Some(sub) = cmd.strip_prefix("mania-") {
        return mania_cmd(sub, payload);
    }

    match cmd {
        "predict" | "normalize" | "plan" => {
            let inp: Value = match serde_json::from_str(payload) {
                Ok(v) => v,
                Err(e) => {
                    let _ = writeln!(std::io::stderr(), "invalid json: {e}");
                    return ExitCode::from(2);
                }
            };
            match cmd {
                "predict" => match serde_json::from_value::<PredictInput>(inp) {
                    Ok(p) => emit(&serde_json::to_value(compute_pp(&p)).unwrap_or(Value::Null)),
                    Err(e) => emit(&json!({ "error": format!("ValueError: {e}") })),
                },
                "normalize" => match serde_json::from_value::<NormalizeInput>(inp) {
                    Ok(p) => emit(&serde_json::to_value(normalize_counts(&p)).unwrap_or(Value::Null)),
                    Err(e) => emit(&json!({ "error": format!("ValueError: {e}") })),
                },
                _ => match serde_json::from_value::<PlanInput>(inp) {
                    Ok(p) => {
                        let out = build_plan(&p.objects, p.counts, p.seed);
                        emit(&serde_json::to_value(out).unwrap_or(Value::Null))
                    }
                    Err(e) => emit(&json!({ "error": format!("ValueError: {e}") })),
                },
            }
        }
        "snapshot" => {
            // payload: path to a saved Tosu v2 JSON packet.
            let text = match std::fs::read_to_string(payload) {
                Ok(t) => t,
                Err(e) => return emit(&json!({ "error": format!("IoError: {e}") })),
            };
            let Some(snap) = parse_message(&text, std::time::Instant::now()) else {
                return emit(&json!({ "error": "invalid json" }));
            };
            let pf = Playfield::from_timing(&Default::default());
            let bm = snap.beatmap.clone();
            let out = json!({
                "client": snap.client,
                "state": snap.state,
                "beatmap": bm.as_ref().map(|b| json!({
                    "artist": b.artist, "title": b.title, "version": b.version, "mapper": b.mapper,
                    "checksum": b.checksum, "mode": b.mode, "status": b.status,
                    "stars": { "total": b.stars.total, "aim": b.stars.aim, "speed": b.stars.speed,
                               "flashlight": b.stars.flashlight, "reading": b.stars.reading,
                               "slider_factor": b.stars.slider_factor },
                    "objects": { "circles": b.circles, "sliders": b.sliders, "spinners": b.spinners, "total": b.objects_total },
                    "max_combo": b.max_combo,
                    "ar": { "original": b.ar_original, "converted": b.ar_converted },
                    "od": { "original": b.od_original, "converted": b.od_converted },
                    "hp": b.hp_converted,
                    "bpm": b.bpm_realtime,
                    "live_ms": b.live_ms, "first_object_ms": b.first_object_ms, "last_object_ms": b.last_object_ms,
                })),
                "play": {
                    "player": snap.play.player_name, "score": snap.play.score, "accuracy": snap.play.accuracy,
                    "hits": { "great": snap.play.hits.great, "ok": snap.play.hits.ok, "meh": snap.play.hits.meh, "miss": snap.play.hits.miss },
                    "combo": { "current": snap.play.combo_current, "max": snap.play.combo_max },
                    "pp": { "current": snap.play.pp_current, "fc": snap.play.pp_fc },
                    "mods": snap.play.mods, "rate": snap.play.rate, "rank": snap.play.rank_current,
                },
                "results": snap.results.as_ref().map(|r| json!({
                    "player": r.player_name, "score": r.score, "accuracy": r.accuracy,
                    "hits": { "great": r.hits.great, "ok": r.hits.ok, "meh": r.hits.meh, "miss": r.hits.miss },
                    "combo": r.max_combo, "pp": r.pp, "rank": r.rank, "mods": r.mods,
                })),
                "pp_acc_table": snap.pp_acc_table.iter().map(|(a, p)| json!({ "acc": a, "pp": p })).collect::<Vec<_>>(),
                "beatmap_path": snap.beatmap_path.as_ref().map(|p| p.display().to_string()),
                "background_path": snap.background_path.as_ref().map(|p| p.display().to_string()),
                "_debug": {
                    "hit_window": snap.beatmap.as_ref().map(|b| {
                        let hw = b.hit_window(snap.play.rate);
                        json!({ "great": hw.great, "ok": hw.ok, "meh": hw.meh })
                    }),
                    "playfield": { "left": pf.left, "top": pf.top, "width": pf.width, "height": pf.height },
                },
            });
            emit(&out)
        }
        "parse" => {
            let path = std::path::Path::new(payload);
            match parse_osu_file(path) {
                Ok(objs) => {
                    let items: Vec<Value> = objs
                        .iter()
                        .map(|o| {
                            json!({
                                "time": o.time_ms, "end": o.end_time_ms, "kind": o.kind,
                                "x": o.x, "y": o.y, "end_x": o.end_x, "end_y": o.end_y,
                                "repeats": o.slider_repeats, "curve_points": o.curve.len(), "arc_total": o.arc_total,
                            })
                        })
                        .collect();
                    emit(&json!({ "count": objs.len(), "objects": items }))
                }
                Err(e) => emit(&json!({ "error": format!("IoError: {e}") })),
            }
        }
        _ => {
            let _ = writeln!(std::io::stderr(), "unknown command: {cmd}");
            ExitCode::from(2)
        }
    }
}

/// osu!mania subcommands (`mania-predict`, `mania-normalize`, `mania-plan`,
/// `mania-parse`, `mania-snapshot`).
fn mania_cmd(cmd: &str, payload: &str) -> ExitCode {
    use glide_core::mania::{osu, plan, pp, tosu};
    match cmd {
        "predict" | "normalize" | "plan" => {
            let inp: Value = match serde_json::from_str(payload) {
                Ok(v) => v,
                Err(e) => {
                    let _ = writeln!(std::io::stderr(), "invalid json: {e}");
                    return ExitCode::from(2);
                }
            };
            match cmd {
                "predict" => match serde_json::from_value::<pp::PredictInput>(inp) {
                    Ok(p) => emit(&serde_json::to_value(pp::compute_pp(&p)).unwrap_or(Value::Null)),
                    Err(e) => emit(&json!({ "error": format!("ValueError: {e}") })),
                },
                "normalize" => match serde_json::from_value::<plan::NormalizeInput>(inp) {
                    Ok(p) => emit(
                        &serde_json::to_value(plan::normalize_counts(&p)).unwrap_or(Value::Null),
                    ),
                    Err(e) => emit(&json!({ "error": format!("ValueError: {e}") })),
                },
                _ => match serde_json::from_value::<plan::PlanInput>(inp) {
                    Ok(p) => {
                        let out = plan::build_plan(&p.objects, p.counts, p.seed);
                        emit(&serde_json::to_value(out).unwrap_or(Value::Null))
                    }
                    Err(e) => emit(&json!({ "error": format!("ValueError: {e}") })),
                },
            }
        }
        "parse" => {
            // payload: path to a .osu file; optional JSON wrapper {"path":..,"keys":..}.
            let (path, keys_override) = if payload.trim_start().starts_with('{') {
                match serde_json::from_str::<Value>(payload) {
                    Ok(v) => (
                        v.get("path").and_then(|x| x.as_str()).unwrap_or("").to_owned(),
                        v.get("keys").and_then(|x| x.as_u64()).map(|k| k as usize),
                    ),
                    Err(e) => return emit(&json!({ "error": format!("ValueError: {e}") })),
                }
            } else {
                (payload.to_owned(), None)
            };
            match osu::parse_osu_file(std::path::Path::new(&path), keys_override) {
                Ok(bm) => {
                    let items: Vec<Value> = bm
                        .objects
                        .iter()
                        .map(|o| {
                            json!({
                                "time_ms": o.time_ms,
                                "end_time_ms": o.end_time_ms,
                                "column": o.column,
                                "is_hold": o.is_hold,
                            })
                        })
                        .collect();
                    emit(&json!({
                        "mode": bm.mode,
                        "keys": bm.keys,
                        "od": bm.od,
                        "hp": bm.hp,
                        "notes": bm.notes,
                        "holds": bm.holds,
                        "slots": bm.slots(),
                        "objects": items,
                    }))
                }
                Err(e) => emit(&json!({ "error": format!("IoError: {e}") })),
            }
        }
        "snapshot" => {
            // payload: path to a saved Tosu v2 JSON packet.
            let text = match std::fs::read_to_string(payload) {
                Ok(t) => t,
                Err(e) => return emit(&json!({ "error": format!("IoError: {e}") })),
            };
            let Some(snap) = tosu::parse_message(&text, std::time::Instant::now()) else {
                return emit(&json!({ "error": "invalid json" }));
            };
            let bm = snap.beatmap.as_ref();
            let out = json!({
                "client": snap.client,
                "state": snap.state,
                "paused": snap.paused,
                "focused": snap.focused,
                "beatmap": bm.map(|b| json!({
                    "artist": b.artist, "title": b.title, "version": b.version, "mapper": b.mapper,
                    "checksum": b.checksum, "mode": b.mode, "status": b.status,
                    "is_mania": b.is_mania(),
                    "keys": b.mania_keys(),
                    "stars": { "total": b.stars.total, "aim": b.stars.aim, "speed": b.stars.speed },
                    "notes": b.circles, "holds": b.holds, "slots": b.circles + 2 * b.holds,
                    "objects_total": b.objects_total, "max_combo": b.max_combo,
                    "od": { "original": b.od_original, "converted": b.od_converted },
                    "hp": { "original": b.hp_original, "converted": b.hp_converted },
                    "cs": { "original": b.cs_original, "converted": b.cs_converted },
                    "bpm": b.bpm_realtime,
                    "hit_windows": b.mania_windows,
                    "live_ms": b.live_ms, "first_object_ms": b.first_object_ms, "last_object_ms": b.last_object_ms,
                })),
                "play": {
                    "player": snap.play.player_name, "score": snap.play.score, "accuracy": snap.play.accuracy,
                    "hits": { "perfect": snap.play.hits.perfect, "great": snap.play.hits.great,
                              "good": snap.play.hits.good, "ok": snap.play.hits.ok,
                              "meh": snap.play.hits.meh, "miss": snap.play.hits.miss },
                    "combo": { "current": snap.play.combo_current, "max": snap.play.combo_max },
                    "pp": { "current": snap.play.pp_current, "fc": snap.play.pp_fc },
                    "mods": snap.play.mods, "rate": snap.play.rate, "rank": snap.play.rank_current,
                },
                "results": snap.results.as_ref().map(|r| json!({
                    "player": r.player_name, "score": r.score, "accuracy": r.accuracy,
                    "hits": { "perfect": r.hits.perfect, "great": r.hits.great,
                              "good": r.hits.good, "ok": r.hits.ok,
                              "meh": r.hits.meh, "miss": r.hits.miss },
                    "combo": r.max_combo, "pp": r.pp, "rank": r.rank, "mods": r.mods,
                })),
                "beatmap_path": snap.beatmap_path.as_ref().map(|p| p.display().to_string()),
            });
            emit(&out)
        }
        _ => {
            let _ = writeln!(std::io::stderr(), "unknown mania command: mania-{cmd}");
            ExitCode::from(2)
        }
    }
}
