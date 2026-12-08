//! Shared runtime state: policy → DH/TTS execution, live status polling, config apply.

use crate::event_hub::EventHub;
use danmaku_core::config::Config;
use danmaku_core::event::{Actor, Event, RoomRef, WireEvent};
use danmaku_core::log::{plain, YELLOW};
use danmaku_core::platform::Platform;
use danmaku_reader::{Action, DhThrottle, Policy, SettledGift};
use danmaku_tts::Worker;
use reqwest::blocking::Client;
use serde_json::{json, Map, Value};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::live_status::fetch_douyin_room_info;
fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub(crate) fn persist(base: &Path, cfg: &Config) {
    if let Ok(s) = serde_json::to_string_pretty(cfg) {
        let _ = std::fs::write(base.join("config.json"), s);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DouyinScope {
    pub(crate) room: String,
    pub(crate) generation: u32,
}

static NEXT_EVENT: AtomicU64 = AtomicU64::new(1);

fn new_event_id(kind: &str) -> String {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let serial = NEXT_EVENT.fetch_add(1, Ordering::Relaxed);
    format!("{}-{ms}-{serial}", kind.to_lowercase())
}

fn settled_gift_id(platform: Platform, room: Option<&RoomRef>, gift: &SettledGift) -> String {
    if let Some(group) = &gift.group {
        let mut hash = DefaultHasher::new();
        platform.as_str().hash(&mut hash);
        room.map(|r| (&r.id, r.generation)).hash(&mut hash);
        group.hash(&mut hash);
        return format!("gift-{:016x}", hash.finish());
    }
    new_event_id("gift")
}

pub(crate) struct Shared {
    policy: Mutex<Policy>,
    douyin_scope: Mutex<Option<DouyinScope>>,
    dh: Mutex<DhThrottle>,
    pub(crate) worker: Option<Arc<Worker>>,
    cfg: Mutex<Config>,
    pub(crate) stop: Arc<AtomicBool>,
    douyin_room: Arc<RwLock<String>>,
    douyin_reconnect: Arc<AtomicBool>,
    douyin_live_name: Arc<RwLock<String>>,
    last_room_name: Mutex<String>,
    last_name_fetch: Mutex<f64>,
    douyin_live: Mutex<Option<bool>>,
    live_poll: Mutex<Option<bool>>,
    live_streak: Mutex<u32>,
    bilibili_room: Arc<RwLock<String>>,
    bilibili_reconnect: Arc<AtomicBool>,
    client: Client,
    dh_idle: AtomicBool,
    print_only: bool,
    pub(crate) events: Option<Arc<EventHub>>,
}

impl Shared {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        cfg: Config,
        worker: Option<Arc<Worker>>,
        stop: Arc<AtomicBool>,
        print_only: bool,
        douyin_room: Arc<RwLock<String>>,
        douyin_reconnect: Arc<AtomicBool>,
        bilibili_room: Arc<RwLock<String>>,
        bilibili_reconnect: Arc<AtomicBool>,
        douyin_live_name: Arc<RwLock<String>>,
        events: Option<Arc<EventHub>>,
    ) -> Self {
        let policy = Policy::new(cfg.read.clone(), cfg.debug);
        let interval = (cfg.tts.dh_min_interval_ms as f64 / 1000.0).max(0.0);
        let dh = DhThrottle::new(interval);
        let client = Client::builder()
            .timeout(Duration::from_secs(3))
            .build()
            .unwrap_or_else(|_| Client::new());
        Self {
            policy: Mutex::new(policy),
            douyin_scope: Mutex::new(None),
            dh: Mutex::new(dh),
            worker,
            cfg: Mutex::new(cfg),
            stop,
            douyin_room,
            douyin_reconnect,
            douyin_live_name,
            last_room_name: Mutex::new(String::new()),
            last_name_fetch: Mutex::new(0.0),
            douyin_live: Mutex::new(None),
            live_poll: Mutex::new(None),
            live_streak: Mutex::new(0),
            bilibili_room,
            bilibili_reconnect,
            client,
            dh_idle: AtomicBool::new(false),
            print_only,
            events,
        }
    }

    fn room_for(&self, platform: Platform, scope: Option<&DouyinScope>) -> Option<RoomRef> {
        if platform == Platform::Douyin {
            return scope.map(|s| RoomRef {
                id: s.room.clone(),
                generation: Some(s.generation),
            });
        }
        let id = {
            let c = self.cfg.lock().unwrap();
            match platform {
                Platform::Bilibili => c.bilibili.room_id.clone(),
                Platform::YouTube => c.youtube.video_id.clone(),
                Platform::Kuaishou => c.kuaishou.user_id.clone(),
                Platform::WeChat => String::new(),
                Platform::Douyin => unreachable!(),
            }
        };
        (!id.trim().is_empty()).then_some(RoomRef {
            id,
            generation: None,
        })
    }

    fn publish_event(&self, platform: Platform, event: &Event, scope: Option<&DouyinScope>) {
        let (kind, body) = describe_event(event);
        danmaku_core::log::event_line(platform.as_str(), "", &kind, &body);
        let Some(hub) = &self.events else { return };
        let wire = WireEvent {
            v: 1,
            id: new_event_id(&kind),
            ts: now_secs(),
            platform: platform.as_str().to_string(),
            kind,
            room: self.room_for(platform, scope),
            actor: event.actor(),
            data: event.data(),
            settled: if matches!(event, Event::Gift { .. }) {
                Some(false)
            } else {
                None
            },
            body: Some(body),
        };
        if let Ok(line) = serde_json::to_string(&wire) {
            hub.publish(&line);
        }
    }

    fn publish_settled(&self, gift: &SettledGift, scope: Option<&DouyinScope>) {
        let Some(hub) = &self.events else { return };
        let room = self.room_for(gift.platform, scope);
        let wire = WireEvent {
            v: 1,
            id: settled_gift_id(gift.platform, room.as_ref(), gift),
            ts: now_secs(),
            platform: gift.platform.as_str().to_string(),
            kind: "Gift".to_string(),
            room,
            actor: Some(Actor {
                nick: gift.nick.clone(),
                uid: gift.uid.clone(),
            }),
            data: json!({
                "item": &gift.item,
                "count": gift.num,
                "value": gift.value,
                "value_unit": "diamond",
                "group": &gift.group,
            }),
            settled: Some(true),
            body: None,
        };
        if let Ok(line) = serde_json::to_string(&wire) {
            hub.publish(&line);
        }
    }

    fn exec(&self, actions: Vec<Action>) {
        if self.print_only {
            return;
        }
        let (output, dh_url, interval, voice_enabled) = {
            let c = self.cfg.lock().unwrap();
            (
                c.tts.output.to_lowercase(),
                c.tts.dh_url.clone(),
                c.tts.dh_min_interval_ms as f64 / 1000.0,
                c.tts.voice_enabled,
            )
        };
        for a in actions {
            if output == "dh" || output == "both" {
                let direct =
                    a.priority == "vip" || !a.tag.starts_with("comment") || interval <= 0.0;
                if direct {
                    self.dh_say(&a.text, &a.priority, &a.extra, &dh_url);
                } else {
                    let plat = a.tag.split('|').nth(1).unwrap_or("?");
                    self.dh
                        .lock()
                        .unwrap()
                        .enqueue(plat, &a.text, &a.tag, a.extra);
                }
            }
            if voice_enabled && (output == "bridge" || output == "both") && self.worker.is_some() {
                if let Some(w) = &self.worker {
                    w.submit(&a.text, &a.tag, &a.priority);
                }
            }
        }
    }

    pub(crate) fn dispatch(&self, platform: Platform, event: &Event) {
        let scope = if platform == Platform::Douyin {
            self.douyin_scope.lock().unwrap().clone()
        } else {
            None
        };
        self.publish_event(platform, event, scope.as_ref());
        let (actions, settlements) = {
            let mut p = self.policy.lock().unwrap();
            let actions = p.handle(platform, event, now_secs());
            let settlements = p.take_settlements();
            (actions, settlements)
        };
        for gift in &settlements {
            self.publish_settled(gift, scope.as_ref());
        }
        self.exec(actions);
    }

    pub(crate) fn set_douyin_scope(&self, next: Option<DouyinScope>) {
        let mut scope = self.douyin_scope.lock().unwrap();
        if *scope != next {
            self.policy.lock().unwrap().clear_douyin_combos();
            self.dh
                .lock()
                .unwrap()
                .clear_platform(Platform::Douyin.as_str());
            *scope = next;
        }
    }

    fn dh_say(&self, text: &str, priority: &str, extra: &Value, dh_url: &str) {
        let mut map = Map::new();
        map.insert("text".into(), json!(text));
        map.insert("priority".into(), json!(priority));
        if let Value::Object(e) = extra {
            for (k, v) in e {
                if k != "gift_group" {
                    map.insert(k.clone(), v.clone());
                }
            }
        }
        self.post_dh(&Value::Object(map), dh_url);
    }

    fn post_dh(&self, body: &Value, dh_url: &str) {
        let base = dh_url.trim_end_matches('/');
        match self
            .client
            .post(format!("{base}/api/danmaku"))
            .json(body)
            .timeout(Duration::from_secs(3))
            .send()
        {
            Ok(resp) => {
                let reply = resp.json::<Value>().unwrap_or(Value::Null);
                let reason = reply["reason"].as_str();
                if reply["queued"].as_bool() == Some(true) || reason == Some("duplicate") {
                    self.dh_idle.store(false, Ordering::SeqCst);
                } else if !self.dh_idle.swap(true, Ordering::SeqCst) {
                    let notice = if reason == Some("scope_mismatch") {
                        "[DH] 抖音房间或连接代次已变，请重新开启弹幕接收"
                    } else {
                        "[DH] 数字人未连线/未入队, 弹幕暂不转发"
                    };
                    plain(notice, YELLOW, "\n");
                }
            }
            Err(_) => {
                if !self.dh_idle.swap(true, Ordering::SeqCst) {
                    plain("[DH] 转发失败, 数字人桥没起? 弹幕暂不转发", YELLOW, "\n");
                }
            }
        }
    }

    pub(crate) fn tick(&self) {
        let now = now_secs();
        let scope = self.douyin_scope.lock().unwrap().clone();
        let (actions, settlements) = {
            let mut p = self.policy.lock().unwrap();
            let actions = p.flush_douyin(now);
            let settlements = p.take_settlements();
            (actions, settlements)
        };
        for gift in &settlements {
            self.publish_settled(gift, scope.as_ref());
        }
        if !actions.is_empty() {
            self.exec(actions);
        }
        let next = {
            let mut d = self.dh.lock().unwrap();
            d.next_ready(now)
        };
        if let Some(a) = next {
            let dh_url = self.cfg.lock().unwrap().tts.dh_url.clone();
            self.dh_say(&a.text, &a.priority, &a.extra, &dh_url);
        }
        if self.worker.is_some() {
            let due = {
                let mut t = self.last_name_fetch.lock().unwrap();
                if now - *t >= 5.0 {
                    *t = now;
                    true
                } else {
                    false
                }
            };
            if due {
                let room = self
                    .douyin_room
                    .read()
                    .map(|g| g.clone())
                    .unwrap_or_default();
                let (ws_base, poll_douyin) = {
                    let cfg = self.cfg.lock().unwrap();
                    (
                        cfg.douyin.ws_base.clone(),
                        crate::platforms::douyin_poll_enabled(&cfg, &room),
                    )
                };
                if poll_douyin {
                    if let Some((name, live)) = fetch_douyin_room_info(&ws_base, room.trim()) {
                        if let Ok(mut n) = self.douyin_live_name.write() {
                            *n = name.clone();
                        }
                        // Debounce: require two consecutive identical reads before
                        // announcing, so a transient probe result doesn't flip state.
                        let (streak, announced_before) = {
                            let mut poll = self.live_poll.lock().unwrap();
                            let mut streak = self.live_streak.lock().unwrap();
                            if *poll == Some(live) {
                                *streak += 1;
                            } else {
                                *poll = Some(live);
                                *streak = 1;
                            }
                            (*streak, *self.douyin_live.lock().unwrap())
                        };
                        let announce = streak >= 2
                            && announced_before != Some(live)
                            && (live || announced_before.is_some());
                        if announce {
                            *self.douyin_live.lock().unwrap() = Some(live);
                            let label = if live {
                                "直播间已开播"
                            } else {
                                "直播间已下播"
                            };
                            let body = if name.is_empty() {
                                label.to_string()
                            } else {
                                format!("{label} · {name}")
                            };
                            danmaku_core::log::platform_log(
                                "抖音", &body, live, !live, false, false,
                            );
                            if let Some(hub) = &self.events {
                                let wire = WireEvent {
                                    v: 1,
                                    id: new_event_id("LiveStatus"),
                                    ts: now,
                                    platform: Platform::Douyin.as_str().to_string(),
                                    kind: "LiveStatus".to_string(),
                                    room: self.room_for(Platform::Douyin, scope.as_ref()),
                                    actor: None,
                                    data: json!({ "live": live, "name": name }),
                                    settled: None,
                                    body: Some(body),
                                };
                                if let Ok(line) = serde_json::to_string(&wire) {
                                    hub.publish(&line);
                                }
                            }
                        }
                    }
                }
            }
        }
        if let Some(w) = &self.worker {
            let name = self
                .douyin_live_name
                .read()
                .map(|g| g.clone())
                .unwrap_or_default();
            let mut last = self.last_room_name.lock().unwrap();
            if *last != name {
                *last = name.clone();
                w.set_room_name(name);
            }
        }
    }

    /// Mutate config, persist it, and hot-apply (used by the console commands).
    pub(crate) fn update(&self, base: &Path, f: impl FnOnce(&mut Config)) {
        let mut cfg = self.cfg.lock().unwrap().clone();
        f(&mut cfg);
        persist(base, &cfg);
        self.apply_config(cfg);
    }

    pub(crate) fn apply_config(&self, cfg: Config) {
        let (dy_room_changed, bili_room_changed, structural_changed, douyin_disabled) = {
            let old = self.cfg.lock().unwrap();
            (
                crate::platforms::douyin_room_changed(&old, &cfg),
                crate::platforms::bilibili_room_changed(&old, &cfg),
                crate::platforms::structural_changed(&old, &cfg),
                old.douyin.enabled && !cfg.douyin.enabled,
            )
        };
        let voice_off = {
            let old = self.cfg.lock().unwrap();
            old.tts.voice_enabled && !cfg.tts.voice_enabled
        };
        if voice_off {
            if let Some(w) = &self.worker {
                w.clear_queues();
            }
        }
        if dy_room_changed {
            if let Ok(mut r) = self.douyin_room.write() {
                *r = cfg.douyin.room_id.clone();
            }
            self.douyin_reconnect.store(true, Ordering::SeqCst);
            if let Some(w) = &self.worker {
                w.set_room_id(cfg.douyin.room_id.clone());
                w.set_room_name("");
            }
            if let Ok(mut n) = self.douyin_live_name.write() {
                n.clear();
            }
            *self.last_room_name.lock().unwrap() = String::new();
            *self.last_name_fetch.lock().unwrap() = 0.0;
            *self.douyin_live.lock().unwrap() = None;
            *self.live_poll.lock().unwrap() = None;
            *self.live_streak.lock().unwrap() = 0;
            self.policy.lock().unwrap().clear_douyin();
            self.dh.lock().unwrap().clear_platform("抖音");
            plain(
                &format!(
                    "[config] 抖音直播间切换为 {}，正在热重连…",
                    cfg.douyin.room_id
                ),
                "",
                "\n",
            );
        }
        if douyin_disabled {
            if let Ok(mut r) = self.douyin_room.write() {
                r.clear();
            }
            if let Some(w) = &self.worker {
                w.set_room_id(crate::platforms::sapi_room_id(&cfg));
                w.set_room_name("");
            }
            if let Ok(mut n) = self.douyin_live_name.write() {
                n.clear();
            }
            *self.last_room_name.lock().unwrap() = String::new();
            *self.last_name_fetch.lock().unwrap() = 0.0;
            *self.douyin_live.lock().unwrap() = None;
            *self.live_poll.lock().unwrap() = None;
            *self.live_streak.lock().unwrap() = 0;
            plain("[config] 抖音已禁用，不再轮询房间信息", "", "\n");
        }
        if bili_room_changed {
            if let Ok(mut r) = self.bilibili_room.write() {
                *r = cfg.bilibili.room_id.clone();
            }
            self.bilibili_reconnect.store(true, Ordering::SeqCst);
            self.dh.lock().unwrap().clear_platform("bilibili");
            plain(
                &format!(
                    "[config] B站直播间切换为 {}，正在热重连…",
                    cfg.bilibili.room_id
                ),
                "",
                "\n",
            );
        }
        if structural_changed {
            plain(
                "[config] 平台启用/端口等结构配置变化，重启朗读器后生效",
                YELLOW,
                "\n",
            );
        }
        {
            let mut p = self.policy.lock().unwrap();
            p.update_read(cfg.read.clone());
        }
        {
            let mut d = self.dh.lock().unwrap();
            d.set_interval((cfg.tts.dh_min_interval_ms as f64 / 1000.0).max(0.0));
        }
        if let Some(w) = &self.worker {
            w.set_volume(cfg.tts.volume);
            w.set_gap(cfg.tts.gap_seconds);
            w.set_latest_only(cfg.tts.latest_only);
        }
        *self.cfg.lock().unwrap() = cfg;
    }
}

/// Human-readable `(kind, body)` for one normalized event, for console/log lines.
fn describe_event(ev: &Event) -> (String, String) {
    match ev {
        Event::Chat { nick, content, .. } => ("Chat".to_string(), format!("{nick}: {content}")),
        Event::Gift {
            nick,
            item,
            num,
            diamond,
            price_yuan,
            ..
        } => {
            let value = if let Some(p) = price_yuan {
                format!(", ¥{p:.1}")
            } else if let Some(d) = diamond {
                format!(", {d} 钻")
            } else {
                String::new()
            };
            (
                "Gift".to_string(),
                format!("{nick} 送出 {item} x{num}{value}"),
            )
        }
        Event::EnterRoom { nick, .. } => ("EnterRoom".to_string(), format!("{nick} 进入直播间")),
        Event::Follow { nick, .. } => ("Follow".to_string(), format!("{nick} 关注")),
        Event::Like { nick, count, .. } => ("Like".to_string(), format!("{nick} 点赞 x{count}")),
        Event::Subscribe {
            nick, item, num, ..
        } => (
            "Subscribe".to_string(),
            format!("{nick} 开通 {item} x{num}"),
        ),
        Event::SuperChat {
            nick,
            content,
            price,
            ..
        } => (
            "SuperChat".to_string(),
            format!("{nick} [¥{price:.1}] {content}"),
        ),
        Event::EndLive => ("EndLive".to_string(), "主播下播".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::managed::should_stop_managed;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
        hay.windows(needle.len()).position(|w| w == needle)
    }

    /// Accept `n` requests, returning each JSON body.
    fn mock_dh(n: usize) -> (String, std::thread::JoinHandle<Vec<Value>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            let mut bodies = Vec::new();
            for _ in 0..n {
                let (mut s, _) = listener.accept().unwrap();
                let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
                let mut buf = Vec::new();
                let mut chunks = [0u8; 4096];
                let mut header_end = None;
                let mut body_len = 0usize;
                loop {
                    match s.read(&mut chunks) {
                        Ok(0) => break,
                        Ok(k) => {
                            buf.extend_from_slice(&chunks[..k]);
                            if header_end.is_none() {
                                if let Some(p) = find(&buf, b"\r\n\r\n") {
                                    header_end = Some(p + 4);
                                    let head = String::from_utf8_lossy(&buf[..p]);
                                    for line in head.lines() {
                                        if let Some(v) = line
                                            .to_ascii_lowercase()
                                            .strip_prefix("content-length:")
                                        {
                                            body_len = v.trim().parse().unwrap_or(0);
                                            break;
                                        }
                                    }
                                }
                            }
                            if let Some(he) = header_end {
                                if buf.len() >= he + body_len {
                                    break;
                                }
                            }
                        }
                        Err(_) => break,
                    }
                }
                let he = header_end.unwrap_or(buf.len());
                let end = (he + body_len).min(buf.len());
                let v: Value = serde_json::from_slice(&buf[he..end]).unwrap_or(Value::Null);
                bodies.push(v);
                let resp = b"{\"queued\":true,\"depth\":1}";
                let _ = s.write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        resp.len()
                    )
                    .as_bytes(),
                );
                let _ = s.write_all(resp);
            }
            bodies
        });
        (format!("http://127.0.0.1:{port}"), handle)
    }

    fn cfg_dh(url: &str, interval_ms: i64, comments: bool) -> Config {
        let mut c = Config::default();
        c.tts.output = "dh".into();
        c.tts.dh_url = url.into();
        c.tts.dh_min_interval_ms = interval_ms;
        c.read.comments = comments;
        c
    }

    fn shared(cfg: Config) -> Arc<Shared> {
        Arc::new(Shared::new(
            cfg,
            None,
            Arc::new(AtomicBool::new(false)),
            false,
            Arc::new(RwLock::new(String::new())),
            Arc::new(AtomicBool::new(false)),
            Arc::new(RwLock::new(String::new())),
            Arc::new(AtomicBool::new(false)),
            Arc::new(RwLock::new(String::new())),
            None,
        ))
    }

    #[test]
    fn managed_watchdog_thresholds() {
        assert!(!should_stop_managed(false, 9999.0, 9999.0));
        assert!(!should_stop_managed(true, 5.0, 100.0)); // heartbeat fresh
        assert!(!should_stop_managed(true, 99.0, 10.0)); // still in startup grace
        assert!(should_stop_managed(true, 20.0, 31.0)); // stale after grace
    }

    #[test]
    fn chat_body_has_text_priority_nick_platform() {
        let (url, srv) = mock_dh(1);
        let s = shared(cfg_dh(&url, 0, true));
        s.dispatch(
            Platform::Douyin,
            &Event::Chat {
                nick: "阿糖不甜".into(),
                uid: None,
                content: "你好".into(),
            },
        );
        let bodies = srv.join().unwrap();
        let b = &bodies[0];
        assert_eq!(b["text"], "你好");
        assert_eq!(b["priority"], "high");
        assert_eq!(b["nick"], "阿糖");
        assert_eq!(b["platform"], "抖音");
        assert_eq!(b["content"], "你好");
        assert!(b.get("answer_only").is_none());
    }

    #[test]
    fn comments_off_sets_answer_only() {
        let (url, srv) = mock_dh(1);
        let s = shared(cfg_dh(&url, 0, false));
        s.dispatch(
            Platform::Douyin,
            &Event::Chat {
                nick: "A".into(),
                uid: None,
                content: "hi".into(),
            },
        );
        let bodies = srv.join().unwrap();
        assert_eq!(bodies[0]["answer_only"], true);
    }

    #[test]
    fn gift_body_has_structured_fields() {
        let (url, srv) = mock_dh(1);
        let s = shared(cfg_dh(&url, 0, true));
        s.dispatch(
            Platform::Douyin,
            &Event::Gift {
                nick: "A".into(),
                uid: None,
                item: "小心心".into(),
                num: 1,
                diamond: Some(5),
                price_yuan: None,
                group_id: Some("g1".into()),
                repeat_end: Some(1),
                content: None,
            },
        );
        let bodies = srv.join().unwrap();
        let b = &bodies[0];
        assert_eq!(b["kind"], "gift");
        assert_eq!(b["gift_item"], "小心心");
        assert_eq!(b["gift_num"], 1);
        assert_eq!(b["gift_value"], 5);
        assert_eq!(b["say_nick"], "A");
    }

    #[test]
    fn dh_throttle_sends_one_then_waits() {
        let (url, srv) = mock_dh(2);
        let s = shared(cfg_dh(&url, 1000, true));
        s.dispatch(
            Platform::Douyin,
            &Event::Chat {
                nick: "A".into(),
                uid: None,
                content: "one".into(),
            },
        );
        s.tick(); // first is immediate (last = -inf)
        s.dispatch(
            Platform::Douyin,
            &Event::Chat {
                nick: "B".into(),
                uid: None,
                content: "two".into(),
            },
        );
        s.tick(); // too soon -> nothing
        std::thread::sleep(Duration::from_millis(1100));
        s.tick(); // second allowed
        let bodies = srv.join().unwrap();
        assert_eq!(bodies.len(), 2);
        assert_eq!(bodies[0]["text"], "one");
        assert_eq!(bodies[1]["text"], "two");
        assert_eq!(bodies[1]["priority"], "normal");
    }
}

