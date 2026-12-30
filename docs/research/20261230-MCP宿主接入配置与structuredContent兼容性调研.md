# MCP 宿主接入配置与 structuredContent 兼容性调研

- 日期：2026-12-30（第 38 目标轮 / 第 41 次自我迭代）
- 调研方式：检索 GitHub 上 Claude Desktop / Claude Code / MCP 客户端在 Windows 下配置 MCP server 的真实 issue，以及 MCP 2025-06-18 新增 `structuredContent`/`outputSchema` 后的客户端兼容问题；对照本地 `src/main.rs:113-129`、`src/cli_args.rs:93`、`src/mcp.rs` 的 `tool_ok`/`tool_definitions`。

## 检索词与参考链接
- 检索词：`claude_desktop_config.json windows MCP server command npx "cmd" "/c" path escaping issue site:github.com`、`"structuredContent" and "content" both MCP token duplicate twice client compatibility issue github`
- 参考链接：
  1. `modelcontextprotocol/servers` Issue #447（Windows 配置文件反斜杠、空格路径与 `cmd /c` 包装问题）：`https://github.com/modelcontextprotocol/servers/issues/447`
  2. `anthropics/claude-code` Issue #25111（`claude mcp add` 在 Windows Git Bash 下把 `cmd /c` 的 `/c` 展开成 `C:/`）：`https://github.com/anthropics/claude-code/issues/25111`
  3. `QwenLM/qwen-code` Issue #18853（`MCP: duplicate tool result when structuredContent and compatibility JSON text differ in escaping`）：`https://github.com/QwenLM/qwen-code/issues/18853`（原文摘要：按规范同时返回 `structuredContent` 和序列化 JSON 文本块时，`transformMcpContentToParts()` 只在两种序列化字节完全一致时去重，否则同一份负载会被重复投递给模型两份）
  4. MCP 2025-06-18 规范中文解读与 `structuredContent`/`outputSchema` 说明：`https://blog.csdn.net/weixin_44604586/article/details/148763910`、`https://bigolab.com/guides/14521-mcp-2-0-structured-content-output-schema-guide`

## 本地源码核查
- `src/cli_args.rs:93` 当前 `MCP_SPEC`：`bool_flags: &[]`, `value_flags: &["max-requests"]`, `max_positionals: 0`。`mcp --selftest` 会作为未知 flag 被 `parse_or_report` 拒绝退 2 且 stdout 为空（§20.1 明确写「`mcp --selftest` 保持既有入口严格规则」）。
- `src/main.rs:113-129` `cmd_mcp_args` 解析 `--max-requests`（非负整数，超 500 打印 warn 封顶为 500），随后调用 `xhs_cli::mcp::cmd_mcp(env, max).await` 进入 MCP stdio 循环。
- `src/mcp.rs` `DEFAULT_MAX_REQUESTS = 100`；`tool_ok(value)` 返回 `{"content":[{"type":"text","text":text}],"isError":false}`；`tool_definitions()` 当前仅含 `name`/`description`/`inputSchema`（按第 40 章再加 `annotations`）。

## 可复用做法
- **原生二进制免 `cmd /c` 包装**：原生 `.exe` 可执行程序在 MCP 配置中直接作为 `"command"`，参数放 `"args"` 数组。避免包装批处理 shell 带来的反斜杠转义、`/c`→`C:/` MSYS 路径污染问题。
- **打印配置而非自动写配置（Dry-run Config Output）**：CLI 提供 `mcp --print-config` 打印格式化好的 `mcpServers` JSON 片段，命令字段指向真实的可执行文件绝对路径（统一正斜杠避免 JSON 反斜杠双重转义迷惑），绝不自动修改用户的 Claude Desktop / Cursor 全局配置文件（防覆盖用户已有其它 MCP 配置）。
- **谨慎引入 `structuredContent` 与 `outputSchema`**：只有确定了稳定不变的 schema 且无「截断文本回退」时才适合上 `outputSchema`；同时返回 `content` 文本和 `structuredContent` 在部分客户端上会导致内容重复两份发给 LLM，纯文本 JSON `content` 依然是各模型兼容性最好、token 最紧凑的方式。