//! Port of `wechat_client.py` pure logic: CDP `/json/list` page selection,
//! `Runtime.evaluate` request/reply framing, `JS_COLLECT` result parsing, and the
//! incremental/baseline comment harvest with fingerprint dedupe. The CDP/WS loop
//! lives in `client.rs` on top of `danmaku-ws`.

pub mod client;

pub use client::WechatClient;

use regex::Regex;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::OnceLock;

/// Badges for system/non-human comments to ignore.
pub const SKIP_BADGES: [&str; 4] = ["通知", "主题", "系统", "公告"];
pub const CONSOLE_URL: &str = "https://channels.weixin.qq.com/platform/live/liveBuild";
pub const RECENT_CAP: usize = 24;

pub const JS_COLLECT: &str = r#"
(() => {
  const pick = () => {
    const frames = [...document.querySelectorAll('iframe')];
    for (const f of frames) {
      try {
        const cd = f.contentDocument;
        if (cd && cd.querySelector && cd.querySelector('.comment__list')) return cd;
      } catch (e) { }
    }
    if (document.querySelector('.comment__list')) return document;
    return null;
  };
  const d = pick();
  if (!d) return JSON.stringify({ ok: false, reason: 'no-console' });
  const sc = d.querySelector('.comment__list');
  const items = [...sc.querySelectorAll('.live-message-item')];
  const out = items.map(el => {
    const n = el.querySelector('.message-username-desc');
    const c = el.querySelector('.message-content');
    const b = el.querySelector('.finder-ui-live-plain-badge__name-text')
           || el.querySelector('.message-type');
    return {
      nick: n ? n.innerText.replace(/\s+/g, ' ').trim() : '',
      content: c ? c.innerText.replace(/\s+/g, ' ').trim() : '',
      badge: b ? b.innerText.replace(/\s+/g, ' ').trim() : ''
    };
  });
  return JSON.stringify({ ok: true, count: items.length, items: out });
})()
"#;

fn nick_tail_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[:：]\s*$").expect("nick tail regex"))
}

pub fn strip_nick_tail(nick: &str) -> String {
    nick_tail_re().replace(nick, "").to_string()
}

#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub nick: String,
    pub content: String,
    pub badge: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Collect {
    pub ok: bool,
    pub reason: String,
    pub items: Vec<Item>,
}

fn field(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim()
        .to_string()
}

/// Parse the string returned by `JS_COLLECT`.
pub fn parse_collect(raw: &str) -> Option<Collect> {
    let v: Value = serde_json::from_str(raw).ok()?;
    let ok = v.get("ok").and_then(|b| b.as_bool()).unwrap_or(false);
    let reason = v
        .get("reason")
        .and_then(|s| s.as_str())
        .unwrap_or("")
        .to_string();
    let items = v
        .get("items")
        .and_then(|a| a.as_array())
        .map(|arr| {
            arr.iter()
                .map(|it| Item {
                    nick: field(it, "nick"),
                    content: field(it, "content"),
                    badge: field(it, "badge"),
                })
                .collect()
        })
        .unwrap_or_default();
    Some(Collect { ok, reason, items })
}

/// Incremental harvest (`_handle_items`): skip system badges, empty content and
/// duplicate fingerprints; the first call only seeds the baseline and emits nothing.
pub fn harvest(
    items: &[Item],
    recent: &mut VecDeque<String>,
    baseline_done: &mut bool,
) -> Vec<(String, String)> {
    let mut fresh = Vec::new();
    for it in items {
        if SKIP_BADGES.iter().any(|b| *b == it.badge.as_str()) {
            continue;
        }
        if it.content.is_empty() {
            continue;
        }
        let nick = strip_nick_tail(it.nick.trim());
        let fp = format!("{nick}|{}", it.content);
        if recent.contains(&fp) {
            continue;
        }
        if recent.len() >= RECENT_CAP {
            recent.pop_front();
        }
        recent.push_back(fp);
        if !nick.is_empty() {
            fresh.push((nick, it.content.clone()));
        }
    }
    if !*baseline_done {
        *baseline_done = true;
        return Vec::new();
    }
    fresh
}

/// Pick the CDP page target (channels.weixin.qq.com preferred, else the first page).
pub fn find_page_target(json: &Value) -> Option<Value> {
    let pages: Vec<&Value> = json
        .as_array()?
        .iter()
        .filter(|t| t.get("type").and_then(|v| v.as_str()) == Some("page"))
        .collect();
    for p in &pages {
        if p.get("url")
            .and_then(|v| v.as_str())
            .map(|u| u.contains("channels.weixin.qq.com"))
            .unwrap_or(false)
        {
            return Some((*p).clone());
        }
    }
    pages.first().map(|p| (*p).clone())
}

