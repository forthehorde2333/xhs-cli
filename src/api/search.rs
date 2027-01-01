//! 搜索接口与结果行映射。

use std::collections::HashSet;
use std::time::Duration;

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::drift::detect_search_drift;
use super::{image_formats_value, int_to_base36, is_zero_i64, num_of, num_str, text_of, uuid_v4};
use crate::error::{ErrorKind, exit_code_of};
use crate::search_extra::{LocalFilterOpts, is_valid_note_search_item, search_page_gap_ms};
use crate::session::Session;
use crate::state::now_ms;

const SEARCH_API: &str = "/api/sns/web/v2/search/notes";

/// 单次搜索最多翻多少页（Spec §5.2）。
pub const MAX_SEARCH_PAGES: u32 = 10;
/// 一次命令跨所有关键词累计的业务请求上限（由上层多关键词循环累计，Task 6 接线）。
pub const MAX_TOTAL_SEARCH_REQUESTS: u32 = 30;

/// 搜索结果行（键序与 xhs-bridge.py 一致）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchRow {
    pub id: String,
    pub share: String,
    pub title: String,
    pub user: String,
    pub r#type: String,
    pub liked: i64,
    pub collected: i64,
    pub comments: i64,
    pub images: usize,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub user_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub author_token: String,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub shared: i64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub desc: String,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub publish_time: i64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub publish_time_text: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub cover: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source_keyword: String,
}

/// 秒/毫秒时间戳归一为毫秒（值 > 10_000_000_000 视为毫秒，否则 ×1000）。
pub(crate) fn normalize_timestamp_ms(raw: i64) -> i64 {
    if raw <= 0 {
        0
    } else if raw > 10_000_000_000 {
        raw
    } else {
        raw.saturating_mul(1000)
    }
}

