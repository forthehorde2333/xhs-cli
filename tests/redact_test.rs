//! Task 4: URL 脱敏加固（redact_url / scrub_url）与属性测试。

use xhs_cli::http::{redact_url, scrub_url};

struct XorShift(u64);

impl XorShift {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn range(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

fn token(rng: &mut XorShift, len: usize) -> String {
    const CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    (0..len)
        .map(|_| CHARS[rng.range(CHARS.len() as u64) as usize] as char)
        .collect()
}

fn rand_token(rng: &mut XorShift) -> String {
    let len = 4 + (rng.range(8)) as usize;
    token(rng, len)
}

#[test]
fn redact_url_compat_existing() {
    let u = "https://edith.xiaohongshu.com/api/x?phone=13800138000&zone=86&code=123456#frag";
    assert_eq!(
        redact_url(u),
        "https://edith.xiaohongshu.com/api/x?phone=***&zone=***&code=***"
    );
}

#[test]
fn redact_url_masks_bare_query_segment() {
    assert_eq!(
        redact_url("https://edith.xiaohongshu.com/api/x?abcDEF123"),
        "https://edith.xiaohongshu.com/api/x?***"
    );
    // spec 5.1：无 `=` 的裸段整段输出 `***`（不是 `b=***`）
    assert_eq!(
        redact_url("https://edith.xiaohongshu.com/api/x?a=1&b"),
        "https://edith.xiaohongshu.com/api/x?a=***&***"
    );
}

#[test]
fn redact_url_strips_userinfo_and_secrets() {
    let out = redact_url("https://user:pass@edith.xiaohongshu.com/a?token=secret");
    assert!(!out.contains("user:pass"), "{out}");
    assert!(!out.contains("user"), "{out}");
    assert!(!out.contains("pass"), "{out}");
    assert!(!out.contains("secret"), "{out}");
    assert_eq!(out, "https://edith.xiaohongshu.com/a?token=***");
}

#[test]
fn redact_url_masks_empty_or_invalid_keys_whole_segment() {
    assert_eq!(redact_url("https://h/p?=v"), "https://h/p?***");
    assert_eq!(redact_url("https://h/p?bad%20key=1"), "https://h/p?***");
    assert_eq!(
        redact_url("https://h/p?ok=1&=2&bad%20key=3"),
        "https://h/p?ok=***&***&***"
    );
}

#[test]
fn redact_url_hides_login_check_code_query_secret() {
    let url = "https://edith.xiaohongshu.com/api/sns/web/v1/login/check_code?phone=13800138000&code=123456";
    let safe = redact_url(url);
    assert!(!safe.contains("123456"), "{safe}");
    assert!(!safe.contains("13800138000"), "{safe}");
    assert!(safe.contains("code=***"), "{safe}");
}

#[test]
fn scrub_url_handles_host_slash_normalization() {
    let url = "https://edith.xiaohongshu.com?token=SECRET1234";
    let safe = redact_url(url);
    let detail = "wreq echo: https://edith.xiaohongshu.com/?token=SECRET1234 failed";
    let out = scrub_url(detail, url, &safe);
    assert!(!out.contains("SECRET1234"), "{out}");
    assert!(out.contains("token=***"), "{out}");

    let url2 = "https://edith.xiaohongshu.com/?token=SECRET5678";
    let safe2 = redact_url(url2);
    let detail2 = "wreq echo: https://edith.xiaohongshu.com?token=SECRET5678 failed";
    let out2 = scrub_url(detail2, url2, &safe2);
    assert!(!out2.contains("SECRET5678"), "{out2}");
    assert!(out2.contains("token=***"), "{out2}");
}

#[test]
fn redact_url_property_hides_all_random_secrets() {
    let mut rng = XorShift(0x1234_5678_9abc_def1);
    for iter in 0..500 {
        let user = rand_token(&mut rng);
        let pass = rand_token(&mut rng);
        let frag = rand_token(&mut rng);
        let n_parts = 1 + (rng.range(4)) as usize;
        let mut parts: Vec<String> = Vec::new();
        let mut secrets: Vec<String> = vec![user.clone(), pass.clone(), frag.clone()];
        for i in 0..n_parts {
            let val = rand_token(&mut rng);
            secrets.push(val.clone());
            match rng.range(4) {
                0 => parts.push(format!("k{i}={val}")),
                1 => parts.push(val),
                2 => parts.push(format!("={val}")),
                _ => parts.push(format!("bad%20key{i}={val}")),
            }
        }
        let query = parts.join("&");
        let url = format!("https://{user}:{pass}@edith.xiaohongshu.com/api/x?{query}#{frag}");
        let safe = redact_url(&url);
        assert!(!safe.contains('#'), "iter={iter} safe={safe}");
        for s in &secrets {
            assert!(!safe.contains(s.as_str()), "iter={iter} leaked {s} in {safe}");
        }
        let detail = format!("error sending request for uri ({url}): timeout");
        let scrubbed = scrub_url(&detail, &url, &safe);
        for s in &secrets {
            assert!(!scrubbed.contains(s.as_str()), "iter={iter} scrub leaked {s} in {scrubbed}");
        }
    }
}

#[test]
fn scrub_url_property_handles_host_slash_variant() {
    let mut rng = XorShift(0xdead_beef_cafe_1234);
    for iter in 0..500 {
        let secret = rand_token(&mut rng);
        let url = format!("https://edith.xiaohongshu.com?token={secret}");
        let safe = redact_url(&url);
        let echo = format!("https://edith.xiaohongshu.com/?token={secret}");
        let detail = format!("error sending request for uri ({echo}): timeout");
        let scrubbed = scrub_url(&detail, &url, &safe);
        assert!(!scrubbed.contains(&secret), "iter={iter} leaked {secret} in {scrubbed}");

        let url2 = format!("https://edith.xiaohongshu.com/?token={secret}");
        let safe2 = redact_url(&url2);
        let echo2 = format!("https://edith.xiaohongshu.com?token={secret}");
        let detail2 = format!("error sending request for uri ({echo2}): timeout");
        let scrubbed2 = scrub_url(&detail2, &url2, &safe2);
        assert!(!scrubbed2.contains(&secret), "iter={iter} leaked {secret} in {scrubbed2}");
    }
}

use xhs_cli::api::{Comment, SubComment};
use xhs_cli::cli::redact_comment;

fn sample_redact_comment() -> Comment {
    Comment {
        content: "评论".into(), likes: 1, ip: "北京".into(), user: "昵称保留".into(),
        sub: vec![
            SubComment { content: "子1".into(), likes: 0, user: "子A".into(), id: "s1".into(), user_id: "uid-sub-1".into(), reply_to_id: "r1".into(), reply_to_user: "回复对象".into(), images: Vec::new() },
            SubComment { content: "子2".into(), likes: 0, user: "子B".into(), id: "s2".into(), user_id: String::new(), reply_to_id: String::new(), reply_to_user: String::new(), images: Vec::new() },
        ],
        id: "c1".into(), user_id: "uid-user-abc".into(), create_time_ms: 0, is_top: false, images: Vec::new(),
    }
}

#[test]
fn redact_comment_hashes_user_ids_and_clears_ip_without_mutating_input() {
    let c = sample_redact_comment();
    let r = redact_comment(&c);
    assert_eq!(c.ip, "北京", "不修改原输入");
    assert_eq!(c.user_id, "uid-user-abc");
    assert_eq!(r.ip, "");
    assert_eq!(r.user, "昵称保留");
    assert!(r.user_id.starts_with("u_") && r.user_id.len() == 10, "user_id 格式 u_<8hex>: {}", r.user_id);
    assert!(r.user_id[2..].chars().all(|ch| ch.is_ascii_hexdigit() && !ch.is_ascii_uppercase()));
    assert_eq!(r.id, "c1", "评论主键保留");
    assert_eq!(r.sub[0].user_id.len(), 10);
    assert!(r.sub[0].user_id.starts_with("u_"));
    assert_eq!(r.sub[0].user_id, redact_comment(&c).sub[0].user_id, "相同 user_id 哈希一致");
    assert_eq!(r.sub[1].user_id, "", "空 user_id 保持空");
    let mut c2 = sample_redact_comment();
    c2.user_id = "uid-user-abc".into();
    assert_eq!(redact_comment(&c2).user_id, r.user_id, "不同评论相同 user_id 哈希一致");
    let mut c_abc = sample_redact_comment();
    c_abc.user_id = "abc".to_string();
    assert_eq!(redact_comment(&c_abc).user_id, "u_a9993e36", "SHA-1(abc) 前 4 字节精确向量 a9993e36");
}

struct RedactMock { base: String, stop: std::sync::Arc<std::sync::atomic::AtomicBool>, handle: Option<std::thread::JoinHandle<()>> }
impl Drop for RedactMock { fn drop(&mut self) { self.stop.store(true, std::sync::atomic::Ordering::SeqCst); if let Some(h) = self.handle.take() { let _ = h.join(); } } }
fn spawn_redact_mock() -> RedactMock {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let s2 = stop.clone();
    let handle = std::thread::spawn(move || {
        while !s2.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream.set_nonblocking(false).unwrap();
                    stream.set_read_timeout(Some(std::time::Duration::from_secs(3))).ok();
                    let mut buf = [0u8; 8192];
                    let mut raw = Vec::new();
                    loop {
                        match stream.read(&mut buf) { Ok(0) | Err(_) => break, Ok(n) => { raw.extend_from_slice(&buf[..n]); if String::from_utf8_lossy(&raw).contains("\r\n\r\n") { break; } } }
                    }
                    let text = String::from_utf8_lossy(&raw).to_string();
                    let path = text.lines().next().unwrap_or("").split_whitespace().nth(1).unwrap_or("").to_string();
                    let body = if path.starts_with("/api/sec/v1/ds") { "function getdss(){return '1700000000000';}".to_string() } else if path.starts_with("/api/sns/web/v2/user/me") {
                        r#"{"success":true,"data":{"user_id":"mock-user-1"}}"#.to_string()
                    } else if path.starts_with("/api/sns/web/v1/feed") {
                        r#"{"success":true,"data":{"items":[{"id":"68abc123","note_card":{"title":"标题","desc":"正文","type":"normal","user":{"nickname":"作者"},"interact_info":{"liked_count":1},"image_list":[]}}]}}"#.to_string()
                    } else if path.starts_with("/api/sns/web/v2/comment/page") {
                        r#"{"success":true,"data":{"has_more":false,"comments":[{"id":"c1","content":"评论","like_count":3,"ip_location":"上海","user_info":{"nickname":"小明","user_id":"raw-user-id-999"},"sub_comments":[{"id":"s1","content":"子","like_count":0,"user_info":{"nickname":"小红","user_id":"sub-user-id-888"}}]}]}}"#.to_string()
                    } else { r#"{"success":true,"data":{}}"#.to_string() };
                    let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.flush();
                }
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(10)),
            }
        }
    });
    RedactMock { base: format!("http://{addr}"), stop, handle: Some(handle) }
}

