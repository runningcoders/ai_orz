-- 回填历史消息缺失的 organization_id
--
-- 背景：专注模式旁路大脑构造的系统 ctx 只带了 user/project/task，漏了
-- organization_id；send_to_user 落库时因此写入 NULL。SSE 实时推送只看
-- root_user_id，消息能即时上屏；刷新后 list_messages 强制按 ctx.organization_id
-- 过滤，这些行被过滤掉，表现为「刷新后消息不见了」。
--
-- 修复落库侧（系统 ctx 补 organization_id）后，仍需回填存量行，否则这些
-- 消息永远查不出来。归属用户优先取 root_user_id，其次按收发角色兜底。

UPDATE messages
SET organization_id = COALESCE(
    (
        SELECT u.organization_id
        FROM users u
        WHERE u.id = CASE
            WHEN messages.root_user_id IS NOT NULL AND messages.root_user_id != '' THEN messages.root_user_id
            WHEN messages.from_role = 0 THEN messages.from_id
            WHEN messages.to_role = 0 THEN messages.to_id
            ELSE ''
        END
          AND u.organization_id IS NOT NULL
          AND u.organization_id != ''
    ),
    (
        SELECT u.organization_id
        FROM users u
        WHERE u.id = messages.from_id
          AND messages.from_role = 0
          AND u.organization_id IS NOT NULL
          AND u.organization_id != ''
    ),
    (
        SELECT u.organization_id
        FROM users u
        WHERE u.id = messages.to_id
          AND messages.to_role = 0
          AND u.organization_id IS NOT NULL
          AND u.organization_id != ''
    ),
    (
        SELECT u.organization_id
        FROM users u
        WHERE u.id = messages.created_by
          AND u.organization_id IS NOT NULL
          AND u.organization_id != ''
    )
)
WHERE organization_id IS NULL OR organization_id = '';
