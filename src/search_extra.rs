//! 搜索关键词不可见字符清洗与 URL 误输识别（Spec §70.2 / §70.3）。
//! 前半部分（关键词清洗 / URL 误输识别 / 筛选参数映射）均为纯函数：0 IO、0 网络、0 进程调用、0 随机，跨平台结果一致。
//! 文件末尾的 [`search_page_gap_ms`] / [`search_keyword_gap_ms`] 是**例外**：读环境变量 + 随机抖动（节流用途）。
//! 本模块只负责「输入规范化 + 本地合法性校验」，不发任何请求；
//! 调用方（CLI `search` / `suggests` / `pois` / `topics` 与 MCP `search_notes`）
//! 拿到 `Err` 时按参数错误处理（CLI 退出码 2、0 网络）。

use std::collections::HashSet;

use serde_json::Value;

use crate::api::search::SearchFilterOpts;
use crate::cli_args::ParsedArgs;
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

// ---------- Task 4: 搜索筛选解析（Spec §5.2 L182-195 / §28.2 / §73.2） ----------

/// `--location city/nearby` 缺经纬度时的固定报错文案（Spec §73.2 L4338，逐字保留）。
const LOCATION_GEO_REQUIRED_ERR: &str = "错误：--location city/nearby（同城/附近筛选）需要地理位置经纬度上下文（geo），否则会返回未按距离过滤的结果。请添加 --lat <纬度> --lng <经度>（例如 --lat 31.23 --lng 121.47），或去掉 --location 参数";

/// 校验经纬度 JSON 字符串（供 CLI 参数预检与集成测试直接调用）。
///
/// 要求解析为 JSON 对象，含数值型 `latitude`/`longitude`、均为有限值，且纬度在 `-90.0..=90.0`、
/// 经度在 `-180.0..=180.0` 范围内。
pub fn validate_geo_json_str(geo: &str) -> Result<(), String> {
    let v: serde_json::Value = serde_json::from_str(geo)
        .map_err(|e| format!("geo 不是合法 JSON：{e}"))?;
    let obj = v.as_object().ok_or_else(|| "geo 必须是 JSON 对象".to_string())?;
    let lat = obj.get("latitude").and_then(|x| x.as_f64())
        .ok_or_else(|| "geo.latitude 必须是数值".to_string())?;
    let lng = obj.get("longitude").and_then(|x| x.as_f64())
        .ok_or_else(|| "geo.longitude 必须是数值".to_string())?;
    if !lat.is_finite() || !(-90.0..=90.0).contains(&lat) {
        return Err(format!("geo.latitude 超出合法范围 [-90, 90]：{lat}"));
    }
    if !lng.is_finite() || !(-180.0..=180.0).contains(&lng) {
        return Err(format!("geo.longitude 超出合法范围 [-180, 180]：{lng}"));
    }
    Ok(())
}

/// `--lat`/`--lng` 未配合 `--location city/nearby` 时的固定报错文案（Spec §73.2 L4334）。
const GEO_WITHOUT_LOCATION_ERR: &str = "错误：--lat/--lng 经纬度定位参数需配合 --location city（同城）或 --location nearby（附近）一起使用";

/// `--lat` 与 `--lng` 必须成对提供的固定报错文案（Spec §73.2 L4335）。
const GEO_PAIR_ERR: &str = "错误：--lat 与 --lng 必须同时成对提供";

/// 解析 `--sort`（Spec §5.2 L186）：英文 / 中文 / 数字简写三态，非法值 `Err`（绝不静默回落默认）。
pub fn parse_search_sort(raw: &str) -> Result<String, String> {
    let v = match raw {
        "general" | "综合" | "0" => "general",
        "time_descending" | "latest" | "最新" | "1" => "time_descending",
        "popularity_descending" | "liked" | "popular" | "最多点赞" | "2" => "popularity_descending",
        "comment_descending" | "comments" | "最多评论" | "3" => "comment_descending",
        "collect_descending" | "collected" | "最多收藏" | "4" => "collect_descending",
        other => {
            return Err(format!(
                "--sort 非法值 {other:?}：合法值为 general/综合/0、latest/最新/1、liked(popular)/最多点赞/2、comments/最多评论/3、collected/最多收藏/4"
            ));
        }
    };
    Ok(v.to_string())
}

