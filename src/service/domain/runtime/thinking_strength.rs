//! 思考强度**确定性取值口径**（配置基准 + 默认建议值）
//!
//! 小脑「判思考强度」那半支（`select` / `policy` / `render_strength_context` / `StrengthSlot`
//! 等）随图引擎下线一起移除：soma 慢通路只有单段思考会话，不再有跨节点复用的强度裁决槽。
//! 现在只剩两个确定性取值口，供 `assembly` / `settle` / `reflex_brain` 装配 `ModelCallOptions`：
//!
//! ```text
//! base     = Agent 覆盖 → Provider 基准 → DEFAULT(50)    （配置权威）
//! fallback = base.offset(场景固定偏移 + 意图动态偏移)     （默认建议值）
//! ```
//!
//! Provider 未配置 `thinking_intensity` 时保持 `None`（能力开关关闭，请求体不下发）——
//! 该判断在各装配点（`assembly::default_call_options` 等）完成，本模块只提供取值。

use crate::models::brain::Brain;
use common::enums::ThinkingIntensity;

/// **默认建议值 / 兜底值**：配置基准 + 场景固定偏移 + 意图动态偏移
///
/// 是「没有小脑裁决时下发的值」，不被当作任何折算锚点：越界由
/// [`ThinkingIntensity::offset`] 饱和钳制到 0–100。
pub(crate) fn strength_fallback(
    base: ThinkingIntensity,
    fixed_offset: i32,
    dynamic_offset: i32,
) -> ThinkingIntensity {
    base.offset(fixed_offset + dynamic_offset)
}

/// 配置基准的**唯一取值口**：Agent 覆盖 → Provider 基准 → DEFAULT(50)
///
/// 装配点（`assembly` / `settle` / `reflex_brain`）共用这一处，禁止各写一遍取值链：
/// 两处漂移就会出现「题面说的基准」与「实际下发的基准」不是同一个数。
pub(crate) fn strength_base(brain: &Brain) -> ThinkingIntensity {
    brain
        .runtime_config
        .thinking_intensity
        .or_else(|| {
            brain
                .model_provider()
                .and_then(|po| po.thinking_intensity())
        })
        .unwrap_or(ThinkingIntensity::DEFAULT)
}

#[cfg(test)]
#[path = "thinking_strength_tests.rs"]
mod tests;
