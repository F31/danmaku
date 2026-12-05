//! YouTube lifecycle, ported from `youtube_client.py:172-394`: seed from
//! `live_chat`, long-poll `get_live_chat`, channel `/live` discovery with a
//! `/player` isLive recheck. Uses `reqwest` blocking (native-tls) to mirror
//! Python `requests`.

use crate::{
    channel_live_url, dispatch, extract_seed_fields, last_video_id_before, page_api_key,
    page_client_version, parse_continuation, poll_wait_secs, watch_video_id, Dedupe,
};
use danmaku_core::config::YoutubeCfg;
use danmaku_core::event::EventData;
use danmaku_core::log::platform_log;
use danmaku_core::platform::Platform;
use reqwest::blocking::{Client, Response};
use reqwest::header::{HeaderMap, HeaderValue};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const COOKIE: &str = "CONSENT=YES+1; SOCS=CAI";

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub struct YouTubeClient {
    pub channel: Option<String>,
    pub video_id: Option<String>,
    cfg: YoutubeCfg,
    client: Client,
    stop: Arc<AtomicBool>,
}

impl YouTubeClient {
    pub fn new(target: &str, cfg: YoutubeCfg, stop: Arc<AtomicBool>) -> Self {
        let channel_cfg = if cfg.channel.trim().is_empty() {
            None
        } else {
            Some(cfg.channel.as_str())
        };
        let (channel, video_id) = crate::classify_target(target, channel_cfg);
        let cookie = if cfg.cookie.trim().is_empty() {
            COOKIE.to_string()
        } else {
            cfg.cookie.clone()
        };
        let mut headers = HeaderMap::new();
        if let Ok(v) = HeaderValue::from_str(UA) {
            headers.insert(reqwest::header::USER_AGENT, v);
        }
        if let Ok(v) = HeaderValue::from_str("en-US,en;q=0.9") {
            headers.insert(reqwest::header::ACCEPT_LANGUAGE, v);
        }
        if let Ok(v) = HeaderValue::from_str(&cookie) {
            headers.insert(reqwest::header::COOKIE, v);
        }
        let client = Client::builder()
            .default_headers(headers)
            .redirect(reqwest::redirect::Policy::limited(10))
            .build()
            .unwrap_or_else(|_| Client::new());
        Self {
            channel,
            video_id,
            cfg,
            client,
            stop,
        }
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    fn wait_or_stop(&self, dur: Duration) -> bool {
        let end = Instant::now() + dur;
        while Instant::now() < end {
            if self.stopped() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        self.stopped()
    }

    fn retry_sec(&self) -> i64 {
        self.cfg.retry_sec.max(5)
    }
    fn discover_sec(&self) -> i64 {
        self.cfg.discover_sec.max(15)
    }

    fn log(&self, msg: &str, green: bool, yellow: bool, gray: bool, err: bool) {
        platform_log("YouTube", msg, green, yellow, gray, err);
    }

    pub fn run(self, mut sink: impl FnMut(EventData)) {
        let mut video_id = self.video_id.clone().unwrap_or_default();
        if let Some(ch) = self.channel.clone() {
            self.log(&format!("按频道找直播: {ch}"), false, false, true, false);
        } else {
            self.log(
                &format!("目标 https://www.youtube.com/watch?v={video_id} · 开始拉弹幕"),
                false,
                false,
                true,
                false,
            );
        }
        loop {
            if self.stopped() {
                return;
            }
            if video_id.is_empty() {
                match self.discover() {
                    Some(v) => video_id = v,
                    None => {
                        if self.wait_or_stop(Duration::from_secs(self.discover_sec() as u64)) {
                            return;
                        }
                        continue;
                    }
                }
            }
            let (cont, key, cv) = match self.seed(&video_id) {
                Ok(x) => x,
                Err(e) => {
                    self.log(
                        &format!("连接失败: {e} · {}s 后重试", self.retry_sec()),
                        false,
                        true,
                        false,
                        false,
                    );
                    if self.wait_or_stop(Duration::from_secs(self.retry_sec() as u64)) {
                        return;
                    }
                    continue;
                }
            };
            self.log(
                &format!("已连上聊天流(免 key) · video={video_id} · clientVersion={cv}"),
                true,
                false,
                false,
                false,
            );
            let mut dedupe = Dedupe::default();
            if let Err(e) = self.poll_loop(&video_id, cont, &key, &cv, &mut dedupe, &mut sink) {
                self.log(&format!("会话异常: {e}"), false, false, false, true);
            }
            if self.stopped() {
                return;
            }
            if self.channel.is_some() {
                video_id.clear();
                if self.wait_or_stop(Duration::from_secs(5)) {
                    return;
                }
                continue;
            }
            self.log(
                &format!("{}s 后重连…", self.retry_sec()),
                false,
                false,
                true,
                false,
            );
            if self.wait_or_stop(Duration::from_secs(self.retry_sec() as u64)) {
                return;
            }
        }
    }

    fn seed(&self, video_id: &str) -> Result<(String, String, String), String> {
        let url = format!("https://www.youtube.com/live_chat?v={video_id}&is_popout=1");
        let r = self
            .client
            .get(&url)
            .timeout(Duration::from_secs(25))
            .send()
            .map_err(|e| e.to_string())?;
        let status = r.status().as_u16();
        if status != 200 {
            return Err(format!("chat 页 HTTP {status}"));
        }
        let html = r.text().map_err(|e| e.to_string())?;
        extract_seed_fields(&html)
    }

    fn player_is_live(&self, vid: &str, key: &str, cv: &str) -> bool {
        let mut url = "https://www.youtube.com/youtubei/v1/player".to_string();
        if !key.is_empty() {
            url.push_str("?key=");
            url.push_str(key);
        }
        let body = json!({
            "context": {"client": {"clientName": "WEB", "clientVersion": cv, "hl": "en", "gl": "US"}},
            "videoId": vid
        });
        let resp: Option<Response> = self
            .client
            .post(&url)
            .json(&body)
            .timeout(Duration::from_secs(20))
            .header("Content-Type", "application/json")
            .header("Origin", "https://www.youtube.com")
            .send()
            .ok();
        let resp = match resp {
            Some(r) if r.status().as_u16() == 200 => r,
            _ => return false,
        };
        match resp.json::<Value>() {
            Ok(j) => {
                let vd = j.get("videoDetails");
                let flag = |k: &str| {
                    vd.and_then(|v| v.get(k))
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false)
                };
                flag("isLive") || flag("isLiveContent")
            }
            Err(_) => false,
        }
    }

    fn resolve_live(&self) -> Result<Option<String>, String> {
        let channel = self.channel.clone().unwrap_or_default();
        let url = channel_live_url(&channel);
        let r = self
            .client
            .get(&url)
            .timeout(Duration::from_secs(25))
            .send()
            .map_err(|e| e.to_string())?;
        let status = r.status().as_u16();
        if status != 200 {
            return Err(format!("频道页 HTTP {status}"));
        }
        let final_url = r.url().to_string();
        let html = r.text().map_err(|e| e.to_string())?;
        let key = page_api_key(&html);
        let cv = page_client_version(&html);
        let mut cand = watch_video_id(&final_url).unwrap_or_default();
        if cand.is_empty() {
            let pos = html
                .find("\"isLiveNow\":true")
                .or_else(|| html.find("\"isLive\":true"));
            if let Some(pos) = pos {
                cand = last_video_id_before(&html, pos).unwrap_or_default();
            }
        }
        if cand.is_empty() {
            return Ok(None);
        }
        if !self.player_is_live(&cand, &key, &cv) {
            return Ok(None);
        }
        Ok(Some(cand))
    }

    fn discover(&self) -> Option<String> {
        match self.resolve_live() {
            Ok(Some(v)) => {
                self.log(&format!("频道当前直播 → {v}"), true, false, false, false);
                Some(v)
            }
            Ok(None) => {
                self.log(
                    &format!("频道没在直播 · {}s 后再看", self.discover_sec()),
                    false,
                    false,
                    true,
                    false,
                );
                None
            }
            Err(e) => {
                self.log(
                    &format!("找直播失败: {e} · {}s 后再找", self.discover_sec()),
                    false,
                    true,
                    false,
                    false,
                );
                None
            }
        }
    }

    fn poll_loop(
        &self,
        video_id: &str,
        mut cont: String,
        key: &str,
        cv: &str,
        dedupe: &mut Dedupe,
        sink: &mut impl FnMut(EventData),
    ) -> Result<(), String> {
        let mut url = "https://www.youtube.com/youtubei/v1/live_chat/get_live_chat".to_string();
        if !key.is_empty() {
            url.push_str("?key=");
            url.push_str(key);
        }
        let mut err_streak = 0i64;
        loop {
            if self.stopped() {
                return Ok(());
            }
            let body = json!({
                "context": {"client": {"clientName": "WEB", "clientVersion": cv, "hl": "en", "gl": "US"}},
                "continuation": cont
            });
            let r = self
                .client
                .post(&url)
                .json(&body)
                .timeout(Duration::from_secs(20))
                .header("Content-Type", "application/json")
                .header("Origin", "https://www.youtube.com")
                .header(
                    "Referer",
                    format!("https://www.youtube.com/watch?v={video_id}"),
                )
                .send();
            let r = match r {
                Ok(r) => r,
                Err(_) => {
                    err_streak += 1;
                    let wait = (3 * err_streak).min(60);
                    self.log(
                        &format!("轮询异常 · {wait}s 后重试"),
                        false,
                        true,
                        false,
                        false,
                    );
                    if self.wait_or_stop(Duration::from_secs(wait as u64)) {
                        return Ok(());
                    }
                    continue;
                }
            };
            let status = r.status().as_u16();
            if status != 200 {
                err_streak += 1;
                let wait = (3 * err_streak).min(60);
                self.log(
                    &format!("轮询 HTTP {status} · {wait}s 后重试"),
                    false,
                    true,
                    false,
                    false,
                );
                if self.wait_or_stop(Duration::from_secs(wait as u64)) {
                    return Ok(());
                }
                continue;
            }
            err_streak = 0;
            let j: Value = match r.json() {
                Ok(j) => j,
                Err(_) => {
                    self.log("响应不是 JSON, 重新 seed", false, true, false, false);
                    return Ok(());
                }
            };
            let lc = j
                .get("continuationContents")
                .and_then(|c| c.get("liveChatContinuation"))
                .cloned()
                .filter(Value::is_object);
            let lc = match lc {
                Some(v) => v,
                None => {
                    if let Some(actions) = j.get("actions") {
                        json!({"actions": actions, "continuations": j.get("continuations").cloned().unwrap_or(json!([]))})
                    } else {
                        Value::Null
                    }
                }
            };
            if let Some(actions) = lc.get("actions").and_then(|a| a.as_array()) {
                for a in actions {
                    self.on_action(a, dedupe, sink);
                }
            }
            let next = match parse_continuation(&lc) {
                Some(x) => x,
                None => {
                    self.log(
                        "聊天流结束(直播下播/聊天被关) —— 等主播重开播",
                        false,
                        true,
                        false,
                        false,
                    );
                    return Ok(());
                }
            };
            cont = next.0;
            let secs = poll_wait_secs(self.cfg.poll_ms, next.1);
            if self.wait_or_stop(Duration::from_secs_f64(secs)) {
                return Ok(());
            }
        }
    }

    fn on_action(&self, action: &Value, dedupe: &mut Dedupe, sink: &mut impl FnMut(EventData)) {
        let item = match action.get("addChatItemAction").and_then(|a| a.get("item")) {
            Some(i) => i,
            None => return,
        };
        let obj = match item.as_object() {
            Some(o) => o,
            None => return,
        };
        let now = now_secs();
        if let Some((kind, p)) = obj.iter().next() {
            if p.is_object() {
                for ev in dispatch(kind, p, dedupe, now) {
                    sink(EventData {
                        platform: Platform::YouTube,
                        event: ev,
                    });
                }
            }
        }
    }
}
