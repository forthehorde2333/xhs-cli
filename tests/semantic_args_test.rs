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
fn search_quality_conflicts_with_csv_and_jsonl() {
    assert!(
        validate_semantic_args("search", &args(&["咖啡", "--quality", "--format", "csv"])).is_err()
    );
    assert!(
        validate_semantic_args("search", &args(&["咖啡", "--quality", "--format", "jsonl"]))
            .is_err()
    );
    assert!(validate_semantic_args("search", &args(&["咖啡", "--quality", "--compact"])).is_err());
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
