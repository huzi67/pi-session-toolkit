# prompt 流程测试：new → prompt（小请求）→ 验证流式通知 → cancel/close
import json, subprocess, sys, threading, time

BIN = r"C:\OneDrive\PiSessions\pi-acp-bridge\target\debug\pi-acp-bridge.exe"

proc = subprocess.Popen([BIN], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
    stderr=subprocess.DEVNULL, text=True, encoding="utf-8", errors="replace")

notifs = []
req_id = 0

def reader():
    for line in proc.stdout:
        line = line.strip()
        if not line: continue
        try:
            v = json.loads(line)
            notifs.append(v)
        except Exception:
            pass

t = threading.Thread(target=reader, daemon=True); t.start()

def send(method, params=None):
    global req_id
    req_id += 1
    rid = f"p{req_id}"
    msg = {"jsonrpc": "2.0", "id": rid, "method": method}
    if params is not None: msg["params"] = params
    proc.stdin.write(json.dumps(msg) + "\n"); proc.stdin.flush()
    deadline = time.time() + 180
    while time.time() < deadline:
        time.sleep(0.1)
        for n in list(notifs):
            if n.get("id") == rid and ("result" in n or "error" in n):
                notifs.remove(n)
                return n
    raise TimeoutError(method)

ok = fail = 0
def check(name, cond, extra=""):
    global ok, fail
    if cond: ok += 1; print(f"[PASS] {name} {extra}")
    else: fail += 1; print(f"[FAIL] {name} {extra}")

send("initialize", {"protocolVersion": 1, "clientCapabilities": {}, "clientInfo": {"name": "smoke", "version": "0"}})
resp = send("session/new", {"cwd": r"C:\OneDrive\PiSessions", "mcpServers": []})
sid = resp.get("result", {}).get("sessionId")
check("session/new", bool(sid), f"id={sid}")

base = len(notifs)
resp = send("session/prompt", {
    "sessionId": sid,
    "prompt": [{"type": "text", "text": "请只回复三个字：已完成。不要调用任何工具。"}],
})
stop = resp.get("result", {}).get("stopReason")
check("prompt 完成", stop in ("end_turn", "endTurn"), f"stop={stop} err={resp.get('error')}")

updates = [n for n in notifs if n.get("method") == "session/update"]
kinds = {}
for n in updates:
    k = n.get("params", {}).get("update", {}).get("sessionUpdate")
    kinds[k] = kinds.get(k, 0) + 1
check("流式 agent_message_chunk", kinds.get("agent_message_chunk", 0) > 0, f"kinds={kinds}")

# cancel 测试：再 prompt 一次长任务然后 cancel
proc.stdin.write(json.dumps({"jsonrpc":"2.0","id":"p100","method":"session/prompt","params":{"sessionId":sid,"prompt":[{"type":"text","text":"写一首五百字的长诗"}]}}) + "\n"); proc.stdin.flush()
time.sleep(1.5)
proc.stdin.write(json.dumps({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":sid}}) + "\n"); proc.stdin.flush()
deadline = time.time() + 30
cancelled = False
while time.time() < deadline:
    time.sleep(0.2)
    for n in list(notifs):
        if n.get("id") == "p100":
            notifs.remove(n)
            cancelled = n.get("result", {}).get("stopReason") in ("cancelled", "Canceled")
            break
    if cancelled or any(n.get("id") == "p100" for n in []):
        break
check("cancel 生效", cancelled, "")

send("session/close", {"sessionId": sid})
proc.stdin.close(); time.sleep(0.3)
try: proc.kill()
except Exception: pass
print(f"\n结果: {ok} pass, {fail} fail")
sys.exit(1 if fail else 0)
