//! Port of `bilibili_client.py` pure logic: WBI signing, bili_ticket HMAC, the
//! hand-rolled protobuf wire parser (SEND_GIFT_V2 / INTERACT_WORD_V2), the 16-byte
//! WS frame codec + zlib message decode, command→event dispatch, and gift combo
//! aggregation. The HTTP/WS lifecycle is layered on later.

use base64::{engine::general_purpose::STANDARD, Engine as _};
use danmaku_core::event::Event;
use flate2::read::ZlibDecoder;
use hmac::{Hmac, Mac};
use md5::{Digest as _, Md5};
use serde_json::Value;
use sha2::Sha256;
use std::collections::HashMap;
use std::io::Read;

pub const OP_HEARTBEAT: u32 = 2;
pub const OP_HEARTBEAT_REPLY: u32 = 3;
pub const OP_MESSAGE: u32 = 5;
pub const OP_AUTH: u32 = 7;
pub const OP_AUTH_REPLY: u32 = 8;
pub const HEADER_LEN: usize = 16;

const MIXIN_KEY_ENC_TAB: [usize; 64] = [
    46, 47, 18, 2, 53, 8, 23, 32, 15, 50, 10, 31, 58, 3, 45, 35, 27, 43, 5, 49, 33, 9, 42, 19, 29,
    28, 14, 39, 12, 38, 41, 13, 37, 48, 7, 16, 24, 55, 40, 61, 26, 17, 0, 1, 60, 51, 30, 4, 22, 25,
    54, 21, 56, 59, 6, 63, 57, 62, 11, 36, 20, 34, 44, 52,
];

