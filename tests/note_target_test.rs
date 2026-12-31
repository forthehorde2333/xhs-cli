//! Task 7: expand_note_target 纯本地展开测试（0 网络）。
//!
//! 覆盖：短序号（权威序号 = 数组下标 + 1，忽略 rank 字段）、note: 前缀、纯数字边界、
//! 非法串、URL 与整段分享文案、xhslink/rednote 拒绝、跨账号保护、快照 token 回退。
//! 每个用例都断言本地计数 mock 的连接数恒为 0（该断言恒真：mock 地址从未注入被测环境，
//! 只表达意图）；0 网络的真正保证是 `note_target_source_has_no_network_apis` 的源码级断言。

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use serde_json::json;
use xhs_cli::api::SearchRow;
use xhs_cli::config::CookiePair;
use xhs_cli::note_target::{
    ExpandedTarget, expand_note_target, expand_note_target_with_ctx, expand_note_target_with_tag,
};
use xhs_cli::token_index::{
    account_tag_of_cookies, last_search_path, save_last_search_with_tokens,
    save_search_tokens, save_search_tokens_for_account,
};

/// 只统计连接数的本地 mock：expand_note_target 必须 0 连接。
struct CountingMock {
    #[allow(dead_code)]
    base_url: String,
    conns: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl Drop for CountingMock {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn spawn_counting_mock() -> CountingMock {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let conns = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let c2 = conns.clone();
    let s2 = stop.clone();
    let handle = std::thread::spawn(move || {
        while !s2.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    c2.fetch_add(1, Ordering::SeqCst);
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                    let mut buf = [0u8; 1024];
                    let _ = stream.read(&mut buf);
                    let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });
    CountingMock {
        base_url: format!("http://{addr}"),
        conns,
        stop,
        handle: Some(handle),
    }
}

fn tmp_home(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "xhs-note-target-test-{}-{tag}-{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
    ));
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    dir
}

fn row(id: &str, share: &str, title: &str) -> SearchRow {
    SearchRow {
        id: id.to_string(),
        share: share.to_string(),
        title: title.to_string(),
        user: String::new(),
        r#type: "normal".to_string(),
        liked: 0,
        collected: 0,
        comments: 0,
        images: 0,
        ..Default::default()
    }
}

fn write_cookies(home: &Path, pairs: &[(&str, &str)]) {
    let cookies: Vec<serde_json::Value> = pairs
        .iter()
        .map(|(n, v)| json!({"name": n, "value": v}))
        .collect();
    std::fs::write(
        home.join("bin").join("cookies.json"),
        serde_json::to_string(&json!({"cookies": cookies})).unwrap(),
    )
    .unwrap();
}

/// 直接写 last_search.json（用于构造 save_* 写不出的边界：乱序 rank、跨账号 tag、空 token）。
fn write_snapshot_raw(home: &Path, account_tag: &str, items: serde_json::Value) {
    let payload = json!({
        "updated_at_ms": 1_700_000_000_000i64,
        "query": "kw",
        "account_tag": account_tag,
        "items": items,
    });
    std::fs::write(last_search_path(home), serde_json::to_string(&payload).unwrap()).unwrap();
}

