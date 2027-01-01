//! Task 10：图片下载报告、images_manifest.json 与高清图优选测试（100% 离线）。
//! 契约来源：Spec §23.2 / §29.2 / §35.2 / §35.3 与 Ruling-11 / Ruling-13。

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use xhs_cli::cli::{
    DownloadImagesReport, IMAGE_MIN_BYTES, download_images, download_images_with_report,
    image_format, to_clean_abs_path,
};

// ---------- 图片字节构造（按 image_size 的固定偏移规则拼字节头） ----------

/// §35.3 L3199-3213 / Ruling-11：1242×1660 的 `VP8 ` 帧；总长由 `total` 指定。
fn webp_vp8_bytes(total: usize, marker: Option<&str>) -> Vec<u8> {
    assert!(total >= 70, "总长需容纳偏移 64 的顺序标记");
    let mut body = vec![0u8; total];
    body[0..4].copy_from_slice(b"RIFF");
    body[4..8].copy_from_slice(&((total - 8) as u32).to_le_bytes());
    body[8..12].copy_from_slice(b"WEBP");
    body[12..16].copy_from_slice(b"VP8 ");
    body[16..20].copy_from_slice(&((total - 20) as u32).to_le_bytes());
    body[23..26].copy_from_slice(&[0x9d, 0x01, 0x2a]);
    body[26..28].copy_from_slice(&(1242u16).to_le_bytes());
    body[28..30].copy_from_slice(&(1660u16).to_le_bytes());
    if let Some(m) = marker {
        body[64..64 + m.len()].copy_from_slice(m.as_bytes());
    }
    body
}

/// 最小 JPEG：FF D8 FF C0 + SOF0 段（seg_len=0x0011），image_size 可解析宽高。
fn jpeg_bytes(total: usize, width: u16, height: u16) -> Vec<u8> {
    let mut v = vec![0u8; total.max(32)];
    v[0..4].copy_from_slice(&[0xFF, 0xD8, 0xFF, 0xC0]);
    v[4..6].copy_from_slice(&0x0011u16.to_be_bytes());
    v[6] = 8;
    v[7..9].copy_from_slice(&height.to_be_bytes());
    v[9..11].copy_from_slice(&width.to_be_bytes());
    v
}

