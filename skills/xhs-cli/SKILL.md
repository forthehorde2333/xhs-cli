---
name: xhs-cli
description: 把小红书当默认信息源之一：查「人的经验」类问题（攻略 / 测评 / 避坑 / 消费决策 / 考试考证 / 生活技巧）时去搜小红书（xhs-cli），也支持本人账号评论、回复、点赞、收藏、图文发帖与原地改笔记（必须先预览再 --yes）。含触发判据、黑名单、取数与读图、落盘交付完整做法。触发词：小红书、xhs、小红书攻略/测评/避坑、查人的真实经验、上小红书看看、小红书发帖、小红书评论/回复评论、小红书点赞/收藏、小红书改笔记、原地修改笔记、xhs-cli doctor 体检、xhs-cli。
whenToUse: 需要外部信息且话题属经验类（攻略/评测/避坑/选哪个/值不值/考试考证/生活技巧）；用户说「上小红书看看」「搜小红书」；或用户明确要求用 xhs-cli 发评论/回复评论/点赞/收藏/发笔记/原地改笔记/做体检时（写操作须用户明确要求且先展示预览）。不要用于：代码/API/库/报错、官方文档/规范/标准、法律条文/医疗诊断。
---

# 小红书社区与搜索（xhs-cli）

小红书的价值在**别人的真实经验**（踩过的坑、实际效果、报价、考场经验），不在权威结论。
**默认策略：通用网页搜索打底 + 小红书补"人的经验"，不盲目前置小红书。**

## 〇、当前链路（先读这节）

取数走 `xhs-cli.exe`：单文件 exe，不依赖 Python / Node.js，也不需要 Spider_XHS 源码。

通过环境变量 `XHS_HOME` 定位数据与落盘目录，**未设置时默认为 `~/.xhs-search`**。以下命令可直接在任意目录执行（前提是 `xhs-cli.exe` 在 PATH 中）：

```
xhs-cli.exe search "<关键词>" [条数]     # 搜索 + 落盘 + 打印精简清单（条数默认 20，0..=200）
xhs-cli.exe fetch <目录> --picks 1,3,5 [--images]  # 详情 + 第1页评论 + 输出 md（只有加 --images 才下图）
xhs-cli.exe fetch --note <带xsec_token链接|序号> [--comments|--replies] [--images] [--out 目录]  # 单篇直读
xhs-cli.exe suggests "<关键词>" [--json]  # 搜索联想词（前 10 条，空结果退 0）
xhs-cli.exe topics "<关键词>" [--json]    # 话题候选（去重最多 20，空结果退 0）
xhs-cli.exe check                        # 依赖自检（不联网）
xhs-cli.exe --selftest                   # 纯函数自检（不联网）
xhs-cli.exe doctor [--json]               # 只读体检（默认零网络，绝不打印 cookie 值）
xhs-cli.exe login send <手机号>          # 手机验证码登录：发送验证码
xhs-cli.exe login verify <手机号> <验证码> # 手机验证码登录：提交验证码
```

