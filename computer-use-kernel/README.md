# CUAKernel —— AGI Mizar Computer Use Swift 内核

完全仿照 ChatGPT 应用（`com.openai.sky.CUAService`）那套 computer-use 的工具契约做的**独立实现**：
同样的工具名、同样的参数语义（元素索引 + 截图坐标 + AX 文本），但**不依赖 ChatGPT**，可以挂到任何
MCP 宿主上。这里的本仓库副本是 **AGI Mizar 的唯一 sidecar 源码**；工作区根目录旧
`computer-use-kernel/` 已退役，只用于迁移核对。

- 语言/形态：Swift Package，产出 `cua-mcp`（stdio MCP 服务）、`cua`（CLI）、`CUACore`（可嵌入的库）
- 平台：macOS 14+（ScreenCaptureKit / Accessibility API）
- 依赖：无第三方库
- 完整体检报告与设计取舍：[`../docs/desktop/chatgpt-computer-use-universal-2026-11-17.md`](../docs/desktop/chatgpt-computer-use-universal-2026-11-17.md)

## 为什么不是「直接复用 ChatGPT 的」

那套引擎的本地 IPC 只接受「祖先进程是 ChatGPT / Codex / Atlas 应用」的客户端，DSH、AGI Mizar、
脚本拉起来的进程一律被拒（详见报告的 §2，附四条可复现证据）。所以只能照契约重做内核。

## 工具面

**前 11 个与 ChatGPT 一一对应**（名字、参数、描述尽量逐字保留，换掉实现后提示词与模型习惯不用改）：

| 工具 | 说明 |
|---|---|
| `list_apps` | 运行中 + 已安装应用（名字 / bundle id / 路径 / 窗口数） |
| `get_app_state` | **每轮先调**：返回 key window 的 AX 文本树 + 截图 + 元素索引；支持 `query`/`disable_diff` |
| `click` | 按 `element_index` 或截图像素 `x/y` 点击；支持 `click_count`/`mouse_button`/按住修饰键 |
| `perform_secondary_action` | 执行元素暴露的次要 AX 动作 |
| `set_value` | 写 AXValue（不支持时退回「聚焦 + 全选 + 输入」） |
| `select_text` | 按文本选中 / 把光标放到文本前后（`prefix`/`suffix` 消歧） |
| `scroll` | 在元素上按方向滚动 N 页 |
| `drag` | 截图像素坐标拖拽（插值合成拖拽事件） |
| `press_key` | xdotool 风格键名：`Return` / `super+c` / `shift+Up` / `KP_0` |
| `type_text` | Unicode 直塞（中文可用，不出候选词） |
| `paste` | 纯文本 / Markdown / HTML 粘贴（对应它的 JS 面 `paste`，MCP 面原本缺这个） |

**扩展 8 个**（它的 macOS 面没有、通用工具箱需要）：

| 工具 | 说明 |
|---|---|
| `cua_get_screenshot` | 窗口 / 全屏截图，独立于 `get_app_state` |
| `cua_list_windows` | 窗口枚举（id / 标题 / 位置尺寸） |
| `cua_activate_window` | 激活窗口（跨桌面空间需要） |
| `cua_launch_app` | 不经 shell 启动应用并等窗口 |
| `cua_clipboard` | 剪贴板读写 |
| `cua_key_hold` | 按住 / 松开按键（组合拖选） |
| `cua_stop` | 松开所有按住的东西（中断兜底） |
| `cua_permissions` | 报告辅助功能 / 屏幕录制权限 |

## 与 ChatGPT 版的差异（有意为之）

| 维度 | ChatGPT | 本内核 |
|---|---|---|
| 授权门 | IPC 只认 OpenAI 应用祖先 | 不设祖先门；用 `CUAPolicy`（白名单/黑名单/敏感应用）+ `CUAApprovalProvider`（宿主接自己的审批流） |
| 动作范围 | 单应用 + key window | 单应用 + key window（同语义），另有窗口枚举/激活/桌面截图扩展 |
| 元素索引 | 每轮重排 | 每轮重排 + **过期检测**（角色/位置变了就返回 `STALE_ELEMENT`，要求重新读状态） |
| 截图 | 目标窗口 + 其它窗口打码 | 只截目标窗口（SCK 窗口级捕获，天然不含其它窗口） |
| 语音 | `SKY_ENABLE_AUDIO` | 未实现（需要模型侧支持，暂不做） |
| 平台 | macOS（Linux 另有） | macOS；Windows/Linux 需另做后端 |

