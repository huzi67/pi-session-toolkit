//! pi-acp-bridge：把 Pi CLI（--mode rpc）桥接为 Zed 的 ACP 外部 agent。
//!
//! 功能：
//! - session/list：统一列出 PiSessions 目录下的历史会话（含 omp 来源）
//! - session/new / session/load：为每个 ACP 会话拉起一个 pi RPC 子进程
//! - session/prompt：prompt 转发 + 事件流映射（文本/思考/工具调用/通知）
//! - extension_ui → ACP session/request_permission：工具权限弹窗桥
//! - session/cancel / close / delete

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use agent_client_protocol::v1::schema::{
    AgentCapabilities, AuthenticateRequest, AuthenticateResponse, CancelNotification, ContentBlock,
    Cost, CreateElicitationRequest, CurrentModeUpdate, DeleteSessionRequest, DeleteSessionResponse,
    ElicitationAcceptAction, ElicitationAction, ElicitationContentValue, ElicitationFormMode,
    ElicitationMode, ElicitationPropertySchema, ElicitationSchema, ElicitationScope,
    ElicitationSessionScope, InitialSessionConfigOption, InitializeRequest, InitializeResponse,
    ListSessionsRequest, ListSessionsResponse, LoadSessionRequest, LoadSessionResponse,
    McpCapabilities, NewSessionRequest, NewSessionResponse, PermissionOption, PermissionOptionId,
    PermissionOptionKind, PromptCapabilities, PromptRequest, PromptResponse,
    RequestPermissionOutcome, RequestPermissionRequest, SelectedPermissionOutcome,
    SessionCapabilities, SessionCloseCapabilities, SessionConfigId, SessionConfigKind,
    SessionConfigOption, SessionConfigOptionCategory, SessionConfigOptionValue,
    SessionConfigSelect, SessionConfigSelectOption, SessionConfigSelectOptions,
    SessionConfigValueId, SessionDeleteCapabilities, SessionId, SessionInfo,
    SessionListCapabilities, SessionMode, SessionModeId, SessionModeState, SessionNotification,
    SessionUpdate, SetSessionConfigOptionRequest, SetSessionConfigOptionResponse,
    SetSessionModeRequest, SetSessionModeResponse, StopReason, StringPropertySchema, TextContent,
    ToolCallUpdate, ToolCallUpdateFields, UsageUpdate,
};
use agent_client_protocol::{Agent, Client, Result, Stdio, on_receive_request};
use agent_client_protocol::v1::ConnectionTo;
use serde_json::{Value, json};
use tokio::sync::Mutex;

mod mapping;
mod pi;
mod sessions;

use pi::{PiProcess, ReadySession};

/// 一个活跃的 ACP ↔ pi 会话绑定。
struct SessionEntry {
    proc: Arc<PiProcess>,
    cwd: PathBuf,
    /// 权限模式：ask（每次工具调用弹窗）/ auto（自动放行）。
    mode: tokio::sync::RwLock<String>,
    /// mode 状态文件路径（同步给 pi 侧的 zed-permission 扩展）。
    mode_file: PathBuf,
}

struct AppState {
    sessions_dir: PathBuf,
    extension_path: Option<PathBuf>,
    sessions: Mutex<HashMap<String, SessionEntry>>,
    /// client（Zed）是否支持 form elicitation（initialize 时记录）。
    client_elicitation_form: tokio::sync::RwLock<bool>,
}

impl AppState {
    fn new() -> Self {
        // sessionDir 权威来源 = pi 全局配置 ~/.pi/agent/settings.json，优先级：
        // 1. 环境变量 PI_ACP_SESSIONS_DIR（显式覆盖）
        // 2. pi settings.json 的 sessionDir（与 pi CLI 一致，迁移只改 pi 一处）
        // 3. pi 默认目录 ~/.pi/agent/sessions（中性兜底，不含机器特定路径）
        let sessions_dir = std::env::var("PI_ACP_SESSIONS_DIR")
            .map(PathBuf::from)
            .ok()
            .filter(|p| !p.as_os_str().is_empty())
            .or_else(pi_settings_session_dir)
            .unwrap_or_else(default_pi_sessions_dir);
        let extension_path = std::env::var("PI_ACP_PERMISSION_EXTENSION")
            .map(PathBuf::from)
            .ok()
            .or_else(|| default_extension_path());
        Self {
            sessions_dir,
            extension_path,
            sessions: Mutex::new(HashMap::new()),
            client_elicitation_form: tokio::sync::RwLock::new(false),
        }
    }
}

/// 读 pi 全局配置 ~/.pi/agent/settings.json 的 sessionDir（与 pi CLI 同一权威来源）。
fn pi_settings_session_dir() -> Option<PathBuf> {
    let cfg = pi_home_dir()?.join(".pi").join("agent").join("settings.json");
    let text = std::fs::read_to_string(cfg).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    let dir = v.get("sessionDir")?.as_str()?.trim();
    if dir.is_empty() {
        None
    } else {
        Some(PathBuf::from(dir))
    }
}

/// 最终兜底：pi 默认 session 目录 ~/.pi/agent/sessions。
fn default_pi_sessions_dir() -> PathBuf {
    match pi_home_dir() {
        Some(h) => h.join(".pi").join("agent").join("sessions"),
        None => PathBuf::from(".pi/agent/sessions"),
    }
}

/// 用户 home 目录（Windows: USERPROFILE；Unix: HOME）。
fn pi_home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
}

