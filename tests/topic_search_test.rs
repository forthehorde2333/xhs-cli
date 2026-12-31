//! 话题查询契约测试：edith 域名 + www Origin/Referer、路径、data.topic_info_dtos 解析、精确匹配优先。

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::thread;

use xhs_cli::creator::{map_topic_candidates, search_topic_name, topic_entity_json, TopicInfo};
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
                    let is_biz = path.starts_with("/web_api/") || path.starts_with("/api/sns/");
                    if is_biz {
                        cap2.lock().unwrap().push(Captured { method, path, headers, body });
                    }
                    let payload = if is_biz { resp_body.as_str() } else { "function getdss() { return '1735689600000' };" };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        payload.len(), payload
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

    let no_link = topic_entity_json(&TopicInfo { id: "1".into(), name: "x".into(), link: None, view_num: 0 });
    assert_eq!(no_link, serde_json::json!({"id":"1","name":"x","type":"topic"}));
}

#[tokio::test]
async fn search_topic_skips_nameless_candidates_without_backfill() {
    let _lock = ENV_LOCK.lock().await;
    let body = r#"{"code":0,"data":{"topic_info_dtos":[{"id":"999"},{"id":"888","name":""},{"id":"777","name":"  "}]}}"#;
    let (url, _c) = spawn_topic_mock(body.to_string());
    unsafe { std::env::set_var("XHS_EDITH_BASE_URL_OVERRIDE", &url); }
    let _guard = EnvGuard;
    let mut s = make_session("noname");
    let t = search_topic_name(&mut s, "咖啡").await.unwrap();
    assert!(t.is_none(), "全部候选无 name 时必须返回 Ok(None)，绝不回填 keyword: {t:?}");
}

#[test]
fn map_topic_candidates_filters_dedups_truncates_and_maps_view_num() {
    let mut dtos = vec![
        serde_json::json!({"id": "  "}),
        serde_json::json!({"id": "a1"}),
        serde_json::json!({"id": "a2", "name": ""}),
        serde_json::json!({"id": "a3", "topic_name": "   "}),
        serde_json::json!({"id": "", "name": "无id话题"}),
        serde_json::json!({"id": 1001, "topic_name": " 手冲咖啡 ", "link": "", "view_num": "2.5万"}),
        serde_json::json!({"id": "1001", "name": "重复id应忽略", "view_num": 999}),
        serde_json::json!({"id": "t2", "name": "拿铁", "link": " https://www.xiaohongshu.com/topic/t2 ", "view_num": 0}),
        serde_json::json!({"id": "t3", "name": "美式", "view_num": "abc"}),
    ];
    for i in 0..25 {
        dtos.push(serde_json::json!({"id": format!("extra{i}"), "name": format!("话题{i}")}));
    }
    let v = serde_json::json!({"code": 0, "data": {"topic_info_dtos": dtos}});
    let out = map_topic_candidates(&v);
    assert_eq!(out.len(), 20, "最多截断 20 条，实际 {}: {:?}", out.len(), out);
    assert_eq!(out[0].id, "1001");
    assert_eq!(out[0].name, "手冲咖啡");
    assert_eq!(out[0].link, None, "空串 link 应为 None");
    assert_eq!(out[0].view_num, 25000, "字符串数字 view_num 应解析");
    assert_eq!(out[1].id, "t2");
    assert_eq!(out[1].name, "拿铁");
    assert_eq!(out[1].link.as_deref(), Some("https://www.xiaohongshu.com/topic/t2"));
    assert_eq!(out[2].id, "t3");
    assert_eq!(out[2].view_num, 0, "非数字 view_num 应为 0");
    assert!(!out.iter().any(|t| t.id.starts_with('a') && t.id.len() == 2), "无 name 候选一律剔除");

    let zero_json = serde_json::to_value(&out[1]).unwrap();
    assert!(zero_json.get("view_num").is_none(), "view_num=0 应 skip_serializing_if: {zero_json}");
    let positive_json = serde_json::to_value(&out[0]).unwrap();
    assert_eq!(positive_json["view_num"], 25000);
    let entity = topic_entity_json(&out[0]);
    assert_eq!(entity, serde_json::json!({"id":"1001","name":"手冲咖啡","type":"topic"}));
}