## 快速开始

```bash
swift build                       # 调试构建
swift test --scratch-path /tmp/cua-test  # 单元测试，不启动产品、不申请 TCC
./scripts/build-smoke.sh          # 宿主架构最小构建冒烟
./scripts/build-smoke.sh --universal
./scripts/broker-contract-smoke.sh # 只验 --broker 启动禁令，不碰 GUI/TCC
python3 scripts/cancel_contract_smoke.py # 读取 cua-contract.json，验 handshake + SIGUSR1 → CANCELLED → cua_stop 复位
./scripts/broker-parent-smoke.sh  # 合成 Ad-hoc .app：doctor 可读、packaged --broker 必须拒绝
./scripts/build.sh                # 宿主架构 release 构建
./scripts/build.sh --universal    # build/universal/cua-mcp 为 arm64 + x86_64
./scripts/build.sh --app          # 仅本机开发：ad-hoc CUA.app，不可发布

./.build/release/cua doctor       # 权限自检
./.build/release/cua apps --running
./.build/release/cua state Xcode --no-shot
./.build/release/cua shot Xcode
```

权限（首次会弹系统授权，授予**启动它的宿主应用**即可）：

- 辅助功能（Accessibility）：读 AX 树、合成键鼠
- 屏幕录制（Screen Recording）：截图

`scripts/smoke_mcp.py` 会真的操作 GUI，需要用户先准备应用、授予 TCC；它不属于构建门禁，
也不应在无人值守的 smoke 里运行。

## 生产启动边界

生产包只从 AGI Mizar 的 `Contents/Resources/cua-mcp` 启动 sidecar。宿主/broker 是唯一 MCP
client；Agent、DSH、Codex、Claude Code 都不能直连这个 sidecar。`scripts/run-mcp.sh` 只保留为
本机开发入口，不作为生产安装或客户端配置。

生产 sidecar 必须以显式 `--broker` 启动：

```bash
Contents/Resources/cua-mcp --broker
```

`--broker` 下禁止 `--save-screenshots` 和 `--policy`，并强制：

- 原始窗口帧/截图只在内存中存在，不落盘；
- 敏感应用始终拒绝，不能由本地策略文件覆盖；
- `get_app_state` 和所有动作只接受精确 `appBundleId + windowId`，不接受应用名、路径或模糊匹配；
- 动作在进入 AX/CGEvent 之前，重新从 `CGWindowCatalog` 核验 `windowId` 的实际 owner PID 与
  bundle id；任何缺失、换 owner、换 Space、不可见或非 layer 0 都 fail closed；
- `stateEpoch`/`snapshotId` 不匹配返回 `STALE_ELEMENT`，窗口变化返回 `WINDOW_GONE`；
- `cua_stop` 同时释放键鼠并丢弃全部 Swift session 快照。

开发/调试仍使用显式 dev 入口：

```bash
./scripts/run-mcp.sh
swift run cua-mcp --dev
swift run cua state Notes --no-shot
```

直接运行 `cua-mcp` 而不带 `--broker` 或 `--dev` 会以退出码 2 拒绝启动。
位于 `.app/Contents/Resources/` 的 sidecar 即使显式传 `--dev` 也拒绝启动，只接受 `--broker`。
dev 入口保留旧的应用名/路径解析和 CLI 调试能力；它不属于生产 Agent 路径。

包内 `--broker` 还要求父进程身份验证通过：

- sidecar 自己必须位于 canonical `<App>.app/Contents/Resources/cua-mcp`；
- `Contents/Info.plist` 的 `CFBundleExecutable` 必须对应精确的 `Contents/MacOS/<name>`；
- 父 PID 必须是 live Developer ID hardened 主程序，Team 与 sidecar 相同，且
  `SecCodeInfoMainExecutable` 精确等于 Info.plist 推导路径；
- Security.framework 校验前后 `getppid()` 必须不变；父进程退出后 stdio EOF 路径会执行
  `CUAService.stop()` 清理 session 和残留输入；
