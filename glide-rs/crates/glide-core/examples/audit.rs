//! Offline audit: builds the schedule for real beatmaps, replays the cursor
//! worker's movement maths (human-like mode) and checks whether every planned
//! key press lands on time and on target. No input is sent.
//!
//! Usage:
//!   audit <map.osu> [ok meh miss] [--no-classic] [--no-human] [--detail N]
//!   audit --list <file-with-paths> [ok meh miss] [--classic] [--quiet]

use glide_core::bot::{
    bezier3, build_schedule, human_profile, profile_at, smooth_easing, BotTiming, KeyKind,
    PlayParams, Playfield, Schedule, HUMAN_MAX_SPEED_PX_MS, HUMAN_PROFILE_STEPS,
};
use glide_core::osu::{parse_osu_file, HitObject};
use glide_core::plan::{build_plan, Judgement};
use glide_core::pp::{Counts, HitWindow};
use glide_core::rng::SplitMix64;
use std::time::{Duration, Instant};

fn map_od(text: &str) -> f64 {
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("OverallDifficulty:") {
            if let Ok(x) = v.trim().parse::<f64>() {
                return x;
            }
        }
    }
    5.0
}

fn map_ar(text: &str) -> f64 {
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("ApproachRate:") {
            if let Ok(x) = v.trim().parse::<f64>() {
                return x;
            }
        }
    }
    map_od(text)
}

fn map_cs(text: &str) -> f64 {
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("CircleSize:") {
            if let Ok(x) = v.trim().parse::<f64>() {
                return x;
            }
        }
    }
    5.0
}

/// Same fallback formula as glide-core's `BeatmapInfo::hit_window`.
fn hit_window_for_od(od: f64, rate: f64) -> HitWindow {
    let range = |min: f64, mid: f64, max: f64| -> f64 {
        if od > 5.0 {
            mid + (max - mid) * (od - 5.0) / 5.0
        } else {
            mid - (mid - min) * (5.0 - od) / 5.0
        }
    };
    HitWindow {
        great: (range(80.0, 50.0, 20.0).floor() - 0.5) / rate,
        ok: (range(140.0, 100.0, 60.0).floor() - 0.5) / rate,
        meh: (range(200.0, 150.0, 100.0).floor() - 0.5) / rate,
    }
}

enum Traj {
    Human {
        t0: f64,
        total_ms: f64,
        target: (f64, f64),
        p0: (f64, f64),
        p1: (f64, f64),
        p2: (f64, f64),
        p3: (f64, f64),
        split: f64,
        table: [f64; HUMAN_PROFILE_STEPS + 1],
        late_ms: f64,
    },
    Ease {
        t0: f64,
        tend: f64,
        sx: f64,
        sy: f64,
        x2: f64,
        y2: f64,
    },
}

impl Traj {
    fn t_start(&self) -> f64 {
        match self {
            Traj::Human { t0, .. } => *t0,
            Traj::Ease { t0, .. } => *t0,
        }
    }
    fn pos_at(&self, t: f64) -> (f64, f64) {
        match self {
            Traj::Human {
                t0,
                total_ms,
                target,
                p0,
                p1,
                p2,
                p3,
                split,
                table,
                ..
            } => {
                let phase = ((t - t0) / total_ms).clamp(0.0, 1.0);
                if *split >= 1.0 - 1e-9 {
                    let u = profile_at(table, phase);
                    bezier3(*p0, *p1, *p2, *p3, u)
                } else if phase < *split {
                    let u = profile_at(table, phase / split);
                    bezier3(*p0, *p1, *p2, *p3, u)
                } else {
                    let cs = smooth_easing((phase - split) / (1.0 - split));
                    (
                        p3.0 + (target.0 - p3.0) * cs,
                        p3.1 + (target.1 - p3.1) * cs,
                    )
                }
            }
            Traj::Ease {
                t0,
                tend,
                sx,
                sy,
                x2,
                y2,
            } => {
                let phase = ((t - t0) / (tend - t0).max(1e-9)).clamp(0.0, 1.0);
                let e = smooth_easing(phase);
                (sx + (x2 - sx) * e, sy + (y2 - sy) * e)
            }
        }
    }
}

