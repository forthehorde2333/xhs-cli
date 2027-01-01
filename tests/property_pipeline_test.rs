//! Task 12: 关键词清洗、has_more 解析与图片 manifest 的属性测试（零新依赖，手写 XorShift）。
//! 全部离线：第 3 个测试用本地 TcpListener 并发 mock，不访问外网。

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::time::Duration;

use xhs_cli::api::search::parse_search_has_more;
use xhs_cli::cli::download_images_with_report;
use xhs_cli::search_extra::clean_search_keyword;

// ---------- 手写 XorShift（固定种子，零新依赖） ----------

struct XorShift(u64);

impl XorShift {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn range(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

// ---------- Test 1: 关键词清洗幂等性与字符集 ----------

#[test]
fn prop_keyword_clean_idempotent_and_charset_clean() {
    let mut rng = XorShift(0x1234_5678_9ABC_DEF1);
    // 输入字母表：普通字符 + 会被删除的零宽/格式符 + 会被折叠的空白。
    const ALPHABET: &[char] = &[
        'a',
        ' ',
        '\t',
        '\u{00A0}', // NBSP → 空格
        '\u{3000}', // 全角空格 → 空格
        '\u{200B}', // 零宽空格 → 删除
        '\u{FEFF}', // BOM → 删除
        '\u{202E}', // RLO → 删除
        '词',
    ];

    for iter in 0..300 {
        let len = rng.range(13) as usize; // 0..=12 个字符
        let raw: String = (0..len)
            .map(|_| ALPHABET[rng.range(ALPHABET.len() as u64) as usize])
            .collect();

        let (cleaned, changed) = clean_search_keyword(&raw);

        // 幂等：洗两次的字符串相等。
        let (cleaned2, changed2) = clean_search_keyword(&cleaned);
        assert_eq!(
            cleaned, cleaned2,
            "iter {iter}: 清洗非幂等 raw={raw:?} first={cleaned:?} second={cleaned2:?}"
        );
        // 已处于规范形时 changed 必为 false。
        assert!(
            !changed2,
            "iter {iter}: 规范形再清洗不应报 changed raw={raw:?} cleaned={cleaned:?}"
        );

        // changed 必须等于「清洗结果与原始输入不同」。
        assert_eq!(
            changed,
            cleaned != raw,
            "iter {iter}: changed 与字符串变化不一致 raw={raw:?} cleaned={cleaned:?}"
        );

        // 输出不含任何零宽/格式控制符。
        for forbidden in ['\u{200B}', '\u{FEFF}', '\u{202E}', '\t'] {
            assert!(
                !cleaned.contains(forbidden),
                "iter {iter}: 清洗结果仍含 U+{:04X} cleaned={cleaned:?} raw={raw:?}",
                forbidden as u32
            );
        }

        // 输出不含任何会被删除的格式符（按实现规则全集复核）。
        for c in cleaned.chars() {
            assert!(
                !is_deleted_format_char(c),
                "iter {iter}: 清洗结果仍含应删除格式符 U+{:04X} cleaned={cleaned:?}",
                c as u32
            );
            // 其余空白/控制符必须已归一化为半角空格；这里只检查没有残留 tab/换行/NBSP/全角空格。
            assert!(
                !matches!(c, '\t' | '\n' | '\r' | '\u{00A0}' | '\u{3000}'),
                "iter {iter}: 清洗结果仍含未归一化空白 U+{:04X} cleaned={cleaned:?}",
                c as u32
            );
        }

        // 首尾非半角空格且无连续两个空格。
        assert!(
            !cleaned.starts_with(' ') && !cleaned.ends_with(' '),
            "iter {iter}: 清洗结果首尾存在半角空格 cleaned={cleaned:?} raw={raw:?}"
        );
        assert!(
            !cleaned.contains("  "),
            "iter {iter}: 清洗结果含连续两个空格 cleaned={cleaned:?} raw={raw:?}"
        );
    }
}

/// 与 `src/search_extra.rs:167` `is_deleted_format_char` 同步的判定集合，用于复核输出。
fn is_deleted_format_char(c: char) -> bool {
    matches!(
        c,
        '\u{200b}'
            | '\u{2060}'
            | '\u{feff}'
            | '\u{00ad}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}'
    )
}

// ---------- Test 2: parse_search_has_more 规则 ----------

fn has_more_value(tag: &str) -> serde_json::Value {
    match tag {
        "missing" => serde_json::json!({}),
        "false" => serde_json::json!({"data": {"has_more": false}}),
        "0" => serde_json::json!({"data": {"has_more": 0}}),
        "str_false" => serde_json::json!({"data": {"has_more": "false"}}),
        "true" => serde_json::json!({"data": {"has_more": true}}),
        "1" => serde_json::json!({"data": {"has_more": 1}}),
        "null" => serde_json::json!({"data": {"has_more": null}}),
        other => panic!("unknown has_more tag {other}"),
    }
}

#[test]
fn prop_parse_search_has_more_rules() {
    for n in 0..=60usize {
        // 显式 false/0/"false" 时恒返回 false，与 raw_items_len 无关。
        for tag in ["false", "0", "str_false"] {
            let v = has_more_value(tag);
            assert!(
                !parse_search_has_more(&v, n),
                "has_more={tag} 且 raw_items_len={n} 应恒为 false"
            );
        }
        // 显式 true/1 时恒返回 true，与 raw_items_len 无关。
        for tag in ["true", "1"] {
            let v = has_more_value(tag);
            assert!(
                parse_search_has_more(&v, n),
                "has_more={tag} 且 raw_items_len={n} 应恒为 true"
            );
        }
        // has_more 缺失或为 null 时，按 raw_items_len >= 20 保守兜底。
        for tag in ["missing", "null"] {
            let v = has_more_value(tag);
            assert_eq!(
                parse_search_has_more(&v, n),
                n >= 20,
                "has_more={tag} 且 raw_items_len={n} 应按阈值 20 兜底"
            );
        }
    }
}

// ---------- Test 3: 图片 manifest 位次不变量（本地并发 mock） ----------

/// 每个位次的预设状态 → 期望的 (hd 请求数, def 请求数, saved, resolution)。
/// 状态：0 缓存命中 / 1 空串 URL / 2 hd 200 / 3 hd 404 + def 200 / 4 双败。
fn expected_for_state(state: u8) -> (usize, usize, bool, Option<&'static str>) {
    match state {
        0 => (0, 0, true, Some("cached")),
        1 => (0, 0, false, None),
        2 => (1, 0, true, Some("hd")),
        3 => (1, 1, true, Some("default")),
        4 => (1, 1, false, None),
        other => panic!("unexpected state {other}"),
    }
}

struct ImageMock {
    base_url: String,
    /// key（`{group}/{pos}`）→ (hd_ok, def_ok)
    routes: Arc<Mutex<HashMap<String, (bool, bool)>>>,
    /// 实际收到的路径计数（`/hd/{key}`、`/def/{key}`）。
    hits: Arc<Mutex<Vec<String>>>,
    max_in_flight: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Drop for ImageMock {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// 合法 WebP（VP8 ）帧：30720 字节，1242×1660，偏移 64 写顺序标记（避开文件头）。
fn webp_bytes(marker: &str) -> Vec<u8> {
    let total = 30720usize;
    let mut body = vec![0u8; total];
    body[0..4].copy_from_slice(b"RIFF");
    body[4..8].copy_from_slice(&((total - 8) as u32).to_le_bytes());
    body[8..12].copy_from_slice(b"WEBP");
    body[12..16].copy_from_slice(b"VP8 ");
    body[16..20].copy_from_slice(&((total - 20) as u32).to_le_bytes());
    body[23..26].copy_from_slice(&[0x9d, 0x01, 0x2a]);
    body[26..28].copy_from_slice(&(1242u16).to_le_bytes());
    body[28..30].copy_from_slice(&(1660u16).to_le_bytes());
    let m = marker.as_bytes();
    body[64..64 + m.len()].copy_from_slice(m);
    body
}

fn spawn_image_mock() -> ImageMock {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let in_flight = Arc::new(AtomicUsize::new(0));
    let max = Arc::new(AtomicUsize::new(0));
    let routes = Arc::new(Mutex::new(HashMap::<String, (bool, bool)>::new()));
    let hits = Arc::new(Mutex::new(Vec::<String>::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let in2 = in_flight.clone();
    let max2 = max.clone();
    let routes2 = routes.clone();
    let hits2 = hits.clone();
    let stop2 = stop.clone();
    let handle = std::thread::spawn(move || {
        while !stop2.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let in3 = in2.clone();
                    let max3 = max2.clone();
                    let routes3 = routes2.clone();
                    let hits3 = hits2.clone();
                    std::thread::spawn(move || {
                        let cur = in3.fetch_add(1, Ordering::SeqCst) + 1;
                        max3.fetch_max(cur, Ordering::SeqCst);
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
                                    let s = String::from_utf8_lossy(&raw);
                                    if s.contains("\r\n\r\n") {
                                        break;
                                    }
                                }
                                Err(_) => break,
                            }
                        }
                        let text = String::from_utf8_lossy(&raw).to_string();
                        let first = text.lines().next().unwrap_or("");
                        let path = first.split_whitespace().nth(1).unwrap_or("");
                        let path_clean = path.split('?').next().unwrap_or("").to_string();
                        hits3.lock().unwrap().push(path_clean.clone());

                        // 路径形如 `/hd/{group}/{pos}` / `/def/{group}/{pos}`，key = `{group}/{pos}`。
                        let (is_hd, key) = if let Some(rest) = path_clean.strip_prefix("/hd/") {
                            (true, rest.to_string())
                        } else if let Some(rest) = path_clean.strip_prefix("/def/") {
                            (false, rest.to_string())
                        } else {
                            (true, String::new())
                        };
                        let ok = {
                            let g = routes3.lock().unwrap();
                            g.get(&key).map(|&(hd_ok, def_ok)| {
                                if is_hd { hd_ok } else { def_ok }
                            })
                            .unwrap_or(false)
                        };
                        let (status, body): (&str, Vec<u8>) = if ok {
                            ("200 OK", webp_bytes(&key))
                        } else {
                            ("404 Not Found", Vec::new())
                        };
                        let head = if body.is_empty() {
                            format!(
                                "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            )
                        } else {
                            format!(
                                "HTTP/1.1 {status}\r\nContent-Type: image/webp\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                body.len()
                            )
                        };
                        let _ = stream.write_all(head.as_bytes());
                        let _ = stream.write_all(&body);
                        let _ = stream.flush();
                        in3.fetch_sub(1, Ordering::SeqCst);
                    });
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(_) => break,
            }
        }
    });
    ImageMock {
        base_url: format!("http://{addr}"),
        routes,
        hits,
        max_in_flight: max,
        stop,
        handle: Some(handle),
    }
}

fn count_paths(hits: &[String], needle: &str) -> usize {
    hits.iter().filter(|h| h.as_str() == needle).count()
}

#[tokio::test]
async fn prop_image_manifest_positional_invariants() {
    let mut rng = XorShift(0x1234_5678_9ABC_DEF1);
    let client = xhs_cli::http::build_client().unwrap();
    let ua = "TestUA/1.0 (Property)";
    let mock = spawn_image_mock();
    let base = mock.base_url.clone();

    for group in 0..100usize {
        let home = std::env::temp_dir().join(format!(
            "xhs-prop-pipeline-{}-{group}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let img_dir = home.join("imgs");
        std::fs::create_dir_all(&img_dir).unwrap();
        let safe_id = format!("note{group}");

        // 位次数 n（1..=6），每位的状态随机取自 0..=4。
        let n = 1 + rng.range(6) as usize;
        let mut states: Vec<u8> = Vec::with_capacity(n);
        for _ in 0..n {
            states.push(rng.range(5) as u8);
        }

        // 每组注册路由状态：key = `{group}/{pos}`。
        {
            let mut routes = mock.routes.lock().unwrap();
            for pos in 1..=n {
                let st = states[pos - 1];
                let (hd_ok, def_ok) = match st {
                    2 => (true, false), // hd 200
                    3 => (false, true), // hd 404, def 200
                    4 => (false, false), // 双败
                    _ => (false, false), // 0/1 不应发起请求
                };
                routes.insert(format!("{group}/{pos}"), (hd_ok, def_ok));
            }
        }

        // 构建 images / hd_candidates 并预置缓存夹具。
        let mut images: Vec<String> = Vec::with_capacity(n);
        let mut hds: Vec<String> = Vec::with_capacity(n);
        for pos in 1..=n {
            let st = states[pos - 1];
            if st == 1 {
                // 空串 URL：该位次不应发起任何请求。
                images.push(String::new());
            } else {
                images.push(format!("{base}/def/{group}/{pos}"));
            }
            hds.push(format!("{base}/hd/{group}/{pos}"));
        }
        for pos in 1..=n {
            let st = states[pos - 1];
            if st == 0 {
                // 缓存命中夹具：`<safe_id>-<pos:02>.webp`，合法 WebP 且 30720 字节。
                let cached_path = img_dir.join(format!("{safe_id}-{pos:02}.webp"));
                std::fs::write(&cached_path, webp_bytes("CACHED")).unwrap();
            }
        }

        let report = download_images_with_report(
            &client,
            &images,
            Some(&hds),
            &img_dir,
            &safe_id,
            ua,
        )
        .await
        .expect("download_images_with_report 恒返回 Ok");

        // 1) manifest 条目数等于 images.len()，index 严格 1..=n。
        assert_eq!(
            report.manifest_entries.len(),
            images.len(),
            "group {group}: manifest 长度应等于 images.len()"
        );
        for (i, e) in report.manifest_entries.iter().enumerate() {
            assert_eq!(
                e.index,
                i + 1,
                "group {group}: index 应严格 1..=n，第 {i} 项实际为 {}",
                e.index
            );
        }

        // 2) ok 长度等于 saved==true 数；failures 对应 saved==false。
        let saved_count = report
            .manifest_entries
            .iter()
            .filter(|e| e.saved)
            .count();
        assert_eq!(
            report.ok.len(),
            saved_count,
            "group {group}: ok 长度应等于 saved 数"
        );
        assert_eq!(
            report.failures.len(),
            report.manifest_entries.len() - saved_count,
            "group {group}: failures 长度应与未保存数一致"
        );

        // 3) 失败项 path 为 None 且 error 非空；成功项 path 非空且 error 为 None。
        for e in &report.manifest_entries {
            if !e.saved {
                assert!(
                    e.path.is_none(),
                    "group {group}: 失败项 path 应为 None，index={}",
                    e.index
                );
                assert!(
                    e.error.as_deref().is_some_and(|s| !s.is_empty()),
                    "group {group}: 失败项 error 应非空，index={}",
                    e.index
                );
            } else {
                assert!(
                    e.path.is_some(),
                    "group {group}: 成功项 path 应非空，index={}",
                    e.index
                );
                assert!(
                    e.error.is_none(),
                    "group {group}: 成功项 error 应为 None，index={}",
                    e.index
                );
                assert!(
                    matches!(e.resolution.as_str(), "hd" | "default" | "cached"),
                    "group {group}: resolution 取值非法 {}",
                    e.resolution
                );
            }
        }

        // 4) 每个位次的 hd/default 实际请求次数与预设状态严格一致。
        let snapshot = mock.hits.lock().unwrap().clone();
        for pos in 1..=n {
            let st = states[pos - 1];
            let (exp_hd, exp_def, exp_saved, exp_res) = expected_for_state(st);
            let hd_hits = count_paths(&snapshot, &format!("/hd/{group}/{pos}"));
            let def_hits = count_paths(&snapshot, &format!("/def/{group}/{pos}"));
            assert_eq!(
                hd_hits, exp_hd,
                "group {group} pos {pos} state {st}: hd 请求次数应为 {exp_hd}，实际 {hd_hits}"
            );
            assert_eq!(
                def_hits, exp_def,
                "group {group} pos {pos} state {st}: def 请求次数应为 {exp_def}，实际 {def_hits}"
            );
            let e = &report.manifest_entries[pos - 1];
            assert_eq!(
                e.saved, exp_saved,
                "group {group} pos {pos} state {st}: saved 应为 {exp_saved}，实际 {}",
                e.saved
            );
            if let Some(res) = exp_res {
                assert_eq!(
                    e.resolution, res,
                    "group {group} pos {pos} state {st}: resolution 应为 {res}"
                );
            }
        }

        // 清理临时目录。
        let _ = std::fs::remove_dir_all(&home);
    }

    // 5) 全局在途峰值并发 <= 3。
    let peak = mock.max_in_flight.load(Ordering::SeqCst);
    assert!(
        peak <= 3,
        "全局在途峰值并发应 <= 3，实际 {peak}"
    );
}
