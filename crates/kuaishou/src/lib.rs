//! Kuaishou live danmaku protocol (pure parts): page stream-id extraction,
//! GraphQL token/WS-URL parsing, protobuf encode (connect/heartbeat) and decode
//! (comment / like), plus `page_id` generation. The WS/HTTP lifecycle is in
//! `client.rs`.
//!
//! Protocol reference: live.kuaishou.com page + `WebSocketInfoQuery` GraphQL,
//! binary protobuf frames (`Barrage`, `BarrageContent`, `BarrageMessage`).

pub mod client;

pub use client::KuaishouClient;

use danmaku_core::event::Event;
use rand::Rng;
use serde_json::Value;
use std::collections::HashMap;

// ── protobuf wire helpers ──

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

fn put_varint(out: &mut Vec<u8>, mut n: u64) {
    loop {
        let mut b = (n & 0x7f) as u8;
        n >>= 7;
        if n != 0 {
            b |= 0x80;
        }
        out.push(b);
        if n == 0 {
            break;
        }
    }
}

fn field_varint(out: &mut Vec<u8>, field: u64, n: u64) {
    put_varint(out, field << 3);
    put_varint(out, n);
}

fn field_bytes(out: &mut Vec<u8>, field: u64, bytes: &[u8]) {
    put_varint(out, (field << 3) | 2);
    put_varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

fn field_string(out: &mut Vec<u8>, field: u64, s: &str) {
    field_bytes(out, field, s.as_bytes());
}

fn lossy(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn first_bytes(fields: Vec<(u64, u8, PbVal)>, want: u64) -> Option<Vec<u8>> {
    fields.into_iter().find_map(|(f, _, v)| {
        if f == want {
            if let PbVal::Bytes(b) = v {
                return Some(b);
            }
        }
        None
    })
}

// ── page / GraphQL ──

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

/// Connect request: `{status:200, params:{token, live_id, page_id}}`.
pub fn build_connect(token: &str, live_id: &str, page_id: &str) -> Vec<u8> {
    let mut params = Vec::new();
    field_string(&mut params, 1, token);
    field_string(&mut params, 2, live_id);
    field_string(&mut params, 7, page_id);
    let mut req = Vec::new();
    field_varint(&mut req, 1, 200);
    field_bytes(&mut req, 3, &params);
    req
}

/// Heartbeat: `{status:1, params:{timestamp_ms}}`.
pub fn build_heartbeat(ts_ms: u64) -> Vec<u8> {
    let mut params = Vec::new();
    field_varint(&mut params, 1, ts_ms);
    let mut req = Vec::new();
    field_varint(&mut req, 1, 1);
    field_bytes(&mut req, 3, &params);
    req
}

/// Top-level `ResponseCommon.barrage_type` (field 1 varint).
pub fn response_type(data: &[u8]) -> Option<u64> {
    pb_fields(data).into_iter().find_map(|(f, wt, v)| {
        if f == 1 && wt == 0 {
            if let PbVal::Varint(n) = v {
                return Some(n);
            }
        }
        None
    })
}

pub const TYPE_BARRAGE: u64 = 310;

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

/// Decode a `BARRAGE` (310) frame into comment/like events.
pub fn parse_barrage(data: &[u8], catalog: Option<&GiftCatalog>) -> Vec<Event> {
    let mut out = Vec::new();
    let content = match first_bytes(pb_fields(data), 3) {
        Some(c) => c,
        None => return out,
    };
    for (field, wt, val) in pb_fields(&content) {
        if wt != 2 {
            continue;
        }
        let PbVal::Bytes(msg) = val else { continue };
        match field {
            5 => {
                if let Some(ev) = parse_message(&msg) {
                    out.push(ev);
                }
            }
            8 => {
                if let Some(ev) = parse_like_feed(&msg) {
                    out.push(ev);
                }
            }
            9 => {
                if let Some(ev) = parse_gift(&msg, catalog) {
                    out.push(ev);
                }
            }
            11 => {
                if let Some(ev) = parse_notice(&msg) {
                    out.push(ev);
                }
            }
            _ => {}
        }
    }
    out
}

/// `(nick, principalId)` from an `Audience`/`User` message.
fn parse_user(bytes: &[u8]) -> (String, String) {
    let mut nick = String::new();
    let mut eid = String::new();
    for (f, _, v) in pb_fields(bytes) {
        match (f, v) {
            (1, PbVal::Bytes(b)) => eid = lossy(&b),
            (2, PbVal::Bytes(b)) => nick = lossy(&b),
            _ => {}
        }
    }
    (nick, eid)
}

fn uid_of(eid: String) -> Option<String> {
    if eid.is_empty() {
        None
    } else {
        Some(eid)
    }
}

/// Feed field 8: per-user "like".
fn parse_like_feed(msg: &[u8]) -> Option<Event> {
    for (f, wt, v) in pb_fields(msg) {
        if f == 2 && wt == 2 {
            if let PbVal::Bytes(user) = v {
                let (nick, eid) = parse_user(&user);
                if !nick.is_empty() {
                    return Some(Event::Like {
                        nick,
                        uid: uid_of(eid),
                        count: 1,
                    });
                }
            }
        }
    }
    None
}

/// Feed field 9: gift. The protocol only exposes `giftId` (no name/value).
fn parse_gift(msg: &[u8], catalog: Option<&GiftCatalog>) -> Option<Event> {
    let mut nick = String::new();
    let mut eid = String::new();
    let mut gift_id = 0u64;
    let mut merge_key = String::new();
    let mut batch_size = 0u64;
    let mut combo_count = 0u64;
    for (f, wt, v) in pb_fields(msg) {
        match (f, wt, v) {
            (2, 2, PbVal::Bytes(user)) => {
                let (n, e) = parse_user(&user);
                nick = n;
                eid = e;
            }
            (4, 0, PbVal::Varint(x)) => gift_id = x,
            (6, 2, PbVal::Bytes(b)) => merge_key = lossy(&b),
            (7, 0, PbVal::Varint(x)) => batch_size = x,
            (8, 0, PbVal::Varint(x)) => combo_count = x,
            _ => {}
        }
    }
    if nick.is_empty() {
        return None;
    }
    let num = batch_size.max(combo_count).max(1) as i64;
    let gift_id_u = gift_id;
    let item = catalog
        .and_then(|c| c.name(gift_id_u))
        .map(|s| s.to_string())
        .unwrap_or_else(|| {
            if gift_id_u == 0 {
                "礼物".to_string()
            } else {
                format!("礼物#{gift_id_u}")
            }
        });
    let value = catalog.and_then(|c| c.value(gift_id_u));
    Some(Event::Gift {
        nick,
        uid: uid_of(eid),
        item,
        num,
        diamond: value,
        price_yuan: None,
        group_id: if merge_key.is_empty() {
            None
        } else {
            Some(merge_key)
        },
        repeat_end: None,
        content: None,
    })
}

/// Feed field 11: system notice. Kuaishou has no dedicated "viewer entered"
/// message; an enter is inferred from the notice text keywords.
fn parse_notice(msg: &[u8]) -> Option<Event> {
    let mut nick = String::new();
    let mut eid = String::new();
    let mut content = String::new();
    for (f, wt, v) in pb_fields(msg) {
        match (f, wt, v) {
            (2, 2, PbVal::Bytes(user)) => {
                let (n, e) = parse_user(&user);
                nick = n;
                eid = e;
            }
            (4, 2, PbVal::Bytes(b)) => content = lossy(&b),
            _ => {}
        }
    }
    if nick.is_empty() || content.is_empty() {
        return None;
    }
    const ENTER_WORDS: [&str; 5] = ["进入", "来了", "来到", "加入", "进场"];
    if !ENTER_WORDS.iter().any(|w| content.contains(w)) {
        return None;
    }
    Some(Event::EnterRoom {
        nick,
        uid: uid_of(eid),
    })
}

fn parse_message(msg: &[u8]) -> Option<Event> {
    let mut nick = String::new();
    let mut eid = String::new();
    let mut content = String::new();
    let mut ctype = 0u64;
    for (f, wt, v) in pb_fields(msg) {
        match (f, wt, v) {
            (2, 2, PbVal::Bytes(a)) => {
                for (f2, _, v2) in pb_fields(&a) {
                    match (f2, v2) {
                        (1, PbVal::Bytes(b)) => eid = lossy(&b),
                        (2, PbVal::Bytes(b)) => nick = lossy(&b),
                        _ => {}
                    }
                }
            }
            (3, 2, PbVal::Bytes(b)) => content = lossy(&b),
            (7, 0, PbVal::Varint(x)) => ctype = x,
            _ => {}
        }
    }
    let uid = uid_of(eid);
    // Two protocol variants exist: one carries content_type (1 comment, 2 like),
    // another omits it and just has content. Treat a non-empty body as a comment.
    if ctype == 2 || (ctype == 0 && content.trim().is_empty()) {
        if nick.is_empty() {
            None
        } else {
            Some(Event::Like {
                nick,
                uid,
                count: 1,
            })
        }
    } else {
        let content = content.trim().to_string();
        if nick.is_empty() || content.is_empty() {
            None
        } else {
            Some(Event::Chat { nick, uid, content })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn pb_len(field: u64, bytes: &[u8]) -> Vec<u8> {
        let mut v = Vec::new();
        field_bytes(&mut v, field, bytes);
        v
    }
    fn pb_int(field: u64, n: u64) -> Vec<u8> {
        let mut v = Vec::new();
        field_varint(&mut v, field, n);
        v
    }
    fn message(name: &str, eid: &str, content: &str, ctype: u64) -> Vec<u8> {
        let mut audience = pb_len(2, name.as_bytes());
        audience.extend(pb_len(1, eid.as_bytes()));
        let mut m = pb_len(2, &audience);
        m.extend(pb_len(3, content.as_bytes()));
        m.extend(pb_int(7, ctype));
        m
    }

    #[test]
    fn stream_id_and_ws_info() {
        let html = r#"<div live-stream-id="abc123xyz"></div>"#;
        assert_eq!(extract_stream_id(html).as_deref(), Some("abc123xyz"));
        let json_html = r#"{"liveStreamId":"jsonid"}"#;
        assert_eq!(extract_stream_id(json_html).as_deref(), Some("jsonid"));
        assert!(extract_stream_id("<html></html>").is_none());

        let v =
            json!({"data":{"webSocketInfo":{"token":"tk","webSocketUrls":["wss://ws.example/x"]}}});
        assert_eq!(
            parse_ws_info(&v),
            Some(("tk".to_string(), "wss://ws.example/x".to_string()))
        );
    }

    #[test]
    fn connect_and_heartbeat_encoding() {
        let c = build_connect("tok", "stream1", "page_1");
        let common = pb_fields(&c);
        assert_eq!(common[0].0, 1);
        assert_eq!(common[0].2, PbVal::Varint(200));
        let params = first_bytes(common, 3).unwrap();
        let fields = pb_fields(&params);
        assert_eq!(first_bytes(fields.clone(), 1), Some(b"tok".to_vec()));
        assert_eq!(first_bytes(fields, 2), Some(b"stream1".to_vec()));

        let hb = build_heartbeat(1700000000000);
        let fields = pb_fields(&hb);
        assert_eq!(fields[0].2, PbVal::Varint(1));
        let p = first_bytes(fields, 3).unwrap();
        assert_eq!(pb_fields(&p)[0].2, PbVal::Varint(1700000000000));
    }

    #[test]
    fn barrage_comment_and_like() {
        let chat = message("小歪", "eid1", "我都忘了", 1);
        let like = message("点赞的人", "eid2", "", 2);
        let mut content = Vec::new();
        content.extend(pb_len(1, b"4772")); // audience_num (ignored)
        content.extend(pb_len(5, &chat));
        content.extend(pb_len(5, &like));
        let mut barrage = pb_int(1, TYPE_BARRAGE);
        barrage.extend(pb_len(3, &content));

        let events = parse_barrage(&barrage, None);
        // system notice with enter keyword -> EnterRoom
        let mut user4 = pb_len(1, b"e4");
        user4.extend(pb_len(2, "丁".as_bytes()));
        let mut notice = pb_len(2, &user4);
        notice.extend(pb_len(4, "欢迎 丁 进入直播间".as_bytes()));
        let mut content2 = Vec::new();
        content2.extend(pb_len(11, &notice));
        let mut barrage2 = pb_int(1, TYPE_BARRAGE);
        barrage2.extend(pb_len(3, &content2));
        assert_eq!(
            parse_barrage(&barrage2, None),
            vec![Event::EnterRoom {
                nick: "丁".into(),
                uid: Some("e4".into())
            }]
        );

        assert_eq!(
            events,
            vec![
                Event::Chat {
                    nick: "小歪".into(),
                    uid: Some("eid1".into()),
                    content: "我都忘了".into()
                },
                Event::Like {
                    nick: "点赞的人".into(),
                    uid: Some("eid2".into()),
                    count: 1
                },
            ]
        );
        // Non-barraga frame shape yields nothing useful.
        assert!(parse_barrage(&pb_int(1, 300), None).is_empty());
    }

    #[test]
    fn feed_comment_like_gift_variants() {
        // user message {1: principalId, 2: userName}
        let user = |name: &str, eid: &str| {
            let mut u = pb_len(1, eid.as_bytes());
            u.extend(pb_len(2, name.as_bytes()));
            u
        };
        // comment without content_type (dlb-shy/danmu schema)
        let mut comment = pb_len(2, &user("甲", "e1"));
        comment.extend(pb_len(3, "你好".as_bytes()));
        // like feed: field 8 {2: user}
        let like_feed = pb_len(2, &user("乙", "e2"));
        // gift: {2:user, 4:giftId, 6:mergeKey, 7:batchSize, 8:comboCount}
        let mut gift = pb_len(2, &user("丙", "e3"));
        gift.extend(pb_int(4, 11));
        gift.extend(pb_len(6, b"mk1"));
        gift.extend(pb_int(7, 2));
        gift.extend(pb_int(8, 5));

        let mut content = Vec::new();
        content.extend(pb_len(5, &comment));
        content.extend(pb_len(8, &like_feed));
        content.extend(pb_len(9, &gift));
        let mut barrage = pb_int(1, TYPE_BARRAGE);
        barrage.extend(pb_len(3, &content));

        let mut catalog = GiftCatalog::default();
        catalog.merge_allgifts(&json!({"data":{"11":{"giftName":"火箭"}}}));
        catalog.merge_gift_list(&json!({"data":{"gifts":[{"id":11,"price":520}]}}));
        let events = parse_barrage(&barrage, Some(&catalog));
        assert_eq!(
            events,
            vec![
                Event::Chat {
                    nick: "甲".into(),
                    uid: Some("e1".into()),
                    content: "你好".into()
                },
                Event::Like {
                    nick: "乙".into(),
                    uid: Some("e2".into()),
                    count: 1
                },
                Event::Gift {
                    nick: "丙".into(),
                    uid: Some("e3".into()),
                    item: "火箭".into(),
                    num: 5,
                    diamond: Some(520),
                    price_yuan: None,
                    group_id: Some("mk1".into()),
                    repeat_end: None,
                    content: None
                },
            ]
        );
    }

    #[test]
    fn response_type_decoding() {
        assert_eq!(response_type(&pb_int(1, TYPE_BARRAGE)), Some(TYPE_BARRAGE));
        assert_eq!(response_type(&[]), None);
    }
}