/// Build a CDP `Runtime.evaluate` text frame.
pub fn eval_request(seq: i64, js: &str) -> String {
    json!({
        "id": seq,
        "method": "Runtime.evaluate",
        "params": {"expression": js, "returnByValue": true, "awaitPromise": false}
    })
    .to_string()
}

#[derive(Debug, PartialEq)]
pub enum EvalReply {
    NotMine,
    /// The reply matched our id; `Some` carries the value string (None on error/no value).
    Val(Option<String>),
}

/// Interpret a CDP reply for request id `mid`.
pub fn eval_value(msg: &Value, mid: i64) -> EvalReply {
    if msg.get("id").and_then(|v| v.as_i64()) != Some(mid) {
        return EvalReply::NotMine;
    }
    if msg.get("error").is_some() {
        return EvalReply::Val(None);
    }
    let val = msg
        .get("result")
        .and_then(|r| r.get("result"))
        .and_then(|r| r.get("value"));
    match val {
        None | Some(Value::Null) => EvalReply::Val(None),
        Some(Value::String(s)) => EvalReply::Val(Some(s.clone())),
        Some(v) => EvalReply::Val(serde_json::to_string(v).ok()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn item(n: &str, c: &str, b: &str) -> Item {
        Item {
            nick: n.into(),
            content: c.into(),
            badge: b.into(),
        }
    }

    #[test]
    fn collect_parse_and_badges() {
        let raw = r#"{"ok":true,"count":2,"items":[{"nick":"A：","content":"hi","badge":""},{"nick":"x","content":"y","badge":"系统"}]}"#;
        let c = parse_collect(raw).unwrap();
        assert!(c.ok);
        assert_eq!(c.items.len(), 2);
        assert_eq!(c.items[0].nick, "A：");
        let nocon = parse_collect(r#"{"ok":false,"reason":"no-console"}"#).unwrap();
        assert!(!nocon.ok);
        assert_eq!(nocon.reason, "no-console");
        assert!(parse_collect("not json").is_none());
    }

    #[test]
    fn harvest_baseline_then_incremental_with_dedupe() {
        let mut recent = VecDeque::new();
        let mut baseline = false;
        let items = vec![item("A：", "hi", ""), item("B", "yo", "系统")];
        // baseline: nothing emitted, but fingerprints recorded
        assert!(harvest(&items, &mut recent, &mut baseline).is_empty());
        assert!(baseline);
        // same items again: deduped
        assert!(harvest(&items, &mut recent, &mut baseline).is_empty());
        // new comment; nick tail stripped
        let fresh = harvest(&[item("C：", "hey", "")], &mut recent, &mut baseline);
        assert_eq!(fresh, vec![("C".to_string(), "hey".to_string())]);
        // empty content and empty nick are skipped from emit
        assert!(harvest(&[item("D", "", "")], &mut recent, &mut baseline).is_empty());
        assert!(harvest(&[item("", "anon", "")], &mut recent, &mut baseline).is_empty());
    }

    #[test]
    fn page_target_choice() {
        let pages = json!([
            {"type":"page","url":"https://example.com","webSocketDebuggerUrl":"ws://x"},
            {"type":"worker","url":"https://channels.weixin.qq.com/x"},
            {"type":"page","url":"https://channels.weixin.qq.com/platform/live/liveBuild","webSocketDebuggerUrl":"ws://y"}
        ]);
        let p = find_page_target(&pages).unwrap();
        assert_eq!(p["webSocketDebuggerUrl"].as_str(), Some("ws://y"));
        assert!(find_page_target(&json!({"a":1})).is_none());
    }

    #[test]
    fn eval_framing_and_reply() {
        let sent = eval_request(7, "1+1");
        let v: Value = serde_json::from_str(&sent).unwrap();
        assert_eq!(v["id"], 7);
        assert_eq!(v["method"], "Runtime.evaluate");
        assert_eq!(v["params"]["expression"], "1+1");

        let reply = json!({"id":7,"result":{"result":{"value":"ok"}}});
        assert_eq!(eval_value(&reply, 7), EvalReply::Val(Some("ok".into())));
        assert_eq!(eval_value(&reply, 8), EvalReply::NotMine);
        let err = json!({"id":7,"error":{"message":"boom"}});
        assert_eq!(eval_value(&err, 7), EvalReply::Val(None));
        let num = json!({"id":7,"result":{"result":{"value":42}}});
        assert_eq!(eval_value(&num, 7), EvalReply::Val(Some("42".into())));
    }
}