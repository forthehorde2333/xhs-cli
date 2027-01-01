//! Task 3: xsec_token 索引测试（纯本地临时目录，不碰真实 ~/.xhs-search）。

use std::path::PathBuf;
use xhs_cli::api::SearchRow;
use xhs_cli::token_index::{load_index, lookup_token, save_search_tokens};

fn tmp_home(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "xhs-token-index-test-{}-{tag}-{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn row(id: &str, share: &str) -> SearchRow {
    SearchRow {
        id: id.to_string(),
        share: share.to_string(),
        title: String::new(),
        user: String::new(),
        r#type: "normal".into(),
        liked: 0,
        collected: 0,
        comments: 0,
        images: 0,
        ..Default::default()
    }
}

#[test]
fn index_merges_updates_and_keeps_latest_500() {
    let home = tmp_home("top500");
    let initial: Vec<SearchRow> = (0..500).map(|i| row(&format!("old{i}"), &format!("tok{i}"))).collect();
    save_search_tokens(&home, &initial).unwrap();
    let newer: Vec<SearchRow> = (0..10).map(|i| row(&format!("new{i}"), &format!("newtok{i}"))).collect();
    std::thread::sleep(std::time::Duration::from_millis(20));
    save_search_tokens(&home, &newer).unwrap();

    let map = load_index(&home);
    assert_eq!(map.len(), 500, "索引应只保留最新 500 条");
    for i in 0..10 {
        assert_eq!(lookup_token(&home, &format!("new{i}")).as_deref(), Some(format!("newtok{i}").as_str()));
    }
    for i in 0..10 {
        assert!(lookup_token(&home, &format!("old{i}")).is_none(), "最旧的 old{i} 应被淘汰");
    }
    assert_eq!(lookup_token(&home, "old499").as_deref(), Some("tok499"));
    assert!(home.join("bin").join("xsec_index.json").is_file());
    assert!(!home.join("bin").join("xsec_index.json.tmp").exists(), "原子写不应残留 tmp");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn corrupt_index_file_returns_empty_without_panic() {
    let home = tmp_home("corrupt");
    std::fs::create_dir_all(home.join("bin")).unwrap();
    std::fs::write(home.join("bin").join("xsec_index.json"), b"not valid json {{{").unwrap();
    let map = load_index(&home);
    assert!(map.is_empty());
    assert_eq!(lookup_token(&home, "anything"), None);
    // 损坏文件后仍可正常写入恢复
    save_search_tokens(&home, &[row("abc", "tok-abc")]).unwrap();
    assert_eq!(lookup_token(&home, "abc").as_deref(), Some("tok-abc"));
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn empty_share_token_not_overwritten() {
    let home = tmp_home("no-overwrite");
    save_search_tokens(&home, &[row("note1", "tok1")]).unwrap();
    save_search_tokens(&home, &[row("note1", ""), row("note1", "   "), row("", "tok2")]).unwrap();
    assert_eq!(lookup_token(&home, "note1").as_deref(), Some("tok1"));
    assert_eq!(load_index(&home).len(), 1);
    let _ = std::fs::remove_dir_all(&home);
}
#[test]
fn concurrent_save_search_tokens_produces_valid_complete_json() {
    let home = std::sync::Arc::new(tmp_home("concurrent"));
    let handles: Vec<_> = (0..4)
        .map(|t| {
            let h = home.clone();
            std::thread::spawn(move || {
                let rows: Vec<SearchRow> = (0..20)
                    .map(|i| row(&format!("t{t}-id{i}"), &format!("tok-{t}-{i}")))
                    .collect();
                save_search_tokens(&h, &rows).expect("并发保存索引应成功");
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    let map = load_index(&home);
    assert!(map.len() >= 20, "并发写后至少应保留 20 条，实际 {}", map.len());
    assert_eq!(map.len(), 80, "跨线程互斥读-改-写不应丢条目");
    let raw = std::fs::read_to_string(home.join("bin").join("xsec_index.json")).unwrap();
    let _: serde_json::Value = serde_json::from_str(&raw).expect("索引文件必须是合法 JSON");
    // 正常释放锁后不应残留锁文件
    assert!(!home.join("bin").join("xsec_index.lock").exists(), "锁文件 Drop 时应清理");
    let _ = std::fs::remove_dir_all(&*home);
}

// ---------- Task 6: 锁超时、陈旧锁恢复与属主 Drop 校验 ----------

#[test]
fn stale_lock_with_old_mtime_is_recovered_quickly() {
    let home = tmp_home("stale-lock");
    let bin = home.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let lock = bin.join("xsec_index.lock");
    std::fs::write(&lock, "dead-owner").unwrap();
    let f = std::fs::OpenOptions::new().write(true).open(&lock).unwrap();
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(5);
    f.set_modified(old).unwrap();
    drop(f);

    let start = std::time::Instant::now();
    save_search_tokens(&home, &[row("note-stale", "tok-stale")]).expect("陈旧锁应被清理并成功写入");
    let elapsed = start.elapsed();
    assert!(elapsed < std::time::Duration::from_secs(1), "陈旧锁恢复应远小于 3.5s 超时，实际 {elapsed:?}");
    assert_eq!(lookup_token(&home, "note-stale").as_deref(), Some("tok-stale"));
    assert!(!lock.exists(), "正常释放后锁文件应被清理");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn fresh_held_lock_times_out_after_about_3_5s() {
    let home = tmp_home("lock-timeout");
    let bin = home.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let lock = bin.join("xsec_index.lock");
    std::fs::write(&lock, "other-owner").unwrap();

    // external_writer_refresh 刻意模拟「外部非协作进程」（不走本库 IndexLockGuard 心跳、只手动刷新 mtime 的进程），
    // 验证面对这类外部持锁者时本库 acquire_index_lock 不会误判 stale、会等待约 3.5s 超时且不删他人锁。
    // 本库 IndexLockGuard 自身心跳保活由新增的 real_heartbeat_lock_holds_mutex_beyond_stale_window 覆盖（不依赖手搓刷 mtime）。
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop2 = std::sync::Arc::clone(&stop);
    let lock2 = lock.clone();
    let external_writer_refresh = std::thread::spawn(move || {
        while !stop2.load(std::sync::atomic::Ordering::Relaxed) {
            if let Ok(f) = std::fs::OpenOptions::new().write(true).open(&lock2) {
                let _ = f.set_times(std::fs::FileTimes::new().set_modified(std::time::SystemTime::now()));
            }
            std::thread::sleep(std::time::Duration::from_millis(150));
        }
    });

    let start = std::time::Instant::now();
    let err = save_search_tokens(&home, &[row("note-timeout", "tok")]).unwrap_err();
    let elapsed = start.elapsed();
    assert!(err.contains("超时") && err.contains("锁"), "超时错误文案: {err}");
    assert!(elapsed >= std::time::Duration::from_millis(3_200), "应等待接近 3.5s 超时，实际 {elapsed:?}");
    assert!(elapsed < std::time::Duration::from_secs(6), "不应远超 3.5s 超时，实际 {elapsed:?}");
    assert!(lock.exists(), "超时不应误删他人的新鲜锁");
    assert_eq!(std::fs::read_to_string(&lock).unwrap().trim(), "other-owner");
    assert!(load_index(&home).is_empty());
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = external_writer_refresh.join();
    let _ = std::fs::remove_dir_all(&home);
}

// ---------- Task 7: last_search.json 快照、账号 tag 与兄弟函数 ----------

use std::collections::BTreeMap;
use xhs_cli::config::CookiePair;
use xhs_cli::note_target::{expand_note_target, expand_note_target_with_tag};
use xhs_cli::token_index::{
    LastSearchItem, TokenEntry, account_tag_of_cookies, build_note_feed_url, clear_last_search,
    last_search_path, lookup_token_entry, lookup_token_fresh, read_last_search,
    save_last_search_with_tokens, save_search_tokens_for_account, save_single_token_with_meta,
    select_cached_token,
};

fn cookie(name: &str, value: &str) -> CookiePair {
    CookiePair { name: name.to_string(), value: value.to_string() }
}

fn bin_file_names(home: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(home.join("bin"))
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    names.sort();
    names
}

#[test]
fn last_search_round_trip_has_expected_keys() {
    let home = tmp_home("last-search-roundtrip");
    save_last_search_with_tokens(
        &home,
        &[row("aaa1", "tok-a"), row("bbb2", "tok-b")],
        "关键词",
        "tag1",
    )
    .unwrap();
    assert_eq!(last_search_path(&home), home.join("bin").join("last_search.json"));
    let snap = read_last_search(&home).expect("应能读回快照");
    assert_eq!(snap.query, "关键词");
    assert_eq!(snap.account_tag, "tag1");
    assert!(snap.updated_at_ms > 0, "updated_at_ms 应为正: {}", snap.updated_at_ms);
    assert_eq!(snap.items.len(), 2);
    assert_eq!(
        snap.items[0],
        LastSearchItem {
            rank: 1,
            note_id: "aaa1".to_string(),
            title: String::new(),
            xsec_token: "tok-a".to_string(),
            xsec_source: "pc_search".to_string(),
        }
    );
    assert_eq!(snap.items[1].rank, 2);
    assert_eq!(snap.items[1].note_id, "bbb2");

    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(last_search_path(&home)).unwrap()).unwrap();
    let mut top: Vec<&str> = raw.as_object().unwrap().keys().map(|k| k.as_str()).collect();
    top.sort();
    assert_eq!(top, vec!["account_tag", "items", "query", "updated_at_ms"], "顶层必须恰好 4 键");
    let mut item_keys: Vec<&str> =
        raw["items"][0].as_object().unwrap().keys().map(|k| k.as_str()).collect();
    item_keys.sort();
    assert_eq!(
        item_keys,
        vec!["note_id", "rank", "title", "xsec_source", "xsec_token"],
        "条目必须恰好 5 键"
    );
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn last_search_truncates_to_50_but_index_keeps_all() {
    let home = tmp_home("truncate50");
    let rows: Vec<SearchRow> =
        (0..60).map(|i| row(&format!("id{i:02}"), &format!("tok{i}"))).collect();
    save_last_search_with_tokens(&home, &rows, "kw", "tagA").unwrap();
    let snap = read_last_search(&home).unwrap();
    assert_eq!(snap.items.len(), 50, "last_search.json 只保留前 50 条");
    assert_eq!(snap.items[0].rank, 1);
    assert_eq!(snap.items[49].rank, 50);
    assert_eq!(snap.items[49].note_id, "id49");
    assert_eq!(load_index(&home).len(), 60, "xsec_index.json 不得被 50 条截断（MAX_ENTRIES=500）");
    let hit = expand_note_target_with_tag("50", &home, "tagA").unwrap();
    assert_eq!(hit.note_id, "id49", "第 50 条可展开");
    assert_eq!(hit.source_token.as_deref(), Some("tok49"));
    // Ruling-2：51 超出 1..=50，不再是序号，按普通 note_id 处理（绝不回退成快照第 51 条）。
    let plain = expand_note_target("51", &home).unwrap();
    assert_eq!(plain.note_id, "51");
    assert_ne!(plain.note_id, "id50", "51 不得被当作序号展开");
    assert_eq!(lookup_token(&home, "id50").as_deref(), Some("tok50"), "第 51 条 token 仍在索引里");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn last_search_filters_empty_ids_and_dedupes_keeping_first() {
    let home = tmp_home("filter");
    let rows = vec![
        row("aaa1", "t1"),
        row("", "t2"),
        row("   ", "t3"),
        row("aaa1", "t4"),
        row("bbb2", "t5"),
    ];
    save_last_search_with_tokens(&home, &rows, "kw", "tagA").unwrap();
    let snap = read_last_search(&home).unwrap();
    let ids: Vec<&str> = snap.items.iter().map(|i| i.note_id.as_str()).collect();
    assert_eq!(ids, vec!["aaa1", "bbb2"], "过滤空 id 并按首次出现去重");
    assert_eq!(snap.items[0].xsec_token, "t1", "去重保留首次出现的 token");
    assert_eq!(snap.items[0].rank, 1);
    assert_eq!(snap.items[1].rank, 2);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn clear_last_search_empties_items_but_keeps_index() {
    let home = tmp_home("clear");
    save_last_search_with_tokens(&home, &[row("aaa1", "tok")], "kw", "tagA").unwrap();
    clear_last_search(&home).unwrap();
    let snap = read_last_search(&home).expect("清空后文件仍应是合法空状态");
    assert!(snap.items.is_empty(), "clear 后 items 必须为空");
    assert!(expand_note_target("1", &home).is_err(), "空快照下序号必须 Err");
    assert_eq!(lookup_token(&home, "aaa1").as_deref(), Some("tok"), "清快照不得清索引");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn atomic_writes_leave_no_tmp_or_lock_residue() {
    let home = tmp_home("no-tmp");
    save_last_search_with_tokens(&home, &[row("aaa1", "tok")], "kw", "tagA").unwrap();
    save_search_tokens(&home, &[row("bbb2", "tok2")]).unwrap();
    save_single_token_with_meta(&home, "ccc3", "tok3", "pc_search", "tagA").unwrap();
    clear_last_search(&home).unwrap();
    let leftovers: Vec<String> =
        bin_file_names(&home).into_iter().filter(|n| n.contains(".tmp")).collect();
    assert!(leftovers.is_empty(), "bin/ 下不得残留临时文件: {leftovers:?}");
    assert!(
        !home.join("bin").join("xsec_index.lock").exists(),
        "正常释放后不得残留锁文件"
    );
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn lookup_token_fresh_respects_max_age_and_old_lookup_ignores_it() {
    let home = tmp_home("fresh");
    std::fs::create_dir_all(home.join("bin")).unwrap();
    let now = xhs_cli::state::now_ms() as i64;
    let day: i64 = 24 * 3600 * 1000;
    let payload = serde_json::json!({"notes": {
        "fresh1": {"xsec_token": "tok-fresh", "source": "pc_search", "updated_at_ms": now - 3_600_000},
        "stale1": {"xsec_token": "tok-stale", "source": "pc_search", "updated_at_ms": now - 25 * 3600 * 1000},
    }});
    std::fs::write(
        home.join("bin").join("xsec_index.json"),
        serde_json::to_string(&payload).unwrap(),
    )
    .unwrap();
    assert_eq!(lookup_token_fresh(&home, "fresh1", day).as_deref(), Some("tok-fresh"));
    assert_eq!(lookup_token_fresh(&home, "stale1", day), None, "超 24h 必须 None");
    assert_eq!(lookup_token_fresh(&home, "missing", day), None, "无条目必须 None");
    assert_eq!(
        lookup_token(&home, "stale1").as_deref(),
        Some("tok-stale"),
        "旧 lookup_token 不看新鲜度（签名与语义零回归）"
    );
    let entry = lookup_token_entry(&home, "fresh1").expect("应能取到条目");
    assert_eq!(entry.xsec_token, "tok-fresh");
    assert_eq!(entry.source, "pc_search");
    assert_eq!(entry.account_tag, "", "旧文件缺 account_tag 时默认空串");
    assert!(lookup_token_entry(&home, "missing").is_none());
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn select_cached_token_follows_three_tag_rules() {
    let mut map: BTreeMap<String, TokenEntry> = BTreeMap::new();
    map.insert(
        "same".to_string(),
        TokenEntry {
            xsec_token: "t1".to_string(),
            source: "pc_feed".to_string(),
            updated_at_ms: 1,
            account_tag: "tagA".to_string(),
        },
    );
    map.insert(
        "legacy".to_string(),
        TokenEntry {
            xsec_token: "t2".to_string(),
            source: String::new(),
            updated_at_ms: 1,
            account_tag: String::new(),
        },
    );
    map.insert(
        "other".to_string(),
        TokenEntry {
            xsec_token: "t3".to_string(),
            source: "pc_search".to_string(),
            updated_at_ms: 1,
            account_tag: "tagB".to_string(),
        },
    );
    map.insert(
        "blank".to_string(),
        TokenEntry {
            xsec_token: "   ".to_string(),
            source: "pc_search".to_string(),
            updated_at_ms: 1,
            account_tag: "tagA".to_string(),
        },
    );
    assert_eq!(
        select_cached_token(&map, "same", "tagA"),
        Some(("t1".to_string(), "pc_feed".to_string())),
        "tag 非空且等于 current → 采用"
    );
    assert_eq!(
        select_cached_token(&map, "legacy", "tagA"),
        Some(("t2".to_string(), "pc_search".to_string())),
        "tag 为空（旧缓存）→ 兼容采用，source 空兜底 pc_search"
    );
    assert_eq!(select_cached_token(&map, "other", "tagA"), None, "tag 非空且不等 → 一律不选");
    assert_eq!(select_cached_token(&map, "other", ""), None, "current 为空也不得跨账号采用");
    assert_eq!(select_cached_token(&map, "blank", "tagA"), None, "空 token 不得采用");
    assert_eq!(select_cached_token(&map, "missing", "tagA"), None);
}

#[test]
fn build_note_feed_url_defaults_source_and_encodes_parameters() {
    assert_eq!(
        build_note_feed_url("abc", "TOK", ""),
        "https://www.xiaohongshu.com/explore/abc?xsec_token=TOK&xsec_source=pc_search"
    );
    assert_eq!(
        build_note_feed_url("abc", "TOK", "pc_feed"),
        "https://www.xiaohongshu.com/explore/abc?xsec_token=TOK&xsec_source=pc_feed"
    );
    // 非法 source 的字符集校验在 CLI 入口（退 2）；本函数只编码不拒绝。
    assert_eq!(
        build_note_feed_url("abc", "TOK", "bad-source"),
        "https://www.xiaohongshu.com/explore/abc?xsec_token=TOK&xsec_source=bad-source"
    );
    // 合法裸 note_id 不被改动
    let id = "68abc1234567890abcdef123456";
    assert_eq!(
        build_note_feed_url(id, "TOK", "pc_search"),
        format!("https://www.xiaohongshu.com/explore/{id}?xsec_token=TOK&xsec_source=pc_search")
    );
    // 参数注入：token 里的 `&xsec_source=` 被编码，整个 URL 里 `xsec_source=` 只出现一次
    let injected = build_note_feed_url("abc", "a&xsec_source=pc_feed", "pc_search");
    assert_eq!(
        injected,
        "https://www.xiaohongshu.com/explore/abc?xsec_token=a%26xsec_source%3Dpc_feed&xsec_source=pc_search"
    );
    assert_eq!(
        injected.matches("xsec_source=").count(),
        1,
        "xsec_source= 只能出现一次: {injected}"
    );
    // source 含空格与 # 被编码
    assert_eq!(
        build_note_feed_url("abc", "TOK", "pc search#frag"),
        "https://www.xiaohongshu.com/explore/abc?xsec_token=TOK&xsec_source=pc%20search%23frag"
    );
    // 其余保留字符：`?` `%` `+` 与 `=` 同样编码
    assert_eq!(
        build_note_feed_url("abc", "a?b%c+d=e", "pc_search"),
        "https://www.xiaohongshu.com/explore/abc?xsec_token=a%3Fb%25c%2Bd%3De&xsec_source=pc_search"
    );
}

#[test]
fn account_tag_of_cookies_is_8_lowercase_hex_and_stable() {
    let both = vec![cookie("web_session", "abc"), cookie("a1", "zzz")];
    let tag = account_tag_of_cookies(&both);
    assert_eq!(tag.len(), 8, "tag 必须是 8 位: {tag}");
    assert!(
        tag.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
        "tag 必须是 8 位小写十六进制: {tag}"
    );
    assert_eq!(tag, account_tag_of_cookies(&both), "同输入必须稳定");
    assert_ne!(tag, account_tag_of_cookies(&[cookie("web_session", "abd")]), "不同值必须不同");
    let a1_only = vec![cookie("a1", "zzz")];
    let a1_tag = account_tag_of_cookies(&a1_only);
    assert_eq!(a1_tag.len(), 8);
    assert_ne!(a1_tag, tag, "缺 web_session 时回退 a1");
    assert_eq!(
        account_tag_of_cookies(&[cookie("web_session", ""), cookie("a1", "zzz")]),
        a1_tag,
        "web_session 为空值时回退 a1"
    );
    assert_eq!(account_tag_of_cookies(&[]), "", "皆空为 \"\"");
    assert_eq!(account_tag_of_cookies(&[cookie("web_session", "")]), "");
    assert_eq!(account_tag_of_cookies(&[cookie("other", "v")]), "");
}

#[test]
fn save_with_meta_records_account_tag_and_source() {
    let home = tmp_home("meta");
    save_search_tokens_for_account(&home, &[row("aaa1", "tok-a")], "tagA", "pc_feed").unwrap();
    let e = lookup_token_entry(&home, "aaa1").unwrap();
    assert_eq!(e.account_tag, "tagA");
    assert_eq!(e.source, "pc_feed");
    save_single_token_with_meta(&home, "bbb2", "tok-b", "pc_search", "tagA").unwrap();
    assert_eq!(lookup_token_entry(&home, "bbb2").unwrap().account_tag, "tagA");
    // 旧签名委托 ("", "pc_search") / ("pc_search", "")
    save_search_tokens(&home, &[row("ccc3", "tok-c")]).unwrap();
    let e3 = lookup_token_entry(&home, "ccc3").unwrap();
    assert_eq!(e3.account_tag, "");
    assert_eq!(e3.source, "pc_search");
    xhs_cli::token_index::save_single_token(&home, "ddd4", "tok-d").unwrap();
    let e4 = lookup_token_entry(&home, "ddd4").unwrap();
    assert_eq!(e4.account_tag, "");
    assert_eq!(e4.source, "pc_search");
    // 空 id / 空 token 不写入
    save_single_token_with_meta(&home, "", "tok", "pc_search", "tagA").unwrap();
    save_single_token_with_meta(&home, "eee5", "   ", "pc_search", "tagA").unwrap();
    assert_eq!(load_index(&home).len(), 4);
    // 空 account_tag 不序列化
    let raw: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(home.join("bin").join("xsec_index.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(raw["notes"]["aaa1"]["account_tag"], "tagA");
    assert!(raw["notes"]["ccc3"].get("account_tag").is_none(), "空 tag 跳过序列化");
    let _ = std::fs::remove_dir_all(&home);
}
#[test]
fn account_tag_of_cookies_matches_sha1_first_8_hex_vectors() {
    // 期望值由 node `crypto.createHash('sha1').update(v).digest('hex').slice(0, 8)` 独立算出，
    // 写死常量保证跨 rustc / 跨工具链稳定（DefaultHasher 做不到）。
    for (value, expected) in [
        ("session-a", "ec9f7e02"),
        ("session-b", "a683c944"),
        ("abc", "a9993e36"),
        ("abd", "cb4cc28d"),
        ("zzz", "40fa37ec"),
    ] {
        let tag = account_tag_of_cookies(&[cookie("web_session", value)]);
        assert_eq!(tag, expected, "web_session={value} 的 SHA-1 前 8 hex 必须是 {expected}");
        assert_eq!(tag.len(), 8);
        assert!(tag.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
    }
    // a1 回退路径同样走 SHA-1：zzz → 40fa37ec
    assert_eq!(account_tag_of_cookies(&[cookie("a1", "zzz")]), "40fa37ec");
}


#[test]
fn read_last_search_checked_distinguishes_missing_vs_corrupt() {
    let home = tmp_home("read-checked");
    assert_eq!(xhs_cli::token_index::read_last_search_checked(&home).unwrap(), None);
    std::fs::create_dir_all(home.join("bin")).unwrap();
    std::fs::write(home.join("bin").join("last_search.json"), "{not valid json").unwrap();
    let err = xhs_cli::token_index::read_last_search_checked(&home).unwrap_err();
    assert!(err.contains("失败"), "应明确报告读取/解析失败: {err}");
    assert_eq!(read_last_search(&home), None);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn save_last_search_lock_timeout_returns_err_without_overwriting() {
    let home = tmp_home("snap-lock-timeout");
    save_last_search_with_tokens(&home, &[row("n1", "t1")], "q1", "tagA").unwrap();
    let lock_path = home.join("bin").join("xsec_index.lock");
    std::fs::write(&lock_path, "other-owner").unwrap();
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop2 = stop.clone();
    let lock2 = lock_path.clone();
    // 保留手搓刷 mtime 的 keeper（Spec §4.3 允许的外部非协作持锁者模拟）：此处测试对象是「外部进程手动刷 mtime 长期占锁」时
    // 快照写/清的超时与降级行为，非 IndexLockGuard 自身心跳（自身心跳已由 real_heartbeat_lock_holds_mutex_beyond_stale_window 覆盖）。
    let keeper = std::thread::spawn(move || {
        while !stop2.load(std::sync::atomic::Ordering::Relaxed) {
            if let Ok(f) = std::fs::OpenOptions::new().write(true).open(&lock2) {
                let _ = f.set_times(std::fs::FileTimes::new().set_modified(std::time::SystemTime::now()));
            }
            std::thread::sleep(std::time::Duration::from_millis(150));
        }
    });
    let res = save_last_search_with_tokens(&home, &[row("n2", "t2")], "q2", "tagA");
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = keeper.join();
    let err = res.expect_err("锁超时时必须返回 Err 而非 Ok");
    assert!(err.contains("获取索引锁超时"), "锁超时错误文案: {err}");
    let snap = read_last_search(&home).expect("原有快照应保留");
    assert_eq!(snap.items.len(), 1, "锁超时不得用空快照覆盖原有快照");
    let _ = std::fs::remove_file(&lock_path);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn clear_last_search_lock_timeout_still_clears_snapshot() {
    let home = tmp_home("clear-lock-timeout");
    save_last_search_with_tokens(&home, &[row("n1", "t1")], "q1", "tagA").unwrap();
    let lock_path = home.join("bin").join("xsec_index.lock");
    std::fs::write(&lock_path, "other-owner").unwrap();
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop2 = stop.clone();
    let lock2 = lock_path.clone();
    // 保留手搓刷 mtime 的 keeper（Spec §4.3 允许的外部非协作持锁者模拟）：此处测试对象是「外部进程手动刷 mtime 长期占锁」时
    // 快照写/清的超时与降级行为，非 IndexLockGuard 自身心跳（自身心跳已由 real_heartbeat_lock_holds_mutex_beyond_stale_window 覆盖）。
    let keeper = std::thread::spawn(move || {
        while !stop2.load(std::sync::atomic::Ordering::Relaxed) {
            if let Ok(f) = std::fs::OpenOptions::new().write(true).open(&lock2) {
                let _ = f.set_times(std::fs::FileTimes::new().set_modified(std::time::SystemTime::now()));
            }
            std::thread::sleep(std::time::Duration::from_millis(150));
        }
    });
    let res = xhs_cli::token_index::clear_last_search(&home);
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = keeper.join();
    assert!(res.is_ok(), "clear_last_search 锁失败降级原子清空应成功: {res:?}");
    assert!(read_last_search(&home).unwrap().items.is_empty(), "clear_last_search 必须清空旧快照");
    let _ = std::fs::remove_file(&lock_path);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn stale_lock_recovered_and_concurrent_writers_do_not_lose_entries() {
    let home = std::sync::Arc::new(tmp_home("lock-hb"));
    let lock_path = home.join("bin").join("xsec_index.lock");
    std::fs::create_dir_all(lock_path.parent().unwrap()).unwrap();
    std::fs::write(&lock_path, "999999-deadbeef").unwrap();
    let past = std::time::SystemTime::now() - std::time::Duration::from_secs(10);
    let f = std::fs::OpenOptions::new().write(true).open(&lock_path).unwrap();
    f.set_times(std::fs::FileTimes::new().set_modified(past)).unwrap();
    drop(f);
    xhs_cli::token_index::save_search_tokens_for_account(&home, &[row("aaaa1111", "tok1")], "tagA", "pc_search").unwrap();
    assert!(!lock_path.exists());
    let mut handles = Vec::new();
    for t in 0..4u32 {
        let h = std::sync::Arc::clone(&home);
        handles.push(std::thread::spawn(move || {
            for i in 0..8u32 {
                let id = format!("{t:02x}{i:02x}abcd");
                let _ = xhs_cli::token_index::save_search_tokens_for_account(&h, &[row(&id, "tok")], "tagA", "pc_search");
            }
        }));
    }
    for h in handles { h.join().unwrap(); }
    let idx = xhs_cli::token_index::load_index(&home);
    for t in 0..4u32 {
        for i in 0..8u32 {
            let id = format!("{t:02x}{i:02x}abcd");
            assert!(idx.contains_key(&id), "并发条目 {id} 不得丢失");
        }
    }
    let _ = std::fs::remove_dir_all(home.as_ref());
}

#[test]
fn save_search_results_and_snapshot_writes_both_under_single_pass() {
    let home = tmp_home("single-tx");
    let rows = vec![row("note1111", "tok111"), row("note2222", "tok222")];
    xhs_cli::token_index::save_search_results_and_snapshot(&home, &rows, "词甲,词乙", "tagA").unwrap();
    let snap = read_last_search(&home).unwrap();
    assert_eq!(snap.query, "词甲,词乙");
    assert_eq!(snap.items.len(), 2);
    assert_eq!(snap.account_tag, "tagA");
    let idx = xhs_cli::token_index::load_index(&home);
    assert_eq!(idx.get("note1111").map(|e| e.xsec_token.as_str()), Some("tok111"));
    xhs_cli::token_index::save_search_results_and_snapshot(&home, &[row("note3333", "tok333")], "kw", "").unwrap();
    assert!(xhs_cli::token_index::load_index(&home).contains_key("note3333"));
    assert!(read_last_search(&home).unwrap().items.is_empty());
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn real_heartbeat_lock_holds_mutex_beyond_stale_window() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let total_start = std::time::Instant::now();
    let home = std::sync::Arc::new(tmp_home("lock-hb-mutex"));
    let lock_path = home.join("bin").join("xsec_index.lock");
    std::fs::create_dir_all(lock_path.parent().unwrap()).unwrap();

    // 4 个写线程并发调用公开 API save_search_tokens 持续 3.6s（跨过 3.0s stale 阈值，覆盖 3.3s 窗口），
    // 全程由库内真实 IndexLockGuard 心跳保活。判据：
    // 1) 监控线程观测锁文件存续期间 mtime 始终新鲜（age < 2.5s，心跳 300ms 刷新有效，未被误判 stale 抢锁）；
    // 2) 每个线程写入的一组互不相同的键（总计 < MAX_ENTRIES=500，不触发容量淘汰）最终全部存在于索引中
    //    —— 若心跳失效导致锁被 stale 抢占或临界区重叠，load_index→merge→写回会发生读改写丢失。
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let stale_heartbeat_observed = std::sync::Arc::new(AtomicBool::new(false));

    let monitor = std::thread::spawn({
        let lp = lock_path.clone();
        let stop = std::sync::Arc::clone(&stop);
        let stale = std::sync::Arc::clone(&stale_heartbeat_observed);
        move || {
            while !stop.load(Ordering::Relaxed) {
                if let Ok(md) = std::fs::metadata(&lp) {
                    if let Ok(mtime) = md.modified() {
                        if let Ok(age) = mtime.elapsed() {
                            if age.as_millis() > 2_500 {
                                stale.store(true, Ordering::Relaxed);
                            }
                        }
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
    });

    let mut handles = Vec::new();
    for t in 0..4u32 {
        let h = std::sync::Arc::clone(&home);
        let stop_c = std::sync::Arc::clone(&stop);
        handles.push(std::thread::spawn(move || {
            let my_ids: Vec<String> = (0..20u32).map(|i| format!("w{t}-k{i:02}")).collect();
            let mut rounds = 0u32;
            while !stop_c.load(Ordering::Relaxed) {
                for (idx, id) in my_ids.iter().enumerate() {
                    // 外部锁超时（3.5s）时单次 Err 允许重试（属正常互斥拒绝），但不能出现部分写入或锁外并发覆盖。
                    let _ = save_search_tokens(&h, &[row(id, &format!("tok-{t}-{rounds}-{idx}"))]);
                }
                rounds += 1;
            }
            (rounds >= 1, my_ids)
        }));
    }

    std::thread::sleep(std::time::Duration::from_millis(3_600));
    stop.store(true, Ordering::Relaxed);
    monitor.join().unwrap();
    let results: Vec<(bool, Vec<String>)> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    let elapsed = total_start.elapsed();

    assert!(elapsed >= std::time::Duration::from_millis(3_300), "观察窗口应 >= 3.3s，实际 {elapsed:?}");
    assert!(!stale_heartbeat_observed.load(Ordering::Relaxed), "心跳保活期间锁文件 mtime 不应超过 2.5s 未刷新");
    let idx = load_index(&home);
    for (ok, ids) in &results {
        assert!(*ok, "每个写线程在 3.6s 内至少完成一轮重试");
        for id in ids {
            assert!(idx.contains_key(id), "真实心跳锁下键 {id} 不得丢失（互斥被击穿导致读改写覆盖）");
        }
    }
    assert!(!lock_path.exists(), "全部守卫释放后锁文件应被清理");
    let _ = std::fs::remove_dir_all(home.as_ref());
}
