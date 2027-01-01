//! `validate_semantic_args` 纯函数单测（§21 参数语义校验层，0 网络、Err → 退出码 2）。

use xhs_cli::cli_args::{CommandSpec, ParsedArgs, parse_args};
use xhs_cli::semantic_args::validate_semantic_args;

const TEST_SPEC: CommandSpec = CommandSpec {
    bool_flags: &[
        "json",
        "compact",
        "quality",
        "unique-authors",
        "comments",
        "images",
        "obsidian",
        "summary",
        "live-photos",
        "video",
    ],
    value_flags: &[
        "format",
        "fields",
        "max-per-author",
        "note",
        "picks",
        "token",
    ],
    multi_value_flags: &[],
    max_positionals: 4,
};

fn args(v: &[&str]) -> ParsedArgs {
    let argv: Vec<String> = v.iter().map(|x| x.to_string()).collect();
    parse_args(&argv, &TEST_SPEC).expect("parse_args 应成功")
}

fn err_of(cmd: &str, v: &[&str]) -> String {
    validate_semantic_args(cmd, &args(v)).expect_err("应返回 Err")
}

#[test]
fn search_unwired_flags_are_rejected() {
    let cases: Vec<Vec<&str>> = vec![
        vec!["咖啡", "--quality"],
        vec!["咖啡", "--unique-authors"],
        vec!["咖啡", "--fields", "id"],
        vec!["咖啡", "--max-per-author", "2"],
    ];
    for argv in cases {
        let e = err_of("search", &argv);
        assert!(
            e.contains("该参数将在后续版本提供"),
            "argv={argv:?} err={e}"
        );
    }
}

#[test]
fn fetch_unwired_flags_are_rejected() {
    let cases: Vec<Vec<&str>> = vec![
        vec!["1", "--obsidian"],
        vec!["1", "--summary"],
        vec!["1", "--live-photos"],
        vec!["1", "--video"],
    ];
    for argv in cases {
        let e = err_of("fetch", &argv);
        assert!(
            e.contains("该参数将在后续版本提供"),
            "argv={argv:?} err={e}"
        );
    }
}

#[test]
fn search_json_conflicts_with_non_text_format() {
    assert!(
        validate_semantic_args("search", &args(&["咖啡", "--json", "--format", "csv"])).is_err()
    );
    assert!(
        validate_semantic_args("search", &args(&["咖啡", "--json", "--format", "jsonl"])).is_err()
    );
    assert!(
        validate_semantic_args("search", &args(&["咖啡", "--json", "--format", "text"])).is_ok()
    );
    assert!(validate_semantic_args("search", &args(&["咖啡", "--json"])).is_ok());
}

#[test]
fn search_quality_is_rejected_as_unwired_with_any_format() {
    // `--quality` 仍在 SEARCH_UNWIRED 中，reject_unwired 最先拦截，
    // 无论与何种 --format / --compact 组合均报「后续版本提供」。
    for argv in [
        vec!["咖啡", "--quality", "--format", "csv"],
        vec!["咖啡", "--quality", "--format", "jsonl"],
        vec!["咖啡", "--quality", "--compact"],
        vec!["咖啡", "--quality"],
    ] {
        let e = err_of("search", &argv);
        assert!(
            e.contains("--quality 该参数将在后续版本提供"),
            "argv={argv:?} err={e}"
        );
    }
}

#[test]
fn fetch_rejects_fields() {
    let e = err_of("fetch", &["--note", "1", "--fields", "id"]);
    assert!(e.contains("fields"), "err={e}");
    assert!(validate_semantic_args("fetch", &args(&["1", "--fields", "id"])).is_err());
}

#[test]
fn legal_combinations_return_ok() {
    assert!(validate_semantic_args("search", &args(&["咖啡", "20"])).is_ok());
    assert!(validate_semantic_args("search", &args(&["咖啡", "--format", "text"])).is_ok());
    assert!(validate_semantic_args("search", &args(&["咖啡", "--format", "csv"])).is_ok());
    assert!(validate_semantic_args("fetch", &args(&["1", "--comments", "--images"])).is_ok());
    assert!(validate_semantic_args("fetch", &args(&["--note", "1", "--picks", "1,2"])).is_ok());
    assert!(validate_semantic_args("doctor", &args(&["--json"])).is_ok());
}

