use xhs_cli::error::{ErrorKind, classify_response, exit_code_of};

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
