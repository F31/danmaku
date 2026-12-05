# GLOSSARY — domain terms and their Rust names

Keep every unit naming the same thing the same way. Add as units bring new terms.

| 原词 | 含义 | Rust 名 |
|---|---|---|
| 弹幕 / danmaku | live comment event | `Event::Chat` |
| 事件信封 | `{platform,type,data}` envelope | `Envelope { platform, kind, data }` / `Event` |
| 抖音 / Douyin | platform via external douyinLive collector | `Platform::Douyin` (wire: `"抖音"`) |
| B站 / bilibili | Bilibili web WS | `Platform::Bilibili` (wire: `"bilibili"`; logs may say `"B站"`) |
| YouTube | InnerTube live chat | `Platform::YouTube` (wire: `"YouTube"`) |
| 视频号 / WeChat Channels | CDP DOM scraped chat | `Platform::WeChat` (wire: `"视频号"`) |
| 数字人 / dh | digital-human bridge :8795 | `DhBridge` / `POST /api/danmaku` |
| 语音桥 / bridge | TTS bridge :8765 | `TtsBridge` / `POST /api/tts` |
| OmniVoice | optional example TTS engine behind the bridge (not required) | external |
| SAPI | Windows System.Speech fallback | `SapiEngine` |
| 打赏者 / gifter | viewer who sent a gift; becomes VIP for a TTL | `VipRegistry` |
| 连击 / combo | repeated gift events merged by group id | `GiftAggregator` |
| 钻 / diamond | Douyin gift value (10 ≈ 1 CNY) | `value_diamond` |
| 金瓜子 / price_zi | Bilibili unit price → yuan by /1000 | `price_zi` |
| 舰长/提督/总督 | Bilibili guard tiers | `GuardTier` |
| 醒目留言 / SuperChat | paid highlighted message | `Event::SuperChat` |
| 进场 / EnterRoom | viewer entered | `Event::EnterRoom` |
| 关注 / Follow | viewer followed | `Event::Follow` |
| 点赞 / Like | viewer liked | `Event::Like` |
| 上舰 / guard | subscribe event | `Event::Subscribe` |
| 下播 / EndLive | stream ended | `Event::EndLive` |
| WBI | Bilibili web API signature (wts, w_rid) | `wbi::sign` |
| bili_ticket | Bilibili anti-risk JWT cookie | `bili_ticket` |
| buvid3/buvid4 | Bilibili device cookies | `buvid` |
| InnerTube | YouTube web internal API | `innertube` |
| continuation | YouTube chat polling token | `continuation` |
| CDP | Chrome DevTools Protocol | `cdp` |
| answer_only | DH flag: don't re-read, feed LLM answer only | `answer_only` |
| latest_only | during gap keep newest comment per platform | `latest_only` |
| nick_fallback | generic names for unreadable ids | `nick_fallback` |
| `.tray-quit` | sentinel file telling reader to exit | `tray_quit` |
| read.* | per-event-class speech toggles | `ReadConfig` |