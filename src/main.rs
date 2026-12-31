use xhs_cli::cli::{
    FetchNoteOptions, SearchCommandOpts, cmd_check, cmd_fetch_note, cmd_fetch_with_opts,
    cmd_search_with_opts, selftest,
};
use xhs_cli::cli_args::{ParsedArgs, parse_args};
use xhs_cli::interact_api::{comment_payload, comment_like_payload, delete_comment_payload, exec_write_post, note_fav_payload, note_like_payload};
use xhs_cli::error::{exit_code_of};
use xhs_cli::login::{clear_pending_state, login_send, login_verify};

#[tokio::main]
async fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let env = std::env::var("XHS_HOME").ok();
    let rest: &[String] = argv.get(1..).unwrap_or(&[]);
    let code = match argv.first().map(String::as_str) {
        Some("--selftest") => selftest(),
        Some("search") => cmd_search_args(env.as_deref(), rest).await,
        Some("suggests") => cmd_suggests_args(env.as_deref(), rest).await,
        Some("topics") => cmd_topics_args(env.as_deref(), rest).await,
        Some("fetch") => cmd_fetch_unified(env.as_deref(), rest).await,
        Some("doctor") => cmd_doctor_args(env.as_deref(), rest).await,
        Some("mcp") => cmd_mcp_args(env.as_deref(), rest).await,
        Some("check") => {
            match parse_args(rest, &xhs_cli::cli_args::CHECK_SPEC) {
                Ok(_) => cmd_check(env.as_deref()),
                Err(e) => { eprintln!("{e}"); 2 }
            }
        }
        Some("login") => cmd_login(env.as_deref(), rest).await,
        Some("post") => cmd_creator_post(env.as_deref(), rest).await,
        Some("edit") => cmd_edit_args(env.as_deref(), rest).await,
        Some("edit-status") => cmd_edit_status_args(env.as_deref(), rest).await,
        Some("upload") => cmd_upload(env.as_deref(), rest).await,
        Some("risk-verify") => cmd_risk_verify(env.as_deref(), rest).await,
        Some(cmd @ ("comment" | "delete-comment" | "like" | "fav" | "like-comment")) => {
            cmd_write_interact(env.as_deref(), cmd, rest).await
        }
        _ => {
            println!("用法:");
            println!("  xhs-cli.exe search \"<关键词>\" [条数]");
            println!("  xhs-cli.exe suggests \"<关键词>\" [--json]");
            println!("  xhs-cli.exe topics \"<关键词>\" [--json]");
            println!("  xhs-cli.exe fetch <目录> --picks 1,3,5");
            println!("  xhs-cli.exe fetch --note <URL或note_id> [--note ...] [--token T] [--comments] [--images] [--out 目录]");
            println!("  xhs-cli.exe login send <手机号>");
            println!("  xhs-cli.exe login verify <手机号> <验证码>");
            println!("  xhs-cli.exe login import-cookie [--cookie CK]");
            println!("  xhs-cli.exe comment <note_id> --text 内容 [--reply ID] [--yes] [--json]");
            println!("  xhs-cli.exe delete-comment <note_id> <comment_id> [--yes] [--json]");
            println!("  xhs-cli.exe like <note_id> [--undo] [--yes] [--json]");
            println!("  xhs-cli.exe fav <note_id> [--undo] [--yes] [--json]");
            println!("  xhs-cli.exe like-comment <note_id> <comment_id> [--undo] [--yes] [--json]");
            println!("  xhs-cli.exe check | --selftest");
            println!("  xhs-cli.exe doctor [--check-network] [--json]");
            println!("  xhs-cli.exe edit <note_id/URL> [--title T] [--text C] [--topic 话题]... [--img 路径]... [--private|--public] [--yes] [--json]");
            println!("  xhs-cli.exe edit-status <note_id/URL> [--json]");
            println!("  xhs-cli.exe mcp [--max-requests 100]");
            0
        }
    };
    std::process::exit(code);
}