/// 权限扩展路径候选：
/// 1. exe 同目录 extension/（分发形态）
/// 2. 开发构建 target/release 相对项目根的 ../../../extension/
fn default_extension_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let c1 = dir.join("extension").join("zed-permission.ts");
    if c1.exists() {
        return Some(c1);
    }
    let c2 = dir
        .join("..")
        .join("..")
        .join("..")
        .join("extension")
        .join("zed-permission.ts");
    if let Ok(c) = c2.canonicalize() {
        if c.exists() {
            return Some(c);
        }
    }
    None
}

/// 便捷取 session（含未绑定占位返回错误）。
async fn get_proc(state: &AppState, session_id: &str) -> anyhow::Result<Arc<PiProcess>> {
    let map = state.sessions.lock().await;
    let entry = map
        .get(session_id)
        .ok_or_else(|| anyhow::anyhow!("session not found: {session_id}"))?;
    Ok(entry.proc.clone())
}

/// 发送 session/update 通知（静默失败）。
fn notify(conn: &ConnectionTo<Client>, session_id: &str, update: SessionUpdate) {
    let n = SessionNotification::new(SessionId::from(session_id.to_owned()), update);
    let _ = conn.send_notification(n);
}

/// 启动 pi 会话并建立事件转发管道；返回就绪信息（含 pi session id）。
async fn bind_pi_session(
    state: &Arc<AppState>,
    cwd: &Path,
    resume_id: Option<&str>,
    conn: &ConnectionTo<Client>,
    acp_session_id_hint: Option<String>,
) -> anyhow::Result<(String, Arc<PiProcess>, PathBuf)> {
    let ext = state.extension_path.clone();
    let cwd = cwd.to_path_buf();
    let dir = state.sessions_dir.clone();
    // mode 状态文件：pi 侧 zed-permission 扩展据此决定 ask/auto 行为
    let mode_key = acp_session_id_hint
        .clone()
        .unwrap_or_else(|| format!("tmp-{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)));
    let mode_file = dir.join(format!(".zed-permission-mode-{mode_key}.json"));
    let ReadySession {
        proc,
        pi_session_id,
        session_file: _,
    } = pi::spawn_session(&cwd, &dir, resume_id, ext.as_deref(), &mode_file).await?;

    let acp_id = acp_session_id_hint.unwrap_or_else(|| pi_session_id.clone());
    // 写入初始 mode（ask）
    write_mode_file(&mode_file, MODE_ASK);
    // 事件转发任务：pi event → ACP session/update；extension_ui_request → 权限桥
    {
        let mut rx = proc.subscribe();
        let conn = conn.clone();
        let acp_id = acp_id.clone();
        let proc2 = proc.clone();
        let state2 = state.clone();
        tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(ev) => {
                        let ty = ev.get("type").and_then(Value::as_str).unwrap_or("");
                        if ty == "__ui_request" {
                            eprintln!("[bridge] forwarding __ui_request to handler");
                            handle_ui_request(&ev, &conn, &acp_id, &proc2, &state2).await;
                        } else if ty == "__exit" {
                            break;
                        } else if let Some(update) = mapping::map_event(&ev) {
                            notify(&conn, &acp_id, update);
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        });
    }
    Ok((acp_id, proc, mode_file))
}

/// 权限桥：处理 pi extension_ui_request。
async fn handle_ui_request(
    ev: &Value,
    conn: &ConnectionTo<Client>,
    acp_session_id: &str,
    proc: &Arc<PiProcess>,
    state: &Arc<AppState>,
) {
    let req = ev.get("payload").cloned().unwrap_or(Value::Null);
    let id = req.get("id").and_then(Value::as_str).unwrap_or("").to_owned();
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
    eprintln!("[pi-acp-bridge] extension_ui_request: method={method} id={id}");
    let mut response: Option<Value> = None;

    // auto 模式下只有 confirm（权限确认）自动放行；
    // select（ask_user_question 等选择题）仍需用户选择，不自动放行。
    if method == "confirm" {
        let auto = {
            let map = state.sessions.lock().await;
            match map.get(acp_session_id) {
                Some(entry) => *entry.mode.read().await == "auto",
                None => false,
            }
        };
        if auto {
            let v = json!({"type":"extension_ui_response","id":id,"confirmed":true});
            let _ = proc.write_value(&v).await;
            return;
        }
    }

    match method {
        "select" => {
            let title = req
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("Pi 请求选择")
                .to_owned();
            let opts: Vec<String> = req
                .get("options")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect())
                .unwrap_or_default();
            if *state.client_elicitation_form.read().await {
                // Zed 支持表单：选择题 + 自定义输入走 elicitation（支持 Type something）
                response = Some(
                    elicitation_select(conn, acp_session_id, &id, &title, opts).await,
                );
            } else {
                // 回退：权限对话框样式（纯选择题，无文本输入）
                let poptions: Vec<PermissionOption> = opts
                    .iter()
                    .enumerate()
                    .map(|(i, o)| {
                        PermissionOption::new(
                            PermissionOptionId::from(format!("opt{i}")),
                            o.clone(),
                            PermissionOptionKind::AllowOnce,
                        )
                    })
                    .collect();
                let tool_call = ToolCallUpdate::new(
                    agent_client_protocol::v1::schema::ToolCallId::new(id.clone()),
                    ToolCallUpdateFields::new().title(title.clone()),
                );
                let perm_req = RequestPermissionRequest::new(
                    SessionId::from(acp_session_id.to_owned()),
                    tool_call,
                    poptions,
                );
                let outcome = conn
                    .send_request(perm_req)
                    .block_task()
                    .await
                    .map(|r| r.outcome);
                response = Some(match outcome {
                    Ok(RequestPermissionOutcome::Selected(SelectedPermissionOutcome {
                        option_id,
                        ..
                    })) => {
                        let idx = option_id
                            .0
                            .to_string()
                            .strip_prefix("opt")
                            .and_then(|s| s.parse::<usize>().ok())
                            .unwrap_or(0);
                        json!({"type":"extension_ui_response","id":id,"value":opts.get(idx).cloned().unwrap_or_default()})
                    }
                    _ => json!({"type":"extension_ui_response","id":id,"cancelled":true}),
                });
            }
        }
        "confirm" => {
            let title = req
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("Pi 请求确认")
                .to_owned();
            let message = req
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let (options, to_response): (
                Vec<PermissionOption>,
                Box<dyn Fn(&str) -> Value + Send>,
            ) = if method == "confirm" {
                    (
                        vec![
                            PermissionOption::new(
                                PermissionOptionId::from("allow"),
                                "允许",
                                PermissionOptionKind::AllowOnce,
                            ),
                            PermissionOption::new(
                                PermissionOptionId::from("deny"),
                                "拒绝",
                                PermissionOptionKind::RejectOnce,
                            ),
                        ],
                        Box::new(|sel: &str| json!({"confirmed": sel == "allow"})),
                    )
                } else {
                    let opts: Vec<String> = req
                        .get("options")
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(Value::as_str)
                                .map(str::to_owned)
                                .collect()
                        })
                        .unwrap_or_default();
                    let poptions = opts
                        .iter()
                        .enumerate()
                        .map(|(i, o)| {
                            PermissionOption::new(
                                PermissionOptionId::from(format!("opt{i}")),
                                o.clone(),
                                PermissionOptionKind::AllowOnce,
                            )
                        })
                        .collect();
                    let to_resp = Box::new(move |sel: &str| {
                        let idx = sel
                            .strip_prefix("opt")
                            .and_then(|s| s.parse::<usize>().ok())
                            .unwrap_or(0);
                        json!({"value": opts.get(idx).cloned().unwrap_or_default()})
                    });
                    (poptions, to_resp)
                };
            let tool_call = ToolCallUpdate::new(
                agent_client_protocol::v1::schema::ToolCallId::new(id.clone()),
                ToolCallUpdateFields::new()
                    .title(title.clone())
                    .content(vec![
                        agent_client_protocol::v1::schema::ToolCallContent::from(
                            ContentBlock::Text(TextContent::new(message)),
                        ),
                    ]),
            );
            let perm_req = RequestPermissionRequest::new(
                SessionId::from(acp_session_id.to_owned()),
                tool_call,
                options,
            );
            let outcome = conn
                .send_request(perm_req)
                .block_task()
                .await
                .map(|r| r.outcome);
            response = Some(match outcome {
                Ok(RequestPermissionOutcome::Selected(SelectedPermissionOutcome {
                    option_id,
                    ..
                })) => {
                    let mut v = json!({"type":"extension_ui_response","id":id});
                    let sel_resp = to_response(&option_id.0.to_string());
                    if let (Value::Object(ref mut m), Value::Object(sel_map)) =
                        (&mut v, sel_resp)
                    {
                        for (k, vv) in sel_map {
                            m.insert(k, vv);
                        }
                    }
                    v
                }
                _ => {
                    if method == "confirm" {
                        json!({"type":"extension_ui_response","id":id,"confirmed":false})
                    } else {
                        json!({"type":"extension_ui_response","id":id,"cancelled":true})
                    }
                }
            });
        }
        "notify" => {
            let msg = req
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            notify(
                conn,
                acp_session_id,
                SessionUpdate::Notice(
                    agent_client_protocol::v1::schema::Notice::new(
                        agent_client_protocol::v1::schema::NoticeSeverity::Info,
                        msg,
                    ),
                ),
            );
        }
        "input" | "editor" => {
            if *state.client_elicitation_form.read().await {
                let title = req
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("Pi 请求输入")
                    .to_owned();
                let prefill = req
                    .get("prefill")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                response = Some(elicitation_input(conn, acp_session_id, &id, &title, &prefill).await);
            } else {
                response = Some(json!({"type":"extension_ui_response","id":id,"cancelled":true}));
            }
        }
        _ => {
            // setStatus / setWidget / setTitle / set_editor_text：fire-and-forget，不响应。
        }
    }

    if let Some(v) = response {
        let _ = proc.write_value(&v).await;
    }
}

