//! Final 自动回发路由策略（策略引擎的消息路由领域落地）
//!
//! 静态判定段（零查库）由策略配置中心的脚本承载
//! （`policy_sets.name='builtin.message_route.script'`），来源 / 类型 / 自触发
//! 等规则全部写在脚本里；无需回复哨兵是**协议硬护栏**，由 Rust 在脚本前判定。
//! - 协作压力段：`pkg/collaboration_pressure` 组件的策略引擎裁决档位，
//!   仅 `PressureAction::Escalate` 收口——把 Final 作为知会投给来源方
//!   （最后一轮信息照常送达，对端不会再自动回发）并通知归属用户，
//!   其余档位仍 Peer；压力带内的施压提示词在唤醒前由该组件注入 `ThinkingOptions`。
//!   仅对 Agent 来源消息执行（`ReplyObligation::Some`）：`Expected` 用链事实做
//!   施压与硬墙裁决，`NotifyOnly` 只用它识别「上游触顶收口的那一跳」；
//!   用户/系统来源、自触发零额外查询
//!
//! # 回复决策权归 Agent，Final 是唯一权威
//!
//! 框架不根据「本轮是否调用过发送工具」反推该不该回——那是**副作用推断**，
//! 既覆盖不了「发给了别人」「发了但对方没收到」，也会把「Agent 已经交代过」
//! 与「还欠一句答复」混为一谈。判定权在 Agent：思考中自决，Final 只有两种
//! 合法形态（[`ReplyDecision`]）——正文即答复，或恰好输出 [`NO_REPLY_SENTINEL`]。
//! 框架的职责是把「本条要不要回」与「已经来回多少轮」写进提示词
//! （[`ReplyObligation::prompt_lines`]），再按 Final 确定性执行。
//!
//! # 双通道隔离（2026-11-15）
//!
//! 对话通道与任务通道各管各的，**唯一合法判据是「入口消息是什么」**：
//! `from_role` / `from_id` / `message_type` / `raw_output` 属于对话组，规则只
//! 按这些入口事实判定；按「本轮做了什么动作」（是否调了 `mark_done`）判定的
//! 规则一律越界 —— 那会把任务侧事实塞进对话路由，用户针对某任务直接发一句
//! 指导也会被吞掉 Final。任务状态机、验收、交付、DAG 全在 AOP 消费者里
//! 确定性执行，不经过脚本。
//!
//! # 三身份模型（2026-11-15）
//!
//! 消息的派发者（`from_id`/`from_role`）、接收者（`to_id`）、所属用户
//! （`MessagePo::root_user_id`）三权分立，**派发者不再是「用户身份中继」**：
//! - 任务派单的 `from_id` 是真实发起者 Agent ⇒ Final 按 `Peer` 天然回到它，
//!   不需要「按 initiator 改道」的特例；
//! - 所属用户只用于工具凭据 / 用户画像 / 交付终点，由 `DeliverToRootUser` 消费。

use common::enums::{MessageRole, MessageType};

use crate::models::events::{PolicyExecEvent, summary_from_metrics};
use crate::pkg::collaboration_pressure::{ChainPressure, PressureAction};
use crate::pkg::policy::Metrics;
use crate::pkg::policy::script_registry;

/// Metrics 键约定（入口统一填充）
pub mod keys {
    /// 消息来源角色（`MessageRole::to_i32` 数值）
    pub const FROM_ROLE: &str = "route.from_role";
    /// 来源 id（用户 id / Agent id / 触发器标识）
    pub const FROM_ID: &str = "route.from_id";
    /// 本次被唤醒的 Agent id（自触发判定的对侧键）
    pub const AGENT_ID: &str = "route.agent_id";
    /// 消息类型（`MessageType::to_i32` 数值）
    pub const MESSAGE_TYPE: &str = "route.message_type";
    /// 唤醒 Final 原始输出（trim 后）
    pub const RAW_OUTPUT: &str = "route.raw_output";
}

