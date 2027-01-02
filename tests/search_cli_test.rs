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
    spawn_mock_with_sug(responder, |_| {
        (200u16, r#"{"code":0,"success":true,"data":{"sug_items":[{"text":"咖啡推荐"},{"text":"手冲咖啡"}]}}"#.to_string())
    })
}

fn spawn_mock_with_sug<F, G>(responder: F, sug_responder: G) -> Mock
where
    F: Fn(usize, &str, &str) -> (u16, String) + Send + Sync + 'static,
    G: Fn(&str) -> (u16, String) + Send + Sync + 'static,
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
    let sug_responder = Arc::new(sug_responder);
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
                        let (s, b) = sug_responder(&path);
                        (s, b, "application/json")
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
    run_search_with_env(home, mock, args, &[])
}

fn run_search_with_env(home: &Path, mock: &Mock, args: &[&str], extra_env: &[(&str, &str)]) -> Output {
    let base = &mock.base_url;
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_xhs-cli"));
    cmd
        .arg("search")
        .args(args)
        .env("XHS_HOME", home)
        .env("USERPROFILE", home)
        .env("HOME", home)
        .env("XHS_EDITH_BASE_URL_OVERRIDE", base)
        .env("XHS_DS_BASE_URL_OVERRIDE", base)
        .env("XHS_SEARCH_PAGE_GAP_MS", "0")
        .env("XHS_SEARCH_KEYWORD_GAP_MS", "0")
        .env("XHS_SUGGEST_GAP_MS", "0");
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    cmd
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

fn has_more_page(items: Vec<Value>) -> (u16, String) {
    (200, json!({"code": 0, "success": true, "data": {"items": items, "has_more": true}}).to_string())
}

fn read_snapshot_items(home: &Path) -> usize {
    let raw = std::fs::read_to_string(home.join("bin/last_search.json")).expect("last_search.json 应存在");
    let v: Value = serde_json::from_str(&raw).unwrap();
    v["items"].as_array().unwrap().len()
}

fn find_feeds_json(out_dir: &Path) -> PathBuf {
    let direct = out_dir.join("feeds.json");
    if direct.exists() {
        return direct;
    }
    for entry in std::fs::read_dir(out_dir).unwrap().flatten() {
        let candidate = entry.path().join("feeds.json");
        if candidate.exists() {
            return candidate;
        }
    }
    panic!("未在 {} 下找到落盘的 feeds.json", out_dir.display());
}

#[test]
fn search_abort_out_nonempty_hint_once_and_snapshot_items_empty() {
    // I-1 + I-2：非空 --out + 词乙风控中断 → 提示恰好 1 次、feeds.json 非空、快照 items 为空但 token 索引保留。
    let mock = spawn_mock(|_, _, body| {
        let v: Value = serde_json::from_str(body).unwrap();
        if v["keyword"] == "词甲" {
            ok_page(vec![card("ka1", "甲一", 5), card("ka2", "甲二", 6)])
        } else {
            (461, r#"{"success":false,"code":300012,"msg":"risk"}"#.to_string())
        }
    });
    let home = tmp_home("abort-out-nonempty");
    let _g = TempDirGuard(home.clone());
    let out_dir = home.join("archive");
    std::fs::create_dir_all(&out_dir).unwrap();
    std::fs::write(out_dir.join("old.txt"), b"old").unwrap();

    let out_str = out_dir.to_string_lossy().to_string();
    let out = run_search(&home, &mock, &["--keyword", "词甲", "--keyword", "词乙", "--out", &out_str]);
    assert_eq!(code_of(&out), 5, "stderr={}", stderr_of(&out));
    let se = stderr_of(&out);
    assert_eq!(se.matches("[提示] --out 目录非空").count(), 1, "非空 --out 提示应恰好 1 次: {se}");

    let feeds_path = find_feeds_json(&out_dir);
    let feeds: Value = serde_json::from_str(&std::fs::read_to_string(&feeds_path).unwrap()).unwrap();
    assert!(!feeds.as_array().unwrap().is_empty(), "部分 rows 应照常落盘 feeds.json");
    assert_eq!(read_snapshot_items(&home), 0, "非 0 退出时 last_search.json.items 必须为空");

    let idx_raw = std::fs::read_to_string(home.join("bin/xsec_index.json")).unwrap();
    let idx: Value = serde_json::from_str(&idx_raw).unwrap();
    let notes = idx["notes"].as_object().expect("xsec_index.json 应含 notes 对象");
    assert!(notes.values().any(|v| v["xsec_token"] == "tok-ka1"), "已抓 token 应合并进 xsec_index.json: {idx}");
}

#[test]
fn search_partial_abort_keeps_token_index_and_clears_snapshot() {
    // I-2：预置旧快照，词甲成功、词乙风控退 5 后不得残留旧序号或写入部分序号。
    let mock = spawn_mock(|_, _, body| {
        let v: Value = serde_json::from_str(body).unwrap();
        if v["keyword"] == "词甲" {
            ok_page(vec![card("kb1", "部分笔记", 3)])
        } else {
            (461, r#"{"success":false,"code":300012,"msg":"risk"}"#.to_string())
        }
    });
    let home = tmp_home("partial-snapshot-a");
    let _g = TempDirGuard(home.clone());
    std::fs::write(
        home.join("bin/last_search.json"),
        r#"{"updated_at_ms":1,"query":"old","account_tag":"t","items":[{"rank":1,"note_id":"old1","title":"t","xsec_token":"tok-old","xsec_source":"pc_search"}]}"#,
    ).unwrap();

    let out = run_search(&home, &mock, &["--keyword", "词甲", "--keyword", "词乙", "--json"]);
    assert_eq!(code_of(&out), 5, "stderr={}", stderr_of(&out));
    let v: Value = serde_json::from_str(stdout_of(&out).trim()).unwrap();
    assert_eq!(v["ok"], false);
    assert_eq!(read_snapshot_items(&home), 0);
    let idx: Value = serde_json::from_str(&std::fs::read_to_string(home.join("bin/xsec_index.json")).unwrap()).unwrap();
    assert!(idx["notes"].as_object().unwrap().values().any(|e| e["xsec_token"] == "tok-kb1"));
}

#[test]
fn search_multi_keyword_page1_business_err_continues_and_exits_1() {
    // I-3 ①：词甲成功 + 词乙第 1 页业务 Err + 词丙成功 → 词丙确实发了请求，整体退 1，快照空。
    let mock = spawn_mock(|_, _, body| {
        let v: Value = serde_json::from_str(body).unwrap();
        match v["keyword"].as_str().unwrap_or("") {
            "词甲" => ok_page(vec![card("ka", "甲笔记", 5)]),
            "词乙" => (200, json!({"code": 400001, "success": false, "msg": "business failure"}).to_string()),
            "词丙" => ok_page(vec![card("kc", "丙笔记", 7)]),
            _ => ok_page(vec![]),
        }
    });
    let home = tmp_home("kw-err1");
    let _g = TempDirGuard(home.clone());
    let out = run_search(&home, &mock, &["--keyword", "词甲", "--keyword", "词乙", "--keyword", "词丙", "--json"]);
    assert_eq!(code_of(&out), 1, "普通错误累计应退 1: stderr={} stdout={}", stderr_of(&out), stdout_of(&out));
    let kws = mock.search_keywords();
    assert!(kws.contains(&"词丙".to_string()), "词乙第 1 页 Err 后仍须请求词丙，实际请求关键词: {kws:?}");
    assert_eq!(mock.search_count(), 3, "词甲/词乙/词丙各 1 次请求: {kws:?}");
    let v: Value = serde_json::from_str(stdout_of(&out).trim()).unwrap();
    assert_eq!(v["ok"], false, "发生过普通错误时 ok 应为 false: {v}");
    let ids: Vec<&str> = v["items"].as_array().unwrap().iter().filter_map(|it| it["id"].as_str()).collect();
    assert!(ids.contains(&"kc"), "词丙结果应保留并落盘: {v}");
    assert_eq!(read_snapshot_items(&home), 0, "退 1 时快照 items 应为空");
}

#[test]
fn search_multi_keyword_page2_abort1_continues_and_exits_1() {
    // I-3 ②：词乙第 2 页 abort_exit_code=Some(1) 同样继续词丙，整体退 1。
    let mock = spawn_mock(|_, _, body| {
        let v: Value = serde_json::from_str(body).unwrap();
        let kw = v["keyword"].as_str().unwrap_or("");
        let page = v["page"].as_u64().unwrap_or(1);
        match (kw, page) {
            ("词甲", _) => ok_page(vec![card("ka", "甲笔记", 5)]),
            ("词乙", 1) => has_more_page(vec![card("kb1", "乙笔记1", 6)]),
            ("词乙", _) => (200, json!({"code": 400002, "success": false, "msg": "page2 business failure"}).to_string()),
            ("词丙", _) => ok_page(vec![card("kc", "丙笔记", 7)]),
            _ => ok_page(vec![]),
        }
    });
    let home = tmp_home("kw-abort1");
    let _g = TempDirGuard(home.clone());
    let out = run_search(&home, &mock, &["--keyword", "词甲", "--keyword", "词乙", "--keyword", "词丙", "8", "--json"]);
    assert_eq!(code_of(&out), 1, "stderr={} stdout={}", stderr_of(&out), stdout_of(&out));
    let kws = mock.search_keywords();
    assert_eq!(kws.iter().filter(|k| k.as_str() == "词乙").count(), 2, "词乙应请求到第 2 页: {kws:?}");
    assert!(kws.contains(&"词丙".to_string()), "词乙第 2 页 abort=1 后仍须请求词丙: {kws:?}");
    let v: Value = serde_json::from_str(stdout_of(&out).trim()).unwrap();
    assert_eq!(v["ok"], false);
    let ids: Vec<&str> = v["items"].as_array().unwrap().iter().filter_map(|it| it["id"].as_str()).collect();
    assert!(ids.contains(&"kb1") && ids.contains(&"kc"), "词乙部分结果与词丙结果都应保留: {v}");
    assert_eq!(read_snapshot_items(&home), 0);
}

#[test]
fn search_suggests_risk_exits_5_and_login_expired_exits_3() {
    // I-4：suggests 触发 461 → 退 5；suggests 返回 -100 登录失效 → 退 3（绝不退 4）。
    let mock_5 = spawn_mock_with_sug(
        |_, _, _| ok_page(vec![]),
        |_| (461, r#"{"success":false,"code":300012,"msg":"risk"}"#.to_string()),
    );
    let home = tmp_home("sug-risk");
    let _g = TempDirGuard(home.clone());
    let out5 = run_search(&home, &mock_5, &["冷门词", "--json"]);
    assert_eq!(code_of(&out5), 5, "suggests 461 应退 5: stderr={} stdout={}", stderr_of(&out5), stdout_of(&out5));
    assert_eq!(mock_5.sug_count(), 1);

    let mock_3 = spawn_mock_with_sug(
        |_, _, _| ok_page(vec![]),
        |_| (200, r#"{"code":-100,"success":false,"msg":"not login"}"#.to_string()),
    );
    let out3 = run_search(&home, &mock_3, &["冷门词", "--json"]);
    assert_eq!(code_of(&out3), 3, "suggests 登录失效应退 3 而非 4: stderr={} stdout={}", stderr_of(&out3), stdout_of(&out3));
    assert_eq!(mock_3.sug_count(), 1);
}

#[test]
fn search_suggests_gap_ms_env_controls_delay() {
    // Minor-1：XHS_SUGGEST_GAP_MS 控制 suggests 前等待毫秒数。
    let mock = spawn_mock(|_, _, _| ok_page(vec![]));
    let home = tmp_home("sug-gap");
    let _g = TempDirGuard(home.clone());
    let t0 = std::time::Instant::now();
    let out = run_search_with_env(&home, &mock, &["冷门词"], &[("XHS_SUGGEST_GAP_MS", "800")]);
    assert_eq!(code_of(&out), 4, "stderr={}", stderr_of(&out));
    assert!(t0.elapsed() >= Duration::from_millis(800), "XHS_SUGGEST_GAP_MS=800 应至少等待 800ms，实际 {:?}", t0.elapsed());
    assert_eq!(mock.sug_count(), 1);
}

#[test]
fn search_min_likes_strict_decimal_precheck() {
    // I-5：拒绝 12abc / 5千 / -1 / "" / +5 / 空白包裹与 i64 溢出；接受 0 与 50。
    let mock = spawn_mock(|_, _, _| ok_page(vec![card("n1", "高赞", 100)]));
    let home = tmp_home("min-likes-strict");
    let _g = TempDirGuard(home.clone());
    for bad in ["12abc", "5千", "-1", "", "+5", " 50", "50 ", "999999999999999999999999"] {
        let before = mock.conns.load(Ordering::SeqCst);
        let out = run_search(&home, &mock, &["咖啡", "--min-likes", bad]);
        assert_eq!(code_of(&out), 2, "--min-likes {bad:?} 应退 2: stderr={}", stderr_of(&out));
        assert_eq!(mock.conns.load(Ordering::SeqCst), before, "--min-likes {bad:?} 必须 0 新增连接");
    }
    for good in ["0", "50"] {
        let out_dir = home.join(format!("min-ok-{good}"));
        let out = run_search(&home, &mock, &["咖啡", "--min-likes", good, "--out", &out_dir.to_string_lossy()]);
        assert_eq!(code_of(&out), 0, "--min-likes {good} 应通过预检: stderr={}", stderr_of(&out));
    }
}

#[test]
fn search_ruling5_json_stderr_and_stdout_contract() {
    // I-5：Ruling-5 非数字条数在 --json 下 stdout 可解析且 stderr 同时含两行；>200 与负数同样 0 连接退 2。
    let mock = spawn_mock(|_, _, _| ok_page(vec![card("n1", "t", 1)]));
    let home = tmp_home("r5-json");
    let _g = TempDirGuard(home.clone());

    let out = run_search(&home, &mock, &["露营", "abc", "--json"]);
    assert_eq!(code_of(&out), 2);
    assert_eq!(mock.conns.load(Ordering::SeqCst), 0, "预检失败必须 0 连接");
    let v: Value = serde_json::from_str(stdout_of(&out).trim()).expect("--json stdout 必须是合法 JSON");
    assert_eq!(v["ok"], false);
    let se = stderr_of(&out);
    assert!(se.contains("条数必须是非负整数"), "stderr 缺条数提示: {se}");
    assert!(se.contains("多余位置参数 \"abc\""), "stderr 缺多余位置参数提示: {se}");

    for bad in ["201", "-1"] {
        let out_bad = run_search(&home, &mock, &["露营", bad, "--json"]);
        assert_eq!(code_of(&out_bad), 2);
        assert_eq!(mock.conns.load(Ordering::SeqCst), 0);
        let vb: Value = serde_json::from_str(stdout_of(&out_bad).trim()).unwrap();
        assert_eq!(vb["ok"], false);
        assert!(stderr_of(&out_bad).contains("条数必须"), "{bad} 的 stderr={}", stderr_of(&out_bad));
    }
}


// ===================== Wave Fix-2 测试 =====================

#[test]
fn fix2_search_multi_keyword_total_requests_hard_capped_30() {
    // 前 4 个关键词各在第 7 页停（各花 6 次请求，累计 24 次 < 30，共 48 行 < 200），
    // 第 5 个关键词持续 has_more:true：旧代码会继续发 10 页（总 34 > 30），新代码只发剩余 6 次（总 30）。
    let mock = spawn_mock(|_seq, _, body| {
        let bv: Value = serde_json::from_str(body).unwrap_or_default();
        let kw = bv.get("keyword").and_then(Value::as_str).unwrap_or("kw").to_string();
        let page = bv.get("page").and_then(Value::as_u64).unwrap_or(1);
        let items: Vec<Value> = (0..2).map(|i| {
            card(&format!("{kw}-p{page}-{i}"), "标题", 10)
        }).collect();
        let has_more = if kw == "词五" { true } else { page < 7 };
        (200, json!({"code": 0, "success": true, "data": {"items": items, "has_more": has_more}}).to_string())
    });
    let home = tmp_home("multi-budget-30");
    let _g = TempDirGuard(home.clone());
    let out = run_search_with_env(
        &home,
        &mock,
        &["词一", "200", "--keyword", "词二", "--keyword", "词三", "--keyword", "词四", "--keyword", "词五", "--json"],
        &[],
    );
    let code = code_of(&out);
    assert!(code == 0 || code == 1 || code == 4, "预算耗尽应优雅停止: code={code}, stderr={}", stderr_of(&out));
    let searches = mock.search_count();
    assert_eq!(searches, 30, "前 4 词累计 24 次后，第 5 词最多只能再发 6 次，总请求硬上限 30，实际 {searches}");
}

#[test]
fn fix2_search_json_envelope_always_includes_warnings_array() {
    // 1) 真零结果退 4 --json（关键词带零宽字符触发清洗 warning）
    let mock = spawn_mock(|_, _, _| (200, json!({"code": 0, "success": true, "data": {"items": [], "has_more": false}}).to_string()));
    let home = tmp_home("env-warn-4");
    let _g = TempDirGuard(home.clone());
    let out = run_search_with_env(&home, &mock, &["咖啡\u{200B}", "--json"], &[]);
    assert_eq!(code_of(&out), 4, "stderr={}", stderr_of(&out));
    let v: Value = serde_json::from_str(stdout_of(&out).trim()).unwrap();
    let warns = v.get("warnings").and_then(Value::as_array).expect("退 4 信封必须含 warnings 数组键");
    assert!(warns.iter().any(|w| w.as_str().unwrap_or("").contains("已清理") || w.as_str().unwrap_or("").contains("不可见")), "清洗提示应合并进 warnings: {v}");

    // 2) 显式确认空包时 warnings 至少为 []（无清洗提示的关键词）
    let mock2 = spawn_mock(|_, _, _| (200, json!({"code": 0, "success": true, "data": {"items": [], "has_more": false}}).to_string()));
    let home2 = tmp_home("env-warn-4-empty");
    let _g2 = TempDirGuard(home2.clone());
    let out2 = run_search_with_env(&home2, &mock2, &["纯空词", "--json"], &[]);
    assert_eq!(code_of(&out2), 4, "stderr={}", stderr_of(&out2));
    let v2: Value = serde_json::from_str(stdout_of(&out2).trim()).unwrap();
    assert!(v2.get("warnings").and_then(Value::as_array).is_some(), "退 4 无警告时也必须含 warnings: []: {v2}");

    // 3) count == 0 短路信封同样含 warnings 键
    let home3 = tmp_home("env-warn-count0");
    let _g3 = TempDirGuard(home3.clone());
    let out3 = run_search_with_env(&home3, &mock2, &["词", "0", "--json"], &[]);
    assert_eq!(code_of(&out3), 4);
    let v3: Value = serde_json::from_str(stdout_of(&out3).trim()).unwrap();
    assert!(v3.get("warnings").and_then(Value::as_array).is_some(), "count==0 空信封也需 warnings 键: {v3}");
}

fn run_suggests_local(home: &Path, mock_url: &str, args: &[&str]) -> Output {
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_xhs-cli"));
    cmd.arg("suggests").args(args)
        .env("XHS_HOME", home)
        .env("USERPROFILE", home)
        .env("HOME", home)
        .env("XHS_EDITH_BASE_URL_OVERRIDE", mock_url)
        .env("XHS_DS_BASE_URL_OVERRIDE", format!("{mock_url}/api/sec/v1/ds"))
        .env("XHS_SUGGEST_GAP_MS", "0");
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).output().unwrap()
}

#[test]
fn fix2_suggests_strict_fallback_dedup_cap10_and_terminal_sanitize() {
    // 在独立小端口起一个只响应 sug/recommend 的 mock
    fn one_sug_server(body: String) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let b2 = Arc::clone(&bodies);
        thread::spawn(move || {
            for stream in listener.incoming().take(4) {
                let Ok(mut s) = stream else { break };
                s.set_read_timeout(Some(Duration::from_secs(3))).ok();
                let mut raw = Vec::new();
                let mut buf = [0u8; 4096];
                loop {
                    match s.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            raw.extend_from_slice(&buf[..n]);
                            if raw.windows(4).any(|w| w == b"\r\n\r\n") {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
                let text = String::from_utf8_lossy(&raw).to_string();
                let line = text.lines().next().unwrap_or("").to_string();
                let req_path = line.split_whitespace().nth(1).unwrap_or("").to_string();
                b2.lock().unwrap().push(line);
                let payload = if req_path.contains("/ds") || req_path.starts_with("/ds") { "function getdss(){return '1700000000000';}".to_string() } else { body.clone() };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                    payload.len()
                );
                let _ = s.write_all(resp.as_bytes());
                let _ = s.flush();
            }
        });
        (format!("http://{addr}"), bodies)
    }

    let home = tmp_home("sug-tight");
    std::fs::create_dir_all(home.join("bin")).unwrap();
    // 沿用 tmp_home 已写入的合法 cookies.json

    // ① sug_items 存在但为空数组：不回退 sugs，返回空列表
    let (url1, _b1) = one_sug_server(r#"{"code":0,"success":true,"data":{"sug_items":[],"sugs":["不应出现的回退词"]}}"#.to_string());
    let out1 = run_suggests_local(&home, &url1, &["咖啡"]);
    assert_eq!(code_of(&out1), 0, "stderr={}", stderr_of(&out1));
    assert!(stdout_of(&out1).trim().is_empty(), "sug_items=[] 为空时不应回退 sugs: {}", stdout_of(&out1));

    // ② sug_items 不存在时回退 sugs：去空、去重、最多 10 条、清洗 ANSI/Bidi/换行
    let items = serde_json::json!([
        "词01", "词01", "  ", "", "词02\u{1b}[31m红\u{1b}[0m", "词03\u{202e}逆", "词04", "词05", "词06",
        "词07", "词08", "词09", "词10", "词11", "词12", "词13"
    ]);
    let body2 = json!({"code": 0, "success": true, "data": {"sugs": items}}).to_string();
    let (url2, _b2) = one_sug_server(body2);
    let out2 = run_suggests_local(&home, &url2, &["咖啡"]);
    assert_eq!(code_of(&out2), 0, "stderr={}", stderr_of(&out2));
    let out2_stdout = stdout_of(&out2);
    let lines: Vec<&str> = out2_stdout.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    assert_eq!(lines.len(), 10, "最多取前 10 条非空去重联想词: {lines:?}");
    assert_eq!(lines[0], "词01");
    assert_eq!(lines[1], "词02红");
    assert_eq!(lines[2], "词03逆");
    assert!(lines.iter().all(|l| !l.contains('\u{1b}') && !l.contains('\u{202e}')), "输出不得含控制符/Bidi: {lines:?}");

    // ③ JSON 模式同样最多 10 条
    let body3 = json!({"code": 0, "success": true, "data": {"items": items}}).to_string();
    let (url3, _b3) = one_sug_server(body3);
    let out3 = run_suggests_local(&home, &url3, &["咖啡", "--json"]);
    assert_eq!(code_of(&out3), 0);
    let v: Value = serde_json::from_str(stdout_of(&out3).trim()).unwrap();
    assert_eq!(v["items"].as_array().unwrap().len(), 10, "JSON 模式也最多 10 条: {v}");

    let _ = std::fs::remove_dir_all(&home);
}

// ===================== Task 8 Wave-3 测试 =====================

fn page_with(items: Vec<Value>, has_more: bool) -> (u16, String) {
    (200, json!({"code": 0, "success": true, "data": {"items": items, "has_more": has_more}}).to_string())
}

fn cards_for(prefix: &str, count: usize) -> Vec<Value> {
    (0..count)
        .map(|i| card(&format!("{prefix}-{i}"), &format!("{prefix} 标题 {i}"), 10 + i as i64))
        .collect()
}

#[test]
fn multi_keyword_each_gets_own_count_target() {
    let mock = spawn_mock(|_seq, _, body| {
        let v: Value = serde_json::from_str(body).unwrap_or_default();
        match v.get("keyword").and_then(Value::as_str).unwrap_or("") {
            "露营" => page_with(cards_for("lu", 20), false),
            "咖啡" => page_with(cards_for("co", 20), false),
            _ => ok_page(vec![]),
        }
    });
    let home = tmp_home("t8-each-count");
    let _g = TempDirGuard(home.clone());
    let out = run_search(&home, &mock, &["露营", "20", "--keyword", "咖啡", "--json"]);
    assert_eq!(code_of(&out), 0, "stderr={} stdout={}", stderr_of(&out), stdout_of(&out));
    let kws = mock.search_keywords();
    assert!(kws.contains(&"露营".to_string()), "kws={kws:?}");
    assert!(kws.contains(&"咖啡".to_string()), "第一词拿满 20 条后第二词仍须发请求: kws={kws:?}");
    let v: Value = serde_json::from_str(stdout_of(&out).trim()).unwrap();
    let items = v["items"].as_array().expect("items 数组");
    assert!(items.len() >= 35, "两词各 20 条应得 >=35 条，实际 {}: {v}", items.len());
    assert_eq!(v["requested_keywords"], json!(["露营", "咖啡"]));
    assert_eq!(v["skipped_keywords"], json!([]));
    let snap: Value = serde_json::from_str(&std::fs::read_to_string(home.join("bin/last_search.json")).unwrap()).unwrap();
    let q = snap["query"].as_str().unwrap_or("");
    assert!(q.contains("露营") && q.contains("咖啡"), "快照 query 应含两词: {snap}");
}

#[test]
fn budget_exhaustion_reports_skipped_keywords() {
    let mock = spawn_mock(|_seq, _, body| {
        let v: Value = serde_json::from_str(body).unwrap_or_default();
        let kw = v.get("keyword").and_then(Value::as_str).unwrap_or("kw").to_string();
        let page = v.get("page").and_then(Value::as_u64).unwrap_or(1);
        let items: Vec<Value> = (0..10)
            .map(|i| card(&format!("{kw}-p{page}-{i}"), "标题", 10))
            .collect();
        page_with(items, true)
    });
    let home = tmp_home("t8-budget-skip");
    let _g = TempDirGuard(home.clone());
    let out = run_search(
        &home,
        &mock,
        &["k1", "200", "--keyword", "k2", "--keyword", "k3", "--keyword", "k4", "--keyword", "k5", "--json"],
    );
    assert_eq!(code_of(&out), 0, "已有结果时预算耗尽仍应退 0: stderr={} stdout={}", stderr_of(&out), stdout_of(&out));
    assert!(mock.search_count() <= 30, "总 POST 不得超 30，实际 {}", mock.search_count());
    let v: Value = serde_json::from_str(stdout_of(&out).trim()).unwrap();
    let skipped: Vec<String> = v["skipped_keywords"]
        .as_array()
        .expect("skipped_keywords 数组")
        .iter()
        .filter_map(|x| x.as_str().map(str::to_string))
        .collect();
    assert!(!skipped.is_empty(), "预算耗尽应有 skipped_keywords: {v}");
    assert!(skipped.contains(&"k5".to_string()), "至少应含最后一词 k5: {skipped:?}");
    let warnings = v["warnings"].as_array().expect("warnings 数组");
    assert!(
        warnings.iter().any(|w| w.as_str().unwrap_or("").contains("未执行")),
        "warnings 应提示未执行: {warnings:?}"
    );
    assert_eq!(v["requested_keywords"].as_array().unwrap().len(), 5);
    let snap: Value = serde_json::from_str(&std::fs::read_to_string(home.join("bin/last_search.json")).unwrap()).unwrap();
    let q = snap["query"].as_str().unwrap_or("");
    for s in &skipped {
        assert!(!q.contains(s.as_str()), "快照 query 不得含未执行词 {s}: {q}");
    }
}

#[test]
fn multi_keyword_unconfirmed_empty_not_masked() {
    let mock = spawn_mock(|_seq, _, body| {
        let v: Value = serde_json::from_str(body).unwrap_or_default();
        match v.get("keyword").and_then(Value::as_str).unwrap_or("") {
            "词甲" => page_with(vec![], true),
            _ => page_with(vec![], false),
        }
    });
    let home = tmp_home("t8-unconfirmed");
    let _g = TempDirGuard(home.clone());
    let out = run_search(&home, &mock, &["词甲", "--keyword", "词乙", "--json"]);
    assert_eq!(code_of(&out), 4, "stderr={} stdout={}", stderr_of(&out), stdout_of(&out));
    let v: Value = serde_json::from_str(stdout_of(&out).trim()).unwrap();
    assert_eq!(v["unconfirmed_empty"], true, "前一词未确认空包不得被后一词显式空掩盖: {v}");
    assert_eq!(v["filtered_empty"], false, "{v}");
    assert_eq!(mock.sug_count(), 0, "未确认空包绝不发 suggests");
}

#[test]
fn json_precheck_failure_emits_json_stdout_with_exit_2() {
    let mock = spawn_mock(|_, _, _| ok_page(vec![card("n1", "t", 1)]));
    let home = tmp_home("t8-precheck-json");
    let _g = TempDirGuard(home.clone());
    let out = run_search(&home, &mock, &["https://www.xiaohongshu.com/explore/abc", "--json"]);
    assert_eq!(code_of(&out), 2, "stderr={}", stderr_of(&out));
    let v: Value = serde_json::from_str(&stdout_of(&out).trim()).expect("--json 预检失败 stdout 必须是合法 JSON");
    assert_eq!(v["ok"], false, "{v}");
    assert_eq!(mock.search_count(), 0);

    let out2 = run_search(
        &home,
        &mock,
        &["k1", "--keyword", "k2", "--keyword", "k3", "--keyword", "k4", "--keyword", "k5", "--keyword", "k6", "--json"],
    );
    assert_eq!(code_of(&out2), 2, "stderr={}", stderr_of(&out2));
    let v2: Value = serde_json::from_str(&stdout_of(&out2).trim()).expect("6 个关键词预检失败 stdout 必须是合法 JSON");
    assert_eq!(v2["ok"], false, "{v2}");
    assert_eq!(mock.search_count(), 0);
}

#[test]
fn zero_result_suggests_parses_string_items() {
    let mock = spawn_mock_with_sug(
        |_, _, _| page_with(vec![], false),
        |_| (200, r#"{"code":0,"success":true,"data":{"sug_items":["手冲甲","手冲乙"]}}"#.to_string()),
    );
    let home = tmp_home("t8-sug-string");
    let _g = TempDirGuard(home.clone());
    let out = run_search_with_env(&home, &mock, &["手冲", "--json"], &[("XHS_SUGGEST_GAP_MS", "0")]);
    assert_eq!(code_of(&out), 4, "stderr={}", stderr_of(&out));
    let v: Value = serde_json::from_str(stdout_of(&out).trim()).unwrap();
    let sugg = v["suggests"].as_array().expect("suggests 数组");
    assert!(sugg.iter().any(|s| s == "手冲甲"), "字符串元素应被解析: {v}");
}

// ===================== Wave 2 Task 3 修复测试 =====================

#[test]
fn multi_keyword_partial_page_budget_warning_and_snapshot_query() {
    // 词甲、词乙各拉满 10 页（各 10 请求）拿满 200 条；词丙分到剩余 10 次预算拉满 10 页，
    // 但前 9 页每页仅 1 张卡（共 9 条）+ 第 10 页 20 张卡 = 29 条 < count(200)，has_more 仍为 true，
    // 此时累计请求达 30 次上限，词丙属「已发请求但因总预算耗尽未拉满预期页数」。
    let mock = spawn_mock(|_seq, _method, body| {
        let v: Value = serde_json::from_str(body).unwrap();
        let kw = v["keyword"].as_str().unwrap_or("");
        let page = v["page"].as_u64().unwrap_or(1);
        if kw == "词丙" && page < 10 {
            return page_with(cards_for(&format!("bing-p{page}"), 1), true);
        }
        let tag = match kw {
            "词甲" => "jia",
            "词乙" => "yi",
            "词丙" => "bing",
            _ => "other",
        };
        page_with(cards_for(&format!("{tag}-p{page}"), 20), true)
    });
    let home = tmp_home("partial-page-budget");
    let _g = TempDirGuard(home.clone());
    let out = run_search(
        &home,
        &mock,
        &["词甲", "200", "--keyword", "词乙", "--keyword", "词丙", "--keyword", "词丁", "--json"],
    );
    assert_eq!(code_of(&out), 0, "stdout={} stderr={}", stdout_of(&out), stderr_of(&out));
    assert_eq!(mock.search_count(), 30, "总业务请求应恰好 30 次");

    let v: Value = serde_json::from_str(stdout_of(&out).trim()).expect("stdout 应为合法 JSON");
    let warnings = v["warnings"].as_array().expect("warnings 数组");
    let partial_warn = warnings
        .iter()
        .filter_map(Value::as_str)
        .find(|w| w.contains("词丙") && w.contains("预算") && w.contains("部分翻页"));
    assert!(partial_warn.is_some(), "应输出词丙的部分翻页预算 warning，实际 warnings={warnings:?}");
    assert!(
        !warnings.iter().filter_map(Value::as_str).any(|w| w.contains("词甲") && w.contains("部分翻页")),
        "词甲并非被总预算打断，不应报部分翻页 budget warning: {warnings:?}"
    );

    let snap_raw = std::fs::read_to_string(home.join("bin/last_search.json")).expect("读 last_search.json");
    let snap: Value = serde_json::from_str(&snap_raw).unwrap();
    let query = snap["query"].as_str().unwrap_or("");
    assert!(query.contains("词甲") && query.contains("词乙") && query.contains("词丙"), "快照 query 应含已执行词: {query}");
    assert!(!query.contains("词丁"), "快照 query 不应包含未执行的词丁: {query}");
    let executed: Vec<&str> = v["keywords"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert_eq!(executed, vec!["词甲", "词乙", "词丙"], "已执行关键词列表应只含前三个词");
}

static LIB_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct LibEnvGuard {
    prev: Vec<(&'static str, Option<String>)>,
}
impl LibEnvGuard {
    fn install(pairs: &[(&'static str, &str)]) -> Self {
        let mut prev = Vec::new();
        unsafe {
            for (k, v) in pairs {
                prev.push((*k, std::env::var(k).ok()));
                std::env::set_var(k, v);
            }
        }
        Self { prev }
    }
}
impl Drop for LibEnvGuard {
    fn drop(&mut self) {
        unsafe {
            for (k, old) in self.prev.drain(..) {
                match old {
                    Some(v) => std::env::set_var(k, v),
                    None => std::env::remove_var(k),
                }
            }
        }
    }
}

fn lib_env_pairs(profile_root: &Path, base_url: &str) -> Vec<(&'static str, String)> {
    // resolve_home(None) 取 USERPROFILE/.xhs-search，故预置该目录下的 cookies。
    let home = profile_root.join(".xhs-search");
    std::fs::create_dir_all(home.join("bin")).unwrap();
    std::fs::copy(profile_root.join("bin/cookies.json"), home.join("bin/cookies.json")).unwrap();
    let home_s = home.to_string_lossy().into_owned();
    let profile_s = profile_root.to_string_lossy().into_owned();
    vec![
        ("XHS_HOME", home_s),
        ("USERPROFILE", profile_s),
        ("XHS_EDITH_BASE_URL_OVERRIDE", base_url.to_string()),
        ("XHS_DS_BASE_URL_OVERRIDE", format!("{base_url}/api/sec/v1/ds?appId=xhs-pc-web")),
        ("XHS_SEARCH_PAGE_GAP_MS", "0".into()),
        ("XHS_SEARCH_KEYWORD_GAP_MS", "0".into()),
        ("XHS_SUGGEST_GAP_MS", "0".into()),
    ]
}

#[tokio::test]
async fn lib_entry_normalizes_sort_latest_to_time_descending() {
    let _lock = LIB_ENV_LOCK.lock().await;
    let mock = spawn_mock(|_seq, _method, _body| ok_page(cards_for("lib-sort", 5)));
    let home = tmp_home("lib-sort-latest");
    let _g = TempDirGuard(home.clone());
    let owned = lib_env_pairs(&home, &mock.base_url);
    let refs: Vec<(&'static str, &str)> = owned.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let _env = LibEnvGuard::install(&refs);

    let opts = xhs_cli::cli::SearchCommandOpts {
        keywords: vec!["排序归一词".to_string()],
        count: 5,
        filters: xhs_cli::api::search::SearchFilterOpts {
            sort: "latest".to_string(),
            ..Default::default()
        },
        ..Default::default()
    };
    let code = xhs_cli::cli::cmd_search_with_opts(None, opts).await;
    assert_eq!(code, 0);
    let bodies: Vec<Value> = {
        let reqs = mock.requests.lock().unwrap();
        reqs.iter()
            .filter(|r| r.method == "POST" && r.path.starts_with(SEARCH_PATH))
            .map(|r| serde_json::from_str(&r.body).unwrap())
            .collect()
    };
    assert!(!bodies.is_empty(), "应发出搜索 POST 请求");
    for b in &bodies {
        assert_eq!(b["sort"], "time_descending", "latest 应归一化为 time_descending: {b}");
    }
}

#[tokio::test]
async fn lib_entry_negative_min_likes_precheck_returns_2_without_network() {
    let _lock = LIB_ENV_LOCK.lock().await;
    let mock = spawn_mock(|_seq, _method, _body| ok_page(cards_for("lib-precheck", 5)));
    let home = tmp_home("lib-min-likes-neg");
    let _g = TempDirGuard(home.clone());
    let owned = lib_env_pairs(&home, &mock.base_url);
    let refs: Vec<(&'static str, &str)> = owned.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let _env = LibEnvGuard::install(&refs);

    let opts = xhs_cli::cli::SearchCommandOpts {
        keywords: vec!["预检词".to_string()],
        count: 5,
        filters: xhs_cli::api::search::SearchFilterOpts::default(),
        local: xhs_cli::search_extra::LocalFilterOpts {
            min_likes: Some(-5),
            ..Default::default()
        },
        ..Default::default()
    };
    let code = xhs_cli::cli::cmd_search_with_opts(None, opts).await;
    assert_eq!(code, 2, "负 min_likes 预检失败应返回退出码 2");
    let req_count = mock.requests.lock().unwrap().len();
    assert_eq!(req_count, 0, "预检失败应 0 网络请求（实际发出 {req_count} 个请求）");
}

// ===================== Task B3：多关键词零结果真值表（Spec §6 第 4 组） =====================

/// 单关键词响应类型（Spec §2.2 三分支口径）：
/// - `UnconfirmedEmpty`：空数组且 has_more=true（未确认空包；`is_explicit_empty_search=false`，首页会补探第 2 页）；
/// - `ExplicitEmpty`：空数组且 has_more=false（显式空页，平台确认零结果）；
/// - `FilteredOut`：有效卡被 `--min-likes` 筛光（`saw_note_candidates=true`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ZeroResultKind {
    UnconfirmedEmpty,
    ExplicitEmpty,
    FilteredOut,
}

fn zero_result_respond(kind: ZeroResultKind) -> (u16, String) {
    match kind {
        ZeroResultKind::UnconfirmedEmpty => page_with(vec![], true),
        ZeroResultKind::ExplicitEmpty => page_with(vec![], false),
        ZeroResultKind::FilteredOut => page_with(vec![card("low-liked", "低赞笔记", 1)], false),
    }
}

#[test]
fn multi_keyword_zero_result_truth_table_3x3() {
    // Spec §2.2 跨词聚合口径：
    //   filtered_empty = local_active && 任一已执行词 saw_note_candidates（本例 --min-likes 恒开）；
    //   server_confirmed_empty = agg_any_page_received && agg_all_pages_explicit_empty && last_page_explicit_empty；
    //   unconfirmed_empty = !filtered_empty && !server_confirmed_empty。
    // 仅 server_confirmed_empty 时对首词发最多 1 次 suggests。
    let kinds = [
        ZeroResultKind::UnconfirmedEmpty,
        ZeroResultKind::ExplicitEmpty,
        ZeroResultKind::FilteredOut,
    ];
    for &a in &kinds {
        for &b in &kinds {
            let mock = spawn_mock(move |_seq, _method, body| {
                let v: Value = serde_json::from_str(body).unwrap_or_default();
                match v.get("keyword").and_then(Value::as_str).unwrap_or("") {
                    "词甲" => zero_result_respond(a),
                    _ => zero_result_respond(b),
                }
            });
            let home = tmp_home("truth-table");
            let _g = TempDirGuard(home.clone());
            let out = run_search(
                &home,
                &mock,
                &["词甲", "--keyword", "词乙", "--min-likes", "999", "--json"],
            );
            let ctx = format!("a={a:?} b={b:?} stdout={} stderr={}", stdout_of(&out), stderr_of(&out));
            assert_eq!(code_of(&out), 4, "零结果三分支均应退 4: {ctx}");
            let v: Value = serde_json::from_str(stdout_of(&out).trim())
                .unwrap_or_else(|e| panic!("stdout 非 JSON ({e}): {ctx}"));
            let expect_filtered = a == ZeroResultKind::FilteredOut || b == ZeroResultKind::FilteredOut;
            let expect_confirmed = a == ZeroResultKind::ExplicitEmpty && b == ZeroResultKind::ExplicitEmpty;
            let expect_unconfirmed = !expect_filtered && !expect_confirmed;
            assert_eq!(v["filtered_empty"], expect_filtered, "filtered_empty 不符: {ctx}");
            assert_eq!(v["unconfirmed_empty"], expect_unconfirmed, "unconfirmed_empty 不符: {ctx}");
            let want_sug_calls = if expect_confirmed { 1 } else { 0 };
            assert_eq!(mock.sug_count(), want_sug_calls, "suggests 请求次数不符（仅全显式空才发 1 次）: {ctx}");
            let sug_arr = v["suggests"].as_array().expect("suggests 数组");
            if expect_confirmed {
                assert!(!sug_arr.is_empty(), "确认零结果应带联想词: {ctx}");
            } else {
                assert!(sug_arr.is_empty(), "非确认零结果不得带联想词: {ctx}");
            }
            // 每词页数：未确认空包首页空数组且非显式空会补探第 2 页（共 2 次），显式空/筛光各 1 次。
            let pages_a = if a == ZeroResultKind::UnconfirmedEmpty { 2 } else { 1 };
            let pages_b = if b == ZeroResultKind::UnconfirmedEmpty { 2 } else { 1 };
            assert_eq!(mock.search_count(), pages_a + pages_b, "搜索 POST 页数不符: {ctx}");
            assert_eq!(v["requested_keywords"], json!(["词甲", "词乙"]), "{ctx}");
            assert_eq!(v["skipped_keywords"], json!([]), "{ctx}");
        }
    }
}

#[test]
fn multi_keyword_count20_full_first_still_requests_second_and_dedups() {
    // 词甲拿满 count=20 后词乙仍须请求；跨词按 id 去重（5 条重复 id 只保留词甲那一条）。
    let mock = spawn_mock(|_seq, _method, body| {
        let v: Value = serde_json::from_str(body).unwrap_or_default();
        let kw = v.get("keyword").and_then(Value::as_str).unwrap_or("");
        let mut items: Vec<Value> = (0..5)
            .map(|i| card(&format!("dup-{i}"), &format!("重复 {i}"), 100))
            .collect();
        let prefix = if kw == "词甲" { "jia" } else { "yi" };
        items.extend((0..15).map(|i| card(&format!("{prefix}-{i}"), &format!("{prefix} 标题 {i}"), 100)));
        page_with(items, false)
    });
    let home = tmp_home("count20-second-dedup");
    let _g = TempDirGuard(home.clone());
    let out = run_search(&home, &mock, &["词甲", "20", "--keyword", "词乙", "--json"]);
    assert_eq!(code_of(&out), 0, "stderr={} stdout={}", stderr_of(&out), stdout_of(&out));
    let kws = mock.search_keywords();
    assert_eq!(kws, vec!["词甲".to_string(), "词乙".to_string()], "词甲拿满 20 后词乙仍须发请求: {kws:?}");
    assert_eq!(mock.search_count(), 2, "每词一页（20 条已满 count）即停");
    let v: Value = serde_json::from_str(stdout_of(&out).trim()).unwrap();
    let items = v["items"].as_array().expect("items 数组");
    assert_eq!(items.len(), 35, "20 + 20 - 5 条跨词重复 = 35: {v}");
    let mut ids: Vec<&str> = items.iter().filter_map(|it| it["id"].as_str()).collect();
    let total_ids = ids.len();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), total_ids, "跨词去重后 id 必须唯一");
    let from_jia = items.iter().filter(|it| it["source_keyword"] == "词甲").count();
    let from_yi = items.iter().filter(|it| it["source_keyword"] == "词乙").count();
    assert_eq!((from_jia, from_yi), (20, 15), "重复 id 应归属先出现的词甲: {v}");
    assert_eq!(v["requested_keywords"], json!(["词甲", "词乙"]));
    assert_eq!(v["skipped_keywords"], json!([]));
    let snap: Value = serde_json::from_str(&std::fs::read_to_string(home.join("bin/last_search.json")).unwrap()).unwrap();
    assert_eq!(snap["query"].as_str().unwrap_or(""), "词甲,词乙");
    assert_eq!(snap["items"].as_array().unwrap().len(), 35, "快照 items 应与输出去重后一致");
}

#[test]
fn multi_keyword_skipped_keywords_match_snapshot_query() {
    // 总业务请求预算 30 次：词甲/词乙/词丙各拉满 10 页（count=200），词丁/词戊未执行。
    let mock = spawn_mock(|_seq, _method, body| {
        let v: Value = serde_json::from_str(body).unwrap_or_default();
        let kw = v.get("keyword").and_then(Value::as_str).unwrap_or("kw");
        let page = v.get("page").and_then(Value::as_u64).unwrap_or(1);
        let items: Vec<Value> = (0..20)
            .map(|i| card(&format!("{kw}-p{page}-{i}"), "标题", 10))
            .collect();
        page_with(items, true)
    });
    let home = tmp_home("skipped-consistency");
    let _g = TempDirGuard(home.clone());
    let out = run_search(
        &home,
        &mock,
        &["k1", "200", "--keyword", "k2", "--keyword", "k3", "--keyword", "k4", "--keyword", "k5", "--json"],
    );
    assert_eq!(code_of(&out), 0, "stderr={} stdout={}", stderr_of(&out), stdout_of(&out));
    assert_eq!(mock.search_count(), 30, "总业务搜索 POST 应恰为预算上限 30");
    let v: Value = serde_json::from_str(stdout_of(&out).trim()).unwrap();
    let requested: Vec<String> = v["requested_keywords"].as_array().expect("requested_keywords").iter().filter_map(Value::as_str).map(str::to_string).collect();
    let executed: Vec<String> = v["keywords"].as_array().expect("keywords").iter().filter_map(Value::as_str).map(str::to_string).collect();
    let skipped: Vec<String> = v["skipped_keywords"].as_array().expect("skipped_keywords").iter().filter_map(Value::as_str).map(str::to_string).collect();
    assert_eq!(requested, vec!["k1", "k2", "k3", "k4", "k5"], "{v}");
    assert_eq!(executed, vec!["k1", "k2", "k3"], "预算耗尽后词丁/词戊不得标记为已执行: {v}");
    assert_eq!(skipped, vec!["k4", "k5"], "skipped_keywords 应为 requested - executed: {v}");
    let derived: Vec<String> = requested.iter().filter(|k| !executed.contains(k)).cloned().collect();
    assert_eq!(skipped, derived, "skipped_keywords 必须等于 requested_keywords 减去 executed 的差集（保序）");
    let snap: Value = serde_json::from_str(&std::fs::read_to_string(home.join("bin/last_search.json")).unwrap()).unwrap();
    let query = snap["query"].as_str().unwrap_or("");
    assert_eq!(query, executed.join(","), "快照 query 只含已执行词: {snap}");
    assert_eq!(query, "k1,k2,k3");
    for s in &skipped {
        assert!(!query.contains(s.as_str()), "快照 query 不得含未执行词 {s}: {query}");
    }
    let warnings = v["warnings"].as_array().expect("warnings 数组");
    assert!(
        warnings.iter().filter_map(Value::as_str).any(|w| w.contains("未执行搜索的关键词：k4、k5")),
        "warnings 应列出未执行关键词: {warnings:?}"
    );
}
