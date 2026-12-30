# 创作者定时发布 business_binds 契约与文案复制默认值核查调研（2026-12-30）

## 1. 上游源码实抓证据（全部经 fastly.jsdelivr.net 直读源码逐行核实）
1. **`cv-cat/Spider_XHS`（tag `5.0.0`）**——最有价值的纯 creator API 直写源码：
   - `xhs_utils/xhs_creator_util.py` 中 `get_post_note_image_data` 与 `get_post_note_video_data` 的 `business_binds` 构造（https://github.com/cv-cat/Spider_XHS/blob/5.0.0/xhs_utils/xhs_creator_util.py ）：
     - **立即发布（`postTime is None`）**：
       `{"version":1,"noteId":0,"bizType":0,"noteOrderBind":{},"notePostTiming":{},"noteCollectionBind":{"id":""},"noteSketchCollectionBind":{"id":""},"coProduceBind":{"enable":true},"noteCopyBind":{"copyable":true},"interactionPermissionBind":{"commentPermission":0},"optionRelationList":[]}`
     - **定时发布（`postTime` 非 None）**：
       `{"version":1,"noteId":0,"bizType":13,"noteOrderBind":{},"notePostTiming":{"postTime":"<13位毫秒时间戳字符串>"},"noteCollectionBind":{"id":""}}`
     - 关键细节：定时发布时 `bizType` 从 `0` 变为 **`13`**，`notePostTiming.postTime` 的值是**字符串类型**的 13 位毫秒时间戳（外层 JSON 里 `"postTime":"1788000000000"`，不是整数数字），且定时分支的 `business_binds` 是上方短结构（不带 `noteSketchCollectionBind`/`noteCopyBind` 等键）。
   - `apis/xhs_creator_apis.py`（https://github.com/cv-cat/Spider_XHS/blob/5.0.0/apis/xhs_creator_apis.py ）第 587 行起 `post_note`：
     - 发布接口为 `POST /web_api/sns/v2/note`（走 `edith_url`，`target_origin=self.edith_url`），`referer` 为 `https://creator.xiaohongshu.com/`（与当前本地 `post_note_typed` 路径一致，本地 `post_api_typed` 已核对过）。
     - 再次确认「未选地点时 `common` 不带 `post_loc` 键，发 `{}` 会被 `-9059` 打回」——与本项目已实现的契约一致。
     - 注意：上游 `post_note` 尾部有一段「`code == -1` 边缘拒绝时 `for attempt in range(3)` 自动重发」的逻辑。**本项目坚决不采纳此重试**——写请求绝不重试（含 `-1` 业务拒绝）是本项目底线（防重复发帖），写进 Spec 明确禁止模仿上游这段循环。
2. **`comeonzhj/Auto-Redbook-Skills` 的 `scripts/publish_xhs.py`**（https://github.com/comeonzhj/Auto-Redbook-Skills/blob/main/scripts/publish_xhs.py ）第 89 行 `parse_post_time`：支持用户传 **13 位数字毫秒字符串**或 **`"YYYY-MM-DD HH:MM:SS"` 本地时间格式**，统一规范化为 13 位字符串后传 `noteInfo["postTime"]`。
3. **`xpzouying/xiaohongshu-mcp` 的 `xiaohongshu/publish.go` 与 `mcp_server.go`**：
   - `maxAtUsers = 10`（单篇 @ 用户超过 10 人会被判刷量，超出截断）；定时参数 `ScheduleAt` 说明为「ISO8601 格式如 `2024-01-20T10:30:00+08:00`，**支持 1 小时至 14 天内**。不填则立即发布」。
   - 它支持 `IsOriginal`（原创声明）与 `IsAIGenerated`（勾选「笔记含 AI 合成内容」）——但它是浏览器 UI 点击流程，不是 API JSON 字段。

## 2. 平台定时时间窗外部交叉印证
- 检索词 `定时发布 1小时 14天`、`notePostTiming postTime`：
  - PublishPort《小红书定时发布怎么设：1 小时到 14 天的窗口》：https://publishport.app/zh/blog/xiaohongshu-scheduled-publish —— 明确平台时间选择器只允许「1 小时后到 14 天内」的时间点。
  - Freepost《2027 小红书定时发布教程：14 天限制与多号工具》：https://freepost.io/zh/blog/schedule-xiaohongshu-posts —— 同样印证可选范围为 1 小时后到 14 天内。

