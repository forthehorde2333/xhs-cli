//! 本地 xsec_token 轻量索引（$XHS_HOME/bin/xsec_index.json）。
//!
//! 只缓存搜索或显式笔记 URL 带来的非空 xsec_token；文件缺失或损坏一律按空表处理，
//! 绝不 panic 或阻断主流程；最多保留按更新时间最新的 500 条。写入采用跨进程锁文件互斥与原子替换。
//!
//! Task 7 追加：`last_search.json` 序号快照（最多 50 条）、账号 tag 隔离、
//! 统一原子写（临时文件 + rename，任何失败分支都清理自己的临时文件）与旧签名的兄弟函数。

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};
use std::fs::FileTimes;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};

use crate::api::SearchRow;
use crate::config::CookiePair;
use crate::session::Session;

const MAX_ENTRIES: usize = 500;
const INDEX_SOURCE: &str = "pc_search";
/// `last_search.json` 最多保留的条目数（与短序号 `1..=50` 自洽）；不截断 `xsec_index.json`。
const LAST_SEARCH_MAX_ITEMS: usize = 50;
const STALE_LOCK_MS: u64 = 3_000;
const LOCK_TIMEOUT_MS: u64 = 3_500;
const LOCK_POLL_MS: u64 = 50;
static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenEntry {
    pub xsec_token: String,
    pub source: String,
    pub updated_at_ms: i64,
    /// 写入时的账号 tag（`web_session` 哈希前 8 位小写十六进制）；旧文件缺省为空串。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub account_tag: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct TokenIndexFile {
    #[serde(default)]
    notes: BTreeMap<String, TokenEntry>,
}

fn index_path(home_root: &Path) -> PathBuf {
    home_root.join("bin").join("xsec_index.json")
}

/// `last_search.json` 快照里的一行（权威序号 = 数组下标 + 1，`rank` 仅作可读冗余）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastSearchItem {
    #[serde(default)]
    pub rank: i64,
    #[serde(default)]
    pub note_id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub xsec_token: String,
    #[serde(default)]
    pub xsec_source: String,
}

/// `last_search.json` 顶层结构：最近一次搜索的最终展示列表快照。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastSearch {
    #[serde(default)]
    pub updated_at_ms: i64,
    #[serde(default)]
    pub query: String,
    #[serde(default)]
    pub account_tag: String,
    #[serde(default)]
    pub items: Vec<LastSearchItem>,
}

pub fn last_search_path(home_root: &Path) -> PathBuf {
    home_root.join("bin").join("last_search.json")
}

/// 区分「快照不存在」与「读取/解析失败」：NotFound 返回 `Ok(None)`，其它 IO 或 JSON 解析失败返回 `Err`。
pub fn read_last_search_checked(home_root: &Path) -> Result<Option<LastSearch>, String> {
    let path = last_search_path(home_root);
    for attempt in 0..=5 {
        match std::fs::read_to_string(&path) {
            Ok(text) => {
                return serde_json::from_str::<LastSearch>(&text)
                    .map(Some)
                    .map_err(|e| format!("解析 last_search.json 快照失败: {e}"));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                let retriable = matches!(e.raw_os_error(), Some(32) | Some(5));
                if retriable && attempt < 5 {
                    std::thread::sleep(Duration::from_millis(20));
                    continue;
                }
                return Err(format!("读取 last_search.json 快照失败: {e}"));
            }
        }
    }
    Err("读取 last_search.json 快照失败: 重试耗尽".to_string())
}

/// 读快照；文件缺失或损坏一律 `None`（绝不 panic）。
pub fn read_last_search(home_root: &Path) -> Option<LastSearch> {
    read_last_search_checked(home_root).ok().flatten()
}