struct KeyAudit {
    press_rel: f64,
    press_map: f64,
    release_rel: f64,
    target: (f64, f64),
    cursor: (f64, f64),
    box_err: f64,
}

struct RunOut {
    keys: Vec<KeyAudit>,
    sched: Schedule,
    human_late: usize,
    max_late_ms: f64,
    max_avg_speed: f64,
    fast_segs: usize,
    segs_total: usize,
}

struct Ctx<'a> {
    objs: &'a [HitObject],
    pf: Playfield,
    cfg: BotTiming,
    hw: HitWindow,
    classic: bool,
    ar: f64,
    cs: f64,
}

fn run_ctx(ctx: &Ctx, sync_wall: Instant, first_note_ms: f64, rate: f64, plan: Option<Vec<Judgement>>, seed: u64) -> RunOut {
    let p = PlayParams {
        sync_wall,
        first_note_ms,
        rate,
        ar: ctx.ar,
        cs: ctx.cs,
        hit_window: ctx.hw,
        plan,
        classic: ctx.classic,
        timing: ctx.cfg.clone(),
        seed,
    };
    let sched = build_schedule(ctx.objs, &p);
    let rel = |w: Instant| -> f64 {
        if w >= sync_wall {
            w.duration_since(sync_wall).as_secs_f64() * 1000.0
        } else {
            -sync_wall.duration_since(w).as_secs_f64() * 1000.0
        }
    };
    let wall = |ms: f64| -> Instant {
        if ms >= 0.0 {
            sync_wall + Duration::from_secs_f64(ms / 1000.0)
        } else {
            sync_wall - Duration::from_secs_f64(-ms / 1000.0)
        }
    };
    let pf = ctx.pf;
    let cfg = &ctx.cfg;

    // ── Replay cursor_worker maths in relative ms ──
    let path = &sched.path;
    let mut segs: Vec<(f64, f64, f64, f64, f64, f64)> = Vec::new();
    let now0 = -70.0f64;
    let start_pos = path.first().map(|p| (p.x, p.y)).unwrap_or((0.0, 0.0));
    if let Some(p0) = path.first() {
        if p0.wall > wall(now0 + 2.0) {
            segs.push((now0, rel(p0.wall), start_pos.0, start_pos.1, p0.x, p0.y));
        }
    }
    for w in path.windows(2) {
        let sw = rel(w[0].wall);
        let ew = rel(w[1].wall);
        if ew > sw + 0.001 {
            segs.push((sw, ew, w[0].x, w[0].y, w[1].x, w[1].y));
        }
    }
    let mut rng = SplitMix64::new(seed | 1);
    let mut cur = start_pos;
    let mut cur_t = now0;
    let mut traj: Vec<Traj> = Vec::new();
    let mut human_late = 0usize;
    let mut max_late_ms = 0.0f64;
    let mut max_avg_speed = 0.0f64;
    let mut fast_segs = 0usize;
    for &(sw, ew, _x1, _y1, x2, y2) in &segs {
        if cur_t < sw {
            cur_t = sw;
        }
        let now = cur_t;
        // Same rule as the bot: skip a segment only when it lies wholly
        // inside a spinner period (a missed spinner has no waypoints).
        let wall_now = wall(now);
        let spin_end = {
            let i = sched.spinner_periods.partition_point(|&(s, _)| s <= wall_now);
            if i > 0 {
                let (s, e) = sched.spinner_periods[i - 1];
                if s <= wall_now && wall_now < e { Some(e) } else { None }
            } else {
                None
            }
        };
        if let Some(se) = spin_end {
            if rel(se) >= ew - 1e-6 {
                cur_t = ew.max(now);
                continue;
            }
        }
        let (sx0, sy0) = cur;
        let dx = x2 - sx0;
        let dy = y2 - sy0;
        let dist = dx.hypot(dy);
        let (o1x, o1y) = pf.screen_to_osu(sx0, sy0);
        let (o2x, o2y) = pf.screen_to_osu(x2, y2);
        let dist_osu = (o2x - o1x).hypot(o2y - o1y);

        if cfg.human_like && !sched.in_slider_or_spinner(wall(now)) && (dist > 0.05 || ew > now) {
            let t_start = now;
            let avail_ms = ew - t_start;
            if avail_ms > 1.0 {
                let v = dist / avail_ms;
                max_avg_speed = max_avg_speed.max(v);
                if v > HUMAN_MAX_SPEED_PX_MS * 0.92 {
                    fast_segs += 1;
                }
            }
            let mut vmax = HUMAN_MAX_SPEED_PX_MS;
            let t_end = if dist <= 0.05 {
                if ew > t_start {
                    ew
                } else {
                    t_start
                }
            } else if ew <= t_start || avail_ms < 6.0 {
                let catch_ms = (dist / (HUMAN_MAX_SPEED_PX_MS * 0.92)).max(7.0);
                t_start + catch_ms
            } else {
                vmax = vmax.max(dist / avail_ms * 1.15);
                ew
            };
            let total_ms = (t_end - t_start).max(1e-9);
            let (ux, uy) = if dist > 1e-6 { (dx / dist, dy / dist) } else { (1.0, 0.0) };
            let (px, py) = (-uy, ux);
            let side = if rng.unit() < 0.5 { 1.0 } else { -1.0 };
            let bow = if dist_osu < 11.0 {
                rng.range(0.7, 2.3)
            } else {
                rng.range(0.022, 0.065) * dist
            };
            let bow = (bow * side).clamp(-42.0, 42.0);
            let (b1, b2) = if rng.unit() < 0.25 {
                (bow, -bow * rng.range(0.30, 0.60))
            } else {
                (bow * rng.range(0.80, 1.10), bow * rng.range(0.55, 0.95))
            };
            let overshoot = if dist >= 110.0 && t_end == ew && total_ms >= 95.0 && vmax <= HUMAN_MAX_SPEED_PX_MS && rng.unit() < 0.85 {
                let ov = (dist * rng.range(0.006, 0.015)).clamp(2.5, 9.0);
                Some(ov * if rng.unit() < 0.8 { 1.0 } else { rng.range(0.30, 0.70) })
            } else {
                None
            };
            let split = match overshoot {
                Some(_) => rng.range(0.74, 0.84),
                None => 1.0,
            };
            let (ex, ey) = match overshoot {
                Some(ov) => (
                    x2 + ux * ov + px * rng.range(-1.5, 1.5),
                    y2 + uy * ov + py * rng.range(-1.5, 1.5),
                ),
                None => (x2, y2),
            };
            let p0 = (sx0, sy0);
            let p3 = (ex, ey);
            let mdx = ex - sx0;
            let mdy = ey - sy0;
            let p1 = (sx0 + mdx * 0.30 + px * b1, sy0 + mdy * 0.30 + py * b1);
            let p2 = (sx0 + mdx * 0.70 + px * b2, sy0 + mdy * 0.70 + py * b2);
            let main_dist = mdx.hypot(mdy);
            let table = human_profile(main_dist, total_ms * split, vmax);
            let late_ms = (t_end - ew).max(0.0);
            if late_ms > 0.5 {
                human_late += 1;
                max_late_ms = max_late_ms.max(late_ms);
                if std::env::var("AUDIT_LATE").is_ok() && human_late <= 12 {
                    println!(
                        "   LATE seg map {:.1}->{:.1} now={:.1} avail={:.1}ms dist={:.1}osu late={:.1}ms from ({:.1},{:.1}) to ({:.1},{:.1})",
                        first_note_ms + sw * rate,
                        first_note_ms + ew * rate,
                        first_note_ms + now * rate,
                        avail_ms,
                        dist_osu,
                        late_ms,
                        o1x,
                        o1y,
                        o2x,
                        o2y
                    );
                }
            }
            traj.push(Traj::Human {
                t0: t_start,
                total_ms,
                target: (x2, y2),
                p0,
                p1,
                p2,
                p3,
                split,
                table,
                late_ms,
            });
            cur_t = t_end;
            cur = (x2, y2);
            continue;
        }

        let dur = ew - now;
        if dur <= 0.0 {
            if !sched.in_spinner(wall(now)) {
                traj.push(Traj::Ease {
                    t0: now,
                    tend: now,
                    sx: x2,
                    sy: y2,
                    x2,
                    y2,
                });
            }
            cur = (x2, y2);
            continue;
        }
        let seg_speed = dist / dur.max(1e-6);
        let fast_jump = dur < cfg.fast_jump_threshold_ms || seg_speed > cfg.max_jump_speed_px_ms;
        let curve_on = cfg.arc_mode
            && dist_osu >= cfg.arc_stream_thresh_px
            && !fast_jump
            && !sched.in_slider_or_spinner(wall(sw));
        if curve_on && dist > 1e-6 {
            let _ = rng.range(0.40, 0.85);
            let _ = rng.unit();
        }
        traj.push(Traj::Ease {
            t0: now,
            tend: ew,
            sx: sx0,
            sy: sy0,
            x2,
            y2,
        });
        cur_t = ew;
        cur = (x2, y2);
    }
    let pos_at = |t: f64| -> (f64, f64) {
        let mut chosen: Option<&Traj> = None;
        for tr in &traj {
            if tr.t_start() <= t + 1e-9 {
                chosen = Some(tr);
            } else {
                break;
            }
        }
        match chosen {
            Some(tr) => tr.pos_at(t),
            None => start_pos,
        }
    };

    let mut keys = Vec::with_capacity(sched.keys.len());
    for k in &sched.keys {
        let pr = rel(k.press);
        let release_rel = match k.kind {
            KeyKind::Circle { hold } => pr + hold.as_secs_f64() * 1000.0,
            KeyKind::Slider | KeyKind::Spinner => k.end.map(rel).unwrap_or(pr),
        };
        let (cx, cy) = pos_at(pr);
        let (ox, oy) = pf.screen_to_osu(cx, cy);
        let (tx, ty) = pf.screen_to_osu(k.target.0, k.target.1);
        // Lazer's hit area is a circle of radius 64 osu px around the object.
        let box_err = ((ox - tx).powi(2) + (oy - ty).powi(2)).sqrt();
        keys.push(KeyAudit {
            press_rel: pr,
            press_map: first_note_ms + pr * rate,
            release_rel,
            target: k.target,
            cursor: (cx, cy),
            box_err,
        });
    }
    RunOut {
        keys,
        sched,
        human_late,
        max_late_ms,
        max_avg_speed,
        fast_segs,
        segs_total: segs.len(),
    }
}

