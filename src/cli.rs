//! CLI 子命令：search / fetch / check / --selftest。

use std::path::Path;
use std::time::Duration;

use chrono::Local;
use serde::Serialize;

use crate::api::{
    Comment, Note, SearchRow, SubComment, get_comments_first_page_typed, get_comments_typed,
    get_note_typed, parse_note_url, search_notes_typed,
};
use crate::config::{read_cookies, resolve_home, resolve_paths};
use crate::output::{note_to_markdown, now_stamp, parse_picks, row_line, safe_name, url_of};
use crate::session::build_session;
use crate::state::now_ms;

const IMAGE_REFERER: &str = "https://www.xiaohongshu.com/";
const IMAGE_TIMEOUT: Duration = Duration::from_secs(25);
/// 图片落盘体积下限（§35.2 L3159：原 60_000 改为 1_024，删除 60KB 体积偏见）。
pub const IMAGE_MIN_BYTES: usize = 1024;

/// 与 JS `JSON.stringify(rows, null, 1)` 一致：1 空格缩进。
fn to_pretty_one_space<T: Serialize>(v: &T) -> Result<String, String> {
    let mut buf = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(b" ");
    let mut ser = serde_json::Serializer::with_formatter(&mut buf, formatter);
    v.serialize(&mut ser)
        .map_err(|e| format!("序列化失败: {e}"))?;
    String::from_utf8(buf).map_err(|e| format!("序列化输出非 UTF-8: {e}"))
}

/// 搜索并落盘 feeds.json / feeds-index.txt，打印精简清单。
pub async fn cmd_search(env: Option<&str>, keyword: &str, count: usize) -> i32 {
    let t0 = now_ms();
    let mut session = match build_session(env) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    if let Err(e) = crate::session::bootstrap_typed(&mut session).await {
        eprintln!("{}", format_api_error_brief(&e));
        return crate::error::exit_code_of(&e);
    }
    let rows = match search_notes_typed(&mut session, keyword, count).await {
        Ok(r) => r,
        Err(e) => {
            eprintln!("{}", format_api_error_brief(&e));
            return crate::error::exit_code_of(&e);
        }
    };
    if rows.is_empty() {
        println!(
            "[零结果 {}ms] 「{keyword}」没搜到 —— 换个词再试。",
            now_ms() - t0
        );
        return 4;
    }
    let dir = session.home.root.join(format!(
        "{}-{}",
        safe_name(keyword),
        now_stamp(Local::now())
    ));
    if let Err(e) = std::fs::create_dir_all(&dir) {
        eprintln!("创建目录失败 {}: {e}", dir.display());
        return 1;
    }
    let feeds_json = match to_pretty_one_space(&rows) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("序列化 feeds 失败: {e}");
            return 1;
        }
    };
    if let Err(e) = std::fs::write(dir.join("feeds.json"), feeds_json) {
        eprintln!("写 feeds.json 失败: {e}");
        return 1;
    }
    let lines: Vec<String> = rows
        .iter()
        .enumerate()
        .map(|(i, r)| row_line(i + 1, r))
        .collect();
    let index_text = lines.join("\n");
    if let Err(e) = std::fs::write(dir.join("feeds-index.txt"), index_text) {
        eprintln!("写 feeds-index.txt 失败: {e}");
        return 1;
    }
    if let Err(e) = crate::token_index::save_search_tokens(&session.home.root, &rows) {
        eprintln!("[warn] 更新 xsec_token 索引失败: {e}");
    }
    println!("[dir] {}", dir.display());
    println!(
        "[搜索 {}ms] 命中 {} 条 —— 挑出相关的，然后：",
        now_ms() - t0,
        rows.len()
    );
    println!("  xhs-cli.exe fetch \"{}\" --picks 1,3,5", dir.display());
    println!();
    println!("{}", lines.join("\n"));
    0
}

fn build_image_client() -> Result<wreq::Client, String> {
    wreq::Client::builder()
        .emulation(wreq_util::Emulation::Chrome149)
        .timeout(IMAGE_TIMEOUT)
        .build()
        .map_err(|e| format!("图片 client 构造失败: {e}"))
}

async fn fetch_image(
    client: &wreq::Client,
    url: &str,
    user_agent: &str,
) -> Result<Vec<u8>, String> {
    let safe_url = crate::http::redact_url(url);
    let ua =
        wreq::header::HeaderValue::from_str(user_agent).map_err(|e| format!("非法图片 UA: {e}"))?;
    let mut hmap = wreq::header::HeaderMap::new();
    hmap.insert(
        wreq::header::HeaderName::from_static("referer"),
        wreq::header::HeaderValue::from_static(IMAGE_REFERER),
    );
    hmap.insert(wreq::header::HeaderName::from_static("user-agent"), ua);
    let resp = client
        .get(url)
        .default_headers(false)
        .headers(hmap)
        .timeout(IMAGE_TIMEOUT)
        .send()
        .await
        .map_err(|e| format!("下载图片失败 {safe_url}: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!(
            "HTTP {} 下载图片失败 {safe_url}",
            resp.status().as_u16()
        ));
    }
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| format!("读图失败 {safe_url}: {e}"))?;
    Ok(bytes.to_vec())
}

/// 图片文件名里的 id 净化：只保留 ASCII 字母数字、下划线与连字符，
/// 其余字符（含路径分隔符、`..`、控制字符）替换为 `_`；空结果回退 `note`。
fn safe_note_id_for_file(id: &str) -> String {
    let out: String = id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if out.is_empty() || out.chars().all(|c| c == '_') {
        "note".to_string()
    } else {
        out
    }
}