/// 解析 `--type` → `note_type`（Spec §5.2 L187）。
///
/// **映射铁律（永不修改）**：本项目定稿口径为 **`0`=不限、`1`=视频、`2`=图文**
/// （`--type video` 发 `note_type:1`，`--type image` 发 `note_type:2`），与本地基线
/// `src/api/search.rs` 和主流量产客户端一致。
///
/// **外部常见笔误警告**：上游高星 Python 仓库 `ReaJason/xhs` 的 `xhs/core.py` 中
/// `SearchNoteType` 枚举代码明明写着 `VIDEO = 1`、`IMAGE = 2`，但该文件第 261 行与
/// 698 行的**英文 docstring 注释却误写成 `"1 is images, 2 is video"`**（注释与自身代码
/// 自相矛盾）；第三方文档 `XHS_RS_TOOLS/doc/search_pagination.md` 又把该笔误抄成
/// `1=图文, 2=视频`。而 PyPI `xiaohongshu-cli`（`jackwener`）包源码
/// `commands/reading.py` 的真实转换表常量 `TYPE_MAP = {"all": 0, "video": 1, "image": 2}`
/// 明确证实 **`1=视频, 2=图文`** 才是正确值。后人查到 ReaJason 注释时**不要改本映射**。
pub fn parse_search_note_type(raw: &str) -> Result<i64, String> {
    let v = match raw {
        "all" | "不限" | "0" => 0,
        "video" | "视频" | "1" => 1,
        "image" | "图文" | "2" => 2,
        other => {
            return Err(format!(
                "--type 非法值 {other:?}：合法值为 all/不限/0、video/视频/1、image/图文/2"
            ));
        }
    };
    Ok(v)
}

/// 解析 `--time`（Spec §5.2 L193）：`Ok(None)` 表示默认不限（不产生 `filters` 项）。
pub fn parse_search_time(raw: &str) -> Result<Option<&'static str>, String> {
    let v = match raw {
        "all" | "不限" | "0" => None,
        "day" | "一天内" | "1" => Some("一天内"),
        "week" | "一周内" | "2" => Some("一周内"),
        "halfyear" | "month" | "半年内" | "3" => Some("半年内"),
        other => {
            return Err(format!(
                "--time 非法值 {other:?}：合法值为 all/不限/0、day/一天内/1、week/一周内/2、halfyear(month)/半年内/3"
            ));
        }
    };
    Ok(v)
}

/// 解析 `--scope`（Spec §5.2 L194）：`Ok(None)` 表示默认不限。
pub fn parse_search_scope(raw: &str) -> Result<Option<&'static str>, String> {
    let v = match raw {
        "all" | "不限" | "0" => None,
        "unseen" | "未看过" | "1" => Some("未看过"),
        "seen" | "已看过" | "2" => Some("已看过"),
        "followed" | "已关注" | "3" => Some("已关注"),
        other => {
            return Err(format!(
                "--scope 非法值 {other:?}：合法值为 all/不限/0、unseen/未看过/1、seen/已看过/2、followed/已关注/3"
            ));
        }
    };
    Ok(v)
}

/// 解析 `--location`（Spec §5.2 L195）：`Ok(None)` 表示默认不限。
pub fn parse_search_location(raw: &str) -> Result<Option<&'static str>, String> {
    let v = match raw {
        "all" | "不限" | "0" => None,
        "city" | "同城" | "1" => Some("同城"),
        "nearby" | "附近" | "2" => Some("附近"),
        other => {
            return Err(format!(
                "--location 非法值 {other:?}：合法值为 all/不限/0、city/同城/1、nearby/附近/2"
            ));
        }
    };
    Ok(v)
}

/// 判断 `--location` 原始值是否属于「必须带经纬度」的 city/nearby 家族（含中文与数字简写）。
fn location_requires_geo(raw: Option<&str>) -> bool {
    matches!(raw, Some("city" | "同城" | "1" | "nearby" | "附近" | "2"))
}

