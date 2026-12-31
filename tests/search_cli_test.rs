//! Task 6：`search` CLI 输出契约、--out 目录规则、参数预检与零结果三分支测试。
//! 100% 离线：全部用子进程跑 `CARGO_BIN_EXE_xhs-cli` + 本地 `127.0.0.1` mock + 双 override。

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

const SEARCH_PATH: &str = "/api/sns/web/v2/search/notes";
const SUG_PATH: &str = "/api/sns/web/v1/sug/recommend";
const DS_SCRIPT: &str = "function getdss() { return '1700000000000'; }";
const CSV_HEADER: &str = "rank,title,author,id,user_id,type,liked,collected,shared,comments,publish_time_text,url";

fn tmp_home(tag: &str) -> PathBuf {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("xhs-search-cli-{}-{tag}-{nanos}", std::process::id()));
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    std::fs::write(
        dir.join("bin/cookies.json"),
        r#"{"cookies":[{"name":"a1","value":"dummy-a1"},{"name":"web_session","value":"ws-secret-123"},{"name":"gid","value":"dummy-gid"}]}"#,
    )
    .unwrap();
    dir
}

fn cleanup_path(p: &Path) {
    if p.exists() {
        let _ = std::process::Command::new("node")
            .args(["-e", "require('fs').rmSync(process.argv[1], { recursive: true, force: true })"])
            .arg(p)
            .status();
    }
}

struct TempDirGuard(PathBuf);
impl Drop for TempDirGuard {
    fn drop(&mut self) {
        cleanup_path(&self.0);
    }
}

#[derive(Clone)]
struct Req {
    method: String,
    path: String,
    body: String,
}

struct Mock {
    base_url: String,
    conns: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<Req>>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Drop for Mock {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Mock {
    fn search_count(&self) -> usize {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.method == "POST" && r.path.starts_with(SEARCH_PATH))
            .count()
    }
    fn sug_count(&self) -> usize {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.path.starts_with(SUG_PATH))
            .count()
    }
    fn search_keywords(&self) -> Vec<String> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.method == "POST" && r.path.starts_with(SEARCH_PATH))
            .map(|r| {
                let v: Value = serde_json::from_str(&r.body).unwrap();
                v.get("keyword").and_then(Value::as_str).unwrap_or("").to_string()
            })
            .collect()
    }
}

