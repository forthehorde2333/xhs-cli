//! Task 6: ds 磁盘缓存、TTL、失败退避、dsllt 滚动与会话 UA 测试（全离线 mock）。

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use xhs_cli::ds::{self, DSLLT_ROLL_INTERVAL_MS, DS_RETRY_BACKOFF_MS, DS_TTL_MS};
use xhs_cli::session::{build_session, Session};
use xhs_cli::state::now_ms;

static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct EnvGuard;
impl Drop for EnvGuard {
    fn drop(&mut self) {
        unsafe {
            std::env::remove_var("XHS_DS_BASE_URL_OVERRIDE");
        }
    }
}

fn tmp_home(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "xhs-ds-cache-test-{}-{tag}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
    ));
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    std::fs::write(
        dir.join("bin").join("cookies.json"),
        r#"{"cookies":[{"name":"a1","value":"test-a1"},{"name":"gid","value":"test-gid"}]}"#,
    )
    .unwrap();
    dir
}

fn dsl_script(dsl: &str) -> String {
    format!("function getdss() {{ return '{dsl}'; }};")
}

struct MockDs {
    port: u16,
    hits: Arc<AtomicUsize>,
    uas: Arc<Mutex<Vec<String>>>,
    status: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
}

impl MockDs {
    fn spawn(status: u16, body: String) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let hits = Arc::new(AtomicUsize::new(0));
        let uas = Arc::new(Mutex::new(Vec::new()));
        let status = Arc::new(AtomicUsize::new(status as usize));
        let body = Arc::new(Mutex::new(body));
        let stop = Arc::new(AtomicBool::new(false));
        let h2 = hits.clone();
        let u2 = uas.clone();
        let st2 = status.clone();
        let b2 = body.clone();
        let sp2 = stop.clone();
        std::thread::spawn(move || {
            while !sp2.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream.set_nonblocking(false).unwrap();
                        stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
                        let mut raw = Vec::new();
                        let mut buf = [0u8; 4096];
                        loop {
                            match stream.read(&mut buf) {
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
                        let ua = text
                            .lines()
                            .find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                if k.trim().eq_ignore_ascii_case("user-agent") {
                                    Some(v.trim().to_string())
                                } else {
                                    None
                                }
                            })
                            .unwrap_or_default();
                        u2.lock().unwrap().push(ua);
                        h2.fetch_add(1, Ordering::Relaxed);
                        let st = st2.load(Ordering::Relaxed) as u16;
                        let body = b2.lock().unwrap().clone();
                        let reason = if st == 200 { "OK" } else { "Internal Server Error" };
                        let resp = format!(
                            "HTTP/1.1 {st} {reason}\r\nContent-Type: text/javascript\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.write_all(resp.as_bytes());
                        let _ = stream.flush();
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        MockDs { port, hits, uas, status, stop }
    }

    fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}/api/sec/v1/ds", self.port)
    }

    fn hits(&self) -> usize {
        self.hits.load(Ordering::Relaxed)
    }

    fn set_status(&self, status: u16) {
        self.status.store(status as usize, Ordering::Relaxed);
    }

    fn uas(&self) -> Vec<String> {
        self.uas.lock().unwrap().clone()
    }
}

impl Drop for MockDs {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn cache_path(home: &std::path::Path) -> PathBuf {
    home.join("bin").join("ds_cache.json")
}

fn read_cache(home: &std::path::Path) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(cache_path(home)).unwrap()).unwrap()
}

fn write_cache(home: &std::path::Path, dsl: &str, fetched_at_ms: u64, dsllt: u64) {
    std::fs::write(
        cache_path(home),
        serde_json::json!({"dsl": dsl, "fetched_at_ms": fetched_at_ms, "dsllt": dsllt}).to_string(),
    )
    .unwrap();
}

fn make_session(home: &std::path::Path) -> Session {
    build_session(Some(home.to_str().unwrap())).expect("build_session")
}

