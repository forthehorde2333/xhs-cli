//! Task 4: 只读 + 限速 + 预算 + 风控熔断 MCP 测试（纯内存 duplex + 子进程 stdio）。

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Mutex;

use xhs_cli::error::{ApiError, ErrorKind};
use xhs_cli::mcp::{DEFAULT_MAX_REQUESTS, HARD_MAX_REQUESTS, McpGuard, MIN_INTERVAL_SECS, ensure_session, run_mcp_io};
use xhs_cli::session::Session;

static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct EnvGuard;
impl Drop for EnvGuard {
    fn drop(&mut self) {
        unsafe {
            std::env::remove_var("XHS_EDITH_BASE_URL_OVERRIDE");
            std::env::remove_var("XHS_DS_BASE_URL_OVERRIDE");
        }
    }
}

fn risk_err() -> ApiError {
    ApiError {
        kind: ErrorKind::RiskBlocked,
        code: Some(300012),
        message: "触发小红书 IP/签名风控拦截（code 300012/300015）".to_string(),
        verify_type: None,
        verify_uuid: None,
    }
}

fn login_err() -> ApiError {
    ApiError {
        kind: ErrorKind::LoginExpired,
        code: Some(-100),
        message: "登录态已过期".to_string(),
        verify_type: None,
        verify_uuid: None,
    }
}