/// 魔数优先的真实格式判定（§35.2 L3157）：
/// `"jpg"`（`FF D8 FF`）/ `"png"`（`89 50 4E 47 0D 0A 1A 0A`）/
/// `"webp"`（长度 ≥12、`RIFF` 开头且 `[8..12] == b"WEBP"`）；GIF 及其它格式一律 `None`。
///
/// 注：Spec §35.2 把本函数放在 `src/creator.rs`，该文件不在本任务写作用域内，
/// 故暂放 `src/cli.rs`（主线程已批准，记为 Spec 偏差待修）。
pub fn image_format(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        return Some("jpg");
    }
    if bytes.len() >= 8 && bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("png");
    }
    if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        return Some("webp");
    }
    None
}

/// 生成不含 `\\?\` 前缀的绝对路径（§23.2 L2464 / §13.3 禁令）：
/// 已绝对路径只做 `.`/`..` 组件的词法规范化，相对路径用 `current_dir().join(...)`
/// 纯字符串拼接；**绝不调用 `canonicalize`**（Windows 下会加 `\\?\` 前缀，且会解析符号链接）。
pub fn to_clean_abs_path(p: &Path) -> std::path::PathBuf {
    let joined = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| std::path::PathBuf::from("."))
            .join(p)
    };
    let mut s = joined.to_string_lossy().into_owned();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        s = format!(r"\\{rest}");
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        s = rest.to_string();
    }
    let mut out = std::path::PathBuf::new();
    for comp in std::path::Path::new(&s).components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if !out.pop() {
                    out.push(comp.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// `images_manifest.json` 的单项记录（§35.2 L3164-3176，固定 10 个字段，全部序列化）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ImageManifestEntry {
    /// 该图在原笔记 `note.images` 数组中的 1 起始序号。
    pub index: usize,
    /// 本轮**实际请求**的 URL（§35.2 L3166；含 token 类 query 参数时按 `redact_url` 脱敏）。
    /// `resolution == "hd"` 时为高清地址，否则为默认地址；
    /// 本轮未发起请求（`"cached"` / 无可用 URL）时为默认地址占位，不表示请求过它。
    pub url: String,
    pub saved: bool,
    /// `saved=true` 时为不含 `\\?\` 前缀的绝对路径，否则 `None`。
    pub path: Option<String>,
    /// `saved=true` 时为文件实际字节数；`false` 时为已收到字节数（未收到则 0）。
    pub bytes: u64,
    /// 从文件字节 `image_size` 解析，未知或失败为 `None`（序列化为 null）。
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// `saved=true` 时为 `Some("jpg"/"png"/"webp")`，否则 `None`。
    pub format: Option<String>,
    /// `saved=false` 时为 `Some(非空原因)`，`saved=true` 时为 `None`。
    pub error: Option<String>,
    /// `"hd"` / `"default"` / `"cached"`。
    pub resolution: String,
}

/// 图片下载报告（§35.2 L3162-3182 / Ruling-13）。
/// `ok` / `failures` / `resolutions` **全部由 `manifest_entries` 派生**，不各自独立统计。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DownloadImagesReport {
    /// `saved == true` 项按序 `(path, bytes)`；直接等于传给 `note_to_markdown` 的 `big`。
    pub ok: Vec<(String, u64)>,
    /// `saved == false` 项按序 `(index, url, error)`。
    pub failures: Vec<(usize, String, String)>,
    /// `saved == true` 项按序 `(index, resolution)`。
    pub resolutions: Vec<(usize, String)>,
    /// 按 `index = 1..=source_total` 升序，元素数恒等于 `images.len()`。
    pub manifest_entries: Vec<ImageManifestEntry>,
    /// 尺寸未知、高清回退等非致命提示。
    pub warnings: Vec<String>,
}

impl DownloadImagesReport {
    /// 由 `manifest_entries` 唯一派生 `ok` / `failures` / `resolutions`（四者同源天然自洽）。
    fn from_entries(entries: Vec<ImageManifestEntry>, warnings: Vec<String>) -> Self {
        let ok = entries
            .iter()
            .filter(|e| e.saved)
            .map(|e| (e.path.clone().unwrap_or_default(), e.bytes))
            .collect();
        let failures = entries
            .iter()
            .filter(|e| !e.saved)
            .map(|e| {
                (
                    e.index,
                    e.url.clone(),
                    e.error.clone().unwrap_or_else(|| "未知原因".to_string()),
                )
            })
            .collect();
        let resolutions = entries
            .iter()
            .filter(|e| e.saved)
            .map(|e| (e.index, e.resolution.clone()))
            .collect();
        Self {
            ok,
            failures,
            resolutions,
            manifest_entries: entries,
            warnings,
        }
    }
}

/// 一位次的下载结果（未落盘时带 `error`）。
#[derive(Debug)]
struct PosOutcome {
    saved: bool,
    path: Option<String>,
    bytes: u64,
    width: Option<u32>,
    height: Option<u32>,
    format: Option<String>,
    error: Option<String>,
    resolution: String,
    warnings: Vec<String>,
    /// 本轮**实际发起请求**的 URL（已按 `redact_url` 脱敏）；`None` = 本轮未发起任何图片请求
    /// （缓存命中 / 该位次无可用 URL）。清单 `url` 字段据此填写，
    /// 保证 `resolution == "hd"` 时 `url` 指向真正下载的那个高清地址（§35.2 L3166「url 为原请求 URL」）。
    requested_url: Option<String>,
}

impl PosOutcome {
    fn failed(error: String, resolution: &str) -> Self {
        Self {
            saved: false,
            path: None,
            bytes: 0,
            width: None,
            height: None,
            format: None,
            error: Some(error),
            resolution: resolution.to_string(),
            warnings: Vec::new(),
            requested_url: None,
        }
    }

    fn cached(
        path: String,
        bytes: u64,
        width: Option<u32>,
        height: Option<u32>,
        format: String,
    ) -> Self {
        Self {
            saved: true,
            path: Some(path),
            bytes,
            width,
            height,
            format: Some(format),
            error: None,
            resolution: "cached".to_string(),
            warnings: Vec::new(),
            // 缓存命中：本轮 0 网络请求，没有「实际请求的 URL」可记。
            requested_url: None,
        }
    }
}

