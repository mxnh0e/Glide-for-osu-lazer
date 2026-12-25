//! Tosu v2 WebSocket snapshot parsing (ws://127.0.0.1:24050/websocket/v2).
//!
//! `beatmap.mode` is the `.osu` file's own ruleset (a standard map converted
//! to catch still says "osu"), while `/settings/mode/name` is the ruleset
//! osu! is actually running. The catch view checks the latter.

use crate::catch::pp::Counts;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Instant;

// ─────────────────────────── Views ───────────────────────────────────────────

#[derive(Clone, Debug, Default)]
pub struct Stars {
    pub total: f64,
    pub aim: f64,
    pub speed: f64,
    pub flashlight: f64,
    pub reading: f64,
    pub slider_factor: f64,
}

#[derive(Clone, Debug, Default)]
pub struct BeatmapInfo {
    pub id: i64,
    pub set_id: i64,
    pub checksum: String,
    pub artist: String,
    pub title: String,
    pub version: String,
    pub mapper: String,
    pub source: String,
    pub mode: String,
    pub status: String,
    pub stars: Stars,
    pub ar_original: f64,
    pub ar_converted: f64,
    pub od_original: f64,
    pub od_converted: f64,
    pub cs_original: f64,
    pub cs_converted: f64,
    pub hp_original: f64,
    pub hp_converted: f64,
    pub bpm_realtime: f64,
    pub bpm_common: f64,
    pub circles: i64,
    pub sliders: i64,
    pub spinners: i64,
    pub holds: i64,
    pub objects_total: i64,
    pub max_combo: i64,
    pub live_ms: Option<f64>,
    pub first_object_ms: i64,
    pub last_object_ms: i64,
    pub mp3_length: i64,
}

impl BeatmapInfo {
    pub fn title_line(&self) -> String {
        format!("{} - {}", self.artist, self.title)
    }

    /// True when the snapshot describes a native osu!catch beatmap file.
    pub fn is_catch_file(&self) -> bool {
        self.mode.eq_ignore_ascii_case("fruits") || self.mode.eq_ignore_ascii_case("catch")
    }
}

/// Hit counts of a play / result. For osu!catch:
/// * `great` = fruits caught (legacy 300)
/// * `ok` = droplets caught (legacy 100)
/// * `meh` = tiny droplets caught (legacy 50)
/// * `miss` = missed fruits / droplets (legacy 0)
/// * `katu` = missed droplets sent by Tosu (kept for diagnostics)
#[derive(Clone, Debug, Default)]
pub struct HitCounts {
    pub great: i64,
    pub ok: i64,
    pub meh: i64,
    pub miss: i64,
    pub katu: i64,
    pub slider_breaks: i64,
    pub slider_end_hits: i64,
    pub small_tick_hits: i64,
    pub large_tick_hits: i64,
}

