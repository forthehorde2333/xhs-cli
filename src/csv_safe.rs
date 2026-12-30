//! CSV 导出防公式注入（CWE-1236，Spec §13.2）与 RFC 4180 引号处理。
//!
//! 纯函数、0 IO、不依赖第三方 csv crate。只作用于 `feeds.csv` 展示副本；
//! `feeds.json` / `feeds.jsonl` / stdout / 内存 `SearchRow` 一律保持平台原始文本。

/// 输出单个 CSV 字段（含必要的引号包裹与防公式注入前缀）。
///
/// `is_numeric = true` 时仅用于 `i64`/`usize` 等程序内部可信整数格式化：解析成功则原样输出，
/// 不加引号不加单引号；解析失败也不 panic，而是退回字符串流程（更安全）。
pub fn csv_escape_cell(value: &str, is_numeric: bool) -> String {
    if is_numeric && (value.parse::<i64>().is_ok() || value.parse::<usize>().is_ok()) {
        return value.to_string();
    }
    let escaped = if needs_formula_guard(value) {
        format!("'{value}")
    } else {
        value.to_string()
    };
    if escaped.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", escaped.replace('"', "\"\""))
    } else {
        escaped
    }
}

/// 公式注入判定：原始值以 Tab/CR/LF 开头，或去掉前导普通空格与 BOM（U+FEFF）后
/// 首字符属于 ASCII `=`/`+`/`-`/`@` 之一（只处理这四种 ASCII 公式起始符，
/// 不处理全角符号以免误伤正常中文修辞）。
fn needs_formula_guard(value: &str) -> bool {
    match value.chars().next() {
        Some('\t') | Some('\r') | Some('\n') => true,
        _ => {
            let head = value.trim_start_matches(|c| c == ' ' || c == '\u{FEFF}');
            matches!(
                head.chars().next(),
                Some('=') | Some('+') | Some('-') | Some('@')
            )
        }
    }
}
