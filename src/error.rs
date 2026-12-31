//! 统一业务/风控/登录失效错误分类（保留退出码语义，不把类型抹成字符串）。

use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    Business,
    NotLoggedIn,
    RiskBlocked,
    LoginExpired,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiError {
    pub kind: ErrorKind,
    pub code: Option<i64>,
    pub message: String,
    pub verify_type: Option<String>,
    pub verify_uuid: Option<String>,
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

pub fn exit_code_of(e: &ApiError) -> i32 {
    match e.kind {
        ErrorKind::RiskBlocked => 5,
        ErrorKind::LoginExpired | ErrorKind::NotLoggedIn => 3,
        ErrorKind::Business => 1,
    }
}

fn header_lookup(headers: &[(String, String)], name: &str) -> Option<String> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v)
        .filter(|v| !v.chars().any(char::is_control))
        .map(|v| v.trim().to_string())
        .filter(|s| !s.is_empty())
}

const SENSITIVE_KEYS: &[&str] = &[
    "xsec_token",
    "token",
    "web_session",
    "a1",
    "sign",
    "signature",
    "verifyuuid",
];

fn is_sensitive_key(k: &str) -> bool {
    SENSITIVE_KEYS.iter().any(|sk| sk.eq_ignore_ascii_case(k))
}

