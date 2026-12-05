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
        content: String,
    },
    Gift {
        nick: String,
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
    },
    Follow {
        nick: String,
    },
    Like {
        nick: String,
        count: i64,
    },
    Subscribe {
        nick: String,
        item: String,
        num: i64,
    },
    SuperChat {
        nick: String,
        content: String,
        price: f64,
    },
    EndLive,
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
