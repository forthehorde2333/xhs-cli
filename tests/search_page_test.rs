//! Task 5：搜索单页原语、翻页状态一致性与本地二次过滤（100% 离线：本地 mock + 双 override）。
//!
//! 约束：每个用例都在 `ENV_LOCK` 下串行改环境变量；`XHS_EDITH_BASE_URL_OVERRIDE` 与
//! `XHS_DS_BASE_URL_OVERRIDE` 必须同时设（后者指向返回 `getdss()` 的本地 mock），
//! 否则 `src/headers.rs` 的 `ds_pair` 会真访 as.xiaohongshu.com。

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use xhs_cli::api::search::{
    MAX_SEARCH_PAGES, MAX_TOTAL_SEARCH_REQUESTS, SearchFilterOpts, SearchPagesOutcome,
    SearchRow, parse_search_raw_count, search_notes_page_typed, search_notes_typed,
    search_notes_with_opts,
};
use xhs_cli::error::ErrorKind;
use xhs_cli::search_extra::{LocalFilterOpts, author_group_key, is_valid_note_search_item};
use xhs_cli::session::{Session, build_session};

static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// 清掉本文件用到的全部环境变量（跨用例零残留）。
struct EnvGuard;
impl Drop for EnvGuard {
    fn drop(&mut self) {
        unsafe {
            std::env::remove_var("XHS_EDITH_BASE_URL_OVERRIDE");
            std::env::remove_var("XHS_DS_BASE_URL_OVERRIDE");
            std::env::remove_var("XHS_SEARCH_PAGE_GAP_MS");
            std::env::remove_var("XHS_SEARCH_KEYWORD_GAP_MS");
        }
    }
}

const SEARCH_PATH: &str = "/api/sns/web/v2/search/notes";
/// 必须带单引号且匹配 `src/ds.rs` 的 `function\s+getdss\s*\(\s*\)\s*\{\s*return\s+'(\d+)'`。
const DS_SCRIPT: &str = "function getdss() { return '1700000000000'; }";

#[derive(Clone)]
struct Req {
    method: String,
    path: String,
    body: String,
}

struct SearchMock {
    base_url: String,
    requests: Arc<Mutex<Vec<Req>>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Drop for SearchMock {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl SearchMock {
    /// 只看搜索接口的请求（method/path/body）。
    fn search_reqs(&self) -> Vec<Req> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.path.starts_with(SEARCH_PATH))
            .cloned()
            .collect()
    }

    fn search_post_count(&self) -> usize {
        self.search_reqs()
            .iter()
            .filter(|r| r.method == "POST")
            .count()
    }

    /// 除搜索接口与 `/api/sec/v1/ds` 之外的请求数（`suggests` 等必须为 0）。
    fn other_request_count(&self) -> usize {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| !r.path.starts_with(SEARCH_PATH) && !r.path.contains("/api/sec/v1/ds"))
            .count()
    }

    fn search_bodies(&self) -> Vec<Value> {
        self.search_reqs()
            .iter()
            .map(|r| serde_json::from_str::<Value>(&r.body).expect("搜索请求体必须是 JSON"))
            .collect()
    }
}

/// 起一个本地 mock：`GET /api/sec/v1/ds` 回 `getdss()` 脚本；
/// 搜索接口按「该路径第几次请求」交给 `responder(seq, body)` 决定 `(status, body, 额外响应头)`。
fn spawn_search_mock<F>(responder: F) -> SearchMock
where
    F: Fn(usize, &str) -> (u16, String, Vec<(String, String)>) + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let requests = Arc::new(Mutex::new(Vec::<Req>::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let r2 = requests.clone();
    let s2 = stop.clone();
    let responder = Arc::new(responder);
    let handle = thread::spawn(move || {
        while !s2.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream.set_nonblocking(false).unwrap();
                    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                    let mut raw: Vec<u8> = Vec::new();
                    let mut buf = [0u8; 4096];
                    let mut header_end: Option<usize> = None;
                    loop {
                        match stream.read(&mut buf) {
                            Ok(0) => break,
                            Ok(n) => {
                                raw.extend_from_slice(&buf[..n]);
                                if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                                    let head = String::from_utf8_lossy(&raw[..pos]).to_string();
                                    let mut cl = 0usize;
                                    for line in head.lines() {
                                        let lower = line.to_ascii_lowercase();
                                        if let Some(v) = lower.strip_prefix("content-length:") {
                                            cl = v.trim().parse().unwrap_or(0);
                                        }
                                    }
                                    if raw.len() >= pos + 4 + cl {
                                        header_end = Some(pos);
                                        break;
                                    }
                                }
                            }
                            Err(_) => break,
                        }
                    }
                    let text = String::from_utf8_lossy(&raw).to_string();
                    let first = text.lines().next().unwrap_or("").to_string();
                    let mut parts = first.split_whitespace();
                    let method = parts.next().unwrap_or("").to_string();
                    let target = parts.next().unwrap_or("").to_string();
                    let path = target.split('?').next().unwrap_or("").to_string();
                    let body = header_end
                        .map(|p| String::from_utf8_lossy(&raw[p + 4..]).to_string())
                        .unwrap_or_default();
                    let seq = {
                        let mut guard = r2.lock().unwrap();
                        let n = guard.iter().filter(|r| r.path.starts_with(SEARCH_PATH)).count();
                        guard.push(Req { method: method.clone(), path: path.clone(), body: body.clone() });
                        n
                    };
                    let (status, resp_body, extra) = if path.contains("/api/sec/v1/ds") {
                        (200u16, DS_SCRIPT.to_string(), Vec::new())
                    } else {
                        responder(seq, &body)
                    };
                    let status_line = match status {
                        200 => "200 OK".to_string(),
                        461 => "461 Precondition Required".to_string(),
                        471 => "471 Precondition Required".to_string(),
                        other => format!("{other} Status"),
                    };
                    let mut extra_block = String::new();
                    for (k, v) in extra {
                        extra_block.push_str(&format!("{k}: {v}\r\n"));
                    }
                    let resp = format!(
                        "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n{extra_block}\r\n{}",
                        resp_body.len(),
                        resp_body
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.flush();
                    let _ = stream.shutdown(std::net::Shutdown::Both);
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });
    thread::sleep(Duration::from_millis(30));
    SearchMock {
        base_url: format!("http://{addr}"),
        requests,
        stop,
        handle: Some(handle),
    }
}

fn mock_session(tag: &str) -> (Session, PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "xhs-search-page-test-{}-{tag}-{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
    ));
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    std::fs::write(
        dir.join("bin").join("cookies.json"),
        r#"{"cookies":[{"name":"a1","value":"test-a1"},{"name":"gid","value":"test-gid"}]}"#,
    )
    .unwrap();
    let s = build_session(Some(dir.to_str().unwrap())).expect("build_session");
    (s, dir)
}

/// 装好双 override（edith + ds），并把页间/关键词间隔清零。
fn install_env(base_url: &str) -> EnvGuard {
    unsafe {
        std::env::set_var("XHS_EDITH_BASE_URL_OVERRIDE", base_url);
        std::env::set_var(
            "XHS_DS_BASE_URL_OVERRIDE",
            format!("{base_url}/api/sec/v1/ds?appId=xhs-pc-web"),
        );
        std::env::set_var("XHS_SEARCH_PAGE_GAP_MS", "0");
        std::env::set_var("XHS_SEARCH_KEYWORD_GAP_MS", "0");
    }
    EnvGuard
}

fn note_item(id: &str, title: &str, desc: &str, liked: i64, user: &str) -> Value {
    json!({
        "id": id,
        "xsec_token": format!("tok-{id}"),
        "model_type": "note",
        "note_card": {
            "type": "normal",
            "display_title": title,
            "desc": desc,
            "user": {"nickname": user, "user_id": format!("uid-{user}")},
            "interact_info": {
                "liked_count": liked.to_string(),
                "collected_count": "2",
                "comment_count": "1"
            },
            "image_list": []
        }
    })
}

fn page_body(items: Vec<Value>, has_more: Value) -> String {
    json!({"success": true, "code": 0, "data": {"has_more": has_more, "items": items}}).to_string()
}

