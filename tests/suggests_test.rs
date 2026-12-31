//! Task 12：suggests 只读命令契约测试（100% 离线本地 mock）。

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;

use serde_json::Value;

struct MockServer {
    url: String,
    requests: Arc<Mutex<Vec<(String, String)>>>,
}

fn spawn_mock(status: &str, body: &str) -> MockServer {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let reqs = requests.clone();
    let status = status.to_string();
    let body = body.to_string();
    thread::spawn(move || {
        let started = std::time::Instant::now();
        loop {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream.set_nonblocking(false).ok();
                    stream.set_read_timeout(Some(std::time::Duration::from_secs(3))).ok();
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 8192];
                    loop {
                        match stream.read(&mut tmp) {
                            Ok(0) => break,
                            Ok(n) => {
                                buf.extend_from_slice(&tmp[..n]);
                                let s = String::from_utf8_lossy(&buf);
                                if let Some(pos) = s.find("\r\n\r\n") {
                                    let cl = s.lines()
                                        .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok()))
                                        .unwrap_or(0);
                                    if buf.len() >= pos + 4 + cl {
                                        break;
                                    }
                                }
                            }
                            Err(_) => break,
                        }
                    }
                    let text = String::from_utf8_lossy(&buf).into_owned();
                    let first = text.lines().next().unwrap_or("").to_string();
                    let mut parts = first.split_whitespace();
                    let method = parts.next().unwrap_or("").to_string();
                    let path = parts.next().unwrap_or("").to_string();
                    let is_ds = !path.starts_with("/api/sns/") && !path.starts_with("/web_api/");
                    let body = if is_ds { "function getdss() { return '1735689600000' };".to_string() } else { body.clone() };
                    if !is_ds {
                        reqs.lock().unwrap().push((method, path.clone()));
                    }
                    let head = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(body.as_bytes());
                    let _ = stream.flush();
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if started.elapsed() > std::time::Duration::from_secs(30) {
                        break;
                    }
                    thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });
    thread::sleep(std::time::Duration::from_millis(30));
    MockServer { url: format!("http://127.0.0.1:{port}"), requests }
}