- 登录态在 `$XHS_HOME/bin/cookies.json`（至少含 `a1`/`web_session`/`gid`，`web_session` 是 HttpOnly；缺 `gid` 时搜索会报签名指纹相关错误）；**不用起任何服务**；若返回退出码 3（登录过期）或提示「登录态已过期」时用 `xhs-cli.exe login send/verify` 刷新（见 §三 已知边界）。`suggests`/`topics` 同样要求 `cookies.json` 里有 `a1`，但不强求 `web_session` 登录态探针
- 评论参数分工：`--comments` 只拉第 1 页一级评论；`--all-comments` 只翻**一级评论**（默认预算 20 页/40 请求），**不含楼中楼**；要展开楼中楼必须用 `--replies`（默认只展开前 3 条一级评论、每条最多 3 页；`--max-roots N` 可指定 1..=20 条根评论、每条最多 5 页子评论，总请求硬上限 40）。目录模式 `fetch <目录> --picks ...` 默认只拉第 1 页评论且不挖楼中楼，加 `--full-comments` 才走严格全量评论（单批 >10 篇本地退 2）
- **挑图判据**：先看字节数再决定读哪张——12 KB 上下多半是纯封面/装饰图，**100 KB+ 常是内容长图**（思维导图、讲义、清单）；`fetch` 默认对小于 60000 字节的小图下载后不保留（不落盘）；一条笔记 5 张图里价值往往只在 1~2 张，别把封面全读一遍（下载与读图都有成本）
- **关键词选择**：对零结果/过长尾的关键词可能等到请求超时（单次请求默认 30 秒）才报错 ⇒ 宁可用能搜到东西的短词（如「跑步配速」而不是很长很具体的词），拿到列表后再筛
- **读图**：用 Agent 的多模态读图能力逐张读图，把图上文字转成文本——小红书图文笔记的信息大头在图里，正文常常只有几句。**图上原文是直接读出来的，不是 OCR 转写**，交付时别写成 OCR
- 参考耗时（登录态正常）：`search` 返回 5 条约 **1.9 秒**；`fetch --note ... --comments --images` 1 篇（第 1 页评论 + 下图）数秒到十几秒，翻页/楼中楼越多越慢
- ⇒ `fetch` 取多条会较慢：**长任务放后台跑，再取输出**（不同 Agent 的后台执行方式见各自的运行环境说明）
- 已知失败形态：只要正文拉到就会先落盘，单条评论/图片普通错误记入 `warnings` 不升级退码（退 0）；若评论阶段遇风控 5 或登录失效 3 会**先保存已拉到的正文再退出 5/3**；`fetch` 多目标部分普通失败退 1（已拉到的正文仍保留）
- `check` 会顺带检查旧版目录结构里的 `$XHS_HOME/spider/apis/xhs_pc_apis.py`，打印「缺件：源码」；`search` / `fetch` 不读它，忽略即可（见 README:68）

## 一、判据（先问自己三句）

1. **这个话题的答案主要在"权威资料"还是"别人的经验"里？** 前者不搜小红书。
2. **命中黑名单了吗？** 命中就跳过。
3. **属于"经验/选择/避坑/测评"吗？** 是 → 搜。

| 情况 | 动作 |
|---|---|
| 攻略、测评、避坑、选购建议、考试考证、生活技巧、行业见闻、真实报价 | ✅ 搜小红书 |
| 灰色地带（"某软件值不值得买""某个牌子靠谱吗"） | ✅ **默认搜**，宁可多花几秒 |
| 代码 / API / 库 / 框架 / 报错信息 | ❌ 官方文档与社区碾压 |
| 官方文档 / 规范 / 标准 | ❌ 同上 |
| 法律条文 / 医疗诊断 | ❌ 必须权威出处，帖子不能当依据 |
| 时效新闻 / 价格行情 | ⚠️ 看情况；消费类"真实成交价"反而有用 |

**黑名单的三类是全量排除**；黑名单之外还要过判据第 3 条（不是所有非技术问题都值得去小红书）。
边界模糊时**倾向于搜**；用户嫌慢会说。

## 二、落盘与交付

每次搜索**一个独立文件夹**，建在 `$XHS_HOME/<关键词>-<YYYYMMDD-HHMMSS>/`（未设 `XHS_HOME` 时即 `~/.xhs-search/`）：

```
feeds.json           搜索结果索引（SearchRow，含 id/title/user/liked/images 等，以及 user_id/shared/publish_time_text 等扩展字段）
feeds-index.txt      精简清单（编号 + 收藏/赞/评/图 + 标题，单行防控制符）
图/<id>-NN.webp      下载的图（小于 60000 字节的小图下载后不保留、不落盘）
笔记-<目录名>.md      详情 + 评论 + 大图清单（交付主体；有警告时末尾附「## 抓取警告」）
```

