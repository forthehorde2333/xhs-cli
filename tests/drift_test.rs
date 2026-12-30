//! Task 2: API 字段漂移检测纯函数与详情链路接入测试（100% 离线，0 真实网络）。

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use xhs_cli::api::drift::{detect_feed_drift, detect_search_drift};

// ---------- 纯函数：公共前置 ----------

#[test]
fn business_error_envelope_is_never_drift() {
    // code 非零整数 / success 显式 false → 服务端明确报错，不叠加漂移噪音。
    let code_err = json!({"code": 1, "success": true, "data": {"note_list": [{"id": "x"}]}});
    assert!(detect_feed_drift(&code_err).is_empty(), "code!=0 不判漂移");
    assert!(
        detect_search_drift(&code_err).is_empty(),
        "code!=0 不判漂移"
    );
    let success_false = json!({"code": 0, "success": false, "data": {"note_list": [{"id": "x"}]}});
    assert!(
        detect_feed_drift(&success_false).is_empty(),
        "success=false 不判漂移"
    );
    assert!(
        detect_search_drift(&success_false).is_empty(),
        "success=false 不判漂移"
    );
    // 风控码同样属于服务端明确报错
    let risk = json!({"code": 300012, "success": false, "msg": "risk"});
    assert!(detect_feed_drift(&risk).is_empty());
    assert!(detect_search_drift(&risk).is_empty());
}

// ---------- 纯函数：detect_feed_drift ----------

#[test]
fn feed_data_missing_items_key_reports_key_names_only() {
    let v = json!({
        "success": true,
        "code": 0,
        "data": {"note_list": [{"id": "x"}], "secret_token": "SUPER_SECRET_VALUE"}
    });
    let drift = detect_feed_drift(&v);
    assert!(!drift.is_empty(), "data 非空对象缺 items 必须报漂移");
    let joined = drift.join("；");
    assert!(
        joined.contains("data 对象缺少 items 键（当前存在的顶层键名："),
        "文案需含固定前缀: {joined}"
    );
    assert!(
        joined.contains("note_list"),
        "应列出实际存在的键名: {joined}"
    );
    assert!(
        joined.contains("secret_token"),
        "应列出实际存在的键名: {joined}"
    );
    assert!(
        !joined.contains("SUPER_SECRET_VALUE"),
        "绝不输出键对应的值: {joined}"
    );
}

#[test]
fn feed_empty_data_object_is_not_drift() {
    // 保 tests/api_test.rs:200 口径：data 为 {} → 交回原有 map_note 返回 None 的报错路径。
    let v = json!({"data": {}});
    assert!(detect_feed_drift(&v).is_empty(), "data 为空对象不报漂移");
    let no_data = json!({"success": true, "code": 0});
    assert!(
        detect_feed_drift(&no_data).is_empty(),
        "data 不存在不报漂移"
    );
}

#[test]
fn feed_first_item_empty_object_is_not_drift() {
    // 保 tests/api_test.rs:199 口径：items[0] 为 {} 不报漂移。
    let v = json!({"data": {"items": [{}]}});
    assert!(
        detect_feed_drift(&v).is_empty(),
        "items[0] 为空对象不报漂移"
    );
    let empty_items = json!({"data": {"items": []}});
    assert!(
        detect_feed_drift(&empty_items).is_empty(),
        "items 为空数组不报漂移"
    );
}

#[test]
fn feed_first_item_without_note_card_is_drift() {
    let v = json!({"success": true, "code": 0, "data": {"items": [{"id": "68abc", "model_type": "note"}]}});
    let drift = detect_feed_drift(&v);
    assert!(!drift.is_empty(), "外层有内容却没有 note_card 必须报漂移");
    assert!(
        drift
            .join("；")
            .contains("items[0] 缺少非空 note_card 对象"),
        "文案需含固定提示: {drift:?}"
    );
    // note_card 为 null / 空对象同样算缺失
    for card in [Value::Null, json!({})] {
        let v2 = json!({"success": true, "code": 0, "data": {"items": [{"id": "x", "note_card": card}]}});
        assert!(
            !detect_feed_drift(&v2).is_empty(),
            "note_card 为 {card} 应报漂移"
        );
    }
}