#[cfg(test)]
mod wire_tests {
    use super::*;

    fn gift(group: Option<&str>) -> SettledGift {
        SettledGift {
            platform: Platform::Douyin,
            nick: "A".into(),
            uid: Some("u1".into()),
            item: "火箭".into(),
            num: 3,
            value: 100,
            group: group.map(str::to_owned),
        }
    }

    #[test]
    fn event_ids_are_unique_for_raw_events() {
        assert_ne!(new_event_id("Chat"), new_event_id("Chat"));
        assert!(new_event_id("Chat").starts_with("chat-"));
    }

    #[test]
    fn settled_gift_id_is_stable_per_room_and_group() {
        let room = RoomRef {
            id: "room1".into(),
            generation: Some(2),
        };
        let a = settled_gift_id(Platform::Douyin, Some(&room), &gift(Some("g1")));
        let b = settled_gift_id(Platform::Douyin, Some(&room), &gift(Some("g1")));
        assert_eq!(a, b);
        let other_room = RoomRef {
            id: "room1".into(),
            generation: Some(3),
        };
        assert_ne!(
            a,
            settled_gift_id(Platform::Douyin, Some(&other_room), &gift(Some("g1")))
        );
        assert!(!settled_gift_id(Platform::Douyin, Some(&room), &gift(None)).is_empty());
    }

