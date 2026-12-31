//! 甲阶段互动写命令子进程测试：dry-run 零网络、表单契约与风控退出码。

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::thread;
use std::process::Command;

struct MockServer {
    port: u16,
    requests: Arc<Mutex<Vec<(String, String)>>>,
}

fn spawn_mock(status_line: &str, extra_headers: &str, body: &str) -> MockServer {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let requests: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let rec = Arc::clone(&requests);
    let sl0 = status_line.to_string();
    let eh0 = extra_headers.to_string();
    let bd0 = body.to_string();
    thread::spawn(move || {
        listener.set_nonblocking(true).ok();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(6);
        let mut req_counter = 0;
        while std::time::Instant::now() < deadline {
            let sl = sl0.clone();
            let eh = eh0.clone();
            let bd = bd0.clone();
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream.set_nonblocking(false).ok();
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    let mut expected = None;
                    loop {
                        match stream.read(&mut tmp) {
                            Ok(0) => break,
                            Ok(n) => {
                                buf.extend_from_slice(&tmp[..n]);
                                let s = String::from_utf8_lossy(&buf);
                                if let Some(pos) = s.find("\r\n\r\n") {
                                    if expected.is_none() {
                                        expected = s.lines().find_map(|l| {
                                            let l2 = l.to_ascii_lowercase();
                                            l2.strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok())
                                        }).map(|cl| pos + 4 + cl);
                                    }
                                    if let Some(ex) = expected {
                                        if buf.len() >= ex { break; }
                                    } else { break; }
                                }
                            }
                            Err(_) => break,
                        }
                    }
                    let text = String::from_utf8_lossy(&buf).into_owned();
                    let path = text.lines().next().unwrap_or("").to_string();
                    let b = text.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
                    let is_me = path.contains("/user/me");
                    let target = path.split_whitespace().nth(1).unwrap_or("");
                    let is_ds = target == "/" || target.starts_with("/?") || path.contains("/ds");
                    if !is_me && !is_ds { rec.lock().unwrap().push((path.clone(), b.clone())); }
                    let (sl2, eh2, bd2) = if is_me {
                        ("200 OK".to_string(), "".to_string(), r#"{"code":0,"success":true,"data":{"user_id":"u-test-123"}}"#.to_string())
                    } else if is_ds {
                        ("200 OK".to_string(), "".to_string(), "function getdss() { return '1700000000000'; };".to_string())
                    } else {
                        (sl.clone(), eh.clone(), bd.clone())
                    };
                    let resp = format!("HTTP/1.1 {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n{}\r\n{}", sl2, bd2.len(), eh2, bd2);
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.flush();
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(std::time::Duration::from_millis(30));
                }
                Err(_) => break,
            }
        }
    });
    thread::sleep(std::time::Duration::from_millis(40));
    MockServer { port, requests }
}


