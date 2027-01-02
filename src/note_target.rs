//! 笔记目标展开：把用户输入的短序号 / URL / 分享文案 / 裸 ID 统一换成真实 `note_id`。
//!
//! **纯本地、只读磁盘、0 网络**（不跟随任何重定向，不发起任何请求）。
//!
//! 判定顺序是唯一规则，绝不回退：
//! 1. 含 `http://` 或 `https://` 子串 → 从该位置截到第一个空白并剥尾部中英文标点 → `parse_note_url` → 裸 ID 校验；
//!    `xhslink.com` 短链不跟随重定向直接 `Err`；`rednote.com` 海外链 `Err`；
//! 2. `note:<id>` 前缀（大小写不敏感）→ 去前缀按裸 ID 校验，强制避开序号歧义；
//! 3. 短序号：`^[1-9][0-9]?$` 且数值 `1..=50` → **只按序号处理**，权威序号 = 数组下标 + 1；
//! 4. 其它纯数字满足裸 ID 规则 → 按普通 note_id；
//! 5. 普通裸 note_id 原样返回，其它非法串 → `Err`。

use std::path::Path;

use crate::api::parse_note_url;
use crate::config::read_cookies;
use crate::token_index::{
    LastSearch, TokenEntry, account_tag_of_cookies, load_index, select_cached_token,
};

/// 展开结果：`note_id` 必填；token / source 仅在输入自带（URL 或序号快照）时给出。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpandedTarget {
    pub note_id: String,
    pub source_token: Option<String>,
    pub source_xsec_source: Option<String>,
}

const DEFAULT_XSEC_SOURCE: &str = "pc_search";
/// 短序号上限（与 `last_search.json` 最多 50 条自洽）。
const MAX_ORDINAL: u32 = 50;

/// 合法的纯 note_id：长度 1..=32 且全部为 ASCII 字母数字。
pub(crate) fn is_valid_bare_note_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= 32 && s.chars().all(|c| c.is_ascii_alphanumeric())
}

/// 找 `http://` 或 `https://` 子串的起始字节下标（大小写不敏感，支持整段 App 分享文案）。
fn find_http_start(raw: &str) -> Option<usize> {
    let lower = raw.to_ascii_lowercase();
    let a = lower.find("https://");
    let b = lower.find("http://");
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (Some(x), None) => Some(x),
        (None, Some(y)) => Some(y),
        (None, None) => None,
    }
}

/// 短序号：恰好 1..=2 位十进制、首位非 0，且数值在 `1..=50`。
fn parse_short_ordinal(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    if bytes.is_empty() || bytes.len() > 2 {
        return None;
    }
    if !bytes.iter().all(|b| b.is_ascii_digit()) || bytes[0] == b'0' {
        return None;
    }
    let value: u32 = s.parse().ok()?;
    if (1..=MAX_ORDINAL).contains(&value) {
        Some(value as usize)
    } else {
        None
    }
}

fn bare(raw: &str, id: &str) -> Result<ExpandedTarget, String> {
    if !is_valid_bare_note_id(id) {
        return Err(format!("非法 note_id（仅允许 1..=32 位 ASCII 字母数字）: {raw:?}"));
    }
    Ok(ExpandedTarget {
        note_id: id.to_string(),
        source_token: None,
        source_xsec_source: None,
    })
}

fn url_host_of(u: &str) -> String {
    u.split_once("://")
        .map(|x| x.1)
        .unwrap_or(u)
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .rsplit('@')
        .next()
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
}

fn expand_url(url: &str) -> Result<ExpandedTarget, String> {
    let host = url_host_of(url);
    if host == "xhslink.com" || host.ends_with(".xhslink.com") {
        return Err(format!(
            "xhslink.com 短链需要联网解析，本命令不跟随重定向，请改用完整笔记 URL 或 note_id: {url}"
        ));
    }
    if host == "rednote.com" || host.ends_with(".rednote.com") {
        return Err(format!("暂不支持 rednote.com 海外链，请改用 xiaohongshu.com 链接或 note_id: {url}"));
    }
    let parsed = parse_note_url(url);
    if !is_valid_bare_note_id(&parsed.note_id) {
        return Err(format!("笔记 URL 中的 note_id 非法: {url}"));
    }
    let token = parsed.xsec_token.trim();
    let source = if parsed.xsec_source.trim().is_empty() {
        DEFAULT_XSEC_SOURCE
    } else {
        parsed.xsec_source.trim()
    };
    Ok(ExpandedTarget {
        note_id: parsed.note_id,
        source_token: if token.is_empty() { None } else { Some(token.to_string()) },
        source_xsec_source: Some(source.to_string()),
    })
}

