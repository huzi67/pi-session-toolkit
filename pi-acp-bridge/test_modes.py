# modes + config_options 验证：new → modes/config_options 检查 → set_mode auto →
# prompt 调 powershell（应无权限弹窗，自动放行）→ set_config_option model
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
def send_raw(method, params=None):
    global req_id
    req_id += 1
    rid = f"m{req_id}"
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

send_raw("initialize", {"protocolVersion": 1, "clientCapabilities": {}, "clientInfo": {"name":"modes","version":"0"}})
wait_for(lambda n: n.get("id") == "m1", 20)

rid = send_raw("session/new", {"cwd": r"C:\OneDrive\PiSessions", "mcpServers": []})
resp = wait_for(lambda n: n.get("id") == rid, 90)
sid = resp.get("result", {}).get("sessionId")
modes = resp.get("result", {}).get("modes", {})
cops = resp.get("result", {}).get("configOptions", [])
check("modes 含 ask/auto", [m.get("id") for m in modes.get("availableModes", [])] == ["ask", "auto"],
      f"modes={modes}")
cop_ids = [c.get("id") for c in cops]
check("config_options 含 model/thought_level", "model" in cop_ids and "thought_level" in cop_ids,
      f"cops={cop_ids}")
model_cop = next((c for c in cops if c.get("id") == "model"), {})
model_opts = model_cop.get("options", [])
check("model options 非空", len(model_opts) > 0, f"count={len(model_opts)} cur={model_cop.get('currentValue')}")

# set_mode auto
rid = send_raw("session/set_mode", {"sessionId": sid, "modeId": "auto"})
resp = wait_for(lambda n: n.get("id") == rid, 20)
check("set_mode auto", "result" in (resp or {}), "")

# prompt 触发 powershell 工具——auto 模式下应无 session/request_permission
rid_prompt = send_raw("session/prompt", {
    "sessionId": sid,
    "prompt": [{"type": "text", "text": "用 powershell 执行 Get-Date 并告诉我结果。必须调用工具。"}],
})
perm = wait_for(lambda n: n.get("method") == "session/request_permission" and "id" in n, 40)
check("auto 模式无权限弹窗", perm is None, f"perm={perm is not None}")
final = wait_for(lambda n: n.get("id") == rid_prompt and ("result" in n or "error" in n), 150)
check("prompt 完成(auto)", final is not None and "result" in final,
      f"stop={final.get('result',{}).get('stopReason') if final else None}")

# set_config_option：切回 ask 模式验证弹窗恢复 + model 切换
rid = send_raw("session/set_mode", {"sessionId": sid, "modeId": "ask"})
wait_for(lambda n: n.get("id") == rid, 20)

# set_config_option model（取第一个非当前的模型）
cur = model_cop.get("currentValue")
alt = next((o["value"] for o in model_opts if o.get("value") != cur), None)
if alt:
    rid = send_raw("session/set_config_option", {
        "sessionId": sid, "configId": "model",
        "value": alt,
    })
    resp = wait_for(lambda n: n.get("id") == rid, 30)
    new_opts = resp.get("result", {}).get("configOptions", []) if resp else []
    new_cur = next((c.get("currentValue") for c in new_opts if c.get("id") == "model"), None)
    check("model 切换生效", new_cur == alt, f"{cur} -> {new_cur}")

send_raw("session/close", {"sessionId": sid})
time.sleep(0.5)
proc.stdin.close()
try: proc.kill()
except: pass
print(f"\n结果: {ok} pass, {fail} fail")
sys.exit(1 if fail else 0)