#[test]
fn first_fetch_writes_disk_cache_and_new_session_hits_without_network() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let mock = MockDs::spawn(200, dsl_script("1783929625569"));
    let home = tmp_home("first");
    unsafe { std::env::set_var("XHS_DS_BASE_URL_OVERRIDE", mock.base_url()); }
    let _env = EnvGuard;

    let mut s1 = make_session(&home);
    let pair1 = ds::ds_pair(&mut s1).unwrap();
    assert_eq!(mock.hits(), 1, "首次拉取应请求一次 mock");
    let (llt1, dsl1) = pair1.split_once(';').expect("dsl_pair 应为 dsllt;dsl");
    assert_eq!(dsl1, "1783929625569");
    assert!(llt1.parse::<u64>().is_ok(), "dsllt 应为时间戳: {llt1}");
    assert!(cache_path(&home).is_file(), "首次拉取后应写入 ds_cache.json");
    let cache = read_cache(&home);
    assert_eq!(cache["dsl"], "1783929625569");
    assert!(cache["fetched_at_ms"].as_u64().is_some());
    assert!(cache["dsllt"].as_u64().is_some());

    // 模拟新进程：同一 XHS_HOME 的新 Session 应命中磁盘缓存，不再请求。
    let mut s2 = make_session(&home);
    let pair2 = ds::ds_pair(&mut s2).unwrap();
    assert_eq!(mock.hits(), 1, "磁盘缓存命中不应再请求 ds 接口");
    assert_eq!(pair2.split_once(';').unwrap().1, "1783929625569");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn expired_disk_cache_refetches() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let mock = MockDs::spawn(200, dsl_script("1783929625569"));
    let home = tmp_home("expired");
    unsafe { std::env::set_var("XHS_DS_BASE_URL_OVERRIDE", mock.base_url()); }
    let _env = EnvGuard;

    let now = now_ms();
    write_cache(&home, "1783929625569", now.saturating_sub(400_000), now);
    let mut s = make_session(&home);
    let pair = ds::ds_pair(&mut s).unwrap();
    assert_eq!(mock.hits(), 1, "过期缓存应回源拉取一次");
    assert_eq!(pair.split_once(';').unwrap().1, "1783929625569");
    let cache = read_cache(&home);
    assert!(cache["fetched_at_ms"].as_u64().unwrap() >= now, "拉取成功后应刷新 fetched_at_ms");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn failure_backoff_reuses_old_dsl_without_network() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let mock = MockDs::spawn(200, dsl_script("1783929625569"));
    let home = tmp_home("backoff");
    unsafe { std::env::set_var("XHS_DS_BASE_URL_OVERRIDE", mock.base_url()); }
    let _env = EnvGuard;

    let mut s = make_session(&home);
    let first = ds::ds_pair(&mut s).unwrap();
    assert_eq!(mock.hits(), 1);
    assert_eq!(first.split_once(';').unwrap().1, "1783929625569");

    // 让内存里的 _dsl 过期，并让 mock 返回 500。
    s.ds_fetched_at_ms = Some(now_ms().saturating_sub(DS_TTL_MS + 100_000));
    s.ds_last_attempt_ms = None;
    mock.set_status(500);
    let second = ds::ds_pair(&mut s).unwrap();
    assert_eq!(mock.hits(), 2, "过期后应尝试回源一次");
    assert_eq!(second.split_once(';').unwrap().1, "1783929625569", "失败时应复用旧 _dsl");

    // 退避期内再次调用不应发起请求。
    let third = ds::ds_pair(&mut s).unwrap();
    assert_eq!(mock.hits(), 2, "30s 退避期内不得重试");
    assert_eq!(third.split_once(';').unwrap().1, "1783929625569");

    // 模拟退避窗口已过：清掉 ds_last_attempt_ms 后应重新请求。
    s.ds_last_attempt_ms = None;
    let fourth = ds::ds_pair(&mut s).unwrap();
    assert_eq!(mock.hits(), 3, "退避窗口过后应允许再次回源");
    assert_eq!(fourth.split_once(';').unwrap().1, "1783929625569");
    assert_eq!(DS_RETRY_BACKOFF_MS, 30_000);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn first_fetch_failure_without_cache_returns_err() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let mock = MockDs::spawn(500, "oops".to_string());
    let home = tmp_home("first-fail");
    unsafe { std::env::set_var("XHS_DS_BASE_URL_OVERRIDE", mock.base_url()); }
    let _env = EnvGuard;

    let mut s = make_session(&home);
    assert!(!cache_path(&home).exists());
    let res = ds::ds_pair(&mut s);
    assert!(res.is_err(), "无任何缓存且拉取失败必须返回 Err");
    assert_eq!(mock.hits(), 1);
    assert!(!cache_path(&home).exists(), "失败不应写入缓存文件");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn dsllt_rolls_after_interval_without_refetching() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let mock = MockDs::spawn(200, dsl_script("1783929625569"));
    let home = tmp_home("roll");
    unsafe { std::env::set_var("XHS_DS_BASE_URL_OVERRIDE", mock.base_url()); }
    let _env = EnvGuard;

    let now = now_ms();
    let mut s = make_session(&home);
    s.dsl = Some("1783929625569".to_string());
    s.ds_fetched_at_ms = Some(now);
    s.dsllt = Some(now.saturating_sub(DSLLT_ROLL_INTERVAL_MS + 60_000));
    let pair = ds::ds_pair(&mut s).unwrap();
    assert_eq!(mock.hits(), 0, "dsllt 滚动不应重新拉取 ds");
    let (llt, dsl) = pair.split_once(';').unwrap();
    assert_eq!(dsl, "1783929625569");
    let llt: u64 = llt.parse().unwrap();
    let after = now_ms();
    assert!(llt + 1000 >= after, "dsllt 应滚动到当前时间: llt={llt} after={after}");
    assert!(llt >= now.saturating_sub(1000));
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn request_user_agent_matches_session_user_agent() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let mock = MockDs::spawn(200, dsl_script("1783929625569"));
    let home = tmp_home("ua");
    unsafe { std::env::set_var("XHS_DS_BASE_URL_OVERRIDE", mock.base_url()); }
    let _env = EnvGuard;

    let mut s = make_session(&home);
    s.user_agent = "CustomUA/1.0".to_string();
    ds::ds_pair(&mut s).unwrap();
    let uas = mock.uas();
    assert_eq!(uas.len(), 1);
    assert_eq!(uas[0], "CustomUA/1.0", "ds 请求 UA 必须与会话 UA 一致");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn corrupt_cache_file_is_rewritten_from_network() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let mock = MockDs::spawn(200, dsl_script("1783929625569"));
    let home = tmp_home("corrupt");
    unsafe { std::env::set_var("XHS_DS_BASE_URL_OVERRIDE", mock.base_url()); }
    let _env = EnvGuard;

    std::fs::write(cache_path(&home), "{bad").unwrap();
    let mut s = make_session(&home);
    let pair = ds::ds_pair(&mut s).unwrap();
    assert_eq!(mock.hits(), 1, "损坏缓存应回源拉取");
    assert_eq!(pair.split_once(';').unwrap().1, "1783929625569");
    let cache = read_cache(&home);
    assert_eq!(cache["dsl"], "1783929625569", "损坏缓存应被合法 JSON 覆盖修复");
    let _ = std::fs::remove_dir_all(&home);
}
