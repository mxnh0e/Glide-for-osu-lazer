//! Client for Tosu's lazer PP calculator HTTP endpoint
//! (`GET /api/calculate/pp?path=..&lazer=true&mode=..`).
//!
//! The extra rulesets (taiko, catch, mania) use it for exact PP, star rating
//! and object counts of the *converted* beatmap, because those depend on the
//! ruleset's beatmap converter and difficulty calculator, which Tosu already
//! runs for every ruleset.
//!
//! Counts use the legacy hit-result slots of each mode:
//! * taiko (mode 1):  great = n300, ok = n100, miss = nMisses
//! * catch (mode 2):  great = n300 (fruits), ok = n100 (droplets),
//!                    meh = n50 (tiny droplets), good = nKatu (missed tiny
//!                    droplets), miss = nMisses (missed fruits/droplets)
//! * mania (mode 3):  perfect = nGeki, great = n300, good = nKatu,
//!                    ok = n100, meh = n50, miss = nMisses
//! * standard (mode 0): great = n300, ok = n100, meh = n50, miss = nMisses

use serde_json::Value;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

/// Tosu's default HTTP/WebSocket port.
pub const TOSU_PORT: u16 = 24050;

/// Judgement counts in the legacy Tosu slot layout (see module docs).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CalcCounts {
    pub perfect: i64,
    pub great: i64,
    pub good: i64,
    pub ok: i64,
    pub meh: i64,
    pub miss: i64,
}

/// Difficulty information returned by the calculator. Fields that do not
/// apply to the requested mode stay at 0.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CalcDifficulty {
    pub stars: f64,
    pub max_combo: i64,
    pub is_convert: bool,
    /// Mania: top-level notes + holds, and the hold notes among them.
    pub n_objects: i64,
    pub n_hold_notes: i64,
    /// Catch object counts.
    pub n_fruits: i64,
    pub n_droplets: i64,
    pub n_tiny_droplets: i64,
}

/// Result of one PP calculation.
#[derive(Clone, Debug, Default)]
pub struct CalcResult {
    pub pp: f64,
    pub difficulty: CalcDifficulty,
    /// Counts echoed by the calculator (after it fills missing objects).
    pub counts: CalcCounts,
}

/// Legacy mod bitmask from Tosu mod acronyms (same bits the game uses).
pub fn mods_bits(mods: &[String]) -> u32 {
    let mut bits = 0u32;
    for m in mods {
        let up = m.to_ascii_uppercase();
        bits |= match up.as_str() {
            "NF" => 1,
            "EZ" => 2,
            "TD" => 4,
            "HD" => 8,
            "HR" => 16,
            "SD" => 32,
            "DT" => 64,
            "RX" => 128,
            "HT" => 256,
            "NC" => 512 | 64,
            "FL" => 1024,
            "AT" => 2048,
            "SO" => 4096,
            "AP" => 8192,
            "PF" => 16384,
            // Lazer-only mods that have a legacy bit in rosu-pp.
            "CL" => 1 << 29,
            _ => 0,
        };
    }
    bits
}

/// Percent-encode one query value (RFC 3986 unreserved bytes stay as-is).
fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 16);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn query_string(path: &str, mode: u8, mods_bits: u32, c: &CalcCounts) -> String {
    let mut q = format!(
        "path={}&lazer=true&mode={}&mods={}",
        encode(path),
        mode,
        mods_bits
    );
    match mode {
        1 => {
            q.push_str(&format!(
                "&n300={}&n100={}&nMisses={}",
                c.great, c.ok, c.miss
            ));
        }
        2 => {
            q.push_str(&format!(
                "&n300={}&n100={}&n50={}&nKatu={}&nMisses={}",
                c.great, c.ok, c.meh, c.good, c.miss
            ));
        }
        3 => {
            q.push_str(&format!(
                "&nGeki={}&n300={}&nKatu={}&n100={}&n50={}&nMisses={}",
                c.perfect, c.great, c.good, c.ok, c.meh, c.miss
            ));
        }
        _ => {
            q.push_str(&format!(
                "&n300={}&n100={}&n50={}&nMisses={}",
                c.great, c.ok, c.meh, c.miss
            ));
        }
    }
    q
}

