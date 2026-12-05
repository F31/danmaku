# HANDOFF

Read `MAP.md` first, then the ADRs that matter now in `DECISIONS.md`.

## Where the port stands (2026-12-05)

- Working repo: `E:\projects\danmaku` (Rust). Python original kept in a local checkout.
- Workspace: `Cargo.toml` at the repo root; crates under `crates/`
  (`core/ws/http/douyin/youtube/wechat/bilibili/tts/reader/app`), binary `danmaku`.
- Toolchain: Windows x86_64 MSVC, rustc 1.100.1; build/test verified.
- Done (tested):
  - `crates/core/src/platform.rs` — Platform + wire strings.
  - `crates/core/src/event.rs` — Envelope + typed Event.
  - `crates/core/src/config.rs` — Config defaults (match reader.py), tolerant deep-merge, BOM.
  - `crates/core/src/text.rs` — clean_text, abbr_nick (documented rules).
  - `crates/core/src/log.rs` — native logutil (ADR-010; timestamps not gated).
- Wave A complete (2026-12-05): `danmaku-ws` RFC6455 client (native-tls/SChannel,
  custom headers, per-recv timeout, ping->pong, fragments) + `ConfigWatcher` (2 s mtime,
  parse-failure retry).
- Douyin connector complete (unit, 11 tests): parse + lifecycle in `douyin/src/client.rs`
  (WS session on danmaku-ws, plain-HTTP `/status`, `bin/douyinLive.exe` spawn/taskkill,
  stall restart, backoff 3→30s). Not wired to a front door; live behavior unverified.
- YouTube connector complete (unit, 10 tests): pure mapping in `youtube/src/lib.rs`,
  lifecycle in `youtube/src/client.rs` (reqwest blocking + native-tls/SChannel: seed,
  long-poll, `/player` isLive, channel `/live` discovery, backoff, poll clamp).
  Not wired; live behavior unverified.
- WeChat connector complete (unit, 4 tests): `wechat/src/lib.rs` (page pick, eval framing,
  JS_COLLECT parse, harvest) + `wechat/src/client.rs` (CDP loop). Shared `http/` crate
  (`danmaku-http`, 2 tests) for plain-HTTP JSON GET.
- Bilibili pure core done (`bilibili/src/lib.rs`, 5 tests): WBI mixin/sign (verified
  against Python), ticket HMAC, protobuf (SEND_GIFT_V2/INTERACT_WORD_V2), 16-byte frame +
  zlib decode, dispatch, GiftAggregator. Protocol notes: `docs/research/bilibili-protocol.md`.
- Bilibili connector complete (unit, 6 tests): pure core + `bilibili/src/client.rs`
  lifecycle (cookie jar/buvid/bili_ticket, room_init, GenWebTicket, nav mid, WBI
  getDanmuInfo, wss auth/heartbeat/drain, offline poll, reconnect, combo flush).
- **Wave B complete**: all 4 connectors (douyin, youtube, wechat, bilibili) are units,
  not yet wired to a front door; live behavior against real endpoints unverified.
- TTS worker complete (unit, 7 tests): `tts/src/lib.rs` (pick_high, newest-per-platform,
  drop_one_comment, BoundedQueue, WAV scale) + `tts/src/worker.rs` (bridge/SAPI/WinMM,
  queues, gap/low interval, engine fallback). Audio/bridge not verified.
- **Waves A/B/C complete; Wave D policy core done** (`danmaku-reader`, 8 tests):
  Policy::handle(platform, Event) → Vec<Action>; Dedupe, VipRegistry, TemplatePicker,
  gift tiers, Douyin combo aggregation, DhThrottle.
- Wave D complete: `reader` policy + `app` front door. Build/run:
  `cargo build -p danmaku-app` then `target/debug/danmaku.exe` from the project root
  (config.json next to cwd). Flags: --no-tray --print-only --test TEXT --debug
  --douyin RID --bili RID --yt URL.
- App wiring verified with a mock DH server (4 tests): exact `POST /api/danmaku` bodies
  for chat/answer_only/gift, and the DH throttle. Guide: `docs/CUTOVER.md`.
- Release built (`target/release/danmaku.exe`, ~5.5 MB). The Python runtime was
  removed from this dir (reference stays in a local checkout). Launchers
  now drive the Rust binary: `scripts/start-rust.cmd`, and `scripts/start-danmaku-stack.ps1` / `scripts/tray.ps1`
  detect/start `danmaku.exe`. Console commands ported (help/vol/gap/latest/read/quit);
  a stale `.tray-quit` is cleared at startup.
- Next: live end-to-end (needs real rooms/credentials + DH/voice bridges). Run
  `scripts/start-rust.cmd --print-only` to confirm connections, then for real. Tray stays PS
  (ADR-002). Rollback = run the reference repo.
- Workspace tests now 66 (core 11, ws 3, http 2, douyin 11, youtube 10, wechat 4,
  bilibili 6, tts 7, reader 8, app 4). Run: `cargo test` in the repo root.
  Use the Windows cargo on PATH: `set PATH=E:\projects\nai\target-windows\tool-cache\cargo\bin;%PATH%`.

## Key facts for the next session

- `logutil.py` and any wall-clock stdout cannot pass rust-anything's exact gate
  (`time.strftime` is not pinned). See ADR-010. Use rust-anything record/gate only for
  deterministic pure functions; hand-port I/O with fixture/unit tests.
- Proposed fix for connector recording: extract pure `parse(frame)->events` functions
  from the Python connectors so they can be `record`ed with captured raw frames.
- Platform wire strings are a contract: 抖音 / bilibili / YouTube / 视频号.

## Links

- Plan: `docs/MAP.md`
- Decisions: `docs/DECISIONS.md` (ADR-001..010)
- Terms: `docs/GLOSSARY.md`
- Rules: `docs/RULES.md`
- Skill to load next: rust-anything (whole-app).