/// 原子写字节切片：先写 `{文件名}.{pid}.{seq}.tmp` 并 `sync_all`，再 `rename` 覆盖目标。
/// `rename` 遇 Windows 共享冲突/拒绝访问（os error 32/5）最多重试 5 次、每次间隔 20ms；
/// 任何失败分支都在返回前尽力删除**自己**创建的临时文件。
pub(crate) fn write_bytes_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "tmp".to_string());
    let tmp = path.with_file_name(format!("{name}.{}.{seq}.tmp", std::process::id()));
    let mut file = match std::fs::File::create(&tmp) {
        Ok(f) => f,
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("写 {} 失败: {e}", tmp.display()));
        }
    };
    if let Err(e) = file.write_all(bytes) {
        drop(file);
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("写 {} 失败: {e}", tmp.display()));
    }
    if let Err(e) = file.sync_all() {
        drop(file);
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("写 {} 失败: {e}", tmp.display()));
    }
    drop(file);
    for attempt in 0..=5 {
        match std::fs::rename(&tmp, path) {
            Ok(()) => return Ok(()),
            Err(e) => {
                let retriable = matches!(e.raw_os_error(), Some(32) | Some(5));
                if retriable && attempt < 5 {
                    std::thread::sleep(Duration::from_millis(20));
                    continue;
                }
                let _ = std::fs::remove_file(&tmp);
                return Err(format!("替换 {} 失败: {e}", path.display()));
            }
        }
    }
    let _ = std::fs::remove_file(&tmp);
    Err(format!("替换 {} 失败: 原子重命名重试耗尽", path.display()))
}

fn atomic_write(path: &Path, payload: &str) -> Result<(), String> {
    write_bytes_atomic(path, payload.as_bytes())
}

fn write_last_search_file(home_root: &Path, snap: &LastSearch) -> Result<(), String> {
    let payload = serde_json::to_string(snap)
        .map_err(|e| format!("序列化 last_search.json 失败: {e}"))?;
    atomic_write(&last_search_path(home_root), &payload)
}

struct IndexLockGuard {
    path: PathBuf,
    token: String,
    stop_heartbeat: Arc<AtomicBool>,
    heartbeat: Option<std::thread::JoinHandle<()>>,
}

/// 构造持锁守卫并启动心跳线程：每 300ms 校验锁仍属自己后刷新 mtime，防止慢盘 sync_all 期间被误判 stale。
fn make_lock_guard(path: PathBuf, token: String) -> IndexLockGuard {
    let stop_heartbeat = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::clone(&stop_heartbeat);
    let hb_path = path.clone();
    let hb_token = token.clone();
    let handle = std::thread::spawn(move || {
        while !stop_flag.load(Ordering::Relaxed) {
            let owns_lock = std::fs::read_to_string(&hb_path)
                .map(|s| s.trim() == hb_token)
                .unwrap_or(false);
            if !owns_lock {
                break;
            }
            if let Ok(f) = std::fs::OpenOptions::new().write(true).open(&hb_path) {
                let _ = f.set_times(FileTimes::new().set_modified(SystemTime::now()));
            } else {
                break;
            }
            std::thread::park_timeout(Duration::from_millis(300));
        }
    });
    IndexLockGuard {
        path,
        token,
        stop_heartbeat,
        heartbeat: Some(handle),
    }
}

