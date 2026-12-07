//! Boot: CLI, single instance, config, worker, event hub, connectors, watchdogs.

use crate::event_hub::EventHub;
use clap::Parser;
use danmaku_core::config::{Config, ConfigWatcher};
use danmaku_core::log::{plain, set_logfile, YELLOW};
use danmaku_tts::Worker;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use crate::console::console_loop;
use crate::managed::{heartbeat_age_secs, should_stop_managed};
use crate::shared::{persist, Shared};
#[derive(Parser, Debug)]
#[command(name = "danmaku", version, about = "弹幕采集器 (Rust)")]
struct Args {
    #[arg(long = "no-tray")]
    no_tray: bool,
    /// Tray-managed mode: exit when the tray heartbeat goes stale.
    #[arg(long)]
    managed: bool,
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

pub fn run() {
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
        let parts = crate::platforms::enabled_summaries(&cfg);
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
    let events = if cfg.ui.event_enabled && args.test.is_none() {
        let base_port = cfg.ui.event_port;
        let attempts = if base_port == 0 { 1 } else { 11 };
        let mut hub = None;
        for off in 0..attempts {
            let port = base_port.saturating_add(off);
            if let Some(h) = EventHub::start(port) {
                hub = Some(h);
                break;
            }
        }
        match hub {
            Some(h) => {
                let actual = h.port();
                plain(&format!("事件流 127.0.0.1:{actual}"), "", "\n");
                if actual != base_port {
                    plain(
                        &format!("[warn] 端口 {base_port} 被占用，事件流已顺延到 {actual}"),
                        YELLOW,
                        "\n",
                    );
                }
                let logs = base.join("logs");
                let _ = std::fs::create_dir_all(&logs);
                let _ = std::fs::write(logs.join(".event_port"), actual.to_string());
                Some(h)
            }
            None => {
                plain(
                    &format!("[warn] 事件流端口 {base_port} 起连续 11 个端口均绑定失败"),
                    YELLOW,
                    "\n",
                );
                None
            }
        }
    } else {
        None
    };
    let stop = Arc::new(AtomicBool::new(false));
    {
        let stop = stop.clone();
        let _ = ctrlc::set_handler(move || {
            stop.store(true, Ordering::SeqCst);
        });
    }
    let sapi_ps1 = base.join("sapi_tts.ps1");
    let log_dir = base.join("logs");
    // SAPI file naming context: Douyin room, else Kuaishou user id, else empty.
    let initial_room = if !cfg.douyin.room_id.trim().is_empty() {
        cfg.douyin.room_id.clone()
    } else if cfg.kuaishou.enabled {
        cfg.kuaishou.user_id.clone()
    } else {
        String::new()
    };

    if let Some(text) = &args.test {
        let w = Arc::new(Worker::new(&cfg.tts, sapi_ps1, log_dir));
        w.set_room_id(initial_room.clone());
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
        w.set_room_id(initial_room.clone());
        let _ = w.spawn();
        Some(w)
    };
    let douyin_room = Arc::new(RwLock::new(cfg.douyin.room_id.clone()));
    let douyin_reconnect = Arc::new(AtomicBool::new(false));
    let douyin_live_name = Arc::new(RwLock::new(String::new()));
    let bilibili_room = Arc::new(RwLock::new(cfg.bilibili.room_id.clone()));
    let bilibili_reconnect = Arc::new(AtomicBool::new(false));
    let shared = Arc::new(Shared::new(
        cfg.clone(),
        worker,
        stop.clone(),
        args.print_only,
        douyin_room.clone(),
        douyin_reconnect.clone(),
        bilibili_room.clone(),
        bilibili_reconnect.clone(),
        douyin_live_name.clone(),
        events.clone(),
    ));

    let ctx = crate::platforms::SpawnCtx {
        cfg: &cfg,
        shared: &shared,
        stop: &stop,
        base: &base,
        douyin_room: &douyin_room,
        douyin_reconnect: &douyin_reconnect,
        douyin_live_name: &douyin_live_name,
        bilibili_room: &bilibili_room,
        bilibili_reconnect: &bilibili_reconnect,
    };
    let (started, handles) = crate::platforms::spawn_enabled(&ctx);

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
    let hb_path = base.join("logs").join(".tray-heartbeat");
    let started = Instant::now();
    let mut last_hb_check = Instant::now();
    while !stop.load(Ordering::SeqCst) {
        shared.tick();
        if quit.exists() {
            let _ = std::fs::remove_file(&quit);
            break;
        }
        if args.managed && last_hb_check.elapsed() >= Duration::from_secs(3) {
            last_hb_check = Instant::now();
            let age = heartbeat_age_secs(&hb_path);
            if should_stop_managed(true, age, started.elapsed().as_secs_f64())
                && !crate::managed::tray_alive()
            {
                plain(
                    "[managed] 托盘已退出（心跳过期且互斥量不存在），停止采集与朗读",
                    YELLOW,
                    "\n",
                );
                break;
            }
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
    if let Some(h) = &shared.events {
        h.shutdown();
    }
}
