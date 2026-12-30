# Cookie 作用域精确匹配与签名-Cookie 同源一致性调研（2026-12-30）

## 1. 核查动机与本地源码证据
小红书 Web 接口横跨 `edith.xiaohongshu.com`、`so.xiaohongshu.com`（搜索路由 `base_origin` 特殊分流）、`creator.xiaohongshu.com`（capa）与 `www.xiaohongshu.com`（扫码导航）。Cookie 若在 host 表与共享表之间归属不一致，或签名取 `a1` 与请求实际发出的 Cookie 头里的 `a1` 不一致，会直接引发 `300011`/`461` 风控或「扫码登录后设备环境跳变」。

本地源码核查（`src/session.rs`、`src/headers.rs`、`src/http.rs`、`src/login.rs`）：
1. **签名用 `a1` 与 wire `Cookie` 头理论上可能分离**：
   - `src/headers.rs:276` 先调 `a1_of(session)`（`headers.rs:214-222` 只查 `session.cookies` 共享表）计算 `x_s` 与 `x_s_common`；
   - 到第 333-334 行才生成 wire Cookie 头：`let host = host_of(api); let cookie = cookie_header(&session.host_cookie_list(&host, &session.cookie_map()));`。`host_cookie_list` 的语义是 host 表覆盖共享表同名项。一旦 host 表中存在 `a1`（比如外部直接构造 `Session` 或测试污染），签名用共享表 `a1` 而发送 host 表 `a1`，两者不同。此外 `a1` 在整个 Cookie 头中也应只出现一次（RFC 6265 不允许客户端对同名 Cookie 重复发送产生歧义）。
2. **发送时查 host 的 key 与合并响应时存 host 的 key 不一致（含端口/override 场景）**：
   - 发送侧 `headers.rs:333` `host_of(api)`：当 `api` 是相对路径（如 `/api/sns/web/v1/search/notes`）时走 `base_origin(api)` 得到生产域名 `so.xiaohongshu.com`；
   - 合并侧 `http.rs:268/331/391`：`merge_response_cookies(session, &raw.set_cookies, &host_of(&url))`，这里的 `url` 是 `full_url(api)` 或 `creator_request_url(api)`。若设置了 `XHS_EDITH_BASE_URL_OVERRIDE=http://127.0.0.1:12345`（本地测试或自建反向代理），`host_of(&url)` 返回 `127.0.0.1:12345`（**带端口**）；而 `session.rs:45` 的 `normalize_host` 只做 `trim + to_ascii_lowercase + 去前导点`，**不去端口**。于是 `acw_tc` 被存进键 `"127.0.0.1:12345"`，下一次请求发送侧查的是 `"edith.xiaohongshu.com"`，host-only Cookie 永远取不到。对于 `creator` 接口（`creator_request_url` 走 `creator.xiaohongshu.com`），签名侧 `host_of(api)` 走 `base_origin("/web_api/sns/capa/...")` 是否为 `creator.xiaohongshu.com` 取决于 `base_origin` 映射，两侧 host 字符串也未强制保证同源。
3. **`login.rs` 私有 Cookie 增删函数不维护两表不相交不变量**：`login.rs:288-301` 的 `cookie_set` 与 `cookie_remove` 只修改 `session.cookies`，不清 `session.host_cookies` 中的同名项。而 `session.rs:161-196` 的 `merge_response_cookies` 明确维护「普通 cookie 入共享表并从所有 host 表移除同名项」。目前 host 表只有 `acw_tc` 所以未触发，但一旦 `web_session` 等进入 host 表（例如 `LoginCtx` 调用 `merge_response_cookies` 时用户自定义），删旧写新后会残留旧值。
4. **已核实正确/由测试锁死不改的部分**：
   - `src/config.rs:73` `cookie_header` 与 `Session::host_cookie_list`（`session.rs:142-155`）的共享在前、host 覆盖同名、host 项追加在末尾的顺序已被 `tests/headers_test.rs:198-209`（`host_cookie_appended_after_shared`）与 `tests/session_cookies_test.rs:193,210` 精确字符串锁定，**签名与合并顺序一字不改**。默认无重名 `a1` 时 `cookie` 头字符串保持原样。
   - `merge_response_cookies` 删除分支（`value` 为空）会从共享表与**所有 host 表**删除同名项，已被 `session_cookies_test.rs:96` `merge_response_cookies_deletes_from_session_and_all_hosts_without_writing_disk` 明确锁死，**不改为只删单 host**。
   - `acw_tc` 写入只入对应 host 表并删共享表项（`session.rs:171-181`），不删其他 host 表的 `acw_tc`，因此 `edith` 与 `so` 两个子域各自的 `acw_tc` 在运行期内存中天然可以共存。`build_session` 从磁盘 `cookies.json` 加载时把扁平 `acw_tc` 归入 `DEFAULT_HOST=edith.xiaohongshu.com` 被 `headers_test.rs:313-314` 锁定，保持不动。
   - `wreq` 未开启 `cookie_store` feature（`Cargo.toml` 只开 `gzip, brotli, zstd, deflate`），因此 `wreq` 不会背着程序自动拼第二条 `Cookie` 头，发送的就是 `headers` 里显式给的 `cookie` 值。
   - `parse_set_cookies`（`http.rs:121-145`）对 `Max-Age=0` 的大小写与空格容错已被 `session_cookies_test.rs:62-93` 锁定；当前对 name 含控制字符、空白、分号以及 value 含 CR/LF 的畸形头没有拒绝保护（若 value 含 `
` 且非空会原样存入并在下次组 `Cookie` 头时触发非法 HeaderValue 报错或 CRLF 注入风险）。

