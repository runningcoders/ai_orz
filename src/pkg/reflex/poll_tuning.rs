//! poll 调参的分层策略：固定场景表（纯函数直判）+ 小脑兜底（分钟级节流）。
//!
//! ⚠️ 配置类型与判定函数同在 pkg：纯算法 / 常量下沉 pkg，models 只引用类型，
//! 不产生 pkg→models 的反向边。
//!
//! 分层口径（由 [`resolve_poll_tune`] 一次判定）：
//! - 无配置 / 开关关闭 ⇒ [`PollTuneResolution::Disabled`]，完全不调，靠产物基线。
//!   这是**默认行为**：旧产物不配 `poll_tune` 就不再每秒问小脑。
//! - facts 命中固定场景 ⇒ [`PollTuneResolution::SceneHit`]，直接用该场景间隔，零 LLM。
//! - 未命中（动态范围 / 突发意外）⇒ [`PollTuneResolution::NeedCerebellum`]，才走小脑，
//!   且由调用方按 `min_gap_ms`（分钟级）节流——「两次判断不能过近」。

use std::collections::BTreeMap;
use std::collections::HashMap;

use serde::{Deserialize, Serialize};

/// 两次判断（场景命中或小脑裁决）的默认最小间隔：1 分钟。
pub const DEFAULT_POLL_TUNE_MIN_GAP_MS: u64 = 60_000;
/// 最小间隔下限：5s。再短就退回「每秒轮询烧 LLM」的老问题。
pub const MIN_POLL_TUNE_GAP_MS: u64 = 5_000;
/// 最小间隔上限：10min，防止配置失误让会话长期不响应场景切换。
pub const MAX_POLL_TUNE_GAP_MS: u64 = 600_000;
/// 间隔范围缺省 [100ms, 60s]：下限对齐 `ReflexPollSpec`，上限防静默假死。
pub const DEFAULT_POLL_TUNE_BOUNDS_MS: [u64; 2] = [100, 60_000];

fn default_min_gap_ms() -> u64 {
    DEFAULT_POLL_TUNE_MIN_GAP_MS
}

fn default_bounds_ms() -> [u64; 2] {
    DEFAULT_POLL_TUNE_BOUNDS_MS
}

/// 一条「固定场景 → 间隔」规则。
///
/// `when` 是对 facts 的**精确等值**匹配（键来自游戏协议声明的重点字段 / `source` /
/// `kind`）。全部键值相等才算命中；动态范围写不进精确匹配，自然落到小脑兜底。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PollTuneSceneRule {
    /// 场景名（trace 归因用，如 `开局` / `对局中` / `结算`）
    pub name: String,
    /// 匹配条件：facts 键值精确相等。空条件视为兜底场景（恒命中）。
    #[serde(default)]
    pub when: BTreeMap<String, serde_json::Value>,
    /// 命中后的目标间隔毫秒（最终会钳到 `bounds_ms`）
    pub interval_ms: u64,
}

/// poll 调参策略（产物层声明，大脑在理解游戏时写）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PollTuneSpec {
    /// 总开关：是否启用主动调参。false / 缺失 ⇒ 完全不调，靠产物 `poll.interval_ms` 基线。
    #[serde(default)]
    pub enabled: bool,
    /// 两次判断之间的最小间隔毫秒，钳到 [5s, 10min]，缺省 60s（分钟级）。
    #[serde(default = "default_min_gap_ms")]
    pub min_gap_ms: u64,
    /// 间隔允许范围 [min, max]，所有来源（场景表 / 小脑）统一钳制，缺省 [100, 60000]。
    #[serde(default = "default_bounds_ms")]
    pub bounds_ms: [u64; 2],
    /// 固定场景表：声明序即优先级，首个命中生效；空表 ⇒ 一律走小脑兜底。
    #[serde(default)]
    pub scenes: Vec<PollTuneSceneRule>,
}

impl PollTuneSpec {
    /// 有效最小间隔：钳到 [5s, 10min]。
    pub fn effective_min_gap_ms(&self) -> u64 {
        self.min_gap_ms
            .clamp(MIN_POLL_TUNE_GAP_MS, MAX_POLL_TUNE_GAP_MS)
    }

    /// 有效范围：保证下界 ≤ 上界，各自再钳到合理绝对边界。
    pub fn effective_bounds_ms(&self) -> [u64; 2] {
        let lo = self.bounds_ms[0].clamp(100, 60_000);
        let hi = self.bounds_ms[1].clamp(lo, 3_600_000);
        [lo, hi]
    }

    /// 把任意来源的间隔钳到声明范围。
    pub fn clamp_interval_ms(&self, interval_ms: u64) -> u64 {
        let [lo, hi] = self.effective_bounds_ms();
        interval_ms.clamp(lo, hi)
    }
}

/// 分层判定结果：这一帧该怎么调 poll 间隔。
#[derive(Clone, Debug, PartialEq)]
pub enum PollTuneResolution {
    /// 开关关闭 / 无配置：完全不调，维持产物基线。
    Disabled,
    /// 命中固定场景：直接用该间隔（已钳到 bounds），零 LLM、无阈值判断。
    SceneHit { scene: String, interval_ms: u64 },
    /// 未命中固定场景（动态范围 / 突发）：需要小脑兜底，调用方按 min_gap 节流。
    NeedCerebellum,
}

/// 纯函数：给 facts + 策略，判定本帧的调参路径。
///
/// - facts 只取协议声明的重点字段（+ `source`/`kind`），框架不猜结构；
/// - 场景表按声明序匹配，首个命中即返回，`when` 要求键值精确相等；
/// - 命中场景的间隔统一钳到 `bounds_ms`；未命中才交小脑。
///
/// 不读时钟、不查库、不产生副作用，可在工具 / 脚本里直接复用。
pub fn resolve_poll_tune(
    facts: &HashMap<String, serde_json::Value>,
    spec: Option<&PollTuneSpec>,
) -> PollTuneResolution {
    let Some(spec) = spec else {
        return PollTuneResolution::Disabled;
    };
    if !spec.enabled {
        return PollTuneResolution::Disabled;
    }
    for rule in &spec.scenes {
        if rule
            .when
            .iter()
            .all(|(key, expected)| facts.get(key).is_some_and(|actual| actual == expected))
        {
            return PollTuneResolution::SceneHit {
                scene: rule.name.clone(),
                interval_ms: spec.clamp_interval_ms(rule.interval_ms),
            };
        }
    }
    PollTuneResolution::NeedCerebellum
}

#[cfg(test)]
#[path = "poll_tuning_tests.rs"]
mod tests;