impl HitCounts {
    pub fn counts(&self) -> Counts {
        Counts {
            great: self.great,
            ok: self.ok,
            meh: self.meh,
            miss: self.miss,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct PlayInfo {
    pub failed: bool,
    pub player_name: String,
    pub score: i64,
    /// Percent, 0..100 (as sent by Tosu).
    pub accuracy: f64,
    pub hits: HitCounts,
    pub combo_current: i64,
    pub combo_max: i64,
    pub pp_current: f64,
    pub pp_fc: f64,
    pub pp_max_achieved: f64,
    pub pp_max_achievable: f64,
    pub mods: Vec<String>,
    pub mods_name: String,
    /// Mirror mod reflection setting (lazer): "Horizontal", "Vertical",
    /// "Both" or its numeric value 0 / 1 / 2. Empty when Mirror is not on.
    pub mirror_reflection: String,
    pub rate: f64,
    pub rank_current: String,
    pub rank_max_this_play: String,
    pub unstable_rate: f64,
    pub live_ms: Option<f64>,
}

#[derive(Clone, Debug, Default)]
pub struct ResultsInfo {
    pub player_name: String,
    pub score: i64,
    pub accuracy: f64,
    pub hits: HitCounts,
    pub mods: Vec<String>,
    pub mods_name: String,
    pub max_combo: i64,
    pub rank: String,
    pub pp: f64,
}

/// One parsed Tosu packet.
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub received_at: Instant,
    pub client: String,
    /// Tosu state name: menu, play, resultScreen, songSelect, ...
    pub state: String,
    /// True when Tosu sees the song clock standing still (paused / loading).
    pub paused: bool,
    /// True when the osu! window has keyboard focus.
    pub focused: bool,
    /// Active ruleset of osu! (`/settings/mode/name`, lowercased): "osu",
    /// "taiko", "fruits" / "catch", "mania".
    pub ruleset: String,
    pub beatmap: Option<BeatmapInfo>,
    pub play: PlayInfo,
    pub results: Option<ResultsInfo>,
    pub beatmap_path: Option<PathBuf>,
    pub background_path: Option<PathBuf>,
    pub pp_acc_table: Vec<(u32, f64)>,
}

impl Default for Snapshot {
    fn default() -> Self {
        Self {
            received_at: Instant::now(),
            client: String::new(),
            state: "menu".to_string(),
            paused: false,
            focused: true,
            ruleset: String::new(),
            beatmap: None,
            play: PlayInfo {
                accuracy: 100.0,
                rate: 1.0,
                ..Default::default()
            },
            results: None,
            beatmap_path: None,
            background_path: None,
            pp_acc_table: Vec::new(),
        }
    }
}

impl Snapshot {
    pub fn is_playing(&self) -> bool {
        self.state == "play"
    }

    pub fn is_results(&self) -> bool {
        self.state == "resultScreen"
    }

    /// True when osu! is currently running the osu!catch ruleset (lazer calls
    /// it "fruits"; older/newer builds may say "catch").
    pub fn is_catch_ruleset(&self) -> bool {
        self.ruleset.eq_ignore_ascii_case("fruits") || self.ruleset.eq_ignore_ascii_case("catch")
    }

    /// Live object counts of the play if Tosu exposes them, else 0.
    pub fn live_ms(&self) -> Option<f64> {
        self.play.live_ms.or_else(|| self.beatmap.as_ref().and_then(|b| b.live_ms))
    }
}

// ─────────────────────────── Parsing helpers ─────────────────────────────────

fn get<'a>(v: &'a Value, ptr: &str) -> Option<&'a Value> {
    v.pointer(ptr)
}

fn num(v: &Value, ptr: &str) -> Option<f64> {
    get(v, ptr).and_then(|x| x.as_f64())
}

fn num_or(v: &Value, ptr: &str, default: f64) -> f64 {
    num(v, ptr).unwrap_or(default)
}

fn int(v: &Value, ptr: &str) -> Option<i64> {
    get(v, ptr).and_then(|x| {
        x.as_i64()
            .or_else(|| x.as_f64().map(|f| f as i64))
            .or_else(|| x.as_str().and_then(|s| s.parse::<i64>().ok()))
    })
}

fn int_or(v: &Value, ptr: &str, default: i64) -> i64 {
    int(v, ptr).unwrap_or(default)
}

fn string(v: &Value, ptr: &str) -> String {
    get(v, ptr).and_then(|x| x.as_str()).unwrap_or("").to_string()
}

/// Legacy hit counts → catch hit counts. Tosu sends `300` fruits, `100`
/// droplets, `50` tiny droplets, `0` misses. Older Tosu versions send missed
/// droplets as `katu`; some builds put tiny droplets there instead, so it is
/// only used when `50` is zero (then the tiny droplets are reconstructed from
/// the map total when available).
fn parse_hits(v: Option<&Value>) -> HitCounts {
    let Some(h) = v else {
        return HitCounts::default();
    };
    let great = int_or(h, "/300", 0).max(int_or(h, "/great", 0));
    let ok = int_or(h, "/100", 0).max(int_or(h, "/ok", 0));
    let meh = int_or(h, "/50", 0).max(int_or(h, "/meh", 0));
    let miss = int_or(h, "/0", 0).max(int_or(h, "/miss", 0));
    let katu = int_or(h, "/katu", 0);
    HitCounts {
        great,
        ok,
        meh,
        miss,
        katu,
        slider_breaks: int_or(h, "/sliderBreaks", 0),
        slider_end_hits: int_or(h, "/sliderEndHits", 0),
        small_tick_hits: int_or(h, "/smallTickHits", 0),
        large_tick_hits: int_or(h, "/largeTickHits", 0),
    }
}

