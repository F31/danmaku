//! Kuaishou live lifecycle: room page → `live-stream-id`, GraphQL
//! `WebSocketInfoQuery` → token + WS URL, then the binary protobuf WS
//! (connect request, 20 s heartbeat, BARRAGE frames → events).

use crate::{
    build_connect, build_heartbeat, extract_stream_id, page_id, parse_barrage, parse_ws_info,
    response_type, GiftCatalog, TYPE_BARRAGE,
};
use danmaku_core::config::KuaishouCfg;
use danmaku_core::event::EventData;
use danmaku_core::log::platform_log;
use danmaku_core::platform::Platform;
use danmaku_ws::{WsClient, WsError};
use reqwest::blocking::Client;
use serde_json::json;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const PAGE_URL: &str = "https://live.kuaishou.com/u/";
const GRAPHQL_URL: &str = "https://live.kuaishou.com/live_graphql";
const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const WS_QUERY: &str = "query WebSocketInfoQuery($liveStreamId: String) {\n  webSocketInfo(liveStreamId: $liveStreamId) {\n    token\n    webSocketUrls\n    __typename\n  }\n}\n";

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

pub struct KuaishouClient {
    pub user_id: String,
    cfg: KuaishouCfg,
    stop: Arc<AtomicBool>,
    client: Client,
}

impl KuaishouClient {
    pub fn new(user_id: impl Into<String>, cfg: KuaishouCfg, stop: Arc<AtomicBool>) -> Self {
        Self {
            user_id: user_id.into(),
            cfg,
            stop,
            client: Client::builder()
                .timeout(Duration::from_secs(15))
                .build()
                .unwrap_or_else(|_| Client::new()),
        }
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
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
        platform_log("快手", msg, green, yellow, gray, err);
    }

    /// Page → stream id; GraphQL → (token, ws url).
    fn fetch_ws_info(&self) -> Result<(String, String, String), String> {
        let referer = format!("{PAGE_URL}{}", self.user_id);
        let mut page_req = self.client.get(&referer).header("User-Agent", UA);
        if !self.cfg.cookie.trim().is_empty() {
            page_req = page_req.header("Cookie", self.cfg.cookie.trim());
        }
        let resp = page_req.send().map_err(|e| e.to_string())?;
        if resp.status().as_u16() != 200 {
            return Err(format!("房间页 HTTP {}", resp.status().as_u16()));
        }
        let html = resp.text().map_err(|e| e.to_string())?;
        let stream_id = extract_stream_id(&html).ok_or_else(|| {
            if self.cfg.cookie.trim().is_empty() {
                "未拿到 live-stream-id（未开播，或快手需要登录 Cookie：config.kuaishou.cookie）"
                    .to_string()
            } else {
                "未拿到 live-stream-id（未开播或 Cookie 失效）".to_string()
            }
        })?;

        let body = json!({
            "operationName": "WebSocketInfoQuery",
            "variables": { "liveStreamId": stream_id },
            "query": WS_QUERY,
        });
        let mut req = self
            .client
            .post(GRAPHQL_URL)
            .header("User-Agent", UA)
            .header("Content-Type", "application/json")
            .header("Origin", "https://live.kuaishou.com")
            .header("Referer", &referer);
        if !self.cfg.cookie.trim().is_empty() {
            req = req.header("Cookie", self.cfg.cookie.trim());
        }
        let v = req
            .json(&body)
            .send()
            .map_err(|e| e.to_string())?
            .json::<serde_json::Value>()
            .map_err(|e| e.to_string())?;
        let (token, url) =
            parse_ws_info(&v).ok_or_else(|| "WebSocketInfo 响应缺少 token/URL".to_string())?;
        Ok((stream_id, token, url))
    }

    fn get_json(&self, url: &str, referer: &str) -> Option<serde_json::Value> {
        let mut req = self
            .client
            .get(url)
            .header("User-Agent", UA)
            .header("Referer", referer);
        if !self.cfg.cookie.trim().is_empty() {
            req = req.header("Cookie", self.cfg.cookie.trim());
        }
        req.send().ok()?.json::<serde_json::Value>().ok()
    }

    /// Gift name catalog (public) + optional values from the gift panel API.
    fn fetch_catalog(&self, stream_id: &str) -> GiftCatalog {
        let referer = format!("{PAGE_URL}{}", self.user_id);
        let mut cat = GiftCatalog::default();
        if let Some(v) = self.get_json(
            "https://live.kuaishou.com/live_api/emoji/allgifts",
            &referer,
        ) {
            cat.merge_allgifts(&v);
        }
        let url =
            format!("https://live.kuaishou.com/live_api/emoji/gift-list?liveStreamId={stream_id}");
        if let Some(v) = self.get_json(&url, &referer) {
            cat.merge_gift_list(&v);
        }
        cat
    }

    pub fn run(self, mut sink: impl FnMut(EventData)) {
        let mut backoff = self.cfg.retry_sec.max(5);
        while !self.stopped() {
            match self.session(&mut sink) {
                Ok(()) => {}
                Err(WsError::Closed(e)) => {
                    self.log(&format!("连接断开: {e}"), false, true, false, false)
                }
                Err(e) => self.log(&format!("会话异常: {e}"), false, false, false, true),
            }
            if self.stopped() {
                return;
            }
            self.log(&format!("{backoff}s 后重连…"), false, false, true, false);
            if self.wait_or_stop(backoff as f64) {
                return;
            }
            backoff = (backoff + 3).min(60);
        }
    }

    fn session(&self, sink: &mut impl FnMut(EventData)) -> Result<(), WsError> {
        let (stream_id, token, url) = self.fetch_ws_info().map_err(WsError::Closed)?;
        let catalog = self.fetch_catalog(&stream_id);
        if !catalog.is_empty() {
            self.log(
                &format!("礼物目录: {} 个名称", catalog.len()),
                false,
                false,
                true,
                false,
            );
        }
        self.log(
            &format!("房间 {} · 连接弹幕…", self.user_id),
            false,
            false,
            true,
            false,
        );
        let mut headers = vec![
            (
                "Origin".to_string(),
                "https://live.kuaishou.com".to_string(),
            ),
            ("User-Agent".to_string(), UA.to_string()),
        ];
        if !self.cfg.cookie.trim().is_empty() {
            headers.push(("Cookie".to_string(), self.cfg.cookie.trim().to_string()));
        }
        let mut ws = WsClient::new(&url, Some(headers), format!("ks:{}", self.user_id))
            .map_err(|e| WsError::Parse(e.to_string()))?;
        ws.connect(Duration::from_secs(15))?;
        ws.send_binary(&build_connect(&token, &stream_id, &page_id(now_ms())))?;
        self.log("弹幕流已连接", true, false, false, false);
        let mut last_hb = Instant::now();
        while !self.stopped() {
            if last_hb.elapsed() >= Duration::from_secs(20) {
                ws.send_binary(&build_heartbeat(now_ms() as u64))?;
                last_hb = Instant::now();
            }
            match ws.recv_message(Some(Duration::from_secs(1))) {
                Ok((_op, payload)) => match response_type(&payload) {
                    Some(TYPE_BARRAGE) => {
                        for ev in parse_barrage(&payload, Some(&catalog)) {
                            sink(EventData {
                                platform: Platform::Kuaishou,
                                event: ev,
                            });
                        }
                    }
                    Some(300) => self.log("鉴权成功", true, false, false, false),
                    Some(101) => {}
                    _ => {}
                },
                Err(WsError::Timeout) => continue,
                Err(e) => return Err(e),
            }
        }
        ws.close();
        Ok(())
    }
}
