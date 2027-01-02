//! 原地编辑（edit）核心：纯函数 payload 合并、参数校验与只读原稿拉取。

use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::error::{ApiError, ErrorKind, exit_code_of, is_risk_or_login_code};
use crate::http::get_creator_api_typed;
use crate::session::Session;

pub const DETAIL_API: &str = "/web_api/sns/capa/postgw/note/detail";
pub const BUSINESS_BIND_API: &str = "/web_api/sns/capa/postgw/note/business_bind";
pub const UPDATE_API: &str = "/web_api/sns/capa/postgw/note/update";

#[derive(Debug, Clone, Default)]
pub struct EditOptions {
    pub title: Option<String>,
    pub text: Option<String>,
    pub topics: Vec<String>,
    pub images: Vec<PathBuf>,
    /// Some(1)=私密(--private), Some(0)=公开(--public), None=不改。
    pub privacy: Option<u8>,
}

fn non_empty_trimmed(v: Option<&Value>) -> Option<String> {
    v.and_then(|x| x.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn check_title(title: &str) -> Result<(), String> {
    let n = title.trim().chars().count();
    if n == 0 {
        return Err("标题不能为空".to_string());
    }
    if n > 20 {
        return Err(format!("标题不能超过 20 个字（当前 {n} 字）"));
    }
    Ok(())
}

fn check_text(text: &str) -> Result<(), String> {
    let n = text.trim().chars().count();
    if n == 0 {
        return Err("正文不能为空（如需保留原正文请勿传 --text）".to_string());
    }
    if n > 1000 {
        return Err(format!("正文不能超过 1000 个字（当前 {n} 字）"));
    }
    Ok(())
}

pub fn validate_edit_opts(opts: &EditOptions) -> Result<(), String> {
    if let Some(t) = &opts.title {
        check_title(t)?;
    }
    if let Some(t) = &opts.text {
        check_text(t)?;
    }
    for img in &opts.images {
        if !img.is_file() {
            return Err(format!("图片路径不存在或不是文件: {}", img.display()));
        }
    }
    Ok(())
}

pub fn parse_note_id_arg(arg: &str) -> Result<String, String> {
    let s = arg.trim();
    if s.is_empty() {
        return Err("笔记链接或 note_id 不能为空".to_string());
    }
    if s.contains("xiaohongshu.com") || s.contains("http") {
        let note_ref = crate::api::parse_note_url(s);
        let id = note_ref.note_id.trim();
        if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric()) || id.chars().count() > 32 {
            return Err(format!("无法从链接中解析合法的 note_id: {arg}"));
        }
        return Ok(id.to_string());
    }
    if s.chars().count() <= 32 && s.chars().all(|c| c.is_ascii_alphanumeric()) {
        Ok(s.to_string())
    } else {
        Err(format!("非法 note_id（仅允许 1..=32 位 ASCII 字母数字）: {arg}"))
    }
}

fn extract_original_id(original: &Value) -> Option<String> {
    non_empty_trimmed(original.get("id"))
        .or_else(|| non_empty_trimmed(original.pointer("/common/note_id")))
        .or_else(|| non_empty_trimmed(original.pointer("/common/id")))
}

fn business_err(code: Option<i64>, detail: impl Into<String>) -> ApiError {
    ApiError {
        kind: ErrorKind::Business,
        code,
        message: detail.into(),
        verify_type: None,
        verify_uuid: None,
    }
}

fn truncate_200(s: &str) -> String {
    s.chars().take(200).collect()
}

fn wrap_bind_business_err(e: &ApiError) -> ApiError {
    ApiError {
        kind: ErrorKind::Business,
        code: e.code,
        message: format!("拉取原稿绑定（business_bind）失败：{}", truncate_200(&e.message)),
        verify_type: None,
        verify_uuid: None,
    }
}

pub async fn fetch_editable_note(session: &mut Session, note_id: &str) -> Result<(Value, Value), ApiError> {
    let detail = get_creator_api_typed(
        session,
        &format!("{DETAIL_API}?note_id={note_id}&source=web&edit_mode=1"),
    )
    .await?;

    // 归属硬校验前置：非本人笔记在 sleep 与第二次 GET 之前立即拒绝。
    let data = detail
        .get("data")
        .filter(|d| !d.is_null() && d.is_object())
        .cloned()
        .ok_or_else(|| {
            business_err(
                detail.get("code").and_then(|c| c.as_i64()),
                "原稿数据不完整（无法确认归属），已拒绝修改",
            )
        })?;
    let orig_id = extract_original_id(&data).ok_or_else(|| {
        business_err(
            detail.get("code").and_then(|c| c.as_i64()),
            "原稿数据不完整（无法确认归属），已拒绝修改",
        )
    })?;
    if orig_id != note_id {
        return Err(business_err(
            detail.get("code").and_then(|c| c.as_i64()),
            format!("非本人笔记或归属不匹配（原稿归属 {orig_id} 与目标 {note_id} 不一致，仅支持修改本人笔记）"),
        ));
    }

    // 测试友好间隔：默认随机 1.5–2.5s；XHS_EDIT_STEP_DELAY_MS 仅供本地测试覆盖毫秒数（设 0 跳过等待）。
    let delay_ms = std::env::var("XHS_EDIT_STEP_DELAY_MS")
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or_else(|| rand::random_range(1500..=2500u64));
    tokio::time::sleep(Duration::from_millis(delay_ms)).await;

    let bind_env = match get_creator_api_typed(session, &format!("{BUSINESS_BIND_API}?note_id={note_id}")).await {
        Ok(v) => v,
        Err(ref e) if is_risk_or_login_code(exit_code_of(e)) => return Err(e.clone()),
        Err(e) => return Err(wrap_bind_business_err(&e)),
    };

    let bind_data = bind_env.get("data").cloned().unwrap_or(Value::Null);
    Ok((data, bind_data))
}

fn normalize_image_item(item: &Value) -> Option<Value> {
    let obj = item.as_object()?;
    let fid = non_empty_trimmed(obj.get("file_id")).or_else(|| non_empty_trimmed(obj.get("fileid")))?;
    let mut out = obj.clone();
    out.remove("fileid");
    out.insert("file_id".to_string(), json!(fid));
    Some(Value::Object(out))
}

fn normalize_image_array(arr: &[Value]) -> Vec<Value> {
    arr.iter().filter_map(normalize_image_item).collect()
}

fn extract_original_images(original: &Value) -> Vec<Value> {
    let candidates = [
        original.get("image_info"),
        original.pointer("/common/image_info"),
        original.get("images_list"),
        original.get("images"),
        original.pointer("/common/images_list"),
        original.pointer("/common/images"),
    ];
    for cand in candidates.into_iter().flatten() {
        if let Some(arr) = cand.as_array() {
            if arr.is_empty() {
                continue;
            }
            return normalize_image_array(arr);
        }
        if let Some(inner) = cand.get("images").and_then(|v| v.as_array()) {
            if inner.is_empty() {
                continue;
            }
            return normalize_image_array(inner);
        }
    }
    Vec::new()
}

fn build_image_info(original: &Value, opts: &EditOptions, uploaded_images: Option<&[Value]>) -> Result<Value, String> {
    let wrap = |list: Vec<Value>| -> Value {
        if let Some(obj) = original.get("image_info").and_then(|v| v.as_object()) {
            let mut m = obj.clone();
            m.insert("images".to_string(), Value::Array(list));
            Value::Object(m)
        } else {
            json!({ "images": list })
        }
    };
    if !opts.images.is_empty() {
        if let Some(list) = uploaded_images {
            if list.is_empty() {
                return Err("PARAM:替换图片列表为空，图文笔记至少保留一张图片".to_string());
            }
            return Ok(wrap(list.to_vec()));
        }
        let placeholders: Vec<Value> = opts.images.iter().map(|p| {
            let dim = std::fs::read(p)
                .ok()
                .and_then(|b| crate::creator::image_size(&b));
            json!({
                "local_path": p.to_string_lossy(),
                "width": dim.map(|d| json!(d.0)).unwrap_or(Value::Null),
                "height": dim.map(|d| json!(d.1)).unwrap_or(Value::Null),
                "file_id": "（--yes 执行时上传后填充）",
            })
        }).collect();
        return Ok(wrap(placeholders));
    }
    let arr = extract_original_images(original);
    if arr.is_empty() {
        return Err("PARAM:image_info.images 为空，图文笔记必须至少保留一张图片".to_string());
    }
    Ok(wrap(arr))
}

fn append_topic_tags(desc: &str, resolved: &[(String, String)], opts_topics: &[String]) -> String {
    let mut out = desc.to_string();
    let mut pairs: Vec<(&str, &str)> = resolved.iter().map(|(id, name)| (id.as_str(), name.as_str())).collect();
    for kw in opts_topics {
        if !resolved.iter().any(|(_, name)| name == kw) {
            pairs.push(("", kw.as_str()));
        }
    }
    for (tag_id, tag_name) in pairs {
        if tag_name.trim().is_empty() { continue; }
        let tag = if !tag_id.trim().is_empty() {
            format!("#{tag_name}[话题]#")
        } else {
            format!("#{tag_name}#")
        };
        if out.contains(&tag) {
            continue;
        }
        if out.trim().is_empty() {
            out = tag;
        } else if out.ends_with(char::is_whitespace) {
            out.push_str(&tag);
        } else {
            out.push(' ');
            out.push_str(&tag);
        }
    }
    out
}

fn default_binds_object() -> Value {
    json!({
        "version": 1,
        "noteId": 0,
        "bizType": 0,
        "noteOrderBind": {},
        "notePostTiming": {"postTime": null},
        "noteCollectionBind": {"id": ""},
        "optionRelationList": []
    })
}

/// 解析 business_bind 接口返回的 data：对象原样透传，null/空数组用默认对象，其余形态报错。
fn resolve_binds_value(binds: &Value) -> Result<Value, String> {
    let parsed: Value = match binds {
        Value::String(s) => serde_json::from_str(s)
            .map_err(|e| format!("business_binds JSON 解析失败: {e}"))?,
        other => other.clone(),
    };
    match parsed {
        Value::Object(obj) => Ok(Value::Object(obj)),
        Value::Null => Ok(default_binds_object()),
        Value::Array(arr) if arr.is_empty() => Ok(default_binds_object()),
        _ => Err("原稿 business_binds 形态异常，拒绝丢弃绑定".to_string()),
    }
}

fn build_privacy_info(
    original: &Value,
    common_src: Option<&Map<String, Value>>,
    opts_privacy: Option<u8>,
) -> Result<Value, String> {
    let obj_from = |v: &Value| v.as_object().cloned();
    let base = common_src.and_then(|c| c.get("privacy_info")).and_then(obj_from)
        .or_else(|| original.get("privacy_info").and_then(obj_from))
        .or_else(|| common_src.and_then(|c| c.get("privacy")).and_then(obj_from))
        .or_else(|| original.get("privacy").and_then(obj_from));
    if let Some(mut obj) = base {
        let has_type = obj.get("type").and_then(|v| v.as_u64()).is_some();
        if has_type || opts_privacy.is_some() {
            if let Some(t) = opts_privacy {
                obj.insert("op_type".to_string(), json!(1));
                obj.insert("type".to_string(), json!(t));
            } else if !obj.contains_key("op_type") {
                obj.insert("op_type".to_string(), json!(1));
            }
            return Ok(Value::Object(obj));
        }
    }
    let numeric = common_src.and_then(|c| c.get("privacy")).and_then(|v| v.as_u64())
        .or_else(|| original.get("privacy").and_then(|v| v.as_u64()))
        .or_else(|| original.pointer("/privacy/type").and_then(|v| v.as_u64()));
    if let Some(n) = numeric {
        let t = opts_privacy.unwrap_or(n as u8);
        return Ok(json!({"type": t, "op_type": 1}));
    }
    if let Some(t) = opts_privacy {
        return Ok(json!({"type": t, "op_type": 1}));
    }
    Err("原稿隐私信息缺失，拒绝猜测可见范围".to_string())
}

pub fn merge_edit_payload(
    target_note_id: &str,
    original: &Value,
    binds: &Value,
    opts: &EditOptions,
    resolved_topic_tags: &[(String, String)],
    uploaded_images: Option<&[Value]>,
) -> Result<Value, String> {
    if let Some(orig_id) = extract_original_id(original) {
        if orig_id != target_note_id {
            return Err(format!("原稿归属 ID ({orig_id}) 与目标 note_id ({target_note_id}) 不一致"));
        }
    }

    let common_src = original.get("common").and_then(|c| c.as_object());
    let pick_str = |key: &str| -> Option<String> {
        common_src.and_then(|c| c.get(key)).and_then(|v| v.as_str()).map(str::to_string)
            .or_else(|| original.get(key).and_then(|v| v.as_str()).map(str::to_string))
    };

    let orig_title = pick_str("title").unwrap_or_default();
    let title = opts.title.clone().unwrap_or(orig_title);
    check_title(&title).map_err(|e| format!("PARAM:{e}"))?;

    let orig_desc = pick_str("desc").unwrap_or_default();
    let mut desc = match &opts.text {
        Some(t) => { check_text(t).map_err(|e| format!("PARAM:{e}"))?; t.clone() }
        None => orig_desc,
    };
    if !opts.topics.is_empty() {
        desc = append_topic_tags(&desc, resolved_topic_tags, &opts.topics);
    }
    if opts.text.is_none() && opts.topics.is_empty() {
        if desc.chars().count() > 1000 {
            return Err(format!("PARAM:正文不能超过 1000 个字（当前 {} 字）", desc.chars().count()));
        }
    } else {
        check_text(&desc).map_err(|e| format!("PARAM:{e}"))?;
    }

    let image_info = build_image_info(original, opts, uploaded_images)?;

    // common 白名单组装：优先原稿 common，否则从扁平 data 提取白名单键
    const COMMON_WHITELIST: &[&str] = &[
        "type", "title", "desc", "ats", "hash_tag", "post_loc", "post_locs",
        "metadata", "source", "business_binds", "biz_relations", "capa_version",
    ];
    let mut common: Map<String, Value> = Map::new();
    if let Some(cs) = common_src {
        for k in COMMON_WHITELIST {
            if let Some(v) = cs.get(*k) {
                common.insert((*k).to_string(), v.clone());
            }
        }
        if let Some(g) = cs.get("goods_info").filter(|v| !v.is_null() && v.as_object().map(|m| !m.is_empty()).unwrap_or(false)) {
            common.insert("goods_info".to_string(), g.clone());
        }
    } else if let Some(obj) = original.as_object() {
        for k in COMMON_WHITELIST {
            if let Some(v) = obj.get(*k) {
                common.insert((*k).to_string(), v.clone());
            }
        }
        if let Some(g) = obj.get("goods_info").filter(|v| !v.is_null() && v.as_object().map(|m| !m.is_empty()).unwrap_or(false)) {
            common.insert("goods_info".to_string(), g.clone());
        }
    }

    common.insert("note_id".to_string(), json!(target_note_id));
    common.insert("type".to_string(), json!(pick_str("type").unwrap_or_else(|| "normal".to_string())));
    common.insert("title".to_string(), json!(title));
    common.insert("desc".to_string(), json!(desc));
    let privacy_info = build_privacy_info(original, common_src, opts.privacy)?;
    common.insert("privacy_info".to_string(), privacy_info);
    common.remove("privacy");

    let base_hash_tag: Vec<Value> = common_src
        .and_then(|c| c.get("hash_tag"))
        .or_else(|| original.get("hash_tag"))
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let mut hash_tag = base_hash_tag;
    for (id, name) in resolved_topic_tags {
        let id = id.trim();
        if id.is_empty() {
            continue;
        }
        let exists = hash_tag.iter().any(|item| item.get("id").and_then(|v| v.as_str()) == Some(id));
        if !exists {
            hash_tag.push(json!({"id": id, "name": name, "type": "topic"}));
        }
    }
    common.insert("hash_tag".to_string(), Value::Array(hash_tag));

    let binds_value = resolve_binds_value(binds)?;
    let business_binds_str = binds_value.to_string();
    common.insert("business_binds".to_string(), json!(business_binds_str));

    // post_loc 非非空对象时移除，防平台 -9059 参数错误
    let post_loc_ok = common.get("post_loc").map(|v| v.as_object().map(|m| !m.is_empty()).unwrap_or(false)).unwrap_or(false);
    if !post_loc_ok {
        common.remove("post_loc");
    }

    let video_info = original
        .get("video_info")
        .or_else(|| common_src.and_then(|c| c.get("video_info")))
        .cloned()
        .unwrap_or(Value::Null);

    let mut out: Map<String, Value> = Map::new();
    out.insert("common".to_string(), Value::Object(common));
    out.insert("image_info".to_string(), image_info);
    out.insert("video_info".to_string(), video_info);
    Ok(Value::Object(out))
}


// ---- Task 6: CLI 编排（cmd_edit / cmd_edit_status） ----

use crate::creator::{risk_warning, search_topic_name, upload_one_image};
use crate::http::put_api_typed;
use crate::session::{bootstrap_typed, build_session};

fn step_delay() -> Duration {
    let ms = std::env::var("XHS_EDIT_STEP_DELAY_MS")
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or_else(|| rand::random_range(1500..=2500u64));
    Duration::from_millis(ms)
}

fn edit_out_json(v: &Value) {
    match serde_json::to_string(v) {
        Ok(s) => println!("{s}"),
        Err(e) => println!("{{\"ok\":false,\"action\":\"edit\",\"msg\":\"JSON 序列化失败: {e}\"}}"),
    }
}

/// 区分参数类错误（PARAM: 前缀 → 退出码 2）与运行期合并错误（→ 退出码 1）。
fn split_param_err(msg: &str) -> (i32, &str) {
    match msg.strip_prefix("PARAM:") {
        Some(rest) => (2, rest),
        None => (1, msg),
    }
}

fn edit_fail(action: &str, note_id: &str, code: i32, msg: impl Into<String>) -> i32 {
    edit_out_json(&json!({
        "ok": false,
        "action": action,
        "note_id": note_id,
        "code": code,
        "msg": msg.into(),
    }));
    code
}

fn edit_api_err(action: &str, note_id: &str, e: &ApiError) -> i32 {
    let code = exit_code_of(e);
    let mut v = json!({
        "ok": false,
        "action": action,
        "note_id": note_id,
        "code": code,
        "msg": e.message,
    });
    if let Some(vt) = &e.verify_type {
        v["verify_type"] = json!(vt);
    }
    if let Some(vu) = &e.verify_uuid {
        v["verify_uuid"] = json!(vu);
    }
    edit_out_json(&v);
    code
}

fn orig_str(orig: &Value, key: &str) -> String {
    orig.pointer(&format!("/common/{key}"))
        .and_then(|v| v.as_str())
        .or_else(|| orig.get(key).and_then(|v| v.as_str()))
        .unwrap_or("")
        .to_string()
}

/// 原稿隐私 type：依次查 /privacy/type、/common/privacy_info/type、/privacy_info/type、数值 privacy；缺失返回 None（不默认 0）。
fn orig_privacy(orig: &Value) -> Option<u64> {
    orig.pointer("/privacy/type")
        .and_then(|v| v.as_u64())
        .or_else(|| orig.pointer("/common/privacy_info/type").and_then(|v| v.as_u64()))
        .or_else(|| orig.pointer("/privacy_info/type").and_then(|v| v.as_u64()))
        .or_else(|| orig.pointer("/common/privacy").and_then(|v| v.as_u64()))
        .or_else(|| orig.get("privacy").and_then(|v| v.as_u64()))
}

fn orig_images(orig: &Value) -> Vec<Value> {
    extract_original_images(orig)
}

fn readback_summary_of(orig: &Value) -> Value {
    let desc: String = orig_str(orig, "desc").chars().take(80).collect();
    json!({
        "title": orig_str(orig, "title"),
        "desc_excerpt": desc,
        "image_count": orig_images(orig).len(),
        "privacy_type": orig_privacy(orig).map(|n| json!(n)).unwrap_or(Value::Null),
    })
}

/// 平台回读会把正文中的连续换行折叠为单个换行（含 \r\n 先归一为 \n）。
fn collapse_newlines(s: &str) -> String {
    let normalized = s.replace("\r\n", "\n").replace('\r', "\n");
    let mut out = String::with_capacity(normalized.len());
    let mut prev_nl = false;
    for ch in normalized.chars() {
        if ch == '\n' {
            if !prev_nl {
                out.push(ch);
            }
            prev_nl = true;
        } else {
            out.push(ch);
            prev_nl = false;
        }
    }
    out
}

async fn resolve_edit_topics(session: &mut Session, topics: &[String], warnings: &mut Vec<String>) -> Result<Vec<(String, String)>, ApiError> {
    let mut out = Vec::with_capacity(topics.len());
    for kw in topics {
        match search_topic_name(session, kw).await {
            Ok(Some(info)) => {
                out.push((info.id, if info.name.is_empty() { kw.clone() } else { info.name }));
            }
            Ok(None) => {
                warnings.push(format!("话题「{kw}」未解析到平台话题 ID，仅作为普通文本标签 #{kw}# 写入正文，不绑定平台话题"));
                out.push((String::new(), kw.clone()));
            }
            Err(e) => {
                let code = exit_code_of(&e);
                if is_risk_or_login_code(code) {
                    return Err(e);
                }
                warnings.push(format!("话题「{kw}」解析失败（{}），仅作为普通文本标签 #{kw}# 写入正文，不绑定平台话题", e.message));
                out.push((String::new(), kw.clone()));
            }
        }
    }
    Ok(out)
}

pub async fn cmd_edit(env: Option<&str>, note_arg: &str, opts: EditOptions, yes: bool, json: bool) -> i32 {
    let _ = json; // 无论是否 --json，统一向 stdout 输出单行 JSON 便于脚本解析
    let action = "edit";
    let note_id = match parse_note_id_arg(note_arg) {
        Ok(id) => id,
        Err(msg) => return edit_fail(action, note_arg, 2, msg),
    };
    if opts.title.is_none() && opts.text.is_none() && opts.topics.is_empty() && opts.images.is_empty() && opts.privacy.is_none() {
        return edit_fail(action, &note_id, 2, "至少需要传入一个修改项（--title / --text / --topic / --img / --private / --public）");
    }
    if let Err(msg) = validate_edit_opts(&opts) {
        return edit_fail(action, &note_id, 2, msg);
    }

    let mut session = match build_session(env) {
        Ok(s) => s,
        Err(msg) => return edit_fail(action, &note_id, 1, msg),
    };
    if let Err(e) = bootstrap_typed(&mut session).await {
        return edit_api_err(action, &note_id, &e);
    }

    if !yes {
        // dry-run：只读原稿，绝不 permit、上传或 PUT
        let (orig, binds) = match fetch_editable_note(&mut session, &note_id).await {
            Ok(v) => v,
            Err(e) => return edit_api_err(action, &note_id, &e),
        };
        let mut warnings = Vec::new();
        let resolved_tags = if opts.topics.is_empty() {
            Vec::new()
        } else {
            match resolve_edit_topics(&mut session, &opts.topics, &mut warnings).await {
                Ok(t) => t,
                Err(e) => return edit_api_err(action, &note_id, &e),
            }
        };
        let payload = match merge_edit_payload(&note_id, &orig, &binds, &opts, &resolved_tags, None) {
            Ok(p) => p,
            Err(msg) => {
                let (code, text) = split_param_err(&msg);
                return edit_fail(action, &note_id, code, text);
            }
        };
        for p in &opts.images {
            let dim = std::fs::read(p).ok().and_then(|b| crate::creator::image_size(&b));
            if dim.is_none() {
                warnings.push(format!("图片 {} 无法解析尺寸或格式，预览宽高为 null", p.display()));
            }
        }

        let mut changes: Vec<&str> = Vec::new();
        if opts.title.is_some() { changes.push("title"); }
        if opts.text.is_some() { changes.push("desc"); }
        if !opts.topics.is_empty() { changes.push("topics"); }
        if !opts.images.is_empty() { changes.push("image_info"); }
        if opts.privacy.is_some() { changes.push("privacy_type"); }

        let new_desc_for_risk = payload.pointer("/common/desc").and_then(|v| v.as_str()).unwrap_or("");
        let warn = risk_warning(new_desc_for_risk).or_else(|| risk_warning(&orig_str(&orig, "title")));
        let before_desc: String = orig_str(&orig, "desc").chars().take(80).collect();

        edit_out_json(&json!({
            "ok": true,
            "dry_run": true,
            "action": "edit",
            "note_id": note_id,
            "method": "PUT",
            "endpoint": UPDATE_API,
            "changes": changes,
            "before": {
                "title": orig_str(&orig, "title"),
                "desc_excerpt": before_desc,
                "image_count": orig_images(&orig).len(),
                "privacy_type": orig_privacy(&orig),
            },
            "after_preview": payload,
            "warning": warn,
            "warnings": warnings,
            "msg": "仅拉取了本人原稿用于预览，未上传图片、未修改笔记；确认无误后加 --yes 实发",
        }));
        return 0;
    }

    // --yes 严格顺序
    // 步 1：bootstrap 已完成（user/me 验登录并拿到 user_id），步间延时
    tokio::time::sleep(step_delay()).await;

    // 步 2：重新拉最新本人原稿和 binds
    let (orig, binds) = match fetch_editable_note(&mut session, &note_id).await {
        Ok(v) => v,
        Err(e) => return edit_api_err(action, &note_id, &e),
    };
    tokio::time::sleep(step_delay()).await;

    // 步 3：话题解析 + 仅当传了 --img 时逐张上传，任一失败立即退出绝不 PUT
    let mut warnings = Vec::new();
    let resolved_tags = if opts.topics.is_empty() {
        Vec::new()
    } else {
        match resolve_edit_topics(&mut session, &opts.topics, &mut warnings).await {
            Ok(t) => t,
            Err(e) => return edit_api_err(action, &note_id, &e),
        }
    };
    // 参数类校验（标题/正文长度、隐私、binds、image_info 占位）前置到上传前，0 上传 0 PUT
    if let Err(msg) = merge_edit_payload(&note_id, &orig, &binds, &opts, &resolved_tags, None) {
        let (code, text) = split_param_err(&msg);
        return edit_fail(action, &note_id, code, text);
    }
    let mut uploaded_images: Vec<Value> = Vec::new();
    if !opts.images.is_empty() {
        for (idx, path) in opts.images.iter().enumerate() {
            if idx > 0 {
                tokio::time::sleep(step_delay()).await;
            }
            match upload_one_image(&mut session, path).await {
                Ok(u) => {
                    uploaded_images.push(json!({"file_id": u.file_id, "width": u.width, "height": u.height}));
                }
                Err(e) => {
                    return edit_api_err(action, &note_id, &e);
                }
            }
        }
    }
    tokio::time::sleep(step_delay()).await;

    // 步 4：本地合并并硬校验，失败绝不 PUT
    let uploaded_opt = if opts.images.is_empty() { None } else { Some(uploaded_images.as_slice()) };
    let payload = match merge_edit_payload(&note_id, &orig, &binds, &opts, &resolved_tags, uploaded_opt) {
        Ok(p) => p,
        Err(msg) => {
            let (code, text) = split_param_err(&msg);
            return edit_fail(action, &note_id, code, text);
        }
    };
    let title_ok = payload.pointer("/common/title").and_then(|v| v.as_str())
        .map(|t| { let n = t.trim().chars().count(); n > 0 && n <= 20 })
        .unwrap_or(false);
    let desc_ok = payload.pointer("/common/desc").and_then(|v| v.as_str())
        .map(|d| d.chars().count() <= 1000)
        .unwrap_or(false);
    let note_ok = payload.pointer("/common/note_id").and_then(|v| v.as_str()) == Some(note_id.as_str());
    let imgs_ok = payload
        .get("image_info")
        .and_then(|v| v.get("images"))
        .and_then(|v| v.as_array())
        .map(|a| !a.is_empty())
        .unwrap_or(false);
    if !(note_ok && title_ok && desc_ok && imgs_ok) {
        return edit_fail(action, &note_id, 1, "合并后的编辑 payload 未通过本地硬校验（note_id/title/desc/image_info），拒绝发送 PUT");
    }

    // 步 5：PUT 恰一次，绝不自动重发
    let put_body = payload.to_string();
    let sub_title = payload.pointer("/common/title").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    let sub_desc = payload.pointer("/common/desc").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let sub_privacy_type = payload.pointer("/common/privacy_info/type").and_then(|v| v.as_u64());
    let sub_image_count = payload.pointer("/image_info/images").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0);
    match put_api_typed(&mut session, UPDATE_API, &put_body).await {
        Ok(v) => {
            let wait = if std::env::var("XHS_EDIT_STEP_DELAY_MS").is_ok() {
                step_delay()
            } else {
                Duration::from_millis(2000).max(step_delay())
            };
            tokio::time::sleep(wait).await;
            let readback = get_creator_api_typed(&mut session, &format!("{DETAIL_API}?note_id={note_id}&source=web&edit_mode=1")).await;
            let (verified, mismatches, summary): (bool, Vec<&'static str>, Value) = match readback {
                Ok(rb) => {
                    match rb.get("data").filter(|d| d.is_object()) {
                        Some(rob) => {
                            let mut mismatches: Vec<&'static str> = Vec::new();
                            if orig_str(rob, "title").trim() != sub_title {
                                mismatches.push("title");
                            }
                            if collapse_newlines(&orig_str(rob, "desc")).trim() != collapse_newlines(&sub_desc).trim() {
                                mismatches.push("desc");
                            }
                            if orig_privacy(rob) != sub_privacy_type {
                                mismatches.push("privacy");
                            }
                            if orig_images(rob).len() != sub_image_count {
                                mismatches.push("images");
                            }
                            let rb_hash_ids: Vec<String> = rob
                                .pointer("/common/hash_tag")
                                .or_else(|| rob.get("hash_tag"))
                                .and_then(|v| v.as_array())
                                .map(|arr| arr.iter().filter_map(|it| it.get("id").and_then(|v| v.as_str()).map(str::to_string)).collect())
                                .unwrap_or_default();
                            let tag_missing = resolved_tags.iter().any(|(id, _)| {
                                let id = id.trim();
                                !id.is_empty() && !rb_hash_ids.iter().any(|x| x == id)
                            });
                            if tag_missing {
                                mismatches.push("hash_tag");
                            }
                            (mismatches.is_empty(), mismatches, readback_summary_of(rob))
                        }
                        None => (false, vec!["readback"], Value::Null),
                    }
                }
                Err(_) => (false, vec!["readback"], Value::Null),
            };
            let msg = if verified {
                "笔记已原地更新并回读确认"
            } else {
                "平台编辑已提交，但部分字段尚未回读确认（见 mismatches），可能仍在审核刷新中，请勿重复提交"
            };
            let mut out = json!({
                "ok": true,
                "action": "edit",
                "note_id": note_id,
                "verified": verified,
                "mismatches": mismatches,
                "result": v,
                "readback_summary": summary,
                "msg": msg,
            });
            if !warnings.is_empty() {
                out["warnings"] = json!(warnings);
            }
            edit_out_json(&out);
            0
        }
        Err(e) => {
            if e.message.starts_with("UNCERTAIN_PUT:") {
                edit_out_json(&json!({
                    "ok": false,
                    "action": action,
                    "note_id": note_id,
                    "uncertain": true,
                    "msg": "编辑请求已发出但响应不确定（网络中断/非JSON响应/网关5xx），平台可能已生效。请勿直接重跑 edit，请先用只读命令核对：xhs-cli edit-status <note_id>",
                    "detail": e.message,
                }));
                1
            } else {
                edit_api_err(action, &note_id, &e)
            }
        }
    }
}

