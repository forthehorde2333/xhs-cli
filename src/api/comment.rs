//! 评论接口与评论映射。

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{num_of, text_of, urlencode};
use super::is_zero_i64;
use crate::error::ApiError;
use crate::session::Session;

const COMMENT_PAGE_API: &str = "/api/sns/web/v2/comment/page";
const COMMENT_SUB_API: &str = "/api/sns/web/v2/comment/sub/page";
const IMAGE_FORMATS_JOINED: &str = "jpg,webp,avif";
/// 分页上限：防止服务端 cursor 不前进或无限 has_more 时死循环。
const MAX_COMMENT_PAGES: usize = 30;
const MAX_SUB_COMMENT_PAGES: usize = 10;

/// 楼中楼评论。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubComment {
    pub content: String,
    pub likes: i64,
    pub user: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub user_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reply_to_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reply_to_user: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<String>,
}

/// 一级评论。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Comment {
    pub content: String,
    pub likes: i64,
    pub ip: String,
    pub user: String,
    pub sub: Vec<SubComment>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub user_id: String,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub create_time_ms: i64,
    #[serde(default, skip_serializing_if = "is_false_bool")]
    pub is_top: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<String>,
}

/// 供 `skip_serializing_if` 共用：值为 `false` 时跳过序列化。
fn is_false_bool(v: &bool) -> bool {
    !*v
}

/// 时间戳归一化为毫秒：`1e9 <= raw < 1e11` 视为秒级，乘 1000；
/// `raw >= 1e11` 视为已是毫秒，原样保留；非正数或 `< 1e9` 视为无效 → 0。
fn normalize_create_time_ms(raw: i64) -> i64 {
    if raw <= 0 {
        0
    } else if (1_000_000_000..100_000_000_000).contains(&raw) {
        raw.saturating_mul(1000)
    } else if raw >= 100_000_000_000 {
        raw
    } else {
        0
    }
}

/// 只认高置信置顶信号：严格布尔 `top` / `is_top` / `pinned`，
/// 或 `tags` / `show_tags` 里 `text` 恰为「置顶」。不猜 `status`，不认字符串与数字。
fn is_top_flag(obj: &serde_json::Map<String, Value>) -> bool {
    for key in ["top", "is_top", "pinned"] {
        if obj.get(key).and_then(Value::as_bool) == Some(true) {
            return true;
        }
    }
    for key in ["tags", "show_tags"] {
        let Some(arr) = obj.get(key).and_then(Value::as_array) else {
            continue;
        };
        for tag in arr {
            if tag
                .get("text")
                .and_then(Value::as_str)
                .is_some_and(|t| t.trim() == "置顶")
            {
                return true;
            }
        }
    }
    false
}

/// 校验候选 URL：非空且以 http:// 或 https:// 开头（trim 后）。
fn valid_image_candidate(raw: &str) -> Option<&str> {
    let s = raw.trim();
    if s.starts_with("http://") || s.starts_with("https://") {
        Some(s)
    } else {
        None
    }
}

fn scene_url_in_infos(infos: &[Value], scene: &str) -> Option<String> {
    for info in infos {
        let obj = info.as_object();
        let matched = obj
            .and_then(|o| o.get("image_scene").or_else(|| o.get("imageScene")))
            .and_then(Value::as_str)
            == Some(scene);
        if matched
            && let Some(u) = obj
                .and_then(|o| o.get("url"))
                .and_then(Value::as_str)
                .and_then(valid_image_candidate)
        {
            return Some(u.to_string());
        }
    }
    None
}

fn first_valid_url_in_infos(infos: &[Value]) -> Option<String> {
    infos
        .iter()
        .filter_map(|info| info.get("url").and_then(Value::as_str))
        .find_map(valid_image_candidate)
        .map(str::to_string)
}