impl Drop for IndexLockGuard {
    fn drop(&mut self) {
        self.stop_heartbeat.store(true, Ordering::Relaxed);
        if let Some(handle) = self.heartbeat.take() {
            handle.thread().unpark();
            let _ = handle.join();
        }
        if let Ok(cur) = std::fs::read_to_string(&self.path)
            && cur.trim() == self.token
        {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn lock_owner_token() -> String {
    format!("{}-{}", std::process::id(), crate::api::uuid_v4())
}

fn is_stale_lock(path: &Path) -> bool {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .map(|elapsed| elapsed.as_millis() >= STALE_LOCK_MS as u128)
        .unwrap_or(false)
}

/// 获取写锁：最多等约 3.5s，锁文件超过 3s 视为陈旧锁清理；写入属主 token，Drop 仅删自己的锁。
fn acquire_index_lock(home_root: &Path) -> Result<IndexLockGuard, String> {
    let bin_dir = home_root.join("bin");
    std::fs::create_dir_all(&bin_dir).map_err(|e| format!("创建 {} 失败: {e}", bin_dir.display()))?;
    let lock_path = bin_dir.join("xsec_index.lock");
    let token = lock_owner_token();
    let start = Instant::now();
    loop {
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&lock_path) {
            Ok(mut f) => {
                use std::io::Write;
                let _ = f.write_all(token.as_bytes());
                let _ = f.sync_data();
                drop(f);
                return Ok(make_lock_guard(lock_path, token));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if is_stale_lock(&lock_path) {
                    let _ = std::fs::remove_file(&lock_path);
                    continue;
                }
                if start.elapsed() >= Duration::from_millis(LOCK_TIMEOUT_MS) {
                    // 超时前最后再做一次陈旧锁检查与清理重试。
                    if is_stale_lock(&lock_path) {
                        let _ = std::fs::remove_file(&lock_path);
                        if let Ok(mut f) = std::fs::OpenOptions::new().write(true).create_new(true).open(&lock_path) {
                            use std::io::Write;
                            let _ = f.write_all(token.as_bytes());
                            let _ = f.sync_data();
                            drop(f);
                            return Ok(make_lock_guard(lock_path, token));
                        }
                    }
                    return Err("更新 xsec_token 索引超时（锁被占用）".to_string());
                }
                std::thread::sleep(Duration::from_millis(LOCK_POLL_MS));
            }
            Err(e) => return Err(format!("创建索引锁文件失败: {e}")),
        }
    }
}

pub fn load_index(home_root: &Path) -> BTreeMap<String, TokenEntry> {
    let Ok(text) = std::fs::read_to_string(index_path(home_root)) else {
        return BTreeMap::new();
    };
    serde_json::from_str::<TokenIndexFile>(&text)
        .map(|f| f.notes)
        .unwrap_or_default()
}

fn write_index_locked(home_root: &Path, notes: &BTreeMap<String, TokenEntry>) -> Result<(), String> {
    let mut entries: Vec<(&String, &TokenEntry)> = notes
        .iter()
        .filter(|(id, entry)| !id.trim().is_empty() && !entry.xsec_token.trim().is_empty())
        .collect();
    entries.sort_by(|a, b| b.1.updated_at_ms.cmp(&a.1.updated_at_ms).then_with(|| a.0.cmp(b.0)));
    entries.truncate(MAX_ENTRIES);
    let out_map: BTreeMap<String, TokenEntry> = entries
        .into_iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let payload = serde_json::to_string(&TokenIndexFile { notes: out_map })
        .map_err(|e| format!("序列化 token 索引失败: {e}"))?;
    atomic_write(&index_path(home_root), &payload)
}

/// 把一批搜索结果行的非空 token 合并进索引表（调用方必须已持锁）。
fn merge_rows(
    map: &mut BTreeMap<String, TokenEntry>,
    rows: &[SearchRow],
    account_tag: &str,
    source: &str,
    now: i64,
) {
    for (offset, row) in rows.iter().enumerate() {
        let id = row.id.trim();
        let token = row.share.trim();
        if id.is_empty() || token.is_empty() {
            continue;
        }
        let source = if source.trim().is_empty() { INDEX_SOURCE } else { source.trim() };
        map.insert(
            id.to_string(),
            TokenEntry {
                xsec_token: token.to_string(),
                source: source.to_string(),
                updated_at_ms: now + offset as i64,
                account_tag: account_tag.to_string(),
            },
        );
    }
}

/// 合并搜索结果里的非空 xsec_token 到索引并原子写回（带账号 tag 与 source）。
pub fn save_search_tokens_for_account(
    home_root: &Path,
    rows: &[SearchRow],
    account_tag: &str,
    source: &str,
) -> Result<(), String> {
    let _guard = acquire_index_lock(home_root)?;
    let now = crate::state::now_ms() as i64;
    let mut map = load_index(home_root);
    merge_rows(&mut map, rows, account_tag, source, now);
    write_index_locked(home_root, &map)
}

/// 合并搜索结果里的非空 xsec_token 到索引并原子写回（签名与语义零回归）。
pub fn save_search_tokens(home_root: &Path, rows: &[SearchRow]) -> Result<(), String> {
    save_search_tokens_for_account(home_root, rows, "", INDEX_SOURCE)
}

/// 记录单条已确认可用的 token（带 source 与账号 tag）。
pub fn save_single_token_with_meta(
    home_root: &Path,
    note_id: &str,
    token: &str,
    source: &str,
    account_tag: &str,
) -> Result<(), String> {
    let id = note_id.trim();
    let token = token.trim();
    if id.is_empty() || token.is_empty() {
        return Ok(());
    }
    let row = SearchRow {
        id: id.to_string(),
        share: token.to_string(),
        title: String::new(),
        user: String::new(),
        r#type: String::new(),
        liked: 0,
        collected: 0,
        comments: 0,
        images: 0,
        ..Default::default()
    };
    save_search_tokens_for_account(home_root, std::slice::from_ref(&row), account_tag, source)
}

/// 记录单条已确认可用的 token（如 fetch --note 成功后），失败不影响调用方（签名与语义零回归）。
pub fn save_single_token(home_root: &Path, note_id: &str, token: &str) -> Result<(), String> {
    save_single_token_with_meta(home_root, note_id, token, INDEX_SOURCE, "")
}

/// 取索引条目；token 为空（去空白后）的条目视为不存在。
pub fn lookup_token_entry(home_root: &Path, note_id: &str) -> Option<TokenEntry> {
    let mut entry = load_index(home_root).get(note_id)?.clone();
    let token = entry.xsec_token.trim().to_string();
    if token.is_empty() {
        return None;
    }
    entry.xsec_token = token;
    Some(entry)
}

pub fn lookup_token(home_root: &Path, note_id: &str) -> Option<String> {
    lookup_token_entry(home_root, note_id).map(|e| e.xsec_token)
}

/// 只取 `max_age_ms` 之内的 token（调用点传 24h）；过期或缺失一律 `None`。
pub fn lookup_token_fresh(home_root: &Path, note_id: &str, max_age_ms: i64) -> Option<String> {
    let entry = lookup_token_entry(home_root, note_id)?;
    let now = crate::state::now_ms() as i64;
    if now.saturating_sub(entry.updated_at_ms) <= max_age_ms {
        Some(entry.xsec_token)
    } else {
        None
    }
}

/// 账号 tag：cookie `web_session`（缺或空值回退 `a1`）的 SHA-1 前 8 位小写十六进制；皆空为 `""`。
/// 不存原始 `web_session` 凭证；`sha1` 已在 `Cargo.toml` 依赖中（`src/creator.rs` / `src/login.rs` 已在用），
/// 取 SHA-1 前 4 字节 → 8 位小写十六进制，跨 rustc 版本稳定（Spec §12.2 L1817 / §3 L330）。
pub fn account_tag_of_cookies(cookies: &[CookiePair]) -> String {
    let pick = |name: &str| -> &str {
        cookies
            .iter()
            .find(|c| c.name == name)
            .map(|c| c.value.trim())
            .unwrap_or("")
    };
    let web_session = pick("web_session");
    // Spec §12.2 L1817 授权：`web_session` 缺失时回退 `a1`；`a1` 是设备级 cookie，
    // 隔离强度弱于 `web_session`，仅在无 `web_session` 时启用。
    let value = if web_session.is_empty() { pick("a1") } else { web_session };
    if value.is_empty() {
        return String::new();
    }
    let digest = Sha1::digest(value.as_bytes());
    format!("{:02x}{:02x}{:02x}{:02x}", digest[0], digest[1], digest[2], digest[3])
}

/// 当前会话的账号 tag（`session.cookies`）。
pub fn current_account_tag(session: &Session) -> String {
    account_tag_of_cookies(&session.cookies)
}

/// 选缓存 token，三条规则：tag 非空且等于 current → 采用；tag 为空（旧缓存）→ 兼容采用；
/// tag 非空且不等 → 一律不选。`source` 为空兜底 `pc_search`。
///
/// 与 `note_target::expand_ordinal` 的空 tag 语义**故意不同**：
/// - 缓存路径（本函数）对旧格式条目兼容：升级前写入的条目没有 `account_tag` 字段，
///   若把空 tag 判为拒绝，升级后所有历史 token 立即失效。
/// - 序号展开路径 fail-closed：`last_search.json` 里的 token 是本次搜索刚拿到的，没有历史包袱，
///   无主快照宁可拒绝也不跨账号混用。
pub fn select_cached_token(
    map: &BTreeMap<String, TokenEntry>,
    note_id: &str,
    current_tag: &str,
) -> Option<(String, String)> {
    let entry = map.get(note_id)?;
    let token = entry.xsec_token.trim();
    if token.is_empty() {
        return None;
    }
    let tag = entry.account_tag.trim();
    if !tag.is_empty() && tag != current_tag.trim() {
        return None;
    }
    let source = if entry.source.trim().is_empty() {
        INDEX_SOURCE
    } else {
        entry.source.trim()
    };
    Some((token.to_string(), source.to_string()))
}

/// 百分号编码：保留 RFC 3986 unreserved（`A-Za-z0-9-._~`），其余字节一律 `%XX` 大写十六进制。
/// 覆盖 `&` `=` `#` `?` `%` 空格 `+` 等，杜绝查询参数注入。
/// 对 URL 查询参数做百分号编码。
pub(crate) fn percent_encode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.as_bytes() {
        let c = *b as char;
        if c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | '~') {
            out.push(c);
        } else {
            out.push('%');
            out.push_str(&format!("{b:02X}"));
        }
    }
    out
}

