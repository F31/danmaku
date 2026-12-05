//! The common event envelope emitted by every connector:
//! `{"platform": <str>, "type": <str>, "data": {...}}` (reader.py:445).
//!
//! Raw `data` is kept as JSON on the envelope; the typed [`Event`] is what the policy
//! pipeline consumes after normalization.

use crate::platform::Platform;
use serde::{Deserialize, Serialize};
use serde_json::Value;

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
