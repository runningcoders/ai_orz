-- 外部会话绑定：项目归属 + 会话类型 + 展示名
--
-- 背景：项目绑定外部 IM 群的载体从这里落地（复用既有会话子表，不新表）。
-- - project_id：项目 ↔ 群会话绑定（NULL=未绑定）；改由用户配置控制，
--   入站 upsert 永不覆盖，避免每次收发消息抹掉绑定关系。
-- - chat_type：区分 p2p / group，项目只能选群会话；渠道无关，不依赖平台 ID 前缀。
-- - display_name：群名/备注。入站首次绑定时 best-effort 拉平台群名填入；
--   用户改过的备注（非空）不再被自动同步覆盖。
--
-- 约束来源：会话子表只在入站发送者命中已配置渠道时写入（未命中直接丢弃整条消息），
-- 因此每条群会话本身就证明「群里至少有已注册、配过渠道、且在群里发过言的人」。

ALTER TABLE message_channel_conversations ADD COLUMN project_id TEXT;
ALTER TABLE message_channel_conversations ADD COLUMN chat_type TEXT NOT NULL DEFAULT '';
ALTER TABLE message_channel_conversations ADD COLUMN display_name TEXT;

CREATE INDEX IF NOT EXISTS idx_mcc_project
    ON message_channel_conversations (project_id);
