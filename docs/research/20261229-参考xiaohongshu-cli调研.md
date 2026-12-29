# 参考项目调研：jackwener/xiaohongshu-cli（2026-12-29）

## 检索词与参考链接
- 检索词：`xiaohongshu cli`、`xhs-cli`（platform_search GitHub）
- 参考仓库：https://github.com/jackwener/xiaohongshu-cli （约 2841 星，Python，Apache-2.0，最近 push 2026-12-20，PyPI `xiaohongshu-cli` v0.6.4）
- 同作者前作：https://github.com/jackwener/xhs-cli （733 星，基于 Camoufox 浏览器自动化）
- 另一同名项目：https://github.com/OpenMedia-Lab/xhs-cli （Rust，0 星，我们此前 edit 契约参考过它）
- 本地源码快照：`D:/Atlas/Project/xhs-cli/.superpowers/research-jackwener/`（gitignore 内，不入库）

## 对方关键机制（源码核实）
1. 签名：主站依赖外部 Python 库 `xhshow`（`xhshow` 生成 `x-s`、`x-s-common`、`x-t`、`x-b3-traceid`、`x-xray-traceid`），固定 macOS Chrome 指纹；creator 用自研简化 `creator_signing.py`。请求带 5% 概率额外 2~5 秒高斯抖动，基础间隔 1s。
2. 重试：`_request_with_retry` 对 GET/POST/上传 PUT 统一重试最多 3 次（HTTP 429/5xx 和网络超时都重试，指数退避），461/471 时先冷却 5→10→20→30s 再抛 `NeedVerifyError`。
3. Cookie 获取：`browser-cookie3` 并发尝试多个浏览器（Chrome/Arc/Edge/Firefox 等，筛选 `.xiaohongshu.com` 且有 `a1`），存 `~/.xiaohongshu-cli/cookies.json`（chmod 0600，7 天 TTL），过期自动从浏览器刷新；扫码登录优先 Camoufox（重型浏览器依赖），备用纯 HTTP 接口 `/api/sns/web/v1/login/qrcode/create`、`/api/qrcode/userinfo`、`/api/sns/web/v1/login/qrcode/status`。
4. 接口清单（edith 主域为主）：
   - 搜索：`POST /api/sns/web/v1/search/notes`（他用的 v1，我们用 v2）、搜索用户 `POST /api/sns/web/v1/search/onebox`（`biz_type=web_search_user`）、搜索联想 `GET /api/sns/web/v1/search/recommend`、话题 `POST /web_api/sns/v1/search/topic`（creator）。
   - 用户：`GET /api/sns/web/v1/user/otherinfo`（target_user_id）、`GET /api/sns/web/v1/user_posted`（user_id, cursor, num=30）。
   - 详情：`POST /api/sns/web/v1/feed`（与 fetch 同源），无 token 时降级抓 HTML `/explore/{id}` 解析初始 state。
   - 评论：`/api/sns/web/v2/comment/page`（支持 cursor 翻页 `--all`）与 `/api/sns/web/v2/comment/sub/page`（单独查子评论）。
   - 推荐/热门：`POST /api/sns/web/v1/homefeed`（category 参数如 `homefeed.fashion_v3`）。
   - 社交：`/api/sns/web/v1/user/follow`、`/unfollow`，我的点赞 `GET /api/sns/web/v1/note/like/page`、我的收藏 `GET /api/sns/web/v2/note/collect/page`。
   - 通知：`GET /api/sns/web/unread_count`、`/api/sns/web/v1/you/mentions`、`/you/likes`、`/you/connections`。
   - 互动写：评论 `POST /api/sns/web/v1/comment/post`（`target_comment_id` 回复）、赞 `/note/like`（`note_oid`）、取消赞 `/note/dislike`、藏 `/note/collect`（`note_id`）/ `/note/uncollect`（`note_ids`）、删评 `/comment/delete`。
   - 创作者：发笔记 `POST https://edith.xiaohongshu.com/web_api/sns/v2/note`（带 creator Origin/Referer，字段与我们现在 `post_note_typed` 一致）；我的笔记列表 `GET /api/galaxy/v2/creator/note/user/posted`（走 creator 域 + creator_sign）；删笔记 `POST /api/galaxy/creator/note/delete`（对方代码注释写明 404 不稳定/实验性）。
   - 对方**没有原地编辑笔记 edit**，也没有 MCP server。
5. 短序号：`cookies.py` 的 `save_note_index` 把最近一次搜索结果按顺序存到 `index_cache.json`（1-based），`note_refs.py` 的 `resolve_note_reference` 同时接受 `1`（序号）、`<note_id>`、完整 URL；`token_cache` 单独缓存 note_id → xsec_token（24h TTL），用于详情和评论自动补 token。
6. 写安全与输出：互动写命令直接执行（无 dry-run，仅 delete 笔记有 -y 跳过确认）；统一 envelope `{"ok":true,"schema_version":"1","data":...}` / `{"ok":false,"schema_version":"1","error":{"code":...,"message":...}}`；非 TTY 默认输出 YAML。

## 可复用结论（供本项目借鉴）
- 高价值低风险：纯 API 扫码登录（无需 Camoufox，直接走 `/login/qrcode/create` 等三个接口 + 本地终端渲染二维码，复用我们的完整签名与会话体系）；本地浏览器 Cookie 读取需评估 Windows 新版 Chrome/Edge 的 App-Bound Encryption 限制（直接解 SQLite cookie 在 Win 上常被加密挡住，CDP 读取已登录浏览器更稳）。
- 高价值纯接口扩展：短序号寻址 + xsec_token 24h 缓存复用、用户主页/用户笔记、通知未读与列表、我的点赞/收藏、homefeed 热门、评论翻页与子评论独立查询（全部只读，可同步接入 MCP 只读白名单）。
- 不建议照搬：写命令去掉 dry-run 直接发、对写请求做网络重试（会造成重复评论/重复点赞）、依赖 `xhshow` 外部库或引入几百 MB 的 Camoufox、照搬 5% 随机 2~5s 抖动和 macOS 固定指纹（与我们 Windows Chrome 149 指纹链冲突）。
- 对方不稳定的删笔记接口（`galaxy/creator/note/delete` 404）建议不做或仅做实验性标注。
