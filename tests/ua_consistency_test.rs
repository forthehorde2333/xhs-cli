use serde_json::Value;
use xhs_cli::login::{build_common_headers, reference_release};
use xhs_cli::profile::{ProfileOptions, build_profile_fields, profile_data_options};
use xhs_cli::session::build_session;
use xhs_cli::sign::state::b1_profile_offset_ms;

fn opts_with_cookie(cookie: &str) -> ProfileOptions {
    ProfileOptions {
        timestamp_ms: 1_735_000_000_000,
        ets: 1_735_000_000_000,
        document_cookie: Some(cookie.to_string()),
        ..Default::default()
    }
}

fn temp_home(tag: &str) -> std::path::PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "xhs-rs-ua-{}-{}-{}",
        tag,
        std::process::id(),
        nanos
    ));
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    std::fs::write(
        dir.join("bin").join("cookies.json"),
        r#"{"cookies":[{"name":"a1","value":"x"},{"name":"webBuild","value":"6.47.2"},{"name":"loadts","value":"1735000000100"},{"name":"ets","value":"1735000000123"}]}"#,
    )
    .unwrap();
    dir
}

#[test]
fn profile_options_user_agent_overrides_x1_even_with_web_build_632_cookie() {
    let mut opts = opts_with_cookie("a1=abc; webBuild=6.32.2");
    opts.user_agent = Some("CustomUA/9.9".to_string());
    let fields = build_profile_fields(&opts).unwrap();
    assert_eq!(fields["x1"], Value::String("CustomUA/9.9".to_string()));
    assert_eq!(fields.len(), 82);
    let keys: Vec<&str> = fields.keys().map(|k| k.as_str()).collect();
    assert_eq!(keys[0], "x1");
}

#[test]
fn profile_options_without_user_agent_keeps_web_build_632_cookie_ua() {
    let opts = opts_with_cookie("a1=abc; webBuild=6.32.2");
    assert_eq!(opts.user_agent, None);
    let fields = build_profile_fields(&opts).unwrap();
    let x1 = fields["x1"].as_str().unwrap();
    assert!(x1.contains("Chrome/150.0.0.0"), "{x1}");
}

#[test]
fn profile_options_empty_user_agent_keeps_existing_x1() {
    let mut opts = opts_with_cookie("a1=abc; webBuild=6.32.2");
    opts.user_agent = Some(String::new());
    let fields = build_profile_fields(&opts).unwrap();
    let x1 = fields["x1"].as_str().unwrap();
    assert!(x1.contains("Chrome/150.0.0.0"), "{x1}");
}

#[test]
fn profile_data_options_carries_session_user_agent() {
    let dir = temp_home("opts");
    let mut session = build_session(Some(dir.to_str().unwrap())).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    let opts = profile_data_options(&session);
    assert_eq!(opts.user_agent, Some(session.user_agent.clone()));
    session.user_agent = "CustomUA/9.9".to_string();
    let opts2 = profile_data_options(&session);
    let fields = build_profile_fields(&opts2).unwrap();
    assert_eq!(fields["x1"], Value::String("CustomUA/9.9".to_string()));
}

#[test]
fn build_common_headers_uses_passed_session_ua_and_sec_ch_ua() {
    let ua = "CustomUA/9.9";
    let sec = "\"Chromium\";v=\"999\"";
    let headers = build_common_headers(ua, sec);
    let get = |name: &str| {
        headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    };
    assert_eq!(get("user-agent"), Some(ua));
    assert_eq!(get("sec-ch-ua"), Some(sec));
    assert_eq!(get("sec-fetch-mode"), Some("navigate"));
}

#[test]
fn reference_release_is_stable_across_calls() {
    let a = reference_release();
    let b = reference_release();
    assert_eq!(a, b);
    assert_eq!(a.get("webBuild").and_then(|v| v.as_str()), Some("6.47.2"));
    assert!(a.get("userAgent").and_then(|v| v.as_str()).is_some());
}

#[test]
fn b1_profile_offset_is_read_from_cached_reference_profile() {
    assert_eq!(b1_profile_offset_ms("login"), Some(1839));
    assert_eq!(b1_profile_offset_ms("nope"), None);
}
