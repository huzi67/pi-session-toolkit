//! pi 事件流 / 消息 → ACP SessionUpdate 的映射。

use agent_client_protocol::v1::schema::{
    ContentBlock, ContentChunk, Notice, NoticeSeverity, SessionInfoUpdate, SessionUpdate,
    TextContent, ToolCall, ToolCallContent, ToolCallId, ToolCallStatus, ToolCallUpdate,
    ToolCallUpdateFields, ToolKind,
};
use serde_json::Value;

/// 工具名 → ACP ToolKind。
fn tool_kind(name: &str) -> ToolKind {
    match name {
        "read" => ToolKind::Read,
        "edit" | "write" | "apply_patch" => ToolKind::Edit,
        "powershell" | "bash" | "cmd" => ToolKind::Execute,
        "grep" | "find" | "ls" | "search" => ToolKind::Search,
        "think" | "thinking" => ToolKind::Think,
        "delete" => ToolKind::Delete,
        "move" | "rename" => ToolKind::Move,
        "fetch" | "web_fetch" => ToolKind::Fetch,
        _ => ToolKind::Other,
    }
}

fn text_chunk(text: &str) -> ContentChunk {
    ContentChunk::new(ContentBlock::Text(TextContent::new(text.to_owned())))
}

fn tool_call_id(id: &str) -> ToolCallId {
    ToolCallId::new(id.to_owned())
}

/// 把 pi 流式结果 content（message.content 或 tool result content）转成纯文本。
pub fn content_to_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|b| {
                let ty = b.get("type").and_then(Value::as_str)?;
                match ty {
                    "text" => b.get("text").and_then(Value::as_str).map(str::to_owned),
                    "thinking" => b.get("thinking").and_then(Value::as_str).map(str::to_owned),
                    "image" => Some("[图片]".to_owned()),
                    _ => None,
                }
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// pi 实时事件 → ACP SessionUpdate（None = 忽略）。
pub fn map_event(ev: &Value) -> Option<SessionUpdate> {
    let ty = ev.get("type").and_then(Value::as_str)?;
    match ty {
        "message_update" => {
            let inner = ev.get("assistantMessageEvent")?;
            let ity = inner.get("type").and_then(Value::as_str)?;
            match ity {
                "text_delta" => Some(SessionUpdate::AgentMessageChunk(text_chunk(
                    inner.get("delta").and_then(Value::as_str).unwrap_or(""),
                ))),
                "thinking_delta" => Some(SessionUpdate::AgentThoughtChunk(text_chunk(
                    inner.get("delta").and_then(Value::as_str).unwrap_or(""),
                ))),
                "toolcall_start" => {
                    let id = inner.get("id").and_then(Value::as_str).unwrap_or("").to_owned();
                    let name = inner
                        .get("toolName")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    let tc = ToolCall::new(tool_call_id(&id), name.clone())
                        .kind(tool_kind(&name))
                        .status(ToolCallStatus::Pending);
                    Some(SessionUpdate::ToolCall(tc))
                }
                _ => None,
            }
        }
        "tool_execution_start" => {
            let id = ev.get("toolCallId").and_then(Value::as_str).unwrap_or("");
            let name = ev.get("toolName").and_then(Value::as_str).unwrap_or("");
            let fields = ToolCallUpdateFields::new()
                .status(ToolCallStatus::InProgress)
                .title(name.to_owned())
                .raw_input(ev.get("args").cloned().unwrap_or(Value::Null));
            Some(SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
                tool_call_id(id),
                fields,
            )))
        }
        "tool_execution_update" => {
            let id = ev.get("toolCallId").and_then(Value::as_str).unwrap_or("");
            let partial = ev.get("partialResult").cloned().unwrap_or(Value::Null);
            let text = content_to_text(partial.get("content").unwrap_or(&Value::Null));
            let fields = ToolCallUpdateFields::new()
                .content(vec![ToolCallContent::from(ContentBlock::Text(
                    TextContent::new(text),
                ))]);
            Some(SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
                tool_call_id(id),
                fields,
            )))
        }
        "tool_execution_end" => {
            let id = ev.get("toolCallId").and_then(Value::as_str).unwrap_or("");
            let is_error = ev.get("isError").and_then(Value::as_bool) == Some(true);
            let result = ev.get("result").cloned().unwrap_or(Value::Null);
            let text = content_to_text(result.get("content").unwrap_or(&Value::Null));
            let fields = ToolCallUpdateFields::new()
                .status(if is_error {
                    ToolCallStatus::Failed
                } else {
                    ToolCallStatus::Completed
                })
                .content(vec![ToolCallContent::from(ContentBlock::Text(
                    TextContent::new(text),
                ))])
                .raw_output(result);
            Some(SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
                tool_call_id(id),
                fields,
            )))
        }
        "auto_retry_start" => {
            let attempt = ev.get("attempt").and_then(Value::as_u64).unwrap_or(0);
            let err = ev.get("errorMessage").and_then(Value::as_str).unwrap_or("");
            Some(SessionUpdate::Notice(Notice::new(
                NoticeSeverity::Warning,
                format!("模型请求失败，自动重试（第 {} 次）", attempt),
            )
            .description(err.to_owned())))
        }
        "auto_retry_end" => {
            let success = ev.get("success").and_then(Value::as_bool) == Some(true);
            if success {
                None
            } else {
                let err = ev.get("finalError").and_then(Value::as_str).unwrap_or("未知错误");
                Some(SessionUpdate::Notice(
                    Notice::new(NoticeSeverity::Error, "自动重试失败").description(err.to_owned()),
                ))
            }
        }
        "compaction_start" => Some(SessionUpdate::Notice(
            Notice::new(NoticeSeverity::Info, "正在压缩上下文…"),
        )),
        "compaction_end" => {
            if ev.get("result").is_some() {
                Some(SessionUpdate::Notice(
                    Notice::new(NoticeSeverity::Info, "上下文压缩完成"),
                ))
            } else if ev.get("aborted").and_then(Value::as_bool) == Some(true) {
                Some(SessionUpdate::Notice(
                    Notice::new(NoticeSeverity::Warning, "上下文压缩被取消"),
                ))
            } else {
                let err = ev
                    .get("errorMessage")
                    .and_then(Value::as_str)
                    .unwrap_or("未知错误");
                Some(SessionUpdate::Notice(
                    Notice::new(NoticeSeverity::Error, "上下文压缩失败")
                        .description(err.to_owned()),
                ))
            }
        }
        "session_info_changed" => {
            let name = ev.get("name").and_then(Value::as_str).unwrap_or("");
            Some(SessionUpdate::SessionInfoUpdate(
                SessionInfoUpdate::new().title(name.to_owned()),
            ))
        }
        _ => None,
    }
}

