# user_posted 扁平结构、搜索用户端点方法与 query 参数源码核查调研

- 日期：2026-12-30（第 32 目标轮 / 第 35 次自我迭代）
- 方法：PyPI 官方 wheel 源码直读交叉验证（ReaJason `xhs==0.2.13` `xhs/core.py`、jackwener `xiaohongshu-cli==0.6.4` `xhs_cli/client_mixins.py` 与 `client.py`）+ 本地 `src/api/search.rs` 与 `src/api/mod.rs` 逐行比对。

## 检索词与参考来源
- 检索词：PyPI 包解包检索 `user_posted`、`user/otherinfo`、`otherinfo`、`search/user_info`、`usersearch`、`homefeed`。包源：`https://pypi.org/pypi/xhs/json`（0.2.13 whl）与 `https://pypi.org/pypi/xiaohongshu-cli/json`（0.6.4 whl）。
- 已核实上游 `_handle_response` 行为：ReaJason `self.get` 与 jackwener `_main_api_get`/`_main_api_post` 在 `data.get("success")` 为真时返回 `data.get("data")`（即 **envelope.data 内层对象**）。所以上游代码里写的 `res["notes"]` / `res["user_info_dtos"]`，在本项目 `get_api_typed`/`post_api_typed`（返回**完整 envelope**）下对应取值路径为 `v["data"]["notes"]` / `v["data"]["user_info_dtos"]`。

## 源码核查事实清单

### 1. `user_posted`（用户主页笔记列表）真实参数与返回结构
- ReaJason `get_user_notes` 原文：
  `uri = "/api/sns/web/v1/user_posted"`，`params = {"num": 30, "cursor": cursor, "user_id": user_id, "image_scenes": "FD_WM_WEBP"}`，`return self.get(uri, params)`。
- jackwener `get_user_notes` 原文：
  `self._main_api_get("/api/sns/web/v1/user_posted", {"num": 30, "cursor": cursor, "user_id": user_id, "image_scenes": "FD_WM_WEBP"})`。
- 两家上游结论完全一致：
  1. **主用 v1 `/api/sns/web/v1/user_posted`**，两家都未使用 `/api/sns/web/v2/user_posted`！
  2. query 参数键为 `num=30`、`cursor`、`user_id`、`image_scenes="FD_WM_WEBP"`（用 `image_scenes`，不是 `image_formats`；也**不带 `xsec_token`/`xsec_source`**）。
  3. 返回结构（ReaJason docstring 原文）：`{cursor:"", has_more:true, notes:[{cover:{}, display_title:"", interact_info:{}, note_id:"", type:"video"}]}`——**列表在 `data.notes`（不是 `data.items`）**，且每条笔记是**扁平对象**：`note_id`（不是 `id`）、`display_title`（直接在元素顶层，不在 `note_card` 内）、`interact_info`、`cover`、`type`、`xsec_token`。自己看自己主页时 `user` 字段可能省略（作者即自己）。
  4. ReaJason `get_user_all_notes` 会逐篇再调 `get_note_by_id(note_id)` 拉详情来补字段（遇到 `NOTE_ABNORMAL`/`NOTE_SECRETE_FAULT` 错误 `continue` 忽略），把列表结果里的 ID 逐个查详情。本工具**严禁**照搬这种逐篇详情补全策略（主页 N 篇就多发 N 次详情请求极易触发风控）。

### 2. `user/otherinfo`（用户资料）参数
- ReaJason `get_user_info`：`GET /api/sns/web/v1/user/otherinfo`，params `{"target_user_id": user_id}`（键名是 `target_user_id`，不是 `user_id`）。
- jackwener `get_user_info`：同样 `GET /api/sns/web/v1/user/otherinfo` 带 `{"target_user_id": user_id}`。

### 3. 用户搜索的两个接口精确端点与 body
- `/web_api/sns/v1/search/user_info`（ReaJason 名 `get_suggest_ats` 发布时 @ 人联想接口，jackwener `search_users` 也用它）：
  - 方法：**POST**，走主站 `edith` host（jackwener `_creator_host` 只对 `/api/galaxy/` 前缀用 creator host，其余包括此路径用 `EDITH_HOST`；ReaJason 直接 `self.post` 标准主站 Origin）。
  - body（ReaJason 与 jackwener 一致）：`{"keyword": keyword, "search_id": str(int(time.time() * 1000)), "page": {"page_size": 20, "page": 1}}`——**没有 `"suggestion": false` 字段**。
  - 响应内层：`data.user_info_dtos`（jackwener 代码里 `["user_info_dtos"]` 即取此键）。
- `/api/sns/web/v1/search/usersearch`（主站网页用户搜索）：
  - 方法：**POST（两家都是 `self.post`，绝不是 GET！）**。
  - body（ReaJason `get_user_by_keyword` 原文）：
    `{"search_user_request": {"keyword": keyword, "search_id": get_search_id(), "page": page, "page_size": page_size, "biz_type": "web_search_user", "request_id": f"{int(round(time.time()))}-{int(round(time.time() * 1000))}"}}`——外层必须包 **`search_user_request`** 对象！
  - jackwener 快照显示字段同为 `note_id` 等风格；综合测试兼容解析 `data.user_info_dtos` 与 `data.search_user_dtos` 双候选数组（以非空/存在数组优先）。