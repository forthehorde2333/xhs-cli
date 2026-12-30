use xhs_cli::cli_args::{
    CommandSpec, FETCH_SPEC, HOT_SPEC, SEARCH_SPEC, SUGGESTS_SPEC, TOPICS_SPEC, parse_args,
};

const BASIC_SPEC: CommandSpec = CommandSpec {
    bool_flags: &["yes", "undo"],
    value_flags: &["text", "reply"],
    multi_value_flags: &[],
    max_positionals: 2,
};

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| x.to_string()).collect()
}

#[test]
fn basic_parse_bool_value_and_positionals() {
    let p = parse_args(
        &s(&["123", "--text", "你好", "--reply", "456", "--yes"]),
        &BASIC_SPEC,
    )
    .unwrap();
    assert!(p.flag("yes"));
    assert!(!p.flag("undo"));
    assert_eq!(p.value("text"), Some("你好"));
    assert_eq!(p.value("reply"), Some("456"));
    assert_eq!(p.positionals, s(&["123"]));
}

#[test]
fn double_dash_stops_flag_parsing_and_enforces_max_positionals() {
    let spec = CommandSpec {
        max_positionals: 8,
        ..BASIC_SPEC
    };
    let p = parse_args(&s(&["123", "--", "--yes", "--text=x"]), &spec).unwrap();
    assert!(p.flags.is_empty());
    assert_eq!(p.positionals, s(&["123", "--yes", "--text=x"]));

    let err = parse_args(&s(&["123", "--", "--yes", "--text=x"]), &BASIC_SPEC).unwrap_err();
    assert!(err.contains("参数过多"), "err={err}");
}

#[test]
fn unknown_flag_and_missing_value_rejected() {
    let e1 = parse_args(&s(&["123", "--bogus"]), &BASIC_SPEC).unwrap_err();
    assert!(e1.contains("未知参数"), "err={e1}");
    let e2 = parse_args(&s(&["123", "--yes", "--bogus=1"]), &BASIC_SPEC).unwrap_err();
    assert!(e2.contains("未知参数"), "err={e2}");

    let e3 = parse_args(&s(&["--text"]), &BASIC_SPEC).unwrap_err();
    assert!(e3.contains("缺少值"), "err={e3}");
    let e4 = parse_args(&s(&["--text", "--yes"]), &BASIC_SPEC).unwrap_err();
    assert!(e4.contains("缺少值"), "err={e4}");
    let e5 = parse_args(&s(&["--text", ""]), &BASIC_SPEC).unwrap_err();
    assert!(e5.contains("缺少值"), "err={e5}");

    let e6 = parse_args(&s(&["--yes=1"]), &BASIC_SPEC).unwrap_err();
    assert!(e6.contains("不接受赋值"), "err={e6}");
}

#[test]
fn equals_form_keeps_yes_in_value_and_text_substring_not_flag() {
    let p = parse_args(&s(&["123", "--text=--yes"]), &BASIC_SPEC).unwrap();
    assert!(!p.flag("yes"));
    assert_eq!(p.value("text"), Some("--yes"));

    let p2 = parse_args(&s(&["123", "--text", "价格 --yes 合理"]), &BASIC_SPEC).unwrap();
    assert!(!p2.flag("yes"));
    assert_eq!(p2.value("text"), Some("价格 --yes 合理"));

    let p3 = parse_args(&s(&["123", "--text="]), &BASIC_SPEC).unwrap();
    assert_eq!(p3.value("text"), Some(""));

    let p4 = parse_args(&s(&["-"]), &BASIC_SPEC).unwrap();
    assert_eq!(p4.positionals, s(&["-"]));
}

#[test]
fn multi_value_preserves_order_and_value_last_wins() {
    let spec = CommandSpec {
        bool_flags: &[],
        value_flags: &["title"],
        multi_value_flags: &["note", "img"],
        max_positionals: 0,
    };
    let p = parse_args(
        &s(&[
            "--note",
            "A",
            "--note=B",
            "--note",
            "C",
            "--title",
            "t1",
            "--title=t2",
        ]),
        &spec,
    )
    .unwrap();
    assert_eq!(p.values_of("note"), s(&["A", "B", "C"]).as_slice());
    assert_eq!(p.values_of("img"), &[] as &[String]);
    assert_eq!(p.value("title"), Some("t2"));
    assert_eq!(p.value("missing"), None);
}

