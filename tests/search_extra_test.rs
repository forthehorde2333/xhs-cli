//! `src/search_extra.rs` 前半：搜索关键词清洗与 URL 误输识别纯函数单测（Spec §70.2 / §70.3 / §70.5）。
//! 纯函数、0 IO、0 网络、0 随机。

use xhs_cli::search_extra::{
    clean_and_validate_keywords, clean_search_keyword, is_url_like_keyword,
};

use serde_json::{Value, json};
use xhs_cli::api::search::{SearchFilterOpts, search_body};
use xhs_cli::cli_args::{CommandSpec, ParsedArgs, parse_args};
use xhs_cli::search_extra::{parse_search_filters, parse_search_geo};

fn v(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

// ---------- clean_search_keyword ----------

#[test]
fn zero_width_chars_are_deleted_not_spaced() {
    // U+200B / U+FEFF 直接删除，两侧汉字直接相邻拼回，绝不能变成「咖啡 机」。
    assert_eq!(
        clean_search_keyword("  咖啡\u{200B}机\u{FEFF} "),
        ("咖啡机".to_string(), true)
    );
    assert_eq!(
        clean_search_keyword("咖啡\u{200B}机"),
        ("咖啡机".to_string(), true)
    );
}

#[test]
fn other_invisible_format_chars_are_deleted() {
    // U+2060 WORD JOINER、U+00AD 软连字符同样直接删除。
    assert_eq!(
        clean_search_keyword("敏\u{2060}感\u{00AD}肌"),
        ("敏感肌".to_string(), true)
    );
    assert_eq!(
        clean_search_keyword("a\u{200E}b\u{200F}c"),
        ("abc".to_string(), true)
    );
}

#[test]
fn abnormal_spaces_become_single_half_width_space() {
    assert_eq!(
        clean_search_keyword("敏感肌\u{00A0}\u{00A0}  面霜\u{3000}保湿"),
        ("敏感肌 面霜 保湿".to_string(), true)
    );
    assert_eq!(
        clean_search_keyword("a\u{202F}b"),
        ("a b".to_string(), true)
    );
    assert_eq!(
        clean_search_keyword("a\u{2028}b\u{2029}c"),
        ("a b c".to_string(), true)
    );
    assert_eq!(
        clean_search_keyword("a\tb\nc\rd"),
        ("a b c d".to_string(), true)
    );
    // 其它控制字符（U+0007 BEL 等）同样压平为半角空格。
    assert_eq!(clean_search_keyword("a\u{7}b"), ("a b".to_string(), true));
}

#[test]
fn bidi_controls_are_deleted() {
    assert_eq!(
        clean_search_keyword("\u{202E}reverse\u{202C}"),
        ("reverse".to_string(), true)
    );
    assert_eq!(
        clean_search_keyword("\u{2066}iso\u{2069}"),
        ("iso".to_string(), true)
    );
    assert_eq!(
        clean_search_keyword("a\u{202A}b\u{202D}c"),
        ("abc".to_string(), true)
    );
}

#[test]
fn untouched_keyword_reports_no_change() {
    assert_eq!(clean_search_keyword("咖啡"), ("咖啡".to_string(), false));
    assert_eq!(
        clean_search_keyword("咖啡 机 评测"),
        ("咖啡 机 评测".to_string(), false)
    );
    assert_eq!(clean_search_keyword(""), ("".to_string(), false));
    assert_eq!(clean_search_keyword(" "), ("".to_string(), true));
}

// ---------- is_url_like_keyword ----------

#[test]
fn url_like_inputs_are_detected() {
    assert!(is_url_like_keyword(
        "https://www.xiaohongshu.com/explore/abc"
    ));
    assert!(is_url_like_keyword(
        "https://www.xiaohongshu.com/explore/abc?xsec_token=t"
    ));
    assert!(is_url_like_keyword("http://xhslink.com/x"));
    assert!(is_url_like_keyword("www.xiaohongshu.com"));
    assert!(is_url_like_keyword("看看 https://xhslink.com/x 这个"));
    assert!(is_url_like_keyword("www.xiaohongshu.com/explore/abc"));
    // 忽略大小写。
    assert!(is_url_like_keyword("HTTPS://WWW.XIAOHONGSHU.COM/EXPLORE/A"));
    assert!(is_url_like_keyword("WWW.Xiaohongshu.com"));
    assert!(is_url_like_keyword("分享 https://xhslink.com/a/xyz"));
    assert!(is_url_like_keyword("rednote.com/explore/abc"));
    assert!(is_url_like_keyword("https://x.com"));
}

#[test]
fn normal_keywords_with_com_or_http_are_not_detected() {
    // §70.2 严禁粗暴 contains(".com") / contains("http") 判定。
    assert!(!is_url_like_keyword("http 协议面试"));
    assert!(!is_url_like_keyword("C++.com 值得买吗"));
    assert!(!is_url_like_keyword("C++.com 评测"));
    assert!(!is_url_like_keyword("macbook.com 域名好记吗"));
    assert!(!is_url_like_keyword("google.com 域名"));
    assert!(!is_url_like_keyword("咖啡机"));
    assert!(!is_url_like_keyword("http"));
    assert!(!is_url_like_keyword("www 域名怎么注册"));
    assert!(!is_url_like_keyword("www. 开头的是什么"));
    assert!(!is_url_like_keyword(""));
}

// ---------- clean_and_validate_keywords ----------

#[test]
fn dedupes_after_cleaning_and_collects_one_warning() {
    let (kws, warnings) = clean_and_validate_keywords(&v(&["咖啡", "咖啡\u{200B}"])).unwrap();
    assert_eq!(kws, vec!["咖啡".to_string()]);
    assert_eq!(warnings.len(), 1, "warnings={warnings:?}");
    // 展示用原值先过 sanitize_single_line（零宽字符被剥离），故 warning 里不得残留 U+200B。
    assert_eq!(
        warnings[0],
        "已清理关键词中的不可见字符或异常空格：「咖啡」→「咖啡」"
    );
}

#[test]
fn clean_keywords_produce_no_warnings() {
    let (kws, warnings) = clean_and_validate_keywords(&v(&["咖啡", "面霜"])).unwrap();
    assert_eq!(kws, vec!["咖啡".to_string(), "面霜".to_string()]);
    assert!(warnings.is_empty(), "warnings={warnings:?}");
}

#[test]
fn keeps_first_occurrence_order_when_deduping() {
    let (kws, _) = clean_and_validate_keywords(&v(&["b", "a", "b", "a", "c"])).unwrap();
    assert_eq!(kws, vec!["b".to_string(), "a".to_string(), "c".to_string()]);
}

#[test]
fn every_changed_item_gets_one_warning_in_input_order() {
    // 首尾空格也属于「异常空格」，changed == true → 记一条 warning。
    let (kws, warnings) =
        clean_and_validate_keywords(&v(&[" 咖啡 ", "面霜", "敏感肌\u{3000}面霜"])).unwrap();
    assert_eq!(
        kws,
        vec![
            "咖啡".to_string(),
            "面霜".to_string(),
            "敏感肌 面霜".to_string()
        ]
    );
    assert_eq!(warnings.len(), 2, "warnings={warnings:?}");
    assert!(warnings[0].contains("「咖啡」"), "warnings={warnings:?}");
    assert!(
        warnings[1].contains("「敏感肌\u{3000}面霜」"),
        "warnings={warnings:?}"
    );
    assert!(
        warnings[1].contains("「敏感肌 面霜」"),
        "warnings={warnings:?}"
    );
    // 重复的改动项：去重只影响关键词列表，warning 仍按输入项各记一条。
    let (kws, warnings) =
        clean_and_validate_keywords(&v(&["咖啡\u{200B}", "咖啡\u{FEFF}"])).unwrap();
    assert_eq!(kws, vec!["咖啡".to_string()]);
    assert_eq!(warnings.len(), 2, "warnings={warnings:?}");
}

#[test]
fn all_zero_width_input_is_rejected() {
    let err = clean_and_validate_keywords(&v(&["\u{200B}\u{FEFF}"])).unwrap_err();
    assert!(
        err.contains("第 1 个关键词清洗不可见字符后为空"),
        "err={err}"
    );
    // 序号按原始输入下标计（被跳过的空项仍占位）。
    let err = clean_and_validate_keywords(&v(&["咖啡", "  ", "\u{200B}"])).unwrap_err();
    assert!(
        err.contains("第 3 个关键词清洗不可见字符后为空"),
        "err={err}"
    );
}

#[test]
fn length_limit_is_50_unicode_chars() {
    let ok = "汉".repeat(50);
    let (kws, _) = clean_and_validate_keywords(&v(&[&ok])).unwrap();
    assert_eq!(kws, vec![ok.clone()]);

    let too_long = "汉".repeat(51);
    let err = clean_and_validate_keywords(&v(&[&too_long])).unwrap_err();
    assert!(err.contains("关键词过长"), "err={err}");
    assert!(err.contains("50"), "err={err}");

    // 按 Unicode 字符数而非字节数：50 个汉字 = 150 字节仍合法。
    assert_eq!(ok.chars().count(), 50);
    assert_eq!(ok.len(), 150);
}

#[test]
fn more_than_five_distinct_keywords_is_rejected() {
    let ok = clean_and_validate_keywords(&v(&["a", "b", "c", "d", "e"])).unwrap();
    assert_eq!(ok.0.len(), 5);

    let err = clean_and_validate_keywords(&v(&["a", "b", "c", "d", "e", "f"])).unwrap_err();
    assert!(err.contains("单次搜索最多支持 5 个不同关键词"), "err={err}");
    // 去重后只剩 5 个则合法。
    let ok = clean_and_validate_keywords(&v(&["a", "b", "c", "d", "e", "a"])).unwrap();
    assert_eq!(ok.0.len(), 5);
}

#[test]
fn empty_or_all_blank_input_is_rejected() {
    let err = clean_and_validate_keywords(&[]).unwrap_err();
    assert!(err.contains("关键词不能为空"), "err={err}");
    let err = clean_and_validate_keywords(&v(&["  "])).unwrap_err();
    assert!(err.contains("关键词不能为空"), "err={err}");
    let err = clean_and_validate_keywords(&v(&["", "   ", "\t"])).unwrap_err();
    assert!(err.contains("关键词不能为空"), "err={err}");
}

#[test]
fn url_mistake_is_rejected_with_fetch_hint() {
    for raw in [
        "https://www.xiaohongshu.com/explore/abc",
        "https://www.xiaohongshu.com/explore/abc?xsec_token=t",
        "http://xhslink.com/x",
        "www.xiaohongshu.com",
        "看看 https://xhslink.com/x 这个",
    ] {
        let err = clean_and_validate_keywords(&v(&[raw])).unwrap_err();
        assert!(
            err.contains("检测到输入是链接而非搜索关键词"),
            "raw={raw} err={err}"
        );
        assert!(
            err.contains("xhs-cli fetch --note <链接>"),
            "raw={raw} err={err}"
        );
    }
}

#[test]
fn url_like_check_uses_cleaned_text() {
    // 零宽字符夹在协议里也必须被识别为链接。
    let err = clean_and_validate_keywords(&v(&["https://\u{200B}xhslink.com/x"])).unwrap_err();
    assert!(err.contains("检测到输入是链接而非搜索关键词"), "err={err}");
}

#[test]
fn normal_keywords_with_domains_pass_validation() {
    let (kws, warnings) = clean_and_validate_keywords(&v(&[
        "http 协议面试",
        "C++.com 值得买吗",
        "C++.com 评测",
        "macbook.com 域名好记吗",
        "google.com 域名",
    ]))
    .unwrap();
    assert_eq!(kws.len(), 5);
    assert!(warnings.is_empty(), "warnings={warnings:?}");
}

#[test]
fn warning_raw_is_sanitized_and_truncated() {
    // raw 含 ANSI 转义：warning 里绝不能残留 ESC。
    let (_, warnings) = clean_and_validate_keywords(&v(&["\u{1b}[31m咖啡\u{200B}"])).unwrap();
    assert_eq!(warnings.len(), 1, "warnings={warnings:?}");
    assert!(!warnings[0].contains('\u{1b}'), "warnings={warnings:?}");

    // raw 展示段最多 60 字符（异常空格被 sanitize 保留、随后被截断）。
    let raw = format!("咖啡{}\u{00A0}机", "\u{00A0}".repeat(80));
    let (_, warnings) = clean_and_validate_keywords(&v(&[&raw])).unwrap();
    assert_eq!(warnings.len(), 1, "warnings={warnings:?}");
    let raw_segment = warnings[0]
        .split("」→「")
        .next()
        .unwrap()
        .trim_start_matches("已清理关键词中的不可见字符或异常空格：「");
    assert!(
        raw_segment.chars().count() <= 60,
        "raw_segment 字符数 = {}",
        raw_segment.chars().count()
    );
}

#[test]
fn blank_items_are_skipped_but_real_ones_kept() {
    let (kws, _) = clean_and_validate_keywords(&v(&["  ", "咖啡", "", "面霜"])).unwrap();
    assert_eq!(kws, vec!["咖啡".to_string(), "面霜".to_string()]);
}

// ---------- Task 4: 搜索筛选解析（Spec §5.2 / §28.2 / §73.2） ----------

/// 仅用于构造 `ParsedArgs` 的最小 spec（与 §20.1 `SEARCH_SPEC` 的 flag 集合一致）。
const FILTER_SPEC: CommandSpec = CommandSpec {
    bool_flags: &["json", "compact", "quality", "unique-authors"],
    value_flags: &[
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
    ],
    multi_value_flags: &["keyword", "exclude"],
    max_positionals: 2,
};

fn p(args: &[&str]) -> ParsedArgs {
    parse_args(&v(args), &FILTER_SPEC).expect("parse_args 应成功")
}

fn time_filter(tag: &str) -> Value {
    json!({"type": "filter_note_time", "tags": [tag]})
}

fn range_filter(tag: &str) -> Value {
    json!({"type": "filter_note_range", "tags": [tag]})
}

fn distance_filter(tag: &str) -> Value {
    json!({"type": "filter_pos_distance", "tags": [tag]})
}

#[test]
fn all_defaults_produce_general_sort_and_empty_filters() {
    let opts = parse_search_filters(&p(&["咖啡"])).unwrap();
    assert_eq!(opts.sort, "general");
    assert_eq!(opts.note_type, 0);
    assert!(opts.filters.is_empty(), "filters={:?}", opts.filters);
    assert!(opts.geo.is_none(), "geo={:?}", opts.geo);
}

#[test]
fn sort_accepts_english_chinese_and_numeric_aliases() {
    for (raw, want) in [
        ("general", "general"),
        ("综合", "general"),
        ("0", "general"),
        ("latest", "time_descending"),
        ("最新", "time_descending"),
        ("1", "time_descending"),
        ("liked", "popularity_descending"),
        ("popular", "popularity_descending"),
        ("最多点赞", "popularity_descending"),
        ("2", "popularity_descending"),
        ("comments", "comment_descending"),
        ("最多评论", "comment_descending"),
        ("3", "comment_descending"),
        ("collected", "collect_descending"),
        ("最多收藏", "collect_descending"),
        ("4", "collect_descending"),
    ] {
        let opts = parse_search_filters(&p(&["咖啡", "--sort", raw])).unwrap();
        assert_eq!(opts.sort, want, "raw={raw}");
        assert!(opts.filters.is_empty(), "sort 不应产生 filters: raw={raw}");
    }
}

#[test]
fn note_type_maps_video_to_1_and_image_to_2() {
    for (raw, want) in [
        ("all", 0),
        ("不限", 0),
        ("0", 0),
        ("video", 1),
        ("视频", 1),
        ("1", 1),
        ("image", 2),
        ("图文", 2),
        ("2", 2),
    ] {
        let opts = parse_search_filters(&p(&["咖啡", "--type", raw])).unwrap();
        assert_eq!(opts.note_type, want, "raw={raw}");
    }
}

#[test]
fn time_scope_and_location_emit_chinese_tag_filters() {
    for (raw, tag) in [
        ("day", "一天内"),
        ("一天内", "一天内"),
        ("1", "一天内"),
        ("week", "一周内"),
        ("一周内", "一周内"),
        ("2", "一周内"),
        ("halfyear", "半年内"),
        ("month", "半年内"),
        ("半年内", "半年内"),
        ("3", "半年内"),
    ] {
        let opts = parse_search_filters(&p(&["咖啡", "--time", raw])).unwrap();
        assert_eq!(opts.filters, vec![time_filter(tag)], "raw={raw}");
    }

    for (raw, tag) in [
        ("unseen", "未看过"),
        ("未看过", "未看过"),
        ("1", "未看过"),
        ("seen", "已看过"),
        ("已看过", "已看过"),
        ("2", "已看过"),
        ("followed", "已关注"),
        ("已关注", "已关注"),
        ("3", "已关注"),
    ] {
        let opts = parse_search_filters(&p(&["咖啡", "--scope", raw])).unwrap();
        assert_eq!(opts.filters, vec![range_filter(tag)], "raw={raw}");
    }

    for (raw, tag) in [("city", "同城"), ("同城", "同城"), ("1", "同城")] {
        let opts = parse_search_filters(&p(&[
            "咖啡",
            "--location",
            raw,
            "--lat",
            "31.23",
            "--lng",
            "121.47",
        ]))
        .unwrap();
        assert_eq!(opts.filters, vec![distance_filter(tag)], "raw={raw}");
    }
    for (raw, tag) in [("nearby", "附近"), ("附近", "附近"), ("2", "附近")] {
        let opts = parse_search_filters(&p(&[
            "咖啡",
            "--location",
            raw,
            "--lat",
            "31.23",
            "--lng",
            "121.47",
        ]))
        .unwrap();
        assert_eq!(opts.filters, vec![distance_filter(tag)], "raw={raw}");
    }
}

#[test]
fn all_default_filter_values_emit_no_filters() {
    for raw in ["all", "不限", "0"] {
        let opts = parse_search_filters(&p(&["咖啡", "--time", raw, "--scope", raw])).unwrap();
        assert!(
            opts.filters.is_empty(),
            "raw={raw} filters={:?}",
            opts.filters
        );
        // `--location` 默认值单独传不带经纬度：合法且不产生 filters（§73.2 只在传了经纬度时才要求 city/nearby）。
        let opts2 = parse_search_filters(&p(&["咖啡", "--location", raw])).unwrap();
        assert!(
            opts2.filters.is_empty(),
            "raw={raw} filters={:?}",
            opts2.filters
        );
        assert!(opts2.geo.is_none(), "raw={raw} geo={:?}", opts2.geo);
    }
}

#[test]
fn filter_order_is_fixed_time_then_scope_then_location() {
    let opts = parse_search_filters(&p(&[
        "咖啡",
        "--location",
        "nearby",
        "--scope",
        "seen",
        "--time",
        "week",
        "--lat",
        "31.23",
        "--lng",
        "121.47",
    ]))
    .unwrap();
    assert_eq!(
        opts.filters,
        vec![
            time_filter("一周内"),
            range_filter("已看过"),
            distance_filter("附近")
        ]
    );
}

#[test]
fn illegal_filter_values_are_rejected_never_silently_defaulted() {
    for args in [
        vec!["咖啡", "--sort", "foo"],
        vec!["咖啡", "--sort="],
        vec!["咖啡", "--type", "9"],
        vec!["咖啡", "--type="],
        vec!["咖啡", "--time", "bar"],
        vec!["咖啡", "--time="],
        vec!["咖啡", "--scope", "x"],
        vec!["咖啡", "--scope="],
        vec!["咖啡", "--location", "y"],
        vec!["咖啡", "--location="],
    ] {
        let err = parse_search_filters(&p(&args))
            .err()
            .unwrap_or_else(|| panic!("argv={args:?} 应返回 Err"));
        assert!(!err.is_empty(), "argv={args:?} 错误文案不能为空");
    }
}

#[test]
fn geo_requires_pair_and_location_city_or_nearby() {
    // 完全不传经纬度 → Ok(None)。
    assert_eq!(parse_search_geo(&p(&["咖啡"])).unwrap(), None);

    // 只传一个 → Err。
    let err = parse_search_geo(&p(&["咖啡", "--lat", "31.23"])).unwrap_err();
    assert!(err.contains("--lat 与 --lng 必须同时成对提供"), "err={err}");
    let err = parse_search_geo(&p(&["咖啡", "--lng", "121.47"])).unwrap_err();
    assert!(err.contains("--lat 与 --lng 必须同时成对提供"), "err={err}");

    // 成对但不配 --location city/nearby → Err。
    let err = parse_search_geo(&p(&["咖啡", "--lat", "31.2", "--lng", "121.4"])).unwrap_err();
    assert!(
        err.contains("--lat/--lng 经纬度定位参数需配合 --location city（同城）或 --location nearby（附近）一起使用"),
        "err={err}"
    );
    for raw in ["all", "不限", "0"] {
        let err = parse_search_geo(&p(&[
            "咖啡",
            "--location",
            raw,
            "--lat",
            "31.2",
            "--lng",
            "121.4",
        ]))
        .unwrap_err();
        assert!(err.contains("--location city"), "raw={raw} err={err}");
    }
}

#[test]
fn geo_rejects_non_finite_and_out_of_range_coordinates() {
    let cases: Vec<Vec<&str>> = vec![
        vec![
            "咖啡",
            "--location",
            "city",
            "--lat",
            "NaN",
            "--lng",
            "121.4",
        ],
        vec![
            "咖啡",
            "--location",
            "city",
            "--lat",
            "inf",
            "--lng",
            "121.4",
        ],
        vec![
            "咖啡",
            "--location",
            "city",
            "--lat",
            "abc",
            "--lng",
            "121.4",
        ],
        vec![
            "咖啡",
            "--location",
            "city",
            "--lat",
            "91",
            "--lng",
            "121.4",
        ],
        vec![
            "咖啡",
            "--location",
            "city",
            "--lat",
            "-91",
            "--lng",
            "121.4",
        ],
        vec![
            "咖啡",
            "--location",
            "city",
            "--lat",
            "31.2",
            "--lng",
            "181",
        ],
        vec![
            "咖啡",
            "--location",
            "city",
            "--lat",
            "31.2",
            "--lng",
            "-181",
        ],
    ];
    for args in cases {
        let err = parse_search_geo(&p(&args))
            .err()
            .unwrap_or_else(|| panic!("argv={args:?} 应返回 Err"));
        assert!(!err.is_empty(), "argv={args:?}");
    }
}

#[test]
fn location_city_or_nearby_without_coordinates_is_rejected_before_network() {
    for raw in ["city", "同城", "1", "nearby", "附近", "2"] {
        let err = parse_search_filters(&p(&["咖啡", "--location", raw]))
            .err()
            .unwrap_or_else(|| panic!("--location {raw} 缺经纬度应返回 Err"));
        assert!(
            err.contains("--location city/nearby（同城/附近筛选）需要地理位置经纬度上下文（geo）"),
            "raw={raw} err={err}"
        );
        assert!(
            err.contains("--lat <纬度> --lng <经度>"),
            "raw={raw} err={err}"
        );
    }
}

#[test]
fn geo_is_compact_json_with_latitude_and_longitude() {
    let opts = parse_search_filters(&p(&[
        "咖啡",
        "--location",
        "city",
        "--lat",
        "31.23",
        "--lng",
        "121.47",
    ]))
    .unwrap();
    let geo = opts.geo.expect("geo 应为 Some");
    let parsed: Value = serde_json::from_str(&geo).expect("geo 应为合法 JSON");
    assert_eq!(parsed, json!({"latitude": 31.23, "longitude": 121.47}));
    assert!(!geo.contains(' '), "geo 应为紧凑 JSON: {geo}");
}

#[test]
fn search_body_default_is_byte_identical_to_legacy_four_arg_version() {
    // 旧 4 参数实现（Task 4 之前的 src/api/search.rs:72-85）逐字节对照。
    fn legacy_search_body(keyword: &str, page: u32, search_id: &str, session_id: &str) -> String {
        format!(
            "{{\"keyword\":{k},\"page\":{page},\"page_size\":20,\"search_id\":{s},\"sort\":\"general\",\"note_type\":0,\"ext_flags\":[],\"geo\":\"\",\"image_formats\":[\"jpg\",\"webp\",\"avif\"],\"session_id\":{ses}}}",
            k = json!(keyword),
            page = page,
            s = json!(search_id),
            ses = json!(session_id),
        )
    }

    let got = search_body("咖啡", 1, "sid", "ses", &SearchFilterOpts::default());
    let want = legacy_search_body("咖啡", 1, "sid", "ses");
    assert_eq!(got, want);

    let v: Value = serde_json::from_str(&got).unwrap();
    let keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        vec![
            "keyword",
            "page",
            "page_size",
            "search_id",
            "sort",
            "note_type",
            "ext_flags",
            "geo",
            "image_formats",
            "session_id"
        ]
    );
    assert_eq!(v["geo"], json!(""));
    assert!(v.get("filters").is_none(), "默认 body 不得含 filters 键");
}

