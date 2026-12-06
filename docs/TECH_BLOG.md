# 用 Rust 重写多平台直播弹幕采集器：从多协议适配到可运维桌面程序

> 一个 Windows 常驻程序，把抖音、B站、YouTube、视频号、快手的弹幕/礼物统一采集、归一化、按策略处理，
> 再转发给数字人桥或本地语音播报；带托盘、可视化弹幕窗口、热配置与看门狗。
>
> **致谢**：本项目在协议适配与产品行为上参考了多个开源弹幕/直播采集项目，谨向这些项目的作者与社区致谢；
> 本项目遵循 AGPL-3.0 发布，具体署名与许可见仓库 [NOTICE](../NOTICE)。

## 一、产品目的

直播互动数据天然分散：抖音靠签名与本地采集服务，B站是 protobuf 弹幕长连接，YouTube 走 InnerTube，
视频号只能读浏览器 DOM，快手是带登录 Cookie 的 WebSocket。对于主播、数字人/语音播报系统，真正需要的不是
五个割裂的采集脚本，而是一个**统一、低延迟、可配置、可无人值守**的输入层：

- 把多平台事件收敛为同一种模型，策略只写一遍；
- 既能转发给数字人桥，也能本地 TTS 朗读；
- 能在托盘里改音量、切直播间、看弹幕，不用记命令行；
- 出问题能自恢复，退出能干净收尾。

这就是本项目（下称 **danmaku**）的目标。它用 Rust 重写，保留原有产品行为，同时把协议、策略、输出、
运维边界拆清楚。

## 二、产品特性

- **五平台采集**：抖音（本地 `douyinLive` 服务）、B站（官方弹幕 WS）、YouTube（InnerTube）、
  视频号（Chrome CDP）、快手（页面 + GraphQL + WebSocket protobuf）。
- **统一事件模型**：Chat / Gift / EnterRoom / Follow / Like / Subscribe / SuperChat / EndLive，
  并携带用户唯一标识 `uid`（抖音 `sec_uid`/`id`、B站 `uid`、YouTube `authorChannelId`；视频号暂无）。
- **策略管线**：昵称缩写、屏蔽用户/词、丢弃词、去重、礼物连击聚合、VIP 打赏人插队、模板池、
  字数上限、按类型朗读开关。
- **双输出**：数字人桥 `POST /api/danmaku`（按平台节流、`answer_only`、结构化礼物字段）；
  本地 TTS（HTTP 语音桥回退 Windows SAPI，带队列与间隔控制）。
- **可视化**：托盘菜单 + 独立弹幕窗口（结构化事件流、类型过滤、搜索、暂停、复制，
  最新在上、最多 200 条、可拖动滚动条）。
- **可运维**：托盘即应用（退出=全部停止，含本栈启动的语音服务）、心跳看门狗、单实例、
  配置热加载、房号热切换、开播/下播通知、日志轮转、优雅回收子进程。
- **跨平台适配细节**：B站手写 protobuf + zlib + WBI；快手的 stream-id → token → protobuf；
  YouTube InnerTube 长轮询；视频号 CDP DOM；抖音本地采集服务。

## 三、技术架构

```
[抖音 douyinLive.exe]   [B站 WS/protobuf]   [YouTube InnerTube]   [视频号 CDP]   [快手 WS/protobuf]
          \                   |                     |                  |               /
           \_____________ 连接器（各一线程：协议解析 + 生命周期）____/
                                      |
                                 Event 归一化
                                      |
                               Policy 策略管线
                                /            \
                     DH 转发（每平台节流）     TTS Worker
                     POST /api/danmaku       语音桥 → SAPI → WinMM
                                      |
                        事件流 127.0.0.1:8796（JSON Lines）
                                      |
                              弹幕窗口（WinForms）
```

### Crate 结构（Rust workspace）