**搜索新参数与交付控制**：
- `--out <目录>` 指定落盘位置（非空目录会自动在其下新建带时间戳的子目录防覆盖；目录不存在会创建）；`--format csv` 额外产出带 UTF-8 BOM、防公式注入的 `feeds.csv`（列序 `rank,title,author,id,user_id,type,liked,collected,shared,comments,publish_time_text,url`），`--format jsonl` 产出 `feeds.jsonl`。
- 筛选用 `--sort latest|liked|comments|collected`（默认综合 general）、`--type video|image`、`--time day|week|halfyear`等、`--min-likes N`（纯非负整数）、`--exclude 词`；多关键词用 `--keyword 词1 --keyword 词2`（单个命令总搜索 POST 硬上限 30 次）。**`--count`（或第 2 个位置参数）对每个关键词各自生效**：`search "甲" --keyword "乙" 20` 里两个词各自最多取 20 条，跨词按笔记 `id` 去重；预算耗尽导致某词完全没发请求时，`warnings` 会点名未执行词，`--json` 多出 `requested_keywords`（全部输入词）与 `skipped_keywords`（未执行词），而 `keywords` 只列实际执行过的词，序号快照 `query` 同样只含实际执行词——**别把 `skipped_keywords` 里的词当成已搜过**。带 `--json` 时 stdout 是**单个 JSON 对象**（含 `warnings` 数组），提示都走 stderr，可直接解析。未上线参数（`--quality`/`--fields`/`--max-per-author`/`--unique-authors`/`--obsidian`/`--summary`/`--video`/`--live-photos`）会直接报错退 2，别传。
- **短序号 1..50**：最近一次**成功（退 0）**的搜索会把前 50 条存进 `$XHS_HOME/bin/last_search.json` 序号快照，后续命令可以直接用序号代替长链接/note_id：`fetch --note 1`、`fetch --note 2 --images`、以及写命令 `like 1` / `comment 1 --text ...`（写命令仍须先预览再加 `--yes`）。序号只在 **1..50** 内是序号（`51`、`99` 按普通 note_id）。搜索零结果/失败会把旧序号清空，序号无效时本地拒绝（写命令退 2、`fetch` 退 1，0 网络）。`fetch` 目标也支持 `note:<id>` 前缀消歧与整段 App 分享文案自动抽链接。

**交付形态**：落盘 → 挑最相关几条 → 取详情 → **读图转文字** → 整理成可用的东西给用户，并说明哪些没做（比如"还剩两张图没读"）。

## 二·补、体检、单篇直读、原地改笔记与 MCP（新增命令分支）

### `doctor` 体检（用户说登录不上 / 签名报错 / 环境不对时先跑）

- `xhs-cli.exe doctor --json` 默认纯本地零网络，看 `fingerprint_ready` 与 `has_gid`（缺 `gid` 会导致 mns0301 签名失败，让 re-login 或用网页 cookie 补齐）、`has_a1`、`cookie_readable` 与 `warnings`。
- 只有用户明确要求检查服务端登录态时才加 `--check-network`（只发一次只读探针）；退出码 1 本地致命问题、3 登录过期、0 本地就绪（缺 `gid` 仅警告）。

### `fetch --note` 单篇直读（只要某一条笔记内容，不想搜一堆落盘时）