async fn cmd_search_args(env: Option<&str>, rest: &[String]) -> i32 {
    let json_flag = rest.iter().any(|a| a == "--json" || a == "--compact");
    let Some(p) = parse_or_report(rest, &xhs_cli::cli_args::SEARCH_SPEC, json_flag) else { return 2; };
    if let Err(e) = xhs_cli::semantic_args::validate_semantic_args("search", &p) {
        if json_flag {
            emit_json(&serde_json::json!({"ok": false, "msg": e}));
        } else {
            eprintln!("{e}");
        }
        return 2;
    }
    let filters = match xhs_cli::search_extra::parse_search_filters(&p) {
        Ok(f) => f,
        Err(e) => {
            if json_flag {
                emit_json(&serde_json::json!({"ok": false, "msg": e}));
            } else {
                eprintln!("{e}");
            }
            return 2;
        }
    };

    let mut raw_keywords: Vec<String> = Vec::new();
    if let Some(first) = p.positionals.first().filter(|s| !s.trim().is_empty()) {
        raw_keywords.push(first.clone());
    }
    for kw in p.values_of("keyword") {
        if !kw.trim().is_empty() {
            raw_keywords.push(kw.clone());
        }
    }
    if raw_keywords.is_empty() {
        let msg = "用法: xhs-cli search \"<关键词>\" [条数]（或 --keyword 词1 --keyword 词2）";
        if json_flag {
            emit_json(&serde_json::json!({"ok": false, "msg": msg}));
        } else {
            eprintln!("{msg}");
        }
        return 2;
    }

    let count = match p.positionals.get(1) {
        Some(raw) => match raw.parse::<usize>() {
            Ok(n) if n <= 200 => n,
            Ok(n) => {
                let msg = format!("条数必须是非负整数且不超过 200（条数必须在 0..=200 之间），收到: {n}");
                if json_flag {
                    emit_json(&serde_json::json!({"ok": false, "msg": msg}));
                }
                eprintln!("{msg}");
                eprintln!("多余位置参数 \"{raw}\"：条数应在 0..=200 之间；多词关键词请加英文双引号（如 xhs-cli search \"咖啡 手冲\"），如需搜多个独立关键词请用 --keyword 词1 --keyword 词2");
                return 2;
            }
            Err(_) => {
                if json_flag {
                    emit_json(&serde_json::json!({"ok": false, "msg": format!("条数必须是非负整数，收到: {raw}")}));
                }
                eprintln!("条数必须是非负整数，收到: {raw}");
                eprintln!("多余位置参数 \"{raw}\"：多词关键词请加英文双引号（如 xhs-cli search \"咖啡 手冲\"），如需搜多个独立关键词请用 --keyword 词1 --keyword 词2");
                return 2;
            }
        },
        None => 20,
    };

    // 本地筛选参数（--min-likes / --exclude）：全部 0 网络预检。
    let mut min_likes: Option<i64> = None;
    if let Some(raw) = p.value("min-likes") {
        if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
            let msg = format!("--min-likes 必须是非负整数，收到: {raw}");
            if json_flag {
                emit_json(&serde_json::json!({"ok": false, "msg": msg}));
            } else {
                eprintln!("{msg}");
            }
            return 2;
        }
        let Ok(n) = raw.parse::<i64>() else {
            let msg = format!("--min-likes 必须是非负整数，收到: {raw}");
            if json_flag {
                emit_json(&serde_json::json!({"ok": false, "msg": msg}));
            } else {
                eprintln!("{msg}");
            }
            return 2;
        };
        min_likes = Some(n);
    }
    let mut exclude: Vec<String> = Vec::new();
    for item in p.values_of("exclude") {
        for part in item.split(',') {
            let t = part.trim();
            if !t.is_empty() && !exclude.iter().any(|e| e == t) {
                exclude.push(t.to_string());
            }
        }
    }

    cmd_search_with_opts(
        env,
        SearchCommandOpts {
            keywords: raw_keywords,
            count,
            filters,
            local: xhs_cli::search_extra::LocalFilterOpts { min_likes, exclude },
            format: p.value("format").map(str::to_string),
            json: p.flag("json"),
            compact: p.flag("compact"),
            out: p.value("out").map(str::to_string),
        },
    )
    .await
}

async fn cmd_fetch_unified(env: Option<&str>, rest: &[String]) -> i32 {
    let Some(p) = parse_or_report(rest, &xhs_cli::cli_args::FETCH_SPEC, false) else { return 2; };
    let _ = cmd_fetch_with_opts; // 保留 Task 10 薄包装引用（目录模式改走带 flags 兄弟函数）。
    // Spec §21 参数语义层：拒绝 obsidian/summary/live-photos/video/fields 等本批未接线 flag，
    // 避免 FETCH_SPEC 扩写后这些 flag 能通过 parse_args 却被静默忽略（Ruling-6）。
    if let Err(e) = xhs_cli::semantic_args::validate_semantic_args("fetch", &p) {
        eprintln!("{e}");
        return 2;
    }
    // --source 仅允许 1..=32 位 [A-Za-z0-9_]（Spec §12.1，0 网络预检，在 build_session 前拒绝）。
    let source_parsed = match p.value("source") {
        Some(raw) => match xhs_cli::cli::parse_source_value(raw) {
            Ok(s) => Some(s),
            Err(e) => { eprintln!("{e}"); return 2; }
        },
        None => None,
    };
    // --max-roots 严格纯 ASCII 数字且 1..=20（0 网络预检，在 build_session 前拒绝）。
    let max_roots_parsed = match p.value("max-roots") {
        Some(raw) => match xhs_cli::cli::parse_max_roots_value(raw) {
            Ok(n) => Some(n),
            Err(e) => { eprintln!("{e}"); return 2; }
        },
        None => None,
    };
    let dir_arg = p.value("dir").map(str::trim).filter(|s| !s.is_empty());
    if !p.values_of("note").is_empty() {
        if dir_arg.is_some() {
            eprintln!("--dir 仅用于 --picks 目录挑选模式，指定 --note 输出位置请用 --out");
            return 2;
        }
        if !p.positionals.is_empty() || p.value("picks").is_some() {
            eprintln!("参数冲突：--note 模式不能与 <目录> 或 --picks 混用");
            return 2;
        }
        if p.value("token").is_some() && p.values_of("note").len() != 1 {
            eprintln!("--token 仅在单个 --note 时可用");
            return 2;
        }
        if p.flag("full-comments") && p.values_of("note").len() > 10 {
            eprintln!("批量全量评论一次最多 10 篇，请减少选号数量或分批执行");
            return 2;
        }
        return cmd_fetch_note(
            env,
            FetchNoteOptions {
                targets: p.values_of("note").to_vec(),
                token: p.value("token").map(str::to_string),
                comments: p.flag("comments") || p.flag("comment-images"),
                images: p.flag("images"),
                comment_images: p.flag("comment-images"),
                out_dir: p.value("out").map(std::path::PathBuf::from),
                all_comments: p.flag("all-comments"),
                replies: p.flag("replies"),
                full_comments: p.flag("full-comments"),
                html: p.flag("html"),
                redact: p.flag("redact"),
                json: p.flag("json"),
                obsidian: p.flag("obsidian"),
                video: p.flag("video"),
                max_roots: p.value("max-roots").map(str::to_string),
                source: source_parsed.clone(),
            },
        ).await;
    }
    // Spec §55.2 --dir 四分支（全部 0 网络预检）
    if !p.positionals.is_empty() && dir_arg.is_some() {
        eprintln!("位置参数目录与 --dir 参数不能同时传入，请只保留一种写法");
        return 2;
    }
    let target_dir_owned: String;
    if p.positionals.is_empty() {
        let Some(d) = dir_arg else {
            eprintln!("用法: xhs-cli fetch <目录> --picks 1,3,5 （或 xhs-cli fetch --dir <目录> --picks 1,3,5）");
            return 2;
        };
        target_dir_owned = d.to_string();
    } else if p.positionals.len() == 1 {
        target_dir_owned = p.positionals[0].clone();
    } else {
        eprintln!("用法: xhs-cli fetch <目录> --picks 1,3,5 （或 xhs-cli fetch --dir <目录> --picks 1,3,5）");
        return 2;
    }
    // --dir 指向不存在/是文件/缺 feeds.json 时在 build_session 前退 1（0 网络）
    let target_dir_path = std::path::Path::new(&target_dir_owned);
    if !target_dir_path.is_dir() {
        eprintln!("读 feeds.json 失败 {}: 目录不存在或不是目录 ({})", target_dir_path.join("feeds.json").display(), target_dir_path.display());
        return 1;
    }
    if !target_dir_path.join("feeds.json").is_file() {
        eprintln!("目录缺少 feeds.json: {}", target_dir_path.join("feeds.json").display());
        return 1;
    }
    if p.value("token").is_some() {
        eprintln!("--token 仅在单个 --note 时可用，目录模式请使用链接内 token 或本地索引");
        return 2;
    }
    if p.flag("comment-images") {
        eprintln!("[warn] --comment-images 已自动启用第 1 页评论拉取");
    }
    // Spec §23.3 L2473：目录模式必须带 --images 才下图；默认评论模式 FirstPageTolerant，
    // 只有显式 --full-comments 才走 AllStrict（选中 >10 在 build_session 前退 2）。
    let dir_flags = xhs_cli::cli::FetchDirFlags {
        comments: p.flag("comments") || p.flag("comment-images"),
        comment_images: p.flag("comment-images"),
        all_comments: p.flag("all-comments"),
        replies: p.flag("replies"),
        full_comments: p.flag("full-comments"),
        max_roots: max_roots_parsed,
        redact: p.flag("redact"),
        json: p.flag("json"),
        html: p.flag("html"),
    };
    xhs_cli::cli::cmd_fetch_dir_with_flags(env, &target_dir_owned, p.value("picks").unwrap_or(""), p.flag("images"), &dir_flags).await
}