/// Returns (acronyms, name, rate, Mirror reflection setting).
fn parse_mods(mods: Option<&Value>) -> (Vec<String>, String, f64, String) {
    let Some(m) = mods else {
        return (Vec::new(), String::new(), 1.0, String::new());
    };
    let array = m.get("array").and_then(|a| a.as_array());
    let acronyms: Vec<String> = array
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.get("acronym").and_then(|s| s.as_str()))
                .map(|s| s.to_uppercase())
                .collect()
        })
        .unwrap_or_default();
    let name = m.get("name").and_then(|s| s.as_str()).unwrap_or("").to_string();
    let rate = m.get("rate").and_then(|x| x.as_f64()).unwrap_or(1.0);
    // Lazer sends mod settings in `array`; Mirror's axis is `reflection`.
    let mirror_reflection = array
        .and_then(|arr| {
            arr.iter().find(|x| {
                x.get("acronym")
                    .and_then(|s| s.as_str())
                    .map(|s| s.eq_ignore_ascii_case("MR"))
                    .unwrap_or(false)
            })
        })
        .and_then(|x| x.get("settings"))
        .and_then(|s| s.get("reflection"))
        .map(|v| match v {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            _ => String::new(),
        })
        .unwrap_or_default();
    (acronyms, name, rate, mirror_reflection)
}

fn resolve_file(songs: &str, rel: &str) -> Option<PathBuf> {
    if rel.is_empty() || rel == "." {
        return None;
    }
    let p = Path::new(rel);
    if p.is_absolute() {
        Some(p.to_path_buf())
    } else if songs.is_empty() {
        None
    } else {
        Some(Path::new(songs).join(p))
    }
}

/// Parse one Tosu v2 message. Returns `None` for non-JSON / unrelated payloads.
pub fn parse_message(text: &str, received_at: Instant) -> Option<Snapshot> {
    let v: Value = serde_json::from_str(text).ok()?;
    Some(parse_value(&v, received_at))
}

