//! Kuaishou protobuf encode/decode: connect, heartbeat, BARRAGE events.

use crate::catalog::GiftCatalog;
use danmaku_core::event::Event;
use danmaku_proto::{field_bytes, field_string, field_varint, first_bytes, pb_fields, PbVal};

fn lossy(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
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
    const ENTER_WORDS: [&str; 4] = ["进入", "来了", "来到", "进场"];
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

    fn notice(content: &str) -> Vec<u8> {
        let mut user = Vec::new();
        field_string(&mut user, 1, "eid1");
        field_string(&mut user, 2, "小明");
        let mut msg = Vec::new();
        field_bytes(&mut msg, 2, &user);
        field_string(&mut msg, 4, content);
        msg
    }

    #[test]
    fn room_entry_notice_is_enter_room() {
        let ev = parse_notice(&notice("小明进入直播间")).unwrap();
        assert!(matches!(ev, Event::EnterRoom { .. }));
    }

    #[test]
    fn fan_club_join_is_not_room_entry() {
        assert!(parse_notice(&notice("小明加入了粉丝团")).is_none());
    }
}