/// Decode an HTTP body that may use chunked transfer encoding.
fn decode_body(headers: &str, body: &[u8]) -> Vec<u8> {
    let chunked = headers
        .lines()
        .any(|l| {
            let l = l.to_ascii_lowercase();
            l.starts_with("transfer-encoding:") && l.contains("chunked")
        });
    if !chunked {
        return body.to_vec();
    }
    let mut out = Vec::with_capacity(body.len());
    let mut rest = body;
    loop {
        let Some(pos) = rest.windows(2).position(|w| w == b"\r\n") else {
            break;
        };
        let size_line = String::from_utf8_lossy(&rest[..pos]);
        let size_hex = size_line.split(';').next().unwrap_or("").trim();
        let Ok(size) = usize::from_str_radix(size_hex, 16) else {
            break;
        };
        rest = &rest[pos + 2..];
        if size == 0 {
            break;
        }
        if rest.len() < size {
            out.extend_from_slice(rest);
            break;
        }
        out.extend_from_slice(&rest[..size]);
        rest = &rest[size..];
        if rest.starts_with(b"\r\n") {
            rest = &rest[2..];
        }
    }
    out
}

/// Raw HTTP GET against Tosu on 127.0.0.1. Returns the response body.
fn http_get(query: &str, timeout_ms: u64) -> Result<String, String> {
    let port = std::env::var("GLIDE_TOSU_PORT")
        .ok()
        .and_then(|v| v.trim().parse::<u16>().ok())
        .filter(|p| *p > 0)
        .unwrap_or(TOSU_PORT);
    let addr: SocketAddr = ([127, 0, 0, 1], port).into();
    let timeout = Duration::from_millis(timeout_ms);
    let mut stream = TcpStream::connect_timeout(&addr, timeout)
        .map_err(|e| format!("Tosu is not reachable ({e})"))?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let req = format!(
        "GET /api/calculate/pp?{query} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nAccept-Encoding: identity\r\n\r\n"
    );
    stream
        .write_all(req.as_bytes())
        .map_err(|e| format!("could not send the request to Tosu ({e})"))?;
    let mut buf = Vec::with_capacity(4096);
    stream
        .read_to_end(&mut buf)
        .map_err(|e| format!("no reply from Tosu ({e})"))?;
    let Some(header_end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Err("malformed reply from Tosu".to_owned());
    };
    let headers = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let status_ok = headers
        .lines()
        .next()
        .map(|l| l.contains(" 200 "))
        .unwrap_or(false);
    let body = decode_body(&headers, &buf[header_end + 4..]);
    let text = String::from_utf8_lossy(&body).to_string();
    if !status_ok {
        return Err(format!("Tosu returned an error: {}", text.trim()));
    }
    Ok(text)
}

fn f(v: &Value, key: &str) -> f64 {
    v.get(key).and_then(|x| x.as_f64()).unwrap_or(0.0)
}

fn i(v: &Value, key: &str) -> i64 {
    v.get(key)
        .and_then(|x| x.as_i64().or_else(|| x.as_f64().map(|f| f as i64)))
        .unwrap_or(0)
}

/// Calculate PP for an exact set of judgements with Tosu's lazer calculator.
///
/// `path` is the absolute path of the `.osu` file (Tosu reads it directly so
/// converted maps are handled too), `mode` is 0 osu!, 1 taiko, 2 catch,
/// 3 mania, and `counts` uses the mode's legacy slots (see module docs).
pub fn calculate_pp(
    path: &str,
    mode: u8,
    mods_bits: u32,
    counts: &CalcCounts,
) -> Result<CalcResult, String> {
    let query = query_string(path, mode, mods_bits, counts);
    let text = http_get(&query, 4000)?;
    parse_reply(&text)
}

