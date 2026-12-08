# DECISIONS — danmaku → Rust

Source of truth for the whole-app port. Each ADR is numbered in order and never
renumbered. A changed decision gets a new ADR that supersedes the old one.

Reference: `docs/MAP.md` (plan + unit state), `docs/GLOSSARY.md` (domain terms).

## ADR-001: Scope is the runtime, not the dev probes

Status: accepted (2026-12-05)
Context: `rust-anything analyze --whole-app` lists 20 Python units, but `reader.py`
imports only 8 of them. The rest (`bili-auth-probe`, `cdp-console-probe`, `cdp_eval`,
`cdp_probe`, `diag_bili`, `pb_test2`, `probe_console_dom`, `probe_gift_raw`,
`probe_item_html`, `yt_probe`, `tts_selftest`, `tools/`) are standalone dev/diagnostic
tools that depend on live external state and cannot be recorded deterministically.
Decision: Port the 8 runtime units only:
`logutil.py, wsclient.py, bilibili_client.py, douyin_client.py, youtube_client.py,
wechat_client.py, tts_worker.py, reader.py`. Do not port the probe/diagnostic scripts;
keep the original files in the repo as reference. Convert the *intent* of
`tools/test_templates.py` and `test_vip_gifter.py` into Rust tests / recorded cases.
Optionally expose `diag_bili`/`yt_probe` as Rust subcommands later.
Consequences: Smaller gate surface, no blind ports. The Rust binary will not replicate
the ad-hoc probes.

## ADR-002: Shape — Rust runtime; keep scripts/tray.ps1 and launchers as thin shells first

Status: accepted (2026-12-05)
Context: The Python runtime + `sapi_tts.ps1` carry the logic; `scripts/tray.ps1` (WinForms
NotifyIcon) and the `.cmd`/`.ps1` launchers are shell/UI. A full Rust tray rewrite adds
risk with no behavior gain at the start.
Decision: Replace the Python runtime (reader + connectors + tts_worker + logutil +
wsclient) and SAPI invocation with Rust. Keep `scripts/tray.ps1` and the launcher scripts as
thin shells driving the Rust binary. A Rust tray (`tray-icon` + `tao`) is a later,
separate decision.
Consequences: The binary must accept the same CLI flags and the same `config.json`.
Tray↔reader contract (config.json rewrites + `logs/.tray-quit`) must be preserved.

## ADR-003: External processes stay external

Status: accepted (2026-12-05)
Context: `douyinLive.exe` (Go collector, :1089), the voice stack (`:8765` bridge,
`:9877` OmniVoice, external repo `D:\speech-to-speech`), and the Edge CDP browser
(:9223) are not part of this repo.
Decision: Keep them as external dependencies. The Rust app speaks their existing
WS/HTTP contracts and manages their process lifecycle where the original did.
Reimplementing the collector, TTS engine, or browser is out of scope.
Consequences: Process supervision (`auto_start`, stall restart, `taskkill`, orphan
cleanup) is behavior to preserve.

## ADR-004: Equivalence bar — behavior at the edges, not console bytes

Status: accepted (2026-12-05)
Context: Console output is colored/ANSI and time-stamped; the product contract is the
normalized event flow and the outbound JSON/HTTP, plus CLI flags and exit codes.
`scripts/start-danmaku-stack.ps1` parses a few log phrasings, which must still match if that
script is kept.
Decision: Hold the port to: same normalized event → same `POST /api/danmaku` body,
same TTS text and bridge requests, same config semantics, same CLI flags/exit codes,
same `logs/.tray-quit` handling. Console color/whitespace/timestamps need not be
byte-identical. Log lines that the stack script greps must keep their phrasing.
Consequences: `record` compares returns/throws and stdout where useful, not cosmetic
console formatting.

## ADR-005: Target — Windows x86_64

Status: accepted (2026-12-05)
Context: The app is Windows-bound (SAPI, `winsound`, Edge CDP, WinForms tray, `.cmd`).
Decision: Target Windows x86_64 (MSVC). Ship as a single console executable (the daemon)
plus the library crates. Packaging/release is a later step.
Consequences: `windows` crate is acceptable; no need for cross-platform audio/tray.

## ADR-006: TTS — external bridge primary, SAPI native via `windows` crate

Status: accepted (2026-12-05)
Context: `tts_worker.py` prefers the HTTP voice bridge (:8765), falls back to Windows
SAPI, and plays WAV via `winsound` with manual 16-bit volume scaling.
Decision: Keep the bridge as primary and the `provider=auto|bridge|sapi` semantics.
Implement SAPI via the `windows` crate COM (`System.Speech`) or, if fragile, shell out
to the existing `sapi_tts.ps1`; play WAV via a Rust audio path (e.g. `rodio`), keeping
the volume scaling. Preserve queue/throttle semantics exactly (see ADR-004 and the
async research topic).
Consequences: If the user only runs DH/bridge modes, SAPI can be implemented last.