/// 拼笔记 explore URL 的唯一实现：`source` 为 `None` 时不带 `xsec_source` 查询参数（输出/清单场景），
/// 为 `Some` 时空串兜底 `pc_search`（详情抓取场景）。
/// 参数都做百分号编码，token / source 里的 `&` `=` `#` `?` `%` 空格 `+` 无法注入额外查询参数。
pub(crate) fn note_explore_url(note_id: &str, token: &str, source: Option<&str>) -> String {
    let base = format!(
        "https://www.xiaohongshu.com/explore/{}?xsec_token={}",
        percent_encode(note_id),
        percent_encode(token)
    );
    match source {
        None => base,
        Some(source) => {
            let source = if source.trim().is_empty() { INDEX_SOURCE } else { source };
            format!("{base}&xsec_source={}", percent_encode(source))
        }
    }
}

/// 拼笔记详情 URL（`source` 空兜底 `pc_search`）。
/// 三个参数都做百分号编码，token / source 里的 `&` `=` `#` `?` `%` 空格 `+` 无法注入额外查询参数。
/// 字符集白名单校验（`xsec_source` 只允许 `[A-Za-z0-9_]`）仍留在 CLI 入口，本函数只编码不拒绝。
pub fn build_note_feed_url(note_id: &str, token: &str, source: &str) -> String {
    note_explore_url(note_id, token, Some(source))
}