struct TestHome(std::path::PathBuf);
impl TestHome {
    fn with_a1(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "xhs-suggests-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        std::fs::write(
            dir.join("bin").join("cookies.json"),
            r#"{"cookies":[{"name":"a1","value":"guest-a1-only"},{"name":"gid","value":"guest-gid-only"}]}"#,
        ).unwrap();
        Self(dir)
    }
    fn without_cookies(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "xhs-suggests-nock-{}-{}-{tag}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}
impl Drop for TestHome {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct CliOut {
    code: i32,
    stdout: String,
    stderr: String,
}

fn run_suggests(home: &std::path::Path, mock_url: &str, args: &[&str]) -> CliOut {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_xhs-cli"));
    cmd.arg("suggests").args(args)
        .env("XHS_HOME", home)
        .env("XHS_EDITH_BASE_URL_OVERRIDE", mock_url)
        .env("XHS_DS_BASE_URL_OVERRIDE", format!("{mock_url}/api/sec/v1/ds"));
    let out = cmd.output().expect("run xhs-cli suggests");
    CliOut {
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

#[test]
fn suggests_get_sug_recommend_parses_dedups_and_json_envelope() {
    let body = r#"{"code":0,"success":true,"data":{"sug_items":[{"text":"咖啡拉花入门"},{"text":"咖啡豆推荐"},{"text":"咖啡拉花入门"},{"text":""}]}}"#;
    let srv = spawn_mock("200 OK", body);
    let home = TestHome::with_a1("basic");
    let out = run_suggests(&home.0, &srv.url, &["咖啡", "--json"]);
    assert_eq!(out.code, 0, "suggests 成功退 0，stderr={}", out.stderr);
    let v: Value = serde_json::from_str(out.stdout.trim()).expect("stdout 应是单个 JSON 对象");
    assert_eq!(v["ok"], true, "v={v}");
    assert_eq!(v["keyword"], "咖啡");
    let items = v["items"].as_array().expect("items 数组");
    let texts: Vec<&str> = items.iter().map(|x| x.as_str().unwrap()).collect();
    assert_eq!(texts, vec!["咖啡拉花入门", "咖啡豆推荐"], "应去空去重: {texts:?}");

    let reqs = srv.requests.lock().unwrap();
    assert_eq!(reqs.len(), 1, "不强求登录态：user/me 请求数必须为 0，总请求恰好 1: {reqs:?}");
    assert_eq!(reqs[0].0, "GET", "suggests 必须是 GET");
    assert!(reqs[0].1.starts_with("/api/sns/web/v1/sug/recommend?"), "路径必须是 sug/recommend 而非 search/recommend: {}", reqs[0].1);
    assert!(reqs[0].1.contains("keyword=%E5%92%96%E5%95%A1"), "query 应含 urlencode 后的 keyword: {}", reqs[0].1);
}

#[test]
fn suggests_text_output_fallback_and_empty_exits_0() {
    let body = r#"{"code":0,"data":{"sugs":["手冲咖啡",{"name":"意式咖啡"},{"text":"冷萃咖啡"},"  "]}}"#;
    let srv = spawn_mock("200 OK", body);
    let home = TestHome::with_a1("fallback");
    let out = run_suggests(&home.0, &srv.url, &["咖啡"]);
    assert_eq!(out.code, 0);
    let lines: Vec<&str> = out.stdout.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    assert_eq!(lines, vec!["手冲咖啡", "意式咖啡", "冷萃咖啡"], "文本模式按行输出且去空去重: {lines:?}");

    let srv2 = spawn_mock("200 OK", r#"{"code":0,"data":{"sug_items":[]}}"#);
    let out2 = run_suggests(&home.0, &srv2.url, &["咖啡", "--json"]);
    assert_eq!(out2.code, 0, "空结果必须退 0 而非 4");
    let v: Value = serde_json::from_str(out2.stdout.trim()).unwrap();
    assert_eq!(v["ok"], true);
    assert_eq!(v["items"].as_array().unwrap().len(), 0);
}

#[test]
fn suggests_clean_keyword_and_precheck_zero_network() {
    let srv = spawn_mock("200 OK", r#"{"code":0,"data":{"sug_items":[{"text":"咖啡机"}]}}"#);
    let home = TestHome::with_a1("clean");
    let out = run_suggests(&home.0, &srv.url, &["咖啡\u{200B}"]);
    assert_eq!(out.code, 0, "stderr={}", out.stderr);
    assert!(out.stderr.contains("已清理") || out.stderr.contains("不可见"), "应有清洗 warning: {}", out.stderr);
    {
        let reqs = srv.requests.lock().unwrap();
        assert_eq!(reqs.len(), 1);
        assert!(reqs[0].1.contains("keyword=%E5%92%96%E5%95%A1") && !reqs[0].1.contains("%E2%80%8B"), "实际 query: {}", reqs[0].1);
    }

    let srv_long = spawn_mock("200 OK", r#"{"code":0,"data":{"sug_items":[]}}"#);
    let long_kw = "超".repeat(51);
    let out_long = run_suggests(&home.0, &srv_long.url, &[&long_kw]);
    assert_eq!(out_long.code, 2, "超长关键词退 2");
    assert_eq!(srv_long.requests.lock().unwrap().len(), 0, "超长关键词 0 网络");

    let srv_url = spawn_mock("200 OK", r#"{"code":0,"data":{"sug_items":[]}}"#);
    let out_url = run_suggests(&home.0, &srv_url.url, &["https://www.xiaohongshu.com/explore/abc"]);
    assert_eq!(out_url.code, 2, "URL 误输退 2");
    assert_eq!(srv_url.requests.lock().unwrap().len(), 0);

    let srv_ws = spawn_mock("200 OK", r#"{"code":0,"data":{"sug_items":[]}}"#);
    let out_ws = run_suggests(&home.0, &srv_ws.url, &["\u{200B}"]);
    assert_eq!(out_ws.code, 2);
    assert_eq!(srv_ws.requests.lock().unwrap().len(), 0);

    let srv_args = spawn_mock("200 OK", r#"{"code":0,"data":{"sug_items":[]}}"#);
    assert_eq!(run_suggests(&home.0, &srv_args.url, &[]).code, 2);
    assert_eq!(run_suggests(&home.0, &srv_args.url, &["a", "b"]).code, 2);
    assert_eq!(run_suggests(&home.0, &srv_args.url, &["a", "--bogus"]).code, 2);
    assert_eq!(srv_args.requests.lock().unwrap().len(), 0);
}

#[test]
fn suggests_session_and_error_exit_codes() {
    let srv0 = spawn_mock("200 OK", r#"{"code":0,"data":{"sug_items":[]}}"#);
    let home0 = TestHome::without_cookies("nocookie");
    let out0 = run_suggests(&home0.0, &srv0.url, &["咖啡"]);
    assert_eq!(out0.code, 1, "缺 cookies.json 退 1");
    assert_eq!(srv0.requests.lock().unwrap().len(), 0);

    let home = TestHome::with_a1("errs");
    let srv3 = spawn_mock("200 OK", r#"{"code":-100,"success":false,"msg":"登录过期"}"#);
    let out3 = run_suggests(&home.0, &srv3.url, &["咖啡", "--json"]);
    assert_eq!(out3.code, 3, "LoginExpired 退 3, stderr={}", out3.stderr);
    let v: Value = serde_json::from_str(out3.stdout.trim()).expect("--json 失败时 stdout 为单个 JSON");
    assert_eq!(v["ok"], false);

    let srv5 = spawn_mock("461 Precondition Required", r#"{"code":461,"msg":"risk"}"#);
    let out5 = run_suggests(&home.0, &srv5.url, &["咖啡"]);
    assert_eq!(out5.code, 5, "风控退 5, stderr={}", out5.stderr);

    let srv1 = spawn_mock("200 OK", r#"{"code":-1,"success":false,"msg":"普通业务错误"}"#);
    let out1 = run_suggests(&home.0, &srv1.url, &["咖啡"]);
    assert_eq!(out1.code, 1, "普通业务失败退 1, stderr={}", out1.stderr);
}