/// 校验字节并落盘为 `<safe_id>-<pos:02>.<ext>`（扩展名来自魔数，绝不硬编码）。
fn validate_and_write(
    bytes: &[u8],
    img_dir: &Path,
    safe_id: &str,
    pos: usize,
    resolution: &str,
) -> PosOutcome {
    if bytes.len() < IMAGE_MIN_BYTES {
        return PosOutcome {
            bytes: bytes.len() as u64,
            ..PosOutcome::failed(
                format!("体积过小仅 {} 字节 (<{}B)", bytes.len(), IMAGE_MIN_BYTES),
                resolution,
            )
        };
    }
    let Some(ext) = image_format(bytes) else {
        return PosOutcome {
            bytes: bytes.len() as u64,
            ..PosOutcome::failed(
                "非支持的静态图片格式（仅保存 jpg/png/webp）".to_string(),
                resolution,
            )
        };
    };
    let dest = img_dir.join(format!("{safe_id}-{pos:02}.{ext}"));
    if let Err(e) = std::fs::write(&dest, bytes) {
        return PosOutcome {
            bytes: bytes.len() as u64,
            ..PosOutcome::failed(format!("写文件失败: {e}"), resolution)
        };
    }
    let (width, height) = match crate::creator::image_size(bytes) {
        Some((w, h, _)) => (Some(w), Some(h)),
        None => (None, None),
    };
    let mut warnings = Vec::new();
    if width.is_none() {
        warnings.push(format!(
            "第 {pos} 张图片尺寸未知（无法解析宽高），已照常落盘"
        ));
    }
    PosOutcome {
        saved: true,
        path: Some(to_clean_abs_path(&dest).display().to_string()),
        bytes: bytes.len() as u64,
        width,
        height,
        format: Some(ext.to_string()),
        error: None,
        resolution: resolution.to_string(),
        warnings,
        // 由调用方 `download_one` 填入本轮实际请求的 URL（脱敏后）。
        requested_url: None,
    }
}

/// Step A：缓存复用优先（0 网络请求）。
/// 依次探测 `<safe_id>-<pos:02>.{webp,jpg,png}`，命中且 `len >= IMAGE_MIN_BYTES` 且魔数合法即复用。
fn probe_cached(img_dir: &Path, safe_id: &str, pos: usize) -> Option<PosOutcome> {
    for ext in ["webp", "jpg", "png"] {
        let cand = img_dir.join(format!("{safe_id}-{pos:02}.{ext}"));
        let Ok(bytes) = std::fs::read(&cand) else {
            continue;
        };
        if bytes.len() < IMAGE_MIN_BYTES || image_format(&bytes).is_none() {
            continue;
        }
        let (width, height) = match crate::creator::image_size(&bytes) {
            Some((w, h, _)) => (Some(w), Some(h)),
            None => (None, None),
        };
        let format = image_format(&bytes).unwrap_or(ext).to_string();
        return Some(PosOutcome::cached(
            to_clean_abs_path(&cand).display().to_string(),
            bytes.len() as u64,
            width,
            height,
            format,
        ));
    }
    None
}

/// 单次下载并校验落盘（网络错误 / 非 200 / 校验失败都转成带原因的未保存结果）。
/// 无论成败都记下本轮**实际请求**的 `url`（经 `redact_url` 脱敏，token 不落盘），
/// 供清单 `url` 字段使用——`resolution == "hd"` 时必须指向高清地址而非默认地址。
async fn download_one(
    client: &wreq::Client,
    url: &str,
    img_dir: &Path,
    safe_id: &str,
    pos: usize,
    user_agent: &str,
    resolution: &str,
) -> PosOutcome {
    let mut out = match fetch_image(client, url, user_agent).await {
        Ok(bytes) => validate_and_write(&bytes, img_dir, safe_id, pos, resolution),
        Err(e) => PosOutcome::failed(e, resolution),
    };
    out.requested_url = Some(crate::http::redact_url(url));
    out
}