pub fn guard_name(level: i64) -> Option<&'static str> {
    match level {
        1 => Some("总督"),
        2 => Some("提督"),
        3 => Some("舰长"),
        _ => None,
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// WBI mixin key from img/sub keys (first 32 mapped chars).
pub fn mixin_key(img_key: &str, sub_key: &str) -> String {
    let raw = format!("{img_key}{sub_key}");
    let chars: Vec<char> = raw.chars().collect();
    let mapped: String = MIXIN_KEY_ENC_TAB
        .iter()
        .filter(|&&i| i < chars.len())
        .map(|&i| chars[i])
        .collect();
    mapped.chars().take(32).collect()
}

fn pct(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn clean_wbi(v: &str) -> String {
    v.chars()
        .filter(|c| !matches!(c, '!' | '\'' | '(' | ')' | '*'))
        .collect()
}

/// WBI sign: returns filtered params in order, then `wts`, then `w_rid`.
pub fn wbi_sign(params: &[(&str, &str)], mixin: &str, ts: i64) -> Vec<(String, String)> {
    let mut kept: Vec<(String, String)> = params
        .iter()
        .map(|(k, v)| (k.to_string(), clean_wbi(v)))
        .collect();
    let mut with_wts = kept.clone();
    with_wts.push(("wts".to_string(), ts.to_string()));
    let mut sorted = with_wts.clone();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    let qs = sorted
        .iter()
        .map(|(k, v)| format!("{}={}", pct(k), pct(v)))
        .collect::<Vec<_>>()
        .join("&");
    let mut h = Md5::new();
    h.update(qs.as_bytes());
    h.update(mixin.as_bytes());
    let w_rid = hex(&h.finalize());
    kept.push(("wts".to_string(), ts.to_string()));
    kept.push(("w_rid".to_string(), w_rid));
    kept
}

/// Percent-encode and join `k=v` pairs with `&` (for replaying WBI query params).
pub fn encode_query(pairs: &[(String, String)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", pct(k), pct(v)))
        .collect::<Vec<_>>()
        .join("&")
}

pub mod client;

pub use client::BilibiliClient;

/// `GenWebTicket` hexsign: HMAC-SHA256(key="XgwSnGZ1p", "ts{ts}").
pub fn gen_web_ticket_sign(ts: i64) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(b"XgwSnGZ1p").expect("hmac key");
    mac.update(format!("ts{ts}").as_bytes());
    hex(&mac.finalize().into_bytes())
}

// ── protobuf wire format ──

#[derive(Debug, Clone, PartialEq)]
pub enum PbVal {
    Varint(u64),
    Bytes(Vec<u8>),
}

fn read_varint(data: &[u8], i: &mut usize) -> Option<u64> {
    let mut res = 0u64;
    let mut shift = 0u32;
    loop {
        let b = *data.get(*i)?;
        *i += 1;
        res |= ((b & 0x7f) as u64) << shift;
        if b & 0x80 == 0 {
            return Some(res);
        }
        shift += 7;
        if shift >= 64 {
            return None;
        }
    }
}

pub fn pb_fields(data: &[u8]) -> Vec<(u64, u8, PbVal)> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < data.len() {
        let tag = match read_varint(data, &mut i) {
            Some(t) => t,
            None => break,
        };
        let field = tag >> 3;
        let wt = (tag & 7) as u8;
        let val = match wt {
            0 => match read_varint(data, &mut i) {
                Some(v) => PbVal::Varint(v),
                None => break,
            },
            2 => {
                let ln = match read_varint(data, &mut i) {
                    Some(l) => l as usize,
                    None => break,
                };
                if i + ln > data.len() {
                    break;
                }
                let b = data[i..i + ln].to_vec();
                i += ln;
                PbVal::Bytes(b)
            }
            5 => {
                if i + 4 > data.len() {
                    break;
                }
                let b = data[i..i + 4].to_vec();
                i += 4;
                PbVal::Bytes(b)
            }
            1 => {
                if i + 8 > data.len() {
                    break;
                }
                let b = data[i..i + 8].to_vec();
                i += 8;
                PbVal::Bytes(b)
            }
            _ => break,
        };
        out.push((field, wt, val));
    }
    out
}

fn decode_b64(s: &str) -> Result<Vec<u8>, String> {
    let mut t = s.to_string();
    let pad = (4 - t.len() % 4) % 4;
    t.push_str(&"=".repeat(pad));
    STANDARD.decode(t).map_err(|e| e.to_string())
}

fn lossy(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn rstrip_stars(s: &str) -> String {
    s.trim_end_matches(['*', '＊']).to_string()
}

/// `_parse_gift_v2`: sender nick from field 2.
pub fn parse_gift_v2(pb_b64: &str) -> String {
    let raw = match decode_b64(pb_b64) {
        Ok(b) => b,
        Err(_) => return String::new(),
    };
    for (f, wt, v) in pb_fields(&raw) {
        if f == 2 && wt == 2 {
            if let PbVal::Bytes(b) = v {
                return rstrip_stars(&lossy(&b));
            }
        }
    }
    String::new()
}

/// `_parse_interact_v2`: (nick, msg_type, source_room, uid).
pub fn parse_interact_v2(pb_b64: &str) -> (String, i64, i64, Option<String>) {
    let raw = match decode_b64(pb_b64) {
        Ok(b) => b,
        Err(_) => return (String::new(), 0, 0, None),
    };
    let mut uname = String::new();
    let mut real = String::new();
    let mut msg_type = 0i64;
    let mut room = 0i64;
    let mut uid: Option<String> = None;
    for (f, wt, v) in pb_fields(&raw) {
        match (f, wt, v) {
            (1, 0, PbVal::Varint(x)) if x > 0 => uid = Some(x.to_string()),
            (2, 2, PbVal::Bytes(b)) => uname = lossy(&b),
            (5, 0, PbVal::Varint(x)) => msg_type = x as i64,
            (6, 0, PbVal::Varint(x)) => room = x as i64,
            (9, 2, PbVal::Bytes(b)) => {
                for (f2, wt2, v2) in pb_fields(&b) {
                    if f2 == 3 && wt2 == 2 {
                        if let PbVal::Bytes(n) = v2 {
                            real = lossy(&n);
                            break;
                        }
                    }
                }
            }
            _ => {}
        }
    }
    let name = if !real.is_empty() && uname.contains('*') {
        real
    } else if !uname.is_empty() {
        uname
    } else {
        real
    };
    (rstrip_stars(&name), msg_type, room, uid)
}

/// SEND_GIFT_V2 uid (field 1 varint).
pub fn parse_gift_v2_uid(pb_b64: &str) -> Option<String> {
    let raw = decode_b64(pb_b64).ok()?;
    for (f, wt, v) in pb_fields(&raw) {
        if f == 1 && wt == 0 {
            if let PbVal::Varint(x) = v {
                if x > 0 {
                    return Some(x.to_string());
                }
            }
        }
    }
    None
}

// ── WS frame codec ──

pub fn pack(op: u32, body: &[u8], protover: u16, seq: u32) -> Vec<u8> {
    let total = (body.len() + HEADER_LEN) as u32;
    let mut v = Vec::with_capacity(body.len() + HEADER_LEN);
    v.extend_from_slice(&total.to_be_bytes());
    v.extend_from_slice(&(HEADER_LEN as u16).to_be_bytes());
    v.extend_from_slice(&protover.to_be_bytes());
    v.extend_from_slice(&op.to_be_bytes());
    v.extend_from_slice(&seq.to_be_bytes());
    v.extend_from_slice(body);
    v
}

pub fn frame_header(b: &[u8]) -> Option<(u32, u16, u16, u32, u32)> {
    if b.len() < HEADER_LEN {
        return None;
    }
    let u16at = |o: usize| u16::from_be_bytes([b[o], b[o + 1]]);
    let u32at = |o: usize| u32::from_be_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
    Some((u32at(0), u16at(4), u16at(6), u32at(8), u32at(12)))
}

/// `_decode_messages`: op=5 payload → `[(cmd, full message json), ...]`.
pub fn decode_messages(payload: &[u8], protover: u16) -> Vec<(String, Value)> {
    let data: Vec<u8> = if protover == 2 {
        let mut d = ZlibDecoder::new(payload);
        let mut out = Vec::new();
        if d.read_to_end(&mut out).is_err() {
            return Vec::new();
        }
        out
    } else if protover == 0 {
        payload.to_vec()
    } else {
        return Vec::new(); // brotli(3) etc. not supported
    };
    let mut out = Vec::new();
    let mut off = 0usize;
    let n = data.len();
    while off + HEADER_LEN <= n {
        let (total, hl, _pv, _op, _sq) = match frame_header(&data[off..]) {
            Some(h) => h,
            None => break,
        };
        let total = total as usize;
        let hl = hl as usize;
        if total < HEADER_LEN || off + total > n || hl > total {
            break;
        }
        let body = &data[off + hl..off + total];
        off += total;
        let j: Value = match serde_json::from_slice(body) {
            Ok(v) => v,
            Err(_) => continue,
        };
        match j {
            Value::Array(arr) => {
                for item in arr {
                    if item.is_object() {
                        let cmd = item
                            .get("cmd")
                            .and_then(|c| c.as_str())
                            .unwrap_or("")
                            .to_string();
                        out.push((cmd, item));
                    }
                }
            }
            Value::Object(_) => {
                let cmd = j
                    .get("cmd")
                    .and_then(|c| c.as_str())
                    .unwrap_or("")
                    .to_string();
                out.push((cmd, j));
            }
            _ => {}
        }
    }
    out
}

// ── command dispatch ──

fn jstr(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(b)) => (if *b { "True" } else { "False" }).to_string(),
        Some(Value::Number(n)) => n.to_string(),
        Some(_) => String::new(),
    }
}

