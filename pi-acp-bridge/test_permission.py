# 权限桥链路测试：prompt 触发 powershell 工具 → pi extension confirm → bridge 权限请求 → client 放行
import json, subprocess, threading, time, sys

BIN = r"C:\OneDrive\PiSessions\pi-acp-bridge\target\release\pi-acp-bridge.exe"

proc = subprocess.Popen([BIN], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
    stderr=subprocess.PIPE, text=True, encoding="utf-8", errors="replace")
msgs = []
stderr_buf = []
def reader():
    for line in proc.stdout:
        line = line.strip()
        if line:
            try: msgs.append(json.loads(line))
            except: pass
def stderr_reader():
    for line in proc.stderr:
        stderr_buf.append(line.rstrip())
threading.Thread(target=reader, daemon=True).start()
threading.Thread(target=stderr_reader, daemon=True).start()

req_id = 0
def send_raw(method, params=None, expect_id=None):
    global req_id
    req_id += 1
    rid = expect_id or f"q{req_id}"
    m = {"jsonrpc": "2.0", "id": rid, "method": method}
    if params is not None: m["params"] = params
    proc.stdin.write(json.dumps(m) + "\n"); proc.stdin.flush()
    return rid

def wait_for(pred, timeout=180):
    deadline = time.time() + timeout
    while time.time() < deadline:
        for n in list(msgs):
            if pred(n):
                msgs.remove(n)
                return n
        time.sleep(0.05)
    return None

ok = fail = 0
def check(name, cond, extra=""):
    global ok, fail
    if cond: ok += 1; print(f"[PASS] {name} {extra}")
    else: fail += 1; print(f"[FAIL] {name} {extra}")

send_raw("initialize", {"protocolVersion": 1, "clientCapabilities": {}, "clientInfo": {"name":"perm","version":"0"}})
wait_for(lambda n: n.get("id") == "q1", 20)
resp = send_raw("session/new", {"cwd": r"C:\OneDrive\PiSessions", "mcpServers": []})
sid = wait_for(lambda n: n.get("id") == "q2", 60).get("result", {}).get("sessionId")
check("session/new", bool(sid), f"id={sid}")

# prompt 会触发 powershell 工具（zed-permission.ts 会要求确认）
rid = send_raw("session/prompt", {
    "sessionId": sid,
    "prompt": [{"type": "text", "text": "用 powershell 执行命令 Get-Date 获取当前时间，然后告诉我结果。必须使用工具。"}],
})

# 等待 bridge 发来的 session/request_permission
perm = wait_for(lambda n: n.get("method") == "session/request_permission" and "id" in n, 120)
check("收到权限请求", perm is not None, "")
perm_resp_ok = False
if perm:
    check("权限请求含 options", len(perm.get("params", {}).get("options", [])) >= 2,
          f"options={perm['params']['options']}")
    # client 放行
    proc.stdin.write(json.dumps({
        "jsonrpc": "2.0",
        "id": perm["id"],
        "result": {"outcome": {"outcome": "selected", "optionId": "allow"}}
    }) + "\n"); proc.stdin.flush()
    perm_resp_ok = True

final = wait_for(lambda n: n.get("id") == rid and ("result" in n or "error" in n), 180)
check("prompt 完成", final is not None and "result" in final,
      f"stop={final.get('result',{}).get('stopReason') if final else None}")

# 检查工具调用事件确实被映射
tool_events = [n for n in msgs if n.get("method") == "session/update" and
               n.get("params", {}).get("update", {}).get("sessionUpdate") in ("tool_call", "tool_call_update")]
check("工具调用映射", len(tool_events) > 0, f"tool_updates={len(tool_events)}")

send_raw("session/close", {"sessionId": sid})
time.sleep(0.5)
proc.stdin.close()
try: proc.kill()
except: pass
print(f"\n结果: {ok} pass, {fail} fail")
print("--- bridge stderr ---")
for s in stderr_buf[:25]:
    print("  ", s[:160])
sys.exit(1 if fail else 0)
