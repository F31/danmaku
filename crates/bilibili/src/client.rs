//! Bilibili lifecycle (bilibili_client.py): buvid cookie jar, room_init,
//! GenWebTicket, nav mid, WBI-signed getDanmuInfo, wss auth/heartbeat/drain with
//! zlib, offline low-frequency poll, reconnect, and gift combo flush.

use crate::{
    decode_messages, dispatch_command, encode_query, frame_header, gen_web_ticket_sign, mixin_key,
    pack, wbi_sign, GiftAggregator, OP_AUTH, OP_AUTH_REPLY, OP_HEARTBEAT, OP_HEARTBEAT_REPLY,
    OP_MESSAGE,
};
use danmaku_core::config::BilibiliCfg;
use danmaku_core::event::EventData;
use danmaku_core::log::{dim_log, platform_log};
use danmaku_core::platform::Platform;
use danmaku_ws::{WsClient, WsError};
use reqwest::blocking::Client;
use reqwest::cookie::Jar;
use reqwest::Url;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36";

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn jstr(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(b)) => (if *b { "True" } else { "False" }).to_string(),
        Some(Value::Number(n)) => n.to_string(),
        Some(_) => String::new(),
    }
}

fn as_i64(v: Option<&Value>, default: i64) -> i64 {
    match v {
        Some(Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f.trunc() as i64))
            .unwrap_or(default),
        Some(Value::String(s)) => s.trim().parse::<i64>().unwrap_or(default),
        Some(Value::Bool(b)) => {
            if *b {
                1
            } else {
                0
            }
        }
        _ => default,
    }
}

/// First run of 32 hex chars followed by '.', matching `([0-9a-f]{32})\.\w+`.
pub fn extract_32hex(s: &str) -> String {
    let b = s.as_bytes();
    let mut i = 0;
    while i + 32 < b.len() {
        let is_hex = b[i..i + 32].iter().all(|c| c.is_ascii_hexdigit());
        if is_hex && b[i + 32] == b'.' {
            return String::from_utf8_lossy(&b[i..i + 32]).to_string();
        }
        i += 1;
    }
    String::new()
}

enum End {
    Stop,
    Reconnect,
}

pub struct BilibiliClient {
    room_input: Arc<RwLock<String>>,
    stop: Arc<AtomicBool>,
    reconnect: Arc<AtomicBool>,
    client: Client,
    jar: Arc<Jar>,
    room_id: i64,
    live_status: i64,
    offline_notified: bool,
    agg: GiftAggregator,
    combo_wait: f64,
    retry_sec: i64,
    nav: (i64, f64),
    boot: (String, String, f64),
}

