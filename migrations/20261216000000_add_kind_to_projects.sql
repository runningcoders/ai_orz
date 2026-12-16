-- 项目类型字段化：`kind` 区分「普通项目」与「Reflex 工作区」，后续扩展更多项目
-- 类型只需新增枚举值。项目 tags 回归纯用户标签，不再承担类型判据。
--
-- - `normal`（默认）：普通项目
-- - `reflex`：Reflex 工作区项目（运行时按 (user, agent) 复用创建）
--
-- 存量回填等价旧判据 `is_reflex_project`（name 前缀 `Reflex · ` 或 tags 含 `reflex`）。
-- 注意 `instr(...) = 1` 大小写敏感，与 Rust `starts_with` 对齐（不使用 LIKE：
-- SQLite 的 LIKE 对 ASCII 大小写不敏感，会把小写前缀误判为 Reflex）。
-- 回填后项目 tags 中的 `reflex` 是历史类型标记，一并移除（任务 tags 不动）。

ALTER TABLE projects ADD COLUMN kind TEXT NOT NULL DEFAULT 'normal';

UPDATE projects
SET kind = 'reflex'
WHERE instr(name, 'Reflex · ') = 1
   OR (
       json_valid(tags)
       AND EXISTS (SELECT 1 FROM json_each(projects.tags) WHERE json_each.value = 'reflex')
   );

-- 加 json_valid 守卫：tags 是自由文本列，历史脏数据（非 JSON）不应让整条迁移失败
UPDATE projects
SET tags = (
    SELECT COALESCE(json_group_array(value), '[]')
    FROM json_each(projects.tags)
    WHERE value != 'reflex'
)
WHERE json_valid(tags)
  AND EXISTS (SELECT 1 FROM json_each(projects.tags) WHERE json_each.value = 'reflex');

CREATE INDEX IF NOT EXISTS idx_projects_kind ON projects (kind);