fn run_bin(args: &[&str], mock_port: u16) -> (i32, String, String) {
    let tmp = std::env::temp_dir().join(format!("xhs-int-test-{}-{}", std::process::id(), mock_port));
    std::fs::create_dir_all(&tmp).ok();
    // 写一份最小合法 cookie 供 --yes 路径使用
    let bin_dir = tmp.join("bin");
    std::fs::create_dir_all(&bin_dir).ok();
    std::fs::write(
        bin_dir.join("cookies.json"),
        r###"{"cookies":[{"name":"a1","value":"1a2b3c4d5e6f78901234567890abcdef12345678-1780000000-012345678901234567890123"},{"name":"gid","value":"d0000000000testgid000000000000000000000000"},{"name":"web_session","value":"mock_ws_123"},{"name":"webBuild","value":"6.47.2"}]}"###
    ).ok();;
    let base = format!("http://127.0.0.1:{}", mock_port);
    let out = Command::new(env!("CARGO_BIN_EXE_xhs-cli"))
        .args(args)
        .env("XHS_HOME", &tmp)
        .env("XHS_EDITH_BASE_URL_OVERRIDE", &base)
        .env("XHS_DS_BASE_URL_OVERRIDE", &base)
        .output()
        .unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn all_write_commands_dry_run_have_zero_network_and_exit_0() {
    let mock = spawn_mock("200 OK", "", r#"{"code":0}"#);
    let note = "6500000000000000ff00a1b2";
    let cases: Vec<Vec<&str>> = vec![
        vec!["comment", note, "--text", "写得不错", "--json"],
        vec!["comment", note, "--text", "回复一下", "--reply", "c111"],
        vec!["delete-comment", note, "c123"],
        vec!["like", note],
        vec!["like", note, "--undo"],
        vec!["fav", note],
        vec!["fav", note, "--undo"],
        vec!["like-comment", note, "c123"],
        vec!["like-comment", note, "c123", "--undo"],
    ];
    for args in cases {
        let (code, stdout, stderr) = run_bin(&args, mock.port);
        assert_eq!(code, 0, "args={args:?} stderr={stderr}");
        let v: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap_or_else(|e| panic!("args={args:?} non-json stdout={stdout} e={e}"));
        assert_eq!(v["dry_run"], true, "args={args:?} stdout={stdout}");
        assert_eq!(v["ok"], true);
        assert!(v.get("preview").is_some(), "preview missing: {v}");
    }
    assert_eq!(mock.requests.lock().unwrap().len(), 0, "dry-run must send zero network requests");
}

#[test]
fn write_arguments_invalid_exit_2() {
    let mock = spawn_mock("200 OK", "", r#"{"code":0}"#);
    for args in [
        vec!["comment", "abc123"], // 缺 --text
        vec!["comment", "abc123", "--text", "   "], // 全空白
        vec!["like"],
    ] {
        let (code, _, _) = run_bin(&args, mock.port);
        assert_eq!(code, 2, "expected exit 2 for {args:?}");
    }
}

#[test]
fn comment_and_like_yes_send_expected_payloads() {
    let note = "6500000000000000ff00a1b2";
    {
        let m = spawn_mock("200 OK", "", r#"{"code":0,"success":true,"data":{}}"#);
        let (c, so, se) = run_bin(&["comment", note, "--text", "不错 a+b", "--json", "--yes"], m.port);
        thread::sleep(std::time::Duration::from_millis(100));
        assert_eq!(c, 0, "so={so} se={se}");
        let reqs = m.requests.lock().unwrap();
        assert_eq!(reqs.len(), 1);
        assert!(reqs[0].0.contains("/api/sns/web/v1/comment/post"), "{}", reqs[0].0);
        let body: serde_json::Value = serde_json::from_str(&reqs[0].1).unwrap();
        assert_eq!(body["note_id"], note);
        assert_eq!(body["content"], "不错 a+b");
        assert!(body.get("target_comment_id").is_none());
    }
    {
        let m = spawn_mock("200 OK", "", r#"{"code":0,"success":true}"#);
        let (c, _, _) = run_bin(&["like", note, "--yes"], m.port);
        thread::sleep(std::time::Duration::from_millis(100));
        assert_eq!(c, 0);
        let reqs = m.requests.lock().unwrap();
        assert_eq!(reqs.len(), 1);
        assert!(reqs[0].0.contains("/api/sns/web/v1/note/like"));
        let body: serde_json::Value = serde_json::from_str(&reqs[0].1).unwrap();
        assert_eq!(body["note_oid"], note);
    }
    {
        let m = spawn_mock("200 OK", "", r#"{"code":0,"success":true}"#);
        let (c, _, _) = run_bin(&["like-comment", note, "c999", "--undo", "--yes"], m.port);
        thread::sleep(std::time::Duration::from_millis(100));
        assert_eq!(c, 0);
        let reqs = m.requests.lock().unwrap();
        assert_eq!(reqs.len(), 1);
        assert!(reqs[0].0.contains("/api/sns/web/v1/comment/dislike"));
        let body: serde_json::Value = serde_json::from_str(&reqs[0].1).unwrap();
        assert_eq!(body["comment_id"], "c999");
    }
}

#[test]
fn captcha_461_and_471_exit_5_without_retry_and_expired_exit_3() {
    let note = "6500000000000000ff00a1b2";
    for st in ["461 Unauthorized", "471 Login required"] {
        let m = spawn_mock(st, "Verifytype: 1\r\nVerifyuuid: vt-1\r\n", r#"{"code":300015}"#);
        let (c, _, _) = run_bin(&["fav", note, "--yes"], m.port);
        thread::sleep(std::time::Duration::from_millis(200));
        assert_eq!(c, 5, "expected exit 5 for {st}");
        assert_eq!(m.requests.lock().unwrap().len(), 1, "write must not auto-retry");
    }
    let m = spawn_mock("200 OK", "", r#"{"code":-100,"msg":"not login"}"#);
    let (c, _, _) = run_bin(&["like", note, "--yes"], m.port);
    assert_eq!(c, 3);
    let m2 = spawn_mock("200 OK", "", r#"{"code":300012}"#);
    let (c2, _, _) = run_bin(&["like", note, "--yes"], m2.port);
    assert_eq!(c2, 5);
}
// ===================== Task 8: 序号展开接线测试 =====================

const ORD_NOTE_ID: &str = "6500000000000000ff00abcd";

fn write_ordinal_cookies(home: &std::path::Path) -> String {
    std::fs::create_dir_all(home.join("bin")).unwrap();
    std::fs::write(
        home.join("bin/cookies.json"),
        r#"{"cookies":[{"name":"a1","value":"mock-a1"},{"name":"gid","value":"g1"},{"name":"web_session","value":"mock-ws"},{"name":"webBuild","value":"6.47.2"}]}"#,
    )
    .unwrap();
    xhs_cli::token_index::account_tag_of_cookies(&[xhs_cli::config::CookiePair {
        name: "web_session".to_string(),
        value: "mock-ws".to_string(),
    }])
}

fn save_ordinal_rows(home: &std::path::Path, rows: &[xhs_cli::api::search::SearchRow]) {
    let tag = write_ordinal_cookies(home);
    xhs_cli::token_index::save_last_search_with_tokens(home, rows, "咖啡", &tag).unwrap();
}

fn ordinal_row(id: &str, token: &str) -> xhs_cli::api::search::SearchRow {
    xhs_cli::api::search::SearchRow {
        id: id.to_string(),
        share: token.to_string(),
        title: "标题".to_string(),
        user: "u".to_string(),
        r#type: "normal".to_string(),
        ..Default::default()
    }
}

fn run_ordinal_bin(args: &[&str], home: &std::path::Path, mock_port: Option<u16>) -> (i32, String, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_xhs-cli"));
    cmd.args(args)
        .env("XHS_HOME", home)
        .env("USERPROFILE", home)
        .env("HOME", home);
    if let Some(port) = mock_port {
        let base = format!("http://127.0.0.1:{port}");
        cmd.env("XHS_EDITH_BASE_URL_OVERRIDE", &base)
            .env("XHS_DS_BASE_URL_OVERRIDE", &base);
    } else {
        cmd.env_remove("XHS_EDITH_BASE_URL_OVERRIDE")
            .env_remove("XHS_DS_BASE_URL_OVERRIDE");
    }
    cmd.env("XHS_FETCH_NOTE_GAP_MS", "0")
        .env("XHS_COMMENT_DELAY_MS", "0")
        .env("XHS_SEARCH_PAGE_GAP_MS", "0")
        .env("XHS_SEARCH_KEYWORD_GAP_MS", "0")
        .env("XHS_SUGGEST_GAP_MS", "0")
        .env("XHS_EDIT_STEP_DELAY_MS", "0")
        .output()
        .map(|o| {
            (
                o.status.code().unwrap_or(-1),
                String::from_utf8_lossy(&o.stdout).into_owned(),
                String::from_utf8_lossy(&o.stderr).into_owned(),
            )
        })
        .unwrap()
}

#[test]
fn ordinal_write_dry_run_expands_note_id_without_network() {
    let mock = spawn_mock("200 OK", "", r#"{"code":0}"#);
    let home = std::env::temp_dir().join(format!("xhs-int-ord-{}-dry", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    save_ordinal_rows(&home, &[ordinal_row(ORD_NOTE_ID, "tokA1")]);

    let (c1, so1, se1) = run_ordinal_bin(&["like", "1"], &home, Some(mock.port));
    assert_eq!(c1, 0, "like 1 stderr={se1} stdout={so1}");
    let v1: serde_json::Value = serde_json::from_str(so1.trim()).unwrap();
    assert_eq!(v1["ok"], true);
    assert_eq!(v1["dry_run"], true);
    assert_eq!(v1["preview"]["note_oid"], ORD_NOTE_ID, "preview.note_oid 必须是展开后的真实 note_id: {v1}");

    let (c2, so2, se2) = run_ordinal_bin(&["comment", "1", "--text", "好"], &home, Some(mock.port));
    assert_eq!(c2, 0, "comment 1 stderr={se2}");
    let v2: serde_json::Value = serde_json::from_str(so2.trim()).unwrap();
    assert_eq!(v2["dry_run"], true);
    assert_eq!(v2["preview"]["note_id"], ORD_NOTE_ID, "comment preview.note_id: {v2}");

    let (c3, so3, se3) = run_ordinal_bin(&["fav", "1", "--json"], &home, Some(mock.port));
    assert_eq!(c3, 0, "fav 1 stderr={se3}");
    let v3: serde_json::Value = serde_json::from_str(so3.trim()).unwrap();
    assert_eq!(v3["preview"]["note_id"], ORD_NOTE_ID);

    // comment_id（第 2 位置参数）绝不展开："c2" 原样进入 payload。
    save_ordinal_rows(&home, &[ordinal_row(ORD_NOTE_ID, "tokA1"), ordinal_row("6500000000000000ff00abce", "tokB2")]);
    let (cl, sol, sel) = run_ordinal_bin(&["like-comment", "1", "c2"], &home, Some(mock.port));
    assert_eq!(cl, 0, "like-comment stderr={sel}");
    let vl: serde_json::Value = serde_json::from_str(sol.trim()).unwrap();
    assert_eq!(vl["preview"]["note_id"], ORD_NOTE_ID);
    assert_eq!(vl["preview"]["comment_id"], "c2", "comment_id 不得做序号展开: {vl}");

    let (cd, sod, sed) = run_ordinal_bin(&["delete-comment", "1", "c2"], &home, Some(mock.port));
    assert_eq!(cd, 0, "delete-comment stderr={sed}");
    let vd: serde_json::Value = serde_json::from_str(sod.trim()).unwrap();
    assert_eq!(vd["preview"]["note_id"], ORD_NOTE_ID);
    assert_eq!(vd["preview"]["comment_id"], "c2");

    std::thread::sleep(std::time::Duration::from_millis(50));
    assert_eq!(mock.requests.lock().unwrap().len(), 0, "dry-run 必须 0 网络");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn ordinal_missing_write_exits_2_and_json_error_and_zero_network() {
    let mock = spawn_mock("200 OK", "", r#"{"code":0}"#);
    let home = std::env::temp_dir().join(format!("xhs-int-ord-{}-miss", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    // 已写 cookies（tag 非空）但未写对应序号。
    write_ordinal_cookies(&home);
    for args in [
        vec!["like", "37"],
        vec!["comment", "37", "--text", "好"],
        vec!["like", "2"],
        vec!["like", "37", "--json"],
    ] {
        let (code, so, se) = run_ordinal_bin(&args, &home, Some(mock.port));
        assert_eq!(code, 2, "args={args:?} 应退 2, stdout={so} stderr={se}");
        assert!(!se.trim().is_empty(), "stderr 应打错误文案: {se}");
        if args.contains(&"--json") {
            let v: serde_json::Value = serde_json::from_str(so.trim()).expect("--json 时 stdout 应为错误 JSON");
            assert_eq!(v["ok"], false, "v={v}");
        }
    }

    let (ec, _, ese) = run_ordinal_bin(&["edit", "37", "--title", "新标题"], &home, Some(mock.port));
    assert_eq!(ec, 2, "edit 37 无该序号应退 2: {ese}");
    assert!(!ese.trim().is_empty(), "edit 序号失败 stderr 应有错误文案");

    // 快照 token 不被 xsec_index 串扰：索引写 tokB9 后，序号展开仍取快照 tokA1。
    save_ordinal_rows(&home, &[ordinal_row(ORD_NOTE_ID, "tokA1")]);
    xhs_cli::token_index::save_single_token(&home, ORD_NOTE_ID, "tokB9").unwrap();
    let exp = xhs_cli::note_target::expand_note_target("1", &home).unwrap();
    assert_eq!(exp.source_token.as_deref(), Some("tokA1"), "快照 token 优先于索引");

    std::thread::sleep(std::time::Duration::from_millis(80));
    assert_eq!(mock.requests.lock().unwrap().len(), 0, "序号展开失败必须 0 连接");
    // Spec §4.2 L101 回归：`51`/`99` 超出 1..=50 序号范围，按普通裸 note_id 处理（合法 ASCII 字母数字裸 ID dry-run 退 0 且 note_oid 为原字符串）
    for bare in ["51", "99"] {
        let (c, so, se) = run_ordinal_bin(&["like", bare], &home, Some(mock.port));
        assert_eq!(c, 0, "{bare} 应按裸 note_id dry-run 退 0: {se}");
        let v: serde_json::Value = serde_json::from_str(so.trim()).unwrap();
        assert_eq!(v["preview"]["note_oid"], bare, "裸 ID 不应被当成序号展开");
    }
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn ordinal_edit_dry_run_uses_expanded_id_and_missing_edit_status_exits_2() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let detail_queries = Arc::new(Mutex::new(Vec::<String>::new()));
    let dq = Arc::clone(&detail_queries);
    std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(12);
        while std::time::Instant::now() < deadline {
            match listener.accept() {
                Ok((mut s, _)) => {
                    s.set_nonblocking(false).ok();
                    s.set_read_timeout(Some(std::time::Duration::from_secs(3))).ok();
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 2048];
                    loop {
                        match s.read(&mut tmp) {
                            Ok(0) => break,
                            Ok(n) => { buf.extend_from_slice(&tmp[..n]); if String::from_utf8_lossy(&buf).contains("\r\n\r\n") { break; } }
                            Err(_) => break,
                        }
                    }
                    let req = String::from_utf8_lossy(&buf).into_owned();
                    let first = req.lines().next().unwrap_or("").to_string();
                    let target = first.split_whitespace().nth(1).unwrap_or("");
                    let body = if target.contains("/ds") || target == "/" || target.starts_with("/?") {
                        "function getdss() { return '1700000000000'; };".to_string()
                    } else if target.contains("/user/me") {
                        r#"{"code":0,"success":true,"data":{"user_id":"u1"}}"#.to_string()
                    } else if target.contains("/postgw/note/detail") {
                        dq.lock().unwrap().push(target.to_string());
                        let qid = target.split("note_id=").nth(1).unwrap_or("").split('&').next().unwrap_or("").to_string();
                        serde_json::json!({"code":0,"success":true,"data":{"id":qid,"title":"原标题","desc":"原正文","type":"normal","privacy":{"type":0},"images_list":[{"fileid":"f1","width":100,"height":100}]}}).to_string()
                    } else if target.contains("/postgw/note/business_bind") {
                        r#"{"code":0,"success":true,"data":{"version":1}}"#.to_string()
                    } else {
                        r#"{"code":0,"success":true,"data":{}}"#.to_string()
                    };
                    let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
                    let _ = s.write_all(resp.as_bytes());
                }
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(10)),
            }
        }
    });
    let home = std::env::temp_dir().join(format!("xhs-int-ord-{}-edit", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    save_ordinal_rows(&home, &[ordinal_row(ORD_NOTE_ID, "tokA1")]);
    let (code, so, se) = run_ordinal_bin(&["edit", "1", "--title", "新标题"], &home, Some(port));
    assert_eq!(code, 0, "edit 1 dry-run 退 0: stdout={so} stderr={se}");
    let v: serde_json::Value = serde_json::from_str(so.trim()).unwrap();
    assert_eq!(v["dry_run"], true);
    assert_eq!(v["note_id"], ORD_NOTE_ID, "edit dry-run 必须使用展开后的 note_id: {v}");
    assert!(detail_queries.lock().unwrap().iter().all(|q| q.contains(ORD_NOTE_ID)), "detail 请求必须用展开后的 note_id: {:?}", detail_queries.lock().unwrap());

    let (esc, _, ese) = run_ordinal_bin(&["edit-status", "37"], &home, Some(port));
    assert_eq!(esc, 2, "edit-status 99 无该序号退 2: {ese}");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn ordinal_search_zero_result_clears_stale_ordinals() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let hits = Arc::new(AtomicUsize::new(0));
    let h2 = Arc::clone(&hits);
    std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while std::time::Instant::now() < deadline {
            match listener.accept() {
                Ok((mut s, _)) => {
                    let h3 = Arc::clone(&h2);
                    std::thread::spawn(move || {
                        h3.fetch_add(1, Ordering::SeqCst);
                        s.set_nonblocking(false).ok();
                        s.set_read_timeout(Some(std::time::Duration::from_secs(3))).ok();
                        let mut buf = Vec::new();
                        let mut tmp = [0u8; 4096];
                        loop {
                            match s.read(&mut tmp) {
                                Ok(0) => break,
                                Ok(n) => {
                                    buf.extend_from_slice(&tmp[..n]);
                                    let t = String::from_utf8_lossy(&buf);
                                    if let Some(p) = t.find("\r\n\r\n") {
                                        let cl = t.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok())).unwrap_or(0);
                                        if buf.len() >= p + 4 + cl { break; }
                                    }
                                }
                                Err(_) => break,
                            }
                        }
                        let text = String::from_utf8_lossy(&buf);
                        let path = text.split_whitespace().nth(1).unwrap_or("");
                        let body = if path.contains("/user/me") {
                            r#"{"code":0,"success":true,"data":{"user_id":"u1"}}"#
                        } else if path.contains("sug") {
                            r#"{"code":0,"success":true,"data":{"sug_items":[{"text":"咖啡推荐"}]}}"#
                        } else if path.contains("/ds") || path == "/" || path.starts_with("/?") {
                            "function getdss() { return '1700000000000'; };"
                        } else {
                            r#"{"code":0,"success":true,"data":{"items":[],"has_more":false}}"#
                        };
                        let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
                        let _ = s.write_all(resp.as_bytes());
                        let _ = std::io::Write::flush(&mut s);
                    });
                }
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(5)),
            }
        }
    });
    let home = std::env::temp_dir().join(format!("xhs-int-ord-{}-clear", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    let ten: Vec<_> = (0..10).map(|i| ordinal_row(&format!("{i:024x}"), &format!("tok{i}"))).collect();
    save_ordinal_rows(&home, &ten);
    let base = format!("http://127.0.0.1:{port}");
    let out = Command::new(env!("CARGO_BIN_EXE_xhs-cli"))
        .args(["search", "不存在的词xyz", "--json"])
        .env("XHS_HOME", &home)
        .env("USERPROFILE", &home)
        .env("HOME", &home)
        .env("XHS_EDITH_BASE_URL_OVERRIDE", &base)
        .env("XHS_DS_BASE_URL_OVERRIDE", &base)
        .env("XHS_SEARCH_PAGE_GAP_MS", "0")
        .env("XHS_SEARCH_KEYWORD_GAP_MS", "0")
        .env("XHS_SUGGEST_GAP_MS", "0")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(4), "零结果搜索应退 4: stdout={} stderr={}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    let snap = xhs_cli::token_index::read_last_search(&home).expect("last_search.json 应可读");
    assert!(snap.items.is_empty(), "零结果后 items 必须清空: {:?}", snap.items);

    let before = hits.load(Ordering::SeqCst);
    let (c, _, se) = run_ordinal_bin(&["like", "1"], &home, Some(port));
    assert_eq!(c, 2, "旧序号清空后 like 1 必须退 2: {se}");
    std::thread::sleep(std::time::Duration::from_millis(120));
    assert_eq!(hits.load(Ordering::SeqCst), before, "like 1 失败后不得新增任何 mock 连接");
    let _ = std::fs::remove_dir_all(&home);
}