/// 一页 20 条互不相同、点赞数可控的正常笔记。
fn full_page(prefix: &str, liked: i64) -> Vec<Value> {
    (0..20)
        .map(|i| note_item(&format!("{prefix}-{i}"), &format!("标题{prefix}{i}"), "正文", liked, "作者"))
        .collect()
}

fn ids_of(rows: &[SearchRow]) -> Vec<String> {
    rows.iter().map(|r| r.id.clone()).collect()
}

fn default_local() -> LocalFilterOpts {
    LocalFilterOpts::default()
}

fn has_corner_publish_time(item: &Value, text: &str) -> Value {
    let mut v = item.clone();
    v["note_card"]["corner_tag_info"] = json!([{"type": "publish_time", "text": text}]);
    v
}

#[test]
fn publish_time_corner_tag_16_chars_limit_and_trim() {
    // M-2 / Spec §64.4：<=16 字（trim 后非空）采用；>16 字或非字符串/纯空白忽略并回退时间戳格式化。
    let normal = has_corner_publish_time(&note_item("n1", "标题", "正文", 1, "作者"), "07-30");
    let rows = xhs_cli::api::search::map_search_items(&json!({"data": {"items": [normal]}}));
    assert_eq!(rows[0].publish_time_text, "07-30");

    let spaced = has_corner_publish_time(&note_item("n2", "标题", "正文", 1, "作者"), "  3天前  ");
    let rows = xhs_cli::api::search::map_search_items(&json!({"data": {"items": [spaced]}}));
    assert_eq!(rows[0].publish_time_text, "3天前", "角标文本应 trim");

    let exact16 = "字".repeat(16);
    let ok16 = has_corner_publish_time(&note_item("n3", "标题", "正文", 1, "作者"), &exact16);
    let rows = xhs_cli::api::search::map_search_items(&json!({"data": {"items": [ok16]}}));
    assert_eq!(rows[0].publish_time_text, exact16, "16 个 Unicode 字符应保留");

    let over17 = "字".repeat(17);
    let bad17 = has_corner_publish_time(&note_item("n4", "标题", "正文", 1, "作者"), &over17);
    let rows = xhs_cli::api::search::map_search_items(&json!({"data": {"items": [bad17]}}));
    assert_eq!(rows[0].publish_time_text, "", "无 time 时间戳且角标超长时保持空串（Spec §64.4）");

    let mut bad17_with_ts = has_corner_publish_time(&note_item("n4b", "标题", "正文", 1, "作者"), &over17);
    bad17_with_ts["note_card"]["time"] = json!(1_700_000_000_000_i64);
    let rows = xhs_cli::api::search::map_search_items(&json!({"data": {"items": [bad17_with_ts]}}));
    assert_ne!(rows[0].publish_time_text, over17, "17 字角标必须拒绝，回退时间戳格式化");
    assert_eq!(rows[0].publish_time_text, "2023-11-15");

    // 首个 publish_time 超长时跳过它找下一个合法 publish_time，绝不读 ubt_sig_token。
    let mut multi = note_item("n5", "标题", "正文", 1, "作者");
    multi["note_card"]["time"] = json!(0);
    multi["note_card"]["corner_tag_info"] = json!([
        {"type": "ubt_sig_token", "text": "RAbGN23tpB4vjwki4gX44pWHRJe2"},
        {"type": "publish_time", "text": "这是一个非常非常非常非常非常非常非常非常长的加密串乱码令牌"},
        {"type": "publish_time", "text": " 07-30 "}
    ]);
    let rows = xhs_cli::api::search::map_search_items(&json!({"data": {"items": [multi]}}));
    assert_eq!(rows[0].publish_time_text, "07-30", "超长角标应跳过并取下一个合法 publish_time");
}

#[tokio::test]
async fn first_page_unconfirmed_empty_probe_gets_notes_on_page2() {
    let _lock = ENV_LOCK.lock().await;
    let mock = spawn_search_mock(|seq, _body| {
        if seq == 0 {
            (200, page_body(Vec::new(), json!(true)), vec![])
        } else {
            (
                200,
                page_body(vec![note_item("probe-hit", "补探命中", "正文", 5, "作者")], json!(false)),
                vec![],
            )
        }
    });
    let _guard = install_env(&mock.base_url);
    let (mut s, home) = mock_session("probe-p2-hit");

    let out = search_notes_with_opts(
        &mut s,
        "咖啡",
        10,
        &SearchFilterOpts::default(),
        &default_local(),
    )
    .await
    .expect("应 Ok");
    assert_eq!(mock.search_post_count(), 2, "首页未确认空包必须补探第 2 页");
    assert_eq!(out.business_requests, 2);
    assert_eq!(out.pages_fetched, 2);
    assert_eq!(out.rows.len(), 1);
    assert_eq!(out.rows[0].id, "probe-hit");
    assert_eq!(out.abort_exit_code, None);
    assert!(!out.partial);
    let reqs = mock.search_reqs();
    let b1: Value = serde_json::from_str(&reqs[0].body).unwrap();
    let b2: Value = serde_json::from_str(&reqs[1].body).unwrap();
    assert_eq!(b1["page"], json!(1));
    assert_eq!(b2["page"], json!(2));
    assert_eq!(b1["search_id"], b2["search_id"], "补探必须沿用同一 search_id");
    assert_eq!(b1["session_id"], b2["session_id"], "补探必须沿用同一 session_id");
    assert!(!out.last_page_explicit_empty, "第 2 页非空页 is_explicit_empty_search 为 false");
    let _ = std::fs::remove_dir_all(&home);
}

#[tokio::test]
async fn first_page_unconfirmed_empty_probe_still_unconfirmed_empty_stops_at_2() {
    let _lock = ENV_LOCK.lock().await;
    let mock = spawn_search_mock(|_seq, _body| {
        (200, page_body(Vec::new(), json!(true)), vec![])
    });
    let _guard = install_env(&mock.base_url);
    let (mut s, home) = mock_session("probe-p2-unconfirmed");

    let out = search_notes_with_opts(
        &mut s,
        "咖啡",
        10,
        &SearchFilterOpts::default(),
        &default_local(),
    )
    .await
    .expect("应 Ok");
    assert_eq!(mock.search_post_count(), 2, "补探第 2 页仍空必须停止，绝不发第 3 次");
    assert_eq!(out.business_requests, 2);
    assert!(out.rows.is_empty());
    assert!(!out.last_page_explicit_empty, "第 2 页 has_more:true + items:[] → 未确认空");
    assert_eq!(out.abort_exit_code, None);
    let _ = std::fs::remove_dir_all(&home);
}

#[tokio::test]
async fn first_page_unconfirmed_empty_probe_page2_explicit_false() {
    let _lock = ENV_LOCK.lock().await;
    let mock = spawn_search_mock(|seq, _body| {
        if seq == 0 {
            (200, page_body(Vec::new(), json!(true)), vec![])
        } else {
            (200, page_body(Vec::new(), json!(false)), vec![])
        }
    });
    let _guard = install_env(&mock.base_url);
    let (mut s, home) = mock_session("probe-p2-explicit");

    let out = search_notes_with_opts(
        &mut s,
        "咖啡",
        10,
        &SearchFilterOpts::default(),
        &default_local(),
    )
    .await
    .expect("应 Ok");
    assert_eq!(mock.search_post_count(), 2);
    assert!(out.rows.is_empty());
    assert!(out.last_page_explicit_empty, "第 2 页 has_more:false + items:[] → 显式空");
    assert!(!out.saw_non_note_or_empty_items);
    let _ = std::fs::remove_dir_all(&home);
}

