# `--json` 输出契约与 `CommandSpec` 跨章一致性审计调研（第 73 次自我迭代输入）

日期：2026-12-30  
对应 Spec 章节：新增第 75 章，就地修订 §20.1 表（`fetch` 补 `"json"`、新增缺失的 `pois` 整行）、§56.3（表解析提取规则）、§56.2/§7.2 第 52 项测试（help_text 纯净后缀规则）、§12.7/§21.5（`--compact` 7 键名单与外层数组键统一）、§66.3/§66.4（`--fields` 投影的列表键名定位）。

## 背景：从 npm/GitHub 代码包参考转向 Spec 内部自动交叉审计
- 本轮 GitHub REST API 匿名配额（60 次/小时）在前几轮检索中耗尽（`rate_limit` 实测 `remaining: 0`，需等待约 22 分钟至重置点 `1798628066`），本机 7890 代理未开、raw.githubusercontent.com 存在 DNS 污染（前序轮已实测确认）。
- 改用**不占 GitHub API 配额的 npm registry 官方直连**下载解包了两个新发现的包到 `C:/Users/13106/AppData/Local/Temp/npm-xhs-73/`：
  - `xhs-cli@1.4.2`（GitHub `joohw/xhs-cli`，Puppeteer 创作者工具）：`postValidate.js` 验证了「标题长度 ≤20、正文 10~1000 字、标签 ≤10 个且单个 ≤50 字、图片 1..18 张、上传前本地文件存在性与可读性检查」——其中图片数量/文件大小和文案长度我们 Spec §9/§16/§43 已做；它是浏览器填表路线，对我们的纯 API 工具借鉴有限，但其 `get_metrics` 对页面未返回指标的处理（关键词匹配不到直接 `findMetric` 回退字符串 `"0"`）恰好是一个**反面教材**：平台没返回的数据被硬填成 `"0"` 会让运营者误以为自己笔记零阅读/零涨粉，印证了我们 §74.2 `note-stats`「缺失指标一律输出 `null` 不填 0」设计的正确性。
  - `xhs-mcp@0.9.0`（GitHub `algovate/xhs-mcp` / `mafanding/xhs-mcp`）：文档明确写出 `CommentRejected`（平台明确拒绝）与 `CommentUnconfirmed`（发出后未确认）区分、双目标参数同时传入时 ID 必须一致否则报错、`--local` 本地会话文件状态检查（`present`/`missing`/`unreadable`）——经核对本仓库 Spec §14 已有 `UNCERTAIN_POST` 与 §36 `created_comment_id` 覆盖，且 MCP `status` 类工具不在严格 10 工具白名单内，不重复添加。
- 随后转向对本仓库 74 章巨型 Spec 做**脚本化跨章自动交叉审计**（直接读取当前磁盘 `D:/Atlas/Project/xhs-cli` 的 `src/cli_args.rs`、`src/cli.rs`、`src/main.rs`、`src/interact_api.rs` 与 Spec 全文做正则/集合比对），发现以下 6 个按 Spec 写代码**必然导致测试失败或全 null 错误输出**的真实冲突。

## 审计发现的 6 个硬伤（均附精确源码/Spec 行号证据）

### 硬伤 1：`fetch --note --json` 在 Spec 多处被测试/契约引用，但 `FETCH_SPEC` 根本没有 `"json"` 且源码无 stdout JSON 实现
- **Spec 正文/测试多处使用 `--json` 调 `fetch`**：
  - L474 测试明确写：`` `fetch --json` ``、`` `fetch --note <URL> --images --obsidian --json` ``（32 章 Obsidian 测试断言 stdout JSON 含 `obsidian_md`）；
  - L1769（§11.3）明确写「失败明细同步出现在 `fetch --note --json` 的 stdout JSON `warnings` 字段」；
  - L1774（§11.3）明确写风控时「`--json` 模式在 stdout 输出 `{"ok": false, "partial": true, "saved_dir": "<dir>", "error": "..."}`」；
  - L2098（§16.1）写「`fetch --note` / `fetch` 在 `--json` 中 `publish_time`、`last_update_time` 通过 `Note` 的 serde 自然输出」；
  - L3026（§32）写「`fetch --note --json --obsidian` 的 stdout JSON 中新增可选键 `obsidian_md`」。
