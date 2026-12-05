//! Rust front door: load config, spawn the TTS worker and enabled platform
//! connectors, route their events through the policy, and forward to the
//! digital-human bridge and/or local TTS. Mirrors reader.py main/wiring.

use clap::Parser;
use danmaku_bilibili::BilibiliClient;
use danmaku_core::config::{Config, ConfigWatcher};
use danmaku_core::event::Event;
use danmaku_core::log::{plain, set_logfile, YELLOW};
use danmaku_core::platform::Platform;
use danmaku_douyin::DouyinClient;
use danmaku_reader::{Action, DhThrottle, Policy};
use danmaku_tts::Worker;
use danmaku_wechat::WechatClient;
use danmaku_youtube::YouTubeClient;
use reqwest::blocking::Client;
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Parser, Debug)]
#[command(name = "danmaku", version, about = "弹幕采集器 (Rust)")]
struct Args {
    #[arg(long = "no-tray")]
    no_tray: bool,
    #[arg(long = "print-only")]
    print_only: bool,
    #[arg(long = "test")]
    test: Option<String>,
    #[arg(long)]
    debug: bool,
    #[arg(long)]
    douyin: Option<String>,
    #[arg(long)]
    bili: Option<String>,
    #[arg(long)]
    yt: Option<String>,
}

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn persist(base: &Path, cfg: &Config) {
    if let Ok(s) = serde_json::to_string_pretty(cfg) {
        let _ = std::fs::write(base.join("config.json"), s);
    }
}

struct Shared {
    policy: Mutex<Policy>,
    dh: Mutex<DhThrottle>,
    worker: Option<Arc<Worker>>,
    cfg: Mutex<Config>,
    stop: Arc<AtomicBool>,
    client: Client,
    dh_idle: AtomicBool,
    print_only: bool,
}

