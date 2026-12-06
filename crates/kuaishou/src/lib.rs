//! Kuaishou live danmaku protocol (pure parts): page parsing, protobuf
//! encode/decode, gift catalog. The WS/HTTP lifecycle is in `client.rs`.

pub mod catalog;
pub mod client;
pub mod codec;
pub mod page;

pub use catalog::GiftCatalog;
pub use client::KuaishouClient;
pub use codec::{build_connect, build_heartbeat, parse_barrage, response_type, TYPE_BARRAGE};
pub use page::{extract_stream_id, page_id, parse_ws_info};

#[cfg(test)]
mod tests {
    use super::*;
    use danmaku_core::event::Event;
    use danmaku_proto::{field_bytes, field_varint, first_bytes, pb_fields, PbVal};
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
