//! Config loading. Faithful to `reader.py:40-139`: defaults are deep-merged under the
//! user's JSON; a parse failure warns and falls back to defaults; missing/unknown keys
//! are tolerated (ADR-007). Wrong-typed fields fall back to the whole default config for
//! now (the original coerces per call); refine when a unit needs it.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Config {
    pub douyin: DouyinCfg,
    pub bilibili: BilibiliCfg,
    pub wechat: WechatCfg,
    pub youtube: YoutubeCfg,
    pub kuaishou: KuaishouCfg,
    pub tts: TtsCfg,
    pub read: ReadCfg,
    pub ui: UiCfg,
    pub debug: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct UiCfg {
    /// Local structured-event stream port (bound to 127.0.0.1).
    pub event_port: u16,
    pub event_enabled: bool,
}
impl Default for UiCfg {
    fn default() -> Self {
        Self {
            event_port: 8796,
            event_enabled: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DouyinCfg {
    pub enabled: bool,
    pub room_id: String,
    pub ws_base: String,
    pub auto_start: bool,
    pub debug: bool,
    /// Not in DEFAULT_CONFIG but read by douyin_client.py:90 (default 180).
    pub stall_restart_sec: i64,
}
impl Default for DouyinCfg {
    fn default() -> Self {
        Self {
            enabled: true,
            room_id: String::new(),
            ws_base: "ws://127.0.0.1:1089".into(),
            auto_start: true,
            debug: false,
            stall_restart_sec: 180,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct BilibiliCfg {
    pub enabled: bool,
    pub room_id: String,
    pub cookie: String,
    pub combo_wait_ms: i64,
    pub retry_sec: i64,
    pub debug: bool,
}
impl Default for BilibiliCfg {
    fn default() -> Self {
        Self {
            enabled: false,
            room_id: String::new(),
            cookie: String::new(),
            combo_wait_ms: 1500,
            retry_sec: 15,
            debug: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct WechatCfg {
    pub enabled: bool,
    pub cdp_port: u16,
    pub interval_ms: i64,
    pub debug: bool,
}
impl Default for WechatCfg {
    fn default() -> Self {
        Self {
            enabled: false,
            cdp_port: 9223,
            interval_ms: 1200,
            debug: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct YoutubeCfg {
    pub enabled: bool,
    pub video_id: String,
    pub channel: String,
    pub poll_ms: i64,
    pub retry_sec: i64,
    pub discover_sec: i64,
    pub cookie: String,
    pub debug: bool,
}
impl Default for YoutubeCfg {
    fn default() -> Self {
        Self {
            enabled: false,
            video_id: String::new(),
            channel: String::new(),
            poll_ms: 0,
            retry_sec: 20,
            discover_sec: 45,
            cookie: String::new(),
            debug: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct KuaishouCfg {
    pub enabled: bool,
    /// Kuaishou live user id (the `u/<id>` part of live.kuaishou.com/u/<id>).
    pub user_id: String,
    /// Login cookie from live.kuaishou.com (required by Kuaishou now).
    pub cookie: String,
    pub retry_sec: i64,
    pub debug: bool,
}
impl Default for KuaishouCfg {
    fn default() -> Self {
        Self {
            enabled: false,
            user_id: String::new(),
            cookie: String::new(),
            retry_sec: 15,
            debug: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TtsCfg {
    pub provider: String,
    pub bridge_base: String,
    pub sapi_voice: String,
    pub volume: f64,
    /// Master switch for local voice playback (DH output is unaffected).
    pub voice_enabled: bool,
    pub min_interval_ms: i64,
    pub low_priority_min_interval_ms: i64,
    pub gap_seconds: f64,
    pub latest_only: bool,
    pub max_queue: i64,
    pub timeout_sec: i64,
    pub output: String,
    pub dh_url: String,
    /// auto recognizes NAI's default loopback address; nai_v1 opts into an alternate loopback port.
    pub dh_protocol: String,
    pub dh_min_interval_ms: i64,
    /// Generic HTTP TTS bridge contract (any engine behind it returning WAV).
    pub bridge_tts_path: String,
    pub bridge_health_path: String,
    /// Optional full URL for an extra engine health check (empty = skip).
    pub engine_health: String,
}
impl Default for TtsCfg {
    fn default() -> Self {
        Self {
            provider: "auto".into(),
            bridge_base: "http://127.0.0.1:8765".into(),
            sapi_voice: String::new(),
            volume: 1.0,
            voice_enabled: true,
            min_interval_ms: 600,
            low_priority_min_interval_ms: 10000,
            gap_seconds: 5.0,
            latest_only: true,
            max_queue: 8,
            timeout_sec: 60,
            output: "dh".into(),
            dh_url: "http://127.0.0.1:8795".into(),
            dh_protocol: "auto".into(),
            dh_min_interval_ms: 10000,
            bridge_tts_path: "/api/tts".into(),
            bridge_health_path: "/api/health".into(),
            engine_health: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ReadCfg {
    pub comments: bool,
    pub gifts: bool,
    pub joins: bool,
    pub follows: bool,
    pub likes: bool,
    pub guards: bool,
    pub superchats: bool,
    pub vip_gifters: bool,
    pub vip_gift_ttl_minutes: i64,
    pub vip_min_diamond: i64,
    pub max_chars: i64,
    pub strip_emoji: bool,
    pub dedupe_seconds: i64,
    pub abbr_nick: bool,
    pub drop_words: Vec<String>,
    pub nick_fallback: Vec<String>,
    pub gift_big_min_diamond: i64,
    pub gift_big_on_combo: bool,
    pub announce_nick: bool,
    pub block_users: Vec<String>,
    pub block_words: Vec<String>,
    pub gift_combo_wait_ms: i64,
    pub templates: Value,
}
impl Default for ReadCfg {
    fn default() -> Self {
        Self {
            comments: true,
            gifts: true,
            joins: true,
            follows: true,
            likes: true,
            guards: true,
            superchats: true,
            vip_gifters: true,
            vip_gift_ttl_minutes: 60,
            vip_min_diamond: 0,
            max_chars: 50,
            strip_emoji: true,
            dedupe_seconds: 10,
            abbr_nick: true,
            drop_words: vec!["倒立".into(), "翻跟斗".into()],
            nick_fallback: vec!["小可爱".into(), "宝子".into()],
            gift_big_min_diamond: 50,
            gift_big_on_combo: true,
            announce_nick: false,
            block_users: Vec::new(),
            block_words: Vec::new(),
            gift_combo_wait_ms: 1800,
            templates: json!({
                "comment": "{content}",
                "gift": "感谢 {nick} 送的 {item}{count}",
                "join": "欢迎 {nick} 进入直播间",
                "follow": "感谢 {nick} 的关注",
                "like": "感谢 {nick} 的点赞",
                "guard": "感谢 {nick} 开通 {item}",
                "superchat": "感谢 {nick} 的醒目留言 {content}",
            }),
        }
    }
}

impl Config {
    pub fn defaults_value() -> Value {
        serde_json::to_value(Config::default()).expect("Config serializes")
    }

    /// Load `config.json`; missing or parse failure -> defaults (reader.py:122-131).
    pub fn load(path: impl AsRef<Path>) -> Config {
        Config::try_load(path).unwrap_or_default()
    }

    /// Like [`load`], but surfaces a parse/deserialize error (used by the watcher so a
    /// half-written file is retried, matching reader.py:965-973).
    pub fn try_load(path: impl AsRef<Path>) -> Result<Config, String> {
        let mut merged = Config::defaults_value();
        if let Ok(bytes) = std::fs::read(path) {
            let text = strip_bom(&bytes);
            let user: Value = serde_json::from_slice(text.as_bytes()).map_err(|e| e.to_string())?;
            deep_merge(&mut merged, &user);
        }
        serde_json::from_value(merged).map_err(|e| e.to_string())
    }
}

/// Polls a config file's mtime (call ~every 2 s). Returns a fresh `Config` when the file
/// changed and parsed; on a parse failure it keeps the old mtime so the next poll retries
/// (reader.py:939-1007).
pub struct ConfigWatcher {
    path: PathBuf,
    last: Option<SystemTime>,
}

impl ConfigWatcher {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            last: None,
        }
    }

    pub fn poll(&mut self) -> Option<Config> {
        let mtime = std::fs::metadata(&self.path).ok()?.modified().ok()?;
        match self.last {
            None => {
                // Establish the baseline without emitting a change.
                self.last = Some(mtime);
                None
            }
            Some(prev) if prev == mtime => None,
            Some(_) => match Config::try_load(&self.path) {
                Ok(cfg) => {
                    self.last = Some(mtime);
                    Some(cfg)
                }
                Err(_) => None, // keep old mtime: retry next poll
            },
        }
    }
}

/// Deep-merge `override` into `base` (objects recurse; anything else replaces).
pub fn deep_merge(base: &mut Value, over: &Value) {
    match (base, over) {
        (Value::Object(b), Value::Object(o)) => {
            for (k, v) in o {
                match b.get_mut(k) {
                    Some(slot) => deep_merge(slot, v),
                    None => {
                        b.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        (slot, v) => *slot = v.clone(),
    }
}

fn strip_bom(bytes: &[u8]) -> String {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    String::from_utf8_lossy(bytes).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_reader_py() {
        let c = Config::default();
        assert!(c.douyin.enabled && c.douyin.auto_start);
        assert!(!c.bilibili.enabled);
        assert_eq!(c.bilibili.combo_wait_ms, 1500);
        assert_eq!(c.tts.gap_seconds, 5.0);
        assert_eq!(c.tts.dh_min_interval_ms, 10000);
        assert_eq!(c.read.drop_words, vec!["倒立", "翻跟斗"]);
        assert_eq!(c.read.vip_min_diamond, 0);
        assert!(!c.kuaishou.enabled);
        assert_eq!(c.kuaishou.retry_sec, 15);
        assert_eq!(c.ui.event_port, 8796);
        assert!(c.ui.event_enabled);
        assert!(c.tts.voice_enabled);
        assert_eq!(c.tts.bridge_tts_path, "/api/tts");
        assert_eq!(c.tts.bridge_health_path, "/api/health");
    }

    #[test]
    fn missing_file_is_defaults() {
        let c = Config::load("/no/such/config.json");
        assert_eq!(c.tts.output, "dh");
    }

    #[test]
    fn deep_merge_keeps_unset_and_overrides_set() {
        let mut base = Config::defaults_value();
        deep_merge(
            &mut base,
            &json!({"tts": {"gap_seconds": 9.5}, "bilibili": {"enabled": true, "room_id": "42"}}),
        );
        let c: Config = serde_json::from_value(base).unwrap();
        assert_eq!(c.tts.gap_seconds, 9.5);
        assert_eq!(c.tts.output, "dh"); // untouched default
        assert!(c.bilibili.enabled);
        assert_eq!(c.bilibili.room_id, "42");
        assert_eq!(c.bilibili.combo_wait_ms, 1500);
    }

    #[test]
    fn try_load_reports_parse_error_then_accepts_valid() {
        let p = std::env::temp_dir().join(format!("dm_cfg_{}.json", std::process::id()));
        std::fs::write(&p, "{ not json").unwrap();
        assert!(Config::try_load(&p).is_err());
        std::fs::write(&p, r#"{"tts":{"gap_seconds":3.5}}"#).unwrap();
        assert_eq!(Config::try_load(&p).unwrap().tts.gap_seconds, 3.5);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn watcher_first_poll_is_baseline() {
        let p = std::env::temp_dir().join(format!("dm_watch_{}.json", std::process::id()));
        std::fs::write(&p, r#"{"tts":{"gap_seconds":3.5}}"#).unwrap();
        let mut w = ConfigWatcher::new(&p);
        assert!(w.poll().is_none()); // baseline
        assert!(w.poll().is_none()); // unchanged
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn unknown_keys_are_ignored() {
        let mut base = Config::defaults_value();
        deep_merge(&mut base, &json!({"nope": 1, "douyin": {"extra": true}}));
        let c: Config = serde_json::from_value(base).unwrap();
        assert!(c.douyin.enabled);
    }
}
