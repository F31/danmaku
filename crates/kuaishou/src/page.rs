//! Kuaishou room page / GraphQL parsing.

use rand::Rng;
use serde_json::Value;

/// Extract `live-stream-id="..."` (or JSON `"liveStreamId":"..."`) from the room page.
pub fn extract_stream_id(html: &str) -> Option<String> {
    for key in ["live-stream-id=\"", "\"liveStreamId\":\""] {
        if let Some(pos) = html.find(key) {
            let rest = &html[pos + key.len()..];
            if let Some(end) = rest.find('"') {
                let id = rest[..end].trim().to_string();
                if !id.is_empty() {
                    return Some(id);
                }
            }
        }
    }
    None
}

/// `(token, webSocketUrl)` from the `WebSocketInfoQuery` response.
pub fn parse_ws_info(v: &Value) -> Option<(String, String)> {
    let info = v.get("data")?.get("webSocketInfo")?;
    let token = info.get("token")?.as_str()?.to_string();
    let url = info
        .get("webSocketUrls")?
        .as_array()?
        .first()?
        .as_str()?
        .to_string();
    if token.is_empty() || url.is_empty() {
        None
    } else {
        Some((token, url))
    }
}

/// Kuaishou `page_id`: 16 random chars + "_" + timestamp(ms).
pub fn page_id(now_ms: u128) -> String {
    const CHARS: &[u8] = b"bjectSymhasOwnProp-0123456789ABCDEFGHIJKLMNQRTUVWXYZ_dfgiklquvxz";
    let mut rng = rand::thread_rng();
    let s: String = (0..16)
        .map(|_| CHARS[rng.gen_range(0..CHARS.len())] as char)
        .collect();
    format!("{s}_{now_ms}")
}
