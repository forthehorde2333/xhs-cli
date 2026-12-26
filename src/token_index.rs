//! 本地 xsec_token 轻量索引（$XHS_HOME/bin/xsec_index.json）。
//!
//! 只缓存搜索或显式笔记 URL 带来的非空 xsec_token；文件缺失或损坏一律按空表处理，
//! 绝不 panic 或阻断主流程；最多保留按更新时间最新的 500 条。写入采用跨进程锁文件互斥与原子替换。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::api::SearchRow;

const MAX_ENTRIES: usize = 500;
const INDEX_SOURCE: &str = "pc_search";
const STALE_LOCK_MS: u64 = 3_000;
const LOCK_TIMEOUT_MS: u64 = 3_500;
const LOCK_POLL_MS: u64 = 50;
static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenEntry {
    pub xsec_token: String,
    pub source: String,
    pub updated_at_ms: i64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct TokenIndexFile {
    #[serde(default)]
    notes: BTreeMap<String, TokenEntry>,
}

fn index_path(home_root: &Path) -> PathBuf {
    home_root.join("bin").join("xsec_index.json")
}

struct IndexLockGuard {
    path: PathBuf,
    token: String,
}

impl Drop for IndexLockGuard {
    fn drop(&mut self) {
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
                return Ok(IndexLockGuard { path: lock_path, token });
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
                            return Ok(IndexLockGuard { path: lock_path, token });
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
    let path = index_path(home_root);
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!("xsec_index.json.{}.{}.tmp", std::process::id(), seq);
    let tmp = path.with_file_name(tmp_name);
    std::fs::write(&tmp, payload).map_err(|e| format!("写 {} 失败: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("替换 {} 失败: {e}", path.display())
    })
}

/// 合并搜索结果里的非空 xsec_token 到索引并原子写回。
pub fn save_search_tokens(home_root: &Path, rows: &[SearchRow]) -> Result<(), String> {
    let _guard = acquire_index_lock(home_root)?;
    let now = crate::state::now_ms() as i64;
    let mut map = load_index(home_root);
    for (offset, row) in rows.iter().enumerate() {
        let id = row.id.trim();
        let token = row.share.trim();
        if id.is_empty() || token.is_empty() {
            continue;
        }
        map.insert(
            id.to_string(),
            TokenEntry {
                xsec_token: token.to_string(),
                source: INDEX_SOURCE.to_string(),
                updated_at_ms: now + offset as i64,
            },
        );
    }
    write_index_locked(home_root, &map)
}

/// 记录单条已确认可用的 token（如 fetch --note 成功后），失败不影响调用方。
pub fn save_single_token(home_root: &Path, note_id: &str, token: &str) -> Result<(), String> {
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
    };
    save_search_tokens(home_root, std::slice::from_ref(&row))
}

pub fn lookup_token(home_root: &Path, note_id: &str) -> Option<String> {
    let token = load_index(home_root).get(note_id)?.xsec_token.trim().to_string();
    if token.is_empty() { None } else { Some(token) }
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
        let guard = IndexLockGuard { path: path.clone(), token: "pid-uuid-owner".to_string() };
        drop(guard);
        assert!(!path.exists(), "属主 token 一致时 Drop 应删除锁文件");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn guard_drop_keeps_lock_when_token_differs() {
        let dir = tmp_dir("foreign");
        let path = dir.join("xsec_index.lock");
        std::fs::write(&path, "other-owner\n").unwrap();
        let guard = IndexLockGuard { path: path.clone(), token: "pid-uuid-owner".to_string() };
        drop(guard);
        assert!(path.exists(), "锁文件已被他人接管时 Drop 绝不得删除");
        assert_eq!(std::fs::read_to_string(&path).unwrap().trim(), "other-owner");
        let _ = std::fs::remove_dir_all(&dir);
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