async fn cmd_doctor_args(env: Option<&str>, rest: &[String]) -> i32 {
    let Some(p) = parse_or_report(rest, &xhs_cli::cli_args::DOCTOR_SPEC, false) else { return 2; };
    xhs_cli::doctor::cmd_doctor(
        env,
        xhs_cli::doctor::DoctorOptions {
            check_network: p.flag("check-network"),
            json: p.flag("json"),
        },
    ).await
}

async fn cmd_mcp_args(env: Option<&str>, rest: &[String]) -> i32 {
    let Some(p) = parse_or_report(rest, &xhs_cli::cli_args::MCP_SPEC, false) else { return 2; };
    let mut max = xhs_cli::mcp::DEFAULT_MAX_REQUESTS;
    if let Some(raw) = p.value("max-requests") {
        let parsed = match raw.parse::<usize>() {
            Ok(n) => n,
            Err(_) => { eprintln!("参数 --max-requests 必须是非负整数，收到: {raw}"); return 2; }
        };
        if parsed > xhs_cli::mcp::HARD_MAX_REQUESTS {
            eprintln!("warn: --max-requests {parsed} 超过硬上限 500，已按 500 封顶");
            max = xhs_cli::mcp::HARD_MAX_REQUESTS;
        } else {
            max = parsed;
        }
    }
    xhs_cli::mcp::cmd_mcp(env, max).await
}

/// 写命令第 1 位置参数序号/URL 展开：严格委托 expand_note_target（仅 1..=50 短序号展开，51..=99 等按裸 note_id，
/// 其余（裸 note_id / note: 前缀 / URL）委托 `expand_note_target`；失败打 stderr、按需输出 JSON 并返回退 2（0 网络）。
fn expand_write_target_or_err(raw: &str, env: Option<&str>, json_out: bool) -> Result<String, i32> {
    let home = xhs_cli::config::resolve_home(env);
    // Spec §4.2 L101：1..=50 由 expand_note_target 按短序号处理，51..=99 及 0/051 等按普通裸 note_id。
    let result = xhs_cli::note_target::expand_note_target(raw, &home).map(|e| e.note_id);
    match result {
        Ok(id) => Ok(id),
        Err(msg) => {
            eprintln!("{msg}");
            if json_out {
                emit_json(&serde_json::json!({"ok": false, "code": 2, "msg": msg, "error": msg}));
            }
            Err(2)
        }
    }
}

fn cmd_edit_parse_error(msg: &str) -> i32 {
    emit_json(&serde_json::json!({"ok": false, "action": "edit", "code": 2, "msg": msg}));
    2
}