| crate | 职责 |
|---|---|
| `core` | 事件模型、配置（容错深合并 + 热加载）、日志、文本规则、运行时等待辅助 |
| `proto` | 手写 protobuf wire 编解码，B站与快手复用 |
| `ws` | 自研 RFC6455 客户端（TLS 走系统 SChannel，支持自定义握手头、读超时、ping/pong、分片） |
| `http` | 本地纯 HTTP GET→JSON（CDP、douyinLive 状态） |
| `douyin` | 抖音采集服务会话、`/status`、进程拉起/回收、静默重启、事件映射 |
| `bilibili` | 房间解析、WBI/ticket、wss 鉴权、心跳、zlib 抽帧、protobuf 消息、礼物聚合 |
| `youtube` | InnerTube seed/长轮询、频道发现、SuperChat/会员映射、汇率折算 |
| `wechat` | CDP 页面选择、`Runtime.evaluate`、DOM 评论抓取、基线跳过与指纹去重 |
| `kuaishou` | 页面 stream-id、GraphQL token、WS 连接、protobuf 评论/点亮/礼物/进场推断、礼物目录 |
| `reader` | 策略状态机（Event → Action）、抖音礼物聚合、VIP、去重、DH 节流 |
| `tts` | VIP/高/低队列、间隔/最新优先、语音桥→SAPI、WAV 音量缩放与 WinMM 播放 |
| `app` | 前端入口、模块化启动/托盘托管/看门狗、事件流、可视窗口协议 |

### 运行时选择

刻意采用 **标准线程 + 阻塞 IO**（`reqwest::blocking`、同步 WS、WinMM），而不是 tokio：

- 原产品就是阻塞 socket + 线程 + 队列，逐行对齐更稳；
- 取消语义简单（`AtomicBool` + 带超时 sleep）；
- 连接器之间天然隔离，某一平台卡住不影响其他线程；
- 心跳整合进收流循环，避免跨线程共享 `&mut` WS 客户端。

## 四、核心功能剖析

### 1. 多平台采集

- **抖音**：本地 `douyinLive.exe` 推送 JSON；连接器负责服务拉起、端口就绪、`/status` 探测、
  静默重启（直播中长时间无事件）、退出回收。
- **B站**：`room_init` → `getDanmuInfo`（WBI 签名）→ wss 鉴权 → 20s 心跳 → 收流。
  帧头 16 字节，`protover=2` 走 zlib，消息体 JSON；礼物按 `uid|gid` 聚合。
- **YouTube**：抓 `live_chat` 页取 continuation/API key，POST `get_live_chat` 长轮询；
  频道场景走 `/live` 发现 + `/player` 的 `isLive` 复核。
- **视频号**：连浏览器调试端口，向页面注入 JS 读评论 DOM；首轮建立基线，之后按
  `昵称|内容` 指纹增量去重；中控台消失时自动跳转。
- **快手**：房间页取 `live-stream-id` → GraphQL 取 token/WS 地址 → WS 发 protobuf 连接包、
  20s 心跳；解析评论/点亮/礼物（`giftId`），名称来自公开的 `allgifts` 目录，
  价值在礼物面板接口有则带；进场由系统提示关键字推断。

### 2. 归一化与策略管线

所有连接器输出统一的 `Event`；`reader::Policy` 是纯状态机，`handle(platform, Event) → Vec<Action>`：

- 昵称缩写（中文取前两字、英文词、数字 ID 等）；泛称兜底；
- 屏蔽用户/词、丢弃词、内容清洗（URL/emoji/空白）；
- 去重（秒级窗口，优先按 `uid` 防同名串扰）；
- 礼物：数量短语（`N个`/`一大堆`）、大额/连击分档、模板池（避开上次/本人上次）；
- 抖音连击聚合（`groupId`、`repeat_end`、超时刷新）；
- VIP 打赏人登记 + TTL，聊天插队；
- 输出 `Action { text, tag, priority, extra }`，`extra` 带 `uid`、`answer_only`、
  礼物结构化字段等，供 DH/事件流直接使用。

### 3. 双输出：数字人桥与本地 TTS

- **DH**：`POST /api/danmaku`。聊天按平台“最新优先 + 最小间隔”节流；VIP/事件类直通；
  `answer_only` 表示“别复读，只喂给大模型”。桥未就绪时只提示一次，不刷屏。