- **但参数表与源码双双缺失**：
  - §20.1 定稿表 L2281 `FETCH_SPEC.bool_flags` 为 `["comments", "images", ... "summary"]`，**没有 `"json"`**！源码 `src/cli_args.rs` `FETCH_SPEC` 也只有 `["comments", "images"]`——而 Ruling-1/§56 要求未在 `bool_flags` 的 flag 一律由 `parse_args` 拒绝退出码 **2**（0 网络）。也就是说实现者只要按 §20.1 写 `FETCH_SPEC`，上述全部 `fetch ... --json` 测试在第一步参数解析就退 2 挂掉！
  - 源码 `src/cli.rs:444` 的 `pub struct FetchNoteOptions` 只有 5 个字段（`targets/token/comments/images/out_dir`），**没有 `json` 字段**，`src/main.rs:86` 是唯一一处 `FetchNoteOptions { ... }` 字面量构造点（仅 main.rs 1 处，无测试字面量构造点）。当前 `cmd_fetch_note` 只落盘 `note.json` 文件（`cli.rs:591-596` 写 `{"note":..., "comments":...}`），**从来不往 stdout 打印 JSON**。而 Spec 前文从没给 `fetch --note --json` 定义过完整的 stdout JSON 骨架（只散落提了 `warnings`、`obsidian_md`、`saved_dir` 几个键名）。
- **为何以前的扫描没抓到**：上一轮脚本扫描内联 `` `fetch ... --json` `` 时才第一次全量比对这些用法与 `bool_flags`，此前各章节作者都默认 `fetch` 有 `--json` 却忘了把它写进 `CommandSpec`。

### 硬伤 2：`POIS_SPEC` 整条漏在 §20.1 定稿表之外（孤儿常量）
- 第 62 章 L3545 用普通文本写了「同步…§20.1 定稿表（新增一行：`| pois（只读） | POIS_SPEC | ... |`）」，但**没有真正把这行加进 §20.1 Markdown 表格**（我们解析 §20.1 表全部 43 行验证，根本没有 `pois` 行；`POIS_SPEC` 是唯一一个声明了完整 `CommandSpec` 却不在表里的常量）。
- 后果：§56.2/§56.3 的「`CommandSpec` 常量 ↔ `COMMAND_USAGE_TABLE` 命令键」映射表测试若按 §20.1 表枚举，会漏掉 `pois`，或者手工补进映射表后 §20.3 的 `expected_arr` 数组（上一轮已补 `"pois"`）与表行不一致。

### 硬伤 3：§56.3 的表格解析正则说明「提取每行所有反引号命令标识」，会把参数名当命令名
- L1643 原文：「测试或生成脚本解析 §20.1 表格时按正则 `` /`([a-z-]+(?: [a-z-]+)?)`/ `` 提取每行**所有**反引号包裹的命令标识」。
- 若实现者照着写测试函数 `let names: Vec<_> = row.match_indices(regex)...` 对**整行字符串**匹配，第 3/4/5 列的参数数组（如 `` `["sort", "type", ...]` `` 内含 `` `"sort"` `` 或 `` `"id"` `` 单参数反引号，第 1 列 `comment`（写，含 `` `--text-file` ``）里的参数名）会混入匹配（尤其 `` `json` ``、`` `yes` `` 等单 flag 写法在正文其它行比比皆是）。
- 正确做法：**必须先按 `|` 切分只取第 2 段（第 1 列单元格 `cells[1]`）**，再用 `` /`([a-z][a-z0-9-]*(?: [a-z][a-z0-9-]*)?)`/ `` 在该单元格内提取反引号命令名；同时把第 1 列单元格内嵌的参数名反引号（如 `` `comment`（写，含 `--text-file`） `` 里的 `` `--text-file` ``，`` `login` / `login qr` `` 里的子命令空格写法单独说明）规范化，避免任何歧义。

### 硬伤 4：§56.2「help_text 所有 `--xxx` 与 SPEC 集合双向相等」会被解释性文字里的参数示例误伤
- L1638 规定：`help_text` 中所有形如 `--[a-z0-9-]+` 的标识符集合必须与 `spec` 三个 flag 数组并集**完全相等（多写也不行）**。同时 L1638 前半句又说「允许 `--text-file` 等后写补充说明在字符串尾部或正文中出现」——前后半句自相矛盾！（如果 `--text-file` 已在 SPEC 内则不用「允许额外出现」；如果不在 SPEC 内，后半句又禁止它出现。）
- 更现实的雷：在 `help_text` 的解释文字里写「与 `--format` 互斥」「可配合 `--json` 使用」这类人类自然说明，一旦某个命令 SPEC 里没有 `--format` 或没开 `--json`（如 `edit` 没有 `--format`、`comments` 没有 `--compact`），测试立即断言失败。
- 收口原则：`COMMAND_USAGE_TABLE` 的每个 `help_text` 的 flag 展示部分**唯一由 `spec_usage_suffix(spec)` 生成**，固定中文说明文字里**不写任何其它 `--xxx` flag 名**（跨参数关系用中文描述，如「与导出格式参数互斥」，全局 `--proxy`/`--account` 说明统一放在顶层帮助的全局参数小节，不进单命令 `help_text`）。这样双向 `BTreeSet` 相等断言 100% 稳定成立、永不误报。

