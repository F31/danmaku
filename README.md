# 弹幕采集器（Rust）

[![CI](https://github.com/F31/danmaku/actions/workflows/ci.yml/badge.svg)](https://github.com/F31/danmaku/actions/workflows/ci.yml)

把抖音 / B站 / YouTube / 视频号四个平台的弹幕与礼物采集、清洗、归一化后，
统一转发给数字人桥（默认 `http://127.0.0.1:8795/api/danmaku`），或走本地 TTS 朗读。

> 本项目是 **Rust 重写版**弹幕采集器，沿用上游 AGPL-3.0 项目的设计与协议。
> 署名信息见 [`NOTICE`](NOTICE)，许可证见 [`LICENSE`](LICENSE)。

## 特性

- 四平台：抖音（本地 `douyinLive` 服务）、B站（官方弹幕 WS）、YouTube（InnerTube 免 key）、视频号（CDP 读中控台 DOM）
- 策略管线：昵称缩写、屏蔽词/用户、去重、礼物连击聚合、VIP 打赏人插队、模板池、字数限制
- 输出：数字人桥（按平台节流，`answer_only`/结构化礼物字段）与本地 TTS（语音桥 / SAPI 回退 + WinMM 播放）
- 单进程、多线程、阻塞 IO（不依赖 tokio）；配置热加载；托盘与 console 指令

## 目录结构

```
Cargo.toml            workspace（members = crates/*）
crates/
  core/               事件模型、配置、日志、文本规则
  ws/                 自研 RFC6455 WebSocket 客户端（TLS 走系统 SChannel）
  http/               本地纯 HTTP GET→JSON
  douyin/ youtube/ wechat/ bilibili/   四个平台连接器
  tts/                队列/节流 + 语音桥/SAPI + WAV 音量/WinMM
  reader/             策略状态机（Event → Action）+ DH 节流
  app/                可执行程序 `danmaku`
scripts/              启动脚本、托盘、语音服务、调试浏览器、B站 Cookie 向导（legacy/ 为旧诊断脚本）
docs/                 DECISIONS / MAP / HANDOFF / CUTOVER / GLOSSARY / RULES、research、reference
bin/                  外部 douyinLive.exe（不入库）、config.example.yaml
config.example.json   配置模板 → 复制为 config.json
sapi_tts.ps1          本地 SAPI 回退脚本
```

## 构建

需要 Windows x86_64（MSVC 工具链）与 Rust `cargo`：

```
cargo build --release -p danmaku-app
```

产物：`target\release\danmaku.exe`。

## 运行

在仓库根目录（脚本会自动 `cd` 到仓库根）：

```
scripts\start-rust.cmd                 :: 启动守护进程
scripts\start-rust.cmd --print-only    :: 只连接/解析，不转发与朗读
scripts\start-rust.cmd --test "你好"    :: 合成并播放一句后退出
scripts\start-rust.cmd --debug
scripts\start-rust.cmd --douyin <房间号> --bili <房间号> --yt <videoId/链接>
scripts\start-danmaku-stack.ps1        :: 一键全链路（语音桥 + 朗读器 + 托盘）
```

参数与 `reader.py` 一致：`--no-tray --print-only --test TEXT --debug --douyin --bili --yt`。
托盘：`scripts\tray.ps1`。

控制台指令（在朗读器窗口输入）：`help`、`vol <0-100>`、`gap <秒>`、
`latest on|off`、`read <comments|gifts|joins|follows|likes|guards|superchats> on|off`、`quit`。

## 配置

复制 `config.example.json` 为 `config.json`（不入库）。主要字段：
`douyin/bilibili/wechat/youtube.enabled` 与房间号、`tts.*`（output=dh|bridge|both、dh_url、
dh_min_interval_ms、volume、gap_seconds、latest_only、provider）、`read.*`（各类朗读开关、
屏蔽词、模板、VIP 阈值/时长、字数上限等）。修改后 2 秒内热加载。

## 外部依赖

- 抖音：`bin\douyinLive.exe` —— 第三方开源采集器（Go，WS+HTTP，默认端口 1089）：
  <https://github.com/jwwsjlm/douyinLive>。本仓库**不附带**该二进制（体积/版权/无签名），
  请从上游获取后放到 `bin\douyinLive.exe`；`bin\config.example.yaml` 是它的配置示例，
  复制为 `bin\config.yaml`。启用 `douyin.auto_start` 时由程序自动拉起。
- 视频号：带远程调试端口的 Edge（`scripts\启动调试浏览器.cmd`，端口 9223）
- 本地朗读：语音桥 `:8765`（可选 OmniVoice `:9877`）；未就绪时回退系统 SAPI（`sapi_tts.ps1` + PowerShell）
- 数字人：DH 桥 `:8795`（`tts.output` 含 `dh` 时使用）

## 测试

```
cargo test
```

覆盖各连接的协议解析/归一化、B站 protobuf/WBI/帧、TTS 选择与 WAV 缩放、
reader 策略、以及用 mock DH 服务校验 `/api/danmaku` 请求体与节流。

## 发布

推送 `v*` 标签即触发 Release 构建（Windows x86_64）：

```
git tag v0.1.0
git push origin v0.1.0
```

产物 `danmaku-<tag>-windows-x86_64.zip` 含 `danmaku.exe`、`config.example.json`、
`sapi_tts.ps1`、`scripts/`、`docs/`、`LICENSE/NOTICE`。`bin\douyinLive.exe` 需自行放置。

## 平台与许可

- 目标平台：Windows x86_64（MSVC）。
- 许可证：AGPL-3.0，见 `LICENSE` / `NOTICE`。
- 更多设计与完成度说明见 `docs/`（`MAP.md`、`HANDOFF.md`、`DECISIONS.md`、`CUTOVER.md`）。