impl Shared {
    fn new(
        cfg: Config,
        worker: Option<Arc<Worker>>,
        stop: Arc<AtomicBool>,
        print_only: bool,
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
            dh: Mutex::new(dh),
            worker,
            cfg: Mutex::new(cfg),
            stop,
            client,
            dh_idle: AtomicBool::new(false),
            print_only,
        }
    }

    fn exec(&self, actions: Vec<Action>) {
        if self.print_only {
            return;
        }
        let (output, dh_url, interval) = {
            let c = self.cfg.lock().unwrap();
            (
                c.tts.output.to_lowercase(),
                c.tts.dh_url.clone(),
                c.tts.dh_min_interval_ms as f64 / 1000.0,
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
            if (output == "bridge" || output == "both") && self.worker.is_some() {
                if let Some(w) = &self.worker {
                    w.submit(&a.text, &a.tag, &a.priority);
                }
            }
        }
    }

    fn dispatch(&self, platform: Platform, event: &Event) {
        let (kind, body) = describe_event(event);
        danmaku_core::log::event_line(platform.as_str(), "", &kind, &body);
        let actions = {
            let mut p = self.policy.lock().unwrap();
            p.handle(platform, event, now_secs())
        };
        self.exec(actions);
    }

    fn dh_say(&self, text: &str, priority: &str, extra: &Value, dh_url: &str) {
        let base = dh_url.trim_end_matches('/');
        let mut map = Map::new();
        map.insert("text".into(), json!(text));
        map.insert("priority".into(), json!(priority));
        if let Value::Object(e) = extra {
            for (k, v) in e {
                map.insert(k.clone(), v.clone());
            }
        }
        let body = Value::Object(map);
        match self
            .client
            .post(format!("{base}/api/danmaku"))
            .json(&body)
            .timeout(Duration::from_secs(3))
            .send()
        {
            Ok(resp) => {
                let queued = resp
                    .json::<Value>()
                    .ok()
                    .and_then(|j| j.get("queued").and_then(|b| b.as_bool()))
                    .unwrap_or(false);
                if queued {
                    self.dh_idle.store(false, Ordering::SeqCst);
                } else if !self.dh_idle.swap(true, Ordering::SeqCst) {
                    plain("[DH] 数字人未连线/未入队, 弹幕暂不转发", YELLOW, "\n");
                }
            }
            Err(_) => {
                if !self.dh_idle.swap(true, Ordering::SeqCst) {
                    plain("[DH] 转发失败, 数字人桥没起? 弹幕暂不转发", YELLOW, "\n");
                }
            }
        }
    }

    fn tick(&self) {
        let now = now_secs();
        let actions = {
            let mut p = self.policy.lock().unwrap();
            p.flush_douyin(now)
        };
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
    }

    /// Mutate config, persist it, and hot-apply (used by the console commands).
    fn update(&self, base: &Path, f: impl FnOnce(&mut Config)) {
        let mut cfg = self.cfg.lock().unwrap().clone();
        f(&mut cfg);
        persist(base, &cfg);
        self.apply_config(cfg);
    }

    fn apply_config(&self, cfg: Config) {
        let conn_changed = {
            let old = self.cfg.lock().unwrap();
            old.douyin.enabled != cfg.douyin.enabled
                || old.douyin.room_id != cfg.douyin.room_id
                || old.douyin.ws_base != cfg.douyin.ws_base
                || old.bilibili.enabled != cfg.bilibili.enabled
                || old.bilibili.room_id != cfg.bilibili.room_id
                || old.wechat.enabled != cfg.wechat.enabled
                || old.wechat.cdp_port != cfg.wechat.cdp_port
                || old.youtube.enabled != cfg.youtube.enabled
                || old.youtube.video_id != cfg.youtube.video_id
                || old.youtube.channel != cfg.youtube.channel
        };
        if conn_changed {
            plain(
                "[config] 平台连接配置已变化，重启朗读器后生效",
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
        Event::Chat { nick, content } => ("Chat".to_string(), format!("{nick}: {content}")),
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
        Event::EnterRoom { nick } => ("EnterRoom".to_string(), format!("{nick} 进入直播间")),
        Event::Follow { nick } => ("Follow".to_string(), format!("{nick} 关注")),
        Event::Like { nick, count } => ("Like".to_string(), format!("{nick} 点赞 x{count}")),
        Event::Subscribe { nick, item, num } => (
            "Subscribe".to_string(),
            format!("{nick} 开通 {item} x{num}"),
        ),
        Event::SuperChat {
            nick,
            content,
            price,
        } => (
            "SuperChat".to_string(),
            format!("{nick} [¥{price:.1}] {content}"),
        ),
        Event::EndLive => ("EndLive".to_string(), "主播下播".to_string()),
    }
}

fn console_loop(shared: Arc<Shared>, base: PathBuf) {
    use std::io::BufRead;
    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        let line = match line {
            Ok(l) => l,
            Err(_) => break,
        };
        let parts: Vec<String> = line.split_whitespace().map(|s| s.to_string()).collect();
        if parts.is_empty() {
            continue;
        }
        let on = |v: &str| matches!(v, "on" | "1" | "true" | "开");
        match parts[0].as_str() {
            "help" | "?" => println!(
                "指令: vol <0-100> | gap <秒> | latest on|off | read <comments|gifts|joins|follows|likes|guards|superchats> on|off | quit"
            ),
            "vol" | "volume" => {
                if let Some(v) = parts.get(1).and_then(|x| x.parse::<f64>().ok()) {
                    let v = (v / 100.0).clamp(0.0, 1.0);
                    shared.update(&base, |c| c.tts.volume = v);
                    println!("音量 {:.0}%", v * 100.0);
                }
            }
            "gap" => {
                if let Some(v) = parts.get(1).and_then(|x| x.parse::<f64>().ok()) {
                    let v = v.clamp(0.0, 120.0);
                    shared.update(&base, |c| c.tts.gap_seconds = v);
                    println!("朗读间隔 {v}s");
                }
            }
            "latest" => {
                if let Some(v) = parts.get(1) {
                    let v = on(v);
                    shared.update(&base, |c| c.tts.latest_only = v);
                    println!("只读最新弹幕 = {v}");
                }
            }
            "read" => {
                if let (Some(flag), Some(v)) = (parts.get(1), parts.get(2)) {
                    let v = on(v);
                    shared.update(&base, |c| match flag.as_str() {
                        "comments" => c.read.comments = v,
                        "gifts" => c.read.gifts = v,
                        "joins" => c.read.joins = v,
                        "follows" => c.read.follows = v,
                        "likes" => c.read.likes = v,
                        "guards" => c.read.guards = v,
                        "superchats" => c.read.superchats = v,
                        _ => {}
                    });
                    println!("read.{flag} = {v}");
                }
            }
            "quit" | "q" | "exit" => {
                shared.stop.store(true, Ordering::SeqCst);
                break;
            }
            _ => {}
        }
    }
}

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn CreateMutexW(attrs: *mut core::ffi::c_void, initial_owner: i32, name: *const u16) -> isize;
    fn GetLastError() -> u32;
    fn CloseHandle(handle: isize) -> i32;
}

