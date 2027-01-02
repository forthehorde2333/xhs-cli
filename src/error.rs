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

/// 该退出码是否属于「风控（5）/ 登录失效或未登录（3）」——须立即中止、不可降级忽略的类别。
pub fn is_risk_or_login_code(code: i32) -> bool {
    code == 5 || code == 3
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
    let tags = ["signature", "securitytoken", "accesskeyid", "sessiontoken", "credential"];
    let lower_all = raw.to_ascii_lowercase();
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut pos = 0usize;
    while pos < raw.len() {
        let mut found: Option<(usize, usize, usize, bool)> = None; // (content_start, content_end, close_end, has_close_tag)
        let mut cursor = pos;
        while let Some(lt_rel) = raw[cursor..].find('<') {
            let lt = cursor + lt_rel;
            let name_start = lt + 1;
            if name_start >= bytes.len() || !bytes[name_start].is_ascii_alphabetic() {
                cursor = name_start.min(bytes.len());
                continue;
            }
            // 字节安全定位标签名结尾：char_indices 返回相对字节偏移，
            // 避免把字符计数当成字节下标（全角空格 U+3000/NBSP U+00A0 会切在非 char 边界）。
            let after_name = raw[name_start..]
                .char_indices()
                .find(|&(_, c)| c.is_whitespace() || c == '>')
                .map(|(d, _)| name_start + d)
                .unwrap_or(raw.len());
            let tag_name = raw[name_start..after_name].to_ascii_lowercase();
            let local = tag_name.rsplit(':').next().unwrap_or("");
            if !tags.contains(&local) {
                // after_name 已是合法 char 边界且 <= raw.len()；不得 +1，
                // 否则短尾部（如 "a<b"）会越界或在多字节字符中间切片 panic。
                cursor = after_name;
                continue;
            }
            // 扫描开标签结束 '>'：允许任意属性，忽略单双引号内部的 '>'
            let mut gt = after_name;
            let mut quote_byte: u8 = 0;
            while gt < bytes.len() {
                let b = bytes[gt];
                if quote_byte != 0 {
                    if b == quote_byte {
                        quote_byte = 0;
                    }
                } else if b == b'"' || b == b'\'' {
                    quote_byte = b;
                } else if b == b'>' {
                    break;
                }
                gt += 1;
            }
            if gt >= bytes.len() || bytes[gt] != b'>' {
                break;
            }
            // 自闭合标签无正文
            let prev_non_ws = (after_name..gt).rev().find(|&idx| !bytes[idx].is_ascii_whitespace());
            if prev_non_ws.map(|idx| bytes[idx] == b'/').unwrap_or(false) {
                cursor = gt + 1;
                continue;
            }
            let content_start = gt + 1;
            let close_tag = format!("</{tag_name}>");
            if let Some(close_rel) = lower_all[content_start..].find(&close_tag) {
                let close_start = content_start + close_rel;
                found = Some((content_start, close_start, close_start + close_tag.len(), true));
            } else {
                // 未闭合到 EOF：正文全部打码，不留残余明文
                found = Some((content_start, bytes.len(), bytes.len(), false));
            }
            break;
        }
        match found {
            Some((content_start, content_end, close_end, has_close_tag)) => {
                out.push_str(&raw[pos..content_start]);
                out.push_str("***");
                if has_close_tag {
                    out.push_str(&raw[content_end..close_end]);
                }
                pos = close_end;
            }
            None => {
                out.push_str(&raw[pos..]);
                break;
            }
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

/// 检测 chars[pos..] 是否像下一个 JSON 键的起点（如 ,"code": 或 ,\"code\":），用于未闭合值止损。
fn is_next_json_key_boundary(chars: &[char], pos: usize) -> bool {
    let n = chars.len();
    if pos >= n || chars[pos] != ',' {
        return false;
    }
    let bs_c = char::from(92);
    let mut k = pos + 1;
    while k < n && (chars[k].is_whitespace() || chars[k] == bs_c) {
        k += 1;
    }
    if k >= n || chars[k] != '"' {
        return false;
    }
    k += 1;
    let key_start = k;
    while k < n && chars[k] != '"' {
        k += 1;
    }
    if k == key_start || k >= n {
        return false;
    }
    k += 1;
    while k < n && (chars[k].is_whitespace() || chars[k] == bs_c) {
        k += 1;
    }
    k < n && chars[k] == ':'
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
        // 转义引号起始：\"...\"，闭合符前连续反斜杠按奇偶判定（\\ 对跳过，奇数个反斜杠时末位构成 \" 闭合）
        if p + 1 < n && chars[p] == bs_c && chars[p + 1] == '"' {
            out.push(bs_c);
            out.push('"');
            out.push_str("***");
            let mut k = p + 2;
            let mut closed = false;
            while k < n {
                if is_next_json_key_boundary(&chars, k) {
                    // 未闭合秘密在下一个 JSON 键前止损，不吞后续非敏感字段
                    out.push(bs_c);
                    out.push('"');
                    i = k;
                    closed = true;
                    break;
                }
                if chars[k] == bs_c {
                    let mut run = 0usize;
                    while k + run < n && chars[k + run] == bs_c {
                        run += 1;
                    }
                    if k + run < n && chars[k + run] == '"' {
                        if run % 2 == 1 {
                            out.push(bs_c);
                            out.push('"');
                            i = k + run + 1;
                            closed = true;
                            break;
                        }
                        // 偶数个反斜杠为完整 \\ 对，后面的裸引号不属于 \" 闭合符
                        k += run + 1;
                    } else {
                        k += run;
                    }
                } else {
                    k += 1;
                }
            }
            if !closed {
                i = n;
            }
            continue;
        }
        // 普通引号起始
        if p < n && chars[p] == '"' {
            out.push('"');
            out.push_str("***");
            let mut k = p + 1;
            let mut closed = false;
            while k < n {
                if is_next_json_key_boundary(&chars, k) {
                    out.push('"');
                    i = k;
                    closed = true;
                    break;
                }
                if chars[k] == bs_c && k + 1 < n {
                    k += 2;
                } else if chars[k] == '"' {
                    out.push('"');
                    i = k + 1;
                    closed = true;
                    break;
                } else {
                    k += 1;
                }
            }
            if !closed {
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
