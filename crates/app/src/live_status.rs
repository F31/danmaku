//! Douyin room name/live state from the local collector.

use std::time::Duration;

/// Room display name and live state from the local collector:
/// `data.anchor.nickname` (else `data.title`) and `data.is_live`.
pub(crate) fn fetch_douyin_room_info(ws_base: &str, room: &str) -> Option<(String, bool)> {
    let base = danmaku_douyin::http_base(ws_base);
    let url = format!("{}/api/v1/rooms/{}", base.trim_end_matches('/'), room);
    let v = danmaku_douyin::client::http_get_json(&url, Duration::from_secs(3)).ok()?;
    let d = v.get("data")?;
    let live = d.get("is_live").and_then(|x| x.as_bool()).unwrap_or(false);
    let name = d
        .get("anchor")
        .and_then(|a| a.get("nickname"))
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .or_else(|| {
            d.get("title")
                .and_then(|x| x.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
        })
        .unwrap_or_default();
    Some((name, live))
}
