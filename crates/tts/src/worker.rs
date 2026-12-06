//! TTS worker lifecycle (tts_worker.py): VIP/high/low queues, gap + latest_only,
//! low-priority interval, engine resolution (external bridge → SAPI fallback),
//! WAV volume scaling and WinMM playback.

use crate::{drop_one_comment, pick_high, scale_wav, BoundedQueue, Item};
use danmaku_core::config::TtsCfg;
use danmaku_core::log::{plain, GREEN, RED};
use reqwest::blocking::Client;
use serde_json::json;
use std::path::{Path, PathBuf};

/// Keep at most this many synthesized voice WAVs (oldest pruned after each synth).
const VOICE_KEEP: usize = 5;
static VOICE_SEQ: AtomicU64 = AtomicU64::new(0);
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone)]
struct EngineCfg {
    provider: String,
    bridge_base: String,
    tts_path: String,
    health_path: String,
    engine_health: String,
    sapi_voice: String,
    sapi_ps1: PathBuf,
    log_dir: PathBuf,
    /// Current Douyin room id and name, used in synthesized WAV file names.
    room: Arc<RwLock<String>>,
    room_name: Arc<RwLock<String>>,
    min_interval: f64,
    low_interval: f64,
    timeout: u64,
}

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub struct Worker {
    high: Arc<BoundedQueue>,
    low: Arc<BoundedQueue>,
    vip: Arc<BoundedQueue>,
    volume: Arc<Mutex<f64>>,
    gap: Arc<Mutex<f64>>,
    latest_only: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    cfg: EngineCfg,
}

impl Worker {
    pub fn new(cfg: &TtsCfg, sapi_ps1: PathBuf, log_dir: PathBuf) -> Self {
        let room = Arc::new(RwLock::new(String::new()));
        let room_name = Arc::new(RwLock::new(String::new()));
        Self {
            high: Arc::new(BoundedQueue::new(cfg.max_queue.max(1) as usize)),
            low: Arc::new(BoundedQueue::new(4)),
            vip: Arc::new(BoundedQueue::new(4)),
            volume: Arc::new(Mutex::new(cfg.volume.clamp(0.0, 1.0))),
            gap: Arc::new(Mutex::new(cfg.gap_seconds.max(0.0))),
            latest_only: Arc::new(AtomicBool::new(cfg.latest_only)),
            stop: Arc::new(AtomicBool::new(false)),
            cfg: EngineCfg {
                provider: cfg.provider.clone(),
                bridge_base: cfg.bridge_base.trim_end_matches('/').to_string(),
                tts_path: cfg.bridge_tts_path.clone(),
                health_path: cfg.bridge_health_path.clone(),
                engine_health: cfg.engine_health.trim().to_string(),
                sapi_voice: cfg.sapi_voice.clone(),
                sapi_ps1,
                log_dir,
                room,
                room_name,
                min_interval: (cfg.min_interval_ms.max(0) as f64) / 1000.0,
                low_interval: (cfg.low_priority_min_interval_ms.max(0) as f64) / 1000.0,
                timeout: cfg.timeout_sec.max(1) as u64,
            },
        }
    }

    /// Update the room id used in synthesized WAV file names (hot room switch).
    pub fn set_room_id(&self, room: impl Into<String>) {
        if let Ok(mut r) = self.cfg.room.write() {
            *r = room.into();
        }
    }

    /// Update the room name used in synthesized WAV file names.
    pub fn set_room_name(&self, name: impl Into<String>) {
        if let Ok(mut r) = self.cfg.room_name.write() {
            *r = name.into();
        }
    }

    /// Drop queued lines (called when voice is switched off).
    pub fn clear_queues(&self) {
        let _ = self.high.drain_all();
        let _ = self.low.drain_all();
        let _ = self.vip.drain_all();
    }

    pub fn set_volume(&self, v: f64) -> f64 {
        let v = v.clamp(0.0, 1.0);
        *self.volume.lock().unwrap() = v;
        v
    }
    pub fn set_gap(&self, s: f64) -> f64 {
        let s = s.clamp(0.0, 120.0);
        *self.gap.lock().unwrap() = s;
        s
    }
    pub fn set_latest_only(&self, on: bool) -> bool {
        self.latest_only.store(on, Ordering::SeqCst);
        on
    }
    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::SeqCst);
        #[cfg(windows)]
        stop_playback();
    }

    /// Enqueue a line. `priority` is `vip` / `low` / anything else = high.
    pub fn submit(&self, text: &str, tag: &str, priority: &str) -> bool {
        let text = text.trim();
        if text.is_empty() {
            return false;
        }
        let item = Item::new(text, tag);
        if priority == "vip" {
            if self.vip.push(item.clone()).is_ok() {
                return true;
            }
            let _ = self.vip.pop();
            return self.vip.push(item).is_ok();
        }
        let q = if priority == "high" {
            &self.high
        } else {
            &self.low
        };
        if q.push(item.clone()).is_ok() {
            return true;
        }
        // Queue full: drop an old comment from the high queue to make room.
        let drained = self.high.drain_all();
        let (rest, dropped) = drop_one_comment(drained, tag);
        self.high.requeue(rest);
        if dropped {
            q.push(item).is_ok()
        } else {
            false
        }
    }

    /// Spawn the playback thread; returns its handle.
    pub fn spawn(&self) -> std::thread::JoinHandle<()> {
        let high = self.high.clone();
        let low = self.low.clone();
        let vip = self.vip.clone();
        let volume = self.volume.clone();
        let gap = self.gap.clone();
        let latest_only = self.latest_only.clone();
        let stop = self.stop.clone();
        let cfg = self.cfg.clone();
        std::thread::spawn(move || run_loop(cfg, high, low, vip, volume, gap, latest_only, stop))
    }
}