async fn cmd_edit_args(env: Option<&str>, rest: &[String]) -> i32 {
    use xhs_cli::edit_api::EditOptions;
    let p = match parse_args(rest, &xhs_cli::cli_args::EDIT_SPEC) {
        Ok(p) => p,
        Err(e) => return cmd_edit_parse_error(&e),
    };
    if p.flag("private") && p.flag("public") {
        return cmd_edit_parse_error("--private 与 --public 不能同时使用");
    }
    let Some(note) = p.positionals.first().filter(|s| !s.is_empty()) else {
        return cmd_edit_parse_error("缺少位置参数 <note_id/URL>：xhs-cli edit <note_id/URL> [修改项] [--yes]");
    };
    let note = match expand_write_target_or_err(note, env, true) {
        Ok(id) => id,
        Err(code) => return code,
    };
    let note = note.as_str();
    let opts = EditOptions {
        title: p.value("title").map(str::to_string),
        text: p.value("text").map(str::to_string),
        topics: p.values_of("topic").to_vec(),
        images: p.values_of("img").iter().map(std::path::PathBuf::from).collect(),
        privacy: if p.flag("private") { Some(1) } else if p.flag("public") { Some(0) } else { None },
    };
    xhs_cli::edit_api::cmd_edit(env, note, opts, p.flag("yes"), p.flag("json")).await
}

async fn cmd_edit_status_args(env: Option<&str>, rest: &[String]) -> i32 {
    let p = match parse_args(rest, &xhs_cli::cli_args::EDIT_STATUS_SPEC) {
        Ok(p) => p,
        Err(e) => {
            emit_json(&serde_json::json!({"ok": false, "action": "edit-status", "code": 2, "msg": e}));
            return 2;
        }
    };
    let Some(note) = p.positionals.first().filter(|s| !s.is_empty()) else {
        emit_json(&serde_json::json!({"ok": false, "action": "edit-status", "code": 2, "msg": "缺少位置参数 <note_id/URL>"}));
        return 2;
    };
    let note = match expand_write_target_or_err(note, env, true) {
        Ok(id) => id,
        Err(code) => return code,
    };
    xhs_cli::edit_api::cmd_edit_status(env, &note, p.flag("json")).await
}

fn emit_json(value: &serde_json::Value) {
    match serde_json::to_string(value) {
        Ok(s) => println!("{s}"),
        Err(e) => println!("{{\"ok\":false,\"msg\":\"JSON 序列化失败: {e}\"}}"),
    }
}

/// 解析子命令参数；失败时按各命令既有口径输出错误（stderr 文本或单行 JSON）并返回 `None`。
async fn cmd_suggests_args(env: Option<&str>, rest: &[String]) -> i32 {
    let json_flag = rest.iter().any(|a| a == "--json");
    let Some(p) = parse_or_report(rest, &xhs_cli::cli_args::SUGGESTS_SPEC, false) else { return 2; };
    if let Err(e) = xhs_cli::semantic_args::validate_semantic_args("suggests", &p) {
        eprintln!("{e}");
        return 2;
    }
    if p.positionals.len() != 1 {
        let msg = "用法: xhs-cli suggests \"<关键词>\" [--json]（需要且仅需要 1 个位置参数）";
        if json_flag {
            emit_json(&serde_json::json!({"ok": false, "error": msg, "msg": msg}));
        }
        eprintln!("{msg}");
        return 2;
    }
    xhs_cli::cli::cmd_suggests(env, &p.positionals[0], p.flag("json")).await
}

async fn cmd_topics_args(env: Option<&str>, rest: &[String]) -> i32 {
    let json_flag = rest.iter().any(|a| a == "--json");
    let Some(p) = parse_or_report(rest, &xhs_cli::cli_args::TOPICS_SPEC, false) else { return 2; };
    if let Err(e) = xhs_cli::semantic_args::validate_semantic_args("topics", &p) {
        eprintln!("{e}");
        return 2;
    }
    if p.positionals.len() != 1 {
        let msg = "用法: xhs-cli topics \"<关键词>\" [--json]（需要且仅需要 1 个位置参数）";
        if json_flag {
            emit_json(&serde_json::json!({"ok": false, "error": msg, "msg": msg}));
        }
        eprintln!("{msg}");
        return 2;
    }
    xhs_cli::cli::cmd_topics(env, &p.positionals[0], p.flag("json")).await
}

fn parse_or_report(rest: &[String], spec: &xhs_cli::cli_args::CommandSpec, json_err: bool) -> Option<ParsedArgs> {
    match parse_args(rest, spec) {
        Ok(p) => Some(p),
        Err(e) => {
            if json_err {
                emit_json(&serde_json::json!({"ok": false, "msg": e}));
            } else {
                eprintln!("{e}");
            }
            None
        }
    }
}

fn login_usage_err() -> i32 {
    eprintln!("用法：login send <手机号> 或 login verify <手机号> <验证码> 或 login import-cookie [--cookie CK]");
    2
}

async fn cmd_login(env: Option<&str>, rest: &[String]) -> i32 {
    let Some(sub) = rest.first().map(String::as_str) else {
        return login_usage_err();
    };
    let sub_args = &rest[1..];
    if sub == "import-cookie" {
        let Some(p) = parse_or_report(sub_args, &xhs_cli::cli_args::LOGIN_IMPORT_COOKIE_SPEC, false) else { return 2; };
        let ck = p.value("cookie").map(str::to_string).or_else(|| p.positionals.first().cloned());
        return cmd_import_cookie(env, ck);
    }
    let (spec, need_code) = match sub {
        "send" => (&xhs_cli::cli_args::LOGIN_SEND_SPEC, false),
        "verify" => (&xhs_cli::cli_args::LOGIN_VERIFY_SPEC, true),
        _ => return login_usage_err(),
    };
    let p = match parse_args(sub_args, spec) {
        Ok(p) => p,
        Err(e) => { eprintln!("{e}"); return login_usage_err(); }
    };
    let expected = if need_code { 2 } else { 1 };
    if p.positionals.len() != expected || p.positionals.iter().any(|s| s.is_empty()) {
        return login_usage_err();
    }
    let phone = p.positionals[0].as_str();
    let result = if sub == "send" {
        login_send(env, phone).await
    } else {
        login_verify(env, phone, &p.positionals[1]).await
    };
    match result {
        Ok(v) => emit_json(&v),
        Err(e) => {
            if sub == "verify" {
                clear_pending_state(env);
            }
            let msg: String = e.chars().take(300).collect();
            emit_json(&serde_json::json!({
                "ok": false,
                "msg": format!("错误：{msg}")
            }));
        }
    }
    0
}

