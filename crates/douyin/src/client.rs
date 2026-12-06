//! Douyin lifecycle, ported from `douyin_client.py:50-199`: ensure the local
//! `douyinLive` service is up, run the WS session, probe `/status`, and restart the
//! service when it goes silent while the room is live.

use crate::{parse_message, parse_status, ws_url, Parsed};
use danmaku_core::config::DouyinCfg;
use danmaku_core::event::EventData;
use danmaku_core::log::platform_log;
use danmaku_core::platform::Platform;
use danmaku_ws::{WsClient, WsError};
use serde_json::Value;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

const RECV_TIMEOUT: Duration = Duration::from_secs(2);
const STATUS_TIMEOUT: Duration = Duration::from_secs(5);
const BACKOFF_MAX: i64 = 30;

pub fn next_backoff(backoff: i64) -> i64 {
    (backoff + 3).min(BACKOFF_MAX)
}

/// Restart the collector when it is live but silent past `stall_sec`.
pub fn should_restart(stall_sec: i64, room_is_live: bool, idle_secs: i64) -> bool {
    stall_sec > 0 && room_is_live && idle_secs > stall_sec
}

pub fn port_up(host: &str, port: u16, timeout: Duration) -> bool {
    match (host, port).to_socket_addrs() {
        Ok(addrs) => addrs
            .into_iter()
            .any(|a| TcpStream::connect_timeout(&a, timeout).is_ok()),
        Err(_) => false,
    }
}

fn parse_http(url: &str) -> Result<(String, u16, String), String> {
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| format!("仅支持 http: {url}"))?;
    let (hostport, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) => (
            h.to_string(),
            p.parse::<u16>().map_err(|_| format!("端口无效: {p}"))?,
        ),
        None => (hostport.to_string(), 80u16),
    };
    Ok((host, port, path.to_string()))
}

/// Minimal plain-HTTP GET returning the JSON body (local collector only).
pub fn http_get_json(url: &str, timeout: Duration) -> Result<Value, String> {
    let (host, port, path) = parse_http(url)?;
    let addrs = (host.as_str(), port)
        .to_socket_addrs()
        .map_err(|e| e.to_string())?;
    let mut last = None;
    let mut stream = None;
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(s) => {
                stream = Some(s);
                break;
            }
            Err(e) => last = Some(e),
        }
    }
    let mut s = stream.ok_or_else(|| {
        last.map(|e| e.to_string())
            .unwrap_or_else(|| "no address".into())
    })?;
    s.set_read_timeout(Some(timeout))
        .map_err(|e| e.to_string())?;
    s.set_write_timeout(Some(timeout))
        .map_err(|e| e.to_string())?;
    let req = format!("GET {path} HTTP/1.0\r\nHost: {host}\r\nConnection: close\r\n\r\n");
    s.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
    let mut resp = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match s.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => resp.extend_from_slice(&buf[..n]),
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                break
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    let split = resp
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "HTTP 响应头不完整".to_string())?;
    serde_json::from_slice(&resp[split + 4..]).map_err(|e| e.to_string())
}

fn room_is_live(http_base: &str, room_id: &str) -> bool {
    let url = format!("{http_base}/api/v1/rooms/{room_id}/status");
    match http_get_json(&url, STATUS_TIMEOUT) {
        Ok(v) => parse_status(&v).0,
        Err(_) => false,
    }
}

fn probe_status(http_base: &str, room_id: &str) {
    let url = format!("{http_base}/api/v1/rooms/{room_id}/status");
    match http_get_json(&url, STATUS_TIMEOUT) {
        Ok(v) => {
            let (live, name) = parse_status(&v);
            if live {
                platform_log(
                    "抖音",
                    &format!("服务在线 · 直播间「{name}」正在直播"),
                    true,
                    false,
                    false,
                    false,
                );
            } else {
                platform_log(
                    "抖音",
                    "服务在线 · 房间当前未开播 (保持等待)",
                    false,
                    true,
                    false,
                    false,
                );
            }
        }
        Err(_) => {
            platform_log(
                "抖音",
                "状态查询失败(服务可能仍在启动)",
                false,
                true,
                false,
                false,
            );
        }
    }
}

#[cfg(windows)]
fn spawn_hidden(
    exe: &Path,
    cwd: &Path,
    log: std::fs::File,
) -> std::io::Result<std::process::Child> {
    use std::os::windows::process::CommandExt;
    std::process::Command::new(exe)
        .current_dir(cwd)
        .stdout(log.try_clone()?)
        .stderr(log)
        .creation_flags(0x08000000) // CREATE_NO_WINDOW
        .spawn()
}

#[cfg(not(windows))]
fn spawn_hidden(
    exe: &Path,
    cwd: &Path,
    log: std::fs::File,
) -> std::io::Result<std::process::Child> {
    std::process::Command::new(exe)
        .current_dir(cwd)
        .stdout(log.try_clone()?)
        .stderr(log)
        .spawn()
}