#[tokio::test]
async fn first_page_empty_items_missing_has_more_also_probes_page2_once() {
    let _lock = ENV_LOCK.lock().await;
    let page1 = json!({"success": true, "code": 0, "data": {"items": []}}).to_string();
    let page2 = json!({"success": true, "code": 0, "data": {"items": []}}).to_string();
    let mock = spawn_search_mock(move |seq, _body| {
        if seq == 0 {
            (200, page1.clone(), vec![])
        } else {
            (200, page2.clone(), vec![])
        }
    });
    let _guard = install_env(&mock.base_url);
    let (mut s, home) = mock_session("probe-missing-hm");

    let out = search_notes_with_opts(
        &mut s,
        "咖啡",
        10,
        &SearchFilterOpts::default(),
        &default_local(),
    )
    .await
    .expect("应 Ok");
    assert_eq!(mock.search_post_count(), 2, "has_more 缺失同样属于未确认空包，补探 1 次后停止");
    assert!(out.rows.is_empty());
    assert!(!out.last_page_explicit_empty);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn is_explicit_empty_search_truth_table() {
    use xhs_cli::api::search::is_explicit_empty_search;
    // has_more:false + items:[] → true
    assert!(is_explicit_empty_search(&json!({"data": {"has_more": false, "items": []}})));
    // items 缺失 / null + has_more:0 / "false" → false（Ruling-P3：仅 items 为空数组才算）
    assert!(!is_explicit_empty_search(&json!({"data": {"has_more": 0}})));
    assert!(!is_explicit_empty_search(&json!({"data": {"has_more": "false", "items": null}})));
    assert!(!is_explicit_empty_search(&json!({"data": {"has_more": "0"}})));
    assert!(is_explicit_empty_search(&json!({"data": {"has_more": false, "items": []}})));
    // items:[] + has_more:true → false；has_more 缺失 → false；has_more:1 / "true" → false
    assert!(!is_explicit_empty_search(&json!({"data": {"has_more": true, "items": []}})));
    assert!(!is_explicit_empty_search(&json!({"data": {"items": []}})));
    assert!(!is_explicit_empty_search(&json!({"data": {"has_more": 1, "items": []}})));
    assert!(!is_explicit_empty_search(&json!({"data": {"has_more": "true", "items": []}})));
    assert!(!is_explicit_empty_search(&json!({"data": {"has_more": null, "items": []}})));
    // items 非空（含非笔记卡）→ false
    assert!(!is_explicit_empty_search(&json!({"data": {"has_more": false, "items": [{"type": "live"}]}})));
    // items 非数组（数字/对象）→ false
    assert!(!is_explicit_empty_search(&json!({"data": {"has_more": false, "items": 0}})));
    assert!(!is_explicit_empty_search(&json!({"data": {"has_more": false, "items": {}}})));
    // data 非对象 / 缺失 / 根非对象 → false
    assert!(!is_explicit_empty_search(&json!({"data": null, "has_more": false})));
    assert!(!is_explicit_empty_search(&json!({"data": [], "has_more": false})));
    assert!(!is_explicit_empty_search(&json!({"data": "x"})));
    assert!(!is_explicit_empty_search(&json!({"has_more": false, "items": []})));
    assert!(!is_explicit_empty_search(&json!([])));
}

#[tokio::test]
async fn search_notes_with_budget_respects_max_requests_3() {
    use xhs_cli::api::search::search_notes_with_budget;
    let _lock = ENV_LOCK.lock().await;
    let mock = spawn_search_mock(|seq, _body| {
        (200, page_body(full_page(&format!("b{seq}"), 5), json!(true)), vec![])
    });
    let _guard = install_env(&mock.base_url);
    let (mut s, home) = mock_session("budget-3");

    let out = search_notes_with_budget(
        &mut s,
        "咖啡",
        100,
        &SearchFilterOpts::default(),
        &default_local(),
        3,
    )
    .await
    .expect("应 Ok");
    assert_eq!(mock.search_post_count(), 3, "max_requests=3 且一直 has_more:true 必须恰好 3 次 POST");
    assert_eq!(out.business_requests, 3);
    assert_eq!(out.pages_fetched, 3);
    let _ = std::fs::remove_dir_all(&home);
}

#[tokio::test]
async fn search_notes_with_budget_max_requests_1_forbids_probe() {
    use xhs_cli::api::search::search_notes_with_budget;
    let _lock = ENV_LOCK.lock().await;
    let mock = spawn_search_mock(|_seq, _body| {
        (200, page_body(Vec::new(), json!(true)), vec![])
    });
    let _guard = install_env(&mock.base_url);
    let (mut s, home) = mock_session("budget-1-no-probe");

    let out = search_notes_with_budget(
        &mut s,
        "咖啡",
        100,
        &SearchFilterOpts::default(),
        &default_local(),
        1,
    )
    .await
    .expect("应 Ok");
    assert_eq!(mock.search_post_count(), 1, "预算耗尽时不得再补探第 2 页");
    assert_eq!(out.business_requests, 1);
    assert!(!out.last_page_explicit_empty);
    let _ = std::fs::remove_dir_all(&home);
}

// ---------- 常量与纯函数 ----------

#[test]
fn page_and_request_caps_are_ten_and_thirty() {
    assert_eq!(MAX_SEARCH_PAGES, 10, "页数上限必须是 10");
    assert_eq!(MAX_TOTAL_SEARCH_REQUESTS, 30, "跨关键词总请求上限必须是 30");
}

#[test]
fn parse_search_raw_count_reads_unfiltered_items_len() {
    let v: Value = serde_json::from_str(&page_body(full_page("a", 1), json!(true))).unwrap();
    assert_eq!(parse_search_raw_count(&v), 20);
    assert_eq!(parse_search_raw_count(&json!({"data": {"items": []}})), 0);
    assert_eq!(parse_search_raw_count(&json!({"data": {}})), 0, "缺 items 键 → 0");
    assert_eq!(parse_search_raw_count(&json!({"data": {"items": {}}})), 0, "items 非数组 → 0");
    assert_eq!(parse_search_raw_count(&json!({})), 0);
}

#[test]
fn is_valid_note_search_item_rules() {
    let note = json!({"model_type": "note", "id": "n1", "note_card": {"display_title": "t"}});
    assert!(is_valid_note_search_item(&note), "model_type=note + 非空 id → true");

    let hot = json!({"model_type": "hot_query", "id": "h1", "note_card": {"display_title": "t"}});
    assert!(!is_valid_note_search_item(&hot), "model_type=hot_query 必须剔除");

    let no_mt = json!({"id": "n2", "note_card": {"display_title": "t"}});
    assert!(is_valid_note_search_item(&no_mt), "model_type 缺失 + 非空 id + 非空 note_card → true");

    let empty_mt = json!({"model_type": "", "id": "n3", "note_card": {"display_title": "t"}});
    assert!(is_valid_note_search_item(&empty_mt), "model_type 空串不剔除");

    let empty_id = json!({"model_type": "note", "id": "", "note_card": {"display_title": "t"}});
    assert!(!is_valid_note_search_item(&empty_id), "id 空串 → false");

    let no_id = json!({"model_type": "note", "note_card": {"display_title": "t"}});
    assert!(!is_valid_note_search_item(&no_id), "id 缺失 → false");

    let other_mt = json!({"model_type": "ad", "id": "n4"});
    assert!(!is_valid_note_search_item(&other_mt), "任何明确非空且 != note 的 model_type 都剔除");

    assert!(!is_valid_note_search_item(&json!("不是对象")), "非对象 → false");
}

fn row_with(user: &str) -> SearchRow {
    SearchRow {
        id: "n1".to_string(),
        share: "tok".to_string(),
        title: "标题".to_string(),
        user: user.to_string(),
        r#type: "normal".to_string(),
        liked: 0,
        collected: 0,
        comments: 0,
        images: 0,
        ..Default::default()
    }
}

#[test]
fn author_group_key_falls_back_to_nickname_then_index() {
    let named = row_with("作者甲");
    assert_eq!(author_group_key(&named, 0), "n:作者甲", "无 user_id 时用昵称");
    assert_eq!(author_group_key(&named, 7), "n:作者甲", "有昵称时与序号无关");

    let anon0 = author_group_key(&row_with(""), 0);
    let anon1 = author_group_key(&row_with(""), 1);
    assert_eq!(anon0, "anon:0");
    assert_eq!(anon1, "anon:1");
    assert_ne!(anon0, anon1, "两条不同序号的无作者行不得得到相同键");
}

// ---------- 单页原语 ----------

#[tokio::test]
async fn single_page_posts_exactly_once_and_keeps_caller_ids() {
    let _lock = ENV_LOCK.lock().await;
    let items = {
        let mut v = vec![
            note_item("n1", "标题一", "正文", 10, "作者甲"),
            note_item("n2", "标题二", "正文", 20, "作者乙"),
            note_item("n3", "标题三", "正文", 30, "作者丙"),
        ];
        v.push(json!({"model_type": "hot_query", "id": "hq1", "note_card": {"display_title": "热搜"}}));
        v
    };
    let mock = spawn_search_mock(move |_seq, _body| {
        (200, page_body(items.clone(), json!(true)), vec![])
    });
    let _guard = install_env(&mock.base_url);
    let (mut s, home) = mock_session("single");

    let (cards, has_more) = search_notes_page_typed(
        &mut s,
        "咖啡",
        1,
        "SID-CALLER",
        "SESSION-CALLER",
        &SearchFilterOpts::default(),
    )
    .await
    .expect("单页原语应 Ok");

    assert_eq!(mock.search_post_count(), 1, "单页原语必须恰好 1 次 POST（不重试）");
    let bodies = mock.search_bodies();
    assert_eq!(bodies[0]["search_id"], "SID-CALLER", "不得生成 search_id");
    assert_eq!(bodies[0]["session_id"], "SESSION-CALLER", "不得生成 session_id");
    assert_eq!(bodies[0]["keyword"], "咖啡");
    assert_eq!(cards.len(), 3, "hot_query 必须被过滤掉（4 条原始 → 3 条有效）");
    assert!(cards.iter().all(|c| c["model_type"] == "note"));
    assert!(has_more, "has_more 由 parse_search_has_more 计算");

    let _ = std::fs::remove_dir_all(&home);
}

#[tokio::test]
async fn single_page_clamps_page_zero_to_one_and_reports_has_more_false() {
    let _lock = ENV_LOCK.lock().await;
    let mock = spawn_search_mock(|_seq, _body| {
        (200, page_body(vec![note_item("n1", "标题", "正文", 1, "作者")], json!(false)), vec![])
    });
    let _guard = install_env(&mock.base_url);
    let (mut s, home) = mock_session("clamp");

    let (cards, has_more) = search_notes_page_typed(
        &mut s,
        "咖啡",
        0,
        "sid",
        "sess",
        &SearchFilterOpts::default(),
    )
    .await
    .expect("应 Ok");

    assert_eq!(mock.search_bodies()[0]["page"], 1, "page 传 0 必须按 1 处理");
    assert_eq!(cards.len(), 1);
    assert!(!has_more);
    let _ = std::fs::remove_dir_all(&home);
}

#[tokio::test]
async fn single_page_returns_empty_vec_for_explicit_empty_items() {
    let _lock = ENV_LOCK.lock().await;
    let mock = spawn_search_mock(|_seq, _body| (200, page_body(Vec::new(), json!(false)), vec![]));
    let _guard = install_env(&mock.base_url);
    let (mut s, home) = mock_session("empty");

    let (cards, has_more) = search_notes_page_typed(
        &mut s,
        "无结果词",
        1,
        "sid",
        "sess",
        &SearchFilterOpts::default(),
    )
    .await
    .expect("空 items 是正常零结果，绝不能是 Err");
    assert!(cards.is_empty());
    assert!(!has_more);
    assert_eq!(mock.search_post_count(), 1);
    let _ = std::fs::remove_dir_all(&home);
}

#[tokio::test]
async fn drift_takes_priority_over_filtering_and_returns_business_error() {
    let _lock = ENV_LOCK.lock().await;
    let drift_items: Vec<Value> = (0..6).map(|i| json!({"junk": format!("x{i}")})).collect();
    let mock = spawn_search_mock(move |_seq, _body| {
        (200, page_body(drift_items.clone(), json!(false)), vec![])
    });
    let _guard = install_env(&mock.base_url);
    let (mut s, home) = mock_session("drift");

    let err = search_notes_page_typed(
        &mut s,
        "咖啡",
        1,
        "sid",
        "sess",
        &SearchFilterOpts::default(),
    )
    .await
    .expect_err("6 个既无 id 也无 note_card 的元素必须判漂移");

    assert_eq!(err.kind, ErrorKind::Business, "漂移必须退 1（Business），绝不按零结果处理");
    assert_eq!(xhs_cli::error::exit_code_of(&err), 1);
    assert!(err.message.contains("响应结构异常"), "message={}", err.message);
    assert_eq!(mock.search_post_count(), 1, "漂移不得触发重试或补页");
    let _ = std::fs::remove_dir_all(&home);
}

// ---------- 多页循环 ----------

#[tokio::test]
async fn paging_reuses_one_search_id_and_one_session_id_across_pages() {
    let _lock = ENV_LOCK.lock().await;
    let mock = spawn_search_mock(|seq, _body| {
        let prefix = format!("p{seq}");
        (200, page_body(full_page(&prefix, 10), json!(true)), vec![])
    });
    let _guard = install_env(&mock.base_url);
    let (mut s, home) = mock_session("consistency");

    let outcome = search_notes_with_opts(
        &mut s,
        "咖啡",
        50,
        &SearchFilterOpts::default(),
        &default_local(),
    )
    .await
    .expect("应 Ok");

    let bodies = mock.search_bodies();
    assert_eq!(bodies.len(), 3, "2 页 40 条不够 50，第 3 页凑够后必须停");
    let search_ids: Vec<&str> = bodies.iter().map(|b| b["search_id"].as_str().unwrap()).collect();
    let session_ids: Vec<&str> = bodies.iter().map(|b| b["session_id"].as_str().unwrap()).collect();
    assert!(
        search_ids.windows(2).all(|w| w[0] == w[1]),
        "search_id 必须跨页完全相同: {search_ids:?}"
    );
    assert!(
        session_ids.windows(2).all(|w| w[0] == w[1]),
        "session_id 必须跨页完全相同（现实现每页重新 uuid_v4 会挂）: {session_ids:?}"
    );
    assert!(!search_ids[0].is_empty() && !session_ids[0].is_empty());
    let pages: Vec<i64> = bodies.iter().map(|b| b["page"].as_i64().unwrap()).collect();
    assert_eq!(pages, vec![1, 2, 3], "页码必须递增");

    assert_eq!(outcome.pages_fetched, 3);
    assert_eq!(outcome.business_requests, 3);
    assert_eq!(outcome.rows.len(), 50, "凑够 count 必须截断");
    assert!(!outcome.partial, "凑够 count 不是 partial");
    assert_eq!(outcome.abort_exit_code, None);
    assert!(outcome.warnings.is_empty());
    assert!(!outcome.last_page_explicit_empty);
    assert!(outcome.saw_non_note_or_empty_items, "saw_non_note_or_empty_items 在原始 items 非空（raw_len>0）时即置 true");
    let _ = std::fs::remove_dir_all(&home);
}

#[tokio::test]
async fn page_cap_stops_at_max_search_pages_without_partial() {
    let _lock = ENV_LOCK.lock().await;
    let mock = spawn_search_mock(|seq, _body| {
        let prefix = format!("p{seq}");
        (200, page_body(full_page(&prefix, 10), json!(true)), vec![])
    });
    let _guard = install_env(&mock.base_url);
    let (mut s, home) = mock_session("cap");

    let outcome = search_notes_with_opts(
        &mut s,
        "咖啡",
        300,
        &SearchFilterOpts::default(),
        &default_local(),
    )
    .await
    .expect("应 Ok");

    assert!(
        mock.search_post_count() <= MAX_SEARCH_PAGES as usize,
        "POST 总数不得超过页数上限: {}",
        mock.search_post_count()
    );
    assert_eq!(mock.search_post_count(), 10);
    assert_eq!(outcome.pages_fetched, 10);
    assert_eq!(outcome.business_requests, 10);
    assert_eq!(outcome.rows.len(), 200, "10 页 × 20 条");
    assert!(!outcome.partial, "达页数上限不算 partial");
    assert_eq!(outcome.abort_exit_code, None);
    let _ = std::fs::remove_dir_all(&home);
}

#[tokio::test]
async fn count_zero_makes_zero_requests() {
    let _lock = ENV_LOCK.lock().await;
    let mock = spawn_search_mock(|_seq, _body| {
        (200, page_body(full_page("x", 1), json!(true)), vec![])
    });
    let _guard = install_env(&mock.base_url);
    let (mut s, home) = mock_session("zero");

    let outcome = search_notes_with_opts(
        &mut s,
        "咖啡",
        0,
        &SearchFilterOpts::default(),
        &default_local(),
    )
    .await
    .expect("count==0 必须 Ok");

    assert_eq!(mock.search_post_count(), 0, "count==0 不得发任何请求");
    assert_eq!(outcome.pages_fetched, 0);
    assert_eq!(outcome.business_requests, 0);
    assert!(outcome.rows.is_empty());
    assert!(!outcome.partial);
    let _ = std::fs::remove_dir_all(&home);
}

#[tokio::test]
async fn has_more_false_stops_after_first_page() {
    let _lock = ENV_LOCK.lock().await;
    let mock = spawn_search_mock(|_seq, _body| {
        (200, page_body(full_page("only", 5), json!(false)), vec![])
    });
    let _guard = install_env(&mock.base_url);
    let (mut s, home) = mock_session("nomore");

    let outcome = search_notes_with_opts(
        &mut s,
        "咖啡",
        100,
        &SearchFilterOpts::default(),
        &default_local(),
    )
    .await
    .expect("应 Ok");
    assert_eq!(mock.search_post_count(), 1, "has_more=false 必须停止翻页");
    assert_eq!(outcome.rows.len(), 20);
    assert!(!outcome.partial);
    let _ = std::fs::remove_dir_all(&home);
}

#[tokio::test]
async fn empty_items_page_marks_last_page_explicit_empty_and_stops() {
    let _lock = ENV_LOCK.lock().await;
    let mock = spawn_search_mock(|seq, _body| {
        if seq == 0 {
            (200, page_body(full_page("p0", 5), json!(true)), vec![])
        } else {
            (200, page_body(Vec::new(), json!(true)), vec![])
        }
    });
    let _guard = install_env(&mock.base_url);
    let (mut s, home) = mock_session("explicit-empty");

    let outcome = search_notes_with_opts(
        &mut s,
        "咖啡",
        100,
        &SearchFilterOpts::default(),
        &default_local(),
    )
    .await
    .expect("应 Ok");
    assert_eq!(mock.search_post_count(), 2, "上一页 raw_items 非空才允许再翻一页");
    // Spec §73.1 契约修订：last_page_explicit_empty 改为记录 is_explicit_empty_search 判定值，
    // 第 2 页 items:[] 但 has_more:true 属于「未确认空包」，应为 false（原为 true）。
    assert!(!outcome.last_page_explicit_empty, "has_more:true 未确认零结果，不应标记显式空");
    assert!(outcome.saw_non_note_or_empty_items, "第 1 页 raw_len=5>0，按新语义应标记 saw_non_note_or_empty_items");
    assert_eq!(outcome.rows.len(), 20);
    let _ = std::fs::remove_dir_all(&home);
}

#[tokio::test]
async fn page_of_only_non_notes_marks_saw_non_note_or_empty_items() {
    let _lock = ENV_LOCK.lock().await;
    let mock = spawn_search_mock(|seq, _body| {
        if seq == 0 {
            let hot: Vec<Value> = (0..3)
                .map(|i| json!({"model_type": "hot_query", "id": format!("h{i}"), "note_card": {"display_title": "热搜"}}))
                .collect();
            (200, page_body(hot, json!(true)), vec![])
        } else {
            (200, page_body(full_page("p1", 5), json!(false)), vec![])
        }
    });
    let _guard = install_env(&mock.base_url);
    let (mut s, home) = mock_session("non-note");

    let outcome = search_notes_with_opts(
        &mut s,
        "咖啡",
        100,
        &SearchFilterOpts::default(),
        &default_local(),
    )
    .await
    .expect("应 Ok");
    assert!(outcome.saw_non_note_or_empty_items, "raw_len>0 且过滤后为空必须标记");
    assert!(!outcome.last_page_explicit_empty);
    assert_eq!(outcome.rows.len(), 20, "过滤掉非笔记后应继续翻页");
    let _ = std::fs::remove_dir_all(&home);
}

// ---------- 风控 / 登录失效中断 ----------

#[tokio::test]
async fn risk_blocked_on_second_page_keeps_rows_and_exit_5() {
    let _lock = ENV_LOCK.lock().await;
    let mock = spawn_search_mock(|seq, _body| {
        if seq == 0 {
            (200, page_body(full_page("p0", 10), json!(true)), vec![])
        } else {
            (
                461,
                r#"{"success":false,"code":300012,"msg":"risk"}"#.to_string(),
                vec![
                    ("verifytype".to_string(), "60".to_string()),
                    ("verifyuuid".to_string(), "s-1".to_string()),
                ],
            )
        }
    });
    let _guard = install_env(&mock.base_url);
    let (mut s, home) = mock_session("risk-2nd");

    let outcome = search_notes_with_opts(
        &mut s,
        "咖啡",
        100,
        &SearchFilterOpts::default(),
        &default_local(),
    )
    .await
    .expect("第 2 页风控必须保留已抓 rows 并 Ok");

    assert_eq!(outcome.rows.len(), 20, "必须保留第 1 页的 20 条");
    assert_eq!(outcome.abort_exit_code, Some(5), "风控退 5");
    assert!(outcome.partial, "中断必须 partial=true");
    assert!(!outcome.warnings.is_empty(), "中断必须留 warning");
    assert_eq!(outcome.pages_fetched, 1);
    assert_eq!(mock.search_post_count(), 2, "风控后不得重试");
    let _ = std::fs::remove_dir_all(&home);
}

#[tokio::test]
async fn risk_blocked_on_first_page_returns_err() {
    let _lock = ENV_LOCK.lock().await;
    let mock = spawn_search_mock(|_seq, _body| {
        (
            461,
            r#"{"success":false,"code":300012,"msg":"risk"}"#.to_string(),
            vec![("verifytype".to_string(), "60".to_string())],
        )
    });
    let _guard = install_env(&mock.base_url);
    let (mut s, home) = mock_session("risk-1st");

    let err = search_notes_with_opts(
        &mut s,
        "咖啡",
        5,
        &SearchFilterOpts::default(),
        &default_local(),
    )
    .await
    .expect_err("第 1 页风控必须直接 Err");
    assert_eq!(err.kind, ErrorKind::RiskBlocked);
    assert_eq!(xhs_cli::error::exit_code_of(&err), 5);
    assert_eq!(mock.search_post_count(), 1, "首页风控不重试");
    let _ = std::fs::remove_dir_all(&home);
}

#[tokio::test]
async fn login_expired_on_second_page_sets_exit_3() {
    let _lock = ENV_LOCK.lock().await;
    let mock = spawn_search_mock(|seq, _body| {
        if seq == 0 {
            (200, page_body(full_page("p0", 10), json!(true)), vec![])
        } else {
            (200, r#"{"success":false,"code":-100,"msg":"login"}"#.to_string(), vec![])
        }
    });
    let _guard = install_env(&mock.base_url);
    let (mut s, home) = mock_session("login-2nd");

    let outcome = search_notes_with_opts(
        &mut s,
        "咖啡",
        100,
        &SearchFilterOpts::default(),
        &default_local(),
    )
    .await
    .expect("第 2 页登录失效必须保留已抓 rows 并 Ok");
    assert_eq!(outcome.rows.len(), 20);
    assert_eq!(outcome.abort_exit_code, Some(3), "登录失效退 3");
    assert!(outcome.partial);
    let _ = std::fs::remove_dir_all(&home);
}


#[tokio::test]
async fn drift_on_second_page_keeps_rows_and_aborts_with_exit_1() {
    let _lock = ENV_LOCK.lock().await;
    let drift_items: Vec<Value> = (0..6).map(|i| json!({"junk": format!("x{i}")})).collect();
    let mock = spawn_search_mock(move |seq, _body| {
        if seq == 0 {
            (200, page_body(full_page("p0", 10), json!(true)), vec![])
        } else {
            (200, page_body(drift_items.clone(), json!(true)), vec![])
        }
    });
    let _guard = install_env(&mock.base_url);
    let (mut s, home) = mock_session("drift-2nd");

    let outcome = search_notes_with_opts(
        &mut s,
        "咖啡",
        100,
        &SearchFilterOpts::default(),
        &default_local(),
    )
    .await
    .expect("第 2 页漂移按「后续页失败」处理：保留已抓 rows 并 Ok");

    assert_eq!(outcome.rows.len(), 20, "必须保留第 1 页");
    assert!(outcome.partial);
    assert_eq!(outcome.abort_exit_code, Some(1), "漂移退 1，绝不退 4（零结果）");
    assert!(
        outcome.warnings.iter().any(|w| w.contains("响应结构异常")),
        "warning 必须点明结构异常: {:?}",
        outcome.warnings
    );
    assert_eq!(mock.search_post_count(), 2, "漂移后不得再翻页");
    let _ = std::fs::remove_dir_all(&home);
}

// ---------- C1：search_notes_typed 任何页失败都向上抛（防风控伪装成零结果） ----------

#[tokio::test]
async fn typed_risk_blocked_on_second_page_returns_err_exit_5() {
    let _lock = ENV_LOCK.lock().await;
    let mock = spawn_search_mock(|seq, _body| {
        if seq == 0 {
            (200, page_body(full_page("p0", 10), json!(true)), vec![])
        } else {
            (
                461,
                r#"{"success":false,"code":300012,"msg":"risk"}"#.to_string(),
                vec![
                    ("verifytype".to_string(), "60".to_string()),
                    ("verifyuuid".to_string(), "s-1".to_string()),
                ],
            )
        }
    });
    let _guard = install_env(&mock.base_url);
    let (mut s, home) = mock_session("typed-risk-2nd");

    let err = search_notes_typed(&mut s, "咖啡", 100)
        .await
        .expect_err("第 2 页风控必须向上抛 Err，旧调用点零改动即恢复熔断");
    assert_eq!(err.kind, ErrorKind::RiskBlocked);
    assert_eq!(xhs_cli::error::exit_code_of(&err), 5);
    assert_eq!(mock.search_post_count(), 2, "风控后不得重试");
    let _ = std::fs::remove_dir_all(&home);
}

#[tokio::test]
async fn typed_login_expired_on_second_page_returns_err_exit_3() {
    let _lock = ENV_LOCK.lock().await;
    let mock = spawn_search_mock(|seq, _body| {
        if seq == 0 {
            (200, page_body(full_page("p0", 10), json!(true)), vec![])
        } else {
            (200, r#"{"success":false,"code":-100,"msg":"login"}"#.to_string(), vec![])
        }
    });
    let _guard = install_env(&mock.base_url);
    let (mut s, home) = mock_session("typed-login-2nd");

    let err = search_notes_typed(&mut s, "咖啡", 100)
        .await
        .expect_err("第 2 页登录失效必须向上抛 Err");
    assert!(
        matches!(err.kind, ErrorKind::LoginExpired | ErrorKind::NotLoggedIn),
        "必须是登录类错误: {:?}",
        err.kind
    );
    assert_eq!(xhs_cli::error::exit_code_of(&err), 3);
    let _ = std::fs::remove_dir_all(&home);
}

#[tokio::test]
async fn typed_drift_on_second_page_returns_err_exit_1() {
    let _lock = ENV_LOCK.lock().await;
    // 真漂移形态：items 是数组但过半元素既无 id 也无 note_card（detect_search_drift 会报）。
    let drift_items: Vec<Value> = (0..6).map(|i| json!({"junk": format!("x{i}")})).collect();
    let mock = spawn_search_mock(move |seq, _body| {
        if seq == 0 {
            (200, page_body(full_page("p0", 10), json!(true)), vec![])
        } else {
            (200, page_body(drift_items.clone(), json!(true)), vec![])
        }
    });
    let _guard = install_env(&mock.base_url);
    let (mut s, home) = mock_session("typed-drift-2nd");

    let err = search_notes_typed(&mut s, "咖啡", 100)
        .await
        .expect_err("第 2 页结构漂移必须向上抛 Err，绝不退 4");
    assert_eq!(err.kind, ErrorKind::Business);
    assert_eq!(xhs_cli::error::exit_code_of(&err), 1);
    assert!(err.message.contains("响应结构异常"), "消息要点明结构异常: {}", err.message);
    let _ = std::fs::remove_dir_all(&home);
}

#[tokio::test]
async fn typed_empty_rows_then_risk_on_second_page_is_err_not_empty_ok() {
    let _lock = ENV_LOCK.lock().await;
    // 第 1 页整页 hot_query（rows 为空但 raw_len>0）+ 第 2 页风控：
    // 绝不能退化成 Ok(vec![])（那会被 CLI 当零结果退 4）。
    let mock = spawn_search_mock(|seq, _body| {
        if seq == 0 {
            let hot: Vec<Value> = (0..3)
                .map(|i| json!({"model_type": "hot_query", "id": format!("h{i}"), "note_card": {"display_title": "热搜"}}))
                .collect();
            (200, page_body(hot, json!(true)), vec![])
        } else {
            (
                461,
                r#"{"success":false,"code":300012,"msg":"risk"}"#.to_string(),
                vec![("verifytype".to_string(), "60".to_string())],
            )
        }
    });
    let _guard = install_env(&mock.base_url);
    let (mut s, home) = mock_session("typed-empty-then-risk");

    let err = search_notes_typed(&mut s, "咖啡", 10)
        .await
        .expect_err("rows 为空 + 第 2 页风控必须是 Err，不是 Ok(vec![])");
    assert_eq!(err.kind, ErrorKind::RiskBlocked);
    assert_eq!(xhs_cli::error::exit_code_of(&err), 5);
    let _ = std::fs::remove_dir_all(&home);
}

#[tokio::test]
async fn with_opts_risk_on_second_page_keeps_rows_and_sets_abort_error() {
    let _lock = ENV_LOCK.lock().await;
    let mock = spawn_search_mock(|seq, _body| {
        if seq == 0 {
            (200, page_body(full_page("p0", 10), json!(true)), vec![])
        } else {
            (
                461,
                r#"{"success":false,"code":300012,"msg":"risk"}"#.to_string(),
                vec![("verifytype".to_string(), "60".to_string())],
            )
        }
    });
    let _guard = install_env(&mock.base_url);
    let (mut s, home) = mock_session("opts-abort-error");

    let outcome = search_notes_with_opts(
        &mut s,
        "咖啡",
        100,
        &SearchFilterOpts::default(),
        &default_local(),
    )
    .await
    .expect("Task 6 入口仍要拿到部分结果：必须 Ok");

    assert_eq!(outcome.rows.len(), 20, "已抓 rows 必须保留");
    assert!(outcome.partial, "partial 必须为 true");
    assert_eq!(outcome.abort_exit_code, Some(5));
    let e = outcome.abort_error.as_ref().expect("abort_error 必须非 None");
    assert_eq!(e.kind, ErrorKind::RiskBlocked);
    assert_eq!(xhs_cli::error::exit_code_of(e), 5, "abort_exit_code 与 abort_error 同源");
    let _ = std::fs::remove_dir_all(&home);
}

// ---------- I1 / fix round 2：结构缺失 = 真结构漂移（Business 退 1，绝不退 4、绝不发 suggests） ----------

/// 三种「取不到数组」形态（都带成功信封，`classify_response` 放行 → 真结构漂移）。
fn i1_broken_shapes() -> [(&'static str, String); 3] {
    [
        (
            "items 是对象",
            json!({"success": true, "code": 0, "data": {"has_more": true, "items": {"a": 1}}}).to_string(),
        ),
        (
            "items 是字符串",
            json!({"success": true, "code": 0, "data": {"has_more": true, "items": "oops"}}).to_string(),
        ),
        ("data 整体缺失", json!({"success": true, "code": 0}).to_string()),
    ]
}

#[tokio::test]
async fn first_page_items_not_array_returns_err_business_exit_1() {
    for (tag, body) in i1_broken_shapes() {
        let _lock = ENV_LOCK.lock().await;
        let mock = spawn_search_mock(move |_seq, _b| (200, body.clone(), vec![]));
        let _guard = install_env(&mock.base_url);
        let (mut s, home) = mock_session("i1-first-page");

        // `search_notes_with_opts`：第 1 页结构缺失 → pages_fetched == 0 → 直接 Err（退 1）。
        let err = search_notes_with_opts(
            &mut s,
            "咖啡",
            10,
            &SearchFilterOpts::default(),
            &default_local(),
        )
        .await
        .expect_err("{tag}：第 1 页结构缺失必须直接 Err");
        assert_eq!(err.kind, ErrorKind::Business, "{tag}");
        assert_eq!(xhs_cli::error::exit_code_of(&err), 1, "{tag}：退 1，绝不退 4");
        assert!(err.message.contains("响应结构异常"), "{tag}：{err:?}");

        // `search_notes_typed`（旧入口）同样必须 Err。
        let err2 = search_notes_typed(&mut s, "咖啡", 10)
            .await
            .expect_err("{tag}：search_notes_typed 必须 Err");
        assert_eq!(err2.kind, ErrorKind::Business, "{tag}");
        assert_eq!(xhs_cli::error::exit_code_of(&err2), 1, "{tag}");

        assert_eq!(mock.search_post_count(), 2, "{tag}：两次调用各恰好 1 次 POST");
        assert_eq!(mock.other_request_count(), 0, "{tag}：绝不发 suggests");
        let _ = std::fs::remove_dir_all(&home);
    }
}

#[tokio::test]
async fn second_page_items_not_array_keeps_rows_and_aborts_with_exit_1() {
    let _lock = ENV_LOCK.lock().await;
    let broken = json!({"success": true, "code": 0, "data": {"has_more": true, "items": {"a": 1}}}).to_string();
    let mock = spawn_search_mock(move |seq, _b| {
        if seq == 0 {
            (200, page_body(full_page("p0", 10), json!(true)), vec![])
        } else {
            (200, broken.clone(), vec![])
        }
    });
    let _guard = install_env(&mock.base_url);
    let (mut s, home) = mock_session("i1-second-page");

    let outcome = search_notes_with_opts(
        &mut s,
        "咖啡",
        100,
        &SearchFilterOpts::default(),
        &default_local(),
    )
    .await
    .expect("第 2 页结构缺失保留已抓 rows 并 Ok");

    assert_eq!(outcome.rows.len(), 20, "必须保留第 1 页");
    assert!(outcome.partial);
    assert_eq!(outcome.abort_exit_code, Some(1), "退 1，绝不退 4");
    let e = outcome.abort_error.as_ref().expect("abort_error 必须非 None");
    assert_eq!(e.kind, ErrorKind::Business);
    assert!(
        !outcome.last_page_explicit_empty,
        "结构缺失绝不能标记为显式空页（否则退 4）"
    );
    assert!(
        outcome.warnings.iter().any(|w| w.contains("data.items")),
        "warning 必须点明 data.items: {:?}",
        outcome.warnings
    );
    assert_eq!(mock.search_post_count(), 2, "结构缺失后不得再翻页");
    assert_eq!(mock.other_request_count(), 0, "绝不发 suggests");
    let _ = std::fs::remove_dir_all(&home);
}

#[tokio::test]
async fn typed_second_page_items_not_array_returns_err_exit_1() {
    let _lock = ENV_LOCK.lock().await;
    let broken = json!({"success": true, "code": 0, "data": {"has_more": true, "items": {"a": 1}}}).to_string();
    let mock = spawn_search_mock(move |seq, _b| {
        if seq == 0 {
            (200, page_body(full_page("p0", 10), json!(true)), vec![])
        } else {
            (200, broken.clone(), vec![])
        }
    });
    let _guard = install_env(&mock.base_url);
    let (mut s, home) = mock_session("i1-typed-second");

    let err = search_notes_typed(&mut s, "咖啡", 100)
        .await
        .expect_err("第 2 页结构缺失必须向上抛 Err");
    assert_eq!(err.kind, ErrorKind::Business);
    assert_eq!(xhs_cli::error::exit_code_of(&err), 1, "退 1，绝不退 4");
    assert_eq!(mock.other_request_count(), 0, "绝不发 suggests");
    let _ = std::fs::remove_dir_all(&home);
}

#[tokio::test]
async fn first_page_empty_items_array_is_still_ok_zero_result() {
    let _lock = ENV_LOCK.lock().await;
    let mock = spawn_search_mock(|_seq, _b| (200, page_body(Vec::new(), json!(false)), vec![]));
    let _guard = install_env(&mock.base_url);
    let (mut s, home) = mock_session("i1-real-empty");

    // 真零结果：正常退 4 语义不受影响。
    let rows = search_notes_typed(&mut s, "咖啡", 10)
        .await
        .expect("items: [] 是真零结果，必须 Ok");
    assert!(rows.is_empty());

    let outcome = search_notes_with_opts(
        &mut s,
        "咖啡",
        10,
        &SearchFilterOpts::default(),
        &default_local(),
    )
    .await
    .expect("应 Ok");
    assert!(outcome.last_page_explicit_empty, "items: [] 仍是真零结果信号");
    assert!(!outcome.partial, "显式空数组不算中断");
    assert!(outcome.abort_error.is_none(), "零结果不得有 abort_error");
    assert!(outcome.abort_exit_code.is_none(), "零结果不得有 abort_exit_code");
    assert!(
        !outcome.warnings.iter().any(|w| w.contains("data.items")),
        "显式空数组不得推结构缺失 warning: {:?}",
        outcome.warnings
    );
    assert_eq!(mock.other_request_count(), 0);
    let _ = std::fs::remove_dir_all(&home);
}
// ---------- 本地二次过滤 ----------

#[tokio::test]
async fn min_likes_keeps_paging_until_enough_rows() {
    let _lock = ENV_LOCK.lock().await;
    let mock = spawn_search_mock(|seq, _body| {
        if seq == 0 {
            (200, page_body(full_page("low", 10), json!(true)), vec![])
        } else {
            (200, page_body(full_page("high", 5000), json!(true)), vec![])
        }
    });
    let _guard = install_env(&mock.base_url);
    let (mut s, home) = mock_session("min-likes");

    let local = LocalFilterOpts { min_likes: Some(1000), exclude: Vec::new() };
    let outcome = search_notes_with_opts(
        &mut s,
        "咖啡",
        10,
        &SearchFilterOpts::default(),
        &local,
    )
    .await
    .expect("应 Ok");

    assert!(mock.search_post_count() >= 2, "第 1 页全低赞必须继续翻页");
    assert_eq!(outcome.rows.len(), 10, "第 2 页高赞凑够 count 后截断");
    assert!(outcome.rows.iter().all(|r| r.liked >= 1000), "min_likes 必须生效");
    assert!(outcome.rows.iter().all(|r| r.id.starts_with("high-")));
    let _ = std::fs::remove_dir_all(&home);
}

#[tokio::test]
async fn exclude_matches_title_or_desc_case_insensitively() {
    let _lock = ENV_LOCK.lock().await;
    let items = vec![
        note_item("keep", "正常笔记", "正文", 10, "作者"),
        note_item("hit-title", "这是广告推广", "正文", 10, "作者"),
        note_item("hit-desc", "正常标题", "内含 SPAM 内容", 10, "作者"),
        note_item("keep2", "另一篇", "正文", 10, "作者"),
    ];
    let mock = spawn_search_mock(move |_seq, _body| {
        (200, page_body(items.clone(), json!(false)), vec![])
    });
    let _guard = install_env(&mock.base_url);
    let (mut s, home) = mock_session("exclude");

    let local = LocalFilterOpts {
        min_likes: None,
        exclude: vec!["广告".to_string(), "spam".to_string()],
    };
    let outcome = search_notes_with_opts(
        &mut s,
        "咖啡",
        100,
        &SearchFilterOpts::default(),
        &local,
    )
    .await
    .expect("应 Ok");

    assert_eq!(ids_of(&outcome.rows), vec!["keep".to_string(), "keep2".to_string()]);
    assert_eq!(outcome.rows.len(), 2, "标题命中与 desc 命中（不区分大小写）各剔 1 条");
    let _ = std::fs::remove_dir_all(&home);
}

#[tokio::test]
async fn duplicates_and_empty_ids_are_dropped_keeping_first_occurrence() {
    let _lock = ENV_LOCK.lock().await;
    let mock = spawn_search_mock(|seq, _body| {
        if seq == 0 {
            let items = vec![
                note_item("dup", "首次出现", "正文", 10, "作者"),
                note_item("uniq-a", "标题A", "正文", 10, "作者"),
                note_item("", "空 id 应被剔除", "正文", 10, "作者"),
            ];
            (200, page_body(items, json!(true)), vec![])
        } else {
            let items = vec![
                note_item("dup", "第二次出现", "正文", 99, "作者"),
                note_item("uniq-b", "标题B", "正文", 10, "作者"),
            ];
            (200, page_body(items, json!(false)), vec![])
        }
    });
    let _guard = install_env(&mock.base_url);
    let (mut s, home) = mock_session("dedupe");

    let outcome = search_notes_with_opts(
        &mut s,
        "咖啡",
        100,
        &SearchFilterOpts::default(),
        &default_local(),
    )
    .await
    .expect("应 Ok");

    assert_eq!(
        ids_of(&outcome.rows),
        vec!["dup".to_string(), "uniq-a".to_string(), "uniq-b".to_string()],
        "跨页重复必须只保留首次，空 id 必须剔除"
    );
    assert_eq!(outcome.rows[0].title, "首次出现", "去重必须保留首次出现的那条");
    assert_eq!(outcome.rows[0].liked, 10);
    let _ = std::fs::remove_dir_all(&home);
}

#[tokio::test]
async fn min_likes_and_exclude_apply_in_order() {
    let _lock = ENV_LOCK.lock().await;
    let items = vec![
        note_item("low-ad", "低赞广告", "正文", 1, "作者"),
        note_item("high-ad", "高赞广告", "正文", 5000, "作者"),
        note_item("high-ok", "高赞正常", "正文", 5000, "作者"),
        note_item("low-ok", "低赞正常", "正文", 1, "作者"),
    ];
    let mock = spawn_search_mock(move |_seq, _body| {
        (200, page_body(items.clone(), json!(false)), vec![])
    });
    let _guard = install_env(&mock.base_url);
    let (mut s, home) = mock_session("order");

    let local = LocalFilterOpts {
        min_likes: Some(1000),
        exclude: vec!["广告".to_string()],
    };
    let outcome = search_notes_with_opts(
        &mut s,
        "咖啡",
        100,
        &SearchFilterOpts::default(),
        &local,
    )
    .await
    .expect("应 Ok");
    assert_eq!(ids_of(&outcome.rows), vec!["high-ok".to_string()]);
    let _ = std::fs::remove_dir_all(&home);
}

// ---------- 页间延迟 ----------

#[tokio::test]
async fn page_gap_zero_and_unparsable_skip_sleep() {
    for raw in ["0", "abc"] {
        let _lock = ENV_LOCK.lock().await;
        let mock = spawn_search_mock(|seq, _body| {
            let prefix = format!("p{seq}");
            (200, page_body(full_page(&prefix, 10), json!(true)), vec![])
        });
        let _guard = install_env(&mock.base_url);
        unsafe { std::env::set_var("XHS_SEARCH_PAGE_GAP_MS", raw); }
        let (mut s, home) = mock_session("gap-fast");

        let t0 = Instant::now();
        let outcome = search_notes_with_opts(
            &mut s,
            "咖啡",
            50,
            &SearchFilterOpts::default(),
            &default_local(),
        )
        .await
        .expect("应 Ok");
        let elapsed = t0.elapsed();
        assert_eq!(outcome.pages_fetched, 3);
        assert!(
            elapsed < Duration::from_millis(2000),
            "XHS_SEARCH_PAGE_GAP_MS={raw} 必须不 sleep（3 页 2 个间隔），实际 {elapsed:?}"
        );
        let _ = std::fs::remove_dir_all(&home);
    }
}

#[tokio::test]
async fn page_gap_unset_sleeps_between_pages() {
    let _lock = ENV_LOCK.lock().await;
    let mock = spawn_search_mock(|seq, _body| {
        let prefix = format!("p{seq}");
        (200, page_body(full_page(&prefix, 10), json!(true)), vec![])
    });
    let _guard = install_env(&mock.base_url);
    unsafe { std::env::remove_var("XHS_SEARCH_PAGE_GAP_MS"); }
    let (mut s, home) = mock_session("gap-default");

    let t0 = Instant::now();
    let outcome = search_notes_with_opts(
        &mut s,
        "咖啡",
        50,
        &SearchFilterOpts::default(),
        &default_local(),
    )
    .await
    .expect("应 Ok");
    let elapsed = t0.elapsed();
    assert_eq!(outcome.pages_fetched, 3);
    assert!(
        elapsed >= Duration::from_millis(2400),
        "未设置时间隔必须落在 1200..=2500（3 页 = 2 个间隔 ≥ 2400ms），实际 {elapsed:?}"
    );
    let _ = std::fs::remove_dir_all(&home);
}

// ---------- SearchPagesOutcome 默认值 ----------

#[test]
fn search_pages_outcome_default_is_all_empty() {
    let o = SearchPagesOutcome::default();
    assert!(o.rows.is_empty());
    assert!(!o.partial);
    assert_eq!(o.pages_fetched, 0);
    assert_eq!(o.business_requests, 0);
    assert!(o.warnings.is_empty());
    assert_eq!(o.abort_exit_code, None);
    assert!(o.abort_error.is_none(), "未中断时 abort_error 必须是 None");
    assert!(!o.last_page_explicit_empty);
    assert!(!o.saw_non_note_or_empty_items);
}

#[tokio::test]
async fn explicit_empty_page_is_accepted_by_budget_search() {
    let _lock = ENV_LOCK.lock().await;
    let mock = spawn_search_mock(|_seq, _body| {
        (
            200,
            r#"{"code":0,"success":true,"data":{"has_more":false,"items":[]}}"#.to_string(),
            vec![],
        )
    });
    let _guard = install_env(&mock.base_url);
    let (mut s, home) = mock_session("explicit-empty-budget");

    let out = search_notes_with_opts(
        &mut s,
        "咖啡",
        20,
        &SearchFilterOpts::default(),
        &default_local(),
    )
    .await
    .expect("显式空页应返回 Ok");

    assert!(out.rows.is_empty());
    assert!(out.abort_exit_code.is_none(), "显式空不得中断: {:?}", out.abort_exit_code);
    assert!(out.all_pages_explicit_empty, "所有页均为显式空");
    assert!(out.any_page_received, "已收到业务页响应");
    assert!(out.last_page_explicit_empty, "最近页为显式空");
    assert_eq!(mock.search_post_count(), 1, "显式空页不得触发第 2 页补探");
    let _ = std::fs::remove_dir_all(&home);
}

#[tokio::test]
async fn page_primitive_rejects_non_array_items_with_business_error() {
    let _lock = ENV_LOCK.lock().await;
    let mock = spawn_search_mock(|_seq, _body| {
        (
            200,
            r#"{"code":0,"success":true,"data":{"items":"bad","has_more":false}}"#.to_string(),
            vec![],
        )
    });
    let _guard = install_env(&mock.base_url);
    let (mut s, home) = mock_session("page-non-array-items");

    let err = search_notes_page_typed(
        &mut s,
        "咖啡",
        1,
        "sid",
        "sess",
        &SearchFilterOpts::default(),
    )
    .await
    .expect_err("data.items 非数组必须返回 Err");

    assert_eq!(xhs_cli::error::exit_code_of(&err), 1, "结构异常必须退 1: {err:?}");
    assert_eq!(mock.search_post_count(), 1);
    let _ = std::fs::remove_dir_all(&home);
}

#[tokio::test]
async fn saw_non_note_or_empty_items_tracks_raw_nonempty_and_note_candidates() {
    let _lock = ENV_LOCK.lock().await;
    let mock = spawn_search_mock(|_seq, _body| {
        (
            200,
            json!({
                "code": 0,
                "success": true,
                "data": {
                    "has_more": false,
                    "items": [{"model_type": "ad", "id": "ad1", "note_card": {}}]
                }
            })
            .to_string(),
            vec![],
        )
    });
    let _guard = install_env(&mock.base_url);
    let (mut s, home) = mock_session("ad-only-page");

    let out = search_notes_with_opts(
        &mut s,
        "咖啡",
        20,
        &SearchFilterOpts::default(),
        &default_local(),
    )
    .await
    .expect("广告卡片页应返回 Ok");

    assert!(out.saw_non_note_or_empty_items, "原始 items 非空应置 true");
    assert!(!out.saw_note_candidates, "广告非有效笔记卡");
    assert!(out.rows.is_empty());
    let _ = std::fs::remove_dir_all(&home);
}
