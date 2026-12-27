//! `legacy_awaken` 蓝图：把老 awaitaken 的控制流写成完整思考图
//!
//! ```text
//! intent ──done──▶ poll_front ──done──▶ retrieve ──done──▶ prepare ──done──▶ deliberate
//!   ▲                    │                          ▲                          │
//!   └──new_input◀────────┘                          │ new_findings             ├─done──────▶ poll_exit ──done──▶ consolidate
//!   │                                              └──────── discover ◀─max_rounds
//!   │                                                        └─no_new_findings─▶ force_compact ──done──▶ poll_exit
//!   │                                                                                                 │
//!   ├─◀──new_input────────────────────────────────────────────────────────────────────────────────────┘
//!   │                                                              poll_exit ──rethink──▶ prepare
//!   └─direct / clarify──▶ poll_exit
//!                        └─exit_done──▶ consolidate
//! ```
//!
//! 三处新输入挂点（`poll_front` / `poll_exit`，轮级另有 `poll_round`）：
//! - 每条新输入先经小脑二选一判据：回意图重识别（`new_input` 回边）或尾插追加
//!   （`rethink` 回 `prepare`），与挂点位置无关；
//! - 三个挂点共用同一个吸收预算 `MAX_ABSORPTIONS_PER_WAKE` —— 回 intent 与尾插
//!   各记一次、同池封顶，不再分「回退次数」与「注入次数」两套计数；
//! - 预算耗尽或无新输入才正常收尾，避免把已作废的直答/澄清发出去。
//!
//! 主链 =「意图识别（大脑完成信息获取 + 精选知识）→ 装配 → 执行」；
//! `retrieve` 不在默认主链上，只有 discover 发现新线索时才回它补查。
//!
//! 三条循环/退出边对应思考图的三种「再来一次或收手」：
//! - `overflow` → **压缩回环**：`compact → prepare` 重装配后再思考（既有语义）
//! - `max_rounds` → **新发现回环**：`discover` 从思考轨迹里判断是否出现值得
//!   再检索的新线索——有 → `discover → retrieve` 重新检索装配（new_findings）；
//!   无 → `discover → force_compact` 压缩退出（no_new_findings）
//! - `cancelled` → 直接进收尾（走兜底存档）
//!
//! 另有两条 `intent --direct / clarify--> consolidate` 短路：
//!
//! - **直答**：意图阶段已给出最终答复（`IntentAnalysis.direct_answer`），
//!   跳过检索/装配/执行直接收尾；
//! - **澄清**：意图阶段判定信息不足（`need_clarification` 非空），
//!   问题原文直接作为回复发出——缺的是用户输入，检索再多也补不上。
//!
//! 两条都会省掉一次完整 LLM 调用。
//!
//! discover 节点自带软预算（`MAX_DISCOVERY_ROUNDS`，见 discover_node.rs），
//! 蓝图硬预算由回环推导后为 `1 + 软预算 + 吸收预算`：初始那一次留给软预算先判——
//! **零模型调用**优雅退出（no_new_findings → force_compact 收尾）；硬预算只是兜底
//! （软预算判断被绕过时引擎也不会排出更下一个 discover）。若两者同值，软预算会
//! 先撞硬预算的「无合法候选 → run 终止」，唤醒链会以 Internal 收场。

use super::discover_node::MAX_DISCOVERY_ROUNDS;
use super::nodes::{
    SIGNAL_CANCELLED, SIGNAL_CLARIFY, SIGNAL_DIRECT, SIGNAL_MAX_ROUNDS, SIGNAL_OVERFLOW,
};
use super::poll_node::{
    NODE_POLL_EXIT, NODE_POLL_FRONT, SIGNAL_EXIT_DONE, SIGNAL_NEW_INPUT, SIGNAL_RETHINK,
};
use crate::pkg::think_path::types::SIGNAL_DONE;
use crate::pkg::think_path::{PathLimits, PhaseId, ThinkPathBlueprint, ThinkPathBuilder};
use crate::service::domain::runtime::inbox::MAX_ABSORPTIONS_PER_WAKE;
use common::error::Result;