fn extract_image_item_url(item: &Value) -> Option<String> {
    if let Some(s) = item.as_str() {
        return valid_image_candidate(s).map(str::to_string);
    }
    let obj = item.as_object()?;
    // info_list / infoList：WB_DFT → WB_PRV → 首个有效 url
    for key in ["info_list", "infoList"] {
        if let Some(infos) = obj.get(key).and_then(Value::as_array).filter(|a| !a.is_empty())
            && let Some(u) = scene_url_in_infos(infos, "WB_DFT")
                .or_else(|| scene_url_in_infos(infos, "WB_PRV"))
                .or_else(|| first_valid_url_in_infos(infos))
        {
            return Some(u);
        }
    }
    for key in ["url_default", "urlDefault", "url_pre", "urlPre", "url"] {
        if let Some(u) = obj
            .get(key)
            .and_then(Value::as_str)
            .and_then(valid_image_candidate)
        {
            return Some(u.to_string());
        }
    }
    None
}

/// 从评论原始 JSON 提取图片 URL：优先非空 images，回退非空 pictures；
/// http:// 归一为 https://，去空并按首次出现保序去重。
pub fn extract_comment_image_urls(c: &serde_json::Value) -> Vec<String> {
    let arr = c
        .get("images")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
        .or_else(|| {
            c.get("pictures")
                .and_then(Value::as_array)
                .filter(|a| !a.is_empty())
        });
    let mut out: Vec<String> = Vec::new();
    if let Some(arr) = arr {
        for item in arr {
            if let Some(u) = extract_image_item_url(item) {
                let normalized = if let Some(rest) = u.strip_prefix("http://") {
                    format!("https://{rest}")
                } else {
                    u
                };
                if !out.contains(&normalized) {
                    out.push(normalized);
                }
            }
        }
    }
    out
}

fn map_comment_row(c: &Value) -> Option<Comment> {
    let obj = c.as_object()?;
    let user = obj.get("user_info").and_then(|u| u.as_object());
    let subs = obj
        .get("sub_comments")
        .and_then(|s| s.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|s| {
                    let so = s.as_object()?;
                    let su = so.get("user_info").and_then(|u| u.as_object());
                    Some(SubComment {
                        content: text_of(so.get("content")).trim().to_string(),
                        likes: num_of(so.get("like_count")),
                        user: su
                            .and_then(|u| u.get("nickname"))
                            .map(|x| text_of(Some(x)))
                            .unwrap_or_default(),
                        id: text_of(so.get("id")),
                        user_id: su
                            .and_then(|u| u.get("user_id"))
                            .map(|x| text_of(Some(x)))
                            .unwrap_or_default(),
                        reply_to_id: ["target_comment_id", "reply_id"]
                            .iter()
                            .find_map(|k| {
                                let v = text_of(so.get(*k));
                                (!v.is_empty()).then_some(v)
                            })
                            .or_else(|| {
                                so.get("target_comment")
                                    .and_then(|t| t.get("id"))
                                    .map(|x| text_of(Some(x)))
                                    .filter(|v| !v.is_empty())
                            })
                            .unwrap_or_default(),
                        reply_to_user: ["reply_to_user_info", "reply_user_info"]
                            .iter()
                            .find_map(|k| {
                                let v = so
                                    .get(*k)
                                    .and_then(|u| u.get("nickname"))
                                    .map(|x| text_of(Some(x)))?;
                                (!v.is_empty()).then_some(v)
                            })
                            .or_else(|| {
                                so.get("target_comment")
                                    .and_then(|t| t.get("user"))
                                    .and_then(|u| u.get("nickname"))
                                    .map(|x| text_of(Some(x)))
                                    .filter(|v| !v.is_empty())
                            })
                            .unwrap_or_default(),
                        images: extract_comment_image_urls(s),
                    })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    Some(Comment {
        content: text_of(obj.get("content")).trim().to_string(),
        likes: num_of(obj.get("like_count")),
        ip: text_of(obj.get("ip_location")),
        user: user
            .and_then(|u| u.get("nickname"))
            .map(|x| text_of(Some(x)))
            .unwrap_or_default(),
        sub: subs,
        id: text_of(obj.get("id")),
        user_id: user
            .and_then(|u| u.get("user_id"))
            .map(|x| text_of(Some(x)))
            .unwrap_or_default(),
        create_time_ms: normalize_create_time_ms(match obj.get("create_time") {
            Some(Value::Null) | None => num_of(obj.get("time")),
            Some(v) => num_of(Some(v)),
        }),
        is_top: is_top_flag(obj),
        images: extract_comment_image_urls(c),
    })
}

/// 逐行映射评论行，不做排序（供需要自行合并/去重后再排序的调用方使用）。
pub fn map_comment_rows(rows: &[Value]) -> Vec<Comment> {
    rows.iter().filter_map(map_comment_row).collect()
}

fn push_sorted_rows(target: &mut Vec<Comment>, rows: &[Value]) {
    target.extend(map_comment_rows(rows));
    target.sort_by_key(|b| std::cmp::Reverse(b.likes));
}

/// 把响应里的 data.comments 映射成评论列表（按 likes 降序稳定排序）。
pub fn map_comments(v: &Value) -> Vec<Comment> {
    let rows = v
        .get("data")
        .and_then(|d| d.get("comments"))
        .and_then(|c| c.as_array())
        .map(|a| a.as_slice())
        .unwrap_or(&[]);
    let mut out = Vec::with_capacity(rows.len());
    push_sorted_rows(&mut out, rows);
    out
}

fn row_dedup_key(row: &Value) -> Option<String> {
    match row.get("id") {
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    }
}

/// 把 `incoming` 追加到 `target`：已存在于 `target`（或本批已追加）的非空字符串/数字 `id`
/// 去重跳过（保留首次出现的行）；缺失、`null`、空串或非字符串/数字 `id` 的行一律直接追加不去重。
pub fn push_rows_dedup(target: &mut Vec<Value>, incoming: &[Value]) {
    let mut seen: std::collections::HashSet<String> = target
        .iter()
        .filter_map(row_dedup_key)
        .collect();
    for row in incoming {
        match row_dedup_key(row) {
            Some(key) => {
                if seen.insert(key) {
                    target.push(row.clone());
                }
            }
            None => target.push(row.clone()),
        }
    }
}

fn cursor_of(data: &Value) -> Option<String> {
    match data.get("cursor") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.is_empty() => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Number(n)) => Some(n.to_string()),
        Some(other) => Some(other.to_string()),
    }
}