impl BilibiliClient {
    pub fn new(
        room_input: Arc<RwLock<String>>,
        cfg: BilibiliCfg,
        stop: Arc<AtomicBool>,
        reconnect: Arc<AtomicBool>,
    ) -> Self {
        let jar = Arc::new(Jar::default());
        if !cfg.cookie.trim().is_empty() {
            for base in [
                "https://www.bilibili.com/",
                "https://api.bilibili.com/",
                "https://api.live.bilibili.com/",
                "https://live.bilibili.com/",
            ] {
                if let Ok(u) = Url::parse(base) {
                    jar.add_cookie_str(&cfg.cookie, &u);
                }
            }
        }
        let mut builder = Client::builder()
            .redirect(reqwest::redirect::Policy::limited(10))
            .cookie_provider(jar.clone());
        if let Ok(v) = reqwest::header::HeaderValue::from_str(UA) {
            let mut headers = reqwest::header::HeaderMap::new();
            headers.insert(reqwest::header::USER_AGENT, v);
            if let Ok(r) = reqwest::header::HeaderValue::from_str("https://live.bilibili.com/") {
                headers.insert(reqwest::header::REFERER, r);
            }
            builder = builder.default_headers(headers);
        }
        let client = builder.build().unwrap_or_else(|_| Client::new());
        let combo_wait = (cfg.combo_wait_ms as f64 / 1000.0).max(0.3);
        let retry_sec = cfg.retry_sec.max(5);
        Self {
            room_input,
            stop,
            reconnect,
            client,
            jar,
            room_id: 0,
            live_status: -1,
            offline_notified: false,
            agg: GiftAggregator::default(),
            combo_wait,
            retry_sec,
            nav: (0, 0.0),
            boot: (String::new(), String::new(), 0.0),
        }
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    fn room_input(&self) -> String {
        self.room_input
            .read()
            .map(|g| g.trim().to_string())
            .unwrap_or_default()
    }

    fn wait_or_stop(&self, secs: f64) -> bool {
        let end = Instant::now() + Duration::from_secs_f64(secs.max(0.0));
        while Instant::now() < end {
            if self.stopped() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        self.stopped()
    }

    fn log(&self, msg: &str, green: bool, yellow: bool, gray: bool, err: bool) {
        platform_log("B站", msg, green, yellow, gray, err);
    }

    fn http_json(&self, url: &str) -> Result<Value, String> {
        let r = self
            .client
            .get(url)
            .timeout(Duration::from_secs(10))
            .send()
            .map_err(|e| e.to_string())?;
        r.json::<Value>().map_err(|e| e.to_string())
    }

    fn make_opener(&self) {
        let _ = self
            .client
            .get("https://www.bilibili.com/")
            .timeout(Duration::from_secs(10))
            .send()
            .map(|r| r.bytes().map(|_| ()));
    }

    fn nav_mid(&mut self) -> i64 {
        let now = now_secs();
        if self.nav.1 > now {
            return self.nav.0;
        }
        let mid = match self.http_json("https://api.bilibili.com/x/web-interface/nav") {
            Ok(j) => {
                let code = as_i64(j.get("code"), -1);
                let is_login = j
                    .get("data")
                    .and_then(|d| d.get("isLogin"))
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                if code == 0 && is_login {
                    as_i64(j.get("data").and_then(|d| d.get("mid")), 0)
                } else {
                    self.log(
                        &format!("cookie 未登录(code={code}) → 按游客连弹幕(uid=0)"),
                        false,
                        false,
                        true,
                        false,
                    );
                    0
                }
            }
            Err(e) => {
                self.log(
                    &format!("nav 探测失败({e}) → 按游客 uid=0"),
                    false,
                    false,
                    true,
                    false,
                );
                0
            }
        };
        self.nav = (mid, now + 300.0);
        mid
    }

    /// Returns `(ticket, mixin)`, cached ~2 days.
    fn boot(&mut self) -> Result<(String, String), String> {
        let now = now_secs();
        if self.boot.2 > now && !self.boot.1.is_empty() {
            return Ok((self.boot.0.clone(), self.boot.1.clone()));
        }
        let ts = now as i64;
        let hexsign = gen_web_ticket_sign(ts);
        let url = format!(
            "https://api.bilibili.com/bapis/bilibili.api.ticket.v1.Ticket/GenWebTicket?key_id=ec02&hexsign={hexsign}&context%5Bts%5D={ts}&csrf="
        );
        let j = self
            .client
            .post(&url)
            .body("")
            .timeout(Duration::from_secs(10))
            .send()
            .map_err(|e| e.to_string())?
            .json::<Value>()
            .map_err(|e| e.to_string())?;
        let code = as_i64(j.get("code"), -1);
        if code != 0 {
            return Err(format!(
                "GenWebTicket 失败: code={code} {}",
                jstr(j.get("message"))
            ));
        }
        let d = j.get("data");
        let ticket = jstr(d.and_then(|d| d.get("ticket")));
        let mut img_key = extract_32hex(&jstr(
            d.and_then(|d| d.get("nav")).and_then(|n| n.get("img")),
        ));
        let mut sub_key = extract_32hex(&jstr(
            d.and_then(|d| d.get("nav")).and_then(|n| n.get("sub")),
        ));
        if img_key.is_empty() || sub_key.is_empty() {
            if let Ok(j2) = self.http_json("https://api.bilibili.com/x/web-interface/nav") {
                let w = j2.get("data").and_then(|d| d.get("wbi_img"));
                img_key = extract_32hex(&jstr(w.and_then(|w| w.get("img_url"))));
                sub_key = extract_32hex(&jstr(w.and_then(|w| w.get("sub_url"))));
            }
        }
        if img_key.is_empty() || sub_key.is_empty() {
            return Err("未取得 WBI img_key/sub_key".into());
        }
        let mixin = mixin_key(&img_key, &sub_key);
        if !ticket.is_empty() {
            for base in [
                "https://api.live.bilibili.com/",
                "https://live.bilibili.com/",
            ] {
                if let Ok(u) = Url::parse(base) {
                    self.jar
                        .add_cookie_str(&format!("bili_ticket={ticket}"), &u);
                }
            }
        }
        self.boot = (ticket.clone(), mixin.clone(), now + 86400.0 * 2.0);
        Ok((ticket, mixin))
    }

    fn resolve_room(&mut self) -> Result<(), String> {
        let url = format!(
            "https://api.live.bilibili.com/room/v1/Room/room_init?id={}",
            self.room_input()
        );
        let j = self.http_json(&url)?;
        let code = as_i64(j.get("code"), -1);
        if code != 0 {
            let msg = jstr(j.get("message"));
            return Err(format!(
                "room_init 失败: {}",
                if msg.is_empty() {
                    code.to_string()
                } else {
                    msg
                }
            ));
        }
        let d = j.get("data");
        let room_id = as_i64(d.and_then(|d| d.get("room_id")), 0);
        if room_id == 0 {
            return Err("未拿到真实房间号".into());
        }
        self.room_id = room_id;
        self.live_status = as_i64(d.and_then(|d| d.get("live_status")), -1);
        Ok(())
    }

    fn get_danmu_info(&mut self) -> Result<(String, Vec<Value>), String> {
        let (_ticket, mixin) = self.boot()?;
        let id = self.room_id.to_string();
        let signed = wbi_sign(
            &[("id", id.as_str()), ("type", "0")],
            &mixin,
            now_secs() as i64,
        );
        let url = format!(
            "https://api.live.bilibili.com/xlive/web-room/v1/index/getDanmuInfo?{}",
            encode_query(&signed)
        );
        let j = self.http_json(&url)?;
        let code = as_i64(j.get("code"), -1);
        if code != 0 {
            return Err(format!(
                "getDanmuInfo 失败: code={code} {}",
                jstr(j.get("message"))
            ));
        }
        let d = j.get("data");
        let token = jstr(d.and_then(|d| d.get("token")));
        let hosts = d
            .and_then(|d| d.get("host_list"))
            .and_then(|h| h.as_array())
            .cloned()
            .unwrap_or_else(|| {
                vec![json!({"host":"broadcastlv.chat.bilibili.com","wss_port":443})]
            });
        Ok((token, hosts))
    }

    pub fn run(mut self, mut sink: impl FnMut(EventData)) {
        self.make_opener();
        loop {
            if self.stopped() {
                return;
            }
            if let Err(e) = self.boot() {
                self.log(&format!("房间解析失败: {e}"), false, false, false, true);
                if self.wait_or_stop(self.retry_sec as f64) {
                    return;
                }
                continue;
            }
            if let Err(e) = self.resolve_room() {
                self.log(&format!("房间解析失败: {e}"), false, false, false, true);
                if self.wait_or_stop(self.retry_sec as f64) {
                    return;
                }
                continue;
            }
            if self.live_status == 1 {
                self.log(
                    &format!("真实房间 {} · 正在直播", self.room_id),
                    true,
                    false,
                    false,
                    false,
                );
            } else if self.live_status == 0 {
                if !self.offline_notified {
                    self.offline_notified = true;
                    self.log(
                        &format!(
                            "真实房间 {} · 未开播 (低频探活中, 开播自动接入)",
                            self.room_id
                        ),
                        false,
                        true,
                        false,
                        false,
                    );
                }
                if self.wait_or_stop(60.0) {
                    return;
                }
                continue;
            } else {
                self.log(
                    &format!(
                        "真实房间 {} · live_status={}",
                        self.room_id, self.live_status
                    ),
                    false,
                    true,
                    false,
                    false,
                );
            }
            self.offline_notified = false;
            match self.session(&mut sink) {
                Ok(End::Reconnect) => {
                    self.log(
                        "检测到直播间切换，重新解析并连接…",
                        true,
                        false,
                        false,
                        false,
                    );
                    continue;
                }
                Ok(End::Stop) => {}
                Err(WsError::Closed(e)) => {
                    self.log(&format!("WS 断开: {e}"), false, true, false, false)
                }
                Err(e) => self.log(&format!("会话异常: {e}"), false, false, false, true),
            }
            if self.stopped() {
                return;
            }
            self.log(
                &format!("{}s 后重连…", self.retry_sec),
                false,
                false,
                true,
                false,
            );
            if self.wait_or_stop(self.retry_sec as f64) {
                return;
            }
        }
    }

    fn session(&mut self, sink: &mut impl FnMut(EventData)) -> Result<End, WsError> {
        let (token, hosts) = self.get_danmu_info().map_err(WsError::Closed)?;
        let host0 = hosts.first().cloned().unwrap_or(Value::Null);
        let host = {
            let h = jstr(host0.get("host"));
            if h.is_empty() {
                "broadcastlv.chat.bilibili.com".to_string()
            } else {
                h
            }
        };
        let port = as_i64(host0.get("wss_port"), 443) as u16;
        let url = format!("wss://{host}:{port}/sub");
        let mut ws = WsClient::new(
            &url,
            Some(vec![
                (
                    "Origin".to_string(),
                    "https://live.bilibili.com".to_string(),
                ),
                ("User-Agent".to_string(), UA.to_string()),
            ]),
            format!("bili:{}", self.room_id),
        )
        .map_err(|e| WsError::Parse(e.to_string()))?;
        ws.connect(Duration::from_secs(15))?;
        let uid = self.nav_mid();
        let auth = json!({
            "uid": uid, "roomid": self.room_id, "protover": 2,
            "platform": "web", "type": 2, "key": token, "clientver": "2.0.11"
        })
        .to_string();
        ws.send_binary(&pack(OP_AUTH, auth.as_bytes(), 1, 1))?;
        self.log(
            &format!("已连接 {url}, 等待鉴权…"),
            false,
            false,
            true,
            false,
        );
        let res = self.drain(&mut ws, sink);
        ws.close();
        res
    }

    fn drain(
        &mut self,
        ws: &mut WsClient,
        sink: &mut impl FnMut(EventData),
    ) -> Result<End, WsError> {
        let mut last_hb = Instant::now();
        loop {
            if self.stopped() {
                return Ok(End::Stop);
            }
            if self.reconnect.swap(false, Ordering::SeqCst) {
                return Ok(End::Reconnect);
            }
            if last_hb.elapsed() >= Duration::from_secs(30) {
                ws.send_binary(&pack(OP_HEARTBEAT, b"[object Object]", 1, 1))?;
                last_hb = Instant::now();
            }
            match ws.recv_message(Some(Duration::from_secs(1))) {
                Ok((_op, body)) => {
                    if body.len() < 16 {
                        continue;
                    }
                    let (total, hl, protover, op, _seq) = match frame_header(&body) {
                        Some(h) => h,
                        None => continue,
                    };
                    let total = total as usize;
                    let hl = hl as usize;
                    if total < 16 || total > body.len() || hl > total {
                        continue;
                    }
                    let payload = &body[hl..total];
                    match op {
                        OP_AUTH_REPLY => {
                            let code = serde_json::from_slice::<Value>(payload)
                                .ok()
                                .and_then(|j| j.get("code").and_then(|c| c.as_i64()));
                            if code == Some(0) {
                                self.log("B站弹幕连接鉴权成功 ✓", true, false, false, false);
                            } else {
                                return Err(WsError::Closed(format!("鉴权被拒 code={code:?}")));
                            }
                        }
                        OP_HEARTBEAT_REPLY => {
                            if payload.len() >= 4 {
                                let pop = u32::from_be_bytes([
                                    payload[0], payload[1], payload[2], payload[3],
                                ]);
                                dim_log(&format!("人气值 {pop}"));
                            }
                        }
                        OP_MESSAGE => {
                            for (cmd, data) in decode_messages(payload, protover) {
                                self.handle(cmd, &data, sink);
                            }
                            let now = now_secs();
                            self.flush(now, sink);
                        }
                        _ => {}
                    }
                }
                Err(WsError::Timeout) => {
                    let now = now_secs();
                    self.flush(now, sink);
                }
                Err(e) => return Err(e),
            }
        }
    }

    fn handle(&mut self, cmd: String, data: &Value, sink: &mut impl FnMut(EventData)) {
        if cmd == "SEND_GIFT" || cmd == "COMBO_SEND" {
            let d = data.get("data").cloned().unwrap_or(Value::Null);
            let now = now_secs();
            for ev in self.agg.feed(&d, now) {
                self.emit(ev, sink);
            }
            return;
        }
        if cmd == "LIVE" {
            self.log("检测到开播信号 LIVE", true, false, false, false);
            return;
        }
        for ev in dispatch_command(&cmd, data, self.room_id) {
            self.emit(ev, sink);
        }
    }

    fn flush(&mut self, now: f64, sink: &mut impl FnMut(EventData)) {
        for ev in self.agg.flush_expired(now, self.combo_wait) {
            self.emit(ev, sink);
        }
    }

    fn emit(&self, ev: danmaku_core::event::Event, sink: &mut impl FnMut(EventData)) {
        sink(EventData {
            platform: Platform::Bilibili,
            event: ev,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_hex_from_url() {
        assert_eq!(
            extract_32hex("https://i0.hdslb.com/bfs/wbi/7cd084941338484aae1ad9425b84077c.png"),
            "7cd084941338484aae1ad9425b84077c"
        );
        assert_eq!(extract_32hex("nothing here"), "");
        assert_eq!(extract_32hex("abcdef.xyz"), "");
    }
}