#[test]
fn xorshift_property_random_tokens_never_leak_unknown_flags() {
    let spec = CommandSpec {
        bool_flags: &["yes"],
        value_flags: &["text"],
        multi_value_flags: &["note"],
        max_positionals: 16,
    };
    let alphabet = [
        "123",
        "--yes",
        "--text",
        "--note",
        "--",
        "--bogus",
        "普通文本",
        "含--yes子串",
        "--text=--yes",
        "-",
    ];
    let mut state: u64 = 0x5EED_1234;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for _ in 0..600 {
        let len = (next() % 8 + 1) as usize;
        let mut input = Vec::with_capacity(len);
        for _ in 0..len {
            input.push(alphabet[(next() as usize) % alphabet.len()].to_string());
        }
        let has_sep = input.iter().any(|t| t == "--");
        if let Ok(p) = parse_args(&input, &spec) {
            for f in &p.flags {
                assert!(spec.bool_flags.contains(&f.as_str()), "非白名单 flag: {f}");
            }
            for k in p.values.keys() {
                assert!(
                    spec.value_flags.contains(&k.as_str())
                        || spec.multi_value_flags.contains(&k.as_str()),
                    "非白名单 value key: {k}"
                );
            }
            assert!(p.positionals.len() <= spec.max_positionals);
            if !has_sep {
                for tok in &input {
                    if let Some(body) = tok.strip_prefix("--") {
                        if let Some((name, _)) = body.split_once('=') {
                            assert!(
                                spec.value_flags.contains(&name)
                                    || spec.multi_value_flags.contains(&name),
                                "Ok 中混入未知赋值 flag: {tok}"
                            );
                        } else {
                            assert!(
                                spec.bool_flags.contains(&body)
                                    || spec.value_flags.contains(&body)
                                    || spec.multi_value_flags.contains(&body),
                                "Ok 中混入未知 flag: {tok}"
                            );
                        }
                    }
                }
            }
        } else if !has_sep {
            // 若 Err 是因为 --flag 缺值或位置参数之外的原因，确认未知 -- token 不会以 Ok 形式变成位置参数。
            assert!(
                input.iter().any(|t| {
                    t.strip_prefix("--").is_some_and(|b| {
                        !b.is_empty()
                            && !spec.bool_flags.contains(&b)
                            && !spec.value_flags.contains(&b)
                            && !spec.multi_value_flags.contains(&b)
                            && !b.split_once('=').is_some_and(|(n, _)| {
                                spec.value_flags.contains(&n) || spec.multi_value_flags.contains(&n)
                            })
                    })
                }) || input
                    .windows(2)
                    .any(|w| (w[0] == "--text" || w[0] == "--note") && w[1].starts_with("--"))
                    || input.last().is_some_and(|l| l == "--text" || l == "--note"),
                "无 -- 分隔且输入全为合法 flag 时却报错: {input:?}"
            );
        }
    }
}

use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct ConnCounter {
    port: u16,
    count: Arc<AtomicUsize>,
    stop: Arc<std::sync::atomic::AtomicBool>,
}

impl ConnCounter {
    fn spawn() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let count = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let c2 = count.clone();
        let s2 = stop.clone();
        std::thread::spawn(move || {
            while !s2.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok(_) => {
                        c2.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(5)),
                }
            }
        });
        ConnCounter { port, count, stop }
    }
}

