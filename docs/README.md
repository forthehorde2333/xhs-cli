# 文档索引

本目录收 xhs-cli 的设计决策、实现报告与调研笔记；面向用户的用法说明见仓库根 [README.md](../README.md)。

## 目录

- [`adr/`](adr/README.md)：架构决策记录（ADR）。只放**决策**与取舍理由，实施细节与验证步骤进 `reports/`；Accepted 后不再修改，改变决定就新建一份并在两份 Status 互相标注。
- [`reports/`](reports/README.md)：实现报告与复查报告。记录每轮改动的目标、落点（文件/行号）、验证结果与遗留项。
- `research/`：调研笔记（`YYYYMMDD-主题.md`），记录检索词、参考链接与可复用做法。**已在本地 `.gitignore`（`.gitignore:7`），不随仓库提交**，仅本机留存。
- `superpowers/`：设计规格与实施计划（specs / plans / extracts）。**同样已本地 gitignore（`.gitignore:6`）**，不随仓库提交。
- `assets/`：文档用图（如 `assets/xhs-cli-demo.png`）。

## 维护约定

- 新建 ADR 时同步在 [`adr/README.md`](adr/README.md) 加一行索引；新建报告同理更新 [`reports/README.md`](reports/README.md)。
- 文档与代码现状不符即视为未维护：本轮改了代码、配置或目录结构，收尾前同步更新受影响文档。