#[test]
fn ordinal_hits_snapshot_by_array_index_and_uses_item_token() {
    let mock = spawn_counting_mock();
    let home = tmp_home("ordinal");
    write_cookies(&home, &[("web_session", "session-a")]);
    let tag = account_tag_of_cookies(&[CookiePair {
        name: "web_session".to_string(),
        value: "session-a".to_string(),
    }]);
    let rows = vec![
        row("aaa1", "tok-a", "标题A"),
        row("bbb2", "tok-b", "标题B"),
        row("ccc3", "tok-c", "标题C"),
    ];
    save_last_search_with_tokens(&home, &rows, "关键词", &tag).unwrap();

    let first = expand_note_target("1", &home).unwrap();
    assert_eq!(
        first,
        ExpandedTarget {
            note_id: "aaa1".to_string(),
            source_token: Some("tok-a".to_string()),
            source_xsec_source: Some("pc_search".to_string()),
        }
    );
    let third = expand_note_target("3", &home).unwrap();
    assert_eq!(third.note_id, "ccc3");
    assert_eq!(third.source_token.as_deref(), Some("tok-c"));
    assert_eq!(third.source_xsec_source.as_deref(), Some("pc_search"));
    assert_eq!(mock.conns.load(Ordering::SeqCst), 0, "展开必须 0 网络");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn ordinal_ignores_rank_field_and_uses_index_plus_one() {
    let home = tmp_home("rank");
    write_cookies(&home, &[("web_session", "session-a")]);
    let tag = account_tag_of_cookies(&[CookiePair {
        name: "web_session".to_string(),
        value: "session-a".to_string(),
    }]);
    write_snapshot_raw(
        &home,
        &tag,
        json!([
            {"rank": 99, "note_id": "aaa1", "title": "t1", "xsec_token": "tok1", "xsec_source": "pc_search"},
            {"rank": 42, "note_id": "bbb2", "title": "t2", "xsec_token": "tok2", "xsec_source": "pc_feed"},
        ]),
    );
    let got1 = expand_note_target("1", &home).unwrap();
    assert_eq!(got1.note_id, "aaa1", "权威序号 = 数组下标 + 1，rank 字段仅冗余");
    assert_eq!(got1.source_token.as_deref(), Some("tok1"));
    let got2 = expand_note_target("2", &home).unwrap();
    assert_eq!(got2.note_id, "bbb2");
    assert_eq!(got2.source_xsec_source.as_deref(), Some("pc_feed"));
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn ordinal_out_of_range_or_missing_snapshot_err_zero_network() {
    let mock = spawn_counting_mock();
    let empty_home = tmp_home("no-snapshot");
    let err = expand_note_target("1", &empty_home).unwrap_err();
    assert!(err.contains("序号"), "无快照错误文案应提到序号: {err}");

    let home = tmp_home("short-snapshot");
    write_cookies(&home, &[("web_session", "session-a")]);
    let tag = account_tag_of_cookies(&[CookiePair {
        name: "web_session".to_string(),
        value: "session-a".to_string(),
    }]);
    save_last_search_with_tokens(
        &home,
        &[row("aaa1", "tok-a", "A"), row("bbb2", "tok-b", "B"), row("ccc3", "tok-c", "C")],
        "kw",
        &tag,
    )
    .unwrap();
    for bad in ["4", "5", "50"] {
        let err = expand_note_target(bad, &home).unwrap_err();
        assert!(err.contains("序号"), "越界错误文案应提到序号: {err}");
    }
    assert_eq!(mock.conns.load(Ordering::SeqCst), 0, "所有 Err 情形必须 0 网络");
    let _ = std::fs::remove_dir_all(&empty_home);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn corrupt_snapshot_err_zero_network() {
    let mock = spawn_counting_mock();
    let home = tmp_home("corrupt");
    std::fs::write(last_search_path(&home), b"not json {{{").unwrap();
    assert!(expand_note_target("1", &home).is_err(), "损坏快照必须 Err 不得 panic");
    assert_eq!(mock.conns.load(Ordering::SeqCst), 0);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn note_prefix_forces_bare_id_even_for_ordinal_like_value() {
    let home = tmp_home("note-prefix");
    save_last_search_with_tokens(&home, &[row("aaa1", "tok-a", "A")], "kw", "tagA").unwrap();
    let got = expand_note_target("note:1", &home).unwrap();
    assert_eq!(
        got,
        ExpandedTarget {
            note_id: "1".to_string(),
            source_token: None,
            source_xsec_source: None,
        },
        "note: 前缀强制按裸 ID，避开序号歧义"
    );
    assert_eq!(expand_note_target("note:aaa1", &home).unwrap().note_id, "aaa1");
    assert_eq!(expand_note_target("NOTE:1", &home).unwrap().note_id, "1");
    assert!(expand_note_target("note:", &home).is_err());
    assert!(expand_note_target("note:a.b", &home).is_err());
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn numeric_non_ordinal_values_are_plain_note_ids() {
    let home = tmp_home("numeric");
    save_last_search_with_tokens(
        &home,
        &[row("aaa1", "tok-a", "A"), row("bbb2", "tok-b", "B")],
        "kw",
        "tagA",
    )
    .unwrap();
    for raw in ["0", "051", "51", "99", "999", "12345678901234567890"] {
        let got = expand_note_target(raw, &home)
            .unwrap_or_else(|e| panic!("{raw} 应按普通 note_id 处理，却报错: {e}"));
        assert_eq!(got.note_id, raw);
        assert_eq!(got.source_token, None, "{raw} 不得取快照 token");
        assert_eq!(got.source_xsec_source, None, "{raw} 不得取快照 source");
    }
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn invalid_strings_err_zero_network() {
    let mock = spawn_counting_mock();
    let home = tmp_home("invalid");
    let long = "a".repeat(33);
    for bad in [
        "abc/../x",
        "abc?def=1",
        "abc def",
        "a\\b",
        "",
        "a.b",
        "abc:def",
        "中文字符abc",
        long.as_str(),
    ] {
        assert!(
            expand_note_target(bad, &home).is_err(),
            "{bad:?} 应被拒绝"
        );
    }
    assert_eq!(mock.conns.load(Ordering::SeqCst), 0, "非法串必须 0 网络");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn url_forms_extract_id_token_and_source() {
    let home = tmp_home("url");
    let id = "68abc1234567890abcdef123456";
    let cases = [
        (
            format!("https://www.xiaohongshu.com/explore/{id}?xsec_token=TOK1&xsec_source=pc_search"),
            "TOK1",
            "pc_search",
        ),
        (
            format!("https://www.xiaohongshu.com/discovery/item/{id}?xsec_token=TOK2&xsec_source=pc_feed"),
            "TOK2",
            "pc_feed",
        ),
        (
            format!("https://www.xiaohongshu.com/user/profile/5f0a1b2c3d4e/{id}?xsec_token=TOK3&xsec_source=pc_search"),
            "TOK3",
            "pc_search",
        ),
    ];
    for (url, token, source) in cases {
        let got = expand_note_target(&url, &home).unwrap();
        assert_eq!(got.note_id, id, "{url}");
        assert_eq!(got.source_token.as_deref(), Some(token), "{url}");
        assert_eq!(got.source_xsec_source.as_deref(), Some(source), "{url}");
    }
    // URL 不带 token：仍 Ok，token 交由调用方处理，source 兜底 pc_search
    let no_tok = expand_note_target(&format!("https://www.xiaohongshu.com/explore/{id}"), &home).unwrap();
    assert_eq!(no_tok.note_id, id);
    assert_eq!(no_tok.source_token, None);
    assert_eq!(no_tok.source_xsec_source.as_deref(), Some("pc_search"));
    // 协议大小写不敏感
    let upper = expand_note_target(
        &format!("HTTPS://www.xiaohongshu.com/explore/{id}?xsec_token=TOK4"),
        &home,
    )
    .unwrap();
    assert_eq!(upper.note_id, id);
    assert_eq!(upper.source_token.as_deref(), Some("TOK4"));
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn share_text_url_is_cut_at_first_whitespace() {
    let home = tmp_home("share");
    let id = "68abc1234567890abcdef123456";
    let text = format!(
        "79 某某发布了一篇小红书笔记，快来看吧！😆 https://www.xiaohongshu.com/explore/{id}?xsec_token=SHARETOK&xsec_source=pc_search 复制本条信息，打开【小红书】App查看精彩内容！"
    );
    let got = expand_note_target(&text, &home).unwrap();
    assert_eq!(got.note_id, id);
    assert_eq!(got.source_token.as_deref(), Some("SHARETOK"));
    assert_eq!(got.source_xsec_source.as_deref(), Some("pc_search"));
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn xhslink_and_rednote_are_rejected_without_network() {
    let mock = spawn_counting_mock();
    let home = tmp_home("shortlink");
    for raw in [
        "https://xhslink.com/a/abc123",
        "http://xhslink.com/o/xyz",
        "https://www.rednote.com/explore/68abc1234567890abcdef123456",
        "看看这个 https://xhslink.com/a/abc123 复制打开",
    ] {
        assert!(
            expand_note_target(raw, &home).is_err(),
            "{raw} 必须 Err（短链不跟随重定向 / 海外链不支持）"
        );
    }
    assert_eq!(mock.conns.load(Ordering::SeqCst), 0, "短链/海外链必须 0 网络");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn cross_account_snapshot_is_rejected_zero_network() {
    let mock = spawn_counting_mock();
    let home = tmp_home("cross");
    write_cookies(&home, &[("web_session", "session-b")]);
    let tag_b = account_tag_of_cookies(&[CookiePair {
        name: "web_session".to_string(),
        value: "session-b".to_string(),
    }]);
    assert_ne!(tag_b, "tagA");
    write_snapshot_raw(
        &home,
        "tagA",
        json!([{"rank": 1, "note_id": "aaa1", "title": "A", "xsec_token": "tok-a", "xsec_source": "pc_search"}]),
    );
    assert_eq!(expand_note_target_with_tag("1", &home, "tagA").unwrap().note_id, "aaa1");
    assert!(
        expand_note_target_with_tag("1", &home, "tagB").is_err(),
        "跨账号必须 Err"
    );
    assert!(
        expand_note_target_with_tag("1", &home, "").is_err(),
        "当前账号 tag 未知时不得复用他人快照"
    );
    assert!(
        expand_note_target("1", &home).is_err(),
        "从 cookies.json 推导的当前 tag 与快照不一致必须 Err"
    );
    assert_eq!(mock.conns.load(Ordering::SeqCst), 0, "跨账号拒绝必须 0 网络");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn snapshot_empty_token_falls_back_to_local_index() {
    let home = tmp_home("fallback");
    save_search_tokens(&home, &[row("aaa1", "index-tok", "A")]).unwrap();
    write_snapshot_raw(
        &home,
        "tagA",
        json!([{"rank": 1, "note_id": "aaa1", "title": "A", "xsec_token": "", "xsec_source": "pc_feed"}]),
    );
    let got = expand_note_target_with_tag("1", &home, "tagA").unwrap();
    assert_eq!(got.note_id, "aaa1");
    assert_eq!(got.source_token.as_deref(), Some("index-tok"), "快照 token 为空才回退索引");
    assert_eq!(got.source_xsec_source.as_deref(), Some("pc_search"), "回退索引时 source 取索引 source");

    // 条目自带 token 时不再查索引
    write_snapshot_raw(
        &home,
        "tagA",
        json!([{"rank": 1, "note_id": "aaa1", "title": "A", "xsec_token": "snap-tok", "xsec_source": "pc_feed"}]),
    );
    let got2 = expand_note_target_with_tag("1", &home, "tagA").unwrap();
    assert_eq!(got2.source_token.as_deref(), Some("snap-tok"));
    assert_eq!(got2.source_xsec_source.as_deref(), Some("pc_feed"));

    // 快照与索引都没有 token → None，source 兜底 pc_search
    write_snapshot_raw(
        &home,
        "tagA",
        json!([{"rank": 1, "note_id": "zzz9", "title": "Z", "xsec_token": "", "xsec_source": ""}]),
    );
    let got3 = expand_note_target_with_tag("1", &home, "tagA").unwrap();
    assert_eq!(got3.note_id, "zzz9");
    assert_eq!(got3.source_token, None);
    assert_eq!(got3.source_xsec_source.as_deref(), Some("pc_search"));
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn snapshot_entry_with_invalid_note_id_is_rejected() {
    let home = tmp_home("bad-entry");
    write_snapshot_raw(
        &home,
        "tagA",
        json!([{"rank": 1, "note_id": "bad id", "title": "", "xsec_token": "t", "xsec_source": "pc_search"}]),
    );
    assert!(
        expand_note_target_with_tag("1", &home, "tagA").is_err(),
        "快照里非法 note_id 必须 Err"
    );
    write_snapshot_raw(
        &home,
        "tagA",
        json!([{"rank": 1, "note_id": "", "title": "", "xsec_token": "t", "xsec_source": "pc_search"}]),
    );
    assert!(
        expand_note_target_with_tag("1", &home, "tagA").is_err(),
        "快照里空 note_id 必须 Err"
    );
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn all_paths_make_zero_network_connections() {
    let mock = spawn_counting_mock();
    let home = tmp_home("zero-net");
    write_cookies(&home, &[("web_session", "session-a")]);
    let tag = account_tag_of_cookies(&[CookiePair {
        name: "web_session".to_string(),
        value: "session-a".to_string(),
    }]);
    save_last_search_with_tokens(&home, &[row("aaa1", "tok-a", "A")], "kw", &tag).unwrap();
    let _ = expand_note_target("1", &home).unwrap();
    let _ = expand_note_target("2", &home).unwrap_err();
    let _ = expand_note_target("note:aaa1", &home).unwrap();
    let _ = expand_note_target("aaa1", &home).unwrap();
    let _ = expand_note_target("https://xhslink.com/a/x", &home).unwrap_err();
    // 注意：mock 地址从未注入被测环境（`expand_note_target` 无任何 base_url 入参），
    // 此断言恒真，只表达意图；0 网络的真正保证来自 `note_target_source_has_no_network_apis` 源码级断言。
    assert_eq!(
        mock.conns.load(Ordering::SeqCst),
        0,
        "expand_note_target 全程必须 0 网络"
    );
    let _ = std::fs::remove_dir_all(&home);
}
#[test]
fn note_target_source_has_no_network_apis() {
    // 0 网络的真正保证：源码级断言。mock 连接数断言恒真（mock 地址未注入被测环境），
    // 只有这条能在实现里真接网络时失败。
    let src = include_str!("../src/note_target.rs");
    for banned in [
        "wreq",
        "reqwest",
        "std::net",
        "TcpStream",
        "TcpListener",
        "Client::",
        "post_api",
        "get_api",
    ] {
        assert!(
            !src.contains(banned),
            "src/note_target.rs 不得出现网络 API 标识 `{banned}`（必须纯本地 0 网络）"
        );
    }
}

#[test]
fn snapshot_without_account_tag_is_rejected_fail_closed() {
    let mock = spawn_counting_mock();
    let home = tmp_home("ownerless");
    let item = json!([{"rank": 1, "note_id": "aaa1", "title": "A", "xsec_token": "tok-a", "xsec_source": "pc_search"}]);

    // ① 快照 tag 为空 + 当前 tag 为空 → Err
    write_snapshot_raw(&home, "", item.clone());
    assert!(
        expand_note_target_with_tag("1", &home, "").is_err(),
        "无主快照 + 当前 tag 未知必须 Err"
    );
    // ② 快照 tag 为空 + 当前 tag 非空 → Err
    assert!(
        expand_note_target_with_tag("1", &home, "tagA").is_err(),
        "无主快照 + 当前 tag 已知也必须 Err（fail-closed）"
    );
    // 快照 tag 只有空白同样算无主
    write_snapshot_raw(&home, "   ", item.clone());
    assert!(
        expand_note_target_with_tag("1", &home, "tagA").is_err(),
        "全空白 tag 视为无主"
    );
    // ③ 快照 tag 非空 + 当前 tag 为空 → Err
    write_snapshot_raw(&home, "tagA", item.clone());
    assert!(
        expand_note_target_with_tag("1", &home, "").is_err(),
        "当前账号 tag 未知时不得复用他人快照"
    );
    // ④ 快照 tag 非空且相等 → Ok
    let got = expand_note_target_with_tag("1", &home, "tagA").unwrap();
    assert_eq!(got.note_id, "aaa1");
    assert_eq!(got.source_token.as_deref(), Some("tok-a"));
    // 两侧空白不影响匹配
    assert_eq!(expand_note_target_with_tag("1", &home, " tagA ").unwrap().note_id, "aaa1");
    assert_eq!(mock.conns.load(Ordering::SeqCst), 0);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn save_last_search_rejects_empty_account_tag_without_touching_disk() {
    let home = tmp_home("no-tag-save");
    for bad in ["", "   "] {
        let err = save_last_search_with_tokens(&home, &[row("aaa1", "tok-a", "A")], "kw", bad)
            .expect_err("空 account_tag 必须拒绝写入");
        assert!(err.contains("账号标识"), "错误文案应点明账号标识: {err}");
        assert!(err.contains("拒绝写入"), "错误文案应点明拒绝写入: {err}");
    }
    assert!(
        !last_search_path(&home).exists(),
        "拒绝写入时磁盘上不得产生 last_search.json"
    );
    // token 索引同样不得被这次拒绝写入污染
    assert!(
        !home.join("bin").join("xsec_index.json").exists(),
        "拒绝写入不得顺带写 xsec_index.json"
    );
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn snapshot_empty_token_fallback_matches_index_source() {
    let home = tmp_home("fallback-src");
    save_search_tokens_for_account(&home, &[row("aaa1", "idx-tok-1", "A")], "tagA", "pc_search").unwrap();
    write_snapshot_raw(
        &home,
        "tagA",
        json!([{"rank": 1, "note_id": "aaa1", "title": "A", "xsec_token": "", "xsec_source": "pc_feed"}]),
    );
    let t = expand_note_target_with_tag("1", &home, "tagA").unwrap();
    assert_eq!(t.note_id, "aaa1");
    assert_eq!(t.source_token.as_deref(), Some("idx-tok-1"));
    assert_eq!(t.source_xsec_source.as_deref(), Some("pc_search"), "回退索引时 source 应与索引一致");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn snapshot_empty_token_does_not_steal_other_account_cache() {
    let home = tmp_home("fallback-other-acct");
    save_search_tokens_for_account(&home, &[row("aaa1", "tagB-secret-tok", "A")], "tagB", "pc_search").unwrap();
    write_snapshot_raw(
        &home,
        "tagA",
        json!([{"rank": 1, "note_id": "aaa1", "title": "A", "xsec_token": "", "xsec_source": "pc_feed"}]),
    );
    let t = expand_note_target_with_tag("1", &home, "tagA").unwrap();
    assert_eq!(t.source_token, None, "不得跨账号偷用 tagB 的缓存 token");
    assert_eq!(t.source_xsec_source.as_deref(), Some("pc_feed"), "未命中索引时保持快照 source");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn corrupt_snapshot_error_distinguished_from_missing() {
    let home = tmp_home("corrupt-snap");
    std::fs::write(last_search_path(&home), "{bad").unwrap();
    let err = expand_note_target_with_tag("1", &home, "tagA").unwrap_err();
    assert!(err.contains("失败"), "损坏快照应明确报读取/解析失败: {err}");
    assert!(!err.contains("本地没有"), "损坏快照不得误报为本地没有快照: {err}");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn host_check_ignores_query_containing_rednote_com() {
    let home = tmp_home("host-check");
    let url = "https://www.xiaohongshu.com/explore/68a1b2c3d4e5f60718293a4b?xsec_token=ABCtok123&xsec_source=pc_search&redirect=rednote.com";
    let t = expand_note_target_with_tag(url, &home, "tagA").expect("query 里含 rednote.com 不得误判为海外链");
    assert_eq!(t.note_id, "68a1b2c3d4e5f60718293a4b");
    assert_eq!(t.source_token.as_deref(), Some("ABCtok123"));

    // 边界主机校验：短链仅看真实 host（含子域名），query/路径里提到 xhslink.com 不算短链
    let t2 = expand_note_target_with_tag("https://www.xiaohongshu.com/explore/68a1b2c3d4e5f60718293a4b?from=xhslink.com", &home, "tagA").unwrap();
    assert_eq!(t2.note_id, "68a1b2c3d4e5f60718293a4b");
    assert!(expand_note_target_with_tag("https://sub.xhslink.com/a/x", &home, "tagA").is_err());
    assert!(expand_note_target_with_tag("https://www.rednote.com/explore/abc123", &home, "tagA").is_err());
    assert!(expand_note_target_with_tag("https://rednote.com/explore/abc123", &home, "tagA").is_err());
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn expand_note_target_with_ctx_is_pure_memory_and_scoped() {
    let home = tmp_home("ctx-pure");
    // 磁盘上写一个不同的快照，确认 with_ctx 完全不读盘。
    write_snapshot_raw(
        &home,
        "tagA",
        json!([{"rank": 1, "note_id": "diskid1", "title": "D", "xsec_token": "disktok", "xsec_source": "pc_feed"}]),
    );
    let snap: xhs_cli::token_index::LastSearch = serde_json::from_value(json!({
        "account_tag": "tagA",
        "items": [{"rank": 1, "note_id": "memid1", "title": "M", "xsec_token": "", "xsec_source": "pc_feed"}]
    })).unwrap();
    let mut index_map = std::collections::BTreeMap::new();
    index_map.insert("memid1".to_string(), xhs_cli::token_index::TokenEntry {
        xsec_token: "memtok1".to_string(),
        source: "pc_search".to_string(),
        updated_at_ms: 1,
        account_tag: "tagA".to_string(),
    });
    let snap_res = Ok(Some(snap));
    let got = expand_note_target_with_ctx("1", "tagA", &snap_res, &index_map).unwrap();
    assert_eq!(got.note_id, "memid1");
    assert_eq!(got.source_token.as_deref(), Some("memtok1"));
    assert_eq!(got.source_xsec_source.as_deref(), Some("pc_search"));

    let err = expand_note_target_with_ctx("1", "tagA", &Err("io boom".to_string()), &index_map).unwrap_err();
    assert!(err.contains("失败") && err.contains("io boom"), "{err}");
    let miss = expand_note_target_with_ctx("1", "tagA", &Ok(None), &index_map).unwrap_err();
    assert!(miss.contains("本地没有"), "{miss}");

    // URL 尾部中文标点剥离（无空格紧贴标点）
    let u = expand_note_target_with_ctx(
        "看看这个 https://www.xiaohongshu.com/explore/68a1b2c3d4e5f60718293a4b?xsec_token=tokA（推荐）",
        "tagA",
        &Ok(None),
        &index_map,
    ).unwrap();
    assert_eq!(u.note_id, "68a1b2c3d4e5f60718293a4b");
    assert_eq!(u.source_token.as_deref(), Some("tokA"));
    let _ = std::fs::remove_dir_all(&home);
}