impl Drop for ConnCounter {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn run_bin_isolated(tag: &str, args: &[&str], counter: &ConnCounter) -> (i32, String, String) {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let home = std::env::temp_dir().join(format!(
        "xhs-cli-args-test-{}-{}-{}",
        std::process::id(),
        tag,
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(home.join("bin")).unwrap();
    std::fs::write(
        home.join("bin/cookies.json"),
        r#"{"cookies":[{"name":"a1","value":"dummy-a1"},{"name":"web_session","value":"dummy"},{"name":"gid","value":"dummy-gid"}]}"#,
    ).unwrap();
    let base = format!("http://127.0.0.1:{}", counter.port);
    let out = Command::new(env!("CARGO_BIN_EXE_xhs-cli"))
        .args(args)
        .env("XHS_HOME", &home)
        .env("USERPROFILE", &home)
        .env("HOME", &home)
        .env("XHS_EDITH_BASE_URL_OVERRIDE", &base)
        .env("XHS_ROS_BASE_URL_OVERRIDE", &base)
        .env("XHS_DS_BASE_URL_OVERRIDE", &base)
        // 让 edit 的步间随机等待归零（仅测试覆盖，不影响其他命令）。
        .env("XHS_EDIT_STEP_DELAY_MS", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    std::fs::remove_dir_all(&home).ok();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn subprocess_safety_gate_dry_run_zero_network_for_yes_like_values() {
    let counter = ConnCounter::spawn();
    let cases: Vec<Vec<&str>> = vec![
        vec!["comment", "123", "--text=--yes"],
        vec!["comment", "123", "--text", "正文含 --yes 字样"],
        vec!["like", "123"],
        vec!["like", "123", "--undo"],
        vec!["fav", "123"],
        vec!["comment", "123", "--reply=--yes", "--text", "hi"],
        vec!["like-comment", "123", "456", "--undo"],
    ];
    for args in cases {
        let (code, stdout, stderr) = run_bin_isolated("dry", &args.to_vec(), &counter);
        assert_eq!(code, 0, "args={args:?} stdout={stdout} stderr={stderr}");
        let v: serde_json::Value = serde_json::from_str(stdout.trim())
            .unwrap_or_else(|e| panic!("非 JSON stdout={stdout} err={e}"));
        assert_eq!(
            v["dry_run"],
            serde_json::Value::Bool(true),
            "args={args:?} stdout={stdout}"
        );
    }
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(
        counter.count.load(Ordering::Relaxed),
        0,
        "dry-run 不得产生任何网络连接"
    );
}

#[test]
fn subprocess_fetch_dir_with_note_substring_not_treated_as_note_mode() {
    let counter = ConnCounter::spawn();
    let (code, _stdout, stderr) = run_bin_isolated(
        "fetch-dir",
        &["fetch", "D:\\mock--note-dir", "--picks", "1"],
        &counter,
    );
    assert_eq!(
        code, 1,
        "目录不存在应走普通 fetch 业务错误(1)而非参数冲突(2): stderr={stderr}"
    );
    assert!(
        stderr.contains("feeds.json"),
        "stderr 应来自普通 fetch 读 feeds.json: {stderr}"
    );
    assert!(
        !stderr.contains("参数冲突"),
        "不得误报 --note 冲突: {stderr}"
    );

    let (code2, _so2, se2) = run_bin_isolated(
        "fetch-conflict",
        &["fetch", "--note", "123", "--picks", "1"],
        &counter,
    );
    assert_eq!(code2, 2, "--note 与 --picks 混用应退出码 2: stderr={se2}");
    assert!(se2.contains("参数冲突"), "stderr={se2}");

    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(
        counter.count.load(Ordering::Relaxed),
        0,
        "冲突与本地失败路径均不得产生网络连接"
    );
}

#[test]
fn subprocess_login_import_cookie_flag_precedence_and_login_usage_exit() {
    use std::io::Write;
    let counter = ConnCounter::spawn();
    let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let home = std::env::temp_dir().join(format!(
        "xhs-cli-args-login-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(home.join("bin")).unwrap();
    std::fs::write(
        home.join("bin/cookies.json"),
        r#"{"cookies":[{"name":"a1","value":"orig-a1"},{"name":"web_session","value":"orig-ws"}]}"#,
    )
    .unwrap();
    let base = format!("http://127.0.0.1:{}", counter.port);
    let run_login = |args: &[&str]| -> std::process::Output {
        Command::new(env!("CARGO_BIN_EXE_xhs-cli"))
            .args(args)
            .env("XHS_HOME", &home)
            .env("USERPROFILE", &home)
            .env("HOME", &home)
            .env("XHS_EDITH_BASE_URL_OVERRIDE", &base)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .unwrap()
    };
    let read_a1 = || -> String {
        let text = std::fs::read_to_string(home.join("bin/cookies.json")).unwrap();
        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
        v["cookies"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == "a1")
            .unwrap()["value"]
            .as_str()
            .unwrap()
            .to_string()
    };

    let o1 = run_login(&["login", "import-cookie", "--cookie", "a1=flag_ck"]);
    assert_eq!(
        o1.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&o1.stderr)
    );
    assert_eq!(read_a1(), "flag_ck");

    let o2 = run_login(&["login", "import-cookie", "a1=pos_ck"]);
    assert_eq!(
        o2.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&o2.stderr)
    );
    assert_eq!(read_a1(), "pos_ck");

    let o3 = run_login(&[
        "login",
        "import-cookie",
        "a1=pos_should_lose",
        "--cookie",
        "a1=flag_wins",
    ]);
    assert_eq!(
        o3.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&o3.stderr)
    );
    assert_eq!(read_a1(), "flag_wins");

    let mut child = Command::new(env!("CARGO_BIN_EXE_xhs-cli"))
        .args(["login", "import-cookie"])
        .env("XHS_HOME", &home)
        .env("USERPROFILE", &home)
        .env("HOME", &home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"a1=stdin_fallback")
        .unwrap();
    let o4 = child.wait_with_output().unwrap();
    assert_eq!(
        o4.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&o4.stderr)
    );
    assert_eq!(read_a1(), "stdin_fallback");
    let text = std::fs::read_to_string(home.join("bin/cookies.json")).unwrap();
    assert!(text.contains("orig-ws"), "web_session 应保留: {text}");

    let o_none = run_login(&["login"]);
    assert_eq!(
        o_none.status.code(),
        Some(2),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&o_none.stdout),
        String::from_utf8_lossy(&o_none.stderr)
    );
    assert!(String::from_utf8_lossy(&o_none.stderr).contains("用法"));
    let o_bad = run_login(&["login", "bogus-sub"]);
    assert_eq!(o_bad.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&o_bad.stderr).contains("用法"));

