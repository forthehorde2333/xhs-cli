use chrono::{Local, TimeZone};
use xhs_cli::api::{Comment, Note, SearchRow, SubComment};
use xhs_cli::output::{
    emit_stdout, note_to_markdown, now_stamp, parse_picks, row_line, safe_name, url_of,
};

fn sample_row() -> SearchRow {
    SearchRow {
        id: "abc123".to_string(),
        share: "tk".to_string(),
        title: "T".to_string(),
        user: "u".to_string(),
        r#type: "normal".to_string(),
        liked: 735,
        collected: 558,
        comments: 64,
        images: 5,
        ..Default::default()
    }
}

#[test]
fn row_line_matches_js_pad_start() {
    let row = sample_row();
    assert_eq!(
        row_line(1, &row),
        "[1] 收藏  558 · 赞  735 · 评  64 · 图  5 | T"
    );
}

#[test]
fn row_line_uses_placeholder_for_empty_title() {
    let mut row = sample_row();
    row.title = String::new();
    assert!(row_line(2, &row).ends_with("| (无标题)"));
}

#[test]
fn search_csv_and_jsonl_keep_original_values_and_escape_only_csv() {
    let mut r1 = sample_row();
    r1.title = "=1+1".to_string();
    r1.user = "作者,甲".to_string();
    r1.user_id = "u1".to_string();
    r1.shared = 8;
    r1.publish_time_text = "2023-11-14".to_string();
    let r2 = SearchRow {
        id: "002".to_string(),
        share: "tk2".to_string(),
        title: "普通标题".to_string(),
        user: "乙".to_string(),
        r#type: "video".to_string(),
        liked: 1,
        collected: 2,
        comments: 3,
        images: 4,
        ..Default::default()
    };
    let rows = vec![r1, r2];
    let csv = xhs_cli::output::search_rows_to_csv(&rows);
    assert!(csv.starts_with('\u{FEFF}'));
    let lines: Vec<&str> = csv.trim_start_matches('\u{FEFF}').lines().collect();
    assert_eq!(
        lines[0],
        "rank,title,author,id,user_id,type,liked,collected,shared,comments,publish_time_text,url"
    );
    assert!(lines[1].contains("'=1+1"));
    assert!(lines[1].contains("\"作者,甲\""));
    assert_eq!(rows[0].title, "=1+1", "内存原值绝不被加单引号");

    let jsonl = xhs_cli::output::search_rows_to_jsonl(&rows).unwrap();
    let parsed: Vec<serde_json::Value> = jsonl
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0]["title"], "=1+1");
    assert_eq!(parsed[1]["id"], "002");
}

fn sample_note() -> Note {
    Note {
        title: "T".to_string(),
        desc: "D".to_string(),
        user: "u".to_string(),
        ip: "天津".to_string(),
        r#type: "normal".to_string(),
        liked: 9,
        collected: 1,
        comments: 2,
        images: Vec::new(),
        tags: Vec::new(),
        image_hd_urls: Vec::new(),
    }
}

fn sample_comments() -> Vec<Comment> {
    vec![Comment {
        content: "高".to_string(),
        likes: 41,
        ip: "北京".to_string(),
        user: "a".to_string(),
        sub: vec![SubComment {
            content: "楼".to_string(),
            likes: 2,
            user: "b".to_string(),
            ..Default::default()
        }],
        ..Default::default()
    }]
}

#[test]
fn note_to_markdown_selftest_assertions() {
    let md = note_to_markdown(
        &sample_note(),
        &sample_comments(),
        1,
        &[("x.webp".to_string(), 190000)],
    );
    assert!(md.contains("## 1. T"), "{md}");
    assert!(md.contains("↳ b：楼"), "{md}");
    assert!(md.contains("x.webp"), "{md}");
    assert!(!md.contains("undefined"), "{md}");
}

#[test]
fn note_to_markdown_exact_layout() {
    let md = note_to_markdown(
        &sample_note(),
        &sample_comments(),
        1,
        &[("x.webp".to_string(), 190000)],
    );
    let expected = [
        "## 1. T",
        "",
        "- 作者：u · 天津 · 收藏 1 · 赞 9 · 评论 2",
        "",
        "D",
        "",
        "### 评论（1 条，按点赞排序，含楼中楼）",
        "",
        "- **41** | a（北京）：高",
        "  - ↳ b：楼",
        "",
        "图片（已下载，含信息的多为大图）：",
        "- `x.webp` （186 KB）",
        "",
    ]
    .join("\n");
    assert_eq!(md, expected);
}

#[test]
fn note_to_markdown_handles_empty_parts() {
    let note = Note {
        title: String::new(),
        desc: String::new(),
        user: String::new(),
        ip: String::new(),
        r#type: String::new(),
        liked: 0,
        collected: 0,
        comments: 0,
        images: Vec::new(),
        tags: Vec::new(),
        image_hd_urls: Vec::new(),
    };
    let md = note_to_markdown(&note, &[], 2, &[]);
    assert_eq!(md, "## 2. (无标题)\n\n- 作者：? ·  · 收藏 0 · 赞 0 · 评论 0\n");
    assert!(!md.contains("undefined"));
    assert!(!md.contains("评论（"));
}