- 未打包 scratch `--broker` 仍可用于开发测试；包内 `--doctor` 不经过父身份 MCP 启动门。

本机无 Developer ID 正路径签名环境时，只能验证纯策略和 Ad-hoc negative smoke；不得把
`broker-parent-smoke.sh` 的拒绝结果说成正式 Developer ID 包已通过。

### 取消与 takeover 边界

正常 takeover / stop 不允许把 hard kill 当取消通道。生产 broker 对本地子进程使用：

1. 向 `cua-mcp` 发送 `SIGUSR1`。DispatchSource 只把共享取消状态翻成 cancelled；
   信号上下文不执行 AX、截图、CGEvent、剪贴板或日志 I/O。
2. 等待当前 MCP 调用返回。动作在入口、关键 AX/CGEvent/剪贴板输出前和返回前检查取消；
   drag/type 在循环中检查，截图枚举等待有 5 秒上限并在超时前检查取消。
3. 当前调用退出后，broker 通过现有 MCP `cua_stop` 扩展做清理边界：同进程释放键/鼠标、
   清空 session、复位取消状态。broker 不得随后重放已取消调用，必须失效旧 epoch/snapshot。
4. `cua_stop` 本身不检查取消，因为它是唯一允许复位 flag 的清理入口；若 `cua_stop` 也失败，
   才进入故障恢复，不用 SIGTERM/SIGKILL 伪装成成功取消。

paste 最多 1 MiB UTF-8；写剪贴板后记录 `NSPasteboard.changeCount`，用 `defer` 在 success/error/cancel
路径都等待 250 ms，只有 changeCount 仍等于本次写入值才恢复。期间用户或其他应用新复制的内容优先，
不会被 agent 覆盖。broker 模式拒绝 `restore_clipboard=false`；直接 dev sidecar 仍保留这个显式调试
选项，但生产 Agent 不能绕过所有权恢复。
drag 最多 64 step / 2 秒。broker 模式截图在截图端到端安全尚未验证前保持关闭，`cua_get_screenshot`
和 `include_screenshot=true` 都 fail closed。

### Secure AX 与截图红线

- 读取 `AXValue` 前先检查 role、subrole、属性名和已知 secure/protected 属性；`AXSecureTextField`、
  secure subrole、`AXProtectedContent` 等一律视为 secure。
- value-bearing role 如果拿不到属性名，无法证明安全，同样按 secure 处理。
- secure 节点在 AX 树中只输出 `[secure]`，不输出 title/value；set_value、select_text、
  perform_secondary_action、paste 拒绝 secure target。type_text/press_key 无法确认 focused
  element 安全属性时 fail closed。
- broker 模式截图仍关闭。当前不能对任意 App 证明 secure field 枚举完整、窗口遮挡稳定、
  窗口绑定在截图前后不变，因此不启用整条截图链。
- `CUAScreenshotRedaction` 只有纯 helper：point → pixel 遮罩、裁剪、黑块覆盖、最长边 1600、
  JPEG quality 0.8 和 synthetic tests。它不等于生产截图已安全启用。
- `cua` / dev 截图也不再回退到 `/usr/sbin/screencapture`；SCK 失败直接拒绝，避免开发路径产生
  未验证安全性的原始帧。

### Agent ↔ broker 状态契约

Rust Agent MCP 只读取 `structuredContent`，不得解析 `get_app_state` 的格式化文本。camelCase
Agent 参数由 Rust 严格校验，再转换成 `cua-mcp` 的 snake_case 参数；未知字段、错误类型、互斥参数
同给都会直接拒绝。

`list_apps` 同样返回结构化 `apps[]`，每个 app 带 `name/bundleId/path/pid/isRunning/windows[]`；
每个 window 带正整数 `id`、`pid`、`title`、`frame`、`isOnScreen`。Agent 选择目标后必须把
`bundleId` 原样作为下一次 `appBundleId`，不得用显示名或路径代替。

`get_app_state` 的 `structuredContent`：

