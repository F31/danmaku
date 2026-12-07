//! Tray-managed heartbeat watchdog.

use std::path::Path;
use std::time::SystemTime;

/// Tray heartbeat watchdog thresholds (seconds).
pub(crate) const MANAGED_GRACE_SECS: f64 = 30.0;
pub(crate) const HEARTBEAT_STALE_SECS: f64 = 15.0;

pub(crate) fn heartbeat_age_secs(path: &Path) -> f64 {
    match std::fs::metadata(path).and_then(|m| m.modified()) {
        Ok(t) => SystemTime::now()
            .duration_since(t)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0),
        Err(_) => f64::INFINITY,
    }
}

pub(crate) fn should_stop_managed(managed: bool, heartbeat_age: f64, uptime: f64) -> bool {
    managed && uptime >= MANAGED_GRACE_SECS && heartbeat_age > HEARTBEAT_STALE_SECS
}

/// True when the tray process still holds its named mutex.
#[cfg(windows)]
pub(crate) fn tray_alive() -> bool {
    #[link(name = "kernel32")]
    extern "system" {
        fn OpenMutexW(access: u32, inherit: i32, name: *const u16) -> isize;
        fn CloseHandle(handle: isize) -> i32;
    }
    const SYNCHRONIZE: u32 = 0x0010_0000;
    let name: Vec<u16> = "Local\\DanmakuTTSTray"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let handle = unsafe { OpenMutexW(SYNCHRONIZE, 0, name.as_ptr()) };
    if handle != 0 {
        unsafe { CloseHandle(handle) };
        true
    } else {
        false
    }
}

#[cfg(not(windows))]
pub(crate) fn tray_alive() -> bool {
    true
}