/// 无需回复哨兵：Agent 判断「后续工作与来源方无关」时，让 Final 恰好输出该词，
/// Framework 检测到后不再把 Final 回发给任何对象。保留协议字，路由判定中
/// 优先级高于一切来源角色规则——任务派发经用户身份中继后 from_role=User，
/// 若让 `user_origin` 先命中会把哨兵原文发给用户
// ⚠️ 哨兵词表与判定下沉 `common::constants::reply`：常规 Consumer 路由与 Reflex
// 旁路 Final 回写共用同一份协议，禁止在本文件私自扩展词表或改写判定。
pub use common::constants::reply::{
    NO_REPLY_SENTINEL, NO_REPLY_SENTINEL_VARIANTS, is_no_reply_sentinel,
};

/// 本轮消息对「是否需要回复」的要求（由入口消息语义决定，不参与路由判定）
///
/// 只回答「这条消息在不在乎答复」，**不看本轮调用过哪些工具**：是否回复是
/// Agent 在思考中自决的结果，框架只负责把要求与证据摆到决策点。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyObligation {
    /// 对端在等答复（跨 Agent 对等协作 / 任务交接）
    Expected,
    /// 知会类：发送方已声明无需回复（`MessageType::AgentNotify`）
    NotifyOnly,
}

impl ReplyObligation {
    /// 从入口消息推导；`None` = 不需要回复仲裁提示
    ///
    /// 只对 Agent 来源且非自触发的消息生效：用户/系统来源与自触发**不进入**
    /// 仲裁（投递方向由来源规则决定），这样主流用户对话的 Prompt 与路由都零变化。
    pub fn of(
        from_role: MessageRole,
        from_id: &str,
        agent_id: &str,
        message_type: MessageType,
    ) -> Option<Self> {
        if from_role != MessageRole::Agent || from_id == agent_id {
            return None;
        }
        // 任务完成知会与交付回执都是**框架已产出交付**的动作伴生消息：
        // 对端收件 Agent 不该被提示「请回复」，否则提示词与静态 Discard
        // 规则话术分裂（红线：文案必须与路由行为逐条对应）。
        Some(
            if matches!(
                message_type,
                MessageType::AgentNotify
                    | MessageType::TaskCompleted
                    | MessageType::TaskPendingReview
            ) {
                Self::NotifyOnly
            } else {
                Self::Expected
            },
        )
    }

    /// 注入提示词的回复仲裁区块（与 [`NO_REPLY_SENTINEL`] 的协议成对维护）
    ///
    /// ⚠️ 文案必须与路由行为**逐条对应**：这里承诺「Final 正文即答复」，
    /// 路由就必须把正文回发给来源方；这里承诺「NO_REPLY 不回发」，路由
    /// 就必须在哨兵分支 Discard。改任何一侧都要同步另一侧。
    pub fn prompt_lines(self) -> Vec<String> {
        match self {
            ReplyObligation::Expected => vec![
                "【回复仲裁】本条来自另一个 Agent，在等你答复；是否回复由你决定。".to_string(),
                "- 回复：思考完成后由 Final 统一答复，正文即答复全文——不要再用发送消息工具重复投递同一份内容。"
                    .to_string(),
                "- 不回复：Final 恰好只输出 NO_REPLY（独占全文，不加引号、标点或解释），框架不会回发。"
                    .to_string(),
                "- 判据：有结论/交付物、需要对方决策或补充信息 → 回复；只是确认收到、复述上一轮、已完成且无补充、后续与对方无关 → NO_REPLY。"
                    .to_string(),
            ],
            ReplyObligation::NotifyOnly => vec![
                "【回复仲裁】本条是知会消息（发送方已声明无需回复），框架不会回发你的 Final。"
                    .to_string(),
                "- 默认不回复：Final 恰好只输出 NO_REPLY 收尾。".to_string(),
                "- 确需回应：用发送消息工具主动发给来源方，不要依赖 Final。".to_string(),
            ],
        }
    }
}