/// 用 ACP elicitation 表单呈现选择题（支持 Type something 自定义输入）。
async fn elicitation_select(
    conn: &ConnectionTo<Client>,
    acp_session_id: &str,
    ui_id: &str,
    title: &str,
    options: Vec<String>,
) -> Value {
    let has_custom = options.iter().any(|o| o.to_lowercase().contains("type something"));
    let answer_prop = StringPropertySchema::new()
        .title("选择")
        .enum_values(options.clone());
    let mut schema = ElicitationSchema::new()
        .title(title.to_owned());
    schema = schema.property("answer", ElicitationPropertySchema::String(answer_prop), true);
    if has_custom {
        let custom_prop = StringPropertySchema::new()
            .title("自定义输入")
            .description("选择 “Type something.” 时在此填写内容".to_owned());
        schema = schema.property("custom_answer", ElicitationPropertySchema::String(custom_prop), false);
    }
    let req = CreateElicitationRequest::new(
        ElicitationMode::Form(ElicitationFormMode::new(
            ElicitationScope::Session(ElicitationSessionScope::new(SessionId::from(
                acp_session_id.to_owned(),
            ))),
            schema,
        )),
        title.to_owned(),
    );
    match conn.send_request(req).block_task().await {
        Ok(resp) => match resp.action {
            ElicitationAction::Accept(ElicitationAcceptAction { content, .. }) => {
                let content = content.unwrap_or_default();
                let get_str = |k: &str| match content.get(k) {
                    Some(ElicitationContentValue::String(s)) => Some(s.clone()),
                    _ => None,
                };
                let answer = get_str("answer").unwrap_or_default();
                let value = if answer.to_lowercase().contains("type something") {
                    get_str("custom_answer").filter(|s| !s.is_empty()).unwrap_or(answer)
                } else {
                    answer
                };
                json!({"type":"extension_ui_response","id":ui_id,"value":value})
            }
            _ => json!({"type":"extension_ui_response","id":ui_id,"cancelled":true}),
        },
        Err(_) => json!({"type":"extension_ui_response","id":ui_id,"cancelled":true}),
    }
}