#[test]
fn feed_note_card_without_any_core_key_is_drift() {
    let v = json!({
        "success": true,
        "code": 0,
        "data": {"items": [{"id": "x", "note_card": {"user": {"nickname": "甲"}, "type": "normal"}}]}
    });
    let drift = detect_feed_drift(&v);
    assert!(!drift.is_empty(), "四个核心键一个都不存在必须报漂移");
    assert!(
        drift
            .join("；")
            .contains("note_card 中 title/desc/image_list/interact_info 键名均不存在"),
        "文案需含固定提示: {drift:?}"
    );
}

#[test]
fn feed_note_card_core_key_present_with_empty_value_is_not_drift() {
    // contains_key 口径：键存在即算，值是空串 / 0 / null 都是正常业务空值，不是漂移。
    let cases = vec![
        json!({"title": ""}),
        json!({"desc": ""}),
        json!({"image_list": []}),
        json!({"interact_info": {}}),
        json!({"title": null}),
    ];
    for card in cases {
        let v = json!({"success": true, "code": 0, "data": {"items": [{"id": "x", "note_card": card}]}});
        assert!(
            detect_feed_drift(&v).is_empty(),
            "note_card={card} 键存在不应报漂移"
        );
    }
}

#[test]
fn feed_normal_payload_has_no_drift() {
    let v = json!({
        "success": true,
        "code": 0,
        "data": {"items": [{
            "id": "68abc123",
            "note_card": {
                "title": "Mock 标题",
                "desc": "Mock 正文",
                "type": "normal",
                "user": {"nickname": "作者"},
                "interact_info": {"liked_count": "10"},
                "image_list": []
            }
        }]}
    });
    assert!(detect_feed_drift(&v).is_empty(), "正常详情响应不得误报");
}

// ---------- 纯函数：detect_search_drift ----------

#[test]
fn search_data_missing_items_key_is_drift() {
    let v = json!({"success": true, "code": 0, "data": {"result": [], "has_more": false}});
    let drift = detect_search_drift(&v);
    assert!(!drift.is_empty(), "搜索 data 非空对象缺 items 必须报漂移");
    assert!(
        drift.join("；").contains("搜索响应 data 缺少 items 键"),
        "文案需含固定提示: {drift:?}"
    );
}

#[test]
fn search_empty_items_array_is_not_drift() {
    // 正常零结果：必须仍走零结果退 4 与 suggests 逻辑，漂移检测不得插手。
    let v = json!({"success": true, "code": 0, "data": {"items": [], "has_more": false}});
    assert!(
        detect_search_drift(&v).is_empty(),
        "空数组是正常零结果，不判漂移"
    );
}

#[test]
fn search_majority_missing_id_and_note_card_is_drift() {
    let v = json!({
        "success": true,
        "code": 0,
        "data": {"items": [
            {"card": {"display_title": "a"}},
            {"card": {"display_title": "b"}},
            {"card": {"display_title": "c"}},
            {"id": "n1", "note_card": {"display_title": "d"}}
        ]}
    });
    let drift = detect_search_drift(&v);
    assert!(
        !drift.is_empty(),
        "4 条里 3 条缺 id 与 note_card 必须报漂移"
    );
    assert!(
        drift
            .join("；")
            .contains("搜索 items 中超过半数元素缺少 id 与 note_card"),
        "文案需含固定提示: {drift:?}"
    );
    // id 为空串不算有效；note_card 为空对象也不算有效
    let v2 = json!({
        "success": true,
        "code": 0,
        "data": {"items": [{"id": ""}, {"note_card": {}}, {"id": ""}, {"note_card": {}}]}
    });
    assert!(
        !detect_search_drift(&v2).is_empty(),
        "空串 id / 空 note_card 不算有效元素"
    );
}

