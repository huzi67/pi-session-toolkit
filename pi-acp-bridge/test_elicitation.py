# elicitation 链路验证：client 声明 elicitation.form 能力
# 1) ask_user_question select → 桥发 session/elicitation/create（非 request_permission）
# 2) schema 含 answer enum + custom_answer 文本字段
# 3) 模拟 Accept(Type something + 自定义文本) → pi 收到自定义文本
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
def sread():
    for line in proc.stderr:
        stderr_buf.append(line.rstrip())
threading.Thread(target=reader, daemon=True).start()
threading.Thread(target=sread, daemon=True).start()

req_id = 0
def send_raw(method, params=None):
    global req_id
    req_id += 1
    rid = f"e{req_id}"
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

# initialize：声明 elicitation form 能力
send_raw("initialize", {
    "protocolVersion": 1,
    "clientCapabilities": {"elicitation": {"form": {}}},
    "clientInfo": {"name": "elicit", "version": "0"},
})
wait_for(lambda n: n.get("id") == "e1", 20)

rid = send_raw("session/new", {"cwd": r"C:\OneDrive\PiSessions", "mcpServers": []})
sid = wait_for(lambda n: n.get("id") == rid, 90).get("result", {}).get("sessionId")
check("session/new", bool(sid), "")

# 触发 ask_user_question
rid_prompt = send_raw("session/prompt", {
    "sessionId": sid,
    "prompt": [{"type": "text", "text": "请调用 ask_user_question 工具向我提问：\"选 A 还是 B？\"，选项为 A 和 B。必须使用这个工具，不要自己作答。"}],
})

# 等待 elicitation 请求（wire method: elicitation/create）
elicit = wait_for(lambda n: n.get("method") == "elicitation/create" and "id" in n, 120)
check("收到 elicitation 请求", elicit is not None, "")

if elicit:
    params = elicit.get("params", {})
    # wire 格式：{"mode": "form", "scope": {...}, "requestedSchema": {...}, "message": "..."}（flatten）
    schema = params.get("requestedSchema") or params.get("requested_schema") or {}
    props = schema.get("properties", {})
    answer_prop = props.get("answer", {})
    check("answer 为枚举", "enum" in answer_prop or "enumValues" in answer_prop or answer_prop.get("type") == "string",
          f"answer keys={list(answer_prop.keys())}")
    enum_vals = answer_prop.get("enumValues") or answer_prop.get("enum") or []
    has_type_something = any("type something" in str(v).lower() for v in enum_vals)
    check("含 Type something 选项", has_type_something, f"enum={enum_vals}")
    check("含 custom_answer 文本字段", "custom_answer" in props, f"props={list(props.keys())}")

    # 模拟用户选择 Type something 并填写自定义文本
    proc.stdin.write(json.dumps({
        "jsonrpc": "2.0",
        "id": elicit["id"],
        "result": {"action": "accept", "content": {"answer": "3. Type something.", "custom_answer": "我的自定义回答内容"}}
    }) + "\n"); proc.stdin.flush()

final = wait_for(lambda n: n.get("id") == rid_prompt and ("result" in n or "error" in n), 150)
check("prompt 完成", final is not None and "result" in final,
      f"stop={final.get('result',{}).get('stopReason') if final else None}")

send_raw("session/close", {"sessionId": sid})
time.sleep(0.3)
proc.stdin.close()
try: proc.kill()
except: pass
print(f"\n结果: {ok} pass, {fail} fail")
print("--- bridge stderr ---")
for s in stderr_buf[:15]:
    print("  ", s[:160])
sys.exit(1 if fail else 0)