fn wait_gap(stop: &AtomicBool, gap: f64, min_interval: f64, last_play: f64) {
    let interval = min_interval.max(gap);
    loop {
        if stop.load(Ordering::SeqCst) {
            return;
        }
        let left = interval - (now_secs() - last_play);
        if left <= 0.0 {
            return;
        }
        std::thread::sleep(Duration::from_secs_f64(left.min(0.1)));
    }
}

fn join_path(base: &str, path: &str) -> String {
    let p = path.trim();
    if p.is_empty() {
        base.to_string()
    } else if p.starts_with('/') {
        format!("{base}{p}")
    } else {
        format!("{base}/{p}")
    }
}

fn probe_bridge(client: &Client, base: &str, health_path: &str, engine_health: &str) -> bool {
    let url = if engine_health.is_empty() {
        join_path(base, health_path)
    } else {
        engine_health.to_string()
    };
    client
        .get(url)
        .timeout(Duration::from_secs(3))
        .send()
        .map(|r| r.status().as_u16() == 200)
        .unwrap_or(false)
}

fn bridge_synth(
    client: &Client,
    base: &str,
    tts_path: &str,
    text: &str,
    timeout: u64,
) -> Result<Vec<u8>, String> {
    let r = client
        .post(join_path(base, tts_path))
        .json(&json!({ "text": text }))
        .timeout(Duration::from_secs(timeout))
        .send()
        .map_err(|e| e.to_string())?;
    if r.status().as_u16() != 200 {
        return Err(format!("bridge HTTP {}", r.status().as_u16()));
    }
    let wav = r.bytes().map_err(|e| e.to_string())?.to_vec();
    if !wav.starts_with(b"RIFF") {
        return Err("bridge 返回的不是 WAV".into());
    }
    Ok(wav)
}

/// Run a child, killing it if it exceeds `timeout` (a hung PowerShell must not
/// block the worker forever).
#[cfg(windows)]
fn run_powershell(
    exe: &std::path::Path,
    args: &[String],
    env: &[(&str, String)],
    timeout: Duration,
) -> std::io::Result<()> {
    use std::os::windows::process::CommandExt;
    let mut cmd = std::process::Command::new(exe);
    cmd.args(args)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);
    for (k, v) in env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn()?;
    let deadline = Instant::now() + timeout;
    loop {
        if child.try_wait()?.is_some() {
            return Ok(());
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "SAPI 合成超时",
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(not(windows))]
fn run_powershell(
    _exe: &std::path::Path,
    _args: &[String],
    _env: &[(&str, String)],
    _timeout: Duration,
) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Other,
        "SAPI is Windows-only",
    ))
}

/// Safe filename part: strip path/control chars, spaces and the `-` separator;
/// keep Chinese/other letters.
fn filename_component(s: &str) -> String {
    s.trim()
        .chars()
        .map(|c| {
            if c == '-'
                || c.is_whitespace()
                || c.is_control()
                || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
            {
                '_'
            } else {
                c
            }
        })
        .collect()
}