pub async fn cmd_edit_status(env: Option<&str>, note_arg: &str, json: bool) -> i32 {
    let _ = json;
    let action = "edit-status";
    let note_id = match parse_note_id_arg(note_arg) {
        Ok(id) => id,
        Err(msg) => return edit_fail(action, note_arg, 2, msg),
    };
    let mut session = match build_session(env) {
        Ok(s) => s,
        Err(msg) => return edit_fail(action, &note_id, 1, msg),
    };
    if let Err(e) = bootstrap_typed(&mut session).await {
        return edit_api_err(action, &note_id, &e);
    }
    let (orig, _) = match fetch_editable_note(&mut session, &note_id).await {
        Ok(v) => v,
        Err(e) => return edit_api_err(action, &note_id, &e),
    };
    let desc_full = orig_str(&orig, "desc");
    let desc_excerpt: String = desc_full.chars().take(80).collect();
    let updated_at = orig.get("last_update_time").or_else(|| orig.get("time"))
        .or_else(|| orig.pointer("/common/last_update_time"))
        .or_else(|| orig.pointer("/common/time"))
        .cloned()
        .unwrap_or(Value::Null);
    edit_out_json(&json!({
        "ok": true,
        "action": "edit-status",
        "note_id": note_id,
        "title": orig_str(&orig, "title"),
        "desc_excerpt": desc_excerpt,
        "image_count": orig_images(&orig).len(),
        "privacy_type": orig_privacy(&orig),
        "updated_at": updated_at,
    }));
    0
}
