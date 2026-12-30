//! 参数语义校验层（Spec §21）：在 `build_session` **之前**执行的 0 网络纯函数。
//!
//! 语法解析（`parse_args`：未知 flag、布尔参数带赋值、缺值）留在 `src/cli_args.rs`；
//! 跨参数互斥与「本版本未接线 flag」统一在本层判定，返回 `Err(msg)` 时由分发层输出并退 **2**。

use crate::cli_args::ParsedArgs;

/// P0 尚未接线的 flag 名单（按命令），统一拒绝以免用户误以为参数生效。
const SEARCH_UNWIRED: &[&str] = &["quality", "unique-authors", "fields", "max-per-author"];
const FETCH_UNWIRED: &[&str] = &["obsidian", "summary", "live-photos", "video"];

/// 校验 `cmd` 的参数组合语义；`Err(msg)` → 退出码 2（0 网络、0 写盘）。
pub fn validate_semantic_args(cmd: &str, p: &ParsedArgs) -> Result<(), String> {
    match cmd {
        "search" => validate_search(p),
        "fetch" => validate_fetch(p),
        _ => Ok(()),
    }
}

fn reject_unwired(p: &ParsedArgs, names: &[&str]) -> Result<(), String> {
    for name in names {
        if p.flag(name) || !p.values_of(name).is_empty() {
            return Err(format!("--{name} 该参数将在后续版本提供"));
        }
    }
    Ok(())
}

fn validate_search(p: &ParsedArgs) -> Result<(), String> {
    reject_unwired(p, SEARCH_UNWIRED)?;
    // §21.5 L2377：`--compact` 与**任何显式出现的 `--format`**（无论值是不是 `text`）同传：
    // 一律报错退出码 2。显式性用 `value("format").is_some()` 判定（不能用归一后的值），
    // 因此 `--compact --format text` 与 `--compact --format=`（空值）同样报互斥；
    // 本判定必须排在合法值白名单之前，使 `--compact --format=` 报互斥文案而非非法值文案。
    if p.flag("compact") && p.value("format").is_some() {
        return Err(
            "--compact 与 --format 不能同时使用（--compact 已隐含 --json 输出）".to_string(),
        );
    }
    // §21.5 L2374：`search --format` 值不区分大小写（统一 to_ascii_lowercase），
    // 合法值为 text / csv / jsonl，其它值在本层报错（由分发层退 2）。
    let format = p.value("format").unwrap_or("text").to_ascii_lowercase();
    if !matches!(format.as_str(), "text" | "csv" | "jsonl") {
        return Err(format!("--format 只支持 text/csv/jsonl（收到 {format:?}）"));
    }
    // §5.4 L227：`--json` 与非 `text` 的 `--format` 同传时参数错误退 2。
    if p.flag("json") && format != "text" {
        return Err(format!(
            "--json 与 --format {format} 不能同时使用（--json 仅支持文本格式）"
        ));
    }
    // §21 L2385：`--quality` 与 `--format csv`/`--format jsonl` 互斥（与 `--compact` 允许同用）。
    if p.flag("quality") && (format == "csv" || format == "jsonl") {
        return Err(format!("--quality 与 --format {format} 不能同时使用"));
    }
    Ok(())
}

fn validate_fetch(p: &ParsedArgs) -> Result<(), String> {
    reject_unwired(p, FETCH_UNWIRED)?;
    // §75.1 L4469：`fetch` 不在 `--fields` 白名单内。
    if p.flag("fields") || !p.values_of("fields").is_empty() {
        return Err(
            "--fields 不被 fetch 接受（可读取 stdout 中的 note/comments 子对象）".to_string(),
        );
    }
    Ok(())
}