fn uid_opt(v: Option<&Value>) -> Option<String> {
    let s = jstr(v);
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().map(|f| f != 0.0).unwrap_or(false),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

fn as_i64(v: Option<&Value>, default: i64) -> i64 {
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

fn as_f64(v: Option<&Value>, default: f64) -> f64 {
    match v {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(default),
        Some(Value::String(s)) => s.trim().parse::<f64>().unwrap_or(default),
        Some(Value::Bool(b)) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        _ => default,
    }
}

fn nested(data: &Value, key: &str) -> Value {
    data.get(key).cloned().unwrap_or(Value::Null)
}

/// `_dispatch` → events. Gift commands handled by [`GiftAggregator`] return nothing here
/// except V2 gifts (which the original emits directly with `item:"礼物"`).
pub fn dispatch_command(cmd: &str, data: &Value, room_id: i64) -> Vec<Event> {
    let mut out = Vec::new();
    if cmd.starts_with("DANMU_MSG") {
        let info = data.get("info").and_then(|v| v.as_array());
        let text = info
            .and_then(|a| a.get(1))
            .map(|v| jstr(Some(v)))
            .unwrap_or_default();
        let nick = info
            .and_then(|a| a.get(2))
            .and_then(|v| v.as_array())
            .and_then(|a| a.get(1))
            .map(|v| jstr(Some(v)))
            .unwrap_or_default();
        let uid = uid_opt(
            info.and_then(|a| a.get(2))
                .and_then(|v| v.as_array())
                .and_then(|a| a.first()),
        );
        if !text.is_empty() || !nick.is_empty() {
            out.push(Event::Chat {
                nick,
                uid,
                content: text,
            });
        }
    } else if cmd == "INTERACT_WORD" {
        let d = nested(data, "data");
        let nick = jstr(d.get("uname"));
        let uid = uid_opt(d.get("uid"));
        let mt = as_i64(d.get("msg_type"), 0);
        if mt == 1 && !nick.is_empty() {
            out.push(Event::EnterRoom { nick, uid });
        } else if mt == 2 && !nick.is_empty() {
            out.push(Event::Follow { nick, uid });
        }
    } else if cmd == "LIKE_INFO_V3_CLICK" {
        let d = nested(data, "data");
        let nick = jstr(d.get("uname"));
        if !nick.is_empty() {
            let lc = d.get("like_count");
            let count = if truthy(lc) { as_i64(lc, 1) } else { 1 };
            out.push(Event::Like {
                nick,
                uid: uid_opt(d.get("uid")),
                count,
            });
        }
    } else if cmd == "SEND_GIFT" || cmd == "COMBO_SEND" {
        // aggregated separately
    } else if cmd == "SEND_GIFT_V2"
        || cmd == "COMBO_SEND_V2"
        || (cmd.contains("GIFT") && cmd.contains("V2"))
    {
        let d = nested(data, "data");
        let nick = parse_gift_v2(&jstr(d.get("pb")));
        if !nick.is_empty() {
            out.push(Event::Gift {
                nick,
                uid: parse_gift_v2_uid(&jstr(d.get("pb"))),
                item: "礼物".into(),
                num: 1,
                diamond: None,
                price_yuan: None,
                group_id: None,
                repeat_end: None,
                content: None,
            });
        }
    } else if cmd == "GUARD_BUY" {
        let d = nested(data, "data");
        let nick = jstr(d.get("uname"));
        let item = guard_name(as_i64(d.get("guard_level"), 0))
            .map(|s| s.to_string())
            .unwrap_or_else(|| {
                let g = jstr(d.get("gift_name"));
                if g.is_empty() {
                    "大航海".to_string()
                } else {
                    g
                }
            });
        let num = as_i64(d.get("num"), 1).max(1);
        if !nick.is_empty() {
            out.push(Event::Subscribe {
                nick,
                uid: uid_opt(d.get("uid")),
                item,
                num,
            });
        }
    } else if cmd == "SUPER_CHAT_MESSAGE" {
        let d = nested(data, "data");
        let nick = jstr(d.get("user_info").and_then(|u| u.get("uname")));
        let uid = uid_opt(
            d.get("user_info")
                .and_then(|u| u.get("uid"))
                .or_else(|| d.get("uid")),
        );
        if !nick.is_empty() {
            out.push(Event::SuperChat {
                nick,
                uid,
                content: jstr(d.get("message")),
                price: as_f64(d.get("price"), 0.0),
            });
        }
    } else if cmd == "PREPARING" {
        out.push(Event::EndLive);
    } else if cmd == "INTERACT_WORD_V2" {
        let d = nested(data, "data");
        let (nick, mt, ev_room, uid) = parse_interact_v2(&jstr(d.get("pb")));
        if ev_room != 0 && ev_room != room_id {
            return out;
        }
        if mt == 1 && !nick.is_empty() {
            out.push(Event::EnterRoom { nick, uid });
        } else if mt == 2 && !nick.is_empty() {
            out.push(Event::Follow { nick, uid });
        }
    } else if cmd == "USER_TOAST_MSG" || cmd == "USER_TOAST_MSG_V2" {
        let d = nested(data, "data");
        let mut nick = jstr(d.get("username"));
        if nick.is_empty() {
            nick = jstr(d.get("uname"));
        }
        let unit = d.get("unit");
        if !nick.is_empty() && truthy(unit) {
            let item = jstr(unit);
            let num = as_i64(d.get("num"), 1).max(1);
            out.push(Event::Subscribe {
                nick,
                uid: uid_opt(d.get("uid")),
                item,
                num,
            });
        }
    }
    out
}

// ── gift combo aggregation ──

#[derive(Default)]
pub struct GiftAggregator {
    map: HashMap<String, Agg>,
}

struct Agg {
    name: String,
    uid: Option<String>,
    item: String,
    num: i64,
    price_zi: f64,
    last: f64,
    combo: bool,
}

fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

impl GiftAggregator {
    fn flush_key(&mut self, key: &str) -> Vec<Event> {
        match self.map.remove(key) {
            None => Vec::new(),
            Some(ent) => vec![Event::Gift {
                nick: ent.name,
                uid: ent.uid,
                item: ent.item,
                num: ent.num,
                diamond: None,
                price_yuan: Some(round1(ent.price_zi * ent.num as f64 / 1000.0)),
                group_id: None,
                repeat_end: None,
                content: None,
            }],
        }
    }

    /// `_gift_tick`: feed a SEND_GIFT/COMBO_SEND `data`; non-combo flushes immediately.
    pub fn feed(&mut self, d: &Value, now: f64) -> Vec<Event> {
        let uid = {
            let a = d.get("uid");
            let b = d.get("sender_uin");
            if truthy(a) {
                jstr(a)
            } else if truthy(b) {
                jstr(b)
            } else {
                String::new()
            }
        };
        let uname = jstr(d.get("uname"));
        let gname = jstr(d.get("giftName"));
        let gid = {
            let a = d.get("giftId");
            let b = d.get("gift_id");
            if truthy(a) {
                jstr(a)
            } else if truthy(b) {
                jstr(b)
            } else {
                gname.clone()
            }
        };
        let num = as_i64(d.get("num"), 1).max(1);
        let combo_num = {
            let a = d.get("combo_num");
            let b = d.get("batch_combo_num");
            let v = if truthy(a) {
                as_f64(a, 0.0)
            } else {
                as_f64(b, 0.0)
            };
            v as i64
        };
        let total = num.max(combo_num);
        let combo = truthy(d.get("combo_send")) || truthy(d.get("batch_combo_id")) || combo_num > 1;
        let price_zi = as_f64(d.get("price"), 0.0);
        let uid_val = if uid.is_empty() {
            None
        } else {
            Some(uid.clone())
        };
        let key = format!("{uid}|{gid}");
        match self.map.get_mut(&key) {
            None => {
                self.map.insert(
                    key.clone(),
                    Agg {
                        name: uname,
                        uid: uid_val,
                        item: gname,
                        num: total,
                        price_zi,
                        last: now,
                        combo,
                    },
                );
            }
            Some(ent) => {
                ent.num = ent.num.max(total);
                if !uname.is_empty() {
                    ent.name = uname;
                }
                if !gname.is_empty() {
                    ent.item = gname;
                }
                if price_zi != 0.0 {
                    ent.price_zi = price_zi;
                }
                ent.combo = ent.combo || combo;
                ent.last = now;
            }
        }
        if !combo {
            self.flush_key(&key)
        } else {
            Vec::new()
        }
    }

    /// Flush combos idle for at least `combo_wait` seconds.
    pub fn flush_expired(&mut self, now: f64, combo_wait: f64) -> Vec<Event> {
        let keys: Vec<String> = self
            .map
            .iter()
            .filter(|(_, e)| e.combo && now - e.last >= combo_wait)
            .map(|(k, _)| k.clone())
            .collect();
        let mut out = Vec::new();
        for k in keys {
            out.extend(self.flush_key(&k));
        }
        out
    }

    pub fn flush_all(&mut self) -> Vec<Event> {
        let keys: Vec<String> = self.map.keys().cloned().collect();
        let mut out = Vec::new();
        for k in keys {
            out.extend(self.flush_key(&k));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::ZlibEncoder;
    use flate2::Compression;
    use serde_json::json;
    use std::io::Write;

    fn pb_len(field: u64, bytes: &[u8]) -> Vec<u8> {
        let mut v = Vec::new();
        v.push(((field << 3) | 2) as u8);
        v.push(bytes.len() as u8);
        v.extend_from_slice(bytes);
        v
    }
    fn pb_varint(field: u64, n: u64) -> Vec<u8> {
        let mut v = vec![(field << 3) as u8];
        let mut n = n;
        loop {
            let mut b = (n & 0x7f) as u8;
            n >>= 7;
            if n != 0 {
                b |= 0x80;
            }
            v.push(b);
            if n == 0 {
                break;
            }
        }
        v
    }
    fn b64(bytes: &[u8]) -> String {
        STANDARD.encode(bytes)
    }

    #[test]
    fn wbi_and_ticket_match_reference() {
        let mixin = mixin_key(
            "7cd084941338484aae1ad9425b84077c",
            "4932caff0ff746eab6f01bf08b70ac45",
        );
        assert_eq!(mixin, "ea1db124af3c7062474693fa704f4ff8");
        let signed = wbi_sign(&[("id", "12345"), ("type", "0")], &mixin, 1700000000);
        assert_eq!(signed[0], ("id".to_string(), "12345".to_string()));
        assert_eq!(signed[1], ("type".to_string(), "0".to_string()));
        assert_eq!(signed[2], ("wts".to_string(), "1700000000".to_string()));
        assert_eq!(
            signed[3],
            (
                "w_rid".to_string(),
                "f115e7e37d509eefc9fd5e4808116e87".to_string()
            )
        );
        assert_eq!(
            gen_web_ticket_sign(1700000000),
            "bb79f0d980ffbb51597aa1a3e8b55603025cc1322ac766f4c1a98852e6182514"
        );
    }

    #[test]
    fn protobuf_gift_and_interact() {
        // SEND_GIFT_V2: field2 name
        let mut raw = pb_varint(1, 7); // combo id
        raw.extend(pb_len(2, "张三**".as_bytes()));
        assert_eq!(parse_gift_v2(&b64(&raw)), "张三");

        // INTERACT_WORD_V2: masked uname + field9.3 real name + msg_type 2 + room 100
        let mut sub9 = pb_len(3, "李四".as_bytes());
        sub9 = [pb_varint(1, 42), sub9].concat(); // uid then real name
        let mut interact = pb_len(2, "李*".as_bytes());
        interact.extend(pb_varint(5, 2));
        interact.extend(pb_varint(6, 100));
        interact.extend(pb_len(9, &sub9));
        let (name, mt, room, uid) = parse_interact_v2(&b64(&interact));
        assert_eq!(
            (name.as_str(), mt, room, uid.as_deref()),
            ("李四", 2, 100, None)
        );
    }

    #[test]
    fn frame_pack_and_decode_zlib() {
        let msg = json!({"cmd":"DANMU_MSG","info":[0,"hi",[0,"Ann"]]}).to_string();
        let inner = pack(OP_MESSAGE, msg.as_bytes(), 1, 1);
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&inner).unwrap();
        let compressed = enc.finish().unwrap();

        let outer = pack(OP_MESSAGE, &compressed, 2, 1);
        let (total, hl, pv, op, _seq) = frame_header(&outer).unwrap();
        assert_eq!(
            (total as usize, hl as usize, pv, op),
            (outer.len(), 16, 2, OP_MESSAGE)
        );

        let decoded = decode_messages(&compressed, 2);
        assert_eq!(decoded.len(), 1);
        assert_eq!(decoded[0].0, "DANMU_MSG");
        // brotli/unknown protover -> nothing
        assert!(decode_messages(&compressed, 3).is_empty());
    }

    #[test]
    fn dispatch_various_commands() {
        let chat = json!({"cmd":"DANMU_MSG","info":[0,"hi",[0,"Ann"]]});
        assert_eq!(
            dispatch_command("DANMU_MSG", &chat, 1),
            vec![Event::Chat {
                nick: "Ann".into(),
                uid: Some("0".into()),
                content: "hi".into()
            }]
        );
        let guard = json!({"cmd":"GUARD_BUY","data":{"uname":"A","guard_level":3,"num":1}});
        assert_eq!(
            dispatch_command("GUARD_BUY", &guard, 1),
            vec![Event::Subscribe {
                nick: "A".into(),
                uid: None,
                item: "舰长".into(),
                num: 1
            }]
        );
        let sc = json!({"cmd":"SUPER_CHAT_MESSAGE","data":{"user_info":{"uname":"S"},"message":"yo","price":30}});
        assert_eq!(
            dispatch_command("SUPER_CHAT_MESSAGE", &sc, 1),
            vec![Event::SuperChat {
                nick: "S".into(),
                uid: None,
                content: "yo".into(),
                price: 30.0
            }]
        );
        assert_eq!(
            dispatch_command("PREPARING", &json!({}), 1),
            vec![Event::EndLive]
        );
        // INTERACT_WORD_V2 from another room is dropped
        let mut interact = pb_len(2, "X".as_bytes());
        interact.extend(pb_varint(5, 1));
        interact.extend(pb_varint(6, 999));
        let v2 = json!({"cmd":"INTERACT_WORD_V2","data":{"pb": b64(&interact)}});
        assert!(dispatch_command("INTERACT_WORD_V2", &v2, 123).is_empty());
        assert_eq!(
            dispatch_command("INTERACT_WORD_V2", &v2, 999),
            vec![Event::EnterRoom {
                nick: "X".into(),
                uid: None
            }]
        );
    }

    #[test]
    fn gift_aggregation_combo_and_value() {
        let mut agg = GiftAggregator::default();
        // non-combo flushes immediately: 500 zi * 2 / 1000 = 1.0 yuan
        let d = json!({"uid":1,"uname":"A","giftName":"花","giftId":9,"num":2,"price":500});
        let ev = agg.feed(&d, 100.0);
        match &ev[0] {
            Event::Gift {
                nick,
                uid,
                item,
                num,
                price_yuan,
                ..
            } => {
                assert_eq!(nick, "A");
                assert_eq!(uid.as_deref(), Some("1"));
                assert_eq!(item, "花");
                assert_eq!(*num, 2);
                assert_eq!(*price_yuan, Some(1.0));
            }
            other => panic!("{other:?}"),
        }
        // combo stays until flush_expired
        let c = json!({"uid":1,"uname":"A","giftName":"花","giftId":9,"num":3,"combo_num":5,"price":500,"combo_send":true});
        assert!(agg.feed(&c, 200.0).is_empty());
        assert!(agg.flush_expired(200.5, 1.5).is_empty());
        let flushed = agg.flush_expired(202.0, 1.5);
        match &flushed[0] {
            Event::Gift {
                num, price_yuan, ..
            } => {
                assert_eq!(*num, 5);
                assert_eq!(*price_yuan, Some(2.5)); // 500*5/1000
            }
            other => panic!("{other:?}"),
        }
    }
}