/// 由最终展示列表构造快照条目：过滤空 id、按首次出现去重、rank 从 1 连续编号、最多 50 条。
fn build_last_search_items(rows: &[SearchRow]) -> Vec<LastSearchItem> {
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut items: Vec<LastSearchItem> = Vec::new();
    for row in rows {
        let id = row.id.trim();
        if id.is_empty() || !seen.insert(id.to_string()) {
            continue;
        }
        items.push(LastSearchItem {
            rank: items.len() as i64 + 1,
            note_id: id.to_string(),
            title: row.title.clone(),
            xsec_token: row.share.trim().to_string(),
            xsec_source: INDEX_SOURCE.to_string(),
        });
        if items.len() >= LAST_SEARCH_MAX_ITEMS {
            break;
        }
    }
    items
}

/// 写序号快照并在**同一把 `xsec_index.lock` 临界区**内合并 token 到 `xsec_index.json`。
/// 锁获取失败返回 `Err` 且绝不写空快照覆盖旧快照（fail-closed）。
/// `account_tag` 为空（trim 后）时**拒绝写入**：无主快照无法做跨账号校验，从写入侧消灭。
pub fn save_last_search_with_tokens(
    home_root: &Path,
    rows: &[crate::api::search::SearchRow],
    query: &str,
    account_tag: &str,
) -> Result<(), String> {
    if account_tag.trim().is_empty() {
        return Err(
            "缺少账号标识，拒绝写入序号快照以避免跨账号混用（请先登录，或改用完整 URL / note_id）"
                .to_string(),
        );
    }
    let now = crate::state::now_ms() as i64;
    let snap = LastSearch {
        updated_at_ms: now,
        query: query.to_string(),
        account_tag: account_tag.to_string(),
        items: build_last_search_items(rows),
    };
    let _guard = match acquire_index_lock(home_root) {
        Ok(guard) => guard,
        Err(e) => {
            return Err(format!("写入搜索快照失败（获取索引锁超时）: {e}"));
        }
    };
    let mut map = load_index(home_root);
    merge_rows(&mut map, rows, account_tag, INDEX_SOURCE, now);
    write_index_locked(home_root, &map)?;
    write_last_search_file(home_root, &snap)
}