struct Report {
    name: String,
    objects: usize,
    circles: usize,
    sliders: usize,
    spinners: usize,
    hw: HitWindow,
    plan_line: String,
    keys: usize,
    expected_keys: usize,
    bucket_great: usize,
    bucket_ok: usize,
    bucket_meh: usize,
    wrong: usize,
    overlap: usize,
    off_target: usize,
    worst_box: f64,
    late_ext: usize,
    max_late_ms: f64,
    max_avg_speed: f64,
    fast_segs: usize,
    spinners_with_keys: usize,
    ok_spread: f64,
    meh_spread: f64,
    miss_spread: f64,
    problems: Vec<String>,
    details: Vec<String>,
}

/// Largest gap between two events of one type (map edges count as edges),
/// divided by the ideal even gap: 1.0 = perfectly even.
fn spread_ratio(plan: &[Judgement], t: Judgement) -> f64 {
    let n = plan.len() as f64;
    let pos: Vec<f64> = plan
        .iter()
        .enumerate()
        .filter(|(_, j)| **j == t)
        .map(|(i, _)| (i as f64 + 0.5) / n)
        .collect();
    if pos.len() < 2 {
        return 1.0;
    }
    let mut gap = pos[0];
    for w in pos.windows(2) {
        gap = gap.max(w[1] - w[0]);
    }
    gap = gap.max(1.0 - pos[pos.len() - 1]);
    gap * pos.len() as f64
}