async fn cmd_write_interact(env: Option<&str>, cmd: &str, rest: &[String]) -> i32 {
    let spec = match cmd {
        "comment" => &xhs_cli::cli_args::COMMENT_SPEC,
        "delete-comment" => &xhs_cli::cli_args::DELETE_COMMENT_SPEC,
        "like" => &xhs_cli::cli_args::LIKE_SPEC,
        "fav" => &xhs_cli::cli_args::FAV_SPEC,
        "like-comment" => &xhs_cli::cli_args::LIKE_COMMENT_SPEC,
        _ => { emit_json(&serde_json::json!({"ok": false, "msg": "未知写命令"})); return 2; }
    };
    let p = match parse_args(rest, spec) {
        Ok(p) => p,
        Err(e) => {
            emit_json(&serde_json::json!({ "ok": false, "msg": e }));
            return 2;
        }
    };
    let has_yes = p.flag("yes");
    let undo = p.flag("undo");
    let pos = &p.positionals;
    // 第 1 位置参数先展开序号/URL；无位置参数时留给原 payload 校验退 2；第 2 位置参数 comment_id 绝不展开。
    let expanded_note: Option<String> = match pos.first() {
        Some(raw) => match expand_write_target_or_err(raw, env, p.flag("json")) {
            Ok(id) => Some(id),
            Err(code) => return code,
        },
        None => None,
    };
    let text_val = p.value("text");
    let reply_val = p.value("reply");

    let built: Result<(&str, serde_json::Value), String> = match cmd {
        "comment" => {
            let note = expanded_note.as_deref().unwrap_or("");
            let txt = text_val.unwrap_or("");
            comment_payload(note, txt, reply_val).map(|v| ("/api/sns/web/v1/comment/post", v))
        }
        "delete-comment" => {
            let note = expanded_note.as_deref().unwrap_or("");
            let cid = pos.get(1).map(|s| s.as_str()).unwrap_or("");
            delete_comment_payload(note, cid).map(|v| ("/api/sns/web/v1/comment/delete", v))
        }
        "like" => {
            let note = expanded_note.as_deref().unwrap_or("");
            let ep = if undo { "/api/sns/web/v1/note/dislike" } else { "/api/sns/web/v1/note/like" };
            note_like_payload(note).map(|v| (ep, v))
        }
        "fav" => {
            let note = expanded_note.as_deref().unwrap_or("");
            let ep = if undo { "/api/sns/web/v1/note/uncollect" } else { "/api/sns/web/v1/note/collect" };
            note_fav_payload(note).map(|v| (ep, v))
        }
        "like-comment" => {
            let note = expanded_note.as_deref().unwrap_or("");
            let cid = pos.get(1).map(|s| s.as_str()).unwrap_or("");
            let ep = if undo { "/api/sns/web/v1/comment/dislike" } else { "/api/sns/web/v1/comment/like" };
            comment_like_payload(note, cid).map(|v| (ep, v))
        }
        _ => Err("未知写命令".to_string()),
    };

    let (endpoint, payload) = match built {
        Ok(x) => x,
        Err(msg) => {
            emit_json(&serde_json::json!({ "ok": false, "msg": msg }));
            return 2;
        }
    };

    if !has_yes {
        emit_json(&serde_json::json!({
            "ok": true,
            "dry_run": true,
            "action": cmd,
            "endpoint": endpoint,
            "preview": payload,
            "warning": payload.get("content").and_then(|c| c.as_str()).and_then(xhs_cli::creator::risk_warning),
            "msg": "预览：未发送任何请求；确认无误后加 --yes 才会执行"
        }));
        return 0;
    }

    let mut session = match xhs_cli::session::build_session(env) {
        Ok(s) => s,
        Err(e) => {
            emit_json(&serde_json::json!({ "ok": false, "msg": e }));
            return 1;
        }
    };
    if let Err(e) = xhs_cli::session::bootstrap_typed(&mut session).await {
        emit_json(&serde_json::json!({ "ok": false, "msg": e.message, "verify_type": e.verify_type, "verify_uuid": e.verify_uuid }));
        return xhs_cli::error::exit_code_of(&e);
    }
    match exec_write_post(&mut session, endpoint, &payload).await {
        Ok(v) => {
            emit_json(&serde_json::json!({
                "ok": true,
                "dry_run": false,
                "action": cmd,
                "warning": payload.get("content").and_then(|c| c.as_str()).and_then(xhs_cli::creator::risk_warning),
                "result": v,
                "tip": "写请求已提交一次；平台可能存在审核或影子折叠，请勿重复发送，可稍后人工查看公开状态"
            }));
            0
        }
        Err(e) => {
            emit_json(&serde_json::json!({
                "ok": false,
                "msg": e.message,
                "verify_type": e.verify_type,
                "verify_uuid": e.verify_uuid
            }));
            exit_code_of(&e)
        }
    }
}