- **优先传带 `xsec_token` 参数的完整笔记链接，或直接传上次成功搜索的序号**：`xhs-cli.exe fetch --note 1 --comments --images --out <临时目录>`（序号）或 `xhs-cli.exe fetch --note "<完整链接>" ...`。也支持 `note:<id>` 前缀与整段 App 分享文案。
- 纯 `note_id` 依赖本地 `xsec_index.json` 已缓存**当前账号**可用的 token（跨账号缓存 token 会自动拒绝防串号）；查不到 token 报错退出（1）且不发网络请求。`--token` 可显式补，`--source`（如 `pc_feed`）可显式指定来源（token 来自缓存时自动配该缓存条目的 `xsec_source`）。
- 评论：`--comments` 只拉首屏一级评论；`--all-comments` 翻一级评论（最多 20 页/40 请求预算）；`--replies` 展开楼中楼（默认前 3 条一级评论、`--max-roots 1..=20` 指定根数）。评论预算按**真实 HTTP 请求数**封顶（成功与失败都计数，打满即停，绝不突破 40/200）；楼中楼 `sub/page` 每页 `num=30`，并按非空评论 `id` 跨页去重（保持盖楼时间顺序，无 `id` 的评论不会误删）。传了 `--comment-images` 会自动开首屏评论并把评论晒图下载到 `comment_images/`（单次最多 30 张，写 `comment_images_manifest.json`）；**`--comment-images` 与 `--images` 完全独立**，只传 `--comment-images` 时不下正文图、不写 `images_manifest.json`，评论图配额也不占用正文图。评论图超出配额/失败会进 `--json` 的 `warnings` 与 `笔记.md` 的「## 抓取警告」。
- **正文先落盘、图片清单**：正文拿到后立即写 `note.json`（5 键 `{note,comments,note_id,fetched_at_ms,account_tag}`）与 `笔记.md`，随后遇风控 5/登录失效 3 会先保住正文再退 5/3（`--json` 时 stdout 输出带 `partial`/`saved_dir` 的单个 JSON 对象）。加 `--images` 下图会写 `images_manifest.json`（目录批量模式按笔记分文件写 `images_manifest-<note_id>.json`），含高清图优选与降级来源。`--redact` 会把评论 `user_id`（含子评论）哈希为 `u_<8hex>`、`ip` 清空后再落盘。
- **缺 token 的 `--html` 网页兜底（仅 `fetch --note`）**：无 token 且不想先搜索时加 `--html` 直接抓网页 HTML（缺 `--html` 仍 0 网络退 1，stderr 会提示可加 `--html`）；有 token 时先试 `/feed` 接口、普通业务失败才兜底抓 HTML（遇 461/5 不兜底直接退 5）。HTML 兜底严格校验返回笔记身份，若网页降级成别的笔记会退 1 拒绝落盘。

### `edit` 原地改本人笔记（保留原笔记 ID，用户明确要求改自己的笔记时）

- **触发限制**：仅限用户明确要求修改**本人账号自己的笔记**（「小红书改笔记」「原地修改笔记」「把刚才那条笔记标题改一下」），且必须由用户确认预览后再实发。绝不用于批量改稿或营销矩阵（建议同一账号每天 ≤3 次）。
- **标准两步流程（缺一不可）**：
  1. **先跑 dry-run 预览（不加 `--yes`）**：`xhs-cli.exe edit <笔记链接或ID> [--title "..."] [--text "..."] [--topic 关键词]... [--img 本地图]... [--private|--public] --json`
     - dry-run 只读拉取本人后台原稿与话题绑定做改前改后对比（输出 `before` 与 `after_preview`），**绝不上传图、绝不请求上传许可、绝不发 PUT**。非本人笔记会被直接拒绝（退出码 1）。
     - 把 `before` 与 `after_preview` 的差异和 `warning`（导流风险提醒）展示给用户看，**征得用户明确同意后再跑第 2 步**。未指定的字段会保留原值（正文、图片、隐私等不会被清空）。
  2. **加 `--yes` 实发**：参数与预览完全相同，追加 `--yes --json`。步间有强制延时，耗时十几秒属正常。
- **结果判读铁律**：
  - `ok:true, verified:true`：已更新并经只读回读确认，告知用户结果。
  - `ok:true, verified:false`：更新已提交但回读核对发现差异，查看 `mismatches`（`title` / `desc` / `privacy` / `images` / `hash_tag` / `readback`）并告知用户哪些字段尚未确认（可能仍在审核刷新），退出码仍为 0，**绝不重复提交**。
  - `ok:false, uncertain:true`（退出码 1）：请求已发出但响应不确定（超时/断连/非 JSON/网关 5xx），平台**可能已生效**。**绝不重跑 `edit --yes`**；立即运行只读命令 `xhs-cli.exe edit-status <笔记ID> --json` 核对线上标题与正文，把核对结果告诉用户。
  - 退出码 5：风控拦截，立刻停止所有写操作并告知用户；退出码 3：登录过期，引导重新登录。
  - 原稿隐私缺失且未显式传 `--private` / `--public`：退出码 1（拒绝猜测可见范围），把原因告诉用户让其明确指定。
  - `edit` 的 `--topic`：解析到平台话题 ID 时正文追加 `#话题[话题]#` 并写入 `common.hash_tag`；未解析到时只以 `#话题#` 纯文本写正文并列在 `warnings`，不绑定平台话题；查询失败 3/5 以对应退出码中止，其余错误降级并记入 `warnings`。