fn audit_map(
    path: &str,
    ok_req: i64,
    meh_req: i64,
    miss_req: i64,
    classic: bool,
    human_like: bool,
    detail: usize,
) -> Option<Report> {
    let text = std::fs::read_to_string(path).ok()?;
    let objs: Vec<HitObject> = parse_osu_file(std::path::Path::new(path)).ok()?;
    if objs.is_empty() {
        return None;
    }
    let name = path
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(path)
        .chars()
        .take(12)
        .collect::<String>();
    // AUDIT_RATE=1.5 audits Double Time; AUDIT_OD=9.8 audits Hard Rock's OD.
    let env_f64 = |name: &str| -> Option<f64> {
        std::env::var(name).ok().and_then(|v| v.trim().parse::<f64>().ok())
    };
    let od = env_f64("AUDIT_OD").unwrap_or_else(|| map_od(&text));
    let rate = env_f64("AUDIT_RATE").filter(|r| *r > 0.0).unwrap_or(1.0);
    let hw = hit_window_for_od(od, rate);
    let total = objs.len() as i64;
    let ok_req = ok_req.min(total / 3).max(0);
    let meh_req = meh_req.min(total / 3).max(0);
    let miss_req = miss_req.min(total / 5).max(1);
    let kinds: Vec<String> = objs.iter().map(|o| o.kind.to_string()).collect();
    let counts = Counts {
        great: 0,
        ok: ok_req,
        meh: meh_req,
        miss: miss_req,
    };
    let plan_out = build_plan(&kinds, counts, 42);
    if !plan_out.ok {
        return None;
    }
    let plan: Vec<Judgement> = plan_out
        .judgements
        .iter()
        .map(|c| match c.as_str() {
            "o" => Judgement::Ok,
            "m" => Judgement::Meh,
            "x" => Judgement::Miss,
            _ => Judgement::Great,
        })
        .collect();

    let mut cfg = BotTiming::default();
    cfg.human_like = human_like;
    let ctx = Ctx {
        objs: &objs,
        pf: Playfield::from_timing(&cfg),
        cfg,
        hw,
        classic,
        ar: env_f64("AUDIT_AR").unwrap_or_else(|| map_ar(&text)),
        cs: env_f64("AUDIT_CS").unwrap_or_else(|| map_cs(&text)),
    };
    let base = Instant::now() + Duration::from_millis(1500);
    let sync_wall = base;
    let first_note_ms = objs[0].time_ms as f64;
    let pf = ctx.pf;

    let perfect = run_ctx(&ctx, sync_wall, first_note_ms, rate, None, 12345);
    let target = run_ctx(&ctx, sync_wall, first_note_ms, rate, Some(plan.clone()), 12345);

    let mut rep = Report {
        name,
        objects: objs.len(),
        circles: objs.iter().filter(|o| o.is_circle()).count(),
        sliders: objs.iter().filter(|o| o.is_slider).count(),
        spinners: objs.iter().filter(|o| o.is_spinner).count(),
        hw,
        plan_line: format!("ok={ok_req} meh={meh_req} miss={miss_req}"),
        keys: target.keys.len(),
        expected_keys: target.sched.planned.iter().filter(|j| **j != Judgement::Miss).count(),
        bucket_great: 0,
        bucket_ok: 0,
        bucket_meh: 0,
        wrong: 0,
        overlap: 0,
        off_target: 0,
        worst_box: 0.0,
        late_ext: target.human_late,
        max_late_ms: target.max_late_ms,
        max_avg_speed: target.max_avg_speed,
        fast_segs: target.fast_segs,
        spinners_with_keys: 0,
        ok_spread: spread_ratio(&target.sched.planned, Judgement::Ok),
        meh_spread: spread_ratio(&target.sched.planned, Judgement::Meh),
        miss_spread: spread_ratio(&target.sched.planned, Judgement::Miss),
        problems: Vec::new(),
        details: Vec::new(),
    };

    // exact per-object check (target run)
    let mut ki = 0usize;
    for (i, o) in objs.iter().enumerate() {
        let j = target.sched.planned.get(i).copied().unwrap_or(Judgement::Great);
        if j == Judgement::Miss {
            continue;
        }
        let Some(k) = target.keys.get(ki) else {
            rep.wrong += 1;
            rep.details.push(format!("obj#{i} t={} {j:?}: no key", o.time_ms));
            continue;
        };
        // Hit windows are real-time ms; the press offset is in map ms.
        let off = (k.press_map - o.time_ms as f64) / rate;
        let a = off.abs();
        let (exp_tx, exp_ty) = pf.osu_to_screen(o.x as f64, o.y as f64);
        let target_ok = (exp_tx - k.target.0).abs() < 0.01 && (exp_ty - k.target.1).abs() < 0.01;
        let mut ok = target_ok;
        let bucket = match j {
            Judgement::Great => {
                if a <= hw.great + 0.05 {
                    rep.bucket_great += 1;
                    true
                } else {
                    false
                }
            }
            Judgement::Ok => {
                if a > hw.great && a <= hw.ok + 0.05 {
                    rep.bucket_ok += 1;
                    true
                } else {
                    false
                }
            }
            Judgement::Meh => {
                if a > hw.ok && a <= hw.meh + 0.05 {
                    rep.bucket_meh += 1;
                    true
                } else {
                    false
                }
            }
            Judgement::Miss => true,
        };
        if !bucket {
            ok = false;
        }
        if o.is_spinner {
            rep.spinners_with_keys += 1;
        }
        if !ok {
            rep.wrong += 1;
            if rep.details.len() < detail {
                rep.details.push(format!(
                    "obj#{i} t={} {} planned={j:?} key#{ki} press_map={:.1} off={off:+.1} target_ok={target_ok}",
                    o.time_ms, o.kind, k.press_map
                ));
            }
        }
        if k.box_err > 64.0 {
            rep.off_target += 1;
            if rep.details.len() < detail {
                rep.details.push(format!(
                    "obj#{i} t={} {} planned={j:?} key#{ki} off={off:+.1} cursor off target box={:.1} osu px",
                    o.time_ms, o.kind, k.box_err
                ));
            }
        }
        if ki > 0 {
            let prev = &target.keys[ki - 1];
            if k.press_rel < prev.release_rel + 1.0 {
                rep.overlap += 1;
                if rep.details.len() < detail {
                    rep.details.push(format!(
                        "obj#{i} t={} key#{ki} press {:.1} overlaps prev release {:.1} (gap {:.1} ms)",
                        o.time_ms,
                        k.press_rel,
                        prev.release_rel,
                        k.press_rel - prev.release_rel
                    ));
                }
            }
        }
        ki += 1;
    }
    if ki < target.keys.len() {
        rep.wrong += target.keys.len() - ki;
    }

    // optional: dump keys inside a map-time window (AUDIT_DUMP=t0,t1)
    if let Ok(spec) = std::env::var("AUDIT_DUMP") {
        let parts: Vec<f64> = spec.split(',').filter_map(|s| s.trim().parse().ok()).collect();
        if parts.len() == 2 {
            let mut k = 0usize;
            for (i, o) in objs.iter().enumerate() {
                let j = target.sched.planned.get(i).copied().unwrap_or(Judgement::Great);
                if j == Judgement::Miss {
                    if (o.time_ms as f64) >= parts[0] && (o.time_ms as f64) <= parts[1] {
                        println!("   dump obj#{i} t={} {} planned={j:?} (no key)", o.time_ms, o.kind);
                    }
                    continue;
                }
                let Some(ka) = target.keys.get(k) else { break };
                if ka.press_map >= parts[0] && ka.press_map <= parts[1] {
                    println!(
                        "   dump obj#{i} t={} {} planned={j:?} key#{k} press_map={:.1} release_map={:.1} box={:.1}",
                        o.time_ms, o.kind, ka.press_map, first_note_ms + ka.release_rel * rate, ka.box_err
                    );
                }
                k += 1;
            }
        }
    }

    // worst box over both runs (perfect run catches off-target when no target plan)
    let worst = target
        .keys
        .iter()
        .chain(perfect.keys.iter())
        .map(|k| k.box_err)
        .fold(0.0f64, f64::max);
    rep.worst_box = worst;

    if rep.wrong > 0 {
        rep.problems.push(format!("wrong keys: {}", rep.wrong));
    }
    if rep.off_target > 0 {
        rep.problems.push(format!("off-target keys: {}", rep.off_target));
    }
    if rep.overlap > 0 {
        rep.problems.push(format!("overlap: {}", rep.overlap));
    }
    if rep.late_ext > 0 {
        rep.problems.push(format!(
            "late segs: {} (max {:.0} ms, fast segs {}, max avg {:.1} px/ms)",
            rep.late_ext, rep.max_late_ms, rep.fast_segs, rep.max_avg_speed
        ));
    }
    if rep.keys != rep.expected_keys {
        rep.problems.push(format!("keys {} != expected {}", rep.keys, rep.expected_keys));
    }
    if rep.bucket_ok != ok_req as usize || rep.bucket_meh != meh_req as usize {
        rep.problems.push(format!(
            "counts: O{} (want {}) M{} (want {})",
            rep.bucket_ok, ok_req, rep.bucket_meh, meh_req
        ));
    }
    // Evenly spread: no gap between two events of a type may be more than
    // twice the ideal even gap.
    let worst_spread = rep.ok_spread.max(rep.meh_spread).max(rep.miss_spread);
    if worst_spread > 2.0 {
        rep.problems.push(format!(
            "uneven: gap ratios O{:.2} M{:.2} X{:.2}",
            rep.ok_spread, rep.meh_spread, rep.miss_spread
        ));
    }
    Some(rep)
}