/// pi get_messages 返回的历史消息 → ACP SessionUpdate 序列（回放用）。
pub fn replay_message(msg: &Value) -> Vec<SessionUpdate> {
    let role = msg.get("role").and_then(Value::as_str).unwrap_or("");
    let mut out = Vec::new();
    match role {
        "user" => {
            let text = content_to_text(msg.get("content").unwrap_or(&Value::Null));
            if !text.is_empty() {
                out.push(SessionUpdate::UserMessageChunk(text_chunk(&text)));
            }
        }
        "assistant" => {
            if let Value::Array(blocks) = msg.get("content").cloned().unwrap_or(Value::Null) {
                for b in &blocks {
                    let ty = b.get("type").and_then(Value::as_str).unwrap_or("");
                    match ty {
                        "text" => {
                            let t = b.get("text").and_then(Value::as_str).unwrap_or("");
                            if !t.is_empty() {
                                out.push(SessionUpdate::AgentMessageChunk(text_chunk(t)));
                            }
                        }
                        "thinking" => {
                            let t = b.get("thinking").and_then(Value::as_str).unwrap_or("");
                            if !t.is_empty() {
                                out.push(SessionUpdate::AgentThoughtChunk(text_chunk(t)));
                            }
                        }
                        "toolCall" => {
                            let id = b.get("id").and_then(Value::as_str).unwrap_or("").to_owned();
                            let name =
                                b.get("name").and_then(Value::as_str).unwrap_or("").to_owned();
                            let args = b.get("arguments").cloned().unwrap_or(Value::Null);
                            let tc = ToolCall::new(tool_call_id(&id), name.clone())
                                .kind(tool_kind(&name))
                                .status(ToolCallStatus::Completed)
                                .raw_input(args);
                            out.push(SessionUpdate::ToolCall(tc));
                        }
                        _ => {}
                    }
                }
            }
        }
        "toolResult" => {
            let id = msg.get("toolCallId").and_then(Value::as_str).unwrap_or("");
            let is_error = msg.get("isError").and_then(Value::as_bool) == Some(true);
            let text = content_to_text(msg.get("content").unwrap_or(&Value::Null));
            let fields = ToolCallUpdateFields::new()
                .status(if is_error {
                    ToolCallStatus::Failed
                } else {
                    ToolCallStatus::Completed
                })
                .content(vec![ToolCallContent::from(ContentBlock::Text(
                    TextContent::new(text),
                ))]);
            out.push(SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
                tool_call_id(id),
                fields,
            )));
        }
        _ => {}
    }
    out
}