/// 用 ACP elicitation 表单呈现文本输入（input / editor）。
async fn elicitation_input(
    conn: &ConnectionTo<Client>,
    acp_session_id: &str,
    ui_id: &str,
    title: &str,
    prefill: &str,
) -> Value {
    let mut text_prop = StringPropertySchema::new().title(title.to_owned());
    if !prefill.is_empty() {
        text_prop = text_prop.default_value(prefill.to_owned());
    }
    let schema = ElicitationSchema::new()
        .title(title.to_owned())
        .property("text", ElicitationPropertySchema::String(text_prop), false);
    let req = CreateElicitationRequest::new(
        ElicitationMode::Form(ElicitationFormMode::new(
            ElicitationScope::Session(ElicitationSessionScope::new(SessionId::from(
                acp_session_id.to_owned(),
            ))),
            schema,
        )),
        title.to_owned(),
    );
    match conn.send_request(req).block_task().await {
        Ok(resp) => match resp.action {
            ElicitationAction::Accept(ElicitationAcceptAction { content, .. }) => {
                let text = content
                    .unwrap_or_default()
                    .get("text")
                    .and_then(|v| match v {
                        ElicitationContentValue::String(s) => Some(s.clone()),
                        _ => None,
                    })
                    .unwrap_or_default();
                json!({"type":"extension_ui_response","id":ui_id,"value":text})
            }
            _ => json!({"type":"extension_ui_response","id":ui_id,"cancelled":true}),
        },
        Err(_) => json!({"type":"extension_ui_response","id":ui_id,"cancelled":true}),
    }
}

/// 回放历史消息（session/load 后）。
async fn replay_history(
    conn: &ConnectionTo<Client>,
    session_id: &str,
    proc: &Arc<PiProcess>,
) -> anyhow::Result<()> {
    let data = proc.command("get_messages", json!({})).await?;
    let messages = data.get("messages").and_then(Value::as_array).cloned().unwrap_or_default();
    for msg in &messages {
        for update in mapping::replay_message(msg) {
            notify(conn, session_id, update);
        }
    }
    Ok(())
}

/// 回合结束/会话恢复后向 Zed 推送 token 用量（上下文窗口占用 used/size + 累计成本 cost），
/// Zed 在 Agent Panel 的线程头部显示。数据源是 pi RPC get_session_stats（与 pi footer 同一口径）；
/// 任何一步失败都静默跳过（如无 model、刚压缩后 tokens 为 null 等）。
async fn push_usage(conn: &ConnectionTo<Client>, session_id: &str, proc: &Arc<PiProcess>) {
    let Ok(data) = proc.command("get_session_stats", json!({})).await else {
        return;
    };
    let Some(cu) = data.get("contextUsage").filter(|v| v.is_object()) else {
        return;
    };
    let (Some(used), Some(size)) = (
        cu.get("tokens").and_then(Value::as_u64),
        cu.get("contextWindow").and_then(Value::as_u64),
    ) else {
        return;
    };
    if size == 0 {
        return;
    }
    let cost = data.get("cost").and_then(Value::as_f64);
    let mut update = UsageUpdate::new(used, size);
    if let Some(amount) = cost {
        update = update.cost(Cost::new(amount, "USD"));
    }
    // 调试日志：进 Zed 的 agent server stderr，便于确认通知已发出
    eprintln!("[pi-acp-bridge] push usage: used={used} size={size} cost={cost:?} session={session_id}");
    notify(conn, session_id, SessionUpdate::UsageUpdate(update));
}

