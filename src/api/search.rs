//! 搜索接口与结果行映射。

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{image_formats_value, int_to_base36, num_of, text_of, uuid_v4};
use crate::session::Session;
use crate::state::now_ms;

const SEARCH_API: &str = "/api/sns/web/v2/search/notes";

/// 搜索结果行（键序与 xhs-bridge.py 一致）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
    let empty = serde_json::Map::new();
    let mut out = Vec::with_capacity(items.len());
    for row in items {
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

/// 搜索笔记（typed 版）：保留风控/登录失效 ApiError 类型，供 MCP 等需要熔断判定的只读调用使用。
pub async fn search_notes_typed(
    s: &mut Session,
    keyword: &str,
    count: usize,
) -> Result<Vec<SearchRow>, crate::error::ApiError> {
    if count == 0 {
        return Ok(Vec::new());
    }
    let search_id =
        int_to_base36(((now_ms() as u128) << 64) + (rand::random_range(0..0x7ffffffe_u64) as u128));
    let mut out: Vec<SearchRow> = Vec::new();
    let mut page: u32 = 1;
    while out.len() < count {
        let body = search_body(
            keyword,
            page,
            &search_id,
            &uuid_v4(),
            &SearchFilterOpts::default(),
        );
        let v = crate::http::post_api_typed(s, SEARCH_API, &body).await?;
        let data = v.get("data");
        let items = data.and_then(|d| d.get("items")).and_then(|i| i.as_array());
        let Some(items) = items else {
            break;
        };
        if items.is_empty() {
            break;
        }
        out.extend(map_search_items(&v));
        let has_more = data
            .and_then(|d| d.get("has_more"))
            .and_then(|x| x.as_bool())
            .unwrap_or(false);
        if !has_more {
            break;
        }
        page += 1;
    }
    out.truncate(count);
    Ok(out)
}
