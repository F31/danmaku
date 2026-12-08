# Event stream contract (v1)

Danmaku is a source, not a digital-human client. It exposes a local, best-effort
newline-delimited JSON stream; consumers adapt it to their own protocol.

## Transport

- TCP `127.0.0.1:<ui.event_port>` (default 8796). The actual port is written to
  `logs/.event_port` when the configured port is taken.
- One UTF-8 JSON object per line, terminated by `\n`.
- Best effort: no replay and no acknowledgement. A consumer that reconnects may miss
  events produced while it was disconnected.
- Bound to localhost only.

## Envelope

```json
{
  "v": 1,
  "id": "gift-0123456789abcdef",
  "ts": 1760000000.123,
  "platform": "抖音",
  "kind": "Gift",
  "room": { "id": "12345", "generation": 3 },
  "actor": { "nick": "A", "uid": "sec_uid" },
  "data": {
    "item": "火箭",
    "count": 1,
    "value": 100,
    "value_unit": "diamond",
    "group": "42"
  },
  "settled": true,
  "body": "A 送出 火箭 x1, 100 钻"
}
```

- `kind`: `Chat`, `Gift`, `EnterRoom`, `Follow`, `Like`, `Subscribe`, `SuperChat`,
  `EndLive`, `LiveStatus`.
- `data` is kind-specific. `body` is display text only; do not parse it.
- `room` is present when the source knows it. `generation` changes on room or
  connection replacement; ignore events for a stale generation.
- `id` is the idempotency key. It is stable for a grouped settled gift.
- `settled` is only meaningful for `Gift`.

## Gift semantics

A gift may produce two events:

1. `kind=Gift`, `settled=false`: a live combo update. Use for display only.
2. `kind=Gift`, `settled=true`: the final aggregate. Thank the giver at most once.

Only act on `settled=true` for thanks. The aggregate is danmaku's platform-level
normalization (combo group / quiet window), not an official platform settlement
receipt. For platforms without combo aggregation, the final event is emitted
immediately.

`data.value` is normalized to diamond-equivalent units; `value_unit` is `diamond`.
Raw per-event `diamond` / `price_yuan` fields are also present on `settled=false`
gift events.

## Consumer responsibilities

- Switch on `kind`; ignore unknown fields and unknown kinds.
- Re-read `logs/.event_port` when reconnecting.
- Filter gifts by `settled=true` before thanking.
- Deduplicate by `id`.
- Rate-limit follows/enters/likes yourself; the stream is raw event volume.
- Implement your own mapping to your HTTP/API schema. Danmaku contains no
  digital-human-specific protocol.

## Versioning

`v` is the contract version. Additive fields keep `v=1`; breaking changes bump it.