/// prompt 主流程：等待 agent_settled 后完成 ACP 响应。
async fn run_prompt(
    conn: ConnectionTo<Client>,
    proc: Arc<PiProcess>,
    acp_session_id: String,
    prompt_text: String,
    images: Vec<Value>,
) -> StopReason {
    let mut rx = proc.subscribe();
    let mut cmd = json!({"message": prompt_text});
    if !images.is_empty() {
        cmd["images"] = Value::Array(images);
    }
    if let Err(e) = proc.command("prompt", cmd).await {
        notify(
            &conn,
            &acp_session_id,
            SessionUpdate::Notice(
                agent_client_protocol::v1::schema::Notice::new(
                    agent_client_protocol::v1::schema::NoticeSeverity::Error,
                    format!("提交 prompt 失败：{e}"),
                ),
            ),
        );
        return StopReason::Refusal;
    }
    loop {
        match rx.recv().await {
            Ok(ev) => {
                let ty = ev.get("type").and_then(Value::as_str).unwrap_or("");
                if ty == "agent_settled" {
                    let aborted = ev.get("aborted").and_then(Value::as_bool) == Some(true);
                    // 回合结束（含取消）：推送最新 token 用量，失败静默
                    push_usage(&conn, &acp_session_id, &proc).await;
                    return if aborted {
                        StopReason::Cancelled
                    } else {
                        StopReason::EndTurn
                    };
                }
                if ty == "__exit" {
                    return StopReason::Cancelled;
                }
            }
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
            Err(tokio::sync::broadcast::error::RecvError::Closed) => return StopReason::Cancelled,
        }
    }
}

/// 提取 ACP prompt blocks 的文本与图片。
fn extract_prompt(blocks: &[ContentBlock]) -> (String, Vec<Value>) {
    let mut texts = Vec::new();
    let mut images = Vec::new();
    for b in blocks {
        match b {
            ContentBlock::Text(t) => texts.push(t.text.clone()),
            ContentBlock::Image(img) => {
                images.push(json!({
                    "type": "image",
                    "data": img.data,
                    "mimeType": img.mime_type,
                }));
            }
            ContentBlock::ResourceLink(link) => {
                texts.push(format!("{}\n{}", link.name, link.uri));
            }
            ContentBlock::Resource(res) => {
                let uri = match &res.resource {
                    agent_client_protocol::v1::schema::EmbeddedResourceResource::TextResourceContents(t) => t.uri.clone(),
                    agent_client_protocol::v1::schema::EmbeddedResourceResource::BlobResourceContents(b) => b.uri.clone(),
                    _ => String::new(),
                };
                texts.push(format!("[资源 {}]", uri));
            }
            ContentBlock::Audio(_) => {}
            _ => {}
        }
    }
    (texts.join("\n"), images)
}

fn default_cwd_fallback() -> PathBuf {
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from(r"C:"))
}

/// 权限模式：ask（每次工具调用弹窗）/ auto（自动放行）。
const MODE_ASK: &str = "ask";
const MODE_AUTO: &str = "auto";

/// 写入 mode 状态文件（同步给 pi 侧 zed-permission 扩展）。
fn write_mode_file(path: &Path, mode: &str) {
    let content = serde_json::json!({"mode": mode}).to_string();
    if let Err(e) = std::fs::write(path, content) {
        eprintln!("[pi-acp-bridge] write mode file {:?} failed: {e}", path);
    }
}

/// 构建权限模式列表。
fn build_modes(current: &str) -> SessionModeState {
    SessionModeState::new(
        SessionModeId::new(current.to_owned()),
        vec![
            SessionMode::new(MODE_ASK, "询问模式")
                .description("每次工具调用都弹出权限申请".to_owned()),
            SessionMode::new(MODE_AUTO, "自动放行")
                .description("工具调用自动批准，不弹窗".to_owned()),
        ],
    )
}

/// 从 pi 侧查询当前 model 与 thinking level，构建 config options（供 Zed 下拉显示）。
/// current_mode 为当前权限模式（ask/auto），一并作为 category=Mode 的 config option 暴露。
async fn build_config_options(proc: &Arc<PiProcess>, current_mode: &str) -> Vec<SessionConfigOption> {
    let mut opts = Vec::new();
    let state = proc.command("get_state", json!({})).await.ok();
    let cur_model = state.as_ref().and_then(|s| s.get("model")).map(|m| {
        let p = m.get("provider").and_then(Value::as_str).unwrap_or("");
        let id = m.get("id").and_then(Value::as_str).unwrap_or("");
        format!("{p}/{id}")
    });
    let models = proc
        .command("get_available_models", json!({}))
        .await
        .ok()
        .and_then(|d| d.get("models").and_then(Value::as_array).cloned())
        .unwrap_or_default();
    let model_opts: Vec<SessionConfigSelectOption> = models
        .iter()
        .filter_map(|m| {
            let provider = m.get("provider").and_then(Value::as_str)?;
            let id = m.get("id").and_then(Value::as_str)?;
            let name = m
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(id)
                .to_owned();
            Some(SessionConfigSelectOption::new(
                SessionConfigValueId::new(format!("{provider}/{id}")),
                name,
            ))
        })
        .collect();
    if !model_opts.is_empty() {
        opts.push(
            SessionConfigOption::new(
                SessionConfigId::new("model"),
                "模型".to_owned(),
                SessionConfigKind::Select(SessionConfigSelect::new(
                    SessionConfigValueId::new(cur_model.unwrap_or_default()),
                    SessionConfigSelectOptions::from(model_opts),
                )),
            )
            .category(SessionConfigOptionCategory::Model)
            .description("切换 pi 使用的模型".to_owned()),
        );
    }
    let cur_thinking = state
        .as_ref()
        .and_then(|s| s.get("thinkingLevel"))
        .and_then(Value::as_str)
        .unwrap_or("max")
        .to_owned();
    let levels = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];
    let thinking_opts: Vec<SessionConfigSelectOption> = levels
        .iter()
        .map(|l| {
            SessionConfigSelectOption::new(
                SessionConfigValueId::new(l.to_string()),
                l.to_string(),
            )
        })
        .collect();
    opts.push(
        SessionConfigOption::new(
            SessionConfigId::new("thought_level"),
            "思考等级".to_owned(),
            SessionConfigKind::Select(SessionConfigSelect::new(
                SessionConfigValueId::new(cur_thinking),
                SessionConfigSelectOptions::from(thinking_opts),
            )),
        )
        .category(SessionConfigOptionCategory::ThoughtLevel)
        .description("调整模型的思考/推理强度".to_owned()),
    );
    // 权限模式（category=Mode）：与 model/thought_level 并列显示在 Zed 配置下拉里
    let mode_opts: Vec<SessionConfigSelectOption> = [
        (MODE_ASK, "询问模式"),
        (MODE_AUTO, "自动放行"),
    ]
    .iter()
    .map(|(v, n)| {
        SessionConfigSelectOption::new(SessionConfigValueId::new(v.to_string()), n.to_string())
    })
    .collect();
    opts.push(
        SessionConfigOption::new(
            SessionConfigId::new("mode"),
            "权限模式".to_owned(),
            SessionConfigKind::Select(SessionConfigSelect::new(
                SessionConfigValueId::new(current_mode.to_owned()),
                SessionConfigSelectOptions::from(mode_opts),
            )),
        )
        .category(SessionConfigOptionCategory::Mode)
        .description("ask=每次工具调用弹出权限申请；auto=工具调用自动批准".to_owned()),
    );
    opts
}