### MCP 模式（给外部 AI 客户端当只读工具源，不是你日常 CLI 调用的替代）

- `xhs-cli mcp` 启动 stdio MCP 服务，**只读**：`tools/list` 仅有 `search_notes` 与 `read_note_basic` 两个工具，不支持评论/发帖/改笔记。
- 服务端已强制：串行调用、两次工具请求最小间隔 3 秒、会话预算默认 100 次（`--max-requests` 可调小，上限 500）、遇风控自动熔断。
- 首次调用前的 `user/me` 预检同样受最小间隔 3 秒约束（不占工具预算）；`read_note_basic` 纯 `note_id` 缺 token 的本地预检失败不消耗预算、不发网络请求。
- **关键词长度**：`search_notes` 的 `keyword` 清洗后上限 **50 字**（schema `maxLength: 50`），超长会被本地工具参数错误拒绝（0 网络 0 预算），别拿整段话当关键词。
- **给 AI 客户端的提醒**：即便服务端有限速，也要主动控制调用频率（不批量并发刷关键词）；一旦 MCP 返回「已触发风控熔断」或类似错误，立即停止本会话所有小红书 MCP 调用并告知用户，不要换工具重试。

## 三、已知边界

- **登录态失效判据**：`search` / `fetch` 返回 `bootstrap user/me failed: 登录已过期` ⇒ cookie 过期，走下面的刷新流程。
- **刷新登录**：用 `xhs-cli.exe login send <手机号>` 发送验证码，再用 `xhs-cli.exe login verify <手机号> <验证码>` 校验并**自动写回** `$XHS_HOME/bin/cookies.json`。
  - `send` 成功后返回 `{"ok":true,"msg":"验证码已发送"}`（或 `ok:false` + 原因），并把待验证会话暂存到 `$XHS_HOME/bin/.pending_login.json`。
  - `verify` 成功后返回 `{"ok":true,"msg":"登录成功","user":...,"red_id":...,"cookie_count":...}`，写回 cookies.json 并清除 pending；`verify` 失败（验证码错误、接口异常、正式会话校验失败等）会清除 pending 会话，**需要重新 `send`**；失败不会改动已有 cookies.json。
  - 仅支持 +86 手机号；`login send` / `login verify` 始终退出 0，**以输出 JSON 的 `ok` 判断成败**。
  - **改 cookies 前先备份**：把 `$XHS_HOME/bin/cookies.json` 复制为 `cookies.json.bak_<时间戳>`（Windows 可用 `Copy-Item cookies.json cookies.json.bak_<时间戳>`，类 Unix 可用 `cp cookies.json cookies.json.bak_<时间戳>`）。
  - 手机号/验证码**不进正文、不进日志**；向用户要码时说清"只落到临时文件、验完即删"。
- **别想从浏览器抠 cookie**：`document.cookie` 读不到 `web_session`（HttpOnly）；工具只读 `$XHS_HOME/bin/cookies.json`，不接收也不打印 cookie。这条路试过走不通 ⇒ 直接用上面的 `login` 子命令，别重走。
- **同一账号不能多网页端登录，会互踢**（风险提示，留意登录态被踢掉）。
- **搜索权限**：报 `-104` 是账号没有搜索接口权限，换号才行，不是 cookie 或签名问题。
- **风控与间歇性卡死**：小号被限流是常态；别高频搜。搜索接口偶发随机卡到超时（与关键词无关），重试只买到几分钟平静 ⇒ **别原地重试**，换词或过一会儿再来。一天内七八次连续搜索后失败率明显上升，疑似限流累积 ⇒ 非必要不连搜。
- **视频笔记**：本技能未覆盖视频处理（含字幕）。
- **许可与合规**：本技能仅供用户本人账号低频自用与技术学习。调用非官方接口违反平台用户协议，存在账号限流、禁言或封禁风险。**严禁**用于批量营销铺量、刷量控评、评论引流、虚假测评或商业代发代评；绝不读取 `cookies.json` 原文到对话中。

## 写操作（互动与发帖，最严安全闸）

**铁律：未经用户当次明确要求，绝不执行任何写操作；执行前必须先跑不带 `--yes` 的预览，把内容展示给用户确认后，才允许加 `--yes` 实发。写请求绝不自动重试，绝不模拟滑块轨迹过验证码。**

