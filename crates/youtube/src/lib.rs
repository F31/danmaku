//! Port of `youtube_client.py` pure logic: target classification, video-id
//! normalization, `runs`/`simpleText` extraction, money conversion, renderer →
//! event mapping, message-id dedupe, and continuation parsing. The InnerTube
//! HTTP/poll loop is layered on top later.

pub mod client;

pub use client::YouTubeClient;

use danmaku_core::event::Event;
use regex::Regex;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::OnceLock;

pub const FALLBACK_CLIENT_VERSION: &str = "2.20241010.00.00";
const CUR_MAP: [(&str, f64); 5] = [("$", 7.1), ("€", 7.8), ("£", 9.0), ("¥", 1.0), ("￥", 1.0)];

macro_rules! regex_once {
    ($name:ident, $pat:expr) => {
        fn $name() -> &'static Regex {
            static RE: OnceLock<Regex> = OnceLock::new();
            RE.get_or_init(|| Regex::new($pat).expect("regex"))
        }
    };
}

regex_once!(id_exact, r"^[A-Za-z0-9_-]{11}$");
regex_once!(uc_exact, r"^UC[A-Za-z0-9_-]{22}$");
regex_once!(
    video_path,
    r"/(?:live|embed|shorts|video)/([A-Za-z0-9_-]{11})"
);
regex_once!(live_path, r"/(?:live|embed|shorts)/[A-Za-z0-9_-]{11}");
regex_once!(any_id, r"[A-Za-z0-9_-]{11}");
regex_once!(num_in_text, r"([0-9]+(?:[.,][0-9]+)?)");
regex_once!(
    gift_memberships,
    r#"(?i)"(\d+)\s*(?:Gift Memberships|individual memberships|memberships)"#
);
regex_once!(
    yt_initial_double,
    r#"(?s)window\["ytInitialData"\]\s*=\s*(\{.+?\});</script>"#
);
regex_once!(
    yt_initial_bare,
    r"(?s)ytInitialData\s*=\s*(\{.+?\});</script>"
);
regex_once!(innertube_key, r#""INNERTUBE_API_KEY":"([^"]+)""#);
regex_once!(innertube_cv, r#""INNERTUBE_CLIENT_VERSION":"([^"]+)""#);
regex_once!(watch_v, r"watch\?v=([A-Za-z0-9_-]{11})");
regex_once!(video_id_json, r#""videoId":"([A-Za-z0-9_-]{11})""#);

/// Python `str()` for the scalar JSON values that appear in these fields.
pub fn py_str(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(b)) => (if *b { "True" } else { "False" }).to_string(),
        Some(Value::Number(n)) => n.to_string(),
        Some(_) => String::new(),
    }
}

/// `_runs_text`: `{simpleText}` or `{runs:[{text}...]}` → String.
pub fn runs_text(obj: Option<&Value>) -> String {
    let obj = match obj {
        Some(v) if v.is_object() => v,
        _ => return String::new(),
    };
    if let Some(st) = obj.get("simpleText") {
        if !st.is_null() {
            return py_str(Some(st));
        }
    }
    match obj.get("runs").and_then(|r| r.as_array()) {
        Some(runs) => runs
            .iter()
            .filter_map(|r| r.as_object())
            .map(|o| py_str(o.get("text")))
            .collect(),
        None => String::new(),
    }
}

/// `_money_yuan`: first number × currency rate, rounded to 2 decimals.
pub fn money_yuan(text: &str) -> f64 {
    let t = text.trim();
    let m = match num_in_text().captures(t) {
        Some(c) => c,
        None => return 0.0,
    };
    let num: f64 = m[1].replace(',', "").parse().unwrap_or(0.0);
    let mut rate = 1.0;
    for (sym, r) in CUR_MAP {
        if t.contains(sym) {
            rate = r;
            break;
        }
    }
    (num * rate * 100.0).round() / 100.0
}

pub fn is_channel_like(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() {
        return false;
    }
    t.starts_with('@') || uc_exact().is_match(t) || t.contains("/@") || t.contains("/channel/")
}

pub fn is_video_like(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() {
        return false;
    }
    id_exact().is_match(t)
        || t.contains("watch?v=")
        || t.contains("youtu.be/")
        || t.contains("/video/")
        || live_path().is_match(t)
}

/// `video_id_of`: normalize any YouTube link / id to an 11-char videoId.
pub fn video_id_of(target: &str) -> String {
    let s = target
        .trim()
        .trim_matches(|c| c == '"' || c == '\'')
        .to_string();
    if s.is_empty() {
        return String::new();
    }
    if id_exact().is_match(&s) {
        return s;
    }
    let url = if s.contains("//") {
        s.clone()
    } else {
        format!("https://{s}")
    };
    let after_scheme = url.split_once("://").map(|x| x.1).unwrap_or(&url);
    let (host, rest) = match after_scheme.find('/') {
        Some(i) => (&after_scheme[..i], &after_scheme[i..]),
        None => (after_scheme, ""),
    };
    let host = host.to_lowercase();
    let rest = rest.split('#').next().unwrap_or(rest);
    let (path, query) = match rest.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (rest, None),
    };
    if host.contains("youtu.be") {
        let seg = path.trim_start_matches('/').split('/').next().unwrap_or("");
        return seg.chars().take(11).collect();
    }
    if let Some(q) = query {
        for pair in q.split('&') {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            if k == "v" && !v.is_empty() {
                return v.chars().take(11).collect();
            }
        }
    }
    if let Some(cap) = video_path().captures(path) {
        return cap[1].to_string();
    }
    if let Some(m) = any_id().find(&s) {
        return m.as_str().to_string();
    }
    s
}