/// 单次持锁完成「合并 token 索引 + 原子写序号快照」事务，消除双锁窗口。
/// `account_tag` 非空时写非空快照；为空（无主）时仍更新索引，但写空 query/tag/items 快照（fail-closed）并返回 `Ok(())`。
pub fn save_search_results_and_snapshot(
    home_root: &Path,
    rows: &[crate::api::search::SearchRow],
    query: &str,
    account_tag: &str,
) -> Result<(), String> {
    let _guard = acquire_index_lock(home_root)?;
    let now = crate::state::now_ms() as i64;
    let mut map = load_index(home_root);
    merge_rows(&mut map, rows, account_tag, INDEX_SOURCE, now);
    write_index_locked(home_root, &map)?;
    let snap = if account_tag.trim().is_empty() {
        LastSearch {
            updated_at_ms: now,
            query: String::new(),
            account_tag: String::new(),
            items: Vec::new(),
        }
    } else {
        LastSearch {
            updated_at_ms: now,
            query: query.to_string(),
            account_tag: account_tag.to_string(),
            items: build_last_search_items(rows),
        }
    };
    write_last_search_file(home_root, &snap)
}

/// 清空快照条目（保留 query / account_tag），仍走锁 + 原子写；锁失败退化为写空状态。
pub fn clear_last_search(home_root: &Path) -> Result<(), String> {
    let now = crate::state::now_ms() as i64;
    let mut snap = read_last_search(home_root).unwrap_or_default();
    snap.updated_at_ms = now;
    snap.items.clear();
    let _guard = match acquire_index_lock(home_root) {
        Ok(guard) => guard,
        Err(e) => {
            eprintln!("[warn] 获取索引锁失败（{e}），退化为直接写空 last_search.json");
            let _ = std::fs::create_dir_all(home_root.join("bin"));
            let empty = LastSearch {
                updated_at_ms: now,
                query: String::new(),
                account_tag: String::new(),
                items: Vec::new(),
            };
            return write_last_search_file(home_root, &empty);
        }
    };
    write_last_search_file(home_root, &snap)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "xhs-token-index-unit-{}-{tag}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn guard_drop_removes_lock_only_when_token_matches() {
        let dir = tmp_dir("owner");
        let path = dir.join("xsec_index.lock");
        std::fs::write(&path, "pid-uuid-owner").unwrap();
        let guard = IndexLockGuard { path: path.clone(), token: "pid-uuid-owner".to_string(), stop_heartbeat: Arc::new(AtomicBool::new(true)), heartbeat: None };
        drop(guard);
        assert!(!path.exists(), "属主 token 一致时 Drop 应删除锁文件");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn guard_drop_keeps_lock_when_token_differs() {
        let dir = tmp_dir("foreign");
        let path = dir.join("xsec_index.lock");
        std::fs::write(&path, "other-owner\n").unwrap();
        let guard = IndexLockGuard { path: path.clone(), token: "pid-uuid-owner".to_string(), stop_heartbeat: Arc::new(AtomicBool::new(true)), heartbeat: None };
        drop(guard);
        assert!(path.exists(), "锁文件已被他人接管时 Drop 绝不得删除");
        assert_eq!(std::fs::read_to_string(&path).unwrap().trim(), "other-owner");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn lock_guard_refreshes_mtime_beyond_stale_ms() {
        let home = tmp_dir("hb-refresh");
        let g = acquire_index_lock(&home).unwrap();
        let lock_path = home.join("bin").join("xsec_index.lock");
        assert!(lock_path.exists());
        std::thread::sleep(std::time::Duration::from_millis(3400));
        let mtime = std::fs::metadata(&lock_path).unwrap().modified().unwrap();
        let age_ms = SystemTime::now().duration_since(mtime).unwrap().as_millis();
        assert!(age_ms < 1000, "持锁 3.4s 后 mtime 应被心跳持续刷新，实际 age={age_ms}ms");
        drop(g);
        assert!(!lock_path.exists(), "Drop 应停止心跳并删除锁文件");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn lock_timeout_keeps_fresh_lock_and_does_not_reclaim() {
        let home = tmp_dir("lock-timeout-unit");
        let lock_path = home.join("bin").join("xsec_index.lock");
        std::fs::create_dir_all(lock_path.parent().unwrap()).unwrap();
        std::fs::write(&lock_path, "other-owner").unwrap();
        // 模拟活跃外部持锁者持续刷 mtime，避免被判为 stale 删除
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop2 = stop.clone();
        let lp2 = lock_path.clone();
        let keeper = std::thread::spawn(move || {
            while !stop2.load(Ordering::Relaxed) {
                if let Ok(f) = std::fs::OpenOptions::new().write(true).open(&lp2) {
                    let _ = f.set_times(FileTimes::new().set_modified(SystemTime::now()));
                }
                std::thread::sleep(Duration::from_millis(150));
            }
        });
        let res = acquire_index_lock(&home);
        stop.store(true, Ordering::Relaxed);
        let _ = keeper.join();
        assert!(res.is_err(), "新鲜锁在超时前应持续互斥不可抢入");
        assert_eq!(std::fs::read_to_string(&lock_path).unwrap(), "other-owner");
        let _ = std::fs::remove_dir_all(&home);
    }
    #[test]
    fn single_guard_heartbeat_prevents_stale_takeover_for_3_3s() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let home = tmp_dir("lock-single-guard-hb");
        let g = acquire_index_lock(&home).expect("主线程应能获取真实锁");
        let acquired_by_others = std::sync::Arc::new(AtomicUsize::new(0));
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut competitors = Vec::new();
        for _ in 0..3 {
            let h = home.clone();
            let cnt = std::sync::Arc::clone(&acquired_by_others);
            let stop_c = std::sync::Arc::clone(&stop);
            competitors.push(std::thread::spawn(move || {
                while !stop_c.load(Ordering::Relaxed) {
                    if let Ok(g2) = acquire_index_lock(&h) {
                        cnt.fetch_add(1, Ordering::Relaxed);
                        drop(g2);
                    }
                }
            }));
        }
        std::thread::sleep(Duration::from_millis(3_300));
        assert_eq!(acquired_by_others.load(Ordering::Relaxed), 0, "真实心跳保活下 3.3s 内不得被竞争者抢锁");
        stop.store(true, Ordering::Relaxed);
        drop(g);
        for c in competitors { let _ = c.join(); }
        let g_after = acquire_index_lock(&home).expect("释放后应能重新获取锁");
        drop(g_after);
        assert!(!home.join("bin").join("xsec_index.lock").exists());
        let _ = std::fs::remove_dir_all(&home);
    }
    #[test]
fn lock_owner_token_has_pid_and_unique_suffix() {
        let a = lock_owner_token();
        let b = lock_owner_token();
        let prefix = format!("{}-", std::process::id());
        assert!(a.starts_with(&prefix), "属主 token 应以 pid- 开头: {a}");
        assert!(a.len() > prefix.len() + 8);
        assert_ne!(a, b, "每次生成的属主 token 应唯一");
    }
}
