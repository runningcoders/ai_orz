-- 列名中性化：同一列既存规则树 JSON，也存动态脚本源码。
--
-- 原名 `tree_json` 预设了「一定是 JSON 树」，加 kind 后已不成立（kind=script 时
-- 是 rhai 源码纯文本）。改名为 `body`，读侧按 kind 解释内容，不再靠列名暗示格式。
--
-- 两张表口径保持一致：policy_sets（可执行根）、rule_fragments（可复用子树）。

ALTER TABLE policy_sets RENAME COLUMN tree_json TO body;
ALTER TABLE rule_fragments RENAME COLUMN tree_json TO body;
