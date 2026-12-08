# pi-session-toolkit 安装部署手册

> 本文档面向执行者（AI agent 或人）。在新机器上按步骤执行即可完成 Zed + Pi 的 ACP 桥接部署。
> 全程约 10 分钟。所有步骤均为 Windows 环境（PowerShell）。

## 架构一图流

```
Zed Agent Panel
  │ ACP v1（JSON-RPC 2.0 over stdio）          ← Zed 通过 settings.json 的 agent_servers 拉起
  ▼
pi-acp-bridge.exe（本仓库 Rust 桥）
  │ pi RPC（JSONL over stdio）＋文件系统扫描      ← 每个 ACP 会话一个 pi 子进程
  ▼
pi --mode rpc --session-dir <SESSIONS_DIR>      ← pi CLI 的 RPC 模式
```

## 前置条件检查

在新机器上确认以下工具已安装（没有的先装）：

```powershell
# 1. Rust 工具链（rustup）
rustc --version    # 需要 >= 1.80；没有则装：https://rustup.rs
rustup target list --installed   # 确认有 x86_64-pc-windows-msvc

# 2. Node.js（pi CLI 运行环境）
node --version     # 需要 >= 18

# 3. pi CLI
pi --version       # 没有则装：npm i -g @earendil-works/pi-coding-agent

# 4. Zed 编辑器
zed --version      # 没有则装：https://zed.dev

# 5. git
git --version
```

## 第一步：决定集中存储目录

选一个目录作为 pi 会话的集中存储位置（下文记作 `<SESSIONS_DIR>`）。推荐同步盘，便于多机器共享：

- 本机示例：`C:\OneDrive\PiSessions`（OneDrive 同步）
- 纯本地也行：`D:\PiSessions`

> **注意**：`<SESSIONS_DIR>` 里 pi 会平铺存储 `*.jsonl` 会话文件（自定义 sessionDir 模式下不按项目建子目录）。

### 配置 pi 的 sessionDir（可选但推荐）

编辑 pi 全局配置 `%USERPROFILE%\.pi\agent\settings.json`，加入：

```jsonc
{
  "sessionDir": "<SESSIONS_DIR>"   // 例: "C:\\OneDrive\\PiSessions"
}
```

这样 pi TUI 和桥写同一个目录，历史互通。改完需重启正在运行的 pi。

### 迁移已有历史会话（如有）

如果这台机器已有 pi/omp 历史会话分散在默认位置，把它们合并进 `<SESSIONS_DIR>`（**平铺**到根目录，不要带子目录）：

```powershell
# pi 官方默认位置：%USERPROFILE%\.pi\agent\sessions\<--C--项目编码-->\*.jsonl
# omp 位置：%USERPROFILE%\.omp\agent\sessions\<--C--项目编码-->\*.jsonl
# 逐个把子目录里的 *.jsonl 直接复制到 <SESSIONS_DIR> 根目录（文件名含唯一 ID，平铺不冲突）
```

> ⚠️ omp 会话的 jsonl 第一行可能是 `{"type":"title"...}` 而非 session header，pi 无法识别。迁移时需把 `{"type":"session",...}` 行提升到文件第一行。本仓库 `pi-acp-bridge/` 的 `src/sessions.rs` 兼容两种格式（扫描时自动识别），所以**仅当需要在 pi TUI 里恢复 omp 会话时才必须提升**；只在 Zed 里用则不影响。

## 第二步：获取并构建桥

```powershell
# 克隆仓库
git clone https://github.com/huzi67/pi-session-toolkit.git
cd pi-session-toolkit\pi-acp-bridge

# 构建 release（同步权限扩展到 exe 同目录）
.\build.ps1
# 产物：target\release\pi-acp-bridge.exe
#      target\release\extension\zed-permission.ts
```

> 如果 exe 被运行中的 Zed 桥进程占用导致构建失败，`build.ps1` 会自动 rename 旧 exe 再构建（运行中的进程不受影响，下次拉起 agent 时用新版）。

## 第三步：配置 Zed

