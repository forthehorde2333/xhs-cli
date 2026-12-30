//! 纯函数命令行参数解析：严格区分布尔 flag、单值 flag 与多值 flag，杜绝 --yes 安全闸被值字符串绕过。

use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedArgs {
    pub flags: BTreeSet<String>,
    pub values: BTreeMap<String, Vec<String>>,
    pub positionals: Vec<String>,
}

impl ParsedArgs {
    pub fn flag(&self, name: &str) -> bool {
        self.flags.contains(name)
    }

    pub fn value(&self, name: &str) -> Option<&str> {
        self.values
            .get(name)
            .and_then(|v| v.last())
            .map(String::as_str)
    }

    pub fn values_of(&self, name: &str) -> &[String] {
        self.values.get(name).map(Vec::as_slice).unwrap_or(&[])
    }
}

#[derive(Debug, Clone, Copy)]
pub struct CommandSpec {
    pub bool_flags: &'static [&'static str],
    pub value_flags: &'static [&'static str],
    pub multi_value_flags: &'static [&'static str],
    pub max_positionals: usize,
}

fn is_value_flag(spec: &CommandSpec, name: &str) -> bool {
    spec.value_flags.contains(&name) || spec.multi_value_flags.contains(&name)
}

pub fn parse_args(argv: &[String], spec: &CommandSpec) -> Result<ParsedArgs, String> {
    let mut out = ParsedArgs::default();
    let mut i = 0usize;
    while i < argv.len() {
        let s = argv[i].as_str();
        if s == "--" {
            for rest in &argv[i + 1..] {
                out.positionals.push(rest.clone());
                if out.positionals.len() > spec.max_positionals {
                    return Err(format!("参数过多: {rest}"));
                }
            }
            break;
        }
        if let Some(body) = s.strip_prefix("--") {
            if let Some((name, val)) = body.split_once('=') {
                if spec.bool_flags.contains(&name) {
                    return Err(format!("参数 --{name} 不接受赋值"));
                }
                if !is_value_flag(spec, name) {
                    return Err(format!("未知参数: {s}"));
                }
                out.values
                    .entry(name.to_string())
                    .or_default()
                    .push(val.to_string());
                i += 1;
                continue;
            }
            if spec.bool_flags.contains(&body) {
                out.flags.insert(body.to_string());
                i += 1;
                continue;
            }
            if is_value_flag(spec, body) {
                match argv.get(i + 1).map(String::as_str) {
                    Some(v) if !v.is_empty() && !v.starts_with("--") => {
                        out.values
                            .entry(body.to_string())
                            .or_default()
                            .push(v.to_string());
                        i += 2;
                    }
                    _ => return Err(format!("参数 --{body} 缺少值")),
                }
                continue;
            }
            return Err(format!("未知参数: {s}"));
        }
        out.positionals.push(s.to_string());
        if out.positionals.len() > spec.max_positionals {
            return Err(format!("参数过多: {s}"));
        }
        i += 1;
    }
    Ok(out)
}

/// `search` 子命令参数表（Spec §20.1 定稿表 L2281）。
///
/// 按 Ruling-6 一次写全全部 flag（含 P2/P3 的 `quality` / `unique-authors` / `fields` /
/// `max-per-author`）；本批只接线 P0 行为，P2/P3 flag 由 `semantic_args::validate_semantic_args`
/// 识别并报「该参数将在后续版本提供」退 2，**绝不静默忽略**。
/// `--lat` / `--lng` 契约见 Spec §73.2。
pub const SEARCH_SPEC: CommandSpec = CommandSpec {
    bool_flags: &["json", "compact", "quality", "unique-authors"],
    value_flags: &[
        "sort",
        "type",
        "time",
        "scope",
        "location",
        "min-likes",
        "format",
        "out",
        "fields",
        "max-per-author",
        "lat",
        "lng",
    ],
    multi_value_flags: &["keyword", "exclude"],
    max_positionals: 2,
};

/// `fetch` 子命令参数表（Spec §20.1 定稿表 L2282）。
pub const FETCH_SPEC: CommandSpec = CommandSpec {
    bool_flags: &[
        "comments",
        "images",
        "all-comments",
        "replies",
        "html",
        "obsidian",
        "video",
        "redact",
        "full-comments",
        "comment-images",
        "live-photos",
        "summary",
        "json",
    ],
    value_flags: &["picks", "token", "out", "source", "max-roots", "dir"],
    multi_value_flags: &["note"],
    max_positionals: usize::MAX,
};

