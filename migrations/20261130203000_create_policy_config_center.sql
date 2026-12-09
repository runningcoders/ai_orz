-- 策略配置中心：把原先写死在代码里的判定逻辑外置成可动态编辑的规则。
--
-- 三层结构（从上到下：按名取用的执行单位 → 可复用子树 → 原子判定）：
--   policy_sets        根树，调用方按 name 取用执行
--   rule_fragments     可复用子树，支持父兜底/子差异
--   policy_definitions 算子 + 参数，最小复用单元
--
-- ⚠️ 关键约定：
-- 1. `tree_json` / `params_json` 里的 `Ref(name)` 只在配置态存在；装载期递归
--    展开成纯 Check/Policy/Act 树后才交给引擎，运行时零 I/O。
-- 2. name 三表联合唯一（由装载期校验，不用 FK——跨版本/跨库/跨技能附件）。
-- 3. `required_facts` 由装载期扫描 tree_json 自动写回，非手写；pull 模型下
--    只做诊断，不作为前置门槛。
-- 4. `kind` 是开放字符串，由算子注册表决定谁认识它；Agent 可注册新 kind，
--    不认识的装载期只告警不报错，故不设 CHECK 约束。
-- 5. `version` 只标记不存历史；回滚靠重新 upsert 旧 JSON。

CREATE TABLE IF NOT EXISTS policy_definitions (
    id             TEXT NOT NULL PRIMARY KEY,
    name           TEXT NOT NULL UNIQUE,
    kind           TEXT NOT NULL,
    params_json    TEXT NOT NULL DEFAULT '{}',
    required_facts TEXT NOT NULL DEFAULT '[]',
    domain_tags    TEXT NOT NULL DEFAULT '[]',
    description    TEXT NOT NULL DEFAULT '',
    version        INTEGER NOT NULL DEFAULT 1,
    status         INTEGER NOT NULL DEFAULT 1,
    created_at     INTEGER NOT NULL DEFAULT (CAST(strftime('%s','now') * 1000 AS INTEGER)),
    updated_at     INTEGER NOT NULL DEFAULT (CAST(strftime('%s','now') * 1000 AS INTEGER)),
    created_by     TEXT,
    updated_by     TEXT
) STRICT;

CREATE TABLE IF NOT EXISTS rule_fragments (
    id             TEXT NOT NULL PRIMARY KEY,
    name           TEXT NOT NULL UNIQUE,
    tree_json      TEXT NOT NULL,
    required_facts TEXT NOT NULL DEFAULT '[]',
    domain_tags    TEXT NOT NULL DEFAULT '[]',
    description    TEXT NOT NULL DEFAULT '',
    version        INTEGER NOT NULL DEFAULT 1,
    status         INTEGER NOT NULL DEFAULT 1,
    created_at     INTEGER NOT NULL DEFAULT (CAST(strftime('%s','now') * 1000 AS INTEGER)),
    updated_at     INTEGER NOT NULL DEFAULT (CAST(strftime('%s','now') * 1000 AS INTEGER)),
    created_by     TEXT,
    updated_by     TEXT
) STRICT;

CREATE TABLE IF NOT EXISTS policy_sets (
    id             TEXT NOT NULL PRIMARY KEY,
    name           TEXT NOT NULL UNIQUE,
    tree_json      TEXT NOT NULL,
    output_kind    TEXT NOT NULL DEFAULT 'bool',
    required_facts TEXT NOT NULL DEFAULT '[]',
    domain_tags    TEXT NOT NULL DEFAULT '[]',
    description    TEXT NOT NULL DEFAULT '',
    version        INTEGER NOT NULL DEFAULT 1,
    status         INTEGER NOT NULL DEFAULT 1,
    created_at     INTEGER NOT NULL DEFAULT (CAST(strftime('%s','now') * 1000 AS INTEGER)),
    updated_at     INTEGER NOT NULL DEFAULT (CAST(strftime('%s','now') * 1000 AS INTEGER)),
    created_by     TEXT,
    updated_by     TEXT
) STRICT;

CREATE INDEX IF NOT EXISTS idx_policy_defs_kind ON policy_definitions (kind);
CREATE INDEX IF NOT EXISTS idx_policy_defs_domain ON policy_definitions (domain_tags);
CREATE INDEX IF NOT EXISTS idx_fragments_domain ON rule_fragments (domain_tags);
CREATE INDEX IF NOT EXISTS idx_policy_sets_domain ON policy_sets (domain_tags);