    #[test]
    fn event_stream_has_raw_and_settled_gift() {
        use crate::event_hub::EventHub;
        use std::io::{BufRead, BufReader};
        use std::net::TcpStream;

        let hub = EventHub::start(0).unwrap();
        let port = hub.port();
        let stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        std::thread::sleep(Duration::from_millis(50));

        let mut cfg = Config::default();
        cfg.tts.output = "bridge".into();
        cfg.tts.voice_enabled = false;
        let s = Arc::new(Shared::new(
            cfg,
            None,
            Arc::new(AtomicBool::new(false)),
            false,
            Arc::new(RwLock::new(String::new())),
            Arc::new(AtomicBool::new(false)),
            Arc::new(RwLock::new(String::new())),
            Arc::new(AtomicBool::new(false)),
            Arc::new(RwLock::new(String::new())),
            Some(hub),
        ));
        s.set_douyin_scope(Some(DouyinScope {
            room: "room1".into(),
            generation: 7,
        }));
        s.dispatch(
            Platform::Douyin,
            &Event::Gift {
                nick: "A".into(),
                uid: Some("u1".into()),
                item: "火箭".into(),
                num: 2,
                diamond: Some(100),
                price_yuan: None,
                group_id: Some("g1".into()),
                repeat_end: Some(1),
                content: None,
            },
        );

        let mut reader = BufReader::new(stream);
        let mut read = || {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            serde_json::from_str::<Value>(&line).unwrap()
        };
        let raw = read();
        let settled = read();
        assert_eq!(raw["kind"], "Gift");
        assert_eq!(raw["settled"], false);
        assert_eq!(raw["room"]["generation"], 7);
        assert_eq!(settled["settled"], true);
        assert_eq!(settled["data"]["count"], 2);
        assert_eq!(settled["data"]["group"], "g1");
        assert_eq!(settled["room"]["generation"], 7);
    }
}