- **TTS**：三队列（VIP/高/低）；高队列支持“事件优先、弹幕每平台留最新”；
  最小间隔、低优先级间隔、`latest_only`；引擎优先外部语音桥（任意 HTTP TTS 桥，
  `POST /api/tts` 返回 WAV），不可用回退 SAPI；WAV 统一做音量缩放后 WinMM 播放。
- **音频文件治理**：SAPI 输出命名 `<直播间名称>-<房号>-<年月日时分秒毫秒>-<序号>.wav`，
  只保留最近 5 个，自动清理。

### 4. 状态、配置与热更新

- `config.json` 容错解析（BOM、缺失、未知键、类型宽容），2s 轮询热加载；
- 抖音房号变化触发**热重连**（不重启进程、不重启 TTS）；B站同理；
- 启用/端口/Cookie 等结构性变化提示重启；
- 抖音开播/下播通过采集器 `/status` 轮询（5s + 连续两次去抖），写入日志、
  事件流（`LiveStatus`）与窗口；
- 直播间名称与房间号用于语音文件命名。

### 5. 可视化与交互

- **结构化事件流**：本机 `127.0.0.1:8796`，JSON Lines 广播（`ts/platform/kind/body/uid/event`），
  不解析日志，天然支持外部订阅。
- **弹幕窗口**：独立进程，断线自动重连；列表**最新在最前、最多 200 条**；
  类型过滤、搜索（250ms 防抖）、暂停/继续、复制、自动滚动；
  双缓冲 + 批量插入避免闪烁；用户向下看历史时新消息不抢滚动位置，回到顶部恢复跟随。

### 6. 运维与稳定性

- **托盘=应用本体**：托盘在=采集在；退出会停止朗读器、采集器、弹幕窗口，以及本栈启动的
  语音服务（PID 记录，非本栈进程不动）；
- **心跳看门狗**：托盘每 3s 写心跳；托管模式超过约 15s 无心跳，朗读器自动优雅退出并回收子进程；
- **单实例**：Windows 命名互斥量，避免双开双读；
- **优雅退出**：`Ctrl+C` / `.tray-quit` / 托盘退出都会 join 连接器并回收 `douyinLive`；
- **日志**：`reader.log` 按 20MB 轮转保留 3 份；事件行写入控制台与文件；
- **控制台命令**：`room/biliroom/vol/gap/latest/read/quit`（调试模式）。

## 五、工程质量与发布

- **85 个单元测试**：协议解析（protobuf/zlib/手写 wire）、各连接器映射、策略管线、
  TTS 选择与 WAV 缩放、事件流、看门狗、平台注册表；`cargo fmt` + `clippy -D warnings` 常绿。
- **CI**：GitHub Actions 在 windows-latest 跑 fmt/clippy/test/release 构建并上传产物；
  `v*` 标签触发 Release 打包（exe + 配置模板 + 脚本 + 文档）。
- **重构实践**：`app` 拆分为 `boot/shared/console/managed/live_status/platforms`；
  共享 `proto` crate 消除重复;统一 `wait_or_stop`；平台注册表收敛装配。
- **运行**：`scripts\start-danmaku-stack.ps1` 隐藏启动托管进程 + 托盘；`-Console` 可调试；
  `start-rust.cmd` 无托盘常驻。

## 六、关键设计取舍

- **阻塞线程而非 async**：更贴近原产品、取消简单、连接器隔离；代价是高并发平台数时线程数线性增长
  （当前 5 平台 + 主循环 + 配置/控制台/看门狗，完全可接受）。
- **手写 protobuf**：B站/快手协议无公开 `.proto` 或字段不稳定，自写 varint/字段解析更可控，
  并把共用部分抽到 `proto` crate。
- **外部引擎/进程**：抖音采集服务、语音桥、Edge CDP 都作为外部依赖，程序只守契约，
  避免把 Tensor/浏览器/Go 服务塞进 Rust 二进制。
- **引擎无关的 TTS**：只认“POST 返回 WAV”的 HTTP 桥，不绑定具体模型；SAPI 作为零依赖兜底。
- **容错配置**：宁可宽容解析、逐字段回退，也不因一个类型写错让整个程序起不来。
- **界面取舍**：弹幕窗口独立进程，关闭不影响采集；托盘托管 + 看门狗，避免“看不见但还在跑”。

