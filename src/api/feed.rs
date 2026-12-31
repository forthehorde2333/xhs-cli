//! 笔记详情接口与笔记 URL 解析。

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{err_msg, image_formats_value, num_of, text_of};
use crate::session::Session;

const FEED_API: &str = "/api/sns/web/v1/feed";

/// 笔记详情（键序与 xhs-bridge.py 一致）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    pub title: String,
    pub desc: String,
    pub user: String,
    pub ip: String,
    pub r#type: String,
    pub liked: i64,
    pub collected: i64,
    pub comments: i64,
    pub images: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// 与 `images` 同长同索引的高清候选（`info_list` 的 `WB_PRV` 项）；
    /// 空串代表「该位次直接用默认 URL」，全空时整体清空为 `Vec::new()`（序列化无该键）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub image_hd_urls: Vec<String>,
}

/// 从笔记 URL 解析出的请求参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoteRef {
    pub note_id: String,
    pub xsec_token: String,
    pub xsec_source: String,
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// 解析笔记 URL：path 尾段为 note_id，query 取 xsec_token / xsec_source（缺省 pc_search）。
pub fn parse_note_url(url: &str) -> NoteRef {
    let without_fragment = url.split('#').next().unwrap_or(url);
    let (path, query) = match without_fragment.split_once('?') {
        Some((p, q)) => (p, q),
        None => (without_fragment, ""),
    };
    let raw_last = path
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("");
    let clean: String = raw_last.chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
    let note_id = if clean.is_empty() { raw_last } else { clean.as_str() }.to_string();
    let mut xsec_token = String::new();
    let mut xsec_source = String::new();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let key = percent_decode(k);
        let ascii_part: String = v.chars().take_while(|c| c.is_ascii() && !c.is_whitespace()).collect();
        let trimmed = ascii_part.trim_end_matches([',', '.', ';', '!']);
        let val = percent_decode(trimmed);
        if key == "xsec_token" && xsec_token.is_empty() {
            xsec_token = val;
        } else if key == "xsec_source" && xsec_source.is_empty() {
            xsec_source = val;
        }
    }
    if xsec_source.is_empty() {
        xsec_source = "pc_search".to_string();
    }
    NoteRef {
        note_id,
        xsec_token,
        xsec_source,
    }
}

/// 提取单张图的高清候选 URL（§29.2 L2834-2839）：
/// 1. 读 `info_list`（或驼峰 `infoList`）数组；
/// 2. 先找 `image_scene`/`imageScene` 精确等于 `"WB_PRV"` 的第一项非空 `url`；
/// 3. 未找到时，仅当首项缺 scene 标签且 `url` 非空才作候选，否则回退空串；
/// 4. `http://` 前缀换成 `https://` 并去掉末尾空白；
/// 5. 结果与该图 `url_default`/`urlDefault`/`url` 完全相同时返回 `""`；
/// 6. 其它情况一律 `""`——绝不截断 `!` 后缀，绝不用 `trace_id` 拼 CDN。
pub fn extract_image_hd_url(img: &Value) -> String {
    let Some(list) = img
        .get("info_list")
        .or_else(|| img.get("infoList"))
        .and_then(Value::as_array)
    else {
        return String::new();
    };
    // 用局部 fn 而非闭包：闭包返回 Option<&str> 时借用生命周期无法从参数推导。
    fn scene_of(item: &Value) -> Option<&str> {
        item.get("image_scene")
            .or_else(|| item.get("imageScene"))
            .and_then(Value::as_str)
    }
    fn url_of(item: &Value) -> Option<&str> {
        item.get("url")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    }
    // 「第一项非空 url」= scene 精确等于 WB_PRV 且 url 非空的第一项。
    let mut candidate: Option<&str> = list
        .iter()
        .filter(|item| scene_of(item) == Some("WB_PRV"))
        .find_map(url_of);
    if candidate.is_none() {
        candidate = list
            .first()
            .filter(|f| scene_of(f).is_none())
            .and_then(url_of);
    }
    let Some(raw) = candidate else {
        return String::new();
    };
    let trimmed = raw.trim_end();
    if trimmed.is_empty() {
        return String::new();
    }
    let upgraded = match trimmed.strip_prefix("http://") {
        Some(rest) => format!("https://{rest}"),
        None => trimmed.to_string(),
    };
    let same_as_default = ["url_default", "urlDefault", "url"].iter().any(|k| {
        img.get(*k)
            .and_then(Value::as_str)
            .is_some_and(|d| d == trimmed || d == upgraded)
    });
    if same_as_default {
        return String::new();
    }
    upgraded
}

