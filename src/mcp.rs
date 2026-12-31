//! 只读 MCP stdio 服务（MCP 2024-11-05，换行分隔 JSON-RPC 2.0）。
//!
//! 安全约束：
//! - 只暴露 `search_notes` 与 `read_note_basic` 两个只读工具，写工具/未知工具直接拒绝；
//! - 串行处理每个请求，统一限速（默认 3s）、请求预算（默认 100、硬上限 500）与风控熔断；
//! - stdout 只写协议帧（每行一个 JSON 对象 + `\n`），日志/提示只写 stderr，绝不写盘或拉评论。

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::Mutex;

use crate::api::feed::{get_note_typed, parse_note_url};
use crate::api::search::search_notes_typed;
use crate::config::{read_cookies, resolve_home, resolve_paths};
use crate::error::{ApiError, ErrorKind};
use crate::output::url_of;
use crate::search_extra::{clean_and_validate_keywords, clean_search_keyword};
use crate::session::{Session, bootstrap_typed, build_session};
use crate::token_index::{
    account_tag_of_cookies, build_note_feed_url, load_index, select_cached_token,
};

pub const DEFAULT_MAX_REQUESTS: usize = 100;
pub const HARD_MAX_REQUESTS: usize = 500;
pub const MIN_INTERVAL_SECS: u64 = 3;

const MAX_QUEUE_WAIT_SECS: u64 = 20;

/// 限速 / 预算 / 风控熔断纯状态机（与 HTTP 解耦，便于离线测试）。
pub struct McpGuard {
    max_requests: usize,
    used_requests: usize,
    min_interval: Duration,
    last_call_at: Option<Instant>,
    circuit_open: bool,
    circuit_reason: String,
}

impl McpGuard {
    pub fn new(max_requests: usize, min_interval: Duration) -> Self {
        Self {
            max_requests: max_requests.clamp(1, HARD_MAX_REQUESTS),
            used_requests: 0,
            min_interval,
            last_call_at: None,
            circuit_open: false,
            circuit_reason: String::new(),
        }
    }

    pub fn is_circuit_open(&self) -> bool {
        self.circuit_open
    }

    pub fn remaining_requests(&self) -> usize {
        self.max_requests.saturating_sub(self.used_requests)
    }

    pub fn trip_circuit(&mut self, reason: &str) {
        self.circuit_open = true;
        self.circuit_reason = reason.chars().take(300).collect();
    }

    fn check_ready_and_schedule(&mut self) -> Result<(Instant, Duration), String> {
        self.check_ready_and_schedule_inner(true)
    }

    fn check_ready_and_schedule_inner(&mut self, check_budget: bool) -> Result<(Instant, Duration), String> {
        if self.circuit_open {
            return Err(format!(
                "已触发风控熔断，本进程不再继续发送任何请求（原因：{}）。建议停止调用并稍后人工检查账号与风控状态。",
                self.circuit_reason
            ));
        }
        if check_budget && self.used_requests >= self.max_requests {
            return Err(format!(
                "MCP 请求预算已用尽（{}/{}），本进程拒绝继续调用工具。",
                self.used_requests, self.max_requests
            ));
        }
        let now = Instant::now();
        let scheduled_at = match self.last_call_at {
            Some(last) => {
                let next_at = last + self.min_interval;
                if next_at > now { next_at } else { now }
            }
            None => now,
        };
        let wait = scheduled_at.saturating_duration_since(now);
        if wait.as_secs_f64() > MAX_QUEUE_WAIT_SECS as f64 {
            return Err(format!("排队超时：距离下次允许请求还需等待 {:.1}s（上限 {}s）", wait.as_secs_f64(), MAX_QUEUE_WAIT_SECS));
        }
        Ok((scheduled_at, wait))
    }