/// Parse an already-decoded Tosu v2 packet.
pub fn parse_value(v: &Value, received_at: Instant) -> Snapshot {
    let mut ruleset = string(v, "/settings/mode/name").to_lowercase();
    if ruleset.is_empty() {
        ruleset = string(v, "/play/mode/name").to_lowercase();
    }
    let mut snap = Snapshot {
        received_at,
        client: get(v, "/client").and_then(|x| x.as_str()).unwrap_or("").to_string(),
        state: string(v, "/state/name"),
        paused: get(v, "/game/paused").and_then(|x| x.as_bool()).unwrap_or(false),
        focused: get(v, "/game/focused").and_then(|x| x.as_bool()).unwrap_or(true),
        ruleset,
        ..Default::default()
    };
    if snap.state.is_empty() {
        snap.state = "menu".to_string();
    }

    let songs = string(v, "/folders/songs");
    let beatmap_rel = get(v, "/files/beatmap").and_then(|x| x.as_str()).unwrap_or("");
    let bg_rel = get(v, "/files/background").and_then(|x| x.as_str()).unwrap_or("");
    snap.beatmap_path = resolve_file(&songs, beatmap_rel);
    snap.background_path = resolve_file(&songs, bg_rel).filter(|p| p.is_file());

    // ── beatmap ──
    if let Some(b) = get(v, "/beatmap") {
        let total_objects = int_or(b, "/stats/objects/total", 0);
        let checksum = string(b, "/checksum");
        let has_map = total_objects > 0 || !checksum.is_empty();
        if has_map {
            let stars = Stars {
                total: num_or(b, "/stats/stars/total", 0.0),
                aim: num_or(b, "/stats/stars/aim", 0.0),
                speed: num_or(b, "/stats/stars/speed", 0.0),
                flashlight: num_or(b, "/stats/stars/flashlight", 0.0),
                reading: num_or(b, "/stats/stars/reading", 0.0),
                slider_factor: num_or(b, "/stats/stars/sliderFactor", 0.0),
            };
            snap.beatmap = Some(BeatmapInfo {
                id: int_or(b, "/id", 0),
                set_id: int_or(b, "/set", 0),
                checksum,
                artist: string(b, "/artist"),
                title: string(b, "/title"),
                version: string(b, "/version"),
                mapper: string(b, "/mapper"),
                source: string(b, "/source"),
                mode: string(b, "/mode/name"),
                status: string(b, "/status/name"),
                stars,
                ar_original: num_or(b, "/stats/ar/original", 5.0),
                ar_converted: num_or(b, "/stats/ar/converted", 5.0),
                od_original: num_or(b, "/stats/od/original", 5.0),
                od_converted: num_or(b, "/stats/od/converted", 5.0),
                cs_original: num_or(b, "/stats/cs/original", 4.0),
                cs_converted: num_or(b, "/stats/cs/converted", 4.0),
                hp_original: num_or(b, "/stats/hp/original", 5.0),
                hp_converted: num_or(b, "/stats/hp/converted", 5.0),
                bpm_realtime: num_or(b, "/stats/bpm/realtime", 0.0),
                bpm_common: num_or(b, "/stats/bpm/common", 0.0),
                circles: int_or(b, "/stats/objects/circles", 0),
                sliders: int_or(b, "/stats/objects/sliders", 0),
                spinners: int_or(b, "/stats/objects/spinners", 0),
                holds: int_or(b, "/stats/objects/holds", 0),
                objects_total: total_objects,
                max_combo: int_or(b, "/stats/maxCombo", 0),
                live_ms: num(b, "/time/live"),
                first_object_ms: int_or(b, "/time/firstObject", 0),
                last_object_ms: int_or(b, "/time/lastObject", 0),
                mp3_length: int_or(b, "/time/mp3Length", 0),
            });
        }
    }

    // ── play ──
    if let Some(p) = get(v, "/play") {
        let (mods, mods_name, rate, mirror_reflection) = parse_mods(p.get("mods"));
        snap.play = PlayInfo {
            failed: p.get("failed").and_then(|x| x.as_bool()).unwrap_or(false),
            player_name: string(p, "/playerName"),
            score: int_or(p, "/score", 0),
            accuracy: num_or(p, "/accuracy", 0.0),
            hits: parse_hits(p.get("hits")),
            combo_current: int_or(p, "/combo/current", 0),
            combo_max: int_or(p, "/combo/max", 0),
            pp_current: num_or(p, "/pp/current", 0.0),
            pp_fc: num_or(p, "/pp/fc", 0.0),
            pp_max_achieved: num_or(p, "/pp/maxAchieved", 0.0),
            pp_max_achievable: num_or(p, "/pp/maxAchievable", 0.0),
            mods,
            mods_name,
            mirror_reflection,
            rate: if rate > 0.0 { rate } else { 1.0 },
            rank_current: string(p, "/rank/current"),
            rank_max_this_play: string(p, "/rank/maxThisPlay"),
            unstable_rate: num_or(p, "/unstableRate", 0.0),
            live_ms: num(p, "/live"),
        };
    }

    // ── results screen ──
    if let Some(r) = get(v, "/resultsScreen") {
        let (mods, mods_name, _, _) = parse_mods(r.get("mods"));
        if r.get("playerName").is_some() || int(r, "/score").unwrap_or(0) > 0 {
            snap.results = Some(ResultsInfo {
                player_name: string(r, "/playerName"),
                score: int_or(r, "/score", 0),
                accuracy: num_or(r, "/accuracy", 0.0),
                hits: parse_hits(r.get("hits")),
                mods,
                mods_name,
                max_combo: int_or(r, "/maxCombo", 0),
                rank: string(r, "/rank"),
                pp: num_or(r, "/pp/current", 0.0),
            });
        }
    }

    // ── PP-vs-accuracy table ──
    if let Some(t) = get(v, "/performance/accuracy").and_then(|x| x.as_object()) {
        let mut rows: Vec<(u32, f64)> = t
            .iter()
            .filter_map(|(k, val)| {
                let acc = k.parse::<u32>().ok()?;
                let pp = val.as_f64()?;
                Some((acc, pp))
            })
            .collect();
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        snap.pp_acc_table = rows;
    }

    snap
}

