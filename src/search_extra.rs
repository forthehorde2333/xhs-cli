//! 搜索关键词不可见字符清洗与 URL 误输识别（Spec §70.2 / §70.3）。
//! 三个函数均为纯函数：0 IO、0 网络、0 进程调用、0 随机，跨平台结果一致。
//! 本模块只负责「输入规范化 + 本地合法性校验」，不发任何请求；
//! 调用方（CLI `search` / `suggests` / `pois` / `topics` 与 MCP `search_notes`）
//! 拿到 `Err` 时按参数错误处理（CLI 退出码 2、0 网络）。

use std::collections::HashSet;

use crate::sanitize::sanitize_single_line;

/// 单个关键词的最大 Unicode 字符数（§70.3，按 `char` 计而非字节）。
const MAX_KEYWORD_CHARS: usize = 50;

/// 单次搜索最多支持的不同关键词数（§70.3，去重后计）。
const MAX_KEYWORDS: usize = 5;

/// warning 里展示原值时的最大字符数（§70.3）。
const WARNING_RAW_MAX_CHARS: usize = 60;

/// URL 误输固定报错文案（§70.3）：必须逐字保留 `fetch --note` 指路。
const URL_MISTAKE_ERR: &str = "检测到输入是链接而非搜索关键词。若已有关键词请直接输入文字；若要读取笔记详情，请改用：xhs-cli fetch --note <链接>";

/// 清洗搜索关键词中的不可见格式符与异常空白，返回 `(清洗后的词, 是否发生了改变)`。
///
/// 1. **直接删除**（绝不替换为空格，否则「咖啡\u{200b}机」会被拆成两个词）：
///    零宽空格 `U+200B`、WORD JOINER `U+2060`、BOM `U+FEFF`、软连字符 `U+00AD`，
///    以及全部 Bidi 方向控制符（`U+200E`、`U+200F`、`U+202A..=U+202E`、`U+2066..=U+2069`）；
/// 2. **替换为单个半角空格 `' '`**：NBSP `U+00A0`、全角空格 `U+3000`、窄不换行空格 `U+202F`、
///    `\t` / `\n` / `\r`，以及其它 `is_whitespace() || is_control()` 的字符
///    （含 `U+2028` / `U+2029` 行/段分隔符与 `U+0007` 等 C0 控制符）；
/// 3. 连续半角空格折叠为一个，并去掉首尾空格；
/// 4. `changed = (cleaned != raw)`。
///
/// 本函数只负责清洗，长度 / URL / 空值校验由 [`clean_and_validate_keywords`] 负责。
pub fn clean_search_keyword(raw: &str) -> (String, bool) {
    let mut normalized = String::with_capacity(raw.len());
    for c in raw.chars() {
        if is_deleted_format_char(c) {
            continue;
        }
        if c == ' ' || c.is_whitespace() || c.is_control() {
            normalized.push(' ');
        } else {
            normalized.push(c);
        }
    }

    let mut collapsed = String::with_capacity(normalized.len());
    let mut prev_space = false;
    for c in normalized.chars() {
        if c == ' ' {
            if !prev_space {
                collapsed.push(' ');
            }
            prev_space = true;
        } else {
            collapsed.push(c);
            prev_space = false;
        }
    }

    let cleaned = collapsed.trim().to_string();
    let changed = cleaned != raw;
    (cleaned, changed)
}

/// 判断输入是否为「链接误输」而非搜索关键词（§70.3，忽略大小写，任一满足即 `true`）：
///
/// 1. 以 `http://` 或 `https://` 开头；
/// 2. 以 `www.` 开头**且不含任何空白**；
/// 3. 包含 `xiaohongshu.com/`、`xhslink.com/` 或 `rednote.com/`。
///
/// **严禁**用 `contains(".com")` 或 `contains("http")` 粗暴判定：
/// `http 协议面试`、`C++.com 值得买吗`、`macbook.com 域名好记吗`、`google.com 域名`
/// 一律视为正常文字关键词放行。
pub fn is_url_like_keyword(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return true;
    }
    if lower.starts_with("www.") && !lower.chars().any(char::is_whitespace) {
        return true;
    }
    ["xiaohongshu.com/", "xhslink.com/", "rednote.com/"]
        .iter()
        .any(|needle| lower.contains(needle))
}

/// 清洗并校验搜索关键词列表，返回 `Ok((干净关键词列表, warnings))`。
///
/// 逐条规则（`idx` 为 `raw_inputs` 的原始下标，报错文案用 `idx + 1`）：
/// - `raw.trim()` 为空 → 跳过该项（不计数、不报错）；
/// - 清洗后为空 → `Err("第 N 个关键词清洗不可见字符后为空，请检查输入")`；
/// - 清洗后被判为链接 → `Err` 固定文案（指路 `xhs-cli fetch --note <链接>`）；
/// - 清洗后 Unicode 字符数必须 `1..=50`，超限 `Err`；
/// - 按清洗后的精确字符串用 `HashSet` 去重、保留首次出现顺序；
/// - 最终列表为空 → `Err("关键词不能为空")`；去重后多于 5 个 → `Err`；
/// - 每个 `changed == true` 的输入项按输入顺序各记一条 warning（去重不影响 warning）。
pub fn clean_and_validate_keywords(
    raw_inputs: &[String],
) -> Result<(Vec<String>, Vec<String>), String> {
    let mut keywords: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    for (idx, raw) in raw_inputs.iter().enumerate() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }

        let (cleaned, changed) = clean_search_keyword(raw);
        if cleaned.trim().is_empty() {
            return Err(format!(
                "第 {} 个关键词清洗不可见字符后为空，请检查输入",
                idx + 1
            ));
        }
        if is_url_like_keyword(&cleaned) {
            return Err(URL_MISTAKE_ERR.to_string());
        }

        let len = cleaned.chars().count();
        if len > MAX_KEYWORD_CHARS {
            return Err(format!(
                "关键词过长（当前 {len} 个字符，上限 {MAX_KEYWORD_CHARS} 个字符），建议精简为核心词"
            ));
        }

        if changed {
            warnings.push(format!(
                "已清理关键词中的不可见字符或异常空格：「{}」→「{}」",
                display_raw(trimmed),
                cleaned
            ));
        }

        if seen.insert(cleaned.clone()) {
            keywords.push(cleaned);
        }
    }

    if keywords.is_empty() {
        return Err("关键词不能为空".to_string());
    }
    if keywords.len() > MAX_KEYWORDS {
        return Err(format!("单次搜索最多支持 {MAX_KEYWORDS} 个不同关键词"));
    }
    Ok((keywords, warnings))
}

/// warning 用的原值展示文本：先过第 47 章 [`sanitize_single_line`]（防不可见控制符与
/// ANSI 序列污染终端），再截断到最多 [`WARNING_RAW_MAX_CHARS`] 个字符。
fn display_raw(trimmed: &str) -> String {
    sanitize_single_line(trimmed)
        .chars()
        .take(WARNING_RAW_MAX_CHARS)
        .collect()
}

/// 需要**直接删除**（不替换为空格）的零宽 / 格式 / Bidi 控制字符。
fn is_deleted_format_char(c: char) -> bool {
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
