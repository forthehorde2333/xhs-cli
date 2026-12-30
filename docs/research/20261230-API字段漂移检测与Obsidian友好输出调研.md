# API 字段漂移静默空数据防线与 Obsidian 友好输出调研

- 日期：2026-12-30
- 所属任务：xhs-cli Spec 自我迭代（第 29 次，Spec v28 → v29 第 32 章）
- 检索词：
  - `crawler "schema drift" OR "silent empty" field validation health check API response contract github python rust`
  - `obsidian plugin xiaohongshu import markdown frontmatter image tag github stars`
  - `"xhs2obsidian" frontmatter image embed tags template github`
- 参考链接：
  - `jsxd3v/api-qovrix`（契约漂移可用性理念：API 返回 200 OK 但字段重命名、数字变字符串、值变 null 时普通监控全绿而客户端已坏）：https://github.com/jsxd3v/api-qovrix
  - Automated Contract Testing: How to Detect API Drift Before It Reaches Production（https://instatunnel.wordpress.com/2026/04/13/automated-contract-testing-how-to-detect-api-drift-before-it-reaches-production）
  - `ytf606/xhs2obsidian`（Obsidian 小红书同步插件：同步收藏/点赞/关键词搜索为 Markdown，图片/视频本地下载离线可查，写入 frontmatter 元数据与标签）：https://github.com/ytf606/xhs2obsidian

## 本地源码核查与测试约束验证

1. **三处真实字段漂移误判路径（源码行号已核实）**：
   - `src/api/feed.rs:108-112`：`map_note` 在 `note_card` 缺失时 `.unwrap_or(first)` 把外层对象当卡片。如果外层对象非空（如 `{"id":"...","model_type":"note"}`）但 `title`/`desc`/`image_list`/`interact_info` 全无，会产出几乎全空 `Note` 并退出码 0；若 `items` 键消失（位移到别的键名）则返回 `None`，报模糊「空 note_card」。
   - `src/api/search.rs:28-46`：`map_search_items` 在 `data.items` 缺失时返回 `vec![]`，`note_card` 缺失则 `id`/标题等解析为空，经 §5.3 过滤后变成零结果（退码 4），并触发 §5.5 的 `suggests` 联想词额外请求。
2. **不误判「用户正文真为空」的判定方法**：
   - 必须区分「键值是空字符串/0」和「键名本身不存在」：前者是合法业务数据，后者才是漂移信号。故用 `card.contains_key("title")` 检查 4 个核心键名 `["title", "desc", "image_list", "interact_info"]` 是否至少存在 1 个。
   - 已核实全部测试 fixture（`api_test.rs:56,144,208,256` 以及 `:299-307` 随机属性测试）的 `note_card` 都至少包含 `"title"` 键，因此新增的漂移拦截在 `get_note_typed` / `search_notes_page_typed` 外层执行，100% 不会触发到现有测试，且 `map_note` 与 `map_search_items` 纯映射函数本身完全不改。
3. **Obsidian 输出痛点（不碰精确测试断言）**：
   - `src/output.rs:91-98` 的 `note_to_markdown` 输出 `- ` 加反引号路径 ` 加字节数，不是图片语法；首行是 `## 1. 标题`；无 frontmatter。
   - 因 `tests/output_test.rs:103` `assert_eq!(md, expected)` 逐字锁定该函数，采用**新增独立函数 `note_to_obsidian_markdown` + `--obsidian` 额外落盘 `笔记-Obsidian.md`** 的双轨方案，兼顾老用户默认输出和 Obsidian/Typora 直接看图、用 Properties 属性面板检索的诉求。
   - 安全细节：YAML frontmatter 中字符串一律用双引号包裹并转义 `\` 与 `"`、替换内部换行为空格；`note_id` 必须加双引号防 YAML 数字类型强转；图片只写纯相对文件名并用标准 `![alt](file)` 嵌入。