fn call_line(id: i64, name: &str, args: Value) -> String {
    format!("{}\n", json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":name,"arguments":args}}))
}

async fn run_lines(input: &str, guard: McpGuard, calls: Arc<StdMutex<Vec<(String, Value)>>>, responder: impl Fn(usize, &str, &Value) -> Result<Value, ApiError> + Send + 'static) -> Vec<Value> {
    let home = tmp_home("run");
    let rows = run_lines_in(&home, input, guard, calls, responder).await;
    let _ = std::fs::remove_dir_all(&home);
    rows
}

async fn run_lines_in(home: &std::path::Path, input: &str, guard: McpGuard, calls: Arc<StdMutex<Vec<(String, Value)>>>, responder: impl Fn(usize, &str, &Value) -> Result<Value, ApiError> + Send + 'static) -> Vec<Value> {
    run_lines_shared(home, input, Arc::new(Mutex::new(guard)), calls, responder).await
}

async fn run_lines_shared(home: &std::path::Path, input: &str, guard: Arc<Mutex<McpGuard>>, calls: Arc<StdMutex<Vec<(String, Value)>>>, responder: impl Fn(usize, &str, &Value) -> Result<Value, ApiError> + Send + 'static) -> Vec<Value> {
    let (client, server) = tokio::io::duplex(65536);
    let (r, w) = tokio::io::split(server);
    let env = home.to_str().unwrap().to_string();
    let handle = tokio::spawn(async move {
        let n = std::cell::Cell::new(0usize);
        run_mcp_io(r, w, guard, Some(&env), move |name: String, args: Value| {
            let idx = n.get();
            n.set(idx + 1);
            calls.lock().unwrap().push((name.clone(), args.clone()));
            let res = responder(idx, &name, &args);
            async move { res }
        }).await
    });
    let (mut cr, mut cw) = tokio::io::split(client);
    cw.write_all(input.as_bytes()).await.unwrap();
    cw.shutdown().await.unwrap();
    let mut out = String::new();
    cr.read_to_string(&mut out).await.unwrap();
    handle.await.unwrap().unwrap();
    out.lines().map(|l| serde_json::from_str(l).expect("stdout 每一行都必须是合法 JSON")).collect()
}

async fn run_lines_fut_shared(home: &std::path::Path, input: &str, guard: Arc<Mutex<McpGuard>>, calls: Arc<StdMutex<Vec<(String, Value)>>>, responder: impl Fn(usize, String, Value) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value, ApiError>> + Send>> + Send + 'static) -> Vec<Value> {
    let (client, server) = tokio::io::duplex(65536);
    let (r, w) = tokio::io::split(server);
    let env = home.to_str().unwrap().to_string();
    let handle = tokio::spawn(async move {
        let n = std::cell::Cell::new(0usize);
        run_mcp_io(r, w, guard, Some(&env), move |name: String, args: Value| {
            let idx = n.get();
            n.set(idx + 1);
            calls.lock().unwrap().push((name.clone(), args.clone()));
            responder(idx, name, args)
        }).await
    });
    let (mut cr, mut cw) = tokio::io::split(client);
    cw.write_all(input.as_bytes()).await.unwrap();
    cw.shutdown().await.unwrap();
    let mut out = String::new();
    cr.read_to_string(&mut out).await.unwrap();
    handle.await.unwrap().unwrap();
    out.lines().map(|l| serde_json::from_str(l).expect("stdout 每一行都必须是合法 JSON")).collect()
}

#[tokio::test]
async fn tools_list_exposes_exactly_two_readonly_tools_and_clean_stdout() {
    let calls = Arc::new(StdMutex::new(Vec::new()));
    let input = format!("{}\n{}\n{}\n{}\n",
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"ping"}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/list"}),
    );
    let rows = run_lines(&input, McpGuard::new(10, Duration::ZERO), calls.clone(), |_, _, _| panic!("不应触发工具调用")).await;
    assert_eq!(rows.len(), 3, "initialize+ping+tools/list 共 3 个带 id 请求，notification 零输出: {rows:?}");
    for r in &rows { assert_eq!(r["jsonrpc"], "2.0"); }
    assert_eq!(rows[0]["result"]["protocolVersion"], "2024-11-05");
    assert_eq!(rows[0]["result"]["serverInfo"]["name"], "xhs-cli");
    assert_eq!(rows[1]["result"], json!({}));
    let tools = rows[2]["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 2);
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert!(names.contains(&"search_notes") && names.contains(&"read_note_basic"));
    for bad in ["comment", "like", "post", "edit", "fav", "upload"] { assert!(!names.contains(&bad)); }
    for t in tools {
        assert_eq!(t["inputSchema"]["type"], "object");
        assert_eq!(t["inputSchema"]["additionalProperties"], false);
    }
    assert!(calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn unknown_tool_and_write_tool_call_rejected_without_network() {
    let calls = Arc::new(StdMutex::new(Vec::new()));
    let input = format!("{}{}", call_line(1, "like", json!({})), call_line(2, "post", json!({})));
    let rows = run_lines(&input, McpGuard::new(10, Duration::ZERO), calls.clone(), |_, _, _| Ok(json!({}))).await;
    assert_eq!(rows.len(), 2);
    for r in &rows {
        assert_eq!(r["result"]["isError"], true);
        assert!(r["result"]["content"][0]["text"].as_str().unwrap().contains("仅提供只读"));
    }
    assert_eq!(calls.lock().unwrap().len(), 0);
}

#[tokio::test]
async fn circuit_breaker_blocks_all_subsequent_calls_after_risk_blocked() {
    let calls = Arc::new(StdMutex::new(Vec::new()));
    let input = format!("{}{}",
        call_line(1, "search_notes", json!({"keyword":"咖啡"})),
        call_line(2, "read_note_basic", json!({"url_or_id":"https://www.xiaohongshu.com/explore/abc?xsec_token=t"})));
    let rows = run_lines(&input, McpGuard::new(10, Duration::ZERO), calls.clone(), |i, _, _| {
        if i == 0 { Err(risk_err()) } else { Ok(json!([{"note_id":"x"}])) }
    }).await;
    assert_eq!(rows[0]["result"]["isError"], true);
    assert_eq!(rows[1]["result"]["isError"], true);
    let t = rows[1]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(t.contains("风控") || t.contains("熔断"), "实际 text={t}");
    assert_eq!(calls.lock().unwrap().len(), 1, "熔断后不得再进 backend");
}

#[tokio::test]
async fn request_budget_enforced() {
    let calls = Arc::new(StdMutex::new(Vec::new()));
    let input: String = (1..=3).map(|i| call_line(i, "search_notes", json!({"keyword":"露营"}))).collect();
    let rows = run_lines(&input, McpGuard::new(2, Duration::ZERO), calls.clone(), |_, _, _| Ok(json!([]))).await;
    assert_eq!(rows[0]["result"]["isError"], false);
    assert_eq!(rows[1]["result"]["isError"], false);
    assert_eq!(rows[2]["result"]["isError"], true);
    assert!(rows[2]["result"]["content"][0]["text"].as_str().unwrap().contains("预算"));
    assert_eq!(calls.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn malformed_line_returns_parse_error_and_loop_survives() {
    let input = format!("not json\n{{broken\n{}\n", json!({"jsonrpc":"2.0","id":9,"method":"ping"}));
    let rows = run_lines(&input, McpGuard::new(10, Duration::ZERO), Arc::new(StdMutex::new(Vec::new())), |_, _, _| Ok(json!({}))).await;
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["error"]["code"], -32700);
    assert_eq!(rows[0]["id"], Value::Null);
    assert_eq!(rows[1]["error"]["code"], -32700);
    assert_eq!(rows[2]["id"], 9);
    assert_eq!(rows[2]["result"], json!({}));
}

#[tokio::test]
async fn unknown_method_and_invalid_search_args() {
    let calls = Arc::new(StdMutex::new(Vec::new()));
    let long_kw = "长".repeat(101);
    let input = format!("{}{}{}{}{}",
        json!({"jsonrpc":"2.0","id":1,"method":"no/such"}) , "\n",
        call_line(2, "search_notes", json!({"keyword":""})),
        call_line(3, "search_notes", json!({"keyword":"  "})),
        call_line(4, "search_notes", json!({"keyword":long_kw})),
    );
    let rows = run_lines(&input, McpGuard::new(10, Duration::ZERO), calls.clone(), |_, _, _| Ok(json!([]))).await;
    assert_eq!(rows[0]["error"]["code"], -32601);
    assert_eq!(rows[1]["result"]["isError"], true);
    assert_eq!(rows[2]["result"]["isError"], true);
    assert_eq!(rows[3]["result"]["isError"], true);
    assert_eq!(calls.lock().unwrap().len(), 0, "参数非法不占预算不调 backend");
}

#[tokio::test]
async fn login_expired_hint_and_guard_state_methods() {
    let calls = Arc::new(StdMutex::new(Vec::new()));
    let rows = run_lines(&call_line(1, "search_notes", json!({"keyword":"ok"})), McpGuard::new(10, Duration::ZERO), calls, |_, _, _| Err(login_err())).await;
    assert_eq!(rows[0]["result"]["isError"], true);
    let text = rows[0]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("login"), "登录失效应提示 login: {text}");

    let mut g = McpGuard::new(9999, Duration::from_secs(3));
    assert!(!g.is_circuit_open());
    let d1 = g.before_request().unwrap();
    assert_eq!(d1, Duration::ZERO);
    let d2 = g.before_request().unwrap();
    assert!(d2 > Duration::from_millis(2000) && d2 <= Duration::from_secs(3));
    g.trip_circuit("手动熔断");
    assert!(g.is_circuit_open());
    assert!(g.before_request().is_err());
    let mut g2 = McpGuard::new(0, Duration::ZERO);
    assert!(g2.before_request().is_ok(), "max_requests 至少 clamp 到 1");
}

fn tmp_home(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("xhs-mcp-test-{}-{tag}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    dir
}

#[test]
fn mcp_subprocess_stdio_smoke_clean_lines_and_cli_args() {
    let home = tmp_home("smoke");
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_xhs-cli"))
        .arg("mcp")
        .env("XHS_HOME", &home)
        .env_remove("XHS_EDITH_BASE_URL_OVERRIDE")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn().unwrap();
    {
        use std::io::Write;
        let stdin = child.stdin.as_mut().unwrap();
        stdin.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\"}\n").unwrap();
        stdin.write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n").unwrap();
        stdin.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}\n").unwrap();
        stdin.write_all(b"garbage line\n").unwrap();
    }
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(0), "stderr={}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8(out.stdout).unwrap();
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 3, "initialize + tools/list + 1 parse error，无 notification 响应: {stdout}");
    for l in &lines { let _: Value = serde_json::from_str(l).expect("子进程 stdout 必须全是 JSON"); }

    // 非数字 --max-requests → 退出码 2 且 stdout 为空
    let bad = std::process::Command::new(env!("CARGO_BIN_EXE_xhs-cli"))
        .args(["mcp", "--max-requests", "abc"])
        .env("XHS_HOME", &home)
        .output().unwrap();
    assert_eq!(bad.status.code(), Some(2));
    assert!(bad.stdout.is_empty(), "参数错误绝不能污染 stdout");
    assert!(!bad.stderr.is_empty());
}

#[test]
fn mcp_subprocess_risk_461_trips_breaker_and_max_requests_clamped() {
    // 本地 mock server：所有请求一律回 HTTP 461；记录请求次数。
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hits2 = hits.clone();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop2 = stop.clone();
    let srv = std::thread::spawn(move || {
        listener.set_nonblocking(true).unwrap();
        while !stop2.load(std::sync::atomic::Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    use std::io::{Read, Write};
                    stream.set_nonblocking(false).unwrap();
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    loop {
                        match stream.read(&mut tmp) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                buf.extend_from_slice(&tmp[..n]);
                                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                    let headers = String::from_utf8_lossy(&buf[..pos]).to_string();
                                    let cl = headers.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok())).unwrap_or(0);
                                    if buf.len() >= pos + 4 + cl { break; }
                                }
                            }
                        }
                    }
                    hits2.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let req_path = {
                        let text = String::from_utf8_lossy(&buf).to_string();
                        text.lines().next().and_then(|l| l.split_whitespace().nth(1)).unwrap_or("").to_string()
                    };
                    if req_path.contains("/api/sec/v1/ds") {
                        let body = "function getdss() { return '1783929625569'; };";
                        let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: text/javascript\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
                        let _ = stream.write_all(resp.as_bytes());
                        continue;
                    }
                    let body = "{\"code\":300012,\"success\":false,\"msg\":\"risk\"}";
                    let resp = format!("HTTP/1.1 461 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
                    let _ = stream.write_all(resp.as_bytes());
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(20)),
                Err(_) => break,
            }
        }
    });

    let home = tmp_home("461");
    let cookies_json = serde_json::json!({"cookies":[{"name":"a1","value":"test-a1-value"},{"name":"gid","value":"test-gid-value"},{"name":"web_session","value":"test-ws-value"}]}).to_string();
    std::fs::write(home.join("bin").join("cookies.json"), cookies_json).unwrap();
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_xhs-cli"))
        .args(["mcp", "--max-requests", "9999"])
        .env("XHS_HOME", &home)
        .env("XHS_EDITH_BASE_URL_OVERRIDE", format!("http://{addr}"))
        .env("XHS_DS_BASE_URL_OVERRIDE", format!("http://{addr}/api/sec/v1/ds"))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn().unwrap();
    {
        use std::io::Write;
        let stdin = child.stdin.as_mut().unwrap();
        for i in 1..=5 {
            writeln!(stdin, "{}", call_line(i, "search_notes", json!({"keyword":"test"}))).unwrap();
        }
    }
    let out = child.wait_with_output().unwrap();
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = srv.join();
    assert_eq!(out.status.code(), Some(0), "stderr={}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8(out.stdout).unwrap();
    let rows: Vec<Value> = stdout.lines().map(|l| serde_json::from_str(l).expect("stdout 全为 JSON")).collect();
    assert_eq!(rows.len(), 5);
    assert_eq!(rows[0]["result"]["isError"], true);
    for r in &rows[1..] { assert_eq!(r["result"]["isError"], true); }
    let first_text = rows[0]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(first_text.contains("风控"), "首次风控提示: {first_text}");
    assert!(first_text.chars().count() < 1000);
    let n_hits = hits.load(std::sync::atomic::Ordering::Relaxed);
    assert!((1..=2).contains(&n_hits), "461 后必须熔断，mock server 不应收到后续工具请求（至多 ds + user/me 各一次），实际请求数={n_hits}");
    assert_eq!(MIN_INTERVAL_SECS, 3);
    assert_eq!(DEFAULT_MAX_REQUESTS, 100);
    assert_eq!(HARD_MAX_REQUESTS, 500);
}