```json
{
  "app": { "bundleId": "com.apple.Notes", "name": "Notes", "pid": 123 },
  "window": {
    "id": 456,
    "pid": 123,
    "title": "Note",
    "frame": { "x": 10, "y": 20, "width": 800, "height": 600 },
    "scale": 2,
    "isOnScreen": true
  },
  "stateEpoch": 7,
  "snapshotId": "snapshot-7",
  "screenshot": { "present": true, "width": 1600, "height": 1200, "scale": 2 },
  "elements": { "count": 42, "changed": 5 }
}
```

Agent 参数类型固定为：`appBundleId: string`（大小写敏感的精确 bundle id）、
`windowId: integer`（CGWindowID/UInt32）、`stateEpoch: integer`、`snapshotId: string`。
除 `list_apps` 外，`get_app_state` 必带 `appBundleId + windowId`；其余 9 个动作必带
`appBundleId + windowId + stateEpoch + snapshotId`。

字段映射保持现有 Swift 工具形状：`elementIndex -> element_index`、`clickCount -> click_count`、
`mouseButton -> mouse_button`、`maxDepth -> max_depth`、`maxNodes -> max_nodes`、
`fromX/fromY/toX/toY -> from_x/from_y/to_x/to_y`、`restoreClipboard -> restore_clipboard`。
`click` 必须且只能在 `elementIndex` 与 `x+y` 中选择一种；`scroll` 使用
`elementIndex + direction + pages`，不再接受误导性的 `deltaX/deltaY`。

打包顺序：

1. `scripts/build.sh --universal` 构建并验证 `build/universal/cua-mcp`；
2. 打包脚本把它 stage 到 `crates/agi-app/resources/cua-mcp`，Tauri 再放进 `.app/Contents/Resources/cua-mcp`；
3. 发布签名先用 Developer ID + hardened runtime + timestamp 签内层 `cua-mcp`，再签外层 `.app`；
4. 禁止从工作区 `.build/`、`~/.agi-mizar/tools/` 或运行时 `swift build` 加载生产 sidecar。

`cua` 是调试/脚本 CLI，保留但不进入生产 Agent 工具面。

## 语义（和 ChatGPT 一样，别偷懒）

1. 每个 assistant turn，先 `get_app_state(app)`；
2. 只用这次返回的**元素索引**，或截图上的**像素坐标**；
3. 界面变了就重新 `get_app_state`，不要拿旧索引猜（内核会返回 `STALE_ELEMENT`）；
4. `click` 的 `x/y`、`drag` 的四个坐标都是**截图像素**，内核按窗口所在屏的 scale 换算成 point。

## 目录

```
Sources/CUACore/           内核（可嵌入）
  AXElement.swift          AX 取值/设值/动作
  AXTree.swift             树采样、剪枝、可见区过滤、索引、diff
  AppCatalog.swift         应用枚举/解析/启动
  Capture.swift            ScreenCaptureKit + screencapture 兜底
  Input.swift              鼠标/键盘/拖拽/滚轮 + 键名解析
  TextEditing.swift        设值、按文本选中、粘贴
  Pinboard.swift           剪贴板 + Markdown→HTML
  Policy.swift             策略 + 审批
  CUAService.swift         门面（会话、过期检测、坐标换算）
  MCP/                     JSON-RPC、工具 schema、服务端
Sources/cua-mcp/           stdio MCP 入口
Sources/cua/               CLI
Tests/CUACoreTests/        单元测试
scripts/build.sh           构建/打包
scripts/build-smoke.sh     无 GUI 的最小构建冒烟
scripts/smoke_mcp.py       端到端冒烟（真点真打字）
```

## 已知限制

- AX 树质量取决于目标应用（Electron/Canvas/游戏自绘会差），此时只能靠截图 + 坐标。
- 坐标空间两套：AX 是 point，截图是 pixel（Retina 2×）；换算写在 `CUAService` 里。
- 输入法：Unicode 直塞不走 IME，中文能进但不弹候选词。
- 锁屏 / 远程桌面下 AX 为空，会返回 `WINDOW_NOT_FOUND` 或 `AX_EMPTY` 类错误而不是瞎猜。
- 单进程单线程语义：MCP 服务按行串行处理；宿主不要并发调用同一个 `cua-mcp` 实例。
- 音频录制未实现（ChatGPT 版也是环境变量 + 白名单才开）。
