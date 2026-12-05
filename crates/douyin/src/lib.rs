//! Port of `douyin_client.py` message normalization (lines 203-273) plus the URL /
//! status helpers. The WebSocket/生命周期 loop is wired on top of `danmaku-ws` and is
//! not part of this pure module.

pub mod client;

pub use client::{ensure_service, DouyinClient};

use danmaku_core::event::Event;
use serde_json::Value;

#[derive(Debug, PartialEq)]
pub enum Parsed {
    Event(Event),
    System {
        code: String,
        message: String,
        live_name: String,
    },
    Ignored,
}

/// Python `int(v)` semantics: numbers truncate, numeric strings parse (trimmed),
/// bools are 0/1, anything else falls back to `default`.
pub fn as_int(v: Option<&Value>, default: i64) -> i64 {
    match v {
        Some(Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f.trunc() as i64))
            .unwrap_or(default),
        Some(Value::String(s)) => s.trim().parse::<i64>().unwrap_or(default),
        Some(Value::Bool(b)) => {
            if *b {
                1
            } else {
                0
            }
        }
        _ => default,
    }
}

fn str_field(v: Option<&Value>) -> String {
    v.and_then(|x| x.as_str()).unwrap_or("").to_string()
}

/// Stable user id: prefer `user.sec_uid` (global), else numeric `user.id`.
fn user_uid(user: &Value) -> Option<String> {
    if let Some(s) = user.get("sec_uid").and_then(|v| v.as_str()) {
        if !s.is_empty() {
            return Some(s.to_string());
        }
    }
    match user.get("id") {
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    }
}

/// `str(data.get("groupId") or "")`.
fn group_id_str(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(b)) => (if *b { "True" } else { "False" }).to_string(),
        Some(Value::Number(n)) => n.to_string(),
        Some(_) => String::new(),
    }
}

