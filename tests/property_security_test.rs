//! Task 11: 脱敏、CSV 转义与终端清洗的属性测试（零新依赖，手写 XorShift）。
//!
//! 只调用公开纯函数，完全离线；不读写任何环境变量与磁盘文件。

use xhs_cli::csv_safe::csv_escape_cell;
use xhs_cli::error::{classify_response, sanitize_error_text};
use xhs_cli::sanitize::sanitize_single_line;

const SEED: u64 = 0x9E37_79B9_7F4A_7C15;

/// 标准 64 位移位异或三式 XorShift（手写，零依赖）。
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

    fn below(&mut self, n: u64) -> u64 {
        assert!(n > 0, "below(n) 要求 n >= 1");
        self.next() % n
    }
}

const SECRET_CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";

fn secret(rng: &mut XorShift, min: usize, max: usize) -> String {
    let len = min + rng.below((max - min + 1) as u64) as usize;
    (0..len)
        .map(|_| SECRET_CHARS[rng.below(SECRET_CHARS.len() as u64) as usize] as char)
        .collect()
}

// ---------------------------------------------------------------------------
// 1. 脱敏属性：任何模板下秘密明文（含前 8 字符的部分泄漏）都不能出现在输出里
// ---------------------------------------------------------------------------

#[test]
fn prop_redaction_never_leaks_secret_across_templates() {
    let mut rng = XorShift(SEED);
    for iter in 0..500 {
        let s = secret(&mut rng, 10, 40);
        let head: String = s.chars().take(8).collect();
        let pad = "x".repeat(150);
        let raw = match rng.below(6) {
            0 => format!(r#"{{"xsec_token":"{s}"}}"#),
            1 => format!("token={s}&next=keep"),
            2 => format!("sign: {s} end"),
            3 => format!(r#""a1":"{s}" , "other":"keep""#),
            4 => format!("<SecurityToken>{s}</SecurityToken>"),
            _ => format!("{pad}{{\"xsec_token\":\"{s}\"}}"),
        };

        // 直接脱敏入口
        let cleaned = sanitize_error_text(&raw);
        assert!(
            cleaned.contains("***"),
            "iter={iter} 未执行脱敏（缺 *** 占位） raw={raw:?} => {cleaned:?}"
        );
        assert!(
            !cleaned.contains(&head),
            "iter={iter} sanitize_error_text 泄漏部分秘密 head={head:?} raw={raw:?} => {cleaned:?}"
        );
        assert!(
            !cleaned.contains(&s),
            "iter={iter} sanitize_error_text 泄漏完整秘密 raw={raw:?} => {cleaned:?}"
        );

        // classify_response 的 msg 路径（脱敏后再取前 200 字符）
        let body = serde_json::json!({"success": false, "code": 500, "msg": raw}).to_string();
        let err = classify_response(200, &body, &[]).expect_err("success=false 必须走错误分支");
        assert!(
            !err.message.contains(&head),
            "iter={iter} classify_response 泄漏部分秘密 head={head:?} raw={raw:?} => {:?}",
            err.message
        );
        assert!(
            !err.message.contains(&s),
            "iter={iter} classify_response 泄漏完整秘密 raw={raw:?} => {:?}",
            err.message
        );

        // 非敏感相邻字段必须保留（JSON other / XML 闭合标签 / URL 参数）
        if raw.contains("\"other\":\"keep\"") {
            assert!(
                cleaned.contains("keep"),
                "iter={iter} 不得吞掉 adjacent=other 的非敏感字段: {cleaned:?}"
            );
        }
        if raw.starts_with("<SecurityToken>") {
            assert!(
                cleaned.contains("</SecurityToken>"),
                "iter={iter} XML 闭合标签应保留: {cleaned:?}"
            );
        }
        // URL query 模板必须保留后续非敏感参数
        if raw.starts_with("token=") {
            assert!(
                cleaned.contains("next=keep"),
                "iter={iter} 脱敏不得吞掉相邻非敏感参数: {cleaned:?}"
            );
            assert!(
                err.message.contains("next=keep"),
                "iter={iter} classify_response 不得吞掉相邻非敏感参数: {:?}",
                err.message
            );
        }
    }
}

// ---------------------------------------------------------------------------
// 2. CSV 转义属性：公式注入前缀 + RFC 4180 单元格往返
// ---------------------------------------------------------------------------

/// 最短 RFC 4180 单单元格解码：外围双引号可剥离，内部两个双引号还原为一个双引号。
fn decode_csv_cell(out: &str) -> String {
    if out.len() >= 2 && out.starts_with('"') && out.ends_with('"') {
        out[1..out.len() - 1].replace("\"\"", "\"")
    } else {
        out.to_string()
    }
}

#[test]
fn prop_csv_escape_formula_and_roundtrip() {
    let mut rng = XorShift(SEED);
    let lead_pool: [&str; 6] = ["", " ", "  ", "\t", "\r", "\u{FEFF}"];
    let trigger_pool: [&str; 4] = ["=", "+", "-", "@"];
    let tail_pool: [&str; 6] = [",", "\"", "\n", "\r", "a", "，" ];
    for iter in 0..500 {
        let lead = lead_pool[rng.below(lead_pool.len() as u64) as usize];
        let trigger = trigger_pool[rng.below(trigger_pool.len() as u64) as usize];
        let mut body = String::new();
        let n_parts = 1 + rng.below(3);
        for _ in 0..n_parts {
            let piece = tail_pool[rng.below(tail_pool.len() as u64) as usize];
            body.push_str(piece);
        }
        let s = format!("{lead}{trigger}{body}");

        let out = csv_escape_cell(&s, false);
        let decoded = decode_csv_cell(&out);

        // 公式注入保护：解码后首字符必须为单引号，且剥掉首个单引号后还原原串。
        // （s 由 lead_pool+trigger_pool 构造，needs_formula_guard 恒为 true。）
        assert!(
            decoded.starts_with('\''),
            "iter={iter} 缺公式保护前缀 s={s:?} out={out:?} decoded={decoded:?}"
        );
        assert_eq!(
            &decoded[1..],
            s.as_str(),
            "iter={iter} CSV 单元格往返失真 s={s:?} out={out:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// 3. 终端清洗属性：幂等且输出不含控制/零宽/Bidi 字符
// ---------------------------------------------------------------------------

fn is_forbidden(c: char) -> bool {
    c == '\u{1b}'
        || c == '\u{7}'
        || c == '\u{200b}'
        || matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        || c == '\r'
        || c == '\n'
        || c == '\u{2028}'
        || c == '\u{2029}'
        || c.is_control()
}

#[test]
fn prop_sanitize_single_line_idempotent_and_clean() {
    let mut rng = XorShift(SEED);
    let pool: [char; 17] = [
        'a', 'Z', '0', '中', '文', ' ', '\t', '\r', '\n', '\u{1b}', '\u{7}', '\u{200b}', '\u{202e}',
        '\u{2066}', '\u{2028}', '\u{2029}', '\u{1b}',
    ];
    for iter in 0..300 {
        let len = 1 + rng.below(24) as usize;
        let s: String = (0..len)
            .map(|_| pool[rng.below(pool.len() as u64) as usize])
            .collect();
        let once = sanitize_single_line(&s);
        let twice = sanitize_single_line(&once);
        assert_eq!(twice, once, "iter={iter} 清洗必须幂等输入 s={s:?}");
        for c in once.chars() {
            assert!(
                !is_forbidden(c),
                "iter={iter} 输出含禁止字符 U+{:04X} s={s:?} => once={once:?}",
                c as u32
            );
        }
    }
}
