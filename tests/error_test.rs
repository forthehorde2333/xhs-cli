use xhs_cli::error::{ApiError, ErrorKind, classify_response, exit_code_of};

#[test]
fn http_461_is_risk_blocked_and_reads_verify_headers() {
    let headers = vec![
        ("verifytype".to_string(), "1".to_string()),
        ("verifyuuid".to_string(), "vt-123".to_string()),
    ];
    let e = classify_response(461, "{}", &headers).unwrap_err();
    assert_eq!(e.kind, ErrorKind::RiskBlocked);
    assert_eq!(exit_code_of(&e), 5);
    assert_eq!(e.verify_type.as_deref(), Some("1"));
    assert_eq!(e.verify_uuid.as_deref(), Some("vt-123"));
}

#[test]
fn http_471_is_risk_blocked_exit_5() {
    let e = classify_response(471, "captcha required", &[]).unwrap_err();
    assert_eq!(exit_code_of(&e), 5);
}

#[test]
fn code_negative_100_is_login_expired_exit_3() {
    let e = classify_response(200, r#"{"code":-100,"success":false,"msg":"未登录"}"#, &[]).unwrap_err();
    assert_eq!(e.kind, ErrorKind::LoginExpired);
    assert_eq!(exit_code_of(&e), 3);
}

#[test]
fn codes_300012_and_300015_are_risk_blocked_exit_5() {
    for c in [300012, 300015] {
        let body = format!(r#"{{"code":{c},"success":false,"msg":"IP blocked"}}"#);
        let e = classify_response(200, &body, &[]).unwrap_err();
        assert_eq!(e.kind, ErrorKind::RiskBlocked, "code {c} should be RiskBlocked");
        assert_eq!(exit_code_of(&e), 5);
    }
}

#[test]
fn codes_300011_and_300013_are_risk_blocked_exit_5() {
    // §18.2：300011（账号异常预警）与 300013（访问频次异常）必须与 300012/300015 同走 RiskBlocked 熔断通道，
    // 否则 MCP 不熔断、模型会继续换工具重试，正好走向封号。
    for c in [300011, 300013] {
        let body = format!(r#"{{"code":{c},"success":false,"msg":"检测到账号异常，请稍后重启试试"}}"#);
        let e = classify_response(200, &body, &[]).unwrap_err();
        assert_eq!(e.kind, ErrorKind::RiskBlocked, "code {c} should be RiskBlocked");
        assert_eq!(exit_code_of(&e), 5, "code {c} 应退 5");
        assert_eq!(e.code, Some(c), "code {c} 应保留业务码");
        assert!(e.message.contains("风控"), "code {c} 文案需明示风控: {}", e.message);
    }
}

#[test]
fn risk_code_messages_are_selected_per_code() {
    // fix round 1：§18.2 要求按码区分固定文案（不再统一列出全部四码），且四码一律 RiskBlocked 退 5。
    for (c, own, foreign) in [
        (300011, "300011", "300013"),
        (300013, "300013", "300011"),
        (300012, "300012", "300011"),
        (300015, "300015", "300013"),
    ] {
        let body = format!(r#"{{"code":{c},"success":false,"msg":"risk"}}"#);
        let e = classify_response(200, &body, &[]).unwrap_err();
        assert_eq!(e.kind, ErrorKind::RiskBlocked, "code {c} 应是 RiskBlocked");
        assert_eq!(exit_code_of(&e), 5, "code {c} 应退 5");
        assert_eq!(e.code, Some(c), "code {c} 应保留业务码");
        assert!(e.message.contains(own), "code {c} 文案需含自身码 {own}: {}", e.message);
        assert!(!e.message.contains(foreign), "code {c} 文案不得串用 {foreign} 的专属文案: {}", e.message);
        assert!(e.message.contains("风控"), "code {c} 文案需明示风控: {}", e.message);
    }
}

#[test]
fn code_300011_uses_account_abnormal_message_and_drops_server_retry_hint() {
    // §7 L371 / §18.2：账号级预警必须明示「停止」，绝不回显服务端「重启试试」这类诱导重试措辞
    // （上游 issue #877 有「仅浏览先收到警告、继续使用后被封 3 天」的真实案例）。
    let e = classify_response(
        200,
        r#"{"code":300011,"success":false,"msg":"检测到账号异常，请稍后重启试试"}"#,
        &[],
    )
    .unwrap_err();
    assert_eq!(e.kind, ErrorKind::RiskBlocked);
    assert_eq!(exit_code_of(&e), 5);
    assert_eq!(e.code, Some(300011));
    assert!(e.message.contains("300011"), "文案需含业务码: {}", e.message);
    assert!(e.message.contains("停止"), "文案需明示停止自动化调用: {}", e.message);
    assert!(e.message.contains("账号异常"), "文案需说明这是账号级风控预警: {}", e.message);
    assert!(!e.message.contains("重启试试"), "不得回显服务端诱导重试措辞: {}", e.message);
    assert!(!e.message.contains("稍后重启"), "不得回显服务端 msg 原文: {}", e.message);
}

#[test]
fn code_300013_uses_frequency_cooldown_message_and_drops_server_retry_hint() {
    // §7 L371 / §18.2：频次风控必须要求长时间冷却，绝不回显服务端「重启试试」诱导措辞。
    let e = classify_response(
        200,
        r#"{"code":300013,"success":false,"msg":"访问频次异常，请勿频繁操作或重启试试"}"#,
        &[],
    )
    .unwrap_err();
    assert_eq!(e.kind, ErrorKind::RiskBlocked);
    assert_eq!(exit_code_of(&e), 5);
    assert_eq!(e.code, Some(300013));
    assert!(e.message.contains("300013"), "文案需含业务码: {}", e.message);
    assert!(
        e.message.contains("冷却") || e.message.contains("停止"),
        "文案需明示冷却或停止: {}",
        e.message
    );
    assert!(e.message.contains("冷却"), "频次风控需明示冷却: {}", e.message);
    assert!(!e.message.contains("重启试试"), "不得回显服务端诱导重试措辞: {}", e.message);
    assert!(!e.message.contains("请勿频繁操作"), "不得回显服务端 msg 原文: {}", e.message);
}

#[test]
fn codes_300012_and_300015_keep_ip_signature_message_and_verify_headers() {
    // §18.2：300012/300015 沿用现有 IP/签名风控文案，且响应头 verifytype/verifyuuid 提取行为不变。
    for c in [300012, 300015] {
        let body = format!(r#"{{"code":{c},"success":false,"msg":"IP blocked"}}"#);
        let headers = vec![
            ("verifytype".to_string(), "60".to_string()),
            ("verifyuuid".to_string(), "u-1".to_string()),
        ];
        let e = classify_response(200, &body, &headers).unwrap_err();
        assert_eq!(e.kind, ErrorKind::RiskBlocked, "code {c} 应是 RiskBlocked");
        assert_eq!(exit_code_of(&e), 5, "code {c} 应退 5");
        assert_eq!(e.code, Some(c), "code {c} 应保留业务码");
        assert!(e.message.contains("300012"), "code {c} 文案需含 300012: {}", e.message);
        assert!(e.message.contains("300015"), "code {c} 文案需含 300015: {}", e.message);
        assert!(!e.message.contains("账号异常"), "code {c} 不得串用账号级文案: {}", e.message);
        assert!(!e.message.contains("重启试试"), "code {c} 不得回显服务端诱导措辞: {}", e.message);
        assert_eq!(e.verify_type.as_deref(), Some("60"), "code {c} 应提取 verifytype");
        assert_eq!(e.verify_uuid.as_deref(), Some("u-1"), "code {c} 应提取 verifyuuid");
    }
}

#[test]
fn non_risk_codes_stay_business_exit_1() {
    // 严格精确码表：300017（访问链接异常）与 -1 业务码不得被误归入风控。
    for c in [300017, -1, 300016] {
        let body = format!(r#"{{"code":{c},"success":false,"msg":"操作太频繁"}}"#);
        let e = classify_response(200, &body, &[]).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Business, "code {c} 不应是风控");
        assert_eq!(exit_code_of(&e), 1, "code {c} 应退 1");
        assert_eq!(e.message, "操作太频繁", "code {c} 业务文案应原样保留");
    }
}

#[test]
fn generic_business_failure_is_exit_1() {
    let e = classify_response(200, r#"{"code":-1,"success":false,"msg":"操作太频繁"}"#, &[]).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Business);
    assert_eq!(exit_code_of(&e), 1);
    assert_eq!(e.message, "操作太频繁");
    let e2 = classify_response(500, "internal error", &[]).unwrap_err();
    assert_eq!(exit_code_of(&e2), 1);
}

#[test]
fn success_response_returns_value_and_not_business_error() {
    let v = classify_response(200, r#"{"code":0,"success":true,"data":{"comment_id":"abc"}}"#, &[]).unwrap();
    assert_eq!(v["data"]["comment_id"], "abc");
    // 平台有些老接口只有 code:0 不带 success 字段
    let v2 = classify_response(200, r#"{"code":0,"data":{}}"#, &[]).unwrap();
    assert!(v2.get("data").is_some());
}


#[test]
fn business_msg_is_sanitized_against_osc_crlf_bidi_and_secret_leak() {
    let body = serde_json::json!({
        "success": false,
        "code": 30001,
        "msg": "操作失败\u{1b}]52;c;PAYLOAD\u{7}\r\n伪造行\u{202E}xsec_token=SECRETVALUE"
    }).to_string();
    let err = classify_response(200, &body, &[]).unwrap_err().to_string();
    assert!(!err.contains('\u{1b}'), "不得含 ESC: {err:?}");
    assert!(!err.contains('\r'), "不得含 \\r: {err:?}");
    assert!(!err.contains('\u{202E}'), "不得含 Bidi 覆盖符: {err:?}");
    assert!(!err.contains("SECRETVALUE"), "凭证值须脱敏: {err:?}");
    assert!(err.contains("***"), "脱敏占位符应出现: {err:?}");
    assert!(err.contains("操作失败"), "普通中文不得被破坏: {err:?}");
}

#[test]
fn non_2xx_body_is_flattened_and_sanitized() {
    let body = "{\"success\":false,\"token\":\"tok_secret_123\"}\r\n\u{1b}[31mFORGED\u{1b}[0m\u{202E}";
    let err = classify_response(502, body, &[]).unwrap_err().to_string();
    assert!(!err.contains('\u{1b}'), "非 2xx body 不得含 ESC: {err:?}");
    assert!(!err.contains('\r') && !err.contains('\n'), "非 2xx body 不得含换行: {err:?}");
    assert!(!err.contains('\u{202E}'), "非 2xx body 不得含 Bidi: {err:?}");
    assert!(!err.contains("tok_secret_123"), "非 2xx body 不得泄露 token 值: {err:?}");
    assert!(err.contains("HTTP 502"), "{err}");
}

#[test]
fn control_only_msg_and_body_fall_back_to_fixed_nonempty_messages() {
    let body = serde_json::json!({
        "success": false,
        "code": 30099,
        "msg": "\u{1b}\u{202e}\r\n\t  \u{7}"
    }).to_string();
    let err = classify_response(200, &body, &[]).unwrap_err().to_string();
    assert_eq!(err, "业务请求失败（code=30099）", "纯控制符 msg 应回退固定文案: {err:?}");

    let err2 = classify_response(503, "\r\n\t\u{1b}", &[]).unwrap_err().to_string();
    assert_eq!(err2, "HTTP 503 请求失败", "纯控制符 body 应回退固定文案: {err2:?}");
}

#[test]
fn redaction_handles_unicode_emoji_and_mixed_forms_without_hanging() {
    let body = serde_json::json!({
        "success": false,
        "code": 30002,
        "msg": r#"中文测试🚀🎉 token=秘密值123&web_session="会话xyz" 结尾"a1":"cookie_abc" 尾部符号€"#
    }).to_string();
    let err = classify_response(200, &body, &[]).unwrap_err().to_string();
    for secret in ["秘密值123", "会话xyz", "cookie_abc"] {
        assert!(!err.contains(secret), "不得泄露 {secret}: {err}");
    }
    assert!(err.contains("中文测试🚀🎉"), "中文与 emoji 保留: {err}");
    assert!(err.contains("***"), "含 *** 掩码: {err}");
}

#[test]
fn header_value_with_control_chars_is_ignored() {
    let headers = vec![
        ("verifytype".to_string(), "1\r\nX-Inject: 1".to_string()),
        ("verifyuuid".to_string(), "abc\u{1b}def".to_string()),
    ];
    let e = classify_response(461, "{}", &headers).unwrap_err();
    assert_eq!(e.verify_type, None, "含 \\r\\n 的响应头不得读取");
    assert_eq!(e.verify_uuid, None, "含 ESC 的响应头不得读取");
}

#[test]
fn format_api_error_brief_redacts_signature_xml_and_xsec_token() {
    for msg in [
        "请求失败 <Signature>sigLEAK123</Signature> 重试",
        "请求失败 \"xsec_token\":\"tokLEAK\" 重试",
    ] {
        let e = ApiError {
            kind: ErrorKind::Business,
            code: Some(500),
            message: msg.to_string(),
            verify_type: None,
            verify_uuid: None,
        };
        let brief = xhs_cli::cli::format_api_error_brief(&e);
        assert!(!brief.contains("sigLEAK123"), "brief 不得泄露 XML 签名: {brief}");
        assert!(!brief.contains("tokLEAK"), "brief 不得泄露 xsec_token: {brief}");
    }
}


#[test]
fn redact_escaped_quote_value_does_not_leak_tail_or_swallow_next_key() {
    let bsq = format!("{}{}", char::from(92), char::from(34)); // 两个字符：反斜杠 + 双引号
    let inner = format!("{{\"xsec_token\":\"abc{bsq}defSECRET456\",\"other\":\"keep\"}}");
    let body = serde_json::json!({"success": false, "code": 500, "msg": inner}).to_string();
    let err = classify_response(200, &body, &[]).unwrap_err();
    assert!(!err.message.contains("defSECRET456"), "转义引号后的秘密尾部不得泄露: {}", err.message);
    assert!(err.message.contains("keep"), "非敏感后续字段必须保留: {}", err.message);
}

#[test]
fn redact_double_escaped_json_key_and_value() {
    let bsq = format!("{}{}", char::from(92), char::from(34));
    let secret = "abcSECRET789def";
    let log_fragment = format!("log={bsq}xsec_token{bsq}:{bsq}{secret}{bsq}");
    let body = serde_json::json!({"success": false, "code": 500, "msg": log_fragment}).to_string();
    let err = classify_response(200, &body, &[]).unwrap_err();
    assert!(!err.message.contains(secret), "二次转义 token 不得泄露: {}", err.message);
}

#[test]
fn redact_bare_key_colon_space_and_url_query() {
    let s = xhs_cli::error::sanitize_error_text("invalid signature, sign: s3cr3tValue99 ok");
    assert!(!s.contains("s3cr3tValue99"), "冒号后空格的密钥必须脱敏: {s}");
    let u = xhs_cli::error::sanitize_error_text("https://a.com/x?xsec_token=SECRET123&xsec_source=pc_search");
    assert!(!u.contains("SECRET123"), "URL token 必须脱敏: {u}");
    assert!(u.contains("pc_search"), "后续参数保留: {u}");
}

#[test]
fn redact_before_truncating_200_never_leaks_cut_token() {
    let secret = "SECRETTAIL".repeat(8);
    let pad = "x".repeat(160);
    let body = format!("{pad} token={secret} end");
    let err = classify_response(500, &body, &[]).unwrap_err();
    assert!(!err.message.contains("SECRETTAIL"), "截断落在 token 中间时绝不能漏明文: {}", err.message);
}

#[test]
fn redact_escaped_quote_backslash_parity_no_tail_leak() {
    let bs = char::from(92).to_string();
    let q = "\"";
    // 转义引号起始（\"...\"），内部 2 个连续反斜杠 + 引号：反斜杠成对，\" 未闭合，TAIL 仍属秘密正文
    let raw_even = format!("log={bs}{q}xsec_token{bs}{q}:{bs}{q}abc{bs}{bs}{q}TAIL_EVEN_SECRET{bs}{q}");
    let s_even = xhs_cli::error::sanitize_error_text(&raw_even);
    assert!(!s_even.contains("TAIL_EVEN_SECRET"), "偶数反斜杠后不得误判闭合泄漏尾部: {s_even}");

    // 4 个连续反斜杠 + 引号：同理不能误判为 \" 闭合
    let raw_4 = format!("log={bs}{q}xsec_token{bs}{q}:{bs}{q}abc{bs}{bs}{bs}{bs}{q}TAIL_4BS_SECRET{bs}{q}");
    let s_4 = xhs_cli::error::sanitize_error_text(&raw_4);
    assert!(!s_4.contains("TAIL_4BS_SECRET"), "4 个反斜杠后不得误判闭合: {s_4}");

    // 普通引号起始的 JSON 值内 abc\\ 后接裸引号：\\ 为转义反斜杠对，引号确实闭合后续 JSON 值
    // （构造合法 JSON 字符串验证不误吞后续字段，同时畸形未闭合值保留后续 code）
    let raw_3 = format!("log={bs}{q}xsec_token{bs}{q}:{bs}{q}abc{bs}{bs}{bs}{q},\"code\":123");
    let s_3 = xhs_cli::error::sanitize_error_text(&raw_3);
    assert!(s_3.contains("123"), "闭合后后续 code 字段应保留: {s_3}");
}

#[test]
fn redact_xml_attributes_unclosed_and_credential() {
    let cases = [
        ("<Signature attr=\"x\">sigSECRET99</Signature>", "sigSECRET99"),
        ("<SecurityToken xmlns=\"ns\">tokSECRET88</SecurityToken>", "tokSECRET88"),
        ("<Signature xml:lang=\"en\">sigAttr</Signature>", "sigAttr"),
        ("<Signature attr=\"a>b\">sigGtAttrSECRET</Signature>", "sigGtAttrSECRET"),
        ("<Signature>sigUNCLOSED999", "sigUNCLOSED999"),
        ("<Credential>credSECRET77</Credential>", "credSECRET77"),
        ("<Credential attr=\"v>1\">credAttrSECRET</Credential>", "credAttrSECRET"),
    ];
    for (input, secret) in cases {
        let out = xhs_cli::error::sanitize_error_text(input);
        assert!(!out.contains(secret), "XML 凭证泄漏 ({input}) => {out}");
    }
}

#[test]
fn redact_unclosed_quoted_value_preserves_following_fields() {
    let direct = xhs_cli::error::sanitize_error_text("{\"token\":\"unclosedSECRET999,\"code\":123,\"success\":true}");
    assert!(!direct.contains("unclosedSECRET999"), "未闭合秘密不得泄露: {direct}");
    assert!(direct.contains("\"code\":123"), "后续 code 字段不得被吞: {direct}");
    assert!(direct.contains("\"success\":true"), "后续 success 字段不得被吞: {direct}");
}

#[test]
fn redact_xml_short_truncated_and_non_ascii_boundaries_never_panic() {
    // 终审 Critical-1 回归：标签名截断到 EOF、< 后跟多字节空白或非字母时，
    // cursor 推进不得越过 char 边界或字符串末尾（旧实现 cursor = after_name + 1 会 panic）。
    let passthrough = [
        "a<b",
        "hello <abc",
        "HTTP 500: <html",
        "<div\u{3000}class=y",
        "<div\u{00a0}class=y",
        "<a<nb",
        "<b",
        "<",
        "foo<",
        "<a <b",
        "<<",
        "中文<abc",
        "emoji 😀<abc",
        "多字节前缀\u{3000}<div",
    ];
    for input in passthrough {
        let out = xhs_cli::error::sanitize_error_text(input);
        assert_eq!(out, input, "非敏感文本须原样保留且不得 panic: {input:?} => {out:?}");
    }
    // 尾部 Unicode 空白会被 sanitize_error_text 的既有 trim 去掉，只断言不 panic 且前缀保留。
    for (input, expect) in [("<\u{3000}", "<"), ("<a>\u{3000}", "<a>"), ("<div\u{3000}", "<div")] {
        let out = xhs_cli::error::sanitize_error_text(input);
        assert_eq!(out, expect, "尾部全角空白仅按既有 trim 处理且不得 panic: {input:?}");
    }
}

#[test]
fn redact_xml_boundaries_keep_sensitive_tag_redaction_and_multibyte_prefix() {
    // 边界修复不得改变正路径：多字节前缀保留，敏感标签正文仍打码，自闭合标签原样。
    assert_eq!(
        xhs_cli::error::sanitize_error_text("<Signature>SECRET</Signature>"),
        "<Signature>***</Signature>"
    );
    assert_eq!(
        xhs_cli::error::sanitize_error_text("中文<Signature>SECRET</Signature>"),
        "中文<Signature>***</Signature>"
    );
    let self_closing = xhs_cli::error::sanitize_error_text("<Signature/>");
    assert_eq!(self_closing, "<Signature/>");
    assert!(!self_closing.contains("SECRET"));
    let after_broken = xhs_cli::error::sanitize_error_text("a<b <SecurityToken>tokSECRET88</SecurityToken>");
    assert!(!after_broken.contains("tokSECRET88"), "截断标签后仍须脱敏后续敏感标签: {after_broken}");
}

#[test]
fn classify_response_does_not_panic_on_malformed_lt_in_body_and_msg() {
    let e = classify_response(500, "HTTP 500: <html", &[]).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Business);
    assert!(e.message.contains("HTTP 500: <html"), "非敏感正文原样保留: {}", e.message);

    let e = classify_response(500, "<div\u{3000}class=y", &[]).unwrap_err();
    assert!(e.message.contains("<div\u{3000}class=y"), "全角空格后截断不得 panic: {}", e.message);

    let body = serde_json::json!({"success": false, "code": 1, "msg": "hello <abc"}).to_string();
    let e = classify_response(200, &body, &[]).unwrap_err();
    assert!(e.message.contains("hello <abc"), "业务 msg 含 < 不得 panic: {}", e.message);

    let body = serde_json::json!({"success": false, "code": 1, "msg": "<Signature>SECRET</Signature>"}).to_string();
    let e = classify_response(200, &body, &[]).unwrap_err();
    assert!(!e.message.contains("SECRET"), "业务 msg 中敏感标签仍须脱敏: {}", e.message);
}
