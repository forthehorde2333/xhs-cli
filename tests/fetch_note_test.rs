//! Task 3: fetch --note 直读与 token 解析测试（子进程隔离 XHS_HOME + 本地 mock）。

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::time::Duration;

use xhs_cli::cli::resolve_note_target;
use xhs_cli::token_index::save_search_tokens;

fn tmp_home(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "xhs-fetch-note-test-{}-{tag}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    dir
}

struct MockServer {
    pub base_url: String,
    pub conns: Arc<AtomicUsize>,
    pub requests: Arc<Mutex<Vec<(String, String)>>>,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn spawn_routed_mock() -> MockServer {
    spawn_mock_with_feed("200 OK", "", "__DEFAULT_NOTE__")
}

fn spawn_mock_with_feed(
    feed_status: &str,
    feed_extra_headers: &str,
    feed_body: &str,
) -> MockServer {
    let feed_status = feed_status.to_string();
    let feed_extra_headers = feed_extra_headers.to_string();
    let feed_body = feed_body.to_string();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let conns = Arc::new(AtomicUsize::new(0));
    let requests = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let c2 = conns.clone();
    let r2 = requests.clone();
    let s2 = stop.clone();
    let handle = std::thread::spawn(move || {
        while !s2.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    c2.fetch_add(1, Ordering::SeqCst);
                    stream.set_nonblocking(false).unwrap();
                    stream
                        .set_read_timeout(Some(Duration::from_secs(5)))
                        .unwrap();
                    let mut raw: Vec<u8> = Vec::new();
                    let mut buf = [0u8; 4096];
                    loop {
                        match stream.read(&mut buf) {
                            Ok(0) => break,
                            Ok(n) => {
                                raw.extend_from_slice(&buf[..n]);
                                let s = String::from_utf8_lossy(&raw);
                                if let Some(pos) = s.find("\r\n\r\n") {
                                    let head = &s[..pos];
                                    let mut cl = 0usize;
                                    for line in head.lines() {
                                        let lower = line.to_ascii_lowercase();
                                        if let Some(v) = lower.strip_prefix("content-length:") {
                                            cl = v.trim().parse().unwrap_or(0);
                                        }
                                    }
                                    if raw.len() >= pos + 4 + cl {
                                        break;
                                    }
                                }
                            }
                            Err(_) => break,
                        }
                    }
                    let text = String::from_utf8_lossy(&raw).to_string();
                    let first_line = text.lines().next().unwrap_or("").to_string();
                    let method = first_line
                        .split_whitespace()
                        .next()
                        .unwrap_or("")
                        .to_string();
                    let path = first_line
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("")
                        .to_string();
                    let body_str = text.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
                    r2.lock()
                        .unwrap()
                        .push((method.clone(), format!("{path} BODY={body_str}")));
                    let body = if path.starts_with("/api/sec/v1/ds") {
                        serde_json::Value::String("<html><script>function getdss() { return '1700000000000'; }</script></html>".to_string())
                    } else if path.starts_with("/api/sns/web/v2/user/me") {
                        serde_json::json!({"success": true, "data": {"user_id": "mock-user-1"}})
                    } else if path.starts_with("/api/sns/web/v1/feed")
                        && feed_body == "__DEFAULT_NOTE__"
                    {
                        serde_json::json!({
                            "success": true,
                            "data": {"items": [{
                                "id": "68abc123",
                                "note_card": {
                                    "title": "Mock 标题",
                                    "desc": "Mock 正文内容",
                                    "type": "normal",
                                    "user": {"nickname": "测试作者"},
                                    "interact_info": {"liked_count": "10", "collected_count": "2", "comment_count": "3"},
                                    "image_list": []
                                }
                            }]}
                        })
                    } else if path.starts_with("/api/sns/web/v2/comment/page") {
                        serde_json::json!({
                            "success": true,
                            "data": {
                                "has_more": true,
                                "cursor": "next-page-cursor",
                                "comments": [{
                                    "id": "c1",
                                    "content": "一级评论甲",
                                    "like_count": 5,
                                    "ip_location": "上海",
                                    "user_info": {"nickname": "评论者甲"},
                                    "sub_comment_has_more": true,
                                    "sub_comment_cursor": "sub-cursor-1",
                                    "sub_comments": [{"id": "s1", "content": "已有子评论", "like_count": 1, "user_info": {"nickname": "子评论者"}}]
                                }]
                            }
                        })
                    } else if path.starts_with("/api/sns/web/v2/comment/sub/page") {
                        serde_json::json!({"success": true, "data": {"has_more": false, "comments": []}})
                    } else {
                        serde_json::json!({"success": true, "data": {}})
                    };
                    let is_custom_feed =
                        path.starts_with("/api/sns/web/v1/feed") && feed_body != "__DEFAULT_NOTE__";
                    let (status_line, extra_block, b) = if is_custom_feed {
                        let extra = if feed_extra_headers.is_empty() {
                            String::new()
                        } else {
                            format!("{}\r\n", feed_extra_headers)
                        };
                        (feed_status.as_str(), extra, feed_body.clone())
                    } else {
                        ("200 OK", String::new(), body.to_string())
                    };
                    let resp = format!(
                        "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n{extra_block}\r\n{}",
                        b.len(),
                        b
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.flush();
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });
    MockServer {
        base_url: format!("http://{addr}"),
        conns,
        requests,
        stop,
        handle: Some(handle),
    }
}

fn run_fetch(home: &Path, args: &[&str], override_url: Option<&str>) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_xhs-cli"));
    cmd.arg("fetch").args(args);
    cmd.env("XHS_HOME", home);
    cmd.env("USERPROFILE", home);
    cmd.env("HOME", home);
    cmd.env_remove("XHS_EDITH_BASE_URL_OVERRIDE");
    if let Some(u) = override_url {
        cmd.env("XHS_EDITH_BASE_URL_OVERRIDE", u);
        // 同步 DS 路由到本地 mock，避免 signed_request_params 回源真实 as.xiaohongshu.com（CI 超时）。
        cmd.env("XHS_DS_BASE_URL_OVERRIDE", format!("{u}/api/sec/v1/ds?appId=xhs-pc-web"));
    }
    cmd.output().expect("run xhs-cli fetch")
}

#[test]
fn resolve_url_with_token_uses_url_token() {
    let got = resolve_note_target(
        "https://www.xiaohongshu.com/explore/68abc123?xsec_token=ABxyz&xsec_source=pc_search",
        None,
        Some("cached"),
    );
    assert_eq!(got, Ok(("68abc123".into(), "ABxyz".into())));
}

#[test]
fn resolve_bare_id_prefers_explicit_then_cache() {
    let id = "68abc1234567890abcdef123456";
    assert_eq!(
        resolve_note_target(id, Some("explicit-tok"), Some("cached-tok")),
        Ok((id.to_string(), "explicit-tok".to_string()))
    );
    assert_eq!(
        resolve_note_target(id, None, Some("cached-tok")),
        Ok((id.to_string(), "cached-tok".to_string()))
    );
}

#[test]
fn resolve_bare_id_without_token_errors() {
    let err = resolve_note_target("68abc1234567890abcdef123456", None, None).unwrap_err();
    assert!(err.contains("xsec_token"), "错误消息需含 xsec_token: {err}");
    for bad in [
        "abc/../x",
        "abc?def=1",
        "abc def",
        "a\\b",
        "",
        "a.b",
        "abc:def",
        "中文字符abc",
        &"a".repeat(33),
    ] {
        assert!(
            resolve_note_target(bad, Some("tok"), Some("cached")).is_err(),
            "{bad:?} 应被拒绝"
        );
    }
}

#[test]
fn fetch_note_without_token_makes_zero_network_calls() {
    let home = tmp_home("no-token");
    let mock = spawn_routed_mock();
    let out = run_fetch(
        &home,
        &["--note", "68abc1234567890abcdef123456"],
        Some(&mock.base_url),
    );
    assert_eq!(
        out.status.code(),
        Some(1),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(
        mock.conns.load(Ordering::SeqCst),
        0,
        "无 token 时不得发起任何网络连接"
    );
    assert!(
        !String::from_utf8_lossy(&out.stderr).is_empty(),
        "应在 stderr 提示缺少 xsec_token"
    );
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn fetch_note_invalid_target_or_multi_token_exits_2_without_network() {
    let home = tmp_home("bad-args");
    write_valid_cookies(&home);
    let mock = spawn_routed_mock();
    let out = run_fetch(&home, &["--note", "abc/../x"], Some(&mock.base_url));
    assert_eq!(out.status.code(), Some(2), "含斜杠非法 note_id 应退出码 2");
    let out2 = run_fetch(
        &home,
        &["--note", "abc1", "--note", "abc2", "--token", "T"],
        Some(&mock.base_url),
    );
    assert_eq!(
        out2.status.code(),
        Some(2),
        "多个 --note 带 --token 应退出码 2"
    );
    let out3 = run_fetch(&home, &["--note"], Some(&mock.base_url));
    assert_eq!(out3.status.code(), Some(2), "--note 缺值应退出码 2");
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(mock.conns.load(Ordering::SeqCst), 0);
    let _ = std::fs::remove_dir_all(&home);
}

fn count_feed_posts(mock: &MockServer) -> usize {
    mock.requests
        .lock()
        .unwrap()
        .iter()
        .filter(|(m, p)| m == "POST" && p.starts_with("/api/sns/web/v1/feed"))
        .count()
}

#[test]
fn fetch_note_http_461_exits_5_with_verify_info_and_single_feed_request() {
    let home = tmp_home("risk-461");
    write_valid_cookies(&home);
    let mock = spawn_mock_with_feed(
        "461 Unauthorized",
        "verifytype: 60\r\nverifyuuid: test-uuid-123",
        "{\"success\":false,\"code\":300012,\"msg\":\"risk\"}",
    );
    let out_dir = home.join("out-461");
    let out = run_fetch(
        &home,
        &[
            "--note",
            "https://www.xiaohongshu.com/explore/68abc123?xsec_token=ABxyz",
            "--comments",
            "--out",
            out_dir.to_str().unwrap(),
        ],
        Some(&mock.base_url),
    );
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert_eq!(out.status.code(), Some(5), "stderr={stderr}");
    assert!(
        stderr.contains("60") || stderr.contains("test-uuid-123"),
        "stderr 应带 verify_type/verify_uuid: {stderr}"
    );
    assert!(
        !stderr.contains("mock-a1") && !stderr.contains("mock-ws"),
        "stderr 不得泄漏 cookie: {stderr}"
    );
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(count_feed_posts(&mock), 1, "风控后不得重发 feed");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn fetch_note_body_300012_exits_5() {
    let home = tmp_home("risk-300012");
    write_valid_cookies(&home);
    let mock = spawn_mock_with_feed(
        "200 OK",
        "",
        "{\"success\":false,\"code\":300012,\"msg\":\"risk\"}",
    );
    let out = run_fetch(
        &home,
        &[
            "--note",
            "https://www.xiaohongshu.com/explore/68abc123?xsec_token=ABxyz",
        ],
        Some(&mock.base_url),
    );
    assert_eq!(
        out.status.code(),
        Some(5),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(count_feed_posts(&mock), 1);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn fetch_note_body_minus_100_exits_3() {
    let home = tmp_home("login-100");
    write_valid_cookies(&home);
    let mock = spawn_mock_with_feed(
        "200 OK",
        "",
        "{\"success\":false,\"code\":-100,\"msg\":\"login\"}",
    );
    let out = run_fetch(
        &home,
        &[
            "--note",
            "https://www.xiaohongshu.com/explore/68abc123?xsec_token=ABxyz",
        ],
        Some(&mock.base_url),
    );
    assert_eq!(
        out.status.code(),
        Some(3),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(count_feed_posts(&mock), 1);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn fetch_note_multi_first_note_risk_stops_before_second_note() {
    let home = tmp_home("risk-multi");
    write_valid_cookies(&home);
    let mock = spawn_mock_with_feed("461 Precondition Required", "", "{\"success\":false}");
    let u1 = "https://www.xiaohongshu.com/explore/68abc123?xsec_token=T1";
    let u2 = "https://www.xiaohongshu.com/explore/68abc124?xsec_token=T2";
    let out = run_fetch(&home, &["--note", u1, "--note", u2], Some(&mock.base_url));
    assert_eq!(
        out.status.code(),
        Some(5),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(count_feed_posts(&mock), 1, "第 1 篇风控后第 2 篇绝不请求");
    let _ = std::fs::remove_dir_all(&home);
}

fn write_valid_cookies(home: &Path) {
    std::fs::write(
        home.join("bin").join("cookies.json"),
        r#"{"cookies":[{"name":"a1","value":"mock-a1"},{"name":"webBuild","value":"6.32.2"},{"name":"gid","value":"g1"},{"name":"web_session","value":"mock-ws"}]}"#,
    )
    .unwrap();
}

#[test]
fn fetch_note_with_url_token_fetches_detail_and_first_page_comments_only() {
    let home = tmp_home("e2e-comments");
    write_valid_cookies(&home);
    let mock = spawn_routed_mock();
    let out_dir = home.join("out-single");
    let url = "https://www.xiaohongshu.com/explore/68abc123?xsec_token=ABxyz&xsec_source=pc_search";
    let out = run_fetch(
        &home,
        &[
            "--note",
            url,
            "--comments",
            "--out",
            out_dir.to_str().unwrap(),
        ],
        Some(&mock.base_url),
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout={stdout} stderr={stderr}"
    );
    assert!(
        stdout.contains("Mock 标题"),
        "stdout 应含精简摘要: {stdout}"
    );
    assert!(
        out_dir.join("note.json").is_file(),
        "应写 note.json 到指定 --out"
    );
    assert!(
        out_dir.join("笔记.md").is_file(),
        "应写 笔记.md 到指定 --out"
    );
    let md = std::fs::read_to_string(out_dir.join("笔记.md")).unwrap();
    assert!(
        md.contains("Mock 标题") && md.contains("一级评论甲"),
        "md 应含标题和评论: {md}"
    );
    let reqs = mock.requests.lock().unwrap();
    let comment_reqs: Vec<_> = reqs
        .iter()
        .filter(|(_, p)| p.starts_with("/api/sns/web/v2/comment/page"))
        .collect();
    assert_eq!(comment_reqs.len(), 1, "评论只能请求第一页 1 次: {reqs:?}");
    assert!(
        comment_reqs[0].1.contains("cursor="),
        "cursor 应为空: {}",
        comment_reqs[0].1
    );
    assert!(!comment_reqs[0].1.contains("cursor=next"), "不得翻下一页");
    assert!(
        !reqs
            .iter()
            .any(|(_, p)| p.starts_with("/api/sns/web/v2/comment/sub/page")),
        "不得挖楼中楼: {reqs:?}"
    );
    // URL 直读成功后顺手更新 token 索引
    assert_eq!(
        xhs_cli::token_index::lookup_token(&home, "68abc123").as_deref(),
        Some("ABxyz")
    );
    drop(reqs);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn fetch_note_bare_id_uses_indexed_token() {
    let home = tmp_home("e2e-index");
    write_valid_cookies(&home);
    let row = xhs_cli::api::SearchRow {
        id: "68abc1234567890abcdef123456".into(),
        share: "IndexedTok999".into(),
        title: "t".into(),
        user: String::new(),
        r#type: "normal".into(),
        liked: 0,
        collected: 0,
        comments: 0,
        images: 0,
        ..Default::default()
    };
    save_search_tokens(&home, &[row]).unwrap();
    let mock = spawn_routed_mock();
    let out_dir = home.join("out-indexed");
    let out = run_fetch(
        &home,
        &[
            "--note",
            "68abc1234567890abcdef123456",
            "--out",
            out_dir.to_str().unwrap(),
        ],
        Some(&mock.base_url),
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout={stdout} stderr={stderr}"
    );
    let reqs = mock.requests.lock().unwrap();
    let feed_req = reqs
        .iter()
        .find(|(_, p)| p.starts_with("/api/sns/web/v1/feed"))
        .expect("应有 feed 请求");
    assert!(
        feed_req.1.contains("IndexedTok999"),
        "feed 请求应使用索引里的 xsec_token: {}",
        feed_req.1
    );
    let _ = std::fs::remove_dir_all(&home);
}
// ===================== Task 4 additions =====================

struct RouteMock {
    pub base_url: String,
    pub requests: Arc<Mutex<Vec<(String, String)>>>,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Drop for RouteMock {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn spawn_route_mock<F>(handler: F) -> RouteMock
where
    F: Fn(&str, &str, &str) -> (u16, String, Vec<(String, String)>) + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let requests = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let r2 = requests.clone();
    let s2 = stop.clone();
    let handler = Arc::new(handler);
    let handle = std::thread::spawn(move || {
        while !s2.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream.set_nonblocking(false).unwrap();
                    stream
                        .set_read_timeout(Some(Duration::from_secs(5)))
                        .unwrap();
                    let mut raw: Vec<u8> = Vec::new();
                    let mut buf = [0u8; 4096];
                    loop {
                        match stream.read(&mut buf) {
                            Ok(0) => break,
                            Ok(n) => {
                                raw.extend_from_slice(&buf[..n]);
                                let s = String::from_utf8_lossy(&raw);
                                if let Some(pos) = s.find("\r\n\r\n") {
                                    let head = &s[..pos];
                                    let mut cl = 0usize;
                                    for line in head.lines() {
                                        let lower = line.to_ascii_lowercase();
                                        if let Some(v) = lower.strip_prefix("content-length:") {
                                            cl = v.trim().parse().unwrap_or(0);
                                        }
                                    }
                                    if raw.len() >= pos + 4 + cl {
                                        break;
                                    }
                                }
                            }
                            Err(_) => break,
                        }
                    }
                    let text = String::from_utf8_lossy(&raw).to_string();
                    let first_line = text.lines().next().unwrap_or("").to_string();
                    let method = first_line
                        .split_whitespace()
                        .next()
                        .unwrap_or("")
                        .to_string();
                    let path = first_line
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("")
                        .to_string();
                    let body_str = text.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
                    r2.lock()
                        .unwrap()
                        .push((method.clone(), format!("{path} BODY={body_str}")));
                    let (status, body, extra) = if path.starts_with("/api/sec/v1/ds") {
                        (200, "<html><script>function getdss() { return '1700000000000'; }</script></html>".to_string(), Vec::new())
                    } else {
                        handler(&method, &path, &body_str)
                    };
                    let status_line = match status {
                        200 => "200 OK".to_string(),
                        461 => "461 Precondition Required".to_string(),
                        471 => "471 Precondition Required".to_string(),
                        other => format!("{other} Error"),
                    };
                    let mut extra_block = String::new();
                    for (k, v) in extra {
                        extra_block.push_str(&format!("{k}: {v}\r\n"));
                    }
                    let resp = format!(
                        "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n{extra_block}\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.flush();
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });
    RouteMock {
        base_url: format!("http://{addr}"),
        requests,
        stop,
        handle: Some(handle),
    }
}

fn user_me_body() -> String {
    r#"{"success":true,"data":{"user_id":"mock-user-1"}}"#.to_string()
}

fn feed_ok_json(note_id: &str, title: &str, images: &[String]) -> String {
    let image_list: Vec<serde_json::Value> = images
        .iter()
        .map(|u| serde_json::json!({"url_default": u}))
        .collect();
    serde_json::json!({
        "success": true,
        "data": {"items": [{
            "id": note_id,
            "note_card": {
                "title": title,
                "desc": "Mock 正文",
                "type": "normal",
                "user": {"nickname": "作者"},
                "interact_info": {"liked_count": "10", "collected_count": "2", "comment_count": "3"},
                "image_list": image_list
            }
        }]}
    })
    .to_string()
}

fn comment_empty_body() -> String {
    r#"{"success":true,"data":{"has_more":false,"comments":[]}}"#.to_string()
}

fn source_note_id(body: &str) -> String {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| {
            v.get("source_note_id")
                .and_then(|x| x.as_str())
                .map(|s| s.to_string())
        })
        .unwrap_or_default()
}

fn run_fetch_dir(home: &Path, dir: &Path, picks: &str, override_url: &str) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_xhs-cli"));
    cmd.arg("fetch").arg(dir).arg("--picks").arg(picks);
    cmd.env("XHS_HOME", home);
    cmd.env("USERPROFILE", home);
    cmd.env("HOME", home);
    cmd.env_remove("XHS_EDITH_BASE_URL_OVERRIDE");
    cmd.env("XHS_EDITH_BASE_URL_OVERRIDE", override_url);
    cmd.env("XHS_DS_BASE_URL_OVERRIDE", format!("{override_url}/api/sec/v1/ds?appId=xhs-pc-web"));
    cmd.output().expect("run xhs-cli fetch dir")
}

fn run_search(home: &Path, keyword: &str, count: &str, override_url: &str) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_xhs-cli"));
    cmd.arg("search").arg(keyword).arg(count);
    cmd.env("XHS_HOME", home);
    cmd.env("USERPROFILE", home);
    cmd.env("HOME", home);
    cmd.env_remove("XHS_EDITH_BASE_URL_OVERRIDE");
    cmd.env("XHS_EDITH_BASE_URL_OVERRIDE", override_url);
    cmd.env("XHS_DS_BASE_URL_OVERRIDE", format!("{override_url}/api/sec/v1/ds?appId=xhs-pc-web"));
    cmd.output().expect("run xhs-cli search")
}

fn search_row(id: &str, share: &str, title: &str) -> xhs_cli::api::SearchRow {
    xhs_cli::api::SearchRow {
        id: id.to_string(),
        share: share.to_string(),
        title: title.to_string(),
        user: "作者".to_string(),
        r#type: "normal".to_string(),
        liked: 0,
        collected: 0,
        comments: 0,
        images: 0,
        ..Default::default()
    }
}

// ==================== Wave 6 / Task 11 新增测试 ====================

use xhs_cli::cli::{FetchedNoteOutcome, write_note_artifacts};
use xhs_cli::error::{ApiError, ErrorKind};

fn w6_api_err(kind: ErrorKind, msg: &str) -> ApiError {
    ApiError { kind, code: None, message: msg.to_string(), verify_type: None, verify_uuid: None }
}

fn w6_note() -> xhs_cli::api::Note {
    xhs_cli::api::Note {
        title: "测试标题".into(), desc: "测试正文".into(), user: "作者甲".into(), ip: "浙江".into(),
        r#type: "normal".into(), liked: 12, collected: 3, comments: 5, images: vec![],
        tags: vec![], image_hd_urls: vec![],
    }
}

fn w6_comment() -> xhs_cli::api::Comment {
    xhs_cli::api::Comment {
        content: "评论内容".into(), likes: 2, ip: "上海".into(), user: "评论者".into(),
        sub: vec![xhs_cli::api::SubComment {
            content: "子评论".into(), likes: 0, user: "子评论者".into(), id: "s1".into(),
            user_id: "user-sub-123".into(), reply_to_id: String::new(), reply_to_user: String::new(), images: Vec::new(),
        }],
        id: "c1".into(), user_id: "user-root-456".into(), create_time_ms: 1700000000000, is_top: true,
        images: vec!["https://img.example/c.webp".to_string()],
    }
}

#[test]
fn fix2_redact_comment_preserves_images_urls() {
    let redacted = xhs_cli::cli::redact_comment(&w6_comment());
    assert_eq!(redacted.images, vec!["https://img.example/c.webp".to_string()]);
    assert_eq!(redacted.images, w6_comment().images);
}

#[test]
fn write_note_artifacts_writes_exact_five_keys_and_warnings_section() {
    let home = tmp_home("w6-artifacts");
    let dir = home.join("note");
    let note = w6_note();
    let comments = vec![w6_comment()];
    let big = vec![("/tmp/a.webp".to_string(), 2048u64)];
    let (p_json, p_md) = write_note_artifacts(&dir, "68abc123", &note, &comments, &big, &[]).expect("write ok");
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&p_json).unwrap()).unwrap();
    let keys: std::collections::BTreeSet<&str> = v.as_object().unwrap().keys().map(|s| s.as_str()).collect();
    let expect_keys: std::collections::BTreeSet<&str> = ["note", "comments", "note_id", "fetched_at_ms", "account_tag"].into_iter().collect();
    assert_eq!(keys, expect_keys, "note.json 顶层严格 5 键: {v}");
    assert_eq!(v["note_id"], "68abc123");
    assert!(v["fetched_at_ms"].as_u64().unwrap() > 0);
    assert!(v["account_tag"].is_string());
    let md = std::fs::read_to_string(&p_md).unwrap();
    assert_eq!(md, xhs_cli::output::note_to_markdown(&note, &comments, 1, &big), "warnings 为空时逐字一致");

    let warns = vec!["第 2 张图片未保存".to_string(), "评论请求被截断".to_string()];
    let (_, p_md2) = write_note_artifacts(&dir, "68abc123", &note, &comments, &big, &warns).expect("write2 ok");
    let md2 = std::fs::read_to_string(&p_md2).unwrap();
    assert!(md2.starts_with(&md), "前缀正文不变: {md2}");
    assert!(md2.contains("\n\n## 抓取警告\n- 第 2 张图片未保存\n- 评论请求被截断"), "warnings 段落格式: {md2}");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn fetched_note_outcome_fields_compile_and_fatal_error_type() {
    let outcome = FetchedNoteOutcome {
        note: w6_note(),
        comments: vec![w6_comment()],
        big: vec![],
        warnings: vec!["w".to_string()],
        fatal_error: Some(w6_api_err(ErrorKind::RiskBlocked, "风控")),
        note_id: "68abc123".to_string(),
    };
    assert_eq!(outcome.note_id, "68abc123");
    assert_eq!(xhs_cli::error::exit_code_of(outcome.fatal_error.as_ref().unwrap()), 5);
}

fn run_fetch_env(home: &Path, args: &[&str], mock_url: &str, extra_env: &[(&str, &str)]) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_xhs-cli"));
    cmd.arg("fetch");
    cmd.args(args);
    cmd.env("XHS_HOME", home);
    cmd.env("USERPROFILE", home);
    cmd.env("HOME", home);
    cmd.env_remove("XHS_EDITH_BASE_URL_OVERRIDE");
    cmd.env("XHS_EDITH_BASE_URL_OVERRIDE", mock_url);
    cmd.env("XHS_DS_BASE_URL_OVERRIDE", format!("{mock_url}/api/sec/v1/ds?appId=xhs-pc-web"));
    cmd.env("XHS_FETCH_NOTE_GAP_MS", "0");
    cmd.env("XHS_COMMENT_DELAY_MS", "0");
    cmd.env("XHS_PAGE_DELAY_MS", "0");
    for (k, v) in extra_env { cmd.env(k, v); }
    cmd.output().expect("run fetch")
}

struct RawMock {
    base_url: String,
    requests: Arc<Mutex<Vec<(String, String)>>>,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}
impl Drop for RawMock {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() { let _ = h.join(); }
    }
}
fn spawn_raw_mock<F>(handler: F) -> RawMock
where F: Fn(&str, &str, &str) -> (u16, Vec<(String, String)>, String) + Send + Sync + 'static {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let r2 = requests.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let s2 = stop.clone();
    let handle = std::thread::spawn(move || {
        while !s2.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream.set_nonblocking(false).unwrap();
                    stream.set_read_timeout(Some(Duration::from_secs(3))).ok();
                    let mut raw = Vec::new();
                    let mut buf = [0u8; 8192];
                    loop {
                        match stream.read(&mut buf) {
                            Ok(0) => break,
                            Ok(n) => {
                                raw.extend_from_slice(&buf[..n]);
                                let s = String::from_utf8_lossy(&raw);
                                if let Some(pos) = s.find("\r\n\r\n") {
                                    let cl = s.lines().find_map(|l| {
                                        let (k, v) = l.split_once(':')?;
                                        if k.eq_ignore_ascii_case("content-length") { v.trim().parse::<usize>().ok() } else { None }
                                    }).unwrap_or(0);
                                    if raw.len() >= pos + 4 + cl { break; }
                                }
                            }
                            Err(_) => break,
                        }
                    }
                    let text = String::from_utf8_lossy(&raw).to_string();
                    let first = text.lines().next().unwrap_or("").to_string();
                    let parts: Vec<&str> = first.split_whitespace().collect();
                    let method = parts.first().copied().unwrap_or("").to_string();
                    let path = parts.get(1).copied().unwrap_or("").to_string();
                    let body = text.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
                    r2.lock().unwrap().push((method.clone(), path.clone()));
                    let (status, headers, body) = if path.starts_with("/api/sec/v1/ds") { (200, Vec::new(), "function getdss(){return '1700000000000';}".to_string()) } else { handler(&method, &path, &body) };
                    let reason = match status { 200 => "OK", 302 => "Found", 461 => "Precondition Required", _ => "Error" };
                    let mut resp = format!("HTTP/1.1 {status} {reason}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n", body.len());
                    for (k, v) in headers { resp.push_str(&format!("{k}: {v}\r\n")); }
                    resp.push_str(&format!("\r\n{body}"));
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.flush();
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(5)),
                Err(_) => break,
            }
        }
    });
    RawMock { base_url: format!("http://{addr}"), requests, stop, handle: Some(handle) }
}

fn w6_feed_body(id: &str) -> String {
    feed_ok_json(id, &format!("{id} 的标题"), &[])
}

#[test]
fn fetch_note_comment_461_saves_artifacts_then_exits_5() {
    let home = tmp_home("w6-comment-461");
    write_valid_cookies(&home);
    let out_dir = home.join("out");
    let mock = spawn_raw_mock(|_m, path, _b| {
        if path.starts_with("/api/sns/web/v2/user/me") {
            (200, vec![], user_me_body())
        } else if path.starts_with("/api/sns/web/v1/feed") {
            (200, vec![], w6_feed_body("68abc123"))
        } else if path.starts_with("/api/sns/web/v2/comment/page") {
            (461, vec![("verifytype".into(), "60".into())], "{\"success\":false,\"code\":300012}".into())
        } else {
            (200, vec![], "{\"success\":true,\"data\":{}}".into())
        }
    });
    let out = run_fetch_env(&home, &["--note", "https://www.xiaohongshu.com/explore/68abc123?xsec_token=ABxyz", "--all-comments", "--out", out_dir.to_str().unwrap()], &mock.base_url, &[]);
    assert_eq!(out.status.code(), Some(5), "stderr={}", String::from_utf8_lossy(&out.stderr));
    let nj = out_dir.join("note.json");
    let md = out_dir.join("笔记.md");
    assert!(nj.is_file(), "评论 461 也必须先落盘 note.json");
    assert!(md.is_file(), "评论 461 也必须先落盘 笔记.md");
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(nj).unwrap()).unwrap();
    assert_eq!(v["note"]["title"], "68abc123 的标题");
    let md_text = std::fs::read_to_string(md).unwrap();
    assert!(md_text.contains("68abc123 的标题"), "笔记.md 含正文标题: {md_text}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("已保存") || String::from_utf8_lossy(&out.stderr).contains("保存"));
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn fetch_note_json_single_success_and_risk_stdout_contract() {
    let home = tmp_home("w6-json-single");
    write_valid_cookies(&home);
    let out_dir = home.join("out-ok");
    let mock = spawn_raw_mock(|_m, path, _b| {
        if path.starts_with("/api/sns/web/v2/user/me") { (200, vec![], user_me_body()) }
        else if path.starts_with("/api/sns/web/v1/feed") { (200, vec![], w6_feed_body("68abc123")) }
        else if path.starts_with("/api/sns/web/v2/comment/page") { (200, vec![], comment_empty_body()) }
        else { (200, vec![], "{\"success\":true,\"data\":{}}".into()) }
    });
    let out = run_fetch_env(&home, &["--note", "https://www.xiaohongshu.com/explore/68abc123?xsec_token=ABxyz", "--comments", "--json", "--out", out_dir.to_str().unwrap()], &mock.base_url, &[]);
    assert_eq!(out.status.code(), Some(0), "stderr={}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let v: serde_json::Value = serde_json::from_str(stdout.trim()).expect("stdout 只输出单个 JSON 对象: {stdout}");
    assert_eq!(v["ok"], true);
    assert_eq!(v["note_id"], "68abc123");
    assert_eq!(v["note"]["title"], "68abc123 的标题");
    assert!(v["saved_dir"].as_str().unwrap().contains("out-ok"));
    assert!(v["note_json"].as_str().unwrap().ends_with("note.json"));
    assert!(v.get("obsidian_md").is_none(), "未传 --obsidian 时不得出现 obsidian_md");
    assert!(v.get("exit_code").is_none());

    // 单目标正文已拿、评论阶段风控：先落盘再退 5，stdout JSON 含 partial:true 与 saved_dir。
    let out_dir2 = home.join("out-risk");
    let mock2 = spawn_raw_mock(|_m, path, _b| {
        if path.starts_with("/api/sns/web/v2/user/me") { (200, vec![], user_me_body()) }
        else if path.starts_with("/api/sns/web/v1/feed") { (200, vec![], w6_feed_body("68abc123")) }
        else if path.starts_with("/api/sns/web/v2/comment/page") { (200, vec![], "{\"success\":false,\"code\":300011}".into()) }
        else { (200, vec![], "{\"success\":true,\"data\":{}}".into()) }
    });
    let out2 = run_fetch_env(&home, &["--note", "https://www.xiaohongshu.com/explore/68abc123?xsec_token=ABxyz", "--all-comments", "--json", "--redact", "--out", out_dir2.to_str().unwrap()], &mock2.base_url, &[]);
    assert_eq!(out2.status.code(), Some(5), "stderr={}", String::from_utf8_lossy(&out2.stderr));
    let stdout2 = String::from_utf8_lossy(&out2.stdout);
    let v2: serde_json::Value = serde_json::from_str(stdout2.trim()).expect("风控时 stdout 也是单个 JSON: {stdout2}");
    assert_eq!(v2["ok"], false);
    assert_eq!(v2["partial"], true);
    assert_eq!(v2["exit_code"], 5);
    assert_eq!(v2["note_id"], "68abc123");
    assert!(v2["saved_dir"].as_str().unwrap().contains("out-risk"));
    assert!(v2["warnings"].is_array());
    assert!(out_dir2.join("note.json").is_file());
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn fetch_note_json_detail_risk_without_partial_has_empty_saved_dir() {
    let home = tmp_home("w6-json-bodyrisk");
    write_valid_cookies(&home);
    let out_dir = home.join("out-bodyrisk");
    let mock = spawn_raw_mock(|_m, path, _b| {
        if path.starts_with("/api/sns/web/v2/user/me") { (200, vec![], user_me_body()) }
        else if path.starts_with("/api/sns/web/v1/feed") { (461, vec![], "{\"success\":false,\"code\":300012}".into()) }
        else { (200, vec![], "{\"success\":true,\"data\":{}}".into()) }
    });
    let out = run_fetch_env(&home, &["--note", "https://www.xiaohongshu.com/explore/68abc123?xsec_token=ABxyz", "--json", "--out", out_dir.to_str().unwrap()], &mock.base_url, &[]);
    assert_eq!(out.status.code(), Some(5));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let v: serde_json::Value = serde_json::from_str(stdout.trim()).expect("stdout JSON: {stdout}");
    assert_eq!(v["ok"], false);
    assert_eq!(v["partial"], false);
    assert_eq!(v["saved_dir"], "");
    assert_eq!(v["exit_code"], 5);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn fetch_all_comments_respects_budget_and_replies_max_roots() {
    let home = tmp_home("w6-budget");
    write_valid_cookies(&home);
    let counter = Arc::new(AtomicUsize::new(0));
    let counter2 = counter.clone();
    let mock = spawn_raw_mock(move |_m, path, _b| {
        if path.starts_with("/api/sns/web/v2/user/me") { return (200, vec![], user_me_body()); }
        if path.starts_with("/api/sns/web/v1/feed") { return (200, vec![], w6_feed_body("68abc123")); }
        if path.starts_with("/api/sns/web/v2/comment/sub/page") {
            let body = serde_json::json!({"success": true, "data": {"has_more": false, "comments": [{"id": "s1", "content": "子", "user_info": {"nickname": "u", "user_id": "u-sub"}}]}}).to_string();
            return (200, vec![], body);
        }
        if path.starts_with("/api/sns/web/v2/comment/page") {
            let n = counter2.fetch_add(1, Ordering::SeqCst) + 1;
            let rows: Vec<_> = (0..5).map(|i| {
                let k = (n - 1) * 5 + i;
                serde_json::json!({"id": format!("r{k}"), "content": format!("根{k}"), "like_count": 10 - i, "sub_comment_has_more": true, "sub_comment_cursor": "", "user_info": {"nickname": "a", "user_id": format!("user-{k}")}})
            }).collect();
            let body = serde_json::json!({"success": true, "data": {"has_more": true, "cursor": format!("cursor-{n}"), "comments": rows}}).to_string();
            return (200, vec![], body);
        }
        (200, vec![], "{\"success\":true,\"data\":{}}".into())
    });
    // --all-comments：max_total_requests=40 或 max_pages=20 封顶，不请求 sub/page。
    let dir1 = home.join("all-c");
    let out = run_fetch_env(&home, &["--note", "https://www.xiaohongshu.com/explore/68abc123?xsec_token=T", "--all-comments", "--json", "--out", dir1.to_str().unwrap()], &mock.base_url, &[]);
    assert_eq!(out.status.code(), Some(0), "stderr={}", String::from_utf8_lossy(&out.stderr));
    {
        let reqs = mock.requests.lock().unwrap();
        let pages = reqs.iter().filter(|(_, p)| p.starts_with("/api/sns/web/v2/comment/page")).count();
        let subs = reqs.iter().filter(|(_, p)| p.starts_with("/api/sns/web/v2/comment/sub/page")).count();
        assert!(pages <= 20, "--all-comments 一级评论页数 <= 20，实际 {pages}");
        assert_eq!(subs, 0, "--all-comments 绝不请求 sub/page");
    }
    mock.requests.lock().unwrap().clear();
    // --replies 默认只展开前 3 条根评论（每根 <=3 页子评论）
    let dir2 = home.join("replies");
    let out2 = run_fetch_env(&home, &["--note", "https://www.xiaohongshu.com/explore/68abc123?xsec_token=T", "--replies", "--out", dir2.to_str().unwrap()], &mock.base_url, &[]);
    assert_eq!(out2.status.code(), Some(0), "stderr={}", String::from_utf8_lossy(&out2.stderr));
    {
        let reqs = mock.requests.lock().unwrap();
        let subs = reqs.iter().filter(|(_, p)| p.starts_with("/api/sns/web/v2/comment/sub/page")).count();
        assert!(subs > 0 && subs <= 9, "--replies 默认前 3 根 × 最多 3 页 = <=9 个子评论请求，实际 {subs}; reqs={reqs:?}; stderr={}; out={}", String::from_utf8_lossy(&out2.stderr), String::from_utf8_lossy(&out2.stdout));
    }
    {
        let reqs = mock.requests.lock().unwrap();
        let pages = reqs.iter().filter(|(_, p)| p.starts_with("/api/sns/web/v2/comment/page")).count();
        assert_eq!(pages, 20, "--all-comments 首页后 has_more 恒 true 应拉满 20 页上限，实际 {pages}");
    }
    let v_out1: serde_json::Value = serde_json::from_str(String::from_utf8_lossy(&out.stdout).trim()).expect("--all-comments --json stdout 为合法 JSON");
    assert_eq!(v_out1["truncated_by_budget"], true, "预算截断时 --json stdout 顶层布尔键为 true: {v_out1}");
    let md1 = std::fs::read_to_string(dir1.join("笔记.md")).unwrap();
    assert!(md1.contains("truncated_by_budget: true"), "--all-comments 达预算须标注 truncated_by_budget: true: {md1}");
    mock.requests.lock().unwrap().clear();
    let dir3 = home.join("only-max-roots");
    let out3 = run_fetch_env(&home, &["--note", "https://www.xiaohongshu.com/explore/68abc123?xsec_token=T", "--max-roots", "2", "--out", dir3.to_str().unwrap()], &mock.base_url, &[]);
    assert_eq!(out3.status.code(), Some(0));
    {
        let reqs = mock.requests.lock().unwrap();
        let c_pages = reqs.iter().filter(|(_, p)| p.starts_with("/api/sns/web/v2/comment/page")).count();
        assert_eq!(c_pages, 0, "单独 --max-roots 不得隐含拉评论，实际 {c_pages}");
    }
    mock.requests.lock().unwrap().clear();
    let dir4 = home.join("mr1");
    let out4 = run_fetch_env(&home, &["--note", "https://www.xiaohongshu.com/explore/68abc123?xsec_token=T", "--replies", "--max-roots", "1", "--out", dir4.to_str().unwrap()], &mock.base_url, &[]);
    assert_eq!(out4.status.code(), Some(0));
    {
        let reqs = mock.requests.lock().unwrap();
        let subs = reqs.iter().filter(|(_, p)| p.starts_with("/api/sns/web/v2/comment/sub/page")).count();
        assert_eq!(subs, 1, "--replies --max-roots 1 且子页 has_more=false 时只发 1 个子评论请求，实际 {subs}");
    }
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn fetch_max_roots_invalid_or_out_of_range_exits_2_zero_network() {
    let home = tmp_home("w6-max-roots-precheck");
    write_valid_cookies(&home);
    let mock = spawn_routed_mock();
    for bad in ["0", "21", "3abc", "-1", "+3", " 3", "abc", ""] {
        let out = run_fetch_env(&home, &["--note", "https://www.xiaohongshu.com/explore/68abc123?xsec_token=T", "--replies", "--max-roots", bad], &mock.base_url, &[]);
        assert_eq!(out.status.code(), Some(2), "--max-roots {bad:?} 应退 2: stderr={}", String::from_utf8_lossy(&out.stderr));
    }
    // fetch 下单独传 --max-roots 不隐含 --replies（合法时正常执行且 mode 由其它 flag 决定）
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(mock.conns.load(Ordering::SeqCst), 0, "非法 --max-roots 必须 0 连接");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn fetch_dir_full_comments_over_10_picks_exits_2_zero_network() {
    let home = tmp_home("w6-dir-full10");
    write_valid_cookies(&home);
    let dir = home.join("feeds");
    std::fs::create_dir_all(&dir).unwrap();
    let rows: Vec<_> = (1..=11).map(|i| search_row(&format!("note{i}"), "tok", "t")).collect();
    std::fs::write(dir.join("feeds.json"), serde_json::to_string(&rows).unwrap()).unwrap();
    let mock = spawn_routed_mock();
    let picks = "1,2,3,4,5,6,7,8,9,10,11";
    let out = run_fetch_env(&home, &[dir.to_str().unwrap(), "--picks", picks, "--full-comments"], &mock.base_url, &[]);
    assert_eq!(out.status.code(), Some(2), "--full-comments 11 篇应退 2");
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(mock.conns.load(Ordering::SeqCst), 0);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn fetch_dir_default_first_page_only_and_dir_json() {
    let home = tmp_home("w6-dir-default");
    write_valid_cookies(&home);
    let dir = home.join("feeds");
    std::fs::create_dir_all(&dir).unwrap();
    let rows = vec![search_row("noteA", "tokA", "甲"), search_row("noteB", "tokB", "乙")];
    std::fs::write(dir.join("feeds.json"), serde_json::to_string(&rows).unwrap()).unwrap();
    let mock = spawn_raw_mock(|_m, path, body| {
        if path.starts_with("/api/sns/web/v2/user/me") { return (200, vec![], user_me_body()); }
        if path.starts_with("/api/sns/web/v1/feed") {
            let id = source_note_id(body);
            return (200, vec![], w6_feed_body(&id));
        }
        if path.starts_with("/api/sns/web/v2/comment/page") {
            return (200, vec![], "{\"success\":true,\"data\":{\"has_more\":true,\"cursor\":\"next\",\"comments\":[{\"id\":\"c1\",\"content\":\"c\",\"user_info\":{\"nickname\":\"u\",\"user_id\":\"u1\"},\"sub_comment_has_more\":true,\"sub_comment_cursor\":\"s1\"}]}}".into());
        }
        if path.starts_with("/api/sns/web/v2/comment/sub/page") {
            return (200, vec![], "{\"success\":true,\"data\":{\"has_more\":true,\"comments\":[]}}".into());
        }
        (200, vec![], "{\"success\":true,\"data\":{}}".into())
    });
    let out = run_fetch_env(&home, &[dir.to_str().unwrap(), "--picks", "1,2", "--json"], &mock.base_url, &[]);
    assert_eq!(out.status.code(), Some(0), "stderr={}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let v: serde_json::Value = serde_json::from_str(stdout.trim()).expect("目录 --json stdout 应为 JSON: {stdout}");
    assert_eq!(v["ok"], true);
    assert_eq!(v["count"], 2);
    assert_eq!(v["total"], 2);
    assert_eq!(v["partial"], false);
    assert_eq!(v["items"].as_array().unwrap().len(), 2);
    {
        let reqs = mock.requests.lock().unwrap();
        let pages = reqs.iter().filter(|(_, p)| p.starts_with("/api/sns/web/v2/comment/page")).count();
        let subs = reqs.iter().filter(|(_, p)| p.starts_with("/api/sns/web/v2/comment/sub/page")).count();
        assert_eq!(pages, 2, "目录默认每篇恰 1 个评论请求，共 2 次，实际 {pages}");
        assert_eq!(subs, 0, "目录默认 0 个 sub/page 请求，实际 {subs}");
    }
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn fetch_html_fallback_parses_initial_state_and_redirect_login_risk() {
    let home = tmp_home("w6-html");
    write_valid_cookies(&home);
    let initial = r#"<html><script>window.__INITIAL_STATE__ = {"note":{"noteDetailMap":{"68abc123":{"note":{"noteId":"68abc123","title":"HTML标题","desc":"HTML正文描述","type":"normal","user":{"nickname":"HTML作者"},"interactInfo":{"likedCount":"7","collectedCount":"2","commentCount":"0"},"imageList":[]}}}}};</script></html>"#;
    let mock = spawn_raw_mock(|_m, path, _b| {
        if path.starts_with("/api/sns/web/v2/user/me") { return (200, vec![], user_me_body()); }
        if path.starts_with("/api/sns/web/v1/feed") { return (200, vec![], "{\"success\":false,\"code\":300031,\"msg\":\"当前笔记暂时无法浏览\"}".into()); }
        if path.starts_with("/explore/loginnote123") { return (302, vec![("Location".to_string(), "/login?redirect=x".to_string())], String::new()); }
        if path.starts_with("/explore/risknote123") { return (302, vec![("Location".to_string(), "https://edith.xiaohongshu.com/captcha?verifyuuid=1".to_string())], String::new()); }
        if path.starts_with("/explore/badhtml123") { return (200, vec![], "<html><head><title>页面不存在</title></head><body>no state</body></html>".into()); }
        if path.starts_with("/explore/riskbody123") { return (200, vec![], "<html><head><title>安全验证</title></head><body>请完成验证</body></html>".into()); }
        if path.starts_with("/explore/") { return (200, vec![], initial.to_string()) }
        (200, vec![], "{\"success\":true,\"data\":{}}".into())
    });
    // 不带 --html 且 URL 无 token 仍退 1 且 0 新请求（无 token 预检先拦）。
    let no_html = run_fetch_env(&home, &["--note", "68abc123", "--out", home.join("nh").to_str().unwrap()], &mock.base_url, &[]);
    assert_eq!(no_html.status.code(), Some(1));
    // 带 --html 解析 __INITIAL_STATE__ 出 Note。
    let ok_dir = home.join("html-ok");
    let ok = run_fetch_env(&home, &["--note", "68abc123", "--html", "--out", ok_dir.to_str().unwrap()], &mock.base_url, &[]);
    assert_eq!(ok.status.code(), Some(0), "stderr={}", String::from_utf8_lossy(&ok.stderr));
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(ok_dir.join("note.json")).unwrap()).unwrap();
    assert_eq!(v["note"]["title"], "HTML标题");
    assert_eq!(v["note"]["desc"], "HTML正文描述");
    // 302 跳 /login -> 退 3。
    let login = run_fetch_env(&home, &["--note", "https://www.xiaohongshu.com/explore/loginnote123?xsec_token=T", "--html", "--out", home.join("hl").to_str().unwrap()], &mock.base_url, &[]);
    assert_eq!(login.status.code(), Some(3), "stderr={}", String::from_utf8_lossy(&login.stderr));
    // 302 跳 captcha -> 退 5。
    let risk = run_fetch_env(&home, &["--note", "https://www.xiaohongshu.com/explore/risknote123?xsec_token=T", "--html", "--out", home.join("hr").to_str().unwrap()], &mock.base_url, &[]);
    assert_eq!(risk.status.code(), Some(5), "stderr={}", String::from_utf8_lossy(&risk.stderr));
    // 其它解析失败 -> 退 1。
    let bad = run_fetch_env(&home, &["--note", "https://www.xiaohongshu.com/explore/badhtml123?xsec_token=T", "--html", "--out", home.join("hb").to_str().unwrap()], &mock.base_url, &[]);
    assert_eq!(bad.status.code(), Some(1), "stderr={}", String::from_utf8_lossy(&bad.stderr));
    let riskbody = run_fetch_env(&home, &["--note", "https://www.xiaohongshu.com/explore/riskbody123?xsec_token=T", "--html", "--out", home.join("hrb").to_str().unwrap()], &mock.base_url, &[]);
    assert_eq!(riskbody.status.code(), Some(5), "正文含 captcha/verifytype 应退 5，stderr={}", String::from_utf8_lossy(&riskbody.stderr));
    let _ = std::fs::remove_dir_all(&home);
}


#[test]
fn fetch_note_multi_json_partial_and_exit_codes_contract() {
    let home = tmp_home("w6-json-multi");
    write_valid_cookies(&home);
    let mock = spawn_raw_mock(|_m, path, body| {
        if path.starts_with("/api/sns/web/v2/user/me") { return (200, vec![], user_me_body()); }
        if path.starts_with("/api/sns/web/v1/feed") {
            let id = source_note_id(body);
            if id == "bad1" {
                return (200, vec![], "{\"success\":false,\"code\":404001,\"msg\":\"note not found\"}".into());
            }
            return (200, vec![], w6_feed_body(&id));
        }
        (200, vec![], "{\"success\":true,\"data\":{}}".into())
    });
    let out_dir = home.join("multi");
    let out = run_fetch_env(&home, &["--note", "https://www.xiaohongshu.com/explore/good1?xsec_token=T1", "--note", "https://www.xiaohongshu.com/explore/bad1?xsec_token=T2", "--json", "--out", out_dir.to_str().unwrap()], &mock.base_url, &[]);
    assert_eq!(out.status.code(), Some(1), "部分成功部分普通失败应退 1: {}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let v: serde_json::Value = serde_json::from_str(stdout.trim()).expect("多目标 --json stdout 合法: {stdout}");
    assert_eq!(v["ok"], false);
    assert_eq!(v["count"], 1);
    assert_eq!(v["total"], 2);
    assert_eq!(v["partial"], true);
    assert_eq!(v["items"].as_array().unwrap().len(), 1);
    assert_eq!(v["failures"].as_array().unwrap().len(), 1);
    assert_eq!(v["failures"][0]["note_id"], "bad1");

    // 两个都普通失败 -> ok:false count:0 partial:false 退 1
    let out2_dir = home.join("multi2");
    // 再让 mock 对特定 ID 返回普通失败（改用一个对不存在 feed 返回失败的新 mock）
    let mock_all_bad = spawn_raw_mock(|_m, path, _b| {
        if path.starts_with("/api/sns/web/v2/user/me") { return (200, vec![], user_me_body()); }
        if path.starts_with("/api/sns/web/v1/feed") { return (200, vec![], "{\"success\":false,\"code\":404001,\"msg\":\"not found\"}".into()); }
        (200, vec![], "{\"success\":true,\"data\":{}}".into())
    });
    let _ = out2_dir;
    let out2 = run_fetch_env(&home, &["--note", "https://www.xiaohongshu.com/explore/bad1?xsec_token=T1", "--note", "https://www.xiaohongshu.com/explore/bad2?xsec_token=T2", "--json", "--out", home.join("multi2").to_str().unwrap()], &mock_all_bad.base_url, &[]);
    assert_eq!(out2.status.code(), Some(1));
    let v2: serde_json::Value = serde_json::from_str(String::from_utf8_lossy(&out2.stdout).trim()).unwrap();
    assert_eq!(v2["ok"], false);
    assert_eq!(v2["count"], 0);
    assert_eq!(v2["partial"], false, "全失败且普通错误时 partial:false: {v2}");
    assert_eq!(v2["total"], 2);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn fetch_precheck_conflicts_exit_2_zero_network() {
    let home = tmp_home("w6-precheck-all");
    write_valid_cookies(&home);
    let dir = home.join("feeds");
    std::fs::create_dir_all(&dir).unwrap();
    let rows = vec![search_row("noteA", "tokA", "甲")];
    std::fs::write(dir.join("feeds.json"), serde_json::to_string(&rows).unwrap()).unwrap();
    let mock = spawn_routed_mock();
    // --note 与 <目录> 混用
    let a = run_fetch_env(&home, &["--note", "https://www.xiaohongshu.com/explore/68abc123?xsec_token=T", dir.to_str().unwrap(), "--picks", "1"], &mock.base_url, &[]);
    assert_eq!(a.status.code(), Some(2));
    // --note 与 --picks 混用
    let b = run_fetch_env(&home, &["--note", "https://www.xiaohongshu.com/explore/68abc123?xsec_token=T", "--picks", "1"], &mock.base_url, &[]);
    assert_eq!(b.status.code(), Some(2));
    // 多目标 --token
    let c = run_fetch_env(&home, &["--note", "https://www.xiaohongshu.com/explore/68abc123?xsec_token=T", "--note", "https://www.xiaohongshu.com/explore/68abc124?xsec_token=T2", "--token", "T3"], &mock.base_url, &[]);
    assert_eq!(c.status.code(), Some(2));
    // 目录模式 --token
    let d = run_fetch_env(&home, &[dir.to_str().unwrap(), "--picks", "1", "--token", "T"], &mock.base_url, &[]);
    assert_eq!(d.status.code(), Some(2));
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(mock.conns.load(Ordering::SeqCst), 0, "全部参数预检失败必须 0 连接");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn fetch_replies_explicit_max_roots_uses_up_to_5_sub_pages() {
    let home = tmp_home("w6-mr5");
    write_valid_cookies(&home);
    let mock = spawn_raw_mock(|_m, path, _b| {
        if path.starts_with("/api/sns/web/v2/user/me") { return (200, vec![], user_me_body()); }
        if path.starts_with("/api/sns/web/v1/feed") { return (200, vec![], w6_feed_body("68abc123")); }
        if path.starts_with("/api/sns/web/v2/comment/sub/page") {
            // 子评论游标用请求里的 cursor 值后缀递推，保证每页 cursor 前进且 has_more 恒 true
            let cur_idx = if let Some(pos) = path.find("cursor=") { path[pos + 7..].split('&').next().unwrap_or("") } else { "" };
            let n: usize = cur_idx.trim_start_matches("c").parse::<usize>().unwrap_or(0);
            let next = format!("c{}", n + 1);
            let body = serde_json::json!({"success": true, "data": {"has_more": true, "cursor": next, "comments": [{"id": format!("s{n}"), "content": "子", "user_info": {"nickname": "u", "user_id": "uid"}}]}}).to_string();
            return (200, vec![], body);
        }
        if path.starts_with("/api/sns/web/v2/comment/page") {
            let body = serde_json::json!({"success": true, "data": {"has_more": false, "comments": [
                {"id": "r0", "content": "根0", "sub_comment_has_more": true, "sub_comment_cursor": "c0", "user_info": {"nickname": "u"}},
                {"id": "r1", "content": "根1", "sub_comment_has_more": true, "sub_comment_cursor": "c0", "user_info": {"nickname": "u"}}
            ]}}).to_string();
            return (200, vec![], body);
        }
        (200, vec![], "{\"success\":true,\"data\":{}}".into())
    });
    // 默认 --replies（不带 --max-roots）：每根最多 3 页，共 2 根 = 6 个 sub 请求
    let out = run_fetch_env(&home, &["--note", "https://www.xiaohongshu.com/explore/68abc123?xsec_token=T", "--replies", "--out", home.join("d1").to_str().unwrap()], &mock.base_url, &[]);
    assert_eq!(out.status.code(), Some(0));
    {
        let reqs = mock.requests.lock().unwrap();
        let subs = reqs.iter().filter(|(_, p)| p.starts_with("/api/sns/web/v2/comment/sub/page")).count();
        assert_eq!(subs, 6, "默认每根最多 3 页 × 2 根 = 6 个子请求，实际 {subs}");
    }
    // 传 --max-roots 1：单根最多 5 页 = 5 个 sub 请求
    mock.requests.lock().unwrap().clear();
    let out2 = run_fetch_env(&home, &["--note", "https://www.xiaohongshu.com/explore/68abc123?xsec_token=T", "--replies", "--max-roots", "1", "--out", home.join("d2").to_str().unwrap()], &mock.base_url, &[]);
    assert_eq!(out2.status.code(), Some(0));
    {
        let reqs = mock.requests.lock().unwrap();
        let subs = reqs.iter().filter(|(_, p)| p.starts_with("/api/sns/web/v2/comment/sub/page")).count();
        assert_eq!(subs, 5, "传 --max-roots 后单根最多 5 页，实际 {subs}");
    }
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn fetch_note_multi_targets_share_one_parent_dir() {
    let home = tmp_home("multi-parent");
    write_valid_cookies(&home);
    let mock = spawn_route_mock(|_method, path, body| {
        if path.starts_with("/api/sns/web/v2/user/me") {
            (200, user_me_body(), vec![])
        } else if path.starts_with("/api/sns/web/v1/feed") {
            let id = source_note_id(body);
            let title = format!("标题-{id}");
            (200, feed_ok_json(&id, &title, &[]), vec![])
        } else {
            (200, r#"{"success":true,"data":{}}"#.to_string(), vec![])
        }
    });
    let u1 = "https://www.xiaohongshu.com/explore/68abc123?xsec_token=T1";
    let u2 = "https://www.xiaohongshu.com/explore/68abc124?xsec_token=T2";
    let out = run_fetch(&home, &["--note", u1, "--note", u2], Some(&mock.base_url));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout={stdout} stderr={stderr}"
    );
    std::thread::sleep(Duration::from_millis(150));
    let multi_dirs: Vec<PathBuf> = std::fs::read_dir(&home)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.is_dir()
                && p.file_name()
                    .map(|n| n.to_string_lossy().starts_with("note-multi-"))
                    .unwrap_or(false)
        })
        .collect();
    assert_eq!(
        multi_dirs.len(),
        1,
        "多目标必须共享同一父目录: {multi_dirs:?}"
    );
    let subdirs: Vec<_> = std::fs::read_dir(&multi_dirs[0])
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_dir())
        .collect();
    assert_eq!(subdirs.len(), 2, "父目录下应有 2 篇子目录: {subdirs:?}");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn fetch_dir_stops_on_risk_writes_partial_md_and_skips_later_notes() {
    let home = tmp_home("fetch-dir-risk");
    write_valid_cookies(&home);
    let dir = home.join("feeds-dir");
    std::fs::create_dir_all(&dir).unwrap();
    let rows = vec![
        search_row("noteA", "tokA", "首篇"),
        search_row("noteB", "tokB", "次篇"),
        search_row("noteC", "tokC", "三篇"),
    ];
    std::fs::write(
        dir.join("feeds.json"),
        serde_json::to_string(&rows).unwrap(),
    )
    .unwrap();
    let mock = spawn_route_mock(|_method, path, body| {
        if path.starts_with("/api/sns/web/v2/user/me") {
            (200, user_me_body(), vec![])
        } else if path.starts_with("/api/sns/web/v1/feed") {
            let id = source_note_id(body);
            match id.as_str() {
                "noteA" => (200, feed_ok_json("noteA", "首篇标题", &[]), vec![]),
                "noteB" => (
                    461,
                    r#"{"success":false,"code":300012,"msg":"risk"}"#.to_string(),
                    vec![
                        ("verifytype".to_string(), "60".to_string()),
                        ("verifyuuid".to_string(), "u-1".to_string()),
                    ],
                ),
                other => (200, feed_ok_json(other, "不该请求", &[]), vec![]),
            }
        } else if path.starts_with("/api/sns/web/v2/comment/page") {
            (200, comment_empty_body(), vec![])
        } else {
            (200, r#"{"success":true,"data":{}}"#.to_string(), vec![])
        }
    });
    let out = run_fetch_dir(&home, &dir, "1,2,3", &mock.base_url);
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert_eq!(out.status.code(), Some(5), "stderr={stderr}");
    std::thread::sleep(Duration::from_millis(150));
    let reqs = mock.requests.lock().unwrap();
    let feed_reqs: Vec<_> = reqs
        .iter()
        .filter(|(m, p)| m == "POST" && p.starts_with("/api/sns/web/v1/feed"))
        .collect();
    assert_eq!(feed_reqs.len(), 2, "第 3 篇不得请求: {feed_reqs:?}");
    assert!(
        !feed_reqs.iter().any(|(_, p)| p.contains("noteC")),
        "{feed_reqs:?}"
    );
    drop(reqs);
    let md_path = dir.join("笔记-feeds-dir.md");
    let md = std::fs::read_to_string(&md_path).expect("风控前已成功篇目应落盘 笔记-*.md");
    assert!(md.contains("首篇标题"), "md 应含第 1 篇标题: {md}");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn fetch_dir_stops_on_login_expired_returns_3() {
    let home = tmp_home("fetch-dir-login");
    write_valid_cookies(&home);
    let dir = home.join("feeds-login");
    std::fs::create_dir_all(&dir).unwrap();
    let rows = vec![
        search_row("noteA", "tokA", "甲"),
        search_row("noteB", "tokB", "乙"),
    ];
    std::fs::write(
        dir.join("feeds.json"),
        serde_json::to_string(&rows).unwrap(),
    )
    .unwrap();
    let mock = spawn_route_mock(|_method, path, body| {
        if path.starts_with("/api/sns/web/v2/user/me") {
            (200, user_me_body(), vec![])
        } else if path.starts_with("/api/sns/web/v1/feed") {
            let id = source_note_id(body);
            if id == "noteA" {
                (200, feed_ok_json("noteA", "甲标题", &[]), vec![])
            } else {
                (
                    200,
                    r#"{"success":false,"code":-100,"msg":"login"}"#.to_string(),
                    vec![],
                )
            }
        } else if path.starts_with("/api/sns/web/v2/comment/page") {
            (200, comment_empty_body(), vec![])
        } else {
            (200, r#"{"success":true,"data":{}}"#.to_string(), vec![])
        }
    });
    let out = run_fetch_dir(&home, &dir, "1,2", &mock.base_url);
    assert_eq!(
        out.status.code(),
        Some(3),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let md = std::fs::read_to_string(dir.join("笔记-feeds-login.md")).expect("md 已落盘");
    assert!(md.contains("甲标题"), "{md}");
    let _ = std::fs::remove_dir_all(&home);
}

struct ImageMock {
    pub base_url: String,
    pub max_in_flight: Arc<AtomicUsize>,
    pub user_agents: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Drop for ImageMock {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn spawn_image_mock() -> ImageMock {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let in_flight = Arc::new(AtomicUsize::new(0));
    let max = Arc::new(AtomicUsize::new(0));
    let uas = Arc::new(Mutex::new(Vec::<String>::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let in2 = in_flight.clone();
    let max2 = max.clone();
    let uas2 = uas.clone();
    let stop2 = stop.clone();
    let handle = std::thread::spawn(move || {
        while !stop2.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let in3 = in2.clone();
                    let max3 = max2.clone();
                    let uas3 = uas2.clone();
                    std::thread::spawn(move || {
                        let cur = in3.fetch_add(1, Ordering::SeqCst) + 1;
                        max3.fetch_max(cur, Ordering::SeqCst);
                        stream.set_nonblocking(false).unwrap();
                        stream
                            .set_read_timeout(Some(Duration::from_secs(5)))
                            .unwrap();
                        let mut raw: Vec<u8> = Vec::new();
                        let mut buf = [0u8; 4096];
                        loop {
                            match stream.read(&mut buf) {
                                Ok(0) => break,
                                Ok(n) => {
                                    raw.extend_from_slice(&buf[..n]);
                                    let s = String::from_utf8_lossy(&raw);
                                    if s.contains("\r\n\r\n") {
                                        break;
                                    }
                                }
                                Err(_) => break,
                            }
                        }
                        let text = String::from_utf8_lossy(&raw).to_string();
                        let first = text.lines().next().unwrap_or("");
                        let path = first.split_whitespace().nth(1).unwrap_or("");
                        let idx: usize = path
                            .rsplit('/')
                            .next()
                            .and_then(|s| s.parse().ok())
                            .unwrap_or(0);
                        let ua = text
                            .lines()
                            .find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                if k.eq_ignore_ascii_case("user-agent") {
                                    Some(v.trim().to_string())
                                } else {
                                    None
                                }
                            })
                            .unwrap_or_default();
                        uas3.lock().unwrap().push(ua);
                        std::thread::sleep(Duration::from_millis(50));
                        // §35.3 / Ruling-11：30720 字节的合法 WebP（VP8 ）帧，1242×1660；
                        // 顺序标记写偏移 64，避开文件头 0..30，不影响 image_size 解析。
                        let total = 30720usize;
                        let mut body = vec![0u8; total];
                        body[0..4].copy_from_slice(b"RIFF");
                        body[4..8].copy_from_slice(&((total - 8) as u32).to_le_bytes());
                        body[8..12].copy_from_slice(b"WEBP");
                        body[12..16].copy_from_slice(b"VP8 ");
                        body[16..20].copy_from_slice(&((total - 20) as u32).to_le_bytes());
                        body[23..26].copy_from_slice(&[0x9d, 0x01, 0x2a]);
                        body[26..28].copy_from_slice(&(1242u16).to_le_bytes());
                        body[28..30].copy_from_slice(&(1660u16).to_le_bytes());
                        let marker = format!("IMG{idx:02}");
                        body[64..64 + marker.len()].copy_from_slice(marker.as_bytes());
                        let head = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: image/webp\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = stream.write_all(head.as_bytes());
                        let _ = stream.write_all(&body);
                        let _ = stream.flush();
                        in3.fetch_sub(1, Ordering::SeqCst);
                    });
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });
    ImageMock {
        base_url: format!("http://{addr}"),
        max_in_flight: max,
        user_agents: uas,
        stop,
        handle: Some(handle),
    }
}

#[tokio::test]
async fn download_images_limits_concurrency_to_three_and_preserves_order() {
    let home = tmp_home("img-conc");
    let dir = home.join("imgs");
    std::fs::create_dir_all(&dir).unwrap();
    let mock = spawn_image_mock();
    let images: Vec<String> = (1..=6)
        .map(|i| format!("{}/img/{i}", mock.base_url))
        .collect();
    let client = xhs_cli::http::build_client().unwrap();
    let ua = "TestUA/1.0 (Mock)";
    let big = xhs_cli::cli::download_images(&client, &images, &dir, "note1", ua).await;
    assert_eq!(big.len(), 6, "6 张大图都应落盘: {big:?}");
    let max = mock.max_in_flight.load(Ordering::SeqCst);
    assert!(max <= 3, "并发上限应为 3，实际 {max}");
    assert!(max >= 2, "应实际并发（非串行），实际 {max}");
    for i in 0..6 {
        let p = dir.join(format!("note1-{:02}.webp", i + 1));
        let bytes = std::fs::read(&p).unwrap_or_else(|e| panic!("缺 {}: {e}", p.display()));
        let marker = format!("IMG{:02}", i + 1);
        assert_eq!(
            &bytes[64..69],
            marker.as_bytes(),
            "顺序错位 {}: 偏移64处标记={:?}",
            p.display(),
            String::from_utf8_lossy(&bytes[64..69])
        );
    }
    let uas = mock.user_agents.lock().unwrap().clone();
    assert_eq!(uas.len(), 6, "应请求 6 次");
    assert!(
        uas.iter().all(|u| u == ua),
        "所有图片请求应带传入 UA: {uas:?}"
    );
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn fetch_note_images_use_session_user_agent() {
    let home = tmp_home("img-session-ua");
    write_valid_cookies(&home);
    let img_mock = spawn_image_mock();
    let img_urls = vec![
        format!("{}/img/1", img_mock.base_url),
        format!("{}/img/2", img_mock.base_url),
    ];
    let urls_for_handler = img_urls.clone();
    let mock = spawn_route_mock(move |_method, path, body| {
        if path.starts_with("/api/sns/web/v2/user/me") {
            (200, user_me_body(), vec![])
        } else if path.starts_with("/api/sns/web/v1/feed") {
            let id = source_note_id(body);
            (
                200,
                feed_ok_json(&id, "带图标题", &urls_for_handler),
                vec![],
            )
        } else {
            (200, r#"{"success":true,"data":{}}"#.to_string(), vec![])
        }
    });
    let out_dir = home.join("out-images");
    let url = "https://www.xiaohongshu.com/explore/68abc123?xsec_token=ABxyz";
    let out = run_fetch(
        &home,
        &[
            "--note",
            url,
            "--images",
            "--out",
            out_dir.to_str().unwrap(),
        ],
        Some(&mock.base_url),
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout={stdout} stderr={stderr}"
    );
    assert!(out_dir.join("images").join("68abc123-01.webp").is_file());
    assert!(out_dir.join("images").join("68abc123-02.webp").is_file());
    // §23.4 第 3 条：manifest 存在且含 2 条 format=webp、saved=true、绝对路径记录。
    let manifest_path = out_dir.join("images_manifest.json");
    assert!(
        manifest_path.is_file(),
        "带 --images 应写 images_manifest.json: stderr={stderr}"
    );
    let manifest: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&manifest_path).unwrap()).unwrap();
    assert_eq!(manifest["note_id"], "68abc123");
    assert_eq!(manifest["source_total"], 2);
    assert_eq!(manifest["saved_count"], 2, "{manifest}");
    let items = manifest["images"].as_array().expect("images 数组");
    assert_eq!(items.len(), 2);
    for (i, item) in items.iter().enumerate() {
        assert_eq!(item["index"], i + 1);
        assert_eq!(item["saved"], true);
        assert_eq!(item["format"], "webp");
        assert_eq!(item["bytes"], 30720, "Ruling-11 字节数");
        assert_eq!(item["width"], 1242);
        assert_eq!(item["height"], 1660);
        assert_eq!(item["resolution"], "default");
        let path = item["path"].as_str().expect("path 字符串");
        assert!(
            std::path::Path::new(path).is_absolute(),
            "path 必须绝对: {path}"
        );
        assert!(!path.contains("\\?\\"), "path 严禁 verbatim 前缀: {path}");
    }
    let uas = img_mock.user_agents.lock().unwrap().clone();
    assert_eq!(uas.len(), 2, "应下载 2 张图: {uas:?}");
    // webBuild 6.32.2 → Chrome150 UA（state::release_for_web_build）
    let expected = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/150.0.0.0 Safari/537.36";
    assert!(
        uas.iter().all(|u| u == expected),
        "图片请求应带会话 UA: {uas:?}"
    );
    let _ = std::fs::remove_dir_all(&home);
}

// ===================== Task 10 additions =====================

/// 旧 download_images（5 参数）签名不变；第二次同目录调用命中本地缓存，
/// 图片请求增量为 0 且 ok 仍齐全（§35.2 Step A）。
#[tokio::test]
async fn download_images_reuses_local_cache_on_second_run() {
    let home = tmp_home("img-cache");
    let dir = home.join("imgs");
    std::fs::create_dir_all(&dir).unwrap();
    let mock = spawn_image_mock();
    let images: Vec<String> = (1..=2)
        .map(|i| format!("{}/img/{i}", mock.base_url))
        .collect();
    let client = xhs_cli::http::build_client().unwrap();
    let ua = "TestUA/1.0 (Mock)";
    let first = xhs_cli::cli::download_images(&client, &images, &dir, "noteC", ua).await;
    assert_eq!(first.len(), 2, "首次应落盘 2 张: {first:?}");
    let first_reqs = mock.user_agents.lock().unwrap().len();
    assert_eq!(first_reqs, 2);
    let second = xhs_cli::cli::download_images(&client, &images, &dir, "noteC", ua).await;
    assert_eq!(
        mock.user_agents.lock().unwrap().len(),
        first_reqs,
        "第二次必须 0 图片请求（命中本地缓存）"
    );
    assert_eq!(second.len(), 2, "缓存复用同样计入 ok: {second:?}");
    assert_eq!(second, first, "缓存命中的 path/bytes 应与首次一致");
    let _ = std::fs::remove_dir_all(&home);
}

/// download_images 内部委托 download_images_with_report(None)：report 的 ok 与旧返回值一致。
#[tokio::test]
async fn download_images_with_report_none_hd_matches_legacy_ok_list() {
    let home = tmp_home("img-report-none");
    let dir = home.join("imgs");
    std::fs::create_dir_all(&dir).unwrap();
    let mock = spawn_image_mock();
    let images: Vec<String> = (1..=3)
        .map(|i| format!("{}/img/{i}", mock.base_url))
        .collect();
    let client = xhs_cli::http::build_client().unwrap();
    let ua = "TestUA/1.0 (Mock)";
    let report =
        xhs_cli::cli::download_images_with_report(&client, &images, None, &dir, "noteR", ua)
            .await
            .expect("report");
    assert_eq!(report.manifest_entries.len(), 3, "manifest 全长");
    assert_eq!(report.ok.len(), 3, "{report:?}");
    assert!(report.failures.is_empty());
    assert_eq!(
        report.resolutions,
        vec![
            (1, "default".to_string()),
            (2, "default".to_string()),
            (3, "default".to_string())
        ]
    );
    for (i, e) in report.manifest_entries.iter().enumerate() {
        assert_eq!(e.index, i + 1);
        assert!(e.saved);
        assert_eq!(e.format.as_deref(), Some("webp"));
        assert_eq!(e.width, Some(1242));
        assert_eq!(e.height, Some(1660));
        assert_eq!(e.bytes, 30720);
    }
    let _ = std::fs::remove_dir_all(&home);
}
#[test]
fn search_risk_461_exits_5() {
    let home = tmp_home("search-risk");
    write_valid_cookies(&home);
    let mock = spawn_route_mock(|_method, path, _body| {
        if path.starts_with("/api/sns/web/v2/user/me") {
            (200, user_me_body(), vec![])
        } else if path.starts_with("/api/sns/web/v2/search/notes") {
            (
                461,
                r#"{"success":false,"code":300012,"msg":"risk"}"#.to_string(),
                vec![
                    ("verifytype".to_string(), "60".to_string()),
                    ("verifyuuid".to_string(), "s-1".to_string()),
                ],
            )
        } else {
            (200, r#"{"success":true,"data":{}}"#.to_string(), vec![])
        }
    });
    let out = run_search(&home, "咖啡", "5", &mock.base_url);
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert_eq!(out.status.code(), Some(5), "stderr={stderr}");
    assert!(
        stderr.contains("60") || stderr.contains("s-1"),
        "应带 verify 信息: {stderr}"
    );
    std::thread::sleep(Duration::from_millis(150));
    let reqs = mock.requests.lock().unwrap();
    let search_reqs: Vec<_> = reqs
        .iter()
        .filter(|(_, p)| p.starts_with("/api/sns/web/v2/search/notes"))
        .collect();
    assert_eq!(search_reqs.len(), 1, "风控后不得重试: {search_reqs:?}");
    drop(reqs);
    let feeds_dirs: Vec<_> = std::fs::read_dir(&home)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().starts_with("咖啡-"))
        .collect();
    assert!(feeds_dirs.is_empty(), "风控失败不应落盘 feeds 目录");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn search_login_expired_exits_3() {
    let home = tmp_home("search-login");
    write_valid_cookies(&home);
    let mock = spawn_route_mock(|_method, path, _body| {
        if path.starts_with("/api/sns/web/v2/user/me") {
            (200, user_me_body(), vec![])
        } else if path.starts_with("/api/sns/web/v2/search/notes") {
            (
                200,
                r#"{"success":false,"code":-100,"msg":"login"}"#.to_string(),
                vec![],
            )
        } else {
            (200, r#"{"success":true,"data":{}}"#.to_string(), vec![])
        }
    });
    let out = run_search(&home, "咖啡", "5", &mock.base_url);
    assert_eq!(
        out.status.code(),
        Some(3),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn search_typed_success_writes_feeds_json() {
    let home = tmp_home("search-ok");
    write_valid_cookies(&home);
    let mock = spawn_route_mock(|_method, path, _body| {
        if path.starts_with("/api/sns/web/v2/user/me") {
            (200, user_me_body(), vec![])
        } else if path.starts_with("/api/sns/web/v2/search/notes") {
            (
                200,
                serde_json::json!({
                    "success": true,
                    "data": {
                        "has_more": false,
                        "items": [{
                            "id": "noteA",
                            "xsec_token": "tokA",
                            "note_card": {
                                "type": "normal",
                                "display_title": "咖啡测评",
                                "user": {"nickname": "作者"},
                                "interact_info": {"liked_count": "10", "collected_count": "2", "comment_count": "1"},
                                "image_list": []
                            }
                        }]
                    }
                })
                .to_string(),
                vec![],
            )
        } else {
            (200, r#"{"success":true,"data":{}}"#.to_string(), vec![])
        }
    });
    let out = run_search(&home, "咖啡", "5", &mock.base_url);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout={stdout} stderr={stderr}"
    );
    let feeds_dir = std::fs::read_dir(&home)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .find(|p| {
            p.is_dir()
                && p.file_name()
                    .map(|n| n.to_string_lossy().starts_with("咖啡-"))
                    .unwrap_or(false)
        })
        .expect("应生成搜索目录");
    let feeds = std::fs::read_to_string(feeds_dir.join("feeds.json")).expect("feeds.json");
    assert!(feeds.contains("咖啡测评"), "{feeds}");
    let _ = std::fs::remove_dir_all(&home);
}

// ==================== Wave 6 / Task 11 fix round 1 新增测试 ====================

#[test]
fn fix1_c1_html_wrong_note_id_rejected_and_never_overwrites() {
    let home = tmp_home("fix1-c1-wrong");
    write_valid_cookies(&home);
    let initial = r#"<html><script>window.__INITIAL_STATE__ = {"note":{"noteDetailMap":{"other_note":{"note":{"noteId":"other_note","title":"别的笔记","desc":"错内容"}}}} };</script></html>"#;
    let mock = spawn_raw_mock(move |_m, path, _b| {
        if path.starts_with("/api/sns/web/v2/user/me") { return (200, vec![], user_me_body()); }
        if path.starts_with("/explore/") { return (200, vec![], initial.to_string()) }
        (200, vec![], "{\"success\":true,\"data\":{}}".into())
    });
    // 预置目录里已有上一次成功的历史文件，验证本次失败不覆盖
    let dir = home.join("out-c1");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("note.json"), "{\"historical\":true}").unwrap();
    std::fs::write(dir.join("笔记.md"), "历史正文").unwrap();
    // 缺 token + --html：直接走 HTML，返回其它 note_id 必须退 1 且不覆盖
    let out = run_fetch_env(&home, &["--note", "https://www.xiaohongshu.com/explore/targetnote1?xsec_token=", "--html", "--out", dir.to_str().unwrap()], &mock.base_url, &[]);
    assert_eq!(out.status.code(), Some(1), "stderr={}", String::from_utf8_lossy(&out.stderr));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("不一致") || stderr.contains("拒绝"), "错误文案应说明身份不一致: {stderr}");
    assert_eq!(std::fs::read_to_string(dir.join("note.json")).unwrap(), "{\"historical\":true}", "失败不得覆盖旧 note.json");
    assert_eq!(std::fs::read_to_string(dir.join("笔记.md")).unwrap(), "历史正文");
    // 全新目录失败时绝不生成 note.json / 笔记.md
    let fresh = home.join("out-c1-fresh");
    let out2 = run_fetch_env(&home, &["--note", "https://www.xiaohongshu.com/explore/targetnote1?xsec_token=", "--html", "--out", fresh.to_str().unwrap()], &mock.base_url, &[]);
    assert_eq!(out2.status.code(), Some(1));
    assert!(!fresh.join("note.json").exists(), "IdMismatch 绝不生成 note.json");
    assert!(!fresh.join("笔记.md").exists(), "IdMismatch 绝不生成 笔记.md");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn fix1_c1_html_risk_words_in_matched_note_and_unique_idless_ok() {
    let home = tmp_home("fix1-c1-words");
    write_valid_cookies(&home);
    let initial = r#"<html><script>window.__INITIAL_STATE__ = {"note":{"noteDetailMap":{"68abc123":{"note":{"noteId":"68abc123","title":"求助！小红书老是提示「安全验证」「请求过于频繁」怎么办？","desc":"正文含 captcha 与安全验证字样","type":"normal","user":{"nickname":"作者"}}}} }};</script></html>"#;
    let idless = r#"<html><script>window.__INITIAL_SSR_STATE__ = {"note":{"noteDetailMap":{"opaque":{"note":{"title":"无ID笔记标题","desc":"无ID正文"}}}} };</script></html>"#;
    let mock = spawn_raw_mock(move |_m, path, _b| {
        if path.starts_with("/api/sns/web/v2/user/me") { return (200, vec![], user_me_body()); }
        if path.starts_with("/explore/idless12345") { return (200, vec![], idless.to_string()); }
        if path.starts_with("/explore/") { return (200, vec![], initial.to_string()) }
        (200, vec![], "{\"success\":true,\"data\":{}}".into())
    });
    let d1 = home.join("out-words");
    let out = run_fetch_env(&home, &["--note", "68abc123", "--html", "--out", d1.to_str().unwrap()], &mock.base_url, &[]);
    assert_eq!(out.status.code(), Some(0), "标题含安全验证但 ID 匹配必须退 0，stderr={}", String::from_utf8_lossy(&out.stderr));
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(d1.join("note.json")).unwrap()).unwrap();
    assert!(v["note"]["title"].as_str().unwrap().contains("安全验证"));

    let d2 = home.join("out-idless");
    let out2 = run_fetch_env(&home, &["--note", "idless12345", "--html", "--out", d2.to_str().unwrap()], &mock.base_url, &[]);
    assert_eq!(out2.status.code(), Some(0), "唯一条目无 id 字段应降级采信，stderr={}", String::from_utf8_lossy(&out2.stderr));
    assert!(String::from_utf8_lossy(&out2.stderr).contains("唯一 SSR 条目"), "stderr 应提示唯一无 ID 条目采信: {}", String::from_utf8_lossy(&out2.stderr));
    let v2: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(d2.join("note.json")).unwrap()).unwrap();
    assert_eq!(v2["note"]["title"], "无ID笔记标题");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn fix1_i1_html_only_after_feed_business_error_or_missing_token() {
    let home = tmp_home("fix1-i1-fallback");
    write_valid_cookies(&home);
    let initial = r#"<html><script>window.__INITIAL_STATE__ = {"note":{"noteDetailMap":{"noteHtml01":{"note":{"noteId":"noteHtml01","title":"HTML兜底标题","desc":"兜底正文"}}}}};</script></html>"#;
    let feed_mode = Arc::new(std::sync::Mutex::new(String::from("ok")));
    let feed_mode2 = feed_mode.clone();
    let mock = spawn_raw_mock(move |_m, path, _body| {
        if path.starts_with("/api/sns/web/v2/user/me") { return (200, vec![], user_me_body()); }
        if path.starts_with("/api/sns/web/v1/feed") {
            match feed_mode2.lock().unwrap().as_str() {
                "business" => return (200, vec![], "{\"success\":false,\"code\":300031,\"msg\":\"当前笔记暂时无法浏览\"}".into()),
                "risk" => return (461, vec![], "{\"success\":false}".into()),
                "login" => return (200, vec![], "{\"success\":false,\"code\":-100}".into()),
                _ => return (200, vec![], feed_ok_json("noteHtml01", "API标题", &[])),
            }
        }
        if path.starts_with("/explore/brandnew99") {
            return (200, vec![], r#"<html><script>window.__INITIAL_STATE__ = {"note":{"noteDetailMap":{"brandnew99":{"note":{"noteId":"brandnew99","title":"全新笔记"}}}}};</script></html>"#.to_string());
        }
        if path.starts_with("/explore/") { return (200, vec![], initial.to_string()) }
        (200, vec![], "{\"success\":true,\"data\":{}}".into())
    });
    let count_html = || {
        mock.requests.lock().unwrap().iter().filter(|(_, p)| p.starts_with("/explore/")).count()
    };
    // a) 有 token + --html，/feed 正常 -> 用 API 数据，0 次 HTML 请求
    *feed_mode.lock().unwrap() = "ok".into();
    let d1 = home.join("d-ok");
    let out1 = run_fetch_env(&home, &["--note", "https://www.xiaohongshu.com/explore/noteHtml01?xsec_token=T&xsec_source=pc_feed", "--html", "--out", d1.to_str().unwrap()], &mock.base_url, &[]);
    assert_eq!(out1.status.code(), Some(0), "stderr={}", String::from_utf8_lossy(&out1.stderr));
    assert_eq!(count_html(), 0, "有 token 且 /feed 成功时绝不发 HTML 请求");
    let v1: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(d1.join("note.json")).unwrap()).unwrap();
    assert_eq!(v1["note"]["title"], "API标题");

    // b) 有 token + --html，/feed 普通 Business 失败 -> 1 次 HTML 兜底成功
    *feed_mode.lock().unwrap() = "business".into();
    let d2 = home.join("d-biz");
    let out2 = run_fetch_env(&home, &["--note", "https://www.xiaohongshu.com/explore/noteHtml01?xsec_token=T", "--html", "--out", d2.to_str().unwrap()], &mock.base_url, &[]);
    assert_eq!(out2.status.code(), Some(0), "stderr={}", String::from_utf8_lossy(&out2.stderr));
    assert_eq!(count_html(), 1, "/feed 普通 Business 失败时恰发 1 次 HTML GET");
    let v2: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(d2.join("note.json")).unwrap()).unwrap();
    assert_eq!(v2["note"]["title"], "HTML兜底标题");

    // c) 有 token + --html，/feed 461 风控 -> 不触发 HTML，直接退 5
    *feed_mode.lock().unwrap() = "risk".into();
    mock.requests.lock().unwrap().clear();
    let out3 = run_fetch_env(&home, &["--note", "https://www.xiaohongshu.com/explore/noteHtml01?xsec_token=T", "--html", "--out", home.join("d-risk").to_str().unwrap()], &mock.base_url, &[]);
    assert_eq!(out3.status.code(), Some(5), "/feed 461 风控绝不回退 HTML: {}", String::from_utf8_lossy(&out3.stderr));
    assert_eq!(count_html(), 0, "/feed 461 时 HTML 请求必须为 0");

    // d) 有 token + --html，/feed -100 登录失效 -> 不触发 HTML，直接退 3
    *feed_mode.lock().unwrap() = "login".into();
    let out4 = run_fetch_env(&home, &["--note", "https://www.xiaohongshu.com/explore/noteHtml01?xsec_token=T", "--html", "--out", home.join("d-login").to_str().unwrap()], &mock.base_url, &[]);
    assert_eq!(out4.status.code(), Some(3));
    assert_eq!(count_html(), 0);

    // e) 不带 --html 缺 token：退 1 且 stderr 提示 --html，且 0 新网络请求
    mock.requests.lock().unwrap().clear();
    let out5 = run_fetch_env(&home, &["--note", "noteNoToken99", "--out", home.join("d-notok").to_str().unwrap()], &mock.base_url, &[]);
    assert_eq!(out5.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out5.stderr).contains("--html"), "stderr 应提示可添加 --html: {}", String::from_utf8_lossy(&out5.stderr));
    assert_eq!(mock.requests.lock().unwrap().len(), 0, "不带 --html 缺 token 0 网络");

    // f) 全新 home（无本地缓存 token）的 URL 未指定 xsec_source 时走 HTML 请求且 query 缺省 pc_feed
    let fresh_home = tmp_home("fix1-i1-src-home");
    write_valid_cookies(&fresh_home);
    mock.requests.lock().unwrap().clear();
    let of = run_fetch_env(&fresh_home, &["--note", "https://www.xiaohongshu.com/explore/brandnew99", "--html", "--out", fresh_home.join("d-src").to_str().unwrap()], &mock.base_url, &[]);
    assert_eq!(of.status.code(), Some(0), "stderr={}", String::from_utf8_lossy(&of.stderr));
    {
        let reqs = mock.requests.lock().unwrap();
        let html_req = reqs.iter().find(|(_, p)| p.starts_with("/explore/")).expect("应发 HTML 请求");
        assert!(html_req.1.contains("xsec_source=pc_feed"), "xsec_source 缺省应为 pc_feed: {}", html_req.1);
    }
    let _ = std::fs::remove_dir_all(&fresh_home);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn fix1_i2_html_url_for_override_and_production() {
    // 抽纯函数分支：override 非空 -> full_url 拦截；无 override/空白 -> www.xiaohongshu.com
    let mock_base = "http://127.0.0.1:12345";
    let pq = "/explore/abc?xsec_token=T&xsec_source=pc_feed";
    assert_eq!(
        xhs_cli::cli::html_fallback_url_for(pq, Some(mock_base)),
        format!("{mock_base}{pq}")
    );
    assert_eq!(
        xhs_cli::cli::html_fallback_url_for(pq, None),
        format!("https://www.xiaohongshu.com{pq}")
    );
    assert_eq!(
        xhs_cli::cli::html_fallback_url_for(pq, Some("   ")),
        format!("https://www.xiaohongshu.com{pq}")
    );
}

#[test]
fn fix1_i3_replies_max_roots_20_budget_capped_at_40() {
    let home = tmp_home("fix1-i3-budget40");
    write_valid_cookies(&home);
    let mock = spawn_raw_mock(move |_m, path, _b| {
        if path.starts_with("/api/sns/web/v2/user/me") { return (200, vec![], user_me_body()); }
        if path.starts_with("/api/sns/web/v1/feed") { return (200, vec![], w6_feed_body("68abc123")); }
        if path.starts_with("/api/sns/web/v2/comment/sub/page") {
            // 子页 cursor 前进，has_more 恒 true
            return (200, vec![], "{\"success\":true,\"data\":{\"has_more\":true,\"cursor\":\"sc-next\",\"comments\":[{\"id\":\"s1\",\"content\":\"子\"}]}}".into());
        }
        if path.starts_with("/api/sns/web/v2/comment/page") {
            let rows: Vec<_> = (0..20).map(|i| serde_json::json!({"id": format!("r{i}"), "content": "根", "sub_comment_has_more": true, "sub_comment_cursor": "sc0", "user_info": {"nickname": "u", "user_id": format!("u{i}")}})).collect();
            let body = serde_json::json!({"success": true, "data": {"has_more": true, "cursor": "page-next", "comments": rows}}).to_string();
            return (200, vec![], body);
        }
        (200, vec![], "{\"success\":true,\"data\":{}}".into())
    });
    let dir = home.join("replies20");
    let out = run_fetch_env(&home, &["--note", "https://www.xiaohongshu.com/explore/68abc123?xsec_token=T", "--replies", "--max-roots", "20", "--json", "--out", dir.to_str().unwrap()], &mock.base_url, &[]);
    assert_eq!(out.status.code(), Some(0), "stderr={}", String::from_utf8_lossy(&out.stderr));
    let (pages, subs) = {
        let reqs = mock.requests.lock().unwrap();
        let p = reqs.iter().filter(|(_, p)| p.starts_with("/api/sns/web/v2/comment/page")).count();
        let s = reqs.iter().filter(|(_, p)| p.starts_with("/api/sns/web/v2/comment/sub/page")).count();
        (p, s)
    };
    assert!(pages + subs <= 40, "--replies --max-roots 20 总评论请求必须 <= 40，实际 pages={pages} subs={subs} total={}", pages + subs);
    let v: serde_json::Value = serde_json::from_str(String::from_utf8_lossy(&out.stdout).trim()).expect("stdout JSON");
    assert_eq!(v["truncated_by_budget"], true, "达到 40 预算应标 truncated_by_budget: {v}");
    let md = std::fs::read_to_string(dir.join("笔记.md")).unwrap();
    assert!(md.contains("truncated_by_budget: true"));
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn fix1_i4_partial_failure_exits_1_in_non_json_for_note_and_dir() {
    let home = tmp_home("fix1-i4-partial");
    write_valid_cookies(&home);
    let mock = spawn_raw_mock(|_m, path, body| {
        if path.starts_with("/api/sns/web/v2/user/me") { return (200, vec![], user_me_body()); }
        if path.starts_with("/api/sns/web/v1/feed") {
            let id = source_note_id(body);
            if id == "badNote" { return (200, vec![], "{\"success\":false,\"code\":404001,\"msg\":\"not found\"}".into()); }
            return (200, vec![], w6_feed_body(&id));
        }
        (200, vec![], "{\"success\":true,\"data\":{}}".into())
    });
    // --note 非 JSON 部分失败 -> 退 1
    let out = run_fetch_env(&home, &[
        "--note", "https://www.xiaohongshu.com/explore/goodNote?xsec_token=T1",
        "--note", "https://www.xiaohongshu.com/explore/badNote?xsec_token=T2",
        "--out", home.join("note-multi").to_str().unwrap(),
    ], &mock.base_url, &[]);
    assert_eq!(out.status.code(), Some(1), "--note 非 JSON 部分成功部分失败必须退 1，stderr={}", String::from_utf8_lossy(&out.stderr));

    // 目录模式非 JSON 部分失败 -> 退 1
    let dir = home.join("feeds-i4");
    std::fs::create_dir_all(&dir).unwrap();
    let rows = vec![search_row("goodNote", "tok1", "好"), search_row("badNote", "tok2", "坏")];
    std::fs::write(dir.join("feeds.json"), serde_json::to_string(&rows).unwrap()).unwrap();
    let out2 = run_fetch_env(&home, &[dir.to_str().unwrap(), "--picks", "1,2"], &mock.base_url, &[]);
    assert_eq!(out2.status.code(), Some(1), "目录模式非 JSON 部分成功部分失败必须退 1");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn fix1_i5_dir_write_failure_not_counted_as_ok() {
    let home = tmp_home("fix1-i5-writefail");
    write_valid_cookies(&home);
    let mock = spawn_raw_mock(|_m, path, body| {
        if path.starts_with("/api/sns/web/v2/user/me") { return (200, vec![], user_me_body()); }
        if path.starts_with("/api/sns/web/v1/feed") { return (200, vec![], w6_feed_body(&source_note_id(body))); }
        (200, vec![], "{\"success\":true,\"data\":{}}".into())
    });
    let dir = home.join("feeds-i5");
    std::fs::create_dir_all(&dir).unwrap();
    let rows = vec![search_row("noteA", "tokA", "甲"), search_row("noteB", "tokB", "乙")];
    std::fs::write(dir.join("feeds.json"), serde_json::to_string(&rows).unwrap()).unwrap();
    // 用同名目录占位 noteA 的 note.json，使原子 rename 失败（Windows 下目标为目录必失败）
    std::fs::create_dir_all(dir.join("noteA").join("note.json")).unwrap();
    let out = run_fetch_env(&home, &[dir.to_str().unwrap(), "--picks", "1,2", "--json"], &mock.base_url, &[]);
    assert_eq!(out.status.code(), Some(1), "落盘失败不能报成功退 0: {}", String::from_utf8_lossy(&out.stdout));
    let v: serde_json::Value = serde_json::from_str(String::from_utf8_lossy(&out.stdout).trim()).unwrap();
    assert_eq!(v["count"], 1, "落盘失败项不计入 count: {v}");
    assert_eq!(v["items"].as_array().unwrap().len(), 1, "落盘失败项不进 items: {v}");
    assert_eq!(v["failures"].as_array().unwrap().len(), 1, "落盘失败项应记入 failures: {v}");
    assert_eq!(v["failures"][0]["note_id"], "noteA");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn fix1_c8_html_71_2_redirect_order_and_200_shell_only() {
    let home = tmp_home("fix1-c8-712");
    write_valid_cookies(&home);
    let risk_title = r#"<html><head><title>安全验证</title></head><body><p>普通说明</p></body></html>"#;
    let normal_title_bad_body = r#"<html><head><title>小红书 - 你的生活指南</title></head><body>captcha verifyuuid=xx 安全验证</body></html>"#;
    let mock = spawn_raw_mock(move |_m, path, _b| {
        if path.starts_with("/api/sns/web/v2/user/me") { return (200, vec![], user_me_body()); }
        if path.starts_with("/explore/bothcaptcha") {
            return (302, vec![("Location".to_string(), "/login?captcha=1&verifyuuid=secret-long-token".to_string())], String::new());
        }
        if path.starts_with("/explore/risk200title") { return (200, vec![], risk_title.to_string()); }
        if path.starts_with("/explore/norm200body") { return (200, vec![], normal_title_bad_body.to_string()); }
        (200, vec![], "{\"success\":true,\"data\":{}}".into())
    });
    // 1) Location 同时含 login 与 captcha/verifyuuid：风控优先 -> 退 5，错误日志不打印完整 query token
    let o1 = run_fetch_env(&home, &["--note", "bothcaptcha", "--html", "--out", home.join("b1").to_str().unwrap()], &mock.base_url, &[]);
    assert_eq!(o1.status.code(), Some(5), "captcha 优先于 login 应退 5，stderr={}", String::from_utf8_lossy(&o1.stderr));
    assert!(!String::from_utf8_lossy(&o1.stderr).contains("secret-long-token"), "stderr 不得泄露完整 query token");

    // 2) HTTP 200 无 noteDetailMap 但 <title> 是「安全验证」-> 退 5
    let o2 = run_fetch_env(&home, &["--note", "risk200title", "--html", "--out", home.join("b2").to_str().unwrap()], &mock.base_url, &[]);
    assert_eq!(o2.status.code(), Some(5), "<title> 含安全验证且无目标笔记应退 5，stderr={}", String::from_utf8_lossy(&o2.stderr));

    // 3) HTTP 200 无 noteDetailMap，<title> 正常而 <body> 含 captcha 字样 -> 退 1 而非 5（绝不扫 body 判风控）
    let o3 = run_fetch_env(&home, &["--note", "norm200body", "--html", "--out", home.join("b3").to_str().unwrap()], &mock.base_url, &[]);
    assert_eq!(o3.status.code(), Some(1), "body 含 captcha 字样不得误判风控退 5，应退 1：stderr={}", String::from_utf8_lossy(&o3.stderr));
}

#[test]
fn fix1_c8_html_71_3_extra_branches_and_get_counts() {
    let home = tmp_home("fix1-c8-extra");
    write_valid_cookies(&home);
    let match_by_inner = r#"<html><script>window.__INITIAL_STATE__ = {"note":{"noteDetailMap":{"key1":{"note":{"noteId":"innerhit99","title":"内部ID命中"}}}}};</script></html>"#;
    let two_idless = r#"<html><script>window.__INITIAL_STATE__ = {"note":{"noteDetailMap":{"k1":{"note":{"title":"甲"}},"k2":{"note":{"title":"乙"}}}}};</script></html>"#;
    let mock = spawn_raw_mock(move |_m, path, _b| {
        if path.starts_with("/api/sns/web/v2/user/me") { return (200, vec![], user_me_body()); }
        if path.starts_with("/explore/plainredir") { return (302, vec![("Location".to_string(), "/explore/target_note".to_string())], String::new()); }
        if path.starts_with("/explore/logintitle") { return (200, vec![], "<html><head><title>登录</title></head><body></body></html>".into()); }
        if path.starts_with("/explore/innerhit99") { return (200, vec![], match_by_inner.to_string()); }
        if path.starts_with("/explore/twoidless") { return (200, vec![], two_idless.to_string()); }
        (200, vec![], "{\"success\":true,\"data\":{}}".into())
    });
    let get_count = || mock.requests.lock().unwrap().iter().filter(|(m, p)| m == "GET" && p.starts_with("/explore/")).count();

    let r1 = run_fetch_env(&home, &["--note", "plainredir", "--html", "--out", home.join("e1").to_str().unwrap()], &mock.base_url, &[]);
    assert_eq!(r1.status.code(), Some(1), "普通 302 不跟随应退 1: {}", String::from_utf8_lossy(&r1.stderr));
    assert_eq!(get_count(), 1, "普通 302 后 HTML GET 数恰为 1");

    let r2 = run_fetch_env(&home, &["--note", "logintitle", "--html", "--out", home.join("e2").to_str().unwrap()], &mock.base_url, &[]);
    assert_eq!(r2.status.code(), Some(3), "<title>登录</title> 应退 3: {}", String::from_utf8_lossy(&r2.stderr));
    assert_eq!(get_count(), 2, "登录页不应追加 HTML GET");

    let r3 = run_fetch_env(&home, &["--note", "innerhit99", "--html", "--out", home.join("e3").to_str().unwrap()], &mock.base_url, &[]);
    assert_eq!(r3.status.code(), Some(0), "map_key 不等但内部 noteId 匹配应成功: {}", String::from_utf8_lossy(&r3.stderr));

    let r4 = run_fetch_env(&home, &["--note", "twoidless", "--html", "--out", home.join("e4").to_str().unwrap()], &mock.base_url, &[]);
    assert_eq!(r4.status.code(), Some(1), "多条目无 id 歧义退 1: {}", String::from_utf8_lossy(&r4.stderr));
    assert!(!home.join("e4").join("note.json").exists());
    let _ = std::fs::remove_dir_all(&home);
}

// ================= Wave 6 Task 11 fix round 2 回归测试 =================

#[test]
fn fetch_non_html_feed_body_defaults_to_pc_search_and_source_flag_overrides() {
    let home = tmp_home("fix2_source");
    write_valid_cookies(&home);
    let mock = spawn_routed_mock();
    let _ = mock.base_url;
    let r1 = run_fetch(&home, &["--note", "68abc123", "--token", "tokabc", "--out", home.join("o1").to_str().unwrap()], Some(&mock.base_url));
    assert_eq!(r1.status.code(), Some(0), "非 HTML 正常 fetch 应退 0: {}", String::from_utf8_lossy(&r1.stderr));
    let feed_bodies: Vec<String> = mock.requests.lock().unwrap().iter().filter(|(m, s)| m == "POST" && s.starts_with("/api/sns/web/v1/feed")).map(|(_, s)| s.clone()).collect();
    assert_eq!(feed_bodies.len(), 1, "只应发 1 次 /feed");
    assert!(feed_bodies[0].contains("\"xsec_source\":\"pc_search\""), "非 HTML /feed body 的 xsec_source 必须为 pc_search，实际: {}", feed_bodies[0]);
    let r2 = run_fetch(&home, &["--note", "68abc123", "--token", "tokabc", "--source", "pc_feed", "--out", home.join("o2").to_str().unwrap()], Some(&mock.base_url));
    assert_eq!(r2.status.code(), Some(0), "--source pc_feed 应退 0: {}", String::from_utf8_lossy(&r2.stderr));
    let feed2: Vec<String> = mock.requests.lock().unwrap().iter().filter(|(m, s)| m == "POST" && s.starts_with("/api/sns/web/v1/feed")).map(|(_, s)| s.clone()).collect();
    assert_eq!(feed2.len(), 2);
    assert!(feed2[1].contains("\"xsec_source\":\"pc_feed\""), "显式 --source 应覆盖 source: {}", feed2[1]);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn fetch_source_invalid_values_exit_2_with_zero_network() {
    for bad in ["", "pc-feed", "pc feed", "x;y", &"a".repeat(33)] {
        let home = tmp_home("fix2_bad_src");
        let mock = spawn_routed_mock();
        let out = run_fetch(&home, &["--note", "68abc123", "--token", "tokabc", "--source", bad], Some(&mock.base_url));
        assert_eq!(out.status.code(), Some(2), "--source {bad:?} 应退 2: {}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(mock.conns.load(Ordering::SeqCst), 0, "--source {bad:?} 非法时 mock 必须 0 连接");
        let _ = std::fs::remove_dir_all(&home);
    }
}

#[test]
fn html_shell_head_stops_at_head_close_and_does_not_scan_body_scripts() {
    let home = tmp_home("fix2_head_cut");
    write_valid_cookies(&home);
    let mut html = String::from("<html><head><title>普通页</title></head><body><script>var cfg={verifyType:0};</script>");
    html.push_str(&"x".repeat(40000));
    html.push_str("</body></html>");
    let mock = spawn_raw_mock(move |m, p, _| {
        if m == "GET" && p.starts_with("/api/sns/web/v2/user/me") { return (200, vec![], "{\"success\":true,\"data\":{\"user_id\":\"u1\"}}".into()); }
        if m == "GET" && p.starts_with("/explore/") { (200, vec![("Content-Type".into(), "text/html".into())], html.clone()) }
        else { (200, vec![], "{\"success\":true,\"data\":{}}".into()) }
    });
    let out = run_fetch(&home, &["--note", "plainredir", "--html", "--out", home.join("o").to_str().unwrap()], Some(&mock.base_url));
    assert_eq!(out.status.code(), Some(1), "</head> 之后的 verifyType 字样不得判风控退 5，应退 1: {}", String::from_utf8_lossy(&out.stderr));
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn html_without_detail_map_does_not_fallback_to_unverified_map_note() {
    let home = tmp_home("fix2-no-detailmap");
    write_valid_cookies(&home);
    // 无 noteDetailMap，但 state 里存在可映射的 data.items[0] 卡片（id 还是别的笔记）——
    // 按 §71.1 契约只认 noteDetailMap，缺失即 NoDetailMap 退 1，绝不回退采信未知卡片。
    let initial = r#"<html><head><title>探索</title></head><script>window.__INITIAL_STATE__ = {"data":{"items":[{"id":"other_note","note_card":{"title":"别的笔记","desc":"错内容"}}]}};</script></html>"#;
    let mock = spawn_raw_mock(move |_m, path, _b| {
        if path.starts_with("/api/sns/web/v2/user/me") { return (200, vec![], user_me_body()); }
        if path.starts_with("/explore/") { return (200, vec![], initial.to_string()) }
        (200, vec![], "{\"success\":true,\"data\":{}}".into())
    });
    let dir = home.join("out");
    let out = run_fetch_env(&home, &["--note", "targetnote1", "--html", "--out", dir.to_str().unwrap()], &mock.base_url, &[]);
    assert_eq!(out.status.code(), Some(1), "无 noteDetailMap 应退 1，stderr={}", String::from_utf8_lossy(&out.stderr));
    assert!(!dir.join("note.json").exists(), "不得落盘 note.json");
    assert!(!dir.join("笔记.md").exists());
    let _ = std::fs::remove_dir_all(&home);
}

// ===================== Task 8: fetch --note 短序号预解析 =====================

fn save_fetch_ordinal_rows(home: &Path, rows: &[xhs_cli::api::search::SearchRow]) {
    write_valid_cookies(home);
    let tag = xhs_cli::token_index::account_tag_of_cookies(&[xhs_cli::config::CookiePair {
        name: "web_session".to_string(),
        value: "mock-ws".to_string(),
    }]);
    xhs_cli::token_index::save_last_search_with_tokens(home, rows, "咖啡", &tag).unwrap();
}

fn fetch_ordinal_row(id: &str, token: &str) -> xhs_cli::api::search::SearchRow {
    xhs_cli::api::search::SearchRow {
        id: id.to_string(),
        share: token.to_string(),
        title: "序号笔记".to_string(),
        user: "u".to_string(),
        r#type: "normal".to_string(),
        ..Default::default()
    }
}

#[test]
fn fetch_ordinal_uses_snapshot_token_over_index_and_sends_feed() {
    let home = tmp_home("ord-1");
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(home.join("bin")).unwrap();
    let note_id = "6500000000000000ff00aa01";
    save_fetch_ordinal_rows(&home, &[fetch_ordinal_row(note_id, "tokA1")]);
    // 故意污染索引里的 token，序号命中必须优先用快照自带 tokA1。
    xhs_cli::token_index::save_single_token(&home, note_id, "tokB9").unwrap();

    let feed_bodies = Arc::new(Mutex::new(Vec::<String>::new()));
    let fb1 = Arc::clone(&feed_bodies);
    let mock = spawn_raw_mock(move |_m, path, b| {
        if path.starts_with("/api/sns/web/v1/feed") { fb1.lock().unwrap().push(b.to_string()); }
        if path.contains("/ds") || path == "/" || path.starts_with("/?") {
            return (200, vec![], "function getdss() { return '1700000000000'; };".into());
        }
        if path.starts_with("/api/sns/web/v2/user/me") { return (200, vec![], user_me_body()); }
        if path.starts_with("/api/sns/web/v1/feed") {
            let body = serde_json::json!({"success": true, "data": {"items": [{"id": "6500000000000000ff00aa01", "note_card": {"title": "序号笔记", "desc": "正文", "type": "normal", "image_list": []}}]}}).to_string();
            return (200, vec![], body);
        }
        (200, vec![], "{\"success\":true,\"data\":{}}".into())
    });
    let out_dir = home.join("out-ord1");
    let out = run_fetch_env(
        &home,
        &["--note", "1", "--json", "--out", out_dir.to_str().unwrap()],
        &mock.base_url,
        &[],
    );
    let so = String::from_utf8_lossy(&out.stdout);
    let se = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "fetch --note 1 应退 0: so={so} se={se}");
    let bodies = feed_bodies.lock().unwrap();
    let feed = bodies.first().expect("应有 /feed 请求");
    assert!(feed.contains("tokA1"), "feed 请求体应含快照 token tokA1: {feed}");
    assert!(!feed.contains("tokB9"), "不得使用被索引串扰的 tokB9: {feed}");
    assert!(out_dir.join("note.json").is_file(), "应落盘 note.json");
    drop(bodies);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn fetch_ordinal_missing_or_out_of_range_exits_1_zero_connections_and_json_error() {
    let home = tmp_home("ord-99");
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(home.join("bin")).unwrap();
    save_fetch_ordinal_rows(&home, &[fetch_ordinal_row("6500000000000000ff00aa01", "tokA1")]);
    let mock = spawn_routed_mock();
    for target in ["37", "48", "2"] {
        let out = run_fetch_env(
            &home,
            &["--note", target, "--json"],
            &mock.base_url,
            &[],
        );
        assert_eq!(out.status.code(), Some(1), "fetch --note {target} 无该序号应退 1: stderr={}", String::from_utf8_lossy(&out.stderr));
        let so = String::from_utf8_lossy(&out.stdout);
        let v: serde_json::Value = serde_json::from_str(so.trim()).unwrap_or_else(|e| panic!("--json stdout 应为单行错误 JSON ({e}): {so}"));
        assert_eq!(v["ok"], false, "v={v}");
        assert!(!String::from_utf8_lossy(&out.stderr).trim().is_empty(), "stderr 也应有错误文案");
    }
    // 无 last_search.json 时短序号同样退 1 且 0 连接。
    let home2 = tmp_home("ord-nosnap");
    let _ = std::fs::remove_dir_all(&home2);
    std::fs::create_dir_all(home2.join("bin")).unwrap();
    write_valid_cookies(&home2);
    let out2 = run_fetch_env(&home2, &["--note", "1", "--json"], &mock.base_url, &[]);
    assert_eq!(out2.status.code(), Some(1), "无主快照 fetch --note 1 应退 1");

    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(mock.conns.load(Ordering::SeqCst), 0, "序号展开失败 mock 总连接数必须为 0");
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&home2);
}

#[test]
fn fetch_ordinal_empty_token_fallback_and_explicit_token_override() {
    // 快照条目 token 为空、索引也无 token：不带 --html 退 1 且 0 连接。
    let home = tmp_home("ord-notok");
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(home.join("bin")).unwrap();
    save_fetch_ordinal_rows(&home, &[fetch_ordinal_row("6500000000000000ff00aa02", "")]);
    let feed_bodies = Arc::new(Mutex::new(Vec::<String>::new()));
    let fb2 = Arc::clone(&feed_bodies);
    let mock = spawn_raw_mock(move |_m, path, b| {
        if path.starts_with("/api/sns/web/v1/feed") { fb2.lock().unwrap().push(b.to_string()); }
        if path.contains("/ds") || path == "/" || path.starts_with("/?") {
            return (200, vec![], "function getdss() { return '1700000000000'; };".into());
        }
        if path.starts_with("/api/sns/web/v2/user/me") { return (200, vec![], user_me_body()); }
        if path.starts_with("/api/sns/web/v1/feed") {
            let body = serde_json::json!({"success": true, "data": {"items": [{"id": "6500000000000000ff00aa03", "note_card": {"title": "序号笔记", "desc": "正文", "type": "normal", "image_list": []}}]}}).to_string();
            return (200, vec![], body);
        }
        (200, vec![], "{\"success\":true,\"data\":{}}".into())
    });
    let before = mock.requests.lock().unwrap().len();
    let out = run_fetch_env(&home, &["--note", "1"], &mock.base_url, &[]);
    assert_eq!(out.status.code(), Some(1), "序号展开无 token 且非 html 应退 1: {}", String::from_utf8_lossy(&out.stderr));
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(mock.requests.lock().unwrap().len(), before, "缺 token 预检失败不得发起 feed/会话请求");

    // 显式 --token 在单目标时覆盖快照 token。
    let home2 = tmp_home("ord-explicit");
    let _ = std::fs::remove_dir_all(&home2);
    std::fs::create_dir_all(home2.join("bin")).unwrap();
    save_fetch_ordinal_rows(&home2, &[fetch_ordinal_row("6500000000000000ff00aa03", "tokSnap")]);
    let out2 = run_fetch_env(
        &home2,
        &["--note", "1", "--token", "tokExplicit"],
        &mock.base_url,
        &[],
    );
    assert_eq!(out2.status.code(), Some(0), "带 --token 的 fetch --note 1 应退 0: stderr={}", String::from_utf8_lossy(&out.stderr));
    let bodies = feed_bodies.lock().unwrap();
    let feed = bodies.first().expect("应有 /feed 请求");
    assert!(feed.contains("tokExplicit"), "显式 --token 应优先: {feed}");
    drop(bodies);
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&home2);
}


// ===================== Wave Fix-2 测试 =====================

fn webp_comment_bytes() -> Vec<u8> {
    let total = 30720usize;
    let mut body = vec![0u8; total];
    body[0..4].copy_from_slice(b"RIFF");
    body[4..8].copy_from_slice(&((total - 8) as u32).to_le_bytes());
    body[8..12].copy_from_slice(b"WEBP");
    body[12..16].copy_from_slice(b"VP8 ");
    body[16..20].copy_from_slice(&((total - 20) as u32).to_le_bytes());
    body[23..26].copy_from_slice(&[0x9d, 0x01, 0x2a]);
    body[26..28].copy_from_slice(&(1242u16).to_le_bytes());
    body[28..30].copy_from_slice(&(1660u16).to_le_bytes());
    body
}

#[tokio::test]
async fn fix2_comment_images_download_and_manifest_offline() {
    let bytes = webp_comment_bytes();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop2 = Arc::clone(&stop);
    let handle = std::thread::spawn(move || {
        while !stop2.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream.set_nonblocking(false).ok();
                    stream.set_read_timeout(Some(Duration::from_secs(3))).ok();
                    let mut buf = [0u8; 2048];
                    let _ = stream.read(&mut buf);
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: image/webp\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        bytes.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(&bytes);
                    let _ = stream.flush();
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });

    let note_id = "68abc123";
    let mut c1 = w6_comment();
    c1.id = "c-root".to_string();
    c1.images = vec![format!("http://{addr}/c1.webp")];
    c1.sub[0].images = vec![format!("http://{addr}/s1.webp")];
    let mut c2 = w6_comment();
    c2.id = "c-bad".to_string();
    c2.images = vec!["http://127.0.0.1:1/unreachable.webp".to_string()];

    let home = tmp_home("comment-images-unit");
    let out_dir = home.join("note-out");
    std::fs::create_dir_all(&out_dir).unwrap();
    let client = xhs_cli::http::build_client().unwrap();
    let report = xhs_cli::cli::download_comment_images(
        &client,
        "TestUA/1.0",
        &out_dir,
        note_id,
        &[c1.clone(), c2.clone()],
    )
    .await
    .expect("评论图片下载函数应执行完成");

    assert_eq!(report.downloaded, 2, "c1 与子评论两张有效图应成功: {report:?}");
    assert_eq!(report.failed, 1, "不可达地址应计失败 1 张: {report:?}");
    assert_eq!(report.total_entries, 3, "3 张图片 URL 对应 3 条清单记录");
    let manifest: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(out_dir.join("comment_images_manifest.json")).unwrap(),
    )
    .unwrap();
    let arr = manifest.as_array().expect("清单顶层必须是 JSON 数组");
    assert_eq!(arr.len(), 3);
    assert_eq!(arr[0]["comment_index"], 1);
    assert_eq!(arr[0]["comment_id"], "c-root");
    assert_eq!(arr[0]["image_index"], 1);
    assert_eq!(arr[0]["saved"], true);
    let saved_path = arr[0]["path"].as_str().expect("成功项 path 为字符串");
    assert!(Path::new(saved_path).is_absolute(), "path 必须是绝对路径: {saved_path}");
    assert!(Path::new(saved_path).is_file(), "保存的图片文件应存在");
    assert!(saved_path.replace('\\', "/").ends_with(&format!("/comment_images/{note_id}-c01-01.webp")), "文件名应为 <note_id>-c01-01.webp: {saved_path}");
    assert_eq!(arr[1]["comment_index"], 2, "sub 排在所属一级评论之后且 comment_index 连续编号");
    assert_eq!(arr[1]["image_index"], 1);
    assert_eq!(arr[1]["saved"], true);
    assert_eq!(arr[2]["comment_index"], 3);
    assert_eq!(arr[2]["saved"], false);
    assert!(arr[2]["path"].is_null(), "失败项 path 必须为 null");

    // 超过 30 张上限时只取前 30 张
    let many_urls: Vec<String> = (0..35).map(|i| format!("http://{addr}/m{i}.webp")).collect();
    let mut cm = w6_comment();
    cm.images = many_urls;
    let out_dir2 = home.join("note-out-many");
    let report2 = xhs_cli::cli::download_comment_images(&client, "TestUA/1.0", &out_dir2, note_id, &[cm]).await.unwrap();
    assert_eq!(report2.total_collected, 35, "共收集到 35 张链接");
    assert_eq!(report2.downloaded, 30, "最多下载前 30 张");
    let m2: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(out_dir2.join("comment_images_manifest.json")).unwrap()).unwrap();
    assert_eq!(m2[30]["saved"], false, "第 31 张超出上限不下载，saved=false 仅保留链接");
    assert!(m2[30]["url"].as_str().is_some(), "第 31 张链接保留在清单中");

    stop.store(true, Ordering::SeqCst);
    let _ = handle.join();
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn fix2_comment_images_cli_flag_and_opt_out() {
    let home = tmp_home("comment-images-cli");
    write_valid_cookies(&home);
    // 图片地址指向本机一个未监听端口，连接立即被拒绝（纯离线快速失败），验证失败不改退出码且写清单。
    let closed_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let closed_port = closed_listener.local_addr().unwrap().port();
    drop(closed_listener);
    let comment_url = format!("https://127.0.0.1:{closed_port}/c1.webp");
    let mock = spawn_raw_mock(move |_m, path, _b| {
        if path.starts_with("/api/sns/web/v2/user/me") { return (200, vec![], user_me_body()); }
        if path.starts_with("/api/sns/web/v1/feed") { return (200, vec![], w6_feed_body("68abc123")); }
        if path.starts_with("/api/sns/web/v2/comment/page") {
            return (200, vec![], serde_json::json!({
                "code": 0, "success": true,
                "data": {"has_more": false, "cursor": "", "comments": [{
                    "id": "c1", "content": "晒图", "like_count": 1, "user_info": {"nickname": "甲"},
                    "images": [comment_url]
                }]}
            }).to_string());
        }
        (200, vec![], "{\"success\":true,\"data\":{}}".to_string())
    });
    // 传 --comment-images 未传 --comments：自动开第 1 页评论、打 stderr 提示、生成清单、失败仍退 0
    let out_dir = home.join("with-ci");
    let out = run_fetch_env(
        &home,
        &["--note", "https://www.xiaohongshu.com/explore/68abc123?xsec_token=tok1", "--comment-images", "--out", out_dir.to_str().unwrap()],
        &mock.base_url,
        &[],
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "评论图失败不改退出码: stderr={stderr}");
    assert!(stderr.contains("--comment-images 已自动启用第 1 页评论拉取"), "应有自动开启提示: {stderr}");
    assert!(stderr.contains("[warn]"), "失败应有 warn 汇总: {stderr}");
    assert!(out_dir.join("comment_images").is_dir(), "应创建 comment_images/ 目录");
    let manifest: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(out_dir.join("comment_images_manifest.json")).unwrap()).unwrap();
    assert!(manifest.is_array(), "清单顶层为数组");
    assert_eq!(manifest[0]["saved"], false);
    assert!(manifest[0]["path"].is_null());
    assert_eq!(manifest[0]["comment_id"], "c1");

    // 未传 --comment-images：无目录、无清单、0 图片下载请求
    let before = mock.requests.lock().unwrap().len();
    let out_dir2 = home.join("no-ci");
    let out2 = run_fetch_env(
        &home,
        &["--note", "https://www.xiaohongshu.com/explore/68abc123?xsec_token=tok1", "--out", out_dir2.to_str().unwrap()],
        &mock.base_url,
        &[],
    );
    assert_eq!(out2.status.code(), Some(0), "stderr={}", String::from_utf8_lossy(&out2.stderr));
    assert!(!out_dir2.join("comment_images").exists(), "未传 --comment-images 不得创建目录");
    assert!(!out_dir2.join("comment_images_manifest.json").exists(), "未传 --comment-images 不得写清单");
    let reqs = mock.requests.lock().unwrap();
    assert!(reqs[before..].iter().all(|(_, p)| !p.contains("c1.webp") && !p.contains("/comment_images")), "不得发评论图片请求");
    drop(reqs);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn fix2_cross_account_cache_token_rejected_and_same_source_kept() {
    let home = tmp_home("cross-acct");
    write_valid_cookies(&home);
    let cur_tag = xhs_cli::token_index::account_tag_of_cookies(&[xhs_cli::config::CookiePair {
        name: "web_session".into(), value: "mock-ws".into(),
    }]);
    // 1) 别的账号缓存 token：不带 token 不带 --html 应退 1 且 0 连接
    let other_entry = serde_json::json!({
        "notes": {
            "68abc1234567890abcdef123456": {
                "xsec_token": "OTHER_USER_TOKEN", "source": "pc_feed",
                "updated_at_ms": 1900000000000i64, "account_tag": "ffffffff"
            }
        }
    });
    std::fs::write(home.join("bin/xsec_index.json"), other_entry.to_string()).unwrap();
    let mock = spawn_routed_mock();
    let out = run_fetch(&home, &["--note", "68abc1234567890abcdef123456"], Some(&mock.base_url));
    assert_eq!(out.status.code(), Some(1), "跨账号缓存 token 不得使用: {}", String::from_utf8_lossy(&out.stderr));
    std::thread::sleep(Duration::from_millis(120));
    assert_eq!(mock.conns.load(Ordering::SeqCst), 0, "跨账号缓存应 0 连接");

    // 2) 同账号缓存条目 source=pc_feed：feed body 用 pc_feed 且请求后索引 source 仍为 pc_feed、tag 非空
    let own_entry = serde_json::json!({
        "notes": {
            "68abc1234567890abcdef123456": {
                "xsec_token": "OWN_CACHED_TOK", "source": "pc_feed",
                "updated_at_ms": 1900000000000i64, "account_tag": cur_tag
            }
        }
    });
    std::fs::write(home.join("bin/xsec_index.json"), own_entry.to_string()).unwrap();
    let bodies = Arc::new(Mutex::new(Vec::<String>::new()));
    let bodies2 = Arc::clone(&bodies);
    let mock2 = spawn_raw_mock(move |_m, path, b| {
        if path.starts_with("/api/sns/web/v2/user/me") { return (200, vec![], user_me_body()); }
        if path.starts_with("/api/sns/web/v1/feed") {
            bodies2.lock().unwrap().push(b.to_string());
            return (200, vec![], w6_feed_body("68abc1234567890abcdef123456"));
        }
        (200, vec![], "{\"success\":true,\"data\":{}}".to_string())
    });
    let out2 = run_fetch_env(&home, &["--note", "68abc1234567890abcdef123456", "--out", home.join("own-out").to_str().unwrap()], &mock2.base_url, &[]);
    assert_eq!(out2.status.code(), Some(0), "stderr={}", String::from_utf8_lossy(&out2.stderr));
    {
        let bs = bodies.lock().unwrap();
        assert_eq!(bs.len(), 1);
        let v: serde_json::Value = serde_json::from_str(&bs[0]).unwrap();
        assert_eq!(v["xsec_token"], "OWN_CACHED_TOK");
        assert_eq!(v["xsec_source"], "pc_feed", "缓存 token 必须配缓存条目同源 source");
    }
    let idx: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(home.join("bin/xsec_index.json")).unwrap()).unwrap();
    let saved = &idx["notes"]["68abc1234567890abcdef123456"];
    assert_eq!(saved["source"], "pc_feed", "回写索引不得把 source 覆盖成 pc_search: {saved}");
    assert_eq!(saved["account_tag"], serde_json::json!(cur_tag), "回写索引 account_tag 必须非空且等于当前账号");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn fix2_ordinal_empty_snapshot_token_fallback_respects_account_tag() {
    let home = tmp_home("ord-tag-fallback");
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(home.join("bin")).unwrap();
    save_fetch_ordinal_rows(&home, &[fetch_ordinal_row("6500000000000000ff00aa02", "")]);
    // 索引里放别的账号的 token：序号快照 token 为空时不得回退采用
    let other_entry = serde_json::json!({
        "notes": {
            "6500000000000000ff00aa02": {
                "xsec_token": "OTHER_ACCT_TOK", "source": "pc_feed",
                "updated_at_ms": 1900000000000i64, "account_tag": "ffffffff"
            }
        }
    });
    std::fs::write(home.join("bin/xsec_index.json"), other_entry.to_string()).unwrap();
    let mock = spawn_routed_mock();
    let out = run_fetch_env(&home, &["--note", "1"], &mock.base_url, &[]);
    assert_eq!(out.status.code(), Some(1), "M-3：序号回退缓存须过滤跨账号 token");
    std::thread::sleep(Duration::from_millis(120));
    assert_eq!(mock.conns.load(Ordering::SeqCst), 0);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn fix2_fetch_note_target_expansion_note_prefix_and_share_text() {
    let home = tmp_home("expand-target");
    write_valid_cookies(&home);
    let bodies = Arc::new(Mutex::new(Vec::<String>::new()));
    let bodies2 = Arc::clone(&bodies);
    let mock = spawn_raw_mock(move |_m, path, b| {
        if path.starts_with("/api/sns/web/v2/user/me") { return (200, vec![], user_me_body()); }
        if path.starts_with("/api/sns/web/v1/feed") {
            bodies2.lock().unwrap().push(b.to_string());
            return (200, vec![], w6_feed_body("68abc123def4567890abcdef12"));
        }
        (200, vec![], "{\"success\":true,\"data\":{}}".to_string())
    });
    let out1 = run_fetch_env(&home, &["--note", "note:68abc123def4567890abcdef12", "--token", "tok1", "--out", home.join("o1").to_str().unwrap()], &mock.base_url, &[]);
    assert_eq!(out1.status.code(), Some(0), "note: 前缀应退 0: {}", String::from_utf8_lossy(&out1.stderr));
    {
        let bs = bodies.lock().unwrap();
        let v: serde_json::Value = serde_json::from_str(&bs[0]).unwrap();
        assert_eq!(v["source_note_id"], "68abc123def4567890abcdef12");
        assert_eq!(v["xsec_token"], "tok1");
    }
    let out2 = run_fetch_env(&home, &["--note", "推荐一篇 https://www.xiaohongshu.com/explore/68abc123?xsec_token=tok9&xsec_source=pc_feed 复制打开", "--out", home.join("o2").to_str().unwrap()], &mock.base_url, &[]);
    assert_eq!(out2.status.code(), Some(0), "分享文案抽 URL 应退 0: {}", String::from_utf8_lossy(&out2.stderr));
    {
        let bs = bodies.lock().unwrap();
        let v: serde_json::Value = serde_json::from_str(&bs[1]).unwrap();
        assert_eq!(v["source_note_id"], "68abc123");
        assert_eq!(v["xsec_token"], "tok9", "分享文案里的 URL token 优先");
        assert_eq!(v["xsec_source"], "pc_feed", "URL token 配 URL source");
    }
    // xhslink.com 短链拒绝：非法/不支持 URL 退 2（或按非法规则退 2）0 新请求
    let before = bodies.lock().unwrap().len();
    let out3 = run_fetch_env(&home, &["--note", "https://xhslink.com/a/abc"], &mock.base_url, &[]);
    assert_ne!(out3.status.code(), Some(0), "xhslink 短链不应直接发 feed");
    assert!(bodies.lock().unwrap().len() == before);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn fix2_fetch_dir_branches_via_dir_flag() {
    let home = tmp_home("fetch-dir-flag");
    write_valid_cookies(&home);
    let feeds = vec![
        xhs_cli::api::SearchRow { id: "dirnote001".into(), share: "tokA".into(), title: "甲".into(), ..Default::default() },
        xhs_cli::api::SearchRow { id: "dirnote002".into(), share: "tokB".into(), title: "乙".into(), ..Default::default() },
    ];
    let good_dir = home.join("feeds-dir");
    std::fs::create_dir_all(&good_dir).unwrap();
    std::fs::write(good_dir.join("feeds.json"), serde_json::to_string(&feeds).unwrap()).unwrap();

    let feed_bodies = Arc::new(Mutex::new(Vec::<String>::new()));
    let fb2 = Arc::clone(&feed_bodies);
    let mock = spawn_raw_mock(move |_m, path, b| {
        if path.starts_with("/api/sns/web/v2/user/me") { return (200, vec![], user_me_body()); }
        if path.starts_with("/api/sns/web/v1/feed") {
            fb2.lock().unwrap().push(b.to_string());
            return (200, vec![], w6_feed_body("dirnote001"));
        }
        (200, vec![], "{\"success\":true,\"data\":{}}".to_string())
    });

    // ① --note + --dir -> 2, 0 网络
    let b0 = feed_bodies.lock().unwrap().len();
    let out1 = run_fetch_env(&home, &["--note", "dirnote001", "--dir", good_dir.to_str().unwrap()], &mock.base_url, &[]);
    assert_eq!(out1.status.code(), Some(2), "--note + --dir 应退 2: {}", String::from_utf8_lossy(&out1.stderr));
    assert!(String::from_utf8_lossy(&out1.stderr).contains("仅用于"));

    // ③ 1 位置目录 + --dir -> 2, 0 网络
    let out2 = run_fetch_env(&home, &[good_dir.to_str().unwrap(), "--dir", good_dir.to_str().unwrap(), "--picks", "1"], &mock.base_url, &[]);
    assert_eq!(out2.status.code(), Some(2), "位置参数目录 + --dir 应退 2: {}", String::from_utf8_lossy(&out2.stderr));
    assert!(String::from_utf8_lossy(&out2.stderr).contains("同时传入"));

    // ④ 0 位置参数且无 --dir -> 2，stderr 含完整用法
    let out3 = run_fetch_env(&home, &[], &mock.base_url, &[]);
    assert_eq!(out3.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out3.stderr).contains("用法: xhs-cli fetch <目录> --picks 1,3,5 （或 xhs-cli fetch --dir <目录> --picks 1,3,5）"), "stderr={}", String::from_utf8_lossy(&out3.stderr));

    // --dir 不存在/是文件 -> build_session 前退 1，0 网络
    let out4 = run_fetch_env(&home, &["--dir", home.join("missing").to_str().unwrap(), "--picks", "1"], &mock.base_url, &[]);
    assert_eq!(out4.status.code(), Some(1), "--dir 不存在应退 1: {}", String::from_utf8_lossy(&out4.stderr));
    let not_dir_file = home.join("plain.txt");
    std::fs::write(&not_dir_file, b"x").unwrap();
    let out5 = run_fetch_env(&home, &["--dir", not_dir_file.to_str().unwrap(), "--picks", "1"], &mock.base_url, &[]);
    assert_eq!(out5.status.code(), Some(1), "--dir 是文件应退 1");
    assert!(feed_bodies.lock().unwrap().len() == b0, "预检失败不得发 feed 请求");

    // ② 0 位置参数 + 非空 --dir + --picks 1 -> 正常拉取退 0
    let out6 = run_fetch_env(&home, &["--dir", good_dir.to_str().unwrap(), "--picks", "1"], &mock.base_url, &[]);
    assert_eq!(out6.status.code(), Some(0), "--dir 正常模式应退 0: stderr={}", String::from_utf8_lossy(&out6.stderr));
    assert!(feed_bodies.lock().unwrap().len() > b0, "--dir 模式应发出 feed 请求");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn fix2_html_hd_images_and_http_429_406_risk() {
    let home = tmp_home("html-hd-risk");
    write_valid_cookies(&home);
    let initial = r#"<html><script>window.__INITIAL_STATE__ = {"note":{"noteDetailMap":{"68abc123":{"note":{"noteId":"68abc123","title":"HTML高清","desc":"正文","type":"normal","user":{"nickname":"作者"},"interactInfo":{"likedCount":"7"},"imageList":[{"urlDefault":"https://img.example/dft.webp","infoList":[{"imageScene":"WB_PRV","url":"https://img.example/hd.webp"}]},{"url_default":"https://img.example/dft2.webp","info_list":[{"image_scene":"WB_PRV","url":"https://img.example/hd2.webp"}]}]}}}}};</script></html>"#;
    let mock = spawn_raw_mock(move |_m, path, _b| {
        if path.starts_with("/api/sns/web/v2/user/me") { return (200, vec![], user_me_body()); }
        if path.starts_with("/api/sns/web/v1/feed") { return (200, vec![], "{\"success\":false,\"code\":300031,\"msg\":\"不可浏览\"}".to_string()); }
        if path.starts_with("/explore/status429") { return (429, vec![], "Too Many Requests".to_string()); }
        if path.starts_with("/explore/status406") { return (406, vec![], "Not Acceptable".to_string()); }
        (200, vec![], initial.to_string())
    });
    let ok_dir = home.join("html-hd-out");
    let ok = run_fetch_env(&home, &["--note", "https://www.xiaohongshu.com/explore/68abc123?xsec_token=T", "--html", "--out", ok_dir.to_str().unwrap()], &mock.base_url, &[]);
    assert_eq!(ok.status.code(), Some(0), "stderr={}", String::from_utf8_lossy(&ok.stderr));
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(ok_dir.join("note.json")).unwrap()).unwrap();
    let hd = v["note"]["image_hd_urls"].as_array().expect("image_hd_urls 应非空");
    let hd_strs: Vec<&str> = hd.iter().filter_map(|x| x.as_str()).collect();
    assert!(hd_strs.contains(&"https://img.example/hd.webp"), "infoList WB_PRV 应保留: {hd_strs:?}");
    assert!(hd_strs.contains(&"https://img.example/hd2.webp"), "info_list WB_PRV 应保留: {hd_strs:?}");

    for st in ["status429", "status406"] {
        let before = mock.requests.lock().unwrap().len();
        let url = format!("https://www.xiaohongshu.com/explore/{st}?xsec_token=T");
        let out = run_fetch_env(&home, &["--note", &url, "--html"], &mock.base_url, &[]);
        assert_eq!(out.status.code(), Some(5), "HTTP 429/406 应判风控退 5 ({st}): stderr={}", String::from_utf8_lossy(&out.stderr));
        let reqs = mock.requests.lock().unwrap();
        assert!(reqs.len() > before, "应发出 HTML 请求");
    }

    // 多目标批量 --html：首个遇 429 止损退 5，后续目标不再发请求
    let before = mock.requests.lock().unwrap().len();
    let out = run_fetch_env(
        &home,
        &["--note", "https://www.xiaohongshu.com/explore/status429?xsec_token=T", "--note", "https://www.xiaohongshu.com/explore/68abc123?xsec_token=T", "--html"],
        &mock.base_url,
        &[],
    );
    assert_eq!(out.status.code(), Some(5), "多目标 429 止损退 5");
    let after = mock.requests.lock().unwrap().len();
    let reqs = mock.requests.lock().unwrap();
    let explore_hits: Vec<_> = reqs[before..after].iter().filter(|(_, p)| p.starts_with("/explore/")).collect();
    assert_eq!(explore_hits.len(), 1, "429 止损后不得请求第二个目标: {explore_hits:?}");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn fix2_write_note_artifacts_default_account_tag_and_error_sanitize() {
    let home = tmp_home("default-tag");
    let dir = home.join("art");
    let note = w6_note();
    let comments = vec![w6_comment()];
    let (jp, _) = xhs_cli::cli::write_note_artifacts(&dir, "68abc123", &note, &comments, &[], &[]).unwrap();
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(jp).unwrap()).unwrap();
    assert_eq!(v["account_tag"], "default", "公开 write_note_artifacts 空 tag 兜底为 default");
    let _ = std::fs::remove_dir_all(&home);
}


#[test]
fn fix2_format_api_error_brief_strips_control_and_verify_uuid() {
    let e = xhs_cli::error::ApiError {
        kind: xhs_cli::error::ErrorKind::RiskBlocked,
        code: Some(461),
        message: "触发\u{1b}[31m风控\u{1b}[0m\n第二行\u{202e}尾".to_string(),
        verify_type: Some("60\u{7}".to_string()),
        verify_uuid: Some("LONG-SECRET-VERIFY-UUID-1234567890".to_string()),
    };
    let brief = xhs_cli::cli::format_api_error_brief(&e);
    assert!(brief.contains("触发风控") || brief.contains("触发 风控") || (brief.contains("触发") && brief.contains("风控")), "ANSI 应剥离: {brief:?}");
    assert!(brief.contains("verify_type=60"), "verify_type 保留: {brief}");
    assert!(!brief.contains("verify_uuid"), "不得拼接 verify_uuid: {brief}");
    assert!(!brief.contains("LONG-SECRET"), "不得泄漏 verify_uuid 值: {brief}");
    assert!(!brief.contains('\n') && !brief.contains('\u{1b}') && !brief.contains('\u{202e}') && !brief.contains('\u{7}'), "brief 必须为单行无控制符: {brief:?}");
}


#[test]
fn fix2_row_line_sanitizes_terminal_control_in_title() {
    let mut r = xhs_cli::api::SearchRow {
        id: "abc123".into(), share: "tk".into(), title: "正常\u{1b}[31m红字\u{1b}[0m\n换行\u{202e}尾".into(),
        user: "u".into(), r#type: "normal".into(), liked: 735, collected: 558, comments: 64, images: 5,
        ..Default::default()
    };
    let line = xhs_cli::output::row_line(1, &r);
    assert!(line.starts_with("[1] 收藏  558 · 赞  735 · 评  64 · 图  5 | 正常"), "前缀格式不动: {line}");
    assert!(line.contains("红字") && line.contains("尾"), "正文汉字保留: {line}");
    assert!(!line.contains('\u{1b}') && !line.contains('\n') && !line.contains('\u{202e}'), "row_line 不得含控制符/Bidi/换行: {line:?}");
    r.title = "\u{1b}[31m\u{1b}[0m".to_string();
    assert!(xhs_cli::output::row_line(2, &r).ends_with("| (无标题)"), "清洗后为空的标题应回退占位符");
}

// ===================== Task 9: fetch 评论与图片硬化 =====================

#[test]
fn t9_comment_images_alone_does_not_download_note_images() {
    let home = tmp_home("t9-ci-only");
    write_valid_cookies(&home);
    let img_mock = spawn_image_mock();
    let note_a = format!("{}/note-a.webp", img_mock.base_url);
    let note_b = format!("{}/note-b.webp", img_mock.base_url);
    let comment_img = format!("{}/comment-1.webp", img_mock.base_url);
    let images_for_feed = vec![note_a, note_b];
    let comment_for_page = comment_img.clone();
    let mock = spawn_raw_mock(move |_m, path, _b| {
        if path.starts_with("/api/sns/web/v2/user/me") { return (200, vec![], user_me_body()); }
        if path.starts_with("/api/sns/web/v1/feed") { return (200, vec![], feed_ok_json("68abc123", "带图标题", &images_for_feed)); }
        if path.starts_with("/api/sns/web/v2/comment/page") {
            return (200, vec![], serde_json::json!({
                "success": true, "code": 0,
                "data": {"has_more": false, "cursor": "", "comments": [{
                    "id": "c1", "content": "晒图评论", "like_count": 1,
                    "user_info": {"nickname": "甲"},
                    "images": [comment_for_page]
                }]}
            }).to_string());
        }
        (200, vec![], "{\"success\":true,\"data\":{}}".into())
    });
    let out_dir = home.join("out");
    let out = run_fetch_env(
        &home,
        &["--note", "https://www.xiaohongshu.com/explore/68abc123?xsec_token=T", "--comment-images", "--json", "--out", out_dir.to_str().unwrap()],
        &mock.base_url,
        &[],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stdout={stdout} stderr={stderr}");
    assert!(out_dir.join("comment_images_manifest.json").is_file(), "--comment-images 应写清单: stdout={stdout} stderr={stderr}");
    assert!(out_dir.join("comment_images").is_dir(), "应创建评论图目录");
    assert!(!out_dir.join("images_manifest.json").exists(), "未传 --images 不得写正文图清单");
    assert!(!out_dir.join("images").exists(), "未传 --images 不得创建正文图目录");
    // 正文 2 张图 0 请求，仅评论图 1 次请求。
    let img_reqs = img_mock.user_agents.lock().unwrap().len();
    assert_eq!(img_reqs, 1, "只应下载 1 张评论图且正文图 0 请求，实际图片请求数={img_reqs}");
    let v: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap_or_else(|e| panic!("stdout 应为 JSON ({e}): {stdout}"));
    assert!(v.get("truncated_by_budget").is_none(), "第一页 plan 恰好打满预算但自然结束不应误报 truncated: {v}");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn t9_comment_budget_never_exceeded_with_mixed_failures() {
    let home = tmp_home("t9-budget");
    write_valid_cookies(&home);
    let sub_counter = Arc::new(AtomicUsize::new(0));
    let sub_counter2 = Arc::clone(&sub_counter);
    let mock = spawn_raw_mock(move |_m, path, _b| {
        if path.starts_with("/api/sns/web/v2/user/me") { return (200, vec![], user_me_body()); }
        if path.starts_with("/api/sns/web/v1/feed") { return (200, vec![], w6_feed_body("68abc123")); }
        if path.starts_with("/api/sns/web/v2/comment/page") {
            let rows: Vec<_> = (0..60).map(|i| serde_json::json!({
                "id": format!("r{i}"), "content": "根", "sub_comment_has_more": true,
                "sub_comment_cursor": "c0", "user_info": {"nickname": "u", "user_id": format!("u{i}")}
            })).collect();
            return (200, vec![], serde_json::json!({"success": true, "data": {"has_more": false, "comments": rows}}).to_string());
        }
        if path.starts_with("/api/sns/web/v2/comment/sub/page") {
            let n = sub_counter2.fetch_add(1, Ordering::SeqCst) + 1;
            if n <= 30 {
                return (500, vec![], "{\"success\":false,\"code\":500000,\"msg\":\"mock 普通失败\"}".into());
            }
            let cur = path.split("cursor=").nth(1).and_then(|s| s.split('&').next()).unwrap_or("");
            let num: usize = cur.trim_start_matches('c').parse().unwrap_or(0);
            return (200, vec![], serde_json::json!({
                "success": true, "code": 0,
                "data": {"has_more": true, "cursor": format!("c{}", num + 1), "comments": []}
            }).to_string());
        }
        (200, vec![], "{\"success\":true,\"data\":{}}".into())
    });
    let out_dir = home.join("out");
    let out = run_fetch_env(
        &home,
        &["--note", "https://www.xiaohongshu.com/explore/68abc123?xsec_token=T", "--full-comments", "--json", "--out", out_dir.to_str().unwrap()],
        &mock.base_url,
        &[],
    );
    let code = out.status.code();
    assert!(matches!(code, Some(0) | Some(1)), "普通 500 失败不得退 3/5，实际 {code:?}: stderr={}", String::from_utf8_lossy(&out.stderr));
    assert!(out_dir.join("note.json").is_file(), "正常落盘 note.json");
    let server_total = mock.requests.lock().unwrap()
        .iter()
        .filter(|(_, p)| p.starts_with("/api/sns/web/v2/comment/"))
        .count();
    assert!(server_total <= 200, "服务端实收评论请求总数不得突破 max_total_requests=200，实际 {server_total}");
    assert!(server_total >= 199, "测试应真实逼近预算上限以验证计数，实际 {server_total}");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn t9_sub_comments_preview_and_page_dedup_and_num_30() {
    let home = tmp_home("t9-dedup-num30");
    write_valid_cookies(&home);
    let mock = spawn_raw_mock(|_m, path, _b| {
        if path.starts_with("/api/sns/web/v2/user/me") { return (200, vec![], user_me_body()); }
        if path.starts_with("/api/sns/web/v1/feed") { return (200, vec![], w6_feed_body("68abc123")); }
        if path.starts_with("/api/sns/web/v2/comment/page") {
            return (200, vec![], serde_json::json!({
                "success": true, "code": 0,
                "data": {"has_more": false, "comments": [{
                    "id": "r1", "content": "根评论", "like_count": 1, "user_info": {"nickname": "甲"},
                    "sub_comment_has_more": true, "sub_comment_cursor": "cur1",
                    "sub_comments": [{"id": "s1", "content": "预览", "user_info": {"nickname": "u1"}}]
                }]}
            }).to_string());
        }
        if path.starts_with("/api/sns/web/v2/comment/sub/page") {
            return (200, vec![], serde_json::json!({
                "success": true, "code": 0,
                "data": {"has_more": false, "comments": [
                    {"id": "s1", "content": "预览", "user_info": {"nickname": "u1"}},
                    {"id": "s2", "content": "第二页", "user_info": {"nickname": "u2"}}
                ]}
            }).to_string());
        }
        (200, vec![], "{\"success\":true,\"data\":{}}".into())
    });
    let out_dir = home.join("out");
    let out = run_fetch_env(
        &home,
        &["--note", "https://www.xiaohongshu.com/explore/68abc123?xsec_token=T", "--replies", "--out", out_dir.to_str().unwrap(), "--json"],
        &mock.base_url,
        &[],
    );
    assert_eq!(out.status.code(), Some(0), "stderr={}", String::from_utf8_lossy(&out.stderr));
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(out_dir.join("note.json")).unwrap()).unwrap();
    let sub = &v["comments"][0]["sub"];
    let s1_count = sub.as_array().unwrap().iter().filter(|x| x["id"] == "s1").count();
    assert_eq!(s1_count, 1, "预览与分页重复的 s1 应去重为 1 条: {sub}");
    assert!(sub.as_array().unwrap().iter().any(|x| x["id"] == "s2"), "分页新子评论 s2 应保留");
    let sub_reqs: Vec<String> = mock.requests.lock().unwrap().iter().filter(|(_, p)| p.starts_with("/api/sns/web/v2/comment/sub/page")).map(|(_, p)| p.clone()).collect();
    assert_eq!(sub_reqs.len(), 1, "应实际发起 1 次 sub/page 请求: {sub_reqs:?}");
    assert!(sub_reqs[0].contains("num=30"), "sub/page 请求必须带 num=30: {}", sub_reqs[0]);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn t9_note_gap_override_pure_logic() {
    use xhs_cli::cli::note_gap_override_ms;
    assert_eq!(note_gap_override_ms(Some("0"), None), Some(0));
    assert_eq!(note_gap_override_ms(None, Some("0")), Some(0));
    assert_eq!(note_gap_override_ms(Some("120"), Some("0")), Some(120));
    assert_eq!(note_gap_override_ms(None, Some("1500")), None);
    assert_eq!(note_gap_override_ms(Some("bad"), None), None);
}

#[test]
fn t9_comment_images_limit_and_failures_in_json_and_md_warnings() {
    // 评论图 URL 会被 extract_comment_image_urls 归一为 https://，本地 mock 为明文 HTTP；
    // 生产代码的 fetch_image 支持 XHS_IMAGE_BASE_URL_OVERRIDE 把图片请求的 scheme+host 重写到 mock 基址
    // （保留 path），使 CLI 端到端测试能离线命中本地 mock 并走真实下载/失败分支。
    let base_manifest_keys = |v: &serde_json::Value| -> std::collections::BTreeSet<String> {
        v.as_object().unwrap().keys().cloned().collect()
    };
    let home = tmp_home("t9-ci-limit");
    write_valid_cookies(&home);

    // ---------- A) 35 张不同评论图，前 30 个路径返回合法 webp ----------
    let img_ok = spawn_image_mock();
    let ok_base = img_ok.base_url.clone();
    let ok_urls: Vec<String> = (0..35).map(|i| format!("https://tiny-cdn.test/m{i}.webp")).collect();
    let mock_a = spawn_raw_mock(move |_m, path, _b| {
        if path.starts_with("/api/sns/web/v2/user/me") { return (200, vec![], user_me_body()); }
        if path.starts_with("/api/sns/web/v1/feed") { return (200, vec![], w6_feed_body("68abc123")); }
        if path.starts_with("/api/sns/web/v2/comment/page") {
            return (200, vec![], serde_json::json!({
                "success": true, "code": 0,
                "data": {"has_more": false, "comments": [{
                    "id": "c1", "content": "35 张图", "like_count": 1, "user_info": {"nickname": "甲"},
                    "images": ok_urls
                }]}
            }).to_string());
        }
        (200, vec![], "{\"success\":true,\"data\":{}}".into())
    });
    let out_a = home.join("out-limit");
    let r_a = run_fetch_env(
        &home,
        &["--note", "https://www.xiaohongshu.com/explore/68abc123?xsec_token=T", "--comment-images", "--json", "--out", out_a.to_str().unwrap()],
        &mock_a.base_url,
        &[("XHS_IMAGE_BASE_URL_OVERRIDE", ok_base.as_str())],
    );
    let stderr_a = String::from_utf8_lossy(&r_a.stderr);
    assert_eq!(r_a.status.code(), Some(0), "退出码应为 0: stderr={stderr_a}");
    let stdout_a = String::from_utf8_lossy(&r_a.stdout);
    let va: serde_json::Value = serde_json::from_str(stdout_a.trim()).unwrap_or_else(|e| panic!("stdout JSON ({e}): {stdout_a}"));
    let warns_a: Vec<String> = va["warnings"].as_array().expect("warnings 数组").iter().filter_map(|x| x.as_str().map(str::to_string)).collect();
    assert!(warns_a.iter().any(|w| w.contains("已达单次上限 30 张")), "35 张应报上限提示: {warns_a:?}");
    assert!(warns_a.iter().any(|w| w.contains("其余 5 张仅保留链接")), "应报超出 5 张仅保留链接: {warns_a:?}");
    assert!(!warns_a.iter().any(|w| w.contains("未保存")), "超配额不计入 failed，不得报未保存: {warns_a:?}");
    let img_reqs = img_ok.user_agents.lock().unwrap().len();
    assert_eq!(img_reqs, 30, "图片 GET 请求总数应为 30（前 30 张），实际 {img_reqs}");
    let manifest_a: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(out_a.join("comment_images_manifest.json")).expect("应写评论图清单"),
    ).unwrap();
    let arr_a = manifest_a.as_array().expect("清单顶层是数组");
    assert_eq!(arr_a.len(), 35, "清单应含 35 条（超配额项仍保留）");
    assert_eq!(arr_a[29]["saved"], true, "第 30 张应保存成功: {}", arr_a[29]);
    assert_eq!(arr_a[30]["saved"], false, "第 31 张超配额仅保留链接");
    assert!(arr_a[30]["path"].is_null(), "超配额项 path 为 null");
    assert_eq!(arr_a[30]["url"], "https://tiny-cdn.test/m30.webp", "清单 URL 写原始脱敏 URL，不写 mock 基址");
    let md_a = std::fs::read_to_string(out_a.join("笔记.md")).unwrap();
    assert!(md_a.contains("已达单次上限 30 张"), "笔记.md 抓取警告段应含上限提示: {md_a}");

    // ---------- B) 前 30 张评论图路径返回 404 ----------
    let bad_base_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let bad_base_addr = bad_base_listener.local_addr().unwrap();
    let stop_b = Arc::new(AtomicBool::new(false));
    let stop_b2 = stop_b.clone();
    let bad_handle = std::thread::spawn(move || {
        bad_base_listener.set_nonblocking(true).unwrap();
        while !stop_b2.load(Ordering::SeqCst) {
            match bad_base_listener.accept() {
                Ok((mut stream, _)) => {
                    stream.set_nonblocking(false).ok();
                    stream.set_read_timeout(Some(Duration::from_secs(3))).ok();
                    let mut buf = [0u8; 2048];
                    let _ = stream.read(&mut buf);
                    let head = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.flush();
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(5)),
                Err(_) => break,
            }
        }
    });
    let bad_base = format!("http://{bad_base_addr}");
    let bad_urls: Vec<String> = (0..30).map(|i| format!("https://tiny-cdn.test/bad{i}.webp")).collect();
    let mock_b = spawn_raw_mock(move |_m, path, _b| {
        if path.starts_with("/api/sns/web/v2/user/me") { return (200, vec![], user_me_body()); }
        if path.starts_with("/api/sns/web/v1/feed") { return (200, vec![], w6_feed_body("68abc123")); }
        if path.starts_with("/api/sns/web/v2/comment/page") {
            return (200, vec![], serde_json::json!({
                "success": true, "code": 0,
                "data": {"has_more": false, "comments": [{
                    "id": "c1", "content": "坏图", "like_count": 1, "user_info": {"nickname": "甲"},
                    "images": bad_urls
                }]}
            }).to_string());
        }
        (200, vec![], "{\"success\":true,\"data\":{}}".into())
    });
    let out_b = home.join("out-bad");
    let r_b = run_fetch_env(
        &home,
        &["--note", "https://www.xiaohongshu.com/explore/68abc123?xsec_token=T", "--comment-images", "--json", "--out", out_b.to_str().unwrap()],
        &mock_b.base_url,
        &[("XHS_IMAGE_BASE_URL_OVERRIDE", bad_base.as_str())],
    );
    let stderr_b = String::from_utf8_lossy(&r_b.stderr);
    assert_eq!(r_b.status.code(), Some(0), "评论图失败不改退出码: stderr={stderr_b}");
    let stdout_b = String::from_utf8_lossy(&r_b.stdout);
    let vb: serde_json::Value = serde_json::from_str(stdout_b.trim()).unwrap_or_else(|e| panic!("stdout JSON ({e}): {stdout_b}"));
    let warns_b: Vec<String> = vb["warnings"].as_array().expect("warnings 数组").iter().filter_map(|x| x.as_str().map(str::to_string)).collect();
    assert!(warns_b.iter().any(|w| w.contains("未保存")), "30 张 404 应报未保存: {warns_b:?}");
    assert!(warns_b.iter().any(|w| w.contains("有 30 张评论图片未保存")), "应为 30 张未保存: {warns_b:?}");
    let md_b = std::fs::read_to_string(out_b.join("笔记.md")).unwrap();
    assert!(md_b.contains("未保存"), "笔记.md 抓取警告段应含未保存: {md_b}");
    let nj: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(out_b.join("note.json")).unwrap()).unwrap();
    let keys = base_manifest_keys(&nj);
    let expect: std::collections::BTreeSet<String> = ["account_tag", "comments", "fetched_at_ms", "note", "note_id"].into_iter().map(str::to_string).collect();
    assert_eq!(keys, expect, "note.json 顶层严格 5 键: {nj}");
    stop_b.store(true, Ordering::SeqCst);
    let _ = bad_handle.join();
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn t9_fetch_ordinal_precheck_still_zero_network_on_bad_ordinal() {
    let home = tmp_home("t9-ord-bad");
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(home.join("bin")).unwrap();
    save_fetch_ordinal_rows(&home, &[fetch_ordinal_row("6500000000000000ff00aa01", "tokA1")]);
    let mock = spawn_routed_mock();
    let out = run_fetch_env(&home, &["--note", "5", "--json"], &mock.base_url, &[]);
    assert_eq!(out.status.code(), Some(1), "序号 5 超出快照长度应退 1: stderr={}", String::from_utf8_lossy(&out.stderr));
    let so = String::from_utf8_lossy(&out.stdout);
    let v: serde_json::Value = serde_json::from_str(so.trim()).unwrap_or_else(|e| panic!("--json stdout 应为错误 JSON ({e}): {so}"));
    assert_eq!(v["ok"], false, "v={v}");
    let feed_reqs = mock.requests.lock().unwrap().iter().filter(|(_, p)| p.starts_with("/api/sns/web/v1/feed")).count();
    assert_eq!(feed_reqs, 0, "序号展开失败不得发 /feed 请求");
    assert_eq!(mock.conns.load(Ordering::SeqCst), 0, "序号展开失败总连接数必须为 0");
    let _ = std::fs::remove_dir_all(&home);
}

/// Spec §6 属性测试：固定种子 XorShift64。
struct PropXorShift(u64);

impl PropXorShift {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }
}

#[derive(Clone, Copy)]
enum CommentRespSpec {
    Ok { has_more: bool, sub_more: bool },
    Http500,
    Biz500,
}

fn comment_budget_scripts() -> Vec<Vec<CommentRespSpec>> {
    let mut rng = PropXorShift(0x2027_0102_5A5A_1234);
    let mut scripts = Vec::new();
    for _ in 0..50 {
        let mut script = Vec::with_capacity(300);
        for _ in 0..300 {
            // 普通失败主要注入 sub/page（40% 失败），只 break 子循环不终止一级分页。
            let spec = if rng.below(10) < 6 {
                CommentRespSpec::Ok { has_more: rng.below(3) != 0, sub_more: true }
            } else if rng.below(2) == 0 {
                CommentRespSpec::Http500
            } else {
                CommentRespSpec::Biz500
            };
            script.push(spec);
        }
        scripts.push(script);
    }
    scripts
}

fn render_sub_script_resp(spec: CommentRespSpec, seq: usize) -> (u16, Vec<(String, String)>, String) {
    match spec {
        CommentRespSpec::Http500 => (
            500,
            vec![],
            "{\"success\":false,\"code\":500000,\"msg\":\"mock http 500\"}".to_string(),
        ),
        CommentRespSpec::Biz500 => (
            200,
            vec![],
            "{\"success\":false,\"code\":500,\"msg\":\"mock biz 500\"}".to_string(),
        ),
        CommentRespSpec::Ok { has_more, sub_more } => (
            200,
            vec![],
            serde_json::json!({
                "success": true,
                "code": 0,
                "data": {
                    "has_more": has_more && sub_more,
                    "cursor": format!("sc{seq}"),
                    "comments": [{"id": format!("sub{seq}"), "content": "子评论"}]
                }
            })
            .to_string(),
        ),
    }
}

/// 一级 page 始终稳定推进（每页 20 个带楼中楼的 root 且 has_more=true，cursor 持续前进），
/// 使一级分页不会普通失败 break 或因 has_more=false 提前自然终止。
fn render_root_page_ok(seq: usize) -> (u16, Vec<(String, String)>, String) {
    let page_idx = seq / 20;
    let rows: Vec<_> = (0..20)
        .map(|i| {
            let k = page_idx * 20 + i;
            serde_json::json!({
                "id": format!("r{k}"),
                "content": format!("根评论{k}"),
                "sub_comment_has_more": true,
                "sub_comment_cursor": "sc0",
                "user_info": {"nickname": "u", "user_id": format!("u{k}")}
            })
        })
        .collect();
    (
        200,
        vec![],
        serde_json::json!({
            "success": true,
            "code": 0,
            "data": {"has_more": true, "cursor": format!("page{page_idx}"), "comments": rows}
        })
        .to_string(),
    )
}

/// 单跑一个 (case, flag) 组合：服务端用原子计数器记录实际收到的 page / sub/page 请求总数，返回 total。
fn run_one_comment_budget_case(
    case: usize,
    script: Vec<CommentRespSpec>,
    flag: &str,
    budget: usize,
) -> usize {
    let home = tmp_home(&format!("prop-budget-{case}-{}", if budget == 40 { "r" } else { "f" }));
    write_valid_cookies(&home);
    let comment_hits = Arc::new(AtomicUsize::new(0));
    let hits2 = Arc::clone(&comment_hits);
    let mock = spawn_raw_mock(move |_m, path, _b| {
        if path.starts_with("/api/sns/web/v2/user/me") {
            return (200, vec![], user_me_body());
        }
        if path.starts_with("/api/sns/web/v1/feed") {
            return (200, vec![], w6_feed_body("68abc123"));
        }
        // 注意匹配顺序：sub/page 与 page 都以 /comment/page? 前缀区分。
        if path.starts_with("/api/sns/web/v2/comment/sub/page") {
            let idx = hits2.fetch_add(1, Ordering::SeqCst) as usize;
            let spec = script.get(idx).copied().unwrap_or(CommentRespSpec::Http500);
            return render_sub_script_resp(spec, idx);
        }
        if path.starts_with("/api/sns/web/v2/comment/page") {
            let idx = hits2.fetch_add(1, Ordering::SeqCst) as usize;
            return render_root_page_ok(idx);
        }
        (200, vec![], "{\"success\":true,\"data\":{}}".into())
    });
    let out_dir = home.join("out");
    let mut args = vec![
        "--note".to_string(),
        "https://www.xiaohongshu.com/explore/68abc123?xsec_token=ABxyz".to_string(),
        flag.to_string(),
        "--json".to_string(),
        "--out".to_string(),
        out_dir.to_str().unwrap().to_string(),
    ];
    // --replies 默认 max_sub_roots=3，子请求最多 9 次打不到预算 40；显式给 max-roots 20 提高子级抓取深度，预算仍 40。
    if flag == "--replies" {
        args.push("--max-roots".to_string());
        args.push("20".to_string());
    }
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let out = run_fetch_env(
        &home,
        &arg_refs,
        &mock.base_url,
        &[
            ("XHS_COMMENT_DELAY_MS", "0"),
            ("XHS_FETCH_NOTE_GAP_MS", "0"),
            ("XHS_SEARCH_PAGE_GAP_MS", "0"),
            ("XHS_SEARCH_KEYWORD_GAP_MS", "0"),
        ],
    );
    std::thread::sleep(Duration::from_millis(50));
    let total = comment_hits.load(Ordering::SeqCst);
    let code = out.status.code();
    assert!(
        matches!(code, Some(0) | Some(1)),
        "case {case} {flag}: 普通失败不得退风控/登录码 3/5，实际 {code:?}, stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        total <= budget,
        "case {case} {flag}: 服务端实收评论请求 {total} 超过预算 {budget}"
    );
    let _ = std::fs::remove_dir_all(&home);
    total
}

#[test]
fn prop_comment_http_total_budget_50_scripts_parallel() {
    let started = std::time::Instant::now();
    let scripts = comment_budget_scripts();
    assert_eq!(scripts.len(), 50);

    // 25 组 --replies (max_total_requests=40) + 25 组 --full-comments (max_total_requests=200)。
    let mut jobs: Vec<(usize, Vec<CommentRespSpec>, &'static str, usize)> = Vec::new();
    for (i, s) in scripts.into_iter().enumerate() {
        if i < 25 {
            jobs.push((i, s, "--replies", 40));
        } else {
            jobs.push((i, s, "--full-comments", 200));
        }
    }

    // 固定 8 个 worker 并行执行 CLI 子进程，避免 50 个进程同时 spawn 造成资源尖峰。
    let queue = Arc::new(Mutex::new(std::collections::VecDeque::from(jobs)));
    let totals = Arc::new(Mutex::new(Vec::<(usize, usize, &'static str, usize)>::new()));
    let mut handles = Vec::new();
    for _ in 0..8 {
        let q = Arc::clone(&queue);
        let totals_c = Arc::clone(&totals);
        handles.push(std::thread::spawn(move || {
            loop {
                let job = { q.lock().unwrap().pop_front() };
                match job {
                    Some((case, script, flag, budget)) => {
                        let total = run_one_comment_budget_case(case, script, flag, budget);
                        totals_c.lock().unwrap().push((case, total, flag, budget));
                    }
                    None => break,
                }
            }
        }));
    }
    for h in handles {
        h.join().expect("budget worker panicked");
    }
    let mut rows = totals.lock().unwrap().clone();
    rows.sort_by_key(|r| r.0);
    let replies_totals: Vec<usize> = rows.iter().filter(|r| r.3 == 40).map(|r| r.1).collect();
    let full_totals: Vec<usize> = rows.iter().filter(|r| r.3 == 200).map(|r| r.1).collect();
    let hit_budget = rows.iter().filter(|r| r.1 == r.3).count();
    eprintln!(
        "prop_comment_http_total_budget_50_scripts_parallel replies={replies_totals:?} full={full_totals:?} hit_budget={hit_budget} elapsed={:?}",
        started.elapsed()
    );
    assert!(hit_budget >= 5, "至少应有 5 组实际打满预算以防测试空转，实际 hit_budget={hit_budget}");
    assert!(started.elapsed().as_secs() < 240, "50 组预算测试耗时 {:?} 超过 240s", started.elapsed());
}

#[test]
fn comment_risk_461_and_300013_stop_immediately_no_further_comment_requests() {
    for mode in ["http_461", "biz_300013"] {
        let home = tmp_home(&format!("risk-stop-{mode}"));
        write_valid_cookies(&home);
        let comment_total = Arc::new(AtomicUsize::new(0));
        let hits_at_risk = Arc::new(AtomicUsize::new(usize::MAX));
        let total_c = Arc::clone(&comment_total);
        let risk_c = Arc::clone(&hits_at_risk);
        let mock = spawn_raw_mock(move |_m, path, _b| {
            if path.starts_with("/api/sns/web/v2/user/me") {
                return (200, vec![], user_me_body());
            }
            if path.starts_with("/api/sns/web/v1/feed") {
                return (200, vec![], w6_feed_body("68abc123"));
            }
            if path.starts_with("/api/sns/web/v2/comment/sub/page") {
                let n = total_c.fetch_add(1, Ordering::SeqCst) + 1;
                return (
                    200,
                    vec![],
                    serde_json::json!({
                        "success": true, "code": 0,
                        "data": {"has_more": false, "cursor": format!("sc{n}"), "comments": [{"id": format!("sub{n}"), "content": "子评"}]}
                    })
                    .to_string(),
                );
            }
            if path.starts_with("/api/sns/web/v2/comment/page") {
                let n = total_c.fetch_add(1, Ordering::SeqCst) + 1;
                let cursor = path
                    .split("cursor=")
                    .nth(1)
                    .and_then(|s| s.split('&').next())
                    .unwrap_or("");
                if cursor.is_empty() {
                    // 第一页正常返回 2 条带子评论的根评论，诱导后续 sub/page 请求。
                    let rows: Vec<_> = (0..2)
                        .map(|i| {
                            serde_json::json!({
                                "id": format!("root{i}"),
                                "content": "根评论",
                                "sub_comment_has_more": true,
                                "sub_comment_cursor": "sc0",
                                "user_info": {"nickname": "u", "user_id": format!("u{i}")}
                            })
                        })
                        .collect();
                    return (
                        200,
                        vec![],
                        serde_json::json!({
                            "success": true, "code": 0,
                            "data": {"has_more": true, "cursor": "page2", "comments": rows}
                        })
                        .to_string(),
                    );
                }
                // 首次返回风控响应时，冻结当时的累计评论请求数（含本次）。
                let _ = risk_c.compare_exchange(usize::MAX, n, Ordering::SeqCst, Ordering::SeqCst);
                if mode == "http_461" {
                    return (
                        461,
                        vec![("verifytype".into(), "60".into()), ("verifyuuid".into(), "vu-stop".into())],
                        "{\"success\":false}".to_string(),
                    );
                }
                return (
                    200,
                    vec![],
                    "{\"success\":false,\"code\":300013,\"msg\":\"访问频次异常\"}".to_string(),
                );
            }
            (200, vec![], "{\"success\":true,\"data\":{}}".into())
        });
        // 不传 --images 避免图片请求干扰计数；传 --full-comments 预算 200，若不止血必继续打满。
        let out_dir = home.join("out");
        let out = run_fetch_env(
            &home,
            &[
                "--note",
                "https://www.xiaohongshu.com/explore/68abc123?xsec_token=ABxyz",
                "--full-comments",
                "--json",
                "--out",
                out_dir.to_str().unwrap(),
            ],
            &mock.base_url,
            &[
                ("XHS_COMMENT_DELAY_MS", "0"),
                ("XHS_FETCH_NOTE_GAP_MS", "0"),
            ],
        );
        std::thread::sleep(Duration::from_millis(100));
        let reqs = mock.requests.lock().unwrap();
        let page_reqs = reqs
            .iter()
            .filter(|(_, p)| p.starts_with("/api/sns/web/v2/comment/page"))
            .count();
        let sub_reqs = reqs
            .iter()
            .filter(|(_, p)| p.starts_with("/api/sns/web/v2/comment/sub/page"))
            .count();
        assert_eq!(
            out.status.code(),
            Some(5),
            "{mode}: 风控必须退 5，stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(page_reqs, 2, "{mode}: 第 2 页触发风控后不得再发一级评论请求");
        let at_risk = hits_at_risk.load(Ordering::SeqCst);
        let final_total = comment_total.load(Ordering::SeqCst);
        assert!(at_risk >= 2 && at_risk < 200, "{mode}: 风控前请求计数异常 at_risk={at_risk}");
        assert_eq!(
            final_total, at_risk,
            "{mode}: 风控响应后仍新增了 {} 次评论请求（at_risk={at_risk}, final={final_total}）",
            final_total.saturating_sub(at_risk)
        );
        assert!(sub_reqs < 200, "{mode}: sub/page 次数异常");
        drop(reqs);
        let _ = std::fs::remove_dir_all(&home);
    }
}

