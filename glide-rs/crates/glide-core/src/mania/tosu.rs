//! Tosu v2 WebSocket snapshot parsing (ws://127.0.0.1:24050/websocket/v2).

use crate::mania::pp::ManiaWindows;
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
    /// Mod-adjusted mania hit windows reported by Tosu (`stats.hitWindow`),
    /// already divided by the clock rate. `None` when any window is missing.
    pub mania_windows: Option<ManiaWindows>,
    pub live_ms: Option<f64>,
    pub first_object_ms: i64,
    pub last_object_ms: i64,
    pub mp3_length: i64,
}

impl BeatmapInfo {
    pub fn title_line(&self) -> String {
        format!("{} - {}", self.artist, self.title)
    }

    /// Mania hit windows in real-time ms (after clock rate).
    ///
    /// Prefers the windows Tosu computed for the current mods (`stats.hitWindow`
    /// keys perfect/great/good/ok/meh/miss), and falls back to the lazer OD
    /// formula when Tosu did not send a complete set.
    pub fn hit_windows(&self, rate: f64, classic: bool, score_v2: bool) -> ManiaWindows {
        if let Some(w) = self.mania_windows {
            if w.is_valid() {
                return w;
            }
        }
        ManiaWindows::from_od(self.od_converted, rate, classic, score_v2)
    }

    /// True when the snapshot describes a native osu!mania beatmap.
    pub fn is_mania(&self) -> bool {
        self.mode.eq_ignore_ascii_case("mania")
    }