#[test]
fn note_to_markdown_output_unchanged_with_new_comment_fields() {
    let comments = vec![Comment {
        content: "高".to_string(),
        likes: 41,
        ip: "北京".to_string(),
        user: "a".to_string(),
        sub: vec![SubComment {
            content: "楼".to_string(),
            likes: 2,
            user: "b".to_string(),
            id: "s1".to_string(),
            user_id: "ub".to_string(),
            reply_to_id: "c0".to_string(),
            reply_to_user: "被回复者".to_string(),
            images: Vec::new(),
        }],
        id: "c1".to_string(),
        user_id: "ua".to_string(),
        create_time_ms: 1_718_000_000_000,
        is_top: true,
        images: Vec::new(),
    }];
    let md = note_to_markdown(
        &sample_note(),
        &comments,
        1,
        &[("x.webp".to_string(), 190000)],
    );
    let expected = [
        "## 1. T",
        "",
        "- 作者：u · 天津 · 收藏 1 · 赞 9 · 评论 2",
        "",
        "D",
        "",
        "### 评论（1 条，按点赞排序，含楼中楼）",
        "",
        "- **41** | a（北京）：高",
        "  - ↳ b：楼",
        "",
        "图片（已下载，含信息的多为大图）：",
        "- `x.webp` （186 KB）",
        "",
    ]
    .join("\n");
    assert_eq!(md, expected, "新字段不得影响 note_to_markdown 输出");
}

#[test]
fn safe_name_replaces_illegal_chars_and_truncates() {
    assert_eq!(safe_name("a/b:c"), "a_b_c");
    assert_eq!(safe_name("a\\b:c*d?e\"f<g>h|i"), "a_b_c_d_e_f_g_h_i");
    let long = "a".repeat(50);
    assert_eq!(safe_name(&long), "a".repeat(40));
    let cjk = "中".repeat(45);
    assert_eq!(safe_name(&cjk).chars().count(), 40);
    // 截断按 UTF-16 code unit 对齐 JS slice(0, 40)：38 个 ASCII + emoji（2 units）正好 40。
    let emoji = format!("{}😀{}", "a".repeat(38), "b".repeat(5));
    let out = safe_name(&emoji);
    assert_eq!(out.encode_utf16().count(), 40);
    assert_eq!(out, format!("{}😀", "a".repeat(38)));
    // 39 个 ASCII + emoji 会超过 40 units，emoji 被整体丢弃。
    let emoji2 = format!("{}😀{}", "a".repeat(39), "b".repeat(5));
    let out2 = safe_name(&emoji2);
    assert_eq!(out2.encode_utf16().count(), 39);
    assert_eq!(out2, "a".repeat(39));
}

#[test]
fn url_of_builds_explore_url() {
    assert_eq!(
        url_of("abc123", "tk"),
        "https://www.xiaohongshu.com/explore/abc123?xsec_token=tk"
    );
}

#[test]
fn now_stamp_formats_fixed_local_time() {
    let t = Local.with_ymd_and_hms(2026, 1, 2, 3, 4, 5).unwrap();
    assert_eq!(now_stamp(t), "20260102-030405");
}

#[test]
fn parse_picks_filters_and_preserves_order() {
    assert!(parse_picks("", 5).is_empty());
    assert!(parse_picks("0,9", 5).is_empty());
    assert_eq!(parse_picks("1,3,9", 5), vec![1, 3]);
    assert_eq!(parse_picks(" 2 , 1 ", 5), vec![2, 1]);
    assert_eq!(parse_picks("1,1", 5), vec![1, 1]);
    assert_eq!(parse_picks("5", 5), vec![5]);
    assert_eq!(parse_picks("abc,2", 5), vec![2]);
}

#[test]
fn emit_stdout_is_callable_and_does_not_panic() {
    // 该函数只做 println! 包装，此处仅验证存在性与签名（参数 &str、返回 ()）。
    emit_stdout("emit_stdout 自检行");
    let f: fn(&str) = emit_stdout;
    f("emit_stdout 第二行");
}

#[test]
fn url_of_percent_encodes_share_token() {
    let u = xhs_cli::output::url_of("68abc", "tok&xsec_source=evil#frag=1");
    let parsed = xhs_cli::api::parse_note_url(&u);
    assert_eq!(parsed.xsec_token, "tok&xsec_source=evil#frag=1");
    assert_eq!(parsed.note_id, "68abc");
    assert_eq!(parsed.xsec_source, "pc_search", "不得被 share 中注入的 xsec_source 覆盖");
    assert_eq!(xhs_cli::output::url_of("abc", "tok123"), "https://www.xiaohongshu.com/explore/abc?xsec_token=tok123");
}