## 七、相比早期原型的技术改进

本项目在早期原型的基础上重新实现，保留其已验证的协议行为与策略语义，并做了以下扩展与加固：

**平台与业务**
- 新增快手平台（页面 stream-id → GraphQL token → WebSocket protobuf）；礼物名称来自公开 `allgifts`
  目录，价值在礼物面板接口有则带；进场由系统提示关键字推断。
- 事件统一携带 `uid`（抖音 `sec_uid`/`id`、B站 `uid`、YouTube `authorChannelId`），并写入 DH
  `extra.uid`、事件流与弹幕窗口；VIP/去重优先按 uid。
- 抖音开播/下播检测（5s 轮询 + 连续两次去抖），通知写入日志、事件流与窗口。
- 抖音/B站直播间热切换：约 1–3 秒重连，不重启进程与 TTS。

**可观测与交互**
- 新增结构化事件流 `127.0.0.1:8796`（JSON Lines）和独立弹幕窗口：类型过滤、搜索防抖、暂停/继续、
  复制；最新在最前、最多 200 条、双缓冲、滚动位置保持、断线自动重连。
- 托盘新增「切换直播间」「显示弹幕窗口」。

**运维与稳定性**
- 托盘=应用本体：退出停止朗读器、采集器、弹幕窗口和本栈启动的语音服务；心跳看门狗、单实例、
  Ctrl+C/哨兵优雅退出并回收 `douyinLive`。
- `reader.log` 20MB×3 轮转；SAPI 合成有超时；SAPI 文件命名
  `<直播间名称>-<房号>-<时间戳>-<序号>.wav`，只保留最近 5 个。
- 默认隐藏托管启动，保留 `-Console` 可见调试。

**TTS 与配置**
- TTS 桥引擎无关、路径可配，移除 OmniVoice/端口硬编码，SAPI 作为零依赖兜底。
- 配置容错与热加载保留；启用/端口/Cookie 等结构性变更提示重启。

**工程质量**
- Rust workspace 12 个 crate（约 1.0 万行），类型安全与模块边界更清晰。
- Rust 侧 85 个单元测试，覆盖协议、策略、TTS、看门狗与事件流。
- 模块化（boot/shared/console/managed/live_status/platforms）、共享 protobuf crate、
  统一等待辅助、平台注册表。
- GitHub Actions CI + `v*` 标签自动 Release（当前 v0.3.1）。

同时**保留**早期原型的关键设计与边界：协议适配思路、策略管线语义（昵称/过滤/去重/连击/VIP/模板/节流）、
外部进程（douyinLive、语音桥、Edge CDP）以及 PowerShell 托盘/启动脚本（ADR-002）。
扩展的代价是代码规模与维护面增加；快手进场/礼物价值、视频号礼物等仍需真实环境进一步验证。

## 八、局限与后续

- 快手进场依赖系统提示关键字推断；礼物价值取决于礼物面板接口是否返回，未在真实开播+登录环境校准；
- 视频号只解析评论，礼物尚未覆盖；视频号/抖音的部分页面/接口会受风控影响；
- 各平台真实端到端仍需账号/房间/Cookie 环境验证；
- SAPI 音色较机械，生产环境建议使用外部语音桥；
- 可继续做：Rust 原生 GUI/托盘（替代 PowerShell）、失败重试与指标上报、更多平台协议适配。

## 九、结语

这个项目的核心不是“把五个协议都写一遍”，而是把**协议差异收敛在连接器内、把业务策略收敛成纯状态机、
把运维语义收敛到托盘与看门狗**。Rust 的强类型与所有权让并发边界、错误路径和资源回收更可控；
模块化与共享 crate 让新增平台从“散点修改”变成“加一个模块 + 注册一项”。

如果你也在做直播互动/数字人输入层，这套“连接器 → 归一化 → 策略 → 双输出 → 可观测”的分层可以直接复用。

最后，感谢所有开源弹幕/直播采集项目的作者与社区：没有他们在协议适配与产品行为上的探索，
就没有这次 Rust 重写的基础。