async fn cmd_risk_verify(env: Option<&str>, rest: &[String]) -> i32 {
    use xhs_cli::http::post_api_typed;
    use xhs_cli::risk_verify::{QrScanState, extract_rid, parse_qr_init, parse_qr_status, qr_init_body, qr_status_body};

    let Some(p) = parse_or_report(rest, &xhs_cli::cli_args::RISK_VERIFY_SPEC, true) else { return 2; };
    let mut verify_uuid = p.value("verify-uuid").map(str::to_string);
    let mut verify_type = p.value("verify-type").unwrap_or("124").to_string();
    let verify_biz = p.value("verify-biz").unwrap_or("461").to_string();
    let timeout_secs: u64 = p.value("timeout").and_then(|s| s.parse().ok()).unwrap_or(120);

    // 安全引导：重跑 websectiga → activate → webprofile（显式命令才执行）
    let mut sec_session = match xhs_cli::login::refresh_security_session(env).await {
        Ok(s) => s,
        Err(e) => {
            emit_json(&serde_json::json!({"ok": false, "msg": format!("安全引导失败：{e}")}));
            return 1;
        }
    };

    // 若未给 uuid：对只读 user/me 发一次 GET 探针拿 461 头（单次、不重试）
    if verify_uuid.as_deref().unwrap_or("").is_empty() {
        let mut probe = match xhs_cli::session::build_session(env) {
            Ok(s) => s,
            Err(e) => {
                emit_json(&serde_json::json!({"ok": false, "msg": e}));
                return 1;
            }
        };
        let overrides = xhs_cli::headers::SignOverrides::default();
        let url = xhs_cli::http::full_url("/api/sns/web/v2/user/me");
        if let Ok((headers, _)) = xhs_cli::headers::signed_request_params(&mut probe, "/api/sns/web/v2/user/me", "", "GET", &overrides) {
            match xhs_cli::http::send_request(&probe.client, "GET", &url, &headers, None, Some(std::time::Duration::from_secs(15))).await {
                Ok(raw) => {
                    if raw.status == 461 || raw.status == 471 {
                        verify_uuid = raw.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("verifyuuid")).map(|(_, v)| v.clone());
                        if let Some(vt) = raw.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("verifytype")).map(|(_, v)| v.clone()) {
                            verify_type = vt;
                        }
                    } else {
                        emit_json(&serde_json::json!({
                            "ok": true,
                            "msg": format!("当前会话未触发验证码风控（探针返回 HTTP {}），无需解封", raw.status),
                            "need_verify": false
                        }));
                        return 0;
                    }
                }
                Err(e) => {
                    emit_json(&serde_json::json!({"ok": false, "msg": format!("只读探针失败：{e}")}));
                    return 1;
                }
            }
        }
    }

    let Some(vuuid) = verify_uuid.filter(|s| !s.is_empty()) else {
        emit_json(&serde_json::json!({"ok": false, "msg": "未获取到 verifyUuid，请用 --verify-uuid 与 --verify-type 显式指定"}));
        return 2;
    };

    let init_ep = "/api/redcaptcha/v2/qr/init";
    let init_body = qr_init_body(&vuuid, &verify_type, &verify_biz);
    let init_resp = match post_api_typed(&mut sec_session, init_ep, &init_body.to_string()).await {
        Ok(v) => v,
        Err(e) => {
            emit_json(&serde_json::json!({"ok": false, "msg": e.message, "verify_type": e.verify_type, "verify_uuid": e.verify_uuid}));
            return xhs_cli::error::exit_code_of(&e);
        }
    };
    let qr_url = match parse_qr_init(&init_resp) {
        Ok(u) => u,
        Err(msg) => {
            emit_json(&serde_json::json!({"ok": false, "msg": msg}));
            return 1;
        }
    };
    let Some(rid) = extract_rid(&init_resp) else {
        emit_json(&serde_json::json!({"ok": true, "qr_url": qr_url, "msg": "已生成二维码链接（响应未含 rid，无法轮询），请用 App 扫码并自行确认验证结果"}));
        return 0;
    };

    eprintln!("请用【小红书 App】扫描或打开以下链接完成验证（有效期约 120 秒）：\n{qr_url}");
    emit_json(&serde_json::json!({"ok": true, "stage": "qr_ready", "qr_url": qr_url, "rid": rid}));

    let started = std::time::Instant::now();
    let status_ep = "/api/redcaptcha/v2/qr/status/query";
    let body = qr_status_body(&rid).to_string();
    while started.elapsed().as_secs() < timeout_secs {
        tokio::time::sleep(std::time::Duration::from_millis(2000)).await;
        let resp = match post_api_typed(&mut sec_session, status_ep, &body).await {
            Ok(v) => v,
            Err(e) => {
                emit_json(&serde_json::json!({"ok": false, "msg": e.message, "verify_type": e.verify_type, "verify_uuid": e.verify_uuid}));
                return xhs_cli::error::exit_code_of(&e);
            }
        };
        match parse_qr_status(&resp) {
            QrScanState::Passed => {
                emit_json(&serde_json::json!({"ok": true, "verified": true, "msg": "扫码验证已通过"}));
                return 0;
            }
            QrScanState::Failed => {
                emit_json(&serde_json::json!({"ok": false, "msg": "扫码验证被取消、失败或二维码过期"}));
                return 4;
            }
            QrScanState::Waiting => {}
        }
    }
    emit_json(&serde_json::json!({"ok": false, "msg": format!("等待扫码超时（{timeout_secs} 秒）")}));
    4
}

