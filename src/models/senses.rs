//! Senses 实体（Agent 的耳朵 / 嘴巴）
//!
//! # 为什么和 `Brain` 平级
//!
//! 大脑 / 小脑是 Agent 的**思考器官**，耳朵 / 嘴巴是 Agent 的**感官器官**——
//! 二者同构：都由 Agent 持有、由各自的 DAL 装配、从 provider 配置对象现场造 DAO。
//!
//! - `Brain` 持 `model_provider` / `cerebellum` 的 `ModelProviderPo`（配置对象，非 DAO）
//! - `Senses` 持 `ear` / `mouth` 的 `ModelProviderPo`（配置对象，非 DAO）
//!
//! **本模块只放配置对象**：`ModelProviderPo` 是 models 层的 PO，models 层不能依赖
//! DAO，正如 `Brain` 不能持有 `Arc<dyn CortexDao>`。真正的 DAO 由 `SensesDal` 在调用
//! 时用这里的 PO 现场构造（对称 `BrainDal::think` 里的 `registry().chat_dao(provider)`）。
//!
//! # 装配口径
//!
//! `wake_senses` 装配时按 `AgentPo` 的 `ear_provider_id` / `mouth_provider_id` 解析
//! 绑定 provider，未绑定或失效时按 `capability=Asr/Tts` 回落全局默认 provider 填入
//! `ear`/`mouth`（对称 `wake_brain` 里的小脑绑定/默认兜底）。
//!
//! `voice_style` 是 Agent `runtime_config.voice.style` 的标准业务档位：装配时原样带出，
//! 造 TTS DAO 时交给协议层翻译，**不改写 provider 配置**——因此即使嘴巴走到全局默认
//! 模型，Agent 的音色偏好仍能生效（或由协议层回落模型默认）。

use crate::models::model_provider::ModelProviderPo;
use common::enums::VoiceStyle;

/// Agent 的感官配置（耳朵 ASR + 嘴巴 TTS）
///
/// 与 [`crate::models::brain::Brain`] 对称：Brain 装思考器官，Senses 装感官器官。
/// 只持 provider 配置对象，不持能力 DAO。
#[derive(Clone, Default)]
pub struct Senses {
    /// 耳朵（ASR）provider 配置；`None` = 未装配 / 无可用 provider
    pub ear: Option<ModelProviderPo>,
    /// 嘴巴（TTS）provider 配置；`None` = 未装配 / 无可用 provider
    pub mouth: Option<ModelProviderPo>,
    /// 嘴巴音色风格（标准业务档位，来自 Agent `runtime_config.voice.style`）
    ///
    /// `None` = 跟随 Provider 配置的模型默认音色（`config.voice`）；
    /// Some 时由协议层按厂商翻译成下游 `input.voice`，模型无对应档位则回落模型默认。
    pub voice_style: Option<VoiceStyle>,
}

impl Senses {
    /// 耳朵配置引用（对称 `Brain::model_provider()`）
    pub fn ear(&self) -> Option<&ModelProviderPo> {
        self.ear.as_ref()
    }

    /// 嘴巴配置引用
    pub fn mouth(&self) -> Option<&ModelProviderPo> {
        self.mouth.as_ref()
    }

    /// 是否装配了耳朵
    pub fn has_ear(&self) -> bool {
        self.ear.is_some()
    }

    /// 是否装配了嘴巴
    pub fn has_mouth(&self) -> bool {
        self.mouth.is_some()
    }

    /// 嘴巴音色风格（标准业务档位）
    pub fn voice_style(&self) -> Option<VoiceStyle> {
        self.voice_style
    }
}

impl std::fmt::Debug for Senses {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Senses")
            .field("ear", &self.ear.as_ref().map(|p| &p.id))
            .field("mouth", &self.mouth.as_ref().map(|p| &p.id))
            .field("voice_style", &self.voice_style)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod senses_model_tests {
    use super::*;

    #[test]
    fn default_senses_has_no_organs() {
        let senses = Senses::default();
        assert!(!senses.has_ear());
        assert!(!senses.has_mouth());
        assert!(senses.ear().is_none());
        assert!(senses.mouth().is_none());
        assert!(senses.voice_style().is_none());
    }
}