/// Active rate of the current play; defaults to 1.0.
pub fn clock_rate_from_mods(mods: &[String], reported_rate: f64) -> f64 {
    if reported_rate > 0.0 && (reported_rate - 1.0).abs() > 1e-9 {
        return reported_rate;
    }
    let has = |m: &str| mods.iter().any(|x| x == m);
    if has("DT") || has("NC") {
        1.5
    } else if has("HT") || has("DC") {
        0.75
    } else {
        1.0
    }
}

// ─────────────────────────── Live WebSocket client ───────────────────────────

/// Blocking Tosu v2 WebSocket loop. Calls `on_snapshot` for every packet and
/// reconnects on failure. Returns when `stop` is set.
pub fn run_ws_client<F>(url: &str, stop: &std::sync::atomic::AtomicBool, on_snapshot: F)
where
    F: FnMut(Snapshot),
{
    run_ws_client_with_status(url, stop, on_snapshot, |_| {});
}

/// Same as [`run_ws_client`], plus `on_status(connected)` on connect/disconnect.
pub fn run_ws_client_with_status<F, S>(
    url: &str,
    stop: &std::sync::atomic::AtomicBool,
    mut on_snapshot: F,
    mut on_status: S,
) where
    F: FnMut(Snapshot),
    S: FnMut(bool),
{
    use std::sync::atomic::Ordering;
    use std::time::Duration;
    use tungstenite::Message;

    let mut wait = Duration::from_millis(500);
    while !stop.load(Ordering::Relaxed) {
        let mut announced = false;
        match tungstenite::connect(url) {
            Ok((mut ws, _response)) => {
                wait = Duration::from_millis(500);
                on_status(true);
                announced = true;
                // Short read timeout so we notice `stop` and dead sockets.
                if let tungstenite::stream::MaybeTlsStream::Plain(stream) = ws.get_mut() {
                    let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
                }
                loop {
                    if stop.load(Ordering::Relaxed) {
                        let _ = ws.close(None);
                        on_status(false);
                        return;
                    }
                    match ws.read() {
                        Ok(Message::Text(text)) => {
                            if let Some(snap) = parse_message(text.as_str(), Instant::now()) {
                                on_snapshot(snap);
                            }
                        }
                        Ok(Message::Binary(bytes)) => {
                            if let Ok(text) = std::str::from_utf8(&bytes) {
                                if let Some(snap) = parse_message(text, Instant::now()) {
                                    on_snapshot(snap);
                                }
                            }
                        }
                        Ok(Message::Close(_)) => break,
                        Ok(_) => {}
                        Err(tungstenite::Error::Io(e))
                            if matches!(
                                e.kind(),
                                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                            ) =>
                        {
                            continue;
                        }
                        Err(_) => break,
                    }
                }
            }
            Err(_) => {}
        }
        if announced || wait == Duration::from_millis(500) {
            on_status(false);
        }
        // Disconnected: retry (ramp up to 3 s).
        let deadline = Instant::now() + wait;
        while Instant::now() < deadline && !stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(50));
        }
        wait = (wait * 2).min(Duration::from_secs(3));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_catch_snapshot_and_active_ruleset() {
        let json = r#"{
            "client":"lazer","state":{"name":"play"},"game":{"paused":false,"focused":true},
            "settings":{"mode":{"number":2,"name":"fruits"}},
            "folders":{"songs":"C:/store"},
            "files":{"beatmap":"c/c5/map.osu","background":"b/bg.jpg"},
            "beatmap":{
                "checksum":"abc123","artist":"A","title":"T","version":"Insane","mapper":"M",
                "mode":{"name":"osu"},
                "stats":{
                    "stars":{"total":3.6,"aim":2.0,"speed":1.5},
                    "od":{"original":8.0,"converted":8.0},
                    "cs":{"original":4.0,"converted":4.0},
                    "hp":{"original":5.0,"converted":5.0},
                    "ar":{"original":9.0,"converted":9.0},
                    "objects":{"circles":155,"sliders":104,"spinners":0,"holds":0,"total":259},
                    "maxCombo":370
                },
                "time":{"live":1234.0,"firstObject":331,"lastObject":68342,"mp3Length":90000}
            },
            "play":{
                "playerName":"p","score":1000,"accuracy":98.5,
                "hits":{"300":350,"100":3,"50":200,"0":2,"katu":9},
                "combo":{"current":300,"max":370},
                "pp":{"current":60.0,"fc":130.0},
                "mods":{"name":"NFDT","rate":1.5,"array":[{"acronym":"NF"},{"acronym":"DT"}]},
                "rank":{"current":"A"}
            }
        }"#;
        let snap = parse_message(json, Instant::now()).expect("valid json");
        assert_eq!(snap.state, "play");
        assert_eq!(snap.ruleset, "fruits");
        assert!(snap.is_catch_ruleset());
        let bm = snap.beatmap.clone().expect("beatmap");
        // The file itself is a standard map; only the active ruleset is catch.
        assert_eq!(bm.mode, "osu");
        assert!(!bm.is_catch_file());
        assert!((bm.stars.total - 3.6).abs() < 1e-9);
        assert_eq!(snap.play.hits.great, 350);
        assert_eq!(snap.play.hits.ok, 3);
        assert_eq!(snap.play.hits.meh, 200);
        assert_eq!(snap.play.hits.miss, 2);
        assert_eq!(snap.play.hits.katu, 9);
        assert_eq!(
            snap.play.hits.counts(),
            Counts {
                great: 350,
                ok: 3,
                meh: 200,
                miss: 2
            }
        );
        assert_eq!(snap.play.mods, vec!["NF", "DT"]);
        assert!((snap.play.rate - 1.5).abs() < 1e-9);
        assert_eq!(bm.live_ms, Some(1234.0));
        assert!(snap.beatmap_path.is_some());
        assert_eq!(snap.live_ms(), Some(1234.0));
    }

    #[test]
    fn ruleset_falls_back_to_play_mode() {
        let json = r#"{"state":{"name":"play"},"play":{"mode":{"name":"fruits"}}}"#;
        let snap = parse_message(json, Instant::now()).unwrap();
        assert_eq!(snap.ruleset, "fruits");
        assert!(snap.is_catch_ruleset());
    }

    #[test]
    fn mania_ruleset_is_not_catch() {
        let json = r#"{"state":{"name":"selectPlay"},"settings":{"mode":{"name":"mania"}},"beatmap":{"checksum":"x","mode":{"name":"osu"},"stats":{"objects":{"total":10}}}}"#;
        let snap = parse_message(json, Instant::now()).unwrap();
        assert_eq!(snap.ruleset, "mania");
        assert!(!snap.is_catch_ruleset());
    }

    #[test]
    fn parses_mirror_reflection_and_custom_rate() {
        let json = r#"{"state":{"name":"play"},"play":{"mods":{"name":"MRDTHR","rate":1.25,"array":[{"acronym":"MR","settings":{"reflection":"Vertical"}},{"acronym":"DT","settings":{"speed_change":1.25}},{"acronym":"HR"}]}}}"#;
        let snap = parse_message(json, Instant::now()).expect("valid json");
        assert_eq!(snap.play.mods, vec!["MR", "DT", "HR"]);
        assert_eq!(snap.play.mirror_reflection, "Vertical");
        assert!((snap.play.rate - 1.25).abs() < 1e-9);
    }

    #[test]
    fn clock_rate_fallbacks() {
        assert_eq!(clock_rate_from_mods(&["DT".into()], 1.0), 1.5);
        assert_eq!(clock_rate_from_mods(&["HT".into()], 1.0), 0.75);
        assert_eq!(clock_rate_from_mods(&["HD".into()], 1.0), 1.0);
        assert_eq!(clock_rate_from_mods(&["DT".into()], 1.25), 1.25);
    }
}