    std::fs::remove_dir_all(&home).ok();
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(
        counter.count.load(Ordering::Relaxed),
        0,
        "import-cookie 与 login 参数错误均不得产生网络连接"
    );
}

#[test]
fn subprocess_search_non_numeric_count_exits_2_without_network() {
    let counter = ConnCounter::spawn();
    let (code, stdout, stderr) =
        run_bin_isolated("search-bad-count", &["search", "露营", "abc"], &counter);
    assert_eq!(code, 2, "stdout={stdout} stderr={stderr}");
    assert!(stderr.contains("条数必须是非负整数"), "stderr={stderr}");

    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(
        counter.count.load(Ordering::Relaxed),
        0,
        "参数错误不得产生任何网络连接"
    );
}

// ---------- Task 8 Step 2: 写命令安全闸子进程黑盒矩阵 ----------

// ---------- Task 4: §20.1 CommandSpec 唯一定稿表常量断言 ----------

#[test]
fn search_spec_matches_final_table() {
    let bool_flags: &[&str] = &["json", "compact", "quality", "unique-authors"];
    let value_flags: &[&str] = &[
        "sort",
        "type",
        "time",
        "scope",
        "location",
        "min-likes",
        "format",
        "out",
        "fields",
        "max-per-author",
        "lat",
        "lng",
    ];
    let multi_value_flags: &[&str] = &["keyword", "exclude"];
    assert_eq!(SEARCH_SPEC.bool_flags, bool_flags);
    assert_eq!(SEARCH_SPEC.value_flags, value_flags);
    assert_eq!(SEARCH_SPEC.multi_value_flags, multi_value_flags);
    assert_eq!(SEARCH_SPEC.max_positionals, 2);
}

#[test]
fn fetch_spec_matches_final_table() {
    let bool_flags: &[&str] = &[
        "comments",
        "images",
        "all-comments",
        "replies",
        "html",
        "obsidian",
        "video",
        "redact",
        "full-comments",
        "comment-images",
        "live-photos",
        "summary",
        "json",
    ];
    let value_flags: &[&str] = &["picks", "token", "out", "source", "max-roots", "dir"];
    let multi_value_flags: &[&str] = &["note"];
    assert_eq!(FETCH_SPEC.bool_flags, bool_flags);
    assert_eq!(FETCH_SPEC.value_flags, value_flags);
    assert_eq!(FETCH_SPEC.multi_value_flags, multi_value_flags);
    assert_eq!(FETCH_SPEC.max_positionals, usize::MAX);
}

#[test]
fn read_only_command_specs_match_final_table() {
    let json_only: &[&str] = &["json"];
    let empty: &[&str] = &[];

    assert_eq!(SUGGESTS_SPEC.bool_flags, json_only);
    assert_eq!(SUGGESTS_SPEC.value_flags, empty);
    assert_eq!(SUGGESTS_SPEC.multi_value_flags, empty);
    assert_eq!(SUGGESTS_SPEC.max_positionals, 1);

    assert_eq!(HOT_SPEC.bool_flags, json_only);
    assert_eq!(HOT_SPEC.value_flags, empty);
    assert_eq!(HOT_SPEC.multi_value_flags, empty);
    assert_eq!(HOT_SPEC.max_positionals, 0);

    // Ruling-7：TOPICS_SPEC.value_flags 写 &[]（不写 §20.1 的 ["fields"]）。
    assert_eq!(TOPICS_SPEC.bool_flags, json_only);
    assert_eq!(TOPICS_SPEC.value_flags, empty);
    assert_eq!(TOPICS_SPEC.multi_value_flags, empty);
    assert_eq!(TOPICS_SPEC.max_positionals, 1);
}

#[test]
fn search_spec_parses_filters_and_two_positionals() {
    let p = parse_args(
        &s(&[
            "咖啡",
            "20",
            "--sort",
            "liked",
            "--type=1",
            "--keyword",
            "手冲",
            "--keyword",
            "拿铁",
            "--exclude",
            "广告",
            "--lat",
            "31.23",
            "--lng",
            "121.47",
            "--json",
        ]),
        &SEARCH_SPEC,
    )
    .unwrap();
    assert_eq!(p.positionals, s(&["咖啡", "20"]));
    assert_eq!(p.value("sort"), Some("liked"));
    assert_eq!(p.value("type"), Some("1"));
    assert_eq!(p.values_of("keyword"), s(&["手冲", "拿铁"]).as_slice());
    assert_eq!(p.values_of("exclude"), s(&["广告"]).as_slice());
    assert_eq!(p.value("lat"), Some("31.23"));
    assert_eq!(p.value("lng"), Some("121.47"));
    assert!(p.flag("json"));

    let e = parse_args(&s(&["咖啡", "20", "多余"]), &SEARCH_SPEC).unwrap_err();
    assert!(e.contains("参数过多"), "err={e}");
}

fn sample_png_bytes() -> Vec<u8> {
    let mut png = vec![
        0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0x0d, b'I', b'H', b'D', b'R',
    ];
    png.extend_from_slice(&640u32.to_be_bytes());
    png.extend_from_slice(&480u32.to_be_bytes());
    png
}

#[test]
fn subprocess_write_command_safety_gate_matrix_zero_network() {
    let counter = ConnCounter::spawn();
    let img_dir = std::env::temp_dir().join(format!("xhs-cli-gate-img-{}", std::process::id()));
    std::fs::create_dir_all(&img_dir).unwrap();
    let img = img_dir.join("a.png");
    std::fs::write(&img, sample_png_bytes()).unwrap();
    let img_s = img.to_string_lossy().to_string();
    let img_arg = img_s.as_str();
    let cases: Vec<Vec<&str>> = vec![
        vec!["comment", "123", "--text=--yes"],
        vec!["delete-comment", "123", "456"],
        vec!["like", "123", "--undo"],
        vec!["fav", "123"],
        vec!["like-comment", "123", "456"],
        vec!["post", "--title=--yes", "--text", "hi", "--img", img_arg],
        vec!["upload", img_arg],
    ];
    for args in &cases {
        let (code, stdout, stderr) = run_bin_isolated("gate", args, &counter);
        assert_eq!(code, 0, "args={args:?} stdout={stdout} stderr={stderr}");
        let v: serde_json::Value = serde_json::from_str(stdout.trim())
            .unwrap_or_else(|e| panic!("args={args:?} 非 JSON stdout={stdout} err={e}"));
        assert_eq!(
            v["dry_run"],
            serde_json::Value::Bool(true),
            "args={args:?} stdout={stdout}"
        );
        assert!(
            stdout.contains("\"dry_run\":true"),
            "args={args:?} stdout={stdout}"
        );
    }
    // 非法参数组合：空格形式缺值、未知 flag 必须退出 2 且 0 连接。
    let bad_cases: Vec<Vec<&str>> = vec![
        vec!["comment", "123", "--text", "--yes"],
        vec!["delete-comment", "123", "456", "--reply=--yes"],
        vec!["like", "123", "--bogus"],
        vec![
            "post",
            "--title=--yes",
            "--text",
            "--private",
            "--img",
            img_arg,
        ],
        vec![
            "post",
            "--title=--yes",
            "--text",
            "hi",
            "--img",
            "--private",
        ],
    ];
    for args in &bad_cases {
        let (code, stdout, stderr) = run_bin_isolated("gate-bad", args, &counter);
        assert_eq!(code, 2, "args={args:?} stdout={stdout} stderr={stderr}");
    }
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(
        counter.count.load(Ordering::Relaxed),
        0,
        "安全闸 dry-run 与参数错误均不得产生任何网络连接"
    );
    let _ = std::fs::remove_dir_all(&img_dir);
}

// ---------- Task 8 Step 2 例外：edit dry-run 只允许只读原稿预览 ----------

struct EditReadMock {
    port: u16,
    requests: Arc<std::sync::Mutex<Vec<String>>>,
    stop: Arc<std::sync::atomic::AtomicBool>,
}

impl Drop for EditReadMock {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn spawn_edit_readonly_mock() -> EditReadMock {
    use std::io::{Read, Write};
    use std::sync::Mutex;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let requests: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let rec = requests.clone();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let s2 = stop.clone();
    std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !s2.load(Ordering::Relaxed) && std::time::Instant::now() < deadline {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream.set_nonblocking(false).ok();
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    let mut content_len = 0usize;
                    loop {
                        match stream.read(&mut tmp) {
                            Ok(0) => break,
                            Ok(n) => {
                                buf.extend_from_slice(&tmp[..n]);
                                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                    let head = String::from_utf8_lossy(&buf[..pos]).to_string();
                                    for line in head.lines() {
                                        if let Some(v) = line
                                            .to_ascii_lowercase()
                                            .strip_prefix("content-length:")
                                        {
                                            content_len = v.trim().parse().unwrap_or(0);
                                        }
                                    }
                                    if buf.len() >= pos + 4 + content_len {
                                        break;
                                    }
                                }
                            }
                            Err(_) => break,
                        }
                    }
                    let text = String::from_utf8_lossy(&buf).to_string();
                    let mut parts = text.split_whitespace();
                    let method = parts.next().unwrap_or("").to_string();
                    let target = parts.next().unwrap_or("");
                    let path = target.split('?').next().unwrap_or("").to_string();
                    rec.lock().unwrap().push(format!("{method} {path}"));
                    let body = if path.ends_with("/user/me") {
                        r#"{"code":0,"success":true,"data":{"user_id":"me-user-1"}}"#.to_string()
                    } else if path == "/" || path.contains("/ds") {
                        // ds 接口（XHS_DS_BASE_URL_OVERRIDE 直接指向本 mock 根路径）
                        "function getdss() { return '1700000000000'; };".to_string()
                    } else if path.ends_with("/postgw/note/detail") {
                        r#"{"code":0,"success":true,"data":{"id":"123","type":"normal","title":"原标题","desc":"原正文","images_list":[{"fileid":"f1","width":800,"height":600}],"hash_tag":[],"privacy":{"type":0,"op_type":1}}}"#.to_string()
                    } else if path.ends_with("/postgw/note/business_bind") {
                        r#"{"code":0,"success":true,"data":{"version":1,"noteId":0,"optionRelationList":[]}}"#.to_string()
                    } else {
                        r#"{"code":0,"success":true,"data":{}}"#.to_string()
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.flush();
                }
                Err(_) => std::thread::sleep(Duration::from_millis(5)),
            }
        }
    });
    EditReadMock {
        port,
        requests,
        stop,
    }
}