/// Parse a `/api/calculate/pp` JSON reply.
pub fn parse_reply(text: &str) -> Result<CalcResult, String> {
    let v: Value =
        serde_json::from_str(text).map_err(|e| format!("bad reply from Tosu ({e})"))?;
    let diff = v.get("difficulty").cloned().unwrap_or(Value::Null);
    let state = v.get("state").cloned().unwrap_or(Value::Null);
    Ok(CalcResult {
        pp: f(&v, "pp"),
        difficulty: CalcDifficulty {
            stars: f(&diff, "stars"),
            max_combo: i(&diff, "maxCombo"),
            is_convert: diff
                .get("isConvert")
                .and_then(|x| x.as_bool())
                .unwrap_or(false),
            n_objects: i(&diff, "nObjects"),
            n_hold_notes: i(&diff, "nHoldNotes"),
            n_fruits: i(&diff, "nFruits"),
            n_droplets: i(&diff, "nDroplets"),
            n_tiny_droplets: i(&diff, "nTinyDroplets"),
        },
        counts: CalcCounts {
            perfect: i(&state, "nGeki"),
            great: i(&state, "n300"),
            good: i(&state, "nKatu"),
            ok: i(&state, "n100"),
            meh: i(&state, "n50"),
            miss: i(&state, "misses"),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mods_bits_match_legacy_values() {
        let list = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(mods_bits(&list(&["DT"])), 64);
        assert_eq!(mods_bits(&list(&["NC"])), 576);
        assert_eq!(mods_bits(&list(&["EZ", "HT"])), 2 | 256);
        assert_eq!(mods_bits(&list(&["XX"])), 0);
    }

    #[test]
    fn parses_catch_reply() {
        let reply = r#"{
            "difficulty": {"mode": 2, "stars": 3.59, "isConvert": true,
                           "nFruits": 367, "nDroplets": 3, "nTinyDroplets": 209, "maxCombo": 370},
            "state": {"n300": 367, "n100": 3, "n50": 209, "nKatu": 0, "misses": 0},
            "pp": 133.75
        }"#;
        let r = parse_reply(reply).unwrap();
        assert!((r.pp - 133.75).abs() < 1e-9);
        assert_eq!(r.difficulty.n_fruits, 367);
        assert_eq!(r.difficulty.n_droplets, 3);
        assert_eq!(r.difficulty.n_tiny_droplets, 209);
        assert_eq!(r.counts.great, 367);
        assert_eq!(r.counts.meh, 209);
    }

    #[test]
    fn parses_mania_reply() {
        let reply = r#"{
            "difficulty": {"mode": 3, "stars": 2.2, "isConvert": true,
                           "nObjects": 404, "nHoldNotes": 141, "maxCombo": 711},
            "state": {"nGeki": 545, "n300": 0, "nKatu": 0, "n100": 0, "n50": 0, "misses": 0},
            "pp": 40.28
        }"#;
        let r = parse_reply(reply).unwrap();
        assert_eq!(r.difficulty.n_objects, 404);
        assert_eq!(r.difficulty.n_hold_notes, 141);
        assert_eq!(r.counts.perfect, 545);
        assert!((r.pp - 40.28).abs() < 1e-9);
    }

    #[test]
    fn query_encodes_path_and_catch_slots() {
        let c = CalcCounts {
            good: 4,
            great: 10,
            ok: 2,
            meh: 7,
            miss: 1,
            perfect: 0,
        };
        let q = query_string(r"C:\osu files\a b.osu", 2, 64, &c);
        assert!(q.starts_with("path=C%3A%5Cosu%20files%5Ca%20b.osu&lazer=true&mode=2&mods=64"));
        assert!(q.contains("&n300=10&n100=2&n50=7&nKatu=4&nMisses=1"));
    }

    #[test]
    fn decodes_chunked_body() {
        let headers = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked";
        let body = b"5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n";
        assert_eq!(decode_body(headers, body), b"hello world");
    }
}