/// 把详情响应映射成 Note；无有效 card 时返回 None。
pub fn map_note(v: &Value) -> Option<Note> {
    let items = v
        .get("data")
        .and_then(|d| d.get("items"))
        .and_then(|i| i.as_array())?;
    let first = items.first()?.as_object()?;
    let card = first
        .get("note_card")
        .and_then(|c| c.as_object())
        .filter(|m| !m.is_empty())
        .unwrap_or(first);
    if card.is_empty() {
        return None;
    }
    let info = card.get("interact_info").and_then(|i| i.as_object());
    let user = card.get("user").and_then(|u| u.as_object());
    let images = card
        .get("image_list")
        .and_then(|l| l.as_array())
        .map(|list| {
            list.iter()
                .filter_map(|item| {
                    let obj = item.as_object()?;
                    ["url_default", "urlDefault", "url"]
                        .iter()
                        .find_map(|k| {
                            obj.get(*k)
                                .and_then(|u| u.as_str())
                                .filter(|s| !s.is_empty())
                        })
                        .map(|s| s.to_string())
                })
                .collect::<Vec<String>>()
        })
        .unwrap_or_default();
    // 与 images 完全同过滤条件、同索引对齐的高清候选（上面 images 提取逻辑一字未改）。
    let mut image_hd_urls: Vec<String> = card
        .get("image_list")
        .and_then(|l| l.as_array())
        .map(|list| {
            list.iter()
                .filter_map(|item| {
                    let obj = item.as_object()?;
                    let has_default = ["url_default", "urlDefault", "url"].iter().any(|k| {
                        obj.get(*k)
                            .and_then(|u| u.as_str())
                            .is_some_and(|s| !s.is_empty())
                    });
                    if !has_default {
                        return None;
                    }
                    Some(extract_image_hd_url(item))
                })
                .collect::<Vec<String>>()
        })
        .unwrap_or_default();
    if image_hd_urls.iter().all(|s| s.is_empty()) {
        image_hd_urls = Vec::new();
    }
    // 先取 tag_list 的非空 name 列表；为空（含数组为空或全被过滤）再回退 hash_tag；均空则 []。
    let tag_names = |key: &str| -> Vec<String> {
        card.get(key)
            .and_then(|t| t.as_array())
            .map(|list| {
                list.iter()
                    .filter_map(|item| {
                        item.as_object()
                            .and_then(|o| o.get("name").and_then(|n| n.as_str()))
                            .filter(|s| !s.is_empty())
                            .map(|s| s.to_string())
                    })
                    .collect::<Vec<String>>()
            })
            .unwrap_or_default()
    };
    let mut tags = tag_names("tag_list");
    if tags.is_empty() {
        tags = tag_names("hash_tag");
    }
    Some(Note {
        title: text_of(card.get("title")).trim().to_string(),
        desc: text_of(card.get("desc")).trim().to_string(),
        user: user
            .and_then(|u| u.get("nickname"))
            .map(|x| text_of(Some(x)))
            .unwrap_or_default(),
        ip: text_of(card.get("ip_location")),
        r#type: text_of(card.get("type")),
        liked: num_of(info.and_then(|i| i.get("liked_count"))),
        collected: num_of(info.and_then(|i| i.get("collected_count"))),
        comments: num_of(info.and_then(|i| i.get("comment_count"))),
        images,
        tags,
        image_hd_urls,
    })
}

fn feed_body(note_id: &str, xsec_source: &str, xsec_token: &str) -> String {
    let mut m: IndexMap<&str, Value> = IndexMap::new();
    m.insert("source_note_id", Value::String(note_id.to_string()));
    m.insert("image_formats", image_formats_value());
    let mut extra = serde_json::Map::new();
    extra.insert(
        "need_body_topic".to_string(),
        Value::String("1".to_string()),
    );
    m.insert("extra", Value::Object(extra));
    m.insert("xsec_source", Value::String(xsec_source.to_string()));
    m.insert("xsec_token", Value::String(xsec_token.to_string()));
    serde_json::to_string(&m).expect("feed body serialize")
}

/// 取笔记详情（保留风控/登录失效错误类型）。
pub async fn get_note_typed(s: &mut Session, url: &str) -> Result<Note, crate::error::ApiError> {
    use crate::error::{ApiError, ErrorKind};
    let parsed = parse_note_url(url);
    let body = feed_body(&parsed.note_id, &parsed.xsec_source, &parsed.xsec_token);
    let v = crate::http::post_api_typed(s, FEED_API, &body).await?;
    // 结构漂移防线：字段改名同样返回 200 + success:true，绝不能当作空笔记静默成功（§32.3，退 1）。
    let drift = super::drift::detect_feed_drift(&v);
    if !drift.is_empty() {
        return Err(ApiError {
            kind: ErrorKind::Business,
            code: v.get("code").and_then(Value::as_i64),
            message: format!(
                "detail: 响应结构异常（疑似平台字段变更或接口漂移，不能当作空笔记处理）：{}。请更新 xhs-cli 版本或提交 issue 附带该提示（无需发送 Cookie）",
                drift.join("；")
            ),
            verify_type: None,
            verify_uuid: None,
        });
    }
    map_note(&v).ok_or_else(|| ApiError {
        kind: ErrorKind::Business,
        code: v.get("code").and_then(|c| c.as_i64()),
        message: err_msg(&v, "detail: 空 note_card"),
        verify_type: None,
        verify_uuid: None,
    })
}