/// `suggests` 子命令参数表（Spec §20.1 定稿表 L2291）。
pub const SUGGESTS_SPEC: CommandSpec = CommandSpec {
    bool_flags: &["json"],
    value_flags: &[],
    multi_value_flags: &[],
    max_positionals: 1,
};

/// `hot` 子命令参数表（Spec §20.1 定稿表 L2292）。
pub const HOT_SPEC: CommandSpec = CommandSpec {
    bool_flags: &["json"],
    value_flags: &[],
    multi_value_flags: &[],
    max_positionals: 0,
};

/// `topics` 子命令参数表（Spec §20.1 定稿表 L2297）。
///
/// Ruling-7：`value_flags` 写 `&[]`（覆盖 §20.1 的 `["fields"]`），避免 `--fields`
/// 在本批被静默接受却无行为。
pub const TOPICS_SPEC: CommandSpec = CommandSpec {
    bool_flags: &["json"],
    value_flags: &[],
    multi_value_flags: &[],
    max_positionals: 1,
};
pub const DOCTOR_SPEC: CommandSpec = CommandSpec {
    bool_flags: &["check-network", "json"],
    value_flags: &[],
    multi_value_flags: &[],
    max_positionals: 0,
};
pub const MCP_SPEC: CommandSpec = CommandSpec {
    bool_flags: &[],
    value_flags: &["max-requests"],
    multi_value_flags: &[],
    max_positionals: 0,
};
pub const CHECK_SPEC: CommandSpec = CommandSpec {
    bool_flags: &[],
    value_flags: &[],
    multi_value_flags: &[],
    max_positionals: 0,
};
pub const LOGIN_SEND_SPEC: CommandSpec = CommandSpec {
    bool_flags: &[],
    value_flags: &[],
    multi_value_flags: &[],
    max_positionals: 2,
};
pub const LOGIN_VERIFY_SPEC: CommandSpec = CommandSpec {
    bool_flags: &[],
    value_flags: &[],
    multi_value_flags: &[],
    max_positionals: 2,
};
pub const LOGIN_IMPORT_COOKIE_SPEC: CommandSpec = CommandSpec {
    bool_flags: &[],
    value_flags: &["cookie"],
    multi_value_flags: &[],
    max_positionals: 1,
};
pub const COMMENT_SPEC: CommandSpec = CommandSpec {
    bool_flags: &["yes", "json"],
    value_flags: &["text", "reply"],
    multi_value_flags: &[],
    max_positionals: 1,
};
pub const DELETE_COMMENT_SPEC: CommandSpec = CommandSpec {
    bool_flags: &["yes", "json"],
    value_flags: &[],
    multi_value_flags: &[],
    max_positionals: 2,
};
pub const LIKE_SPEC: CommandSpec = CommandSpec {
    bool_flags: &["yes", "json", "undo"],
    value_flags: &[],
    multi_value_flags: &[],
    max_positionals: 1,
};
pub const FAV_SPEC: CommandSpec = CommandSpec {
    bool_flags: &["yes", "json", "undo"],
    value_flags: &[],
    multi_value_flags: &[],
    max_positionals: 1,
};
pub const LIKE_COMMENT_SPEC: CommandSpec = CommandSpec {
    bool_flags: &["yes", "undo", "json"],
    value_flags: &[],
    multi_value_flags: &[],
    max_positionals: 2,
};
pub const POST_SPEC: CommandSpec = CommandSpec {
    bool_flags: &["yes", "private", "json"],
    value_flags: &["title", "text"],
    multi_value_flags: &["img", "topic"],
    max_positionals: 0,
};
pub const UPLOAD_SPEC: CommandSpec = CommandSpec {
    bool_flags: &["yes", "json"],
    value_flags: &[],
    multi_value_flags: &[],
    max_positionals: usize::MAX,
};
pub const EDIT_SPEC: CommandSpec = CommandSpec {
    bool_flags: &["private", "public", "yes", "json"],
    value_flags: &["title", "text"],
    multi_value_flags: &["topic", "img"],
    max_positionals: 1,
};
pub const EDIT_STATUS_SPEC: CommandSpec = CommandSpec {
    bool_flags: &["json"],
    value_flags: &[],
    multi_value_flags: &[],
    max_positionals: 1,
};
pub const RISK_VERIFY_SPEC: CommandSpec = CommandSpec {
    bool_flags: &[],
    value_flags: &["verify-uuid", "verify-type", "verify-biz", "timeout"],
    multi_value_flags: &[],
    max_positionals: 0,
};