#[test]
fn search_format_is_case_insensitive() {
    // §21.5 L2374：`--format` 值不区分大小写（统一 to_ascii_lowercase）。
    assert!(
        validate_semantic_args("search", &args(&["咖啡", "--json", "--format", "TEXT"])).is_ok()
    );
    assert!(
        validate_semantic_args("search", &args(&["咖啡", "--json", "--format", "Text"])).is_ok()
    );
    assert!(validate_semantic_args("search", &args(&["咖啡", "--format", "Csv"])).is_ok());
    assert!(validate_semantic_args("search", &args(&["咖啡", "--format", "JSONL"])).is_ok());
    // `--json` 与非 text 格式互斥：归一后仍须拒绝（不能因大写漏判）。
    assert!(
        validate_semantic_args("search", &args(&["咖啡", "--json", "--format", "CSV"])).is_err()
    );
    assert!(
        validate_semantic_args("search", &args(&["咖啡", "--json", "--format", "Jsonl"])).is_err()
    );
    // `--quality` 与任意 `--format`（含大写值）同传均先被 `reject_unwired` 拦截：
    // 报「后续版本提供」而非互斥文案。
    for fmt in ["Jsonl", "CSV"] {
        let e = err_of("search", &["咖啡", "--quality", "--format", fmt]);
        assert!(
            e.contains("--quality 该参数将在后续版本提供"),
            "fmt={fmt} err={e}"
        );
    }
}

#[test]
fn search_rejects_unknown_format_value() {
    // §21.5 L2374：合法值仅 text/csv/jsonl，其它值退出码 2（由分发层返回）。
    let e = err_of("search", &["咖啡", "--format", "xml"]);
    assert!(e.contains("--format 只支持 text/csv/jsonl"), "err={e}");
    assert!(validate_semantic_args("search", &args(&["咖啡", "--format", "XML"])).is_err());
    assert!(validate_semantic_args("search", &args(&["咖啡", "--format=tsv"])).is_err());
    // `--format=` 空值同样不是合法值。
    let e_empty = err_of("search", &["咖啡", "--format="]);
    assert!(
        e_empty.contains("--format 只支持 text/csv/jsonl"),
        "err={e_empty}"
    );
    // 不传 `--format` 时默认 text，不触发白名单报错。
    assert!(validate_semantic_args("search", &args(&["咖啡"])).is_ok());
}

#[test]
fn search_compact_conflicts_with_any_explicit_format() {
    // §21.5 L2377：`--compact` 与任何显式出现的 `--format`（无论值是不是 text）同传：
    // 一律报错退出码 2。与 §20.1 测试用例 `--compact --format csv` 退 2 完全一致。
    for v in ["text", "csv", "jsonl", "TEXT"] {
        let e = err_of("search", &["咖啡", "--compact", "--format", v]);
        assert!(
            e.contains("--compact 与 --format"),
            "argv=--compact --format {v} err={e}"
        );
    }
    // 显式空值 `--format=` 同样算显式出现，报互斥文案（互斥判定在白名单之前）。
    let e_empty = err_of("search", &["咖啡", "--compact", "--format="]);
    assert!(e_empty.contains("--compact 与 --format"), "err={e_empty}");
    // `--compact` 单独 / 与 `--json` 同传均合法（`--compact` 隐含 `--json`，不与 `--json` 互斥）。
    assert!(validate_semantic_args("search", &args(&["咖啡", "--compact"])).is_ok());
    assert!(validate_semantic_args("search", &args(&["咖啡", "--compact", "--json"])).is_ok());
    // 单独显式 `--format text`（无 `--compact`）合法，不触发互斥。
    assert!(validate_semantic_args("search", &args(&["咖啡", "--format", "text"])).is_ok());
}
