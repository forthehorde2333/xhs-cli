//! `csv_escape_cell` 纯函数单测（§13.2 CSV 导出防公式注入 CWE-1236 + RFC 4180 引号）。

use xhs_cli::csv_safe::csv_escape_cell;

#[test]
fn formula_prefix_gets_leading_single_quote() {
    assert_eq!(csv_escape_cell("=1+1", false), "'=1+1");
    assert_eq!(csv_escape_cell("+cmd", false), "'+cmd");
    assert_eq!(csv_escape_cell("-2", false), "'-2");
    assert_eq!(csv_escape_cell("@SUM(A1)", false), "'@SUM(A1)");
    assert_eq!(csv_escape_cell("+1s 学会", false), "'+1s 学会");
    assert_eq!(csv_escape_cell("-2+3", false), "'-2+3");
    assert_eq!(csv_escape_cell("@作者", false), "'@作者");
}

#[test]
fn leading_space_bom_tab_cr_lf_still_get_single_quote() {
    assert_eq!(csv_escape_cell("  =1", false), "'  =1");
    assert_eq!(csv_escape_cell("\u{FEFF}=1", false), "'\u{FEFF}=1");
    assert_eq!(csv_escape_cell("\t=SUM(A1)", false), "'\t=SUM(A1)");
    // CR/LF 开头：先插单引号，再因含换行被 RFC 4180 双引号包裹（单引号仍在最前）。
    assert_eq!(csv_escape_cell("\r=SUM(A1)", false), "\"'\r=SUM(A1)\"");
    assert_eq!(csv_escape_cell("\n=SUM(A1)", false), "\"'\n=SUM(A1)\"");
    assert_eq!(csv_escape_cell("\t纯文本", false), "'\t纯文本");
    assert_eq!(csv_escape_cell("\n纯文本", false), "\"'\n纯文本\"");
}

#[test]
fn hyperlink_payload_single_quote_precedes_double_quotes() {
    let out = csv_escape_cell("  =HYPERLINK(\"http://x\",\"y\")", false);
    assert_eq!(out, "\"'  =HYPERLINK(\"\"http://x\"\",\"\"y\"\")\"");
    assert!(out.starts_with("\"'"), "out={out}");
}

#[test]
fn rfc4180_quoting_for_comma_quote_and_newline() {
    assert_eq!(csv_escape_cell("a,b", false), "\"a,b\"");
    assert_eq!(csv_escape_cell("a\"b", false), "\"a\"\"b\"");
    assert_eq!(csv_escape_cell("a\nb", false), "\"a\nb\"");
    assert_eq!(csv_escape_cell("a\rb", false), "\"a\rb\"");
}

#[test]
fn plain_text_gets_no_extra_quotes() {
    assert_eq!(csv_escape_cell("咖啡入门", false), "咖啡入门");
    assert_eq!(csv_escape_cell("", false), "");
    assert_eq!(csv_escape_cell("abc 123", false), "abc 123");
}

#[test]
fn numeric_cells_are_returned_verbatim() {
    assert_eq!(csv_escape_cell("123", true), "123");
    assert_eq!(csv_escape_cell("12345", true), "12345");
    assert_eq!(csv_escape_cell("0", true), "0");
    assert_eq!(csv_escape_cell("-5", true), "-5");
}

#[test]
fn numeric_flag_with_unparsable_value_falls_back_to_string_flow() {
    assert_eq!(csv_escape_cell("=1+1", true), "'=1+1");
    assert_eq!(csv_escape_cell("a,b", true), "\"a,b\"");
}

/// 固定种子 XorShift64，用于可复现的属性测试输入生成。
struct XorShift64(u64);

impl XorShift64 {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }
}

#[test]
fn url_of_share_special_chars_roundtrip_parse_note_url_300_cases() {
    let mut rng = XorShift64(0x9E37_79B9_7F4A_7C15);
    let special = ['&', '=', '#', '%', '?', ' '];
    let pool = [
        '&', '=', '#', '%', '?', ' ', 'a', 'Z', '0', '9', 'x', 'Q', '7', '中', '文', '词',
    ];
    let note_id = "68abc123def456";

    for case in 0..300 {
        // 保证每组都包含全部 6 个目标特殊字符，再混入随机字符并打乱顺序。
        let len = 6 + rng.below(35);
        let mut chars: Vec<char> = special.to_vec();
        for _ in 6..len {
            chars.push(pool[rng.below(pool.len())]);
        }
        for i in (1..chars.len()).rev() {
            let j = rng.below(i + 1);
            chars.swap(i, j);
        }
        let share: String = chars.into_iter().collect();

        let u = xhs_cli::output::url_of(note_id, &share);
        let parsed = xhs_cli::api::feed::parse_note_url(&u);
        assert_eq!(
            parsed.xsec_token, share,
            "case {case}: xsec_token 未精确还原，url={u}"
        );
        assert_eq!(
            parsed.note_id, note_id,
            "case {case}: note_id 发生变化，url={u}"
        );
        assert_eq!(parsed.xsec_source, "pc_search", "case {case}: 默认来源异常");
    }
}
