//! 反射快通道的决策结果（pkg 值对象，domain 产生、宿主消费）。
//!
//! ⚠️ 这里只搬运「决策了什么 / 从哪来 / 置信度如何」，不解释具体游戏语义：
//! `action_key` 是 `GameAction::action_key()` 的协议 binding key，由 domain
//! 写完，宿主只透传给输出事件与前端。

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Arc;

use crate::pkg::policy::rule_set::game::TERM_ASK_BRAIN;

use super::brain_report::BrainReportState;
use super::change_detector::{ReflexChange, ReflexChangeDetector};
use super::decision_history::ReflexDecisionHistory;
use super::hit_stats::ReflexHitStats;
use super::script::ScriptAction;

/// 一次反射决策的 trace 定位：会话 ID + 策略轮次 + 会话内决策轮次。
///
/// `session_id` 是一次 reflex 会话的唯一基线（进程内随会话生成），
/// `run_id` = `{session_id}_{strategy_round}` 是**当前策略周期**的思考轨迹：
/// 同一套规则 / 产物下所有反射判定与小脑判定共用它；大脑改完策略后轮次 +1，
/// 换一条独立轨迹（不合并成一条，而是按策略分段）。
/// `round` 是该会话内第几次实时决策（1-based）。会话重建会换新的 session_id，
/// 因此轨迹天然按「一次进入 reflex → 退出/重建」分段，不会把两段操作混成一条。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReflexTraceContext {
    pub session_id: String,
    /// 当前策略周期的 trace run_id（`{session_id}_{strategy_round}`）。
    /// 与 `session_id` 分开存：收尾清理 / 会话摘要仍按 session_id 聚合，
    /// 只有逐帧判定与大脑思考写盘用本字段。
    pub run_id: String,
    pub round: usize,
    /// 会话内命中聚合句柄：每帧只改内存，收尾由 domain 一次性写 fact。
    /// 不参与序列化——它只是运行期载体，不是 trace 定位信息。
    #[serde(skip)]
    pub hit_stats: Arc<ReflexHitStats>,
    /// 会话时钟 3 秒节流的结果：本次普通直返帧是否命中抽样窗口。
    /// 宿主判定一次后写入，trace 落盘与 SSE 输出共用，避免两边口径错位。
    /// 不参与序列化——它只是运行期判定，不是 trace 定位信息。
    #[serde(skip)]
    pub sample_due: bool,
    /// 会话内「明显变化」检测句柄：domain 在产出 action_key 后判一次并写入本帧
    /// `change` 字段，SSE 分类直接读它。不参与序列化——运行期载体。
    #[serde(skip)]
    pub change_detector: Arc<ReflexChangeDetector>,
    /// 会话内历史决策窗口 + 场景小脑计数：domain 在决策前读聚合量注入 facts，
    /// 决策后写回本帧 (scene, action)。不参与序列化——运行期载体。
    #[serde(skip)]
    pub decision_history: Arc<ReflexDecisionHistory>,
    /// 本策略版本已反馈大脑的情况：小脑拼上下文时读，判断当前是否属于新情况。
    /// 不参与序列化——运行期载体，实体句柄由 `ReflexSession` 持有。
    #[serde(skip)]
    pub brain_report: Arc<std::sync::Mutex<BrainReportState>>,
}

// 判重句柄是运行期共享状态，不参与轨迹定位的相等性比较（Mutex 无 PartialEq）。
impl PartialEq for ReflexTraceContext {
    fn eq(&self, other: &Self) -> bool {
        self.session_id == other.session_id
            && self.run_id == other.run_id
            && self.round == other.round
            && self.hit_stats == other.hit_stats
            && self.sample_due == other.sample_due
            && self.change_detector == other.change_detector
            && self.decision_history == other.decision_history
    }
}

impl Eq for ReflexTraceContext {}

/// 决策来源：脚本直返 / 小脑裁决 / 降级回退。
/// `Ruleset` / `Fallback` 仅为兼容旧 trace 的反序列化保留，当前不再产出。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReflexDecisionSource {
    /// 动态脚本直接产出动作（主路径）
    Script,
    Ruleset,
    Cerebellum,
    Fallback,
}