/// 计算下一页 cursor：has_more 为 false、缺 cursor、或 cursor 不前进时返回 None（终止）。
fn next_cursor(has_more: bool, data: Option<&Value>, cursor: &str) -> Option<String> {
    if !has_more {
        return None;
    }
    let next = data.and_then(cursor_of)?;
    if next == cursor {
        return None;
    }
    Some(next)
}

async fn expand_sub_comments(
    s: &mut Session,
    row: &mut Value,
    note_id: &str,
    xsec_token: &str,
) -> Result<(), ApiError> {
    let Some(obj) = row.as_object() else {
        return Ok(());
    };
    let root_id = text_of(obj.get("id"));
    if root_id.is_empty() {
        // 一级评论缺 id：跳过它的楼中楼展开，评论本身照常保留。
        return Ok(());
    }
    let mut subs: Vec<Value> = obj
        .get("sub_comments")
        .and_then(|x| x.as_array())
        .cloned()
        .unwrap_or_default();
    let mut cursor = text_of(obj.get("sub_comment_cursor"));
    for _ in 0..MAX_SUB_COMMENT_PAGES {
        let query = urlencode(&[
            ("note_id", note_id),
            ("root_comment_id", root_id.as_str()),
            ("num", "30"),
            ("cursor", cursor.as_str()),
            ("image_formats", IMAGE_FORMATS_JOINED),
            ("top_comment_id", ""),
            ("xsec_token", xsec_token),
        ]);
        let api = format!("{COMMENT_SUB_API}?{query}");
        let v = crate::http::get_api_typed(s, &api).await?;
        let data = v.get("data");
        if let Some(arr) = data
            .and_then(|d| d.get("comments"))
            .and_then(|c| c.as_array())
        {
            push_rows_dedup(&mut subs, arr);
        }
        let has_more = data
            .and_then(|d| d.get("has_more"))
            .and_then(|x| x.as_bool())
            .unwrap_or(false);
        let Some(next) = next_cursor(has_more, data, &cursor) else {
            break;
        };
        cursor = next;
    }
    if let Some(obj) = row.as_object_mut() {
        obj.insert("sub_comments".to_string(), Value::Array(subs));
    }
    Ok(())
}

