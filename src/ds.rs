//! ds 接口 getdss() 拉取与磁盘缓存（_dsl 服务端锚点 + dsllt 本地滚动）。

use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::http;
use crate::session::Session;
use crate::state::{self, now_ms};

const DS_URL: &str = "https://as.xiaohongshu.com/api/sec/v1/ds?appId=xhs-pc-web";
pub const DS_TTL_MS: u64 = 300_000;
pub const DSLLT_ROLL_INTERVAL_MS: u64 = 15 * 60 * 1000;
pub const DS_RETRY_BACKOFF_MS: u64 = 30_000;
const DS_TIMEOUT: Duration = Duration::from_secs(8);
const DS_UA: &str = state::DEFAULT_USER_AGENT;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DsCacheFile {
    dsl: String,
    fetched_at_ms: u64,
    dsllt: u64,
}

fn ds_url() -> String {
    match std::env::var("XHS_DS_BASE_URL_OVERRIDE") {
        Ok(v) if !v.trim().is_empty() => v.trim().to_string(),
        _ => DS_URL.to_string(),
    }
}

/// 从 ds 脚本里提取 getdss() 返回的 13 位时间戳。
pub fn extract_dsl(script: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        regex::Regex::new(r"function\s+getdss\s*\(\s*\)\s*\{\s*return\s+'(\d+)'")
            .expect("invalid getdss regex")
    });
    re.captures(script)
        .and_then(|c| c.get(1).map(|m| m.as_str().to_string()))
}

/// 用指定客户端与 UA GET ds 接口并提取 getdss() 值（供登录链路无 session 状态时使用）。
pub fn fetch_dsl_with_client_and_ua(client: &wreq::Client, user_agent: &str) -> Result<String, String> {
    let ua = if user_agent.trim().is_empty() { DS_UA } else { user_agent };
    let headers = vec![
        ("user-agent".to_string(), ua.to_string()),
        (
            "referer".to_string(),
            "https://www.xiaohongshu.com/".to_string(),
        ),
        ("accept".to_string(), "*/*".to_string()),
    ];
    let raw = http::block_on(http::send_request(
        client,
        "GET",
        &ds_url(),
        &headers,
        None,
        Some(DS_TIMEOUT),
    ))?;
    if raw.status < 200 || raw.status >= 300 {
        return Err(format!("ds 接口 HTTP {}", raw.status));
    }
    extract_dsl(&raw.body).ok_or_else(|| "ds 响应未匹配 getdss() 模式".to_string())
}

/// 兼容包装：无会话 UA 时使用默认 UA。
pub fn fetch_dsl_with_client(client: &wreq::Client) -> Result<String, String> {
    fetch_dsl_with_client_and_ua(client, DS_UA)
}

fn fetch_dsl(session: &Session) -> Result<String, String> {
    let client = session.client.clone();
    fetch_dsl_with_client_and_ua(&client, &session.user_agent)
}

fn cache_path(session: &Session) -> PathBuf {
    session.home.root.join("bin").join("ds_cache.json")
}

fn valid_dsl(dsl: &str) -> bool {
    dsl.len() >= 10 && dsl.len() <= 16 && dsl.chars().all(|c| c.is_ascii_digit())
}

fn load_disk_cache(session: &Session) -> Option<DsCacheFile> {
    let text = std::fs::read_to_string(cache_path(session)).ok()?;
    let file: DsCacheFile = serde_json::from_str(&text).ok()?;
    let now = now_ms();
    if !valid_dsl(&file.dsl) {
        return None;
    }
    if now.saturating_sub(file.fetched_at_ms) >= DS_TTL_MS {
        return None;
    }
    Some(file)
}

fn save_disk_cache(session: &Session, cache: &DsCacheFile) {
    let path = cache_path(session);
    let Some(bin) = path.parent() else { return };
    if std::fs::create_dir_all(bin).is_err() {
        return;
    }
    let Ok(payload) = serde_json::to_string(cache) else { return };
    let tmp = bin.join(format!("ds_cache.json.tmp-{}", std::process::id()));
    if std::fs::write(&tmp, payload).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return;
    }
    if std::fs::rename(&tmp, &path).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

fn roll_dsllt(session: &mut Session, now: u64) {
    let stale = match session.dsllt {
        Some(t) => now.saturating_sub(t) >= DSLLT_ROLL_INTERVAL_MS,
        None => true,
    };
    if stale {
        session.dsllt = Some(now);
    }
}

/// 返回 dsl_pair（dsllt;dsl）。_dsl 5 分钟有效（内存或磁盘缓存），dsllt 15 分钟滚动；
/// 过期回源失败时退避 30 秒并复用旧 _dsl，首次无缓存失败返回 Err。
pub fn ds_pair(session: &mut Session) -> Result<String, String> {
    let now = now_ms();
    if session.dsl.is_none()
        && let Some(file) = load_disk_cache(session)
    {
        session.dsl = Some(file.dsl);
        session.ds_fetched_at_ms = Some(file.fetched_at_ms);
        session.dsllt = Some(file.dsllt);
    }
    let fresh = session.dsl.is_some()
        && session
            .ds_fetched_at_ms
            .map(|t| now.saturating_sub(t) < DS_TTL_MS)
            .unwrap_or(false);
    if fresh {
        roll_dsllt(session, now);
        return state::dsl_pair(session.dsllt, session.dsl.as_deref().unwrap_or_default());
    }
    let backing_off = session
        .ds_last_attempt_ms
        .map(|t| now.saturating_sub(t) < DS_RETRY_BACKOFF_MS)
        .unwrap_or(false);
    if backing_off && session.dsl.is_some() {
        roll_dsllt(session, now);
        return state::dsl_pair(session.dsllt, session.dsl.as_deref().unwrap_or_default());
    }
    session.ds_last_attempt_ms = Some(now);
    match fetch_dsl(session) {
        Ok(new_dsl) => {
            session.dsl = Some(new_dsl.clone());
            session.ds_fetched_at_ms = Some(now);
            session.dsllt = Some(now);
            save_disk_cache(
                session,
                &DsCacheFile { dsl: new_dsl.clone(), fetched_at_ms: now, dsllt: now },
            );
            state::dsl_pair(Some(now), &new_dsl)
        }
        Err(e) => {
            if let Some(old_dsl) = session.dsl.clone() {
                roll_dsllt(session, now);
                state::dsl_pair(session.dsllt, &old_dsl)
            } else {
                Err(e)
            }
        }
    }
}
