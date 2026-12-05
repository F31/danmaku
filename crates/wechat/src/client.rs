//! WeChat Channels lifecycle (wechat_client.py): find the CDP page, evaluate
//! `JS_COLLECT` over the DevTools WebSocket, harvest new comments every
//! interval, auto-navigate to the console, reconnect on drop.

use crate::{
    eval_request, eval_value, find_page_target, harvest, parse_collect, EvalReply, CONSOLE_URL,
    JS_COLLECT,
};
use danmaku_core::config::WechatCfg;
use danmaku_core::event::{Event, EventData};
use danmaku_core::log::{dim_log, platform_log};
use danmaku_core::platform::Platform;
use danmaku_ws::{WsClient, WsError};
use serde_json::Value;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub struct WechatClient {
    port: u16,
    interval: f64,
    debug: bool,
    stop: Arc<AtomicBool>,
    ws: Option<WsClient>,
    seq: i64,
    recent: VecDeque<String>,
    baseline: bool,
    last_warn: f64,
    miss: i64,
    last_nav: f64,
}

impl WechatClient {
    pub fn new(cfg: WechatCfg, global_debug: bool, stop: Arc<AtomicBool>) -> Self {
        Self {
            port: cfg.cdp_port,
            interval: (cfg.interval_ms as f64 / 1000.0).max(0.3),
            debug: cfg.debug || global_debug,
            stop,
            ws: None,
            seq: 0,
            recent: VecDeque::new(),
            baseline: false,
            last_warn: 0.0,
            miss: 0,
            last_nav: 0.0,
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
        platform_log("视频号", msg, green, yellow, gray, err);
    }

    fn http_json(&self, path: &str) -> Result<Value, String> {
        let url = format!("http://127.0.0.1:{}{path}", self.port);
        danmaku_http::get_json(&url, Duration::from_secs(5))
    }

    fn connect(&mut self) -> bool {
        let pages = match self.http_json("/json/list") {
            Ok(v) => v,
            Err(_) => return false,
        };
        let page = match find_page_target(&pages) {
            Some(p) => p,
            None => return false,
        };
        let ws_url = match page.get("webSocketDebuggerUrl").and_then(|v| v.as_str()) {
            Some(s) if !s.is_empty() => s.to_string(),
            _ => return false,
        };
        let mut ws = match WsClient::new(&ws_url, None, "cdp-wechat") {
            Ok(w) => w,
            Err(_) => return false,
        };
        if ws.connect(Duration::from_secs(8)).is_err() {
            return false;
        }
        self.ws = Some(ws);
        self.seq = 0;
        let page_url = page.get("url").and_then(|v| v.as_str()).unwrap_or("");
        let short: String = page_url.chars().take(60).collect();
        self.log(
            &format!("中控台已挂载 · {short}"),
            false,
            false,
            false,
            false,
        );
        true
    }

    fn drop_conn(&mut self) {
        if let Some(mut ws) = self.ws.take() {
            ws.close();
        }
    }

    fn eval(&mut self, js: &str, timeout: Duration) -> Option<String> {
        self.ws.as_ref()?;
        self.seq += 1;
        let mid = self.seq;
        let req = eval_request(mid, js);
        let sent = {
            let ws = self.ws.as_mut().unwrap();
            ws.send_text(&req)
        };
        if sent.is_err() {
            self.drop_conn();
            return None;
        }
        let deadline = Instant::now() + timeout;
        loop {
            if Instant::now() >= deadline || self.stopped() {
                return None;
            }
            let recv = {
                let ws = self.ws.as_mut().unwrap();
                ws.recv_message(Some(Duration::from_secs(1)))
            };
            match recv {
                Ok((_op, payload)) => {
                    let text = String::from_utf8_lossy(&payload);
                    let msg: Value = match serde_json::from_str(&text) {
                        Ok(m) => m,
                        Err(_) => continue,
                    };
                    match eval_value(&msg, mid) {
                        EvalReply::NotMine => continue,
                        EvalReply::Val(v) => return v,
                    }
                }
                Err(WsError::Timeout) => continue,
                Err(_) => {
                    self.drop_conn();
                    return None;
                }
            }
        }
    }

    pub fn run(mut self, mut sink: impl FnMut(EventData)) {
        while !self.stopped() {
            if self.ws.is_none() && !self.connect() {
                let now = now_secs();
                if now - self.last_warn > 30.0 {
                    self.last_warn = now;
                    self.log(
                        "等待中控台页面 (请用「启动调试浏览器.cmd」打开视频号助手并进入直播间)",
                        false,
                        true,
                        false,
                        false,
                    );
                }
                if self.wait_or_stop(5.0) {
                    break;
                }
                continue;
            }
            let raw = self.eval(JS_COLLECT, Duration::from_secs(6));
            if raw.is_none() && self.debug {
                dim_log("[视频号] 本次轮询无响应 (CDP 超时)");
            }
            match raw {
                Some(raw) => {
                    if let Some(data) = parse_collect(&raw) {
                        if data.ok {
                            self.miss = 0;
                            self.handle_items(&data.items, &mut sink);
                        } else if data.reason == "no-console" {
                            self.maybe_navigate();
                        }
                    }
                }
                None => self.miss += 1,
            }
            if self.wait_or_stop(self.interval) {
                break;
            }
        }
        self.drop_conn();
    }

    fn handle_items(&mut self, items: &[crate::Item], sink: &mut impl FnMut(EventData)) {
        let fresh = harvest(items, &mut self.recent, &mut self.baseline);
        if self.debug {
            dim_log(&format!(
                "[视频号] 轮询: 列表 {} 条, 新增 {} 条",
                items.len(),
                fresh.len()
            ));
        }
        for (nick, content) in fresh {
            sink(EventData {
                platform: Platform::WeChat,
                event: Event::Chat {
                    nick,
                    uid: None,
                    content,
                },
            });
        }
    }

    fn maybe_navigate(&mut self) {
        self.miss += 1;
        let now = now_secs();
        if self.miss >= 3 && now - self.last_nav > 60.0 {
            self.last_nav = now;
            self.miss = 0;
            let js = format!("location.href='{CONSOLE_URL}'; 'nav'");
            if self.eval(&js, Duration::from_secs(5)).is_some() {
                self.log(
                    "已自动跳转到直播中控台, 等待页面加载…",
                    false,
                    false,
                    false,
                    false,
                );
                self.wait_or_stop(9.0);
            }
        } else if self.miss == 3 && self.debug {
            dim_log("[视频号] 页面上没有评论列表 (等待自动跳转冷却)");
        }
    }
}