fn sapi_synth(cfg: &EngineCfg, text: &str) -> Option<Vec<u8>> {
    let _ = std::fs::create_dir_all(&cfg.log_dir);
    let room = filename_component(&cfg.room.read().map(|g| g.clone()).unwrap_or_default());
    let room = if room.is_empty() {
        "unknown".to_string()
    } else {
        room
    };
    let name = filename_component(&cfg.room_name.read().map(|g| g.clone()).unwrap_or_default());
    let prefix = if name.is_empty() {
        room
    } else {
        format!("{name}-{room}")
    };
    let stamp = chrono::Local::now().format("%Y%m%d%H%M%S%3f").to_string();
    let seq = VOICE_SEQ.fetch_add(1, Ordering::Relaxed) % 10_000;
    let out = cfg.log_dir.join(format!("{prefix}-{stamp}-{seq:04}.wav"));
    let mut args = vec![
        "-NoProfile".to_string(),
        "-ExecutionPolicy".to_string(),
        "Bypass".to_string(),
        "-File".to_string(),
        cfg.sapi_ps1.display().to_string(),
        "-Out".to_string(),
        out.display().to_string(),
    ];
    if !cfg.sapi_voice.is_empty() {
        args.push("-Voice".to_string());
        args.push(cfg.sapi_voice.clone());
    }
    let _ = run_powershell(
        std::path::Path::new("powershell"),
        &args,
        &[("DANMAKU_TEXT", text.to_string())],
        Duration::from_secs(cfg.timeout),
    );
    let data = std::fs::read(&out).ok();
    prune_voice_files(&cfg.log_dir, VOICE_KEEP);
    data
}

/// Delete the oldest `<room>-<YYYYMMDDHHMMSSmmm>-<seq>.wav` files, keeping the
/// newest `keep`. Legacy `sapi_<ms>.wav` files are removed unconditionally.
fn prune_voice_files(dir: &Path, keep: usize) {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return,
    };
    // (date-stamp, sequence, path)
    let mut files: Vec<(String, String, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if let Some(stem) = name.strip_suffix(".wav") {
            if let Some(ms) = stem.strip_prefix("sapi_") {
                if ms.parse::<u128>().is_ok() {
                    let _ = std::fs::remove_file(entry.path()); // legacy name
                }
                continue;
            }
        }
        let stem = match name.strip_suffix(".wav") {
            Some(s) => s,
            None => continue,
        };
        let mut parts = stem.rsplitn(3, '-');
        let (stamp, seq) = match (parts.next(), parts.next(), parts.next()) {
            (Some(q), Some(s), Some(_p)) if !_p.is_empty() => (s, q),
            _ => continue,
        };
        if stamp.len() == 17
            && stamp.chars().all(|c| c.is_ascii_digit())
            && !seq.is_empty()
            && seq.chars().all(|c| c.is_ascii_digit())
        {
            files.push((stamp.to_string(), seq.to_string(), entry.path()));
        }
    }
    if files.len() <= keep {
        return;
    }
    files.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1))); // newest first
    for (_, _, path) in files.into_iter().skip(keep) {
        let _ = std::fs::remove_file(path);
    }
}

fn resolve_engine(provider: &str, bridge_ok: Option<bool>, retry_at: f64) -> &'static str {
    if provider == "sapi" {
        return "sapi";
    }
    if provider == "bridge" {
        return "bridge";
    }
    match bridge_ok {
        Some(true) => "bridge",
        Some(false) if now_secs() < retry_at => "sapi",
        _ => "bridge",
    }
}

#[allow(clippy::too_many_arguments)]
fn run_loop(
    cfg: EngineCfg,
    high: Arc<BoundedQueue>,
    low: Arc<BoundedQueue>,
    vip: Arc<BoundedQueue>,
    volume: Arc<Mutex<f64>>,
    gap: Arc<Mutex<f64>>,
    latest_only: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
) {
    let client = Client::builder()
        .timeout(Duration::from_secs(cfg.timeout))
        .build()
        .unwrap_or_else(|_| Client::new());
    let mut bridge_ok: Option<bool> = None;
    let mut retry_at = 0.0f64;
    if cfg.provider == "auto" || cfg.provider == "bridge" {
        let ok = probe_bridge(
            &client,
            &cfg.bridge_base,
            &cfg.health_path,
            &cfg.engine_health,
        );
        bridge_ok = Some(ok);
        if ok {
            plain(
                &format!("TTS: 已连接语音桥接 {} (与 DSH 插件共用)", cfg.bridge_base),
                GREEN,
                "\n",
            );
        } else {
            plain(
                &format!("TTS: 语音桥接不在线 ({}), 回退系统 SAPI", cfg.bridge_base),
                RED,
                "\n",
            );
        }
    }
    let mut last_play = 0.0f64;
    let mut last_low = 0.0f64;
    while !stop.load(Ordering::SeqCst) {
        let mut vip_mode = false;
        let mut low_mode = false;
        let mut picked = vip.pop();
        if picked.is_some() {
            vip_mode = true;
        }
        if picked.is_none() {
            let g = *gap.lock().unwrap();
            wait_gap(&stop, g, cfg.min_interval, last_play);
            if stop.load(Ordering::SeqCst) {
                break;
            }
            let drained = high.drain_all();
            let (pick, rest) = pick_high(drained, latest_only.load(Ordering::SeqCst));
            high.requeue(rest);
            picked = pick;
        }
        if picked.is_none() {
            let now = now_secs();
            if now - last_low < cfg.low_interval {
                std::thread::sleep(Duration::from_millis(200));
                continue;
            }
            picked = low.pop();
            if picked.is_none() {
                std::thread::sleep(Duration::from_millis(200));
                continue;
            }
            low_mode = true;
            last_low = now_secs();
        }
        let Item { text, .. } = picked.unwrap();
        let wait = cfg.min_interval - (now_secs() - last_play);
        if wait > 0.0 {
            std::thread::sleep(Duration::from_secs_f64(wait));
        }
        let engine = resolve_engine(&cfg.provider, bridge_ok, retry_at);
        let (used, wav) = if engine == "bridge" {
            match bridge_synth(&client, &cfg.bridge_base, &cfg.tts_path, &text, cfg.timeout) {
                Ok(w) => ("bridge", Some(w)),
                Err(_) => {
                    bridge_ok = Some(false);
                    retry_at = now_secs() + 30.0;
                    if cfg.provider == "bridge" {
                        ("bridge", None)
                    } else {
                        ("sapi", sapi_synth(&cfg, &text))
                    }
                }
            }
        } else {
            ("sapi", sapi_synth(&cfg, &text))
        };
        let _ = used;
        if let Some(wav) = wav {
            let v = *volume.lock().unwrap();
            let wav = if v < 1.0 { scale_wav(&wav, v) } else { wav };
            play_wav(&wav);
        }
        last_play = now_secs();
        if vip_mode || low_mode {
            // consumed from their queues already
        }
    }
}