#[cfg(windows)]
struct SingleInstance {
    handle: isize,
}

#[cfg(windows)]
impl SingleInstance {
    /// Acquire a per-session named mutex; `None` means another instance owns it.
    fn acquire(name: &str) -> Option<Self> {
        use std::os::windows::ffi::OsStrExt;
        let wide: Vec<u16> = std::ffi::OsStr::new(name)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let handle = unsafe { CreateMutexW(std::ptr::null_mut(), 0, wide.as_ptr()) };
        if handle == 0 {
            return Some(SingleInstance { handle: 0 }); // creation failed; don't block
        }
        if unsafe { GetLastError() } == 183 {
            // ERROR_ALREADY_EXISTS
            unsafe { CloseHandle(handle) };
            return None;
        }
        Some(SingleInstance { handle })
    }
}

#[cfg(windows)]
impl Drop for SingleInstance {
    fn drop(&mut self) {
        if self.handle != 0 {
            unsafe { CloseHandle(self.handle) };
        }
    }
}

#[cfg(not(windows))]
struct SingleInstance;

#[cfg(not(windows))]
impl SingleInstance {
    fn acquire(_name: &str) -> Option<Self> {
        Some(SingleInstance)
    }
}

fn main() {
    let args = Args::parse();
    let _ = args.no_tray; // tray stays a PowerShell shell (ADR-002)

    // One daemon per session (--test is a one-shot, allowed alongside a running daemon).
    let _instance = if args.test.is_none() {
        match SingleInstance::acquire("Local\\danmaku_single_instance") {
            Some(g) => Some(g),
            None => {
                eprintln!("另一个 danmaku 实例已在运行，退出。");
                return;
            }
        }
    } else {
        None
    };
    let base = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let config_path = base.join("config.json");
    let mut cfg = match Config::try_load(&config_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("[warn] config.json 解析失败({e})，使用默认配置");
            Config::default()
        }
    };

    let mut overrides = false;
    if let Some(r) = &args.douyin {
        cfg.douyin.room_id = r.clone();
        overrides = true;
    }
    if let Some(r) = &args.bili {
        cfg.bilibili.room_id = r.clone();
        overrides = true;
    }
    if let Some(u) = &args.yt {
        cfg.youtube.video_id = u.clone();
        overrides = true;
    }
    if args.debug {
        cfg.debug = true;
        cfg.douyin.debug = true;
        cfg.bilibili.debug = true;
        cfg.wechat.debug = true;
        cfg.youtube.debug = true;
        overrides = true;
    }
    if overrides {
        persist(&base, &cfg);
    }

    let _ = set_logfile(base.join("logs").join("reader.log"));
    {
        let mut parts: Vec<String> = Vec::new();
        if cfg.douyin.enabled && !cfg.douyin.room_id.trim().is_empty() {
            parts.push(format!("抖音:{}", cfg.douyin.room_id.trim()));
        }
        if cfg.bilibili.enabled && !cfg.bilibili.room_id.trim().is_empty() {
            parts.push(format!("bilibili:{}", cfg.bilibili.room_id.trim()));
        }
        if cfg.wechat.enabled {
            parts.push(format!("视频号:cdp:{}", cfg.wechat.cdp_port));
        }
        if cfg.youtube.enabled {
            let t = if !cfg.youtube.video_id.trim().is_empty() {
                cfg.youtube.video_id.trim()
            } else {
                cfg.youtube.channel.trim()
            };
            if !t.is_empty() {
                parts.push(format!("YouTube:{t}"));
            }
        }
        let list = if parts.is_empty() {
            "(无)".to_string()
        } else {
            parts.join(" · ")
        };
        plain(&format!("平台: {list}"), "", "\n");
        plain(
            &format!(
                "输出: {} · 语音引擎: {} · 音量 {:.0}%",
                cfg.tts.output,
                cfg.tts.provider,
                cfg.tts.volume * 100.0
            ),
            "",
            "\n",
        );
    }
    let stop = Arc::new(AtomicBool::new(false));
    {
        let stop = stop.clone();
        let _ = ctrlc::set_handler(move || {
            stop.store(true, Ordering::SeqCst);
        });
    }
    let sapi_ps1 = base.join("sapi_tts.ps1");
    let log_dir = base.join("logs");

    if let Some(text) = &args.test {
        let w = Arc::new(Worker::new(&cfg.tts, sapi_ps1, log_dir));
        w.submit(text, "test", "high");
        let h = w.spawn();
        std::thread::sleep(Duration::from_secs(3));
        w.shutdown();
        let _ = h.join();
        return;
    }

    let worker = if args.print_only {
        None
    } else {
        let w = Arc::new(Worker::new(&cfg.tts, sapi_ps1, log_dir));
        let _ = w.spawn();
        Some(w)
    };
    let shared = Arc::new(Shared::new(
        cfg.clone(),
        worker,
        stop.clone(),
        args.print_only,
    ));

    let mut started = 0;
    let mut handles: Vec<std::thread::JoinHandle<()>> = Vec::new();
    if cfg.douyin.enabled && !cfg.douyin.room_id.trim().is_empty() {
        let client = DouyinClient::new(
            cfg.douyin.room_id.clone(),
            cfg.douyin.clone(),
            base.clone(),
            stop.clone(),
        );
        let s = shared.clone();
        handles.push(std::thread::spawn(move || {
            client.run(move |ed| s.dispatch(ed.platform, &ed.event));
        }));
        started += 1;
    }
    if cfg.bilibili.enabled && !cfg.bilibili.room_id.trim().is_empty() {
        let client = BilibiliClient::new(
            cfg.bilibili.room_id.clone(),
            cfg.bilibili.clone(),
            stop.clone(),
        );
        let s = shared.clone();
        handles.push(std::thread::spawn(move || {
            client.run(move |ed| s.dispatch(ed.platform, &ed.event));
        }));
        started += 1;
    }
    if cfg.wechat.enabled {
        let client = WechatClient::new(cfg.wechat.clone(), cfg.debug, stop.clone());
        let s = shared.clone();
        handles.push(std::thread::spawn(move || {
            client.run(move |ed| s.dispatch(ed.platform, &ed.event));
        }));
        started += 1;
    }
    if cfg.youtube.enabled {
        let target = if !cfg.youtube.video_id.trim().is_empty() {
            cfg.youtube.video_id.clone()
        } else {
            cfg.youtube.channel.clone()
        };
        if !target.trim().is_empty() {
            let client = YouTubeClient::new(&target, cfg.youtube.clone(), stop.clone());
            let s = shared.clone();
            handles.push(std::thread::spawn(move || {
                client.run(move |ed| s.dispatch(ed.platform, &ed.event));
            }));
            started += 1;
        }
    }

    if started == 0 {
        plain(
            "[error] 没有启用的平台(检查 config.json 的 enabled/room_id)",
            YELLOW,
            "\n",
        );
        return;
    }

    {
        let shared = shared.clone();
        let path = config_path.clone();
        std::thread::spawn(move || {
            let mut watcher = ConfigWatcher::new(path);
            loop {
                if shared.stop.load(Ordering::SeqCst) {
                    break;
                }
                std::thread::sleep(Duration::from_secs(2));
                if let Some(cfg) = watcher.poll() {
                    shared.apply_config(cfg);
                }
            }
        });
    }

    {
        let s = shared.clone();
        let b = base.clone();
        std::thread::spawn(move || console_loop(s, b));
    }

    let quit = base.join("logs").join(".tray-quit");
    let _ = std::fs::remove_file(&quit); // drop a stale sentinel so startup doesn't exit
    while !stop.load(Ordering::SeqCst) {
        shared.tick();
        if quit.exists() {
            let _ = std::fs::remove_file(&quit);
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    stop.store(true, Ordering::SeqCst);
    for h in handles {
        let _ = h.join();
    }
    if let Some(w) = &shared.worker {
        w.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
        ))
    }

    #[test]
    fn chat_body_has_text_priority_nick_platform() {
        let (url, srv) = mock_dh(1);
        let s = shared(cfg_dh(&url, 0, true));
        s.dispatch(
            Platform::Douyin,
            &Event::Chat {
                nick: "阿糖不甜".into(),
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
                content: "one".into(),
            },
        );
        s.tick(); // first is immediate (last = -inf)
        s.dispatch(
            Platform::Douyin,
            &Event::Chat {
                nick: "B".into(),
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