impl ReflexDecisionSource {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Script => "script",
            Self::Ruleset => "ruleset",
            Self::Cerebellum => "cerebellum",
            Self::Fallback => "fallback",
        }
    }
}

/// 实时输出的关键帧类型：三类都推 SSE，普通直返帧不推。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReflexFrameKind {
    /// 普通脚本直返的抽样帧：轻量心跳，证明快通道还活着。
    Sample,
    /// 明显变化帧：刺激 kind 突变 / 决策动作相对上一帧切换（框架自动判定）。
    Change,
    /// 真判定帧：大脑介入或脚本自标 `needs_reflection`。
    Decision,
}

impl ReflexFrameKind {
    /// 输出事件的 `output_kind` 稳定字符串（前端按它分流展示）。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sample => "reflex_sample",
            Self::Change => "reflex_change",
            Self::Decision => "reflex_decision",
        }
    }
}

/// 一次决策是否作为关键帧推 SSE，以及按哪型推。
///
/// 优先级：判定帧（大脑介入 / 脚本标 `needs_reflection`）> 变化帧（kind 突变 /
/// 动作切换）> 抽样帧（`sample_due` 命中 3 秒窗口）。三者互斥，一帧只归一型。
/// ⚠️ `sample_due` 由宿主在决策前判定，`change` 由 domain 在产出 action_key 后
/// 判定并写进决策值对象，两处判定各自只做一次，trace 落盘与 SSE 共用。
pub fn classify_frame(sample_due: bool, decision: &ReflexDecision) -> Option<ReflexFrameKind> {
    if !matches!(
        decision.source,
        ReflexDecisionSource::Ruleset | ReflexDecisionSource::Script
    ) || decision.needs_reflection
    {
        Some(ReflexFrameKind::Decision)
    } else if decision.change.is_change() {
        Some(ReflexFrameKind::Change)
    } else if sample_due {
        Some(ReflexFrameKind::Sample)
    } else {
        None
    }
}

/// 大脑介入理由：`needs_brain` 的两类来源，决定宿主给大脑的提示词。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum BrainInterveneReason {
    /// 小脑选了 `brain_intervene`：开局/匹配/结算等非游戏内流程操作。
    #[default]
    FlowOperation,
    /// 规则命中 `reflex.ask_brain`：同场景反复升级小脑，策略本身需要大脑重写。
    StrategyStuck,
}

/// 一次实时刺激的最终决策。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReflexDecision {
    /// 协议 binding key（如 `game_action_move.up`）；始终是主动作，供 trace / SSE 兼容
    pub action_key: String,
    /// 本帧实际下发的**完整动作组**（动作键序列）；单动作时 1 元素。
    /// `#[serde(default)]` 兼容旧轨迹。
    #[serde(default)]
    pub action_keys: Vec<String>,
    /// 脚本给各动作显式附带的参数覆盖（动作键 → JSON 对象）。
    ///
    /// 仅执行期用于与协议 binding 的基础 args 合并；不序列化进 trace / SSE，
    /// 避免参数中的对局敏感值随决策帧外泄。
    #[serde(skip)]
    pub action_args: BTreeMap<String, Value>,
    /// 产生该动作的路径
    pub source: ReflexDecisionSource,
    /// 候选/置信度明细：脚本路径恒为空，仅兼容旧 trace 与 SSE 展示字段。
    pub candidates: Vec<String>,
    pub ranked_candidates: Vec<(String, usize)>,
    pub confidence: Option<f32>,
    pub weights: BTreeMap<String, f32>,
    /// 脚本自标的「值得事后复盘」关键帧；快通道照常执行，只影响推帧与落盘。
    pub needs_reflection: bool,
    /// 小脑判定「这帧不是游戏内动作，需要大脑介入」（开局/匹配/结算等）。
    /// 宿主据此转大脑指导链路，不当游戏动作下发；`#[serde(default)]` 兼容旧轨迹。
    #[serde(default)]
    pub needs_brain: bool,
    /// 大脑介入理由：仅 `needs_brain=true` 时有意义；旧轨迹默认 FlowOperation。
    #[serde(default)]
    pub brain_reason: BrainInterveneReason,
    /// 策略卡住时的场景键 + 该场景累计小脑判定次数（仅 StrategyStuck 有意义）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brain_scene: Option<String>,
    #[serde(default)]
    pub brain_cerebellum_n: i64,
    /// 交给大脑时的现场说明：由脚本自己解析后给出，宿主有它就不再按协议投影猜字段。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brain_hint: Option<String>,
    /// 本帧相对上一帧的明显变化（domain 判定一次后写入，SSE 分类直接读）：
    /// `kind` 突变 = 重要事件触发，`action_key` 变化 = 运动状态切换。
    #[serde(default)]
    pub change: ReflexChange,
}