#[test]
fn search_small_sample_or_majority_valid_is_not_drift() {
    // 长度 < 4 不判（样本量太小不强行判比例）。
    let v = json!({
        "success": true,
        "code": 0,
        "data": {"items": [{"card": {}}, {"card": {}}, {"card": {}}]}
    });
    assert!(
        detect_search_drift(&v).is_empty(),
        "长度 3 全部无效也不判漂移"
    );
    // 半数及以上有效（含 1-2 个广告/直播卡片）不误判。
    let v2 = json!({
        "success": true,
        "code": 0,
        "data": {"items": [
            {"id": "n1", "note_card": {"display_title": "a"}},
            {"id": "n2", "note_card": {"display_title": "b"}},
            {"id": "ad-1"},
            {"live": {}}
        ]}
    });
    assert!(
        detect_search_drift(&v2).is_empty(),
        "半数有效不得误判: {:?}",
        detect_search_drift(&v2)
    );
}

// ---------- 纯函数：safe_keys 键名上限 ----------

#[test]
fn safe_keys_lists_at_most_twelve_key_names() {
    let mut data = serde_json::Map::new();
    for i in 0..20 {
        data.insert(format!("k{i:02}"), Value::String(format!("value-{i}")));
    }
    let v = json!({"success": true, "code": 0, "data": Value::Object(data)});
    for drift in [detect_feed_drift(&v), detect_search_drift(&v)] {
        let joined = drift.join("；");
        let listed = (0..20)
            .map(|i| format!("k{i:02}"))
            .filter(|k| joined.contains(k.as_str()))
            .count();
        assert!(listed >= 1, "至少要列出部分键名: {joined}");
        assert!(listed <= 12, "最多列 12 个键名，实际 {listed}: {joined}");
        assert!(!joined.contains("value-"), "绝不输出键对应的值: {joined}");
    }
}

// ---------- 端到端：get_note_typed 接入（结构漂移退 1，不落盘空 Note） ----------