/// 执行一个批内位次：空位次（无 URL / 已命中缓存）返回 `None`。
async fn run_slot(
    client: &wreq::Client,
    plan: Option<(usize, String, &'static str)>,
    img_dir: &Path,
    safe_id: &str,
    user_agent: &str,
) -> Option<(usize, &'static str, PosOutcome)> {
    let (i, url, resolution) = plan?;
    let out = download_one(
        client,
        &url,
        img_dir,
        safe_id,
        i + 1,
        user_agent,
        resolution,
    )
    .await;
    Some((i, resolution, out))
}

/// 下载一张笔记的全部图片并给出完整报告（§35.2 / Ruling-13）。///
/// - `hd_candidates` 为 `None`、长度与 `images` 不匹配或对应项为空串时，该图直接走 `images[i]`；
/// - 位次处理严格按：缓存复用（0 请求）→ 网络下载（`chunks(3)` 三路并发）→
///   高清失败时**仅对该位次**串行回退 1 次默认 URL（同一张图最多 2 次图片请求）；
/// - `manifest_entries` 固定按 `index = 1..=source_total` 升序、元素数恒等于 `images.len()`。
pub async fn download_images_with_report(
    client: &wreq::Client,
    images: &[String],
    hd_candidates: Option<&[String]>,
    img_dir: &Path,
    note_id: &str,
    user_agent: &str,
) -> Result<DownloadImagesReport, String> {
    let safe_id = safe_note_id_for_file(note_id);
    let hd_for = |i: usize| -> Option<&str> {
        hd_candidates
            .filter(|h| h.len() == images.len())
            .and_then(|h| h.get(i))
            .map(String::as_str)
            .filter(|s| !s.is_empty())
    };
    let mut outcomes: Vec<Option<PosOutcome>> = (0..images.len()).map(|_| None).collect();
    let mut warnings: Vec<String> = Vec::new();

    // Step A：缓存复用优先，0 网络请求。
    for (i, src) in images.iter().enumerate() {
        if src.is_empty() {
            continue;
        }
        if let Some(hit) = probe_cached(img_dir, &safe_id, i + 1) {
            outcomes[i] = Some(hit);
        }
    }

    // Step B：未命中缓存的位次按 chunks(3) 三路并发（保持 max_in_flight <= 3）。
    // 本批每位次的 URL：有非空高清候选先下高清，否则直接下默认 URL。
    for (batch_idx, chunk) in images.chunks(3).enumerate() {
        let base = batch_idx * 3;
        let plan: Vec<Option<(usize, String, &'static str)>> = chunk
            .iter()
            .enumerate()
            .map(|(j, src)| {
                let i = base + j;
                if src.is_empty() || outcomes[i].is_some() {
                    return None;
                }
                match hd_for(i) {
                    Some(hd) => Some((i, hd.to_string(), "hd")),
                    None => Some((i, src.clone(), "default")),
                }
            })
            .collect();
        let slot =
            |k: usize| -> Option<(usize, String, &'static str)> { plan.get(k).cloned().flatten() };
        let (ra, rb, rc) = tokio::join!(
            run_slot(client, slot(0), img_dir, &safe_id, user_agent),
            run_slot(client, slot(1), img_dir, &safe_id, user_agent),
            run_slot(client, slot(2), img_dir, &safe_id, user_agent),
        );
        let mut hd_failures: Vec<(usize, String)> = Vec::new();
        for (i, resolution, out) in [ra, rb, rc].into_iter().flatten() {
            if resolution == "hd" && !out.saved {
                hd_failures.push((i, out.error.unwrap_or_else(|| "未知原因".to_string())));
            } else {
                outcomes[i] = Some(out);
            }
        }
        // 高清失败的位次：本批返回后**仅对该位次**串行发 1 次默认 URL 兜底
        // （同一张图最多 2 次图片请求，绝不重试超过 1 次回退）。
        for (i, hd_err) in hd_failures {
            let pos = i + 1;
            let mut out = download_one(
                client,
                images[i].as_str(),
                img_dir,
                &safe_id,
                pos,
                user_agent,
                "default",
            )
            .await;
            if out.saved {
                warnings.push(format!(
                    "第 {pos} 张高清图源不可用（{hd_err}），已回退默认清晰度成功下载"
                ));
            } else {
                let default_err = out.error.unwrap_or_else(|| "未知原因".to_string());
                out.error = Some(format!(
                    "高清与默认 URL 均失败（高清: {hd_err}；默认: {default_err}）"
                ));
            }
            outcomes[i] = Some(out);
        }
    }

    // 汇总：按 pos 升序，元素数恒等于 images.len()。
    let mut entries: Vec<ImageManifestEntry> = Vec::with_capacity(images.len());
    for (i, src) in images.iter().enumerate() {
        let pos = i + 1;
        let out = match outcomes[i].take() {
            Some(o) => o,
            // 该位次 `images[i]` 为空串：**没有发起任何请求**（不是「请求了默认 URL」）。
            // 记 `redact_url(src)` 只是占位（空串），清单读者应以 `error` 文本识别此分支。
            None => PosOutcome::failed("缺少可用的图片 URL".to_string(), "default"),
        };
        warnings.extend(out.warnings.iter().cloned());
        // `url` 必须是本轮**实际请求**的地址（§35.2 L3166）：高清命中记高清地址，
        // 否则记默认地址；两者都经 `redact_url` 脱敏，token 类 query 值不落盘。
        // 本轮未发起请求的位次（缓存命中 / 无可用 URL）没有实际请求地址，退化记默认地址，
        // 由 `resolution == "cached"` 或 `error` 文本表明并未请求过它。
        let url = out
            .requested_url
            .clone()
            .unwrap_or_else(|| crate::http::redact_url(src));
        entries.push(ImageManifestEntry {
            index: pos,
            url,
            saved: out.saved,
            path: out.path,
            bytes: out.bytes,
            width: out.width,
            height: out.height,
            format: out.format,
            error: out.error,
            resolution: out.resolution,
        });
    }
    for (pos, _url, reason) in entries
        .iter()
        .filter(|e| !e.saved)
        .map(|e| (e.index, e.url.clone(), e.error.clone().unwrap_or_default()))
    {
        warnings.push(format!("第 {pos} 张图片未保存（{reason}）"));
    }
    Ok(DownloadImagesReport::from_entries(entries, warnings))
}

/// 下载一张笔记的全部图片（并发上限 3，保持原图顺序）；返回写入成功的 (path, bytes)。
///
/// 5 参数与返回类型永久不变（保住 `tests/fetch_note_test.rs` 直接调用与 `.len()` 断言）；
/// 内部委托 [`download_images_with_report`]（`hd_candidates = None`），缓存复用同样计入 `ok`。
pub async fn download_images(
    client: &wreq::Client,
    images: &[String],
    img_dir: &Path,
    note_id: &str,
    user_agent: &str,
) -> Vec<(String, u64)> {
    download_images_with_report(client, images, None, img_dir, note_id, user_agent)
        .await
        .map(|r| r.ok)
        .unwrap_or_default()
}

struct FetchedNote {
    note_id: String,
    note: Note,
    comments: Vec<Comment>,
    big: Vec<(String, u64)>,
    /// 图片下载报告；仅在本次真的下图（`img_client` 为 `Some`）时为 `Some`。
    /// `big` 恒等于 `report.ok`，二者同源（Ruling-13）。
    image_report: Option<DownloadImagesReport>,
}

/// 单篇的评论获取策略：不取 / 首屏容忍失败（warn 后置空）/ 全量严格（失败即报错）。
enum CommentMode {
    None,
    FirstPageTolerant,
    AllStrict,
}

/// 单篇详情 + 可选评论 + 可选图片下载；风控/登录失效错误原样返回。
async fn fetch_one_note(
    session: &mut crate::session::Session,
    img_client: Option<&wreq::Client>,
    url: &str,
    note_id: &str,
    img_dir: &Path,
    mode: CommentMode,
    user_agent: &str,
) -> Result<FetchedNote, crate::error::ApiError> {
    let note = get_note_typed(session, url).await?;
    let comments = match mode {
        CommentMode::None => Vec::new(),
        CommentMode::AllStrict => get_comments_typed(session, url).await?,
        CommentMode::FirstPageTolerant => match get_comments_first_page_typed(session, url).await {
            Ok(c) => c,
            Err(e) => {
                let code = crate::error::exit_code_of(&e);
                if code == 3 || code == 5 {
                    return Err(e);
                }
                eprintln!("[warn] 拉取第一页评论失败（{note_id}）: {}", e.message);
                Vec::new()
            }
        },
    };
    let mut image_report: Option<DownloadImagesReport> = None;
    let big = match img_client {
        Some(client) => {
            if !note.images.is_empty() {
                std::fs::create_dir_all(img_dir).map_err(|e| crate::error::ApiError {
                    kind: crate::error::ErrorKind::Business,
                    code: None,
                    message: format!("创建图片目录失败 {}: {e}", img_dir.display()),
                    verify_type: None,
                    verify_uuid: None,
                })?;
            }
            let report = download_images_with_report(
                client,
                &note.images,
                Some(&note.image_hd_urls),
                img_dir,
                note_id,
                user_agent,
            )
            .await
            .map_err(|e| crate::error::ApiError {
                kind: crate::error::ErrorKind::Business,
                code: None,
                message: format!("图片下载失败（{note_id}）: {e}"),
                verify_type: None,
                verify_uuid: None,
            })?;
            for w in &report.warnings {
                eprintln!("[warn] {w}");
            }
            let ok = report.ok.clone();
            image_report = Some(report);
            ok
        }
        None => Vec::new(),
    };
    Ok(FetchedNote {
        note_id: note_id.to_string(),
        note,
        comments,
        big,
        image_report,
    })
}

/// 逐条取详情 + 评论 + 下图，汇总 Markdown。
///
/// 旧签名与旧行为保持不变（无条件下图），供既有调用方与
/// `tests/fetch_note_test.rs:644` / `:697` 两个风控用例继续使用。
pub async fn cmd_fetch(env: Option<&str>, dir: &str, picks: &str) -> i32 {
    cmd_fetch_with_opts(env, dir, picks, true).await
}

/// 目录挑选模式：仅当 `images`（`--images`）为真时才建 image client 并下图（§23.3 L2473）。
pub async fn cmd_fetch_with_opts(env: Option<&str>, dir: &str, picks: &str, images: bool) -> i32 {
    let dir_path = Path::new(dir);
    let feeds_text = match std::fs::read_to_string(dir_path.join("feeds.json")) {
        Ok(t) => t,
        Err(e) => {
            eprintln!(
                "读 feeds.json 失败 {}: {e}",
                dir_path.join("feeds.json").display()
            );
            return 1;
        }
    };
    let feeds: Vec<SearchRow> = match serde_json::from_str(&feeds_text) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("解析 feeds.json 失败: {e}");
            return 1;
        }
    };
    let picks = parse_picks(picks, feeds.len());
    if picks.is_empty() {
        println!("--picks 为空或越界；feeds 共 {} 条", feeds.len());
        return 2;
    }
    let img_dir = dir_path.join("图");
    // 仅 --images 时才建图片目录（§23.3 L2473）。
    let mkdir = if images {
        std::fs::create_dir_all(&img_dir)
    } else {
        Ok(())
    };
    if let Err(e) = mkdir {
        eprintln!("创建图片目录失败 {}: {e}", img_dir.display());
        return 1;
    }
    let mut session = match build_session(env) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    if let Err(e) = crate::session::bootstrap_typed(&mut session).await {
        eprintln!("{}", format_api_error_brief(&e));
        return crate::error::exit_code_of(&e);
    }
    let img_client = if images {
        match build_image_client() {
            Ok(c) => Some(c),
            Err(e) => {
                eprintln!("{e}");
                return 1;
            }
        }
    } else {
        None
    };
    let t0 = now_ms();
    let mut ok: Vec<FetchedNote> = Vec::new();
    let mut bad: Vec<String> = Vec::new();
    let mut stop_err: Option<(i32, String)> = None;
    for n in &picks {
        let row = &feeds[n - 1];
        let url = url_of(&row.id, &row.share);
        let ua = session.user_agent.clone();
        let fetched = match fetch_one_note(
            &mut session,
            img_client.as_ref(),
            &url,
            &row.id,
            &img_dir,
            CommentMode::AllStrict,
            &ua,
        )
        .await
        {
            Ok(f) => f,
            Err(e) => {
                let code = crate::error::exit_code_of(&e);
                if code == 3 || code == 5 {
                    stop_err = Some((code, format!("  [{n}] {}", format_api_error_brief(&e))));
                    break;
                }
                bad.push(format!("[{n}] {}", format_api_error_brief(&e)));
                continue;
            }
        };
        let title_src = if fetched.note.title.is_empty() {
            row.title.as_str()
        } else {
            fetched.note.title.as_str()
        };
        let title: String = title_src.chars().take(28).collect();
        println!(
            "  [{n}] {title} | 评论 {} 条 | 大图 {} 张",
            fetched.comments.len(),
            fetched.big.len()
        );
        ok.push(fetched);
    }
    let base = dir_path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut md: Vec<String> = vec![format!("# {base}"), String::new()];
    for (i, r) in ok.iter().enumerate() {
        md.push(note_to_markdown(&r.note, &r.comments, i + 1, &r.big));
    }
    let md_path = dir_path.join(format!("笔记-{}.md", safe_name(&base)));
    if let Err(e) = std::fs::write(&md_path, md.join("\n")) {
        eprintln!("写 Markdown 失败 {}: {e}", md_path.display());
        return 1;
    }
    println!("[md] {}", md_path.display());
    // manifest 在 笔记-*.md 成功写出之后写；写失败只 [warn]，不改本篇成功状态与退出码。
    //
    // 【偏离 Spec §23.2 字面，经主线程裁决保留】
    // Spec §23.2 只写了单一文件名 `images_manifest.json`，但批量目录模式下多篇笔记共用
    // 一个输出目录，共用单文件会互相覆盖、无法逐篇审计，故目录模式按 note_id 分文件：
    // `images_manifest-<note_id>.json`（note_id 经 `safe_note_id_for_file` 净化，无路径穿越）。
    // 单篇 `fetch --note` 仍写 `images_manifest.json`（见 `cmd_fetch_note`）。
    // 未传 `--images` 时 `image_report` 为 `None`，本循环不产出任何清单文件（§23.3 L2473）。
    for r in ok.iter() {
        if let Some(report) = &r.image_report {
            let file_name = format!("images_manifest-{}.json", safe_note_id_for_file(&r.note_id));
            match write_images_manifest(dir_path, &file_name, &r.note_id, report) {
                Ok(p) => println!("[images] {}", p.display()),
                Err(e) => eprintln!("[warn] {e}（不影响本篇正文）"),
            }
        }
    }
    if let Some((code, msg)) = stop_err {
        // 风控/登录失效：已成功篇目先落盘，再报错并以对应退出码终止后续篇目。
        eprintln!("{msg}");
        return code;
    }
    println!(
        "[完成 {:.1}s] 成功 {}/{}，失败 {}",
        (now_ms() - t0) as f64 / 1000.0,
        ok.len(),
        picks.len(),
        bad.len()
    );
    for b in &bad {
        println!("  {b}");
    }
    if bad.len() == picks.len() { 1 } else { 0 }
}

/// 合法的纯 note_id：长度 1..=32 且全部为 ASCII 字母数字。
fn is_valid_bare_note_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= 32 && s.chars().all(|c| c.is_ascii_alphanumeric())
}

