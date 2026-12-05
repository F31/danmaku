# Port rules

Behavior the port must keep exactly, learned from corrections. Every agent prompt rust-anything writes includes these rules. Edit them by hand, or add one with `rust-anything rules --add`.

- Preserve the platform wire strings exactly: 抖音, bilibili, YouTube, 视频号 (Bilibili logs may say B站).
- config.json stays tolerant: missing/unknown keys and UTF-8 BOM are OK, never reject an existing config.
- Do not reproduce cosmetic console color/timestamps byte-for-byte; match the outbound JSON, TTS text, CLI flags/exit codes, and the log phrasings that scripts/start-danmaku-stack.ps1 greps.
- Where the original returns/throws an error, return Err; no unwrap/panic on paths the original handles.
- Never port a probe/diagnostic script; only the 8 runtime units are in scope.
