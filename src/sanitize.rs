//! 终端安全文本清洗（Spec §47）：剥离 ANSI/CSI/OSC 序列（含未闭合 OSC 残余）、
//! Unicode C1 控制区、Bidi 覆盖/隔离符与零宽控制符，把剩余控制字符（含换行/制表符）
//! 压平为半角空格。纯函数、0 IO、0 新依赖。

/// 把任意（含服务端可控）字符串净化为可安全写入终端的**单行**文本。
///
/// 1. 剥离 ESC `[` 的 CSI 序列、ESC `]` 的 OSC 序列（未闭合则连同残余整体丢弃）、
///    C1 OSC（U+009D）与 C1 CSI（U+009B）序列，并移除其余 C1 控制区（U+0080..=U+009F）字符；
/// 2. 移除全部 Bidi 覆盖/隔离符与零宽/格式控制符（见 [`is_deleted_format_char`]：
///    U+200B、U+2060、U+FEFF、U+00AD、U+200E/U+200F、U+202A..=U+202E、U+2066..=U+2069）；
/// 3. 剩余所有控制字符（含 `\n`/`\r`/`\t`/`\x07`）替换为一个半角空格；
/// 4. 普通中文、ASCII、emoji 与中文标点原样保留；不做截断（调用方自行截断）。
pub fn sanitize_single_line(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '\u{1b}' => {
                i = match chars.get(i + 1) {
                    Some('[') => skip_csi(&chars, i + 2),
                    Some(']') => skip_osc(&chars, i + 2),
                    _ => i + 1,
                };
            }
            '\u{9d}' => i = skip_osc(&chars, i + 1),
            '\u{9b}' => i = skip_csi(&chars, i + 1),
            '\u{80}'..='\u{9f}' => i += 1,
            c if is_deleted_format_char(c) => i += 1,
            c if c.is_control() || c == '\u{2028}' || c == '\u{2029}' => {
                out.push(' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

/// 从 `start` 起跳过 CSI 参数与中间字节，直到跳过第一个终止字符（U+0040..=U+007E）；
/// 到字符串末尾仍未见终止字符时把残余全部丢弃（返回 `chars.len()`）。
fn skip_csi(chars: &[char], start: usize) -> usize {
    let mut i = start;
    while i < chars.len() {
        let c = chars[i] as u32;
        if (0x40..=0x7e).contains(&c) {
            return i + 1;
        }
        i += 1;
    }
    i
}

/// 从 `start` 起跳过 OSC 内容直到 BEL（U+0007）、ST（ESC `\`）或 U+009C（连同终止符一并跳过）；
/// 未闭合则把起点到字符串末尾整体丢弃，绝不留残余命令内容泄漏到终端。
fn skip_osc(chars: &[char], start: usize) -> usize {
    let mut i = start;
    while i < chars.len() {
        let c = chars[i];
        if c == '\u{7}' || c == '\u{9c}' {
            return i + 1;
        }
        if c == '\u{1b}' && chars.get(i + 1) == Some(&'\\') {
            return i + 2;
        }
        i += 1;
    }
    i
}

/// 需要**直接删除**（不替换为空格）的零宽 / 格式 / Bidi 控制字符。
///
/// 唯一实现：`sanitize_single_line`、`search_extra::clean_search_keyword` 与测试均引用本函数。
pub fn is_deleted_format_char(c: char) -> bool {
    matches!(
        c,
        '\u{200b}'
            | '\u{2060}'
            | '\u{feff}'
            | '\u{00ad}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}'
    )
}