/// 只取第一页一级评论（typed 版：保留风控/登录失效错误类型，请求 1 次）。
pub async fn get_comments_first_page_typed(
    s: &mut Session,
    url: &str,
) -> Result<Vec<Comment>, crate::error::ApiError> {
    let parsed = super::parse_note_url(url);
    let query = urlencode(&[
        ("note_id", parsed.note_id.as_str()),
        ("cursor", ""),
        ("top_comment_id", ""),
        ("image_formats", IMAGE_FORMATS_JOINED),
        ("xsec_token", parsed.xsec_token.as_str()),
    ]);
    let api = format!("{COMMENT_PAGE_API}?{query}");
    let v = crate::http::get_api_typed(s, &api).await?;
    let rows = v
        .get("data")
        .and_then(|d| d.get("comments"))
        .and_then(|c| c.as_array())
        .map(|a| a.as_slice())
        .unwrap_or(&[]);
    let mut out = Vec::with_capacity(rows.len());
    push_sorted_rows(&mut out, rows);
    Ok(out)
}

/// 取一条笔记的全部评论（含楼中楼），按 likes 降序；保留风控/登录失效 ApiError 类型。
pub async fn get_comments_typed(
    s: &mut Session,
    url: &str,
) -> Result<Vec<Comment>, crate::error::ApiError> {
    let parsed = super::parse_note_url(url);
    let note_id = parsed.note_id.as_str();
    let xsec_token = parsed.xsec_token.as_str();

    let mut all_rows: Vec<Value> = Vec::new();
    let mut cursor = String::new();
    for _ in 0..MAX_COMMENT_PAGES {
        let query = urlencode(&[
            ("note_id", note_id),
            ("cursor", cursor.as_str()),
            ("top_comment_id", ""),
            ("image_formats", IMAGE_FORMATS_JOINED),
            ("xsec_token", xsec_token),
        ]);
        let api = format!("{COMMENT_PAGE_API}?{query}");
        let v = crate::http::get_api_typed(s, &api).await?;
        let data = v.get("data");
        let Some(comments) = data
            .and_then(|d| d.get("comments"))
            .and_then(|c| c.as_array())
        else {
            break;
        };
        let has_more = data
            .and_then(|d| d.get("has_more"))
            .and_then(|x| x.as_bool())
            .unwrap_or(false);
        let next = next_cursor(has_more, data, &cursor);
        for c in comments {
            let mut row = c.clone();
            let sub_more = row
                .get("sub_comment_has_more")
                .and_then(|x| x.as_bool())
                .unwrap_or(false);
            if sub_more {
                expand_sub_comments(s, &mut row, note_id, xsec_token).await?;
            }
            all_rows.push(row);
        }
        let Some(next) = next else {
            break;
        };
        cursor = next;
    }
    let mut out = Vec::with_capacity(all_rows.len());
    push_sorted_rows(&mut out, &all_rows);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn next_cursor_terminates_on_no_more_missing_or_stuck_cursor() {
        let d = json!({"cursor": "abc", "has_more": true});
        assert_eq!(next_cursor(true, Some(&d), "prev").as_deref(), Some("abc"));
        assert_eq!(next_cursor(false, Some(&d), "prev"), None);
        assert_eq!(next_cursor(true, Some(&d), "abc"), None);
        assert_eq!(next_cursor(true, Some(&json!({})), "prev"), None);
        assert_eq!(next_cursor(true, Some(&json!({"cursor": ""})), "prev"), None);
        assert_eq!(next_cursor(true, None, "prev"), None);
    }

    #[test]
    fn cursor_of_handles_number_and_null() {
        assert_eq!(cursor_of(&json!({"cursor": 123})).as_deref(), Some("123"));
        assert_eq!(cursor_of(&json!({"cursor": null})), None);
        assert_eq!(cursor_of(&json!({"cursor": ""})), None);
    }

    #[test]
    fn page_limits_are_bounded() {
        assert_eq!(MAX_COMMENT_PAGES, 30);
        assert_eq!(MAX_SUB_COMMENT_PAGES, 10);
    }
}