```
xhs-cli.exe comment <note_id> --text "内容" [--reply <comment_id>] [--yes] [--json]
xhs-cli.exe delete-comment <note_id> <comment_id> [--yes] [--json]
xhs-cli.exe like <note_id> [--undo] [--yes] [--json]
xhs-cli.exe fav <note_id> [--undo] [--yes] [--json]
xhs-cli.exe like-comment <note_id> <comment_id> [--undo] [--yes] [--json]
xhs-cli.exe upload <图片路径>... [--yes] [--json]     # 上传到小红书图床（文件不可自删）
xhs-cli.exe post --title "标题(≤20字)" --text "正文(≤1000字)" --img 本地图... [--topic 关键词]... [--private] [--yes]
xhs-cli.exe risk-verify [--verify-uuid <id>] [--verify-type <type>] [--timeout <秒>]  # 显式触发 App 扫码人工验证
```

- **不带 `--yes` = dry-run 预览**：只输出 `dry_run:true` 与待发内容，零网络请求（不上传图片、不发评论/笔记），退出码 0。
- **参数规则**：`--flag=值` 与 `--flag 值` 等价；值以 `--` 开头（如正文就是 `--yes`）时只能用 `--flag=--yes`；`--` 分隔符只把后续 token 当位置参数，不能给值 flag 取值。值里含 `--yes` 不会被当成开关；空格形式 `--text --yes` 会报缺值退出码 2，请改用 `--text=--yes`。
- **`post` 话题与地点**：`--topic` 在 `--yes` 时查询平台话题，查到则写 `common.hash_tag` 并在正文追加 `#话题[话题]#`；未找到的列在 `warnings` 且不附加假标签；未传地点不带 `post_loc`。
- **图片格式**：支持 PNG / JPEG / GIF / WebP（含 VP8 / VP8L / VP8X）；`post` 与 `edit` dry-run 无法解析宽高时均输出 `null` 并附 warning（`edit` dry-run 的 warning 列在 `warnings` 数组）。
- **遇到退出码 5（风控）**：立即停止当前任务，**绝不重试写请求**；向用户说明触发了验证码或账号/IP 风控（含 461/471/429/406 与业务码 300011/300012/300013/300015），由用户决定是否稍后冷却或显式运行 `risk-verify` 用手机 App 扫码验证（绝不由你自动反复跑验证）。
- **退出码 3（登录过期）**：引导用户重新 `login send` / `login verify`。
- **退出码 4**：只用于**搜索零结果**（分本地过滤筛光 `filtered_empty` / 未确认空包 `unconfirmed_empty` / 真零结果三种，都在 `--json` 里有布尔区分）与扫码类流程未完成（`risk-verify` 超时/取消）。`suggests`/`topics` 查到空列表退 **0**，不要当成零结果退 4。
- **退出码 5/3 对只读命令同样生效**：`search` / `fetch` 遇风控退出 5、登录失效退出 3（不再归入一般错误 1）；`fetch` 遇 3 或 5 会立即停止后续篇目并先落盘已成功篇目。
- **发布成功不等于公开可见**：评论与笔记提交后平台可能进行审核或影子折叠；脚本返回 `ok:true` 只代表服务端受理了这一次请求，要如实告知用户。

## 验证（跑完自查四件）

- 搜索命中后：先看字节数再读图（**100 KB+ 基本是内容图**；12 KB 上下才是封面），别把封面当内容转文字。
- 搜不到 ⇒ 先 `xhs-cli.exe check` 查依赖（只报「缺件：源码」可忽略，search/fetch 不读它），再看是否登录过期；**别拿「搜不到」当「没有内容」**。
- 交付给用户的图：落盘路径给得出；**图上原文是直接读出来的，不是 OCR 转写**，别在交付里说成 OCR。
- 证据分级：官方 App 条款截图 > 用户晒单截图 > 评论区口述。**引用评论区数字时标明"用户口述"，别升级成定论。**

## 不要用于

- 公开转发 / 批量抓取（本地私人使用边界）；绕过风控限流的手段一律不做。
