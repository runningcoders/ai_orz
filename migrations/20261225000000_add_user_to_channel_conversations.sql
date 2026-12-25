-- 外部会话绑定：私聊会话 ↔ 用户（user_id）
--
-- 背景：「私聊绑用户」落地——p2p 会话可以绑定到系统用户（user_id），
-- 出站定向（sender ↔ user 的 P2P 绑定直发）以本列为落点。
-- - user_id：NULL = 未绑定；p2p 会话 ↔ 用户。可空、无默认值。
-- - 零回填：存量会话一律 NULL（AMan 2026-12-25 拍板 C-4），不做数据清洗。
-- - 与 project_id 同不变量：入站 upsert 永不覆盖用户绑定（只有显式 set_user 能改）。
-- - 与 chat_type 正交：p2p 是形状，user_id 是归属；不因绑了用户改 chat_type。

ALTER TABLE message_channel_conversations ADD COLUMN user_id TEXT;

CREATE INDEX IF NOT EXISTS idx_mcc_user
    ON message_channel_conversations (user_id);