#[test]
fn mcp_subprocess_missing_token_makes_zero_network_requests() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hits2 = hits.clone();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop2 = stop.clone();
    let srv = std::thread::spawn(move || {
        listener.set_nonblocking(true).unwrap();
        while !stop2.load(std::sync::atomic::Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    use std::io::{Read, Write};
                    hits2.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    stream.set_nonblocking(false).unwrap();
                    let mut buf = [0u8; 4096];
                    let _ = stream.read(&mut buf);
                    let body = "{\"code\":-100,\"success\":false}";
                    let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
                    let _ = stream.write_all(resp.as_bytes());
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(20)),
                Err(_) => break,
            }
        }
    });

    let home = tmp_home("no-token");
    let cookies_json = json!({"cookies":[{"name":"a1","value":"test-a1-value"},{"name":"gid","value":"test-gid-value"}]}).to_string();
    std::fs::write(home.join("bin").join("cookies.json"), cookies_json).unwrap();
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_xhs-cli"))
        .arg("mcp")
        .env("XHS_HOME", &home)
        .env("XHS_EDITH_BASE_URL_OVERRIDE", format!("http://{addr}"))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn().unwrap();
    {
        use std::io::Write;
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(stdin, "{}", call_line(1, "read_note_basic", json!({"url_or_id":"68abc1234567890abcdef123456"}))).unwrap();
    }
    let out = child.wait_with_output().unwrap();
    std::thread::sleep(Duration::from_millis(100));
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = srv.join();
    assert_eq!(out.status.code(), Some(0), "stderr={}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8(out.stdout).unwrap();
    let rows: Vec<Value> = stdout.lines().map(|l| serde_json::from_str(l).expect("合法 JSON")).collect();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["result"]["isError"], true);
    let text = rows[0]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("xsec_token") || text.contains("链接"), "提示应说明补 token 或带链接: {text}");
    assert_eq!(hits.load(std::sync::atomic::Ordering::Relaxed), 0, "缺 token 本地预检失败必须 0 网络请求");
}