/// Agent 对「本轮是否回复来源方」的自决结果（Final 的唯一权威形态）
///
/// 只有两个取值：正文即答复，或恰好输出哨兵。解析是**归一化后全等**的
/// 封闭词表（见 [`is_no_reply_sentinel`]），正文里提到「无需回复」仍是正常
/// 答复；任何无法判定的输出都按 `Reply` 处理（宁可多发，也绝不吞答复）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyDecision {
    /// 回复：Final 正文投递给来源方
    Reply,
    /// 不回复：Final 是哨兵，丢弃
    NoReply,
}

/// 解析 Final 的回复决策（路由层与日志共用同一判定，避免两处口径漂移）
pub fn classify_reply_decision(raw_output: &str) -> ReplyDecision {
    if is_no_reply_sentinel(raw_output) {
        ReplyDecision::NoReply
    } else {
        ReplyDecision::Reply
    }
}

/// Final 自动回发的路由决策
///
/// `handle_agent_message` 唤醒完成后按此决定 Final 输出的去向：
/// - `Peer`                → 回发给来源方（用户或对端 Agent）
/// - `Discard`             → 丢弃 Final（无对等回复对象 / 发送方声明无需回复）
/// - `CloseChainAsNotify`  → 硬墙收口：把 Final 作为**知会**投给来源方（信息不丢）
///   并通知归属用户；知会语义保证对端不会再自动回发，链在此终止
/// - `SilentClose`         → 静默收口：对端**零发送**（连知会都不发），只通知归属用户
/// - `DeliverToRootUser`   → 把 Final 交给**所属用户**（`MessagePo::root_user_id`）：
///   用于「系统触发的巡检 / 编排通知」与「自派任务」这类**没有可回的对等方、
///   但结论必须交给人**的场景，链在此终止
///
/// 注意这里**没有**「回任务发起者」这一档：三身份模型下派单的 `from_id` 就是
/// 发起者，`Peer` 已经等价。历史实现靠「用户身份中继」把用户写进 from 位，
/// 才需要一条改道规则把它掰回发起者。
///
/// 硬墙不采用「直接丢弃」：那样既不通知归属方，也让最后一轮结论白白消失；
/// 也不采用「照常回发」，那只会把乒乓推高一跳。收口成知会是唯一既完成
/// 「最后一轮信息传递」又必然终止链条的形态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoReplyRoute {
    Peer,
    Discard {
        reason: &'static str,
    },
    CloseChainAsNotify {
        reason: &'static str,
    },
    /// 静默收口：对端**一条都不发**，只通知归属用户（保「消息必达」）
    ///
    /// 与 [`Self::CloseChainAsNotify`] 是两个**独立**形态，绝不合并：后者把 Final
    /// 作为知会送达对端（对方因此知道「到此为止」），前者连知会都不发。AMan
    /// 2026-11-11 定谳：「noreply 是让对方不回复，不是不回复对方；直接不回复是
    /// 一个独立的选项」—— 两者各自独立计数，压成同一个值就算没做。
    SilentClose {
        reason: &'static str,
    },
    /// 交给所属用户（`root_user_id`），链在此终止
    DeliverToRootUser,
}

/// 静态路由判定的输入（consumer 从 Message / 唤醒结果解析后填充）
pub struct RouteInput<'a> {
    /// 消息来源角色
    pub from_role: MessageRole,
    /// 来源 id（用户 id / Agent id / 触发器标识）
    pub from_id: &'a str,
    /// 本次被唤醒的 Agent id
    pub agent_id: &'a str,
    /// 消息类型
    pub message_type: MessageType,
    /// 唤醒 Final 原始输出（trim 后）
    pub raw_output: &'a str,
}

/// 路由脚本在策略配置中心的名字。
pub const SCRIPT_NAME: &str = crate::pkg::policy::builtin_scripts::MESSAGE_ROUTE_SCRIPT_NAME;

/// 哨兵命中留痕用的策略 id（协议硬护栏，不经过脚本）
const SENTINEL_POLICY_ID: &str = "no_reply_sentinel";
/// 哨兵命中的路由产出 reason
const SENTINEL_HIT_REASON: &str = "agent final output is the NO_REPLY sentinel";

