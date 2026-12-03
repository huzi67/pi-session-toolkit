# auto 模式行为验证：
# 1) confirm（权限确认）→ 自动放行，不弹窗
# 2) ask_user_question（select 选择题）→ 仍弹 PermissionRequest 让用户选
import json, subprocess, threading, time, sys

BIN = r"C:\OneDrive\PiSessions\pi-acp-bridge\target\release\pi-acp-bridge.exe"

proc = subprocess.Popen([BIN], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
    stderr=subprocess.DEVNULL, text=True, encoding="utf-8", errors="replace")
msgs = []
def reader():
    for line in proc.stdout:
        line = line.strip()
        if line:
            try: msgs.append(json.loads(line))
            except: pass
threading.Thread(target=reader, daemon=True).start()

req_id = 0
def send_raw(method, params=None):
    global req_id
    req_id += 1
    rid = f"a{req_id}"
    m = {"jsonrpc": "2.0", "id": rid, "method": method}
    if params is not None: m["params"] = params
    proc.stdin.write(json.dumps(m) + "\n"); proc.stdin.flush()
    return rid

def wait_for(pred, timeout=150):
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

send_raw("initialize", {"protocolVersion": 1, "clientCapabilities": {}, "clientInfo": {"name":"auto","version":"0"}})
wait_for(lambda n: n.get("id") == "a1", 20)
rid = send_raw("session/new", {"cwd": r"C:\OneDrive\PiSessions", "mcpServers": []})
sid = wait_for(lambda n: n.get("id") == rid, 90).get("result", {}).get("sessionId")
check("session/new", bool(sid), "")

# 切到 auto 模式
rid = send_raw("session/set_config_option", {"sessionId": sid, "configId": "mode", "value": "auto"})
resp = wait_for(lambda n: n.get("id") == rid, 20)
cur_mode = next((c.get("currentValue") for c in resp.get("result", {}).get("configOptions", []) if c.get("id") == "mode"), None)
check("mode 切到 auto", cur_mode == "auto", f"cur={cur_mode}")

# 1) 触发 ask_user_question（select 选择题）——auto 模式下应仍弹 PermissionRequest
rid_prompt = send_raw("session/prompt", {
    "sessionId": sid,
    "prompt": [{"type": "text", "text": "请调用 ask_user_question 工具向我提问：\"选 A 还是 B？\"，选项为 A 和 B。必须使用这个工具，不要自己作答。"}],
})
perm = wait_for(lambda n: n.get("method") == "session/request_permission" and "id" in n, 120)
check("auto 模式 select 仍弹窗", perm is not None, f"got_permission={perm is not None}")
if perm:
    opts = perm.get("params", {}).get("options", [])
    check("选择题含选项", len(opts) >= 2, f"options={[o.get('name') for o in opts]}")
    # 用户选择第一个选项（A）
    proc.stdin.write(json.dumps({
        "jsonrpc": "2.0",
        "id": perm["id"],
        "result": {"outcome": {"outcome": "selected", "optionId": opts[0]["optionId"]}}
    }) + "\n"); proc.stdin.flush()

final = wait_for(lambda n: n.get("id") == rid_prompt and ("result" in n or "error" in n), 150)
check("prompt 完成", final is not None and "result" in final,
      f"stop={final.get('result',{}).get('stopReason') if final else None} err={final.get('error') if final else None}")

send_raw("session/close", {"sessionId": sid})
time.sleep(0.5)
proc.stdin.close()
try: proc.kill()
except: pass
print(f"\n结果: {ok} pass, {fail} fail")
sys.exit(1 if fail else 0)