fn print_report(r: &Report, quiet: bool, detail: usize) {
    println!(
        "{} | {} objs (c{} s{} p{}) hw=({:.1},{:.1},{:.1}) | {} | keys {}/{} | G{} O{} M{} wrong{} | box {:.0}px offT {} | maxAvgV {:.1} fast {} late {} | maxLate {:.0}ms | spread O{:.2} M{:.2} X{:.2}",
        r.name, r.objects, r.circles, r.sliders, r.spinners,
        r.hw.great, r.hw.ok, r.hw.meh, r.plan_line,
        r.keys, r.expected_keys, r.bucket_great, r.bucket_ok, r.bucket_meh, r.wrong,
        r.worst_box, r.off_target, r.max_avg_speed, r.fast_segs, r.late_ext, r.max_late_ms,
        r.ok_spread, r.meh_spread, r.miss_spread
    );
    if !quiet && !r.problems.is_empty() {
        println!("   problems: {}", r.problems.join("; "));
        for d in r.details.iter().take(detail) {
            println!("      {d}");
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let classic = !args.iter().any(|a| a == "--no-classic");
    let quiet = args.iter().any(|a| a == "--quiet");
    let human = !args.iter().any(|a| a == "--no-human");
    let detail: usize = args
        .iter()
        .position(|a| a == "--detail")
        .and_then(|i| args.get(i + 1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(8);
    let list_mode = args.iter().any(|a| a == "--list");
    let mut pos: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if a == "--detail" {
            i += 2;
            continue;
        }
        if !a.starts_with("--") {
            pos.push(a.clone());
        }
        i += 1;
    }
    if list_mode {
        let Some(list_path) = pos.first() else { return };
        let list = std::fs::read_to_string(list_path).unwrap_or_default();
        let ok: i64 = pos.get(1).and_then(|s| s.parse().ok()).unwrap_or(5);
        let meh: i64 = pos.get(2).and_then(|s| s.parse().ok()).unwrap_or(4);
        let miss: i64 = pos.get(3).and_then(|s| s.parse().ok()).unwrap_or(3);
        let (mut total, mut flagged) = (0usize, 0usize);
        for line in list.lines() {
            let p = line.trim();
            if p.is_empty() {
                continue;
            }
            if let Some(r) = audit_map(p, ok, meh, miss, classic, human, detail) {
                total += 1;
                if !r.problems.is_empty() {
                    flagged += 1;
                    print_report(&r, quiet, detail);
                }
            }
        }
        println!("AUDITED {total} maps, flagged {flagged}");
        return;
    }
    let Some(path) = pos.first() else { return };
    let ok: i64 = pos.get(1).and_then(|s| s.parse().ok()).unwrap_or(5);
    let meh: i64 = pos.get(2).and_then(|s| s.parse().ok()).unwrap_or(4);
    let miss: i64 = pos.get(3).and_then(|s| s.parse().ok()).unwrap_or(3);
    match audit_map(path, ok, meh, miss, classic, human, detail.max(10)) {
        Some(r) => print_report(&r, false, detail.max(10)),
        None => println!("{path}: could not audit"),
    }
}