/// `(channel, video_id)` selection order from youtube_client.py:138-147.
pub fn classify_target(raw: &str, channel_cfg: Option<&str>) -> (Option<String>, Option<String>) {
    let chan = channel_cfg.unwrap_or("").trim();
    let raw = raw.trim();
    if !chan.is_empty() {
        (Some(chan.to_string()), None)
    } else if is_video_like(raw) {
        (None, Some(video_id_of(raw)))
    } else if is_channel_like(raw) {
        (Some(raw.to_string()), None)
    } else {
        (None, Some(video_id_of(raw)))
    }
}

/// Message-id dedupe (see youtube_client.py:412-421).
#[derive(Default)]
pub struct Dedupe {
    seen: HashMap<String, f64>,
}

impl Dedupe {
    pub fn is_dup(&mut self, mid: &str, now: f64) -> bool {
        if self.seen.len() > 4000 {
            self.seen.retain(|_, v| now - *v < 600.0);
        }
        if !mid.is_empty() && self.seen.contains_key(mid) {
            return true;
        }
        if !mid.is_empty() {
            self.seen.insert(mid.to_string(), now);
        }
        false
    }
}

fn name_of(p: &Value) -> String {
    runs_text(p.get("authorName")).trim().to_string()
}

/// Stable author id: `authorChannelId.value` (UC…) or `authorExternalChannelId`.
fn author_uid(p: &Value) -> Option<String> {
    if let Some(v) = p
        .get("authorChannelId")
        .and_then(|c| c.get("value"))
        .and_then(|v| v.as_str())
    {
        if !v.is_empty() {
            return Some(v.to_string());
        }
    }
    p.get("authorExternalChannelId")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
}