/// Ensure the local collector is up, spawning `bin/douyinLive.exe` if needed.
/// Returns whether it started a new process.
pub fn ensure_service(root: &Path, http_base: &str, exe_rel: &str) -> Result<bool, String> {
    let (host, port, _) = parse_http(http_base)?;
    if port_up(&host, port, Duration::from_millis(800)) {
        return Ok(false);
    }
    let exe = root.join(exe_rel);
    if !exe.exists() {
        return Err(format!("找不到 {}, 请检查安装", exe.display()));
    }
    let log_dir = root.join("logs");
    std::fs::create_dir_all(&log_dir).map_err(|e| e.to_string())?;
    let log_path = log_dir.join("douyinLive.log");
    if let Ok(m) = std::fs::metadata(&log_path) {
        if m.len() > 20 * 1024 * 1024 {
            let _ = std::fs::rename(&log_path, log_dir.join("douyinLive.log.1"));
        }
    }
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .map_err(|e| e.to_string())?;
    let cwd = exe.parent().unwrap_or(root).to_path_buf();
    spawn_hidden(&exe, &cwd, log).map_err(|e| e.to_string())?;
    for _ in 0..40 {
        if port_up(&host, port, Duration::from_millis(800)) {
            return Ok(true);
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    Err("douyinLive 服务 20s 内未就绪, 请查看 logs/douyinLive.log".into())
}

fn kill_service() {
    #[allow(unused_mut)]
    let mut cmd = std::process::Command::new("taskkill");
    cmd.args(["/F", "/IM", "douyinLive.exe"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let _ = cmd.status();
    std::thread::sleep(Duration::from_millis(1500));
}

enum SessionEnd {
    Stopped,
    Reconnect,
}

pub struct DouyinClient {
    room: Arc<RwLock<String>>,
    live_name: Arc<RwLock<String>>,
    pub cfg: DouyinCfg,
    pub root: PathBuf,
    pub stall_sec: i64,
    stop: Arc<AtomicBool>,
    reconnect: Arc<AtomicBool>,
    spawned: bool,
    generation: u32,
}

impl DouyinClient {
    pub fn new(
        room: Arc<RwLock<String>>,
        cfg: DouyinCfg,
        root: PathBuf,
        stop: Arc<AtomicBool>,
        reconnect: Arc<AtomicBool>,
        live_name: Arc<RwLock<String>>,
    ) -> Self {
        let stall_sec = cfg.stall_restart_sec;
        Self {
            room,
            live_name,
            cfg,
            root,
            stall_sec,
            stop,
            reconnect,
            spawned: false,
            generation: 0,
        }
    }

    fn room(&self) -> String {
        self.room.read().map(|g| g.clone()).unwrap_or_default()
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

    fn ws_base(&self) -> String {
        self.cfg.ws_base.trim_end_matches('/').to_string()
    }

    fn http_base(&self) -> String {
        crate::http_base(&self.cfg.ws_base)
    }

    /// Blocking run loop; `sink` receives normalized events. Returns when stopped.
    pub fn run(self, mut sink: impl FnMut(EventData)) {
        self.run_scoped(|_, _, event| {
            if let Some(event) = event {
                sink(event);
            }
        });
    }

    /// Events carry the connected room snapshot; None marks the session ending.
    pub fn run_scoped(mut self, sink: impl FnMut(&str, u32, Option<EventData>)) {
        self.run_inner(sink);
        // Reap the collector only if this process started it (not a shared instance).
        if self.spawned {
            kill_service();
        }
    }

    fn run_inner(&mut self, mut sink: impl FnMut(&str, u32, Option<EventData>)) {
        if !self.cfg.auto_start {
            probe_status(&self.http_base(), &self.room());
        }
        let mut backoff = 3i64;
        while !self.stopped() {
            if self.cfg.auto_start {
                match ensure_service(&self.root, &self.http_base(), "bin/douyinLive.exe") {
                    Ok(true) => {
                        self.spawned = true;
                        platform_log(
                            "抖音",
                            "已自动拉起 douyinLive 服务 (独立实例)",
                            true,
                            false,
                            false,
                            false,
                        );
                    }
                    Ok(false) => {}
                    Err(e) => platform_log(
                        "抖音",
                        &format!("服务未就绪: {e}"),
                        false,
                        false,
                        false,
                        true,
                    ),
                }
            }
            match self.session(&mut sink) {
                Ok(SessionEnd::Reconnect) => {
                    platform_log(
                        "抖音",
                        "检测到直播间切换，立即重连…",
                        true,
                        false,
                        false,
                        false,
                    );
                    continue;
                }
                Ok(SessionEnd::Stopped) => {
                    if self.stopped() {
                        return;
                    }
                }
                Err(e) => {
                    let msg = format!("连接断开: {e}");
                    platform_log("抖音", &msg, false, true, false, false);
                }
            }
            if self.stopped() {
                return;
            }
            platform_log(
                "抖音",
                &format!("{backoff}s 后重连…"),
                false,
                false,
                true,
                false,
            );
            if self.wait_or_stop(Duration::from_secs(backoff as u64)) {
                return;
            }
            backoff = next_backoff(backoff);
        }
    }

    fn session(
        &mut self,
        sink: &mut impl FnMut(&str, u32, Option<EventData>),
    ) -> Result<SessionEnd, WsError> {
        let room = self.room();
        let url = ws_url(&self.ws_base(), &room);
        let mut ws = WsClient::new(&url, None, format!("dy:{room}"))
            .map_err(|e| WsError::Parse(e.to_string()))?;
        ws.connect(Duration::from_secs(15))?;
        self.generation = self
            .generation
            .checked_add(1)
            .ok_or_else(|| WsError::Parse("connection generation exhausted".into()))?;
        let generation = self.generation;
        platform_log(
            "抖音",
            &format!("弹幕流已连接 {url}"),
            true,
            false,
            false,
            false,
        );
        let mut last_msg = Instant::now();
        let result = loop {
            if self.stopped() {
                break Ok(SessionEnd::Stopped);
            }
            if self.reconnect.swap(false, Ordering::SeqCst) {
                break Ok(SessionEnd::Reconnect);
            }
            match ws.recv_message(Some(RECV_TIMEOUT)) {
                Ok((op, payload)) => {
                    last_msg = Instant::now();
                    if op != 1 {
                        continue;
                    }
                    let text = String::from_utf8_lossy(&payload);
                    let data: Value = match serde_json::from_str(&text) {
                        Ok(v) => v,
                        Err(_) => continue,
                    };
                    if !data.is_object() {
                        continue;
                    }
                    match parse_message(&data) {
                        Parsed::Event(ev) => sink(
                            &room,
                            generation,
                            Some(EventData {
                                platform: Platform::Douyin,
                                event: ev,
                            }),
                        ),
                        Parsed::System {
                            code,
                            message,
                            live_name,
                        } => self.system(&code, &message, &live_name),
                        Parsed::Ignored => {}
                    }
                }
                Err(WsError::Timeout) => {
                    let idle = last_msg.elapsed().as_secs() as i64;
                    if should_restart(self.stall_sec, room_is_live(&self.http_base(), &room), idle)
                    {
                        platform_log(
                            "抖音",
                            &format!("⚠ {idle}s 没有任何事件(直播中) → 重启采集服务"),
                            false,
                            true,
                            false,
                            false,
                        );
                        kill_service();
                        break Err(WsError::Closed(format!("上游静默 {idle}s, 已重启采集服务")));
                    }
                }
                Err(e) => break Err(e),
            }
        };
        ws.close();
        sink(&room, generation, None);
        result
    }

    fn system(&self, code: &str, message: &str, live_name: &str) {
        if !live_name.is_empty() {
            if let Ok(mut n) = self.live_name.write() {
                *n = live_name.to_string();
            }
        }
        match code {
            "ROOM_ONLINE" => platform_log(
                "抖音",
                &format!(
                    "{message} (主播: {})",
                    if live_name.is_empty() {
                        "未知"
                    } else {
                        live_name
                    }
                ),
                true,
                false,
                false,
                false,
            ),
            "ROOM_OFFLINE" | "ACCOUNT_OFFLINE_NO_ROOM" | "ROOM_ENDED" => platform_log(
                "抖音",
                &format!("{message} · 自动轮询等待开播"),
                false,
                true,
                false,
                false,
            ),
            "ROOM_NOT_FOUND" => platform_log(
                "抖音",
                if message.is_empty() {
                    "直播间不存在或房间号无效"
                } else {
                    message
                },
                false,
                false,
                false,
                true,
            ),
            _ => platform_log(
                "抖音",
                if message.is_empty() { code } else { message },
                false,
                false,
                true,
                false,
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_and_stall_helpers() {
        assert_eq!(next_backoff(3), 6);
        assert_eq!(next_backoff(27), 30);
        assert_eq!(next_backoff(30), 30);
        assert!(should_restart(180, true, 181));
        assert!(!should_restart(180, true, 180));
        assert!(!should_restart(0, true, 999));
        assert!(!should_restart(180, false, 999));
    }

    #[test]
    fn http_get_json_parses_body() {
        use std::net::TcpListener;
        use std::thread;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let srv = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf);
            s.write_all(b"HTTP/1.0 200 OK\r\nContent-Type: application/json\r\n\r\n{\"data\":{\"is_live\":true,\"live_name\":\"\xe4\xb8\xbb\xe6\x92\xad\"}}")
                .unwrap();
        });
        let v = http_get_json(
            &format!("http://127.0.0.1:{port}/api/v1/rooms/1/status"),
            Duration::from_secs(5),
        )
        .unwrap();
        let (live, name) = parse_status(&v);
        assert!(live);
        assert_eq!(name, "主播");
        srv.join().unwrap();
    }

    #[test]
    fn port_up_detects_listener() {
        use std::net::TcpListener;
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        assert!(port_up("127.0.0.1", port, Duration::from_millis(500)));
        assert!(!port_up("127.0.0.1", 1, Duration::from_millis(200)));
    }
}