/// 「溢出 → 压缩 → 重装配」回环的次数上限
///
/// ⚠️ 与 `compaction::COMPACT_MAX_ROUNDS` 不是一回事：那是**单次压缩内部**的
/// 思考轮次预算，这是整条唤醒链能重来几次。
///
/// ⚠️ 这是**新引入的显式护栏**。老 `awaken` 的同一段循环没有任何次数限制，
/// 只靠 `total_rounds >= max_rounds` 间接收敛；而图里有环就必须有停车点，
/// 否则 `prepare → deliberate → compact → prepare` 永远可以继续排。
///
/// 8 是刻意放宽的值：真实场景溢出重来通常 1~3 次（每次都要先跑满一轮思考
/// 再压一次），撑到 8 次基本已经是失控。万一真被耗尽，`runner` 会因为「没走到
/// `consolidate`」而**报错**（而不是静默结束）——停车点收紧了，但不再是静默的。
pub const MAX_LOOP_ROUNDS: usize = 8;

/// 新发现回环：discover 判定有值得检索的新线索，回 `retrieve` 再检索
pub(crate) const SIGNAL_NEW_FINDINGS: &str = "new_findings";
/// 无新线索：不走回环，经 `force_compact` 压缩退出收尾
pub(crate) const SIGNAL_NO_NEW_FINDINGS: &str = "no_new_findings";

/// 一条回环的预算声明
///
/// 回环成员 + 迭代上限是**唯一真相**：节点激活预算由 `1 + Σ 所在回环上限`
/// 推导，不再逐节点手写。新增回边时若忘记登记，`every_back_edge_is_covered_by_a_declared_loop`
/// 会在测试期失败，而不是运行期走到「无合法候选」的 Internal。
pub(crate) struct LoopBudget {
    /// 环上会重复出现的节点
    pub members: &'static [&'static str],
    /// 该环在一轮 run 内额外迭代的次数上限
    pub cap: usize,
}

/// 溢出 → 压缩 → 重装配
pub(crate) const LOOP_OVERFLOW: &[&str] = &["prepare", "deliberate", "compact"];
/// max_rounds → discover → retrieve 再检索
pub(crate) const LOOP_DISCOVERY: &[&str] = &["retrieve", "prepare", "deliberate", "discover"];
/// 新输入吸收：回 intent 修订 / 尾插转向，都会让下游重入
pub(crate) const LOOP_ABSORPTION: &[&str] = &[
    "intent",
    NODE_POLL_FRONT,
    NODE_POLL_EXIT,
    "retrieve",
    "prepare",
    "deliberate",
    "compact",
    "discover",
    "force_compact",
];

/// 本图声明的全部回环（预算推导与回边覆盖测试共用同一份真相）
pub(crate) fn declared_loops() -> Vec<LoopBudget> {
    vec![
        LoopBudget {
            members: LOOP_OVERFLOW,
            cap: MAX_LOOP_ROUNDS,
        },
        LoopBudget {
            members: LOOP_DISCOVERY,
            cap: MAX_DISCOVERY_ROUNDS,
        },
        LoopBudget {
            members: LOOP_ABSORPTION,
            cap: MAX_ABSORPTIONS_PER_WAKE,
        },
    ]
}

/// 节点激活预算 = 初始 1 次 + 它所在每条回环的迭代上限之和
pub(crate) fn derived_max_activations(node_id: &str, loops: &[LoopBudget]) -> usize {
    1 + loops
        .iter()
        .filter(|l| l.members.contains(&node_id))
        .map(|l| l.cap)
        .sum::<usize>()
}

