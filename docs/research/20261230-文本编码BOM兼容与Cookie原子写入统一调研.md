# 输入文本编码兼容（BOM/UTF-16LE）、Cookie 原子写入统一与解压层源码核实调研

- 日期：2026-12-30
- 所属任务：xhs-cli 全方位优化 Spec 自我迭代（第 15 次自我迭代，对应 Spec v14 → v15 第 19 章）
- 检索词：`PowerShell 5.1 redirect > UTF-16LE BOM utf8NoBom default encoding`、`rust read file strip utf-8 BOM UTF-16LE decode`、`reqwest manual Accept-Encoding header disables decompression`、`wreq 0.16.5 decoder.rs`
- 一手证据来源：
  - PowerShell 5.1 默认编码行为（PowerShell 社区与微软文档对照整理）：Windows PowerShell 5.1 的 `>` / `Out-File` 默认输出 **UTF-16LE 带 BOM（`FF FE`）**，而 `Set-Content` 默认输出 **系统 ANSI（中文 Windows 即 GBK）**；PowerShell 7（pwsh）才默认 UTF-8 无 BOM。参考：[PowerShell 5.1 vs 7 编码差异](https://powershellgenie.com/powershell-51-vs-7)、[Out-File writes UTF-16 案例](https://lidge-jun.github.io/fuck-powershell/cases/encoding/oss-outfile-bom)。
  - `0x676e67/wreq` 自动解压中间件源码（直接读取本机 Cargo registry 缓存 `wreq-0.16.5/src/client/layer/decoder.rs` 与 `tower-http-0.6.11/src/decompression/{service,future,mod}.rs` 原文核实，比抓网页更准）：
    1. `wreq` 的 `DecompressionLayer` 底层就是 `tower-http` 的 `decompression::Decompression`（用 `.no_br().no_deflate().no_gzip().no_zstd()` 清零后按客户端 feature 开关重新 `.gzip(accept.gzip)` 等启用），**不因为请求头里手动写了 `Accept-Encoding` 就关闭解压**（请求头 `Accept-Encoding` 只是 tower-http 在缺头时用来通告服务端的支持格式；响应侧解压只看 `AcceptEncoding` 配置项和响应的 `Content-Encoding`）。因此 `src/http.rs` 现有的解压机制本身是正常工作的，不需要为此乱改客户端配置。
    2. `tower-http` 解压响应头时（`future.rs:52-75`）按精确字节匹配 `b"gzip"`/`b"deflate"`/`b"br"`/`b"zstd"`（大小写敏感），解压成功后**自动移除 `content-encoding` 和 `content-length` 头**；若遇到多编码链（如 `br, gzip`）或大小写不同（如 `GZIP`），`tower-http` 不匹配而原样返回压缩字节并保留 `content-encoding` 头——我们 `src/http.rs:207` 检测到 `content-encoding` 非 `identity` 时明确报错（不会把压缩二进制误当 JSON 解析），这个保护是对的。
    3. **解压后的 `Content-Length` 不可信**：当 `tower-http` 成功解压后 `content-length` 已被移除，因此 §17 章的体积上限**必须主要依赖流式 chunk 累计字节数（防解压炸弹，即压缩包小、解压后巨大）**，不能依赖 `Content-Length` 预检作为唯一防线（第 17 章已写双保险，此处予以再次确认背书）。

## 二、本地 Cookie 读取/导入与落盘代码的三个真 bug（源码行号实证）

### 1. `cmd_import_cookie`（`src/main.rs:702-738`）非原子直写、无备份、吞编码错误
- 第 705-707 行：从 `stdin` 读 Cookie 使用 `read_to_string(&mut s).ok().map(...)`：一旦管道传入 UTF-16LE（例如 PowerShell 5.1 中 `Get-Content cookies.txt | xhs-cli login import-cookie`，PS 5.1 管道给原生进程默认按 UTF-16LE 或控制台编码编码字节流）或含 GBK 字符的字节流，`read_to_string` 返回 `Err(InvalidData)`，`.ok()` **把编码错误静默吞成 `None`**，随后报「cookie 中必须包含 a1= 字段」，用户完全不知道真实原因是编码不支持。
- 第 714-720 行：直接 `ck.split(';')` 解析。如果管道给的是 UTF-16LE 但 `read_to_string` 居然读进来了带不可见 BOM `\u{FEFF}` 的文本，第一个 cookie 名字会变成 `"\u{FEFF}a1"`（`a1=` 包含检查因为 `FEFF` 在 `a` 前、含 `a1=` 子串会漏过首键检查？——`FEFFa1=xxx` 确实包含子串 `"a1="`！结果拆出来第一个键名是 `"\u{FEFF}a1"`，写进 `cookies.json` 后 `find_cookie(cookies, "a1")` **找不到 a1**，运行时 `build_session` 报「cookies 里缺 a1」！）。这是一个真实可复现的隐形字符 bug。
- 第 728 行：`std::fs::write(&home.cookie, wrapped)` 直接覆盖写 `cookies.json`，**无 `.tmp` + rename 原子替换，也无 `cookies.json.bak` 备份**，违反 Spec §9.2 和 §13 章定下的 Cookie 持久化安全规则。
- 第 721 行：`read_cookies(&home.cookie).unwrap_or_default()` 若原文件损坏直接静默清空既有 Cookie 后覆盖，无警告。

### 2. 短信登录保存 Cookie（`src/login.rs:1124-1130`）同样非原子直写、且可能混入游客态旧 Cookie
- 第 1110-1125 行：在 `ctx.session`（发起登录时的会话对象）上原地 `cookie_remove("web_session")` + `cookie_set("web_session", &new_session)`，然后 `cookie_pairs_from_session(&ctx.session)` **把 `ctx.session` 里的所有 Cookie（包括登录前游客态残留字段）原样序列化**写盘。
- 第 1129 行：`std::fs::write(&paths.cookie, text)` 直接覆盖写，无备份、非原子！
- 对比 Spec §4.1 为扫码登录制定的严格规则（「用 `build_session_from_cookies` 重建干净 Session、写盘前校验 `guest==false`、不回填旧身份 Cookie、先备份再原子 rename」）：短信登录路径只做了 `get_user_info()` 校验 `guest==false`，但**落盘方式与 Cookie 清理没对齐同一条安全原子写通道**。短信登录和扫码登录都属于正式登录，应该共用同一套「白名单保留必要会话 Cookie + 双槽备份 + 原子替换」落盘函数。注意保护 `tests/review2_fixes_test.rs:67-83`：该测试要求 `import-cookie` 传入部分 Cookie（如只传 `a1`）时**必须保留已有的 `web_session`**——所以 `import-cookie`（局部更新）与「完整新登录」（全量替换防旧身份残留）的合并策略不同，必须区分处理！

### 3. `read_cookies`（`src/config.rs:43-45`）与 `read_pending`（`src/login.rs:95-98`）不剥 UTF-8 BOM
- `read_cookies` 和 `read_pending` 直接 `std::fs::read_to_string` 后 `serde_json::from_str(&text)`。当用户用 Windows 记事本「另存为」并选了「UTF-8」（Windows 10/11 记事本「UTF-8」选项历史上会加 BOM `EF BB BF`，或用户勾选了带 BOM）编辑 `cookies.json` 后，`serde_json::from_str` 遇到文件首字符 `\u{FEFF}` 直接报 `expected value at line 1 column 1`（serde_json 不容忍 BOM），而用户肉眼看文件明明是完美 JSON，极难排查！
- `pending.json`（短信登录 pending 状态）由程序自己写不会带 BOM，但统一走剥 BOM 读取函数更稳妥、零副作用。