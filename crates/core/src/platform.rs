//! Platform identifiers. The wire strings are part of the contract (ADR-004 / RULES):
//! `抖音`, `bilibili`, `YouTube`, `视频号`, `快手`. Bilibili *logs* may also use `B站`.

use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    Douyin,
    Bilibili,
    YouTube,
    WeChat,
    Kuaishou,
}

impl Platform {
    /// Wire string used in event envelopes and the DH bridge payload.
    pub fn as_str(self) -> &'static str {
        match self {
            Platform::Douyin => "抖音",
            Platform::Bilibili => "bilibili",
            Platform::YouTube => "YouTube",
            Platform::WeChat => "视频号",
            Platform::Kuaishou => "快手",
        }
    }

    /// Parse a wire string back to a platform (logos may use `B站` for Bilibili).
    pub fn from_wire(s: &str) -> Option<Platform> {
        match s {
            "抖音" => Some(Platform::Douyin),
            "bilibili" | "B站" => Some(Platform::Bilibili),
            "YouTube" => Some(Platform::YouTube),
            "视频号" => Some(Platform::WeChat),
            "快手" => Some(Platform::Kuaishou),
            _ => None,
        }
    }
}

impl fmt::Display for Platform {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_strings_roundtrip() {
        for p in [
            Platform::Douyin,
            Platform::Bilibili,
            Platform::YouTube,
            Platform::WeChat,
            Platform::Kuaishou,
        ] {
            assert_eq!(Platform::from_wire(p.as_str()), Some(p));
        }
        assert_eq!(Platform::from_wire("B站"), Some(Platform::Bilibili));
        assert_eq!(Platform::Bilibili.as_str(), "bilibili");
        assert_eq!(Platform::from_wire("?"), None);
    }
}