### 硬伤 5：`--compact` 的 7 个字段名单在 Spec 里出现两套互相矛盾的定义
- §12.7 L1903（主定义，且 §7.2 L336 测试断言「`items[0]` 恰含 7 个指定键（含非空 `share`）」）定稿为：**`{"id","share","title","user","liked","collected","type"}`**（外层信封键不变，`items` 数组保留）。
- §21.5 L2375 却写成：**`rank/id/title/user/liked/comments/share`**（把 `collected`/`type` 换成 `rank`/`comments`），而 §66.3 L3822 又跟着写「精简后的 `items[i]`」7 字段并漏了与 L2375 名单的冲突。
- 两套名单对 `search --compact` 直接冲突（一个含 `collected`/`type`，一个含 `rank`/`comments`），测试若按 §12.7 断言 7 键而实现按 §21.5 写就会失败。以 §12.7 原始 7 键字面量 `{id,share,title,user,liked,collected,type}` 为唯一定稿，并把 `--compact` 支持的所有命令（`search`、`user --notes`、`my-likes`、`my-favs`、`feed`、`board-notes`）的 stdout JSON 顶层数组键统一固定为 **`"items"`**（外层元数据键如 `next_cursor`/`has_more` 保留在 `items` 之外不动）。

### 硬伤 6：`--fields`（第 66 章）投影算法硬编码只认顶层 `"items"` 数组，遇到 `comments` 顶层键为 `"comments"` 直接输出全 `null`
- 实证：`comments --json` 的顶层数组键在 §37.5 L868 测试中明确断言为 **`stdout JSON 的 comments 数组`**（含 `server_returned`/`client_truncated`/`has_more`/`next_cursor` 等外层同级元数据），键名是 **`"comments"` 而不是 `"items"`**！而 `topics --json` 在 §25.2 明确是 `"items"`；`user <id>` 默认资料模式没有列表数组（是单个资料对象）。
- 按 §66.4 `project_stdout_json` 三分支逻辑：当顶层对象没有 `"items"` 键（如 `{"ok":true,"comments":[...],...}`）时会落入**分支 3「对整个顶层对象执行 `project_obj`」**——用户跑 `comments 123 --token T --fields id,content` 得到的 stdout 会变成 **`{"ok":true,"id":null,"content":null}`**！真正的评论数组整个丢了，用户只拿到两个 null，还白白消耗了一次平台评论接口请求（可能触发限流）！
- 修复方案：给 `project_stdout_json` 增加显式参数 `list_key: Option<&str>`（签名为 `pub fn project_stdout_json(value: &Value, paths: &[Vec<String>], list_key: Option<&str>) -> Value`），调用方按「命令 + 子模式」查静态表传入真实列表键名：
  - 顶层是数组 → 原样返回数组元素投影结果（保留裸数组形态）；
  - 传入 `list_key = Some(k)` 且顶层对象 `v.get(k)` 为数组 → **仅投影该键下的数组元素，外层其它键原样保留、键名 `k` 不变**（`comments` 投影后仍是 `{"ok":true,"comments":[{...}],"has_more":true,...}`）；
  - 传入 `list_key = Some(k)` 但顶层对象不含该数组键 → 若 `list_key` 子模式可能是对象而非列表（如 `user` 默认资料模式）回退到顶层对象投影（强制保留 `ok` 键）；若预期一定是列表但结构异常缺失该键，为避免静默输出一堆 null 误导，原样返回 `value.clone()` 不动外层结构（宁可不裁也不能把数据裁成 null 垃圾！）。
  - 新增 9 个白名单命令的子模式列表键名映射表一次性定死（见第 75 章），并给 `sub-comments`、`my-likes`、`my-favs`、`search-users`、`user --fans`/`--following` 补定原生 `--json` 顶层对象信封数组键名（消除此前「没说 JSON 顶层键叫什么」的模糊地带，与 MCP 已有工具返回保持一致且所有键只增不改）。