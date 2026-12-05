# Bilibili live protocol (for the port)

Source of truth: `bilibili_client.py`. Pure logic already ported in
`crates/bilibili/src/lib.rs` (5 tests). This note captures the moving parts for the
HTTP/WS lifecycle still to port. Reference values verified against Python.

## Endpoints
- `room_init`: `GET https://api.live.bilibili.com/room/v1/Room/room_init?id=<input>` →
  `data.room_id`, `data.live_status` (1 live, 0 offline).
- `nav`: `GET https://api.bilibili.com/x/web-interface/nav` (Cookie) → `data.mid` if
  `isLogin`; else uid 0. Cached 5 min. Auth uid must match the token source.
- buvid: GET `https://www.bilibili.com/` with UA, keep cookies (buvid3/b_nut).
- `GenWebTicket`: `POST https://api.bilibili.com/bapis/bilibili.api.ticket.v1.Ticket/GenWebTicket?key_id=ec02&hexsign=<hmac>&context%5Bts%5D=<ts>&csrf=`
  hexsign = HMAC-SHA256(key=b"XgwSnGZ1p", "ts<ts>") hex. Response `data.ticket`,
  `data.nav.img/sub` (fallback: nav `wbi_img`). Cache ~2 days.
- `getDanmuInfo`: `GET https://api.live.bilibili.com/xlive/web-room/v1/index/getDanmuInfo?<WBI>`
  signed `id=<room>,type=0` + wts/w_rid. Returns `token`, `host_list` (host, wss_port).

## WBI
mixin = first 32 chars of `(img_key+sub_key)[i] for i in TAB` (TAB in lib.rs:46-51).
sign: clean `[!'()*]` from values, add wts, qs = sorted `k=quote(v)` joined '&',
w_rid = md5(qs + mixin). Returned order: params, wts, w_rid.
Verified: img `7cd0…077c`, sub `4932…ac45` → mixin `ea1db124af3c7062474693fa704f4ff8`;
id=12345,type=0,wts=1700000000 → w_rid `f115e7e37d509eefc9fd5e4808116e87`.

## WS
- `wss://{host}:{port}/sub`, headers Origin `https://live.bilibili.com`, UA.
- Frame header 16 bytes big-endian: `u32 total | u16 16 | u16 protover | u32 op | u32 seq`.
- op: 2 heartbeat (body `[object Object]`, every 30s), 3 heartbeat reply (payload ≥4 =
  popularity u32), 5 message, 7 auth, 8 auth reply.
- auth body JSON: `{uid, roomid, protover:2, platform:"web", type:2, key:token,
  clientver:"2.0.11"}`. Reply `{code:0}` ok.
- op=5 payload protover=2 → zlib → concatenated frames; each body JSON (object or array).
  protover=3 (brotli) unsupported here.
- Offline (live_status==0): don't handshake; poll every 60s. Reconnect `retry_sec` (≥5).
- On recv timeout (10s): flush expired gift combos.

## Protobuf (SEND_GIFT_V2 / INTERACT_WORD_V2)
Hand-rolled varint/wire parser (field 0 varint, 2 LEN, 5 fixed32, 1 fixed64).
- SEND_GIFT_V2 pb (base64): field 2 = sender nick (LEN); strip trailing `*`/`＊`.
- INTERACT_WORD_V2 pb: field 2 display nick, field 5 msg_type (1 enter, 2 follow),
  field 6 source room, field 9 user submsg with field 3 unmasked nick. Use field 9.3
  when display nick contains `*`; strip trailing stars. Drop when source room != current.

## Dispatch (cmd → event)
- `DANMU_MSG*` → Chat(info[1] text, info[2][1] nick)
- `INTERACT_WORD` json → EnterRoom/Follow (msg_type 1/2)
- `LIKE_INFO_V3_CLICK` → Like (like_count or 1)
- `SEND_GIFT`/`COMBO_SEND` → aggregator (below)
- `SEND_GIFT_V2`/`COMBO_SEND_V2`/`*GIFT*V2*` → Gift {item:"礼物"} (no size/value)
- `GUARD_BUY` → Subscribe (guard 1总督/2提督/3舰长, else gift_name/大航海)
- `SUPER_CHAT_MESSAGE` → SuperChat (user_info.uname, message, price)
- `PREPARING` → EndLive
- `INTERACT_WORD_V2` → EnterRoom/Follow (room filter)
- `USER_TOAST_MSG[_V2]` → Subscribe if nick + unit
- many ONLINE_RANK/HOT_RANK/NOTICE… ignored.

## Gift aggregation
Key `uid|gid` (gid = giftId or gift_id or giftName). num = max(num, combo_num);
combo = combo_send || batch_combo_id || combo_num>1. price_zi = `price`. Non-combo flushes
immediately; combos flush after `combo_wait` (default 1.5s). Emit Gift with
`price_yuan = round(price_zi*num/1000, 1)`.