#[test]
fn mcp_selftest_flag_does_not_trigger_global_selftest() {
    let home = tmp_home("selftest");
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_xhs-cli"))
        .args(["mcp", "--selftest"])
        .env("XHS_HOME", &home)
        .output().unwrap();
    assert_eq!(out.status.code(), Some(2), "stdout={} stderr={}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.stdout.is_empty(), "mcp --selftest stdout 必须为空");
}

// ---------- Task 6: throttle_only / ensure_session / 本地预检不扣预算 / 首次 461 熔断 ----------

#[test]
fn throttle_only_does_not_consume_request_budget() {
    let mut g = McpGuard::new(2, Duration::from_millis(10));
    for i in 0..5 {
        g.throttle_only().unwrap_or_else(|e| panic!("第 {i} 次 throttle_only 应 Ok: {e}"));
    }
    // 单次间隔计算应受 min_interval 约束。
    let mut g1 = McpGuard::new(2, Duration::from_millis(100));
    assert_eq!(g1.throttle_only().unwrap(), Duration::ZERO);
    let w = g1.throttle_only().unwrap();
    assert!(w > Duration::from_millis(20) && w <= Duration::from_millis(100), "第二次 throttle_only 应等待剩余间隔: {w:?}");
    assert_eq!(g.remaining_requests(), 2, "throttle_only 不得消耗工具请求预算");
    assert!(g.before_request().is_ok(), "throttle_only 后第 1 次工具请求应可用");
    assert_eq!(g.remaining_requests(), 1);
    assert!(g.before_request().is_ok(), "throttle_only 后第 2 次工具请求应可用");
    assert_eq!(g.remaining_requests(), 0);
    let err = g.before_request().unwrap_err();
    assert!(err.contains("预算"), "第 3 次应报预算用尽: {err}");
}

type ReqLog = Arc<StdMutex<Vec<(String, std::time::Instant)>>>;

fn spawn_routed_mock(user_me_status: u16) -> (String, String, ReqLog, Arc<AtomicBool>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let log: ReqLog = Arc::new(StdMutex::new(Vec::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let l2 = log.clone();
    let s2 = stop.clone();
    std::thread::spawn(move || {
        while !s2.load(std::sync::atomic::Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    use std::io::{Read, Write};
                    stream.set_nonblocking(false).unwrap();
                    stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
                    let mut raw = Vec::new();
                    let mut buf = [0u8; 4096];
                    loop {
                        match stream.read(&mut buf) {
                            Ok(0) => break,
                            Ok(n) => {
                                raw.extend_from_slice(&buf[..n]);
                                if raw.windows(4).any(|w| w == b"\r\n\r\n") { break; }
                            }
                            Err(_) => break,
                        }
                    }
                    let text = String::from_utf8_lossy(&raw).to_string();
                    let path = text.lines().next().and_then(|l| l.split_whitespace().nth(1)).unwrap_or("").to_string();
                    l2.lock().unwrap().push((path.clone(), std::time::Instant::now()));
                    let (status, reason, body) = if path.contains("/api/sec/v1/ds") || path == "/" {
                        (200u16, "OK", "function getdss() { return '1783929625569'; };".to_string())
                    } else if path.contains("/api/sns/web/v2/user/me") {
                        if user_me_status == 200 {
                            (200, "OK", json!({"success":true,"data":{"user_id":"mock-user-1"}}).to_string())
                        } else {
                            (user_me_status, "Unauthorized", "{\"code\":300012,\"success\":false,\"msg\":\"risk\"}".to_string())
                        }
                    } else {
                        (200, "OK", json!({"success":true,"data":{"items":[]}}).to_string())
                    };
                    let resp = format!("HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                    let _ = stream.write_all(resp.as_bytes());
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(5)),
                Err(_) => break,
            }
        }
    });
    (format!("http://{addr}"), format!("http://{addr}/api/sec/v1/ds"), log, stop)
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn ensure_session_throttles_bootstrap_and_keeps_budget() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (base, ds_url, log, stop) = spawn_routed_mock(200);
    let home = tmp_home("bootstrap-throttle");
    let cookies_json = json!({"cookies":[{"name":"a1","value":"test-a1-value"},{"name":"gid","value":"test-gid-value"},{"name":"web_session","value":"test-ws-value"}]}).to_string();
    std::fs::write(home.join("bin").join("cookies.json"), cookies_json).unwrap();
    unsafe {
        std::env::set_var("XHS_EDITH_BASE_URL_OVERRIDE", &base);
        std::env::set_var("XHS_DS_BASE_URL_OVERRIDE", &ds_url);
    }
    let _env = EnvGuard;

    let guard = Arc::new(Mutex::new(McpGuard::new(10, Duration::from_millis(600))));
    let slot: Arc<Mutex<Option<Session>>> = Arc::new(Mutex::new(None));
    ensure_session(Some(home.to_str().unwrap()), &slot, &guard).await.expect("ensure_session 应成功");
    assert_eq!(guard.lock().await.remaining_requests(), 10, "bootstrap 预检不得消耗工具请求预算");

    // 首次 bootstrap 已推进 last_call_at：紧随的工具调用必须等待 min_interval。
    let wait = guard.lock().await.before_request().unwrap();
    assert!(wait >= Duration::from_millis(250), "首次 bootstrap 后应立即受 min_interval 约束，wait={wait:?}");
    tokio::time::sleep(wait).await;
    {
        let mut slot_guard = slot.lock().await;
        let s = slot_guard.as_mut().unwrap();
        xhs_cli::http::get_api_typed(s, "/api/sns/web/v2/user/me").await.expect("第二次 user/me 应成功");
    }

    let entries = log.lock().unwrap().clone();
    let user_me_times: Vec<std::time::Instant> = entries.iter().filter(|(p, _)| p.contains("/api/sns/web/v2/user/me")).map(|(_, t)| *t).collect();
    assert_eq!(user_me_times.len(), 2, "应收到两次 user/me 请求: {entries:?}");
    let gap = user_me_times[1].saturating_duration_since(user_me_times[0]);
    assert!(gap >= Duration::from_millis(300), "bootstrap 与后续工具请求间隔应 >= min_interval - 容差，实际 {gap:?}");
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = std::fs::remove_dir_all(&home);
}

// ---- Task 7：MCP keyword schema 50 上限与 read_note_basic xsec_source / 账号隔离缓存 ----

#[test]
fn mcp_keyword_schema_max_length_is_50() {
    let rows = run_lines_sync_for_tools_list();
    assert_eq!(rows.len(), 1);
    let tools = rows[0]["result"]["tools"].as_array().expect("tools 数组");
    assert_eq!(tools.len(), 2, "只暴露 2 个只读工具");
    let search = tools.iter().find(|t| t["name"] == "search_notes").expect("存在 search_notes");
    assert_eq!(search["inputSchema"]["properties"]["keyword"]["maxLength"], json!(50), "keyword.maxLength 必须为 50");
}

fn run_lines_sync_for_tools_list() -> Vec<Value> {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        run_lines(
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}\n",
            McpGuard::new(10, Duration::ZERO),
            Arc::new(StdMutex::new(Vec::new())),
            |_, _, _| Ok(json!({})),
        ).await
    })
}