/// `_dispatch`: one renderer payload → zero or more events (membership can emit two).
pub fn dispatch(kind: &str, p: &Value, dedupe: &mut Dedupe, now: f64) -> Vec<Event> {
    let name = name_of(p);
    let mid = py_str(p.get("id"));
    let uid = author_uid(p);
    match kind {
        "liveChatTextMessageRenderer" => {
            if dedupe.is_dup(&mid, now) {
                return vec![];
            }
            let text = runs_text(p.get("message")).trim().to_string();
            if name.is_empty() || text.is_empty() {
                vec![]
            } else {
                vec![Event::Chat {
                    nick: name,
                    uid,
                    content: text,
                }]
            }
        }
        "liveChatPaidMessageRenderer" | "liveChatPaidStickerRenderer" => {
            if dedupe.is_dup(&mid, now) {
                return vec![];
            }
            let mut amount = runs_text(p.get("purchaseAmountText"));
            if amount.is_empty() {
                amount = runs_text(p.get("sticker"));
            }
            let text = runs_text(p.get("message")).trim().to_string();
            let mut label = if kind == "liveChatPaidMessageRenderer" {
                "SuperChat".to_string()
            } else {
                "SuperSticker".to_string()
            };
            if !amount.is_empty() {
                label = format!("{label} {amount}");
            }
            if name.is_empty() {
                return vec![];
            }
            vec![Event::Gift {
                nick: name,
                uid,
                item: label,
                num: 1,
                diamond: None,
                price_yuan: Some(money_yuan(&amount)),
                group_id: None,
                repeat_end: None,
                content: Some(text),
            }]
        }
        "liveChatMembershipItemRenderer" => {
            if dedupe.is_dup(&mid, now) {
                return vec![];
            }
            let text = runs_text(p.get("message")).trim().to_string();
            let raw = serde_json::to_string(p).unwrap_or_default();
            let head: String = raw.chars().take(400).collect::<String>().to_lowercase();
            let item = if head.contains("milestone") {
                "会员里程碑"
            } else {
                "频道会员"
            }
            .to_string();
            if name.is_empty() {
                return vec![];
            }
            let mut out = vec![Event::Subscribe {
                nick: name.clone(),
                uid: uid.clone(),
                item,
                num: 1,
            }];
            if !text.is_empty() {
                out.push(Event::Chat {
                    nick: name,
                    uid,
                    content: text,
                });
            }
            out
        }
        k if k.starts_with("liveChatSponsorshipsGiftPurchaseAnnouncement") => {
            if dedupe.is_dup(&mid, now) {
                return vec![];
            }
            let raw = serde_json::to_string(p).unwrap_or_default();
            let num: i64 = gift_memberships()
                .captures(&raw)
                .and_then(|c| c.get(1))
                .and_then(|m| m.as_str().parse().ok())
                .unwrap_or(1);
            if name.is_empty() {
                return vec![];
            }
            vec![Event::Gift {
                nick: name,
                uid,
                item: format!("频道会员(赠送×{num})"),
                num,
                diamond: None,
                price_yuan: None,
                group_id: None,
                repeat_end: None,
                content: None,
            }]
        }
        "liveChatSponsorshipsGiftRedemptionAnnouncementRenderer" => {
            if dedupe.is_dup(&mid, now) {
                return vec![];
            }
            if name.is_empty() {
                vec![]
            } else {
                vec![Event::Subscribe {
                    nick: name,
                    uid,
                    item: "收到会员".into(),
                    num: 1,
                }]
            }
        }
        _ => vec![],
    }
}

/// Depth-first search for the first `liveChatRenderer` object.
pub fn find_livechat(data: &Value) -> Option<Value> {
    fn walk(node: &Value, out: &mut Option<Value>) {
        if out.is_some() {
            return;
        }
        match node {
            Value::Object(m) => {
                if let Some(lc) = m.get("liveChatRenderer") {
                    if lc.is_object() {
                        *out = Some(lc.clone());
                        return;
                    }
                }
                for v in m.values() {
                    walk(v, out);
                }
            }
            Value::Array(a) => {
                for v in a {
                    walk(v, out);
                }
            }
            _ => {}
        }
    }
    let mut out = None;
    walk(data, &mut out);
    out
}

/// `<channel>/live` URL (youtube_client.py:223-235).
pub fn channel_live_url(channel: &str) -> String {
    let ch = channel.trim();
    if ch.starts_with("http://") || ch.starts_with("https://") {
        let base = ch.trim_end_matches('/');
        if base.ends_with("/live") || base.contains("/watch?") {
            base.to_string()
        } else {
            format!("{base}/live")
        }
    } else if let Some(handle) = ch.strip_prefix('@') {
        format!("https://www.youtube.com/@{handle}/live")
    } else {
        format!("https://www.youtube.com/channel/{ch}/live")
    }
}