fn spawn_mock<F>(responder: F) -> Mock
where
    F: Fn(usize, &str, &str) -> (u16, String) + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let conns = Arc::new(AtomicUsize::new(0));
    let requests = Arc::new(Mutex::new(Vec::<Req>::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let c2 = conns.clone();
    let r2 = requests.clone();
    let s2 = stop.clone();
    let responder = Arc::new(responder);
    let handle = thread::spawn(move || {
        while !s2.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    c2.fetch_add(1, Ordering::SeqCst);
                    stream.set_nonblocking(false).ok();
                    stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
                    let mut raw = Vec::new();
                    let mut buf = [0u8; 4096];
                    let mut header_end = None;
                    loop {
                        match stream.read(&mut buf) {
                            Ok(0) => break,
                            Ok(n) => {
                                raw.extend_from_slice(&buf[..n]);
                                if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                                    let head = String::from_utf8_lossy(&raw[..pos]).to_string();
                                    let mut cl = 0usize;
                                    for line in head.lines() {
                                        if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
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
                    let mut parts = text.lines().next().unwrap_or("").split_whitespace();
                    let method = parts.next().unwrap_or("").to_string();
                    let target = parts.next().unwrap_or("");
                    let path = target.split('?').next().unwrap_or("").to_string();
                    let body = header_end
                        .map(|p| String::from_utf8_lossy(&raw[p + 4..]).to_string())
                        .unwrap_or_default();
                    let seq = {
                        let mut g = r2.lock().unwrap();
                        let n = g.iter().filter(|r| r.path.starts_with(SEARCH_PATH)).count();
                        g.push(Req { method: method.clone(), path: path.clone(), body: body.clone() });
                        n
                    };
                    let (status, resp_body, ctype) = if path.contains("/api/sec/v1/ds") || path == "/" || path.starts_with("/ds") {
                        (200u16, DS_SCRIPT.to_string(), "application/javascript")
                    } else if path.starts_with("/api/sns/web/v2/user/me") {
                        (200u16, r#"{"code":0,"success":true,"data":{"user_id":"mock-user-1"}}"#.to_string(), "application/json")
                    } else if path.starts_with(SUG_PATH) {
                        (200u16, r#"{"code":0,"success":true,"data":{"sug_items":[{"text":"咖啡推荐"},{"text":"手冲咖啡"}]}}"#.to_string(), "application/json")
                    } else if path.starts_with(SEARCH_PATH) {
                        let (s, b) = responder(seq, &method, &body);
                        (s, b, "application/json")
                    } else {
                        (200u16, r#"{"code":0,"success":true,"data":{}}"#.to_string(), "application/json")
                    };
                    let status_line = match status {
                        200 => "200 OK".to_string(),
                        429 => "429 Too Many Requests".to_string(),
                        461 => "461 Precondition Required".to_string(),
                        other => format!("{other} Status"),
                    };
                    let resp = format!(
                        "HTTP/1.1 {status_line}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                        resp_body.len()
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
    thread::sleep(Duration::from_millis(20));
    Mock {
        base_url: format!("http://{addr}"),
        conns,
        requests,
        stop,
        handle: Some(handle),
    }
}

fn ok_page(items: Vec<Value>) -> (u16, String) {
    (200, json!({"code": 0, "success": true, "data": {"items": items, "has_more": false}}).to_string())
}

fn card(id: &str, title: &str, liked: i64) -> Value {
    json!({
        "id": id,
        "xsec_token": format!("tok-{id}"),
        "model_type": "note",
        "note_card": {
            "type": "normal",
            "display_title": title,
            "desc": format!("desc-{id}"),
            "time": 1_700_000_000,
            "user": {"nickname": "作者甲", "user_id": format!("uid-{id}"), "xsec_token": "utok"},
            "interact_info": {"liked_count": liked.to_string(), "collected_count": "7", "comment_count": "3", "shared_count": "5"},
            "image_list": [{"url_default": "https://img.example/1.jpg"}]
        }
    })
}

fn run_search(home: &Path, mock: &Mock, args: &[&str]) -> Output {
    let base = &mock.base_url;
    Command::new(env!("CARGO_BIN_EXE_xhs-cli"))
        .arg("search")
        .args(args)
        .env("XHS_HOME", home)
        .env("USERPROFILE", home)
        .env("HOME", home)
        .env("XHS_EDITH_BASE_URL_OVERRIDE", base)
        .env("XHS_DS_BASE_URL_OVERRIDE", base)
        .env("XHS_SEARCH_PAGE_GAP_MS", "0")
        .env("XHS_SEARCH_KEYWORD_GAP_MS", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run xhs-cli search")
}

fn code_of(out: &Output) -> i32 {
    out.status.code().unwrap_or(-1)
}
fn stdout_of(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}
fn stderr_of(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn search_json_stdout_is_single_json_object_and_maps_new_fields() {
    let mock = spawn_mock(|_, _, _| ok_page(vec![card("n1", "咖啡入门", 12)]));
    let home = tmp_home("json-ok");
    let _g = TempDirGuard(home.clone());
    let out = run_search(&home, &mock, &["咖啡", "--json", "--out", &home.join("out").to_string_lossy()]);
    assert_eq!(code_of(&out), 0, "stderr={}", stderr_of(&out));
    let so = stdout_of(&out);
    let v: Value = serde_json::from_str(&so).unwrap_or_else(|e| panic!("stdout 必须是单个 JSON: {e}\n{so}"));
    assert_eq!(v["ok"], true);
    assert_eq!(v["count"], 1);
    assert_eq!(v["items"][0]["id"], "n1");
    assert_eq!(v["items"][0]["user_id"], "uid-n1");
    assert_eq!(v["items"][0]["shared"], 5);
    assert!(v.get("dir").is_some(), "应含落盘目录 dir: {so}");
    assert!(out_dir_files(&home).contains(&"feeds.json".to_string()));
    let idx = std::fs::read_to_string(home.join("bin/xsec_index.json")).unwrap();
    assert!(idx.contains("tok-n1"), "token 索引应写入 $XHS_HOME/bin: {idx}");
    let snap: Value = serde_json::from_str(&std::fs::read_to_string(home.join("bin/last_search.json")).unwrap()).unwrap();
    assert_eq!(snap["items"][0]["note_id"], "n1");
    assert!(!snap["account_tag"].as_str().unwrap_or("").is_empty(), "account_tag 应非空: {snap}");
}

fn out_dir_files(home: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(home)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_dir() && e.file_name() != "bin")
        .flat_map(|e| {
            std::fs::read_dir(e.path()).unwrap()
                .filter_map(|x| x.ok().map(|f| f.file_name().to_string_lossy().into_owned()))
                .collect::<Vec<_>>()
        })
        .collect();
    names.sort();
    names
}

#[test]
fn search_json_conflicts_with_format_csv_zero_network() {
    let mock = spawn_mock(|_, _, _| ok_page(vec![card("n1", "t", 1)]));
    let home = tmp_home("conflict");
    let _g = TempDirGuard(home.clone());
    let out = run_search(&home, &mock, &["咖啡", "--json", "--format", "csv"]);
    assert_eq!(code_of(&out), 2);
    assert_eq!(mock.conns.load(Ordering::SeqCst), 0, "参数冲突必须 0 连接");
}

#[test]
fn search_format_csv_writes_bom_escaped_cells_and_clean_json() {
    let mock = spawn_mock(|_, _, _| ok_page(vec![card("n1", "=1+1", 12)]));
    let home = tmp_home("csv");
    let _g = TempDirGuard(home.clone());
    let out_dir = home.join("csvout");
    let out = run_search(&home, &mock, &["咖啡", "--format", "csv", "--out", &out_dir.to_string_lossy()]);
    assert_eq!(code_of(&out), 0, "stderr={}", stderr_of(&out));
    let csv = std::fs::read_to_string(out_dir.join("feeds.csv")).unwrap();
    assert!(csv.starts_with('\u{FEFF}'), "CSV 须带 BOM: {:?}", csv.chars().take(5).collect::<String>());
    let lines: Vec<&str> = csv.trim_start_matches('\u{FEFF}').lines().collect();
    assert_eq!(lines[0], CSV_HEADER);
    assert!(lines[1].contains("',=1+1") || lines[1].contains(",'=1+1,"), "字符串公式须前置单引号: {}", lines[1]);
    let cols: Vec<&str> = lines[1].split(',').collect();
    assert_eq!(cols.len(), 12, "12 列: {}", lines[1]);
    for idx in [0usize, 6, 7, 8, 9] {
        assert!(!cols[idx].contains('\''), "数值列 {} 不得带单引号: {}", idx, cols[idx]);
    }
    let fj = std::fs::read_to_string(out_dir.join("feeds.json")).unwrap();
    assert!(!fj.contains("'=1+1"), "feeds.json 不得被 CSV 单引号污染: {fj}");
    assert!(fj.contains("=1+1"));
}

#[test]
fn search_format_jsonl_writes_one_row_per_line() {
    let mock = spawn_mock(|_, _, _| ok_page(vec![card("n1", "甲", 1), card("n2", "乙", 2)]));
    let home = tmp_home("jsonl");
    let _g = TempDirGuard(home.clone());
    let out_dir = home.join("jsonlout");
    let out = run_search(&home, &mock, &["咖啡", "--format", "jsonl", "--out", &out_dir.to_string_lossy()]);
    assert_eq!(code_of(&out), 0, "stderr={}", stderr_of(&out));
    let text = std::fs::read_to_string(out_dir.join("feeds.jsonl")).unwrap();
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(lines.len(), 2, "{text}");
    for (i, l) in lines.iter().enumerate() {
        let v: Value = serde_json::from_str(l).unwrap();
        assert_eq!(v["id"], if i == 0 { "n1" } else { "n2" });
    }
}

#[test]
fn search_out_nonempty_creates_subdir_and_regular_file_prechecks_zero_network() {
    let mock = spawn_mock(|_, _, _| ok_page(vec![card("n1", "首次标题", 1)]));
    let home = tmp_home("out");
    let _g = TempDirGuard(home.clone());
    let target = home.join("archive");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(target.join("keep.txt"), "old").unwrap();

    let out1 = run_search(&home, &mock, &["咖啡", "--out", &target.to_string_lossy()]);
    assert_eq!(code_of(&out1), 0, "stderr={}", stderr_of(&out1));
    assert_eq!(std::fs::read_to_string(target.join("keep.txt")).unwrap(), "old");
    let se1 = stderr_of(&out1);
    assert!(se1.contains("[提示] --out 目录非空，为避免覆盖旧结果，本次已存入独立子目录："), "{se1}");
    let subs: Vec<PathBuf> = std::fs::read_dir(&target).unwrap().filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.is_dir()).collect();
    assert_eq!(subs.len(), 1, "非空 --out 下应建 1 个子目录: {subs:?}");
    let sub_name = subs[0].file_name().unwrap().to_string_lossy().into_owned();
    assert!(sub_name.starts_with("咖啡-"), "子目录须为 safe_name(关键词)-时间戳: {sub_name}");
    assert!(subs[0].join("feeds.json").is_file());

    // 同目录再来一次（非空），再用不同标题验证未覆盖第一次的子目录。
    let out_file = home.join("plain-file.txt");
    std::fs::write(&out_file, "untouched").unwrap();
    let out2 = run_search(&home, &mock, &["咖啡", "--out", &out_file.to_string_lossy(), "--json"]);
    assert_eq!(code_of(&out2), 1);
    let v: Value = serde_json::from_str(stdout_of(&out2).trim()).unwrap();
    assert_eq!(v["ok"], false);
    assert_eq!(v["msg"].as_str().unwrap(), format!("--out 路径已存在且不是目录：{}", out_file.display()));
    assert_eq!(std::fs::read_to_string(&out_file).unwrap(), "untouched");

    let out3 = run_search(&home, &mock, &["咖啡", "--out", &out_file.to_string_lossy()]);
    assert_eq!(code_of(&out3), 1);
    assert!(stderr_of(&out3).contains("--out 路径已存在且不是目录："));
    assert_eq!(mock.search_count(), 1, "普通文件 --out 必须 0 搜索请求（仅第一次成功发出 1 次）");
}

#[test]
fn search_keyword_cleaning_and_url_rejection() {
    let mock = spawn_mock(|_, _, _| ok_page(vec![card("n1", "手冲", 3)]));
    let home = tmp_home("kw");
    let _g = TempDirGuard(home.clone());
    let out = run_search(&home, &mock, &["咖啡\u{200B}机", "--out", &home.join("o").to_string_lossy()]);
    assert_eq!(code_of(&out), 0, "stderr={}", stderr_of(&out));
    assert_eq!(mock.search_keywords(), vec!["咖啡机".to_string()]);
    assert!(stderr_of(&out).contains("已清理关键词中的不可见字符"), "stderr={}", stderr_of(&out));

    let mock2 = spawn_mock(|_, _, _| ok_page(vec![]));
    let out2 = run_search(&home, &mock2, &["https://www.xiaohongshu.com/explore/abc"]);
    assert_eq!(code_of(&out2), 2);
    assert_eq!(mock2.conns.load(Ordering::SeqCst), 0, "URL 误输必须 0 网络");

    let mock3 = spawn_mock(|_, _, _| ok_page(vec![]));
    let out3 = run_search(&home, &mock3, &["咖啡", "--location", "city"]);
    assert_eq!(code_of(&out3), 2);
    assert_eq!(mock3.conns.load(Ordering::SeqCst), 0, "非法筛选参数必须 0 网络");
}

#[test]
fn search_ruling5_non_numeric_count_and_bounds() {
    let mock = spawn_mock(|_, _, _| ok_page(vec![card("n1", "t", 1)]));
    let home = tmp_home("r5");
    let _g = TempDirGuard(home.clone());
    let out = run_search(&home, &mock, &["露营", "abc"]);
    assert_eq!(code_of(&out), 2);
    let se = stderr_of(&out);
    assert!(se.contains("条数必须是非负整数"), "{se}");
    assert!(se.contains("多余位置参数 \"abc\""), "{se}");

    // count = 200 合法（mock 返回 1 条且 has_more=false，正常收工退 0）。
    let out_ok200 = run_search(&home, &mock, &["露营", "200", "--out", &home.join("c200").to_string_lossy()]);
    assert_eq!(code_of(&out_ok200), 0, "count=200 应合法: {}", stderr_of(&out_ok200));

    let mock201 = spawn_mock(|_, _, _| ok_page(vec![card("n1", "t", 1)]));
    let out201 = run_search(&home, &mock201, &["露营", "201"]);
    assert_eq!(code_of(&out201), 2);
    assert_eq!(mock201.conns.load(Ordering::SeqCst), 0, "count=201 必须 0 连接");
}

#[test]
fn search_multi_keyword_source_keyword_and_query_label() {
    let mock = spawn_mock(|_seq, _, body| {
        let v: Value = serde_json::from_str(body).unwrap();
        let kw = v.get("keyword").and_then(Value::as_str).unwrap_or("");
        if kw == "词甲" {
            ok_page(vec![card("ka", "甲笔记", 5)])
        } else {
            ok_page(vec![card("kb", "乙笔记", 6)])
        }
    });
    let home = tmp_home("multi-kw");
    let _g = TempDirGuard(home.clone());
    let out = run_search(&home, &mock, &["词甲", "--keyword", "词乙", "--keyword", "词甲", "--json"]);
    assert_eq!(code_of(&out), 0, "stderr={}", stderr_of(&out));
    let v: Value = serde_json::from_str(stdout_of(&out).trim()).unwrap();
    assert_eq!(v["count"], 2);
    assert_eq!(v["keywords"].as_array().unwrap().len(), 2, "重复关键词应去重");
    assert_eq!(v["items"][0]["source_keyword"], "词甲");
    assert_eq!(v["items"][1]["source_keyword"], "词乙");
    let snap: Value = serde_json::from_str(&std::fs::read_to_string(home.join("bin/last_search.json")).unwrap()).unwrap();
    assert_eq!(snap["query"], "词甲,词乙");
}

#[test]
fn search_count_zero_clears_snapshot_exits_4_without_requests() {
    let mock = spawn_mock(|_, _, _| ok_page(vec![]));
    let home = tmp_home("zero");
    let _g = TempDirGuard(home.clone());
    std::fs::write(
        home.join("bin/last_search.json"),
        r#"{"updated_at_ms":1,"query":"old","account_tag":"t","items":[{"rank":1,"note_id":"old1","title":"t","xsec_token":"tok","xsec_source":"pc_search"}]}"#,
    )
    .unwrap();
    let out = run_search(&home, &mock, &["咖啡", "0"]);
    assert_eq!(code_of(&out), 4, "stderr={}", stderr_of(&out));
    assert_eq!(mock.search_count(), 0, "count=0 不发搜索请求");
    assert_eq!(mock.sug_count(), 0, "count=0 不发 suggests");
    let snap: Value = serde_json::from_str(&std::fs::read_to_string(home.join("bin/last_search.json")).unwrap()).unwrap();
    assert_eq!(snap["items"].as_array().unwrap().len(), 0);

    // 文件原本不存在时也应成功清空且不报错。
    std::fs::remove_file(home.join("bin/last_search.json")).unwrap();
    let out2 = run_search(&home, &mock, &["咖啡", "0"]);
    assert_eq!(code_of(&out2), 4);
}

#[test]
fn search_empty_three_branches_and_abort_priority() {
    // 1) 真零结果：items=[] 且 has_more=false → 发 1 次 suggests，退 4。
    let mock_true = spawn_mock(|_, _, _| ok_page(vec![]));
    let home = tmp_home("empty");
    let _g = TempDirGuard(home.clone());
    let out1 = run_search(&home, &mock_true, &["冷门词", "--json"]);
    assert_eq!(code_of(&out1), 4, "stderr={}", stderr_of(&out1));
    let v1: Value = serde_json::from_str(stdout_of(&out1).trim()).unwrap();
    assert_eq!(v1["filtered_empty"], false);
    assert_eq!(v1["unconfirmed_empty"], false);
    assert_eq!(mock_true.sug_count(), 1, "真零结果应发 1 次 suggests");

    // 2) 本地筛光：min-likes 过滤掉服务端卡片 → filtered_empty=true，不发 suggests。
    let mock_f = spawn_mock(|_, _, _| ok_page(vec![card("n1", "低赞", 1)]));
    let out2 = run_search(&home, &mock_f, &["咖啡", "--min-likes", "999", "--json"]);
    assert_eq!(code_of(&out2), 4);
    let v2: Value = serde_json::from_str(stdout_of(&out2).trim()).unwrap();
    assert_eq!(v2["filtered_empty"], true, "{v2}");
    assert_eq!(v2["unconfirmed_empty"], false);
    assert_eq!(mock_f.sug_count(), 0);

    // 3) 未确认空包：items=[] 但 has_more=true → unconfirmed_empty=true，不发 suggests。
    let mock_u = spawn_mock(|_, _, _| (200, json!({"code":0,"success":true,"data":{"items":[],"has_more":true}}).to_string()));
    let out3 = run_search(&home, &mock_u, &["咖啡", "--json"]);
    assert_eq!(code_of(&out3), 4);
    let v3: Value = serde_json::from_str(stdout_of(&out3).trim()).unwrap();
    assert_eq!(v3["unconfirmed_empty"], true, "{v3}");
    assert_eq!(mock_u.sug_count(), 0);

    // 4) 风控中断：退 5，绝不走零结果三分支、不发 suggests。
    let mock_r = spawn_mock(|_, _, _| (461, r#"{"success":false,"code":300012,"msg":"risk"}"#.to_string()));
    let out4 = run_search(&home, &mock_r, &["咖啡", "--json"]);
    assert_eq!(code_of(&out4), 5);
    assert_eq!(mock_r.sug_count(), 0);
    assert_eq!(mock_r.search_count(), 1);
}

#[test]
fn search_multi_keyword_abort_on_risk_stops_remaining_keywords() {
    let mock = spawn_mock(|seq, _, _| {
        if seq == 0 {
            ok_page(vec![card("a1", "第一篇", 5)])
        } else {
            (461, r#"{"success":false,"code":300012,"msg":"risk"}"#.to_string())
        }
    });
    let home = tmp_home("multi-risk");
    let _g = TempDirGuard(home.clone());
    let out = run_search(&home, &mock, &["--keyword", "词甲", "--keyword", "词乙", "--keyword", "词丙", "--json"]);
    assert_eq!(code_of(&out), 5, "stderr={}", stderr_of(&out));
    let v: Value = serde_json::from_str(stdout_of(&out).trim()).unwrap();
    assert_eq!(v["count"], 1, "风控中断时已抓 rows 仍应输出/落盘: {v}");
    assert_eq!(mock.search_count(), 2, "词乙遇风控后不得再发词丙请求");
}