/// 知会消息（`AgentNotify`）被拦下的理由串
///
/// 单独成**公开**常量：这是「入站 noreply 短路」的可指认命名 ——
/// 日志与断言共用同一处，改串不会让断言静默漂移。
pub const AGENT_NOTIFY_REASON: &str = "agent-notify message (sender declared no reply needed)";

/// 脚本 `reason` 字段 → 稳定理由常量。
///
/// 理由文案留在 Rust 是为了日志 / 前端分支键不随脚本编辑漂移；
/// 脚本只回答「是哪条规则 / 什么去向」。
fn reason_text(reason_id: &str) -> &'static str {
    match reason_id {
        "system_origin" => "system-originated message has no peer reply target",
        "self_trigger" => "agent self-triggered message (from == to)",
        "agent_notify" => AGENT_NOTIFY_REASON,
        "task_completed" => {
            "task completion delivery is produced by the framework; Final must not duplicate it"
        }
        "task_pending_review" => {
            "review verdict is produced by confirm_task/reject_task tools, not by Final"
        }
        // 未知 id 退化为哨兵文案：失败的永远是噪声最少的一侧（不投递）
        _ => SENTINEL_HIT_REASON,
    }
}

/// 脚本 `route` 字段 → 路由决策。
fn route_of(route: &str, reason_id: &str) -> Option<AutoReplyRoute> {
    match route {
        "peer" => Some(AutoReplyRoute::Peer),
        "deliver_root" => Some(AutoReplyRoute::DeliverToRootUser),
        "discard" => Some(AutoReplyRoute::Discard {
            reason: reason_text(reason_id),
        }),
        "close_notify" => Some(AutoReplyRoute::CloseChainAsNotify {
            reason: reason_text(reason_id),
        }),
        "silent_close" => Some(AutoReplyRoute::SilentClose {
            reason: reason_text(reason_id),
        }),
        _ => None,
    }
}

/// Final 回发路由的静态判定段（无需查库）
///
/// **单一扩展点**：所有「没有对等回复对象 / 回复会造成自唤醒 / 发送方声明无需
/// 回复」的场景都在 `builtin.message_route.script` 里声明，新增场景只加一条分支，
/// Rust 侧不动。返回 `None` 表示「跨 Agent 对等回复候选」，需继续做回复链深度
/// 机械判定（`judge_chain_reply_route`）。
///
/// ⚠️ 无需回复哨兵是协议保留字，**恒先于脚本判定**：任何来源的 Final 命中
/// （归一化后全等）即 Discard；它不存在「合法正文」歧义。
///
/// | 场景 | 规则 | 路由 | 理由 |
/// |------|------|------|------|
/// | 无需回复哨兵 | Rust 硬护栏 | Discard | Agent 自判后续工作与来源方无关 |
/// | 任务完成回执 / 知会 | `task_completed_notify` | Discard | 框架已产出交付 |
/// | 任务待验收知会 | `task_pending_review_notify` | Discard | 验收结论由工具产出 |
/// | 自派任务 | `task_self_assignment` | `DeliverToRootUser` | 三者身份重合，结论交给所属用户 |
/// | 任务派单（其余） | `task_assignment_delivery` | Peer | 三身份下 `from_id` 即真实派发者 |
/// | 巡检 / 编排通知 | `owner_briefing` | `DeliverToRootUser` | 系统触发、无对等回复方 |
/// | 用户消息 | `user_origin` | Peer | 用户发来的消息，Final 回到这个用户 |
/// | System 来源 | `system_origin` | Discard | 无对等回复对象 |
/// | Agent 自触发 | `self_trigger` | Discard | 回给自己会无限自唤醒循环 |
/// | 知会消息 | `agent_notify` | Discard | 发送方已声明无需回复 |
pub fn judge_static_reply_route(input: RouteInput<'_>) -> Option<AutoReplyRoute> {
    judge_static_reply_route_with_event(input).0
}

