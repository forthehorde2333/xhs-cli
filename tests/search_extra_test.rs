//! `src/search_extra.rs` 前半：搜索关键词清洗与 URL 误输识别纯函数单测（Spec §70.2 / §70.3 / §70.5）。
//! 纯函数、0 IO、0 网络、0 随机。

use xhs_cli::search_extra::{
    clean_and_validate_keywords, clean_search_keyword, is_url_like_keyword,
};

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
