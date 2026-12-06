//! giftId → name/value catalog from Kuaishou's public gift APIs.

use std::collections::HashMap;

/// giftId → name (from `/live_api/emoji/allgifts`) and optional value
/// (from `/live_api/emoji/gift-list`). Names are public; values may be absent
/// without a logged-in panel.
#[derive(Debug, Default, Clone)]
pub struct GiftCatalog {
    names: HashMap<u64, String>,
    values: HashMap<u64, i64>,
}

impl GiftCatalog {
    pub fn insert(&mut self, id: u64, name: Option<String>, value: Option<i64>) {
        if id == 0 {
            return;
        }
        if let Some(n) = name {
            if !n.is_empty() {
                self.names.insert(id, n);
            }
        }
        if let Some(v) = value {
            self.values.insert(id, v);
        }
    }
    pub fn name(&self, id: u64) -> Option<&str> {
        self.names.get(&id).map(|s| s.as_str())
    }
    pub fn value(&self, id: u64) -> Option<i64> {
        self.values.get(&id).copied()
    }
    pub fn len(&self) -> usize {
        self.names.len()
    }
    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    /// `{"data": {"<giftId>": {"giftName": "..."}}}` from `/live_api/emoji/allgifts`.
    pub fn merge_allgifts(&mut self, v: &serde_json::Value) {
        let Some(d) = v.get("data").and_then(|x| x.as_object()) else {
            return;
        };
        for (k, g) in d {
            let Ok(id) = k.parse::<u64>() else { continue };
            let name = g
                .get("giftName")
                .and_then(|x| x.as_str())
                .map(|s| s.to_string());
            self.insert(id, name, None);
        }
    }

    /// `{"data": {"gifts": [{"id"/"giftId", "name"/"giftName", price...}]}}`
    /// from `/live_api/emoji/gift-list?liveStreamId=...`.
    pub fn merge_gift_list(&mut self, v: &serde_json::Value) {
        let gifts = v
            .get("data")
            .and_then(|d| d.get("gifts"))
            .and_then(|a| a.as_array());
        let Some(gifts) = gifts else { return };
        for g in gifts {
            let id = g.get("id").or_else(|| g.get("giftId")).and_then(int_value);
            let Some(id) = id else { continue };
            if id < 0 {
                continue;
            }
            let id = id as u64;
            let name = g
                .get("name")
                .or_else(|| g.get("giftName"))
                .and_then(|x| x.as_str())
                .map(|s| s.to_string());
            let value = [
                "price", "diamond", "coin", "cost", "amount", "kb", "ksCoin", "value",
            ]
            .iter()
            .find_map(|k| g.get(k).and_then(int_value));
            self.insert(id, name, value);
        }
    }
}

fn int_value(v: &serde_json::Value) -> Option<i64> {
    match v {
        serde_json::Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        serde_json::Value::String(s) => s.trim().parse::<f64>().ok().map(|f| f as i64),
        _ => None,
    }
}
