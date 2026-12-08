# pi-acp-bridge

把 **Pi CLI** 桥接为 Zed 编辑器的 **ACP 外部 agent**，让 Pi 的历史会话在 Zed 的 Agent Panel 里统一管理与恢复对话。

```
Zed Agent Panel
  │ ACP v1（JSON-RPC 2.0 over stdio）
  ▼
pi-acp-bridge.exe（Rust 单文件）
  │ pi RPC（JSONL over stdio）+ 文件系统扫描
  ▼
pi --mode rpc --session-dir <SESSIONS_DIR>
  （每个 ACP 会话一个独立 pi 子进程；<SESSIONS_DIR> 自动读取 pi 全局配置，可用 PI_ACP_SESSIONS_DIR 覆盖）
```

## 功能

| 能力 | 说明 |
|---|---|
| session/list | 扫描 `<SESSIONS_DIR>\*.jsonl`，统一列出 pi + omp 历史会话（标题含 pi `session_info` 与 omp `title` 两种来源），按最近活动排序 |
| session/new | 在 Zed 项目目录启动新 pi 会话 |
| session/load | 恢复历史会话并**回放完整对话**（用户消息 / 助手回复 / 思考内容 / 工具调用） |
| session/prompt | prompt 转发 + 实时流式事件映射（text/thinking chunk、工具调用状态、通知） |
| 工具权限弹窗 | pi 扩展 `extension/zed-permission.ts` 拦截写类/执行类工具 → `ctx.ui.confirm` → 桥转为 ACP `session/request_permission`，在 Zed 里弹窗批准/拒绝 |
| **权限执行模式** | `ask`（每次弹窗）/ `auto`（自动放行）。两种方式暴露：ACP `modes` 字段 + config option `权限模式`（category=Mode，与模型下拉并列） |
| **模型选择** | config option `model`（下拉列出 pi 全部可用模型）+ `thought_level`（off/minimal/low/medium/high/xhigh/max），切换实时调用 pi 的 set_model / set_thinking_level |
| **交互式提问** | ask_user_question 等 `select`/`input` 请求走 ACP elicitation 表单（支持选项 + “Type something.” 自定义文本输入）；client 不支持时回退权限对话框样式 |
| **token 用量显示** | 回合结束与恢复会话时通过 `session/update` 的 `usage_update` 推送上下文窗口占用（used/size）与累计成本，Zed 在 Agent Panel 线程头部显示。数据来自 pi `get_session_stats`，与 pi footer 同一口径 |
| session/cancel | 中断当前运行（pi `abort`） |
| session/close | 关闭并清理 pi 子进程 |
| session/delete | 删除历史会话 jsonl 文件 |

与 npm 的 `pi-acp` 适配器相比的差异：全量列表（121 个，含 omp 合并历史）、close 能力、权限弹窗桥、中文文案。

## 构建

```powershell
.\build.ps1          # release：target\release\pi-acp-bridge.exe
.\build.ps1 -Debug   # debug
```

构建会同步 `extension/zed-permission.ts` 到 exe 同目录的 `extension/`（桥按候选路径自动发现）。

## Zed 配置

`settings.json` 中注册（已配置好，供参考）：

```jsonc
"agent_servers": {
  "pi-sessions": {
    "type": "custom",
    "command": "<仓库路径>\\pi-acp-bridge\\target\\release\\pi-acp-bridge.exe",
    "args": [],
    // sessionDir 无需在此配置：桥自动读取 pi 全局配置（~/.pi/agent/settings.json 的 sessionDir）。
    // 仅当要显式覆盖时才设置 "PI_ACP_SESSIONS_DIR"。
    "env": {
      "HTTP_PROXY": "", "HTTPS_PROXY": "", "ALL_PROXY": "",
      "http_proxy": "", "https_proxy": "", "all_proxy": ""
    },
    "default_config_options": {
      "model": "kimi-coding/k3",
      "thought_level": "max"
    }
  }
}
```

在 Zed Agent Panel 的新线程下拉中选择 **pi-sessions**。历史会话通过 Threads Sidebar → Thread History → **Import Threads** 导入后选中即可恢复对话。

## 环境变量

| 变量 | 默认 | 说明 |
|---|---|---|
| `PI_ACP_SESSIONS_DIR` | 见说明 | pi 的 sessionDir。优先级：本环境变量 > pi 全局配置 `~/.pi/agent/settings.json` 的 `sessionDir` > pi 默认目录 `~/.pi/agent/sessions` |
| `PI_ACP_PI_BIN` | 自动解析 | 完整覆盖 pi 入口（默认 Windows 下解析 npm shim 为 `node …\cli.js`） |
| `PI_ACP_PERMISSION_EXTENSION` | 自动发现 | 权限扩展绝对路径 |

## 测试

```powershell
python test_smoke.py       # initialize / list / new / close / load 回放
python test_prompt.py      # prompt 流式 + cancel
python test_permission.py  # 权限弹窗链路（client 自动放行）
```

## 目录结构

```
src/main.rs      ACP handlers（initialize/list/new/load/prompt/cancel/close/delete）+ 权限桥
src/pi.rs        pi RPC 子进程：spawn、命令通道、事件广播、extension_ui 捕获
src/sessions.rs  jsonl 扫描（pi + omp 双来源标题解析）
src/mapping.rs   pi 事件流/历史消息 → ACP SessionUpdate 映射
extension/zed-permission.ts  pi 侧权限扩展（tool_call → ctx.ui.confirm）
```
