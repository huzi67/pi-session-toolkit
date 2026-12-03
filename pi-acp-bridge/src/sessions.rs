//! pi/omp session jsonl 扫描与元数据解析（用于 ACP session/list）。

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use serde_json::Value;

/// 一个历史会话的元数据。
#[derive(Debug, Clone)]
pub struct SessionMeta {
    pub id: String,
    pub cwd: Option<PathBuf>,
    pub title: Option<String>,
    /// ISO8601 时间戳（session 创建）。
    pub created: Option<String>,
    /// 最近活动时间（ISO8601）。
    pub updated: Option<String>,
    pub file: PathBuf,
}

/// 扫描 sessions_dir 下全部 *.jsonl（平铺），解析元数据。
pub fn scan_sessions(sessions_dir: &Path) -> Vec<SessionMeta> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(sessions_dir) else {
        return out;
    };
    for ent in rd.flatten() {
        let path = ent.path();
        if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
            continue;
        }
        if let Some(meta) = parse_session_meta(&path) {
            out.push(meta);
        }
    }
    out.sort_by(|a, b| b.updated.cmp(&a.updated));
    out
}

/// 解析单个 jsonl 文件。
///
/// 兼容两种来源：
/// - pi：第一行 {"type":"session","id":...,"cwd":...,"timestamp":...}，名称在最后的
///   {"type":"session_info","name":...} entry。
/// - omp：同样的 session header（迁移时已被提升到第一行），名称在 {"type":"title","title":...}。
fn parse_session_meta(path: &Path) -> Option<SessionMeta> {
    let file = std::fs::File::open(path).ok()?;
    let reader = BufReader::new(file);
    let mut header: Option<Value> = None;
    let mut last_name: Option<String> = None;
    let mut last_ts: Option<String> = None;
    let mut first_user_text: Option<String> = None;
    let mut line_count = 0usize;

    for line in reader.lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        line_count += 1;
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let ty = v.get("type").and_then(Value::as_str);
        match ty {
            Some("session") => {
                if header.is_none() {
                    header = Some(v.clone());
                }
            }
            Some("session_info") => {
                if let Some(n) = v.get("name").and_then(Value::as_str) {
                    if !n.is_empty() {
                        last_name = Some(n.to_owned());
                    }
                }
            }
            Some("title") => {
                // omp 扩展记录
                if let Some(t) = v.get("title").and_then(Value::as_str) {
                    if !t.is_empty() {
                        last_name = Some(t.to_owned());
                    }
                }
            }
            Some("message") => {
                if first_user_text.is_none() {
                    let msg = &v["message"];
                    if msg.get("role").and_then(Value::as_str) == Some("user") {
                        let text = extract_text(msg.get("content"));
                        if !text.is_empty() {
                            first_user_text = Some(truncate(&text, 80));
                        }
                    }
                }
                if let Some(t) = v
                    .get("timestamp")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| v["message"].get("timestamp").and_then(Value::as_str).map(str::to_owned))
                {
                    last_ts = Some(t);
                }
            }
            _ => {
                if let Some(t) = v.get("timestamp").and_then(Value::as_str) {
                    last_ts = Some(t.to_owned());
                }
            }
        }
    }
    let header = header?;
    let id = header.get("id").and_then(Value::as_str)?.to_owned();
    let cwd = header
        .get("cwd")
        .and_then(Value::as_str)
        .map(PathBuf::from);
    let created = header
        .get("timestamp")
        .and_then(Value::as_str)
        .map(str::to_owned);
    // 时间戳兜底：文件 mtime
    let updated = last_ts.or_else(|| {
        std::fs::metadata(path)
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| {
                let dt: chrono::DateTime<chrono::Utc> = t.into();
                Some(dt.to_rfc3339())
            })
    });
    let title = last_name.or(first_user_text);
    let _ = line_count;
    Some(SessionMeta {
        id,
        cwd,
        title,
        created,
        updated,
        file: path.to_path_buf(),
    })
}

/// 从 pi message.content（string 或 block 数组）提取纯文本。
fn extract_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter_map(|b| {
                let ty = b.get("type").and_then(Value::as_str)?;
                match ty {
                    "text" => b.get("text").and_then(Value::as_str).map(str::to_owned),
                    _ => None,
                }
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn truncate(s: &str, max: usize) -> String {
    let s = s.replace(char::is_whitespace, " ");
    let s = s.trim();
    if s.chars().count() <= max {
        s.to_owned()
    } else {
        format!("{}…", s.chars().take(max).collect::<String>())
    }
}

/// 按 id 精确查找 session 文件（用于 session/delete 与 load 校验）。
pub fn find_session_file(sessions_dir: &Path, id: &str) -> Option<PathBuf> {
    scan_sessions(sessions_dir)
        .into_iter()
        .find(|m| m.id == id)
        .map(|m| m.file)
}