struct DriftMock {
    base_url: String,
    requests: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Drop for DriftMock {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn spawn_drift_mock(feed_body: String) -> DriftMock {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let requests = Arc::new(Mutex::new(Vec::<String>::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let r2 = requests.clone();
    let s2 = stop.clone();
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
                    r2.lock().unwrap().push(format!("{method} {path}"));
                    let body = if path.contains("/user/me") {
                        r#"{"success":true,"code":0,"data":{"user_id":"mock-user-1"}}"#.to_string()
                    } else if path.starts_with("/api/sns/web/v1/feed") {
                        feed_body.clone()
                    } else if path.contains("/ds-mock") {
                        "function getdss() { return '1700000000000'; };".to_string()
                    } else {
                        r#"{"success":true,"code":0,"data":{}}"#.to_string()
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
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
    DriftMock {
        base_url: format!("http://{addr}"),
        requests,
        stop,
        handle: Some(handle),
    }
}

fn tmp_home(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "xhs-drift-test-{}-{tag}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    std::fs::write(
        dir.join("bin").join("cookies.json"),
        r#"{"cookies":[{"name":"a1","value":"mock-a1"},{"name":"webBuild","value":"6.32.2"},{"name":"gid","value":"g1"},{"name":"web_session","value":"mock-ws"}]}"#,
    )
    .unwrap();
    dir
}

fn run_fetch_note(home: &Path, out_dir: &Path, base_url: &str) -> std::process::Output {
    let url = "https://www.xiaohongshu.com/explore/68abc123?xsec_token=ABxyz&xsec_source=pc_search";
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_xhs-cli"));
    cmd.arg("fetch")
        .arg("--note")
        .arg(url)
        .arg("--out")
        .arg(out_dir);
    cmd.env("XHS_HOME", home);
    cmd.env("USERPROFILE", home);
    cmd.env("HOME", home);
    cmd.env("XHS_EDITH_BASE_URL_OVERRIDE", base_url);
    // 同时覆盖 ds 源，保证 100% 离线（否则 headers::ds_pair 会真访 as.xiaohongshu.com）
    cmd.env("XHS_DS_BASE_URL_OVERRIDE", format!("{base_url}/ds-mock"));
    cmd.output().expect("run xhs-cli fetch --note")
}

#[test]
fn fetch_note_structural_drift_exits_1_and_writes_nothing() {
    let home = tmp_home("drift-items");
    let out_dir = home.join("out-drift");
    // data.items 改名为 data.note_list：不能当作空笔记处理，更不能静默成功。
    let mock = spawn_drift_mock(
        r#"{"success":true,"code":0,"data":{"note_list":[{"id":"68abc123","model_type":"note"}]}}"#
            .to_string(),
    );
    let out = run_fetch_note(&home, &out_dir, &mock.base_url);
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert_eq!(
        out.status.code(),
        Some(1),
        "结构漂移必须退 1（不是 5、不是 4）: stderr={stderr}"
    );
    assert!(
        stderr.contains("响应结构异常"),
        "stderr 需说明结构异常: {stderr}"
    );
    assert!(
        stderr.contains("data 对象缺少 items 键"),
        "stderr 需列出缺失键: {stderr}"
    );
    assert!(
        !stderr.contains("空 note_card"),
        "不得再误报为「笔记已删/空 note_card」: {stderr}"
    );
    assert!(!out_dir.join("note.json").exists(), "不得静默落盘空 Note");
    assert!(!out_dir.join("笔记.md").exists(), "不得静默落盘空 Markdown");
    std::thread::sleep(Duration::from_millis(150));
    let reqs = mock.requests.lock().unwrap().clone();
    let feed_reqs = reqs
        .iter()
        .filter(|p| p.contains("/api/sns/web/v1/feed"))
        .count();
    assert_eq!(feed_reqs, 1, "feed 只请求 1 次、不得重试: {reqs:?}");
    assert!(
        !reqs
            .iter()
            .any(|p| p.contains("suggests") || p.contains("search")),
        "详情漂移不得发 suggests/搜索请求: {reqs:?}"
    );
    drop(mock);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn fetch_note_missing_note_card_exits_1() {
    let home = tmp_home("drift-card");
    let out_dir = home.join("out-card");
    // note_card 改名：外层还有 id/model_type，旧逻辑会凑出一个全空 Note 并退 0。
    let mock = spawn_drift_mock(
        r#"{"success":true,"code":0,"data":{"items":[{"id":"68abc123","model_type":"note","noteCard":null}]}}"#.to_string(),
    );
    let out = run_fetch_note(&home, &out_dir, &mock.base_url);
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert_eq!(
        out.status.code(),
        Some(1),
        "note_card 缺失必须退 1: stderr={stderr}"
    );
    assert!(
        stderr.contains("items[0] 缺少非空 note_card 对象"),
        "stderr 需说明缺失键: {stderr}"
    );
    assert!(!out_dir.join("note.json").exists(), "不得静默落盘空 Note");
    drop(mock);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn fetch_note_normal_payload_still_exits_0() {
    let home = tmp_home("drift-ok");
    let out_dir = home.join("out-ok");
    let mock = spawn_drift_mock(
        r#"{"success":true,"code":0,"data":{"items":[{"id":"68abc123","note_card":{"title":"正常标题","desc":"正文","type":"normal","user":{"nickname":"作者"},"interact_info":{"liked_count":"10","collected_count":"2","comment_count":"3"},"image_list":[]}}]}}"#
            .to_string(),
    );
    let out = run_fetch_note(&home, &out_dir, &mock.base_url);
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert_eq!(
        out.status.code(),
        Some(0),
        "正常响应必须退 0: stdout={stdout} stderr={stderr}"
    );
    assert!(
        out_dir.join("note.json").is_file(),
        "正常响应应落盘 note.json"
    );
    assert!(stdout.contains("正常标题"), "stdout 应含标题: {stdout}");
    drop(mock);
    let _ = std::fs::remove_dir_all(&home);
}
