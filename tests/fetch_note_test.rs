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
                    let body = if path.starts_with("/api/sns/web/v2/user/me") {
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
                    let (status, body, extra) = handler(&method, &path, &body_str);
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
