//! API 字段漂移检测（纯函数：0 网络 / 0 IO / 0 随机，只用 `serde_json::Value`）。
//!
//! 平台前端每次发版都可能微调 `note_card` / `data.items` 包装结构，且**同样返回 `200 OK` + `success: true`**，
//! 于是「字段改名」会被上层误当成「零结果 / 空笔记 / 笔记已删」静默返回。本模块只做结构键名层面的判定：
//!
//! - 一律用 `Object::contains_key` 判**键名是否存在**（值是空串 / 0 / null 都算存在，属正常业务空值，不是漂移）；
//! - 只输出**键名**、绝不输出键对应的值（零泄密）；
//! - 业务错误信封（`code` 非零整数或 `success` 显式 `false`）直接返回空，不叠加漂移噪音。

use serde_json::{Map, Value};

/// `safe_keys` 最多列出的键名个数。
const SAFE_KEYS_LIMIT: usize = 12;

/// 收集对象键名，排序后取前 `SAFE_KEYS_LIMIT` 个并用逗号拼接；**绝不输出键对应的值**。
fn safe_keys(obj: &Map<String, Value>) -> String {
    let mut keys: Vec<&str> = obj.keys().map(String::as_str).collect();
    keys.sort_unstable();
    keys.truncate(SAFE_KEYS_LIMIT);
    keys.join(", ")
}

/// 服务端明确报错的信封（风控 / 登录失效 / 业务错误已由 `classify_response` 处理）：不判漂移。
fn is_server_error_envelope(v: &Value) -> bool {
    let code_nonzero = v
        .get("code")
        .and_then(Value::as_i64)
        .is_some_and(|c| c != 0);
    let success_false = v.get("success").and_then(Value::as_bool) == Some(false);
    code_nonzero || success_false
}

/// 取对象里 `key` 对应的非空对象；缺失、不是对象或空对象 {} 均返回 None。
fn non_empty_object_in<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
) -> Option<&'a Map<String, Value>> {
    obj.get(key).and_then(Value::as_object).filter(|o| !o.is_empty())
}

/// 取 `v[key]` 的非空对象；缺失、不是对象或空对象 {} 均返回 None。
fn non_empty_object<'a>(v: &'a Value, key: &str) -> Option<&'a Map<String, Value>> {
    non_empty_object_in(v.as_object()?, key)
}

/// 取 `data.items` 数组的第一个元素（须为对象）；items 缺失/非数组/空数组或首元素非对象均返回 None。
fn first_item_object<'a>(data: &'a Map<String, Value>) -> Option<&'a Map<String, Value>> {
    data.get("items")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(Value::as_object)
}

/// 详情（feed）响应结构漂移检测。返回非空 `Vec` 即表示存在疑似结构漂移信号。
pub fn detect_feed_drift(v: &Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if is_server_error_envelope(v) {
        return out;
    }
    // data 不存在或为空对象 {} → 交回原有 map_note 返回 None 的报错路径（不报漂移）。
    let Some(data) = non_empty_object(v, "data") else {
        return out;
    };
    if !data.contains_key("items") {
        out.push(format!(
            "data 对象缺少 items 键（当前存在的顶层键名：{}）",
            safe_keys(data)
        ));
        return out;
    }
    // items 不是非空数组、或 items[0] 不是对象 → 不报（保持原有 map_note 行为）。
    let Some(first) = first_item_object(data) else {
        return out;
    };
    // items[0] 是空对象 {} → 不报漂移（保 tests/api_test.rs 的 map_note 返回 None 口径）。
    if first.is_empty() {
        return out;
    }
    let Some(card) = non_empty_object_in(first, "note_card") else {
        out.push("items[0] 缺少非空 note_card 对象（可能已改名为其它字段）".to_string());
        return out;
    };
    const CORE_KEYS: [&str; 4] = ["title", "desc", "image_list", "interact_info"];
    if !CORE_KEYS.iter().any(|k| card.contains_key(*k)) {
        out.push(
            "note_card 中 title/desc/image_list/interact_info 键名均不存在，疑似核心字段改名"
                .to_string(),
        );
    }
    out
}

/// 搜索响应结构漂移检测。返回非空 `Vec` 即表示存在疑似结构漂移信号。
pub fn detect_search_drift(v: &Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if is_server_error_envelope(v) {
        return out;
    }
    let Some(data) = non_empty_object(v, "data") else {
        return out;
    };
    if !data.contains_key("items") {
        out.push(format!(
            "搜索响应 data 缺少 items 键（当前顶层键名：{}）",
            safe_keys(data)
        ));
        return out;
    }
    let Some(items) = data.get("items").and_then(Value::as_array) else {
        return out;
    };
    // data.items 存在且是空数组 → 正常零结果，绝不判漂移（零结果退码 4 与 suggests 逻辑完全不变）。
    // 长度 < 4 → 样本量太小，不强行判比例。
    if items.len() < 4 {
        return out;
    }
    let valid = items
        .iter()
        .filter_map(Value::as_object)
        .filter(|obj| {
            let has_id = obj
                .get("id")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty());
            let has_card = obj
                .get("note_card")
                .and_then(Value::as_object)
                .is_some_and(|c| !c.is_empty());
            has_id || has_card
        })
        .count();
    if valid * 2 < items.len() {
        out.push(
            "搜索 items 中超过半数元素缺少 id 与 note_card（疑似搜索结果字段包装变更）".to_string(),
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn safe_keys_is_sorted_and_bounded() {
        let mut m = Map::new();
        for i in 0..20 {
            m.insert(format!("k{i:02}"), Value::String(format!("v{i}")));
        }
        let listed = safe_keys(&m);
        assert_eq!(listed.split(", ").count(), SAFE_KEYS_LIMIT);
        assert!(listed.starts_with("k00, k01"));
        assert!(!listed.contains("v0"), "不得输出值: {listed}");
    }

    #[test]
    fn server_error_envelope_short_circuits() {
        assert!(is_server_error_envelope(&json!({"code": 1})));
        assert!(is_server_error_envelope(
            &json!({"code": 0, "success": false})
        ));
        assert!(!is_server_error_envelope(
            &json!({"code": 0, "success": true})
        ));
        assert!(!is_server_error_envelope(&json!({"success": true})));
        // code 是字符串时不算「非零整数」
        assert!(!is_server_error_envelope(&json!({"code": "1"})));
    }
}