    /// 仅做限速（推进 last_call_at 以保持与后续请求的间隔），不消耗工具请求预算；
    /// 同时检查熔断与预算上限（预算用尽时报错）。生产路径的首次 bootstrap 用 `throttle_for_bootstrap`，
    /// 本方法保留供测试与预算语义校验（spec §6.3）。
    pub fn throttle_only(&mut self) -> Result<Duration, String> {
        let (scheduled_at, wait) = self.check_ready_and_schedule()?;
        self.last_call_at = Some(scheduled_at);
        Ok(wait)
    }

    /// bootstrap 专用限速：与 `throttle_only` 相同地检查熔断与排队上限并推进 `last_call_at`，
    /// 但跳过工具请求预算判断，避免 `max_requests == 1` 时唯一一次工具调用先耗尽预算后无法初始化会话。
    pub fn throttle_for_bootstrap(&mut self) -> Result<Duration, String> {
        let (scheduled_at, wait) = self.check_ready_and_schedule_inner(false)?;
        self.last_call_at = Some(scheduled_at);
        Ok(wait)
    }

    /// 每次真实工具调用前记账一次：返回调用方需要 sleep 的间隔后再发请求。
    pub fn before_request(&mut self) -> Result<Duration, String> {
        let (scheduled_at, wait) = self.check_ready_and_schedule()?;
        self.used_requests += 1;
        self.last_call_at = Some(scheduled_at);
        Ok(wait)
    }

    pub fn record_result<T>(&mut self, res: &Result<T, ApiError>) {
        if let Err(e) = res
            && e.kind == ErrorKind::RiskBlocked
        {
            self.trip_circuit(&e.message);
        }
    }
}

fn tool_error(text: &str) -> Value {
    json!({
        "content": [{"type": "text", "text": text}],
        "isError": true,
    })
}

fn tool_ok(value: &Value) -> Value {
    let text = serde_json::to_string(value).unwrap_or_else(|_| "null".to_string());
    json!({
        "content": [{"type": "text", "text": text}],
        "isError": false,
    })
}

fn rpc_result(id: &Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn rpc_error(id: &Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

fn tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "search_notes",
            "description": "只读搜索小红书笔记并返回精简列表（受 3 秒间隔、请求预算与风控熔断保护；不写盘）。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "keyword": {"type": "string", "maxLength": 50},
                    "count": {"type": "integer", "minimum": 1, "maximum": 20, "default": 10}
                },
                "required": ["keyword"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "read_note_basic",
            "description": "只读读取小红书笔记基础信息（标题/正文/互动数/图片链接，不拉评论、不下载图片；受 3 秒间隔、请求预算与风控熔断保护）。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url_or_id": {"type": "string"},
                    "xsec_token": {"type": "string"}
                },
                "required": ["url_or_id"],
                "additionalProperties": false
            }
        }),
    ]
}

fn validate_tool_args(name: &str, args: &Value) -> Result<Value, String> {
    match name {
        "search_notes" => {
            let kw = args.get("keyword").and_then(|v| v.as_str()).unwrap_or("").trim();
            if kw.is_empty() {
                return Err("参数 keyword 不能为空".to_string());
            }
            if kw.chars().count() > 100 {
                return Err("参数 keyword 长度不能超过 100 字符".to_string());
            }
            // 原始载荷防超长闸门（100）；清洗后有效关键词上限 50 由 clean_and_validate_keywords 拦截。
            // Spec §70.4 / §70.5：清洗后为空、超 50 字或 URL 误输均在此本地预检拦截，
            // 先于 run_mcp_io 的 before_request（扣预算）与 real_call_tool 的 ensure_session（联网）。
            let raw_kw = kw.to_string();
            let (cleaned_list, warnings) = clean_and_validate_keywords(std::slice::from_ref(&raw_kw))
                .map_err(|e| e.to_string())?;
            let cleaned = cleaned_list.into_iter().next().unwrap_or_default();
            for w in warnings {
                eprintln!("warn: {w}");
            }
            let count = args.get("count").and_then(|v| v.as_u64()).unwrap_or(10).clamp(1, 20) as usize;
            Ok(json!({"keyword": cleaned, "count": count}))
        }
        "read_note_basic" => {
            let target = args.get("url_or_id").and_then(|v| v.as_str()).unwrap_or("").trim();
            if target.is_empty() {
                return Err("参数 url_or_id 不能为空".to_string());
            }
            Ok(args.clone())
        }
        _ => Err("本 MCP 服务仅提供只读工具 search_notes 与 read_note_basic".to_string()),
    }
}