## 3. 本项目源码现状与发现的两个具体问题
- `src/creator.rs:300` `build_post_payload`（6 参数签名被 `tests/creator_post_test.rs:171,187,193` 直接调用，不能破坏签名）：
  1. 立即发布的 `business_binds` 硬编码 `"noteCopyBind":{"copyable":false}` 且缺 `"coProduceBind":{"enable":true}`：Spider_XHS 浏览器实抓默认是 `copyable:true`。本项目原代码让**所有用本工具发的笔记默认禁止读者复制正文文案**（作者没选这个限制），属于偏离平台默认行为的隐性偏差。`creator_post_test.rs:176-177` 对 `business_binds` 只断言它是可解析的 JSON 字符串，未锁定 `copyable` 具体值，故修正为 `copyable:true` 并补齐 `coProduceBind` 对现有测试零破坏。
  2. `POST_SPEC` 目前仅支持 `yes/private/json/title/text/text-file/img/topic`（§20.1 第 2305 行），**完全没有定时发布能力**。Spec 全文中 `notePostTiming`、`bizType:13`、定时发布出现次数为 0。
- **关于 @用户（`common.ats`）与 AI/原创声明字段的诚实决策（不瞎猜键名）**：
  - 上游 API 直写代码（Spider_XHS `xhs_creator_util.py` 第 167/236 行）`"ats"` 全为空数组 `[]`，没有给出非空 `ats` 元素的完整 JSON 结构（user_id/nickname/avatar/ats_type 键名未获实抓证据）；AI 声明键名在纯 API payload 源码中也未见实证（仅浏览器 DOM 有勾选入口）。
  - 遵循第 25 章「绝不假回填」原则：**本轮不盲目在 `ats` 里塞猜测的对象结构，也不伪造 `--ai-declare` 字段骗用户以为已勾选平台 AI 声明**。只在 Spec 中记录预留扩展点与诚实边界：若用户需要 AI 声明或 @ 特定人，在 `--help` 与 README 中如实提示「当前版本暂不支持 API 参数设置平台 AI 声明与 @ 好友，含 AI 合成内容请发布后在 App/网页端手动勾选声明，或用 App 修改」。

## 4. 定稿设计（写入 Spec v59 第 61 章）
1. 新增 `pub struct PostExtraOptions { pub schedule_post_time_ms: Option<u64> }`（派生 `Default`）；保留 `build_post_payload`（6 参数原签名，默认 `copyable:true` 修正 + 无定时）内部委托给新函数 `pub fn build_post_payload_with_options(title, desc, images, privacy_type, location, topics, extra: &PostExtraOptions) -> Value`。`PostExtraOptions::default()`（无定时）时输出的 JSON 除 `noteCopyBind.copyable=true` 与补 `coProduceBind` 外，结构、三键、字段顺序与原完全一致；有定时时按上游实抓的 `bizType:13` 短 JSON 字符串写入 `common.business_binds`。`post_note_typed` 若公开签名变化需保留原包装，新增 `post_note_with_options_typed` 供新参数调用。
2. 新增纯函数 `pub fn parse_schedule_time(input: &str, now_ms: u64) -> Result<u64, String>`：接受 13 位毫秒数字（必须解析成 u64）或 `YYYY-MM-DD HH:MM:SS`（用仓库已依赖的 `chrono` `NaiveDateTime::parse_from_str` 按本地时区 `chrono::Local.from_local_datetime` 解析成时间戳，不引新 crate）。纯范围校验（相对 `now_ms`）：早于 `now_ms + 55 * 60 * 1000`（55 分钟，给平台 1 小时下限留 5 分钟时钟误差）或晚于 `now_ms + 14 * 24 * 3600 * 1000`（14 天）返回 Err 并附中文说明（平台窗口为 1 小时至 14 天）。同时拒绝不合理时间戳（如 10 位秒级时间戳——给出「看起来是 10 位秒级时间戳，请传 13 位毫秒时间戳或 YYYY-MM-DD HH:MM:SS」的友好诊断）。
3. `POST_SPEC.value_flags` 增加 `"schedule"`，§20.1 `post` 行同步更新。`main` 的 `post` 处理在 `build_session` 之前解析并校验 `--schedule`：非法或超窗一律**退 2 且 0 网络**；dry-run（无 `--yes`）输出的预览对象含 `"schedule": {"post_time_ms": N, "time_text": "..."}` 且预览 `payload.common.business_binds` 为定时版字符串，不写 `write_audit.jsonl`、不请求话题/上传/发布；`--yes` 提交成功后输出 `"scheduled": true, "schedule_post_time_ms": N`，提示语明确「定时发布任务已提交（到点后平台发布，非立即上线）」，绝不谎报为当前已上线笔记；`--schedule` 对定时失败与非定时一样绝不自动重试（`UNCERTAIN_POST:` 逻辑完全复用）。
