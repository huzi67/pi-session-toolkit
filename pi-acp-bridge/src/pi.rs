//! pi RPC 子进程封装：负责 spawn、JSONL 命令通道、事件广播与 extension_ui 权限桥。

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin};
use tokio::sync::{Mutex, broadcast, oneshot};

/// pi 可执行入口。
///
/// Windows 下 pi 是 npm 的 .cmd shim，无法直接 CreateProcess；
/// 解析 shim 所在目录的 node 入口（dist/bundle/cli.js），用 node 启动。
/// 环境变量 PI_ACP_PI_BIN 可完全覆盖（填完整命令/路径）。
fn pi_command() -> (String, Vec<String>) {
    if let Ok(b) = std::env::var("PI_ACP_PI_BIN") {
        return (b, Vec::new());
    }
    #[cfg(windows)]
    {
        if let Some((node, cli)) = resolve_npm_pi() {
            return (node, vec![cli]);
        }
    }
    ("pi".into(), Vec::new())
}

/// 通过 where.exe 找到 pi.cmd，推导同目录 npm 树里的 cli.js。
#[cfg(windows)]
fn resolve_npm_pi() -> Option<(String, String)> {
    let output = std::process::Command::new("where.exe")
        .arg("pi")
        .output()
        .ok()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    for line in stdout.lines() {
        let p = Path::new(line.trim());
        if p.extension().and_then(|e| e.to_str()) != Some("cmd") {
            continue;
        }
        let dir = p.parent()?;
        let cli = dir
            .join("node_modules")
            .join("@earendil-works")
            .join("pi-coding-agent")
            .join("dist")
            .join("bundle")
            .join("cli.js");
        if cli.exists() {
            return Some(("node".into(), cli.to_string_lossy().into_owned()));
        }
    }
    None
}

pub struct PiProcess {
    stdin: Arc<Mutex<ChildStdin>>,
    next_id: AtomicU64,
    pending: Mutex<HashMap<String, oneshot::Sender<Value>>>,
    events: broadcast::Sender<Value>,
    child: Mutex<Child>,
}

