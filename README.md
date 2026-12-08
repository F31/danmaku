# 弹幕采集器（Rust）

[![CI](https://github.com/F31/danmaku/actions/workflows/ci.yml/badge.svg)](https://github.com/F31/danmaku/actions/workflows/ci.yml)

> 本项目为某开源弹幕项目的 Rust 改写，遵循 AGPL-3.0；原项目署名与许可见 [NOTICE](NOTICE)。

把抖音 / B站 / YouTube / 视频号 / 快手 五个平台的弹幕与礼物采集、清洗、归一化后，
统一转发给数字人桥（默认 `http://127.0.0.1:8795/api/danmaku`），或走本地 TTS 朗读。

> 本项目是 **Rust 重写版**弹幕采集器，沿用上游 AGPL-3.0 项目的设计与协议。
> 署名信息见 [`NOTICE`](NOTICE)，许可证见 [`LICENSE`](LICENSE)。

## 特性

- 五平台：抖音（本地 `douyinLive` 服务）、B站（官方弹幕 WS）、YouTube（InnerTube 免 key）、视频号（CDP 读中控台 DOM）、快手（WS protobuf，需登录 Cookie；解析评论/点亮/礼物/进场；礼物名称来自 /live_api/emoji/allgifts（价值若 gift-list 提供则带），进场由系统提示关键字推断）
- 策略管线：昵称缩写、屏蔽词/用户、去重、礼物连击聚合、VIP 打赏人插队、模板池、字数限制
- 输出：数字人桥（按平台节流，`answer_only`/结构化礼物字段）与本地 TTS（语音桥 / SAPI 回退 + WinMM 播放）
- 单进程、多线程、阻塞 IO（不依赖 tokio）；配置热加载；托盘与 console 指令
- 事件携带用户唯一标识 `uid`（抖音 `sec_uid`/`id`、B站 `uid`、YouTube `authorChannelId`；
  视频号暂无），随事件流 JSON 与 DH `extra.uid` 输出，弹幕窗口显示并可复制。
- 抖音开播/下播：每 10s 查询采集器 `/api/v1/rooms/<房号>` 的 `is_live`，状态变化时写入日志、事件流
  （`kind=LiveStatus`）与弹幕窗口。
- 本地 SAPI 语音文件命名为 `直播间名称-直播间号-年月日时分秒毫秒-序号.wav`
  （名称未知时省略名称段），只保留**最近 5 个**，自动清理更旧文件，避免 `logs` 持续膨胀。

## 目录结构

```
Cargo.toml            workspace（members = crates/*）
crates/
  core/               事件模型、配置、日志、文本规则、运行时等待
  proto/              手写 protobuf wire 编解码（B站/快手共用）
  ws/                 自研 RFC6455 WebSocket 客户端（TLS 走系统 SChannel）
  http/               本地纯 HTTP GET→JSON
  douyin/ youtube/ wechat/ bilibili/ kuaishou/   五个平台连接器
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

在仓库根目录（脚本会自动 `cd` 到仓库根）。推荐用全链路启动（后台 + 托盘托管）：

```
scripts\start-danmaku-stack.ps1           :: 隐藏启动朗读器(--managed) + 托盘（默认）
scripts\start-danmaku-stack.ps1 -Console  :: 可见控制台调试（非托管）
scripts\start-rust.cmd                    :: 无托盘/可见控制台（调试或常驻，非托管）
scripts\start-rust.cmd --print-only       :: 只连接/解析，不转发与朗读
scripts\start-rust.cmd --test "你好"       :: 合成并播放一句后退出
```

**托盘=应用本体**：托盘在=采集/朗读在。托盘右键「退出（停止采集与朗读）」会停止朗读器、
`douyinLive`、弹幕窗口，以及**本栈启动的**语音服务（PID 记录在 `logs/voice.pids`；非本栈启动
的不动）。后台托管模式带心跳看门狗：托盘被强杀/崩溃约 15s 后，朗读器会自动退出并回收采集器。

**弹幕窗口**：托盘右键「显示弹幕窗口」打开（独立进程；关闭不影响采集，可再次打开）。窗口读取
结构化事件流 `127.0.0.1:8796`（`ui.event_port` 可配，实际端口写入 `logs/.event_port`），支持按类型过滤、搜索、暂停、复制、自动滚动。
消费方契约见 [`docs/EVENT_CONTRACT.md`](docs/EVENT_CONTRACT.md)；danmaku 不包含任何数字人协议适配。

托盘「语音朗读（总开关）」可关闭/开启本地朗读（DH 转发不受影响，热生效）。
托盘「切换直播间」可改抖音/B站房号（约 1–3 秒热重连，不重启进程）或快手直播间 id（写入后需重启朗读器生效）。

控制台指令（仅可见控制台/`start-rust.cmd` 模式）：`help`、`room <抖音房号>`、`biliroom <B站房号>`、
`vol <0-100>`、`gap <秒>`、`latest on|off`、
`read <comments|gifts|joins|follows|likes|guards|superchats> on|off`、`quit`。

## 配置

复制 `config.example.json` 为 `config.json`（不入库）。主要字段：
`douyin/bilibili/wechat/youtube/kuaishou.enabled` 与房间号、`tts.*`（output=dh|bridge|both、dh_url、
dh_min_interval_ms、volume、voice_enabled、gap_seconds、latest_only、provider、bridge_base、bridge_tts_path、
bridge_health_path、engine_health）、`ui.event_port`、`read.*`（各类朗读开关、屏蔽词、模板、
VIP 阈值/时长、字数上限等）。修改后 2 秒内热加载（平台房号会热重连）。

## 外部依赖

- 抖音：`bin\douyinLive.exe` —— 第三方开源采集器（Go，WS+HTTP，默认端口 1089）：
  <https://github.com/jwwsjlm/douyinLive>。本仓库**不附带**该二进制（体积/版权/无签名），
  请从上游获取后放到 `bin\douyinLive.exe`；`bin\config.example.yaml` 是它的配置示例，
  复制为 `bin\config.yaml`。启用 `douyin.auto_start` 时由程序自动拉起。
- 视频号：带远程调试端口的 Edge（`scripts\启动调试浏览器.cmd`，端口 9223）
- 快手：无需额外进程；需在 `config.json` 填 `kuaishou.user_id`（`live.kuaishou.com/u/<id>` 的 id）和登录 `kuaishou.cookie`（快手现要求登录）
- 本地朗读：任意 **HTTP TTS 桥**——向 `tts.bridge_base + tts.bridge_tts_path`（默认 `/api/tts`）
  POST `{text}` 返回 WAV；健康检查 `tts.bridge_health_path`（默认 `/api/health`），可选 `tts.engine_health`。
  OmniVoice 只是可选的示例后端（`scripts\start-voice-services.ps1`），Rust 端不绑定具体引擎；未就绪时回退系统 SAPI。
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
git tag v0.4.1
git push origin v0.4.1
```

产物 `danmaku-<tag>-windows-x86_64.zip` 含 `danmaku.exe`、`config.example.json`、
`sapi_tts.ps1`、`scripts/`、`docs/`、`LICENSE/NOTICE`。`bin\douyinLive.exe` 需自行放置。

## 平台与许可

- 目标平台：Windows x86_64（MSVC）。
- 许可证：AGPL-3.0，见 `LICENSE` / `NOTICE`。
- 更多设计与完成度说明见 `docs/`（`MAP.md`、`HANDOFF.md`、`DECISIONS.md`、`CUTOVER.md`）。