#[test]
fn redact_comment_cli_writes_redacted_files_and_leaves_token_caches_untouched() {
    use std::process::Command;
    let home = std::env::temp_dir().join(format!("xhs-redact-cli-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    std::fs::create_dir_all(home.join("bin")).unwrap();
    std::fs::write(home.join("bin").join("cookies.json"), r#"{"cookies":[{"name":"a1","value":"mock-a1","domain":".xiaohongshu.com"},{"name":"web_session","value":"mock-ws","domain":".xiaohongshu.com"},{"name":"gid","value":"mock-gid","domain":".xiaohongshu.com"}]}"#).unwrap();
    let last_search = r#"{"updated_at_ms":1,"query":"q","account_tag":"t","items":[{"rank":1,"note_id":"68abc123","title":"t","xsec_token":"SECRET_TOKEN","xsec_source":"pc_search"}]}"#;
    let xsec_index = r#"{"68abc123":{"token":"SECRET_TOKEN"}}"#;
    std::fs::write(home.join("last_search.json"), last_search).unwrap();
    std::fs::write(home.join("bin").join("xsec_index.json"), xsec_index).unwrap();
    std::fs::write(home.join("xsec_index.json"), xsec_index).unwrap();

    let mock = spawn_redact_mock();
    let out_dir = home.join("out");
    let run_one = |dir: &std::path::Path, redact: bool| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_xhs-cli"));
        cmd.arg("fetch").arg("--note").arg("https://www.xiaohongshu.com/explore/68abc123?xsec_token=SECRET_TOKEN")
            .arg("--comments").arg("--out").arg(dir)
            .env("XHS_HOME", &home).env("USERPROFILE", &home).env("HOME", &home)
            .env("XHS_EDITH_BASE_URL_OVERRIDE", &mock.base)
            .env("XHS_DS_BASE_URL_OVERRIDE", format!("{}/api/sec/v1/ds?appId=xhs-pc-web", mock.base))
            .env("XHS_COMMENT_DELAY_MS", "0").env("XHS_PAGE_DELAY_MS", "0");
        if redact { cmd.arg("--redact"); }
        cmd.output().unwrap()
    };
    let out = run_one(&out_dir, true);
    assert_eq!(out.status.code(), Some(0), "stderr={}", String::from_utf8_lossy(&out.stderr));
    let note_json = std::fs::read_to_string(out_dir.join("note.json")).unwrap();
    let md = std::fs::read_to_string(out_dir.join("笔记.md")).unwrap();
    assert!(!note_json.contains("raw-user-id-999") && !note_json.contains("sub-user-id-888"), "note.json 不得含原始 user_id: {note_json}");
    assert!(!note_json.contains("上海"), "note.json 评论 ip 已清空: {note_json}");
    assert!(note_json.contains("小明"), "评论者昵称保留: {note_json}");
    assert!(note_json.contains("作者"), "note.user 昵称不脱敏");
    assert!(!md.contains("上海"), "笔记.md 评论 ip 清空: {md}");

    let out_plain_dir = home.join("out-plain");
    let plain = run_one(&out_plain_dir, false);
    assert_eq!(plain.status.code(), Some(0));
    let md_plain = std::fs::read_to_string(out_plain_dir.join("笔记.md")).unwrap();
    assert!(md_plain.contains("上海"), "不带 --redact 笔记.md 正常含 IP: {md_plain}");
    let v_plain: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(out_plain_dir.join("note.json")).unwrap()).unwrap();
    assert_eq!(v_plain["comments"][0]["user_id"], "raw-user-id-999");

    assert_eq!(std::fs::read_to_string(home.join("last_search.json")).unwrap(), last_search, "last_search.json 逐字节不变");
    assert_eq!(std::fs::read_to_string(home.join("xsec_index.json")).unwrap(), xsec_index, "xsec_index.json 逐字节不变");
    let _ = std::fs::remove_dir_all(&home);
}

