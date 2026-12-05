# CUTOVER — running / shadowing the Rust build

All deterministic units are ported and tested (66 tests, incl. a mock-DH check of the
exact `POST /api/danmaku` bodies). Remaining risk is live behavior against the real
platforms + voice bridge; verify before switching. See `DECISIONS.md` (ADR-009/010/011).

## Build

Windows (from the repo root `E:\projects\danmaku`):

```
target\debug\danmaku.exe  --help
```
Build first if needed (with the Windows cargo on PATH):

```
set PATH=E:\projects\nai\target-windows\tool-cache\cargo\bin;%PATH%
cd /d E:\projects\danmaku
cargo build --release -p danmaku-app
```
Production binary: `target\release\danmaku.exe`.

## Run (like reader.py)

Quick launchers (under scripts/):
- `scripts/start-rust.cmd` — runs the release binary and forwards flags, e.g. `--print-only`.
- `scripts/start-danmaku-stack.ps1` / `scripts/启动-弹幕朗读全链路.cmd` — one-click full chain; now
  launches/detects `danmaku.exe`.
- `scripts/tray.ps1` — tray; now detects/restarts `danmaku.exe` (still writes `config.json` +
  `logs/.tray-quit`).

The Python runtime is no longer in this directory (kept only in a local checkout of the original Python version). For WeChat Channels, open the debug browser yourself
first (the existing "scripts/启动调试浏览器.cmd").

Or run directly from the project root so `config.json`, `sapi_tts.ps1`, `logs/`, and
`bin/douyinLive.exe` resolve (the binary uses the current directory as its base).

```
cd /d E:\projects\danmaku
target\release\danmaku.exe                 # daemon
target\release\danmaku.exe --print-only    # parse only, no DH/TTS
target\release\danmaku.exe --debug
target\release\danmaku.exe --test "你好"    # speak one line and exit
```
Flags mirror reader.py: `--no-tray --print-only --test TEXT --debug --douyin RID
--bili RID --yt URL`. CLI room overrides and `--debug` are written back to `config.json`.

Knobs are the same `config.json`: `tts.output` (`dh|bridge|both`), `tts.dh_url`,
`tts.dh_min_interval_ms`, `tts.volume/gap_seconds/latest_only`, all of `read.*`
(comments/gifts/joins/follows/likes/guards/superchats, block/drop, templates, VIP, etc.).
Config is hot-reloaded every 2 s. `logs/.tray-quit` stops the daemon (scripts/tray.ps1's "退出").
The tray stays PowerShell (ADR-002); the launchers now drive `danmaku.exe`.

## Shadow before cutover

1. Start the digital-human bridge and (optionally) the voice bridge.
2. Run the Rust binary with `--print-only` next to the Python daemon to confirm it
   connects to the enabled platforms without errors:
   - 抖音: it will reuse/launch `bin/douyinLive.exe` (auto_start).
   - B站: room_init + getDanmuInfo + auth ok in the log.
   - YouTube: "已连上聊天流" with the resolved video.
   - 视频号: "中控台已挂载" for the CDP page.
3. Run the Rust binary for real on a low-traffic room and compare the DH bridge / TTS
   output to the Python daemon (DH body, spoken text, VIP/gift handling).
4. Watch `logs/reader.log`.

## Switch / rollback

- This directory is now the Rust app: `danmaku.exe` is the runtime.
- Rollback: stop `danmaku.exe`, then run the original Python version from its local checkout (`start.cmd` / `scripts/start-danmaku-stack.ps1` there).
  `config.json` is compatible both ways.

## Known deltas to confirm live

- B站 V2 protobuf field layout is empirical (see `docs/research/bilibili-protocol.md`); a
  layout change silently drops nick/count. Watch the debug logs.
- SAPI path shells out to `sapi_tts.ps1` (no subprocess timeout) and plays via WinMM;
  `--test` is the quickest audio check.
- Console event lines are not byte-identical (ADR-004); outbound DH/TTS text is the
  contract.