pub fn legacy_awaken_blueprint() -> Result<ThinkPathBlueprint> {
    let mut bp = ThinkPathBuilder::new("legacy_awaken")
        .entry("intent")
        .node_with(
            "intent",
            PhaseId::Triage,
            0,
            "意图识别：产出结构化 IntentAnalysis",
        )
        .node_with(
            NODE_POLL_FRONT,
            PhaseId::Triage,
            0,
            "意图后收集新输入：可回退做增量修订",
        )
        .node_with(
            "retrieve",
            PhaseId::Prepare,
            0,
            "按需补查：仅消费 discover 新线索",
        )
        .node_with("prepare", PhaseId::Prepare, 0, "装配本轮 Prompt")
        .node_with("deliberate", PhaseId::Deliberate, 0, "执行一轮思考")
        .node_with("compact", PhaseId::Prepare, 0, "溢出压缩后重来")
        .node_with("force_compact", PhaseId::Prepare, 0, "轮次耗尽压缩退出")
        .node_with(
            "discover",
            PhaseId::Review,
            0,
            "新发现识别：提取新线索或退出",
        )
        .node_with(
            NODE_POLL_EXIT,
            PhaseId::Review,
            0,
            "落地前收集新输入：防止发出已作废的直答/澄清",
        )
        .node_with("consolidate", PhaseId::Consolidate, 0, "收尾落档")
        .edge("intent", NODE_POLL_FRONT, Some(SIGNAL_DONE))
        .edge(NODE_POLL_FRONT, "retrieve", Some(SIGNAL_DONE))
        .edge(NODE_POLL_FRONT, "intent", Some(SIGNAL_NEW_INPUT))
        .edge("intent", NODE_POLL_EXIT, Some(SIGNAL_DIRECT))
        .edge("intent", NODE_POLL_EXIT, Some(SIGNAL_CLARIFY))
        .edge("retrieve", "prepare", Some(SIGNAL_DONE))
        .edge("prepare", "deliberate", Some(SIGNAL_DONE))
        .edge("deliberate", NODE_POLL_EXIT, Some(SIGNAL_DONE))
        .edge("deliberate", "compact", Some(SIGNAL_OVERFLOW))
        .edge("compact", "prepare", Some(SIGNAL_DONE))
        .edge("deliberate", "discover", Some(SIGNAL_MAX_ROUNDS))
        .edge("discover", "retrieve", Some(SIGNAL_NEW_FINDINGS))
        .edge("discover", "force_compact", Some(SIGNAL_NO_NEW_FINDINGS))
        .edge("force_compact", NODE_POLL_EXIT, Some(SIGNAL_DONE))
        .edge(NODE_POLL_EXIT, "intent", Some(SIGNAL_NEW_INPUT))
        .edge(NODE_POLL_EXIT, "prepare", Some(SIGNAL_RETHINK))
        .edge(NODE_POLL_EXIT, "consolidate", Some(SIGNAL_EXIT_DONE))
        .edge("deliberate", "consolidate", Some(SIGNAL_CANCELLED))
        // 取消出口（T5）：意图阶段取消（IntentOutcome::Cancelled）不降级，直接进取消收尾
        .edge("intent", "consolidate", Some(SIGNAL_CANCELLED))
        // 取消出口（T5）：压缩 / 总结 await 期间用户取消 → 主链立刻走 Cancelled 出口，
        // 压缩 future 交后台跑完（tokio::spawn 任务，JoinHandle drop 即 detach 不 abort）。
        // 两条都是**前向边**（consolidate 无出边，回不到 compact/force_compact）→ 非回边，
        // 不需要登记 declared_loops。
        .edge("compact", "consolidate", Some(SIGNAL_CANCELLED))
        .edge("force_compact", "consolidate", Some(SIGNAL_CANCELLED))
        .limits(PathLimits {
            // 预算之和（推导后）= 69，96 留出余量；仍是回环死循环的硬护栏
            max_steps: 96,
            ..PathLimits::default()
        })
        .build()?;

    // 激活预算由回环结构推导，而不是逐节点手写：
    //   预算 = 1（初始）+ Σ 该节点所在回环的迭代上限
    // 新增回边只需登记 `declared_loops()` 里的一条回环；忘记登记会被
    // `every_back_edge_is_covered_by_a_declared_loop` 在测试期拦下。
    let loops = declared_loops();
    for node in bp.nodes.iter_mut() {
        node.budget.max_activations = Some(derived_max_activations(&node.id, &loops));
    }
    Ok(bp)
}