/// 支持 feed 的本地 mock：捕获完整请求 body，/feed 返回最小合法 note_card。
fn spawn_feed_mock() -> (String, String, BodyLog, Arc<AtomicBool>, std::thread::JoinHandle<()>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let log: BodyLog = Arc::new(StdMutex::new(Vec::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let l2 = log.clone();
    let s2 = stop.clone();
    let handle = std::thread::spawn(move || {
        while !s2.load(std::sync::atomic::Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    use std::io::{Read, Write};
                    stream.set_nonblocking(false).unwrap();
                    stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
                    let mut raw = Vec::new();
                    let mut buf = [0u8; 4096];
                    loop {
                        match stream.read(&mut buf) {
                            Ok(0) => break,
                            Ok(n) => {
                                raw.extend_from_slice(&buf[..n]);
                                if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                                    let headers = String::from_utf8_lossy(&raw[..pos]).to_string();
                                    let cl = headers.lines()
                                        .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok()))
                                        .unwrap_or(0);
                                    if raw.len() >= pos + 4 + cl { break; }
                                }
                            }
                            Err(_) => break,
                        }
                    }
                    let text = String::from_utf8_lossy(&raw).to_string();
                    let path = text.lines().next().and_then(|l| l.split_whitespace().nth(1)).unwrap_or("").to_string();
                    let body_req = text.split_once("\r\n\r\n").map(|(_, b)| b.to_string()).unwrap_or_default();
                    l2.lock().unwrap().push((path.clone(), body_req));
                    let (reason, body) = if path.contains("/api/sec/v1/ds") {
                        ("OK", "function getdss() { return '1783929625569'; };".to_string())
                    } else if path.contains("/api/sns/web/v2/user/me") {
                        ("OK", json!({"success":true,"data":{"user_id":"mock-user-1"}}).to_string())
                    } else if path.contains("/api/sns/web/v1/feed") {
                        ("OK", json!({"success":true,"code":0,"data":{"items":[{"note_card":{"title":"Mock标题","desc":"Mock正文","interact_info":{}}}]}}).to_string())
                    } else {
                        ("OK", json!({"success":true,"data":{"items":[],"has_more":false}}).to_string())
                    };
                    let resp = format!("HTTP/1.1 200 {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                    let _ = stream.write_all(resp.as_bytes());
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(5)),
                Err(_) => break,
            }
        }
    });
    (format!("http://{addr}"), format!("http://{addr}/api/sec/v1/ds"), log, stop, handle)
}

fn run_read_note_subprocess(home: &std::path::Path, target: &Value) -> (Vec<Value>, Vec<(String, String)>) {
    let (base, ds_url, log, stop, srv) = spawn_feed_mock();
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_xhs-cli"))
        .args(["mcp"])
        .env("XHS_HOME", home)
        .env("XHS_EDITH_BASE_URL_OVERRIDE", &base)
        .env("XHS_DS_BASE_URL_OVERRIDE", &ds_url)
        .env("XHS_SEARCH_PAGE_GAP_MS", "0")
        .env("XHS_SEARCH_KEYWORD_GAP_MS", "0")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn().unwrap();
    {
        use std::io::Write;
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(stdin, "{}", call_line(1, "read_note_basic", target.clone())).unwrap();
    }
    let out = child.wait_with_output().unwrap();
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = srv.join();
    assert_eq!(out.status.code(), Some(0), "stderr={}", String::from_utf8_lossy(&out.stderr));
    let entries = log.lock().unwrap().clone();
    let rows: Vec<Value> = String::from_utf8(out.stdout).unwrap().lines()
        .map(|l| serde_json::from_str(l).expect("stdout 全为 JSON")).collect();
    (rows, entries)
}

#[test]
fn mcp_read_note_preserves_xsec_source_from_url() {
    let home = tmp_home("read-xsec-source");
    let cookies_json = json!({"cookies":[{"name":"a1","value":"test-a1-value"},{"name":"gid","value":"test-gid-value"},{"name":"web_session","value":"test-ws-value"}]}).to_string();
    std::fs::write(home.join("bin").join("cookies.json"), cookies_json).unwrap();
    let url = "https://www.xiaohongshu.com/explore/noteFeed1?xsec_token=TOK123&xsec_source=pc_feed";
    let (rows, log) = run_read_note_subprocess(&home, &json!({"url_or_id": url}));
    let _ = std::fs::remove_dir_all(&home);
    assert_eq!(rows.len(), 1, "应有 1 行 JSON-RPC 响应: {rows:?}");
    assert_eq!(rows[0]["result"]["isError"], false, "read_note_basic 应成功: {rows:?}");
    let feed_bodies: Vec<&str> = log.iter()
        .filter(|(p, _)| p.contains("/api/sns/web/v1/feed"))
        .map(|(_, b)| b.as_str())
        .collect();
    assert_eq!(feed_bodies.len(), 1, "应恰好 1 次 feed 请求，实际 log={log:?}");
    let body: Value = serde_json::from_str(feed_bodies[0]).expect("feed body 为 JSON");
    assert_eq!(body["xsec_token"], json!("TOK123"), "feed body: {body}");
    assert_eq!(body["xsec_source"], json!("pc_feed"), "URL 自带 xsec_source=pc_feed 不得被洗成 pc_search，feed body: {body}");
}