#[cfg(windows)]
fn play_wav(wav: &[u8]) {
    #[link(name = "winmm")]
    extern "system" {
        fn PlaySoundW(psz_sound: *const u16, hmod: *mut core::ffi::c_void, fdw_sound: u32) -> i32;
    }
    const SND_MEMORY: u32 = 0x0004;
    const SND_NODEFAULT: u32 = 0x0002;
    // SAFETY: SND_MEMORY tells WinMM to read the WAV from the given pointer; `wav`
    // outlives the synchronous call.
    unsafe {
        PlaySoundW(
            wav.as_ptr() as *const u16,
            std::ptr::null_mut(),
            SND_MEMORY | SND_NODEFAULT,
        );
    }
}

#[cfg(not(windows))]
fn play_wav(_wav: &[u8]) {}

#[cfg(windows)]
fn stop_playback() {
    #[link(name = "winmm")]
    extern "system" {
        fn PlaySoundW(psz_sound: *const u16, hmod: *mut core::ffi::c_void, fdw_sound: u32) -> i32;
    }
    // SAFETY: null sound + 0 flags stops playback.
    unsafe {
        PlaySoundW(std::ptr::null(), std::ptr::null_mut(), 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_resolution() {
        assert_eq!(resolve_engine("sapi", None, 0.0), "sapi");
        assert_eq!(resolve_engine("bridge", None, 0.0), "bridge");
        assert_eq!(resolve_engine("auto", Some(true), 0.0), "bridge");
        assert_eq!(resolve_engine("auto", None, 0.0), "bridge");
        // bridge marked down, retry in the future -> sapi
        let future = now_secs() + 100.0;
        assert_eq!(resolve_engine("auto", Some(false), future), "sapi");
        // retry time passed -> try bridge again
        assert_eq!(resolve_engine("auto", Some(false), 0.0), "bridge");
    }

    #[test]
    fn voice_files_keep_only_newest_and_drop_legacy() {
        let dir = std::env::temp_dir().join(format!("dm_voice_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for i in 1..=8u32 {
            let stamp = format!("20260101000000{i:03}");
            std::fs::write(dir.join(format!("991503722624-{stamp}-{i:04}.wav")), b"x").unwrap();
        }
        // newest entry carries a room-name prefix
        let stamp9 = format!("20260101000000{:03}", 9);
        std::fs::write(
            dir.join(format!("直播间A-991503722624-{stamp9}-0009.wav")),
            b"x",
        )
        .unwrap();
        std::fs::write(dir.join("sapi_1.wav"), b"x").unwrap(); // legacy
        std::fs::write(dir.join("keep.log"), b"x").unwrap();

        prune_voice_files(&dir, 5);

        let left: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        let wavs: Vec<&String> = left.iter().filter(|n| n.ends_with(".wav")).collect();
        assert_eq!(wavs.len(), 5);
        assert!(left.contains(&"keep.log".to_string()));
        assert!(!left.contains(&"sapi_1.wav".to_string()));
        for i in 1..=4u32 {
            let stamp = format!("20260101000000{i:03}");
            assert!(!left.contains(&format!("991503722624-{stamp}-{i:04}.wav")));
        }
        for i in 5..=8u32 {
            let stamp = format!("20260101000000{i:03}");
            assert!(left.contains(&format!("991503722624-{stamp}-{i:04}.wav")));
        }
        assert!(left.contains(&format!("直播间A-991503722624-{stamp9}-0009.wav")));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