编辑 Zed 的 `settings.json`（Windows 位置：`%APPDATA%\Zed\settings.json`），在 `agent_servers` 中加入：

```jsonc
{
  "agent_servers": {
    "pi-sessions": {
      "type": "custom",
      "command": "<仓库路径>\\pi-acp-bridge\\target\\release\\pi-acp-bridge.exe",
      "args": [],
      "env": {
        // sessionDir 一般无需配置：桥自动读取 pi 全局配置（~/.pi/agent/settings.json 的 sessionDir）。
        // 仅当要给桥显式覆盖时才设置："PI_ACP_SESSIONS_DIR": "<SESSIONS_DIR>",
        // pi 连模型走代理可能出问题，清空（按需保留）
        "HTTP_PROXY": "", "HTTPS_PROXY": "", "ALL_PROXY": "",
        "http_proxy": "", "https_proxy": "", "all_proxy": ""
      },
      // 新线程默认模型与思考等级（可选）
      "default_config_options": {
        "model": "kimi-coding/k3",
        "thought_level": "max"
      }
    }
  }
}
```

环境变量说明：

| 变量 | 默认 | 说明 |
|---|---|---|
| `PI_ACP_SESSIONS_DIR` | `C:\OneDrive\PiSessions` | pi 会话集中存储目录（与 pi settings.json 的 sessionDir 保持一致） |
| `PI_ACP_PI_BIN` | 自动解析 | pi 可执行入口覆盖（Windows 下默认自动解析 npm shim 为 `node …\cli.js`） |
| `PI_ACP_PERMISSION_EXTENSION` | 自动发现 | 权限扩展 `.ts` 绝对路径（默认找 exe 同目录 extension/） |

## 第四步：重启 Zed 并验证

1. 重启 Zed。
2. Agent Panel → 新建线程 → 选择 **pi-sessions** agent。
3. 发一句话测试对话。
4. **导入历史**：Threads Sidebar（侧栏）→ 底部时钟图标（Thread History）→ **Import Threads** → 选 pi-sessions → 全部历史会话出现在列表，选中即恢复。

## 验证（可选，开发者）

```powershell
cd pi-acp-bridge
python test_smoke.py       # initialize/list/new/close/load 回放（7 pass）
python test_modes.py       # modes/config options/模型切换（7 pass）
python test_permission.py  # 权限弹窗链路（5 pass）
python test_auto_select.py # auto 模式 select 仍弹窗（5 pass）
```

> 测试会真实调用 LLM（消耗少量 token）。测试会话残留会自动清理。

## 功能速查

| 功能 | 位置 / 操作 |
|---|---|
| 历史会话列表 | Thread History → Import Threads |
| 恢复历史对话 | 选中导入的线程 |
| 权限模式切换 | Agent Panel 配置下拉「权限模式」（ask/auto） |
| 模型切换 | Agent Panel 配置下拉「模型」 |
| 思考等级 | Agent Panel 配置下拉「思考等级」 |
| 中断当前运行 | Zed 的 cancel 按钮（session/cancel） |
| thinking 默认展开 | settings.json `"agent": { "thinking_display": "always_expanded" }` |

## 常见问题

**Q: Zed 里看不到 pi-sessions agent？**
A: 检查 settings.json 的 command 路径是否正确、JSONC 语法是否合法（尾逗号）。Zed 设置是热加载，改完即生效。

**Q: 权限弹窗不弹/每次执行都弹系统通知？**
A: 确认 `extension\zed-permission.ts` 与 exe 在同一目录（build.ps1 已同步）。权限模式切到 `auto` 时工具直接执行不弹窗；切到 `ask` 时弹窗。

**Q: Import Threads 列表是空的？**
A: 检查 `PI_ACP_SESSIONS_DIR` 环境变量指向的目录里有 `*.jsonl` 会话文件（pi 的 sessionDir）。pi 会话文件第一行必须是 `{"type":"session",...}`。

**Q: thinking 内容是折叠的？**
A: settings.json 里 `"agent": { "thinking_display": "always_expanded" }` 设为默认展开（可选 auto/preview/always_expanded/always_collapsed）。

## 许可

MIT