async fn cmd_upload(env: Option<&str>, rest: &[String]) -> i32 {
    use xhs_cli::creator::{image_size, upload_one_image};

    let Some(p) = parse_or_report(rest, &xhs_cli::cli_args::UPLOAD_SPEC, true) else { return 2; };
    let has_yes = p.flag("yes");
    let files: Vec<String> = p.positionals.clone();
    if files.is_empty() {
        emit_json(&serde_json::json!({"ok": false, "msg": "请至少指定一张图片路径：upload <图片路径>... [--yes] [--json]"}));
        return 2;
    }
    let mut file_info = Vec::new();
    for f in &files {
        let p = std::path::Path::new(f);
        match std::fs::read(p) {
            Ok(bytes) => match image_size(&bytes) {
                Some((w, h, mime)) => file_info.push(serde_json::json!({"path": f, "bytes": bytes.len(), "width": w, "height": h, "mime": mime})),
                None => {
                    emit_json(&serde_json::json!({"ok": false, "msg": format!("不支持的图片格式或无法解析宽高：{f}")}));
                    return 2;
                }
            },
            Err(e) => {
                emit_json(&serde_json::json!({"ok": false, "msg": format!("读取图片失败 {f}：{e}")}));
                return 2;
            }
        }
    }

    if !has_yes {
        emit_json(&serde_json::json!({
            "ok": true,
            "dry_run": true,
            "action": "upload",
            "files": file_info,
            "msg": "预览：未请求上传许可也未上传任何文件；确认无误后加 --yes 才会上传"
        }));
        return 0;
    }

    let mut session = match xhs_cli::session::build_session(env) {
        Ok(s) => s,
        Err(e) => {
            emit_json(&serde_json::json!({"ok": false, "msg": e}));
            return 1;
        }
    };
    let mut uploaded = Vec::new();
    for f in &files {
        match upload_one_image(&mut session, std::path::Path::new(f)).await {
            Ok(u) => uploaded.push(serde_json::json!({"file_id": u.file_id, "spectrum": format!("spectrum/{}", u.file_id), "width": u.width, "height": u.height, "mime": u.mime, "bytes": u.file_size})),
            Err(e) => {
                emit_json(&serde_json::json!({"ok": false, "msg": e.message, "uploaded_so_far": uploaded}));
                return xhs_cli::error::exit_code_of(&e);
            }
        }
    }
    emit_json(&serde_json::json!({
        "ok": true,
        "dry_run": false,
        "action": "upload",
        "images": uploaded,
        "tip": "图片已上传到小红书图床（图床文件不可自行删除），可使用 file_id / spectrum 用于后续发帖"
    }));
    0
}

