//! Task 4: 子评论去重、`sub/page` num=30 与直接行映射测试（100% 本地离线 mock）。

use serde_json::json;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::net::TcpListener;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use xhs_cli::api::comment::{get_comments_typed, map_comment_rows, map_comments, push_rows_dedup};
use xhs_cli::session::build_session;

static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct EnvGuard;
impl Drop for EnvGuard {
    fn drop(&mut self) {
        unsafe {
            std::env::remove_var("XHS_EDITH_BASE_URL_OVERRIDE");
            std::env::remove_var("XHS_DS_BASE_URL_OVERRIDE");
            std::env::remove_var("XHS_COMMENT_DELAY_MS");
        }
    }
}

struct RoutedMock {
    base_url: String,
    targets: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Drop for RoutedMock {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn spawn_routed_mock<F>(responder: F) -> RoutedMock
where
    F: Fn(&str) -> String + Send + 'static,
{
    let std_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = std_listener.local_addr().unwrap();
    drop(std_listener);
    let targets = Arc::new(Mutex::new(Vec::<String>::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let t2 = targets.clone();
    let s2 = stop.clone();
    let handle = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async move {
            let listener = TcpListener::bind(addr).await.unwrap();
            while !s2.load(Ordering::SeqCst) {
                let accept = tokio::time::timeout(
                    std::time::Duration::from_millis(100),
                    listener.accept(),
                ).await;
                let Ok(Ok((mut stream, _))) = accept else { continue };
                let mut buf = vec![0u8; 8192];
                let mut raw = Vec::new();
                loop {
                    match tokio::time::timeout(
                        std::time::Duration::from_secs(5),
                        stream.read(&mut buf),
                    ).await {
                        Ok(Ok(0)) | Err(_) | Ok(Err(_)) => break,
                        Ok(Ok(n)) => {
                            raw.extend_from_slice(&buf[..n]);
                            if raw.windows(4).any(|w| w == b"\r\n\r\n") { break; }
                        }
                    }
                }
                let text = String::from_utf8_lossy(&raw).to_string();
                let target = text
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("")
                    .to_string();
                let path = target.split('?').next().unwrap_or("").to_string();
                t2.lock().unwrap().push(target);
                let body = responder(&path);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.flush().await;
            }
        });
    });
    std::thread::sleep(std::time::Duration::from_millis(50));
    RoutedMock {
        base_url: format!("http://{addr}"),
        targets,
        stop,
        handle: Some(handle),
    }
}

#[test]
fn push_rows_dedup_skips_existing_ids_but_keeps_idless_and_empty() {
    let mut target = vec![json!({"id": "s1", "c": "first"})];
    let incoming = vec![
        json!({"id": "s1", "c": "dup"}),
        json!({"id": "s2", "c": "new"}),
        json!({"c": "noid1"}),
        json!({"c": "noid2"}),
        json!({"id": "", "c": "empty1"}),
        json!({"id": "", "c": "empty2"}),
        json!({"id": 123, "c": "num1"}),
        json!({"id": 123, "c": "num2"}),
    ];
    push_rows_dedup(&mut target, &incoming[..7]);
    assert_eq!(target.len(), 7, "非空 id 去重、无 id 与空 id 均保留");
    assert_eq!(target[0]["c"], "first", "保留首次出现的行");
    assert_eq!(target.iter().filter(|v| v["id"] == "s1").count(), 1);
    push_rows_dedup(&mut target, &incoming[7..]);
    assert_eq!(target.iter().filter(|v| v["id"] == 123).count(), 1, "数字 id 也按字符串去重");
}

#[test]
fn map_comment_rows_maps_directly_and_matches_map_comments_order() {
    let rows = vec![
        json!({"id": "c1", "like_count": 2, "sub_comments": [{"id": "s1", "like_count": 9}]}),
        json!({"id": "c2", "like_count": 5}),
    ];
    let mapped = map_comment_rows(&rows);
    assert_eq!(mapped.len(), 2);
    assert_eq!(mapped[0].sub.len(), 1);
    assert_eq!(mapped[1].likes, 5);
    let wrapped = map_comments(&json!({"data": {"comments": rows}}));
    let ids_mapped: Vec<_> = mapped.iter().map(|c| c.id.as_str()).collect();
    let ids_wrapped: Vec<_> = wrapped.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids_mapped, vec!["c1", "c2"]);
    assert_eq!(ids_wrapped, vec!["c2", "c1"], "map_comments 保持按点赞排序的尾部行为");
}

#[tokio::test]
async fn get_comments_typed_sub_page_uses_num_30_and_dedups_preview_subs() {
    let _lock = ENV_LOCK.lock().await;
    let mock = spawn_routed_mock(|path| {
        if path.contains("/api/sec/v1/ds") {
            return "function getdss() { return '1735689600000' }".to_string();
        }
        if path == "/api/sns/web/v2/comment/page" {
            return json!({"success": true, "data": {
                "has_more": false,
                "comments": [{
                    "id": "r1", "content": "root", "like_count": 1,
                    "sub_comment_has_more": true, "sub_comment_cursor": "cur1",
                    "sub_comments": [{"id": "s1", "content": "preview", "like_count": 1}]
                }]
            }}).to_string();
        }
        if path == "/api/sns/web/v2/comment/sub/page" {
            return json!({"success": true, "data": {
                "has_more": false,
                "comments": [
                    {"id": "s1", "content": "paged-dup", "like_count": 1},
                    {"id": "s2", "content": "new-sub", "like_count": 2}
                ]
            }}).to_string();
        }
        json!({"success": true, "data": {}}).to_string()
    });
    unsafe {
        std::env::set_var("XHS_EDITH_BASE_URL_OVERRIDE", &mock.base_url);
        std::env::set_var(
            "XHS_DS_BASE_URL_OVERRIDE",
            format!("{}/api/sec/v1/ds?appId=xhs-pc-web", mock.base_url),
        );
        std::env::set_var("XHS_COMMENT_DELAY_MS", "0");
    }
    let _guard = EnvGuard;
    let home = std::env::temp_dir().join(format!(
        "xhs-t4-dedup-{}-{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
    ));
    std::fs::create_dir_all(home.join("bin")).unwrap();
    std::fs::write(
        home.join("bin").join("cookies.json"),
        r#"{"cookies":[{"name":"a1","value":"test-a1"},{"name":"gid","value":"test-gid"}]}"#,
    ).unwrap();
    let mut s = build_session(Some(home.to_str().unwrap())).expect("build_session");
    let comments = get_comments_typed(
        &mut s,
        "https://www.xiaohongshu.com/explore/abc123?xsec_token=tk",
    ).await.expect("get_comments_typed 应成功");
    let sub_targets: Vec<String> = mock.targets.lock().unwrap().iter()
        .filter(|t| t.starts_with("/api/sns/web/v2/comment/sub/page"))
        .cloned().collect();
    assert!(!sub_targets.is_empty(), "应发起 sub/page 请求");
    assert!(sub_targets.iter().all(|t| t.contains("num=30")), "sub/page 应 num=30，实际: {sub_targets:?}");
    assert_eq!(comments.len(), 1);
    let s1_count = comments[0].sub.iter().filter(|c| c.id == "s1").count();
    assert_eq!(s1_count, 1, "预览与分页重叠的 s1 只保留 1 条: {:?}", comments[0].sub);
    assert_eq!(comments[0].sub.len(), 2);
    drop(s);
    let _ = std::process::Command::new("node")
        .arg("-e")
        .arg("require('fs').rmSync(process.argv[1], { recursive: true, force: true })")
        .arg(&home)
        .status();
}