/// Normalize one collector message (already parsed JSON).
pub fn parse_message(data: &Value) -> Parsed {
    if data.get("type").and_then(|v| v.as_str()) == Some("system") {
        return Parsed::System {
            code: str_field(data.get("code")),
            message: str_field(data.get("message")),
            live_name: str_field(data.get("live_name")),
        };
    }
    let method = data.get("method").and_then(|v| v.as_str()).unwrap_or("");
    let nick = data
        .get("user")
        .and_then(|u| u.get("nickname"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let uid = data.get("user").and_then(user_uid);

    match method {
        "WebcastChatMessage" => Parsed::Event(Event::Chat {
            nick,
            uid,
            content: str_field(data.get("content")),
        }),
        "WebcastGiftMessage" => Parsed::Event(parse_gift(data, &nick)),
        "WebcastBindingGiftMessage" => match data.get("msg") {
            Some(inner) if inner.is_object() && !inner.as_object().unwrap().is_empty() => {
                let inner_nick = inner
                    .get("user")
                    .and_then(|u| u.get("nickname"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| nick.clone());
                Parsed::Event(parse_gift(inner, &inner_nick))
            }
            _ => Parsed::Ignored,
        },
        "WebcastLightGiftMessage" => {
            if data.get("gift").is_some() || data.get("user").is_some() {
                Parsed::Event(parse_gift(data, &nick))
            } else {
                Parsed::Ignored
            }
        }
        "WebcastMemberMessage" => {
            if as_int(data.get("action"), 0) == 1 && !nick.is_empty() {
                Parsed::Event(Event::EnterRoom { nick, uid })
            } else {
                Parsed::Ignored
            }
        }
        "WebcastSocialMessage" => {
            if as_int(data.get("action"), 0) == 1 && !nick.is_empty() {
                Parsed::Event(Event::Follow { nick, uid })
            } else {
                Parsed::Ignored
            }
        }
        "WebcastLikeMessage" => {
            if nick.is_empty() {
                Parsed::Ignored
            } else {
                Parsed::Event(Event::Like {
                    nick,
                    uid,
                    count: as_int(data.get("count"), 1).max(1),
                })
            }
        }
        _ => Parsed::Ignored,
    }
}

fn parse_gift(data: &Value, nick: &str) -> Event {
    let count = [
        "repeatCount",
        "comboCount",
        "totalCount",
        "count",
        "groupCount",
    ]
    .iter()
    .map(|k| as_int(data.get(k), 0))
    .max()
    .unwrap_or(0)
    .max(1);
    let gift = data.get("gift");
    Event::Gift {
        nick: nick.to_string(),
        uid: data.get("user").and_then(user_uid),
        item: gift
            .and_then(|g| g.get("name"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        num: count,
        diamond: Some(as_int(gift.and_then(|g| g.get("diamondCount")), 0)),
        price_yuan: None,
        group_id: Some(group_id_str(data.get("groupId"))),
        repeat_end: Some(as_int(data.get("repeatEnd"), 0)),
        content: None,
    }
}

/// WebSocket URL for the local collector: `<ws_base>/ws/<room_id>`.
pub fn ws_url(ws_base: &str, room_id: &str) -> String {
    format!("{}/ws/{}", ws_base.trim_end_matches('/'), room_id)
}

/// The collector's HTTP base derived from the ws base (reader-side convention).
pub fn http_base(ws_base: &str) -> String {
    let b = ws_base.trim_end_matches('/');
    if let Some(rest) = b.strip_prefix("ws://") {
        format!("http://{rest}")
    } else if let Some(rest) = b.strip_prefix("wss://") {
        format!("https://{rest}")
    } else {
        b.to_string()
    }
}

/// Parse the `/status` payload: `(is_live, live_name)`.
pub fn parse_status(v: &Value) -> (bool, String) {
    let d = v.get("data");
    let live = d
        .and_then(|d| d.get("is_live"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let name = d
        .and_then(|d| d.get("live_name"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    (live, name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn chat() {
        let p = parse_message(&json!({
            "method": "WebcastChatMessage",
            "user": {"nickname": "阿糖"},
            "content": "你好"
        }));
        assert_eq!(
            p,
            Parsed::Event(Event::Chat {
                nick: "阿糖".into(),
                uid: None,
                content: "你好".into()
            })
        );
    }

    #[test]
    fn gift_takes_max_count_and_fields() {
        let p = parse_message(&json!({
            "method": "WebcastGiftMessage",
            "user": {"nickname": "bo"},
            "gift": {"name": "小心心", "diamondCount": 2},
            "repeatCount": 1, "comboCount": 5, "totalCount": 3,
            "groupId": 42, "repeatEnd": 1
        }));
        assert_eq!(
            p,
            Parsed::Event(Event::Gift {
                nick: "bo".into(),
                uid: None,
                item: "小心心".into(),
                num: 5,
                diamond: Some(2),
                price_yuan: None,
                group_id: Some("42".into()),
                repeat_end: Some(1),
                content: None,
            })
        );
    }

    #[test]
    fn gift_defaults_count_to_one() {
        let p = parse_message(&json!({
            "method": "WebcastGiftMessage",
            "user": {"nickname": "bo"},
            "gift": {"name": "x"}
        }));
        match p {
            Parsed::Event(Event::Gift { num, group_id, .. }) => {
                assert_eq!(num, 1);
                assert_eq!(group_id, Some(String::new()));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn binding_gift_uses_inner_msg_and_nick() {
        let p = parse_message(&json!({
            "method": "WebcastBindingGiftMessage",
            "user": {"nickname": "outer"},
            "msg": {
                "user": {"nickname": "inner"},
                "gift": {"name": "玫瑰", "diamondCount": 9},
                "groupCount": 4
            }
        }));
        match p {
            Parsed::Event(Event::Gift {
                nick, item, num, ..
            }) => {
                assert_eq!(nick, "inner");
                assert_eq!(item, "玫瑰");
                assert_eq!(num, 4);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn member_social_like() {
        assert_eq!(
            parse_message(
                &json!({"method":"WebcastMemberMessage","action":1,"user":{"nickname":"a"}})
            ),
            Parsed::Event(Event::EnterRoom {
                nick: "a".into(),
                uid: None
            })
        );
        assert_eq!(
            parse_message(
                &json!({"method":"WebcastMemberMessage","action":2,"user":{"nickname":"a"}})
            ),
            Parsed::Ignored
        );
        assert_eq!(
            parse_message(
                &json!({"method":"WebcastSocialMessage","action":1,"user":{"nickname":"a"}})
            ),
            Parsed::Event(Event::Follow {
                nick: "a".into(),
                uid: None
            })
        );
        assert_eq!(
            parse_message(
                &json!({"method":"WebcastLikeMessage","count":0,"user":{"nickname":"a"}})
            ),
            Parsed::Event(Event::Like {
                nick: "a".into(),
                uid: None,
                count: 1
            })
        );
    }

    #[test]
    fn uid_prefers_sec_uid_then_id() {
        let p = parse_message(&json!({
            "method": "WebcastChatMessage",
            "user": {"nickname": "A", "sec_uid": "SEC123", "id": 42},
            "content": "hi"
        }));
        match p {
            Parsed::Event(Event::Chat { uid, .. }) => assert_eq!(uid.as_deref(), Some("SEC123")),
            other => panic!("{other:?}"),
        }
        let p = parse_message(&json!({
            "method": "WebcastChatMessage",
            "user": {"nickname": "A", "id": 42},
            "content": "hi"
        }));
        match p {
            Parsed::Event(Event::Chat { uid, .. }) => assert_eq!(uid.as_deref(), Some("42")),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn system_and_ignored() {
        assert_eq!(
            parse_message(
                &json!({"type":"system","code":"ROOM_ONLINE","message":"go","live_name":"主播"})
            ),
            Parsed::System {
                code: "ROOM_ONLINE".into(),
                message: "go".into(),
                live_name: "主播".into()
            }
        );
        assert_eq!(
            parse_message(&json!({"method":"WebcastRoomStatsMessage"})),
            Parsed::Ignored
        );
    }

    #[test]
    fn as_int_semantics() {
        assert_eq!(as_int(Some(&json!(12)), 0), 12);
        assert_eq!(as_int(Some(&json!(12.9)), 0), 12);
        assert_eq!(as_int(Some(&json!(" 7 ")), 0), 7);
        assert_eq!(as_int(Some(&json!("x")), -1), -1);
        assert_eq!(as_int(Some(&json!(true)), 0), 1);
        assert_eq!(as_int(None, 5), 5);
    }

    #[test]
    fn url_and_status_helpers() {
        assert_eq!(
            ws_url("ws://127.0.0.1:1089/", "42"),
            "ws://127.0.0.1:1089/ws/42"
        );
        assert_eq!(http_base("ws://127.0.0.1:1089"), "http://127.0.0.1:1089");
        assert_eq!(http_base("wss://h:443/x"), "https://h:443/x");
        let (live, name) = parse_status(&json!({"data":{"is_live":true,"live_name":"主播"}}));
        assert!(live);
        assert_eq!(name, "主播");
        assert!(!parse_status(&json!({})).0);
    }
}