async fn cmd_creator_post(env: Option<&str>, rest: &[String]) -> i32 {
    use xhs_cli::creator::{build_post_payload, post_note_typed, search_topic_name, upload_one_image};
    use xhs_cli::error::exit_code_of;

    let Some(p) = parse_or_report(rest, &xhs_cli::cli_args::POST_SPEC, true) else { return 2; };
    let has_yes = p.flag("yes");
    let is_private = p.flag("private");
    let title: Option<String> = p.value("title").map(str::to_string);
    let text: Option<String> = p.value("text").map(str::to_string);
    let imgs: Vec<String> = p.values_of("img").to_vec();
    let topics: Vec<String> = p.values_of("topic").to_vec();

    let Some(title_v) = title.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        emit_json(&serde_json::json!({"ok": false, "msg": "标题不能为空：--title <标题>"}));
        return 2;
    };
    if title_v.chars().count() > 20 {
        emit_json(&serde_json::json!({"ok": false, "msg": "标题不能超过 20 个字"}));
        return 2;
    }
    let Some(text_v) = text.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        emit_json(&serde_json::json!({"ok": false, "msg": "正文不能为空：--text <正文>"}));
        return 2;
    };
    if text_v.chars().count() > 1000 {
        emit_json(&serde_json::json!({"ok": false, "msg": "正文不能超过 1000 字"}));
        return 2;
    }
    if imgs.is_empty() {
        emit_json(&serde_json::json!({"ok": false, "msg": "图文笔记至少需要 1 张图片：--img <本地图片路径>"}));
        return 2;
    }
    for f in &imgs {
        if std::fs::metadata(f).map(|m| m.is_file()).unwrap_or(false) == false {
            emit_json(&serde_json::json!({"ok": false, "msg": format!("图片文件不存在：{f}")}));
            return 2;
        }
    }

    let privacy_type: u8 = if is_private { 1 } else { 0 };

    if !has_yes {
        let image_info_preview: Vec<serde_json::Value> = imgs.iter().map(|p| {
            let dim = std::fs::read(p).ok().and_then(|b| xhs_cli::creator::image_size(&b));
            let mut item = serde_json::json!({
                "local_path": p,
                "width": dim.map(|d| d.0),
                "height": dim.map(|d| d.1),
                "file_id": "（上传后填充）",
            });
            if dim.is_none() {
                item["warning"] = serde_json::json!("无法解析图片尺寸或格式");
            }
            item
        }).collect();
        emit_json(&serde_json::json!({
            "ok": true,
            "dry_run": true,
            "action": "post",
            "title": title_v,
            "desc": text_v,
            "common": { "type": "normal", "privacy_info": { "type": privacy_type, "op_type": 1 }, "hash_tag": [] },
            "image_info": image_info_preview,
            "local_images": imgs,
            "topics": topics,
            "topics_requested": topics,
            "topics_note": "话题 ID 将在 --yes 执行时查询解析；解析到的写入平台话题并拼 [话题]#，未找到的在 warnings 中列明且不附加",
            "privacy_type": privacy_type,
            "warning": xhs_cli::creator::risk_warning(&format!("{title_v} {text_v}")),
            "msg": "预览：未上传图片、未发布；确认无误后加 --yes 才会按【话题查询 → 图片上传 → 发布】顺序执行"
        }));
        return 0;
    }

    let mut session = match xhs_cli::session::build_session(env) {
        Ok(s) => s,
        Err(e) => {
            emit_json(&serde_json::json!({"ok": false, "msg": e}));
            return 1;
        }
    };
    // 若 session 缺 user_id，跑只读 bootstrap 获取（写请求前确认会话可用）
    if let Err(e) = xhs_cli::session::bootstrap_typed(&mut session).await {
        emit_json(&serde_json::json!({"ok": false, "stage": "session_check", "msg": e.message, "verify_type": e.verify_type, "verify_uuid": e.verify_uuid}));
        return xhs_cli::error::exit_code_of(&e);
    }

    let mut desc = text_v.to_string();
    let mut warnings: Vec<String> = Vec::new();
    let mut topic_entities: Vec<serde_json::Value> = Vec::new();
    for kw in &topics {
        match search_topic_name(&mut session, kw).await {
            Ok(Some(t)) => {
                let tag = format!("#{}[话题]#", t.name);
                if !desc.contains(&tag) {
                    if desc.ends_with(char::is_whitespace) {
                        desc.push_str(&tag);
                    } else {
                        desc.push(' ');
                        desc.push_str(&tag);
                    }
                }
                let entity = xhs_cli::creator::topic_entity_json(&t);
                let dup = topic_entities.iter().any(|e| e.get("id").and_then(|v| v.as_str()) == Some(t.id.as_str()));
                if !dup {
                    topic_entities.push(entity);
                }
            }
            Ok(None) => {
                warnings.push(format!("话题「{kw}」未找到对应平台话题，本次未附加该话题"));
            }
            Err(e) => {
                let code = exit_code_of(&e);
                emit_json(&serde_json::json!({"ok": false, "stage": "topic", "msg": e.message, "verify_type": e.verify_type, "verify_uuid": e.verify_uuid}));
                return code;
            }
        }
    }
    if desc.chars().count() > 1000 {
        emit_json(&serde_json::json!({
            "ok": false,
            "stage": "validate",
            "msg": format!("话题标签拼接后正文超过 1000 字（当前 {} 字），未上传图片也未发布", desc.chars().count()),
        }));
        return 2;
    }

    let mut uploaded = Vec::new();
    for f in &imgs {
        match upload_one_image(&mut session, std::path::Path::new(f)).await {
            Ok(u) => uploaded.push((u.file_id, u.width, u.height, u.mime, u.file_size)),
            Err(e) => {
                let code = exit_code_of(&e);
                emit_json(&serde_json::json!({"ok": false, "stage": "upload", "msg": e.message, "note_published": false}));
                return code;
            }
        }
    }

    let payload = build_post_payload(title_v, &desc, &uploaded, privacy_type, None, &topic_entities);
    match post_note_typed(&mut session, &payload).await {
        Ok(v) => {
            let mut out = serde_json::json!({
                "ok": true,
                "dry_run": false,
                "action": "post",
                "warning": xhs_cli::creator::risk_warning(&format!("{title_v} {desc}")),
                "result": v,
                "tip": "笔记发布请求已提交一次；平台可能存在审核，请稍后人工确认公开状态，切勿重复发布"
            });
            if !warnings.is_empty() {
                out["warnings"] = serde_json::json!(warnings);
            }
            emit_json(&out);
            0
        }
        Err(e) => {
            let code = exit_code_of(&e);
            emit_json(&serde_json::json!({
                "ok": false,
                "stage": "publish",
                "msg": e.message,
                "verify_type": e.verify_type,
                "verify_uuid": e.verify_uuid,
                "tip": "发布接口绝不自动重试，请稍后人工检查是否已发出或处于审核"
            }));
            code
        }
    }
}

fn cmd_import_cookie(env: Option<&str>, arg_ck: Option<String>) -> i32 {
    use std::io::Read;
    let ck = arg_ck.or_else(|| {
        let mut s = String::new();
        std::io::stdin().read_to_string(&mut s).ok().map(|_| s.trim().to_string())
    }).unwrap_or_default();
    if !ck.contains("a1=") {
        emit_json(&serde_json::json!({"ok": false, "msg": "cookie 中必须包含 a1= 字段（如 'a1=xxx; web_session=yyy'）"}));
        return 2;
    }
    let home = xhs_cli::config::resolve_paths(env);
    std::fs::create_dir_all(&home.root.join("bin")).ok();
    let items: Vec<serde_json::Value> = ck.split(';').filter_map(|part| {
        let mut kv = part.trim().splitn(2, '=');
        let k = kv.next()?.trim();
        let v = kv.next()?.trim();
        if k.is_empty() { return None; }
        Some(serde_json::json!({"name": k, "value": v}))
    }).collect();
    let existing = xhs_cli::config::read_cookies(&home.cookie).unwrap_or_default();
    let mut merged: Vec<serde_json::Value> = existing.into_iter()
        .filter(|c| !items.iter().any(|n| n.get("name") == Some(&serde_json::Value::String(c.name.clone()))))
        .map(|c| serde_json::json!({"name": c.name, "value": c.value}))
        .collect();
    merged.extend(items);
    let wrapped = serde_json::json!({"cookies": merged}).to_string();
    match std::fs::write(&home.cookie, wrapped) {
        Ok(_) => {
            emit_json(&serde_json::json!({"ok": true, "msg": "cookie 已写入 cookies.json"}));
            0
        }
        Err(e) => {
            emit_json(&serde_json::json!({"ok": false, "msg": format!("写入失败：{e}")}));
            1
        }
    }
}