    /// Mania key count after key mods: `round(cs_converted)`, 1..=10.
    pub fn mania_keys(&self) -> usize {
        let k = self.cs_converted.round();
        if k.is_finite() && k >= 1.0 {
            (k as i64).clamp(1, 10) as usize
        } else {
            4
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct HitCounts {
    /// Mania Perfect (rainbow 300 / MAX); Tosu sends it as `geki`.
    pub perfect: i64,
    pub great: i64,
    /// Mania Good (200); Tosu sends it as `katu`.
    pub good: i64,
    pub ok: i64,
    pub meh: i64,
    pub miss: i64,
    pub slider_breaks: i64,
    pub slider_end_hits: i64,
    pub small_tick_hits: i64,
    pub large_tick_hits: i64,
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
}

impl PlayInfo {
    pub fn mods_or_perfect(&self) -> Vec<String> {
        self.mods.clone()
    }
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
    /// Active osu! ruleset from Tosu's settings ("osu", "taiko", "fruits",
    /// "mania"). This is the ruleset the game is playing in; `beatmap.mode`
    /// is the .osu file's own mode, which differs for converted beatmaps.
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

fn parse_hits(v: Option<&Value>) -> HitCounts {
    let Some(h) = v else {
        return HitCounts::default();
    };
    HitCounts {
        perfect: int_or(h, "/geki", 0),
        great: int_or(h, "/300", 0),
        good: int_or(h, "/katu", 0),
        ok: int_or(h, "/100", 0),
        meh: int_or(h, "/50", 0),
        miss: int_or(h, "/0", 0),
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
    let mut snap = Snapshot {
        received_at,
        client: get(v, "/client").and_then(|x| x.as_str()).unwrap_or("").to_string(),
        state: string(v, "/state/name"),
        paused: get(v, "/game/paused").and_then(|x| x.as_bool()).unwrap_or(false),
        focused: get(v, "/game/focused").and_then(|x| x.as_bool()).unwrap_or(true),
        ..Default::default()
    };
    if snap.state.is_empty() {
        snap.state = "menu".to_string();
    }
    snap.ruleset = string(v, "/settings/mode/name").to_ascii_lowercase();
    if snap.ruleset.is_empty() {
        snap.ruleset = string(v, "/play/mode/name").to_ascii_lowercase();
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
            let hw = |k: &str| num_or(b, &format!("/stats/hitWindow/{k}"), 0.0);
            let mw = ManiaWindows {
                perfect: hw("perfect"),
                great: hw("great"),
                good: hw("good"),
                ok: hw("ok"),
                meh: hw("meh"),
                miss: hw("miss"),
            };
            let mania_windows = if mw.is_valid() { Some(mw) } else { None };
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
                mania_windows,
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

/// Active (non-classic) rate of the current play; defaults to 1.0.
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
        // Disconnected: retry (original waits 3 s, we ramp up to that).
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
    fn parses_mania_snapshot() {
        let json = r#"{
            "client":"lazer","state":{"name":"play"},"game":{"paused":false,"focused":true},
            "folders":{"songs":"C:/store"},
            "files":{"beatmap":"c/c5/map.osu","background":"b/bg.jpg"},
            "beatmap":{
                "checksum":"abc123","artist":"A","title":"T","version":"4K Easy","mapper":"M",
                "mode":{"name":"mania"},
                "stats":{
                    "stars":{"total":1.5,"aim":0.0,"speed":0.0},
                    "od":{"original":6.5,"converted":6.5},
                    "cs":{"original":4.0,"converted":4.0},
                    "hp":{"original":7.0,"converted":7.0},
                    "ar":{"original":5.0,"converted":5.0},
                    "objects":{"circles":231,"sliders":0,"spinners":0,"holds":3,"total":234},
                    "maxCombo":240,
                    "hitWindow":{"perfect":14.5,"great":35.5,"good":68.5,"ok":98.5,"meh":122.5,"miss":159.5}
                },
                "time":{"live":1234.0,"firstObject":1000,"lastObject":60000,"mp3Length":90000}
            },
            "play":{
                "playerName":"p","score":1000,"accuracy":98.5,
                "hits":{"geki":10,"300":2,"katu":1,"100":1,"50":1,"0":1,"sliderBreaks":0},
                "combo":{"current":5,"max":7},
                "pp":{"current":1.2,"fc":2.3},
                "mods":{"name":"NFDT","rate":1.5,"array":[{"acronym":"NF"},{"acronym":"DT"}]},
                "rank":{"current":"A"}
            }
        }"#;
        let snap = parse_message(json, Instant::now()).expect("valid json");
        assert_eq!(snap.state, "play");
        let bm = snap.beatmap.expect("beatmap");
        assert_eq!(bm.mode, "mania");
        assert!(bm.is_mania());
        assert_eq!(bm.mania_keys(), 4);
        assert_eq!(bm.circles, 231);
        assert_eq!(bm.holds, 3);
        let w = bm.hit_windows(1.5, false, false).expect_valid();
        assert!((w.perfect - 14.5).abs() < 1e-9);
        assert!((w.miss - 159.5).abs() < 1e-9);
        // Mania hits: geki = Perfect, 300 = Great, katu = Good.
        assert_eq!(snap.play.hits.perfect, 10);
        assert_eq!(snap.play.hits.great, 2);
        assert_eq!(snap.play.hits.good, 1);
        assert_eq!(snap.play.hits.ok, 1);
        assert_eq!(snap.play.hits.meh, 1);
        assert_eq!(snap.play.hits.miss, 1);
        assert_eq!(snap.play.mods, vec!["NF", "DT"]);
        assert!((snap.play.rate - 1.5).abs() < 1e-9);
        assert_eq!(bm.live_ms, Some(1234.0));
        assert!(snap.beatmap_path.is_some());
    }

    #[test]
    fn missing_hit_windows_fall_back_to_od_formula() {
        let json = r#"{"state":{"name":"play"},"beatmap":{"checksum":"x","mode":{"name":"mania"},
            "stats":{"od":{"original":8.0,"converted":8.0},"cs":{"original":7.0,"converted":7.0},
                     "objects":{"circles":10,"holds":0,"total":10}}}}"#;
        let snap = parse_message(json, Instant::now()).expect("valid json");
        let bm = snap.beatmap.expect("beatmap");
        assert!(bm.mania_windows.is_none());
        assert_eq!(bm.mania_keys(), 7);
        let w = bm.hit_windows(1.0, false, false);
        assert!((w.perfect - 16.5).abs() < 1e-9);
        assert!((w.great - 40.5).abs() < 1e-9);
        // Real-time at DT 1.5x from the same map-time OD windows.
        let dt = bm.hit_windows(1.5, false, false);
        assert!((dt.perfect - 24.5 / 1.5).abs() < 1e-9);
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
    fn parses_active_ruleset() {
        let json = r#"{"state":{"name":"selectPlay"},"settings":{"mode":{"number":3,"name":"mania"}},
            "beatmap":{"checksum":"x","mode":{"name":"osu"},"stats":{"objects":{"total":10}}}}"#;
        let snap = parse_message(json, Instant::now()).expect("valid json");
        assert_eq!(snap.ruleset, "mania");
        let bm = snap.beatmap.expect("beatmap");
        // The file's own mode differs: this is a standard map converted to mania.
        assert_eq!(bm.mode, "osu");
        assert!(!bm.is_mania());

        // Without settings, the play mode is used as a fallback.
        let json2 = r#"{"state":{"name":"play"},"play":{"mode":{"name":"mania"}}}"#;
        let snap2 = parse_message(json2, Instant::now()).expect("valid json");
        assert_eq!(snap2.ruleset, "mania");

        // No ruleset information at all leaves it empty.
        let snap3 = parse_message(r#"{"state":{"name":"menu"}}"#, Instant::now()).unwrap();
        assert!(snap3.ruleset.is_empty());
    }

    #[test]
    fn clock_rate_fallbacks() {
        assert_eq!(clock_rate_from_mods(&["DT".into()], 1.0), 1.5);
        assert_eq!(clock_rate_from_mods(&["HT".into()], 1.0), 0.75);
        assert_eq!(clock_rate_from_mods(&["HD".into()], 1.0), 1.0);
        assert_eq!(clock_rate_from_mods(&["DT".into()], 1.25), 1.25);
    }

    trait ExpectValid {
        fn expect_valid(self) -> ManiaWindows;
    }
    impl ExpectValid for ManiaWindows {
        fn expect_valid(self) -> ManiaWindows {
            assert!(self.is_valid(), "windows not valid: {self:?}");
            self
        }
    }
}
