//! 音色风格（嘴巴 TTS 的标准业务配置）
//!
//! # 业务标准配置 vs 协议参数
//!
//! 业务层（Agent `runtime_config.voice` / API DTO / 前端表单）只表达**语义档位**
//! （「温柔女声」「活泼女声」……），不出现任何厂商音色标识（`Serena` / `Cherry`）。
//! 具体下游 `input.voice` 参数由协议层翻译：
//! `pkg::adapter::audio::resolve_tts_voice` 按 provider 厂商把档位映射为实际音色名，
//! 厂商/模型没有对应档位时回落该模型在 provider 配置里的默认 `voice`。
//!
//! 这样切换或兜底到别的 TTS 模型时：
//! - Agent 配置不需要改（标准档位仍然有效）；
//! - 翻译表随协议层新增厂商而扩展，上层 DTO、存储、前端选项一处不动；
//! - 与 Provider 级 `config.voice`（模型默认音色）职责分离：一个是业务偏好，
//!   一个是模型版本系必填的协议参数。
//!
//! 未来新增标准档位（如「沉稳男声」）：在此枚举追加变体 + 在协议层的翻译表补映射；
//! 存量 JSON 缺字段自动兼容（`Option::None` = 跟随模型默认音色）。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// 音色风格：嘴巴（TTS）的标准业务配置档位
///
/// 序列化为 snake_case 字符串（如 `"gentle_female"`），前后端与持久化共用同一份。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum VoiceStyle {
    /// 温柔女声（声线柔和平缓）
    GentleFemale,
    /// 活泼女声（开朗明亮、有朝气）
    LivelyFemale,
    /// 甜美女声（偏年轻/甜美系）
    SweetFemale,
    /// 温暖男声（阳光温和的青年男声）
    WarmMale,
}

impl VoiceStyle {
    /// 全部标准档位（前端选项顺序以此为准）
    pub const ALL: &'static [VoiceStyle] = &[
        VoiceStyle::GentleFemale,
        VoiceStyle::LivelyFemale,
        VoiceStyle::SweetFemale,
        VoiceStyle::WarmMale,
    ];

    /// 线缆编码（与 serde snake_case 表示一致，供前端 select 值用）
    pub const fn code(self) -> &'static str {
        match self {
            VoiceStyle::GentleFemale => "gentle_female",
            VoiceStyle::LivelyFemale => "lively_female",
            VoiceStyle::SweetFemale => "sweet_female",
            VoiceStyle::WarmMale => "warm_male",
        }
    }

    /// 中文展示名（前端选项文案）
    pub const fn label(self) -> &'static str {
        match self {
            VoiceStyle::GentleFemale => "温柔女声",
            VoiceStyle::LivelyFemale => "活泼女声",
            VoiceStyle::SweetFemale => "甜美女声",
            VoiceStyle::WarmMale => "温暖男声",
        }
    }

    /// 从线缆编码解析（空串/未知值 → `None`，即跟随模型默认）
    pub fn from_code(code: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|s| s.code() == code)
    }
}

#[cfg(test)]
mod voice_style_tests {
    use super::*;

    /// 编码/展示名一一对应，且 serde 线缆表示与 `code()` 完全一致
    #[test]
    fn code_label_and_serde_stay_in_sync() {
        let mut codes: Vec<&str> = Vec::new();
        for &style in VoiceStyle::ALL {
            assert_eq!(VoiceStyle::from_code(style.code()), Some(style));
            assert!(!style.label().is_empty());
            let json = serde_json::to_string(&style).unwrap();
            assert_eq!(json, format!("\"{}\"", style.code()));
            let parsed: VoiceStyle = serde_json::from_str(&json).unwrap();
            assert_eq!(parsed, style);
            codes.push(style.code());
        }
        codes.sort_unstable();
        codes.dedup();
        assert_eq!(codes.len(), VoiceStyle::ALL.len(), "线缆编码不得重复");
        assert_eq!(VoiceStyle::from_code(""), None);
        assert_eq!(VoiceStyle::from_code("unknown"), None);
    }
}