#[test]
fn search_body_writes_filters_after_note_type_and_geo_when_present() {
    let opts = parse_search_filters(&p(&["咖啡", "--time", "week"])).unwrap();
    let body = search_body("咖啡", 1, "sid", "ses", &opts);
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["filters"], json!([time_filter("一周内")]));
    let keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
    let note_type_pos = keys.iter().position(|k| *k == "note_type").unwrap();
    let filters_pos = keys.iter().position(|k| *k == "filters").unwrap();
    assert!(filters_pos > note_type_pos, "keys={keys:?}");
    assert_eq!(v["geo"], json!(""));

    let geo_opts = parse_search_filters(&p(&[
        "咖啡",
        "--location",
        "nearby",
        "--lat",
        "31.23",
        "--lng",
        "121.47",
    ]))
    .unwrap();
    let geo_body = search_body("咖啡", 2, "sid", "ses", &geo_opts);
    let gv: Value = serde_json::from_str(&geo_body).unwrap();
    let geo_str = gv["geo"].as_str().expect("geo 应为字符串");
    let parsed: Value = serde_json::from_str(geo_str).unwrap();
    assert_eq!(parsed, json!({"latitude": 31.23, "longitude": 121.47}));
    assert_eq!(gv["page"], json!(2));
    assert_eq!(gv["filters"], json!([distance_filter("附近")]));
}

