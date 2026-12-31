//! CLI 子命令：search / fetch / check / --selftest。

use std::path::Path;
use std::time::Duration;

use chrono::Local;
use serde::Serialize;

use crate::api::{
    Comment, Note, SearchRow, SubComment, get_comments_first_page_typed, get_comments_typed,
    get_note_typed, parse_note_url,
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
fn to_pretty_one_space<T: Serialize + ?Sized>(v: &T) -> Result<String, String> {
    let mut buf = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(b" ");
    let mut ser = serde_json::Serializer::with_formatter(&mut buf, formatter);
    v.serialize(&mut ser)
        .map_err(|e| format!("序列化失败: {e}"))?;
    String::from_utf8(buf).map_err(|e| format!("序列化输出非 UTF-8: {e}"))
}

use crate::api::search::{
    MAX_TOTAL_SEARCH_REQUESTS, SearchFilterOpts, search_notes_with_opts,
};
use crate::output::{emit_stdout, write_search_csv, write_search_jsonl};
use crate::search_extra::{
    LocalFilterOpts, clean_and_validate_keywords, clean_search_keyword, search_keyword_gap_ms,
};

/// `search` 命令完整参数（Spec §28.4 / Task 6）。`format` 允许 `text`/`csv`/`jsonl`。
#[derive(Debug, Clone)]
pub struct SearchCommandOpts {
    pub keywords: Vec<String>,
    pub count: usize,
    pub filters: SearchFilterOpts,
    pub local: LocalFilterOpts,
    pub format: Option<String>,
    pub json: bool,
    pub compact: bool,
    pub out: Option<String>,
}

impl Default for SearchCommandOpts {
    fn default() -> Self {
        SearchCommandOpts {
            keywords: Vec::new(),
            count: 20,
            filters: SearchFilterOpts::default(),
            local: LocalFilterOpts::default(),
            format: None,
            json: false,
            compact: false,
            out: None,
        }
    }
}

fn search_precheck_opts(raw_keywords: &[String], opts: &SearchCommandOpts) -> Result<(Vec<String>, Vec<String>, String), String> {
    let mut semantic_p = crate::cli_args::ParsedArgs::default();
    if opts.json {
        semantic_p.flags.insert("json".to_string());
    }
    if opts.compact {
        semantic_p.flags.insert("compact".to_string());
    }
    if let Some(f) = &opts.format {
        semantic_p.values.insert("format".to_string(), vec![f.clone()]);
    }
    crate::semantic_args::validate_semantic_args("search", &semantic_p)?;
    let fmt = opts
        .format
        .as_deref()
        .unwrap_or("text")
        .to_ascii_lowercase();
    if !matches!(fmt.as_str(), "text" | "csv" | "jsonl") {
        return Err(format!("--format 只支持 text/csv/jsonl（收到 {fmt:?}）"));
    }
    let json = opts.json || opts.compact;
    if json && fmt != "text" {
        return Err(format!("--json 与 --format {fmt} 不能同时使用（--json 仅支持文本格式）"));
    }
    if opts.count > 200 {
        return Err(format!("条数必须在 0..=200 之间，收到: {}", opts.count));
    }
    let (keywords, warnings) = clean_and_validate_keywords(raw_keywords)?;
    Ok((keywords, warnings, fmt))
}

/// `--out` 路径预检（必须在 `build_session` 前）：若是普通文件 → Err（退 1，0 网络）。
fn precheck_out_path(out: Option<&str>) -> Result<(), String> {
    let Some(o) = out else { return Ok(()) };
    if o.trim().is_empty() {
        return Err("--out 路径不能为空".to_string());
    }
    let path = Path::new(o);
    if path.exists() && !path.is_dir() {
        return Err(format!("--out 路径已存在且不是目录：{o}"));
    }
    Ok(())
}

fn url_encode_component(s: &str) -> String {
    let mut out = String::new();
    for b in s.as_bytes() {
        match *b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(*b as char),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// 发起最多 1 次只读联想词请求（`GET /api/sns/web/v1/sug/recommend`）。
/// 返回 `(建议词列表, 风控错误码 Option)`。
async fn fetch_search_suggests(session: &mut crate::session::Session, keyword: &str) -> (Vec<String>, Option<i32>) {
    let api = format!("/api/sns/web/v1/sug/recommend?keyword={}", url_encode_component(keyword));
    match crate::http::get_api_typed(session, &api).await {
        Ok(v) => {
            let mut seen = std::collections::HashSet::new();
            let mut out = Vec::new();
            if let Some(arr) = v.pointer("/data/sug_items").and_then(serde_json::Value::as_array) {
                for it in arr {
                    let text = it
                        .get("text")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    if !text.is_empty() && seen.insert(text.clone()) {
                        out.push(text);
                        if out.len() >= 10 {
                            break;
                        }
                    }
                }
            }
            (out, None)
        }
        Err(e) => {
            let code = crate::error::exit_code_of(&e);
            if code == 5 || code == 3 {
                eprintln!("{}", format_api_error_brief(&e));
                (Vec::new(), Some(code))
            } else {
                eprintln!("[warn] 获取联想词失败（已忽略，仍按零结果处理）: {}", format_api_error_brief(&e));
                (Vec::new(), None)
            }
        }
    }
}

fn dir_has_entries(path: &Path) -> std::io::Result<bool> {
    Ok(std::fs::read_dir(path)?.next().is_some())
}

/// 按 `--out` 与默认规则解析本次实际落盘目录（`actual_dir`），返回 `(目录, 非空归档提示)`。
fn resolve_search_out_dir(home_root: &Path, keywords: &[String], out: Option<&str>) -> Result<(std::path::PathBuf, Option<String>), String> {
    let label = if keywords.len() == 1 { keywords[0].clone() } else { keywords.join(",") };
    let sub_name = format!("{}-{}", safe_name(&label), now_stamp(Local::now()));
    match out {
        None => {
            let dir = home_root.join(&sub_name);
            std::fs::create_dir_all(&dir).map_err(|e| format!("创建目录失败 {}: {e}", dir.display()))?;
            Ok((dir, None))
        }
        Some(raw) => {
            let base = Path::new(raw);
            if !base.exists() {
                std::fs::create_dir_all(base).map_err(|e| format!("创建 --out 目录失败 {}: {e}", base.display()))?;
                return Ok((base.to_path_buf(), None));
            }
            if !base.is_dir() {
                return Err(format!("--out 路径已存在且不是目录：{raw}"));
            }
            let nonempty = dir_has_entries(base).map_err(|e| format!("读取 --out 目录失败 {}: {e}", base.display()))?;
            if !nonempty {
                return Ok((base.to_path_buf(), None));
            }
            for suffix in std::iter::once(String::new()).chain((1u32..).map(|n| format!("-{n}"))) {
                let candidate = base.join(format!("{sub_name}{suffix}"));
                match std::fs::create_dir(&candidate) {
                    Ok(()) => {
                        let msg = format!("[提示] --out 目录非空，为避免覆盖旧结果，本次已存入独立子目录：{}", candidate.display());
                        return Ok((candidate, Some(msg)));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(e) => return Err(format!("创建独立子目录失败 {}: {e}", candidate.display())),
                }
            }
            unreachable!()
        }
    }
}

fn write_search_feed_files(dir: &Path, rows: &[SearchRow], format: &str) -> Result<(), String> {
    let feeds_json = to_pretty_one_space(rows)?;
    std::fs::write(dir.join("feeds.json"), feeds_json).map_err(|e| format!("写 feeds.json 失败: {e}"))?;
    let index_text: Vec<String> = rows.iter().enumerate().map(|(i, r)| row_line(i + 1, r)).collect();
    std::fs::write(dir.join("feeds-index.txt"), index_text.join("\n"))
        .map_err(|e| format!("写 feeds-index.txt 失败: {e}"))?;
    match format {
        "csv" => {
            write_search_csv(dir, rows)?;
        }
        "jsonl" => {
            write_search_jsonl(dir, rows)?;
        }
        _ => {}
    }
    Ok(())
}

fn emit_search_json(obj: &serde_json::Value) {
    emit_stdout(&obj.to_string());
}

fn search_empty_envelope(filtered: bool, unconfirmed: bool, suggests: &[String], msg: &str) -> serde_json::Value {
    serde_json::json!({
        "ok": false,
        "filtered_empty": filtered,
        "unconfirmed_empty": unconfirmed,
        "count": 0,
        "items": [],
        "dir": serde_json::Value::Null,
        "suggests": suggests,
        "msg": msg,
    })
}

/// 搜索并落盘 feeds.json / feeds-index.txt（及按 `--format` 的 csv/jsonl），打印精简清单或 JSON。
pub async fn cmd_search_with_opts(env: Option<&str>, opts: SearchCommandOpts) -> i32 {
    let t0 = now_ms();
    let json = opts.json || opts.compact;
    let raw_keywords: Vec<String> = opts.keywords.clone();
    let (keywords, clean_warnings, format) = match search_precheck_opts(&raw_keywords, &opts) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    if let Err(e) = precheck_out_path(opts.out.as_deref()) {
        if json {
            emit_search_json(&serde_json::json!({"ok": false, "msg": e}));
        } else {
            eprintln!("{e}");
        }
        return 1;
    }
    for w in &clean_warnings {
        eprintln!("{w}");
    }

    let mut session = match build_session(env) {
        Ok(s) => s,
        Err(e) => {
            if json {
                emit_search_json(&serde_json::json!({"ok": false, "msg": e}));
            } else {
                eprintln!("{e}");
            }
            return 1;
        }
    };
    let home_root = session.home.root.clone();
    let tag = crate::token_index::current_account_tag(&session);
    // 新搜索一开始先清空序号快照，杜绝失败/中断时残留上一批序号误导后续操作。
    if let Err(e) = crate::token_index::clear_last_search(&home_root) {
        eprintln!("[warn] 清空 last_search.json 失败: {e}");
    }

    // count == 0 纯本地短路：不发任何搜索与 suggests 请求，退 4。
    if opts.count == 0 {
        let msg = "条数为 0，未发起搜索请求";
        if json {
            emit_search_json(&search_empty_envelope(false, false, &[], msg));
        } else {
            eprintln!("{msg}");
            emit_stdout(&format!("[零结果 {}ms] 「{}」没搜到 —— {msg}", now_ms() - t0, keywords.join(",")));
        }
        return 4;
    }

    if let Err(e) = crate::session::bootstrap_typed(&mut session).await {
        let code = crate::error::exit_code_of(&e);
        let brief = format_api_error_brief(&e);
        if json {
            emit_search_json(&serde_json::json!({
                "ok": false, "msg": brief, "exit_code": code, "partial": false,
                "items": [], "count": 0, "dir": serde_json::Value::Null, "warnings": clean_warnings,
            }));
        } else {
            eprintln!("{brief}");
        }
        return code;
    }

    let mut all_rows: Vec<SearchRow> = Vec::new();
    let mut warnings: Vec<String> = clean_warnings.clone();
    let mut seen_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut total_business_requests: u32 = 0;
    let mut any_abort = false;
    let mut had_biz_error = false;
    let mut abort_code: Option<i32> = None;
    let mut abort_err_msg: Option<String> = None;
    let mut last_outcome = crate::api::search::SearchPagesOutcome::default();
    let multi = keywords.len() > 1;

    for (ki, kw) in keywords.iter().enumerate() {
        if total_business_requests >= MAX_TOTAL_SEARCH_REQUESTS {
            warnings.push("已达到本次搜索总请求安全阈值，停止后续关键词".to_string());
            break;
        }
        if ki > 0 {
            let gap = search_keyword_gap_ms();
            if gap > 0 {
                tokio::time::sleep(Duration::from_millis(gap)).await;
            }
        }
        let remaining = opts.count.saturating_sub(all_rows.len());
        if remaining == 0 {
            break;
        }
        match search_notes_with_opts(&mut session, kw, remaining, &opts.filters, &opts.local).await {
            Ok(mut out) => {
                total_business_requests = total_business_requests.saturating_add(out.business_requests);
                for w in &out.warnings {
                    warnings.push(w.clone());
                }
                for mut row in out.rows.drain(..) {
                    if row.id.is_empty() || !seen_ids.insert(row.id.clone()) {
                        continue;
                    }
                    if multi {
                        row.source_keyword = kw.clone();
                    }
                    all_rows.push(row);
                    if all_rows.len() >= opts.count {
                        break;
                    }
                }
                let code = out.abort_exit_code.unwrap_or(1);
                let interrupted = out.abort_error.is_some() || out.abort_exit_code.is_some();
                if interrupted && code != 1 {
                    any_abort = true;
                    abort_code = out.abort_exit_code.or(Some(1));
                    if let Some(e) = out.abort_error.as_ref() {
                        abort_err_msg = Some(format_api_error_brief(e));
                        eprintln!("{}", format_api_error_brief(e));
                    }
                    // 记录最后一次关键词是否曾拿到有效笔记候选，用于非中断时的三分支判断。
                    last_outcome.saw_note_candidates |= out.saw_note_candidates;
                    last_outcome.last_page_explicit_empty = out.last_page_explicit_empty;
                    last_outcome.last_page_has_more_explicit_false = out.last_page_has_more_explicit_false;
                    last_outcome.saw_non_note_or_empty_items |= out.saw_non_note_or_empty_items;
                    if abort_code == Some(5) || abort_code == Some(3) {
                        break;
                    }
                } else if interrupted {
                    // 第 2 页起普通错误（code=1）：记 warning 与错误标记，继续下一关键词。
                    had_biz_error = true;
                    let brief = out.abort_error.as_ref().map(format_api_error_brief).unwrap_or_else(|| "部分页请求失败".to_string());
                    warnings.push(format!("关键词「{kw}」搜索中途普通错误（已保留已抓结果并继续后续关键词）: {brief}"));
                    if let Some(e) = out.abort_error.as_ref() {
                        eprintln!("{}", format_api_error_brief(e));
                    }
                } else {
                    last_outcome.saw_note_candidates |= out.saw_note_candidates;
                    last_outcome.last_page_explicit_empty = out.last_page_explicit_empty;
                    last_outcome.last_page_has_more_explicit_false = out.last_page_has_more_explicit_false;
                    last_outcome.saw_non_note_or_empty_items |= out.saw_non_note_or_empty_items;
                }
            }
            Err(e) => {
                let code = crate::error::exit_code_of(&e);
                eprintln!("{}", format_api_error_brief(&e));
                if code == 1 {
                    // 普通 1 类错误不 break：记 warning 并继续下一关键词；最终统一退 1。
                    had_biz_error = true;
                    warnings.push(format!("关键词「{kw}」搜索失败（已跳过该关键词，继续后续关键词）: {}", format_api_error_brief(&e)));
                    continue;
                }
                // 风控 5 / 登录失效 3：无已抓结果直接退对应码（开头已 clear_last_search），有已抓结果走部分结果收尾。
                if all_rows.is_empty() {
                    let brief = format_api_error_brief(&e);
                    if json {
                        emit_search_json(&serde_json::json!({
                            "ok": false, "msg": brief, "exit_code": code, "partial": false,
                            "items": [], "count": 0, "dir": serde_json::Value::Null, "warnings": warnings,
                        }));
                    }
                    return code;
                }
                any_abort = true;
                abort_code = Some(code);
                abort_err_msg = Some(format_api_error_brief(&e));
                warnings.push(format!("关键词「{kw}」搜索失败（已保留前序结果）: {}", format_api_error_brief(&e)));
                break;
            }
        }
    }

    let query_label = if keywords.len() == 1 { keywords[0].clone() } else { keywords.join(",") };

    // 仅整体成功（exit 0）写非空 last_search.json；非 0 路径只合并已抓 token 到 xsec_index，快照 items 保持空。
    let persist_partial_tokens_only = |all_rows: &[SearchRow]| {
        if let Err(e) = crate::token_index::save_search_tokens_for_account(&home_root, all_rows, &tag, "pc_search") {
            eprintln!("[warn] 更新 xsec_token 索引失败: {e}");
        }
        if !tag.trim().is_empty() {
            if let Err(e) = crate::token_index::save_last_search_with_tokens(&home_root, &[], &query_label, &tag) {
                eprintln!("[warn] 更新空 last_search.json 快照失败（不影响本次结果）: {e}");
            }
        } else if let Err(e) = crate::token_index::clear_last_search(&home_root) {
            eprintln!("[warn] 清空 last_search.json 快照失败: {e}");
        }
    };

    // 普通错误累计（无 5/3 中断）：已抓 rows 照常落盘，整体退 1 且 ok:false，快照 items 为空。
    if had_biz_error && !any_abort {
        persist_partial_tokens_only(&all_rows);
        let msg = abort_err_msg.unwrap_or_else(|| "部分关键词搜索失败（普通错误），已保留成功结果".to_string());
        let dir_info = if !all_rows.is_empty() {
            match resolve_search_out_dir(&home_root, &keywords, opts.out.as_deref()) {
                Ok((dir, hint)) => {
                    if let Some(h) = hint { eprintln!("{h}"); }
                    if let Err(e) = write_search_feed_files(&dir, &all_rows, &format) {
                        eprintln!("{e}");
                        return 1;
                    }
                    Some(dir)
                }
                Err(e) => {
                    eprintln!("{e}");
                    None
                }
            }
        } else {
            None
        };
        if json {
            emit_search_json(&serde_json::json!({
                "ok": false,
                "partial": !all_rows.is_empty(),
                "count": all_rows.len(),
                "items": all_rows,
                "dir": dir_info.as_ref().map(|d| d.to_string_lossy().into_owned()),
                "keyword": keywords.first().cloned().unwrap_or_default(),
                "keywords": keywords,
                "warnings": warnings,
                "exit_code": 1,
                "msg": msg,
            }));
        } else if let Some(d) = &dir_info {
            print_search_text_summary(d, &all_rows, multi, t0, 1);
        } else {
            eprintln!("{msg}");
        }
        return 1;
    }

    // 中断优先级：abort_error / abort_exit_code 非 None → 有 rows 照常落盘，按中断码收尾，绝不走零结果/suggests。
    if any_abort {
        let exit_code = abort_code.unwrap_or(1);
        let partial = !all_rows.is_empty();
        let dir_info = if partial {
            match resolve_search_out_dir(&home_root, &keywords, opts.out.as_deref())
                .and_then(|(dir, hint)| write_search_feed_files(&dir, &all_rows, &format).map(|()| (dir, hint)))
            {
                Ok((dir, hint)) => {
                    if let Some(h) = hint { eprintln!("{h}"); }
                    persist_partial_tokens_only(&all_rows);
                    Some(dir)
                }
                Err(e) => {
                    eprintln!("{e}");
                    return 1;
                }
            }
        } else {
            persist_partial_tokens_only(&all_rows);
            None
        };
        let dir_str = dir_info.as_ref().map(|d| d.to_string_lossy().into_owned());
        if json {
            emit_search_json(&serde_json::json!({
                "ok": false,
                "partial": partial,
                "count": all_rows.len(),
                "items": all_rows,
                "dir": dir_str,
                "keyword": keywords.first().cloned().unwrap_or_default(),
                "keywords": keywords,
                "warnings": warnings,
                "exit_code": exit_code,
                "msg": abort_err_msg.unwrap_or_else(|| "搜索中途异常中断，已保留部分结果".to_string()),
            }));
        } else {
            if let Some(d) = &dir_info {
                print_search_text_summary(d, &all_rows, multi, t0, exit_code);
            }
        }
        return exit_code;
    }

    // 零结果三分支（仅当 rows 为空）。
    if all_rows.is_empty() {
        if let Err(e) = crate::token_index::clear_last_search(&home_root) {
            eprintln!("[warn] 清空 last_search.json 失败: {e}");
        }
        let local_active = opts.local.min_likes.is_some() || !opts.local.exclude.is_empty();
        let filtered_empty = local_active && last_outcome.saw_note_candidates;
        // 未确认空包：从未收到显式 items=[] 或从未确认 has_more=false，且不是本地筛光。
        let unconfirmed_empty = !filtered_empty
            && !(last_outcome.last_page_explicit_empty && last_outcome.last_page_has_more_explicit_false);
        if filtered_empty {
            let msg = "本次搜索有原始结果，但被本地过滤条件（--min-likes/--exclude）筛光了，建议放宽条件";
            if json {
                emit_search_json(&search_empty_envelope(true, false, &[], msg));
            } else {
                println!("{msg}");
            }
            return 4;
        }
        if unconfirmed_empty {
            let stderr_msg = "搜索接口返回空数据但未返回明确结束标记（has_more 未确认为 false），可能是平台临时降级或搜索上下文未就绪；建议稍后原词重试，或检查筛选条件";
            eprintln!("{stderr_msg}");
            if json {
                emit_search_json(&search_empty_envelope(false, true, &[], "搜索接口未确认结果为空（可能为临时降级空包），建议稍后原词重试"));
            } else {
                println!("{stderr_msg}");
            }
            return 4;
        }
        // 平台明确确认真零结果：对第 1 个关键词请求最多 1 次 suggests。
        let sug_gap_ms = std::env::var("XHS_SUGGEST_GAP_MS")
            .ok()
            .and_then(|raw| raw.trim().parse::<u64>().ok())
            .unwrap_or(1500);
        if sug_gap_ms > 0 {
            tokio::time::sleep(Duration::from_millis(sug_gap_ms)).await;
        }
        let (suggests, sug_risk) = fetch_search_suggests(&mut session, &keywords[0]).await;
        let exit_code = sug_risk.unwrap_or(4);
        let msg = if sug_risk.is_some() {
            if exit_code == 3 { "零结果且获取联想词时登录失效，请重新登录".to_string() } else { "零结果且获取联想词时触发风控，请稍后重试".to_string() }
        } else {
            "零结果，可参考联想词重新搜索".to_string()
        };
        if json {
            emit_search_json(&search_empty_envelope(false, false, &suggests, &msg));
        } else if !suggests.is_empty() {
            println!("换个相近的词试试：{}", suggests.join("、"));
        } else {
            println!("[零结果 {}ms] 「{query_label}」没搜到 —— 换个词再试。", now_ms() - t0);
        }
        return exit_code;
    }

    // 正常有结果落盘。
    let (dir, hint) = match resolve_search_out_dir(&home_root, &keywords, opts.out.as_deref()) {
        Ok(x) => x,
        Err(e) => {
            if json {
                emit_search_json(&serde_json::json!({"ok": false, "msg": e}));
            } else {
                eprintln!("{e}");
            }
            return 1;
        }
    };
    if let Some(h) = &hint {
        eprintln!("{h}");
    }
    if let Err(e) = write_search_feed_files(&dir, &all_rows, &format) {
        eprintln!("{e}");
        return 1;
    }
    persist_search_cache(&home_root, &all_rows, &query_label, &tag);
    if format == "csv" || format == "jsonl" {
        eprintln!("[导出] 已生成额外格式文件（目录 {}）", dir.display());
    }
    if json {
        emit_search_json(&serde_json::json!({
            "ok": true,
            "keyword": keywords.first().cloned().unwrap_or_default(),
            "keywords": keywords,
            "count": all_rows.len(),
            "items": all_rows,
            "dir": dir.to_string_lossy(),
            "warnings": warnings,
        }));
    } else {
        print_search_text_summary(&dir, &all_rows, multi, t0, 0);
    }
    0
}

fn persist_search_cache(home_root: &Path, rows: &[SearchRow], query_label: &str, tag: &str) {
    if let Err(e) = crate::token_index::save_search_tokens_for_account(home_root, rows, tag, "pc_search") {
        eprintln!("[warn] 更新 xsec_token 索引失败: {e}");
    }
    if let Err(e) = crate::token_index::save_last_search_with_tokens(home_root, rows, query_label, tag) {
        eprintln!("[warn] 更新 last_search.json 序号快照失败（不影响本次结果）: {e}");
    }
}

fn print_search_text_summary(dir: &Path, rows: &[SearchRow], multi: bool, t0: u64, exit_code: i32) {
    println!("[dir] {}", dir.display());
    println!("[搜索 {}ms] 命中 {} 条 —— 挑出相关的，然后：", now_ms() - t0, rows.len());
    println!("  xhs-cli.exe fetch \"{}\" --picks 1,3,5", dir.display());
    println!();
    for (i, r) in rows.iter().enumerate() {
        let line = row_line(i + 1, r);
        if multi {
            println!("{} | 词:{}", line, r.source_keyword);
        } else {
            println!("{line}");
        }
    }
    if exit_code != 0 {
        eprintln!("[warn] 搜索中断退出码 {exit_code}，以上为已保留的部分结果");
    } else {
        eprintln!("已缓存本次搜索序号（可直接用序号 1..N 传给 fetch/like/comments 等）");
    }
}

/// 旧 3 参数入口薄包装：保留原签名，委托 `cmd_search_with_opts`。
pub async fn cmd_search(env: Option<&str>, keyword: &str, count: usize) -> i32 {
    let (cleaned, _changed) = clean_search_keyword(keyword);
    cmd_search_with_opts(
        env,
        SearchCommandOpts {
            keywords: vec![cleaned],
            count,
            ..Default::default()
        },
    )
    .await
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
        ..Default::default()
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