/// 把 `(type, tag)` 组装成 `filters` 项 `{"type":"...","tags":["..."]}`。
fn filter_item(kind: &str, tag: &str) -> Value {
    serde_json::json!({"type": kind, "tags": [tag]})
}

/// 解析 `--lat` / `--lng` 为规范化紧凑 geo JSON 字符串（Spec §73.2 L4332-4336）。
///
/// 规则：
/// - 两者均未传 → `Ok(None)`；
/// - 只传一个 → `Err(GEO_PAIR_ERR)`；
/// - 两者都传但 `--location` 不是 city/nearby → `Err(GEO_WITHOUT_LOCATION_ERR)`；
/// - 两者都传 → `parse::<f64>()` + `is_finite()` + 纬度 `(-90..=90)` + 经度 `(-180..=180)`，
///   通过则返回 `serde_json::json!({"latitude": lat, "longitude": lng}).to_string()`。
///
/// 任一 `Err` 由调用方在 `build_session` 前打印并退 **2**（0 网络）。
pub fn parse_search_geo(p: &ParsedArgs) -> Result<Option<String>, String> {
    let (lat_raw, lng_raw) = match (p.value("lat"), p.value("lng")) {
        (None, None) => return Ok(None),
        (Some(_), None) | (None, Some(_)) => return Err(GEO_PAIR_ERR.to_string()),
        (Some(a), Some(b)) => (a, b),
    };
    if !location_requires_geo(p.value("location")) {
        return Err(GEO_WITHOUT_LOCATION_ERR.to_string());
    }
    let lat: f64 = lat_raw
        .trim()
        .parse::<f64>()
        .map_err(|_| format!("--lat 非法值 {lat_raw:?}：必须是数字纬度"))?;
    let lng: f64 = lng_raw
        .trim()
        .parse::<f64>()
        .map_err(|_| format!("--lng 非法值 {lng_raw:?}：必须是数字经度"))?;
    if !lat.is_finite() || !lng.is_finite() {
        return Err(format!(
            "--lat/--lng 必须是有限数值（收到 lat={lat_raw:?} lng={lng_raw:?}）"
        ));
    }
    if !(-90.0..=90.0).contains(&lat) {
        return Err(format!("--lat 纬度 {lat} 超出范围 [-90, 90]"));
    }
    if !(-180.0..=180.0).contains(&lng) {
        return Err(format!("--lng 经度 {lng} 超出范围 [-180, 180]"));
    }
    Ok(Some(
        serde_json::json!({"latitude": lat, "longitude": lng}).to_string(),
    ))
}

/// 把 `ParsedArgs` 映射成 `SearchFilterOpts`（Spec §5.2 L182-195 / §28.2 L2773）。
///
/// 纯函数、0 网络、0 IO：CLI 在 `build_session` 前调用，`Err` → 退出码 **2**；
/// MCP `validate_tool_args` 复用同一个函数保证 CLI 与 MCP 筛选值映射 100% 一致。
///
/// `filters` 顺序固定为 **time → scope → location**，且只含非默认项。
pub fn parse_search_filters(p: &ParsedArgs) -> Result<SearchFilterOpts, String> {
    let mut opts = SearchFilterOpts::default();

    if let Some(raw) = p.value("sort") {
        opts.sort = parse_search_sort(raw)?;
    }
    if let Some(raw) = p.value("type") {
        opts.note_type = parse_search_note_type(raw)?;
    }

    let time = match p.value("time") {
        Some(raw) => parse_search_time(raw)?,
        None => None,
    };
    let scope = match p.value("scope") {
        Some(raw) => parse_search_scope(raw)?,
        None => None,
    };
    let location = match p.value("location") {
        Some(raw) => parse_search_location(raw)?,
        None => None,
    };

    if let Some(tag) = time {
        opts.filters.push(filter_item("filter_note_time", tag));
    }
    if let Some(tag) = scope {
        opts.filters.push(filter_item("filter_note_range", tag));
    }
    if let Some(tag) = location {
        opts.filters.push(filter_item("filter_pos_distance", tag));
    }

    // §73.2 强制距离筛选经纬度预检：city/nearby 缺 geo 一律拒绝发起网络请求。
    opts.geo = parse_search_geo(p)?;
    if location_requires_geo(p.value("location")) && opts.geo.is_none() {
        return Err(LOCATION_GEO_REQUIRED_ERR.to_string());
    }

    Ok(opts)
}