/// 将敏感键对应的 value 替换为 ***，保留键名与分隔符结构。
fn redact_sensitive_values(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let n = chars.len();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    while i < n {
        // 形式 1：带引号 JSON 键 "key" : "value" 或 "key": value
        if chars[i] == '"' {
            if let Some(close_rel) = chars[i + 1..].iter().position(|&c| c == '"') {
                let close = i + 1 + close_rel;
                let key: String = chars[i + 1..close].iter().collect();
                if is_sensitive_key(&key) {
                    let mut j = close + 1;
                    while j < n && chars[j].is_whitespace() {
                        j += 1;
                    }
                    if j < n && chars[j] == ':' {
                        j += 1;
                        while j < n && chars[j].is_whitespace() {
                            j += 1;
                        }
                        if j < n && chars[j] == '"' {
                            let mut k = j + 1;
                            while k < n && chars[k] != '"' {
                                k += 1;
                            }
                            if k < n {
                                out.push_str(&format!("\"{key}\":\"***\""));
                                i = k + 1;
                                continue;
                            }
                        } else if j < n {
                            let mut k = j;
                            while k < n
                                && chars[k] != ','
                                && chars[k] != '}'
                                && !chars[k].is_whitespace()
                            {
                                k += 1;
                            }
                            out.push_str(&format!("\"{key}\":***"));
                            i = k.max(i + 1);
                            continue;
                        }
                    }
                }
            }
            out.push('"');
            i += 1;
            continue;
        }
        // 形式 2：裸键 key=value 或 key: value（仅当首字符是 ASCII 字母时进入扫描，否则必走兜底 +1）
        let prev_ok = if i == 0 {
            true
        } else {
            let p = chars[i - 1];
            !(p.is_ascii_alphanumeric() || p == '_')
        };
        if prev_ok && chars[i].is_ascii_alphabetic() {
            let start_idx = i;
            let mut j = i + 1;
            while j < n && (chars[j].is_ascii_alphanumeric() || chars[j] == '_') {
                j += 1;
            }
            let key: String = chars[start_idx..j].iter().collect();
            if j < n && (chars[j] == '=' || chars[j] == ':') && is_sensitive_key(&key) {
                let sep = chars[j];
                j += 1;
                let masked = if j < n && chars[j] == '"' {
                    j += 1;
                    while j < n && chars[j] != '"' {
                        j += 1;
                    }
                    if j < n {
                        j += 1;
                    }
                    format!("{key}{sep}\"***\"")
                } else {
                    while j < n {
                        let c = chars[j];
                        if c.is_whitespace()
                            || c == '&'
                            || c == ';'
                            || c == ','
                            || c == '}'
                            || c == ')'
                        {
                            break;
                        }
                        j += 1;
                    }
                    format!("{key}{sep}***")
                };
                out.push_str(&masked);
                i = j.max(i + 1);
                continue;
            }
            out.extend(chars[start_idx..j].iter());
            i = j;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn sanitize_error_text(raw: &str) -> String {
    let cleaned = crate::sanitize::sanitize_single_line(raw);
    let trimmed = cleaned.trim();
    redact_sensitive_values(trimmed).trim().to_string()
}
fn risk_err(msg: &str, headers: &[(String, String)]) -> ApiError {
    ApiError {
        kind: ErrorKind::RiskBlocked,
        code: None,
        message: msg.to_string(),
        verify_type: header_lookup(headers, "verifytype"),
        verify_uuid: header_lookup(headers, "verifyuuid"),
    }
}

pub fn classify_response(status: u16, body: &str, headers: &[(String, String)]) -> Result<Value, ApiError> {
    if status == 461 || status == 471 {
        return Err(risk_err(
            "触发风控验证码（HTTP 461/471）。切勿重发写请求；请用 App 扫码人工验证（risk-verify）或稍后冷却再试",
            headers,
        ));
    }
    let parsed: Option<Value> = serde_json::from_str(body).ok();
    if let Some(v) = &parsed {
        let code = v.get("code").and_then(|c| c.as_i64());
        if code == Some(-100) {
            return Err(ApiError {
                kind: ErrorKind::LoginExpired,
                code,
                message: "登录态已过期或未登录（code=-100），请重新执行 login send / login verify".to_string(),
                verify_type: None,
                verify_uuid: None,
            });
        }
        // §18.2：按码区分固定中文文案，绝不回显服务端 msg（300011 的「请稍后重启试试」属诱导重试措辞，
        // 上游 issue #877 有「仅浏览先收到警告、继续使用后被封 3 天」的真实案例）。
        let risk_msg = match code {
            Some(300011) => Some(
                "触发小红书账号异常风控预警（code 300011 Account abnormal）。这是账号级安全限制信号（App 内正常也可能被限制 Web 接口）；请立即停止所有自动化调用与重试，打开官方 App 查看系统通知，人工冷却或通过官方渠道处理，切勿换号绕封",
            ),
            Some(300013) => Some(
                "触发访问频次异常风控（code 300013）。请立即停止请求并长时间冷却（至少数十分钟以上），切勿立即重试",
            ),
            Some(300012 | 300015) => Some(
                "触发小红书 IP/签名风控拦截（code 300012/300015）。请停止请求并稍后重试",
            ),
            _ => None,
        };
        if let Some(msg) = risk_msg {
            return Err(risk_err(msg, headers).tap_code(code));
        }
        let success = v.get("success").and_then(|s| s.as_bool());
        let is_err_status = matches!(v.get("status").and_then(|s| s.as_str()), Some("error" | "fail" | "failed"));
        let failed = success == Some(false) || is_err_status || (code.is_some() && code != Some(0));
        if failed {
            let msg = v
                .get("msg")
                .and_then(|m| m.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| sanitize_error_text(&s.chars().take(200).collect::<String>()))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("业务请求失败（code={}）", code.unwrap_or(0)));
            return Err(ApiError {
                kind: ErrorKind::Business,
                code,
                message: msg,
                verify_type: header_lookup(headers, "verifytype"),
                verify_uuid: header_lookup(headers, "verifyuuid"),
            });
        }
    }
    if !(200..300).contains(&status) {
        let snippet = sanitize_error_text(&body.chars().take(200).collect::<String>());
        let message = if snippet.is_empty() {
            format!("HTTP {status} 请求失败")
        } else {
            format!("HTTP {status}: {snippet}")
        };
        return Err(ApiError {
            kind: ErrorKind::Business,
            code: None,
            message,
            verify_type: None,
            verify_uuid: None,
        });
    }
    match parsed {
        Some(v) => Ok(v),
        None => Err(ApiError {
            kind: ErrorKind::Business,
            code: None,
            message: "响应不是合法 JSON".to_string(),
            verify_type: None,
            verify_uuid: None,
        }),
    }
}

impl ApiError {
    fn tap_code(mut self, code: Option<i64>) -> Self {
        self.code = code;
        self
    }
}