#[test]
fn mcp_read_note_scopes_cached_token_and_uses_its_source() {
    let home = tmp_home("read-cached-scope");
    let cookies_json = json!({"cookies":[{"name":"a1","value":"test-a1-value"},{"name":"gid","value":"test-gid-value"},{"name":"web_session","value":"test-ws-value"}]}).to_string();
    std::fs::write(home.join("bin").join("cookies.json"), cookies_json).unwrap();
    let cookies = xhs_cli::config::read_cookies(&home.join("bin").join("cookies.json")).unwrap();
    let tag = xhs_cli::token_index::account_tag_of_cookies(&cookies);
    xhs_cli::token_index::save_single_token_with_meta(&home, "noteX", "CACHED_TOK_1", "pc_feed", &tag).unwrap();

    // 1) 无 token 链接 + 同账号缓存 → 采用缓存 token 且 source=pc_feed
    let url = "https://www.xiaohongshu.com/explore/noteX";
    let (rows1, log1) = run_read_note_subprocess(&home, &json!({"url_or_id": url}));
    assert_eq!(rows1[0]["result"]["isError"], false, "同账号缓存应读取成功: {rows1:?}");
    let feed1: Vec<&str> = log1.iter().filter(|(p, _)| p.contains("/api/sns/web/v1/feed")).map(|(_, b)| b.as_str()).collect();
    assert_eq!(feed1.len(), 1, "log1={log1:?}");
    let body1: Value = serde_json::from_str(feed1[0]).unwrap();
    assert_eq!(body1["xsec_token"], json!("CACHED_TOK_1"), "应使用缓存 token: {body1}");
    assert_eq!(body1["xsec_source"], json!("pc_feed"), "应使用缓存 source: {body1}");

    // 2) account_tag 改成别的账号 → 不再使用该缓存 token（无 token 链接本地失败，0 次 feed）
    xhs_cli::token_index::save_single_token_with_meta(&home, "noteX", "OTHER_ACCT_TOK", "pc_feed", "deadbeef").unwrap();
    let (rows2, log2) = run_read_note_subprocess(&home, &json!({"url_or_id": url}));
    let _ = std::fs::remove_dir_all(&home);
    assert_eq!(rows2[0]["result"]["isError"], true, "不同账号缓存不得被采用: {rows2:?}");
    let feed_count2 = log2.iter().filter(|(p, _)| p.contains("/api/sns/web/v1/feed")).count();
    assert_eq!(feed_count2, 0, "不同账号缓存被拒绝时不应发起 feed 请求: {log2:?}");
}
// ---- Spec §70.4 / §70.5：MCP search_notes 关键词清洗与 50 字上限 0 网络预检 ----

type BodyLog = Arc<StdMutex<Vec<(String, String)>>>;

/// 完整读取 HTTP 头与 body 的本地 mock：ds 返回 getdss，user/me 返回登录成功，搜索返回空 items。
fn spawn_search_mock() -> (String, String, BodyLog, Arc<AtomicBool>, std::thread::JoinHandle<()>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let log: BodyLog = Arc::new(StdMutex::new(Vec::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let l2 = log.clone();
    let s2 = stop.clone();
    let handle = std::thread::spawn(move || {
        while !s2.load(std::sync::atomic::Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    use std::io::{Read, Write};
                    stream.set_nonblocking(false).unwrap();
                    stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
                    let mut raw = Vec::new();
                    let mut buf = [0u8; 4096];
                    loop {
                        match stream.read(&mut buf) {
                            Ok(0) => break,
                            Ok(n) => {
                                raw.extend_from_slice(&buf[..n]);
                                if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                                    let headers = String::from_utf8_lossy(&raw[..pos]).to_string();
                                    let cl = headers.lines()
                                        .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok()))
                                        .unwrap_or(0);
                                    if raw.len() >= pos + 4 + cl { break; }
                                }
                            }
                            Err(_) => break,
                        }
                    }
                    let text = String::from_utf8_lossy(&raw).to_string();
                    let path = text.lines().next().and_then(|l| l.split_whitespace().nth(1)).unwrap_or("").to_string();
                    let body_req = text.split_once("\r\n\r\n").map(|(_, b)| b.to_string()).unwrap_or_default();
                    l2.lock().unwrap().push((path.clone(), body_req));
                    let (reason, body) = if path.contains("/api/sec/v1/ds") {
                        ("OK", "function getdss() { return '1783929625569'; };".to_string())
                    } else if path.contains("/api/sns/web/v2/user/me") {
                        ("OK", json!({"success":true,"data":{"user_id":"mock-user-1"}}).to_string())
                    } else {
                        ("OK", json!({"success":true,"data":{"items":[],"has_more":false}}).to_string())
                    };
                    let resp = format!("HTTP/1.1 200 {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                    let _ = stream.write_all(resp.as_bytes());
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(5)),
                Err(_) => break,
            }
        }
    });
    (format!("http://{addr}"), format!("http://{addr}/api/sec/v1/ds"), log, stop, handle)
}

fn run_mcp_subprocess_calls(calls: &[Value]) -> (Vec<Value>, Vec<(String, String)>) {
    let (base, ds_url, log, stop, srv) = spawn_search_mock();
    let home = tmp_home("kw-clean");
    let cookies_json = json!({"cookies":[{"name":"a1","value":"test-a1-value"},{"name":"gid","value":"test-gid-value"},{"name":"web_session","value":"test-ws-value"}]}).to_string();
    std::fs::write(home.join("bin").join("cookies.json"), cookies_json).unwrap();
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_xhs-cli"))
        .args(["mcp"])
        .env("XHS_HOME", &home)
        .env("XHS_EDITH_BASE_URL_OVERRIDE", &base)
        .env("XHS_DS_BASE_URL_OVERRIDE", &ds_url)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn().unwrap();
    {
        use std::io::Write;
        let stdin = child.stdin.as_mut().unwrap();
        for (idx, args) in calls.iter().enumerate() {
            writeln!(stdin, "{}", call_line((idx + 1) as i64, "search_notes", args.clone())).unwrap();
        }
    }
    let out = child.wait_with_output().unwrap();
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = srv.join();
    assert_eq!(out.status.code(), Some(0), "stderr={}", String::from_utf8_lossy(&out.stderr));
    let entries = log.lock().unwrap().clone();
    let rows: Vec<Value> = String::from_utf8(out.stdout).unwrap().lines()
        .map(|l| serde_json::from_str(l).expect("stdout 全为 JSON")).collect();
    let _ = std::fs::remove_dir_all(&home);
    (rows, entries)
}