/// 按短序号展开（纯内存）：权威序号 = `items` 数组下标 + 1（`rank` 字段仅冗余）。
fn expand_ordinal(
    raw: &str,
    ordinal: usize,
    snap_res: &Result<Option<LastSearch>, String>,
    index_map: &std::collections::BTreeMap<String, TokenEntry>,
    current_tag: &str,
) -> Result<ExpandedTarget, String> {
    let snap_opt = match snap_res {
        Ok(s) => s.as_ref(),
        Err(e) => return Err(format!("读取 last_search.json 快照失败: {e}")),
    };
    let Some(snap) = snap_opt else {
        return Err(format!(
            "序号 {raw} 无法展开：本地没有 last_search.json 快照，请先搜索或改用完整 URL / note_id"
        ));
    };
    // fail-closed：无主快照（写入侧已拒，但旧文件/手改文件仍可能存在）永不可展开。
    // 与 `token_index::select_cached_token` 的旧格式兼容策略故意不同，理由见该函数文档。
    if snap.account_tag.trim().is_empty() {
        return Err(format!("序号 {raw} 无法展开：序号缓存缺少账号标识，请重新搜索"));
    }
    if snap.account_tag.trim() != current_tag.trim() {
        return Err(format!(
            "序号 {raw} 无法展开：last_search.json 属于其他账号（快照 tag={:?}，当前 tag={:?}），请重新搜索",
            snap.account_tag, current_tag
        ));
    }
    let Some(item) = snap.items.get(ordinal - 1) else {
        return Err(format!(
            "序号 {raw} 超出范围：last_search.json 只有 {} 条",
            snap.items.len()
        ));
    };
    let id = item.note_id.trim();
    if !is_valid_bare_note_id(id) {
        return Err(format!("序号 {raw} 指向的快照 note_id 非法: {:?}", item.note_id));
    }
    let source = if item.xsec_source.trim().is_empty() {
        DEFAULT_XSEC_SOURCE
    } else {
        item.xsec_source.trim()
    };
    let snapshot_token = item.xsec_token.trim();
    // 命中序号优先用条目自带 token；仅当它为空才回退本地索引（按账号 tag 过滤，并同步采用索引 source）。
    if snapshot_token.is_empty() {
        if let Some((cached_tok, cached_src)) = select_cached_token(index_map, id, current_tag) {
            return Ok(ExpandedTarget {
                note_id: id.to_string(),
                source_token: Some(cached_tok),
                source_xsec_source: Some(cached_src),
            });
        }
        return Ok(ExpandedTarget {
            note_id: id.to_string(),
            source_token: None,
            source_xsec_source: Some(source.to_string()),
        });
    }
    Ok(ExpandedTarget {
        note_id: id.to_string(),
        source_token: Some(snapshot_token.to_string()),
        source_xsec_source: Some(source.to_string()),
    })
}

/// 从 `$XHS_HOME/bin/cookies.json` 推导当前账号 tag；读不到一律空串（由调用方按跨账号规则处理）。
///
/// 这是全仓唯一的 cookie→tag 入口：MCP 预检与 CLI 批量展开都调用本函数，
/// 路径语义统一为 `home_root/bin/cookies.json`。
pub fn current_account_tag(home_root: &Path) -> String {
    match read_cookies(&home_root.join("bin").join("cookies.json")) {
        Ok(cookies) => account_tag_of_cookies(&cookies),
        Err(_) => String::new(),
    }
}

/// 展开用户输入的笔记目标（纯本地 0 网络）。当前账号 tag 从 `home_root/bin/cookies.json` 推导。
pub fn expand_note_target(raw: &str, home_root: &std::path::Path) -> Result<ExpandedTarget, String> {
    let tag = current_account_tag(home_root);
    expand_note_target_with_tag(raw, home_root, &tag)
}

/// 纯内存展开笔记目标（0 网络、0 磁盘读取）：调用方预先读好快照与 token 索引后传入，
/// 供批量序号展开复用同一份快照/索引上下文（Ruling-P4 签名）。
///
/// `snap_res` 为 Err 时，序号分支返回「读取 last_search.json 快照失败」错误；
/// `index_map` 用于快照条目 token 为空时的同账号缓存 token 回退。
pub fn expand_note_target_with_ctx(
    target: &str,
    account_tag: &str,
    snap_res: &Result<Option<crate::token_index::LastSearch>, String>,
    index_map: &std::collections::BTreeMap<String, crate::token_index::TokenEntry>,
) -> Result<ExpandedTarget, String> {
    // ① URL（含整段分享文案）：从 http(s):// 位置截到第一个空白字符，再剥尾部中英文标点。
    if let Some(start) = find_http_start(target) {
        let url = target[start..]
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim_end_matches([',', '.', '!', '?', ';', ')', ']', '，', '。', '！', '？', '；', '）', '】', '》']);
        return expand_url(url);
    }
    let trimmed = target.trim();
    // ② note:<id> 前缀：强制按裸 ID，避开序号歧义。
    if trimmed.len() >= 5 && trimmed.as_bytes()[..5].eq_ignore_ascii_case(b"note:") {
        return bare(target, trimmed[5..].trim());
    }
    // ③ 短序号：只按序号处理，绝不回退成 note_id。
    if let Some(ordinal) = parse_short_ordinal(trimmed) {
        return expand_ordinal(target, ordinal, snap_res, index_map, account_tag);
    }
    // ④⑤ 其它纯数字与普通裸 note_id。
    bare(target, trimmed)
}

/// 与 [`expand_note_target`] 相同，但由调用方显式传入当前账号 tag（CLI 已建好会话时用）。
pub fn expand_note_target_with_tag(
    raw: &str,
    home_root: &std::path::Path,
    current_tag: &str,
) -> Result<ExpandedTarget, String> {
    let snap_res = crate::token_index::read_last_search_checked(home_root);
    let index_map = load_index(home_root);
    expand_note_target_with_ctx(raw, current_tag, &snap_res, &index_map)
}