/// 按东八区把毫秒时间戳格式化为 `YYYY-MM-DD`。
pub(crate) fn format_ms_ymd(ms: i64) -> String {
    chrono::FixedOffset::east_opt(8 * 3600)
        .and_then(|tz| chrono::DateTime::from_timestamp_millis(ms).map(|dt| dt.with_timezone(&tz)))
        .map(|dt| dt.format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

fn search_card_cover(card: &serde_json::Map<String, Value>) -> String {
    let raw = card
        .get("cover")
        .and_then(|c| {
            c.get("url_default")
                .or_else(|| c.get("urlDefault"))
                .or_else(|| c.get("url_pre"))
                .or_else(|| c.get("url"))
        })
        .map(|v| text_of(Some(v)))
        .filter(|s| !s.is_empty())
        .or_else(|| {
            card.get("image_list")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .and_then(|it| {
                    it.get("url_default")
                        .or_else(|| it.get("urlDefault"))
                })
                .map(|v| text_of(Some(v)))
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_default();
    raw.replacen("http://", "https://", 1)
}

/// 把响应里的 data.items 映射成搜索结果行。
pub fn map_search_items(v: &Value) -> Vec<SearchRow> {
    let items = v
        .get("data")
        .and_then(|d| d.get("items"))
        .and_then(|i| i.as_array());
    let Some(items) = items else {
        return Vec::new();
    };
    map_card_rows(items.iter())
}

/// 直接遍历卡片迭代器映射，避免构造临时信封或克隆卡片数组。
fn map_card_rows<'a>(cards: impl Iterator<Item = &'a Value>) -> Vec<SearchRow> {
    let empty = serde_json::Map::new();
    let mut out = Vec::new();
    for row in cards {
        let Some(row_obj) = row.as_object() else {
            continue;
        };
        let card = row_obj
            .get("note_card")
            .and_then(|c| c.as_object())
            .filter(|m| !m.is_empty())
            .unwrap_or(&empty);
        let user = card.get("user").and_then(|u| u.as_object());
        let info = card.get("interact_info").and_then(|i| i.as_object());
        let images = card
            .get("image_list")
            .and_then(|l| l.as_array())
            .map(|a| a.len())
            .unwrap_or(0);
        let publish_time = normalize_timestamp_ms(num_of(card.get("time")));
        let mut publish_time_text = text_of(card.get("time_text"));
        if publish_time_text.is_empty()
            && let Some(corner) = card.get("corner_tag_info").and_then(Value::as_array)
        {
            // M-2 / Spec §64.4：只取 type == "publish_time" 且 trim 非空、<= 16 字的首个角标。
            publish_time_text = corner
                .iter()
                .filter(|c| c.get("type").and_then(Value::as_str) == Some("publish_time"))
                .filter_map(|c| c.get("text").and_then(Value::as_str))
                .map(str::trim)
                .find(|t| !t.is_empty() && t.chars().count() <= 16)
                .unwrap_or("")
                .to_string();
        }
        if publish_time_text.is_empty() && publish_time > 0 {
            publish_time_text = format_ms_ymd(publish_time);
        }
        out.push(SearchRow {
            id: text_of(row_obj.get("id")),
            share: text_of(row_obj.get("xsec_token")),
            title: text_of(card.get("display_title")).trim().to_string(),
            user: user
                .and_then(|u| u.get("nickname"))
                .map(|x| text_of(Some(x)))
                .unwrap_or_default(),
            r#type: text_of(card.get("type")),
            liked: num_of(info.and_then(|i| i.get("liked_count"))),
            collected: num_of(info.and_then(|i| i.get("collected_count"))),
            comments: num_of(info.and_then(|i| i.get("comment_count"))),
            images,
            user_id: user
                .and_then(|u| u.get("user_id"))
                .map(|x| text_of(Some(x)))
                .unwrap_or_default(),
            author_token: user
                .and_then(|u| u.get("xsec_token"))
                .map(|x| text_of(Some(x)))
                .unwrap_or_default(),
            shared: info
                .and_then(|i| i.get("shared_count"))
                .map(|v| match v {
                    Value::String(s) => num_str(s),
                    other => num_str(&other.to_string()),
                })
                .unwrap_or(0),
            desc: text_of(card.get("desc")).chars().take(120).collect(),
            publish_time,
            publish_time_text,
            cover: search_card_cover(card),
            source_keyword: String::new(),
        });
    }
    out
}

/// 统一搜索筛选参数（Spec §28.2 L2760-2773）。
///
/// **只含非默认项**：`filters` 顺序固定为 time → scope → location；`geo` 仅在
/// `--location city/nearby` 且传了 `--lat`/`--lng` 时非 `None`。
///
/// 定稿：派生 `Debug, Clone, PartialEq, Eq`，**不派生 `Default`**（派生会给 `sort` 空串，
/// 改变默认请求体），`Default` 一律手写。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchFilterOpts {
    /// 顶层 sort 值：general / time_descending / popularity_descending / comment_descending / collect_descending
    pub sort: String,
    /// 0=不限, 1=视频, 2=图文
    pub note_type: i64,
    /// 非默认筛选项，每项为 `{"type":"...","tags":["..."]}`。
    pub filters: Vec<serde_json::Value>,
    /// 可选经纬度 JSON 紧凑字符串（如 `{"latitude":31.23,"longitude":121.47}`）。
    pub geo: Option<String>,
}

impl Default for SearchFilterOpts {
    /// 手写 `Default`（**禁止派生**）：`sort` 必须是 `"general"` 而不是空串。
    fn default() -> Self {
        SearchFilterOpts {
            sort: "general".to_string(),
            note_type: 0,
            filters: Vec::new(),
            geo: None,
        }
    }
}

/// 构造搜索请求体 JSON（Spec §28.2 L2774）。
///
/// `opts` 为 `Default` 时输出与旧 4 参数版本**逐字节一致**（10 键、不含 `filters`、`geo` 为 `""`）；
/// `filters` 非空才加键且放在 `note_type` 之后。键序沿用 `IndexMap`（保 `preserve_order` 隐含契约）。
pub fn search_body(
    keyword: &str,
    page: u32,
    search_id: &str,
    session_id: &str,
    opts: &SearchFilterOpts,
) -> String {
    let mut m: IndexMap<&str, Value> = IndexMap::new();
    m.insert("keyword", Value::String(keyword.to_string()));
    m.insert("page", Value::from(page));
    m.insert("page_size", Value::from(20));
    m.insert("search_id", Value::String(search_id.to_string()));
    m.insert("sort", Value::String(opts.sort.clone()));
    m.insert("note_type", Value::from(opts.note_type));
    if !opts.filters.is_empty() {
        m.insert("filters", Value::Array(opts.filters.clone()));
    }
    m.insert("ext_flags", Value::Array(Vec::new()));
    m.insert(
        "geo",
        match opts.geo.as_ref() {
            Some(g) => Value::String(g.clone()),
            None => Value::String(String::new()),
        },
    );
    m.insert("image_formats", image_formats_value());
    m.insert("session_id", Value::String(session_id.to_string()));
    serde_json::to_string(&m).expect("search body serialize")
}

/// 读 `data.items` 的**过滤前**长度（Ruling-3：`search_notes_page_typed` 只返回过滤后的卡片，
/// 上层要判「原始页是否为空」必须另有入口）。缺键 / 非数组一律 `0`。
pub fn parse_search_raw_count(v: &serde_json::Value) -> usize {
    v.get("data")
        .and_then(|d| d.get("items"))
        .and_then(|i| i.as_array())
        .map_or(0, |a| a.len())
}

/// 解析 `data.has_more`。
///
/// 1. 布尔直接返回；整数 `0` → false、正整数 → true（旧实现的 `as_bool()` 会把整数 1 误判成 false）；
///    字符串 `"true"` / `"1"` → true、`"false"` / `"0"` → false；
/// 2. 缺失或类型不可识别（null / 负数 / 浮点 / 未知字符串 / 数组）→ 按 `raw_items_len` 保守兜底：
///    满页（`>= 20`）才继续翻，由 [`MAX_SEARCH_PAGES`] 兜底防失控。
pub fn parse_search_has_more(v: &serde_json::Value, raw_items_len: usize) -> bool {
    if let Some(raw) = v.get("data").and_then(|d| d.get("has_more")) {
        match raw {
            Value::Bool(b) => return *b,
            Value::Number(n) => {
                if let Some(i) = n.as_i64() {
                    if i > 0 {
                        return true;
                    }
                    if i == 0 {
                        return false;
                    }
                } else if n.as_u64().is_some_and(|u| u > 0) {
                    return true;
                }
            }
            Value::String(s) => match s.trim() {
                "true" | "1" => return true,
                "false" | "0" => return false,
                _ => {}
            },
            _ => {}
        }
    }
    raw_items_len >= 20
}

/// 多页搜索的汇总结果（Task 6 消费）。
#[derive(Debug, Clone)]
pub struct SearchPagesOutcome {
    /// 累计去重 + 本地过滤后的结果行。
    pub rows: Vec<SearchRow>,
    /// 是否因风控 / 登录失效 / 后续页错误而中途收尾（已抓 rows 仍有效）。
    pub partial: bool,
    /// 成功解析的页数。
    pub pages_fetched: u32,
    /// 实际发出的业务请求数（含失败的那一次）。
    pub business_requests: u32,
    pub warnings: Vec<String>,
    /// 中断时的退出码（风控 5、登录失效 3、业务错误 1）；未中断为 `None`。
    ///
    /// **硬约束**：非 `None` 时调用方**必须优先**按中断收尾，**禁止**再走零结果（退 4）
    /// 与 `suggests` 分支（否则风控 / 登录失效 / 结构漂移会被伪装成「没搜到」）。
    pub abort_exit_code: Option<i32>,
    /// 中断时的原始错误；非 `None` 时调用方**必须优先**按它收尾，**不得**再走零结果（退 4）
    /// 与 `suggests` 分支。
    ///
    /// 与 [`Self::abort_exit_code`] 同源（后者即 `exit_code_of` 的结果），保留原始 `ApiError`
    /// 是为了让旧入口 [`search_notes_typed`] 能原样向上抛、让 MCP 的 `record_result`
    /// 收到 `Err(RiskBlocked)` 触发熔断。
    pub abort_error: Option<crate::error::ApiError>,
    /// 最近一次成功业务响应页是否被平台明确确认为零结果（`is_explicit_empty_search` 判定值）。
    pub last_page_explicit_empty: bool,
    /// 出现过「原始页非空但过滤后为空」（非笔记卡片）的页。
    pub saw_non_note_or_empty_items: bool,
    /// 最近一次业务页响应的 `data.has_more` 是否明确为 false/0/"false"/"0"
    ///（区分「显式结束标记」与「items 空但 has_more=true 未确认空包」，Task 6 零结果三分支用）。
    pub last_page_has_more_explicit_false: bool,
    /// 搜索过程中是否出现过至少 1 条通过 `is_valid_note_search_item` 的有效笔记卡片
    ///（即使后来被 `--min-likes` / `--exclude` 本地过滤筛光，该标志仍为 true，供 `filtered_empty` 判定）。
    pub saw_note_candidates: bool,
    /// 本次调用所有已收到的业务页是否全部为平台显式零结果（未收到任何页时为 true）。
    pub all_pages_explicit_empty: bool,
    /// 是否至少收到过 1 个进入正常处理的业务页响应。
    pub any_page_received: bool,
}

impl Default for SearchPagesOutcome {
    fn default() -> Self {
        Self {
            rows: Vec::new(),
            partial: false,
            pages_fetched: 0,
            business_requests: 0,
            warnings: Vec::new(),
            abort_exit_code: None,
            abort_error: None,
            last_page_explicit_empty: false,
            saw_non_note_or_empty_items: false,
            last_page_has_more_explicit_false: false,
            saw_note_candidates: false,
            all_pages_explicit_empty: true,
            any_page_received: false,
        }
    }
}

/// 读 `SearchRow` 的 `user_id`。
pub(crate) fn row_user_id(row: &SearchRow) -> Option<String> {
    if row.user_id.is_empty() {
        None
    } else {
        Some(row.user_id.clone())
    }
}

/// 仅当 data.has_more 明确为 false（布尔 false、整数 0 或字符串 "false"/"0"）且原始 items 为空数组时，
/// 才认定平台明确确认「服务端零结果」；若 has_more 为 true 或缺失，即便 items 为空也不视为确认零结果。
pub fn is_explicit_empty_search(v: &serde_json::Value) -> bool {
    let Some(data) = v.get("data").and_then(|d| d.as_object()) else {
        return false;
    };
    let items_empty = match data.get("items") {
        Some(serde_json::Value::Array(a)) => a.is_empty(),
        _ => false, // items 不是数组（异常结构）时保守视为未确认空
    };
    if !items_empty {
        return false;
    }
    match data.get("has_more") {
        Some(serde_json::Value::Bool(b)) => !*b,
        Some(serde_json::Value::Number(n)) => n.as_i64() == Some(0),
        Some(serde_json::Value::String(s)) => matches!(s.as_str(), "false" | "0"),
        _ => false,
    }
}

/// `data.has_more` 是否明确为 false/0/"false"/"0"。
fn is_has_more_explicit_false(v: &Value) -> bool {
    match v.get("data").and_then(|d| d.get("has_more")) {
        Some(Value::Bool(b)) => !*b,
        Some(Value::Number(n)) => n.as_i64() == Some(0),
        Some(Value::String(s)) => matches!(s.as_str(), "false" | "0"),
        _ => false,
    }
}

/// 取 `data.items` 里通过 [`is_valid_note_search_item`] 的原始卡片（不做 `SearchRow` 映射）。
fn filtered_items(v: &Value) -> Vec<Value> {
    v.get("data")
        .and_then(|d| d.get("items"))
        .and_then(|i| i.as_array())
        .map(|arr| {
            arr.iter()
                .filter(|it| is_valid_note_search_item(it))
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

/// 与 [`filtered_items`] 过滤规则相同，但只收集 `&Value` 引用，避免临时深拷贝。
fn valid_card_refs(v: &Value) -> Vec<&Value> {
    v.get("data")
        .and_then(|d| d.get("items"))
        .and_then(|i| i.as_array())
        .map(|arr| arr.iter().filter(|it| is_valid_note_search_item(it)).collect())
        .unwrap_or_default()
}

/// 单页抓取：`search_body` → **恰好 1 次** `post_api_typed`（不重试、不换域名）→ 漂移优先。
///
/// 返回 `(响应体, has_more)`。`search_id` / `session_id` 由调用方原样传入，本函数**不生成**。
async fn fetch_search_page(
    s: &mut Session,
    keyword: &str,
    page: u32,
    search_id: &str,
    session_id: &str,
    opts: &SearchFilterOpts,
) -> Result<(Value, bool), crate::error::ApiError> {
    let page = page.max(1);
    let body = search_body(keyword, page, search_id, session_id, opts);
    let v = crate::http::post_api_typed(s, SEARCH_API, &body).await?;
    // 漂移优先于过滤：结构异常一律 Business（退 1），绝不按零结果处理、绝不发 suggests。
    let drift = detect_search_drift(&v);
    if !drift.is_empty() {
        return Err(crate::error::ApiError {
            kind: ErrorKind::Business,
            code: v.get("code").and_then(Value::as_i64),
            message: format!(
                "search: 响应结构异常（疑似平台搜索字段变更，未按零结果处理）：{}",
                drift.join("；")
            ),
            verify_type: None,
            verify_uuid: None,
        });
    }
    let raw_len = parse_search_raw_count(&v);
    let has_more = parse_search_has_more(&v, raw_len);
    Ok((v, has_more))
}

/// 单页搜索原语（Spec §64.2 L3689）：恰好 1 次 POST，不生成 id。
///
/// 第一个返回值是**已用 [`is_valid_note_search_item`] 过滤后**的有效原始卡片数组（不做 `SearchRow` 映射），
/// 第二个返回值是 [`parse_search_has_more`] 的结果。
pub async fn search_notes_page_typed(
    s: &mut crate::session::Session,
    keyword: &str,
    page: u32,
    search_id: &str,
    session_id: &str,
    opts: &SearchFilterOpts,
) -> Result<(Vec<serde_json::Value>, bool), crate::error::ApiError> {
    let (v, has_more) = fetch_search_page(s, keyword, page, search_id, session_id, opts).await?;
    if v
        .get("data")
        .and_then(|d| d.get("items"))
        .and_then(Value::as_array)
        .is_none()
    {
        return Err(crate::error::ApiError {
            kind: ErrorKind::Business,
            code: v.get("code").and_then(Value::as_i64),
            message: format!(
                "search: 第 {page} 页响应结构异常（data.items 缺失或不是数组，疑似平台搜索字段变更，未按零结果处理）"
            ),
            verify_type: None,
            verify_uuid: None,
        });
    }
    Ok((filtered_items(&v), has_more))
}

/// 多页搜索 + 累计去重 + 本地二次过滤。
///
/// - `search_id` / `session_id` 在循环**外各生成一次**，所有页共用同一组值（翻页状态一致性）；
/// - 第 2 页起、**发请求前** sleep [`search_page_gap_ms`]；
/// - 第 1 页失败直接 `Err`；第 2 页起失败保留已抓 rows 并返回 `Ok(outcome)`（`partial` + `abort_exit_code`）。
pub async fn search_notes_with_opts(
    s: &mut crate::session::Session,
    keyword: &str,
    count: usize,
    opts: &SearchFilterOpts,
    local: &LocalFilterOpts,
) -> Result<SearchPagesOutcome, crate::error::ApiError> {
    search_notes_with_budget(
        s,
        keyword,
        count,
        opts,
        local,
        MAX_TOTAL_SEARCH_REQUESTS,
    )
    .await
}

/// 带单次关键词请求预算的搜索入口（Spec §73.1 与跨关键词总请求 ≤30 约束）。
pub async fn search_notes_with_budget(
    s: &mut crate::session::Session,
    keyword: &str,
    count: usize,
    opts: &SearchFilterOpts,
    local: &LocalFilterOpts,
    max_requests: u32,
) -> Result<SearchPagesOutcome, crate::error::ApiError> {
    let budget = max_requests.min(MAX_TOTAL_SEARCH_REQUESTS);
    let mut out = SearchPagesOutcome::default();
    if count == 0 {
        return Ok(out);
    }
    let search_id =
        int_to_base36(((now_ms() as u128) << 64) + (rand::random_range(0..0x7ffffffe_u64) as u128));
    let session_id = uuid_v4();
    let mut seen: HashSet<String> = HashSet::new();
    let lowered_exclude: Vec<String> = local
        .exclude
        .iter()
        .filter(|needle| !needle.is_empty())
        .map(|needle| needle.to_lowercase())
        .collect();
    let mut page: u32 = 1;
    let mut has_more = true;
    let mut prev_raw_non_empty = true;
    // Spec §73.1：首页空数组未获平台明确零结果确认时，允许补发第 2 页一次。
    let mut probe_next_page = false;
    while out.rows.len() < count
        && page <= MAX_SEARCH_PAGES
        && out.business_requests < budget
        && (has_more || probe_next_page)
        && (prev_raw_non_empty || probe_next_page)
    {
        if page > 1 {
            let gap = search_page_gap_ms();
            if gap > 0 {
                tokio::time::sleep(Duration::from_millis(gap)).await;
            }
        }
        out.business_requests += 1;
        let (v, more) =
            match fetch_search_page(s, keyword, page, &search_id, &session_id, opts).await {
                Ok(x) => x,
                Err(e) => {
                    if out.pages_fetched == 0 {
                        return Err(e);
                    }
                    out.abort_exit_code = Some(exit_code_of(&e));
                    // `ApiError` 派生 `Clone`：先留一份原始错误给调用方（`search_notes_typed`
                    // 要原样向上抛，MCP 的 `record_result` 靠 `Err(RiskBlocked)` 触发熔断），
                    // 下面拼 warning 仍用 `e.message`。
                    out.abort_error = Some(e.clone());
                    out.partial = true;
                    out.warnings.push(format!(
                        "第 {page} 页搜索中断，已保留前 {} 页结果：{}",
                        out.pages_fetched,
                        crate::sanitize::sanitize_single_line(&e.message)
                    ));
                    return Ok(out);
                }
            };
        // 必须在自增**前**捕获：下面结构缺失分支要靠它判断「第 1 页 → 直接 Err」。
        let first_page = out.pages_fetched == 0;
        out.pages_fetched += 1;
        out.any_page_received = true;
        out.all_pages_explicit_empty =
            out.all_pages_explicit_empty && is_explicit_empty_search(&v);
        has_more = more;
        out.last_page_has_more_explicit_false = is_has_more_explicit_false(&v);
        let raw_len = parse_search_raw_count(&v);
        let raw_items = valid_card_refs(&v);
        if !raw_items.is_empty() {
            out.saw_note_candidates = true;
        }
        prev_raw_non_empty = raw_len > 0;
        // I1 / fix round 2：只有 `data.items` **确实是数组**且长度为 0 才算「显式空页」（真零结果信号）。
        //
        // 其余形态（`data` 缺失 / 非对象 / 空对象、`items` 键缺失、`items` 非数组）在能到达这里时
        // **必然是成功信封**（`src/http.rs` 的 `classify_response` 已把 `code != 0` / `success == false` /
        // `status` 为 error|fail|failed 全部拦成 `Err`），因此它们是**真结构漂移**，不是业务错误：
        // 构造 `Business` 错误走与风控/登录失效完全同构的中断路径 —— 第 1 页直接 `Err`（退 1），
        // 第 2 页起保留已抓 rows + `abort_error` + `abort_exit_code = Some(1)` + `partial = true`。
        // `search_notes_typed` 的 C1 委托体会把 `abort_error` 抛成 `Err` → CLI 退 1，
        // **绝不退 4、绝不发 suggests**。
        let items_is_array = v
            .get("data")
            .and_then(|d| d.get("items"))
            .is_some_and(|i| i.is_array());
        if raw_len == 0 && !items_is_array {
            let e = crate::error::ApiError {
                kind: ErrorKind::Business,
                code: v.get("code").and_then(Value::as_i64),
                message: format!(
                    "search: 第 {page} 页响应结构异常（data.items 缺失或不是数组，疑似平台搜索字段变更，未按零结果处理）"
                ),
                verify_type: None,
                verify_uuid: None,
            };
            if first_page {
                return Err(e);
            }
            out.abort_exit_code = Some(exit_code_of(&e));
            out.abort_error = Some(e.clone());
            out.partial = true;
            out.warnings.push(format!(
                "第 {page} 页 data.items 缺失或不是数组，未按零结果处理：{}",
                crate::sanitize::sanitize_single_line(&e.message)
            ));
            return Ok(out);
        }
        // Spec §73.1：记录最近一次成功业务响应页的显式零结果判定（非空页自然为 false）。
        out.last_page_explicit_empty = is_explicit_empty_search(&v);
        if raw_len > 0 {
            out.saw_non_note_or_empty_items = true;
        }
        let page_rows = map_card_rows(raw_items.iter().copied());
        for (idx, row) in page_rows.into_iter().enumerate() {
            if row.id.is_empty() {
                continue;
            }
            if !seen.insert(row.id.clone()) {
                continue;
            }
            if let Some(min) = local.min_likes
                && row.liked < min
            {
                continue;
            }
            if !lowered_exclude.is_empty() {
                // 下标对齐由 `is_valid_note_search_item` 保证：它已剔除所有非对象元素，
                // `map_card_rows` 因此不会跳过任何一项。
                let desc = raw_items
                    .get(idx)
                    .and_then(|it| it.get("note_card"))
                    .and_then(|c| c.get("desc"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let desc_lower = desc.to_lowercase();
                if lowered_exclude.iter().any(|needle| {
                    row.title.to_lowercase().contains(needle)
                        || desc_lower.contains(needle)
                }) {
                    continue;
                }
            }
            out.rows.push(row);
        }
        if out.rows.len() >= count {
            out.rows.truncate(count);
            break;
        }
        probe_next_page = first_page
            && raw_len == 0
            && items_is_array
            && !out.last_page_explicit_empty
            && out.business_requests < budget
            && page < MAX_SEARCH_PAGES;
        if probe_next_page {
            // 覆盖 parse_search_has_more(..., 0) 对空页的 false 结果，强制进入第 2 页补探；
            // 下一次循环会先走 page > 1 的正常页间延迟。第 2 页仍空时 probe_next_page 为 false，循环停止。
            has_more = true;
            prev_raw_non_empty = true;
        }
        page += 1;
    }
    out.rows.truncate(count);
    Ok(out)
}

/// 搜索笔记（typed 版）：保留风控/登录失效 ApiError 类型，供 MCP 等需要熔断判定的只读调用使用。
///
/// 签名不变，内部委托给 [`search_notes_with_opts`] 的默认参数（§28.3 L2806）。
///
/// **任何页失败都向上抛 `Err`**（含第 2 页起的风控 / 登录失效 / 结构漂移），让旧调用点
/// `src/cli.rs` 与 `src/mcp.rs` 零改动即恢复旧行为：CLI 按 `exit_code_of` 退 5 / 3 / 1，
/// MCP 的 `record_result` 收到 `Err(RiskBlocked)` 触发熔断。**绝不**把中断伪装成
/// `Ok(vec![])`（零结果退 4）。需要部分结果的 Task 6 新入口请直接用
/// [`search_notes_with_opts`] 并自行检查 [`SearchPagesOutcome::abort_error`]。
pub async fn search_notes_typed(
    s: &mut Session,
    keyword: &str,
    count: usize,
) -> Result<Vec<SearchRow>, crate::error::ApiError> {
    let out = search_notes_with_opts(
        s,
        keyword,
        count,
        &SearchFilterOpts::default(),
        &LocalFilterOpts::default(),
    )
    .await?;
    match out.abort_error {
        Some(e) => Err(e),
        None => Ok(out.rows),
    }
}
