# pi-acp-bridge ACP 冒烟测试：模拟 Zed 客户端（initialize → session/list → session/new → close）
import json, subprocess, sys, threading, time

BIN = r"C:\OneDrive\PiSessions\pi-acp-bridge\target\debug\pi-acp-bridge.exe"

proc = subprocess.Popen(
    [BIN],
    stdin=subprocess.PIPE,
    stdout=subprocess.PIPE,
    stderr=subprocess.DEVNULL,
    text=True,
    encoding="utf-8",
    errors="replace",
)

notifs = []
req_id = 0

def send(method, params=None, want_response=True):
    global req_id
    req_id += 1
    rid = f"t{req_id}"
    msg = {"jsonrpc": "2.0", "id": rid, "method": method}
    if params is not None:
        msg["params"] = params
    proc.stdin.write(json.dumps(msg) + "\n")
    proc.stdin.flush()
    if not want_response:
        return rid, None
    # 读响应（跳过通知）
    while True:
        line = proc.stdout.readline()
        if not line:
            raise RuntimeError("bridge exited")
        line = line.strip()
        if not line:
            continue
        v = json.loads(line)
        if "method" in v and "id" not in v:
            notifs.append(v)   # 通知
            continue
        if v.get("id") == rid:
            return rid, v
        notifs.append(v)

def send_notification(method, params):
    msg = {"jsonrpc": "2.0", "method": method, "params": params}
    proc.stdin.write(json.dumps(msg) + "\n")
    proc.stdin.flush()

ok = 0
fail = 0

def check(name, cond, extra=""):
    global ok, fail
    if cond:
        ok += 1
        print(f"[PASS] {name} {extra}")
    else:
        fail += 1
        print(f"[FAIL] {name} {extra}")

# 1) initialize
_, resp = send("initialize", {
    "protocolVersion": 1,
    "clientCapabilities": {"fs": {"readTextFile": False, "writeTextFile": False}, "terminal": False},
    "clientInfo": {"name": "smoke-test", "version": "0.1"},
})
caps = (resp or {}).get("result", {}).get("agentCapabilities", {})
check("initialize", caps.get("loadSession") == True, f"caps={caps}")

# 2) session/list
_, resp = send("session/list", {})
result = (resp or {}).get("result", {})
sessions = result.get("sessions", [])
check("session/list 返回会话", len(sessions) > 100, f"count={len(sessions)}")
first = sessions[0] if sessions else {}
check("list 首条含 title/cwd", bool(first.get("title")) and bool(first.get("cwd")), f"first={first.get('title','')[:40]}")

# 3) session/new（启动 pi 子进程）
new_cwd = r"C:\OneDrive\PiSessions"
_, resp = send("session/new", {"cwd": new_cwd, "mcpServers": []})
new_result = (resp or {}).get("result", {})
new_error = (resp or {}).get("error")
sid = new_result.get("sessionId")
check("session/new 返回 sessionId", bool(sid), f"id={sid} err={new_error}")

# 4) session/close
if sid:
    _, resp = send("session/close", {"sessionId": sid})
    check("session/close", "result" in (resp or {}), f"resp={resp}")

# 5) session/load（挑一个真实历史会话恢复）
if sessions:
    target = None
    for s in sessions:
        if s.get("cwd") and "PiSessions" in s.get("cwd", ""):
            target = s
            break
    target = target or sessions[0]
    print(f"    回放目标: {target.get('title','')[:50]} ({target['sessionId'][:18]})")
    _, resp = send("session/load", {
        "sessionId": target["sessionId"],
        "cwd": target["cwd"],
        "mcpServers": [],
    })
    load_err = (resp or {}).get("error")
    check("session/load 成功", "result" in (resp or {}), f"err={load_err}")
    # 等回放通知到达
    time.sleep(2)
    replay = [n for n in notifs if n.get("method") == "session/update"]
    check("历史回放通知", len(replay) > 0, f"updates={len(replay)}")
    _, resp = send("session/close", {"sessionId": target["sessionId"]})

proc.stdin.close()
time.sleep(0.5)
try:
    proc.kill()
except Exception:
    pass
print(f"\n结果: {ok} pass, {fail} fail")
sys.exit(1 if fail else 0)
