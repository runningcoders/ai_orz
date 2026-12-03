//! 反射快通道的决策结果（pkg 值对象，domain 产生、宿主消费）。
//!
//! ⚠️ 这里只搬运「决策了什么 / 从哪来 / 置信度如何」，不解释具体游戏语义：
//! `action_key` 是 `GameAction::action_key()` 的协议 binding key，由 domain
//! 写完，宿主只透传给输出事件与前端。

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// 一次反射决策的 trace 定位：会话 ID + 会话内决策轮次。
///
/// `session_id` 是一次 reflex 会话的唯一 run_id（与思考轨迹的 run_id 同语义），
/// `round` 是该会话内第几次实时决策（1-based）。会话重建会换新的 session_id，
/// 因此轨迹天然按「一次进入 reflex → 退出/重建」分段，不会把两段操作混成一条。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReflexTraceContext {
    pub session_id: String,
    pub round: usize,
}

/// 决策来源：快判直返 / 小脑裁决 / 小脑降级回退规则集首候选。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReflexDecisionSource {
    Ruleset,
    Cerebellum,
    Fallback,
}

impl ReflexDecisionSource {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Ruleset => "ruleset",
            Self::Cerebellum => "cerebellum",
            Self::Fallback => "fallback",
        }
    }
}

/// 低置信度阈值：小脑裁决的可信度低于此值时，标记为「待反思场景」。
///
/// 这类决策是反思链路的原料：快通道照常执行，同时把场景快照透出到输出事件，
/// 由旁路大脑在后续反思里捞出来复盘（规则集为什么没覆盖 / 手册该怎么补）。
pub const REFLECTION_CONFIDENCE_THRESHOLD: f32 = 0.6;

/// 一次实时刺激的最终决策。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReflexDecision {
    /// 协议 binding key（如 `game_action_move.up`）
    pub action_key: String,
    /// 产生该动作的路径
    pub source: ReflexDecisionSource,
    /// 规则集给出的全部命中候选（去重后按优先级从高到低）
    pub candidates: Vec<String>,
    /// 每个候选的声明优先级明细（action_key + 优先级数字），供反思归因
    pub ranked_candidates: Vec<(String, usize)>,
    /// 小脑选中项的置信度；规则集直返时为空
    pub confidence: Option<f32>,
    /// 小脑返回的全部选项权重；规则集直返时为空
    pub weights: BTreeMap<String, f32>,
    /// 低置信度场景标记：值得后续反思复盘（快通道不因此改变执行）
    pub needs_reflection: bool,
}

impl ReflexDecision {
    /// 规则集快判直返：最高优先级动作 + 全部命中候选（按优先级升序）。
    pub fn from_ruleset(action_key: impl Into<String>, ranked: Vec<(String, usize)>) -> Self {
        let candidates = ranked.iter().map(|(key, _)| key.clone()).collect();
        Self {
            action_key: action_key.into(),
            source: ReflexDecisionSource::Ruleset,
            candidates,
            ranked_candidates: ranked,
            confidence: None,
            weights: BTreeMap::new(),
            needs_reflection: false,
        }
    }

    /// 小脑降级：规则集给了候选但小脑不可用，用第一个候选兜底。
    pub fn fallback(ranked: &[(String, usize)]) -> Option<Self> {
        let (action_key, _) = ranked.first()?;
        Some(Self {
            action_key: action_key.clone(),
            source: ReflexDecisionSource::Fallback,
            candidates: ranked.iter().map(|(key, _)| key.clone()).collect(),
            ranked_candidates: ranked.to_vec(),
            confidence: None,
            weights: BTreeMap::new(),
            needs_reflection: true, // 小脑不可用本身就是要复盘的场景
        })
    }

    /// 小脑裁决：选中项 + 全部选项权重 + 低置信度反思标记。
    pub fn from_cerebellum(
        action_key: impl Into<String>,
        ranked: Vec<(String, usize)>,
        confidence: f32,
        weights: BTreeMap<String, f32>,
    ) -> Self {
        Self {
            action_key: action_key.into(),
            source: ReflexDecisionSource::Cerebellum,
            candidates: ranked.iter().map(|(key, _)| key.clone()).collect(),
            ranked_candidates: ranked,
            confidence: Some(confidence),
            weights,
            needs_reflection: confidence < REFLECTION_CONFIDENCE_THRESHOLD,
        }
    }
}