/// 最小 PNG：8 字节魔数 + IHDR 宽高（偏移 16..24）。
fn png_bytes(total: usize, width: u32, height: u32) -> Vec<u8> {
    let mut v = vec![0u8; total.max(24)];
    v[0..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
    v[16..20].copy_from_slice(&width.to_be_bytes());
    v[20..24].copy_from_slice(&height.to_be_bytes());
    v
}

/// 魔数合法（RIFF+WEBP）但 fourcc 未知 → image_size 解析失败。
fn webp_unknown_dimensions(total: usize) -> Vec<u8> {
    let mut v = vec![0u8; total.max(32)];
    let riff_size = (v.len() - 8) as u32;
    v[0..4].copy_from_slice(b"RIFF");
    v[4..8].copy_from_slice(&riff_size.to_le_bytes());
    v[8..12].copy_from_slice(b"WEBP");
    v[12..16].copy_from_slice(b"XXXX");
    v[16..20].copy_from_slice(&10u32.to_le_bytes());
    v
}

fn html_bytes(total: usize) -> Vec<u8> {
    let mut v = vec![b' '; total.max(64)];
    let head = b"<html><body>error</body></html>";
    v[..head.len()].copy_from_slice(head);
    v
}

// ---------- mock ----------

struct ImgMock {
    pub base_url: String,
    pub paths: Arc<Mutex<Vec<String>>>,
    pub uas: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Drop for ImgMock {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl ImgMock {
    fn count(&self, needle: &str) -> usize {
        self.paths
            .lock()
            .unwrap()
            .iter()
            .filter(|p| p.contains(needle))
            .count()
    }
    fn total(&self) -> usize {
        self.paths.lock().unwrap().len()
    }
}

/// 处理器签名：(method, path, base_url) -> (status, body)。
type Handler = Arc<dyn Fn(&str, &str, &str) -> (u16, Vec<u8>) + Send + Sync>;

fn spawn_mock(handler: Handler) -> ImgMock {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");
    let paths = Arc::new(Mutex::new(Vec::<String>::new()));
    let uas = Arc::new(Mutex::new(Vec::<String>::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let p2 = paths.clone();
    let u2 = uas.clone();
    let s2 = stop.clone();
    let b2 = base.clone();
    let handle = std::thread::spawn(move || {
        while !s2.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let p3 = p2.clone();
                    let u3 = u2.clone();
                    let h3 = handler.clone();
                    let b3 = b2.clone();
                    std::thread::spawn(move || {
                        stream.set_nonblocking(false).unwrap();
                        stream
                            .set_read_timeout(Some(Duration::from_secs(5)))
                            .unwrap();
                        let mut raw: Vec<u8> = Vec::new();
                        let mut buf = [0u8; 4096];
                        loop {
                            match stream.read(&mut buf) {
                                Ok(0) => break,
                                Ok(n) => {
                                    raw.extend_from_slice(&buf[..n]);
                                    if String::from_utf8_lossy(&raw).contains("\r\n\r\n") {
                                        break;
                                    }
                                }
                                Err(_) => break,
                            }
                        }
                        let text = String::from_utf8_lossy(&raw).to_string();
                        let first = text.lines().next().unwrap_or("");
                        let method = first.split_whitespace().next().unwrap_or("").to_string();
                        let path = first.split_whitespace().nth(1).unwrap_or("").to_string();
                        if let Some(ua) = text.lines().find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            if k.eq_ignore_ascii_case("user-agent") {
                                Some(v.trim().to_string())
                            } else {
                                None
                            }
                        }) {
                            u3.lock().unwrap().push(ua);
                        }
                        p3.lock().unwrap().push(path.clone());
                        let (status, body) = h3(&method, &path, &b3);
                        let status_line = match status {
                            200 => "200 OK".to_string(),
                            404 => "404 Not Found".to_string(),
                            other => format!("{other} Error"),
                        };
                        let ctype = if path.starts_with("/img/") || path.starts_with("/hd/") {
                            "image/webp"
                        } else {
                            "application/json"
                        };
                        let head = format!(
                            "HTTP/1.1 {status_line}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = stream.write_all(head.as_bytes());
                        let _ = stream.write_all(&body);
                        let _ = stream.flush();
                    });
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });
    ImgMock {
        base_url: base,
        paths,
        uas,
        stop,
        handle: Some(handle),
    }
}

/// 只服务图片端点的 mock：routes 为 (路径, (status, body))，未命中一律 404。
fn spawn_image_only(routes: Vec<(String, (u16, Vec<u8>))>) -> ImgMock {
    let routes = Arc::new(Mutex::new(routes));
    spawn_mock(Arc::new(move |_m: &str, path: &str, _base: &str| {
        let guard = routes.lock().unwrap();
        for (p, (status, body)) in guard.iter() {
            if path == p.as_str() || path.starts_with(&format!("{p}?")) {
                return (*status, body.clone());
            }
        }
        (404, b"not found".to_vec())
    }))
}

fn tmp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "xhs-img-manifest-{}-{tag}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

const UA: &str = "TestUA/1.0 (Mock)";

// ---------- A. 纯函数 ----------

#[test]
fn image_format_detects_jpg_png_webp_and_rejects_gif_and_html() {
    assert_eq!(image_format(&jpeg_bytes(2048, 640, 480)), Some("jpg"));
    assert_eq!(image_format(&png_bytes(2048, 800, 600)), Some("png"));
    assert_eq!(image_format(&webp_vp8_bytes(4096, None)), Some("webp"));
    assert_eq!(image_format(&webp_unknown_dimensions(2048)), Some("webp"));
    assert_eq!(
        image_format(b"GIF89a\x01\x00\x01\x00"),
        None,
        "GIF 不在白名单"
    );
    assert_eq!(
        image_format(&html_bytes(2048)),
        None,
        "HTML 假 200 必须被拒"
    );
    assert_eq!(
        image_format(b"RIFF\x00\x00\x00\x00WAVE"),
        None,
        "非 WEBP 的 RIFF 不是图片"
    );
    assert_eq!(image_format(b""), None);
}

#[test]
fn image_min_bytes_is_one_kilobyte_not_sixty_kilobytes() {
    assert_eq!(IMAGE_MIN_BYTES, 1024, "§35.2：删除 60KB 体积偏见");
}

#[test]
fn to_clean_abs_path_joins_relative_and_normalizes_dots_without_verbatim_prefix() {
    let cwd = std::env::current_dir().unwrap();
    let rel = to_clean_abs_path(Path::new("relative/dir"));
    assert!(rel.is_absolute(), "相对路径应转绝对: {rel:?}");
    assert_eq!(rel, cwd.join("relative").join("dir"));
    let dotted = to_clean_abs_path(Path::new("a/./b/../c"));
    assert_eq!(
        dotted,
        cwd.join("a").join("c"),
        "应消掉 . 与 ..：{dotted:?}"
    );
    let abs = cwd.join("x").join("..").join("y");
    assert_eq!(to_clean_abs_path(&abs), cwd.join("y"));
    for p in [rel, dotted, to_clean_abs_path(&abs)] {
        let s = p.display().to_string();
        assert!(!s.contains("\\?\\"), "path 不得含 verbatim 前缀: {s}");
    }
    let verbatim = PathBuf::from("\\\\?\\C:\\x\\y");
    let cleaned = to_clean_abs_path(&verbatim);
    assert!(
        !cleaned.display().to_string().contains("\\?\\"),
        "应剥掉 verbatim 前缀: {cleaned:?}"
    );
}

#[cfg(unix)]
#[test]
fn to_clean_abs_path_does_not_resolve_symlinks() {
    let root = tmp_dir("symlink");
    let real = root.join("real");
    std::fs::create_dir_all(&real).unwrap();
    let link = root.join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let out = to_clean_abs_path(&link.join("a.webp"));
    assert!(
        out.to_string_lossy().contains("link"),
        "不得解析符号链接: {out:?}"
    );
    assert!(
        !out.to_string_lossy().contains("real"),
        "不得解析符号链接: {out:?}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

// ---------- B. 报告结构 ----------

/// 3 张图里第 2 张 404：manifest 全长、按 index 升序，ok/failures/resolutions 同源派生。
#[tokio::test]
async fn report_manifest_entries_cover_every_source_index_and_derive_summaries() {
    let dir = tmp_dir("derive");
    let mock = spawn_image_only(vec![
        (
            "/img/1".to_string(),
            (200, webp_vp8_bytes(4096, Some("IMG01"))),
        ),
        (
            "/img/3".to_string(),
            (200, webp_vp8_bytes(4096, Some("IMG03"))),
        ),
    ]);
    let images: Vec<String> = (1..=3)
        .map(|i| format!("{}/img/{i}", mock.base_url))
        .collect();
    let client = xhs_cli::http::build_client().unwrap();
    let report = download_images_with_report(&client, &images, None, &dir, "noteX", UA)
        .await
        .unwrap();

    assert_eq!(
        report.manifest_entries.len(),
        3,
        "部分失败也必须全长: {report:?}"
    );
    let idx: Vec<usize> = report.manifest_entries.iter().map(|e| e.index).collect();
    assert_eq!(idx, vec![1, 2, 3]);
    assert!(report.manifest_entries[0].saved);
    assert!(
        !report.manifest_entries[1].saved,
        "第 2 张 404 应记 saved=false"
    );
    assert!(report.manifest_entries[2].saved);
    assert_eq!(report.manifest_entries[1].path, None);
    assert_eq!(report.manifest_entries[1].bytes, 0, "未收到字节记 0");
    let err = report.manifest_entries[1]
        .error
        .clone()
        .expect("失败项必须有 error");
    assert!(!err.is_empty(), "error 不得为空串");
    assert!(
        err.contains("404") || err.contains("下载失败"),
        "error 应写明原因: {err}"
    );
    assert_eq!(
        report.manifest_entries[0].error, None,
        "成功项 error 为 None"
    );

    let ok: Vec<(String, u64)> = report
        .manifest_entries
        .iter()
        .filter(|e| e.saved)
        .map(|e| (e.path.clone().unwrap(), e.bytes))
        .collect();
    assert_eq!(report.ok, ok, "ok 必须等于 saved 项按序 (path, bytes)");
    assert_eq!(report.ok.len(), 2);
    let failures: Vec<(usize, String, String)> = report
        .manifest_entries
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
    assert_eq!(
        report.failures, failures,
        "failures 必须等于未保存项按序 (index, url, error)"
    );
    assert_eq!(report.failures.len(), 1);
    assert_eq!(report.failures[0].0, 2, "失败项应记原帖位次 2");
    let resolutions: Vec<(usize, String)> = report
        .manifest_entries
        .iter()
        .filter(|e| e.saved)
        .map(|e| (e.index, e.resolution.clone()))
        .collect();
    assert_eq!(
        report.resolutions, resolutions,
        "resolutions 必须等于 saved 项按序"
    );
    assert_eq!(
        report.resolutions,
        vec![(1, "default".to_string()), (3, "default".to_string())]
    );

    assert!(dir.join("noteX-01.webp").is_file());
    assert!(!dir.join("noteX-02.webp").exists(), "失败位次不得落盘");
    assert!(dir.join("noteX-03.webp").is_file(), "第 3 张保持原序号");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 30720 字节（< 旧 60KB 阈值）且魔数合法 → 必须落盘并写全 10 个字段。
#[tokio::test]
async fn small_valid_webp_below_old_60kb_threshold_is_saved_with_full_fields() {
    let dir = tmp_dir("30kb");
    let body = webp_vp8_bytes(30720, None);
    assert_eq!(body.len(), 30720);
    assert!(body.len() < 60000, "本用例专门回归旧 60KB 阈值");
    let mock = spawn_image_only(vec![("/img/1".to_string(), (200, body))]);
    let images = vec![format!("{}/img/1", mock.base_url)];
    let client = xhs_cli::http::build_client().unwrap();
    let report = download_images_with_report(&client, &images, None, &dir, "noteS", UA)
        .await
        .unwrap();
    assert_eq!(report.ok.len(), 1, "30KB 合法 WebP 必须落盘: {report:?}");
    assert!(report.failures.is_empty());
    let e = &report.manifest_entries[0];
    assert_eq!(e.index, 1);
    assert!(e.saved);
    assert_eq!(e.bytes, 30720);
    assert_eq!(e.width, Some(1242), "Ruling-11：VP8 帧宽 1242");
    assert_eq!(e.height, Some(1660), "Ruling-11：VP8 帧高 1660");
    assert_eq!(e.format.as_deref(), Some("webp"));
    assert_eq!(e.error, None);
    assert_eq!(e.resolution, "default");
    let path = e.path.clone().expect("saved 项必须有 path");
    assert!(Path::new(&path).is_absolute(), "path 必须绝对: {path}");
    assert!(!path.contains("\\?\\"), "path 严禁 verbatim 前缀: {path}");
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 30720);
    let v = serde_json::to_value(e).unwrap();
    for key in [
        "index",
        "url",
        "saved",
        "path",
        "bytes",
        "width",
        "height",
        "format",
        "error",
        "resolution",
    ] {
        assert!(v.get(key).is_some(), "manifest 项缺字段 {key}: {v}");
    }
    assert_eq!(v.as_object().unwrap().len(), 10, "恰好 10 个字段: {v}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// HTML 假 200 / 体积过小 / GIF：全部拒绝落盘并写明原因。
#[tokio::test]
async fn html_fake_200_tiny_and_gif_are_rejected_with_explicit_errors() {
    let dir = tmp_dir("reject");
    let mut gif = vec![0u8; 2048];
    gif[0..6].copy_from_slice(b"GIF89a");
    let mock = spawn_image_only(vec![
        ("/img/1".to_string(), (200, jpeg_bytes(2048, 640, 480))),
        ("/img/2".to_string(), (200, html_bytes(2048))),
        ("/img/3".to_string(), (200, png_bytes(2048, 800, 600))),
        (
            "/img/4".to_string(),
            (200, webp_vp8_bytes(4096, None)[..400].to_vec()),
        ),
        ("/img/5".to_string(), (200, gif)),
    ]);
    let images: Vec<String> = (1..=5)
        .map(|i| format!("{}/img/{i}", mock.base_url))
        .collect();
    let client = xhs_cli::http::build_client().unwrap();
    let report = download_images_with_report(&client, &images, None, &dir, "noteR", UA)
        .await
        .unwrap();
    assert_eq!(report.manifest_entries.len(), 5);
    assert_eq!(report.ok.len(), 2, "只有第 1、3 张应落盘: {report:?}");
    assert_eq!(report.failures.len(), 3);
    assert_eq!(
        report.failures.iter().map(|f| f.0).collect::<Vec<_>>(),
        vec![2, 4, 5]
    );
    assert!(!dir.join("noteR-02.webp").exists() && !dir.join("noteR-02.jpg").exists());
    assert!(
        report.manifest_entries[1]
            .error
            .as_deref()
            .unwrap()
            .contains("格式"),
        "{report:?}"
    );
    let e4 = report.manifest_entries[3].error.clone().unwrap();
    assert!(
        e4.contains("体积过小") || e4.contains("1024"),
        "应写明体积过小: {e4}"
    );
    let e5 = report.manifest_entries[4].error.clone().unwrap();
    assert!(e5.contains("格式"), "GIF 应记格式原因: {e5}");
    assert_eq!(
        report.manifest_entries[4].format, None,
        "format 不得出现 gif"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 扩展名按魔数落（绝不硬编码 .webp、绝不按 URL 后缀猜）。
#[tokio::test]
async fn extensions_follow_magic_bytes_not_url_suffix() {
    let dir = tmp_dir("ext");
    let mock = spawn_image_only(vec![
        ("/img/1.webp".to_string(), (200, jpeg_bytes(2048, 640, 480))),
        ("/img/2.jpg".to_string(), (200, png_bytes(2048, 800, 600))),
        ("/img/3.png".to_string(), (200, webp_vp8_bytes(4096, None))),
    ]);
    let images = vec![
        format!("{}/img/1.webp", mock.base_url),
        format!("{}/img/2.jpg", mock.base_url),
        format!("{}/img/3.png", mock.base_url),
    ];
    let client = xhs_cli::http::build_client().unwrap();
    let report = download_images_with_report(&client, &images, None, &dir, "noteE", UA)
        .await
        .unwrap();
    assert_eq!(report.ok.len(), 3, "{report:?}");
    assert!(dir.join("noteE-01.jpg").is_file(), "JPEG 落 .jpg");
    assert!(dir.join("noteE-02.png").is_file(), "PNG 落 .png");
    assert!(dir.join("noteE-03.webp").is_file(), "WebP 落 .webp");
    assert_eq!(report.manifest_entries[0].format.as_deref(), Some("jpg"));
    assert_eq!(report.manifest_entries[1].format.as_deref(), Some("png"));
    assert_eq!(report.manifest_entries[2].format.as_deref(), Some("webp"));
    assert_eq!(report.manifest_entries[0].width, Some(640));
    assert_eq!(report.manifest_entries[1].width, Some(800));
    let _ = std::fs::remove_dir_all(&dir);
}

/// 尺寸解析失败：宽高为 None（JSON null）、记 warning，但不阻塞落盘。
#[tokio::test]
async fn unknown_dimensions_record_null_width_height_and_warning_without_blocking() {
    let dir = tmp_dir("nodim");
    let mock = spawn_image_only(vec![(
        "/img/1".to_string(),
        (200, webp_unknown_dimensions(2048)),
    )]);
    let images = vec![format!("{}/img/1", mock.base_url)];
    let client = xhs_cli::http::build_client().unwrap();
    let report = download_images_with_report(&client, &images, None, &dir, "noteN", UA)
        .await
        .unwrap();
    assert_eq!(report.ok.len(), 1, "尺寸未知不得阻塞落盘: {report:?}");
    let e = &report.manifest_entries[0];
    assert!(e.saved);
    assert_eq!(e.width, None);
    assert_eq!(e.height, None);
    assert_eq!(e.format.as_deref(), Some("webp"));
    let v = serde_json::to_value(e).unwrap();
    assert!(
        v.get("width").unwrap().is_null(),
        "width 应序列化为 null: {v}"
    );
    assert!(
        v.get("height").unwrap().is_null(),
        "height 应序列化为 null: {v}"
    );
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.contains('1') && w.contains("尺寸")),
        "warnings 应含第 1 张尺寸未知提示: {:?}",
        report.warnings
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 高清失败 → 仅对该位次串行回退 1 次默认 URL；请求计数 hd=1 / default=1。
#[tokio::test]
async fn hd_failure_falls_back_to_default_url_once() {
    let dir = tmp_dir("hd-fallback");
    let mock = spawn_image_only(vec![
        ("/hd/1".to_string(), (404, b"gone".to_vec())),
        ("/img/1".to_string(), (200, webp_vp8_bytes(2048, None))),
    ]);
    let images = vec![format!("{}/img/1", mock.base_url)];
    let hd = vec![format!("{}/hd/1", mock.base_url)];
    let client = xhs_cli::http::build_client().unwrap();
    let report = download_images_with_report(&client, &images, Some(&hd), &dir, "noteH", UA)
        .await
        .unwrap();
    assert_eq!(report.ok.len(), 1, "{report:?}");
    assert_eq!(report.resolutions, vec![(1, "default".to_string())]);
    assert_eq!(mock.count("/hd/1"), 1, "高清只请求 1 次");
    assert_eq!(mock.count("/img/1"), 1, "默认兜底只请求 1 次");
    // 回退成功后落盘文件来自默认 URL，清单 url 必须记实际请求的那个默认地址（§35.2 L3166）。
    assert_eq!(
        report.manifest_entries[0].url, images[0],
        "回退成功时 manifest url 应记默认 URL（最终实际请求的地址）"
    );
    assert_ne!(
        report.manifest_entries[0].url, hd[0],
        "回退成功时不得记从未落盘的高清地址"
    );
    assert!(
        report.warnings.iter().any(|w| w.contains("高清")),
        "应提示回退: {:?}",
        report.warnings
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 高清成功 → resolution = "hd"，且不再请求默认 URL。
#[tokio::test]
async fn hd_success_records_hd_resolution_without_default_request() {
    let dir = tmp_dir("hd-ok");
    let mock = spawn_image_only(vec![
        ("/hd/1".to_string(), (200, webp_vp8_bytes(2048, None))),
        ("/img/1".to_string(), (200, webp_vp8_bytes(2048, None))),
    ]);
    let images = vec![format!("{}/img/1", mock.base_url)];
    let hd = vec![format!("{}/hd/1", mock.base_url)];
    let client = xhs_cli::http::build_client().unwrap();
    let report = download_images_with_report(&client, &images, Some(&hd), &dir, "noteHD", UA)
        .await
        .unwrap();
    assert_eq!(report.resolutions, vec![(1, "hd".to_string())]);
    assert_eq!(mock.count("/img/1"), 0, "高清成功不得再请求默认 URL");
    // §35.2 L3166「url 为原请求 URL」：高清成功时实际请求的是 hd 地址，清单必须记它，
    // 否则拿清单复现下载会拿到另一个文件（无法审计高清来源）。
    assert_eq!(
        report.manifest_entries[0].url, hd[0],
        "resolution=hd 时 manifest url 必须是实际请求的高清 URL"
    );
    assert_ne!(
        report.manifest_entries[0].url, images[0],
        "resolution=hd 时 manifest url 不得记从未请求过的默认 URL"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// hd_candidates 长度不匹配 / 对应项为空串 → 该图直接走默认 URL。
#[tokio::test]
async fn mismatched_or_empty_hd_candidates_use_default_url() {
    let dir = tmp_dir("hd-mismatch");
    let dir2 = tmp_dir("hd-empty");
    let mock = spawn_image_only(vec![
        ("/img/1".to_string(), (200, webp_vp8_bytes(2048, None))),
        ("/img/2".to_string(), (200, webp_vp8_bytes(2048, None))),
    ]);
    let images: Vec<String> = (1..=2)
        .map(|i| format!("{}/img/{i}", mock.base_url))
        .collect();
    let client = xhs_cli::http::build_client().unwrap();
    let short = vec![format!("{}/hd/1", mock.base_url)];
    let r1 = download_images_with_report(&client, &images, Some(&short), &dir, "noteM", UA)
        .await
        .unwrap();
    assert_eq!(r1.ok.len(), 2, "{r1:?}");
    assert_eq!(
        r1.resolutions,
        vec![(1, "default".to_string()), (2, "default".to_string())]
    );
    assert_eq!(mock.count("/hd/"), 0, "长度不匹配时不得请求高清");
    let empty = vec![String::new(), format!("{}/hd/2", mock.base_url)];
    let r2 = download_images_with_report(&client, &images, Some(&empty), &dir2, "noteM2", UA)
        .await
        .unwrap();
    assert_eq!(r2.ok.len(), 2, "{r2:?}");
    assert_eq!(
        r2.resolutions[0],
        (1, "default".to_string()),
        "空串位次走默认"
    );
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&dir2);
}

/// 同一目录跑两次：第二次图片请求数为 0 且路径齐全（增量复用）。
#[tokio::test]
async fn second_run_reuses_local_cache_with_zero_image_requests() {
    let dir = tmp_dir("cache");
    let mock = spawn_image_only(vec![
        ("/hd/1".to_string(), (404, b"gone".to_vec())),
        (
            "/img/1".to_string(),
            (200, webp_vp8_bytes(4096, Some("IMG01"))),
        ),
    ]);
    let images = vec![format!("{}/img/1", mock.base_url)];
    let hd = vec![format!("{}/hd/1", mock.base_url)];
    let client = xhs_cli::http::build_client().unwrap();
    let first = download_images_with_report(&client, &images, Some(&hd), &dir, "noteC", UA)
        .await
        .unwrap();
    assert_eq!(first.resolutions, vec![(1, "default".to_string())]);
    let after_first = mock.total();
    assert!(after_first >= 1);
    let second = download_images_with_report(&client, &images, Some(&hd), &dir, "noteC", UA)
        .await
        .unwrap();
    assert_eq!(mock.total(), after_first, "第二次必须 0 图片请求");
    assert_eq!(second.ok.len(), 1, "{second:?}");
    assert_eq!(second.resolutions, vec![(1, "cached".to_string())]);
    assert_eq!(second.manifest_entries[0].bytes, 4096);
    assert_eq!(second.manifest_entries[0].width, Some(1242));
    assert_eq!(second.manifest_entries[0].format.as_deref(), Some("webp"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// manifest 的 url：含 token 类 query 时脱敏，普通 query 原样保留。
#[tokio::test]
async fn manifest_url_redacts_token_query_only() {
    let dir = tmp_dir("redact");
    let mock = spawn_image_only(vec![
        ("/img/1".to_string(), (200, webp_vp8_bytes(2048, None))),
        ("/img/2".to_string(), (200, webp_vp8_bytes(2048, None))),
    ]);
    let images = vec![
        format!(
            "{}/img/1?xsec_token=SECRET1&xsec_source=pc_search",
            mock.base_url
        ),
        format!("{}/img/2", mock.base_url),
    ];
    let client = xhs_cli::http::build_client().unwrap();
    let report = download_images_with_report(&client, &images, None, &dir, "noteU", UA)
        .await
        .unwrap();
    assert_eq!(report.ok.len(), 2, "{report:?}");
    let u1 = &report.manifest_entries[0].url;
    assert!(!u1.contains("SECRET1"), "token 值必须脱敏: {u1}");
    assert!(u1.contains("xsec_token=***"), "应保留 key 并掩码值: {u1}");
    let u2 = &report.manifest_entries[1].url;
    assert_eq!(u2, &images[1], "无 query 的 URL 原样保留: {u2}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 旧 download_images（5 参数）签名与返回不变，内部委托新函数。
#[tokio::test]
async fn legacy_download_images_delegates_and_preserves_order() {
    let dir = tmp_dir("legacy");
    let routes: Vec<(String, (u16, Vec<u8>))> = (1..=6)
        .map(|i| {
            (
                format!("/img/{i}"),
                (200, webp_vp8_bytes(30720, Some(&format!("IMG{i:02}")))),
            )
        })
        .collect();
    let mock = spawn_image_only(routes);
    let images: Vec<String> = (1..=6)
        .map(|i| format!("{}/img/{i}", mock.base_url))
        .collect();
    let client = xhs_cli::http::build_client().unwrap();
    let big: Vec<(String, u64)> = download_images(&client, &images, &dir, "note1", UA).await;
    assert_eq!(big.len(), 6, "6 张都应落盘: {big:?}");
    for i in 0..6 {
        let p = dir.join(format!("note1-{:02}.webp", i + 1));
        let bytes = std::fs::read(&p).unwrap_or_else(|e| panic!("缺 {}: {e}", p.display()));
        let marker = format!("IMG{:02}", i + 1);
        assert_eq!(
            &bytes[64..69],
            marker.as_bytes(),
            "顺序错位 {}",
            p.display()
        );
    }
    assert_eq!(mock.total(), 6, "应请求 6 次");
    assert!(
        mock.uas.lock().unwrap().iter().all(|u| u == UA),
        "应带传入 UA"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 空 images：manifest_entries / ok / failures / resolutions 全空，且不产生警告。
#[tokio::test]
async fn empty_image_list_yields_empty_report_without_warnings() {
    let dir = tmp_dir("empty");
    let client = xhs_cli::http::build_client().unwrap();
    let report: DownloadImagesReport =
        download_images_with_report(&client, &[], None, &dir, "noteZ", UA)
            .await
            .unwrap();
    assert!(report.manifest_entries.is_empty());
    assert!(report.ok.is_empty());
    assert!(report.failures.is_empty());
    assert!(report.resolutions.is_empty());
    assert!(
        report.warnings.is_empty(),
        "空数组不得产生警告: {:?}",
        report.warnings
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------- C. 端到端 images_manifest.json ----------

fn e2e_home(tag: &str) -> PathBuf {
    let home = tmp_dir(tag);
    std::fs::create_dir_all(home.join("bin")).unwrap();
    std::fs::write(
        home.join("bin").join("cookies.json"),
        r#"{"cookies":[{"name":"a1","value":"mock-a1"},{"name":"webBuild","value":"6.32.2"},{"name":"gid","value":"g1"},{"name":"web_session","value":"mock-ws"}]}"#,
    )
    .unwrap();
    home
}

fn feed_json(note_id: &str, images: &[serde_json::Value]) -> String {
    serde_json::json!({
        "success": true,
        "data": {"items": [{
            "id": note_id,
            "note_card": {
                "title": "带图标题",
                "desc": "Mock 正文",
                "type": "normal",
                "user": {"nickname": "作者"},
                "interact_info": {"liked_count": "10", "collected_count": "2", "comment_count": "3"},
                "image_list": images
            }
        }]}
    })
    .to_string()
}

fn run_fetch(home: &Path, args: &[&str], mock_url: &str) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_xhs-cli"));
    cmd.arg("fetch").args(args);
    cmd.env("XHS_HOME", home);
    cmd.env("USERPROFILE", home);
    cmd.env("HOME", home);
    cmd.env("XHS_EDITH_BASE_URL_OVERRIDE", mock_url);
    cmd.env(
        "XHS_DS_BASE_URL_OVERRIDE",
        format!("{mock_url}/api/sec/v1/ds?appId=xhs-pc-web"),
    );
    cmd.env("XHS_FETCH_NOTE_GAP_MS", "0");
    cmd.env("XHS_COMMENT_DELAY_MS", "0");
    cmd.env("XHS_PAGE_DELAY_MS", "0");
    cmd.env("XHS_SEARCH_PAGE_GAP_MS", "0");
    cmd.env("XHS_SEARCH_KEYWORD_GAP_MS", "0");
    cmd.output().expect("run xhs-cli fetch")
}

const NOTE_URL: &str =
    "https://www.xiaohongshu.com/explore/68abc123?xsec_token=ABxyz&xsec_source=pc_search";

/// 带 --images：manifest 顶层 4 键、每项 10 字段、path 绝对且无 verbatim 前缀。
#[test]
fn fetch_with_images_writes_manifest_after_note_artifacts() {
    let home = e2e_home("e2e-manifest");
    let out_dir = home.join("out");
    let mock = spawn_mock(Arc::new(move |_method: &str, path: &str, base: &str| {
        if path.starts_with("/api/sec/v1/ds") {
            (200, b"function getdss(){return '1700000000000';}".to_vec())
        } else if path.starts_with("/api/sns/web/v2/user/me") {
            (
                200,
                br#"{"success":true,"data":{"user_id":"mock-user-1"}}"#.to_vec(),
            )
        } else if path.starts_with("/api/sns/web/v1/feed") {
            let imgs = serde_json::json!([
                {"url_default": format!("{base}/img/1"), "info_list": [
                    {"image_scene": "WB_DFT", "url": format!("{base}/img/1")},
                    {"image_scene": "WB_PRV", "url": format!("{base}/img/1")}
                ]},
                {"url_default": format!("{base}/img/2")}
            ]);
            (
                200,
                feed_json("68abc123", imgs.as_array().unwrap()).into_bytes(),
            )
        } else if path == "/img/1" {
            (200, webp_vp8_bytes(30720, None))
        } else if path == "/img/2" {
            (200, jpeg_bytes(2048, 640, 480))
        } else if path.starts_with("/img/") || path.starts_with("/hd/") {
            (404, b"not found".to_vec())
        } else {
            (200, br#"{"success":true,"data":{}}"#.to_vec())
        }
    }));
    let out = run_fetch(
        &home,
        &[
            "--note",
            NOTE_URL,
            "--images",
            "--out",
            out_dir.to_str().unwrap(),
        ],
        &mock.base_url,
    );
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout={stdout} stderr={stderr}"
    );
    assert!(out_dir.join("note.json").is_file(), "note.json 应落盘");
    assert!(out_dir.join("笔记.md").is_file(), "笔记.md 应落盘");
    let manifest_path = out_dir.join("images_manifest.json");
    assert!(
        manifest_path.is_file(),
        "应写 images_manifest.json: stderr={stderr}"
    );
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&manifest_path).unwrap()).unwrap();
    let obj = v.as_object().unwrap();
    for key in ["note_id", "source_total", "saved_count", "images"] {
        assert!(obj.contains_key(key), "manifest 顶层缺 {key}: {v}");
    }
    assert_eq!(obj.len(), 4, "顶层固定 4 键: {v}");
    assert_eq!(v["note_id"], "68abc123");
    assert_eq!(v["source_total"], 2);
    assert_eq!(v["saved_count"], 2, "{v}");
    let images = v["images"].as_array().unwrap();
    assert_eq!(images.len(), 2);
    for (i, item) in images.iter().enumerate() {
        assert_eq!(item["index"], i + 1);
        assert_eq!(item["saved"], true);
        assert_eq!(item["bytes"], if i == 0 { 30720 } else { 2048 });
        assert_eq!(item["error"], serde_json::Value::Null);
        let p = item["path"].as_str().expect("path 必须是字符串");
        assert!(Path::new(p).is_absolute(), "path 必须绝对: {p}");
        assert!(!p.contains("\\?\\"), "path 严禁 verbatim 前缀: {p}");
        assert!(Path::new(p).is_file(), "path 应指向真实文件: {p}");
        assert!(["jpg", "png", "webp"].contains(&item["format"].as_str().unwrap()));
        let o = item.as_object().unwrap();
        for key in [
            "index",
            "url",
            "saved",
            "path",
            "bytes",
            "width",
            "height",
            "format",
            "error",
            "resolution",
        ] {
            assert!(o.contains_key(key), "第 {} 项缺 {key}: {item}", i + 1);
        }
        assert_eq!(o.len(), 10, "每项恰好 10 个字段: {item}");
    }
    assert_eq!(images[0]["width"], 1242);
    assert_eq!(images[0]["height"], 1660);
    assert_eq!(images[0]["format"], "webp");
    assert_eq!(images[1]["format"], "jpg");
    // note.json 不塞 manifest 相关新键（manifest 是独立文件）。
    let note_json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(out_dir.join("note.json")).unwrap()).unwrap();
    let top: Vec<&str> = note_json
        .as_object()
        .unwrap()
        .keys()
        .map(|k| k.as_str())
        .collect();
    assert!(
        top.contains(&"note") && top.contains(&"comments"),
        "note.json 缺基础键: {top:?}"
    );
    for forbidden in ["images_manifest", "images_index", "manifest"] {
        assert!(
            !top.contains(&forbidden),
            "note.json 不得新增 {forbidden} 键: {top:?}"
        );
    }
    let m_note = std::fs::metadata(out_dir.join("note.json"))
        .unwrap()
        .modified()
        .unwrap();
    let m_manifest = std::fs::metadata(&manifest_path)
        .unwrap()
        .modified()
        .unwrap();
    assert!(m_manifest >= m_note, "manifest 必须在 note.json 之后写");
    let _ = std::fs::remove_dir_all(&home);
}

/// 不带 --images：不写 manifest、不建 image client、图片端点 0 请求。
#[test]
fn fetch_without_images_writes_no_manifest_and_makes_zero_image_requests() {
    let home = e2e_home("e2e-noimages");
    let out_dir = home.join("out");
    let mock = spawn_mock(Arc::new(move |_method: &str, path: &str, base: &str| {
        if path.starts_with("/api/sec/v1/ds") {
            (200, b"function getdss(){return '1700000000000';}".to_vec())
        } else if path.starts_with("/api/sns/web/v2/user/me") {
            (
                200,
                br#"{"success":true,"data":{"user_id":"mock-user-1"}}"#.to_vec(),
            )
        } else if path.starts_with("/api/sns/web/v1/feed") {
            let imgs = serde_json::json!([{"url_default": format!("{base}/img/1")}]);
            (
                200,
                feed_json("68abc123", imgs.as_array().unwrap()).into_bytes(),
            )
        } else if path.starts_with("/img/") {
            (200, webp_vp8_bytes(4096, None))
        } else {
            (200, br#"{"success":true,"data":{}}"#.to_vec())
        }
    }));
    let out = run_fetch(
        &home,
        &["--note", NOTE_URL, "--out", out_dir.to_str().unwrap()],
        &mock.base_url,
    );
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout={stdout} stderr={stderr}"
    );
    assert!(out_dir.join("note.json").is_file());
    assert!(
        !out_dir.join("images_manifest.json").exists(),
        "不传 --images 不得写 manifest"
    );
    assert_eq!(mock.count("/img/"), 0, "不传 --images 不得发图片请求");
    let _ = std::fs::remove_dir_all(&home);
}

/// images 为空数组：manifest 仍写，source_total/saved_count 为 0、images 为 []，且无警告。
#[test]
fn fetch_with_empty_images_writes_empty_manifest_without_warnings() {
    let home = e2e_home("e2e-empty");
    let out_dir = home.join("out");
    let mock = spawn_mock(Arc::new(move |_method: &str, path: &str, _base: &str| {
        if path.starts_with("/api/sec/v1/ds") {
            (200, b"function getdss(){return '1700000000000';}".to_vec())
        } else if path.starts_with("/api/sns/web/v2/user/me") {
            (
                200,
                br#"{"success":true,"data":{"user_id":"mock-user-1"}}"#.to_vec(),
            )
        } else if path.starts_with("/api/sns/web/v1/feed") {
            (200, feed_json("68abc123", &[]).into_bytes())
        } else {
            (200, br#"{"success":true,"data":{}}"#.to_vec())
        }
    }));
    let out = run_fetch(
        &home,
        &[
            "--note",
            NOTE_URL,
            "--images",
            "--out",
            out_dir.to_str().unwrap(),
        ],
        &mock.base_url,
    );
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout={stdout} stderr={stderr}"
    );
    let v: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(out_dir.join("images_manifest.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(v["source_total"], 0);
    assert_eq!(v["saved_count"], 0);
    assert_eq!(v["images"], serde_json::json!([]));
    assert!(!stderr.contains("[warn]"), "空数组不得产生警告: {stderr}");
    let _ = std::fs::remove_dir_all(&home);
}

/// 3 张图第 2 张 404：saved_count 2、失败项留在清单，正文照常落盘且退出码 0。
#[test]
fn fetch_partial_image_failure_still_writes_note_json_and_markdown() {
    let home = e2e_home("e2e-partial");
    let out_dir = home.join("out");
    let mock = spawn_mock(Arc::new(move |_method: &str, path: &str, base: &str| {
        if path.starts_with("/api/sec/v1/ds") {
            (200, b"function getdss(){return '1700000000000';}".to_vec())
        } else if path.starts_with("/api/sns/web/v2/user/me") {
            (
                200,
                br#"{"success":true,"data":{"user_id":"mock-user-1"}}"#.to_vec(),
            )
        } else if path.starts_with("/api/sns/web/v1/feed") {
            let imgs = serde_json::json!([
                {"url_default": format!("{base}/img/1")},
                {"url_default": format!("{base}/img/2")},
                {"url_default": format!("{base}/img/3")}
            ]);
            (
                200,
                feed_json("68abc123", imgs.as_array().unwrap()).into_bytes(),
            )
        } else if path == "/img/1" || path == "/img/3" {
            (200, webp_vp8_bytes(4096, None))
        } else if path == "/img/2" {
            (404, b"gone".to_vec())
        } else {
            (200, br#"{"success":true,"data":{}}"#.to_vec())
        }
    }));
    let out = run_fetch(
        &home,
        &[
            "--note",
            NOTE_URL,
            "--images",
            "--out",
            out_dir.to_str().unwrap(),
        ],
        &mock.base_url,
    );
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert_eq!(
        out.status.code(),
        Some(0),
        "部分图片失败不得改退出码: stdout={stdout} stderr={stderr}"
    );
    assert!(out_dir.join("note.json").is_file(), "note.json 照常落盘");
    assert!(out_dir.join("笔记.md").is_file(), "笔记.md 照常落盘");
    let v: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(out_dir.join("images_manifest.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(v["source_total"], 3);
    assert_eq!(v["saved_count"], 2, "{v}");
    let images = v["images"].as_array().unwrap();
    assert_eq!(images.len(), 3, "失败项也必须留在清单里");
    assert_eq!(images[1]["saved"], false);
    assert_eq!(images[1]["path"], serde_json::Value::Null);
    assert!(
        !images[1]["error"].as_str().unwrap().is_empty(),
        "error 不得为空: {v}"
    );
    assert!(
        stderr.contains("第 2 张"),
        "stderr 应明确指出缺第 2 张: {stderr}"
    );
    let _ = std::fs::remove_dir_all(&home);
}

/// manifest 写失败只打 [warn]，本篇正文仍算成功（把 manifest 路径占成目录使写入必失败）。
#[test]
fn manifest_write_failure_only_warns_and_keeps_exit_code_zero() {
    let home = e2e_home("e2e-manifest-fail");
    let out_dir = home.join("out");
    std::fs::create_dir_all(out_dir.join("images_manifest.json")).unwrap();
    let mock = spawn_mock(Arc::new(move |_method: &str, path: &str, base: &str| {
        if path.starts_with("/api/sec/v1/ds") {
            (200, b"function getdss(){return '1700000000000';}".to_vec())
        } else if path.starts_with("/api/sns/web/v2/user/me") {
            (
                200,
                br#"{"success":true,"data":{"user_id":"mock-user-1"}}"#.to_vec(),
            )
        } else if path.starts_with("/api/sns/web/v1/feed") {
            let imgs = serde_json::json!([{"url_default": format!("{base}/img/1")}]);
            (
                200,
                feed_json("68abc123", imgs.as_array().unwrap()).into_bytes(),
            )
        } else if path.starts_with("/img/") {
            (200, webp_vp8_bytes(4096, None))
        } else {
            (200, br#"{"success":true,"data":{}}"#.to_vec())
        }
    }));
    let out = run_fetch(
        &home,
        &[
            "--note",
            NOTE_URL,
            "--images",
            "--out",
            out_dir.to_str().unwrap(),
        ],
        &mock.base_url,
    );
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert_eq!(
        out.status.code(),
        Some(0),
        "manifest 写失败不得改退出码: stdout={stdout} stderr={stderr}"
    );
    assert!(
        out_dir.join("note.json").is_file(),
        "正文仍应落盘: {stderr}"
    );
    assert!(out_dir.join("笔记.md").is_file(), "正文仍应落盘: {stderr}");
    assert!(stderr.contains("[warn]"), "应打 [warn]: {stderr}");
    let _ = std::fs::remove_dir_all(&home);
}
// ---------- D. 目录模式（`fetch <目录> --picks`）manifest 分文件 ----------
//
// 目录模式多篇笔记共用一个输出目录，清单按 note_id 分文件
// `images_manifest-<note_id>.json`（偏离 Spec §23.2 字面，经主线程裁决保留）。

/// 记录完整请求（method / path / body）的 mock：目录模式的 feed 请求是 POST，
/// 必须靠 body 里的 `source_note_id` 区分笔记。
struct DirMock {
    base_url: String,
    requests: Arc<Mutex<Vec<(String, String, String)>>>,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl DirMock {
    fn count_path(&self, needle: &str) -> usize {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, p, _)| p.contains(needle))
            .count()
    }
}

impl Drop for DirMock {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// 处理器签名：(method, path, body, base_url) -> (status, body)。
type DirHandler = Arc<dyn Fn(&str, &str, &str, &str) -> (u16, Vec<u8>) + Send + Sync>;

fn spawn_dir_mock(handler: DirHandler) -> DirMock {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");
    let requests = Arc::new(Mutex::new(Vec::<(String, String, String)>::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let r2 = requests.clone();
    let s2 = stop.clone();
    let b2 = base.clone();
    let handle = std::thread::spawn(move || {
        while !s2.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let r3 = r2.clone();
                    let h3 = handler.clone();
                    let b3 = b2.clone();
                    std::thread::spawn(move || {
                        stream.set_nonblocking(false).unwrap();
                        stream
                            .set_read_timeout(Some(Duration::from_secs(5)))
                            .unwrap();
                        let mut raw: Vec<u8> = Vec::new();
                        let mut buf = [0u8; 4096];
                        loop {
                            match stream.read(&mut buf) {
                                Ok(0) => break,
                                Ok(n) => {
                                    raw.extend_from_slice(&buf[..n]);
                                    let text = String::from_utf8_lossy(&raw).to_string();
                                    let Some(pos) = text.find("\r\n\r\n") else {
                                        continue;
                                    };
                                    let mut cl = 0usize;
                                    for line in text[..pos].lines() {
                                        if let Some((k, v)) = line.split_once(':') {
                                            if k.eq_ignore_ascii_case("content-length") {
                                                cl = v.trim().parse().unwrap_or(0);
                                            }
                                        }
                                    }
                                    if raw.len() >= pos + 4 + cl {
                                        break;
                                    }
                                }
                                Err(_) => break,
                            }
                        }
                        let text = String::from_utf8_lossy(&raw).to_string();
                        let first = text.lines().next().unwrap_or("");
                        let method = first.split_whitespace().next().unwrap_or("").to_string();
                        let path = first.split_whitespace().nth(1).unwrap_or("").to_string();
                        let body = text.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
                        r3.lock()
                            .unwrap()
                            .push((method.clone(), path.clone(), body.clone()));
                        let (status, resp) = h3(&method, &path, &body, &b3);
                        let status_line = match status {
                            200 => "200 OK".to_string(),
                            404 => "404 Not Found".to_string(),
                            other => format!("{other} Error"),
                        };
                        let ctype = if path.starts_with("/img/") {
                            "image/webp"
                        } else {
                            "application/json"
                        };
                        let head = format!(
                            "HTTP/1.1 {status_line}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            resp.len()
                        );
                        let _ = stream.write_all(head.as_bytes());
                        let _ = stream.write_all(&resp);
                        let _ = stream.flush();
                    });
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });
    DirMock {
        base_url: base,
        requests,
        stop,
        handle: Some(handle),
    }
}

fn dir_search_row(id: &str, share: &str, title: &str) -> xhs_cli::api::SearchRow {
    xhs_cli::api::SearchRow {
        id: id.to_string(),
        share: share.to_string(),
        title: title.to_string(),
        user: "作者".to_string(),
        r#type: "normal".to_string(),
        liked: 0,
        collected: 0,
        comments: 0,
        images: 0,
        ..Default::default()
    }
}

fn run_fetch_dir(
    home: &Path,
    dir: &Path,
    picks: &str,
    mock_url: &str,
    images: bool,
) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_xhs-cli"));
    cmd.arg("fetch").arg(dir).arg("--picks").arg(picks);
    if images {
        cmd.arg("--images");
    }
    cmd.env("XHS_HOME", home);
    cmd.env("USERPROFILE", home);
    cmd.env("HOME", home);
    cmd.env("XHS_EDITH_BASE_URL_OVERRIDE", mock_url);
    cmd.env(
        "XHS_DS_BASE_URL_OVERRIDE",
        format!("{mock_url}/api/sec/v1/ds?appId=xhs-pc-web"),
    );
    cmd.env("XHS_FETCH_NOTE_GAP_MS", "0");
    cmd.env("XHS_COMMENT_DELAY_MS", "0");
    cmd.env("XHS_PAGE_DELAY_MS", "0");
    cmd.output().expect("run xhs-cli fetch dir")
}

/// 目录模式 `--images`：每篇笔记各写一份 `images_manifest-<note_id>.json`，互不覆盖。
#[test]
fn dir_mode_with_images_writes_per_note_manifest_files() {
    let home = e2e_home("dir-manifest");
    let dir = home.join("feeds-dir");
    std::fs::create_dir_all(&dir).unwrap();
    let rows = vec![
        dir_search_row("noteA", "tokA", "甲篇"),
        dir_search_row("noteB", "tokB", "乙篇"),
    ];
    std::fs::write(
        dir.join("feeds.json"),
        serde_json::to_string(&rows).unwrap(),
    )
    .unwrap();
    let mock = spawn_dir_mock(Arc::new(
        move |_m: &str, path: &str, body: &str, base: &str| {
            if path.starts_with("/api/sec/v1/ds") {
                (200, b"function getdss(){return '1700000000000';}".to_vec())
            } else if path.starts_with("/api/sns/web/v2/user/me") {
                (
                    200,
                    br#"{"success":true,"data":{"user_id":"mock-user-1"}}"#.to_vec(),
                )
            } else if path.starts_with("/api/sns/web/v1/feed") {
                let id = serde_json::from_str::<serde_json::Value>(body)
                    .ok()
                    .and_then(|v| {
                        v.get("source_note_id")
                            .and_then(|x| x.as_str())
                            .map(str::to_string)
                    })
                    .unwrap_or_default();
                let imgs = if id == "noteA" {
                    serde_json::json!([
                        {"url_default": format!("{base}/img/a1")},
                        {"url_default": format!("{base}/img/a2")}
                    ])
                } else {
                    serde_json::json!([{"url_default": format!("{base}/img/b1")}])
                };
                (200, feed_json(&id, imgs.as_array().unwrap()).into_bytes())
            } else if path.starts_with("/api/sns/web/v2/comment/page") {
                (
                    200,
                    br#"{"success":true,"data":{"has_more":false,"comments":[]}}"#.to_vec(),
                )
            } else if path.starts_with("/img/") {
                // Ruling-11：30720 字节 1242×1660 的 VP8 帧（沿用既有构造，不引入新图片）。
                (200, webp_vp8_bytes(30720, None))
            } else {
                (200, br#"{"success":true,"data":{}}"#.to_vec())
            }
        },
    ));
    let out = run_fetch_dir(&home, &dir, "1,2", &mock.base_url, true);
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout={stdout} stderr={stderr}"
    );

    // ① 文件名按 note_id 分文件。
    let a = dir.join("images_manifest-noteA.json");
    let b = dir.join("images_manifest-noteB.json");
    assert!(a.is_file(), "应写 images_manifest-noteA.json: {stderr}");
    assert!(b.is_file(), "应写 images_manifest-noteB.json: {stderr}");
    assert!(
        !dir.join("images_manifest.json").exists(),
        "目录模式不得写无 note_id 后缀的单文件（多篇会互相覆盖）"
    );

    // ② 多篇笔记各自清单互不覆盖：note_id / source_total 各自独立。
    let va: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&a).unwrap()).unwrap();
    let vb: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&b).unwrap()).unwrap();
    assert_eq!(va["note_id"], "noteA", "{va}");
    assert_eq!(vb["note_id"], "noteB", "{vb}");
    assert_eq!(va["source_total"], 2, "甲篇 2 张图: {va}");
    assert_eq!(vb["source_total"], 1, "乙篇 1 张图: {vb}");
    assert_eq!(va["saved_count"], 2, "{va}");
    assert_eq!(vb["saved_count"], 1, "{vb}");
    for (v, tag) in [(&va, "noteA"), (&vb, "noteB")] {
        for (i, item) in v["images"].as_array().unwrap().iter().enumerate() {
            assert_eq!(item["index"], i + 1);
            assert_eq!(item["saved"], true, "{tag}: {item}");
            assert_eq!(item["bytes"], 30720, "{tag}: {item}");
            assert_eq!(item["resolution"], "default", "{tag}: {item}");
            let p = item["path"].as_str().expect("path 必须是字符串");
            assert!(Path::new(p).is_absolute(), "path 必须绝对: {p}");
            assert!(!p.contains("\\?\\"), "path 严禁 verbatim 前缀: {p}");
            assert!(Path::new(p).is_file(), "path 应指向真实文件: {p}");
        }
    }
    let _ = std::fs::remove_dir_all(&home);
}

/// 目录模式不传 `--images`：不产生任何清单文件、不建 `图/` 目录、0 图片请求（§23.3 L2473）。
#[test]
fn dir_mode_without_images_writes_no_manifest_and_makes_zero_image_requests() {
    let home = e2e_home("dir-noimg");
    let dir = home.join("feeds-noimg");
    std::fs::create_dir_all(&dir).unwrap();
    let rows = vec![dir_search_row("noteA", "tokA", "甲篇")];
    std::fs::write(
        dir.join("feeds.json"),
        serde_json::to_string(&rows).unwrap(),
    )
    .unwrap();
    let mock = spawn_dir_mock(Arc::new(
        move |_m: &str, path: &str, body: &str, base: &str| {
            if path.starts_with("/api/sec/v1/ds") {
                (200, b"function getdss(){return '1700000000000';}".to_vec())
            } else if path.starts_with("/api/sns/web/v2/user/me") {
                (
                    200,
                    br#"{"success":true,"data":{"user_id":"mock-user-1"}}"#.to_vec(),
                )
            } else if path.starts_with("/api/sns/web/v1/feed") {
                let id = serde_json::from_str::<serde_json::Value>(body)
                    .ok()
                    .and_then(|v| {
                        v.get("source_note_id")
                            .and_then(|x| x.as_str())
                            .map(str::to_string)
                    })
                    .unwrap_or_default();
                let imgs = serde_json::json!([{"url_default": format!("{base}/img/a1")}]);
                (200, feed_json(&id, imgs.as_array().unwrap()).into_bytes())
            } else if path.starts_with("/api/sns/web/v2/comment/page") {
                (
                    200,
                    br#"{"success":true,"data":{"has_more":false,"comments":[]}}"#.to_vec(),
                )
            } else if path.starts_with("/img/") {
                (200, webp_vp8_bytes(30720, None))
            } else {
                (200, br#"{"success":true,"data":{}}"#.to_vec())
            }
        },
    ));
    let out = run_fetch_dir(&home, &dir, "1", &mock.base_url, false);
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout={stdout} stderr={stderr}"
    );
    let manifests: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("images_manifest"))
        .collect();
    assert!(
        manifests.is_empty(),
        "未传 --images 不得产生任何清单文件: {manifests:?}"
    );
    assert!(!dir.join("图").exists(), "未传 --images 不得创建图片目录");
    assert_eq!(
        mock.count_path("/img/"),
        0,
        "未传 --images 不得发起任何图片请求"
    );
    let _ = std::fs::remove_dir_all(&home);
}

/// Task 10：本地写盘失败（落盘错误）绝不回退默认 URL（不额外发图片请求）。
#[tokio::test]
async fn local_write_failure_does_not_fallback_to_default_url() {
    let dir = tmp_dir("local-write-fail");
    let mock = spawn_image_only(vec![
        ("/hd/1".to_string(), (200, webp_vp8_bytes(2048, None))),
        ("/img/1".to_string(), (200, webp_vp8_bytes(2048, None))),
    ]);
    // 目标文件名由 safe_note_id_for_file("noteFail") + "-01.webp" 决定；先建同名空目录，
    // 让原子 rename 覆盖失败，同时 probe_cached 读目录失败会跳过缓存。
    std::fs::create_dir_all(dir.join("noteFail-01.webp")).unwrap();
    let images = vec![format!("{}/img/1", mock.base_url)];
    let hd = vec![format!("{}/hd/1", mock.base_url)];
    let client = xhs_cli::http::build_client().unwrap();
    let report = download_images_with_report(&client, &images, Some(&hd), &dir, "noteFail", UA)
        .await
        .unwrap();
    assert_eq!(report.manifest_entries.len(), 1, "{report:?}");
    let e = &report.manifest_entries[0];
    assert!(!e.saved, "写盘失败必须记为未保存: {e:?}");
    let err = e.error.clone().unwrap_or_default();
    assert!(err.contains("失败"), "错误应含「失败」: {err}");
    assert!(!err.contains("均失败"), "写盘失败不是双 URL 失败: {err}");
    assert_eq!(mock.count("/hd/1"), 1, "高清只请求 1 次");
    assert_eq!(mock.count("/img/1"), 0, "本地写盘失败不得回退默认 URL");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Task 10：3-worker 窗口流水线——慢的第 1 张不阻塞后续位次（旧 chunks(3) 批次栅栏会让 /img/3 等到整批完成）。
#[tokio::test]
async fn window_pipeline_slides_past_slow_first_item() {
    let dir = tmp_dir("window-pipeline");
    let first_started = Arc::new(AtomicBool::new(false));
    let fourth_arrived = Arc::new(AtomicBool::new(false));
    let fourth_before_first_done = Arc::new(AtomicBool::new(false));
    let fs = first_started.clone();
    let fa = fourth_arrived.clone();
    let fb = fourth_before_first_done.clone();
    let mock = spawn_mock(Arc::new(move |_m: &str, path: &str, _base: &str| {
        if path.ends_with("/img/0") {
            fs.store(true, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(500));
            if fa.load(Ordering::SeqCst) {
                fb.store(true, Ordering::SeqCst);
            }
        } else if path.ends_with("/img/3") {
            fa.store(true, Ordering::SeqCst);
        }
        (200, webp_vp8_bytes(2048, None))
    }));
    let images: Vec<String> = (0..5).map(|i| format!("{}/img/{i}", mock.base_url)).collect();
    let client = xhs_cli::http::build_client().unwrap();
    let report = download_images_with_report(&client, &images, None, &dir, "noteWin", UA)
        .await
        .unwrap();
    assert!(first_started.load(Ordering::SeqCst), "第 1 张应已开始");
    assert!(
        fourth_before_first_done.load(Ordering::SeqCst),
        "第 4 张（/img/3）应在第 1 张（/img/0）完成前就已发起——窗口流水线不得被慢项阻塞"
    );
    assert_eq!(report.ok.len(), 5, "{report:?}");
    let idx: Vec<usize> = report.manifest_entries.iter().map(|e| e.index).collect();
    assert_eq!(idx, vec![1, 2, 3, 4, 5], "清单严格保序");
    for e in &report.manifest_entries {
        assert!(e.saved, "{e:?}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
