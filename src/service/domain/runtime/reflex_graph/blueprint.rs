//! 反射外层图拓扑
//!
//! ```text
//! deliberate --overflow--> compact --resume--> deliberate
//!     |
//!     +--final--> archive（无出边 ⇒ 引擎无合法候选，自然终止）
//! ```
//!
//! ⚠️ `compact` 是回环节点，预算由节点自身的 `budget()` 显式放开：默认
//! 「只激活一次」会让第二次溢出时被预算挡住、无合法候选 → 静默 `Ok` 收尾
//! （丢掉本轮思考）。上限取一个保守常数：正常一次压缩后上下文已回到阈值内，
//! 极少需要二次压缩；连续溢出说明模型/协议异常，宁可预算耗尽走失败也不要
//! 无限烧 token。

use crate::pkg::think_path::{PathLimits, PhaseId, ThinkPathBlueprint, ThinkPathBuilder};
use common::error::Result;

pub(crate) const NODE_DELIBERATE: &str = "deliberate";
pub(crate) const NODE_COMPACT: &str = "compact";
pub(crate) const NODE_ARCHIVE: &str = "archive";

pub(crate) const BLUEPRINT_ID: &str = "reflex_outer";

/// 溢出压缩回环次数上限（终止性护栏）
pub(crate) const MAX_COMPACTIONS: usize = 4;

pub(crate) const SIGNAL_OVERFLOW: &str = "overflow";
pub(crate) const SIGNAL_RESUME: &str = "resume";
pub(crate) const SIGNAL_FINAL: &str = "final";

/// 构造反射外层图蓝图
///
/// `max_steps` 是回环下的死循环硬护栏：deliberate 最多 `MAX_COMPACTIONS + 1` 次
/// （首次 + 每次压缩后重跑），compact 最多 `MAX_COMPACTIONS` 次，archive 1 次。
pub(crate) fn reflex_blueprint() -> Result<ThinkPathBlueprint> {
    let max_deliberate = MAX_COMPACTIONS + 1;
    ThinkPathBuilder::new(BLUEPRINT_ID)
        .entry(NODE_DELIBERATE)
        .node_with(
            NODE_DELIBERATE,
            PhaseId::Deliberate,
            0,
            "跑一次 Reflex 思考循环",
        )
        .node_with(
            NODE_COMPACT,
            PhaseId::Consolidate,
            0,
            "上下文溢出：压缩并重建 prompt",
        )
        .node_with(
            NODE_ARCHIVE,
            PhaseId::Consolidate,
            0,
            "Final 后异步归档为短期记忆",
        )
        .edge(NODE_DELIBERATE, NODE_COMPACT, Some(SIGNAL_OVERFLOW))
        .edge(NODE_COMPACT, NODE_DELIBERATE, Some(SIGNAL_RESUME))
        .edge(NODE_DELIBERATE, NODE_ARCHIVE, Some(SIGNAL_FINAL))
        .limits(PathLimits {
            max_steps: max_deliberate + MAX_COMPACTIONS + 1,
            timeout_secs: 0,
            advisor_calls_budget: 0,
        })
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pkg::think_path::node::ThinkNode;
    use crate::pkg::think_path::testkit::ProbeNode;
    use crate::pkg::think_path::{
        ActivationBudget, Arbiter, NodeOutcome, NodeSignal, ProviderSet, Stimulus, ThinkBus,
        ThinkPathEngine,
    };
    use async_trait::async_trait;
    use std::sync::Arc;

    /// 带自定义预算的探针：验证回环在预算耗尽后自然终止
    #[derive(Debug)]
    struct BudgetedProbe {
        id: String,
        signal: String,
        budget: usize,
    }

    #[async_trait]
    impl ThinkNode for BudgetedProbe {
        fn id(&self) -> crate::pkg::think_path::NodeId {
            crate::pkg::think_path::NodeId::new(self.id.clone())
        }
        fn budget(&self) -> ActivationBudget {
            ActivationBudget {
                max_activations: self.budget,
                cooldown_steps: 0,
            }
        }
        async fn run(&self, _bus: &mut ThinkBus) -> common::error::Result<NodeOutcome> {
            Ok(NodeSignal::Yield(self.signal.clone()).into())
        }
    }

    #[test]
    fn blueprint_wires_outer_topology() {
        let bp = reflex_blueprint().expect("blueprint");
        assert_eq!(bp.entry, NODE_DELIBERATE);
        assert_eq!(bp.nodes.len(), 3);
        assert_eq!(bp.limits.max_steps, MAX_COMPACTIONS * 2 + 2);

        let has = |from: &str, to: &str, on: &str| {
            bp.edges
                .iter()
                .any(|e| e.from == from && e.to == to && e.on.as_deref() == Some(on))
        };
        assert!(has(NODE_DELIBERATE, NODE_COMPACT, SIGNAL_OVERFLOW));
        assert!(has(NODE_COMPACT, NODE_DELIBERATE, SIGNAL_RESUME));
        assert!(has(NODE_DELIBERATE, NODE_ARCHIVE, SIGNAL_FINAL));
        // archive 无出边 ⇒ 自然终止
        assert!(!bp.edges.iter().any(|e| e.from == NODE_ARCHIVE));
    }

    #[tokio::test]
    async fn final_path_reaches_archive() {
        let nodes: Vec<Arc<dyn ThinkNode>> = vec![
            Arc::new(ProbeNode::new(
                NODE_DELIBERATE,
                NodeSignal::Yield(SIGNAL_FINAL.to_string()),
            )),
            Arc::new(ProbeNode::new(NODE_COMPACT, NodeSignal::Done)),
            Arc::new(ProbeNode::new(NODE_ARCHIVE, NodeSignal::Done)),
        ];
        let engine = ThinkPathEngine::new(
            reflex_blueprint().expect("blueprint"),
            nodes,
            Arbiter::deterministic(),
            ProviderSet::new(),
        )
        .expect("engine");
        let run = engine
            .run("reflex_final", Stimulus::default())
            .await
            .expect("run");
        let visited: Vec<&str> = run
            .trace
            .occurrences
            .iter()
            .map(|o| o.def.as_str())
            .collect();
        assert_eq!(visited, vec![NODE_DELIBERATE, NODE_ARCHIVE]);
    }

    #[tokio::test]
    async fn overflow_loop_stops_at_budget() {
        let nodes: Vec<Arc<dyn ThinkNode>> = vec![
            Arc::new(BudgetedProbe {
                id: NODE_DELIBERATE.to_string(),
                signal: SIGNAL_OVERFLOW.to_string(),
                budget: MAX_COMPACTIONS + 1,
            }),
            Arc::new(BudgetedProbe {
                id: NODE_COMPACT.to_string(),
                signal: SIGNAL_RESUME.to_string(),
                budget: MAX_COMPACTIONS,
            }),
            Arc::new(ProbeNode::new(NODE_ARCHIVE, NodeSignal::Done)),
        ];
        let engine = ThinkPathEngine::new(
            reflex_blueprint().expect("blueprint"),
            nodes,
            Arbiter::deterministic(),
            ProviderSet::new(),
        )
        .expect("engine");
        let run = engine
            .run("reflex_overflow", Stimulus::default())
            .await
            .expect("run");
        let visited: Vec<&str> = run
            .trace
            .occurrences
            .iter()
            .map(|o| o.def.as_str())
            .collect();
        // deliberate 5 次 + compact 4 次后，compact 预算耗尽 → 无合法候选终止
        assert_eq!(visited.len(), MAX_COMPACTIONS * 2 + 1);
        assert_eq!(visited.last(), Some(&NODE_DELIBERATE));
    }
}
