//! Task 5: Cookie 删除语义、host/shared 表去重与不变量。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use xhs_cli::config::{CookiePair, Paths};
use xhs_cli::headers::{DEFAULT_SEC_CH_UA, DEFAULT_USER_AGENT};
use xhs_cli::http;
use xhs_cli::session::*;
use xhs_cli::sign::state::b1_reference;

fn pair(name: &str, value: &str) -> CookiePair {
    CookiePair { name: name.to_string(), value: value.to_string() }
}

fn temp_home(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("xhs-rs-session-cookies-{}-{}", tag, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    dir
}

fn paths_for(root: &Path) -> Paths {
    Paths {
        root: root.to_path_buf(),
        spider: root.join("spider"),
        cookie: root.join("bin").join("cookies.json"),
    }
}

fn test_session(root: &Path) -> Session {
    Session {
        home: paths_for(root),
        cookies: Vec::new(),
        host_cookies: HashMap::new(),
        user_id: None,
        loadts: 1735000000100,
        web_build: "6.47.2".into(),
        sign_version: "4.4.3".into(),
        platform: "Windows".into(),
        app_id: "xhs-pc-web".into(),
        user_agent: DEFAULT_USER_AGENT.into(),
        sec_ch_ua: DEFAULT_SEC_CH_UA.into(),
        seq: 0,
        sign_count: 0,
        fingerprint_ready: false,
        b1_state: b1_reference(1735000000100),
        dsl: None,
        dsllt: None,
        ds_fetched_at_ms: None,
        ds_last_attempt_ms: None,
        web_ssk: None,
        client: http::build_client().expect("client"),
    }
}

fn names(cookies: &[CookiePair]) -> Vec<&str> {
    cookies.iter().map(|c| c.name.as_str()).collect()
}

#[test]
fn parse_set_cookies_marks_deletions() {
    let got = http::parse_set_cookies(&[
        "acw_tc=abc; Path=/; Max-Age=0",
        "a1=xyz; Path=/",
        "gid=; Path=/",
    ]);
    assert_eq!(
        got,
        vec![
            ("acw_tc".to_string(), String::new()),
            ("a1".to_string(), "xyz".to_string()),
            ("gid".to_string(), String::new()),
        ]
    );
}

#[test]
fn parse_set_cookies_max_age_zero_tolerant_and_keeps_values() {
    // 大小写、空格容错
    assert_eq!(http::parse_set_cookies(&["foo=bar; max-age=0"]), vec![("foo".into(), String::new())]);
    assert_eq!(http::parse_set_cookies(&["baz=qux; Max-Age = 0; Path=/"]), vec![("baz".into(), String::new())]);
    assert_eq!(http::parse_set_cookies(&["qux=1; MAX-AGE=0"]), vec![("qux".into(), String::new())]);
    // 非 0 max-age 保留值
    assert_eq!(http::parse_set_cookies(&["keep=v; Max-Age=3600"]), vec![("keep".into(), "v".into())]);
    // 无 name 跳过
    assert_eq!(http::parse_set_cookies(&["=x; Path=/"]), Vec::<(String, String)>::new());
    // 普通属性不影响值
    assert_eq!(
        http::parse_set_cookies(&["a1=xyz; Path=/; HttpOnly; Secure"]),
        vec![("a1".into(), "xyz".into())]
    );
}

#[test]
fn merge_response_cookies_deletes_from_session_and_all_hosts_without_writing_disk() {
    let dir = temp_home("delete");
    let cookie_path = dir.join("bin").join("cookies.json");
    let original = r#"{"cookies":[{"name":"a1","value":"x"},{"name":"acw_tc","value":"edge"}]}"#;
    std::fs::write(&cookie_path, original).unwrap();

    let mut s = test_session(&dir);
    s.cookies = vec![pair("a1", "x"), pair("web_session", "s1")];
    s.host_cookies.insert(
        "edith.xiaohongshu.com".into(),
        vec![pair("acw_tc", "edge"), pair("x", "old")],
    );
    s.host_cookies.insert(
        "other.xiaohongshu.com".into(),
        vec![pair("x", "other"), pair("acw_tc", "edge2")],
    );

    // 普通 cookie 删除：session.cookies 与所有 host 表都移除同名项
    merge_response_cookies(&mut s, &[("x".into(), String::new())], "edith.xiaohongshu.com");
    assert!(s.cookies.iter().all(|c| c.name != "x"));
    for list in s.host_cookies.values() {
        assert!(list.iter().all(|c| c.name != "x"));
    }

    // 普通 cookie 空值删除：只删 session.cookies
    merge_response_cookies(&mut s, &[("a1".into(), String::new())], "edith.xiaohongshu.com");
    assert_eq!(names(&s.cookies), vec!["web_session"]);

    // acw_tc 删除：session.cookies 与所有 host 表都移除
    merge_response_cookies(&mut s, &[("acw_tc".into(), String::new())], "edith.xiaohongshu.com");
    assert!(s.cookies.iter().all(|c| c.name != "acw_tc"));
    assert!(s.host_cookies.values().all(|l| l.iter().all(|c| c.name != "acw_tc")));

    // 绝不写盘：临时 XHS_HOME 的 bin/cookies.json 内容未变
    let after = std::fs::read_to_string(&cookie_path).unwrap();
    assert_eq!(after, original);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn merge_response_cookies_keeps_host_and_shared_tables_disjoint() {
    let dir = temp_home("disjoint");
    let mut s = test_session(&dir);
    s.cookies = vec![pair("a1", "x"), pair("x", "1")];
    s.host_cookies.insert("edith.xiaohongshu.com".into(), vec![pair("x", "old")]);
    s.host_cookies.insert("other.xiaohongshu.com".into(), vec![pair("x", "old2")]);

    merge_response_cookies(&mut s, &[("x".into(), "new".into())], "edith.xiaohongshu.com");
    // session.cookies 中 x 原地更新（保持位置）
    assert_eq!(names(&s.cookies), vec!["a1", "x"]);
    assert_eq!(s.cookies[1].value, "new");
    // 所有 host 表不再有 x
    for (host, list) in &s.host_cookies {
        assert!(list.iter().all(|c| c.name != "x"), "{host} 仍有 x");
    }

    // acw_tc 更新：session.cookies 无 acw_tc，只放目标 host 表
    s.cookies.push(pair("acw_tc", "stale"));
    merge_response_cookies(&mut s, &[("acw_tc".into(), "edge".into())], "edith.xiaohongshu.com");
    assert!(s.cookies.iter().all(|c| c.name != "acw_tc"));
    let host = s.host_cookies.get("edith.xiaohongshu.com").unwrap();
    assert_eq!(host.len(), 1);
    assert_eq!(host[0].name, "acw_tc");
    assert_eq!(host[0].value, "edge");
    // 另一 host 表不应被写入 acw_tc
    assert!(s
        .host_cookies
        .get("other.xiaohongshu.com")
        .unwrap()
        .iter()
        .all(|c| c.name != "acw_tc"));

    // 两表交集为空
    let shared_names: HashSet<&str> = s.cookies.iter().map(|c| c.name.as_str()).collect();
    for (host, list) in &s.host_cookies {
        for c in list {
            assert!(!shared_names.contains(c.name.as_str()), "{host} 与共享表重复 {}", c.name);
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn merge_response_cookies_removes_shared_duplicate_when_acw_tc_arrives() {
    let dir = temp_home("acwdedupe");
    let mut s = test_session(&dir);
    // 共享表里人为放一个 acw_tc，合入响应后应被清掉
    s.cookies = vec![pair("a1", "x"), pair("acw_tc", "stale")];
    merge_response_cookies(&mut s, &[("acw_tc".into(), "edge".into())], "edith.xiaohongshu.com");
    assert_eq!(names(&s.cookies), vec!["a1"]);
    let host = s.host_cookies.get("edith.xiaohongshu.com").unwrap();
    assert_eq!(names(host), vec!["acw_tc"]);
    assert_eq!(host[0].value, "edge");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn host_cookie_list_host_overrides_shared_and_keeps_acw_tc_last() {
    let dir = temp_home("hostlist");
    let mut s = test_session(&dir);
    s.host_cookies.insert(
        "edith.xiaohongshu.com".into(),
        vec![pair("x", "host-new"), pair("acw_tc", "edge")],
    );
    let shared = vec![pair("a1", "1"), pair("x", "shared-old"), pair("webBuild", "6.47.2")];
    let list = s.host_cookie_list("edith.xiaohongshu.com", &shared);
    assert_eq!(names(&list), vec!["a1", "webBuild", "x", "acw_tc"]);
    assert_eq!(list[2].value, "host-new");
    assert_eq!(list.last().unwrap().name, "acw_tc");
    assert_eq!(list.first().unwrap().name, "a1");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn host_cookie_list_normalizes_host_and_returns_shared_when_no_host_entries() {
    let dir = temp_home("hostnorm");
    let mut s = test_session(&dir);
    s.host_cookies.insert("edith.xiaohongshu.com".into(), vec![pair("acw_tc", "edge")]);
    let shared = vec![pair("a1", "1")];
    // 大小写、前导点、空白容错
    let list = s.host_cookie_list("  .Edith.Xiaohongshu.COM ", &shared);
    assert_eq!(names(&list), vec!["a1", "acw_tc"]);
    // 无 host 条目时原样返回 shared
    let list2 = s.host_cookie_list("other.xiaohongshu.com", &shared);
    assert_eq!(list2, shared);
    // shared 中人为含 acw_tc 时被 host 表那份覆盖，且只出现一次并仍在末尾
    let shared_with_acw = vec![pair("a1", "1"), pair("acw_tc", "shared-stale")];
    let list3 = s.host_cookie_list("edith.xiaohongshu.com", &shared_with_acw);
    assert_eq!(names(&list3), vec!["a1", "acw_tc"]);
    assert_eq!(list3[1].value, "edge");
    let _ = std::fs::remove_dir_all(&dir);
}
