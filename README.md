# pi-session-toolkit

Pi CLI 会话管理工具集：让 pi / omp 的历史会话集中存储、统一管理，并在 Zed 编辑器里恢复对话。

## 包含两个工具

### 1. `pi-acp-bridge/` — Zed ACP 桥接器（Rust）

把 Pi CLI（`pi --mode rpc`）桥接为 Zed 的 ACP 外部 agent：

- **历史会话统一管理**：`session/list` 扫描集中目录下全部 `.jsonl`（兼容 pi 与 omp 两种 session 格式），出现在 Zed 的 Thread History
- **选中恢复对话**：`session/load` 恢复历史会话并回放完整对话（用户消息 / 助手回复 / 思考内容 / 工具调用）
- **权限弹窗桥**：pi 扩展拦截写类/执行类工具 → ACP `session/request_permission` 在 Zed 弹窗批准/拒绝
- **权限执行模式**：`ask`（每次弹窗）/ `auto`（自动放行），Zed 配置下拉切换，立即生效
- **模型选择**：Zed 下拉切换 pi 的全部可用模型与思考等级（off…max）
- 取消 / 关闭 / 删除会话

```
Zed Agent Panel ← ACP v1(stdio) → pi-acp-bridge.exe(Rust)
   ← pi RPC(JSONL stdio) → pi --mode rpc --session-dir <dir>
```

### 2. `pi-session-manager/` — 独立 HTML 会话管理器

单文件 `pi-session-manager.html`，浏览器直接打开（Chrome/Edge，File System Access API）。三栏布局管理本地会话：搜索 / 排序 / 归档 / 备注 / 分类 / 生成恢复命令（PowerShell 一键恢复）/ 导出索引。纯本地，不上传任何数据。

## 快速开始

详见 **[AGENTS.md](AGENTS.md)** —— 面向执行者的完整安装部署手册（可直接交给 AI agent 执行）。

## 协议与许可

- ACP: [Agent Client Protocol](https://agentclientprotocol.com/)
- Pi: [pi-coding-agent](https://github.com/earendil-works/pi)

MIT License（见各组件源码头）。