## ADR-007: Config compatibility — keep the schema, tolerant, hot-reloadable

Status: accepted (2026-12-05)
Context: `config.json` is deep-merged over defaults with no validation, tolerates UTF-8
BOM and missing/wrong-typed keys, is rewritten by reader + tray + cookie wizard, and is
hot-reloaded every 2 s.
Decision: Keep the exact `config.json` schema and the tolerant merge (serde with
defaults + permissive types). Keep hot-reload and partial-write tolerance. Keep the
tray-compatible partial rewrites. Do not introduce a strict schema that rejects
existing files.
Consequences: Config structs are forgiving; unknown keys are ignored, not errors.

## ADR-008: rust-anything unit end-state — scaffold

Status: accepted (2026-12-05)
Context: This is a whole-app rewrite; unit bindings are temporary.
Decision: Bridge every unit with `--end-state scaffold`; `app lift` deletes the
bindings at the end.
Consequences: Binding surface need not be a long-term public API.

## ADR-009: Checkpoints and cutover

Status: accepted (2026-12-05)
Context: Wave-by-wave port with daemonized external state.
Decision: Stop for the user's go-ahead after each wave. Before cutover, run the Rust
build beside the original against fixtures/shadow; the user decides the switch.
Consequences: `docs/MAP.md` is updated and `docs/HANDOFF.md` written at each checkpoint.

## ADR-010: Non-deterministic output is hand-ported, not unit-gated

Status: accepted (2026-12-05)
Context: `logutil.py` embeds `time.strftime("%H:%M:%S")` in every printed line, and
`stamp` itself returns the current time. `record --pin-clock` does not pin
`time.strftime`: two pinned recordings of the same unit produced `03:07:58` then
`03:08:18`. So exact stdout matching is impossible by construction, and ADR-004 already
says cosmetic console timestamps need not match. The same applies to any function whose
recorded stdout includes the wall clock.
Decision: Do not route logging (and any wall-clock-bearing output) through
rust-anything's exact gate. Implement it natively in Rust and test it with ordinary
Rust unit tests. Use rust-anything `record`/`diff`/`gate` only for functions whose
recorded behavior is deterministic (pure returns / no clock/network in output). Network
glue and the logging facade are hand-ported with fixture-based integration tests.
Consequences: Not every runtime file gets its own gated crate. `docs/MAP.md` marks such
units `manual (ADR-010)` with the test that covers them. This keeps the proof meaningful
instead of shipping a port whose gate can never pass.

## ADR-011: Blocking threads, not a tokio runtime

Status: accepted (2026-12-05)
Context: The original is blocking sockets + threads + `queue.Queue` + `winsound`.
Porting to tokio would change cancellation/ordering subtly and add an async boundary to
every connector. `reqwest` blocking (native-tls/SChannel), a hand-ported sync RFC6455
client, and std threads mirror the original most faithfully.
Decision: Use std threads + blocking IO (reqwest blocking, `danmaku-ws` sync, WinMM
`PlaySoundW`). One thread per connector + one TTS worker + config-watch + main tick.
Consequences: No async runtime; simple cancellation via `AtomicBool`; heartbeat is
integrated into the 1s drain loop rather than a second writer thread (avoids sharing the
`&mut` WS client across threads). Workspace is Windows x86_64 MSVC.

## Known up-front risks (to research before the affected unit)

1. Bilibili hand-rolled protobuf (no `.proto`) + WBI/ticket + 16-byte frames + zlib.
2. SAPI COM + WAV playback + volume scaling on Windows.
3. Tray WinForms ↔ reader via config.json / `.tray-quit` (kept as PS shell first).
4. CDP DOM scraping for WeChat (brittle selectors).
5. Three independent throttles + per-platform latest-only + VIP bypass semantics.
6. Platform string inconsistency (`"bilibili"` vs `"B站"`) is a routing/log key.
## ADR-012: Generic event contract; digital-human adapters live in the consumer

Status: accepted (2026-12-08)
Context: The sender had grown a consumer-specific protocol branch (loopback detection,
social payload) inside the core path. That inverted the dependency: the generic collector
knew the consumer's schema and port, and the coupling produced a real port collision.
Decision: The core emits one versioned event envelope (`v`, `id`, `ts`, `platform`,
`kind`, `room`, `actor`, `data`, `settled`, `body`) over the existing local TCP stream.
Gift combo normalization stays in the core and is exposed as `settled=true`; consumers
decide whether to thank, how to throttle, and how to map the envelope to their own API.
No consumer-specific protocol, endpoint, or brand appears in the core.
Consequences: `tts.dh_protocol` is removed; adapters are consumer-owned. The
contract is documented in `docs/EVENT_CONTRACT.md`. The stream remains localhost
best-effort; consumers re-read `logs/.event_port` and dedupe by `id`.