#[test]
fn search_filter_opts_default_is_hand_written_not_derived() {
    let d = SearchFilterOpts::default();
    assert_eq!(d.sort, "general", "派生 Default 会给空串，必须手写");
    assert_eq!(d.note_type, 0);
    assert!(d.filters.is_empty());
    assert!(d.geo.is_none());
    let manual = SearchFilterOpts {
        note_type: 1,
        ..Default::default()
    };
    assert_eq!(manual.sort, "general");
    assert_eq!(manual.note_type, 1);
}

#[test]
fn parse_search_sort_accepts_canonical_values_idempotently() {
    use xhs_cli::search_extra::parse_search_sort;
    assert_eq!(parse_search_sort("time_descending").unwrap(), "time_descending");
    assert_eq!(parse_search_sort("popularity_descending").unwrap(), "popularity_descending");
    assert_eq!(parse_search_sort("comment_descending").unwrap(), "comment_descending");
    assert_eq!(parse_search_sort("collect_descending").unwrap(), "collect_descending");
    assert_eq!(parse_search_sort("latest").unwrap(), "time_descending");
    assert!(parse_search_sort("bogus_sort").is_err());
}

#[test]
fn validate_geo_json_str_checks_lat_lng_ranges() {
    assert!(xhs_cli::search_extra::validate_geo_json_str(r#"{"latitude":31.23,"longitude":121.47}"#).is_ok());
    assert!(xhs_cli::search_extra::validate_geo_json_str(r#"{"latitude":91.0,"longitude":121.47}"#).is_err());
    assert!(xhs_cli::search_extra::validate_geo_json_str(r#"{"latitude":31.0,"longitude":-181.0}"#).is_err());
    assert!(xhs_cli::search_extra::validate_geo_json_str("not json").is_err());
}
