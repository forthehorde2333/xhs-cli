//! 话题查询契约测试：edith 域名 + www Origin/Referer、路径、data.topic_info_dtos 解析、精确匹配优先。

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::thread;

use xhs_cli::creator::{search_topic_name, topic_entity_json, TopicInfo};
use xhs_cli::session::{Session, build_session};

static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct EnvGuard;
impl Drop for EnvGuard {
    fn drop(&mut self) {
        unsafe {
            std::env::remove_var("XHS_EDITH_BASE_URL_OVERRIDE");
            std::env::remove_var("XHS_DS_BASE_URL_OVERRIDE");
        }
    }
}

struct Captured {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: String,
}

fn spawn_topic_mock(resp_body: String) -> (String, Arc<Mutex<Vec<Captured>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let captured = Arc::new(Mutex::new(Vec::<Captured>::new()));
    let cap2 = captured.clone();
    thread::spawn(move || {
        let started = std::time::Instant::now();
        loop {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream.set_nonblocking(false).unwrap();
                    stream.set_read_timeout(Some(std::time::Duration::from_secs(3))).unwrap();
                    let mut raw: Vec<u8> = Vec::new();
                    let mut buf = [0u8; 4096];
                    let mut content_len = 0usize;
                    loop {
                        match stream.read(&mut buf) {
                            Ok(0) => break,
                            Ok(n) => {
                                raw.extend_from_slice(&buf[..n]);
                                if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                                    let head = String::from_utf8_lossy(&raw[..pos]).to_string();
                                    for line in head.lines() {
                                        let lower = line.to_ascii_lowercase();
                                        if let Some(v) = lower.strip_prefix("content-length:") {
                                            content_len = v.trim().parse().unwrap_or(0);
                                        }
                                    }
                                    if raw.len() >= pos + 4 + content_len { break; }
                                }
                            }
                            Err(_) => break,
                        }
                    }
                    let text = String::from_utf8_lossy(&raw).to_string();
                    let mut parts = text.split_whitespace();
                    let method = parts.next().unwrap_or("").to_string();
                    let target = parts.next().unwrap_or("").to_string();
                    let path = target.split('?').next().unwrap_or("").to_string();
                    let header_end = raw.windows(4).position(|w| w == b"\r\n\r\n");
                    let head_text = header_end.map(|p| String::from_utf8_lossy(&raw[..p]).to_string()).unwrap_or_default();
                    let body = header_end.map(|p| String::from_utf8_lossy(&raw[p + 4..]).to_string()).unwrap_or_default();
                    let headers: Vec<(String, String)> = head_text.lines().skip(1).filter_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        Some((k.trim().to_ascii_lowercase(), v.trim().to_string()))
                    }).collect();
                    cap2.lock().unwrap().push(Captured { method, path, headers, body });
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        resp_body.len(), resp_body
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.flush();
                    let _ = stream.shutdown(std::net::Shutdown::Both);
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if started.elapsed() > std::time::Duration::from_secs(15) { break; }
                    thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });
    thread::sleep(std::time::Duration::from_millis(30));
    (format!("http://127.0.0.1:{port}"), captured)
}

fn make_session(tag: &str) -> Session {
    let dir = std::env::temp_dir().join(format!(
        "xhs-topic-test-{}-{tag}-{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
    ));
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    std::fs::write(
        dir.join("bin").join("cookies.json"),
        r#"{"cookies":[{"name":"a1","value":"test-a1"},{"name":"gid","value":"test-gid"}]}"#,
    ).unwrap();
    let s = build_session(Some(dir.to_str().unwrap())).expect("build_session");
    let _ = std::fs::remove_dir_all(&dir);
    s
}

fn topic_dtos_body() -> String {
    serde_json::json!({"code":0,"success":true,"data":{"topic_info_dtos":[
        {"id":"111","name":"咖啡日常","link":"https://www.xiaohongshu.com/topic/111"},
        {"id":"222","name":"咖啡","link":""}
    ]}}).to_string()
}

#[tokio::test]
async fn search_topic_uses_edith_origin_and_topic_info_dtos() {
    let _lock = ENV_LOCK.lock().await;
    let (url, captured) = spawn_topic_mock(topic_dtos_body());
    unsafe { std::env::set_var("XHS_EDITH_BASE_URL_OVERRIDE", &url); }
    let _guard = EnvGuard;
    let mut s = make_session("exact");
    let t = search_topic_name(&mut s, "咖啡").await.unwrap().expect("应命中精确匹配");
    assert_eq!(t.id, "222", "精确匹配应优先于第一条");
    assert_eq!(t.name, "咖啡");
    assert!(t.link.is_none(), "空 link 不应成为 Some");

    let reqs = captured.lock().unwrap();
    assert_eq!(reqs.len(), 1, "应只发一次话题查询");
    let req = &reqs[0];
    assert_eq!(req.method, "POST", "话题查询必须是 POST");
    assert_eq!(req.path, "/web_api/sns/v1/search/topic");
    let origin = req.headers.iter().find(|(k, _)| k == "origin").map(|(_, v)| v.as_str());
    let referer = req.headers.iter().find(|(k, _)| k == "referer").map(|(_, v)| v.as_str());
    assert_eq!(origin, Some("https://www.xiaohongshu.com"), "话题查询必须走 edith/www Origin，不是 creator 域");
    assert_eq!(referer, Some("https://www.xiaohongshu.com/"), "话题查询 Referer 为 www 域");
    let body: serde_json::Value = serde_json::from_str(&req.body).unwrap();
    assert_eq!(body["keyword"], "咖啡");
}

#[tokio::test]
async fn search_topic_exact_name_wins_and_link_is_kept() {
    let _lock = ENV_LOCK.lock().await;
    let (url, _captured) = spawn_topic_mock(topic_dtos_body());
    unsafe { std::env::set_var("XHS_EDITH_BASE_URL_OVERRIDE", &url); }
    let _guard = EnvGuard;
    let mut s = make_session("daily");
    let t = search_topic_name(&mut s, "咖啡日常").await.unwrap().unwrap();
    assert_eq!(t.id, "111");
    assert_eq!(t.link.as_deref(), Some("https://www.xiaohongshu.com/topic/111"));
    let entity = topic_entity_json(&t);
    assert_eq!(entity["id"], "111");
    assert_eq!(entity["name"], "咖啡日常");
    assert_eq!(entity["type"], "topic");
    assert_eq!(entity["link"], "https://www.xiaohongshu.com/topic/111");

    let no_link = topic_entity_json(&TopicInfo { id: "1".into(), name: "x".into(), link: None });
    assert_eq!(no_link, serde_json::json!({"id":"1","name":"x","type":"topic"}));
}

#[tokio::test]
async fn search_topic_empty_array_returns_none() {
    let _lock = ENV_LOCK.lock().await;
    let (url, _captured) = spawn_topic_mock(r#"{"code":0,"data":{"topic_info_dtos":[]}}"#.to_string());
    unsafe { std::env::set_var("XHS_EDITH_BASE_URL_OVERRIDE", &url); }
    let _guard = EnvGuard;
    let mut s = make_session("empty");
    let t = search_topic_name(&mut s, "无结果词").await.unwrap();
    assert!(t.is_none(), "空数组应返回 Ok(None)");
}