fn run_bin_against_edit_mock(tag: &str, args: &[&str], port: u16) -> (i32, String, String) {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let home = std::env::temp_dir().join(format!(
        "xhs-cli-editgate-{}-{}-{}",
        std::process::id(),
        tag,
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(home.join("bin")).unwrap();
    std::fs::write(
        home.join("bin/cookies.json"),
        r#"{"cookies":[{"name":"a1","value":"dummy-a1"},{"name":"web_session","value":"dummy"},{"name":"gid","value":"dummy-gid"}]}"#,
    ).unwrap();
    let base = format!("http://127.0.0.1:{port}");
    let out = Command::new(env!("CARGO_BIN_EXE_xhs-cli"))
        .args(args)
        .env("XHS_HOME", &home)
        .env("USERPROFILE", &home)
        .env("HOME", &home)
        .env("XHS_EDITH_BASE_URL_OVERRIDE", &base)
        .env("XHS_ROS_BASE_URL_OVERRIDE", &base)
        .env("XHS_DS_BASE_URL_OVERRIDE", &base)
        .env("XHS_EDIT_STEP_DELAY_MS", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    std::fs::remove_dir_all(&home).ok();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn subprocess_edit_dry_run_title_yes_only_reads_original() {
    let mock = spawn_edit_readonly_mock();
    let (code, stdout, stderr) =
        run_bin_against_edit_mock("edit-dry", &["edit", "123", "--title=--yes"], mock.port);
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");
    let v: serde_json::Value = serde_json::from_str(stdout.trim())
        .unwrap_or_else(|e| panic!("非 JSON stdout={stdout} err={e}"));
    assert_eq!(
        v["dry_run"],
        serde_json::Value::Bool(true),
        "stdout={stdout}"
    );
    assert_eq!(v["after_preview"]["common"]["title"], "--yes", "v={v}");
    let reqs = mock.requests.lock().unwrap().clone();
    for r in &reqs {
        assert!(
            r.starts_with("GET "),
            "edit dry-run 只允许只读 GET，实际: {r}（全部: {reqs:?}）"
        );
        let path = r.strip_prefix("GET ").unwrap_or("");
        assert!(
            path.ends_with("/user/me")
                || path == "/"
                || path.contains("/ds")
                || path.ends_with("/postgw/note/detail")
                || path.ends_with("/postgw/note/business_bind"),
            "edit dry-run 只允许 user/me、ds、note/detail、note/business_bind 只读 GET，实际: {r}（全部: {reqs:?}）"
        );
        assert!(
            !path.contains("/spectrum/"),
            "edit dry-run 不得上传图片: {r}"
        );
    }
    assert!(
        reqs.iter().any(|r| r.ends_with("/postgw/note/detail")),
        "应读取原稿 detail: {reqs:?}"
    );
    assert!(
        reqs.iter()
            .any(|r| r.ends_with("/postgw/note/business_bind")),
        "应读取 business_bind: {reqs:?}"
    );
    assert!(
        !reqs.iter().any(|r| r.starts_with("PUT ")),
        "edit dry-run 不得发 PUT: {reqs:?}"
    );
}