/// Seed continuation from a `liveChatRenderer` (reload/invalidation/timed order).
pub fn seed_continuation(lcr: &Value) -> Option<String> {
    let conts = lcr.get("continuations")?.as_array()?;
    for c in conts {
        for key in [
            "reloadContinuationData",
            "invalidationContinuationData",
            "timedContinuationData",
        ] {
            if let Some(cont) = c
                .get(key)
                .and_then(|d| d.get("continuation"))
                .and_then(|v| v.as_str())
            {
                return Some(cont.to_string());
            }
        }
    }
    None
}

/// Parse the live_chat seed page → `(continuation, api_key, client_version)`.
pub fn extract_seed_fields(html: &str) -> Result<(String, String, String), String> {
    let cap = yt_initial_double()
        .captures(html)
        .or_else(|| yt_initial_bare().captures(html))
        .ok_or_else(|| "chat 页里没找到 ytInitialData".to_string())?;
    let data: Value =
        serde_json::from_str(&cap[1]).map_err(|e| format!("ytInitialData 解析失败: {e}"))?;
    if html.contains("Chat is disabled for this live stream") {
        return Err("这场直播的聊天室是关闭的(Chat is disabled)".into());
    }
    let lcr = find_livechat(&data)
        .ok_or_else(|| "没挖到 liveChatRenderer(直播未开始/已结束/需登录)".to_string())?;
    let cont = seed_continuation(&lcr)
        .ok_or_else(|| "liveChatRenderer 里没有 continuation".to_string())?;
    let key = innertube_key()
        .captures(html)
        .map(|c| c[1].to_string())
        .unwrap_or_default();
    let cv = innertube_cv()
        .captures(html)
        .map(|c| c[1].to_string())
        .unwrap_or_else(|| FALLBACK_CLIENT_VERSION.to_string());
    Ok((cont, key, cv))
}

pub fn page_api_key(html: &str) -> String {
    innertube_key()
        .captures(html)
        .map(|c| c[1].to_string())
        .unwrap_or_default()
}

pub fn page_client_version(html: &str) -> String {
    innertube_cv()
        .captures(html)
        .map(|c| c[1].to_string())
        .unwrap_or_else(|| FALLBACK_CLIENT_VERSION.to_string())
}

pub fn watch_video_id(url: &str) -> Option<String> {
    watch_v().captures(url).map(|c| c[1].to_string())
}

pub fn last_video_id_before(html: &str, pos: usize) -> Option<String> {
    video_id_json()
        .captures_iter(&html[..pos])
        .last()
        .map(|c| c[1].to_string())
}

/// Clamp the poll delay: `max(1, min(15, poll_ms or wait_ms))` seconds.
pub fn poll_wait_secs(poll_ms: i64, wait_ms: i64) -> f64 {
    let secs = if poll_ms > 0 {
        poll_ms as f64 / 1000.0
    } else {
        wait_ms as f64 / 1000.0
    };
    secs.clamp(1.0, 15.0)
}

