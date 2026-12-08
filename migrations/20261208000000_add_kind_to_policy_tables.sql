-- 策略资产统一存储：`kind` 区分「规则集」与「动态脚本」。
--
-- - `policy_sets.kind`：`ruleset`（默认，tree_json 是规则树）| `script`（tree_json 是脚本源码）
-- - `rule_fragments.kind`：同样加列，保持两张树表口径一致；脚本资产只落在 policy_sets。
--
-- 存量记录默认 ruleset，空串读侧也按 ruleset 处理，不需要回填。

ALTER TABLE policy_sets ADD COLUMN kind TEXT NOT NULL DEFAULT 'ruleset';
ALTER TABLE rule_fragments ADD COLUMN kind TEXT NOT NULL DEFAULT 'ruleset';

CREATE INDEX IF NOT EXISTS idx_policy_sets_kind ON policy_sets (kind);
CREATE INDEX IF NOT EXISTS idx_rule_fragments_kind ON rule_fragments (kind);
