//! The common event envelope emitted by every connector:
//! `{"platform": <str>, "type": <str>, "data": {...}}` (reader.py:445).
//!
//! Raw `data` is kept as JSON on the envelope; the typed [`Event`] is what the policy
//! pipeline consumes after normalization.

use crate::platform::Platform;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Envelope {
    pub platform: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub data: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Event {
    Chat {
        nick: String,
        /// Stable per-platform user id (Douyin sec_uid/id, Bilibili uid,
        /// YouTube authorChannelId). None when the platform does not expose one.
        uid: Option<String>,
        content: String,
    },
    Gift {
        nick: String,
        uid: Option<String>,
        item: String,
        num: i64,
        /// Douyin gift value in diamonds.
        diamond: Option<i64>,
        /// Bilibili/YouTube value in yuan.
        price_yuan: Option<f64>,
        /// Douyin combo grouping.
        group_id: Option<String>,
        /// Douyin 1 = combo ended.
        repeat_end: Option<i64>,
        /// YouTube SuperChat / sponsored message text.
        content: Option<String>,
    },
    EnterRoom {
        nick: String,
        uid: Option<String>,
    },
    Follow {
        nick: String,
        uid: Option<String>,
    },
    Like {
        nick: String,
        uid: Option<String>,
        count: i64,
    },
    Subscribe {
        nick: String,
        uid: Option<String>,
        item: String,
        num: i64,
    },
    SuperChat {
        nick: String,
        uid: Option<String>,
        content: String,
        price: f64,
    },
    EndLive,
}

impl Event {
    pub fn uid(&self) -> Option<&str> {
        match self {
            Event::Chat { uid, .. }
            | Event::Gift { uid, .. }
            | Event::EnterRoom { uid, .. }
            | Event::Follow { uid, .. }
            | Event::Like { uid, .. }
            | Event::Subscribe { uid, .. }
            | Event::SuperChat { uid, .. } => uid.as_deref(),
            Event::EndLive => None,
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Event::Chat { .. } => "Chat",
            Event::Gift { .. } => "Gift",
            Event::EnterRoom { .. } => "EnterRoom",
            Event::Follow { .. } => "Follow",
            Event::Like { .. } => "Like",
            Event::Subscribe { .. } => "Subscribe",
            Event::SuperChat { .. } => "SuperChat",
            Event::EndLive => "EndLive",
        }
    }

    pub fn actor(&self) -> Option<Actor> {
        let (nick, uid) = match self {
            Event::Chat { nick, uid, .. }
            | Event::Gift { nick, uid, .. }
            | Event::EnterRoom { nick, uid }
            | Event::Follow { nick, uid }
            | Event::Like { nick, uid, .. }
            | Event::Subscribe { nick, uid, .. }
            | Event::SuperChat { nick, uid, .. } => (nick, uid),
            Event::EndLive => return None,
        };
        Some(Actor {
            nick: nick.clone(),
            uid: uid.clone(),
        })
    }

    /// Kind-specific machine-readable payload. `body` remains display text only.
    pub fn data(&self) -> Value {
        match self {
            Event::Chat { content, .. } => json!({ "content": content }),
            Event::Gift {
                item,
                num,
                diamond,
                price_yuan,
                group_id,
                repeat_end,
                content,
                ..
            } => json!({
                "item": item,
                "count": num,
                "diamond": diamond,
                "price_yuan": price_yuan,
                "group": group_id,
                "repeat_end": repeat_end,
                "content": content,
            }),
            Event::EnterRoom { .. } | Event::Follow { .. } | Event::EndLive => json!({}),
            Event::Like { count, .. } => json!({ "count": count }),
            Event::Subscribe { item, num, .. } => json!({ "item": item, "count": num }),
            Event::SuperChat { content, price, .. } => {
                json!({ "content": content, "price": price })
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomRef {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generation: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Actor {
    pub nick: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uid: Option<String>,
}

/// Stable local event-stream envelope (`v1`). Consumers switch on `kind` and read
/// `data`; `body` is display text, not part of the machine contract.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WireEvent {
    pub v: u8,
    pub id: String,
    pub ts: f64,
    pub platform: String,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub room: Option<RoomRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actor: Option<Actor>,
    pub data: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EventData {
    pub platform: Platform,
    pub event: Event,
}

impl Envelope {
    pub fn new(platform: Platform, kind: impl Into<String>, data: Value) -> Self {
        Envelope {
            platform: platform.as_str().to_string(),
            kind: kind.into(),
            data,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gift_exposes_kind_actor_and_data() {
        let ev = Event::Gift {
            nick: "A".into(),
            uid: Some("u1".into()),
            item: "火箭".into(),
            num: 3,
            diamond: Some(100),
            price_yuan: None,
            group_id: Some("g1".into()),
            repeat_end: Some(1),
            content: None,
        };
        assert_eq!(ev.kind(), "Gift");
        assert_eq!(ev.actor().unwrap().uid.as_deref(), Some("u1"));
        let data = ev.data();
        assert_eq!(data["item"], "火箭");
        assert_eq!(data["count"], 3);
        assert_eq!(data["group"], "g1");
    }

    #[test]
    fn wire_event_is_stable_and_skips_absent_fields() {
        let wire = WireEvent {
            v: 1,
            id: "gift-1".into(),
            ts: 1.5,
            platform: "抖音".into(),
            kind: "Gift".into(),
            room: Some(RoomRef {
                id: "room1".into(),
                generation: Some(2),
            }),
            actor: Some(Actor {
                nick: "A".into(),
                uid: None,
            }),
            data: json!({ "item": "火箭", "count": 1 }),
            settled: Some(true),
            body: None,
        };
        let v = serde_json::to_value(&wire).unwrap();
        assert_eq!(v["v"], 1);
        assert_eq!(v["room"]["generation"], 2);
        assert_eq!(v["settled"], true);
        assert!(v.get("body").is_none());
        assert!(v["actor"].get("uid").is_none());
    }
}