/// 提取 config option 的字符串值。
fn extract_value_id(value: &SessionConfigOptionValue) -> Option<String> {
    match value {
        SessionConfigOptionValue::ValueId { value, .. } => Some(value.0.to_string()),
        _ => None,
    }
}

/// 应用 Zed 传入的初始 config options（settings.json 的 default_config_options）。
async fn apply_initial_config(proc: &Arc<PiProcess>, inits: &[InitialSessionConfigOption]) {
    for init in inits {
        let id = init.config_id.0.to_string();
        let Some(val) = extract_value_id(&init.value) else {
            continue;
        };
        match id.as_str() {
            "model" => {
                if let Some((provider, model_id)) = val.split_once('/') {
                    let _ = proc
                        .command(
                            "set_model",
                            json!({"provider": provider, "modelId": model_id}),
                        )
                        .await;
                }
            }
            "thought_level" => {
                let _ = proc
                    .command("set_thinking_level", json!({"level": val}))
                    .await;
            }
            _ => {}
        }
    }
}

#[tokio::main(flavor = "multi_thread", worker_threads = 4)]
async fn main() -> Result<()> {
    let state = Arc::new(AppState::new());

    let state_init = state.clone();
    let state_new = state.clone();
    let state_load = state.clone();
    let state_list = state.clone();
    let state_prompt = state.clone();
    let state_cancel = state.clone();
    let state_close = state.clone();
    let state_delete = state.clone();
    let state_set_mode = state.clone();
    let state_set_config = state.clone();

    Agent
        .v1()
        .name("pi-acp-bridge")
        // initialize
        .on_receive_request(
            async move |req: InitializeRequest, responder, _conn| {
                // 记录 client 的 form elicitation 支持（用于 select/input 的表单化呈现）
                let form_ok = req
                    .client_capabilities
                    .elicitation
                    .as_ref()
                    .and_then(|e| e.form.as_ref())
                    .is_some();
                *state_init.client_elicitation_form.write().await = form_ok;
                eprintln!("[pi-acp-bridge] client elicitation form: {form_ok}");
                let caps = AgentCapabilities::new()
                    .load_session(true)
                    .prompt_capabilities(
                        PromptCapabilities::new()
                            .image(true)
                            .audio(false)
                            .embedded_context(false),
                    )
                    .mcp_capabilities(McpCapabilities::new().http(false).sse(false))
                    .session_capabilities(
                        SessionCapabilities::new()
                            .list(SessionListCapabilities::new())
                            .delete(SessionDeleteCapabilities::new())
                            .close(SessionCloseCapabilities::new()),
                    );
                responder.respond(
                    InitializeResponse::new(req.protocol_version)
                        .agent_capabilities(caps)
                        .agent_info(agent_client_protocol::v1::schema::Implementation::new(
                            "pi-acp-bridge",
                            env!("CARGO_PKG_VERSION"),
                        )),
                )?;
                Ok(())
            },
            on_receive_request!(),
        )
        // authenticate：不配置 auth_methods，Zed 不会调用；防御性响应。
        .on_receive_request(
            async move |_req: AuthenticateRequest, responder, _conn| {
                responder.respond(AuthenticateResponse::new())?;
                Ok(())
            },
            on_receive_request!(),
        )
        // session/new
        .on_receive_request(
            async move |req: NewSessionRequest, responder, conn| {
                let cwd = req.cwd.clone();
                let inits = req.config_options.clone();
                match bind_pi_session(&state_new, &cwd, None, &conn, None).await {
                    Ok((acp_id, proc, mode_file)) => {
                        // 应用 Zed default_config_options（model / thought_level）
                        if !inits.is_empty() {
                            apply_initial_config(&proc, &inits).await;
                        }
                        {
                            let mut map = state_new.sessions.lock().await;
                            map.insert(
                                acp_id.clone(),
                                SessionEntry {
                                    proc: proc.clone(),
                                    cwd: cwd.clone(),
                                    mode: tokio::sync::RwLock::new(MODE_ASK.to_owned()),
                                    mode_file,
                                },
                            );
                        }
                        let modes = build_modes(MODE_ASK);
                        let config_options = build_config_options(&proc, MODE_ASK).await;
                        // 新会话也推送一次 token 用量（system prompt 已有占用），让 Zed 立即显示指示器
                        push_usage(&conn, &acp_id, &proc).await;
                        responder.respond(
                            NewSessionResponse::new(SessionId::from(acp_id))
                                .modes(modes)
                                .config_options(config_options),
                        )?;
                    }
                    Err(e) => {
                        responder.respond_with_error(
                            agent_client_protocol::Error::internal_error()
                                .data(json!(format!("启动 pi 失败：{e}"))),
                        )?;
                    }
                }
                Ok(())
            },
            on_receive_request!(),
        )
        // session/load
        .on_receive_request(
            async move |req: LoadSessionRequest, responder, conn| {
                let acp_id = req.session_id.0.to_string();
                // 选择 cwd：优先 session 原 cwd，其次 request.cwd，再次当前目录
                let meta = sessions::scan_sessions(&state_load.sessions_dir)
                    .into_iter()
                    .find(|m| m.id == acp_id);
                let mut cwd = meta
                    .as_ref()
                    .and_then(|m| m.cwd.clone())
                    .filter(|c| c.exists())
                    .unwrap_or_else(|| req.cwd.clone());
                if !cwd.exists() {
                    cwd = default_cwd_fallback();
                }
                match bind_pi_session(&state_load, &cwd, Some(&acp_id), &conn, Some(acp_id.clone()))
                    .await
                {
                    Ok((acp_id, proc, mode_file)) => {
                        {
                            let mut map = state_load.sessions.lock().await;
                            map.insert(
                                acp_id.clone(),
                                SessionEntry {
                                    proc: proc.clone(),
                                    cwd: cwd.clone(),
                                    mode: tokio::sync::RwLock::new(MODE_ASK.to_owned()),
                                    mode_file,
                                },
                            );
                        }
                        // 回放历史对话
                        let _ = replay_history(&conn, &acp_id, &proc).await;
                        // 恢复的会话也立即推送 token 用量，让 Zed 立刻显示占用
                        push_usage(&conn, &acp_id, &proc).await;
                        let modes = build_modes(MODE_ASK);
                        let config_options = build_config_options(&proc, MODE_ASK).await;
                        responder.respond(
                            LoadSessionResponse::new()
                                .modes(modes)
                                .config_options(config_options),
                        )?;
                    }
                    Err(e) => {
                        responder.respond_with_error(
                            agent_client_protocol::Error::internal_error()
                                .data(json!(format!("恢复会话失败：{e}"))),
                        )?;
                    }
                }
                Ok(())
            },
            on_receive_request!(),
        )
        // session/list
        .on_receive_request(
            async move |req: ListSessionsRequest, responder, _conn| {
                let metas = sessions::scan_sessions(&state_list.sessions_dir);
                let cwd_filter = req.cwd.clone();
                let sessions: Vec<SessionInfo> = metas
                    .into_iter()
                    .filter(|m| m.cwd.is_some())
                    .filter(|m| {
                        cwd_filter
                            .as_ref()
                            .map(|c| m.cwd.as_ref() == Some(c))
                            .unwrap_or(true)
                    })
                    .map(|m| {
                        let mut info = SessionInfo::new(
                            SessionId::from(m.id.clone()),
                            m.cwd.clone().unwrap_or_default(),
                        );
                        if let Some(t) = m.title.clone() {
                            info = info.title(t);
                        }
                        if let Some(u) = m.updated.clone() {
                            info = info.updated_at(u);
                        }
                        info
                    })
                    .collect();
                responder.respond(ListSessionsResponse::new(sessions))?;
                Ok(())
            },
            on_receive_request!(),
        )
        // session/prompt
        .on_receive_request(
            async move |req: PromptRequest, responder, conn| {
                let acp_id = req.session_id.0.to_string();
                let proc = match get_proc(&state_prompt, &acp_id).await {
                    Ok(p) => p,
                    Err(e) => {
                        responder.respond_with_error(
                            agent_client_protocol::Error::invalid_params()
                                .data(json!(e.to_string())),
                        )?;
                        return Ok(());
                    }
                };
                let (text, images) = extract_prompt(&req.prompt);
                let conn2 = conn.clone();
                let acp_id2 = acp_id.clone();
                // 后台运行 prompt，完成后由 responder 响应（事件循环不被阻塞）
                conn.spawn(async move {
                    let stop = run_prompt(conn2, proc, acp_id2, text, images).await;
                    responder.respond(PromptResponse::new(stop))?;
                    Ok(())
                })?;
                Ok(())
            },
            on_receive_request!(),
        )
        // session/cancel（notification）
        .on_receive_notification(
            async move |notif: CancelNotification, conn| {
                let acp_id = notif.session_id.0.to_string();
                if let Ok(proc) = get_proc(&state_cancel, &acp_id).await {
                    let _ = proc.command("abort", json!({})).await;
                }
                let _ = conn;
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        // session/set_mode：切换权限模式（ask/auto），立即生效
        .on_receive_request(
            async move |req: SetSessionModeRequest, responder, conn| {
                let acp_id = req.session_id.0.to_string();
                let mode_id = req.mode_id.0.to_string();
                let ok = {
                    let map = state_set_mode.sessions.lock().await;
                    match map.get(&acp_id) {
                        Some(entry) => {
                            *entry.mode.write().await = mode_id.clone();
                            write_mode_file(&entry.mode_file, &mode_id);
                            true
                        }
                        None => false,
                    }
                };
                if ok {
                    notify(
                        &conn,
                        &acp_id,
                        SessionUpdate::CurrentModeUpdate(CurrentModeUpdate::new(
                            SessionModeId::new(mode_id),
                        )),
                    );
                    responder.respond(SetSessionModeResponse::new())?;
                } else {
                    responder.respond_with_error(
                        agent_client_protocol::Error::invalid_params()
                            .data(json!("session not found")),
                    )?;
                }
                Ok(())
            },
            on_receive_request!(),
        )
        // session/set_config_option：切换模型 / 思考等级
        .on_receive_request(
            async move |req: SetSessionConfigOptionRequest, responder, conn| {
                let acp_id = req.session_id.0.to_string();
                let config_id = req.config_id.0.to_string();
                let proc = match get_proc(&state_set_config, &acp_id).await {
                    Ok(p) => p,
                    Err(e) => {
                        responder.respond_with_error(
                            agent_client_protocol::Error::invalid_params()
                                .data(json!(e.to_string())),
                        )?;
                        return Ok(());
                    }
                };
                let Some(val) = extract_value_id(&req.value) else {
                    responder.respond_with_error(
                        agent_client_protocol::Error::invalid_params()
                            .data(json!("仅支持 select 类型配置")),
                    )?;
                    return Ok(());
                };
                let apply = match config_id.as_str() {
                    "model" => val
                        .split_once('/')
                        .map(|(p, m)| ("set_model", json!({"provider": p, "modelId": m}))),
                    "thought_level" => Some(("set_thinking_level", json!({"level": val}))),
                    _ => None,
                };
                // mode 是桥本地状态，不走 pi 命令
                if config_id == "mode" {
                    if val != MODE_ASK && val != MODE_AUTO {
                        responder.respond_with_error(
                            agent_client_protocol::Error::invalid_params()
                                .data(json!(format!("未知权限模式：{val}"))),
                        )?;
                        return Ok(());
                    }
                    let cur = {
                        let map = state_set_config.sessions.lock().await;
                        match map.get(&acp_id) {
                            Some(entry) => {
                                *entry.mode.write().await = val.clone();
                                write_mode_file(&entry.mode_file, &val);
                                val.clone()
                            }
                            None => {
                                responder.respond_with_error(
                                    agent_client_protocol::Error::invalid_params()
                                        .data(json!("session not found")),
                                )?;
                                return Ok(());
                            }
                        }
                    };
                    let opts = build_config_options(&proc, &cur).await;
                    // 通知 Zed 刷新 config options 下拉
                    notify(
                        &conn,
                        &acp_id,
                        SessionUpdate::ConfigOptionUpdate(
                            agent_client_protocol::v1::schema::ConfigOptionUpdate::new(
                                opts.clone(),
                            ),
                        ),
                    );
                    responder.respond(SetSessionConfigOptionResponse::new(opts))?;
                    return Ok(());
                }
                match apply {
                    Some((cmd, args)) => {
                        if let Err(e) = proc.command(cmd, args).await {
                            responder.respond_with_error(
                                agent_client_protocol::Error::internal_error()
                                    .data(json!(format!("{cmd} 失败：{e}"))),
                            )?;
                            return Ok(());
                        }
                        let cur_mode = {
                            let map = state_set_config.sessions.lock().await;
                            match map.get(&acp_id) {
                                Some(e) => e.mode.read().await.clone(),
                                None => MODE_ASK.to_owned(),
                            }
                        };
                        let opts = build_config_options(&proc, &cur_mode).await;
                        responder.respond(SetSessionConfigOptionResponse::new(opts))?;
                    }
                    None => {
                        responder.respond_with_error(
                            agent_client_protocol::Error::invalid_params()
                                .data(json!(format!("未知配置项或值格式错误：{config_id}"))),
                        )?;
                    }
                }
                Ok(())
            },
            on_receive_request!(),
        )
        // session/close
        .on_receive_request(
            async move |req: agent_client_protocol::v1::schema::CloseSessionRequest,
                        responder,
                        _conn| {
                let acp_id = req.session_id.0.to_string();
                let entry = {
                    let mut map = state_close.sessions.lock().await;
                    map.remove(&acp_id)
                };
                if let Some(entry) = entry {
                    entry.proc.kill().await;
                    let _ = std::fs::remove_file(&entry.mode_file);
                }
                responder.respond(agent_client_protocol::v1::schema::CloseSessionResponse::new())?;
                Ok(())
            },
            on_receive_request!(),
        )
        // session/delete
        .on_receive_request(
            async move |req: DeleteSessionRequest, responder, _conn| {
                let acp_id = req.session_id.0.to_string();
                let entry = {
                    let mut map = state_delete.sessions.lock().await;
                    map.remove(&acp_id)
                };
                if let Some(entry) = entry {
                    entry.proc.kill().await;
                    let _ = std::fs::remove_file(&entry.mode_file);
                }
                // 删除 jsonl 文件
                let file = sessions::find_session_file(&state_delete.sessions_dir, &acp_id);
                let mut ok = true;
                if let Some(f) = file {
                    ok = std::fs::remove_file(f).is_ok();
                }
                if ok {
                    responder.respond(DeleteSessionResponse::new())?;
                } else {
                    responder.respond_with_error(
                        agent_client_protocol::Error::internal_error()
                            .data(json!("删除 session 文件失败")),
                    )?;
                }
                Ok(())
            },
            on_receive_request!(),
        )
        .connect_to(Stdio::new())
        .await
}

// 保持引用避免未使用警告（预留）。