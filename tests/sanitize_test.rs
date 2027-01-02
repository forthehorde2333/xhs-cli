//! `sanitize_single_line` 纯函数单测（§47 终端转义 / OSC 52 剪贴板 / Bidi 注入防护）。

use xhs_cli::sanitize::sanitize_single_line;

#[test]
fn strips_ansi_csi_sequences() {
    assert_eq!(sanitize_single_line("\u{1b}[31m红色\u{1b}[0m"), "红色");
    assert_eq!(sanitize_single_line("a\u{1b}[2Jb"), "ab");
    assert!(!sanitize_single_line("\u{1b}[31m红").contains('\u{1b}'));
}

#[test]
fn strips_osc_including_unterminated_tail() {
    assert_eq!(
        sanitize_single_line("\u{1b}]52;c;SGFja2Vk\u{7}正常"),
        "正常"
    );
    assert_eq!(
        sanitize_single_line("\u{1b}]52;c;SGFja2Vk\u{1b}\\正常"),
        "正常"
    );
    assert_eq!(
        sanitize_single_line("前缀正常文本\u{1b}]8;;https://evil.example"),
        "前缀正常文本"
    );
    assert!(!sanitize_single_line("\u{1b}]52;c;SGFja2Vk\u{7}").contains("SGFja2Vk"));
}

#[test]
fn strips_c1_control_region() {
    assert_eq!(sanitize_single_line("a\u{85}b"), "ab");
    assert_eq!(sanitize_single_line("a\u{9d}52;c;SGFja2Vk\u{7}b"), "ab");
    assert_eq!(sanitize_single_line("\u{9b}2J清屏"), "清屏");
}

#[test]
fn strips_bidi_and_zero_width_characters() {
    assert_eq!(sanitize_single_line("a\u{202e}b"), "ab");
    assert_eq!(sanitize_single_line("a\u{202a}b\u{202c}"), "ab");
    assert_eq!(sanitize_single_line("a\u{2066}b\u{2069}"), "ab");
    assert_eq!(sanitize_single_line("a\u{200e}b\u{200f}"), "ab");
    assert_eq!(sanitize_single_line("a\u{200b}b"), "ab");
}

#[test]
fn strips_word_joiner_bom_and_soft_hyphen() {
    // 与 src/sanitize.rs:78 is_deleted_format_char 的唯一实现对齐：
    // U+2060 WORD JOINER、U+FEFF BOM、U+00AD SOFT HYPHEN 一律直接删除（不替换为空格）。
    assert_eq!(sanitize_single_line("a\u{2060}b"), "ab");
    assert_eq!(sanitize_single_line("a\u{feff}b"), "ab");
    assert_eq!(sanitize_single_line("a\u{00ad}b"), "ab");
    assert_eq!(sanitize_single_line("\u{feff}标题"), "标题");
}

#[test]
fn control_chars_become_single_space() {
    assert_eq!(sanitize_single_line("a\nb"), "a b");
    assert_eq!(sanitize_single_line("a\rb"), "a b");
    assert_eq!(sanitize_single_line("a\tb"), "a b");
    assert_eq!(
        sanitize_single_line("好文\n[99] 假序号"),
        "好文 [99] 假序号"
    );
}

#[test]
fn plain_text_is_returned_unchanged() {
    assert_eq!(sanitize_single_line("咖啡入门 ABC 123"), "咖啡入门 ABC 123");
    assert_eq!(sanitize_single_line(""), "");
    assert_eq!(sanitize_single_line("T"), "T");
}

#[test]
fn replaces_u2028_and_u2029_with_single_space() {
    let sep1 = '\u{2028}';
    let sep2 = '\u{2029}';
    let input = format!("标题一{sep1}标题二{sep2}尾");
    assert_eq!(xhs_cli::sanitize::sanitize_single_line(&input), "标题一 标题二 尾");
}