## 2. 外部依据
- **RFC 6265（HTTP State Management Mechanism，IETF）**：https://www.rfc-editor.org/rfc/rfc6265.html —— §5.3 Set-Cookie 语法规定 cookie-name 为 token（不含分隔符、控制字符与空白），cookie-value 不允许 DQUOTE/逗号/分号/反斜杠及控制字符；Cookie 头按 `cookie-pair *( ";" SP cookie-pair )` 序列化，同名 Cookie 多义性应避免。
- **百趣云《小红书扫码登录：二维码生成到轮询确认的全链路》**：https://www.teawhites.cn/index.php/%E9%80%86%E5%90%91%E5%BC%80%E5%8F%91/100.html —— 明确总结小红书设备标识 `a1` 的连续性原则：“后续 create/status/激活全部复用同一个 `a1`，登录成功后 `a1` 不变，变的只是 `web_session`；`a1` 中途变化会导致设备环境跳变，确认后种的 `web_session` 直接进高风险名单”。这印证了「签名 `a1`、wire Cookie `a1`、登录流程缓存 `a1` 三者严格同一」的重要性。

## 3. 定稿修复方向（写入 Spec v57 第 59 章）
1. 签名与发送同源：`signed_request_params` 在开头先算 `host` 与 `cookie_pairs = session.host_cookie_list(&host, &session.cookie_map())`，签名 `a1` 从 `cookie_pairs`（实际要发送的 Cookie 对）中取第一个非空值（找不到回退共享表查法保持原报错 `"cookies 里缺 a1"`），最后用 `cookie_header(&cookie_pairs)` 生成 `cookie` 头；保证 `cookie` 头内无重名（在 `host_cookie_list` 不动的前提下，`signed_request_params` 内部组装 `cookie` 头前对 `cookie_pairs` 做一次保序去重——仅当共享表自身含重复名时才去重，默认共享表本就唯一所以默认输出逐字不变）。
2. 统一 host 规范化键（去端口、去前导点、小写、IPv6 括号兼容）：升级 `session::normalize_host` 为 `pub fn normalize_host_key(host: &str) -> String`（原私有 `normalize_host` 调它），`host_cookie_list` 与 `merge_response_cookies` 内部继续用它。`headers.rs` 新增 `pub fn effective_request_host(api: &str) -> String`：优先 `api` 自身完整 URL，其次 `crate::http::full_url(api)`，再取其 authority 并调 `normalize_host_key`；`signed_request_params` 第 333 行改用 `effective_request_host(api)`（对默认无 override 的相对路径，结果与原 `host_of(api)` 完全一致，`headers_test.rs` 全部保持通过）。`creator` 请求（`send_creator_typed`）在生成签名头后、发请求前，用 `creator_request_url(api)` 的真实 host 重算 `host_cookie_list` 更新 `"cookie"` 头（`x-s` 只签 `a1` 不签整条 cookie，只要列表里 `a1` 与 `a1_of` 一致签名不变；为防极端 host 覆盖 `a1` 情况，`creator_request_url` 的目标 host 也传入 `signed_request_params` 的内部统一入口 `signed_request_params_for_host` 或保证 `effective_request_host` 对 capa 路径与 `creator_request_url` 返回同一域名）。
3. `login.rs` `cookie_set`/`cookie_remove` 同步清理 `session.host_cookies` 同名项，维护两表不相交不变量。
4. `parse_set_cookies` 对畸形 name（含控制字符/空白/`;`/`,`/`=` 或长度 > 256）与含 CR/LF/NUL 的 value 整条跳过忽略（不当作删除、不写入会话），既有 6 组测试断言全部保持不变。