/// 同 [`judge_static_reply_route`]，额外返回一条 `PolicyExecEvent` 供调用方发布。
///
/// 判定仍是同步纯函数（单测面不变），事件只作旁路留痕；async 调用方
/// publish，命中 / 未命中都发。同步调用方（如 resolve_auto_reply_route）
/// 保持原函数，不发事件——避免为留痕把同步链改成 async。
pub fn judge_static_reply_route_with_event(
    input: RouteInput<'_>,
) -> (Option<AutoReplyRoute>, PolicyExecEvent) {
    let metrics = Metrics::new()
        .with(keys::FROM_ROLE, input.from_role.to_i32() as u64)
        .with(keys::FROM_ID, input.from_id)
        .with(keys::AGENT_ID, input.agent_id)
        .with(keys::MESSAGE_TYPE, input.message_type.to_i32() as u64)
        .with(keys::RAW_OUTPUT, input.raw_output);

    // 哨兵是协议保留字：先于脚本判定，任何来源一律 Discard。
    if is_no_reply_sentinel(input.raw_output) {
        let event = PolicyExecEvent::new(
            SCRIPT_NAME,
            summary_from_metrics(&metrics),
            SENTINEL_POLICY_ID,
            true,
        )
        .with_meta("script", 0, "[]");
        return (
            Some(AutoReplyRoute::Discard {
                reason: SENTINEL_HIT_REASON,
            }),
            event,
        );
    }

    let facts = serde_json::to_value(metrics.to_facts()).unwrap_or(serde_json::Value::Null);
    let value = match script_registry::evaluate(SCRIPT_NAME, facts) {
        Ok(value) => value,
        Err(e) => {
            crate::sys_warn!("Final 路由脚本不可用，按无静态判定处理：{}", e);
            return (
                None,
                PolicyExecEvent::new(SCRIPT_NAME, summary_from_metrics(&metrics), "error", false)
                    .with_meta("script", 0, "[]"),
            );
        }
    };
    let policy = value
        .get("policy")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    let route = value
        .get("route")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("none");
    let reason_id = value
        .get("reason")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    let outcome = route_of(route, reason_id);
    let hit = outcome.is_some();
    let event = PolicyExecEvent::new(
        SCRIPT_NAME,
        summary_from_metrics(&metrics),
        if hit && !policy.is_empty() {
            policy.to_string()
        } else {
            "none".to_string()
        },
        hit,
    )
    .with_meta("script", 0, "[]");
    (outcome, event)
}

/// Final 回发路由的协作压力判定段（防乒乓最后防线）
///
/// 压力观测由 consumer 沿 `reply_to_id` 查库后委托组件完成
/// （见 `MessageConsumer::collect_chain_pressure`）。仅硬红线档位升级归属用户；
/// 压力带档位仍 Peer，但唤醒前已注入配套施压提示词，让模型主动收敛。
/// 出现工具结果 / 新参与方 / 外部输入时组件回血并重置连续窗口，
/// 因此「有新鲜感的协作」可以合法超过硬窗口，不再被固定次数一刀切。
pub fn judge_chain_reply_route(pressure: &ChainPressure) -> AutoReplyRoute {
    match pressure.judge().action {
        // 硬墙：不再「停下不说话」，而是把本轮 Final 收口成知会发出。
        PressureAction::Escalate => AutoReplyRoute::CloseChainAsNotify {
            reason: PRESSURE_CLOSE_REASON,
        },
        PressureAction::Continue | PressureAction::Nudge => AutoReplyRoute::Peer,
    }
}

/// 静态硬墙（疲劳度 / 连续窗口触顶）收口的理由串
///
/// 提成常量是因为它同时是**排障口径**和**给用户看的文案分支键**：
/// `chain_close_notice` 按它分叉出「疲劳度触顶」的措辞，写死两份必然漂移。
pub const PRESSURE_CLOSE_REASON: &str = "collaboration pressure exhausted";