fn looks_like_http_url(target: &str) -> bool {
    let lower = target.to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

/// 解析一个 target：URL 用 parse_note_url 提取 note_id/xsec_token；
/// 纯 ID（非空、仅 ASCII 字母数字、长度 1..=32）查 explicit_token 或缓存 token；
/// 两者都没有返回 Err 提示文案。返回 (note_id, xsec_token)。
pub fn resolve_note_target(
    target: &str,
    explicit_token: Option<&str>,
    cached_token: Option<&str>,
) -> Result<(String, String), String> {
    let trimmed = target.trim();
    if looks_like_http_url(trimmed) {
        let parsed = parse_note_url(trimmed);
        if !is_valid_bare_note_id(&parsed.note_id) {
            return Err(format!("笔记 URL 中的 note_id 非法: {trimmed}"));
        }
        for cand in [
            Some(parsed.xsec_token.as_str()),
            explicit_token,
            cached_token,
        ]
        .into_iter()
        .flatten()
        {
            let t = cand.trim();
            if !t.is_empty() {
                return Ok((parsed.note_id, t.to_string()));
            }
        }
        return Err(format!(
            "缺少 xsec_token：URL 未携带 token，本地也无缓存（{trimmed}）"
        ));
    }
    if !is_valid_bare_note_id(trimmed) {
        return Err(format!(
            "非法 note_id（仅允许 1..=32 位 ASCII 字母数字）: {target:?}"
        ));
    }
    for cand in [explicit_token, cached_token].into_iter().flatten() {
        let t = cand.trim();
        if !t.is_empty() {
            return Ok((trimmed.to_string(), t.to_string()));
        }
    }
    Err(format!(
        "缺少 xsec_token：note_id {trimmed} 不在本地索引中，请传完整 URL（带 xsec_token）或 --token"
    ))
}

pub struct FetchNoteOptions {
    pub targets: Vec<String>,
    pub token: Option<String>,
    pub comments: bool,
    pub images: bool,
    pub out_dir: Option<std::path::PathBuf>,
}

/// fetch --note 直读模式：只读拉笔记详情、可选第一页评论与图片并落盘。
pub async fn cmd_fetch_note(env: Option<&str>, opts: FetchNoteOptions) -> i32 {
    if opts.targets.is_empty() {
        eprintln!("参数错误：--note 至少指定一个笔记 URL 或 note_id");
        return 2;
    }
    if opts.token.is_some() && opts.targets.len() != 1 {
        eprintln!("参数错误：--token 仅在单个 --note 时可用");
        return 2;
    }
    let home_root = resolve_home(env);
    let mut resolved: Vec<(String, String)> = Vec::with_capacity(opts.targets.len());
    for target in &opts.targets {
        // 先从 target 提取候选 note_id 用于查缓存；非法格式在 resolve_note_target 中被拒绝。
        let trimmed = target.trim();
        let cache_key = if looks_like_http_url(trimmed) {
            parse_note_url(trimmed).note_id
        } else {
            trimmed.to_string()
        };
        let cached = lookup_cached_token(&home_root, &cache_key);
        let explicit = if opts.targets.len() == 1 {
            opts.token.as_deref()
        } else {
            None
        };
        match resolve_note_target(target, explicit, cached.as_deref()) {
            Ok(pair) => resolved.push(pair),
            Err(msg) => {
                eprintln!("{msg}");
                // 非法格式属本地参数错误（2）；合法 note_id/URL 但缺 token 属运行前置失败（1），且零网络。
                return if msg.starts_with("非法") || msg.starts_with("笔记 URL 中的 note_id 非法")
                {
                    2
                } else {
                    1
                };
            }
        }
    }

    let mut session = match build_session(env) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    if let Err(e) = crate::session::bootstrap_typed(&mut session).await {
        let code = crate::error::exit_code_of(&e);
        eprintln!("{}", format_api_error_brief(&e));
        return code;
    }

    let img_client = if opts.images {
        match build_image_client() {
            Ok(c) => Some(c),
            Err(e) => {
                eprintln!("{e}");
                return 1;
            }
        }
    } else {
        None
    };

    let multi = resolved.len() > 1;
    let total = resolved.len();
    // 多目标未指定 --out 时父目录只计算一次，所有子目录共享同一父目录。
    let multi_base: Option<String> = if multi && opts.out_dir.is_none() {
        Some(format!("note-multi-{}", now_stamp(Local::now())))
    } else {
        None
    };
    let mut ok_count = 0usize;
    let mut fail_count = 0usize;
    for (i, (note_id, token)) in resolved.iter().enumerate() {
        if i > 0 {
            tokio::time::sleep(Duration::from_millis(1500)).await;
        }
        let url = format!(
            "https://www.xiaohongshu.com/explore/{note_id}?xsec_token={token}&xsec_source=pc_search"
        );
        let dir = match &opts.out_dir {
            Some(base) => {
                if multi {
                    base.join(note_id)
                } else {
                    base.clone()
                }
            }
            None => match &multi_base {
                Some(base_name) => session.home.root.join(base_name).join(note_id),
                None => session
                    .home
                    .root
                    .join(format!("note-{note_id}-{}", now_stamp(Local::now()))),
            },
        };
        if let Err(e) = std::fs::create_dir_all(&dir) {
            fail_count += 1;
            eprintln!("创建目录失败 {}: {e}", dir.display());
            continue;
        }
        let img_dir = dir.join("images");
        let ua = session.user_agent.clone();
        let mode = if opts.comments {
            CommentMode::FirstPageTolerant
        } else {
            CommentMode::None
        };
        let fetched = match fetch_one_note(
            &mut session,
            img_client.as_ref(),
            &url,
            note_id,
            &img_dir,
            mode,
            &ua,
        )
        .await
        {
            Ok(f) => f,
            Err(e) => {
                let code = crate::error::exit_code_of(&e);
                if code == 5 || code == 3 {
                    eprintln!("  [{note_id}] {}", format_api_error_brief(&e));
                    return code;
                }
                fail_count += 1;
                eprintln!("  [{note_id}] {}", format_api_error_brief(&e));
                continue;
            }
        };
        let FetchedNote {
            note,
            comments,
            big,
            image_report,
            ..
        } = fetched;
        let write_result: Result<(), String> = (|| {
            let note_json = to_pretty_one_space(&serde_json::json!({
                "note": note,
                "comments": comments,
            }))?;
            let json_path = dir.join("note.json");
            std::fs::write(&json_path, note_json)
                .map_err(|e| format!("写 {} 失败: {e}", json_path.display()))?;
            let md = note_to_markdown(&note, &comments, 1, &big);
            let md_path = dir.join("笔记.md");
            std::fs::write(&md_path, md)
                .map_err(|e| format!("写 {} 失败: {e}", md_path.display()))?;
            Ok(())
        })();
        match write_result {
            Ok(()) => {
                // manifest 在 note.json 与 笔记.md 成功写出之后写；失败只 [warn]，不改本篇成功状态。
                if let Some(report) = &image_report {
                    match write_images_manifest(&dir, "images_manifest.json", note_id, report) {
                        Ok(p) => println!("[images] {}", p.display()),
                        Err(e) => eprintln!("[warn] {e}（不影响本篇正文）"),
                    }
                }
                if let Err(e) =
                    crate::token_index::save_single_token(&session.home.root, note_id, token)
                {
                    eprintln!("[warn] 更新 xsec_token 索引失败: {e}");
                }
                let title = if note.title.is_empty() {
                    "(无标题)"
                } else {
                    &note.title
                };
                println!(
                    "  [{}/{}] {} | 赞 {} | 评论 {} 条（落盘 {} 条） | 大图 {} 张",
                    ok_count + 1,
                    total,
                    title.chars().take(28).collect::<String>(),
                    note.liked,
                    note.comments,
                    comments.len(),
                    big.len()
                );
                println!("[dir] {}", dir.display());
                println!("[md] {}", dir.join("笔记.md").display());
                ok_count += 1;
            }
            Err(e) => {
                fail_count += 1;
                eprintln!("  [{note_id}] 落盘失败: {e}");
            }
        }
    }
    println!("[fetch --note 完成] 成功 {ok_count}/{total}，失败 {fail_count}");
    if fail_count == total { 1 } else { 0 }
}

/// 写 `images_manifest.json`（§23.2 L2452-2466）：顶层固定 4 键
/// `note_id` / `source_total` / `saved_count` / `images`（`images` 直接序列化 `manifest_entries`）。
/// 写失败只返回 `Err`，由调用方打 `[warn]`，绝不影响本篇正文成功状态。
fn write_images_manifest(
    dir: &Path,
    file_name: &str,
    note_id: &str,
    report: &DownloadImagesReport,
) -> Result<std::path::PathBuf, String> {
    let payload = serde_json::json!({
        "note_id": note_id,
        "source_total": report.manifest_entries.len(),
        "saved_count": report.ok.len(),
        "images": &report.manifest_entries,
    });
    let text = to_pretty_one_space(&payload)?;
    let path = dir.join(file_name);
    std::fs::write(&path, text).map_err(|e| format!("写 {} 失败: {e}", path.display()))?;
    Ok(path)
}

fn format_api_error_brief(e: &crate::error::ApiError) -> String {
    let mut s = e.message.clone();
    if let Some(vt) = &e.verify_type {
        s.push_str(&format!(" verify_type={vt}"));
    }
    if let Some(vu) = &e.verify_uuid {
        s.push_str(&format!(" verify_uuid={vu}"));
    }
    s
}

fn lookup_cached_token(home_root: &Path, note_id: &str) -> Option<String> {
    if !is_valid_bare_note_id(note_id) {
        return None;
    }
    crate::token_index::lookup_token(home_root, note_id)
}

/// 收集缺件清单：源码文件、cookies.json 及必需 cookie（a1 / web_session / gid）。
fn missing_deps(paths: &crate::config::Paths) -> Vec<String> {
    let mut missing: Vec<String> = Vec::new();
    let api_file = paths.spider.join("apis").join("xhs_pc_apis.py");
    if !api_file.exists() {
        missing.push(format!("源码: {}", paths.spider.display()));
    }
    if !paths.cookie.exists() {
        missing.push(format!("cookies: {}", paths.cookie.display()));
    } else {
        match read_cookies(&paths.cookie) {
            Ok(cookies) => {
                let has = |name: &str| {
                    cookies
                        .iter()
                        .any(|c| c.name == name && !c.value.is_empty())
                };
                if !has("a1") {
                    missing.push(format!("cookies: {}（缺 a1）", paths.cookie.display()));
                }
                if !has("web_session") {
                    missing.push(format!(
                        "cookies: {}（缺 web_session）",
                        paths.cookie.display()
                    ));
                }
                if !has("gid") {
                    missing.push(format!("cookies: {}（缺 gid）", paths.cookie.display()));
                }
            }
            Err(e) => missing.push(format!("cookies: {}（{e}）", paths.cookie.display())),
        }
    }
    missing
}

/// 只检查依赖是否就位（不联网）；缺件也退出 0。
pub fn cmd_check(env: Option<&str>) -> i32 {
    let paths = resolve_paths(env);
    let missing = missing_deps(&paths);
    if missing.is_empty() {
        println!("[check] 依赖就位（源码 + cookies）");
    } else {
        println!("[check] 缺件：\n  {}", missing.join("\n  "));
    }
    0
}

/// 纯函数自检。
pub fn selftest() -> i32 {
    assert_eq!(safe_name("a/b:c"), "a_b_c", "目录名要净化");
    assert_eq!(
        url_of("abc123", "tk"),
        "https://www.xiaohongshu.com/explore/abc123?xsec_token=tk",
        "URL 由 id + share 拼出"
    );
    let row = SearchRow {
        id: "abc123".to_string(),
        share: "tk".to_string(),
        title: "T".to_string(),
        user: "u".to_string(),
        r#type: "normal".to_string(),
        liked: 735,
        collected: 558,
        comments: 64,
        images: 5,
    };
    let line = row_line(1, &row);
    assert!(line.starts_with("[1] 收藏  558"), "清单行格式：{line}");
    assert!(line.contains("图  5"), "清单要带图片数");
    let note = Note {
        title: "T".to_string(),
        desc: "D".to_string(),
        user: "u".to_string(),
        ip: "天津".to_string(),
        r#type: "normal".to_string(),
        liked: 9,
        collected: 1,
        comments: 2,
        images: Vec::new(),
        tags: Vec::new(),
        image_hd_urls: Vec::new(),
    };
    let comments = vec![Comment {
        content: "高".to_string(),
        likes: 41,
        ip: "北京".to_string(),
        user: "a".to_string(),
        sub: vec![SubComment {
            content: "楼".to_string(),
            likes: 2,
            user: "b".to_string(),
            ..Default::default()
        }],
        ..Default::default()
    }];
    let md = note_to_markdown(&note, &comments, 1, &[("x.webp".to_string(), 190000)]);
    assert!(md.contains("## 1. T"), "md 要有标题行");
    assert!(md.contains("↳ b：楼"), "md 要带楼中楼");
    assert!(md.contains("x.webp"), "md 要列出已下载的大图");
    assert!(!md.contains("undefined"), "md 里不能出现 undefined");
    assert_eq!(
        resolve_home(Some("/tmp/x")),
        std::path::PathBuf::from("/tmp/x"),
        "XHS_HOME 优先"
    );
    assert!(
        resolve_home(None).ends_with(".xhs-search"),
        "缺 XHS_HOME 时回退到 home 下"
    );
    println!("[xhs-cli] selftest OK");
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Paths;
    use std::path::PathBuf;

    fn tmp_home(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("xhs-cli-cli-check-{}-{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("spider").join("apis")).unwrap();
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        std::fs::write(dir.join("spider").join("apis").join("xhs_pc_apis.py"), "").unwrap();
        dir
    }

    fn paths_of(dir: &Path) -> Paths {
        Paths {
            root: dir.to_path_buf(),
            spider: dir.join("spider"),
            cookie: dir.join("bin").join("cookies.json"),
        }
    }

    #[test]
    fn check_reports_missing_gid() {
        let dir = tmp_home("missing-gid");
        let paths = paths_of(&dir);
        std::fs::write(
            &paths.cookie,
            r#"{"cookies":[{"name":"a1","value":"v1"},{"name":"web_session","value":"v2"}]}"#,
        )
        .unwrap();
        let missing = missing_deps(&paths);
        assert_eq!(missing.len(), 1, "{missing:?}");
        assert!(missing[0].contains("缺 gid"), "{missing:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn safe_note_id_for_file_rejects_path_separators() {
        assert_eq!(safe_note_id_for_file("abc123"), "abc123");
        assert_eq!(safe_note_id_for_file("../etc/passwd"), "___etc_passwd");
        assert_eq!(safe_note_id_for_file("a\\b/c"), "a_b_c");
        assert_eq!(safe_note_id_for_file(".."), "note");
        assert_eq!(safe_note_id_for_file(""), "note");
        let out = safe_note_id_for_file("66aa11bb22cc33dd44ee55ff");
        assert_eq!(out, "66aa11bb22cc33dd44ee55ff");
    }

    #[test]
    fn check_passes_with_a1_web_session_and_gid() {
        let dir = tmp_home("complete");
        let paths = paths_of(&dir);
        std::fs::write(
            &paths.cookie,
            r#"{"cookies":[{"name":"a1","value":"v1"},{"name":"web_session","value":"v2"},{"name":"gid","value":"v3"}]}"#,
        )
        .unwrap();
        let missing = missing_deps(&paths);
        assert!(missing.is_empty(), "{missing:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