#[test]
fn mcp_search_keyword_pure_zero_width_rejected_0_network() {
    let (rows, log) = run_mcp_subprocess_calls(&[
        json!({"keyword": "\u{200b}"}),
        json!({"keyword": "\u{200b}\u{feff}"}),
    ]);
    assert_eq!(rows.len(), 2, "响应行数: {rows:?}");
    for r in &rows {
        assert_eq!(r["result"]["isError"], true, "纯零宽关键词必须本地报错: {r}");
        let text = r["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("关键词") || text.contains("清洗"), "错误说明应解释关键词清洗: {text}");
    }
    assert!(log.is_empty(), "纯零宽关键词必须 0 次 /ds、0 次 user/me、0 次搜索请求: {log:?}");
}

#[test]
fn mcp_search_keyword_zero_width_stripped_before_search() {
    let (rows, log) = run_mcp_subprocess_calls(&[json!({"keyword": "\u{200b}咖啡机\u{feff}"})]);
    assert_eq!(rows.len(), 1, "响应: {rows:?}");
    assert_eq!(rows[0]["result"]["isError"], false, "正常词夹零宽应清洗后成功搜索: {rows:?}");
    let search_bodies: Vec<&String> = log.iter()
        .filter(|(p, _)| p.contains("/search/notes"))
        .map(|(_, b)| b)
        .collect();
    assert_eq!(search_bodies.len(), 1, "应恰好 1 次搜索请求: {log:?}");
    let body_json: Value = serde_json::from_str(search_bodies[0]).expect("搜索请求体为 JSON");
    assert_eq!(body_json["keyword"], json!("咖啡机"), "发往 /search/notes 的 keyword 必须是清洗后的词");
}

#[test]
fn mcp_search_keyword_51_chars_and_url_rejected_0_network_and_budget_kept() {
    let kw51 = "长".repeat(51);
    // 先做一次非法调用序列（含 51 字、URL 误输），验证 0 网络与 isError:true。
    let (rows, log) = run_mcp_subprocess_calls(&[
        json!({"keyword": kw51}),
        json!({"keyword": "https://www.xiaohongshu.com/explore/abc?xsec_token=t"}),
    ]);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["result"]["isError"], true, "清洗后 51 字必须本地拒绝: {}", rows[0]);
    assert_eq!(rows[1]["result"]["isError"], true, "URL 误输必须本地拒绝: {}", rows[1]);
    let t0 = rows[0]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(t0.contains("50") || t0.contains("过长"), "51 字报错应提示超长: {t0}");
    let t1 = rows[1]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(t1.contains("fetch --note"), "URL 误输应含 fetch --note 指路: {t1}");
    assert!(log.is_empty(), "51 字与 URL 误输必须 0 网络: {log:?}");

}