impl PiProcess {
    /// 启动 pi RPC 子进程。
    ///
    /// - `cwd`：工作目录（Zed 项目目录或 session 原 cwd）
    /// - `sessions_dir`：pi 的 sessionDir
    /// - `resume_id`：Some(id) 时以 --session id 恢复；None 时新会话
    /// - extension_path：权限桥扩展（可选）
    pub async fn spawn(
        cwd: &Path,
        sessions_dir: &Path,
        resume_id: Option<&str>,
        extension_path: Option<&Path>,
        mode_file: &Path,
    ) -> anyhow::Result<Arc<Self>> {
        let (bin, pre_args) = pi_command();
        let mut cmd = tokio::process::Command::new(&bin);
        cmd.args(&pre_args);
        cmd.arg("--mode").arg("rpc");
        cmd.arg("--session-dir").arg(sessions_dir);
        if let Some(id) = resume_id {
            cmd.arg("--session").arg(id);
        }
        if let Some(ext) = extension_path {
            cmd.arg("--extension").arg(ext);
        }
        // zed-permission 扩展据此判断 ask/auto 模式
        cmd.env("PI_ACP_MODE_FILE", mode_file);
        cmd.current_dir(cwd)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            // pi 诊断输出转发到 bridge stderr（Zed ACP logs 可见）
            .stderr(std::process::Stdio::inherit())
            .kill_on_drop(true);
        let mut child = cmd.spawn()?;
        let stdin = child.stdin.take().ok_or_else(|| anyhow::anyhow!("no stdin"))?;
        let stdout = child.stdout.take().ok_or_else(|| anyhow::anyhow!("no stdout"))?;

        let proc = Arc::new(Self {
            stdin: Arc::new(Mutex::new(stdin)),
            next_id: AtomicU64::new(1),
            pending: Mutex::new(HashMap::new()),
            events: broadcast::channel(512).0,
            child: Mutex::new(child),
        });

        // stdout 读取循环：分类分发 response / event / extension_ui_request
        let proc2 = proc.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if line.trim().is_empty() {
                    continue;
                }
                let Ok(v) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                match v.get("type").and_then(Value::as_str) {
                    Some("response") => {
                        let id = v.get("id").and_then(Value::as_str).map(str::to_owned);
                        if let Some(id) = id {
                            let tx = proc2.pending.lock().await.remove(&id);
                            if let Some(tx) = tx {
                                let _ = tx.send(v);
                            }
                        }
                    }
                    Some("extension_ui_request") => {
                        // 包一层特殊事件交给外层处理（需要 ACP connection 与 session id）。
                        eprintln!(
                            "[bridge] captured extension_ui_request: method={}",
                            v.get("method").and_then(Value::as_str).unwrap_or("?")
                        );
                        let _ = proc2
                            .events
                            .send(json!({"type":"__ui_request","payload":v}));
                    }
                    _ => {
                        let _ = proc2.events.send(v);
                    }
                }
            }
            // stdout 关闭：通知所有等待者进程已退出
            let mut pending = proc2.pending.lock().await;
            for (_, tx) in pending.drain() {
                let _ = tx.send(
                    json!({"type":"response","success":false,"error":"pi process exited"}),
                );
            }
            let _ = proc2.events.send(json!({"type":"__exit"}));
        });

        Ok(proc)
    }

    fn alloc_id(&self) -> String {
        format!("b{}", self.next_id.fetch_add(1, Ordering::Relaxed))
    }

    /// 发送一条 RPC 命令并等待对应 response。
    pub async fn command(&self, cmd_type: &str, extra: Value) -> anyhow::Result<Value> {
        let id = self.alloc_id();
        let mut cmd = json!({"id": id, "type": cmd_type});
        if let (Value::Object(extra_map), Value::Object(ref mut m)) = (extra, &mut cmd) {
            for (k, v) in extra_map {
                m.insert(k, v);
            }
        }
        let (tx, rx) = oneshot::channel();
        {
            let mut guard = self.pending.lock().await;
            guard.insert(id.clone(), tx);
        }
        self.write_value(&cmd).await?;
        let resp = rx.await?;
        if resp.get("success").and_then(Value::as_bool) == Some(true) {
            Ok(resp.get("data").cloned().unwrap_or(Value::Null))
        } else {
            Err(anyhow::anyhow!(
                "pi rpc {} failed: {}",
                cmd_type,
                resp.get("error").and_then(Value::as_str).unwrap_or("unknown")
            ))
        }
    }

    /// 写入一条 JSON 行。
    pub async fn write_value(&self, v: &Value) -> anyhow::Result<()> {
        let mut line = serde_json::to_string(v)?;
        line.push('\n');
        let mut w = self.stdin.lock().await;
        w.write_all(line.as_bytes()).await?;
        w.flush().await?;
        Ok(())
    }

    /// 订阅事件广播。
    pub fn subscribe(&self) -> broadcast::Receiver<Value> {
        self.events.subscribe()
    }

    /// 终止进程。
    pub async fn kill(&self) {
        let mut c = self.child.lock().await;
        let _ = c.kill().await;
    }
}

/// 就绪会话信息。
pub struct ReadySession {
    pub proc: Arc<PiProcess>,
    pub pi_session_id: String,
    pub session_file: String,
}

/// 启动并初始化一个 pi 会话（new 或 load）。
pub async fn spawn_session(
    cwd: &Path,
    sessions_dir: &Path,
    resume_id: Option<&str>,
    extension_path: Option<&Path>,
    mode_file: &Path,
) -> anyhow::Result<ReadySession> {
    let proc = PiProcess::spawn(cwd, sessions_dir, resume_id, extension_path, mode_file).await?;
    // get_state 作为就绪握手 + 取 session 元数据
    let state = proc.command("get_state", json!({})).await?;
    let sid = state
        .get("sessionId")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("get_state: no sessionId"))?
        .to_owned();
    let file = state
        .get("sessionFile")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    Ok(ReadySession {
        proc,
        pi_session_id: sid,
        session_file: file,
    })
}
