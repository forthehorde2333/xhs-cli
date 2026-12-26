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
