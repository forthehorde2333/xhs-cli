//! CLI 子命令：search / fetch / check / --selftest。

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use chrono::Local;
use serde::Serialize;

use crate::api::{
    Comment, Note, SearchRow, SubComment, get_note_typed, parse_note_url,
};
use crate::config::{read_cookies, resolve_home, resolve_paths};
use crate::note_target::is_valid_bare_note_id;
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
    MAX_TOTAL_SEARCH_REQUESTS, SearchFilterOpts, search_notes_with_budget,
};
use crate::output::{emit_stdout, write_search_csv, write_search_jsonl};
use crate::search_extra::{
    LocalFilterOpts, clean_and_validate_keywords, search_keyword_gap_ms,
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
    if !(0..=2).contains(&opts.filters.note_type) {
        return Err(format!("--type 非法值：{}（只支持 0/1/2）", opts.filters.note_type));
    }
    if let Some(ml) = opts.local.min_likes
        && ml < 0
    {
        return Err("--min-likes 必须是非负整数".to_string());
    }
    if let Some(g) = &opts.filters.geo {
        crate::search_extra::validate_geo_json_str(g)?;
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

/// 发起最多 1 次只读联想词请求（`GET /api/sns/web/v1/sug/recommend`）。
/// 返回 `(建议词列表, 风控错误码 Option)`。
async fn fetch_search_suggests(session: &mut crate::session::Session, keyword: &str) -> (Vec<String>, Option<i32>) {
    let api = format!("/api/sns/web/v1/sug/recommend?keyword={}", crate::token_index::percent_encode(keyword));
    match crate::http::get_api_typed(session, &api).await {
        Ok(v) => (extract_suggests(&v), None),
        Err(e) => {
            let code = crate::error::exit_code_of(&e);
            if crate::error::is_risk_or_login_code(code) {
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

fn search_empty_envelope_with_warnings(
    filtered: bool,
    unconfirmed: bool,
    suggests: &[String],
    msg: &str,
    warnings: Vec<String>,
    requested_keywords: &[String],
    skipped_keywords: &[String],
) -> serde_json::Value {
    serde_json::json!({
        "ok": false,
        "filtered_empty": filtered,
        "unconfirmed_empty": unconfirmed,
        "count": 0,
        "items": [],
        "dir": serde_json::Value::Null,
        "suggests": suggests,
        "msg": msg,
        "warnings": sanitize_warnings(&warnings),
        "requested_keywords": requested_keywords,
        "skipped_keywords": skipped_keywords,
    })
}

/// 搜索并落盘 feeds.json / feeds-index.txt（及按 `--format` 的 csv/jsonl），打印精简清单或 JSON。
pub async fn cmd_search_with_opts(env: Option<&str>, opts: SearchCommandOpts) -> i32 {
    let t0 = now_ms();
    let json = opts.json || opts.compact;
    let raw_keywords: Vec<String> = opts.keywords.clone();
    let mut opts = opts;
    let pre_res = crate::search_extra::parse_search_sort(&opts.filters.sort).and_then(|s| {
        opts.filters.sort = s;
        search_precheck_opts(&raw_keywords, &opts)
    });
    let (keywords, clean_warnings, format) = match pre_res {
        Ok(x) => x,
        Err(e) => {
            eprintln!("{e}");
            if json {
                emit_search_json(&serde_json::json!({"ok": false, "msg": e}));
            }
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
            emit_search_json(&search_empty_envelope_with_warnings(false, false, &[], msg, clean_warnings.clone(), &keywords, &[]));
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
                "items": [], "count": 0, "dir": serde_json::Value::Null, "warnings": sanitize_warnings(&clean_warnings),
                "requested_keywords": keywords,
                "skipped_keywords": keywords.clone(),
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
    let all_requested: Vec<String> = keywords.clone();
    let mut executed_keywords: Vec<String> = Vec::new();
    let mut agg_all_pages_explicit_empty = true;
    let mut agg_any_page_received = false;
    let multi = all_requested.len() > 1;

    for (ki, kw) in keywords.iter().enumerate() {
        if total_business_requests >= MAX_TOTAL_SEARCH_REQUESTS {
            break;
        }
        if ki > 0 {
            let gap = search_keyword_gap_ms();
            if gap > 0 {
                tokio::time::sleep(Duration::from_millis(gap)).await;
            }
        }
        let remaining_budget = MAX_TOTAL_SEARCH_REQUESTS.saturating_sub(total_business_requests);
        if remaining_budget == 0 {
            break;
        }
        match search_notes_with_budget(&mut session, kw, opts.count, &opts.filters, &opts.local, remaining_budget).await {
            Ok(mut out) => {
                total_business_requests = total_business_requests.saturating_add(out.business_requests);
                if out.business_requests > 0 && !executed_keywords.contains(kw) {
                    executed_keywords.push(kw.clone());
                }
                for w in &out.warnings {
                    warnings.push(sanitize_warning_text(w));
                }
                // 在 `out.rows.drain(..)` 前记录行数：已发请求但总预算耗尽导致未拉满预期页数。
                if out.business_requests > 0
                    && total_business_requests >= MAX_TOTAL_SEARCH_REQUESTS
                    && out.pages_fetched > 0
                    && !out.last_page_explicit_empty
                    && !out.last_page_has_more_explicit_false
                    && out.rows.len() < opts.count
                {
                    warnings.push(sanitize_warning_text(&format!(
                        "关键词「{kw}」因单次搜索总请求预算 {} 次仅完成部分翻页（已抓 {} 条），其余页未请求",
                        MAX_TOTAL_SEARCH_REQUESTS,
                        out.rows.len()
                    )));
                }
                for mut row in out.rows.drain(..) {
                    if row.id.is_empty() || !seen_ids.insert(row.id.clone()) {
                        continue;
                    }
                    if multi {
                        row.source_keyword = kw.clone();
                    }
                    all_rows.push(row);
                }
                let code = out.abort_exit_code.unwrap_or(1);
                let interrupted = out.abort_error.is_some() || out.abort_exit_code.is_some();
                agg_all_pages_explicit_empty &= out.all_pages_explicit_empty;
                agg_any_page_received |= out.any_page_received;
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
                    warnings.push(sanitize_warning_text(&format!("关键词「{kw}」搜索中途普通错误（已保留已抓结果并继续后续关键词）: {brief}")));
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
                    warnings.push(sanitize_warning_text(&format!("关键词「{kw}」搜索失败（已跳过该关键词，继续后续关键词）: {}", format_api_error_brief(&e))));
                    continue;
                }
                // 风控 5 / 登录失效 3：无已抓结果直接退对应码（开头已 clear_last_search），有已抓结果走部分结果收尾。
                if all_rows.is_empty() {
                    let brief = format_api_error_brief(&e);
                    if json {
                        let skipped_kw: Vec<String> = all_requested
                            .iter()
                            .filter(|k| !executed_keywords.contains(k))
                            .cloned()
                            .collect();
                        emit_search_json(&serde_json::json!({
                            "ok": false, "msg": brief, "exit_code": code, "partial": false,
                            "items": [], "count": 0, "dir": serde_json::Value::Null, "warnings": sanitize_warnings(&warnings),
                            "requested_keywords": all_requested,
                            "skipped_keywords": skipped_kw,
                        }));
                    }
                    return code;
                }
                any_abort = true;
                abort_code = Some(code);
                abort_err_msg = Some(format_api_error_brief(&e));
                warnings.push(sanitize_warning_text(&format!("关键词「{kw}」搜索失败（已保留前序结果）: {}", format_api_error_brief(&e))));
                break;
            }
        }
    }

    let skipped_keywords: Vec<String> = all_requested
        .iter()
        .filter(|kw| !executed_keywords.contains(kw))
        .cloned()
        .collect();
    if !skipped_keywords.is_empty() {
        warnings.push(sanitize_warning_text(&format!(
            "未执行搜索的关键词：{}（已达单次搜索总请求预算 30 次或因前序请求中止）",
            skipped_keywords.join("、")
        )));
    }
    if !json {
        // clean_warnings 已在 build_session 前逐条打过 stderr，这里只补打后续新增的 warning。
        for w in warnings.iter().skip(clean_warnings.len()) {
            eprintln!("[warn] {w}");
        }
    }
    let query_label = if executed_keywords.is_empty() {
        String::new()
    } else if executed_keywords.len() == 1 {
        executed_keywords[0].clone()
    } else {
        executed_keywords.join(",")
    };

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
            match resolve_search_out_dir(&home_root, &executed_keywords, opts.out.as_deref()) {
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
                "keyword": executed_keywords.first().cloned().unwrap_or_default(),
                "keywords": executed_keywords,
                "requested_keywords": all_requested,
                "skipped_keywords": skipped_keywords,
                "warnings": sanitize_warnings(&warnings),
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
            match resolve_search_out_dir(&home_root, &executed_keywords, opts.out.as_deref())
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
                "keyword": executed_keywords.first().cloned().unwrap_or_default(),
                "keywords": executed_keywords,
                "requested_keywords": all_requested,
                "skipped_keywords": skipped_keywords,
                "warnings": sanitize_warnings(&warnings),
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
        // 跨关键词聚合：只有所有已收到页都显式 items=[] 且 has_more=false，才视为平台确认零结果。
        let server_confirmed_empty = agg_any_page_received
            && agg_all_pages_explicit_empty
            && last_outcome.last_page_explicit_empty;
        let unconfirmed_empty = !filtered_empty && !server_confirmed_empty;
        if filtered_empty {
            let msg = "本次搜索有原始结果，但被本地过滤条件（--min-likes/--exclude）筛光了，建议放宽条件";
            if json {
                emit_search_json(&search_empty_envelope_with_warnings(true, false, &[], msg, warnings.clone(), &all_requested, &skipped_keywords));
            } else {
                println!("{msg}");
            }
            return 4;
        }
        if unconfirmed_empty {
            let stderr_msg = "搜索接口返回空数据但未返回明确结束标记（has_more 未确认为 false），可能是平台临时降级或搜索上下文未就绪；建议稍后原词重试，或检查筛选条件";
            eprintln!("{stderr_msg}");
            if json {
                emit_search_json(&search_empty_envelope_with_warnings(false, true, &[], "搜索接口未确认结果为空（可能为临时降级空包），建议稍后原词重试", warnings.clone(), &all_requested, &skipped_keywords));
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
        let (suggests, sug_risk) = fetch_search_suggests(&mut session, all_requested.first().map(String::as_str).unwrap_or("")).await;
        let exit_code = sug_risk.unwrap_or(4);
        let msg = if sug_risk.is_some() {
            if exit_code == 3 { "零结果且获取联想词时登录失效，请重新登录".to_string() } else { "零结果且获取联想词时触发风控，请稍后重试".to_string() }
        } else {
            "零结果，可参考联想词重新搜索".to_string()
        };
        if json {
            emit_search_json(&search_empty_envelope_with_warnings(false, false, &suggests, &msg, warnings.clone(), &all_requested, &skipped_keywords));
        } else if !suggests.is_empty() {
            println!("换个相近的词试试：{}", suggests.join("、"));
        } else {
            println!("[零结果 {}ms] 「{query_label}」没搜到 —— 换个词再试。", now_ms() - t0);
        }
        return exit_code;
    }

    // 正常有结果落盘。
    let (dir, hint) = match resolve_search_out_dir(&home_root, &executed_keywords, opts.out.as_deref()) {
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
            "keyword": executed_keywords.first().cloned().unwrap_or_default(),
            "keywords": executed_keywords,
            "requested_keywords": all_requested,
            "skipped_keywords": skipped_keywords,
            "count": all_rows.len(),
            "items": all_rows,
            "dir": dir.to_string_lossy(),
            "warnings": sanitize_warnings(&warnings),
        }));
    } else {
        print_search_text_summary(&dir, &all_rows, multi, t0, 0);
    }
    0
}

fn persist_search_cache(home_root: &Path, rows: &[SearchRow], query_label: &str, tag: &str) {
    if let Err(e) = crate::token_index::save_search_results_and_snapshot(home_root, rows, query_label, tag) {
        eprintln!("[warn] 保存搜索缓存与快照失败: {e}");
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
    cmd_search_with_opts(
        env,
        SearchCommandOpts {
            keywords: vec![keyword.to_string()],
            count,
            ..Default::default()
        },
    )
    .await
}

/// 关键词清洗 + URL 误输/50 字上限校验（在 build_session 前执行，失败退 2 且 0 网络）。
fn precheck_readonly_keyword(keyword: &str, json: bool) -> Result<String, i32> {
    match crate::search_extra::clean_and_validate_keywords(&[keyword.to_string()]) {
        Ok((cleaned_list, warnings)) => {
            let cleaned = cleaned_list.into_iter().next().unwrap_or_default();
            if cleaned.trim().is_empty() {
                let msg = "关键词不能为空".to_string();
                if json {
                    emit_stdout(&serde_json::json!({"ok": false, "error": msg, "msg": msg}).to_string());
                }
                eprintln!("{msg}");
                return Err(2);
            }
            for w in warnings {
                eprintln!("警告: {w}");
            }
            Ok(cleaned)
        }
        Err(msg) => {
            if json {
                emit_stdout(&serde_json::json!({"ok": false, "error": msg, "msg": msg}).to_string());
            }
            eprintln!("{msg}");
            Err(2)
        }
    }
}

fn report_readonly_error(e: &crate::error::ApiError, json: bool) -> i32 {
    let code = crate::error::exit_code_of(e);
    if json {
        emit_stdout(&serde_json::json!({"ok": false, "error": e.message, "msg": e.message}).to_string());
    }
    eprintln!("{}", e.message);
    code
}

fn extract_suggests(v: &serde_json::Value) -> Vec<String> {
    let data = v.get("data");
    let arr = match data.and_then(|d| d.get("sug_items")) {
        // Spec §39.2：sug_items 键存在（即便为 [] 或非数组）时视为权威字段，绝不回退 sugs/items 掩盖空结果。
        Some(val) => val.as_array(),
        None => data.and_then(|d| d.get("sugs")).and_then(|x| x.as_array())
            .or_else(|| data.and_then(|d| d.get("items")).and_then(|x| x.as_array())),
    };
    let Some(arr) = arr else { return Vec::new() };
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for item in arr {
        if out.len() >= 10 { break; }
        let raw_text = match item {
            serde_json::Value::String(s) => s.as_str(),
            serde_json::Value::Object(_) => item.get("text").or_else(|| item.get("name"))
                .and_then(|t| t.as_str()).unwrap_or(""),
            _ => "",
        };
        let text = crate::sanitize::sanitize_single_line(raw_text).trim().to_string();
        if !text.is_empty() && seen.insert(text.clone()) {
            out.push(text);
        }
    }
    out
}

/// suggests <关键词> [--json]：GET /api/sns/web/v1/sug/recommend，不强求 web_session 登录态。
/// 空列表退 0；参数错误退 2；LoginExpired 退 3；风控退 5；其它失败退 1。
pub async fn cmd_suggests(env: Option<&str>, keyword: &str, json: bool) -> i32 {
    let cleaned = match precheck_readonly_keyword(keyword, json) {
        Ok(k) => k,
        Err(code) => return code,
    };
    let mut session = match build_session(env) {
        Ok(s) => s,
        Err(msg) => {
            if json {
                emit_stdout(&serde_json::json!({"ok": false, "error": msg, "msg": msg}).to_string());
            }
            eprintln!("{msg}");
            return 1;
        }
    };
    let qs = crate::api::urlencode(&[("keyword", cleaned.as_str())]);
    let api = format!("/api/sns/web/v1/sug/recommend?{qs}");
    match crate::http::get_api_typed(&mut session, &api).await {
        Ok(v) => {
            let items = extract_suggests(&v);
            if json {
                emit_stdout(&serde_json::json!({"ok": true, "keyword": cleaned, "count": items.len(), "items": items}).to_string());
            } else {
                for item in &items {
                    println!("{item}");
                }
                if items.is_empty() {
                    eprintln!("未找到联想词建议");
                }
            }
            0
        }
        Err(e) => report_readonly_error(&e, json),
    }
}

/// topics <关键词> [--json]：POST /web_api/sns/v1/search/topic，只发 1 个业务请求（不调 bootstrap_typed）。
/// 空列表退 0；参数错误退 2；LoginExpired 退 3；风控退 5；其它失败退 1。
pub async fn cmd_topics(env: Option<&str>, keyword: &str, json: bool) -> i32 {
    let cleaned = match precheck_readonly_keyword(keyword, json) {
        Ok(k) => k,
        Err(code) => return code,
    };
    let mut session = match build_session(env) {
        Ok(s) => s,
        Err(msg) => {
            if json {
                emit_stdout(&serde_json::json!({"ok": false, "error": msg, "msg": msg}).to_string());
            }
            eprintln!("{msg}");
            return 1;
        }
    };
    let body = serde_json::json!({
        "keyword": cleaned,
        "suggest_topic_request": { "title": "", "desc": format!("#{cleaned}") },
        "page": { "page_size": 20, "page": 1 }
    });
    match crate::http::post_api_typed(&mut session, "/web_api/sns/v1/search/topic", &body.to_string()).await {
        Ok(v) => {
            let topics = crate::creator::map_topic_candidates(&v);
            if json {
                let items: Vec<serde_json::Value> = topics.iter().map(|t| {
                    let mut clean_topic = t.clone();
                    clean_topic.name = crate::sanitize::sanitize_single_line(&t.name);
                    clean_topic.id = crate::sanitize::sanitize_single_line(&t.id);
                    let mut item = crate::creator::topic_entity_json(&clean_topic);
                    if t.view_num != 0 {
                        item["view_num"] = serde_json::json!(t.view_num);
                    }
                    item
                }).collect();
                emit_stdout(&serde_json::json!({
                    "ok": true,
                    "keyword": cleaned,
                    "source": "creator_topic_search",
                    "count": items.len(),
                    "items": items,
                    "msg": "查询完成（结果为平台话题候选）"
                }).to_string());
            } else if topics.is_empty() {
                println!("未找到匹配的平台话题候选（可缩短关键词重试，或直接用 search 搜索相关笔记）");
            } else {
                for (i, t) in topics.iter().enumerate() {
                    println!("{}. {} (id: {})", i + 1, crate::sanitize::sanitize_single_line(&t.name), crate::sanitize::sanitize_single_line(&t.id));
                }
            }
            0
        }
        Err(e) => report_readonly_error(&e, json),
    }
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
    /// 本轮已成功下载字节但**本地落盘失败**（权限 / 磁盘 / 目标被占用等）：
    /// 此类失败不得触发默认 URL 回退（网络与内容都正常，回退重下毫无意义且多一次请求）。
    local_write_failed: bool,
}

impl PosOutcome {
    fn failed(error: String, resolution: &str) -> Self {
        let error = crate::error::sanitize_error_text(&error).chars().take(200).collect::<String>();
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
            local_write_failed: false,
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
            local_write_failed: false,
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
    if let Err(e) = crate::token_index::write_bytes_atomic(&dest, bytes) {
        return PosOutcome {
            bytes: bytes.len() as u64,
            local_write_failed: true,
            ..PosOutcome::failed(format!("写文件失败: {e}"), resolution)
        };
    }
    let (width, height) = match crate::creator::image_size(bytes) {
        Some((w, h, _)) => (Some(w), Some(h)),
        None => (None, None),
    };
    let mut warnings = Vec::new();
    if width.is_none() {
        warnings.push(sanitize_warning_text(&format!(
            "第 {pos} 张图片尺寸未知（无法解析宽高），已照常落盘"
        )));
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
        local_write_failed: false,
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
        if bytes.len() < IMAGE_MIN_BYTES {
            continue;
        }
        let Some(fmt) = image_format(&bytes) else {
            continue;
        };
        let (width, height) = match crate::creator::image_size(&bytes) {
            Some((w, h, _)) => (Some(w), Some(h)),
            None => (None, None),
        };
        return Some(PosOutcome::cached(
            to_clean_abs_path(&cand).display().to_string(),
            bytes.len() as u64,
            width,
            height,
            fmt.to_string(),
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

/// 单张图片下载的共享上下文（Data Clumps 收敛）：client / 目录 / 安全 id / UA 恒成组传入。
struct DownloadImageCtx<'a> {
    client: &'a wreq::Client,
    img_dir: &'a Path,
    safe_id: &'a str,
    user_agent: &'a str,
}

/// 单个位次的完整下载：有高清候选先下高清；仅当高清失败且**不是本地写盘失败**时，
/// 才回退默认 URL 1 次（同一张图最多 2 次图片请求）。
async fn download_one_with_fallback(
    ctx: &DownloadImageCtx<'_>,
    pos: usize,
    src: &str,
    hd: Option<&str>,
) -> PosOutcome {
    let client = ctx.client;
    let img_dir = ctx.img_dir;
    let safe_id = ctx.safe_id;
    let user_agent = ctx.user_agent;
    let Some(hd) = hd else {
        return download_one(client, src, img_dir, safe_id, pos, user_agent, "default").await;
    };
    let out = download_one(client, hd, img_dir, safe_id, pos, user_agent, "hd").await;
    if out.saved || out.local_write_failed || src.is_empty() {
        return out;
    }
    let hd_err = out.error.unwrap_or_else(|| "未知原因".to_string());
    let mut out = download_one(client, src, img_dir, safe_id, pos, user_agent, "default").await;
    if out.saved {
        // 回退成功：resolution 已是 "default"、requested_url 已是默认 URL，只补提示。
        out.warnings.push(sanitize_warning_text(&format!(
            "第 {pos} 张高清图源不可用（{hd_err}），已回退默认清晰度成功下载"
        )));
    } else {
        let default_err = out.error.unwrap_or_else(|| "未知原因".to_string());
        let combined = format!("高清与默认 URL 均失败（高清: {hd_err}；默认: {default_err}）");
        out.error = Some(crate::error::sanitize_error_text(&combined).chars().take(200).collect());
    }
    out
}

/// 下载一张笔记的全部图片并给出完整报告（§35.2 / Ruling-13）。///
/// - `hd_candidates` 为 `None`、长度与 `images` 不匹配或对应项为空串时，该图直接走 `images[i]`；
/// - 位次处理严格按：缓存复用（0 请求）→ 网络下载（3-worker 滑动窗口流水，峰值并发 ≤3）→
///   高清失败时**仅对该位次**串行回退 1 次默认 URL（同一张图最多 2 次图片请求）；
/// - `manifest_entries` 固定按 `index = 1..=source_total` 升序、元素数恒等于 `images.len()`。
/// - 所有单图失败记入报告/清单，函数恒返回 `Ok`；保留 `Result` 签名兼容调用方。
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

    // Step B：3-worker 窗口流水线（保持 max_in_flight <= 3，无批次栅栏）：
    // 空闲 worker 立刻领取下一个待下载位次，慢项不会阻塞后续位次。
    // 有非空高清候选先下高清（仅非本地写盘失败才回退 1 次默认 URL），否则直接下默认 URL。
    let mut queue: Vec<(usize, String, Option<String>)> = Vec::new();
    for (i, src) in images.iter().enumerate() {
        if src.is_empty() || outcomes[i].is_some() {
            continue;
        }
        queue.push((i, src.clone(), hd_for(i).map(str::to_string)));
    }
    let expected_jobs = queue.len();
    if expected_jobs > 0 {
        let (tx_in, rx_in) = tokio::sync::mpsc::channel::<(usize, String, Option<String>)>(3);
        let (tx_out, mut rx_out) = tokio::sync::mpsc::unbounded_channel::<(usize, PosOutcome)>();
        let rx_in = Arc::new(tokio::sync::Mutex::new(rx_in));
        let feeder = tokio::spawn(async move {
            for job in queue {
                if tx_in.send(job).await.is_err() {
                    break;
                }
            }
        });
        let mut workers = tokio::task::JoinSet::new();
        for _ in 0..3 {
            let rx_in = rx_in.clone();
            let tx_out = tx_out.clone();
            let client = client.clone();
            let img_dir = img_dir.to_path_buf();
            let safe_id = safe_id.clone();
            let user_agent = user_agent.to_string();
            workers.spawn(async move {
                loop {
                    let job = {
                        let mut guard = rx_in.lock().await;
                        guard.recv().await
                    };
                    let Some((i, src, hd)) = job else {
                        break;
                    };
                    let ctx = DownloadImageCtx {
                        client: &client,
                        img_dir: &img_dir,
                        safe_id: &safe_id,
                        user_agent: &user_agent,
                    };
                    let out = download_one_with_fallback(&ctx, i + 1, &src, hd.as_deref()).await;
                    if tx_out.send((i, out)).is_err() {
                        break;
                    }
                }
            });
        }
        drop(tx_out);
        let mut received = 0usize;
        while received < expected_jobs {
            let Some((i, out)) = rx_out.recv().await else {
                break;
            };
            outcomes[i] = Some(out);
            received += 1;
        }
        let _ = feeder.await;
        while workers.join_next().await.is_some() {}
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
        warnings.extend(out.warnings.iter().map(|w| sanitize_warning_text(w)));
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
        warnings.push(sanitize_warning_text(&format!("第 {pos} 张图片未保存（{reason}）")));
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

/// 单篇笔记抓取结果（§11.3 / Task 11）：正文一旦拿到，后续评论/图片错误进入
/// `warnings` 或 `fatal_error`（仅 3/5 致命风控/登录失效），不丢已抓正文。
#[derive(Debug, Clone)]
pub struct FetchedNoteOutcome {
    pub note: Note,
    pub comments: Vec<Comment>,
    pub big: Vec<(String, u64)>,
    pub warnings: Vec<String>,
    pub fatal_error: Option<crate::error::ApiError>,
    pub note_id: String,
}

/// 评论请求计划（在 cli.rs 用公开 http::get_api_typed 实现页数与总请求预算，
/// 无需修改 src/api/comment.rs 的公开签名）。
#[derive(Debug, Clone)]
struct CommentPlan {
    enabled: bool,
    max_pages: usize,
    max_total_requests: usize,
    max_sub_roots: usize,
    max_sub_pages: usize,
    strict_roots: bool,
    hint_default_roots: bool,
}

impl CommentPlan {
    fn none() -> Self {
        Self { enabled: false, max_pages: 0, max_total_requests: 0, max_sub_roots: 0, max_sub_pages: 0, strict_roots: false, hint_default_roots: false }
    }
    fn first_page() -> Self {
        Self { enabled: true, max_pages: 1, max_total_requests: 1, max_sub_roots: 0, max_sub_pages: 0, strict_roots: false, hint_default_roots: false }
    }
    fn all_comments() -> Self {
        Self { enabled: true, max_pages: 20, max_total_requests: 40, max_sub_roots: 0, max_sub_pages: 0, strict_roots: false, hint_default_roots: false }
    }
    fn replies(max_roots: Option<usize>) -> Self {
        match max_roots {
            Some(n) => {
                let sub_pages = 5usize;
                Self { enabled: true, max_pages: 20, max_total_requests: 40, max_sub_roots: n, max_sub_pages: sub_pages, strict_roots: true, hint_default_roots: false }
            }
            None => Self { enabled: true, max_pages: 20, max_total_requests: 40, max_sub_roots: 3, max_sub_pages: 3, strict_roots: true, hint_default_roots: true },
        }
    }
    fn full_strict() -> Self {
        Self { enabled: true, max_pages: 30, max_total_requests: 200, max_sub_roots: usize::MAX, max_sub_pages: 10, strict_roots: true, hint_default_roots: false }
    }
}

fn comment_delay_ms() -> u64 {
    std::env::var("XHS_COMMENT_DELAY_MS").ok().and_then(|s| s.parse::<u64>().ok()).unwrap_or(1500)
}

async fn comment_sleep() {
    let ms = comment_delay_ms();
    if ms > 0 { tokio::time::sleep(Duration::from_millis(ms)).await; }
}

/// 篇间节流覆盖：XHS_FETCH_NOTE_GAP_MS 为合法 u64（含 "0"）优先；否则 XHS_COMMENT_DELAY_MS 解析为整数等于 0 时返回 Some(0)；都无则 None（调用方走默认节流）。
pub fn note_gap_override_ms(fetch_gap: Option<&str>, comment_delay: Option<&str>) -> Option<u64> {
    if let Some(v) = fetch_gap.and_then(|s| s.trim().parse::<u64>().ok()) {
        return Some(v);
    }
    if let Some(v) = comment_delay.and_then(|s| s.trim().parse::<i64>().ok())
        && v == 0
    {
        return Some(0);
    }
    None
}

fn next_cursor_value(data: &serde_json::Value, prev: &str) -> Option<String> {
    let has_more = data.get("has_more").and_then(|v| v.as_bool()).unwrap_or(false);
    if !has_more { return None; }
    let next = match data.get("cursor") {
        Some(serde_json::Value::String(s)) if !s.is_empty() => s.clone(),
        Some(serde_json::Value::Number(n)) => n.to_string(),
        _ => return None,
    };
    if next == prev { None } else { Some(next) }
}

/// 返回 (comments, warnings, fatal_error)。3/5 立即全局止损并放入 fatal_error；
/// 普通错误保留已抓评论并记 warning（不升级退出码）。
/// 从评论接口响应里取 `data.comments` 数组；缺失或非数组时返回空切片。
fn comment_rows_of(v: &serde_json::Value) -> &[serde_json::Value] {
    v.get("data")
        .and_then(|d| d.get("comments"))
        .and_then(|c| c.as_array())
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

async fn fetch_comments_plan(
    session: &mut crate::session::Session,
    url: &str,
    plan: &CommentPlan,
) -> (Vec<Comment>, Vec<String>, Option<crate::error::ApiError>) {
    use crate::api::urlencode;
    if !plan.enabled { return (Vec::new(), Vec::new(), None); }
    let parsed = parse_note_url(url);
    let note_id = parsed.note_id.as_str();
    let xsec_token = parsed.xsec_token.as_str();
    let mut warnings: Vec<String> = Vec::new();
    if plan.hint_default_roots {
        warnings.push("未指定 --max-roots：默认仅展开前 3 条一级评论的楼中楼（每根最多 3 页），如需调整请显式传 --max-roots 1..=20".to_string());
    }
    let mut all_rows: Vec<serde_json::Value> = Vec::new();
    let mut requests_used = 0usize;
    let mut truncated_by_budget = false;
    let mut budget_stopped = false;
    let mut stop_all_comments = false;
    let mut first_comment_req = true;
    let mut global_root_idx = 0usize;
    let mut cursor = String::new();

    for _page in 0..plan.max_pages {
        if stop_all_comments { break; }
        if requests_used >= plan.max_total_requests {
            truncated_by_budget = true;
            break;
        }
        let query = urlencode(&[
            ("note_id", note_id),
            ("cursor", cursor.as_str()),
            ("top_comment_id", ""),
            ("image_formats", "jpg,webp,avif"),
            ("xsec_token", xsec_token),
        ]);
        let api = format!("/api/sns/web/v2/comment/page?{query}");
        if !first_comment_req { comment_sleep().await; }
        first_comment_req = false;
        requests_used += 1;
        let v = match crate::http::get_api_typed(session, &api).await {
            Ok(v) => v,
            Err(e) => {
                let code = crate::error::exit_code_of(&e);
                if crate::error::is_risk_or_login_code(code) {
                    let mut c = crate::api::comment::map_comment_rows(&all_rows);
                    c.sort_by_key(|x| std::cmp::Reverse(x.likes));
                    return (c, warnings, Some(e));
                }
                warnings.push(sanitize_warning_text(&format!("拉取评论失败（{note_id}）: {}", format_api_error_brief(&e))));
                break;
            }
        };
        let data = v.get("data");
        for row in comment_rows_of(&v) {
            if stop_all_comments || budget_stopped { break; }
            let current_root_idx = global_root_idx;
            global_root_idx += 1;
            let mut r = row.clone();
            let has_sub = r.get("sub_comment_has_more").and_then(|x| x.as_bool()).unwrap_or(false);
            if plan.strict_roots && has_sub && current_root_idx < plan.max_sub_roots {
                let sub_id = r.get("id").and_then(|x| x.as_str()).unwrap_or("").to_string();
                if !sub_id.is_empty() {
                    let mut sub_cursor = r.get("sub_comment_cursor").and_then(|x| x.as_str()).unwrap_or("").to_string();
                    let mut sub_rows: Vec<serde_json::Value> = r.get("sub_comments").and_then(|x| x.as_array()).cloned().unwrap_or_default();
                    let mut sub_req_idx = 0usize;
                    for _sp in 0..plan.max_sub_pages {
                        if requests_used >= plan.max_total_requests {
                            budget_stopped = true;
                            truncated_by_budget = true;
                            stop_all_comments = true;
                            break;
                        }
                        if sub_req_idx > 0 { comment_sleep().await; }
                        sub_req_idx += 1;
                        requests_used += 1;
                        let sq = urlencode(&[
                            ("note_id", note_id),
                            ("root_comment_id", sub_id.as_str()),
                            ("num", "30"),
                            ("cursor", sub_cursor.as_str()),
                            ("image_formats", "jpg,webp,avif"),
                            ("top_comment_id", ""),
                            ("xsec_token", xsec_token),
                        ]);
                        let sub_api = format!("/api/sns/web/v2/comment/sub/page?{sq}");
                        match crate::http::get_api_typed(session, &sub_api).await {
                            Ok(sv) => {
                                if let Some(arr) = sv.get("data").and_then(|d| d.get("comments")).and_then(|c| c.as_array()) {
                                    crate::api::comment::push_rows_dedup(&mut sub_rows, arr);
                                }
                                if let Some(sd) = sv.get("data") {
                                    match next_cursor_value(sd, &sub_cursor) {
                                        Some(nx) => sub_cursor = nx,
                                        None => break,
                                    }
                                } else { break; }
                            }
                            Err(e) => {
                                let code = crate::error::exit_code_of(&e);
                                if crate::error::is_risk_or_login_code(code) {
                                    if let Some(obj) = r.as_object_mut() { obj.insert("sub_comments".to_string(), serde_json::Value::Array(sub_rows)); }
                                    crate::api::comment::push_rows_dedup(&mut all_rows, std::slice::from_ref(&r));
                                    let mut c = crate::api::comment::map_comment_rows(&all_rows);
                                    c.sort_by_key(|x| std::cmp::Reverse(x.likes));
                                    return (c, warnings, Some(e));
                                }
                                warnings.push(sanitize_warning_text(&format!("楼中楼评论部分拉取失败（root {sub_id}）: {}", format_api_error_brief(&e))));
                                break;
                            }
                        }
                    }
                    if let Some(obj) = r.as_object_mut() {
                        obj.insert("sub_comments".to_string(), serde_json::Value::Array(sub_rows));
                    }
                }
            }
            crate::api::comment::push_rows_dedup(&mut all_rows, std::slice::from_ref(&r));
        }
        let has_more_now = data.and_then(|d| d.get("has_more")).and_then(|x| x.as_bool()).unwrap_or(false);
        match data.and_then(|d| next_cursor_value(d, &cursor)) {
            Some(nx) => cursor = nx,
            None => {
                if has_more_now { truncated_by_budget = true; }
                break;
            }
        }
        if _page + 1 >= plan.max_pages && has_more_now {
            truncated_by_budget = true;
        }
    }
    if truncated_by_budget {
        warnings.push("truncated_by_budget: true（达到评论页数或请求预算上限，已优雅停止）".to_string());
    }
    let mut comments = crate::api::comment::map_comment_rows(&all_rows);
    comments.sort_by_key(|x| std::cmp::Reverse(x.likes));
    (comments, warnings, None)
}

/// HTML 兜底请求 URL：非空 XHS_EDITH_BASE_URL_OVERRIDE（经参数传入）时用 http::full_url 便于 mock 拦截；
/// 未设置或为空时拼生产网页域名 https://www.xiaohongshu.com{path_with_query}。
pub fn html_fallback_url_for(path_with_query: &str, edith_override: Option<&str>) -> String {
    let has_override = edith_override.map(|s| !s.trim().is_empty()).unwrap_or(false);
    if has_override {
        format!("{}{}", edith_override.unwrap().trim().trim_end_matches('/'), path_with_query)
    } else {
        format!("https://www.xiaohongshu.com{path_with_query}")
    }
}

fn business_err(msg: String) -> crate::error::ApiError {
    crate::error::ApiError { kind: crate::error::ErrorKind::Business, code: None, message: msg, verify_type: None, verify_uuid: None }
}

fn login_err(msg: String) -> crate::error::ApiError {
    crate::error::ApiError { kind: crate::error::ErrorKind::LoginExpired, code: Some(-100), message: msg, verify_type: None, verify_uuid: None }
}

fn risk_err_html(msg: String, headers: &[(String, String)]) -> crate::error::ApiError {
    let pick = |name: &str| headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.clone());
    crate::error::ApiError { kind: crate::error::ErrorKind::RiskBlocked, code: None, message: msg, verify_type: pick("verifytype"), verify_uuid: pick("verifyuuid") }
}

fn explicit_note_ids(card: &serde_json::Value, entry: &serde_json::Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for obj in [card, entry] {
        for k in ["note_id", "noteId", "id"] {
            if let Some(s) = obj.get(k).and_then(|v| v.as_str()) {
                let t = s.trim();
                if !t.is_empty() && t != "undefined" && t != "null" && !out.iter().any(|x| x == t) {
                    out.push(t.to_string());
                }
            }
        }
    }
    out
}

fn card_from_html_value(n: &serde_json::Value) -> Option<Note> {
    if n.is_null() || !n.is_object() { return None; }
    let user_nick = n.get("user").and_then(|u| u.get("nickname")).or_else(|| n.pointer("/userInfo/nickname")).and_then(|x| x.as_str()).unwrap_or("").to_string();
    let ii = n.get("interactInfo").or_else(|| n.get("interact_info"));
    let num_field = |obj: Option<&serde_json::Value>, k1: &str, k2: &str| -> i64 {
        obj.and_then(|o| o.get(k1).or_else(|| o.get(k2))).map(crate::api::num).unwrap_or(0)
    };
    let imgs: Vec<serde_json::Value> = n.get("imageList").or_else(|| n.get("image_list")).and_then(|x| x.as_array()).map(|arr| {
        arr.iter().map(|im| {
            if let Some(s) = im.as_str() { return serde_json::json!({"url_default": s}); }
            if let Some(obj) = im.as_object() {
                let mut m = obj.clone();
                if !m.contains_key("url_default") {
                    let url = m.get("urlDefault").or_else(|| m.get("url")).cloned().unwrap_or(serde_json::Value::String(String::new()));
                    m.insert("url_default".to_string(), url);
                }
                return serde_json::Value::Object(m);
            }
            im.clone()
        }).collect()
    }).unwrap_or_default();
    let tags: Vec<serde_json::Value> = n.get("tagList").or_else(|| n.get("tag_list")).and_then(|x| x.as_array()).map(|arr| {
        arr.iter().map(|t| {
            if let Some(s) = t.as_str() { serde_json::json!({"name": s}) } else { t.clone() }
        }).collect()
    }).unwrap_or_default();
    let card = serde_json::json!({
        "title": n.get("title").cloned().unwrap_or(serde_json::Value::String(String::new())),
        "desc": n.get("desc").cloned().unwrap_or(serde_json::Value::String(String::new())),
        "type": n.get("type").cloned().unwrap_or(serde_json::json!("normal")),
        "user": { "nickname": user_nick },
        "ip_location": n.get("ipLocation").or_else(|| n.get("ip_location")).cloned().unwrap_or(serde_json::Value::String(String::new())),
        "interact_info": {
            "liked_count": num_field(ii, "likedCount", "liked_count"),
            "collected_count": num_field(ii, "collectedCount", "collected_count"),
            "comment_count": num_field(ii, "commentCount", "comment_count"),
        },
        "image_list": imgs,
        "tag_list": tags,
    });
    crate::api::map_note(&serde_json::json!({"data": {"items": [{"note_card": card}]}}))
}

fn parse_state_object(html: &str, marker: &str) -> Option<serde_json::Value> {
    let pos = html.find(marker)?;
    let after = &html[pos + marker.len()..];
    let eq_pos = after.find('=')?;
    let rest = &after[eq_pos + 1..];
    let start = rest.find('{')?;
    let mut depth = 0i32;
    let mut in_str = false;
    let mut escaped = false;
    let mut end_idx = None;
    for (byte_i, ch) in rest[start..].char_indices() {
        if in_str {
            if escaped { escaped = false; continue; }
            if ch == '\\' { escaped = true; continue; }
            if ch == '"' { in_str = false; }
            continue;
        }
        match ch {
            '"' => in_str = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 { end_idx = Some(start + byte_i + 1); break; }
            }
            _ => {}
        }
    }
    let obj_text = &rest[..end_idx?];
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(obj_text) { return Some(v); }
    let replaced = replace_undefined_outside_strings(obj_text);
    serde_json::from_str::<serde_json::Value>(&replaced).ok()
}

fn replace_undefined_outside_strings(text: &str) -> String {
    let b = text.as_bytes();
    let is_word = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c == b'$';
    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    let mut in_str = false;
    let mut escaped = false;
    while i < b.len() {
        if in_str {
            if b[i].is_ascii() {
                let ch = b[i];
                out.push(ch as char);
                i += 1;
                if escaped { escaped = false; continue; }
                if ch == b'\\' { escaped = true; continue; }
                if ch == b'"' { in_str = false; }
            } else {
                let ch = text[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
            }
            continue;
        }
        if b[i] == b'"' { in_str = true; out.push('"'); i += 1; continue; }
        if text[i..].starts_with("undefined")
            && (i == 0 || !is_word(b[i - 1]))
            && (i + 9 >= b.len() || !is_word(b[i + 9]))
        {
            out.push_str("null");
            i += 9;
            continue;
        }
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn find_note_detail_map(state: &serde_json::Value) -> Option<&serde_json::Map<String, serde_json::Value>> {
    for m in [
        state.pointer("/note/noteDetailMap"),
        state.pointer("/Main/noteDetailMap"),
        state.get("noteDetailMap"),
        state.pointer("/Main/note/noteDetailMap"),
    ] {
        if let Some(obj) = m.and_then(|x| x.as_object()).filter(|o| !o.is_empty()) {
            return Some(obj);
        }
    }
    if let Some(top) = state.as_object() {
        for v in top.values() {
            if let Some(obj) = v.get("noteDetailMap").and_then(|x| x.as_object()).filter(|o| !o.is_empty()) {
                return Some(obj);
            }
        }
    }
    None
}

enum HtmlExtractErr {
    IdMismatch,
    NoDetailMap,
    NoTargetNote,
}

fn extract_target_note_from_html(html: &str, note_id: &str) -> Result<(Note, bool), HtmlExtractErr> {
    let mut last_err: Option<HtmlExtractErr> = None;
    for marker in ["window.__INITIAL_STATE__", "window.__INITIAL_SSR_STATE__"] {
        let Some(state) = parse_state_object(html, marker) else { continue };
        if let Some(map) = find_note_detail_map(&state) {
            for (map_key, entry) in map.iter() {
                let card = entry.get("note").filter(|n| n.is_object()).unwrap_or(entry);
                let ids = explicit_note_ids(card, entry);
                if map_key == note_id || ids.iter().any(|id| id == note_id) {
                    return card_from_html_value(card).map(|n| (n, false)).ok_or(HtmlExtractErr::NoTargetNote);
                }
            }
            if map.len() == 1 {
                let (_, entry) = map.iter().next().unwrap();
                let card = entry.get("note").filter(|n| n.is_object()).unwrap_or(entry);
                if explicit_note_ids(card, entry).is_empty() {
                    return card_from_html_value(card).map(|n| (n, true)).ok_or(HtmlExtractErr::NoTargetNote);
                }
            }
            if !matches!(last_err, Some(HtmlExtractErr::IdMismatch)) { last_err = Some(HtmlExtractErr::IdMismatch); }
            continue;
        }
        last_err.get_or_insert(HtmlExtractErr::NoDetailMap);
    }
    Err(last_err.unwrap_or(HtmlExtractErr::NoDetailMap))
}

fn html_title_text(html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let Some(start_tag) = lower.find("<title") else { return String::new() };
    let after = &html[start_tag + 6..];
    let Some(gt) = after.find('>') else { return String::new() };
    let content = &after[gt + 1..];
    let end = content.to_ascii_lowercase().find("</title>").unwrap_or(content.len());
    content[..end].trim().to_string()
}

fn query_xsec_source(raw_url: &str) -> Option<String> {
    let q = raw_url.split('#').next().unwrap_or(raw_url).split_once('?').map(|(_, q)| q).unwrap_or("");
    for pair in q.split('&') {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        if k == "xsec_source" && !v.is_empty() {
            return Some(v.to_string());
        }
    }
    None
}

/// --html 兜底拉取详情：不跟随重定向，严格按 §71.1 身份硬校验与 §71.2 风控/登录/业务三层判别。
async fn get_note_via_html(
    session: &mut crate::session::Session,
    html_target_url: &str,
    note_id: &str,
    explicit_source: Option<&str>,
) -> Result<Note, crate::error::ApiError> {
    let parsed = parse_note_url(html_target_url);
    let xsec_source = explicit_source
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| query_xsec_source(html_target_url))
        .unwrap_or_else(|| "pc_feed".to_string());
    let query = crate::api::urlencode(&[
        ("xsec_token", parsed.xsec_token.as_str()),
        ("xsec_source", xsec_source.as_str()),
    ]);
    let path_with_query = format!("/explore/{note_id}?{query}");
    let edith_ov = std::env::var("XHS_EDITH_BASE_URL_OVERRIDE").ok();
    let full = html_fallback_url_for(&path_with_query, edith_ov.as_deref());
    let client = crate::http::build_client_no_redirect().map_err(business_err)?;
    let cookie_header = crate::config::cookie_header(&session.cookies);
    let raw = crate::http::send_request(
        &client,
        "GET",
        &full,
        &[
            ("user-agent".to_string(), session.user_agent.clone()),
            ("cookie".to_string(), cookie_header),
            ("accept".to_string(), "text/html,application/xhtml+xml".to_string()),
            ("referer".to_string(), "https://www.xiaohongshu.com/".to_string()),
        ],
        None,
        None,
    ).await.map_err(business_err)?;
    if raw.status == 302 || raw.status == 301 || raw.status == 303 || raw.status == 307 || raw.status == 308 {
        let location = raw.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("location")).map(|(_, v)| v.as_str()).unwrap_or("");
        let loc_lower = location.to_ascii_lowercase();
        let loc_risk = loc_lower.contains("website-login/captcha")
            || loc_lower.contains("captcha")
            || loc_lower.contains("verifyuuid=")
            || loc_lower.contains("verifytype=")
            || loc_lower.contains("/verify");
        if loc_risk {
            // 不附带 verify_uuid 长 token，避免 stderr 泄露完整 Location query 值
            let headers_no_token: Vec<(String, String)> = raw.headers.iter().filter(|(k, _)| !k.eq_ignore_ascii_case("verifyuuid")).cloned().collect();
            return Err(risk_err_html("HTML 兜底被重定向至平台安全验证页（未跟随跳转），可在浏览器完成验证后运行 xhs-cli risk-verify".to_string(), &headers_no_token));
        }
        if loc_lower.contains("/login") || loc_lower.contains("passport.") {
            return Err(login_err("HTML 兜底重定向至登录页（/login），登录态已失效".to_string()));
        }
        return Err(business_err(format!("HTML 兜底返回未预期的重定向（状态码 {}）", raw.status)));
    }
    if matches!(raw.status, 461 | 471 | 429 | 406) {
        return Err(risk_err_html(format!("HTML 页面返回风控状态码 {}", raw.status), &raw.headers));
    }
    if !(200..300).contains(&raw.status) {
        return Err(business_err(format!("HTML 请求失败 HTTP {}", raw.status)));
    }
    match extract_target_note_from_html(&raw.body, note_id) {
        Ok((note, used_idless)) => {
            if used_idless {
                eprintln!("提示：HTML 兜底页面未携带笔记 ID 字段，已按唯一 SSR 条目映射（请核对落盘标题与正文）");
            }
            Ok(note)
        }
        Err(extract_err) => {
            let title_lc = html_title_text(&raw.body).to_ascii_lowercase();
            let final_url_lc = full.to_ascii_lowercase();
            let head_raw = &raw.body[..floor_char_boundary(&raw.body, 32768)];
            let head_lc = head_raw.to_ascii_lowercase();
            let head_end = head_lc.find("</head>").unwrap_or(head_raw.len()).min(floor_char_boundary(head_raw, head_raw.len()));
            let head = &head_raw[..head_end];
            let head_lower = head.to_ascii_lowercase();
            let risk_shell = title_lc.contains("安全验证")
                || title_lc.contains("security verification")
                || title_lc.contains("captcha")
                || final_url_lc.contains("website-login/captcha")
                || final_url_lc.contains("verifyuuid=")
                || head_lower.contains("<meta name=\"verifytype\"")
                || head_lower.contains("window.__verify_uuid__")
                || head_lower.contains("name=\"verifytype\"");
            if risk_shell {
                return Err(risk_err_html("HTML 兜底未提取到目标笔记且页面外壳含平台安全验证特征，触发风控".to_string(), &raw.headers));
            }
            let has_detail_map = raw.body.contains("noteDetailMap");
            let login_shell = title_lc == "登录"
                || title_lc == "login"
                || title_lc.contains("登录 - 小红书")
                || (!has_detail_map && (raw.body.contains("login-modal") || raw.body.contains("login-container")));
            if login_shell {
                return Err(login_err("HTML 页面为登录页或含登录跳转特征，登录态已失效".to_string()));
            }
            let detail = match extract_err {
                HtmlExtractErr::IdMismatch => format!(
                    "HTML 兜底返回的笔记与目标 note_id（{}…）不一致，已拒绝落盘以防张冠李戴（可能为网页端降级/推荐页或触发风控）；本次未覆盖已有落盘文件",
                    note_id.chars().take(8).collect::<String>()
                ),
                HtmlExtractErr::NoDetailMap => "HTML 中未包含 noteDetailMap（未找到目标笔记数据）".to_string(),
                HtmlExtractErr::NoTargetNote => "HTML 中未包含目标笔记数据（卡片正文解析失败）".to_string(),
            };
            Err(business_err(detail))
        }
    }
}

fn floor_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    while i > 0 && !s.is_char_boundary(i) { i -= 1; }
    i
}

/// 单篇笔记抓取的入参上下文（Data Clumps 收敛）：9 个散参数打包成一个具名结构体。
struct FetchNotePlan<'a> {
    session: &'a mut crate::session::Session,
    img_client: Option<&'a wreq::Client>,
    url: &'a str,
    note_id: &'a str,
    img_dir: &'a Path,
    plan: CommentPlan,
    html: bool,
    html_source: Option<&'a str>,
    user_agent: &'a str,
}

async fn fetch_one_note_with_plan(
    req: FetchNotePlan<'_>,
) -> Result<(FetchedNoteOutcome, Option<DownloadImagesReport>), crate::error::ApiError> {
    let FetchNotePlan { session, img_client, url, note_id, img_dir, plan, html, html_source, user_agent } = req;
    // 外层 Err 只代表正文详情没拿到（§11.3 主线程裁决 4）。
    // §4.3：--html 仅作兜底——有 token 先试 /feed，仅当 ErrorKind::Business（非 3/5）才发 1 次 HTML GET；
    // 缺 token 且显式 --html 时直接走 HTML 兜底（调用方预检放行）。不带 --html 缺 token 由预检 0 网络拦截。
    let token_present = !parse_note_url(url).xsec_token.is_empty();
    let note = if html && !token_present {
        get_note_via_html(session, url, note_id, html_source).await?
    } else if html {
        match get_note_typed(session, url).await {
            Ok(n) => n,
            Err(e) if e.kind == crate::error::ErrorKind::Business => {
                get_note_via_html(session, url, note_id, html_source).await?
            }
            Err(e) => return Err(e),
        }
    } else {
        get_note_typed(session, url).await?
    };
    let (comments, mut warnings, fatal_error) = fetch_comments_plan(session, url, &plan).await;
    let mut image_report: Option<DownloadImagesReport> = None;
    let mut big: Vec<(String, u64)> = Vec::new();
    // 若评论阶段已触发 3/5 风控/登录失效，立即止损，不再发图片请求；
    // 图片阶段自身的任何失败只进 warnings，绝不升级退出码。
    if fatal_error.is_none() && let Some(client) = img_client {
        if !note.images.is_empty() && let Err(e) = std::fs::create_dir_all(img_dir) {
            warnings.push(sanitize_warning_text(&format!("创建图片目录失败 {}: {e}", img_dir.display())));
        }
        match download_images_with_report(client, &note.images, Some(&note.image_hd_urls), img_dir, note_id, user_agent).await {
            Ok(report) => {
                big = report.ok.clone();
                for w in &report.warnings {
                    if !warnings.contains(w) { warnings.push(w.clone()); }
                }
                image_report = Some(report);
            }
            Err(e) => warnings.push(sanitize_warning_text(&format!("图片下载失败（{note_id}）: {e}"))),
        }
    }
    Ok((FetchedNoteOutcome { note, comments, big, warnings, fatal_error, note_id: note_id.to_string() }, image_report))
}

/// 旧目录批量入口：保留签名（默认 images=true），内部委托 cmd_fetch_with_opts。
pub async fn cmd_fetch(env: Option<&str>, dir: &str, picks: &str) -> i32 {
    cmd_fetch_with_opts(env, dir, picks, true).await
}

/// Task 10 兼容入口：仅当 images 为真时才下图；评论策略按目录模式新契约走 FetchDirFlags::default()（首屏 1 页）。
pub async fn cmd_fetch_with_opts(env: Option<&str>, dir: &str, picks: &str, images: bool) -> i32 {
    cmd_fetch_dir_with_flags(env, dir, picks, images, &FetchDirFlags::default()).await
}

/// 目录模式扩展参数（Task 11）：评论模式、楼中楼根数、脱敏、JSON、HTML 兜底。
#[derive(Debug, Clone, Default)]
pub struct FetchDirFlags {
    pub comments: bool,
    /// 下载评论晒图并写 comment_images_manifest.json（隐含开启第 1 页评论）。
    pub comment_images: bool,
    pub all_comments: bool,
    pub replies: bool,
    pub full_comments: bool,
    pub max_roots: Option<usize>,
    pub redact: bool,
    pub json: bool,
    pub html: bool,
}

/// 校验 --source：仅允许 1..=32 位 ASCII 字母数字或下划线 [A-Za-z0-9_]（Spec §12.1，0 网络预检）。
pub fn parse_source_value(raw: &str) -> Result<String, String> {
    let s = raw.trim();
    if s.is_empty() || s.len() > 32 || !s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return Err(format!("--source 仅允许 1..=32 位字母、数字或下划线 [A-Za-z0-9_]，收到: {raw:?}"));
    }
    Ok(s.to_string())
}

/// 解析 --max-roots：必须纯 ASCII 数字且 1..=20（拒 +3 / 3abc / 0 / 21）。
pub fn parse_max_roots_value(raw: &str) -> Result<usize, String> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("--max-roots 必须是 1..=20 的整数（纯数字），收到: {raw}"));
    }
    match raw.parse::<usize>() {
        Ok(n) if (1..=20).contains(&n) => Ok(n),
        _ => Err(format!("--max-roots 必须在 1..=20 范围内，收到: {raw}")),
    }
}

fn comment_plan_for_flags(
    comments: bool,
    all_comments: bool,
    replies: bool,
    full_comments: bool,
    max_roots: Option<usize>,
    default_first_page: bool,
) -> CommentPlan {
    if replies { return CommentPlan::replies(max_roots); }
    if all_comments { return CommentPlan::all_comments(); }
    if full_comments { return CommentPlan::full_strict(); }
    if comments || default_first_page { return CommentPlan::first_page(); }
    CommentPlan::none()
}

fn note_json_item(v: &FetchedNoteOutcome, dir: &Path, redact: bool) -> serde_json::Value {
    let comments: Vec<Comment> = if redact { v.comments.iter().map(redact_comment).collect() } else { v.comments.clone() };
    let abs_dir = to_clean_abs_path(dir).to_string_lossy().to_string();
    let images: Vec<serde_json::Value> = v.big.iter().map(|(p, sz)| serde_json::json!({"path": p, "size": sz})).collect();
    let mut item = serde_json::json!({
        "ok": true,
        "note_id": v.note_id,
        "saved_dir": abs_dir,
        "note": v.note,
        "comments": comments,
        "images": images,
        "warnings": sanitize_warnings(&v.warnings),
        "note_json": to_clean_abs_path(&dir.join("note.json")).to_string_lossy().to_string(),
        "md": to_clean_abs_path(&dir.join("笔记.md")).to_string_lossy().to_string(),
    });
    if v.warnings.iter().any(|w| w.contains("truncated_by_budget: true")) {
        item["truncated_by_budget"] = serde_json::Value::Bool(true);
    }
    item
}

fn write_note_item_files(
    dir: &Path,
    outcome: &FetchedNoteOutcome,
    redact: bool,
    account_tag: &str,
    fetched_at_ms: u64,
) -> Result<(std::path::PathBuf, std::path::PathBuf), String> {
    let comments: Vec<Comment> = if redact { outcome.comments.iter().map(redact_comment).collect() } else { outcome.comments.clone() };
    write_note_artifacts_with_tag(dir, outcome, &comments, fetched_at_ms, account_tag)
}

/// 目录挑选模式（新兄弟入口）：默认 FirstPageTolerant，每篇恰 1 个评论请求、0 sub 请求；
/// --full-comments 走 AllStrict（选中 >10 在 build_session 前退 2）。
pub async fn cmd_fetch_dir_with_flags(env: Option<&str>, dir: &str, picks: &str, images: bool, flags: &FetchDirFlags) -> i32 {
    if flags.max_roots.is_some() {
        // max_roots 已在分发层解析并校验范围，此处防御性兜底。
        if let Some(n) = flags.max_roots && !(1..=20).contains(&n) { eprintln!("--max-roots 必须在 1..=20 范围内"); return 2; }
    }
    let dir_path = Path::new(dir);
    let feeds_text = match std::fs::read_to_string(dir_path.join("feeds.json")) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("读 feeds.json 失败 {}: {e}", dir_path.join("feeds.json").display());
            return 1;
        }
    };
    let feeds: Vec<SearchRow> = match serde_json::from_str(&feeds_text) {
        Ok(f) => f,
        Err(e) => { eprintln!("解析 feeds.json 失败: {e}"); return 1; }
    };
    let picks = parse_picks(picks, feeds.len());
    if picks.is_empty() {
        if flags.json { emit_stdout(&serde_json::json!({"ok": false, "error": format!("--picks 为空或越界；feeds 共 {} 条", feeds.len()), "exit_code": 2}).to_string()); }
        else { eprintln!("--picks 为空或越界；feeds 共 {} 条", feeds.len()); }
        return 2;
    }
    if flags.full_comments && picks.len() > 10 {
        let msg = format!("批量全量评论一次最多 10 篇（本次选中 {} 篇），请减少选号数量或分批执行", picks.len());
        if flags.json { emit_stdout(&serde_json::json!({"ok": false, "error": msg, "exit_code": 2}).to_string()); }
        else { eprintln!("{msg}"); }
        return 2;
    }
    let plan = comment_plan_for_flags(flags.comments, flags.all_comments, flags.replies, flags.full_comments, flags.max_roots, true);
    let img_dir = dir_path.join("图");
    if images && let Err(e) = std::fs::create_dir_all(&img_dir) {
        eprintln!("创建图片目录失败 {}: {e}", img_dir.display());
        return 1;
    }
    let mut session = match build_session(env) {
        Ok(s) => s,
        Err(e) => { eprintln!("{e}"); return 1; }
    };
    if let Err(e) = crate::session::bootstrap_typed(&mut session).await {
        let code = crate::error::exit_code_of(&e);
        let brief = format_api_error_brief(&e);
        if flags.json {
            emit_stdout(&serde_json::json!({"ok": false, "count": 0, "total": picks.len(), "partial": false, "items": [], "error": brief, "exit_code": code, "warnings": []}).to_string());
        }
        eprintln!("{brief}");
        return code;
    }
    let account_tag = crate::token_index::current_account_tag(&session);
    let comment_img_client = if flags.comment_images {
        match build_image_client() {
            Ok(c) => Some(c),
            Err(e) => { eprintln!("{e}"); return 1; }
        }
    } else { None };
    let img_client = if images {
        match build_image_client() {
            Ok(c) => Some(c),
            Err(e) => { eprintln!("{e}"); return 1; }
        }
    } else { None };
    let t0 = now_ms();
    let mut ok: Vec<FetchedNoteOutcome> = Vec::new();
    let mut items_json: Vec<serde_json::Value> = Vec::new();
    let mut failures: Vec<serde_json::Value> = Vec::new();
    let mut bad: Vec<String> = Vec::new();
    let mut all_warnings: Vec<String> = Vec::new();
    let mut stop_err: Option<(i32, String, bool)> = None; // (code, msg, has_current_saved)
    let total = picks.len();

    for (idx, n) in picks.iter().enumerate() {
        if idx > 0 {
            let gap_env = std::env::var("XHS_FETCH_NOTE_GAP_MS").ok();
            let delay_env = std::env::var("XHS_COMMENT_DELAY_MS").ok();
            let gap = note_gap_override_ms(gap_env.as_deref(), delay_env.as_deref()).unwrap_or_else(|| rand::random_range(2000..=4000));
            if gap > 0 { tokio::time::sleep(Duration::from_millis(gap)).await; }
        }
        let row = &feeds[n - 1];
        let url = url_of(&row.id, &row.share);
        let row_source = query_xsec_source(&row.share);
        let ua = session.user_agent.clone();
        let sub_dir = dir_path.join(safe_note_id_for_file(&row.id));
        let sub_img_dir = sub_dir.join("images");
        let fetched = fetch_one_note_with_plan(FetchNotePlan {
            session: &mut session,
            img_client: img_client.as_ref(),
            url: &url,
            note_id: &row.id,
            img_dir: &sub_img_dir,
            plan: plan.clone(),
            html: flags.html,
            html_source: row_source.as_deref(),
            user_agent: &ua,
        }).await;
        let (mut outcome, image_report) = match fetched {
            Ok(v) => v,
            Err(e) => {
                let code = crate::error::exit_code_of(&e);
                let brief = format_api_error_brief(&e);
                if crate::error::is_risk_or_login_code(code) {
                    stop_err = Some((code, format!("  [{n}] {brief}"), false));
                    break;
                }
                failures.push(serde_json::json!({"note_id": row.id, "error": brief}));
                bad.push(format!("[{n}] {brief}"));
                continue;
            }
        };
        // 先落盘本篇文件与汇总 Markdown（在下方统一写汇总），遇 fatal_error 也先落盘再止损。
        let mut saved_ok = true;
        let fetched_at_ms = now_ms();
        match write_note_item_files(&sub_dir, &outcome, flags.redact, &account_tag, fetched_at_ms) {
            Ok(_) => {
                if let Some(report) = &image_report {
                    let file_name = format!("images_manifest-{}.json", safe_note_id_for_file(&outcome.note_id));
                    match write_images_manifest(dir_path, &file_name, &outcome.note_id, report) {
                        Ok(p) => { if flags.json { eprintln!("[images] {}", p.display()); } else { println!("[images] {}", p.display()); } }
                        Err(e) => eprintln!("[warn] {e}（不影响本篇正文）"),
                    }
                }
                if flags.comment_images && let Some(cic) = &comment_img_client {
                        match download_comment_images(cic, &ua, &sub_dir, &outcome.note_id, &outcome.comments).await {
                            Ok(rep) => {
                                let ci_warnings = comment_image_warnings(&rep);
                                if !ci_warnings.is_empty() {
                                    let comments_for_md: Vec<Comment> = if flags.redact { outcome.comments.iter().map(redact_comment).collect() } else { outcome.comments.clone() };
                                    let mut md_warnings = outcome.warnings.clone();
                                    md_warnings.extend(ci_warnings.iter().cloned());
                                    if let Err(e) = write_note_markdown_file(&sub_dir, &outcome.note, &comments_for_md, &outcome.big, &md_warnings) {
                                        eprintln!("[warn] 重写笔记.md 失败（不影响本篇正文）: {e}");
                                    }
                                    outcome.warnings.extend(ci_warnings);
                                }
                            }
                            Err(e) => eprintln!("[warn] 评论图片处理失败（不影响本篇正文）: {e}"),
                        }
                }
                if !row.share.trim().is_empty() {
                    let eff_source = row_source.as_deref().unwrap_or("pc_search");
                    if let Err(e) = crate::token_index::save_single_token_with_meta(&session.home.root, &outcome.note_id, &row.share, eff_source, &account_tag) {
                        eprintln!("[warn] 更新 xsec_token 索引失败: {e}");
                    }
                }
            }
            Err(e) => {
                saved_ok = false;
                let msg = format!("写单篇落盘文件失败: {e}");
                eprintln!("[warn] {msg}");
                failures.push(serde_json::json!({"note_id": outcome.note_id, "error": msg}));
                bad.push(format!("[{n}] {msg}"));
            }
        }
        for w in &outcome.warnings {
            eprintln!("[warn] {w}");
            all_warnings.push(w.clone());
        }
        let fatal = outcome.fatal_error.clone().map(|e| (crate::error::exit_code_of(&e), format_api_error_brief(&e)));
        if saved_ok {
            items_json.push(note_json_item(&outcome, &sub_dir, flags.redact));
            ok.push(outcome);
        }
        if let Some((code, msg)) = fatal {
            stop_err = Some((code, format!("  [{n}] {msg}"), saved_ok));
            break;
        }
    }
    // 写汇总 Markdown（若一篇都没拿到且非风控则也写空骨架或跳过；保持原有风控用例有汇总 md）
    let base = dir_path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let mut md: Vec<String> = vec![format!("# {base}"), String::new()];
    for (i, r) in ok.iter().enumerate() {
        let comments: Vec<Comment> = if flags.redact { r.comments.iter().map(redact_comment).collect() } else { r.comments.clone() };
        let mut seg = note_to_markdown(&r.note, &comments, i + 1, &r.big);
        if !r.warnings.is_empty() {
            seg.push_str("\n\n## 抓取警告\n");
            seg.push_str(&r.warnings.iter().map(|w| format!("- {w}")).collect::<Vec<_>>().join("\n"));
        }
        md.push(seg);
    }
    let md_path = dir_path.join(format!("笔记-{}.md", safe_name(&base)));
    let md_ok = std::fs::write(&md_path, md.join("\n")).is_ok();
    if !md_ok { eprintln!("写 Markdown 失败 {}", md_path.display()); }
    if !flags.json {
        println!("[md] {}", md_path.display());
        println!("[完成 {:.1}s] 成功 {}/{}，失败 {}", (now_ms() - t0) as f64 / 1000.0, ok.len(), total, bad.len());
        for b in &bad { println!("  {b}"); }
    }

    if let Some((code, msg, has_current)) = stop_err {
        eprintln!("{msg}");
        eprintln!("部分成果已保存到 {}", to_clean_abs_path(dir_path).display());
        if flags.json {
            emit_stdout(&serde_json::json!({
                "ok": false,
                "count": ok.len(),
                "total": total,
                "partial": !ok.is_empty() || has_current,
                "items": items_json,
                "failures": failures,
                "error": msg,
                "exit_code": code,
                "warnings": sanitize_warnings(&all_warnings),
            }).to_string());
        }
        return code;
    }

    if flags.json {
        let count = ok.len();
        let ok_all = count == total && failures.is_empty();
        let partial = count > 0 && count < total;
        let exit_code = if ok_all { 0 } else { 1 };
        emit_stdout(&serde_json::json!({
            "ok": ok_all,
            "count": count,
            "total": total,
            "partial": partial,
            "items": items_json,
            "failures": failures,
            "warnings": sanitize_warnings(&all_warnings),
        }).to_string());
        return exit_code;
    }
    if ok.len() == total && failures.is_empty() { 0 } else { 1 }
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

#[derive(Debug, Clone, Default)]
pub struct FetchNoteOptions {
    pub targets: Vec<String>,
    pub token: Option<String>,
    pub comments: bool,
    pub images: bool,
    /// 下载评论晒图并写 comment_images_manifest.json（隐含开启第 1 页评论）。
    pub comment_images: bool,
    pub out_dir: Option<std::path::PathBuf>,
    pub all_comments: bool,
    pub replies: bool,
    pub full_comments: bool,
    pub html: bool,
    pub redact: bool,
    pub json: bool,
    pub obsidian: bool,
    pub video: bool,
    pub max_roots: Option<String>,
    /// 显式 --source（Spec §12.1）：仅允许 1..=32 位 [A-Za-z0-9_]，在 build_session 前校验。
    pub source: Option<String>,
}

/// 对评论做本地脱敏：非空 user_id 转为 SHA-1 前 4 字节小写 hex（u_<8hex>），ip 置空。
/// 返回新克隆，绝不修改传入评论，也不触碰 note.user 或内部 token 缓存。
/// 非幂等，禁止对已脱敏结果二次调用；各出口必须对未脱敏 `outcome.comments` 分别克隆调用。
pub fn redact_comment(c: &Comment) -> Comment {
    use sha1::{Digest, Sha1};
    fn mask(uid: &str) -> String {
        if uid.is_empty() { return String::new(); }
        let digest = Sha1::digest(uid.as_bytes());
        let mut s = String::from("u_");
        for b in &digest[..4] { s.push_str(&format!("{b:02x}")); }
        s
    }
    let mut out = c.clone();
    out.user_id = mask(&c.user_id);
    out.ip = String::new();
    for sub in &mut out.sub {
        sub.user_id = mask(&sub.user_id);
    }
    out
}

fn write_file_atomic(path: &Path, content: &str) -> Result<(), String> {
    use std::io::Write;
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "tmp".to_string());
    let tmp = path.with_file_name(format!("{name}.{}.tmp", std::process::id()));
    let write_res = (|| -> Result<(), String> {
        let mut f = std::fs::File::create(&tmp).map_err(|e| format!("写 {} 失败: {e}", tmp.display()))?;
        f.write_all(content.as_bytes()).map_err(|e| format!("写 {} 失败: {e}", tmp.display()))?;
        f.sync_all().map_err(|e| format!("写 {} 失败: {e}", tmp.display()))?;
        drop(f);
        std::fs::rename(&tmp, path).map_err(|e| format!("替换 {} 失败: {e}", path.display()))?;
        Ok(())
    })();
    if write_res.is_err() { let _ = std::fs::remove_file(&tmp); }
    write_res
}

fn write_note_artifacts_with_tag(
    dir: &Path,
    outcome: &FetchedNoteOutcome,
    comments: &[Comment],
    fetched_at_ms: u64,
    account_tag: &str,
) -> Result<(std::path::PathBuf, std::path::PathBuf), String> {
    let FetchedNoteOutcome { note, big, warnings, note_id, .. } = outcome;
    std::fs::create_dir_all(dir).map_err(|e| format!("创建目录 {} 失败: {e}", dir.display()))?;
    let note_json = to_pretty_one_space(&serde_json::json!({
        "note": note,
        "comments": comments,
        "note_id": note_id,
        "fetched_at_ms": fetched_at_ms,
        "account_tag": if account_tag.trim().is_empty() { "default" } else { account_tag },
    }))?;
    let json_path = dir.join("note.json");
    write_file_atomic(&json_path, &note_json)?;
    let md_path = write_note_markdown_file(dir, note, comments, big, warnings)?;
    Ok((json_path, md_path))
}

/// 原子重写/首次写入 笔记.md（供首次落盘与评论图 warnings 合并后重写共用；绝不改写 note.json）。
fn write_note_markdown_file(
    dir: &Path,
    note: &Note,
    comments: &[Comment],
    big: &[(String, u64)],
    warnings: &[String],
) -> Result<std::path::PathBuf, String> {
    let mut md = note_to_markdown(note, comments, 1, big);
    if !warnings.is_empty() {
        md.push_str("\n\n## 抓取警告\n");
        md.push_str(&warnings.iter().map(|w| format!("- {w}")).collect::<Vec<_>>().join("\n"));
    }
    let md_path = dir.join("笔记.md");
    write_file_atomic(&md_path, &md)?;
    Ok(md_path)
}

/// 公开纯本地落盘函数（§11.3）：写 note.json（固定 5 键）与 笔记.md（warnings 非空时追加抓取警告段），
/// 返回 (note.json 路径, 笔记.md 路径)。调用方传入的 comments 若需脱敏应在调用前用 redact_comment 克隆处理。
pub fn write_note_artifacts(
    dir: &Path,
    note_id: &str,
    note: &Note,
    comments: &[Comment],
    big: &[(String, u64)],
    warnings: &[String],
) -> Result<(std::path::PathBuf, std::path::PathBuf), String> {
    let outcome = FetchedNoteOutcome {
        note: note.clone(),
        comments: comments.to_vec(),
        big: big.to_vec(),
        warnings: warnings.to_vec(),
        fatal_error: None,
        note_id: note_id.to_string(),
    };
    write_note_artifacts_with_tag(dir, &outcome, comments, now_ms(), "")
}

/// fetch --note 直读模式：正文拿到后先落盘再处理风控/登录失效止损；--json 时 stdout 严格单个 JSON 对象。
pub async fn cmd_fetch_note(env: Option<&str>, opts: FetchNoteOptions) -> i32 {
    if opts.obsidian || opts.video {
        eprintln!("参数错误：--obsidian/--video 该参数将在后续版本提供");
        return 2;
    }
    let max_roots: Option<usize> = match &opts.max_roots {
        Some(raw) => match parse_max_roots_value(raw) {
            Ok(n) => Some(n),
            Err(msg) => { eprintln!("{msg}"); return 2; }
        },
        None => None,
    };
    if opts.targets.is_empty() {
        eprintln!("参数错误：--note 至少指定一个笔记 URL 或 note_id");
        return 2;
    }
    if opts.token.is_some() && opts.targets.len() != 1 {
        eprintln!("参数错误：--token 仅在单个 --note 时可用");
        return 2;
    }
    // 目录/批量参数预检在 cmd_fetch_dir_with_flags 与分发层完成；此处防直接调用。
    let full_comments = opts.full_comments;
    if full_comments && !opts.all_comments && !opts.replies && opts.targets.len() > 10 {
        eprintln!("批量全量评论一次最多 10 篇");
        return 2;
    }
    let plan = comment_plan_for_flags(opts.comments || opts.comment_images, opts.all_comments, opts.replies, full_comments, max_roots, opts.comment_images);
    if opts.comment_images {
        eprintln!("[warn] --comment-images 已自动启用第 1 页评论拉取");
    }
    let home_root = resolve_home(env);
    // 当前账号 tag：build_session 前纯本地由 cookies.json 推导（0 网络）。
    let current_tag = crate::note_target::current_account_tag(&home_root);
    // resolved: (note_id, xsec_token, xsec_source)。--html 模式允许无 token。
    let default_source = if opts.html { "pc_feed" } else { "pc_search" };
    let mut resolved: Vec<(String, String, String)> = Vec::with_capacity(opts.targets.len());
    let single_target = opts.targets.len() == 1;
    let snap_res = crate::token_index::read_last_search_checked(&home_root);
    let index_map = crate::token_index::load_index(&home_root);
    for target in &opts.targets {
        let trimmed = target.trim();
        // Spec §4.2 L101：只有 ^[1-9][0-9]?$ 且 1..=50 才是短序号；51..=99、0、051 按裸 note_id。
        let tb = trimmed.as_bytes();
        let is_short_ordinal = !tb.is_empty() && tb.len() <= 2 && tb.iter().all(|b| b.is_ascii_digit()) && tb[0] != b'0'
            && trimmed.parse::<u32>().map(|n| (1..=50).contains(&n)).unwrap_or(false);
        let explicit = if single_target { opts.token.as_deref() } else { None };

        if is_short_ordinal {
            let mut source: String = opts.source.as_deref().map(str::to_string).unwrap_or_else(|| default_source.to_string());
            match crate::note_target::expand_note_target_with_ctx(trimmed, &current_tag, &snap_res, &index_map) {
                Ok(expanded) => {
                    // 优先级：显式 --token > 快照条目非空 token > 同账号缓存（select_cached_token 同源 source）。
                    let ord_idx = trimmed.parse::<usize>().unwrap_or(0).saturating_sub(1);
                    let snap_item: Option<crate::token_index::LastSearchItem> = snap_res.as_ref().ok().and_then(|s| s.as_ref()).and_then(|s| s.items.get(ord_idx)).cloned();
                    let snap_tok = snap_item.as_ref().map(|it| it.xsec_token.trim().to_string()).filter(|s| !s.is_empty());
                    let cached_pair = crate::token_index::select_cached_token(&index_map, &expanded.note_id, &current_tag);

                    let (tok, picked_source) = if let Some(ex) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
                        // 显式 --token：target 非 URL，source 默认 default_source
                        (ex.to_string(), None)
                    } else if let Some(st) = snap_tok {
                        let ss = snap_item.as_ref().map(|it| it.xsec_source.trim()).filter(|s| !s.is_empty()).unwrap_or("pc_search");
                        (st, Some(ss.to_string()))
                    } else if let Some((ct, cs)) = cached_pair {
                        (ct, Some(cs))
                    } else {
                        (String::new(), None)
                    };
                    if opts.source.is_none() && let Some(ps) = picked_source { source = ps; }
                    if tok.is_empty() && !opts.html {
                        let msg = format!("序号 {trimmed}（note_id {}）缺少 xsec_token（可添加 --html 尝试网页兜底）", expanded.note_id);
                        eprintln!("{msg}");
                        if opts.json {
                            emit_stdout(&serde_json::json!({"ok": false, "partial": false, "saved_dir": "", "error": msg, "exit_code": 1, "warnings": []}).to_string());
                        }
                        return 1;
                    }
                    resolved.push((expanded.note_id, tok, source));
                    continue;
                }
                Err(msg) => {
                    eprintln!("{msg}");
                    if opts.json {
                        emit_stdout(&serde_json::json!({"ok": false, "partial": false, "saved_dir": "", "error": msg, "exit_code": 1, "warnings": []}).to_string());
                    }
                    return 1;
                }
            }
        }

        // 非短序号：先经 expand_note_target 支持 note:<id> 前缀与 App 分享文案抽 URL（纯本地 0 网络）。
        let expanded = match crate::note_target::expand_note_target_with_ctx(trimmed, &current_tag, &snap_res, &index_map) {
            Ok(e) => e,
            Err(msg) => {
                // xhslink.com / rednote.com / 非法 ID 或非法字符：非法目标退 2（0 网络）。
                eprintln!("{msg}");
                if opts.json {
                    emit_stdout(&serde_json::json!({"ok": false, "partial": false, "saved_dir": "", "error": msg, "exit_code": 2, "warnings": []}).to_string());
                }
                return 2;
            }
        };
        let clean_url: Option<&str> = extract_http_url(trimmed);
        let is_note_prefix = trimmed.len() >= 5 && trimmed.as_bytes()[..5].eq_ignore_ascii_case(b"note:");
        // 选择交给 resolve_note_target 的目标形式：URL（含从分享文案抽出的干净 URL）优先；note: 前缀或普通裸 ID 走裸 ID。
        let target_form: String = match clean_url {
            Some(u) => u.to_string(),
            None if is_note_prefix => expanded.note_id.clone(),
            None => trimmed.to_string(),
        };
        let cache_key = expanded.note_id.clone();
        let cached_pair = crate::token_index::select_cached_token(&index_map, &cache_key, &current_tag);
        let cached_tok = cached_pair.as_ref().map(|(t, _)| t.as_str());
        let url_source = clean_url.and_then(query_xsec_source).filter(|s| !s.is_empty());

        let (note_id_out, token_out, token_origin_source): (String, String, Option<String>) = if opts.html {
            if let Some(u) = &clean_url {
                let parsed = parse_note_url(u);
                if !is_valid_bare_note_id(&parsed.note_id) {
                    eprintln!("笔记 URL 中的 note_id 非法: {u}");
                    return 2;
                }
                if !parsed.xsec_token.trim().is_empty() {
                    (parsed.note_id, parsed.xsec_token.trim().to_string(), url_source.clone())
                } else if let Some(ex) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
                    (parsed.note_id, ex.to_string(), url_source.clone())
                } else if let Some((ct, cs)) = cached_pair.clone() {
                    (parsed.note_id, ct, Some(cs))
                } else {
                    (parsed.note_id, String::new(), url_source.clone())
                }
            } else {
                let t = explicit.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
                    .or_else(|| cached_pair.as_ref().map(|(t, _)| t.clone()))
                    .unwrap_or_default();
                let cs = if explicit.map(str::trim).filter(|s| !s.is_empty()).is_none() { cached_pair.as_ref().map(|(_, s)| s.clone()) } else { None };
                (expanded.note_id.clone(), t, cs)
            }
        } else {
            match resolve_note_target(&target_form, explicit, cached_tok) {
                Ok((nid, tok)) => {
                    // 判定 token 来源以决定同源 xsec_source：① URL xsec_token；② 显式 --token；③ 缓存条目 source。
                    let url_tok = clean_url.map(|u| parse_note_url(u).xsec_token).filter(|t| !t.trim().is_empty());
                    if url_tok.as_deref().is_some_and(|ut| ut.trim() == tok) {
                        (nid, tok, Some(url_source.clone().unwrap_or_else(|| "pc_search".to_string())))
                    } else if explicit.map(str::trim).filter(|s| !s.is_empty()).is_some_and(|ex| ex == tok) {
                        let src = if clean_url.is_some() { url_source.clone().unwrap_or_else(|| "pc_search".to_string()) } else { "pc_search".to_string() };
                        (nid, tok, Some(src))
                    } else {
                        // 来自缓存：必须用缓存条目的 source
                        let cs = cached_pair.as_ref().map(|(_, s)| s.clone()).unwrap_or_else(|| "pc_search".to_string());
                        (nid, tok, Some(cs))
                    }
                }
                Err(msg) => {
                    if msg.starts_with("非法") || msg.starts_with("笔记 URL 中的 note_id 非法") {
                        eprintln!("{msg}");
                        return 2;
                    }
                    eprintln!("{msg}（可添加 --html 尝试网页兜底）");
                    if opts.json {
                        emit_stdout(&serde_json::json!({"ok": false, "partial": false, "saved_dir": "", "error": msg, "exit_code": 1, "warnings": []}).to_string());
                    }
                    return 1;
                }
            }
        };
        let xsec_source = opts.source.clone().or(token_origin_source).unwrap_or_else(|| default_source.to_string());
        resolved.push((note_id_out, token_out, xsec_source));
    }

    let mut session = match build_session(env) {
        Ok(s) => s,
        Err(e) => { eprintln!("{e}"); return 1; }
    };
    if let Err(e) = crate::session::bootstrap_typed(&mut session).await {
        let code = crate::error::exit_code_of(&e);
        let brief = format_api_error_brief(&e);
        if opts.json {
            emit_stdout(&serde_json::json!({"ok": false, "partial": false, "saved_dir": "", "error": brief, "exit_code": code, "warnings": []}).to_string());
        }
        eprintln!("{brief}");
        return code;
    }
    let account_tag = crate::token_index::current_account_tag(&session);
    let note_img_client = if opts.images {
        match build_image_client() {
            Ok(c) => Some(c),
            Err(e) => { eprintln!("{e}"); return 1; }
        }
    } else { None };
    let comment_img_client = if opts.comment_images {
        match build_image_client() {
            Ok(c) => Some(c),
            Err(e) => { eprintln!("{e}"); return 1; }
        }
    } else { None };

    let multi = resolved.len() > 1;
    let total = resolved.len();
    let multi_base: Option<String> = if multi && opts.out_dir.is_none() {
        Some(format!("note-multi-{}", now_stamp(Local::now())))
    } else { None };
    let mut ok_count = 0usize;
    let mut items_json: Vec<serde_json::Value> = Vec::new();
    let mut failures: Vec<serde_json::Value> = Vec::new();
    let mut fail_count = 0usize;
    let mut all_warnings: Vec<String> = Vec::new();
    let mut abort_exit: Option<(i32, String)> = None;

    for (i, (note_id, token, xsec_source)) in resolved.iter().enumerate() {
        if i > 0 {
            let gap_env = std::env::var("XHS_FETCH_NOTE_GAP_MS").ok();
            let delay_env = std::env::var("XHS_COMMENT_DELAY_MS").ok();
            let gap = note_gap_override_ms(gap_env.as_deref(), delay_env.as_deref()).unwrap_or(2000);
            if gap > 0 { tokio::time::sleep(Duration::from_millis(gap)).await; }
        }
        let url_query = crate::api::urlencode(&[("xsec_token", token.as_str()), ("xsec_source", xsec_source.as_str())]);
        let url = format!("https://www.xiaohongshu.com/explore/{note_id}?{url_query}");
        let dir = match &opts.out_dir {
            Some(base) => if multi { base.join(note_id) } else { base.clone() },
            None => match &multi_base {
                Some(base_name) => session.home.root.join(base_name).join(note_id),
                None => session.home.root.join(format!("note-{note_id}-{}", now_stamp(Local::now()))),
            },
        };
        let img_dir = dir.join("images");
        let ua = session.user_agent.clone();
        let fetched = fetch_one_note_with_plan(FetchNotePlan {
            session: &mut session,
            img_client: note_img_client.as_ref(),
            url: &url,
            note_id,
            img_dir: &img_dir,
            plan: plan.clone(),
            html: opts.html,
            html_source: Some(xsec_source.as_str()),
            user_agent: &ua,
        }).await;
        let (mut outcome, image_report) = match fetched {
            Ok(v) => v,
            Err(e) => {
                let code = crate::error::exit_code_of(&e);
                let brief = format_api_error_brief(&e);
                if crate::error::is_risk_or_login_code(code) {
                    eprintln!("  [{note_id}] {brief}");
                    if opts.json {
                        if multi {
                            emit_stdout(&serde_json::json!({
                                "ok": false, "count": ok_count, "total": total, "partial": ok_count > 0,
                                "items": items_json, "failures": failures, "error": brief, "exit_code": code, "warnings": sanitize_warnings(&all_warnings),
                            }).to_string());
                        } else {
                            emit_stdout(&serde_json::json!({
                                "ok": false, "partial": false, "saved_dir": "", "note_id": note_id,
                                "error": brief, "exit_code": code, "warnings": sanitize_warnings(&all_warnings),
                            }).to_string());
                        }
                    }
                    return code;
                }
                fail_count += 1;
                eprintln!("  [{note_id}] {brief}");
                failures.push(serde_json::json!({"note_id": note_id, "error": brief}));
                continue;
            }
        };

        let fetched_at_ms = now_ms();
        let write_result = write_note_item_files(&dir, &outcome, opts.redact, &account_tag, fetched_at_ms);
        match write_result {
            Ok((json_path, md_path)) => {
                if let Some(report) = &image_report {
                    match write_images_manifest(&dir, "images_manifest.json", note_id, report) {
                        Ok(p) => { if opts.json { eprintln!("[images] {}", p.display()); } else { println!("[images] {}", p.display()); } }
                        Err(e) => eprintln!("[warn] {e}（不影响本篇正文）"),
                    }
                }
                if opts.comment_images && let Some(cic) = &comment_img_client {
                        match download_comment_images(cic, &ua, &dir, note_id, &outcome.comments).await {
                            Ok(rep) => {
                                let ci_warnings = comment_image_warnings(&rep);
                                if !ci_warnings.is_empty() {
                                    let comments_for_md: Vec<Comment> = if opts.redact { outcome.comments.iter().map(redact_comment).collect() } else { outcome.comments.clone() };
                                    let mut md_warnings = outcome.warnings.clone();
                                    md_warnings.extend(ci_warnings.iter().cloned());
                                    if let Err(e) = write_note_markdown_file(&dir, &outcome.note, &comments_for_md, &outcome.big, &md_warnings) {
                                        eprintln!("[warn] 重写笔记.md 失败（不影响本篇正文）: {e}");
                                    }
                                    outcome.warnings.extend(ci_warnings);
                                }
                            }
                            Err(e) => eprintln!("[warn] 评论图片处理失败（不影响本篇正文）: {e}"),
                        }
                }
                if !token.trim().is_empty() && let Err(e) = crate::token_index::save_single_token_with_meta(&session.home.root, note_id, token, xsec_source, &account_tag) {
                    eprintln!("[warn] 更新 xsec_token 索引失败: {e}");
                }
                for w in &outcome.warnings {
                    eprintln!("[warn] {w}");
                    all_warnings.push(w.clone());
                }
                if opts.json {
                    let mut item = note_json_item(&outcome, &dir, opts.redact);
                    item["note_json"] = serde_json::Value::String(to_clean_abs_path(&json_path).to_string_lossy().to_string());
                    item["md"] = serde_json::Value::String(to_clean_abs_path(&md_path).to_string_lossy().to_string());
                    item["saved_dir"] = serde_json::Value::String(to_clean_abs_path(&dir).to_string_lossy().to_string());
                    items_json.push(item);
                }
                let title = if outcome.note.title.is_empty() { "(无标题)" } else { &outcome.note.title };
                let line1 = format!("  [{}/{}] {} | 赞 {} | 评论 {} 条（落盘 {} 条） | 大图 {} 张", ok_count + 1, total, title.chars().take(28).collect::<String>(), outcome.note.liked, outcome.note.comments, outcome.comments.len(), outcome.big.len());
                if opts.json { eprintln!("{line1}"); } else { println!("{line1}"); }
                let dline = format!("[dir] {}", to_clean_abs_path(&dir).display());
                let mline = format!("[md] {}", md_path.display());
                if opts.json { eprintln!("{dline}"); eprintln!("{mline}"); } else { println!("{dline}"); println!("{mline}"); }
                ok_count += 1;
            }
            Err(e) => {
                fail_count += 1;
                eprintln!("  [{note_id}] 落盘失败: {e}");
                failures.push(serde_json::json!({"note_id": note_id, "error": format!("落盘失败: {e}")}));
            }
        }
        if let Some(fatal) = outcome.fatal_error {
            let code = crate::error::exit_code_of(&fatal);
            let brief = format_api_error_brief(&fatal);
            eprintln!("  [{note_id}] {brief}");
            eprintln!("部分成果已保存到 {}，立即停止后续请求", to_clean_abs_path(&dir).display());
            abort_exit = Some((code, brief));
            break;
        }
    }

    if let Some((code, brief)) = abort_exit {
        if opts.json {
            if multi {
                emit_stdout(&serde_json::json!({
                    "ok": false, "count": ok_count, "total": total, "partial": ok_count > 0,
                    "items": items_json, "failures": failures, "error": brief, "exit_code": code, "warnings": sanitize_warnings(&all_warnings),
                }).to_string());
            } else if let Some(last_item) = items_json.last() {
                emit_stdout(&serde_json::json!({
                    "ok": false, "partial": true,
                    "saved_dir": last_item["saved_dir"].clone(), "note_id": last_item["note_id"].clone(),
                    "error": brief, "exit_code": code, "warnings": sanitize_warnings(&all_warnings),
                }).to_string());
            } else {
                emit_stdout(&serde_json::json!({
                    "ok": false, "partial": false, "saved_dir": "", "error": brief, "exit_code": code, "warnings": sanitize_warnings(&all_warnings),
                }).to_string());
            }
        }
        return code;
    }

    let summary = format!("[fetch --note 完成] 成功 {ok_count}/{total}，失败 {fail_count}");
    if opts.json { eprintln!("{summary}"); } else { println!("{summary}"); }
    if opts.json {
        if !multi {
            if let Some(item) = items_json.into_iter().next() {
                emit_stdout(&item.to_string());
            } else {
                emit_stdout(&serde_json::json!({"ok": false, "partial": false, "saved_dir": "", "error": failures.first().and_then(|f| f.get("error")).cloned().unwrap_or(serde_json::Value::String("失败".to_string())), "exit_code": 1, "warnings": sanitize_warnings(&all_warnings)}).to_string());
            }
            return if ok_count == 1 { 0 } else { 1 };
        }
        let all_ok = ok_count == total && fail_count == 0;
        let partial = ok_count > 0 && ok_count < total;
        emit_stdout(&serde_json::json!({
            "ok": all_ok, "count": ok_count, "total": total, "partial": partial,
            "items": items_json, "failures": failures, "warnings": sanitize_warnings(&all_warnings),
        }).to_string());
        return if all_ok { 0 } else { 1 };
    }
    if ok_count == total && fail_count == 0 { 0 } else { 1 }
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
    write_file_atomic(&path, &text)?;
    Ok(path)
}

pub const MAX_COMMENT_IMAGES_PER_NOTE: usize = 30;

/// 测试/离线 mock 用：当设置非空 `XHS_IMAGE_BASE_URL_OVERRIDE` 时，把图片请求的 scheme+host+port
/// 重写为该基址（保留原 path 与 query）；未设置时原样返回。仅影响实际下载请求，清单仍写原始脱敏 URL。
fn image_url_for_override(url: &str) -> String {
    match std::env::var("XHS_IMAGE_BASE_URL_OVERRIDE") {
        Ok(base) if !base.trim().is_empty() => {
            let base = base.trim().trim_end_matches('/');
            let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
            let cut = rest.find(['/', '?']).unwrap_or(rest.len());
            let path = &rest[cut..];
            if path.starts_with('/') {
                format!("{base}{path}")
            } else if path.is_empty() {
                base.to_string()
            } else {
                format!("{base}/{path}")
            }
        }
        _ => url.to_string(),
    }
}

/// 评论图片下载汇总统计（供调用方 stderr 汇总提示）。
#[derive(Debug, Clone, Default)]
pub struct CommentImagesReport {
    pub downloaded: usize,
    pub failed: usize,
    pub total_entries: usize,
    /// 收集到的图片 URL 总数（含超过 30 张上限未下载、仅保留链接的部分）。
    pub total_collected: usize,
    /// 超出单次 30 张上限、未下载仅保留链接的图片数（不计入 failed）。
    pub skipped_by_limit: usize,
}

/// 按 §3.3 生成评论图片两条可选 warning 文案。
fn comment_image_warnings(rep: &CommentImagesReport) -> Vec<String> {
    let mut out = Vec::new();
    if rep.skipped_by_limit > 0 {
        out.push(format!("评论图片已达单次上限 {} 张，其余 {} 张仅保留链接", MAX_COMMENT_IMAGES_PER_NOTE, rep.skipped_by_limit));
    }
    if rep.failed > 0 {
        out.push(format!("有 {} 张评论图片未保存", rep.failed));
    }
    out
}

/// §57.3 评论晒图下载与清单（顺序下载，并发 1 ≤ 上限 2）：
/// - 收集一级评论及其 sub 楼中楼的 images（展平后 comment_index 从 1 连续编号，image_index 在该评论内从 1 编号）；
/// - 最多下载前 30 张；超出 30 张的链接仍写入清单（saved:false、path:null）由 total_collected 告知调用方打一次提示；
/// - 文件名 <note_id>-c<comment_index:02>-<image_index:02>.<魔数扩展名>，体积须 >= IMAGE_MIN_BYTES（1KB）且魔数合法；
/// - 写 JSON 数组 comment_images_manifest.json：comment_index / comment_id / image_index / path（成功绝对路径，失败 null）/ url（脱敏）/ saved；
/// - 单张失败只记 saved:false 并累计 failed，返回统计由调用方 stderr 汇总 warning，绝不向上抛错改变退出码。
pub async fn download_comment_images(
    client: &wreq::Client,
    user_agent: &str,
    dir: &Path,
    note_id: &str,
    comments: &[Comment],
) -> Result<CommentImagesReport, String> {
    // 展平评论（一级评论与其 sub 依次排列），comment_index 从 1 连续编号。
    let mut flat: Vec<(usize, String, usize, String)> = Vec::new();
    let mut comment_index = 0usize;
    for c in comments {
        comment_index += 1;
        for (ii, u) in c.images.iter().enumerate() {
            if u.trim().is_empty() { continue; }
            flat.push((comment_index, c.id.clone(), ii + 1, u.trim().to_string()));
        }
        for s in &c.sub {
            comment_index += 1;
            for (ii, u) in s.images.iter().enumerate() {
                if u.trim().is_empty() { continue; }
                flat.push((comment_index, s.id.clone(), ii + 1, u.trim().to_string()));
            }
        }
    }

    let mut out = CommentImagesReport { total_collected: flat.len(), ..Default::default() };
    let mut entries: Vec<serde_json::Value> = Vec::with_capacity(flat.len());
    if !flat.is_empty() {
        let cdir = dir.join("comment_images");
        std::fs::create_dir_all(&cdir).map_err(|e| format!("创建 comment_images 目录失败: {e}"))?;
        let safe_id = safe_note_id_for_file(note_id);
        for (idx, (cidx, cid, iidx, url)) in flat.iter().enumerate() {
            if idx >= MAX_COMMENT_IMAGES_PER_NOTE {
                out.skipped_by_limit += 1;
                entries.push(serde_json::json!({
                    "comment_index": cidx,
                    "comment_id": cid,
                    "image_index": iidx,
                    "path": serde_json::Value::Null,
                    "url": crate::http::redact_url(url),
                    "saved": false,
                }));
                continue;
            }
            let mut saved_path: Option<String> = None;
            // 顺序下载（并发 1 ≤ 上限 2）；复用正文图片的 fetch_image（同一 client + Referer + UA）。
            let fetch_url = image_url_for_override(url);
            match fetch_image(client, &fetch_url, user_agent).await {
                Ok(bytes) if bytes.len() >= IMAGE_MIN_BYTES => {
                    if let Some(ext) = image_format(&bytes) {
                        let dest = cdir.join(format!("{safe_id}-c{cidx:02}-{iidx:02}.{ext}"));
                        if crate::token_index::write_bytes_atomic(&dest, &bytes).is_ok() {
                            saved_path = Some(to_clean_abs_path(&dest).to_string_lossy().to_string());
                        }
                    }
                }
                _ => {}
            }
            if saved_path.is_some() {
                out.downloaded += 1;
            } else {
                out.failed += 1;
            }
            entries.push(serde_json::json!({
                "comment_index": cidx,
                "comment_id": cid,
                "image_index": iidx,
                "path": saved_path,
                "url": crate::http::redact_url(url),
                "saved": saved_path.is_some(),
            }));
        }
    }
    out.total_entries = entries.len();
    if !entries.is_empty() {
        let text = to_pretty_one_space(&serde_json::Value::Array(entries))?;
        crate::token_index::write_bytes_atomic(&dir.join("comment_images_manifest.json"), text.as_bytes())?;
    }
    Ok(out)
}

/// stdout JSON `warnings` 动态文本统一净化入口（Spec §1.2 L47）：
/// 脱敏（XML 凭证标签 / 敏感键 / xsec_token 等）→ 单行清洗 → 截断到 200 字符（按字符边界）。
/// 固定字面量文案过此函数后逐字不变，仅动态拼接的底层错误/响应文本会被收敛。
pub fn sanitize_warning_text(s: &str) -> String {
    crate::error::sanitize_error_text(s).chars().take(200).collect()
}

/// 对一组 warnings 逐条应用 `sanitize_warning_text`。
pub fn sanitize_warnings(warnings: &[String]) -> Vec<String> {
    warnings.iter().map(|w| sanitize_warning_text(w)).collect()
}

pub fn format_api_error_brief(e: &crate::error::ApiError) -> String {
    // Standards-I4：清洗 e.message（去 ANSI/Bidi/控制符/换行），去掉 verify_uuid 长 token 拼接，仅保留 verify_type。
    let mut s = crate::error::sanitize_error_text(&e.message);
    if let Some(vt) = &e.verify_type {
        let clean_vt = crate::sanitize::sanitize_single_line(vt);
        s.push_str(&format!(" verify_type={}", clean_vt.trim()));
    }
    // Spec §1.2 L47：统一截断到 200 字符（按字符边界），防止超长错误文本污染 stdout JSON。
    s.chars().take(200).collect()
}

/// 提取含分享文案在内的 http(s) URL 子串（从 http/https 起至第一个空白字符）。
fn extract_http_url(raw: &str) -> Option<&str> {
    let lower = raw.to_ascii_lowercase();
    let start = match (lower.find("https://"), lower.find("http://")) {
        (Some(a), Some(b)) => a.min(b),
        (Some(a), None) => a,
        (None, Some(b)) => b,
        (None, None) => return None,
    };
    Some(raw[start..].split_whitespace().next().unwrap_or(""))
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
