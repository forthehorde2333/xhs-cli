static UPLOAD_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;

use xhs_cli::creator::{creator_rap_fingerprint, build_post_payload, upload_one_image};
use xhs_cli::session::{build_session, Session};

fn sample_png(path: &std::path::Path) {
    let mut png = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0x0d, b'I', b'H', b'D', b'R'];
    png.extend_from_slice(&800u32.to_be_bytes());
    png.extend_from_slice(&600u32.to_be_bytes());
    std::fs::write(path, &png).unwrap();
}

struct FakeBackend {
    port: u16,
    events: Arc<Mutex<Vec<String>>>,
}

fn spawn_backend(upload_fails_second: bool, post_status: &str, post_body: &str) -> FakeBackend {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let ev = Arc::clone(&events);
    let pst = post_status.to_string();
    let pbd = post_body.to_string();
    thread::spawn(move || {
        listener.set_nonblocking(true).ok();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            let (mut stream, _) = match listener.accept() {
                Ok(s) => s,
                Err(_) => { thread::sleep(std::time::Duration::from_millis(20)); continue; }
            };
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
                            let cl = s.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok())).unwrap_or(0);
                            if buf.len() >= pos + 4 + cl { break; }
                        }
                    }
                    Err(_) => break,
                }
            }
            let text = String::from_utf8_lossy(&buf).into_owned();
            let first = text.lines().next().unwrap_or("").to_string();
            let path = first.split_whitespace().nth(1).unwrap_or("").to_string();
            let body_str = text.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
            if path.contains("/api/sec/v1/ds") {
                respond(&mut stream, "200 OK", r#"<html><script>function getdss() { return '1700000000000'; }</script></html>"#);
                continue;
            }
            if path.contains("/user/me") {
                ev.lock().unwrap().push("GET user/me".to_string());
                respond(&mut stream, "200 OK", r#"{"code":0,"success":true,"data":{"user_id":"u-test"}}"#);
                continue;
            }
            if path.contains("search/topic") {
                ev.lock().unwrap().push("POST topic".to_string());
                if body_str.contains("不存在的词") {
                    respond(&mut stream, "200 OK", r#"{"code":0,"success":true,"data":{"topic_info_dtos":[]}}"#);
                } else if body_str.contains("触发风控") {
                    let body = r#"{"success":false,"code":300012,"msg":"verify"}"#;
                    let resp = format!("HTTP/1.1 461 Precondition Required\r\nContent-Type: application/json\r\nVerifytype: 124\r\nVerifyuuid: topic-uuid-1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.as_bytes().len(), body);
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.flush();
                } else {
                    respond(&mut stream, "200 OK", r#"{"code":0,"success":true,"data":{"topic_info_dtos":[{"id":"t100","name":"测试话题","link":"https://www.xiaohongshu.com/topic/t100"}]}}"#);
                }
                continue;
            }
            if path.contains("upload/creator/permit") {
                ev.lock().unwrap().push("GET permit".to_string());
                respond(&mut stream, "200 OK", r#"{"code":0,"data":{"uploadTempPermits":[{"uploadAddr":"ros-upload.xiaohongshu.com","fileIds":["spectrum/fakefile1"],"expireTime":1780003600,"token":"tok"}]}}"#);
                continue;
            }
            if path.starts_with("/spectrum/") {
                let n = {
                    let mut g = ev.lock().unwrap();
                    g.push("PUT image".to_string());
                    g.iter().filter(|x| *x == "PUT image").count()
                };
                if upload_fails_second && n >= 2 {
                    respond(&mut stream, "500 Internal Server Error", "upload failed");
                } else {
                    respond(&mut stream, "200 OK", "{\"ok\":true}");
                }
                continue;
            }
            if path.contains("/web_api/sns/v2/note") {
                let has_rap = text.to_ascii_lowercase().contains("x-rap-param:");
                ev.lock().unwrap().push(format!("POST note rap={has_rap} body={body_str}"));
                respond(&mut stream, &pst, &pbd);
                continue;
            }
            respond(&mut stream, "200 OK", r#"{"code":0}"#);
        }
    });
    thread::sleep(std::time::Duration::from_millis(50));
    FakeBackend { port, events }
}

fn respond(stream: &mut std::net::TcpStream, status: &str, body: &str) {
    let r = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.as_bytes().len());
    let _ = stream.write_all(r.as_bytes());
    let _ = stream.flush();
}

fn run_post(args: &[&str], port: u16) -> (i32, String) {
    let tmp = std::env::temp_dir().join(format!("xhs-post-h-{}", port));
    std::fs::create_dir_all(tmp.join("bin")).ok();
    std::fs::write(
        tmp.join("bin/cookies.json"),
        r#"{"cookies":[{"name":"a1","value":"1a2b3c4d5e6f78901234567890abcdef12345678-1780000000-012345678901234567890123"},{"name":"gid","value":"d0000000000testgid000000000000000000000000"},{"name":"web_session","value":"mock_ws_1"}]}"#,
    ).ok();
    let base = format!("http://127.0.0.1:{}", port);
    let out = Command::new(env!("CARGO_BIN_EXE_xhs-cli"))
        .args(args)
        .env("XHS_HOME", &tmp)
        .env("XHS_EDITH_BASE_URL_OVERRIDE", &base)
        .env("XHS_DS_BASE_URL_OVERRIDE", format!("{base}/api/sec/v1/ds?appId=xhs-pc-web"))
        .env("XHS_ROS_BASE_URL_OVERRIDE", &base)
        .output().unwrap();
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into_owned())
}

#[test]
fn creator_rap_fingerprint_is_436_bytes() {
    assert_eq!(creator_rap_fingerprint().len(), 436);
}

#[test]
fn image_size_png_zero_dimension_returns_none() {
    for (w, h) in [(0u32, 0u32), (0, 480), (640, 0)] {
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        bytes.extend_from_slice(&[0, 0, 0, 13, b'I', b'H', b'D', b'R']);
        bytes.extend_from_slice(&w.to_be_bytes());
        bytes.extend_from_slice(&h.to_be_bytes());
        assert_eq!(xhs_cli::creator::image_size(&bytes), None, "PNG {w}x{h} 应返回 None");
    }
    let mut valid = b"\x89PNG\r\n\x1a\n".to_vec();
    valid.extend_from_slice(&[0, 0, 0, 13, b'I', b'H', b'D', b'R']);
    valid.extend_from_slice(&640u32.to_be_bytes());
    valid.extend_from_slice(&480u32.to_be_bytes());
    assert_eq!(xhs_cli::creator::image_size(&valid), Some((640, 480, "image/png")));
}

#[test]
fn post_validation_errors_exit_2() {
    let tmp = std::env::temp_dir().join(format!("xhs-post-v-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).ok();
    let img = tmp.join("v.png");
    sample_png(&img);
    let img_s = img.to_str().unwrap();
    let long_title = "长".repeat(21);
    let long_text = "字".repeat(1001);
    for args in [
        vec!["post", "--title", "标题", "--text", "正文"], // 无图
        vec!["post", "--title", long_title.as_str(), "--text", "正文", "--img", img_s],
        vec!["post", "--title", "标题", "--text", long_text.as_str(), "--img", img_s],
        vec!["post", "--title", "   ", "--text", "正文", "--img", img_s],
    ] {
        let (c, so) = run_post(&args, 1);
        assert_eq!(c, 2, "expected exit 2 for {args:?}, so={so}");
    }
}

#[test]
fn post_dry_run_zero_network_and_build_payload_shape() {
    let tmp = std::env::temp_dir().join(format!("xhs-post-d-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).ok();
    let img = tmp.join("d.png");
    sample_png(&img);
    let img_s = img.to_str().unwrap();
    let (c, so) = run_post(&["post", "--title", "测试标题", "--text", "测试正文", "--img", img_s, "--topic", "穿搭", "--private"], 1);
    assert_eq!(c, 0, "so={so}");
    let v: serde_json::Value = serde_json::from_str(so.trim()).unwrap();
    assert_eq!(v["dry_run"], true);
    assert_eq!(v["privacy_type"], 1);

    let imgs = vec![("fid1".to_string(), 800u32, 600u32, "image/png".to_string(), 2048usize)];
    let p = build_post_payload("标题", "正文 #测试话题[话题]#", &imgs, 0, None, &[]);
    assert_eq!(p["common"]["privacy_info"]["type"], 0);
    assert_eq!(p["common"]["privacy_info"]["op_type"], 1);
    assert_eq!(p["image_info"]["images"][0]["file_id"], "spectrum/fid1");
    assert!(p["common"].get("post_loc").is_none(), "location=None 不得输出 post_loc: {p}");
    let bb = p["common"]["business_binds"].as_str().unwrap();
    let _: serde_json::Value = serde_json::from_str(bb).unwrap();
    let extra = p["image_info"]["images"][0]["extra_info_json"].as_str().unwrap();
    let extra_v: serde_json::Value = serde_json::from_str(extra).unwrap();
    assert_eq!(extra_v["mimeType"], "image/png");
    assert!(p["video_info"].is_null());
}

#[test]
fn build_post_payload_omits_empty_post_loc_and_writes_hash_tag() {
    let imgs = vec![("fid1".to_string(), 800u32, 600u32, "image/png".to_string(), 2048usize)];
    let empty_loc = build_post_payload("标题", "正文", &imgs, 0, Some(serde_json::json!({})), &[]);
    assert!(empty_loc["common"].get("post_loc").is_none(), "空对象 location 不得输出 post_loc: {empty_loc}");
    assert_eq!(empty_loc["common"]["hash_tag"], serde_json::json!([]));

    let loc = serde_json::json!({"id": "loc1", "name": "上海"});
    let topics = vec![serde_json::json!({"id": "t100", "name": "测试话题", "type": "topic"})];
    let p = build_post_payload("标题", "正文 #测试话题[话题]#", &imgs, 1, Some(loc.clone()), &topics);
    assert_eq!(p["common"]["post_loc"], loc, "非空 location 应写入 post_loc");
    assert_eq!(p["common"]["hash_tag"], serde_json::json!(topics));
    assert_eq!(p["common"]["privacy_info"]["type"], 1);
}

#[test]
fn post_yes_runs_topic_upload_post_and_aborts_on_failure() {
    let tmp = std::env::temp_dir().join(format!("xhs-post-y-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).ok();
    let img1 = tmp.join("1.png");
    let img2 = tmp.join("2.png");
    sample_png(&img1);
    sample_png(&img2);
    let i1 = img1.to_str().unwrap();
    let i2 = img2.to_str().unwrap();

    // 1. 成功链路
    let m = spawn_backend(false, "200 OK", r#"{"code":0,"success":true,"data":{"note_id":"n-new"}}"#);
    let (c, so) = run_post(&["post", "--title", "标题", "--text", "正文", "--img", i1, "--img", i2, "--topic", "穿搭", "--yes"], m.port);
    assert_eq!(c, 0, "so={so}");
    let ev = m.events.lock().unwrap().clone();
    assert!(ev.iter().any(|x| x == "GET permit"));
    assert_eq!(ev.iter().filter(|x| *x == "PUT image").count(), 2);
    assert!(ev.iter().any(|x| x.starts_with("POST note rap=true")), "events={ev:?}");
    let v: serde_json::Value = serde_json::from_str(so.trim()).unwrap();
    let note_ev = ev.iter().find(|x| x.starts_with("POST note")).unwrap();
    let body_json: serde_json::Value = serde_json::from_str(note_ev.split("body=").nth(1).unwrap()).unwrap();
    assert_eq!(body_json["common"]["hash_tag"], serde_json::json!([
        {"id": "t100", "name": "测试话题", "type": "topic", "link": "https://www.xiaohongshu.com/topic/t100"}
    ]), "话题实体应写入 common.hash_tag: {body_json}");
    assert!(body_json["common"]["desc"].as_str().unwrap().contains("#测试话题[话题]#"), "desc 应拼话题标签: {body_json}");
    assert!(body_json["common"].get("post_loc").is_none(), "无地点不得输出 post_loc: {body_json}");
    assert!(v.get("warnings").is_none(), "话题解析成功不应有 warnings: {v}");

    // 2. 第 2 张图上传失败 → 绝不调发布接口
    let m2 = spawn_backend(true, "200 OK", r#"{"code":0}"#);
    let (c2, _) = run_post(&["post", "--title", "标题", "--text", "正文", "--img", i1, "--img", i2, "--yes"], m2.port);
    assert_eq!(c2, 1);
    let ev2 = m2.events.lock().unwrap().clone();
    assert!(!ev2.iter().any(|x| x.starts_with("POST note")), "must NOT publish when upload fails: {ev2:?}");

    // 3. 发布遇 461 → 退出码 5 且只发一次发布请求
    let m3 = spawn_backend(false, "461 Unauthorized", r#"{"code":300015}"#);
    let (c3, _) = run_post(&["post", "--title", "标题", "--text", "正文", "--img", i1, "--yes"], m3.port);
    assert_eq!(c3, 5);
    let ev3 = m3.events.lock().unwrap().clone();
    assert_eq!(ev3.iter().filter(|x| x.starts_with("POST note")).count(), 1, "publish must not retry: {ev3:?}");
}

#[test]
fn post_yes_unknown_topic_warns_and_does_not_bind() {
    let m = spawn_backend(false, "200 OK", r#"{"code":0,"success":true,"data":{"note_id":"n-new"}}"#);
    let tmp = std::env::temp_dir().join(format!("xhs-post-w-{}", m.port));
    std::fs::create_dir_all(&tmp).ok();
    let img = tmp.join("w.png");
    sample_png(&img);
    let (c, so) = run_post(&["post", "--title", "标题", "--text", "正文", "--img", img.to_str().unwrap(), "--topic", "不存在的词", "--yes"], m.port);
    assert_eq!(c, 0, "so={so}");
    let v: serde_json::Value = serde_json::from_str(so.trim()).unwrap();
    let warnings = v["warnings"].as_array().expect("未找到话题应输出 warnings");
    assert!(warnings.iter().any(|w| w.as_str().unwrap_or("").contains("不存在的词")), "warnings={warnings:?}");
    let ev = m.events.lock().unwrap().clone();
    let note_ev = ev.iter().find(|x| x.starts_with("POST note")).unwrap();
    let body_json: serde_json::Value = serde_json::from_str(note_ev.split("body=").nth(1).unwrap()).unwrap();
    assert_eq!(body_json["common"]["hash_tag"], serde_json::json!([]), "未找到话题不得写入 hash_tag: {body_json}");
    assert!(!body_json["common"]["desc"].as_str().unwrap().contains("不存在的词"), "未找到话题不得拼假标签: {body_json}");
}

#[test]
fn post_yes_topic_overflow_exits_2_before_upload_and_publish() {
    let m = spawn_backend(false, "200 OK", r#"{"code":0,"success":true,"data":{}}"#);
    let tmp = std::env::temp_dir().join(format!("xhs-post-ovf-{}", m.port));
    std::fs::create_dir_all(&tmp).ok();
    let img = tmp.join("ovf.png");
    sample_png(&img);
    let long_text = "字".repeat(990);
    let long_topic = "长".repeat(30);
    let (c, so) = run_post(&["post", "--title", "标题", "--text", long_text.as_str(), "--img", img.to_str().unwrap(), "--topic", long_topic.as_str(), "--yes"], m.port);
    assert_eq!(c, 2, "话题拼完后超 1000 字应退出 2: so={so}");
    let ev = m.events.lock().unwrap().clone();
    assert_eq!(ev.iter().filter(|x| *x == "PUT image").count(), 0, "超长应在图片上传前拒绝: {ev:?}");
    assert_eq!(ev.iter().filter(|x| x.starts_with("POST note")).count(), 0, "超长绝不发帖: {ev:?}");
}

#[test]
fn post_yes_topic_risk_error_keeps_verify_headers_and_exits_5() {
    let m = spawn_backend(false, "200 OK", r#"{"code":0,"success":true,"data":{}}"#);
    let tmp = std::env::temp_dir().join(format!("xhs-post-topic-461-{}", m.port));
    std::fs::create_dir_all(&tmp).ok();
    let img = tmp.join("t.png");
    sample_png(&img);
    let (c, so) = run_post(&["post", "--title", "标题", "--text", "正文", "--img", img.to_str().unwrap(), "--topic", "触发风控", "--yes"], m.port);
    assert_eq!(c, 5, "so={so}");
    let v: serde_json::Value = serde_json::from_str(so.trim()).unwrap();
    assert_eq!(v["ok"], false, "v={v}");
    assert_eq!(v["stage"], "topic", "v={v}");
    assert_eq!(v["verify_type"], "124", "topic 错误应保留 verify_type: {v}");
    assert_eq!(v["verify_uuid"], "topic-uuid-1", "topic 错误应保留 verify_uuid: {v}");
    let ev = m.events.lock().unwrap().clone();
    assert_eq!(ev.iter().filter(|x| *x == "PUT image").count(), 0, "话题查询失败不得上传: {ev:?}");
    assert_eq!(ev.iter().filter(|x| x.starts_with("POST note")).count(), 0, "话题查询失败不得发布: {ev:?}");
}

fn spawn_upload_reject_mock(body: String) -> (String, std::sync::Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let ev = Arc::clone(&events);
    thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            let (mut stream, _) = match listener.accept() {
                Ok(s) => s,
                Err(_) => { thread::sleep(std::time::Duration::from_millis(20)); continue; }
            };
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
                            let cl = s.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok())).unwrap_or(0);
                            if buf.len() >= pos + 4 + cl { break; }
                        }
                    }
                    Err(_) => break,
                }
            }
            let text = String::from_utf8_lossy(&buf).into_owned();
            let first = text.lines().next().unwrap_or("").to_string();
            let path = first.split_whitespace().nth(1).unwrap_or("").to_string();
            if path.contains("upload/creator/permit") {
                ev.lock().unwrap().push("GET permit".to_string());
                respond(&mut stream, "200 OK", r#"{"code":0,"data":{"uploadTempPermits":[{"uploadAddr":"ros-upload.xiaohongshu.com","fileIds":["spectrum/fakefile1"],"expireTime":1780003600,"token":"tok"}]}}"#);
                continue;
            }
            if path.starts_with("/spectrum/") {
                ev.lock().unwrap().push("PUT image".to_string());
                let r = format!("HTTP/1.1 403 Forbidden\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
                let _ = stream.write_all(r.as_bytes());
                let _ = stream.flush();
                continue;
            }
            respond(&mut stream, "200 OK", "function getdss() { return '1700000000000'; };");
        }
    });
    thread::sleep(std::time::Duration::from_millis(50));
    (format!("http://127.0.0.1:{}", port), events)
}

fn make_upload_session(port: u16, tag: &str) -> Session {
    let dir = std::env::temp_dir().join(format!("xhs-upload-err-{}-{tag}-{}", std::process::id(), port));
    std::fs::create_dir_all(dir.join("bin")).ok();
    std::fs::write(
        dir.join("bin/cookies.json"),
        r#"{"cookies":[{"name":"a1","value":"1a2b3c4d5e6f78901234567890abcdef12345678-1780000000-012345678901234567890123"},{"name":"gid","value":"d0000000000testgid000000000000000000000000"}]}"#,
    ).ok();
    let s = build_session(Some(dir.to_str().unwrap())).expect("build_session");
    let _ = std::fs::remove_dir_all(&dir);
    s
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn upload_one_image_error_includes_first_300_chars_of_response_body() {
    let _lock = UPLOAD_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let long_body = "错".repeat(500);
    let (url, _events) = spawn_upload_reject_mock(long_body.clone());
    unsafe {
        std::env::set_var("XHS_EDITH_BASE_URL_OVERRIDE", &url);
        std::env::set_var("XHS_DS_BASE_URL_OVERRIDE", &url);
        std::env::set_var("XHS_ROS_BASE_URL_OVERRIDE", &url);
    }
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            unsafe {
                std::env::remove_var("XHS_EDITH_BASE_URL_OVERRIDE");
                std::env::remove_var("XHS_DS_BASE_URL_OVERRIDE");
                std::env::remove_var("XHS_ROS_BASE_URL_OVERRIDE");
            }
        }
    }
    let _guard = Guard;
    let tmp = std::env::temp_dir().join(format!("xhs-upload-err-img-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).ok();
    let img = tmp.join("e.png");
    sample_png(&img);
    let mut s = make_upload_session(1, "uerr");
    let err = upload_one_image(&mut s, &img).await.unwrap_err();
    assert!(err.message.contains("HTTP 403"), "msg={}", err.message);
    assert!(err.message.contains(&"错".repeat(300)), "应附前 300 字响应体: len={}", err.message.chars().count());
    assert!(!err.message.contains(&"错".repeat(301)), "响应体应截断到 300 字: len={}", err.message.chars().count());
    assert!(err.message.chars().count() < 400, "总长应受控: {}", err.message.chars().count());
    let _ = std::fs::remove_file(&img);
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn upload_one_image_redacts_xml_credentials() {
    let _lock = UPLOAD_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let xml_body = "<Error><Signature>sigLEAK123456</Signature><SecurityToken>tokLEAK987</SecurityToken></Error>";
    // 自建合并 mock：DS 请求返回 getdss 脚本，permit 返回凭证，PUT 返回含 XML 凭证的 403。
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            let (mut stream, _) = match listener.accept() {
                Ok(s) => s,
                Err(_) => { thread::sleep(std::time::Duration::from_millis(20)); continue; }
            };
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
                            let cl = s.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok())).unwrap_or(0);
                            if buf.len() >= pos + 4 + cl { break; }
                        }
                    }
                    Err(_) => break,
                }
            }
            let text = String::from_utf8_lossy(&buf).into_owned();
            let first = text.lines().next().unwrap_or("").to_string();
            let path = first.split_whitespace().nth(1).unwrap_or("").to_string();
            if path.contains("upload/creator/permit") {
                respond(&mut stream, "200 OK", r#"{"code":0,"data":{"uploadTempPermits":[{"uploadAddr":"ros-upload.xiaohongshu.com","fileIds":["spectrum/fakefile1"],"expireTime":1780003600,"token":"tok"}]}}"#);
            } else if path.starts_with("/spectrum/") {
                let r = format!("HTTP/1.1 403 Forbidden\r\nContent-Type: application/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", xml_body.len(), xml_body);
                let _ = stream.write_all(r.as_bytes());
                let _ = stream.flush();
            } else {
                respond(&mut stream, "200 OK", "function getdss() { return '1700000000000'; };");
            }
        }
    });
    thread::sleep(std::time::Duration::from_millis(50));
    let url = format!("http://127.0.0.1:{port}");
    unsafe {
        std::env::set_var("XHS_EDITH_BASE_URL_OVERRIDE", &url);
        std::env::set_var("XHS_DS_BASE_URL_OVERRIDE", &url);
        std::env::set_var("XHS_ROS_BASE_URL_OVERRIDE", &url);
    }
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            unsafe {
                std::env::remove_var("XHS_EDITH_BASE_URL_OVERRIDE");
                std::env::remove_var("XHS_DS_BASE_URL_OVERRIDE");
                std::env::remove_var("XHS_ROS_BASE_URL_OVERRIDE");
            }
        }
    }
    let _guard = Guard;
    let tmp = std::env::temp_dir().join(format!("xhs-upload-redact-img-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).ok();
    let img = tmp.join("e.png");
    sample_png(&img);
    let mut s = make_upload_session(1, "uredact");
    let err = upload_one_image(&mut s, &img).await.unwrap_err();
    assert!(!err.message.contains("sigLEAK123456"), "XML Signature 不得泄露: {}", err.message);
    assert!(!err.message.contains("tokLEAK987"), "XML SecurityToken 不得泄露: {}", err.message);
    let _ = std::fs::remove_file(&img);
}