impl ReflexDecision {
    /// 脚本直返动作组：脚本自己解析游戏输出并给出完整动作序列。
    ///
    /// 候选/优先级恒为空；判据由脚本写进 `reason`，这里只搬运结果。
    pub fn from_script(action_keys: Vec<String>, needs_reflection: bool) -> Self {
        let actions = action_keys
            .into_iter()
            .map(|action_key| ScriptAction {
                action_key,
                args: None,
            })
            .collect();
        Self::from_script_actions(actions, needs_reflection)
    }

    /// 脚本直返动作组（含可选动作参数）。
    pub fn from_script_actions(actions: Vec<ScriptAction>, needs_reflection: bool) -> Self {
        let action_key = actions
            .first()
            .map(|action| action.action_key.clone())
            .unwrap_or_else(|| TERM_ASK_BRAIN.to_string());
        let action_keys = actions
            .iter()
            .map(|action| action.action_key.clone())
            .collect();
        let action_args = actions
            .into_iter()
            .filter_map(|action| action.args.map(|args| (action.action_key, args)))
            .collect();
        Self {
            action_key,
            action_keys,
            action_args,
            source: ReflexDecisionSource::Script,
            candidates: Vec::new(),
            ranked_candidates: Vec::new(),
            confidence: None,
            weights: BTreeMap::new(),
            needs_reflection,
            needs_brain: false,
            brain_reason: BrainInterveneReason::default(),
            brain_scene: None,
            brain_cerebellum_n: 0,
            change: ReflexChange::default(),
            brain_hint: None,
        }
    }

    /// 本帧实际下发的动作键序列；旧轨迹没有 `action_keys` 时回退到主动作。
    pub fn execution_keys(&self) -> Vec<&str> {
        if self.action_keys.is_empty() {
            vec![self.action_key.as_str()]
        } else {
            self.action_keys.iter().map(String::as_str).collect()
        }
    }

    /// 小脑判定需要大脑介入（开局/匹配/结算等非游戏内操作）。
    ///
    /// `action_key` 只是**留痕用的哨兵**，不对应任何游戏动作：宿主读 `needs_brain`
    /// 转大脑指导链路，`execute_action` 查不到协议 binding 天然不执行。
    pub fn brain_intervene(
        action_key: impl Into<String>,
        ranked: Vec<(String, usize)>,
        confidence: f32,
        weights: BTreeMap<String, f32>,
    ) -> Self {
        let action_key = action_key.into();
        Self {
            action_key: action_key.clone(),
            action_keys: vec![action_key],
            action_args: BTreeMap::new(),
            source: ReflexDecisionSource::Cerebellum,
            candidates: ranked.iter().map(|(key, _)| key.clone()).collect(),
            ranked_candidates: ranked,
            confidence: Some(confidence),
            weights,
            needs_reflection: false,
            needs_brain: true,
            brain_reason: BrainInterveneReason::FlowOperation,
            brain_scene: None,
            brain_cerebellum_n: 0,
            change: ReflexChange::default(),
            brain_hint: None,
        }
    }

    /// 脚本判定「策略失效、请大脑重写」：`update_strategy` 哨兵动作 + 场景键，
    /// 走与流程操作相同的大脑链路，但提示词按 StrategyStuck 写。
    pub fn strategy_stuck_by_cerebellum(
        action_key: impl Into<String>,
        scene_key: &str,
        cerebellum_count: i64,
        ranked: Vec<(String, usize)>,
        confidence: f32,
        weights: BTreeMap<String, f32>,
    ) -> Self {
        let action_key = action_key.into();
        Self {
            action_key: action_key.clone(),
            action_keys: vec![action_key],
            action_args: BTreeMap::new(),
            source: ReflexDecisionSource::Cerebellum,
            candidates: ranked.iter().map(|(key, _)| key.clone()).collect(),
            ranked_candidates: ranked,
            confidence: Some(confidence),
            weights,
            needs_reflection: false,
            needs_brain: true,
            brain_reason: BrainInterveneReason::StrategyStuck,
            brain_scene: Some(scene_key.to_string()),
            brain_cerebellum_n: cerebellum_count,
            change: ReflexChange::default(),
            brain_hint: None,
        }
    }