#[test]
fn cmd_topics_cli_json_and_text_contract() {
    let body = r#"{"code":0,"success":true,"data":{"topic_info_dtos":[{"id":"t1","name":"咖啡拉花","link":"https://www.xiaohongshu.com/topic/t1","view_num":12345},{"id":"t2","name":"咖啡豆推荐","link":""},{"id":"t1","name":"重复条目"},{"id":"t3"}]}}"#;
    let (url, captured) = spawn_topic_mock(body.to_string());
    let home = std::env::temp_dir().join(format!("xhs-topics-home-{}", std::process::id()));
    std::fs::create_dir_all(home.join("bin")).unwrap();
    std::fs::write(home.join("bin").join("cookies.json"), r#"{"cookies":[{"name":"a1","value":"test-a1"},{"name":"gid","value":"gid-t"}]}"#).unwrap();

    let run = |args: &[&str]| {
        std::process::Command::new(env!("CARGO_BIN_EXE_xhs-cli"))
            .args(args)
            .env("XHS_HOME", &home)
            .env("XHS_EDITH_BASE_URL_OVERRIDE", &url)
            .env("XHS_DS_BASE_URL_OVERRIDE", format!("{url}/api/sec/v1/ds"))
            .output().unwrap()
    };
    let out = run(&["topics", "咖啡", "--json"]);
    assert_eq!(out.status.code(), Some(0), "stderr={}", String::from_utf8_lossy(&out.stderr));
    let so = String::from_utf8_lossy(&out.stdout);
    let v: serde_json::Value = serde_json::from_str(so.trim()).expect("stdout 应为单个 JSON");
    assert_eq!(v["ok"], true);
    assert_eq!(v["count"], 2);
    assert_eq!(v["items"][0]["id"], "t1");
    assert_eq!(v["items"][0]["name"], "咖啡拉花");
    assert_eq!(v["items"][0]["type"], "topic");
    assert_eq!(v["items"][1]["name"], "咖啡豆推荐");
    assert!(v["items"].as_array().unwrap().iter().all(|x| x["id"] != "t3"));

    let out_text = run(&["topics", "咖啡"]);
    assert_eq!(out_text.status.code(), Some(0));
    let so_text = String::from_utf8_lossy(&out_text.stdout);
    assert!(so_text.contains("1. 咖啡拉花 (id: t1)"), "文本序号格式不符: {so_text}");
    assert!(so_text.contains("2. 咖啡豆推荐 (id: t2)"), "文本序号格式不符: {so_text}");

    let before = captured.lock().unwrap().len();
    assert_eq!(run(&["topics"]).status.code(), Some(2));
    assert_eq!(run(&["topics", "a", "b"]).status.code(), Some(2));
    let long_kw = "长".repeat(51);
    assert_eq!(run(&["topics", &long_kw]).status.code(), Some(2));
    assert_eq!(captured.lock().unwrap().len(), before, "预检失败必须 0 网络");

    let (url_empty, cap_empty) = spawn_topic_mock(r#"{"code":0,"data":{"topic_info_dtos":[]}}"#.to_string());
    let out_empty = std::process::Command::new(env!("CARGO_BIN_EXE_xhs-cli"))
        .args(["topics", "冷门词", "--json"])
        .env("XHS_HOME", &home)
        .env("XHS_EDITH_BASE_URL_OVERRIDE", &url_empty)
        .env("XHS_DS_BASE_URL_OVERRIDE", format!("{url_empty}/api/sec/v1/ds"))
        .output().unwrap();
    assert_eq!(out_empty.status.code(), Some(0));
    let ve: serde_json::Value = serde_json::from_str(String::from_utf8_lossy(&out_empty.stdout).trim()).unwrap();
    assert_eq!(ve["ok"], true);
    assert_eq!(ve["items"].as_array().unwrap().len(), 0);
    assert_eq!(cap_empty.lock().unwrap().len(), 1, "topics 业务 POST 恰好 1 次（无 bootstrap）");

    let _ = std::fs::remove_dir_all(&home);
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


#[test]
fn cmd_topics_error_codes_and_missing_cookie() {
    let home = std::env::temp_dir().join(format!("xhs-topics-err-{}", std::process::id()));
    std::fs::create_dir_all(home.join("bin")).unwrap();

    let listener_for = |status: &'static str, body: &'static str| {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}", l.local_addr().unwrap().port());
        let count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let c2 = count.clone();
        std::thread::spawn(move || {
            l.set_nonblocking(true).ok();
            let start = std::time::Instant::now();
            while start.elapsed() < std::time::Duration::from_secs(10) {
                if let Ok((mut stream, _)) = l.accept() {
                    stream.set_nonblocking(false).ok();
                    stream.set_read_timeout(Some(std::time::Duration::from_secs(3))).ok();
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 8192];
                    loop {
                        match std::io::Read::read(&mut stream, &mut tmp) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                buf.extend_from_slice(&tmp[..n]);
                                let txt = String::from_utf8_lossy(&buf);
                                if let Some(pos) = txt.find("\r\n\r\n") {
                                    let cl = txt.lines().find_map(|line| line.to_ascii_lowercase().strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok())).unwrap_or(0);
                                    if buf.len() >= pos + 4 + cl { break; }
                                }
                            }
                        }
                    }
                    let head = String::from_utf8_lossy(&buf);
                    let target = head.split_whitespace().nth(1).unwrap_or("");
                    let is_ds = !target.starts_with("/web_api/") && !target.starts_with("/api/sns/");
                    let (st_use, body_use) = if is_ds { ("200 OK", "function getdss() { return '1735689600000' };") } else { (status, body) };
                    if !is_ds { c2.fetch_add(1, std::sync::atomic::Ordering::SeqCst); }
                    let resp = format!("HTTP/1.1 {st_use}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body_use}", body_use.len());
                    let _ = std::io::Write::write_all(&mut stream, resp.as_bytes());
                    let _ = std::io::Write::flush(&mut stream);
                    drop(stream);
                } else {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            }
        });
        (url, count)
    };

    let run = |mock_url: &str, kw: &str| {
        std::process::Command::new(env!("CARGO_BIN_EXE_xhs-cli"))
            .args(["topics", kw])
            .env("XHS_HOME", &home)
            .env("XHS_EDITH_BASE_URL_OVERRIDE", mock_url)
            .env("XHS_DS_BASE_URL_OVERRIDE", format!("{mock_url}/api/sec/v1/ds"))
            .output().unwrap()
    };

    // 缺 cookies.json 退 1 且 0 网络
    let (u0, c0) = listener_for("200 OK", r#"{"code":0,"data":{"topic_info_dtos":[]}}"#);
    assert_eq!(run(&u0, "咖啡").status.code(), Some(1));
    assert_eq!(c0.load(std::sync::atomic::Ordering::SeqCst), 0);

    std::fs::write(home.join("bin").join("cookies.json"), r#"{"cookies":[{"name":"a1","value":"a1x"},{"name":"gid","value":"gidx"}]}"#).unwrap();

    // 风控 HTTP 461 退 5
    let (u5, _) = listener_for("461 Precondition Required", r#"{"code":461}"#);
    let o5 = run(&u5, "咖啡");
    assert_eq!(o5.status.code(), Some(5), "stderr={}", String::from_utf8_lossy(&o5.stderr));

    // 登录失效 -100 退 3
    let (u3, _) = listener_for("200 OK", r#"{"code":-100,"msg":"登录已过期"}"#);
    assert_eq!(run(&u3, "咖啡").status.code(), Some(3));

    // 普通业务失败退 1（不退 4）
    let (u1, _) = listener_for("200 OK", r#"{"code":-1,"msg":"普通失败"}"#);
    assert_eq!(run(&u1, "咖啡").status.code(), Some(1));

    let _ = std::fs::remove_dir_all(&home);
}