/// 小脑判「无新信息 / 无需回复」时的收口理由
///
/// 与静态硬墙的 `"collaboration pressure exhausted"` 分开写：排障时要一眼看出
/// 「这条链是被谁收的」——是跳数撞墙，还是内容被判空。两个理由串共用同一条
/// `CloseChainAsNotify` 收口路径（消息照常作为知会送达 + 通知归属用户）。
pub const CEREBELLUM_CLOSE_REASON: &str = "cerebellum: no new information in latest message";

/// 小脑结论 → 路由（`None` = 不覆盖，调用方继续走静态判定）
///
/// 单独成函数而不是内联：这是「收口路径仍可用」与「放行不覆盖」两条断言的
/// 可测试点（见 `message_route_policy_tests`）。小脑只允许产出「收口」这一种
/// 路由，**不得**产出 `Peer` / `Discard` —— 那会把静态规则与压力档位的既有
/// 结论改掉，超出「判内容」这一件事的边界。
pub fn cerebellum_close_route(close: bool) -> Option<AutoReplyRoute> {
    close.then_some(AutoReplyRoute::CloseChainAsNotify {
        reason: CEREBELLUM_CLOSE_REASON,
    })
}

/// 小脑判「连收尾都不必要」时的静默收口理由
///
/// 与 [`CEREBELLUM_CLOSE_REASON`] 分开写，理由同它与静态硬墙的分工：排障时要
/// 一眼看出「这条链是被谁、以哪种形态收的」——是发了知会，还是一条都没发。
pub const CEREBELLUM_SILENT_REASON: &str =
    "cerebellum: nothing the peer needs to know (silent close)";

/// 小脑结论 → 路由（静默收口）：`None` = 不覆盖
///
/// 与 [`cerebellum_close_route`] 并列存在、互不替代：`close` 与 `silent` 是
/// AMan 定谳的两个独立选项，各自产出各自的 `AutoReplyRoute` 变体（可独立计数）。
pub fn cerebellum_silent_route(silent: bool) -> Option<AutoReplyRoute> {
    silent.then_some(AutoReplyRoute::SilentClose {
        reason: CEREBELLUM_SILENT_REASON,
    })
}

/// 收口知会发给**归属用户**的文案（`CloseChainAsNotify` 专用）
///
/// 三条硬约束（护栏 `chain_close_notice_*`）：
/// 1. **按 `reason` 分叉原因**：小脑收口不得写「疲劳度触顶」。那是静态硬墙的
///    事实描述，套到第 1 跳的内容判定上（实测 `window_depth=1`、疲劳度 12/100）
///    会让用户以为统计出错，反而削弱这条通知的可信度。
/// 2. **指代必须与投递方向一致**：作为知会送出的是**本 Agent**（`agent_id`）的
///    Final，接收方才是来源方（`peer_agent_id`）。旧文案把来源方写成结果作者，
///    用户会去找错对象。
/// 3. **未知 `reason` 用中性措辞，不猜原因**：宁可少说，不可说错。
///
/// ⚠️ 小脑两个产出方（显式 `close` 与低置信兜底 `close_default`）共用
/// [`CEREBELLUM_CLOSE_REASON`]，所以这里的措辞只写**两者都成立**的事实
/// 「无需再自动回发」，不写「已判定没有新信息」——兜底态其实没判出来。
pub fn chain_close_notice(reason: &str, agent_id: &str, peer_agent_id: &str) -> String {
    let cause = if reason == CEREBELLUM_CLOSE_REASON {
        "小脑判定本轮无需再自动回发"
    } else if reason == PRESSURE_CLOSE_REASON {
        "Agent 间协作连续多轮未引入有效新信息、疲劳度触顶"
    } else {
        "Agent 间协作已到收口条件"
    };
    format!(
        "ℹ️ {cause}，已把 Agent {agent_id} 的最后一轮结果作为**知会**送达 Agent {peer_agent_id}，该协作链到此终止（对方不会再自动回发）。\n\n如需继续这段讨论，回复本条并补充新信息、或直接让相关 Agent 重新发起新消息即可（新链重新计数）；若无需继续，忽略本条即可。"
    )
}

#[cfg(test)]
#[path = "message_route_policy_tests.rs"]
mod tests;
