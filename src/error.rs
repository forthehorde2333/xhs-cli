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

fn redact_xml_secret_tags(raw: &str) -> String {
    let tags = ["signature", "securitytoken", "accesskeyid", "sessiontoken"];
    let lower_all = raw.to_ascii_lowercase();
    let mut out = String::with_capacity(raw.len());
    let mut pos = 0usize;
    while pos < raw.len() {
        let mut found: Option<(usize, usize, usize)> = None; // (content_start, content_end, close_end)
        let mut cursor = pos;
        while let Some(lt_rel) = raw[cursor..].find('<') {
            let lt = cursor + lt_rel;
            let name_start = lt + 1;
            if name_start >= raw.len() || !raw.as_bytes()[name_start].is_ascii_alphabetic() {
                cursor = name_start.min(raw.len());
                continue;
            }
            let after_name = raw[name_start..].find(|c: char| c.is_whitespace() || c == '>')
                .map(|d| name_start + d).unwrap_or(raw.len());
            if raw.as_bytes().get(after_name) != Some(&b'>') { cursor = after_name; continue; }
            let tag_name = raw[name_start..after_name].to_ascii_lowercase();
            let local = tag_name.rsplit(':').next().unwrap_or("");
            if tags.contains(&local) {
                let close_tag = format!("</{tag_name}>");
                if let Some(close_rel) = lower_all[after_name + 1..].find(&close_tag) {
                    let close_start = after_name + 1 + close_rel;
                    found = Some((after_name + 1, close_start, close_start + close_tag.len()));
                    break;
                }
            }
            cursor = after_name + 1;
        }
        match found {
            Some((content_start, content_end, close_end)) => {
                out.push_str(&raw[pos..content_start]);
                out.push_str("***");
                out.push_str(&raw[content_end..close_end]);
                pos = close_end;
            }
            None => { out.push_str(&raw[pos..]); break; }
        }
    }
    out
}

/// 脱敏并清洗错误文本：XML 凭证脱敏 → 键值脱敏 → 单行净化 → 去首尾空白。
pub fn sanitize_error_text(raw: &str) -> String {
    let xml_clean = redact_xml_secret_tags(raw);
    let secret_clean = redact_sensitive_values(&xml_clean);
    let line_clean = crate::sanitize::sanitize_single_line(&secret_clean);
    line_clean.trim().to_string()
}

fn is_val_term(c: char) -> bool {
    c.is_whitespace()
        || matches!(c, ',' | ';' | '}' | ']' | '"' | '<' | '>' | '&')
        || c == char::from(92)
        || c == char::from(39)
}

/// 将敏感键对应的 value 替换为 ***，保留键名与分隔符结构。
fn redact_sensitive_values(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let n = chars.len();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    let bs_c = char::from(92);
    while i < n {
        // 每轮先尝试匹配敏感键得到 after_sep（键 + 分隔符 + 分隔符后空白区间末尾）
        let after_sep: Option<usize> = if chars[i] == '"' {
            let mut ke = i + 1;
            while ke < n && chars[ke] != '"' {
                ke += 1;
            }
            if ke < n {
                let key: String = chars[i + 1..ke]
                    .iter()
                    .collect::<String>()
                    .trim_matches(|c: char| c == bs_c || c.is_whitespace())
                    .to_ascii_lowercase();
                if is_sensitive_key(&key) {
                    let mut p = ke + 1;
                    while p < n && (chars[p] == bs_c || chars[p].is_whitespace()) {
                        p += 1;
                    }
                    if p < n && (chars[p] == ':' || chars[p] == '=') {
                        p += 1;
                        while p < n && chars[p].is_whitespace() {
                            p += 1;
                        }
                        Some(p)
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            let prev_ok = i == 0 || !(chars[i - 1].is_ascii_alphanumeric() || chars[i - 1] == '_');
            let mut j = i;
            while j < n && (chars[j].is_ascii_alphanumeric() || chars[j] == '_') {
                j += 1;
            }
            if prev_ok && j > i {
                let key: String = chars[i..j].iter().collect::<String>().to_ascii_lowercase();
                if is_sensitive_key(&key) {
                    let mut p = j;
                    while p < n && chars[p].is_whitespace() {
                        p += 1;
                    }
                    if p < n && (chars[p] == ':' || chars[p] == '=') {
                        p += 1;
                        while p < n && chars[p].is_whitespace() {
                            p += 1;
                        }
                        Some(p)
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            }
        };

        let Some(after_sep) = after_sep else {
            out.push(chars[i]);
            i += 1;
            continue;
        };

        out.extend(chars[i..after_sep].iter());
        let p = after_sep;
        // 转义引号起始
        if p + 1 < n && chars[p] == bs_c && chars[p + 1] == '"' {
            out.push(bs_c);
            out.push('"');
            out.push_str("***");
            let mut k = p + 2;
            while k + 1 < n {
                if chars[k] == bs_c && chars[k + 1] == '"' {
                    break;
                }
                k += 1;
            }
            if k + 1 < n {
                out.push(bs_c);
                out.push('"');
                i = k + 2;
            } else {
                i = n;
            }
            continue;
        }
        // 普通引号起始
        if p < n && chars[p] == '"' {
            out.push('"');
            out.push_str("***");
            let mut k = p + 1;
            while k < n {
                if chars[k] == bs_c && k + 1 < n {
                    k += 2;
                } else if chars[k] == '"' {
                    break;
                } else {
                    k += 1;
                }
            }
            if k < n {
                out.push('"');
                i = k + 1;
            } else {
                i = n;
            }
            continue;
        }
        // 裸值
        let mut k = p;
        while k < n && !is_val_term(chars[k]) {
            k += 1;
        }
        if k > p {
            out.push_str("***");
            i = k;
        } else {
            if p < n {
                out.push(chars[p]);
            }
            i = if p < n { p + 1 } else { n };
        }
    }
    out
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
                .map(|s| sanitize_error_text(s).chars().take(200).collect::<String>())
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
        let snippet: String = sanitize_error_text(body).chars().take(200).collect();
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
