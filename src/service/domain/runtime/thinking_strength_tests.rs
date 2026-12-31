//! 思考强度确定性取值口径的单测（小脑判强度那半支已随图引擎下线移除）

use super::*;
use crate::models::model_provider::ModelProviderPo;

fn mock_provider() -> ModelProviderPo {
    ModelProviderPo::new(
        "Jev Cerebellum".to_string(),
        common::enums::ProviderType::Jev,
        common::enums::ModelCapability::Decision,
        "jev-latest".to_string(),
        "test-key".to_string(),
        None,
        None,
        "test".to_string(),
    )
}

fn brain_with_base(base: Option<u8>) -> Brain {
    let mut brain = Brain::new_local(
        "agent-1".to_string(),
        "Test Agent".to_string(),
        Default::default(),
        mock_provider(),
        vec![],
    );
    brain.runtime_config.thinking_intensity = base.map(ThinkingIntensity::new);
    brain
}

/// 基准取值链：显式配置赢，未配回落 DEFAULT(50)
#[test]
fn strength_base_follows_config_then_default() {
    assert_eq!(
        strength_base(&brain_with_base(None)),
        ThinkingIntensity::DEFAULT
    );
    assert_eq!(
        strength_base(&brain_with_base(Some(100))),
        ThinkingIntensity::MAX
    );
}

/// 默认建议值 = 配置基准 + 场景固定偏移 + 意图动态偏移，钳制到 0–100
#[test]
fn strength_fallback_includes_scene_and_intent_offsets() {
    assert_eq!(
        strength_fallback(ThinkingIntensity::new(60), 30, 0).score(),
        90
    );
    assert_eq!(
        strength_fallback(ThinkingIntensity::new(60), 0, -20).score(),
        40
    );
    assert_eq!(
        strength_fallback(ThinkingIntensity::new(100), 30, 20).score(),
        100,
        "仍由 ThinkingIntensity::offset 饱和钳制"
    );
}

/// 反例：偏移把基准压到 0 以下 / 抬到 100 以上都被钳在值域内，不越界
#[test]
fn strength_fallback_clamps_at_domain_bounds() {
    assert_eq!(
        strength_fallback(ThinkingIntensity::new(10), -50, -30).score(),
        0
    );
    assert_eq!(
        strength_fallback(ThinkingIntensity::new(95), 30, 30).score(),
        100
    );
}