#[tokio::test]
async fn mcp_search_invalid_keyword_does_not_consume_budget_in_memory() {
    let guard = Arc::new(Mutex::new(McpGuard::new(5, Duration::ZERO)));
    let before = guard.lock().await.remaining_requests();
    let calls = Arc::new(StdMutex::new(Vec::new()));
    let input = format!(
        "{}{}",
        call_line(1, "search_notes", json!({"keyword": "\u{200b}"})),
        call_line(2, "search_notes", json!({"keyword": "长".repeat(51)})),
    );
    let rows = run_lines_shared(
        &tmp_home("budget-kw"),
        &input,
        guard.clone(),
        calls.clone(),
        |_, _, _| Ok(json!([])),
    ).await;
    assert_eq!(rows.len(), 2);
    assert!(calls.lock().unwrap().is_empty(), "本地参数预检失败不得进入 backend");
    assert_eq!(guard.lock().await.remaining_requests(), before, "本地预检失败不得扣减 MCP 预算");
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn missing_token_local_failure_does_not_consume_budget_or_network() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (base, ds_url, log, stop) = spawn_routed_mock(200);
    let home = tmp_home("no-budget-token");
    let cookies_json = json!({"cookies":[{"name":"a1","value":"test-a1-value"},{"name":"gid","value":"test-gid-value"}]}).to_string();
    std::fs::write(home.join("bin").join("cookies.json"), cookies_json).unwrap();
    unsafe {
        std::env::set_var("XHS_EDITH_BASE_URL_OVERRIDE", &base);
        std::env::set_var("XHS_DS_BASE_URL_OVERRIDE", &ds_url);
    }
    let _env = EnvGuard;

    let calls = Arc::new(StdMutex::new(Vec::new()));
    let guard = Arc::new(Mutex::new(McpGuard::new(2, Duration::ZERO)));
    let input = call_line(1, "read_note_basic", json!({"url_or_id":"68abc1234567890abcdef123456"}));
    let rows = run_lines_shared(&home, &input, guard.clone(), calls.clone(), |_, _, _| panic!("本地预检失败不应进入 backend")).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["result"]["isError"], true);
    let text = rows[0]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("xsec_token") || text.contains("链接"), "提示应说明补 token 或带链接: {text}");
    assert!(calls.lock().unwrap().is_empty());
    assert_eq!(guard.lock().await.remaining_requests(), 2, "缺 token 本地预检失败不得扣预算");
    assert!(log.lock().unwrap().is_empty(), "本地预检失败不得发起任何网络请求");
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = std::fs::remove_dir_all(&home);
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn first_bootstrap_461_trips_circuit_and_blocks_followups_without_requests() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (base, ds_url, log, stop) = spawn_routed_mock(461);
    let home = tmp_home("bootstrap-461");
    let cookies_json = json!({"cookies":[{"name":"a1","value":"test-a1-value"},{"name":"gid","value":"test-gid-value"},{"name":"web_session","value":"test-ws-value"}]}).to_string();
    std::fs::write(home.join("bin").join("cookies.json"), cookies_json).unwrap();
    unsafe {
        std::env::set_var("XHS_EDITH_BASE_URL_OVERRIDE", &base);
        std::env::set_var("XHS_DS_BASE_URL_OVERRIDE", &ds_url);
    }
    let _env = EnvGuard;

    let calls = Arc::new(StdMutex::new(Vec::new()));
    let guard = Arc::new(Mutex::new(McpGuard::new(10, Duration::ZERO)));
    let slot: Arc<Mutex<Option<Session>>> = Arc::new(Mutex::new(None));
    let slot2 = slot.clone();
    let guard2 = guard.clone();
    let home_s = home.to_str().unwrap().to_string();
    let input = format!(
        "{}{}",
        call_line(1, "search_notes", json!({"keyword":"咖啡"})),
        call_line(2, "search_notes", json!({"keyword":"咖啡"})),
    );
    let rows = run_lines_fut_shared(&home, &input, guard.clone(), calls.clone(), move |_, _, _| {
        let slot = slot2.clone();
        let guard = guard2.clone();
        let home = home_s.clone();
        Box::pin(async move {
            ensure_session(Some(home.as_str()), &slot, &guard).await?;
            Ok(json!([]))
        })
    }).await;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["result"]["isError"], true);
    assert_eq!(rows[1]["result"]["isError"], true);
    let text1 = rows[1]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text1.contains("风控") || text1.contains("熔断"), "第二次应被熔断拒绝: {text1}");
    assert_eq!(calls.lock().unwrap().len(), 1, "熔断后不得再进 backend");
    assert!(guard.lock().await.is_circuit_open(), "首次 user/me 461 应触发熔断");
    let entries = log.lock().unwrap().clone();
    let user_me = entries.iter().filter(|(p, _)| p.contains("/api/sns/web/v2/user/me")).count();
    assert_eq!(user_me, 1, "熔断后不得再发 user/me: {entries:?}");
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = std::fs::remove_dir_all(&home);
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn bootstrap_succeeds_when_tool_budget_is_exhausted() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (base, ds_url, log, stop) = spawn_routed_mock(200);
    let home = tmp_home("bootstrap-max1");
    let cookies_json = json!({"cookies":[{"name":"a1","value":"test-a1-value"},{"name":"gid","value":"test-gid-value"},{"name":"web_session","value":"test-ws-value"}]}).to_string();
    std::fs::write(home.join("bin").join("cookies.json"), cookies_json).unwrap();
    unsafe {
        std::env::set_var("XHS_EDITH_BASE_URL_OVERRIDE", &base);
        std::env::set_var("XHS_DS_BASE_URL_OVERRIDE", &ds_url);
    }
    let _env = EnvGuard;

    // 直接调 ensure_session：工具预算已用满（1/1）时 bootstrap 仍必须成功且不再扣预算。
    let guard = Arc::new(Mutex::new(McpGuard::new(1, Duration::from_millis(200))));
    assert!(guard.lock().await.before_request().is_ok(), "唯一一次工具请求应记账成功");
    assert_eq!(guard.lock().await.remaining_requests(), 0);
    let slot: Arc<Mutex<Option<Session>>> = Arc::new(Mutex::new(None));
    let start = std::time::Instant::now();
    ensure_session(Some(home.to_str().unwrap()), &slot, &guard).await.expect("预算用满时 ensure_session 仍应成功 bootstrap");
    let elapsed = start.elapsed();
    assert!(elapsed >= Duration::from_millis(100), "预算用满时 bootstrap 仍应受 min_interval 限速，实际 {elapsed:?}");
    assert!(slot.lock().await.is_some(), "bootstrap 成功后 session 必须就位");
    assert_eq!(guard.lock().await.remaining_requests(), 0, "bootstrap 不得改变工具预算");
    let err = guard.lock().await.throttle_only().unwrap_err();
    assert!(err.contains("预算"), "预算用满后 throttle_only 必须仍报预算错误: {err}");
    let entries = log.lock().unwrap().clone();
    assert!(entries.iter().any(|(p, _)| p.contains("/api/sns/web/v2/user/me")), "bootstrap 应真实请求 user/me: {entries:?}");

    // 熔断仍然约束 bootstrap：即使预算用满也必须拒绝。
    let open_guard = Arc::new(Mutex::new(McpGuard::new(1, Duration::ZERO)));
    open_guard.lock().await.trip_circuit("test circuit");
    let slot2: Arc<Mutex<Option<Session>>> = Arc::new(Mutex::new(None));
    let err = ensure_session(Some(home.to_str().unwrap()), &slot2, &open_guard).await.unwrap_err();
    assert!(err.message.contains("熔断") || err.message.contains("风控"), "熔断应约束 bootstrap: {}", err.message);
    assert!(slot2.lock().await.is_none(), "熔断时不得建立 session");
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = std::fs::remove_dir_all(&home);
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn max_requests_one_via_run_mcp_io_bootstraps() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (base, ds_url, _log, stop) = spawn_routed_mock(200);
    let home = tmp_home("max1-e2e");
    let cookies_json = json!({"cookies":[{"name":"a1","value":"test-a1-value"},{"name":"gid","value":"test-gid-value"},{"name":"web_session","value":"test-ws-value"}]}).to_string();
    std::fs::write(home.join("bin").join("cookies.json"), cookies_json).unwrap();
    unsafe {
        std::env::set_var("XHS_EDITH_BASE_URL_OVERRIDE", &base);
        std::env::set_var("XHS_DS_BASE_URL_OVERRIDE", &ds_url);
    }
    let _env = EnvGuard;

    let calls = Arc::new(StdMutex::new(Vec::new()));
    let guard = Arc::new(Mutex::new(McpGuard::new(1, Duration::ZERO)));
    let slot: Arc<Mutex<Option<Session>>> = Arc::new(Mutex::new(None));
    let input = format!("{}{}", call_line(1, "search_notes", json!({"keyword":"咖啡"})), call_line(2, "search_notes", json!({"keyword":"咖啡"})));
    let slot2 = slot.clone();
    let guard2 = guard.clone();
    let home_s = home.to_str().unwrap().to_string();
    let rows = run_lines_fut_shared(&home, &input, guard.clone(), calls.clone(), move |_, _, _| {
        let slot = slot2.clone();
        let guard = guard2.clone();
        let home = home_s.clone();
        Box::pin(async move {
            ensure_session(Some(home.as_str()), &slot, &guard).await?;
            Ok(json!([]))
        })
    }).await;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["result"]["isError"], false, "max_requests=1 的唯一工具调用必须成功: {}", rows[0]);
    assert_eq!(calls.lock().unwrap().len(), 1, "唯一预算只允许一次工具调用");
    assert_eq!(guard.lock().await.remaining_requests(), 0);
    assert_eq!(rows[1]["result"]["isError"], true, "第二次工具调用应被预算拒绝");
    let text2 = rows[1]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text2.contains("预算"), "第二次应报预算用尽: {text2}");
    assert!(slot.lock().await.is_some(), "首次调用应完成 bootstrap");
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = std::fs::remove_dir_all(&home);
}