/// Next `(continuation, timeout_ms)` from a `liveChatContinuation`.
pub fn parse_continuation(lc: &Value) -> Option<(String, i64)> {
    let conts = lc.get("continuations")?.as_array()?;
    for c in conts {
        for key in [
            "invalidationContinuationData",
            "timedContinuationData",
            "reloadContinuationData",
            "liveChatReplayContinuationData",
        ] {
            if let Some(d) = c.get(key) {
                if let Some(cont) = d.get("continuation").and_then(|v| v.as_str()) {
                    let ms = d
                        .get("timeoutMs")
                        .or_else(|| d.get("timeoutDurationMs"))
                        .and_then(|v| v.as_i64())
                        .unwrap_or(3000);
                    return Some((cont.to_string(), ms));
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn text_extraction() {
        assert_eq!(runs_text(Some(&json!({"simpleText": "hi"}))), "hi");
        assert_eq!(
            runs_text(Some(&json!({"runs":[{"text":"a"},{"text":"b"}]}))),
            "ab"
        );
        assert_eq!(
            runs_text(Some(&json!({"simpleText": null, "runs":[{"text":"x"}]}))),
            "x"
        );
        assert_eq!(runs_text(None), "");
    }

    #[test]
    fn money_conversion() {
        assert_eq!(money_yuan("$5.00"), 35.5);
        assert_eq!(money_yuan("¥30.00"), 30.0);
        assert_eq!(money_yuan("€2.50"), 19.5);
        // Original regex takes one separator group, so "1,234.50" -> 1234.0.
        assert_eq!(money_yuan("1,234.50"), 1234.0);
        assert_eq!(money_yuan("free"), 0.0);
    }

    #[test]
    fn id_and_target_classification() {
        assert_eq!(video_id_of("dQw4w9WgXcQ"), "dQw4w9WgXcQ");
        assert_eq!(
            video_id_of("https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=1"),
            "dQw4w9WgXcQ"
        );
        assert_eq!(
            video_id_of("https://youtu.be/dQw4w9WgXcQ?t=2"),
            "dQw4w9WgXcQ"
        );
        assert_eq!(
            video_id_of("https://www.youtube.com/live/dQw4w9WgXcQ"),
            "dQw4w9WgXcQ"
        );
        assert_eq!(
            video_id_of("https://studio.youtube.com/video/dQw4w9WgXcQ/livestreaming?c=UC123"),
            "dQw4w9WgXcQ"
        );
        assert!(is_channel_like("@handle"));
        assert!(is_channel_like("UC1234567890123456789012"));
        assert!(is_channel_like("https://youtube.com/@handle"));
        assert!(!is_channel_like("dQw4w9WgXcQ"));
        assert!(is_video_like("dQw4w9WgXcQ"));
        assert!(is_video_like("https://youtu.be/dQw4w9WgXcQ"));
        assert!(!is_video_like("@handle"));
        let (c, v) = classify_target("dQw4w9WgXcQ", None);
        assert_eq!((c, v.as_deref()), (None, Some("dQw4w9WgXcQ")));
        let (c, v) = classify_target("ignored", Some("@chan"));
        assert_eq!((c.as_deref(), v), (Some("@chan"), None));
        let (c, v) = classify_target("@handle", None);
        assert_eq!((c.as_deref(), v), (Some("@handle"), None));
    }

    #[test]
    fn text_chat_and_dedupe() {
        let mut d = Dedupe::default();
        let p = json!({"id":"m1","authorName":{"simpleText":"Ann"},"message":{"runs":[{"text":"hello"}]}});
        let ev = dispatch("liveChatTextMessageRenderer", &p, &mut d, 0.0);
        assert_eq!(
            ev,
            vec![Event::Chat {
                nick: "Ann".into(),
                uid: None,
                content: "hello".into()
            }]
        );
        assert!(dispatch("liveChatTextMessageRenderer", &p, &mut d, 1.0).is_empty());
        // empty text dropped
        let p2 = json!({"id":"m2","authorName":{"simpleText":"Ann"},"message":{"runs":[]}});
        assert!(dispatch("liveChatTextMessageRenderer", &p2, &mut d, 0.0).is_empty());
    }

    #[test]
    fn author_channel_id_becomes_uid() {
        let mut d = Dedupe::default();
        let p = json!({
            "id":"u1",
            "authorName":{"simpleText":"Ann"},
            "authorChannelId":{"value":"UCabc123"},
            "message":{"simpleText":"hi"}
        });
        let ev = dispatch("liveChatTextMessageRenderer", &p, &mut d, 0.0);
        match &ev[0] {
            Event::Chat { uid, .. } => assert_eq!(uid.as_deref(), Some("UCabc123")),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn superchat_gift_has_price_and_content() {
        let mut d = Dedupe::default();
        let p = json!({
            "id":"s1",
            "authorName":{"simpleText":"Bob"},
            "purchaseAmountText":{"simpleText":"$5.00"},
            "message":{"simpleText":"nice"}
        });
        let ev = dispatch("liveChatPaidMessageRenderer", &p, &mut d, 0.0);
        match &ev[0] {
            Event::Gift {
                item,
                num,
                price_yuan,
                content,
                ..
            } => {
                assert_eq!(item, "SuperChat $5.00");
                assert_eq!(*num, 1);
                assert_eq!(*price_yuan, Some(35.5));
                assert_eq!(content.as_deref(), Some("nice"));
            }
            other => panic!("{other:?}"),
        }
        assert!(dispatch("liveChatPaidMessageRenderer", &p, &mut d, 1.0).is_empty());
    }

    #[test]
    fn membership_milestone_emits_subscribe_and_chat() {
        let mut d = Dedupe::default();
        let p = json!({
            "id":"mm1",
            "authorName":{"simpleText":"Cy"},
            "message":{"simpleText":"hi"},
            "x": ["milestone chat"]
        });
        let ev = dispatch("liveChatMembershipItemRenderer", &p, &mut d, 0.0);
        assert_eq!(ev.len(), 2);
        assert_eq!(
            ev[0],
            Event::Subscribe {
                nick: "Cy".into(),
                uid: None,
                item: "会员里程碑".into(),
                num: 1
            }
        );
        assert_eq!(
            ev[1],
            Event::Chat {
                nick: "Cy".into(),
                uid: None,
                content: "hi".into()
            }
        );
    }

    #[test]
    fn gift_purchase_count_and_redemption() {
        let mut d = Dedupe::default();
        let p = json!({
            "id":"g1",
            "authorName":{"simpleText":"Dee"},
            "message":{"simpleText":"5 Gift Memberships"}
        });
        let ev = dispatch(
            "liveChatSponsorshipsGiftPurchaseAnnouncementRenderer",
            &p,
            &mut d,
            0.0,
        );
        match &ev[0] {
            Event::Gift { item, num, .. } => {
                assert_eq!(item, "频道会员(赠送×5)");
                assert_eq!(*num, 5);
            }
            other => panic!("{other:?}"),
        }
        let r = json!({"id":"r1","authorName":{"simpleText":"Eve"}});
        assert_eq!(
            dispatch(
                "liveChatSponsorshipsGiftRedemptionAnnouncementRenderer",
                &r,
                &mut d,
                0.0
            ),
            vec![Event::Subscribe {
                nick: "Eve".into(),
                uid: None,
                item: "收到会员".into(),
                num: 1
            }]
        );
    }

    #[test]
    fn livechat_and_continuation_parsing() {
        let data = json!({"a":{"b":[{"liveChatRenderer":{"continuations":[
            {"reloadContinuationData":{"continuation":"tok","timeoutMs":2500}}
        ]}}]}});
        let lc = find_livechat(&data).unwrap();
        assert_eq!(parse_continuation(&lc), Some(("tok".to_string(), 2500)));
        assert!(find_livechat(&json!({})).is_none());
    }

    #[test]
    fn channel_urls() {
        assert_eq!(channel_live_url("@h"), "https://www.youtube.com/@h/live");
        assert_eq!(
            channel_live_url("UC123"),
            "https://www.youtube.com/channel/UC123/live"
        );
        assert_eq!(
            channel_live_url("https://youtube.com/@h/"),
            "https://youtube.com/@h/live"
        );
        assert_eq!(
            channel_live_url("https://youtube.com/@h/live"),
            "https://youtube.com/@h/live"
        );
    }

    #[test]
    fn seed_fields_and_wait() {
        let html = r#"<script>window["ytInitialData"] = {"a":{"liveChatRenderer":{"continuations":[{"reloadContinuationData":{"continuation":"TOK"}}]}}};</script><script>var x={"INNERTUBE_API_KEY":"KEY","INNERTUBE_CLIENT_VERSION":"CV"}</script>"#;
        let (cont, key, cv) = extract_seed_fields(html).unwrap();
        assert_eq!(
            (cont.as_str(), key.as_str(), cv.as_str()),
            ("TOK", "KEY", "CV")
        );
        assert!(extract_seed_fields("<html>nothing</html>").is_err());
        assert_eq!(poll_wait_secs(0, 3000), 3.0);
        assert_eq!(poll_wait_secs(0, 500), 1.0);
        assert_eq!(poll_wait_secs(0, 20000), 15.0);
        assert_eq!(poll_wait_secs(5000, 0), 5.0);
    }
}
