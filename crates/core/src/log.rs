//! Native port of `logutil.py` (ADR-010): ANSI console output with an optional mirrored
//! log file. Timestamps are wall-clock and intentionally not byte-gated (ADR-004).

use regex::Regex;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// Rotate the mirrored log at this size; keep `LOG_KEEP` numbered backups.
const LOG_MAX_BYTES: u64 = 20 * 1024 * 1024;
const LOG_KEEP: usize = 3;

pub const RESET: &str = "\x1b[0m";
pub const DIM: &str = "\x1b[2m";
pub const RED: &str = "\x1b[31m";
pub const GREEN: &str = "\x1b[32m";
pub const YELLOW: &str = "\x1b[33m";
pub const CYAN: &str = "\x1b[36m";
pub const MAGENTA: &str = "\x1b[35m";
pub const GRAY: &str = "\x1b[90m";
pub const BOLD: &str = "\x1b[1m";

/// Original map keys: 抖音 / B站 / 视频号. Bilibili events use the wire string
/// "bilibili", which does not match "B站" — this (uncolored) behavior is preserved.
pub fn platform_color(platform: &str) -> &'static str {
    match platform {
        "抖音" => CYAN,
        "B站" => MAGENTA,
        "视频号" => YELLOW,
        "快手" => MAGENTA,
        _ => "",
    }
}

fn ansi_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new("\x1b\\[[0-9;]*m").expect("ansi regex"))
}

static LOG_FILE: Mutex<Option<File>> = Mutex::new(None);
static LOG_PATH: Mutex<Option<PathBuf>> = Mutex::new(None);

fn now_hms() -> String {
    chrono::Local::now().format("%H:%M:%S").to_string()
}

fn now_full() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

/// Enable mirrored file logging. Returns whether it succeeded (logutil.py:29).
pub fn set_logfile(path: impl AsRef<std::path::Path>) -> bool {
    let p = path.as_ref();
    if let Some(parent) = p.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    match std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(p)
    {
        Ok(f) => {
            *LOG_PATH.lock().unwrap() = Some(p.to_path_buf());
            *LOG_FILE.lock().unwrap() = Some(f);
            mirror(&format!("===== 朗读器启动 {} =====", now_full()));
            true
        }
        Err(_) => {
            *LOG_FILE.lock().unwrap() = None;
            false
        }
    }
}

fn rotate(path: &Path) {
    let p = |i: usize| -> PathBuf {
        if i == 0 {
            path.to_path_buf()
        } else {
            PathBuf::from(format!("{}.{}", path.display(), i))
        }
    };
    let _ = std::fs::remove_file(p(LOG_KEEP));
    for i in (1..LOG_KEEP).rev() {
        let _ = std::fs::rename(p(i), p(i + 1));
    }
    if path.exists() {
        let _ = std::fs::rename(path, p(1));
    }
}

fn mirror(msg: &str) {
    let clean = ansi_re().replace_all(msg, "");
    let line = format!("{} {}\n", now_hms(), clean);
    let mut guard = match LOG_FILE.lock() {
        Ok(g) => g,
        Err(_) => return,
    };
    if guard.is_none() {
        return;
    }
    let size = guard
        .as_ref()
        .and_then(|f| f.metadata().ok())
        .map(|m| m.len())
        .unwrap_or(0);
    if size + line.len() as u64 > LOG_MAX_BYTES {
        if let Some(path) = LOG_PATH.lock().ok().and_then(|p| p.clone()) {
            *guard = None; // close before renaming (Windows)
            rotate(&path);
            if let Ok(f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
            {
                *guard = Some(f);
            }
        }
    }
    if let Some(f) = guard.as_mut() {
        let _ = f.write_all(line.as_bytes());
    }
}

fn emit(line: &str) {
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(line.as_bytes());
    let _ = out.flush();
}

pub fn stamp() -> String {
    format!("{GRAY}{}{RESET}", now_hms())
}

pub fn out(msg: &str, end: &str) {
    emit(&format!("{} {}{}", stamp(), msg, end));
    mirror(msg);
}

pub fn plain(msg: &str, color: &str, end: &str) {
    if color.is_empty() {
        emit(&format!("{} {}{}", stamp(), msg, end));
    } else {
        emit(&format!("{} {}{}{}{}", stamp(), color, msg, RESET, end));
    }
    mirror(msg);
}

pub fn dim_log(msg: &str) {
    emit(&format!("{} {DIM}{}{RESET}\n", stamp(), msg));
    mirror(msg);
}

pub fn platform_log(platform: &str, msg: &str, green: bool, yellow: bool, gray: bool, err: bool) {
    let color = platform_color(platform);
    let tag = if color.is_empty() {
        format!("[{platform}]")
    } else {
        format!("{BOLD}{color}[{platform}]{RESET}")
    };
    let inner = if green {
        GREEN
    } else if yellow {
        YELLOW
    } else if gray {
        GRAY
    } else if err {
        RED
    } else {
        ""
    };
    let body = if inner.is_empty() {
        msg.to_string()
    } else {
        format!("{inner}{msg}{RESET}")
    };
    emit(&format!("{} {} {}\n", stamp(), tag, body));
    mirror(&format!("[{platform}] {msg}"));
}

pub fn event_line(platform: &str, icon: &str, kind: &str, body: &str) {
    let color = platform_color(platform);
    let tag = if color.is_empty() {
        format!("[{platform}]")
    } else {
        format!("{BOLD}{color}[{platform}]{RESET}")
    };
    emit(&format!("{} {} {} {}\n", stamp(), tag, icon, body));
    mirror(&format!("[{platform}] {kind}: {body}"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors_match_original_map() {
        assert_eq!(platform_color("抖音"), CYAN);
        assert_eq!(platform_color("B站"), MAGENTA);
        assert_eq!(platform_color("视频号"), YELLOW);
        // wire string for bilibili is deliberately uncolored (original behavior)
        assert_eq!(platform_color("bilibili"), "");
    }

    #[test]
    fn ansi_stripped_for_file() {
        let clean = ansi_re().replace_all("\x1b[90m12:00:00\x1b[0m hi", "");
        assert_eq!(clean, "12:00:00 hi");
    }

    #[test]
    fn rotation_shifts_numbered_backups() {
        let dir = std::env::temp_dir().join(format!("dm_logrot_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let p = dir.join("x.log");
        std::fs::write(&p, b"current").unwrap();
        std::fs::write(dir.join("x.log.1"), b"older").unwrap();
        rotate(&p);
        assert!(!p.exists());
        assert_eq!(std::fs::read(dir.join("x.log.1")).unwrap(), b"current");
        assert_eq!(std::fs::read(dir.join("x.log.2")).unwrap(), b"older");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
