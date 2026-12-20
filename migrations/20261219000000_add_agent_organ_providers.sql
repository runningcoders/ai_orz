-- Agent 器官 provider 绑定：小脑 / 耳朵 / 嘴巴（均可选，NULL = 跟随全局默认）
--
-- - cerebellum_provider_id：小脑（Decision 能力）provider；未设时 wake_brain 按全局默认
-- - ear_provider_id：耳朵（Asr 能力）provider；未设时 wake_senses 回落能力默认
-- - mouth_provider_id：嘴巴（Tts 能力）provider；未设时 wake_senses 回落能力默认
--
-- 大脑（model_provider_id）本就在列；三列均为可选绑定，存量行保持 NULL 零变化。

ALTER TABLE agents ADD COLUMN cerebellum_provider_id TEXT;
ALTER TABLE agents ADD COLUMN ear_provider_id TEXT;
ALTER TABLE agents ADD COLUMN mouth_provider_id TEXT;
