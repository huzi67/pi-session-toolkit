// zed-permission.ts — pi 侧扩展：把工具调用确认桥接到 Zed ACP 权限弹窗。
// 工作原理：pi RPC 模式下 ctx.ui.confirm/select 通过 extension_ui 子协议发给客户端
// （即 pi-acp-bridge），bridge 转为 ACP session/request_permission 展示在 Zed 中。

import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import fs from "fs";

/** 需要用户确认的工具（读类工具直接放行）。 */
const NEEDS_CONFIRM = new Set([
  "edit",
  "write",
  "powershell",
  "bash",
  "cmd",
  "delete",
  "move",
  "kill",
]);

/** 读取当前权限模式（由桥写入的 mode 状态文件），默认 ask。 */
function currentMode(): "ask" | "auto" {
  try {
    const f = process.env.PI_ACP_MODE_FILE;
    if (!f) return "ask";
    const j = JSON.parse(fs.readFileSync(f, "utf8"));
    return j.mode === "auto" ? "auto" : "ask";
  } catch {
    return "ask";
  }
}

/** 安全截断参数预览。 */
function preview(input: unknown, max = 1500): string {
  try {
    const s = JSON.stringify(input, null, 2) ?? "";
    return s.length > max ? s.slice(0, max) + "\n…（截断）" : s;
  } catch {
    return String(input);
  }
}

export default function (pi: ExtensionAPI) {
  pi.on("tool_call", async (event, ctx) => {
    const name = event.toolName;
    if (!NEEDS_CONFIRM.has(name)) return;
    // auto 模式：直接放行，不发 blocking confirm（避免无谓的 input_needed 通知与权限弹窗）
    if (currentMode() === "auto") return;
    // ask 模式：confirm 会转发给 bridge → Zed 权限弹窗
    const ok = await ctx.ui.confirm(
      `允许执行工具「${name}」？`,
      preview(event.input),
    );
    if (!ok) {
      return { block: true, reason: "用户在 Zed 中拒绝了该工具调用" };
    }
  });
}