// ---------- Task 5：本地二次过滤与翻页节流 ----------

/// 本地二次过滤参数（**不含 `max_per_author`**——作者配额属 §68/P2，见 Ruling-6）。
#[derive(Debug, Clone, Default)]
pub struct LocalFilterOpts {
    /// 只保留 `liked >= N` 的行。
    pub min_likes: Option<i64>,
    /// 标题或 `desc` 命中任一子串（不区分大小写）即剔除。
    pub exclude: Vec<String>,
}

/// 判断 `data.items` 元素是否为「笔记卡片」。
///
/// 只剔除两类（其余一律放行，避免把平台新增的包装结构误杀成零结果）：
/// 1. `model_type` **明确存在、非空且不等于 `"note"`**（如 `hot_query` / `ad`）→ false；
///    `model_type` 缺失、`null` 或空串一律不剔除；
/// 2. `id` 缺失或为空串 → false（数字 id 视为非空）。
///
/// `note_card` 缺失**不**额外剔除（漂移检测与上层「空 `id` 行剔除」各自兜底）。
pub fn is_valid_note_search_item(v: &serde_json::Value) -> bool {
    let Some(obj) = v.as_object() else {
        return false;
    };
    let model_type_ok = match obj.get("model_type") {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.is_empty() || s == "note",
        Some(_) => false,
    };
    if !model_type_ok {
        return false;
    }
    match obj.get("id") {
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Number(_)) => true,
        _ => false,
    }
}

/// 作者分组键（§68/P2 备用纯函数，**本批不接线**）。
///
/// `user_id` 非空 → `"u:{user_id}"`；`user_id` 空但昵称非空 → `"n:{user}"`；皆空 → `"anon:{index}"`
/// （两条不同序号的无作者行不得得到相同键）。
pub fn author_group_key(row: &crate::api::search::SearchRow, index_in_batch: usize) -> String {
    if let Some(uid) = crate::api::search::row_user_id(row) {
        return format!("u:{uid}");
    }
    let nick = row.user.trim();
    if !nick.is_empty() {
        return format!("n:{nick}");
    }
    format!("anon:{index_in_batch}")
}

/// 读环境变量里的非负整数毫秒；解析失败（含空串 / 负数 / 非数字）一律 `0`。
fn env_gap_ms(key: &str) -> Option<u64> {
    std::env::var(key)
        .ok()
        .map(|raw| raw.trim().parse::<u64>().unwrap_or(0))
}

/// 翻页页间延迟（**只用于翻页**，不得复用于关键词之间）。
///
/// `XHS_SEARCH_PAGE_GAP_MS` 已设置 → 解析出的非负整数（解析失败或 `"0"` → 0，即不 sleep）；
/// 未设置 → `rand::random_range(1200..=2500)`。
pub(crate) fn search_page_gap_ms() -> u64 {
    env_gap_ms("XHS_SEARCH_PAGE_GAP_MS").unwrap_or_else(|| rand::random_range(1200..=2500))
}

/// 关键词之间的延迟（**只用于关键词之间**，不得复用于翻页）。
///
/// `XHS_SEARCH_KEYWORD_GAP_MS` 已设置 → 解析出的非负整数（解析失败或 `"0"` → 0）；
/// 未设置 → `rand::random_range(1500..=2500)`（docs/research「多关键词 ≥1.5s」）。
pub(crate) fn search_keyword_gap_ms() -> u64 {
    env_gap_ms("XHS_SEARCH_KEYWORD_GAP_MS").unwrap_or_else(|| rand::random_range(1500..=2500))
}