    /// domain 判定完变化后回填到决策值对象（builder 风格，便于在返回前链式调用）。
    pub fn with_change(mut self, change: ReflexChange) -> Self {
        self.change = change;
        self
    }

    /// 回填脚本给出的现场说明，供宿主直接转给大脑。
    pub fn with_brain_hint(mut self, hint: impl Into<String>) -> Self {
        let hint = hint.into();
        if !hint.trim().is_empty() {
            self.brain_hint = Some(hint);
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_script_frame_is_pushed_only_when_sample_due() {
        let d = ReflexDecision::from_script(vec!["game_action_wait".to_string()], false);
        assert_eq!(classify_frame(false, &d), None, "节流窗口外不该推");
        assert_eq!(
            classify_frame(true, &d),
            Some(ReflexFrameKind::Sample),
            "命中 3 秒窗口才推抽样帧"
        );
    }

    #[test]
    fn judgement_frames_are_pushed_every_round() {
        let brain =
            ReflexDecision::brain_intervene("brain_intervene", Vec::new(), 0.0, BTreeMap::new());
        let reflected = ReflexDecision::from_script(vec!["game_action_wait".to_string()], true);
        // 判定帧不受节流窗口影响：窗口内外都推。
        for due in [false, true] {
            assert_eq!(
                classify_frame(due, &brain),
                Some(ReflexFrameKind::Decision),
                "大脑介入是判定帧，不该被节流吞掉"
            );
            assert_eq!(
                classify_frame(due, &reflected),
                Some(ReflexFrameKind::Decision),
                "脚本标 needs_reflection 也是判定帧"
            );
        }
    }

    #[test]
    fn sample_and_decision_have_distinct_wire_kinds() {
        assert_eq!(ReflexFrameKind::Sample.as_str(), "reflex_sample");
        assert_eq!(ReflexFrameKind::Change.as_str(), "reflex_change");
        assert_eq!(ReflexFrameKind::Decision.as_str(), "reflex_decision");
        let kinds = [
            ReflexFrameKind::Sample.as_str(),
            ReflexFrameKind::Change.as_str(),
            ReflexFrameKind::Decision.as_str(),
        ];
        for (i, left) in kinds.iter().enumerate() {
            for right in kinds.iter().skip(i + 1) {
                assert_ne!(left, right, "三类关键帧的 wire kind 必须互不相同");
            }
        }
    }

    #[test]
    fn change_kind_beats_sample_but_yields_to_decision() {
        let kind_change = ReflexChange {
            kind_changed: true,
            action_changed: false,
        };
        let action_change = ReflexChange {
            kind_changed: false,
            action_changed: true,
        };

        // 变化帧不受 3 秒节流影响：窗口内外都推 Change。
        for change in [kind_change, action_change] {
            let d = ReflexDecision::from_script(vec!["game_action_wait".to_string()], false)
                .with_change(change);
            assert_eq!(classify_frame(false, &d), Some(ReflexFrameKind::Change));
            assert_eq!(classify_frame(true, &d), Some(ReflexFrameKind::Change));
        }
        // 无变化时仍按抽样窗口判定。
        let plain = ReflexDecision::from_script(vec!["game_action_wait".to_string()], false);
        assert_eq!(classify_frame(false, &plain), None);
        assert_eq!(classify_frame(true, &plain), Some(ReflexFrameKind::Sample));

        // 判定帧优先级最高：即使同时有变化也归 Decision。
        let brain =
            ReflexDecision::brain_intervene("brain_intervene", Vec::new(), 0.0, BTreeMap::new())
                .with_change(kind_change);
        assert_eq!(
            classify_frame(false, &brain),
            Some(ReflexFrameKind::Decision)
        );
    }
}