/// 泛型 stdio JSON-RPC 循环：可注入 mock `call_tool` 做纯内存离线测试。
/// `call_tool` 返回 `Ok(Value)` 时封装为 JSON 文本结果；返回 `Err(ApiError)` 时记入熔断并返回 `isError: true`。
pub async fn run_mcp_io<R, W, F, Fut>(
    reader: R,
    writer: W,
    guard: Arc<Mutex<McpGuard>>,
    env: Option<&str>,
    call_tool: F,
) -> std::io::Result<()>
where
    R: tokio::io::AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
    F: Fn(String, Value) -> Fut,
    Fut: std::future::Future<Output = Result<Value, ApiError>>,
{
    let mut lines = BufReader::new(reader).lines();
    let mut writer = writer;
    let home_root = resolve_home(env);
    while let Some(line) = lines.next_line().await? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parsed: Result<Value, _> = serde_json::from_str(trimmed);
        let response: Option<Value> = match parsed {
            Err(_) => Some(rpc_error(&Value::Null, -32700, "Parse error")),
            Ok(v) if !v.is_object() => Some(rpc_error(&Value::Null, -32600, "Invalid Request")),
            Ok(v) => {
                let obj = v.as_object().unwrap();
                let has_id = obj.contains_key("id");
                let id = obj.get("id").cloned().unwrap_or(Value::Null);
                let method = obj.get("method").and_then(|m| m.as_str()).unwrap_or("");
                if !has_id {
                    // notification：不输出任何响应
                    None
                } else {
                    match method {
                        "initialize" => {
                            let pv = obj.get("params")
                                .and_then(|p| p.get("protocolVersion"))
                                .and_then(|x| x.as_str())
                                .filter(|s| !s.trim().is_empty())
                                .unwrap_or("2024-11-05");
                            Some(rpc_result(&id, json!({
                                "protocolVersion": pv,
                                "capabilities": {"tools": {"listChanged": false}},
                                "serverInfo": {"name": "xhs-cli", "version": env!("CARGO_PKG_VERSION")}
                            })))
                        }
                        "ping" => Some(rpc_result(&id, json!({}))),
                        "tools/list" => Some(rpc_result(&id, json!({"tools": tool_definitions()}))),
                        "tools/call" => {
                            let params = obj.get("params").cloned().unwrap_or(Value::Null);
                            let name = params.get("name").and_then(|n| n.as_str()).unwrap_or("").to_string();
                            let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
                            match validate_tool_args(&name, &args) {
                                Err(msg) => Some(rpc_result(&id, tool_error(&msg))),
                                Ok(norm_args) => {
                                    // 本地预检必须先于 before_request：缺 token 等纯本地失败不占预算、不推进限速。
                                    let precheck = if name == "read_note_basic" {
                                        let tag = current_account_tag_from_disk(&home_root);
                                        resolve_read_url(&home_root, &norm_args, &tag).map(|_| ())
                                    } else {
                                        Ok(())
                                    };
                                    match precheck {
                                        Err(e) => Some(rpc_result(&id, tool_error(&e.message))),
                                        Ok(()) => {
                                            let before = { guard.lock().await.before_request() };
                                            match before {
                                                Err(msg) => Some(rpc_result(&id, tool_error(&msg))),
                                                Ok(wait) => {
                                                    if !wait.is_zero() {
                                                        tokio::time::sleep(wait).await;
                                                    }
                                                    match call_tool(name, norm_args).await {
                                                        Ok(val) => Some(rpc_result(&id, tool_ok(&val))),
                                                        Err(e) => {
                                                            guard.lock().await.record_result(&Err::<(), ApiError>(e.clone()));
                                                            let msg = match e.kind {
                                                                ErrorKind::RiskBlocked => format!("触发风控（已触发熔断，后续工具调用将被拒绝）：{}", e.message),
                                                                ErrorKind::LoginExpired | ErrorKind::NotLoggedIn => {
                                                                    format!("登录态失效，请先执行 xhs-cli login 重新登录：{}", e.message)
                                                                }
                                                                ErrorKind::Business => e.message.clone(),
                                                            };
                                                            Some(rpc_result(&id, tool_error(&msg)))
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        _ => Some(rpc_error(&id, -32601, "Method not found")),
                    }
                }
            }
        };
        if let Some(resp) = response {
            let mut bytes = serde_json::to_vec(&resp)?;
            bytes.push(b'\n');
            writer.write_all(&bytes).await?;
            writer.flush().await?;
        }
    }
    Ok(())
}

fn business_err(msg: impl Into<String>) -> ApiError {
    ApiError { kind: ErrorKind::Business, code: None, message: msg.into(), verify_type: None, verify_uuid: None }
}

/// 本地磁盘 cookies 的账号 tag（只读本地文件，0 网络），供 bootstrap 前的本地预检使用。
fn current_account_tag_from_disk(home_root: &std::path::Path) -> String {
    let home_str = home_root.to_string_lossy().to_string();
    let cookie_path = resolve_paths(Some(&home_str)).cookie;
    match read_cookies(&cookie_path) {
        Ok(cookies) => account_tag_of_cookies(&cookies),
        Err(_) => String::new(),
    }
}

fn resolve_read_url(home_root: &std::path::Path, args: &Value, current_tag: &str) -> Result<(String, String), ApiError> {
    let raw = args.get("url_or_id").and_then(|v| v.as_str()).unwrap_or("").trim();
    let explicit_token = args.get("xsec_token").and_then(|v| v.as_str()).map(|s| s.trim()).filter(|s| !s.is_empty());
    let index = load_index(home_root);
    if raw.contains("http") {
        let parsed = parse_note_url(raw);
        if parsed.note_id.is_empty() {
            return Err(business_err("无法从链接解析 note_id"));
        }
        let cached = if explicit_token.is_none() && parsed.xsec_token.is_empty() {
            select_cached_token(&index, &parsed.note_id, current_tag)
        } else {
            None
        };
        let (token, source) = if let Some(t) = explicit_token {
            (t.to_string(), parsed.xsec_source.clone())
        } else if !parsed.xsec_token.is_empty() {
            (parsed.xsec_token.clone(), parsed.xsec_source.clone())
        } else if let Some((t, s)) = cached {
            (t, s)
        } else {
            return Err(business_err("链接缺少 xsec_token，请补充 xsec_token 参数后重试（未发起网络请求）"));
        };
        if token.is_empty() {
            return Err(business_err("链接缺少 xsec_token，请补充 xsec_token 参数后重试（未发起网络请求）"));
        }
        let url = build_note_feed_url(&parsed.note_id, &token, &source);
        return Ok((parsed.note_id, url));
    }
    let note_id = raw.to_string();
    let cached = if explicit_token.is_none() {
        select_cached_token(&index, &note_id, current_tag)
    } else {
        None
    };
    let (token, source) = if let Some(t) = explicit_token {
        (t.to_string(), String::new())
    } else if let Some((t, s)) = cached {
        (t, s)
    } else {
        return Err(business_err("纯 note_id 缺少 xsec_token：请传入完整笔记链接或补充 xsec_token（未发起网络请求）"));
    };
    if token.is_empty() {
        return Err(business_err("纯 note_id 缺少 xsec_token：请传入完整笔记链接或补充 xsec_token（未发起网络请求）"));
    }
    Ok((note_id.clone(), build_note_feed_url(&note_id, &token, &source)))
}

/// 首次使用时在限速与熔断保护下初始化会话：bootstrap 预检不占工具预算，但受 min_interval 与 record_result 约束。
pub async fn ensure_session(
    env: Option<&str>,
    session_slot: &Arc<Mutex<Option<Session>>>,
    mcp_guard: &Arc<Mutex<McpGuard>>,
) -> Result<(), ApiError> {
    if session_slot.lock().await.is_some() {
        return Ok(());
    }
    let wait = { mcp_guard.lock().await.throttle_for_bootstrap().map_err(business_err)? };
    if !wait.is_zero() {
        tokio::time::sleep(wait).await;
    }
    let mut guard = session_slot.lock().await;
    if guard.is_some() {
        return Ok(());
    }
    let mut s = build_session(env).map_err(business_err)?;
    let res = bootstrap_typed(&mut s).await;
    mcp_guard.lock().await.record_result(&res);
    res?;
    *guard = Some(s);
    Ok(())
}

async fn real_call_tool(
    env: Option<&str>,
    session_slot: &Arc<Mutex<Option<Session>>>,
    guard: &Arc<Mutex<McpGuard>>,
    name: &str,
    args: &Value,
) -> Result<Value, ApiError> {
    let home_root = resolve_home(env);
    // 本地预检必须先于 Session 初始化与 bootstrap：纯 note_id 无 token 时 0 网络请求。
    let pre_resolved_url = if name == "read_note_basic" {
        let tag = current_account_tag_from_disk(&home_root);
        Some(resolve_read_url(&home_root, args, &tag)?.1)
    } else {
        None
    };
    ensure_session(env, session_slot, guard).await?;
    let mut slot = session_slot.lock().await;
    let s = slot.as_mut().unwrap();
    match name {
        "search_notes" => {
            let raw_kw = args.get("keyword").and_then(|v| v.as_str()).unwrap_or("");
            // 防御性幂等清洗：正常路径下 args 已由 validate_tool_args 清洗并校验。
            let (kw_cleaned, _) = clean_search_keyword(raw_kw);
            let kw = kw_cleaned.as_str();
            let count = args.get("count").and_then(|v| v.as_u64()).unwrap_or(10).clamp(1, 20) as usize;
            let rows = search_notes_typed(s, kw, count).await?;
            let list: Vec<Value> = rows.iter().map(|r| json!({
                "note_id": r.id,
                "title": r.title,
                "user": r.user,
                "liked_count": r.liked,
                "xsec_token": r.share,
                "url": url_of(&r.id, &r.share),
            })).collect();
            Ok(Value::Array(list))
        }
        "read_note_basic" => {
            let url = pre_resolved_url.unwrap_or_default();
            let n = get_note_typed(s, &url).await?;
            let parsed = parse_note_url(&url);
            Ok(json!({
                "note_id": parsed.note_id,
                "title": n.title,
                "desc": n.desc.chars().take(4000).collect::<String>(),
                "liked_count": n.liked,
                "collected_count": n.collected,
                "comment_count": n.comments,
                "tags": n.tags,
                "image_urls": n.images,
            }))
        }
        _ => Err(business_err("本 MCP 服务仅提供只读工具 search_notes 与 read_note_basic")),
    }
}

/// 真实 MCP stdio 入口：stdout 只输出 JSON-RPC 帧，返回进程退出码。
pub async fn cmd_mcp(env: Option<&str>, max_requests: usize) -> i32 {
    if max_requests > HARD_MAX_REQUESTS {
        eprintln!("warn: --max-requests {max_requests} 超过硬上限 {HARD_MAX_REQUESTS}，已按 {HARD_MAX_REQUESTS} 封顶");
    }
    let guard = Arc::new(Mutex::new(McpGuard::new(max_requests, Duration::from_secs(MIN_INTERVAL_SECS))));
    let sessions: Arc<Mutex<Option<Session>>> = Arc::new(Mutex::new(None));
    let env_owned = env.map(|s| s.to_string());
    let res = run_mcp_io(tokio::io::stdin(), tokio::io::stdout(), guard.clone(), env, move |name: String, args: Value| {
        let sessions = sessions.clone();
        let env = env_owned.clone();
        let guard = guard.clone();
        async move { real_call_tool(env.as_deref(), &sessions, &guard, &name, &args).await }
    }).await;
    match res {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("MCP stdio 读写错误: {e}");
            1
        }
    }
}
